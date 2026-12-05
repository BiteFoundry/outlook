//! Mail HTTP API route handlers (`/v1/mail/*`).

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    Json,
};
use serde_json::{json, Value};

use super::{
    anyhow_api_error, map_graph_error, resolve_mail_folder_for_api, with_storage, ApiError,
    AppState, AttachmentDownloadBody, ForwardMailBody, MailMessagesQuery, MailSearchQuery,
    OfflineQuery, PatchMailBody, RefreshOfflineQuery, ReplyMailBody, SendMailBody,
};
use crate::{
    cli,
    models::{MailMessage, OutgoingMail},
    resolver,
};

pub(super) async fn list_mail_folders(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RefreshOfflineQuery>,
) -> Result<Json<Value>, ApiError> {
    let ttl = cli::cli_cache_ttl_secs(&state.config);
    let (cached, fresh) = with_storage(&state.storage, move |s| {
        let folders = s.list_mail_folders()?;
        let is_fresh = cli::is_cursor_fresh(s, &["cli:mail_folders"], ttl);
        Ok((folders, is_fresh))
    })
    .await
    .map_err(anyhow_api_error)?;
    let mut partial = false;
    let folders = if !query.offline && (query.refresh || cached.is_empty() || !fresh) {
        let (fetched, complete) = match state.graph.list_mail_folders_complete().await {
            Ok(f) => f,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        partial = !complete;
        with_storage(&state.storage, move |s| {
            s.store_mail_folder_listing(&fetched, complete)?;
            if complete {
                cli::record_cli_sync_cursor(s, "cli:mail_folders");
            }
            s.list_mail_folders()
        })
        .await
        .map_err(anyhow_api_error)?
    } else {
        cached
    };
    let mut out = json!({ "folders": folders });
    if partial {
        out["warnings"] = json!([cli::PARTIAL_FOLDERS_WARNING]);
    }
    Ok(Json(out))
}

pub(super) async fn list_mail_messages(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MailMessagesQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = cli::clamp_limit(query.limit.unwrap_or(30));
    let has_filter = query.unread || query.flagged || query.focused;
    let folder_arg = query
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("inbox");
    let mut resolved_folder =
        resolve_mail_folder_for_api(&state, folder_arg, query.offline).await?;
    let folder_id = resolved_folder.id.clone();

    let ttl = cli::cli_cache_ttl_secs(&state.config);
    let fid_for_read = folder_id.clone();
    let unread = query.unread;
    let flagged = query.flagged;
    let focused = query.focused;
    let (cached, has_any_cached, fresh) = with_storage(&state.storage, move |s| {
        let is_fresh = cli::mail_cache_fresh(s, &fid_for_read, ttl);
        let has_any = !s.list_mail_summaries(Some(&fid_for_read), 1)?.is_empty();
        let msgs = s.list_mail_messages(Some(&fid_for_read), unread, flagged, focused, limit)?;
        Ok((msgs, has_any, is_fresh))
    })
    .await
    .map_err(anyhow_api_error)?;

    // `has_more` is known only for a live filtered scan; `sync_complete` turns false only when a first
    // folder sync stopped at the interactive page budget.
    let mut has_more: Option<bool> = None;
    let mut sync_complete = true;
    let messages = if !query.offline && (query.refresh || !has_any_cached || !fresh) {
        if has_filter {
            let page = match state
                .graph
                .list_mail_messages_filtered_paged(
                    &resolved_folder.id,
                    unread,
                    flagged,
                    focused,
                    limit,
                    true,
                    "",
                    None,
                    Some(cli::FILTER_SCAN_MAX_PAGES),
                )
                .await
            {
                Ok(res) => res,
                Err(err) if resolver::is_graph_not_found_error(&err) => {
                    match resolver::refresh_mail_folder_after_not_found(
                        &state.graph,
                        &state.storage,
                        folder_arg,
                        &resolved_folder.id,
                    )
                    .await
                    {
                        Ok(Some(new_folder)) => {
                            resolved_folder = new_folder;
                            match state
                                .graph
                                .list_mail_messages_filtered_paged(
                                    &resolved_folder.id,
                                    unread,
                                    flagged,
                                    focused,
                                    limit,
                                    true,
                                    "",
                                    None,
                                    Some(cli::FILTER_SCAN_MAX_PAGES),
                                )
                                .await
                            {
                                Ok(res) => res,
                                Err(retry_err) => {
                                    return Err(map_graph_error(&state.graph, retry_err).await);
                                }
                            }
                        }
                        Ok(None) => return Err(map_graph_error(&state.graph, err).await),
                        Err(refresh_err) => {
                            return Err(map_graph_error(&state.graph, refresh_err).await);
                        }
                    }
                }
                Err(err) => return Err(map_graph_error(&state.graph, err).await),
            };
            has_more = page.has_more;
            let (matched, fetched) = (page.matched, page.fetched);
            with_storage(&state.storage, move |s| {
                s.upsert_mail_messages(&fetched)?;
                Ok(matched
                    .into_iter()
                    .map(|m| s.get_mail_message(&m.id).ok().flatten().unwrap_or(m))
                    .collect())
            })
            .await
            .map_err(anyhow_api_error)?
        } else {
            let outcome = match crate::sync::sync_mail_folder_for_listing(
                &resolved_folder.id,
                &state.graph,
                &state.storage,
                limit,
            )
            .await
            {
                Ok(o) => o,
                Err(err) if resolver::is_graph_not_found_error(&err) => {
                    match resolver::refresh_mail_folder_after_not_found(
                        &state.graph,
                        &state.storage,
                        folder_arg,
                        &resolved_folder.id,
                    )
                    .await
                    {
                        Ok(Some(new_folder)) => {
                            resolved_folder = new_folder;
                            match crate::sync::sync_mail_folder_for_listing(
                                &resolved_folder.id,
                                &state.graph,
                                &state.storage,
                                limit,
                            )
                            .await
                            {
                                Ok(o) => o,
                                Err(retry_err) => {
                                    return Err(map_graph_error(&state.graph, retry_err).await);
                                }
                            }
                        }
                        Ok(None) => return Err(map_graph_error(&state.graph, err).await),
                        Err(refresh_err) => {
                            return Err(map_graph_error(&state.graph, refresh_err).await);
                        }
                    }
                }
                Err(err) => return Err(map_graph_error(&state.graph, err).await),
            };
            sync_complete = outcome.complete;
            let fid_for_store = outcome.folder_id;
            with_storage(&state.storage, move |s| {
                cli::record_cli_sync_cursor(s, &format!("cli:mail:{fid_for_store}"));
                s.list_mail_messages(Some(&fid_for_store), false, false, false, limit)
            })
            .await
            .map_err(anyhow_api_error)?
        }
    } else {
        cached
    };

    Ok(Json(cli::with_sync_complete_marker(
        json!({
            "folder": resolved_folder,
            "messages": messages,
            "has_more": has_more,
        }),
        sync_complete,
    )))
}

pub(super) async fn get_mail_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<OfflineQuery>,
) -> Result<Json<Value>, ApiError> {
    let msg: MailMessage = if query.offline {
        let id_owned = id.clone();
        with_storage(&state.storage, move |s| s.get_mail_message(&id_owned))
            .await
            .map_err(anyhow_api_error)?
            .ok_or_else(|| ApiError::not_found(format!("mail message not found in cache: {id}")))?
    } else {
        let fetched = match state.graph.get_mail_message(&id).await {
            Ok(m) => m,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let fetched_clone = fetched.clone();
        let _ = with_storage(&state.storage, move |s| {
            s.upsert_mail_messages(std::slice::from_ref(&fetched_clone))?;
            Ok(())
        })
        .await;
        fetched
    };
    Ok(Json(json!({ "message": msg })))
}

pub(super) async fn send_mail(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SendMailBody>,
) -> Result<Json<Value>, ApiError> {
    let to: Vec<String> = body
        .to
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if to.is_empty() {
        return Err(ApiError::bad_request("to must not be empty"));
    }
    if body.subject.trim().is_empty() {
        return Err(ApiError::bad_request("subject must not be empty"));
    }
    if body.markdown.trim().is_empty() {
        return Err(ApiError::bad_request("markdown/body must not be empty"));
    }

    let importance = body
        .importance
        .as_deref()
        .map(|v| {
            cli::normalize_mail_importance(v)
                .map(str::to_string)
                .map_err(|e| ApiError::bad_request(format!("{e:#}")))
        })
        .transpose()?;

    let mut attachments = Vec::with_capacity(body.attachments.len());
    for raw in &body.attachments {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        if !p.exists() || !p.is_file() {
            return Err(ApiError::bad_request(format!(
                "attachment file does not exist on host: {}",
                p.display()
            )));
        }
        attachments.push(p);
    }

    let body_html = crate::parser::compile_outgoing_mail_html(&body.markdown, &[], None);
    let mail = OutgoingMail {
        subject: body.subject.clone(),
        body_html,
        body_markdown: Some(body.markdown),
        to: to.clone(),
        cc: body.cc,
        bcc: body.bcc,
        importance,
        attachments,
        inline_images: Vec::new(),
        in_reply_to_id: None,
        reply_all: false,
        forward_of_id: None,
        draft_id: None,
        save_to_sent_items: body.save_to_sent_items,
    };
    if let Err(err) = state.graph.send_mail(&mail).await {
        return Err(map_graph_error(&state.graph, err).await);
    }

    Ok(Json(json!({
        "ok": true,
        "to": to,
        "subject": body.subject,
    })))
}

pub(super) async fn reply_mail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ReplyMailBody>,
) -> Result<Json<Value>, ApiError> {
    if body.markdown.trim().is_empty() {
        return Err(ApiError::bad_request("markdown/body must not be empty"));
    }
    let html = crate::parser::compile_outgoing_mail_html(&body.markdown, &[], None);
    if let Err(err) = state.graph.reply_mail(&id, &html, body.reply_all).await {
        return Err(map_graph_error(&state.graph, err).await);
    }

    Ok(Json(json!({
        "ok": true,
        "message_id": id,
        "reply_all": body.reply_all,
    })))
}

pub(super) async fn forward_mail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ForwardMailBody>,
) -> Result<Json<Value>, ApiError> {
    let to: Vec<String> = body
        .to
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if to.is_empty() {
        return Err(ApiError::bad_request("to must not be empty"));
    }
    let html = if body.markdown.trim().is_empty() {
        String::new()
    } else {
        crate::parser::compile_outgoing_mail_html(&body.markdown, &[], None)
    };
    if let Err(err) = state.graph.forward_mail(&id, &to, &html).await {
        return Err(map_graph_error(&state.graph, err).await);
    }

    Ok(Json(json!({
        "ok": true,
        "message_id": id,
        "to": to,
    })))
}

pub(super) async fn patch_mail_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<PatchMailBody>,
) -> Result<Json<Value>, ApiError> {
    let dest_query = body
        .destination_folder_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if body.is_read.is_none() && body.flagged.is_none() && dest_query.is_none() {
        return Err(ApiError::bad_request(
            "at least one of is_read, flagged, or destination_folder_id must be provided",
        ));
    }

    if body.is_read.is_some() || body.flagged.is_some() {
        if let Err(err) = state
            .graph
            .update_mail_flags(&id, body.is_read, body.flagged)
            .await
        {
            return Err(map_graph_error(&state.graph, err).await);
        }
    }

    let id_for_cache = id.clone();
    let is_read_val = body.is_read;
    let flagged_val = body.flagged;
    let _ = with_storage(&state.storage, move |s| {
        if let Some(r) = is_read_val {
            s.set_mail_read_local(&id_for_cache, r)?;
        }
        if let Some(f) = flagged_val {
            s.set_mail_flagged_local(&id_for_cache, f)?;
        }
        Ok(())
    })
    .await;

    let moved_result = if let Some(dest) = dest_query {
        let folder = resolve_mail_folder_for_api(&state, dest, false).await?;
        let (moved, attachments_expanded) = match state
            .graph
            .move_mail_message_with_meta(&id, &folder.id)
            .await
        {
            Ok(m) => m,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let moved_clone = moved.clone();
        let old_id_clone = id.clone();
        let persisted = with_storage(&state.storage, move |s| {
            s.replace_moved_mail_local_ex(&old_id_clone, &moved_clone, attachments_expanded)
        })
        .await
        .unwrap_or(moved);
        Some((persisted, folder.id))
    } else {
        None
    };

    Ok(Json(json!({
        "ok": true,
        "message_id": moved_result.as_ref().map(|(m, _)| m.id.as_str()).unwrap_or(&id),
        "is_read": body.is_read,
        "flagged": body.flagged,
        "moved": moved_result.as_ref().map(|(m, folder_id)| json!({
            "id": m.id,
            "folder_id": m.folder_id.as_deref().unwrap_or(folder_id.as_str()),
        })),
    })))
}

pub(super) async fn delete_mail_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if let Err(err) = state.graph.delete_mail_message(&id).await {
        return Err(map_graph_error(&state.graph, err).await);
    }
    let id_clone = id.clone();
    let _ = with_storage(&state.storage, move |s| {
        s.delete_mail_messages_by_ids(&[id_clone])?;
        Ok(())
    })
    .await;
    Ok(Json(json!({
        "ok": true,
        "message_id": id,
    })))
}

pub(super) async fn download_mail_attachment(
    State(state): State<Arc<AppState>>,
    Path((id, att_id)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let parsed: AttachmentDownloadBody = if body.iter().all(u8::is_ascii_whitespace) {
        AttachmentDownloadBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request(format!("invalid JSON body: {e}")))?
    };

    let dest_dir = parsed
        .out_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| state.config.resolved_download_dir());

    let downloaded = match state
        .graph
        .download_mail_attachment_by_id(&id, &att_id, &dest_dir)
        .await
    {
        Ok(d) => d,
        Err(err) => return Err(map_graph_error(&state.graph, err).await),
    };

    Ok(Json(json!({
        "ok": true,
        "path": downloaded.path,
        "file_name": downloaded.file_name,
        "bytes_written": downloaded.bytes_written,
    })))
}

pub(super) async fn search_mail(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MailSearchQuery>,
) -> Result<Json<Value>, ApiError> {
    let q = query.q.trim().to_string();
    if q.is_empty() {
        return Err(ApiError::bad_request("q must not be empty"));
    }
    let limit = cli::clamp_limit(query.limit.unwrap_or(30));
    let folder_filter = match query
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(f) => Some(
            resolve_mail_folder_for_api(&state, f, !query.remote)
                .await?
                .id,
        ),
        None => None,
    };

    let q_clone = q.clone();
    let folder_clone = folder_filter.clone();
    let hits = with_storage(&state.storage, move |s| {
        s.search_mail(&q_clone, folder_clone.as_deref(), limit)
    })
    .await
    .map_err(anyhow_api_error)?;

    let remote = if query.remote {
        let msgs = match state
            .graph
            .search_mail_remote_in_folder(&q, folder_filter.as_deref(), limit)
            .await
        {
            Ok(m) => m,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let msgs_clone = msgs.clone();
        let _ = with_storage(&state.storage, move |s| {
            s.upsert_mail_messages(&msgs_clone)?;
            Ok(())
        })
        .await;
        msgs
    } else {
        Vec::new()
    };

    Ok(Json(json!({
        "query": q,
        "hits": hits,
        "remote": remote,
    })))
}
