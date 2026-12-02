//! Per-message thread header, meeting invite RSVP banner, attachment chips bar, and body dispatch.

use std::collections::HashMap;

use bitefoundry_html::layout::{wrap_styled_spans, WrapPrefix};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use smallvec::{smallvec, SmallVec};
use unicode_width::UnicodeWidthStr;

use crate::{
    img_preview::{self, RenderedTerminalImage},
    models::{EventRsvpAction, MailAttachment, MailMessage, MeetingRequestInfo, RichBlock},
    parser,
    ui::{hitmap::HitTarget, theme::Theme},
};

use super::{
    body::render_email_blocks,
    reader::reader_hairline,
    text::{format_full_time, format_short_time, render_wrapped_plain_lines, truncate},
    RenderedLine,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_single_thread_message(
    out: &mut Vec<RenderedLine>,
    msg: &MailMessage,
    t_pos: usize,
    is_expanded: bool,
    collapsible: bool,
    quote_expanded: bool,
    theme: &Theme,
    width: usize,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    show_link_urls: bool,
    cached_blocks: Option<&[RichBlock]>,
) {
    if !is_expanded {
        let date = format_full_time(&msg.received_at);
        let snippet = msg.preview.replace(['\n', '\r'], " ");
        let header = format!("  ▸ {} · {} — {}", msg.from_short(), date, snippet);
        out.push(RenderedLine::clickable(
            Line::from(Span::styled(truncate(&header, width), theme.muted_style())),
            HitTarget::ThreadItem(t_pos),
        ));
        return;
    }

    render_message_headers(out, msg, t_pos, collapsible, theme, width);

    // Meeting Request Invite Banner
    if let Some(ref mr) = msg.meeting_request {
        render_meeting_invite_banner(out, mr, width, theme);
    }

    // Attachment chips bar (multi-line flow wrap + per-row hit targets)
    let eff_attachments = if let Some(blocks) = cached_blocks {
        parser::effective_mail_attachments_from_blocks(msg, blocks)
    } else {
        parser::effective_mail_attachments(msg)
    };
    if !eff_attachments.is_empty() {
        render_attachment_chips_bar(out, eff_attachments.as_ref(), t_pos, theme, width);
    }

    // Thin hairline below header
    out.push(RenderedLine::plain(Line::from(Span::styled(
        reader_hairline(width),
        theme.subtle_style(),
    ))));

    render_message_body(
        out,
        msg,
        t_pos,
        eff_attachments.as_ref(),
        quote_expanded,
        theme,
        width,
        image_cache,
        thumb_dims,
        cell_px,
        inline_bg,
        show_link_urls,
        cached_blocks,
    );
}

fn render_message_headers(
    out: &mut Vec<RenderedLine>,
    msg: &MailMessage,
    t_pos: usize,
    collapsible: bool,
    theme: &Theme,
    width: usize,
) {
    // Expanded message header block (`▾` marks an older item that folds back on click / `E`)
    let from_line = if collapsible {
        format!("  ▾ From: {}", msg.from_display())
    } else {
        format!("  From: {}", msg.from_display())
    };
    let date_str = format_full_time(&msg.received_at);
    let date_w = UnicodeWidthStr::width(date_str.as_str());
    let mut from_spans = vec![Span::styled(
        truncate(&from_line, width.saturating_sub(date_w + 3)),
        Style::default()
            .fg(theme.fg_primary)
            .add_modifier(Modifier::BOLD),
    )];
    let used = UnicodeWidthStr::width(from_spans[0].content.as_ref());
    let pad = width.saturating_sub(used + date_w + 2);
    from_spans.push(Span::raw(" ".repeat(pad)));
    from_spans.push(Span::styled(date_str, theme.muted_style()));
    let from_target = collapsible.then_some(HitTarget::ThreadItem(t_pos));
    out.push(RenderedLine {
        line: Line::from(from_spans),
        target: from_target,
        inline_targets: SmallVec::new(),
    });

    if !msg.to_recipients.is_empty() {
        let to_str = msg
            .to_recipients
            .iter()
            .map(|r| r.display())
            .collect::<Vec<_>>()
            .join(", ");
        let to_first = [Span::styled("  To:   ", theme.muted_style())];
        let to_cont = [Span::raw("        ")];
        for line in wrap_styled_spans(
            &[Span::styled(to_str, theme.muted_style())],
            width,
            WrapPrefix {
                first: &to_first,
                cont: &to_cont,
            },
        ) {
            out.push(RenderedLine::plain(line));
        }
    }

    if !msg.cc_recipients.is_empty() {
        let cc_str = msg
            .cc_recipients
            .iter()
            .map(|r| r.display())
            .collect::<Vec<_>>()
            .join(", ");
        let cc_first = [Span::styled("  Cc:   ", theme.muted_style())];
        let cc_cont = [Span::raw("        ")];
        for line in wrap_styled_spans(
            &[Span::styled(cc_str, theme.muted_style())],
            width,
            WrapPrefix {
                first: &cc_first,
                cont: &cc_cont,
            },
        ) {
            out.push(RenderedLine::plain(line));
        }
    }
}

fn render_attachment_chips_bar(
    out: &mut Vec<RenderedLine>,
    eff_attachments: &[MailAttachment],
    t_pos: usize,
    theme: &Theme,
    width: usize,
) {
    let p2 = [Span::raw("  ")];
    let chip_style = theme.accent_style().add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::raw("  ")];
    let mut inline_targets: SmallVec<[(u16, u16, HitTarget); 2]> = SmallVec::new();
    let mut col = 2usize;
    let mut row_has_chip = false;
    for (att_idx, att) in eff_attachments.iter().enumerate() {
        let is_img = img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name));
        let is_html = !is_img
            && crate::ui::overlays::html_preview::is_html_mime_or_name(
                &att.content_type,
                Some(&att.name),
            );
        let is_md = !is_img
            && !is_html
            && crate::ui::overlays::html_preview::is_markdown_mime_or_name(
                &att.content_type,
                Some(&att.name),
            );
        let tag = if is_img {
            "IMG"
        } else if is_html {
            "HTML"
        } else if is_md {
            "MD"
        } else {
            "FILE"
        };
        let name = if att.name.trim().is_empty() {
            "attachment"
        } else {
            att.name.as_str()
        };
        let chip = format!("[{tag} {name}]");
        let cw = UnicodeWidthStr::width(chip.as_str());
        let target = HitTarget::Attachment {
            thread_pos: t_pos,
            attach_index: att_idx,
        };
        let sep_w = if row_has_chip { 1 } else { 0 };
        if row_has_chip && col + sep_w + cw > width {
            out.push(RenderedLine::with_inline(
                Line::from(std::mem::replace(&mut spans, vec![Span::raw("  ")])),
                None,
                std::mem::take(&mut inline_targets),
            ));
            col = 2;
            row_has_chip = false;
        }
        if !row_has_chip && 2 + cw > width {
            let wrapped = wrap_styled_spans(
                &[Span::styled(chip, chip_style)],
                width,
                WrapPrefix {
                    first: &p2,
                    cont: &p2,
                },
            );
            let max_content = width.saturating_sub(2);
            for line in wrapped {
                let content_w = line.width().saturating_sub(2).min(max_content) as u16;
                out.push(RenderedLine::with_inline(
                    line,
                    None,
                    smallvec![(2, content_w, target)],
                ));
            }
            continue;
        }
        if row_has_chip {
            spans.push(Span::raw(" "));
            col += 1;
        }
        spans.push(Span::styled(chip, chip_style));
        inline_targets.push((col as u16, cw as u16, target));
        col += cw;
        row_has_chip = true;
    }
    if row_has_chip {
        out.push(RenderedLine::with_inline(
            Line::from(spans),
            None,
            inline_targets,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn render_message_body(
    out: &mut Vec<RenderedLine>,
    msg: &MailMessage,
    t_pos: usize,
    eff_attachments: &[MailAttachment],
    quote_expanded: bool,
    theme: &Theme,
    width: usize,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    show_link_urls: bool,
    cached_blocks: Option<&[RichBlock]>,
) {
    let body_wrap_w = width.saturating_sub(4).max(1);
    if !msg.body_loaded && msg.body_html.trim().is_empty() {
        let preview_text = if !msg.preview.trim().is_empty() {
            msg.preview.as_str()
        } else {
            msg.body_plain.as_str()
        };
        if !preview_text.trim().is_empty() {
            render_wrapped_plain_lines(out, preview_text, body_wrap_w);
            out.push(RenderedLine::plain(Line::default()));
        }
        out.push(RenderedLine::plain(Line::from(Span::styled(
            "  Loading full message…",
            theme.muted_style().add_modifier(Modifier::ITALIC),
        ))));
    } else if !msg.body_html.trim().is_empty() {
        let parsed;
        let blocks = if let Some(blocks) = cached_blocks {
            blocks
        } else {
            parsed = parser::parse_message_blocks_arc(&msg.body_html, &msg.attachments);
            &parsed
        };
        let mut body_lines = Vec::new();
        render_email_blocks(
            &mut body_lines,
            blocks,
            msg,
            t_pos,
            eff_attachments,
            quote_expanded,
            "  ",
            width,
            theme,
            image_cache,
            thumb_dims,
            cell_px,
            inline_bg,
            show_link_urls,
        );
        let has_visible_body = !blocks.is_empty()
            && body_lines
                .iter()
                .any(|l| l.line.spans.iter().any(|s| !s.content.trim().is_empty()));
        if has_visible_body {
            out.extend(body_lines);
        } else {
            let fallback = if msg.body_plain.trim().is_empty() {
                msg.preview.as_str()
            } else {
                msg.body_plain.as_str()
            };
            render_wrapped_plain_lines(out, fallback, body_wrap_w);
        }
    } else {
        let plain = if msg.body_plain.trim().is_empty() {
            msg.preview.as_str()
        } else {
            msg.body_plain.as_str()
        };
        render_wrapped_plain_lines(out, plain, body_wrap_w);
    }
}

fn render_meeting_invite_banner(
    out: &mut Vec<RenderedLine>,
    mr: &MeetingRequestInfo,
    width: usize,
    theme: &Theme,
) {
    render_meeting_header_row(out, mr, width, theme);
    render_meeting_rsvp_chips(out, mr, width, theme);
}

fn render_meeting_header_row(
    out: &mut Vec<RenderedLine>,
    mr: &MeetingRequestInfo,
    width: usize,
    theme: &Theme,
) {
    let time_range = match (mr.start_iso.as_deref(), mr.end_iso.as_deref()) {
        (Some(s), Some(e)) => format!("{} – {}", format_full_time(s), format_short_time(e)),
        (Some(s), None) => format_full_time(s),
        _ => "Scheduled time".to_string(),
    };
    let loc = mr
        .location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|l| format!(" · {l}"))
        .unwrap_or_default();

    let p2 = [Span::raw("  ")];
    let p4 = [Span::raw("    ")];
    let mut header_lines = wrap_styled_spans(
        &[Span::styled(
            format!("📅 Meeting Invite · {time_range}{loc}"),
            Style::default()
                .fg(theme.accent_soft)
                .add_modifier(Modifier::BOLD),
        )],
        width,
        WrapPrefix {
            first: &p2,
            cont: &p4,
        },
    );

    if mr.online_meeting_url.is_some() {
        let pill = "[Join Online]";
        let pw = UnicodeWidthStr::width(pill);
        let pill_style = theme
            .accent_style()
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        let fits_inline = header_lines
            .last()
            .is_some_and(|last| last.width() + 2 + pw <= width);
        if fits_inline {
            let last_idx = header_lines.len() - 1;
            for (idx, mut line) in header_lines.into_iter().enumerate() {
                if idx == last_idx {
                    let col = line.width() + 2;
                    line.spans.push(Span::raw("  "));
                    line.spans.push(Span::styled(pill, pill_style));
                    out.push(RenderedLine::with_inline(
                        line,
                        None,
                        smallvec![(col as u16, pw as u16, HitTarget::JoinMeetingUrl)],
                    ));
                } else {
                    out.push(RenderedLine::plain(line));
                }
            }
        } else {
            for line in header_lines {
                out.push(RenderedLine::plain(line));
            }
            for line in wrap_styled_spans(
                &[Span::styled(pill, pill_style)],
                width,
                WrapPrefix {
                    first: &p2,
                    cont: &p2,
                },
            ) {
                let content_w = line.width().saturating_sub(2).min(width.saturating_sub(2)) as u16;
                out.push(RenderedLine::with_inline(
                    line,
                    Some(HitTarget::JoinMeetingUrl),
                    smallvec![(2, content_w, HitTarget::JoinMeetingUrl)],
                ));
            }
        }
    } else {
        for line in header_lines.drain(..) {
            out.push(RenderedLine::plain(line));
        }
    }
}

fn render_meeting_rsvp_chips(
    out: &mut Vec<RenderedLine>,
    mr: &MeetingRequestInfo,
    width: usize,
    theme: &Theme,
) {
    // RSVP action chips (multi-line flow wrap so `[Decline (x)]` never clips)
    let p2 = [Span::raw("  ")];
    let resp = mr
        .response_status
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let rsvp_btns = [
        ("[Accept (a)]", EventRsvpAction::Accept, resp == "accepted"),
        (
            "[Tentative (M)]",
            EventRsvpAction::TentativelyAccept,
            resp.contains("tentative"),
        ),
        (
            "[Decline (x)]",
            EventRsvpAction::Decline,
            resp == "declined",
        ),
    ];
    let mut spans = vec![Span::raw("  ")];
    let mut targets: SmallVec<[(u16, u16, HitTarget); 2]> = SmallVec::new();
    let mut col = 2usize;
    let mut row_has_chip = false;
    for (label, action, active) in rsvp_btns {
        let w = UnicodeWidthStr::width(label);
        let st = if active {
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            theme.accent_style().add_modifier(Modifier::BOLD)
        };
        let target = HitTarget::MeetingRsvp(action);
        let sep_w = if row_has_chip { 2 } else { 0 };
        if row_has_chip && col + sep_w + w > width {
            out.push(RenderedLine::with_inline(
                Line::from(std::mem::replace(&mut spans, vec![Span::raw("  ")])),
                None,
                std::mem::take(&mut targets),
            ));
            col = 2;
            row_has_chip = false;
        }
        if !row_has_chip && 2 + w > width {
            for line in wrap_styled_spans(
                &[Span::styled(label, st)],
                width,
                WrapPrefix {
                    first: &p2,
                    cont: &p2,
                },
            ) {
                let content_w = line.width().saturating_sub(2).min(width.saturating_sub(2)) as u16;
                out.push(RenderedLine::with_inline(
                    line,
                    Some(target),
                    smallvec![(2, content_w, target)],
                ));
            }
            continue;
        }
        if row_has_chip {
            spans.push(Span::raw("  "));
            col += 2;
        }
        spans.push(Span::styled(label, st));
        targets.push((col as u16, w as u16, target));
        col += w;
        row_has_chip = true;
    }
    if row_has_chip {
        out.push(RenderedLine::with_inline(Line::from(spans), None, targets));
    }
}
