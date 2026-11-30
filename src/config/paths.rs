use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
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

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `data` to `path` using a unique temp file (`create_new(true)`),
/// flushing before rename and avoiding naked deletion of the destination before the
/// replacement is ready. Files whose name contains `"credentials"` or `"drafts"` default to `0o600` on Unix.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let is_secret = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            let lower = n.to_ascii_lowercase();
            lower.contains("credentials") || lower.contains("drafts")
        })
        .unwrap_or(false);
    write_atomic_with_mode(path, data, is_secret)
}

/// Atomically writes `data` to `path` with `0o600` permissions at creation time on Unix.
pub fn write_atomic_0600(path: &Path, data: &[u8]) -> Result<()> {
    write_atomic_with_mode(path, data, true)
}

fn write_atomic_with_mode(path: &Path, data: &[u8], mode_0600: bool) -> Result<()> {
    let target: std::borrow::Cow<'_, Path> = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if mode_0600 {
                anyhow::bail!(
                    "Refusing to write secret file through symlink: {}",
                    path.display()
                );
            }
            let resolved = fs::canonicalize(path).with_context(|| {
                format!(
                    "Refusing to write through dangling or unresolvable symlink: {}",
                    path.display()
                )
            })?;
            if resolved.is_dir() {
                anyhow::bail!(
                    "Refusing to overwrite directory via symlink: {} -> {}",
                    path.display(),
                    resolved.display()
                );
            }
            std::borrow::Cow::Owned(resolved)
        }
        _ => std::borrow::Cow::Borrowed(path),
    };
    let target_path = target.as_ref();
    ensure_parent(target_path)?;
    let parent = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{pid}.{seq}.tmp"));

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if mode_0600 {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = mode_0600;

    let write_res = (|| -> Result<()> {
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("Failed to create temp file: {}", tmp.display()))?;
        file.write_all(data)
            .with_context(|| format!("Failed to write temp file: {}", tmp.display()))?;
        file.flush()
            .with_context(|| format!("Failed to flush temp file: {}", tmp.display()))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Err(rename_err) = fs::rename(&tmp, target_path) {
        if let Err(replace_err) =
            replace_existing_with_backup(&tmp, target_path, parent, name, pid, seq, rename_err)
        {
            let _ = fs::remove_file(&tmp);
            return Err(replace_err);
        }
    }
    Ok(())
}

fn replace_existing_with_backup(
    tmp: &Path,
    path: &Path,
    parent: &Path,
    name: &str,
    pid: u32,
    seq: u64,
    original_err: std::io::Error,
) -> Result<()> {
    if path.symlink_metadata().is_err() {
        return Err(original_err)
            .with_context(|| format!("Failed to save file: {}", path.display()));
    }
    let backup = parent.join(format!(".{name}.{pid}.{seq}.bak"));
    fs::rename(path, &backup)
        .with_context(|| format!("Failed to back up existing file: {}", path.display()))?;
    match fs::rename(tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(err) => {
            let _ = fs::rename(&backup, path);
            Err(err).with_context(|| format!("Atomic file save failed: {}", path.display()))
        }
    }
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
