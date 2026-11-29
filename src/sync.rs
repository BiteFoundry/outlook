//! Adaptive two-lane background synchronization engine for Microsoft Outlook
//! (Lane 1: Fast Interactive Lane + Lane 2: Quiet Background Poll Lane).

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{mpsc, watch, Semaphore},
    time::{self, MissedTickBehavior},
};

use crate::{
    config::AppConfig,
    graph::GraphClient,
    models::{
        CoreEvent, MailFolder, MailMessage, NotificationCandidate, SyncCursor, TodoList,
        UserProfile, POLL_RETRY_SUMMARY,
    },
    storage::Storage,
};

const IDLE_THRESHOLD_SECS: u64 = 120;
const DEEP_IDLE_THRESHOLD_SECS: u64 = 600;
const ACTIVE_VIEW_SLOW_POLL_MS: u64 = 10_000;
const DEDUP_COALESCE_WINDOW: Duration = Duration::from_millis(400);
const AUTH_EXPIRY_PAUSE_SECS: u64 = 30;
const MAX_ERROR_BACKOFF_MS: u64 = 300_000;
const HISTORY_EOF_MARKER: &str = "__eof__";
pub(crate) const MAIL_HISTORY_PAGE_SIZE: usize = 50;
const INBOX_PREFETCH_UNREAD_LIMIT: usize = 5;
const ADJACENT_PREFETCH_MAX: usize = 4;
const LANE1_FOLDER_CONCURRENCY: usize = 4;

pub(crate) struct SyncSharedState {
    epoch: Instant,
    last_activity_ms: AtomicU64,
    activity_seq: AtomicU64,
    auth_pause_until_ms: AtomicU64,
    #[cfg(test)]
    test_idle_offset_ms: AtomicU64,
}

impl SyncSharedState {
    pub(crate) fn new() -> Self {
        Self::with_epoch(Instant::now())
    }

    pub(crate) fn with_epoch(epoch: Instant) -> Self {
        Self {
            epoch,
            last_activity_ms: AtomicU64::new(0),
            activity_seq: AtomicU64::new(0),
            auth_pause_until_ms: AtomicU64::new(0),
            #[cfg(test)]
            test_idle_offset_ms: AtomicU64::new(0),
        }
    }

    pub(crate) fn record_activity(&self, now: Instant) {
        let ms = now.saturating_duration_since(self.epoch).as_millis() as u64;
        self.last_activity_ms.store(ms, Ordering::Release);
        #[cfg(test)]
        self.test_idle_offset_ms.store(0, Ordering::Release);
        self.activity_seq.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn idle_snapshot(&self, now: Instant) -> (Duration, u64) {
        let seq = self.activity_seq.load(Ordering::Acquire);
        let last_ms = self.last_activity_ms.load(Ordering::Acquire);
        let now_ms = now.saturating_duration_since(self.epoch).as_millis() as u64;
        let base_idle = now_ms.saturating_sub(last_ms);
        #[cfg(test)]
        let base_idle = base_idle.saturating_add(self.test_idle_offset_ms.load(Ordering::Acquire));
        (Duration::from_millis(base_idle), seq)
    }

    #[cfg(test)]
    pub(crate) fn set_test_idle_offset(&self, offset: Duration) {
        self.test_idle_offset_ms
            .store(offset.as_millis() as u64, Ordering::Release);
    }

    pub(crate) fn pause_auth(&self, now: Instant, duration: Duration) {
        let until_ms = (now.saturating_duration_since(self.epoch) + duration).as_millis() as u64;
        self.auth_pause_until_ms
            .store(until_ms.max(1), Ordering::Release);
    }

    pub(crate) fn clear_auth_pause(&self) {
        self.auth_pause_until_ms.store(0, Ordering::Release);
    }

    pub(crate) fn is_auth_paused(&self, now: Instant) -> bool {
        let until_ms = self.auth_pause_until_ms.load(Ordering::Acquire);
        if until_ms == 0 {
            return false;
        }
        let now_ms = now.saturating_duration_since(self.epoch).as_millis() as u64;
        now_ms < until_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncErrorKind {
    Forbidden403,
    Unauthorized401,
    Transient,
}

fn extract_error_detail_for_status(lower: &str) -> &str {
    if let Some(idx) = lower.find("graph api error (") {
        let rest = &lower[idx..];
        if let Some((_, tail)) = rest.split_once("): ") {
            return tail;
        }
        return rest;
    }
    lower
}

pub(crate) fn classify_sync_error(err: &anyhow::Error) -> SyncErrorKind {
    let lower = format!("{err:#}").to_ascii_lowercase();
    let detail = extract_error_detail_for_status(&lower);

    if detail.contains("403")
        || lower.contains("forbidden")
        || lower.contains("authorization_requestdenied")
        || lower.contains("insufficient")
        || lower.contains("erroraccessdenied")
        || lower.contains("aclcheckfailed")
    {
        return SyncErrorKind::Forbidden403;
    }

    if detail.contains("401") || lower.contains("unauthorized") || lower.contains("token expired") {
        return SyncErrorKind::Unauthorized401;
    }

    SyncErrorKind::Transient
}

pub(crate) fn is_expired_delta_error(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    let detail = extract_error_detail_for_status(&lower);
    detail.contains("410")
        || detail.contains("400")
        || lower.contains("resyncrequired")
        || lower.contains("syncstatenotfound")
        || lower.contains("invalidskiptoken")
        || lower.contains("skiptoken")
}

#[derive(Debug)]
pub(crate) struct ErrorBackoffState {
    base_ms: u64,
    consecutive_failures: u32,
    next_retry_at: Option<Instant>,
    degraded: bool,
}

impl ErrorBackoffState {
    pub(crate) fn new(base_ms: u64) -> Self {
        Self {
            base_ms: base_ms.max(1),
            consecutive_failures: 0,
            next_retry_at: None,
            degraded: false,
        }
    }

    pub(crate) fn compute_backoff_ms(base_ms: u64, failures: u32, jitter_factor: f64) -> u64 {
        let shift = failures.min(6);
        let raw_ms = base_ms
            .saturating_mul(1u64 << shift)
            .min(MAX_ERROR_BACKOFF_MS);
        let jittered = (raw_ms as f64 * jitter_factor).round() as u64;
        jittered.clamp(1, MAX_ERROR_BACKOFF_MS)
    }

    /// Records a transient failure and returns `true` iff this transitions into degraded state.
    pub(crate) fn record_transient_failure(&mut self, now: Instant) -> bool {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let jitter = rand::thread_rng().gen_range(0.8_f64..=1.2_f64);
        let delay_ms = Self::compute_backoff_ms(self.base_ms, self.consecutive_failures, jitter);
        self.next_retry_at = Some(now + Duration::from_millis(delay_ms));
        if !self.degraded {
            self.degraded = true;
            true
        } else {
            false
        }
    }

    /// Resets failure counter and returns `true` iff this transitions out of degraded state.
    pub(crate) fn record_success(&mut self) -> bool {
        self.consecutive_failures = 0;
        self.next_retry_at = None;
        if self.degraded {
            self.degraded = false;
            true
        } else {
            false
        }
    }

    pub(crate) fn reset_window(&mut self) {
        self.consecutive_failures = 0;
        self.next_retry_at = None;
    }

    pub(crate) fn is_backed_off(&self, now: Instant) -> bool {
        self.next_retry_at.is_some_and(|until| now < until)
    }

    pub(crate) fn is_degraded(&self) -> bool {
        self.degraded
    }
}

/// Per-capability `403 Forbidden` circuit-breakers keyed by token fingerprint so missing
/// optional scopes (`Calendars.*`, `Tasks.*`, `Contacts.*`) stop hitting Graph silently.
#[derive(Debug, Default, Clone)]
pub(crate) struct CapabilityCircuitBreakers {
    pub calendar_disabled: Option<String>,
    pub todo_disabled: Option<String>,
    pub contacts_disabled: Option<String>,
}

impl CapabilityCircuitBreakers {
    #[cfg(test)]
    pub(crate) fn is_calendar_disabled(&self, token_fp: &str) -> bool {
        self.calendar_disabled.as_deref() == Some(token_fp)
    }

    #[cfg(test)]
    pub(crate) fn is_todo_disabled(&self, token_fp: &str) -> bool {
        self.todo_disabled.as_deref() == Some(token_fp)
    }

    pub(crate) fn reset_all(&mut self) {
        self.calendar_disabled = None;
        self.todo_disabled = None;
        self.contacts_disabled = None;
    }
}

pub(crate) fn idle_multiplier(idle_duration: Duration) -> u64 {
    let secs = idle_duration.as_secs();
    if secs >= DEEP_IDLE_THRESHOLD_SECS {
        10
    } else if secs >= IDLE_THRESHOLD_SECS {
        4
    } else {
        1
    }
}

#[derive(Debug, Default)]
pub(crate) struct PeriodicBackoffTracker {
    tick_count: u64,
    last_activity_seq: u64,
}

impl PeriodicBackoffTracker {
    pub(crate) fn on_tick(&mut self, idle_duration: Duration, activity_seq: u64) -> bool {
        if activity_seq != self.last_activity_seq {
            self.last_activity_seq = activity_seq;
            self.tick_count = 0;
        }
        let mult = idle_multiplier(idle_duration);
        if mult <= 1 {
            self.tick_count = 0;
            return true;
        }
        self.tick_count = self.tick_count.saturating_add(1);
        self.tick_count.is_multiple_of(mult)
    }
}

#[derive(Debug, Default)]
pub(crate) struct SyncDeduper {
    in_flight: HashSet<String>,
    last_completed: HashMap<String, Instant>,
}

pub(crate) struct SyncInFlightGuard {
    key: String,
    deduper: Arc<std::sync::Mutex<SyncDeduper>>,
}

impl Drop for SyncInFlightGuard {
    fn drop(&mut self) {
        let mut guard = self.deduper.lock().unwrap_or_else(|e| e.into_inner());
        guard.in_flight.remove(&self.key);
        guard
            .last_completed
            .insert(self.key.clone(), Instant::now());
    }
}

pub(crate) fn try_acquire_sync_slot(
    deduper: &Arc<std::sync::Mutex<SyncDeduper>>,
    key: &str,
    min_gap: Option<Duration>,
) -> Option<SyncInFlightGuard> {
    let mut guard = deduper.lock().unwrap_or_else(|e| e.into_inner());
    if guard.in_flight.contains(key) {
        return None;
    }
    if let Some(gap) = min_gap {
        if guard
            .last_completed
            .get(key)
            .is_some_and(|t| t.elapsed() < gap)
        {
            return None;
        }
    }
    guard.in_flight.insert(key.to_string());
    Some(SyncInFlightGuard {
        key: key.to_string(),
        deduper: Arc::clone(deduper),
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveView {
    #[default]
    Mail,
    Calendar,
    Tasks,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusTarget {
    #[serde(default)]
    pub active_view: ActiveView,
    pub active_folder_id: Option<String>,
    pub active_message_id: Option<String>,
    pub active_todo_list_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SyncCommand {
    Bootstrap,
    RefreshAll,
    SyncFolder {
        folder_id: String,
    },
    LoadOlderMail {
        folder_id: String,
        explicit: bool,
        #[serde(default)]
        seq: u64,
    },
    HydrateMessage {
        message_id: String,
    },
    PrefetchMessages {
        message_ids: Vec<String>,
    },
    SyncCalendar,
    SyncTodo {
        list_id: Option<String>,
    },
    SyncContacts,
    NotifyUserActivity,
    Shutdown,
}

#[derive(Clone)]
pub struct SyncController {
    focus_tx: watch::Sender<FocusTarget>,
    nudge_tx: mpsc::UnboundedSender<SyncCommand>,
    shared: Arc<SyncSharedState>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

impl SyncController {
    pub fn from_channels(
        focus_tx: watch::Sender<FocusTarget>,
        nudge_tx: mpsc::UnboundedSender<SyncCommand>,
    ) -> Self {
        Self {
            focus_tx,
            nudge_tx,
            shared: Arc::new(SyncSharedState::new()),
            shutdown_tx: None,
        }
    }

    pub fn set_focus(&self, focus: FocusTarget) {
        self.shared.record_activity(Instant::now());
        let _ = self.focus_tx.send(focus);
    }

    pub fn request(&self, cmd: SyncCommand) {
        if matches!(cmd, SyncCommand::Shutdown) {
            if let Some(tx) = &self.shutdown_tx {
                let _ = tx.send(true);
            }
        }
        let _ = self.nudge_tx.send(cmd);
    }

    pub fn send(&self, cmd: SyncCommand) {
        self.request(cmd);
    }

    pub fn notify_activity(&self) {
        self.shared.record_activity(Instant::now());
        self.request(SyncCommand::NotifyUserActivity);
    }

    #[cfg(test)]
    pub(crate) fn set_idle_for_test(&self, idle: Duration) {
        self.shared.set_test_idle_offset(idle);
    }
}

async fn run_storage<F, T>(storage: &Storage, f: F) -> Result<T>
where
    F: FnOnce(&Storage) -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    let st = storage.clone();
    tokio::task::spawn_blocking(move || f(&st))
        .await
        .map_err(|e| anyhow::anyhow!("Storage blocking task failed: {e}"))?
}

async fn current_token_fingerprint(graph: &GraphClient) -> String {
    match graph.auth().current_tokens().await {
        Some(tokens) => {
            let mut hasher = Sha256::new();
            hasher.update(tokens.access_token.as_bytes());
            crate::hex_encode(hasher.finalize())
        }
        None => String::new(),
    }
}

pub(crate) fn default_calendar_window() -> (String, String) {
    let now = chrono::Utc::now();
    let start = (now - chrono::Duration::days(7)).to_rfc3339();
    let end = (now + chrono::Duration::days(30)).to_rfc3339();
    (start, end)
}

/// Lower bound for calendar views read from the cache: the same "now - 7 days" the sync engine fetches from.
pub(crate) fn calendar_cache_window_start() -> String {
    default_calendar_window().0
}

fn pick_default_todo_list(lists: &[TodoList]) -> Option<&TodoList> {
    lists
        .iter()
        .find(|l| {
            l.wellknown_list_name
                .as_deref()
                .is_some_and(|w| w.eq_ignore_ascii_case("defaultList"))
        })
        .or_else(|| lists.first())
}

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

fn emit_recovered_if_needed(
    err_backoff: &mut ErrorBackoffState,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
) {
    if err_backoff.record_success() {
        let _ = event_tx.send(CoreEvent::SyncStateChanged {
            busy: false,
            summary: "Synced".to_string(),
        });
    }
}

fn handle_quiet_mail_error(
    err: &anyhow::Error,
    folder_id: Option<&str>,
    shared: &SyncSharedState,
    restricted_folders: &mut HashSet<String>,
    err_backoff: &mut ErrorBackoffState,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
) {
    match classify_sync_error(err) {
        SyncErrorKind::Forbidden403 => {
            if let Some(fid) = folder_id {
                restricted_folders.insert(fid.to_string());
            }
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
}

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

struct ActiveFolderSyncState {
    err_backoff: ErrorBackoffState,
    restricted_folders: HashSet<String>,
}

#[allow(clippy::too_many_arguments)]
fn spawn_folder_sync(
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
fn spawn_load_older_mail(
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
fn spawn_prefetch_messages(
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

fn spawn_hydrate_message(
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

async fn hydrate_message_if_needed(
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

async fn prefetch_unread_bodies(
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

async fn load_older_mail_page(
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

async fn resolve_canonical_folder_id(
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
    let resume_scope_for_read = resume_scope.clone();
    let scope_for_read = scope_key.clone();
    let fid_for_read = real_folder_id.clone();
    let alias_for_read = folder_alias.clone();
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

    let mut is_full_bootstrap = existing_delta_link.is_none();
    if is_full_bootstrap && event_tx.is_some() && !had_initial {
        // Keep fast first-page listing on initial empty interactive load so UI renders promptly
        // before full folder delta bootstrap finishes.
        let _ = sync_mail_folder_first_page(&real_folder_id, had_initial, graph, storage, event_tx)
            .await;
    }

    // Only budget-limited callers continue an unfinished bootstrap. Unbounded callers (the sync
    // engine) restart the round so they can reconcile the whole folder against what they saw.
    let mut resumed = is_full_bootstrap && max_pages.is_some() && saved_resume_link.is_some();
    let mut next_link: Option<String> = if resumed {
        saved_resume_link.clone()
    } else {
        existing_delta_link.clone()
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
    let hist_link = prev_cursor
        .as_ref()
        .and_then(|c| c.history_next_link.clone());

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
                // Persist cleared expired cursor immediately so an interrupted re-bootstrap
                // retries a full delta instead of replaying the dead token.
                tried_expired_reset = true;
                let expired_scope = scope_key.clone();
                let expired_hist = hist_link.clone();
                let _ = run_storage(storage, move |st| {
                    st.upsert_sync_cursor(&SyncCursor {
                        scope_key: expired_scope,
                        delta_link: None,
                        history_next_link: expired_hist,
                        last_synced_at: chrono::Utc::now().to_rfc3339(),
                    })
                })
                .await;
                if saved_resume_link.is_some() {
                    store_mail_delta_resume_link(storage, &resume_scope, None).await;
                }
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

        if let (None, Some(next)) = (&page.delta_link, page.next_link) {
            let next_key =
                crate::graph::mail::canonical_delta_url_key(&real_folder_id, Some(&next));
            if !seen_urls.insert(next_key) {
                anyhow::bail!(
                    "Cyclic or repeated @odata.nextLink detected during mail delta sync for folder {real_folder_id}: {next}"
                );
            }

            let fid_p = real_folder_id.clone();
            let alias_p = folder_alias.clone();
            let incoming_p = page.upserted;
            let removed_p = page.removed_ids;
            let need_notify = had_initial && notify_candidate.is_none();
            let (changed, deleted, page_notify) = run_storage(storage, move |st| {
                let cand = if need_notify {
                    find_new_unread_mail_candidate(&fid_p, st, &incoming_p)
                } else {
                    None
                };
                let (c, d) = st.apply_mail_folder_delta_page(
                    &fid_p,
                    alias_p.as_deref(),
                    &incoming_p,
                    &removed_p,
                )?;
                Ok((c, d, cand))
            })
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

        let delta_complete = page.delta_link.is_some();
        let final_reconcile = if is_full_bootstrap && delta_complete {
            reconcile_seen.take()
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
            existing_delta_link.clone()
        };

        let fid_clone = real_folder_id.clone();
        let alias_clone = folder_alias.clone();
        let incoming_final = page.upserted;
        let removed_final = page.removed_ids;
        let need_notify = had_initial && notify_candidate.is_none();
        let cursor = SyncCursor {
            scope_key: scope_key.clone(),
            delta_link: effective_delta,
            history_next_link: hist_link.clone(),
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        };

        let (changed, deleted, page_notify) = run_storage(storage, move |st| {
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
        .await?;
        total_changed += changed;
        total_deleted += deleted;
        if notify_candidate.is_none() {
            notify_candidate = page_notify;
        }
        if saved_resume_link.is_some() {
            // The round ended (or the server ended it without a delta link): the resume point is spent.
            store_mail_delta_resume_link(storage, &resume_scope, None).await;
        }
        break;
    }

    if let Some(tx) = event_tx {
        if !is_periodic || total_changed > 0 || total_deleted > 0 {
            let fid_list = real_folder_id.clone();
            let stored_msgs = run_storage(storage, move |st| {
                st.list_mail_summaries_filtered(Some(&fid_list), false, false, false, 150)
            })
            .await?;
            let _ = tx.send(CoreEvent::MailMessagesUpdated {
                folder_id: real_folder_id.clone(),
                messages: stored_msgs,
                notify_candidate,
            });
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

async fn is_inbox_folder_active(active_folder_id: Option<&str>, storage: &Storage) -> bool {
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

async fn resolve_todo_dedup_key(list_id: Option<&str>, storage: &Storage) -> String {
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

async fn sync_mail_folder_deduped(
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

async fn sync_mail_folder(
    folder_id: &str,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    is_periodic: bool,
) -> Result<()> {
    sync_mail_folder_delta(folder_id, graph, storage, Some(event_tx), is_periodic).await?;
    Ok(())
}

async fn poll_mail_folders_quiet(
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
async fn poll_mail_lane2_quiet(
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
async fn poll_mail_lane2_quiet_with_dedup(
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

pub(crate) async fn poll_calendar_quiet(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    token_fp: &str,
) {
    poll_calendar_with_flag(
        graph,
        storage,
        event_tx,
        shared,
        err_backoff,
        &mut breakers.calendar_disabled,
        token_fp,
    )
    .await;
}

async fn poll_calendar_with_flag(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    calendar_disabled: &mut Option<String>,
    token_fp: &str,
) {
    if calendar_disabled.as_deref() == Some(token_fp) {
        return;
    }

    let (start_iso, end_iso) = default_calendar_window();
    let cursor = run_storage(storage, |st| st.get_sync_cursor("calendar_delta"))
        .await
        .ok()
        .flatten();
    let today_utc = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let stale_day_cursor = cursor.as_ref().is_some_and(|c| {
        c.last_synced_at
            .trim()
            .get(..10)
            .is_some_and(|day| day != today_utc.as_str())
    });
    let effective_cursor_link = if stale_day_cursor {
        None
    } else {
        cursor
            .as_ref()
            .and_then(|c| c.delta_link.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let had_delta_link = effective_cursor_link.is_some();

    let delta_res = graph
        .delta_calendar_view(&start_iso, &end_iso, effective_cursor_link)
        .await;

    let res = match delta_res {
        Ok((events, removed_ids, new_delta_link)) => {
            let delta_complete = new_delta_link
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some();
            let reconcile_window = !had_delta_link && delta_complete;
            let effective_delta =
                new_delta_link.or_else(|| cursor.as_ref().and_then(|c| c.delta_link.clone()));
            let sync_cursor = SyncCursor {
                scope_key: "calendar_delta".to_string(),
                delta_link: effective_delta,
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            };
            let s_iso = start_iso.clone();
            let e_iso = end_iso.clone();
            let stored = run_storage(storage, move |st| {
                let has_changes = st.apply_calendar_delta(
                    &s_iso,
                    &e_iso,
                    &events,
                    &removed_ids,
                    reconcile_window,
                    &sync_cursor,
                )?;
                if has_changes {
                    let list = st.list_calendar_events(Some(&s_iso), None, 200)?;
                    Ok(Some(list))
                } else {
                    Ok(None)
                }
            })
            .await;
            match stored {
                Ok(Some(list)) => {
                    let _ = event_tx.send(CoreEvent::CalendarEventsUpdated(list));
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(err) => Err(err),
            }
        }
        Err(err) if is_expired_delta_error(&err) => {
            match graph
                .list_calendar_view_complete(&start_iso, &end_iso, 100)
                .await
            {
                Ok((events, reached_end)) => {
                    let to_store = events.clone();
                    let s_iso = start_iso.clone();
                    let e_iso = end_iso.clone();
                    let list = run_storage(storage, move |st| {
                        st.upsert_sync_cursor(&SyncCursor {
                            scope_key: "calendar_delta".to_string(),
                            delta_link: None,
                            history_next_link: None,
                            last_synced_at: chrono::Utc::now().to_rfc3339(),
                        })?;
                        if reached_end {
                            st.replace_calendar_events_in_window(&s_iso, &e_iso, &to_store)?;
                        } else {
                            st.upsert_calendar_events(&to_store)?;
                        }
                        st.list_calendar_events(Some(&s_iso), None, 200)
                    })
                    .await
                    .unwrap_or(events);
                    let _ = event_tx.send(CoreEvent::CalendarEventsUpdated(list));
                    Ok(())
                }
                Err(fallback_err) => Err(fallback_err),
            }
        }
        Err(err) => Err(err),
    };

    if let Err(err) = res {
        match classify_sync_error(&err) {
            SyncErrorKind::Forbidden403 => {
                *calendar_disabled = Some(token_fp.to_string());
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
    } else {
        emit_recovered_if_needed(err_backoff, event_tx);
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
async fn poll_todo_with_flag(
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

pub(crate) async fn poll_contacts_quiet(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    token_fp: &str,
) {
    poll_contacts_with_flag(
        graph,
        storage,
        event_tx,
        shared,
        err_backoff,
        &mut breakers.contacts_disabled,
        token_fp,
    )
    .await;
}

async fn poll_contacts_with_flag(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    contacts_disabled: &mut Option<String>,
    token_fp: &str,
) {
    if contacts_disabled.as_deref() == Some(token_fp) {
        return;
    }

    match graph.list_contacts_complete(100).await {
        Ok((contacts, reached_end)) => {
            let to_store = contacts.clone();
            if run_storage(storage, move |st| {
                if reached_end {
                    st.replace_personal_contacts(&to_store)
                } else {
                    st.upsert_contacts(&to_store)
                }
            })
            .await
            .is_ok()
            {
                let _ = event_tx.send(CoreEvent::ContactsUpdated(contacts));
            }
            emit_recovered_if_needed(err_backoff, event_tx);
        }
        Err(err) => match classify_sync_error(&err) {
            SyncErrorKind::Forbidden403 => {
                *contacts_disabled = Some(token_fp.to_string());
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
        },
    }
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

async fn run_bootstrap_and_emit(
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
async fn run_refresh_all_and_emit(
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

#[cfg_attr(not(test), allow(dead_code))]
fn maybe_shrink_on_idle(idle_duration: Duration, was_idle: &mut bool, storage: &Storage) {
    if idle_duration >= Duration::from_secs(IDLE_THRESHOLD_SECS) {
        if !*was_idle {
            *was_idle = true;
            storage.shrink_memory();
        }
    } else {
        *was_idle = false;
    }
}

fn maybe_shrink_on_idle_async(idle_duration: Duration, was_idle: &mut bool, storage: &Storage) {
    if idle_duration >= Duration::from_secs(IDLE_THRESHOLD_SECS) {
        if !*was_idle {
            *was_idle = true;
            let st = storage.clone();
            tokio::task::spawn_blocking(move || st.shrink_memory());
        }
    } else {
        *was_idle = false;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthManager, StoredTokens};
    use crate::models::EmailRecipient;

    fn mock_client(base_url: String) -> GraphClient {
        let cfg = AppConfig {
            graph_base_url: base_url,
            ..AppConfig::default()
        };
        let tok = StoredTokens {
            access_token: "test-access-token".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u1".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = AuthManager::from_tokens(cfg.clone(), tok);
        GraphClient::new(cfg, auth).unwrap().with_my_user_id("u1")
    }

    #[tokio::test]
    async fn test_403_capability_circuit_breakers_trip_silently() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::atomic::AtomicUsize;

        let cal_hits = Arc::new(AtomicUsize::new(0));
        let todo_hits = Arc::new(AtomicUsize::new(0));
        let cal_c = Arc::clone(&cal_hits);
        let todo_c = Arc::clone(&todo_hits);

        let app = Router::new()
            .route(
                "/v1.0/me/calendarView/delta",
                get(move || {
                    cal_c.fetch_add(1, Ordering::SeqCst);
                    async {
                        (
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": { "code": "ErrorAccessDenied", "message": "Access is denied" }
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/todo/lists",
                get(move || {
                    todo_c.fetch_add(1, Ordering::SeqCst);
                    async {
                        (
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({
                                "error": { "code": "Forbidden", "message": "Insufficient privileges" }
                            })),
                        )
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(format!("http://{addr}/v1.0"));
        let storage = Storage::open_in_memory().unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let shared = SyncSharedState::new();
        let mut backoff = ErrorBackoffState::new(60_000);
        let mut breakers = CapabilityCircuitBreakers::default();
        let fp = current_token_fingerprint(&client).await;

        // First call gets 403 and trips both circuit breakers silently
        poll_calendar_quiet(
            &client,
            &storage,
            &event_tx,
            &shared,
            &mut backoff,
            &mut breakers,
            &fp,
        )
        .await;
        poll_todo_quiet(
            None,
            &client,
            &storage,
            &event_tx,
            &shared,
            &mut backoff,
            &mut breakers,
            &fp,
        )
        .await;
        assert!(breakers.is_calendar_disabled(&fp));
        assert!(breakers.is_todo_disabled(&fp));
        assert_eq!(cal_hits.load(Ordering::SeqCst), 1);
        assert_eq!(todo_hits.load(Ordering::SeqCst), 1);

        // Second call does NOT hit Graph at all
        poll_calendar_quiet(
            &client,
            &storage,
            &event_tx,
            &shared,
            &mut backoff,
            &mut breakers,
            &fp,
        )
        .await;
        poll_todo_quiet(
            None,
            &client,
            &storage,
            &event_tx,
            &shared,
            &mut backoff,
            &mut breakers,
            &fp,
        )
        .await;
        assert_eq!(cal_hits.load(Ordering::SeqCst), 1);
        assert_eq!(todo_hits.load(Ordering::SeqCst), 1);

        // Zero SyncError and zero POLL_RETRY_SUMMARY emitted on 403
        assert!(event_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn test_quiet_poll_retry_summary_and_recovery_without_sync_error() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::atomic::AtomicBool;

        let fail_mode = Arc::new(AtomicBool::new(true));
        let fail_c1 = Arc::clone(&fail_mode);
        let fail_c2 = Arc::clone(&fail_mode);
        let fail_c3 = Arc::clone(&fail_mode);

        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(move || {
                    let should_fail = fail_c1.load(Ordering::SeqCst);
                    async move {
                        if should_fail {
                            (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({ "error": { "code": "InternalServerError", "message": "transient" } })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({
                                    "value": [{
                                        "id": "fld-inbox",
                                        "displayName": "Inbox",
                                        "wellKnownName": "inbox",
                                        "childFolderCount": 0,
                                        "unreadItemCount": 0,
                                        "totalItemCount": 0
                                    }]
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/{fid}/messages",
                get(move || {
                    let should_fail = fail_c3.load(Ordering::SeqCst);
                    async move {
                        if should_fail {
                            (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(serde_json::json!({ "error": { "code": "ServiceUnavailable", "message": "busy" } })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({ "value": [] })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/{fid}/messages/delta",
                get(move || {
                    let should_fail = fail_c2.load(Ordering::SeqCst);
                    async move {
                        if should_fail {
                            (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(serde_json::json!({ "error": { "code": "ServiceUnavailable", "message": "busy" } })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({
                                    "value": [],
                                    "@odata.deltaLink": "https://example.com/delta?tok=1"
                                })),
                            )
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(format!("http://{addr}/v1.0"));
        let storage = Storage::open_in_memory().unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let shared = SyncSharedState::new();
        let mut mail_backoff = ErrorBackoffState::new(15_000);
        let slow_backoff = ErrorBackoffState::new(60_000);
        let mut last_folders = None;

        // First transient failure emits POLL_RETRY_SUMMARY (never SyncError!)
        poll_mail_lane2_quiet(
            &client,
            &storage,
            &event_tx,
            &shared,
            &mut mail_backoff,
            &slow_backoff,
            &mut last_folders,
        )
        .await;
        assert!(mail_backoff.is_degraded());

        let ev1 = event_rx.try_recv().unwrap();
        assert!(matches!(
            ev1,
            CoreEvent::SyncStateChanged { busy: false, ref summary } if summary == POLL_RETRY_SUMMARY
        ));
        assert!(event_rx.try_recv().is_err());

        // Recovery transitions back to "Synced"
        fail_mode.store(false, Ordering::SeqCst);
        poll_mail_lane2_quiet(
            &client,
            &storage,
            &event_tx,
            &shared,
            &mut mail_backoff,
            &slow_backoff,
            &mut last_folders,
        )
        .await;
        assert!(!mail_backoff.is_degraded());

        let mut saw_synced = false;
        while let Ok(ev) = event_rx.try_recv() {
            assert!(!matches!(ev, CoreEvent::SyncError(_)));
            if matches!(
                ev,
                CoreEvent::SyncStateChanged { busy: false, ref summary } if summary == "Synced"
            ) {
                saw_synced = true;
            }
        }
        assert!(saw_synced);
    }

    #[tokio::test]
    async fn test_spawn_sync_engine_lifecycle_and_idle_shrink() {
        let config = AppConfig::default();
        let client = mock_client("http://127.0.0.1:1/v1.0".to_string());
        let storage = Storage::open_in_memory().unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let ctrl = spawn_sync_engine(config, client, storage.clone(), event_tx);
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Mail,
            active_folder_id: Some("inbox".to_string()),
            active_message_id: None,
            active_todo_list_id: None,
        });
        ctrl.notify_activity();
        ctrl.request(SyncCommand::Shutdown);

        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while event_rx.recv().await.is_some() {}
        })
        .await;
        assert!(closed.is_ok());

        let mut was_idle = false;
        maybe_shrink_on_idle(
            Duration::from_secs(IDLE_THRESHOLD_SECS),
            &mut was_idle,
            &storage,
        );
        assert!(was_idle);

        let incoming = vec![MailMessage {
            id: "m-new".to_string(),
            internet_message_id: None,
            conversation_id: None,
            folder_id: Some("inbox".to_string()),
            subject: "Alert".to_string(),
            from: Some(EmailRecipient {
                name: Some("Alice".to_string()),
                address: "alice@example.com".to_string(),
            }),
            to_recipients: Vec::new(),
            cc_recipients: Vec::new(),
            bcc_recipients: Vec::new(),
            reply_to: Vec::new(),
            received_at: "2026-11-18T12:00:00Z".to_string(),
            sent_at: None,
            last_modified_at: None,
            is_read: false,
            is_draft: false,
            flagged: false,
            importance: "normal".to_string(),
            inference_classification: None,
            has_attachments: false,
            body_loaded: false,
            preview: "Server alert".to_string(),
            body_html: String::new(),
            body_plain: String::new(),
            attachments: Vec::new(),
            meeting_request: None,
            web_link: None,
            ..Default::default()
        }];
        let cand = find_new_unread_mail_candidate("inbox", &storage, &incoming).unwrap();
        assert_eq!(cand.item_id, "m-new");
        assert_eq!(cand.subject, "Alert");
    }

    #[tokio::test]
    async fn test_sync_mail_folder_initial_uses_fast_page_and_bootstraps_delta() {
        use axum::{routing::get, Json, Router};
        use std::sync::atomic::AtomicUsize;

        let delta_hits = Arc::new(AtomicUsize::new(0));
        let delta_hits_c = Arc::clone(&delta_hits);
        let page_hits = Arc::new(AtomicUsize::new(0));
        let page_hits_c = Arc::clone(&page_hits);

        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    Json(serde_json::json!({
                        "value": [{
                            "id": "fld-inbox",
                            "displayName": "Inbox",
                            "wellKnownName": "inbox",
                            "childFolderCount": 0,
                            "unreadItemCount": 1,
                            "totalItemCount": 2
                        }]
                    }))
                }),
            )
            .route(
                "/v1.0/me/mailFolders/{fid}/messages",
                get(move || {
                    page_hits_c.fetch_add(1, Ordering::SeqCst);
                    async {
                        Json(serde_json::json!({
                            "value": [
                                {
                                    "id": "m1",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Fast Page 1",
                                    "receivedDateTime": "2026-11-18T10:00:00Z",
                                    "isRead": false,
                                    "bodyPreview": "Preview 1"
                                },
                                {
                                    "id": "m2",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Fast Page 2",
                                    "receivedDateTime": "2026-11-18T09:00:00Z",
                                    "isRead": true,
                                    "bodyPreview": "Preview 2"
                                }
                            ],
                            "@odata.nextLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages?$skip=50"
                        }))
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/{fid}/messages/delta",
                get(move || {
                    delta_hits_c.fetch_add(1, Ordering::SeqCst);
                    async {
                        Json(serde_json::json!({
                            "value": [
                                {
                                    "id": "m1",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Fast Page 1",
                                    "receivedDateTime": "2026-11-18T10:00:00Z",
                                    "isRead": false,
                                    "bodyPreview": "Preview 1"
                                },
                                {
                                    "id": "m2",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Fast Page 2",
                                    "receivedDateTime": "2026-11-18T09:00:00Z",
                                    "isRead": true,
                                    "bodyPreview": "Preview 2"
                                }
                            ],
                            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(format!("http://{addr}/v1.0"));
        let storage = Storage::open_in_memory().unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        sync_mail_folder("inbox", &client, &storage, &event_tx, false)
            .await
            .unwrap();

        assert_eq!(page_hits.load(Ordering::SeqCst), 1);
        assert_eq!(delta_hits.load(Ordering::SeqCst), 1);

        let hist_cursor = storage
            .get_sync_cursor("mail_history:fld-inbox")
            .unwrap()
            .expect("history cursor stored under real folder ID");
        assert_eq!(
            hist_cursor.history_next_link.as_deref(),
            Some("https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages?$skip=50")
        );
        let delta_cursor = storage
            .get_sync_cursor("mail_delta:fld-inbox")
            .unwrap()
            .expect("delta cursor stored under real folder ID");
        assert!(delta_cursor
            .delta_link
            .as_deref()
            .is_some_and(|l| l.contains("deltatoken=d1")));

        let ev = event_rx.try_recv().expect("MailMessagesUpdated emitted");
        match ev {
            CoreEvent::MailMessagesUpdated {
                folder_id,
                messages,
                ..
            } => {
                assert_eq!(folder_id, "fld-inbox");
                assert_eq!(messages.len(), 2);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_concurrent_hydrate_message_emits_body_loaded_and_coalesces() {
        use axum::{extract::Path as AxumPath, routing::get, Json, Router};
        use std::sync::atomic::AtomicUsize;

        let msg_hits = Arc::new(AtomicUsize::new(0));
        let msg_hits_c = Arc::clone(&msg_hits);

        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders/inbox/messages",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    Json(serde_json::json!({ "value": [] }))
                }),
            )
            .route(
                "/v1.0/me/messages/{id}",
                get(move |AxumPath(id): AxumPath<String>| {
                    let hits = Arc::clone(&msg_hits_c);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        Json(serde_json::json!({
                            "id": id,
                            "parentFolderId": "inbox",
                            "subject": "Hydrated Subject",
                            "receivedDateTime": "2026-11-18T11:00:00Z",
                            "bodyPreview": "Preview",
                            "body": { "contentType": "html", "content": "<p>Full concurrent body</p>" }
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(format!("http://{addr}/v1.0"));
        let storage = Storage::open_in_memory().unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let ctrl = spawn_sync_engine(AppConfig::default(), client, storage.clone(), event_tx);
        ctrl.request(SyncCommand::SyncFolder {
            folder_id: "inbox".to_string(),
        });
        ctrl.request(SyncCommand::HydrateMessage {
            message_id: "msg-1".to_string(),
        });
        ctrl.request(SyncCommand::HydrateMessage {
            message_id: "msg-1".to_string(),
        });
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Mail,
            active_folder_id: None,
            active_message_id: Some("msg-1".to_string()),
            active_todo_list_id: None,
        });

        let hydrated = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(ev) = event_rx.recv().await {
                if let CoreEvent::MailMessageHydrated(msg) = ev {
                    return msg;
                }
            }
            panic!("channel closed without MailMessageHydrated");
        })
        .await
        .expect("timed out waiting for hydration");

        assert_eq!(hydrated.id, "msg-1");
        assert!(hydrated.body_loaded);
        assert!(hydrated.body_plain.contains("Full concurrent body"));
        assert_eq!(msg_hits.load(Ordering::SeqCst), 1);

        ctrl.request(SyncCommand::Shutdown);
    }

    #[tokio::test]
    async fn test_bootstrap_outlook_fetches_sentitems() {
        use axum::{routing::get, Json, Router};

        let app = Router::new()
            .route(
                "/v1.0/me",
                get(|| async {
                    Json(serde_json::json!({
                        "id": "u1",
                        "displayName": "Tester",
                        "mail": "me@example.com"
                    }))
                }),
            )
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    Json(serde_json::json!({
                        "value": [
                            { "id": "fld-inbox", "displayName": "받은 편지함", "childFolderCount": 0 },
                            { "id": "fld-sent", "displayName": "보낸 편지함", "childFolderCount": 0 }
                        ]
                    }))
                }),
            )
            .route(
                "/v1.0/me/mailFolders/fld-inbox/messages/delta",
                get(|| async {
                    Json(serde_json::json!({
                        "value": [{
                            "id": "in-1",
                            "parentFolderId": "fld-inbox",
                            "subject": "Inbox Mail",
                            "receivedDateTime": "2026-11-18T10:00:00Z",
                            "isRead": true
                        }],
                        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=in1"
                    }))
                }),
            )
            .route(
                "/v1.0/me/mailFolders/fld-sent/messages/delta",
                get(|| async {
                    Json(serde_json::json!({
                        "value": [{
                            "id": "sent-1",
                            "parentFolderId": "fld-sent",
                            "subject": "Sent Mail",
                            "receivedDateTime": "2026-11-18T09:00:00Z",
                            "isRead": true
                        }],
                        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-sent/messages/delta?$deltatoken=sent1"
                    }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(format!("http://{addr}/v1.0"));
        let storage = Storage::open_in_memory().unwrap();
        bootstrap_outlook(&client, &storage).await.unwrap();

        let sent_msgs = storage
            .list_mail_messages(Some("sentitems"), false, false, false, 10)
            .unwrap();
        assert_eq!(sent_msgs.len(), 1);
        assert_eq!(sent_msgs[0].id, "sent-1");
    }

    #[tokio::test]
    async fn test_sync_mail_folder_delta_multipage_interrupted_reconcile_and_expired() {
        use axum::{
            extract::RawQuery, http::StatusCode, response::IntoResponse, routing::get, Json, Router,
        };
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        let fail_page2 = Arc::new(AtomicBool::new(true));
        let fail_page2_c = Arc::clone(&fail_page2);
        let expire_token = Arc::new(AtomicBool::new(false));
        let expire_token_c = Arc::clone(&expire_token);
        let post_expire_removed = Arc::new(AtomicBool::new(false));
        let post_expire_removed_c = Arc::clone(&post_expire_removed);
        let delta_calls = Arc::new(AtomicUsize::new(0));
        let delta_calls_c = Arc::clone(&delta_calls);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_for_router = format!("http://{addr}/v1.0");
        let base_c = base_for_router.clone();

        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    Json(serde_json::json!({
                        "value": [
                            { "id": "fld-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "childFolderCount": 0, "unreadItemCount": 1, "totalItemCount": 6 },
                            { "id": "fld-archive", "displayName": "Archive", "wellKnownName": "archive", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 1 }
                        ]
                    }))
                }),
            )
            .route(
                "/v1.0/me/mailFolders/fld-inbox/messages/delta",
                get(move |RawQuery(query): RawQuery| {
                    let q = query.unwrap_or_default();
                    let fail_p2 = Arc::clone(&fail_page2_c);
                    let expire = Arc::clone(&expire_token_c);
                    let after_exp = Arc::clone(&post_expire_removed_c);
                    let calls = Arc::clone(&delta_calls_c);
                    let base = base_c.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        if q.contains("deltatoken=d1") {
                            if expire.load(Ordering::SeqCst) {
                                return (
                                    StatusCode::GONE,
                                    Json(serde_json::json!({
                                        "error": { "code": "syncStateNotFound", "message": "Delta token expired" }
                                    })),
                                )
                                    .into_response();
                            }
                            return Json(serde_json::json!({
                                "value": [
                                    { "id": "m-page1", "@removed": { "reason": "deleted" } },
                                    { "id": "m-moved-same-id", "@removed": { "reason": "deleted" } }
                                ],
                                "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d2")
                            }))
                            .into_response();
                        }

                        if q.contains("page=2") {
                            if fail_p2.load(Ordering::SeqCst) {
                                return (
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(serde_json::json!({
                                        "error": { "code": "InternalServerError", "message": "Simulated mid-delta failure" }
                                    })),
                                )
                                    .into_response();
                            }
                            return Json(serde_json::json!({
                                "value": [{
                                    "id": "m-page2",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Page 2 Mail",
                                    "receivedDateTime": "2026-11-18T10:02:00Z",
                                    "isRead": true
                                }],
                                "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=3")
                            }))
                            .into_response();
                        }
                        if q.contains("page=3") {
                            return Json(serde_json::json!({
                                "value": [{
                                    "id": "m-page3",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Page 3 Mail",
                                    "receivedDateTime": "2026-11-18T10:03:00Z",
                                    "isRead": true
                                }],
                                "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=4")
                            }))
                            .into_response();
                        }
                        if q.contains("page=4") {
                            return Json(serde_json::json!({
                                "value": [{
                                    "id": "m-page4",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Page 4 Mail",
                                    "receivedDateTime": "2026-11-18T10:04:00Z",
                                    "isRead": true
                                }],
                                "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=5")
                            }))
                            .into_response();
                        }
                        if q.contains("page=5") {
                            let val = if after_exp.load(Ordering::SeqCst) {
                                serde_json::json!([])
                            } else {
                                serde_json::json!([{
                                    "id": "m-page5",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Page 5 Mail",
                                    "receivedDateTime": "2026-11-18T10:05:00Z",
                                    "isRead": false
                                }])
                            };
                            return Json(serde_json::json!({
                                "value": val,
                                "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1")
                            }))
                            .into_response();
                        }

                        // Page 1 of initial delta
                        Json(serde_json::json!({
                            "value": [{
                                "id": "m-page1",
                                "parentFolderId": "fld-inbox",
                                "subject": "Page 1 Mail",
                                "receivedDateTime": "2026-11-18T10:01:00Z",
                                "isRead": false
                            }],
                            "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=2")
                        }))
                        .into_response()
                    }
                }),
            );

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_for_router);
        let storage = Storage::open_in_memory().unwrap();
        // Seed a stale ghost in inbox AND a moved item already in archive (same ID)
        storage
            .upsert_mail_folders(&[
                MailFolder {
                    id: "fld-inbox".into(),
                    display_name: "Inbox".into(),
                    well_known_name: Some("inbox".into()),
                    parent_folder_id: None,
                    child_folder_count: 0,
                    unread_item_count: 1,
                    total_item_count: 1,
                },
                MailFolder {
                    id: "fld-archive".into(),
                    display_name: "Archive".into(),
                    well_known_name: Some("archive".into()),
                    parent_folder_id: None,
                    child_folder_count: 0,
                    unread_item_count: 0,
                    total_item_count: 1,
                },
            ])
            .unwrap();
        let make_seed = |id: &str, folder: &str| MailMessage {
            id: id.into(),
            internet_message_id: None,
            conversation_id: None,
            folder_id: Some(folder.into()),
            subject: format!("Seed {id}"),
            from: None,
            to_recipients: vec![],
            cc_recipients: vec![],
            bcc_recipients: vec![],
            reply_to: vec![],
            received_at: "2026-11-18T09:00:00Z".into(),
            sent_at: None,
            last_modified_at: None,
            is_read: true,
            is_draft: false,
            flagged: false,
            importance: "normal".into(),
            inference_classification: None,
            has_attachments: false,
            body_loaded: false,
            preview: String::new(),
            body_html: String::new(),
            body_plain: String::new(),
            attachments: vec![],
            meeting_request: None,
            web_link: None,
            ..Default::default()
        };
        storage
            .upsert_mail_messages(&[
                make_seed("m-stale-ghost", "fld-inbox"),
                make_seed("m-moved-same-id", "fld-archive"),
            ])
            .unwrap();

        // 1. Interrupted initial delta (page 2 returns 500) must NOT prune existing cache or save a cursor
        let err = sync_mail_folder_delta("inbox", &client, &storage, None, false).await;
        assert!(err.is_err());
        assert!(storage.get_mail_message("m-stale-ghost").unwrap().is_some());
        assert!(storage
            .get_sync_cursor("mail_delta:fld-inbox")
            .unwrap()
            .is_none());

        // 2. Retry succeeds across all 5 pages (> old DELTA_MAX_PAGES=4), reconciles stale ghost,
        // preserves archive item, and stores real-folder-ID delta cursor.
        fail_page2.store(false, Ordering::SeqCst);
        let outcome = sync_mail_folder_delta("inbox", &client, &storage, None, false)
            .await
            .unwrap();
        assert_eq!(outcome.folder_id, "fld-inbox");
        assert!(storage.get_mail_message("m-stale-ghost").unwrap().is_none());
        assert!(storage.get_mail_message("m-page5").unwrap().is_some());
        assert_eq!(
            storage
                .get_mail_message("m-moved-same-id")
                .unwrap()
                .unwrap()
                .folder_id
                .as_deref(),
            Some("fld-archive")
        );
        assert!(storage
            .get_sync_cursor("mail_delta:fld-inbox")
            .unwrap()
            .unwrap()
            .delta_link
            .as_deref()
            .is_some_and(|l| l.contains("deltatoken=d1")));

        // 3. Incremental delta deletes m-page1 in inbox, but late @removed for m-moved-same-id
        // preserves it in fld-archive!
        sync_mail_folder_delta("inbox", &client, &storage, None, true)
            .await
            .unwrap();
        assert!(storage.get_mail_message("m-page1").unwrap().is_none());
        assert_eq!(
            storage
                .get_mail_message("m-moved-same-id")
                .unwrap()
                .unwrap()
                .folder_id
                .as_deref(),
            Some("fld-archive"),
            "late source-folder @removed must preserve item already moved to archive"
        );

        // 4. Expired delta token (410) triggers full re-bootstrap and reconciles m-page5 removed remotely
        storage
            .upsert_sync_cursor(&SyncCursor {
                scope_key: "mail_delta:fld-inbox".into(),
                delta_link: Some(format!(
                    "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
                )),
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();
        expire_token.store(true, Ordering::SeqCst);
        post_expire_removed.store(true, Ordering::SeqCst);
        sync_mail_folder_delta("inbox", &client, &storage, None, false)
            .await
            .unwrap();
        assert!(storage.get_mail_message("m-page5").unwrap().is_none());
        assert!(storage.get_mail_message("m-page2").unwrap().is_some());
        assert!(storage
            .get_mail_message("m-moved-same-id")
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn test_mail_delta_bootstrap_501_pages_cyclic_and_partial_safety() {
        use axum::{
            extract::Query, http::StatusCode, response::IntoResponse, routing::get, Json, Router,
        };
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

        const TOTAL_PAGES: usize = 501;
        // mode: 0 = cyclic nextLink at page 3 -> page 2; 1 = 500 error at page 250; 2 = healthy 501 pages
        let mode = Arc::new(AtomicU8::new(0));
        let delta_hits = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1.0");
        let base_for_router = base_url.clone();

        let mode_r = Arc::clone(&mode);
        let hits_r = Arc::clone(&delta_hits);
        let app = Router::new().route(
            "/v1.0/me/mailFolders/fld-large/messages/delta",
            get(move |Query(params): Query<HashMap<String, String>>| {
                let mode = Arc::clone(&mode_r);
                let hits = Arc::clone(&hits_r);
                let base = base_url.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if params.contains_key("$deltatoken") {
                        return Json(serde_json::json!({
                            "value": [],
                            "@odata.deltaLink": format!("{base}/me/mailFolders/fld-large/messages/delta?$deltatoken=large-d2")
                        }))
                        .into_response();
                    }

                    let page: usize = params
                        .get("page")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1);
                    let cur_mode = mode.load(Ordering::SeqCst);

                    if cur_mode == 1 && page == 250 {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": { "code": "InternalServerError", "message": "Page 250 transient failure" }
                            })),
                        )
                            .into_response();
                    }

                    let item = serde_json::json!({
                        "id": format!("large-m-{page:04}"),
                        "parentFolderId": "fld-large",
                        "subject": format!("Large Folder Mail {page}"),
                        "receivedDateTime": "2026-11-20T05:00:00Z",
                        "isRead": true
                    });

                    if cur_mode == 0 && page >= 3 {
                        return Json(serde_json::json!({
                            "value": [item],
                            "@odata.nextLink": format!("{base}/me/mailFolders/fld-large/messages/delta?page=2")
                        }))
                        .into_response();
                    }

                    if page < TOTAL_PAGES {
                        Json(serde_json::json!({
                            "value": [item],
                            "@odata.nextLink": format!("{base}/me/mailFolders/fld-large/messages/delta?page={}", page + 1)
                        }))
                        .into_response()
                    } else {
                        Json(serde_json::json!({
                            "value": [item],
                            "@odata.deltaLink": format!("{base}/me/mailFolders/fld-large/messages/delta?$deltatoken=large-d1")
                        }))
                        .into_response()
                    }
                }
            }),
        );

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_for_router);
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_mail_folders(&[MailFolder {
                id: "fld-large".into(),
                display_name: "Large Archive".into(),
                well_known_name: None,
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: TOTAL_PAGES as i32,
            }])
            .unwrap();
        storage
            .upsert_mail_messages(&[MailMessage {
                id: "m-orphan-large".into(),
                internet_message_id: None,
                conversation_id: None,
                folder_id: Some("fld-large".into()),
                subject: "Prior Cached Orphan".into(),
                from: None,
                to_recipients: vec![],
                cc_recipients: vec![],
                bcc_recipients: vec![],
                reply_to: vec![],
                received_at: "2026-11-19T00:00:00Z".into(),
                sent_at: None,
                last_modified_at: None,
                is_read: true,
                is_draft: false,
                flagged: false,
                importance: "normal".into(),
                inference_classification: None,
                has_attachments: false,
                body_loaded: false,
                preview: String::new(),
                body_html: String::new(),
                body_plain: String::new(),
                attachments: vec![],
                meeting_request: None,
                web_link: None,
                ..Default::default()
            }])
            .unwrap();

        // 1. Cyclic nextLink fails fast and preserves prior cached row + empty delta_link
        let cyc_err =
            sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, false, 1)
                .await
                .expect_err("cyclic nextLink must fail");
        assert!(format!("{cyc_err:#}").contains("Cyclic or repeated @odata.nextLink"));
        assert_eq!(delta_hits.load(Ordering::SeqCst), 3);
        assert!(storage
            .get_mail_message("m-orphan-large")
            .unwrap()
            .is_some());
        assert!(storage
            .get_sync_cursor("mail_delta:fld-large")
            .unwrap()
            .is_none());

        // 2. Mid-stream 500 error at page 250 preserves prior cached row + empty delta_link
        mode.store(1, Ordering::SeqCst);
        delta_hits.store(0, Ordering::SeqCst);
        let err_250 =
            sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, false, 1)
                .await
                .expect_err("page 250 error must abort bootstrap");
        assert!(
            format!("{err_250:#}").contains("500")
                || format!("{err_250:#}").contains("InternalServerError")
        );
        assert_eq!(delta_hits.load(Ordering::SeqCst), 250);
        assert!(storage
            .get_mail_message("m-orphan-large")
            .unwrap()
            .is_some());
        assert!(storage
            .get_sync_cursor("mail_delta:fld-large")
            .unwrap()
            .is_none());

        // 3. Healthy 501-page bootstrap reaches terminal deltaLink, caches all 501 rows (header-only),
        // prunes m-orphan-large, and persists deltaLink so follow-up sync takes 1 incremental call.
        mode.store(2, Ordering::SeqCst);
        delta_hits.store(0, Ordering::SeqCst);
        let outcome =
            sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, false, 1)
                .await
                .expect("501-page bootstrap must succeed");
        assert_eq!(outcome.folder_id, "fld-large");
        assert_eq!(delta_hits.load(Ordering::SeqCst), TOTAL_PAGES);
        assert!(storage
            .get_mail_message("m-orphan-large")
            .unwrap()
            .is_none());
        let first_msg = storage.get_mail_message("large-m-0001").unwrap().unwrap();
        let last_msg = storage.get_mail_message("large-m-0501").unwrap().unwrap();
        assert!(!first_msg.body_loaded && !last_msg.body_loaded);
        assert_eq!(
            storage
                .list_mail_summaries(Some("fld-large"), 600)
                .unwrap()
                .len(),
            TOTAL_PAGES
        );
        let saved_cur = storage
            .get_sync_cursor("mail_delta:fld-large")
            .unwrap()
            .expect("terminal deltaLink must be persisted");
        assert!(saved_cur
            .delta_link
            .as_deref()
            .is_some_and(|l| l.contains("$deltatoken=large-d1")));

        // 4. Subsequent sync uses saved deltaLink in 1 call (never replays pages 1..500)
        delta_hits.store(0, Ordering::SeqCst);
        sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, true, 1)
            .await
            .unwrap();
        assert_eq!(delta_hits.load(Ordering::SeqCst), 1);
    }

    fn test_folder(id: &str, name: &str, parent: Option<&str>, children: i32) -> MailFolder {
        MailFolder {
            id: id.into(),
            display_name: name.into(),
            well_known_name: None,
            parent_folder_id: parent.map(str::to_string),
            child_folder_count: children,
            unread_item_count: 0,
            total_item_count: 0,
        }
    }

    #[tokio::test]
    async fn test_partial_folder_listing_never_deletes_cached_folders() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        use std::sync::atomic::{AtomicU8, Ordering};

        // mode: 0 = the Projects child listing is throttled; 1 = clean listing, Alpha really removed
        let mode = Arc::new(AtomicU8::new(0));
        let mode_batch = Arc::clone(&mode);
        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    Json(serde_json::json!({
                        "value": [
                            { "id": "f-inbox", "displayName": "Inbox", "childFolderCount": 1, "unreadItemCount": 0, "totalItemCount": 1 }
                        ]
                    }))
                }),
            )
            .route(
                "/v1.0/$batch",
                post(move |Json(payload): Json<serde_json::Value>| {
                    let mode = Arc::clone(&mode_batch);
                    async move {
                        let cur = mode.load(Ordering::SeqCst);
                        let responses: Vec<serde_json::Value> = payload["requests"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|r| {
                                let id = r["id"].as_str().unwrap_or_default().to_string();
                                let url = r["url"].as_str().unwrap_or_default().to_string();
                                if url.starts_with("/me/mailFolders/f-inbox/childFolders") {
                                    let grandchildren = if cur == 0 { 1 } else { 0 };
                                    serde_json::json!({ "id": id, "status": 200, "body": { "value": [
                                        { "id": "f-proj", "displayName": "Projects", "parentFolderId": "f-inbox", "childFolderCount": grandchildren, "unreadItemCount": 0, "totalItemCount": 0 }
                                    ] } })
                                } else if url.starts_with("/me/mailFolders/f-proj/childFolders") {
                                    serde_json::json!({ "id": id, "status": 429, "body": { "error": { "code": "TooManyRequests", "message": "throttled" } } })
                                } else {
                                    serde_json::json!({ "id": id, "status": 404, "body": {} })
                                }
                            })
                            .collect();
                        Json(serde_json::json!({ "responses": responses }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(format!("http://{addr}/v1.0"));
        let storage = Storage::open_in_memory().unwrap();
        storage
            .replace_mail_folders(&[
                test_folder("f-inbox", "Inbox", None, 1),
                test_folder("f-proj", "Projects", Some("f-inbox"), 1),
                test_folder("f-alpha", "Alpha", Some("f-proj"), 0),
            ])
            .unwrap();
        let cached_ids = |st: &Storage| {
            let mut ids: Vec<String> = st
                .list_mail_folders()
                .unwrap()
                .into_iter()
                .map(|f| f.id)
                .collect();
            ids.sort();
            ids
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut last_folders = None;

        // Throttled child listing: the tree is partial, so Alpha (which Graph never listed) survives.
        poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
            .await
            .unwrap();
        assert_eq!(cached_ids(&storage), ["f-alpha", "f-inbox", "f-proj"]);
        assert!(
            last_folders.is_none(),
            "a partial tree must not become the poll baseline"
        );
        // The merged cache (not the partial listing) still reaches the UI, so Alpha stays visible.
        let Ok(CoreEvent::MailFoldersUpdated(pushed)) = rx.try_recv() else {
            panic!("a partial tree must still push the merged folder cache to the UI");
        };
        let mut pushed_ids: Vec<String> = pushed.into_iter().map(|f| f.id).collect();
        pushed_ids.sort();
        assert_eq!(pushed_ids, ["f-alpha", "f-inbox", "f-proj"]);
        assert!(rx.try_recv().is_err());

        // The resolver's live refresh takes the same path.
        let err =
            crate::resolver::resolve_mail_folder(&client, &storage, "No Such Folder", false).await;
        assert!(err.is_err());
        assert_eq!(cached_ids(&storage), ["f-alpha", "f-inbox", "f-proj"]);

        // Clean listing in which Alpha is really gone: now the cache drops it.
        mode.store(1, Ordering::SeqCst);
        poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
            .await
            .unwrap();
        assert_eq!(cached_ids(&storage), ["f-inbox", "f-proj"]);
        assert!(matches!(
            rx.try_recv(),
            Ok(CoreEvent::MailFoldersUpdated(_))
        ));
    }

    #[tokio::test]
    async fn test_depth_capped_folder_poll_still_pushes_live_unread_counts() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };

        // An endless chain f-d0 > f-d1 > ... always reports one more child, so the listing stops at
        // the depth cap and comes back partial on every poll.
        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    Json(serde_json::json!({
                        "value": [
                            { "id": "f-d0", "displayName": "Inbox", "childFolderCount": 1, "unreadItemCount": 7, "totalItemCount": 9 }
                        ]
                    }))
                }),
            )
            .route(
                "/v1.0/$batch",
                post(|Json(payload): Json<serde_json::Value>| async move {
                    let responses: Vec<serde_json::Value> = payload["requests"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|r| {
                            let id = r["id"].as_str().unwrap_or_default().to_string();
                            let url = r["url"].as_str().unwrap_or_default().to_string();
                            let parent = url
                                .strip_prefix("/me/mailFolders/")
                                .and_then(|rest| rest.split_once("/childFolders"))
                                .map(|(parent, _)| parent.to_string());
                            match parent.as_deref().and_then(|p| p.strip_prefix("f-d")) {
                                Some(level) => {
                                    let next = level.parse::<u32>().unwrap() + 1;
                                    serde_json::json!({ "id": id, "status": 200, "body": { "value": [
                                        { "id": format!("f-d{next}"), "displayName": format!("Level {next}"), "parentFolderId": parent, "childFolderCount": 1, "unreadItemCount": next, "totalItemCount": next }
                                    ] } })
                                }
                                None => serde_json::json!({ "id": id, "status": 404, "body": {} }),
                            }
                        })
                        .collect();
                    Json(serde_json::json!({ "responses": responses }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(format!("http://{addr}/v1.0"));
        let (_, complete) = client.list_mail_folders_complete().await.unwrap();
        assert!(!complete, "the endless chain must hit MAX_FOLDER_DEPTH");

        let storage = Storage::open_in_memory().unwrap();
        // A folder cached below the depth cap must survive (the partial tree never prunes).
        let mut deep = test_folder("f-deep", "Deep", Some("f-d6"), 0);
        deep.unread_item_count = 2;
        let mut stale_inbox = test_folder("f-d0", "Inbox", None, 1);
        stale_inbox.unread_item_count = 1;
        storage.replace_mail_folders(&[stale_inbox, deep]).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut last_folders = None;
        poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
            .await
            .unwrap();

        assert!(
            last_folders.is_none(),
            "a depth-capped tree must not become the poll baseline"
        );
        let Ok(CoreEvent::MailFoldersUpdated(pushed)) = rx.try_recv() else {
            panic!("a depth-capped poll must still push MailFoldersUpdated to the UI");
        };
        let unread = |id: &str| {
            pushed
                .iter()
                .find(|f| f.id == id)
                .map(|f| f.unread_item_count)
        };
        assert_eq!(
            unread("f-d0"),
            Some(7),
            "live Inbox unread count must reach the UI"
        );
        assert_eq!(
            unread("f-d3"),
            Some(3),
            "newly listed subfolders must reach the UI"
        );
        assert_eq!(
            unread("f-deep"),
            Some(2),
            "cached folders below the cap must not be dropped"
        );
        assert!(storage
            .list_mail_folders()
            .unwrap()
            .iter()
            .any(|f| f.id == "f-deep"));

        // Every partial poll keeps the TUI current.
        poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
            .await
            .unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(CoreEvent::MailFoldersUpdated(_))
        ));
    }

    #[tokio::test]
    async fn test_bounded_first_sync_stops_at_budget_resumes_and_never_cuts_incremental() {
        use axum::{
            extract::{Path, Query},
            http::StatusCode,
            response::IntoResponse,
            routing::get,
            Json, Router,
        };
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};

        const TOTAL_PAGES: usize = 45;
        const BUDGET: usize = 40;
        let delta_hits = Arc::new(AtomicUsize::new(0));
        let list_hits = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1.0");

        let hits_r = Arc::clone(&delta_hits);
        let base_r = base_url.clone();
        let list_r = Arc::clone(&list_hits);
        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders/{folder}/messages/delta",
                get(move |Path(folder): Path<String>, Query(params): Query<HashMap<String, String>>| {
                    let hits = Arc::clone(&hits_r);
                    let base = base_r.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let link = |query: &str| format!("{base}/me/mailFolders/{folder}/messages/delta?{query}");
                        if params.contains_key("broken") {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({ "error": { "code": "InternalServerError", "message": "stale link" } })),
                            )
                                .into_response();
                        }
                        // `chain` pages model a long *incremental* round reached from a saved delta link.
                        let (key, page): (&str, usize) = match params.get("chain") {
                            Some(v) => ("chain", v.parse().unwrap_or(1)),
                            None if params.contains_key("$deltatoken") => {
                                return Json(serde_json::json!({ "value": [], "@odata.deltaLink": link("$deltatoken=d2") }))
                                    .into_response();
                            }
                            None => ("page", params.get("page").and_then(|v| v.parse().ok()).unwrap_or(1)),
                        };
                        let item = serde_json::json!({
                            "id": format!("{folder}-m-{page:04}"),
                            "parentFolderId": folder,
                            "subject": format!("Mail {page}"),
                            "receivedDateTime": "2026-11-20T05:00:00Z",
                            "isRead": true
                        });
                        if page < TOTAL_PAGES {
                            Json(serde_json::json!({ "value": [item], "@odata.nextLink": link(&format!("{key}={}", page + 1)) }))
                                .into_response()
                        } else {
                            Json(serde_json::json!({ "value": [item], "@odata.deltaLink": link("$deltatoken=d1") }))
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/{folder}/messages",
                get(move |Path(folder): Path<String>| {
                    let hits = Arc::clone(&list_r);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({ "value": [{
                            "id": format!("{folder}-newest"),
                            "parentFolderId": folder,
                            "subject": "Newest mail",
                            "receivedDateTime": "2026-11-23T05:00:00Z",
                            "isRead": false
                        }] }))
                    }
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_url.clone());
        let new_storage = |folder: &str| {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .upsert_mail_folders(&[test_folder(folder, "Big", None, 0)])
                .unwrap();
            storage
        };
        let delta_link_of = |st: &Storage, scope: &str| {
            st.get_sync_cursor(scope)
                .unwrap()
                .and_then(|c| c.delta_link)
        };
        let take = |counter: &AtomicUsize| counter.swap(0, Ordering::SeqCst);

        // 1. A bounded first sync stops after BUDGET delta pages, saves no delta link, remembers where
        //    it stopped, and fetches the newest messages with one plain listing.
        let storage = new_storage("fld-big");
        let first =
            sync_mail_folder_for_listing_with_budget("fld-big", &client, &storage, 10, 1, BUDGET)
                .await
                .unwrap();
        assert!(!first.complete);
        assert_eq!(take(&delta_hits), BUDGET);
        assert_eq!(take(&list_hits), 1);
        assert!(delta_link_of(&storage, "mail_delta:fld-big").is_none());
        assert!(delta_link_of(&storage, "mail_delta_resume:fld-big")
            .is_some_and(|l| l.contains("page=41")));
        assert!(storage
            .get_mail_message("fld-big-m-0040")
            .unwrap()
            .is_some());
        assert!(storage
            .get_mail_message("fld-big-m-0041")
            .unwrap()
            .is_none());
        assert!(storage
            .get_mail_message("fld-big-newest")
            .unwrap()
            .is_some());

        // 2. The next bounded call continues at page 41, reaches the delta link, then makes one
        //    incremental request for whatever changed while the bootstrap was spread over two calls.
        let second =
            sync_mail_folder_for_listing_with_budget("fld-big", &client, &storage, 10, 1, BUDGET)
                .await
                .unwrap();
        assert!(second.complete);
        assert_eq!(take(&delta_hits), TOTAL_PAGES - BUDGET + 1);
        assert_eq!(take(&list_hits), 0);
        assert!(storage
            .get_mail_message("fld-big-m-0045")
            .unwrap()
            .is_some());
        assert!(delta_link_of(&storage, "mail_delta:fld-big")
            .is_some_and(|l| l.contains("$deltatoken=d2")));
        assert!(delta_link_of(&storage, "mail_delta_resume:fld-big").is_none());

        // 3. From then on a listing is a single incremental request.
        let third =
            sync_mail_folder_for_listing_with_budget("fld-big", &client, &storage, 10, 1, BUDGET)
                .await
                .unwrap();
        assert!(third.complete);
        assert_eq!(take(&delta_hits), 1);

        // 4. The unbounded sync (sync engine) ignores a saved resume point: it runs the whole round,
        //    saves the delta link and clears the resume point.
        let storage = new_storage("fld-engine");
        let cut = sync_mail_folder_for_listing_with_budget(
            "fld-engine",
            &client,
            &storage,
            10,
            1,
            BUDGET,
        )
        .await
        .unwrap();
        assert!(!cut.complete);
        take(&delta_hits);
        let full =
            sync_mail_folder_delta_with_page_size("fld-engine", &client, &storage, None, false, 1)
                .await
                .unwrap();
        assert!(full.complete);
        assert_eq!(take(&delta_hits), TOTAL_PAGES);
        assert!(delta_link_of(&storage, "mail_delta:fld-engine")
            .is_some_and(|l| l.contains("$deltatoken=d1")));
        assert!(delta_link_of(&storage, "mail_delta_resume:fld-engine").is_none());

        // 5. A bounded call with an existing delta link is never cut, however long the round is.
        let storage = new_storage("fld-inc");
        storage
            .upsert_sync_cursor(&SyncCursor {
                scope_key: "mail_delta:fld-inc".into(),
                delta_link: Some(format!(
                    "{base_url}/me/mailFolders/fld-inc/messages/delta?chain=1"
                )),
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();
        take(&list_hits);
        let incremental =
            sync_mail_folder_for_listing_with_budget("fld-inc", &client, &storage, 10, 1, BUDGET)
                .await
                .unwrap();
        assert!(incremental.complete);
        assert_eq!(take(&delta_hits), TOTAL_PAGES);
        assert_eq!(take(&list_hits), 0);
        assert!(delta_link_of(&storage, "mail_delta:fld-inc")
            .is_some_and(|l| l.contains("$deltatoken=d1")));

        // 6. A resume link the server no longer accepts is dropped and the round restarts.
        let storage = new_storage("fld-stale");
        storage
            .upsert_sync_cursor(&SyncCursor {
                scope_key: "mail_delta_resume:fld-stale".into(),
                delta_link: Some(format!(
                    "{base_url}/me/mailFolders/fld-stale/messages/delta?broken=1"
                )),
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();
        let restarted =
            sync_mail_folder_for_listing_with_budget("fld-stale", &client, &storage, 10, 1, BUDGET)
                .await
                .unwrap();
        assert!(!restarted.complete);
        assert_eq!(take(&delta_hits), 1 + BUDGET);
        assert!(storage
            .get_mail_message("fld-stale-m-0001")
            .unwrap()
            .is_some());
        assert!(delta_link_of(&storage, "mail_delta_resume:fld-stale")
            .is_some_and(|l| l.contains("page=41")));
    }

    #[tokio::test]
    async fn test_move_same_id_then_late_source_tombstone_preserves_destination_row_and_fts() {
        use axum::{routing::get, Json, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1.0");
        let base_for_router = base_url.clone();

        let app = Router::new().route(
            "/v1.0/me/mailFolders/fld-inbox/messages/delta",
            get(move || {
                let base = base_url.clone();
                async move {
                    Json(serde_json::json!({
                        "value": [
                            { "id": "m-same-move", "@removed": { "reason": "deleted" } }
                        ],
                        "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=after-tombstone")
                    }))
                }
            }),
        );

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_for_router);
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_mail_folders(&[
                MailFolder {
                    id: "fld-inbox".into(),
                    display_name: "Inbox".into(),
                    well_known_name: Some("inbox".into()),
                    parent_folder_id: None,
                    child_folder_count: 0,
                    unread_item_count: 1,
                    total_item_count: 1,
                },
                MailFolder {
                    id: "fld-archive".into(),
                    display_name: "Archive".into(),
                    well_known_name: Some("archive".into()),
                    parent_folder_id: None,
                    child_folder_count: 0,
                    unread_item_count: 0,
                    total_item_count: 0,
                },
            ])
            .unwrap();

        let orig = MailMessage {
            id: "m-same-move".into(),
            internet_message_id: Some("<same@example.com>".into()),
            conversation_id: Some("conv-same".into()),
            folder_id: Some("fld-inbox".into()),
            subject: "Immutable ID Quarterly Report".into(),
            from: None,
            to_recipients: vec![],
            cc_recipients: vec![],
            bcc_recipients: vec![],
            reply_to: vec![],
            received_at: "2026-11-20T05:00:00Z".into(),
            sent_at: None,
            last_modified_at: Some("2026-11-20T05:00:00Z".into()),
            is_read: false,
            is_draft: false,
            flagged: false,
            importance: "normal".into(),
            inference_classification: None,
            has_attachments: false,
            body_loaded: true,
            preview: "Quarterly report preview".into(),
            body_html: "<p>Quarterly report full body</p>".into(),
            body_plain: "Quarterly report full body".into(),
            attachments: vec![],
            meeting_request: None,
            web_link: None,
            ..Default::default()
        };
        storage
            .upsert_mail_messages(std::slice::from_ref(&orig))
            .unwrap();
        storage
            .upsert_sync_cursor(&SyncCursor {
                scope_key: "mail_delta:fld-inbox".into(),
                delta_link: Some(format!(
                    "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=before-move"
                )),
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();

        // Move m-same-move to fld-archive keeping the EXACT same ID (ImmutableId / in-place move)
        let mut moved = orig.clone();
        moved.folder_id = Some("fld-archive".into());
        moved.body_loaded = false;
        moved.body_html.clear();
        moved.body_plain.clear();
        storage
            .replace_moved_mail_local("m-same-move", &moved)
            .unwrap();

        // Late source-folder delta emits @removed tombstone for m-same-move
        sync_mail_folder_delta("inbox", &client, &storage, None, true)
            .await
            .unwrap();

        let survived = storage
            .get_mail_message("m-same-move")
            .unwrap()
            .expect("late source-folder tombstone must NOT delete same ID now in archive");
        assert_eq!(survived.folder_id.as_deref(), Some("fld-archive"));
        assert!(survived.body_loaded);
        assert_eq!(survived.body_html, "<p>Quarterly report full body</p>");

        let archive_hits = storage
            .search_mail("Quarterly", Some("archive"), 10)
            .unwrap();
        assert_eq!(archive_hits.len(), 1);
        assert_eq!(archive_hits[0].id, "m-same-move");
        let inbox_hits = storage.search_mail("Quarterly", Some("inbox"), 10).unwrap();
        assert!(inbox_hits.is_empty());
    }

    #[tokio::test]
    async fn test_hydrate_refetch_changed_vs_unchanged_body_after_delta() {
        use axum::{extract::Path as AxumPath, routing::get, Json, Router};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let phase_v2 = Arc::new(AtomicBool::new(false));
        let unchanged_gets = Arc::new(AtomicUsize::new(0));
        let older_gets = Arc::new(AtomicUsize::new(0));
        let combined_gets = Arc::new(AtomicUsize::new(0));
        let changed_content_gets = Arc::new(AtomicUsize::new(0));
        let changed_body_only_gets = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1.0");
        let base_for_router = base_url.clone();

        let p2_msg = Arc::clone(&phase_v2);
        let u_gets = Arc::clone(&unchanged_gets);
        let o_gets = Arc::clone(&older_gets);
        let cm_gets = Arc::clone(&combined_gets);
        let cc_gets = Arc::clone(&changed_content_gets);
        let cbo_gets = Arc::clone(&changed_body_only_gets);

        let app = Router::new()
            .route(
                "/v1.0/me/messages/{id}",
                get(move |AxumPath(id): AxumPath<String>| {
                    let p2 = p2_msg.load(Ordering::SeqCst);
                    let u_gets = Arc::clone(&u_gets);
                    let o_gets = Arc::clone(&o_gets);
                    let cm_gets = Arc::clone(&cm_gets);
                    let cc_gets = Arc::clone(&cc_gets);
                    let cbo_gets = Arc::clone(&cbo_gets);
                    async move {
                        match id.as_str() {
                            "m-unchanged" => {
                                u_gets.fetch_add(1, Ordering::SeqCst);
                                Json(serde_json::json!({
                                    "id": "m-unchanged",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Stable Subject",
                                    "receivedDateTime": "2026-11-20T05:00:00Z",
                                    "lastModifiedDateTime": "2026-11-20T05:00:00Z",
                                    "isRead": true,
                                    "bodyPreview": "Stable preview",
                                    "body": { "contentType": "html", "content": "<p>Unchanged v1 body</p>" }
                                }))
                            }
                            "m-older" => {
                                o_gets.fetch_add(1, Ordering::SeqCst);
                                Json(serde_json::json!({
                                    "id": "m-older",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Newer Cached Subject",
                                    "receivedDateTime": "2026-11-20T05:00:30Z",
                                    "lastModifiedDateTime": "2026-11-20T05:30:00Z",
                                    "isRead": true,
                                    "bodyPreview": "Newer preview",
                                    "body": { "contentType": "html", "content": "<p>Newer cached body</p>" }
                                }))
                            }
                            "m-combined" => {
                                cm_gets.fetch_add(1, Ordering::SeqCst);
                                Json(serde_json::json!({
                                    "id": "m-combined",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Combined Edit Subject",
                                    "receivedDateTime": "2026-11-20T05:00:45Z",
                                    "lastModifiedDateTime": if p2 { "2026-11-20T06:00:00Z" } else { "2026-11-20T05:00:45Z" },
                                    "isRead": !p2,
                                    "bodyPreview": "Same leading preview",
                                    "body": { "contentType": "html", "content": if p2 { "<p>Combined UPDATED body v2</p>" } else { "<p>Combined old body v1</p>" } }
                                }))
                            }
                            "m-changed-content" => {
                                cc_gets.fetch_add(1, Ordering::SeqCst);
                                Json(serde_json::json!({
                                    "id": "m-changed-content",
                                    "parentFolderId": "fld-inbox",
                                    "subject": if p2 { "Edited Subject v2" } else { "Edited Subject v1" },
                                    "receivedDateTime": "2026-11-20T05:01:00Z",
                                    "lastModifiedDateTime": if p2 { "2026-11-20T06:00:00Z" } else { "2026-11-20T05:01:00Z" },
                                    "isRead": true,
                                    "bodyPreview": if p2 { "Edited preview v2" } else { "Edited preview v1" },
                                    "body": { "contentType": "html", "content": if p2 { "<p>Edited body v2</p>" } else { "<p>Edited body v1</p>" } }
                                }))
                            }
                            "m-changed-body-only" => {
                                cbo_gets.fetch_add(1, Ordering::SeqCst);
                                Json(serde_json::json!({
                                    "id": "m-changed-body-only",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Draft With Body Edit",
                                    "receivedDateTime": "2026-11-20T05:02:00Z",
                                    "lastModifiedDateTime": if p2 { "2026-11-20T06:00:00Z" } else { "2026-11-20T05:02:00Z" },
                                    "isRead": true,
                                    "bodyPreview": "Same leading preview",
                                    "body": { "contentType": "html", "content": if p2 { "<p>Same leading preview + UPDATED tail v2</p>" } else { "<p>Same leading preview + old tail v1</p>" } }
                                }))
                            }
                            _ => Json(serde_json::json!({})),
                        }
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/fld-inbox/messages/delta",
                get(move || {
                    let base = base_url.clone();
                    async move {
                        Json(serde_json::json!({
                            "value": [
                                {
                                    "id": "m-unchanged",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Stable Subject",
                                    "receivedDateTime": "2026-11-20T05:00:00Z",
                                    "lastModifiedDateTime": "2026-11-20T05:00:00Z",
                                    "isRead": true,
                                    "bodyPreview": "Stable preview"
                                },
                                {
                                    "id": "m-older",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Stale Older Subject",
                                    "receivedDateTime": "2026-11-20T05:00:30Z",
                                    "lastModifiedDateTime": "2026-11-20T04:00:00Z",
                                    "isRead": false,
                                    "bodyPreview": "Stale preview"
                                },
                                {
                                    "id": "m-combined",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Combined Edit Subject",
                                    "receivedDateTime": "2026-11-20T05:00:45Z",
                                    "lastModifiedDateTime": "2026-11-20T06:00:00Z",
                                    "isRead": false,
                                    "bodyPreview": "Same leading preview"
                                },
                                {
                                    "id": "m-changed-content",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Edited Subject v2",
                                    "receivedDateTime": "2026-11-20T05:01:00Z",
                                    "lastModifiedDateTime": "2026-11-20T06:00:00Z",
                                    "isRead": true,
                                    "bodyPreview": "Edited preview v2"
                                },
                                {
                                    "id": "m-changed-body-only",
                                    "parentFolderId": "fld-inbox",
                                    "subject": "Draft With Body Edit",
                                    "receivedDateTime": "2026-11-20T05:02:00Z",
                                    "lastModifiedDateTime": "2026-11-20T06:00:00Z",
                                    "isRead": true,
                                    "bodyPreview": "Same leading preview"
                                }
                            ],
                            "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d2")
                        }))
                    }
                }),
            );

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_for_router);
        let storage = Storage::open_in_memory().unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        storage
            .upsert_mail_folders(&[MailFolder {
                id: "fld-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 1,
                total_item_count: 5,
            }])
            .unwrap();
        storage
            .upsert_sync_cursor(&SyncCursor {
                scope_key: "mail_delta:fld-inbox".into(),
                delta_link: Some(format!(
                    "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
                )),
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();

        let all_ids = [
            "m-unchanged",
            "m-older",
            "m-combined",
            "m-changed-content",
            "m-changed-body-only",
        ];

        // Initial hydration of all 5 messages (1 GET each)
        for id in all_ids {
            hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
                .await
                .unwrap();
        }
        assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
        assert_eq!(older_gets.load(Ordering::SeqCst), 1);
        assert_eq!(combined_gets.load(Ordering::SeqCst), 1);
        assert_eq!(changed_content_gets.load(Ordering::SeqCst), 1);
        assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 1);

        // Second non-forced hydration before any changes must be 0 GETs for all 5
        for id in all_ids {
            hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
                .await
                .unwrap();
        }
        assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
        assert_eq!(older_gets.load(Ordering::SeqCst), 1);
        assert_eq!(combined_gets.load(Ordering::SeqCst), 1);
        assert_eq!(changed_content_gets.load(Ordering::SeqCst), 1);
        assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 1);

        // Drain initial events, advance server to v2, and run incremental header delta
        while event_rx.try_recv().is_ok() {}
        phase_v2.store(true, Ordering::SeqCst);
        sync_mail_folder_delta("inbox", &client, &storage, None, true)
            .await
            .unwrap();

        assert!(
            storage
                .get_mail_message("m-unchanged")
                .unwrap()
                .unwrap()
                .body_loaded
        );
        assert!(
            storage
                .get_mail_message("m-older")
                .unwrap()
                .unwrap()
                .body_loaded
        );
        assert!(
            !storage
                .get_mail_message("m-combined")
                .unwrap()
                .unwrap()
                .body_loaded
        );
        assert!(
            !storage
                .get_mail_message("m-changed-content")
                .unwrap()
                .unwrap()
                .body_loaded
        );
        assert!(
            !storage
                .get_mail_message("m-changed-body-only")
                .unwrap()
                .unwrap()
                .body_loaded
        );

        // Non-forced hydration after delta:
        // - m-unchanged & m-older must NOT refetch (still 1 GET)
        // - m-combined, m-changed-content, m-changed-body-only MUST refetch (2 GETs each)
        for id in all_ids {
            hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
                .await
                .unwrap();
        }
        assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
        assert_eq!(older_gets.load(Ordering::SeqCst), 1);
        assert_eq!(
            combined_gets.load(Ordering::SeqCst),
            2,
            "combined metadata+body edit with newer lastModifiedDateTime must trigger refetch"
        );
        assert_eq!(changed_content_gets.load(Ordering::SeqCst), 2);
        assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 2);

        let u = storage.get_mail_message("m-unchanged").unwrap().unwrap();
        assert!(u.is_read && u.body_loaded && u.body_html == "<p>Unchanged v1 body</p>");
        let o = storage.get_mail_message("m-older").unwrap().unwrap();
        assert!(o.is_read && o.body_loaded && o.body_html == "<p>Newer cached body</p>");
        let cm = storage.get_mail_message("m-combined").unwrap().unwrap();
        assert!(!cm.is_read && cm.body_loaded && cm.body_html == "<p>Combined UPDATED body v2</p>");
        let cc = storage
            .get_mail_message("m-changed-content")
            .unwrap()
            .unwrap();
        assert!(cc.body_loaded && cc.body_html == "<p>Edited body v2</p>");
        let cbo = storage
            .get_mail_message("m-changed-body-only")
            .unwrap()
            .unwrap();
        assert!(
            cbo.body_loaded && cbo.body_html == "<p>Same leading preview + UPDATED tail v2</p>"
        );

        let mut hydrated_event_ids = Vec::new();
        while let Ok(ev) = event_rx.try_recv() {
            if let CoreEvent::MailMessageHydrated(m) = ev {
                hydrated_event_ids.push(m.id);
            }
        }
        assert_eq!(
            hydrated_event_ids,
            vec![
                "m-combined".to_string(),
                "m-changed-content".to_string(),
                "m-changed-body-only".to_string()
            ]
        );

        // Re-delivering the exact same delta must NOT invalidate or trigger any additional GETs.
        sync_mail_folder_delta("inbox", &client, &storage, None, true)
            .await
            .unwrap();
        for id in all_ids {
            hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
                .await
                .unwrap();
        }
        assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
        assert_eq!(older_gets.load(Ordering::SeqCst), 1);
        assert_eq!(combined_gets.load(Ordering::SeqCst), 2);
        assert_eq!(changed_content_gets.load(Ordering::SeqCst), 2);
        assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_deduper_coalesces_overlapping_folder_and_calendar_syncs() {
        use axum::{routing::get, Json, Router};
        use std::sync::atomic::AtomicUsize;

        let folder_hits = Arc::new(AtomicUsize::new(0));
        let cal_hits = Arc::new(AtomicUsize::new(0));
        let fh = Arc::clone(&folder_hits);
        let ch = Arc::clone(&cal_hits);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1.0");
        let base_for_router = base_url.clone();
        let b1 = base_url.clone();
        let b2 = base_url.clone();

        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders/fld-inbox/messages/delta",
                get(move || {
                    let fh = Arc::clone(&fh);
                    let b = b1.clone();
                    async move {
                        fh.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        Json(serde_json::json!({
                            "value": [],
                            "@odata.deltaLink": format!("{b}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d2")
                        }))
                    }
                }),
            )
            .route(
                "/v1.0/me/calendarView/delta",
                get(move || {
                    let ch = Arc::clone(&ch);
                    let b = b2.clone();
                    async move {
                        ch.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        Json(serde_json::json!({
                            "value": [],
                            "@odata.deltaLink": format!("{b}/me/calendarView/delta?$deltatoken=c2")
                        }))
                    }
                }),
            );

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_for_router);
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_mail_folders(&[MailFolder {
                id: "fld-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 0,
            }])
            .unwrap();
        storage
            .upsert_sync_cursor(&SyncCursor {
                scope_key: "mail_delta:fld-inbox".into(),
                delta_link: Some(format!(
                    "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
                )),
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();

        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let cfg = AppConfig {
            active_poll_ms: 5_000,
            mail_poll_ms: 15_000,
            calendar_poll_ms: 60_000,
            ..AppConfig::default()
        };
        let ctrl = spawn_sync_engine(cfg, client, storage, event_tx);

        // Overlapping set_focus + SyncFolder + duplicate SyncFolder must run only 1 delta
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Mail,
            active_folder_id: Some("fld-inbox".into()),
            active_message_id: None,
            active_todo_list_id: None,
        });
        ctrl.request(SyncCommand::SyncFolder {
            folder_id: "fld-inbox".into(),
        });
        ctrl.request(SyncCommand::SyncFolder {
            folder_id: "inbox".into(),
        });

        // Overlapping SyncCalendar bursts must run only 1 calendarView/delta
        ctrl.request(SyncCommand::SyncCalendar);
        ctrl.request(SyncCommand::SyncCalendar);

        tokio::time::sleep(Duration::from_millis(220)).await;
        assert_eq!(folder_hits.load(Ordering::SeqCst), 1);
        assert_eq!(cal_hits.load(Ordering::SeqCst), 1);
        ctrl.request(SyncCommand::Shutdown);
    }

    #[tokio::test]
    async fn test_lane2_skips_inbox_delta_when_inbox_is_active_mail_folder() {
        use axum::{routing::get, Json, Router};
        use std::sync::atomic::AtomicUsize;

        let folders_hits = Arc::new(AtomicUsize::new(0));
        let inbox_delta_hits = Arc::new(AtomicUsize::new(0));
        let fh = Arc::clone(&folders_hits);
        let idh = Arc::clone(&inbox_delta_hits);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1.0");
        let base_for_router = base_url.clone();

        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(move || {
                    let fh = Arc::clone(&fh);
                    async move {
                        fh.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "value": [{
                                "id": "fld-inbox",
                                "displayName": "Inbox",
                                "wellKnownName": "inbox",
                                "childFolderCount": 0,
                                "unreadItemCount": 0,
                                "totalItemCount": 0
                            }]
                        }))
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/fld-inbox/messages/delta",
                get(move || {
                    let idh = Arc::clone(&idh);
                    let b = base_url.clone();
                    async move {
                        idh.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "value": [],
                            "@odata.deltaLink": format!("{b}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1")
                        }))
                    }
                }),
            );

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_for_router);
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_mail_folders(&[MailFolder {
                id: "fld-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 0,
            }])
            .unwrap();
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let shared = SyncSharedState::new();
        let mut mail_backoff = ErrorBackoffState::new(15_000);
        let slow_backoff = ErrorBackoffState::new(60_000);
        let mut last_folders = None;

        assert!(is_inbox_folder_active(Some("fld-inbox"), &storage).await);
        assert!(is_inbox_folder_active(Some("inbox"), &storage).await);
        assert!(!is_inbox_folder_active(Some("fld-sent"), &storage).await);
        assert!(!is_inbox_folder_active(None, &storage).await);

        // When Inbox is active, Lane 2 polls folders only (0 duplicate Inbox delta calls).
        poll_mail_lane2_quiet_with_dedup(
            &client,
            &storage,
            &event_tx,
            &shared,
            &mut mail_backoff,
            &slow_backoff,
            &mut last_folders,
            false,
            None,
        )
        .await;
        assert_eq!(folders_hits.load(Ordering::SeqCst), 1);
        assert_eq!(inbox_delta_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_visible_view_retains_full_cadence_past_2m_and_10m_idle_while_background_throttles(
    ) {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::atomic::AtomicUsize;

        let inbox_hits = Arc::new(AtomicUsize::new(0));
        let folders_hits = Arc::new(AtomicUsize::new(0));
        let cal_hits = Arc::new(AtomicUsize::new(0));
        let todo_hits = Arc::new(AtomicUsize::new(0));
        let inbox_status = Arc::new(AtomicUsize::new(200));
        let cal_status = Arc::new(AtomicUsize::new(200));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/v1.0");
        let base_for_router = base_url.clone();

        let ih = Arc::clone(&inbox_hits);
        let fh = Arc::clone(&folders_hits);
        let ch = Arc::clone(&cal_hits);
        let th = Arc::clone(&todo_hits);
        let is_code = Arc::clone(&inbox_status);
        let cs_code = Arc::clone(&cal_status);
        let b1 = base_url.clone();
        let b2 = base_url.clone();

        let app = Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(move || {
                    let fh = Arc::clone(&fh);
                    async move {
                        fh.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "value": [{
                                "id": "fld-inbox",
                                "displayName": "Inbox",
                                "wellKnownName": "inbox",
                                "childFolderCount": 0,
                                "unreadItemCount": 0,
                                "totalItemCount": 0
                            }]
                        }))
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/fld-inbox/messages/delta",
                get(move || {
                    let ih = Arc::clone(&ih);
                    let code = is_code.load(Ordering::SeqCst);
                    let b = b1.clone();
                    async move {
                        ih.fetch_add(1, Ordering::SeqCst);
                        if code == 503 {
                            (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(serde_json::json!({ "error": { "code": "ServiceUnavailable", "message": "busy" } })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({
                                    "value": [],
                                    "@odata.deltaLink": format!("{b}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1")
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1.0/me/calendarView/delta",
                get(move || {
                    let ch = Arc::clone(&ch);
                    let code = cs_code.load(Ordering::SeqCst);
                    let b = b2.clone();
                    async move {
                        ch.fetch_add(1, Ordering::SeqCst);
                        if code == 401 {
                            (
                                StatusCode::UNAUTHORIZED,
                                Json(serde_json::json!({ "error": { "code": "InvalidAuthenticationToken", "message": "Token expired" } })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({
                                    "value": [],
                                    "@odata.deltaLink": format!("{b}/me/calendarView/delta?$deltatoken=c1")
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1.0/me/todo/lists",
                get(move || {
                    let th = Arc::clone(&th);
                    async move {
                        th.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "value": [{
                                "id": "todo-1",
                                "displayName": "Tasks",
                                "wellknownListName": "defaultList",
                                "isOwner": true,
                                "isShared": false
                            }]
                        }))
                    }
                }),
            )
            .route(
                "/v1.0/me/todo/lists/todo-1/tasks",
                get(|| async { Json(serde_json::json!({ "value": [] })) }),
            )
            .route(
                "/v1.0/me/contacts",
                get(|| async { Json(serde_json::json!({ "value": [] })) }),
            );

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = mock_client(base_for_router);
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_mail_folders(&[MailFolder {
                id: "fld-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 0,
            }])
            .unwrap();
        storage
            .upsert_sync_cursor(&SyncCursor {
                scope_key: "mail_delta:fld-inbox".into(),
                delta_link: Some(format!(
                    "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d0"
                )),
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();

        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let cfg = AppConfig {
            active_poll_ms: 250,
            mail_poll_ms: 500,
            calendar_poll_ms: 1_000,
            ..AppConfig::default()
        };
        let ctrl = spawn_sync_engine(cfg, client, storage, event_tx);

        // 1. Visible Mail at >2 min (180 s) and >10 min (720 s) idle retains full 250 ms cadence
        //    while background mail_tick (folders) and slow_tick (calendar) are throttled.
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Mail,
            active_folder_id: Some("fld-inbox".into()),
            active_message_id: None,
            active_todo_list_id: None,
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        ctrl.set_idle_for_test(Duration::from_secs(180));
        inbox_hits.store(0, Ordering::SeqCst);
        folders_hits.store(0, Ordering::SeqCst);
        cal_hits.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(850)).await;
        assert!(
            inbox_hits.load(Ordering::SeqCst) >= 2,
            "visible Mail must stay on active cadence past 2 min idle, got {}",
            inbox_hits.load(Ordering::SeqCst)
        );
        assert_eq!(
            folders_hits.load(Ordering::SeqCst),
            0,
            "background mail_tick must throttle at >2m idle"
        );
        assert_eq!(
            cal_hits.load(Ordering::SeqCst),
            0,
            "background slow_tick must throttle at >2m idle"
        );

        ctrl.set_idle_for_test(Duration::from_secs(720));
        inbox_hits.store(0, Ordering::SeqCst);
        folders_hits.store(0, Ordering::SeqCst);
        cal_hits.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(850)).await;
        assert!(
            inbox_hits.load(Ordering::SeqCst) >= 2,
            "visible Mail must stay on active cadence past 10 min idle, got {}",
            inbox_hits.load(Ordering::SeqCst)
        );
        assert_eq!(
            folders_hits.load(Ordering::SeqCst),
            0,
            "background mail_tick must throttle at >10m idle"
        );
        assert_eq!(
            cal_hits.load(Ordering::SeqCst),
            0,
            "background slow_tick must throttle at >10m idle"
        );

        // 2. Visible Calendar at >10 min (720 s) idle retains full active_slow_ms (1000 ms) cadence
        //    while non-visible Mail & Tasks stay throttled.
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Calendar,
            active_folder_id: Some("fld-inbox".into()),
            active_message_id: None,
            active_todo_list_id: Some("todo-1".into()),
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        ctrl.set_idle_for_test(Duration::from_secs(720));
        inbox_hits.store(0, Ordering::SeqCst);
        cal_hits.store(0, Ordering::SeqCst);
        todo_hits.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(2_350)).await;
        assert!(
            cal_hits.load(Ordering::SeqCst) >= 2,
            "visible Calendar must stay on active cadence past 10 min idle, got {}",
            cal_hits.load(Ordering::SeqCst)
        );
        assert_eq!(
            inbox_hits.load(Ordering::SeqCst),
            0,
            "non-visible Mail must stay throttled at >10m idle"
        );
        assert_eq!(
            todo_hits.load(Ordering::SeqCst),
            0,
            "non-visible Tasks must stay throttled at >10m idle"
        );

        // 3. Visible Tasks at >10 min (720 s) idle retains full active_slow_ms (1000 ms) cadence.
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Tasks,
            active_folder_id: Some("fld-inbox".into()),
            active_message_id: None,
            active_todo_list_id: Some("todo-1".into()),
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        ctrl.set_idle_for_test(Duration::from_secs(720));
        cal_hits.store(0, Ordering::SeqCst);
        todo_hits.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(2_350)).await;
        assert!(
            todo_hits.load(Ordering::SeqCst) >= 2,
            "visible Tasks must stay on active cadence past 10 min idle, got {}",
            todo_hits.load(Ordering::SeqCst)
        );
        assert_eq!(
            cal_hits.load(Ordering::SeqCst),
            0,
            "non-visible Calendar must stay throttled at >10m idle"
        );

        // 4. Detached / headless FocusTarget::default() at >10 min idle performs 0 active polls.
        ctrl.set_focus(FocusTarget::default());
        tokio::time::sleep(Duration::from_millis(60)).await;
        ctrl.set_idle_for_test(Duration::from_secs(720));
        inbox_hits.store(0, Ordering::SeqCst);
        folders_hits.store(0, Ordering::SeqCst);
        cal_hits.store(0, Ordering::SeqCst);
        todo_hits.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1_250)).await;
        assert_eq!(inbox_hits.load(Ordering::SeqCst), 0);
        assert_eq!(folders_hits.load(Ordering::SeqCst), 0);
        assert_eq!(cal_hits.load(Ordering::SeqCst), 0);
        assert_eq!(todo_hits.load(Ordering::SeqCst), 0);

        // 5. Transient 503 error backoff & 401 auth pause remain intact on visible views.
        inbox_status.store(503, Ordering::SeqCst);
        inbox_hits.store(0, Ordering::SeqCst);
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Mail,
            active_folder_id: Some("fld-inbox".into()),
            active_message_id: None,
            active_todo_list_id: None,
        });
        tokio::time::sleep(Duration::from_millis(550)).await;
        let err_hits = inbox_hits.load(Ordering::SeqCst);
        assert!(
            err_hits <= 2,
            "503 error backoff must suppress rapid visible Mail retries, got {err_hits}"
        );

        cal_status.store(401, Ordering::SeqCst);
        cal_hits.store(0, Ordering::SeqCst);
        ctrl.set_focus(FocusTarget {
            active_view: ActiveView::Calendar,
            active_folder_id: None,
            active_message_id: None,
            active_todo_list_id: None,
        });
        ctrl.request(SyncCommand::SyncCalendar);
        tokio::time::sleep(Duration::from_millis(1_350)).await;
        assert_eq!(
            cal_hits.load(Ordering::SeqCst),
            1,
            "401 auth pause must suppress subsequent visible Calendar ticks"
        );

        ctrl.request(SyncCommand::Shutdown);
    }

    #[tokio::test]
    async fn test_todo_poll_preserves_sqlite_sort_order_and_calendar_poll_preserves_future_events()
    {
        use axum::{http::StatusCode, routing::get, Json, Router};

        let now = chrono::Utc::now();
        let in_window_start = (now + chrono::Duration::days(2)).to_rfc3339();
        let in_window_end =
            (now + chrono::Duration::days(2) + chrono::Duration::hours(1)).to_rfc3339();
        let future_start = (now + chrono::Duration::days(45)).to_rfc3339();
        let future_end =
            (now + chrono::Duration::days(45) + chrono::Duration::hours(1)).to_rfc3339();

        let in_window_start_c = in_window_start.clone();
        let in_window_end_c = in_window_end.clone();

        let router = Router::new()
            .route(
                "/v1.0/me/todo/lists",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [
                                { "id": "list-1", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false }
                            ]
                        })),
                    )
                }),
            )
            .route(
                "/v1.0/me/todo/lists/list-1/tasks",
                get(|| async {
                    // Intentionally unsorted Graph order: completed first, then normal, then due earlier!
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [
                                { "id": "t-done", "title": "Completed task", "status": "completed", "importance": "high" },
                                { "id": "t-nodue", "title": "No due date", "status": "notStarted", "importance": "normal" },
                                { "id": "t-due-soon", "title": "Due tomorrow", "status": "notStarted", "importance": "normal", "dueDateTime": { "dateTime": "2026-11-26T00:00:00", "timeZone": "UTC" } }
                            ]
                        })),
                    )
                }),
            )
            .route(
                "/v1.0/me/calendarView/delta",
                get(move || {
                    let s = in_window_start_c.clone();
                    let e = in_window_end_c.clone();
                    async move {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/calendarView/delta?$deltatoken=tok1",
                                "value": [
                                    {
                                        "id": "ev-near",
                                        "subject": "Near Meeting",
                                        "start": { "dateTime": s, "timeZone": "UTC" },
                                        "end": { "dateTime": e, "timeZone": "UTC" }
                                    }
                                ]
                            })),
                        )
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
        let graph = GraphClient::new(cfg, auth).unwrap();
        let storage = Storage::open_in_memory().unwrap();

        // Pre-seed a locally created event 45 days in the future (> 30d window!)
        storage
            .upsert_calendar_events(&[crate::models::CalendarEvent {
                id: "ev-far-45d".into(),
                subject: "Far Future Conference".into(),
                start_iso: future_start,
                end_iso: future_end,
                time_zone: "UTC".into(),
                ..Default::default()
            }])
            .unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let shared = SyncSharedState::new();
        let mut backoff = ErrorBackoffState::new(1000);
        let mut breakers = CapabilityCircuitBreakers::default();

        poll_todo_quiet(
            Some("list-1"),
            &graph,
            &storage,
            &tx,
            &shared,
            &mut backoff,
            &mut breakers,
            "fp",
        )
        .await;

        let mut todo_order = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let CoreEvent::TodoTasksUpdated { tasks, .. } = ev {
                todo_order = tasks.into_iter().map(|t| t.id).collect();
            }
        }
        assert_eq!(
            todo_order,
            vec!["t-due-soon", "t-nodue", "t-done"],
            "poll_todo_quiet must emit SQLite sorted order instead of raw unsorted Graph order"
        );

        poll_calendar_quiet(
            &graph,
            &storage,
            &tx,
            &shared,
            &mut backoff,
            &mut breakers,
            "fp",
        )
        .await;

        let mut cal_ids = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let CoreEvent::CalendarEventsUpdated(events) = ev {
                cal_ids = events.into_iter().map(|e| e.id).collect();
            }
        }
        assert!(
            cal_ids.contains(&"ev-near".to_string()) && cal_ids.contains(&"ev-far-45d".to_string()),
            "calendar poll must preserve locally stored >30d future events, got {cal_ids:?}"
        );
    }

    #[tokio::test]
    async fn test_refresh_all_keeps_busy_true_until_active_folder_and_todo_complete() {
        use axum::{http::StatusCode, routing::get, Json, Router};

        let router = Router::new()
            .route(
                "/v1.0/me",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "id": "u1", "displayName": "User", "mail": "u@example.com" })),
                    )
                }),
            )
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [
                                { "id": "f-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "unreadItemCount": 0, "totalItemCount": 0 },
                                { "id": "f-sent", "displayName": "Sent", "wellKnownName": "sentitems", "unreadItemCount": 0, "totalItemCount": 1 }
                            ]
                        })),
                    )
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-inbox/messages/delta",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "@odata.deltaLink": "d1", "value": [] })),
                    )
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-sent/messages/delta",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "@odata.deltaLink": "d2",
                            "value": [
                                {
                                    "id": "m-sent-1",
                                    "parentFolderId": "f-sent",
                                    "subject": "Sent item",
                                    "receivedDateTime": "2026-11-25T08:00:00Z",
                                    "isRead": true
                                }
                            ]
                        })),
                    )
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-sent/messages",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "value": [] })),
                    )
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-inbox/messages",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "value": [] })),
                    )
                }),
            )
            .route(
                "/v1.0/me/calendarView/delta",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "@odata.deltaLink": "dc1", "value": [] })),
                    )
                }),
            )
            .route(
                "/v1.0/me/contacts",
                get(|| async {
                    (StatusCode::OK, Json(serde_json::json!({ "value": [] })))
                }),
            )
            .route(
                "/v1.0/me/todo/lists",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [
                                { "id": "l-def", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false },
                                { "id": "l-work", "displayName": "Work", "isOwner": true, "isShared": false }
                            ]
                        })),
                    )
                }),
            )
            .route(
                "/v1.0/me/todo/lists/l-def/tasks",
                get(|| async { (StatusCode::OK, Json(serde_json::json!({ "value": [] }))) }),
            )
            .route(
                "/v1.0/me/todo/lists/l-work/tasks",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [{ "id": "tw-1", "title": "Work task", "status": "notStarted", "importance": "normal" }]
                        })),
                    )
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
        let graph = GraphClient::new(cfg, auth).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let shared = SyncSharedState::new();
        let mut mail_backoff = ErrorBackoffState::new(1000);
        let mut slow_backoff = ErrorBackoffState::new(1000);
        let mut breakers = CapabilityCircuitBreakers::default();
        let mut last_folders = None;

        let focus = FocusTarget {
            active_view: ActiveView::Mail,
            active_folder_id: Some("f-sent".into()),
            active_message_id: None,
            active_todo_list_id: Some("l-work".into()),
        };
        run_refresh_all_and_emit(
            &focus,
            &graph,
            &storage,
            &tx,
            &shared,
            &mut mail_backoff,
            &mut slow_backoff,
            &mut breakers,
            &mut last_folders,
        )
        .await;

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        let sent_pos = events
            .iter()
            .position(|e| matches!(e, CoreEvent::MailMessagesUpdated { folder_id, .. } if folder_id == "f-sent"))
            .expect("active Sent folder synced");
        let work_todo_pos = events
            .iter()
            .position(
                |e| matches!(e, CoreEvent::TodoTasksUpdated { list_id, .. } if list_id == "l-work"),
            )
            .expect("active Work todo list synced");
        let busy_false_positions: Vec<usize> = events
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                matches!(e, CoreEvent::SyncStateChanged { busy: false, .. }).then_some(i)
            })
            .collect();
        assert_eq!(busy_false_positions.len(), 1);
        assert!(
            busy_false_positions[0] > sent_pos && busy_false_positions[0] > work_todo_pos,
            "SyncStateChanged(busy=false) must only fire after active folder & active todo list finish"
        );
    }

    #[tokio::test]
    async fn test_bootstrap_outlook_with_profile_overlaps_wave2_and_returns_profile() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let me_hits = Arc::new(AtomicUsize::new(0));
        let me_hits_srv = Arc::clone(&me_hits);
        let wave2_barrier = Arc::new(tokio::sync::Barrier::new(3));
        let b_inbox = Arc::clone(&wave2_barrier);
        let b_sent = Arc::clone(&wave2_barrier);
        let b_tasks = Arc::clone(&wave2_barrier);

        let router = Router::new()
            .route(
                "/v1.0/me",
                get(move || {
                    let hits = Arc::clone(&me_hits_srv);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "id": "u-boot",
                                "displayName": "Boot User",
                                "mail": "boot@example.com"
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [
                                { "id": "f-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "childFolderCount": 0 },
                                { "id": "f-sent", "displayName": "Sent Items", "wellKnownName": "sentitems", "childFolderCount": 0 },
                                { "id": "f-d", "displayName": "Drafts", "wellKnownName": "drafts", "childFolderCount": 0 },
                                { "id": "f-a", "displayName": "Archive", "wellKnownName": "archive", "childFolderCount": 0 },
                                { "id": "f-del", "displayName": "Deleted", "wellKnownName": "deleteditems", "childFolderCount": 0 },
                                { "id": "f-j", "displayName": "Junk", "wellKnownName": "junkemail", "childFolderCount": 0 }
                            ]
                        })),
                    )
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-inbox/messages/delta",
                get(move || {
                    let b = Arc::clone(&b_inbox);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({ "@odata.deltaLink": "d-in", "value": [] })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-sent/messages/delta",
                get(move || {
                    let b = Arc::clone(&b_sent);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({ "@odata.deltaLink": "d-sent", "value": [] })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/calendarView",
                get(|| async { (StatusCode::OK, Json(serde_json::json!({ "value": [] }))) }),
            )
            .route(
                "/v1.0/me/contacts",
                get(|| async { (StatusCode::OK, Json(serde_json::json!({ "value": [] }))) }),
            )
            .route(
                "/v1.0/me/todo/lists",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [{ "id": "l-def", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false }]
                        })),
                    )
                }),
            )
            .route(
                "/v1.0/me/todo/lists/l-def/tasks",
                get(move || {
                    let b = Arc::clone(&b_tasks);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "value": [{ "id": "t-1", "title": "Wave 2 task", "status": "notStarted", "importance": "normal" }]
                            })),
                        )
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
        let graph = GraphClient::new(cfg, auth).unwrap();
        let storage = Storage::open_in_memory().unwrap();

        let (res, profile) = tokio::time::timeout(
            Duration::from_secs(3),
            bootstrap_outlook_with_profile(&graph, &storage),
        )
        .await
        .expect("Wave 2 inbox, sentitems, and todo tasks must overlap concurrently");
        res.unwrap();
        assert_eq!(profile.as_ref().map(|p| p.id.as_str()), Some("u-boot"));
        assert_eq!(me_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            storage.list_todo_tasks(Some("l-def"), true).unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn test_refresh_all_overlaps_domains_and_deduplicates_todo_lists() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let barrier = Arc::new(tokio::sync::Barrier::new(6));
        let b_me = Arc::clone(&barrier);
        let b_folders = Arc::clone(&barrier);
        let b_msg = Arc::clone(&barrier);
        let b_cal = Arc::clone(&barrier);
        let b_todo = Arc::clone(&barrier);
        let b_contacts = Arc::clone(&barrier);
        let todo_list_hits = Arc::new(AtomicUsize::new(0));
        let todo_list_hits_srv = Arc::clone(&todo_list_hits);

        let router = Router::new()
            .route(
                "/v1.0/me",
                get(move || {
                    let b = Arc::clone(&b_me);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({ "id": "u1", "displayName": "U" })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders",
                get(move || {
                    let b = Arc::clone(&b_folders);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "value": [
                                    { "id": "f-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "childFolderCount": 0 },
                                    { "id": "f-sent", "displayName": "Sent", "wellKnownName": "sentitems", "childFolderCount": 0 },
                                    { "id": "f-d", "displayName": "Drafts", "wellKnownName": "drafts", "childFolderCount": 0 },
                                    { "id": "f-a", "displayName": "Archive", "wellKnownName": "archive", "childFolderCount": 0 },
                                    { "id": "f-del", "displayName": "Deleted", "wellKnownName": "deleteditems", "childFolderCount": 0 },
                                    { "id": "f-j", "displayName": "Junk", "wellKnownName": "junkemail", "childFolderCount": 0 }
                                ]
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-inbox/messages/delta",
                get(|| async {
                    (StatusCode::OK, Json(serde_json::json!({ "@odata.deltaLink": "d1", "value": [] })))
                }),
            )
            .route(
                "/v1.0/me/mailFolders/f-sent/messages/delta",
                get(|| async {
                    (StatusCode::OK, Json(serde_json::json!({ "@odata.deltaLink": "d2", "value": [] })))
                }),
            )
            .route(
                "/v1.0/me/messages/m-active",
                get(move || {
                    let b = Arc::clone(&b_msg);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "id": "m-active",
                                "parentFolderId": "f-sent",
                                "subject": "Active",
                                "receivedDateTime": "2026-11-25T10:00:00Z",
                                "body": { "contentType": "text", "content": "Body" }
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/calendarView/delta",
                get(move || {
                    let b = Arc::clone(&b_cal);
                    async move {
                        b.wait().await;
                        (StatusCode::OK, Json(serde_json::json!({ "@odata.deltaLink": "dc1", "value": [] })))
                    }
                }),
            )
            .route(
                "/v1.0/me/contacts",
                get(move || {
                    let b = Arc::clone(&b_contacts);
                    async move {
                        b.wait().await;
                        (StatusCode::OK, Json(serde_json::json!({ "value": [] })))
                    }
                }),
            )
            .route(
                "/v1.0/me/todo/lists",
                get(move || {
                    let b = Arc::clone(&b_todo);
                    let hits = Arc::clone(&todo_list_hits_srv);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "value": [
                                    { "id": "l-def", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false },
                                    { "id": "l-work", "displayName": "Work", "isOwner": true, "isShared": false }
                                ]
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/todo/lists/l-work/tasks",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [{ "id": "tw-1", "title": "Work task", "status": "notStarted", "importance": "normal" }]
                        })),
                    )
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
        let graph = GraphClient::new(cfg, auth).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let shared = SyncSharedState::new();
        let mut mail_backoff = ErrorBackoffState::new(1000);
        let mut slow_backoff = ErrorBackoffState::new(1000);
        let mut breakers = CapabilityCircuitBreakers::default();
        let mut last_folders = None;
        let focus = FocusTarget {
            active_view: ActiveView::Mail,
            active_folder_id: Some("f-sent".into()),
            active_message_id: Some("m-active".into()),
            active_todo_list_id: Some("l-work".into()),
        };

        tokio::time::timeout(
            Duration::from_secs(3),
            run_refresh_all_and_emit(
                &focus,
                &graph,
                &storage,
                &tx,
                &shared,
                &mut mail_backoff,
                &mut slow_backoff,
                &mut breakers,
                &mut last_folders,
            ),
        )
        .await
        .expect(
            "RefreshAll must overlap profile, mail, active hydration, calendar, todo, and contacts",
        );

        assert_eq!(
            todo_list_hits.load(Ordering::SeqCst),
            1,
            "RefreshAll must fetch /me/todo/lists only once when active_todo_list_id is set"
        );
    }

    #[tokio::test]
    async fn test_lane1_hydrate_message_not_blocked_by_inflight_folder_sync() {
        use axum::{http::StatusCode, routing::get, Json, Router};

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let b_folder = Arc::clone(&barrier);
        let b_msg = Arc::clone(&barrier);

        let router = Router::new()
            .route(
                "/v1.0/me/mailFolders/f-slow/messages/delta",
                get(move || {
                    let b = Arc::clone(&b_folder);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({ "@odata.deltaLink": "d-slow", "value": [] })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/me/messages/m-fast",
                get(move || {
                    let b = Arc::clone(&b_msg);
                    async move {
                        b.wait().await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "id": "m-fast",
                                "parentFolderId": "f-slow",
                                "subject": "Fast Hydrate",
                                "receivedDateTime": "2026-11-25T10:00:00Z",
                                "body": { "contentType": "text", "content": "Fast body" }
                            })),
                        )
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            active_poll_ms: 60_000,
            mail_poll_ms: 60_000,
            calendar_poll_ms: 60_000,
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
        let graph = GraphClient::new(cfg.clone(), auth).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_mail_folders(&[MailFolder {
                id: "f-slow".into(),
                display_name: "Slow".into(),
                well_known_name: None,
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 0,
            }])
            .unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let ctrl = spawn_sync_engine(cfg, graph, storage, tx);
        ctrl.request(SyncCommand::SyncFolder {
            folder_id: "f-slow".into(),
        });
        ctrl.request(SyncCommand::HydrateMessage {
            message_id: "m-fast".into(),
        });

        let hydrated = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = rx.recv().await {
                if let CoreEvent::MailMessageHydrated(msg) = ev {
                    if msg.id == "m-fast" {
                        return msg;
                    }
                }
            }
            panic!("channel closed before hydration");
        })
        .await
        .expect("HydrateMessage must run concurrently while SyncFolder is in-flight");
        assert_eq!(hydrated.subject, "Fast Hydrate");
        ctrl.request(SyncCommand::Shutdown);
    }

    #[tokio::test]
    async fn test_prefetch_messages_batches_uncached_and_skips_loaded() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let batch_hits = Arc::new(AtomicUsize::new(0));
        let batch_hits_srv = Arc::clone(&batch_hits);
        let requested_urls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let requested_urls_srv = Arc::clone(&requested_urls);

        let router = Router::new().route(
            "/v1.0/$batch",
            post(move |Json(payload): Json<serde_json::Value>| {
                let hits = Arc::clone(&batch_hits_srv);
                let urls = Arc::clone(&requested_urls_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let mut responses = Vec::new();
                    if let Some(reqs) = payload["requests"].as_array() {
                        for req in reqs {
                            let id = req["id"].as_str().unwrap_or("").to_string();
                            let url = req["url"].as_str().unwrap_or("").to_string();
                            urls.lock().unwrap().push(url.clone());
                            let msg_id = if url.contains("m-p2") {
                                "m-p2"
                            } else {
                                "m-p3"
                            };
                            responses.push(serde_json::json!({
                                "id": id,
                                "status": 200,
                                "body": {
                                    "id": msg_id,
                                    "parentFolderId": "f-inbox",
                                    "subject": format!("Prefetched {msg_id}"),
                                    "receivedDateTime": "2026-11-25T10:00:00Z",
                                    "body": { "contentType": "text", "content": format!("Body {msg_id}") }
                                }
                            }));
                        }
                    }
                    (StatusCode::OK, Json(serde_json::json!({ "responses": responses })))
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            active_poll_ms: 60_000,
            mail_poll_ms: 60_000,
            calendar_poll_ms: 60_000,
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
        let graph = GraphClient::new(cfg.clone(), auth).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let mk = |id: &str, body_loaded: bool| MailMessage {
            id: id.into(),
            folder_id: Some("f-inbox".into()),
            subject: id.into(),
            received_at: "2026-11-25T10:00:00Z".into(),
            body_loaded,
            body_plain: if body_loaded {
                "Already loaded".into()
            } else {
                String::new()
            },
            ..Default::default()
        };
        storage
            .upsert_mail_messages(&[mk("m-p1", true), mk("m-p2", false), mk("m-p3", false)])
            .unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let ctrl = spawn_sync_engine(cfg, graph, storage.clone(), tx);
        ctrl.request(SyncCommand::PrefetchMessages {
            message_ids: vec!["m-p1".into(), "m-p2".into(), "m-p3".into()],
        });

        let mut hydrated_ids = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while hydrated_ids.len() < 2 {
                if let Some(CoreEvent::MailMessageHydrated(msg)) = rx.recv().await {
                    hydrated_ids.push(msg.id);
                }
            }
        })
        .await
        .expect("expected 2 prefetched MailMessageHydrated events");

        hydrated_ids.sort();
        assert_eq!(hydrated_ids, vec!["m-p2", "m-p3"]);
        assert_eq!(batch_hits.load(Ordering::SeqCst), 1);
        let urls = requested_urls.lock().unwrap();
        assert_eq!(urls.len(), 2);
        assert!(urls.iter().all(|u| !u.contains("m-p1")));
        assert!(
            storage
                .get_mail_message("m-p2")
                .unwrap()
                .unwrap()
                .body_loaded
        );
        assert!(
            storage
                .get_mail_message("m-p3")
                .unwrap()
                .unwrap()
                .body_loaded
        );
        ctrl.request(SyncCommand::Shutdown);
    }
}
