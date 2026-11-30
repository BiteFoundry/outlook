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
    let (focus_tx, focus_rx) = watch::channel(FocusTarget::default());
    let bg_focus_rx = focus_rx.clone();
    let (nudge_tx, nudge_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (bg_tx, bg_rx) = mpsc::unbounded_channel::<SyncCommand>();

    let active_ms = config.active_poll_ms.max(250);
    let mail_ms = config.mail_poll_ms.max(500);
    let calendar_ms = config.calendar_poll_ms.max(1_000);
    let active_slow_ms = calendar_ms.min(ACTIVE_VIEW_SLOW_POLL_MS);
    let dedup_window =
        Duration::from_millis((active_ms / 2).min(DEDUP_COALESCE_WINDOW.as_millis() as u64));
    let shared = Arc::new(SyncSharedState::new());
    let deduper = Arc::new(std::sync::Mutex::new(SyncDeduper::default()));
    let ctrl_shutdown_tx = shutdown_tx.clone();

    let handles = SyncHandles {
        graph,
        storage,
        event_tx,
        shared: Arc::clone(&shared),
        deduper,
        dedup_window,
    };

    // Lane 1: Fast Interactive Lane (message hydration, active folder delta, folder pagination)
    let fast_lane = FastLane {
        h: handles.clone(),
        in_flight_hydrations: Arc::new(std::sync::Mutex::new(HashSet::new())),
        folder_state: Arc::new(std::sync::Mutex::new(ActiveFolderSyncState {
            err_backoff: ErrorBackoffState::new(active_ms),
            restricted_folders: HashSet::new(),
        })),
        folder_sem: Arc::new(Semaphore::new(LANE1_FOLDER_CONCURRENCY)),
        bg_tx,
        shutdown_tx,
    };
    tokio::spawn(fast_lane.run(active_ms, focus_rx, nudge_rx, shutdown_rx.clone()));

    // Lane 2: Quiet Background Poll Lane (folders + non-active Inbox every 15s;
    // visible Calendar/Tasks every 10s; background Calendar + To Do + Contacts every 60s)
    let bg_lane = BgLane {
        h: handles,
        focus_rx: bg_focus_rx,
        calendar_ms,
        mail_backoff: PeriodicBackoffTracker::default(),
        slow_backoff: PeriodicBackoffTracker::default(),
        mail_err_backoff: ErrorBackoffState::new(mail_ms),
        slow_err_backoff: ErrorBackoffState::new(calendar_ms),
        breakers: CapabilityCircuitBreakers::default(),
        last_folders: None,
        was_idle: false,
    };
    tokio::spawn(bg_lane.run(mail_ms, active_slow_ms, bg_rx, shutdown_rx));

    SyncController {
        focus_tx,
        nudge_tx,
        shared,
        shutdown_tx: Some(ctrl_shutdown_tx),
    }
}

#[derive(Clone)]
struct SyncHandles {
    graph: GraphClient,
    storage: Storage,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
    shared: Arc<SyncSharedState>,
    deduper: Arc<std::sync::Mutex<SyncDeduper>>,
    dedup_window: Duration,
}

struct FastLane {
    h: SyncHandles,
    in_flight_hydrations: Arc<std::sync::Mutex<HashSet<String>>>,
    folder_state: Arc<std::sync::Mutex<ActiveFolderSyncState>>,
    folder_sem: Arc<Semaphore>,
    bg_tx: mpsc::UnboundedSender<SyncCommand>,
    shutdown_tx: watch::Sender<bool>,
}

impl FastLane {
    async fn run(
        self,
        active_ms: u64,
        mut focus_rx: watch::Receiver<FocusTarget>,
        mut nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut active_tick = time::interval(Duration::from_millis(active_ms));
        active_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut prev_focus = FocusTarget::default();

        // Consume initial immediate tick so startup waits for explicit bootstrap/focus.
        active_tick.tick().await;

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
                cmd = nudge_rx.recv() => {
                    if !self.handle_command(cmd, &mut active_tick) {
                        break;
                    }
                }
                changed = focus_rx.changed() => {
                    if changed.is_err() {
                        let _ = self.shutdown_tx.send(true);
                        break;
                    }
                    let focus = focus_rx.borrow_and_update().clone();
                    self.handle_focus_change(focus, &mut prev_focus, &mut active_tick);
                }
                _ = active_tick.tick() => {
                    self.handle_active_tick(&focus_rx);
                }
            }
        }
    }

    fn handle_command(&self, cmd: Option<SyncCommand>, active_tick: &mut time::Interval) -> bool {
        match cmd {
            None | Some(SyncCommand::Shutdown) => {
                let _ = self.shutdown_tx.send(true);
                return false;
            }
            Some(
                cmd @ (SyncCommand::Bootstrap
                | SyncCommand::RefreshAll
                | SyncCommand::SyncCalendar
                | SyncCommand::SyncTodo { .. }
                | SyncCommand::SyncContacts),
            ) => {
                self.touch_activity();
                if matches!(cmd, SyncCommand::RefreshAll) {
                    let mut st = self.folder_state.lock().unwrap_or_else(|e| e.into_inner());
                    st.restricted_folders.clear();
                    st.err_backoff.reset_window();
                }
                let _ = self.bg_tx.send(cmd);
            }
            Some(SyncCommand::HydrateMessage { message_id }) => {
                self.touch_activity();
                self.spawn_hydrate(message_id);
            }
            Some(SyncCommand::PrefetchMessages { message_ids }) => {
                if !self.h.shared.is_auth_paused(Instant::now()) {
                    spawn_prefetch_messages(
                        message_ids,
                        &self.h.graph,
                        &self.h.storage,
                        &self.h.event_tx,
                        &self.h.shared,
                        &self.in_flight_hydrations,
                        &self.folder_sem,
                    );
                }
            }
            Some(SyncCommand::SyncFolder { folder_id }) => {
                self.touch_activity();
                {
                    let mut st = self.folder_state.lock().unwrap_or_else(|e| e.into_inner());
                    st.restricted_folders.remove(&folder_id);
                    st.err_backoff.reset_window();
                }
                self.spawn_folder(folder_id, false);
                active_tick.reset();
            }
            Some(SyncCommand::LoadOlderMail {
                folder_id,
                explicit,
                seq,
            }) => {
                self.touch_activity();
                if self.is_restricted(&folder_id) {
                    let _ = self.h.event_tx.send(CoreEvent::MailHistoryPageFinished {
                        folder_id,
                        has_more: None,
                        seq,
                    });
                } else {
                    spawn_load_older_mail(
                        folder_id,
                        explicit,
                        seq,
                        &self.h.graph,
                        &self.h.storage,
                        &self.h.event_tx,
                        &self.h.shared,
                        &self.folder_state,
                        &self.folder_sem,
                    );
                }
            }
            Some(SyncCommand::NotifyUserActivity) => {
                self.h.shared.record_activity(Instant::now());
            }
        }
        true
    }

    fn handle_focus_change(
        &self,
        focus: FocusTarget,
        prev_focus: &mut FocusTarget,
        active_tick: &mut time::Interval,
    ) {
        let now = Instant::now();
        self.h.shared.record_activity(now);
        let folder_changed = focus.active_folder_id != prev_focus.active_folder_id;
        let msg_changed = focus.active_message_id != prev_focus.active_message_id;
        let todo_changed = focus.active_todo_list_id != prev_focus.active_todo_list_id;
        *prev_focus = focus.clone();

        if !self.h.shared.is_auth_paused(now) {
            if let (true, Some(mid)) = (msg_changed, focus.active_message_id.as_deref()) {
                self.spawn_hydrate(mid.to_string());
            }
            if focus.active_view == ActiveView::Mail {
                if let (true, Some(fid)) = (folder_changed, focus.active_folder_id.as_deref()) {
                    if !self.is_restricted(fid) {
                        self.spawn_folder(fid.to_string(), false);
                    }
                }
            }
            if focus.active_view == ActiveView::Tasks {
                if let (true, Some(lid)) = (todo_changed, focus.active_todo_list_id.as_deref()) {
                    let _ = self.bg_tx.send(SyncCommand::SyncTodo {
                        list_id: Some(lid.to_string()),
                    });
                }
            }
        }
        active_tick.reset();
    }

    fn touch_activity(&self) {
        self.h.shared.record_activity(Instant::now());
        self.h.shared.clear_auth_pause();
    }

    fn is_restricted(&self, folder_id: &str) -> bool {
        self.folder_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .restricted_folders
            .contains(folder_id)
    }

    fn spawn_hydrate(&self, message_id: String) {
        spawn_hydrate_message(
            message_id,
            false,
            &self.h.graph,
            &self.h.storage,
            &self.h.event_tx,
            &self.h.shared,
            &self.in_flight_hydrations,
        );
    }

    fn handle_active_tick(&self, focus_rx: &watch::Receiver<FocusTarget>) {
        let now = Instant::now();
        let focus = focus_rx.borrow().clone();
        if self.h.shared.is_auth_paused(now) || focus.active_view != ActiveView::Mail {
            return;
        }
        if let Some(fid) = focus.active_folder_id.as_deref() {
            let can_poll = {
                let st = self.folder_state.lock().unwrap_or_else(|e| e.into_inner());
                !st.err_backoff.is_backed_off(now) && !st.restricted_folders.contains(fid)
            };
            if can_poll {
                self.spawn_folder(fid.to_string(), true);
            }
        }
    }

    fn spawn_folder(&self, folder_id: String, is_periodic: bool) {
        spawn_folder_sync(
            folder_id,
            is_periodic,
            &self.h.graph,
            &self.h.storage,
            &self.h.event_tx,
            &self.h.shared,
            &self.h.deduper,
            self.h.dedup_window,
            &self.folder_state,
            &self.folder_sem,
        );
    }
}

struct BgLane {
    h: SyncHandles,
    focus_rx: watch::Receiver<FocusTarget>,
    calendar_ms: u64,
    mail_backoff: PeriodicBackoffTracker,
    slow_backoff: PeriodicBackoffTracker,
    mail_err_backoff: ErrorBackoffState,
    slow_err_backoff: ErrorBackoffState,
    breakers: CapabilityCircuitBreakers,
    last_folders: Option<Vec<MailFolder>>,
    was_idle: bool,
}

impl BgLane {
    async fn run(
        mut self,
        mail_ms: u64,
        active_slow_ms: u64,
        mut bg_rx: mpsc::UnboundedReceiver<SyncCommand>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut mail_tick = time::interval(Duration::from_millis(mail_ms));
        mail_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut active_slow_tick = time::interval(Duration::from_millis(active_slow_ms));
        active_slow_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut slow_tick = time::interval(Duration::from_millis(self.calendar_ms));
        slow_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

        mail_tick.tick().await;
        active_slow_tick.tick().await;
        slow_tick.tick().await;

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
                    let Some(cmd) = cmd else { break };
                    self.handle_command(cmd, &mut active_slow_tick).await;
                }
                _ = mail_tick.tick() => self.handle_mail_tick().await,
                _ = active_slow_tick.tick() => self.handle_active_slow_tick().await,
                _ = slow_tick.tick() => self.handle_slow_tick().await,
            }
        }
    }

    fn reset_manual_state(&mut self) {
        self.h.shared.clear_auth_pause();
        self.breakers.reset_all();
        self.mail_err_backoff.reset_window();
        self.slow_err_backoff.reset_window();
    }

    async fn handle_command(&mut self, cmd: SyncCommand, active_slow_tick: &mut time::Interval) {
        match cmd {
            SyncCommand::Bootstrap => {
                self.reset_manual_state();
                run_bootstrap_and_emit(
                    &self.h.graph,
                    &self.h.storage,
                    &self.h.event_tx,
                    &self.h.shared,
                    &mut self.mail_err_backoff,
                    &mut self.breakers,
                    &mut self.last_folders,
                )
                .await;
            }
            SyncCommand::RefreshAll => {
                self.reset_manual_state();
                let focus = self.focus_rx.borrow().clone();
                run_refresh_all_and_emit(
                    &focus,
                    &self.h.graph,
                    &self.h.storage,
                    &self.h.event_tx,
                    &self.h.shared,
                    &mut self.mail_err_backoff,
                    &mut self.slow_err_backoff,
                    &mut self.breakers,
                    &mut self.last_folders,
                )
                .await;
            }
            SyncCommand::SyncCalendar => {
                let token_fp = current_token_fingerprint(&self.h.graph).await;
                self.breakers.calendar_disabled = None;
                if self.poll_calendar_if_slot(&token_fp).await {
                    active_slow_tick.reset();
                }
            }
            SyncCommand::SyncTodo { list_id } => {
                let token_fp = current_token_fingerprint(&self.h.graph).await;
                self.breakers.todo_disabled = None;
                if self.poll_todo_if_slot(list_id.as_deref(), &token_fp).await {
                    active_slow_tick.reset();
                }
            }
            SyncCommand::SyncContacts => {
                let token_fp = current_token_fingerprint(&self.h.graph).await;
                self.breakers.contacts_disabled = None;
                if let Some(_slot) =
                    try_acquire_sync_slot(&self.h.deduper, "contacts", Some(self.h.dedup_window))
                {
                    poll_contacts_quiet(
                        &self.h.graph,
                        &self.h.storage,
                        &self.h.event_tx,
                        &self.h.shared,
                        &mut self.slow_err_backoff,
                        &mut self.breakers,
                        &token_fp,
                    )
                    .await;
                }
            }
            _ => {}
        }
    }

    async fn poll_calendar_if_slot(&mut self, token_fp: &str) -> bool {
        let Some(_slot) =
            try_acquire_sync_slot(&self.h.deduper, "calendar", Some(self.h.dedup_window))
        else {
            return false;
        };
        poll_calendar_quiet(
            &self.h.graph,
            &self.h.storage,
            &self.h.event_tx,
            &self.h.shared,
            &mut self.slow_err_backoff,
            &mut self.breakers,
            token_fp,
        )
        .await;
        true
    }

    async fn poll_todo_if_slot(&mut self, list_id: Option<&str>, token_fp: &str) -> bool {
        let key = resolve_todo_dedup_key(list_id, &self.h.storage).await;
        let Some(_slot) = try_acquire_sync_slot(&self.h.deduper, &key, Some(self.h.dedup_window))
        else {
            return false;
        };
        poll_todo_quiet(
            list_id,
            &self.h.graph,
            &self.h.storage,
            &self.h.event_tx,
            &self.h.shared,
            &mut self.slow_err_backoff,
            &mut self.breakers,
            token_fp,
        )
        .await;
        true
    }

    async fn handle_mail_tick(&mut self) {
        let now = Instant::now();
        let (idle, seq) = self.h.shared.idle_snapshot(now);
        maybe_shrink_on_idle_async(idle, &mut self.was_idle, &self.h.storage);
        if self.mail_backoff.on_tick(idle, seq)
            && !self.h.shared.is_auth_paused(now)
            && !self.mail_err_backoff.is_backed_off(now)
        {
            let focus = self.focus_rx.borrow().clone();
            let inbox_is_active = focus.active_view == ActiveView::Mail
                && is_inbox_folder_active(focus.active_folder_id.as_deref(), &self.h.storage).await;
            poll_mail_lane2_quiet_with_dedup(
                &self.h.graph,
                &self.h.storage,
                &self.h.event_tx,
                &self.h.shared,
                &mut self.mail_err_backoff,
                &self.slow_err_backoff,
                &mut self.last_folders,
                !inbox_is_active,
                Some(&self.h.deduper),
            )
            .await;
        }
    }

    async fn handle_active_slow_tick(&mut self) {
        let now = Instant::now();
        let (idle, _) = self.h.shared.idle_snapshot(now);
        maybe_shrink_on_idle_async(idle, &mut self.was_idle, &self.h.storage);
        let focus = self.focus_rx.borrow().clone();
        if !matches!(focus.active_view, ActiveView::Calendar | ActiveView::Tasks)
            || self.h.shared.is_auth_paused(now)
            || self.slow_err_backoff.is_backed_off(now)
        {
            return;
        }
        let token_fp = current_token_fingerprint(&self.h.graph).await;
        if focus.active_view == ActiveView::Calendar {
            self.poll_calendar_if_slot(&token_fp).await;
        } else {
            self.poll_todo_if_slot(focus.active_todo_list_id.as_deref(), &token_fp)
                .await;
        }
    }

    async fn handle_slow_tick(&mut self) {
        let now = Instant::now();
        let (idle, seq) = self.h.shared.idle_snapshot(now);
        maybe_shrink_on_idle_async(idle, &mut self.was_idle, &self.h.storage);
        if !self.slow_backoff.on_tick(idle, seq)
            || self.h.shared.is_auth_paused(now)
            || self.slow_err_backoff.is_backed_off(now)
        {
            return;
        }
        let focus = self.focus_rx.borrow().clone();
        let token_fp = current_token_fingerprint(&self.h.graph).await;
        let cal_slot = (focus.active_view != ActiveView::Calendar)
            .then(|| try_acquire_sync_slot(&self.h.deduper, "calendar", Some(self.h.dedup_window)))
            .flatten();
        let todo_target = if focus.active_view != ActiveView::Tasks {
            let target_lid = focus.active_todo_list_id.as_deref();
            let key = resolve_todo_dedup_key(target_lid, &self.h.storage).await;
            try_acquire_sync_slot(&self.h.deduper, &key, Some(self.h.dedup_window))
                .map(|slot| (slot, target_lid))
        } else {
            None
        };
        let contacts_slot =
            try_acquire_sync_slot(&self.h.deduper, "contacts", Some(DEDUP_COALESCE_WINDOW));

        if cal_slot.is_none() && todo_target.is_none() && contacts_slot.is_none() {
            return;
        }

        let mut cal_backoff = ErrorBackoffState::new(self.calendar_ms);
        let mut todo_backoff = ErrorBackoffState::new(self.calendar_ms);
        let mut contacts_backoff = ErrorBackoffState::new(self.calendar_ms);
        let mut cal_disabled = self.breakers.calendar_disabled.take();
        let mut todo_disabled = self.breakers.todo_disabled.take();
        let mut contacts_disabled = self.breakers.contacts_disabled.take();

        tokio::join!(
            async {
                if let Some(_slot) = cal_slot {
                    poll_calendar_with_flag(
                        &self.h.graph,
                        &self.h.storage,
                        &self.h.event_tx,
                        &self.h.shared,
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
                        &self.h.graph,
                        &self.h.storage,
                        &self.h.event_tx,
                        &self.h.shared,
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
                        &self.h.graph,
                        &self.h.storage,
                        &self.h.event_tx,
                        &self.h.shared,
                        &mut contacts_backoff,
                        &mut contacts_disabled,
                        &token_fp,
                    )
                    .await;
                }
            },
        );

        self.breakers.calendar_disabled = cal_disabled;
        self.breakers.todo_disabled = todo_disabled;
        self.breakers.contacts_disabled = contacts_disabled;

        if cal_backoff.is_degraded() || todo_backoff.is_degraded() || contacts_backoff.is_degraded()
        {
            self.slow_err_backoff
                .record_transient_failure(Instant::now());
        } else {
            emit_recovered_if_needed(&mut self.slow_err_backoff, &self.h.event_tx);
        }
    }
}
