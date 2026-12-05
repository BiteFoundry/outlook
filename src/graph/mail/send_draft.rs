use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use tokio::io::AsyncReadExt;

use super::{
    compose::{
        build_outgoing_message_json, inline_attachment_json, prepend_to_thread_html,
        recipients_to_json, splice_draft_body_preserving_quote, stage_file_attachments,
        DraftSaveChange, StagedFile,
    },
    folders::normalize_folder_target,
    wire::{
        escape_html_text, normalize_outlook_body, CreatedDraftResponse, GraphMailMessage,
        MailUploadSessionResponse,
    },
    MAIL_SMALL_ATTACHMENT_LIMIT, MAIL_UPLOAD_CHUNK_SIZE,
};
use crate::{
    graph::{client::MailActionUnconfirmed, GraphClient},
    models::{InlineImageUpload, MailMessage, OutgoingMail},
};

impl GraphClient {
    /// Sends an email via `/me/sendMail` (or draft + chunked upload session when total attachments exceed 3 MiB
    /// or `draft_id` is set), supporting both file attachments and inline `cid:` images.
    pub async fn send_mail(&self, mail: &OutgoingMail) -> Result<()> {
        let (staged, total_size, any_over_limit) =
            stage_file_attachments(&mail.attachments).await?;
        let inline_total: u64 = mail
            .inline_images
            .iter()
            .map(|img| img.bytes.len() as u64)
            .sum();
        let combined_size = total_size.saturating_add(inline_total);
        let any_inline_over = mail
            .inline_images
            .iter()
            .any(|img| img.bytes.len() as u64 > MAIL_SMALL_ATTACHMENT_LIMIT);
        let has_existing_draft = mail
            .draft_id
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);

        let use_draft_flow = has_existing_draft
            || any_over_limit
            || any_inline_over
            || ((!staged.is_empty() || !mail.inline_images.is_empty())
                && combined_size > MAIL_SMALL_ATTACHMENT_LIMIT);

        let mut message = build_outgoing_message_json(mail);

        if !use_draft_flow {
            let mut atts: Vec<_> = mail
                .inline_images
                .iter()
                .map(inline_attachment_json)
                .collect();
            for f in staged {
                let bytes = tokio::fs::read(f.path)
                    .await
                    .with_context(|| format!("Failed to read attachment: {}", f.path.display()))?;
                atts.push(serde_json::json!({
                    "@odata.type": "#microsoft.graph.fileAttachment",
                    "name": f.name,
                    "contentType": f.mime,
                    "contentBytes": BASE64_STANDARD.encode(&bytes),
                }));
            }
            if !atts.is_empty() {
                message["attachments"] = serde_json::Value::Array(atts);
            }

            let payload = serde_json::json!({
                "message": message,
                "saveToSentItems": mail.save_to_sent_items,
            });
            return self.post_json_empty("/me/sendMail", &payload).await;
        }

        message["isDraft"] = serde_json::Value::Bool(true);
        let draft_id = match mail
            .draft_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(existing_id) => {
                let patch_path = format!("/me/messages/{}", urlencoding::encode(existing_id));
                self.patch_json(&patch_path, &message).await?;
                existing_id.to_string()
            }
            None => {
                let draft: CreatedDraftResponse = self.post_json("/me/messages", &message).await?;
                draft.id
            }
        };
        let draft_id_enc = urlencoding::encode(&draft_id);

        for image in &mail.inline_images {
            self.upload_draft_inline_image(&draft_id_enc, image).await?;
        }

        for f in staged {
            self.upload_draft_file_attachment(&draft_id_enc, &f).await?;
        }

        self.post_empty(&format!("/me/messages/{draft_id_enc}/send"))
            .await
    }

    /// Creates a new draft (`POST /me/messages`) or updates an existing draft (`PATCH /me/messages/{draft_id}`).
    pub async fn save_draft(&self, mail: &OutgoingMail) -> Result<MailMessage> {
        self.save_draft_with_progress(mail, None, None, true, |_| {})
            .await?
            .context("Graph did not return a saved draft")
    }

    pub(crate) async fn save_draft_with_progress(
        &self,
        mail: &OutgoingMail,
        changed_fields: Option<&[&str]>,
        thread_quote_html: Option<&str>,
        fetch_saved: bool,
        mut progress: impl FnMut(DraftSaveChange),
    ) -> Result<Option<MailMessage>> {
        let (staged, total_size, any_over_limit) =
            stage_file_attachments(&mail.attachments).await?;
        let original = if let Some(id) = mail.forward_of_id.as_deref() {
            Some((id, "createForward"))
        } else {
            mail.in_reply_to_id.as_deref().map(|id| {
                (
                    id,
                    if mail.reply_all {
                        "createReplyAll"
                    } else {
                        "createReply"
                    },
                )
            })
        };
        let mut existing_id = mail
            .draft_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if existing_id.is_some()
            && changed_fields == Some(&[])
            && staged.is_empty()
            && mail.inline_images.is_empty()
        {
            return Ok(None);
        }

        let mut message = build_outgoing_message_json(mail);
        message["isDraft"] = serde_json::Value::Bool(true);
        let created_thread;
        let mut quote = thread_quote_html;
        if let (None, Some((source_id, operation))) = (existing_id, original) {
            let path = format!(
                "/me/messages/{}/{operation}",
                urlencoding::encode(source_id)
            );
            let payload = if operation == "createForward" {
                if mail.to.is_empty() {
                    bail!("Add a To recipient to save a forward to Outlook.");
                }
                Some(serde_json::json!({ "toRecipients": recipients_to_json(&mail.to) }))
            } else {
                None
            };
            let raw: GraphMailMessage = self
                .post_mail_action(&path, payload)
                .await?
                .json()
                .await
                .context(MailActionUnconfirmed)?;
            if raw.id.trim().is_empty() {
                return Err(
                    anyhow!("Graph returned an empty draft ID").context(MailActionUnconfirmed)
                );
            }
            let (quoted_html, quoted_plain) = normalize_outlook_body(raw.body.as_ref(), "");
            let quoted_html = if quoted_html.is_empty() && !quoted_plain.trim().is_empty() {
                escape_html_text(&quoted_plain)
                    .replace("\r\n", "\n")
                    .replace('\n', "<br>")
            } else {
                quoted_html
            };
            created_thread = (raw.id, quoted_html);
            progress(DraftSaveChange::ThreadCreated {
                id: created_thread.0.clone(),
                quoted_html: created_thread.1.clone(),
            });
            existing_id = Some(&created_thread.0);
            quote = Some(&created_thread.1);
        }
        if let Some(quote) = quote.filter(|quote| !quote.is_empty()) {
            if changed_fields.is_none_or(|fields| fields.contains(&"body")) {
                message["body"]["content"] = serde_json::Value::String(prepend_to_thread_html(
                    message["body"]["content"].as_str().unwrap_or_default(),
                    quote,
                ));
            }
        }
        let inline_total: u64 = mail
            .inline_images
            .iter()
            .map(|img| img.bytes.len() as u64)
            .sum();
        let combined_size = total_size.saturating_add(inline_total);
        let inline_small = !any_over_limit && combined_size <= MAIL_SMALL_ATTACHMENT_LIMIT;

        if existing_id.is_none() && inline_small {
            let mut atts: Vec<_> = mail
                .inline_images
                .iter()
                .map(inline_attachment_json)
                .collect();
            for f in staged {
                let bytes = tokio::fs::read(f.path)
                    .await
                    .with_context(|| format!("Failed to read attachment: {}", f.path.display()))?;
                atts.push(serde_json::json!({
                    "@odata.type": "#microsoft.graph.fileAttachment",
                    "name": f.name,
                    "contentType": f.mime,
                    "contentBytes": BASE64_STANDARD.encode(&bytes),
                }));
            }
            if !atts.is_empty() {
                message["attachments"] = serde_json::Value::Array(atts);
            }
            let created: GraphMailMessage = self.post_json("/me/messages", &message).await?;
            progress(DraftSaveChange::Fields {
                id: created.id.clone(),
                included_attachments: true,
            });
            return Ok(Some(created.into_mail_message(true)));
        }

        let draft_id = if let Some(id) = existing_id {
            if let Some(fields) = changed_fields {
                if let Some(payload) = message.as_object_mut() {
                    payload.retain(|name, _| fields.contains(&name.as_str()));
                }
            }
            if changed_fields != Some(&[]) {
                let patch_path = format!("/me/messages/{}", urlencoding::encode(id));
                let updated: Option<GraphMailMessage> = self
                    .patch_json_optional(&patch_path, &message, None)
                    .await?;
                progress(DraftSaveChange::Fields {
                    id: id.to_string(),
                    included_attachments: false,
                });
                if changed_fields.is_none() && staged.is_empty() && mail.inline_images.is_empty() {
                    if let Some(updated) = updated {
                        return Ok(Some(updated.into_mail_message(true)));
                    }
                }
            }
            id.to_string()
        } else {
            let created: CreatedDraftResponse = self.post_json("/me/messages", &message).await?;
            progress(DraftSaveChange::Fields {
                id: created.id.clone(),
                included_attachments: false,
            });
            created.id
        };
        let draft_id_enc = urlencoding::encode(&draft_id);
        for img in &mail.inline_images {
            self.upload_draft_inline_image(&draft_id_enc, img).await?;
            progress(DraftSaveChange::Image(img.content_id.clone()));
        }
        for f in staged {
            self.upload_draft_file_attachment(&draft_id_enc, &f).await?;
            progress(DraftSaveChange::File(f.path.to_path_buf()));
        }
        if !fetch_saved {
            return Ok(None);
        }
        self.get_mail_message(&draft_id).await.map(Some)
    }

    pub(crate) async fn send_saved_draft(&self, draft_id: &str) -> Result<()> {
        let path = format!("/me/messages/{}/send", urlencoding::encode(draft_id));
        self.post_mail_action(&path, None).await?;
        Ok(())
    }

    pub(crate) async fn edit_mail_draft(
        &self,
        id: &str,
        subject: Option<&str>,
        body_html: Option<&str>,
        preserve_quote: bool,
        if_match: Option<&str>,
    ) -> Result<bool> {
        if subject.is_none() && body_html.is_none() {
            bail!("Provide a draft subject or body to update.");
        }
        let path = format!("/me/messages/{}", urlencoding::encode(id.trim()));
        let select = if preserve_quote && body_html.is_some() {
            "$select=isDraft,body"
        } else {
            "$select=isDraft"
        };
        let original: GraphMailMessage = self.get_json(&format!("{path}?{select}")).await?;
        if original.is_draft != Some(true) {
            bail!("Message '{id}' is not an Outlook draft.");
        }
        let mut fields = serde_json::Map::new();
        if let Some(subject) = subject {
            fields.insert("subject".into(), serde_json::json!(subject));
        }
        let mut quote_preserved = false;
        if let Some(html) = body_html {
            let final_html = if preserve_quote {
                let existing = original
                    .body
                    .as_ref()
                    .and_then(|b| b.content.as_deref())
                    .unwrap_or("");
                let (spliced, preserved) = splice_draft_body_preserving_quote(existing, html);
                quote_preserved = preserved;
                spliced
            } else {
                html.to_string()
            };
            fields.insert(
                "body".into(),
                serde_json::json!({ "contentType": "HTML", "content": final_html }),
            );
        }
        self.patch_json_optional::<_, serde::de::IgnoredAny>(&path, &fields, if_match)
            .await?;
        Ok(quote_preserved)
    }

    async fn upload_draft_inline_image(
        &self,
        draft_id_enc: &str,
        img: &InlineImageUpload,
    ) -> Result<()> {
        let size = img.bytes.len() as u64;
        if size <= MAIL_SMALL_ATTACHMENT_LIMIT {
            return self
                .post_json_empty(
                    &format!("/me/messages/{draft_id_enc}/attachments"),
                    &inline_attachment_json(img),
                )
                .await;
        }
        let item = serde_json::json!({
            "attachmentType": "file", "name": img.file_name, "size": size,
            "isInline": true, "contentType": img.content_type,
            "contentId": img.content_id.trim().trim_start_matches('<').trim_end_matches('>'),
        });
        self.upload_draft_attachment_session(draft_id_enc, item, size, img.bytes.as_slice())
            .await
    }

    async fn upload_draft_file_attachment(
        &self,
        draft_id_enc: &str,
        f: &StagedFile<'_>,
    ) -> Result<()> {
        if f.size <= MAIL_SMALL_ATTACHMENT_LIMIT {
            let bytes = tokio::fs::read(f.path)
                .await
                .with_context(|| format!("Failed to read attachment: {}", f.path.display()))?;
            let att_payload = serde_json::json!({
                "@odata.type": "#microsoft.graph.fileAttachment",
                "name": f.name,
                "contentType": f.mime,
                "contentBytes": BASE64_STANDARD.encode(&bytes),
            });
            self.post_json_empty(
                &format!("/me/messages/{draft_id_enc}/attachments"),
                &att_payload,
            )
            .await
        } else {
            let item = serde_json::json!({
                "attachmentType": "file", "name": f.name, "size": f.size,
            });
            let file = tokio::fs::File::open(f.path).await.with_context(|| {
                format!("Failed to open large attachment: {}", f.path.display())
            })?;
            self.upload_draft_attachment_session(draft_id_enc, item, f.size, file)
                .await
        }
    }

    async fn upload_draft_attachment_session(
        &self,
        draft_id_enc: &str,
        item: serde_json::Value,
        size: u64,
        mut reader: impl tokio::io::AsyncRead + Unpin,
    ) -> Result<()> {
        let session: MailUploadSessionResponse = self
            .post_json(
                &format!("/me/messages/{draft_id_enc}/attachments/createUploadSession"),
                &serde_json::json!({ "AttachmentItem": item }),
            )
            .await?;
        let mut buf = vec![0; MAIL_UPLOAD_CHUNK_SIZE];
        let mut offset = 0;
        while offset < size {
            let len = (size - offset).min(buf.len() as u64) as usize;
            reader
                .read_exact(&mut buf[..len])
                .await
                .context("Failed to read mail attachment chunk")?;
            let next = offset + len as u64;
            self.put_upload_chunk(&session.upload_url, &buf[..len], offset, next - 1, size)
                .await?;
            offset = next;
        }
        Ok(())
    }

    pub async fn reply_mail(
        &self,
        message_id: &str,
        comment_html: &str,
        reply_all: bool,
    ) -> Result<()> {
        let action = if reply_all { "replyAll" } else { "reply" };
        let path = format!(
            "/me/messages/{}/{action}",
            urlencoding::encode(message_id.trim())
        );
        let body = serde_json::json!({ "comment": comment_html });
        self.post_json_empty(&path, &body).await
    }

    pub async fn forward_mail(
        &self,
        message_id: &str,
        to: &[String],
        comment_html: &str,
    ) -> Result<()> {
        let recipients = recipients_to_json(to);
        if recipients.is_empty() {
            bail!("At least one recipient email address is required to forward a message.");
        }
        let path = format!(
            "/me/messages/{}/forward",
            urlencoding::encode(message_id.trim())
        );
        let body = serde_json::json!({
            "comment": comment_html,
            "toRecipients": recipients,
        });
        self.post_json_empty(&path, &body).await
    }

    pub async fn set_mail_read(&self, message_id: &str, is_read: bool) -> Result<()> {
        self.update_mail_flags(message_id, Some(is_read), None)
            .await
    }

    pub async fn set_mail_flag(&self, message_id: &str, flagged: bool) -> Result<()> {
        self.update_mail_flags(message_id, None, Some(flagged))
            .await
    }

    /// Updates `isRead` and/or `flag.flagStatus` in a single Graph `PATCH /me/messages/{id}` request.
    pub async fn update_mail_flags(
        &self,
        message_id: &str,
        is_read: Option<bool>,
        flagged: Option<bool>,
    ) -> Result<()> {
        let mut body = serde_json::Map::new();
        if let Some(read_val) = is_read {
            body.insert("isRead".into(), serde_json::Value::Bool(read_val));
        }
        if let Some(flag_val) = flagged {
            let status = if flag_val { "flagged" } else { "notFlagged" };
            body.insert("flag".into(), serde_json::json!({ "flagStatus": status }));
        }
        if body.is_empty() {
            return Ok(());
        }
        let path = format!("/me/messages/{}", urlencoding::encode(message_id.trim()));
        self.patch_json(&path, &serde_json::Value::Object(body))
            .await
    }

    /// Moves a mail message to `destination_folder_id` (supports well-known names such as
    /// `"archive"`, `"deleteditems"`, `"inbox"`, `"junkemail"`), returning both the moved
    /// message and whether the Graph response explicitly included an `attachments` array.
    pub async fn move_mail_message_with_meta(
        &self,
        message_id: &str,
        destination_folder_id: &str,
    ) -> Result<(MailMessage, bool)> {
        let dest = normalize_folder_target(destination_folder_id)
            .ok_or_else(|| anyhow!("Destination folder ID is required to move a mail message."))?;
        let path = format!(
            "/me/messages/{}/move",
            urlencoding::encode(message_id.trim())
        );
        let moved: GraphMailMessage = self
            .post_json(&path, &serde_json::json!({ "destinationId": dest }))
            .await?;
        let has_body = moved.body.is_some();
        let attachments_expanded = moved.attachments.is_some();
        Ok((moved.into_mail_message(has_body), attachments_expanded))
    }

    /// Moves a mail message to `destination_folder_id` (supports well-known names such as
    /// `"archive"`, `"deleteditems"`, `"inbox"`, `"junkemail"`).
    pub async fn move_mail_message(
        &self,
        message_id: &str,
        destination_folder_id: &str,
    ) -> Result<MailMessage> {
        self.move_mail_message_with_meta(message_id, destination_folder_id)
            .await
            .map(|(msg, _)| msg)
    }

    pub async fn delete_mail_message(&self, message_id: &str) -> Result<()> {
        let path = format!("/me/messages/{}", urlencoding::encode(message_id.trim()));
        self.delete_req(&path).await
    }
}
