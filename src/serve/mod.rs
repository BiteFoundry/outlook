//! Local HTTP JSON API (`outlook serve` / `outlook api`) + OpenAPI 3.1
//! powered by `axum` and [`bitefoundry_serve`].

mod routes_cal_tasks;
mod routes_mail;
mod types;

#[cfg(test)]
mod tests;

use std::{net::IpAddr, sync::Arc};

use anyhow::{Context, Result};
use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, patch, post},
    Json, Router,
};
pub use bitefoundry_serve::ApiError;
use bitefoundry_serve::{
    harden_router, shutdown_signal, AuthConfig, HardenedServeConfig, RequestGuardConfig, ServeAuth,
    DEFAULT_BIND,
};
use serde_json::{json, Value};
use tokio::{net::TcpListener, sync::mpsc};

pub use self::types::{
    AttachmentDownloadBody, CalendarEventsQuery, ContactsQuery, CreateCalendarEventBody,
    CreateTodoTaskBody, DeleteTodoTaskQuery, ForwardMailBody, HealthResponse, MailMessagesQuery,
    MailSearchQuery, OfflineQuery, PatchCalendarEventBody, PatchMailBody, PatchTodoTaskBody,
    RefreshOfflineQuery, ReplyMailBody, RsvpEventBody, SendMailBody, TodoTasksQuery,
};
use crate::{
    auth::diagnose_access_token_scopes,
    cli,
    config::{self, AppConfig},
    graph::GraphClient,
    resolver,
    storage::Storage,
    sync,
};

#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub bind: String,
    pub port: u16,
    /// Bearer key chosen by the operator. Without one, a loopback server generates a random token.
    pub api_key: Option<String>,
    /// Run a loopback server without any authentication instead of generating a token.
    pub allow_keyless: bool,
    /// Browser origins allowed to call the API (exact match). Empty: no browser origin is allowed.
    pub cors_origins: Vec<String>,
    /// Expose write tools on `POST /mcp` (`--mcp-allow-write`).
    pub mcp_allow_write: bool,
    /// Truncation threshold for `POST /mcp` tool results (`--mcp-max-output-chars`).
    pub mcp_max_output_chars: usize,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.to_string(),
            port: config::DEFAULT_SERVE_PORT,
            api_key: None,
            allow_keyless: false,
            cors_origins: Vec::new(),
            mcp_allow_write: false,
            mcp_max_output_chars: bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS,
        }
    }
}

impl ServeOptions {
    fn to_shared(&self) -> bitefoundry_serve::ServeOptions {
        bitefoundry_serve::ServeOptions {
            bind: self.bind.clone(),
            port: self.port,
            token: self.api_key.clone(),
            allow_keyless: self.allow_keyless,
            allowed_origins: self.cors_origins.clone(),
            accept_x_api_key: true,
            foreign_host_status: StatusCode::FORBIDDEN,
        }
    }
}

/// Who may call a router, and from where.
#[derive(Debug, Clone, Default)]
pub struct RouterSecurity {
    /// Bearer key required on every route except `/health`. `None` (or blank) means keyless.
    pub api_key: Option<String>,
    /// `Host` names accepted in keyless mode besides the loopback names.
    pub allowed_hosts: Vec<String>,
    /// Browser origins allowed to call the API, compared exactly with the `Origin` header.
    pub cors_origins: Vec<String>,
    /// Expose write tools on `POST /mcp`; read-only by default.
    pub mcp_allow_write: bool,
}

/// Shared state passed to every axum request handler.
pub struct AppState {
    pub config: AppConfig,
    pub graph: GraphClient,
    pub storage: Storage,
}

/// The REST routes and `POST /mcp`, shared by [`build_router_with_security`] and [`run`].
fn build_inner_router(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    mcp_allow_write: bool,
    mcp_max_output_chars: usize,
) -> Router {
    let mcp = crate::mcp::http_router(
        config.clone(),
        graph.clone(),
        storage.clone(),
        mcp_allow_write,
        mcp_max_output_chars,
    );
    let state = Arc::new(AppState {
        config,
        graph,
        storage,
    });

    Router::new()
        .route("/health", get(health))
        .route("/openapi.json", get(openapi_spec))
        .route("/v1/whoami", get(whoami))
        .route("/v1/mail/folders", get(routes_mail::list_mail_folders))
        .route("/v1/mail/messages", get(routes_mail::list_mail_messages))
        .route(
            "/v1/mail/messages/{id}",
            get(routes_mail::get_mail_message)
                .patch(routes_mail::patch_mail_message)
                .delete(routes_mail::delete_mail_message),
        )
        .route("/v1/mail/send", post(routes_mail::send_mail))
        .route(
            "/v1/mail/messages/{id}/reply",
            post(routes_mail::reply_mail),
        )
        .route(
            "/v1/mail/messages/{id}/forward",
            post(routes_mail::forward_mail),
        )
        .route(
            "/v1/mail/messages/{id}/attachments/{att_id}/download",
            post(routes_mail::download_mail_attachment),
        )
        .route("/v1/mail/search", get(routes_mail::search_mail))
        .route(
            "/v1/calendar/events",
            get(routes_cal_tasks::list_calendar_events)
                .post(routes_cal_tasks::create_calendar_event),
        )
        .route(
            "/v1/calendar/events/{id}",
            get(routes_cal_tasks::get_calendar_event)
                .patch(routes_cal_tasks::patch_calendar_event)
                .delete(routes_cal_tasks::delete_calendar_event),
        )
        .route(
            "/v1/calendar/events/{id}/rsvp",
            post(routes_cal_tasks::rsvp_calendar_event),
        )
        .route("/v1/todo/lists", get(routes_cal_tasks::list_todo_lists))
        .route(
            "/v1/todo/tasks",
            get(routes_cal_tasks::list_todo_tasks).post(routes_cal_tasks::create_todo_task),
        )
        .route(
            "/v1/todo/tasks/{id}",
            patch(routes_cal_tasks::patch_todo_task).delete(routes_cal_tasks::delete_todo_task),
        )
        .route("/v1/contacts", get(routes_cal_tasks::list_contacts))
        .with_state(state)
        .merge(mcp)
}

/// Build the `axum::Router` for the local Outlook HTTP JSON API with the given key (`None`: keyless)
/// and no extra hosts or browser origins. `run` uses [`bitefoundry_serve::harden_router`].
pub fn build_router(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    api_key: Option<String>,
) -> Router {
    build_router_with_security(
        config,
        graph,
        storage,
        RouterSecurity {
            api_key,
            ..RouterSecurity::default()
        },
    )
}

/// Build the router with explicit access rules (see [`RouterSecurity`]).
pub fn build_router_with_security(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    security: RouterSecurity,
) -> Router {
    let auth = match security
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
    {
        Some(key) => ServeAuth::Token(key),
        None => ServeAuth::Keyless,
    };
    // Keyless routers enforce loopback/allow-listed Host headers (DNS-rebinding guard);
    // authenticated routers allow reverse proxies forwarding their own Host while still
    // enforcing Origin, Sec-Fetch-Site: cross-site, and constant-time Bearer / x-api-key auth.
    let guard = RequestGuardConfig::new(
        auth.is_keyless(),
        &security.cors_origins,
        StatusCode::FORBIDDEN,
    )
    .with_allowed_hosts(security.allowed_hosts);
    let auth_cfg = AuthConfig::new(auth).with_accept_x_api_key(true);
    let hardened_cfg = HardenedServeConfig::new(guard, auth_cfg);
    let inner = build_inner_router(
        config,
        graph,
        storage,
        security.mcp_allow_write,
        bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS,
    );
    harden_router(inner, &hardened_cfg)
}

/// Start the HTTP JSON API server and background sync engine until stopped.
pub async fn run(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    opts: ServeOptions,
) -> Result<()> {
    let shared_opts = opts.to_shared();
    let (addr, mut hardened_cfg) = HardenedServeConfig::from_options(&shared_opts)?;
    let extra_hosts = extra_allowed_hosts(
        addr.ip(),
        std::env::var("OUTLOOK_SERVE_ALLOWED_HOSTS").ok().as_deref(),
    );
    if !extra_hosts.is_empty() {
        hardened_cfg.guard = hardened_cfg.guard.with_allowed_hosts(extra_hosts);
    }
    let auth = hardened_cfg.auth.auth.clone();
    let inner = build_inner_router(
        config.clone(),
        graph.clone(),
        storage.clone(),
        opts.mcp_allow_write,
        opts.mcp_max_output_chars,
    );
    let app = harden_router(inner, &hardened_cfg);

    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("Failed to bind listener: {addr}"))?;
    let bound_addr = listener
        .local_addr()
        .with_context(|| format!("Failed to read bound listener address: {addr}"))?;

    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move { while event_rx.recv().await.is_some() {} });

    let sync_ctl = sync::spawn_sync_engine(config, graph, storage, event_tx);
    sync_ctl.request(sync::SyncCommand::Bootstrap);

    // Diagnostics go to stderr; stdout keeps its single "listening" line.
    match &auth {
        ServeAuth::GeneratedToken(token) => eprintln!(
            "No --api-key given: generated a Bearer token for this run (not stored anywhere):\n\n    {token}\n\n\
             Send it as `Authorization: Bearer <token>` or `x-api-key: <token>`. Pass --api-key <KEY> for a \
             key of your own, or --allow-keyless to serve loopback clients without authentication."
        ),
        ServeAuth::Keyless => eprintln!(
            "Warning: authentication is off. Any process that can reach {bound_addr} can read and send mail \
             through this API."
        ),
        ServeAuth::Token(_) => {}
    }

    println!("outlook HTTP API listening on http://{bound_addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server error")?;

    Ok(())
}

/// Host names accepted besides loopback: a specific non-loopback bind address and
/// the comma-separated `OUTLOOK_SERVE_ALLOWED_HOSTS`.
fn extra_allowed_hosts(bind_ip: IpAddr, env_hosts: Option<&str>) -> Vec<String> {
    let mut hosts = Vec::new();
    if !bind_ip.is_loopback() && !bind_ip.is_unspecified() {
        hosts.push(bind_ip.to_string());
    }
    hosts.extend(
        env_hosts
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_string),
    );
    hosts
}

pub(super) async fn with_storage<T, F>(storage: &Storage, f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&Storage) -> Result<T> + Send + 'static,
{
    let storage = storage.clone();
    tokio::task::spawn_blocking(move || f(&storage))
        .await
        .map_err(|err| anyhow::anyhow!("storage task panicked: {err}"))?
}

pub(super) fn anyhow_api_error(err: anyhow::Error) -> ApiError {
    let msg = format!("{err:#}");
    match cli::error_code(&err) {
        "not_found" => ApiError::not_found(msg),
        "not_authenticated" => ApiError::new(StatusCode::UNAUTHORIZED, "not_authenticated", msg),
        "token_expired" => ApiError::new(StatusCode::UNAUTHORIZED, "token_expired", msg),
        "forbidden" => ApiError::forbidden(msg),
        "precondition_failed" => {
            ApiError::new(StatusCode::PRECONDITION_FAILED, "precondition_failed", msg)
        }
        _ => ApiError::internal(msg),
    }
}

/// The request's `If-Match` value, passed to Graph verbatim.
pub(super) fn if_match_header(headers: &axum::http::HeaderMap) -> Result<Option<&str>, ApiError> {
    let invalid = |_| ApiError::bad_request("If-Match must be visible ASCII");
    headers
        .get(axum::http::header::IF_MATCH)
        .map(|value| value.to_str().map_err(invalid))
        .transpose()
}

pub(super) async fn map_graph_error(graph: &GraphClient, err: anyhow::Error) -> ApiError {
    if cli::is_forbidden_error(&err) {
        let wrapped = cli::wrap_graph_permission_error(graph, err).await;
        return ApiError::forbidden(format!("{wrapped:#}"));
    }
    anyhow_api_error(err)
}

pub(super) fn map_resolve_error(err: anyhow::Error) -> ApiError {
    let msg = format!("{err:#}");
    let lower = msg.to_ascii_lowercase();
    if lower.contains("empty") || lower.contains("ambiguous") {
        ApiError::bad_request(msg)
    } else if lower.contains("not found") {
        ApiError::not_found(msg)
    } else {
        anyhow_api_error(err)
    }
}

pub(super) async fn resolve_mail_folder_for_api(
    state: &AppState,
    folder_query: &str,
    offline: bool,
) -> Result<crate::models::MailFolder, ApiError> {
    if offline {
        let q = folder_query.to_string();
        return with_storage(&state.storage, move |s| {
            resolver::resolve_mail_folder_cached(s, &q)
        })
        .await
        .map_err(map_resolve_error);
    }
    match resolver::resolve_mail_folder(&state.graph, &state.storage, folder_query, false).await {
        Ok(f) => Ok(f),
        Err(err) => {
            if cli::is_forbidden_error(&err) {
                Err(map_graph_error(&state.graph, err).await)
            } else {
                Err(map_resolve_error(err))
            }
        }
    }
}

pub(super) async fn resolve_todo_list_for_api(
    state: &AppState,
    list_query: &str,
    offline: bool,
) -> Result<crate::models::TodoList, ApiError> {
    if offline {
        let q = list_query.to_string();
        return with_storage(&state.storage, move |s| {
            resolver::resolve_todo_list_cached(s, &q)
        })
        .await
        .map_err(map_resolve_error);
    }
    match resolver::resolve_todo_list(&state.graph, &state.storage, list_query, false).await {
        Ok(l) => Ok(l),
        Err(err) => {
            if cli::is_forbidden_error(&err) {
                Err(map_graph_error(&state.graph, err).await)
            } else {
                Err(map_resolve_error(err))
            }
        }
    }
}

async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        user_id: state.graph.my_user_id().map(ToString::to_string),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

async fn whoami(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let tokens = state.graph.auth().current_tokens().await;
    let auth_source = cli::auth_source_label(tokens.as_ref(), &state.config);
    let Some(tok) = tokens else {
        return Ok(Json(json!({
            "authenticated": false,
            "auth_source": auth_source,
        })));
    };
    let scope_diag = diagnose_access_token_scopes(&tok.access_token);
    Ok(Json(json!({
        "authenticated": true,
        "user_id": tok.user_id,
        "display_name": tok.user_display_name,
        "email": tok.user_email,
        "client_id": tok.client_id,
        "tenant_id": tok.tenant_id,
        "auth_mode": tok.auth_mode,
        "auth_source": auth_source,
        "expires_at": tok.expires_at,
        "expired": tok.is_expired_soon(0),
        "scopes": scope_diag.scopes,
        "roles": scope_diag.roles,
    })))
}

// ---------------------------------------------------------------------------
// OpenAPI 3.1 Specification
// ---------------------------------------------------------------------------

/// OpenAPI 3.1.0 description of every route exposed by `build_router`.
pub fn openapi_document() -> Value {
    let ops: &[(&str, &str, &str)] = &[
        ("/health", "get", "Health check (public)"),
        ("/openapi.json", "get", "OpenAPI 3.1 specification"),
        (
            "/v1/whoami",
            "get",
            "Current user profile, auth source, and token status",
        ),
        ("/v1/mail/folders", "get", "List Outlook mail folders"),
        ("/v1/mail/messages", "get", "List messages in a folder"),
        (
            "/v1/mail/messages/{id}",
            "get patch delete",
            "Read, update (read/flag/move), or delete a mail message",
        ),
        ("/v1/mail/send", "post", "Send a new email"),
        (
            "/v1/mail/messages/{id}/reply",
            "post",
            "Reply to a mail message",
        ),
        (
            "/v1/mail/messages/{id}/forward",
            "post",
            "Forward a mail message",
        ),
        (
            "/v1/mail/messages/{id}/attachments/{att_id}/download",
            "post",
            "Download a mail attachment to disk",
        ),
        (
            "/v1/mail/search",
            "get",
            "Search mail messages locally (SQLite FTS5) or remotely (Graph KQL)",
        ),
        (
            "/v1/calendar/events",
            "get post",
            "List calendar events or create a new event",
        ),
        (
            "/v1/calendar/events/{id}",
            "get patch delete",
            "Read, update (subject, times, location, body), or delete a calendar event",
        ),
        (
            "/v1/calendar/events/{id}/rsvp",
            "post",
            "Respond (accept/tentative/decline) to a calendar event",
        ),
        ("/v1/todo/lists", "get", "List Microsoft To Do task lists"),
        ("/v1/todo/tasks", "get post", "List or create To Do tasks"),
        (
            "/v1/todo/tasks/{id}",
            "patch delete",
            "Complete/reopen or delete a To Do task",
        ),
        (
            "/v1/contacts",
            "get",
            "List or search Outlook contacts and directory",
        ),
    ];

    let mut paths = serde_json::Map::new();
    for (path, methods, summary) in ops {
        let mut item = serde_json::Map::new();
        for m in methods.split_whitespace() {
            item.insert(
                m.to_string(),
                json!({
                    "summary": summary,
                    "responses": { "200": { "description": "JSON response" } },
                }),
            );
        }
        paths.insert((*path).to_string(), Value::Object(item));
    }

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "outlook-cli local HTTP API (Mail · Calendar · To Do · Contacts)",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "components": {
            "securitySchemes": {
                "bearerAuth": { "type": "http", "scheme": "bearer" }
            }
        },
        "security": [ { "bearerAuth": [] } ],
        "paths": Value::Object(paths),
    })
}

async fn openapi_spec() -> Json<Value> {
    Json(openapi_document())
}
