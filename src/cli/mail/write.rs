//! Mail compose, send, reply, forward, draft edit, mark, move, and delete commands.

use std::{
    io::{self, Read},
    path::PathBuf,
};

use anyhow::{bail, Context, Result};
use serde_json::json;

use crate::{
    config::AppConfig,
    models::{InlineImageUpload, OutgoingMail},
    resolver,
};

use super::super::{
    args::DELETE_JSON_REQUIRES_YES,
    format::{
        delete_gate, image_mime_for_path, normalize_mail_importance, prompt,
        wrap_graph_permission_error,
    },
    runtime::{check_recipient_addresses, open_runtime},
};
use super::format::mail_message_public_json;

#[allow(clippy::too_many_arguments)]
pub(super) async fn cmd_mail_send(
    cfg: &AppConfig,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    subject: &str,
    body_opt: Option<String>,
    attach: Vec<PathBuf>,
    inline: Vec<PathBuf>,
    importance: &str,
    json_out: bool,
) -> Result<()> {
    check_recipient_addresses(&to)?;
    check_recipient_addresses(&cc)?;
    check_recipient_addresses(&bcc)?;
    let markdown_body = match body_opt {
        Some(b) => b,
        None => {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .context("Failed to read email body from stdin")?;
            buf
        }
    };
    if markdown_body.trim().is_empty() {
        bail!("Email body is empty. Pass `--body <MD>` or pipe Markdown via stdin.");
    }
    let normalized_importance = normalize_mail_importance(importance)?;

    for path in &attach {
        if !path.exists() || !path.is_file() {
            bail!("Attachment file not found: {}", path.display());
        }
    }

    let mut inline_images = Vec::with_capacity(inline.len());
    for (idx, path) in inline.iter().enumerate() {
        if !path.exists() || !path.is_file() {
            bail!("Inline image file not found: {}", path.display());
        }
        let content_type = image_mime_for_path(path).with_context(|| {
            format!(
                "Unsupported inline image format (expected png/jpg/jpeg/gif/webp/bmp): {}",
                path.display()
            )
        })?;
        let bytes = std::fs::read(path)
            .with_context(|| format!("Failed to read inline image: {}", path.display()))?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("inline.png")
            .to_string();
        let temp_id = format!("{}", idx + 1);
        let content_id = format!("inline-img-{}", idx + 1);
        inline_images.push(InlineImageUpload {
            temp_id,
            content_id,
            file_name,
            content_type: content_type.to_string(),
            bytes,
        });
    }

    let body_html = crate::parser::compile_outgoing_mail_html(&markdown_body, &inline_images, None);

    let (_auth, graph, _storage) = open_runtime(cfg, true).await?;
    let mail = OutgoingMail {
        subject: subject.to_string(),
        body_html,
        body_markdown: Some(markdown_body),
        to: to.clone(),
        cc,
        bcc,
        importance: Some(normalized_importance.to_string()),
        attachments: attach,
        inline_images,
        in_reply_to_id: None,
        reply_all: false,
        forward_of_id: None,
        draft_id: None,
        save_to_sent_items: true,
    };
    if let Err(err) = graph.send_mail(&mail).await {
        return Err(wrap_graph_permission_error(&graph, err).await);
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "to": to,
                "subject": subject,
                "importance": normalized_importance,
            }))?
        );
    } else {
        println!("Email sent: '{}' -> {}", subject, to.join(", "));
    }
    Ok(())
}

pub(super) async fn cmd_mail_reply(
    cfg: &AppConfig,
    mail_id: &str,
    body_md: &str,
    reply_all: bool,
    json_out: bool,
) -> Result<()> {
    if body_md.trim().is_empty() {
        bail!("Reply body is empty.");
    }
    let (_auth, graph, _storage) = open_runtime(cfg, true).await?;
    let comment_html = crate::parser::compile_outgoing_mail_html(body_md, &[], None);
    if let Err(err) = graph.reply_mail(mail_id, &comment_html, reply_all).await {
        return Err(wrap_graph_permission_error(&graph, err).await);
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "message_id": mail_id,
                "reply_all": reply_all,
            }))?
        );
    } else {
        println!(
            "{} sent for message {mail_id}.",
            if reply_all { "Reply All" } else { "Reply" }
        );
    }
    Ok(())
}

pub(super) async fn cmd_mail_forward(
    cfg: &AppConfig,
    mail_id: &str,
    to: Vec<String>,
    comment_md: &str,
    json_out: bool,
) -> Result<()> {
    if to.is_empty() {
        bail!("At least one recipient (--to) must be specified.");
    }
    check_recipient_addresses(&to)?;
    let (_auth, graph, _storage) = open_runtime(cfg, true).await?;
    let comment_html = if comment_md.trim().is_empty() {
        String::new()
    } else {
        crate::parser::compile_outgoing_mail_html(comment_md, &[], None)
    };
    if let Err(err) = graph.forward_mail(mail_id, &to, &comment_html).await {
        return Err(wrap_graph_permission_error(&graph, err).await);
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "message_id": mail_id,
                "to": to,
            }))?
        );
    } else {
        println!("Forwarded message {mail_id} -> {}", to.join(", "));
    }
    Ok(())
}

pub(crate) fn draft_edit_html(body: Option<&str>, html: Option<&str>) -> Option<String> {
    html.map(str::to_owned).or_else(|| {
        body.map(|markdown| crate::parser::compile_outgoing_mail_html(markdown, &[], None))
    })
}

pub(super) async fn cmd_edit_draft(
    cfg: &AppConfig,
    id: &str,
    subject: Option<&str>,
    body: Option<&str>,
    body_html: Option<&str>,
    if_match: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let html = draft_edit_html(body, body_html);
    let preserve_quote = body.is_some();
    let (_auth, graph, storage) = open_runtime(cfg, true).await?;
    let quote_preserved = match graph
        .edit_mail_draft(id, subject, html.as_deref(), preserve_quote, if_match)
        .await
    {
        Ok(preserved) => preserved,
        Err(err) => return Err(wrap_graph_permission_error(&graph, err).await),
    };
    let mut payload = json!({ "ok": true, "message_id": id });
    if let Ok(updated) = graph.get_mail_message(id).await {
        payload["etag"] = json!(updated.etag);
        let _ = storage.upsert_mail_messages(&[updated]);
    }
    if json_out {
        if html.is_some() {
            payload["quote_preserved"] = json!(quote_preserved);
        }
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("Updated draft {id}.");
    }
    Ok(())
}

pub(super) async fn cmd_mail_mark(
    cfg: &AppConfig,
    mail_id: &str,
    is_read: Option<bool>,
    flagged: Option<bool>,
    json_out: bool,
) -> Result<()> {
    if is_read.is_none() && flagged.is_none() {
        bail!("Specify at least one of --read, --unread, --flag, or --unflag.");
    }
    let (_auth, graph, storage) = open_runtime(cfg, true).await?;
    if let Err(err) = graph.update_mail_flags(mail_id, is_read, flagged).await {
        return Err(wrap_graph_permission_error(&graph, err).await);
    }
    if let Some(read_val) = is_read {
        let _ = storage.set_mail_read_local(mail_id, read_val);
    }
    if let Some(flag_val) = flagged {
        let _ = storage.set_mail_flagged_local(mail_id, flag_val);
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "message_id": mail_id,
                "is_read": is_read,
                "flagged": flagged,
            }))?
        );
    } else {
        println!(
            "Updated message {mail_id}: is_read={:?}, flagged={:?}",
            is_read, flagged
        );
    }
    Ok(())
}

pub(super) async fn cmd_mail_move(
    cfg: &AppConfig,
    mail_id: &str,
    dest_folder: &str,
    json_out: bool,
    full: bool,
) -> Result<()> {
    let (_auth, graph, storage) = open_runtime(cfg, true).await?;
    let mut folder = resolver::resolve_mail_folder(&graph, &storage, dest_folder, false).await?;
    let (moved, attachments_expanded) =
        match graph.move_mail_message_with_meta(mail_id, &folder.id).await {
            Ok(m) => m,
            Err(err) if resolver::is_graph_not_found_error(&err) => {
                match resolver::refresh_mail_folder_after_not_found(
                    &graph,
                    &storage,
                    dest_folder,
                    &folder.id,
                )
                .await
                {
                    Ok(Some(new_folder)) => {
                        folder = new_folder;
                        match graph.move_mail_message_with_meta(mail_id, &folder.id).await {
                            Ok(m) => m,
                            Err(retry_err) => {
                                return Err(wrap_graph_permission_error(&graph, retry_err).await);
                            }
                        }
                    }
                    Ok(None) => return Err(wrap_graph_permission_error(&graph, err).await),
                    Err(refresh_err) => {
                        return Err(wrap_graph_permission_error(&graph, refresh_err).await);
                    }
                }
            }
            Err(err) => return Err(wrap_graph_permission_error(&graph, err).await),
        };
    let moved = storage.replace_moved_mail_local_ex(mail_id, &moved, attachments_expanded)?;

    if json_out {
        let payload = if full {
            json!({
                "ok": true,
                "destination_folder": folder,
                "message_id": moved.id,
                "previous_message_id": mail_id,
                "message": mail_message_public_json(&moved),
            })
        } else {
            json!({
                "ok": true,
                "destination_folder": folder,
                "message_id": moved.id,
                "previous_message_id": mail_id,
            })
        };
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "Moved message {} -> {} ({})",
            moved.id, folder.display_name, folder.id
        );
    }
    Ok(())
}

pub(super) async fn cmd_mail_delete(
    cfg: &AppConfig,
    mail_id: &str,
    yes: bool,
    json_out: bool,
) -> Result<()> {
    if json_out && !yes {
        bail!("{DELETE_JSON_REQUIRES_YES}");
    }
    let (_auth, graph, storage) = open_runtime(cfg, true).await?;
    let answer = if yes {
        None
    } else {
        Some(prompt(&format!(
            "Delete mail message {mail_id}? Type 'yes' to confirm: "
        ))?)
    };
    delete_gate(yes, json_out, answer.as_deref())?;

    if let Err(err) = graph.delete_mail_message(mail_id).await {
        return Err(wrap_graph_permission_error(&graph, err).await);
    }
    let _ = storage.delete_mail_messages_by_ids(&[mail_id.to_string()]);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "message_id": mail_id,
            }))?
        );
    } else {
        println!("Deleted message: {mail_id}");
    }
    Ok(())
}
