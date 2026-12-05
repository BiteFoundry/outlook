//! `outlook` CLI parser, command dispatcher, and shared domain helpers for CLI/HTTP/MCP.

mod account;
mod args;
mod calendar;
mod format;
mod mail;
mod ops;
mod parse;
mod runtime;
mod tasks_contacts;

#[cfg(test)]
mod tests;

pub use args::{Cli, Command, DaemonCommand};
pub use parse::{parse_cli_from, try_fast_help_or_version};

pub(crate) use account::auth_source_label;
pub(crate) use calendar::event_json;
pub(crate) use format::{
    clamp_limit, cursor_scope, default_calendar_window, format_downloaded_attachment_json,
    is_forbidden_error, load_mail_attachment_bytes, mail_cursor_scope, normalize_datetime_iso,
    normalize_mail_importance, normalize_rsvp_response, normalize_todo_due_iso,
    normalize_todo_importance, offset_page, select_mail_attachment, wrap_graph_permission_error,
    CursorPos, PageCursor, FILTER_SCAN_MAX_PAGES,
};
pub(crate) use mail::{
    draft_edit_html, load_cached_mail_list, mail_attachments_public_json, mail_list_json,
    mail_message_public_json, mail_read_json, with_sync_complete_marker, MailListPage, Surface,
};
pub(crate) use runtime::{
    calendar_window_key, check_recipient_addresses, cli_cache_ttl_secs, error_code,
    is_cursor_fresh, json_error_payload, mail_cache_fresh, open_runtime, record_cli_sync_cursor,
    rsvp_action_to_graph_status, todo_tasks_fresh, todo_tasks_key, PARTIAL_FOLDERS_WARNING,
};
pub(crate) use tasks_contacts::{directory_status_json, normalize_todo_edit_due};

use anyhow::Result;
use bitefoundry_runtime::cli::read_text_input;

use crate::{
    auth::{read_external_token_file, LoginOptions},
    config::{AppConfig, Persona},
    serve::{self, ServeOptions},
};

use account::{cmd_doctor, cmd_login, cmd_logout, cmd_tui, cmd_whoami};
use calendar::{
    cmd_calendar_list, cmd_event_create, cmd_event_delete, cmd_event_rsvp, cmd_event_show,
    cmd_update_event,
};
use mail::{dispatch_mail_read_command, dispatch_mail_write_command};
use ops::{
    cmd_preview_local_file, cmd_preview_mail, cmd_sync, cmd_update, dispatch_daemon_command,
};
use tasks_contacts::{
    cmd_contacts, cmd_todo_add, cmd_todo_delete, cmd_todo_done, cmd_todo_lists, cmd_todo_tasks,
    cmd_update_task,
};

pub async fn run_from_env() -> Result<()> {
    let persona = Persona::detect();
    let cli = parse_cli_from(std::env::args_os()).unwrap_or_else(|err| err.exit());
    let json_out = cli.command.as_ref().is_some_and(Command::json_requested);
    let mut cfg = AppConfig::load();
    let theme_override = cli.theme.or_else(|| {
        ["OUTLOOK_THEME", "BITEFOUNDRY_THEME"]
            .into_iter()
            .find_map(|k| {
                std::env::var(k)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            })
    });
    let res = Box::pin(dispatch_command(
        &mut cfg,
        persona,
        cli.command,
        theme_override,
        cli.no_nerd_fonts,
    ))
    .await;
    if let Err(ref err) = res {
        if json_out {
            if let Ok(serialized) = serde_json::to_string_pretty(&json_error_payload(err)) {
                println!("{serialized}");
            }
        }
    }
    res
}

async fn dispatch_command(
    cfg: &mut AppConfig,
    persona: Persona,
    command: Option<Command>,
    theme_override: Option<String>,
    no_nerd_fonts: bool,
) -> Result<()> {
    match command {
        None => Box::pin(cmd_tui(cfg, persona, theme_override, no_nerd_fonts)).await,
        Some(
            cmd @ (Command::Folders { .. }
            | Command::Mail { .. }
            | Command::Read { .. }
            | Command::Search { .. }
            | Command::Download { .. }),
        ) => Box::pin(dispatch_mail_read_command(cfg, cmd, theme_override)).await,
        Some(
            cmd @ (Command::Send { .. }
            | Command::Reply { .. }
            | Command::Forward { .. }
            | Command::EditDraft { .. }
            | Command::Mark { .. }
            | Command::Move { .. }
            | Command::Archive { .. }
            | Command::Delete { .. }),
        ) => Box::pin(dispatch_mail_write_command(cfg, cmd)).await,
        Some(
            cmd @ (Command::Calendar { .. }
            | Command::Event { .. }
            | Command::CreateEvent { .. }
            | Command::UpdateEvent { .. }
            | Command::Rsvp { .. }
            | Command::DeleteEvent { .. }),
        ) => Box::pin(dispatch_calendar_command(cfg, cmd)).await,
        Some(
            cmd @ (Command::Tasks { .. }
            | Command::TaskLists { .. }
            | Command::AddTask { .. }
            | Command::Done { .. }
            | Command::UpdateTask { .. }
            | Command::DeleteTask { .. }
            | Command::Contacts { .. }),
        ) => Box::pin(dispatch_workspace_command(cfg, cmd)).await,
        Some(cmd) => {
            Box::pin(dispatch_account_ops_command(
                cfg,
                persona,
                cmd,
                theme_override,
                no_nerd_fonts,
            ))
            .await
        }
    }
}

async fn dispatch_calendar_command(cfg: &AppConfig, command: Command) -> Result<()> {
    match command {
        Command::Calendar {
            days,
            from,
            to,
            limit,
            offline,
            cached,
            json,
            full,
        } => {
            Box::pin(cmd_calendar_list(
                cfg,
                from.as_deref(),
                to.as_deref(),
                days,
                limit,
                offline,
                cached,
                json,
                !full,
            ))
            .await
        }
        Command::Event {
            event_id,
            offline,
            cached,
            json,
            full,
            compact: _,
        } => Box::pin(cmd_event_show(cfg, &event_id, offline, cached, json, !full)).await,
        Command::CreateEvent {
            subject,
            start,
            end,
            location,
            attendee,
            body,
            body_file,
            online,
            all_day,
            time_zone,
            json,
        } => {
            let body = read_text_input(body.as_deref(), body_file.as_deref())?;
            Box::pin(cmd_event_create(
                cfg, &subject, &start, &end, attendee, location, body, online, all_day, time_zone,
                json,
            ))
            .await
        }
        Command::UpdateEvent {
            event_id,
            subject,
            start,
            end,
            location,
            body,
            if_match,
            json,
        } => {
            Box::pin(cmd_update_event(
                cfg,
                &event_id,
                subject.as_deref(),
                start.as_deref(),
                end.as_deref(),
                location.as_deref(),
                body.as_deref(),
                if_match.as_deref(),
                json,
            ))
            .await
        }
        Command::Rsvp {
            event_id,
            response,
            comment,
            comment_file,
            json,
        } => {
            let comment = read_text_input(comment.as_deref(), comment_file.as_deref())?;
            Box::pin(cmd_event_rsvp(
                cfg,
                &event_id,
                &response,
                comment.as_deref(),
                json,
            ))
            .await
        }
        Command::DeleteEvent {
            event_id,
            yes,
            json,
        } => Box::pin(cmd_event_delete(cfg, &event_id, yes, json)).await,
        _ => unreachable!("non-calendar command routed to dispatch_calendar_command"),
    }
}

async fn dispatch_workspace_command(cfg: &AppConfig, command: Command) -> Result<()> {
    match command {
        Command::Tasks {
            list,
            all,
            limit,
            refresh,
            offline,
            cached,
            json,
        } => {
            Box::pin(cmd_todo_tasks(
                cfg, &list, all, limit, refresh, offline, cached, json,
            ))
            .await
        }
        Command::TaskLists {
            refresh,
            offline,
            cached,
            json,
            limit,
            cursor,
        } => {
            Box::pin(cmd_todo_lists(
                cfg,
                refresh,
                offline,
                cached,
                json,
                limit,
                cursor.as_deref(),
            ))
            .await
        }
        Command::AddTask {
            title,
            list,
            due,
            importance,
            notes,
            notes_file,
            json,
        } => {
            let notes = read_text_input(notes.as_deref(), notes_file.as_deref())?;
            Box::pin(cmd_todo_add(
                cfg,
                &title,
                &list,
                due.as_deref(),
                &importance,
                notes,
                json,
            ))
            .await
        }
        Command::Done {
            task_id,
            list,
            undo,
            json,
        } => Box::pin(cmd_todo_done(cfg, &task_id, &list, !undo, json)).await,
        Command::UpdateTask {
            task_id,
            list,
            title,
            due,
            if_match,
            json,
        } => {
            Box::pin(cmd_update_task(
                cfg,
                &task_id,
                &list,
                title.as_deref(),
                due.as_deref(),
                if_match.as_deref(),
                json,
            ))
            .await
        }
        Command::DeleteTask {
            task_id,
            list,
            yes,
            json,
        } => Box::pin(cmd_todo_delete(cfg, &task_id, &list, yes, json)).await,
        Command::Contacts {
            query,
            limit,
            refresh,
            offline,
            cached,
            json,
        } => {
            Box::pin(cmd_contacts(
                cfg,
                query.as_deref(),
                limit,
                refresh,
                offline,
                cached,
                json,
            ))
            .await
        }
        _ => unreachable!("non-workspace command routed to dispatch_workspace_command"),
    }
}

async fn dispatch_account_ops_command(
    cfg: &mut AppConfig,
    persona: Persona,
    command: Command,
    theme_override: Option<String>,
    no_nerd_fonts: bool,
) -> Result<()> {
    match command {
        Command::Login {
            client_id,
            tenant_id,
            device_code,
            client_secret,
            access_token,
            token_file,
            port,
            json,
        } => {
            let resolved_access_token = match (access_token, token_file) {
                (Some(tok), _) => Some(tok),
                (None, Some(path)) => Some(read_external_token_file(&path, cfg)?.access_token),
                (None, None) => None,
            };
            Box::pin(cmd_login(
                cfg,
                LoginOptions {
                    client_id,
                    tenant_id,
                    device_code,
                    client_secret,
                    access_token: resolved_access_token,
                    port,
                },
                json,
            ))
            .await
        }
        Command::Logout { json } => Box::pin(cmd_logout(cfg, json)).await,
        Command::Whoami { json } => Box::pin(cmd_whoami(cfg, persona, json)).await,
        Command::Doctor { online, json } => Box::pin(cmd_doctor(cfg, persona, online, json)).await,
        Command::Preview {
            message_id,
            attachment,
            offline,
            cols,
            rows,
            protocol,
        } => {
            Box::pin(cmd_preview_mail(
                cfg,
                &message_id,
                attachment.as_deref(),
                offline,
                cols,
                rows,
                protocol.as_deref(),
            ))
            .await
        }
        Command::PreviewFile {
            image_path,
            cols,
            rows,
            protocol,
        } => cmd_preview_local_file(cfg, &image_path, cols, rows, protocol.as_deref()),
        Command::Sync { days, limit, json } => Box::pin(cmd_sync(cfg, days, limit, json)).await,
        Command::Update {
            check,
            force,
            repo,
            json,
        } => Box::pin(cmd_update(cfg, check, force, repo.as_deref(), json)).await,
        Command::Tui => Box::pin(cmd_tui(cfg, persona, theme_override, no_nerd_fonts)).await,
        Command::Serve {
            bind,
            port,
            api_key,
            allow_keyless,
            cors_origin,
            mcp_allow_write,
            mcp_max_output_chars,
        } => {
            let (_auth, graph, storage) = Box::pin(open_runtime(cfg, false)).await?;
            Box::pin(serve::run(
                cfg.clone(),
                graph,
                storage,
                ServeOptions {
                    bind,
                    port,
                    api_key,
                    allow_keyless,
                    cors_origins: cors_origin,
                    mcp_allow_write,
                    mcp_max_output_chars,
                },
            ))
            .await
        }
        Command::Mcp {
            read_only,
            max_output_chars,
        } => {
            let options = crate::mcp::server_config(read_only, max_output_chars);
            Box::pin(crate::mcp::run_with_config(cfg.clone(), options)).await
        }
        Command::Daemon { command } => Box::pin(dispatch_daemon_command(cfg, command)).await,
        _ => unreachable!("non-account-ops command routed to dispatch_account_ops_command"),
    }
}
