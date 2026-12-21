use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use tokio::sync::mpsc;

use crate::{
    config::AppConfig,
    graph::GraphClient,
    models::{CoreEvent, MailFolder, MailMessage, SyncCursor, POLL_RETRY_SUMMARY},
    storage::Storage,
};

use super::*;
use crate::auth::{AuthManager, StoredTokens};
use crate::models::EmailRecipient;

fn mock_client(base_url: String) -> GraphClient {
    let cfg = AppConfig {
        graph_base_url: base_url,
        ..AppConfig::default()
    };
    let tok = StoredTokens {
        access_token: "test-access-token".into(),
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
    GraphClient::new(cfg, auth).unwrap().with_my_user_id("u1")
}

#[test]
fn sync_matches_401_only_at_the_status_position() {
    for msg in [
        "Graph HTTP request failed (GET http://127.0.0.1:40123/v1.0/me/messages): connection refused",
        "Graph API error (PATCH http://127.0.0.1:8080/v1.0/me/messages/m1): 412 Precondition Failed [Conflict] item 40123",
    ] {
        assert_eq!(classify_sync_error(&anyhow::anyhow!(msg)), SyncErrorKind::Transient, "{msg}");
    }
    for msg in [
        "Graph API error (GET https://graph.microsoft.com/v1.0/me/messages): 401 Unauthorized",
        "Graph API error (GET https://graph.microsoft.com/v1.0/me/messages): 401 Access denied",
    ] {
        assert_eq!(
            classify_sync_error(&anyhow::anyhow!(msg)),
            SyncErrorKind::Unauthorized401,
            "{msg}"
        );
    }
}

#[test]
fn sync_matches_403_only_at_the_status_position() {
    for msg in [
        "Graph HTTP request failed (GET http://127.0.0.1:40312/v1.0/me/contacts): connection refused",
        "Graph API error (PATCH http://127.0.0.1:8080/v1.0/me/messages/m1): 412 Precondition Failed [Conflict] item 40363",
    ] {
        assert_eq!(classify_sync_error(&anyhow::anyhow!(msg)), SyncErrorKind::Transient, "{msg}");
    }
    for msg in [
        "Graph API error (GET https://graph.microsoft.com/v1.0/me/contacts): 403 Forbidden [ErrorAccessDenied]",
        "Graph API error (GET https://graph.microsoft.com/v1.0/me/contacts): 403 Access denied",
    ] {
        assert_eq!(classify_sync_error(&anyhow::anyhow!(msg)), SyncErrorKind::Forbidden403, "{msg}");
    }
}

#[tokio::test]
async fn test_403_capability_circuit_breakers_trip_silently() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use std::sync::atomic::AtomicUsize;

    let cal_hits = Arc::new(AtomicUsize::new(0));
    let todo_hits = Arc::new(AtomicUsize::new(0));
    let cal_c = Arc::clone(&cal_hits);
    let todo_c = Arc::clone(&todo_hits);

    let app = Router::new()
        .route(
            "/v1.0/me/calendarView/delta",
            get(move || {
                cal_c.fetch_add(1, Ordering::SeqCst);
                async {
                    (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({
                            "error": { "code": "ErrorAccessDenied", "message": "Access is denied" }
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/todo/lists",
            get(move || {
                todo_c.fetch_add(1, Ordering::SeqCst);
                async {
                    (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({
                            "error": { "code": "Forbidden", "message": "Insufficient privileges" }
                        })),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(format!("http://{addr}/v1.0"));
    let storage = Storage::open_in_memory().unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let shared = SyncSharedState::new();
    let mut backoff = ErrorBackoffState::new(60_000);
    let mut breakers = CapabilityCircuitBreakers::default();
    let fp = current_token_fingerprint(&client).await;

    // First call gets 403 and trips both circuit breakers silently
    poll_calendar_quiet(
        &client,
        &storage,
        &event_tx,
        &shared,
        &mut backoff,
        &mut breakers,
        &fp,
    )
    .await;
    poll_todo_quiet(
        None,
        &client,
        &storage,
        &event_tx,
        &shared,
        &mut backoff,
        &mut breakers,
        &fp,
    )
    .await;
    assert!(breakers.is_calendar_disabled(&fp));
    assert!(breakers.is_todo_disabled(&fp));
    assert_eq!(cal_hits.load(Ordering::SeqCst), 1);
    assert_eq!(todo_hits.load(Ordering::SeqCst), 1);

    // Second call does NOT hit Graph at all
    poll_calendar_quiet(
        &client,
        &storage,
        &event_tx,
        &shared,
        &mut backoff,
        &mut breakers,
        &fp,
    )
    .await;
    poll_todo_quiet(
        None,
        &client,
        &storage,
        &event_tx,
        &shared,
        &mut backoff,
        &mut breakers,
        &fp,
    )
    .await;
    assert_eq!(cal_hits.load(Ordering::SeqCst), 1);
    assert_eq!(todo_hits.load(Ordering::SeqCst), 1);

    // Zero SyncError and zero POLL_RETRY_SUMMARY emitted on 403
    assert!(event_rx.try_recv().is_err());
}

#[tokio::test]
async fn test_quiet_poll_retry_summary_and_recovery_without_sync_error() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use std::sync::atomic::AtomicBool;

    let fail_mode = Arc::new(AtomicBool::new(true));
    let fail_c1 = Arc::clone(&fail_mode);
    let fail_c2 = Arc::clone(&fail_mode);
    let fail_c3 = Arc::clone(&fail_mode);

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(move || {
                let should_fail = fail_c1.load(Ordering::SeqCst);
                async move {
                    if should_fail {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({ "error": { "code": "InternalServerError", "message": "transient" } })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "value": [{
                                    "id": "fld-inbox",
                                    "displayName": "Inbox",
                                    "wellKnownName": "inbox",
                                    "childFolderCount": 0,
                                    "unreadItemCount": 0,
                                    "totalItemCount": 0
                                }]
                            })),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/{fid}/messages",
            get(move || {
                let should_fail = fail_c3.load(Ordering::SeqCst);
                async move {
                    if should_fail {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({ "error": { "code": "ServiceUnavailable", "message": "busy" } })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({ "value": [] })),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/{fid}/messages/delta",
            get(move || {
                let should_fail = fail_c2.load(Ordering::SeqCst);
                async move {
                    if should_fail {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({ "error": { "code": "ServiceUnavailable", "message": "busy" } })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "value": [],
                                "@odata.deltaLink": "https://example.com/delta?tok=1"
                            })),
                        )
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(format!("http://{addr}/v1.0"));
    let storage = Storage::open_in_memory().unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let shared = SyncSharedState::new();
    let mut mail_backoff = ErrorBackoffState::new(15_000);
    let slow_backoff = ErrorBackoffState::new(60_000);
    let mut last_folders = None;

    // First transient failure emits POLL_RETRY_SUMMARY (never SyncError!)
    poll_mail_lane2_quiet(
        &client,
        &storage,
        &event_tx,
        &shared,
        &mut mail_backoff,
        &slow_backoff,
        &mut last_folders,
    )
    .await;
    assert!(mail_backoff.is_degraded());

    let ev1 = event_rx.try_recv().unwrap();
    assert!(matches!(
        ev1,
        CoreEvent::SyncStateChanged { busy: false, ref summary } if summary == POLL_RETRY_SUMMARY
    ));
    assert!(event_rx.try_recv().is_err());

    // Recovery transitions back to "Synced"
    fail_mode.store(false, Ordering::SeqCst);
    poll_mail_lane2_quiet(
        &client,
        &storage,
        &event_tx,
        &shared,
        &mut mail_backoff,
        &slow_backoff,
        &mut last_folders,
    )
    .await;
    assert!(!mail_backoff.is_degraded());

    let mut saw_synced = false;
    while let Ok(ev) = event_rx.try_recv() {
        assert!(!matches!(ev, CoreEvent::SyncError(_)));
        if matches!(
            ev,
            CoreEvent::SyncStateChanged { busy: false, ref summary } if summary == "Synced"
        ) {
            saw_synced = true;
        }
    }
    assert!(saw_synced);
}

#[tokio::test]
async fn test_spawn_sync_engine_lifecycle_and_idle_shrink() {
    let config = AppConfig::default();
    let client = mock_client("http://127.0.0.1:1/v1.0".to_string());
    let storage = Storage::open_in_memory().unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();

    let ctrl = spawn_sync_engine(config, client, storage.clone(), event_tx);
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Mail,
        active_folder_id: Some("inbox".to_string()),
        active_message_id: None,
        active_todo_list_id: None,
    });
    ctrl.notify_activity();
    ctrl.request(SyncCommand::Shutdown);

    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while event_rx.recv().await.is_some() {}
    })
    .await;
    assert!(closed.is_ok());

    let mut was_idle = false;
    maybe_shrink_on_idle(
        Duration::from_secs(IDLE_THRESHOLD_SECS),
        &mut was_idle,
        &storage,
    );
    assert!(was_idle);

    let incoming = vec![MailMessage {
        id: "m-new".to_string(),
        internet_message_id: None,
        conversation_id: None,
        folder_id: Some("inbox".to_string()),
        subject: "Alert".to_string(),
        from: Some(EmailRecipient {
            name: Some("Alice".to_string()),
            address: "alice@example.com".to_string(),
        }),
        to_recipients: Vec::new(),
        cc_recipients: Vec::new(),
        bcc_recipients: Vec::new(),
        reply_to: Vec::new(),
        received_at: "2026-11-18T12:00:00Z".to_string(),
        sent_at: None,
        last_modified_at: None,
        is_read: false,
        is_draft: false,
        flagged: false,
        importance: "normal".to_string(),
        inference_classification: None,
        has_attachments: false,
        body_loaded: false,
        preview: "Server alert".to_string(),
        body_html: String::new(),
        body_plain: String::new(),
        attachments: Vec::new(),
        meeting_request: None,
        web_link: None,
        ..Default::default()
    }];
    let cand = find_new_unread_mail_candidate("inbox", &storage, &incoming).unwrap();
    assert_eq!(cand.item_id, "m-new");
    assert_eq!(cand.subject, "Alert");
}

#[tokio::test]
async fn test_sync_mail_folder_initial_uses_fast_page_and_bootstraps_delta() {
    use axum::{routing::get, Json, Router};
    use std::sync::atomic::AtomicUsize;

    let delta_hits = Arc::new(AtomicUsize::new(0));
    let delta_hits_c = Arc::clone(&delta_hits);
    let page_hits = Arc::new(AtomicUsize::new(0));
    let page_hits_c = Arc::clone(&page_hits);

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [{
                        "id": "fld-inbox",
                        "displayName": "Inbox",
                        "wellKnownName": "inbox",
                        "childFolderCount": 0,
                        "unreadItemCount": 1,
                        "totalItemCount": 2
                    }]
                }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/{fid}/messages",
            get(move || {
                page_hits_c.fetch_add(1, Ordering::SeqCst);
                async {
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "m1",
                                "parentFolderId": "fld-inbox",
                                "subject": "Fast Page 1",
                                "receivedDateTime": "2026-11-18T10:00:00Z",
                                "isRead": false,
                                "bodyPreview": "Preview 1"
                            },
                            {
                                "id": "m2",
                                "parentFolderId": "fld-inbox",
                                "subject": "Fast Page 2",
                                "receivedDateTime": "2026-11-18T09:00:00Z",
                                "isRead": true,
                                "bodyPreview": "Preview 2"
                            }
                        ],
                        "@odata.nextLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages?$skip=50"
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/{fid}/messages/delta",
            get(move || {
                delta_hits_c.fetch_add(1, Ordering::SeqCst);
                async {
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "m1",
                                "parentFolderId": "fld-inbox",
                                "subject": "Fast Page 1",
                                "receivedDateTime": "2026-11-18T10:00:00Z",
                                "isRead": false,
                                "bodyPreview": "Preview 1"
                            },
                            {
                                "id": "m2",
                                "parentFolderId": "fld-inbox",
                                "subject": "Fast Page 2",
                                "receivedDateTime": "2026-11-18T09:00:00Z",
                                "isRead": true,
                                "bodyPreview": "Preview 2"
                            }
                        ],
                        "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
                    }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(format!("http://{addr}/v1.0"));
    let storage = Storage::open_in_memory().unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();

    sync_mail_folder("inbox", &client, &storage, &event_tx, false)
        .await
        .unwrap();

    assert_eq!(page_hits.load(Ordering::SeqCst), 1);
    assert_eq!(delta_hits.load(Ordering::SeqCst), 1);

    let hist_cursor = storage
        .get_sync_cursor("mail_history:fld-inbox")
        .unwrap()
        .expect("history cursor stored under real folder ID");
    assert_eq!(
        hist_cursor.history_next_link.as_deref(),
        Some("https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages?$skip=50")
    );
    let delta_cursor = storage
        .get_sync_cursor("mail_delta:fld-inbox")
        .unwrap()
        .expect("delta cursor stored under real folder ID");
    assert!(delta_cursor
        .delta_link
        .as_deref()
        .is_some_and(|l| l.contains("deltatoken=d1")));

    let ev = event_rx.try_recv().expect("MailMessagesUpdated emitted");
    match ev {
        CoreEvent::MailMessagesUpdated {
            folder_id,
            messages,
            ..
        } => {
            assert_eq!(folder_id, "fld-inbox");
            assert_eq!(messages.len(), 2);
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[tokio::test]
async fn test_concurrent_hydrate_message_emits_body_loaded_and_coalesces() {
    use axum::{extract::Path as AxumPath, routing::get, Json, Router};
    use std::sync::atomic::AtomicUsize;

    let msg_hits = Arc::new(AtomicUsize::new(0));
    let msg_hits_c = Arc::clone(&msg_hits);

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders/inbox/messages",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                Json(serde_json::json!({ "value": [] }))
            }),
        )
        .route(
            "/v1.0/me/messages/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let hits = Arc::clone(&msg_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    Json(serde_json::json!({
                        "id": id,
                        "parentFolderId": "inbox",
                        "subject": "Hydrated Subject",
                        "receivedDateTime": "2026-11-18T11:00:00Z",
                        "bodyPreview": "Preview",
                        "body": { "contentType": "html", "content": "<p>Full concurrent body</p>" }
                    }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(format!("http://{addr}/v1.0"));
    let storage = Storage::open_in_memory().unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();

    let ctrl = spawn_sync_engine(AppConfig::default(), client, storage.clone(), event_tx);
    ctrl.request(SyncCommand::SyncFolder {
        folder_id: "inbox".to_string(),
    });
    ctrl.request(SyncCommand::HydrateMessage {
        message_id: "msg-1".to_string(),
    });
    ctrl.request(SyncCommand::HydrateMessage {
        message_id: "msg-1".to_string(),
    });
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Mail,
        active_folder_id: None,
        active_message_id: Some("msg-1".to_string()),
        active_todo_list_id: None,
    });

    let hydrated = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(ev) = event_rx.recv().await {
            if let CoreEvent::MailMessageHydrated(msg) = ev {
                return msg;
            }
        }
        panic!("channel closed without MailMessageHydrated");
    })
    .await
    .expect("timed out waiting for hydration");

    assert_eq!(hydrated.id, "msg-1");
    assert!(hydrated.body_loaded);
    assert!(hydrated.body_plain.contains("Full concurrent body"));
    assert_eq!(msg_hits.load(Ordering::SeqCst), 1);

    ctrl.request(SyncCommand::Shutdown);
}

#[tokio::test]
async fn test_bootstrap_outlook_fetches_sentitems() {
    use axum::{routing::get, Json, Router};

    let app = Router::new()
        .route(
            "/v1.0/me",
            get(|| async {
                Json(serde_json::json!({
                    "id": "u1",
                    "displayName": "Tester",
                    "mail": "me@example.com"
                }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [
                        { "id": "fld-inbox", "displayName": "받은 편지함", "childFolderCount": 0 },
                        { "id": "fld-sent", "displayName": "보낸 편지함", "childFolderCount": 0 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/fld-inbox/messages/delta",
            get(|| async {
                Json(serde_json::json!({
                    "value": [{
                        "id": "in-1",
                        "parentFolderId": "fld-inbox",
                        "subject": "Inbox Mail",
                        "receivedDateTime": "2026-11-18T10:00:00Z",
                        "isRead": true
                    }],
                    "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=in1"
                }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/fld-sent/messages/delta",
            get(|| async {
                Json(serde_json::json!({
                    "value": [{
                        "id": "sent-1",
                        "parentFolderId": "fld-sent",
                        "subject": "Sent Mail",
                        "receivedDateTime": "2026-11-18T09:00:00Z",
                        "isRead": true
                    }],
                    "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/mailFolders/fld-sent/messages/delta?$deltatoken=sent1"
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(format!("http://{addr}/v1.0"));
    let storage = Storage::open_in_memory().unwrap();
    bootstrap_outlook(&client, &storage).await.unwrap();

    let sent_msgs = storage
        .list_mail_messages(Some("sentitems"), false, false, false, 10)
        .unwrap();
    assert_eq!(sent_msgs.len(), 1);
    assert_eq!(sent_msgs[0].id, "sent-1");
}

#[tokio::test]
async fn test_sync_mail_folder_delta_multipage_interrupted_reconcile_and_expired() {
    use axum::{
        extract::RawQuery, http::StatusCode, response::IntoResponse, routing::get, Json, Router,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    let fail_page2 = Arc::new(AtomicBool::new(true));
    let fail_page2_c = Arc::clone(&fail_page2);
    let expire_token = Arc::new(AtomicBool::new(false));
    let expire_token_c = Arc::clone(&expire_token);
    let post_expire_removed = Arc::new(AtomicBool::new(false));
    let post_expire_removed_c = Arc::clone(&post_expire_removed);
    let delta_calls = Arc::new(AtomicUsize::new(0));
    let delta_calls_c = Arc::clone(&delta_calls);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_for_router = format!("http://{addr}/v1.0");
    let base_c = base_for_router.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [
                        { "id": "fld-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "childFolderCount": 0, "unreadItemCount": 1, "totalItemCount": 6 },
                        { "id": "fld-archive", "displayName": "Archive", "wellKnownName": "archive", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 1 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/fld-inbox/messages/delta",
            get(move |RawQuery(query): RawQuery| {
                let q = query.unwrap_or_default();
                let fail_p2 = Arc::clone(&fail_page2_c);
                let expire = Arc::clone(&expire_token_c);
                let after_exp = Arc::clone(&post_expire_removed_c);
                let calls = Arc::clone(&delta_calls_c);
                let base = base_c.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if q.contains("deltatoken=d1") {
                        if expire.load(Ordering::SeqCst) {
                            return (
                                StatusCode::GONE,
                                Json(serde_json::json!({
                                    "error": { "code": "syncStateNotFound", "message": "Delta token expired" }
                                })),
                            )
                                .into_response();
                        }
                        return Json(serde_json::json!({
                            "value": [
                                { "id": "m-page1", "@removed": { "reason": "deleted" } },
                                { "id": "m-moved-same-id", "@removed": { "reason": "deleted" } }
                            ],
                            "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d2")
                        }))
                        .into_response();
                    }

                    if q.contains("page=2") {
                        if fail_p2.load(Ordering::SeqCst) {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({
                                    "error": { "code": "InternalServerError", "message": "Simulated mid-delta failure" }
                                })),
                            )
                                .into_response();
                        }
                        return Json(serde_json::json!({
                            "value": [{
                                "id": "m-page2",
                                "parentFolderId": "fld-inbox",
                                "subject": "Page 2 Mail",
                                "receivedDateTime": "2026-11-18T10:02:00Z",
                                "isRead": true
                            }],
                            "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=3")
                        }))
                        .into_response();
                    }
                    if q.contains("page=3") {
                        return Json(serde_json::json!({
                            "value": [{
                                "id": "m-page3",
                                "parentFolderId": "fld-inbox",
                                "subject": "Page 3 Mail",
                                "receivedDateTime": "2026-11-18T10:03:00Z",
                                "isRead": true
                            }],
                            "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=4")
                        }))
                        .into_response();
                    }
                    if q.contains("page=4") {
                        return Json(serde_json::json!({
                            "value": [{
                                "id": "m-page4",
                                "parentFolderId": "fld-inbox",
                                "subject": "Page 4 Mail",
                                "receivedDateTime": "2026-11-18T10:04:00Z",
                                "isRead": true
                            }],
                            "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=5")
                        }))
                        .into_response();
                    }
                    if q.contains("page=5") {
                        let val = if after_exp.load(Ordering::SeqCst) {
                            serde_json::json!([])
                        } else {
                            serde_json::json!([{
                                "id": "m-page5",
                                "parentFolderId": "fld-inbox",
                                "subject": "Page 5 Mail",
                                "receivedDateTime": "2026-11-18T10:05:00Z",
                                "isRead": false
                            }])
                        };
                        return Json(serde_json::json!({
                            "value": val,
                            "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1")
                        }))
                        .into_response();
                    }

                    // Page 1 of initial delta
                    Json(serde_json::json!({
                        "value": [{
                            "id": "m-page1",
                            "parentFolderId": "fld-inbox",
                            "subject": "Page 1 Mail",
                            "receivedDateTime": "2026-11-18T10:01:00Z",
                            "isRead": false
                        }],
                        "@odata.nextLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?page=2")
                    }))
                    .into_response()
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_for_router);
    let storage = Storage::open_in_memory().unwrap();
    // Seed a stale ghost in inbox AND a moved item already in archive (same ID)
    storage
        .upsert_mail_folders(&[
            MailFolder {
                id: "fld-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 1,
                total_item_count: 1,
            },
            MailFolder {
                id: "fld-archive".into(),
                display_name: "Archive".into(),
                well_known_name: Some("archive".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 1,
            },
        ])
        .unwrap();
    let make_seed = |id: &str, folder: &str| MailMessage {
        id: id.into(),
        internet_message_id: None,
        conversation_id: None,
        folder_id: Some(folder.into()),
        subject: format!("Seed {id}"),
        from: None,
        to_recipients: vec![],
        cc_recipients: vec![],
        bcc_recipients: vec![],
        reply_to: vec![],
        received_at: "2026-11-18T09:00:00Z".into(),
        sent_at: None,
        last_modified_at: None,
        is_read: true,
        is_draft: false,
        flagged: false,
        importance: "normal".into(),
        inference_classification: None,
        has_attachments: false,
        body_loaded: false,
        preview: String::new(),
        body_html: String::new(),
        body_plain: String::new(),
        attachments: vec![],
        meeting_request: None,
        web_link: None,
        ..Default::default()
    };
    storage
        .upsert_mail_messages(&[
            make_seed("m-stale-ghost", "fld-inbox"),
            make_seed("m-moved-same-id", "fld-archive"),
        ])
        .unwrap();

    // 1. Interrupted initial delta (page 2 returns 500) must NOT prune existing cache or save a cursor
    let err = sync_mail_folder_delta("inbox", &client, &storage, None, false).await;
    assert!(err.is_err());
    assert!(storage.get_mail_message("m-stale-ghost").unwrap().is_some());
    assert!(storage
        .get_sync_cursor("mail_delta:fld-inbox")
        .unwrap()
        .is_none());

    // 2. Retry succeeds across all 5 pages (> old DELTA_MAX_PAGES=4), reconciles stale ghost,
    // preserves archive item, and stores real-folder-ID delta cursor.
    fail_page2.store(false, Ordering::SeqCst);
    let outcome = sync_mail_folder_delta("inbox", &client, &storage, None, false)
        .await
        .unwrap();
    assert_eq!(outcome.folder_id, "fld-inbox");
    assert!(storage.get_mail_message("m-stale-ghost").unwrap().is_none());
    assert!(storage.get_mail_message("m-page5").unwrap().is_some());
    assert_eq!(
        storage
            .get_mail_message("m-moved-same-id")
            .unwrap()
            .unwrap()
            .folder_id
            .as_deref(),
        Some("fld-archive")
    );
    assert!(storage
        .get_sync_cursor("mail_delta:fld-inbox")
        .unwrap()
        .unwrap()
        .delta_link
        .as_deref()
        .is_some_and(|l| l.contains("deltatoken=d1")));

    // 3. Incremental delta deletes m-page1 in inbox, but late @removed for m-moved-same-id
    // preserves it in fld-archive!
    sync_mail_folder_delta("inbox", &client, &storage, None, true)
        .await
        .unwrap();
    assert!(storage.get_mail_message("m-page1").unwrap().is_none());
    assert_eq!(
        storage
            .get_mail_message("m-moved-same-id")
            .unwrap()
            .unwrap()
            .folder_id
            .as_deref(),
        Some("fld-archive"),
        "late source-folder @removed must preserve item already moved to archive"
    );

    // 4. Expired delta token (410) triggers full re-bootstrap and reconciles m-page5 removed remotely
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: "mail_delta:fld-inbox".into(),
            delta_link: Some(format!(
                "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
            )),
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
        .unwrap();
    expire_token.store(true, Ordering::SeqCst);
    post_expire_removed.store(true, Ordering::SeqCst);
    sync_mail_folder_delta("inbox", &client, &storage, None, false)
        .await
        .unwrap();
    assert!(storage.get_mail_message("m-page5").unwrap().is_none());
    assert!(storage.get_mail_message("m-page2").unwrap().is_some());
    assert!(storage
        .get_mail_message("m-moved-same-id")
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn test_mail_delta_bootstrap_501_pages_cyclic_and_partial_safety() {
    use axum::{
        extract::Query, http::StatusCode, response::IntoResponse, routing::get, Json, Router,
    };
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    const TOTAL_PAGES: usize = 501;
    // mode: 0 = cyclic nextLink at page 3 -> page 2; 1 = 500 error at page 250; 2 = healthy 501 pages
    let mode = Arc::new(AtomicU8::new(0));
    let delta_hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/v1.0");
    let base_for_router = base_url.clone();

    let mode_r = Arc::clone(&mode);
    let hits_r = Arc::clone(&delta_hits);
    let app = Router::new().route(
        "/v1.0/me/mailFolders/fld-large/messages/delta",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let mode = Arc::clone(&mode_r);
            let hits = Arc::clone(&hits_r);
            let base = base_url.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if params.contains_key("$deltatoken") {
                    return Json(serde_json::json!({
                        "value": [],
                        "@odata.deltaLink": format!("{base}/me/mailFolders/fld-large/messages/delta?$deltatoken=large-d2")
                    }))
                    .into_response();
                }

                let page: usize = params
                    .get("page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let cur_mode = mode.load(Ordering::SeqCst);

                if cur_mode == 1 && page == 250 {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({
                            "error": { "code": "InternalServerError", "message": "Page 250 transient failure" }
                        })),
                    )
                        .into_response();
                }

                let item = serde_json::json!({
                    "id": format!("large-m-{page:04}"),
                    "parentFolderId": "fld-large",
                    "subject": format!("Large Folder Mail {page}"),
                    "receivedDateTime": "2026-11-20T05:00:00Z",
                    "isRead": true
                });

                if cur_mode == 0 && page >= 3 {
                    return Json(serde_json::json!({
                        "value": [item],
                        "@odata.nextLink": format!("{base}/me/mailFolders/fld-large/messages/delta?page=2")
                    }))
                    .into_response();
                }

                if page < TOTAL_PAGES {
                    Json(serde_json::json!({
                        "value": [item],
                        "@odata.nextLink": format!("{base}/me/mailFolders/fld-large/messages/delta?page={}", page + 1)
                    }))
                    .into_response()
                } else {
                    Json(serde_json::json!({
                        "value": [item],
                        "@odata.deltaLink": format!("{base}/me/mailFolders/fld-large/messages/delta?$deltatoken=large-d1")
                    }))
                    .into_response()
                }
            }
        }),
    );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_for_router);
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[MailFolder {
            id: "fld-large".into(),
            display_name: "Large Archive".into(),
            well_known_name: None,
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: TOTAL_PAGES as i32,
        }])
        .unwrap();
    storage
        .upsert_mail_messages(&[MailMessage {
            id: "m-orphan-large".into(),
            internet_message_id: None,
            conversation_id: None,
            folder_id: Some("fld-large".into()),
            subject: "Prior Cached Orphan".into(),
            from: None,
            to_recipients: vec![],
            cc_recipients: vec![],
            bcc_recipients: vec![],
            reply_to: vec![],
            received_at: "2026-11-19T00:00:00Z".into(),
            sent_at: None,
            last_modified_at: None,
            is_read: true,
            is_draft: false,
            flagged: false,
            importance: "normal".into(),
            inference_classification: None,
            has_attachments: false,
            body_loaded: false,
            preview: String::new(),
            body_html: String::new(),
            body_plain: String::new(),
            attachments: vec![],
            meeting_request: None,
            web_link: None,
            ..Default::default()
        }])
        .unwrap();

    // 1. Cyclic nextLink fails fast and preserves prior cached row + empty delta_link
    let cyc_err =
        sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, false, 1)
            .await
            .expect_err("cyclic nextLink must fail");
    assert!(format!("{cyc_err:#}").contains("Cyclic or repeated @odata.nextLink"));
    assert_eq!(delta_hits.load(Ordering::SeqCst), 3);
    assert!(storage
        .get_mail_message("m-orphan-large")
        .unwrap()
        .is_some());
    assert!(storage
        .get_sync_cursor("mail_delta:fld-large")
        .unwrap()
        .is_none());

    // 2. Mid-stream 500 error at page 250 preserves prior cached row + empty delta_link
    mode.store(1, Ordering::SeqCst);
    delta_hits.store(0, Ordering::SeqCst);
    let err_250 =
        sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, false, 1)
            .await
            .expect_err("page 250 error must abort bootstrap");
    assert!(
        format!("{err_250:#}").contains("500")
            || format!("{err_250:#}").contains("InternalServerError")
    );
    assert_eq!(delta_hits.load(Ordering::SeqCst), 250);
    assert!(storage
        .get_mail_message("m-orphan-large")
        .unwrap()
        .is_some());
    assert!(storage
        .get_sync_cursor("mail_delta:fld-large")
        .unwrap()
        .is_none());

    // 3. Healthy 501-page bootstrap reaches terminal deltaLink, caches all 501 rows (header-only),
    // prunes m-orphan-large, and persists deltaLink so follow-up sync takes 1 incremental call.
    mode.store(2, Ordering::SeqCst);
    delta_hits.store(0, Ordering::SeqCst);
    let outcome =
        sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, false, 1)
            .await
            .expect("501-page bootstrap must succeed");
    assert_eq!(outcome.folder_id, "fld-large");
    assert_eq!(delta_hits.load(Ordering::SeqCst), TOTAL_PAGES);
    assert!(storage
        .get_mail_message("m-orphan-large")
        .unwrap()
        .is_none());
    let first_msg = storage.get_mail_message("large-m-0001").unwrap().unwrap();
    let last_msg = storage.get_mail_message("large-m-0501").unwrap().unwrap();
    assert!(!first_msg.body_loaded && !last_msg.body_loaded);
    assert_eq!(
        storage
            .list_mail_summaries(Some("fld-large"), 600)
            .unwrap()
            .len(),
        TOTAL_PAGES
    );
    let saved_cur = storage
        .get_sync_cursor("mail_delta:fld-large")
        .unwrap()
        .expect("terminal deltaLink must be persisted");
    assert!(saved_cur
        .delta_link
        .as_deref()
        .is_some_and(|l| l.contains("$deltatoken=large-d1")));

    // 4. Subsequent sync uses saved deltaLink in 1 call (never replays pages 1..500)
    delta_hits.store(0, Ordering::SeqCst);
    sync_mail_folder_delta_with_page_size("fld-large", &client, &storage, None, true, 1)
        .await
        .unwrap();
    assert_eq!(delta_hits.load(Ordering::SeqCst), 1);
}

fn test_folder(id: &str, name: &str, parent: Option<&str>, children: i32) -> MailFolder {
    MailFolder {
        id: id.into(),
        display_name: name.into(),
        well_known_name: None,
        parent_folder_id: parent.map(str::to_string),
        child_folder_count: children,
        unread_item_count: 0,
        total_item_count: 0,
    }
}

#[tokio::test]
async fn test_partial_folder_listing_never_deletes_cached_folders() {
    use axum::{
        routing::{get, post},
        Json, Router,
    };
    use std::sync::atomic::{AtomicU8, Ordering};

    // mode: 0 = the Projects child listing is throttled; 1 = clean listing, Alpha really removed
    let mode = Arc::new(AtomicU8::new(0));
    let mode_batch = Arc::clone(&mode);
    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [
                        { "id": "f-inbox", "displayName": "Inbox", "childFolderCount": 1, "unreadItemCount": 0, "totalItemCount": 1 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/$batch",
            post(move |Json(payload): Json<serde_json::Value>| {
                let mode = Arc::clone(&mode_batch);
                async move {
                    let cur = mode.load(Ordering::SeqCst);
                    let responses: Vec<serde_json::Value> = payload["requests"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|r| {
                            let id = r["id"].as_str().unwrap_or_default().to_string();
                            let url = r["url"].as_str().unwrap_or_default().to_string();
                            if url.starts_with("/me/mailFolders/f-inbox/childFolders") {
                                let grandchildren = if cur == 0 { 1 } else { 0 };
                                serde_json::json!({ "id": id, "status": 200, "body": { "value": [
                                    { "id": "f-proj", "displayName": "Projects", "parentFolderId": "f-inbox", "childFolderCount": grandchildren, "unreadItemCount": 0, "totalItemCount": 0 }
                                ] } })
                            } else if url.starts_with("/me/mailFolders/f-proj/childFolders") {
                                serde_json::json!({ "id": id, "status": 429, "body": { "error": { "code": "TooManyRequests", "message": "throttled" } } })
                            } else {
                                serde_json::json!({ "id": id, "status": 404, "body": {} })
                            }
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

    let client = mock_client(format!("http://{addr}/v1.0"));
    let storage = Storage::open_in_memory().unwrap();
    storage
        .replace_mail_folders(&[
            test_folder("f-inbox", "Inbox", None, 1),
            test_folder("f-proj", "Projects", Some("f-inbox"), 1),
            test_folder("f-alpha", "Alpha", Some("f-proj"), 0),
        ])
        .unwrap();
    let cached_ids = |st: &Storage| {
        let mut ids: Vec<String> = st
            .list_mail_folders()
            .unwrap()
            .into_iter()
            .map(|f| f.id)
            .collect();
        ids.sort();
        ids
    };

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut last_folders = None;

    // Throttled child listing: the tree is partial, so Alpha (which Graph never listed) survives.
    poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
        .await
        .unwrap();
    assert_eq!(cached_ids(&storage), ["f-alpha", "f-inbox", "f-proj"]);
    assert!(
        last_folders.is_none(),
        "a partial tree must not become the poll baseline"
    );
    // The merged cache (not the partial listing) still reaches the UI, so Alpha stays visible.
    let Ok(CoreEvent::MailFoldersUpdated(pushed)) = rx.try_recv() else {
        panic!("a partial tree must still push the merged folder cache to the UI");
    };
    let mut pushed_ids: Vec<String> = pushed.into_iter().map(|f| f.id).collect();
    pushed_ids.sort();
    assert_eq!(pushed_ids, ["f-alpha", "f-inbox", "f-proj"]);
    assert!(rx.try_recv().is_err());

    // The resolver's live refresh takes the same path.
    let err =
        crate::resolver::resolve_mail_folder(&client, &storage, "No Such Folder", false).await;
    assert!(err.is_err());
    assert_eq!(cached_ids(&storage), ["f-alpha", "f-inbox", "f-proj"]);

    // Clean listing in which Alpha is really gone: now the cache drops it.
    mode.store(1, Ordering::SeqCst);
    poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
        .await
        .unwrap();
    assert_eq!(cached_ids(&storage), ["f-inbox", "f-proj"]);
    assert!(matches!(
        rx.try_recv(),
        Ok(CoreEvent::MailFoldersUpdated(_))
    ));
}

#[tokio::test]
async fn test_depth_capped_folder_poll_still_pushes_live_unread_counts() {
    use axum::{
        routing::{get, post},
        Json, Router,
    };

    // An endless chain f-d0 > f-d1 > ... always reports one more child, so the listing stops at
    // the depth cap and comes back partial on every poll.
    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [
                        { "id": "f-d0", "displayName": "Inbox", "childFolderCount": 1, "unreadItemCount": 7, "totalItemCount": 9 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/$batch",
            post(|Json(payload): Json<serde_json::Value>| async move {
                let responses: Vec<serde_json::Value> = payload["requests"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| {
                        let id = r["id"].as_str().unwrap_or_default().to_string();
                        let url = r["url"].as_str().unwrap_or_default().to_string();
                        let parent = url
                            .strip_prefix("/me/mailFolders/")
                            .and_then(|rest| rest.split_once("/childFolders"))
                            .map(|(parent, _)| parent.to_string());
                        match parent.as_deref().and_then(|p| p.strip_prefix("f-d")) {
                            Some(level) => {
                                let next = level.parse::<u32>().unwrap() + 1;
                                serde_json::json!({ "id": id, "status": 200, "body": { "value": [
                                    { "id": format!("f-d{next}"), "displayName": format!("Level {next}"), "parentFolderId": parent, "childFolderCount": 1, "unreadItemCount": next, "totalItemCount": next }
                                ] } })
                            }
                            None => serde_json::json!({ "id": id, "status": 404, "body": {} }),
                        }
                    })
                    .collect();
                Json(serde_json::json!({ "responses": responses }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(format!("http://{addr}/v1.0"));
    let (_, complete) = client.list_mail_folders_complete().await.unwrap();
    assert!(!complete, "the endless chain must hit MAX_FOLDER_DEPTH");

    let storage = Storage::open_in_memory().unwrap();
    // A folder cached below the depth cap must survive (the partial tree never prunes).
    let mut deep = test_folder("f-deep", "Deep", Some("f-d6"), 0);
    deep.unread_item_count = 2;
    let mut stale_inbox = test_folder("f-d0", "Inbox", None, 1);
    stale_inbox.unread_item_count = 1;
    storage.replace_mail_folders(&[stale_inbox, deep]).unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut last_folders = None;
    poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
        .await
        .unwrap();

    assert!(
        last_folders.is_none(),
        "a depth-capped tree must not become the poll baseline"
    );
    let Ok(CoreEvent::MailFoldersUpdated(pushed)) = rx.try_recv() else {
        panic!("a depth-capped poll must still push MailFoldersUpdated to the UI");
    };
    let unread = |id: &str| {
        pushed
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.unread_item_count)
    };
    assert_eq!(
        unread("f-d0"),
        Some(7),
        "live Inbox unread count must reach the UI"
    );
    assert_eq!(
        unread("f-d3"),
        Some(3),
        "newly listed subfolders must reach the UI"
    );
    assert_eq!(
        unread("f-deep"),
        Some(2),
        "cached folders below the cap must not be dropped"
    );
    assert!(storage
        .list_mail_folders()
        .unwrap()
        .iter()
        .any(|f| f.id == "f-deep"));

    // Every partial poll keeps the TUI current.
    poll_mail_folders_quiet(&client, &storage, &tx, &mut last_folders)
        .await
        .unwrap();
    assert!(matches!(
        rx.try_recv(),
        Ok(CoreEvent::MailFoldersUpdated(_))
    ));
}

#[tokio::test]
async fn test_bounded_first_sync_stops_at_budget_resumes_and_never_cuts_incremental() {
    use axum::{
        extract::{Path, Query},
        http::StatusCode,
        response::IntoResponse,
        routing::get,
        Json, Router,
    };
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TOTAL_PAGES: usize = 45;
    const BUDGET: usize = 40;
    let delta_hits = Arc::new(AtomicUsize::new(0));
    let list_hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/v1.0");

    let hits_r = Arc::clone(&delta_hits);
    let base_r = base_url.clone();
    let list_r = Arc::clone(&list_hits);
    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders/{folder}/messages/delta",
            get(move |Path(folder): Path<String>, Query(params): Query<HashMap<String, String>>| {
                let hits = Arc::clone(&hits_r);
                let base = base_r.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let link = |query: &str| format!("{base}/me/mailFolders/{folder}/messages/delta?{query}");
                    if params.contains_key("broken") {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({ "error": { "code": "InternalServerError", "message": "stale link" } })),
                        )
                            .into_response();
                    }
                    // `chain` pages model a long *incremental* round reached from a saved delta link.
                    let (key, page): (&str, usize) = match params.get("chain") {
                        Some(v) => ("chain", v.parse().unwrap_or(1)),
                        None if params.contains_key("$deltatoken") => {
                            return Json(serde_json::json!({ "value": [], "@odata.deltaLink": link("$deltatoken=d2") }))
                                .into_response();
                        }
                        None => ("page", params.get("page").and_then(|v| v.parse().ok()).unwrap_or(1)),
                    };
                    let item = serde_json::json!({
                        "id": format!("{folder}-m-{page:04}"),
                        "parentFolderId": folder,
                        "subject": format!("Mail {page}"),
                        "receivedDateTime": "2026-11-20T05:00:00Z",
                        "isRead": true
                    });
                    if page < TOTAL_PAGES {
                        Json(serde_json::json!({ "value": [item], "@odata.nextLink": link(&format!("{key}={}", page + 1)) }))
                            .into_response()
                    } else {
                        Json(serde_json::json!({ "value": [item], "@odata.deltaLink": link("$deltatoken=d1") }))
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/{folder}/messages",
            get(move |Path(folder): Path<String>| {
                let hits = Arc::clone(&list_r);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({ "value": [{
                        "id": format!("{folder}-newest"),
                        "parentFolderId": folder,
                        "subject": "Newest mail",
                        "receivedDateTime": "2026-11-23T05:00:00Z",
                        "isRead": false
                    }] }))
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_url.clone());
    let new_storage = |folder: &str| {
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_mail_folders(&[test_folder(folder, "Big", None, 0)])
            .unwrap();
        storage
    };
    let delta_link_of = |st: &Storage, scope: &str| {
        st.get_sync_cursor(scope)
            .unwrap()
            .and_then(|c| c.delta_link)
    };
    let take = |counter: &AtomicUsize| counter.swap(0, Ordering::SeqCst);

    // 1. A bounded first sync stops after BUDGET delta pages, saves no delta link, remembers where
    //    it stopped, and fetches the newest messages with one plain listing.
    let storage = new_storage("fld-big");
    let first =
        sync_mail_folder_for_listing_with_budget("fld-big", &client, &storage, 10, 1, BUDGET)
            .await
            .unwrap();
    assert!(!first.complete);
    assert_eq!(take(&delta_hits), BUDGET);
    assert_eq!(take(&list_hits), 1);
    assert!(delta_link_of(&storage, "mail_delta:fld-big").is_none());
    assert!(
        delta_link_of(&storage, "mail_delta_resume:fld-big").is_some_and(|l| l.contains("page=41"))
    );
    assert!(storage
        .get_mail_message("fld-big-m-0040")
        .unwrap()
        .is_some());
    assert!(storage
        .get_mail_message("fld-big-m-0041")
        .unwrap()
        .is_none());
    assert!(storage
        .get_mail_message("fld-big-newest")
        .unwrap()
        .is_some());

    // 2. The next bounded call continues at page 41, reaches the delta link, then makes one
    //    incremental request for whatever changed while the bootstrap was spread over two calls.
    let second =
        sync_mail_folder_for_listing_with_budget("fld-big", &client, &storage, 10, 1, BUDGET)
            .await
            .unwrap();
    assert!(second.complete);
    assert_eq!(take(&delta_hits), TOTAL_PAGES - BUDGET + 1);
    assert_eq!(take(&list_hits), 0);
    assert!(storage
        .get_mail_message("fld-big-m-0045")
        .unwrap()
        .is_some());
    assert!(
        delta_link_of(&storage, "mail_delta:fld-big").is_some_and(|l| l.contains("$deltatoken=d2"))
    );
    assert!(delta_link_of(&storage, "mail_delta_resume:fld-big").is_none());

    // 3. From then on a listing is a single incremental request.
    let third =
        sync_mail_folder_for_listing_with_budget("fld-big", &client, &storage, 10, 1, BUDGET)
            .await
            .unwrap();
    assert!(third.complete);
    assert_eq!(take(&delta_hits), 1);

    // 4. The unbounded sync (sync engine) ignores a saved resume point: it runs the whole round,
    //    saves the delta link and clears the resume point.
    let storage = new_storage("fld-engine");
    let cut =
        sync_mail_folder_for_listing_with_budget("fld-engine", &client, &storage, 10, 1, BUDGET)
            .await
            .unwrap();
    assert!(!cut.complete);
    take(&delta_hits);
    let full =
        sync_mail_folder_delta_with_page_size("fld-engine", &client, &storage, None, false, 1)
            .await
            .unwrap();
    assert!(full.complete);
    assert_eq!(take(&delta_hits), TOTAL_PAGES);
    assert!(delta_link_of(&storage, "mail_delta:fld-engine")
        .is_some_and(|l| l.contains("$deltatoken=d1")));
    assert!(delta_link_of(&storage, "mail_delta_resume:fld-engine").is_none());

    // 5. A bounded call with an existing delta link is never cut, however long the round is.
    let storage = new_storage("fld-inc");
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: "mail_delta:fld-inc".into(),
            delta_link: Some(format!(
                "{base_url}/me/mailFolders/fld-inc/messages/delta?chain=1"
            )),
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
        .unwrap();
    take(&list_hits);
    let incremental =
        sync_mail_folder_for_listing_with_budget("fld-inc", &client, &storage, 10, 1, BUDGET)
            .await
            .unwrap();
    assert!(incremental.complete);
    assert_eq!(take(&delta_hits), TOTAL_PAGES);
    assert_eq!(take(&list_hits), 0);
    assert!(
        delta_link_of(&storage, "mail_delta:fld-inc").is_some_and(|l| l.contains("$deltatoken=d1"))
    );

    // 6. A resume link the server no longer accepts is dropped and the round restarts.
    let storage = new_storage("fld-stale");
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: "mail_delta_resume:fld-stale".into(),
            delta_link: Some(format!(
                "{base_url}/me/mailFolders/fld-stale/messages/delta?broken=1"
            )),
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
        .unwrap();
    let restarted =
        sync_mail_folder_for_listing_with_budget("fld-stale", &client, &storage, 10, 1, BUDGET)
            .await
            .unwrap();
    assert!(!restarted.complete);
    assert_eq!(take(&delta_hits), 1 + BUDGET);
    assert!(storage
        .get_mail_message("fld-stale-m-0001")
        .unwrap()
        .is_some());
    assert!(delta_link_of(&storage, "mail_delta_resume:fld-stale")
        .is_some_and(|l| l.contains("page=41")));
}

#[tokio::test]
async fn test_move_same_id_then_late_source_tombstone_preserves_destination_row_and_fts() {
    use axum::{routing::get, Json, Router};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/v1.0");
    let base_for_router = base_url.clone();

    let app = Router::new().route(
        "/v1.0/me/mailFolders/fld-inbox/messages/delta",
        get(move || {
            let base = base_url.clone();
            async move {
                Json(serde_json::json!({
                    "value": [
                        { "id": "m-same-move", "@removed": { "reason": "deleted" } }
                    ],
                    "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=after-tombstone")
                }))
            }
        }),
    );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_for_router);
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[
            MailFolder {
                id: "fld-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 1,
                total_item_count: 1,
            },
            MailFolder {
                id: "fld-archive".into(),
                display_name: "Archive".into(),
                well_known_name: Some("archive".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 0,
            },
        ])
        .unwrap();

    let orig = MailMessage {
        id: "m-same-move".into(),
        internet_message_id: Some("<same@example.com>".into()),
        conversation_id: Some("conv-same".into()),
        folder_id: Some("fld-inbox".into()),
        subject: "Immutable ID Quarterly Report".into(),
        from: None,
        to_recipients: vec![],
        cc_recipients: vec![],
        bcc_recipients: vec![],
        reply_to: vec![],
        received_at: "2026-11-20T05:00:00Z".into(),
        sent_at: None,
        last_modified_at: Some("2026-11-20T05:00:00Z".into()),
        is_read: false,
        is_draft: false,
        flagged: false,
        importance: "normal".into(),
        inference_classification: None,
        has_attachments: false,
        body_loaded: true,
        preview: "Quarterly report preview".into(),
        body_html: "<p>Quarterly report full body</p>".into(),
        body_plain: "Quarterly report full body".into(),
        attachments: vec![],
        meeting_request: None,
        web_link: None,
        ..Default::default()
    };
    storage
        .upsert_mail_messages(std::slice::from_ref(&orig))
        .unwrap();
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: "mail_delta:fld-inbox".into(),
            delta_link: Some(format!(
                "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=before-move"
            )),
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
        .unwrap();

    // Move m-same-move to fld-archive keeping the EXACT same ID (ImmutableId / in-place move)
    let mut moved = orig.clone();
    moved.folder_id = Some("fld-archive".into());
    moved.body_loaded = false;
    moved.body_html.clear();
    moved.body_plain.clear();
    storage
        .replace_moved_mail_local("m-same-move", &moved)
        .unwrap();

    // Late source-folder delta emits @removed tombstone for m-same-move
    sync_mail_folder_delta("inbox", &client, &storage, None, true)
        .await
        .unwrap();

    let survived = storage
        .get_mail_message("m-same-move")
        .unwrap()
        .expect("late source-folder tombstone must NOT delete same ID now in archive");
    assert_eq!(survived.folder_id.as_deref(), Some("fld-archive"));
    assert!(survived.body_loaded);
    assert_eq!(survived.body_html, "<p>Quarterly report full body</p>");

    let archive_hits = storage
        .search_mail("Quarterly", Some("archive"), 10)
        .unwrap();
    assert_eq!(archive_hits.len(), 1);
    assert_eq!(archive_hits[0].id, "m-same-move");
    let inbox_hits = storage.search_mail("Quarterly", Some("inbox"), 10).unwrap();
    assert!(inbox_hits.is_empty());
}

#[tokio::test]
async fn test_hydrate_refetch_changed_vs_unchanged_body_after_delta() {
    use axum::{extract::Path as AxumPath, routing::get, Json, Router};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let phase_v2 = Arc::new(AtomicBool::new(false));
    let unchanged_gets = Arc::new(AtomicUsize::new(0));
    let older_gets = Arc::new(AtomicUsize::new(0));
    let combined_gets = Arc::new(AtomicUsize::new(0));
    let changed_content_gets = Arc::new(AtomicUsize::new(0));
    let changed_body_only_gets = Arc::new(AtomicUsize::new(0));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/v1.0");
    let base_for_router = base_url.clone();

    let p2_msg = Arc::clone(&phase_v2);
    let u_gets = Arc::clone(&unchanged_gets);
    let o_gets = Arc::clone(&older_gets);
    let cm_gets = Arc::clone(&combined_gets);
    let cc_gets = Arc::clone(&changed_content_gets);
    let cbo_gets = Arc::clone(&changed_body_only_gets);

    let app = Router::new()
        .route(
            "/v1.0/me/messages/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let p2 = p2_msg.load(Ordering::SeqCst);
                let u_gets = Arc::clone(&u_gets);
                let o_gets = Arc::clone(&o_gets);
                let cm_gets = Arc::clone(&cm_gets);
                let cc_gets = Arc::clone(&cc_gets);
                let cbo_gets = Arc::clone(&cbo_gets);
                async move {
                    match id.as_str() {
                        "m-unchanged" => {
                            u_gets.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "id": "m-unchanged",
                                "parentFolderId": "fld-inbox",
                                "subject": "Stable Subject",
                                "receivedDateTime": "2026-11-20T05:00:00Z",
                                "lastModifiedDateTime": "2026-11-20T05:00:00Z",
                                "isRead": true,
                                "bodyPreview": "Stable preview",
                                "body": { "contentType": "html", "content": "<p>Unchanged v1 body</p>" }
                            }))
                        }
                        "m-older" => {
                            o_gets.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "id": "m-older",
                                "parentFolderId": "fld-inbox",
                                "subject": "Newer Cached Subject",
                                "receivedDateTime": "2026-11-20T05:00:30Z",
                                "lastModifiedDateTime": "2026-11-20T05:30:00Z",
                                "isRead": true,
                                "bodyPreview": "Newer preview",
                                "body": { "contentType": "html", "content": "<p>Newer cached body</p>" }
                            }))
                        }
                        "m-combined" => {
                            cm_gets.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "id": "m-combined",
                                "parentFolderId": "fld-inbox",
                                "subject": "Combined Edit Subject",
                                "receivedDateTime": "2026-11-20T05:00:45Z",
                                "lastModifiedDateTime": if p2 { "2026-11-20T06:00:00Z" } else { "2026-11-20T05:00:45Z" },
                                "isRead": !p2,
                                "bodyPreview": "Same leading preview",
                                "body": { "contentType": "html", "content": if p2 { "<p>Combined UPDATED body v2</p>" } else { "<p>Combined old body v1</p>" } }
                            }))
                        }
                        "m-changed-content" => {
                            cc_gets.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "id": "m-changed-content",
                                "parentFolderId": "fld-inbox",
                                "subject": if p2 { "Edited Subject v2" } else { "Edited Subject v1" },
                                "receivedDateTime": "2026-11-20T05:01:00Z",
                                "lastModifiedDateTime": if p2 { "2026-11-20T06:00:00Z" } else { "2026-11-20T05:01:00Z" },
                                "isRead": true,
                                "bodyPreview": if p2 { "Edited preview v2" } else { "Edited preview v1" },
                                "body": { "contentType": "html", "content": if p2 { "<p>Edited body v2</p>" } else { "<p>Edited body v1</p>" } }
                            }))
                        }
                        "m-changed-body-only" => {
                            cbo_gets.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "id": "m-changed-body-only",
                                "parentFolderId": "fld-inbox",
                                "subject": "Draft With Body Edit",
                                "receivedDateTime": "2026-11-20T05:02:00Z",
                                "lastModifiedDateTime": if p2 { "2026-11-20T06:00:00Z" } else { "2026-11-20T05:02:00Z" },
                                "isRead": true,
                                "bodyPreview": "Same leading preview",
                                "body": { "contentType": "html", "content": if p2 { "<p>Same leading preview + UPDATED tail v2</p>" } else { "<p>Same leading preview + old tail v1</p>" } }
                            }))
                        }
                        _ => Json(serde_json::json!({})),
                    }
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/fld-inbox/messages/delta",
            get(move || {
                let base = base_url.clone();
                async move {
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "m-unchanged",
                                "parentFolderId": "fld-inbox",
                                "subject": "Stable Subject",
                                "receivedDateTime": "2026-11-20T05:00:00Z",
                                "lastModifiedDateTime": "2026-11-20T05:00:00Z",
                                "isRead": true,
                                "bodyPreview": "Stable preview"
                            },
                            {
                                "id": "m-older",
                                "parentFolderId": "fld-inbox",
                                "subject": "Stale Older Subject",
                                "receivedDateTime": "2026-11-20T05:00:30Z",
                                "lastModifiedDateTime": "2026-11-20T04:00:00Z",
                                "isRead": false,
                                "bodyPreview": "Stale preview"
                            },
                            {
                                "id": "m-combined",
                                "parentFolderId": "fld-inbox",
                                "subject": "Combined Edit Subject",
                                "receivedDateTime": "2026-11-20T05:00:45Z",
                                "lastModifiedDateTime": "2026-11-20T06:00:00Z",
                                "isRead": false,
                                "bodyPreview": "Same leading preview"
                            },
                            {
                                "id": "m-changed-content",
                                "parentFolderId": "fld-inbox",
                                "subject": "Edited Subject v2",
                                "receivedDateTime": "2026-11-20T05:01:00Z",
                                "lastModifiedDateTime": "2026-11-20T06:00:00Z",
                                "isRead": true,
                                "bodyPreview": "Edited preview v2"
                            },
                            {
                                "id": "m-changed-body-only",
                                "parentFolderId": "fld-inbox",
                                "subject": "Draft With Body Edit",
                                "receivedDateTime": "2026-11-20T05:02:00Z",
                                "lastModifiedDateTime": "2026-11-20T06:00:00Z",
                                "isRead": true,
                                "bodyPreview": "Same leading preview"
                            }
                        ],
                        "@odata.deltaLink": format!("{base}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d2")
                    }))
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_for_router);
    let storage = Storage::open_in_memory().unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();

    storage
        .upsert_mail_folders(&[MailFolder {
            id: "fld-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 1,
            total_item_count: 5,
        }])
        .unwrap();
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: "mail_delta:fld-inbox".into(),
            delta_link: Some(format!(
                "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
            )),
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
        .unwrap();

    let all_ids = [
        "m-unchanged",
        "m-older",
        "m-combined",
        "m-changed-content",
        "m-changed-body-only",
    ];

    // Initial hydration of all 5 messages (1 GET each)
    for id in all_ids {
        hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
            .await
            .unwrap();
    }
    assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
    assert_eq!(older_gets.load(Ordering::SeqCst), 1);
    assert_eq!(combined_gets.load(Ordering::SeqCst), 1);
    assert_eq!(changed_content_gets.load(Ordering::SeqCst), 1);
    assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 1);

    // Second non-forced hydration before any changes must be 0 GETs for all 5
    for id in all_ids {
        hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
            .await
            .unwrap();
    }
    assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
    assert_eq!(older_gets.load(Ordering::SeqCst), 1);
    assert_eq!(combined_gets.load(Ordering::SeqCst), 1);
    assert_eq!(changed_content_gets.load(Ordering::SeqCst), 1);
    assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 1);

    // Drain initial events, advance server to v2, and run incremental header delta
    while event_rx.try_recv().is_ok() {}
    phase_v2.store(true, Ordering::SeqCst);
    sync_mail_folder_delta("inbox", &client, &storage, None, true)
        .await
        .unwrap();

    assert!(
        storage
            .get_mail_message("m-unchanged")
            .unwrap()
            .unwrap()
            .body_loaded
    );
    assert!(
        storage
            .get_mail_message("m-older")
            .unwrap()
            .unwrap()
            .body_loaded
    );
    assert!(
        !storage
            .get_mail_message("m-combined")
            .unwrap()
            .unwrap()
            .body_loaded
    );
    assert!(
        !storage
            .get_mail_message("m-changed-content")
            .unwrap()
            .unwrap()
            .body_loaded
    );
    assert!(
        !storage
            .get_mail_message("m-changed-body-only")
            .unwrap()
            .unwrap()
            .body_loaded
    );

    // Non-forced hydration after delta:
    // - m-unchanged & m-older must NOT refetch (still 1 GET)
    // - m-combined, m-changed-content, m-changed-body-only MUST refetch (2 GETs each)
    for id in all_ids {
        hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
            .await
            .unwrap();
    }
    assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
    assert_eq!(older_gets.load(Ordering::SeqCst), 1);
    assert_eq!(
        combined_gets.load(Ordering::SeqCst),
        2,
        "combined metadata+body edit with newer lastModifiedDateTime must trigger refetch"
    );
    assert_eq!(changed_content_gets.load(Ordering::SeqCst), 2);
    assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 2);

    let u = storage.get_mail_message("m-unchanged").unwrap().unwrap();
    assert!(u.is_read && u.body_loaded && u.body_html == "<p>Unchanged v1 body</p>");
    let o = storage.get_mail_message("m-older").unwrap().unwrap();
    assert!(o.is_read && o.body_loaded && o.body_html == "<p>Newer cached body</p>");
    let cm = storage.get_mail_message("m-combined").unwrap().unwrap();
    assert!(!cm.is_read && cm.body_loaded && cm.body_html == "<p>Combined UPDATED body v2</p>");
    let cc = storage
        .get_mail_message("m-changed-content")
        .unwrap()
        .unwrap();
    assert!(cc.body_loaded && cc.body_html == "<p>Edited body v2</p>");
    let cbo = storage
        .get_mail_message("m-changed-body-only")
        .unwrap()
        .unwrap();
    assert!(cbo.body_loaded && cbo.body_html == "<p>Same leading preview + UPDATED tail v2</p>");

    let mut hydrated_event_ids = Vec::new();
    while let Ok(ev) = event_rx.try_recv() {
        if let CoreEvent::MailMessageHydrated(m) = ev {
            hydrated_event_ids.push(m.id);
        }
    }
    assert_eq!(
        hydrated_event_ids,
        vec![
            "m-combined".to_string(),
            "m-changed-content".to_string(),
            "m-changed-body-only".to_string()
        ]
    );

    // Re-delivering the exact same delta must NOT invalidate or trigger any additional GETs.
    sync_mail_folder_delta("inbox", &client, &storage, None, true)
        .await
        .unwrap();
    for id in all_ids {
        hydrate_message_if_needed(id, false, &client, &storage, &event_tx)
            .await
            .unwrap();
    }
    assert_eq!(unchanged_gets.load(Ordering::SeqCst), 1);
    assert_eq!(older_gets.load(Ordering::SeqCst), 1);
    assert_eq!(combined_gets.load(Ordering::SeqCst), 2);
    assert_eq!(changed_content_gets.load(Ordering::SeqCst), 2);
    assert_eq!(changed_body_only_gets.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_deduper_coalesces_overlapping_folder_and_calendar_syncs() {
    use axum::{routing::get, Json, Router};
    use std::sync::atomic::AtomicUsize;

    let folder_hits = Arc::new(AtomicUsize::new(0));
    let cal_hits = Arc::new(AtomicUsize::new(0));
    let fh = Arc::clone(&folder_hits);
    let ch = Arc::clone(&cal_hits);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/v1.0");
    let base_for_router = base_url.clone();
    let b1 = base_url.clone();
    let b2 = base_url.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders/fld-inbox/messages/delta",
            get(move || {
                let fh = Arc::clone(&fh);
                let b = b1.clone();
                async move {
                    fh.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    Json(serde_json::json!({
                        "value": [],
                        "@odata.deltaLink": format!("{b}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d2")
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/calendarView/delta",
            get(move || {
                let ch = Arc::clone(&ch);
                let b = b2.clone();
                async move {
                    ch.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    Json(serde_json::json!({
                        "value": [],
                        "@odata.deltaLink": format!("{b}/me/calendarView/delta?$deltatoken=c2")
                    }))
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_for_router);
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[MailFolder {
            id: "fld-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        }])
        .unwrap();
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: "mail_delta:fld-inbox".into(),
            delta_link: Some(format!(
                "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1"
            )),
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
        .unwrap();

    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let cfg = AppConfig {
        active_poll_ms: 5_000,
        mail_poll_ms: 15_000,
        calendar_poll_ms: 60_000,
        ..AppConfig::default()
    };
    let ctrl = spawn_sync_engine(cfg, client, storage, event_tx);

    // Overlapping set_focus + SyncFolder + duplicate SyncFolder must run only 1 delta
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Mail,
        active_folder_id: Some("fld-inbox".into()),
        active_message_id: None,
        active_todo_list_id: None,
    });
    ctrl.request(SyncCommand::SyncFolder {
        folder_id: "fld-inbox".into(),
    });
    ctrl.request(SyncCommand::SyncFolder {
        folder_id: "inbox".into(),
    });

    // Overlapping SyncCalendar bursts must run only 1 calendarView/delta
    ctrl.request(SyncCommand::SyncCalendar);
    ctrl.request(SyncCommand::SyncCalendar);

    tokio::time::sleep(Duration::from_millis(220)).await;
    assert_eq!(folder_hits.load(Ordering::SeqCst), 1);
    assert_eq!(cal_hits.load(Ordering::SeqCst), 1);
    ctrl.request(SyncCommand::Shutdown);
}

#[tokio::test]
async fn test_lane2_skips_inbox_delta_when_inbox_is_active_mail_folder() {
    use axum::{routing::get, Json, Router};
    use std::sync::atomic::AtomicUsize;

    let folders_hits = Arc::new(AtomicUsize::new(0));
    let inbox_delta_hits = Arc::new(AtomicUsize::new(0));
    let fh = Arc::clone(&folders_hits);
    let idh = Arc::clone(&inbox_delta_hits);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/v1.0");
    let base_for_router = base_url.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(move || {
                let fh = Arc::clone(&fh);
                async move {
                    fh.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "value": [{
                            "id": "fld-inbox",
                            "displayName": "Inbox",
                            "wellKnownName": "inbox",
                            "childFolderCount": 0,
                            "unreadItemCount": 0,
                            "totalItemCount": 0
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/fld-inbox/messages/delta",
            get(move || {
                let idh = Arc::clone(&idh);
                let b = base_url.clone();
                async move {
                    idh.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "value": [],
                        "@odata.deltaLink": format!("{b}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1")
                    }))
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_for_router);
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[MailFolder {
            id: "fld-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        }])
        .unwrap();
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let shared = SyncSharedState::new();
    let mut mail_backoff = ErrorBackoffState::new(15_000);
    let slow_backoff = ErrorBackoffState::new(60_000);
    let mut last_folders = None;

    assert!(is_inbox_folder_active(Some("fld-inbox"), &storage).await);
    assert!(is_inbox_folder_active(Some("inbox"), &storage).await);
    assert!(!is_inbox_folder_active(Some("fld-sent"), &storage).await);
    assert!(!is_inbox_folder_active(None, &storage).await);

    // When Inbox is active, Lane 2 polls folders only (0 duplicate Inbox delta calls).
    poll_mail_lane2_quiet_with_dedup(
        &client,
        &storage,
        &event_tx,
        &shared,
        &mut mail_backoff,
        &slow_backoff,
        &mut last_folders,
        false,
        None,
    )
    .await;
    assert_eq!(folders_hits.load(Ordering::SeqCst), 1);
    assert_eq!(inbox_delta_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_visible_view_retains_full_cadence_past_2m_and_10m_idle_while_background_throttles() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use std::sync::atomic::AtomicUsize;

    let inbox_hits = Arc::new(AtomicUsize::new(0));
    let folders_hits = Arc::new(AtomicUsize::new(0));
    let cal_hits = Arc::new(AtomicUsize::new(0));
    let todo_hits = Arc::new(AtomicUsize::new(0));
    let inbox_status = Arc::new(AtomicUsize::new(200));
    let cal_status = Arc::new(AtomicUsize::new(200));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/v1.0");
    let base_for_router = base_url.clone();

    let ih = Arc::clone(&inbox_hits);
    let fh = Arc::clone(&folders_hits);
    let ch = Arc::clone(&cal_hits);
    let th = Arc::clone(&todo_hits);
    let is_code = Arc::clone(&inbox_status);
    let cs_code = Arc::clone(&cal_status);
    let b1 = base_url.clone();
    let b2 = base_url.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(move || {
                let fh = Arc::clone(&fh);
                async move {
                    fh.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "value": [{
                            "id": "fld-inbox",
                            "displayName": "Inbox",
                            "wellKnownName": "inbox",
                            "childFolderCount": 0,
                            "unreadItemCount": 0,
                            "totalItemCount": 0
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/fld-inbox/messages/delta",
            get(move || {
                let ih = Arc::clone(&ih);
                let code = is_code.load(Ordering::SeqCst);
                let b = b1.clone();
                async move {
                    ih.fetch_add(1, Ordering::SeqCst);
                    if code == 503 {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({ "error": { "code": "ServiceUnavailable", "message": "busy" } })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "value": [],
                                "@odata.deltaLink": format!("{b}/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d1")
                            })),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1.0/me/calendarView/delta",
            get(move || {
                let ch = Arc::clone(&ch);
                let code = cs_code.load(Ordering::SeqCst);
                let b = b2.clone();
                async move {
                    ch.fetch_add(1, Ordering::SeqCst);
                    if code == 401 {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({ "error": { "code": "InvalidAuthenticationToken", "message": "Token expired" } })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "value": [],
                                "@odata.deltaLink": format!("{b}/me/calendarView/delta?$deltatoken=c1")
                            })),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1.0/me/todo/lists",
            get(move || {
                let th = Arc::clone(&th);
                async move {
                    th.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "value": [{
                            "id": "todo-1",
                            "displayName": "Tasks",
                            "wellknownListName": "defaultList",
                            "isOwner": true,
                            "isShared": false
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/todo/lists/todo-1/tasks",
            get(|| async { Json(serde_json::json!({ "value": [] })) }),
        )
        .route(
            "/v1.0/me/contacts",
            get(|| async { Json(serde_json::json!({ "value": [] })) }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = mock_client(base_for_router);
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[MailFolder {
            id: "fld-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        }])
        .unwrap();
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: "mail_delta:fld-inbox".into(),
            delta_link: Some(format!(
                "http://{addr}/v1.0/me/mailFolders/fld-inbox/messages/delta?$deltatoken=d0"
            )),
            history_next_link: None,
            last_synced_at: chrono::Utc::now().to_rfc3339(),
        })
        .unwrap();

    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let cfg = AppConfig {
        active_poll_ms: 250,
        mail_poll_ms: 500,
        calendar_poll_ms: 1_000,
        ..AppConfig::default()
    };
    let ctrl = spawn_sync_engine(cfg, client, storage, event_tx);

    // 1. Visible Mail at >2 min (180 s) and >10 min (720 s) idle retains full 250 ms cadence
    //    while background mail_tick (folders) and slow_tick (calendar) are throttled.
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Mail,
        active_folder_id: Some("fld-inbox".into()),
        active_message_id: None,
        active_todo_list_id: None,
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    ctrl.set_idle_for_test(Duration::from_secs(180));
    inbox_hits.store(0, Ordering::SeqCst);
    folders_hits.store(0, Ordering::SeqCst);
    cal_hits.store(0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(850)).await;
    assert!(
        inbox_hits.load(Ordering::SeqCst) >= 2,
        "visible Mail must stay on active cadence past 2 min idle, got {}",
        inbox_hits.load(Ordering::SeqCst)
    );
    assert_eq!(
        folders_hits.load(Ordering::SeqCst),
        0,
        "background mail_tick must throttle at >2m idle"
    );
    assert_eq!(
        cal_hits.load(Ordering::SeqCst),
        0,
        "background slow_tick must throttle at >2m idle"
    );

    ctrl.set_idle_for_test(Duration::from_secs(720));
    inbox_hits.store(0, Ordering::SeqCst);
    folders_hits.store(0, Ordering::SeqCst);
    cal_hits.store(0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(850)).await;
    assert!(
        inbox_hits.load(Ordering::SeqCst) >= 2,
        "visible Mail must stay on active cadence past 10 min idle, got {}",
        inbox_hits.load(Ordering::SeqCst)
    );
    assert_eq!(
        folders_hits.load(Ordering::SeqCst),
        0,
        "background mail_tick must throttle at >10m idle"
    );
    assert_eq!(
        cal_hits.load(Ordering::SeqCst),
        0,
        "background slow_tick must throttle at >10m idle"
    );

    // 2. Visible Calendar at >10 min (720 s) idle retains full active_slow_ms (1000 ms) cadence
    //    while non-visible Mail & Tasks stay throttled.
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Calendar,
        active_folder_id: Some("fld-inbox".into()),
        active_message_id: None,
        active_todo_list_id: Some("todo-1".into()),
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    ctrl.set_idle_for_test(Duration::from_secs(720));
    inbox_hits.store(0, Ordering::SeqCst);
    cal_hits.store(0, Ordering::SeqCst);
    todo_hits.store(0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(2_350)).await;
    assert!(
        cal_hits.load(Ordering::SeqCst) >= 2,
        "visible Calendar must stay on active cadence past 10 min idle, got {}",
        cal_hits.load(Ordering::SeqCst)
    );
    assert_eq!(
        inbox_hits.load(Ordering::SeqCst),
        0,
        "non-visible Mail must stay throttled at >10m idle"
    );
    assert_eq!(
        todo_hits.load(Ordering::SeqCst),
        0,
        "non-visible Tasks must stay throttled at >10m idle"
    );

    // 3. Visible Tasks at >10 min (720 s) idle retains full active_slow_ms (1000 ms) cadence.
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Tasks,
        active_folder_id: Some("fld-inbox".into()),
        active_message_id: None,
        active_todo_list_id: Some("todo-1".into()),
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    ctrl.set_idle_for_test(Duration::from_secs(720));
    cal_hits.store(0, Ordering::SeqCst);
    todo_hits.store(0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(2_350)).await;
    assert!(
        todo_hits.load(Ordering::SeqCst) >= 2,
        "visible Tasks must stay on active cadence past 10 min idle, got {}",
        todo_hits.load(Ordering::SeqCst)
    );
    assert_eq!(
        cal_hits.load(Ordering::SeqCst),
        0,
        "non-visible Calendar must stay throttled at >10m idle"
    );

    // 4. Detached / headless FocusTarget::default() at >10 min idle performs 0 active polls.
    ctrl.set_focus(FocusTarget::default());
    tokio::time::sleep(Duration::from_millis(60)).await;
    ctrl.set_idle_for_test(Duration::from_secs(720));
    inbox_hits.store(0, Ordering::SeqCst);
    folders_hits.store(0, Ordering::SeqCst);
    cal_hits.store(0, Ordering::SeqCst);
    todo_hits.store(0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1_250)).await;
    assert_eq!(inbox_hits.load(Ordering::SeqCst), 0);
    assert_eq!(folders_hits.load(Ordering::SeqCst), 0);
    assert_eq!(cal_hits.load(Ordering::SeqCst), 0);
    assert_eq!(todo_hits.load(Ordering::SeqCst), 0);

    // 5. Transient 503 error backoff & 401 auth pause remain intact on visible views.
    inbox_status.store(503, Ordering::SeqCst);
    inbox_hits.store(0, Ordering::SeqCst);
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Mail,
        active_folder_id: Some("fld-inbox".into()),
        active_message_id: None,
        active_todo_list_id: None,
    });
    tokio::time::sleep(Duration::from_millis(550)).await;
    let err_hits = inbox_hits.load(Ordering::SeqCst);
    assert!(
        err_hits <= 2,
        "503 error backoff must suppress rapid visible Mail retries, got {err_hits}"
    );

    cal_status.store(401, Ordering::SeqCst);
    cal_hits.store(0, Ordering::SeqCst);
    ctrl.set_focus(FocusTarget {
        active_view: ActiveView::Calendar,
        active_folder_id: None,
        active_message_id: None,
        active_todo_list_id: None,
    });
    ctrl.request(SyncCommand::SyncCalendar);
    tokio::time::sleep(Duration::from_millis(1_350)).await;
    assert_eq!(
        cal_hits.load(Ordering::SeqCst),
        1,
        "401 auth pause must suppress subsequent visible Calendar ticks"
    );

    ctrl.request(SyncCommand::Shutdown);
}

#[tokio::test]
async fn test_todo_poll_preserves_sqlite_sort_order_and_calendar_poll_preserves_future_events() {
    use axum::{http::StatusCode, routing::get, Json, Router};

    let now = chrono::Utc::now();
    let in_window_start = (now + chrono::Duration::days(2)).to_rfc3339();
    let in_window_end = (now + chrono::Duration::days(2) + chrono::Duration::hours(1)).to_rfc3339();
    let future_start = (now + chrono::Duration::days(45)).to_rfc3339();
    let future_end = (now + chrono::Duration::days(45) + chrono::Duration::hours(1)).to_rfc3339();

    let in_window_start_c = in_window_start.clone();
    let in_window_end_c = in_window_end.clone();

    let router = Router::new()
        .route(
            "/v1.0/me/todo/lists",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [
                            { "id": "list-1", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/todo/lists/list-1/tasks",
            get(|| async {
                // Intentionally unsorted Graph order: completed first, then normal, then due earlier!
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [
                            { "id": "t-done", "title": "Completed task", "status": "completed", "importance": "high" },
                            { "id": "t-nodue", "title": "No due date", "status": "notStarted", "importance": "normal" },
                            { "id": "t-due-soon", "title": "Due tomorrow", "status": "notStarted", "importance": "normal", "dueDateTime": { "dateTime": "2026-11-26T00:00:00", "timeZone": "UTC" } }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/calendarView/delta",
            get(move || {
                let s = in_window_start_c.clone();
                let e = in_window_end_c.clone();
                async move {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/me/calendarView/delta?$deltatoken=tok1",
                            "value": [
                                {
                                    "id": "ev-near",
                                    "subject": "Near Meeting",
                                    "start": { "dateTime": s, "timeZone": "UTC" },
                                    "end": { "dateTime": e, "timeZone": "UTC" }
                                }
                            ]
                        })),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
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
        user_id: Some("u".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
    let graph = GraphClient::new(cfg, auth).unwrap();
    let storage = Storage::open_in_memory().unwrap();

    // Pre-seed a locally created event 45 days in the future (> 30d window!)
    storage
        .upsert_calendar_events(&[crate::models::CalendarEvent {
            id: "ev-far-45d".into(),
            subject: "Far Future Conference".into(),
            start_iso: future_start,
            end_iso: future_end,
            time_zone: "UTC".into(),
            ..Default::default()
        }])
        .unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let shared = SyncSharedState::new();
    let mut backoff = ErrorBackoffState::new(1000);
    let mut breakers = CapabilityCircuitBreakers::default();

    poll_todo_quiet(
        Some("list-1"),
        &graph,
        &storage,
        &tx,
        &shared,
        &mut backoff,
        &mut breakers,
        "fp",
    )
    .await;

    let mut todo_order = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let CoreEvent::TodoTasksUpdated { tasks, .. } = ev {
            todo_order = tasks.into_iter().map(|t| t.id).collect();
        }
    }
    assert_eq!(
        todo_order,
        vec!["t-due-soon", "t-nodue", "t-done"],
        "poll_todo_quiet must emit SQLite sorted order instead of raw unsorted Graph order"
    );

    poll_calendar_quiet(
        &graph,
        &storage,
        &tx,
        &shared,
        &mut backoff,
        &mut breakers,
        "fp",
    )
    .await;

    let mut cal_ids = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let CoreEvent::CalendarEventsUpdated(events) = ev {
            cal_ids = events.into_iter().map(|e| e.id).collect();
        }
    }
    assert!(
        cal_ids.contains(&"ev-near".to_string()) && cal_ids.contains(&"ev-far-45d".to_string()),
        "calendar poll must preserve locally stored >30d future events, got {cal_ids:?}"
    );
}

#[tokio::test]
async fn test_refresh_all_keeps_busy_true_until_active_folder_and_todo_complete() {
    use axum::{http::StatusCode, routing::get, Json, Router};

    let router = Router::new()
        .route(
            "/v1.0/me",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({ "id": "u1", "displayName": "User", "mail": "u@example.com" })),
                )
            }),
        )
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [
                            { "id": "f-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "unreadItemCount": 0, "totalItemCount": 0 },
                            { "id": "f-sent", "displayName": "Sent", "wellKnownName": "sentitems", "unreadItemCount": 0, "totalItemCount": 1 }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-inbox/messages/delta",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({ "@odata.deltaLink": "d1", "value": [] })),
                )
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-sent/messages/delta",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "@odata.deltaLink": "d2",
                        "value": [
                            {
                                "id": "m-sent-1",
                                "parentFolderId": "f-sent",
                                "subject": "Sent item",
                                "receivedDateTime": "2026-11-25T08:00:00Z",
                                "isRead": true
                            }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-sent/messages",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({ "value": [] })),
                )
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-inbox/messages",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({ "value": [] })),
                )
            }),
        )
        .route(
            "/v1.0/me/calendarView/delta",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({ "@odata.deltaLink": "dc1", "value": [] })),
                )
            }),
        )
        .route(
            "/v1.0/me/contacts",
            get(|| async {
                (StatusCode::OK, Json(serde_json::json!({ "value": [] })))
            }),
        )
        .route(
            "/v1.0/me/todo/lists",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [
                            { "id": "l-def", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false },
                            { "id": "l-work", "displayName": "Work", "isOwner": true, "isShared": false }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/todo/lists/l-def/tasks",
            get(|| async { (StatusCode::OK, Json(serde_json::json!({ "value": [] }))) }),
        )
        .route(
            "/v1.0/me/todo/lists/l-work/tasks",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [{ "id": "tw-1", "title": "Work task", "status": "notStarted", "importance": "normal" }]
                    })),
                )
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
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
        user_id: Some("u".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
    let graph = GraphClient::new(cfg, auth).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let shared = SyncSharedState::new();
    let mut mail_backoff = ErrorBackoffState::new(1000);
    let mut slow_backoff = ErrorBackoffState::new(1000);
    let mut breakers = CapabilityCircuitBreakers::default();
    let mut last_folders = None;

    let focus = FocusTarget {
        active_view: ActiveView::Mail,
        active_folder_id: Some("f-sent".into()),
        active_message_id: None,
        active_todo_list_id: Some("l-work".into()),
    };
    run_refresh_all_and_emit(
        &focus,
        &graph,
        &storage,
        &tx,
        &shared,
        &mut mail_backoff,
        &mut slow_backoff,
        &mut breakers,
        &mut last_folders,
    )
    .await;

    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    let sent_pos = events
        .iter()
        .position(|e| matches!(e, CoreEvent::MailMessagesUpdated { folder_id, .. } if folder_id == "f-sent"))
        .expect("active Sent folder synced");
    let work_todo_pos = events
        .iter()
        .position(
            |e| matches!(e, CoreEvent::TodoTasksUpdated { list_id, .. } if list_id == "l-work"),
        )
        .expect("active Work todo list synced");
    let busy_false_positions: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            matches!(e, CoreEvent::SyncStateChanged { busy: false, .. }).then_some(i)
        })
        .collect();
    assert_eq!(busy_false_positions.len(), 1);
    assert!(
        busy_false_positions[0] > sent_pos && busy_false_positions[0] > work_todo_pos,
        "SyncStateChanged(busy=false) must only fire after active folder & active todo list finish"
    );
}

#[tokio::test]
async fn test_bootstrap_outlook_with_profile_overlaps_wave2_and_returns_profile() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let me_hits = Arc::new(AtomicUsize::new(0));
    let me_hits_srv = Arc::clone(&me_hits);
    let wave2_barrier = Arc::new(tokio::sync::Barrier::new(3));
    let b_inbox = Arc::clone(&wave2_barrier);
    let b_sent = Arc::clone(&wave2_barrier);
    let b_tasks = Arc::clone(&wave2_barrier);

    let router = Router::new()
        .route(
            "/v1.0/me",
            get(move || {
                let hits = Arc::clone(&me_hits_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "id": "u-boot",
                            "displayName": "Boot User",
                            "mail": "boot@example.com"
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [
                            { "id": "f-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "childFolderCount": 0 },
                            { "id": "f-sent", "displayName": "Sent Items", "wellKnownName": "sentitems", "childFolderCount": 0 },
                            { "id": "f-d", "displayName": "Drafts", "wellKnownName": "drafts", "childFolderCount": 0 },
                            { "id": "f-a", "displayName": "Archive", "wellKnownName": "archive", "childFolderCount": 0 },
                            { "id": "f-del", "displayName": "Deleted", "wellKnownName": "deleteditems", "childFolderCount": 0 },
                            { "id": "f-j", "displayName": "Junk", "wellKnownName": "junkemail", "childFolderCount": 0 }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-inbox/messages/delta",
            get(move || {
                let b = Arc::clone(&b_inbox);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "@odata.deltaLink": "d-in", "value": [] })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-sent/messages/delta",
            get(move || {
                let b = Arc::clone(&b_sent);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "@odata.deltaLink": "d-sent", "value": [] })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/calendarView",
            get(|| async { (StatusCode::OK, Json(serde_json::json!({ "value": [] }))) }),
        )
        .route(
            "/v1.0/me/contacts",
            get(|| async { (StatusCode::OK, Json(serde_json::json!({ "value": [] }))) }),
        )
        .route(
            "/v1.0/me/todo/lists",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [{ "id": "l-def", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false }]
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/todo/lists/l-def/tasks",
            get(move || {
                let b = Arc::clone(&b_tasks);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [{ "id": "t-1", "title": "Wave 2 task", "status": "notStarted", "importance": "normal" }]
                        })),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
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
        user_id: Some("u".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
    let graph = GraphClient::new(cfg, auth).unwrap();
    let storage = Storage::open_in_memory().unwrap();

    let (res, profile) = tokio::time::timeout(
        Duration::from_secs(3),
        bootstrap_outlook_with_profile(&graph, &storage),
    )
    .await
    .expect("Wave 2 inbox, sentitems, and todo tasks must overlap concurrently");
    res.unwrap();
    assert_eq!(profile.as_ref().map(|p| p.id.as_str()), Some("u-boot"));
    assert_eq!(me_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        storage.list_todo_tasks(Some("l-def"), true).unwrap().len(),
        1
    );
}

#[tokio::test]
async fn test_refresh_all_overlaps_domains_and_deduplicates_todo_lists() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let barrier = Arc::new(tokio::sync::Barrier::new(6));
    let b_me = Arc::clone(&barrier);
    let b_folders = Arc::clone(&barrier);
    let b_msg = Arc::clone(&barrier);
    let b_cal = Arc::clone(&barrier);
    let b_todo = Arc::clone(&barrier);
    let b_contacts = Arc::clone(&barrier);
    let todo_list_hits = Arc::new(AtomicUsize::new(0));
    let todo_list_hits_srv = Arc::clone(&todo_list_hits);

    let router = Router::new()
        .route(
            "/v1.0/me",
            get(move || {
                let b = Arc::clone(&b_me);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "id": "u1", "displayName": "U" })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders",
            get(move || {
                let b = Arc::clone(&b_folders);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [
                                { "id": "f-inbox", "displayName": "Inbox", "wellKnownName": "inbox", "childFolderCount": 0 },
                                { "id": "f-sent", "displayName": "Sent", "wellKnownName": "sentitems", "childFolderCount": 0 },
                                { "id": "f-d", "displayName": "Drafts", "wellKnownName": "drafts", "childFolderCount": 0 },
                                { "id": "f-a", "displayName": "Archive", "wellKnownName": "archive", "childFolderCount": 0 },
                                { "id": "f-del", "displayName": "Deleted", "wellKnownName": "deleteditems", "childFolderCount": 0 },
                                { "id": "f-j", "displayName": "Junk", "wellKnownName": "junkemail", "childFolderCount": 0 }
                            ]
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-inbox/messages/delta",
            get(|| async {
                (StatusCode::OK, Json(serde_json::json!({ "@odata.deltaLink": "d1", "value": [] })))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-sent/messages/delta",
            get(|| async {
                (StatusCode::OK, Json(serde_json::json!({ "@odata.deltaLink": "d2", "value": [] })))
            }),
        )
        .route(
            "/v1.0/me/messages/m-active",
            get(move || {
                let b = Arc::clone(&b_msg);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "id": "m-active",
                            "parentFolderId": "f-sent",
                            "subject": "Active",
                            "receivedDateTime": "2026-11-25T10:00:00Z",
                            "body": { "contentType": "text", "content": "Body" }
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/calendarView/delta",
            get(move || {
                let b = Arc::clone(&b_cal);
                async move {
                    b.wait().await;
                    (StatusCode::OK, Json(serde_json::json!({ "@odata.deltaLink": "dc1", "value": [] })))
                }
            }),
        )
        .route(
            "/v1.0/me/contacts",
            get(move || {
                let b = Arc::clone(&b_contacts);
                async move {
                    b.wait().await;
                    (StatusCode::OK, Json(serde_json::json!({ "value": [] })))
                }
            }),
        )
        .route(
            "/v1.0/me/todo/lists",
            get(move || {
                let b = Arc::clone(&b_todo);
                let hits = Arc::clone(&todo_list_hits_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "value": [
                                { "id": "l-def", "displayName": "Tasks", "wellknownListName": "defaultList", "isOwner": true, "isShared": false },
                                { "id": "l-work", "displayName": "Work", "isOwner": true, "isShared": false }
                            ]
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/todo/lists/l-work/tasks",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "value": [{ "id": "tw-1", "title": "Work task", "status": "notStarted", "importance": "normal" }]
                    })),
                )
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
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
        user_id: Some("u".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
    let graph = GraphClient::new(cfg, auth).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let shared = SyncSharedState::new();
    let mut mail_backoff = ErrorBackoffState::new(1000);
    let mut slow_backoff = ErrorBackoffState::new(1000);
    let mut breakers = CapabilityCircuitBreakers::default();
    let mut last_folders = None;
    let focus = FocusTarget {
        active_view: ActiveView::Mail,
        active_folder_id: Some("f-sent".into()),
        active_message_id: Some("m-active".into()),
        active_todo_list_id: Some("l-work".into()),
    };

    tokio::time::timeout(
        Duration::from_secs(3),
        run_refresh_all_and_emit(
            &focus,
            &graph,
            &storage,
            &tx,
            &shared,
            &mut mail_backoff,
            &mut slow_backoff,
            &mut breakers,
            &mut last_folders,
        ),
    )
    .await
    .expect(
        "RefreshAll must overlap profile, mail, active hydration, calendar, todo, and contacts",
    );

    assert_eq!(
        todo_list_hits.load(Ordering::SeqCst),
        1,
        "RefreshAll must fetch /me/todo/lists only once when active_todo_list_id is set"
    );
}

#[tokio::test]
async fn test_lane1_hydrate_message_not_blocked_by_inflight_folder_sync() {
    use axum::{http::StatusCode, routing::get, Json, Router};

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let b_folder = Arc::clone(&barrier);
    let b_msg = Arc::clone(&barrier);

    let router = Router::new()
        .route(
            "/v1.0/me/mailFolders/f-slow/messages/delta",
            get(move || {
                let b = Arc::clone(&b_folder);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "@odata.deltaLink": "d-slow", "value": [] })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/messages/m-fast",
            get(move || {
                let b = Arc::clone(&b_msg);
                async move {
                    b.wait().await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "id": "m-fast",
                            "parentFolderId": "f-slow",
                            "subject": "Fast Hydrate",
                            "receivedDateTime": "2026-11-25T10:00:00Z",
                            "body": { "contentType": "text", "content": "Fast body" }
                        })),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        active_poll_ms: 60_000,
        mail_poll_ms: 60_000,
        calendar_poll_ms: 60_000,
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: 9_999_999_999,
        client_id: "c".into(),
        tenant_id: "t".into(),
        user_id: Some("u".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
    let graph = GraphClient::new(cfg.clone(), auth).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_mail_folders(&[MailFolder {
            id: "f-slow".into(),
            display_name: "Slow".into(),
            well_known_name: None,
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        }])
        .unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let ctrl = spawn_sync_engine(cfg, graph, storage, tx);
    ctrl.request(SyncCommand::SyncFolder {
        folder_id: "f-slow".into(),
    });
    ctrl.request(SyncCommand::HydrateMessage {
        message_id: "m-fast".into(),
    });

    let hydrated = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = rx.recv().await {
            if let CoreEvent::MailMessageHydrated(msg) = ev {
                if msg.id == "m-fast" {
                    return msg;
                }
            }
        }
        panic!("channel closed before hydration");
    })
    .await
    .expect("HydrateMessage must run concurrently while SyncFolder is in-flight");
    assert_eq!(hydrated.subject, "Fast Hydrate");
    ctrl.request(SyncCommand::Shutdown);
}

#[tokio::test]
async fn test_prefetch_messages_batches_uncached_and_skips_loaded() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let batch_hits = Arc::new(AtomicUsize::new(0));
    let batch_hits_srv = Arc::clone(&batch_hits);
    let requested_urls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let requested_urls_srv = Arc::clone(&requested_urls);

    let router = Router::new().route(
        "/v1.0/$batch",
        post(move |Json(payload): Json<serde_json::Value>| {
            let hits = Arc::clone(&batch_hits_srv);
            let urls = Arc::clone(&requested_urls_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut responses = Vec::new();
                if let Some(reqs) = payload["requests"].as_array() {
                    for req in reqs {
                        let id = req["id"].as_str().unwrap_or("").to_string();
                        let url = req["url"].as_str().unwrap_or("").to_string();
                        urls.lock().unwrap().push(url.clone());
                        let msg_id = if url.contains("m-p2") {
                            "m-p2"
                        } else {
                            "m-p3"
                        };
                        responses.push(serde_json::json!({
                            "id": id,
                            "status": 200,
                            "body": {
                                "id": msg_id,
                                "parentFolderId": "f-inbox",
                                "subject": format!("Prefetched {msg_id}"),
                                "receivedDateTime": "2026-11-25T10:00:00Z",
                                "body": { "contentType": "text", "content": format!("Body {msg_id}") }
                            }
                        }));
                    }
                }
                (StatusCode::OK, Json(serde_json::json!({ "responses": responses })))
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        active_poll_ms: 60_000,
        mail_poll_ms: 60_000,
        calendar_poll_ms: 60_000,
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: 9_999_999_999,
        client_id: "c".into(),
        tenant_id: "t".into(),
        user_id: Some("u".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tok);
    let graph = GraphClient::new(cfg.clone(), auth).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let mk = |id: &str, body_loaded: bool| MailMessage {
        id: id.into(),
        folder_id: Some("f-inbox".into()),
        subject: id.into(),
        received_at: "2026-11-25T10:00:00Z".into(),
        body_loaded,
        body_plain: if body_loaded {
            "Already loaded".into()
        } else {
            String::new()
        },
        ..Default::default()
    };
    storage
        .upsert_mail_messages(&[mk("m-p1", true), mk("m-p2", false), mk("m-p3", false)])
        .unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let ctrl = spawn_sync_engine(cfg, graph, storage.clone(), tx);
    ctrl.request(SyncCommand::PrefetchMessages {
        message_ids: vec!["m-p1".into(), "m-p2".into(), "m-p3".into()],
    });

    let mut hydrated_ids = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while hydrated_ids.len() < 2 {
            if let Some(CoreEvent::MailMessageHydrated(msg)) = rx.recv().await {
                hydrated_ids.push(msg.id);
            }
        }
    })
    .await
    .expect("expected 2 prefetched MailMessageHydrated events");

    hydrated_ids.sort();
    assert_eq!(hydrated_ids, vec!["m-p2", "m-p3"]);
    assert_eq!(batch_hits.load(Ordering::SeqCst), 1);
    let urls = requested_urls.lock().unwrap();
    assert_eq!(urls.len(), 2);
    assert!(urls.iter().all(|u| !u.contains("m-p1")));
    assert!(
        storage
            .get_mail_message("m-p2")
            .unwrap()
            .unwrap()
            .body_loaded
    );
    assert!(
        storage
            .get_mail_message("m-p3")
            .unwrap()
            .unwrap()
            .body_loaded
    );
    ctrl.request(SyncCommand::Shutdown);
}
