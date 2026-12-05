//! OAuth 2.0 authentication (PKCE loopback, Device Code Flow, Client Secret / env token)
//! backed by [`bitefoundry_auth`]:
//! - OS keyring with `0600` file fallback (`credentials.json`) + automatic refresh
//! - optional shared Microsoft 365 (`teams-cli`) session bootstrap

mod diagnostics;
mod external;
mod oauth;
mod pkce;
mod session;
mod token_store;

#[cfg(test)]
mod tests;

#[cfg(test)]
use std::path::PathBuf;
use std::{
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use anyhow::{Context, Result};
use bitefoundry_auth::{
    ExternalTokenBroker, M365AppSpec, M365AuthManager, M365Tokens, MemoryTokenStore,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::{credential_fallback_path, AppConfig};

pub use bitefoundry_auth::{compute_pkce_s256, INSUFFICIENT_PERMISSIONS_PREFIX};
pub use diagnostics::{
    diagnose_access_token_scopes, explain_graph_permission_error, TokenScopeDiagnostics,
};
pub use external::read_external_token_file;
pub use token_store::{delete_stored_tokens, load_stored_tokens, save_stored_tokens};
#[cfg(test)]
use token_store::{delete_tokens_at_path, load_tokens_from_path, save_tokens_to_path};

/// Default Microsoft Graph delegated OAuth scopes for `outlook-cli`.
///
/// Single source of truth: login, token refresh, `doctor` and the docs all read this list
/// (through `AppConfig::effective_scopes`).
pub const DEFAULT_SCOPES: &[&str] = &[
    "offline_access",
    "User.Read",
    "User.ReadBasic.All",
    "Mail.ReadWrite",
    "Mail.Send",
    "Calendars.ReadWrite",
    "Contacts.Read",
    "Tasks.ReadWrite",
];

/// Organization directory search scope. It is the only default scope a tenant commonly refuses
/// (restricted user consent), so token requests degrade without it instead of failing.
pub const OPTIONAL_DIRECTORY_SCOPE: &str = "User.ReadBasic.All";

/// Whether an OAuth error means a requested scope was not (or cannot be) consented.
fn is_scope_consent_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "aadsts65001",
        "aadsts65004",
        "aadsts90094",
        "aadsts70011",
        "consent_required",
        "invalid_scope",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

const KEYRING_SERVICE: &str = "outlook-cli";
const LEGACY_TEAMS_KEYRING_SERVICE: &str = "teams-cli";
const LOGIN_CALLBACK_TIMEOUT_SECS: u64 = 300;

/// Emits the approaching-expiry warning for static external tokens at most once per process.
static EXPIRY_SOON_WARNED: AtomicBool = AtomicBool::new(false);

/// Builds the canonical [`M365AppSpec`] describing `outlook-cli` for `bitefoundry-auth`.
pub fn outlook_m365_spec(config: &AppConfig) -> M365AppSpec {
    M365AppSpec {
        app_name: "Microsoft Outlook CLI".to_string(),
        default_client_id: config.client_id.clone(),
        default_tenant_id: config.tenant_id.clone(),
        scopes: config.effective_scopes(),
        keyring_service: KEYRING_SERVICE.to_string(),
        fallback_path: credential_fallback_path(),
        extra_ca_env: crate::http::EXTRA_CA_ENV.to_string(),
        external_env_prefix: "OUTLOOK".to_string(),
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix epoch seconds when `access_token` expires.
    pub expires_at: i64,
    pub client_id: String,
    pub tenant_id: String,
    pub user_id: Option<String>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
    pub auth_mode: String,
}

impl std::fmt::Debug for StoredTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredTokens")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at", &self.expires_at)
            .field("client_id", &self.client_id)
            .field("tenant_id", &self.tenant_id)
            .field("user_id", &self.user_id)
            .field("user_display_name", &self.user_display_name)
            .field("user_email", &self.user_email)
            .field("auth_mode", &self.auth_mode)
            .finish()
    }
}

impl StoredTokens {
    pub fn is_expired_soon(&self, skew_secs: i64) -> bool {
        let now = chrono::Utc::now().timestamp();
        self.expires_at <= now + skew_secs
    }

    pub(super) fn from_m365(tok: M365Tokens, auth_mode: &str) -> Self {
        let claims = diagnostics::parse_jwt_claims(&tok.access_token).unwrap_or_default();
        Self {
            access_token: tok.access_token,
            refresh_token: tok.refresh_token,
            expires_at: tok.expires_at_unix,
            client_id: tok.client_id,
            tenant_id: tok.tenant_id,
            user_id: claims.user_id,
            user_display_name: claims.user_display_name,
            user_email: claims.user_email.or(tok.account_hint),
            auth_mode: auth_mode.to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoginOptions {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
    pub device_code: bool,
    pub client_secret: Option<String>,
    pub access_token: Option<String>,
    pub port: Option<u16>,
}

#[derive(Clone)]
pub struct AuthManager {
    config: AppConfig,
    m365: M365AuthManager,
    http: reqwest::Client,
    external_broker: ExternalTokenBroker,
    shared_broker: ExternalTokenBroker,
    tokens: Arc<RwLock<Option<StoredTokens>>>,
    refresh_mutex: Arc<tokio::sync::Mutex<()>>,
    ephemeral: bool,
    /// `false` keeps refreshed tokens and profile updates in memory ([`Self::without_persistence`]).
    persist: bool,
    #[cfg(test)]
    token_path_override: Option<PathBuf>,
    #[cfg(test)]
    legacy_teams_dir_override: Option<PathBuf>,
}

impl AuthManager {
    pub fn new(config: AppConfig) -> Result<Self> {
        let external_broker = build_external_broker(&config);
        let loaded = if should_skip_keyring_on_init(&config) {
            None
        } else {
            load_stored_tokens()?
        };
        let m365 = build_m365_manager(&config, external_broker.clone())?;
        let http = build_auth_http_client()?;
        Ok(Self {
            config,
            m365,
            http,
            external_broker,
            shared_broker: build_shared_teams_broker(),
            tokens: Arc::new(RwLock::new(loaded)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: false,
            persist: true,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        })
    }

    pub fn from_tokens(config: AppConfig, tokens: StoredTokens) -> Self {
        let external_broker = build_external_broker(&config);
        let m365 = build_m365_manager(&config, external_broker.clone())
            .expect("ephemeral M365AuthManager initialization");
        let http = build_auth_http_client().unwrap_or_else(|_| fallback_http_client());
        Self {
            config,
            m365,
            http,
            external_broker,
            shared_broker: build_shared_teams_broker(),
            tokens: Arc::new(RwLock::new(Some(tokens))),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: true,
            persist: true,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test(config: AppConfig) -> Self {
        let external_broker = build_external_broker(&config);
        let m365 = build_m365_manager(&config, external_broker.clone())
            .expect("test M365AuthManager initialization");
        let http = build_auth_http_client().unwrap_or_else(|_| fallback_http_client());
        Self {
            config,
            m365,
            http,
            external_broker,
            shared_broker: build_shared_teams_broker(),
            tokens: Arc::new(RwLock::new(None)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: true,
            persist: true,
            token_path_override: None,
            legacy_teams_dir_override: None,
        }
    }

    /// For diagnostics (`whoami`, `doctor`): refreshes, shared-session exchanges and profile
    /// updates stay in memory; nothing is written to the keyring or the credential file.
    pub fn without_persistence(mut self) -> Self {
        self.persist = false;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_token_path(mut self, path: PathBuf) -> Self {
        self.token_path_override = Some(path);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_legacy_teams_dir(mut self, dir: PathBuf) -> Self {
        self.legacy_teams_dir_override = Some(dir);
        self
    }

    fn persist_tokens(&self, tokens: &StoredTokens) -> Result<()> {
        if !self.persist {
            return Ok(());
        }
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return save_tokens_to_path(tokens, path);
        }
        if self.ephemeral {
            return Ok(());
        }
        save_stored_tokens(tokens)
    }

    fn load_from_configured_source(&self) -> Result<Option<StoredTokens>> {
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return load_tokens_from_path(path);
        }
        if self.ephemeral {
            return Ok(None);
        }
        load_stored_tokens()
    }

    fn effective_scopes_string(&self) -> String {
        self.config.effective_scopes().join(" ")
    }

    /// Default scope list without the optional directory scope; `None` when `scopes` is set in
    /// `config.toml` (an explicit list is never rewritten).
    fn scopes_string_without_directory(&self) -> Option<String> {
        if !self.config.scopes.is_empty() {
            return None;
        }
        Some(
            DEFAULT_SCOPES
                .iter()
                .copied()
                .filter(|scope| !scope.eq_ignore_ascii_case(OPTIONAL_DIRECTORY_SCOPE))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// Adds the directory-scope workaround to an interactive login failure caused by consent policy.
    fn with_consent_hint(&self, err: anyhow::Error) -> anyhow::Error {
        if self.config.scopes.is_empty() && is_scope_consent_error(&format!("{err:#}")) {
            return err.context(format!(
                "Sign-in was refused for a requested permission. If your tenant restricts user consent for {OPTIONAL_DIRECTORY_SCOPE} (organization directory search), ask an administrator to approve it, or set `scopes = [...]` without it in config.toml and run 'outlook login' again."
            ));
        }
        err
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    fn has_refresh_cmd(&self) -> bool {
        !self.config.token_refresh_cmd.trim().is_empty()
    }

    fn external_refresh_skew_secs(&self) -> i64 {
        (self.config.token_refresh_mins.min(1440) * 60) as i64
    }

    async fn try_hot_reload_from_disk(
        &self,
        current_access_token: &str,
        current_expires_at: i64,
    ) -> Option<StoredTokens> {
        let disk_tok = self.load_from_configured_source().ok().flatten()?;
        if disk_tok.access_token != current_access_token
            && disk_tok.expires_at >= current_expires_at
        {
            let mut guard = self.tokens.write().await;
            *guard = Some(disk_tok.clone());
            return Some(disk_tok);
        }
        None
    }

    /// Returns whether stored tokens can currently be refreshed (`token_refresh_cmd`, refresh token, or client secret).
    pub async fn is_refreshable(&self) -> bool {
        if self.has_refresh_cmd() {
            return true;
        }
        if self.cached_env_access_token().is_some() || self.config.resolved_token_file().is_some() {
            return false;
        }
        let guard = self.tokens.read().await;
        if let Some(tok) = guard.as_ref() {
            return self.can_refresh_token(tok);
        }
        drop(guard);
        if self.load_shared_teams_token_file_if_eligible().is_some() {
            return false;
        }
        if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
            return self.can_refresh_token(&teams_tok);
        }
        false
    }

    fn can_refresh_token(&self, tok: &StoredTokens) -> bool {
        if tok
            .refresh_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
        tok.auth_mode == "client_credentials" && env_client_secret().is_some()
    }

    async fn store_tokens(&self, tokens: StoredTokens) -> Result<StoredTokens> {
        let mut guard = self.tokens.write().await;
        self.persist_tokens(&tokens)?;
        *guard = Some(tokens.clone());
        Ok(tokens)
    }

    pub async fn update_identity(
        &self,
        user_id: String,
        display_name: String,
        email: Option<String>,
    ) -> Result<()> {
        let mut guard = self.tokens.write().await;
        if let Some(ref mut tok) = *guard {
            tok.user_id = Some(user_id);
            tok.user_display_name = Some(display_name);
            tok.user_email = email;
            if !matches!(
                tok.auth_mode.as_str(),
                "env_token" | "token_file" | "refresh_cmd" | "shared_teams_token_file"
            ) {
                self.persist_tokens(tok)?;
            }
        }
        Ok(())
    }

    pub async fn logout(&self) -> Result<()> {
        let mut guard = self.tokens.write().await;
        *guard = None;
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return delete_tokens_at_path(path);
        }
        if self.ephemeral {
            return Ok(());
        }
        delete_stored_tokens()
    }
}

fn build_external_broker(config: &AppConfig) -> ExternalTokenBroker {
    let spec = outlook_m365_spec(config);
    ExternalTokenBroker::new(spec.external_token_config())
        .with_token_file_override(config.resolved_token_file())
        .with_refresh_cmd_override(
            (!config.token_refresh_cmd.trim().is_empty())
                .then(|| config.token_refresh_cmd.trim().to_string()),
        )
}

fn build_shared_teams_broker() -> ExternalTokenBroker {
    ExternalTokenBroker::new(bitefoundry_auth::ExternalTokenConfig::from_prefix("TEAMS"))
}

fn build_m365_manager(
    config: &AppConfig,
    external_broker: ExternalTokenBroker,
) -> Result<M365AuthManager> {
    let spec = outlook_m365_spec(config);
    let mem_store = Arc::new(MemoryTokenStore::<M365Tokens>::new());
    Ok(M365AuthManager::with_store(spec, mem_store)?
        .with_auth_base_url(&config.auth_base_url)
        .with_external_broker(external_broker))
}

fn fallback_http_client() -> reqwest::Client {
    crate::http::client_builder()
        .and_then(|builder| builder.build().map_err(Into::into))
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn build_auth_http_client() -> Result<reqwest::Client> {
    crate::http::client_builder()?
        .timeout(Duration::from_secs(30))
        .build()
        .context("Failed to initialize HTTP client")
}

fn env_client_secret() -> Option<String> {
    for key in ["OUTLOOK_CLIENT_SECRET", "AZURE_CLIENT_SECRET"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn should_skip_keyring_on_init(config: &AppConfig) -> bool {
    external::env_access_token(config).is_some()
        || config.resolved_token_file().is_some()
        || !config.token_refresh_cmd.trim().is_empty()
}

fn format_local_exp(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => ts.to_string(),
    }
}
