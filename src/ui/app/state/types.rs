//! Shared focus, scroll, cache key, graphic, and draft-write helper types for `UiState`/`AppState`.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::NaiveDate;
use ratatui::layout::Rect;

use crate::config::MailDraftFields;
use crate::img_preview::TerminalImageProtocol;
use crate::ui::nav_pane::NavRow;
use crate::ui::overlays::mail_compose::MailComposeOverlay;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Nav,
    List,
    Reader,
    Overlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NarrowPane {
    Folders,
    #[default]
    List,
    Read,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalendarRangeFilter {
    Today,
    Tomorrow,
    Next7Days,
    ThisMonth,
    #[default]
    AllUpcoming,
    SpecificDate(NaiveDate),
}

impl CalendarRangeFilter {
    pub fn label(self) -> String {
        match self {
            Self::Today => "Today".to_string(),
            Self::Tomorrow => "Tomorrow".to_string(),
            Self::Next7Days => "Next 7 Days".to_string(),
            Self::ThisMonth => "This Month".to_string(),
            Self::AllUpcoming => "Upcoming".to_string(),
            Self::SpecificDate(d) => d.format("%b %d").to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MailListRow {
    pub primary_msg_idx: usize,
    pub thread_msg_indices: Vec<usize>,
    pub unread_count: usize,
    pub any_flagged: bool,
    pub any_attachments: bool,
    pub count: usize,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct VisibleMailRowsKey {
    pub mail_data_gen: u64,
    pub msg_len: usize,
    pub msg_ptr: usize,
    pub endpoints_sig: u64,
    pub active_folder_id: String,
    pub mail_unread_only: bool,
    pub focused_only: bool,
    pub group_threads: bool,
}

pub(crate) struct VisibleMailRowsCache {
    pub key: VisibleMailRowsKey,
    pub rows: Arc<[MailListRow]>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MailNavRowsKey {
    pub mail_folders_gen: u64,
    pub mail_data_gen: u64,
    pub flags_gen: u64,
    pub folders_len: usize,
    pub folders_ptr: usize,
    pub favs_len: usize,
    pub favs_ptr: usize,
    pub nav_fold_gen: u64,
    pub collapsed_len: usize,
    pub collapsed_xor_hash: u64,
}

pub(crate) struct MailNavRowsCache {
    pub key: MailNavRowsKey,
    pub rows: Arc<[NavRow]>,
}

#[derive(Debug, Clone, Default)]
pub struct ScrollState {
    pub selected_idx: Option<usize>,
    pub area: Rect,
    pub total_lines: usize,
    pub offset: usize,
}

impl ScrollState {
    pub fn scroll_up(&mut self, lines: usize) {
        self.offset = self.offset.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize, viewport_height: usize) {
        let max_off = self.total_lines.saturating_sub(viewport_height);
        self.offset = self.offset.saturating_add(lines).min(max_off);
    }

    pub fn top(&mut self) {
        self.offset = 0;
    }

    pub fn bottom(&mut self, viewport_height: usize) {
        self.offset = self.total_lines.saturating_sub(viewport_height);
    }
}

pub const MAX_RAW_IMAGE_CACHE_ENTRIES: usize = 8;
pub const MAX_RAW_IMAGE_CACHE_BYTES: usize = 16 * 1024 * 1024;
// Preserve the initial history jump when the cache already holds several pages.
pub(in crate::ui::app) const INITIAL_MAIL_HISTORY_LIMIT: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlookDragPayload {
    pub message_ids: Vec<String>,
    pub label: String,
    pub source_folder_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlookDropTarget {
    pub folder_id: String,
    pub folder_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPixelGraphic {
    pub cache_key: String,
    pub rect: Rect,
    pub protocol: TerminalImageProtocol,
    /// Optional pre-encoded terminal escape sequence (used by `HtmlPreviewOverlay` graphics
    /// cached on the overlay rather than in `AppState::image_cache`).
    pub payload: Option<Arc<str>>,
}

pub(in crate::ui::app) struct PendingDraftWrite {
    pub(in crate::ui::app) fields: MailDraftFields,
    pub(in crate::ui::app) files: Vec<PathBuf>,
    pub(in crate::ui::app) images: Vec<String>,
    pub(in crate::ui::app) queued: Option<MailComposeOverlay>,
}
