//! Data-driven keymap for Microsoft Outlook TUI.
//!
//! Focus-specific bindings take precedence over global bindings.

use bitefoundry_tui_chrome::is_actionable_key;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    models::EventRsvpAction,
    ui::{action::Action, app::Focus, nav_pane::TAB_TASKS, overlays::OverlayKind},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl Key {
    pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }
}

#[derive(Debug, Clone)]
pub struct Binding {
    pub focus: Option<Focus>,
    pub key: Key,
    pub action: Action,
}

#[derive(Debug, Clone, Default)]
pub struct Keymap {
    bindings: Vec<Binding>,
}

impl Keymap {
    pub fn default_outlook() -> Self {
        let mut map = Keymap::default();
        map.bind_overlay_keys();
        map.bind_browse_keys();
        map.bind_mail_triage_keys();
        map.bind_nav_and_reader_keys();
        map.bind_global_keys();
        map
    }

    fn bind_overlay_keys(&mut self) {
        use KeyCode::*;
        use KeyModifiers as M;

        // --- Overlay (highest priority) ---
        self.bind(Some(Focus::Overlay), Esc, M::NONE, Action::CloseOverlay);
        self.bind(Some(Focus::Overlay), Up, M::NONE, Action::MoveUp);
        self.bind(Some(Focus::Overlay), Down, M::NONE, Action::MoveDown);
        self.bind(Some(Focus::Overlay), Left, M::NONE, Action::CursorLeft);
        self.bind(Some(Focus::Overlay), Right, M::NONE, Action::CursorRight);
        self.bind(Some(Focus::Overlay), Home, M::NONE, Action::CursorHome);
        self.bind(Some(Focus::Overlay), End, M::NONE, Action::CursorEnd);
        self.bind(Some(Focus::Overlay), Tab, M::NONE, Action::Tab);
        self.bind(Some(Focus::Overlay), BackTab, M::SHIFT, Action::PrevFocus);
        self.bind(Some(Focus::Overlay), Enter, M::NONE, Action::Activate);
        self.bind(
            Some(Focus::Overlay),
            Enter,
            M::CONTROL,
            Action::OverlaySubmit,
        );
        self.bind(Some(Focus::Overlay), Enter, M::ALT, Action::OverlaySubmit);
        self.bind(Some(Focus::Overlay), Enter, M::SHIFT, Action::InsertNewline);
        self.bind(
            Some(Focus::Overlay),
            Char('j'),
            M::CONTROL,
            Action::InsertNewline,
        );
        self.bind(
            Some(Focus::Overlay),
            Char('s'),
            M::CONTROL,
            Action::SaveDraft,
        );
        self.bind(
            Some(Focus::Overlay),
            Char('a'),
            M::CONTROL,
            Action::OpenAttachPicker,
        );
        self.bind(
            Some(Focus::Overlay),
            Char('f'),
            M::CONTROL,
            Action::OpenFilePicker,
        );
        self.bind(
            Some(Focus::Overlay),
            Char('e'),
            M::CONTROL,
            Action::OpenExternalEditor,
        );
        self.bind(
            Some(Focus::Overlay),
            Char('v'),
            M::CONTROL,
            Action::PasteClipboard,
        );
        self.bind(Some(Focus::Overlay), Char('z'), M::CONTROL, Action::Undo);
        self.bind(Some(Focus::Overlay), Char('y'), M::CONTROL, Action::Redo);
        self.bind(
            Some(Focus::Overlay),
            Char('w'),
            M::CONTROL,
            Action::DeleteWordBackward,
        );
        self.bind(Some(Focus::Overlay), Backspace, M::NONE, Action::Backspace);
        self.bind(Some(Focus::Overlay), Delete, M::NONE, Action::DeleteForward);
        self.bind(
            Some(Focus::Overlay),
            Char('X'),
            M::CONTROL | M::SHIFT,
            Action::ClearPendingImages,
        );
    }

    fn bind_browse_keys(&mut self) {
        use KeyCode::*;
        use KeyModifiers as M;

        // --- Browse modes (Nav / List / Reader) ---
        for focus in [Focus::Nav, Focus::List, Focus::Reader] {
            self.bind(Some(focus), Char('1'), M::NONE, Action::SelectNavTab(0));
            self.bind(Some(focus), Char('2'), M::NONE, Action::SelectNavTab(1));
            self.bind(Some(focus), Char('3'), M::NONE, Action::SelectNavTab(2));
            self.bind(
                Some(focus),
                Char(','),
                M::NONE,
                Action::OpenOverlay(OverlayKind::Settings),
            );
            self.bind(
                Some(focus),
                Char('T'),
                M::SHIFT,
                Action::OpenOverlay(OverlayKind::ThemePicker),
            );
            // Single-key pane zoom (S2.1)
            self.bind(Some(focus), Char('z'), M::NONE, Action::ToggleZoom);
            self.bind(Some(focus), Char('Z'), M::NONE, Action::ToggleZoom);
            // which-key leader chords (S2.4): g (Go) and y (Yank), plus G (bottom)
            self.bind(Some(focus), Char('g'), M::NONE, Action::BeginLeader('g'));
            self.bind(Some(focus), Char('G'), M::NONE, Action::ScrollBottom);
            self.bind(Some(focus), Char('y'), M::NONE, Action::BeginLeader('y'));
        }

        // List-focus preview scroll (S2.2): scroll right-hand reader/detail without leaving Nav/List
        for focus in [Focus::Nav, Focus::List] {
            self.bind(Some(focus), Char('J'), M::NONE, Action::PreviewScrollDown);
            self.bind(Some(focus), Char('K'), M::NONE, Action::PreviewScrollUp);
            self.bind(
                Some(focus),
                Char('d'),
                M::CONTROL,
                Action::PreviewScrollHalfPageDown,
            );
            self.bind(
                Some(focus),
                Char('u'),
                M::CONTROL,
                Action::PreviewScrollHalfPageUp,
            );
        }
    }

    fn bind_mail_triage_keys(&mut self) {
        use KeyCode::*;
        use KeyModifiers as M;

        // Mail & shared triage bindings in List & Reader
        for focus in [Focus::List, Focus::Reader] {
            self.bind(Some(focus), Char(' '), M::NONE, Action::SpaceAction);
            self.bind(Some(focus), Char('c'), M::NONE, Action::OpenMailCompose);
            self.bind(
                Some(focus),
                Char('C'),
                M::SHIFT,
                Action::StartNewMailCompose,
            );
            self.bind(
                Some(focus),
                Char('r'),
                M::NONE,
                Action::MailReply { reply_all: false },
            );
            self.bind(
                Some(focus),
                Char('R'),
                M::SHIFT,
                Action::MailReply { reply_all: true },
            );
            self.bind(Some(focus), Char('f'), M::NONE, Action::MailForward);
            self.bind(Some(focus), Char('e'), M::NONE, Action::MailArchive);
            self.bind(Some(focus), Delete, M::NONE, Action::DeleteItem);
            self.bind(Some(focus), Char('#'), M::NONE, Action::DeleteItem);
            self.bind(Some(focus), Char('#'), M::SHIFT, Action::DeleteItem);
            self.bind(Some(focus), Char('u'), M::NONE, Action::MailToggleRead);
            self.bind(Some(focus), Char('L'), M::SHIFT, Action::OpenLinkExtractor);
            self.bind(Some(focus), Char('h'), M::NONE, Action::ToggleShowLinkUrls);
            self.bind(Some(focus), Char('H'), M::SHIFT, Action::OpenHtmlPreview);
            self.bind(Some(focus), Char('s'), M::NONE, Action::MailToggleFlag);
            self.bind(Some(focus), Char('m'), M::NONE, Action::OpenFolderPicker);
            self.bind(
                Some(focus),
                Char('d'),
                M::NONE,
                Action::DownloadLatestAttachment,
            );
            self.bind(
                Some(focus),
                Char('A'),
                M::SHIFT,
                Action::OpenOverlay(OverlayKind::Attachments),
            );
            self.bind(Some(focus), Char('t'), M::NONE, Action::ToggleGroupThreads);
            self.bind(Some(focus), Char('F'), M::SHIFT, Action::ToggleFocusedOnly);
            self.bind(Some(focus), Char('U'), M::SHIFT, Action::ToggleUnreadFilter);
            self.bind(Some(focus), Char('o'), M::NONE, Action::OpenActiveLink);
            self.bind(
                Some(focus),
                Char('a'),
                M::NONE,
                Action::CalendarRsvp(EventRsvpAction::Accept),
            );
            self.bind(
                Some(focus),
                Char('M'),
                M::SHIFT,
                Action::CalendarRsvp(EventRsvpAction::TentativelyAccept),
            );
            self.bind(
                Some(focus),
                Char('x'),
                M::NONE,
                Action::CalendarRsvp(EventRsvpAction::Decline),
            );
            self.bind(Some(focus), Char('n'), M::NONE, Action::ContextNew);
        }
    }

    fn bind_nav_and_reader_keys(&mut self) {
        use KeyCode::*;
        use KeyModifiers as M;

        // Nav also allows 'n' for New List / New Event, 'c' for Compose
        self.bind(Some(Focus::Nav), Char('n'), M::NONE, Action::ContextNew);
        self.bind(
            Some(Focus::Nav),
            Char('c'),
            M::NONE,
            Action::OpenMailCompose,
        );
        self.bind(
            Some(Focus::Nav),
            Char('C'),
            M::SHIFT,
            Action::StartNewMailCompose,
        );
        // Folder tree: ←/h collapse (or jump to parent), →/l expand (or open), Space toggles
        self.bind(
            Some(Focus::Nav),
            Char('l'),
            M::NONE,
            Action::NavExpandFolder,
        );
        self.bind(Some(Focus::Nav), Right, M::NONE, Action::NavExpandFolder);
        self.bind(
            Some(Focus::Nav),
            Char('h'),
            M::NONE,
            Action::NavCollapseFolder,
        );
        self.bind(Some(Focus::Nav), Left, M::NONE, Action::NavCollapseFolder);
        self.bind(
            Some(Focus::Nav),
            Char(' '),
            M::NONE,
            Action::NavToggleFolder,
        );

        // Reader: expand / collapse older thread messages and quoted history
        self.bind(
            Some(Focus::Reader),
            Char('E'),
            M::SHIFT,
            Action::ToggleThreadMessages,
        );
        self.bind(
            Some(Focus::Reader),
            Char('q'),
            M::NONE,
            Action::ToggleQuotedHistory,
        );
    }

    fn bind_global_keys(&mut self) {
        use KeyCode::*;
        use KeyModifiers as M;

        let any = None;

        // --- Global shortcuts ---
        self.bind(any, Char('c'), M::CONTROL, Action::Quit);
        self.bind(any, Char('q'), M::CONTROL, Action::QuitConfirm);
        self.bind(any, Esc, M::NONE, Action::CloseOverlay);
        self.bind(any, Tab, M::NONE, Action::NextFocus);
        self.bind(any, BackTab, M::SHIFT, Action::PrevFocus);
        self.bind(any, Enter, M::NONE, Action::Activate);
        self.bind(any, Char('k'), M::NONE, Action::MoveUp);
        self.bind(any, Char('j'), M::NONE, Action::MoveDown);
        self.bind(any, Up, M::NONE, Action::MoveUp);
        self.bind(any, Down, M::NONE, Action::MoveDown);
        self.bind(any, Home, M::NONE, Action::ScrollTop);
        self.bind(any, End, M::NONE, Action::ScrollBottom);
        self.bind(any, PageUp, M::NONE, Action::ScrollPageUp);
        self.bind(any, PageDown, M::NONE, Action::ScrollPageDown);
        self.bind(any, Char('d'), M::CONTROL, Action::ToggleDensity);
        self.bind(any, Char('r'), M::CONTROL, Action::RefreshAll);
        self.bind(any, F(5), M::NONE, Action::RefreshAll);
        self.bind(any, Char('v'), M::NONE, Action::OpenImagePreview);
        self.bind(any, Char('v'), M::ALT, Action::OpenImagePreview);

        // Tabs global (`Alt+1..3` and `Ctrl+1..3`)
        self.bind(any, Char('1'), M::ALT, Action::SelectNavTab(0));
        self.bind(any, Char('2'), M::ALT, Action::SelectNavTab(1));
        self.bind(any, Char('3'), M::ALT, Action::SelectNavTab(2));
        self.bind(any, Char('1'), M::CONTROL, Action::SelectNavTab(0));
        self.bind(any, Char('2'), M::CONTROL, Action::SelectNavTab(1));
        self.bind(any, Char('3'), M::CONTROL, Action::SelectNavTab(2));

        // Overlays & View toggles
        self.bind(
            any,
            Char('?'),
            M::NONE,
            Action::OpenOverlay(OverlayKind::Help),
        );
        self.bind(any, Char('/'), M::NONE, Action::OpenSearch);
        self.bind(any, Char('f'), M::CONTROL, Action::OpenSearch);
        self.bind(
            any,
            Char('k'),
            M::CONTROL,
            Action::OpenOverlay(OverlayKind::CommandPalette),
        );
        self.bind(
            any,
            Char(','),
            M::CONTROL,
            Action::OpenOverlay(OverlayKind::Settings),
        );
        self.bind(
            any,
            Char('t'),
            M::CONTROL,
            Action::OpenOverlay(OverlayKind::ThemePicker),
        );
        self.bind(any, Char('b'), M::CONTROL, Action::ToggleNavRail);
        self.bind(any, Char('m'), M::ALT, Action::ToggleMouseCapture);
    }

    pub fn bind(
        &mut self,
        focus: Option<Focus>,
        code: KeyCode,
        modifiers: KeyModifiers,
        action: Action,
    ) {
        self.bindings.push(Binding {
            focus,
            key: Key::new(code, modifiers),
            action,
        });
    }

    pub fn resolve(&self, focus: Focus, key: KeyEvent) -> Option<Action> {
        self.resolve_with(focus, key, true)
    }

    pub fn resolve_for_tab(
        &self,
        focus: Focus,
        active_nav_tab: usize,
        key: KeyEvent,
    ) -> Option<Action> {
        if active_nav_tab == TAB_TASKS
            && focus != Focus::Overlay
            && is_actionable_key(key)
            && key_matches(Key::new(KeyCode::Char('N'), KeyModifiers::SHIFT), key)
        {
            return Some(Action::OpenNewTodoList);
        }
        if is_actionable_key(key)
            && matches!(focus, Focus::List | Focus::Reader)
            && active_nav_tab != 0
            && key.code == KeyCode::Char('u')
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Some(Action::OpenLinkExtractor);
        }
        self.resolve_with(focus, key, true)
    }

    pub fn resolve_scoped(&self, focus: Focus, key: KeyEvent) -> Option<Action> {
        self.resolve_with(focus, key, false)
    }

    fn resolve_with(&self, focus: Focus, key: KeyEvent, include_global: bool) -> Option<Action> {
        if !is_actionable_key(key) {
            return None;
        }
        self.bindings
            .iter()
            .find(|binding| {
                (binding.focus == Some(focus) || (include_global && binding.focus.is_none()))
                    && key_matches(binding.key, key)
            })
            .map(|binding| binding.action.clone())
    }
}

fn key_matches(expected: Key, actual: KeyEvent) -> bool {
    match expected.code {
        KeyCode::Char(exp_ch) => {
            let KeyCode::Char(act_ch) = actual.code else {
                return false;
            };
            let mod_ok = actual.modifiers.contains(KeyModifiers::CONTROL)
                == expected.modifiers.contains(KeyModifiers::CONTROL)
                && actual.modifiers.contains(KeyModifiers::ALT)
                    == expected.modifiers.contains(KeyModifiers::ALT);
            if !mod_ok {
                return false;
            }
            if expected
                .modifiers
                .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
            {
                actual.modifiers.contains(KeyModifiers::SHIFT)
                    && act_ch.eq_ignore_ascii_case(&exp_ch)
            } else {
                act_ch == exp_ch
            }
        }
        _ => expected.code == actual.code && actual.modifiers == expected.modifiers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn settings_theme_and_new_list_shortcuts_respect_browse_scope() {
        use crate::ui::{event::key_to_action_for_tab, nav_pane::TAB_MAIL};

        let map = Keymap::default_outlook();
        let settings = key(KeyCode::Char(','), KeyModifiers::NONE);
        let theme = key(KeyCode::Char('T'), KeyModifiers::SHIFT);
        let new_list = key(KeyCode::Char('N'), KeyModifiers::SHIFT);
        for focus in [Focus::Nav, Focus::List, Focus::Reader] {
            for mods in [KeyModifiers::NONE, KeyModifiers::CONTROL] {
                assert_eq!(
                    map.resolve(focus, key(KeyCode::Char(','), mods)),
                    Some(Action::OpenOverlay(OverlayKind::Settings))
                );
            }
            assert_eq!(
                map.resolve(focus, theme),
                Some(Action::OpenOverlay(OverlayKind::ThemePicker))
            );
            assert_eq!(
                map.resolve_for_tab(focus, TAB_TASKS, new_list),
                Some(Action::OpenNewTodoList)
            );
            assert_eq!(map.resolve_for_tab(focus, TAB_MAIL, new_list), None);
        }
        for (event, ch) in [(settings, ','), (theme, 'T'), (new_list, 'N')] {
            assert_eq!(
                key_to_action_for_tab(event, Focus::Overlay, TAB_TASKS, &map, true),
                Some(Action::Input(ch))
            );
        }
    }

    #[test]
    fn rsvp_and_density_shortcuts_match_content_hints() {
        let map = Keymap::default_outlook();
        for focus in [Focus::List, Focus::Reader] {
            assert_eq!(
                map.resolve(focus, key(KeyCode::Char('M'), KeyModifiers::SHIFT)),
                Some(Action::CalendarRsvp(EventRsvpAction::TentativelyAccept))
            );
        }
        let ctrl_d = key(KeyCode::Char('d'), KeyModifiers::CONTROL);
        for focus in [Focus::Nav, Focus::List] {
            assert_eq!(
                map.resolve(focus, ctrl_d),
                Some(Action::PreviewScrollHalfPageDown)
            );
        }
        assert_eq!(
            map.resolve(Focus::Reader, ctrl_d),
            Some(Action::ToggleDensity)
        );
    }

    #[test]
    fn outlook_mail_triage_and_tab_shortcuts_map_correctly() {
        let map = Keymap::default_outlook();
        for focus in [Focus::Nav, Focus::List, Focus::Reader] {
            assert_eq!(
                map.resolve(focus, key(KeyCode::Char('1'), KeyModifiers::NONE)),
                Some(Action::SelectNavTab(0))
            );
            assert_eq!(
                map.resolve(focus, key(KeyCode::Char('2'), KeyModifiers::NONE)),
                Some(Action::SelectNavTab(1))
            );
            assert_eq!(
                map.resolve(focus, key(KeyCode::Char('3'), KeyModifiers::NONE)),
                Some(Action::SelectNavTab(2))
            );
        }

        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('c'), KeyModifiers::NONE)),
            Some(Action::OpenMailCompose)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('r'), KeyModifiers::NONE)),
            Some(Action::MailReply { reply_all: false })
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('R'), KeyModifiers::SHIFT)),
            Some(Action::MailReply { reply_all: true })
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('e'), KeyModifiers::NONE)),
            Some(Action::MailArchive)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('u'), KeyModifiers::NONE)),
            Some(Action::MailToggleRead)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('s'), KeyModifiers::NONE)),
            Some(Action::MailToggleFlag)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('g'), KeyModifiers::NONE)),
            Some(Action::BeginLeader('g'))
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('y'), KeyModifiers::NONE)),
            Some(Action::BeginLeader('y'))
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('m'), KeyModifiers::NONE)),
            Some(Action::OpenFolderPicker)
        );
        assert_eq!(
            map.resolve(Focus::Reader, key(KeyCode::Char('z'), KeyModifiers::NONE)),
            Some(Action::ToggleZoom)
        );
        assert_eq!(
            map.resolve(Focus::Reader, key(KeyCode::Char('q'), KeyModifiers::NONE)),
            Some(Action::ToggleQuotedHistory)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('J'), KeyModifiers::SHIFT)),
            Some(Action::PreviewScrollDown)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('K'), KeyModifiers::SHIFT)),
            Some(Action::PreviewScrollUp)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Some(Action::PreviewScrollHalfPageDown)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            Some(Action::PreviewScrollHalfPageUp)
        );
        assert_eq!(
            map.resolve(Focus::Overlay, key(KeyCode::Enter, KeyModifiers::ALT)),
            Some(Action::OverlaySubmit)
        );
        assert_eq!(
            map.resolve(Focus::Overlay, key(KeyCode::Enter, KeyModifiers::CONTROL)),
            Some(Action::OverlaySubmit)
        );
        assert_eq!(
            map.resolve(Focus::Reader, key(KeyCode::Char('u'), KeyModifiers::NONE)),
            Some(Action::MailToggleRead)
        );
        for focus in [Focus::List, Focus::Reader] {
            assert_eq!(
                map.resolve(focus, key(KeyCode::Char('L'), KeyModifiers::SHIFT)),
                Some(Action::OpenLinkExtractor)
            );
        }
        assert_eq!(
            map.resolve_for_tab(Focus::List, 1, key(KeyCode::Char('u'), KeyModifiers::NONE)),
            Some(Action::OpenLinkExtractor)
        );
        assert_eq!(
            map.resolve(Focus::Reader, key(KeyCode::Char('h'), KeyModifiers::NONE)),
            Some(Action::ToggleShowLinkUrls)
        );
        assert_eq!(
            map.resolve(Focus::Reader, key(KeyCode::Char('H'), KeyModifiers::SHIFT)),
            Some(Action::OpenHtmlPreview)
        );
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('H'), KeyModifiers::SHIFT)),
            Some(Action::OpenHtmlPreview)
        );
        assert_eq!(
            map.resolve(
                Focus::Overlay,
                key(KeyCode::Char('f'), KeyModifiers::CONTROL)
            ),
            Some(Action::OpenFilePicker)
        );
    }

    #[test]
    fn folder_tree_and_thread_toggle_keys_map_correctly() {
        let map = Keymap::default_outlook();
        for (code, action) in [
            (KeyCode::Left, Action::NavCollapseFolder),
            (KeyCode::Char('h'), Action::NavCollapseFolder),
            (KeyCode::Right, Action::NavExpandFolder),
            (KeyCode::Char('l'), Action::NavExpandFolder),
            (KeyCode::Char(' '), Action::NavToggleFolder),
        ] {
            assert_eq!(
                map.resolve(Focus::Nav, key(code, KeyModifiers::NONE)),
                Some(action)
            );
        }
        assert_eq!(
            map.resolve(Focus::Reader, key(KeyCode::Char('E'), KeyModifiers::SHIFT)),
            Some(Action::ToggleThreadMessages)
        );
        // `h` outside the folder pane keeps toggling inline hrefs.
        assert_eq!(
            map.resolve(Focus::Reader, key(KeyCode::Char('h'), KeyModifiers::NONE)),
            Some(Action::ToggleShowLinkUrls)
        );
        // `Ctrl+T` opens the live-preview Theme Picker globally.
        assert_eq!(
            map.resolve(Focus::List, key(KeyCode::Char('t'), KeyModifiers::CONTROL)),
            Some(Action::OpenOverlay(OverlayKind::ThemePicker))
        );
    }
}
