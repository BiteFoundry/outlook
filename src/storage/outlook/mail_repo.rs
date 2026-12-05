use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row};

use super::{FOLDER_FILTER_PREDICATE, MAIL_SELECT_COLS, MAIL_SUMMARY_SELECT_COLS};
use crate::models::{EmailRecipient, MailAttachment, MailMessage, MeetingRequestInfo};

#[allow(clippy::too_many_arguments)]
fn query_mail_rows(
    conn: &Connection,
    select_cols: &str,
    mapper: fn(&Row<'_>) -> rusqlite::Result<MailMessage>,
    folder_id: Option<&str>,
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    limit: usize,
    before: Option<(&str, &str)>,
) -> Result<Vec<MailMessage>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let filter = folder_id.map(str::trim).filter(|s| !s.is_empty());

    let mut extra_clauses = String::new();
    if unread_only {
        extra_clauses.push_str(" AND m.is_read = 0");
    }
    if flagged_only {
        extra_clauses.push_str(" AND m.flagged = 1");
    }
    if focused_only {
        extra_clauses
            .push_str(" AND LOWER(COALESCE(m.inference_classification, 'focused')) != 'other'");
    }

    if let Some(folder) = filter {
        if before.is_some() {
            extra_clauses
                .push_str(" AND (m.received_at < ?3 OR (m.received_at = ?3 AND m.id < ?4))");
        }
        let sql = format!(
            "
            SELECT {select_cols}
            FROM mail_messages m
            WHERE {FOLDER_FILTER_PREDICATE}
              {extra_clauses}
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?2
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = if let Some((ts, id)) = before {
            stmt.query_map(params![folder, limit as i64, ts, id], mapper)?
        } else {
            stmt.query_map(params![folder, limit as i64], mapper)?
        };
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        if before.is_some() {
            extra_clauses
                .push_str(" AND (m.received_at < ?2 OR (m.received_at = ?2 AND m.id < ?3))");
        }
        let sql = format!(
            "
            SELECT {select_cols}
            FROM mail_messages m
            WHERE 1 = 1
              {extra_clauses}
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?1
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = if let Some((ts, id)) = before {
            stmt.query_map(params![limit as i64, ts, id], mapper)?
        } else {
            stmt.query_map(params![limit as i64], mapper)?
        };
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

pub fn list_mail_messages(
    conn: &Connection,
    folder_id: Option<&str>,
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    limit: usize,
) -> Result<Vec<MailMessage>> {
    list_mail_messages_before(
        conn,
        folder_id,
        unread_only,
        flagged_only,
        focused_only,
        limit,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn list_mail_messages_before(
    conn: &Connection,
    folder_id: Option<&str>,
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    limit: usize,
    before: Option<(&str, &str)>,
) -> Result<Vec<MailMessage>> {
    query_mail_rows(
        conn,
        MAIL_SELECT_COLS,
        map_mail_message_row,
        folder_id,
        unread_only,
        flagged_only,
        focused_only,
        limit,
        before,
    )
}

/// Lightweight header-only mail list projection with full filter/order parity
/// (skips large body/recipient/attachment columns while retaining the first `to` recipient for Sent/Drafts).
pub fn list_mail_summaries_filtered(
    conn: &Connection,
    folder_id_or_wellknown: Option<&str>,
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    limit: usize,
) -> Result<Vec<MailMessage>> {
    list_mail_summaries_before(
        conn,
        folder_id_or_wellknown,
        unread_only,
        flagged_only,
        focused_only,
        limit,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn list_mail_summaries_before(
    conn: &Connection,
    folder_id_or_wellknown: Option<&str>,
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    limit: usize,
    before: Option<(&str, &str)>,
) -> Result<Vec<MailMessage>> {
    query_mail_rows(
        conn,
        MAIL_SUMMARY_SELECT_COLS,
        map_mail_summary_row,
        folder_id_or_wellknown,
        unread_only,
        flagged_only,
        focused_only,
        limit,
        before,
    )
}

/// Lightweight header-only mail list projection (skips large body/recipient/attachment columns).
pub fn list_mail_summaries(
    conn: &Connection,
    folder_id_or_wellknown: Option<&str>,
    limit: usize,
) -> Result<Vec<MailMessage>> {
    list_mail_summaries_filtered(conn, folder_id_or_wellknown, false, false, false, limit)
}

/// Queries mail summaries for smart folders (`Unread`, `Flagged`), excluding Deleted Items
/// via well-known folder mapping and an optional explicit excluded folder ID.
pub fn list_smart_folder_summaries(
    conn: &Connection,
    unread_only: bool,
    flagged_only: bool,
    excluded_folder_id: Option<&str>,
    limit: usize,
) -> Result<Vec<MailMessage>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut extra_clauses = String::new();
    if unread_only {
        extra_clauses.push_str(" AND m.is_read = 0");
    }
    if flagged_only {
        extra_clauses.push_str(" AND m.flagged = 1");
    }
    extra_clauses.push_str(
        " AND (m.folder_id IS NULL OR (
            LOWER(m.folder_id) NOT IN ('deleteditems', 'trash', 'deleted')
            AND m.folder_id NOT IN (
                SELECT id FROM mail_folders
                WHERE LOWER(COALESCE(well_known_name, '')) = 'deleteditems'
            )
        ))",
    );

    if let Some(ex_fid) = excluded_folder_id.map(str::trim).filter(|s| !s.is_empty()) {
        let sql = format!(
            "
            SELECT {MAIL_SUMMARY_SELECT_COLS}
            FROM mail_messages m
            WHERE 1 = 1
              {extra_clauses}
              AND COALESCE(m.folder_id, '') != ?1
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?2
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![ex_fid, limit as i64], map_mail_summary_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let sql = format!(
            "
            SELECT {MAIL_SUMMARY_SELECT_COLS}
            FROM mail_messages m
            WHERE 1 = 1
              {extra_clauses}
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?1
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![limit as i64], map_mail_summary_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

/// Counts cached mail messages matching smart folder criteria (`Unread`, `Flagged`),
/// excluding Deleted Items via well-known folder mapping and an optional explicit excluded folder ID.
pub fn count_smart_folder_messages(
    conn: &Connection,
    unread_only: bool,
    flagged_only: bool,
    excluded_folder_id: Option<&str>,
) -> Result<i32> {
    let mut extra_clauses = String::new();
    if unread_only {
        extra_clauses.push_str(" AND m.is_read = 0");
    }
    if flagged_only {
        extra_clauses.push_str(" AND m.flagged = 1");
    }
    extra_clauses.push_str(
        " AND (m.folder_id IS NULL OR (
            LOWER(m.folder_id) NOT IN ('deleteditems', 'trash', 'deleted')
            AND m.folder_id NOT IN (
                SELECT id FROM mail_folders
                WHERE LOWER(COALESCE(well_known_name, '')) = 'deleteditems'
            )
        ))",
    );

    let count: i64 =
        if let Some(ex_fid) = excluded_folder_id.map(str::trim).filter(|s| !s.is_empty()) {
            let sql = format!(
                "
            SELECT COUNT(*)
            FROM mail_messages m
            WHERE 1 = 1
              {extra_clauses}
              AND COALESCE(m.folder_id, '') != ?1
            "
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            stmt.query_row(params![ex_fid], |row| row.get(0))?
        } else {
            let sql = format!(
                "
            SELECT COUNT(*)
            FROM mail_messages m
            WHERE 1 = 1
              {extra_clauses}
            "
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            stmt.query_row([], |row| row.get(0))?
        };
    Ok(count.max(0) as i32)
}

/// Reload a folder through the last exposed row, including newer arrivals above it.
pub(in crate::storage) fn list_mail_summaries_through(
    conn: &Connection,
    folder_id: &str,
    received_at: &str,
    id: &str,
) -> Result<Vec<MailMessage>> {
    let sql = format!(
        "SELECT {MAIL_SUMMARY_SELECT_COLS}
         FROM mail_messages m
         WHERE {FOLDER_FILTER_PREDICATE} AND (m.received_at, m.id) >= (?2, ?3)
         ORDER BY m.received_at DESC, m.id DESC"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![folder_id, received_at, id], map_mail_summary_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub fn get_mail_message(conn: &Connection, message_id: &str) -> Result<Option<MailMessage>> {
    let sql = format!(
        "
        SELECT {MAIL_SELECT_COLS}
        FROM mail_messages m
        WHERE m.id = ?1
        "
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    stmt.query_row(params![message_id], map_mail_message_row)
        .optional()
        .map_err(Into::into)
}

/// Lightweight check for whether a cached mail message already has its full body loaded,
/// avoiding fetching large HTML/text blobs and 9 JSON deserializations.
pub fn is_mail_body_loaded(conn: &Connection, message_id: &str) -> Result<bool> {
    let mut stmt = conn.prepare_cached("SELECT body_loaded FROM mail_messages WHERE id = ?1")?;
    let loaded: Option<i32> = stmt
        .query_row(params![message_id], |row| row.get(0))
        .optional()?;
    Ok(loaded.is_some_and(|v| v != 0))
}

/// Batch lookup returning the subset of `message_ids` whose cached row already has `body_loaded != 0`.
pub fn mail_body_loaded_set(conn: &Connection, message_ids: &[String]) -> Result<HashSet<String>> {
    let mut loaded = HashSet::new();
    if message_ids.is_empty() {
        return Ok(loaded);
    }
    for chunk in message_ids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT id FROM mail_messages WHERE body_loaded != 0 AND id IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            loaded.insert(row?);
        }
    }
    Ok(loaded)
}

/// Batch existence check returning the subset of `message_ids` already present in `mail_messages`.
pub fn existing_mail_id_set(conn: &Connection, message_ids: &[&str]) -> Result<HashSet<String>> {
    let mut existing = HashSet::new();
    if message_ids.is_empty() {
        return Ok(existing);
    }
    for chunk in message_ids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!("SELECT id FROM mail_messages WHERE id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            existing.insert(row?);
        }
    }
    Ok(existing)
}

pub(super) fn map_mail_message_row(row: &Row<'_>) -> rusqlite::Result<MailMessage> {
    let from_json: Option<String> = row.get(5)?;
    let to_json: String = row.get(6)?;
    let cc_json: String = row.get(7)?;
    let bcc_json: String = row.get(8)?;
    let reply_to_json: String = row.get(9)?;
    let is_read_int: i32 = row.get(13)?;
    let is_draft_int: i32 = row.get(14)?;
    let flagged_int: i32 = row.get(15)?;
    let has_att_int: i32 = row.get(18)?;
    let body_loaded_int: i32 = row.get(19)?;
    let attachments_json: String = row.get(23)?;
    let meeting_req_json: Option<String> = row.get(24)?;
    let sender_json: Option<String> = row.get(26)?;
    let categories_json: String = row.get(27)?;

    let from: Option<EmailRecipient> = from_json.and_then(|s| serde_json::from_str(&s).ok());
    let sender: Option<EmailRecipient> = sender_json.and_then(|s| serde_json::from_str(&s).ok());
    let categories: Vec<String> = serde_json::from_str(&categories_json).unwrap_or_default();
    let to_recipients: Vec<EmailRecipient> = serde_json::from_str(&to_json).unwrap_or_default();
    let cc_recipients: Vec<EmailRecipient> = serde_json::from_str(&cc_json).unwrap_or_default();
    let bcc_recipients: Vec<EmailRecipient> = serde_json::from_str(&bcc_json).unwrap_or_default();
    let reply_to: Vec<EmailRecipient> = serde_json::from_str(&reply_to_json).unwrap_or_default();
    let attachments: Vec<MailAttachment> =
        serde_json::from_str(&attachments_json).unwrap_or_default();
    let meeting_request: Option<MeetingRequestInfo> =
        meeting_req_json.and_then(|s| serde_json::from_str(&s).ok());

    Ok(MailMessage {
        etag: None,
        id: row.get(0)?,
        internet_message_id: row.get(1)?,
        conversation_id: row.get(2)?,
        folder_id: row.get(3)?,
        subject: row.get(4)?,
        from,
        sender,
        to_recipients,
        cc_recipients,
        bcc_recipients,
        reply_to,
        received_at: row.get(10)?,
        sent_at: row.get(11)?,
        last_modified_at: row.get(12)?,
        is_read: is_read_int != 0,
        is_draft: is_draft_int != 0,
        flagged: flagged_int != 0,
        importance: row.get(16)?,
        inference_classification: row.get(17)?,
        categories,
        has_attachments: has_att_int != 0,
        body_loaded: body_loaded_int != 0,
        preview: row.get(20)?,
        body_html: row.get(21)?,
        body_plain: row.get(22)?,
        attachments,
        meeting_request,
        web_link: row.get(25)?,
    })
}

fn map_mail_summary_row(row: &Row<'_>) -> rusqlite::Result<MailMessage> {
    let from_json: Option<String> = row.get(5)?;
    let first_to_json: Option<String> = row.get(6)?;
    let is_read_int: i32 = row.get(10)?;
    let is_draft_int: i32 = row.get(11)?;
    let flagged_int: i32 = row.get(12)?;
    let has_att_int: i32 = row.get(15)?;
    let body_loaded_int: i32 = row.get(16)?;
    let meeting_req_json: Option<String> = row.get(18)?;
    let sender_json: Option<String> = row.get(20)?;
    let categories_json: String = row.get(21)?;

    let from: Option<EmailRecipient> = from_json.and_then(|s| serde_json::from_str(&s).ok());
    let sender: Option<EmailRecipient> = sender_json.and_then(|s| serde_json::from_str(&s).ok());
    let categories: Vec<String> = serde_json::from_str(&categories_json).unwrap_or_default();
    let to_recipients: Vec<EmailRecipient> = first_to_json
        .and_then(|s| serde_json::from_str::<EmailRecipient>(&s).ok())
        .into_iter()
        .collect();
    let meeting_request: Option<MeetingRequestInfo> =
        meeting_req_json.and_then(|s| serde_json::from_str(&s).ok());

    Ok(MailMessage {
        etag: None,
        id: row.get(0)?,
        internet_message_id: row.get(1)?,
        conversation_id: row.get(2)?,
        folder_id: row.get(3)?,
        subject: row.get(4)?,
        from,
        sender,
        to_recipients,
        cc_recipients: Vec::new(),
        bcc_recipients: Vec::new(),
        reply_to: Vec::new(),
        received_at: row.get(7)?,
        sent_at: row.get(8)?,
        last_modified_at: row.get(9)?,
        is_read: is_read_int != 0,
        is_draft: is_draft_int != 0,
        flagged: flagged_int != 0,
        importance: row.get(13)?,
        inference_classification: row.get(14)?,
        categories,
        has_attachments: has_att_int != 0,
        body_loaded: body_loaded_int != 0,
        preview: row.get(17)?,
        body_html: String::new(),
        body_plain: String::new(),
        attachments: Vec::new(),
        meeting_request,
        web_link: row.get(19)?,
    })
}
