//! Top-level UI rendering pipeline: 3-tier responsive 3-pane layout, chrome bars, toasts, and overlay compositing.

mod bars;
mod layout;
#[cfg(test)]
mod masthead_tests;
mod panes;
#[cfg(test)]
mod tests;

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    widgets::Paragraph,
    Frame,
};

use crate::ui::{
    action::{OutlookActionScope, OUTLOOK_ACTIONS},
    app::{AppState, Focus, UiState},
    hitmap::{HitMap, HitTarget},
    nav_pane, overlays,
};

pub(crate) use bars::toast_occupied_rect;
pub use layout::{
    compute_layout, compute_layout_with_widths, compute_layout_with_zoom, layout_mode, LayoutMode,
    LayoutPlan,
};

pub fn draw(frame: &mut Frame, app: &mut AppState, ui: &mut UiState) -> Option<(u16, u16)> {
    let area = frame.area();
    ui.term_width = area.width;
    ui.term_height = area.height;
    let base_bg = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default()
            .bg(ui.theme.bg_canvas)
            .fg(ui.theme.fg_primary)
    };
    frame.render_widget(Paragraph::new("").style(base_bg), area);

    let plan = compute_layout_with_zoom(
        area,
        ui.show_nav_rail,
        ui.medium_reader_fullscreen,
        ui.narrow_pane,
        ui.nav_width_override,
        ui.list_width_override,
        ui.zoomed_pane,
    );
    ui.nav_area = plan.nav.unwrap_or_default();
    ui.mail_list_scroll.area = Rect::default();
    ui.mail_read_scroll.area = Rect::default();
    ui.cal_list_scroll.area = Rect::default();
    ui.cal_detail_scroll.area = Rect::default();
    ui.todo_list_scroll.area = Rect::default();
    ui.todo_detail_scroll.area = Rect::default();
    ui.masthead = Default::default();

    // Reuse last frame's allocation; nothing reads `ui.hitmap` while the frame is drawn.
    let mut hitmap = std::mem::take(&mut ui.hitmap);
    hitmap.clear();

    if let Some(bar_area) = plan.compact_bar {
        bars::draw_compact_bar(frame, bar_area, app, ui, &mut hitmap);
    }

    if let Some(nav_area) = plan.nav {
        hitmap.add(nav_area, HitTarget::Pane(Focus::Nav));
        nav_pane::draw(frame, nav_area, app, ui, &mut hitmap);
    }

    if let Some(list_area) = plan.list {
        hitmap.add(list_area, HitTarget::Pane(Focus::List));
    }
    if let Some(reader_area) = plan.reader {
        hitmap.add(reader_area, HitTarget::Pane(Focus::Reader));
    }

    panes::register_wide_dividers(area, &plan, &mut hitmap);
    panes::draw_active_tab_panes(frame, &plan, app, ui, &mut hitmap);
    panes::draw_pane_dividers(frame, area, &plan, ui, &mut hitmap);
    panes::register_pane_scrollbars(frame, ui, &mut hitmap);

    bars::draw_status_bar(frame, plan.status, app, ui, &mut hitmap);
    bars::draw_toasts(frame, area, ui);
    draw_leader_popup(frame, area, ui);
    draw_item_drag_overlay(frame, ui);

    let cursor_pos = draw_overlays(frame, area, app, ui, &mut hitmap);

    let sel_scroll = ui.selection_scroll();
    ui.drag_selection
        .record_and_highlight(frame.buffer_mut(), sel_scroll, Style::default());

    ui.hitmap = hitmap;
    cursor_pos
}

fn draw_leader_popup(frame: &mut Frame, area: Rect, ui: &mut UiState) {
    // Docked bottom-right `which-key` leader popup when a leader prefix (`g` / `y`) is active
    if !ui.overlays.is_empty() {
        return;
    }
    let Some(leader) = ui.leader else {
        return;
    };
    if leader.is_expired(
        std::time::Instant::now(),
        bitefoundry_tui_chrome::WHICH_KEY_TIMEOUT,
    ) {
        ui.leader = None;
        return;
    }
    let title = match leader.leader {
        'g' => {
            if ui.icons.is_ascii() {
                "g - Go"
            } else {
                "g · Go"
            }
        }
        'y' => {
            if ui.icons.is_ascii() {
                "y - Yank"
            } else {
                "y · Yank"
            }
        }
        _ => "Leader",
    };
    let scope = OutlookActionScope::from_focus(ui.focus());
    let popup_area = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
    let _ = bitefoundry_tui_chrome::render_which_key_for_leader(
        frame.buffer_mut(),
        popup_area,
        &OUTLOOK_ACTIONS,
        leader.leader,
        scope,
        title,
        &ui.theme.styles,
    );
}

fn draw_item_drag_overlay(frame: &mut Frame, ui: &UiState) {
    if !ui.item_drag.is_active() {
        return;
    }
    let theme = &ui.theme;
    let (accent_style, ghost_style, invalid_style) = if theme.no_color {
        (
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD),
            Style::default().add_modifier(Modifier::REVERSED),
            Style::default().add_modifier(Modifier::DIM),
        )
    } else {
        (
            Style::default()
                .fg(theme.accent)
                .bg(theme.bg_selected)
                .add_modifier(Modifier::BOLD),
            Style::default()
                .fg(theme.fg_primary)
                .bg(theme.bg_elevated)
                .add_modifier(Modifier::BOLD),
            Style::default()
                .fg(theme.error)
                .bg(theme.bg_elevated)
                .add_modifier(Modifier::BOLD),
        )
    };
    bitefoundry_tui_mouse::render_drag_drop_overlay(
        frame.buffer_mut(),
        &ui.item_drag,
        accent_style,
        ghost_style,
        invalid_style,
    );
}

fn draw_overlays(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    ui: &mut UiState,
    hitmap: &mut HitMap,
) -> Option<(u16, u16)> {
    let mut cursor_pos = None;
    ui.pending_pixel_graphics.clear();
    let mut overlays = std::mem::take(&mut ui.overlays);
    let last_idx = overlays.len().saturating_sub(1);
    for (idx, overlay) in overlays.iter_mut().enumerate() {
        if idx == last_idx {
            hitmap.clear();
            let needs_scrim = !matches!(
                overlay,
                overlays::Overlay::ContextMenu(_)
                    | overlays::Overlay::ThemePicker(_)
                    | overlays::Overlay::Confirm(_)
                    | overlays::Overlay::FilePicker(_)
                    | overlays::Overlay::PathInput(_)
                    | overlays::Overlay::Links(_)
                    | overlays::Overlay::HtmlPreview(_)
                    | overlays::Overlay::ImagePreview(_)
            );
            if needs_scrim {
                bitefoundry_tui_chrome::apply_backdrop_scrim(
                    frame.buffer_mut(),
                    area,
                    ui.theme.tokens(),
                );
            }
        }
        match overlay {
            overlays::Overlay::ImagePreview(preview) => {
                ui.pending_pixel_graphics.clear();
                preview.draw_sync(frame, area, app, ui, hitmap);
                if idx == last_idx {
                    cursor_pos = None;
                }
            }
            overlays::Overlay::HtmlPreview(preview) => {
                ui.pending_pixel_graphics.clear();
                preview.draw(frame, area, ui, hitmap);
                if idx == last_idx {
                    cursor_pos = None;
                }
            }
            other => {
                ui.pending_pixel_graphics.clear();
                let overlay_cursor = other.draw(frame, area, app, ui, hitmap);
                if idx == last_idx {
                    cursor_pos = overlay_cursor;
                }
            }
        }
    }
    ui.overlays = overlays;
    cursor_pos
}
