use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use tokio::net::TcpListener;

use super::diagnostics::{parse_jwt_claims, token_has_outlook_scopes};
use super::external::env_access_token_from_str;
use super::pkce::{accept_pkce_callback, should_open_browser_with_env};
use super::token_store::linux_secret_service_likely_available_with;
use super::*;
use crate::config::AppConfig;
use crate::config::{EnvVarGuard, TEST_ENV_LOCK as ENV_LOCK};
use tempfile::tempdir;

#[test]
fn test_default_scopes_contract() {
    assert_eq!(
        DEFAULT_SCOPES,
        &[
            "offline_access",
            "User.Read",
            "User.ReadBasic.All",
            "Mail.ReadWrite",
            "Mail.Send",
            "Calendars.ReadWrite",
            "Contacts.Read",
            "Tasks.ReadWrite",
        ]
    );
    // Contacts stay read-only: nothing in the CLI, MCP or HTTP surface writes contacts.
    assert!(!DEFAULT_SCOPES.contains(&"Contacts.ReadWrite"));
}

#[test]
fn login_doctor_and_config_share_one_scope_list() {
    let cfg = AppConfig::default();
    let expected: Vec<String> = DEFAULT_SCOPES.iter().map(|s| s.to_string()).collect();
    assert_eq!(cfg.effective_scopes(), expected);
    let mgr = AuthManager::empty_for_test(cfg.clone());
    assert_eq!(mgr.effective_scopes_string(), DEFAULT_SCOPES.join(" "));
    let reduced = mgr.scopes_string_without_directory().unwrap();
    assert!(!reduced.contains("User.ReadBasic.All"));
    assert!(reduced.contains("Mail.ReadWrite"));

    // An explicit list in config.toml is used verbatim and never rewritten.
    let mut custom = cfg;
    custom.scopes = vec!["User.Read".into(), "Mail.Read".into()];
    assert_eq!(custom.effective_scopes(), ["User.Read", "Mail.Read"]);
    let mgr = AuthManager::empty_for_test(custom);
    assert_eq!(mgr.effective_scopes_string(), "User.Read Mail.Read");
    assert!(mgr.scopes_string_without_directory().is_none());
}

#[test]
fn consent_errors_are_recognised_without_matching_other_failures() {
    for message in [
        "OAuth token error (400 Bad Request - invalid_grant): AADSTS65001: The user or administrator has not consented",
        "AADSTS90094: Admin consent is required",
        "error=consent_required",
        "OAuth token error (400 - invalid_scope): AADSTS70011",
    ] {
        assert!(is_scope_consent_error(message), "{message}");
    }
    for message in [
        "OAuth token error (400 - invalid_grant): AADSTS700082: The refresh token has expired",
        "Failed to send OAuth token request",
    ] {
        assert!(!is_scope_consent_error(message), "{message}");
    }
}

#[test]
fn test_pkce_s256_rfc7636_vector() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    assert_eq!(compute_pkce_s256(verifier), expected);
}

#[test]
fn test_stored_tokens_expiry_skew() {
    let now = chrono::Utc::now().timestamp();
    let fresh = StoredTokens {
        access_token: "tok".into(),
        refresh_token: Some("rt".into()),
        expires_at: now + 300,
        client_id: "cid".into(),
        tenant_id: "common".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    assert!(!fresh.is_expired_soon(90));
    assert!(fresh.is_expired_soon(300));

    let expiring = StoredTokens {
        expires_at: now + 30,
        ..fresh
    };
    assert!(expiring.is_expired_soon(90));
    assert!(!expiring.is_expired_soon(10));
}

#[test]
fn test_file_fallback_roundtrip_and_delete() {
    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("nested").join("credentials.json");

    assert!(load_tokens_from_path(&cred_path).unwrap().is_none());

    let tokens = StoredTokens {
        access_token: "eyJ-access".into(),
        refresh_token: Some("0.AR-refresh".into()),
        expires_at: 1_900_000_000,
        client_id: "client-123".into(),
        tenant_id: "tenant-456".into(),
        user_id: Some("user-1".into()),
        user_display_name: Some("Alice".into()),
        user_email: Some("alice@example.com".into()),
        auth_mode: "pkce".into(),
    };

    save_tokens_to_path(&tokens, &cred_path).unwrap();
    assert!(cred_path.exists());

    let loaded = load_tokens_from_path(&cred_path).unwrap().unwrap();
    assert_eq!(loaded, tokens);

    delete_tokens_at_path(&cred_path).unwrap();
    assert!(!cred_path.exists());
    assert!(load_tokens_from_path(&cred_path).unwrap().is_none());
}

#[tokio::test]
async fn test_direct_access_token_login_and_valid_token() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let cfg = AppConfig {
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        ..AppConfig::default()
    };

    let tok = StoredTokens {
        access_token: "direct-tok".into(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 1800,
        client_id: cfg.client_id.clone(),
        tenant_id: cfg.tenant_id.clone(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let mgr = AuthManager::from_tokens(cfg, tok);
    assert_eq!(mgr.valid_access_token().await.unwrap(), "direct-tok");
    assert!(!mgr.is_refreshable().await);
}

#[tokio::test]
async fn test_client_credentials_login_and_concurrent_refresh() {
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();

    let app = Router::new().route(
        "/tenant-1/oauth2/v2.0/token",
        post(move |body: String| {
            let hits = hits_clone.clone();
            async move {
                let count = hits.fetch_add(1, Ordering::SeqCst) + 1;
                if body.contains("grant_type=client_credentials") {
                    Json(serde_json::json!({
                        "access_token": format!("cc-token-{count}"),
                        "expires_in": 3600
                    }))
                } else {
                    Json(serde_json::json!({
                        "access_token": format!("refreshed-token-{count}"),
                        "refresh_token": "new-rt",
                        "expires_in": 3600
                    }))
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("creds.json");

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        client_id: "cid".into(),
        tenant_id: "tenant-1".into(),
        ..AppConfig::default()
    };

    let dummy = StoredTokens {
        access_token: "old".into(),
        refresh_token: Some("rt-0".into()),
        expires_at: 0,
        client_id: "cid".into(),
        tenant_id: "tenant-1".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    let mgr = AuthManager::from_tokens(cfg.clone(), dummy).with_token_path(cred_path.clone());
    let logged_in = mgr
        .login(&LoginOptions {
            client_secret: Some("secret-xyz".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(logged_in.auth_mode, "client_credentials");
    assert_eq!(logged_in.access_token, "cc-token-1");

    let expired_tok = StoredTokens {
        access_token: "stale-tok".into(),
        refresh_token: Some("rt-1".into()),
        expires_at: chrono::Utc::now().timestamp() + 300,
        client_id: "cid".into(),
        tenant_id: "tenant-1".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    let mgr2 = Arc::new(
        AuthManager::from_tokens(cfg, expired_tok.clone()).with_token_path(cred_path.clone()),
    );
    save_tokens_to_path(&expired_tok, &cred_path).unwrap();
    let hits_before = hits.load(Ordering::SeqCst);
    let (r1, r2, r3) = tokio::join!(
        mgr2.refresh_for_failed_token("stale-tok"),
        mgr2.refresh_for_failed_token("stale-tok"),
        mgr2.refresh_for_failed_token("stale-tok"),
    );
    assert_eq!(r1.unwrap().access_token, r2.unwrap().access_token);
    assert_eq!(r3.unwrap().refresh_token.as_deref(), Some("new-rt"));
    assert_eq!(hits.load(Ordering::SeqCst) - hits_before, 1);
}

#[tokio::test]
async fn test_hot_reload_external_f12_token_from_disk() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("credentials.json");
    let now = chrono::Utc::now().timestamp();

    let initial = StoredTokens {
        access_token: "f12-old-token".into(),
        refresh_token: None,
        expires_at: now + 20,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u1".into()),
        user_display_name: Some("Tester".into()),
        user_email: None,
        auth_mode: "access_token".into(),
    };
    save_tokens_to_path(&initial, &cred_path).unwrap();

    let mgr =
        AuthManager::from_tokens(AppConfig::default(), initial).with_token_path(cred_path.clone());

    let externally_refreshed = StoredTokens {
        access_token: "f12-fresh-token".into(),
        refresh_token: None,
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u1".into()),
        user_display_name: Some("Tester".into()),
        user_email: None,
        auth_mode: "access_token".into(),
    };
    save_tokens_to_path(&externally_refreshed, &cred_path).unwrap();

    assert_eq!(mgr.valid_access_token().await.unwrap(), "f12-fresh-token");
}

#[test]
fn test_linux_secret_service_availability_detection() {
    let dir = tempdir().unwrap();
    let existing_socket = dir.path().join("bus");
    std::fs::write(&existing_socket, b"").unwrap();
    let existing_str = existing_socket.to_string_lossy().to_string();
    let missing_str = dir.path().join("missing-bus").to_string_lossy().to_string();

    assert!(!linux_secret_service_likely_available_with(
        None,
        false,
        |p| p.exists()
    ));
    assert!(!linux_secret_service_likely_available_with(
        Some("   "),
        false,
        |p| p.exists()
    ));

    let missing_addr = format!("unix:path={missing_str}");
    assert!(!linux_secret_service_likely_available_with(
        Some(&missing_addr),
        false,
        |p| p.exists()
    ));

    let existing_addr = format!("unix:path={existing_str},guid=123456");
    assert!(linux_secret_service_likely_available_with(
        Some(&existing_addr),
        false,
        |p| p.exists()
    ));

    assert!(!linux_secret_service_likely_available_with(
        Some(&existing_addr),
        true,
        |p| p.exists()
    ));

    let multi_addr = format!("unix:path={missing_str};unix:path={existing_str}");
    assert!(linux_secret_service_likely_available_with(
        Some(&multi_addr),
        false,
        |p| p.exists()
    ));

    assert!(linux_secret_service_likely_available_with(
        Some("unix:abstract=/tmp/dbus-test"),
        false,
        |p| p.exists()
    ));
}

#[test]
fn test_should_open_browser_headless_linux_and_overrides() {
    assert!(!should_open_browser_with_env(
        false,
        Some("1"),
        Some(":0"),
        None,
        None
    ));
    assert!(!should_open_browser_with_env(
        true,
        Some("true"),
        Some(":0"),
        Some("wayland-0"),
        Some("Ubuntu")
    ));
    assert!(should_open_browser_with_env(false, None, None, None, None));
    assert!(!should_open_browser_with_env(true, None, None, None, None));
    assert!(!should_open_browser_with_env(
        true,
        Some("0"),
        Some("  "),
        Some(""),
        None
    ));
    assert!(should_open_browser_with_env(
        true,
        None,
        Some(":0"),
        None,
        None
    ));
    assert!(should_open_browser_with_env(
        true,
        None,
        None,
        Some("wayland-0"),
        None
    ));
    assert!(should_open_browser_with_env(
        true,
        None,
        None,
        None,
        Some("AlmaLinux-8")
    ));
}

fn make_test_jwt_with_encoder(payload: &serde_json::Value, standard_padded: bool) -> String {
    use base64::engine::general_purpose::STANDARD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let json_bytes = serde_json::to_vec(payload).unwrap();
    let body = if standard_padded {
        STANDARD.encode(json_bytes)
    } else {
        URL_SAFE_NO_PAD.encode(json_bytes)
    };
    format!("{header}.{body}.sig")
}

#[test]
fn test_parse_jwt_claims_padded_and_standard_base64() {
    let exp = 1_893_456_000_i64;
    let payload = serde_json::json!({
        "exp": exp,
        "oid": "oid-user-123?>",
        "name": "Bob",
        "upn": "bob@contoso.com",
        "tid": "tenant-abc",
        "appid": "app-xyz"
    });
    let jwt_std = make_test_jwt_with_encoder(&payload, true);
    let jwt_url = make_test_jwt_with_encoder(&payload, false);

    for tok in [&jwt_std, &jwt_url, &format!("Bearer {jwt_std}")] {
        let claims = parse_jwt_claims(tok).expect("claims must parse");
        assert_eq!(claims.exp, Some(exp));
        assert_eq!(claims.user_id.as_deref(), Some("oid-user-123?>"));
        assert_eq!(claims.user_display_name.as_deref(), Some("Bob"));
        assert_eq!(claims.user_email.as_deref(), Some("bob@contoso.com"));
        assert_eq!(claims.tenant_id.as_deref(), Some("tenant-abc"));
        assert_eq!(claims.client_id.as_deref(), Some("app-xyz"));
    }
}

#[test]
fn test_read_external_token_file_raw_and_azure_cli_json() {
    let _env_lock = ENV_LOCK.blocking_lock();
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let cfg = AppConfig::default();
    let future_exp = chrono::Utc::now().timestamp() + 3600;
    let jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": future_exp,
            "oid": "oid-42",
            "name": "Alice",
            "upn": "alice@example.com",
            "tid": "tid-42",
            "appid": "cid-42"
        }),
        true,
    );

    let raw_path = dir.path().join("access_token");
    std::fs::write(&raw_path, format!("\u{feff}\n  Bearer {jwt}  \n\n")).unwrap();
    let raw_tok = read_external_token_file(&raw_path, &cfg).unwrap();
    assert_eq!(raw_tok.access_token, jwt);
    assert_eq!(raw_tok.expires_at, future_exp);
    assert_eq!(raw_tok.user_id.as_deref(), Some("oid-42"));
    assert_eq!(raw_tok.auth_mode, "token_file");

    let az_path = dir.path().join("az.json");
    let az_json = serde_json::json!({
        "accessToken": jwt,
        "expiresOn": "2030-01-15T12:00:00Z",
        "tenant": "az-tenant",
        "tokenType": "Bearer"
    });
    std::fs::write(&az_path, az_json.to_string()).unwrap();
    let az_tok = read_external_token_file(&az_path, &cfg).unwrap();
    assert_eq!(az_tok.access_token, jwt);
    assert_eq!(az_tok.expires_at, 1_894_708_800);
    assert_eq!(az_tok.tenant_id, "az-tenant");
    assert_eq!(az_tok.auth_mode, "token_file");

    let empty_path = dir.path().join("empty");
    std::fs::write(&empty_path, "\u{feff}   \n").unwrap();
    let err = read_external_token_file(&empty_path, &cfg).unwrap_err();
    assert!(err.to_string().contains("Token file is empty"));
}

#[tokio::test]
async fn test_token_refresh_cmd_auto_refreshes_expiring_token_file() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let token_path = dir.path().join("access_token");
    let now = chrono::Utc::now().timestamp();

    let soon_jwt =
        make_test_jwt_with_encoder(&serde_json::json!({ "exp": now + 60, "oid": "u-1" }), false);
    let fresh_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({ "exp": now + 3600, "oid": "u-1" }),
        false,
    );
    std::fs::write(&token_path, &soon_jwt).unwrap();

    #[cfg(windows)]
    let token_refresh_cmd = format!("echo {fresh_jwt}> \"{}\"", token_path.display());
    #[cfg(not(windows))]
    let token_refresh_cmd = format!("printf '%s\\n' '{fresh_jwt}' > '{}'", token_path.display());
    let cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        token_refresh_mins: 5,
        token_refresh_cmd,
        ..AppConfig::default()
    };

    let mgr = AuthManager::new(cfg).unwrap();
    assert!(mgr.is_refreshable().await);
    assert_eq!(mgr.valid_access_token().await.unwrap(), fresh_jwt);
    assert_eq!(mgr.current_tokens().await.unwrap().access_token, fresh_jwt);
}

#[tokio::test]
async fn test_token_refresh_cmd_failure_fallback_and_bail() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let token_path = dir.path().join("access_token");
    let now = chrono::Utc::now().timestamp();

    let soon_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now + 120 }), false);
    std::fs::write(&token_path, &soon_jwt).unwrap();
    let cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        token_refresh_mins: 5,
        token_refresh_cmd: "exit 1".to_string(),
        ..AppConfig::default()
    };

    let mgr = AuthManager::new(cfg.clone()).unwrap();
    assert_eq!(mgr.valid_access_token().await.unwrap(), soon_jwt);

    let expired_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now - 60 }), false);
    std::fs::write(&token_path, &expired_jwt).unwrap();
    let err = mgr.valid_access_token().await.unwrap_err();
    assert!(err.to_string().contains("External token refresh failed"));
}

#[tokio::test]
async fn test_expired_external_tokens_return_clear_expiry_error() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let token_path = dir.path().join("expired_token");
    let now = chrono::Utc::now().timestamp();
    let expired_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now - 120 }), false);
    std::fs::write(&token_path, &expired_jwt).unwrap();

    let cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        ..AppConfig::default()
    };
    let mgr_file = AuthManager::new(cfg.clone()).unwrap();
    assert!(!mgr_file.is_refreshable().await);
    let msg_file = mgr_file.valid_access_token().await.unwrap_err().to_string();
    assert!(msg_file.contains("Token expired (exp:") && msg_file.contains("auth_mode=token_file"));

    let env_tok = env_access_token_from_str(&expired_jwt, &AppConfig::default()).unwrap();
    assert_eq!(env_tok.auth_mode, "env_token");
    let mgr_env = AuthManager::from_tokens(AppConfig::default(), env_tok);
    let msg_env = mgr_env.valid_access_token().await.unwrap_err().to_string();
    assert!(msg_env.contains("Token expired (exp:") && msg_env.contains("auth_mode=env_token"));
}

#[tokio::test]
async fn test_external_token_skips_keyring_and_persistence() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("should_not_be_created_creds.json");
    let token_path = dir.path().join("ext_token");
    let now = chrono::Utc::now().timestamp();
    let fresh_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now + 3600 }), false);
    std::fs::write(&token_path, &fresh_jwt).unwrap();

    let cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        ..AppConfig::default()
    };
    assert!(should_skip_keyring_on_init(&cfg));

    let ext_tok = read_external_token_file(&token_path, &cfg).unwrap();
    let mgr = AuthManager::from_tokens(cfg, ext_tok).with_token_path(cred_path.clone());
    mgr.update_identity(
        "u-ext".into(),
        "External User".into(),
        Some("ext@example.com".into()),
    )
    .await
    .unwrap();
    assert!(!cred_path.exists());
}

#[test]
fn test_diagnose_access_token_scopes_outlook_permissions() {
    let mail_basic_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "scp": "User.Read Mail.ReadBasic",
            "oid": "u-1"
        }),
        false,
    );
    let diag_basic = diagnose_access_token_scopes(&mail_basic_jwt);
    assert!(diag_basic.has_scope_claims);
    assert!(diag_basic.mail_read_basic_only);
    assert!(!diag_basic.can_read_mail);
    assert!(!diag_basic.can_send_mail);
    assert!(!diag_basic.can_read_calendar);
    assert!(diag_basic
        .warnings
        .iter()
        .any(|w| w.contains("Mail.ReadBasic")));

    let full_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "scp": "User.Read Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.Read Tasks.ReadWrite",
            "oid": "u-2"
        }),
        false,
    );
    let diag_full = diagnose_access_token_scopes(&full_jwt);
    assert!(diag_full.has_scope_claims);
    assert!(diag_full.can_read_mail);
    assert!(!diag_full.mail_read_basic_only);
    assert!(diag_full.can_send_mail);
    assert!(diag_full.can_read_calendar);
    assert!(diag_full.can_write_calendar);
    assert!(diag_full.can_read_contacts);
    assert!(diag_full.can_read_tasks);
    assert!(diag_full.warnings.is_empty());

    let app_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "roles": ["Mail.Read.All", "Calendars.Read.All", "Contacts.Read.All"],
            "appid": "app-1"
        }),
        false,
    );
    let diag_app = diagnose_access_token_scopes(&app_jwt);
    assert!(diag_app.can_read_mail);
    assert!(!diag_app.can_send_mail);
    assert!(diag_app.can_read_calendar);
    assert!(!diag_app.can_write_calendar);
    assert!(diag_app.can_read_contacts);
    assert!(!diag_app.can_read_tasks);

    let opaque = diagnose_access_token_scopes("opaque-non-jwt-token");
    assert!(!opaque.has_scope_claims);
    assert!(opaque.warnings.is_empty());
}

#[test]
fn test_explain_graph_permission_error_outlook_403_vs_network() {
    let read_only_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "scp": "User.Read Mail.Read Calendars.Read"
        }),
        false,
    );
    let explained_send = explain_graph_permission_error(
        "Graph API error (POST https://graph.microsoft.com/v1.0/me/sendMail): 403 Forbidden [ErrorAccessDenied]",
        Some(&read_only_jwt),
    )
    .expect("403 on sendMail must be explained");
    assert!(explained_send.contains("403"));
    assert!(explained_send.contains("Mail.Send"));

    let explained_cal = explain_graph_permission_error(
        "Graph API error (POST https://graph.microsoft.com/v1.0/me/events/e1/accept): 403 Forbidden",
        Some(&read_only_jwt),
    )
    .expect("403 on calendar RSVP must be explained");
    assert!(explained_cal.contains("Calendars.ReadWrite"));

    assert_eq!(
        explain_graph_permission_error(
            "Graph HTTP request failed (GET http://127.0.0.1:40312/v1.0/me/messages): connection refused",
            Some(&read_only_jwt),
        ),
        None
    );

    let full_scope_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "scp": "User.Read Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.ReadWrite Tasks.ReadWrite"
        }),
        false,
    );
    let explained_acl = explain_graph_permission_error(
        "Graph API error (GET https://graph.microsoft.com/v1.0/me/messages/msg-403-deny): 403 Forbidden [ErrorAccessDenied]",
        Some(&full_scope_jwt),
    )
    .expect("403 with full scopes must be explained");
    assert!(explained_acl.starts_with(INSUFFICIENT_PERMISSIONS_PREFIX));
    assert!(!explained_acl.to_ascii_lowercase().contains("lacks"));
    assert!(explained_acl.contains("restricted"));

    let explained_opaque = explain_graph_permission_error(
        "Graph API error (GET https://graph.microsoft.com/v1.0/me/messages/msg-403-deny): 403 Forbidden [ErrorAccessDenied]",
        Some("opaque-non-jwt-token"),
    )
    .expect("403 with opaque token must keep fallback explanation");
    assert!(explained_opaque.contains("current token lacks required Outlook scopes"));
}

#[tokio::test]
async fn test_shared_teams_token_file_fallback_with_outlook_and_teams_only_scopes() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let teams_tok_path = dir.path().join("shared_teams_token.txt");
    std::fs::write(
        teams_dir.join("config.toml"),
        format!(
            "token_file = \"{}\"\n",
            teams_tok_path.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();

    let now = chrono::Utc::now().timestamp();
    let teams_only_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": now + 3600,
            "scp": "User.Read Chat.ReadWrite"
        }),
        false,
    );
    std::fs::write(&teams_tok_path, &teams_only_jwt).unwrap();

    let outlook_cred_path = dir.path().join("outlook_creds.json");
    let cfg = AppConfig {
        share_m365_auth: true,
        ..AppConfig::default()
    };

    // 1. Teams-only token in teams-cli token_file must NOT be reused
    let mgr_skip = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(outlook_cred_path.clone())
        .with_legacy_teams_dir(teams_dir.clone());
    assert!(mgr_skip.current_tokens().await.is_none());
    assert!(mgr_skip.valid_access_token().await.is_err());

    // 2. Token with Outlook scopes in teams-cli token_file IS reused with (mtime, len) caching
    let outlook_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": now + 3600,
            "scp": "User.Read Mail.ReadWrite Calendars.Read"
        }),
        false,
    );
    std::fs::write(&teams_tok_path, &outlook_jwt).unwrap();
    let tok1 = mgr_skip.current_tokens().await.unwrap();
    assert_eq!(tok1.auth_mode, "shared_teams_token_file");
    assert_eq!(tok1.access_token, outlook_jwt);
    assert_eq!(mgr_skip.valid_access_token().await.unwrap(), outlook_jwt);

    // 3. Updating token file content (even opaque) invalidates (mtime, len) cache
    std::fs::write(&teams_tok_path, "opaque-shared-m365-token-v2").unwrap();
    let tok2 = mgr_skip.current_tokens().await.unwrap();
    assert_eq!(tok2.auth_mode, "shared_teams_token_file");
    assert_eq!(tok2.access_token, "opaque-shared-m365-token-v2");

    // 4. share_m365_auth = false disables fallback completely
    let mut disabled_cfg = cfg;
    disabled_cfg.share_m365_auth = false;
    let mgr_disabled = AuthManager::empty_for_test(disabled_cfg)
        .with_token_path(outlook_cred_path)
        .with_legacy_teams_dir(teams_dir);
    assert!(mgr_disabled.current_tokens().await.is_none());
}

#[tokio::test]
async fn test_shared_teams_session_reuse_and_silent_refresh_upgrade() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let reject_consent = Arc::new(AtomicBool::new(false));
    let reject_clone = reject_consent.clone();
    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = refresh_hits.clone();
    let now = chrono::Utc::now().timestamp();
    let upgraded_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": now + 3600,
            "scp": "User.Read Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.Read Tasks.ReadWrite",
            "oid": "u-shared"
        }),
        false,
    );
    let upgraded_clone = upgraded_jwt.clone();

    let app = Router::new().route(
        "/tid-shared/oauth2/v2.0/token",
        post(move |body: String| {
            let reject = reject_clone.clone();
            let hits = hits_clone.clone();
            let jwt = upgraded_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                assert!(body.contains("grant_type=refresh_token"));
                assert!(body.contains("Mail.ReadWrite"));
                if reject.load(Ordering::SeqCst) {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": "invalid_grant",
                            "error_description": "AADSTS65001: The user or administrator has not consented to use the application."
                        })),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "access_token": jwt,
                            "refresh_token": "rt-upgraded",
                            "expires_in": 3600
                        })),
                    )
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let outlook_cred_path = dir.path().join("outlook-cli").join("credentials.json");

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        share_m365_auth: true,
        ..AppConfig::default()
    };

    // 1. Teams session already has Mail.ReadWrite -> reused directly without hitting token endpoint
    let teams_with_mail = StoredTokens {
        access_token: make_test_jwt_with_encoder(
            &serde_json::json!({
                "exp": now + 3600,
                "scp": "User.Read Chat.Read Mail.ReadWrite"
            }),
            false,
        ),
        refresh_token: Some("rt-teams".into()),
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "tid-shared".into(),
        user_id: Some("u-shared".into()),
        user_display_name: Some("Shared User".into()),
        user_email: Some("shared@example.com".into()),
        auth_mode: "pkce".into(),
    };
    save_tokens_to_path(&teams_with_mail, &teams_dir.join("credentials.json")).unwrap();

    let mgr_reuse = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(outlook_cred_path.clone())
        .with_legacy_teams_dir(teams_dir.clone());
    let reused_tok = mgr_reuse.valid_access_token().await.unwrap();
    assert_eq!(reused_tok, teams_with_mail.access_token);
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        mgr_reuse.current_tokens().await.unwrap().auth_mode,
        "shared_teams_session"
    );

    // 2. Teams session has only Chat.Read + refresh_token -> silent refresh upgrades & persists to outlook-cli
    let teams_chat_only = StoredTokens {
        access_token: make_test_jwt_with_encoder(
            &serde_json::json!({
                "exp": now + 3600,
                "scp": "User.Read Chat.Read"
            }),
            false,
        ),
        refresh_token: Some("rt-teams".into()),
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "tid-shared".into(),
        user_id: Some("u-shared".into()),
        user_display_name: Some("Shared User".into()),
        user_email: Some("shared@example.com".into()),
        auth_mode: "pkce".into(),
    };
    save_tokens_to_path(&teams_chat_only, &teams_dir.join("credentials.json")).unwrap();

    let mgr_upgrade = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(outlook_cred_path.clone())
        .with_legacy_teams_dir(teams_dir.clone());
    let upgraded = mgr_upgrade.valid_access_token().await.unwrap();
    assert_eq!(upgraded, upgraded_jwt);
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);
    let persisted = load_tokens_from_path(&outlook_cred_path).unwrap().unwrap();
    assert_eq!(persisted.access_token, upgraded_jwt);
    assert_eq!(persisted.refresh_token.as_deref(), Some("rt-upgraded"));
    assert_eq!(persisted.auth_mode, "shared_teams_session");

    // 3. Entra consent error -> clean English error instructing user to run `outlook login`
    reject_consent.store(true, Ordering::SeqCst);
    let outlook_cred_path_2 = dir.path().join("outlook-cli-2").join("credentials.json");
    let mgr_fail = AuthManager::empty_for_test(cfg)
        .with_token_path(outlook_cred_path_2)
        .with_legacy_teams_dir(teams_dir);
    let err = mgr_fail.valid_access_token().await.unwrap_err().to_string();
    assert!(err.contains("outlook login"), "unexpected error: {err}");
}

/// Token endpoint mock for `/tid-shared/oauth2/v2.0/token`: counts hits, records the requested
/// scope lists, and optionally rejects any request that asks for the directory scope.
async fn spawn_scope_recording_token_endpoint(
    issued_scp: &'static str,
    reject_directory_scope: bool,
) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use axum::{http::StatusCode, routing::post, Json, Router};

    let requested: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let recorder = requested.clone();
    let app = Router::new().route(
        "/tid-shared/oauth2/v2.0/token",
        post(move |body: String| {
            let recorder = recorder.clone();
            async move {
                let scope = url::form_urlencoded::parse(body.as_bytes())
                    .find(|(key, _)| key == "scope")
                    .map(|(_, value)| value.into_owned())
                    .unwrap_or_default();
                recorder.lock().unwrap().push(scope.clone());
                if reject_directory_scope && scope.contains(OPTIONAL_DIRECTORY_SCOPE) {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": "invalid_grant",
                            "error_description": "AADSTS65001: The user or administrator has not consented to use the application."
                        })),
                    );
                }
                let now = chrono::Utc::now().timestamp();
                let jwt = make_test_jwt_with_encoder(
                    &serde_json::json!({ "exp": now + 3600, "scp": issued_scp, "oid": "u-shared" }),
                    false,
                );
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "access_token": jwt,
                        "refresh_token": "rt-new",
                        "expires_in": 3600
                    })),
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), requested)
}

fn shared_session_tokens(
    scp: Option<&str>,
    expires_in: i64,
    refresh_token: Option<&str>,
) -> StoredTokens {
    let now = chrono::Utc::now().timestamp();
    StoredTokens {
        access_token: match scp {
            Some(scp) => make_test_jwt_with_encoder(
                &serde_json::json!({ "exp": now + expires_in, "scp": scp }),
                false,
            ),
            None => "opaque-access-token".into(),
        },
        refresh_token: refresh_token.map(str::to_string),
        expires_at: now + expires_in,
        client_id: "cid".into(),
        tenant_id: "tid-shared".into(),
        user_id: Some("u-shared".into()),
        user_display_name: Some("Shared User".into()),
        user_email: Some("shared@example.com".into()),
        auth_mode: "pkce".into(),
    }
}

const OUTLOOK_SCP: &str =
    "User.Read Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.Read Tasks.ReadWrite";

#[tokio::test]
async fn out_08_current_tokens_silently_upgrades_an_expired_teams_session() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let (auth_base, requested) = spawn_scope_recording_token_endpoint(OUTLOOK_SCP, false).await;

    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let expired = shared_session_tokens(Some("User.Read Chat.Read"), -600, Some("rt-teams"));
    save_tokens_to_path(&expired, &teams_dir.join("credentials.json")).unwrap();

    let cfg = AppConfig {
        auth_base_url: auth_base,
        share_m365_auth: true,
        ..AppConfig::default()
    };

    // Flag off: the teams-cli session is never read and the token endpoint is never contacted.
    let mut disabled = cfg.clone();
    disabled.share_m365_auth = false;
    let mgr_off = AuthManager::empty_for_test(disabled)
        .with_token_path(dir.path().join("off").join("credentials.json"))
        .with_legacy_teams_dir(teams_dir.clone());
    assert!(mgr_off.current_tokens().await.is_none());
    assert!(requested.lock().unwrap().is_empty());

    // Flag on: an expired session with a refresh token is exchanged instead of "sign-in required".
    let cred_path = dir.path().join("on").join("credentials.json");
    let mgr_on = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(cred_path.clone())
        .with_legacy_teams_dir(teams_dir.clone());
    let upgraded = mgr_on.current_tokens().await.expect("silent upgrade");
    assert_eq!(upgraded.auth_mode, "shared_teams_session");
    assert!(token_has_outlook_scopes(&upgraded.access_token));
    assert_eq!(requested.lock().unwrap().len(), 1);
    assert!(load_tokens_from_path(&cred_path).unwrap().is_some());
    // The upgraded session is cached: a second lookup makes no further request.
    assert!(mgr_on.current_tokens().await.is_some());
    assert_eq!(requested.lock().unwrap().len(), 1);

    // Without a refresh token nothing can be upgraded (unchanged behaviour).
    let no_refresh = shared_session_tokens(Some("User.Read Chat.Read"), -600, None);
    save_tokens_to_path(&no_refresh, &teams_dir.join("credentials.json")).unwrap();
    let mgr_none = AuthManager::empty_for_test(cfg)
        .with_token_path(dir.path().join("none").join("credentials.json"))
        .with_legacy_teams_dir(teams_dir);
    assert!(mgr_none.current_tokens().await.is_none());
    assert_eq!(requested.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn out_08_teams_token_file_env_is_ignored_when_sharing_is_disabled() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let token_file = dir.path().join("teams-token.txt");
    let shared_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": chrono::Utc::now().timestamp() + 3600,
            "scp": "User.Read Mail.ReadWrite"
        }),
        false,
    );
    std::fs::write(&token_file, &shared_jwt).unwrap();
    let token_file_str = token_file.to_string_lossy().to_string();
    let _teams_env = EnvVarGuard::set(&[("TEAMS_TOKEN_FILE", Some(token_file_str.as_str()))]);

    let mut cfg = AppConfig {
        auth_base_url: "http://127.0.0.1:9".into(),
        share_m365_auth: true,
        ..AppConfig::default()
    };
    let mgr_on = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(dir.path().join("on.json"))
        .with_legacy_teams_dir(teams_dir.clone());
    let shared = mgr_on.refresh_now().await.unwrap();
    assert_eq!(shared.access_token, shared_jwt);
    assert_eq!(shared.auth_mode, "shared_teams_token_file");

    cfg.share_m365_auth = false;
    let mgr_off = AuthManager::empty_for_test(cfg)
        .with_token_path(dir.path().join("off.json"))
        .with_legacy_teams_dir(teams_dir);
    assert!(mgr_off.resolve_shared_teams_token_file_path().is_none());
    assert!(mgr_off.current_tokens().await.is_none());
    match mgr_off.refresh_now().await {
        Ok(token) => assert_ne!(token.access_token, shared_jwt),
        Err(err) => assert!(!err.to_string().contains("Shared Teams"), "{err}"),
    }
    assert!(mgr_off
        .refresh_for_failed_token("rejected-token")
        .await
        .map(|token| token.access_token != shared_jwt)
        .unwrap_or(true));
}

#[tokio::test]
async fn out_03_refresh_degrades_without_the_directory_scope_instead_of_failing() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let (auth_base, requested) = spawn_scope_recording_token_endpoint(OUTLOOK_SCP, true).await;
    let dir = tempdir().unwrap();
    let cfg = AppConfig {
        auth_base_url: auth_base,
        client_id: "cid".into(),
        tenant_id: "tid-shared".into(),
        ..AppConfig::default()
    };

    // A session signed in before 0.3.1 has no directory scope: refresh asks only for what it holds.
    let legacy = shared_session_tokens(Some(OUTLOOK_SCP), -600, Some("rt-legacy"));
    let mgr =
        AuthManager::from_tokens(cfg.clone(), legacy).with_token_path(dir.path().join("a.json"));
    let refreshed = mgr.refresh_now().await.unwrap();
    assert_eq!(refreshed.refresh_token.as_deref(), Some("rt-new"));
    {
        let seen = requested.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(!seen[0].contains(OPTIONAL_DIRECTORY_SCOPE));
        assert!(seen[0].contains("Mail.ReadWrite") && seen[0].contains("offline_access"));
    }

    // An opaque token gives no hint: the full list is tried, and a consent rejection is retried without it.
    requested.lock().unwrap().clear();
    let opaque = shared_session_tokens(None, -600, Some("rt-opaque"));
    let mgr =
        AuthManager::from_tokens(cfg.clone(), opaque).with_token_path(dir.path().join("b.json"));
    mgr.refresh_now().await.unwrap();
    {
        let seen = requested.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].contains(OPTIONAL_DIRECTORY_SCOPE));
        assert!(!seen[1].contains(OPTIONAL_DIRECTORY_SCOPE));
    }

    // Scopes pinned in config.toml are sent verbatim and never retried with a different list.
    requested.lock().unwrap().clear();
    let mut pinned = cfg;
    pinned.scopes = vec![
        "User.Read".into(),
        "User.ReadBasic.All".into(),
        "Mail.ReadWrite".into(),
    ];
    let opaque = shared_session_tokens(None, -600, Some("rt-pinned"));
    let mgr = AuthManager::from_tokens(pinned, opaque).with_token_path(dir.path().join("c.json"));
    let err = mgr.refresh_now().await.unwrap_err().to_string();
    assert!(err.contains("AADSTS65001"), "{err}");
    assert_eq!(requested.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn out_03_refresh_keeps_the_directory_scope_once_it_was_granted() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let (auth_base, requested) = spawn_scope_recording_token_endpoint(OUTLOOK_SCP, false).await;
    let dir = tempdir().unwrap();
    let cfg = AppConfig {
        auth_base_url: auth_base,
        client_id: "cid".into(),
        tenant_id: "tid-shared".into(),
        ..AppConfig::default()
    };

    let granted = shared_session_tokens(
        Some("User.Read User.ReadBasic.All Mail.ReadWrite"),
        -600,
        Some("rt-granted"),
    );
    let mgr = AuthManager::from_tokens(cfg, granted).with_token_path(dir.path().join("d.json"));
    mgr.refresh_now().await.unwrap();
    let seen = requested.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0], DEFAULT_SCOPES.join(" "));
}

#[test]
fn test_stored_tokens_debug_redacts_secrets() {
    let tok = StoredTokens {
        access_token: "super-secret-access-token".into(),
        refresh_token: Some("super-secret-refresh-token".into()),
        expires_at: 1_900_000_000,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u1".into()),
        user_display_name: Some("Alice".into()),
        user_email: Some("alice@example.com".into()),
        auth_mode: "pkce".into(),
    };
    let dbg = format!("{tok:?}");
    assert!(!dbg.contains("super-secret-access-token"));
    assert!(!dbg.contains("super-secret-refresh-token"));
    assert!(dbg.contains("[REDACTED]"));
    assert!(dbg.contains("Alice"));
}

#[tokio::test]
async fn test_accept_pkce_callback_ignores_stray_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task =
        tokio::spawn(async move { accept_pkce_callback(listener, "expected-state-123").await });

    let client = reqwest::Client::new();
    let stray1 = client
        .get(format!("http://{addr}/?foo=bar"))
        .send()
        .await
        .unwrap();
    assert_eq!(stray1.status(), reqwest::StatusCode::BAD_REQUEST);

    let stray2 = client
        .get(format!("http://{addr}/callback?code=wrong&state=bad-state"))
        .send()
        .await
        .unwrap();
    assert_eq!(stray2.status(), reqwest::StatusCode::BAD_REQUEST);

    let ok_resp = client
        .get(format!(
            "http://{addr}/?code=valid-auth-code&state=expected-state-123"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);

    let code = server_task.await.unwrap().unwrap();
    assert_eq!(code, "valid-auth-code");
}

#[tokio::test]
async fn test_from_tokens_is_ephemeral_and_never_persists_to_disk() {
    use axum::{routing::post, Json, Router};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let dir = tempdir().unwrap();
    let config_dir_str = dir.path().to_string_lossy().to_string();
    let _override_guard = EnvVarGuard::set(&[
        ("OUTLOOK_CONFIG_DIR", Some(&config_dir_str)),
        ("OUTLOOK_DISABLE_KEYRING", Some("1")),
    ]);
    let cred_path = dir.path().join("credentials.json");

    let app = Router::new().route(
        "/tenant-ephemeral/oauth2/v2.0/token",
        post(|| async {
            Json(serde_json::json!({
                "access_token": "ephemeral-refreshed-tok",
                "refresh_token": "ephemeral-new-rt",
                "expires_in": 3600
            }))
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        client_id: "cid-eph".into(),
        tenant_id: "tenant-ephemeral".into(),
        ..AppConfig::default()
    };

    let expired = StoredTokens {
        access_token: "ephemeral-old-tok".into(),
        refresh_token: Some("ephemeral-rt-0".into()),
        expires_at: chrono::Utc::now().timestamp() - 300,
        client_id: "cid-eph".into(),
        tenant_id: "tenant-ephemeral".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };

    let mgr = AuthManager::from_tokens(cfg, expired);
    assert!(mgr.ephemeral);
    assert!(mgr.token_path_override.is_none());

    // Refresh updates in-memory tokens without creating credentials.json on disk.
    let tok = mgr.valid_access_token().await.unwrap();
    assert_eq!(tok, "ephemeral-refreshed-tok");
    assert!(!cred_path.exists());

    let mem = mgr.current_tokens().await.unwrap();
    assert_eq!(mem.access_token, "ephemeral-refreshed-tok");
    assert_eq!(mem.refresh_token.as_deref(), Some("ephemeral-new-rt"));

    // Profile/identity cache update stays in memory and does not persist to disk.
    mgr.update_identity(
        "eph-u1".into(),
        "Ephemeral User".into(),
        Some("eph@example.com".into()),
    )
    .await
    .unwrap();
    assert!(!cred_path.exists());
    let after_identity = mgr.current_tokens().await.unwrap();
    assert_eq!(after_identity.user_id.as_deref(), Some("eph-u1"));
    assert_eq!(
        after_identity.user_display_name.as_deref(),
        Some("Ephemeral User")
    );
    assert_eq!(
        after_identity.user_email.as_deref(),
        Some("eph@example.com")
    );

    // Ephemeral AuthManager also never reads or deletes pre-existing disk credentials.
    save_tokens_to_path(&after_identity, &cred_path).unwrap();
    assert!(mgr.load_from_configured_source().unwrap().is_none());
    mgr.logout().await.unwrap();
    assert!(mgr.current_tokens().await.is_none());
    assert!(cred_path.exists());
}

#[tokio::test]
async fn diagnostic_auth_refreshes_in_memory_and_leaves_the_credential_file_untouched() {
    use axum::{routing::post, Json, Router};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let config_dir_str = dir.path().to_string_lossy().to_string();
    let _override_guard = EnvVarGuard::set(&[
        ("OUTLOOK_CONFIG_DIR", Some(&config_dir_str)),
        ("OUTLOOK_DISABLE_KEYRING", Some("1")),
    ]);
    let app = Router::new().route(
        "/tenant-diag/oauth2/v2.0/token",
        post(|| async {
            Json(serde_json::json!({
                "access_token": "diag-refreshed-tok",
                "refresh_token": "diag-new-rt",
                "expires_in": 3600
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        client_id: "cid-diag".into(),
        tenant_id: "tenant-diag".into(),
        share_m365_auth: false,
        ..AppConfig::default()
    };
    let cred_path = dir.path().join("credentials.json");
    let expiring = StoredTokens {
        access_token: "diag-old-tok".into(),
        refresh_token: Some("diag-rt-0".into()),
        expires_at: chrono::Utc::now().timestamp() + 30,
        client_id: "cid-diag".into(),
        tenant_id: "tenant-diag".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    save_tokens_to_path(&expiring, &cred_path).unwrap();
    let before = std::fs::read(&cred_path).unwrap();

    // `whoami`/`doctor`: read the stored sign-in, refresh it (expiring soon), record the /me profile.
    let diag = AuthManager::new(cfg.clone()).unwrap().without_persistence();
    assert_eq!(
        diag.current_tokens().await.unwrap().access_token,
        "diag-old-tok"
    );
    assert_eq!(
        diag.refresh_now().await.unwrap().access_token,
        "diag-refreshed-tok"
    );
    diag.update_identity("u1".into(), "Diag User".into(), None)
        .await
        .unwrap();
    assert_eq!(
        diag.current_tokens().await.unwrap().user_id.as_deref(),
        Some("u1")
    );
    assert_eq!(
        std::fs::read(&cred_path).unwrap(),
        before,
        "diagnostics rewrote credentials.json"
    );

    // Real commands keep persisting the refreshed sign-in.
    let real = AuthManager::new(cfg).unwrap();
    assert_eq!(
        real.refresh_now().await.unwrap().access_token,
        "diag-refreshed-tok"
    );
    let stored = load_tokens_from_path(&cred_path).unwrap().unwrap();
    assert_eq!(stored.access_token, "diag-refreshed-tok");
}
