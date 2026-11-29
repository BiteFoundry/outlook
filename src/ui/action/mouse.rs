//! Mouse scroll, click hit-testing, button routing, and right-click context menu dispatch.

use std::time::{Duration, Instant};

use chrono::NaiveDate;

use crate::img_preview;
use crate::models::EventRsvpAction;
use crate::parser;
use crate::ui::app::{AppState, Focus, NarrowPane, UiState};
use crate::ui::hitmap::{ButtonId, ButtonId as Button, HitTarget};
use crate::ui::nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use crate::ui::overlays::context_menu::ContextTarget;
use crate::ui::overlays::html_preview;
use crate::ui::overlays::{Overlay, OverlayKind, OverlayOutcome};

use super::navigation::{activate_nav_row, move_selection, scroll_reader};
use super::{dispatch, dispatch_core, Action, DispatchOutcome};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> DispatchOutcome {
    match action {
        Action::MouseScroll { delta, column, row } => {
            handle_mouse_scroll(app, ui, delta, column, row);
            DispatchOutcome::Handled(false)
        }
        Action::OpenContextMenuAt { column, row } => {
            if ui.overlays.is_empty() {
                open_context_menu_at(column, row, app, ui);
            }
            DispatchOutcome::Handled(false)
        }
        Action::Click { column, row } => {
            DispatchOutcome::Handled(handle_click(column, row, app, ui))
        }
        other => DispatchOutcome::Unhandled(other),
    }
}

pub(super) fn handle_mouse_scroll(
    app: &mut AppState,
    ui: &mut UiState,
    delta: i32,
    column: u16,
    row: u16,
) {
    if !ui.overlays.is_empty() {
        return;
    }
    let pos = ratatui::layout::Position::new(column, row);
    if ui.nav_area.contains(pos) {
        let step = if delta < 0 { -1 } else { 1 };
        let prev_focus = ui.focus;
        ui.focus = Focus::Nav;
        move_selection(app, ui, step);
        ui.focus = prev_focus;
        return;
    }
    let list_area = match ui.active_nav_tab {
        TAB_CALENDAR => ui.cal_list_scroll.area,
        TAB_TASKS => ui.todo_list_scroll.area,
        _ => ui.mail_list_scroll.area,
    };
    if list_area.contains(pos) {
        let step = if delta < 0 { -1 } else { 1 };
        let prev_focus = ui.focus;
        ui.focus = Focus::List;
        move_selection(app, ui, step);
        ui.focus = prev_focus;
        return;
    }
    let detail_area = match ui.active_nav_tab {
        TAB_CALENDAR => ui.cal_detail_scroll.area,
        TAB_TASKS => ui.todo_detail_scroll.area,
        _ => ui.mail_read_scroll.area,
    };
    if detail_area.contains(pos) {
        scroll_reader(ui, delta as isize);
    }
}

pub(super) fn handle_click(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    let hit = ui.hitmap.hit(row, column);
    let now = Instant::now();
    let double_click = match (hit, ui.last_click) {
        (Some(target), Some((prev_t, prev_c, prev_r, prev_target))) => {
            now.duration_since(prev_t) <= Duration::from_millis(450)
                && prev_c.abs_diff(column) <= 1
                && prev_r == row
                && prev_target == target
        }
        _ => false,
    };
    ui.last_click = hit.map(|target| (now, column, row, target));

    if !ui.overlays.is_empty() {
        match hit {
            Some(HitTarget::OverlayBody) => return false,
            Some(HitTarget::HtmlPreviewBody) => {
                let outcome =
                    if let Some(Overlay::HtmlPreview(ref mut preview)) = ui.overlays.last_mut() {
                        preview.click_at_screen(column, row)
                    } else {
                        OverlayOutcome::Handled
                    };
                return match outcome {
                    OverlayOutcome::Dispatch(next) => dispatch_core(next, app, ui),
                    OverlayOutcome::Close => {
                        let _ = ui.close_top_overlay();
                        false
                    }
                    OverlayOutcome::CloseAndDispatch(next) => {
                        let _ = ui.close_top_overlay();
                        dispatch_core(next, app, ui)
                    }
                    OverlayOutcome::Handled | OverlayOutcome::NotHandled => false,
                };
            }
            Some(HitTarget::OverlayItem { index }) => {
                if let Some(Overlay::EventForm(ref mut form)) = ui.overlays.last_mut() {
                    if index <= 6 {
                        form.select(index);
                        return false;
                    }
                }
                if let Some(top) = ui.overlays.last_mut() {
                    top.select(index);
                }
                return dispatch(Action::Activate, app, ui);
            }
            Some(HitTarget::ComposeField(idx)) => {
                if let Some(Overlay::MailCompose(ref mut compose)) = ui.overlays.last_mut() {
                    compose.select_field(idx);
                    app.sync_compose_contacts_if_needed(compose);
                }
                return false;
            }
            Some(HitTarget::ComposeContactSuggestion(idx)) => {
                if let Some(Overlay::MailCompose(ref mut compose)) = ui.overlays.last_mut() {
                    let suggestions = compose.matching_contacts(&app.contacts);
                    if let Some((_, email)) = suggestions.get(idx) {
                        let owned = (*email).to_string();
                        compose.apply_contact_suggestion(&owned);
                    }
                }
                return false;
            }
            Some(HitTarget::Button(btn)) => return handle_button(btn, app, ui),
            None => {
                return dispatch(Action::CloseOverlay, app, ui);
            }
            _ => return false,
        }
    }

    let Some(target) = hit else {
        let pos = ratatui::layout::Position::new(column, row);
        let list_area = match ui.active_nav_tab {
            TAB_CALENDAR => ui.cal_list_scroll.area,
            TAB_TASKS => ui.todo_list_scroll.area,
            _ => ui.mail_list_scroll.area,
        };
        let detail_area = match ui.active_nav_tab {
            TAB_CALENDAR => ui.cal_detail_scroll.area,
            TAB_TASKS => ui.todo_detail_scroll.area,
            _ => ui.mail_read_scroll.area,
        };
        if detail_area.contains(pos) {
            ui.set_focus(Focus::Reader);
        } else if list_area.contains(pos) {
            ui.set_focus(Focus::List);
        } else if ui.nav_area.contains(pos) {
            ui.set_focus(Focus::Nav);
        }
        return false;
    };

    match target {
        HitTarget::Pane(focus) => {
            ui.set_focus(focus);
            false
        }
        HitTarget::NavTab(idx) => dispatch(Action::SelectNavTab(idx), app, ui),
        HitTarget::NavRow(idx) => {
            ui.set_focus(Focus::Nav);
            activate_nav_row(app, ui, idx);
            false
        }
        HitTarget::MiniCalDay { year, month, day } => {
            if let Some(d) = NaiveDate::from_ymd_opt(year, month, day) {
                return dispatch(Action::SelectCalendarDate(d), app, ui);
            }
            false
        }
        HitTarget::ListItem(idx) => {
            ui.set_focus(Focus::List);
            match ui.active_nav_tab {
                TAB_MAIL => {
                    app.select_mail_row(ui, idx);
                    if double_click {
                        return dispatch(Action::Activate, app, ui);
                    }
                }
                TAB_CALENDAR => {
                    let vis = app.visible_calendar_events(ui);
                    if let Some(ev) = vis.get(idx) {
                        ui.cal_list_scroll.selected_idx = Some(idx);
                        app.active_event_id = Some(ev.id.clone());
                        ui.cal_detail_scroll.offset = 0;
                    }
                }
                TAB_TASKS => {
                    let vis = app.visible_todo_tasks(ui);
                    if let Some(task) = vis.get(idx) {
                        ui.todo_list_scroll.selected_idx = Some(idx);
                        app.active_todo_task_id = Some(task.id.clone());
                        ui.todo_detail_scroll.offset = 0;
                    }
                }
                _ => {}
            }
            false
        }
        HitTarget::TodoCheckbox(idx) => {
            ui.set_focus(Focus::List);
            let vis = app.visible_todo_tasks(ui);
            if let Some(task) = vis.get(idx) {
                ui.todo_list_scroll.selected_idx = Some(idx);
                app.active_todo_task_id = Some(task.id.clone());
                app.toggle_todo_completed(ui);
            }
            false
        }
        HitTarget::ThreadItem(thread_pos) => {
            ui.set_focus(Focus::Reader);
            let toggle_id = app.active_mail().and_then(|selected| {
                let cid = selected.conversation_id.as_deref()?;
                let mut msgs: Vec<_> = app
                    .mail_messages
                    .iter()
                    .filter(|m| m.conversation_id.as_deref() == Some(cid))
                    .collect();
                msgs.sort_by(|a, b| a.received_at.cmp(&b.received_at));
                msgs.get(thread_pos).map(|m| m.id.clone())
            });
            if let Some(id) = toggle_id {
                let expanded = if app.expanded_thread_ids.remove(&id) {
                    false
                } else {
                    app.expanded_thread_ids.insert(id);
                    true
                };
                app.bump_mail_gen();
                app.sync_displayed_mail_details(ui.group_threads, expanded);
            }
            false
        }
        HitTarget::Attachment {
            thread_pos,
            attach_index,
        } => {
            let target_msg = resolve_thread_msg(app, ui, thread_pos);
            if let Some(msg) = target_msg {
                let eff = parser::effective_mail_attachments(&msg);
                if let Some(att) = eff.get(attach_index) {
                    if html_preview::is_markup_mime_or_name(&att.content_type, Some(&att.name)) {
                        return dispatch(
                            Action::OpenMailHtmlAttachment {
                                msg_id: msg.id,
                                attach_index,
                            },
                            app,
                            ui,
                        );
                    }
                    if img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name)) {
                        return dispatch(
                            Action::OpenMailImagePreview {
                                msg_id: msg.id,
                                attach_index: Some(attach_index),
                            },
                            app,
                            ui,
                        );
                    }
                    return dispatch(
                        Action::DownloadMailAttachment {
                            msg_id: msg.id,
                            attach_index,
                        },
                        app,
                        ui,
                    );
                }
            }
            false
        }
        HitTarget::QuotedToggle(thread_pos) => {
            if let Some(msg) = resolve_thread_msg(app, ui, thread_pos) {
                if !app.expanded_quoted_ids.remove(&msg.id) {
                    app.expanded_quoted_ids.insert(msg.id);
                }
                app.bump_mail_gen();
            }
            false
        }
        HitTarget::MeetingRsvp(rsvp) => dispatch(Action::CalendarRsvp(rsvp), app, ui),
        HitTarget::JoinMeetingUrl | HitTarget::WebLinkUrl => {
            dispatch(Action::OpenActiveLink, app, ui)
        }
        HitTarget::LoadOlderMail => dispatch(Action::LoadOlderMail, app, ui),
        HitTarget::Button(btn) => handle_button(btn, app, ui),
        _ => false,
    }
}

fn resolve_thread_msg(
    app: &AppState,
    ui: &UiState,
    thread_pos: usize,
) -> Option<crate::models::MailMessage> {
    let selected = app.active_mail()?;
    if ui.group_threads {
        if let Some(cid) = selected
            .conversation_id
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            let mut list: Vec<_> = app
                .mail_messages
                .iter()
                .filter(|m| m.conversation_id.as_deref() == Some(cid))
                .cloned()
                .collect();
            list.sort_by(|a, b| a.received_at.cmp(&b.received_at));
            if let Some(found) = list.get(thread_pos) {
                return Some(
                    app.mail_detail(&found.id)
                        .cloned()
                        .unwrap_or_else(|| found.clone()),
                );
            }
        }
    }
    Some(selected.clone())
}

fn handle_button(btn: ButtonId, app: &mut AppState, ui: &mut UiState) -> bool {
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
        ButtonId::ConfirmOk => dispatch(Action::Activate, app, ui),
        ButtonId::ConfirmCancel => dispatch(Action::CloseOverlay, app, ui),
    }
}

pub(super) fn open_context_menu_at(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) {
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
