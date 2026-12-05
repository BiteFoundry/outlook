use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, Row, Transaction};

use super::bool_to_i32;
use crate::models::{TodoList, TodoTask};

pub fn upsert_todo_lists(conn: &mut Connection, lists: &[TodoList]) -> Result<()> {
    if lists.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_todo_lists_in_tx(&tx, lists)?;
    tx.commit()?;
    Ok(())
}

fn upsert_todo_lists_in_tx(tx: &Transaction<'_>, lists: &[TodoList]) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO todo_lists (id, display_name, wellknown_list_name, is_owner, is_shared)
        VALUES (?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(id) DO UPDATE SET
            display_name = excluded.display_name,
            wellknown_list_name = COALESCE(excluded.wellknown_list_name, todo_lists.wellknown_list_name),
            is_owner = excluded.is_owner,
            is_shared = excluded.is_shared
        ",
    )?;
    for list in lists {
        stmt.execute(params![
            list.id,
            list.display_name,
            list.wellknown_list_name,
            bool_to_i32(list.is_owner),
            bool_to_i32(list.is_shared),
        ])?;
    }
    Ok(())
}

/// Atomically reconciles cached To Do lists against a complete snapshot, deleting lists
/// (and their orphaned tasks) removed remotely.
pub fn replace_todo_lists(conn: &mut Connection, lists: &[TodoList]) -> Result<()> {
    let tx = conn.transaction()?;
    {
        upsert_todo_lists_in_tx(&tx, lists)?;
        let keep: HashSet<&str> = lists.iter().map(|l| l.id.as_str()).collect();
        let existing_ids: Vec<String> = {
            let mut sel = tx.prepare_cached("SELECT id FROM todo_lists")?;
            let rows = sel.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut del_list = tx.prepare_cached("DELETE FROM todo_lists WHERE id = ?1")?;
        let mut del_tasks = tx.prepare_cached("DELETE FROM todo_tasks WHERE list_id = ?1")?;
        for id in existing_ids {
            if !keep.contains(id.as_str()) {
                del_tasks.execute(params![id])?;
                del_list.execute(params![id])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn list_todo_lists(conn: &Connection) -> Result<Vec<TodoList>> {
    let mut stmt = conn.prepare_cached(
        "
        SELECT id, display_name, wellknown_list_name, is_owner, is_shared
        FROM todo_lists
        ORDER BY
            CASE WHEN LOWER(COALESCE(wellknown_list_name, '')) = 'defaultlist' THEN 0 ELSE 1 END ASC,
            display_name COLLATE NOCASE ASC,
            id ASC
        ",
    )?;
    let rows = stmt.query_map([], |row| {
        let is_owner_int: i32 = row.get(3)?;
        let is_shared_int: i32 = row.get(4)?;
        Ok(TodoList {
            id: row.get(0)?,
            display_name: row.get(1)?,
            wellknown_list_name: row.get(2)?,
            is_owner: is_owner_int != 0,
            is_shared: is_shared_int != 0,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub fn upsert_todo_tasks(conn: &mut Connection, tasks: &[TodoTask]) -> Result<()> {
    if tasks.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_todo_tasks_in_tx(&tx, tasks)?;
    tx.commit()?;
    Ok(())
}

fn upsert_todo_tasks_in_tx(tx: &Transaction<'_>, tasks: &[TodoTask]) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO todo_tasks (
            id, list_id, title, status, importance, body_plain,
            due_date_iso, reminder_iso, completed_at, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        ON CONFLICT(id) DO UPDATE SET
            list_id = excluded.list_id,
            title = excluded.title,
            status = excluded.status,
            importance = excluded.importance,
            body_plain = excluded.body_plain,
            due_date_iso = excluded.due_date_iso,
            reminder_iso = excluded.reminder_iso,
            completed_at = excluded.completed_at,
            created_at = COALESCE(excluded.created_at, todo_tasks.created_at),
            updated_at = COALESCE(excluded.updated_at, todo_tasks.updated_at)
        ",
    )?;
    for t in tasks {
        stmt.execute(params![
            t.id,
            t.list_id,
            t.title,
            t.status,
            t.importance,
            t.body_plain,
            t.due_date_iso,
            t.reminder_iso,
            t.completed_at,
            t.created_at,
            t.updated_at,
        ])?;
    }
    Ok(())
}

/// Atomically reconciles cached tasks for `list_id` against a complete snapshot.
/// When `include_completed` is false, completed tasks are left intact and only missing
/// active tasks are pruned.
pub fn replace_todo_tasks_for_list(
    conn: &mut Connection,
    list_id: &str,
    include_completed: bool,
    tasks: &[TodoTask],
) -> Result<()> {
    let tx = conn.transaction()?;
    {
        upsert_todo_tasks_in_tx(&tx, tasks)?;
        let keep: HashSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        let existing_ids: Vec<String> = if include_completed {
            let mut sel = tx.prepare_cached("SELECT id FROM todo_tasks WHERE list_id = ?1")?;
            let rows = sel.query_map(params![list_id], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut sel = tx.prepare_cached(
                "SELECT id FROM todo_tasks WHERE list_id = ?1 AND LOWER(status) != 'completed'",
            )?;
            let rows = sel.query_map(params![list_id], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut del = tx.prepare_cached("DELETE FROM todo_tasks WHERE id = ?1")?;
        for id in existing_ids {
            if !keep.contains(id.as_str()) {
                del.execute(params![id])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn list_todo_tasks(
    conn: &Connection,
    list_id: Option<&str>,
    include_completed: bool,
) -> Result<Vec<TodoTask>> {
    let list_filter = list_id.map(str::trim).filter(|s| !s.is_empty());
    let status_clause = if include_completed {
        ""
    } else {
        "AND LOWER(status) != 'completed'"
    };
    let order_clause = "
        ORDER BY
            CASE WHEN LOWER(status) = 'completed' THEN 1 ELSE 0 END ASC,
            CASE WHEN due_date_iso IS NULL OR due_date_iso = '' THEN 1 ELSE 0 END ASC,
            due_date_iso ASC,
            CASE LOWER(importance)
                WHEN 'high' THEN 0
                WHEN 'normal' THEN 1
                ELSE 2
            END ASC,
            id ASC
    ";

    if let Some(lid) = list_filter {
        let sql = format!(
            "
            SELECT
                id, list_id, title, status, importance, body_plain,
                due_date_iso, reminder_iso, completed_at, created_at, updated_at
            FROM todo_tasks
            WHERE list_id = ?1
              {status_clause}
            {order_clause}
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![lid], map_todo_task_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let sql = format!(
            "
            SELECT
                id, list_id, title, status, importance, body_plain,
                due_date_iso, reminder_iso, completed_at, created_at, updated_at
            FROM todo_tasks
            WHERE 1 = 1
              {status_clause}
            {order_clause}
            "
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([], map_todo_task_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

pub fn set_todo_task_completed_local(
    conn: &Connection,
    task_id: &str,
    completed: bool,
) -> Result<()> {
    let status = if completed { "completed" } else { "notStarted" };
    let completed_at = completed.then(|| chrono::Utc::now().to_rfc3339());
    let mut stmt =
        conn.prepare_cached("UPDATE todo_tasks SET status = ?2, completed_at = ?3 WHERE id = ?1")?;
    stmt.execute(params![task_id, status, completed_at])?;
    Ok(())
}

pub fn delete_todo_task(conn: &Connection, task_id: &str) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM todo_tasks WHERE id = ?1")?;
    stmt.execute(params![task_id])?;
    Ok(())
}

fn map_todo_task_row(row: &Row<'_>) -> rusqlite::Result<TodoTask> {
    Ok(TodoTask {
        etag: None,
        id: row.get(0)?,
        list_id: row.get(1)?,
        title: row.get(2)?,
        status: row.get(3)?,
        importance: row.get(4)?,
        body_plain: row.get(5)?,
        due_date_iso: row.get(6)?,
        reminder_iso: row.get(7)?,
        completed_at: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}
