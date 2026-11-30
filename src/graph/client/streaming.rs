use std::{path::Path, sync::Arc};

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use reqwest::{Method, StatusCode};
use tokio::io::AsyncWriteExt;

use super::{RequestBody, MEDIA_REQUEST_TIMEOUT};
use crate::graph::GraphClient;

impl GraphClient {
    /// Uploads a chunk to a pre-authenticated `createUploadSession` URL without Bearer header.
    pub(crate) async fn put_upload_chunk(
        &self,
        upload_url: &str,
        chunk: &[u8],
        start: u64,
        end_inclusive: u64,
        total: u64,
    ) -> Result<(StatusCode, serde_json::Value)> {
        let headers = vec![
            (
                "Content-Range",
                format!("bytes {start}-{end_inclusive}/{total}"),
            ),
            ("Content-Length", chunk.len().to_string()),
        ];
        let resp = self
            .execute_with_retry(
                Method::PUT,
                upload_url,
                RequestBody::Bytes {
                    data: Arc::from(chunk),
                    content_type: Some("application/octet-stream".to_string()),
                },
                &headers,
                false,
                MEDIA_REQUEST_TIMEOUT,
            )
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let val = if text.trim().is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
        };
        Ok((status, val))
    }

    pub(crate) async fn get_bytes_with_limit(
        &self,
        url_or_path: &str,
        use_bearer: bool,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let url = self.resolve_url(url_or_path);
        let resp = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[],
                use_bearer,
                MEDIA_REQUEST_TIMEOUT,
            )
            .await?;
        if let Some(len) = resp.content_length() {
            if len > max_bytes as u64 {
                bail!(
                    "Response size ({len} bytes) exceeds in-memory limit ({max_bytes} bytes) for {url}"
                );
            }
        }
        let mut out = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.context("Failed to read Graph binary stream chunk")?;
            if out.len().saturating_add(chunk.len()) > max_bytes {
                bail!("Response body exceeded in-memory limit ({max_bytes} bytes) for {url}");
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// Streams a Graph or external asset download directly to `dest_path` using a 64 KiB `BufWriter`.
    pub async fn get_to_file(
        &self,
        url_or_path: &str,
        dest_path: &Path,
        use_bearer: bool,
    ) -> Result<u64> {
        let url = self.resolve_url(url_or_path);
        let resp = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[],
                use_bearer,
                MEDIA_REQUEST_TIMEOUT,
            )
            .await?;

        let file = tokio::fs::File::create(dest_path).await.with_context(|| {
            format!("Failed to create destination file: {}", dest_path.display())
        })?;
        let mut writer = tokio::io::BufWriter::with_capacity(64 * 1024, file);
        let mut stream = resp.bytes_stream();
        let mut total_written: u64 = 0;

        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(err) => {
                    let _ = tokio::fs::remove_file(dest_path).await;
                    return Err(err).context("Failed to stream download chunk");
                }
            };
            if let Err(err) = writer.write_all(&chunk).await {
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(err).with_context(|| {
                    format!(
                        "Failed to write downloaded bytes to {}",
                        dest_path.display()
                    )
                });
            }
            total_written += chunk.len() as u64;
        }
        if let Err(err) = writer.flush().await {
            let _ = tokio::fs::remove_file(dest_path).await;
            return Err(err).with_context(|| {
                format!("Failed to flush downloaded file {}", dest_path.display())
            });
        }
        Ok(total_written)
    }
}
