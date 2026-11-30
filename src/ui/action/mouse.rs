//! Mouse scroll, click hit-testing, drag selection, divider/scrollbar drag, hover, button routing,
//! and right-click context menu dispatch.

use bitefoundry_tui_mouse::{
    encode_osc52, encode_osc52_tmux, extract_selection_text, ScrollbarAction, ScrollbarGeom,
};
use chrono::NaiveDate;
use ratatui::layout::{Position, Rect};

use crate::config::DensityMode;
use crate::img_preview;
use crate::models::EventRsvpAction;
use crate::parser;
use crate::ui::app::{AppState, Focus, NarrowPane, UiState};
use crate::ui::hitmap::{ButtonId, ButtonId as Button, DividerId, HitTarget, ScrollbarId};
use crate::ui::nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use crate::ui::overlays::context_menu::ContextTarget;
use crate::ui::overlays::html_preview;
use crate::ui::overlays::{Overlay, OverlayKind, OverlayOutcome};
use crate::ui::theme::Theme;

use super::navigation::{activate_nav_row, move_selection, scroll_reader};
use super::overlays::{cancel_theme_picker, confirm_theme_picker};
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
        Action::MouseDrag { column, row } => {
            let _ = handle_drag(column, row, app, ui);
            DispatchOutcome::Handled(false)
        }
        Action::MouseUp { column, row } => {
            let _ = handle_up(column, row, ui);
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

pub(super) fn toggle_mouse_capture(ui: &mut UiState) {
    let enabled = ui.hover.toggle_capture();
    ui.drag_selection.clear();
    ui.divider_drag.cancel();
    ui.scrollbar_drag.cancel();
    ui.last_frame_buf = None;
    ui.theme_picker_hover = None;
    ui.mouse_capture_sync_needed = true;
    ui.info(if enabled {
        "Mouse capture: ON (Alt+M to toggle)"
    } else {
        "Mouse capture: OFF — native terminal selection active (Alt+M to re-enable)"
    });
}

/// Coalesced pointer hover handler. Returns `true` when hover visually changed and needs redraw.
pub fn handle_mouse_move(column: u16, row: u16, ui: &mut UiState) -> bool {
    let prev_pos = ui.hover.pos;
    if !ui.hover.set_coords(column, row) {
        return false;
    }

    if matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))) {
        let next = ui.theme_picker_layout.row_at(column, row);
        let changed = next != ui.theme_picker_hover;
        ui.theme_picker_hover = next;
        return changed;
    }

    let prev_hit = prev_pos.and_then(|p| ui.hitmap.hit(p.y, p.x));
    let next_hit = ui.hitmap.hit(row, column);
    let is_hover_reactive = |h: Option<HitTarget>| match h {
        Some(HitTarget::PaneDivider(_) | HitTarget::Scrollbar { .. }) => true,
        Some(HitTarget::Button(_))
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) =>
        {
            true
        }
        _ => false,
    };
    is_hover_reactive(prev_hit) || is_hover_reactive(next_hit)
}

pub(super) fn handle_drag(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    // 1. Active pane divider drag
    if let Some(div_id) = ui.divider_drag.active_id() {
        match div_id {
            DividerId::NavList => {
                let max_w = (ui.term_width / 3).max(16);
                if let Some(new_w) = ui.divider_drag.update(column, 16, max_w) {
                    ui.nav_width_override = Some(new_w);
                    return true;
                }
            }
            DividerId::ListReader => {
                let nav_used = if ui.show_nav_rail {
                    ui.nav_area.width.saturating_add(1)
                } else {
                    0
                };
                let max_w = ui.term_width.saturating_sub(nav_used + 26).max(20);
                if let Some(new_w) = ui.divider_drag.update(column, 20, max_w) {
                    ui.list_width_override = Some(new_w);
                    return true;
                }
            }
        }
        return false;
    }

    // 2. Active scrollbar thumb drag
    if let Some(scroll_id) = ui.scrollbar_drag.active_id() {
        if let Some(new_offset) = ui.scrollbar_drag.update(row) {
            apply_scrollbar_offset(scroll_id, new_offset, app, ui);
            return true;
        }
        return false;
    }

    // 3. Universal buffer drag text selection
    ui.drag_selection.on_drag(Position::new(column, row))
}

pub(super) fn handle_up(column: u16, row: u16, ui: &mut UiState) -> bool {
    // 1. Complete pane divider drag
    if let Some(div_id) = ui.divider_drag.active_id() {
        if let Some(final_w) = ui.divider_drag.end() {
            match div_id {
                DividerId::NavList => ui.nav_width_override = Some(final_w),
                DividerId::ListReader => ui.list_width_override = Some(final_w),
            }
            return true;
        }
    }

    // 2. Complete scrollbar thumb drag
    if ui.scrollbar_drag.end().is_some() {
        return true;
    }

    // 3. Complete universal drag text selection -> clipboard + OSC 52 + toast
    if let Some((pane, anchor, cursor)) = ui.drag_selection.on_up(Position::new(column, row)) {
        if let Some(buf) = ui.last_frame_buf.as_ref() {
            let text = extract_selection_text(buf, pane, anchor, cursor);
            if !text.is_empty() {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(text.clone());
                }
                let seq = if std::env::var_os("TMUX").is_some() {
                    encode_osc52_tmux(&text)
                } else {
                    encode_osc52(&text)
                };
                ui.osc52_pending = Some(seq);
                let chars = text.chars().count();
                ui.info(format!("Copied selection ({chars} chars)"));
            }
        }
        ui.last_frame_buf = None;
        return true;
    }

    ui.last_frame_buf = None;
    false
}

fn active_list_area(ui: &UiState) -> Rect {
    match ui.active_nav_tab {
        TAB_CALENDAR => ui.cal_list_scroll.area,
        TAB_TASKS => ui.todo_list_scroll.area,
        _ => ui.mail_list_scroll.area,
    }
}

fn active_detail_area(ui: &UiState) -> Rect {
    match ui.active_nav_tab {
        TAB_CALENDAR => ui.cal_detail_scroll.area,
        TAB_TASKS => ui.todo_detail_scroll.area,
        _ => ui.mail_read_scroll.area,
    }
}

fn content_pane_at(pos: Position, ui: &UiState) -> Option<Rect> {
    let detail = active_detail_area(ui);
    if detail.contains(pos) {
        return Some(detail);
    }
    let list = active_list_area(ui);
    if list.contains(pos) {
        return Some(list);
    }
    if ui.nav_area.contains(pos) {
        return Some(ui.nav_area);
    }
    None
}

fn apply_scrollbar_offset(
    id: ScrollbarId,
    new_offset: usize,
    app: &mut AppState,
    ui: &mut UiState,
) {
    match id {
        ScrollbarId::MailList => {
            let row_h = if ui.density == DensityMode::Cozy {
                2
            } else {
                1
            };
            let vis_rows = (usize::from(ui.mail_list_scroll.area.height) / row_h).max(1);
            let max_off = ui.mail_list_scroll.total_lines.saturating_sub(vis_rows);
            let off = new_offset.min(max_off);
            ui.mail_list_scroll.offset = off;
            let sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
            if sel < off || sel >= off + vis_rows {
                app.select_mail_row(ui, off);
                ui.mail_list_scroll.offset = off;
            }
        }
        ScrollbarId::MailReader => {
            let max_off = ui
                .mail_read_scroll
                .total_lines
                .saturating_sub(usize::from(ui.mail_read_scroll.area.height));
            ui.mail_read_scroll.offset = new_offset.min(max_off);
        }
        ScrollbarId::CalendarList => {
            let max_off = ui
                .cal_list_scroll
                .total_lines
                .saturating_sub(usize::from(ui.cal_list_scroll.area.height));
            ui.cal_list_scroll.offset = new_offset.min(max_off);
        }
        ScrollbarId::CalendarDetail => {
            let max_off = ui
                .cal_detail_scroll
                .total_lines
                .saturating_sub(usize::from(ui.cal_detail_scroll.area.height));
            ui.cal_detail_scroll.offset = new_offset.min(max_off);
        }
        ScrollbarId::TodoList => {
            let vis_rows = usize::from(ui.todo_list_scroll.area.height).max(1);
            let max_off = ui.todo_list_scroll.total_lines.saturating_sub(vis_rows);
            let off = new_offset.min(max_off);
            ui.todo_list_scroll.offset = off;
            let sel = ui.todo_list_scroll.selected_idx.unwrap_or(0);
            if sel < off || sel >= off + vis_rows {
                let vis = app.visible_todo_tasks(ui);
                if let Some(task) = vis.get(off) {
                    ui.todo_list_scroll.selected_idx = Some(off);
                    app.active_todo_task_id = Some(task.id.clone());
                    ui.todo_detail_scroll.offset = 0;
                }
            }
        }
        ScrollbarId::TodoDetail => {
            let max_off = ui
                .todo_detail_scroll
                .total_lines
                .saturating_sub(usize::from(ui.todo_detail_scroll.area.height));
            ui.todo_detail_scroll.offset = new_offset.min(max_off);
        }
        ScrollbarId::ImagePreview => {
            if let Some(Overlay::ImagePreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.scroll_y = new_offset.min(usize::from(u16::MAX)) as u16;
            }
        }
    }
}

fn handle_scrollbar_click(
    id: ScrollbarId,
    geom: ScrollbarGeom,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) {
    match geom.click_action(row) {
        ScrollbarAction::ThumbGrab { grab_offset } => {
            ui.scrollbar_drag.start(id, geom, grab_offset);
        }
        ScrollbarAction::PageUp => {
            let next = geom.scroll_offset.saturating_sub(geom.page_step());
            apply_scrollbar_offset(id, next, app, ui);
        }
        ScrollbarAction::PageDown => {
            let next = geom
                .scroll_offset
                .saturating_add(geom.page_step())
                .min(geom.max_scroll());
            apply_scrollbar_offset(id, next, app, ui);
        }
        ScrollbarAction::JumpTo(offset) => {
            apply_scrollbar_offset(id, offset, app, ui);
        }
    }
}

pub(super) fn handle_click(column: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    ui.leader = None;
    let pos = Position::new(column, row);
    let hit = ui.hitmap.hit(row, column);

    // 1. Active Modal / Overlay (highest priority; zero click-through)
    if !ui.overlays.is_empty() {
        ui.drag_selection.clear();

        if matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))) {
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
            return false;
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
                        ui.drag_selection.on_down(inner, pos);
                    }
                }
                return false;
            }
            Some(HitTarget::HtmlPreviewBody) => {
                if let Some(body_rect) = ui.hitmap.region_of(HitTarget::HtmlPreviewBody) {
                    ui.drag_selection.on_down(body_rect, pos);
                }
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

    // 4. Arm universal buffer drag text selection when pressing inside a readable content pane
    //    (requires >= 2 cell drag to activate, so clicks & double-clicks are unaffected).
    if !matches!(hit, Some(HitTarget::Button(_))) {
        if let Some(pane) = content_pane_at(pos, ui) {
            ui.drag_selection.on_down(pane, pos);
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
