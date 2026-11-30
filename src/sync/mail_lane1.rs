use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use tokio::sync::{mpsc, Semaphore};

use crate::{
    graph::GraphClient,
    models::{CoreEvent, SyncCursor},
    storage::Storage,
};

use super::{
    classify_sync_error, emit_recovered_if_needed, handle_quiet_mail_error, is_expired_delta_error,
    run_storage, sync_mail_folder_deduped, ErrorBackoffState, SyncDeduper, SyncErrorKind,
    SyncSharedState, ADJACENT_PREFETCH_MAX, AUTH_EXPIRY_PAUSE_SECS, HISTORY_EOF_MARKER,
    MAIL_HISTORY_PAGE_SIZE,
};

struct InFlightHydrationGuard {
    key: String,
    set: Arc<std::sync::Mutex<HashSet<String>>>,
}

impl Drop for InFlightHydrationGuard {
    fn drop(&mut self) {
        let mut guard = self.set.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.key);
    }
}

pub(crate) struct ActiveFolderSyncState {
    pub(crate) err_backoff: ErrorBackoffState,
    pub(crate) restricted_folders: HashSet<String>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_folder_sync(
    folder_id: String,
    is_periodic: bool,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &Arc<SyncSharedState>,
    deduper: &Arc<std::sync::Mutex<SyncDeduper>>,
    dedup_window: Duration,
    folder_state: &Arc<std::sync::Mutex<ActiveFolderSyncState>>,
    sem: &Arc<Semaphore>,
) {
    let graph = graph.clone();
    let storage = storage.clone();
    let event_tx = event_tx.clone();
    let shared = Arc::clone(shared);
    let deduper = Arc::clone(deduper);
    let folder_state = Arc::clone(folder_state);
    let sem = Arc::clone(sem);
    tokio::spawn(async move {
        let Ok(_permit) = sem.acquire_owned().await else {
            return;
        };
        match sync_mail_folder_deduped(
            &folder_id,
            &graph,
            &storage,
            &event_tx,
            is_periodic,
            &deduper,
            Some(dedup_window),
        )
        .await
        {
            Ok(true) => {
                let mut st = folder_state.lock().unwrap_or_else(|e| e.into_inner());
                emit_recovered_if_needed(&mut st.err_backoff, &event_tx);
            }
            Ok(false) => {}
            Err(err) => {
                let mut st = folder_state.lock().unwrap_or_else(|e| e.into_inner());
                let ActiveFolderSyncState {
                    err_backoff,
                    restricted_folders,
                } = &mut *st;
                handle_quiet_mail_error(
                    &err,
                    Some(&folder_id),
                    &shared,
                    restricted_folders,
                    err_backoff,
                    &event_tx,
                );
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_load_older_mail(
    folder_id: String,
    explicit: bool,
    seq: u64,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &Arc<SyncSharedState>,
    folder_state: &Arc<std::sync::Mutex<ActiveFolderSyncState>>,
    sem: &Arc<Semaphore>,
) {
    let graph = graph.clone();
    let storage = storage.clone();
    let event_tx = event_tx.clone();
    let shared = Arc::clone(shared);
    let folder_state = Arc::clone(folder_state);
    let sem = Arc::clone(sem);
    tokio::spawn(async move {
        let Ok(_permit) = sem.acquire_owned().await else {
            return;
        };
        let has_more = match load_older_mail_page(&folder_id, explicit, &graph, &storage).await {
            Ok(has_more) => {
                let mut st = folder_state.lock().unwrap_or_else(|e| e.into_inner());
                emit_recovered_if_needed(&mut st.err_backoff, &event_tx);
                Some(has_more)
            }
            Err(err) => {
                let mut st = folder_state.lock().unwrap_or_else(|e| e.into_inner());
                let ActiveFolderSyncState {
                    err_backoff,
                    restricted_folders,
                } = &mut *st;
                handle_quiet_mail_error(
                    &err,
                    Some(&folder_id),
                    &shared,
                    restricted_folders,
                    err_backoff,
                    &event_tx,
                );
                None
            }
        };
        let _ = event_tx.send(CoreEvent::MailHistoryPageFinished {
            folder_id,
            has_more,
            seq,
        });
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_prefetch_messages(
    message_ids: Vec<String>,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &Arc<SyncSharedState>,
    in_flight: &Arc<std::sync::Mutex<HashSet<String>>>,
    sem: &Arc<Semaphore>,
) {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for id in message_ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            unique.push(trimmed.to_string());
            if unique.len() >= ADJACENT_PREFETCH_MAX {
                break;
            }
        }
    }
    if unique.is_empty() {
        return;
    }

    let graph = graph.clone();
    let storage = storage.clone();
    let event_tx = event_tx.clone();
    let shared = Arc::clone(shared);
    let in_flight = Arc::clone(in_flight);
    let sem = Arc::clone(sem);
    tokio::spawn(async move {
        let Ok(_permit) = sem.acquire_owned().await else {
            return;
        };
        if shared.is_auth_paused(Instant::now()) {
            return;
        }
        let uncached: Vec<String> = match run_storage(&storage, move |st| {
            let loaded = st.mail_body_loaded_set(&unique)?;
            Ok(unique
                .into_iter()
                .filter(|id| !loaded.contains(id))
                .collect())
        })
        .await
        {
            Ok(ids) => ids,
            Err(_) => return,
        };
        if uncached.is_empty() {
            return;
        }

        let mut guards = Vec::with_capacity(uncached.len());
        let mut to_fetch = Vec::with_capacity(uncached.len());
        {
            let mut set = in_flight.lock().unwrap_or_else(|e| e.into_inner());
            for id in uncached {
                if set.insert(id.clone()) {
                    to_fetch.push(id.clone());
                    guards.push(InFlightHydrationGuard {
                        key: id,
                        set: Arc::clone(&in_flight),
                    });
                }
            }
        }
        if to_fetch.is_empty() {
            return;
        }
        let _guards = guards;

        match graph.batch_get_mail_messages(&to_fetch).await {
            Ok(mut hydrated) => {
                if hydrated.is_empty() {
                    return;
                }
                for msg in &mut hydrated {
                    msg.body_loaded = true;
                }
                let to_store = hydrated.clone();
                if run_storage(&storage, move |st| {
                    st.upsert_mail_messages(&to_store)?;
                    Ok(())
                })
                .await
                .is_ok()
                {
                    for msg in hydrated {
                        let _ = event_tx.send(CoreEvent::MailMessageHydrated(Box::new(msg)));
                    }
                }
            }
            Err(err) => {
                if classify_sync_error(&err) == SyncErrorKind::Unauthorized401 {
                    shared.pause_auth(Instant::now(), Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
                }
            }
        }
    });
}

pub(crate) fn spawn_hydrate_message(
    message_id: String,
    force: bool,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &Arc<SyncSharedState>,
    in_flight: &Arc<std::sync::Mutex<HashSet<String>>>,
) {
    let trimmed = message_id.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    {
        let mut guard = in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.insert(trimmed.clone()) {
            return;
        }
    }

    let graph = graph.clone();
    let storage = storage.clone();
    let event_tx = event_tx.clone();
    let shared = Arc::clone(shared);
    let in_flight = Arc::clone(in_flight);
    tokio::spawn(async move {
        let _guard = InFlightHydrationGuard {
            key: trimmed.clone(),
            set: in_flight,
        };
        if let Err(err) =
            hydrate_message_if_needed(&trimmed, force, &graph, &storage, &event_tx).await
        {
            if classify_sync_error(&err) == SyncErrorKind::Unauthorized401 {
                shared.pause_auth(Instant::now(), Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
            }
        }
    });
}

pub(crate) async fn hydrate_message_if_needed(
    message_id: &str,
    force: bool,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
) -> Result<()> {
    let trimmed = message_id.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if !force {
        let id_owned = trimmed.to_string();
        if let Ok(Some(cached)) =
            run_storage(storage, move |st| st.get_mail_message(&id_owned)).await
        {
            if cached.body_loaded {
                return Ok(());
            }
        }
    }

    let mut full = graph.get_mail_message(trimmed).await?;
    full.body_loaded = true;
    let for_db = full.clone();
    run_storage(storage, move |st| {
        st.upsert_mail_messages(&[for_db])?;
        Ok(())
    })
    .await?;
    let _ = event_tx.send(CoreEvent::MailMessageHydrated(Box::new(full)));
    Ok(())
}

pub(crate) async fn prefetch_unread_bodies(
    folder_id: &str,
    max_count: usize,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: Option<&mpsc::UnboundedSender<CoreEvent>>,
) -> Result<usize> {
    let fid = folder_id.to_string();
    let unread_ids: Vec<String> = run_storage(storage, move |st| {
        let msgs = st.list_mail_summaries_filtered(
            Some(&fid),
            true,
            false,
            false,
            max_count.saturating_mul(4).max(10),
        )?;
        Ok(msgs
            .into_iter()
            .filter(|m| !m.body_loaded)
            .take(max_count)
            .map(|m| m.id)
            .collect())
    })
    .await?;

    if unread_ids.is_empty() {
        return Ok(0);
    }

    let mut hydrated = graph.batch_get_mail_messages(&unread_ids).await?;
    for msg in &mut hydrated {
        msg.body_loaded = true;
    }
    if hydrated.is_empty() {
        return Ok(0);
    }

    let to_store = hydrated.clone();
    run_storage(storage, move |st| {
        st.upsert_mail_messages(&to_store)?;
        Ok(())
    })
    .await?;

    if let Some(tx) = event_tx {
        for msg in hydrated.iter() {
            let _ = tx.send(CoreEvent::MailMessageHydrated(Box::new(msg.clone())));
        }
    }
    Ok(hydrated.len())
}

pub(crate) async fn load_older_mail_page(
    folder_id: &str,
    explicit: bool,
    graph: &GraphClient,
    storage: &Storage,
) -> Result<bool> {
    let scope_key = format!("mail_history:{folder_id}");
    let scope_clone = scope_key.clone();
    let cursor = run_storage(storage, move |st| st.get_sync_cursor(&scope_clone)).await?;
    let existing_next = cursor.and_then(|c| c.history_next_link);

    if existing_next.as_deref() == Some(HISTORY_EOF_MARKER) && !explicit {
        return Ok(false);
    }

    let mut next_arg: Option<String> = existing_next
        .as_deref()
        .filter(|s| *s != HISTORY_EOF_MARKER)
        .map(str::to_string);

    let mut final_next_link: Option<String> = None;

    for _ in 0..5 {
        let (messages, next_link) = match graph
            .list_mail_messages_page(folder_id, MAIL_HISTORY_PAGE_SIZE, next_arg.as_deref(), true)
            .await
        {
            Ok(res) => res,
            Err(err) if next_arg.is_some() && is_expired_delta_error(&err) => {
                graph
                    .list_mail_messages_page(folder_id, MAIL_HISTORY_PAGE_SIZE, None, true)
                    .await?
            }
            Err(err) => return Err(err),
        };

        let msgs_for_db = messages;
        let changed = run_storage(storage, move |st| st.upsert_mail_messages(&msgs_for_db)).await?;
        final_next_link = next_link.clone();
        if changed > 0 || next_link.is_none() {
            break;
        }
        next_arg = next_link;
    }

    let has_more = final_next_link.is_some();
    run_storage(storage, move |st| {
        st.upsert_sync_cursor(&SyncCursor {
            scope_key,
            delta_link: None,
            history_next_link: final_next_link.or_else(|| Some(HISTORY_EOF_MARKER.to_string())),
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })?;
        Ok(())
    })
    .await?;

    Ok(has_more)
}
