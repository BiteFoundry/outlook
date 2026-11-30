//! Outlook HTML + attachment parser into `Vec<RichBlock>`, plain text, and GFM Markdown,
//! backed by [`bitefoundry_html::rich_ast`].

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use bitefoundry_html::rich_ast::{
    self as ast, compute_cache_key, has_display_none, parse_html_to_blocks_with_hooks,
    parse_markdown_to_blocks_ext, spans_are_blank as ast_spans_are_blank, FastHash64, HookDecision,
    HtmlEmitSink, HtmlIngressHooks, HtmlParseCache, RichBlock as AstBlock,
    TextStyleFlags as AstStyle, DEFAULT_CACHE_CAPACITY, DEFAULT_MAX_HTML_BYTES,
};
use bitefoundry_html::scraper::{node::Element, ElementRef, Node};

#[path = "html_ast_bridge.rs"]
mod ast_bridge;
use ast_bridge::{ast_blocks_to_model, model_blocks_to_ast};

use crate::models::{MailAttachment, RichBlock, RichSpan};

pub(crate) use bitefoundry_html::rich_ast::{normalize_content_id, HtmlCacheKey};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OutlookCustom {
    QuotedHistory {
        line_count: usize,
        blocks: Vec<AstBlock<OutlookCustom>>,
    },
}

pub(super) type OutlookAstBlock = AstBlock<OutlookCustom>;

static HTML_PARSE_CACHE: OnceLock<Mutex<HtmlParseCache<OutlookCustom>>> = OnceLock::new();

#[cfg(test)]
thread_local! {
    pub(crate) static DOM_PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn attachments_fingerprint(attachments: &[MailAttachment]) -> u64 {
    let mut h = FastHash64::new(0x4854_4d4c_9e37_79b9);
    h.mix_word(attachments.len() as u64);
    for att in attachments {
        h.write_bytes(att.id.as_bytes());
        h.write_bytes(att.name.as_bytes());
        h.write_bytes(att.content_type.as_bytes());
        h.mix_word(att.size);
        h.mix_word(u64::from(att.is_inline));
        h.write_opt_str(att.content_id.as_deref());
    }
    h.finish()
}

pub(crate) fn compute_parse_fingerprint(
    html: &str,
    attachments: &[MailAttachment],
) -> HtmlCacheKey {
    compute_cache_key(html, attachments_fingerprint(attachments))
}

fn has_plain_quote_or_reply_marker(text: &str) -> bool {
    text.lines().any(|line| {
        let t = line.trim_start();
        t.starts_with('>')
            || t.starts_with("-----Original Message-----")
            || t.starts_with("From:")
            || t.ends_with("wrote:")
    })
}

fn has_plain_markdown_syntax(text: &str) -> bool {
    if text.contains('\n') || text.contains('\r') {
        return true;
    }
    if text.bytes().any(|b| {
        matches!(
            b,
            b'*' | b'_' | b'`' | b'[' | b']' | b'~' | b'#' | b'\\' | b'|' | b'>'
        )
    }) {
        return true;
    }
    let trimmed = text.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("+ ") || trimmed.starts_with("---") {
        return true;
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits > 0 && trimmed[digits..].starts_with(". ")
}

fn try_fast_path_plain_or_empty(
    html: &str,
    attachments: &[MailAttachment],
) -> Option<Arc<[RichBlock]>> {
    if !attachments.is_empty() {
        return None;
    }
    let trimmed = html.trim();
    if trimmed.is_empty() {
        return Some(Arc::from([]));
    }
    if !html.contains('<')
        && !html.contains('&')
        && !html.contains('\0')
        && !has_plain_quote_or_reply_marker(html)
        && !has_plain_markdown_syntax(html)
    {
        return Some(Arc::from([RichBlock::Paragraph(vec![RichSpan::plain(
            trimmed,
        )])]));
    }
    None
}

pub fn parse_message_blocks_arc(html: &str, attachments: &[MailAttachment]) -> Arc<[RichBlock]> {
    if let Some(fast) = try_fast_path_plain_or_empty(html, attachments) {
        return fast;
    }
    if html.len() > DEFAULT_MAX_HTML_BYTES {
        let ast_blocks = parse_ast_uncached(html, attachments);
        return Arc::from(ast_blocks_to_model(&ast_blocks));
    }

    let key = compute_parse_fingerprint(html, attachments);
    let cache =
        HTML_PARSE_CACHE.get_or_init(|| Mutex::new(HtmlParseCache::new(DEFAULT_CACHE_CAPACITY)));
    {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.get(&key) {
            return Arc::from(ast_blocks_to_model(&cached));
        }
    }

    let parsed: Arc<[OutlookAstBlock]> = Arc::from(parse_ast_uncached(html, attachments));
    let model: Arc<[RichBlock]> = Arc::from(ast_blocks_to_model(&parsed));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(key, parsed);
    model
}

pub fn parse_message_blocks(html: &str, attachments: &[MailAttachment]) -> Vec<RichBlock> {
    parse_message_blocks_arc(html, attachments).to_vec()
}

pub(crate) fn parse_message_blocks_no_cache(
    html: &str,
    attachments: &[MailAttachment],
) -> Arc<[RichBlock]> {
    if let Some(fast) = try_fast_path_plain_or_empty(html, attachments) {
        return fast;
    }
    let ast_blocks = parse_ast_uncached(html, attachments);
    Arc::from(ast_blocks_to_model(&ast_blocks))
}

#[cfg(test)]
fn parse_message_blocks_uncached(html: &str, attachments: &[MailAttachment]) -> Vec<RichBlock> {
    ast_blocks_to_model(&parse_ast_uncached(html, attachments))
}

fn parse_ast_uncached(html: &str, attachments: &[MailAttachment]) -> Vec<OutlookAstBlock> {
    let mut hooks = OutlookHtmlHooks::new(attachments);
    if html.trim().is_empty() {
        let mut blocks = Vec::new();
        hooks.append_unseen_attachments(&mut blocks);
        return blocks;
    }

    if !html.contains('<') && !html.contains('&') {
        let mut blocks = parse_markdown_to_blocks_ext::<OutlookCustom>(html);
        hooks.finalize_quoted_history(&mut blocks);
        unwrap_sole_quoted_history(&mut blocks);
        hooks.append_unseen_attachments(&mut blocks);
        return blocks;
    }

    #[cfg(test)]
    DOM_PARSE_COUNT.with(|count| count.set(count.get() + 1));

    parse_html_to_blocks_with_hooks(html, &mut hooks)
}

pub fn blocks_to_plain(blocks: &[RichBlock]) -> String {
    let ast_blocks = model_blocks_to_ast(blocks);
    ast_blocks_to_plain(&ast_blocks)
}

pub fn blocks_to_markdown(blocks: &[RichBlock]) -> String {
    let ast_blocks = model_blocks_to_ast(blocks);
    ast_blocks_to_markdown(&ast_blocks)
}

fn ast_blocks_to_plain(blocks: &[OutlookAstBlock]) -> String {
    ast::blocks_to_plain_with(blocks, |ext| match ext {
        OutlookCustom::QuotedHistory { blocks, .. } => {
            let inner = ast_blocks_to_plain(blocks);
            (!inner.trim().is_empty()).then_some(inner)
        }
    })
}

fn ast_blocks_to_markdown(blocks: &[OutlookAstBlock]) -> String {
    ast::blocks_to_markdown_with(blocks, |ext| match ext {
        OutlookCustom::QuotedHistory { blocks, .. } => {
            let inner = ast_blocks_to_markdown(blocks);
            if inner.trim().is_empty() {
                None
            } else {
                let quoted = inner
                    .lines()
                    .map(|l| {
                        if l.trim().is_empty() {
                            ">".to_string()
                        } else {
                            format!("> {l}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(quoted)
            }
        }
    })
}

struct OutlookHtmlHooks<'a> {
    attachments: &'a [MailAttachment],
    seen_attachments: HashSet<String>,
    seen_inline_srcs: HashSet<String>,
    seen_content_ids: HashSet<String>,
    quoted_blocks: Vec<OutlookAstBlock>,
    in_quoted_history: bool,
}

impl<'a> OutlookHtmlHooks<'a> {
    fn new(attachments: &'a [MailAttachment]) -> Self {
        Self {
            attachments,
            seen_attachments: HashSet::new(),
            seen_inline_srcs: HashSet::new(),
            seen_content_ids: HashSet::new(),
            quoted_blocks: Vec::new(),
            in_quoted_history: false,
        }
    }

    fn is_seen_inline_attachment(&self, att: &MailAttachment) -> bool {
        if let Some(cid) = att.content_id.as_deref() {
            let norm = normalize_content_id(cid).to_ascii_lowercase();
            if !norm.is_empty() && self.seen_content_ids.contains(&norm) {
                return true;
            }
        }
        att.is_inline && self.seen_inline_srcs.contains(&att.id)
    }

    fn finalize_quoted_history(&mut self, blocks: &mut Vec<OutlookAstBlock>) {
        if !self.quoted_blocks.is_empty() {
            let quoted = std::mem::take(&mut self.quoted_blocks);
            if has_visible_content(blocks) {
                let line_count = count_ast_blocks_lines(&quoted);
                blocks.push(AstBlock::Custom(OutlookCustom::QuotedHistory {
                    line_count,
                    blocks: quoted,
                }));
            } else {
                blocks.extend(quoted);
            }
            return;
        }

        if let Some(split_idx) = find_trailing_quoted_split_index(blocks) {
            if has_visible_content(&blocks[..split_idx]) {
                let quoted = blocks.split_off(split_idx);
                if !quoted.is_empty() {
                    let line_count = count_ast_blocks_lines(&quoted);
                    blocks.push(AstBlock::Custom(OutlookCustom::QuotedHistory {
                        line_count,
                        blocks: quoted,
                    }));
                }
            }
        }
    }

    fn append_unseen_attachments(&self, blocks: &mut Vec<OutlookAstBlock>) {
        for att in self.attachments {
            if !self.seen_attachments.contains(&att.id) && !self.is_seen_inline_attachment(att) {
                blocks.push(AstBlock::AttachmentChip {
                    id: att.id.clone(),
                    name: (!att.name.trim().is_empty()).then(|| att.name.clone()),
                });
            }
        }
    }
}

impl HtmlIngressHooks<OutlookCustom> for OutlookHtmlHooks<'_> {
    fn on_element(
        &mut self,
        el_ref: ElementRef<'_>,
        style: AstStyle,
        href: Option<&str>,
        sink: &mut HtmlEmitSink<OutlookCustom>,
    ) -> HookDecision {
        let el = el_ref.value();
        if !self.in_quoted_history && is_quoted_history_boundary(el_ref) {
            sink.flush_paragraph();
            self.in_quoted_history = true;
            if el.name() == "hr" {
                return HookDecision::Handled;
            }
        }

        match el.name() {
            "emoji" => {
                let emoji_text = non_empty_attr(el, "alt")
                    .or_else(|| non_empty_attr(el, "title"))
                    .map(str::to_string)
                    .or_else(|| {
                        el_ref.descendants().find_map(|desc| {
                            let desc_el = ElementRef::wrap(desc)?;
                            if desc_el.value().name() == "img" {
                                non_empty_attr(desc_el.value(), "alt")
                                    .or_else(|| non_empty_attr(desc_el.value(), "title"))
                                    .map(str::to_string)
                            } else {
                                None
                            }
                        })
                    });
                if let Some(alt) = emoji_text {
                    sink.push_raw_span(&alt, style, href);
                    HookDecision::Handled
                } else {
                    HookDecision::Continue
                }
            }
            "img" => {
                if is_tracking_pixel_img(el) {
                    return HookDecision::Handled;
                }
                if is_emoji_sprite_img(el) {
                    if let Some(alt) =
                        non_empty_attr(el, "alt").or_else(|| non_empty_attr(el, "title"))
                    {
                        sink.push_raw_span(alt, style, href);
                    }
                    return HookDecision::Handled;
                }
                HookDecision::Continue
            }
            _ => HookDecision::Continue,
        }
    }

    fn on_block(&mut self, block: OutlookAstBlock) -> Option<OutlookAstBlock> {
        if let AstBlock::InlineImageChip {
            ref src,
            ref content_id,
            ..
        } = block
        {
            self.seen_inline_srcs.insert(src.clone());
            if let Some(cid) = content_id {
                self.seen_content_ids.insert(cid.to_ascii_lowercase());
            }
        }
        if self.in_quoted_history {
            self.quoted_blocks.push(block);
            None
        } else {
            Some(block)
        }
    }

    fn on_finish(&mut self, blocks: &mut Vec<OutlookAstBlock>) {
        self.finalize_quoted_history(blocks);
        unwrap_sole_quoted_history(blocks);
        self.in_quoted_history = false;
        self.append_unseen_attachments(blocks);
    }
}

fn count_ast_blocks_lines(blocks: &[OutlookAstBlock]) -> usize {
    let plain = ast_blocks_to_plain(blocks);
    plain.lines().count().max(blocks.len()).max(1)
}

fn block_has_visible_content(block: &OutlookAstBlock) -> bool {
    match block {
        AstBlock::Paragraph(spans) | AstBlock::Heading { spans, .. } | AstBlock::Quote(spans) => {
            !ast_spans_are_blank(spans)
        }
        AstBlock::CodeBlock { code, .. } => !code.trim().is_empty(),
        AstBlock::BulletList(items) | AstBlock::OrderedList { items, .. } => {
            items.iter().any(|item| !ast_spans_are_blank(&item.spans))
        }
        AstBlock::Table(table) => !table.is_empty(),
        AstBlock::AttachmentChip { .. } | AstBlock::InlineImageChip { .. } => true,
        AstBlock::Divider | AstBlock::Custom(OutlookCustom::QuotedHistory { .. }) => false,
    }
}

fn has_visible_content(blocks: &[OutlookAstBlock]) -> bool {
    blocks.iter().any(block_has_visible_content)
}

fn unwrap_sole_quoted_history(blocks: &mut Vec<OutlookAstBlock>) {
    while !has_visible_content(blocks)
        && blocks
            .iter()
            .any(|b| matches!(b, AstBlock::Custom(OutlookCustom::QuotedHistory { .. })))
    {
        let prev = std::mem::take(blocks);
        for b in prev {
            match b {
                AstBlock::Custom(OutlookCustom::QuotedHistory { blocks: inner, .. }) => {
                    blocks.extend(inner);
                }
                other => blocks.push(other),
            }
        }
    }
}

fn find_trailing_quoted_split_index(blocks: &[OutlookAstBlock]) -> Option<usize> {
    if blocks.is_empty() {
        return None;
    }

    for (idx, block) in blocks.iter().enumerate() {
        if let AstBlock::Paragraph(spans) = block {
            let text = ast::spans_to_plain(spans);
            let trimmed = text.trim();
            let is_en_hdr = trimmed.starts_with("-----Original Message-----")
                || (trimmed.contains("From:")
                    && (trimmed.contains("Sent:") || trimmed.contains("Date:")));
            let is_ko_hdr = trimmed.contains("보낸 사람:")
                && (trimmed.contains("보낸 날짜:") || trimmed.contains("제목:"));
            if (is_en_hdr || is_ko_hdr) && has_visible_content(&blocks[..idx]) {
                return Some(idx);
            }
        }
    }

    let mut quote_start = blocks.len();
    while quote_start > 0 && matches!(blocks[quote_start - 1], AstBlock::Quote(_)) {
        quote_start -= 1;
    }
    if quote_start < blocks.len() {
        if quote_start > 0 {
            if let AstBlock::Paragraph(spans) = &blocks[quote_start - 1] {
                let prev = ast::spans_to_plain(spans);
                let t = prev.trim();
                if t.ends_with("wrote:") || t.ends_with("wrote :") {
                    quote_start -= 1;
                }
            }
        }
        if quote_start > 0 && matches!(blocks[quote_start - 1], AstBlock::Divider) {
            quote_start -= 1;
        }
        if quote_start > 0 {
            return Some(quote_start);
        }
    }

    None
}

fn is_quoted_history_boundary(el_ref: ElementRef<'_>) -> bool {
    let el = el_ref.value();
    if let Some(id) = el.attr("id") {
        let lower_id = id.trim().to_ascii_lowercase();
        if matches!(lower_id.as_str(), "appendonsend" | "divrplyfwdmsg") {
            return true;
        }
    }
    if let Some(cls) = el.attr("class") {
        if cls.split_whitespace().any(|c| {
            let lc = c.to_ascii_lowercase();
            matches!(
                lc.as_str(),
                "gmail_quote" | "gmail_quote_container" | "yahoo_quoted" | "outlookmessageheader"
            )
        }) {
            return true;
        }
    }
    if el.name() == "hr" && el.attr("tabindex").is_some_and(|v| v.trim() == "-1") {
        let mut tail_text = String::new();
        for sib in el_ref.next_siblings().take(6) {
            if let Some(sib_el) = ElementRef::wrap(sib) {
                if sib_el.value().attr("id").is_some_and(|id| {
                    let l = id.trim().to_ascii_lowercase();
                    l == "divrplyfwdmsg" || l == "appendonsend"
                }) {
                    return true;
                }
                tail_text.push_str(&ast::collect_raw_text(sib_el));
            } else if let Node::Text(t) = sib.value() {
                tail_text.push_str(t.text.as_ref());
            }
        }
        let has_en_hdr = tail_text.contains("From:")
            && (tail_text.contains("Sent:")
                || tail_text.contains("Date:")
                || tail_text.contains("Subject:"));
        let has_ko_hdr = tail_text.contains("보낸 사람:")
            && (tail_text.contains("보낸 날짜:") || tail_text.contains("제목:"));
        if has_en_hdr || has_ko_hdr {
            return true;
        }
    }
    false
}

fn parse_css_dim_px(raw: &str) -> Option<u32> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let num_str = trimmed.strip_suffix("px").unwrap_or(&trimmed).trim();
    num_str
        .parse::<f32>()
        .ok()
        .map(|v| v.round().max(0.0) as u32)
}

fn is_tracking_pixel_img(el: &Element) -> bool {
    if has_display_none(el) {
        return true;
    }
    let attr_w = el.attr("width").and_then(parse_css_dim_px);
    let attr_h = el.attr("height").and_then(parse_css_dim_px);
    if matches!((attr_w, attr_h), (Some(w), Some(h)) if w <= 1 && h <= 1)
        || attr_w == Some(0)
        || attr_h == Some(0)
    {
        return true;
    }
    if let Some(style) = el.attr("style") {
        let mut css_w: Option<u32> = None;
        let mut css_h: Option<u32> = None;
        for decl in style.split(';') {
            let Some((prop, val)) = decl.split_once(':') else {
                continue;
            };
            let prop_l = prop.trim().to_ascii_lowercase();
            if prop_l == "width" {
                css_w = parse_css_dim_px(val);
            } else if prop_l == "height" {
                css_h = parse_css_dim_px(val);
            }
        }
        if matches!((css_w, css_h), (Some(w), Some(h)) if w <= 1 && h <= 1)
            || css_w == Some(0)
            || css_h == Some(0)
        {
            return true;
        }
    }
    false
}

fn non_empty_attr<'a>(el: &'a Element, name: &str) -> Option<&'a str> {
    el.attr(name).map(str::trim).filter(|s| !s.is_empty())
}

fn is_emoji_sprite_img(el: &Element) -> bool {
    if el
        .attr("itemtype")
        .is_some_and(|t| t.to_ascii_lowercase().contains("emoji"))
    {
        return true;
    }
    el.attr("src").is_some_and(|src| {
        let lower = src.to_ascii_lowercase();
        lower.contains("statics.teams.cdn.office.net")
            || lower.contains("/personal-expressions/")
            || lower.contains("/emoticons/")
    })
}

#[cfg(test)]
#[path = "html_in_tests.rs"]
mod tests;
