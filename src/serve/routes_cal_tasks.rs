//! Calendar, Microsoft To Do, and Contacts HTTP API route handlers
//! (`/v1/calendar/*`, `/v1/todo/*`, `/v1/contacts`).

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use serde_json::{json, Value};

use super::{
    anyhow_api_error, if_match_header, map_graph_error, map_resolve_error,
    resolve_todo_list_for_api, with_storage, ApiError, AppState, CalendarEventsQuery,
    ContactsQuery, CreateCalendarEventBody, CreateTodoTaskBody, DeleteTodoTaskQuery, OfflineQuery,
    PatchCalendarEventBody, PatchTodoTaskBody, RefreshOfflineQuery, RsvpEventBody, TodoTasksQuery,
};
use crate::{
    cli,
    graph::calendar::{CalendarEditTime, CalendarEventEdit},
    models::{OutgoingEvent, OutgoingTodoTask},
    resolver,
    storage::CalendarEventLookup,
};

// ---------------------------------------------------------------------------
// Calendar handlers
// ---------------------------------------------------------------------------

pub(super) async fn list_calendar_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<CalendarEventsQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = cli::clamp_limit(query.limit.unwrap_or(50));
    let (start_iso, end_iso) = cli::default_calendar_window(
        query.from.as_deref(),
        query.to.as_deref(),
        query.days.unwrap_or(7),
    )
    .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;

    let window_key = cli::calendar_window_key(&start_iso, &end_iso);
    let ttl = cli::cli_cache_ttl_secs(&state.config);
    let key = window_key.clone();
    let window_fresh = !query.refresh
        && with_storage(&state.storage, move |s| {
            Ok(cli::is_cursor_fresh(s, &[key.as_str()], ttl))
        })
        .await
        .unwrap_or(false);
    let events = if query.offline || window_fresh {
        let start_filter = start_iso.clone();
        let end_filter = end_iso.clone();
        with_storage(&state.storage, move |s| {
            s.list_calendar_events(Some(&start_filter), Some(&end_filter), limit)
        })
        .await
        .map_err(anyhow_api_error)?
    } else {
        let (fetched, reached_end) = match state
            .graph
            .list_calendar_view_complete(&start_iso, &end_iso, limit)
            .await
        {
            Ok(ev) => ev,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let fetched_clone = fetched.clone();
        let s_iso = start_iso.clone();
        let e_iso = end_iso.clone();
        let _ = with_storage(&state.storage, move |s| {
            if reached_end {
                s.replace_calendar_events_in_window(&s_iso, &e_iso, &fetched_clone)?;
                cli::record_cli_sync_cursor(s, &window_key);
                Ok(())
            } else {
                s.upsert_calendar_events(&fetched_clone)
            }
        })
        .await;
        fetched
    };

    Ok(Json(json!({
        "start": start_iso,
        "end": end_iso,
        "events": events,
    })))
}

pub(super) async fn get_calendar_event(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<OfflineQuery>,
) -> Result<Json<Value>, ApiError> {
    let event = if query.offline {
        let id_for_db = id.clone();
        let lookup = with_storage(&state.storage, move |s| {
            s.lookup_calendar_event_for_query(&id_for_db, 10_000)
        })
        .await
        .map_err(anyhow_api_error)?;
        match lookup {
            CalendarEventLookup::Exact(event) => event,
            CalendarEventLookup::Candidates(events) => {
                resolver::resolve_calendar_event_from_slice(&events, &id)
                    .map_err(map_resolve_error)?
            }
        }
    } else {
        let fetched = match state.graph.get_calendar_event(&id).await {
            Ok(ev) => ev,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let fetched_clone = fetched.clone();
        let _ = with_storage(&state.storage, move |s| {
            s.upsert_calendar_events(std::slice::from_ref(&fetched_clone))
        })
        .await;
        fetched
    };
    Ok(Json(json!({ "event": event })))
}

pub(super) async fn patch_calendar_event(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PatchCalendarEventBody>,
) -> Result<Json<Value>, ApiError> {
    let time = |raw: Option<&str>| {
        raw.map(CalendarEditTime::parse)
            .transpose()
            .map_err(|e| ApiError::bad_request(format!("{e:#}")))
    };
    let (start, end) = (time(body.start.as_deref())?, time(body.end.as_deref())?);
    let body_html = cli::draft_edit_html(body.markdown.as_deref(), None);
    let edit = CalendarEventEdit {
        subject: body.subject.as_deref(),
        start: start.as_ref(),
        end: end.as_ref(),
        location: body.location.as_deref(),
        body_html: body_html.as_deref(),
        if_match: if_match_header(&headers)?,
    };
    if edit.is_empty() {
        return Err(ApiError::bad_request(
            "Provide subject, start, end, location, or body to update.",
        ));
    }
    let updated = match state.graph.edit_calendar_event(&id, &edit).await {
        Ok(ev) => ev,
        Err(err) => return Err(map_graph_error(&state.graph, err).await),
    };
    let cached = updated.clone();
    let _ = with_storage(&state.storage, move |s| s.upsert_calendar_events(&[cached])).await;
    Ok(Json(json!({ "ok": true, "event": updated })))
}

pub(super) async fn create_calendar_event(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateCalendarEventBody>,
) -> Result<Json<Value>, ApiError> {
    if body.subject.trim().is_empty() {
        return Err(ApiError::bad_request("subject must not be empty"));
    }
    let (start_iso, end_iso, time_zone) = crate::graph::calendar::resolve_new_event_times(
        &body.start_iso,
        &body.end_iso,
        body.is_all_day,
        body.time_zone.as_deref(),
    )
    .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let body_html = body
        .markdown
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|md| crate::parser::compile_outgoing_mail_html(md, &[], None));

    let outgoing = OutgoingEvent {
        subject: body.subject,
        start_iso,
        end_iso,
        time_zone,
        is_all_day: body.is_all_day,
        location: body.location,
        body_html,
        attendees: body.attendees,
        is_online_meeting: body.is_online_meeting,
    };
    let created = match state.graph.create_calendar_event(&outgoing).await {
        Ok(ev) => ev,
        Err(err) => return Err(map_graph_error(&state.graph, err).await),
    };
    let created_clone = created.clone();
    let _ = with_storage(&state.storage, move |s| {
        s.upsert_calendar_events(std::slice::from_ref(&created_clone))
    })
    .await;

    Ok(Json(json!({
        "ok": true,
        "event": created,
    })))
}

pub(super) async fn rsvp_calendar_event(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<RsvpEventBody>,
) -> Result<Json<Value>, ApiError> {
    let normalized = cli::normalize_rsvp_response(&body.response)
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    if let Err(err) = state
        .graph
        .respond_calendar_event(&id, normalized, body.comment.as_deref())
        .await
    {
        return Err(map_graph_error(&state.graph, err).await);
    }
    let id_clone = id.clone();
    let status = cli::rsvp_action_to_graph_status(normalized);
    let _ = with_storage(&state.storage, move |s| {
        s.update_event_response_local(&id_clone, status)
    })
    .await;

    Ok(Json(json!({
        "ok": true,
        "event_id": id,
        "response": normalized,
    })))
}

pub(super) async fn delete_calendar_event(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if let Err(err) = state.graph.delete_calendar_event(&id).await {
        return Err(map_graph_error(&state.graph, err).await);
    }
    let id_clone = id.clone();
    let _ = with_storage(&state.storage, move |s| s.delete_calendar_event(&id_clone)).await;
    Ok(Json(json!({
        "ok": true,
        "event_id": id,
    })))
}

// ---------------------------------------------------------------------------
// To Do handlers
// ---------------------------------------------------------------------------

pub(super) async fn list_todo_lists(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RefreshOfflineQuery>,
) -> Result<Json<Value>, ApiError> {
    let ttl = cli::cli_cache_ttl_secs(&state.config);
    let (cached, fresh) = with_storage(&state.storage, move |s| {
        let lists = s.list_todo_lists()?;
        let is_fresh = cli::is_cursor_fresh(s, &["cli:todo_lists"], ttl);
        Ok((lists, is_fresh))
    })
    .await
    .map_err(anyhow_api_error)?;
    let lists = if !query.offline && (query.refresh || cached.is_empty() || !fresh) {
        let fetched = match state.graph.list_todo_lists().await {
            Ok(l) => l,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let fetched_clone = fetched.clone();
        with_storage(&state.storage, move |s| {
            s.replace_todo_lists(&fetched_clone)?;
            cli::record_cli_sync_cursor(s, "cli:todo_lists");
            s.list_todo_lists()
        })
        .await
        .map_err(anyhow_api_error)?
    } else {
        cached
    };
    Ok(Json(json!({ "lists": lists })))
}

pub(super) async fn list_todo_tasks(
    State(state): State<Arc<AppState>>,
    Query(query): Query<TodoTasksQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = cli::clamp_limit(query.limit.unwrap_or(50));
    let list_query = query
        .list
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tasks");

    let resolved = resolve_todo_list_for_api(&state, list_query, query.offline).await?;
    let list_id = resolved.id.clone();

    let ttl = cli::cli_cache_ttl_secs(&state.config);
    let lid_for_read = list_id.clone();
    let include_completed = query.all;
    let (cached, fresh) = with_storage(&state.storage, move |s| {
        let is_fresh = cli::todo_tasks_fresh(s, &lid_for_read, include_completed, ttl);
        let tasks = s.list_todo_tasks(Some(&lid_for_read), include_completed)?;
        Ok((tasks, is_fresh))
    })
    .await
    .map_err(anyhow_api_error)?;

    let mut tasks = if !query.offline && (query.refresh || cached.is_empty() || !fresh) {
        let (fetched, reached_end) = match state
            .graph
            .list_todo_tasks_complete(&list_id, include_completed, limit)
            .await
        {
            Ok(t) => t,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let fetched_clone = fetched.clone();
        let lid_for_store = list_id.clone();
        with_storage(&state.storage, move |s| {
            if reached_end {
                s.replace_todo_tasks_for_list(&lid_for_store, include_completed, &fetched_clone)?;
                let key = cli::todo_tasks_key(&lid_for_store, include_completed);
                cli::record_cli_sync_cursor(s, &key);
            } else {
                s.upsert_todo_tasks(&fetched_clone)?;
            }
            s.list_todo_tasks(Some(&lid_for_store), include_completed)
        })
        .await
        .map_err(anyhow_api_error)?
    } else {
        cached
    };
    tasks.truncate(limit);

    Ok(Json(json!({
        "list": resolved,
        "list_id": list_id,
        "tasks": tasks,
    })))
}

pub(super) async fn create_todo_task(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateTodoTaskBody>,
) -> Result<Json<Value>, ApiError> {
    if body.title.trim().is_empty() {
        return Err(ApiError::bad_request("title must not be empty"));
    }
    let due_date_iso = body
        .due_date_iso
        .as_deref()
        .map(cli::normalize_todo_due_iso)
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let importance = body
        .importance
        .as_deref()
        .map(cli::normalize_todo_importance)
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?
        .map(str::to_string);

    let list_query = body
        .list
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tasks");
    let resolved = resolve_todo_list_for_api(&state, list_query, false).await?;

    let outgoing = OutgoingTodoTask {
        title: body.title,
        body_plain: body.body_plain,
        due_date_iso,
        importance,
    };
    let created = match state.graph.create_todo_task(&resolved.id, &outgoing).await {
        Ok(t) => t,
        Err(err) => return Err(map_graph_error(&state.graph, err).await),
    };
    let created_clone = created.clone();
    let _ = with_storage(&state.storage, move |s| {
        s.upsert_todo_tasks(std::slice::from_ref(&created_clone))
    })
    .await;

    Ok(Json(json!({
        "ok": true,
        "task": created,
    })))
}

pub(super) async fn patch_todo_task(
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PatchTodoTaskBody>,
) -> Result<Json<Value>, ApiError> {
    let if_match = if_match_header(&headers)?;
    let list_query = body
        .list
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tasks");
    let resolved = resolve_todo_list_for_api(&state, list_query, false).await?;
    let updated = match state
        .graph
        .set_todo_task_completed(&resolved.id, &task_id, body.completed, if_match)
        .await
    {
        Ok(t) => t,
        Err(err) => return Err(map_graph_error(&state.graph, err).await),
    };
    let updated_clone = updated.clone();
    let _ = with_storage(&state.storage, move |s| {
        s.upsert_todo_tasks(std::slice::from_ref(&updated_clone))
    })
    .await;

    Ok(Json(json!({
        "ok": true,
        "task": updated,
    })))
}

pub(super) async fn delete_todo_task(
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Query(query): Query<DeleteTodoTaskQuery>,
) -> Result<Json<Value>, ApiError> {
    let list_query = query
        .list
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tasks");
    let resolved = resolve_todo_list_for_api(&state, list_query, false).await?;
    if let Err(err) = state.graph.delete_todo_task(&resolved.id, &task_id).await {
        return Err(map_graph_error(&state.graph, err).await);
    }
    let tid_clone = task_id.clone();
    let _ = with_storage(&state.storage, move |s| s.delete_todo_task(&tid_clone)).await;

    Ok(Json(json!({
        "ok": true,
        "list_id": resolved.id,
        "task_id": task_id,
    })))
}

// ---------------------------------------------------------------------------
// Contacts handler
// ---------------------------------------------------------------------------

pub(super) async fn list_contacts(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ContactsQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = cli::clamp_limit(query.limit.unwrap_or(50));
    let q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut directory = cli::directory_status_json(false, None);
    let contacts = if query.offline {
        let q_clone = q.clone();
        with_storage(&state.storage, move |s| {
            s.list_contacts(q_clone.as_deref(), limit)
        })
        .await
        .map_err(anyhow_api_error)?
    } else if let Some(ref q_str) = q {
        let outcome = match state
            .graph
            .search_contacts_and_directory_detailed(q_str, limit)
            .await
        {
            Ok(c) => c,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        directory = cli::directory_status_json(true, outcome.directory_error.as_ref());
        let fetched = outcome.contacts;
        let fetched_clone = fetched.clone();
        let _ = with_storage(&state.storage, move |s| s.upsert_contacts(&fetched_clone)).await;
        fetched
    } else {
        let (fetched, reached_end) = match state.graph.list_contacts_complete(limit).await {
            Ok(c) => c,
            Err(err) => return Err(map_graph_error(&state.graph, err).await),
        };
        let fetched_clone = fetched.clone();
        let _ = with_storage(&state.storage, move |s| {
            if reached_end {
                s.replace_personal_contacts(&fetched_clone)
            } else {
                s.upsert_contacts(&fetched_clone)
            }
        })
        .await;
        fetched
    };

    Ok(Json(
        json!({ "contacts": contacts, "directory": directory }),
    ))
}
