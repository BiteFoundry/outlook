//! Bootstrap, folder loading, and mail search `UiMsg` handlers.

use std::collections::HashSet;

use crate::models::MailSearchHit;
use crate::ui::nav_pane::{VIRTUAL_FLAGGED_FOLDER, VIRTUAL_UNREAD_FOLDER};

use super::super::{AppState, UiMsg, UiState};

impl AppState {
    pub(super) fn handle_bootstrap_msg(&mut self, ui: &mut UiState, msg: UiMsg) {
        match msg {
            UiMsg::BootstrapDone {
                me,
                mail_folders,
                mail_messages,
                calendar_events,
                contacts,
                todo_lists,
                todo_tasks,
                scope_warning,
            } => {
                if let Some(u) = me {
                    self.my_email = u.email.clone().unwrap_or_default();
                    self.my_display_name = u.display_name.clone();
                    self.my_profile = Some(u);
                }
                if !mail_folders.is_empty() {
                    self.mail_folders = mail_folders;
                    self.bump_folders_gen();
                    if self.active_folder_id.eq_ignore_ascii_case("inbox") {
                        if let Some(inbox_id) = self.find_inbox_folder_id() {
                            self.active_folder_id = inbox_id;
                        }
                    }
                }
                // The bootstrap payload is the Inbox: it may only replace the list while the real
                // Inbox is on screen, never virtual smart folders (`Unread` / `Flagged`) or another folder.
                let is_virtual_folder = self.active_folder_id == VIRTUAL_UNREAD_FOLDER
                    || self.active_folder_id == VIRTUAL_FLAGGED_FOLDER;
                if !mail_messages.is_empty()
                    && self.mail_history_boundary.is_none()
                    && !is_virtual_folder
                    && self.folder_matches_active("inbox")
                {
                    self.mail_messages = mail_messages;
                    self.clear_mail_detail_cache();
                } else if is_virtual_folder {
                    let limit = self.mail_messages.len().max(150);
                    if let Ok(loaded) = self.load_folder_summaries(&self.active_folder_id, limit) {
                        if !loaded.is_empty() {
                            self.mail_messages = loaded;
                            self.clear_mail_detail_cache();
                        }
                    }
                } else if self.mail_messages.is_empty()
                    && !self.active_folder_id.eq_ignore_ascii_case("inbox")
                {
                    if let Ok(loaded) = self.storage.list_mail_summaries_filtered(
                        Some(&self.active_folder_id),
                        false,
                        false,
                        false,
                        150,
                    ) {
                        if !loaded.is_empty() {
                            self.mail_messages = loaded;
                            self.clear_mail_detail_cache();
                        }
                    }
                }
                self.preserve_pinned_mail_in_list();
                if !calendar_events.is_empty() {
                    self.calendar_events = calendar_events;
                }
                self.reconcile_calendar_selection(ui);
                if !contacts.is_empty() {
                    self.contacts = contacts;
                }
                if !todo_lists.is_empty() {
                    self.todo_lists = todo_lists;
                    if self.active_todo_list_id.is_none() {
                        self.active_todo_list_id = self
                            .todo_lists
                            .iter()
                            .find(|l| l.wellknown_list_name.as_deref() == Some("defaultList"))
                            .or_else(|| self.todo_lists.first())
                            .map(|l| l.id.clone());
                    }
                }
                if !todo_tasks.is_empty() {
                    let payload_list_id = todo_tasks.first().map(|t| t.list_id.as_str());
                    let matches_active =
                        match (self.active_todo_list_id.as_deref(), payload_list_id) {
                            (Some(active), Some(payload)) => active == payload,
                            (None, Some(payload)) => {
                                self.active_todo_list_id = Some(payload.to_string());
                                true
                            }
                            _ => false,
                        };
                    if matches_active {
                        self.todo_tasks = todo_tasks;
                    }
                }
                self.reconcile_todo_selection(ui);
                self.syncing = false;
                self.sync_summary = "Synced".to_string();
                self.emit_scope_warning_once(ui, scope_warning);
                if self.active_mail().is_none() || !self.active_mail_is_visible(ui) {
                    self.select_first_visible_mail(ui);
                } else {
                    self.hydrate_active_mail_if_needed(ui.group_threads);
                }
                self.sync_mail_list_selection_to_active(ui);
                self.push_focus_to_sync();
            }
            UiMsg::FolderMessagesLoaded {
                folder_id,
                messages,
            } if self.active_folder_id == folder_id => {
                self.loading_mail = false;
                self.mail_messages = messages;
                self.clear_mail_detail_cache();
                self.preserve_pinned_mail_in_list();
                if self.active_mail().is_none() {
                    self.select_first_visible_mail(ui);
                } else {
                    self.hydrate_active_mail_if_needed(ui.group_threads);
                }
                self.sync_mail_list_selection_to_active(ui);
            }
            _ => {} // Pre-filtered by handle_ui_msg.
        }
    }

    pub(super) fn handle_search_msg(&mut self, msg: UiMsg) {
        match msg {
            UiMsg::SearchResults {
                query,
                generation,
                hits,
            } => {
                if generation == self.search_generation && self.search_query.trim() == query.trim()
                {
                    if !self.search_remote_inflight {
                        self.searching = false;
                    }
                    if !self.search_remote_done {
                        self.search_results = hits;
                    } else {
                        let mut seen: HashSet<String> =
                            self.search_results.iter().map(|h| h.id.clone()).collect();
                        for hit in hits {
                            if seen.insert(hit.id.clone()) {
                                self.search_results.push(hit);
                            }
                        }
                        self.search_results.sort_by(|a, b| {
                            b.received_at
                                .cmp(&a.received_at)
                                .then_with(|| a.id.cmp(&b.id))
                        });
                    }
                }
            }
            UiMsg::RemoteSearchResults {
                query,
                generation,
                messages,
            } => {
                if generation == self.search_generation && self.search_query.trim() == query.trim()
                {
                    self.searching = false;
                    self.search_remote_inflight = false;
                    self.search_remote_done = true;
                    self.search_error = None;
                    let mut seen: HashSet<String> =
                        self.search_results.iter().map(|h| h.id.clone()).collect();
                    for m in messages {
                        if seen.insert(m.id.clone()) {
                            self.search_results.push(MailSearchHit {
                                id: m.id,
                                conversation_id: m.conversation_id,
                                folder_id: m.folder_id,
                                subject: m.subject,
                                from_display: m
                                    .from
                                    .as_ref()
                                    .map(|f| f.display())
                                    .unwrap_or_else(|| "(unknown)".to_string()),
                                received_at: m.received_at,
                                snippet: m.preview,
                                has_attachments: m.has_attachments,
                                is_read: m.is_read,
                                flagged: m.flagged,
                            });
                        }
                    }
                    self.search_results.sort_by(|a, b| {
                        b.received_at
                            .cmp(&a.received_at)
                            .then_with(|| a.id.cmp(&b.id))
                    });
                }
            }
            UiMsg::RemoteSearchFailed {
                query,
                generation,
                error,
            } if generation == self.search_generation
                && self.search_query.trim() == query.trim() =>
            {
                self.searching = false;
                self.search_remote_inflight = false;
                self.search_remote_done = false;
                self.search_error = Some(error);
            }
            _ => {} // Pre-filtered by handle_ui_msg.
        }
    }
}
