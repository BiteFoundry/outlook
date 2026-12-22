//! Mail draft, send, move, delete, and flag rollback `UiMsg` handlers.

use crate::graph::client::MailActionUnconfirmed;
use crate::graph::mail::DraftSaveChange;
use crate::models::MailMessage;
use crate::ui::overlays::Overlay;

use super::super::{AppState, UiMsg, UiState};

impl AppState {
    pub(super) fn handle_mail_msg(&mut self, ui: &mut UiState, msg: UiMsg) {
        match msg {
            UiMsg::MailDraftProgress {
                draft_key,
                compose_id,
                change,
            } => self.handle_mail_draft_progress(ui, &draft_key, &compose_id, change),
            UiMsg::MailDraftSaved {
                draft_key,
                compose_id,
                result,
                send,
                sent_draft_id,
            } => {
                self.handle_mail_draft_saved(ui, draft_key, compose_id, result, send, sent_draft_id)
            }
            UiMsg::MailSendFailed {
                draft_key,
                compose_id,
                unconfirmed,
                error,
            } => {
                ui.tasks.finish("Send email", Some(error.clone()));
                if unconfirmed {
                    ui.toasts.warn("Outlook did not confirm send — check Sent Items before retrying (draft preserved)");
                } else {
                    if let Some(entry) = self
                        .stored_compose_key(&draft_key, &compose_id)
                        .and_then(|key| self.draft_store.mail.get_mut(&key))
                    {
                        entry.synced.send_pending = false;
                        if let Err(err) = self.persist_draft_store() {
                            ui.error(format!("Cannot record Outlook draft locally: {err:#}"));
                        }
                    }
                    Self::show_draft_error(
                        ui,
                        &compose_id,
                        format!("Send failed (draft preserved): {error}"),
                    );
                }
            }
            UiMsg::MailSent {
                draft_key,
                compose_id,
                draft_id,
            } => self.handle_mail_sent(ui, &draft_key, &compose_id, draft_id),
            UiMsg::MailMoved { moves } => self.handle_mail_moved(ui, moves),
            UiMsg::MailDeleteFailed {
                original_id,
                original_message,
                error,
            } => self.handle_mail_delete_failed(ui, original_id, original_message, error),
            UiMsg::MailMoveFailed {
                restored,
                label,
                error,
            } => self.handle_mail_move_failed(ui, restored, label, error),
            UiMsg::MailFlagReverted {
                id,
                is_read,
                flagged,
                label,
                error,
            } => self.handle_mail_flag_reverted(ui, id, is_read, flagged, label, error),
            UiMsg::MailDeleted { .. } | UiMsg::AttachmentDownloaded(_) => {}
            _ => {} // Pre-filtered by handle_ui_msg.
        }
    }

    fn handle_mail_draft_progress(
        &mut self,
        ui: &mut UiState,
        draft_key: &str,
        compose_id: &str,
        change: DraftSaveChange,
    ) {
        let Some(write) = self.draft_writes.get(compose_id) else {
            return;
        };
        let Some(key) = self.stored_compose_key(draft_key, compose_id) else {
            return;
        };
        let Some(entry) = self.draft_store.mail.get_mut(&key) else {
            return;
        };
        match change {
            DraftSaveChange::ThreadCreated { id, quoted_html } => {
                entry.draft_id = Some(id);
                entry.synced.thread_quote_html = Some(quoted_html);
                entry.synced.thread_creation_pending = false;
            }
            DraftSaveChange::Fields {
                id,
                included_attachments,
            } => {
                entry.draft_id = Some(id.clone());
                entry.synced.fields = Some(write.fields.clone());
                if included_attachments {
                    entry.synced.files.extend(write.files.iter().cloned());
                    entry.synced.image_ids.extend(write.images.iter().cloned());
                }
            }
            DraftSaveChange::File(path) => entry.synced.files.push(path),
            DraftSaveChange::Image(id) => entry.synced.image_ids.push(id),
        }
        for overlay in &mut ui.overlays {
            if let Overlay::MailCompose(compose) = overlay {
                if compose.compose_id == compose_id {
                    compose.draft_id.clone_from(&entry.draft_id);
                }
            }
        }
        if let Err(err) = self.persist_draft_store() {
            Self::show_draft_error(
                ui,
                compose_id,
                format!("Cannot record Outlook draft locally: {err:#}"),
            );
        }
    }

    fn handle_mail_draft_saved(
        &mut self,
        ui: &mut UiState,
        draft_key: String,
        compose_id: String,
        result: anyhow::Result<Option<MailMessage>>,
        send: bool,
        sent_draft_id: Option<String>,
    ) {
        let queued = self
            .draft_writes
            .remove(&compose_id)
            .and_then(|write| write.queued);
        match result {
            Ok(saved) => {
                let saved_id = saved.as_ref().map(|m| m.id.clone());
                if let Some(saved) = saved {
                    self.record_saved_draft_message(ui, saved, send);
                }
                if send {
                    self.handle_ui_msg(
                        ui,
                        UiMsg::MailSent {
                            draft_key,
                            compose_id,
                            draft_id: sent_draft_id.or(saved_id),
                        },
                    );
                    ui.success("Email sent");
                } else if let Err(err) = self.persist_draft_store() {
                    Self::show_draft_error(
                        ui,
                        &compose_id,
                        format!("Cannot record Outlook draft locally: {err:#}"),
                    );
                } else if let Some(compose) = queued {
                    if let Some(entry) = self
                        .stored_compose_key(&draft_key, &compose_id)
                        .and_then(|key| self.draft_store.get_mail(&key))
                    {
                        let mut next = compose.to_draft_entry();
                        next.draft_id.clone_from(&entry.draft_id);
                        next.synced.clone_from(&entry.synced);
                        self.start_draft_write(ui, &compose, next, false);
                    }
                } else {
                    for overlay in &mut ui.overlays {
                        if let Overlay::MailCompose(compose) = overlay {
                            if compose.compose_id == compose_id {
                                compose.error = None;
                            }
                        }
                    }
                    ui.success("Draft saved to Outlook");
                }
            }
            Err(err) => {
                if !err.is::<MailActionUnconfirmed>() {
                    if let Some(entry) = self
                        .stored_compose_key(&draft_key, &compose_id)
                        .and_then(|key| self.draft_store.mail.get_mut(&key))
                    {
                        if entry.synced.thread_creation_pending || entry.synced.send_pending {
                            entry.synced.thread_creation_pending = false;
                            entry.synced.send_pending = false;
                            if let Err(local_err) = self.persist_draft_store() {
                                ui.error(format!(
                                    "Cannot record Outlook draft locally: {local_err:#}"
                                ));
                            }
                        }
                    }
                }
                let operation = if send { "Send" } else { "Outlook draft save" };
                Self::show_draft_error(
                    ui,
                    &compose_id,
                    format!("{operation} failed (draft preserved locally): {err:#}"),
                );
            }
        }
    }

    fn record_saved_draft_message(&mut self, ui: &mut UiState, mut saved: MailMessage, send: bool) {
        self.mail_detail_missing.remove(&saved.id);
        if !send {
            saved.body_loaded = true;
            let _ = self
                .storage
                .upsert_mail_messages(std::slice::from_ref(&saved));
            let in_list_pos = self.mail_messages.iter().position(|m| m.id == saved.id);
            let is_active_drafts = self.message_matches_active_folder(&saved)
                || (saved.is_draft
                    && self
                        .mail_folders
                        .iter()
                        .find(|f| f.id == self.active_folder_id)
                        .is_some_and(|f| {
                            f.well_known_name
                                .as_deref()
                                .is_some_and(|w| w.eq_ignore_ascii_case("drafts"))
                                || f.display_name.eq_ignore_ascii_case("drafts")
                        }));
            if let Some(pos) = in_list_pos {
                self.mail_messages[pos] = Self::mail_summary_from(&saved);
            } else if is_active_drafts {
                self.mail_messages
                    .insert(0, Self::mail_summary_from(&saved));
                if self.active_mail_id.is_none() {
                    self.set_active_mail_id(Some(saved.id.clone()));
                    ui.mail_list_scroll.selected_idx = Some(0);
                }
            }
            if self.active_mail_id.as_deref() == Some(saved.id.as_str())
                || self.mail_detail_cache.contains_key(&saved.id)
            {
                self.mail_detail_cache.insert(saved.id.clone(), saved);
            }
            self.bump_mail_gen();
            self.bump_flags_gen();
        } else {
            self.mail_detail_cache.remove(&saved.id);
            self.bump_mail_gen();
        }
    }

    fn handle_mail_sent(
        &mut self,
        ui: &mut UiState,
        draft_key: &str,
        compose_id: &str,
        draft_id: Option<String>,
    ) {
        let stored_key = self.stored_compose_key(draft_key, compose_id);
        let resolved_draft_id = draft_id.or_else(|| {
            stored_key
                .as_deref()
                .and_then(|key| self.draft_store.get_mail(key))
                .and_then(|entry| entry.draft_id.clone())
        });
        if let Some(key) = stored_key {
            self.draft_store.remove_mail(&key);
            if let Err(err) = self.persist_draft_store() {
                ui.error(format!("Cannot clear sent draft locally: {err:#}"));
            }
        }
        if let Some(id) = resolved_draft_id {
            self.remove_sent_draft_locally(ui, &id);
        }
    }

    fn handle_mail_moved(&mut self, ui: &mut UiState, moves: Vec<(String, MailMessage)>) {
        if let Ok(folders) = self.storage.list_mail_folders() {
            self.mail_folders = folders;
            self.bump_folders_gen();
        }
        self.bump_mail_gen();
        for (old_id, moved) in moves {
            let moved_id = moved.id.clone();
            let moved_in_active_folder = self.message_matches_active_folder(&moved);
            self.mail_detail_cache.remove(&old_id);
            self.mail_detail_missing.remove(&old_id);
            self.mail_detail_missing.remove(&moved_id);
            if self.expanded_thread_ids.remove(&old_id) && moved_in_active_folder {
                self.expanded_thread_ids.insert(moved_id.clone());
            }
            if moved_in_active_folder {
                if self.active_mail_id.as_deref() == Some(old_id.as_str()) {
                    self.set_active_mail_id(Some(moved_id.clone()));
                }
                if self.pinned_mail.as_ref().is_some_and(|p| p.id == old_id) {
                    self.pinned_mail = Some(moved.clone());
                }
                let summary = Self::mail_summary_from(&moved);
                if let Some(pos) = self.mail_messages.iter().position(|m| m.id == old_id) {
                    self.mail_messages[pos] = summary;
                    // Deduplicate if moved_id was already present
                    let mut seen_new = false;
                    self.mail_messages.retain(|m| {
                        if m.id == moved_id {
                            if seen_new {
                                return false;
                            }
                            seen_new = true;
                        }
                        true
                    });
                } else if !self.mail_messages.iter().any(|m| m.id == moved_id) {
                    self.mail_messages.insert(0, summary);
                }
                if self.active_mail_id.as_deref() == Some(moved_id.as_str()) {
                    self.cache_loaded_mail_detail(moved);
                }
                self.sync_mail_list_selection_to_active(ui);
            } else {
                let prev_sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
                let was_present_or_active = self
                    .mail_messages
                    .iter()
                    .any(|m| m.id == old_id || m.id == moved_id)
                    || self.active_mail_id.as_deref() == Some(old_id.as_str())
                    || self.active_mail_id.as_deref() == Some(moved_id.as_str());
                self.mail_messages
                    .retain(|m| m.id != old_id && m.id != moved_id);
                if self
                    .pinned_mail
                    .as_ref()
                    .is_some_and(|p| p.id == old_id || p.id == moved_id)
                {
                    self.pinned_mail = None;
                }
                if was_present_or_active {
                    self.reselect_after_removal(ui, prev_sel);
                }
            }
        }
    }

    fn handle_mail_delete_failed(
        &mut self,
        ui: &mut UiState,
        original_id: String,
        original_message: Option<MailMessage>,
        error: String,
    ) {
        if let Ok(folders) = self.storage.list_mail_folders() {
            self.mail_folders = folders;
            self.bump_folders_gen();
        }
        self.bump_mail_gen();
        if let Some(msg) = original_message {
            if self.message_matches_active_folder(&msg) {
                if !self.mail_messages.iter().any(|m| m.id == msg.id) {
                    self.mail_messages.push(Self::mail_summary_from(&msg));
                    self.mail_messages
                        .sort_by(|a, b| b.received_at.cmp(&a.received_at));
                }
                self.set_active_mail_id(Some(original_id));
                self.sync_displayed_mail_details(ui.group_threads, false);
                self.sync_mail_list_selection_to_active(ui);
            }
        }
        ui.tasks.finish("Delete email", Some(error.clone()));
        ui.toasts.error(format!("Delete failed: {error}"));
    }

    fn handle_mail_move_failed(
        &mut self,
        ui: &mut UiState,
        restored: Vec<MailMessage>,
        label: String,
        error: String,
    ) {
        if let Ok(folders) = self.storage.list_mail_folders() {
            self.mail_folders = folders;
            self.bump_folders_gen();
        }
        self.bump_mail_gen();
        let mut reinserted: Option<String> = None;
        for msg in &restored {
            if self.message_matches_active_folder(msg)
                && !self.mail_messages.iter().any(|m| m.id == msg.id)
            {
                self.mail_messages.push(Self::mail_summary_from(msg));
                reinserted.get_or_insert_with(|| msg.id.clone());
            }
        }
        if let Some(first_id) = reinserted {
            // Newest first, the order the list is kept in.
            self.mail_messages
                .sort_by(|a, b| b.received_at.cmp(&a.received_at));
            if self.active_mail_id.is_none() {
                self.set_active_mail_id(Some(first_id));
            }
            self.sync_displayed_mail_details(ui.group_threads, false);
            self.sync_mail_list_selection_to_active(ui);
        }
        // "Archive" -> "Archive failed", "Move email" -> "Move failed".
        let action = label.split_whitespace().next().unwrap_or("Move");
        ui.toasts.error(format!("{action} failed: {error}"));
        ui.tasks.finish(&label, Some(error));
    }

    fn handle_mail_flag_reverted(
        &mut self,
        ui: &mut UiState,
        id: String,
        is_read: Option<bool>,
        flagged: Option<bool>,
        label: String,
        error: String,
    ) {
        let revert = |m: &mut MailMessage| {
            if let Some(read) = is_read {
                m.is_read = read;
            }
            if let Some(flag) = flagged {
                m.flagged = flag;
            }
        };
        if let Some(m) = self.mail_messages.iter_mut().find(|m| m.id == id) {
            revert(m);
        }
        if let Some(m) = self.mail_detail_cache.get_mut(&id) {
            revert(m);
        }
        if let Some(m) = self.pinned_mail.as_mut().filter(|m| m.id == id) {
            revert(m);
        }
        self.bump_mail_gen();
        self.bump_flags_gen();
        self.refresh_mail_folders_from_storage();
        if self.active_mail().is_none() || !self.active_mail_is_visible(ui) {
            self.select_first_visible_mail(ui);
        } else {
            self.sync_mail_list_selection_to_active(ui);
        }
        ui.toasts.error(error.clone());
        ui.tasks.finish(&label, Some(error));
    }
}
