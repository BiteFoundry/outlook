use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::{
    sync::{mpsc, watch, Semaphore},
    time::{self, MissedTickBehavior},
};

use crate::{
    config::AppConfig,
    graph::GraphClient,
    models::{CoreEvent, MailFolder},
    storage::Storage,
};

use super::{
    current_token_fingerprint, emit_recovered_if_needed, is_inbox_folder_active,
    maybe_shrink_on_idle_async, poll_calendar_quiet, poll_calendar_with_flag, poll_contacts_quiet,
    poll_contacts_with_flag, poll_mail_lane2_quiet_with_dedup, poll_todo_quiet,
    poll_todo_with_flag, resolve_todo_dedup_key, run_bootstrap_and_emit, run_refresh_all_and_emit,
    spawn_folder_sync, spawn_hydrate_message, spawn_load_older_mail, spawn_prefetch_messages,
    try_acquire_sync_slot, ActiveFolderSyncState, ActiveView, CapabilityCircuitBreakers,
    ErrorBackoffState, FocusTarget, PeriodicBackoffTracker, SyncCommand, SyncController,
    SyncDeduper, SyncSharedState, ACTIVE_VIEW_SLOW_POLL_MS, DEDUP_COALESCE_WINDOW,
    LANE1_FOLDER_CONCURRENCY,
};

/// Spawns the quiet two-lane background sync engine (Fast Interactive Lane + Background Poll Lane)
/// and returns a `SyncController` handle.
pub fn spawn_sync_engine(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
) -> SyncController {
    let (focus_tx, mut focus_rx) = watch::channel(FocusTarget::default());
    let bg_focus_rx = focus_rx.clone();
    let (nudge_tx, mut nudge_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (bg_tx, mut bg_rx) = mpsc::unbounded_channel::<SyncCommand>();

    let active_ms = config.active_poll_ms.max(250);
    let mail_ms = config.mail_poll_ms.max(500);
    let calendar_ms = config.calendar_poll_ms.max(1_000);
    let active_slow_ms = calendar_ms.min(ACTIVE_VIEW_SLOW_POLL_MS);
    let dedup_window =
        Duration::from_millis((active_ms / 2).min(DEDUP_COALESCE_WINDOW.as_millis() as u64));
    let shared = Arc::new(SyncSharedState::new());
    let deduper = Arc::new(std::sync::Mutex::new(SyncDeduper::default()));

    let ctrl_shutdown_tx = shutdown_tx.clone();
    // Lane 1: Fast Interactive Lane (message hydration, active folder delta, folder pagination)
    let fast_graph = graph.clone();
    let fast_storage = storage.clone();
    let fast_event_tx = event_tx.clone();
    let mut fast_shutdown_rx = shutdown_rx.clone();
    let fast_shared = Arc::clone(&shared);
    let fast_deduper = Arc::clone(&deduper);
    let in_flight_hydrations: Arc<std::sync::Mutex<HashSet<String>>> =
        Arc::new(std::sync::Mutex::new(HashSet::new()));
    tokio::spawn(async move {
        let mut active_tick = time::interval(Duration::from_millis(active_ms));
        active_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let folder_state = Arc::new(std::sync::Mutex::new(ActiveFolderSyncState {
            err_backoff: ErrorBackoffState::new(active_ms),
            restricted_folders: HashSet::new(),
        }));
        let folder_sem = Arc::new(Semaphore::new(LANE1_FOLDER_CONCURRENCY));
        let mut prev_focus = FocusTarget::default();

        // Consume initial immediate tick so startup waits for explicit bootstrap/focus.
        active_tick.tick().await;

        loop {
            if *fast_shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = fast_shutdown_rx.changed() => {
                    if *fast_shutdown_rx.borrow() {
                        break;
                    }
                }
                cmd = nudge_rx.recv() => {
                    match cmd {
                        None | Some(SyncCommand::Shutdown) => {
                            let _ = shutdown_tx.send(true);
                            break;
                        }
                        Some(
                            cmd @ (SyncCommand::Bootstrap
                            | SyncCommand::RefreshAll
                            | SyncCommand::SyncCalendar
                            | SyncCommand::SyncTodo { .. }
                            | SyncCommand::SyncContacts),
                        ) => {
                            fast_shared.record_activity(Instant::now());
                            fast_shared.clear_auth_pause();
                            if matches!(cmd, SyncCommand::RefreshAll) {
                                let mut st = folder_state.lock().unwrap_or_else(|e| e.into_inner());
                                st.restricted_folders.clear();
                                st.err_backoff.reset_window();
                            }
                            let _ = bg_tx.send(cmd);
                        }
                        Some(SyncCommand::HydrateMessage { message_id }) => {
                            fast_shared.record_activity(Instant::now());
                            fast_shared.clear_auth_pause();
                            spawn_hydrate_message(
                                message_id,
                                false,
                                &fast_graph,
                                &fast_storage,
                                &fast_event_tx,
                                &fast_shared,
                                &in_flight_hydrations,
                            );
                        }
                        Some(SyncCommand::PrefetchMessages { message_ids }) => {
                            if !fast_shared.is_auth_paused(Instant::now()) {
                                spawn_prefetch_messages(
                                    message_ids,
                                    &fast_graph,
                                    &fast_storage,
                                    &fast_event_tx,
                                    &fast_shared,
                                    &in_flight_hydrations,
                                    &folder_sem,
                                );
                            }
                        }
                        Some(SyncCommand::SyncFolder { folder_id }) => {
                            fast_shared.record_activity(Instant::now());
                            fast_shared.clear_auth_pause();
                            {
                                let mut st = folder_state.lock().unwrap_or_else(|e| e.into_inner());
                                st.restricted_folders.remove(&folder_id);
                                st.err_backoff.reset_window();
                            }
                            spawn_folder_sync(
                                folder_id,
                                false,
                                &fast_graph,
                                &fast_storage,
                                &fast_event_tx,
                                &fast_shared,
                                &fast_deduper,
                                dedup_window,
                                &folder_state,
                                &folder_sem,
                            );
                            active_tick.reset();
                        }
                        Some(SyncCommand::LoadOlderMail {
                            folder_id,
                            explicit,
                            seq,
                        }) => {
                            fast_shared.record_activity(Instant::now());
                            fast_shared.clear_auth_pause();
                            let restricted = folder_state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .restricted_folders
                                .contains(&folder_id);
                            if restricted {
                                let _ = fast_event_tx.send(CoreEvent::MailHistoryPageFinished {
                                    folder_id,
                                    has_more: None,
                                    seq,
                                });
                            } else {
                                spawn_load_older_mail(
                                    folder_id,
                                    explicit,
                                    seq,
                                    &fast_graph,
                                    &fast_storage,
                                    &fast_event_tx,
                                    &fast_shared,
                                    &folder_state,
                                    &folder_sem,
                                );
                            }
                        }
                        Some(SyncCommand::NotifyUserActivity) => {
                            fast_shared.record_activity(Instant::now());
                        }
                    }
                }
                changed = focus_rx.changed() => {
                    if changed.is_err() {
                        let _ = shutdown_tx.send(true);
                        break;
                    }
                    let now = Instant::now();
                    fast_shared.record_activity(now);
                    let focus = focus_rx.borrow_and_update().clone();
                    let folder_changed = focus.active_folder_id != prev_focus.active_folder_id;
                    let msg_changed = focus.active_message_id != prev_focus.active_message_id;
                    let todo_changed = focus.active_todo_list_id != prev_focus.active_todo_list_id;
                    prev_focus = focus.clone();

                    if !fast_shared.is_auth_paused(now) {
                        if let (true, Some(mid)) = (msg_changed, focus.active_message_id.as_deref()) {
                            spawn_hydrate_message(
                                mid.to_string(),
                                false,
                                &fast_graph,
                                &fast_storage,
                                &fast_event_tx,
                                &fast_shared,
                                &in_flight_hydrations,
                            );
                        }
                        if focus.active_view == ActiveView::Mail {
                            if let (true, Some(fid)) = (folder_changed, focus.active_folder_id.as_deref()) {
                                let restricted = folder_state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .restricted_folders
                                    .contains(fid);
                                if !restricted {
                                    spawn_folder_sync(
                                        fid.to_string(),
                                        false,
                                        &fast_graph,
                                        &fast_storage,
                                        &fast_event_tx,
                                        &fast_shared,
                                        &fast_deduper,
                                        dedup_window,
                                        &folder_state,
                                        &folder_sem,
                                    );
                                }
                            }
                        }
                        if focus.active_view == ActiveView::Tasks {
                            if let (true, Some(lid)) = (todo_changed, focus.active_todo_list_id.as_deref()) {
                                let _ = bg_tx.send(SyncCommand::SyncTodo {
                                    list_id: Some(lid.to_string()),
                                });
                            }
                        }
                    }
                    active_tick.reset();
                }
                _ = active_tick.tick() => {
                    let now = Instant::now();
                    if !fast_shared.is_auth_paused(now) {
                        let focus = focus_rx.borrow().clone();
                        if focus.active_view == ActiveView::Mail {
                            if let Some(fid) = focus.active_folder_id.as_deref() {
                                let can_poll = {
                                    let st = folder_state.lock().unwrap_or_else(|e| e.into_inner());
                                    !st.err_backoff.is_backed_off(now)
                                        && !st.restricted_folders.contains(fid)
                                };
                                if can_poll {
                                    spawn_folder_sync(
                                        fid.to_string(),
                                        true,
                                        &fast_graph,
                                        &fast_storage,
                                        &fast_event_tx,
                                        &fast_shared,
                                        &fast_deduper,
                                        dedup_window,
                                        &folder_state,
                                        &folder_sem,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    // Lane 2: Quiet Background Poll Lane (folders + non-active Inbox every 15s;
    // visible Calendar/Tasks every 10s; background Calendar + To Do + Contacts every 60s)
    let bg_shared = Arc::clone(&shared);
    let bg_deduper = Arc::clone(&deduper);
    tokio::spawn(async move {
        let mut mail_tick = time::interval(Duration::from_millis(mail_ms));
        mail_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut active_slow_tick = time::interval(Duration::from_millis(active_slow_ms));
        active_slow_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut slow_tick = time::interval(Duration::from_millis(calendar_ms));
        slow_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut mail_backoff = PeriodicBackoffTracker::default();
        let mut slow_backoff = PeriodicBackoffTracker::default();
        let mut mail_err_backoff = ErrorBackoffState::new(mail_ms);
        let mut slow_err_backoff = ErrorBackoffState::new(calendar_ms);
        let mut breakers = CapabilityCircuitBreakers::default();
        let mut last_folders: Option<Vec<MailFolder>> = None;
        let mut was_idle = false;

        mail_tick.tick().await;
        active_slow_tick.tick().await;
        slow_tick.tick().await;

        let mut shutdown_rx = shutdown_rx;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                cmd = bg_rx.recv() => {
                    match cmd {
                        None => break,
                        Some(SyncCommand::Bootstrap) => {
                            bg_shared.clear_auth_pause();
                            breakers.reset_all();
                            mail_err_backoff.reset_window();
                            slow_err_backoff.reset_window();
                            run_bootstrap_and_emit(
                                &graph,
                                &storage,
                                &event_tx,
                                &bg_shared,
                                &mut mail_err_backoff,
                                &mut breakers,
                                &mut last_folders,
                            )
                            .await;
                        }
                        Some(SyncCommand::RefreshAll) => {
                            bg_shared.clear_auth_pause();
                            breakers.reset_all();
                            mail_err_backoff.reset_window();
                            slow_err_backoff.reset_window();
                            let focus = bg_focus_rx.borrow().clone();
                            run_refresh_all_and_emit(
                                &focus,
                                &graph,
                                &storage,
                                &event_tx,
                                &bg_shared,
                                &mut mail_err_backoff,
                                &mut slow_err_backoff,
                                &mut breakers,
                                &mut last_folders,
                            )
                            .await;
                        }
                        Some(SyncCommand::SyncCalendar) => {
                            let token_fp = current_token_fingerprint(&graph).await;
                            breakers.calendar_disabled = None;
                            if let Some(_slot) = try_acquire_sync_slot(
                                &bg_deduper,
                                "calendar",
                                Some(dedup_window),
                            ) {
                                poll_calendar_quiet(
                                    &graph,
                                    &storage,
                                    &event_tx,
                                    &bg_shared,
                                    &mut slow_err_backoff,
                                    &mut breakers,
                                    &token_fp,
                                )
                                .await;
                                active_slow_tick.reset();
                            }
                        }
                        Some(SyncCommand::SyncTodo { list_id }) => {
                            let token_fp = current_token_fingerprint(&graph).await;
                            breakers.todo_disabled = None;
                            let key = resolve_todo_dedup_key(list_id.as_deref(), &storage).await;
                            if let Some(_slot) = try_acquire_sync_slot(
                                &bg_deduper,
                                &key,
                                Some(dedup_window),
                            ) {
                                poll_todo_quiet(
                                    list_id.as_deref(),
                                    &graph,
                                    &storage,
                                    &event_tx,
                                    &bg_shared,
                                    &mut slow_err_backoff,
                                    &mut breakers,
                                    &token_fp,
                                )
                                .await;
                                active_slow_tick.reset();
                            }
                        }
                        Some(SyncCommand::SyncContacts) => {
                            let token_fp = current_token_fingerprint(&graph).await;
                            breakers.contacts_disabled = None;
                            if let Some(_slot) = try_acquire_sync_slot(
                                &bg_deduper,
                                "contacts",
                                Some(dedup_window),
                            ) {
                                poll_contacts_quiet(
                                    &graph,
                                    &storage,
                                    &event_tx,
                                    &bg_shared,
                                    &mut slow_err_backoff,
                                    &mut breakers,
                                    &token_fp,
                                )
                                .await;
                            }
                        }
                        Some(_) => {}
                    }
                }
                _ = mail_tick.tick() => {
                    let now = Instant::now();
                    let (idle, seq) = bg_shared.idle_snapshot(now);
                    maybe_shrink_on_idle_async(idle, &mut was_idle, &storage);
                    if mail_backoff.on_tick(idle, seq)
                        && !bg_shared.is_auth_paused(now)
                        && !mail_err_backoff.is_backed_off(now)
                    {
                        let focus = bg_focus_rx.borrow().clone();
                        let inbox_is_active = focus.active_view == ActiveView::Mail
                            && is_inbox_folder_active(focus.active_folder_id.as_deref(), &storage)
                                .await;
                        poll_mail_lane2_quiet_with_dedup(
                            &graph,
                            &storage,
                            &event_tx,
                            &bg_shared,
                            &mut mail_err_backoff,
                            &slow_err_backoff,
                            &mut last_folders,
                            !inbox_is_active,
                            Some(&bg_deduper),
                        )
                        .await;
                    }
                }
                _ = active_slow_tick.tick() => {
                    let now = Instant::now();
                    let (idle, _) = bg_shared.idle_snapshot(now);
                    maybe_shrink_on_idle_async(idle, &mut was_idle, &storage);
                    let focus = bg_focus_rx.borrow().clone();
                    if matches!(focus.active_view, ActiveView::Calendar | ActiveView::Tasks)
                        && !bg_shared.is_auth_paused(now)
                        && !slow_err_backoff.is_backed_off(now)
                    {
                        let token_fp = current_token_fingerprint(&graph).await;
                        match focus.active_view {
                            ActiveView::Calendar => {
                                if let Some(_slot) = try_acquire_sync_slot(
                                    &bg_deduper,
                                    "calendar",
                                    Some(dedup_window),
                                ) {
                                    poll_calendar_quiet(
                                        &graph,
                                        &storage,
                                        &event_tx,
                                        &bg_shared,
                                        &mut slow_err_backoff,
                                        &mut breakers,
                                        &token_fp,
                                    )
                                    .await;
                                }
                            }
                            ActiveView::Tasks => {
                                let target_lid = focus.active_todo_list_id.as_deref();
                                let key = resolve_todo_dedup_key(target_lid, &storage).await;
                                if let Some(_slot) = try_acquire_sync_slot(
                                    &bg_deduper,
                                    &key,
                                    Some(dedup_window),
                                ) {
                                    poll_todo_quiet(
                                        target_lid,
                                        &graph,
                                        &storage,
                                        &event_tx,
                                        &bg_shared,
                                        &mut slow_err_backoff,
                                        &mut breakers,
                                        &token_fp,
                                    )
                                    .await;
                                }
                            }
                            ActiveView::Mail => {}
                        }
                    }
                }
                _ = slow_tick.tick() => {
                    let now = Instant::now();
                    let (idle, seq) = bg_shared.idle_snapshot(now);
                    maybe_shrink_on_idle_async(idle, &mut was_idle, &storage);
                    if slow_backoff.on_tick(idle, seq)
                        && !bg_shared.is_auth_paused(now)
                        && !slow_err_backoff.is_backed_off(now)
                    {
                        let focus = bg_focus_rx.borrow().clone();
                        let token_fp = current_token_fingerprint(&graph).await;
                        let cal_slot = if focus.active_view != ActiveView::Calendar {
                            try_acquire_sync_slot(&bg_deduper, "calendar", Some(dedup_window))
                        } else {
                            None
                        };
                        let todo_target = if focus.active_view != ActiveView::Tasks {
                            let target_lid = focus.active_todo_list_id.as_deref();
                            let key = resolve_todo_dedup_key(target_lid, &storage).await;
                            try_acquire_sync_slot(&bg_deduper, &key, Some(dedup_window))
                                .map(|slot| (slot, target_lid))
                        } else {
                            None
                        };
                        let contacts_slot = try_acquire_sync_slot(
                            &bg_deduper,
                            "contacts",
                            Some(DEDUP_COALESCE_WINDOW),
                        );

                        let ran_any =
                            cal_slot.is_some() || todo_target.is_some() || contacts_slot.is_some();
                        if ran_any {
                            let mut cal_backoff = ErrorBackoffState::new(calendar_ms);
                            let mut todo_backoff = ErrorBackoffState::new(calendar_ms);
                            let mut contacts_backoff = ErrorBackoffState::new(calendar_ms);
                            let mut cal_disabled = breakers.calendar_disabled.take();
                            let mut todo_disabled = breakers.todo_disabled.take();
                            let mut contacts_disabled = breakers.contacts_disabled.take();

                            tokio::join!(
                                async {
                                    if let Some(_slot) = cal_slot {
                                        poll_calendar_with_flag(
                                            &graph,
                                            &storage,
                                            &event_tx,
                                            &bg_shared,
                                            &mut cal_backoff,
                                            &mut cal_disabled,
                                            &token_fp,
                                        )
                                        .await;
                                    }
                                },
                                async {
                                    if let Some((_slot, target_lid)) = todo_target {
                                        poll_todo_with_flag(
                                            target_lid,
                                            &graph,
                                            &storage,
                                            &event_tx,
                                            &bg_shared,
                                            &mut todo_backoff,
                                            &mut todo_disabled,
                                            &token_fp,
                                        )
                                        .await;
                                    }
                                },
                                async {
                                    if let Some(_slot) = contacts_slot {
                                        poll_contacts_with_flag(
                                            &graph,
                                            &storage,
                                            &event_tx,
                                            &bg_shared,
                                            &mut contacts_backoff,
                                            &mut contacts_disabled,
                                            &token_fp,
                                        )
                                        .await;
                                    }
                                },
                            );

                            breakers.calendar_disabled = cal_disabled;
                            breakers.todo_disabled = todo_disabled;
                            breakers.contacts_disabled = contacts_disabled;

                            if cal_backoff.is_degraded()
                                || todo_backoff.is_degraded()
                                || contacts_backoff.is_degraded()
                            {
                                slow_err_backoff.record_transient_failure(Instant::now());
                            } else {
                                emit_recovered_if_needed(&mut slow_err_backoff, &event_tx);
                            }
                        }
                    }
                }
            }
        }
    });

    SyncController {
        focus_tx,
        nudge_tx,
        shared,
        shutdown_tx: Some(ctrl_shutdown_tx),
    }
}
