//! Mail reading (`outlook read`), attachment download (`outlook download`), and search (`outlook search`).

use std::path::Path;

use anyhow::{bail, Result};
use serde_json::json;

use crate::{
    config::AppConfig,
    graph::GraphClient,
    img_preview,
    models::{MailMessage, MailSearchHit},
    resolver,
    safe_text::sanitize_terminal_inline,
    storage::Storage,
};

use super::super::{
    format::{
        clamp_limit, cursor_scope, format_downloaded_attachment_json, load_mail_attachment_bytes,
        select_mail_attachment, wrap_graph_permission_error, CursorPos, PageCursor,
    },
    runtime::{
        default_preview_dimensions, open_runtime, open_storage_only, print_rendered_preview,
    },
};
use super::format::{
    mail_list_json, mail_read_json, print_mail_read_ansi, print_mail_read_text, Surface,
};

pub(in crate::cli) async fn load_mail_message(
    storage: &Storage,
    graph: &GraphClient,
    mail_id: &str,
    offline: bool,
) -> Result<MailMessage> {
    if offline {
        if let Some(exact) = storage.get_mail_message(mail_id)? {
            return Ok(exact);
        }
        let cached = storage.list_mail_messages(None, false, false, false, 2_000)?;
        return resolver::resolve_mail_message_from_slice(&cached, mail_id);
    }
    let msg = match graph.get_mail_message(mail_id).await {
        Ok(m) => m,
        Err(err) => return Err(wrap_graph_permission_error(graph, err).await),
    };
    let _ = storage.upsert_mail_messages(std::slice::from_ref(&msg));
    Ok(msg)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn cmd_mail_read(
    cfg: &AppConfig,
    mail_id: &str,
    raw_html: bool,
    mark_read: bool,
    preview_images: bool,
    offline: bool,
    cached: bool,
    json_out: bool,
    compact: bool,
    print_ansi: bool,
    use_pager: bool,
    theme_override: Option<&str>,
) -> Result<()> {
    if offline && !preview_images {
        let storage = open_storage_only(cfg)?;
        let msg = if let Some(exact) = storage.get_mail_message(mail_id)? {
            exact
        } else {
            let all = storage.list_mail_messages(None, false, false, false, 2_000)?;
            resolver::resolve_mail_message_from_slice(&all, mail_id)?
        };
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&mail_read_json(&msg, compact, Surface::Cli))?
            );
        } else if print_ansi {
            print_mail_read_ansi(cfg, &msg, raw_html, use_pager, theme_override)?;
        } else {
            print_mail_read_text(&msg, raw_html);
        }
        return Ok(());
    }

    if !offline && cached && !mark_read && !preview_images {
        if let Ok(storage) = open_storage_only(cfg) {
            if let Some(msg) = storage.get_mail_message(mail_id)? {
                if msg.body_loaded {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&mail_read_json(
                                &msg,
                                compact,
                                Surface::Cli
                            ))?
                        );
                    } else if print_ansi {
                        print_mail_read_ansi(cfg, &msg, raw_html, use_pager, theme_override)?;
                    } else {
                        print_mail_read_text(&msg, raw_html);
                    }
                    return Ok(());
                }
            }
        }
    }

    let (_auth, graph, storage) = open_runtime(cfg, !offline).await?;
    let mut msg = load_mail_message(&storage, &graph, mail_id, offline).await?;

    if !offline && mark_read && !msg.is_read {
        if let Err(err) = graph.set_mail_read(&msg.id, true).await {
            return Err(wrap_graph_permission_error(&graph, err).await);
        }
        msg.is_read = true;
        let _ = storage.set_mail_read_local(&msg.id, true);
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&mail_read_json(&msg, compact, Surface::Cli))?
        );
        return Ok(());
    }

    if print_ansi {
        print_mail_read_ansi(cfg, &msg, raw_html, use_pager, theme_override)?;
    } else {
        print_mail_read_text(&msg, raw_html);
    }

    if preview_images {
        let (cols, rows) = default_preview_dimensions(None, None);
        for att in &msg.attachments {
            if img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name)) {
                match load_mail_attachment_bytes(&graph, &msg.id, att, offline).await {
                    Ok((_name, _ct, bytes)) => {
                        match img_preview::render_ansi_stdout_with_pref(
                            &bytes,
                            cols,
                            rows,
                            cfg.image_protocol,
                        ) {
                            Ok(rendered) => {
                                println!(
                                    "\n[Image preview: {}]",
                                    sanitize_terminal_inline(&att.name)
                                );
                                print_rendered_preview(&rendered)?;
                            }
                            Err(err) => {
                                eprintln!(
                                    "Image render failed ({}): {err:#}",
                                    sanitize_terminal_inline(&att.name)
                                );
                            }
                        }
                    }
                    Err(err) => eprintln!(
                        "Attachment fetch failed ({}): {err:#}",
                        sanitize_terminal_inline(&att.name)
                    ),
                }
            }
        }
    }

    Ok(())
}

pub(super) async fn cmd_mail_download(
    cfg: &AppConfig,
    mail_id: &str,
    attachment_selector: Option<&str>,
    dir: Option<&Path>,
    offline: bool,
    json_out: bool,
) -> Result<()> {
    let (_auth, graph, storage) = open_runtime(cfg, !offline).await?;
    let mail = load_mail_message(&storage, &graph, mail_id, offline).await?;
    let att = select_mail_attachment(&mail, None, attachment_selector)?;
    if offline {
        let _ = load_mail_attachment_bytes(&graph, &mail.id, att, true).await?;
    }

    let out_dir = dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| cfg.resolved_download_dir());
    let downloaded = graph
        .download_mail_attachment(&mail.id, att, &out_dir)
        .await?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&format_downloaded_attachment_json(
                &mail.id,
                att,
                &downloaded,
            ))?
        );
    } else {
        println!(
            "Downloaded attachment: {} ({} bytes)",
            downloaded.path.display(),
            downloaded.bytes_written
        );
    }
    Ok(())
}

type SearchPaging = Option<(bool, Option<String>)>;

async fn search_mail_remote_cursor(
    cfg: &AppConfig,
    query: &str,
    folder: Option<&str>,
    limit: usize,
    raw_cursor: &str,
) -> Result<(Vec<MailSearchHit>, Vec<MailMessage>, SearchPaging)> {
    let parsed = PageCursor::parse(raw_cursor)?;
    if !matches!(parsed.pos, CursorPos::Graph { .. }) {
        bail!("invalid cursor: not valid for this command");
    }
    let folder_filter = match folder.map(str::trim).filter(|s| !s.is_empty()) {
        Some(f) => {
            let storage = open_storage_only(cfg)?;
            Some(resolver::resolve_mail_folder_cached(&storage, f)?.id)
        }
        None => None,
    };
    let scope = cursor_scope(&[
        "search",
        folder_filter.as_deref().unwrap_or(""),
        query.trim(),
    ]);
    parsed.require_scope(&scope)?;
    let CursorPos::Graph { skip, url } = parsed.pos else {
        bail!("invalid cursor: not valid for this command");
    };
    if !crate::graph::client::graph_base_owns_url(&cfg.graph_base_url, &url) {
        bail!("invalid cursor: url is not a Graph URL for this account");
    }
    let (_auth, graph, storage) = open_runtime(cfg, true).await?;
    let page = match graph
        .search_mail_remote_paged(
            query,
            folder_filter.as_deref(),
            limit,
            &scope,
            Some((skip, url)),
        )
        .await
    {
        Ok(p) => p,
        Err(err) => return Err(wrap_graph_permission_error(&graph, err).await),
    };
    let _ = storage.upsert_mail_messages(&page.messages);
    Ok((
        Vec::new(),
        page.messages,
        Some((page.has_more, page.next_cursor)),
    ))
}

fn print_mail_search_output(
    query: &str,
    hits: &[MailSearchHit],
    remote_messages: &[MailMessage],
    remote_paging: SearchPaging,
    json_out: bool,
    compact: bool,
) -> Result<()> {
    if json_out {
        let remote_json = mail_list_json(remote_messages, compact);
        let payload = if let Some((has_more, next_cursor)) = remote_paging {
            json!({
                "query": query,
                "hits": hits,
                "remote": remote_json,
                "returned": remote_messages.len(),
                "has_more": has_more,
                "next_cursor": next_cursor,
            })
        } else {
            json!({
                "query": query,
                "hits": hits,
                "remote": remote_json,
            })
        };
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if hits.is_empty() && remote_messages.is_empty() {
        println!(
            "No mail messages matching '{}'.",
            sanitize_terminal_inline(query)
        );
    } else {
        for hit in hits {
            println!(
                "[local][{}] {} | {}: {} ({})",
                sanitize_terminal_inline(&hit.received_at),
                sanitize_terminal_inline(&hit.from_display),
                sanitize_terminal_inline(&hit.subject),
                sanitize_terminal_inline(&hit.snippet),
                sanitize_terminal_inline(&hit.id)
            );
        }
        for msg in remote_messages {
            println!(
                "[remote][{}] {} | {} ({})",
                sanitize_terminal_inline(&msg.received_at),
                sanitize_terminal_inline(&msg.from_display()),
                sanitize_terminal_inline(msg.effective_subject()),
                sanitize_terminal_inline(&msg.id)
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn cmd_mail_search(
    cfg: &AppConfig,
    query: &str,
    folder: Option<&str>,
    remote: bool,
    limit: usize,
    json_out: bool,
    compact: bool,
    cursor: Option<&str>,
) -> Result<()> {
    if query.trim().is_empty() {
        bail!("Search query is empty.");
    }
    let limit = clamp_limit(limit);
    let (hits, remote_messages, remote_paging) = if !remote {
        let storage = open_storage_only(cfg)?;
        let folder_filter = match folder.map(str::trim).filter(|s| !s.is_empty()) {
            Some(f) => Some(resolver::resolve_mail_folder_cached(&storage, f)?.id),
            None => None,
        };
        let hits = storage.search_mail(query, folder_filter.as_deref(), limit)?;
        (hits, Vec::new(), None)
    } else if let Some(raw_cursor) = cursor {
        search_mail_remote_cursor(cfg, query, folder, limit, raw_cursor).await?
    } else {
        let (_auth, graph, storage) = open_runtime(cfg, true).await?;
        let folder_filter = match folder.map(str::trim).filter(|s| !s.is_empty()) {
            Some(f) => Some(
                resolver::resolve_mail_folder(&graph, &storage, f, false)
                    .await?
                    .id,
            ),
            None => None,
        };
        let hits = storage.search_mail(query, folder_filter.as_deref(), limit)?;
        let scope = cursor_scope(&[
            "search",
            folder_filter.as_deref().unwrap_or(""),
            query.trim(),
        ]);
        let page = match graph
            .search_mail_remote_paged(query, folder_filter.as_deref(), limit, &scope, None)
            .await
        {
            Ok(p) => p,
            Err(err) => return Err(wrap_graph_permission_error(&graph, err).await),
        };
        let _ = storage.upsert_mail_messages(&page.messages);
        (hits, page.messages, Some((page.has_more, page.next_cursor)))
    };

    print_mail_search_output(
        query,
        &hits,
        &remote_messages,
        remote_paging,
        json_out,
        compact,
    )
}
