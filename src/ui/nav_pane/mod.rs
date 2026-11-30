//! Unified Left Sidebar (`ui/nav_pane/`):
//! - Top tab header: `1 Mail · 2 Cal · 3 Tasks` (clickable + `1`/`2`/`3` & `Alt+1..3`)
//! - Action strip: `[Ctrl+K Jump]` + `[Filter]` + `[+New]`
//! - Tab 0 (`Mail`): `FAVORITES` (Inbox, Unread, Flagged, Drafts, Sent, Archive, Trash + user favorites) + `FOLDERS`
//! - Tab 1 (`Calendar`): Compact Mini Month Calendar Grid (today + `•` event days) + Quick Range Jumpers
//! - Tab 2 (`Tasks`): Microsoft To Do lists + `n` to create list

mod calendar;
mod render;
mod rows;
#[cfg(test)]
mod tests;

use crate::ui::{app::CalendarRangeFilter, hitmap::ButtonId};

pub(crate) use crate::models::folder_display_paths;
pub use render::draw;
pub use rows::{build_nav_rows, build_nav_rows_cached, nav_row_count};

pub const TAB_MAIL: usize = 0;
pub const TAB_CALENDAR: usize = 1;
pub const TAB_TASKS: usize = 2;
pub const TAB_COUNT: usize = 3;

pub const VIRTUAL_UNREAD_FOLDER: &str = "__virtual_unread__";
pub const VIRTUAL_FLAGGED_FOLDER: &str = "__virtual_flagged__";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavRow {
    SectionHeader {
        label: &'static str,
    },
    MailFolder {
        folder_id: String,
        display_name: String,
        unread: i32,
        is_virtual: bool,
        depth: u8,
        /// The folder has subfolders (cached children or a non-zero `childFolderCount`).
        has_children: bool,
        /// Its subfolders are listed beneath it (`false` when collapsed or childless).
        expanded: bool,
    },
    CalendarRange {
        label: &'static str,
        range: CalendarRangeFilter,
    },
    TodoList {
        list_id: String,
        display_name: String,
        wellknown: Option<String>,
    },
    ActionButton {
        label: &'static str,
        action_id: ButtonId,
    },
}

impl NavRow {
    pub fn is_selectable(&self) -> bool {
        !matches!(self, Self::SectionHeader { .. })
    }
}
