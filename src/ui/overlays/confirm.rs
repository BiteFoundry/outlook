//! Intentional-friction confirmation dialog powered by `bitefoundry_tui_chrome`.
//!
//! - [`ConfirmFriction::Standard`] accepts `Enter` / `y` / `Y` for safe local confirmations
//!   (such as stashing an unsent draft and quitting).
//! - [`ConfirmFriction::DestructiveUppercaseY`] requires uppercase `'Y'` (`Shift+Y` or Korean
//!   `Shift+ㅛ`) ONLY for irreversible remote actions (such as permanently deleting mail from
//!   Trash, deleting a calendar event, or deleting a To Do task); `Enter` and lowercase `'y'`
//!   are safely ignored.

use bitefoundry_tui_chrome::{render_confirm_modal, ConfirmFriction, ConfirmOutcome, ConfirmSpec};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
    Frame,
};

use crate::ui::{
    action::Action,
    app::UiState,
    hitmap::{ButtonId, HitMap, HitTarget},
    overlays::OverlayOutcome,
};

#[derive(Debug, Clone)]
pub struct ConfirmDialog {
    pub spec: ConfirmSpec,
    pub on_confirm: Option<Action>,
}

impl ConfirmDialog {
    /// Creates a [`ConfirmFriction::Standard`] confirmation dialog for safe local actions.
    pub fn new(message: impl Into<String>, on_confirm: Option<Action>) -> Self {
        Self {
            spec: ConfirmSpec::standard("Confirm", message),
            on_confirm,
        }
    }

    /// Creates a confirmation dialog directly from a [`ConfirmSpec`].
    pub fn from_spec(spec: ConfirmSpec, on_confirm: Option<Action>) -> Self {
        Self { spec, on_confirm }
    }

    /// Creates a [`ConfirmFriction::DestructiveUppercaseY`] confirmation dialog with
    /// structured blast-radius rows for irreversible remote mutations.
    pub fn destructive(
        title: impl Into<String>,
        summary: impl Into<String>,
        blast_radius: Vec<(String, String)>,
        on_confirm: Option<Action>,
    ) -> Self {
        let mut spec = ConfirmSpec::destructive(title, summary);
        for (k, v) in blast_radius {
            spec = spec.with_blast_radius(k, v);
        }
        Self { spec, on_confirm }
    }

    /// Evaluates a raw [`KeyEvent`] directly through [`ConfirmSpec::handle_key`], honoring
    /// Korean 2-beolsik IME normalization and [`ConfirmFriction::DestructiveUppercaseY`].
    pub fn handle_key(&mut self, key: KeyEvent) -> OverlayOutcome {
        match self.spec.handle_key(key) {
            ConfirmOutcome::Confirmed => {
                let action = self.on_confirm.clone().unwrap_or(Action::Noop);
                OverlayOutcome::CloseAndDispatch(action)
            }
            ConfirmOutcome::Cancelled => OverlayOutcome::Close,
            ConfirmOutcome::Ignored => OverlayOutcome::Handled,
        }
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        match action {
            Action::Activate => self.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::Input(ch) => {
                let mods = if ch.is_ascii_uppercase() {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                };
                self.handle_key(KeyEvent::new(KeyCode::Char(*ch), mods))
            }
            Action::CloseOverlay => {
                self.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            }
            Action::Quit => OverlayOutcome::NotHandled,
            Action::QuitConfirm => {
                if matches!(self.on_confirm, Some(Action::Quit)) {
                    OverlayOutcome::Handled
                } else {
                    OverlayOutcome::NotHandled
                }
            }
            _ => OverlayOutcome::Handled,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let rect = render_confirm_modal(frame.buffer_mut(), area, &self.spec, &ui.theme.styles);
        if rect.is_empty() {
            return;
        }
        hitmap.add(rect, HitTarget::OverlayBody);

        if rect.height < 4 || rect.width < 8 {
            return;
        }
        let footer_y = rect.bottom().saturating_sub(2);
        let content_x = rect.x.saturating_add(2);
        let content_w = rect.width.saturating_sub(4);

        let ok_w = match self.spec.friction {
            ConfirmFriction::DestructiveUppercaseY => "[Shift+Y] Confirm".len() as u16,
            ConfirmFriction::Standard => "[Enter/y] Confirm".len() as u16,
        };
        let cancel_w = "[Esc/n] Cancel".len() as u16;
        let gap = 3u16;

        if content_w >= ok_w {
            hitmap.add_line(
                content_x,
                footer_y,
                ok_w.min(content_w),
                HitTarget::Button(ButtonId::ConfirmOk),
            );
        }
        let cancel_x = content_x.saturating_add(ok_w).saturating_add(gap);
        let content_right = content_x.saturating_add(content_w);
        if cancel_x < content_right {
            let avail = content_right.saturating_sub(cancel_x);
            hitmap.add_line(
                cancel_x,
                footer_y,
                cancel_w.min(avail),
                HitTarget::Button(ButtonId::ConfirmCancel),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn confirm_dispatches_and_cancel_closes() {
        let mut dialog = ConfirmDialog::new("Stash draft and quit?", Some(Action::Quit));
        assert_eq!(dialog.spec.friction, ConfirmFriction::Standard);
        assert!(matches!(
            dialog.handle(&Action::Activate),
            OverlayOutcome::CloseAndDispatch(Action::Quit)
        ));
        assert!(matches!(
            dialog.handle(&Action::Input('y')),
            OverlayOutcome::CloseAndDispatch(Action::Quit)
        ));
        assert!(matches!(
            dialog.handle(&Action::CloseOverlay),
            OverlayOutcome::Close
        ));
        assert!(matches!(
            dialog.handle(&Action::Input('n')),
            OverlayOutcome::Close
        ));
    }

    #[test]
    fn destructive_confirm_rejects_enter_and_lowercase_y_and_accepts_shift_y_and_korean_shift_yo() {
        let mut dialog = ConfirmDialog::destructive(
            "Delete Mail Permanently",
            "Permanently delete this message from Trash. This cannot be undone.",
            vec![
                ("Folder".to_string(), "Trash".to_string()),
                ("Subject".to_string(), "Q4 Release Sign-Off".to_string()),
                (
                    "Action".to_string(),
                    "Delete message permanently".to_string(),
                ),
            ],
            Some(Action::ConfirmDeleteMail),
        );
        assert_eq!(dialog.spec.friction, ConfirmFriction::DestructiveUppercaseY);

        // Muscle-memory Enter, lowercase 'y', and unshifted Korean 'ㅛ' MUST be ignored!
        assert_eq!(dialog.handle(&Action::Activate), OverlayOutcome::Handled);
        assert_eq!(dialog.handle(&Action::Input('y')), OverlayOutcome::Handled);
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            OverlayOutcome::Handled
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            OverlayOutcome::Handled
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::NONE)),
            OverlayOutcome::Handled
        );

        // Shift+Y and Korean Shift+ㅛ confirm!
        assert_eq!(
            dialog.handle(&Action::Input('Y')),
            OverlayOutcome::CloseAndDispatch(Action::ConfirmDeleteMail)
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT)),
            OverlayOutcome::CloseAndDispatch(Action::ConfirmDeleteMail)
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::SHIFT)),
            OverlayOutcome::CloseAndDispatch(Action::ConfirmDeleteMail)
        );

        // Esc / n cancel
        assert_eq!(dialog.handle(&Action::CloseOverlay), OverlayOutcome::Close);
        assert_eq!(dialog.handle(&Action::Input('n')), OverlayOutcome::Close);
    }

    #[test]
    fn renders_in_test_backend() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let ui = UiState::new();
        let dialog = ConfirmDialog::new("Delete?", None);
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| dialog.draw(frame, frame.area(), &ui, &mut hitmap))
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("[Enter/y] Confirm"), "text:\n{text}");
        assert!(text.contains("[Esc/n] Cancel"), "text:\n{text}");
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::ConfirmOk))
            .is_some());
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
            .is_some());

        let dest = ConfirmDialog::destructive(
            "Delete Calendar Event",
            "Permanently delete this calendar event.",
            vec![
                ("Event".to_string(), "Go/No-Go Review".to_string()),
                ("Action".to_string(), "Delete event permanently".to_string()),
            ],
            Some(Action::ConfirmDeleteCalendarEvent),
        );
        let mut hitmap2 = HitMap::new();
        terminal
            .draw(|frame| dest.draw(frame, frame.area(), &ui, &mut hitmap2))
            .unwrap();
        let dest_text = buffer_text(&terminal);
        assert!(
            dest_text.contains("Delete Calendar Event"),
            "text:\n{dest_text}"
        );
        assert!(dest_text.contains("Go/No-Go Review"), "text:\n{dest_text}");
        assert!(
            dest_text.contains("[Shift+Y] Confirm"),
            "text:\n{dest_text}"
        );
        assert!(dest_text.contains("[Esc/n] Cancel"), "text:\n{dest_text}");
        assert!(hitmap2
            .region_of(HitTarget::Button(ButtonId::ConfirmOk))
            .is_some());
        assert!(hitmap2
            .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
            .is_some());
    }
}
