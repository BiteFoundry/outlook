//! Top-level UI rendering pipeline: 3-tier responsive 3-pane layout, chrome bars, toasts, and overlay compositing.

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use super::app::{AppState, Focus, NarrowPane, UiState};
use super::chrome::truncate_width;
use super::hitmap::{ButtonId, DividerId, HitMap, HitTarget, ScrollbarId};
use super::nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use super::toast::ToastKind;
use super::{calendar_view, mail_view, nav_pane, overlays, todo_view};

/// 3-tier responsive terminal width modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    /// >= 120 columns: Left Nav + Middle List + Right Reading/Detail Pane.
    Wide,
    /// 80..=119 columns: Left Nav + stacked List (40%) / Reader (60%) or Reader fullscreen.
    Medium,
    /// < 80 columns: Compact top switcher + single active pane (`NarrowPane`).
    Narrow,
}

pub fn layout_mode(width: u16) -> LayoutMode {
    if width >= 120 {
        LayoutMode::Wide
    } else if width >= 80 {
        LayoutMode::Medium
    } else {
        LayoutMode::Narrow
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutPlan {
    pub mode: Option<LayoutMode>,
    pub compact_bar: Option<Rect>,
    pub nav: Option<Rect>,
    pub list: Option<Rect>,
    pub reader: Option<Rect>,
    pub status: Rect,
}

pub fn compute_layout(
    area: Rect,
    show_nav_rail: bool,
    medium_reader_fullscreen: bool,
    narrow_pane: NarrowPane,
) -> LayoutPlan {
    compute_layout_with_widths(
        area,
        show_nav_rail,
        medium_reader_fullscreen,
        narrow_pane,
        None,
        None,
    )
}

pub fn compute_layout_with_widths(
    area: Rect,
    show_nav_rail: bool,
    medium_reader_fullscreen: bool,
    narrow_pane: NarrowPane,
    nav_width_override: Option<u16>,
    list_width_override: Option<u16>,
) -> LayoutPlan {
    if area.width < 10 || area.height < 4 {
        return LayoutPlan {
            status: Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
            ..Default::default()
        };
    }

    let mode = layout_mode(area.width);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let body = rows[0];
    let status = rows[1];

    match mode {
        LayoutMode::Wide => {
            let nav_w = if show_nav_rail {
                let max_nav = (area.width / 3).max(16);
                nav_width_override
                    .map(|w| w.clamp(16, max_nav))
                    .unwrap_or(24)
            } else {
                0
            };
            let nav_sep = if nav_w > 0 { 1 } else { 0 };
            let remaining = area.width.saturating_sub(nav_w + nav_sep);
            let max_list = remaining.saturating_sub(25).max(20);
            let list_w = list_width_override
                .map(|w| w.clamp(20, max_list))
                .unwrap_or_else(|| remaining.saturating_sub(34).clamp(28, 42));

            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(nav_w),
                    Constraint::Length(nav_sep),
                    Constraint::Length(list_w),
                    Constraint::Length(1),
                    Constraint::Min(24),
                ])
                .split(body);

            LayoutPlan {
                mode: Some(mode),
                compact_bar: None,
                nav: (nav_w > 0).then_some(cols[0]),
                list: Some(cols[2]),
                reader: Some(cols[4]),
                status,
            }
        }
        LayoutMode::Medium => {
            let nav_w = if show_nav_rail {
                let max_nav = area.width.saturating_sub(31).max(16);
                nav_width_override
                    .map(|w| w.clamp(16, max_nav))
                    .unwrap_or(22)
            } else {
                0
            };
            let nav_sep = if nav_w > 0 { 1 } else { 0 };
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(nav_w),
                    Constraint::Length(nav_sep),
                    Constraint::Min(30),
                ])
                .split(body);

            let right = cols[2];
            let (list, reader) = if medium_reader_fullscreen || right.height < 8 {
                (None, Some(right))
            } else {
                let split = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Percentage(40),
                        Constraint::Length(1),
                        Constraint::Min(4),
                    ])
                    .split(right);
                (Some(split[0]), Some(split[2]))
            };

            LayoutPlan {
                mode: Some(mode),
                compact_bar: None,
                nav: (nav_w > 0).then_some(cols[0]),
                list,
                reader,
                status,
            }
        }
        LayoutMode::Narrow => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(3)])
                .split(body);
            let compact_bar = Some(split[0]);
            let content = split[1];

            match narrow_pane {
                NarrowPane::Folders => LayoutPlan {
                    mode: Some(mode),
                    compact_bar,
                    nav: Some(content),
                    list: None,
                    reader: None,
                    status,
                },
                NarrowPane::List => LayoutPlan {
                    mode: Some(mode),
                    compact_bar,
                    nav: None,
                    list: Some(content),
                    reader: None,
                    status,
                },
                NarrowPane::Read => LayoutPlan {
                    mode: Some(mode),
                    compact_bar,
                    nav: None,
                    list: None,
                    reader: Some(content),
                    status,
                },
            }
        }
    }
}

pub fn compute_layout_with_zoom(
    area: Rect,
    show_nav_rail: bool,
    medium_reader_fullscreen: bool,
    narrow_pane: NarrowPane,
    nav_width_override: Option<u16>,
    list_width_override: Option<u16>,
    zoomed_pane: Option<Focus>,
) -> LayoutPlan {
    let Some(target) = zoomed_pane else {
        return compute_layout_with_widths(
            area,
            show_nav_rail,
            medium_reader_fullscreen,
            narrow_pane,
            nav_width_override,
            list_width_override,
        );
    };

    if area.width < 10 || area.height < 4 {
        return LayoutPlan {
            status: Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
            ..Default::default()
        };
    }

    let mode = layout_mode(area.width);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let body = rows[0];
    let status = rows[1];

    match target {
        Focus::Nav => LayoutPlan {
            mode: Some(mode),
            compact_bar: None,
            nav: Some(body),
            list: None,
            reader: None,
            status,
        },
        Focus::List => LayoutPlan {
            mode: Some(mode),
            compact_bar: None,
            nav: None,
            list: Some(body),
            reader: None,
            status,
        },
        Focus::Reader | Focus::Overlay => LayoutPlan {
            mode: Some(mode),
            compact_bar: None,
            nav: None,
            list: None,
            reader: Some(body),
            status,
        },
    }
}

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

    let mut hitmap = HitMap::default();
    let mut cursor_pos = None;

    if let Some(bar_area) = plan.compact_bar {
        draw_compact_bar(frame, bar_area, app, ui, &mut hitmap);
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

    match ui.active_nav_tab {
        TAB_MAIL => {
            if let Some(list_area) = plan.list {
                mail_view::draw_list(frame, list_area, app, ui, &mut hitmap);
            }
            if let Some(reader_area) = plan.reader {
                mail_view::draw_reader(frame, reader_area, app, ui, &mut hitmap);
            }
        }
        TAB_CALENDAR => {
            if let Some(list_area) = plan.list {
                calendar_view::draw_list(frame, list_area, app, ui, &mut hitmap);
            }
            if let Some(reader_area) = plan.reader {
                calendar_view::draw_detail(frame, reader_area, app, ui, &mut hitmap);
            }
        }
        TAB_TASKS => {
            if let Some(list_area) = plan.list {
                todo_view::draw_list(frame, list_area, app, ui, &mut hitmap);
            }
            if let Some(reader_area) = plan.reader {
                todo_view::draw_detail(frame, reader_area, app, ui, &mut hitmap);
            }
        }
        _ => {}
    }

    // 1-cell vertical hairline separators between adjacent panes (+ exact 1-cell divider target)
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
                let sep_focused = matches!(focus, Focus::List | Focus::Reader);
                let sep_style = if sep_focused || sep_highlighted {
                    ui.theme.accent_style()
                } else {
                    ui.theme.subtle_style()
                };
                draw_vertical_hairline(frame, sep_x, list_r.y, list_r.height, sep_style, v_glyph);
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

    register_pane_scrollbars(frame, ui, &mut hitmap);

    draw_status_bar(frame, plan.status, app, ui, &mut hitmap);
    draw_toasts(frame, area, ui);

    // Docked bottom-right `which-key` leader popup when a leader prefix (`g` / `y`) is active
    if ui.overlays.is_empty() {
        if let Some(leader) = ui.leader {
            if leader.is_expired(
                std::time::Instant::now(),
                bitefoundry_tui_chrome::WHICH_KEY_TIMEOUT,
            ) {
                ui.leader = None;
            } else {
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
                let scope = super::action::OutlookActionScope::from_focus(ui.focus());
                let popup_area =
                    Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
                let _ = bitefoundry_tui_chrome::render_which_key_for_leader(
                    frame.buffer_mut(),
                    popup_area,
                    &super::action::OUTLOOK_ACTIONS,
                    leader.leader,
                    scope,
                    title,
                    &ui.theme.styles,
                );
            }
        }
    }

    ui.pending_pixel_graphics.clear();
    let mut overlays = std::mem::take(&mut ui.overlays);
    let last_idx = overlays.len().saturating_sub(1);
    for (idx, overlay) in overlays.iter_mut().enumerate() {
        if idx == last_idx {
            hitmap.clear();
        }
        match overlay {
            overlays::Overlay::ImagePreview(preview) => {
                ui.pending_pixel_graphics.clear();
                preview.draw_sync(frame, area, app, ui, &mut hitmap);
                if idx == last_idx {
                    cursor_pos = None;
                }
            }
            overlays::Overlay::HtmlPreview(preview) => {
                ui.pending_pixel_graphics.clear();
                preview.draw(frame, area, ui, &mut hitmap);
                if idx == last_idx {
                    cursor_pos = None;
                }
            }
            other => {
                ui.pending_pixel_graphics.clear();
                let overlay_cursor = other.draw(frame, area, app, ui, &mut hitmap);
                if idx == last_idx {
                    cursor_pos = overlay_cursor;
                }
            }
        }
    }
    ui.overlays = overlays;

    if let Some((pane, anchor, cursor)) = ui.drag_selection.active_range() {
        bitefoundry_tui_mouse::render_selection_highlight(
            frame.buffer_mut(),
            pane,
            anchor,
            cursor,
            Style::default(),
        );
    }

    ui.hitmap = hitmap;
    cursor_pos
}

fn register_pane_scrollbars(frame: &mut Frame, ui: &UiState, hitmap: &mut HitMap) {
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

fn draw_compact_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bar_style = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default()
            .bg(ui.theme.bg_header)
            .fg(ui.theme.fg_primary)
    };
    frame.render_widget(Paragraph::new("").style(bar_style), area);

    let tab_label = match ui.active_nav_tab {
        TAB_CALENDAR => "Cal",
        TAB_TASKS => "Tasks",
        _ => "Mail",
    };

    let mut segments: Vec<(String, Style, Option<HitTarget>)> = Vec::new();
    let pill = |active: bool| -> Style {
        if active {
            if ui.theme.no_color {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            } else {
                Style::default()
                    .bg(ui.theme.accent)
                    .fg(ui.theme.bg_canvas)
                    .add_modifier(Modifier::BOLD)
            }
        } else {
            bar_style.fg(ui.theme.fg_secondary)
        }
    };

    segments.push((
        format!(" 1-3:{tab_label} "),
        bar_style
            .fg(ui.theme.accent_soft)
            .add_modifier(Modifier::BOLD),
        None,
    ));
    segments.push((
        " Folders ".to_string(),
        pill(ui.narrow_pane == NarrowPane::Folders),
        Some(HitTarget::Button(ButtonId::NarrowFolders)),
    ));
    segments.push((" ".to_string(), bar_style, None));
    segments.push((
        " List ".to_string(),
        pill(ui.narrow_pane == NarrowPane::List),
        Some(HitTarget::Button(ButtonId::NarrowList)),
    ));
    segments.push((" ".to_string(), bar_style, None));
    segments.push((
        " Read ".to_string(),
        pill(ui.narrow_pane == NarrowPane::Read),
        Some(HitTarget::Button(ButtonId::NarrowRead)),
    ));

    let unread = app.unread_inbox_count();
    if unread > 0 && area.width >= 48 {
        segments.push((format!(" · {unread}u"), bar_style.fg(ui.theme.unread), None));
    }

    let mut x = area.x;
    let mut spans = Vec::new();
    for (text, style, target) in segments {
        let w = text.width() as u16;
        if x + w > area.right() {
            break;
        }
        if let Some(hit) = target {
            hitmap.add_line(x, area.y, w, hit);
        }
        spans.push(Span::styled(text, style));
        x = x.saturating_add(w);
    }

    // Right-aligned Search, Jump & New buttons if room remains
    let right_buttons: &[(&str, Option<ButtonId>)] = &[
        ("[/]", Some(ButtonId::Search)),
        (" ", None),
        ("[Ctrl+K]", Some(ButtonId::CommandPalette)),
        (" ", None),
        (
            "[+New]",
            Some(match ui.active_nav_tab {
                TAB_CALENDAR => ButtonId::NewEvent,
                TAB_TASKS => ButtonId::NewTodoTask,
                _ => ButtonId::NewMail,
            }),
        ),
    ];
    let right_w: u16 = right_buttons.iter().map(|(s, _)| s.width() as u16).sum();
    if x + 1 + right_w <= area.right() {
        let pad = (area.right() - x - right_w) as usize;
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), bar_style));
            x = x.saturating_add(pad as u16);
        }
        let btn_style = if ui.theme.no_color {
            Style::default().add_modifier(Modifier::UNDERLINED)
        } else {
            Style::default()
                .fg(ui.theme.accent_soft)
                .bg(ui.theme.bg_header)
        };
        for (label, btn_opt) in right_buttons {
            let w = label.width() as u16;
            spans.push(Span::styled((*label).to_string(), btn_style));
            if let Some(btn) = btn_opt {
                hitmap.add_line(x, area.y, w, HitTarget::Button(*btn));
            }
            x = x.saturating_add(w);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(bar_style), area);
}

fn draw_status_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bar_style = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default()
            .bg(ui.theme.bg_header)
            .fg(ui.theme.fg_primary)
    };
    frame.render_widget(Paragraph::new("").style(bar_style), area);

    let spinner_glyph = ui.icons.spinner_frame(ui.spinner_tick as usize);
    let (sync_glyph, sync_glyph_color, sync_tail) = if app.syncing {
        (
            spinner_glyph,
            Some(ui.theme.accent),
            format!(" {}", app.sync_summary),
        )
    } else if ui.poll_retrying {
        // Quiet status-bar design: tiny 1-cell amber spinner without scary error banners.
        (spinner_glyph, Some(ui.theme.warning), String::new())
    } else {
        (
            ui.icons.success,
            Some(ui.theme.success),
            format!(" {}", app.sync_summary),
        )
    };

    let focus = ui.focus();
    let zoomed = ui.zoomed_pane.is_some() && focus != Focus::Overlay;
    let mode_badge = if zoomed {
        if ui.icons.is_ascii() {
            match ui.zoomed_pane.unwrap_or(focus) {
                Focus::Nav => " [NAV|ZOOM] ",
                Focus::List => " [LIST|ZOOM] ",
                Focus::Reader | Focus::Overlay => " [READ|ZOOM] ",
            }
        } else {
            match ui.zoomed_pane.unwrap_or(focus) {
                Focus::Nav => " [NAV·ZOOM] ",
                Focus::List => " [LIST·ZOOM] ",
                Focus::Reader | Focus::Overlay => " [READ·ZOOM] ",
            }
        }
    } else {
        match focus {
            Focus::Nav => " [NAV] ",
            Focus::List => " [LIST] ",
            Focus::Reader => " [READ] ",
            Focus::Overlay => " [MODAL] ",
        }
    };

    let sep = if ui.icons.is_ascii() { " | " } else { " · " };
    let context_label = match ui.active_nav_tab {
        TAB_CALENDAR => format!("Cal{sep}{}", ui.cal_range.label()),
        TAB_TASKS => {
            let list_name = app
                .active_todo_list_id
                .as_deref()
                .and_then(|id| app.todo_lists.iter().find(|l| l.id == id))
                .map(|l| l.display_name.as_str())
                .unwrap_or("Tasks");
            format!("Tasks{sep}{list_name}")
        }
        _ => {
            let mut label = format!("Mail{sep}{}", app.active_folder_display_name());
            if ui.mail_unread_only {
                label.push_str(" (Unread)");
            } else if ui.focused_only {
                label.push_str(" (Focused)");
            }
            label
        }
    };

    let account_label = if !app.my_email.is_empty() {
        format!("{}{sep}", app.my_email)
    } else {
        String::new()
    };

    let task_note = ui
        .tasks
        .first_running()
        .map(|t| {
            if ui.icons.is_ascii() {
                format!("{sep}{} {}", spinner_glyph, t.display())
            } else {
                format!(" · ⏳ {}", t.display())
            }
        })
        .unwrap_or_default();

    let density_hint = format!("Ctrl+D {}", ui.density.label());
    let mut full_segments: Vec<(&str, Option<ButtonId>)> = match (focus, ui.active_nav_tab) {
        (Focus::Overlay, _) => vec![("↑↓ Select · Enter Confirm · Esc Close ", None)],
        (_, TAB_CALENDAR) => vec![
            ("1-3 Tab · n New · a/y/x RSVP · ", None),
            ("/ Search", Some(ButtonId::Search)),
            (" · ", None),
            (density_hint.as_str(), Some(ButtonId::DensityToggle)),
            (" · ", None),
            ("Ctrl+R Sync", Some(ButtonId::Refresh)),
            (" · ", None),
            ("Ctrl+, Settings", Some(ButtonId::Settings)),
            (" · ", None),
            ("Ctrl+K Jump", Some(ButtonId::CommandPalette)),
            (" · ", None),
            ("?", Some(ButtonId::Help)),
            (" ", None),
        ],
        (_, TAB_TASKS) => vec![
            ("1-3 Tab · Space Done · n Task · ", None),
            ("/ Search", Some(ButtonId::Search)),
            (" · ", None),
            (density_hint.as_str(), Some(ButtonId::DensityToggle)),
            (" · ", None),
            ("Ctrl+R Sync", Some(ButtonId::Refresh)),
            (" · ", None),
            ("Ctrl+, Settings", Some(ButtonId::Settings)),
            (" · ", None),
            ("Ctrl+K Jump", Some(ButtonId::CommandPalette)),
            (" · ", None),
            ("?", Some(ButtonId::Help)),
            (" ", None),
        ],
        _ => vec![
            ("1-3 Tab · r Reply · c New · ", None),
            ("/ Search", Some(ButtonId::Search)),
            (" · ", None),
            ("Ctrl+R Sync", Some(ButtonId::Refresh)),
            (" · ", None),
            ("Ctrl+, Settings", Some(ButtonId::Settings)),
            (" · ", None),
            ("Ctrl+K Jump", Some(ButtonId::CommandPalette)),
            (" · ", None),
            ("?", Some(ButtonId::Help)),
            (" ", None),
        ],
    };

    let mut compact_segments: Vec<(&str, Option<ButtonId>)> = match focus {
        Focus::Overlay => vec![("Esc Close ", None)],
        _ => vec![
            ("/ Search", Some(ButtonId::Search)),
            (" · ", None),
            ("Sync", Some(ButtonId::Refresh)),
            (" · ", None),
            ("Settings", Some(ButtonId::Settings)),
            (" · ", None),
            ("Ctrl+K", Some(ButtonId::CommandPalette)),
            (" · ", None),
            ("?", Some(ButtonId::Help)),
            (" ", None),
        ],
    };

    let mut mini_segments: Vec<(&str, Option<ButtonId>)> = match focus {
        Focus::Overlay => vec![("Esc Close ", None)],
        _ => vec![
            ("Ctrl+K", Some(ButtonId::CommandPalette)),
            (" · ", None),
            ("?", Some(ButtonId::Help)),
            (" ", None),
        ],
    };

    if zoomed {
        full_segments.insert(0, ("[z] Unzoom", Some(ButtonId::ZoomToggle)));
        full_segments.insert(1, (sep, None));
        compact_segments.insert(0, ("[z] Unzoom", Some(ButtonId::ZoomToggle)));
        compact_segments.insert(1, (sep, None));
        mini_segments.insert(0, ("[z] Unzoom", Some(ButtonId::ZoomToggle)));
        mini_segments.insert(1, (sep, None));
    }

    let badge_w = mode_badge.width() as u16;
    let sync_tag = format!("{sync_glyph}{sync_tail}");
    let left_rest = format!(" {account_label}{context_label}{sep}{sync_tag}{task_note}");
    let full_left_w = badge_w + left_rest.width() as u16;

    let seg_width = |segs: &[(&str, Option<ButtonId>)]| -> u16 {
        segs.iter().map(|(s, _)| s.width() as u16).sum()
    };
    let full_right_w = seg_width(&full_segments);
    let compact_right_w = seg_width(&compact_segments);
    let mini_right_w = seg_width(&mini_segments);

    let chosen_right: &[(&str, Option<ButtonId>)] = if full_left_w + 2 + full_right_w <= area.width
        || badge_w + 14 + full_right_w <= area.width
    {
        &full_segments
    } else if badge_w + 10 + compact_right_w <= area.width {
        &compact_segments
    } else if badge_w + 6 + mini_right_w <= area.width {
        &mini_segments
    } else {
        &[]
    };

    let right_w = seg_width(chosen_right);
    let left_budget = area.width.saturating_sub(badge_w + right_w + 1) as usize;
    let left_trimmed = truncate_width(&left_rest, left_budget);
    let left_total_w = badge_w + left_trimmed.width() as u16;
    let pad = area.width.saturating_sub(left_total_w + right_w) as usize;

    let badge_style = if ui.theme.no_color {
        Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::default()
            .fg(ui.theme.accent)
            .bg(ui.theme.bg_header)
            .add_modifier(Modifier::BOLD)
    };
    let hint_style = if ui.theme.no_color {
        ui.theme.muted_style()
    } else {
        Style::default()
            .fg(ui.theme.fg_secondary)
            .bg(ui.theme.bg_header)
    };

    let mut spans = vec![Span::styled(mode_badge, badge_style)];
    let prefix = format!(" {account_label}{context_label}{sep}");
    let prefix_w = prefix.width();
    let glyph_w = sync_glyph.width();
    let sync_hit_w = sync_tag.width().min(left_budget.saturating_sub(prefix_w)) as u16;
    if left_budget >= prefix_w + glyph_w && sync_hit_w > 0 {
        let sync_x = area
            .x
            .saturating_add(badge_w)
            .saturating_add(prefix_w as u16);
        if sync_x + sync_hit_w <= area.right() {
            hitmap.add_line(
                sync_x,
                area.y,
                sync_hit_w,
                HitTarget::Button(ButtonId::Refresh),
            );
        }
    }
    if let Some(glyph_color) = sync_glyph_color {
        if !ui.theme.no_color && left_budget >= prefix_w + glyph_w {
            let after_glyph = truncate_width(
                &format!("{sync_tail}{task_note}"),
                left_budget.saturating_sub(prefix_w + glyph_w),
            );
            spans.push(Span::styled(prefix, bar_style));
            spans.push(Span::styled(sync_glyph, bar_style.fg(glyph_color)));
            if !after_glyph.is_empty() {
                spans.push(Span::styled(after_glyph, bar_style));
            }
        } else {
            spans.push(Span::styled(left_trimmed, bar_style));
        }
    } else {
        spans.push(Span::styled(left_trimmed, bar_style));
    }
    spans.push(Span::styled(" ".repeat(pad), bar_style));

    let mut rx = area.x.saturating_add(left_total_w + pad as u16);
    for (seg, btn_opt) in chosen_right {
        let sw = seg.width() as u16;
        let st = if btn_opt.is_some() {
            if ui.theme.no_color {
                hint_style.add_modifier(Modifier::UNDERLINED)
            } else {
                Style::default()
                    .fg(ui.theme.accent_soft)
                    .bg(ui.theme.bg_header)
            }
        } else {
            hint_style
        };
        spans.push(Span::styled((*seg).to_string(), st));
        if let Some(btn) = btn_opt {
            if rx + sw <= area.right() {
                hitmap.add_line(rx, area.y, sw, HitTarget::Button(*btn));
            }
        }
        rx = rx.saturating_add(sw);
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(bar_style), area);
}

fn draw_toasts(frame: &mut Frame, area: Rect, ui: &UiState) {
    let Some(toast) = ui.toasts.current() else {
        return;
    };
    if area.width < 24 || area.height < 5 {
        return;
    }
    let width = (toast.message.width() + 4).clamp(20, (area.width / 2) as usize) as u16;
    let rect = Rect {
        x: area.right().saturating_sub(width + 2),
        y: area.bottom().saturating_sub(4),
        width,
        height: 3,
    };
    let color = match toast.level {
        ToastKind::Info => ui.theme.toast,
        ToastKind::Success => ui.theme.success,
        ToastKind::Warning => ui.theme.warning,
        ToastKind::Error => ui.theme.error,
    };
    let surface = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default()
            .bg(ui.theme.bg_elevated)
            .fg(ui.theme.fg_primary)
    };
    let border_st = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default().fg(color).bg(ui.theme.bg_elevated)
    };
    bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), rect);
    frame.render_widget(
        Paragraph::new(truncate_width(
            &toast.message,
            width.saturating_sub(2) as usize,
        ))
        .style(surface)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .style(surface)
                .border_style(border_st),
        ),
        rect,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::action;

    #[test]
    fn responsive_3pane_layout_breakpoints() {
        assert_eq!(layout_mode(160), LayoutMode::Wide);
        assert_eq!(layout_mode(120), LayoutMode::Wide);
        assert_eq!(layout_mode(119), LayoutMode::Medium);
        assert_eq!(layout_mode(80), LayoutMode::Medium);
        assert_eq!(layout_mode(79), LayoutMode::Narrow);
    }

    #[test]
    fn wide_3pane_layout_allocates_nav_list_and_reader_with_hairlines() {
        let area = Rect::new(0, 0, 140, 40);
        let plan = compute_layout(area, true, false, NarrowPane::List);
        assert_eq!(plan.mode, Some(LayoutMode::Wide));
        assert!(plan.compact_bar.is_none());

        let nav = plan.nav.expect("wide mode includes nav pane");
        let list = plan.list.expect("wide mode includes middle list pane");
        let reader = plan.reader.expect("wide mode includes right reading pane");

        assert_eq!(nav.width, 24);
        assert_eq!(
            nav.right() + 1,
            list.x,
            "1-cell vertical hairline between nav and list"
        );
        assert_eq!(list.width, 42);
        assert_eq!(
            list.right() + 1,
            reader.x,
            "1-cell vertical hairline between list and reader"
        );
        assert!(reader.width >= 70);
        assert_eq!(plan.status.y, 39);
        assert_eq!(plan.status.height, 1);

        // Hiding left nav gives full space to list + reader.
        let hidden = compute_layout(area, false, false, NarrowPane::List);
        assert!(hidden.nav.is_none());
        assert!(hidden.list.is_some());
        assert!(hidden.reader.is_some());
        assert_eq!(hidden.list.unwrap().x, 0);
    }

    #[test]
    fn medium_layout_splits_list_and_reader_or_fullscreen() {
        let area = Rect::new(0, 0, 100, 32);
        let stacked = compute_layout(area, true, false, NarrowPane::List);
        assert_eq!(stacked.mode, Some(LayoutMode::Medium));
        let nav = stacked.nav.expect("medium nav visible");
        let list = stacked.list.expect("medium list visible on top");
        let reader = stacked.reader.expect("medium reader visible below");

        assert_eq!(nav.width, 22);
        assert_eq!(nav.right() + 1, list.x);
        assert_eq!(list.x, reader.x);
        assert_eq!(
            list.bottom() + 1,
            reader.y,
            "1-row horizontal hairline between list and reader"
        );
        assert!(reader.height > list.height);

        let full = compute_layout(area, true, true, NarrowPane::Read);
        assert!(full.list.is_none());
        assert!(full.reader.is_some());
        assert_eq!(full.reader.unwrap().height, area.height - 1);
    }

    #[test]
    fn narrow_layout_switches_single_pane_with_compact_bar() {
        let area = Rect::new(0, 0, 72, 24);
        let folders = compute_layout(area, true, false, NarrowPane::Folders);
        assert_eq!(folders.mode, Some(LayoutMode::Narrow));
        assert_eq!(folders.compact_bar.map(|r| r.height), Some(1));
        assert!(folders.nav.is_some());
        assert!(folders.list.is_none());
        assert!(folders.reader.is_none());

        let list = compute_layout(area, true, false, NarrowPane::List);
        assert!(list.nav.is_none());
        assert!(list.list.is_some());
        assert!(list.reader.is_none());

        let read = compute_layout(area, true, false, NarrowPane::Read);
        assert!(read.nav.is_none());
        assert!(read.list.is_none());
        assert!(read.reader.is_some());
    }

    #[tokio::test]
    async fn audited_buttons_are_registered_and_dispatched_on_mouse_click() {
        use crate::models::{EmailRecipient, MailAttachment, MailMessage};
        use crate::ui::action::{self, Action};
        use crate::ui::overlays::mail_compose::MailComposeOverlay;
        use crate::ui::overlays::{Overlay, OverlayKind};
        use ratatui::{backend::TestBackend, Terminal};

        let cfg = crate::config::AppConfig::default();
        let auth = crate::auth::AuthManager::new(cfg.clone()).unwrap();
        let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        let sync_ctrl =
            crate::sync::spawn_sync_engine(cfg.clone(), graph.clone(), storage.clone(), event_tx);
        let (ui_tx, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        let mut ui = UiState::from_config(&cfg);

        let msg = MailMessage {
            id: "msg-btn-1".into(),
            internet_message_id: None,
            conversation_id: Some("conv-btn-1".into()),
            folder_id: Some("inbox".into()),
            subject: "Budget Review".into(),
            from: Some(EmailRecipient {
                name: Some("Alice".into()),
                address: "alice@contoso.com".into(),
            }),
            to_recipients: vec![],
            cc_recipients: vec![],
            bcc_recipients: vec![],
            reply_to: vec![],
            received_at: "2026-11-20T09:00:00Z".into(),
            sent_at: None,
            last_modified_at: None,
            is_read: false,
            is_draft: false,
            flagged: false,
            importance: "normal".into(),
            inference_classification: Some("focused".into()),
            has_attachments: true,
            body_loaded: true,
            preview: "See attached".into(),
            body_html: r#"<p>Latest update</p><div id="divRplyFwdMsg"><p>Older reply</p></div>"#
                .into(),
            body_plain: "Latest update".into(),
            attachments: vec![MailAttachment {
                id: "att-1".into(),
                name: "report.pdf".into(),
                content_type: "application/pdf".into(),
                size: 4096,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            }],
            meeting_request: None,
            web_link: None,
            ..Default::default()
        };
        app.mail_messages.push(msg);
        app.active_mail_id = Some("msg-btn-1".into());
        ui.mail_list_scroll.selected_idx = Some(0);

        let mut terminal = Terminal::new(TestBackend::new(140, 36)).unwrap();
        terminal
            .draw(|frame| {
                let _ = draw(frame, &mut app, &mut ui);
            })
            .unwrap();

        // Status bar & mail reader toolbar buttons must all be registered
        for required in [
            ButtonId::Search,
            ButtonId::Settings,
            ButtonId::Refresh,
            ButtonId::Attachments,
            ButtonId::ExpandQuoted,
        ] {
            assert!(
                ui.hitmap.region_of(HitTarget::Button(required)).is_some(),
                "expected ButtonId::{required:?} in HitMap"
            );
        }

        // Click Search -> opens Search overlay
        let search_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::Search))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: search_r.x,
                row: search_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(
            ui.overlays.last().map(Overlay::kind),
            Some(OverlayKind::Search)
        );
        ui.close_top_overlay();

        // Click Settings -> opens Settings overlay
        let settings_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::Settings))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: settings_r.x,
                row: settings_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(
            ui.overlays.last().map(Overlay::kind),
            Some(OverlayKind::Settings)
        );
        ui.close_top_overlay();

        // Click Attachments -> opens Attachments overlay
        let attach_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::Attachments))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: attach_r.x,
                row: attach_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(
            ui.overlays.last().map(Overlay::kind),
            Some(OverlayKind::Attachments)
        );
        ui.close_top_overlay();

        // Click ExpandQuoted -> toggles expanded_quoted_ids for active mail
        assert!(!app.expanded_quoted_ids.contains("msg-btn-1"));
        let quote_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::ExpandQuoted))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: quote_r.x,
                row: quote_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(app.expanded_quoted_ids.contains("msg-btn-1"));

        // Click Refresh -> dispatches cleanly without opening an overlay or panicking
        let refresh_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::Refresh))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: refresh_r.x,
                row: refresh_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.overlays.is_empty());

        // Compose overlay buttons must ALL be registered & clickable even on an 80-col terminal
        let mut narrow_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        ui.push_overlay(Overlay::mail_compose(MailComposeOverlay::new()));
        narrow_term
            .draw(|frame| {
                let _ = draw(frame, &mut app, &mut ui);
            })
            .unwrap();

        for compose_btn in [
            ButtonId::ComposeSend,
            ButtonId::ComposeAttach,
            ButtonId::ComposeSaveDraft,
            ButtonId::ComposeCancel,
        ] {
            assert!(
                ui.hitmap
                    .region_of(HitTarget::Button(compose_btn))
                    .is_some(),
                "expected ButtonId::{compose_btn:?} in 80-col MailCompose HitMap"
            );
        }

        // Click ComposeSend with empty To -> triggers validation error cleanly
        let send_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::ComposeSend))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: send_r.x,
                row: send_r.y,
            },
            &mut app,
            &mut ui,
        );
        if let Some(Overlay::MailCompose(ref c)) = ui.overlays.last() {
            assert!(c.error.is_some());
        } else {
            panic!("expected MailCompose to remain open with validation error");
        }

        // Click ComposeAttach -> opens FilePicker overlay on top of MailCompose
        let c_attach_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::ComposeAttach))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: c_attach_r.x,
                row: c_attach_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(
            ui.overlays.last().map(Overlay::kind),
            Some(OverlayKind::FilePicker)
        );
        ui.close_top_overlay();

        // Click ComposeSaveDraft -> dispatches cleanly
        let c_draft_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::ComposeSaveDraft))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: c_draft_r.x,
                row: c_draft_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(
            ui.overlays.last().map(Overlay::kind),
            Some(OverlayKind::MailCompose)
        );

        // Click ComposeCancel -> closes MailCompose overlay
        let c_cancel_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::ComposeCancel))
            .unwrap();
        action::dispatch(
            Action::Click {
                column: c_cancel_r.x,
                row: c_cancel_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.overlays.is_empty());

        app.sync_ctrl.request(crate::sync::SyncCommand::Shutdown);
    }

    fn make_ui_test_harness() -> (AppState, UiState) {
        use crate::{
            auth::AuthManager,
            config::AppConfig,
            graph::GraphClient,
            storage::Storage,
            sync::{FocusTarget, SyncController},
        };
        let cfg = AppConfig::default();
        let auth = AuthManager::new(cfg.clone()).unwrap();
        let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let (focus_tx, _) = tokio::sync::watch::channel(FocusTarget::default());
        let (nudge_tx, _) = tokio::sync::mpsc::unbounded_channel();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
        let (ui_tx, _) = tokio::sync::mpsc::unbounded_channel();
        let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        let ui = UiState::from_config(&cfg);
        (app, ui)
    }

    fn sample_mail_msg(id: &str, subj: &str, received_at: &str) -> crate::models::MailMessage {
        crate::models::MailMessage {
            id: id.into(),
            conversation_id: Some(format!("conv-{id}")),
            folder_id: Some("inbox".into()),
            subject: subj.into(),
            received_at: received_at.into(),
            is_read: false,
            body_loaded: true,
            body_plain: format!("Body of {id}\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10\nline 11\nline 12"),
            ..Default::default()
        }
    }

    #[test]
    fn right_click_selects_clicked_item_and_blocks_over_modals() {
        use crate::models::{CalendarEvent, TodoTask};
        use crate::ui::action::Action;
        use crate::ui::overlays::context_menu::ContextTarget;
        use crate::ui::overlays::{Overlay, OverlayKind};
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        ui.group_threads = false;
        app.mail_messages = vec![
            sample_mail_msg("m1", "First", "2026-11-25T10:00:00Z"),
            sample_mail_msg("m2", "Second", "2026-11-25T09:00:00Z"),
        ];
        app.active_mail_id = Some("m1".into());
        ui.mail_list_scroll.selected_idx = Some(0);

        let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();

        // Right-click second mail item -> selects m2 BEFORE building ContextMenu
        let r_m2 = ui.hitmap.region_of(HitTarget::ListItem(1)).unwrap();
        action::dispatch(
            Action::OpenContextMenuAt {
                column: r_m2.x,
                row: r_m2.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(app.active_mail_id.as_deref(), Some("m2"));
        assert_eq!(ui.mail_list_scroll.selected_idx, Some(1));
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ContextMenu(m)) if m.context == ContextTarget::MailItem(1)
        ));

        // Right-click while ContextMenu is open replaces it instead of stacking
        action::dispatch(
            Action::OpenContextMenuAt { column: 5, row: 5 },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.overlays.len(), 1);
        assert_eq!(
            ui.overlays.last().map(Overlay::kind),
            Some(OverlayKind::ContextMenu)
        );
        ui.close_top_overlay();

        // Right-click while a modal (Settings) is open is blocked (no stacking)
        ui.push_overlay(Overlay::settings());
        action::dispatch(
            Action::OpenContextMenuAt {
                column: r_m2.x,
                row: r_m2.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.overlays.len(), 1);
        assert_eq!(
            ui.overlays.last().map(Overlay::kind),
            Some(OverlayKind::Settings)
        );
        ui.close_top_overlay();

        // Calendar right-click selects clicked event
        ui.active_nav_tab = TAB_CALENDAR;
        app.calendar_events = vec![
            CalendarEvent {
                id: "ev1".into(),
                subject: "Standup".into(),
                start_iso: "2026-11-25T09:00:00Z".into(),
                end_iso: "2026-11-25T09:30:00Z".into(),
                ..Default::default()
            },
            CalendarEvent {
                id: "ev2".into(),
                subject: "Design".into(),
                start_iso: "2026-11-25T11:00:00Z".into(),
                end_iso: "2026-11-25T12:00:00Z".into(),
                ..Default::default()
            },
        ];
        app.active_event_id = Some("ev1".into());
        ui.cal_list_scroll.selected_idx = Some(0);
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let r_ev2 = ui.hitmap.region_of(HitTarget::ListItem(1)).unwrap();
        action::dispatch(
            Action::OpenContextMenuAt {
                column: r_ev2.x,
                row: r_ev2.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(app.active_event_id.as_deref(), Some("ev2"));
        assert_eq!(ui.cal_list_scroll.selected_idx, Some(1));
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ContextMenu(m)) if m.context == ContextTarget::CalendarEvent(1)
        ));
        ui.close_top_overlay();

        // Tasks right-click on TodoCheckbox selects clicked task and opens Task Menu (not Global)
        ui.active_nav_tab = TAB_TASKS;
        app.todo_tasks = vec![
            TodoTask {
                id: "t1".into(),
                list_id: "l1".into(),
                title: "Task 1".into(),
                status: "notStarted".into(),
                importance: "normal".into(),
                body_plain: None,
                due_date_iso: None,
                reminder_iso: None,
                completed_at: None,
                created_at: None,
                updated_at: None,
            },
            TodoTask {
                id: "t2".into(),
                list_id: "l1".into(),
                title: "Task 2".into(),
                status: "notStarted".into(),
                importance: "high".into(),
                body_plain: None,
                due_date_iso: None,
                reminder_iso: None,
                completed_at: None,
                created_at: None,
                updated_at: None,
            },
        ];
        app.active_todo_task_id = Some("t1".into());
        ui.todo_list_scroll.selected_idx = Some(0);
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let r_cb2 = ui.hitmap.region_of(HitTarget::TodoCheckbox(1)).unwrap();
        action::dispatch(
            Action::OpenContextMenuAt {
                column: r_cb2.x,
                row: r_cb2.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(app.active_todo_task_id.as_deref(), Some("t2"));
        assert_eq!(ui.todo_list_scroll.selected_idx, Some(1));
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ContextMenu(m)) if m.context == ContextTarget::TodoTask(1)
        ));
    }

    #[test]
    fn backdrop_click_on_mail_compose_stashes_draft() {
        use crate::ui::action::Action;
        use crate::ui::overlays::mail_compose::MailComposeOverlay;
        use crate::ui::overlays::Overlay;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        let mut compose = MailComposeOverlay::new();
        compose.to = "alice@contoso.com".into();
        compose.subject = "Important Draft".into();
        compose.body.insert_str("Do not lose this body!");
        let draft_key = compose.mode.draft_key();
        ui.push_overlay(Overlay::mail_compose(compose));

        let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();

        // Click at (0, 0) outside the centered compose modal
        action::dispatch(Action::Click { column: 0, row: 0 }, &mut app, &mut ui);
        assert!(
            ui.overlays.is_empty(),
            "backdrop click should close compose"
        );
        let saved = app
            .draft_store
            .get_mail(&draft_key)
            .expect("unsent draft must be stashed on backdrop click");
        assert_eq!(saved.subject, "Important Draft");
        assert_eq!(saved.body, "Do not lose this body!");
    }

    #[test]
    fn event_form_field_clicks_focus_without_advancing_and_cancel_does_not_create() {
        use crate::ui::action::Action;
        use crate::ui::overlays::event_form::EventFormOverlay;
        use crate::ui::overlays::{Overlay, OverlayOutcome};
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        let mut form = EventFormOverlay::new();
        form.subject = "Quarterly Sync".into();
        form.start = "2026-11-26 10:00".into();
        form.end = "2026-11-26 11:00".into();
        form.field = 2;

        // Ctrl+S (SaveDraft) submits the form cleanly
        let save_outcome = form.clone().handle(&Action::SaveDraft);
        assert!(matches!(
            save_outcome,
            OverlayOutcome::CloseAndDispatch(Action::CreateCalendarEvent(_))
        ));

        ui.push_overlay(Overlay::EventForm(form));
        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();

        // Click field 0 (Subject) -> focuses field 0 and does NOT advance to 1
        let f0 = ui
            .hitmap
            .region_of(HitTarget::OverlayItem { index: 0 })
            .unwrap();
        action::dispatch(
            Action::Click {
                column: f0.x,
                row: f0.y,
            },
            &mut app,
            &mut ui,
        );
        if let Some(Overlay::EventForm(ref ef)) = ui.overlays.last() {
            assert_eq!(ef.field, 0, "clicking Subject must keep focus on field 0");
        } else {
            panic!("EventForm should stay open");
        }

        // Click field 4 (Location) -> focuses field 4 and does NOT advance to 5
        let f4 = ui
            .hitmap
            .region_of(HitTarget::OverlayItem { index: 4 })
            .unwrap();
        action::dispatch(
            Action::Click {
                column: f4.x,
                row: f4.y,
            },
            &mut app,
            &mut ui,
        );
        if let Some(Overlay::EventForm(ref ef)) = ui.overlays.last() {
            assert_eq!(ef.field, 4, "clicking Location must keep focus on field 4");
        } else {
            panic!("EventForm should stay open");
        }

        // Submit and Cancel must be two distinct buttons; Cancel closes without creating an event
        let submit_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::EventFormSubmit))
            .expect("EventFormSubmit button registered");
        let cancel_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::EventFormCancel))
            .expect("EventFormCancel button registered");
        assert!(submit_r.x + submit_r.width <= cancel_r.x);

        action::dispatch(
            Action::Click {
                column: cancel_r.x,
                row: cancel_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(
            ui.overlays.is_empty(),
            "clicking Cancel must close EventForm"
        );
        assert!(
            app.calendar_events.is_empty(),
            "clicking Cancel must never create an event"
        );
    }

    #[test]
    fn sidebar_calendar_today_and_tasks_pills_never_toggle_mail_unread() {
        use crate::ui::action::Action;
        use crate::ui::app::CalendarRangeFilter;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();

        // Calendar tab: [Today] pill jumps to Today and does NOT touch mail_unread_only
        ui.active_nav_tab = TAB_CALENDAR;
        ui.cal_range = CalendarRangeFilter::AllUpcoming;
        ui.mail_unread_only = false;
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let today_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::CalendarToday))
            .expect("[Today] pill registered as CalendarToday");
        action::dispatch(
            Action::Click {
                column: today_r.x,
                row: today_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.cal_range, CalendarRangeFilter::Today);
        assert!(!ui.mail_unread_only);

        // Tasks tab: [Tasks] pill toggles todo_hide_completed and does NOT touch mail_unread_only
        ui.active_nav_tab = TAB_TASKS;
        ui.todo_hide_completed = false;
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let tasks_r = ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::TodoFilterToggle))
            .expect("[Tasks] pill registered as TodoFilterToggle");
        action::dispatch(
            Action::Click {
                column: tasks_r.x,
                row: tasks_r.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.todo_hide_completed);
        assert!(!ui.mail_unread_only);
    }

    #[test]
    fn fullscreen_reader_clears_stale_list_area_and_pane_clicks_focus_panes() {
        use crate::ui::action::Action;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        app.mail_messages = vec![
            sample_mail_msg("m1", "Long email", "2026-11-25T10:00:00Z"),
            sample_mail_msg("m2", "Second email", "2026-11-25T09:00:00Z"),
        ];
        app.mail_messages[0].body_plain = (0..60)
            .map(|i| format!("Paragraph line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.active_mail_id = Some("m1".into());
        ui.mail_list_scroll.selected_idx = Some(0);

        // First draw Wide (populates mail_list_scroll.area)
        let mut wide = Terminal::new(TestBackend::new(140, 32)).unwrap();
        wide.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        assert!(ui.mail_list_scroll.area.height > 0);
        let reader_area = ui.mail_read_scroll.area;
        let list_area = ui.mail_list_scroll.area;
        let nav_area = ui.nav_area;

        // Clicking inside Reading pane focuses Focus::Reader; empty List/Nav focus List/Nav
        ui.set_focus(Focus::List);
        action::dispatch(
            Action::Click {
                column: reader_area.x + 2,
                row: reader_area.bottom().saturating_sub(1),
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus(), Focus::Reader);

        action::dispatch(
            Action::Click {
                column: nav_area.x + 1,
                row: nav_area.bottom().saturating_sub(1),
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus(), Focus::Nav);

        action::dispatch(
            Action::Click {
                column: list_area.x + 1,
                row: list_area.bottom().saturating_sub(1),
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus(), Focus::List);

        // Switch to Medium fullscreen -> plan.list is None -> stale mail_list_scroll.area MUST be cleared!
        ui.medium_reader_fullscreen = true;
        let mut medium = Terminal::new(TestBackend::new(100, 24)).unwrap();
        medium
            .draw(|f| {
                let _ = draw(f, &mut app, &mut ui);
            })
            .unwrap();
        assert_eq!(ui.mail_list_scroll.area, Rect::default());
        assert!(ui.mail_read_scroll.area.height > 0);

        // Wheel scroll over upper reader area scrolls mail_read_scroll instead of changing mail list selection
        let rx = ui.mail_read_scroll.area.x + 2;
        let ry = ui.mail_read_scroll.area.y + 1;
        action::dispatch(
            Action::MouseScroll {
                delta: 3,
                column: rx,
                row: ry,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(app.active_mail_id.as_deref(), Some("m1"));
        assert!(ui.mail_read_scroll.offset > 0);
    }

    #[test]
    fn overlay_scroll_windowing_for_settings_context_menu_event_form_help_and_compose() {
        use crate::ui::action::Action;
        use crate::ui::overlays::context_menu::ContextTarget;
        use crate::ui::overlays::event_form::EventFormOverlay;
        use crate::ui::overlays::mail_compose::MailComposeOverlay;
        use crate::ui::overlays::settings::SettingsState;
        use crate::ui::overlays::Overlay;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        let mut short = Terminal::new(TestBackend::new(80, 9)).unwrap();

        // Settings scroll window keeps item 11 visible & clickable in short terminal
        let settings = SettingsState { selected: 11 };
        ui.push_overlay(Overlay::Settings(settings));
        short
            .draw(|f| {
                let _ = draw(f, &mut app, &mut ui);
            })
            .unwrap();
        assert!(ui
            .hitmap
            .region_of(HitTarget::OverlayItem { index: 11 })
            .is_some());
        ui.close_top_overlay();

        // ContextMenu scroll window keeps last item visible & clickable in short terminal
        let mut menu = app.build_context_menu(ContextTarget::Global, (0, 0));
        let last_idx = menu.items.len() - 1;
        menu.selected = last_idx;
        ui.push_overlay(Overlay::ContextMenu(menu));
        short
            .draw(|f| {
                let _ = draw(f, &mut app, &mut ui);
            })
            .unwrap();
        assert!(ui
            .hitmap
            .region_of(HitTarget::OverlayItem { index: last_idx })
            .is_some());
        ui.close_top_overlay();

        // EventForm scroll window keeps field 6 visible + buttons pinned at bottom in short terminal
        let mut form = EventFormOverlay::new();
        form.field = 6;
        ui.push_overlay(Overlay::EventForm(form));
        short
            .draw(|f| {
                let _ = draw(f, &mut app, &mut ui);
            })
            .unwrap();
        assert!(ui
            .hitmap
            .region_of(HitTarget::OverlayItem { index: 6 })
            .is_some());
        assert!(ui
            .hitmap
            .region_of(HitTarget::Button(ButtonId::EventFormCancel))
            .is_some());
        ui.close_top_overlay();

        // HelpOverlay scrolls down with MouseScroll in short terminal
        ui.push_overlay(Overlay::help());
        short
            .draw(|f| {
                let _ = draw(f, &mut app, &mut ui);
            })
            .unwrap();
        action::dispatch(
            Action::MouseScroll {
                delta: 3,
                column: 10,
                row: 4,
            },
            &mut app,
            &mut ui,
        );
        if let Some(Overlay::Help(h)) = ui.overlays.last() {
            assert!(h.max_scroll > 0);
            assert!(h.scroll > 0);
        } else {
            panic!("expected Help overlay");
        }
        ui.close_top_overlay();

        // MailComposeOverlay body scrolls up with MouseScroll
        let mut compose = MailComposeOverlay::new();
        compose.field = 4;
        compose.body.load_text(
            &(0..30)
                .map(|i| format!("Compose line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        ui.push_overlay(Overlay::mail_compose(compose));
        let mut medium = Terminal::new(TestBackend::new(80, 18)).unwrap();
        medium
            .draw(|f| {
                let _ = draw(f, &mut app, &mut ui);
            })
            .unwrap();
        let before_off = match ui.overlays.last() {
            Some(Overlay::MailCompose(c)) => c.body.scroll_offset,
            _ => unreachable!(),
        };
        assert!(before_off > 0);
        action::dispatch(
            Action::MouseScroll {
                delta: -3,
                column: 20,
                row: 10,
            },
            &mut app,
            &mut ui,
        );
        let after_off = match ui.overlays.last() {
            Some(Overlay::MailCompose(c)) => c.body.scroll_offset,
            _ => unreachable!(),
        };
        assert!(
            after_off < before_off,
            "compose body wheel-up must scroll offset up"
        );
    }

    #[test]
    fn theme_picker_mouse_hover_filter_preview_confirm_and_cancel() {
        use crate::ui::action::Action;
        use crate::ui::overlays::{Overlay, OverlayKind};
        use ratatui::{backend::TestBackend, Terminal};

        let _lock = crate::config::TEST_ENV_LOCK.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_string_lossy().to_string();
        let _env = crate::config::EnvVarGuard::set(&[
            ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
            ("NO_COLOR", None),
        ]);

        let (mut app, mut ui) = make_ui_test_harness();
        let orig_theme = ui.theme.clone();
        let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();

        action::dispatch(
            Action::OpenOverlay(OverlayKind::ThemePicker),
            &mut app,
            &mut ui,
        );
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        assert!(
            ui.theme_picker_layout.row_rects.len() >= 2,
            "expected at least 2 theme rows in ThemePickerLayout"
        );

        // Hover over second visible row updates theme_picker_hover
        let (target_idx, target_rect) = ui.theme_picker_layout.row_rects[1];
        assert!(action::handle_mouse_move(
            target_rect.x + 1,
            target_rect.y,
            &mut ui
        ));
        assert_eq!(ui.theme_picker_hover, Some(target_idx));

        // Clicking the filter bar activates typing mode
        let filter_r = ui.theme_picker_layout.filter_area;
        action::dispatch(
            Action::Click {
                column: filter_r.x + 1,
                row: filter_r.y,
            },
            &mut app,
            &mut ui,
        );
        match ui.overlays.last() {
            Some(Overlay::ThemePicker(p)) => assert!(p.filter_active),
            other => panic!("expected ThemePicker overlay, got {other:?}"),
        }

        // Single-clicking an unselected row live-previews that theme
        let other_row = ui
            .theme_picker_layout
            .row_rects
            .iter()
            .copied()
            .find(|(idx, _)| match ui.overlays.last() {
                Some(Overlay::ThemePicker(p)) => p.selected != *idx,
                _ => false,
            })
            .expect("expected at least one unselected theme row");
        action::dispatch(
            Action::Click {
                column: other_row.1.x + 1,
                row: other_row.1.y,
            },
            &mut app,
            &mut ui,
        );
        match ui.overlays.last() {
            Some(Overlay::ThemePicker(p)) => assert_eq!(p.selected, other_row.0),
            other => panic!("expected ThemePicker still open after first click, got {other:?}"),
        }

        // Clicking outside modal cancels and reverts to the original theme
        action::dispatch(Action::Click { column: 0, row: 0 }, &mut app, &mut ui);
        assert!(ui.overlays.is_empty());
        assert_eq!(ui.theme.bg_canvas, orig_theme.bg_canvas);
        assert_eq!(ui.theme_picker_hover, None);

        // Re-open, click a row to preview, then click same selected row to confirm
        action::dispatch(
            Action::OpenOverlay(OverlayKind::ThemePicker),
            &mut app,
            &mut ui,
        );
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let pick_row = ui
            .theme_picker_layout
            .row_rects
            .iter()
            .copied()
            .find(|(idx, _)| match ui.overlays.last() {
                Some(Overlay::ThemePicker(p)) => p.selected != *idx,
                _ => false,
            })
            .expect("expected unselected row");
        action::dispatch(
            Action::Click {
                column: pick_row.1.x + 1,
                row: pick_row.1.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
        action::dispatch(
            Action::Click {
                column: pick_row.1.x + 1,
                row: pick_row.1.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(
            ui.overlays.is_empty(),
            "clicking selected theme row must confirm and close modal"
        );
        assert!(ui.active_theme_name.is_some());
    }

    #[test]
    fn image_preview_toolbar_mouse_pills_drive_navigation_zoom_and_protocol() {
        use crate::models::MailAttachment;
        use crate::ui::action::Action;
        use crate::ui::overlays::image_preview::ImagePreviewOverlay;
        use crate::ui::overlays::Overlay;
        use ratatui::{backend::TestBackend, Terminal};

        let _lock = crate::config::TEST_ENV_LOCK.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_string_lossy().to_string();
        let _env = crate::config::EnvVarGuard::set(&[
            ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
            ("NO_COLOR", None),
        ]);

        let (mut app, mut ui) = make_ui_test_harness();
        let mut msg = sample_mail_msg("img-1", "Screenshots", "2026-11-25T10:00:00Z");
        msg.attachments = vec![
            MailAttachment {
                id: "a1".into(),
                name: "one.png".into(),
                content_type: "image/png".into(),
                size: 100,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            },
            MailAttachment {
                id: "a2".into(),
                name: "two.png".into(),
                content_type: "image/png".into(),
                size: 100,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            },
        ];
        let overlay = ImagePreviewOverlay::from_mail_message(&msg, None).unwrap();
        ui.push_overlay(Overlay::ImagePreview(overlay));

        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();

        for btn in [
            ButtonId::ImgPrev,
            ButtonId::ImgNext,
            ButtonId::ImgZoomOut,
            ButtonId::ImgZoomIn,
            ButtonId::ImgZoomFit,
            ButtonId::ImgProtocol,
        ] {
            assert!(
                ui.hitmap.region_of(HitTarget::Button(btn)).is_some(),
                "expected ImagePreview toolbar pill {btn:?} in hitmap"
            );
        }

        let click_btn = |btn: ButtonId, app: &mut AppState, ui: &mut UiState| {
            let r = ui
                .hitmap
                .region_of(HitTarget::Button(btn))
                .expect("pill region");
            action::dispatch(
                Action::Click {
                    column: r.x,
                    row: r.y,
                },
                app,
                ui,
            );
        };

        click_btn(ButtonId::ImgNext, &mut app, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ImagePreview(p)) if p.index == 1
        ));
        click_btn(ButtonId::ImgPrev, &mut app, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ImagePreview(p)) if p.index == 0
        ));

        click_btn(ButtonId::ImgZoomIn, &mut app, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ImagePreview(p)) if p.zoom_pct == 125
        ));
        click_btn(ButtonId::ImgZoomIn, &mut app, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ImagePreview(p)) if p.zoom_pct == 150
        ));
        click_btn(ButtonId::ImgZoomFit, &mut app, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ImagePreview(p)) if p.zoom_pct == 100
        ));
        click_btn(ButtonId::ImgZoomOut, &mut app, &mut ui);
        assert!(matches!(
            ui.overlays.last(),
            Some(Overlay::ImagePreview(p)) if p.zoom_pct == 75
        ));

        let prev_proto = ui.graphics_caps.protocol;
        click_btn(ButtonId::ImgProtocol, &mut app, &mut ui);
        assert_ne!(ui.graphics_caps.protocol, prev_proto);
    }

    #[test]
    fn drag_selection_highlights_extracts_osc52_and_toasts() {
        use crate::ui::action::Action;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        let mut msg = sample_mail_msg("sel-1", "Hello Drag Selection", "2026-11-25T10:00:00Z");
        msg.body_html = "<p>Copy this exact phrase from the reader</p>".into();
        msg.body_plain = "Copy this exact phrase from the reader".into();
        app.mail_messages = vec![msg];
        app.active_mail_id = Some("sel-1".into());
        ui.mail_list_scroll.selected_idx = Some(0);

        let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let reader = ui.mail_read_scroll.area;
        assert!(reader.width >= 20 && reader.height >= 4);

        // Press inside reader -> enters Pending
        let start_col = reader.x + 2;
        let start_row = reader.y;
        action::dispatch(
            Action::Click {
                column: start_col,
                row: start_row,
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.drag_selection.is_pending());

        // 1-cell jitter stays Pending
        action::dispatch(
            Action::MouseDrag {
                column: start_col + 1,
                row: start_row,
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.drag_selection.is_pending());

        // Drag >= 2 cells activates selection and renders REVERSED highlight
        let end_col = start_col + 12;
        action::dispatch(
            Action::MouseDrag {
                column: end_col,
                row: start_row,
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.drag_selection.is_active());

        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
            ui.last_frame_buf = Some(f.buffer_mut().clone());
        })
        .unwrap();
        assert!(
            term.backend().buffer()[(start_col, start_row)]
                .modifier
                .contains(Modifier::REVERSED),
            "expected REVERSED selection highlight on dragged cells"
        );

        // Release extracts text, queues OSC 52 sequence, and shows copied toast
        action::dispatch(
            Action::MouseUp {
                column: end_col,
                row: start_row,
            },
            &mut app,
            &mut ui,
        );
        assert!(!ui.drag_selection.is_active());
        assert!(!ui.drag_selection.is_pending());
        let osc52 = ui.osc52_pending.take().expect("expected OSC 52 sequence");
        assert!(
            osc52.contains("]52;c;"),
            "unexpected OSC 52 payload: {osc52}"
        );
        let toast_msg = ui
            .toasts
            .current()
            .map(|t| t.message.as_str())
            .unwrap_or("");
        assert!(
            toast_msg.starts_with("Copied selection ("),
            "unexpected toast: {toast_msg}"
        );
    }

    #[test]
    fn click_tracker_double_click_across_mail_calendar_tasks_and_file_picker() {
        use crate::models::{CalendarEvent, TodoList, TodoTask};
        use crate::ui::action::Action;
        use crate::ui::overlays::file_picker::FilePickerOverlay;
        use crate::ui::overlays::Overlay;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        app.mail_messages = vec![sample_mail_msg("m1", "Mail One", "2026-11-25T10:00:00Z")];
        app.active_mail_id = Some("m1".into());
        app.calendar_events = vec![CalendarEvent {
            id: "ev1".into(),
            subject: "Standup".into(),
            start_iso: "2026-11-25T09:00:00".into(),
            end_iso: "2026-11-25T09:30:00".into(),
            time_zone: "UTC".into(),
            ..Default::default()
        }];
        app.todo_lists = vec![TodoList {
            id: "tl1".into(),
            display_name: "Tasks".into(),
            wellknown_list_name: Some("defaultList".into()),
            is_owner: true,
            is_shared: false,
        }];
        app.active_todo_list_id = Some("tl1".into());
        app.todo_tasks = vec![TodoTask {
            id: "tk1".into(),
            list_id: "tl1".into(),
            title: "Ship Wave M1".into(),
            status: "notStarted".into(),
            importance: "normal".into(),
            body_plain: None,
            due_date_iso: None,
            reminder_iso: None,
            completed_at: None,
            created_at: None,
            updated_at: None,
        }];

        let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();

        // 1. Mail: single click keeps Focus::List, double click activates Focus::Reader
        ui.active_nav_tab = TAB_MAIL;
        ui.set_focus(Focus::List);
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let mail_row = ui
            .hitmap
            .region_of(HitTarget::ListItem(0))
            .expect("mail row");
        ui.clicks.reset();
        action::dispatch(
            Action::Click {
                column: mail_row.x + 2,
                row: mail_row.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus(), Focus::List);
        action::dispatch(
            Action::Click {
                column: mail_row.x + 2,
                row: mail_row.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus(), Focus::Reader);

        // 2. Calendar: single click selects, double click focuses Focus::Reader
        ui.active_nav_tab = TAB_CALENDAR;
        ui.set_focus(Focus::List);
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let cal_row = ui
            .hitmap
            .region_of(HitTarget::ListItem(0))
            .expect("calendar row");
        ui.clicks.reset();
        action::dispatch(
            Action::Click {
                column: cal_row.x + 2,
                row: cal_row.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus(), Focus::List);
        action::dispatch(
            Action::Click {
                column: cal_row.x + 2,
                row: cal_row.y,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus(), Focus::Reader);

        // 3. Tasks: single click selects without toggling, double click toggles completion
        ui.active_nav_tab = TAB_TASKS;
        ui.set_focus(Focus::List);
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let task_row = ui
            .hitmap
            .region_of(HitTarget::ListItem(0))
            .expect("task row");
        ui.clicks.reset();
        // Click past the [ ] checkbox (which is at x+1..x+4) so we hit ListItem(0)
        let click_x = task_row.x + 8;
        action::dispatch(
            Action::Click {
                column: click_x,
                row: task_row.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(!app.todo_tasks[0].is_completed());
        action::dispatch(
            Action::Click {
                column: click_x,
                row: task_row.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(app.todo_tasks[0].is_completed());

        // 4. FilePicker: single click selects directory without descending, double click descends
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();
        ui.push_overlay(Overlay::FilePicker(FilePickerOverlay::new_in_dir(
            root.path().to_path_buf(),
        )));
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let fp_row = ui
            .hitmap
            .region_of(HitTarget::OverlayItem { index: 0 })
            .expect("file picker dir row");
        ui.clicks.reset();
        action::dispatch(
            Action::Click {
                column: fp_row.x + 2,
                row: fp_row.y,
            },
            &mut app,
            &mut ui,
        );
        match ui.overlays.last() {
            Some(Overlay::FilePicker(fp)) => assert_eq!(fp.current_dir, root.path()),
            other => panic!("expected FilePicker still in root, got {other:?}"),
        }
        action::dispatch(
            Action::Click {
                column: fp_row.x + 2,
                row: fp_row.y,
            },
            &mut app,
            &mut ui,
        );
        match ui.overlays.last() {
            Some(Overlay::FilePicker(fp)) => assert_eq!(fp.current_dir, sub),
            other => panic!("expected FilePicker descended into sub, got {other:?}"),
        }
    }

    #[test]
    fn pane_divider_drag_resizes_nav_and_list_with_clamping() {
        use crate::ui::action::Action;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        assert_eq!(ui.nav_area.width, 24);
        assert_eq!(ui.mail_list_scroll.area.width, 42);

        // Drag Nav/List divider right by 6 columns
        let nav_div = ui
            .hitmap
            .region_of(HitTarget::PaneDivider(DividerId::NavList))
            .expect("NavList divider hit target");
        let start_x = nav_div.x;
        action::dispatch(
            Action::Click {
                column: start_x,
                row: nav_div.y + 2,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.divider_drag.active_id(), Some(DividerId::NavList));
        action::dispatch(
            Action::MouseDrag {
                column: start_x + 6,
                row: nav_div.y + 2,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.nav_width_override, Some(30));
        // Drag far left clamps to minimum 16
        action::dispatch(
            Action::MouseDrag {
                column: 0,
                row: nav_div.y + 2,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.nav_width_override, Some(16));
        action::dispatch(
            Action::MouseUp {
                column: 0,
                row: nav_div.y + 2,
            },
            &mut app,
            &mut ui,
        );
        assert!(!ui.divider_drag.is_dragging());

        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        assert_eq!(ui.nav_area.width, 16);

        // Drag List/Reader divider wider by 8 columns
        let list_div = ui
            .hitmap
            .region_of(HitTarget::PaneDivider(DividerId::ListReader))
            .expect("ListReader divider hit target");
        let prev_list_w = ui.mail_list_scroll.area.width;
        action::dispatch(
            Action::Click {
                column: list_div.x,
                row: list_div.y + 2,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.divider_drag.active_id(), Some(DividerId::ListReader));
        action::dispatch(
            Action::MouseDrag {
                column: list_div.x + 8,
                row: list_div.y + 2,
            },
            &mut app,
            &mut ui,
        );
        action::dispatch(
            Action::MouseUp {
                column: list_div.x + 8,
                row: list_div.y + 2,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.list_width_override, Some(prev_list_w + 8));
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        assert_eq!(ui.mail_list_scroll.area.width, prev_list_w + 8);
    }

    #[test]
    fn scrollbar_track_click_and_thumb_drag_scroll_mail_reader() {
        use crate::ui::action::Action;
        use ratatui::{backend::TestBackend, Terminal};

        let (mut app, mut ui) = make_ui_test_harness();
        let mut msg = sample_mail_msg("long-1", "Long Thread", "2026-11-25T10:00:00Z");
        msg.body_plain = (0..120)
            .map(|i| format!("Body paragraph line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        msg.body_html = String::new();
        app.mail_messages = vec![msg];
        app.active_mail_id = Some("long-1".into());
        ui.mail_list_scroll.selected_idx = Some(0);

        let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();

        let (sb_rect, geom) = ui
            .hitmap
            .regions()
            .find_map(|(r, t)| match *t {
                HitTarget::Scrollbar {
                    id: ScrollbarId::MailReader,
                    geom,
                } => Some((*r, geom)),
                _ => None,
            })
            .expect("expected MailReader Scrollbar in hitmap");
        assert!(geom.is_scrollable());

        // Click track below thumb -> PageDown
        action::dispatch(
            Action::Click {
                column: sb_rect.x,
                row: sb_rect.bottom().saturating_sub(1),
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.mail_read_scroll.offset > 0);

        // Re-draw, grab thumb, drag to bottom, release
        term.draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
        let geom2 = ui
            .hitmap
            .regions()
            .find_map(|(_, t)| match *t {
                HitTarget::Scrollbar {
                    id: ScrollbarId::MailReader,
                    geom,
                } => Some(geom),
                _ => None,
            })
            .expect("expected updated MailReader Scrollbar");
        action::dispatch(
            Action::Click {
                column: geom2.track.x,
                row: geom2.thumb_top,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.scrollbar_drag.active_id(), Some(ScrollbarId::MailReader));
        action::dispatch(
            Action::MouseDrag {
                column: geom2.track.x,
                row: geom2.track.bottom().saturating_sub(1),
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.mail_read_scroll.offset, geom2.max_scroll());
        action::dispatch(
            Action::MouseUp {
                column: geom2.track.x,
                row: geom2.track.bottom().saturating_sub(1),
            },
            &mut app,
            &mut ui,
        );
        assert!(!ui.scrollbar_drag.is_dragging());
    }

    #[test]
    fn alt_m_toggles_mouse_capture_and_clears_active_state() {
        use crate::ui::action::Action;
        use crate::ui::keymap::Keymap;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let map = Keymap::default_outlook();
        assert_eq!(
            map.resolve(
                Focus::List,
                KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)
            ),
            Some(Action::ToggleMouseCapture)
        );

        let (mut app, mut ui) = make_ui_test_harness();
        assert!(ui.hover.capture_enabled);
        ui.hover.set_coords(10, 10);
        action::dispatch(Action::ToggleMouseCapture, &mut app, &mut ui);
        assert!(!ui.hover.capture_enabled);
        assert_eq!(ui.hover.pos, None);
        assert!(ui.mouse_capture_sync_needed);

        ui.mouse_capture_sync_needed = false;
        action::dispatch(Action::ToggleMouseCapture, &mut app, &mut ui);
        assert!(ui.hover.capture_enabled);
        assert!(ui.mouse_capture_sync_needed);
    }
}
