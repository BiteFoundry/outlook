//! Microsoft Graph v1.0 Outlook Calendar operations (`/me/calendarView`, `/me/events`, RSVP, Teams online meetings).

#[cfg(test)]
mod tests;
mod time;
mod wire;

use std::borrow::Cow;

use anyhow::{bail, Context, Result};

use super::{
    client::{GraphDeltaPage, GraphListPage},
    GraphClient,
};
use crate::models::{CalendarEvent, EventRsvpAction, OutgoingEvent};

pub(crate) use time::{normalize_graph_event_time, resolve_new_event_times, CalendarEditTime};
use wire::{build_event_payload, GraphCalendarEvent};

/// Fields an event edit changes; `None` leaves a field as it is.
#[derive(Clone, Copy, Default)]
pub(crate) struct CalendarEventEdit<'a> {
    pub subject: Option<&'a str>,
    pub start: Option<&'a CalendarEditTime>,
    pub end: Option<&'a CalendarEditTime>,
    pub location: Option<&'a str>,
    pub body_html: Option<&'a str>,
    /// `@odata.etag` sent verbatim as `If-Match`.
    pub if_match: Option<&'a str>,
}

impl CalendarEventEdit<'_> {
    /// `true` when the edit would change nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.subject.is_none()
            && self.start.is_none()
            && self.end.is_none()
            && self.location.is_none()
            && self.body_html.is_none()
    }
}

/// Allows `GraphClient::respond_calendar_event` to accept either `EventRsvpAction` or `&str` / `String`.
pub trait IntoEventRsvp {
    fn into_rsvp_str(self) -> Cow<'static, str>;
}

impl IntoEventRsvp for EventRsvpAction {
    fn into_rsvp_str(self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_graph_endpoint())
    }
}

impl IntoEventRsvp for &EventRsvpAction {
    fn into_rsvp_str(self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_graph_endpoint())
    }
}

impl IntoEventRsvp for &str {
    fn into_rsvp_str(self) -> Cow<'static, str> {
        Cow::Owned(self.to_string())
    }
}

impl IntoEventRsvp for String {
    fn into_rsvp_str(self) -> Cow<'static, str> {
        Cow::Owned(self)
    }
}

impl IntoEventRsvp for &String {
    fn into_rsvp_str(self) -> Cow<'static, str> {
        Cow::Owned(self.clone())
    }
}

impl GraphClient {
    pub async fn list_calendar_view(
        &self,
        start_iso: &str,
        end_iso: &str,
        limit: usize,
    ) -> Result<Vec<CalendarEvent>> {
        let (events, _) = self
            .list_calendar_view_complete(start_iso, end_iso, limit)
            .await?;
        Ok(events)
    }

    pub async fn list_calendar_view_complete(
        &self,
        start_iso: &str,
        end_iso: &str,
        limit: usize,
    ) -> Result<(Vec<CalendarEvent>, bool)> {
        if limit == 0 {
            return Ok((Vec::new(), false));
        }
        let top = limit.min(100);
        let mut next_url = Some(format!(
            "/me/calendarView?startDateTime={}&endDateTime={}&$top={top}&$orderby=start/dateTime asc",
            urlencoding::encode(start_iso.trim()),
            urlencoding::encode(end_iso.trim()),
        ));
        let mut events = Vec::new();
        let headers = [("Prefer", "outlook.timezone=\"UTC\"")];

        while let Some(url) = next_url {
            let page: GraphListPage<GraphCalendarEvent> =
                self.get_json_with_headers(&url, &headers).await?;
            let page_has_more = page.next_link.is_some();
            let total_in_page = page.value.len();
            for (idx, raw) in page.value.into_iter().enumerate() {
                events.push(CalendarEvent::from(raw));
                if events.len() >= limit {
                    let reached_end = !page_has_more && idx + 1 >= total_in_page;
                    return Ok((events, reached_end));
                }
            }
            next_url = page.next_link;
        }

        Ok((events, true))
    }

    pub async fn delta_calendar_view(
        &self,
        start_iso: &str,
        end_iso: &str,
        delta_link: Option<&str>,
    ) -> Result<(Vec<CalendarEvent>, Vec<String>, Option<String>)> {
        let initial_url = match delta_link.map(str::trim).filter(|s| !s.is_empty()) {
            Some(link) => link.to_string(),
            None => format!(
                "/me/calendarView/delta?startDateTime={}&endDateTime={}",
                urlencoding::encode(start_iso.trim()),
                urlencoding::encode(end_iso.trim()),
            ),
        };

        let headers = [("Prefer", "outlook.timezone=\"UTC\", odata.maxpagesize=50")];
        let mut seen_urls = std::collections::HashSet::new();
        seen_urls.insert(super::mail::canonical_pagination_key(&initial_url).to_string());
        let mut next_url = Some(initial_url);
        let mut upserted = Vec::new();
        let mut removed_ids = Vec::new();
        let mut new_delta_link = None;

        while let Some(url) = next_url {
            let page: GraphDeltaPage<serde_json::Value> =
                self.get_json_with_headers(&url, &headers).await?;
            for val in page.value {
                if val.get("@removed").is_some() {
                    if let Some(id) = val.get("id").and_then(|v| v.as_str()) {
                        removed_ids.push(id.to_string());
                    }
                } else {
                    let raw: GraphCalendarEvent = serde_json::from_value(val)
                        .context("Failed to deserialize Graph calendar delta item")?;
                    upserted.push(CalendarEvent::from(raw));
                }
            }
            if let Some(dlink) = page
                .delta_link
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                new_delta_link = Some(dlink);
                break;
            }
            next_url = match page
                .next_link
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                Some(next) => {
                    let key = super::mail::canonical_pagination_key(&next).to_string();
                    if !seen_urls.insert(key) {
                        bail!(
                            "Cyclic or repeated @odata.nextLink detected during calendar delta sync: {next}"
                        );
                    }
                    Some(next)
                }
                None => None,
            };
        }

        Ok((upserted, removed_ids, new_delta_link))
    }

    pub async fn get_calendar_event(&self, event_id: &str) -> Result<CalendarEvent> {
        let path = format!("/me/events/{}", urlencoding::encode(event_id.trim()));
        let headers = [("Prefer", "outlook.timezone=\"UTC\"")];
        let raw: GraphCalendarEvent = self.get_json_with_headers(&path, &headers).await?;
        Ok(CalendarEvent::from(raw))
    }

    pub async fn create_calendar_event(&self, event: &OutgoingEvent) -> Result<CalendarEvent> {
        let payload = build_event_payload(event);
        let created: GraphCalendarEvent = self.post_json("/me/events", &payload).await?;
        Ok(CalendarEvent::from(created))
    }

    pub async fn update_calendar_event(
        &self,
        event_id: &str,
        event: &OutgoingEvent,
    ) -> Result<CalendarEvent> {
        let payload = build_event_payload(event);
        self.patch_calendar_event(event_id, &payload, None).await
    }

    pub(crate) async fn edit_calendar_event(
        &self,
        event_id: &str,
        edit: &CalendarEventEdit<'_>,
    ) -> Result<CalendarEvent> {
        if edit.is_empty() {
            bail!("Provide an event subject, start, end, location, or body to update.");
        }
        let mut payload = serde_json::json!({});
        if let Some(subject) = edit.subject {
            payload["subject"] = serde_json::json!(subject);
        }
        if let Some(location) = edit.location {
            payload["location"] = serde_json::json!({ "displayName": location });
        }
        let (start, end) = (edit.start, edit.end);
        if start.is_some() || end.is_some() || edit.body_html.is_some() {
            let body_fields = edit.body_html.map_or("", |_| ",isOnlineMeeting,body");
            let path = format!("/me/events/{}?$select=id,start,end,isAllDay,type,originalStartTimeZone,originalEndTimeZone{body_fields}",
                urlencoding::encode(event_id.trim()));
            let current: GraphCalendarEvent = self.get_json(&path).await?;
            if let Some(start) = start {
                payload["start"] = start.graph_value(&current, true)?;
            }
            if let Some(end) = end {
                payload["end"] = end.graph_value(&current, false)?;
            }
            if start.is_some()
                && end.is_some()
                && payload["start"]["timeZone"] == payload["end"]["timeZone"]
                && payload["start"]["dateTime"].as_str() >= payload["end"]["dateTime"].as_str()
            {
                bail!("Event end must be after start.");
            }
            if let Some(html) = edit.body_html {
                payload["body"] = serde_json::json!({
                    "contentType": "HTML",
                    "content": current.body_keeping_join_info(html),
                });
            }
        }
        self.patch_calendar_event(event_id, &payload, edit.if_match)
            .await
    }

    async fn patch_calendar_event(
        &self,
        event_id: &str,
        payload: &serde_json::Value,
        if_match: Option<&str>,
    ) -> Result<CalendarEvent> {
        let path = format!("/me/events/{}", urlencoding::encode(event_id.trim()));
        let updated: Option<GraphCalendarEvent> =
            self.patch_json_optional(&path, payload, if_match).await?;
        match updated {
            Some(ev) => Ok(CalendarEvent::from(ev)),
            None => self.get_calendar_event(event_id).await,
        }
    }

    pub async fn delete_calendar_event(&self, event_id: &str) -> Result<()> {
        let path = format!("/me/events/{}", urlencoding::encode(event_id.trim()));
        self.delete_req(&path).await
    }

    /// Responds to a calendar invitation (`EventRsvpAction` or `"accept"` / `"tentative"` / `"decline"`).
    pub async fn respond_calendar_event(
        &self,
        event_id: &str,
        response: impl IntoEventRsvp,
        comment: Option<&str>,
    ) -> Result<()> {
        let raw_response = response.into_rsvp_str();
        let endpoint = match raw_response.trim().to_ascii_lowercase().as_str() {
            "accept" | "accepted" => "accept",
            "tentative" | "tentativelyaccept" | "tentativelyaccepted" => "tentativelyAccept",
            "decline" | "declined" => "decline",
            other => {
                bail!("Unsupported calendar RSVP response '{other}' (expected accept, tentative, or decline)")
            }
        };
        let path = format!(
            "/me/events/{}/{endpoint}",
            urlencoding::encode(event_id.trim())
        );
        let body = serde_json::json!({
            "comment": comment.unwrap_or(""),
            "sendResponse": true,
        });
        self.post_json_empty(&path, &body).await
    }
}
