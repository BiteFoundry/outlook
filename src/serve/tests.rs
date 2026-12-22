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
    let cfg = AppConfig {
        share_m365_auth: false,
        ..AppConfig::default()
    };
    let auth = AuthManager::empty_for_test(cfg.clone());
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
async fn valid_bearer_distinguishes_missing_graph_login() {
    let base = spawn_test_server(Some("secret-key".into())).await;
    let response = reqwest::Client::new()
        .get(format!("{base}/v1/mail/folders"))
        .bearer_auth("secret-key")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "not_authenticated"
    );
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
            etag: None,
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
        mcp_allow_write: false,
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
        mcp_allow_write: false,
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

/// Serves `app` as a Graph stand-in and returns its `/v1.0` base URL.
async fn spawn_graph(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1.0", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    base
}

/// The real router with Bearer key `secret-key`, signed in against `cfg.graph_base_url`.
async fn spawn_graph_backed(cfg: AppConfig, storage: Storage, mcp_allow_write: bool) -> String {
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
    let security = RouterSecurity {
        api_key: Some("secret-key".to_string()),
        mcp_allow_write,
        ..RouterSecurity::default()
    };
    let router = build_router_with_security(cfg, graph, storage, security);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    base
}

#[tokio::test]
async fn patch_calendar_event_passes_if_match_and_answers_412_for_a_stale_etag() {
    use axum::{http::HeaderMap, response::IntoResponse};
    type Seen = Vec<(Option<String>, Value)>;

    let seen: Arc<std::sync::Mutex<Seen>> = Arc::default();
    let log = Arc::clone(&seen);
    let graph_base = spawn_graph(Router::new().route(
        "/v1.0/me/events/e1",
        patch(move |headers: HeaderMap, Json(body): Json<Value>| {
            let log = Arc::clone(&log);
            async move {
                let if_match = headers
                    .get("if-match")
                    .map(|v| v.to_str().unwrap().to_string());
                log.lock().unwrap().push((if_match.clone(), body));
                if if_match.as_deref() == Some("W/\"stale\"") {
                    let error = json!({ "error": { "code": "ErrorIrresolvableConflict", "message": "Change key mismatch." } });
                    return (StatusCode::PRECONDITION_FAILED, Json(error)).into_response();
                }
                Json(json!({
                    "id": "e1",
                    "@odata.etag": "W/\"e3\"",
                    "subject": "Moved",
                    "location": { "displayName": "Room 1" }
                }))
                .into_response()
            }
        }),
    ))
    .await;
    let cfg = AppConfig {
        graph_base_url: graph_base,
        ..AppConfig::default()
    };
    let base = spawn_graph_backed(cfg, Storage::open_in_memory().unwrap(), false).await;
    let client = reqwest::Client::new();
    let send = |etag: Option<&str>, body: Value| {
        let mut req = client
            .patch(format!("{base}/v1/calendar/events/e1"))
            .bearer_auth("secret-key")
            .json(&body);
        if let Some(etag) = etag {
            req = req.header("If-Match", etag);
        }
        req.send()
    };

    let res = send(
        Some("W/\"e2\""),
        json!({ "subject": "Moved", "location": "Room 1" }),
    )
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["event"]["etag"], "W/\"e3\"");
    assert_eq!(
        seen.lock().unwrap()[0],
        (
            Some("W/\"e2\"".to_string()),
            json!({ "subject": "Moved", "location": { "displayName": "Room 1" } })
        )
    );

    let res = send(Some("W/\"stale\""), json!({ "subject": "Again" }))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED);
    assert!(res.text().await.unwrap().contains("precondition_failed"));

    let res = send(None, json!({})).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "an empty edit never reaches Graph"
    );
}

#[tokio::test]
async fn calendar_range_reuses_only_a_fresh_complete_fetch_of_the_same_window() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let graph_base = spawn_graph(Router::new().route(
        "/v1.0/me/calendarView",
        get(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async {
                Json(json!({ "value": [{
                    "id": "ev-1",
                    "subject": "Standup",
                    "start": { "dateTime": "2026-12-01T09:00:00.0000000", "timeZone": "UTC" },
                    "end": { "dateTime": "2026-12-01T09:30:00.0000000", "timeZone": "UTC" }
                }] }))
            }
        }),
    ))
    .await;
    let client = reqwest::Client::new();
    let list = |base: &str, query: &str| {
        client
            .get(format!("{base}/v1/calendar/events?{query}"))
            .bearer_auth("secret-key")
            .send()
    };
    let a = "from=2026-12-01T00:00:00Z&to=2026-12-02T00:00:00Z";
    let b = "from=2026-12-03T00:00:00Z&to=2026-12-04T00:00:00Z";
    let a_refresh = format!("{a}&refresh=true");

    let cfg = AppConfig {
        graph_base_url: graph_base,
        ..AppConfig::default()
    };
    let base = spawn_graph_backed(cfg.clone(), Storage::open_in_memory().unwrap(), false).await;
    for (query, hits_after) in [(a, 1), (a, 1), (b, 2), (a_refresh.as_str(), 3)] {
        let res = list(&base, query).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(
            body["events"].as_array().unwrap().len(),
            1,
            "{query}: {body}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), hits_after, "{query}");
    }

    let no_ttl = AppConfig {
        cli_cache_ttl_secs: 0,
        ..cfg
    };
    let base = spawn_graph_backed(no_ttl, Storage::open_in_memory().unwrap(), false).await;
    for hits_after in [4, 5] {
        assert_eq!(list(&base, a).await.unwrap().status(), StatusCode::OK);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            hits_after,
            "TTL 0 always fetches"
        );
    }
}

#[tokio::test]
async fn listings_warn_about_partial_folders_and_report_directory_failures() {
    use axum::routing::post;

    let graph_base = spawn_graph(
        Router::new()
            .route(
                "/v1.0/me/mailFolders",
                get(|| async {
                    Json(json!({ "value": [{ "id": "parent", "displayName": "Projects", "childFolderCount": 1 }] }))
                }),
            )
            // Every child-folder (and well-known folder) sub-request fails.
            .route(
                "/v1.0/$batch",
                post(|Json(batch): Json<Value>| async move {
                    let failed: Vec<Value> = batch["requests"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|r| json!({ "id": r["id"], "status": 503, "body": {} }))
                        .collect();
                    Json(json!({ "responses": failed }))
                }),
            )
            .route(
                "/v1.0/me/contacts",
                get(|| async {
                    Json(json!({ "value": [{ "id": "c-1", "displayName": "Bob", "emailAddresses": [{ "address": "bob@contoso.com" }] }] }))
                }),
            )
            .route(
                "/v1.0/users",
                get(|| async {
                    let denied = json!({ "error": { "code": "Authorization_RequestDenied", "message": "Insufficient privileges" } });
                    (StatusCode::FORBIDDEN, Json(denied))
                }),
            ),
    )
    .await;
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[MailFolder {
            id: "cached-child".to_string(),
            display_name: "Kept".to_string(),
            well_known_name: None,
            parent_folder_id: Some("parent".to_string()),
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        }])
        .unwrap();
    let cfg = AppConfig {
        graph_base_url: graph_base,
        ..AppConfig::default()
    };
    let base = spawn_graph_backed(cfg, storage, false).await;
    let client = reqwest::Client::new();
    let get_json = |path: &str| {
        let req = client
            .get(format!("{base}{path}"))
            .bearer_auth("secret-key");
        async move { req.send().await.unwrap().json::<Value>().await.unwrap() }
    };

    let folders = get_json("/v1/mail/folders?refresh=true").await;
    assert_eq!(
        folders["warnings"],
        json!([crate::cli::PARTIAL_FOLDERS_WARNING])
    );
    let ids: Vec<&str> = folders["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids.len(),
        2,
        "the partial listing keeps the cached child: {ids:?}"
    );

    let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "list_mail_folders", "arguments": { "refresh": true } } });
    let res: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth("secret-key")
        .json(&rpc)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["warnings"], folders["warnings"], "{res}");
    assert_eq!(payload["returned"], 2);

    let contacts = get_json("/v1/contacts?q=Bob").await;
    assert_eq!(contacts["contacts"][0]["display_name"], "Bob");
    assert_eq!(contacts["directory"]["status"], "forbidden", "{contacts}");
}

#[tokio::test]
async fn http_mcp_is_authenticated_read_only_by_default_and_keeps_host_paths_local() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = AppConfig {
        graph_base_url: "http://127.0.0.1:9/v1.0".to_string(),
        download_dir: tmp.path().to_string_lossy().into_owned(),
        ..AppConfig::default()
    };
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_messages(&[MailMessage {
            id: "msg-1".to_string(),
            subject: "Report".to_string(),
            received_at: "2026-11-19T12:00:00Z".to_string(),
            has_attachments: true,
            attachments: vec![crate::models::MailAttachment {
                id: "att-1".to_string(),
                name: "report.pdf".to_string(),
                content_type: "application/pdf".to_string(),
                size: 3,
                is_inline: false,
                content_id: None,
                content_bytes_b64: Some("cGRm".to_string()),
            }],
            ..Default::default()
        }])
        .unwrap();
    std::fs::write(tmp.path().join("report.pdf"), b"theirs").unwrap();
    let read_only = spawn_graph_backed(cfg.clone(), storage.clone(), false).await;
    let writable = spawn_graph_backed(cfg, storage, true).await;

    let rpc = |base: &str, key: Option<&str>, method: &str, params: Value| {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let mut req = reqwest::Client::new()
            .post(format!("{base}/mcp"))
            .json(&body);
        if let Some(key) = key {
            req = req.bearer_auth(key);
        }
        req.send()
    };
    let call = |base: &str, name: &str, arguments: Value| {
        let params = json!({ "name": name, "arguments": arguments });
        rpc(base, Some("secret-key"), "tools/call", params)
    };
    let tool_names = |list: Value| -> Vec<String> {
        let tools = list["result"]["tools"].as_array().unwrap();
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };

    let res = rpc(&read_only, None, "tools/list", json!({}))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let init: Value = rpc(
        &read_only,
        Some("secret-key"),
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "outlook", "{init}");

    // Read-only by default: write tools are hidden and rejected, and marking mail read counts as a write.
    let list = rpc(&read_only, Some("secret-key"), "tools/list", json!({}));
    let names = tool_names(list.await.unwrap().json().await.unwrap());
    assert!(names.iter().any(|n| n == "get_message"), "{names:?}");
    assert!(
        !names
            .iter()
            .any(|n| ["send_mail", "create_draft", "send_draft"].contains(&n.as_str())),
        "{names:?}"
    );
    let sent: Value = call(
        &read_only,
        "send_mail",
        json!({ "to": ["a@example.com"], "subject": "s", "body": "b" }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(sent["result"]["isError"], true, "{sent}");
    // HTTP names its own switch, not the stdio `--read-only` flag.
    let sent_text = sent["result"]["content"][0]["text"].as_str().unwrap();
    assert!(sent_text.contains("read-only"), "{sent}");
    assert!(sent_text.contains("--mcp-allow-write"), "{sent}");
    let marked: Value = call(
        &read_only,
        "get_message",
        json!({ "message_id": "msg-1", "mark_read": true, "offline": true }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(marked["result"]["isError"], true, "{marked}");
    let marked_text = marked["result"]["content"][0]["text"].as_str().unwrap();
    assert!(marked_text.contains("read-only"), "{marked}");
    assert!(marked_text.contains("--mcp-allow-write"), "{marked}");
    assert!(!marked_text.contains("--read-only mode"), "{marked}");

    // Opted in: write tools appear, but files on the server host stay out of reach.
    let list = rpc(&writable, Some("secret-key"), "tools/list", json!({}));
    let names = tool_names(list.await.unwrap().json().await.unwrap());
    assert!(names.iter().any(|n| n == "send_mail"), "{names:?}");
    let host_file = tmp.path().join("report.pdf");
    for (name, arguments) in [
        (
            "send_mail",
            json!({ "to": ["a@example.com"], "subject": "s", "body": "b", "attachments": [host_file] }),
        ),
        (
            "create_draft",
            json!({ "to": ["a@example.com"], "subject": "s", "body": "b", "attachments": [host_file] }),
        ),
        (
            "download_attachment",
            json!({ "message_id": "msg-1", "offline": true, "output_dir": tmp.path() }),
        ),
    ] {
        let res: Value = call(&writable, name, arguments)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(res["result"]["isError"], true, "{res}");
        assert!(
            res.to_string().contains("not available over HTTP MCP"),
            "{res}"
        );
    }

    // A remote download lands in the configured directory, next to (not over) an existing file,
    // and reports its name there.
    let res: Value = call(
        &writable,
        "download_attachment",
        json!({ "message_id": "msg-1", "offline": true }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(res["result"]["isError"], false, "{res}");
    let payload: Value =
        serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["path"], "report (1).pdf");
    assert_eq!(
        std::fs::read(tmp.path().join("report (1).pdf")).unwrap(),
        b"pdf"
    );
    assert_eq!(
        std::fs::read(tmp.path().join("report.pdf")).unwrap(),
        b"theirs"
    );
}
