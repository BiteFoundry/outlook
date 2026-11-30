use std::{
    collections::{BTreeMap, HashSet},
    sync::atomic::Ordering,
};

use anyhow::Result;
use futures_util::stream::{self, StreamExt};

use super::{wire::GraphMailFolder, MAX_FOLDER_DEPTH, WELL_KNOWN_FOLDER_NAMES};
use crate::{
    graph::{
        client::{BatchSubRequest, BatchSubResponse, GraphListPage},
        GraphClient,
    },
    models::MailFolder,
};

impl GraphClient {
    /// Lists visible Outlook mail folders (`/me/mailFolders?$top=100&includeHiddenFolders=false`),
    /// resolves missing localized well-known folder mappings via a single best-effort `$batch`,
    /// and recursively fetches child folders (`childFolderCount > 0`) up to depth 6.
    pub async fn list_mail_folders(&self) -> Result<Vec<MailFolder>> {
        let (folders, _complete) = self.list_mail_folders_complete().await?;
        Ok(folders)
    }

    /// Like [`Self::list_mail_folders`], and also reports whether the whole tree was read.
    ///
    /// `complete == false` means a child-folder request failed (throttling, server error, an unreadable
    /// body, a failed next page) or the depth cap was hit, so the result may lack folders that still
    /// exist. Callers must then merge the result into the cache instead of replacing the cache with it.
    /// A `404` for a child listing is a legitimate absence (the parent was deleted mid-listing).
    pub async fn list_mail_folders_complete(&self) -> Result<(Vec<MailFolder>, bool)> {
        let mut complete = true;
        let mut next_url = Some("/me/mailFolders?$top=100&includeHiddenFolders=false".to_string());
        let mut folders = Vec::new();
        let mut seen_ids = HashSet::new();

        while let Some(url) = next_url {
            let page: GraphListPage<GraphMailFolder> = self.get_json(&url).await?;
            for raw in page.value {
                let folder = raw.into_mail_folder(true, None);
                if seen_ids.insert(folder.id.clone()) {
                    folders.push(folder);
                }
            }
            next_url = page.next_link;
        }

        self.resolve_missing_well_known_folders(&mut folders, &mut seen_ids)
            .await;

        // Recursively fetch child folders per tree level up to MAX_FOLDER_DEPTH (6).
        let mut expanded_ids = HashSet::new();
        let mut frontier: Vec<String> = folders
            .iter()
            .filter(|f| f.child_folder_count > 0)
            .map(|f| f.id.clone())
            .collect();

        for _depth in 0..MAX_FOLDER_DEPTH {
            frontier.retain(|id| expanded_ids.insert(id.clone()));
            if frontier.is_empty() {
                break;
            }
            let (next_frontier, level_complete, abort) = self
                .expand_child_folder_frontier(&frontier, &mut seen_ids, &mut folders)
                .await;
            if !level_complete {
                complete = false;
            }
            if abort {
                frontier.clear();
                break;
            }
            frontier = next_frontier;
        }
        if frontier.iter().any(|id| !expanded_ids.contains(id)) {
            // Depth cap reached with folders still waiting to be expanded.
            complete = false;
        }

        Ok((folders, complete))
    }

    async fn resolve_missing_well_known_folders(
        &self,
        folders: &mut Vec<MailFolder>,
        seen_ids: &mut HashSet<String>,
    ) {
        // In Microsoft Graph v1.0, `/me/mailFolders` omits `wellKnownName`. Resolve any missing
        // well-known folders via one best-effort `$batch` call so localized mailboxes map Sent/etc.
        let missing_wk: Vec<&str> = WELL_KNOWN_FOLDER_NAMES
            .iter()
            .copied()
            .filter(|wk| {
                !folders.iter().any(|f| {
                    f.well_known_name
                        .as_deref()
                        .is_some_and(|w| w.eq_ignore_ascii_case(wk))
                })
            })
            .collect();

        if missing_wk.is_empty() || self.batch_unsupported.load(Ordering::Relaxed) {
            return;
        }
        let wk_requests: Vec<BatchSubRequest> = missing_wk
            .iter()
            .enumerate()
            .map(|(idx, wk)| BatchSubRequest {
                id: idx.to_string(),
                method: "GET".to_string(),
                url: format!(
                    "/me/mailFolders/{wk}?$select=id,displayName,parentFolderId,childFolderCount,unreadItemCount,totalItemCount"
                ),
                body: None,
                headers: None,
            })
            .collect();

        match self.batch(&wk_requests).await {
            Ok(responses) => {
                for resp in responses {
                    if resp.status != 200 {
                        continue;
                    }
                    let Ok(idx) = resp.id.parse::<usize>() else {
                        continue;
                    };
                    let Some(&wk) = missing_wk.get(idx) else {
                        continue;
                    };
                    let Ok(raw) = serde_json::from_value::<GraphMailFolder>(resp.body) else {
                        continue;
                    };
                    if let Some(existing) = folders.iter_mut().find(|f| f.id == raw.id) {
                        existing.well_known_name = Some(wk.to_string());
                    } else {
                        let mut folder = raw.into_mail_folder(true, None);
                        folder.well_known_name = Some(wk.to_string());
                        if seen_ids.insert(folder.id.clone()) {
                            folders.push(folder);
                        }
                    }
                }
            }
            Err(err) if is_batch_fallback_status(&err) => {
                self.batch_unsupported.store(true, Ordering::Relaxed);
            }
            Err(_) => {}
        }
    }

    async fn expand_child_folder_frontier(
        &self,
        frontier: &[String],
        seen_ids: &mut HashSet<String>,
        folders: &mut Vec<MailFolder>,
    ) -> (Vec<String>, bool, bool) {
        let mut complete = true;
        let mut next_frontier = Vec::new();
        let use_parallel_fallback = if self.batch_unsupported.load(Ordering::Relaxed) {
            true
        } else {
            let requests: Vec<BatchSubRequest> = frontier
                .iter()
                .enumerate()
                .map(|(idx, folder_id)| BatchSubRequest {
                    id: idx.to_string(),
                    method: "GET".to_string(),
                    url: format!(
                        "/me/mailFolders/{}/childFolders?$top=100&includeHiddenFolders=false",
                        urlencoding::encode(folder_id)
                    ),
                    body: None,
                    headers: None,
                })
                .collect();

            match self.batch(&requests).await {
                Ok(responses) => {
                    let mut ordered: BTreeMap<usize, BatchSubResponse> = BTreeMap::new();
                    for resp in responses {
                        if let Ok(idx) = resp.id.parse::<usize>() {
                            ordered.insert(idx, resp);
                        }
                    }
                    if (0..frontier.len()).any(|idx| !ordered.contains_key(&idx)) {
                        // Graph answered the batch without a sub-response for some parent.
                        complete = false;
                    }
                    for (idx, resp) in ordered {
                        if !(200..300).contains(&resp.status) {
                            if resp.status != 404 {
                                complete = false;
                            }
                            continue;
                        }
                        let Some(parent_id) = frontier.get(idx) else {
                            continue;
                        };
                        let Ok(page) =
                            serde_json::from_value::<GraphListPage<GraphMailFolder>>(resp.body)
                        else {
                            complete = false;
                            continue;
                        };
                        if !self
                            .collect_child_folder_page(
                                page,
                                parent_id,
                                seen_ids,
                                folders,
                                &mut next_frontier,
                            )
                            .await
                        {
                            complete = false;
                        }
                    }
                    false
                }
                Err(err) if is_batch_fallback_status(&err) => {
                    self.batch_unsupported.store(true, Ordering::Relaxed);
                    true
                }
                Err(_) => return (Vec::new(), false, true),
            }
        };

        if use_parallel_fallback {
            let results: Vec<(String, Result<GraphListPage<GraphMailFolder>>)> =
                stream::iter(frontier.iter().cloned())
                    .map(|parent_id| async move {
                        let url = format!(
                            "/me/mailFolders/{}/childFolders?$top=100&includeHiddenFolders=false",
                            urlencoding::encode(&parent_id)
                        );
                        let res = self.get_json::<GraphListPage<GraphMailFolder>>(&url).await;
                        (parent_id, res)
                    })
                    .buffered(4)
                    .collect()
                    .await;
            for (parent_id, page_res) in results {
                if let Ok(page) = page_res {
                    if !self
                        .collect_child_folder_page(
                            page,
                            &parent_id,
                            seen_ids,
                            folders,
                            &mut next_frontier,
                        )
                        .await
                    {
                        complete = false;
                    }
                } else {
                    complete = false;
                }
            }
        }

        (next_frontier, complete, false)
    }

    async fn collect_child_folder_page(
        &self,
        initial_page: GraphListPage<GraphMailFolder>,
        parent_id: &str,
        seen_ids: &mut HashSet<String>,
        folders: &mut Vec<MailFolder>,
        next_frontier: &mut Vec<String>,
    ) -> bool {
        let mut page = initial_page;
        loop {
            for raw in page.value {
                let folder = raw.into_mail_folder(false, Some(parent_id));
                if seen_ids.insert(folder.id.clone()) {
                    if folder.child_folder_count > 0 {
                        next_frontier.push(folder.id.clone());
                    }
                    folders.push(folder);
                }
            }
            let Some(next_url) = page.next_link else {
                return true;
            };
            match self
                .get_json::<GraphListPage<GraphMailFolder>>(&next_url)
                .await
            {
                Ok(next_page) => page = next_page,
                Err(_) => return false,
            }
        }
    }
}

pub(super) fn is_batch_fallback_status(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    let detail = msg
        .split_once("): ")
        .map(|(_, tail)| tail)
        .unwrap_or(msg.as_str());
    detail.contains("404") || detail.contains("405")
}

pub(super) fn derive_well_known_folder_name(name: &str) -> Option<String> {
    let normalized = name.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "inbox" | "받은 편지함" | "받은편지함" => Some("inbox".to_string()),
        "sentitems" | "sent items" | "sent" | "보낸 편지함" | "보낸편지함" => {
            Some("sentitems".to_string())
        }
        "drafts" | "임시 보관함" | "임시보관함" => Some("drafts".to_string()),
        "archive" | "보관함" => Some("archive".to_string()),
        "deleteditems" | "deleted items" | "trash" | "지운 편지함" | "지운편지함" => {
            Some("deleteditems".to_string())
        }
        "junkemail" | "junk email" | "junk" | "정크 메일" | "정크메일" => {
            Some("junkemail".to_string())
        }
        _ => None,
    }
}

pub(super) fn normalize_folder_target(folder_id_or_wellknown: &str) -> Option<String> {
    let trimmed = folder_id_or_wellknown.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return None;
    }
    let mapped = match trimmed.to_ascii_lowercase().as_str() {
        "inbox" => "inbox",
        "sentitems" | "sent" => "sentitems",
        "drafts" => "drafts",
        "archive" => "archive",
        "deleteditems" | "trash" => "deleteditems",
        "junk" | "junkemail" => "junkemail",
        _ => trimmed,
    };
    Some(mapped.to_string())
}
