use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use tokio::sync::mpsc;

use crate::{
    graph::GraphClient,
    models::{CoreEvent, MailFolder, MailMessage, NotificationCandidate, POLL_RETRY_SUMMARY},
    storage::Storage,
};

use super::{
    classify_sync_error, resolve_canonical_folder_id, run_storage, sync_mail_folder_delta,
    try_acquire_sync_slot, ErrorBackoffState, SyncDeduper, SyncErrorKind, SyncSharedState,
    AUTH_EXPIRY_PAUSE_SECS, DEDUP_COALESCE_WINDOW,
};

pub(crate) async fn is_inbox_folder_active(
    active_folder_id: Option<&str>,
    storage: &Storage,
) -> bool {
    let Some(fid) = active_folder_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if fid.eq_ignore_ascii_case("inbox") {
        return true;
    }
    let fid_owned = fid.to_string();
    run_storage(storage, move |st| {
        Ok(st
            .find_well_known_folder_id("inbox")?
            .is_some_and(|inbox_id| inbox_id == fid_owned))
    })
    .await
    .unwrap_or(false)
}

pub(crate) async fn sync_mail_folder_deduped(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    is_periodic: bool,
    deduper: &Arc<std::sync::Mutex<SyncDeduper>>,
    min_gap: Option<Duration>,
) -> Result<bool> {
    let (real_fid, _) = resolve_canonical_folder_id(folder_id, graph, storage).await;
    let key = format!("folder:{real_fid}");
    let Some(_slot) = try_acquire_sync_slot(deduper, &key, min_gap) else {
        return Ok(false);
    };
    sync_mail_folder(&real_fid, graph, storage, event_tx, is_periodic).await?;
    Ok(true)
}

pub(crate) async fn sync_mail_folder(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    is_periodic: bool,
) -> Result<()> {
    sync_mail_folder_delta(folder_id, graph, storage, Some(event_tx), is_periodic).await?;
    Ok(())
}

pub(crate) async fn poll_mail_folders_quiet(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    last_folders: &mut Option<Vec<MailFolder>>,
) -> Result<()> {
    let (folders, complete) = graph.list_mail_folders_complete().await?;
    if !complete {
        // A partial tree (depth cap hit, throttled or failed child listing) is merged into the cache
        // but never becomes the baseline: nothing is pruned and the next poll retries the full listing.
        // The merged cache still goes to the UI so live unread counts and new folders keep updating.
        let merged = run_storage(storage, move |st| {
            st.upsert_mail_folders(&folders)?;
            st.list_mail_folders()
        })
        .await?;
        let _ = event_tx.send(CoreEvent::MailFoldersUpdated(merged));
        return Ok(());
    }
    let changed = last_folders.as_ref() != Some(&folders);
    if changed {
        let to_store = folders.clone();
        run_storage(storage, move |st| st.replace_mail_folders(&to_store)).await?;
        *last_folders = Some(folders.clone());
        let _ = event_tx.send(CoreEvent::MailFoldersUpdated(folders));
    }
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn poll_mail_lane2_quiet(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    mail_err_backoff: &mut ErrorBackoffState,
    slow_err_backoff: &ErrorBackoffState,
    last_folders: &mut Option<Vec<MailFolder>>,
) {
    poll_mail_lane2_quiet_with_dedup(
        graph,
        storage,
        event_tx,
        shared,
        mail_err_backoff,
        slow_err_backoff,
        last_folders,
        true,
        None,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn poll_mail_lane2_quiet_with_dedup(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    mail_err_backoff: &mut ErrorBackoffState,
    slow_err_backoff: &ErrorBackoffState,
    last_folders: &mut Option<Vec<MailFolder>>,
    sync_inbox: bool,
    deduper: Option<&Arc<std::sync::Mutex<SyncDeduper>>>,
) {
    let (folders_res, inbox_res) = if sync_inbox && last_folders.is_some() {
        let inbox_fut = async {
            if let Some(d) = deduper {
                sync_mail_folder_deduped(
                    "inbox",
                    graph,
                    storage,
                    event_tx,
                    true,
                    d,
                    Some(DEDUP_COALESCE_WINDOW),
                )
                .await
                .map(|_| ())
            } else {
                sync_mail_folder("inbox", graph, storage, event_tx, true).await
            }
        };
        tokio::join!(
            poll_mail_folders_quiet(graph, storage, event_tx, last_folders),
            inbox_fut,
        )
    } else {
        let folders_res = poll_mail_folders_quiet(graph, storage, event_tx, last_folders).await;
        let inbox_res = if sync_inbox {
            if let Some(d) = deduper {
                sync_mail_folder_deduped(
                    "inbox",
                    graph,
                    storage,
                    event_tx,
                    true,
                    d,
                    Some(DEDUP_COALESCE_WINDOW),
                )
                .await
                .map(|_| ())
            } else {
                sync_mail_folder("inbox", graph, storage, event_tx, true).await
            }
        } else {
            Ok(())
        };
        (folders_res, inbox_res)
    };

    if let Err(err) = folders_res.and(inbox_res) {
        match classify_sync_error(&err) {
            SyncErrorKind::Unauthorized401 => {
                shared.pause_auth(Instant::now(), Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
            }
            SyncErrorKind::Forbidden403 => {
                mail_err_backoff.record_transient_failure(Instant::now());
            }
            SyncErrorKind::Transient => {
                let was_degraded = mail_err_backoff.is_degraded() || slow_err_backoff.is_degraded();
                mail_err_backoff.record_transient_failure(Instant::now());
                let now_degraded = mail_err_backoff.is_degraded() || slow_err_backoff.is_degraded();
                if !was_degraded && now_degraded {
                    let _ = event_tx.send(CoreEvent::SyncStateChanged {
                        busy: false,
                        summary: POLL_RETRY_SUMMARY.to_string(),
                    });
                }
            }
        }
    } else {
        let was_degraded = mail_err_backoff.is_degraded() || slow_err_backoff.is_degraded();
        mail_err_backoff.record_success();
        let now_degraded = mail_err_backoff.is_degraded() || slow_err_backoff.is_degraded();
        if was_degraded && !now_degraded {
            let _ = event_tx.send(CoreEvent::SyncStateChanged {
                busy: false,
                summary: "Synced".to_string(),
            });
        }
    }
}

pub(crate) fn find_new_unread_mail_candidate(
    folder_id: &str,
    storage: &Storage,
    incoming: &[MailMessage],
) -> Option<NotificationCandidate> {
    let unread_ids: Vec<&str> = incoming
        .iter()
        .filter(|m| !m.is_read && !m.is_draft)
        .map(|m| m.id.as_str())
        .collect();
    if unread_ids.is_empty() {
        return None;
    }
    let existing = storage.existing_mail_id_set(&unread_ids).ok()?;
    let newest = incoming
        .iter()
        .filter(|m| !m.is_read && !m.is_draft)
        .filter(|m| !existing.contains(&m.id))
        .max_by(|a, b| a.received_at.cmp(&b.received_at).then(a.id.cmp(&b.id)))?;

    let folder_name = storage
        .list_mail_folders()
        .ok()
        .and_then(|folders| {
            folders.into_iter().find(|f| {
                f.id == folder_id
                    || f.well_known_name
                        .as_deref()
                        .is_some_and(|w| w.eq_ignore_ascii_case(folder_id))
            })
        })
        .map(|f| f.display_name)
        .unwrap_or_else(|| folder_id.to_string());

    let preview_body = newest
        .preview
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    Some(NotificationCandidate {
        item_id: newest.id.clone(),
        folder_name,
        sender: newest.from_display(),
        subject: newest.effective_subject().to_string(),
        preview: preview_body,
    })
}
