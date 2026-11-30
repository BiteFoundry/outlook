use std::net::IpAddr;

use axum::http::{header, Method, StatusCode};
use bitefoundry_serve::{
    is_loopback_host_header, normalize_origin, validate_bind_and_auth, ServeAuth,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::*;
use crate::{
    auth::AuthManager,
    models::{CalendarEvent, ContactItem, MailFolder, MailMessage, TodoList, TodoTask},
};

async fn spawn_test_server(api_key: Option<String>) -> String {
    spawn_test_server_with(RouterSecurity {
        api_key,
        ..RouterSecurity::default()
    })
    .await
}

async fn spawn_test_server_with(security: RouterSecurity) -> String {
    let cfg = AppConfig::default();
    let auth = AuthManager::new(cfg.clone()).unwrap();
    let graph = GraphClient::new(cfg.clone(), auth)
        .unwrap()
        .with_my_user_id("me-123");
    let storage = Storage::open_in_memory().unwrap();
    let router = build_router_with_security(cfg, graph, storage, security);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn health_is_public_and_protected_routes_require_bearer_or_x_api_key() {
    let base = spawn_test_server(Some("secret-key".to_string())).await;
    let client = reqwest::Client::new();

    // /health must succeed without Authorization header
    let res = client.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: HealthResponse = res.json().await.unwrap();
    assert!(body.ok);
    assert_eq!(body.user_id.as_deref(), Some("me-123"));
    assert_eq!(body.version, env!("CARGO_PKG_VERSION"));

    // Protected route without token -> 401
    let res = client
        .get(format!("{base}/v1/mail/folders?offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Protected route with wrong token -> 401
    let res = client
        .get(format!("{base}/v1/mail/folders?offline=true"))
        .bearer_auth("wrong-key")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Protected route with valid Bearer token -> 200
    let res = client
        .get(format!("{base}/v1/mail/folders?offline=true"))
        .bearer_auth("secret-key")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let data: Value = res.json().await.unwrap();
    assert!(data["folders"].is_array());

    // Protected route with valid x-api-key header -> 200 (parity preserved)
    let res = client
        .get(format!("{base}/v1/mail/folders?offline=true"))
        .header("x-api-key", "secret-key")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let data: Value = res.json().await.unwrap();
    assert!(data["folders"].is_array());
}

#[tokio::test]
async fn live_mail_listing_is_bounded_for_filtered_scans_and_first_syncs() {
    use axum::extract::Query as AxumQuery;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // A folder that never runs out of pages: every list or delta page holds one unflagged message
    // and another `@odata.nextLink`.
    let list_hits = Arc::new(AtomicUsize::new(0));
    let delta_hits = Arc::new(AtomicUsize::new(0));
    let graph_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let graph_base = format!("http://{}/v1.0", graph_listener.local_addr().unwrap());

    let endless = |hits: Arc<AtomicUsize>, base: String, path: &'static str| {
        get(
            move |AxumQuery(params): AxumQuery<HashMap<String, String>>| {
                let hits = Arc::clone(&hits);
                let base = base.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let page: usize = params.get("page").and_then(|v| v.parse().ok()).unwrap_or(1);
                    Json(json!({
                        "value": [{
                            "id": format!("{path}-{page}"),
                            "parentFolderId": "folder-inbox",
                            "subject": format!("Mail {page}"),
                            "receivedDateTime": "2026-11-20T05:00:00Z",
                            "isRead": true,
                            "flag": { "flagStatus": "notFlagged" }
                        }],
                        "@odata.nextLink": format!("{base}/me/mailFolders/folder-inbox/{path}?page={}", page + 1)
                    }))
                }
            },
        )
    };
    let graph_app = Router::new()
        .route(
            "/v1.0/me/mailFolders/folder-inbox/messages",
            endless(Arc::clone(&list_hits), graph_base.clone(), "messages"),
        )
        .route(
            "/v1.0/me/mailFolders/folder-inbox/messages/delta",
            endless(
                Arc::clone(&delta_hits),
                graph_base.clone(),
                "messages/delta",
            ),
        );
    tokio::spawn(async move {
        axum::serve(graph_listener, graph_app).await.unwrap();
    });

    let cfg = AppConfig {
        graph_base_url: graph_base,
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        crate::auth::StoredTokens {
            access_token: "test-access-token".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("me-123".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        },
    );
    let graph = GraphClient::new(cfg.clone(), auth)
        .unwrap()
        .with_my_user_id("me-123");
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[MailFolder {
            id: "folder-inbox".to_string(),
            display_name: "Inbox".to_string(),
            well_known_name: Some("inbox".to_string()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        }])
        .unwrap();

    let router = build_router(cfg, graph, storage, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = reqwest::Client::new();

    // Filtered listing with no match anywhere: the scan stops at the page cap instead of walking
    // the whole folder, and reports that it does not know whether more matches exist.
    let res = client
        .get(format!("{base}/v1/mail/messages?folder=inbox&flagged=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(
        list_hits.swap(0, Ordering::SeqCst),
        cli::FILTER_SCAN_MAX_PAGES
    );
    assert_eq!(body["messages"].as_array().unwrap().len(), 0);
    assert!(body.as_object().unwrap().contains_key("has_more"));
    assert!(body["has_more"].is_null());
    assert!(body.get("sync_complete").is_none());

    // Unfiltered listing of a folder with no delta link: the first sync stops at the interactive
    // budget, says so, and still returns the newest messages from a plain listing.
    let res = client
        .get(format!(
            "{base}/v1/mail/messages?folder=inbox&limit=3&refresh=true"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(
        delta_hits.load(Ordering::SeqCst),
        crate::sync::INTERACTIVE_DELTA_MAX_PAGES
    );
    assert_eq!(body["sync_complete"], false);
    assert_eq!(body["messages"].as_array().unwrap().len(), 3);
    assert!(list_hits.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn offline_sqlite_routes_and_openapi_3_1_work() {
    let cfg = AppConfig::default();
    let auth = AuthManager::new(cfg.clone()).unwrap();
    let graph = GraphClient::new(cfg.clone(), auth)
        .unwrap()
        .with_my_user_id("me-123");
    let storage = Storage::open_in_memory().unwrap();

    storage
        .upsert_mail_folders(&[MailFolder {
            id: "folder-inbox".to_string(),
            display_name: "Inbox".to_string(),
            well_known_name: Some("inbox".to_string()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 1,
            total_item_count: 1,
        }])
        .unwrap();
    storage
        .upsert_mail_messages(&[MailMessage {
            id: "mail-1".to_string(),
            internet_message_id: None,
            conversation_id: Some("conv-1".to_string()),
            folder_id: Some("folder-inbox".to_string()),
            subject: "Quarterly Release Plan".to_string(),
            from: None,
            to_recipients: Vec::new(),
            cc_recipients: Vec::new(),
            bcc_recipients: Vec::new(),
            reply_to: Vec::new(),
            received_at: "2026-11-18T10:00:00Z".to_string(),
            sent_at: None,
            last_modified_at: None,
            is_read: false,
            is_draft: false,
            flagged: true,
            importance: "high".to_string(),
            inference_classification: Some("focused".to_string()),
            has_attachments: false,
            body_loaded: true,
            preview: "Release checklist ready".to_string(),
            body_html: "<p>Release checklist ready</p>".to_string(),
            body_plain: "Release checklist ready".to_string(),
            attachments: Vec::new(),
            meeting_request: None,
            web_link: None,
            ..Default::default()
        }])
        .unwrap();
    storage
        .upsert_calendar_events(&[CalendarEvent {
            id: "ev-1".to_string(),
            subject: "Architecture Review".to_string(),
            start_iso: "2026-11-20T09:00:00Z".to_string(),
            end_iso: "2026-11-20T10:00:00Z".to_string(),
            time_zone: "UTC".to_string(),
            is_all_day: false,
            location: Some("Room 4B".to_string()),
            organizer_name: Some("Alice".to_string()),
            organizer_email: Some("alice@example.com".to_string()),
            attendees: Vec::new(),
            response_status: "accepted".to_string(),
            is_online_meeting: true,
            online_meeting_url: Some("https://teams.microsoft.com/l/meetup/1".to_string()),
            body_html: String::new(),
            body_plain: String::new(),
            is_cancelled: false,
            web_link: None,
            ..Default::default()
        }])
        .unwrap();
    storage
        .upsert_todo_lists(&[TodoList {
            id: "list-default".to_string(),
            display_name: "Tasks".to_string(),
            wellknown_list_name: Some("defaultList".to_string()),
            is_owner: true,
            is_shared: false,
        }])
        .unwrap();
    storage
        .upsert_todo_tasks(&[TodoTask {
            id: "task-1".to_string(),
            list_id: "list-default".to_string(),
            title: "Verify release checksums".to_string(),
            status: "notStarted".to_string(),
            importance: "high".to_string(),
            body_plain: None,
            due_date_iso: Some("2026-11-21T00:00:00Z".to_string()),
            reminder_iso: None,
            completed_at: None,
            created_at: None,
            updated_at: None,
        }])
        .unwrap();
    storage
        .upsert_contacts(&[ContactItem {
            id: "c-1".to_string(),
            display_name: "Alice Smith".to_string(),
            given_name: Some("Alice".to_string()),
            surname: Some("Smith".to_string()),
            email_addresses: vec!["alice@example.com".to_string()],
            mobile_phone: None,
            business_phones: Vec::new(),
            company_name: Some("Contoso".to_string()),
            job_title: None,
            department: None,
            notes: None,
            source: "contact".to_string(),
        }])
        .unwrap();

    let router = build_router(cfg, graph, storage, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Mail list offline via well-known alias
    let res = client
        .get(format!("{base}/v1/mail/messages?folder=inbox&offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["folder"]["id"], "folder-inbox");
    assert_eq!(body["messages"][0]["id"], "mail-1");

    // Mail get offline
    let res = client
        .get(format!("{base}/v1/mail/messages/mail-1?offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let msg_body: Value = res.json().await.unwrap();
    assert_eq!(msg_body["message"]["subject"], "Quarterly Release Plan");

    // Mail search offline
    let res = client
        .get(format!("{base}/v1/mail/search?q=checklist"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let search_body: Value = res.json().await.unwrap();
    assert_eq!(search_body["hits"][0]["id"], "mail-1");

    // Calendar list & get offline
    let res = client
        .get(format!(
            "{base}/v1/calendar/events?offline=true&from=2026-11-19T00:00:00Z&to=2026-11-21T00:00:00Z"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let cal_body: Value = res.json().await.unwrap();
    assert_eq!(cal_body["events"][0]["id"], "ev-1");

    let res = client
        .get(format!("{base}/v1/calendar/events/ev-1?offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let ev_body: Value = res.json().await.unwrap();
    assert_eq!(ev_body["event"]["subject"], "Architecture Review");

    // To Do lists & tasks offline
    let res = client
        .get(format!("{base}/v1/todo/lists?offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let res = client
        .get(format!("{base}/v1/todo/tasks?list=tasks&offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let tasks_body: Value = res.json().await.unwrap();
    assert_eq!(tasks_body["tasks"][0]["id"], "task-1");

    // Contacts offline
    let res = client
        .get(format!("{base}/v1/contacts?q=Alice&offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let contacts_body: Value = res.json().await.unwrap();
    assert_eq!(contacts_body["contacts"][0]["id"], "c-1");

    // OpenAPI 3.1 spec lists all Outlook v1 routes
    let res = client
        .get(format!("{base}/openapi.json"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let spec: Value = res.json().await.unwrap();
    assert_eq!(spec["openapi"], "3.1.0");
    let paths = spec["paths"].as_object().unwrap();
    for expected in [
        "/health",
        "/openapi.json",
        "/v1/whoami",
        "/v1/mail/folders",
        "/v1/mail/messages",
        "/v1/mail/messages/{id}",
        "/v1/mail/send",
        "/v1/mail/messages/{id}/reply",
        "/v1/mail/messages/{id}/forward",
        "/v1/mail/messages/{id}/attachments/{att_id}/download",
        "/v1/mail/search",
        "/v1/calendar/events",
        "/v1/calendar/events/{id}",
        "/v1/calendar/events/{id}/rsvp",
        "/v1/todo/lists",
        "/v1/todo/tasks",
        "/v1/todo/tasks/{id}",
        "/v1/contacts",
    ] {
        assert!(paths.contains_key(expected), "OpenAPI missing {expected}");
    }
}

#[tokio::test]
async fn validation_rejects_empty_bodies_and_bad_queries() {
    let base = spawn_test_server(None).await;
    let client = reqwest::Client::new();

    let res = client
        .post(format!("{base}/v1/mail/send"))
        .json(&json!({ "to": [], "subject": "Hi", "markdown": "Body" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = client
        .patch(format!("{base}/v1/mail/messages/m1"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = client
        .get(format!("{base}/v1/mail/search?q=%20%20"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = client
        .post(format!("{base}/v1/calendar/events/ev1/rsvp"))
        .json(&json!({ "response": "maybe" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = client
        .post(format!("{base}/v1/calendar/events"))
        .json(&json!({ "subject": " ", "start_iso": "2026-11-20T09:00:00Z", "end_iso": "2026-11-20T10:00:00Z" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // All-day events need YYYY-MM-DD boundaries and an exclusive end; both are rejected before Graph is called.
    for (start, end, needle) in [
        ("2026-11-23T09:00:00Z", "2026-11-24", "YYYY-MM-DD"),
        ("2026-11-23", "2026-11-23", "2026-11-24"),
    ] {
        let res = client
            .post(format!("{base}/v1/calendar/events"))
            .json(&json!({ "subject": "PTO", "start": start, "end": end, "is_all_day": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let body: Value = res.json().await.unwrap();
        assert!(body.to_string().contains(needle), "{body}");
    }

    let res = client
        .post(format!("{base}/v1/todo/tasks"))
        .json(&json!({ "title": "  " }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn non_loopback_bind_requires_api_key() {
    let loopback = ServeOptions {
        bind: "127.0.0.1".to_string(),
        port: 3939,
        ..ServeOptions::default()
    };
    let any_no_key = ServeOptions {
        bind: "0.0.0.0".to_string(),
        port: 3939,
        ..ServeOptions::default()
    };
    let lan_keyless = ServeOptions {
        bind: "192.168.1.10".to_string(),
        port: 3939,
        allow_keyless: true,
        ..ServeOptions::default()
    };
    let any_blank = ServeOptions {
        bind: "0.0.0.0".to_string(),
        port: 3939,
        api_key: Some("   ".to_string()),
        ..ServeOptions::default()
    };
    let any_with_key = ServeOptions {
        bind: "0.0.0.0".to_string(),
        port: 3939,
        api_key: Some("secret".to_string()),
        ..ServeOptions::default()
    };

    assert!(validate_bind_and_auth(&loopback.to_shared()).is_ok());
    assert!(validate_bind_and_auth(&any_no_key.to_shared()).is_err());
    assert!(validate_bind_and_auth(&lan_keyless.to_shared()).is_err());
    assert!(validate_bind_and_auth(&any_blank.to_shared()).is_err());
    assert!(validate_bind_and_auth(&any_with_key.to_shared()).is_ok());
}

#[tokio::test]
async fn keyless_server_refuses_foreign_hosts_origins_and_cross_site_fetch() {
    let base = spawn_test_server(None).await;
    let port = base.rsplit(':').next().unwrap().to_string();
    let client = reqwest::Client::new();
    let url = format!("{base}/v1/mail/folders?offline=true");

    // A plain local client (no Origin, loopback Host) is served.
    let res = client.get(&url).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let res = client
        .get(&url)
        .header(header::HOST, format!("localhost:{port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // DNS rebinding: the page's own name resolves to 127.0.0.1, so the Host header is foreign.
    for host in [
        "evil.example.com".to_string(),
        format!("evil.example.com:{port}"),
        format!("127.0.0.1.evil.example.com:{port}"),
        format!("localhost.evil.example.com:{port}"),
    ] {
        for path in ["/v1/mail/folders?offline=true", "/health", "/openapi.json"] {
            let res = client
                .get(format!("{base}{path}"))
                .header(header::HOST, &host)
                .send()
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                StatusCode::FORBIDDEN,
                "host {host} path {path}"
            );
        }
    }

    // Sec-Fetch-Site: cross-site without an explicitly allowed Origin is refused (CSRF guard).
    let res = client
        .get(&url)
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], "cross_site_forbidden");

    // No browser origin is allowed unless it was opted in - loopback pages included.
    for origin in [
        "https://evil.example.com",
        "http://localhost:3000",
        "http://127.0.0.1:5173",
        "null",
    ] {
        let res = client
            .get(&url)
            .header(header::ORIGIN, origin)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "origin {origin}");
        assert!(res
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());

        // The preflight is refused as well, so a browser never sends the real request.
        let res = client
            .request(Method::OPTIONS, &url)
            .header(header::ORIGIN, origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "preflight {origin}");
        assert!(res
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }
}

#[tokio::test]
async fn cors_answers_only_origins_that_were_opted_in() {
    let base = spawn_test_server_with(RouterSecurity {
        api_key: Some("secret-key".to_string()),
        allowed_hosts: Vec::new(),
        cors_origins: vec!["http://localhost:5173".to_string()],
    })
    .await;
    let client = reqwest::Client::new();
    let url = format!("{base}/v1/mail/folders?offline=true");

    let res = client
        .get(&url)
        .bearer_auth("secret-key")
        .header(header::ORIGIN, "http://localhost:5173")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("http://localhost:5173")
    );

    // Sec-Fetch-Site: cross-site with an explicitly opted-in Origin succeeds.
    let res = client
        .get(&url)
        .bearer_auth("secret-key")
        .header(header::ORIGIN, "http://localhost:5173")
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Sec-Fetch-Site: cross-site without Origin is still rejected with 403 even with a valid key.
    let res = client
        .get(&url)
        .bearer_auth("secret-key")
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // The preflight carries no credentials and still succeeds for the opted-in origin.
    let res = client
        .request(Method::OPTIONS, &url)
        .header(header::ORIGIN, "http://localhost:5173")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(
            header::ACCESS_CONTROL_REQUEST_HEADERS,
            "authorization,content-type",
        )
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "preflight: {}", res.status());
    assert_eq!(
        res.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("http://localhost:5173")
    );

    // A key does not make the API permissive: other origins stay refused, valid key or not.
    for origin in ["https://evil.example.com", "http://localhost:3000"] {
        let res = client
            .get(&url)
            .bearer_auth("secret-key")
            .header(header::ORIGIN, origin)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "origin {origin}");
        assert!(res
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }

    // With a key the Host check is off (reverse proxies forward their own name); auth still applies.
    let res = client
        .get(&url)
        .bearer_auth("secret-key")
        .header(header::HOST, "outlook.internal.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let res = client
        .get(&url)
        .header(header::HOST, "outlook.internal.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn keyless_server_accepts_extra_allowed_hosts() {
    let base = spawn_test_server_with(RouterSecurity {
        api_key: None,
        allowed_hosts: vec!["outlook.lan".to_string()],
        cors_origins: Vec::new(),
    })
    .await;
    let client = reqwest::Client::new();
    let url = format!("{base}/v1/mail/folders?offline=true");

    let res = client
        .get(&url)
        .header(header::HOST, "Outlook.LAN:3939")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let res = client
        .get(&url)
        .header(header::HOST, "other.lan:3939")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[test]
fn allowed_host_matching_is_exact_on_the_host_part() {
    for host in [
        "localhost",
        "LOCALHOST:3939",
        "localhost.:3939",
        "127.0.0.1",
        "127.0.0.1:3939",
        "127.8.9.10:1",
        "[::1]",
        "[::1]:3939",
    ] {
        assert!(is_loopback_host_header(host), "{host} should be allowed");
    }
    for host in [
        "",
        "evil.example.com",
        "localhost.evil.example.com",
        "127.0.0.1.evil.example.com:3939",
        "evil-localhost",
        "192.168.1.10:3939",
        "0.0.0.0:3939",
        "[::]:3939",
        "localhost@evil.example.com",
        "evil.example.com/localhost",
        "localhost evil.example.com",
    ] {
        assert!(!is_loopback_host_header(host), "{host} should be refused");
    }
}

#[test]
fn serve_key_is_generated_only_for_a_loopback_server_without_one() {
    let (_, provided) = validate_bind_and_auth(
        &ServeOptions {
            api_key: Some("mine".to_string()),
            ..ServeOptions::default()
        }
        .to_shared(),
    )
    .unwrap();
    assert_eq!(provided, ServeAuth::Token("mine".to_string()));

    let (_, keyless) = validate_bind_and_auth(
        &ServeOptions {
            allow_keyless: true,
            ..ServeOptions::default()
        }
        .to_shared(),
    )
    .unwrap();
    assert_eq!(keyless, ServeAuth::Keyless);

    let (_, ServeAuth::GeneratedToken(first)) =
        validate_bind_and_auth(&ServeOptions::default().to_shared()).unwrap()
    else {
        panic!("a loopback server without a key must generate one");
    };
    let (_, ServeAuth::GeneratedToken(second)) = validate_bind_and_auth(
        &ServeOptions {
            api_key: Some("  ".to_string()),
            ..ServeOptions::default()
        }
        .to_shared(),
    )
    .unwrap() else {
        panic!("a blank key must not disable authentication");
    };
    for token in [&first, &second] {
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    }
    assert_ne!(first, second);
}

#[test]
fn extra_allowed_hosts_come_from_a_specific_bind_address_and_the_env_list() {
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    let any: IpAddr = "0.0.0.0".parse().unwrap();
    let lan: IpAddr = "192.168.1.10".parse().unwrap();

    assert!(extra_allowed_hosts(loopback, None).is_empty());
    assert!(extra_allowed_hosts(any, Some("")).is_empty());
    assert_eq!(extra_allowed_hosts(lan, None), ["192.168.1.10"]);
    assert_eq!(
        extra_allowed_hosts(any, Some(" outlook.lan , ,box.local ")),
        ["outlook.lan", "box.local"]
    );
}

#[test]
fn cors_origins_are_normalised_to_what_browsers_send() {
    assert_eq!(
        normalize_origin(" http://localhost:5173/ ").as_deref(),
        Some("http://localhost:5173")
    );
    assert_eq!(
        normalize_origin("HTTPS://App.Example.com:443").as_deref(),
        Some("https://app.example.com")
    );
    for bad in [
        "",
        "*",
        "null",
        "localhost:5173",
        "file:///C:/app/index.html",
        "http://localhost:5173/app",
        "http://localhost:5173/?x=1",
    ] {
        assert!(
            normalize_origin(bad).is_none(),
            "{bad:?} should be rejected"
        );
    }
}

#[test]
fn api_error_maps_graph_404_401_and_resolver_ambiguity() {
    let not_found = anyhow_api_error(anyhow::anyhow!(
        "Graph API error (GET http://127.0.0.1/v1.0/me/messages/msg-missing-999): 404 Not Found [ErrorItemNotFound]"
    ));
    assert_eq!(not_found.status, StatusCode::NOT_FOUND);

    let unauth = anyhow_api_error(anyhow::anyhow!(
        "Graph API error (GET http://127.0.0.1/v1.0/me/messages): 401 Unauthorized [InvalidAuthenticationToken]"
    ));
    assert_eq!(unauth.status, StatusCode::UNAUTHORIZED);

    let forbidden = anyhow_api_error(anyhow::anyhow!(
        "Insufficient Graph permissions (403): restricted"
    ));
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);

    let ambiguous = map_resolve_error(anyhow::anyhow!(
        "Ambiguous mail folder 'Reports' matches multiple folders"
    ));
    assert_eq!(ambiguous.status, StatusCode::BAD_REQUEST);

    let missing_folder = map_resolve_error(anyhow::anyhow!("Mail folder not found: Ghost"));
    assert_eq!(missing_folder.status, StatusCode::NOT_FOUND);
}
