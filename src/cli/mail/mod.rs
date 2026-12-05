//! Mail folder, listing, reading, composing, mutation, attachment download, and search commands.

mod format;
mod list;
mod read;
mod write;

use anyhow::Result;
use bitefoundry_runtime::cli::{read_required_text_input, read_text_input};

use crate::config::AppConfig;

use super::Command;

pub(crate) use format::{
    load_cached_mail_list, mail_attachments_public_json, mail_list_json, mail_message_public_json,
    mail_read_json, with_sync_complete_marker, MailListPage, Surface,
};
#[cfg(test)]
pub(crate) use format::{render_mail_list_print_lines, render_mail_read_print_lines};

#[cfg(test)]
pub(super) use list::format_mail_folders_lines;
use list::{cmd_folders, cmd_mail_list};
pub(super) use read::load_mail_message;
use read::{cmd_mail_download, cmd_mail_read, cmd_mail_search};

pub(crate) use write::draft_edit_html;
use write::{
    cmd_edit_draft, cmd_mail_delete, cmd_mail_forward, cmd_mail_mark, cmd_mail_move,
    cmd_mail_reply, cmd_mail_send,
};

pub(super) async fn dispatch_mail_read_command(
    cfg: &AppConfig,
    command: Command,
    theme_override: Option<String>,
) -> Result<()> {
    match command {
        Command::Folders {
            refresh,
            offline,
            cached,
            json,
            limit,
            cursor,
        } => {
            Box::pin(cmd_folders(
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
        Command::Mail {
            folder,
            limit,
            unread,
            flagged,
            focused,
            refresh,
            offline,
            cached,
            json,
            full,
            cursor,
            compact: _,
            print,
            pager,
        } => {
            Box::pin(cmd_mail_list(
                cfg,
                &folder,
                limit,
                unread,
                flagged,
                focused,
                refresh,
                offline,
                cached,
                json,
                !full,
                cursor.as_deref(),
                print || pager,
                pager,
                theme_override.as_deref(),
            ))
            .await
        }
        Command::Read {
            message_id,
            raw_html,
            mark_read,
            preview_images,
            offline,
            cached,
            json,
            full,
            compact: _,
            print,
            pager,
        } => {
            Box::pin(cmd_mail_read(
                cfg,
                &message_id,
                raw_html,
                mark_read,
                preview_images,
                offline,
                cached,
                json,
                !full,
                print || pager,
                pager,
                theme_override.as_deref(),
            ))
            .await
        }
        Command::Search {
            query,
            folder,
            remote,
            limit,
            json,
            full,
            cursor,
        } => {
            Box::pin(cmd_mail_search(
                cfg,
                &query,
                folder.as_deref(),
                remote,
                limit,
                json,
                !full,
                cursor.as_deref(),
            ))
            .await
        }
        Command::Download {
            message_id,
            attachment,
            dir,
            offline,
            json,
        } => {
            Box::pin(cmd_mail_download(
                cfg,
                &message_id,
                attachment.as_deref(),
                dir.as_deref(),
                offline,
                json,
            ))
            .await
        }
        _ => unreachable!("non-mail-read command routed to dispatch_mail_read_command"),
    }
}

pub(super) async fn dispatch_mail_write_command(cfg: &AppConfig, command: Command) -> Result<()> {
    match command {
        Command::Send {
            to,
            cc,
            bcc,
            subject,
            body,
            body_file,
            attach,
            inline,
            importance,
            json,
        } => {
            let body = read_text_input(body.as_deref(), body_file.as_deref())?;
            Box::pin(cmd_mail_send(
                cfg,
                to,
                cc,
                bcc,
                &subject,
                body,
                attach,
                inline,
                &importance,
                json,
            ))
            .await
        }
        Command::Reply {
            message_id,
            body_md,
            body_file,
            all,
            json,
        } => {
            let body =
                read_required_text_input(body_md.as_deref(), body_file.as_deref(), "reply body")?;
            Box::pin(cmd_mail_reply(cfg, &message_id, &body, all, json)).await
        }
        Command::Forward {
            message_id,
            to,
            comment_md,
            comment_file,
            json,
        } => {
            let comment = read_text_input(comment_md.as_deref(), comment_file.as_deref())?;
            Box::pin(cmd_mail_forward(
                cfg,
                &message_id,
                to,
                comment.as_deref().unwrap_or(""),
                json,
            ))
            .await
        }
        Command::EditDraft {
            message_id,
            subject,
            body,
            body_file,
            body_html,
            body_html_file,
            if_match,
            json,
        } => {
            let body = read_text_input(body.as_deref(), body_file.as_deref())?;
            let body_html = read_text_input(body_html.as_deref(), body_html_file.as_deref())?;
            Box::pin(cmd_edit_draft(
                cfg,
                &message_id,
                subject.as_deref(),
                body.as_deref(),
                body_html.as_deref(),
                if_match.as_deref(),
                json,
            ))
            .await
        }
        Command::Mark {
            message_id,
            read,
            unread,
            flag,
            unflag,
            json,
        } => {
            let is_read = read.then_some(true).or_else(|| unread.then_some(false));
            let flagged = flag.then_some(true).or_else(|| unflag.then_some(false));
            Box::pin(cmd_mail_mark(cfg, &message_id, is_read, flagged, json)).await
        }
        Command::Move {
            message_id,
            dest_folder,
            json,
            full,
        } => Box::pin(cmd_mail_move(cfg, &message_id, &dest_folder, json, full)).await,
        Command::Archive {
            message_id,
            json,
            full,
        } => Box::pin(cmd_mail_move(cfg, &message_id, "archive", json, full)).await,
        Command::Delete {
            message_id,
            yes,
            json,
        } => Box::pin(cmd_mail_delete(cfg, &message_id, yes, json)).await,
        _ => unreachable!("non-mail-write command routed to dispatch_mail_write_command"),
    }
}
