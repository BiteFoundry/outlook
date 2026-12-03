//! Mouse click hit-testing across overlays and main panes.

use chrono::NaiveDate;
use ratatui::layout::{Position, Rect};

use crate::img_preview;
use crate::parser;
use crate::ui::app::{AppState, Focus, OutlookDragPayload, UiState};
use crate::ui::hitmap::{DividerId, HitTarget};
use crate::ui::nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use crate::ui::overlays::html_preview;
use crate::ui::overlays::{Overlay, OverlayOutcome};
use crate::ui::theme::Theme;

use super::super::navigation::activate_nav_row;
use super::super::overlays::{cancel_theme_picker, confirm_theme_picker};
use super::super::{dispatch, dispatch_core, Action};
use super::buttons::handle_button;
use super::scroll_drag::{
    active_detail_area, active_list_area, content_pane_at, handle_scrollbar_click,
};

pub(in crate::ui::action) fn handle_click(
    column: u16,
    row: u16,
    alt_held: bool,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    ui.leader = None;
    ui.item_drag.cancel();
    let pos = Position::new(column, row);
    let hit = ui.hitmap.hit(row, column);

    // 1. Active Modal / Overlay (highest priority; zero click-through)
    if !ui.overlays.is_empty() {
        return handle_overlay_click(column, row, pos, hit, app, ui);
    }

    // 2. Drag-exclusive targets before click tracking / drag selection
    if let Some(HitTarget::PaneDivider(div_id)) = hit {
        ui.drag_selection.clear();
        let initial_w = match div_id {
            DividerId::NavList => ui.nav_area.width.max(16),
            DividerId::ListReader => active_list_area(ui).width.max(20),
        };
        ui.divider_drag.start(div_id, column, initial_w);
        return false;
    }

    if let Some(HitTarget::Scrollbar { id, geom }) = hit {
        ui.drag_selection.clear();
        handle_scrollbar_click(id, geom, row, app, ui);
        return false;
    }

    // 3. Multi-click tracking via 450ms ClickTracker
    let click_kind = ui.clicks.record(pos);
    let double_click = click_kind.is_double() && hit.is_some() && hit == ui.last_click_target;
    ui.last_click_target = hit;

    // 4. Arm mail item drag-and-drop on Mail list rows (unless Alt is held for text selection
    //    or this click is a double-click activating the reader), otherwise arm universal buffer
    //    drag text selection inside readable content panes.
    let armed_item_drag = if !alt_held && !double_click && ui.active_nav_tab == TAB_MAIL {
        if let Some(HitTarget::ListItem(idx)) = hit {
            arm_mail_item_drag(idx, pos, app, ui)
        } else {
            false
        }
    } else {
        false
    };

    if armed_item_drag {
        ui.drag_selection.clear();
    } else if !matches!(hit, Some(HitTarget::Button(_))) {
        if let Some(pane) = content_pane_at(pos, ui) {
            let scroll = ui.pane_scroll_offset(pane);
            ui.drag_selection.on_down_at(pane, pos, scroll);
        } else {
            ui.drag_selection.clear();
        }
    } else {
        ui.drag_selection.clear();
    }

    let Some(target) = hit else {
        let list_area = active_list_area(ui);
        let detail_area = active_detail_area(ui);
        if detail_area.contains(pos) {
            ui.set_focus(Focus::Reader);
        } else if list_area.contains(pos) {
            ui.set_focus(Focus::List);
        } else if ui.nav_area.contains(pos) {
            ui.set_focus(Focus::Nav);
        }
        return false;
    };

    handle_main_hit(target, double_click, app, ui)
}

fn arm_mail_item_drag(idx: usize, pos: Position, app: &AppState, ui: &mut UiState) -> bool {
    let rows = app.visible_mail_rows_cached(ui);
    let Some(row) = rows.get(idx) else {
        return false;
    };
    let Some(msg) = app.mail_messages.get(row.primary_msg_idx) else {
        return false;
    };
    let subject = msg.effective_subject().to_string();
    let source_folder_id = msg
        .folder_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| app.active_folder_id.clone());
    let payload = OutlookDragPayload {
        message_ids: vec![msg.id.clone()],
        label: subject.clone(),
        source_folder_id,
    };
    ui.item_drag.begin_pending(payload, subject, pos);
    true
}

fn handle_overlay_click(
    column: u16,
    row: u16,
    pos: Position,
    hit: Option<HitTarget>,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    ui.drag_selection.clear();

    if matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))) {
        return handle_theme_picker_click(column, row, pos, app, ui);
    }

    if let Some(HitTarget::Scrollbar { id, geom }) = hit {
        handle_scrollbar_click(id, geom, row, app, ui);
        return false;
    }

    let click_kind = ui.clicks.record(pos);
    let double_click = click_kind.is_double() && hit.is_some() && hit == ui.last_click_target;
    ui.last_click_target = hit;

    match hit {
        Some(HitTarget::OverlayBody) => {
            if let Some(body_rect) = ui.hitmap.region_of(HitTarget::OverlayBody) {
                let inner = Rect::new(
                    body_rect.x.saturating_add(1),
                    body_rect.y.saturating_add(1),
                    body_rect.width.saturating_sub(2),
                    body_rect.height.saturating_sub(2),
                );
                if inner.contains(pos) {
                    ui.drag_selection.on_down_at(inner, pos, 0);
                }
            }
            false
        }
        Some(HitTarget::HtmlPreviewBody) => {
            if let Some(body_rect) = ui.hitmap.region_of(HitTarget::HtmlPreviewBody) {
                ui.drag_selection.on_down_at(body_rect, pos, 0);
            }
            let outcome =
                if let Some(Overlay::HtmlPreview(ref mut preview)) = ui.overlays.last_mut() {
                    preview.click_at_screen(column, row)
                } else {
                    OverlayOutcome::Handled
                };
            match outcome {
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
            }
        }
        Some(HitTarget::OverlayItem { index }) => {
            if let Some(Overlay::EventForm(ref mut form)) = ui.overlays.last_mut() {
                if index <= 6 {
                    form.select(index);
                    return false;
                }
            }
            if let Some(Overlay::FilePicker(ref mut picker)) = ui.overlays.last_mut() {
                picker.select(index);
                if double_click {
                    return dispatch(Action::Activate, app, ui);
                }
                return false;
            }
            if let Some(top) = ui.overlays.last_mut() {
                top.select(index);
            }
            dispatch(Action::Activate, app, ui)
        }
        Some(HitTarget::ComposeField(idx)) => {
            if let Some(Overlay::MailCompose(ref mut compose)) = ui.overlays.last_mut() {
                compose.select_field(idx);
                app.sync_compose_contacts_if_needed(compose);
            }
            false
        }
        Some(HitTarget::ComposeContactSuggestion(idx)) => {
            if let Some(Overlay::MailCompose(ref mut compose)) = ui.overlays.last_mut() {
                let suggestions = compose.matching_contacts(&app.contacts);
                if let Some((_, email)) = suggestions.get(idx) {
                    let owned = (*email).to_string();
                    compose.apply_contact_suggestion(&owned);
                }
            }
            false
        }
        Some(HitTarget::Button(btn)) => handle_button(btn, app, ui),
        None => dispatch(Action::CloseOverlay, app, ui),
        _ => false,
    }
}

fn handle_theme_picker_click(
    column: u16,
    row: u16,
    pos: Position,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    let layout = ui.theme_picker_layout.clone();
    if !layout.is_in_modal(column, row) {
        if let Some(Overlay::ThemePicker(picker)) = ui.close_top_overlay() {
            cancel_theme_picker(&picker, app, ui);
        }
        return false;
    }
    if layout.is_in_filter(column, row) {
        if let Some(Overlay::ThemePicker(ref mut picker)) = ui.overlays.last_mut() {
            picker.filter_active = true;
        }
        return false;
    }
    if let Some(idx) = layout.row_at(column, row) {
        let target = HitTarget::OverlayItem { index: idx };
        let click_kind = ui.clicks.record(pos);
        let double_click = click_kind.is_double() && ui.last_click_target == Some(target);
        ui.last_click_target = Some(target);

        let already_selected = matches!(
            ui.overlays.last(),
            Some(Overlay::ThemePicker(picker)) if picker.selected == idx
        );
        if already_selected || double_click {
            if let Some(Overlay::ThemePicker(mut picker)) = ui.close_top_overlay() {
                let _ = picker.select_filtered(idx);
                confirm_theme_picker(&mut picker, app, ui);
            }
        } else if let Some(Overlay::ThemePicker(ref mut picker)) = ui.overlays.last_mut() {
            if let Some(tokens) = picker.select_filtered(idx).map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
        }
    }
    false
}

fn handle_main_hit(
    target: HitTarget,
    double_click: bool,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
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
        HitTarget::ListItem(idx) => handle_list_item_click(idx, double_click, app, ui),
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
        } => handle_attachment_click(thread_pos, attach_index, app, ui),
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

fn handle_list_item_click(
    idx: usize,
    double_click: bool,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    ui.set_focus(Focus::List);
    match ui.active_nav_tab {
        TAB_MAIL => {
            if double_click {
                // The first click selected this message, even if marking it read hid its row.
                return dispatch(Action::Activate, app, ui);
            }
            app.select_mail_row(ui, idx);
        }
        TAB_CALENDAR => {
            let vis = app.visible_calendar_events(ui);
            if let Some(ev) = vis.get(idx) {
                ui.cal_list_scroll.selected_idx = Some(idx);
                app.active_event_id = Some(ev.id.clone());
                ui.cal_detail_scroll.offset = 0;
                if double_click {
                    return dispatch(Action::Activate, app, ui);
                }
            }
        }
        TAB_TASKS => {
            let vis = app.visible_todo_tasks(ui);
            if let Some(task) = vis.get(idx) {
                ui.todo_list_scroll.selected_idx = Some(idx);
                app.active_todo_task_id = Some(task.id.clone());
                ui.todo_detail_scroll.offset = 0;
                if double_click {
                    return dispatch(Action::Activate, app, ui);
                }
            }
        }
        _ => {}
    }
    false
}

fn handle_attachment_click(
    thread_pos: usize,
    attach_index: usize,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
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
