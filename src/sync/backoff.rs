//! Adaptive idle/error backoff (via [`bitefoundry_runtime::sync`]), Outlook capability
//! circuit-breakers, sync deduplication, and Microsoft Graph sync error classification.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) use bitefoundry_runtime::sync::{ErrorBackoffState, PeriodicBackoffTracker};
use tokio::sync::mpsc;

use crate::models::{CoreEvent, POLL_RETRY_SUMMARY};

use super::AUTH_EXPIRY_PAUSE_SECS;

/// Wrapper around [`bitefoundry_runtime::sync::SyncSharedState`] preserving test-only synthetic
/// idle offsets used by deterministic sync scheduler tests.
pub(crate) struct SyncSharedState {
    inner: bitefoundry_runtime::sync::SyncSharedState,
    #[cfg(test)]
    test_idle_offset_ms: AtomicU64,
}

impl SyncSharedState {
    pub(crate) fn new() -> Self {
        Self::with_epoch(Instant::now())
    }

    pub(crate) fn with_epoch(epoch: Instant) -> Self {
        Self {
            inner: bitefoundry_runtime::sync::SyncSharedState::with_epoch(epoch),
            #[cfg(test)]
            test_idle_offset_ms: AtomicU64::new(0),
        }
    }

    pub(crate) fn record_activity(&self, now: Instant) {
        self.inner.record_activity(now);
        #[cfg(test)]
        self.test_idle_offset_ms.store(0, Ordering::Release);
    }

    pub(crate) fn idle_snapshot(&self, now: Instant) -> (Duration, u64) {
        let (idle, seq) = self.inner.idle_snapshot(now);
        #[cfg(test)]
        let idle = idle.saturating_add(Duration::from_millis(
            self.test_idle_offset_ms.load(Ordering::Acquire),
        ));
        (idle, seq)
    }

    #[cfg(test)]
    pub(crate) fn set_test_idle_offset(&self, offset: Duration) {
        self.test_idle_offset_ms
            .store(offset.as_millis() as u64, Ordering::Release);
    }

    pub(crate) fn pause_auth(&self, now: Instant, duration: Duration) {
        self.inner.pause_auth(now, duration);
    }

    pub(crate) fn clear_auth_pause(&self) {
        self.inner.clear_auth_pause();
    }

    pub(crate) fn is_auth_paused(&self, now: Instant) -> bool {
        self.inner.is_auth_paused(now)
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

    if detail.starts_with("403 ")
        || lower.contains("forbidden")
        || lower.contains("authorization_requestdenied")
        || lower.contains("insufficient")
        || lower.contains("erroraccessdenied")
        || lower.contains("aclcheckfailed")
    {
        return SyncErrorKind::Forbidden403;
    }

    if detail.starts_with("401 ")
        || lower.contains("unauthorized")
        || lower.contains("token expired")
    {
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
