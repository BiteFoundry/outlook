//! Token persistence backed by [`bitefoundry_auth::KeyringTokenStore`] and `0600` atomic files.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
#[cfg(test)]
use bitefoundry_auth::write_atomic_0600;
use bitefoundry_auth::{KeyringStoreConfig, KeyringTokenStore, TokenStore};

use crate::config::credential_fallback_path;

use super::{StoredTokens, KEYRING_SERVICE};

fn outlook_token_store() -> KeyringTokenStore<StoredTokens> {
    let cfg = KeyringStoreConfig::new(KEYRING_SERVICE, credential_fallback_path())
        .with_disable_keyring_env("OUTLOOK_DISABLE_KEYRING");
    KeyringTokenStore::new(cfg)
}

pub(super) fn read_keyring_tokens(service: &str) -> Option<StoredTokens> {
    let cfg = KeyringStoreConfig::new(service, PathBuf::new())
        .with_disable_keyring_env("OUTLOOK_DISABLE_KEYRING");
    KeyringTokenStore::new(cfg).load_keyring()
}

pub fn load_stored_tokens() -> Result<Option<StoredTokens>> {
    outlook_token_store().load_preferring(|kr, fl| fl.expires_at > kr.expires_at)
}

pub fn save_stored_tokens(tokens: &StoredTokens) -> Result<()> {
    let _ = outlook_token_store().save_mirrored(tokens)?;
    Ok(())
}

pub fn delete_stored_tokens() -> Result<()> {
    outlook_token_store().clear()
}

pub(crate) fn load_tokens_from_path(path: &Path) -> Result<Option<StoredTokens>> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read credential file: {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let parsed: StoredTokens = serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse credential file: {}", path.display()))?;
    Ok(Some(parsed))
}

#[cfg(test)]
pub(crate) fn save_tokens_to_path(tokens: &StoredTokens, path: &Path) -> Result<()> {
    let json = serde_json::to_vec_pretty(tokens)?;
    write_atomic_0600(path, &json)?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn delete_tokens_at_path(path: &Path) -> Result<()> {
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("Failed to delete credential file: {}", path.display()))?;
    }
    Ok(())
}

pub(super) fn should_use_keyring() -> bool {
    outlook_token_store().should_use_keyring()
}

#[cfg(test)]
pub(super) fn linux_secret_service_likely_available_with<F>(
    dbus_addr: Option<&str>,
    runtime_failed: bool,
    path_exists: F,
) -> bool
where
    F: Fn(&Path) -> bool,
{
    if runtime_failed {
        return false;
    }
    let Some(raw) = dbus_addr.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };

    for segment in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(params) = segment.strip_prefix("unix:") {
            let mut socket_path: Option<&str> = None;
            for kv in params.split(',') {
                if let Some(p) = kv.trim().strip_prefix("path=") {
                    socket_path = Some(p.trim());
                    break;
                }
            }
            match socket_path {
                Some(p) if !p.is_empty() && path_exists(Path::new(p)) => return true,
                Some(_) => continue,
                None => return true,
            }
        } else {
            return true;
        }
    }

    false
}
