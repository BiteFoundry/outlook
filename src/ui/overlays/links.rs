//! Link Extractor Overlay (`L`): extracts all URLs (HTML `<a href>`, Markdown `[label](url)`,
//! and bare `https://...` / `http://...` links) from the currently open email or calendar event.
//!
//! Controls: `j`/`k`/`↑`/`↓` navigate, `Enter` open in browser, `y` copy URL, `Esc`/`q`/`u` close.

use std::collections::HashMap;
use std::sync::LazyLock;

use bitefoundry_html::scraper::{Html, Selector};
use bitefoundry_tui_chrome::modals::{
    render_list_modal, ListModalItem, ListModalOutcome, ListModalState,
};
use bitefoundry_tui_chrome::selection_offset;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{layout::Rect, Frame};

use crate::{
    models::{CalendarEvent, MailMessage},
    ui::{
        action::Action,
        app::UiState,
        hitmap::{HitMap, HitTarget},
        overlays::OverlayOutcome,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct LinkExtractorOverlay {
    pub context_title: String,
    pub links: Vec<ExtractedLink>,
    pub selected: usize,
}

impl LinkExtractorOverlay {
    pub fn from_mail(msg: &MailMessage) -> Self {
        let links = extract_links_from_mail(msg);
        Self {
            context_title: msg.effective_subject().to_string(),
            links,
            selected: 0,
        }
    }

    pub fn from_event(ev: &CalendarEvent) -> Self {
        let links = extract_links_from_event(ev);
        Self {
            context_title: ev.subject.clone(),
            links,
            selected: 0,
        }
    }

    pub fn current_url(&self) -> Option<&str> {
        let idx = self.selected.min(self.links.len().saturating_sub(1));
        self.links.get(idx).map(|l| l.url.as_str())
    }

    pub fn select(&mut self, index: usize) {
        if index < self.links.len() {
            self.selected = index;
        }
    }

    fn to_list_modal(&self) -> ListModalState {
        let items = self
            .links
            .iter()
            .map(|item| {
                let has_distinct_label = !item.label.is_empty()
                    && !item.label.eq_ignore_ascii_case(&item.url)
                    && !item
                        .label
                        .trim_end_matches('/')
                        .eq_ignore_ascii_case(item.url.trim_end_matches('/'));
                let (label, value) = if has_distinct_label {
                    (item.label.clone(), item.url.clone())
                } else {
                    (item.url.clone(), String::new())
                };
                ListModalItem::new(label, value).with_detail(format!("Selected: {}", item.url))
            })
            .collect();
        let mut state = ListModalState::new(
            format!(
                "Links ({}) · Enter Open · y Copy · Esc Close",
                self.links.len()
            ),
            items,
        )
        .with_empty_message("No URLs found in the currently open item")
        .with_numbered(true);
        state.select(self.selected);
        state
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut state = self.to_list_modal();
        let outcome = match action {
            Action::CloseOverlay | Action::OpenLinkExtractor | Action::Input('u' | 'L') => {
                return OverlayOutcome::Close;
            }
            Action::Quit | Action::QuitConfirm => return OverlayOutcome::NotHandled,
            Action::MoveUp | Action::CursorUp => state.handle_key(key(KeyCode::Up)),
            Action::MoveDown | Action::CursorDown => state.handle_key(key(KeyCode::Down)),
            Action::CursorHome | Action::ScrollTop => {
                state.selected = 0;
                ListModalOutcome::Handled
            }
            Action::CursorEnd | Action::ScrollBottom => {
                state.selected = self.links.len().saturating_sub(1);
                ListModalOutcome::Handled
            }
            Action::Activate | Action::OverlaySubmit => state.handle_key(key(KeyCode::Enter)),
            Action::Input(ch) => state.handle_key(key(KeyCode::Char(*ch))),
            _ => ListModalOutcome::Handled,
        };
        self.selected = state.selected;
        match outcome {
            ListModalOutcome::Closed => OverlayOutcome::Close,
            ListModalOutcome::Activated(idx) => self
                .links
                .get(idx)
                .map(|l| OverlayOutcome::CloseAndDispatch(Action::OpenUrl(l.url.clone())))
                .unwrap_or(OverlayOutcome::Close),
            ListModalOutcome::Secondary(idx) => self
                .links
                .get(idx)
                .map(|l| OverlayOutcome::Dispatch(Action::CopyUrlToClipboard(l.url.clone())))
                .unwrap_or(OverlayOutcome::Handled),
            ListModalOutcome::Handled => OverlayOutcome::Handled,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let state = self.to_list_modal();
        let rect = render_list_modal(frame.buffer_mut(), area, &state, &ui.theme.styles);
        if rect.is_empty() {
            return;
        }
        hitmap.add(rect, HitTarget::OverlayBody);

        let inner_x = rect.x.saturating_add(1);
        let inner_y = rect.y.saturating_add(1);
        let inner_w = rect.width.saturating_sub(2);
        let inner_h = rect.height.saturating_sub(2);
        if inner_w == 0 || inner_h == 0 || self.links.is_empty() {
            return;
        }
        let visible = if inner_h >= 3 {
            usize::from(inner_h.saturating_sub(2))
        } else {
            usize::from(inner_h)
        };
        let sel = self.selected.min(self.links.len() - 1);
        let skip = selection_offset(sel, self.links.len(), visible, 0);
        for (row, index) in (skip..self.links.len()).take(visible).enumerate() {
            let y = inner_y.saturating_add(row as u16);
            hitmap.add_line(inner_x, y, inner_w, HitTarget::OverlayItem { index });
        }
    }
}

/// Extracts all unique URLs from an Outlook email (meeting link, HTML `<a href>`, Markdown
/// `[label](url)`, bare `https://...` / `http://...`, and `web_link`).
pub fn extract_links_from_mail(msg: &MailMessage) -> Vec<ExtractedLink> {
    let mut acc = LinkAccumulator::default();
    if let Some(ref mr) = msg.meeting_request {
        if let Some(ref url) = mr.online_meeting_url {
            acc.push("Join Online Meeting", url);
        }
    }
    extract_into_acc(&mut acc, &msg.body_html, &msg.body_plain);
    if let Some(ref url) = msg.web_link {
        acc.push("Open in Outlook Web", url);
    }
    acc.finish()
}

/// Extracts all unique URLs from an Outlook calendar event (online meeting URL, HTML/text body,
/// and `web_link`).
pub fn extract_links_from_event(ev: &CalendarEvent) -> Vec<ExtractedLink> {
    let mut acc = LinkAccumulator::default();
    if let Some(ref url) = ev.online_meeting_url {
        acc.push("Join Online Meeting", url);
    }
    extract_into_acc(&mut acc, &ev.body_html, &ev.body_plain);
    if let Some(ref url) = ev.web_link {
        acc.push("Open Event in Outlook Web", url);
    }
    acc.finish()
}

/// Extracts all unique URLs from HTML (`<a href>`) and plain/Markdown text.
pub fn extract_links_from_html_and_text(html: &str, plain: &str) -> Vec<ExtractedLink> {
    let mut acc = LinkAccumulator::default();
    extract_into_acc(&mut acc, html, plain);
    acc.finish()
}

static LINK_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("a[href]").expect("valid static link selector"));

fn extract_into_acc(acc: &mut LinkAccumulator, html: &str, plain: &str) {
    if !html.trim().is_empty() {
        let fragment = Html::parse_fragment(html);
        for el in fragment.select(&LINK_SELECTOR) {
            if let Some(href) = el.value().attr("href") {
                let label: String = el
                    .text()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                acc.push(&label, href);
            }
        }
        // Also scan visible text nodes inside HTML for Markdown or bare URLs not wrapped in <a>
        let html_text: String = fragment.root_element().text().collect::<Vec<_>>().join(" ");
        extract_markdown_and_bare_urls(acc, &html_text);
    }
    if !plain.trim().is_empty() {
        extract_markdown_and_bare_urls(acc, plain);
    }
}

fn extract_markdown_and_bare_urls(acc: &mut LinkAccumulator, text: &str) {
    // 1. Markdown links: [label](https://...)
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close_bracket) = find_next_byte(bytes, i + 1, b']') {
                if close_bracket + 1 < bytes.len() && bytes[close_bracket + 1] == b'(' {
                    if let Some(close_paren) = find_matching_paren(bytes, close_bracket + 2) {
                        let label = text[i + 1..close_bracket].trim();
                        let raw_target = text[close_bracket + 2..close_paren].trim();
                        // Markdown links may have an optional title after whitespace: [x](url "title")
                        let url_part = raw_target
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .trim_matches(|c| c == '<' || c == '>');
                        if is_http_url(url_part) {
                            acc.push(label, url_part);
                            i = close_paren + 1;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }

    // 2. Bare http:// and https:// URLs
    let mut scan = 0;
    while scan < text.len() {
        let rest = &text[scan..];
        let next_https = rest.find("https://");
        let next_http = rest.find("http://");
        let rel = match (next_https, next_http) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        let start = scan + rel;
        let tail = &text[start..];
        let mut end = tail.len();
        for (idx, ch) in tail.char_indices() {
            if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
                end = idx;
                break;
            }
        }
        let cleaned = trim_trailing_url_punct(&tail[..end]);
        if is_http_url(cleaned) {
            acc.push("", cleaned);
        }
        scan = start + end.max(1);
    }
}

fn find_next_byte(bytes: &[u8], start: usize, needle: u8) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            return None;
        }
        if bytes[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_matching_paren(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return None,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn trim_trailing_url_punct(raw: &str) -> &str {
    let mut s = raw;
    while let Some(last) = s.chars().last() {
        let should_strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                let opens = s.chars().filter(|&c| c == '(').count();
                let closes = s.chars().filter(|&c| c == ')').count();
                closes > opens
            }
            ']' => {
                let opens = s.chars().filter(|&c| c == '[').count();
                let closes = s.chars().filter(|&c| c == ']').count();
                closes > opens
            }
            '}' => {
                let opens = s.chars().filter(|&c| c == '{').count();
                let closes = s.chars().filter(|&c| c == '}').count();
                closes > opens
            }
            _ => false,
        };
        if should_strip {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

fn is_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("https://") && trimmed.len() > 8)
        || (lower.starts_with("http://") && trimmed.len() > 7)
}

#[derive(Default)]
struct LinkAccumulator {
    links: Vec<ExtractedLink>,
    index_by_url: HashMap<String, usize>,
}

impl LinkAccumulator {
    fn push(&mut self, label: &str, raw_url: &str) {
        let url = raw_url.trim();
        if !is_http_url(url) {
            return;
        }
        let clean_label = label.trim().to_string();
        if let Some(&existing_idx) = self.index_by_url.get(url) {
            // Upgrade label if previously bare and now we have a human-readable label
            if self.links[existing_idx].label.is_empty()
                && !clean_label.is_empty()
                && !clean_label.eq_ignore_ascii_case(url)
            {
                self.links[existing_idx].label = clean_label;
            }
            return;
        }
        let idx = self.links.len();
        self.index_by_url.insert(url.to_string(), idx);
        self.links.push(ExtractedLink {
            label: clean_label,
            url: url.to_string(),
        });
    }

    fn finish(self) -> Vec<ExtractedLink> {
        self.links
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_html_markdown_and_bare_urls_with_dedup_and_balanced_parens() {
        let html = r#"
            <p>Read the <a href="https://docs.example.com/q4">Q4 Report</a>
            and check <a href="mailto:ignored@example.com">email</a>
            plus <a href="javascript:void(0)">noop</a>.</p>
            <p>Also see https://en.wikipedia.org/wiki/Rust_(programming_language).</p>
        "#;
        let plain = "Check [Design Doc](https://design.example.com/spec) and https://docs.example.com/q4, or http://status.example.org/health!";

        let links = extract_links_from_html_and_text(html, plain);
        assert_eq!(links.len(), 4);
        assert_eq!(links[0].label, "Q4 Report");
        assert_eq!(links[0].url, "https://docs.example.com/q4");
        assert_eq!(
            links[1].url,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(links[2].label, "Design Doc");
        assert_eq!(links[2].url, "https://design.example.com/spec");
        assert_eq!(links[3].url, "http://status.example.org/health");
    }

    #[test]
    fn overlay_navigation_open_copy_and_close() {
        let mut overlay = LinkExtractorOverlay {
            context_title: "Test".into(),
            links: vec![
                ExtractedLink {
                    label: "First".into(),
                    url: "https://one.example.com".into(),
                },
                ExtractedLink {
                    label: "Second".into(),
                    url: "https://two.example.com".into(),
                },
            ],
            selected: 0,
        };

        assert_eq!(overlay.handle(&Action::MoveDown), OverlayOutcome::Handled);
        assert_eq!(overlay.selected, 1);
        assert_eq!(
            overlay.handle(&Action::Input('y')),
            OverlayOutcome::Dispatch(Action::CopyUrlToClipboard("https://two.example.com".into()))
        );
        assert_eq!(
            overlay.handle(&Action::Activate),
            OverlayOutcome::CloseAndDispatch(Action::OpenUrl("https://two.example.com".into()))
        );
        assert_eq!(overlay.handle(&Action::CloseOverlay), OverlayOutcome::Close);
    }
}
