//! Keyboard, mouse, and button handling for [`MailComposeOverlay`].

use crate::{
    models::ContactItem,
    ui::{
        action::Action,
        overlays::{OverlayKind, OverlayOutcome},
    },
};

use super::MailComposeOverlay;

impl MailComposeOverlay {
    pub fn handle(&mut self, action: &Action, contacts: &[ContactItem]) -> OverlayOutcome {
        let suggestions = self.matching_contacts(contacts);
        let suggestions_len = suggestions.len();
        let has_suggestions = self.field <= 2 && suggestions_len > 0;

        match action {
            Action::OverlaySubmit => self.submit(),
            Action::SaveDraft => OverlayOutcome::Dispatch(Action::SaveMailDraft),
            Action::OpenAttachPicker | Action::OpenFilePicker => {
                OverlayOutcome::Dispatch(Action::OpenOverlay(OverlayKind::FilePicker))
            }
            Action::OpenExternalEditor => OverlayOutcome::NotHandled,
            Action::PasteClipboard => OverlayOutcome::NotHandled,
            Action::ClearPendingImages => {
                self.body.clear_pending_images();
                OverlayOutcome::Handled
            }
            Action::Input(ch) => {
                self.error = None;
                self.suggestion_dismissed = false;
                if self.field == 4 {
                    self.body.insert_char(*ch);
                    return OverlayOutcome::Handled;
                }
                if self.field == 5 {
                    if *ch == ' ' {
                        return self.activate_button();
                    }
                    return OverlayOutcome::Handled;
                }
                if let Some(buf) = self.active_header_mut() {
                    buf.push(*ch);
                    self.suggestion_idx = 0;
                }
                OverlayOutcome::Handled
            }
            Action::Paste(text) => {
                self.error = None;
                if self.field == 4 {
                    self.body.insert_str(text);
                } else if let Some(buf) = self.active_header_mut() {
                    buf.push_str(&text.replace(['\r', '\n'], " "));
                    self.suggestion_dismissed = false;
                }
                OverlayOutcome::Handled
            }
            Action::Backspace => {
                self.error = None;
                if self.field == 4 {
                    self.body.backspace();
                } else if let Some(buf) = self.active_header_mut() {
                    buf.pop();
                    self.suggestion_idx = 0;
                    self.suggestion_dismissed = false;
                }
                OverlayOutcome::Handled
            }
            Action::DeleteWordBackward if self.field == 4 => {
                self.body.delete_word_backward();
                OverlayOutcome::Handled
            }
            Action::DeleteForward if self.field == 4 => {
                self.body.delete_forward();
                OverlayOutcome::Handled
            }
            Action::InsertNewline => {
                if self.field == 4 {
                    self.body.newline();
                    OverlayOutcome::Handled
                } else {
                    self.submit()
                }
            }
            Action::Tab => {
                if has_suggestions {
                    let idx = self.suggestion_idx.min(suggestions_len - 1);
                    let email = suggestions[idx].1.to_string();
                    self.apply_contact_suggestion(&email);
                } else {
                    self.field = (self.field + 1) % 6;
                    self.suggestion_idx = 0;
                    self.suggestion_dismissed = false;
                }
                OverlayOutcome::Handled
            }
            Action::PrevFocus => {
                self.field = (self.field + 5) % 6;
                self.suggestion_idx = 0;
                self.suggestion_dismissed = false;
                OverlayOutcome::Handled
            }
            Action::MouseScroll { delta, .. } => {
                if has_suggestions {
                    if *delta < 0 {
                        self.suggestion_idx =
                            (self.suggestion_idx + suggestions_len - 1) % suggestions_len;
                    } else if *delta > 0 {
                        self.suggestion_idx = (self.suggestion_idx + 1) % suggestions_len;
                    }
                } else if *delta < 0 {
                    self.body.scroll_up((-*delta) as usize);
                } else if *delta > 0 {
                    self.body.scroll_down(*delta as usize);
                }
                OverlayOutcome::Handled
            }
            Action::ScrollPageUp if self.field == 4 => {
                let step = (self.body.last_viewport_height / 2).max(4);
                for _ in 0..step {
                    self.body.move_up(false);
                }
                OverlayOutcome::Handled
            }
            Action::ScrollPageDown if self.field == 4 => {
                let step = (self.body.last_viewport_height / 2).max(4);
                for _ in 0..step {
                    self.body.move_down(false);
                }
                OverlayOutcome::Handled
            }
            Action::MoveDown | Action::CursorDown => {
                if has_suggestions {
                    self.suggestion_idx = (self.suggestion_idx + 1) % suggestions_len;
                } else if self.field == 4 {
                    self.body.move_down(false);
                } else {
                    self.field = (self.field + 1) % 6;
                }
                OverlayOutcome::Handled
            }
            Action::MoveUp | Action::CursorUp => {
                if has_suggestions {
                    self.suggestion_idx =
                        (self.suggestion_idx + suggestions_len - 1) % suggestions_len;
                } else if self.field == 4 {
                    self.body.move_up(false);
                } else {
                    self.field = (self.field + 5) % 6;
                }
                OverlayOutcome::Handled
            }
            Action::CursorLeft => {
                if self.field == 4 {
                    self.body.move_left(false);
                } else if self.field == 5 {
                    self.button_idx = (self.button_idx + 3) % 4;
                }
                OverlayOutcome::Handled
            }
            Action::CursorRight => {
                if self.field == 4 {
                    self.body.move_right(false);
                } else if self.field == 5 {
                    self.button_idx = (self.button_idx + 1) % 4;
                }
                OverlayOutcome::Handled
            }
            Action::CursorHome if self.field == 4 => {
                self.body.move_home(false);
                OverlayOutcome::Handled
            }
            Action::CursorEnd if self.field == 4 => {
                self.body.move_end(false);
                OverlayOutcome::Handled
            }
            Action::SelectAll if self.field == 4 => {
                self.body.select_all();
                OverlayOutcome::Handled
            }
            Action::Undo if self.field == 4 => {
                self.body.undo();
                OverlayOutcome::Handled
            }
            Action::Redo if self.field == 4 => {
                self.body.redo();
                OverlayOutcome::Handled
            }
            Action::Activate => {
                if has_suggestions {
                    let idx = self.suggestion_idx.min(suggestions_len - 1);
                    let email = suggestions[idx].1.to_string();
                    self.apply_contact_suggestion(&email);
                    return OverlayOutcome::Handled;
                }
                if self.field == 4 {
                    self.body.newline();
                    return OverlayOutcome::Handled;
                }
                if self.field == 5 {
                    return self.activate_button();
                }
                self.field = (self.field + 1) % 6;
                OverlayOutcome::Handled
            }
            Action::CloseOverlay => {
                if has_suggestions {
                    self.suggestion_dismissed = true;
                    return OverlayOutcome::Handled;
                }
                OverlayOutcome::CloseAndDispatch(Action::StashMailDraft(Box::new(self.clone())))
            }
            Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
            _ => OverlayOutcome::Handled,
        }
    }

    fn activate_button(&mut self) -> OverlayOutcome {
        match self.button_idx {
            0 => self.submit(),
            1 => OverlayOutcome::Dispatch(Action::OpenOverlay(OverlayKind::FilePicker)),
            2 => OverlayOutcome::Dispatch(Action::SaveMailDraft),
            _ => OverlayOutcome::CloseAndDispatch(Action::StashMailDraft(Box::new(self.clone()))),
        }
    }
}
