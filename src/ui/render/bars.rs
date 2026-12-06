//! Chrome bars (narrow compact switcher, bottom status bar) and floating toasts.

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::ui::{
    app::{AppState, Focus, NarrowPane, UiState},
    chrome::truncate_width,
    hitmap::{ButtonId, HitMap, HitTarget},
    nav_pane::{TAB_CALENDAR, TAB_TASKS},
    toast::ToastKind,
};

type StatusSegment<'a> = (&'a str, Option<ButtonId>);

pub(super) fn draw_compact_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bar_bg = ui.theme.bar_surface_bg();
    let tonal = ui.theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    let bar_style = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default().bg(bar_bg).fg(ui.theme.fg_primary)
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
    let right_buttons: &[(&str, Option<ButtonId>)] = if tonal {
        &[
            (" / ", Some(ButtonId::Search)),
            (" ", None),
            (" Ctrl+K ", Some(ButtonId::CommandPalette)),
            (" ", None),
            (
                " +New ",
                Some(match ui.active_nav_tab {
                    TAB_CALENDAR => ButtonId::NewEvent,
                    TAB_TASKS => ButtonId::NewTodoTask,
                    _ => ButtonId::NewMail,
                }),
            ),
        ]
    } else {
        &[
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
        ]
    };
    let right_w: u16 = right_buttons.iter().map(|(s, _)| s.width() as u16).sum();
    if x + 1 + right_w <= area.right() {
        let pad = (area.right() - x - right_w) as usize;
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), bar_style));
            x = x.saturating_add(pad as u16);
        }
        let btn_style = if ui.theme.no_color {
            Style::default().add_modifier(Modifier::UNDERLINED)
        } else if tonal {
            ui.theme.surface_pill_label_style(false)
        } else {
            Style::default().fg(ui.theme.accent_soft).bg(bar_bg)
        };
        for (label, btn_opt) in right_buttons {
            let w = label.width() as u16;
            let st = if btn_opt.is_some() {
                btn_style
            } else {
                bar_style
            };
            spans.push(Span::styled((*label).to_string(), st));
            if let Some(btn) = btn_opt {
                hitmap.add_line(x, area.y, w, HitTarget::Button(*btn));
            }
            x = x.saturating_add(w);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(bar_style), area);
}

fn status_mode_badge(ui: &UiState, focus: Focus, zoomed: bool) -> &'static str {
    let tonal = ui.theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    if zoomed {
        if ui.icons.is_ascii() {
            match ui.zoomed_pane.unwrap_or(focus) {
                Focus::Nav => " [NAV|ZOOM] ",
                Focus::List => " [LIST|ZOOM] ",
                Focus::Reader | Focus::Overlay => " [READ|ZOOM] ",
            }
        } else if tonal {
            match ui.zoomed_pane.unwrap_or(focus) {
                Focus::Nav => " NAV·ZOOM ",
                Focus::List => " LIST·ZOOM ",
                Focus::Reader | Focus::Overlay => " READ·ZOOM ",
            }
        } else {
            match ui.zoomed_pane.unwrap_or(focus) {
                Focus::Nav => " [NAV·ZOOM] ",
                Focus::List => " [LIST·ZOOM] ",
                Focus::Reader | Focus::Overlay => " [READ·ZOOM] ",
            }
        }
    } else if tonal {
        match focus {
            Focus::Nav => " NAV ",
            Focus::List => " LIST ",
            Focus::Reader => " READ ",
            Focus::Overlay => " MODAL ",
        }
    } else {
        match focus {
            Focus::Nav => " [NAV] ",
            Focus::List => " [LIST] ",
            Focus::Reader => " [READ] ",
            Focus::Overlay => " [MODAL] ",
        }
    }
}

fn status_context_label(app: &AppState, ui: &UiState, sep: &str) -> String {
    match ui.active_nav_tab {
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
    }
}

fn status_right_segments<'a>(
    focus: Focus,
    active_nav_tab: usize,
    density_hint: &'a str,
    sep: &'static str,
    zoomed: bool,
) -> (
    Vec<StatusSegment<'a>>,
    Vec<StatusSegment<'a>>,
    Vec<StatusSegment<'a>>,
) {
    let mut full_segments: Vec<StatusSegment<'a>> = match (focus, active_nav_tab) {
        (Focus::Overlay, _) => vec![("↑↓ Select · Enter Confirm · Esc Close ", None)],
        (_, TAB_CALENDAR) => vec![
            ("1-3 Tab · n New · a/M/x RSVP · ", None),
            ("/ Search", Some(ButtonId::Search)),
            (" · ", None),
            (density_hint, Some(ButtonId::DensityToggle)),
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
            (density_hint, Some(ButtonId::DensityToggle)),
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

    let mut compact_segments: Vec<StatusSegment<'a>> = match focus {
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

    let mut mini_segments: Vec<StatusSegment<'a>> = match focus {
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

    (full_segments, compact_segments, mini_segments)
}

pub(super) fn draw_status_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bar_bg = ui.theme.bar_surface_bg();
    let bar_style = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default().bg(bar_bg).fg(ui.theme.fg_primary)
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
    let mode_badge = status_mode_badge(ui, focus, zoomed);
    let sep = if ui.icons.is_ascii() { " | " } else { " · " };
    let context_label = status_context_label(app, ui, sep);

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

    let density_hint = if focus == Focus::Reader {
        format!("Ctrl+D {}", ui.density.label())
    } else {
        format!("{} density", ui.density.label())
    };
    let (full_segments, compact_segments, mini_segments) =
        status_right_segments(focus, ui.active_nav_tab, density_hint.as_str(), sep, zoomed);

    let badge_w = mode_badge.width() as u16;
    let sync_tag = format!("{sync_glyph}{sync_tail}");
    let left_rest = format!(" {account_label}{context_label}{sep}{sync_tag}{task_note}");
    let full_left_w = badge_w + left_rest.width() as u16;

    let seg_width =
        |segs: &[StatusSegment<'_>]| -> u16 { segs.iter().map(|(s, _)| s.width() as u16).sum() };
    let full_right_w = seg_width(&full_segments);
    let compact_right_w = seg_width(&compact_segments);
    let mini_right_w = seg_width(&mini_segments);

    let chosen_right: &[StatusSegment<'_>] = if full_left_w + 2 + full_right_w <= area.width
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
    } else if ui.theme.supports_tonal_surfaces() && !ui.icons.is_ascii() {
        ui.theme.surface_keycap_style(false)
    } else {
        Style::default()
            .fg(ui.theme.accent)
            .bg(bar_bg)
            .add_modifier(Modifier::BOLD)
    };
    let hint_style = if ui.theme.no_color {
        ui.theme.muted_style()
    } else {
        Style::default().fg(ui.theme.fg_secondary).bg(bar_bg)
    };

    let mut spans = vec![Span::styled(mode_badge, badge_style)];
    push_status_left_spans(
        &mut spans,
        area,
        badge_w,
        left_budget,
        &account_label,
        &context_label,
        sep,
        sync_glyph,
        sync_glyph_color,
        &sync_tail,
        &sync_tag,
        &task_note,
        left_trimmed,
        bar_style,
        ui.theme.no_color,
        hitmap,
    );
    spans.push(Span::styled(" ".repeat(pad), bar_style));
    push_status_right_spans(
        &mut spans,
        area,
        left_total_w,
        pad,
        chosen_right,
        hint_style,
        ui,
        hitmap,
    );

    frame.render_widget(Paragraph::new(Line::from(spans)).style(bar_style), area);
}

#[allow(clippy::too_many_arguments)]
fn push_status_left_spans<'a>(
    spans: &mut Vec<Span<'a>>,
    area: Rect,
    badge_w: u16,
    left_budget: usize,
    account_label: &str,
    context_label: &str,
    sep: &str,
    sync_glyph: &'a str,
    sync_glyph_color: Option<ratatui::style::Color>,
    sync_tail: &str,
    sync_tag: &str,
    task_note: &str,
    left_trimmed: String,
    bar_style: Style,
    no_color: bool,
    hitmap: &mut HitMap,
) {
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
        if !no_color && left_budget >= prefix_w + glyph_w {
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
}

#[allow(clippy::too_many_arguments)]
fn push_status_right_spans(
    spans: &mut Vec<Span<'_>>,
    area: Rect,
    left_total_w: u16,
    pad: usize,
    chosen_right: &[StatusSegment<'_>],
    hint_style: Style,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let mut rx = area.x.saturating_add(left_total_w + pad as u16);
    for (seg, btn_opt) in chosen_right {
        let sw = seg.width() as u16;
        let st = if btn_opt.is_some() {
            if ui.theme.no_color {
                hint_style.add_modifier(Modifier::UNDERLINED)
            } else {
                Style::default()
                    .fg(ui.theme.accent_soft)
                    .bg(ui.theme.bar_surface_bg())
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
}

/// Cells a toast with `message` covers in the bottom-right of `area` (its 3 rows, border
/// included), or `None` when the terminal is too small to show one.
pub(crate) fn toast_occupied_rect(area: Rect, message: &str) -> Option<Rect> {
    if area.width < 24 || area.height < 5 {
        return None;
    }
    let max_w = usize::from(area.width / 2);
    let width = (message.width() + 4).clamp(20.min(max_w), max_w) as u16;
    Some(Rect {
        x: area.right().saturating_sub(width + 2),
        y: area.bottom().saturating_sub(4),
        width,
        height: 3,
    })
}

pub(super) fn draw_toasts(frame: &mut Frame, area: Rect, ui: &UiState) {
    let Some(toast) = ui.toasts.current() else {
        return;
    };
    let Some(rect) = toast_occupied_rect(area, &toast.message) else {
        return;
    };
    let width = rect.width;
    let color = match toast.level {
        ToastKind::Info => ui.theme.toast,
        ToastKind::Success => ui.theme.success,
        ToastKind::Warning => ui.theme.warning,
        ToastKind::Error => ui.theme.error,
    };
    let tonal = ui.theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    let elev_bg = ui.theme.elevated_surface_bg();
    let surface = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default().bg(elev_bg).fg(ui.theme.fg_primary)
    };
    let border_st = if ui.theme.no_color {
        Style::default()
    } else {
        Style::default().fg(color).bg(elev_bg)
    };
    bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), rect);
    if tonal {
        let toast_rect = Rect::new(rect.x, rect.y + 1, rect.width, 1);
        bitefoundry_tui_chrome::fill_surface(frame.buffer_mut(), toast_rect, surface);
        let msg = truncate_width(&toast.message, width.saturating_sub(3) as usize);
        let line = Line::from(vec![
            Span::styled("▎ ", border_st),
            Span::styled(msg, surface),
        ]);
        frame.render_widget(Paragraph::new(line).style(surface), toast_rect);
    } else {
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
}
