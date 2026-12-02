//! Rich HTML email block rendering: paragraphs, headings, quotes, lists, code blocks,
//! tables, attachment/inline-image chips, and foldable quoted reply history.

use std::collections::HashMap;

use bitefoundry_html::layout::{
    render_wrapped_table, wrap_styled_spans, TableAlign, TableBorder, TableSpec, WrapPrefix,
};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use smallvec::smallvec;
use unicode_width::UnicodeWidthStr;

use crate::{
    img_preview::RenderedTerminalImage,
    models::{MailAttachment, MailMessage, RichBlock, RichSpan},
    ui::{app::AppState, hitmap::HitTarget, theme::Theme},
};

use super::{text::truncate, RenderedLine};

struct BlockRenderCtx<'a> {
    msg: &'a MailMessage,
    thread_pos: usize,
    eff_attachments: &'a [MailAttachment],
    quote_expanded: bool,
    indent: &'a str,
    indent_w: usize,
    width: usize,
    body_w: usize,
    total_w: usize,
    theme: &'a Theme,
    image_cache: Option<&'a HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    show_link_urls: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_email_blocks(
    out: &mut Vec<RenderedLine>,
    blocks: &[RichBlock],
    msg: &MailMessage,
    thread_pos: usize,
    eff_attachments: &[MailAttachment],
    quote_expanded: bool,
    indent: &str,
    width: usize,
    theme: &Theme,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    show_link_urls: bool,
) {
    let indent_w = UnicodeWidthStr::width(indent);
    let body_w = width.saturating_sub(indent_w + 1).max(1);
    let ctx = BlockRenderCtx {
        msg,
        thread_pos,
        eff_attachments,
        quote_expanded,
        indent,
        indent_w,
        width,
        body_w,
        total_w: indent_w + body_w,
        theme,
        image_cache,
        thumb_dims,
        cell_px,
        inline_bg,
        show_link_urls,
    };

    for block in blocks {
        match block {
            RichBlock::Paragraph(spans) => {
                for line_spans in wrap_rich_spans(spans, ctx.body_w, ctx.theme, ctx.show_link_urls)
                {
                    let mut full = vec![Span::raw(ctx.indent.to_string())];
                    full.extend(line_spans);
                    out.push(RenderedLine::plain(Line::from(full)));
                }
            }
            RichBlock::Heading { level, spans } => {
                render_heading_block(out, *level, spans, &ctx);
            }
            RichBlock::Quote(spans) => {
                for line_spans in wrap_rich_spans(
                    spans,
                    ctx.body_w.saturating_sub(2),
                    ctx.theme,
                    ctx.show_link_urls,
                ) {
                    let mut full = vec![
                        Span::raw(ctx.indent.to_string()),
                        Span::styled("│ ", ctx.theme.quote_style()),
                    ];
                    for s in line_spans {
                        full.push(Span::styled(
                            s.content.into_owned(),
                            ctx.theme.quote_style(),
                        ));
                    }
                    out.push(RenderedLine::plain(Line::from(full)));
                }
            }
            RichBlock::BulletList(items) => {
                render_bullet_list_block(out, items, &ctx);
            }
            RichBlock::CodeBlock { lang, code } => {
                render_code_block(out, lang.as_deref(), code, &ctx);
            }
            RichBlock::Table { headers, rows } => {
                render_table_block(
                    out,
                    headers,
                    rows,
                    ctx.indent,
                    ctx.body_w,
                    ctx.theme,
                    ctx.show_link_urls,
                );
            }
            RichBlock::Divider => {
                out.push(RenderedLine::plain(Line::from(Span::styled(
                    format!("{}{}", ctx.indent, "─".repeat(ctx.body_w.min(48))),
                    ctx.theme.subtle_style(),
                ))));
            }
            RichBlock::AttachmentChip { id, name } => {
                render_attachment_chip_block(out, id, name.as_deref(), &ctx);
            }
            RichBlock::InlineImageChip {
                src,
                content_id,
                index,
            } => {
                render_inline_image_block(out, src, content_id.as_deref(), *index, &ctx);
            }
            RichBlock::QuotedHistory { line_count, blocks } => {
                render_quoted_history_block(out, *line_count, blocks, &ctx);
            }
        }
    }
}

fn render_heading_block(
    out: &mut Vec<RenderedLine>,
    level: u8,
    spans: &[RichSpan],
    ctx: &BlockRenderCtx<'_>,
) {
    let prefix = match level {
        1 => "# ",
        2 => "## ",
        _ => "### ",
    };
    for (i, line_spans) in wrap_rich_spans(
        spans,
        ctx.body_w.saturating_sub(prefix.len()),
        ctx.theme,
        ctx.show_link_urls,
    )
    .into_iter()
    .enumerate()
    {
        let mut full = vec![Span::styled(
            if i == 0 {
                format!("{}{prefix}", ctx.indent)
            } else {
                format!("{}  ", ctx.indent)
            },
            ctx.theme.accent_style().add_modifier(Modifier::BOLD),
        )];
        for s in line_spans {
            full.push(Span::styled(
                s.content.into_owned(),
                s.style.add_modifier(Modifier::BOLD),
            ));
        }
        out.push(RenderedLine::plain(Line::from(full)));
    }
}

fn render_bullet_list_block(
    out: &mut Vec<RenderedLine>,
    items: &[Vec<RichSpan>],
    ctx: &BlockRenderCtx<'_>,
) {
    for item in items {
        for (i, line_spans) in wrap_rich_spans(
            item,
            ctx.body_w.saturating_sub(2),
            ctx.theme,
            ctx.show_link_urls,
        )
        .into_iter()
        .enumerate()
        {
            let mut full = vec![Span::raw(ctx.indent.to_string())];
            if i == 0 {
                full.push(Span::styled("• ", ctx.theme.accent_style()));
            } else {
                full.push(Span::raw("  "));
            }
            full.extend(line_spans);
            out.push(RenderedLine::plain(Line::from(full)));
        }
    }
}

fn render_code_block(
    out: &mut Vec<RenderedLine>,
    lang: Option<&str>,
    code: &str,
    ctx: &BlockRenderCtx<'_>,
) {
    let theme = ctx.theme;
    let code_bg = if theme.no_color || theme.bg_code == Color::Reset {
        None
    } else {
        Some(theme.bg_code)
    };
    let header_text = match lang.filter(|l| !l.is_empty()) {
        Some(l) => format!("┌─ {l}"),
        None => "┌─ code".to_string(),
    };
    let header_trunc = truncate(&header_text, ctx.body_w);
    let header_style = match code_bg {
        Some(bg) => Style::default().fg(theme.fg_muted).bg(bg),
        None => theme.muted_style(),
    };
    let mut top = vec![
        Span::raw(ctx.indent.to_string()),
        Span::styled(header_trunc.clone(), header_style),
    ];
    if let Some(bg) = code_bg {
        let used = UnicodeWidthStr::width(header_trunc.as_str());
        if used < ctx.body_w {
            top.push(Span::styled(
                " ".repeat(ctx.body_w - used),
                Style::default().bg(bg),
            ));
        }
    }
    out.push(RenderedLine::plain(Line::from(top)));

    let code_prefix = [
        Span::raw(ctx.indent.to_string()),
        Span::styled("│ ", header_style),
    ];
    let trimmed_code = code.trim_end_matches(['\r', '\n']);
    if !trimmed_code.is_empty() {
        let wrapped = wrap_styled_spans(
            &[Span::styled(trimmed_code.to_string(), theme.code_style())],
            ctx.total_w,
            WrapPrefix {
                first: &code_prefix,
                cont: &code_prefix,
            },
        );
        for mut line in wrapped {
            if let Some(bg) = code_bg {
                let used = line.width();
                if used < ctx.total_w {
                    line.spans.push(Span::styled(
                        " ".repeat(ctx.total_w - used),
                        Style::default().bg(bg),
                    ));
                }
            }
            out.push(RenderedLine::plain(line));
        }
    }

    let mut bot = vec![
        Span::raw(ctx.indent.to_string()),
        Span::styled("└─", header_style),
    ];
    if let Some(bg) = code_bg {
        if ctx.body_w > 2 {
            bot.push(Span::styled(
                " ".repeat(ctx.body_w - 2),
                Style::default().bg(bg),
            ));
        }
    }
    out.push(RenderedLine::plain(Line::from(bot)));
}

fn render_attachment_chip_block(
    out: &mut Vec<RenderedLine>,
    id: &str,
    name: Option<&str>,
    ctx: &BlockRenderCtx<'_>,
) {
    let att_idx = ctx
        .eff_attachments
        .iter()
        .position(|a| a.id == id)
        .unwrap_or(0);
    let label = name.unwrap_or(id);
    let chip = format!("[FILE {label}]");
    let target = HitTarget::Attachment {
        thread_pos: ctx.thread_pos,
        attach_index: att_idx,
    };
    let prefix_spans = [Span::raw(ctx.indent.to_string())];
    for line in wrap_styled_spans(
        &[Span::styled(
            chip,
            ctx.theme.accent_style().add_modifier(Modifier::BOLD),
        )],
        ctx.total_w,
        WrapPrefix {
            first: &prefix_spans,
            cont: &prefix_spans,
        },
    ) {
        let content_w = line.width().saturating_sub(ctx.indent_w).min(ctx.body_w) as u16;
        out.push(RenderedLine::with_inline(
            line,
            None,
            smallvec![(ctx.indent_w as u16, content_w, target)],
        ));
    }
}

fn render_inline_image_block(
    out: &mut Vec<RenderedLine>,
    src: &str,
    content_id: Option<&str>,
    index: usize,
    ctx: &BlockRenderCtx<'_>,
) {
    let att_idx = resolve_mail_attachment_index(ctx.eff_attachments, src, content_id, index);
    let att_name = ctx
        .eff_attachments
        .get(att_idx)
        .map(|a| a.name.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("inline-image");
    let chip = format!("[IMG {att_name}]");
    let target = HitTarget::Attachment {
        thread_pos: ctx.thread_pos,
        attach_index: att_idx,
    };
    let prefix_spans = [Span::raw(ctx.indent.to_string())];
    for line in wrap_styled_spans(
        &[Span::styled(
            chip,
            ctx.theme.accent_style().add_modifier(Modifier::BOLD),
        )],
        ctx.total_w,
        WrapPrefix {
            first: &prefix_spans,
            cont: &prefix_spans,
        },
    ) {
        let content_w = line.width().saturating_sub(ctx.indent_w).min(ctx.body_w) as u16;
        out.push(RenderedLine::with_inline(
            line,
            Some(target),
            smallvec![(ctx.indent_w as u16, content_w, target)],
        ));
    }

    if let (Some(cache), Some(att)) = (ctx.image_cache, ctx.eff_attachments.get(att_idx)) {
        let key = AppState::image_cache_key(
            &ctx.msg.id,
            &att.id,
            ctx.thumb_dims.0,
            ctx.thumb_dims.1,
            ctx.cell_px,
            ctx.inline_bg,
        );
        if let Some(rendered) = cache.get(&key) {
            for thumb_line in &rendered.lines {
                let mut full = vec![Span::raw(ctx.indent.to_string())];
                full.extend(thumb_line.spans.clone());
                out.push(RenderedLine::clickable(Line::from(full), target));
            }
            let meta = format!(
                "↳ {}x{} ({}) · click or Alt+v for HD preview",
                rendered.width_px, rendered.height_px, rendered.format_label
            );
            for line in wrap_styled_spans(
                &[Span::styled(meta, ctx.theme.muted_style())],
                ctx.total_w,
                WrapPrefix {
                    first: &prefix_spans,
                    cont: &prefix_spans,
                },
            ) {
                out.push(RenderedLine::clickable(line, target));
            }
        }
    }
}

fn render_quoted_history_block(
    out: &mut Vec<RenderedLine>,
    line_count: usize,
    blocks: &[RichBlock],
    ctx: &BlockRenderCtx<'_>,
) {
    let target = HitTarget::QuotedToggle(ctx.thread_pos);
    let toggle_label = if ctx.quote_expanded {
        format!("▾ Quoted reply ({line_count} lines) — press q to collapse")
    } else {
        format!("▸ Quoted reply ({line_count} lines) — press q to expand")
    };
    let prefix_spans = [Span::raw(ctx.indent.to_string())];
    for line in wrap_styled_spans(
        &[Span::styled(
            toggle_label,
            ctx.theme.accent_style().add_modifier(Modifier::ITALIC),
        )],
        ctx.total_w,
        WrapPrefix {
            first: &prefix_spans,
            cont: &prefix_spans,
        },
    ) {
        out.push(RenderedLine::clickable(line, target));
    }
    if ctx.quote_expanded {
        let nested_indent = format!("{}│ ", ctx.indent);
        render_email_blocks(
            out,
            blocks,
            ctx.msg,
            ctx.thread_pos,
            ctx.eff_attachments,
            true,
            &nested_indent,
            ctx.width,
            ctx.theme,
            None,
            ctx.thumb_dims,
            ctx.cell_px,
            ctx.inline_bg,
            ctx.show_link_urls,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_table_block(
    out: &mut Vec<RenderedLine>,
    headers: &[Vec<RichSpan>],
    rows: &[Vec<Vec<RichSpan>>],
    indent: &str,
    body_w: usize,
    theme: &Theme,
    show_link_urls: bool,
) {
    let cols = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return;
    }

    let styled_headers: Vec<Vec<Span<'static>>> = headers
        .iter()
        .map(|cell| rich_spans_to_styled_spans(cell, theme, show_link_urls))
        .collect();
    let styled_rows: Vec<Vec<Vec<Span<'static>>>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| rich_spans_to_styled_spans(cell, theme, show_link_urls))
                .collect()
        })
        .collect();
    let alignments = vec![TableAlign::Left; cols];
    let prefix = [Span::raw(indent.to_string())];
    let indent_w = UnicodeWidthStr::width(indent);
    let spec = TableSpec {
        headers: &styled_headers,
        rows: &styled_rows,
        alignments: &alignments,
        border: TableBorder::Box,
        prefix: &prefix,
        border_style: theme.subtle_style(),
        header_style: Style::default()
            .fg(theme.fg_primary)
            .add_modifier(Modifier::BOLD),
        cell_style: Style::default().fg(theme.fg_secondary),
    };
    for line in render_wrapped_table(&spec, indent_w + body_w) {
        out.push(RenderedLine::plain(line));
    }
}

fn resolve_mail_attachment_index(
    attachments: &[MailAttachment],
    src: &str,
    content_id: Option<&str>,
    fallback_idx: usize,
) -> usize {
    if let Some(cid) = content_id {
        let norm = cid.trim().trim_start_matches('<').trim_end_matches('>');
        if let Some(pos) = attachments.iter().position(|a| {
            a.content_id.as_deref().is_some_and(|existing| {
                existing
                    .trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .eq_ignore_ascii_case(norm)
            })
        }) {
            return pos;
        }
    }
    if let Some(pos) = attachments.iter().position(|a| a.id == src) {
        return pos;
    }
    fallback_idx.min(attachments.len().saturating_sub(1))
}

fn should_append_inline_href(label: &str, url: &str) -> bool {
    let u = url.trim();
    if u.is_empty() {
        return false;
    }
    let lower_u = u.to_ascii_lowercase();
    if !(lower_u.starts_with("https://") || lower_u.starts_with("http://")) {
        return false;
    }
    let t = label.trim();
    if t.is_empty() {
        return false;
    }
    let lower_t = t.to_ascii_lowercase();
    !(lower_t == lower_u
        || lower_t.trim_end_matches('/') == lower_u.trim_end_matches('/')
        || lower_t.contains(&lower_u))
}

fn rich_spans_to_styled_spans(
    rich: &[RichSpan],
    theme: &Theme,
    show_link_urls: bool,
) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut active_link_label = String::new();

    for (idx, piece) in rich.iter().enumerate() {
        let mut style = Style::default();
        if piece.style.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if piece.style.italic {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if piece.style.strike {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        if piece.style.underline {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        if piece.style.code {
            style = theme.code_style();
        }
        if piece.style.link_url.is_some() {
            style = style.fg(theme.accent).add_modifier(Modifier::UNDERLINED);
            active_link_label.push_str(&piece.text);
        } else {
            active_link_label.clear();
        }

        if !piece.text.is_empty() {
            out.push(Span::styled(piece.text.clone(), style));
        }

        if show_link_urls {
            if let Some(ref url) = piece.style.link_url {
                let next_same = rich.get(idx + 1).and_then(|n| n.style.link_url.as_deref())
                    == Some(url.as_str());
                if !next_same {
                    if should_append_inline_href(&active_link_label, url) {
                        out.push(Span::styled(
                            format!(" ({})", url.trim()),
                            theme.muted_style(),
                        ));
                    }
                    active_link_label.clear();
                }
            }
        }
    }

    out
}

fn wrap_rich_spans(
    rich: &[RichSpan],
    width: usize,
    theme: &Theme,
    show_link_urls: bool,
) -> Vec<Vec<Span<'static>>> {
    let limit = width.max(1);
    let styled = rich_spans_to_styled_spans(rich, theme, show_link_urls);
    wrap_styled_spans(&styled, limit, WrapPrefix::empty())
        .into_iter()
        .map(|line| line.spans)
        .collect()
}
