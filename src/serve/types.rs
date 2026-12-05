//! HTTP API request query parameters, JSON body payloads, and response DTOs.

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub ok: bool,
    pub user_id: Option<String>,
    pub version: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct RefreshOfflineQuery {
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct OfflineQuery {
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct MailMessagesQuery {
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub flagged: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Deserialize)]
pub struct SendMailBody {
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    #[serde(default, alias = "body")]
    pub markdown: String,
    #[serde(default)]
    pub importance: Option<String>,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default = "default_true")]
    pub save_to_sent_items: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct ReplyMailBody {
    #[serde(default, alias = "body")]
    pub markdown: String,
    #[serde(default)]
    pub reply_all: bool,
}

#[derive(Debug, Deserialize)]
pub struct ForwardMailBody {
    pub to: Vec<String>,
    #[serde(default, alias = "comment")]
    pub markdown: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct PatchMailBody {
    #[serde(default)]
    pub is_read: Option<bool>,
    #[serde(default)]
    pub flagged: Option<bool>,
    #[serde(default, alias = "destination_folder")]
    pub destination_folder_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct AttachmentDownloadBody {
    #[serde(default, alias = "dir")]
    pub out_dir: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MailSearchQuery {
    pub q: String,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub remote: bool,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CalendarEventsQuery {
    #[serde(default, alias = "start")]
    pub from: Option<String>,
    #[serde(default, alias = "end")]
    pub to: Option<String>,
    #[serde(default)]
    pub days: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateCalendarEventBody {
    pub subject: String,
    #[serde(alias = "start")]
    pub start_iso: String,
    #[serde(alias = "end")]
    pub end_iso: String,
    #[serde(default)]
    pub time_zone: Option<String>,
    #[serde(default)]
    pub is_all_day: bool,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default, alias = "body")]
    pub markdown: Option<String>,
    #[serde(default)]
    pub attendees: Vec<String>,
    #[serde(default, alias = "online")]
    pub is_online_meeting: bool,
}

/// `PATCH /v1/calendar/events/{id}`: only the fields present change.
#[derive(Debug, Deserialize)]
pub struct PatchCalendarEventBody {
    pub subject: Option<String>,
    #[serde(alias = "start_iso")]
    pub start: Option<String>,
    #[serde(alias = "end_iso")]
    pub end: Option<String>,
    pub location: Option<String>,
    #[serde(alias = "body")]
    pub markdown: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RsvpEventBody {
    pub response: String,
    #[serde(default)]
    pub comment: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TodoTasksQuery {
    #[serde(default)]
    pub list: Option<String>,
    #[serde(default, alias = "include_completed")]
    pub all: bool,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateTodoTaskBody {
    #[serde(default)]
    pub list: Option<String>,
    pub title: String,
    #[serde(default, alias = "notes")]
    pub body_plain: Option<String>,
    #[serde(default, alias = "due")]
    pub due_date_iso: Option<String>,
    #[serde(default)]
    pub importance: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PatchTodoTaskBody {
    #[serde(default)]
    pub list: Option<String>,
    pub completed: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct DeleteTodoTaskQuery {
    #[serde(default)]
    pub list: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ContactsQuery {
    #[serde(default, alias = "query")]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offline: bool,
}
