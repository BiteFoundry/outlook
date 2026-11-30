//! External token brokers (`OUTLOOK_ACCESS_TOKEN`, `OUTLOOK_TOKEN_FILE`, `OUTLOOK_TOKEN_REFRESH_CMD`)
//! backed by [`bitefoundry_auth::ExternalTokenBroker`].

use std::path::Path;

use anyhow::{bail, Context, Result};
use bitefoundry_auth::{parse_external_token_payload, ExternalTokenSource, ResolvedExternalToken};

use crate::config::AppConfig;

use super::{
    diagnostics::{
        parse_jwt_claims, stored_tokens_from_jwt, stored_tokens_from_jwt_with_claims,
        strip_bearer_prefix,
    },
    AuthManager, StoredTokens,
};

impl AuthManager {
    pub(super) fn cached_env_access_token(&self) -> Option<StoredTokens> {
        let resolved = self.external_broker.load_env_token()?;
        Some(resolved_to_stored(resolved, "env_token", &self.config))
    }

    pub(super) fn cached_external_token_file(&self, path: &Path) -> Result<StoredTokens> {
        let resolved = self.external_broker.load_token_file(path)?;
        Ok(resolved_to_stored(resolved, "token_file", &self.config))
    }

    pub(super) fn cached_shared_teams_token_file(&self, path: &Path) -> Result<StoredTokens> {
        let resolved = self.shared_broker.load_token_file(path)?;
        Ok(resolved_to_stored(
            resolved,
            "shared_teams_token_file",
            &self.config,
        ))
    }

    pub(super) async fn run_external_refresh_cmd(
        &self,
        current: Option<&StoredTokens>,
        allow_cooldown: bool,
    ) -> Result<StoredTokens> {
        let current_resolved = current.map(stored_to_resolved);
        let refreshed = self
            .external_broker
            .refresh_via_command(current_resolved.as_ref(), allow_cooldown)
            .await?;
        let auth_mode = match refreshed.source {
            ExternalTokenSource::TokenFile(_) => "token_file",
            ExternalTokenSource::RefreshCmd => "refresh_cmd",
            ExternalTokenSource::Env => "env_token",
        };
        let stored = resolved_to_stored(refreshed, auth_mode, &self.config);
        if auth_mode == "refresh_cmd" {
            *self.tokens.write().await = Some(stored.clone());
        }
        Ok(stored)
    }
}

pub(super) fn env_access_token(config: &AppConfig) -> Option<StoredTokens> {
    let raw = std::env::var("OUTLOOK_ACCESS_TOKEN").ok()?;
    env_access_token_from_str(&raw, config)
}

pub(super) fn env_access_token_from_str(raw: &str, config: &AppConfig) -> Option<StoredTokens> {
    let trimmed = strip_bearer_prefix(raw);
    if trimmed.is_empty() {
        return None;
    }
    Some(stored_tokens_from_jwt(
        trimmed,
        None,
        None,
        &config.client_id,
        &config.tenant_id,
        "env_token",
    ))
}

/// Reads an external access token (raw JWT or JSON from Azure CLI / `StoredTokens`)
/// from `path`, normalizing BOM, optional `Bearer ` prefix, and JWT claims.
pub fn read_external_token_file(path: &Path, config: &AppConfig) -> Result<StoredTokens> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read external token file: {}", path.display()))?;
    let cleaned = raw.trim_start_matches('\u{feff}').trim();
    if cleaned.is_empty() {
        bail!("Token file is empty: {}", path.display());
    }
    let resolved =
        parse_external_token_payload(&raw, ExternalTokenSource::TokenFile(path.to_path_buf()))
            .with_context(|| format!("Failed to parse external token file: {}", path.display()))?;
    let mut stored = resolved_to_stored(resolved, "token_file", config);
    if cleaned.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(cleaned) {
            let pick = |keys: &[&str]| {
                keys.iter().find_map(|k| {
                    val.get(*k)
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
            };
            if stored.user_id.is_none() {
                stored.user_id = pick(&["user_id", "userId"]);
            }
            if stored.user_display_name.is_none() {
                stored.user_display_name = pick(&["user_display_name", "userDisplayName"]);
            }
            if stored.user_email.is_none() {
                stored.user_email = pick(&["user_email", "userEmail"]);
            }
        }
    }
    Ok(stored)
}

fn resolved_to_stored(
    resolved: ResolvedExternalToken,
    auth_mode: &str,
    config: &AppConfig,
) -> StoredTokens {
    let claims = parse_jwt_claims(&resolved.access_token).unwrap_or_default();
    let mut stored = stored_tokens_from_jwt_with_claims(
        resolved.access_token,
        claims,
        resolved.refresh_token,
        resolved.expires_at_unix,
        &config.client_id,
        &config.tenant_id,
        auth_mode,
    );
    if let Some(cid) = resolved.client_id {
        stored.client_id = cid;
    }
    if let Some(tid) = resolved.tenant_id {
        stored.tenant_id = tid;
    }
    stored
}

fn stored_to_resolved(stored: &StoredTokens) -> ResolvedExternalToken {
    let source = match stored.auth_mode.as_str() {
        "env_token" => ExternalTokenSource::Env,
        "refresh_cmd" => ExternalTokenSource::RefreshCmd,
        _ => ExternalTokenSource::TokenFile(std::path::PathBuf::new()),
    };
    ResolvedExternalToken {
        access_token: stored.access_token.clone(),
        refresh_token: stored.refresh_token.clone(),
        expires_at_unix: Some(stored.expires_at),
        client_id: Some(stored.client_id.clone()),
        tenant_id: Some(stored.tenant_id.clone()),
        source,
    }
}
