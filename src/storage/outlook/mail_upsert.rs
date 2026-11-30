use anyhow::Result;
use rusqlite::{params, CachedStatement, Connection, OptionalExtension, Transaction};

use super::bool_to_i32;
use crate::models::MailMessage;

struct ExistingMailRow {
    rowid: i64,
    internet_message_id: Option<String>,
    conversation_id: Option<String>,
    folder_id: Option<String>,
    subject: String,
    from_json: Option<String>,
    to_json: String,
    cc_json: String,
    bcc_json: String,
    reply_to_json: String,
    from_display: String,
    received_at: String,
    sent_at: Option<String>,
    last_modified_at: Option<String>,
    is_read: i32,
    is_draft: i32,
    flagged: i32,
    importance: String,
    inference_classification: Option<String>,
    has_attachments: i32,
    body_loaded: i32,
    preview: String,
    body_html: String,
    body_plain: String,
    attachments_json: String,
    meeting_request_json: Option<String>,
    web_link: Option<String>,
    sender_json: Option<String>,
    categories_json: String,
}

struct SerializedMailFields {
    from_json: Option<String>,
    sender_json: Option<String>,
    categories_json: String,
    to_json: String,
    cc_json: String,
    bcc_json: String,
    reply_to_json: String,
    attachments_json: String,
    meeting_request_json: Option<String>,
    from_display: String,
    is_read_i: i32,
    is_draft_i: i32,
    flagged_i: i32,
    has_att_i: i32,
    body_loaded_i: i32,
}

struct MergedMailUpdate<'a> {
    eff_inet_id: Option<&'a str>,
    eff_conversation_id: Option<&'a str>,
    eff_folder_id: Option<&'a str>,
    eff_from_json: Option<&'a str>,
    eff_to_json: &'a str,
    eff_cc_json: &'a str,
    eff_bcc_json: &'a str,
    eff_reply_to_json: &'a str,
    eff_sent_at: Option<&'a str>,
    eff_last_modified: Option<&'a str>,
    eff_inference: Option<&'a str>,
    eff_has_attachments: i32,
    eff_body_loaded: i32,
    eff_preview: &'a str,
    eff_body_html: &'a str,
    eff_body_plain: &'a str,
    eff_attachments_json: &'a str,
    eff_meeting_req: Option<&'a str>,
    eff_web_link: Option<&'a str>,
    eff_sender_json: Option<&'a str>,
    eff_categories_json: &'a str,
    fts_same: bool,
}

/// Compares two RFC 3339 / ISO 8601 timestamps, falling back to lexicographical order.
fn compare_iso_timestamps(incoming: &str, existing: &str) -> std::cmp::Ordering {
    let inc = incoming.trim();
    let ex = existing.trim();
    match (
        chrono::DateTime::parse_from_rfc3339(inc),
        chrono::DateTime::parse_from_rfc3339(ex),
    ) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        _ => inc.cmp(ex),
    }
}

fn serialize_mail_fields(msg: &MailMessage) -> Result<SerializedMailFields> {
    Ok(SerializedMailFields {
        from_json: msg.from.as_ref().map(serde_json::to_string).transpose()?,
        sender_json: msg.sender.as_ref().map(serde_json::to_string).transpose()?,
        categories_json: serde_json::to_string(&msg.categories)?,
        to_json: serde_json::to_string(&msg.to_recipients)?,
        cc_json: serde_json::to_string(&msg.cc_recipients)?,
        bcc_json: serde_json::to_string(&msg.bcc_recipients)?,
        reply_to_json: serde_json::to_string(&msg.reply_to)?,
        attachments_json: serde_json::to_string(&msg.attachments)?,
        meeting_request_json: msg
            .meeting_request
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?,
        from_display: msg.from_display(),
        is_read_i: bool_to_i32(msg.is_read),
        is_draft_i: bool_to_i32(msg.is_draft),
        flagged_i: bool_to_i32(msg.flagged),
        has_att_i: bool_to_i32(msg.has_attachments),
        body_loaded_i: bool_to_i32(msg.body_loaded),
    })
}

fn load_existing_mail_row(
    check_stmt: &mut CachedStatement<'_>,
    msg_id: &str,
) -> Result<Option<ExistingMailRow>> {
    check_stmt
        .query_row(params![msg_id], |row| {
            Ok(ExistingMailRow {
                rowid: row.get(0)?,
                internet_message_id: row.get(1)?,
                conversation_id: row.get(2)?,
                folder_id: row.get(3)?,
                subject: row.get(4)?,
                from_json: row.get(5)?,
                to_json: row.get(6)?,
                cc_json: row.get(7)?,
                bcc_json: row.get(8)?,
                reply_to_json: row.get(9)?,
                from_display: row.get(10)?,
                received_at: row.get(11)?,
                sent_at: row.get(12)?,
                last_modified_at: row.get(13)?,
                is_read: row.get(14)?,
                is_draft: row.get(15)?,
                flagged: row.get(16)?,
                importance: row.get(17)?,
                inference_classification: row.get(18)?,
                has_attachments: row.get(19)?,
                body_loaded: row.get(20)?,
                preview: row.get(21)?,
                body_html: row.get(22)?,
                body_plain: row.get(23)?,
                attachments_json: row.get(24)?,
                meeting_request_json: row.get(25)?,
                web_link: row.get(26)?,
                sender_json: row.get(27)?,
                categories_json: row.get(28)?,
            })
        })
        .optional()
        .map_err(Into::into)
}

fn is_merged_row_unchanged(
    merged: &MergedMailUpdate<'_>,
    msg: &MailMessage,
    ser: &SerializedMailFields,
    ex: &ExistingMailRow,
) -> bool {
    merged.eff_inet_id == ex.internet_message_id.as_deref()
        && merged.eff_conversation_id == ex.conversation_id.as_deref()
        && merged.eff_folder_id == ex.folder_id.as_deref()
        && msg.subject == ex.subject
        && merged.eff_from_json == ex.from_json.as_deref()
        && merged.eff_to_json == ex.to_json
        && merged.eff_cc_json == ex.cc_json
        && merged.eff_bcc_json == ex.bcc_json
        && merged.eff_reply_to_json == ex.reply_to_json
        && ser.from_display == ex.from_display
        && msg.received_at == ex.received_at
        && merged.eff_sent_at == ex.sent_at.as_deref()
        && merged.eff_last_modified == ex.last_modified_at.as_deref()
        && ser.is_read_i == ex.is_read
        && ser.is_draft_i == ex.is_draft
        && ser.flagged_i == ex.flagged
        && msg.importance == ex.importance
        && merged.eff_inference == ex.inference_classification.as_deref()
        && merged.eff_has_attachments == ex.has_attachments
        && merged.eff_body_loaded == ex.body_loaded
        && merged.eff_preview == ex.preview
        && merged.eff_body_html == ex.body_html
        && merged.eff_body_plain == ex.body_plain
        && merged.eff_attachments_json == ex.attachments_json
        && merged.eff_meeting_req == ex.meeting_request_json.as_deref()
        && merged.eff_web_link == ex.web_link.as_deref()
        && merged.eff_sender_json == ex.sender_json.as_deref()
        && merged.eff_categories_json == ex.categories_json
}

fn merge_incoming_with_existing<'a>(
    msg: &'a MailMessage,
    ser: &'a SerializedMailFields,
    ex: &'a ExistingMailRow,
) -> Option<MergedMailUpdate<'a>> {
    let inc_last_modified = msg
        .last_modified_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ex_last_modified = ex
        .last_modified_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let last_modified_cmp = match (inc_last_modified, ex_last_modified) {
        (Some(inc), Some(old)) => Some(compare_iso_timestamps(inc, old)),
        _ => None,
    };
    // Never let a late/older delta summary or stale hydration regress a newer cached row.
    if matches!(last_modified_cmp, Some(std::cmp::Ordering::Less)) {
        return None;
    }

    let eff_folder_id = msg.folder_id.as_deref().or(ex.folder_id.as_deref());
    let eff_preview = if msg.preview.is_empty() && !ex.preview.is_empty() {
        ex.preview.as_str()
    } else {
        msg.preview.as_str()
    };

    let header_over_hydrated = !msg.body_loaded && ex.body_loaded != 0;
    let incoming_newer_modified = matches!(last_modified_cmp, Some(std::cmp::Ordering::Greater));
    let invalidate_body = header_over_hydrated
        && (msg.subject != ex.subject
            || (!msg.preview.is_empty() && msg.preview != ex.preview)
            || ser.is_draft_i != ex.is_draft
            || ser.has_att_i != ex.has_attachments
            || incoming_newer_modified);
    let preserve_hydrated = header_over_hydrated && !invalidate_body;

    let pick_json = |incoming: &'a str, existing: &'a str| -> &'a str {
        if preserve_hydrated && incoming == "[]" && existing != "[]" {
            existing
        } else {
            incoming
        }
    };
    let eff_categories_json = if !msg.body_loaded
        && ser.categories_json == "[]"
        && ex.categories_json != "[]"
        && !incoming_newer_modified
    {
        ex.categories_json.as_str()
    } else {
        ser.categories_json.as_str()
    };

    let keep_existing_att = !invalidate_body
        && (preserve_hydrated
            || (msg.has_attachments
                && ser.attachments_json == "[]"
                && ex.attachments_json != "[]"
                && !ex.attachments_json.is_empty()));
    let eff_attachments_json = if invalidate_body {
        "[]"
    } else if keep_existing_att {
        ex.attachments_json.as_str()
    } else {
        ser.attachments_json.as_str()
    };
    let eff_has_attachments = if invalidate_body {
        ser.has_att_i
    } else if msg.has_attachments || (preserve_hydrated && ex.has_attachments != 0) {
        1i32
    } else {
        0i32
    };
    let eff_body_loaded = if invalidate_body {
        0i32
    } else {
        ex.body_loaded.max(ser.body_loaded_i)
    };
    let eff_body_html = if invalidate_body {
        ""
    } else if preserve_hydrated
        || (!msg.body_loaded && msg.body_html.is_empty() && !ex.body_html.is_empty())
    {
        ex.body_html.as_str()
    } else {
        msg.body_html.as_str()
    };
    let eff_body_plain = if invalidate_body {
        eff_preview
    } else if preserve_hydrated
        || (!msg.body_loaded
            && msg.body_html.is_empty()
            && !ex.body_html.is_empty()
            && !ex.body_plain.is_empty())
    {
        ex.body_plain.as_str()
    } else {
        msg.body_plain.as_str()
    };

    let merged = MergedMailUpdate {
        eff_inet_id: msg
            .internet_message_id
            .as_deref()
            .or(ex.internet_message_id.as_deref()),
        eff_conversation_id: msg
            .conversation_id
            .as_deref()
            .or(ex.conversation_id.as_deref()),
        eff_folder_id,
        eff_from_json: ser.from_json.as_deref().or(ex.from_json.as_deref()),
        eff_to_json: pick_json(ser.to_json.as_str(), ex.to_json.as_str()),
        eff_cc_json: pick_json(ser.cc_json.as_str(), ex.cc_json.as_str()),
        eff_bcc_json: pick_json(ser.bcc_json.as_str(), ex.bcc_json.as_str()),
        eff_reply_to_json: pick_json(ser.reply_to_json.as_str(), ex.reply_to_json.as_str()),
        eff_sent_at: msg.sent_at.as_deref().or(ex.sent_at.as_deref()),
        eff_last_modified: inc_last_modified.or(ex_last_modified),
        eff_inference: msg
            .inference_classification
            .as_deref()
            .or(ex.inference_classification.as_deref()),
        eff_has_attachments,
        eff_body_loaded,
        eff_preview,
        eff_body_html,
        eff_body_plain,
        eff_attachments_json,
        eff_meeting_req: ser
            .meeting_request_json
            .as_deref()
            .or(ex.meeting_request_json.as_deref()),
        eff_web_link: msg.web_link.as_deref().or(ex.web_link.as_deref()),
        eff_sender_json: ser.sender_json.as_deref().or(ex.sender_json.as_deref()),
        eff_categories_json,
        fts_same: eff_folder_id.unwrap_or("") == ex.folder_id.as_deref().unwrap_or("")
            && msg.subject == ex.subject
            && ser.from_display == ex.from_display
            && eff_body_plain == ex.body_plain,
    };

    if is_merged_row_unchanged(&merged, msg, ser, ex) {
        None
    } else {
        Some(merged)
    }
}

fn execute_merged_update(
    msg_stmt: &mut CachedStatement<'_>,
    fts_del_stmt: &mut CachedStatement<'_>,
    fts_ins_stmt: &mut CachedStatement<'_>,
    msg: &MailMessage,
    ser: &SerializedMailFields,
    ex: &ExistingMailRow,
    m: &MergedMailUpdate<'_>,
) -> Result<()> {
    msg_stmt.execute(params![
        msg.id,
        m.eff_inet_id,
        m.eff_conversation_id,
        m.eff_folder_id,
        msg.subject,
        m.eff_from_json,
        m.eff_to_json,
        m.eff_cc_json,
        m.eff_bcc_json,
        m.eff_reply_to_json,
        ser.from_display,
        msg.received_at,
        m.eff_sent_at,
        m.eff_last_modified,
        ser.is_read_i,
        ser.is_draft_i,
        ser.flagged_i,
        msg.importance,
        m.eff_inference,
        m.eff_has_attachments,
        m.eff_body_loaded,
        m.eff_preview,
        m.eff_body_html,
        m.eff_body_plain,
        m.eff_attachments_json,
        m.eff_meeting_req,
        m.eff_web_link,
        m.eff_sender_json,
        m.eff_categories_json,
    ])?;

    if !m.fts_same {
        fts_del_stmt.execute(params![ex.rowid])?;
        fts_ins_stmt.execute(params![
            ex.rowid,
            msg.id,
            m.eff_folder_id.unwrap_or(""),
            msg.subject,
            ser.from_display,
            m.eff_body_plain,
        ])?;
    }
    Ok(())
}

fn execute_new_insert(
    tx: &Transaction<'_>,
    msg_stmt: &mut CachedStatement<'_>,
    fts_ins_stmt: &mut CachedStatement<'_>,
    msg: &MailMessage,
    ser: &SerializedMailFields,
) -> Result<()> {
    msg_stmt.execute(params![
        msg.id,
        msg.internet_message_id,
        msg.conversation_id,
        msg.folder_id,
        msg.subject,
        ser.from_json,
        ser.to_json,
        ser.cc_json,
        ser.bcc_json,
        ser.reply_to_json,
        ser.from_display,
        msg.received_at,
        msg.sent_at,
        msg.last_modified_at,
        ser.is_read_i,
        ser.is_draft_i,
        ser.flagged_i,
        msg.importance,
        msg.inference_classification,
        ser.has_att_i,
        ser.body_loaded_i,
        msg.preview,
        msg.body_html,
        msg.body_plain,
        ser.attachments_json,
        ser.meeting_request_json,
        msg.web_link,
        ser.sender_json,
        ser.categories_json,
    ])?;
    let rowid = tx.last_insert_rowid();
    fts_ins_stmt.execute(params![
        rowid,
        msg.id,
        msg.folder_id.as_deref().unwrap_or(""),
        msg.subject,
        ser.from_display,
        msg.body_plain,
    ])?;
    Ok(())
}

/// Upserts `messages`, enforcing the header-first body freshness rule:
/// - Older summaries (`last_modified_at < existing`) never regress newer cached rows or bodies.
/// - Same-timestamp or timestamp-less metadata-only header updates preserve cached full bodies.
/// - Strictly newer `last_modified_at` (even alongside read/flag/folder changes) or content
///   changes (`subject`, `preview`, `is_draft`, `has_attachments`) mark `body_loaded = 0` so
///   the active reader re-hydrates the updated body while other messages hydrate on open.
pub fn upsert_mail_messages(conn: &mut Connection, messages: &[MailMessage]) -> Result<usize> {
    if messages.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let changed_count = upsert_mail_messages_in_tx(&tx, messages)?;
    tx.commit()?;
    Ok(changed_count)
}

pub(super) fn upsert_mail_messages_in_tx(
    tx: &Transaction<'_>,
    messages: &[MailMessage],
) -> Result<usize> {
    if messages.is_empty() {
        return Ok(0);
    }
    let mut changed_count = 0usize;
    let mut check_stmt = tx.prepare_cached(
        "
        SELECT
            rowid, internet_message_id, conversation_id, folder_id, subject,
            from_json, to_json, cc_json, bcc_json, reply_to_json,
            from_display, received_at, sent_at, last_modified_at, is_read, is_draft,
            flagged, importance, inference_classification, has_attachments, body_loaded,
            preview, body_html, body_plain, attachments_json, meeting_request_json, web_link,
            sender_json, categories_json
        FROM mail_messages
        WHERE id = ?1
        ",
    )?;
    let mut msg_stmt = tx.prepare_cached(
        "
        INSERT INTO mail_messages (
            id, internet_message_id, conversation_id, folder_id, subject,
            from_json, to_json, cc_json, bcc_json, reply_to_json,
            from_display, received_at, sent_at, last_modified_at, is_read, is_draft,
            flagged, importance, inference_classification, has_attachments, body_loaded,
            preview, body_html, body_plain, attachments_json, meeting_request_json, web_link,
            sender_json, categories_json
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20, ?21,
            ?22, ?23, ?24, ?25, ?26, ?27,
            ?28, ?29
        )
        ON CONFLICT(id) DO UPDATE SET
            internet_message_id = excluded.internet_message_id,
            conversation_id = excluded.conversation_id,
            folder_id = excluded.folder_id,
            subject = excluded.subject,
            from_json = excluded.from_json,
            to_json = excluded.to_json,
            cc_json = excluded.cc_json,
            bcc_json = excluded.bcc_json,
            reply_to_json = excluded.reply_to_json,
            from_display = excluded.from_display,
            received_at = excluded.received_at,
            sent_at = excluded.sent_at,
            last_modified_at = excluded.last_modified_at,
            is_read = excluded.is_read,
            is_draft = excluded.is_draft,
            flagged = excluded.flagged,
            importance = excluded.importance,
            inference_classification = excluded.inference_classification,
            has_attachments = excluded.has_attachments,
            body_loaded = excluded.body_loaded,
            preview = excluded.preview,
            body_html = excluded.body_html,
            body_plain = excluded.body_plain,
            attachments_json = excluded.attachments_json,
            meeting_request_json = excluded.meeting_request_json,
            web_link = excluded.web_link,
            sender_json = excluded.sender_json,
            categories_json = excluded.categories_json
        ",
    )?;
    let mut fts_del_stmt = tx.prepare_cached("DELETE FROM mail_fts WHERE rowid = ?1")?;
    let mut fts_ins_stmt = tx.prepare_cached(
        "
        INSERT INTO mail_fts (rowid, msg_id, folder_id, subject, from_display, body_plain)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ",
    )?;

    for msg in messages {
        let ser = serialize_mail_fields(msg)?;
        if let Some(ex) = load_existing_mail_row(&mut check_stmt, &msg.id)? {
            let Some(merged) = merge_incoming_with_existing(msg, &ser, &ex) else {
                continue;
            };
            execute_merged_update(
                &mut msg_stmt,
                &mut fts_del_stmt,
                &mut fts_ins_stmt,
                msg,
                &ser,
                &ex,
                &merged,
            )?;
            changed_count += 1;
        } else {
            execute_new_insert(tx, &mut msg_stmt, &mut fts_ins_stmt, msg, &ser)?;
            changed_count += 1;
        }
    }
    Ok(changed_count)
}
