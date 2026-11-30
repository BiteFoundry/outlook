use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::{
    graph::GraphClient,
    models::{CoreEvent, TodoList, POLL_RETRY_SUMMARY},
    storage::Storage,
};

use super::{
    classify_sync_error, emit_recovered_if_needed, run_storage, CapabilityCircuitBreakers,
    ErrorBackoffState, SyncErrorKind, SyncSharedState, AUTH_EXPIRY_PAUSE_SECS,
};

pub(crate) fn pick_default_todo_list(lists: &[TodoList]) -> Option<&TodoList> {
    lists
        .iter()
        .find(|l| {
            l.wellknown_list_name
                .as_deref()
                .is_some_and(|w| w.eq_ignore_ascii_case("defaultList"))
        })
        .or_else(|| lists.first())
}

pub(crate) async fn resolve_todo_dedup_key(list_id: Option<&str>, storage: &Storage) -> String {
    if let Some(lid) = list_id.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("todo:{lid}");
    }
    let cached_default = run_storage(storage, |st| {
        let lists = st.list_todo_lists()?;
        Ok(pick_default_todo_list(&lists).map(|l| l.id.clone()))
    })
    .await
    .ok()
    .flatten();
    match cached_default {
        Some(lid) => format!("todo:{lid}"),
        None => "todo:__default__".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn poll_todo_quiet(
    target_list_id: Option<&str>,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    token_fp: &str,
) {
    poll_todo_with_flag(
        target_list_id,
        graph,
        storage,
        event_tx,
        shared,
        err_backoff,
        &mut breakers.todo_disabled,
        token_fp,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn poll_todo_with_flag(
    target_list_id: Option<&str>,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    todo_disabled: &mut Option<String>,
    token_fp: &str,
) {
    if todo_disabled.as_deref() == Some(token_fp) {
        return;
    }

    let lists = match graph.list_todo_lists().await {
        Ok(l) => l,
        Err(err) => {
            match classify_sync_error(&err) {
                SyncErrorKind::Forbidden403 => {
                    *todo_disabled = Some(token_fp.to_string());
                }
                SyncErrorKind::Unauthorized401 => {
                    shared.pause_auth(Instant::now(), Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
                }
                SyncErrorKind::Transient => {
                    if err_backoff.record_transient_failure(Instant::now()) {
                        let _ = event_tx.send(CoreEvent::SyncStateChanged {
                            busy: false,
                            summary: POLL_RETRY_SUMMARY.to_string(),
                        });
                    }
                }
            }
            return;
        }
    };

    let chosen_list_id = target_list_id
        .map(str::to_string)
        .or_else(|| pick_default_todo_list(&lists).map(|l| l.id.clone()));

    let lists_for_db = lists.clone();
    if run_storage(storage, move |st| st.replace_todo_lists(&lists_for_db))
        .await
        .is_ok()
    {
        let _ = event_tx.send(CoreEvent::TodoListsUpdated(lists));
    }

    if let Some(lid) = chosen_list_id {
        match graph.list_todo_tasks_complete(&lid, true, 100).await {
            Ok((tasks, reached_end)) => {
                let tasks_for_db = tasks.clone();
                let lid_for_db = lid.clone();
                let sorted_tasks = run_storage(storage, move |st| {
                    if reached_end {
                        st.replace_todo_tasks_for_list(&lid_for_db, true, &tasks_for_db)?;
                    } else {
                        st.upsert_todo_tasks(&tasks_for_db)?;
                    }
                    st.list_todo_tasks(Some(&lid_for_db), true)
                })
                .await
                .unwrap_or(tasks);
                let _ = event_tx.send(CoreEvent::TodoTasksUpdated {
                    list_id: lid,
                    tasks: sorted_tasks,
                });
                emit_recovered_if_needed(err_backoff, event_tx);
            }
            Err(err) => match classify_sync_error(&err) {
                SyncErrorKind::Forbidden403 => *todo_disabled = Some(token_fp.to_string()),
                SyncErrorKind::Unauthorized401 => {
                    shared.pause_auth(Instant::now(), Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
                }
                SyncErrorKind::Transient => {
                    if err_backoff.record_transient_failure(Instant::now()) {
                        let _ = event_tx.send(CoreEvent::SyncStateChanged {
                            busy: false,
                            summary: POLL_RETRY_SUMMARY.to_string(),
                        });
                    }
                }
            },
        }
    } else {
        emit_recovered_if_needed(err_backoff, event_tx);
    }
}
