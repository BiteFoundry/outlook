use std::{path::PathBuf, sync::atomic::Ordering};

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;

use crate::config::legacy_teams_config_dir;

use super::{
    diagnostics::{
        parse_jwt_claims, token_has_outlook_scopes, token_is_outlook_eligible_or_opaque,
    },
    expand_tilde_path, format_local_exp,
    token_store::{load_tokens_from_path, read_keyring_tokens, should_use_keyring},
    AuthManager, StoredTokens, EXPIRY_SOON_WARNED, LEGACY_TEAMS_KEYRING_SERVICE,
};

impl AuthManager {
    fn resolve_legacy_teams_config_dir(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(ref dir) = self.legacy_teams_dir_override {
            return Some(dir.clone());
        }
        #[cfg(test)]
        if self.token_path_override.is_some() && std::env::var_os("TEAMS_CONFIG_DIR").is_none() {
            // Keep isolated token-path tests from accidentally reading the user's real teams-cli dir.
            return None;
        }
        if self.ephemeral {
            return None;
        }
        legacy_teams_config_dir()
    }

    pub(super) fn resolve_shared_teams_token_file_path(&self) -> Option<PathBuf> {
        if !self.config.share_m365_auth {
            return None;
        }
        #[cfg(test)]
        if self.token_path_override.is_some()
            && self.legacy_teams_dir_override.is_none()
            && std::env::var_os("TEAMS_TOKEN_FILE").is_none()
            && std::env::var_os("TEAMS_CONFIG_DIR").is_none()
        {
            return None;
        }
        if self.ephemeral {
            #[cfg(test)]
            let allow_override = self.legacy_teams_dir_override.is_some();
            #[cfg(not(test))]
            let allow_override = false;
            if !allow_override {
                return None;
            }
        }
        if let Ok(val) = std::env::var("TEAMS_TOKEN_FILE") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(expand_tilde_path(trimmed));
            }
        }
        let teams_dir = self.resolve_legacy_teams_config_dir()?;
        let cfg_path = teams_dir.join("config.toml");
        let raw = std::fs::read_to_string(&cfg_path).ok()?;
        #[derive(Deserialize)]
        struct LegacyTeamsCfg {
            #[serde(default)]
            token_file: String,
        }
        let parsed: LegacyTeamsCfg = toml::from_str(&raw).ok()?;
        let trimmed = parsed.token_file.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(expand_tilde_path(trimmed))
        }
    }

    pub(super) fn load_shared_teams_token_file_if_eligible(&self) -> Option<StoredTokens> {
        if !self.config.share_m365_auth {
            return None;
        }
        let path = self.resolve_shared_teams_token_file_path()?;
        if !path.exists() {
            return None;
        }
        let tok = self.cached_shared_teams_token_file(&path).ok()?;
        if token_is_outlook_eligible_or_opaque(&tok.access_token) {
            Some(tok)
        } else {
            None
        }
    }

    pub(super) fn load_legacy_teams_stored_tokens(&self) -> Option<StoredTokens> {
        if !self.config.share_m365_auth {
            return None;
        }
        if self.ephemeral {
            #[cfg(test)]
            let allow_override = self.legacy_teams_dir_override.is_some();
            #[cfg(not(test))]
            let allow_override = false;
            if !allow_override {
                return None;
            }
        }
        #[cfg(test)]
        let skip_real_keyring = self.ephemeral
            || self.token_path_override.is_some()
            || self.legacy_teams_dir_override.is_some();
        #[cfg(not(test))]
        let skip_real_keyring = self.ephemeral;

        let keyring_tok = if !skip_real_keyring && should_use_keyring() {
            read_keyring_tokens(LEGACY_TEAMS_KEYRING_SERVICE)
        } else {
            None
        };

        let file_tok = self.resolve_legacy_teams_config_dir().and_then(|dir| {
            load_tokens_from_path(&dir.join("credentials.json"))
                .ok()
                .flatten()
        });

        match (keyring_tok, file_tok) {
            (Some(kr), Some(fl)) => {
                if fl.expires_at > kr.expires_at {
                    Some(fl)
                } else {
                    Some(kr)
                }
            }
            (Some(kr), None) => Some(kr),
            (None, Some(fl)) => Some(fl),
            (None, None) => None,
        }
    }

    async fn resolve_current_tokens_raw(&self) -> Option<StoredTokens> {
        let mem_tok = self.tokens.read().await.clone();
        let env_tok = self.cached_env_access_token();
        let file_tok = self
            .config
            .resolved_token_file()
            .and_then(|path| self.cached_external_token_file(&path).ok());

        if let Some(ref mem) = mem_tok {
            if mem.auth_mode == "refresh_cmd" {
                let newer_than_env = match env_tok.as_ref() {
                    None => true,
                    Some(env) => {
                        mem.expires_at > env.expires_at
                            || (mem.expires_at == env.expires_at
                                && mem.access_token != env.access_token)
                    }
                };
                let newer_than_file = match file_tok.as_ref() {
                    None => true,
                    Some(file) => {
                        mem.expires_at > file.expires_at
                            || (mem.expires_at == file.expires_at
                                && mem.access_token != file.access_token)
                    }
                };
                if newer_than_env && newer_than_file {
                    return Some(mem.clone());
                }
            }
        }

        if let Some(env) = env_tok {
            return Some(env);
        }
        if let Some(file) = file_tok {
            return Some(file);
        }
        if mem_tok.is_some() {
            return mem_tok;
        }
        if let Ok(Some(disk)) = self.load_from_configured_source() {
            return Some(disk);
        }
        if let Some(shared_file) = self.load_shared_teams_token_file_if_eligible() {
            return Some(shared_file);
        }
        if let Some(mut teams_tok) = self.load_legacy_teams_stored_tokens() {
            if !teams_tok.is_expired_soon(0) && token_has_outlook_scopes(&teams_tok.access_token) {
                teams_tok.auth_mode = "shared_teams_session".to_string();
                return Some(teams_tok);
            }
        }
        None
    }

    pub async fn current_tokens(&self) -> Option<StoredTokens> {
        if let Some(tok) = self.resolve_current_tokens_raw().await {
            return Some(tok);
        }
        if self.has_refresh_cmd() {
            return self.run_external_refresh_cmd(None, true).await.ok();
        }
        // A teams-cli session that is expired or lacks Outlook scopes is still usable when it carries a
        // refresh token: exchange it silently instead of reporting "sign-in required".
        if self.config.share_m365_auth {
            if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
                let has_refresh_token = teams_tok
                    .refresh_token
                    .as_deref()
                    .is_some_and(|token| !token.trim().is_empty());
                if has_refresh_token {
                    return self.upgrade_shared_teams_session(&teams_tok).await.ok();
                }
            }
        }
        None
    }

    /// Returns a valid Bearer access token, hot-reloading external `credentials.json` / `token_file` updates,
    /// running `OUTLOOK_TOKEN_REFRESH_CMD`, refreshing via OAuth `refresh_token`, or bootstrapping from
    /// shared `teams-cli` M365 tokens when `config.share_m365_auth` is enabled.
    pub async fn valid_access_token(&self) -> Result<String> {
        let has_refresh_cmd = self.has_refresh_cmd();

        if let Some(tok) = self.resolve_current_tokens_raw().await {
            let is_external = matches!(
                tok.auth_mode.as_str(),
                "env_token" | "token_file" | "refresh_cmd" | "shared_teams_token_file"
            );
            if is_external {
                if has_refresh_cmd && tok.auth_mode != "shared_teams_token_file" {
                    let skew_secs = self.external_refresh_skew_secs();
                    if !tok.is_expired_soon(skew_secs) {
                        return Ok(tok.access_token);
                    }
                    let refreshed = self.run_external_refresh_cmd(Some(&tok), true).await?;
                    return Ok(refreshed.access_token);
                }

                if tok.is_expired_soon(0) {
                    if tok.auth_mode == "shared_teams_token_file" {
                        bail!(
                            "Shared Teams token expired (exp: {}, auth_mode={}) — refresh your Teams token or run 'outlook login'.",
                            format_local_exp(tok.expires_at),
                            tok.auth_mode
                        );
                    }
                    bail!(
                        "Token expired (exp: {}, auth_mode={}) — refresh your token and retry. (Auto-refresh supported via OUTLOOK_TOKEN_FILE + OUTLOOK_TOKEN_REFRESH_CMD)",
                        format_local_exp(tok.expires_at),
                        tok.auth_mode
                    );
                }
                if tok.is_expired_soon(300) && !EXPIRY_SOON_WARNED.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "Warning: token expiring soon (exp: {}) — refresh recommended.",
                        format_local_exp(tok.expires_at)
                    );
                }
                return Ok(tok.access_token);
            }

            if tok.auth_mode == "shared_teams_session" {
                if !tok.is_expired_soon(90) && token_has_outlook_scopes(&tok.access_token) {
                    return Ok(tok.access_token);
                }
                if self.can_refresh_token(&tok) {
                    let upgraded = self.upgrade_shared_teams_session(&tok).await?;
                    return Ok(upgraded.access_token);
                }
                if !tok.is_expired_soon(0) && token_has_outlook_scopes(&tok.access_token) {
                    return Ok(tok.access_token);
                }
                bail!("Shared Microsoft 365 session expired. Run 'outlook login' first.");
            }

            if !tok.is_expired_soon(90) {
                return Ok(tok.access_token);
            }
            if has_refresh_cmd {
                let refreshed = self.run_external_refresh_cmd(Some(&tok), true).await?;
                return Ok(refreshed.access_token);
            }
            if let Some(reloaded) = self
                .try_hot_reload_from_disk(&tok.access_token, tok.expires_at)
                .await
            {
                if !reloaded.is_expired_soon(30) {
                    return Ok(reloaded.access_token);
                }
            }
            if self.can_refresh_token(&tok) {
                // Ensure `self.tokens` holds `tok` before refreshing (e.g. if loaded from disk).
                {
                    let mut guard = self.tokens.write().await;
                    if guard.is_none() {
                        *guard = Some(tok.clone());
                    }
                }
                let refreshed = self.refresh_oauth_serialized(None, Some(90)).await?;
                return Ok(refreshed.access_token);
            }
            return Ok(tok.access_token);
        }

        if has_refresh_cmd {
            let refreshed = self.run_external_refresh_cmd(None, true).await?;
            return Ok(refreshed.access_token);
        }

        if let Some(token_path) = self.config.resolved_token_file() {
            let tok = self.cached_external_token_file(&token_path)?;
            if tok.is_expired_soon(0) {
                bail!(
                    "Token expired (exp: {}, auth_mode={}) — refresh your token and retry. (Auto-refresh supported via OUTLOOK_TOKEN_FILE + OUTLOOK_TOKEN_REFRESH_CMD)",
                    format_local_exp(tok.expires_at),
                    tok.auth_mode
                );
            }
            return Ok(tok.access_token);
        }

        if let Ok(Some(reloaded)) = self.load_from_configured_source() {
            let mut guard = self.tokens.write().await;
            *guard = Some(reloaded.clone());
            return Ok(reloaded.access_token);
        }

        // Shared M365 fallback: check teams-cli StoredTokens even if its access token is expired
        // or lacks Outlook scopes, as long as it has a refresh_token we can silently exchange.
        if self.config.share_m365_auth {
            if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
                if !teams_tok.is_expired_soon(90)
                    && token_has_outlook_scopes(&teams_tok.access_token)
                {
                    return Ok(teams_tok.access_token);
                }
                if teams_tok
                    .refresh_token
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
                {
                    let upgraded = self.upgrade_shared_teams_session(&teams_tok).await?;
                    return Ok(upgraded.access_token);
                }
            }
        }

        bail!("Not logged in. Run 'outlook login' first.")
    }

    async fn upgrade_shared_teams_session(&self, teams_tok: &StoredTokens) -> Result<StoredTokens> {
        let _refresh_guard = self.refresh_mutex.lock().await;

        // Re-check in case another concurrent task already cached an Outlook token.
        if let Some(ref mem) = *self.tokens.read().await {
            if !mem.is_expired_soon(30) && token_has_outlook_scopes(&mem.access_token) {
                return Ok(mem.clone());
            }
        }
        if let Ok(Some(disk)) = self.load_from_configured_source() {
            if !disk.is_expired_soon(10) {
                let mut guard = self.tokens.write().await;
                *guard = Some(disk.clone());
                return Ok(disk);
            }
        }

        let rt = teams_tok
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow!("Shared Microsoft 365 session has no refresh token. Run 'outlook login'.")
            })?;

        let token_url = self.token_endpoint(&teams_tok.tenant_id);
        let token_resp = self
            .post_refresh_token_form(
                &token_url,
                teams_tok.client_id.as_str(),
                rt,
                &teams_tok.access_token,
            )
            .await
            .map_err(|err| {
                anyhow!(
                    "Shared Microsoft 365 session could not acquire Outlook scopes ({err}). Run 'outlook login' to consent Outlook permissions."
                )
            })?;

        let expires_in = token_resp.expires_in.unwrap_or(3600).max(60);
        let claims = parse_jwt_claims(&token_resp.access_token).unwrap_or_default();
        let updated = StoredTokens {
            access_token: token_resp.access_token,
            refresh_token: token_resp
                .refresh_token
                .or_else(|| teams_tok.refresh_token.clone()),
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            client_id: teams_tok.client_id.clone(),
            tenant_id: teams_tok.tenant_id.clone(),
            user_id: teams_tok.user_id.clone().or(claims.user_id),
            user_display_name: teams_tok
                .user_display_name
                .clone()
                .or(claims.user_display_name),
            user_email: teams_tok.user_email.clone().or(claims.user_email),
            auth_mode: "shared_teams_session".to_string(),
        };

        let mut guard = self.tokens.write().await;
        self.persist_tokens(&updated)?;
        *guard = Some(updated.clone());
        Ok(updated)
    }

    pub async fn refresh_now(&self) -> Result<StoredTokens> {
        if self.has_refresh_cmd() {
            let current = self.resolve_current_tokens_raw().await;
            return self.run_external_refresh_cmd(current.as_ref(), true).await;
        }
        if self.cached_env_access_token().is_some() {
            bail!("OUTLOOK_ACCESS_TOKEN environment variable token cannot be auto-refreshed (OUTLOOK_TOKEN_REFRESH_CMD is not set).");
        }
        if let Some(path) = self.config.resolved_token_file() {
            return self.cached_external_token_file(&path);
        }
        if let Some(shared_path) = self.resolve_shared_teams_token_file_path() {
            if shared_path.exists() && self.tokens.read().await.is_none() {
                return self.cached_shared_teams_token_file(&shared_path);
            }
        }
        if self.tokens.read().await.is_none() && self.config.share_m365_auth {
            if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
                if self.can_refresh_token(&teams_tok) {
                    return self.upgrade_shared_teams_session(&teams_tok).await;
                }
            }
        }
        self.refresh_oauth_serialized(None, None).await
    }

    /// Refreshes or hot-reloads the token only if it still matches `failed_access_token` (prevents thundering herd on 401).
    pub(crate) async fn refresh_for_failed_token(
        &self,
        failed_access_token: &str,
    ) -> Result<StoredTokens> {
        if self.has_refresh_cmd() {
            let current = self.resolve_current_tokens_raw().await;
            if let Some(ref cur) = current {
                if cur.access_token != failed_access_token && !cur.is_expired_soon(30) {
                    return Ok(cur.clone());
                }
            }
            let refreshed = self
                .run_external_refresh_cmd(current.as_ref(), false)
                .await?;
            if refreshed.access_token == failed_access_token {
                bail!("External token refresh returned the same rejected token.");
            }
            return Ok(refreshed);
        }
        if self.cached_env_access_token().is_some() {
            bail!("OUTLOOK_ACCESS_TOKEN environment variable token cannot be auto-refreshed.");
        }
        if let Some(path) = self.config.resolved_token_file() {
            if let Ok(disk_tok) = self.cached_external_token_file(&path) {
                if disk_tok.access_token != failed_access_token && !disk_tok.is_expired_soon(0) {
                    return Ok(disk_tok);
                }
            }
            bail!("External token file is expired or was rejected. Refresh your token or set OUTLOOK_TOKEN_REFRESH_CMD.");
        }
        if self.tokens.read().await.is_none() {
            if let Some(shared_path) = self.resolve_shared_teams_token_file_path() {
                if shared_path.exists() {
                    if let Ok(disk_tok) = self.cached_shared_teams_token_file(&shared_path) {
                        if disk_tok.access_token != failed_access_token
                            && !disk_tok.is_expired_soon(0)
                            && token_is_outlook_eligible_or_opaque(&disk_tok.access_token)
                        {
                            return Ok(disk_tok);
                        }
                    }
                    bail!("Shared Teams token file was rejected or expired. Refresh your Teams token or run 'outlook login'.");
                }
            }
            if self.config.share_m365_auth {
                if let Some(teams_tok) = self.load_legacy_teams_stored_tokens() {
                    if self.can_refresh_token(&teams_tok) {
                        return self.upgrade_shared_teams_session(&teams_tok).await;
                    }
                }
            }
        }
        self.refresh_oauth_serialized(Some(failed_access_token), None)
            .await
    }
}
