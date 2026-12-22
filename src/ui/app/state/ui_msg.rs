//! Async UI task completion message enum (`UiMsg`).

use std::path::PathBuf;
use std::sync::Arc;

use crate::graph::mail::DraftSaveChange;
use crate::img_preview::RenderedTerminalImage;
use crate::models::{
    CalendarEvent, ContactItem, DownloadedFile, MailFolder, MailMessage, MailSearchHit, TodoList,
    TodoTask, UserProfile,
};
use crate::ui::toast::ToastKind;

pub enum UiMsg {
    BootstrapDone {
        me: Option<UserProfile>,
        mail_folders: Vec<MailFolder>,
        mail_messages: Vec<MailMessage>,
        calendar_events: Vec<CalendarEvent>,
        contacts: Vec<ContactItem>,
        todo_lists: Vec<TodoList>,
        todo_tasks: Vec<TodoTask>,
        scope_warning: Option<String>,
    },
    FolderMessagesLoaded {
        folder_id: String,
        messages: Vec<MailMessage>,
    },
    MailSendFailed {
        draft_key: String,
        compose_id: String,
        unconfirmed: bool,
        error: String,
    },
    MailSent {
        draft_key: String,
        compose_id: String,
        draft_id: Option<String>,
    },
    MailDraftProgress {
        draft_key: String,
        compose_id: String,
        change: DraftSaveChange,
    },
    MailDraftSaved {
        draft_key: String,
        compose_id: String,
        result: anyhow::Result<Option<MailMessage>>,
        send: bool,
        sent_draft_id: Option<String>,
    },
    MailMoved {
        moves: Vec<(String, MailMessage)>,
    },
    MailDeleteFailed {
        original_id: String,
        original_message: Option<MailMessage>,
        error: String,
    },
    /// Graph rejected a move (archive, move to folder) after the optimistic local move. `restored`
    /// holds the pre-action snapshots; their cache rows are already back in the original folder.
    MailMoveFailed {
        restored: Vec<MailMessage>,
        label: String,
        error: String,
    },
    /// Graph rejected a read/flag update; the optimistic toggle goes back to the given values.
    MailFlagReverted {
        id: String,
        is_read: Option<bool>,
        flagged: Option<bool>,
        label: String,
        error: String,
    },
    MailDeleted {
        message_ids: Vec<String>,
    },
    AttachmentDownloaded(DownloadedFile),
    SearchResults {
        query: String,
        generation: u64,
        hits: Vec<MailSearchHit>,
    },
    RemoteSearchResults {
        query: String,
        generation: u64,
        messages: Vec<MailMessage>,
    },
    RemoteSearchFailed {
        query: String,
        generation: u64,
        error: String,
    },
    CalendarEventCreated(CalendarEvent),
    CalendarEventDeleted(String),
    CalendarEventDeleteFailed {
        original_event: Option<CalendarEvent>,
        error: String,
    },
    CalendarRsvpDone {
        event_id: String,
        response_status: String,
    },
    CalendarRsvpFailed {
        event_id: String,
        prev_status: Option<String>,
        prev_mail_statuses: Vec<(String, Option<String>)>,
        error: String,
    },
    TodoListCreated(TodoList),
    TodoTasksLoaded {
        list_id: String,
        tasks: Vec<TodoTask>,
    },
    TodoTaskCreated(TodoTask),
    TodoTaskUpdated(TodoTask),
    TodoTaskToggleFailed {
        original_task: TodoTask,
        error: String,
    },
    TodoTaskDeleted(String),
    TodoTaskDeleteFailed {
        original_task: Option<TodoTask>,
        error: String,
    },
    ClipboardImageEncoded {
        unix_ms: u128,
        path: PathBuf,
        width: u32,
        height: u32,
        preview: Option<RenderedTerminalImage>,
    },
    ImageDecoded {
        cache_key: String,
        rendered: RenderedTerminalImage,
    },
    ImageBytesFetched {
        raw_key: String,
        bytes: Arc<[u8]>,
    },
    ImageDecodeFailed {
        cache_key: String,
        owner_id: String,
        att_id: String,
        error: String,
    },
    ImageFetchReturnedHtml {
        cache_key: String,
        owner_id: String,
        att_id: String,
        title: String,
        html: String,
        from_preview: bool,
    },
    HtmlAttachmentLoaded {
        title: String,
        content_type: Option<String>,
        html: String,
    },
    UpdateChecked(crate::models::UpdateCheckResult),
    DaemonAttached {
        pid: Option<u32>,
        sync_busy: bool,
    },
    DaemonDetached,
    StartLocalBootstrap,
    ProfileLoaded {
        me: Option<UserProfile>,
        scope_warning: Option<String>,
    },
    TaskDone {
        label: String,
        error: Option<String>,
        toast: Option<(String, ToastKind)>,
    },
    /// Desktop fonts finished loading in the background; the next frame can draw mastheads.
    FontsReady,
}
