use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, Row, Transaction};

use super::escape_like;
use crate::models::ContactItem;

pub fn upsert_contacts(conn: &mut Connection, contacts: &[ContactItem]) -> Result<()> {
    if contacts.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_contacts_in_tx(&tx, contacts)?;
    tx.commit()?;
    Ok(())
}

fn upsert_contacts_in_tx(tx: &Transaction<'_>, contacts: &[ContactItem]) -> Result<()> {
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO contacts (
            id, display_name, given_name, surname, emails_json,
            mobile_phone, business_phones_json, company_name, job_title,
            department, notes, source
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        ON CONFLICT(id) DO UPDATE SET
            display_name = excluded.display_name,
            given_name = excluded.given_name,
            surname = excluded.surname,
            emails_json = excluded.emails_json,
            mobile_phone = excluded.mobile_phone,
            business_phones_json = excluded.business_phones_json,
            company_name = excluded.company_name,
            job_title = excluded.job_title,
            department = excluded.department,
            notes = excluded.notes,
            source = excluded.source
        ",
    )?;
    for c in contacts {
        let emails_json = serde_json::to_string(&c.email_addresses)?;
        let business_phones_json = serde_json::to_string(&c.business_phones)?;
        stmt.execute(params![
            c.id,
            c.display_name,
            c.given_name,
            c.surname,
            emails_json,
            c.mobile_phone,
            business_phones_json,
            c.company_name,
            c.job_title,
            c.department,
            c.notes,
            c.source,
        ])?;
    }
    Ok(())
}

/// Atomically reconciles personal Outlook contacts (`source = 'contact'`) against a complete
/// `/me/contacts` snapshot while preserving cached directory entries.
pub fn replace_personal_contacts(conn: &mut Connection, contacts: &[ContactItem]) -> Result<()> {
    let tx = conn.transaction()?;
    {
        upsert_contacts_in_tx(&tx, contacts)?;
        let keep: HashSet<&str> = contacts.iter().map(|c| c.id.as_str()).collect();
        let existing_ids: Vec<String> = {
            let mut sel = tx.prepare_cached("SELECT id FROM contacts WHERE source = 'contact'")?;
            let rows = sel.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut del = tx.prepare_cached("DELETE FROM contacts WHERE id = ?1")?;
        for id in existing_ids {
            if !keep.contains(id.as_str()) {
                del.execute(params![id])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn list_contacts(
    conn: &Connection,
    query: Option<&str>,
    limit: usize,
) -> Result<Vec<ContactItem>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let q = query.map(str::trim).filter(|s| !s.is_empty());
    if let Some(q_str) = q {
        let pattern = format!("%{}%", escape_like(&q_str.to_lowercase()));
        let mut stmt = conn.prepare_cached(
            "
            SELECT
                id, display_name, given_name, surname, emails_json,
                mobile_phone, business_phones_json, company_name, job_title,
                department, notes, source
            FROM contacts
            WHERE LOWER(display_name) LIKE ?1 ESCAPE '\\'
               OR LOWER(COALESCE(given_name, '')) LIKE ?1 ESCAPE '\\'
               OR LOWER(COALESCE(surname, '')) LIKE ?1 ESCAPE '\\'
               OR LOWER(emails_json) LIKE ?1 ESCAPE '\\'
               OR LOWER(COALESCE(mobile_phone, '')) LIKE ?1 ESCAPE '\\'
               OR LOWER(COALESCE(company_name, '')) LIKE ?1 ESCAPE '\\'
               OR LOWER(COALESCE(job_title, '')) LIKE ?1 ESCAPE '\\'
               OR LOWER(COALESCE(department, '')) LIKE ?1 ESCAPE '\\'
            ORDER BY display_name COLLATE NOCASE ASC, id ASC
            LIMIT ?2
            ",
        )?;
        let rows = stmt.query_map(params![pattern, limit as i64], map_contact_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let mut stmt = conn.prepare_cached(
            "
            SELECT
                id, display_name, given_name, surname, emails_json,
                mobile_phone, business_phones_json, company_name, job_title,
                department, notes, source
            FROM contacts
            ORDER BY display_name COLLATE NOCASE ASC, id ASC
            LIMIT ?1
            ",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_contact_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

pub fn delete_contact(conn: &Connection, contact_id: &str) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM contacts WHERE id = ?1")?;
    stmt.execute(params![contact_id])?;
    Ok(())
}

fn map_contact_row(row: &Row<'_>) -> rusqlite::Result<ContactItem> {
    let emails_json: String = row.get(4)?;
    let business_phones_json: String = row.get(6)?;
    let email_addresses: Vec<String> = serde_json::from_str(&emails_json).unwrap_or_default();
    let business_phones: Vec<String> =
        serde_json::from_str(&business_phones_json).unwrap_or_default();

    Ok(ContactItem {
        id: row.get(0)?,
        display_name: row.get(1)?,
        given_name: row.get(2)?,
        surname: row.get(3)?,
        email_addresses,
        mobile_phone: row.get(5)?,
        business_phones,
        company_name: row.get(7)?,
        job_title: row.get(8)?,
        department: row.get(9)?,
        notes: row.get(10)?,
        source: row.get(11)?,
    })
}
