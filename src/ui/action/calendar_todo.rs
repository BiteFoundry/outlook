//! Calendar event and Microsoft To Do action handlers.

use crate::ui::app::{AppState, CalendarRangeFilter, Focus, UiState};
use crate::ui::mail_view::retain_latest_reader_layout;
use crate::ui::nav_pane::{TAB_CALENDAR, TAB_MAIL};
use crate::ui::overlays::quick_input::QuickInputOverlay;
use crate::ui::overlays::{Overlay, OverlayKind};

use super::{Action, DispatchOutcome};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> DispatchOutcome {
    match action {
        // Calendar
        Action::OpenEventForm => {
            ui.close_overlays_of(OverlayKind::EventForm);
            ui.push_overlay(Overlay::event_form());
        }
        Action::SelectCalendarToday => {
            ui.cal_range = CalendarRangeFilter::Today;
            ui.cal_month_cursor = chrono::Local::now().date_naive();
            app.reconcile_calendar_selection(ui);
            ui.cal_list_scroll.offset = 0;
            ui.cal_detail_scroll.offset = 0;
            ui.set_focus(Focus::List);
        }
        Action::CreateCalendarEvent(ev) => {
            app.create_calendar_event(ui, ev);
        }
        Action::DeleteCalendarEvent => {
            app.delete_selected_calendar_event(ui);
        }
        Action::CalendarRsvp(rsvp) => {
            let target_id = match ui.active_nav_tab {
                TAB_MAIL => app
                    .active_mail()
                    .and_then(|m| m.meeting_request.as_ref())
                    .and_then(|mr| mr.event_id.clone()),
                TAB_CALENDAR => app.active_event_id.clone(),
                _ => None,
            };
            if let Some(eid) = target_id {
                app.respond_calendar_event(ui, eid, rsvp);
            } else {
                ui.info("No calendar event ID available for RSVP");
            }
        }
        Action::JumpToCalendarEvent(event_id) => {
            if ui.active_nav_tab == TAB_MAIL {
                retain_latest_reader_layout();
            }
            ui.active_nav_tab = TAB_CALENDAR;
            ui.cal_range = CalendarRangeFilter::AllUpcoming;
            app.active_event_id = Some(event_id.clone());
            let vis = app.visible_calendar_events(ui);
            ui.cal_list_scroll.selected_idx = vis.iter().position(|e| e.id == event_id);
            ui.set_focus(Focus::List);
            app.request_sync_for_active_view(TAB_CALENDAR);
        }

        // Todo
        Action::OpenNewTodoList => {
            ui.close_overlays_of(OverlayKind::QuickInput);
            ui.push_overlay(Overlay::quick_input(QuickInputOverlay::new_todo_list()));
        }
        Action::OpenNewTodoTask => {
            let list_id = app
                .active_todo_list_id
                .clone()
                .unwrap_or_else(|| "Tasks".to_string());
            ui.close_overlays_of(OverlayKind::QuickInput);
            ui.push_overlay(Overlay::quick_input(QuickInputOverlay::new_todo_task(
                list_id,
            )));
        }
        Action::ToggleTodoHideCompleted => {
            ui.todo_hide_completed = !ui.todo_hide_completed;
            app.reconcile_todo_selection(ui);
            ui.todo_list_scroll.offset = 0;
            ui.todo_detail_scroll.offset = 0;
            ui.info(if ui.todo_hide_completed {
                "Tasks: Open only"
            } else {
                "Tasks: All tasks"
            });
        }
        Action::CreateTodoList { display_name } => {
            app.create_todo_list(ui, display_name);
        }
        Action::CreateTodoTask { list_id, title } => {
            app.create_todo_task(ui, list_id, title);
        }
        Action::ToggleTodoCompleted => {
            app.toggle_todo_completed(ui);
        }
        Action::DeleteTodoTask => {
            app.delete_selected_todo_task(ui);
        }
        other => return DispatchOutcome::Unhandled(other),
    }

    DispatchOutcome::Handled(false)
}
