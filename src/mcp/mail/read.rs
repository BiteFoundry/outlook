//! Mail read, attachment download, and search MCP handlers.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::{cli, config::AppConfig, graph::GraphClient, resolver, storage::Storage};

use super::super::{
    args::{err_msg, format_error, Args},
    context::{map_graph_result, resolve_mail_folder_mcp, with_storage},
};
use super::format::{project_mail_message_fields, with_compact_mail_list_metadata};

pub(in crate::mcp) async fn handle_get_message(
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
    read_only: bool,
    remote: bool,
) -> Result<Value, String> {
    let message_id = args.required_str("message_id").map_err(err_msg)?;
    let offline = args
        .optional_bool("offline")
        .map_err(err_msg)?
        .unwrap_or(false);
    let mark_read = args
        .optional_bool("mark_read")
        .map_err(err_msg)?
        .unwrap_or(false);
    if read_only && mark_read {
        return Err(if remote {
            "get_message with mark_read: true is blocked: HTTP /mcp is read-only. Restart `outlook serve` with --mcp-allow-write to mark mail read."
        } else {
            "get_message with mark_read: true is blocked because the MCP server is running in --read-only mode"
        }
        .to_string());
    }
    let compact = args
        .optional_bool("compact")
        .map_err(err_msg)?
        .unwrap_or(true);
    let fields = args.optional_str_array("fields").map_err(err_msg)?;

    let mut msg = if offline {
        let id_owned = message_id.clone();
        with_storage(storage, move |s| s.get_mail_message(&id_owned))
            .await
            .map_err(format_error)?
            .ok_or_else(|| format!("mail message not found in cache: {message_id}"))?
    } else {
        let fetched = map_graph_result(graph, graph.get_mail_message(&message_id).await).await?;
        let fetched_clone = fetched.clone();
        let _ = with_storage(storage, move |s| {
            s.upsert_mail_messages(std::slice::from_ref(&fetched_clone))
        })
        .await;
        fetched
    };

    if !offline && mark_read && !msg.is_read {
        map_graph_result(graph, graph.set_mail_read(&msg.id, true).await).await?;
        msg.is_read = true;
        let mid = msg.id.clone();
        let _ = with_storage(storage, move |s| s.set_mail_read_local(&mid, true)).await;
    }

    if let Some(requested) = fields.filter(|f| !f.is_empty()) {
        Ok(project_mail_message_fields(&msg, &requested))
    } else {
        Ok(cli::mail_read_json(&msg, compact, cli::Surface::Mcp))
    }
}

pub(in crate::mcp) async fn handle_download_attachment(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let message_id = args.required_str("message_id").map_err(err_msg)?;
    let attachment_index = args.optional_usize("attachment_index").map_err(err_msg)?;
    let attachment = args.optional_str("attachment").map_err(err_msg)?;
    let offline = args
        .optional_bool("offline")
        .map_err(err_msg)?
        .unwrap_or(false);
    let output_dir = args
        .optional_str("output_dir")
        .map_err(err_msg)?
        .map(PathBuf::from)
        .unwrap_or_else(|| config.resolved_download_dir());

    let mail = if offline {
        let id_owned = message_id.clone();
        with_storage(storage, move |s| s.get_mail_message(&id_owned))
            .await
            .map_err(format_error)?
            .ok_or_else(|| format!("mail message not found in cache: {message_id}"))?
    } else {
        let fetched = map_graph_result(graph, graph.get_mail_message(&message_id).await).await?;
        let fetched_clone = fetched.clone();
        let _ = with_storage(storage, move |s| {
            s.upsert_mail_messages(std::slice::from_ref(&fetched_clone))
        })
        .await;
        fetched
    };

    let selected = cli::select_mail_attachment(&mail, attachment_index, attachment.as_deref())
        .map_err(format_error)?;
    let downloaded = if offline {
        let _ = cli::load_mail_attachment_bytes(graph, &mail.id, selected, true)
            .await
            .map_err(format_error)?;
        graph
            .download_mail_attachment(&mail.id, selected, &output_dir)
            .await
            .map_err(format_error)?
    } else {
        map_graph_result(
            graph,
            graph
                .download_mail_attachment(&mail.id, selected, &output_dir)
                .await,
        )
        .await?
    };

    Ok(cli::format_downloaded_attachment_json(
        &message_id,
        selected,
        &downloaded,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn handle_search_mail_cursor(
    graph: &GraphClient,
    storage: &Storage,
    query: &str,
    folder: Option<&str>,
    limit: usize,
    offline: bool,
    compact: bool,
    raw_cursor: &str,
) -> Result<Value, String> {
    let parsed = cli::PageCursor::parse(raw_cursor).map_err(format_error)?;
    if !matches!(parsed.pos, cli::CursorPos::Graph { .. }) {
        return Err("invalid cursor: not valid for this command".to_string());
    }
    let folder_id = match folder {
        Some(f) => {
            let q = f.to_string();
            Some(
                with_storage(storage, move |s| {
                    resolver::resolve_mail_folder_cached(s, &q)
                })
                .await
                .map_err(format_error)?
                .id,
            )
        }
        None => None,
    };
    let scope = cli::cursor_scope(&["search", folder_id.as_deref().unwrap_or(""), query.trim()]);
    parsed.require_scope(&scope).map_err(format_error)?;
    let cli::CursorPos::Graph { skip, url } = parsed.pos else {
        return Err("invalid cursor: not valid for this command".to_string());
    };
    if offline {
        return Err("invalid cursor: this cursor needs online access".to_string());
    }
    if !graph.owns_url(&url) {
        return Err("invalid cursor: url is not a Graph URL for this account".to_string());
    }
    let page = map_graph_result(
        graph,
        graph
            .search_mail_remote_paged(
                query,
                folder_id.as_deref(),
                limit,
                &scope,
                Some((skip, url)),
            )
            .await,
    )
    .await?;
    let msgs_clone = page.messages.clone();
    let _ = with_storage(storage, move |s| s.upsert_mail_messages(&msgs_clone)).await;
    Ok(with_compact_mail_list_metadata(
        json!({
            "query": query,
            "messages": cli::mail_list_json(&page.messages, compact),
            "returned": page.messages.len(),
            "has_more": page.has_more,
            "next_cursor": page.next_cursor,
        }),
        compact,
        "search_mail",
    ))
}

pub(in crate::mcp) async fn handle_search_mail(
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let query = args.required_str("query").map_err(err_msg)?;
    let folder = args.optional_str("folder").map_err(err_msg)?;
    let limit = cli::clamp_limit(args.bounded_usize("limit", 25, 1, 200).map_err(err_msg)?);
    let offline = args
        .optional_bool("offline")
        .map_err(err_msg)?
        .unwrap_or(false);
    let compact = args
        .optional_bool("compact")
        .map_err(err_msg)?
        .unwrap_or(true);
    let cursor = args.optional_str("cursor").map_err(err_msg)?;

    if let Some(raw_cursor) = cursor {
        return handle_search_mail_cursor(
            graph,
            storage,
            &query,
            folder.as_deref(),
            limit,
            offline,
            compact,
            &raw_cursor,
        )
        .await;
    }

    let folder_id = match folder.as_deref() {
        Some(f) => Some(
            resolve_mail_folder_mcp(storage, graph, f, offline)
                .await?
                .id,
        ),
        None => None,
    };

    if offline {
        let q_clone = query.clone();
        let fid_clone = folder_id.clone();
        let hits = with_storage(storage, move |s| {
            s.search_mail(&q_clone, fid_clone.as_deref(), limit)
        })
        .await
        .map_err(format_error)?;
        Ok(json!({ "query": query, "hits": hits }))
    } else {
        let scope =
            cli::cursor_scope(&["search", folder_id.as_deref().unwrap_or(""), query.trim()]);
        let page = map_graph_result(
            graph,
            graph
                .search_mail_remote_paged(&query, folder_id.as_deref(), limit, &scope, None)
                .await,
        )
        .await?;
        let msgs_clone = page.messages.clone();
        let _ = with_storage(storage, move |s| s.upsert_mail_messages(&msgs_clone)).await;
        Ok(with_compact_mail_list_metadata(
            json!({
                "query": query,
                "messages": cli::mail_list_json(&page.messages, compact),
                "returned": page.messages.len(),
                "has_more": page.has_more,
                "next_cursor": page.next_cursor,
            }),
            compact,
            "search_mail",
        ))
    }
}
