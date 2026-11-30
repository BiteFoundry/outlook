use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc;

use crate::{
    graph::GraphClient,
    models::{CoreEvent, MailFolder, UserProfile, POLL_RETRY_SUMMARY},
    storage::Storage,
};

use super::{
    classify_sync_error, current_token_fingerprint, default_calendar_window,
    hydrate_message_if_needed, pick_default_todo_list, poll_calendar_with_flag,
    poll_contacts_with_flag, poll_mail_folders_quiet, poll_todo_with_flag, prefetch_unread_bodies,
    resolve_canonical_folder_id, run_storage, sync_mail_folder, sync_mail_folder_delta,
    CapabilityCircuitBreakers, ErrorBackoffState, FocusTarget, SyncErrorKind, SyncSharedState,
    AUTH_EXPIRY_PAUSE_SECS, INBOX_PREFETCH_UNREAD_LIMIT,
};

/// Performs initial Outlook bootstrap sync (profile, mail folders, inbox messages,
/// calendar window `now - 7d .. now + 30d`, contacts, and To Do lists/tasks) into SQLite.
/// Best-effort per optional capability so missing scopes never abort bootstrap.
pub async fn bootstrap_outlook(graph: &GraphClient, storage: &Storage) -> Result<()> {
    bootstrap_outlook_with_profile(graph, storage).await.0
}

/// Same as `bootstrap_outlook`, returning the fetched `UserProfile` from Wave 1 so callers
/// (such as TUI startup) do not need a redundant second `GET /me` round-trip.
pub(crate) async fn bootstrap_outlook_with_profile(
    graph: &GraphClient,
    storage: &Storage,
) -> (Result<()>, Option<UserProfile>) {
    let (start_iso, end_iso) = default_calendar_window();
    let (me_res, folders_res, events_res, contacts_res, lists_res) = tokio::join!(
        graph.get_me(),
        graph.list_mail_folders_complete(),
        graph.list_calendar_view_complete(&start_iso, &end_iso, 100),
        graph.list_contacts_complete(100),
        graph.list_todo_lists(),
    );

    let me = me_res.ok();

    if let Ok((folders, complete)) = folders_res {
        if let Err(err) = run_storage(storage, move |st| {
            st.store_mail_folder_listing(&folders, complete)
        })
        .await
        {
            return (Err(err), me);
        }
    }

    // Wave 2: overlap Inbox delta (+ unread body prefetch), Sent Items delta,
    // and persisting events/contacts/To Do lists + fetching default To Do tasks.
    let inbox_branch = async {
        let outcome = sync_mail_folder_delta("inbox", graph, storage, None, false).await?;
        let _ = prefetch_unread_bodies("inbox", INBOX_PREFETCH_UNREAD_LIMIT, graph, storage, None)
            .await;
        Ok::<_, anyhow::Error>(outcome)
    };
    let sent_branch = sync_mail_folder_delta("sentitems", graph, storage, None, false);
    let slow_branch = async {
        if let Ok((events, reached_end)) = events_res {
            let s_iso = start_iso.clone();
            let e_iso = end_iso.clone();
            let _ = run_storage(storage, move |st| {
                if reached_end {
                    st.replace_calendar_events_in_window(&s_iso, &e_iso, &events)?;
                    Ok(())
                } else {
                    st.upsert_calendar_events(&events)
                }
            })
            .await;
        }

        if let Ok((contacts, reached_end)) = contacts_res {
            let _ = run_storage(storage, move |st| {
                if reached_end {
                    st.replace_personal_contacts(&contacts)
                } else {
                    st.upsert_contacts(&contacts)
                }
            })
            .await;
        }

        if let Ok(lists) = lists_res {
            let default_list_id = pick_default_todo_list(&lists).map(|l| l.id.clone());
            let _ = run_storage(storage, move |st| st.replace_todo_lists(&lists)).await;
            if let Some(list_id) = default_list_id {
                if let Ok((tasks, reached_end)) =
                    graph.list_todo_tasks_complete(&list_id, true, 100).await
                {
                    let lid = list_id.clone();
                    let _ = run_storage(storage, move |st| {
                        if reached_end {
                            st.replace_todo_tasks_for_list(&lid, true, &tasks)
                        } else {
                            st.upsert_todo_tasks(&tasks)
                        }
                    })
                    .await;
                }
            }
        }
    };

    let (inbox_res, _sent_res, _) = tokio::join!(inbox_branch, sent_branch, slow_branch);
    (inbox_res.map(|_| ()), me)
}

#[allow(clippy::too_many_arguments)]
async fn run_bootstrap_core(
    focus: Option<&FocusTarget>,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    mail_err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    last_folders: &mut Option<Vec<MailFolder>>,
) -> bool {
    let _ = event_tx.send(CoreEvent::SyncStateChanged {
        busy: true,
        summary: "Syncing Outlook...".to_string(),
    });

    let token_fp = current_token_fingerprint(graph).await;
    let active_fid = focus
        .and_then(|f| f.active_folder_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let active_mid = focus
        .and_then(|f| f.active_message_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_todo_list_id = focus
        .and_then(|f| f.active_todo_list_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut cal_backoff = ErrorBackoffState::new(60_000);
    let mut todo_backoff = ErrorBackoffState::new(60_000);
    let mut contacts_backoff = ErrorBackoffState::new(60_000);
    let mut cal_disabled = breakers.calendar_disabled.take();
    let mut todo_disabled = breakers.todo_disabled.take();
    let mut contacts_disabled = breakers.contacts_disabled.take();

    let profile_fut = async {
        if let Ok(profile) = graph.get_me().await {
            let _ = event_tx.send(CoreEvent::ProfileLoaded(profile));
        }
    };

    let mail_fut = async {
        let folders_res = poll_mail_folders_quiet(graph, storage, event_tx, last_folders).await;
        let extra_fid = if let Some(fid) = active_fid {
            let (inbox_real, _) = resolve_canonical_folder_id("inbox", graph, storage).await;
            if !fid.eq_ignore_ascii_case("inbox") && fid != inbox_real {
                Some(fid)
            } else {
                None
            }
        } else {
            None
        };

        let folders_ok = folders_res.is_ok();
        let inbox_branch = async {
            let inbox_res = sync_mail_folder("inbox", graph, storage, event_tx, false).await;
            if folders_ok && inbox_res.is_ok() {
                let _ = prefetch_unread_bodies(
                    "inbox",
                    INBOX_PREFETCH_UNREAD_LIMIT,
                    graph,
                    storage,
                    Some(event_tx),
                )
                .await;
            }
            inbox_res
        };
        let active_folder_branch = async {
            if let Some(fid) = extra_fid {
                let _ = sync_mail_folder(fid, graph, storage, event_tx, false).await;
            }
        };

        let (inbox_res, _) = tokio::join!(inbox_branch, active_folder_branch);
        folders_res.and(inbox_res)
    };

    let active_msg_fut = async {
        if let Some(mid) = active_mid {
            let _ = hydrate_message_if_needed(mid, true, graph, storage, event_tx).await;
        }
    };

    let (_, mail_res, _, _, _, _) = tokio::join!(
        profile_fut,
        mail_fut,
        active_msg_fut,
        poll_calendar_with_flag(
            graph,
            storage,
            event_tx,
            shared,
            &mut cal_backoff,
            &mut cal_disabled,
            &token_fp,
        ),
        poll_todo_with_flag(
            target_todo_list_id,
            graph,
            storage,
            event_tx,
            shared,
            &mut todo_backoff,
            &mut todo_disabled,
            &token_fp,
        ),
        poll_contacts_with_flag(
            graph,
            storage,
            event_tx,
            shared,
            &mut contacts_backoff,
            &mut contacts_disabled,
            &token_fp,
        ),
    );

    breakers.calendar_disabled = cal_disabled;
    breakers.todo_disabled = todo_disabled;
    breakers.contacts_disabled = contacts_disabled;

    match mail_res {
        Ok(()) => {
            mail_err_backoff.record_success();
            true
        }
        Err(err) => {
            if classify_sync_error(&err) == SyncErrorKind::Unauthorized401 {
                shared.pause_auth(Instant::now(), Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
            } else {
                mail_err_backoff.record_transient_failure(Instant::now());
            }
            false
        }
    }
}

pub(crate) async fn run_bootstrap_and_emit(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    mail_err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    last_folders: &mut Option<Vec<MailFolder>>,
) {
    let mail_ok = run_bootstrap_core(
        None,
        graph,
        storage,
        event_tx,
        shared,
        mail_err_backoff,
        breakers,
        last_folders,
    )
    .await;

    let _ = event_tx.send(CoreEvent::SyncStateChanged {
        busy: false,
        summary: if mail_ok {
            "Synced".to_string()
        } else {
            POLL_RETRY_SUMMARY.to_string()
        },
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_refresh_all_and_emit(
    focus: &FocusTarget,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    mail_err_backoff: &mut ErrorBackoffState,
    slow_err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    last_folders: &mut Option<Vec<MailFolder>>,
) {
    let mail_ok = run_bootstrap_core(
        Some(focus),
        graph,
        storage,
        event_tx,
        shared,
        mail_err_backoff,
        breakers,
        last_folders,
    )
    .await;

    slow_err_backoff.record_success();

    let _ = event_tx.send(CoreEvent::SyncStateChanged {
        busy: false,
        summary: if mail_ok {
            "Synced".to_string()
        } else {
            POLL_RETRY_SUMMARY.to_string()
        },
    });
}
