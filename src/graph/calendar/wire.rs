use chrono::DateTime;
use serde::Deserialize;

use super::time::{is_utc_zone, normalize_graph_event_time};
use crate::{
    graph::mail::{
        extract_teams_meetup_url, normalize_outlook_body, GraphEmailAddress, GraphOutlookBody,
        GraphRecipient,
    },
    models::{CalendarEvent, EventAttendee, OutgoingEvent},
};

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphDateTimeTimeZone {
    #[serde(rename = "dateTime", default)]
    pub(super) date_time: Option<String>,
    #[serde(rename = "timeZone", default)]
    pub(super) time_zone: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphLocation {
    #[serde(rename = "displayName", default)]
    display_name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphResponseStatus {
    #[serde(default)]
    response: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphAttendee {
    #[serde(rename = "emailAddress", default)]
    email_address: Option<GraphEmailAddress>,
    #[serde(rename = "type", default)]
    attendee_type: Option<String>,
    #[serde(default)]
    status: Option<GraphResponseStatus>,
}

impl GraphAttendee {
    fn into_event_attendee(self) -> Option<EventAttendee> {
        let ea = self.email_address?;
        let address = ea.address?.trim().to_string();
        if address.is_empty() {
            return None;
        }
        let name = ea
            .name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Some(EventAttendee {
            name,
            address,
            attendee_type: self
                .attendee_type
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "required".to_string()),
            response_status: self
                .status
                .and_then(|s| s.response)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "none".to_string()),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphOnlineMeetingInfo {
    #[serde(rename = "joinUrl", default)]
    join_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GraphCalendarEvent {
    #[serde(default)]
    id: String,
    #[serde(rename = "@odata.etag", default)]
    etag: Option<String>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    pub(super) start: Option<GraphDateTimeTimeZone>,
    #[serde(default)]
    pub(super) end: Option<GraphDateTimeTimeZone>,
    #[serde(rename = "isAllDay", default)]
    pub(super) is_all_day: Option<bool>,
    #[serde(rename = "type", default)]
    pub(super) event_type: Option<String>,
    #[serde(rename = "originalStartTimeZone", default)]
    pub(super) original_start_zone: Option<String>,
    #[serde(rename = "originalEndTimeZone", default)]
    pub(super) original_end_zone: Option<String>,
    #[serde(default)]
    location: Option<GraphLocation>,
    #[serde(default)]
    organizer: Option<GraphRecipient>,
    #[serde(default)]
    attendees: Vec<GraphAttendee>,
    #[serde(rename = "responseStatus", default)]
    response_status: Option<GraphResponseStatus>,
    #[serde(rename = "isOnlineMeeting", default)]
    is_online_meeting: Option<bool>,
    #[serde(rename = "onlineMeeting", default)]
    online_meeting: Option<GraphOnlineMeetingInfo>,
    #[serde(rename = "onlineMeetingUrl", default)]
    online_meeting_url: Option<String>,
    #[serde(rename = "bodyPreview", default)]
    body_preview: Option<String>,
    #[serde(default)]
    body: Option<GraphOutlookBody>,
    #[serde(rename = "isCancelled", default)]
    is_cancelled: Option<bool>,
    #[serde(rename = "webLink", default)]
    web_link: Option<String>,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(rename = "showAs", default)]
    show_as: Option<String>,
    #[serde(default)]
    sensitivity: Option<String>,
    #[serde(rename = "hasAttachments", default)]
    has_attachments: Option<bool>,
    #[serde(default)]
    recurrence: Option<serde_json::Value>,
    #[serde(rename = "seriesMasterId", default)]
    series_master_id: Option<String>,
}

/// Teams fences an online meeting's join block with a line of underscores.
const JOIN_BLOCK_FENCE: &str = "________________";

impl GraphCalendarEvent {
    /// `new_html` followed by the join block of an online meeting's current body, which a body
    /// PATCH would otherwise drop.
    pub(super) fn body_keeping_join_info(&self, new_html: &str) -> String {
        let old = self
            .body
            .as_ref()
            .and_then(|b| b.content.as_deref())
            .unwrap_or_default();
        let keep = self.is_online_meeting == Some(true) && !new_html.contains(JOIN_BLOCK_FENCE);
        let Some(fence) = old.find(JOIN_BLOCK_FENCE).filter(|_| keep) else {
            return new_html.to_string();
        };
        // Start at the <div> that wraps the fence line, when it is still open there.
        let start = old[..fence]
            .rfind("<div")
            .filter(|&div| !old[div..fence].contains("</div>"))
            .unwrap_or(fence);
        crate::graph::mail::splice_body_before(old, start, new_html)
    }
}

impl From<GraphCalendarEvent> for CalendarEvent {
    fn from(raw: GraphCalendarEvent) -> Self {
        let preview = raw.body_preview.unwrap_or_default();
        let (body_html, body_plain) = normalize_outlook_body(raw.body.as_ref(), &preview);

        let online_meeting_url = raw
            .online_meeting
            .and_then(|m| m.join_url)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                raw.online_meeting_url
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| extract_teams_meetup_url(&body_html))
            .or_else(|| extract_teams_meetup_url(&body_plain));

        let is_online_meeting =
            raw.is_online_meeting.unwrap_or(false) || online_meeting_url.is_some();

        let is_all_day = raw.is_all_day.unwrap_or(false);
        let endpoint_iso = |endpoint: Option<&GraphDateTimeTimeZone>| {
            let Some(endpoint) = endpoint else {
                return String::new();
            };
            let value = endpoint.date_time.as_deref().unwrap_or_default();
            normalize_graph_event_time(
                value,
                endpoint.time_zone.as_deref().unwrap_or_default(),
                is_all_day,
            )
        };
        let start_iso = endpoint_iso(raw.start.as_ref());
        let end_iso = endpoint_iso(raw.end.as_ref());
        let time_zone = raw
            .start
            .as_ref()
            .and_then(|s| s.time_zone.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "UTC".to_string());

        let (organizer_name, organizer_email) =
            match raw.organizer.and_then(GraphRecipient::into_email_recipient) {
                Some(r) => (r.name, Some(r.address)),
                None => (None, None),
            };

        let categories: Vec<String> = raw
            .categories
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let show_as = raw
            .show_as
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let sensitivity = raw
            .sensitivity
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let event_type = raw
            .event_type
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let has_attachments = raw.has_attachments.unwrap_or(false);
        let recurrence = raw.recurrence.filter(|v| !v.is_null());
        let is_recurring = recurrence.is_some()
            || matches!(
                event_type.as_deref(),
                Some("seriesMaster" | "occurrence" | "exception")
            )
            || raw
                .series_master_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());

        Self {
            id: raw.id,
            etag: raw.etag,
            subject: raw.subject.unwrap_or_default(),
            start_iso,
            end_iso,
            time_zone,
            is_all_day,
            location: raw
                .location
                .and_then(|l| l.display_name)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            organizer_name,
            organizer_email,
            attendees: raw
                .attendees
                .into_iter()
                .filter_map(GraphAttendee::into_event_attendee)
                .collect(),
            response_status: raw
                .response_status
                .and_then(|s| s.response)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "none".to_string()),
            is_online_meeting,
            online_meeting_url,
            body_html,
            body_plain,
            is_cancelled: raw.is_cancelled.unwrap_or(false),
            web_link: raw.web_link.filter(|s| !s.trim().is_empty()),
            categories,
            show_as,
            sensitivity,
            event_type,
            has_attachments,
            is_recurring,
            recurrence,
        }
    }
}

pub(super) fn build_event_payload(event: &OutgoingEvent) -> serde_json::Value {
    let tz = event
        .time_zone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("UTC");
    debug_assert!(
        is_utc_zone(tz)
            || [&event.start_iso, &event.end_iso]
                .iter()
                .all(|value| DateTime::parse_from_rfc3339(value).is_err()),
        "an offset-suffixed dateTime must only be paired with the UTC time zone"
    );

    let mut payload = serde_json::json!({
        "subject": event.subject,
        "start": {
            "dateTime": event.start_iso,
            "timeZone": tz,
        },
        "end": {
            "dateTime": event.end_iso,
            "timeZone": tz,
        },
        "isAllDay": event.is_all_day,
    });

    if let Some(loc) = event
        .location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload["location"] = serde_json::json!({ "displayName": loc });
    }

    if let Some(body_html) = event.body_html.as_deref().filter(|s| !s.trim().is_empty()) {
        payload["body"] = serde_json::json!({
            "contentType": "HTML",
            "content": body_html,
        });
    }

    let attendees: Vec<serde_json::Value> = event
        .attendees
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|addr| {
            serde_json::json!({
                "emailAddress": { "address": addr },
                "type": "required",
            })
        })
        .collect();
    if !attendees.is_empty() {
        payload["attendees"] = serde_json::Value::Array(attendees);
    }

    if event.is_online_meeting {
        payload["isOnlineMeeting"] = serde_json::Value::Bool(true);
        payload["onlineMeetingProvider"] =
            serde_json::Value::String("teamsForBusiness".to_string());
    }

    payload
}
