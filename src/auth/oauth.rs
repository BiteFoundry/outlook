//! OAuth 2.0 login and single-flight refresh flows backed by [`bitefoundry_auth::M365AuthManager`].

use anyhow::{anyhow, bail, Context, Result};
use bitefoundry_auth::M365LoginOptions;
use serde::Deserialize;

use crate::http::TlsHintExt;

use super::{
    diagnostics::{parse_jwt_claims, stored_tokens_from_jwt, strip_bearer_prefix},
    env_client_secret, is_scope_consent_error, AuthManager, LoginOptions, StoredTokens,
    OPTIONAL_DIRECTORY_SCOPE,
};

impl AuthManager {
    /// Exchanges a refresh token, keeping sessions alive when the tenant never granted
    /// `User.ReadBasic.All`: a session whose access token lacks it is refreshed without it, and a
    /// consent rejection of the full list is retried once without it.
    pub(super) async fn post_refresh_token_form(
        &self,
        token_url: &str,
        client_id: &str,
        refresh_token: &str,
        current_access_token: &str,
    ) -> Result<TokenResponse> {
        let full = self.effective_scopes_string();
        let reduced = self.scopes_string_without_directory();
        let session_lacks_directory = parse_jwt_claims(current_access_token)
            .filter(|claims| !claims.scopes.is_empty())
            .is_some_and(|claims| {
                !claims
                    .scopes
                    .iter()
                    .any(|scope| scope.eq_ignore_ascii_case(OPTIONAL_DIRECTORY_SCOPE))
            });
        let first = match reduced.as_deref() {
            Some(reduced) if session_lacks_directory => reduced,
            _ => full.as_str(),
        };
        let send = |scope: String| async move {
            let params = [
                ("client_id", client_id),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("scope", scope.as_str()),
            ];
            self.post_token_form(token_url, &params).await
        };
        match send(first.to_string()).await {
            Ok(response) => Ok(response),
            Err(err) => match reduced {
                Some(reduced)
                    if reduced != first && is_scope_consent_error(&format!("{err:#}")) =>
                {
                    send(reduced).await
                }
                _ => Err(err),
            },
        }
    }

    pub async fn login(&self, opts: &LoginOptions) -> Result<StoredTokens> {
        let client_id = opts
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.client_id)
            .to_string();
        let tenant_id = opts
            .tenant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.tenant_id)
            .to_string();

        // 1. Direct Access Token
        if let Some(raw_token) = opts
            .access_token
            .as_deref()
            .map(strip_bearer_prefix)
            .filter(|s| !s.is_empty())
        {
            let mut stored = stored_tokens_from_jwt(
                raw_token,
                None,
                None,
                &client_id,
                &tenant_id,
                "access_token",
            );
            if opts
                .client_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
            {
                stored.client_id = client_id;
            }
            if opts
                .tenant_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
            {
                stored.tenant_id = tenant_id;
            }
            return self.store_tokens(stored).await;
        }

        // 2. Client Credentials (explicit option takes precedence over device_code; env var applies if not device_code)
        if let Some(secret) = opts
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let m365_tok = self
                .m365
                .login_client_credentials(Some(&client_id), Some(&tenant_id), secret)
                .await?;
            return self
                .store_tokens(StoredTokens::from_m365(m365_tok, "client_credentials"))
                .await;
        }

        if !opts.device_code {
            if let Some(secret) = env_client_secret() {
                let m365_tok = self
                    .m365
                    .login_client_credentials(Some(&client_id), Some(&tenant_id), &secret)
                    .await?;
                return self
                    .store_tokens(StoredTokens::from_m365(m365_tok, "client_credentials"))
                    .await;
            }
        }

        // 3. Device Code Flow
        if opts.device_code {
            let m365_opts = M365LoginOptions {
                client_id: Some(client_id),
                tenant_id: Some(tenant_id),
                scopes: Some(self.config.effective_scopes()),
                ..M365LoginOptions::default()
            };
            let m365_tok = self
                .m365
                .login_device_code(&m365_opts, |prompt| {
                    eprintln!("\n[Microsoft Outlook Login - Device Code]");
                    eprintln!("Open the following URL in your browser and enter the code:");
                    eprintln!("  URL : {}", prompt.verification_uri);
                    eprintln!("  Code: {}", prompt.user_code);
                    if let Some(msg) = prompt.message.as_deref().filter(|s| !s.trim().is_empty()) {
                        eprintln!("  {}", msg.trim());
                    }
                    eprintln!();
                })
                .await
                .map_err(|err| self.with_consent_hint(err))?;
            return self
                .store_tokens(StoredTokens::from_m365(m365_tok, "device_code"))
                .await;
        }

        // 4. Interactive Browser Flow (Authorization Code + PKCE)
        let stored = self
            .login_pkce_loopback(&client_id, &tenant_id, opts.port)
            .await
            .map_err(|err| self.with_consent_hint(err))?;
        self.store_tokens(stored).await
    }

    /// Serializes OAuth refreshes via `refresh_mutex` and releases `self.tokens` across the network call.
    pub(super) async fn refresh_oauth_serialized(
        &self,
        expected_failed_token: Option<&str>,
        min_valid_skew_secs: Option<i64>,
    ) -> Result<StoredTokens> {
        let _refresh_guard = self.refresh_mutex.lock().await;

        let current_opt = { self.tokens.read().await.clone() };
        if let Some(failed_tok) = expected_failed_token {
            if let Some(ref cur) = current_opt {
                if cur.access_token != failed_tok && !cur.is_expired_soon(30) {
                    return Ok(cur.clone());
                }
            }
            if let Ok(Some(disk_tok)) = self.load_from_configured_source() {
                if disk_tok.access_token != failed_tok && !disk_tok.is_expired_soon(10) {
                    let mut guard = self.tokens.write().await;
                    *guard = Some(disk_tok.clone());
                    return Ok(disk_tok);
                }
            }
        } else if let Some(skew_secs) = min_valid_skew_secs {
            if let Some(ref cur) = current_opt {
                if !cur.is_expired_soon(skew_secs) {
                    return Ok(cur.clone());
                }
            }
        }

        let current = current_opt
            .ok_or_else(|| anyhow!("No stored token found. Run 'outlook login' first."))?;

        let token_url = self.m365.token_endpoint(&current.tenant_id);

        let token_resp = if let Some(rt) = current
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.post_refresh_token_form(
                &token_url,
                current.client_id.as_str(),
                rt,
                &current.access_token,
            )
            .await?
        } else if current.auth_mode == "client_credentials" {
            let secret = env_client_secret().ok_or_else(|| {
                anyhow!("OUTLOOK_CLIENT_SECRET environment variable is required to refresh client_credentials token.")
            })?;
            let params = [
                ("client_id", current.client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("grant_type", "client_credentials"),
                ("scope", "https://graph.microsoft.com/.default"),
            ];
            self.post_token_form(&token_url, &params).await?
        } else {
            bail!("Cannot refresh token (no refresh_token). Run 'outlook login' again.");
        };

        let expires_in = token_resp.expires_in.unwrap_or(3600).max(60);
        let claims = parse_jwt_claims(&token_resp.access_token).unwrap_or_default();
        let updated = StoredTokens {
            access_token: token_resp.access_token,
            refresh_token: token_resp.refresh_token.or(current.refresh_token),
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            client_id: current.client_id,
            tenant_id: current.tenant_id,
            user_id: current.user_id.or(claims.user_id),
            user_display_name: current.user_display_name.or(claims.user_display_name),
            user_email: current.user_email.or(claims.user_email),
            auth_mode: current.auth_mode,
        };

        let mut guard = self.tokens.write().await;
        self.persist_tokens(&updated)?;
        *guard = Some(updated.clone());
        Ok(updated)
    }

    pub(super) async fn post_token_form(
        &self,
        url: &str,
        params: &[(&str, &str)],
    ) -> Result<TokenResponse> {
        let mut req = self.http.post(url).form(params);
        if let Ok(origin) = std::env::var("OUTLOOK_TOKEN_ORIGIN") {
            let trimmed = origin.trim();
            if !trimmed.is_empty() {
                req = req.header("Origin", trimmed);
            }
        }
        let res = req
            .send()
            .await
            .context("Failed to send OAuth token request")
            .tls_hint()?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<OAuthErrorResponse>(&text) {
                let desc = err.error_description.unwrap_or_default();
                bail!("OAuth token error ({} - {}): {}", status, err.error, desc);
            }
            bail!("OAuth token error ({}): {}", status, text);
        }
        serde_json::from_str::<TokenResponse>(&text).context("Failed to parse OAuth token JSON")
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct TokenResponse {
    pub(super) access_token: String,
    #[serde(default)]
    pub(super) refresh_token: Option<String>,
    #[serde(default)]
    pub(super) expires_in: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct OAuthErrorResponse {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}
