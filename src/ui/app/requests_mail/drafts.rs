//! Mail compose submission, local draft stashing, and Outlook draft sync.

use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::config::{MailDraftEntry, MailDraftFields};
use crate::graph::mail::{rewrite_inline_image_cids, DraftSaveChange};
use crate::models::OutgoingMail;
use crate::parser;
use crate::ui::overlays::mail_compose::{MailComposeMode, MailComposeOverlay};
use crate::ui::overlays::Overlay;
use crate::ui::toast::ToastKind;

use super::super::state::PendingDraftWrite;
use super::super::{AppState, UiMsg, UiState};

impl AppState {
    pub fn submit_mail_compose(&mut self, ui: &mut UiState, compose: &MailComposeOverlay) -> bool {
        if tokio::runtime::Handle::try_current().is_err() {
            return false;
        }
        if self.draft_writes.contains_key(&compose.compose_id) {
            ui.info("Wait for the draft to finish saving, then send it.");
            return false;
        }
        let entry = match self.store_compose(compose) {
            Ok(entry) => entry,
            Err(err) => {
                Self::show_draft_error(
                    ui,
                    &compose.compose_id,
                    format!("Cannot save draft locally: {err:#}"),
                );
                return false;
            }
        };
        if let Some(path) = entry
            .attachments
            .iter()
            .find(|path| !entry.synced.files.contains(path) && !path.is_file())
        {
            Self::show_draft_error(
                ui,
                &compose.compose_id,
                format!("Attachment file not found: {}", path.display()),
            );
            return false;
        }
        self.start_draft_write(ui, compose, entry, true)
    }

    fn send_new_mail(
        &self,
        ui: &mut UiState,
        compose: &MailComposeOverlay,
        entry: &MailDraftEntry,
    ) {
        let mut outgoing = Self::outgoing_draft(compose, entry, true);
        outgoing.save_to_sent_items = true;
        let draft_key = compose.mode.draft_key();
        let compose_id = compose.compose_id.clone();
        let task_label = "Send email".to_string();
        ui.tasks.begin(task_label.clone());

        let graph = self.graph.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            if let Err(err) = graph.send_mail(&outgoing).await {
                let _ = tx.send(UiMsg::MailSendFailed {
                    compose_id,
                    draft_key,
                    unconfirmed: err.is::<crate::graph::client::MailActionUnconfirmed>(),
                    error: err.to_string(),
                });
                return;
            }
            let _ = tx.send(UiMsg::MailSent {
                draft_key,
                compose_id,
                draft_id: None,
            });
            let _ = tx.send(UiMsg::TaskDone {
                label: task_label,
                error: None,
                toast: Some(("Email sent".to_string(), ToastKind::Success)),
            });
        });
    }

    pub fn stash_compose_draft(&mut self, compose: &MailComposeOverlay) -> anyhow::Result<()> {
        if compose.has_unsent_content() {
            self.store_compose(compose)?;
        } else {
            let key = compose.mode.draft_key();
            if self.draft_store.get_mail(&key).is_some_and(|d| {
                d.compose_id == compose.compose_id
                    && !d.synced.thread_creation_pending
                    && !d.synced.send_pending
            }) && !self.draft_writes.contains_key(&compose.compose_id)
            {
                self.draft_store.remove_mail(&key);
                self.persist_draft_store()?;
            }
        }
        Ok(())
    }

    pub fn has_pending_draft_write(&self) -> bool {
        !self.draft_writes.is_empty()
    }

    pub(in crate::ui::app) fn stored_compose_key(
        &self,
        key: &str,
        compose_id: &str,
    ) -> Option<String> {
        if self
            .draft_store
            .get_mail(key)
            .is_some_and(|draft| draft.compose_id == compose_id)
        {
            return Some(key.to_string());
        }
        let previous_key = format!("{key}:{compose_id}");
        self.draft_store
            .get_mail(&previous_key)
            .map(|_| previous_key)
    }

    pub(in crate::ui::app) fn store_compose(
        &mut self,
        compose: &MailComposeOverlay,
    ) -> anyhow::Result<MailDraftEntry> {
        let key = compose.mode.draft_key();
        let mut entry = compose.to_draft_entry();
        if let Some(stored_key) = self.stored_compose_key(&key, &compose.compose_id) {
            if let Some(previous) = self.draft_store.get_mail(&stored_key) {
                entry.draft_id.clone_from(&previous.draft_id);
                entry.synced.clone_from(&previous.synced);
            }
            if !matches!(compose.mode, MailComposeMode::New)
                && entry.draft_id.is_some()
                && entry.synced.thread_quote_html.is_none()
            {
                // Earlier versions bound replies to top-level drafts.
                entry.draft_id = None;
                entry.synced = Default::default();
            }
            self.draft_store.mail.insert(stored_key, entry.clone());
        } else {
            if let Some(mut previous) = self.draft_store.remove_mail(&key) {
                if previous.compose_id.is_empty() {
                    previous.compose_id = crate::new_uuid_v4();
                }
                self.draft_store
                    .set_mail(format!("{key}:{}", previous.compose_id), previous);
            }
            self.draft_store.set_mail(key, entry.clone());
        }
        self.persist_draft_store()?;
        Ok(entry)
    }

    pub fn save_mail_draft(&mut self, ui: &mut UiState, compose: &MailComposeOverlay) {
        if compose.to_draft_entry().is_empty()
            && !self.draft_writes.contains_key(&compose.compose_id)
        {
            ui.info("Enter draft content before saving.");
            return;
        }
        let entry = match self.store_compose(compose) {
            Ok(entry) => entry,
            Err(err) => {
                Self::show_draft_error(
                    ui,
                    &compose.compose_id,
                    format!("Cannot save draft locally: {err:#}"),
                );
                return;
            }
        };
        if let Some(in_flight) = self.draft_writes.get_mut(&compose.compose_id) {
            in_flight.queued = Some(compose.clone());
        } else if tokio::runtime::Handle::try_current().is_ok() {
            if !self.start_draft_write(ui, compose, entry, false) {
                return;
            }
        } else {
            ui.success("Draft saved locally");
            return;
        }
        ui.info("Draft saved locally. Saving to Outlook…");
    }

    pub(in crate::ui::app) fn outgoing_draft(
        compose: &MailComposeOverlay,
        entry: &MailDraftEntry,
        include_body: bool,
    ) -> OutgoingMail {
        let body_html = if include_body {
            let html = parser::compile_outgoing_mail_html(&entry.body, &entry.inline_images, None);
            rewrite_inline_image_cids(&html, &entry.inline_images)
        } else {
            String::new()
        };
        OutgoingMail {
            subject: entry.subject.trim().to_string(),
            body_html,
            to: compose.parsed_to(),
            cc: compose.parsed_cc(),
            bcc: compose.parsed_bcc(),
            attachments: entry
                .attachments
                .iter()
                .filter(|p| !entry.synced.files.contains(p))
                .cloned()
                .collect(),
            inline_images: entry
                .inline_images
                .iter()
                .filter(|img| !entry.synced.image_ids.contains(&img.content_id))
                .cloned()
                .collect(),
            draft_id: entry.draft_id.clone(),
            in_reply_to_id: entry.reply_to_id.clone(),
            reply_all: matches!(compose.mode, MailComposeMode::ReplyAll { .. }),
            forward_of_id: entry.forward_of_id.clone(),
            ..Default::default()
        }
    }

    pub(in crate::ui::app) fn start_draft_write(
        &mut self,
        ui: &mut UiState,
        compose: &MailComposeOverlay,
        entry: MailDraftEntry,
        send: bool,
    ) -> bool {
        let draft_key = compose.mode.draft_key();
        let compose_id = compose.compose_id.clone();
        let creating_thread =
            !matches!(compose.mode, MailComposeMode::New) && entry.draft_id.is_none();
        if entry.synced.thread_creation_pending || entry.synced.send_pending {
            let error = if entry.synced.thread_creation_pending {
                "Outlook did not confirm draft creation. Check Outlook Drafts for this reply or forward."
            } else {
                "Outlook did not confirm the send. Check Outlook Drafts and Sent Items."
            };
            Self::show_draft_error(ui, &compose_id, error.into());
            return false;
        }
        if creating_thread || send {
            let Some(key) = self.stored_compose_key(&draft_key, &compose_id) else {
                return false;
            };
            let Some(local) = self.draft_store.mail.get_mut(&key) else {
                return false;
            };
            local.synced.thread_creation_pending = creating_thread;
            local.synced.send_pending = send;
            if let Err(err) = self.persist_draft_store() {
                if let Some(local) = self.draft_store.mail.get_mut(&key) {
                    local.synced.thread_creation_pending = false;
                    local.synced.send_pending = false;
                }
                Self::show_draft_error(
                    ui,
                    &compose_id,
                    format!("Cannot save draft locally: {err:#}"),
                );
                return false;
            }
        }
        if send && entry.draft_id.is_none() && !creating_thread {
            self.send_new_mail(ui, compose, &entry);
            return true;
        }
        let (fields, changed) = compute_draft_fields_and_changed(compose, &entry);
        let outgoing = Self::outgoing_draft(compose, &entry, changed.contains(&"body"));
        self.draft_writes.insert(
            compose_id.clone(),
            PendingDraftWrite {
                fields,
                files: outgoing.attachments.clone(),
                images: outgoing
                    .inline_images
                    .iter()
                    .map(|img| img.content_id.clone())
                    .collect(),
                queued: None,
            },
        );

        let graph = self.graph.clone();
        let tx = self.ui_tx.clone();
        let quote = entry.synced.thread_quote_html;
        tokio::spawn(async move {
            let captured_draft_id: Arc<std::sync::Mutex<Option<String>>> =
                Arc::new(std::sync::Mutex::new(outgoing.draft_id.clone()));
            let captured_for_cb = Arc::clone(&captured_draft_id);
            let mut result = graph
                .save_draft_with_progress(
                    &outgoing,
                    Some(&changed),
                    quote.as_deref(),
                    !send,
                    |change| {
                        match &change {
                            DraftSaveChange::ThreadCreated { id, .. }
                            | DraftSaveChange::Fields { id, .. }
                                if !id.trim().is_empty() =>
                            {
                                *captured_for_cb.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(id.clone());
                            }
                            _ => {}
                        }
                        let _ = tx.send(UiMsg::MailDraftProgress {
                            draft_key: draft_key.clone(),
                            compose_id: compose_id.clone(),
                            change,
                        });
                    },
                )
                .await;
            let mut sent_draft_id: Option<String> = None;
            if let Ok(saved) = &result {
                if send {
                    let id = outgoing
                        .draft_id
                        .as_deref()
                        .or_else(|| saved.as_ref().map(|msg| msg.id.as_str()))
                        .map(str::to_string)
                        .or_else(|| {
                            captured_draft_id
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone()
                        });
                    match id {
                        Some(id) => {
                            if let Err(err) = graph.send_saved_draft(&id).await {
                                result = Err(err);
                            } else {
                                sent_draft_id = Some(id);
                            }
                        }
                        None => result = Err(anyhow::anyhow!("Outlook did not return a draft ID")),
                    }
                }
            }
            let _ = tx.send(UiMsg::MailDraftSaved {
                draft_key,
                compose_id,
                result,
                send,
                sent_draft_id,
            });
        });
        true
    }

    pub(in crate::ui::app) fn remove_sent_draft_locally(
        &mut self,
        ui: &mut UiState,
        draft_id: &str,
    ) {
        let id = draft_id.trim();
        if id.is_empty() {
            return;
        }
        let id_owned = id.to_string();
        let _ = self
            .storage
            .delete_mail_messages_by_ids(std::slice::from_ref(&id_owned));
        if let Ok(folders) = self.storage.list_mail_folders() {
            self.mail_folders = folders;
            self.bump_folders_gen();
        }

        let prev_sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
        let was_in_list = self.mail_messages.iter().any(|m| m.id == id);
        let was_active = self.active_mail_id.as_deref() == Some(id);
        self.mail_messages.retain(|m| m.id != id);
        self.mail_detail_cache.remove(id);
        self.mail_detail_missing.remove(id);
        self.expanded_thread_ids.remove(id);
        if self.pinned_mail.as_ref().is_some_and(|p| p.id == id) {
            self.pinned_mail = None;
        }
        self.bump_mail_gen();
        self.bump_flags_gen();
        self.search_results.retain(|h| h.id != id);
        if was_in_list || was_active {
            self.reselect_after_removal(ui, prev_sel);
        }
    }

    pub(in crate::ui::app) fn persist_draft_store(&self) -> anyhow::Result<()> {
        self.draft_store.save_to(&self.draft_store_path)
    }

    pub(in crate::ui::app) fn show_draft_error(ui: &mut UiState, compose_id: &str, error: String) {
        for overlay in &mut ui.overlays {
            if let Overlay::MailCompose(compose) = overlay {
                if compose.compose_id == compose_id {
                    compose.error = Some(error.clone());
                }
            }
        }
        ui.error(error);
    }
}

fn compute_draft_fields_and_changed(
    compose: &MailComposeOverlay,
    entry: &MailDraftEntry,
) -> (MailDraftFields, Vec<&'static str>) {
    let image_refs: Vec<_> = entry
        .inline_images
        .iter()
        .map(|img| (&img.temp_id, &img.content_id, &img.file_name))
        .collect();
    let body_hash = crate::hex_encode(Sha256::digest(
        serde_json::to_vec(&(&entry.body, image_refs)).expect("draft body consists of strings"),
    ));
    let fields = MailDraftFields {
        subject: entry.subject.trim().to_string(),
        to: compose.parsed_to(),
        cc: compose.parsed_cc(),
        bcc: compose.parsed_bcc(),
        body_hash,
    };
    let mut changed = Vec::new();
    if let Some(prior) = entry.synced.fields.as_ref() {
        for (field, differs) in [
            ("subject", prior.subject != fields.subject),
            ("toRecipients", prior.to != fields.to),
            ("ccRecipients", prior.cc != fields.cc),
            ("bccRecipients", prior.bcc != fields.bcc),
            ("body", prior.body_hash != fields.body_hash),
        ] {
            if differs {
                changed.push(field);
            }
        }
    } else if let Some(defaults) = entry.thread_headers.as_ref() {
        changed.push("body");
        for (field, differs) in [
            ("subject", defaults.subject != fields.subject),
            ("toRecipients", defaults.to != fields.to),
            ("ccRecipients", defaults.cc != fields.cc),
            ("bccRecipients", defaults.bcc != fields.bcc),
        ] {
            if differs {
                changed.push(field);
            }
        }
    } else {
        changed.extend([
            "subject",
            "toRecipients",
            "ccRecipients",
            "bccRecipients",
            "body",
        ]);
    }
    (fields, changed)
}
