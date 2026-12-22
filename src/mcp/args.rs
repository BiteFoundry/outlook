//! Typed MCP tool argument validation backed by [`bitefoundry_mcp::Args`].

pub(super) use bitefoundry_mcp::Args;
use bitefoundry_mcp::McpError;
use serde_json::Value;

use crate::{cli, graph::calendar::CalendarEditTime};

pub(super) fn format_error(error: anyhow::Error) -> String {
    format!("{error:#}")
}

pub(super) fn err_msg(err: McpError) -> String {
    match err {
        McpError::InvalidParams(msg) => msg,
        other => other.to_string(),
    }
}

pub(super) fn bounds(name: &str, value: usize, min: usize, max: usize) -> Result<usize, String> {
    if value < min || value > max {
        Err(format!(
            "{name} must be between {min} and {max} (got {value})"
        ))
    } else {
        Ok(value)
    }
}

fn only(args: &Args<'_>, tool: &str, fields: &[&str]) -> Result<(), String> {
    if let Some(key) = args
        .as_map()
        .keys()
        .find(|key| !fields.contains(&key.as_str()))
    {
        return Err(format!("unsupported argument for {tool}: {key}"));
    }
    Ok(())
}

fn validate_mail_read_args(name: &str, args: &Args<'_>) -> Result<(), String> {
    match name {
        "list_mail_folders" => {
            only(args, name, &["limit", "cursor", "refresh", "offline"])?;
            args.bounded_usize("limit", 50, 1, 200).map_err(err_msg)?;
            let cursor = args.optional_str("cursor").map_err(err_msg)?;
            let refresh = args
                .optional_bool("refresh")
                .map_err(err_msg)?
                .unwrap_or(false);
            if cursor.is_some() && refresh {
                return Err("cursor cannot be combined with refresh".to_string());
            }
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        "list_messages" => {
            only(
                args,
                name,
                &[
                    "folder", "limit", "cursor", "unread", "flagged", "focused", "compact",
                    "offline", "refresh",
                ],
            )?;
            args.optional_str("folder").map_err(err_msg)?;
            args.bounded_usize("limit", 25, 1, 200).map_err(err_msg)?;
            let cursor = args.optional_str("cursor").map_err(err_msg)?;
            if cursor.is_some() && args.optional_bool("refresh").map_err(err_msg)? == Some(true) {
                return Err("cursor cannot be combined with refresh".to_string());
            }
            args.optional_bool("unread").map_err(err_msg)?;
            args.optional_bool("flagged").map_err(err_msg)?;
            args.optional_bool("focused").map_err(err_msg)?;
            args.optional_bool("compact").map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        "get_message" => {
            only(
                args,
                name,
                &["message_id", "mark_read", "compact", "fields", "offline"],
            )?;
            args.required_str("message_id").map_err(err_msg)?;
            args.optional_bool("mark_read").map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            args.optional_bool("compact").map_err(err_msg)?;
            args.optional_str_array("fields").map_err(err_msg)?;
            Ok(())
        }
        "download_attachment" => {
            only(
                args,
                name,
                &[
                    "message_id",
                    "attachment_index",
                    "attachment",
                    "output_dir",
                    "offline",
                ],
            )?;
            args.required_str("message_id").map_err(err_msg)?;
            args.optional_usize("attachment_index").map_err(err_msg)?;
            args.optional_str("attachment").map_err(err_msg)?;
            args.optional_str("output_dir").map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        "search_mail" => {
            only(
                args,
                name,
                &["query", "folder", "limit", "cursor", "compact", "offline"],
            )?;
            args.required_str("query").map_err(err_msg)?;
            args.optional_str("folder").map_err(err_msg)?;
            args.bounded_usize("limit", 25, 1, 200).map_err(err_msg)?;
            args.optional_str("cursor").map_err(err_msg)?;
            args.optional_bool("compact").map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn validate_mail_write_args(name: &str, args: &Args<'_>) -> Result<(), String> {
    match name {
        "send_mail" | "create_draft" => {
            let fields = [
                "to",
                "subject",
                "body",
                "cc",
                "bcc",
                "importance",
                "attachments",
                "save_to_sent_items",
            ];
            if name == "send_mail" {
                only(args, name, &fields)?;
                args.optional_bool("save_to_sent_items").map_err(err_msg)?;
            } else {
                only(args, name, &fields[..fields.len() - 1])?;
            }
            let to = args.required_str_array("to").map_err(err_msg)?;
            cli::check_recipient_addresses(&to).map_err(format_error)?;
            args.required_str("subject").map_err(err_msg)?;
            args.required_text("body").map_err(err_msg)?;
            if let Some(cc) = args.optional_str_array("cc").map_err(err_msg)? {
                cli::check_recipient_addresses(&cc).map_err(format_error)?;
            }
            if let Some(bcc) = args.optional_str_array("bcc").map_err(err_msg)? {
                cli::check_recipient_addresses(&bcc).map_err(format_error)?;
            }
            if let Some(imp) = args.optional_str("importance").map_err(err_msg)? {
                cli::normalize_mail_importance(&imp).map_err(format_error)?;
            }
            args.optional_str_array("attachments").map_err(err_msg)?;
            Ok(())
        }
        "send_draft" => {
            only(args, name, &["message_id"])?;
            args.required_str("message_id").map_err(err_msg)?;
            Ok(())
        }
        "reply_mail" => {
            only(args, name, &["message_id", "body", "reply_all"])?;
            args.required_str("message_id").map_err(err_msg)?;
            args.required_text("body").map_err(err_msg)?;
            args.optional_bool("reply_all").map_err(err_msg)?;
            Ok(())
        }
        "forward_mail" => {
            only(args, name, &["message_id", "to", "comment"])?;
            args.required_str("message_id").map_err(err_msg)?;
            let to = args.required_str_array("to").map_err(err_msg)?;
            cli::check_recipient_addresses(&to).map_err(format_error)?;
            args.optional_str("comment").map_err(err_msg)?;
            Ok(())
        }
        "update_draft" => {
            let allowed = ["message_id", "subject", "body", "body_html", "if_match"];
            only(args, name, &allowed)?;
            args.required_str("message_id").map_err(err_msg)?;
            args.optional_str("if_match").map_err(err_msg)?;
            let subject = args.optional_text("subject").map_err(err_msg)?;
            let body = args.optional_text("body").map_err(err_msg)?;
            let html = args.optional_text("body_html").map_err(err_msg)?;
            if body.is_some() && html.is_some() {
                return Err("Provide either body or body_html.".into());
            }
            if subject.is_none() && body.is_none() && html.is_none() {
                return Err("Provide a draft subject or body to update.".into());
            }
            Ok(())
        }
        "update_message" => {
            only(
                args,
                name,
                &[
                    "message_id",
                    "is_read",
                    "flagged",
                    "destination_folder",
                    "destination_folder_id",
                    "move_to_folder",
                    "compact",
                ],
            )?;
            args.required_str("message_id").map_err(err_msg)?;
            let is_read = args.optional_bool("is_read").map_err(err_msg)?;
            let flagged = args.optional_bool("flagged").map_err(err_msg)?;
            args.optional_bool("compact").map_err(err_msg)?;
            let dest = args
                .optional_str("destination_folder")
                .map_err(err_msg)?
                .or(args
                    .optional_str("destination_folder_id")
                    .map_err(err_msg)?)
                .or(args.optional_str("move_to_folder").map_err(err_msg)?);
            if is_read.is_none() && flagged.is_none() && dest.is_none() {
                return Err(
                    "at least one of is_read, flagged, or destination_folder must be provided"
                        .to_string(),
                );
            }
            Ok(())
        }
        "delete_message" => {
            only(args, name, &["message_id", "confirm"])?;
            args.required_str("message_id").map_err(err_msg)?;
            args.required_true("confirm").map_err(err_msg)?;
            Ok(())
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn validate_calendar_args(name: &str, args: &Args<'_>) -> Result<(), String> {
    match name {
        "list_events" => {
            only(
                args,
                name,
                &[
                    "from", "start", "to", "end", "days", "limit", "compact", "offline",
                ],
            )?;
            if let Some(f) = args
                .optional_str("from")
                .map_err(err_msg)?
                .or(args.optional_str("start").map_err(err_msg)?)
            {
                cli::normalize_datetime_iso(&f).map_err(format_error)?;
            }
            if let Some(t) = args
                .optional_str("to")
                .map_err(err_msg)?
                .or(args.optional_str("end").map_err(err_msg)?)
            {
                cli::normalize_datetime_iso(&t).map_err(format_error)?;
            }
            if let Some(days) = args.optional_i64("days").map_err(err_msg)? {
                let d = usize::try_from(days)
                    .map_err(|_| "days must be between 1 and 365".to_string())?;
                bounds("days", d, 1, 365)?;
            }
            args.bounded_usize("limit", 50, 1, 200).map_err(err_msg)?;
            args.optional_bool("compact").map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        "get_event" => {
            only(args, name, &["event_id", "compact", "fields", "offline"])?;
            args.required_str("event_id").map_err(err_msg)?;
            args.optional_bool("compact").map_err(err_msg)?;
            args.optional_str_array("fields").map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        "create_event" => {
            only(
                args,
                name,
                &[
                    "subject",
                    "start",
                    "end",
                    "time_zone",
                    "is_all_day",
                    "location",
                    "body",
                    "attendees",
                    "is_online_meeting",
                ],
            )?;
            args.required_str("subject").map_err(err_msg)?;
            let start = args.required_str("start").map_err(err_msg)?;
            let end = args.required_str("end").map_err(err_msg)?;
            cli::normalize_datetime_iso(&start).map_err(format_error)?;
            cli::normalize_datetime_iso(&end).map_err(format_error)?;
            args.optional_str("time_zone").map_err(err_msg)?;
            args.optional_bool("is_all_day").map_err(err_msg)?;
            args.optional_str("location").map_err(err_msg)?;
            args.optional_str("body").map_err(err_msg)?;
            if let Some(attendees) = args.optional_str_array("attendees").map_err(err_msg)? {
                cli::check_recipient_addresses(&attendees).map_err(format_error)?;
            }
            args.optional_bool("is_online_meeting").map_err(err_msg)?;
            Ok(())
        }
        "update_event" => {
            only(
                args,
                name,
                &[
                    "event_id",
                    "subject",
                    "start",
                    "end",
                    "location",
                    "body",
                    "body_html",
                    "if_match",
                ],
            )?;
            args.required_str("event_id").map_err(err_msg)?;
            args.optional_str("if_match").map_err(err_msg)?;
            let subject = args.optional_text("subject").map_err(err_msg)?;
            let location = args.optional_str("location").map_err(err_msg)?;
            let body = args.optional_text("body").map_err(err_msg)?;
            let html = args.optional_text("body_html").map_err(err_msg)?;
            if body.is_some() && html.is_some() {
                return Err("Provide either body or body_html.".into());
            }
            let start = args
                .optional_text("start")
                .map_err(err_msg)?
                .as_deref()
                .map(CalendarEditTime::parse)
                .transpose()
                .map_err(format_error)?;
            let end = args
                .optional_text("end")
                .map_err(err_msg)?
                .as_deref()
                .map(CalendarEditTime::parse)
                .transpose()
                .map_err(format_error)?;
            if subject.is_none()
                && start.is_none()
                && end.is_none()
                && location.is_none()
                && body.is_none()
                && html.is_none()
            {
                return Err(
                    "Provide an event subject, start, end, location, or body to update.".into(),
                );
            }
            Ok(())
        }
        "respond_event" => {
            only(args, name, &["event_id", "response", "comment"])?;
            args.required_str("event_id").map_err(err_msg)?;
            let resp = args.required_str("response").map_err(err_msg)?;
            cli::normalize_rsvp_response(&resp).map_err(format_error)?;
            args.optional_str("comment").map_err(err_msg)?;
            Ok(())
        }
        "delete_event" => {
            only(args, name, &["event_id", "confirm"])?;
            args.required_str("event_id").map_err(err_msg)?;
            args.required_true("confirm").map_err(err_msg)?;
            Ok(())
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn validate_workspace_args(name: &str, args: &Args<'_>) -> Result<(), String> {
    match name {
        "whoami" => only(args, name, &[]),
        "list_todo_lists" => {
            only(args, name, &["limit", "cursor", "refresh", "offline"])?;
            args.bounded_usize("limit", 50, 1, 200).map_err(err_msg)?;
            let cursor = args.optional_str("cursor").map_err(err_msg)?;
            let refresh = args
                .optional_bool("refresh")
                .map_err(err_msg)?
                .unwrap_or(false);
            if cursor.is_some() && refresh {
                return Err("cursor cannot be combined with refresh".to_string());
            }
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        "list_tasks" => {
            only(
                args,
                name,
                &["list", "include_completed", "limit", "offline"],
            )?;
            args.optional_str("list").map_err(err_msg)?;
            args.optional_bool("include_completed").map_err(err_msg)?;
            args.bounded_usize("limit", 50, 1, 200).map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        "create_task" => {
            only(
                args,
                name,
                &[
                    "title",
                    "list",
                    "notes",
                    "body",
                    "due",
                    "due_date_iso",
                    "importance",
                ],
            )?;
            args.required_str("title").map_err(err_msg)?;
            args.optional_str("list").map_err(err_msg)?;
            args.optional_str("notes").map_err(err_msg)?;
            args.optional_str("body").map_err(err_msg)?;
            if let Some(due) = args
                .optional_str("due")
                .map_err(err_msg)?
                .or(args.optional_str("due_date_iso").map_err(err_msg)?)
            {
                cli::normalize_todo_due_iso(&due).map_err(format_error)?;
            }
            if let Some(imp) = args.optional_str("importance").map_err(err_msg)? {
                cli::normalize_todo_importance(&imp).map_err(format_error)?;
            }
            Ok(())
        }
        "complete_task" => {
            only(args, name, &["task_id", "list", "completed"])?;
            args.required_str("task_id").map_err(err_msg)?;
            args.optional_str("list").map_err(err_msg)?;
            args.optional_bool("completed").map_err(err_msg)?;
            Ok(())
        }
        "update_task" => {
            only(args, name, &["task_id", "list", "title", "due", "if_match"])?;
            args.required_str("task_id").map_err(err_msg)?;
            args.optional_str("if_match").map_err(err_msg)?;
            args.optional_str("list").map_err(err_msg)?;
            let title = args.optional_text("title").map_err(err_msg)?;
            let due = args
                .optional_text("due")
                .map_err(err_msg)?
                .as_deref()
                .map(cli::normalize_todo_edit_due)
                .transpose()
                .map_err(format_error)?;
            if title.as_deref().is_some_and(|t| t.trim().is_empty()) {
                return Err("Task title must not be empty.".into());
            }
            if title.is_none() && due.is_none() {
                return Err("Provide a task title or due date to update.".into());
            }
            Ok(())
        }
        "search_contacts" => {
            only(args, name, &["query", "limit", "offline"])?;
            args.optional_str("query").map_err(err_msg)?;
            args.bounded_usize("limit", 25, 1, 200).map_err(err_msg)?;
            args.optional_bool("offline").map_err(err_msg)?;
            Ok(())
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

pub fn validate_tool_args(name: &str, arguments: &Value) -> Result<(), String> {
    let args = Args::new(arguments).map_err(err_msg)?;

    match name {
        "list_mail_folders"
        | "list_messages"
        | "get_message"
        | "download_attachment"
        | "search_mail" => validate_mail_read_args(name, &args),
        "send_mail" | "create_draft" | "send_draft" | "reply_mail" | "forward_mail"
        | "update_draft" | "update_message" | "delete_message" => {
            validate_mail_write_args(name, &args)
        }
        "list_events" | "get_event" | "create_event" | "update_event" | "respond_event"
        | "delete_event" => validate_calendar_args(name, &args),
        "whoami" | "list_todo_lists" | "list_tasks" | "create_task" | "complete_task"
        | "update_task" | "search_contacts" => validate_workspace_args(name, &args),
        other => Err(format!("unknown tool: {other}")),
    }
}
