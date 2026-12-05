//! Mail folder and message listing MCP handlers (`list_mail_folders`, `list_messages`).

use serde_json::{json, Value};

use crate::{
    cli,
    config::AppConfig,
    graph::GraphClient,
    models::{MailFolder, MailMessage},
    resolver,
    storage::Storage,
};

use super::super::{
    args::{err_msg, format_error, Args},
    context::{map_graph_err, map_graph_result, resolve_mail_folder_mcp, with_storage},
};
use super::format::with_compact_mail_list_metadata;

pub(in crate::mcp) async fn handle_list_mail_folders(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let offline = args
        .optional_bool("offline")
        .map_err(err_msg)?
        .unwrap_or(false);
    let refresh = args
        .optional_bool("refresh")
        .map_err(err_msg)?
        .unwrap_or(false);
    let limit = args.bounded_usize("limit", 50, 1, 200).map_err(err_msg)?;
    let cursor = args.optional_str("cursor").map_err(err_msg)?;
    if cursor.is_some() && refresh {
        return Err("cursor cannot be combined with refresh".to_string());
    }
    let scope = cli::cursor_scope(&["folders"]);
    let mut partial = false;
    let (folders, offset) = if let Some(raw_cursor) = cursor {
        let parsed = cli::PageCursor::parse(&raw_cursor).map_err(format_error)?;
        let cli::CursorPos::Offset(offset) = parsed.pos else {
            return Err("invalid cursor: not valid for this command".to_string());
        };
        parsed.require_scope(&scope).map_err(format_error)?;
        let cached = with_storage(storage, |s| s.list_mail_folders())
            .await
            .map_err(format_error)?;
        (cached, offset)
    } else {
        let ttl = cli::cli_cache_ttl_secs(config);
        let (cached, fresh) = with_storage(storage, move |s| {
            let folders = s.list_mail_folders()?;
            let is_fresh = cli::is_cursor_fresh(s, &["cli:mail_folders"], ttl);
            Ok((folders, is_fresh))
        })
        .await
        .map_err(format_error)?;
        let folders = if !offline && (refresh || cached.is_empty() || !fresh) {
            let (fetched, complete) =
                map_graph_result(graph, graph.list_mail_folders_complete().await).await?;
            partial = !complete;
            with_storage(storage, move |s| {
                s.store_mail_folder_listing(&fetched, complete)?;
                if complete {
                    cli::record_cli_sync_cursor(s, "cli:mail_folders");
                }
                s.list_mail_folders()
            })
            .await
            .map_err(format_error)?
        } else {
            cached
        };
        (folders, 0)
    };
    let (page, has_more, next_cursor) = cli::offset_page(&folders, offset, limit, &scope);
    let mut out = json!({
        "folders": page,
        "returned": page.len(),
        "has_more": has_more,
        "next_cursor": next_cursor,
    });
    if partial {
        out["warnings"] = json!([cli::PARTIAL_FOLDERS_WARNING]);
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct ListMessagesOptions {
    limit: usize,
    unread: bool,
    flagged: bool,
    focused: bool,
    offline: bool,
    compact: bool,
}

impl ListMessagesOptions {
    fn has_filter(self) -> bool {
        self.unread || self.flagged || self.focused
    }

    fn scope(self, folder_id: &str) -> String {
        cli::mail_cursor_scope(folder_id, self.unread, self.flagged, self.focused)
    }
}

async fn persist_filtered_mail_page(
    storage: &Storage,
    fetched: Vec<MailMessage>,
    matched: Vec<MailMessage>,
    has_more: Option<bool>,
    next_cursor: Option<String>,
    compact: bool,
) -> Result<cli::MailListPage, String> {
    let messages = with_storage(storage, move |s| {
        s.upsert_mail_messages(&fetched)?;
        if !compact {
            Ok(matched
                .into_iter()
                .map(|m| s.get_mail_message(&m.id).ok().flatten().unwrap_or(m))
                .collect())
        } else {
            Ok(matched)
        }
    })
    .await
    .map_err(format_error)?;
    Ok(cli::MailListPage {
        messages,
        has_more,
        next_cursor,
        sync_complete: true,
    })
}

async fn handle_list_messages_cursor(
    graph: &GraphClient,
    storage: &Storage,
    folder: &str,
    opts: ListMessagesOptions,
    raw_cursor: &str,
) -> Result<Value, String> {
    let parsed = cli::PageCursor::parse(raw_cursor).map_err(format_error)?;
    if matches!(parsed.pos, cli::CursorPos::Offset(_)) {
        return Err("invalid cursor: not valid for this command".to_string());
    }
    let q = folder.to_string();
    let resolved = with_storage(storage, move |s| {
        resolver::resolve_mail_folder_cached(s, &q)
    })
    .await
    .map_err(format_error)?;
    let scope = opts.scope(&resolved.id);
    parsed.require_scope(&scope).map_err(format_error)?;

    let page = match parsed.pos {
        cli::CursorPos::Cache { received_at, id } => {
            let fid = resolved.id.clone();
            let scope_clone = scope.clone();
            with_storage(storage, move |s| {
                cli::load_cached_mail_list(
                    s,
                    &fid,
                    opts.unread,
                    opts.flagged,
                    opts.focused,
                    opts.limit,
                    !opts.compact,
                    Some((&received_at, &id)),
                    &scope_clone,
                )
            })
            .await
            .map_err(format_error)?
        }
        cli::CursorPos::Graph { skip, url } => {
            if opts.offline {
                return Err("invalid cursor: this cursor needs online access".to_string());
            }
            if !graph.owns_url(&url) {
                return Err("invalid cursor: url is not a Graph URL for this account".to_string());
            }
            let filtered = map_graph_result(
                graph,
                graph
                    .list_mail_messages_filtered_paged(
                        &resolved.id,
                        opts.unread,
                        opts.flagged,
                        opts.focused,
                        opts.limit,
                        true,
                        &scope,
                        Some((skip, url)),
                        Some(cli::FILTER_SCAN_MAX_PAGES),
                    )
                    .await,
            )
            .await?;
            persist_filtered_mail_page(
                storage,
                filtered.fetched,
                filtered.matched,
                filtered.has_more,
                filtered.next_cursor,
                opts.compact,
            )
            .await?
        }
        cli::CursorPos::Offset(_) => {
            return Err("invalid cursor: not valid for this command".to_string());
        }
    };

    Ok(with_compact_mail_list_metadata(
        json!({
            "folder": resolved,
            "messages": cli::mail_list_json(&page.messages, opts.compact),
            "returned": page.messages.len(),
            "has_more": page.has_more,
            "next_cursor": page.next_cursor,
        }),
        opts.compact,
        "list_messages",
    ))
}

async fn fetch_filtered_messages(
    graph: &GraphClient,
    storage: &Storage,
    folder: &str,
    resolved: &mut MailFolder,
    opts: ListMessagesOptions,
) -> Result<cli::MailListPage, String> {
    let scope = opts.scope(&resolved.id);
    let filtered = match graph
        .list_mail_messages_filtered_paged(
            &resolved.id,
            opts.unread,
            opts.flagged,
            opts.focused,
            opts.limit,
            true,
            &scope,
            None,
            Some(cli::FILTER_SCAN_MAX_PAGES),
        )
        .await
    {
        Ok(res) => res,
        Err(err) if resolver::is_graph_not_found_error(&err) => {
            match map_graph_result(
                graph,
                resolver::refresh_mail_folder_after_not_found(graph, storage, folder, &resolved.id)
                    .await,
            )
            .await?
            {
                Some(new_folder) => {
                    *resolved = new_folder;
                    let new_scope = opts.scope(&resolved.id);
                    map_graph_result(
                        graph,
                        graph
                            .list_mail_messages_filtered_paged(
                                &resolved.id,
                                opts.unread,
                                opts.flagged,
                                opts.focused,
                                opts.limit,
                                true,
                                &new_scope,
                                None,
                                Some(cli::FILTER_SCAN_MAX_PAGES),
                            )
                            .await,
                    )
                    .await?
                }
                None => return Err(map_graph_err(graph, err).await),
            }
        }
        Err(err) => return Err(map_graph_err(graph, err).await),
    };
    persist_filtered_mail_page(
        storage,
        filtered.fetched,
        filtered.matched,
        filtered.has_more,
        filtered.next_cursor,
        opts.compact,
    )
    .await
}

async fn sync_and_load_messages(
    graph: &GraphClient,
    storage: &Storage,
    folder: &str,
    resolved: &mut MailFolder,
    opts: ListMessagesOptions,
) -> Result<cli::MailListPage, String> {
    let outcome =
        match crate::sync::sync_mail_folder_for_listing(&resolved.id, graph, storage, opts.limit)
            .await
        {
            Ok(o) => o,
            Err(err) if resolver::is_graph_not_found_error(&err) => {
                match map_graph_result(
                    graph,
                    resolver::refresh_mail_folder_after_not_found(
                        graph,
                        storage,
                        folder,
                        &resolved.id,
                    )
                    .await,
                )
                .await?
                {
                    Some(new_folder) => {
                        *resolved = new_folder;
                        map_graph_result(
                            graph,
                            crate::sync::sync_mail_folder_for_listing(
                                &resolved.id,
                                graph,
                                storage,
                                opts.limit,
                            )
                            .await,
                        )
                        .await?
                    }
                    None => return Err(map_graph_err(graph, err).await),
                }
            }
            Err(err) => return Err(map_graph_err(graph, err).await),
        };
    let fid = outcome.folder_id;
    let sync_complete = outcome.complete;
    let scope = cli::mail_cursor_scope(&fid, false, false, false);
    let mut page = with_storage(storage, move |s| {
        cli::record_cli_sync_cursor(s, &format!("cli:mail:{fid}"));
        cli::load_cached_mail_list(
            s,
            &fid,
            false,
            false,
            false,
            opts.limit,
            !opts.compact,
            None,
            &scope,
        )
    })
    .await
    .map_err(format_error)?;
    page.sync_complete = sync_complete;
    Ok(page)
}

pub(in crate::mcp) async fn handle_list_messages(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let folder = args
        .optional_str("folder")
        .map_err(err_msg)?
        .unwrap_or_else(|| "inbox".to_string());
    let opts = ListMessagesOptions {
        limit: cli::clamp_limit(args.bounded_usize("limit", 25, 1, 200).map_err(err_msg)?),
        unread: args
            .optional_bool("unread")
            .map_err(err_msg)?
            .unwrap_or(false),
        flagged: args
            .optional_bool("flagged")
            .map_err(err_msg)?
            .unwrap_or(false),
        focused: args
            .optional_bool("focused")
            .map_err(err_msg)?
            .unwrap_or(false),
        offline: args
            .optional_bool("offline")
            .map_err(err_msg)?
            .unwrap_or(false),
        compact: args
            .optional_bool("compact")
            .map_err(err_msg)?
            .unwrap_or(true),
    };
    let cursor = args.optional_str("cursor").map_err(err_msg)?;
    let refresh = args.optional_bool("refresh").map_err(err_msg)? == Some(true);

    if let Some(raw_cursor) = cursor {
        return handle_list_messages_cursor(graph, storage, &folder, opts, &raw_cursor).await;
    }

    let mut resolved = resolve_mail_folder_mcp(storage, graph, &folder, opts.offline).await?;
    let ttl = cli::cli_cache_ttl_secs(config);
    let fid = resolved.id.clone();
    let fresh = !refresh
        && with_storage(storage, move |s| Ok(cli::mail_cache_fresh(s, &fid, ttl)))
            .await
            .unwrap_or(false);

    let page = if opts.offline || fresh {
        let fid = resolved.id.clone();
        let scope = opts.scope(&fid);
        with_storage(storage, move |s| {
            cli::load_cached_mail_list(
                s,
                &fid,
                opts.unread,
                opts.flagged,
                opts.focused,
                opts.limit,
                !opts.compact,
                None,
                &scope,
            )
        })
        .await
        .map_err(format_error)?
    } else if opts.has_filter() {
        fetch_filtered_messages(graph, storage, &folder, &mut resolved, opts).await?
    } else {
        sync_and_load_messages(graph, storage, &folder, &mut resolved, opts).await?
    };

    Ok(with_compact_mail_list_metadata(
        cli::with_sync_complete_marker(
            json!({
                "folder": resolved,
                "messages": cli::mail_list_json(&page.messages, opts.compact),
                "returned": page.messages.len(),
                "has_more": page.has_more,
                "next_cursor": page.next_cursor,
            }),
            page.sync_complete,
        ),
        opts.compact,
        "list_messages",
    ))
}
