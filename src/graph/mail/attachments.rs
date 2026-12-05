use std::path::Path;

use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::wire::{clean_content_id, GraphMailAttachment};
use crate::{
    graph::{
        client::GraphListPage,
        media::{
            create_unique_file, extension_for_content_type, is_auth_or_forbidden_error,
            maybe_refine_image_extension, rename_unique, MAX_IN_MEMORY_ATTACHMENT_BYTES,
        },
        GraphClient,
    },
    models::{DownloadedFile, MailAttachment},
};

impl GraphClient {
    /// Fetches attachment metadata and raw bytes (decoding `contentBytes` or streaming `/$value`).
    pub async fn fetch_mail_attachment_bytes(
        &self,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<(String, String, Vec<u8>)> {
        let msg_enc = urlencoding::encode(message_id.trim());
        let trimmed_att_id = attachment_id.trim();

        let meta: GraphMailAttachment = if let Some(cid_raw) = trimmed_att_id
            .strip_prefix("cid:")
            .or_else(|| trimmed_att_id.strip_prefix("CID:"))
        {
            let target_cid = clean_content_id(Some(cid_raw.to_string()))
                .ok_or_else(|| anyhow!("Empty cid attachment identifier"))?;
            let list_path = format!("/me/messages/{msg_enc}/attachments");
            let page: GraphListPage<GraphMailAttachment> = self.get_json(&list_path).await?;
            page.value
                .into_iter()
                .find(|a| {
                    clean_content_id(a.content_id.clone())
                        .is_some_and(|cid| cid.eq_ignore_ascii_case(&target_cid))
                })
                .ok_or_else(|| {
                    anyhow!(
                        "Inline cid attachment '{trimmed_att_id}' not found on message {message_id}"
                    )
                })?
        } else {
            let att_enc = urlencoding::encode(trimmed_att_id);
            let meta_path = format!("/me/messages/{msg_enc}/attachments/{att_enc}");
            self.get_json(&meta_path).await?
        };

        let resolved_id = if meta.id.trim().is_empty() {
            trimmed_att_id.to_string()
        } else {
            meta.id.clone()
        };
        let name = meta
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("attachment_{resolved_id}"));
        let content_type = meta
            .content_type
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_string());

        let bytes = if let Some(b64) = meta.content_bytes.filter(|s| !s.trim().is_empty()) {
            decode_b64_whitespace_tolerant(&b64)?
        } else {
            let att_enc = urlencoding::encode(resolved_id.trim());
            let value_path = format!("/me/messages/{msg_enc}/attachments/{att_enc}/$value");
            self.get_bytes_with_limit(&value_path, true, MAX_IN_MEMORY_ATTACHMENT_BYTES)
                .await?
        };

        Ok((name, content_type, bytes))
    }

    /// Downloads a `MailAttachment` to `dest_dir`, using inline `content_bytes_b64` when already
    /// expanded or streaming `/$value` directly to disk, and sniffing image extensions when missing.
    pub async fn download_mail_attachment(
        &self,
        message_id: &str,
        attachment: &MailAttachment,
        dest_dir: &Path,
    ) -> Result<DownloadedFile> {
        tokio::fs::create_dir_all(dest_dir).await.with_context(|| {
            format!(
                "Failed to create download directory: {}",
                dest_dir.display()
            )
        })?;

        let raw_name = if attachment.name.trim().is_empty() {
            format!("attachment_{}", attachment.id)
        } else {
            attachment.name.clone()
        };
        let safe_name = bitefoundry_runtime::sanitize_filename(&raw_name, "attachment");
        let (mut dest_path, file) = create_unique_file(dest_dir, &safe_name)
            .with_context(|| format!("Failed to create a file in {}", dest_dir.display()))?;
        let mut final_name = dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&safe_name)
            .to_string();
        let mut file = tokio::fs::File::from_std(file);
        let written = self
            .write_attachment(&mut file, &dest_path, message_id, attachment)
            .await;
        drop(file);
        let bytes_written = match written {
            Ok(n) => n,
            Err(err) => {
                let _ = tokio::fs::remove_file(&dest_path).await;
                return Err(err);
            }
        };

        if let Some((new_path, new_name)) =
            maybe_refine_image_extension(&dest_path, dest_dir, &safe_name, &final_name).await
        {
            dest_path = new_path;
            final_name = new_name;
        } else if Path::new(&final_name).extension().is_none() {
            if let Some(ext) = extension_for_content_type(&attachment.content_type) {
                let candidate = format!("{final_name}.{ext}");
                if let Some(target_path) = rename_unique(&dest_path, dest_dir, &candidate).await {
                    if let Some(name) = target_path.file_name().and_then(|s| s.to_str()) {
                        final_name = name.to_string();
                    }
                    dest_path = target_path;
                }
            }
        }

        Ok(DownloadedFile {
            path: dest_path,
            file_name: final_name,
            bytes_written,
        })
    }

    /// Writes the inline base64 bytes, else the streamed `/$value`, else the metadata
    /// `contentBytes` into `file`.
    async fn write_attachment(
        &self,
        file: &mut tokio::fs::File,
        dest_path: &Path,
        message_id: &str,
        attachment: &MailAttachment,
    ) -> Result<u64> {
        let inline = attachment
            .content_bytes_b64
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let bytes = if let Some(b64) = inline {
            decode_b64_whitespace_tolerant(b64)?
        } else {
            let msg_enc = urlencoding::encode(message_id.trim());
            let att_enc = urlencoding::encode(attachment.id.trim());
            let value_path = format!("/me/messages/{msg_enc}/attachments/{att_enc}/$value");
            match self.get_to_file(&value_path, file, dest_path, true).await {
                Ok(n) => return Ok(n),
                Err(err) if is_auth_or_forbidden_error(&err) => return Err(err),
                Err(_) => {
                    // Drop whatever a failed stream wrote before falling back.
                    file.set_len(0).await?;
                    file.rewind().await?;
                    let (_name, _ct, bytes) = self
                        .fetch_mail_attachment_bytes(message_id, &attachment.id)
                        .await?;
                    bytes
                }
            }
        };
        file.write_all(&bytes)
            .await
            .with_context(|| format!("Failed to save mail attachment: {}", dest_path.display()))?;
        file.flush().await?;
        Ok(bytes.len() as u64)
    }

    /// Convenience alias delegating to `GraphClient::download_mail_attachment`.
    pub async fn download_attachment(
        &self,
        message_id: &str,
        attachment: &MailAttachment,
        dest_dir: &Path,
    ) -> Result<DownloadedFile> {
        self.download_mail_attachment(message_id, attachment, dest_dir)
            .await
    }

    /// Convenience helper when only `attachment_id` is known.
    pub async fn download_mail_attachment_by_id(
        &self,
        message_id: &str,
        attachment_id: &str,
        dest_dir: &Path,
    ) -> Result<DownloadedFile> {
        let (name, content_type, bytes) = self
            .fetch_mail_attachment_bytes(message_id, attachment_id)
            .await?;
        let att = MailAttachment {
            id: attachment_id.to_string(),
            name,
            content_type,
            size: bytes.len() as u64,
            is_inline: false,
            content_id: None,
            content_bytes_b64: Some(BASE64_STANDARD.encode(&bytes)),
        };
        self.download_mail_attachment(message_id, &att, dest_dir)
            .await
    }
}

fn decode_b64_whitespace_tolerant(b64: &str) -> Result<Vec<u8>> {
    let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    BASE64_STANDARD
        .decode(compact.as_bytes())
        .context("Failed to decode mail attachment base64 content")
}
