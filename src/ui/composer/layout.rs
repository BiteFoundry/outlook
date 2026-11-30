//! Soft-wrap layout, display slicing, and terminal rendering for [`ComposerState`].

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use unicode_width::UnicodeWidthChar;

use crate::ui::theme::Theme;

use super::ComposerState;

impl ComposerState {
    /// Renders the multiline soft-wrapped editor into `area`, returning the terminal cursor `(x, y)` when `focused`.
    pub fn draw_editor(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        focused: bool,
        placeholder: &str,
        surface_style: Style,
    ) -> Option<(u16, u16)> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let body_width = (area.width as usize).max(1);
        self.last_inner_width = body_width.min(u16::MAX as usize) as u16;
        let selection = self.selection_range();
        let (visual, cursor_row, cursor_col) = text_layout(&self.text, body_width, self.cursor);

        let height = area.height as usize;
        self.last_viewport_height = height;
        self.last_visual_lines = visual.len();
        let max_off = visual.len().saturating_sub(height);
        if !self.scroll_pinned {
            if cursor_row < self.scroll_offset {
                self.scroll_offset = cursor_row;
            } else if cursor_row >= self.scroll_offset + height {
                self.scroll_offset = cursor_row + 1 - height;
            }
        }
        self.scroll_offset = self.scroll_offset.min(max_off);
        let offset = self.scroll_offset;

        let mut lines: Vec<Line> = Vec::with_capacity(height);
        if self.text.is_empty() {
            lines.push(Line::from(Span::styled(
                truncate_display(placeholder, body_width),
                theme.muted_style().add_modifier(Modifier::ITALIC),
            )));
        } else {
            for &(start, end) in visual.iter().skip(offset).take(height) {
                push_line_spans(
                    &mut lines,
                    &self.text,
                    start,
                    end,
                    selection,
                    theme.selection(),
                );
            }
        }

        frame.render_widget(Paragraph::new(lines).style(surface_style), area);

        if !focused || cursor_row < offset || cursor_row >= offset + height {
            return None;
        }
        let cursor_y = area
            .y
            .saturating_add(cursor_row.saturating_sub(offset) as u16)
            .min(area.bottom().saturating_sub(1));
        let cursor_x = area
            .x
            .saturating_add(cursor_col as u16)
            .min(area.right().saturating_sub(1));
        Some((cursor_x, cursor_y))
    }
}

fn push_line_spans(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    start: usize,
    end: usize,
    selection: Option<(usize, usize)>,
    selection_style: Style,
) {
    let mut spans: Vec<Span> = Vec::new();
    let mut run = String::new();
    let mut run_selected = false;

    let slice = text.get(start..end).unwrap_or("");
    for (offset, ch) in slice.char_indices() {
        let pos = start + offset;
        let selected = selection
            .map(|(from, to)| pos >= from && pos < to)
            .unwrap_or(false);
        if !run.is_empty() && selected != run_selected {
            let style = if run_selected {
                selection_style
            } else {
                Style::default()
            };
            spans.push(Span::styled(std::mem::take(&mut run), style));
        }
        run_selected = selected;
        if ch == '\t' {
            run.push_str("    ");
        } else {
            run.push(ch);
        }
    }
    if !run.is_empty() {
        let style = if run_selected {
            selection_style
        } else {
            Style::default()
        };
        spans.push(Span::styled(run, style));
    }
    if spans.is_empty() {
        lines.push(Line::from(""));
    } else {
        lines.push(Line::from(spans));
    }
}

// ---------------------------------------------------------------------------
// Text layout helpers
// ---------------------------------------------------------------------------

pub fn text_layout(text: &str, width: usize, cursor: usize) -> (Vec<(usize, usize)>, usize, usize) {
    let width = width.max(1);
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut row = 0usize;
    let mut col = 0usize;
    let mut line_start = 0usize;
    let mut cursor_pos: Option<(usize, usize)> = None;

    for (index, ch) in text.char_indices() {
        if ch == '\n' {
            if index == cursor {
                cursor_pos = Some((row, col));
            }
            lines.push((line_start, index));
            row += 1;
            col = 0;
            line_start = index + 1;
            continue;
        }
        let char_width = if ch == '\t' {
            4
        } else {
            UnicodeWidthChar::width(ch).unwrap_or(0)
        };
        if col > 0 && col + char_width > width {
            lines.push((line_start, index));
            row += 1;
            col = 0;
            line_start = index;
        }
        if index == cursor {
            cursor_pos = Some((row, col));
        }
        col += char_width;
    }
    if cursor >= text.len() {
        cursor_pos = Some((row, col));
    }
    lines.push((line_start, text.len()));

    let (cursor_row, cursor_col) = cursor_pos.unwrap_or((row, col));
    (lines, cursor_row, cursor_col)
}

pub(super) fn line_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if ch == '\n' {
            ranges.push((start, index));
            start = index + 1;
        }
    }
    ranges.push((start, text.len()));
    ranges
}

pub(super) fn line_col(text: &str, cursor: usize) -> (usize, usize) {
    let ranges = line_ranges(text);
    let cursor = cursor.min(text.len());
    let mut line = 0;
    for (index, &(start, end)) in ranges.iter().enumerate() {
        if cursor <= end && cursor >= start {
            line = index;
            break;
        }
    }
    let (start, _) = ranges[line];
    (line, text[start..cursor.min(text.len())].chars().count())
}

pub(super) fn byte_at_col(text: &str, start: usize, end: usize, col: usize) -> usize {
    let mut pos = start;
    for (count, ch) in text[start..end].chars().enumerate() {
        if count >= col {
            break;
        }
        pos += ch.len_utf8();
    }
    pos
}

pub(super) fn prev_boundary(text: &str, cursor: usize) -> Option<usize> {
    if cursor == 0 || cursor > text.len() {
        return None;
    }
    let mut prev = cursor - 1;
    while !text.is_char_boundary(prev) {
        if prev == 0 {
            return None;
        }
        prev -= 1;
    }
    Some(prev)
}

pub(super) fn next_boundary(text: &str, cursor: usize) -> Option<usize> {
    if cursor >= text.len() {
        return None;
    }
    let ch = text[cursor..].chars().next()?;
    Some(cursor + ch.len_utf8())
}

pub fn normalize(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn truncate_display(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = if ch == '\t' {
            4
        } else {
            UnicodeWidthChar::width(ch).unwrap_or(0)
        };
        if used + w > width {
            break;
        }
        if ch == '\t' {
            out.push_str("    ");
        } else {
            out.push(ch);
        }
        used += w;
    }
    out
}

pub fn slice_display_window(text: &str, cursor: usize, max_width: usize) -> (String, usize) {
    if max_width == 0 {
        return (String::new(), 0);
    }
    let mut safe_cursor = cursor.min(text.len());
    while safe_cursor > 0 && !text.is_char_boundary(safe_cursor) {
        safe_cursor -= 1;
    }
    let cursor_total_col: usize = text[..safe_cursor]
        .chars()
        .map(|ch| {
            if ch == '\t' {
                1
            } else {
                UnicodeWidthChar::width(ch).unwrap_or(0)
            }
        })
        .sum();
    let scroll_col = if cursor_total_col < max_width {
        0
    } else {
        cursor_total_col.saturating_sub(max_width.saturating_sub(1))
    };

    let mut out = String::new();
    let mut col = 0usize;
    let mut start_col: Option<usize> = None;
    let mut vis_w = 0usize;
    for ch in text.chars() {
        let display_ch = if ch == '\t' { ' ' } else { ch };
        let cw = UnicodeWidthChar::width(display_ch).unwrap_or(0);
        if col < scroll_col {
            col += cw;
            continue;
        }
        if start_col.is_none() {
            start_col = Some(col);
        }
        if vis_w + cw > max_width {
            break;
        }
        out.push(display_ch);
        vis_w += cw;
        col += cw;
    }
    let origin = start_col.unwrap_or(col);
    let cursor_col = cursor_total_col
        .saturating_sub(origin)
        .min(max_width.saturating_sub(1));
    (out, cursor_col)
}
