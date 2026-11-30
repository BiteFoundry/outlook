//! Reusable multiline soft-wrapped Markdown editor: UTF-8 char-boundary
//! cursor/selection/undo/redo, clipboard image staging (`cid:` inline images),
//! and external `$EDITOR` editing.

mod io;
mod layout;
#[cfg(test)]
mod tests;

use std::ops::Range;

use crate::{
    img_preview::{self, RenderedTerminalImage},
    models::InlineImageUpload,
};

pub use io::{encode_rgba_to_png, external_edit, save_clipboard_rgba_to_temp_png};
pub use layout::{normalize, slice_display_window, text_layout, truncate_display};

use layout::{byte_at_col, line_col, line_ranges, next_boundary, prev_boundary};

const MAX_UNDO: usize = 200;

#[derive(Debug, Clone, Default)]
struct Snapshot {
    text: String,
    cursor: usize,
}

#[derive(Debug, Clone)]
pub struct ComposerState {
    text: String,
    cursor: usize,
    pub pending_images: Vec<InlineImageUpload>,
    pub pending_preview: Option<RenderedTerminalImage>,
    pub last_inner_width: u16,
    pub scroll_offset: usize,
    pub last_viewport_height: usize,
    pub last_visual_lines: usize,
    scroll_pinned: bool,
    anchor: Option<usize>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

impl PartialEq for ComposerState {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.cursor == other.cursor
            && self.pending_images.len() == other.pending_images.len()
    }
}

impl Eq for ComposerState {}

impl Default for ComposerState {
    fn default() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            pending_images: Vec::new(),
            pending_preview: None,
            last_inner_width: 72,
            scroll_offset: 0,
            last_viewport_height: 8,
            last_visual_lines: 1,
            scroll_pinned: false,
            anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
}

impl ComposerState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.pending_images.is_empty()
    }

    pub fn has_no_text(&self) -> bool {
        self.text.is_empty()
    }

    // ------------------------------------------------------------------
    // Editing
    // ------------------------------------------------------------------

    pub fn insert_char(&mut self, ch: char) {
        if ch == '\r' {
            return;
        }
        let mut buf = [0u8; 4];
        self.insert_replacing_selection(ch.encode_utf8(&mut buf));
    }

    pub fn insert_str(&mut self, value: &str) {
        let value = normalize(value);
        if value.is_empty() {
            return;
        }
        self.insert_replacing_selection(&value);
    }

    fn insert_replacing_selection(&mut self, value: &str) {
        self.scroll_pinned = false;
        if let Some((start, end)) = self.selection_range() {
            self.record();
            self.text.replace_range(start..end, value);
            self.cursor = start + value.len();
            self.anchor = None;
        } else {
            self.insert_at(self.cursor, value);
        }
    }

    pub fn newline(&mut self) {
        self.insert_char('\n');
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let Some(prev) = prev_boundary(&self.text, self.cursor) else {
            return;
        };
        self.delete_range(prev..self.cursor);
    }

    pub fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        if let Some(next) = next_boundary(&self.text, self.cursor) {
            self.delete_range(self.cursor..next);
        }
    }

    pub fn delete_word_backward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let pos = self.cursor.min(self.text.len());
        if pos == 0 {
            return;
        }
        let head = &self.text[..pos];
        let mut idx = head.len();
        while let Some((p, ch)) = head[..idx].char_indices().next_back() {
            if ch.is_whitespace() && ch != '\n' {
                idx = p;
            } else {
                break;
            }
        }
        if idx == head.len() {
            if let Some((p, '\n')) = head.char_indices().next_back() {
                self.delete_range(p..pos);
                return;
            }
        }
        while let Some((p, ch)) = head[..idx].char_indices().next_back() {
            if !ch.is_whitespace() {
                idx = p;
            } else {
                break;
            }
        }
        if idx < pos {
            self.delete_range(idx..pos);
        }
    }

    pub fn clear(&mut self) {
        if self.text.is_empty() && self.pending_images.is_empty() {
            return;
        }
        self.record();
        self.text.clear();
        self.cursor = 0;
        self.scroll_offset = 0;
        self.scroll_pinned = false;
        self.anchor = None;
        self.pending_images.clear();
        self.pending_preview = None;
    }

    pub fn stage_inline_image(
        &mut self,
        bytes: Vec<u8>,
        mime_type: &str,
        file_name: Option<String>,
    ) -> String {
        let preview = img_preview::decode_and_render_halfblocks(&bytes, 24, 5, (20, 22, 26)).ok();
        self.stage_inline_image_with_preview(bytes, mime_type, file_name, preview)
    }

    pub fn stage_inline_image_with_preview(
        &mut self,
        bytes: Vec<u8>,
        mime_type: &str,
        file_name: Option<String>,
        preview: Option<RenderedTerminalImage>,
    ) -> String {
        self.pending_preview = preview;
        let idx = self.pending_images.len() + 1;
        let temp_id = crate::new_uuid_v4();
        let content_id = format!("inline-img-{temp_id}@outlook-cli");
        let name = file_name.unwrap_or_else(|| format!("screenshot-{idx}.png"));
        self.pending_images.push(InlineImageUpload {
            temp_id,
            content_id: content_id.clone(),
            file_name: name,
            content_type: mime_type.to_string(),
            bytes,
        });
        content_id
    }

    pub fn clear_pending_images(&mut self) {
        self.pending_images.clear();
        self.pending_preview = None;
    }

    pub fn load_text(&mut self, value: &str) {
        self.text = normalize(value);
        self.cursor = self.text.len();
        self.scroll_pinned = false;
        self.anchor = None;
        self.undo.clear();
        self.redo.clear();
    }

    fn insert_at(&mut self, pos: usize, value: &str) {
        if value.is_empty() || pos > self.text.len() || !self.text.is_char_boundary(pos) {
            return;
        }
        self.scroll_pinned = false;
        self.record();
        self.text.insert_str(pos, value);
        self.cursor = pos + value.len();
        self.anchor = None;
    }

    fn delete_range(&mut self, range: Range<usize>) {
        if range.start >= range.end {
            return;
        }
        self.scroll_pinned = false;
        self.record();
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = None;
    }

    // ------------------------------------------------------------------
    // Selection / Cursor
    // ------------------------------------------------------------------

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.cursor {
            return None;
        }
        Some(if anchor < self.cursor {
            (anchor, self.cursor)
        } else {
            (self.cursor, anchor)
        })
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (start, end) = self.selection_range()?;
        self.text.get(start..end)
    }

    pub fn select_all(&mut self) {
        if self.text.is_empty() {
            self.anchor = None;
            return;
        }
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    pub fn delete_selection(&mut self) -> bool {
        match self.selection_range() {
            Some((start, end)) => {
                self.delete_range(start..end);
                true
            }
            None => false,
        }
    }

    pub fn move_left(&mut self, extend: bool) {
        if !extend {
            if let Some((start, _)) = self.selection_range() {
                self.anchor = None;
                self.cursor = start;
                return;
            }
        }
        if let Some(prev) = prev_boundary(&self.text, self.cursor) {
            self.move_to(prev, extend);
        }
    }

    pub fn move_right(&mut self, extend: bool) {
        if !extend {
            if let Some((_, end)) = self.selection_range() {
                self.anchor = None;
                self.cursor = end;
                return;
            }
        }
        if let Some(next) = next_boundary(&self.text, self.cursor) {
            self.move_to(next, extend);
        }
    }

    pub fn move_up(&mut self, extend: bool) {
        let (line, col) = line_col(&self.text, self.cursor);
        let ranges = line_ranges(&self.text);
        if line == 0 {
            self.move_to(0, extend);
            return;
        }
        let (start, end) = ranges[line - 1];
        let target = byte_at_col(&self.text, start, end, col);
        self.move_to(target, extend);
    }

    pub fn move_down(&mut self, extend: bool) {
        let (line, col) = line_col(&self.text, self.cursor);
        let ranges = line_ranges(&self.text);
        if line + 1 >= ranges.len() {
            self.move_to(self.text.len(), extend);
            return;
        }
        let (start, end) = ranges[line + 1];
        let target = byte_at_col(&self.text, start, end, col);
        self.move_to(target, extend);
    }

    pub fn move_home(&mut self, extend: bool) {
        let (line, _) = line_col(&self.text, self.cursor);
        let (start, _) = line_ranges(&self.text)[line];
        self.move_to(start, extend);
    }

    pub fn move_end(&mut self, extend: bool) {
        let (line, _) = line_col(&self.text, self.cursor);
        let (_, end) = line_ranges(&self.text)[line];
        self.move_to(end, extend);
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        self.scroll_pinned = false;
        let pos = pos.min(self.text.len());
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = pos;
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll_pinned = true;
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_pinned = true;
        let max_off = self
            .last_visual_lines
            .saturating_sub(self.last_viewport_height.max(1));
        self.scroll_offset = self.scroll_offset.saturating_add(lines).min(max_off);
    }

    // ------------------------------------------------------------------
    // Undo / Redo
    // ------------------------------------------------------------------

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
        }
    }

    fn record(&mut self) {
        self.undo.push(self.snapshot());
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(prev);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(next);
        true
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.scroll_pinned = false;
        self.text = snapshot.text;
        self.cursor = snapshot.cursor.min(self.text.len());
        while !self.text.is_char_boundary(self.cursor) {
            self.cursor = self.cursor.saturating_sub(1);
        }
        self.anchor = None;
    }

    pub fn line_count(&self) -> usize {
        self.text.split('\n').count().max(1)
    }
}
