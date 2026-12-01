use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use super::{APP_DIR_NAME, LEGACY_TEAMS_APP_DIR_NAME};

pub fn config_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("OUTLOOK_CONFIG_DIR") {
        if !override_dir.trim().is_empty() {
            return expand_tilde(override_dir.trim());
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

pub fn data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("OUTLOOK_DATA_DIR") {
        if !override_dir.trim().is_empty() {
            return expand_tilde(override_dir.trim());
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

/// Returns the legacy `teams-cli` config directory so `auth.rs` can inspect
/// `teams-cli/config.toml` and `teams-cli/credentials.json` read-only when `share_m365_auth` is enabled.
pub fn legacy_teams_config_dir() -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("TEAMS_CONFIG_DIR") {
        if !override_dir.trim().is_empty() {
            return Some(expand_tilde(override_dir.trim()));
        }
    }
    dirs::config_dir().map(|dir| dir.join(LEGACY_TEAMS_APP_DIR_NAME))
}

/// Canonicalizes `path`, or walks up ancestors until one exists, canonicalizes that ancestor,
/// and re-appends the non-existent tail. Falls back to `std::path::absolute`.
pub fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(canon) = fs::canonicalize(&abs) {
        return canon;
    }
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cur: &Path = &abs;
    while let Some(name) = cur.file_name() {
        tail.push(name);
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
        if let Ok(mut canon) = fs::canonicalize(cur) {
            for component in tail.into_iter().rev() {
                canon.push(component);
            }
            return canon;
        }
    }
    abs
}

pub fn config_file_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn credential_fallback_path() -> PathBuf {
    config_dir().join("credentials.json")
}

/// The pre-0.3.1 draft file, shared by every account on the OS profile. Kept only so
/// [`adopt_legacy_drafts`] can move it; live drafts are per user (see [`drafts_path_for`]).
pub fn drafts_path() -> PathBuf {
    config_dir().join("drafts.json")
}

/// File-system-safe name of a user's bucket: the id with every character outside `[A-Za-z0-9_-]`
/// replaced by `_`, or `default` when the id is unknown.
pub(crate) fn user_bucket(user_id: Option<&str>) -> String {
    user_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or("default")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Per-user draft file: `<config dir>/drafts/<bucket>.json`.
pub fn drafts_path_for(user_id: Option<&str>) -> PathBuf {
    config_dir()
        .join("drafts")
        .join(format!("{}.json", user_bucket(user_id)))
}

/// Moves the legacy shared `drafts.json` to `user_id`'s draft file when that user has none yet,
/// and returns the per-user path. The file is moved, not copied, so exactly one account adopts it;
/// if it cannot be moved it stays where it is and the user starts with an empty store.
pub fn adopt_legacy_drafts(user_id: Option<&str>) -> PathBuf {
    let per_user = drafts_path_for(user_id);
    let legacy = drafts_path();
    if per_user.exists() || !legacy.is_file() || ensure_parent(&per_user).is_err() {
        return per_user;
    }
    if fs::rename(&legacy, &per_user).is_err() && fs::copy(&legacy, &per_user).is_ok() {
        // Rename can fail across volumes; after a successful copy the legacy file must go, or a
        // second account would adopt the same drafts.
        if fs::remove_file(&legacy).is_err() {
            let _ = fs::remove_file(&per_user);
        }
    }
    per_user
}

pub fn db_path(user_id: Option<&str>) -> PathBuf {
    data_dir().join(user_bucket(user_id)).join("cache.db")
}

pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("outlook")
}

pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    }
    Ok(())
}

pub(crate) fn expand_tilde(input: &str) -> PathBuf {
    if input == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = input
        .strip_prefix("~/")
        .or_else(|| input.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(input)
}
