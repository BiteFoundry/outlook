//! Local file path input overlay (`Ctrl+A` in Mail Compose or `[+ Attach]`),
//! backed by [`bitefoundry_tui_chrome::modals::path_input`].

use std::path::{Path, PathBuf};

use bitefoundry_tui_chrome::modals::{
    expand_path_against, render_path_input_modal, PathInputOutcome,
    PathInputState as ChromePathInputState,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{layout::Rect, Frame};

use crate::ui::{
    action::Action,
    app::UiState,
    hitmap::{HitMap, HitTarget},
    overlays::OverlayOutcome,
};

pub fn expand_path_with_home(input: &str, home: &Path) -> PathBuf {
    expand_path_against(input, home)
}

pub fn expand_path(input: &str) -> PathBuf {
    let home = dirs::home_dir()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    expand_path_against(input, &home)
}

#[derive(Debug, Clone)]
pub struct PathInputState {
    pub path: String,
    pub error: Option<String>,
    inner: ChromePathInputState,
}

impl Default for PathInputState {
    fn default() -> Self {
        Self::new()
    }
}

impl PathInputState {
    pub fn new() -> Self {
        let inner = ChromePathInputState::new("Attach File · Enter Attach · Esc Cancel")
            .with_caption_field(false)
            .with_hint("File will be attached to the current email draft");
        Self {
            path: String::new(),
            error: None,
            inner,
        }
    }

    fn sync_to_inner(&mut self) {
        self.inner.path = self.path.clone();
        self.inner.error = self.error.clone();
    }

    fn sync_from_inner(&mut self) {
        self.path = self.inner.path.clone();
        self.error = self.inner.error.clone();
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        self.sync_to_inner();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let outcome = match action {
            Action::Input(ch) => self.inner.handle_key(key(KeyCode::Char(*ch))),
            Action::Paste(text) => {
                self.inner.handle_paste(text);
                PathInputOutcome::Handled
            }
            Action::Backspace => self.inner.handle_key(key(KeyCode::Backspace)),
            Action::Activate | Action::OverlaySubmit => self.inner.handle_key(key(KeyCode::Enter)),
            Action::CloseOverlay => self.inner.handle_key(key(KeyCode::Esc)),
            Action::Quit | Action::QuitConfirm => return OverlayOutcome::NotHandled,
            _ => PathInputOutcome::Handled,
        };
        self.sync_from_inner();
        match outcome {
            PathInputOutcome::Submitted { path, .. } => {
                OverlayOutcome::CloseAndDispatch(Action::AttachComposeFile(path))
            }
            PathInputOutcome::Closed => OverlayOutcome::Close,
            PathInputOutcome::Handled => OverlayOutcome::Handled,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let mut inner = self.inner.clone();
        inner.path = self.path.clone();
        inner.error = self.error.clone();
        let rect = render_path_input_modal(frame.buffer_mut(), area, &inner, &ui.theme.styles);
        if !rect.is_empty() {
            hitmap.add(rect, HitTarget::OverlayBody);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_only_leading_tilde() {
        let home = PathBuf::from("/home/user");
        assert_eq!(expand_path_with_home("~", &home), home);
        assert_eq!(
            expand_path_with_home("~/a/b.png", &home),
            home.join("a/b.png")
        );
        assert_eq!(
            expand_path_with_home(r"~\a\b.png", &home),
            home.join(r"a\b.png")
        );
        assert_eq!(
            expand_path_with_home(" x/~/y ", &home),
            PathBuf::from("x/~/y")
        );
    }

    #[test]
    fn empty_or_missing_path_shows_error() {
        let mut state = PathInputState::new();
        assert!(matches!(
            state.handle(&Action::Activate),
            OverlayOutcome::Handled
        ));
        assert!(state.error.is_some());
    }
}
