use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use rand::Rng;
use tokio::sync::mpsc;

use crate::models::{CoreEvent, POLL_RETRY_SUMMARY};

use super::{
    AUTH_EXPIRY_PAUSE_SECS, DEEP_IDLE_THRESHOLD_SECS, IDLE_THRESHOLD_SECS, MAX_ERROR_BACKOFF_MS,
};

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

pub(crate) fn emit_recovered_if_needed(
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

pub(crate) fn handle_quiet_mail_error(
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
