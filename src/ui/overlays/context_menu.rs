//! Right-click context menu for Mail, Calendar, Tasks, and Global actions,
//! backed by [`bitefoundry_tui_chrome::modals::menu`].

use bitefoundry_tui_chrome::modals::{render_context_menu, ContextMenuItem, ContextMenuState};
use bitefoundry_tui_chrome::selection_offset;
use ratatui::{layout::Rect, Frame};

use crate::{
    models::EventRsvpAction,
    ui::{
        action::Action,
        app::UiState,
        hitmap::{HitMap, HitTarget},
        overlays::{OverlayKind, OverlayOutcome},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextTarget {
    MailItem(usize),
    CalendarEvent(usize),
    TodoTask(usize),
    Global,
}

#[derive(Debug, Clone)]
pub struct MenuItem {
    pub label: String,
    pub shortcut: Option<String>,
    pub action: Action,
}

impl MenuItem {
    fn new(label: impl Into<String>, shortcut: Option<&str>, action: Action) -> Self {
        Self {
            label: label.into(),
            shortcut: shortcut.map(str::to_string),
            action,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContextMenu {
    pub context: ContextTarget,
    pub anchor: (u16, u16),
    pub items: Vec<MenuItem>,
    pub selected: usize,
}

impl ContextMenu {
    pub fn build(
        target: ContextTarget,
        anchor: (u16, u16),
        has_attachments: bool,
        has_online_meeting: bool,
    ) -> Self {
        let items = match target {
            ContextTarget::MailItem(_) => {
                let mut list = vec![
                    MenuItem::new("Reply", Some("r"), Action::MailReply { reply_all: false }),
                    MenuItem::new(
                        "Reply All",
                        Some("R"),
                        Action::MailReply { reply_all: true },
                    ),
                    MenuItem::new("Forward", Some("f"), Action::MailForward),
                    MenuItem::new("Toggle Read/Unread", Some("u"), Action::MailToggleRead),
                    MenuItem::new("Toggle Flag", Some("s"), Action::MailToggleFlag),
                    MenuItem::new("Archive", Some("e"), Action::MailArchive),
                    MenuItem::new("Move to Folder…", Some("m"), Action::OpenFolderPicker),
                    MenuItem::new(
                        "Interactive HTML Preview",
                        Some("H"),
                        Action::OpenHtmlPreview,
                    ),
                    MenuItem::new("Delete", Some("Del"), Action::DeleteItem),
                ];
                if has_attachments {
                    list.push(MenuItem::new(
                        "Attachments",
                        Some("A"),
                        Action::OpenOverlay(OverlayKind::Attachments),
                    ));
                    list.push(MenuItem::new(
                        "Preview Images",
                        Some("v"),
                        Action::OpenImagePreview,
                    ));
                }
                list
            }
            ContextTarget::CalendarEvent(_) => {
                let mut list = vec![
                    MenuItem::new(
                        "Accept",
                        Some("a"),
                        Action::CalendarRsvp(EventRsvpAction::Accept),
                    ),
                    MenuItem::new(
                        "Tentative",
                        Some("M"),
                        Action::CalendarRsvp(EventRsvpAction::TentativelyAccept),
                    ),
                    MenuItem::new(
                        "Decline",
                        Some("x"),
                        Action::CalendarRsvp(EventRsvpAction::Decline),
                    ),
                ];
                if has_online_meeting {
                    list.push(MenuItem::new(
                        "Join Online Meeting",
                        Some("o"),
                        Action::OpenActiveLink,
                    ));
                }
                list.push(MenuItem::new(
                    "Delete Event",
                    Some("Del"),
                    Action::DeleteCalendarEvent,
                ));
                list
            }
            ContextTarget::TodoTask(_) => vec![
                MenuItem::new(
                    "Toggle Complete",
                    Some("Space"),
                    Action::ToggleTodoCompleted,
                ),
                MenuItem::new("New Task", Some("n"), Action::OpenNewTodoTask),
                MenuItem::new("Delete Task", Some("Del"), Action::DeleteTodoTask),
            ],
            ContextTarget::Global => vec![
                MenuItem::new("Compose Email", Some("c"), Action::OpenMailCompose),
                MenuItem::new("Search Mail", Some("/"), Action::OpenSearch),
                MenuItem::new(
                    "Omni-Switcher",
                    Some("Ctrl+K"),
                    Action::OpenOverlay(OverlayKind::CommandPalette),
                ),
                MenuItem::new("Refresh", Some("Ctrl+R"), Action::RefreshAll),
                MenuItem::new(
                    "Settings",
                    Some("Ctrl+,"),
                    Action::OpenOverlay(OverlayKind::Settings),
                ),
                MenuItem::new("Help", Some("?"), Action::OpenOverlay(OverlayKind::Help)),
                MenuItem::new("Quit", Some("Ctrl+Q"), Action::QuitConfirm),
            ],
        };

        Self {
            context: target,
            anchor,
            items,
            selected: 0,
        }
    }

    fn title(&self) -> &'static str {
        match self.context {
            ContextTarget::MailItem(_) => "Email Menu",
            ContextTarget::CalendarEvent(_) => "Event Menu",
            ContextTarget::TodoTask(_) => "Task Menu",
            ContextTarget::Global => "Menu",
        }
    }

    fn to_chrome_state(&self) -> ContextMenuState {
        let mut state = ContextMenuState::new(
            self.title(),
            self.anchor,
            self.items
                .iter()
                .map(|i| ContextMenuItem::new(i.label.clone(), i.shortcut.as_deref()))
                .collect(),
        );
        state.select(self.selected);
        state
    }

    pub fn next(&mut self) {
        let mut state = self.to_chrome_state();
        state.next();
        self.selected = state.selected;
    }

    pub fn prev(&mut self) {
        let mut state = self.to_chrome_state();
        state.prev();
        self.selected = state.selected;
    }

    pub fn activate(&self) -> OverlayOutcome {
        match self.items.get(self.selected) {
            Some(item) => OverlayOutcome::CloseAndDispatch(item.action.clone()),
            None => OverlayOutcome::Close,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let state = self.to_chrome_state();
        let rect = render_context_menu(frame.buffer_mut(), area, &state, &ui.theme.styles);
        if rect.is_empty() {
            return;
        }
        hitmap.add(rect, HitTarget::OverlayBody);

        let inner_x = rect.x.saturating_add(1);
        let inner_y = rect.y.saturating_add(1);
        let inner_w = rect.width.saturating_sub(2);
        let visible = usize::from(rect.height.saturating_sub(2));
        if visible == 0 || inner_w == 0 || self.items.is_empty() {
            return;
        }
        let sel = self.selected.min(self.items.len() - 1);
        let skip = selection_offset(sel, self.items.len(), visible, 0);
        for (slot, index) in (skip..self.items.len()).take(visible).enumerate() {
            let y = inner_y.saturating_add(slot as u16);
            hitmap.add_line(inner_x, y, inner_w, HitTarget::OverlayItem { index });
        }
    }

    pub fn select(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected = index;
        }
    }
}
