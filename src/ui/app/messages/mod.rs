//! Async UI task completion (`UiMsg`) router and domain-specific reducers.

mod bootstrap;
mod calendar_todo;
mod mail;
mod media_lifecycle;

use super::{AppState, UiMsg, UiState};

impl AppState {
    pub fn handle_ui_msg(&mut self, ui: &mut UiState, msg: UiMsg) {
        match msg {
            UiMsg::BootstrapDone { .. } | UiMsg::FolderMessagesLoaded { .. } => {
                self.handle_bootstrap_msg(ui, msg);
            }
            UiMsg::MailDraftProgress { .. }
            | UiMsg::MailDraftSaved { .. }
            | UiMsg::MailSendFailed { .. }
            | UiMsg::MailSent { .. }
            | UiMsg::MailMoved { .. }
            | UiMsg::MailDeleteFailed { .. }
            | UiMsg::MailMoveFailed { .. }
            | UiMsg::MailFlagReverted { .. }
            | UiMsg::MailDeleted { .. }
            | UiMsg::AttachmentDownloaded(_) => {
                self.handle_mail_msg(ui, msg);
            }
            UiMsg::SearchResults { .. }
            | UiMsg::RemoteSearchResults { .. }
            | UiMsg::RemoteSearchFailed { .. } => {
                self.handle_search_msg(msg);
            }
            UiMsg::CalendarEventCreated(_)
            | UiMsg::CalendarEventDeleted(_)
            | UiMsg::CalendarEventDeleteFailed { .. }
            | UiMsg::CalendarRsvpDone { .. }
            | UiMsg::CalendarRsvpFailed { .. } => {
                self.handle_calendar_msg(ui, msg);
            }
            UiMsg::TodoListCreated(_)
            | UiMsg::TodoTasksLoaded { .. }
            | UiMsg::TodoTaskCreated(_)
            | UiMsg::TodoTaskUpdated(_)
            | UiMsg::TodoTaskToggleFailed { .. }
            | UiMsg::TodoTaskDeleted(_)
            | UiMsg::TodoTaskDeleteFailed { .. } => {
                self.handle_todo_msg(ui, msg);
            }
            UiMsg::ClipboardImageEncoded { .. }
            | UiMsg::ImageDecoded { .. }
            | UiMsg::ImageBytesFetched { .. }
            | UiMsg::ImageDecodeFailed { .. }
            | UiMsg::ImageFetchReturnedHtml { .. }
            | UiMsg::HtmlAttachmentLoaded { .. } => {
                self.handle_media_msg(ui, msg);
            }
            UiMsg::UpdateChecked(_)
            | UiMsg::DaemonAttached { .. }
            | UiMsg::DaemonDetached
            | UiMsg::StartLocalBootstrap
            | UiMsg::ProfileLoaded { .. }
            | UiMsg::TaskDone { .. } => {
                self.handle_lifecycle_msg(ui, msg);
            }
            UiMsg::FontsReady => {}
        }
    }
}
