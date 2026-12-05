use super::*;
use crate::{
    auth::{AuthManager, StoredTokens},
    config::AppConfig,
    graph::GraphClient,
    models::{InlineImageUpload, MailAttachment, MailFolder, OutgoingMail},
};
use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, patch, post, put},
    Json, Router,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tempfile::tempdir;

pub(crate) fn test_graph_client(graph_base_url: &str) -> GraphClient {
    let cfg = AppConfig {
        graph_base_url: graph_base_url.to_string(),
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        StoredTokens {
            access_token: "test-token".into(),
            refresh_token: None,
            expires_at: chrono::Utc::now().timestamp() + 3600,
            client_id: "cid".into(),
            tenant_id: "tid".into(),
            user_id: Some("me-1".into()),
            user_display_name: Some("Tester".into()),
            user_email: Some("me@example.com".into()),
            auth_mode: "access_token".into(),
        },
    );
    GraphClient::new(cfg, auth).unwrap()
}

#[tokio::test]
async fn threaded_draft_keeps_its_id_and_quote_after_patch_failure() {
    use serde_json::{json, Value};

    #[derive(Default)]
    struct Recorded {
        creates: Vec<(String, Value)>,
        patches: Vec<Value>,
        sends: Vec<String>,
    }
    let state = Arc::new(Mutex::new(Recorded::default()));
    let quote = "<html><body><table><tr><td>Original <b>format</b></td></tr></table></body></html>";
    let router = Router::new()
        .route("/v1.0/me/messages/original/{operation}", post(
            move |State(state): State<Arc<Mutex<Recorded>>>, AxumPath(op): AxumPath<String>, bytes: Bytes| async move {
                let payload = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                state.lock().unwrap().creates.push((op, payload));
                (StatusCode::CREATED, Json(json!({
                    "id": "thread-draft", "isDraft": true,
                    "conversationId": "conversation",
                    "body": { "contentType": "HTML", "content": quote },
                })))
            },
        ))
        .route("/v1.0/me/messages/thread-draft", patch(
            |State(state): State<Arc<Mutex<Recorded>>>, Json(payload): Json<Value>| async move {
                let mut state = state.lock().unwrap();
                state.patches.push(payload);
                if state.patches.len() == 1 { StatusCode::FORBIDDEN } else { StatusCode::NO_CONTENT }
            },
        ).get(|| async { Json(json!({ "id": "thread-draft", "isDraft": true, "conversationId": "conversation" })) }))
        .route("/v1.0/me/messages/thread-draft/send", post(
            |State(state): State<Arc<Mutex<Recorded>>>| async move {
                state.lock().unwrap().sends.push("thread-draft".into());
                StatusCode::ACCEPTED
            },
        ))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let graph = test_graph_client(&format!("http://{}/v1.0", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut outgoing = OutgoingMail {
        in_reply_to_id: Some("original".into()),
        reply_all: true,
        body_html: "<p>New comment</p>".into(),
        ..Default::default()
    };
    let mut created = None;
    let failure = graph
        .save_draft_with_progress(&outgoing, Some(&["body"]), None, true, |change| {
            if let DraftSaveChange::ThreadCreated { id, quoted_html } = change {
                created = Some((id, quoted_html));
            }
        })
        .await;
    assert!(failure.unwrap_err().to_string().contains("403"));
    let (id, quoted_html) = created.unwrap();
    outgoing.draft_id = Some(id.clone());
    let saved = graph
        .save_draft_with_progress(&outgoing, Some(&["body"]), Some(&quoted_html), true, |_| {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.conversation_id.as_deref(), Some("conversation"));
    graph.send_saved_draft(&id).await.unwrap();

    let state = state.lock().unwrap();
    assert_eq!(state.creates, vec![("createReplyAll".into(), Value::Null)]);
    assert_eq!(
        state.patches,
        vec![
            json!({ "body": {
        "contentType": "HTML",
        "content": quote.replacen("<body>", "<body><p>New comment</p>", 1),
    } });
            2
        ]
    );
    assert_eq!(state.sends, vec![id]);
}

#[tokio::test]
async fn test_list_mail_folders_pagination_and_well_known_names() {
    #[derive(Clone)]
    struct ServerState {
        base_url: Arc<Mutex<String>>,
    }
    let state = ServerState {
        base_url: Arc::new(Mutex::new(String::new())),
    };
    let state_clone = state.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|State(st): State<ServerState>, Query(params): Query<HashMap<String, String>>| async move {
                if params.get("page").map(String::as_str) == Some("2") {
                    Json(serde_json::json!({
                        "value": [
                            { "id": "f4", "displayName": "Archive", "childFolderCount": 2, "unreadItemCount": 0, "totalItemCount": 5 },
                            { "id": "f5", "displayName": "Deleted Items", "childFolderCount": 0, "unreadItemCount": 1, "totalItemCount": 3 },
                            { "id": "f6", "displayName": "Junk Email", "childFolderCount": 0, "unreadItemCount": 2, "totalItemCount": 2 },
                            { "id": "f7", "displayName": "Projects", "wellKnownName": "custom", "childFolderCount": 1, "unreadItemCount": 0, "totalItemCount": 1 }
                        ]
                    }))
                } else {
                    assert_eq!(params.get("includeHiddenFolders").map(String::as_str), Some("false"));
                    let base = st.base_url.lock().unwrap().clone();
                    Json(serde_json::json!({
                        "value": [
                            { "id": "f1", "displayName": "Inbox", "childFolderCount": 3, "unreadItemCount": 4, "totalItemCount": 20 },
                            { "id": "f2", "displayName": "Sent Items", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 10 },
                            { "id": "f3", "displayName": "Drafts", "childFolderCount": 0, "unreadItemCount": 1, "totalItemCount": 2 }
                        ],
                        "@odata.nextLink": format!("{base}/v1.0/me/mailFolders?page=2")
                    }))
                }
            }),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *state_clone.base_url.lock().unwrap() = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let folders = client.list_mail_folders().await.unwrap();
    assert_eq!(folders.len(), 7);
    assert_eq!(folders[0].well_known_name.as_deref(), Some("inbox"));
    assert_eq!(folders[0].child_folder_count, 3);
    assert_eq!(folders[1].well_known_name.as_deref(), Some("sentitems"));
    assert_eq!(folders[2].well_known_name.as_deref(), Some("drafts"));
    assert_eq!(folders[3].well_known_name.as_deref(), Some("archive"));
    assert_eq!(folders[3].child_folder_count, 2);
    assert_eq!(folders[4].well_known_name.as_deref(), Some("deleteditems"));
    assert_eq!(folders[5].well_known_name.as_deref(), Some("junkemail"));
    assert_eq!(folders[6].well_known_name.as_deref(), Some("custom"));
}

#[tokio::test]
async fn test_list_page_delta_and_get_mail_message_with_meeting_request() {
    #[derive(Clone)]
    struct ServerState {
        base_url: Arc<Mutex<String>>,
    }
    let state = ServerState {
        base_url: Arc::new(Mutex::new(String::new())),
    };
    let state_clone = state.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders/{folder}/messages",
            get(|State(st): State<ServerState>, AxumPath(folder): AxumPath<String>, Query(params): Query<HashMap<String, String>>| async move {
                assert_eq!(folder, "sentitems");
                let base = st.base_url.lock().unwrap().clone();
                if params.get("page").map(String::as_str) == Some("2") {
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "m3",
                                "subject": "Empty body",
                                "receivedDateTime": "2026-11-15T08:00:00Z",
                                "bodyPreview": "Preview fallback",
                                "body": { "contentType": "html", "content": "" }
                            }
                        ]
                    }))
                } else {
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "m1",
                                "internetMessageId": "<m1@example.com>",
                                "subject": "HTML Mail",
                                "from": { "emailAddress": { "name": "Alice", "address": "alice@example.com" } },
                                "toRecipients": [{ "emailAddress": { "address": "bob@example.com" } }],
                                "replyTo": [{ "emailAddress": { "address": "reply@example.com" } }],
                                "receivedDateTime": "2026-11-15T10:00:00Z",
                                "isRead": true,
                                "flag": { "flagStatus": "flagged" },
                                "importance": "high",
                                "inferenceClassification": "focused",
                                "hasAttachments": false,
                                "bodyPreview": "Preview",
                                "body": { "contentType": "html", "content": "<p>Hello <b>World</b></p>" }
                            },
                            {
                                "id": "m2",
                                "subject": "Text Mail",
                                "inferenceClassification": "other",
                                "receivedDateTime": "2026-11-15T09:00:00Z",
                                "bodyPreview": "preview2",
                                "body": { "contentType": "text", "content": "a < b & c" }
                            }
                        ],
                        "@odata.nextLink": format!("{base}/v1.0/me/mailFolders/sentitems/messages?page=2")
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/{folder}/messages/delta",
            get(|AxumPath(folder): AxumPath<String>, headers: HeaderMap, State(st): State<ServerState>, Query(params): Query<HashMap<String, String>>| async move {
                assert_eq!(folder, "inbox");
                assert_eq!(
                    headers.get("prefer").and_then(|v| v.to_str().ok()),
                    Some("odata.maxpagesize=25")
                );
                let base = st.base_url.lock().unwrap().clone();
                if params.get("page").map(String::as_str) == Some("2") {
                    Json(serde_json::json!({
                        "value": [
                            { "id": "m-del", "@removed": { "reason": "deleted" } }
                        ],
                        "@odata.deltaLink": format!("{base}/v1.0/me/mailFolders/inbox/messages/delta?$deltatoken=tok2")
                    }))
                } else {
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "m-up",
                                "subject": "New Mail",
                                "inferenceClassification": "focused",
                                "bodyPreview": "hi"
                            }
                        ],
                        "@odata.nextLink": format!("{base}/v1.0/me/mailFolders/inbox/messages/delta?page=2")
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/messages/{id}",
            get(|AxumPath(id): AxumPath<String>| async move {
                assert_eq!(id, "m-invite");
                Json(serde_json::json!({
                    "@odata.type": "#microsoft.graph.eventMessageRequest",
                    "id": "m-invite",
                    "subject": "Architecture Review",
                    "meetingMessageType": "meetingRequest",
                    "startDateTime": { "dateTime": "2026-11-20T10:00:00Z", "timeZone": "UTC" },
                    "endDateTime": { "dateTime": "2026-11-20T11:00:00Z", "timeZone": "UTC" },
                    "location": { "displayName": "Conf Room B" },
                    "event": {
                        "id": "ev-123",
                        "responseStatus": { "response": "notResponded" }
                    },
                    "hasAttachments": true,
                    "body": {
                        "contentType": "html",
                        "content": "<p>Join <a href=\"https://teams.microsoft.com/l/meetup-join/19%3ameeting/0\">link</a><img src=\"cid:logo-1\"></p>"
                    },
                    "attachments": [
                        {
                            "id": "att1",
                            "name": "logo.png",
                            "contentType": "image/png",
                            "size": 5,
                            "isInline": true,
                            "contentId": "<logo-1>",
                            "contentBytes": "aGVsbG8="
                        }
                    ]
                }))
            }),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *state_clone.base_url.lock().unwrap() = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));

    let (page1, next1) = client
        .list_mail_messages_page("sent", 2, None, false)
        .await
        .unwrap();
    assert_eq!(page1.len(), 2);
    assert!(page1[0].body_loaded);
    assert!(page1[0].flagged);
    assert!(page1[0].is_focused());
    assert_eq!(
        page1[0].internet_message_id.as_deref(),
        Some("<m1@example.com>")
    );
    assert_eq!(page1[0].reply_to[0].address, "reply@example.com");
    assert!(page1[0].body_plain.contains("Hello World"));
    assert!(!page1[1].is_focused());
    assert_eq!(page1[1].body_plain, "a < b & c");
    assert!(page1[1].body_html.is_empty());
    assert!(next1.is_some());

    let all_sent = client.list_mail_messages("sent", 10, true).await.unwrap();
    assert_eq!(all_sent.len(), 3);
    assert!(!all_sent[0].body_loaded);
    assert_eq!(all_sent[2].body_plain, "Preview fallback");

    let (upserted, removed, dlink) = client.delta_mail_messages("inbox", None, 25).await.unwrap();
    assert_eq!(upserted.len(), 1);
    assert_eq!(upserted[0].id, "m-up");
    assert!(!upserted[0].body_loaded);
    assert_eq!(removed, vec!["m-del"]);
    assert!(dlink.unwrap().contains("$deltatoken=tok2"));

    let invite = client.get_mail_message("m-invite").await.unwrap();
    assert!(invite.body_loaded);
    assert_eq!(invite.attachments.len(), 1);
    assert!(invite.attachments[0].is_inline);
    assert_eq!(invite.attachments[0].content_id.as_deref(), Some("logo-1"));
    assert_eq!(
        invite.attachments[0].content_bytes_b64.as_deref(),
        Some("aGVsbG8=")
    );
    let mr = invite.meeting_request.unwrap();
    assert_eq!(mr.meeting_message_type.as_deref(), Some("meetingRequest"));
    assert_eq!(mr.event_id.as_deref(), Some("ev-123"));
    assert_eq!(mr.location.as_deref(), Some("Conf Room B"));
    assert_eq!(
        mr.online_meeting_url.as_deref(),
        Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting/0")
    );
    assert_eq!(mr.response_status.as_deref(), Some("notResponded"));
}

#[tokio::test]
async fn test_send_mail_inline_cid_draft_save_and_actions() {
    #[derive(Clone, Default)]
    struct Recorded {
        send_mail_payloads: Arc<Mutex<Vec<serde_json::Value>>>,
        draft_created: Arc<Mutex<bool>>,
        draft_patched: Arc<Mutex<bool>>,
        small_att_uploaded: Arc<Mutex<bool>>,
        session_items: Arc<Mutex<Vec<serde_json::Value>>>,
        chunk_ranges: Arc<Mutex<Vec<(String, bool)>>>,
        draft_sent: Arc<Mutex<bool>>,
        actions: Arc<Mutex<Vec<String>>>,
        base_url: Arc<Mutex<String>>,
    }
    let rec = Recorded::default();
    let rec_check = rec.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/sendMail",
            post(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                st.send_mail_payloads.lock().unwrap().push(body);
                StatusCode::ACCEPTED
            }),
        )
        .route(
            "/v1.0/me/messages",
            post(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body["isDraft"], true);
                *st.draft_created.lock().unwrap() = true;
                Json(serde_json::json!({
                    "id": "draft-1",
                    "subject": body["subject"],
                    "isDraft": true,
                    "body": body["body"]
                }))
            }),
        )
        .route(
            "/v1.0/me/messages/draft-1",
            patch(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                *st.draft_patched.lock().unwrap() = true;
                Json(serde_json::json!({
                    "id": "draft-1",
                    "subject": body["subject"],
                    "isDraft": true,
                    "body": body["body"]
                }))
            }),
        )
        .route(
            "/v1.0/me/messages/draft-1/attachments",
            post(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body["@odata.type"], "#microsoft.graph.fileAttachment");
                *st.small_att_uploaded.lock().unwrap() = true;
                (StatusCode::CREATED, Json(serde_json::json!({ "id": "att-small" })))
            }),
        )
        .route(
            "/v1.0/me/messages/draft-1/attachments/createUploadSession",
            post(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body["AttachmentItem"]["attachmentType"], "file");
                st.session_items.lock().unwrap().push(body["AttachmentItem"].clone());
                let base = st.base_url.lock().unwrap().clone();
                Json(serde_json::json!({
                    "uploadUrl": format!("{base}/upload/session-1")
                }))
            }),
        )
        .route(
            "/upload/session-1",
            put(|State(st): State<Recorded>, headers: HeaderMap, body: Bytes| async move {
                let has_auth = headers.contains_key("authorization");
                let range = headers
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                assert!(!body.is_empty());
                st.chunk_ranges.lock().unwrap().push((range, has_auth));
                (StatusCode::OK, Json(serde_json::json!({ "nextExpectedRanges": [] })))
            }),
        )
        .route(
            "/v1.0/me/messages/draft-1/send",
            post(|State(st): State<Recorded>| async move {
                *st.draft_sent.lock().unwrap() = true;
                StatusCode::ACCEPTED
            }),
        )
        .route(
            "/v1.0/me/messages/m1/reply",
            post(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                st.actions
                    .lock()
                    .unwrap()
                    .push(format!("reply:{}", body["comment"].as_str().unwrap_or("")));
                StatusCode::ACCEPTED
            }),
        )
        .route(
            "/v1.0/me/messages/m1/replyAll",
            post(|State(st): State<Recorded>| async move {
                st.actions.lock().unwrap().push("replyAll".to_string());
                StatusCode::ACCEPTED
            }),
        )
        .route(
            "/v1.0/me/messages/m1/forward",
            post(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body["toRecipients"].as_array().unwrap().len(), 1);
                st.actions.lock().unwrap().push("forward".to_string());
                StatusCode::ACCEPTED
            }),
        )
        .route(
            "/v1.0/me/messages/m1",
            patch(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                st.actions.lock().unwrap().push(format!("patch:{body}"));
                StatusCode::OK
            }),
        )
        .route(
            "/v1.0/me/messages/m1/move",
            post(|State(st): State<Recorded>, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body["destinationId"], "deleteditems");
                st.actions.lock().unwrap().push("move".to_string());
                Json(serde_json::json!({ "id": "m1-moved", "parentFolderId": "deleteditems", "subject": "moved" }))
            }),
        )
        .route(
            "/v1.0/me/messages/m1-del",
            delete(|State(st): State<Recorded>| async move {
                st.actions.lock().unwrap().push("delete".to_string());
                StatusCode::NO_CONTENT
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(rec);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *rec_check.base_url.lock().unwrap() = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let dir = tempdir().unwrap();

    let small_path = dir.path().join("note.txt");
    std::fs::write(&small_path, b"hello attachment").unwrap();

    // 1. Small send_mail with inline cid image rewrite + file attachment
    client
        .send_mail(&OutgoingMail {
            subject: "Inline & Small".into(),
            body_html: "<p>See <img src=\"../hostedContents/tmp-img-1/$value\"></p>".into(),
            to: vec!["Alice <a@example.com>".into()],
            importance: Some("high".into()),
            attachments: vec![small_path.clone()],
            inline_images: vec![InlineImageUpload {
                temp_id: "tmp-img-1".into(),
                content_id: "img-cid-1@outlook".into(),
                file_name: "shot.png".into(),
                content_type: "image/png".into(),
                bytes: vec![0x89, b'P', b'N', b'G'],
            }],
            save_to_sent_items: true,
            ..Default::default()
        })
        .await
        .unwrap();

    {
        let payloads = rec_check.send_mail_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        let p0 = &payloads[0];
        assert_eq!(
            p0["message"]["body"]["content"],
            "<p>See <img src=\"cid:img-cid-1@outlook\"></p>"
        );
        assert_eq!(p0["message"]["attachments"][0]["isInline"], true);
        assert_eq!(
            p0["message"]["attachments"][0]["contentId"],
            "img-cid-1@outlook"
        );
        assert_eq!(p0["message"]["attachments"][1]["contentType"], "text/plain");
    }

    // 2. Large attachment triggers draft + upload session
    let large_path = dir.path().join("big.bin");
    let big_bytes = vec![0xABu8; 3_600_000];
    std::fs::write(&large_path, &big_bytes).unwrap();

    client
        .send_mail(&OutgoingMail {
            subject: "Large".into(),
            body_html: "<p>big</p>".into(),
            to: vec!["b@example.com".into()],
            attachments: vec![small_path, large_path],
            save_to_sent_items: false,
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(*rec_check.draft_created.lock().unwrap());
    assert!(*rec_check.small_att_uploaded.lock().unwrap());
    assert!(*rec_check.draft_sent.lock().unwrap());
    let ranges = rec_check.chunk_ranges.lock().unwrap().clone();
    assert_eq!(ranges.len(), 2);
    assert_eq!(ranges[0], ("bytes 0-3276799/3600000".to_string(), false));
    assert_eq!(
        ranges[1],
        ("bytes 3276800-3599999/3600000".to_string(), false)
    );

    let large_inline = OutgoingMail {
        draft_id: Some("draft-1".into()),
        inline_images: vec![InlineImageUpload {
            temp_id: "inline-1".into(),
            content_id: "<inline@example>".into(),
            file_name: "photo.png".into(),
            content_type: "image/png".into(),
            bytes: big_bytes,
        }],
        ..Default::default()
    };
    client.send_mail(&large_inline).await.unwrap();
    client
        .save_draft_with_progress(&large_inline, Some(&[]), None, false, |_| {})
        .await
        .unwrap();
    {
        let items = rec_check.session_items.lock().unwrap();
        assert_eq!(items.len(), 3);
        for item in &items[1..] {
            assert_eq!(item["isInline"], true);
            assert_eq!(item["contentId"], "inline@example");
            assert_eq!(item["size"], 3_600_000);
        }
        let uploads = rec_check.chunk_ranges.lock().unwrap();
        assert_eq!(uploads[2..4], ranges);
        assert_eq!(uploads[4..], ranges);
    }

    // 3. save_draft creates and patches
    let d_new = client
        .save_draft(&OutgoingMail {
            subject: "Draft v1".into(),
            body_html: "<p>v1</p>".into(),
            to: vec!["c@example.com".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(d_new.id, "draft-1");
    assert!(d_new.is_draft);

    let d_upd = client
        .save_draft(&OutgoingMail {
            draft_id: Some("draft-1".into()),
            subject: "Draft v2".into(),
            body_html: "<p>v2</p>".into(),
            to: vec!["c@example.com".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(d_upd.subject, "Draft v2");
    assert!(*rec_check.draft_patched.lock().unwrap());

    // 4. Reply, forward, read/flag, move, delete
    client.reply_mail("m1", "<p>re</p>", false).await.unwrap();
    client.reply_mail("m1", "<p>all</p>", true).await.unwrap();
    client
        .forward_mail("m1", &["fwd@example.com".into()], "<p>fyi</p>")
        .await
        .unwrap();
    client.set_mail_read("m1", true).await.unwrap();
    client.set_mail_flag("m1", true).await.unwrap();
    let moved = client.move_mail_message("m1", "trash").await.unwrap();
    assert_eq!(moved.id, "m1-moved");
    client.delete_mail_message("m1-del").await.unwrap();

    let acts = rec_check.actions.lock().unwrap().clone();
    assert_eq!(acts.len(), 7);
}

#[tokio::test]
async fn test_mail_attachments_download_sniffing_batch_and_remote_search() {
    let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let png_clone = png_bytes.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/messages/m1/attachments/a1",
            get(|| async {
                Json(serde_json::json!({
                    "id": "a1",
                    "name": "re:po*rt.txt",
                    "contentType": "text/plain",
                    "size": 5,
                    "contentBytes": "aGVsbG8="
                }))
            }),
        )
        .route(
            "/v1.0/me/messages/m1/attachments/a2",
            get(|| async {
                Json(serde_json::json!({
                    "id": "a2",
                    "name": "raw.bin",
                    "contentType": "application/octet-stream",
                    "size": 3
                }))
            }),
        )
        .route(
            "/v1.0/me/messages/m1/attachments/a2/$value",
            get(|| async { vec![1u8, 2, 3] }),
        )
        .route(
            "/v1.0/me/messages/m1/attachments/a3/$value",
            get(move || {
                let payload = png_clone.clone();
                async move { payload }
            }),
        )
        .route(
            "/v1.0/me/messages",
            get(
                |headers: HeaderMap, Query(params): Query<HashMap<String, String>>| async move {
                    assert_eq!(
                        headers
                            .get("consistencylevel")
                            .and_then(|v| v.to_str().ok()),
                        Some("eventual")
                    );
                    let search = params.get("$search").cloned().unwrap_or_default();
                    assert!(search.contains("invoice"));
                    Json(serde_json::json!({
                        "value": [{ "id": "m-hit", "subject": "Invoice #1" }]
                    }))
                },
            ),
        )
        .route(
            "/v1.0/$batch",
            post(|Json(payload): Json<serde_json::Value>| async move {
                let reqs = payload["requests"].as_array().cloned().unwrap_or_default();
                let responses: Vec<serde_json::Value> = reqs
                    .into_iter()
                    .map(|r| {
                        let req_id = r["id"].as_str().unwrap_or_default().to_string();
                        let url = r["url"].as_str().unwrap_or_default().to_string();
                        let msg_id = url
                            .trim_start_matches("/me/messages/")
                            .split('?')
                            .next()
                            .unwrap_or_default();
                        serde_json::json!({
                            "id": req_id,
                            "status": 200,
                            "body": {
                                "id": msg_id,
                                "subject": format!("Full {msg_id}"),
                                "body": { "contentType": "text", "content": "hydrated" }
                            }
                        })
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

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let dir = tempdir().unwrap();

    // 1. Expanded attachment with inline content_bytes_b64
    let expanded_att = MailAttachment {
        id: "a1".into(),
        name: "re:po*rt.txt".into(),
        content_type: "text/plain".into(),
        size: 5,
        is_inline: false,
        content_id: None,
        content_bytes_b64: Some("aGVsbG8=".into()),
    };
    let dl1 = client
        .download_mail_attachment("m1", &expanded_att, dir.path())
        .await
        .unwrap();
    assert_eq!(dl1.file_name, "re_po_rt.txt");
    assert_eq!(std::fs::read(&dl1.path).unwrap(), b"hello");

    let dl2 = client
        .download_mail_attachment("m1", &expanded_att, dir.path())
        .await
        .unwrap();
    assert_eq!(dl2.file_name, "re_po_rt (1).txt");

    // 2. Attachment without extension sniffs PNG from /$value stream
    let no_ext_img = MailAttachment {
        id: "a3".into(),
        name: "inline-image-1".into(),
        content_type: "application/octet-stream".into(),
        size: 8,
        is_inline: true,
        content_id: Some("img1".into()),
        content_bytes_b64: None,
    };
    let dl_img = client
        .download_mail_attachment("m1", &no_ext_img, dir.path())
        .await
        .unwrap();
    assert_eq!(dl_img.file_name, "inline-image-1.png");
    assert_eq!(std::fs::read(&dl_img.path).unwrap(), png_bytes);

    let (name2, ct2, bytes2) = client
        .fetch_mail_attachment_bytes("m1", "a2")
        .await
        .unwrap();
    assert_eq!(name2, "raw.bin");
    assert_eq!(ct2, "application/octet-stream");
    assert_eq!(bytes2, vec![1, 2, 3]);

    let hits = client
        .search_mail_remote("invoice \"2026\"", 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "m-hit");

    let batch = client
        .batch_get_mail_messages(&["m1".into(), "m2".into()])
        .await
        .unwrap();
    assert_eq!(batch.len(), 2);
    assert!(batch[0].body_loaded);
    assert_eq!(batch[0].body_plain, "hydrated");
}

#[tokio::test]
async fn test_list_mail_folders_recursive_subfolders_and_localized_well_known() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct ServerState {
        base_url: Arc<Mutex<String>>,
        delta_pages: Arc<AtomicUsize>,
        search_pages: Arc<AtomicUsize>,
    }
    let state = ServerState {
        base_url: Arc::new(Mutex::new(String::new())),
        delta_pages: Arc::new(AtomicUsize::new(0)),
        search_pages: Arc::new(AtomicUsize::new(0)),
    };
    let state_ref = state.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [
                        { "id": "f-inbox", "displayName": "받은 편지함", "childFolderCount": 1, "unreadItemCount": 2, "totalItemCount": 10 },
                        { "id": "f-sent", "displayName": "보낸 편지함", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 5 },
                        { "id": "f-drafts", "displayName": "임시 보관함", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 1 },
                        { "id": "f-deleted", "displayName": "지운 편지함", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 },
                        { "id": "f-junk", "displayName": "Спам", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-projects/childFolders",
            get(|Query(params): Query<HashMap<String, String>>| async move {
                assert_eq!(params.get("page").map(String::as_str), Some("2"));
                Json(serde_json::json!({
                    "value": [
                        { "id": "f-2026-p2", "displayName": "2026-Q2", "parentFolderId": "f-projects", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 1 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/$batch",
            post(|State(st): State<ServerState>, Json(payload): Json<serde_json::Value>| async move {
                let base = st.base_url.lock().unwrap().clone();
                let reqs = payload["requests"].as_array().cloned().unwrap_or_default();
                let responses: Vec<serde_json::Value> = reqs
                    .into_iter()
                    .map(|r| {
                        let req_id = r["id"].as_str().unwrap_or_default().to_string();
                        let url = r["url"].as_str().unwrap_or_default().to_string();
                        if url.starts_with("/me/mailFolders/junkemail") {
                            serde_json::json!({
                                "id": req_id,
                                "status": 200,
                                "body": { "id": "f-junk", "displayName": "Спам", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 }
                            })
                        } else if url.starts_with("/me/mailFolders/archive") {
                            serde_json::json!({
                                "id": req_id,
                                "status": 200,
                                "body": { "id": "f-archive", "displayName": "보관 폴더", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 3 }
                            })
                        } else if url.starts_with("/me/mailFolders/f-inbox/childFolders") {
                            serde_json::json!({
                                "id": req_id,
                                "status": 200,
                                "body": {
                                    "value": [
                                        { "id": "f-projects", "displayName": "Projects", "parentFolderId": "f-inbox", "childFolderCount": 1, "unreadItemCount": 1, "totalItemCount": 4 }
                                    ]
                                }
                            })
                        } else if url.starts_with("/me/mailFolders/f-projects/childFolders") {
                            serde_json::json!({
                                "id": req_id,
                                "status": 200,
                                "body": {
                                    "value": [
                                        { "id": "f-2026", "displayName": "2026", "parentFolderId": "f-projects", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 2 }
                                    ],
                                    "@odata.nextLink": format!("{base}/v1.0/me/mailFolders/f-projects/childFolders?page=2")
                                }
                            })
                        } else {
                            serde_json::json!({ "id": req_id, "status": 404, "body": {} })
                        }
                    })
                    .collect();
                Json(serde_json::json!({ "responses": responses }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/inbox/messages/delta",
            get(|State(st): State<ServerState>| async move {
                let page = st.delta_pages.fetch_add(1, Ordering::SeqCst) + 1;
                let base = st.base_url.lock().unwrap().clone();
                // Return a cyclic nextLink on page 3 pointing back to page 2
                let next_page = if page >= 3 { 2 } else { page + 1 };
                Json(serde_json::json!({
                    "value": [{ "id": format!("d-{page}"), "subject": "Delta item" }],
                    "@odata.nextLink": format!("{base}/v1.0/me/mailFolders/inbox/messages/delta?page={next_page}")
                }))
            }),
        )
        .route(
            "/v1.0/me/messages",
            get(|State(st): State<ServerState>, Query(params): Query<HashMap<String, String>>| async move {
                let page = st.search_pages.fetch_add(1, Ordering::SeqCst) + 1;
                if page == 1 {
                    assert_eq!(params.get("$top").map(String::as_str), Some("50"));
                }
                let base = st.base_url.lock().unwrap().clone();
                Json(serde_json::json!({
                    "value": [{ "id": format!("s-{page}"), "subject": "Hit" }],
                    "@odata.nextLink": format!("{base}/v1.0/me/messages?page={}", page + 1)
                }))
            }),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *state_ref.base_url.lock().unwrap() = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let (folders, complete) = client.list_mail_folders_complete().await.unwrap();
    assert!(
        complete,
        "every child listing answered 200, so the tree is complete"
    );

    let by_id: HashMap<String, MailFolder> =
        folders.into_iter().map(|f| (f.id.clone(), f)).collect();
    assert_eq!(by_id["f-inbox"].well_known_name.as_deref(), Some("inbox"));
    assert_eq!(
        by_id["f-sent"].well_known_name.as_deref(),
        Some("sentitems")
    );
    assert_eq!(by_id["f-drafts"].well_known_name.as_deref(), Some("drafts"));
    assert_eq!(
        by_id["f-deleted"].well_known_name.as_deref(),
        Some("deleteditems")
    );
    assert_eq!(
        by_id["f-junk"].well_known_name.as_deref(),
        Some("junkemail")
    );
    assert_eq!(
        by_id["f-archive"].well_known_name.as_deref(),
        Some("archive")
    );
    assert_eq!(
        by_id["f-projects"].parent_folder_id.as_deref(),
        Some("f-inbox")
    );
    assert_eq!(
        by_id["f-2026"].parent_folder_id.as_deref(),
        Some("f-projects")
    );
    assert_eq!(
        by_id["f-2026-p2"].parent_folder_id.as_deref(),
        Some("f-projects")
    );
    assert_eq!(by_id.len(), 9);

    let delta_err = client
        .delta_mail_messages("inbox", None, 50)
        .await
        .expect_err("cyclic @odata.nextLink must fail fast instead of looping");
    assert!(format!("{delta_err:#}").contains("Cyclic or repeated @odata.nextLink"));
    assert_eq!(state_ref.delta_pages.load(Ordering::SeqCst), 3);

    let search_hits = client.search_mail_remote("budget", 100).await.unwrap();
    assert_eq!(state_ref.search_pages.load(Ordering::SeqCst), 100);
    assert_eq!(search_hits.len(), 100);
}

/// Serves a three-parent folder tree where `f-a`'s child listing misbehaves per `mode`:
/// `throttled` (429 sub-response), `gone` (404 sub-response) or `nextfail` (second page fails).
async fn folder_tree_listing_with_fault(mode: &'static str) -> (Vec<MailFolder>, bool) {
    let base_url = Arc::new(Mutex::new(String::new()));
    let base_for_batch = Arc::clone(&base_url);

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [
                        { "id": "f-inbox", "displayName": "Inbox", "childFolderCount": 1, "unreadItemCount": 0, "totalItemCount": 1 },
                        { "id": "f-a", "displayName": "Alpha", "childFolderCount": 2, "unreadItemCount": 0, "totalItemCount": 1 },
                        { "id": "f-b", "displayName": "Beta", "childFolderCount": 1, "unreadItemCount": 0, "totalItemCount": 1 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-a/childFolders",
            get(|| async {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": { "code": "BadRequest", "message": "page lost" } })),
                )
            }),
        )
        .route(
            "/v1.0/$batch",
            post(move |Json(payload): Json<serde_json::Value>| {
                let base = base_for_batch.lock().unwrap().clone();
                async move {
                    let reqs = payload["requests"].as_array().cloned().unwrap_or_default();
                    let child = |id: &str, parent: &str| {
                        serde_json::json!({ "id": id, "displayName": id, "parentFolderId": parent, "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 })
                    };
                    let responses: Vec<serde_json::Value> = reqs
                        .into_iter()
                        .map(|r| {
                            let req_id = r["id"].as_str().unwrap_or_default().to_string();
                            let url = r["url"].as_str().unwrap_or_default().to_string();
                            if url.starts_with("/me/mailFolders/f-inbox/childFolders") {
                                serde_json::json!({ "id": req_id, "status": 200, "body": { "value": [child("f-in-1", "f-inbox")] } })
                            } else if url.starts_with("/me/mailFolders/f-b/childFolders") {
                                serde_json::json!({ "id": req_id, "status": 200, "body": { "value": [child("f-b-1", "f-b")] } })
                            } else if url.starts_with("/me/mailFolders/f-a/childFolders") {
                                match mode {
                                    "throttled" => serde_json::json!({
                                        "id": req_id,
                                        "status": 429,
                                        "headers": { "Retry-After": "5" },
                                        "body": { "error": { "code": "TooManyRequests", "message": "throttled" } }
                                    }),
                                    "gone" => serde_json::json!({
                                        "id": req_id,
                                        "status": 404,
                                        "body": { "error": { "code": "ErrorItemNotFound", "message": "gone" } }
                                    }),
                                    _ => serde_json::json!({
                                        "id": req_id,
                                        "status": 200,
                                        "body": {
                                            "value": [child("f-a-1", "f-a")],
                                            "@odata.nextLink": format!("{base}/v1.0/me/mailFolders/f-a/childFolders?page=2")
                                        }
                                    }),
                                }
                            } else {
                                serde_json::json!({ "id": req_id, "status": 404, "body": {} })
                            }
                        })
                        .collect();
                    Json(serde_json::json!({ "responses": responses }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *base_url.lock().unwrap() = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    client.list_mail_folders_complete().await.unwrap()
}

fn folder_ids(folders: &[MailFolder]) -> Vec<&str> {
    let mut ids: Vec<&str> = folders.iter().map(|f| f.id.as_str()).collect();
    ids.sort_unstable();
    ids
}

#[tokio::test]
async fn test_list_mail_folders_complete_flags_throttled_child_listing_as_partial() {
    let (folders, complete) = folder_tree_listing_with_fault("throttled").await;
    assert!(
        !complete,
        "a 429 child sub-response must mark the tree partial"
    );
    // The siblings that did answer are still returned so they can be merged into the cache.
    assert_eq!(
        folder_ids(&folders),
        ["f-a", "f-b", "f-b-1", "f-in-1", "f-inbox"]
    );
}

#[tokio::test]
async fn test_list_mail_folders_complete_treats_deleted_parent_as_complete() {
    // 404 means the parent vanished between the two calls: there is nothing left to list under it.
    let (folders, complete) = folder_tree_listing_with_fault("gone").await;
    assert!(complete);
    assert_eq!(
        folder_ids(&folders),
        ["f-a", "f-b", "f-b-1", "f-in-1", "f-inbox"]
    );
}

#[tokio::test]
async fn test_list_mail_folders_complete_flags_failed_child_next_page_as_partial() {
    let (folders, complete) = folder_tree_listing_with_fault("nextfail").await;
    assert!(
        !complete,
        "a failed @odata.nextLink page must mark the tree partial"
    );
    assert_eq!(
        folder_ids(&folders),
        ["f-a", "f-a-1", "f-b", "f-b-1", "f-in-1", "f-inbox"]
    );
}

#[tokio::test]
async fn test_delta_mail_messages_exceeds_500_pages_to_terminal_delta_link() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TOTAL_PAGES: usize = 505;
    let base_url = Arc::new(Mutex::new(String::new()));
    let base_for_router = Arc::clone(&base_url);
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_for_router = Arc::clone(&hits);

    let app = Router::new().route(
        "/v1.0/me/mailFolders/fld-big/messages/delta",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let base_ref = Arc::clone(&base_for_router);
            let hits_ref = Arc::clone(&hits_for_router);
            async move {
                hits_ref.fetch_add(1, Ordering::SeqCst);
                let page: usize = params
                    .get("page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let base = base_ref.lock().unwrap().clone();
                let item = serde_json::json!({
                    "id": format!("big-{page}"),
                    "parentFolderId": "fld-big",
                    "subject": format!("Big Page {page}"),
                    "receivedDateTime": "2026-11-20T05:00:00Z",
                    "isRead": true
                });
                if page < TOTAL_PAGES {
                    Json(serde_json::json!({
                        "value": [item],
                        "@odata.nextLink": format!("{base}/v1.0/me/mailFolders/fld-big/messages/delta?page={}", page + 1)
                    }))
                } else {
                    Json(serde_json::json!({
                        "value": [item],
                        "@odata.deltaLink": format!("{base}/v1.0/me/mailFolders/fld-big/messages/delta?$deltatoken=big-done")
                    }))
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *base_url.lock().unwrap() = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let (msgs, removed, delta_link) = client
        .delta_mail_messages("fld-big", None, 1)
        .await
        .expect("505-page delta must reach terminal deltaLink");
    assert_eq!(hits.load(Ordering::SeqCst), TOTAL_PAGES);
    assert_eq!(msgs.len(), TOTAL_PAGES);
    assert!(removed.is_empty());
    assert!(
        delta_link
            .as_deref()
            .is_some_and(|l| l.contains("$deltatoken=big-done")),
        "expected terminal deltaLink, got {delta_link:?}"
    );
}

#[test]
fn splice_draft_body_preserving_quote_handles_audit_body_html_shell_and_plain() {
    let quoted = "<div id=\"appendonsend\"></div><hr><div id=\"divRplyFwdMsg\"><p>Quoted thread from Bob</p></div>";
    let existing_a = format!("<p>Initial draft paragraph.</p>{quoted}");
    let (out_a, preserved_a) = splice_draft_body_preserving_quote(
        &existing_a,
        "<ul><li>First item</li><li>Second item</li></ul>",
    );
    assert!(preserved_a);
    assert_eq!(
        out_a,
        format!("<ul><li>First item</li><li>Second item</li></ul>{quoted}")
    );

    let existing_b =
        "<html><body dir=\"ltr\"><p>Old reply</p><div id=\"divRplyFwdMsg\"><p>Original</p></div></body></html>"
            .to_string();
    let (out_b, preserved_b) =
        splice_draft_body_preserving_quote(&existing_b, "<p>Updated reply</p>");
    assert!(preserved_b);
    assert_eq!(
        out_b,
        "<html><body dir=\"ltr\"><p>Updated reply</p><div id=\"divRplyFwdMsg\"><p>Original</p></div></body></html>"
    );

    let (out_c, preserved_c) =
        splice_draft_body_preserving_quote("<p>Plain standalone draft</p>", "<p>Replacement</p>");
    assert!(!preserved_c);
    assert_eq!(out_c, "<p>Replacement</p>");
}

#[test]
fn graph_mail_preserves_categories_and_distinct_sender_and_select_fields() {
    assert!(MAIL_HEADER_SELECT_FIELDS.contains("sender"));
    assert!(MAIL_HEADER_SELECT_FIELDS.contains("categories"));
    assert!(MAIL_FULL_SELECT_FIELDS.contains("sender"));
    assert!(MAIL_FULL_SELECT_FIELDS.contains("categories"));

    // Distinct sender + categories are preserved.
    let raw_distinct: GraphMailMessage = serde_json::from_value(serde_json::json!({
        "id": "m-cat-1",
        "subject": "Board Update",
        "from": { "emailAddress": { "name": "CEO", "address": "ceo@contoso.com" } },
        "sender": { "emailAddress": { "name": "Chief of Staff", "address": "cos@contoso.com" } },
        "categories": ["Executive", "  ", "Q4"],
        "receivedDateTime": "2026-11-20T10:00:00Z"
    }))
    .unwrap();
    let msg = raw_distinct.into_mail_message(true);
    assert_eq!(msg.categories, vec!["Executive", "Q4"]);
    let sender = msg
        .sender
        .as_ref()
        .expect("distinct sender must be preserved");
    assert_eq!(sender.address, "cos@contoso.com");
    assert_eq!(sender.name.as_deref(), Some("Chief of Staff"));

    // Identical sender == from is deduplicated to None so JSON stays compact.
    let raw_same: GraphMailMessage = serde_json::from_value(serde_json::json!({
        "id": "m-cat-2",
        "subject": "Regular Mail",
        "from": { "emailAddress": { "name": "Alice", "address": "alice@contoso.com" } },
        "sender": { "emailAddress": { "name": "Alice", "address": "ALICE@contoso.com" } },
        "categories": [],
        "receivedDateTime": "2026-11-20T10:00:00Z"
    }))
    .unwrap();
    let msg_same = raw_same.into_mail_message(true);
    assert!(msg_same.sender.is_none());
    assert!(msg_same.categories.is_empty());
    let val = serde_json::to_value(&msg_same).unwrap();
    assert!(
        val.get("sender").is_none(),
        "None sender skipped on serialize"
    );
    assert!(
        val.get("categories").is_none(),
        "empty categories skipped on serialize"
    );
}

#[tokio::test]
async fn test_list_mail_folders_caches_batch_unsupported_and_parallelizes_fallback() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let batch_hits = Arc::new(AtomicUsize::new(0));
    let batch_hits_srv = Arc::clone(&batch_hits);
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let barrier_p1 = Arc::clone(&barrier);
    let barrier_p2 = Arc::clone(&barrier);
    let barrier_enabled = Arc::new(AtomicBool::new(true));
    let en_p1 = Arc::clone(&barrier_enabled);
    let en_p2 = Arc::clone(&barrier_enabled);

    let app = Router::new()
        .route(
            "/v1.0/me/mailFolders",
            get(|| async {
                Json(serde_json::json!({
                    "value": [
                        { "id": "f-p1", "displayName": "Inbox", "wellKnownName": "inbox", "childFolderCount": 1, "unreadItemCount": 0, "totalItemCount": 1 },
                        { "id": "f-p2", "displayName": "Archive", "wellKnownName": "archive", "childFolderCount": 1, "unreadItemCount": 0, "totalItemCount": 1 },
                        { "id": "f-s", "displayName": "Sent", "wellKnownName": "sentitems", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 },
                        { "id": "f-d", "displayName": "Drafts", "wellKnownName": "drafts", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 },
                        { "id": "f-del", "displayName": "Deleted", "wellKnownName": "deleteditems", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 },
                        { "id": "f-j", "displayName": "Junk", "wellKnownName": "junkemail", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 0 }
                    ]
                }))
            }),
        )
        .route(
            "/v1.0/$batch",
            post(move || {
                let hits = Arc::clone(&batch_hits_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::NOT_FOUND,
                        Json(serde_json::json!({ "error": { "code": "NotFound" } })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-p1/childFolders",
            get(move || {
                let b = Arc::clone(&barrier_p1);
                let en = Arc::clone(&en_p1);
                async move {
                    if en.load(Ordering::SeqCst) {
                        b.wait().await;
                    }
                    Json(serde_json::json!({
                        "value": [{ "id": "f-c1", "displayName": "Sub1", "parentFolderId": "f-p1", "childFolderCount": 0 }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/mailFolders/f-p2/childFolders",
            get(move || {
                let b = Arc::clone(&barrier_p2);
                let en = Arc::clone(&en_p2);
                async move {
                    if en.load(Ordering::SeqCst) {
                        b.wait().await;
                    }
                    Json(serde_json::json!({
                        "value": [{ "id": "f-c2", "displayName": "Sub2", "parentFolderId": "f-p2", "childFolderCount": 0 }]
                    }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));

    let (folders, complete) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.list_mail_folders_complete(),
    )
    .await
    .expect("fallback childFolder GETs must run concurrently")
    .unwrap();
    assert!(complete);
    assert!(folders.iter().any(|f| f.id == "f-c1"));
    assert!(folders.iter().any(|f| f.id == "f-c2"));
    assert_eq!(batch_hits.load(Ordering::SeqCst), 1);

    // Second listing must remember batch_unsupported and make 0 $batch requests.
    barrier_enabled.store(false, Ordering::SeqCst);
    let (folders2, complete2) = client.list_mail_folders_complete().await.unwrap();
    assert!(complete2);
    assert_eq!(folders2.len(), folders.len());
    assert_eq!(
        batch_hits.load(Ordering::SeqCst),
        1,
        "second list_mail_folders_complete must skip /$batch after 404"
    );
}

#[tokio::test]
async fn test_update_mail_flags_combines_read_and_flag_in_single_patch() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let patch_hits = Arc::new(AtomicUsize::new(0));
    let patch_hits_srv = Arc::clone(&patch_hits);
    let last_body = Arc::new(Mutex::new(serde_json::Value::Null));
    let last_body_srv = Arc::clone(&last_body);

    let app = Router::new().route(
        "/v1.0/me/messages/m-flag-1",
        patch(move |Json(body): Json<serde_json::Value>| {
            let hits = Arc::clone(&patch_hits_srv);
            let lb = Arc::clone(&last_body_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                *lb.lock().unwrap() = body;
                StatusCode::OK
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    client
        .update_mail_flags("m-flag-1", Some(true), Some(true))
        .await
        .unwrap();

    assert_eq!(patch_hits.load(Ordering::SeqCst), 1);
    let body = last_body.lock().unwrap().clone();
    assert_eq!(body["isRead"], serde_json::json!(true));
    assert_eq!(body["flag"]["flagStatus"], serde_json::json!("flagged"));
}

#[tokio::test]
async fn test_save_draft_with_progress_skips_trailing_get_when_fetch_saved_false() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let patch_hits = Arc::new(AtomicUsize::new(0));
    let patch_hits_srv = Arc::clone(&patch_hits);
    let get_hits = Arc::new(AtomicUsize::new(0));
    let get_hits_srv = Arc::clone(&get_hits);

    let app = Router::new().route(
        "/v1.0/me/messages/d-send-1",
        patch(move || {
            let hits = Arc::clone(&patch_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "id": "d-send-1",
                        "subject": "Ready to send",
                        "isDraft": true
                    })),
                )
            }
        })
        .get(move || {
            let hits = Arc::clone(&get_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "id": "d-send-1",
                        "subject": "Ready to send",
                        "isDraft": true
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

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let outgoing = OutgoingMail {
        subject: "Ready to send".into(),
        draft_id: Some("d-send-1".into()),
        ..Default::default()
    };
    let saved = client
        .save_draft_with_progress(&outgoing, Some(&["subject"]), None, false, |_| {})
        .await
        .unwrap();
    assert!(saved.is_none());
    assert_eq!(patch_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        get_hits.load(Ordering::SeqCst),
        0,
        "fetch_saved=false must skip trailing GET /me/messages/{{id}}"
    );
}

type Recorded = std::sync::Arc<std::sync::Mutex<Vec<(String, Option<String>, serde_json::Value)>>>;

/// A Graph stand-in that records each request's route, `If-Match` and JSON body, and answers an
/// `If-Match: W/"stale"` with Graph's 412.
async fn spawn_patch_recorder() -> (GraphClient, Recorded) {
    use axum::{
        body::Bytes,
        http::{HeaderMap, Method, StatusCode, Uri},
        response::IntoResponse,
        Json, Router,
    };
    use serde_json::json;

    let seen = Recorded::default();
    let log = std::sync::Arc::clone(&seen);
    let app = Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let log = std::sync::Arc::clone(&log);
            async move {
                let route = format!("{method} {}", uri.path());
                let if_match = headers
                    .get("if-match")
                    .map(|v| v.to_str().unwrap().to_string());
                let sent = serde_json::from_slice(&body).unwrap_or_default();
                log.lock()
                    .unwrap()
                    .push((route.clone(), if_match.clone(), sent));
                if if_match.as_deref() == Some("W/\"stale\"") {
                    let error = json!({ "error": {
                        "code": "ErrorIrresolvableConflict",
                        "message": "The change key does not match the current item."
                    } });
                    return (StatusCode::PRECONDITION_FAILED, Json(error)).into_response();
                }
                let reply = match route.as_str() {
                    "GET /v1.0/me/messages/d1" => json!({ "id": "d1", "isDraft": true }),
                    "PATCH /v1.0/me/messages/d1" => json!({ "id": "d1", "@odata.etag": "W/\"m3\"" }),
                    "GET /v1.0/me/events/e1" => json!({
                        "id": "e1",
                        "isOnlineMeeting": true,
                        "start": { "dateTime": "2026-12-10T09:00:00.0000000", "timeZone": "UTC" },
                        "end": { "dateTime": "2026-12-10T10:00:00.0000000", "timeZone": "UTC" },
                        "body": { "contentType": "html", "content": "<html><body><p>Old agenda</p><div>________________________________<br>Microsoft Teams meeting<br><a href=\"https://teams.microsoft.com/l/meetup-join/abc\">Join the meeting now</a></div></body></html>" }
                    }),
                    "PATCH /v1.0/me/events/e1" => {
                        json!({ "id": "e1", "@odata.etag": "W/\"e3\"", "subject": "Moved" })
                    }
                    "PATCH /v1.0/me/todo/lists/L1/tasks/t1" => {
                        json!({ "id": "t1", "@odata.etag": "W/\"t3\"", "title": "Done" })
                    }
                    _ => return StatusCode::NOT_FOUND.into_response(),
                };
                Json(reply).into_response()
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (test_graph_client(&format!("http://{addr}/v1.0")), seen)
}

#[tokio::test]
async fn draft_event_and_task_edits_send_if_match_verbatim_and_surface_412() {
    use crate::graph::calendar::CalendarEventEdit;

    let (client, seen) = spawn_patch_recorder().await;
    let event_edit = |etag| CalendarEventEdit {
        subject: Some("Moved"),
        if_match: etag,
        ..CalendarEventEdit::default()
    };

    client
        .edit_mail_draft("d1", Some("Subject"), None, false, Some("W/\"m2\""))
        .await
        .unwrap();
    let event = client
        .edit_calendar_event("e1", &event_edit(Some("W/\"e2\"")))
        .await
        .unwrap();
    assert_eq!(event.etag.as_deref(), Some("W/\"e3\""));
    let task = client
        .edit_todo_task("L1", "t1", Some("Done"), None, Some("W/\"t2\""))
        .await
        .unwrap();
    assert_eq!(task.etag.as_deref(), Some("W/\"t3\""));
    client
        .edit_mail_draft("d1", Some("Subject"), None, false, None)
        .await
        .unwrap();

    let patches = |seen: &Recorded| -> Vec<(String, Option<String>)> {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(route, _, _)| route.starts_with("PATCH"))
            .map(|(route, etag, _)| (route.clone(), etag.clone()))
            .collect()
    };
    let etag = |s: &str| Some(s.to_string());
    assert_eq!(
        patches(&seen),
        vec![
            ("PATCH /v1.0/me/messages/d1".to_string(), etag("W/\"m2\"")),
            ("PATCH /v1.0/me/events/e1".to_string(), etag("W/\"e2\"")),
            (
                "PATCH /v1.0/me/todo/lists/L1/tasks/t1".to_string(),
                etag("W/\"t2\"")
            ),
            ("PATCH /v1.0/me/messages/d1".to_string(), None),
        ]
    );

    // A stale etag is reported as a failed precondition, and the edit is not retried without it.
    let stale = Some("W/\"stale\"");
    let errors = [
        client
            .edit_mail_draft("d1", Some("Subject"), None, false, stale)
            .await
            .unwrap_err(),
        client
            .edit_calendar_event("e1", &event_edit(stale))
            .await
            .unwrap_err(),
        client
            .edit_todo_task("L1", "t1", Some("Done"), None, stale)
            .await
            .unwrap_err(),
    ];
    for err in &errors {
        assert_eq!(
            crate::cli::error_code(err),
            "precondition_failed",
            "{err:#}"
        );
    }
    let after = patches(&seen);
    assert_eq!(after.len(), 7);
    assert!(after[4..].iter().all(|(_, sent)| sent.as_deref() == stale));
}

#[tokio::test]
async fn event_body_edit_keeps_the_online_meeting_join_block() {
    use crate::graph::calendar::CalendarEventEdit;

    let (client, seen) = spawn_patch_recorder().await;
    let edit = CalendarEventEdit {
        body_html: Some("<p>New agenda</p>"),
        location: Some("Room 1"),
        ..CalendarEventEdit::default()
    };
    client.edit_calendar_event("e1", &edit).await.unwrap();

    let seen = seen.lock().unwrap();
    let (_, if_match, sent) = seen
        .iter()
        .find(|(route, _, _)| route == "PATCH /v1.0/me/events/e1")
        .unwrap();
    assert_eq!(*if_match, None);
    assert_eq!(sent["location"]["displayName"], "Room 1");
    let html = sent["body"]["content"].as_str().unwrap();
    assert!(html.contains("<p>New agenda</p>"), "{html}");
    assert!(html.contains("meetup-join/abc"), "join link kept: {html}");
    assert!(!html.contains("Old agenda"), "{html}");
}
