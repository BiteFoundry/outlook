use std::time::Duration;

use anyhow::{Context, Result};
use rand::Rng;
use reqwest::{Method, StatusCode};
use serde::{de::DeserializeOwned, Serialize};

use super::{
    MailActionUnconfirmed, RequestBody, MAX_RETRY_AFTER_SECS, MAX_THROTTLE_RETRIES,
    STANDARD_REQUEST_TIMEOUT,
};
use crate::graph::GraphClient;

impl GraphClient {
    pub async fn get_json<T: DeserializeOwned>(&self, path_or_url: &str) -> Result<T> {
        self.get_json_with_headers(path_or_url, &[]).await
    }

    /// Executes a Graph GET request with extra headers, including 401 refresh-retry and 429/502/503/504 backoff.
    pub async fn get_json_with_headers<T: DeserializeOwned>(
        &self,
        path_or_url: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<T> {
        let url = self.resolve_url(path_or_url);
        let owned_headers: Vec<(&str, String)> = extra_headers
            .iter()
            .map(|(k, v)| (*k, (*v).to_string()))
            .collect();
        let resp = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &owned_headers,
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        let bytes = resp
            .bytes()
            .await
            .context("Failed to read Graph response body")?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("Failed to deserialize Graph JSON ({url})"))
    }

    pub async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path_or_url: &str,
        body: &B,
    ) -> Result<T> {
        let url = self.resolve_url(path_or_url);
        let json_val = serde_json::to_value(body)?;
        let resp = self
            .execute_with_retry(
                Method::POST,
                &url,
                RequestBody::Json(json_val),
                &[],
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        let bytes = resp
            .bytes()
            .await
            .context("Failed to read Graph response body")?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("Failed to deserialize Graph JSON ({url})"))
    }

    pub async fn post_json_empty<B: Serialize + ?Sized>(
        &self,
        path_or_url: &str,
        body: &B,
    ) -> Result<()> {
        let url = self.resolve_url(path_or_url);
        let json_val = serde_json::to_value(body)?;
        self.execute_with_retry(
            Method::POST,
            &url,
            RequestBody::Json(json_val),
            &[],
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn post_mail_action(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<reqwest::Response> {
        self.execute_with_retry(
            Method::POST,
            &self.resolve_url(path),
            RequestBody::MailAction(body),
            &[],
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await
    }

    pub async fn patch_json<B: Serialize + ?Sized>(
        &self,
        path_or_url: &str,
        body: &B,
    ) -> Result<()> {
        let url = self.resolve_url(path_or_url);
        let json_val = serde_json::to_value(body)?;
        self.execute_with_retry(
            Method::PATCH,
            &url,
            RequestBody::Json(json_val),
            &[],
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    /// Executes a Graph PATCH request with JSON body and deserializes an optional JSON response (returning `None` on empty/204 body).
    /// `if_match` (an `@odata.etag` such as `W/"…"`) is sent verbatim as `If-Match`.
    pub async fn patch_json_optional<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path_or_url: &str,
        body: &B,
        if_match: Option<&str>,
    ) -> Result<Option<T>> {
        let url = self.resolve_url(path_or_url);
        let json_val = serde_json::to_value(body)?;
        let headers: Vec<(&str, String)> = if_match
            .map(|etag| ("If-Match", etag.to_string()))
            .into_iter()
            .collect();
        let resp = self
            .execute_with_retry(
                Method::PATCH,
                &url,
                RequestBody::Json(json_val),
                &headers,
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        let bytes = resp
            .bytes()
            .await
            .context("Failed to read Graph PATCH response body")?;
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(None);
        }
        let parsed = serde_json::from_slice(&bytes)
            .with_context(|| format!("Failed to deserialize Graph PATCH JSON ({url})"))?;
        Ok(Some(parsed))
    }

    pub async fn post_empty(&self, path_or_url: &str) -> Result<()> {
        let url = self.resolve_url(path_or_url);
        self.execute_with_retry(
            Method::POST,
            &url,
            RequestBody::Empty,
            &[],
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn delete_req(&self, path_or_url: &str) -> Result<()> {
        let url = self.resolve_url(path_or_url);
        self.execute_with_retry(
            Method::DELETE,
            &url,
            RequestBody::Empty,
            &[],
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn get_text(&self, path_or_url: &str) -> Result<String> {
        let url = self.resolve_url(path_or_url);
        let resp = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[],
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        resp.text()
            .await
            .context("Failed to read Graph text response")
    }

    pub(super) async fn execute_with_retry(
        &self,
        method: Method,
        url: &str,
        body: RequestBody,
        extra_headers: &[(&str, String)],
        use_bearer: bool,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        if use_bearer && !crate::graph::media::should_send_bearer(&self.config.graph_base_url, url)
        {
            let host = reqwest::Url::parse(url)
                .map_or_else(|_| url.to_string(), |u| u.origin().ascii_serialization());
            anyhow::bail!("Refusing to send Graph credentials to an unexpected host: {host}");
        }
        let mail_action = matches!(&body, RequestBody::MailAction(_));
        // A gateway error can arrive after Graph has applied a write.
        let replay_safe = method != Method::POST
            || match &body {
                RequestBody::Json(batch) if url.ends_with("/$batch") => {
                    batch["requests"].as_array().is_some_and(|requests| {
                        requests.iter().all(|request| request["method"] == "GET")
                    })
                }
                _ => false,
            };
        let mut unauthorized_retried = false;
        let mut throttle_attempt = 0usize;
        let mut transport_retried = false;

        loop {
            let mut token_used = None;
            let mut req = self.http.request(method.clone(), url).timeout(timeout);

            if use_bearer {
                let token = self.auth.valid_access_token().await?;
                req = req.bearer_auth(&token);
                token_used = Some(token);
            }

            for (name, val) in extra_headers {
                req = req.header(*name, val.as_str());
            }

            match &body {
                RequestBody::Empty | RequestBody::MailAction(None) => {}
                RequestBody::Json(val) | RequestBody::MailAction(Some(val)) => {
                    req = req.json(val);
                }
                RequestBody::Bytes { data, content_type } => {
                    if let Some(ct) = content_type {
                        req = req.header(reqwest::header::CONTENT_TYPE, ct.as_str());
                    }
                    req = req.body(data.to_vec());
                }
            }

            let resp = match req.send().await {
                Ok(r) => r,
                Err(err) => {
                    if method == Method::GET
                        && !transport_retried
                        && (err.is_connect() || err.is_timeout())
                    {
                        transport_retried = true;
                        let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                        tokio::time::sleep(Duration::from_millis(100 + jitter_ms)).await;
                        continue;
                    }
                    let uncertain = mail_action && !err.is_connect();
                    let error = crate::http::with_tls_hint(
                        anyhow::Error::new(err)
                            .context(format!("Graph HTTP request failed ({method} {url})")),
                    );
                    return Err(if uncertain {
                        error.context(MailActionUnconfirmed)
                    } else {
                        error
                    });
                }
            };
            let status = resp.status();

            if status == StatusCode::UNAUTHORIZED && use_bearer && !unauthorized_retried {
                unauthorized_retried = true;
                if let Some(failed_tok) = token_used.as_deref() {
                    if self.auth.is_refreshable().await {
                        self.auth.refresh_for_failed_token(failed_tok).await?;
                        continue;
                    } else if self.auth.refresh_for_failed_token(failed_tok).await.is_ok() {
                        continue;
                    }
                }
            }

            if (status == StatusCode::TOO_MANY_REQUESTS
                || (!mail_action
                    && replay_safe
                    && matches!(
                        status,
                        StatusCode::SERVICE_UNAVAILABLE
                            | StatusCode::BAD_GATEWAY
                            | StatusCode::GATEWAY_TIMEOUT
                    )))
                && throttle_attempt < MAX_THROTTLE_RETRIES
            {
                let delay_secs = parse_retry_after_secs(resp.headers(), throttle_attempt);
                throttle_attempt += 1;
                let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                tokio::time::sleep(
                    Duration::from_secs(delay_secs) + Duration::from_millis(jitter_ms),
                )
                .await;
                continue;
            }

            if !status.is_success() {
                let err_body = resp.text().await.unwrap_or_default();
                let detail = format_graph_error(status, &err_body);
                let error = anyhow::anyhow!(
                    "{}{method} {url}): {detail}",
                    crate::graph::GRAPH_API_ERROR_PREFIX
                );
                return Err(
                    if mail_action
                        && (status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT)
                    {
                        error.context(MailActionUnconfirmed)
                    } else {
                        error
                    },
                );
            }

            return Ok(resp);
        }
    }
}

pub(crate) fn graph_base_owns_url(graph_base_url: &str, url: &str) -> bool {
    if url.starts_with("/me/") {
        return !url.split(['/', '?']).any(|seg| seg == "..");
    }
    let (Ok(base), Ok(target)) = (
        reqwest::Url::parse(graph_base_url.trim_end_matches('/')),
        reqwest::Url::parse(url),
    ) else {
        return false;
    };
    target.scheme() == base.scheme()
        && target.host_str() == base.host_str()
        && target.port_or_known_default() == base.port_or_known_default()
        && target
            .path()
            .starts_with(&format!("{}/me/", base.path().trim_end_matches('/')))
}

pub(crate) fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap, attempt: usize) -> u64 {
    if let Some(raw) = headers.get(reqwest::header::RETRY_AFTER) {
        if let Ok(s) = raw.to_str() {
            if let Ok(secs) = s.trim().parse::<u64>() {
                return secs.clamp(1, MAX_RETRY_AFTER_SECS);
            }
        }
    }
    match attempt {
        0 => 1,
        1 => 2,
        _ => 4,
    }
}

fn format_graph_error(status: StatusCode, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(err) = val.get("error") {
            let code = err.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let msg = err.get("message").and_then(|v| v.as_str()).unwrap_or("");
            if !code.is_empty() || !msg.is_empty() {
                return format!("{status} [{code}] {msg}");
            }
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        status.to_string()
    } else {
        format!("{status} {trimmed}")
    }
}
