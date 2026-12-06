//! Right Pane: Rich HTML Email Reading Pane orchestration, toolbar, and cached thread stream.

use std::collections::HashMap;
use std::sync::Arc;

use bitefoundry_html::layout::{wrap_styled_spans, WrapPrefix};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::{
    img_preview::{self, RenderedTerminalImage},
    models::{MailMessage, RichBlock},
    parser,
    ui::{
        app::{AppState, Focus, UiState},
        hitmap::{ButtonId, HitMap, HitTarget},
        masthead,
        theme::Theme,
    },
};

#[cfg(test)]
use super::cache::RENDERED_MAIL_MESSAGES;
use super::{
    cache::{
        compute_mail_msg_render_key, compute_reader_env_sig, compute_reader_sig,
        render_scrolled_stream, ReaderInlineImages, ReaderMailContent, ReaderStream,
        MAIL_MSG_RENDER_CACHE, MAIL_READER_CACHE,
    },
    thread_msg::render_single_thread_message,
    RenderedLine,
};

pub fn draw_reader(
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

    app.ensure_displayed_mail_details_local(ui);
    ReaderMailContent::refresh(
        &mut ui.mail_reader_content,
        app.active_mail(),
        app.mail_data_gen,
    );

    draw_reader_toolbar(frame, area, app, ui, hitmap);

    let mut body_area = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    );
    ui.mail_read_scroll.area = body_area;
    if body_area.height == 0 {
        return;
    }

    let Some(selected_mail) = app.active_mail() else {
        ui.mail_read_scroll.total_lines = 0;
        frame.render_widget(
            Paragraph::new(" Select an email to read (c: compose · Ctrl+K: jump)")
                .style(ui.theme.muted_style())
                .wrap(Wrap { trim: false }),
            body_area,
        );
        return;
    };

    let thread_msgs = collect_thread_messages(app, ui, selected_mail);
    // The subject of the newest thread item heads the reader, whichever item is selected.
    let fixed_title = if let Some((band, body)) =
        masthead::split_reader_with_masthead(body_area, app.config.typography)
    {
        let latest = thread_msgs[thread_msgs.len() - 1];
        ui.masthead = masthead::draw_masthead(
            frame,
            band,
            latest.effective_subject(),
            subject_badge_spans(latest, thread_msgs.len(), &ui.theme),
            &ui.theme,
        );
        body_area = body;
        ui.mail_read_scroll.area = body_area;
        true
    } else {
        false
    };
    let width = (body_area.width as usize).max(16);
    let thumb_cols = width.saturating_sub(4).clamp(24, 72) as u16;
    let thumb_rows = 16u16;
    let cell_px = ui.graphics_caps.cell_px;
    let inline_bg = img_preview::color_to_rgb(
        ui.theme.bg_canvas,
        img_preview::color_to_rgb(ui.theme.bg_card, (20, 22, 26)),
    );

    let sig = compute_reader_sig(
        &thread_msgs,
        app.active_mail_id.as_deref(),
        &app.expanded_thread_ids,
        &app.expanded_quoted_ids,
        app.mail_data_gen,
        ui.inline_images,
        ui.show_link_urls,
        app.image_cache_gen,
        width,
        cell_px,
        inline_bg,
        &ui.theme,
        fixed_title,
    );

    let reader = if let Some(cached) = MAIL_READER_CACHE.with(|c| c.borrow_mut().get(sig)) {
        cached
    } else {
        let inline_images = thread_inline_images(app, ui, &thread_msgs);
        let thumbs = if ui.inline_images {
            Some(&app.image_cache)
        } else {
            None
        };
        let selected_blocks = app.active_mail_id.as_deref().zip(
            ui.mail_reader_content
                .as_ref()
                .map(|content| content.blocks.as_ref()),
        );
        let built = build_reader_stream_cached(
            &thread_msgs,
            app.active_mail_id.as_deref(),
            &app.expanded_thread_ids,
            &app.expanded_quoted_ids,
            &ui.theme,
            width,
            thumbs,
            (thumb_cols, thumb_rows),
            cell_px,
            inline_bg,
            ui.show_link_urls,
            selected_blocks,
            fixed_title,
        );
        let built = (built, inline_images);
        MAIL_READER_CACHE.with(|c| c.borrow_mut().insert(sig, built.clone()));
        built
    };
    let (stream, inline_images) = reader;
    // `thread_msgs` borrowed `app` until here; requesting images needs it mutably.
    for (msg_id, att) in inline_images.iter() {
        app.request_mail_image(
            msg_id.clone(),
            att.clone(),
            thumb_cols,
            thumb_rows,
            cell_px,
            inline_bg,
        );
    }

    let height = body_area.height as usize;
    let total_lines = stream.total_lines();
    ui.mail_read_scroll.total_lines = total_lines;
    let max_off = total_lines.saturating_sub(height);
    ui.mail_read_scroll.offset = ui.mail_read_scroll.offset.min(max_off);

    render_scrolled_stream(
        frame,
        body_area,
        &stream,
        ui.mail_read_scroll.offset,
        height,
        hitmap,
    );
}

fn collect_thread_messages<'a>(
    app: &'a AppState,
    ui: &UiState,
    selected_mail: &'a MailMessage,
) -> Vec<&'a MailMessage> {
    if !ui.group_threads {
        return vec![selected_mail];
    }
    let Some(cid) = selected_mail
        .conversation_id
        .as_deref()
        .filter(|s| !s.is_empty())
    else {
        return vec![selected_mail];
    };
    let mut list: Vec<&MailMessage> = app
        .mail_messages
        .iter()
        .filter(|m| m.conversation_id.as_deref() == Some(cid))
        .collect();
    list.sort_by(|a, b| a.received_at.cmp(&b.received_at));
    let total = list.len();
    let active_id = app.active_mail_id.as_deref();
    for (pos, msg) in list.iter_mut().enumerate() {
        let is_expanded = pos + 1 == total
            || active_id == Some(msg.id.as_str())
            || app.expanded_thread_ids.contains(&msg.id);
        if is_expanded {
            if let Some(full) = app.mail_detail_cache.get(&msg.id) {
                *msg = full;
            } else if let Some(pinned) = app.pinned_mail.as_ref().filter(|p| p.id == msg.id) {
                *msg = pinned;
            }
        }
    }
    if list.is_empty() {
        vec![selected_mail]
    } else {
        list
    }
}

/// The images of the open thread items, as `(message id, attachment)` pairs for inline thumbnails.
fn thread_inline_images(
    app: &AppState,
    ui: &UiState,
    thread_msgs: &[&MailMessage],
) -> ReaderInlineImages {
    let mut images = Vec::new();
    if !ui.inline_images {
        return images.into();
    }
    for (t_pos, msg) in thread_msgs.iter().enumerate() {
        let is_last = t_pos + 1 == thread_msgs.len();
        let is_active = app.active_mail_id.as_deref() == Some(msg.id.as_str());
        if !is_last && !is_active && !app.expanded_thread_ids.contains(&msg.id) {
            continue;
        }
        if is_active {
            if let Some(content) = ui
                .mail_reader_content
                .as_ref()
                .filter(|c| c.mail_id == msg.id)
            {
                for att in &content.image_attachments {
                    images.push((msg.id.clone(), att.clone()));
                }
                continue;
            }
        }
        for att in parser::effective_mail_attachments(msg).iter() {
            if img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name)) {
                images.push((msg.id.clone(), att.clone()));
            }
        }
    }
    images.into()
}

fn draw_reader_toolbar(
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

    let mail_opt = app.active_mail();
    let zoomed = ui.zoomed_pane == Some(Focus::Reader);
    let content = ui.mail_reader_content.as_ref();
    let has_attachments = mail_opt.is_some_and(|m| m.has_attachments)
        || content.is_some_and(|parsed| parsed.has_attachments);
    let has_img = content.is_some_and(|parsed| parsed.has_images);
    let has_quoted = content.is_some_and(|parsed| parsed.has_quoted);
    let zoom_badge = format!("[{} ZOOM]", ui.icons.zoom);
    let mut buttons: Vec<(&str, &str, ButtonId)> = Vec::with_capacity(14);
    if zoomed {
        buttons.push((
            zoom_badge.as_str(),
            zoom_badge.as_str(),
            ButtonId::ZoomToggle,
        ));
        buttons.push(("[z] Unzoom", "[z]", ButtonId::ZoomToggle));
    }
    buttons.extend([
        ("[r Reply]", "[r]", ButtonId::MailReply),
        ("[R All]", "[R]", ButtonId::MailReplyAll),
        ("[f Fwd]", "[f]", ButtonId::MailForward),
        ("[e Archive]", "[e]", ButtonId::MailArchive),
        (
            if mail_opt.is_some_and(|mail| mail.is_read) {
                "[u Unread]"
            } else {
                "[u Read]"
            },
            "[u]",
            ButtonId::MailToggleRead,
        ),
        ("[s Flag]", "[s]", ButtonId::MailToggleFlag),
        ("[m Move]", "[m]", ButtonId::MailMove),
        ("[Del]", "[Del]", ButtonId::MailDelete),
    ]);
    if mail_opt.is_some() {
        buttons.push(("[H: HTML]", "[H: HTML]", ButtonId::HtmlPreview));
    }
    if has_attachments {
        buttons.push(("[A Attach]", "[A]", ButtonId::Attachments));
    }
    if has_img {
        buttons.push(("[v Image]", "[v]", ButtonId::ImagePreview));
    }
    if has_quoted {
        buttons.push(("[q Quote]", "[q]", ButtonId::ExpandQuoted));
    }

    let full_w: u16 = buttons
        .iter()
        .map(|(full, _, _)| UnicodeWidthStr::width(*full) as u16 + 1)
        .sum();
    let use_compact = full_w > area.width.saturating_sub(1);

    let mut x = area.x + 1;
    for (full, compact, btn_id) in buttons {
        let label = if use_compact { compact } else { full };
        let w = UnicodeWidthStr::width(label) as u16;
        if x.saturating_add(w) > area.right() {
            break;
        }
        let st = if ui.focus() == Focus::Reader {
            bar_style.fg(theme.accent)
        } else {
            bar_style.fg(theme.fg_secondary)
        };
        let r = Rect::new(x, area.y, w, 1);
        frame.render_widget(Paragraph::new(Span::styled(label, st)), r);
        hitmap.add(r, HitTarget::Button(btn_id));
        x = x.saturating_add(w + 1);
    }
}

pub fn build_reader_lines(
    thread_msgs: &[MailMessage],
    expanded_threads: &std::collections::HashSet<String>,
    expanded_quoted: &std::collections::HashSet<String>,
    theme: &Theme,
    width: usize,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
) -> Vec<RenderedLine> {
    build_reader_lines_with_opts(
        thread_msgs,
        expanded_threads,
        expanded_quoted,
        theme,
        width,
        image_cache,
        thumb_dims,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_reader_lines_with_opts(
    thread_msgs: &[MailMessage],
    expanded_threads: &std::collections::HashSet<String>,
    expanded_quoted: &std::collections::HashSet<String>,
    theme: &Theme,
    width: usize,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    show_link_urls: bool,
) -> Vec<RenderedLine> {
    let default_cell_px = img_preview::TerminalGraphicsCaps::default().cell_px;
    let inline_bg = img_preview::color_to_rgb(
        theme.bg_canvas,
        img_preview::color_to_rgb(theme.bg_card, (20, 22, 26)),
    );
    build_reader_lines_with_selected(
        thread_msgs,
        None,
        expanded_threads,
        expanded_quoted,
        theme,
        width,
        image_cache,
        thumb_dims,
        default_cell_px,
        inline_bg,
        show_link_urls,
        None,
    )
}

/// Flag, high-importance and thread-size badges that follow the subject.
fn subject_badge_spans(latest: &MailMessage, total: usize, theme: &Theme) -> Vec<Span<'static>> {
    let mut badges = Vec::new();
    if latest.flagged {
        badges.push(Span::styled("  ⚑", Style::default().fg(theme.warning)));
    }
    if latest.importance.eq_ignore_ascii_case("high") {
        badges.push(Span::styled(
            "  ❗High",
            Style::default()
                .fg(theme.error)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if total > 1 {
        badges.push(Span::styled(
            format!("  [{total} messages]"),
            theme.muted_style(),
        ));
    }
    badges
}

fn build_subject_header_lines(
    latest: &MailMessage,
    total: usize,
    theme: &Theme,
    width: usize,
) -> Vec<RenderedLine> {
    let mut subj_spans = vec![Span::styled(
        latest.effective_subject().to_string(),
        theme.subject_style().add_modifier(Modifier::BOLD),
    )];
    subj_spans.extend(subject_badge_spans(latest, total, theme));
    let p2 = [Span::raw("  ")];
    wrap_styled_spans(
        &subj_spans,
        width,
        WrapPrefix {
            first: &p2,
            cont: &p2,
        },
    )
    .into_iter()
    .map(RenderedLine::plain)
    .collect()
}

pub(super) fn reader_hairline(width: usize) -> String {
    if width > 4 {
        format!("  {}", "─".repeat(width - 4))
    } else {
        "─".repeat(width)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_reader_stream_cached(
    thread_msgs: &[&MailMessage],
    active_id: Option<&str>,
    expanded_threads: &std::collections::HashSet<String>,
    expanded_quoted: &std::collections::HashSet<String>,
    theme: &Theme,
    width: usize,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    show_link_urls: bool,
    selected_blocks: Option<(&str, &[RichBlock])>,
    fixed_title: bool,
) -> ReaderStream {
    let total = thread_msgs.len();
    let latest = &thread_msgs[total - 1];
    // A fixed masthead shows the subject; the stream keeps every per-message segment.
    let subject_lines = if fixed_title {
        Vec::new()
    } else {
        build_subject_header_lines(latest, total, theme, width)
    };

    let mut builder = bitefoundry_tui_chrome::SegmentedLineStreamBuilder::with_capacity(
        subject_lines.len() + total * 2,
    );

    if !subject_lines.is_empty() {
        builder.push_segment(None, Arc::from(subject_lines));
    }

    let env_sig =
        compute_reader_env_sig(theme, image_cache.is_some(), thumb_dims, cell_px, inline_bg);

    MAIL_MSG_RENDER_CACHE.with(|cache_cell| {
        let mut msg_cache = cache_cell.borrow_mut();
        let frame = msg_cache.bump_frame();

        for (t_pos, msg) in thread_msgs.iter().enumerate() {
            let is_last = t_pos + 1 == total;
            let is_active = active_id == Some(msg.id.as_str());
            let is_expanded = is_last || is_active || expanded_threads.contains(&msg.id);
            let collapsible = !is_last && !is_active;
            let quote_expanded = expanded_quoted.contains(&msg.id);
            let cached_blocks = selected_blocks
                .filter(|(id, _)| *id == msg.id)
                .map(|(_, blocks)| blocks);

            if t_pos > 0 {
                builder.push_line(
                    None,
                    RenderedLine::plain(Line::from(Span::styled(
                        reader_hairline(width),
                        theme.subtle_style(),
                    ))),
                );
            }

            let key = compute_mail_msg_render_key(
                msg,
                env_sig,
                width,
                is_expanded,
                collapsible,
                quote_expanded,
                show_link_urls,
                image_cache,
                thumb_dims,
                cell_px,
                inline_bg,
                cached_blocks,
            );

            let lines = if let Some(hit) = msg_cache.get_cloned(&key, frame) {
                hit
            } else {
                #[cfg(test)]
                RENDERED_MAIL_MESSAGES.with(|c| c.set(c.get() + 1));
                let mut msg_lines = Vec::new();
                // Render with canonical thread_pos = 0; viewport pass remaps HitTargets to `t_pos`.
                render_single_thread_message(
                    &mut msg_lines,
                    msg,
                    0,
                    is_expanded,
                    collapsible,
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
                let built: Arc<[RenderedLine]> = Arc::from(msg_lines);
                msg_cache.insert(key, frame, Arc::clone(&built));
                built
            };

            if !lines.is_empty() {
                builder.push_segment(Some(t_pos), lines);
            }
        }
    });

    builder.build()
}

#[allow(clippy::too_many_arguments)]
fn build_reader_lines_with_selected(
    thread_msgs: &[MailMessage],
    active_id: Option<&str>,
    expanded_threads: &std::collections::HashSet<String>,
    expanded_quoted: &std::collections::HashSet<String>,
    theme: &Theme,
    width: usize,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    show_link_urls: bool,
    selected_blocks: Option<(&str, &[RichBlock])>,
) -> Vec<RenderedLine> {
    let total = thread_msgs.len();
    let latest = &thread_msgs[total - 1];
    let mut out = build_subject_header_lines(latest, total, theme, width);

    for (t_pos, msg) in thread_msgs.iter().enumerate() {
        let is_last = t_pos + 1 == total;
        // The selected message (a search jump or an Unread/Flagged pick may land on an older one)
        // is always open, like the newest; other older items open on click / `E`.
        let is_active = active_id == Some(msg.id.as_str());
        let is_expanded = is_last || is_active || expanded_threads.contains(&msg.id);
        let collapsible = !is_last && !is_active;
        let quote_expanded = expanded_quoted.contains(&msg.id);
        let cached_blocks = selected_blocks
            .filter(|(id, _)| *id == msg.id)
            .map(|(_, blocks)| blocks);

        if t_pos > 0 {
            out.push(RenderedLine::plain(Line::from(Span::styled(
                reader_hairline(width),
                theme.subtle_style(),
            ))));
        }

        render_single_thread_message(
            &mut out,
            msg,
            t_pos,
            is_expanded,
            collapsible,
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

    out
}
