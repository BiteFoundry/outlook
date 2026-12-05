//! Mail send, reply, forward, draft update, flag/move update, and delete MCP handlers.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::{cli, graph::GraphClient, models::OutgoingMail, resolver, storage::Storage};

use super::super::{
    args::{err_msg, format_error, Args},
    context::{map_graph_err, map_graph_result, resolve_mail_folder_mcp, with_storage},
};

/// The message `send_mail` sends and `create_draft` saves.
fn outgoing_mail(args: &Args<'_>) -> Result<OutgoingMail, String> {
    let to = args.required_str_array("to").map_err(err_msg)?;
    let subject = args.required_str("subject").map_err(err_msg)?;
    let body = args.required_text("body").map_err(err_msg)?;
    let cc = args
        .optional_str_array("cc")
        .map_err(err_msg)?
        .unwrap_or_default();
    let bcc = args
        .optional_str_array("bcc")
        .map_err(err_msg)?
        .unwrap_or_default();
    let importance = args
        .optional_str("importance")
        .map_err(err_msg)?
        .map(|v| cli::normalize_mail_importance(&v).map(str::to_string))
        .transpose()
        .map_err(format_error)?;
    let attachments: Vec<PathBuf> = args
        .optional_str_array("attachments")
        .map_err(err_msg)?
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    for path in &attachments {
        if !path.is_file() {
            return Err(format!(
                "attachment file does not exist: {}",
                path.display()
            ));
        }
    }
    let save_to_sent_items = args
        .optional_bool("save_to_sent_items")
        .map_err(err_msg)?
        .unwrap_or(true);
    let body_html = crate::parser::compile_outgoing_mail_html(&body, &[], None);

    Ok(OutgoingMail {
        subject,
        body_html,
        body_markdown: Some(body),
        to,
        cc,
        bcc,
        importance,
        attachments,
        inline_images: Vec::new(),
        in_reply_to_id: None,
        reply_all: false,
        forward_of_id: None,
        draft_id: None,
        save_to_sent_items,
    })
}

pub(in crate::mcp) async fn handle_send_mail(
    graph: &GraphClient,
    args: Args<'_>,
) -> Result<Value, String> {
    let outgoing = outgoing_mail(&args)?;
    map_graph_result(graph, graph.send_mail(&outgoing).await).await?;

    Ok(json!({
        "ok": true,
        "to": outgoing.to,
        "subject": outgoing.subject,
    }))
}

/// Saves a new draft; `send_draft` sends it by the returned `message_id`.
pub(in crate::mcp) async fn handle_create_draft(
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let saved = map_graph_result(graph, graph.save_draft(&outgoing_mail(&args)?).await).await?;
    let payload =
        json!({ "ok": true, "message_id": saved.id, "etag": saved.etag, "subject": saved.subject });
    let _ = with_storage(storage, move |s| s.upsert_mail_messages(&[saved])).await;
    Ok(payload)
}

/// Sends a saved draft with one `POST …/send`; an unconfirmed send is reported, never repeated.
pub(in crate::mcp) async fn handle_send_draft(
    graph: &GraphClient,
    args: Args<'_>,
) -> Result<Value, String> {
    let id = args.required_str("message_id").map_err(err_msg)?;
    map_graph_result(graph, graph.send_saved_draft(&id).await).await?;
    Ok(json!({ "ok": true, "message_id": id }))
}

pub(in crate::mcp) async fn handle_reply_mail(
    graph: &GraphClient,
    args: Args<'_>,
) -> Result<Value, String> {
    let message_id = args.required_str("message_id").map_err(err_msg)?;
    let body = args.required_text("body").map_err(err_msg)?;
    let reply_all = args
        .optional_bool("reply_all")
        .map_err(err_msg)?
        .unwrap_or(false);
    let body_html = crate::parser::compile_outgoing_mail_html(&body, &[], None);
    map_graph_result(
        graph,
        graph.reply_mail(&message_id, &body_html, reply_all).await,
    )
    .await?;

    Ok(json!({
        "ok": true,
        "message_id": message_id,
        "reply_all": reply_all,
    }))
}

pub(in crate::mcp) async fn handle_forward_mail(
    graph: &GraphClient,
    args: Args<'_>,
) -> Result<Value, String> {
    let message_id = args.required_str("message_id").map_err(err_msg)?;
    let to = args.required_str_array("to").map_err(err_msg)?;
    let comment_html = match args.optional_str("comment").map_err(err_msg)? {
        Some(c) => crate::parser::compile_outgoing_mail_html(&c, &[], None),
        None => String::new(),
    };
    map_graph_result(
        graph,
        graph.forward_mail(&message_id, &to, &comment_html).await,
    )
    .await?;

    Ok(json!({
        "ok": true,
        "message_id": message_id,
        "to": to,
    }))
}

pub(in crate::mcp) async fn handle_update_draft(
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let id = args.required_str("message_id").map_err(err_msg)?;
    let subject = args.optional_text("subject").map_err(err_msg)?;
    let body = args.optional_text("body").map_err(err_msg)?;
    let body_html = args.optional_text("body_html").map_err(err_msg)?;
    let html = cli::draft_edit_html(body.as_deref(), body_html.as_deref());
    let preserve_quote = body.is_some();
    let if_match = args.optional_str("if_match").map_err(err_msg)?;
    let quote_preserved = map_graph_result(
        graph,
        graph
            .edit_mail_draft(
                &id,
                subject.as_deref(),
                html.as_deref(),
                preserve_quote,
                if_match.as_deref(),
            )
            .await,
    )
    .await?;
    let mut payload = json!({ "ok": true, "message_id": id });
    if let Ok(updated) = graph.get_mail_message(&id).await {
        payload["etag"] = json!(updated.etag);
        let _ = with_storage(storage, move |s| s.upsert_mail_messages(&[updated])).await;
    }
    if html.is_some() {
        payload["quote_preserved"] = json!(quote_preserved);
    }
    Ok(payload)
}

pub(in crate::mcp) async fn handle_update_message(
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let message_id = args.required_str("message_id").map_err(err_msg)?;
    let is_read = args.optional_bool("is_read").map_err(err_msg)?;
    let flagged = args.optional_bool("flagged").map_err(err_msg)?;
    let compact = args
        .optional_bool("compact")
        .map_err(err_msg)?
        .unwrap_or(true);
    let dest_folder = args
        .optional_str("destination_folder")
        .map_err(err_msg)?
        .or(args
            .optional_str("destination_folder_id")
            .map_err(err_msg)?)
        .or(args.optional_str("move_to_folder").map_err(err_msg)?);
    if is_read.is_none() && flagged.is_none() && dest_folder.is_none() {
        return Err(
            "at least one of is_read, flagged, or destination_folder must be provided".to_string(),
        );
    }

    if is_read.is_some() || flagged.is_some() {
        map_graph_result(
            graph,
            graph.update_mail_flags(&message_id, is_read, flagged).await,
        )
        .await?;
    }

    let mid_clone = message_id.clone();
    let _ = with_storage(storage, move |s| {
        if let Some(r) = is_read {
            s.set_mail_read_local(&mid_clone, r)?;
        }
        if let Some(f) = flagged {
            s.set_mail_flagged_local(&mid_clone, f)?;
        }
        Ok(())
    })
    .await;

    let moved_result = if let Some(dest) = dest_folder.as_deref() {
        let mut folder = resolve_mail_folder_mcp(storage, graph, dest, false).await?;
        let (moved, attachments_expanded) = match graph
            .move_mail_message_with_meta(&message_id, &folder.id)
            .await
        {
            Ok(m) => m,
            Err(err) if resolver::is_graph_not_found_error(&err) => {
                match map_graph_result(
                    graph,
                    resolver::refresh_mail_folder_after_not_found(graph, storage, dest, &folder.id)
                        .await,
                )
                .await?
                {
                    Some(new_folder) => {
                        folder = new_folder;
                        map_graph_result(
                            graph,
                            graph
                                .move_mail_message_with_meta(&message_id, &folder.id)
                                .await,
                        )
                        .await?
                    }
                    None => {
                        return Err(map_graph_err(graph, err).await);
                    }
                }
            }
            Err(err) => {
                return Err(map_graph_err(graph, err).await);
            }
        };
        let moved_clone = moved.clone();
        let old_id_clone = message_id.clone();
        let persisted = with_storage(storage, move |s| {
            s.replace_moved_mail_local_ex(&old_id_clone, &moved_clone, attachments_expanded)
        })
        .await
        .unwrap_or(moved);
        Some((persisted, folder.id))
    } else {
        None
    };

    let moved_json = moved_result.as_ref().map(|(m, folder_id)| {
        if compact {
            json!({
                "id": m.id,
                "folder_id": m.folder_id.as_deref().unwrap_or(folder_id.as_str()),
            })
        } else {
            cli::mail_message_public_json(m)
        }
    });

    Ok(json!({
        "ok": true,
        "message_id": moved_result
            .as_ref()
            .map(|(m, _)| m.id.as_str())
            .unwrap_or(message_id.as_str()),
        "is_read": is_read,
        "flagged": flagged,
        "moved": moved_json,
    }))
}

pub(in crate::mcp) async fn handle_delete_message(
    graph: &GraphClient,
    storage: &Storage,
    args: Args<'_>,
) -> Result<Value, String> {
    let message_id = args.required_str("message_id").map_err(err_msg)?;
    args.required_true("confirm").map_err(err_msg)?;
    map_graph_result(graph, graph.delete_mail_message(&message_id).await).await?;
    let id_clone = message_id.clone();
    let _ = with_storage(storage, move |s| s.delete_mail_messages_by_ids(&[id_clone])).await;
    Ok(json!({
        "ok": true,
        "message_id": message_id,
    }))
}
