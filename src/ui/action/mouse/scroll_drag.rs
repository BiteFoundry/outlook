//! Mouse scroll, hover tracking, pane divider drag, scrollbar drag, and text selection drag.

use bitefoundry_tui_mouse::{DragDropOutcome, DragStep, DropFeedback, DropPosition, ScrollbarGeom};
use ratatui::layout::{Position, Rect};

use crate::config::DensityMode;
use crate::ui::app::{AppState, Focus, OutlookDropTarget, UiState};
use crate::ui::hitmap::{DividerId, HitTarget, ScrollbarId};
use crate::ui::nav_pane::{build_nav_rows_cached, NavRow, TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use crate::ui::overlays::Overlay;

use super::super::navigation::{move_selection, scroll_reader};
use super::super::{dispatch, Action};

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
    let list_area = active_list_area(ui);
    if list_area.contains(pos) {
        let step = if delta < 0 { -1 } else { 1 };
        let prev_focus = ui.focus;
        ui.focus = Focus::List;
        move_selection(app, ui, step);
        ui.focus = prev_focus;
        return;
    }
    let detail_area = active_detail_area(ui);
    if detail_area.contains(pos) || ui.masthead.rect.contains(pos) {
        scroll_reader(ui, delta as isize);
    }
}

pub(in crate::ui::action) fn toggle_mouse_capture(ui: &mut UiState) {
    let enabled = ui.hover.toggle_capture();
    ui.drag_selection.clear();
    ui.divider_drag.cancel();
    ui.scrollbar_drag.cancel();
    ui.item_drag.cancel();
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
    (is_hover_reactive(prev_hit) || is_hover_reactive(next_hit)) && prev_hit != next_hit
}

pub(in crate::ui::action) fn handle_drag(
    column: u16,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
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

    // 3. Item drag-and-drop (Mail list item -> sidebar mail folder)
    if ui.item_drag.is_engaged() {
        let pos = Position::new(column, row);
        return match ui.item_drag.on_drag(pos) {
            step @ (DragStep::Activated | DragStep::Moved) => {
                if step == DragStep::Activated {
                    ui.clicks.reset();
                    ui.last_click_target = None;
                }
                let feedback = resolve_mail_drop_feedback(column, row, app, ui);
                ui.item_drag.set_feedback(feedback);
                true
            }
            DragStep::StillPending | DragStep::NotEngaged => false,
        };
    }

    // 4. Universal buffer drag text selection; dragging past the reader's top/bottom edge
    //    auto-scrolls it so offscreen lines join the scroll-aware selection.
    let pos = Position::new(column, row);
    let active = ui.drag_selection.on_drag_at(pos, ui.selection_scroll());
    let delta = ui.drag_selection.edge_scroll_delta(row);
    if delta != 0 && ui.drag_selection.pane() == Some(active_detail_area(ui)) {
        scroll_reader(ui, delta);
        return ui.drag_selection.on_drag_at(pos, ui.selection_scroll());
    }
    active
}

pub(in crate::ui::action) fn handle_up(
    column: u16,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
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

    // 3. Complete item drag-and-drop (Mail list item -> sidebar mail folder)
    if ui.item_drag.is_engaged() {
        let pos = Position::new(column, row);
        if ui.item_drag.is_active() {
            let feedback = resolve_mail_drop_feedback(column, row, app, ui);
            ui.item_drag.set_feedback(feedback);
        }
        let outcome = ui.item_drag.on_up(pos);
        if let DragDropOutcome::Dropped {
            payload,
            target: DropPosition::Into(target),
        } = outcome
        {
            let _ = dispatch(
                Action::MoveMailToFolder {
                    message_ids: payload.message_ids,
                    destination_folder_id: target.folder_id,
                    destination_name: target.folder_name,
                },
                app,
                ui,
            );
        }
        return true;
    }

    // 4. Commit the drag selection; it stays highlighted (no auto-copy) until `Ctrl+C`/`y`
    //    copies it or `Esc`, a click, or navigation clears it.
    let scroll = ui.selection_scroll();
    ui.drag_selection
        .on_up_at(Position::new(column, row), scroll)
}

fn resolve_mail_drop_feedback(
    column: u16,
    row: u16,
    app: &AppState,
    ui: &UiState,
) -> Option<DropFeedback<OutlookDropTarget>> {
    if ui.active_nav_tab != TAB_MAIL || !ui.overlays.is_empty() {
        return None;
    }
    let payload = ui.item_drag.active_payload()?;
    let Some(HitTarget::NavRow(nav_idx)) = ui.hitmap.hit(row, column) else {
        return None;
    };
    let rows = build_nav_rows_cached(app, ui);
    let NavRow::MailFolder {
        folder_id,
        display_name,
        is_virtual,
        ..
    } = rows.get(nav_idx)?
    else {
        return None;
    };
    let target_rect = ui.hitmap.region_of(HitTarget::NavRow(nav_idx))?;
    let target = OutlookDropTarget {
        folder_id: folder_id.clone(),
        folder_name: display_name.clone(),
    };
    if *is_virtual {
        Some(DropFeedback::invalid(
            DropPosition::Into(target),
            target_rect,
            "Virtual folder",
        ))
    } else if folder_id.eq_ignore_ascii_case(&payload.source_folder_id) {
        Some(DropFeedback::invalid(
            DropPosition::Into(target),
            target_rect,
            "Already in folder",
        ))
    } else {
        Some(DropFeedback::valid(
            DropPosition::Into(target),
            target_rect,
            display_name.clone(),
        ))
    }
}

pub(super) fn active_list_area(ui: &UiState) -> Rect {
    match ui.active_nav_tab {
        TAB_CALENDAR => ui.cal_list_scroll.area,
        TAB_TASKS => ui.todo_list_scroll.area,
        _ => ui.mail_list_scroll.area,
    }
}

pub(super) fn active_detail_area(ui: &UiState) -> Rect {
    match ui.active_nav_tab {
        TAB_CALENDAR => ui.cal_detail_scroll.area,
        TAB_TASKS => ui.todo_detail_scroll.area,
        _ => ui.mail_read_scroll.area,
    }
}

pub(super) fn content_pane_at(pos: Position, ui: &UiState) -> Option<Rect> {
    // The fixed masthead is its own pane at scroll offset 0, apart from the scrolled body.
    if ui.masthead.rect.contains(pos) {
        return Some(ui.masthead.rect);
    }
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
        ScrollbarId::HtmlPreview => {
            if let Some(Overlay::HtmlPreview(preview)) = ui.overlays.last_mut() {
                preview.set_scroll_y(u16::try_from(new_offset).unwrap_or(u16::MAX));
            }
        }
        ScrollbarId::ImagePreview => {
            if let Some(Overlay::ImagePreview(ref mut preview)) = ui.overlays.last_mut() {
                preview.scroll_y = new_offset.min(usize::from(u16::MAX)) as u16;
            }
        }
    }
}

pub(super) fn handle_scrollbar_click(
    id: ScrollbarId,
    geom: ScrollbarGeom,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) {
    if let Some(next) = ui.scrollbar_drag.handle_click(id, geom, row) {
        apply_scrollbar_offset(id, next, app, ui);
    }
}
