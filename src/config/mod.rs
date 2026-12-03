//! Application configuration, local paths, settings (`config.toml`), and mail drafts (`drafts.json`).
//!
//! Shared foundation module: treat public signatures here as stable across all modules.

mod drafts;
mod paths;
#[cfg(test)]
mod tests;

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use bitefoundry_runtime::write_atomic_config;
use serde::{Deserialize, Serialize};

pub use bitefoundry_media::ImageProtocolPreference;
pub use drafts::{
    load_drafts_from, save_drafts_to, DraftStore, MailDraftEntry, MailDraftFields,
    MailDraftHeaders, MailDraftSync,
};
pub(crate) use paths::expand_tilde;
#[cfg(test)]
pub(crate) use paths::user_bucket;
pub use paths::{
    adopt_legacy_drafts, canonicalize_existing_ancestor, config_dir, config_file_path,
    credential_fallback_path, data_dir, db_path, default_download_dir, drafts_path,
    drafts_path_for, ensure_parent, legacy_teams_config_dir,
};
#[cfg(test)]
pub(crate) use tests::{EnvVarGuard, TEST_ENV_LOCK};

pub const APP_DIR_NAME: &str = "outlook-cli";
pub const LEGACY_TEAMS_APP_DIR_NAME: &str = "teams-cli";
pub const DEFAULT_GRAPH_BASE_URL: &str = "https://graph.microsoft.com/v1.0";
pub const DEFAULT_AUTH_BASE_URL: &str = "https://login.microsoftonline.com";
/// Default Microsoft multi-tenant public client ID fallback when user does not supply a custom Azure App Client ID.
/// Users can always override via `--client-id`, `OUTLOOK_CLIENT_ID`, `TEAMS_CLIENT_ID`, `AZURE_CLIENT_ID`, or `config.toml`.
pub const DEFAULT_PUBLIC_CLIENT_ID: &str = "14d82eec-204b-4c2f-b7e8-296a70dab67e";
pub const DEFAULT_TENANT_ID: &str = "common";
pub const DEFAULT_GITHUB_REPO: &str = "BiteFoundry/outlook";
pub const DEFAULT_SERVE_PORT: u16 = 3939;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MarkReadMode {
    #[default]
    OnOpen,
    Manual,
    Immediate,
}

impl MarkReadMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::OnOpen => "On open",
            Self::Manual => "Manual",
            Self::Immediate => "Immediately on selection",
        }
    }

    pub fn next_mode(self) -> Self {
        match self {
            Self::OnOpen => Self::Manual,
            Self::Manual => Self::Immediate,
            Self::Immediate => Self::OnOpen,
        }
    }
}

/// Message/mail list density mode in TUI (`Cozy` default vs `Compact`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DensityMode {
    #[default]
    Cozy,
    Compact,
}

impl DensityMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Cozy => Self::Compact,
            Self::Compact => Self::Cozy,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cozy => "Cozy",
            Self::Compact => "Compact",
        }
    }
}

/// Terminal color theme preset (`Auto` detects `NO_COLOR`, `COLORTERM`, and `TERM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreset {
    #[default]
    Auto,
    Dark,
    Light,
    Ansi256,
    Ansi16,
    NoColor,
}

impl ThemePreset {
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::Ansi256,
            Self::Ansi256 => Self::Ansi16,
            Self::Ansi16 => Self::NoColor,
            Self::NoColor => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Dark => "Midnight Dark",
            Self::Light => "Daylight Light",
            Self::Ansi256 => "ANSI 256",
            Self::Ansi16 => "ANSI 16",
            Self::NoColor => "No Color",
        }
    }

    pub fn canonical_id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "midnight-dark",
            Self::Light => "daylight-light",
            Self::Ansi256 => "ansi256",
            Self::Ansi16 => "ansi16",
            Self::NoColor => "no-color",
        }
    }
}

/// Entry persona (`outlook`), kept as an enum for stable configuration/caller ergonomics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Persona {
    #[default]
    Outlook,
}

impl Persona {
    /// Detects entry persona (pure Microsoft Outlook).
    pub fn detect() -> Self {
        Self::Outlook
    }

    pub fn bin_name(self) -> &'static str {
        match self {
            Self::Outlook => "outlook",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Entra ID Application (client) ID.
    pub client_id: String,
    /// Entra ID Tenant ID (`common`, `organizations`, domain, or tenant GUID).
    pub tenant_id: String,
    /// Optional OAuth scopes override. Empty uses the standard Microsoft Outlook delegated scope set.
    pub scopes: Vec<String>,
    /// Base URL for Microsoft Graph v1.0 (overridable for sovereign clouds or mock testing).
    pub graph_base_url: String,
    /// Base URL for Entra OAuth2 endpoints (overridable for sovereign clouds or mock testing).
    pub auth_base_url: String,
    /// GitHub `owner/repo` used by `outlook update`.
    pub github_repo: String,
    /// Enable desktop toast/bell notifications in TUI.
    pub notify: bool,
    /// Show left navigation rail in wide layout.
    pub show_nav_rail: bool,
    /// Group emails by `conversation_id` in Mail list (toggleable with `t`).
    pub group_threads: bool,
    /// Focused Inbox filter (toggleable with `F`).
    pub focused_only: bool,
    /// Render inline image thumbnails directly inside terminal Mail views.
    pub inline_images: bool,
    pub load_external_images: bool,
    pub mark_read_mode: MarkReadMode,
    /// Preferred terminal image rendering protocol (`auto`, `kitty`, `iterm2`, `sixel`, `halfblock`).
    pub image_protocol: ImageProtocolPreference,
    /// Custom download directory. Empty defaults to `Downloads/outlook`.
    pub download_dir: String,
    /// Active folder fast delta poll interval (ms) in TUI.
    pub active_poll_ms: u64,
    /// Background folders/unread poll interval (ms).
    pub mail_poll_ms: u64,
    /// Calendar & tasks background poll interval (ms).
    pub calendar_poll_ms: u64,
    /// Optional external token file path (`OUTLOOK_TOKEN_FILE` or `config.toml`), read live on demand.
    pub token_file: String,
    /// Refresh command string (`OUTLOOK_TOKEN_REFRESH_CMD` or `config.toml`), executed when token is missing or within `token_refresh_mins` of expiry.
    pub token_refresh_cmd: String,
    /// Refresh threshold in minutes before token expiry (`OUTLOOK_TOKEN_REFRESH_MINS`, default `5`).
    pub token_refresh_mins: u64,
    /// Allow falling back to `TEAMS_TOKEN_FILE` or `teams-cli` stored M365 tokens when no `outlook-cli` token is configured (`OUTLOOK_SHARE_M365_AUTH`, default `true`).
    pub share_m365_auth: bool,
    /// CLI local cache TTL in seconds (`OUTLOOK_CLI_CACHE_SECS`, default `0`).
    /// Defaults to `0` so CLI invocations fetch fresh unless `OUTLOOK_CLI_CACHE_SECS`, `cli_cache_ttl_secs`, or `--cached` is used.
    pub cli_cache_ttl_secs: u64,
    /// Automatically start and attach to the lightweight background sync daemon (`OUTLOOK_AUTO_DAEMON=1|true`, default `false`).
    pub auto_daemon: bool,
    /// TUI message density (`cozy` or `compact`).
    pub density: DensityMode,
    /// TUI color theme preset (`auto`, `dark`, `light`, `ansi256`, `ansi16`, `nocolor`).
    pub theme: ThemePreset,
    /// Optional named color theme (`default`, `midnight-dark`, `catppuccin-mocha`, `tokyo-night`,
    /// `nord`, `dracula`, or any custom `.toml` theme stem). Takes precedence over `theme` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_name: Option<String>,
    /// User-pinned mail folder IDs shown at the top of the Mail sidebar.
    pub favorite_folders: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            client_id: first_non_empty_env(&[
                "OUTLOOK_CLIENT_ID",
                "TEAMS_CLIENT_ID",
                "AZURE_CLIENT_ID",
            ])
            .unwrap_or_else(|| DEFAULT_PUBLIC_CLIENT_ID.to_string()),
            tenant_id: first_non_empty_env(&[
                "OUTLOOK_TENANT_ID",
                "TEAMS_TENANT_ID",
                "AZURE_TENANT_ID",
            ])
            .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
            scopes: Vec::new(),
            graph_base_url: first_non_empty_env(&["OUTLOOK_GRAPH_BASE_URL"])
                .unwrap_or_else(|| DEFAULT_GRAPH_BASE_URL.to_string()),
            auth_base_url: first_non_empty_env(&["OUTLOOK_AUTH_BASE_URL"])
                .unwrap_or_else(|| DEFAULT_AUTH_BASE_URL.to_string()),
            github_repo: first_non_empty_env(&["OUTLOOK_GITHUB_REPO"])
                .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string()),
            notify: true,
            show_nav_rail: true,
            group_threads: true,
            focused_only: false,
            inline_images: true,
            load_external_images: false,
            mark_read_mode: MarkReadMode::default(),
            image_protocol: first_non_empty_env(&[
                "OUTLOOK_IMAGE_PROTOCOL",
                "TEAMS_IMAGE_PROTOCOL",
            ])
            .and_then(|s| ImageProtocolPreference::parse_str(&s))
            .unwrap_or_default(),
            download_dir: String::new(),
            active_poll_ms: 5_000,
            mail_poll_ms: 15_000,
            calendar_poll_ms: 60_000,
            token_file: std::env::var("OUTLOOK_TOKEN_FILE")
                .ok()
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            token_refresh_cmd: std::env::var("OUTLOOK_TOKEN_REFRESH_CMD")
                .ok()
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            token_refresh_mins: std::env::var("OUTLOOK_TOKEN_REFRESH_MINS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(5),
            share_m365_auth: std::env::var("OUTLOOK_SHARE_M365_AUTH")
                .ok()
                .and_then(|s| parse_env_bool(&s))
                .unwrap_or(true),
            cli_cache_ttl_secs: std::env::var("OUTLOOK_CLI_CACHE_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0),
            auto_daemon: std::env::var("OUTLOOK_AUTO_DAEMON")
                .ok()
                .and_then(|s| parse_env_bool(&s))
                .unwrap_or(false),
            density: DensityMode::default(),
            theme: ThemePreset::default(),
            theme_name: None,
            favorite_folders: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn load() -> Self {
        let Ok(mut cfg) = Self::load_from(&config_file_path()) else {
            return Self::default();
        };
        // Environment variables take precedence over file values when set.
        if let Some(cid) =
            first_non_empty_env(&["OUTLOOK_CLIENT_ID", "TEAMS_CLIENT_ID", "AZURE_CLIENT_ID"])
        {
            cfg.client_id = cid;
        }
        if let Some(tid) =
            first_non_empty_env(&["OUTLOOK_TENANT_ID", "TEAMS_TENANT_ID", "AZURE_TENANT_ID"])
        {
            cfg.tenant_id = tid;
        }
        if let Some(gurl) = first_non_empty_env(&["OUTLOOK_GRAPH_BASE_URL"]) {
            cfg.graph_base_url = gurl;
        }
        if let Some(aurl) = first_non_empty_env(&["OUTLOOK_AUTH_BASE_URL"]) {
            cfg.auth_base_url = aurl;
        }
        if let Some(repo) = first_non_empty_env(&["OUTLOOK_GITHUB_REPO"]) {
            cfg.github_repo = repo;
        }
        if let Some(tf) = first_non_empty_env(&["OUTLOOK_TOKEN_FILE"]) {
            cfg.token_file = tf;
        }
        if let Some(rcmd) = first_non_empty_env(&["OUTLOOK_TOKEN_REFRESH_CMD"]) {
            cfg.token_refresh_cmd = rcmd;
        }
        if let Ok(rmins) = std::env::var("OUTLOOK_TOKEN_REFRESH_MINS") {
            if let Ok(parsed) = rmins.trim().parse::<u64>() {
                cfg.token_refresh_mins = parsed;
            }
        }
        if let Ok(share) = std::env::var("OUTLOOK_SHARE_M365_AUTH") {
            if let Some(parsed) = parse_env_bool(&share) {
                cfg.share_m365_auth = parsed;
            }
        }
        if let Ok(ttl) = std::env::var("OUTLOOK_CLI_CACHE_SECS") {
            if let Ok(parsed) = ttl.trim().parse::<u64>() {
                cfg.cli_cache_ttl_secs = parsed;
            }
        }
        if let Ok(ad) = std::env::var("OUTLOOK_AUTO_DAEMON") {
            if let Some(parsed) = parse_env_bool(&ad) {
                cfg.auto_daemon = parsed;
            }
        }
        if let Some(proto) =
            first_non_empty_env(&["OUTLOOK_IMAGE_PROTOCOL", "TEAMS_IMAGE_PROTOCOL"])
        {
            if let Some(parsed) = ImageProtocolPreference::parse_str(&proto) {
                cfg.image_protocol = parsed;
            }
        }
        cfg
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {}", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("Failed to parse config file: {}", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        #[cfg(test)]
        if std::env::var_os("OUTLOOK_CONFIG_DIR").is_none() {
            return Ok(());
        }
        self.save_to(&config_file_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let raw = toml::to_string_pretty(self).context("Failed to serialize config")?;
        write_atomic_config(path, raw.as_bytes())
            .with_context(|| format!("Failed to save config: {}", path.display()))
    }

    pub fn effective_scopes(&self) -> Vec<String> {
        if !self.scopes.is_empty() {
            return self.scopes.clone();
        }
        crate::auth::DEFAULT_SCOPES
            .iter()
            .map(|scope| scope.to_string())
            .collect()
    }

    pub fn resolved_download_dir(&self) -> PathBuf {
        if self.download_dir.trim().is_empty() {
            default_download_dir()
        } else {
            expand_tilde(self.download_dir.trim())
        }
    }

    pub fn resolved_token_file(&self) -> Option<PathBuf> {
        let trimmed = self.token_file.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(expand_tilde(trimmed))
        }
    }
}

fn first_non_empty_env(keys: &[&str]) -> Option<String> {
    for &key in keys {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_env_bool(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}
