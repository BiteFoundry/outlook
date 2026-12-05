use bitefoundry_html::scraper::{Html, Node};
use serde::Deserialize;

use super::folders::derive_well_known_folder_name;
use crate::models::{EmailRecipient, MailAttachment, MailFolder, MailMessage, MeetingRequestInfo};

// ---------------------------------------------------------------------------
// Shared Graph Outlook Wire DTOs & Normalization Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct GraphEmailAddress {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct GraphRecipient {
    #[serde(rename = "emailAddress", default)]
    pub email_address: Option<GraphEmailAddress>,
}

impl GraphRecipient {
    pub fn into_email_recipient(self) -> Option<EmailRecipient> {
        let ea = self.email_address?;
        let address = ea.address?.trim().to_string();
        if address.is_empty() {
            return None;
        }
        let name = ea
            .name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Some(EmailRecipient { name, address })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct GraphOutlookBody {
    #[serde(rename = "contentType", default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct GraphDateTimeZone {
    #[serde(rename = "dateTime", default)]
    pub date_time: Option<String>,
    #[serde(rename = "timeZone", default)]
    pub _time_zone: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct GraphLocationInfo {
    #[serde(rename = "displayName", default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct GraphEventResponseStatus {
    #[serde(default)]
    response: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct GraphOnlineMeetingRef {
    #[serde(rename = "joinUrl", default)]
    join_url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct GraphEmbeddedEvent {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    start: Option<GraphDateTimeZone>,
    #[serde(default)]
    end: Option<GraphDateTimeZone>,
    #[serde(default)]
    location: Option<GraphLocationInfo>,
    #[serde(rename = "onlineMeetingUrl", default)]
    online_meeting_url: Option<String>,
    #[serde(rename = "onlineMeeting", default)]
    online_meeting: Option<GraphOnlineMeetingRef>,
    #[serde(rename = "responseStatus", default)]
    response_status: Option<GraphEventResponseStatus>,
}

pub(crate) fn extract_teams_meetup_url(text: &str) -> Option<String> {
    const PREFIX: &str = "https://teams.microsoft.com/l/meetup-join/";
    let start = text.find(PREFIX)?;
    let rest = &text[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')'))
        .unwrap_or(rest.len());
    let candidate = &rest[..end];
    if candidate.len() <= PREFIX.len() {
        return None;
    }
    Some(candidate.replace("&amp;", "&"))
}

pub(crate) fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn html_to_plain_text(html: &str) -> String {
    enum Step<N> {
        Visit(N),
        CloseBlock,
        CloseCell,
    }

    let frag = Html::parse_fragment(html);
    let mut out = String::new();
    let mut pending_cell_sep = false;
    let mut stack = Vec::new();
    let root = frag.root_element();
    for child in root.children().collect::<Vec<_>>().into_iter().rev() {
        stack.push(Step::Visit(child));
    }

    while let Some(step) = stack.pop() {
        match step {
            Step::CloseBlock => {
                pending_cell_sep = false;
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Step::CloseCell => {
                if !out.is_empty() && !out.ends_with(|c: char| c.is_whitespace()) {
                    pending_cell_sep = true;
                }
            }
            Step::Visit(node) => match node.value() {
                Node::Text(t) => {
                    let text = t.text.as_ref();
                    if !text.is_empty() {
                        if pending_cell_sep {
                            if !text.starts_with(|c: char| c.is_whitespace()) {
                                out.push(' ');
                            }
                            pending_cell_sep = false;
                        }
                        out.push_str(text);
                    }
                }
                Node::Element(el) => {
                    let tag = el.name().to_ascii_lowercase();
                    if matches!(tag.as_str(), "style" | "script" | "head" | "title") {
                        continue;
                    }
                    if tag == "br" {
                        pending_cell_sep = false;
                        out.push('\n');
                        continue;
                    }
                    let is_cell = matches!(tag.as_str(), "td" | "th");
                    let is_block = matches!(
                        tag.as_str(),
                        "p" | "div"
                            | "li"
                            | "tr"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                            | "blockquote"
                            | "pre"
                            | "hr"
                            | "section"
                            | "article"
                    );
                    if is_block {
                        pending_cell_sep = false;
                        if !out.ends_with('\n') && !out.is_empty() {
                            out.push('\n');
                        }
                        stack.push(Step::CloseBlock);
                    } else if is_cell {
                        stack.push(Step::CloseCell);
                    }
                    for child in node.children().collect::<Vec<_>>().into_iter().rev() {
                        stack.push(Step::Visit(child));
                    }
                }
                _ => {
                    for child in node.children().collect::<Vec<_>>().into_iter().rev() {
                        stack.push(Step::Visit(child));
                    }
                }
            },
        }
    }

    // Normalize excessive blank lines while keeping paragraph separation
    let mut lines: Vec<&str> = Vec::new();
    let mut prev_blank = true;
    for raw_line in out.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !prev_blank {
                lines.push("");
                prev_blank = true;
            }
        } else {
            lines.push(trimmed);
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

pub(crate) fn normalize_outlook_body(
    body: Option<&GraphOutlookBody>,
    preview: &str,
) -> (String, String) {
    let raw_content = body.and_then(|b| b.content.as_deref()).unwrap_or("");
    let content_type = body
        .and_then(|b| b.content_type.as_deref())
        .unwrap_or("html");

    if raw_content.trim().is_empty() {
        return (String::new(), preview.to_string());
    }

    if content_type.eq_ignore_ascii_case("text") {
        return (String::new(), raw_content.to_string());
    }

    let body_html = raw_content.to_string();
    let plain = html_to_plain_text(&body_html);
    let body_plain = if plain.trim().is_empty() {
        preview.to_string()
    } else {
        plain
    };
    (body_html, body_plain)
}

pub(super) fn clean_content_id(raw: Option<String>) -> Option<String> {
    raw.map(|s| {
        s.trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim()
            .to_string()
    })
    .filter(|s| !s.is_empty())
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphMailFolder {
    pub(super) id: String,
    #[serde(rename = "displayName", default)]
    display_name: Option<String>,
    #[serde(rename = "wellKnownName", default)]
    well_known_name: Option<String>,
    #[serde(rename = "parentFolderId", default)]
    parent_folder_id: Option<String>,
    #[serde(rename = "childFolderCount", default)]
    child_folder_count: i32,
    #[serde(rename = "unreadItemCount", default)]
    unread_item_count: i32,
    #[serde(rename = "totalItemCount", default)]
    total_item_count: i32,
}

impl GraphMailFolder {
    pub(super) fn into_mail_folder(
        self,
        derive_well_known: bool,
        fallback_parent_id: Option<&str>,
    ) -> MailFolder {
        let display_name = self
            .display_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.id.clone());
        let well_known_name = self
            .well_known_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if derive_well_known {
                    derive_well_known_folder_name(&display_name)
                        .or_else(|| derive_well_known_folder_name(&self.id))
                } else {
                    None
                }
            });
        let parent_folder_id = self
            .parent_folder_id
            .filter(|s| !s.trim().is_empty())
            .or_else(|| fallback_parent_id.map(str::to_string));
        MailFolder {
            id: self.id,
            display_name,
            well_known_name,
            parent_folder_id,
            child_folder_count: self.child_folder_count,
            unread_item_count: self.unread_item_count,
            total_item_count: self.total_item_count,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct GraphMailFlag {
    #[serde(rename = "flagStatus", default)]
    flag_status: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphMailAttachment {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(rename = "contentType", default)]
    pub(super) content_type: Option<String>,
    #[serde(default)]
    pub(super) size: u64,
    #[serde(rename = "isInline", default)]
    pub(super) is_inline: bool,
    #[serde(rename = "contentId", default)]
    pub(super) content_id: Option<String>,
    #[serde(rename = "contentBytes", default)]
    pub(super) content_bytes: Option<String>,
}

impl From<GraphMailAttachment> for MailAttachment {
    fn from(att: GraphMailAttachment) -> Self {
        Self {
            name: att
                .name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("attachment_{}", att.id)),
            id: att.id,
            content_type: att
                .content_type
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_string()),
            size: att.size,
            is_inline: att.is_inline,
            content_id: clean_content_id(att.content_id),
            content_bytes_b64: att.content_bytes.filter(|s| !s.trim().is_empty()),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphMailMessage {
    #[serde(rename = "@odata.type", default)]
    odata_type: Option<String>,
    #[serde(default)]
    pub(super) id: String,
    #[serde(rename = "@odata.etag", default)]
    etag: Option<String>,
    #[serde(rename = "internetMessageId", default)]
    internet_message_id: Option<String>,
    #[serde(rename = "conversationId", default)]
    conversation_id: Option<String>,
    #[serde(rename = "parentFolderId", default)]
    parent_folder_id: Option<String>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    from: Option<GraphRecipient>,
    #[serde(default)]
    sender: Option<GraphRecipient>,
    #[serde(rename = "toRecipients", default)]
    to_recipients: Vec<GraphRecipient>,
    #[serde(rename = "ccRecipients", default)]
    cc_recipients: Vec<GraphRecipient>,
    #[serde(rename = "bccRecipients", default)]
    bcc_recipients: Vec<GraphRecipient>,
    #[serde(rename = "replyTo", default)]
    reply_to: Vec<GraphRecipient>,
    #[serde(rename = "receivedDateTime", default)]
    received_date_time: Option<String>,
    #[serde(rename = "sentDateTime", default)]
    sent_date_time: Option<String>,
    #[serde(rename = "lastModifiedDateTime", default)]
    last_modified_date_time: Option<String>,
    #[serde(rename = "isRead", default)]
    is_read: Option<bool>,
    #[serde(rename = "isDraft", default)]
    pub(super) is_draft: Option<bool>,
    #[serde(default)]
    flag: Option<GraphMailFlag>,
    #[serde(default)]
    importance: Option<String>,
    #[serde(rename = "inferenceClassification", default)]
    inference_classification: Option<String>,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(rename = "hasAttachments", default)]
    has_attachments: Option<bool>,
    #[serde(rename = "bodyPreview", default)]
    body_preview: Option<String>,
    #[serde(default)]
    pub(super) body: Option<GraphOutlookBody>,
    #[serde(default)]
    pub(super) attachments: Option<Vec<GraphMailAttachment>>,
    #[serde(rename = "webLink", default)]
    web_link: Option<String>,
    #[serde(rename = "meetingMessageType", default)]
    meeting_message_type: Option<String>,
    #[serde(rename = "startDateTime", default)]
    start_date_time: Option<GraphDateTimeZone>,
    #[serde(rename = "endDateTime", default)]
    end_date_time: Option<GraphDateTimeZone>,
    #[serde(default)]
    location: Option<GraphLocationInfo>,
    #[serde(rename = "onlineMeetingUrl", default)]
    online_meeting_url: Option<String>,
    #[serde(rename = "responseType", default)]
    response_type: Option<String>,
    #[serde(default)]
    event: Option<GraphEmbeddedEvent>,
}

impl GraphMailMessage {
    pub(super) fn into_mail_message(self, body_loaded: bool) -> MailMessage {
        let preview = self.body_preview.unwrap_or_default();
        let (body_html, body_plain) = normalize_outlook_body(self.body.as_ref(), &preview);
        let flagged = self
            .flag
            .and_then(|f| f.flag_status)
            .map(|s| s.eq_ignore_ascii_case("flagged"))
            .unwrap_or(false);

        let is_event_message = self
            .odata_type
            .as_deref()
            .map(|t| t.to_ascii_lowercase().contains("eventmessage"))
            .unwrap_or(false)
            || self
                .meeting_message_type
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);

        let meeting_request = if is_event_message {
            let ev = self.event.as_ref();
            let start_iso = self
                .start_date_time
                .as_ref()
                .and_then(|d| d.date_time.clone())
                .or_else(|| ev.and_then(|e| e.start.as_ref()?.date_time.clone()))
                .filter(|s| !s.trim().is_empty());
            let end_iso = self
                .end_date_time
                .as_ref()
                .and_then(|d| d.date_time.clone())
                .or_else(|| ev.and_then(|e| e.end.as_ref()?.date_time.clone()))
                .filter(|s| !s.trim().is_empty());
            let location = self
                .location
                .as_ref()
                .and_then(|l| l.display_name.clone())
                .or_else(|| ev.and_then(|e| e.location.as_ref()?.display_name.clone()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let online_meeting_url = ev
                .and_then(|e| e.online_meeting.as_ref()?.join_url.clone())
                .or_else(|| ev.and_then(|e| e.online_meeting_url.clone()))
                .or_else(|| self.online_meeting_url.clone())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| extract_teams_meetup_url(&body_html))
                .or_else(|| extract_teams_meetup_url(&body_plain));
            let response_status = ev
                .and_then(|e| e.response_status.as_ref()?.response.clone())
                .or_else(|| self.response_type.clone())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            Some(MeetingRequestInfo {
                meeting_message_type: self
                    .meeting_message_type
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                event_id: ev
                    .and_then(|e| e.id.clone())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                start_iso,
                end_iso,
                location,
                online_meeting_url,
                response_status,
            })
        } else {
            None
        };

        let attachments: Vec<MailAttachment> = self
            .attachments
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect();
        let has_attachments = self.has_attachments.unwrap_or(!attachments.is_empty());
        let from = self.from.and_then(GraphRecipient::into_email_recipient);
        let sender = self
            .sender
            .and_then(GraphRecipient::into_email_recipient)
            .filter(|s| match from.as_ref() {
                Some(f) => {
                    !s.address.eq_ignore_ascii_case(&f.address)
                        || (s.name.is_some() && s.name != f.name)
                }
                None => true,
            });
        let categories: Vec<String> = self
            .categories
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        MailMessage {
            id: self.id,
            etag: self.etag,
            internet_message_id: self.internet_message_id.filter(|s| !s.trim().is_empty()),
            conversation_id: self.conversation_id.filter(|s| !s.trim().is_empty()),
            folder_id: self.parent_folder_id.filter(|s| !s.trim().is_empty()),
            subject: self.subject.unwrap_or_default(),
            from,
            sender,
            to_recipients: self
                .to_recipients
                .into_iter()
                .filter_map(GraphRecipient::into_email_recipient)
                .collect(),
            cc_recipients: self
                .cc_recipients
                .into_iter()
                .filter_map(GraphRecipient::into_email_recipient)
                .collect(),
            bcc_recipients: self
                .bcc_recipients
                .into_iter()
                .filter_map(GraphRecipient::into_email_recipient)
                .collect(),
            reply_to: self
                .reply_to
                .into_iter()
                .filter_map(GraphRecipient::into_email_recipient)
                .collect(),
            received_at: self.received_date_time.unwrap_or_default(),
            sent_at: self.sent_date_time.filter(|s| !s.trim().is_empty()),
            last_modified_at: self
                .last_modified_date_time
                .filter(|s| !s.trim().is_empty()),
            is_read: self.is_read.unwrap_or(false),
            is_draft: self.is_draft.unwrap_or(false),
            flagged,
            importance: self
                .importance
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "normal".to_string()),
            inference_classification: self
                .inference_classification
                .filter(|s| !s.trim().is_empty()),
            categories,
            has_attachments,
            body_loaded,
            preview,
            body_html,
            body_plain,
            attachments,
            meeting_request,
            web_link: self.web_link.filter(|s| !s.trim().is_empty()),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct MailUploadSessionResponse {
    #[serde(rename = "uploadUrl")]
    pub(super) upload_url: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct CreatedDraftResponse {
    pub(super) id: String,
}
