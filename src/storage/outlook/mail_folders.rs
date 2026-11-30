use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::normalize_well_known_alias;
use crate::models::MailFolder;

pub fn upsert_mail_folders(conn: &mut Connection, folders: &[MailFolder]) -> Result<()> {
    if folders.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_mail_folders_in_tx(&tx, folders)?;
    tx.commit()?;
    Ok(())
}

fn upsert_mail_folders_in_tx(tx: &Transaction<'_>, folders: &[MailFolder]) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO mail_folders (
            id, display_name, well_known_name, parent_folder_id,
            child_folder_count, unread_item_count, total_item_count
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT(id) DO UPDATE SET
            display_name = excluded.display_name,
            well_known_name = COALESCE(excluded.well_known_name, mail_folders.well_known_name),
            parent_folder_id = excluded.parent_folder_id,
            child_folder_count = excluded.child_folder_count,
            unread_item_count = excluded.unread_item_count,
            total_item_count = excluded.total_item_count
        ",
    )?;
    for f in folders {
        stmt.execute(params![
            f.id,
            f.display_name,
            f.well_known_name,
            f.parent_folder_id,
            f.child_folder_count,
            f.unread_item_count,
            f.total_item_count,
        ])?;
    }
    Ok(())
}

/// Atomically replaces the cached mail folder snapshot with `folders`, removing folders
/// deleted remotely while preserving existing `well_known_name` metadata on surviving rows.
pub fn replace_mail_folders(conn: &mut Connection, folders: &[MailFolder]) -> Result<()> {
    let tx = conn.transaction()?;
    {
        upsert_mail_folders_in_tx(&tx, folders)?;
        let keep: HashSet<&str> = folders.iter().map(|f| f.id.as_str()).collect();
        let existing_ids: Vec<String> = {
            let mut sel = tx.prepare_cached("SELECT id FROM mail_folders")?;
            let rows = sel.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut del = tx.prepare_cached("DELETE FROM mail_folders WHERE id = ?1")?;
        for id in existing_ids {
            if !keep.contains(id.as_str()) {
                del.execute(params![id])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn list_mail_folders(conn: &Connection) -> Result<Vec<MailFolder>> {
    let mut stmt = conn.prepare_cached(
        "
        SELECT
            id, display_name, well_known_name, parent_folder_id,
            child_folder_count, unread_item_count, total_item_count
        FROM mail_folders
        ORDER BY
            CASE LOWER(COALESCE(well_known_name, ''))
                WHEN 'inbox' THEN 0
                WHEN 'drafts' THEN 1
                WHEN 'sentitems' THEN 2
                WHEN 'deleteditems' THEN 3
                WHEN 'archive' THEN 4
                ELSE 5
            END ASC,
            display_name COLLATE NOCASE ASC,
            id ASC
        ",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(MailFolder {
            id: row.get(0)?,
            display_name: row.get(1)?,
            well_known_name: row.get(2)?,
            parent_folder_id: row.get(3)?,
            child_folder_count: row.get(4)?,
            unread_item_count: row.get(5)?,
            total_item_count: row.get(6)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub fn find_well_known_folder_id(conn: &Connection, well_known: &str) -> Result<Option<String>> {
    let trimmed = well_known.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let alias = normalize_well_known_alias(trimmed);
    let mut stmt = conn.prepare_cached(
        "
        SELECT id FROM mail_folders
        WHERE LOWER(COALESCE(well_known_name, '')) = LOWER(?2)
           OR id = ?1
           OR LOWER(display_name) = LOWER(?1)
        ORDER BY
            CASE
                WHEN LOWER(COALESCE(well_known_name, '')) = LOWER(?2) THEN 0
                WHEN id = ?1 THEN 1
                ELSE 2
            END ASC
        LIMIT 1
        ",
    )?;
    stmt.query_row(params![trimmed, alias], |row| row.get(0))
        .optional()
        .map_err(Into::into)
}
