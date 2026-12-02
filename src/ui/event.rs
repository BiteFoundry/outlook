//! Terminal event (key / mouse) -> `Action` conversion.

use std::time::Instant;

use bitefoundry_tui_chrome::{
    is_actionable_key, normalize_ime_key, printable_text_char, WHICH_KEY_TIMEOUT,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};

use crate::ui::{
    action::Action,
    app::{Focus, UiState},
    hitmap::HitMap,
    keymap::Keymap,
};

/// Leader-aware key event resolver handling active `which-key` leader states
/// (including expiry, `Esc` cancel, and Korean 2-beolsik IME chord normalization)
/// before falling back to [`key_to_action_for_tab`].
pub fn resolve_key_with_leader(key: KeyEvent, ui: &mut UiState) -> Option<Action> {
    if !is_actionable_key(key) {
        return None;
    }

    // A committed mouse selection owns `Ctrl+C` / `y` (copy) and `Esc` (clear) until dismissed.
    if ui.drag_selection.has_selection() {
        let norm = normalize_ime_key(key);
        let browsing = ui.leader.is_none() && ui.overlays.is_empty() && !ui.accepts_text_input();
        let copy = Some(Action::CopySelection);
        match (norm.code, norm.modifiers) {
            (KeyCode::Char('c' | 'C'), m) if m.contains(KeyModifiers::CONTROL) => return copy,
            (KeyCode::Char('y'), KeyModifiers::NONE) if browsing => return copy,
            (KeyCode::Esc, _) => {
                ui.drag_selection.clear();
                return Some(Action::Noop);
            }
            _ => {}
        }
    }

    let now = Instant::now();
    if let Some(leader) = ui.leader {
        if leader.is_expired(now, WHICH_KEY_TIMEOUT)
            || !ui.overlays.is_empty()
            || ui.accepts_text_input()
        {
            ui.leader = None;
        } else {
            let norm = normalize_ime_key(key);
            if norm.code == KeyCode::Esc {
                return Some(Action::CancelLeader);
            }
            if matches!(norm.code, KeyCode::Char('c' | 'C'))
                && norm.modifiers.contains(KeyModifiers::CONTROL)
            {
                ui.leader = None;
                return Some(Action::Quit);
            }
            let has_ctrl_or_alt = norm
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            if !has_ctrl_or_alt {
                if let KeyCode::Char(ch) = norm.code {
                    return Some(Action::LeaderChord(ch));
                }
            }
            // Any non-chord key cancels the pending leader and falls through normally.
            ui.leader = None;
        }
    }

    key_to_action_for_tab(
        key,
        ui.focus(),
        ui.active_nav_tab,
        &ui.keymap,
        ui.accepts_text_input(),
    )
    .or_else(|| (key.code == KeyCode::BackTab).then_some(Action::PrevFocus))
}

/// Maps a crossterm `KeyEvent` to an `Action` respecting text input focus.
pub fn key_to_action(
    key: KeyEvent,
    focus: Focus,
    keymap: &Keymap,
    text_input: bool,
) -> Option<Action> {
    key_to_action_for_tab(key, focus, 0, keymap, text_input)
}

/// Tab-aware variant of `key_to_action`.
pub fn key_to_action_for_tab(
    key: KeyEvent,
    focus: Focus,
    active_nav_tab: usize,
    keymap: &Keymap,
    text_input: bool,
) -> Option<Action> {
    if !is_actionable_key(key) {
        return None;
    }

    if text_input {
        if let Some(action) = keymap.resolve_scoped(focus, key) {
            return Some(action);
        }
        if let Some(ch) = printable_text_char(key) {
            return Some(Action::Input(ch));
        }
        return keymap.resolve_for_tab(focus, active_nav_tab, key);
    }

    // Command / browse mode: normalize Korean 2-beolsik Hangul jamo to physical ASCII keys.
    let cmd_key = normalize_ime_key(key);

    if let Some(action) = keymap.resolve_for_tab(focus, active_nav_tab, cmd_key) {
        return Some(action);
    }

    if focus == Focus::Overlay {
        if let Some(ch) = printable_text_char(cmd_key) {
            return Some(Action::Input(ch));
        }
    }

    None
}

pub fn mouse_to_action(mouse: MouseEvent, _hitmap: &HitMap) -> Option<Action> {
    use ratatui::crossterm::event::{MouseButton, MouseEventKind};

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if mouse.modifiers.contains(KeyModifiers::ALT) {
                Some(Action::AltClick {
                    column: mouse.column,
                    row: mouse.row,
                })
            } else {
                Some(Action::Click {
                    column: mouse.column,
                    row: mouse.row,
                })
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => Some(Action::MouseDrag {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Up(MouseButton::Left) => Some(Action::MouseUp {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Moved => Some(Action::MouseMove {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Down(MouseButton::Right) => Some(Action::OpenContextMenuAt {
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::ScrollUp => Some(Action::MouseScroll {
            delta: -3,
            column: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::ScrollDown => Some(Action::MouseScroll {
            delta: 3,
            column: mouse.column,
            row: mouse.row,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};

    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn repeat_keys_fire_actions_and_release_keys_are_ignored() {
        let keymap = Keymap::default_outlook();
        let repeat_down =
            KeyEvent::new_with_kind(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(
            key_to_action(repeat_down, Focus::List, &keymap, false),
            Some(Action::MoveDown)
        );
        let release_down = KeyEvent::new_with_kind(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert_eq!(
            key_to_action(release_down, Focus::List, &keymap, false),
            None
        );
        let repeat_char =
            KeyEvent::new_with_kind(KeyCode::Char('a'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(
            key_to_action(repeat_char, Focus::Overlay, &keymap, true),
            Some(Action::Input('a'))
        );
    }

    #[test]
    fn altgr_symbols_and_korean_ime_behave_correctly_in_text_vs_command_modes() {
        let keymap = Keymap::default_outlook();
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;

        // Windows European AltGr symbols enter text inputs.
        for ch in ['@', '€', '{', '}', '[', ']', '\\'] {
            assert_eq!(
                key_to_action(
                    press(KeyCode::Char(ch), altgr),
                    Focus::Overlay,
                    &keymap,
                    true
                ),
                Some(Action::Input(ch))
            );
        }

        // Korean 2-beolsik IME normalizes in command mode...
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('ㄱ'), KeyModifiers::NONE),
                Focus::List,
                &keymap,
                false,
            ),
            Some(Action::MailReply { reply_all: false })
        );
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('ㅓ'), KeyModifiers::NONE),
                Focus::List,
                &keymap,
                false,
            ),
            Some(Action::MoveDown)
        );
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('ㅂ'), KeyModifiers::NONE),
                Focus::Overlay,
                &keymap,
                false,
            ),
            Some(Action::Input('q'))
        );

        // ...but NEVER mutates characters during text typing!
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('ㄱ'), KeyModifiers::NONE),
                Focus::Overlay,
                &keymap,
                true,
            ),
            Some(Action::Input('ㄱ'))
        );
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('한'), KeyModifiers::NONE),
                Focus::Overlay,
                &keymap,
                true,
            ),
            Some(Action::Input('한'))
        );
    }

    #[test]
    fn overlay_text_input_beats_browse_hotkeys() {
        let keymap = Keymap::default_outlook();
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('c'), KeyModifiers::NONE),
                Focus::Overlay,
                &keymap,
                true,
            ),
            Some(Action::Input('c'))
        );
        assert_eq!(
            key_to_action(
                press(KeyCode::Enter, KeyModifiers::ALT),
                Focus::Overlay,
                &keymap,
                true,
            ),
            Some(Action::OverlaySubmit)
        );
    }

    #[test]
    fn list_focus_maps_triage_and_tab_keys() {
        let keymap = Keymap::default_outlook();
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('r'), KeyModifiers::NONE),
                Focus::List,
                &keymap,
                false,
            ),
            Some(Action::MailReply { reply_all: false })
        );
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('q'), KeyModifiers::NONE),
                Focus::List,
                &keymap,
                false,
            ),
            None
        );
        assert_eq!(
            key_to_action(
                press(KeyCode::Char('q'), KeyModifiers::CONTROL),
                Focus::List,
                &keymap,
                false,
            ),
            Some(Action::QuitConfirm)
        );
    }

    #[test]
    fn mouse_to_action_distinguishes_plain_click_and_alt_click() {
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};

        let hitmap = HitMap::default();
        let plain = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            mouse_to_action(plain, &hitmap),
            Some(Action::Click { column: 10, row: 4 })
        );
        let alt = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: 4,
            modifiers: KeyModifiers::ALT,
        };
        assert_eq!(
            mouse_to_action(alt, &hitmap),
            Some(Action::AltClick { column: 10, row: 4 })
        );
    }
}
