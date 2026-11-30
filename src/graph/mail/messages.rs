use std::{collections::HashSet, sync::atomic::Ordering};

use anyhow::{bail, Context, Result};
use futures_util::stream::{self, StreamExt};

use super::{
    folders::{is_batch_fallback_status, normalize_folder_target},
    wire::GraphMailMessage,
    MAIL_FULL_SELECT_FIELDS, MAIL_HEADER_SELECT_FIELDS,
};
use crate::{
    graph::{
        client::{BatchSubRequest, GraphDeltaPage, GraphListPage},
        GraphClient,
    },
    models::MailMessage,
};

#[derive(Debug, Clone)]
pub struct MailDeltaPage {
    pub upserted: Vec<MailMessage>,
    pub removed_ids: Vec<String>,
    pub next_link: Option<String>,
    pub delta_link: Option<String>,
}

pub(crate) struct FilteredMailPage {
    pub matched: Vec<MailMessage>,
    pub fetched: Vec<MailMessage>,
    pub has_more: Option<bool>,
    pub next_cursor: Option<String>,
}

pub(crate) struct RemoteSearchPage {
    pub messages: Vec<MailMessage>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

pub(crate) fn mail_list_first_page_url(folder_id: &str, top: usize, header_only: bool) -> String {
    let page_top = top.clamp(1, 100);
    let select_fields = if header_only {
        MAIL_HEADER_SELECT_FIELDS
    } else {
        MAIL_FULL_SELECT_FIELDS
    };
    let base_path = match normalize_folder_target(folder_id) {
        None => "/me/messages".to_string(),
        Some(folder) => {
            format!("/me/mailFolders/{}/messages", urlencoding::encode(&folder))
        }
    };
    format!("{base_path}?$top={page_top}&$orderby=receivedDateTime desc&$select={select_fields}")
}

pub(crate) fn initial_mail_delta_url(folder_id: &str) -> String {
    let base_path = match normalize_folder_target(folder_id) {
        None => "/me/messages/delta".to_string(),
        Some(folder) => format!(
            "/me/mailFolders/{}/messages/delta",
            urlencoding::encode(&folder)
        ),
    };
    format!("{base_path}?$select={MAIL_HEADER_SELECT_FIELDS}")
}

pub(crate) fn canonical_pagination_key(url: &str) -> &str {
    let trimmed = url.trim();
    if let Some(idx) = trimmed.find("/me/") {
        &trimmed[idx..]
    } else {
        trimmed
    }
}

pub(crate) fn canonical_delta_url_key(folder_id: &str, delta_or_next_link: Option<&str>) -> String {
    match delta_or_next_link.map(str::trim).filter(|s| !s.is_empty()) {
        Some(link) => canonical_pagination_key(link).to_string(),
        None => canonical_pagination_key(&initial_mail_delta_url(folder_id)).to_string(),
    }
}

impl GraphClient {
    /// Lists up to `top` mail messages in `folder_id` (or `"all"` for `/me/messages`).
    pub async fn list_mail_messages(
        &self,
        folder_id: &str,
        top: usize,
        header_only: bool,
    ) -> Result<Vec<MailMessage>> {
        if top == 0 {
            return Ok(Vec::new());
        }
        let mut messages = Vec::new();
        let mut next_link: Option<String> = None;

        loop {
            let remaining = top.saturating_sub(messages.len());
            if remaining == 0 {
                break;
            }
            let page_top = remaining.min(100);
            let (page_msgs, next) = self
                .list_mail_messages_page(folder_id, page_top, next_link.as_deref(), header_only)
                .await?;
            if page_msgs.is_empty() {
                break;
            }
            messages.extend(page_msgs);
            if messages.len() >= top || next.is_none() {
                break;
            }
            next_link = next;
        }

        if messages.len() > top {
            messages.truncate(top);
        }
        Ok(messages)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_mail_messages_filtered_paged(
        &self,
        folder_id: &str,
        unread_only: bool,
        flagged_only: bool,
        focused_only: bool,
        limit: usize,
        header_only: bool,
        scope: &str,
        start: Option<(usize, String)>,
        max_pages: Option<usize>,
    ) -> Result<FilteredMailPage> {
        if limit == 0 {
            return Ok(FilteredMailPage {
                matched: Vec::new(),
                fetched: Vec::new(),
                has_more: Some(false),
                next_cursor: None,
            });
        }
        let mut matched = Vec::with_capacity(limit);
        let mut fetched = Vec::new();
        let mut seen_urls = HashSet::new();
        let normalized_folder = normalize_folder_target(folder_id);
        let page_size = if unread_only || flagged_only || focused_only {
            limit.clamp(25, 100)
        } else {
            limit.min(100)
        };
        let (mut skip, mut url) = match start {
            Some((s, u)) => (s, u),
            None => (
                0,
                mail_list_first_page_url(folder_id, page_size, header_only),
            ),
        };
        seen_urls.insert(canonical_pagination_key(&url).to_string());
        let mut pages = 0usize;

        loop {
            let page_url = url;
            let (page_msgs, next) = self
                .list_mail_messages_page(folder_id, page_size, Some(&page_url), header_only)
                .await?;
            pages += 1;

            let mut normalized_items = Vec::with_capacity(page_msgs.len());
            for mut msg in page_msgs {
                if msg.folder_id.is_none() {
                    if let Some(ref fid) = normalized_folder {
                        msg.folder_id = Some(fid.clone());
                    }
                }
                normalized_items.push(msg);
            }
            fetched.extend(normalized_items.iter().cloned());

            if skip < normalized_items.len() {
                for (i, msg) in normalized_items[skip..].iter().enumerate() {
                    let matches = (!unread_only || !msg.is_read)
                        && (!flagged_only || msg.flagged)
                        && (!focused_only || msg.is_focused());
                    if matches {
                        if matched.len() < limit {
                            matched.push(msg.clone());
                        } else {
                            return Ok(FilteredMailPage {
                                matched,
                                fetched,
                                has_more: Some(true),
                                next_cursor: Some(format!("g:{scope}:{}|{page_url}", skip + i)),
                            });
                        }
                    }
                }
            }

            let next_trimmed = next.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

            if matched.len() == limit {
                return match next_trimmed {
                    Some(next_url) => Ok(FilteredMailPage {
                        matched,
                        fetched,
                        has_more: None,
                        next_cursor: Some(format!("g:{scope}:0|{next_url}")),
                    }),
                    None => Ok(FilteredMailPage {
                        matched,
                        fetched,
                        has_more: Some(false),
                        next_cursor: None,
                    }),
                };
            }

            let Some(next_url) = next_trimmed else {
                return Ok(FilteredMailPage {
                    matched,
                    fetched,
                    has_more: Some(false),
                    next_cursor: None,
                });
            };

            if max_pages == Some(pages) {
                return Ok(FilteredMailPage {
                    matched,
                    fetched,
                    has_more: None,
                    next_cursor: Some(format!("g:{scope}:0|{next_url}")),
                });
            }

            let key = canonical_pagination_key(&next_url).to_string();
            if !seen_urls.insert(key) {
                bail!("Cyclic or repeated @odata.nextLink detected during mail list: {next_url}");
            }
            url = next_url;
            skip = 0;
        }
    }

    /// Fetches a single page of mail messages with `@odata.nextLink` pagination support.
    pub async fn list_mail_messages_page(
        &self,
        folder_id: &str,
        top: usize,
        next_link: Option<&str>,
        header_only: bool,
    ) -> Result<(Vec<MailMessage>, Option<String>)> {
        let trimmed_next = next_link.map(str::trim).filter(|s| !s.is_empty());
        if top == 0 && trimmed_next.is_none() {
            return Ok((Vec::new(), None));
        }

        let url = match trimmed_next {
            Some(link) => link.to_string(),
            None => mail_list_first_page_url(folder_id, top, header_only),
        };

        let page: GraphListPage<GraphMailMessage> = self.get_json(&url).await?;
        let messages = page
            .value
            .into_iter()
            .map(|raw| raw.into_mail_message(!header_only))
            .collect();
        Ok((messages, page.next_link))
    }

    /// Fetches a single page of `/messages/delta` headers (never full bodies) so callers can
    /// stream large folders page-by-page without holding all pages in RAM.
    pub async fn delta_mail_messages_page(
        &self,
        folder_id: &str,
        delta_or_next_link: Option<&str>,
        top: usize,
    ) -> Result<MailDeltaPage> {
        let url = match delta_or_next_link.map(str::trim).filter(|s| !s.is_empty()) {
            Some(link) => link.to_string(),
            None => initial_mail_delta_url(folder_id),
        };

        let page_size = if top == 0 { 50 } else { top.min(100) };
        let prefer_val = format!("odata.maxpagesize={page_size}");
        let headers = [("Prefer", prefer_val.as_str())];

        let page: GraphDeltaPage<serde_json::Value> =
            self.get_json_with_headers(&url, &headers).await?;
        let mut upserted = Vec::with_capacity(page.value.len());
        let mut removed_ids = Vec::new();
        for val in page.value {
            if val.get("@removed").is_some() {
                if let Some(id) = val.get("id").and_then(|v| v.as_str()) {
                    removed_ids.push(id.to_string());
                }
            } else {
                let raw: GraphMailMessage = serde_json::from_value(val)
                    .context("Failed to deserialize Graph mail delta item")?;
                upserted.push(raw.into_mail_message(false));
            }
        }
        let next_link = page
            .next_link
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let delta_link = page
            .delta_link
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(MailDeltaPage {
            upserted,
            removed_ids,
            next_link,
            delta_link,
        })
    }

    /// Synchronizes mail message changes via `/messages/delta`, returning
    /// `(upserted_messages, removed_ids, new_delta_link)`. Follows all valid `@odata.nextLink`
    /// pages to the terminal `@odata.deltaLink` while guarding against cyclic or repeated links.
    pub async fn delta_mail_messages(
        &self,
        folder_id: &str,
        delta_or_next_link: Option<&str>,
        top: usize,
    ) -> Result<(Vec<MailMessage>, Vec<String>, Option<String>)> {
        let mut next_url = delta_or_next_link
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut seen_urls = HashSet::new();
        seen_urls.insert(canonical_delta_url_key(folder_id, next_url.as_deref()));

        let mut upserted = Vec::new();
        let mut removed_ids = Vec::new();
        let mut new_delta_link = None;

        loop {
            let page = self
                .delta_mail_messages_page(folder_id, next_url.as_deref(), top)
                .await?;
            upserted.extend(page.upserted);
            removed_ids.extend(page.removed_ids);

            if page.delta_link.is_some() {
                new_delta_link = page.delta_link;
                break;
            }
            let Some(next) = page.next_link else {
                break;
            };
            let key = canonical_pagination_key(&next).to_string();
            if !seen_urls.insert(key) {
                bail!("Cyclic or repeated @odata.nextLink detected during mail delta sync: {next}");
            }
            next_url = Some(next);
        }

        Ok((upserted, removed_ids, new_delta_link))
    }

    /// Fetches a full mail message with `$expand=attachments`, setting `body_loaded = true`.
    pub async fn get_mail_message(&self, message_id: &str) -> Result<MailMessage> {
        let path = format!(
            "/me/messages/{}?$expand=attachments",
            urlencoding::encode(message_id.trim())
        );
        let raw: GraphMailMessage = self.get_json(&path).await?;
        Ok(raw.into_mail_message(true))
    }

    /// Fetches full bodies and expanded attachments for multiple messages via `POST /$batch` (chunked by 20).
    pub async fn batch_get_mail_messages(
        &self,
        message_ids: &[String],
    ) -> Result<Vec<MailMessage>> {
        let mut seen = std::collections::HashSet::new();
        let mut unique_ids = Vec::new();
        for id in message_ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                unique_ids.push(trimmed.to_string());
            }
        }
        if unique_ids.is_empty() {
            return Ok(Vec::new());
        }

        let requests: Vec<BatchSubRequest> = unique_ids
            .iter()
            .enumerate()
            .map(|(idx, id)| BatchSubRequest {
                id: idx.to_string(),
                method: "GET".to_string(),
                url: format!(
                    "/me/messages/{}?$select={MAIL_FULL_SELECT_FIELDS}&$expand=attachments",
                    urlencoding::encode(id)
                ),
                body: None,
                headers: None,
            })
            .collect();

        let responses = if self.batch_unsupported.load(Ordering::Relaxed) {
            None
        } else {
            match self.batch(&requests).await {
                Ok(resps) => Some(resps),
                Err(err) if is_batch_fallback_status(&err) => {
                    self.batch_unsupported.store(true, Ordering::Relaxed);
                    None
                }
                Err(err) => return Err(err),
            }
        };

        if let Some(responses) = responses {
            let mut by_idx: std::collections::BTreeMap<usize, MailMessage> =
                std::collections::BTreeMap::new();
            for resp in responses {
                let Ok(idx) = resp.id.parse::<usize>() else {
                    continue;
                };
                if !(200..300).contains(&resp.status) {
                    continue;
                }
                if let Ok(raw) = serde_json::from_value::<GraphMailMessage>(resp.body) {
                    by_idx.insert(idx, raw.into_mail_message(true));
                }
            }
            return Ok(by_idx.into_values().collect());
        }

        let results: Vec<Result<MailMessage>> = stream::iter(unique_ids)
            .map(|id| async move { self.get_mail_message(&id).await })
            .buffered(4)
            .collect()
            .await;
        Ok(results.into_iter().filter_map(Result::ok).collect())
    }

    /// Searches remote mailbox via `/me/messages?$search="..."` (or scoped to
    /// `/me/mailFolders/{folder_id}/messages?$search="..."` when `folder_id` is given)
    /// with `ConsistencyLevel: eventual`.
    pub async fn search_mail_remote_in_folder(
        &self,
        query: &str,
        folder_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MailMessage>> {
        Ok(self
            .search_mail_remote_paged(query, folder_id, limit, "", None)
            .await?
            .messages)
    }

    pub(crate) async fn search_mail_remote_paged(
        &self,
        query: &str,
        folder_id: Option<&str>,
        limit: usize,
        scope: &str,
        start: Option<(usize, String)>,
    ) -> Result<RemoteSearchPage> {
        let q = query.trim();
        if limit == 0 || q.is_empty() {
            return Ok(RemoteSearchPage {
                messages: Vec::new(),
                has_more: false,
                next_cursor: None,
            });
        }
        let normalized_folder = folder_id.and_then(normalize_folder_target);
        let (mut skip, mut url) = match start {
            Some((s, u)) => (s, u),
            None => {
                let escaped = q.replace('\\', "\\\\").replace('"', "\\\"");
                let search_val = format!("\"{escaped}\"");
                let top = limit.min(50);
                let base_path = match normalized_folder.as_deref() {
                    Some(fid) => format!("/me/mailFolders/{}/messages", urlencoding::encode(fid)),
                    None => "/me/messages".to_string(),
                };
                (
                    0,
                    format!(
                        "{base_path}?$search={}&$top={top}&$select={MAIL_HEADER_SELECT_FIELDS}",
                        urlencoding::encode(&search_val)
                    ),
                )
            }
        };
        let mut messages = Vec::new();
        let headers = [("ConsistencyLevel", "eventual")];
        let mut seen_urls = HashSet::new();
        seen_urls.insert(canonical_pagination_key(&url).to_string());

        loop {
            let page_url = url;
            let page: GraphListPage<GraphMailMessage> =
                self.get_json_with_headers(&page_url, &headers).await?;
            let next = page
                .next_link
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            if skip < page.value.len() {
                for (i, raw) in page.value.into_iter().skip(skip).enumerate() {
                    if messages.len() == limit {
                        return Ok(RemoteSearchPage {
                            messages,
                            has_more: true,
                            next_cursor: Some(format!("g:{scope}:{}|{page_url}", skip + i)),
                        });
                    }
                    let mut msg = raw.into_mail_message(false);
                    if msg.folder_id.is_none() {
                        if let Some(ref fid) = normalized_folder {
                            msg.folder_id = Some(fid.clone());
                        }
                    }
                    messages.push(msg);
                }
            }

            let Some(next_url) = next else {
                return Ok(RemoteSearchPage {
                    messages,
                    has_more: false,
                    next_cursor: None,
                });
            };

            if messages.len() == limit {
                return Ok(RemoteSearchPage {
                    messages,
                    has_more: true,
                    next_cursor: Some(format!("g:{scope}:0|{next_url}")),
                });
            }

            let key = canonical_pagination_key(&next_url).to_string();
            if !seen_urls.insert(key) {
                bail!("Cyclic or repeated @odata.nextLink detected during mail search: {next_url}");
            }
            url = next_url;
            skip = 0;
        }
    }

    /// Searches remote mailbox via `/me/messages?$search="..."` with `ConsistencyLevel: eventual`.
    pub async fn search_mail_remote(&self, query: &str, limit: usize) -> Result<Vec<MailMessage>> {
        self.search_mail_remote_in_folder(query, None, limit).await
    }
}
