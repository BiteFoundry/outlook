//! Pane rendering dispatch, resizable dividers, hairlines, and hover scrollbars.

use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use crate::ui::{
    app::{AppState, Focus, UiState},
    calendar_view,
    hitmap::{DividerId, HitMap, HitTarget, ScrollbarId},
    mail_view,
    nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS},
    todo_view,
};

use super::layout::{LayoutMode, LayoutPlan};

pub(super) fn register_wide_dividers(area: Rect, plan: &LayoutPlan, hitmap: &mut HitMap) {
    // Register 3-cell generous divider grab zones (`pad = 1`) over background panes BEFORE
    // interactive items/rows so adjacent rows and buttons are never shadowed, then register the
    // exact 1-cell `│` hairline column (`pad = 0`) after the panes.
    if let Some(nav_r) = plan.nav {
        if let Some(right_r) = plan.list.or(plan.reader) {
            let sep_x = nav_r.right();
            if sep_x < right_r.x && sep_x < area.right() {
                let wide_hit =
                    bitefoundry_tui_mouse::divider_hit_rect(sep_x, nav_r.y, nav_r.height, 1);
                hitmap.add(wide_hit, HitTarget::PaneDivider(DividerId::NavList));
            }
        }
    }
    if let (Some(list_r), Some(reader_r)) = (plan.list, plan.reader) {
        if plan.mode == Some(LayoutMode::Wide) {
            let sep_x = list_r.right();
            if sep_x < reader_r.x && sep_x < area.right() {
                let wide_hit =
                    bitefoundry_tui_mouse::divider_hit_rect(sep_x, list_r.y, list_r.height, 1);
                hitmap.add(wide_hit, HitTarget::PaneDivider(DividerId::ListReader));
            }
        }
    }
}

pub(super) fn draw_active_tab_panes(
    frame: &mut Frame,
    plan: &LayoutPlan,
    app: &mut AppState,
    ui: &mut UiState,
    hitmap: &mut HitMap,
) {
    match ui.active_nav_tab {
        TAB_MAIL => {
            if let Some(list_area) = plan.list {
                mail_view::draw_list(frame, list_area, app, ui, hitmap);
            }
            if let Some(reader_area) = plan.reader {
                mail_view::draw_reader(frame, reader_area, app, ui, hitmap);
            }
        }
        TAB_CALENDAR => {
            if let Some(list_area) = plan.list {
                calendar_view::draw_list(frame, list_area, app, ui, hitmap);
            }
            if let Some(reader_area) = plan.reader {
                calendar_view::draw_detail(frame, reader_area, app, ui, hitmap);
            }
        }
        TAB_TASKS => {
            if let Some(list_area) = plan.list {
                todo_view::draw_list(frame, list_area, app, ui, hitmap);
            }
            if let Some(reader_area) = plan.reader {
                todo_view::draw_detail(frame, reader_area, app, ui, hitmap);
            }
        }
        _ => {}
    }
}

pub(super) fn draw_pane_dividers(
    frame: &mut Frame,
    area: Rect,
    plan: &LayoutPlan,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    // 1-cell vertical hairline separators between adjacent panes (+ exact 1-cell divider target).
    // On tonal surfaces, hide static unfocused vertical hairlines and reveal on hover/drag.
    let tonal = ui.theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    let v_glyph = if ui.icons.is_ascii() { "|" } else { "│" };
    let h_glyph = if ui.icons.is_ascii() { "-" } else { "─" };
    let focus = ui.focus();
    if let Some(nav_r) = plan.nav {
        if let Some(right_r) = plan.list.or(plan.reader) {
            let sep_x = nav_r.right();
            if sep_x < right_r.x && sep_x < area.right() {
                let wide_hit =
                    bitefoundry_tui_mouse::divider_hit_rect(sep_x, nav_r.y, nav_r.height, 1);
                let exact_hit =
                    bitefoundry_tui_mouse::divider_hit_rect(sep_x, nav_r.y, nav_r.height, 0);
                hitmap.add(exact_hit, HitTarget::PaneDivider(DividerId::NavList));
                let sep_highlighted = ui.divider_drag.active_id() == Some(DividerId::NavList)
                    || ui.hover.is_hovered(wide_hit);
                if !tonal || sep_highlighted {
                    let sep_focused = matches!(focus, Focus::Nav | Focus::List)
                        || (focus == Focus::Reader && plan.list.is_none());
                    let sep_style = if sep_focused || sep_highlighted {
                        ui.theme.accent_style()
                    } else {
                        ui.theme.subtle_style()
                    };
                    draw_vertical_hairline(frame, sep_x, nav_r.y, nav_r.height, sep_style, v_glyph);
                }
            }
        }
    }

    if let (Some(list_r), Some(reader_r)) = (plan.list, plan.reader) {
        if plan.mode == Some(LayoutMode::Wide) {
            let sep_x = list_r.right();
            if sep_x < reader_r.x && sep_x < area.right() {
                let wide_hit =
                    bitefoundry_tui_mouse::divider_hit_rect(sep_x, list_r.y, list_r.height, 1);
                let exact_hit =
                    bitefoundry_tui_mouse::divider_hit_rect(sep_x, list_r.y, list_r.height, 0);
                hitmap.add(exact_hit, HitTarget::PaneDivider(DividerId::ListReader));
                let sep_highlighted = ui.divider_drag.active_id() == Some(DividerId::ListReader)
                    || ui.hover.is_hovered(wide_hit);
                if !tonal || sep_highlighted {
                    let sep_focused = matches!(focus, Focus::List | Focus::Reader);
                    let sep_style = if sep_focused || sep_highlighted {
                        ui.theme.accent_style()
                    } else {
                        ui.theme.subtle_style()
                    };
                    draw_vertical_hairline(
                        frame,
                        sep_x,
                        list_r.y,
                        list_r.height,
                        sep_style,
                        v_glyph,
                    );
                }
            }
        } else if plan.mode == Some(LayoutMode::Medium) {
            let sep_y = list_r.bottom();
            if sep_y < reader_r.y && sep_y < area.bottom() {
                let sep_focused = matches!(focus, Focus::List | Focus::Reader);
                let sep_style = if sep_focused {
                    ui.theme.accent_style()
                } else {
                    ui.theme.subtle_style()
                };
                draw_horizontal_hairline(frame, list_r.x, sep_y, list_r.width, sep_style, h_glyph);
            }
        }
    }
}

pub(super) fn register_pane_scrollbars(frame: &mut Frame, ui: &UiState, hitmap: &mut HitMap) {
    let list_id = match ui.active_nav_tab {
        TAB_CALENDAR => ScrollbarId::CalendarList,
        TAB_TASKS => ScrollbarId::TodoList,
        _ => ScrollbarId::MailList,
    };
    let detail_id = match ui.active_nav_tab {
        TAB_CALENDAR => ScrollbarId::CalendarDetail,
        TAB_TASKS => ScrollbarId::TodoDetail,
        _ => ScrollbarId::MailReader,
    };
    let (list_scroll, list_viewport) = match ui.active_nav_tab {
        TAB_CALENDAR => (
            &ui.cal_list_scroll,
            usize::from(ui.cal_list_scroll.area.height),
        ),
        TAB_TASKS => (
            &ui.todo_list_scroll,
            usize::from(ui.todo_list_scroll.area.height),
        ),
        _ => {
            let row_h = if ui.density == crate::config::DensityMode::Cozy {
                2
            } else {
                1
            };
            (
                &ui.mail_list_scroll,
                (usize::from(ui.mail_list_scroll.area.height) / row_h).max(1),
            )
        }
    };
    let detail_scroll = match ui.active_nav_tab {
        TAB_CALENDAR => &ui.cal_detail_scroll,
        TAB_TASKS => &ui.todo_detail_scroll,
        _ => &ui.mail_read_scroll,
    };
    let detail_viewport = usize::from(detail_scroll.area.height);

    for (id, area, total, viewport, offset) in [
        (
            list_id,
            list_scroll.area,
            list_scroll.total_lines,
            list_viewport,
            list_scroll.offset,
        ),
        (
            detail_id,
            detail_scroll.area,
            detail_scroll.total_lines,
            detail_viewport,
            detail_scroll.offset,
        ),
    ] {
        if area.width < 2 || area.height == 0 {
            continue;
        }
        let track = Rect::new(area.right().saturating_sub(1), area.y, 1, area.height);
        let geom = bitefoundry_tui_mouse::ScrollbarGeom::new(track, total, viewport, offset);
        if !geom.is_scrollable() {
            continue;
        }
        hitmap.add(track, HitTarget::Scrollbar { id, geom });

        if ui.hover.is_hovered(track) || ui.scrollbar_drag.active_id() == Some(id) {
            bitefoundry_tui_mouse::render_scrollbar(
                frame.buffer_mut(),
                geom,
                ui.theme.accent_style(),
                ui.theme.subtle_style(),
                bitefoundry_tui_mouse::ScrollbarStyle::TrackAndThumb,
            );
        }
    }
}

fn draw_vertical_hairline(
    frame: &mut Frame,
    x: u16,
    y: u16,
    height: u16,
    style: Style,
    glyph: &str,
) {
    if height == 0 {
        return;
    }
    let rect = Rect::new(x, y, 1, height);
    let glyph = glyph.to_string();
    let lines: Vec<Line<'static>> = (0..height)
        .map(|_| Line::from(Span::styled(glyph.clone(), style)))
        .collect();
    frame.render_widget(Paragraph::new(lines), rect);
}

fn draw_horizontal_hairline(
    frame: &mut Frame,
    x: u16,
    y: u16,
    width: u16,
    style: Style,
    glyph: &str,
) {
    if width == 0 {
        return;
    }
    let rect = Rect::new(x, y, width, 1);
    let rule = glyph.repeat(width as usize);
    frame.render_widget(Paragraph::new(Line::from(Span::styled(rule, style))), rect);
}
