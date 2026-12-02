//! Middle Pane: Mail Message List (Cozy / Compact + Thread Grouping).

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::{
    config::DensityMode,
    models::MailMessage,
    ui::{
        app::{AppState, Focus, MailListRow, UiState},
        hitmap::{ButtonId, HitMap, HitTarget},
        theme::Theme,
    },
};

use super::text::{format_short_time, truncate};

pub fn draw_list(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    ui: &mut UiState,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if ui.theme.bg_canvas != Color::Reset {
        frame.render_widget(
            Block::default().style(Style::default().bg(ui.theme.bg_canvas)),
            area,
        );
    }

    draw_list_header(frame, area, app, ui, hitmap);

    let list_area = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    );
    ui.mail_list_scroll.area = list_area;
    if list_area.height == 0 {
        return;
    }

    let rows = app.visible_mail_rows_cached(ui);
    let theme = &ui.theme;
    if rows.is_empty() {
        ui.mail_list_scroll.total_lines = 0;
        let msg = if app.loading_mail {
            " Loading messages…"
        } else if ui.mail_unread_only {
            " No unread messages in this view"
        } else if ui.focused_only {
            " No Focused messages (press F for All)"
        } else {
            " Folder is empty (c to compose)"
        };
        frame.render_widget(
            Paragraph::new(msg)
                .style(theme.muted_style())
                .wrap(Wrap { trim: false }),
            list_area,
        );
        return;
    }

    let row_height: usize = if ui.density == DensityMode::Cozy {
        2
    } else {
        1
    };
    let total_rows = rows.len();
    let selected_idx = ui
        .mail_list_scroll
        .selected_idx
        .unwrap_or(0)
        .min(total_rows.saturating_sub(1));
    ui.mail_list_scroll.selected_idx = Some(selected_idx);

    let vis_rows = (list_area.height as usize / row_height).max(1);
    let mut skip = ui.mail_list_scroll.offset.min(total_rows.saturating_sub(1));
    if selected_idx < skip {
        skip = selected_idx;
    } else if selected_idx >= skip + vis_rows {
        skip = selected_idx + 1 - vis_rows;
    }
    ui.mail_list_scroll.offset = skip;
    ui.mail_list_scroll.total_lines = total_rows;

    let list_focused = ui.focus() == Focus::List;
    let width = list_area.width as usize;
    let is_sent_or_drafts = is_sent_or_drafts_folder(app);

    let mut y = list_area.y;
    for (row_idx, row) in rows.iter().enumerate().skip(skip).take(vis_rows) {
        if y >= list_area.bottom() {
            break;
        }
        let Some(msg) = app.mail_messages.get(row.primary_msg_idx) else {
            continue;
        };
        let is_selected = row_idx == selected_idx;
        let is_active = app.active_mail_id.as_deref() == Some(msg.id.as_str());
        let bg_style = if is_selected && list_focused {
            theme.selection()
        } else if is_selected || is_active {
            if theme.no_color {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default().bg(theme.bg_elevated)
            }
        } else {
            Style::default()
        };

        if row_height == 2 && y + 1 < list_area.bottom() {
            let l1 = format_cozy_row_line1(
                msg,
                row,
                width,
                theme,
                bg_style,
                is_selected && list_focused,
                is_sent_or_drafts,
            );
            let l2 = format_cozy_row_line2(msg, row, width, theme, bg_style);
            let rect = Rect::new(list_area.x, y, list_area.width, 2);
            frame.render_widget(Paragraph::new(vec![l1, l2]).style(bg_style), rect);
            hitmap.add(rect, HitTarget::ListItem(row_idx));
            y = y.saturating_add(2);
        } else {
            let l1 = format_compact_row(
                msg,
                row,
                width,
                theme,
                bg_style,
                is_selected && list_focused,
                is_sent_or_drafts,
            );
            let rect = Rect::new(list_area.x, y, list_area.width, 1);
            frame.render_widget(Paragraph::new(l1).style(bg_style), rect);
            hitmap.add(rect, HitTarget::ListItem(row_idx));
            y = y.saturating_add(1);
        }
    }

    if app.loading_older_mail && y < list_area.bottom() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate(" Loading older mail…", width),
                theme.muted_style(),
            )),
            Rect::new(list_area.x, list_area.bottom() - 1, list_area.width, 1),
        );
    }
}

fn draw_list_header(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let bar_style = if theme.no_color {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(theme.bg_header).fg(theme.fg_primary)
    };
    frame.render_widget(
        Paragraph::new("").style(bar_style),
        Rect::new(area.x, area.y, area.width, 1),
    );

    let folder_title = app.active_folder_display_name();
    let zoomed = ui.zoomed_pane == Some(Focus::List);
    let focused_tag = if ui.focused_only {
        "[Focused]"
    } else {
        "[All]"
    };
    let thread_tag = if ui.group_threads {
        "[Threads]"
    } else {
        "[Flat]"
    };
    let compose_tag = "[+Compose]";

    let mut right_pills: Vec<(&str, ButtonId, bool)> = Vec::with_capacity(4);
    if zoomed {
        right_pills.push(("[z] Unzoom", ButtonId::ZoomToggle, true));
    }
    right_pills.push((focused_tag, ButtonId::FocusedToggle, ui.focused_only));
    right_pills.push((thread_tag, ButtonId::ThreadGroupToggle, ui.group_threads));
    right_pills.push((compose_tag, ButtonId::NewMail, false));
    let mut right_w: u16 = right_pills
        .iter()
        .map(|(l, _, _)| UnicodeWidthStr::width(*l) as u16 + 1)
        .sum();
    // Reserve two columns of separation and room for the start of the title.
    if area.width < right_w + 5 {
        right_pills.clear();
        right_w = 0;
    }
    let title_width = if right_w == 0 {
        area.width
    } else {
        area.width - right_w - 2
    };
    let raw_title = if zoomed {
        format!(" [{} ZOOM] {folder_title}", ui.icons.zoom)
    } else {
        format!(" {folder_title}")
    };
    let title_text = truncate(&raw_title, title_width as usize);
    frame.render_widget(
        Paragraph::new(Span::styled(
            title_text,
            bar_style.add_modifier(Modifier::BOLD),
        )),
        Rect::new(area.x, area.y, title_width, 1),
    );

    let mut rx = area.right().saturating_sub(right_w);
    for (label, btn_id, active) in right_pills {
        let w = UnicodeWidthStr::width(label) as u16;
        if rx < area.x || rx.saturating_add(w) > area.right() {
            break;
        }
        let st = if active {
            bar_style.fg(theme.accent).add_modifier(Modifier::BOLD)
        } else if btn_id == ButtonId::NewMail {
            bar_style.fg(theme.accent)
        } else {
            bar_style.fg(theme.fg_muted)
        };
        let r = Rect::new(rx, area.y, w, 1);
        frame.render_widget(Paragraph::new(Span::styled(label, st)), r);
        hitmap.add(r, HitTarget::Button(btn_id));
        rx = rx.saturating_add(w + 1);
    }
}

fn is_sent_or_drafts_folder(app: &AppState) -> bool {
    if app.active_folder_id.eq_ignore_ascii_case("sentitems")
        || app.active_folder_id.eq_ignore_ascii_case("drafts")
    {
        return true;
    }
    app.mail_folders
        .iter()
        .find(|f| f.id == app.active_folder_id)
        .and_then(|f| f.well_known_name.as_deref())
        .is_some_and(|w| w.eq_ignore_ascii_case("sentitems") || w.eq_ignore_ascii_case("drafts"))
}

fn format_row_correspondent(msg: &MailMessage, is_sent_or_drafts: bool) -> String {
    if is_sent_or_drafts || msg.is_draft {
        if let Some(first) = msg.to_recipients.first() {
            let recip = first.short_display();
            if !recip.trim().is_empty() {
                return format!("To: {recip}");
            }
        }
    }
    msg.from_short()
}

pub(super) fn format_cozy_row_line1(
    msg: &MailMessage,
    row: &MailListRow,
    width: usize,
    theme: &Theme,
    bg_style: Style,
    is_sel_focused: bool,
    is_sent_or_drafts: bool,
) -> Line<'static> {
    let gutter = if is_sel_focused { "▎" } else { " " };
    let dot = if row.unread_count > 0 { "● " } else { "  " };
    let dot_style = if theme.no_color {
        bg_style
    } else if row.unread_count > 0 {
        bg_style.fg(theme.unread).add_modifier(Modifier::BOLD)
    } else {
        bg_style.fg(theme.fg_subtle)
    };

    let time = format_short_time(&msg.received_at);
    let time_w = UnicodeWidthStr::width(time.as_str());
    let sender = format_row_correspondent(msg, is_sent_or_drafts);
    let max_sender = width.saturating_sub(3 + time_w + 2);
    let sender_trunc = truncate(&sender, max_sender);
    let sender_w = UnicodeWidthStr::width(sender_trunc.as_str());
    let pad = width.saturating_sub(3 + sender_w + time_w + 1);

    let sender_style = if row.unread_count > 0 {
        bg_style.fg(theme.fg_primary).add_modifier(Modifier::BOLD)
    } else {
        bg_style.fg(theme.fg_secondary)
    };

    Line::from(vec![
        Span::styled(gutter, bg_style.fg(theme.accent)),
        Span::styled(dot, dot_style),
        Span::styled(sender_trunc, sender_style),
        Span::styled(" ".repeat(pad), bg_style),
        Span::styled(format!("{time} "), bg_style.fg(theme.fg_muted)),
    ])
}

fn format_cozy_row_line2(
    msg: &MailMessage,
    row: &MailListRow,
    width: usize,
    theme: &Theme,
    bg_style: Style,
) -> Line<'static> {
    let mut badges = String::new();
    if row.any_attachments {
        badges.push_str(" 📎");
    }
    if row.any_flagged {
        badges.push_str(" ⚑");
    }
    if msg.importance.eq_ignore_ascii_case("high") {
        badges.push_str(" ❗");
    }
    if msg.meeting_request.is_some() {
        badges.push_str(" 📅");
    }
    if row.count > 1 {
        badges.push_str(&format!(" [{}]", row.count));
    }
    let badge_w = UnicodeWidthStr::width(badges.as_str());
    let subj_max = width.saturating_sub(3 + badge_w + 1);
    let subj = truncate(msg.effective_subject(), subj_max);
    let subj_w = UnicodeWidthStr::width(subj.as_str());
    let pad = width.saturating_sub(3 + subj_w + badge_w + 1);

    let subj_style = if row.unread_count > 0 {
        bg_style.fg(theme.fg_primary)
    } else {
        bg_style.fg(theme.fg_muted)
    };
    let badge_style = if row.any_flagged {
        bg_style.fg(theme.warning)
    } else {
        bg_style.fg(theme.accent)
    };

    Line::from(vec![
        Span::styled("   ", bg_style),
        Span::styled(subj, subj_style),
        Span::styled(" ".repeat(pad), bg_style),
        Span::styled(format!("{badges} "), badge_style),
    ])
}

pub(super) fn format_compact_row(
    msg: &MailMessage,
    row: &MailListRow,
    width: usize,
    theme: &Theme,
    bg_style: Style,
    is_sel_focused: bool,
    is_sent_or_drafts: bool,
) -> Line<'static> {
    let gutter = if is_sel_focused { "▎" } else { " " };
    let dot = if row.unread_count > 0 { "● " } else { "  " };
    let dot_style = if row.unread_count > 0 {
        bg_style.fg(theme.unread)
    } else {
        bg_style.fg(theme.fg_subtle)
    };
    let time = format_short_time(&msg.received_at);
    let thread_badge = if row.count > 1 {
        format!(" [{}]", row.count)
    } else {
        String::new()
    };
    let flag_badge = if row.any_flagged { "⚑" } else { "" };
    let right = format!("{flag_badge}{thread_badge} {time} ");
    let right_w = UnicodeWidthStr::width(right.as_str());

    let correspondent = format_row_correspondent(msg, is_sent_or_drafts);
    let sender = truncate(&correspondent, 12);
    let sender_w = UnicodeWidthStr::width(sender.as_str());
    let sender_padded = format!("{sender}{}", " ".repeat(12usize.saturating_sub(sender_w)));
    let subj_max = width.saturating_sub(3 + 12 + 3 + right_w);
    let subj = truncate(msg.effective_subject(), subj_max);
    let used = 3
        + UnicodeWidthStr::width(sender_padded.as_str())
        + 3
        + UnicodeWidthStr::width(subj.as_str())
        + right_w;
    let pad = width.saturating_sub(used);

    Line::from(vec![
        Span::styled(gutter, bg_style.fg(theme.accent)),
        Span::styled(dot, dot_style),
        Span::styled(sender_padded, bg_style.fg(theme.fg_secondary)),
        Span::styled(" │ ", bg_style.fg(theme.fg_subtle)),
        Span::styled(subj, bg_style.fg(theme.fg_primary)),
        Span::styled(" ".repeat(pad), bg_style),
        Span::styled(right, bg_style.fg(theme.fg_muted)),
    ])
}
