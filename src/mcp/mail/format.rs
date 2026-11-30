//! Mail MCP response projection and compact-metadata helpers.

use serde_json::{json, Value};

use crate::cli;

const COMPACT_MAIL_LIST_OMITTED_FIELDS: &[&str] = &[
    "internet_message_id",
    "conversation_id",
    "folder_id",
    "sender",
    "to_recipients",
    "cc_recipients",
    "bcc_recipients",
    "reply_to",
    "sent_at",
    "last_modified_at",
    "importance",
    "inference_classification",
    "categories",
    "body_loaded",
    "preview",
    "body_plain",
    "body_html",
    "attachments",
    "meeting_request",
    "web_link",
];

pub(super) fn with_compact_mail_list_metadata(
    mut payload: Value,
    compact: bool,
    tool_name: &str,
) -> Value {
    if compact {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "omitted".into(),
                json!({ "fields": COMPACT_MAIL_LIST_OMITTED_FIELDS }),
            );
            obj.insert(
                "hint".into(),
                json!(format!(
                    "Compact {tool_name} omits recipients (to/cc/bcc/reply_to), sender, preview, body, importance, categories, meeting_request, attachments, and metadata — omitted fields are NOT absent. Call get_message (optionally with fields: [...] or compact: false) or re-run {tool_name} with compact: false."
                )),
            );
        }
    }
    payload
}

pub(super) fn project_mail_message_fields(
    msg: &crate::models::MailMessage,
    requested: &[String],
) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("id".into(), json!(msg.id));
    let mut matched_fields: Vec<String> = Vec::new();
    let mut missing_fields: Vec<String> = Vec::new();

    for raw in requested {
        let key = raw.trim().to_ascii_lowercase();
        let mapped: Option<(&str, Value)> = match key.as_str() {
            "id" => Some(("id", json!(msg.id))),
            "internet_message_id" => Some(("internet_message_id", json!(msg.internet_message_id))),
            "conversation_id" => Some(("conversation_id", json!(msg.conversation_id))),
            "folder_id" => Some(("folder_id", json!(msg.folder_id))),
            "subject" => Some(("subject", json!(msg.subject))),
            "from" => Some(("from", json!(msg.from))),
            "sender" => Some(("sender", json!(msg.sender))),
            "to" | "to_recipients" => Some(("to_recipients", json!(msg.to_recipients))),
            "cc" | "cc_recipients" => Some(("cc_recipients", json!(msg.cc_recipients))),
            "bcc" | "bcc_recipients" => Some(("bcc_recipients", json!(msg.bcc_recipients))),
            "reply_to" => Some(("reply_to", json!(msg.reply_to))),
            "received_at" | "received" => Some(("received_at", json!(msg.received_at))),
            "sent_at" | "sent" => Some(("sent_at", json!(msg.sent_at))),
            "last_modified_at" => Some(("last_modified_at", json!(msg.last_modified_at))),
            "is_read" => Some(("is_read", json!(msg.is_read))),
            "is_draft" => Some(("is_draft", json!(msg.is_draft))),
            "flagged" => Some(("flagged", json!(msg.flagged))),
            "importance" => Some(("importance", json!(msg.importance))),
            "inference_classification" => Some((
                "inference_classification",
                json!(msg.inference_classification),
            )),
            "categories" => Some(("categories", json!(msg.categories))),
            "has_attachments" => Some(("has_attachments", json!(msg.has_attachments))),
            "body_loaded" => Some(("body_loaded", json!(msg.body_loaded))),
            "preview" => Some(("preview", json!(msg.preview))),
            "body_plain" | "body" => Some((
                "body_plain",
                if msg.body_loaded {
                    json!(msg.body_plain)
                } else {
                    Value::Null
                },
            )),
            "body_html" | "html" => Some(("body_html", json!(msg.body_html))),
            "attachments" => Some((
                "attachments",
                cli::mail_attachments_public_json(&msg.attachments),
            )),
            "meeting_request" => Some(("meeting_request", json!(msg.meeting_request))),
            "web_link" => Some(("web_link", json!(msg.web_link))),
            _ => None,
        };
        if let Some((canonical, value)) = mapped {
            out.insert(canonical.into(), value);
            if !matched_fields.iter().any(|f| f == canonical) {
                matched_fields.push(canonical.to_string());
            }
        } else if !missing_fields.iter().any(|f| f == raw) {
            missing_fields.push(raw.clone());
        }
    }

    let mut payload = json!({
        "message": Value::Object(out),
        "fields": matched_fields,
    });
    if !missing_fields.is_empty() {
        payload["missing_fields"] = json!(missing_fields);
    }
    payload
}
