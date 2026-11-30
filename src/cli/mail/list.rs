//! Mail folder listing (`outlook folders`) and message listing (`outlook mail`).

use anyhow::{bail, Result};
use serde_json::json;

use crate::{
    config::AppConfig,
    graph::GraphClient,
    models::{MailFolder, MailMessage},
    resolver,
    safe_text::sanitize_terminal_inline,
    storage::Storage,
};

use super::super::{
    format::{
        clamp_limit, cursor_scope, mail_cursor_scope, offset_page, wrap_graph_permission_error,
        CursorPos, PageCursor, FILTER_SCAN_MAX_PAGES,
    },
    runtime::{
        cli_cache_ttl_secs, is_cursor_fresh, open_runtime, open_storage_only,
        record_cli_sync_cursor, resolve_daemon_warm,
    },
};
use super::format::{load_cached_mail_list, print_mail_list_output, MailListPage};

pub(in crate::cli) fn format_mail_folders_lines(folders: &[MailFolder]) -> Vec<String> {
    let paths = crate::models::folder_display_paths(folders);
    let mut ordered: Vec<(&MailFolder, String)> = folders
        .iter()
        .map(|f| {
            let path = paths
                .get(&f.id)
                .cloned()
                .unwrap_or_else(|| f.display_name.clone());
            (f, path)
        })
        .collect();
    ordered.sort_by(|a, b| {
        a.1.to_ascii_lowercase()
            .cmp(&b.1.to_ascii_lowercase())
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    ordered
        .into_iter()
        .map(|(f, path)| {
            let wk = f
                .well_known_name
                .as_deref()
                .map(|w| format!(" [{}]", sanitize_terminal_inline(w)))
                .unwrap_or_default();
            format!(
                "{}{}  unread={}/{}  ({})",
                sanitize_terminal_inline(&path),
                wk,
                f.unread_item_count,
                f.total_item_count,
                sanitize_terminal_inline(&f.id)
            )
        })
        .collect()
}

pub(super) fn print_mail_folders_output(
    folders: &[MailFolder],
    json_out: bool,
    limit: Option<usize>,
    offset: usize,
) -> Result<()> {
    if json_out {
        let lim = limit.map(clamp_limit).unwrap_or(50);
        let scope = cursor_scope(&["folders"]);
        let (page, has_more, next_cursor) = offset_page(folders, offset, lim, &scope);
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "folders": page,
                "returned": page.len(),
                "has_more": has_more,
                "next_cursor": next_cursor,
            }))?
        );
    } else if folders.is_empty() {
        println!("No mail folders found.");
    } else {
        let lines = format_mail_folders_lines(folders);
        let take_n = limit.map(clamp_limit).unwrap_or(lines.len());
        for line in lines.into_iter().take(take_n) {
            println!("{line}");
        }
    }
    Ok(())
}

pub(super) async fn cmd_folders(
    cfg: &AppConfig,
    refresh: bool,
    offline: bool,
    cached: bool,
    json_out: bool,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<()> {
    if let Some(raw_cursor) = cursor {
        let parsed = PageCursor::parse(raw_cursor)?;
        let CursorPos::Offset(offset) = parsed.pos else {
            bail!("invalid cursor: not valid for this command");
        };
        parsed.require_scope(&cursor_scope(&["folders"]))?;
        let storage = open_storage_only(cfg)?;
        let folders = storage.list_mail_folders()?;
        return print_mail_folders_output(&folders, json_out, limit, offset);
    }

    if offline {
        let storage = open_storage_only(cfg)?;
        let folders = storage.list_mail_folders()?;
        return print_mail_folders_output(&folders, json_out, limit, 0);
    }

    let ttl = cli_cache_ttl_secs(cfg);
    let daemon_warm = resolve_daemon_warm(cfg, refresh, cached).await;
    if !refresh && (cached || daemon_warm || ttl > 0) {
        if let Ok(storage) = open_storage_only(cfg) {
            if cached || daemon_warm || is_cursor_fresh(&storage, &["cli:mail_folders"], ttl) {
                let folders = storage.list_mail_folders()?;
                if !folders.is_empty() {
                    return print_mail_folders_output(&folders, json_out, limit, 0);
                }
            }
        }
    }

    let (_auth, graph, storage) = open_runtime(cfg, true).await?;
    let cached_folders = storage.list_mail_folders()?;
    let should_fetch = refresh
        || cached_folders.is_empty()
        || (!cached && !daemon_warm && !is_cursor_fresh(&storage, &["cli:mail_folders"], ttl));
    let folders = if should_fetch {
        let (fetched, complete) = match graph.list_mail_folders_complete().await {
            Ok(items) => items,
            Err(err) => return Err(wrap_graph_permission_error(&graph, err).await),
        };
        storage.store_mail_folder_listing(&fetched, complete)?;
        if complete {
            // A partial listing leaves the cursor stale so the next call retries.
            record_cli_sync_cursor(&storage, "cli:mail_folders");
        }
        storage.list_mail_folders()?
    } else {
        cached_folders
    };

    print_mail_folders_output(&folders, json_out, limit, 0)
}

#[derive(Clone, Copy)]
struct MailListFilter {
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    limit: usize,
    full: bool,
}

impl MailListFilter {
    fn has_filter(self) -> bool {
        self.unread_only || self.flagged_only || self.focused_only
    }

    fn scope(self, folder_id: &str) -> String {
        mail_cursor_scope(
            folder_id,
            self.unread_only,
            self.flagged_only,
            self.focused_only,
        )
    }
}

fn persist_filtered_mail_page(
    storage: &Storage,
    fetched: Vec<MailMessage>,
    matched: Vec<MailMessage>,
    has_more: Option<bool>,
    next_cursor: Option<String>,
    full: bool,
) -> MailListPage {
    let _ = storage.upsert_mail_messages(&fetched);
    let messages = if full {
        matched
            .into_iter()
            .map(|m| storage.get_mail_message(&m.id).ok().flatten().unwrap_or(m))
            .collect()
    } else {
        matched
    };
    MailListPage {
        messages,
        has_more,
        next_cursor,
        sync_complete: true,
    }
}

async fn load_mail_list_cursor_page(
    cfg: &AppConfig,
    folder: &str,
    filter: MailListFilter,
    offline: bool,
    raw_cursor: &str,
) -> Result<(String, MailListPage)> {
    let parsed = PageCursor::parse(raw_cursor)?;
    if matches!(parsed.pos, CursorPos::Offset(_)) {
        bail!("invalid cursor: not valid for this command");
    }
    let storage = open_storage_only(cfg)?;
    let resolved = resolver::resolve_mail_folder_cached(&storage, folder)?;
    let scope = filter.scope(&resolved.id);
    parsed.require_scope(&scope)?;
    match parsed.pos {
        CursorPos::Cache { received_at, id } => {
            let page = load_cached_mail_list(
                &storage,
                &resolved.id,
                filter.unread_only,
                filter.flagged_only,
                filter.focused_only,
                filter.limit,
                filter.full,
                Some((&received_at, &id)),
                &scope,
            )?;
            Ok((resolved.id, page))
        }
        CursorPos::Graph { skip, url } => {
            if offline {
                bail!("invalid cursor: this cursor needs online access");
            }
            if !crate::graph::client::graph_base_owns_url(&cfg.graph_base_url, &url) {
                bail!("invalid cursor: url is not a Graph URL for this account");
            }
            drop(storage);
            let (_auth, graph, storage) = open_runtime(cfg, true).await?;
            let filtered = match graph
                .list_mail_messages_filtered_paged(
                    &resolved.id,
                    filter.unread_only,
                    filter.flagged_only,
                    filter.focused_only,
                    filter.limit,
                    true,
                    &scope,
                    Some((skip, url)),
                    Some(FILTER_SCAN_MAX_PAGES),
                )
                .await
            {
                Ok(res) => res,
                Err(err) => return Err(wrap_graph_permission_error(&graph, err).await),
            };
            Ok((
                resolved.id,
                persist_filtered_mail_page(
                    &storage,
                    filtered.fetched,
                    filtered.matched,
                    filtered.has_more,
                    filtered.next_cursor,
                    filter.full,
                ),
            ))
        }
        CursorPos::Offset(_) => bail!("invalid cursor: not valid for this command"),
    }
}

fn try_load_warm_cached_mail_list(
    cfg: &AppConfig,
    folder: &str,
    filter: MailListFilter,
    cached: bool,
    daemon_warm: bool,
    ttl: u64,
) -> Result<Option<(String, MailListPage)>> {
    let Ok(storage) = open_storage_only(cfg) else {
        return Ok(None);
    };
    let Ok(resolved) = resolver::resolve_mail_folder_cached(&storage, folder) else {
        return Ok(None);
    };
    let cli_key = format!("cli:mail:{}", resolved.id);
    let delta_key = format!("mail_delta:{}", resolved.id);
    if !(cached
        || daemon_warm
        || is_cursor_fresh(&storage, &[cli_key.as_str(), delta_key.as_str()], ttl))
    {
        return Ok(None);
    }
    let has_any_cached = !storage
        .list_mail_summaries(Some(&resolved.id), 1)?
        .is_empty();
    if !has_any_cached {
        return Ok(None);
    }
    let scope = filter.scope(&resolved.id);
    let page = load_cached_mail_list(
        &storage,
        &resolved.id,
        filter.unread_only,
        filter.flagged_only,
        filter.focused_only,
        filter.limit,
        filter.full,
        None,
        &scope,
    )?;
    Ok(Some((resolved.id, page)))
}

async fn fetch_filtered_mail_page(
    graph: &GraphClient,
    storage: &Storage,
    folder: &str,
    resolved: &mut MailFolder,
    filter: MailListFilter,
) -> Result<MailListPage> {
    let scope = filter.scope(&resolved.id);
    let filtered = match graph
        .list_mail_messages_filtered_paged(
            &resolved.id,
            filter.unread_only,
            filter.flagged_only,
            filter.focused_only,
            filter.limit,
            true,
            &scope,
            None,
            Some(FILTER_SCAN_MAX_PAGES),
        )
        .await
    {
        Ok(res) => res,
        Err(err) if resolver::is_graph_not_found_error(&err) => {
            match resolver::refresh_mail_folder_after_not_found(
                graph,
                storage,
                folder,
                &resolved.id,
            )
            .await
            {
                Ok(Some(new_folder)) => {
                    *resolved = new_folder;
                    let new_scope = filter.scope(&resolved.id);
                    match graph
                        .list_mail_messages_filtered_paged(
                            &resolved.id,
                            filter.unread_only,
                            filter.flagged_only,
                            filter.focused_only,
                            filter.limit,
                            true,
                            &new_scope,
                            None,
                            Some(FILTER_SCAN_MAX_PAGES),
                        )
                        .await
                    {
                        Ok(res) => res,
                        Err(retry_err) => {
                            return Err(wrap_graph_permission_error(graph, retry_err).await);
                        }
                    }
                }
                Ok(None) => return Err(wrap_graph_permission_error(graph, err).await),
                Err(refresh_err) => {
                    return Err(wrap_graph_permission_error(graph, refresh_err).await);
                }
            }
        }
        Err(err) => return Err(wrap_graph_permission_error(graph, err).await),
    };
    Ok(persist_filtered_mail_page(
        storage,
        filtered.fetched,
        filtered.matched,
        filtered.has_more,
        filtered.next_cursor,
        filter.full,
    ))
}

async fn sync_and_load_mail_page(
    graph: &GraphClient,
    storage: &Storage,
    folder: &str,
    resolved: &mut MailFolder,
    limit: usize,
    full: bool,
) -> Result<MailListPage> {
    let sync_res = match crate::sync::sync_mail_folder_for_listing(
        &resolved.id,
        graph,
        storage,
        limit,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(err) if resolver::is_graph_not_found_error(&err) => {
            match resolver::refresh_mail_folder_after_not_found(
                graph,
                storage,
                folder,
                &resolved.id,
            )
            .await
            {
                Ok(Some(new_folder)) => {
                    *resolved = new_folder;
                    match crate::sync::sync_mail_folder_for_listing(
                        &resolved.id,
                        graph,
                        storage,
                        limit,
                    )
                    .await
                    {
                        Ok(outcome) => outcome,
                        Err(retry_err) => {
                            return Err(wrap_graph_permission_error(graph, retry_err).await);
                        }
                    }
                }
                Ok(None) => return Err(wrap_graph_permission_error(graph, err).await),
                Err(refresh_err) => {
                    return Err(wrap_graph_permission_error(graph, refresh_err).await);
                }
            }
        }
        Err(err) => return Err(wrap_graph_permission_error(graph, err).await),
    };
    record_cli_sync_cursor(storage, &format!("cli:mail:{}", sync_res.folder_id));
    let scope = mail_cursor_scope(&sync_res.folder_id, false, false, false);
    let mut page = load_cached_mail_list(
        storage,
        &sync_res.folder_id,
        false,
        false,
        false,
        limit,
        full,
        None,
        &scope,
    )?;
    page.sync_complete = sync_res.complete;
    Ok(page)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn cmd_mail_list(
    cfg: &AppConfig,
    folder: &str,
    limit: usize,
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    refresh: bool,
    offline: bool,
    cached: bool,
    json_out: bool,
    compact: bool,
    cursor: Option<&str>,
    print_ansi: bool,
    use_pager: bool,
    theme_override: Option<&str>,
) -> Result<()> {
    let filter = MailListFilter {
        unread_only,
        flagged_only,
        focused_only,
        limit: clamp_limit(limit),
        full: json_out && !compact,
    };

    if let Some(raw_cursor) = cursor {
        let (folder_id, page) =
            load_mail_list_cursor_page(cfg, folder, filter, offline, raw_cursor).await?;
        return print_mail_list_output(
            cfg,
            folder,
            &folder_id,
            page,
            json_out,
            compact,
            print_ansi,
            use_pager,
            theme_override,
        );
    }

    if offline {
        let storage = open_storage_only(cfg)?;
        let resolved = resolver::resolve_mail_folder_cached(&storage, folder)?;
        let scope = filter.scope(&resolved.id);
        let page = load_cached_mail_list(
            &storage,
            &resolved.id,
            filter.unread_only,
            filter.flagged_only,
            filter.focused_only,
            filter.limit,
            filter.full,
            None,
            &scope,
        )?;
        return print_mail_list_output(
            cfg,
            folder,
            &resolved.id,
            page,
            json_out,
            compact,
            print_ansi,
            use_pager,
            theme_override,
        );
    }

    let ttl = cli_cache_ttl_secs(cfg);
    let daemon_warm = resolve_daemon_warm(cfg, refresh, cached).await;
    if !refresh && (cached || daemon_warm || ttl > 0) {
        if let Some((folder_id, page)) =
            try_load_warm_cached_mail_list(cfg, folder, filter, cached, daemon_warm, ttl)?
        {
            return print_mail_list_output(
                cfg,
                folder,
                &folder_id,
                page,
                json_out,
                compact,
                print_ansi,
                use_pager,
                theme_override,
            );
        }
    }

    let (_auth, graph, storage) = open_runtime(cfg, true).await?;
    let mut resolved = match resolver::resolve_mail_folder(&graph, &storage, folder, false).await {
        Ok(f) => f,
        Err(err) => return Err(wrap_graph_permission_error(&graph, err).await),
    };

    let has_any_cached = !storage
        .list_mail_summaries(Some(&resolved.id), 1)?
        .is_empty();
    let cli_key = format!("cli:mail:{}", resolved.id);
    let delta_key = format!("mail_delta:{}", resolved.id);
    let should_fetch = refresh
        || !has_any_cached
        || (!cached
            && !daemon_warm
            && !is_cursor_fresh(&storage, &[cli_key.as_str(), delta_key.as_str()], ttl));
    let page = if should_fetch {
        if filter.has_filter() {
            fetch_filtered_mail_page(&graph, &storage, folder, &mut resolved, filter).await?
        } else {
            sync_and_load_mail_page(
                &graph,
                &storage,
                folder,
                &mut resolved,
                filter.limit,
                filter.full,
            )
            .await?
        }
    } else {
        let scope = filter.scope(&resolved.id);
        load_cached_mail_list(
            &storage,
            &resolved.id,
            filter.unread_only,
            filter.flagged_only,
            filter.focused_only,
            filter.limit,
            filter.full,
            None,
            &scope,
        )?
    };

    print_mail_list_output(
        cfg,
        folder,
        &resolved.id,
        page,
        json_out,
        compact,
        print_ansi,
        use_pager,
        theme_override,
    )
}
