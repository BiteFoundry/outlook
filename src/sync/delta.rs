use std::collections::HashSet;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::{
    graph::GraphClient,
    models::{CoreEvent, MailMessage, NotificationCandidate, SyncCursor},
    storage::Storage,
};

use super::{
    find_new_unread_mail_candidate, is_expired_delta_error, run_storage, HISTORY_EOF_MARKER,
};

#[derive(Debug, Clone)]
pub struct MailFolderSyncOutcome {
    pub folder_id: String,
    pub changed_rows: usize,
    pub deleted_rows: usize,
    /// `false` when a first (full) delta bootstrap stopped at the caller's page budget before
    /// reaching the terminal `@odata.deltaLink`. Always `true` for unbounded callers.
    pub complete: bool,
    /// The run continued an earlier budget-limited bootstrap instead of starting a new round.
    pub(crate) resumed: bool,
}

/// Page budget for a first (full) delta bootstrap started by a one-shot listing (CLI, MCP, HTTP).
/// At the default page size of 50 this covers folders of about 2,000 messages in a single call.
pub(crate) const INTERACTIVE_DELTA_MAX_PAGES: usize = 40;

/// Cursor scope holding the `@odata.nextLink` at which a budget-limited bootstrap stopped.
fn mail_delta_resume_scope(real_folder_id: &str) -> String {
    format!("mail_delta_resume:{real_folder_id}")
}

async fn store_mail_delta_resume_link(storage: &Storage, scope: &str, link: Option<String>) {
    let scope_key = scope.to_string();
    let _ = run_storage(storage, move |st| {
        st.upsert_sync_cursor(&SyncCursor {
            scope_key,
            delta_link: link,
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
    })
    .await;
}

pub(crate) async fn resolve_canonical_folder_id(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
) -> (String, Option<String>) {
    let trimmed = folder_id.trim();
    let wk_alias = crate::resolver::canonical_well_known_folder(trimmed).map(str::to_string);

    let q_local = trimmed.to_string();
    if let Ok(Ok(found)) = run_storage(storage, move |st| {
        let folders = st.list_mail_folders()?;
        Ok(crate::resolver::resolve_mail_folder_from_slice(
            &folders, &q_local,
        ))
    })
    .await
    {
        return (found.id, found.well_known_name.or(wk_alias));
    }

    if let Ok((folders, complete)) = graph.list_mail_folders_complete().await {
        let folders_for_db = folders.clone();
        let _ = run_storage(storage, move |st| {
            st.store_mail_folder_listing(&folders_for_db, complete)
        })
        .await;
        if let Ok(found) = crate::resolver::resolve_mail_folder_from_slice(&folders, trimmed) {
            return (found.id, found.well_known_name.or(wk_alias));
        }
    }

    (trimmed.to_string(), wk_alias)
}

fn normalize_incoming_folder_ids(messages: &mut [MailMessage], real_folder_id: &str) {
    for msg in messages {
        if msg
            .folder_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            msg.folder_id = Some(real_folder_id.to_string());
        }
    }
}

async fn sync_mail_folder_first_page(
    real_folder_id: &str,
    had_initial: bool,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: Option<&mpsc::UnboundedSender<CoreEvent>>,
) -> Result<()> {
    let (mut page_msgs, next_link) = graph
        .list_mail_messages_page(real_folder_id, 50, None, true)
        .await?;
    normalize_incoming_folder_ids(&mut page_msgs, real_folder_id);
    let fid_clone = real_folder_id.to_string();
    let hist_scope = format!("mail_history:{real_folder_id}");
    let (changed_rows, notify_candidate, stored_msgs) = run_storage(storage, move |st| {
        let notify = if had_initial {
            find_new_unread_mail_candidate(&fid_clone, st, &page_msgs)
        } else {
            None
        };
        let changed = st.upsert_mail_messages(&page_msgs)?;
        if st.get_sync_cursor(&hist_scope)?.is_none() {
            st.upsert_sync_cursor(&SyncCursor {
                scope_key: hist_scope,
                delta_link: None,
                history_next_link: next_link.or_else(|| Some(HISTORY_EOF_MARKER.to_string())),
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })?;
        }
        let list = st.list_mail_summaries_filtered(Some(&fid_clone), false, false, false, 150)?;
        Ok((changed, notify, list))
    })
    .await?;

    if let Some(tx) = event_tx {
        if changed_rows > 0 || !had_initial {
            let _ = tx.send(CoreEvent::MailMessagesUpdated {
                folder_id: real_folder_id.to_string(),
                messages: stored_msgs,
                notify_candidate,
            });
        }
    }
    Ok(())
}

/// Synchronizes a single mail folder using per-folder Microsoft Graph `/messages/delta`:
/// - Always resolves well-known aliases (`"inbox"`, etc.) to the real Graph folder ID.
/// - Preserves fast first-page display when bootstrapping an uncached folder in interactive mode.
/// - Streams header-only delta pages to SQLite without an arbitrary page cap (guarding against
///   cyclic/repeated `@odata.nextLink`), never drops prior cached rows on partial/error runs,
///   reconciles missing rows strictly for this folder only upon reaching the terminal
///   `@odata.deltaLink`, and commits the terminal page + reconciliation + cursor atomically.
pub async fn sync_mail_folder_delta(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: Option<&mpsc::UnboundedSender<CoreEvent>>,
    is_periodic: bool,
) -> Result<MailFolderSyncOutcome> {
    sync_mail_folder_delta_with_page_size(folder_id, graph, storage, event_tx, is_periodic, 50)
        .await
}

pub(crate) async fn sync_mail_folder_delta_with_page_size(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: Option<&mpsc::UnboundedSender<CoreEvent>>,
    is_periodic: bool,
    page_size: usize,
) -> Result<MailFolderSyncOutcome> {
    sync_mail_folder_delta_impl(
        folder_id,
        graph,
        storage,
        event_tx,
        is_periodic,
        page_size,
        None,
    )
    .await
}

/// Folder sync for a one-shot listing (CLI, MCP, HTTP) that must answer in bounded time.
///
/// An incremental sync (a delta link exists) runs to the end as usual. A first sync stops after
/// [`INTERACTIVE_DELTA_MAX_PAGES`] delta pages, keeps what it fetched, and remembers where it stopped;
/// the next listing of the same folder continues from there, so a large folder is bootstrapped over a
/// few calls instead of stalling the first one. While the bootstrap is unfinished (`complete == false`)
/// the newest `limit` messages are fetched with a plain listing, because delta pages arrive in no
/// guaranteed order and the cached rows alone may not hold the head of the folder.
pub(crate) async fn sync_mail_folder_for_listing(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    limit: usize,
) -> Result<MailFolderSyncOutcome> {
    sync_mail_folder_for_listing_with_budget(
        folder_id,
        graph,
        storage,
        limit,
        50,
        INTERACTIVE_DELTA_MAX_PAGES,
    )
    .await
}

pub(crate) async fn sync_mail_folder_for_listing_with_budget(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    limit: usize,
    page_size: usize,
    max_pages: usize,
) -> Result<MailFolderSyncOutcome> {
    let mut outcome = sync_mail_folder_delta_impl(
        folder_id,
        graph,
        storage,
        None,
        false,
        page_size,
        Some(max_pages),
    )
    .await?;

    if outcome.complete && outcome.resumed {
        // The resumed round describes the folder as of the call that started it. The delta link is
        // saved now, so one incremental request picks up everything that changed since.
        if let Ok(follow_up) = sync_mail_folder_delta_impl(
            &outcome.folder_id,
            graph,
            storage,
            None,
            false,
            page_size,
            Some(max_pages),
        )
        .await
        {
            outcome.changed_rows += follow_up.changed_rows;
            outcome.deleted_rows += follow_up.deleted_rows;
        }
    }

    if !outcome.complete {
        let mut newest = graph
            .list_mail_messages(&outcome.folder_id, limit.max(1), true)
            .await?;
        normalize_incoming_folder_ids(&mut newest, &outcome.folder_id);
        outcome.changed_rows +=
            run_storage(storage, move |st| st.upsert_mail_messages(&newest)).await?;
    }
    Ok(outcome)
}

struct DeltaBootstrapState {
    had_initial: bool,
    existing_delta_link: Option<String>,
    saved_resume_link: Option<String>,
    hist_link: Option<String>,
}

async fn load_mail_delta_bootstrap_state(
    real_folder_id: &str,
    folder_alias: Option<&str>,
    scope_key: &str,
    resume_scope: &str,
    storage: &Storage,
) -> Result<DeltaBootstrapState> {
    let resume_scope_for_read = resume_scope.to_string();
    let scope_for_read = scope_key.to_string();
    let fid_for_read = real_folder_id.to_string();
    let alias_for_read = folder_alias.map(str::to_string);
    let (prev_cursor, existing_count, saved_resume_link) = run_storage(storage, move |st| {
        let mut cursor = st.get_sync_cursor(&scope_for_read)?;
        if cursor
            .as_ref()
            .and_then(|c| c.delta_link.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            if let Some(ref alias) = alias_for_read {
                if !alias.eq_ignore_ascii_case(&fid_for_read) {
                    if let Some(alias_cur) = st.get_sync_cursor(&format!("mail_delta:{alias}"))? {
                        if alias_cur
                            .delta_link
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_some()
                        {
                            cursor = Some(alias_cur);
                        }
                    }
                }
            }
        }
        let summaries = st.list_mail_summaries(Some(&fid_for_read), 1)?;
        let resume_link = st
            .get_sync_cursor(&resume_scope_for_read)?
            .and_then(|c| c.delta_link)
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty());
        Ok((cursor, summaries.len(), resume_link))
    })
    .await?;

    let had_initial = prev_cursor.is_some() || existing_count > 0;
    let existing_delta_link = prev_cursor
        .as_ref()
        .and_then(|c| c.delta_link.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let hist_link = prev_cursor
        .as_ref()
        .and_then(|c| c.history_next_link.clone());

    Ok(DeltaBootstrapState {
        had_initial,
        existing_delta_link,
        saved_resume_link,
        hist_link,
    })
}

async fn clear_expired_delta_cursors(
    storage: &Storage,
    scope_key: &str,
    hist_link: Option<String>,
    resume_scope: &str,
    clear_resume: bool,
) {
    // Persist cleared expired cursor immediately so an interrupted re-bootstrap
    // retries a full delta instead of replaying the dead token.
    let expired_scope = scope_key.to_string();
    let _ = run_storage(storage, move |st| {
        st.upsert_sync_cursor(&SyncCursor {
            scope_key: expired_scope,
            delta_link: None,
            history_next_link: hist_link,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
    })
    .await;
    if clear_resume {
        store_mail_delta_resume_link(storage, resume_scope, None).await;
    }
}

async fn apply_intermediate_delta_page(
    storage: &Storage,
    real_folder_id: &str,
    folder_alias: Option<&str>,
    incoming: Vec<MailMessage>,
    removed: Vec<String>,
    need_notify: bool,
) -> Result<(usize, usize, Option<NotificationCandidate>)> {
    let fid_p = real_folder_id.to_string();
    let alias_p = folder_alias.map(str::to_string);
    run_storage(storage, move |st| {
        let cand = if need_notify {
            find_new_unread_mail_candidate(&fid_p, st, &incoming)
        } else {
            None
        };
        let (c, d) =
            st.apply_mail_folder_delta_page(&fid_p, alias_p.as_deref(), &incoming, &removed)?;
        Ok((c, d, cand))
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn apply_terminal_delta_page(
    storage: &Storage,
    real_folder_id: &str,
    folder_alias: Option<&str>,
    scope_key: &str,
    hist_link: Option<String>,
    existing_delta_link: Option<&str>,
    is_full_bootstrap: bool,
    page: crate::graph::mail::MailDeltaPage,
    reconcile_seen: Option<HashSet<String>>,
    need_notify: bool,
) -> Result<(usize, usize, Option<NotificationCandidate>)> {
    let delta_complete = page.delta_link.is_some();
    let final_reconcile = if is_full_bootstrap && delta_complete {
        reconcile_seen
    } else {
        None
    };
    // Only advance the delta cursor when delta ran to completion; if malformed/truncated
    // (no deltaLink), preserve the prior valid delta_link (or None during bootstrap).
    let effective_delta = if delta_complete {
        page.delta_link
    } else if is_full_bootstrap {
        None
    } else {
        existing_delta_link.map(str::to_string)
    };

    let fid_clone = real_folder_id.to_string();
    let alias_clone = folder_alias.map(str::to_string);
    let incoming_final = page.upserted;
    let removed_final = page.removed_ids;
    let cursor = SyncCursor {
        scope_key: scope_key.to_string(),
        delta_link: effective_delta,
        history_next_link: hist_link,
        last_synced_at: chrono::Utc::now().to_rfc3339(),
    };

    run_storage(storage, move |st| {
        let cand = if need_notify {
            find_new_unread_mail_candidate(&fid_clone, st, &incoming_final)
        } else {
            None
        };
        let (c, d) = st.apply_mail_folder_delta(
            &fid_clone,
            alias_clone.as_deref(),
            &incoming_final,
            &removed_final,
            final_reconcile.as_ref(),
            &cursor,
        )?;
        Ok((c, d, cand))
    })
    .await
}

async fn emit_mail_folder_updated(
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    real_folder_id: &str,
    notify_candidate: Option<NotificationCandidate>,
) -> Result<()> {
    let fid_list = real_folder_id.to_string();
    let stored_msgs = run_storage(storage, move |st| {
        st.list_mail_summaries_filtered(Some(&fid_list), false, false, false, 150)
    })
    .await?;
    let _ = event_tx.send(CoreEvent::MailMessagesUpdated {
        folder_id: real_folder_id.to_string(),
        messages: stored_msgs,
        notify_candidate,
    });
    Ok(())
}

async fn sync_mail_folder_delta_impl(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: Option<&mpsc::UnboundedSender<CoreEvent>>,
    is_periodic: bool,
    page_size: usize,
    max_pages: Option<usize>,
) -> Result<MailFolderSyncOutcome> {
    let (real_folder_id, folder_alias) =
        resolve_canonical_folder_id(folder_id, graph, storage).await;
    let scope_key = format!("mail_delta:{real_folder_id}");
    let resume_scope = mail_delta_resume_scope(&real_folder_id);
    let boot = load_mail_delta_bootstrap_state(
        &real_folder_id,
        folder_alias.as_deref(),
        &scope_key,
        &resume_scope,
        storage,
    )
    .await?;

    let mut is_full_bootstrap = boot.existing_delta_link.is_none();
    if is_full_bootstrap && event_tx.is_some() && !boot.had_initial {
        // Keep fast first-page listing on initial empty interactive load so UI renders promptly
        // before full folder delta bootstrap finishes.
        let _ = sync_mail_folder_first_page(
            &real_folder_id,
            boot.had_initial,
            graph,
            storage,
            event_tx,
        )
        .await;
    }

    // Only budget-limited callers continue an unfinished bootstrap. Unbounded callers (the sync
    // engine) restart the round so they can reconcile the whole folder against what they saw.
    let mut resumed = is_full_bootstrap && max_pages.is_some() && boot.saved_resume_link.is_some();
    let mut next_link: Option<String> = if resumed {
        boot.saved_resume_link.clone()
    } else {
        boot.existing_delta_link.clone()
    };
    let mut seen_urls = HashSet::new();
    seen_urls.insert(crate::graph::mail::canonical_delta_url_key(
        &real_folder_id,
        next_link.as_deref(),
    ));
    // A resumed run has not seen the round's earlier pages, so it cannot tell which cached rows
    // the server no longer has: it skips the reconcile instead of deleting rows it never compared.
    let mut reconcile_seen: Option<HashSet<String>> = if is_full_bootstrap && !resumed {
        Some(HashSet::new())
    } else {
        None
    };
    let mut pages_fetched = 0usize;
    let mut budget_exhausted = false;
    let mut tried_expired_reset = false;
    let mut total_changed = 0usize;
    let mut total_deleted = 0usize;
    let mut notify_candidate: Option<NotificationCandidate> = None;

    loop {
        let mut page = match graph
            .delta_mail_messages_page(&real_folder_id, next_link.as_deref(), page_size)
            .await
        {
            Ok(p) => p,
            // A saved resume link that fails on its first request is dropped and the round restarts,
            // whatever the error: keeping it would fail the same way on every later call.
            Err(err)
                if next_link.is_some()
                    && !tried_expired_reset
                    && (is_expired_delta_error(&err) || (resumed && pages_fetched == 0)) =>
            {
                tried_expired_reset = true;
                clear_expired_delta_cursors(
                    storage,
                    &scope_key,
                    boot.hist_link.clone(),
                    &resume_scope,
                    boot.saved_resume_link.is_some(),
                )
                .await;
                resumed = false;
                is_full_bootstrap = true;
                reconcile_seen = Some(HashSet::new());
                next_link = None;
                seen_urls.clear();
                seen_urls.insert(crate::graph::mail::canonical_delta_url_key(
                    &real_folder_id,
                    None,
                ));
                continue;
            }
            Err(err) => return Err(err),
        };
        pages_fetched += 1;

        normalize_incoming_folder_ids(&mut page.upserted, &real_folder_id);
        if let Some(ref mut seen) = reconcile_seen {
            for msg in &page.upserted {
                seen.insert(msg.id.clone());
            }
        }

        if let (None, Some(next)) = (&page.delta_link, page.next_link.take()) {
            let next_key =
                crate::graph::mail::canonical_delta_url_key(&real_folder_id, Some(&next));
            if !seen_urls.insert(next_key) {
                anyhow::bail!(
                    "Cyclic or repeated @odata.nextLink detected during mail delta sync for folder {real_folder_id}: {next}"
                );
            }

            let need_notify = boot.had_initial && notify_candidate.is_none();
            let (changed, deleted, page_notify) = apply_intermediate_delta_page(
                storage,
                &real_folder_id,
                folder_alias.as_deref(),
                page.upserted,
                page.removed_ids,
                need_notify,
            )
            .await?;
            total_changed += changed;
            total_deleted += deleted;
            if notify_candidate.is_none() {
                notify_candidate = page_notify;
            }
            if is_full_bootstrap && max_pages.is_some_and(|max| pages_fetched >= max) {
                // Budget spent on a first sync: the pages above are already persisted, no delta link
                // is saved (the round is unfinished) and the next bounded call continues from here.
                store_mail_delta_resume_link(storage, &resume_scope, Some(next)).await;
                budget_exhausted = true;
                break;
            }
            next_link = Some(next);
            continue;
        }

        let need_notify = boot.had_initial && notify_candidate.is_none();
        let (changed, deleted, page_notify) = apply_terminal_delta_page(
            storage,
            &real_folder_id,
            folder_alias.as_deref(),
            &scope_key,
            boot.hist_link.clone(),
            boot.existing_delta_link.as_deref(),
            is_full_bootstrap,
            page,
            reconcile_seen.take(),
            need_notify,
        )
        .await?;
        total_changed += changed;
        total_deleted += deleted;
        if notify_candidate.is_none() {
            notify_candidate = page_notify;
        }
        if boot.saved_resume_link.is_some() {
            // The round ended (or the server ended it without a delta link): the resume point is spent.
            store_mail_delta_resume_link(storage, &resume_scope, None).await;
        }
        break;
    }

    if let Some(tx) = event_tx {
        if !is_periodic || total_changed > 0 || total_deleted > 0 {
            emit_mail_folder_updated(storage, tx, &real_folder_id, notify_candidate).await?;
        }
    }

    Ok(MailFolderSyncOutcome {
        folder_id: real_folder_id,
        changed_rows: total_changed,
        deleted_rows: total_deleted,
        complete: !budget_exhausted,
        resumed,
    })
}
