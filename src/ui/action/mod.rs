//! Central `Action` enum and single `dispatch(action, app, ui) -> bool` reducer (`src/ui/action/`).

mod calendar_todo;
mod mail;
mod mouse;
mod navigation;
mod overlays;
pub mod registry;

pub use mouse::handle_mouse_move;
pub use overlays::load_current_preview_image;
pub use registry::{OutlookActionId, OutlookActionScope, OUTLOOK_ACTIONS};

use std::path::PathBuf;

use chrono::NaiveDate;

use crate::models::{EventRsvpAction, OutgoingEvent};

use super::app::{AppState, Focus, NarrowPane, UiState};
use super::overlays::mail_compose::MailComposeOverlay;
use super::overlays::{Overlay, OverlayKind, OverlayOutcome};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Quit,
    QuitConfirm,
    Noop,

    // Focus & layout
    Focus(Focus),
    NextFocus,
    PrevFocus,
    ToggleZoom,
    ToggleNavRail,
    SelectNarrowPane(NarrowPane),
    ToggleNotify,
    ToggleDensity,
    CycleTheme,
    ShowDownloadDir,

    // which-key leader chords (`g` Go, `y` Yank)
    BeginLeader(char),
    LeaderChord(char),
    CancelLeader,
    GoFolders,
    GoMailList,
    GoReader,
    GoCalendar,
    GoTasks,
    YankMessageBody,
    YankWebLink,
    YankMessageId,
    YankSubject,

    // Navigation & tabs
    SelectNavTab(usize),
    SelectNavRow(usize),
    SelectCalendarDate(NaiveDate),
    /// `←`/`h` in the folder pane: collapse the selected folder, else select its parent.
    NavCollapseFolder,
    /// `→`/`l` in the folder pane: expand the selected collapsed folder, else open the row.
    NavExpandFolder,
    /// `Space` in the folder pane: toggle the selected folder's subfolders.
    NavToggleFolder,

    // Movement, scrolling & context
    MoveUp,
    MoveDown,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewScrollHalfPageDown,
    PreviewScrollHalfPageUp,
    ScrollPageUp,
    ScrollPageDown,
    ScrollTop,
    ScrollBottom,
    MouseScroll {
        delta: i32,
        column: u16,
        row: u16,
    },
    Activate,
    SpaceAction,
    ContextNew,

    // Mail actions
    SelectMailFolder(String),
    OpenMailCompose,
    StartNewMailCompose,
    ComposeTo(String),
    MailReply {
        reply_all: bool,
    },
    MailForward,
    MailArchive,
    DeleteItem,
    ConfirmDeleteMail,
    MailToggleRead,
    MailToggleFlag,
    OpenFolderPicker,
    MoveMailToFolder {
        message_ids: Vec<String>,
        destination_folder_id: String,
        destination_name: String,
    },
    ToggleGroupThreads,
    /// Expand (or, when all are open, collapse) the older messages of the active grouped thread.
    ToggleThreadMessages,
    ToggleFocusedOnly,
    ToggleUnreadFilter,
    ToggleQuotedHistory,
    DownloadLatestAttachment,
    DownloadMailAttachment {
        msg_id: String,
        attach_index: usize,
    },
    OpenActiveLink,
    OpenLinkExtractor,
    ToggleShowLinkUrls,
    OpenUrl(String),
    CopyUrlToClipboard(String),
    LoadOlderMail,

    // Mail compose & overlay text editing
    SubmitMailCompose,
    SaveDraft,
    SaveMailDraft,
    StashMailDraft(Box<MailComposeOverlay>),
    OpenAttachPicker,
    OpenFilePicker,
    AttachComposeFile(PathBuf),
    OpenExternalEditor,
    PasteClipboard,
    ClearPendingImages,
    Input(char),
    Paste(String),
    Backspace,
    DeleteWordBackward,
    DeleteForward,
    InsertNewline,
    Tab,
    CursorLeft,
    CursorRight,
    CursorUp,
    CursorDown,
    CursorHome,
    CursorEnd,
    SelectAll,
    Undo,
    Redo,

    // Calendar actions
    OpenEventForm,
    SelectCalendarToday,
    CreateCalendarEvent(OutgoingEvent),
    DeleteCalendarEvent,
    ConfirmDeleteCalendarEvent,
    CalendarRsvp(EventRsvpAction),
    JumpToCalendarEvent(String),

    // Todo actions
    OpenNewTodoList,
    OpenNewTodoTask,
    ToggleTodoHideCompleted,
    CreateTodoList {
        display_name: String,
    },
    CreateTodoTask {
        list_id: String,
        title: String,
    },
    ToggleTodoCompleted,
    DeleteTodoTask,
    ConfirmDeleteTodoTask,

    // Search & sync
    OpenSearch,
    OpenSearchWithQuery(String),
    SearchLocalMail(String),
    SearchRemoteMail(String),
    JumpToSearchHit(usize),
    RefreshAll,

    // Overlays & mouse
    OpenOverlay(OverlayKind),
    CloseOverlay,
    OverlaySubmit,
    OpenContextMenuAt {
        column: u16,
        row: u16,
    },
    Click {
        column: u16,
        row: u16,
    },
    AltClick {
        column: u16,
        row: u16,
    },
    MouseDrag {
        column: u16,
        row: u16,
    },
    MouseUp {
        column: u16,
        row: u16,
    },
    MouseMove {
        column: u16,
        row: u16,
    },
    ToggleMouseCapture,
    /// Copy the committed mouse selection (clipboard + OSC 52 + toast); bound to `Ctrl+C` / `y`.
    CopySelection,
    ShowToast(String),

    // Inline images, HTML preview & updater
    ToggleInlineImages,
    CycleTypography,
    ToggleExternalImages,
    CycleMarkReadMode,
    OpenImagePreview,
    OpenMailImagePreview {
        msg_id: String,
        attach_index: Option<usize>,
    },
    LoadPreviewImage,
    CycleImageProtocol,
    DownloadPreviewImage,
    OpenHtmlPreview,
    OpenMailHtmlAttachment {
        msg_id: String,
        attach_index: usize,
    },
    ServeHtmlPreview,
    CopyPreviewSource,
    CheckForUpdates,
    ApplySelfUpdate,
}

/// Dispatches an `Action`, mutating `app` and `ui`.
/// Returns `true` when the application should exit.
pub fn dispatch(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    if !ui.drag_selection.has_selection() {
        return dispatch_inner(action, app, ui);
    }
    // A committed selection belongs to the rendered rows of one tab/folder/item: switching any
    // of them drops it so the highlight never lands on unrelated content.
    let view = selection_view_key(app, ui);
    let quit = dispatch_inner(action, app, ui);
    if ui.drag_selection.has_selection() && selection_view_key(app, ui) != view {
        ui.drag_selection.clear();
    }
    quit
}

fn selection_view_key(app: &AppState, ui: &UiState) -> impl PartialEq {
    (
        ui.active_nav_tab,
        app.active_folder_id.clone(),
        app.active_mail_id.clone(),
        app.active_event_id.clone(),
        app.active_todo_task_id.clone(),
    )
}

fn dispatch_inner(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    if matches!(action, Action::Quit) {
        return quit_with_draft(app, ui);
    }

    if matches!(action, Action::ToggleMouseCapture) {
        mouse::toggle_mouse_capture(ui);
        return false;
    }

    if matches!(action, Action::CopySelection) {
        if let Some(text) = ui.drag_selection.selected_text() {
            let label = format!("selection ({} chars)", text.chars().count());
            mail::copy_text_to_clipboard(&text, &label, ui);
        }
        return false;
    }

    if let Action::Click { column, row } = action {
        return mouse::handle_click(column, row, false, app, ui);
    }

    if let Action::AltClick { column, row } = action {
        return mouse::handle_click(column, row, true, app, ui);
    }

    if let Action::MouseDrag { column, row } = action {
        let _ = mouse::handle_drag(column, row, app, ui);
        return false;
    }

    if let Action::MouseUp { column, row } = action {
        let _ = mouse::handle_up(column, row, app, ui);
        return false;
    }

    if let Action::MouseMove { column, row } = action {
        let _ = mouse::handle_mouse_move(column, row, ui);
        return false;
    }

    if let Action::OpenContextMenuAt { column, row } = action {
        if ui.item_drag.is_active() {
            ui.item_drag.cancel();
            return false;
        }
        ui.item_drag.cancel();
        if ui.overlays.is_empty() {
            mouse::open_context_menu_at(column, row, app, ui);
        } else if ui.overlays.len() == 1
            && matches!(ui.overlays.last(), Some(Overlay::ContextMenu(_)))
        {
            ui.overlays.pop();
            mouse::open_context_menu_at(column, row, app, ui);
        }
        return false;
    }

    // Top overlay handles actions first.
    if let Some(mut top) = ui.overlays.pop() {
        let outcome = if let Overlay::ThemePicker(ref mut picker) = top {
            overlays::handle_theme_picker_action(picker, &action, app, ui)
        } else {
            let outcome = top.handle(&action, app, ui);
            if let Overlay::MailCompose(ref mut compose) = top {
                if matches!(outcome, OverlayOutcome::Handled) {
                    app.sync_compose_contacts_if_needed(compose);
                }
            }
            outcome
        };
        match outcome {
            OverlayOutcome::Handled => {
                ui.overlays.push(top);
                return false;
            }
            OverlayOutcome::Close => {
                return false;
            }
            OverlayOutcome::Dispatch(next) => {
                ui.overlays.push(top);
                return dispatch_core(next, app, ui);
            }
            OverlayOutcome::CloseAndDispatch(next) => {
                return dispatch_core(next, app, ui);
            }
            OverlayOutcome::NotHandled => {
                ui.overlays.push(top);
            }
        }
    }

    dispatch_core(action, app, ui)
}

pub(super) enum DispatchOutcome {
    Handled(bool),
    Unhandled(Action),
}

pub(super) fn dispatch_core(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    match action {
        Action::Quit => quit_with_draft(app, ui),
        Action::QuitConfirm => {
            if let Some(Overlay::MailCompose(c)) = ui.overlays.last() {
                if c.has_unsent_content() {
                    ui.close_overlays_of(OverlayKind::Confirm);
                    ui.push_overlay(Overlay::confirm(
                        "Stash draft and quit Outlook?",
                        Some(Action::Quit),
                    ));
                    return false;
                }
            }
            quit_with_draft(app, ui)
        }
        Action::Noop => false,
        action => {
            let action = match navigation::try_dispatch(action, app, ui) {
                DispatchOutcome::Handled(quit) => return quit,
                DispatchOutcome::Unhandled(action) => action,
            };
            let action = match mail::try_dispatch(action, app, ui) {
                DispatchOutcome::Handled(quit) => return quit,
                DispatchOutcome::Unhandled(action) => action,
            };
            let action = match calendar_todo::try_dispatch(action, app, ui) {
                DispatchOutcome::Handled(quit) => return quit,
                DispatchOutcome::Unhandled(action) => action,
            };
            let action = match overlays::try_dispatch(action, app, ui) {
                DispatchOutcome::Handled(quit) => return quit,
                DispatchOutcome::Unhandled(action) => action,
            };
            let action = match mouse::try_dispatch(action, app, ui) {
                DispatchOutcome::Handled(quit) => return quit,
                DispatchOutcome::Unhandled(action) => action,
            };

            // Handled inside overlays; ignore outside.
            match action {
                Action::SaveDraft
                | Action::OpenAttachPicker
                | Action::ClearPendingImages
                | Action::Input(_)
                | Action::Paste(_)
                | Action::Backspace
                | Action::DeleteWordBackward
                | Action::DeleteForward
                | Action::InsertNewline
                | Action::Tab
                | Action::CursorLeft
                | Action::CursorRight
                | Action::CursorUp
                | Action::CursorDown
                | Action::CursorHome
                | Action::CursorEnd
                | Action::SelectAll
                | Action::Undo
                | Action::Redo
                | Action::OverlaySubmit => false,
                _ => false,
            }
        }
    }
}

fn quit_with_draft(app: &mut AppState, ui: &mut UiState) -> bool {
    if app.has_pending_draft_write() {
        ui.info("Outlook is saving a draft. Quit after the save completes.");
        return false;
    }
    if let Err(err) = stash_open_compose(app, ui) {
        ui.error(format!("Cannot save draft locally: {err:#}"));
        return false;
    }
    true
}

pub(super) fn stash_open_compose(app: &mut AppState, ui: &UiState) -> anyhow::Result<()> {
    for ov in &ui.overlays {
        if let Overlay::MailCompose(compose) = ov {
            app.stash_compose_draft(compose)?;
        }
    }
    Ok(())
}
