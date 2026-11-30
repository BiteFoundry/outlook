//! Mouse scroll, click hit-testing, drag selection, divider/scrollbar drag, hover, button routing,
//! and right-click context menu dispatch.

mod buttons;
mod click;
mod scroll_drag;

use crate::ui::app::{AppState, UiState};

use super::{Action, DispatchOutcome};

pub(super) use buttons::open_context_menu_at;
pub(super) use click::handle_click;
pub use scroll_drag::handle_mouse_move;
pub(super) use scroll_drag::{handle_drag, handle_up, toggle_mouse_capture};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> DispatchOutcome {
    match action {
        Action::MouseScroll { delta, column, row } => {
            scroll_drag::handle_mouse_scroll(app, ui, delta, column, row);
            DispatchOutcome::Handled(false)
        }
        Action::OpenContextMenuAt { column, row } => {
            if ui.item_drag.is_active() {
                ui.item_drag.cancel();
                return DispatchOutcome::Handled(false);
            }
            ui.item_drag.cancel();
            if ui.overlays.is_empty() {
                open_context_menu_at(column, row, app, ui);
            }
            DispatchOutcome::Handled(false)
        }
        Action::Click { column, row } => {
            DispatchOutcome::Handled(handle_click(column, row, false, app, ui))
        }
        Action::AltClick { column, row } => {
            DispatchOutcome::Handled(handle_click(column, row, true, app, ui))
        }
        Action::MouseDrag { column, row } => {
            let _ = handle_drag(column, row, app, ui);
            DispatchOutcome::Handled(false)
        }
        Action::MouseUp { column, row } => {
            let _ = handle_up(column, row, app, ui);
            DispatchOutcome::Handled(false)
        }
        Action::MouseMove { column, row } => {
            let _ = handle_mouse_move(column, row, ui);
            DispatchOutcome::Handled(false)
        }
        Action::ToggleMouseCapture => {
            toggle_mouse_capture(ui);
            DispatchOutcome::Handled(false)
        }
        other => DispatchOutcome::Unhandled(other),
    }
}
