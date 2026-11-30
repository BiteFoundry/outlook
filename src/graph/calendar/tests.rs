use super::*;
use crate::graph::mail::tests::test_graph_client;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[test]
fn normalize_graph_event_time_makes_utc_explicit_only_for_timed_utc_values() {
    for (raw, zone, all_day, expected) in [
        (
            "2026-11-23T05:00:00.0000000",
            "UTC",
            false,
            "2026-11-23T05:00:00Z",
        ),
        ("2026-11-23T05:00:00", "utc", false, "2026-11-23T05:00:00Z"),
        (
            "2026-11-23T05:00:00.0000000",
            "Etc/UTC",
            false,
            "2026-11-23T05:00:00Z",
        ),
        (
            "2026-11-23T05:00:00.5000000",
            "",
            false,
            "2026-11-23T05:00:00.500Z",
        ),
        ("2026-11-19T10:00:00Z", "UTC", false, "2026-11-19T10:00:00Z"),
        (
            "2026-11-19T19:00:00+09:00",
            "UTC",
            false,
            "2026-11-19T19:00:00+09:00",
        ),
        (
            "2026-11-23T09:00:00.0000000",
            "Pacific Standard Time",
            false,
            "2026-11-23T09:00:00.0000000",
        ),
        (
            "2026-11-23T00:00:00.0000000",
            "UTC",
            true,
            "2026-11-23T00:00:00.0000000",
        ),
        ("", "UTC", false, ""),
        ("not a time", "UTC", false, "not a time"),
    ] {
        assert_eq!(
            normalize_graph_event_time(raw, zone, all_day),
            expected,
            "raw={raw:?} zone={zone:?} all_day={all_day}"
        );
    }
}

#[test]
fn graph_event_conversion_normalizes_offsetless_utc_wire_format() {
    let timed: GraphCalendarEvent = serde_json::from_value(serde_json::json!({
        "id": "timed",
        "start": { "dateTime": "2026-11-23T05:00:00.0000000", "timeZone": "UTC" },
        "end": { "dateTime": "2026-11-23T06:00:00.0000000", "timeZone": "UTC" },
        "isAllDay": false
    }))
    .unwrap();
    let timed = CalendarEvent::from(timed);
    assert_eq!(timed.start_iso, "2026-11-23T05:00:00Z");
    assert_eq!(timed.end_iso, "2026-11-23T06:00:00Z");
    assert_eq!(timed.time_zone, "UTC");

    let all_day: GraphCalendarEvent = serde_json::from_value(serde_json::json!({
        "id": "all-day",
        "start": { "dateTime": "2026-11-23T00:00:00.0000000", "timeZone": "UTC" },
        "end": { "dateTime": "2026-11-24T00:00:00.0000000", "timeZone": "UTC" },
        "isAllDay": true
    }))
    .unwrap();
    let all_day = CalendarEvent::from(all_day);
    assert!(all_day.is_all_day);
    assert_eq!(all_day.start_iso, "2026-11-23T00:00:00.0000000");
    assert_eq!(all_day.end_iso, "2026-11-24T00:00:00.0000000");

    let zoned: GraphCalendarEvent = serde_json::from_value(serde_json::json!({
        "id": "zoned",
        "start": { "dateTime": "2026-11-23T09:00:00.0000000", "timeZone": "Asia/Seoul" },
        "end": { "dateTime": "2026-11-23T10:00:00.0000000", "timeZone": "Asia/Seoul" }
    }))
    .unwrap();
    assert_eq!(
        CalendarEvent::from(zoned).start_iso,
        "2026-11-23T09:00:00.0000000"
    );
}

#[test]
fn new_event_times_follow_the_create_contract() {
    let s = |v: &str| v.to_string();

    // All-day: floating midnights in the requested zone.
    assert_eq!(
        resolve_new_event_times("2026-11-23", "2026-11-24", true, Some("Asia/Seoul")).unwrap(),
        (
            s("2026-11-23T00:00:00"),
            s("2026-11-24T00:00:00"),
            Some(s("Asia/Seoul"))
        )
    );
    // All-day without a zone: still floating midnights, in a non-empty default zone.
    let (start, end, zone) =
        resolve_new_event_times("2026-11-23", "2026-11-25", true, None).unwrap();
    assert_eq!(
        (start.as_str(), end.as_str()),
        ("2026-11-23T00:00:00", "2026-11-25T00:00:00")
    );
    assert!(zone.is_some_and(|zone| !zone.trim().is_empty()));
    let (_, _, blank_zone) =
        resolve_new_event_times("2026-11-23", "2026-11-24", true, Some("  ")).unwrap();
    assert!(blank_zone.is_some_and(|zone| !zone.trim().is_empty()));

    // All-day validation happens before any network call.
    let same_day = resolve_new_event_times("2026-11-23", "2026-11-23", true, None).unwrap_err();
    assert!(same_day.to_string().contains("2026-11-24"), "{same_day}");
    assert!(resolve_new_event_times("2026-11-24", "2026-11-23", true, None).is_err());
    for (start, end) in [
        ("2026-11-23 09:00", "2026-11-24"),
        ("2026-11-23", "2026-11-24T00:00:00Z"),
        ("2026-11-23T00:00:00+09:00", "2026-11-24T00:00:00+09:00"),
    ] {
        let err = resolve_new_event_times(start, end, true, Some("Asia/Seoul")).unwrap_err();
        assert!(err.to_string().contains("YYYY-MM-DD"), "{err}");
    }

    // Timed wall clock + zone: sent unconverted, read in that zone.
    for (start, end) in [
        ("2026-11-23 09:00", "2026-11-23 10:00"),
        ("2026-11-23T09:00", "2026-11-23T10:00:00"),
        ("2026-11-23_09:00:00", "2026-11-23_10:00"),
    ] {
        assert_eq!(
            resolve_new_event_times(start, end, false, Some("Asia/Seoul")).unwrap(),
            (
                s("2026-11-23T09:00:00"),
                s("2026-11-23T10:00:00"),
                Some(s("Asia/Seoul"))
            )
        );
    }

    // Timed RFC3339 + zone: exact instant in UTC; the zone is not sent alongside a `Z` value.
    assert_eq!(
        resolve_new_event_times(
            "2026-11-23T09:00:00+09:00",
            "2026-11-23T10:00:00+09:00",
            false,
            Some("Asia/Seoul")
        )
        .unwrap(),
        (
            s("2026-11-23T00:00:00Z"),
            s("2026-11-23T01:00:00Z"),
            Some(s("UTC"))
        )
    );
    assert!(resolve_new_event_times(
        "2026-11-23 09:00",
        "2026-11-23T10:00:00+09:00",
        false,
        Some("Asia/Seoul")
    )
    .is_err());

    // Timed without a zone: identical to the 0.3.0 path.
    for (start, end) in [
        ("2026-11-23T09:00:00+09:00", "2026-11-23T10:00:00Z"),
        ("2026-11-23 09:00", "2026-11-23 10:00:30"),
        ("2026-11-23", "2026-11-24"),
    ] {
        assert_eq!(
            resolve_new_event_times(start, end, false, None).unwrap(),
            (
                crate::cli::normalize_datetime_iso(start).unwrap(),
                crate::cli::normalize_datetime_iso(end).unwrap(),
                None
            )
        );
    }
    assert!(resolve_new_event_times("nonsense", "2026-11-24", false, None).is_err());
}

#[test]
fn all_day_payload_sends_midnight_boundaries_in_the_event_zone() {
    let (start_iso, end_iso, time_zone) =
        resolve_new_event_times("2026-11-23", "2026-11-24", true, Some("Asia/Seoul")).unwrap();
    let payload = build_event_payload(&OutgoingEvent {
        subject: "PTO".into(),
        start_iso,
        end_iso,
        time_zone,
        is_all_day: true,
        ..Default::default()
    });
    assert_eq!(
        payload,
        serde_json::json!({
            "subject": "PTO",
            "start": { "dateTime": "2026-11-23T00:00:00", "timeZone": "Asia/Seoul" },
            "end": { "dateTime": "2026-11-24T00:00:00", "timeZone": "Asia/Seoul" },
            "isAllDay": true
        })
    );
}

#[test]
fn edit_times_keep_series_zone_and_encode_instants_and_dates() {
    let mut event: GraphCalendarEvent = serde_json::from_value(serde_json::json!({
        "type": "seriesMaster", "isAllDay": false,
        "originalStartTimeZone": "Pacific Standard Time",
        "originalEndTimeZone": "Pacific Standard Time",
    }))
    .unwrap();
    let local = CalendarEditTime::parse("2026-11-23T09:00").unwrap();
    assert_eq!(
        local.graph_value(&event, true).unwrap(),
        serde_json::json!({
            "dateTime": "2026-11-23T09:00:00", "timeZone": "Pacific Standard Time",
        })
    );
    let instant = CalendarEditTime::parse("2026-11-23T09:00:00+09:00").unwrap();
    assert!(instant.graph_value(&event, true).is_err());
    event.event_type = Some("singleInstance".into());
    assert_eq!(
        instant.graph_value(&event, true).unwrap(),
        serde_json::json!({
            "dateTime": "2026-11-23T00:00:00", "timeZone": "UTC",
        })
    );
    event.is_all_day = Some(true);
    let date = CalendarEditTime::parse("2026-11-24").unwrap();
    assert_eq!(
        date.graph_value(&event, false).unwrap(),
        serde_json::json!({
            "dateTime": "2026-11-24T00:00:00", "timeZone": "Pacific Standard Time",
        })
    );
    assert!(local.graph_value(&event, true).is_err());
}

#[tokio::test]
async fn test_list_calendar_view_and_get_event() {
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
            "/v1.0/me/calendarView",
            get(|State(st): State<ServerState>, headers: HeaderMap, Query(params): Query<HashMap<String, String>>| async move {
                assert_eq!(
                    headers.get("prefer").and_then(|v| v.to_str().ok()),
                    Some("outlook.timezone=\"UTC\"")
                );
                if params.get("page").map(String::as_str) == Some("2") {
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "ev3",
                                "subject": "Body Link Meeting",
                                "start": { "dateTime": "2026-11-16T03:00:00", "timeZone": "UTC" },
                                "end": { "dateTime": "2026-11-16T04:00:00", "timeZone": "UTC" },
                                "body": {
                                    "contentType": "html",
                                    "content": "<p>Join: <a href=\"https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc/0?context=1&amp;anon=true\">Join</a></p>"
                                }
                            }
                        ]
                    }))
                } else {
                    assert!(params.contains_key("startDateTime"));
                    assert!(params.contains_key("endDateTime"));
                    let base = st.base_url.lock().unwrap().clone();
                    Json(serde_json::json!({
                        "value": [
                            {
                                "id": "ev1",
                                "subject": "Sprint Review",
                                "start": { "dateTime": "2026-11-15T10:00:00", "timeZone": "UTC" },
                                "end": { "dateTime": "2026-11-15T11:00:00", "timeZone": "UTC" },
                                "isAllDay": false,
                                "location": { "displayName": "Room A" },
                                "organizer": { "emailAddress": { "name": "Alice", "address": "alice@example.com" } },
                                "attendees": [
                                    {
                                        "emailAddress": { "name": "Bob", "address": "bob@example.com" },
                                        "type": "required",
                                        "status": { "response": "accepted" }
                                    }
                                ],
                                "responseStatus": { "response": "organizer" },
                                "isOnlineMeeting": true,
                                "onlineMeeting": { "joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3a111/0" }
                            },
                            {
                                "id": "ev2",
                                "subject": "Fallback URL Meeting",
                                "start": { "dateTime": "2026-11-15T12:00:00", "timeZone": "UTC" },
                                "end": { "dateTime": "2026-11-15T12:30:00", "timeZone": "UTC" },
                                "onlineMeetingUrl": "https://teams.microsoft.com/l/meetup-join/19%3a222/0"
                            }
                        ],
                        "@odata.nextLink": format!("{base}/v1.0/me/calendarView?page=2")
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/events/{id}",
            get(|AxumPath(id): AxumPath<String>| async move {
                Json(serde_json::json!({
                    "id": id,
                    "subject": "Single Event",
                    "start": { "dateTime": "2026-11-15T14:00:00", "timeZone": "UTC" },
                    "end": { "dateTime": "2026-11-15T15:00:00", "timeZone": "UTC" },
                    "isCancelled": true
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
    let events = client
        .list_calendar_view("2026-11-15T00:00:00Z", "2026-11-17T00:00:00Z", 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].start_iso, "2026-11-15T10:00:00Z");
    assert_eq!(events[0].end_iso, "2026-11-15T11:00:00Z");
    assert_eq!(
        events[0].online_meeting_url.as_deref(),
        Some("https://teams.microsoft.com/l/meetup-join/19%3a111/0")
    );
    assert_eq!(events[0].attendees.len(), 1);
    assert_eq!(
        events[1].online_meeting_url.as_deref(),
        Some("https://teams.microsoft.com/l/meetup-join/19%3a222/0")
    );
    assert!(events[2].is_online_meeting);
    assert_eq!(
        events[2].online_meeting_url.as_deref(),
        Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc/0?context=1&anon=true")
    );

    let single = client.get_calendar_event("ev99").await.unwrap();
    assert_eq!(single.id, "ev99");
    assert!(single.is_cancelled);
}

#[tokio::test]
async fn test_create_update_delete_and_respond_calendar_event() {
    let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
    let rec_clone = recorded.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/events",
            post(|Json(body): Json<serde_json::Value>| async move {
                assert_eq!(body["isOnlineMeeting"], true);
                assert_eq!(body["onlineMeetingProvider"], "teamsForBusiness");
                assert_eq!(body["start"]["timeZone"], "UTC");
                Json(serde_json::json!({
                    "id": "created-ev",
                    "subject": body["subject"],
                    "start": body["start"],
                    "end": body["end"],
                    "isOnlineMeeting": true,
                    "onlineMeeting": { "joinUrl": "https://teams.microsoft.com/l/meetup-join/new" }
                }))
            }),
        )
        .route(
            "/v1.0/me/events/{id}",
            delete(|State(st): State<Arc<Mutex<Vec<String>>>>, AxumPath(id): AxumPath<String>| async move {
                st.lock().unwrap().push(format!("delete:{id}"));
                StatusCode::NO_CONTENT
            })
            .patch(|State(st): State<Arc<Mutex<Vec<String>>>>, AxumPath(id): AxumPath<String>, Json(body): Json<serde_json::Value>| async move {
                st.lock().unwrap().push(format!("patch:{id}:{}", body["subject"].as_str().unwrap_or("")));
                Json(serde_json::json!({
                    "id": id,
                    "subject": body["subject"],
                    "start": body["start"],
                    "end": body["end"]
                }))
            }),
        )
        .route(
            "/v1.0/me/events/{id}/{action}",
            post(
                |State(st): State<Arc<Mutex<Vec<String>>>>,
                 AxumPath((id, action)): AxumPath<(String, String)>,
                 Json(body): Json<serde_json::Value>| async move {
                    assert_eq!(body["sendResponse"], true);
                    st.lock()
                        .unwrap()
                        .push(format!("{id}:{action}:{}", body["comment"].as_str().unwrap_or("")));
                    StatusCode::ACCEPTED
                },
            ),
        )
        .with_state(recorded);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let created = client
        .create_calendar_event(&OutgoingEvent {
            subject: "Design Sync".into(),
            start_iso: "2026-11-16T09:00:00".into(),
            end_iso: "2026-11-16T10:00:00".into(),
            time_zone: None,
            is_all_day: false,
            location: Some("Teams".into()),
            body_html: Some("<p>Agenda</p>".into()),
            attendees: vec!["a@example.com".into()],
            is_online_meeting: true,
        })
        .await
        .unwrap();
    assert_eq!(created.id, "created-ev");
    assert!(created.is_online_meeting);

    let updated = client
        .update_calendar_event(
            "created-ev",
            &OutgoingEvent {
                subject: "Design Sync Updated".into(),
                start_iso: "2026-11-16T09:30:00".into(),
                end_iso: "2026-11-16T10:30:00".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.subject, "Design Sync Updated");

    client
        .respond_calendar_event("ev1", EventRsvpAction::Accept, Some("Attending"))
        .await
        .unwrap();
    client
        .respond_calendar_event("ev1", EventRsvpAction::TentativelyAccept, None)
        .await
        .unwrap();
    client
        .respond_calendar_event("ev1", "declined", Some("Conflict"))
        .await
        .unwrap();
    client.delete_calendar_event("ev1").await.unwrap();

    let err = client.respond_calendar_event("ev1", "maybe", None).await;
    assert!(err.is_err());

    let log = rec_clone.lock().unwrap().clone();
    assert_eq!(
        log,
        vec![
            "patch:created-ev:Design Sync Updated",
            "ev1:accept:Attending",
            "ev1:tentativelyAccept:",
            "ev1:decline:Conflict",
            "delete:ev1",
        ]
    );
}

#[tokio::test]
async fn test_delta_calendar_view_pagination_removed_and_incremental_link() {
    #[derive(Clone, Default)]
    struct DeltaState {
        base_url: Arc<Mutex<String>>,
        prefer_headers: Arc<Mutex<Vec<String>>>,
    }
    let state = DeltaState::default();
    let state_check = state.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/calendarView/delta",
            get(
                |State(st): State<DeltaState>,
                 headers: HeaderMap,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let prefer = headers
                        .get("prefer")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    st.prefer_headers.lock().unwrap().push(prefer);
                    let base = st.base_url.lock().unwrap().clone();

                    if params.get("deltatoken").map(String::as_str) == Some("tok2") {
                        Json(serde_json::json!({
                            "value": [
                                { "id": "ev-del-2", "@removed": { "reason": "deleted" } }
                            ],
                            "@odata.deltaLink": format!("{base}/v1.0/me/calendarView/delta?deltatoken=tok3")
                        }))
                    } else if params.get("page").map(String::as_str) == Some("2") {
                        Json(serde_json::json!({
                            "value": [
                                { "id": "ev-del-1", "@removed": { "reason": "deleted" } },
                                {
                                    "id": "ev-2",
                                    "subject": "Page 2 Event",
                                    "start": { "dateTime": "2026-11-16T11:00:00", "timeZone": "UTC" },
                                    "end": { "dateTime": "2026-11-16T12:00:00", "timeZone": "UTC" }
                                }
                            ],
                            "@odata.deltaLink": format!("{base}/v1.0/me/calendarView/delta?deltatoken=tok2")
                        }))
                    } else {
                        assert_eq!(params.get("startDateTime").map(String::as_str), Some("2026-11-15T00:00:00Z"));
                        assert_eq!(params.get("endDateTime").map(String::as_str), Some("2026-11-22T00:00:00Z"));
                        Json(serde_json::json!({
                            "value": [
                                {
                                    "id": "ev-1",
                                    "subject": "Initial Event",
                                    "start": { "dateTime": "2026-11-15T09:00:00", "timeZone": "UTC" },
                                    "end": { "dateTime": "2026-11-15T10:00:00", "timeZone": "UTC" }
                                }
                            ],
                            "@odata.nextLink": format!("{base}/v1.0/me/calendarView/delta?page=2")
                        }))
                    }
                },
            ),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *state.base_url.lock().unwrap() = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = test_graph_client(&format!("http://{addr}/v1.0"));
    let (up1, rem1, dlink1) = client
        .delta_calendar_view("2026-11-15T00:00:00Z", "2026-11-22T00:00:00Z", None)
        .await
        .unwrap();
    assert_eq!(up1.len(), 2);
    assert_eq!(up1[0].id, "ev-1");
    assert_eq!(up1[1].id, "ev-2");
    assert_eq!(rem1, vec!["ev-del-1"]);
    let dlink1 = dlink1.unwrap();
    assert!(dlink1.contains("deltatoken=tok2"));

    let (up2, rem2, dlink2) = client
        .delta_calendar_view(
            "2026-11-15T00:00:00Z",
            "2026-11-22T00:00:00Z",
            Some(&dlink1),
        )
        .await
        .unwrap();
    assert!(up2.is_empty());
    assert_eq!(rem2, vec!["ev-del-2"]);
    assert!(dlink2.unwrap().contains("deltatoken=tok3"));

    let prefers = state_check.prefer_headers.lock().unwrap().clone();
    assert_eq!(
        prefers,
        vec![
            "outlook.timezone=\"UTC\", odata.maxpagesize=50",
            "outlook.timezone=\"UTC\", odata.maxpagesize=50",
            "outlook.timezone=\"UTC\", odata.maxpagesize=50"
        ]
    );
}

#[test]
fn graph_calendar_event_preserves_metadata_and_recurrence_with_backcompat_serde() {
    let raw: GraphCalendarEvent = serde_json::from_value(serde_json::json!({
        "id": "ev-meta-1",
        "subject": "Weekly Staff",
        "start": { "dateTime": "2026-11-20T09:00:00Z", "timeZone": "UTC" },
        "end": { "dateTime": "2026-11-20T10:00:00Z", "timeZone": "UTC" },
        "categories": ["Team", "  ", "Recurring"],
        "showAs": "tentative",
        "sensitivity": "private",
        "type": "seriesMaster",
        "hasAttachments": true,
        "recurrence": {
            "pattern": { "type": "weekly", "interval": 1, "daysOfWeek": ["friday"] },
            "range": { "type": "noEnd", "startDate": "2026-11-20" }
        }
    }))
    .unwrap();
    let ev = CalendarEvent::from(raw);
    assert_eq!(ev.categories, vec!["Team", "Recurring"]);
    assert_eq!(ev.show_as.as_deref(), Some("tentative"));
    assert_eq!(ev.sensitivity.as_deref(), Some("private"));
    assert_eq!(ev.event_type.as_deref(), Some("seriesMaster"));
    assert!(ev.has_attachments);
    assert!(ev.is_recurring);
    assert_eq!(ev.recurrence.as_ref().unwrap()["pattern"]["type"], "weekly");

    // Occurrence without recurrence payload still marks is_recurring = true.
    let occ: GraphCalendarEvent = serde_json::from_value(serde_json::json!({
        "id": "ev-occ-1",
        "subject": "Weekly Staff",
        "type": "occurrence",
        "seriesMasterId": "ev-meta-1"
    }))
    .unwrap();
    let occ_ev = CalendarEvent::from(occ);
    assert!(occ_ev.is_recurring);
    assert_eq!(occ_ev.event_type.as_deref(), Some("occurrence"));
    assert!(occ_ev.recurrence.is_none());

    // Plain single event skips all empty/false/None new fields on serialization (backcompat).
    let plain: GraphCalendarEvent = serde_json::from_value(serde_json::json!({
        "id": "ev-plain",
        "subject": "One-off"
    }))
    .unwrap();
    let plain_ev = CalendarEvent::from(plain);
    assert!(!plain_ev.is_recurring);
    assert!(!plain_ev.has_attachments);
    let serialized = serde_json::to_value(&plain_ev).unwrap();
    for key in [
        "categories",
        "show_as",
        "sensitivity",
        "event_type",
        "has_attachments",
        "is_recurring",
        "recurrence",
    ] {
        assert!(
            serialized.get(key).is_none(),
            "expected {key} to be omitted when default/empty"
        );
    }
}
