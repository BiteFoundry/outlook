use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::{
    bool_to_i32, mail_repo::map_mail_message_row, mail_upsert::upsert_mail_messages_in_tx,
    normalize_well_known_alias, upsert_sync_cursor_in_tx, MAIL_SELECT_COLS,
};
use crate::models::{MailMessage, SyncCursor};

pub fn set_mail_read_local(conn: &mut Connection, message_id: &str, is_read: bool) -> Result<()> {
    let tx = conn.transaction()?;
    {
        let mut sel =
            tx.prepare_cached("SELECT folder_id, is_read FROM mail_messages WHERE id = ?1")?;
        let existing: Option<(Option<String>, i32)> = sel
            .query_row(params![message_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        if let Some((folder_id, old_is_read_i)) = existing {
            let old_is_read = old_is_read_i != 0;
            if old_is_read != is_read {
                let mut upd_msg =
                    tx.prepare_cached("UPDATE mail_messages SET is_read = ?2 WHERE id = ?1")?;
                upd_msg.execute(params![message_id, bool_to_i32(is_read)])?;
                if let Some(fid) = folder_id {
                    let delta: i32 = if is_read { -1 } else { 1 };
                    let mut upd_fld = tx.prepare_cached(
                        "UPDATE mail_folders SET unread_item_count = MAX(0, unread_item_count + ?2) WHERE id = ?1",
                    )?;
                    upd_fld.execute(params![fid, delta])?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn set_mail_flagged_local(conn: &Connection, message_id: &str, flagged: bool) -> Result<()> {
    let flag_i = bool_to_i32(flagged);
    let mut stmt = conn
        .prepare_cached("UPDATE mail_messages SET flagged = ?2 WHERE id = ?1 AND flagged != ?2")?;
    stmt.execute(params![message_id, flag_i])?;
    Ok(())
}

pub fn move_mail_folder_local(
    conn: &mut Connection,
    message_id: &str,
    target_folder_id: &str,
) -> Result<()> {
    let trimmed = target_folder_id.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let alias = normalize_well_known_alias(trimmed);

    let tx = conn.transaction()?;
    {
        let mut resolve_stmt = tx.prepare_cached(
            "
            SELECT id FROM mail_folders
            WHERE id = ?1
               OR LOWER(COALESCE(well_known_name, '')) = LOWER(?2)
               OR LOWER(display_name) = LOWER(?1)
            LIMIT 1
            ",
        )?;
        let resolved_target: String = resolve_stmt
            .query_row(params![trimmed, alias], |row| row.get(0))
            .optional()?
            .unwrap_or_else(|| trimmed.to_string());

        let mut sel = tx.prepare_cached(
            "SELECT rowid, folder_id, is_read, subject, from_display, body_plain FROM mail_messages WHERE id = ?1",
        )?;
        let existing: Option<(i64, Option<String>, i32, String, String, String)> = sel
            .query_row(params![message_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .optional()?;

        if let Some((rowid, old_folder_id, is_read_i, subject, from_display, body_plain)) = existing
        {
            if old_folder_id.as_deref() != Some(resolved_target.as_str()) {
                let mut upd_msg =
                    tx.prepare_cached("UPDATE mail_messages SET folder_id = ?2 WHERE id = ?1")?;
                upd_msg.execute(params![message_id, resolved_target])?;

                let mut del_fts = tx.prepare_cached("DELETE FROM mail_fts WHERE rowid = ?1")?;
                del_fts.execute(params![rowid])?;
                let mut ins_fts = tx.prepare_cached(
                    "INSERT INTO mail_fts (rowid, msg_id, folder_id, subject, from_display, body_plain) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                ins_fts.execute(params![
                    rowid,
                    message_id,
                    resolved_target,
                    subject,
                    from_display,
                    body_plain
                ])?;

                if let Some(old_fid) = old_folder_id {
                    let mut dec_old = tx.prepare_cached(
                        "
                        UPDATE mail_folders
                        SET total_item_count = MAX(0, total_item_count - 1),
                            unread_item_count = CASE
                                WHEN ?2 = 0 THEN MAX(0, unread_item_count - 1)
                                ELSE unread_item_count
                            END
                        WHERE id = ?1
                        ",
                    )?;
                    dec_old.execute(params![old_fid, is_read_i])?;
                }

                let mut inc_new = tx.prepare_cached(
                    "
                    UPDATE mail_folders
                    SET total_item_count = total_item_count + 1,
                        unread_item_count = CASE
                            WHEN ?2 = 0 THEN unread_item_count + 1
                            ELSE unread_item_count
                        END
                    WHERE id = ?1
                    ",
                )?;
                inc_new.execute(params![resolved_target, is_read_i])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Atomically replaces a moved/archived/soft-deleted mail message (`old_id` -> `moved.id`)
/// across `mail_messages`, `mail_fts`, and `mail_folders` counts in a single SQLite transaction.
pub fn replace_moved_mail_local(
    conn: &mut Connection,
    old_id: &str,
    moved: &MailMessage,
) -> Result<()> {
    replace_moved_mail_local_ex(conn, old_id, moved, !moved.attachments.is_empty())?;
    Ok(())
}

fn merge_moved_mail_with_old(
    effective: &mut MailMessage,
    old: &MailMessage,
    attachments_expanded: bool,
) {
    if !effective.body_loaded && old.body_loaded {
        effective.body_loaded = true;
        if effective.body_html.is_empty() {
            effective.body_html = old.body_html.clone();
        }
        if effective.body_plain.is_empty() {
            effective.body_plain = old.body_plain.clone();
        }
        if effective.to_recipients.is_empty() {
            effective.to_recipients = old.to_recipients.clone();
        }
        if effective.cc_recipients.is_empty() {
            effective.cc_recipients = old.cc_recipients.clone();
        }
        if effective.bcc_recipients.is_empty() {
            effective.bcc_recipients = old.bcc_recipients.clone();
        }
        if effective.reply_to.is_empty() {
            effective.reply_to = old.reply_to.clone();
        }
    }
    if !attachments_expanded
        && effective.has_attachments
        && effective.attachments.is_empty()
        && !old.attachments.is_empty()
    {
        effective.attachments = old.attachments.clone();
    }
    if effective.from.is_none() {
        effective.from = old.from.clone();
    }
    if effective.sender.is_none() {
        effective.sender = old.sender.clone();
    }
    if effective.categories.is_empty() {
        effective.categories = old.categories.clone();
    }
    if effective.preview.is_empty() {
        effective.preview = old.preview.clone();
    }
    if effective.inference_classification.is_none() {
        effective.inference_classification = old.inference_classification.clone();
    }
    if effective.internet_message_id.is_none() {
        effective.internet_message_id = old.internet_message_id.clone();
    }
    if effective.conversation_id.is_none() {
        effective.conversation_id = old.conversation_id.clone();
    }
    if effective.sent_at.is_none() {
        effective.sent_at = old.sent_at.clone();
    }
    if effective.last_modified_at.is_none() {
        effective.last_modified_at = old.last_modified_at.clone();
    }
    if effective.meeting_request.is_none() {
        effective.meeting_request = old.meeting_request.clone();
    }
    if effective.web_link.is_none() {
        effective.web_link = old.web_link.clone();
    }
}

/// Variant of `replace_moved_mail_local` that tracks whether the move response explicitly
/// expanded `attachments` (distinguishing an omitted field from an explicit `attachments: []`)
/// and returns the merged persisted `MailMessage`.
pub fn replace_moved_mail_local_ex(
    conn: &mut Connection,
    old_id: &str,
    moved: &MailMessage,
    attachments_expanded: bool,
) -> Result<MailMessage> {
    let tx = conn.transaction()?;
    let effective = {
        let old_msg = {
            let sql = format!("SELECT {MAIL_SELECT_COLS} FROM mail_messages m WHERE m.id = ?1");
            let mut stmt = tx.prepare_cached(&sql)?;
            stmt.query_row(params![old_id], map_mail_message_row)
                .optional()?
        };
        let old_rowid: Option<i64> = {
            let mut sel = tx.prepare_cached("SELECT rowid FROM mail_messages WHERE id = ?1")?;
            sel.query_row(params![old_id], |row| row.get(0))
                .optional()?
        };

        let mut effective = moved.clone();
        if let Some(ref raw_fid) = effective.folder_id {
            let trimmed = raw_fid.trim();
            if !trimmed.is_empty() {
                let alias = normalize_well_known_alias(trimmed);
                let mut resolve_stmt = tx.prepare_cached(
                    "
                    SELECT id FROM mail_folders
                    WHERE id = ?1
                       OR LOWER(COALESCE(well_known_name, '')) = LOWER(?2)
                       OR LOWER(display_name) = LOWER(?1)
                    LIMIT 1
                    ",
                )?;
                if let Some(resolved) = resolve_stmt
                    .query_row(params![trimmed, alias], |row| row.get::<_, String>(0))
                    .optional()?
                {
                    effective.folder_id = Some(resolved);
                }
            }
        }

        if let Some(ref old) = old_msg {
            merge_moved_mail_with_old(&mut effective, old, attachments_expanded);
        }

        if old_id != effective.id || (attachments_expanded && effective.attachments.is_empty()) {
            if let Some(rowid) = old_rowid {
                let mut del_fts = tx.prepare_cached("DELETE FROM mail_fts WHERE rowid = ?1")?;
                del_fts.execute(params![rowid])?;
                let mut del_msg = tx.prepare_cached("DELETE FROM mail_messages WHERE id = ?1")?;
                del_msg.execute(params![old_id])?;
            }
        }

        upsert_mail_messages_in_tx(&tx, std::slice::from_ref(&effective))?;

        let old_folder_id = old_msg.as_ref().and_then(|m| m.folder_id.as_deref());
        let new_folder_id = effective.folder_id.as_deref();
        if old_folder_id != new_folder_id {
            if let Some(old_fid) = old_folder_id {
                let old_read_i = bool_to_i32(old_msg.as_ref().is_some_and(|m| m.is_read));
                let mut dec_old = tx.prepare_cached(
                    "
                    UPDATE mail_folders
                    SET total_item_count = MAX(0, total_item_count - 1),
                        unread_item_count = CASE
                            WHEN ?2 = 0 THEN MAX(0, unread_item_count - 1)
                            ELSE unread_item_count
                        END
                    WHERE id = ?1
                    ",
                )?;
                dec_old.execute(params![old_fid, old_read_i])?;
            }
            if let Some(new_fid) = new_folder_id {
                let new_read_i = bool_to_i32(effective.is_read);
                let mut inc_new = tx.prepare_cached(
                    "
                    UPDATE mail_folders
                    SET total_item_count = total_item_count + 1,
                        unread_item_count = CASE
                            WHEN ?2 = 0 THEN unread_item_count + 1
                            ELSE unread_item_count
                        END
                    WHERE id = ?1
                    ",
                )?;
                inc_new.execute(params![new_fid, new_read_i])?;
            }
        }
        effective
    };
    tx.commit()?;
    Ok(effective)
}

fn folder_matches_scope(
    row_folder: Option<&str>,
    folder_id: &str,
    folder_alias: Option<&str>,
) -> bool {
    let Some(rf) = row_folder else {
        return false;
    };
    if rf == folder_id {
        return true;
    }
    if let Some(alias) = folder_alias {
        if !alias.is_empty() && rf.eq_ignore_ascii_case(alias) {
            return true;
        }
    }
    false
}

fn delete_scoped_removed_in_tx(
    tx: &Transaction<'_>,
    folder_id: &str,
    folder_alias: Option<&str>,
    removed_ids: &[String],
) -> Result<usize> {
    if removed_ids.is_empty() {
        return Ok(0);
    }
    let mut deleted_count = 0usize;
    let mut sel_row =
        tx.prepare_cached("SELECT rowid, folder_id FROM mail_messages WHERE id = ?1")?;
    let mut del_fts = tx.prepare_cached("DELETE FROM mail_fts WHERE rowid = ?1")?;
    let mut del_msg = tx.prepare_cached("DELETE FROM mail_messages WHERE id = ?1")?;
    for id in removed_ids {
        if let Some((rowid, row_folder)) = sel_row
            .query_row(params![id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .optional()?
        {
            if folder_matches_scope(row_folder.as_deref(), folder_id, folder_alias) {
                del_fts.execute(params![rowid])?;
                del_msg.execute(params![id])?;
                deleted_count += 1;
            }
        }
    }
    Ok(deleted_count)
}

/// Applies an intermediate page of a folder's mail delta (scoped `@removed` deletions that
/// preserve items already moved to another folder, plus upserts) in a single SQLite transaction
/// without modifying `sync_cursors` or pruning unseen rows.
/// Returns `(changed_upserts, deleted_count)`.
pub fn apply_mail_folder_delta_page(
    conn: &mut Connection,
    folder_id: &str,
    folder_alias: Option<&str>,
    incoming: &[MailMessage],
    removed_ids: &[String],
) -> Result<(usize, usize)> {
    if incoming.is_empty() && removed_ids.is_empty() {
        return Ok((0, 0));
    }
    let tx = conn.transaction()?;
    let deleted_count;
    let changed_count;
    {
        deleted_count = delete_scoped_removed_in_tx(&tx, folder_id, folder_alias, removed_ids)?;
        changed_count = upsert_mail_messages_in_tx(&tx, incoming)?;
    }
    tx.commit()?;
    Ok((changed_count, deleted_count))
}

/// Atomically applies a folder's mail delta (scoped `@removed` deletions that preserve items
/// already moved to another folder, upserts, optional full-bootstrap reconciliation when
/// `reconcile_seen_ids` is `Some`, and sync cursor persistence) in a single SQLite transaction.
/// Returns `(changed_upserts, deleted_count)`.
pub fn apply_mail_folder_delta(
    conn: &mut Connection,
    folder_id: &str,
    folder_alias: Option<&str>,
    incoming: &[MailMessage],
    removed_ids: &[String],
    reconcile_seen_ids: Option<&HashSet<String>>,
    cursor: &SyncCursor,
) -> Result<(usize, usize)> {
    let tx = conn.transaction()?;
    let mut deleted_count;
    let changed_count;
    {
        deleted_count = delete_scoped_removed_in_tx(&tx, folder_id, folder_alias, removed_ids)?;
        changed_count = upsert_mail_messages_in_tx(&tx, incoming)?;

        if let Some(seen_ids) = reconcile_seen_ids {
            let candidates: Vec<(String, i64)> = if let Some(alias) =
                folder_alias.filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case(folder_id))
            {
                let mut sel = tx.prepare_cached(
                    "SELECT id, rowid FROM mail_messages WHERE folder_id = ?1 OR LOWER(COALESCE(folder_id, '')) = LOWER(?2)",
                )?;
                let rows = sel.query_map(params![folder_id, alias], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                let mut sel =
                    tx.prepare_cached("SELECT id, rowid FROM mail_messages WHERE folder_id = ?1")?;
                let rows =
                    sel.query_map(params![folder_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut del_fts = tx.prepare_cached("DELETE FROM mail_fts WHERE rowid = ?1")?;
            let mut del_msg = tx.prepare_cached("DELETE FROM mail_messages WHERE id = ?1")?;
            for (id, rowid) in candidates {
                if !seen_ids.contains(&id) {
                    del_fts.execute(params![rowid])?;
                    del_msg.execute(params![id])?;
                    deleted_count += 1;
                }
            }
        }

        upsert_sync_cursor_in_tx(&tx, cursor)?;
    }
    tx.commit()?;
    Ok((changed_count, deleted_count))
}

pub fn delete_mail_messages_by_ids(conn: &mut Connection, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut sel_row =
            tx.prepare_cached("SELECT rowid, folder_id, is_read FROM mail_messages WHERE id = ?1")?;
        let mut del_fts = tx.prepare_cached("DELETE FROM mail_fts WHERE rowid = ?1")?;
        let mut del_msg = tx.prepare_cached("DELETE FROM mail_messages WHERE id = ?1")?;
        let mut dec_folder = tx.prepare_cached(
            "
            UPDATE mail_folders
            SET total_item_count = MAX(0, total_item_count - 1),
                unread_item_count = CASE
                    WHEN ?2 = 0 THEN MAX(0, unread_item_count - 1)
                    ELSE unread_item_count
                END
            WHERE id = ?1
            ",
        )?;
        for id in ids {
            if let Some((rowid, folder_id, is_read_i)) = sel_row
                .query_row(params![id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, i32>(2)?,
                    ))
                })
                .optional()?
            {
                del_fts.execute(params![rowid])?;
                del_msg.execute(params![id])?;
                if let Some(fid) = folder_id {
                    dec_folder.execute(params![fid, is_read_i])?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(())
}
