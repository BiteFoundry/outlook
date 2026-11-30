//! Single-source-of-truth action registry (`OUTLOOK_ACTIONS`) for `which-key` leader popups,
//! scoped responsive hints, `?` Help groups, and Command Palette commands.

mod descriptors;
mod ids;

use bitefoundry_tui_chrome::ActionRegistry;

pub use descriptors::OUTLOOK_ACTION_DESCRIPTORS;
pub use ids::{OutlookActionId, OutlookActionScope};

/// Single-source-of-truth action registry for the Microsoft Outlook TUI.
pub static OUTLOOK_ACTIONS: ActionRegistry<OutlookActionId, OutlookActionScope> =
    ActionRegistry::new(OUTLOOK_ACTION_DESCRIPTORS);
