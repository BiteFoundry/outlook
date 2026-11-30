//! OAuth 2.0 PKCE (`S256`) loopback login backed by [`bitefoundry_auth::pkce`].

use std::time::Duration;

use anyhow::{Context, Result};
use bitefoundry_auth::pkce::{
    await_loopback_callback, generate_oauth_state,
    should_open_browser_with_env as auth_should_open_browser_with_env, PkceChallenge,
};
use tokio::net::TcpListener;
use url::Url;

use super::{
    diagnostics::parse_jwt_claims, AuthManager, StoredTokens, LOGIN_CALLBACK_TIMEOUT_SECS,
};

impl AuthManager {
    pub(super) async fn login_pkce_loopback(
        &self,
        client_id: &str,
        tenant_id: &str,
        preferred_port: Option<u16>,
    ) -> Result<StoredTokens> {
        let pkce = PkceChallenge::generate();
        let expected_state = generate_oauth_state();

        let bind_port = preferred_port.unwrap_or(0);
        let listener = TcpListener::bind(("127.0.0.1", bind_port))
            .await
            .with_context(|| {
                format!("Failed to bind local callback port (127.0.0.1:{bind_port})")
            })?;
        let actual_port = listener.local_addr()?.port();
        let redirect_uri = format!("http://localhost:{actual_port}");
        let scope = self.effective_scopes_string();

        let mut auth_url = Url::parse(&self.m365.authorize_endpoint(tenant_id))
            .context("Failed to build authorize URL")?;
        auth_url
            .query_pairs_mut()
            .append_pair("client_id", client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_mode", "query")
            .append_pair("scope", &scope)
            .append_pair("state", &expected_state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", pkce.method());

        eprintln!("\n[Microsoft Outlook Login - Browser Auth (PKCE)]");
        eprintln!("If the browser does not open automatically, copy and open the URL below:");
        eprintln!("{}\n", auth_url.as_str());

        if should_open_browser() {
            let _ = open::that(auth_url.as_str());
        }

        let callback = await_loopback_callback(
            listener,
            &expected_state,
            Duration::from_secs(LOGIN_CALLBACK_TIMEOUT_SECS),
            "Microsoft Outlook CLI",
        )
        .await?;

        let token_url = self.m365.token_endpoint(tenant_id);
        let params = [
            ("client_id", client_id),
            ("grant_type", "authorization_code"),
            ("code", callback.code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("code_verifier", pkce.verifier.as_str()),
            ("scope", scope.as_str()),
        ];
        let tok = self.post_token_form(&token_url, &params).await?;
        let expires_in = tok.expires_in.unwrap_or(3600).max(60);
        let claims = parse_jwt_claims(&tok.access_token).unwrap_or_default();

        Ok(StoredTokens {
            access_token: tok.access_token,
            refresh_token: tok.refresh_token,
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            client_id: client_id.to_string(),
            tenant_id: tenant_id.to_string(),
            user_id: claims.user_id,
            user_display_name: claims.user_display_name,
            user_email: claims.user_email,
            auth_mode: "pkce".to_string(),
        })
    }
}

#[cfg(test)]
pub(super) fn should_open_browser_with_env(
    is_unix_non_macos: bool,
    no_browser: Option<&str>,
    display: Option<&str>,
    wayland_display: Option<&str>,
    wsl_distro_name: Option<&str>,
) -> bool {
    auth_should_open_browser_with_env(
        is_unix_non_macos,
        no_browser,
        None,
        display,
        wayland_display,
        wsl_distro_name,
    )
}

pub(super) fn should_open_browser() -> bool {
    let no_browser = std::env::var("OUTLOOK_NO_BROWSER")
        .ok()
        .or_else(|| std::env::var("TEAMS_NO_BROWSER").ok());
    auth_should_open_browser_with_env(
        cfg!(all(unix, not(target_os = "macos"))),
        no_browser.as_deref(),
        std::env::var("SSH_CONNECTION").ok().as_deref(),
        std::env::var("DISPLAY").ok().as_deref(),
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("WSL_DISTRO_NAME").ok().as_deref(),
    )
}

#[cfg(test)]
pub(super) async fn accept_pkce_callback(
    listener: TcpListener,
    expected_state: &str,
) -> Result<String> {
    let result = await_loopback_callback(
        listener,
        expected_state,
        Duration::from_secs(LOGIN_CALLBACK_TIMEOUT_SECS),
        "Microsoft Outlook CLI",
    )
    .await?;
    Ok(result.code)
}
