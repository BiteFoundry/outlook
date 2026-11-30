//! Tab 1 (`Mail`): Message List Pane (Cozy / Compact, thread grouping, Focused/Unread filters)
//! and Rich HTML Email Reading Pane (`Table`, `CodeBlock`, `QuotedHistory` folding, Meeting Invite
//! RSVP banner, and viewport-driven Halfblock inline thumbnails clickable for HD Sixel preview).

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use bitefoundry_html::layout::{
    render_wrapped_table, wrap_styled_spans, TableAlign, TableBorder, TableSpec, WrapPrefix,
};
use chrono::{DateTime, Local};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
    Frame,
};
use rustc_hash::{FxHashMap, FxHasher};
use smallvec::{smallvec, SmallVec};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    config::DensityMode,
    img_preview::{self, RenderedTerminalImage},
    models::{
        EventRsvpAction, MailAttachment, MailMessage, MeetingRequestInfo, RichBlock, RichSpan,
    },
    parser,
    ui::{
        app::{AppState, Focus, MailListRow, UiState},
        hitmap::{ButtonId, HitMap, HitTarget},
        theme::Theme,
    },
};

// ---------------------------------------------------------------------------
// Shared DualHasher, LineSliceCache, and RenderedLine (reused across views)
// ---------------------------------------------------------------------------

pub struct DualHasher {
    h1: DefaultHasher,
    h2: u64,
}

impl DualHasher {
    pub fn new(seed: u64) -> Self {
        let mut h1 = DefaultHasher::new();
        seed.hash(&mut h1);
        Self {
            h1,
            h2: seed ^ 0x9e37_79b9_7f4a_7c15,
        }
    }

    pub fn write_hash<T: Hash>(&mut self, val: &T) {
        val.hash(&mut self.h1);
        let mut sub = DefaultHasher::new();
        val.hash(&mut sub);
        let v = sub.finish();
        self.h2 = self
            .h2
            .wrapping_mul(0x517c_c1b7_2722_0a95)
            .wrapping_add(v ^ (v >> 31));
    }

    pub fn write_str(&mut self, s: &str) {
        s.len().hash(&mut self.h1);
        s.hash(&mut self.h1);
        for b in s.as_bytes() {
            self.h2 = self
                .h2
                .wrapping_mul(0x100_0000_01b3)
                .wrapping_add(*b as u64);
        }
    }

    pub fn finish(&self) -> (u64, u64) {
        (self.h1.finish(), self.h2)
    }
}

pub fn hash_theme_sig(h: &mut DualHasher, theme: &Theme) {
    h.write_hash(&theme.no_color);
    h.write_hash(&theme.ansi16_only);
    h.write_hash(&theme.bg_canvas);
    h.write_hash(&theme.bg_selected);
    h.write_hash(&theme.fg_primary);
    h.write_hash(&theme.fg_secondary);
    h.write_hash(&theme.fg_muted);
    h.write_hash(&theme.accent);
    h.write_hash(&theme.accent_soft);
    h.write_hash(&theme.unread);
    h.write_hash(&theme.warning);
    h.write_hash(&theme.error);
    h.write_hash(&theme.code_fg);
}

#[derive(Debug, Clone)]
pub struct RenderedLine {
    pub line: Line<'static>,
    pub target: Option<HitTarget>,
    pub inline_targets: SmallVec<[(u16, u16, HitTarget); 2]>,
}

impl RenderedLine {
    pub fn plain(line: Line<'static>) -> Self {
        Self {
            line,
            target: None,
            inline_targets: SmallVec::new(),
        }
    }

    pub fn clickable(line: Line<'static>, target: HitTarget) -> Self {
        Self {
            line,
            target: Some(target),
            inline_targets: SmallVec::new(),
        }
    }

    pub fn with_inline(
        line: Line<'static>,
        target: Option<HitTarget>,
        inline_targets: impl Into<SmallVec<[(u16, u16, HitTarget); 2]>>,
    ) -> Self {
        Self {
            line,
            target,
            inline_targets: inline_targets.into(),
        }
    }
}

type LineCacheKey = (u64, u64);
type LineCacheEntry = (LineCacheKey, Arc<[RenderedLine]>);

pub struct LineSliceCache {
    entries: Vec<LineCacheEntry>,
    capacity: usize,
}

impl LineSliceCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            capacity: capacity.max(1),
        }
    }

    pub fn get(&mut self, sig: (u64, u64)) -> Option<Arc<[RenderedLine]>> {
        let pos = self.entries.iter().position(|(k, _)| *k == sig)?;
        if pos + 1 < self.entries.len() {
            let entry = self.entries.remove(pos);
            self.entries.push(entry);
        }
        self.entries.last().map(|(_, v)| Arc::clone(v))
    }

    pub fn insert(&mut self, sig: (u64, u64), val: Arc<[RenderedLine]>) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == sig) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push((sig, val));
    }
}

const MAIL_MSG_RENDER_CACHE_MAX: usize = 256;

const MSG_FLAG_EXPANDED: u8 = 1 << 0;
const MSG_FLAG_COLLAPSIBLE: u8 = 1 << 1;
const MSG_FLAG_QUOTE_EXPANDED: u8 = 1 << 2;
const MSG_FLAG_SHOW_LINK_URLS: u8 = 1 << 3;
const MSG_FLAG_INLINE_IMAGES: u8 = 1 << 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MailMsgRenderKey {
    msg_id_hash: u64,
    rev_hash: u64,
    env_sig: u64,
    width: u16,
    flags: u8,
}

struct MailMsgRenderCache {
    entries: FxHashMap<MailMsgRenderKey, (u64, u64, Arc<[RenderedLine]>)>,
    frame_clock: u64,
    access_seq: u64,
}

impl MailMsgRenderCache {
    fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
            frame_clock: 0,
            access_seq: 0,
        }
    }

    fn bump_frame(&mut self) -> u64 {
        self.frame_clock = self.frame_clock.wrapping_add(1);
        self.frame_clock
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    fn get(&mut self, key: &MailMsgRenderKey, frame: u64) -> Option<Arc<[RenderedLine]>> {
        let seq = self.next_seq();
        let entry = self.entries.get_mut(key)?;
        entry.0 = frame;
        entry.1 = seq;
        Some(Arc::clone(&entry.2))
    }

    fn insert(&mut self, key: MailMsgRenderKey, frame: u64, val: Arc<[RenderedLine]>) {
        let seq = self.next_seq();
        self.entries.insert(key, (frame, seq, val));
        if self.entries.len() > MAIL_MSG_RENDER_CACHE_MAX {
            self.evict_half(frame);
        }
    }

    fn evict_half(&mut self, current_frame: u64) {
        let target_keep = MAIL_MSG_RENDER_CACHE_MAX / 2;
        if self.entries.len() <= target_keep {
            return;
        }
        let current_frame_count = self
            .entries
            .values()
            .filter(|(f, _, _)| *f == current_frame)
            .count();
        let old_count = self.entries.len() - current_frame_count;
        if old_count > 0
            && current_frame_count > target_keep
            && current_frame_count <= MAIL_MSG_RENDER_CACHE_MAX
        {
            self.entries.retain(|_, (f, _, _)| *f == current_frame);
            return;
        }

        let mut seqs: Vec<u64> = self.entries.values().map(|(_, seq, _)| *seq).collect();
        let pivot_idx = seqs.len().saturating_sub(target_keep);
        let (_, pivot, _) = seqs.select_nth_unstable(pivot_idx);
        let cutoff = *pivot;
        self.entries.retain(|_, (_, seq, _)| *seq >= cutoff);
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

#[derive(Clone)]
enum ReaderSegment {
    Static(RenderedLine),
    Message {
        thread_pos: usize,
        lines: Arc<[RenderedLine]>,
    },
}

#[derive(Clone)]
struct ReaderStream {
    segments: Arc<[ReaderSegment]>,
    /// Cumulative line counts per segment: `prefix_sums[i]` = total lines in `segments[0..=i]`.
    prefix_sums: Arc<[usize]>,
}

impl ReaderStream {
    #[inline]
    fn total_lines(&self) -> usize {
        self.prefix_sums.last().copied().unwrap_or(0)
    }

    /// Slices only the visible viewport `offset..(offset + height)` in O(log S) via
    /// binary search (`partition_point`) over `prefix_sums` without cloning a flat `Vec`.
    fn for_each_visible_line(
        &self,
        offset: usize,
        height: usize,
        mut f: impl FnMut(usize, &RenderedLine, Option<usize>),
    ) {
        let total = self.total_lines();
        let end = offset.saturating_add(height).min(total);
        if offset >= end {
            return;
        }
        let mut seg_idx = self.prefix_sums.partition_point(|&cum| cum <= offset);
        let mut global_idx = offset;
        while global_idx < end && seg_idx < self.segments.len() {
            let seg_start = if seg_idx == 0 {
                0
            } else {
                self.prefix_sums[seg_idx - 1]
            };
            let local_start = global_idx.saturating_sub(seg_start);
            match &self.segments[seg_idx] {
                ReaderSegment::Static(line) => {
                    if local_start == 0 {
                        f(global_idx, line, None);
                        global_idx += 1;
                    }
                }
                ReaderSegment::Message { thread_pos, lines } => {
                    let take = (end - global_idx).min(lines.len().saturating_sub(local_start));
                    for line in &lines[local_start..local_start + take] {
                        f(global_idx, line, Some(*thread_pos));
                        global_idx += 1;
                    }
                }
            }
            seg_idx += 1;
        }
    }
}

struct ReaderStreamCache {
    entries: Vec<(LineCacheKey, ReaderStream)>,
    capacity: usize,
}

impl ReaderStreamCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            capacity: capacity.max(1),
        }
    }

    fn get(&mut self, sig: LineCacheKey) -> Option<ReaderStream> {
        let pos = self.entries.iter().position(|(k, _)| *k == sig)?;
        if pos + 1 < self.entries.len() {
            let entry = self.entries.remove(pos);
            self.entries.push(entry);
        }
        self.entries.last().map(|(_, v)| v.clone())
    }

    fn insert(&mut self, sig: LineCacheKey, val: ReaderStream) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == sig) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push((sig, val));
    }

    fn retain_latest(&mut self) {
        self.entries.drain(..self.entries.len().saturating_sub(1));
    }
}

thread_local! {
    static MAIL_READER_CACHE: RefCell<ReaderStreamCache> = RefCell::new(ReaderStreamCache::new(6));
    static MAIL_MSG_RENDER_CACHE: RefCell<MailMsgRenderCache> = RefCell::new(MailMsgRenderCache::new());
    #[cfg(test)]
    static RENDERED_MAIL_MESSAGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn retain_latest_reader_layout() {
    MAIL_READER_CACHE.with(|cache| cache.borrow_mut().retain_latest());
}

#[inline]
fn remap_hit_target_thread_pos(target: HitTarget, thread_pos: usize) -> HitTarget {
    match target {
        HitTarget::ThreadItem(_) => HitTarget::ThreadItem(thread_pos),
        HitTarget::Attachment { attach_index, .. } => HitTarget::Attachment {
            thread_pos,
            attach_index,
        },
        HitTarget::QuotedToggle(_) => HitTarget::QuotedToggle(thread_pos),
        other => other,
    }
}

fn render_scrolled_stream(
    frame: &mut Frame,
    area: Rect,
    stream: &ReaderStream,
    offset: usize,
    height: usize,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 || height == 0 {
        return;
    }
    let total = stream.total_lines();
    let end = offset.saturating_add(height).min(total);
    let mut visible: Vec<Line<'static>> = Vec::with_capacity(end.saturating_sub(offset));

    stream.for_each_visible_line(offset, height, |global_idx, r, thread_pos_opt| {
        let row_idx = global_idx - offset;
        let y = area.y.saturating_add(row_idx as u16);
        visible.push(r.line.clone());
        let remap = |t: HitTarget| match thread_pos_opt {
            Some(pos) => remap_hit_target_thread_pos(t, pos),
            None => t,
        };
        if let Some(t) = r.target {
            hitmap.add_line(area.x, y, area.width, remap(t));
        }
        for &(col, w, t) in &r.inline_targets {
            let x = area.x.saturating_add(col);
            if x < area.right() {
                let clipped_w = w.min(area.right().saturating_sub(x));
                hitmap.add_line(x, y, clipped_w, remap(t));
            }
        }
    });

    frame.render_widget(Paragraph::new(visible), area);
}

pub(crate) struct ReaderMailContent {
    mail_id: String,
    mail_data_gen: u64,
    body_html_len: usize,
    attachments_len: usize,
    fingerprint: parser::html_in::HtmlCacheKey,
    blocks: Arc<[RichBlock]>,
    image_attachments: Vec<MailAttachment>,
    has_attachments: bool,
    has_images: bool,
    has_quoted: bool,
}

impl ReaderMailContent {
    fn refresh(slot: &mut Option<Self>, mail: Option<&MailMessage>, mail_data_gen: u64) {
        let Some(mail) = mail else {
            *slot = None;
            return;
        };
        if let Some(content) = slot.as_ref() {
            if content.mail_id == mail.id
                && content.mail_data_gen == mail_data_gen
                && content.body_html_len == mail.body_html.len()
                && content.attachments_len == mail.attachments.len()
            {
                return;
            }
        }
        let fingerprint =
            parser::html_in::compute_parse_fingerprint(&mail.body_html, &mail.attachments);
        if let Some(content) = slot.as_mut() {
            if content.mail_id == mail.id && content.fingerprint == fingerprint {
                content.mail_data_gen = mail_data_gen;
                content.body_html_len = mail.body_html.len();
                content.attachments_len = mail.attachments.len();
                return;
            }
        }
        let blocks = parser::parse_message_blocks_arc(&mail.body_html, &mail.attachments);
        let attachments = parser::effective_mail_attachments_from_blocks(mail, &blocks);
        let image_attachments: Vec<MailAttachment> = attachments
            .iter()
            .filter(|att| img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name)))
            .cloned()
            .collect();
        let has_images = !image_attachments.is_empty();
        *slot = Some(Self {
            mail_id: mail.id.clone(),
            mail_data_gen,
            body_html_len: mail.body_html.len(),
            attachments_len: mail.attachments.len(),
            fingerprint,
            has_attachments: !attachments.is_empty(),
            has_images,
            has_quoted: blocks
                .iter()
                .any(|block| matches!(block, RichBlock::QuotedHistory { .. })),
            image_attachments,
            blocks,
        });
    }
}

pub fn render_scrolled_lines(
    frame: &mut Frame,
    area: Rect,
    lines: &[RenderedLine],
    offset: usize,
    height: usize,
    hitmap: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 || height == 0 {
        return;
    }
    let slice: Vec<Line<'static>> = lines
        .iter()
        .skip(offset)
        .take(height)
        .map(|r| r.line.clone())
        .collect();
    frame.render_widget(Paragraph::new(slice), area);

    for (row_idx, r) in lines.iter().skip(offset).take(height).enumerate() {
        let y = area.y.saturating_add(row_idx as u16);
        if let Some(t) = r.target {
            hitmap.add_line(area.x, y, area.width, t);
        }
        for &(col, w, t) in &r.inline_targets {
            let x = area.x.saturating_add(col);
            if x < area.right() {
                let clipped_w = w.min(area.right().saturating_sub(x));
                hitmap.add_line(x, y, clipped_w, t);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Middle Pane: Mail Message List (Cozy / Compact + Thread Grouping)
// ---------------------------------------------------------------------------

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
    let right_w: u16 = right_pills
        .iter()
        .map(|(l, _, _)| UnicodeWidthStr::width(*l) as u16 + 1)
        .sum();
    let title_budget = area.width.saturating_sub(right_w + 2) as usize;
    let raw_title = if zoomed {
        format!(" [{} ZOOM] {folder_title}", ui.icons.zoom)
    } else {
        format!(" {folder_title}")
    };
    let title_text = truncate(&raw_title, title_budget);
    frame.render_widget(
        Paragraph::new(Span::styled(
            title_text,
            bar_style.add_modifier(Modifier::BOLD),
        )),
        Rect::new(area.x, area.y, area.width.saturating_sub(right_w), 1),
    );

    let mut rx = area.right().saturating_sub(right_w);
    for (label, btn_id, active) in right_pills {
        let w = UnicodeWidthStr::width(label) as u16;
        if rx.saturating_add(w) > area.right() {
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

fn format_cozy_row_line1(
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

fn format_compact_row(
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

// ---------------------------------------------------------------------------
// Right Pane: Rich HTML Email Reading Pane
// ---------------------------------------------------------------------------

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

    let body_area = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height.saturating_sub(1),
    );
    ui.mail_read_scroll.area = body_area;
    if body_area.height == 0 {
        return;
    }

    let Some(selected_mail) = app.active_mail().cloned() else {
        ui.mail_read_scroll.total_lines = 0;
        frame.render_widget(
            Paragraph::new(" Select an email to read (c: compose · Ctrl+K: jump)")
                .style(ui.theme.muted_style())
                .wrap(Wrap { trim: false }),
            body_area,
        );
        return;
    };

    // Build thread messages list (either whole conversation thread or just selected message)
    let thread_msgs: Vec<MailMessage> = if ui.group_threads {
        let conv_id = selected_mail
            .conversation_id
            .as_deref()
            .filter(|s| !s.is_empty());
        if let Some(cid) = conv_id {
            let mut list: Vec<MailMessage> = app
                .mail_messages
                .iter()
                .filter(|m| m.conversation_id.as_deref() == Some(cid))
                .cloned()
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
                        *msg = full.clone();
                    } else if let Some(pinned) = app.pinned_mail.as_ref().filter(|p| p.id == msg.id)
                    {
                        *msg = pinned.clone();
                    }
                }
            }
            if list.is_empty() {
                vec![selected_mail]
            } else {
                list
            }
        } else {
            vec![selected_mail]
        }
    } else {
        vec![selected_mail]
    };

    let width = (body_area.width as usize).max(16);
    let thumb_cols = width.saturating_sub(4).clamp(24, 72) as u16;
    let thumb_rows = 16u16;
    let cell_px = ui.graphics_caps.cell_px;
    let inline_bg = img_preview::color_to_rgb(
        ui.theme.bg_canvas,
        img_preview::color_to_rgb(ui.theme.bg_card, (20, 22, 26)),
    );

    // Request inline image decode for visible/expanded messages in thread
    if ui.inline_images {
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
                        app.request_mail_image(
                            msg.id.clone(),
                            att.clone(),
                            thumb_cols,
                            thumb_rows,
                            cell_px,
                            inline_bg,
                        );
                    }
                    continue;
                }
            }
            for att in parser::effective_mail_attachments(msg).iter() {
                if img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name)) {
                    app.request_mail_image(
                        msg.id.clone(),
                        att.clone(),
                        thumb_cols,
                        thumb_rows,
                        cell_px,
                        inline_bg,
                    );
                }
            }
        }
    }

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
    );

    let stream = if let Some(cached) = MAIL_READER_CACHE.with(|c| c.borrow_mut().get(sig)) {
        cached
    } else {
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
        );
        MAIL_READER_CACHE.with(|c| c.borrow_mut().insert(sig, built.clone()));
        built
    };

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
        ("[u Read]", "[u]", ButtonId::MailToggleRead),
        ("[g Flag]", "[g]", ButtonId::MailToggleFlag),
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

#[allow(clippy::too_many_arguments)]
fn compute_reader_sig(
    thread_msgs: &[MailMessage],
    active_id: Option<&str>,
    expanded_threads: &std::collections::HashSet<String>,
    expanded_quoted: &std::collections::HashSet<String>,
    mail_data_gen: u64,
    inline_images: bool,
    show_link_urls: bool,
    image_cache_gen: u64,
    width: usize,
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    theme: &Theme,
) -> (u64, u64) {
    let mut h = DualHasher::new(0x4d41_494c_5245_4144);
    h.write_hash(&mail_data_gen);
    h.write_hash(&thread_msgs.len());
    for m in thread_msgs {
        h.write_str(&m.id);
        h.write_hash(&m.subject.len());
        h.write_hash(&m.is_read);
        h.write_hash(&m.flagged);
        h.write_hash(&m.body_loaded);
        h.write_hash(&m.body_html.len());
        h.write_hash(&m.body_plain.len());
        h.write_hash(&m.preview.len());
        h.write_hash(&m.attachments.len());
        h.write_hash(&expanded_threads.contains(&m.id));
        h.write_hash(&(active_id == Some(m.id.as_str())));
        h.write_hash(&expanded_quoted.contains(&m.id));
        if let Some(ref mr) = m.meeting_request {
            h.write_hash(&1u8);
            h.write_hash(&mr.response_status);
        }
    }
    h.write_hash(&inline_images);
    h.write_hash(&show_link_urls);
    h.write_hash(&image_cache_gen);
    h.write_hash(&width);
    h.write_hash(&cell_px);
    h.write_hash(&inline_bg);
    hash_theme_sig(&mut h, theme);
    h.finish()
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

fn compute_reader_env_sig(
    theme: &Theme,
    inline_images: bool,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
) -> u64 {
    let mut h = DualHasher::new(0x4d41_494c_454e_5601);
    hash_theme_sig(&mut h, theme);
    if inline_images {
        h.write_hash(&thumb_dims);
        h.write_hash(&cell_px);
        h.write_hash(&inline_bg);
    }
    let (a, b) = h.finish();
    a ^ b.rotate_left(17)
}

#[allow(clippy::too_many_arguments)]
fn compute_mail_msg_render_key(
    msg: &MailMessage,
    env_sig: u64,
    width: usize,
    is_expanded: bool,
    collapsible: bool,
    quote_expanded: bool,
    show_link_urls: bool,
    image_cache: Option<&HashMap<String, RenderedTerminalImage>>,
    thumb_dims: (u16, u16),
    cell_px: (u16, u16),
    inline_bg: (u8, u8, u8),
    cached_blocks: Option<&[RichBlock]>,
) -> MailMsgRenderKey {
    let mut id_h = FxHasher::default();
    msg.id.hash(&mut id_h);
    let msg_id_hash = id_h.finish();

    let mut rev_h = FxHasher::default();
    if let Some(ref from) = msg.from {
        1u8.hash(&mut rev_h);
        from.name.hash(&mut rev_h);
        from.address.hash(&mut rev_h);
    } else {
        0u8.hash(&mut rev_h);
    }
    msg.received_at.hash(&mut rev_h);
    msg.preview.hash(&mut rev_h);

    if is_expanded {
        msg.to_recipients.len().hash(&mut rev_h);
        for r in &msg.to_recipients {
            r.name.hash(&mut rev_h);
            r.address.hash(&mut rev_h);
        }
        msg.cc_recipients.len().hash(&mut rev_h);
        for r in &msg.cc_recipients {
            r.name.hash(&mut rev_h);
            r.address.hash(&mut rev_h);
        }
        msg.body_loaded.hash(&mut rev_h);
        msg.body_html.hash(&mut rev_h);
        msg.body_plain.hash(&mut rev_h);
        msg.attachments.len().hash(&mut rev_h);
        for att in &msg.attachments {
            att.id.hash(&mut rev_h);
            att.name.hash(&mut rev_h);
            att.content_type.hash(&mut rev_h);
            att.content_id.hash(&mut rev_h);
        }
        if let Some(ref mr) = msg.meeting_request {
            1u8.hash(&mut rev_h);
            mr.start_iso.hash(&mut rev_h);
            mr.end_iso.hash(&mut rev_h);
            mr.location.hash(&mut rev_h);
            mr.online_meeting_url.hash(&mut rev_h);
            mr.response_status.hash(&mut rev_h);
        } else {
            0u8.hash(&mut rev_h);
        }
        if let Some(cache) = image_cache.filter(|c| !c.is_empty()) {
            let eff_attachments = if let Some(blocks) = cached_blocks {
                parser::effective_mail_attachments_from_blocks(msg, blocks)
            } else {
                parser::effective_mail_attachments(msg)
            };
            for att in eff_attachments.iter() {
                if img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name)) {
                    let key = AppState::image_cache_key(
                        &msg.id,
                        &att.id,
                        thumb_dims.0,
                        thumb_dims.1,
                        cell_px,
                        inline_bg,
                    );
                    if let Some(rendered) = cache.get(&key) {
                        1u8.hash(&mut rev_h);
                        rendered.width_px.hash(&mut rev_h);
                        rendered.height_px.hash(&mut rev_h);
                        rendered.format_label.hash(&mut rev_h);
                        rendered.lines.len().hash(&mut rev_h);
                    } else {
                        0u8.hash(&mut rev_h);
                    }
                }
            }
        }
    }

    let mut flags = 0u8;
    if is_expanded {
        flags |= MSG_FLAG_EXPANDED;
    }
    if collapsible {
        flags |= MSG_FLAG_COLLAPSIBLE;
    }
    if quote_expanded {
        flags |= MSG_FLAG_QUOTE_EXPANDED;
    }
    if show_link_urls {
        flags |= MSG_FLAG_SHOW_LINK_URLS;
    }
    if image_cache.is_some() {
        flags |= MSG_FLAG_INLINE_IMAGES;
    }

    MailMsgRenderKey {
        msg_id_hash,
        rev_hash: rev_h.finish(),
        env_sig,
        width: width.min(u16::MAX as usize) as u16,
        flags,
    }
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
    if latest.flagged {
        subj_spans.push(Span::styled("  ⚑", Style::default().fg(theme.warning)));
    }
    if latest.importance.eq_ignore_ascii_case("high") {
        subj_spans.push(Span::styled(
            "  ❗High",
            Style::default()
                .fg(theme.error)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if total > 1 {
        subj_spans.push(Span::styled(
            format!("  [{total} messages]"),
            theme.muted_style(),
        ));
    }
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

fn reader_hairline(width: usize) -> String {
    if width > 4 {
        format!("  {}", "─".repeat(width - 4))
    } else {
        "─".repeat(width)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_reader_stream_cached(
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
) -> ReaderStream {
    let total = thread_msgs.len();
    let latest = &thread_msgs[total - 1];
    let subject_lines = build_subject_header_lines(latest, total, theme, width);

    let mut segments: Vec<ReaderSegment> = Vec::with_capacity(subject_lines.len() + total * 2);
    let mut prefix_sums: Vec<usize> = Vec::with_capacity(subject_lines.len() + total * 2);
    let mut cum_lines = 0usize;

    for line in subject_lines {
        segments.push(ReaderSegment::Static(line));
        cum_lines += 1;
        prefix_sums.push(cum_lines);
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
                segments.push(ReaderSegment::Static(RenderedLine::plain(Line::from(
                    Span::styled(reader_hairline(width), theme.subtle_style()),
                ))));
                cum_lines += 1;
                prefix_sums.push(cum_lines);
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

            let lines = if let Some(hit) = msg_cache.get(&key, frame) {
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
                cum_lines += lines.len();
                segments.push(ReaderSegment::Message {
                    thread_pos: t_pos,
                    lines,
                });
                prefix_sums.push(cum_lines);
            }
        }
    });

    ReaderStream {
        segments: Arc::from(segments),
        prefix_sums: Arc::from(prefix_sums),
    }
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

#[allow(clippy::too_many_arguments)]
fn render_single_thread_message(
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
    let p2 = [Span::raw("  ")];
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

    // Thin hairline below header
    out.push(RenderedLine::plain(Line::from(Span::styled(
        reader_hairline(width),
        theme.subtle_style(),
    ))));

    // Body content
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
            eff_attachments.as_ref(),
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

    // RSVP action chips (multi-line flow wrap so `[Decline (x)]` never clips)
    let resp = mr
        .response_status
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let rsvp_btns = [
        ("[Accept (a)]", EventRsvpAction::Accept, resp == "accepted"),
        (
            "[Tentative (y)]",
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

#[allow(clippy::too_many_arguments)]
fn render_email_blocks(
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
    let total_w = indent_w + body_w;

    for block in blocks {
        match block {
            RichBlock::Paragraph(spans) => {
                for line_spans in wrap_rich_spans(spans, body_w, theme, show_link_urls) {
                    let mut full = vec![Span::raw(indent.to_string())];
                    full.extend(line_spans);
                    out.push(RenderedLine::plain(Line::from(full)));
                }
            }
            RichBlock::Heading { level, spans } => {
                let prefix = match level {
                    1 => "# ",
                    2 => "## ",
                    _ => "### ",
                };
                for (i, line_spans) in wrap_rich_spans(
                    spans,
                    body_w.saturating_sub(prefix.len()),
                    theme,
                    show_link_urls,
                )
                .into_iter()
                .enumerate()
                {
                    let mut full = vec![Span::styled(
                        if i == 0 {
                            format!("{indent}{prefix}")
                        } else {
                            format!("{indent}  ")
                        },
                        theme.accent_style().add_modifier(Modifier::BOLD),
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
            RichBlock::Quote(spans) => {
                for line_spans in
                    wrap_rich_spans(spans, body_w.saturating_sub(2), theme, show_link_urls)
                {
                    let mut full = vec![
                        Span::raw(indent.to_string()),
                        Span::styled("│ ", theme.quote_style()),
                    ];
                    for s in line_spans {
                        full.push(Span::styled(s.content.into_owned(), theme.quote_style()));
                    }
                    out.push(RenderedLine::plain(Line::from(full)));
                }
            }
            RichBlock::BulletList(items) => {
                for item in items {
                    for (i, line_spans) in
                        wrap_rich_spans(item, body_w.saturating_sub(2), theme, show_link_urls)
                            .into_iter()
                            .enumerate()
                    {
                        let mut full = vec![Span::raw(indent.to_string())];
                        if i == 0 {
                            full.push(Span::styled("• ", theme.accent_style()));
                        } else {
                            full.push(Span::raw("  "));
                        }
                        full.extend(line_spans);
                        out.push(RenderedLine::plain(Line::from(full)));
                    }
                }
            }
            RichBlock::CodeBlock { lang, code } => {
                let code_bg = if theme.no_color || theme.bg_code == Color::Reset {
                    None
                } else {
                    Some(theme.bg_code)
                };
                let header_text = match lang.as_deref().filter(|l| !l.is_empty()) {
                    Some(l) => format!("┌─ {l}"),
                    None => "┌─ code".to_string(),
                };
                let header_trunc = truncate(&header_text, body_w);
                let header_style = match code_bg {
                    Some(bg) => Style::default().fg(theme.fg_muted).bg(bg),
                    None => theme.muted_style(),
                };
                let mut top = vec![
                    Span::raw(indent.to_string()),
                    Span::styled(header_trunc.clone(), header_style),
                ];
                if let Some(bg) = code_bg {
                    let used = UnicodeWidthStr::width(header_trunc.as_str());
                    if used < body_w {
                        top.push(Span::styled(
                            " ".repeat(body_w - used),
                            Style::default().bg(bg),
                        ));
                    }
                }
                out.push(RenderedLine::plain(Line::from(top)));

                let code_prefix = [
                    Span::raw(indent.to_string()),
                    Span::styled("│ ", header_style),
                ];
                let trimmed_code = code.trim_end_matches(['\r', '\n']);
                if !trimmed_code.is_empty() {
                    let wrapped = wrap_styled_spans(
                        &[Span::styled(trimmed_code.to_string(), theme.code_style())],
                        total_w,
                        WrapPrefix {
                            first: &code_prefix,
                            cont: &code_prefix,
                        },
                    );
                    for mut line in wrapped {
                        if let Some(bg) = code_bg {
                            let used = line.width();
                            if used < total_w {
                                line.spans.push(Span::styled(
                                    " ".repeat(total_w - used),
                                    Style::default().bg(bg),
                                ));
                            }
                        }
                        out.push(RenderedLine::plain(line));
                    }
                }

                let mut bot = vec![
                    Span::raw(indent.to_string()),
                    Span::styled("└─", header_style),
                ];
                if let Some(bg) = code_bg {
                    if body_w > 2 {
                        bot.push(Span::styled(
                            " ".repeat(body_w - 2),
                            Style::default().bg(bg),
                        ));
                    }
                }
                out.push(RenderedLine::plain(Line::from(bot)));
            }
            RichBlock::Table { headers, rows } => {
                render_table_block(out, headers, rows, indent, body_w, theme, show_link_urls);
            }
            RichBlock::Divider => {
                out.push(RenderedLine::plain(Line::from(Span::styled(
                    format!("{indent}{}", "─".repeat(body_w.min(48))),
                    theme.subtle_style(),
                ))));
            }
            RichBlock::AttachmentChip { id, name } => {
                let att_idx = eff_attachments
                    .iter()
                    .position(|a| &a.id == id)
                    .unwrap_or(0);
                let label = name.as_deref().unwrap_or(id.as_str());
                let chip = format!("[FILE {label}]");
                let target = HitTarget::Attachment {
                    thread_pos,
                    attach_index: att_idx,
                };
                let prefix_spans = [Span::raw(indent.to_string())];
                for line in wrap_styled_spans(
                    &[Span::styled(
                        chip,
                        theme.accent_style().add_modifier(Modifier::BOLD),
                    )],
                    total_w,
                    WrapPrefix {
                        first: &prefix_spans,
                        cont: &prefix_spans,
                    },
                ) {
                    let content_w = line.width().saturating_sub(indent_w).min(body_w) as u16;
                    out.push(RenderedLine::with_inline(
                        line,
                        None,
                        smallvec![(indent_w as u16, content_w, target)],
                    ));
                }
            }
            RichBlock::InlineImageChip {
                src,
                content_id,
                index,
            } => {
                let att_idx = resolve_mail_attachment_index(
                    eff_attachments,
                    src,
                    content_id.as_deref(),
                    *index,
                );
                let att_name = eff_attachments
                    .get(att_idx)
                    .map(|a| a.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("inline-image");
                let chip = format!("[IMG {att_name}]");
                let target = HitTarget::Attachment {
                    thread_pos,
                    attach_index: att_idx,
                };
                let prefix_spans = [Span::raw(indent.to_string())];
                for line in wrap_styled_spans(
                    &[Span::styled(
                        chip,
                        theme.accent_style().add_modifier(Modifier::BOLD),
                    )],
                    total_w,
                    WrapPrefix {
                        first: &prefix_spans,
                        cont: &prefix_spans,
                    },
                ) {
                    let content_w = line.width().saturating_sub(indent_w).min(body_w) as u16;
                    out.push(RenderedLine::with_inline(
                        line,
                        Some(target),
                        smallvec![(indent_w as u16, content_w, target)],
                    ));
                }

                if let (Some(cache), Some(att)) = (image_cache, eff_attachments.get(att_idx)) {
                    let key = AppState::image_cache_key(
                        &msg.id,
                        &att.id,
                        thumb_dims.0,
                        thumb_dims.1,
                        cell_px,
                        inline_bg,
                    );
                    if let Some(rendered) = cache.get(&key) {
                        for thumb_line in &rendered.lines {
                            let mut full = vec![Span::raw(indent.to_string())];
                            full.extend(thumb_line.spans.clone());
                            out.push(RenderedLine::clickable(Line::from(full), target));
                        }
                        let meta = format!(
                            "↳ {}x{} ({}) · click or Alt+v for HD preview",
                            rendered.width_px, rendered.height_px, rendered.format_label
                        );
                        for line in wrap_styled_spans(
                            &[Span::styled(meta, theme.muted_style())],
                            total_w,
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
            RichBlock::QuotedHistory { line_count, blocks } => {
                let target = HitTarget::QuotedToggle(thread_pos);
                let toggle_label = if quote_expanded {
                    format!("▾ Quoted reply ({line_count} lines) — press z to collapse")
                } else {
                    format!("▸ Quoted reply ({line_count} lines) — press z to expand")
                };
                let prefix_spans = [Span::raw(indent.to_string())];
                for line in wrap_styled_spans(
                    &[Span::styled(
                        toggle_label,
                        theme.accent_style().add_modifier(Modifier::ITALIC),
                    )],
                    total_w,
                    WrapPrefix {
                        first: &prefix_spans,
                        cont: &prefix_spans,
                    },
                ) {
                    out.push(RenderedLine::clickable(line, target));
                }
                if quote_expanded {
                    let nested_indent = format!("{indent}│ ");
                    render_email_blocks(
                        out,
                        blocks,
                        msg,
                        thread_pos,
                        eff_attachments,
                        true,
                        &nested_indent,
                        width,
                        theme,
                        None,
                        thumb_dims,
                        cell_px,
                        inline_bg,
                        show_link_urls,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_table_block(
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

pub fn format_short_time(iso: &str) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(iso) {
        let local = dt.with_timezone(&Local);
        if local.date_naive() == Local::now().date_naive() {
            return local.format("%H:%M").to_string();
        }
        return local.format("%b %d").to_string();
    }
    iso.get(11..16)
        .or_else(|| iso.get(..10))
        .unwrap_or("--:--")
        .to_string()
}

pub fn format_full_time(iso: &str) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(iso) {
        return dt
            .with_timezone(&Local)
            .format("%a %b %d, %H:%M")
            .to_string();
    }
    iso.get(..16).unwrap_or(iso).to_string()
}

pub fn truncate(text: &str, width: usize) -> String {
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

/// Wraps a single plain-text line to at most `max_width` display columns,
/// preferring word boundaries when available and splitting long CJK/URL runs cleanly.
pub fn wrap_plain_text_line(line: &str, max_width: usize) -> Vec<String> {
    let limit = max_width.max(1);
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    let mut last_break: Option<usize> = None;
    let mut saw_non_ws = false;

    for raw_ch in line.chars() {
        if raw_ch == '\r' {
            continue;
        }
        let repeat_count = if raw_ch == '\t' { 4 } else { 1 };
        let ch = if raw_ch == '\t' { ' ' } else { raw_ch };

        for _ in 0..repeat_count {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            let is_ws = ch.is_whitespace();

            if cur_w + cw > limit && !cur.is_empty() {
                if is_ws {
                    if saw_non_ws {
                        out.push(cur.trim_end().to_string());
                        cur.clear();
                        cur_w = 0;
                        last_break = None;
                        saw_non_ws = false;
                        continue;
                    }
                    out.push(std::mem::take(&mut cur));
                    cur_w = 0;
                    last_break = None;
                } else if let Some(break_idx) = last_break {
                    let prefix = cur[..break_idx].trim_end().to_string();
                    let remainder = cur[break_idx..].trim_start().to_string();
                    out.push(prefix);
                    cur = remainder;
                    cur_w = UnicodeWidthStr::width(cur.as_str());
                    last_break = None;
                    saw_non_ws = !cur.is_empty();
                    if !cur.is_empty() && cur_w + cw > limit {
                        out.push(std::mem::take(&mut cur));
                        cur_w = 0;
                        saw_non_ws = false;
                    }
                } else {
                    out.push(std::mem::take(&mut cur));
                    cur_w = 0;
                    last_break = None;
                    saw_non_ws = false;
                }
            }

            if is_ws {
                if saw_non_ws {
                    last_break = Some(cur.len());
                }
            } else {
                saw_non_ws = true;
            }
            cur.push(ch);
            cur_w += cw;
        }
    }

    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

fn render_wrapped_plain_lines(out: &mut Vec<RenderedLine>, text: &str, max_width: usize) {
    let wrap_w = max_width.max(1);
    for line_str in text.lines() {
        for wrapped in wrap_plain_text_line(line_str, wrap_w) {
            out.push(RenderedLine::plain(Line::from(vec![
                Span::raw("  "),
                Span::raw(wrapped),
            ])));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{EmailRecipient, TextStyleFlags};

    fn sample_mail(id: &str, conv_id: &str, body_html: &str) -> MailMessage {
        MailMessage {
            id: id.into(),
            internet_message_id: None,
            conversation_id: Some(conv_id.into()),
            folder_id: Some("inbox".into()),
            subject: "Quarterly Review".into(),
            from: Some(EmailRecipient {
                name: Some("Alice".into()),
                address: "alice@contoso.com".into(),
            }),
            to_recipients: vec![EmailRecipient {
                name: Some("Bob".into()),
                address: "bob@contoso.com".into(),
            }],
            cc_recipients: vec![],
            bcc_recipients: vec![],
            reply_to: vec![],
            received_at: "2026-11-19T09:00:00Z".into(),
            sent_at: None,
            last_modified_at: None,
            is_read: false,
            is_draft: false,
            flagged: true,
            importance: "high".into(),
            inference_classification: Some("focused".into()),
            has_attachments: false,
            body_loaded: true,
            preview: "Agenda".into(),
            body_html: body_html.into(),
            body_plain: String::new(),
            attachments: vec![],
            meeting_request: Some(MeetingRequestInfo {
                meeting_message_type: Some("meetingRequest".into()),
                event_id: Some("ev-1".into()),
                start_iso: Some("2026-11-19T14:00:00Z".into()),
                end_iso: Some("2026-11-19T15:00:00Z".into()),
                location: Some("Room 404".into()),
                online_meeting_url: Some("https://teams.microsoft.com/l/meetup-join/123".into()),
                response_status: None,
            }),
            web_link: None,
            ..Default::default()
        }
    }

    #[test]
    fn renders_meeting_banner_table_and_folded_quoted_history() {
        let html = r#"
            <p>Hello team</p>
            <table><tr><th>Metric</th><th>Value</th></tr><tr><td>Users</td><td>42</td></tr></table>
            <div id="divRplyFwdMsg"><p>Previous email line 1</p><p>Previous email line 2</p></div>
        "#;
        let msg = sample_mail("m1", "c1", html);
        let theme = Theme::default();
        let expanded_threads = std::collections::HashSet::new();
        let mut expanded_quoted = std::collections::HashSet::new();

        let folded_lines = build_reader_lines(
            std::slice::from_ref(&msg),
            &expanded_threads,
            &expanded_quoted,
            &theme,
            80,
            None,
            (24, 8),
        );
        let folded_text: String = folded_lines
            .iter()
            .map(|l| {
                l.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(folded_text.contains("Meeting Invite"));
        assert!(folded_text.contains("[Accept (a)]"));
        assert!(folded_text.contains("[Join Online]"));
        assert!(folded_text.contains("Metric"));
        assert!(folded_text.contains("42"));
        assert!(folded_text.contains("▸ Quoted reply"));
        assert!(!folded_text.contains("Previous email line 1"));

        // Expanding quoted history reveals nested lines
        expanded_quoted.insert(msg.id.clone());
        let expanded_lines = build_reader_lines(
            &[msg],
            &expanded_threads,
            &expanded_quoted,
            &theme,
            80,
            None,
            (24, 8),
        );
        let expanded_text: String = expanded_lines
            .iter()
            .map(|l| {
                l.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(expanded_text.contains("▾ Quoted reply"));
        assert!(expanded_text.contains("Previous email line 1"));

        // Ensure RichBlock::Table renders cleanly directly as well
        let mut table_out = Vec::new();
        render_table_block(
            &mut table_out,
            &[vec![RichSpan {
                text: "Col".into(),
                style: TextStyleFlags::default(),
            }]],
            &[vec![vec![RichSpan::plain("Val")]]],
            "  ",
            40,
            &theme,
            false,
        );
        assert!(table_out.len() >= 4);
    }

    fn lines_to_text(lines: &[RenderedLine]) -> String {
        lines
            .iter()
            .map(|l| {
                l.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn unhydrated_message_wraps_preview_and_shows_loading_indicator() {
        let mut msg = sample_mail("m-unhydrated", "c-unhydrated", "");
        msg.body_loaded = false;
        msg.meeting_request = None;
        msg.preview = "This is a long preview snippet from header-only sync that should wrap cleanly across lines rather than getting truncated.".into();
        msg.body_plain = msg.preview.clone();

        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();
        let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 44, None, (24, 8));
        let rendered = lines_to_text(&lines);

        assert!(rendered.contains("This is a long preview snippet"));
        assert!(rendered.contains("rather than getting"));
        assert!(rendered.contains("truncated."));
        assert!(rendered.contains("Loading full message…"));
    }

    #[test]
    fn plain_text_body_wraps_long_ascii_and_cjk_without_truncation() {
        let ascii = "Please review https://example.com/very/long/path/to/the/quarterly/report and share feedback.";
        let wrapped_ascii = wrap_plain_text_line(ascii, 24);
        assert!(wrapped_ascii.len() >= 4);
        assert_eq!(wrapped_ascii[0], "Please review");
        assert!(wrapped_ascii.concat().contains("quarterly/report"));
        assert!(wrapped_ascii.last().unwrap().contains("feedback."));
        for w in &wrapped_ascii {
            assert!(UnicodeWidthStr::width(w.as_str()) <= 24);
        }

        let korean = "안녕하세요반갑습니다오늘오후세시에회의가있으니참석부탁드립니다감사합니다";
        let wrapped_ko = wrap_plain_text_line(korean, 16);
        assert!(wrapped_ko.len() >= 4);
        assert_eq!(wrapped_ko.concat(), korean);
        for w in &wrapped_ko {
            assert!(UnicodeWidthStr::width(w.as_str()) <= 16);
        }

        let mut msg = sample_mail("m-plain", "c-plain", "");
        msg.body_loaded = true;
        msg.meeting_request = None;
        msg.body_plain = format!("{ascii}\n{korean}");
        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();
        let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 32, None, (24, 8));
        let rendered = lines_to_text(&lines);

        let body_lines: Vec<&str> = rendered
            .lines()
            .skip_while(|l| !l.contains('─'))
            .skip(1)
            .collect();
        for line in &body_lines {
            assert!(
                UnicodeWidthStr::width(*line) <= 32,
                "rendered body line exceeded width 32: {line:?}"
            );
        }
        let cjk_lines: Vec<&str> = body_lines
            .iter()
            .copied()
            .filter(|l| l.chars().any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c)))
            .collect();
        assert!(
            cjk_lines.len() >= 2,
            "expected CJK run to wrap across multiple lines, got: {cjk_lines:?}"
        );
        let joined_body: String = body_lines.iter().map(|l| l.trim()).collect();
        let joined_cjk: String = cjk_lines.iter().map(|l| l.trim()).collect();

        assert!(rendered.contains("share feedback."));
        assert!(joined_body.contains("참석부탁드립니다감사합니다"));
        assert_eq!(joined_cjk, korean);
    }

    #[test]
    fn html_body_falls_back_to_plain_when_blocks_are_empty_or_hidden() {
        let mut msg = sample_mail(
            "m-empty-html",
            "c-empty-html",
            r#"<div style="display:none">Hidden preheader</div>"#,
        );
        msg.meeting_request = None;
        msg.body_plain = "Fallback plain body text must still render.".into();

        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();
        let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 50, None, (24, 8));
        let rendered = lines_to_text(&lines);

        assert!(rendered.contains("Fallback plain body text must still render."));
    }

    #[test]
    fn sent_and_drafts_rows_display_to_recipient_with_fallback() {
        let msg = sample_mail("m-sent", "c-sent", "<p>Hi</p>");
        let row = MailListRow {
            primary_msg_idx: 0,
            thread_msg_indices: vec![0],
            count: 1,
            unread_count: 0,
            any_flagged: false,
            any_attachments: false,
        };
        let theme = Theme::default();
        let cozy = format_cozy_row_line1(&msg, &row, 60, &theme, Style::default(), false, true);
        let cozy_str: String = cozy.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(cozy_str.contains("To: Bob"), "cozy row was: {cozy_str:?}");

        let compact = format_compact_row(&msg, &row, 60, &theme, Style::default(), false, true);
        let compact_str: String = compact.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            compact_str.contains("To: Bob"),
            "compact row was: {compact_str:?}"
        );

        // Non-sent folder falls back to sender
        let inbox_cozy =
            format_cozy_row_line1(&msg, &row, 60, &theme, Style::default(), false, false);
        let inbox_str: String = inbox_cozy
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(inbox_str.contains("Alice"));
        assert!(!inbox_str.contains("To: Bob"));
    }

    #[test]
    fn show_link_urls_toggle_appends_href_for_named_links_without_duplicating_bare_urls() {
        let html = r#"<p>See <a href="https://docs.example.com/q4">Q4 Report</a> and <a href="https://bare.example.com">https://bare.example.com</a></p>"#;
        let mut msg = sample_mail("m-href", "c-href", html);
        msg.meeting_request = None;
        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();

        let hidden = build_reader_lines_with_opts(
            &[msg.clone()],
            &expanded,
            &expanded,
            &theme,
            100,
            None,
            (24, 8),
            false,
        );
        let hidden_text = lines_to_text(&hidden);
        assert!(hidden_text.contains("Q4 Report"));
        assert!(!hidden_text.contains("(https://docs.example.com/q4)"));

        let shown = build_reader_lines_with_opts(
            &[msg],
            &expanded,
            &expanded,
            &theme,
            100,
            None,
            (24, 8),
            true,
        );
        let shown_text = lines_to_text(&shown);
        assert!(
            shown_text.contains("Q4 Report (https://docs.example.com/q4)"),
            "expected inline href on named link, got:\n{shown_text}"
        );
        assert!(
            !shown_text.contains("(https://bare.example.com)"),
            "bare URL should not be duplicated in parens, got:\n{shown_text}"
        );
    }

    fn make_reader_test_app() -> (AppState, UiState) {
        let cfg = crate::config::AppConfig::default();
        let auth = crate::auth::AuthManager::new(cfg.clone()).unwrap();
        let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let (focus_tx, _) = tokio::sync::watch::channel(crate::sync::FocusTarget::default());
        let (cmd_tx, _) = tokio::sync::mpsc::unbounded_channel();
        let sync_ctrl = crate::sync::SyncController::from_channels(focus_tx, cmd_tx);
        let (ui_tx, _) = tokio::sync::mpsc::unbounded_channel();
        let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        let ui = UiState::from_config(&cfg);
        (app, ui)
    }

    fn render_reader_text(app: &mut AppState, ui: &mut UiState) -> (String, HitMap) {
        use ratatui::{backend::TestBackend, Terminal};

        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        let mut hitmap = HitMap::default();
        terminal
            .draw(|f| draw_reader(f, f.area(), app, ui, &mut hitmap))
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        (text, hitmap)
    }

    #[test]
    fn reader_and_list_render_summaries_with_lazy_loaded_expanded_thread() {
        let (mut app, mut ui) = make_reader_test_app();
        ui.group_threads = true;

        app.storage
            .upsert_mail_folders(&[crate::models::MailFolder {
                id: "f-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 1,
                total_item_count: 2,
            }])
            .unwrap();

        let mut older = sample_mail("m-old", "conv-1", "<p>OLDER_LAZY_BODY_TOKEN</p>");
        older.folder_id = Some("f-inbox".into());
        older.received_at = "2026-11-19T08:00:00Z".into();
        older.preview = "Older collapsed preview".into();
        older.meeting_request = None;

        let mut newer = sample_mail("m-new", "conv-1", "<p>NEWER_LAZY_BODY_TOKEN</p>");
        newer.folder_id = Some("f-inbox".into());
        newer.received_at = "2026-11-19T10:00:00Z".into();
        newer.preview = "Newer preview".into();
        newer.meeting_request = None;

        app.storage.upsert_mail_messages(&[older, newer]).unwrap();
        app.select_mail_folder(&mut ui, "f-inbox".into());
        assert!(app.mail_messages.iter().all(|m| m.body_html.is_empty()));

        let (collapsed, _) = render_reader_text(&mut app, &mut ui);
        assert!(collapsed.contains("NEWER_LAZY_BODY_TOKEN"));
        assert!(collapsed.contains("Older collapsed preview"));
        assert!(!collapsed.contains("OLDER_LAZY_BODY_TOKEN"));

        // Expanding older thread item lazily loads and renders its body
        app.expanded_thread_ids.insert("m-old".into());
        let (expanded, _) = render_reader_text(&mut app, &mut ui);
        assert!(expanded.contains("NEWER_LAZY_BODY_TOKEN"));
        assert!(expanded.contains("OLDER_LAZY_BODY_TOKEN"));
    }

    #[test]
    fn search_jump_to_older_thread_message_opens_it_and_e_toggles_older_items() {
        use crate::models::MailSearchHit;
        use crate::ui::action::{dispatch, Action};
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let (mut app, mut ui) = make_reader_test_app();
        ui.group_threads = true;
        ui.inline_images = false;
        app.storage
            .upsert_mail_folders(&[crate::models::MailFolder {
                id: "f-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 3,
            }])
            .unwrap();
        let mail = |id: &str, hour: u32, token: &str| {
            let mut m = sample_mail(id, "conv-jump", &format!("<p>{token}</p>"));
            m.folder_id = Some("f-inbox".into());
            m.received_at = format!("2026-11-19T{hour:02}:00:00Z");
            m.preview = format!("{id} preview");
            m.meeting_request = None;
            m
        };
        app.storage
            .upsert_mail_messages(&[
                mail("m-a", 8, "ALPHA_BODY_TOKEN"),
                mail("m-b", 9, "BRAVO_BODY_TOKEN"),
                mail("m-c", 10, "CHARLIE_BODY_TOKEN"),
            ])
            .unwrap();
        app.search_results = vec![MailSearchHit {
            id: "m-a".into(),
            conversation_id: Some("conv-jump".into()),
            folder_id: Some("f-inbox".into()),
            subject: "Quarterly Review".into(),
            from_display: "Alice".into(),
            received_at: "2026-11-19T08:00:00Z".into(),
            snippet: "ALPHA".into(),
            has_attachments: false,
            is_read: false,
            flagged: false,
        }];

        // Jumping to the oldest message of the thread opens it even though it is not the newest.
        dispatch(Action::JumpToSearchHit(0), &mut app, &mut ui);
        assert_eq!(app.active_mail_id.as_deref(), Some("m-a"));
        assert_eq!(ui.focus(), Focus::Reader);
        let (jumped, _) = render_reader_text(&mut app, &mut ui);
        assert!(
            jumped.contains("ALPHA_BODY_TOKEN"),
            "search hit must render expanded:\n{jumped}"
        );
        assert!(jumped.contains("CHARLIE_BODY_TOKEN"));
        assert!(!jumped.contains("BRAVO_BODY_TOKEN"));
        assert!(
            jumped.contains("▸ Alice"),
            "other older item stays a collapsed header"
        );

        // `E` in the reader expands every collapsed older item; open ones show a `▾` fold marker.
        let press_e = |app: &mut AppState, ui: &mut UiState| {
            let action = ui
                .keymap
                .resolve_for_tab(
                    Focus::Reader,
                    ui.active_nav_tab,
                    KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT),
                )
                .expect("E is bound in the reader");
            assert_eq!(action, Action::ToggleThreadMessages);
            dispatch(action, app, ui);
        };
        press_e(&mut app, &mut ui);
        let (expanded, _) = render_reader_text(&mut app, &mut ui);
        assert!(expanded.contains("ALPHA_BODY_TOKEN"));
        assert!(
            expanded.contains("BRAVO_BODY_TOKEN"),
            "E must expand collapsed items:\n{expanded}"
        );
        assert!(expanded.contains("CHARLIE_BODY_TOKEN"));
        assert!(expanded.contains("▾ From: Alice"));

        // `E` again folds the older items back, but the selected message stays open.
        press_e(&mut app, &mut ui);
        let (folded, _) = render_reader_text(&mut app, &mut ui);
        assert!(folded.contains("ALPHA_BODY_TOKEN"));
        assert!(!folded.contains("BRAVO_BODY_TOKEN"));
        assert!(folded.contains("CHARLIE_BODY_TOKEN"));
    }

    #[test]
    fn leaving_mail_keeps_the_layout_reused_on_return_at_the_same_scroll_offset() {
        use crate::ui::{
            action::{dispatch, Action},
            nav_pane::{TAB_CALENDAR, TAB_MAIL},
        };

        let (mut app, mut ui) = make_reader_test_app();
        for i in 0..6 {
            let id = format!("mail-{i}");
            let body: String = (0..1200)
                .map(|j| format!("<p>Mail {i}, line {j}</p>"))
                .collect();
            app.mail_messages.push(sample_mail(&id, &id, &body));
            app.select_mail_row(&mut ui, i);
            render_reader_text(&mut app, &mut ui);
        }
        ui.mail_read_scroll.offset = 33;
        let (before, _) = render_reader_text(&mut app, &mut ui);
        let latest = MAIL_READER_CACHE.with(|cache| {
            let cache = cache.borrow();
            assert_eq!(cache.entries.len(), 6);
            Arc::clone(&cache.entries.last().unwrap().1.segments)
        });
        dispatch(Action::SelectNavTab(TAB_CALENDAR), &mut app, &mut ui);
        MAIL_READER_CACHE.with(|cache| assert_eq!(cache.borrow().entries.len(), 1));

        dispatch(Action::SelectNavTab(TAB_MAIL), &mut app, &mut ui);
        let (after, _) = render_reader_text(&mut app, &mut ui);
        assert_eq!(ui.mail_read_scroll.offset, 33);
        assert_eq!(before, after);
        MAIL_READER_CACHE.with(|cache| {
            let cache = cache.borrow();
            assert_eq!(cache.entries.len(), 1);
            assert!(Arc::ptr_eq(&cache.entries[0].1.segments, &latest));
        });
    }

    #[test]
    fn warm_oversized_mail_skips_dom_parsing_and_tracks_same_id_quote_edits() {
        use crate::models::CoreEvent;
        use crate::parser::html_in::DOM_PARSE_COUNT;
        use crate::ui::action::{dispatch, Action};

        let pad = |html: String| {
            let padding = "x".repeat(259 * 1024 - 7 - html.len());
            format!("{html}<!--{padding}-->")
        };
        let body = "<p>Mail body</p>".repeat(60);
        let mut mail = sample_mail("m-quote", "m-quote", &pad(body.clone()));
        mail.meeting_request = None;
        let (mut app, mut ui) = make_reader_test_app();
        ui.inline_images = false;
        app.mail_messages.push(mail.clone());
        app.select_mail_row(&mut ui, 0);
        let quote = HitTarget::Button(ButtonId::ExpandQuoted);
        let before = DOM_PARSE_COUNT.with(|count| count.get());
        let (_, hitmap) = render_reader_text(&mut app, &mut ui);
        assert!(hitmap.region_of(quote).is_none());
        let warm = DOM_PARSE_COUNT.with(|count| count.get());
        assert_eq!(warm - before, 1);
        for offset in 1..=12 {
            ui.mail_read_scroll.offset = offset;
            render_reader_text(&mut app, &mut ui);
        }
        assert_eq!(DOM_PARSE_COUNT.with(|count| count.get()), warm);

        ui.mail_read_scroll.top();
        let quoted = r#"<div id="divRplyFwdMsg"><p>OLDER_QUOTED_TEXT</p></div>"#;
        let added = pad(format!("<p>Edited body</p>{quoted}"));
        mail.body_html = added;
        app.handle_core_event(
            &mut ui,
            CoreEvent::MailMessageHydrated(Box::new(mail.clone())),
        );
        let (folded, hitmap) = render_reader_text(&mut app, &mut ui);
        assert!(hitmap.region_of(quote).is_some());
        assert!(!folded.contains("OLDER_QUOTED_TEXT"));
        dispatch(Action::ToggleQuotedHistory, &mut app, &mut ui);
        let (opened, _) = render_reader_text(&mut app, &mut ui);
        assert!(opened.contains("OLDER_QUOTED_TEXT"));
        assert_eq!(DOM_PARSE_COUNT.with(|count| count.get()), warm + 1);

        mail.body_html = pad("<p>Edited again</p>".into());
        app.handle_core_event(&mut ui, CoreEvent::MailMessageHydrated(Box::new(mail)));
        let (removed, hitmap) = render_reader_text(&mut app, &mut ui);
        assert!(hitmap.region_of(quote).is_none());
        assert!(removed.contains("Edited again"));
        assert!(!removed.contains("OLDER_QUOTED_TEXT"));
        assert_eq!(DOM_PARSE_COUNT.with(|count| count.get()), warm + 2);
    }

    #[test]
    fn plain_text_content_type_three_line_email_renders_three_distinct_lines() {
        let graph_body = crate::graph::mail::GraphOutlookBody {
            content_type: Some("text".into()),
            content: Some("Alpha line & details\nBeta line < 2\nGamma line end".into()),
        };
        let (body_html, body_plain) =
            crate::graph::mail::normalize_outlook_body(Some(&graph_body), "Alpha");
        assert!(body_html.is_empty());
        assert_eq!(
            body_plain,
            "Alpha line & details\nBeta line < 2\nGamma line end"
        );

        let mut msg = sample_mail("m-text-3l", "c-text-3l", &body_html);
        msg.meeting_request = None;
        msg.body_plain = body_plain;

        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();
        let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 60, None, (24, 8));
        let body_lines: Vec<String> = lines
            .iter()
            .skip_while(|l| !l.line.to_string().contains('─'))
            .skip(1)
            .map(|l| l.line.to_string())
            .collect();
        assert_eq!(
            body_lines,
            vec![
                "  Alpha line & details",
                "  Beta line < 2",
                "  Gamma line end",
            ]
        );

        // Direct plain-text path through `html_in::parse_message_blocks` also keeps 3 lines.
        let mut direct_msg = sample_mail("m-direct-3l", "c-direct-3l", "Line 1\nLine 2\nLine 3");
        direct_msg.meeting_request = None;
        let direct_lines = build_reader_lines(
            &[direct_msg],
            &expanded,
            &expanded,
            &theme,
            60,
            None,
            (24, 8),
        );
        let direct_body: Vec<String> = direct_lines
            .iter()
            .skip_while(|l| !l.line.to_string().contains('─'))
            .skip(1)
            .map(|l| l.line.to_string())
            .collect();
        assert_eq!(direct_body, vec!["  Line 1", "  Line 2", "  Line 3"]);
    }

    #[test]
    fn six_column_html_table_at_width_60_respects_width_and_preserves_all_cells() {
        let html = r#"
            <table>
                <thead>
                    <tr>
                        <th>Service</th>
                        <th>Region</th>
                        <th>Owner</th>
                        <th>Latency</th>
                        <th>Status</th>
                        <th>Notes</th>
                    </tr>
                </thead>
                <tbody>
                    <tr>
                        <td>MailSync</td>
                        <td>SeoulKR</td>
                        <td>김서연</td>
                        <td>142ms</td>
                        <td>Healthy</td>
                        <td>Zero packet loss observed</td>
                    </tr>
                    <tr>
                        <td>CalendarAPI</td>
                        <td>TokyoJP</td>
                        <td>박지훈</td>
                        <td>289ms</td>
                        <td>Degraded</td>
                        <td>Retry queue draining smoothly</td>
                    </tr>
                </tbody>
            </table>
        "#;
        let mut msg = sample_mail("m-table6", "c-table6", html);
        msg.meeting_request = None;

        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();
        let width = 60usize;
        let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, width, None, (24, 8));

        for (idx, rl) in lines.iter().enumerate() {
            assert!(
                rl.line.width() <= width,
                "table mail line {idx} exceeded width {width}: width={} text={:?}",
                rl.line.width(),
                rl.line.to_string()
            );
        }

        // Reconstruct each column's vertical text from `│`-delimited box rows so wrapped
        // cells like `"Servic"` + `"e"` or `"김"` + `"서"` + `"연"` verify lossless preservation.
        let mut cols_combined = vec![String::new(); 6];
        for rl in &lines {
            let text = rl.line.to_string();
            let trimmed = text.trim();
            if trimmed.starts_with('│') && trimmed.ends_with('│') {
                let inner = &trimmed['│'.len_utf8()..trimmed.len() - '│'.len_utf8()];
                let cells: Vec<&str> = inner.split('│').collect();
                assert_eq!(
                    cells.len(),
                    6,
                    "expected 6 columns per table row, got {cells:?}"
                );
                for (ci, cell) in cells.iter().enumerate() {
                    cols_combined[ci].push_str(cell.trim());
                }
            }
        }
        let all_cols = cols_combined.join("\n");
        for (ci, expected_tokens) in [
            (0, vec!["Service", "MailSync", "CalendarAPI"]),
            (1, vec!["Region", "SeoulKR", "TokyoJP"]),
            (2, vec!["Owner", "김서연", "박지훈"]),
            (3, vec!["Latency", "142ms", "289ms"]),
            (4, vec!["Status", "Healthy", "Degraded"]),
            (
                5,
                vec![
                    "Notes", "Zero", "packet", "loss", "observed", "Retry", "queue", "draining",
                    "smoothly",
                ],
            ),
        ] {
            for token in expected_tokens {
                assert!(
                    cols_combined[ci].contains(token),
                    "missing table cell token {token:?} in col {ci}:\n{all_cols}\nfull:\n{}",
                    lines_to_text(&lines)
                );
            }
        }
    }

    #[test]
    fn rsvp_banner_at_42_cols_preserves_decline_text_and_hit_target() {
        let msg = sample_mail("m-rsvp42", "c-rsvp42", "<p>Join us for review.</p>");
        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();
        let width = 42usize;
        let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, width, None, (24, 8));

        for (idx, rl) in lines.iter().enumerate() {
            assert!(
                rl.line.width() <= width,
                "rsvp mail line {idx} exceeded width {width}: width={} text={:?}",
                rl.line.width(),
                rl.line.to_string()
            );
        }

        let rendered = lines_to_text(&lines);
        assert!(rendered.contains("[Accept (a)]"), "got:\n{rendered}");
        assert!(rendered.contains("[Tentative (y)]"), "got:\n{rendered}");
        assert!(rendered.contains("[Decline (x)]"), "got:\n{rendered}");

        let decline_hit = lines.iter().find_map(|rl| {
            rl.inline_targets.iter().find(|&&(col, w, t)| {
                t == HitTarget::MeetingRsvp(EventRsvpAction::Decline)
                    && (col as usize) + (w as usize) <= width
            })
        });
        assert!(
            decline_hit.is_some(),
            "expected HitTarget::MeetingRsvp(Decline) within {width} cols"
        );
    }

    #[test]
    fn headers_attachments_and_code_block_wrap_losslessly_within_width() {
        let mut msg = sample_mail(
            "m-wrap-all",
            "c-wrap-all",
            "<pre><code>let very_long_identifier_for_wrapping_check = compute_lossless_layout(first_arg, second_arg, third_arg);\n\tindented_second_line();</code></pre>",
        );
        msg.meeting_request = None;
        msg.to_recipients = vec![
            EmailRecipient {
                name: Some("Alice Johnson".into()),
                address: "alice.johnson@contoso.com".into(),
            },
            EmailRecipient {
                name: Some("Bob Martinez".into()),
                address: "bob.martinez@contoso.com".into(),
            },
            EmailRecipient {
                name: Some("Carol Kim".into()),
                address: "carol.kim@contoso.com".into(),
            },
        ];
        msg.cc_recipients = vec![
            EmailRecipient {
                name: Some("Dave Park".into()),
                address: "dave.park@contoso.com".into(),
            },
            EmailRecipient {
                name: Some("Eve Choi".into()),
                address: "eve.choi@contoso.com".into(),
            },
        ];
        msg.attachments = vec![
            MailAttachment {
                id: "a1".into(),
                name: "architecture-overview-2026.pdf".into(),
                content_type: "application/pdf".into(),
                size: 1024,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            },
            MailAttachment {
                id: "a2".into(),
                name: "release-notes.md".into(),
                content_type: "text/markdown".into(),
                size: 512,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            },
            MailAttachment {
                id: "a3".into(),
                name: "screenshot-final.png".into(),
                content_type: "image/png".into(),
                size: 2048,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            },
        ];

        let theme = Theme::default();
        let expanded = std::collections::HashSet::new();
        let width = 44usize;
        let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, width, None, (24, 8));

        for (idx, rl) in lines.iter().enumerate() {
            assert!(
                rl.line.width() <= width,
                "wrapped mail line {idx} exceeded width {width}: width={} text={:?}",
                rl.line.width(),
                rl.line.to_string()
            );
            for &(col, w, _) in &rl.inline_targets {
                assert!(
                    (col as usize) + (w as usize) <= width,
                    "inline target ({col}, {w}) exceeded width {width} on line {idx}"
                );
            }
        }

        let rendered = lines_to_text(&lines);
        assert!(rendered.contains("carol.kim@contoso.com"));
        assert!(rendered.contains("eve.choi@contoso.com"));
        assert!(rendered.contains("[FILE architecture-overview-2026.pdf]"));
        assert!(rendered.contains("[MD release-notes.md]"));
        assert!(rendered.contains("[IMG screenshot-final.png]"));

        // Verify all 3 attachment chip hit targets exist in the attachment bar.
        for expected_idx in 0..3 {
            assert!(
                lines.iter().any(|rl| {
                    rl.inline_targets.iter().any(|&(_, _, t)| {
                        t == HitTarget::Attachment {
                            thread_pos: 0,
                            attach_index: expected_idx,
                        }
                    })
                }),
                "missing HitTarget::Attachment for index {expected_idx}"
            );
        }

        // Verify code block wraps with `│ ` continuation prefix and loses zero text.
        let code_lines: Vec<String> = lines
            .iter()
            .map(|rl| rl.line.to_string())
            .filter(|s| s.contains("│ "))
            .collect();
        assert!(
            code_lines.len() >= 3,
            "expected wrapped code block lines with │ prefix, got: {code_lines:?}"
        );
        let code_joined: String = code_lines
            .iter()
            .map(|l| l.split_once("│ ").map(|(_, r)| r.trim()).unwrap_or(""))
            .collect();
        assert!(code_joined.contains("very_long_identifier_for_wrapping_check"));
        assert!(code_joined.contains("third_arg);"));
        assert!(code_joined.contains("indented_second_line();"));
    }

    #[test]
    fn incremental_reader_cache_zero_invalidation_on_hover_scroll_search_and_single_msg_rebuild() {
        use crate::ui::{
            action::{dispatch, Action},
            overlays::Overlay,
        };

        MAIL_READER_CACHE.with(|c| c.borrow_mut().entries.clear());
        MAIL_MSG_RENDER_CACHE.with(|c| c.borrow_mut().clear());
        RENDERED_MAIL_MESSAGES.with(|c| c.set(0));

        let (mut app, mut ui) = make_reader_test_app();
        ui.inline_images = false;
        ui.group_threads = true;

        let make_msg = |id: &str, hour: u32, html: &str| {
            let mut m = sample_mail(id, "conv-inc", html);
            m.received_at = format!("2026-11-19T{hour:02}:00:00Z");
            m.meeting_request = None;
            m
        };
        let m1 = make_msg("inc-1", 8, "<p>First message body</p>");
        let m2 = make_msg("inc-2", 9, "<p>Second message body</p>");
        let m3 = make_msg(
            "inc-3",
            10,
            r#"<p>Latest message body</p><div id="divRplyFwdMsg"><p>Quoted history line</p></div>"#,
        );
        app.mail_messages = vec![m3.clone(), m2.clone(), m1.clone()];
        app.mail_detail_cache.insert(m1.id.clone(), m1.clone());
        app.mail_detail_cache.insert(m2.id.clone(), m2.clone());
        app.mail_detail_cache.insert(m3.id.clone(), m3.clone());
        app.set_active_mail_id(Some("inc-3".into()));

        // Initial render of 3-message thread renders all 3 messages.
        let (text0, hitmap0) = render_reader_text(&mut app, &mut ui);
        assert!(text0.contains("Latest message body"));
        assert!(hitmap0.region_of(HitTarget::ThreadItem(0)).is_some());
        assert!(hitmap0.region_of(HitTarget::ThreadItem(1)).is_some());
        assert!(hitmap0.region_of(HitTarget::QuotedToggle(2)).is_some());
        assert_eq!(RENDERED_MAIL_MESSAGES.with(|c| c.get()), 3);

        // Scroll, hover movement, and opening/closing Search overlay -> 0 re-renders.
        ui.mail_read_scroll.offset = 2;
        ui.hover.set_coords(12, 5);
        render_reader_text(&mut app, &mut ui);
        ui.push_overlay(Overlay::search());
        render_reader_text(&mut app, &mut ui);
        ui.close_top_overlay();
        ui.mail_read_scroll.offset = 0;
        render_reader_text(&mut app, &mut ui);
        assert_eq!(
            RENDERED_MAIL_MESSAGES.with(|c| c.get()),
            3,
            "hover, scroll, and search overlay must cause zero reader re-renders"
        );

        // Unrelated `mail_data_gen` bump still reuses all 3 per-message cache entries -> 0 re-renders.
        app.bump_mail_gen();
        render_reader_text(&mut app, &mut ui);
        assert_eq!(
            RENDERED_MAIL_MESSAGES.with(|c| c.get()),
            3,
            "unrelated mail_data_gen bump must hit per-message FxHashMap cache"
        );

        // Expanding quoted history on m3 re-renders ONLY m3 (1 message), reusing m1 and m2.
        dispatch(Action::ToggleQuotedHistory, &mut app, &mut ui);
        let (expanded_q, _) = render_reader_text(&mut app, &mut ui);
        assert!(expanded_q.contains("Quoted history line"));
        assert_eq!(
            RENDERED_MAIL_MESSAGES.with(|c| c.get()),
            4,
            "toggling quoted history must only re-render the affected message"
        );

        // Expanding older thread message m2 re-renders ONLY m2 (1 message), reusing m1 and m3.
        app.expanded_thread_ids.insert("inc-2".into());
        let (expanded_t, _) = render_reader_text(&mut app, &mut ui);
        assert!(expanded_t.contains("Second message body"));
        assert_eq!(
            RENDERED_MAIL_MESSAGES.with(|c| c.get()),
            5,
            "expanding one older thread message must only re-render that message"
        );
    }

    #[test]
    fn msg_render_cache_bounded_lru_half_eviction() {
        let mut cache = MailMsgRenderCache::new();
        let empty: Arc<[RenderedLine]> = Arc::from([]);

        // Insert MAIL_MSG_RENDER_CACHE_MAX + 1 entries across distinct frames.
        for i in 0..=(MAIL_MSG_RENDER_CACHE_MAX as u64) {
            let frame = cache.bump_frame();
            let key = MailMsgRenderKey {
                msg_id_hash: i,
                rev_hash: 1,
                env_sig: 1,
                width: 80,
                flags: MSG_FLAG_EXPANDED,
            };
            cache.insert(key, frame, Arc::clone(&empty));
        }

        assert!(
            cache.len() <= MAIL_MSG_RENDER_CACHE_MAX / 2 + 1,
            "expected half-eviction to <= {}, got {}",
            MAIL_MSG_RENDER_CACHE_MAX / 2 + 1,
            cache.len()
        );
        // Most recently inserted key must still be retained.
        let hottest = MailMsgRenderKey {
            msg_id_hash: MAIL_MSG_RENDER_CACHE_MAX as u64,
            rev_hash: 1,
            env_sig: 1,
            width: 80,
            flags: MSG_FLAG_EXPANDED,
        };
        let frame = cache.bump_frame();
        assert!(cache.get(&hottest, frame).is_some());
    }
}
