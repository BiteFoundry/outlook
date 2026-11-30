//! Time formatting, width truncation, and plain-text line wrapping helpers.

use chrono::{DateTime, Local};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::RenderedLine;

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

pub(super) fn render_wrapped_plain_lines(
    out: &mut Vec<RenderedLine>,
    text: &str,
    max_width: usize,
) {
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
