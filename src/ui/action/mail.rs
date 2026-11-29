//! Mail folder/message mutations, compose/draft lifecycle, attachments, links, and clipboard paste.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::img_preview;
use crate::parser;
use crate::ui::app::{AppState, Focus, NarrowPane, UiMsg, UiState};
use crate::ui::composer;
use crate::ui::nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use crate::ui::overlays::links::LinkExtractorOverlay;
use crate::ui::overlays::mail_compose::{MailComposeMode, MailComposeOverlay};
use crate::ui::overlays::{Overlay, OverlayKind};

use super::{dispatch, stash_open_compose, Action, DispatchOutcome};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> DispatchOutcome {
    match action {
        Action::SelectMailFolder(folder_id) => {
            ui.active_nav_tab = TAB_MAIL;
            app.select_mail_folder(ui, folder_id);
            ui.narrow_pane = NarrowPane::List;
            ui.set_focus(Focus::List);
        }
        Action::OpenMailCompose => {
            let mode = MailComposeMode::New;
            let mut compose = match app.draft_store.get_mail(&mode.draft_key()) {
                Some(entry) => MailComposeOverlay::from_draft_entry(mode, entry),
                None => MailComposeOverlay::new(),
            };
            app.sync_compose_contacts_if_needed(&mut compose);
            ui.close_overlays_of(OverlayKind::MailCompose);
            ui.push_overlay(Overlay::mail_compose(compose));
        }
        Action::StartNewMailCompose => {
            if let Err(err) = stash_open_compose(app, ui) {
                ui.error(format!("Cannot save draft locally: {err:#}"));
                return DispatchOutcome::Handled(false);
            }
            let mut compose = MailComposeOverlay::new();
            app.sync_compose_contacts_if_needed(&mut compose);
            ui.close_overlays_of(OverlayKind::MailCompose);
            ui.push_overlay(Overlay::mail_compose(compose));
        }
        Action::ComposeTo(email) => {
            let compose = MailComposeOverlay::new_to(email);
            ui.close_overlays_of(OverlayKind::MailCompose);
            ui.push_overlay(Overlay::mail_compose(compose));
        }
        Action::MailReply { reply_all } => {
            if let Some(mail) = app.active_mail().cloned() {
                let mut compose = MailComposeOverlay::reply(&mail, reply_all, &app.my_email);
                if let Some(saved) = app.draft_store.get_mail(&compose.mode.draft_key()) {
                    compose = compose.resume_thread_draft(saved);
                }
                app.sync_compose_contacts_if_needed(&mut compose);
                ui.close_overlays_of(OverlayKind::MailCompose);
                ui.push_overlay(Overlay::mail_compose(compose));
            }
        }
        Action::MailForward => {
            if let Some(mail) = app.active_mail().cloned() {
                let mut compose = MailComposeOverlay::forward(&mail);
                if let Some(saved) = app.draft_store.get_mail(&compose.mode.draft_key()) {
                    compose = compose.resume_thread_draft(saved);
                }
                app.sync_compose_contacts_if_needed(&mut compose);
                ui.close_overlays_of(OverlayKind::MailCompose);
                ui.push_overlay(Overlay::mail_compose(compose));
            }
        }
        Action::MailArchive => {
            if ui.active_nav_tab == TAB_MAIL {
                app.archive_selected_mail(ui);
            }
        }
        Action::DeleteItem => match ui.active_nav_tab {
            TAB_MAIL => app.delete_selected_mail(ui),
            TAB_CALENDAR => app.delete_selected_calendar_event(ui),
            TAB_TASKS => app.delete_selected_todo_task(ui),
            _ => {}
        },
        Action::MailToggleRead => {
            if ui.active_nav_tab == TAB_MAIL {
                app.toggle_mail_read(ui);
            }
        }
        Action::MailToggleFlag => {
            if ui.active_nav_tab == TAB_MAIL {
                app.toggle_mail_flag(ui);
            }
        }
        Action::OpenFolderPicker => {
            if ui.active_nav_tab == TAB_MAIL {
                if let Some(id) = app.active_mail_id.clone() {
                    ui.close_overlays_of(OverlayKind::FolderPicker);
                    ui.push_overlay(Overlay::folder_picker(vec![id]));
                }
            }
        }
        Action::MoveMailToFolder {
            message_ids,
            destination_folder_id,
            destination_name,
        } => {
            app.move_mail_to_folder(ui, message_ids, destination_folder_id, destination_name);
        }
        Action::ToggleGroupThreads => {
            ui.group_threads = !ui.group_threads;
            app.config.group_threads = ui.group_threads;
            let _ = app.config.save();
            app.sync_displayed_mail_details(ui.group_threads, true);
            ui.info(if ui.group_threads {
                "Thread grouping: On"
            } else {
                "Thread grouping: Off"
            });
        }
        Action::ToggleThreadMessages => toggle_thread_messages(app, ui),
        Action::ToggleFocusedOnly => {
            ui.focused_only = !ui.focused_only;
            app.config.focused_only = ui.focused_only;
            let _ = app.config.save();
            app.select_first_visible_mail(ui);
            ui.info(if ui.focused_only {
                "Filter: Focused Inbox"
            } else {
                "Filter: All Mail"
            });
        }
        Action::ToggleUnreadFilter => {
            ui.mail_unread_only = !ui.mail_unread_only;
            app.select_first_visible_mail(ui);
            ui.info(if ui.mail_unread_only {
                "Filter: Unread only"
            } else {
                "Filter: All messages"
            });
        }
        Action::ToggleQuotedHistory => {
            if let Some(id) = app.active_mail_id.clone() {
                if !app.expanded_quoted_ids.remove(&id) {
                    app.expanded_quoted_ids.insert(id);
                }
                app.bump_mail_gen();
            }
        }
        Action::DownloadLatestAttachment => {
            if let Some(msg) = app.active_mail().cloned() {
                if !parser::effective_mail_attachments(&msg).is_empty() {
                    app.download_mail_attachment(ui, msg.id, 0);
                } else {
                    ui.info("No attachments in selected email");
                }
            }
        }
        Action::DownloadMailAttachment {
            msg_id,
            attach_index,
        } => {
            app.download_mail_attachment(ui, msg_id, attach_index);
        }
        Action::OpenActiveLink => {
            let url = match ui.active_nav_tab {
                TAB_MAIL => app.active_mail().and_then(|m| {
                    m.meeting_request
                        .as_ref()
                        .and_then(|mr| mr.online_meeting_url.clone())
                        .or_else(|| m.web_link.clone())
                }),
                TAB_CALENDAR => app
                    .active_event()
                    .and_then(|e| e.online_meeting_url.clone().or_else(|| e.web_link.clone())),
                _ => None,
            };
            if let Some(link) = url {
                match open::that(&link) {
                    Ok(()) => ui.info(format!("Opened link: {link}")),
                    Err(e) => ui.error(format!("Failed to open link: {e}")),
                }
            } else {
                ui.info("No meeting or web link on selected item");
            }
        }
        Action::OpenLinkExtractor => {
            let overlay = match ui.active_nav_tab {
                TAB_MAIL => app.active_mail().map(LinkExtractorOverlay::from_mail),
                TAB_CALENDAR => app.active_event().map(LinkExtractorOverlay::from_event),
                _ => None,
            };
            match overlay {
                Some(ov) if !ov.links.is_empty() => {
                    ui.close_overlays_of(OverlayKind::Links);
                    ui.push_overlay(Overlay::links(ov));
                }
                Some(_) => ui.info("No URLs found in selected item"),
                None => ui.info("Select an email or calendar event to extract links"),
            }
        }
        Action::ToggleShowLinkUrls => {
            ui.show_link_urls = !ui.show_link_urls;
            ui.info(if ui.show_link_urls {
                "Inline link URLs (href): Shown"
            } else {
                "Inline link URLs (href): Hidden"
            });
        }
        Action::OpenUrl(url) => match open::that(&url) {
            Ok(()) => ui.info(format!("Opened URL: {url}")),
            Err(e) => ui.error(format!("Failed to open URL: {e}")),
        },
        Action::CopyUrlToClipboard(url) => {
            match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(url.clone())) {
                Ok(()) => ui.success(format!("Copied URL: {url}")),
                Err(e) => ui.error(format!("Clipboard copy failed: {e}")),
            }
        }
        Action::LoadOlderMail => {
            app.maybe_autoload_older_mail();
        }

        // Compose submission & draft stashing
        Action::SubmitMailCompose => {
            if let Some(Overlay::MailCompose(compose)) = ui.overlays.last() {
                let compose = compose.clone();
                if app.submit_mail_compose(ui, &compose) {
                    ui.close_overlays_of(OverlayKind::MailCompose);
                }
            }
        }
        Action::SaveMailDraft => {
            if let Some(Overlay::MailCompose(compose)) = ui.overlays.last() {
                let compose = compose.clone();
                app.save_mail_draft(ui, &compose);
            }
        }
        Action::StashMailDraft(compose) => {
            if let Err(err) = app.stash_compose_draft(&compose) {
                let mut compose = *compose;
                compose.error = Some(format!("Cannot save draft locally: {err:#}"));
                ui.push_overlay(Overlay::mail_compose(compose));
            }
        }
        Action::AttachComposeFile(path) => {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            if let Some(Overlay::MailCompose(ref mut compose)) = ui.overlays.last_mut() {
                compose.attach_file(path);
                ui.info(format!("Attached file: {name}"));
            } else {
                let mut compose = MailComposeOverlay::new();
                compose.attach_file(path);
                ui.push_overlay(Overlay::mail_compose(compose));
                ui.info(format!("Attached file to new draft: {name}"));
            }
        }
        Action::OpenFilePicker => {
            ui.close_overlays_of(OverlayKind::FilePicker);
            ui.push_overlay(Overlay::file_picker());
        }
        Action::OpenExternalEditor => {
            if matches!(ui.overlays.last(), Some(Overlay::MailCompose(_))) {
                ui.editor_requested = true;
            }
        }
        Action::PasteClipboard => {
            paste_clipboard(app, ui);
        }
        other => return DispatchOutcome::Unhandled(other),
    }

    DispatchOutcome::Handled(false)
}

/// Ids of the messages above the newest one in the active grouped conversation, oldest first,
/// in the same order the reader lists them.
fn active_thread_older_ids(app: &AppState, ui: &UiState) -> Vec<String> {
    if !ui.group_threads {
        return Vec::new();
    }
    let Some(cid) = app
        .active_mail()
        .and_then(|m| m.conversation_id.as_deref())
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };
    let mut thread: Vec<&crate::models::MailMessage> = app
        .mail_messages
        .iter()
        .filter(|m| m.conversation_id.as_deref() == Some(cid))
        .collect();
    thread.sort_by(|a, b| a.received_at.cmp(&b.received_at));
    thread.pop();
    thread.into_iter().map(|m| m.id.clone()).collect()
}

fn toggle_thread_messages(app: &mut AppState, ui: &mut UiState) {
    if ui.active_nav_tab != TAB_MAIL {
        return;
    }
    let older = active_thread_older_ids(app, ui);
    if older.is_empty() {
        ui.info("No older messages in this thread");
        return;
    }
    let active = app.active_mail_id.as_deref();
    let any_collapsed = older
        .iter()
        .any(|id| !app.expanded_thread_ids.contains(id) && active != Some(id.as_str()));
    if any_collapsed {
        let count = older.len();
        app.expanded_thread_ids.extend(older);
        app.bump_mail_gen();
        app.sync_displayed_mail_details(ui.group_threads, true);
        ui.info(format!(
            "Thread: expanded {count} older message{}",
            if count == 1 { "" } else { "s" }
        ));
    } else {
        for id in &older {
            app.expanded_thread_ids.remove(id);
        }
        app.bump_mail_gen();
        app.sync_displayed_mail_details(ui.group_threads, false);
        ui.info("Thread: collapsed older messages");
    }
}

fn paste_clipboard(app: &mut AppState, ui: &mut UiState) {
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return;
    };

    if matches!(ui.overlays.last(), Some(Overlay::MailCompose(_))) {
        if let Ok(img) = clipboard.get_image() {
            let width = img.width as u32;
            let height = img.height as u32;
            let rgba = img.bytes.into_owned();
            let unix_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            if tokio::runtime::Handle::try_current().is_ok() {
                let tx = app.ui_tx.clone();
                let temp_dir = std::env::temp_dir();
                let bg_rgb = img_preview::color_to_rgb(ui.theme.bg_elevated, (28, 32, 46));
                let cell_px = ui.graphics_caps.cell_px;
                tokio::task::spawn_blocking(move || {
                    if let Ok((path, png_bytes)) = composer::save_clipboard_rgba_to_temp_png(
                        &temp_dir, unix_ms, width, height, rgba,
                    ) {
                        let preview = img_preview::decode_and_render_halfblocks_with_cell_px(
                            &png_bytes,
                            img_preview::FitBox::fixed(24, 4),
                            bg_rgb,
                            cell_px,
                        )
                        .ok();
                        let _ = tx.send(UiMsg::ClipboardImageEncoded {
                            unix_ms,
                            path,
                            width,
                            height,
                            preview,
                        });
                    }
                });
            }
            return;
        }
    }

    if let Ok(text) = clipboard.get_text() {
        let _ = dispatch(Action::Paste(text), app, ui);
    }
}
