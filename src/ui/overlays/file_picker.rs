//! Interactive File Picker Overlay (`Ctrl+F` in Mail Compose), backed by
//! [`bitefoundry_tui_chrome::modals::file_picker`].

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use bitefoundry_tui_chrome::modals::render_file_picker_modal;
pub use bitefoundry_tui_chrome::modals::{
    FilePickerEntry, FilePickerMode, FilePickerOutcome, FilePickerState,
};
use bitefoundry_tui_chrome::selection_offset;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{layout::Rect, Frame};

use crate::ui::{
    action::Action,
    app::UiState,
    hitmap::{HitMap, HitTarget},
    overlays::OverlayOutcome,
};

/// Parses newline-delimited output from `zoxide query -l` into existing directory paths.
pub fn parse_zoxide_output(stdout: &str) -> Vec<PathBuf> {
    bitefoundry_tui_chrome::modals::parse_zoxide_output(stdout)
        .into_iter()
        .filter(|p| p.is_dir())
        .collect()
}

#[derive(Debug, Clone)]
pub struct FilePickerOverlay {
    pub state: FilePickerState,
}

impl Deref for FilePickerOverlay {
    type Target = FilePickerState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl DerefMut for FilePickerOverlay {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

impl Default for FilePickerOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl FilePickerOverlay {
    fn strip_parent_entry(state: &mut FilePickerState) {
        state.entries.retain(|e| e.name != "..");
        if !state.entries.is_empty() && state.selected >= state.entries.len() {
            state.selected = state.entries.len() - 1;
        }
    }

    pub fn new() -> Self {
        let mut state = FilePickerState::new();
        Self::strip_parent_entry(&mut state);
        Self { state }
    }

    pub fn new_in_dir(dir: PathBuf) -> Self {
        let mut state = FilePickerState::open_dir(dir);
        Self::strip_parent_entry(&mut state);
        Self { state }
    }

    pub fn load_dir(&mut self, dir: PathBuf) {
        self.state.current_dir = dir;
        self.state.filter.clear();
        self.state.reload_entries();
        Self::strip_parent_entry(&mut self.state);
    }

    pub fn enter_zoxide_with_dirs(&mut self, dirs: Vec<PathBuf>) {
        let _ = self.state.enter_zoxide_mode_with(dirs);
    }

    pub fn select(&mut self, index: usize) {
        self.state.select(index);
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let outcome = match action {
            Action::Quit | Action::QuitConfirm => return OverlayOutcome::NotHandled,
            Action::CloseOverlay => self.state.handle_key(key(KeyCode::Esc)),
            Action::MoveUp | Action::CursorUp => self.state.handle_key(key(KeyCode::Up)),
            Action::MoveDown | Action::CursorDown => self.state.handle_key(key(KeyCode::Down)),
            Action::CursorHome | Action::ScrollTop => {
                match self.state.mode {
                    FilePickerMode::Browse => self.state.selected = 0,
                    FilePickerMode::ZoxideJump => self.state.zoxide_selected = 0,
                }
                FilePickerOutcome::Handled
            }
            Action::CursorEnd | Action::ScrollBottom => {
                match self.state.mode {
                    FilePickerMode::Browse => {
                        self.state.selected = self.state.filtered_entries().len().saturating_sub(1);
                    }
                    FilePickerMode::ZoxideJump => {
                        self.state.zoxide_selected =
                            self.state.filtered_zoxide_dirs().len().saturating_sub(1);
                    }
                }
                FilePickerOutcome::Handled
            }
            Action::Backspace => self.state.handle_key(key(KeyCode::Backspace)),
            Action::Activate | Action::OverlaySubmit => self.state.handle_key(key(KeyCode::Enter)),
            Action::Input(ch) => self.state.handle_key(key(KeyCode::Char(*ch))),
            Action::Paste(text) => {
                self.state.handle_paste(text);
                FilePickerOutcome::Handled
            }
            _ => FilePickerOutcome::Handled,
        };
        Self::strip_parent_entry(&mut self.state);
        match outcome {
            FilePickerOutcome::Picked(path) => {
                OverlayOutcome::CloseAndDispatch(Action::AttachComposeFile(path))
            }
            FilePickerOutcome::Closed => OverlayOutcome::Close,
            FilePickerOutcome::Handled => OverlayOutcome::Handled,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let rect =
            render_file_picker_modal(frame.buffer_mut(), area, &self.state, &ui.theme.styles);
        if rect.is_empty() {
            return;
        }
        hitmap.add(rect, HitTarget::OverlayBody);

        let inner_x = rect.x.saturating_add(1);
        let inner_y = rect.y.saturating_add(1);
        let inner_w = rect.width.saturating_sub(2);
        let inner_h = rect.height.saturating_sub(2);
        if inner_w == 0 || inner_h < 2 {
            return;
        }
        let inner_bottom = inner_y.saturating_add(inner_h);
        let list_y = if self.state.mode == FilePickerMode::Browse && inner_h >= 3 {
            inner_y.saturating_add(2)
        } else {
            inner_y.saturating_add(1)
        };
        let has_status = self.state.status.is_some() && inner_bottom > list_y.saturating_add(1);
        let visible = usize::from(
            inner_bottom
                .saturating_sub(u16::from(has_status))
                .saturating_sub(list_y),
        );
        if visible == 0 {
            return;
        }

        let (total, sel) = match self.state.mode {
            FilePickerMode::Browse => (self.state.filtered_entries().len(), self.state.selected),
            FilePickerMode::ZoxideJump => (
                self.state.filtered_zoxide_dirs().len(),
                self.state.zoxide_selected,
            ),
        };
        if total == 0 {
            return;
        }
        let skip = selection_offset(sel.min(total - 1), total, visible, 0);
        for (row, index) in (skip..total).take(visible).enumerate() {
            let y = list_y.saturating_add(row as u16);
            hitmap.add_line(inner_x, y, inner_w, HitTarget::OverlayItem { index });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browse_filter_descend_parent_and_select_file() {
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("docs");
        std::fs::create_dir(&sub).unwrap();
        let report = sub.join("quarterly.pdf");
        std::fs::write(&report, b"%PDF-1.4 sample").unwrap();
        let notes = root.path().join("notes.txt");
        std::fs::write(&notes, b"hello").unwrap();

        let mut picker = FilePickerOverlay::new_in_dir(root.path().to_path_buf());
        assert_eq!(picker.entries.len(), 2);
        assert!(picker.entries[0].is_dir);
        assert_eq!(picker.entries[0].name, "docs");
        assert_eq!(picker.entries[1].name, "notes.txt");

        assert_eq!(picker.handle(&Action::Activate), OverlayOutcome::Handled);
        assert_eq!(picker.current_dir, sub);
        assert_eq!(picker.entries.len(), 1);
        assert_eq!(picker.entries[0].name, "quarterly.pdf");

        assert_eq!(picker.handle(&Action::Backspace), OverlayOutcome::Handled);
        assert_eq!(picker.current_dir, root.path());

        picker.handle(&Action::Input('n'));
        picker.handle(&Action::Input('o'));
        assert_eq!(picker.filtered_entries().len(), 1);
        assert_eq!(
            picker.handle(&Action::Activate),
            OverlayOutcome::CloseAndDispatch(Action::AttachComposeFile(notes))
        );
    }

    #[test]
    fn zoxide_parser_and_jump_mode() {
        let root = tempfile::tempdir().unwrap();
        let alpha = root.path().join("alpha");
        let beta = root.path().join("beta");
        std::fs::create_dir(&alpha).unwrap();
        std::fs::create_dir(&beta).unwrap();

        let fake_stdout = format!(
            "{}\n{}\n/nonexistent/path/that/cannot/exist\n",
            alpha.display(),
            beta.display()
        );
        let parsed = parse_zoxide_output(&fake_stdout);
        assert_eq!(parsed, vec![alpha.clone(), beta.clone()]);

        let mut picker = FilePickerOverlay::new_in_dir(root.path().to_path_buf());
        picker.enter_zoxide_with_dirs(parsed);
        assert_eq!(picker.mode, FilePickerMode::ZoxideJump);

        for ch in beta.to_string_lossy().chars() {
            picker.handle(&Action::Input(ch));
        }
        assert_eq!(picker.filtered_zoxide_dirs().len(), 1);
        assert_eq!(picker.handle(&Action::Activate), OverlayOutcome::Handled);
        assert_eq!(picker.mode, FilePickerMode::Browse);
        assert_eq!(picker.current_dir, beta);
    }
}
