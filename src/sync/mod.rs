//! Adaptive two-lane background synchronization engine for Microsoft Outlook
//! (Lane 1: Fast Interactive Lane + Lane 2: Quiet Background Poll Lane).

mod backoff;
mod bootstrap;
mod calendar;
mod contacts;
mod delta;
mod mail_lane1;
mod mail_poll;
mod scheduler;
mod tasks;

#[cfg(test)]
mod tests;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

use crate::{graph::GraphClient, storage::Storage};

pub(crate) use backoff::{
    classify_sync_error, emit_recovered_if_needed, handle_quiet_mail_error, is_expired_delta_error,
    try_acquire_sync_slot, CapabilityCircuitBreakers, ErrorBackoffState, PeriodicBackoffTracker,
    SyncDeduper, SyncErrorKind, SyncSharedState,
};
pub use bootstrap::bootstrap_outlook;
pub(crate) use bootstrap::{
    bootstrap_outlook_with_profile, run_bootstrap_and_emit, run_refresh_all_and_emit,
};
pub(crate) use calendar::{
    calendar_cache_window_start, default_calendar_window, poll_calendar_quiet,
    poll_calendar_with_flag,
};
pub(crate) use contacts::{poll_contacts_quiet, poll_contacts_with_flag};
#[cfg(test)]
pub(crate) use delta::INTERACTIVE_DELTA_MAX_PAGES;
pub(crate) use delta::{resolve_canonical_folder_id, sync_mail_folder_for_listing};
pub use delta::{sync_mail_folder_delta, MailFolderSyncOutcome};
#[cfg(test)]
use delta::{sync_mail_folder_delta_with_page_size, sync_mail_folder_for_listing_with_budget};
pub(crate) use mail_lane1::{
    hydrate_message_if_needed, prefetch_unread_bodies, spawn_folder_sync, spawn_hydrate_message,
    spawn_load_older_mail, spawn_prefetch_messages, ActiveFolderSyncState,
};
#[cfg(test)]
use mail_poll::poll_mail_lane2_quiet;
pub(crate) use mail_poll::{
    find_new_unread_mail_candidate, is_inbox_folder_active, poll_mail_folders_quiet,
    poll_mail_lane2_quiet_with_dedup, sync_mail_folder, sync_mail_folder_deduped,
};
pub use scheduler::spawn_sync_engine;
pub(crate) use tasks::{
    pick_default_todo_list, poll_todo_quiet, poll_todo_with_flag, resolve_todo_dedup_key,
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
