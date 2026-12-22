use std::time::Duration;

use super::*;
use crate::auth::AuthManager;
use crate::config::AppConfig;

#[test]
fn test_resolve_url_relative_and_absolute() {
    let cfg = AppConfig {
        graph_base_url: "https://graph.microsoft.com/v1.0/".to_string(),
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        crate::auth::StoredTokens {
            access_token: "t".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: None,
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        },
    );
    let client = GraphClient::new(cfg, auth).unwrap();
    assert_eq!(
        client.resolve_url("/me"),
        "https://graph.microsoft.com/v1.0/me"
    );
    assert_eq!(
        client.resolve_url("me/messages"),
        "https://graph.microsoft.com/v1.0/me/messages"
    );
    assert_eq!(
        client.resolve_url("https://graph.microsoft.com/v1.0/me/messages?$skiptoken=abc"),
        "https://graph.microsoft.com/v1.0/me/messages?$skiptoken=abc"
    );
    assert_eq!(
        client.resolve_url("http://127.0.0.1:8080/next"),
        "http://127.0.0.1:8080/next"
    );
}

#[test]
fn test_retry_after_header_parsing() {
    let mut headers = reqwest::header::HeaderMap::new();
    assert_eq!(parse_retry_after_secs(&headers, 0), 1);
    assert_eq!(parse_retry_after_secs(&headers, 1), 2);
    assert_eq!(parse_retry_after_secs(&headers, 2), 4);

    headers.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
    assert_eq!(parse_retry_after_secs(&headers, 0), 7);
}

#[tokio::test]
async fn test_graph_resilience_401_429_and_batch_chunking() {
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tempfile::tempdir;

    let throttle_calls = Arc::new(AtomicUsize::new(0));
    let throttle_clone = throttle_calls.clone();
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let batch_clone = batch_calls.clone();

    let app = Router::new()
        .route(
            "/tid/oauth2/v2.0/token",
            post(|| async {
                Json(serde_json::json!({
                    "access_token": "fresh-token",
                    "refresh_token": "rt-2",
                    "expires_in": 3600
                }))
            }),
        )
        .route(
            "/v1.0/me",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer fresh-token" {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "id": "u-1",
                            "displayName": "Alice",
                            "mail": "alice@example.com",
                            "jobTitle": "Staff Engineer",
                            "department": "Core"
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(serde_json::json!({
                            "error": { "code": "InvalidAuthenticationToken", "message": "expired" }
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/throttled",
            get(move || {
                let calls = throttle_clone.clone();
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            [("Retry-After", "1")],
                            Json(serde_json::json!({ "error": { "code": "TooManyRequests" } })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "ok": true })),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1.0/$batch",
            post(move |Json(body): Json<serde_json::Value>| {
                let calls = batch_clone.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let reqs = body["requests"].as_array().unwrap();
                    assert!(reqs.len() <= 20);
                    let responses: Vec<serde_json::Value> = reqs
                        .iter()
                        .map(|r| {
                            serde_json::json!({
                                "id": r["id"],
                                "status": 200,
                                "body": { "echo": r["url"] }
                            })
                        })
                        .collect();
                    Json(serde_json::json!({ "responses": responses }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        graph_base_url: format!("http://{addr}/v1.0"),
        tenant_id: "tid".into(),
        ..AppConfig::default()
    };

    let tok = crate::auth::StoredTokens {
        access_token: "stale-token".into(),
        refresh_token: Some("rt-1".into()),
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    let auth =
        AuthManager::from_tokens(cfg.clone(), tok).with_token_path(dir.path().join("creds.json"));
    let client = GraphClient::new(cfg, auth).unwrap();

    let me = client.get_me().await.unwrap();
    assert_eq!(me.id, "u-1");
    assert_eq!(me.display_name, "Alice");
    assert_eq!(me.email.as_deref(), Some("alice@example.com"));
    assert_eq!(me.job_title.as_deref(), Some("Staff Engineer"));
    assert_eq!(me.department.as_deref(), Some("Core"));

    let val: serde_json::Value = client.get_json("/throttled").await.unwrap();
    assert_eq!(val["ok"], true);
    assert_eq!(throttle_calls.load(Ordering::SeqCst), 2);

    let sub_reqs: Vec<BatchSubRequest> = (0..25)
        .map(|i| BatchSubRequest {
            id: i.to_string(),
            method: "GET".into(),
            url: format!("/items/{i}"),
            body: None,
            headers: None,
        })
        .collect();
    let batch_resps = client.batch(&sub_reqs).await.unwrap();
    assert_eq!(batch_resps.len(), 25);
    assert_eq!(batch_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn test_retry_after_cap_at_30_secs() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::RETRY_AFTER, "3600".parse().unwrap());
    assert_eq!(parse_retry_after_secs(&headers, 0), 30);

    headers.insert(reqwest::header::RETRY_AFTER, "0".parse().unwrap());
    assert_eq!(parse_retry_after_secs(&headers, 0), 1);
}

#[tokio::test]
async fn test_502_504_retries_and_single_flight_resolve_my_user_id() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let gateway_calls = Arc::new(AtomicUsize::new(0));
    let gw_clone = gateway_calls.clone();
    let me_calls = Arc::new(AtomicUsize::new(0));
    let me_clone = me_calls.clone();

    let app = Router::new()
        .route(
            "/v1.0/gateway-flaky",
            get(move || {
                let calls = gw_clone.clone();
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    match n {
                        0 => (
                            StatusCode::BAD_GATEWAY,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "error": { "code": "BadGateway" } })),
                        ),
                        1 => (
                            StatusCode::GATEWAY_TIMEOUT,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "error": { "code": "GatewayTimeout" } })),
                        ),
                        _ => (
                            StatusCode::OK,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "ok": true })),
                        ),
                    }
                }
            }),
        )
        .route(
            "/v1.0/me",
            get(move || {
                let calls = me_clone.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    Json(serde_json::json!({
                        "id": "single-flight-u1",
                        "displayName": "Single Flight",
                        "mail": "sf@example.com"
                    }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: 9_999_999_999,
        client_id: "c".into(),
        tenant_id: "t".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = AuthManager::from_tokens(cfg.clone(), tok);
    let client = GraphClient::new(cfg, auth).unwrap();

    let gw_res: serde_json::Value = client.get_json("/gateway-flaky").await.unwrap();
    assert_eq!(gw_res["ok"], true);
    assert_eq!(gateway_calls.load(Ordering::SeqCst), 3);

    let (r1, r2, r3, r4) = tokio::join!(
        client.resolve_my_user_id(),
        client.resolve_my_user_id(),
        client.resolve_my_user_id(),
        client.resolve_my_user_id(),
    );
    assert_eq!(r1.as_deref(), Some("single-flight-u1"));
    assert_eq!(r2.as_deref(), Some("single-flight-u1"));
    assert_eq!(r3.as_deref(), Some("single-flight-u1"));
    assert_eq!(r4.as_deref(), Some("single-flight-u1"));
    assert_eq!(me_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_get_bytes_with_limit_rejects_oversized_response() {
    use axum::{routing::get, Router};

    let app = Router::new().route("/v1.0/big", get(|| async { vec![b'x'; 2048] }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: 9_999_999_999,
        client_id: "c".into(),
        tenant_id: "t".into(),
        user_id: Some("u1".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = AuthManager::from_tokens(cfg.clone(), tok);
    let client = GraphClient::new(cfg, auth).unwrap();

    let err = client
        .get_bytes_with_limit("/big", true, 1024)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds in-memory limit"));
}

#[tokio::test]
async fn test_gateway_errors_never_replay_non_idempotent_posts() {
    use axum::{
        extract::State,
        http::{Method, StatusCode, Uri},
        Json, Router,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    type Hits = Arc<Mutex<HashMap<String, usize>>>;
    let hits: Hits = Arc::default();
    let app = Router::new()
        .fallback(
            |State(hits): State<Hits>, method: Method, uri: Uri| async move {
                let n = {
                    let mut map = hits.lock().unwrap();
                    let n = map.entry(format!("{method} {}", uri.path())).or_default();
                    *n += 1;
                    *n
                };
                let status = if uri.path().ends_with("/sendMail") {
                    StatusCode::GATEWAY_TIMEOUT
                } else if n == 1
                    && matches!(
                        uri.path(),
                        "/v1.0/me/events" | "/v1.0/$batch" | "/v1.0/me/messages"
                    )
                {
                    StatusCode::SERVICE_UNAVAILABLE
                } else if n == 1 {
                    StatusCode::BAD_GATEWAY
                } else {
                    StatusCode::OK
                };
                let body = serde_json::json!({ "id": "ev-1", "responses": [] });
                (status, [("Retry-After", "0")], Json(body))
            },
        )
        .with_state(hits.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = crate::graph::mail::tests::test_graph_client(&format!("http://{addr}/v1.0"));
    let hit_count = |key: &str| hits.lock().unwrap().get(key).copied().unwrap_or(0);

    let mail = crate::models::OutgoingMail {
        subject: "Hi".into(),
        body_html: "<p>Hi</p>".into(),
        to: vec!["a@example.com".into()],
        ..Default::default()
    };
    assert!(client
        .send_mail(&mail)
        .await
        .unwrap_err()
        .is::<MailActionUnconfirmed>());
    assert_eq!(hit_count("POST /v1.0/me/sendMail"), 1);

    assert!(client.reply_mail("m1", "<p>ok</p>", false).await.is_err());
    assert_eq!(hit_count("POST /v1.0/me/messages/m1/reply"), 1);

    let event = crate::models::OutgoingEvent {
        subject: "Sync".into(),
        start_iso: "2026-12-01T09:00:00".into(),
        end_iso: "2026-12-01T10:00:00".into(),
        ..Default::default()
    };
    assert!(client.create_calendar_event(&event).await.is_err());
    assert_eq!(hit_count("POST /v1.0/me/events"), 1);
    assert!(client
        .post_json_empty("/me/messages", &serde_json::json!({}))
        .await
        .is_err());
    assert_eq!(hit_count("POST /v1.0/me/messages"), 1);

    let sub = BatchSubRequest {
        id: "1".into(),
        method: "GET".into(),
        url: "/me/messages/m1".into(),
        body: None,
        headers: None,
    };
    client.batch(&[sub]).await.unwrap();
    assert_eq!(hit_count("POST /v1.0/$batch"), 2);
    hits.lock().unwrap().remove("POST /v1.0/$batch");
    let write =
        serde_json::json!({ "requests": [{ "id": "1", "method": "POST", "url": "/me/messages" }] });
    assert!(client.post_json_empty("/$batch", &write).await.is_err());
    assert_eq!(hit_count("POST /v1.0/$batch"), 1);

    client
        .patch_json("/me/messages/m1", &serde_json::json!({ "isRead": true }))
        .await
        .unwrap();
    assert_eq!(hit_count("PATCH /v1.0/me/messages/m1"), 2);
}

#[tokio::test]
async fn test_foreign_next_link_never_receives_bearer() {
    use axum::{routing::get, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let foreign_hits = Arc::new(AtomicUsize::new(0));
    let foreign_clone = foreign_hits.clone();
    let foreign = Router::new().fallback(move || {
        let hits = foreign_clone.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Json(serde_json::json!({ "value": [] }))
        }
    });
    let foreign_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let foreign_addr = foreign_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(foreign_listener, foreign).await;
    });

    let graph = Router::new().route(
        "/v1.0/me/contacts",
        get(move || async move {
            Json(serde_json::json!({
                "value": [],
                "@odata.nextLink": format!("http://{foreign_addr}/v1.0/me/contacts?page=2")
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, graph).await;
    });
    let client = crate::graph::mail::tests::test_graph_client(&format!("http://{addr}/v1.0"));

    let err = client.list_contacts(10).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("Refusing to send Graph credentials to an unexpected host"),
        "{err:#}"
    );
    assert_eq!(foreign_hits.load(Ordering::SeqCst), 0);
}
