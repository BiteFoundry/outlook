//! Shared hashing, rendered-line caches, segmented reader stream, and parsed mail content cache.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use bitefoundry_tui_chrome::{DualHasher, FrameLruCache, SegmentedLineStream, SmallLru};
use ratatui::{layout::Rect, text::Line, widgets::Paragraph, Frame};
use rustc_hash::{FxBuildHasher, FxHasher};
use smallvec::SmallVec;

use crate::{
    img_preview::{self, RenderedTerminalImage},
    models::{MailAttachment, MailMessage, RichBlock},
    parser,
    ui::{
        app::AppState,
        hitmap::{HitMap, HitTarget},
        theme::Theme,
    },
};

// ---------------------------------------------------------------------------
// Shared DualHasher, LineSliceCache, and RenderedLine (reused across views)
// ---------------------------------------------------------------------------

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

pub(super) type LineCacheKey = (u64, u64);

pub struct LineSliceCache {
    inner: SmallLru<LineCacheKey, Arc<[RenderedLine]>>,
}

impl LineSliceCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: SmallLru::new(capacity),
        }
    }

    pub fn get(&mut self, sig: (u64, u64)) -> Option<Arc<[RenderedLine]>> {
        self.inner.get_cloned(&sig)
    }

    pub fn insert(&mut self, sig: (u64, u64), val: Arc<[RenderedLine]>) {
        self.inner.insert(sig, val);
    }
}

pub(super) const MAIL_MSG_RENDER_CACHE_MAX: usize = 256;

pub(super) const MSG_FLAG_EXPANDED: u8 = 1 << 0;
const MSG_FLAG_COLLAPSIBLE: u8 = 1 << 1;
const MSG_FLAG_QUOTE_EXPANDED: u8 = 1 << 2;
const MSG_FLAG_SHOW_LINK_URLS: u8 = 1 << 3;
const MSG_FLAG_INLINE_IMAGES: u8 = 1 << 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MailMsgRenderKey {
    pub(super) msg_id_hash: u64,
    pub(super) rev_hash: u64,
    pub(super) env_sig: u64,
    pub(super) width: u16,
    pub(super) flags: u8,
}

pub(super) type MailMsgRenderCache =
    FrameLruCache<MailMsgRenderKey, Arc<[RenderedLine]>, FxBuildHasher>;

pub(super) type ReaderStream = SegmentedLineStream<RenderedLine, Option<usize>>;
/// `(message id, attachment)` pairs of the inline images a reader layout requests every frame.
pub(super) type ReaderInlineImages = Arc<[(String, MailAttachment)]>;
pub(super) type ReaderEntry = (ReaderStream, ReaderInlineImages);

pub(super) struct ReaderStreamCache {
    inner: SmallLru<LineCacheKey, ReaderEntry>,
    pub(super) latest: Option<(LineCacheKey, ReaderEntry)>,
}

impl ReaderStreamCache {
    fn new(capacity: usize) -> Self {
        Self {
            inner: SmallLru::new(capacity),
            latest: None,
        }
    }

    pub(super) fn get(&mut self, sig: LineCacheKey) -> Option<ReaderEntry> {
        let hit = self.inner.get_cloned(&sig)?;
        self.latest = Some((sig, hit.clone()));
        Some(hit)
    }

    pub(super) fn insert(&mut self, sig: LineCacheKey, val: ReaderEntry) {
        self.latest = Some((sig, val.clone()));
        self.inner.insert(sig, val);
    }

    fn retain_latest(&mut self) {
        self.inner.clear();
        if let Some((sig, val)) = self.latest.clone() {
            self.inner.insert(sig, val);
        }
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.inner.clear();
        self.latest = None;
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner.len()
    }
}

thread_local! {
    pub(super) static MAIL_READER_CACHE: RefCell<ReaderStreamCache> = RefCell::new(ReaderStreamCache::new(6));
    pub(super) static MAIL_MSG_RENDER_CACHE: RefCell<MailMsgRenderCache> = RefCell::new(
        FrameLruCache::with_capacity_and_hasher(MAIL_MSG_RENDER_CACHE_MAX, FxBuildHasher),
    );
    #[cfg(test)]
    pub(super) static RENDERED_MAIL_MESSAGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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

pub(super) fn render_scrolled_stream(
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

    stream.for_each_visible_line(
        offset,
        height,
        |global_idx, _local_idx, &thread_pos_opt, r| {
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
        },
    );

    frame.render_widget(Paragraph::new(visible), area);
}

pub(crate) struct ReaderMailContent {
    pub(super) mail_id: String,
    mail_data_gen: u64,
    body_html_len: usize,
    attachments_len: usize,
    fingerprint: parser::html_in::HtmlCacheKey,
    pub(super) blocks: Arc<[RichBlock]>,
    pub(super) image_attachments: Vec<MailAttachment>,
    pub(super) has_attachments: bool,
    pub(super) has_images: bool,
    pub(super) has_quoted: bool,
}

impl ReaderMailContent {
    pub(super) fn refresh(slot: &mut Option<Self>, mail: Option<&MailMessage>, mail_data_gen: u64) {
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

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_reader_sig(
    thread_msgs: &[&MailMessage],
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
    fixed_title: bool,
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
    h.write_hash(&fixed_title);
    hash_theme_sig(&mut h, theme);
    h.finish()
}

pub(super) fn compute_reader_env_sig(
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
pub(super) fn compute_mail_msg_render_key(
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
