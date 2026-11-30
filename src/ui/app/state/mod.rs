//! Core TUI state structs (`AppState`, `UiState`), focus/scroll types, and `UiMsg`.

mod app_state;
mod types;
mod ui_msg;
mod ui_state;

pub use app_state::AppState;
pub use types::{
    CalendarRangeFilter, Focus, MailListRow, NarrowPane, OutlookDragPayload, OutlookDropTarget,
    PendingPixelGraphic, ScrollState, MAX_RAW_IMAGE_CACHE_BYTES, MAX_RAW_IMAGE_CACHE_ENTRIES,
};
pub(crate) use types::{
    MailNavRowsCache, MailNavRowsKey, VisibleMailRowsCache, VisibleMailRowsKey,
};
pub(super) use types::{PendingDraftWrite, INITIAL_MAIL_HISTORY_LIMIT};
pub use ui_msg::UiMsg;
pub use ui_state::UiState;
