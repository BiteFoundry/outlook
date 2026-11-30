//! 3-tier responsive 3-pane layout calculation (Wide, Medium, Narrow, and zoomed single-pane).

use ratatui::layout::{Constraint, Direction, Layout, Rect};

use crate::ui::app::{Focus, NarrowPane};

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
