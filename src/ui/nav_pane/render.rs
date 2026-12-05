//! Terminal rendering for the unified left navigation sidebar.

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ui::{
    app::{AppState, CalendarRangeFilter, Focus, UiState},
    hitmap::{ButtonId, HitMap, HitTarget},
};

use super::{
    build_nav_rows_cached, calendar::draw_mini_calendar, NavRow, TAB_CALENDAR, TAB_MAIL,
    VIRTUAL_FLAGGED_FOLDER, VIRTUAL_UNREAD_FOLDER,
};

pub fn draw(frame: &mut Frame, area: Rect, app: &AppState, ui: &mut UiState, hitmap: &mut HitMap) {
    if area.width == 0 || area.height == 0 {
        ui.nav_area = Rect::default();
        return;
    }

    let theme = &ui.theme;
    let sidebar_bg = theme.sidebar_surface_bg();
    let sidebar_style = if theme.no_color {
        Style::default()
    } else {
        Style::default().bg(sidebar_bg).fg(theme.fg_primary)
    };
    frame.render_widget(Paragraph::new("").style(sidebar_style), area);

    draw_tab_strip(frame, area, app, ui, hitmap);

    if area.height < 2 {
        ui.nav_area = Rect::default();
        return;
    }

    draw_filter_strip(frame, area, ui, hitmap);

    let mut content_y = area.y.saturating_add(2);

    // Tab 1 (Calendar) renders a compact Mini Month Calendar Grid above the quick range jumpers!
    if ui.active_nav_tab == TAB_CALENDAR && area.bottom() > content_y + 8 {
        let cal_h = 8u16;
        let cal_rect = Rect::new(area.x, content_y, area.width, cal_h);
        draw_mini_calendar(frame, cal_rect, app, ui, hitmap);
        content_y = content_y.saturating_add(cal_h + 1);
    }

    let list_h = area.bottom().saturating_sub(content_y);
    let list_area = Rect::new(area.x, content_y, area.width, list_h);
    ui.nav_area = list_area;

    if list_area.width == 0 || list_area.height == 0 {
        return;
    }

    let rows = build_nav_rows_cached(app, ui);
    if rows.is_empty() {
        let empty_style = if theme.no_color {
            theme.muted_style()
        } else {
            theme.muted_style().bg(sidebar_bg)
        };
        frame.render_widget(Paragraph::new(" No items").style(empty_style), list_area);
        return;
    }

    let selected = ui.nav_selected.min(rows.len().saturating_sub(1));
    let height = list_area.height as usize;
    let offset = selection_offset(selected, height, rows.len());
    let width = list_area.width as usize;

    let nav_focused = ui.focus() == Focus::Nav;
    let mut lines = Vec::with_capacity(height);

    for (idx, row) in rows.iter().enumerate().skip(offset).take(height) {
        let is_selected = nav_focused && idx == selected && row.is_selectable();
        let is_active = match row {
            NavRow::MailFolder { folder_id, .. } => {
                app.active_folder_id.eq_ignore_ascii_case(folder_id)
            }
            NavRow::CalendarRange { range, .. } => ui.cal_range == *range,
            NavRow::TodoList { list_id, .. } => {
                app.active_todo_list_id.as_deref() == Some(list_id.as_str())
            }
            _ => false,
        };
        lines.push(render_nav_row(row, width, is_selected, is_active, ui));
        if row.is_selectable() {
            let row_y = list_area.y + lines.len() as u16 - 1;
            hitmap.add_line(list_area.x, row_y, list_area.width, HitTarget::NavRow(idx));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(sidebar_style), list_area);
}

fn draw_tab_strip(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let header_bg = if theme.no_color {
        Style::default()
    } else {
        Style::default().bg(theme.bg_header).fg(theme.fg_secondary)
    };
    frame.render_widget(
        Paragraph::new("").style(header_bg),
        Rect::new(area.x, area.y, area.width, 1),
    );

    let unread_inbox = app.unread_inbox_count();
    let mail_label = if unread_inbox > 0 {
        format!("1 Mail ({unread_inbox})")
    } else {
        "1 Mail".to_string()
    };
    let labels = [mail_label, "2 Cal".to_string(), "3 Tasks".to_string()];

    let sep = if ui.icons.is_ascii() { "|" } else { "·" };
    let mut x = area.x;
    for (idx, label) in labels.iter().enumerate() {
        let pill = if idx == 0 {
            format!(" {label} ")
        } else {
            format!("{sep} {label} ")
        };
        let avail = area.right().saturating_sub(x) as usize;
        if avail == 0 {
            break;
        }
        let clipped = truncate(&pill, avail);
        let w = UnicodeWidthStr::width(clipped.as_str()) as u16;
        if w == 0 {
            break;
        }
        let active = ui.active_nav_tab == idx;
        let style = if active {
            if theme.no_color {
                Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.bg_header)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            }
        } else {
            header_bg
        };
        frame.render_widget(
            Paragraph::new(Span::styled(clipped, style)),
            Rect::new(x, area.y, w, 1),
        );
        hitmap.add_line(x, area.y, w, HitTarget::NavTab(idx));
        x = x.saturating_add(w);
    }

    if ui.zoomed_pane == Some(Focus::Nav) {
        let uz = format!("[{} ZOOM] [z] Unzoom", ui.icons.zoom);
        let uz_w = UnicodeWidthStr::width(uz.as_str()) as u16;
        if area.right().saturating_sub(x) > uz_w {
            let ux = area.right().saturating_sub(uz_w + 1);
            let st = if theme.no_color {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.bg_header)
                    .add_modifier(Modifier::BOLD)
            };
            frame.render_widget(
                Paragraph::new(Span::styled(uz, st)),
                Rect::new(ux, area.y, uz_w, 1),
            );
            hitmap.add_line(ux, area.y, uz_w, HitTarget::Button(ButtonId::ZoomToggle));
        }
    }
}

fn draw_filter_strip(frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
    let theme = &ui.theme;
    let y = area.y.saturating_add(1);
    let row_bg = if theme.no_color {
        Style::default()
    } else {
        Style::default().bg(theme.bg_sidebar)
    };
    frame.render_widget(
        Paragraph::new("").style(row_bg),
        Rect::new(area.x, y, area.width, 1),
    );

    let (filter_label, filter_btn, filter_active, new_label, new_btn) = match ui.active_nav_tab {
        TAB_MAIL => (
            if ui.mail_unread_only {
                "[Unread]"
            } else if ui.focused_only {
                "[Focused]"
            } else {
                "[All]"
            },
            ButtonId::FilterToggle,
            ui.mail_unread_only || ui.focused_only,
            "[+New]",
            ButtonId::NewMail,
        ),
        TAB_CALENDAR => (
            "[Today]",
            ButtonId::CalendarToday,
            ui.cal_range == CalendarRangeFilter::Today,
            "[+Event]",
            ButtonId::NewEvent,
        ),
        _ => (
            if ui.todo_hide_completed {
                "[Open]"
            } else {
                "[Tasks]"
            },
            ButtonId::TodoFilterToggle,
            ui.todo_hide_completed,
            "[+Task]",
            ButtonId::NewTodoTask,
        ),
    };

    let filter_w = UnicodeWidthStr::width(filter_label) as u16;
    let new_w = UnicodeWidthStr::width(new_label) as u16;
    let right_w = filter_w + 1 + new_w;

    let left_budget = area.width.saturating_sub(right_w + 1) as usize;
    let jump_label = if left_budget >= 13 {
        " Ctrl+K Jump "
    } else if left_budget >= 8 {
        " Ctrl+K "
    } else {
        ""
    };

    if !jump_label.is_empty() {
        let jw = UnicodeWidthStr::width(jump_label) as u16;
        let jump_style = if theme.no_color {
            theme.muted_style()
        } else {
            Style::default().fg(theme.fg_muted).bg(theme.bg_sidebar)
        };
        frame.render_widget(
            Paragraph::new(Span::styled(jump_label, jump_style)),
            Rect::new(area.x, y, jw, 1),
        );
        hitmap.add_line(area.x, y, jw, HitTarget::Button(ButtonId::CommandPalette));
    }

    if area.width >= right_w {
        let filter_x = area.right().saturating_sub(right_w);
        let new_x = area.right().saturating_sub(new_w);

        let filter_style = if filter_active {
            if theme.no_color {
                Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.bg_selected)
                    .add_modifier(Modifier::BOLD)
            }
        } else if theme.no_color {
            theme.muted_style()
        } else {
            Style::default().fg(theme.fg_muted).bg(theme.bg_sidebar)
        };

        let new_style = if theme.no_color {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme.accent)
                .bg(theme.bg_sidebar)
                .add_modifier(Modifier::BOLD)
        };

        frame.render_widget(
            Paragraph::new(Span::styled(filter_label, filter_style)),
            Rect::new(filter_x, y, filter_w, 1),
        );
        hitmap.add_line(filter_x, y, filter_w, HitTarget::Button(filter_btn));

        frame.render_widget(
            Paragraph::new(Span::styled(new_label, new_style)),
            Rect::new(new_x, y, new_w, 1),
        );
        hitmap.add_line(new_x, y, new_w, HitTarget::Button(new_btn));
    }
}

pub(super) fn render_nav_row(
    row: &NavRow,
    width: usize,
    is_selected: bool,
    is_active: bool,
    ui: &UiState,
) -> Line<'static> {
    let theme = &ui.theme;
    match row {
        NavRow::SectionHeader { label } => {
            let text = truncate(&format!(" {label}"), width);
            Line::from(Span::styled(
                text,
                theme.muted_style().add_modifier(Modifier::BOLD),
            ))
        }
        NavRow::MailFolder {
            folder_id,
            display_name,
            unread,
            is_virtual,
            depth,
            has_children,
            expanded,
        } => {
            let indent = if *depth > 0 {
                "  ".repeat(*depth as usize)
            } else {
                String::new()
            };
            let icon = mail_folder_icon(
                folder_id,
                display_name,
                *depth,
                *has_children,
                *expanded,
                &ui.icons,
            );
            let badge = if *unread > 0 {
                format!(" {unread}")
            } else {
                String::new()
            };
            let prefix = if is_active {
                if ui.icons.is_ascii() {
                    ">"
                } else {
                    "▎"
                }
            } else {
                " "
            };
            let badge_w = UnicodeWidthStr::width(badge.as_str());
            let indent_w = UnicodeWidthStr::width(indent.as_str());
            let icon_w = UnicodeWidthStr::width(icon);
            let label_max = width.saturating_sub(1 + indent_w + icon_w + badge_w);
            let title = truncate(display_name, label_max);
            let title_w = UnicodeWidthStr::width(title.as_str());
            let pad = width.saturating_sub(1 + indent_w + icon_w + title_w + badge_w);

            let row_style = if is_selected {
                theme.nav_selection()
            } else if is_active {
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.bg_selected)
                    .add_modifier(Modifier::BOLD)
            } else if *unread > 0 && !*is_virtual {
                Style::default()
                    .fg(theme.fg_primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg_secondary)
            };

            let badge_style = if is_selected || is_active {
                row_style
            } else {
                Style::default()
                    .fg(theme.unread)
                    .add_modifier(Modifier::BOLD)
            };

            Line::from(vec![
                Span::styled(
                    format!("{prefix}{indent}{icon}{title}{}", " ".repeat(pad)),
                    row_style,
                ),
                Span::styled(badge, badge_style),
            ])
        }
        NavRow::CalendarRange { label, .. } => {
            let prefix = if is_active {
                if ui.icons.is_ascii() {
                    "> "
                } else {
                    "▎ "
                }
            } else {
                "  "
            };
            let text = truncate(&format!("{prefix}{label}"), width);
            let pad = width.saturating_sub(UnicodeWidthStr::width(text.as_str()));
            let style = if is_selected {
                theme.nav_selection()
            } else if is_active {
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.bg_selected)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg_secondary)
            };
            Line::from(Span::styled(format!("{text}{}", " ".repeat(pad)), style))
        }
        NavRow::TodoList {
            display_name,
            wellknown,
            ..
        } => {
            let icon = if ui.icons.is_ascii() {
                match wellknown.as_deref() {
                    Some("defaultList") => "[x] ",
                    Some("flaggedEmails") => "! ",
                    _ => "- ",
                }
            } else {
                match wellknown.as_deref() {
                    Some("defaultList") => "☑ ",
                    Some("flaggedEmails") => "⚑ ",
                    _ => "☰ ",
                }
            };
            let prefix = if is_active {
                if ui.icons.is_ascii() {
                    ">"
                } else {
                    "▎"
                }
            } else {
                " "
            };
            let text = truncate(&format!("{prefix}{icon}{display_name}"), width);
            let pad = width.saturating_sub(UnicodeWidthStr::width(text.as_str()));
            let style = if is_selected {
                theme.nav_selection()
            } else if is_active {
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.bg_selected)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg_secondary)
            };
            Line::from(Span::styled(format!("{text}{}", " ".repeat(pad)), style))
        }
        NavRow::ActionButton { label, .. } => {
            let text = truncate(&format!("  {label}"), width);
            let style = if is_selected {
                theme.nav_selection()
            } else {
                theme.accent_style()
            };
            Line::from(Span::styled(text, style))
        }
    }
}

/// Leading glyph of a mail folder row: a disclosure chevron (`▾` expanded / `▸` collapsed) only on
/// folders that have subfolders, otherwise a folder-kind glyph so leaves never look expandable.
fn mail_folder_icon(
    folder_id: &str,
    display_name: &str,
    depth: u8,
    has_children: bool,
    expanded: bool,
    icons: &bitefoundry_tui_chrome::IconSet,
) -> &'static str {
    if icons.is_ascii() {
        if has_children {
            return if expanded { "v " } else { "> " };
        }
        return if depth > 0 {
            "> "
        } else if folder_id.eq_ignore_ascii_case("inbox")
            || display_name.eq_ignore_ascii_case("Inbox")
        {
            "I "
        } else if folder_id == VIRTUAL_UNREAD_FOLDER {
            "* "
        } else if folder_id == VIRTUAL_FLAGGED_FOLDER {
            "! "
        } else if display_name.eq_ignore_ascii_case("Drafts") {
            "D "
        } else if display_name.eq_ignore_ascii_case("Sent") {
            "^ "
        } else if display_name.eq_ignore_ascii_case("Archive") {
            "A "
        } else if display_name.eq_ignore_ascii_case("Trash") {
            "X "
        } else {
            "- "
        };
    }
    if has_children {
        return if expanded { "▾ " } else { "▸ " };
    }
    if depth > 0 {
        "↳ "
    } else if folder_id.eq_ignore_ascii_case("inbox") || display_name.eq_ignore_ascii_case("Inbox")
    {
        "📥 "
    } else if folder_id == VIRTUAL_UNREAD_FOLDER {
        "● "
    } else if folder_id == VIRTUAL_FLAGGED_FOLDER {
        "⚑ "
    } else if display_name.eq_ignore_ascii_case("Drafts") {
        "✎ "
    } else if display_name.eq_ignore_ascii_case("Sent") {
        "↗ "
    } else if display_name.eq_ignore_ascii_case("Archive") {
        "▣ "
    } else if display_name.eq_ignore_ascii_case("Trash") {
        "⌫ "
    } else {
        "• "
    }
}

fn selection_offset(selected: usize, height: usize, total: usize) -> usize {
    if height == 0 || total <= height {
        return 0;
    }
    let half = height / 2;
    selected.saturating_sub(half).min(total - height)
}

pub(super) fn truncate(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}
