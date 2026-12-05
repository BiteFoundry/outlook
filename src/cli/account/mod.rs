//! Authentication, profile (`whoami`), diagnostics (`doctor`), and TUI launch commands.

mod doctor;

pub(super) use doctor::cmd_doctor;
#[cfg(test)]
pub(super) use doctor::missing_configured_scopes;

use std::io::IsTerminal;

use anyhow::{bail, Result};
use serde_json::json;

use crate::{
    auth::{
        diagnose_access_token_scopes, AuthManager, LoginOptions, StoredTokens,
        TokenScopeDiagnostics,
    },
    config::{self, AppConfig, Persona},
    graph::GraphClient,
    tui,
};

use super::{
    format::format_unix_ts,
    runtime::{error_with_info, open_runtime},
};

pub(super) fn can_auto_launch_browser_login(
    stdin_is_tty: bool,
    stdout_is_tty: bool,
    json_out: bool,
) -> bool {
    stdin_is_tty && stdout_is_tty && !json_out
}

fn has_non_interactive_login_credentials(opts: &LoginOptions) -> bool {
    opts.access_token
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || opts
            .client_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || opts.device_code
        || ["OUTLOOK_CLIENT_SECRET", "AZURE_CLIENT_SECRET"]
            .iter()
            .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()))
}

fn not_authenticated_non_tty_error(persona: Persona) -> anyhow::Error {
    error_with_info(
        "not_authenticated",
        format!(
            "Sign-in required. Run `{} login` in an interactive terminal, or set `OUTLOOK_TOKEN_FILE` / `OUTLOOK_ACCESS_TOKEN`.",
            persona.bin_name()
        ),
        None,
    )
}

pub(super) async fn cmd_tui(
    cfg: &mut AppConfig,
    persona: Persona,
    theme_override: Option<String>,
    no_nerd_fonts: bool,
) -> Result<()> {
    let auth = AuthManager::new(cfg.clone())?;
    if auth.current_tokens().await.is_none() {
        if !can_auto_launch_browser_login(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            false,
        ) {
            return Err(not_authenticated_non_tty_error(persona));
        }
        println!("No stored sign-in credentials found. Starting Microsoft account sign-in.");
        println!(
            "(To use a custom Azure App: {} login --client-id <APP_ID> --tenant-id <TENANT_ID>)",
            persona.bin_name()
        );
        cmd_login(cfg, LoginOptions::default(), false).await?;
        println!();
    }

    let (auth, graph, storage) = open_runtime(cfg, true).await?;
    tui::run_with_options(
        cfg.clone(),
        auth,
        graph,
        storage,
        theme_override,
        no_nerd_fonts,
    )
    .await
}

pub(super) async fn cmd_login(
    cfg: &mut AppConfig,
    opts: LoginOptions,
    json_out: bool,
) -> Result<()> {
    if !has_non_interactive_login_credentials(&opts)
        && !can_auto_launch_browser_login(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            json_out,
        )
    {
        return Err(not_authenticated_non_tty_error(Persona::detect()));
    }
    let mut config_changed = false;
    if let Some(ref cid) = opts.client_id {
        let trimmed = cid.trim();
        if !trimmed.is_empty() && cfg.client_id != trimmed {
            cfg.client_id = trimmed.to_string();
            config_changed = true;
        }
    }
    if let Some(ref tid) = opts.tenant_id {
        let trimmed = tid.trim();
        if !trimmed.is_empty() && cfg.tenant_id != trimmed {
            cfg.tenant_id = trimmed.to_string();
            config_changed = true;
        }
    }
    let auth = AuthManager::new(cfg.clone())?;
    let tokens = auth.login(&opts).await?;
    let graph = GraphClient::new(cfg.clone(), auth.clone())?;
    let me = graph.get_me().await?;
    auth.update_identity(me.id.clone(), me.display_name.clone(), me.email.clone())
        .await?;
    // Only a sign-in that reached the profile keeps the new client/tenant ids.
    if config_changed {
        cfg.save()?;
    }

    let updated = auth.current_tokens().await.unwrap_or(tokens);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "user": me,
                "client_id": updated.client_id,
                "tenant_id": updated.tenant_id,
                "auth_mode": updated.auth_mode,
                "expires_at": updated.expires_at,
            }))?
        );
    } else {
        println!(
            "Signed in as: {} ({}) [id={}]",
            me.display_name,
            me.email.as_deref().unwrap_or("-"),
            me.id
        );
        println!(
            "Auth mode: {} · tenant={} · expires: {}",
            updated.auth_mode,
            updated.tenant_id,
            format_unix_ts(updated.expires_at)
        );
    }
    Ok(())
}

pub(super) async fn cmd_logout(cfg: &AppConfig, json_out: bool) -> Result<()> {
    let auth = AuthManager::new(cfg.clone())?;
    auth.logout().await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!({ "ok": true }))?);
    } else {
        println!("Signed out and removed stored outlook-cli tokens.");
    }
    Ok(())
}

pub(crate) fn auth_source_label(tokens: Option<&StoredTokens>, cfg: &AppConfig) -> &'static str {
    let Some(tok) = tokens else {
        return "not signed in";
    };
    let mode = tok.auth_mode.to_ascii_lowercase();
    if mode == "shared_teams_token_file" {
        return "teams-cli (shared token_file)";
    }
    if mode.contains("teams") || mode.contains("shared") {
        return "teams-cli (shared session)";
    }
    if mode == "env_token" {
        return "outlook-cli (OUTLOOK_ACCESS_TOKEN)";
    }
    if mode == "token_file" {
        if cfg.resolved_token_file().is_some() {
            return "outlook-cli (OUTLOOK_TOKEN_FILE)";
        }
        return "teams-cli (TEAMS_TOKEN_FILE)";
    }
    let outlook_cred = config::credential_fallback_path();
    if outlook_cred.exists() {
        return "outlook-cli (credentials.json)";
    }
    "outlook-cli (OS keyring)"
}

fn bail_not_signed_in(cfg: &AppConfig, persona: Persona) -> Result<StoredTokens> {
    if let Some(ref tf) = cfg.resolved_token_file() {
        if !tf.exists() {
            bail!(
                "Sign-in required. Run `{} login` or set `OUTLOOK_TOKEN_FILE` / `OUTLOOK_ACCESS_TOKEN`. (Configured OUTLOOK_TOKEN_FILE not found: {})",
                persona.bin_name(),
                tf.display()
            );
        }
        bail!(
            "Sign-in required. Run `{} login` or set a valid `OUTLOOK_TOKEN_FILE` ({}) / `OUTLOOK_ACCESS_TOKEN`.",
            persona.bin_name(),
            tf.display()
        );
    }
    bail!(
        "Sign-in required. Run `{} login` or set `OUTLOOK_TOKEN_FILE` / `OUTLOOK_ACCESS_TOKEN`.",
        persona.bin_name()
    );
}

fn expired_whoami_error(
    persona: Persona,
    tokens: &StoredTokens,
    auth_source: &str,
    scope_diag: &TokenScopeDiagnostics,
    refresh_failure: Option<&anyhow::Error>,
    json_out: bool,
) -> anyhow::Error {
    if json_out {
        let details = json!({
            "persona": persona,
            "user_id": tokens.user_id,
            "display_name": tokens.user_display_name,
            "email": tokens.user_email,
            "client_id": tokens.client_id,
            "tenant_id": tokens.tenant_id,
            "auth_mode": tokens.auth_mode,
            "auth_source": auth_source,
            "expires_at": tokens.expires_at,
            "expires_at_human": format_unix_ts(tokens.expires_at),
            "expired": true,
            "expiring_soon": true,
            "status": "expired",
            "scopes": scope_diag.scopes,
            "roles": scope_diag.roles,
            "scope_warnings": scope_diag.warnings,
        });
        return error_with_info(
            "token_expired",
            format!(
                "Token expired (exp: {}) — refresh the token and retry.",
                format_unix_ts(tokens.expires_at)
            ),
            Some(details),
        );
    }
    match refresh_failure {
        Some(err) => anyhow::anyhow!(
            "Token expired (exp: {}, auth_mode={}, source={}) — automatic refresh failed: {err:#}",
            format_unix_ts(tokens.expires_at),
            tokens.auth_mode,
            auth_source
        ),
        None => anyhow::anyhow!(
            "Token expired (exp: {}, auth_mode={}, source={}) — refresh the token and retry.",
            format_unix_ts(tokens.expires_at),
            tokens.auth_mode,
            auth_source
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn print_whoami_text(
    persona: Persona,
    display_name: Option<&str>,
    email: Option<&str>,
    user_id: Option<&str>,
    tokens: &StoredTokens,
    auth_source: &str,
    expiring_soon: bool,
    scope_diag: &TokenScopeDiagnostics,
) {
    println!("persona: {}", persona.bin_name());
    println!(
        "user: {} ({})",
        display_name.unwrap_or("-"),
        email.unwrap_or("-")
    );
    println!("user_id: {}", user_id.unwrap_or("-"));
    println!("client_id: {}", tokens.client_id);
    println!("tenant_id: {}", tokens.tenant_id);
    println!("auth_mode: {}", tokens.auth_mode);
    println!("auth_source: {auth_source}");
    println!(
        "token_expires: {} ({})",
        format_unix_ts(tokens.expires_at),
        if expiring_soon {
            "expiring soon — refresh recommended"
        } else {
            "valid"
        }
    );
    if !scope_diag.scopes.is_empty() {
        println!("token_scopes (scp): {}", scope_diag.scopes.join(" "));
    } else if !scope_diag.has_scope_claims {
        println!("token_scopes (scp): (no JWT claims)");
    }
    if !scope_diag.roles.is_empty() {
        println!("token_roles: {}", scope_diag.roles.join(" "));
    }
    for warning in &scope_diag.warnings {
        println!("scope_warning: {warning}");
    }
}

pub(super) async fn cmd_whoami(cfg: &AppConfig, persona: Persona, json_out: bool) -> Result<()> {
    let auth = AuthManager::new(cfg.clone())?.without_persistence();
    let mut tokens = match auth.current_tokens().await {
        Some(t) => t,
        None => return bail_not_signed_in(cfg, persona).map(|_| ()),
    };

    let refresh_skew_secs = (cfg.token_refresh_mins.max(1) * 60) as i64;
    let mut refresh_failure: Option<anyhow::Error> = None;
    if tokens.is_expired_soon(refresh_skew_secs) && auth.is_refreshable().await {
        match auth.refresh_now().await {
            Ok(refreshed) => {
                tokens = refreshed;
            }
            Err(refresh_err) => {
                if tokens.is_expired_soon(0) {
                    refresh_failure = Some(refresh_err);
                } else {
                    eprintln!(
                        "Warning: automatic token refresh failed ({refresh_err}); continuing with existing token (expires: {}).",
                        format_unix_ts(tokens.expires_at)
                    );
                }
            }
        }
    }

    let auth_source = auth_source_label(Some(&tokens), cfg);
    let scope_diag = diagnose_access_token_scopes(&tokens.access_token);

    if tokens.is_expired_soon(0) {
        return Err(expired_whoami_error(
            persona,
            &tokens,
            auth_source,
            &scope_diag,
            refresh_failure.as_ref(),
            json_out,
        ));
    }

    let graph = GraphClient::new(cfg.clone(), auth.clone())?;
    let mut profile_err: Option<anyhow::Error> = None;
    let live_profile = if tokens.user_id.is_none() || tokens.user_display_name.is_none() {
        match graph.get_me().await {
            Ok(p) => Some(p),
            Err(e) => {
                profile_err = Some(e);
                None
            }
        }
    } else {
        None
    };

    let user_id = tokens
        .user_id
        .clone()
        .or_else(|| live_profile.as_ref().map(|p| p.id.clone()));
    let display_name = tokens
        .user_display_name
        .clone()
        .or_else(|| live_profile.as_ref().map(|p| p.display_name.clone()));
    let email = tokens
        .user_email
        .clone()
        .or_else(|| live_profile.as_ref().and_then(|p| p.email.clone()));

    if display_name.is_none() && user_id.is_none() {
        if let Some(err) = profile_err {
            bail!(
                "Failed to fetch profile (/me) (auth_mode={}, source={}, expires: {}): {err:#}",
                tokens.auth_mode,
                auth_source,
                format_unix_ts(tokens.expires_at)
            );
        }
    }

    let expiring_soon = !tokens.is_expired_soon(0) && tokens.is_expired_soon(refresh_skew_secs);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "persona": persona,
                "user_id": user_id,
                "display_name": display_name,
                "email": email,
                "client_id": tokens.client_id,
                "tenant_id": tokens.tenant_id,
                "auth_mode": tokens.auth_mode,
                "auth_source": auth_source,
                "share_m365_auth": cfg.share_m365_auth,
                "expires_at": tokens.expires_at,
                "expires_at_human": format_unix_ts(tokens.expires_at),
                "expired": false,
                "expiring_soon": expiring_soon,
                "status": if expiring_soon { "expiring_soon" } else { "valid" },
                "scopes": scope_diag.scopes,
                "roles": scope_diag.roles,
                "scope_warnings": scope_diag.warnings,
            }))?
        );
    } else {
        print_whoami_text(
            persona,
            display_name.as_deref(),
            email.as_deref(),
            user_id.as_deref(),
            &tokens,
            auth_source,
            expiring_soon,
            &scope_diag,
        );
    }
    Ok(())
}
