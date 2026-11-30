//! SQLite persistence for Outlook Mail, Calendar, Contacts, Microsoft To Do, and sync cursors.

mod calendar_repo;
mod contacts_repo;
mod mail_folders;
mod mail_mutations;
mod mail_repo;
mod mail_upsert;
mod tasks_repo;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::models::SyncCursor;

pub use bitefoundry_sqlite::escape_like;
pub use calendar_repo::{
    apply_calendar_delta, delete_calendar_event, delete_calendar_events_by_ids, get_calendar_event,
    list_calendar_events, replace_calendar_events_in_window, update_event_response_local,
    upsert_calendar_events,
};
pub use contacts_repo::{
    delete_contact, list_contacts, replace_personal_contacts, upsert_contacts,
};
pub use mail_folders::{
    find_well_known_folder_id, list_mail_folders, replace_mail_folders, upsert_mail_folders,
};
pub use mail_mutations::{
    apply_mail_folder_delta, apply_mail_folder_delta_page, delete_mail_messages_by_ids,
    move_mail_folder_local, replace_moved_mail_local, replace_moved_mail_local_ex,
    set_mail_flagged_local, set_mail_read_local,
};
pub(super) use mail_repo::list_mail_summaries_through;
pub use mail_repo::{
    count_smart_folder_messages, existing_mail_id_set, get_mail_message, is_mail_body_loaded,
    list_mail_messages, list_mail_messages_before, list_mail_summaries, list_mail_summaries_before,
    list_mail_summaries_filtered, list_smart_folder_summaries, mail_body_loaded_set,
};
pub use mail_upsert::upsert_mail_messages;
pub use tasks_repo::{
    delete_todo_task, list_todo_lists, list_todo_tasks, replace_todo_lists,
    replace_todo_tasks_for_list, set_todo_task_completed_local, upsert_todo_lists,
    upsert_todo_tasks,
};

pub(super) const MAIL_SELECT_COLS: &str = "
    m.id, m.internet_message_id, m.conversation_id, m.folder_id, m.subject,
    m.from_json, m.to_json, m.cc_json, m.bcc_json, m.reply_to_json,
    m.received_at, m.sent_at, m.last_modified_at, m.is_read, m.is_draft, m.flagged,
    m.importance, m.inference_classification, m.has_attachments, m.body_loaded,
    m.preview, m.body_html, m.body_plain, m.attachments_json,
    m.meeting_request_json, m.web_link, m.sender_json, m.categories_json
";

pub(crate) const MAIL_SUMMARY_SELECT_COLS: &str = "
    m.id, m.internet_message_id, m.conversation_id, m.folder_id, m.subject,
    m.from_json,
    CASE
        WHEN m.to_json != '[]' AND json_valid(m.to_json) THEN json_extract(m.to_json, '$[0]')
        ELSE NULL
    END,
    m.received_at, m.sent_at, m.last_modified_at, m.is_read, m.is_draft,
    m.flagged, m.importance, m.inference_classification, m.has_attachments,
    m.body_loaded, m.preview, m.meeting_request_json, m.web_link,
    m.sender_json, m.categories_json
";

pub(crate) const FOLDER_FILTER_PREDICATE: &str = "
    (
        m.folder_id = ?1
        OR m.folder_id IN (
            SELECT id FROM mail_folders
            WHERE LOWER(COALESCE(well_known_name, '')) = LOWER(?1)
               OR LOWER(display_name) = LOWER(?1)
        )
    )
";

pub(crate) fn normalize_well_known_alias(input: &str) -> &str {
    match input.trim().to_ascii_lowercase().as_str() {
        "trash" | "deleted" => "deleteditems",
        "sent" => "sentitems",
        "junk" | "spam" => "junkemail",
        "draft" => "drafts",
        _ => input.trim(),
    }
}

pub fn get_sync_cursor(conn: &Connection, scope_key: &str) -> Result<Option<SyncCursor>> {
    let mut stmt = conn.prepare_cached(
        "SELECT scope_key, delta_link, history_next_link, last_synced_at FROM sync_cursors WHERE scope_key = ?1",
    )?;
    stmt.query_row(params![scope_key], |row| {
        Ok(SyncCursor {
            scope_key: row.get(0)?,
            delta_link: row.get(1)?,
            history_next_link: row.get(2)?,
            last_synced_at: row.get(3)?,
        })
    })
    .optional()
    .map_err(Into::into)
}

pub fn upsert_sync_cursor(conn: &Connection, cursor: &SyncCursor) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "
        INSERT INTO sync_cursors (scope_key, delta_link, history_next_link, last_synced_at)
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT(scope_key) DO UPDATE SET
            delta_link = excluded.delta_link,
            history_next_link = excluded.history_next_link,
            last_synced_at = excluded.last_synced_at
        ",
    )?;
    stmt.execute(params![
        cursor.scope_key,
        cursor.delta_link,
        cursor.history_next_link,
        cursor.last_synced_at,
    ])?;
    Ok(())
}

pub(super) fn upsert_sync_cursor_in_tx(tx: &Transaction<'_>, cursor: &SyncCursor) -> Result<()> {
    upsert_sync_cursor(tx, cursor)
}

pub(super) fn bool_to_i32(v: bool) -> i32 {
    if v {
        1
    } else {
        0
    }
}
