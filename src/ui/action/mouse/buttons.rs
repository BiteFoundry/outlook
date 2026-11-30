//! Toolbar/overlay button routing and right-click context menu dispatch.

use crate::models::EventRsvpAction;
use crate::ui::app::{AppState, Focus, NarrowPane, UiState};
use crate::ui::hitmap::{ButtonId, ButtonId as Button, HitTarget};
use crate::ui::nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use crate::ui::overlays::context_menu::ContextTarget;
use crate::ui::overlays::{Overlay, OverlayKind};

use super::super::{dispatch, dispatch_core, Action};

pub(super) fn handle_button(btn: ButtonId, app: &mut AppState, ui: &mut UiState) -> bool {
    match btn {
        ButtonId::Search => dispatch(Action::OpenSearch, app, ui),
        ButtonId::CommandPalette => {
            dispatch(Action::OpenOverlay(OverlayKind::CommandPalette), app, ui)
        }
        ButtonId::DensityToggle => dispatch(Action::ToggleDensity, app, ui),
        ButtonId::Help => dispatch(Action::OpenOverlay(OverlayKind::Help), app, ui),
        ButtonId::FilterToggle => {
            if ui.active_nav_tab == TAB_MAIL {
                dispatch(Action::ToggleUnreadFilter, app, ui)
            } else {
                false
            }
        }
        ButtonId::CalendarToday => dispatch(Action::SelectCalendarToday, app, ui),
        ButtonId::TodoFilterToggle => dispatch(Action::ToggleTodoHideCompleted, app, ui),
        ButtonId::FocusedToggle => dispatch(Action::ToggleFocusedOnly, app, ui),
        ButtonId::ThreadGroupToggle => dispatch(Action::ToggleGroupThreads, app, ui),
        ButtonId::Settings => dispatch(Action::OpenOverlay(OverlayKind::Settings), app, ui),
        ButtonId::Refresh => dispatch(Action::RefreshAll, app, ui),
        ButtonId::NewMail => dispatch(Action::OpenMailCompose, app, ui),
        ButtonId::MailReply => dispatch(Action::MailReply { reply_all: false }, app, ui),
        ButtonId::MailReplyAll => dispatch(Action::MailReply { reply_all: true }, app, ui),
        ButtonId::MailForward => dispatch(Action::MailForward, app, ui),
        ButtonId::MailToggleRead => dispatch(Action::MailToggleRead, app, ui),
        ButtonId::MailToggleFlag => dispatch(Action::MailToggleFlag, app, ui),
        ButtonId::MailArchive => dispatch(Action::MailArchive, app, ui),
        ButtonId::MailDelete => dispatch(Action::DeleteItem, app, ui),
        ButtonId::MailMove => dispatch(Action::OpenFolderPicker, app, ui),
        ButtonId::Attachments => dispatch(Action::OpenOverlay(OverlayKind::Attachments), app, ui),
        ButtonId::ImagePreview => dispatch(Action::OpenImagePreview, app, ui),
        ButtonId::HtmlPreview => dispatch(Action::OpenHtmlPreview, app, ui),
        ButtonId::HtmlToggleRaw => {
            if let Some(Overlay::HtmlPreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.session.toggle_raw_mode();
                preview.session.scroll_y = 0;
            }
            false
        }
        ButtonId::HtmlOpenBrowser => dispatch(Action::ServeHtmlPreview, app, ui),
        ButtonId::ExpandQuoted => dispatch(Action::ToggleQuotedHistory, app, ui),
        ButtonId::NewEvent => dispatch(Action::OpenEventForm, app, ui),
        ButtonId::JoinMeeting => dispatch(Action::OpenActiveLink, app, ui),
        ButtonId::RsvpAccept => dispatch(Action::CalendarRsvp(EventRsvpAction::Accept), app, ui),
        ButtonId::RsvpTentative => dispatch(
            Action::CalendarRsvp(EventRsvpAction::TentativelyAccept),
            app,
            ui,
        ),
        ButtonId::RsvpDecline => dispatch(Action::CalendarRsvp(EventRsvpAction::Decline), app, ui),
        ButtonId::DeleteEvent => dispatch(Action::DeleteCalendarEvent, app, ui),
        ButtonId::NewTodoList => dispatch(Action::OpenNewTodoList, app, ui),
        ButtonId::NewTodoTask => dispatch(Action::OpenNewTodoTask, app, ui),
        ButtonId::DeleteTodoTask => dispatch(Action::DeleteTodoTask, app, ui),
        ButtonId::NarrowFolders => dispatch(Action::SelectNarrowPane(NarrowPane::Folders), app, ui),
        ButtonId::NarrowList => dispatch(Action::SelectNarrowPane(NarrowPane::List), app, ui),
        ButtonId::NarrowRead => dispatch(Action::SelectNarrowPane(NarrowPane::Read), app, ui),
        Button::ComposeSend => dispatch(Action::OverlaySubmit, app, ui),
        Button::ComposeAttach => dispatch(Action::OpenAttachPicker, app, ui),
        Button::ComposeSaveDraft => dispatch(Action::SaveDraft, app, ui),
        Button::ComposeCancel => dispatch(Action::CloseOverlay, app, ui),
        ButtonId::EventFormSubmit => {
            if let Some(Overlay::EventForm(ref mut form)) = ui.overlays.last_mut() {
                form.field = 7;
                form.button_idx = 0;
            }
            dispatch(Action::OverlaySubmit, app, ui)
        }
        ButtonId::EventFormCancel => {
            if let Some(Overlay::EventForm(ref mut form)) = ui.overlays.last_mut() {
                form.field = 7;
                form.button_idx = 1;
            }
            dispatch(Action::CloseOverlay, app, ui)
        }
        ButtonId::ImgPrev => {
            if let Some(Overlay::ImagePreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.prev_image();
                return dispatch_core(Action::LoadPreviewImage, app, ui);
            }
            false
        }
        ButtonId::ImgNext => {
            if let Some(Overlay::ImagePreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.next_image();
                return dispatch_core(Action::LoadPreviewImage, app, ui);
            }
            false
        }
        ButtonId::ImgZoomOut => {
            if let Some(Overlay::ImagePreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.zoom_out();
                return dispatch_core(Action::LoadPreviewImage, app, ui);
            }
            false
        }
        ButtonId::ImgZoomIn => {
            if let Some(Overlay::ImagePreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.zoom_in();
                return dispatch_core(Action::LoadPreviewImage, app, ui);
            }
            false
        }
        ButtonId::ImgZoomFit => {
            if let Some(Overlay::ImagePreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.reset_zoom();
                return dispatch_core(Action::LoadPreviewImage, app, ui);
            }
            false
        }
        ButtonId::ImgProtocol => dispatch(Action::CycleImageProtocol, app, ui),
        ButtonId::ConfirmOk => dispatch(Action::Input('Y'), app, ui),
        ButtonId::ConfirmCancel => dispatch(Action::CloseOverlay, app, ui),
        ButtonId::ZoomToggle => dispatch(Action::ToggleZoom, app, ui),
    }
}

pub(in crate::ui::action) fn open_context_menu_at(
    column: u16,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) {
    let target = match ui.hitmap.hit(row, column) {
        Some(HitTarget::ListItem(idx)) => match ui.active_nav_tab {
            TAB_CALENDAR => {
                let vis = app.visible_calendar_events(ui);
                if let Some(ev) = vis.get(idx) {
                    ui.set_focus(Focus::List);
                    ui.cal_list_scroll.selected_idx = Some(idx);
                    app.active_event_id = Some(ev.id.clone());
                    ui.cal_detail_scroll.offset = 0;
                    ContextTarget::CalendarEvent(idx)
                } else {
                    ContextTarget::Global
                }
            }
            TAB_TASKS => {
                let vis = app.visible_todo_tasks(ui);
                if let Some(task) = vis.get(idx) {
                    ui.set_focus(Focus::List);
                    ui.todo_list_scroll.selected_idx = Some(idx);
                    app.active_todo_task_id = Some(task.id.clone());
                    ui.todo_detail_scroll.offset = 0;
                    ContextTarget::TodoTask(idx)
                } else {
                    ContextTarget::Global
                }
            }
            _ => {
                let rows = app.visible_mail_rows_cached(ui);
                if idx < rows.len() {
                    ui.set_focus(Focus::List);
                    app.select_mail_row(ui, idx);
                    ContextTarget::MailItem(idx)
                } else {
                    ContextTarget::Global
                }
            }
        },
        Some(HitTarget::TodoCheckbox(idx)) => {
            let vis = app.visible_todo_tasks(ui);
            if let Some(task) = vis.get(idx) {
                ui.set_focus(Focus::List);
                ui.todo_list_scroll.selected_idx = Some(idx);
                app.active_todo_task_id = Some(task.id.clone());
                ui.todo_detail_scroll.offset = 0;
                ContextTarget::TodoTask(idx)
            } else {
                ContextTarget::Global
            }
        }
        _ => ContextTarget::Global,
    };
    let menu = app.build_context_menu(target, (column, row));
    ui.close_overlays_of(OverlayKind::ContextMenu);
    ui.push_overlay(Overlay::context_menu(menu));
}
