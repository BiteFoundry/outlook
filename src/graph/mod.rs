//! Microsoft Graph v1.0 client for Outlook Mail, Calendar, Contacts, To Do, and Media attachments.

pub mod calendar;
pub mod client;
pub mod contacts;
pub mod mail;
pub mod media;
pub mod todo;

use std::{
    sync::{atomic::AtomicBool, Arc, OnceLock},
    time::Duration,
};

use anyhow::Result;

use crate::{auth::AuthManager, config::AppConfig};

/// Canonical prefix emitted by `GraphClient` HTTP errors; kept as a shared constant for safe parsing.
pub const GRAPH_API_ERROR_PREFIX: &str = "Graph API error (";

/// Returns `true` when `err` represents a Microsoft Graph HTTP 404 / item-or-folder-not-found
/// response (strictly excluding 401/403 authentication or authorization errors).
pub fn is_graph_not_found_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    let detail = msg
        .strip_prefix(GRAPH_API_ERROR_PREFIX)
        .and_then(|rest| rest.split_once("): ").map(|(_, d)| d))
        .unwrap_or(&msg);
    let lower = detail.to_ascii_lowercase();
    if detail.starts_with("401 ")
        || detail.starts_with("403 ")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("authorization_requestdenied")
        || lower.contains("erroraccessdenied")
        || lower.contains("insufficient privileges")
    {
        return false;
    }
    detail.starts_with("404 ")
        || lower.contains("404 not found")
        || lower.contains("erroritemnotfound")
        || lower.contains("errorfoldernotfound")
}

#[derive(Clone)]
pub struct GraphClient {
    auth: AuthManager,
    config: AppConfig,
    http: reqwest::Client,
    my_user_id: Option<String>,
    cached_my_user_id: Arc<OnceLock<String>>,
    resolve_user_mutex: Arc<tokio::sync::Mutex<()>>,
    /// Remembered per client when `/users?$search=...` returns an unsupported-query error
    /// and the plain `/users?$top=...` fallback succeeds, avoiding a doomed `$search` on every call.
    pub(crate) users_search_unsupported: Arc<AtomicBool>,
    /// Remembered per client when `POST /$batch` returns 404/405 so subsequent folder/body
    /// listings skip the failing `$batch` probe and go straight to parallel GETs.
    pub(crate) batch_unsupported: Arc<AtomicBool>,
}

impl GraphClient {
    pub fn new(config: AppConfig, auth: AuthManager) -> Result<Self> {
        let http = crate::http::client_builder()
            .user_agent(concat!("outlook-cli/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            auth,
            config,
            http,
            my_user_id: None,
            cached_my_user_id: Arc::new(OnceLock::new()),
            resolve_user_mutex: Arc::new(tokio::sync::Mutex::new(())),
            users_search_unsupported: Arc::new(AtomicBool::new(false)),
            batch_unsupported: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn with_my_user_id(mut self, user_id: impl Into<String>) -> Self {
        let uid = user_id.into();
        let lock = OnceLock::new();
        let _ = lock.set(uid.clone());
        self.cached_my_user_id = Arc::new(lock);
        self.my_user_id = Some(uid);
        self
    }

    pub fn my_user_id(&self) -> Option<&str> {
        self.my_user_id
            .as_deref()
            .or_else(|| self.cached_my_user_id.get().map(String::as_str))
    }

    pub fn auth(&self) -> &AuthManager {
        &self.auth
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }
}
