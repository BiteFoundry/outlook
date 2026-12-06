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

pub use bitefoundry_media::{ImageProtocolPreference, TypographyPreference};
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
    /// Local cache TTL in seconds for CLI, HTTP and MCP listings (`OUTLOOK_CLI_CACHE_SECS`, default `60`).
    /// A listing reuses the cache only while a complete fetch of the same folder, calendar window or
    /// task filter is younger than this; `0` always fetches fresh.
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
    /// Desktop-font reader masthead (`off`, `sans`, `serif`); `off` keeps the subject in the
    /// scrolled reader.
    #[serde(default)]
    pub typography: TypographyPreference,
    /// User-pinned mail folder IDs shown at the top of the Mail sidebar.
    pub favorite_folders: Vec<String>,
}

// Declare each setting once so applying an override and removing it before saving stay in sync.
macro_rules! env_overrides {
    ($($field:ident: $ty:ty = $lookup:expr),+ $(,)?) => {
        #[derive(Default, PartialEq)]
        struct EnvOverrides {
            $($field: Option<$ty>,)+
        }

        impl EnvOverrides {
            fn from_env() -> Self {
                Self { $($field: $lookup,)+ }
            }

            fn apply_to(self, cfg: &mut AppConfig) {
                $(if let Some(value) = self.$field {
                    cfg.$field = value;
                })+
            }

            fn restore_stored(&self, cfg: &mut AppConfig, table: &toml::Table) {
                let builtin = AppConfig::builtin_defaults();
                $(if self.$field.as_ref() == Some(&cfg.$field) {
                    let key = stringify!($field);
                    cfg.$field = if table.contains_key(key) {
                        table[key].clone().try_into().unwrap_or(builtin.$field)
                    } else {
                        builtin.$field
                    };
                })+
            }
        }
    };
}

env_overrides! {
    client_id: String = first_non_empty_env(&["OUTLOOK_CLIENT_ID", "TEAMS_CLIENT_ID", "AZURE_CLIENT_ID"]),
    tenant_id: String = first_non_empty_env(&["OUTLOOK_TENANT_ID", "TEAMS_TENANT_ID", "AZURE_TENANT_ID"]),
    graph_base_url: String = first_non_empty_env(&["OUTLOOK_GRAPH_BASE_URL"]),
    auth_base_url: String = first_non_empty_env(&["OUTLOOK_AUTH_BASE_URL"]),
    github_repo: String = first_non_empty_env(&["OUTLOOK_GITHUB_REPO"]),
    token_file: String = first_non_empty_env(&["OUTLOOK_TOKEN_FILE"]),
    token_refresh_cmd: String = first_non_empty_env(&["OUTLOOK_TOKEN_REFRESH_CMD"]),
    token_refresh_mins: u64 = first_non_empty_env(&["OUTLOOK_TOKEN_REFRESH_MINS"]).and_then(|s| s.parse().ok()),
    share_m365_auth: bool = first_non_empty_env(&["OUTLOOK_SHARE_M365_AUTH"]).and_then(|s| parse_env_bool(&s)),
    cli_cache_ttl_secs: u64 = first_non_empty_env(&["OUTLOOK_CLI_CACHE_SECS"]).and_then(|s| s.parse().ok()),
    auto_daemon: bool = first_non_empty_env(&["OUTLOOK_AUTO_DAEMON"]).and_then(|s| parse_env_bool(&s)),
    image_protocol: ImageProtocolPreference = first_non_empty_env(&["OUTLOOK_IMAGE_PROTOCOL", "TEAMS_IMAGE_PROTOCOL"])
        .and_then(|s| ImageProtocolPreference::parse_str(&s)),
}

/// Why `config.toml` cannot be used, when it exists but does not parse. Commands then run on
/// defaults, and `AppConfig::save` refuses to replace the file, so the user's settings survive.
fn config_file_error(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let err = toml::from_str::<AppConfig>(&raw).err()?;
    Some(format!(
        "{} is not valid: {}",
        path.display(),
        err.message()
    ))
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut cfg = Self::builtin_defaults();
        EnvOverrides::from_env().apply_to(&mut cfg);
        cfg
    }
}

impl AppConfig {
    fn builtin_defaults() -> Self {
        Self {
            client_id: DEFAULT_PUBLIC_CLIENT_ID.to_string(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            scopes: Vec::new(),
            graph_base_url: DEFAULT_GRAPH_BASE_URL.to_string(),
            auth_base_url: DEFAULT_AUTH_BASE_URL.to_string(),
            github_repo: DEFAULT_GITHUB_REPO.to_string(),
            notify: true,
            show_nav_rail: true,
            group_threads: true,
            focused_only: false,
            inline_images: true,
            load_external_images: false,
            mark_read_mode: MarkReadMode::default(),
            image_protocol: ImageProtocolPreference::default(),
            download_dir: String::new(),
            active_poll_ms: 5_000,
            mail_poll_ms: 15_000,
            calendar_poll_ms: 60_000,
            token_file: String::new(),
            token_refresh_cmd: String::new(),
            token_refresh_mins: 5,
            share_m365_auth: true,
            cli_cache_ttl_secs: 60,
            auto_daemon: false,
            density: DensityMode::default(),
            theme: ThemePreset::default(),
            theme_name: None,
            typography: TypographyPreference::Off,
            favorite_folders: Vec::new(),
        }
    }

    pub fn load() -> Self {
        let path = config_file_path();
        let mut cfg = Self::load_from(&path).unwrap_or_else(|_| {
            if let Some(err) = config_file_error(&path) {
                eprintln!("Warning: {err}. Using default settings; the file is left unchanged.");
            }
            Self::builtin_defaults()
        });
        EnvOverrides::from_env().apply_to(&mut cfg);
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
        let path = config_file_path();
        if let Some(err) = config_file_error(&path) {
            anyhow::bail!("{err}. Fix or remove it first; it was left unchanged.");
        }
        let env = EnvOverrides::from_env();
        if env == EnvOverrides::default() {
            return self.save_to(&path);
        }
        self.for_saving(&env, &path).save_to(&path)
    }

    fn for_saving(&self, env: &EnvOverrides, path: &Path) -> Self {
        let stored = fs::read_to_string(path)
            .ok()
            .and_then(|raw| raw.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let mut cfg = self.clone();
        env.restore_stored(&mut cfg, &stored);
        cfg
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
