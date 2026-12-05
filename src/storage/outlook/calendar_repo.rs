use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};

use super::{bool_to_i32, upsert_sync_cursor_in_tx};
use crate::models::{CalendarEvent, EventAttendee, SyncCursor};

const CALENDAR_SELECT_COLS: &str = "
    id, subject, start_iso, end_iso, time_zone, is_all_day,
    location, organizer_name, organizer_email, attendees_json,
    response_status, is_online_meeting, online_meeting_url,
    body_html, body_plain, is_cancelled, web_link,
    categories_json, show_as, sensitivity, event_type,
    has_attachments, is_recurring, recurrence_json
";

pub fn upsert_calendar_events(conn: &mut Connection, events: &[CalendarEvent]) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_calendar_events_in_tx(&tx, events)?;
    tx.commit()?;
    Ok(())
}

fn upsert_calendar_events_in_tx(tx: &Transaction<'_>, events: &[CalendarEvent]) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO calendar_events (
            id, subject, start_iso, end_iso, time_zone, is_all_day,
            location, organizer_name, organizer_email, attendees_json,
            response_status, is_online_meeting, online_meeting_url,
            body_html, body_plain, is_cancelled, web_link,
            categories_json, show_as, sensitivity, event_type,
            has_attachments, is_recurring, recurrence_json
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10,
            ?11, ?12, ?13,
            ?14, ?15, ?16, ?17,
            ?18, ?19, ?20, ?21,
            ?22, ?23, ?24
        )
        ON CONFLICT(id) DO UPDATE SET
            subject = excluded.subject,
            start_iso = excluded.start_iso,
            end_iso = excluded.end_iso,
            time_zone = excluded.time_zone,
            is_all_day = excluded.is_all_day,
            location = excluded.location,
            organizer_name = excluded.organizer_name,
            organizer_email = excluded.organizer_email,
            attendees_json = excluded.attendees_json,
            response_status = excluded.response_status,
            is_online_meeting = excluded.is_online_meeting,
            online_meeting_url = COALESCE(excluded.online_meeting_url, calendar_events.online_meeting_url),
            body_html = excluded.body_html,
            body_plain = excluded.body_plain,
            is_cancelled = excluded.is_cancelled,
            web_link = COALESCE(excluded.web_link, calendar_events.web_link),
            categories_json = excluded.categories_json,
            show_as = COALESCE(excluded.show_as, calendar_events.show_as),
            sensitivity = COALESCE(excluded.sensitivity, calendar_events.sensitivity),
            event_type = COALESCE(excluded.event_type, calendar_events.event_type),
            has_attachments = excluded.has_attachments,
            is_recurring = excluded.is_recurring,
            recurrence_json = COALESCE(excluded.recurrence_json, calendar_events.recurrence_json)
        ",
    )?;
    for ev in events {
        let attendees_json = serde_json::to_string(&ev.attendees)?;
        let categories_json = serde_json::to_string(&ev.categories)?;
        let recurrence_json = ev
            .recurrence
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        stmt.execute(params![
            ev.id,
            ev.subject,
            ev.start_iso,
            ev.end_iso,
            ev.time_zone,
            bool_to_i32(ev.is_all_day),
            ev.location,
            ev.organizer_name,
            ev.organizer_email,
            attendees_json,
            ev.response_status,
            bool_to_i32(ev.is_online_meeting),
            ev.online_meeting_url,
            ev.body_html,
            ev.body_plain,
            bool_to_i32(ev.is_cancelled),
            ev.web_link,
            categories_json,
            ev.show_as,
            ev.sensitivity,
            ev.event_type,
            bool_to_i32(ev.has_attachments),
            bool_to_i32(ev.is_recurring),
            recurrence_json,
        ])?;
    }
    Ok(())
}

/// Atomically reconciles cached calendar events within `[start_iso, end_iso]` against a
/// complete snapshot from Graph, removing events deleted remotely inside that window.
pub fn replace_calendar_events_in_window(
    conn: &mut Connection,
    start_iso: &str,
    end_iso: &str,
    events: &[CalendarEvent],
) -> Result<usize> {
    let tx = conn.transaction()?;
    let mut deleted = 0usize;
    {
        upsert_calendar_events_in_tx(&tx, events)?;
        let keep: HashSet<&str> = events.iter().map(|e| e.id.as_str()).collect();
        let existing_ids: Vec<String> = {
            let mut sel = tx.prepare_cached(
                "
                SELECT id FROM calendar_events
                WHERE (end_iso >= ?1 OR start_iso >= ?1)
                  AND start_iso <= ?2
                ",
            )?;
            let rows = sel.query_map(params![start_iso, end_iso], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut del = tx.prepare_cached("DELETE FROM calendar_events WHERE id = ?1")?;
        for id in existing_ids {
            if !keep.contains(id.as_str()) {
                del.execute(params![id])?;
                deleted += 1;
            }
        }
    }
    tx.commit()?;
    Ok(deleted)
}

/// Atomically applies a calendar delta (deletions, upserts, optional initial-delta window
/// reconciliation, and sync cursor save) in a single transaction.
pub fn apply_calendar_delta(
    conn: &mut Connection,
    start_iso: &str,
    end_iso: &str,
    events: &[CalendarEvent],
    removed_ids: &[String],
    reconcile_window: bool,
    cursor: &SyncCursor,
) -> Result<bool> {
    let tx = conn.transaction()?;
    let mut changed = !events.is_empty() || !removed_ids.is_empty();
    {
        if !removed_ids.is_empty() {
            let mut del = tx.prepare_cached("DELETE FROM calendar_events WHERE id = ?1")?;
            for id in removed_ids {
                del.execute(params![id])?;
            }
        }
        if !events.is_empty() {
            upsert_calendar_events_in_tx(&tx, events)?;
        }
        if reconcile_window {
            let keep: HashSet<&str> = events.iter().map(|e| e.id.as_str()).collect();
            let existing_ids: Vec<String> = {
                let mut sel = tx.prepare_cached(
                    "
                    SELECT id FROM calendar_events
                    WHERE (end_iso >= ?1 OR start_iso >= ?1)
                      AND start_iso <= ?2
                    ",
                )?;
                let rows = sel.query_map(params![start_iso, end_iso], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut del = tx.prepare_cached("DELETE FROM calendar_events WHERE id = ?1")?;
            for id in existing_ids {
                if !keep.contains(id.as_str()) {
                    del.execute(params![id])?;
                    changed = true;
                }
            }
        }
        upsert_sync_cursor_in_tx(&tx, cursor)?;
    }
    tx.commit()?;
    Ok(changed)
}

pub fn list_calendar_events(
    conn: &Connection,
    start_iso: Option<&str>,
    end_iso: Option<&str>,
    limit: usize,
) -> Result<Vec<CalendarEvent>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let start = start_iso.map(str::trim).filter(|s| !s.is_empty());
    let end = end_iso.map(str::trim).filter(|s| !s.is_empty());

    match (start, end) {
        (Some(s), Some(e)) => {
            let sql = format!(
                "SELECT {CALENDAR_SELECT_COLS} FROM calendar_events WHERE (end_iso >= ?1 OR start_iso >= ?1) AND start_iso <= ?2 ORDER BY start_iso ASC, id ASC LIMIT ?3"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params![s, e, limit as i64], map_calendar_event_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        (Some(s), None) => {
            let sql = format!(
                "SELECT {CALENDAR_SELECT_COLS} FROM calendar_events WHERE end_iso >= ?1 OR start_iso >= ?1 ORDER BY start_iso ASC, id ASC LIMIT ?2"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params![s, limit as i64], map_calendar_event_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        (None, Some(e)) => {
            let sql = format!(
                "SELECT {CALENDAR_SELECT_COLS} FROM calendar_events WHERE start_iso <= ?1 ORDER BY start_iso ASC, id ASC LIMIT ?2"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params![e, limit as i64], map_calendar_event_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        (None, None) => {
            let sql = format!(
                "SELECT {CALENDAR_SELECT_COLS} FROM calendar_events ORDER BY start_iso ASC, id ASC LIMIT ?1"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params![limit as i64], map_calendar_event_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
    }
}

pub fn get_calendar_event(conn: &Connection, event_id: &str) -> Result<Option<CalendarEvent>> {
    let sql = format!("SELECT {CALENDAR_SELECT_COLS} FROM calendar_events WHERE id = ?1");
    let mut stmt = conn.prepare_cached(&sql)?;
    stmt.query_row(params![event_id], map_calendar_event_row)
        .optional()
        .map_err(Into::into)
}

pub fn update_event_response_local(
    conn: &Connection,
    event_id: &str,
    response_status: &str,
) -> Result<()> {
    let mut stmt =
        conn.prepare_cached("UPDATE calendar_events SET response_status = ?2 WHERE id = ?1")?;
    stmt.execute(params![event_id, response_status])?;
    Ok(())
}

pub fn delete_calendar_event(conn: &Connection, event_id: &str) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM calendar_events WHERE id = ?1")?;
    stmt.execute(params![event_id])?;
    Ok(())
}

pub fn delete_calendar_events_by_ids(conn: &mut Connection, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached("DELETE FROM calendar_events WHERE id = ?1")?;
        for id in ids {
            stmt.execute(params![id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn map_calendar_event_row(row: &Row<'_>) -> rusqlite::Result<CalendarEvent> {
    let is_all_day_int: i32 = row.get(5)?;
    let attendees_json: String = row.get(9)?;
    let is_online_int: i32 = row.get(11)?;
    let is_cancelled_int: i32 = row.get(15)?;
    let categories_json: String = row.get(17)?;
    let has_attachments_int: i32 = row.get(21)?;
    let is_recurring_int: i32 = row.get(22)?;
    let recurrence_json: Option<String> = row.get(23)?;
    let attendees: Vec<EventAttendee> = serde_json::from_str(&attendees_json).unwrap_or_default();
    let categories: Vec<String> = serde_json::from_str(&categories_json).unwrap_or_default();
    let recurrence: Option<serde_json::Value> = recurrence_json
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &serde_json::Value| !v.is_null());

    // Rows cached by <= 0.3.0 hold Graph's offset-less UTC values; make the offset explicit on read.
    let is_all_day = is_all_day_int != 0;
    let time_zone: String = row.get(4)?;
    let start_raw: String = row.get(2)?;
    let end_raw: String = row.get(3)?;
    let start_iso =
        crate::graph::calendar::normalize_graph_event_time(&start_raw, &time_zone, is_all_day);
    let end_iso =
        crate::graph::calendar::normalize_graph_event_time(&end_raw, &time_zone, is_all_day);

    Ok(CalendarEvent {
        etag: None,
        id: row.get(0)?,
        subject: row.get(1)?,
        start_iso,
        end_iso,
        time_zone,
        is_all_day,
        location: row.get(6)?,
        organizer_name: row.get(7)?,
        organizer_email: row.get(8)?,
        attendees,
        response_status: row.get(10)?,
        is_online_meeting: is_online_int != 0,
        online_meeting_url: row.get(12)?,
        body_html: row.get(13)?,
        body_plain: row.get(14)?,
        is_cancelled: is_cancelled_int != 0,
        web_link: row.get(16)?,
        categories,
        show_as: row.get(18)?,
        sensitivity: row.get(19)?,
        event_type: row.get(20)?,
        has_attachments: has_attachments_int != 0,
        is_recurring: is_recurring_int != 0,
        recurrence,
    })
}
