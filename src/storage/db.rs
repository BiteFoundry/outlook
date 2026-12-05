//! Pure Outlook SQLite schema initialization, WAL pragmas, and FTS5 setup.

use anyhow::{Context, Result};
use bitefoundry_sqlite::{
    apply_reader_pragmas, column_exists as sqlite_column_exists,
    ensure_fts5_table as sqlite_ensure_fts5_table, set_user_version,
    table_exists as sqlite_table_exists, user_version, FtsTokenizer, SqlitePoolConfig,
};
use rusqlite::Connection;

const SCHEMA_USER_VERSION_UNICODE61: i64 = 64;
const SCHEMA_USER_VERSION_TRIGRAM: i64 = 65;

/// Initializes tables, indexes, and the FTS5 virtual table; connection PRAGMAs stay as set by `SqlitePool`.
/// Returns `true` if `mail_fts` uses the `trigram` tokenizer, `false` if using `unicode61`.
pub fn init_connection(conn: &Connection, is_memory: bool) -> Result<bool> {
    if !is_memory {
        let current_ver = user_version(conn).unwrap_or(0);
        if current_ver == SCHEMA_USER_VERSION_TRIGRAM
            || current_ver == SCHEMA_USER_VERSION_UNICODE61
        {
            let intact: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='mail_fts')
                     AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='mail_messages')
                     AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_mail_messages_folder_received')
                     AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_calendar_events_start')
                     AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_mail_unread_received')
                     AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_mail_flagged_received')",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if intact {
                return Ok(current_ver == SCHEMA_USER_VERSION_TRIGRAM);
            }
        }

        if current_ver < SCHEMA_USER_VERSION_UNICODE61 {
            conn.execute_batch(
                "
                DROP TABLE IF EXISTS messages_fts;
                DROP TABLE IF EXISTS messages;
                DROP TABLE IF EXISTS conversations;
                DROP TABLE IF EXISTS teams;
                DROP TABLE IF EXISTS members;
                DROP TABLE IF EXISTS presences;
                DROP TABLE IF EXISTS onenote_fts;
                DROP TABLE IF EXISTS onenote_page_details;
                DROP TABLE IF EXISTS onenote_pages;
                DROP TABLE IF EXISTS onenote_sections;
                DROP TABLE IF EXISTS onenote_section_groups;
                DROP TABLE IF EXISTS onenote_notebooks;
                ",
            )
            .context("Failed to drop legacy Teams/OneNote tables")?;

            // Recreate sync_cursors if upgrading from legacy schema lacking `history_next_link`.
            if table_exists(conn, "sync_cursors")
                && !column_exists(conn, "sync_cursors", "history_next_link")
            {
                conn.execute_batch("DROP TABLE IF EXISTS sync_cursors;")
                    .context("Failed to upgrade sync_cursors schema")?;
            }
        }
    }

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS mail_folders (
            id TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            well_known_name TEXT,
            parent_folder_id TEXT,
            child_folder_count INTEGER NOT NULL DEFAULT 0,
            unread_item_count INTEGER NOT NULL DEFAULT 0,
            total_item_count INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS mail_messages (
            id TEXT PRIMARY KEY,
            internet_message_id TEXT,
            conversation_id TEXT,
            folder_id TEXT,
            subject TEXT NOT NULL,
            from_json TEXT,
            sender_json TEXT,
            to_json TEXT NOT NULL,
            cc_json TEXT NOT NULL,
            bcc_json TEXT NOT NULL,
            reply_to_json TEXT NOT NULL DEFAULT '[]',
            from_display TEXT NOT NULL,
            received_at TEXT NOT NULL,
            sent_at TEXT,
            last_modified_at TEXT,
            is_read INTEGER NOT NULL DEFAULT 0,
            is_draft INTEGER NOT NULL DEFAULT 0,
            flagged INTEGER NOT NULL DEFAULT 0,
            importance TEXT NOT NULL,
            inference_classification TEXT,
            categories_json TEXT NOT NULL DEFAULT '[]',
            has_attachments INTEGER NOT NULL DEFAULT 0,
            body_loaded INTEGER NOT NULL DEFAULT 0,
            preview TEXT NOT NULL,
            body_html TEXT NOT NULL,
            body_plain TEXT NOT NULL,
            attachments_json TEXT NOT NULL,
            meeting_request_json TEXT,
            web_link TEXT
        );

        CREATE TABLE IF NOT EXISTS calendar_events (
            id TEXT PRIMARY KEY,
            subject TEXT NOT NULL,
            start_iso TEXT NOT NULL,
            end_iso TEXT NOT NULL,
            time_zone TEXT NOT NULL,
            is_all_day INTEGER NOT NULL DEFAULT 0,
            location TEXT,
            organizer_name TEXT,
            organizer_email TEXT,
            attendees_json TEXT NOT NULL,
            response_status TEXT NOT NULL,
            is_online_meeting INTEGER NOT NULL DEFAULT 0,
            online_meeting_url TEXT,
            body_html TEXT NOT NULL,
            body_plain TEXT NOT NULL,
            is_cancelled INTEGER NOT NULL DEFAULT 0,
            web_link TEXT,
            categories_json TEXT NOT NULL DEFAULT '[]',
            show_as TEXT,
            sensitivity TEXT,
            event_type TEXT,
            has_attachments INTEGER NOT NULL DEFAULT 0,
            is_recurring INTEGER NOT NULL DEFAULT 0,
            recurrence_json TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_calendar_events_start
            ON calendar_events(start_iso ASC);

        CREATE TABLE IF NOT EXISTS contacts (
            id TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            given_name TEXT,
            surname TEXT,
            emails_json TEXT NOT NULL,
            mobile_phone TEXT,
            business_phones_json TEXT NOT NULL,
            company_name TEXT,
            job_title TEXT,
            department TEXT,
            notes TEXT,
            source TEXT NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_contacts_display_name
            ON contacts(display_name COLLATE NOCASE ASC);

        CREATE TABLE IF NOT EXISTS todo_lists (
            id TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            wellknown_list_name TEXT,
            is_owner INTEGER NOT NULL DEFAULT 1,
            is_shared INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS todo_tasks (
            id TEXT PRIMARY KEY,
            list_id TEXT NOT NULL,
            title TEXT NOT NULL,
            status TEXT NOT NULL,
            importance TEXT NOT NULL,
            body_plain TEXT,
            due_date_iso TEXT,
            reminder_iso TEXT,
            completed_at TEXT,
            created_at TEXT,
            updated_at TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_todo_tasks_list_status
            ON todo_tasks(list_id, status);

        CREATE TABLE IF NOT EXISTS sync_cursors (
            scope_key TEXT PRIMARY KEY,
            delta_link TEXT,
            history_next_link TEXT,
            last_synced_at TEXT NOT NULL
        );
        ",
    )
    .context("Failed to create Outlook SQLite schema")?;

    migrate_legacy_outlook_columns(conn)?;

    conn.execute_batch(
        "
        CREATE INDEX IF NOT EXISTS idx_mail_messages_folder_received
            ON mail_messages(folder_id, received_at DESC, id DESC);

        CREATE INDEX IF NOT EXISTS idx_mail_messages_received
            ON mail_messages(received_at DESC, id DESC);

        CREATE INDEX IF NOT EXISTS idx_mail_messages_conv
            ON mail_messages(conversation_id, received_at DESC);

        CREATE INDEX IF NOT EXISTS idx_mail_unread_received
            ON mail_messages(received_at DESC, id DESC) WHERE is_read = 0;

        CREATE INDEX IF NOT EXISTS idx_mail_flagged_received
            ON mail_messages(received_at DESC, id DESC) WHERE flagged = 1;
        ",
    )
    .context("Failed to create mail_messages indexes")?;

    let mail_tokenizer = sqlite_ensure_fts5_table(
        conn,
        "mail_fts",
        &[
            "msg_id UNINDEXED",
            "folder_id UNINDEXED",
            "subject",
            "from_display",
            "body_plain",
        ],
        None,
        None,
    )
    .context("Failed to create FTS5 virtual table (mail_fts)")?;
    let mail_trigram = mail_tokenizer == FtsTokenizer::Trigram;

    if !is_memory {
        // Align FTS rowids with mail_messages.rowid when upgrading from pre-v60 schemas.
        let prev_ver = user_version(conn).unwrap_or(0);
        if prev_ver > 0 && prev_ver < 60 {
            conn.execute_batch(
                "
                DELETE FROM mail_fts;
                INSERT INTO mail_fts(rowid, msg_id, folder_id, subject, from_display, body_plain)
                SELECT rowid, id, COALESCE(folder_id, ''), subject, from_display, body_plain
                FROM mail_messages;
                ",
            )
            .context("Failed to rebuild mail_fts rowids during upgrade")?;
        }

        let version = if mail_trigram {
            SCHEMA_USER_VERSION_TRIGRAM
        } else {
            SCHEMA_USER_VERSION_UNICODE61
        };
        set_user_version(conn, version).context("Failed to set SQLite user_version")?;
    }

    Ok(mail_trigram)
}

fn table_exists(conn: &Connection, table_name: &str) -> bool {
    sqlite_table_exists(conn, table_name).unwrap_or(false)
}

fn column_exists(conn: &Connection, table_name: &str, col_name: &str) -> bool {
    sqlite_column_exists(conn, table_name, col_name).unwrap_or(false)
}

fn migrate_legacy_outlook_columns(conn: &Connection) -> Result<()> {
    if !column_exists(conn, "mail_folders", "child_folder_count") {
        conn.execute_batch(
            "ALTER TABLE mail_folders ADD COLUMN child_folder_count INTEGER NOT NULL DEFAULT 0;",
        )
        .context("Failed to migrate mail_folders.child_folder_count")?;
    }
    let mail_migrations = [
        (
            "internet_message_id",
            "ALTER TABLE mail_messages ADD COLUMN internet_message_id TEXT;",
        ),
        (
            "reply_to_json",
            "ALTER TABLE mail_messages ADD COLUMN reply_to_json TEXT NOT NULL DEFAULT '[]';",
        ),
        (
            "inference_classification",
            "ALTER TABLE mail_messages ADD COLUMN inference_classification TEXT;",
        ),
        (
            "body_loaded",
            "ALTER TABLE mail_messages ADD COLUMN body_loaded INTEGER NOT NULL DEFAULT 0;",
        ),
        (
            "meeting_request_json",
            "ALTER TABLE mail_messages ADD COLUMN meeting_request_json TEXT;",
        ),
        (
            "last_modified_at",
            "ALTER TABLE mail_messages ADD COLUMN last_modified_at TEXT;",
        ),
        (
            "sender_json",
            "ALTER TABLE mail_messages ADD COLUMN sender_json TEXT;",
        ),
        (
            "categories_json",
            "ALTER TABLE mail_messages ADD COLUMN categories_json TEXT NOT NULL DEFAULT '[]';",
        ),
    ];
    for (col, ddl) in mail_migrations {
        if !column_exists(conn, "mail_messages", col) {
            conn.execute_batch(ddl)
                .with_context(|| format!("Failed to migrate mail_messages.{col}"))?;
        }
    }
    let calendar_migrations = [
        (
            "categories_json",
            "ALTER TABLE calendar_events ADD COLUMN categories_json TEXT NOT NULL DEFAULT '[]';",
        ),
        (
            "show_as",
            "ALTER TABLE calendar_events ADD COLUMN show_as TEXT;",
        ),
        (
            "sensitivity",
            "ALTER TABLE calendar_events ADD COLUMN sensitivity TEXT;",
        ),
        (
            "event_type",
            "ALTER TABLE calendar_events ADD COLUMN event_type TEXT;",
        ),
        (
            "has_attachments",
            "ALTER TABLE calendar_events ADD COLUMN has_attachments INTEGER NOT NULL DEFAULT 0;",
        ),
        (
            "is_recurring",
            "ALTER TABLE calendar_events ADD COLUMN is_recurring INTEGER NOT NULL DEFAULT 0;",
        ),
        (
            "recurrence_json",
            "ALTER TABLE calendar_events ADD COLUMN recurrence_json TEXT;",
        ),
    ];
    for (col, ddl) in calendar_migrations {
        if !column_exists(conn, "calendar_events", col) {
            conn.execute_batch(ddl)
                .with_context(|| format!("Failed to migrate calendar_events.{col}"))?;
        }
    }
    Ok(())
}

/// Configures a read-only WAL reader connection for concurrent UI reads.
pub fn init_reader_connection(conn: &Connection) -> Result<()> {
    let cfg = SqlitePoolConfig {
        cache_size_kib: -4000,
        ..SqlitePoolConfig::default()
    };
    apply_reader_pragmas(conn, &cfg).context("Failed to configure SQLite reader PRAGMAs")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const LEGACY_TEAMS_ONENOTE_TABLES: &[&str] = &[
        "conversations",
        "teams",
        "messages",
        "messages_fts",
        "members",
        "presences",
        "onenote_fts",
        "onenote_page_details",
        "onenote_pages",
        "onenote_sections",
        "onenote_section_groups",
        "onenote_notebooks",
    ];

    #[test]
    fn test_pure_outlook_schema_and_user_version_fast_path() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("outlook_fastpath.db");

        let first_trigram = {
            let conn = Connection::open(&db_path).unwrap();
            let trigram = init_connection(&conn, false).unwrap();
            let ver = user_version(&conn).unwrap();
            assert_eq!(
                ver,
                if trigram {
                    SCHEMA_USER_VERSION_TRIGRAM
                } else {
                    SCHEMA_USER_VERSION_UNICODE61
                }
            );
            for required in [
                "mail_folders",
                "mail_messages",
                "mail_fts",
                "calendar_events",
                "contacts",
                "todo_lists",
                "todo_tasks",
                "sync_cursors",
            ] {
                assert!(table_exists(&conn, required), "{required} should exist");
            }
            for legacy in LEGACY_TEAMS_ONENOTE_TABLES {
                assert!(
                    !table_exists(&conn, legacy),
                    "legacy {legacy} must not exist"
                );
            }
            trigram
        };

        let conn2 = Connection::open(&db_path).unwrap();
        assert_eq!(init_connection(&conn2, false).unwrap(), first_trigram);

        let reader = Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        init_reader_connection(&reader).unwrap();
        let reader_cache: i32 = reader
            .query_row("PRAGMA cache_size;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(reader_cache, -4000);
    }

    #[test]
    fn existing_db_without_partial_mail_indexes_gets_them_on_open() {
        let dir = tempdir().unwrap();
        let conn = Connection::open(dir.path().join("partial_indexes.db")).unwrap();
        init_connection(&conn, false).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_mail_unread_received; DROP INDEX idx_mail_flagged_received;",
        )
        .unwrap();
        assert_eq!(user_version(&conn).unwrap(), SCHEMA_USER_VERSION_TRIGRAM);

        init_connection(&conn, false).unwrap();

        for name in ["idx_mail_unread_received", "idx_mail_flagged_received"] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{name} should exist after one open");
        }
    }

    #[test]
    fn test_drops_legacy_teams_and_onenote_tables_on_upgrade() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy_teams.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE conversations (conv_key TEXT PRIMARY KEY);
                CREATE TABLE teams (team_id TEXT PRIMARY KEY);
                CREATE TABLE messages (msg_key TEXT PRIMARY KEY);
                CREATE VIRTUAL TABLE messages_fts USING fts5(msg_key UNINDEXED, body_plain);
                CREATE TABLE members (conv_key TEXT, user_id TEXT);
                CREATE TABLE presences (user_id TEXT PRIMARY KEY);
                CREATE TABLE onenote_notebooks (notebook_key TEXT PRIMARY KEY);
                CREATE TABLE sync_cursors (scope_key TEXT PRIMARY KEY, delta_link TEXT, oldest_msg_ts TEXT, synced_at TEXT NOT NULL);
                PRAGMA user_version = 53;
                ",
            )
            .unwrap();
        }

        let conn = Connection::open(&db_path).unwrap();
        init_connection(&conn, false).unwrap();
        for legacy in LEGACY_TEAMS_ONENOTE_TABLES {
            assert!(!table_exists(&conn, legacy));
        }
        assert!(column_exists(&conn, "sync_cursors", "history_next_link"));
        assert!(column_exists(&conn, "mail_messages", "body_loaded"));
    }

    fn journal_pragmas(conn: &Connection) -> (String, i64, i64) {
        let get = |name| conn.query_row(&format!("PRAGMA {name};"), [], |row| row.get::<_, i64>(0));
        let journal = conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
            .unwrap();
        (
            journal,
            get("synchronous").unwrap(),
            get("mmap_size").unwrap(),
        )
    }

    #[test]
    fn init_connection_preserves_pool_journal_settings() {
        let dir = tempdir().unwrap();
        let conn = Connection::open(dir.path().join("network.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = DELETE; PRAGMA synchronous = FULL; PRAGMA mmap_size = 0;",
        )
        .unwrap();
        init_connection(&conn, false).unwrap();
        assert_eq!(journal_pragmas(&conn), ("delete".to_string(), 2, 0));
    }

    #[test]
    fn storage_open_keeps_pool_writer_pragmas() {
        let dir = tempdir().unwrap();
        let storage = crate::storage::Storage::open(&dir.path().join("local.db")).unwrap();
        let conn = storage.conn().lock().unwrap();
        let (journal, synchronous, _) = journal_pragmas(&conn);
        assert_eq!((journal.as_str(), synchronous), ("wal", 1));
    }
}
