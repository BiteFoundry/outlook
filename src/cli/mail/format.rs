//! Shared mail JSON projection, cached pagination, and terminal/ANSI formatting helpers.

use std::collections::HashSet;

use anyhow::Result;
use bitefoundry_theme::TerminalColorTier;
use bitefoundry_tui_chrome::print_lines_with_pager;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use serde_json::json;

use crate::{
    config::{self, AppConfig},
    models::MailMessage,
    safe_text::{sanitize_terminal_inline, sanitize_terminal_text},
    storage::Storage,
    ui::{mail_view, theme::Theme},
};

use super::super::format::truncate_single_line;

pub(crate) struct MailListPage {
    pub messages: Vec<MailMessage>,
    pub has_more: Option<bool>,
    pub next_cursor: Option<String>,
    /// `false` when this listing ran a first folder sync that stopped at the interactive page budget.
    pub sync_complete: bool,
}

/// Adds `"sync_complete": false` to a mail list response whose folder is still being bootstrapped
/// (see `sync::sync_mail_folder_for_listing`). The key is absent in every other case.
pub(crate) fn with_sync_complete_marker(
    mut out: serde_json::Value,
    sync_complete: bool,
) -> serde_json::Value {
    if !sync_complete {
        out["sync_complete"] = json!(false);
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn load_cached_mail_list(
    storage: &Storage,
    folder_id: &str,
    unread_only: bool,
    flagged_only: bool,
    focused_only: bool,
    limit: usize,
    full: bool,
    before: Option<(&str, &str)>,
    scope: &str,
) -> Result<MailListPage> {
    let fetch_limit = limit.saturating_add(1);
    let mut messages = if full {
        storage.list_mail_messages_before(
            Some(folder_id),
            unread_only,
            flagged_only,
            focused_only,
            fetch_limit,
            before,
        )?
    } else {
        storage.list_mail_summaries_before(
            Some(folder_id),
            unread_only,
            flagged_only,
            focused_only,
            fetch_limit,
            before,
        )?
    };
    let has_more = messages.len() > limit;
    if has_more {
        messages.truncate(limit);
    }
    let next_cursor = if has_more {
        messages
            .last()
            .map(|last| format!("c:{scope}:{}|{}", last.received_at, last.id))
    } else {
        None
    };
    Ok(MailListPage {
        messages,
        has_more: Some(has_more),
        next_cursor,
        sync_complete: true,
    })
}

#[derive(Clone, Copy)]
pub(crate) enum Surface {
    Cli,
    Mcp,
}

pub(crate) fn mail_attachments_public_json(
    attachments: &[crate::models::MailAttachment],
) -> serde_json::Value {
    serde_json::Value::Array(
        attachments
            .iter()
            .map(|src| {
                let mut val = json!(src);
                if let Some(obj) = val.as_object_mut() {
                    obj.remove("content_bytes_b64");
                    let cached = src
                        .content_bytes_b64
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    obj.insert("content_cached".into(), json!(cached));
                }
                val
            })
            .collect(),
    )
}

/// Full message JSON for CLI/MCP output. Attachment bytes are omitted.
pub(crate) fn mail_message_public_json(msg: &MailMessage) -> serde_json::Value {
    let mut value = json!(msg);
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "attachments".into(),
            mail_attachments_public_json(&msg.attachments),
        );
    }
    value
}

pub(crate) fn mail_list_json(messages: &[MailMessage], compact: bool) -> serde_json::Value {
    if !compact {
        return serde_json::Value::Array(messages.iter().map(mail_message_public_json).collect());
    }
    serde_json::Value::Array(
        messages
            .iter()
            .map(|msg| {
                json!({
                    "id": msg.id,
                    "subject": msg.subject,
                    "from": msg.from,
                    "received_at": msg.received_at,
                    "is_read": msg.is_read,
                    "is_draft": msg.is_draft,
                    "flagged": msg.flagged,
                    "has_attachments": msg.has_attachments,
                })
            })
            .collect(),
    )
}

pub(crate) fn mail_read_json(
    msg: &MailMessage,
    compact: bool,
    surface: Surface,
) -> serde_json::Value {
    if !compact {
        return json!({ "message": mail_message_public_json(msg) });
    }
    let omitted_attachments: Option<usize> = if msg.body_loaded {
        Some(msg.attachments.len())
    } else if !msg.has_attachments {
        Some(0)
    } else {
        None
    };
    let hint = match surface {
        Surface::Cli => format!("outlook read {} --json --full", msg.id),
        Surface::Mcp => "Call get_message with compact:false for body_html and attachment metadata; use download_attachment for attachment bytes.".to_string(),
    };
    let mut message_obj = json!({
        "id": msg.id,
        "conversation_id": msg.conversation_id,
        "folder_id": msg.folder_id,
        "subject": msg.subject,
        "from": msg.from,
        "to_recipients": msg.to_recipients,
        "cc_recipients": msg.cc_recipients,
        "bcc_recipients": msg.bcc_recipients,
        "reply_to": msg.reply_to,
        "received_at": msg.received_at,
        "sent_at": msg.sent_at,
        "is_read": msg.is_read,
        "is_draft": msg.is_draft,
        "flagged": msg.flagged,
        "importance": msg.importance,
        "has_attachments": msg.has_attachments,
        "meeting_request": msg.meeting_request,
        "body_loaded": msg.body_loaded,
        "preview": msg.preview,
        "body_plain": if msg.body_loaded { json!(msg.body_plain) } else { serde_json::Value::Null },
        "omitted": {
            "attachments": omitted_attachments,
            "fields": [
                "body_html",
                "internet_message_id",
                "inference_classification",
                "last_modified_at",
                "web_link"
            ],
        },
        "hint": hint,
    });
    if let Some(obj) = message_obj.as_object_mut() {
        if let Some(ref sender) = msg.sender {
            obj.insert("sender".into(), json!(sender));
        }
        if !msg.categories.is_empty() {
            obj.insert("categories".into(), json!(msg.categories));
        }
        if let Some(ref etag) = msg.etag {
            obj.insert("etag".into(), json!(etag));
        }
    }
    json!({ "message": message_obj })
}

fn resolve_print_theme_and_tier(
    cfg: &AppConfig,
    theme_override: Option<&str>,
) -> (Theme, TerminalColorTier) {
    let cfg_dir = config::config_dir();
    let theme = Theme::resolve_theme(
        cfg.theme,
        cfg.theme_name.as_deref(),
        theme_override,
        &cfg_dir,
    );
    let tier = if theme.no_color {
        TerminalColorTier::NoColor
    } else {
        bitefoundry_theme::detect_terminal_tier()
    };
    (theme, tier)
}

fn detect_print_width() -> usize {
    ratatui::crossterm::terminal::size()
        .map(|(w, _)| usize::from(w))
        .unwrap_or(100)
        .clamp(40, 140)
}

/// Renders a mail listing as styled Ratatui [`Line`]s for `-p` / `--print` output.
pub(crate) fn render_mail_list_print_lines(
    folder: &str,
    messages: &[MailMessage],
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let header_folder = sanitize_terminal_inline(folder).into_owned();
    lines.push(Line::from(vec![
        Span::styled(
            format!("# Mail · {header_folder}"),
            theme.accent_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" ({} messages)", messages.len()),
            theme.muted_style(),
        ),
    ]));
    if messages.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("No messages found in '{header_folder}'."),
            theme.muted_style(),
        )));
        return lines;
    }
    lines.push(Line::default());
    for m in messages {
        let unread_mark = if m.is_read { " " } else { "*" };
        let flag_mark = if m.flagged { "!" } else { " " };
        let att_mark = if m.has_attachments { "@" } else { " " };
        let subj_style = if m.is_read {
            theme.muted_style()
        } else {
            theme.subject_style().add_modifier(Modifier::BOLD)
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("{unread_mark}{flag_mark}{att_mark} "),
                if !m.is_read || m.flagged {
                    theme.accent_style().add_modifier(Modifier::BOLD)
                } else {
                    theme.muted_style()
                },
            ),
            Span::styled(
                format!("[{}] ", sanitize_terminal_inline(&m.received_at)),
                theme.muted_style(),
            ),
            Span::styled(
                format!("{} ", sanitize_terminal_inline(&m.from_display())),
                theme.author(&m.from_display()),
            ),
            Span::styled("| ", theme.subtle_style()),
            Span::styled(truncate_single_line(m.effective_subject(), 60), subj_style),
            Span::styled(
                format!(" ({})", sanitize_terminal_inline(&m.id)),
                theme.muted_style(),
            ),
        ]));
    }
    lines
}

/// Renders a mail message as styled Ratatui [`Line`]s using the TUI mail reader renderer
/// for `-p` / `--print` and `--pager` output.
pub(crate) fn render_mail_read_print_lines(
    msg: &MailMessage,
    raw_html: bool,
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    if !raw_html {
        let expanded = HashSet::new();
        let rendered = mail_view::build_reader_lines_with_opts(
            std::slice::from_ref(msg),
            &expanded,
            &expanded,
            theme,
            width.max(40),
            None,
            (0, 0),
            false,
        );
        return rendered.into_iter().map(|rl| rl.line).collect();
    }

    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(
            "Subject: ",
            theme.accent_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            sanitize_terminal_inline(msg.effective_subject()).into_owned(),
            theme.subject_style().add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("From: ", theme.muted_style()),
        Span::styled(
            sanitize_terminal_inline(&msg.from_display()).into_owned(),
            theme.author(&msg.from_display()),
        ),
    ]));
    lines.push(Line::from(Span::styled(
        "─".repeat(width.clamp(16, 80)),
        theme.subtle_style(),
    )));
    for raw_line in sanitize_terminal_text(&msg.body_html).lines() {
        lines.push(Line::from(Span::styled(
            raw_line.to_string(),
            theme.code_style(),
        )));
    }
    lines
}

#[allow(clippy::too_many_arguments)]
pub(super) fn print_mail_list_output(
    cfg: &AppConfig,
    folder: &str,
    folder_id: &str,
    page: MailListPage,
    json_out: bool,
    compact: bool,
    print_ansi: bool,
    use_pager: bool,
    theme_override: Option<&str>,
) -> Result<()> {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&with_sync_complete_marker(
                json!({
                    "folder": folder_id,
                    "messages": mail_list_json(&page.messages, compact),
                    "returned": page.messages.len(),
                    "has_more": page.has_more,
                    "next_cursor": page.next_cursor,
                }),
                page.sync_complete,
            ))?
        );
    } else if print_ansi {
        let (theme, tier) = resolve_print_theme_and_tier(cfg, theme_override);
        let lines = render_mail_list_print_lines(folder, &page.messages, &theme);
        print_lines_with_pager(&lines, tier, use_pager)?;
    } else if page.messages.is_empty() {
        println!(
            "No messages found in '{}'.",
            sanitize_terminal_inline(folder)
        );
    } else {
        for m in &page.messages {
            let unread_mark = if m.is_read { " " } else { "*" };
            let flag_mark = if m.flagged { "!" } else { " " };
            let att_mark = if m.has_attachments { "@" } else { " " };
            println!(
                "{unread_mark}{flag_mark}{att_mark} [{}] {} | {} ({})",
                sanitize_terminal_inline(&m.received_at),
                sanitize_terminal_inline(&m.from_display()),
                truncate_single_line(m.effective_subject(), 60),
                sanitize_terminal_inline(&m.id)
            );
        }
    }
    Ok(())
}

pub(super) fn print_mail_read_text(msg: &MailMessage, raw_html: bool) {
    println!(
        "Subject: {}",
        sanitize_terminal_inline(msg.effective_subject())
    );
    println!("From: {}", sanitize_terminal_inline(&msg.from_display()));
    if !msg.to_recipients.is_empty() {
        let to_list: Vec<String> = msg
            .to_recipients
            .iter()
            .map(|r| sanitize_terminal_inline(&r.display()).into_owned())
            .collect();
        println!("To: {}", to_list.join(", "));
    }
    if !msg.cc_recipients.is_empty() {
        let cc_list: Vec<String> = msg
            .cc_recipients
            .iter()
            .map(|r| sanitize_terminal_inline(&r.display()).into_owned())
            .collect();
        println!("Cc: {}", cc_list.join(", "));
    }
    if !msg.bcc_recipients.is_empty() {
        let bcc_list: Vec<String> = msg
            .bcc_recipients
            .iter()
            .map(|r| sanitize_terminal_inline(&r.display()).into_owned())
            .collect();
        println!("Bcc: {}", bcc_list.join(", "));
    }
    println!(
        "Date: {} | read={} | flagged={} | importance={}",
        sanitize_terminal_inline(&msg.received_at),
        msg.is_read,
        msg.flagged,
        sanitize_terminal_inline(&msg.importance)
    );
    if !msg.attachments.is_empty() {
        println!("Attachments ({}):", msg.attachments.len());
        for (idx, att) in msg.attachments.iter().enumerate() {
            println!(
                "  [{idx}] {} ({}, {} bytes, id={})",
                sanitize_terminal_inline(&att.name),
                sanitize_terminal_inline(&att.content_type),
                att.size,
                sanitize_terminal_inline(&att.id)
            );
        }
    }
    println!("---");
    if raw_html {
        println!("{}", sanitize_terminal_text(&msg.body_html));
    } else {
        let body = if !msg.body_plain.trim().is_empty() {
            msg.body_plain.trim().to_string()
        } else {
            let blocks = crate::parser::parse_message_blocks(&msg.body_html, &msg.attachments);
            crate::parser::blocks_to_plain(&blocks)
        };
        println!("{}", sanitize_terminal_text(&body));
    }
    if !msg.body_loaded {
        eprintln!(
            "note: body not loaded; showing preview only. Run 'outlook read {} --json --full' online to fetch it.",
            sanitize_terminal_inline(&msg.id)
        );
    }
}

pub(super) fn print_mail_read_ansi(
    cfg: &AppConfig,
    msg: &MailMessage,
    raw_html: bool,
    use_pager: bool,
    theme_override: Option<&str>,
) -> Result<()> {
    let (theme, tier) = resolve_print_theme_and_tier(cfg, theme_override);
    let width = detect_print_width();
    let lines = render_mail_read_print_lines(msg, raw_html, &theme, width);
    print_lines_with_pager(&lines, tier, use_pager)?;
    if !msg.body_loaded {
        eprintln!(
            "note: body not loaded; showing preview only. Run 'outlook read {} --json --full' online to fetch it.",
            sanitize_terminal_inline(&msg.id)
        );
    }
    Ok(())
}
