//! Hybrid FTS5 (`trigram` / `unicode61`) + `LIKE` mail search with contextual snippets.

use anyhow::Result;
use bitefoundry_sqlite::{
    build_contextual_snippet, build_fts5_query, escape_like, should_use_like_fallback, FtsTokenizer,
};
use rusqlite::{params, Connection, Row};

use crate::{models::MailSearchHit, storage::outlook::FOLDER_FILTER_PREDICATE};

const SEARCH_SELECT_COLS: &str = "
    m.id, m.conversation_id, m.folder_id, m.subject, m.from_display,
    m.received_at, m.body_plain, m.preview, m.has_attachments, m.is_read, m.flagged
";

pub fn search_mail(
    conn: &Connection,
    query: &str,
    folder_id: Option<&str>,
    limit: usize,
    trigram_enabled: bool,
) -> Result<Vec<MailSearchHit>> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let folder = folder_id.map(str::trim).filter(|s| !s.is_empty());

    let tokenizer = if trigram_enabled {
        FtsTokenizer::Trigram
    } else {
        FtsTokenizer::Unicode61
    };
    if trigram_enabled && !should_use_like_fallback(trimmed, tokenizer) {
        if let Some(fts_query) = build_fts5_query(trimmed) {
            if let Ok(hits) = run_mail_fts_search(conn, &fts_query, trimmed, folder, limit) {
                return Ok(hits);
            }
        }
    }

    run_mail_like_search(conn, trimmed, folder, limit)
}

fn run_mail_fts_search(
    conn: &Connection,
    fts_query: &str,
    raw_query: &str,
    folder_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<MailSearchHit>> {
    if let Some(folder) = folder_filter {
        let sql = format!(
            "
            SELECT {SEARCH_SELECT_COLS}
            FROM mail_fts f
            JOIN mail_messages m ON m.rowid = f.rowid
            WHERE mail_fts MATCH ?2
              AND {FOLDER_FILTER_PREDICATE}
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?3
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![folder, fts_query, limit as i64], |row| {
            map_mail_search_hit_row(row, raw_query)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let sql = format!(
            "
            SELECT {SEARCH_SELECT_COLS}
            FROM mail_fts f
            JOIN mail_messages m ON m.rowid = f.rowid
            WHERE mail_fts MATCH ?1
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?2
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![fts_query, limit as i64], |row| {
            map_mail_search_hit_row(row, raw_query)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

fn run_mail_like_search(
    conn: &Connection,
    raw_query: &str,
    folder_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<MailSearchHit>> {
    let pattern = format!("%{}%", escape_like(&raw_query.to_lowercase()));
    if let Some(folder) = folder_filter {
        let sql = format!(
            "
            SELECT {SEARCH_SELECT_COLS}
            FROM mail_messages m
            WHERE {FOLDER_FILTER_PREDICATE}
              AND (
                  LOWER(m.subject) LIKE ?2 ESCAPE '\\'
                  OR LOWER(m.from_display) LIKE ?2 ESCAPE '\\'
                  OR LOWER(m.body_plain) LIKE ?2 ESCAPE '\\'
                  OR LOWER(m.preview) LIKE ?2 ESCAPE '\\'
              )
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?3
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![folder, pattern, limit as i64], |row| {
            map_mail_search_hit_row(row, raw_query)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let sql = format!(
            "
            SELECT {SEARCH_SELECT_COLS}
            FROM mail_messages m
            WHERE (
                LOWER(m.subject) LIKE ?1 ESCAPE '\\'
                OR LOWER(m.from_display) LIKE ?1 ESCAPE '\\'
                OR LOWER(m.body_plain) LIKE ?1 ESCAPE '\\'
                OR LOWER(m.preview) LIKE ?1 ESCAPE '\\'
            )
            ORDER BY m.received_at DESC, m.id DESC
            LIMIT ?2
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![pattern, limit as i64], |row| {
            map_mail_search_hit_row(row, raw_query)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

fn map_mail_search_hit_row(row: &Row<'_>, raw_query: &str) -> rusqlite::Result<MailSearchHit> {
    let id: String = row.get(0)?;
    let conversation_id: Option<String> = row.get(1)?;
    let folder_id: Option<String> = row.get(2)?;
    let subject: String = row.get(3)?;
    let from_display: String = row.get(4)?;
    let received_at: String = row.get(5)?;
    let body_plain: String = row.get(6)?;
    let preview: String = row.get(7)?;
    let has_att_int: i32 = row.get(8)?;
    let is_read_int: i32 = row.get(9)?;
    let flagged_int: i32 = row.get(10)?;

    let body_source = if !body_plain.trim().is_empty() {
        body_plain.as_str()
    } else if !preview.trim().is_empty() {
        preview.as_str()
    } else if !subject.trim().is_empty() {
        subject.as_str()
    } else {
        from_display.as_str()
    };
    let snippet = build_contextual_snippet(body_source, raw_query, 120);

    Ok(MailSearchHit {
        id,
        conversation_id,
        folder_id,
        subject,
        from_display,
        received_at,
        snippet,
        has_attachments: has_att_int != 0,
        is_read: is_read_int != 0,
        flagged: flagged_int != 0,
    })
}
