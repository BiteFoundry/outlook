//! Async mail mutations: read/unread, flag, archive, delete, and folder move.

use std::collections::HashSet;

use crate::models::{find_folder_by_wellknown, MailMessage};
use crate::storage::Storage;

use super::super::{AppState, UiMsg, UiState};

impl AppState {
    pub fn toggle_mail_read(&mut self, ui: &mut UiState) {
        let Some((id, new_read)) = self.active_mail().map(|m| (m.id.clone(), !m.is_read)) else {
            return;
        };
        let prev_sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
        self.set_active_mail_read(id, new_read);
        if !self.active_mail_is_visible(ui) {
            self.reselect_after_removal(ui, prev_sel);
        }
    }

    pub(crate) fn mark_active_mail_read(&mut self) {
        if let Some(mail) = self.active_mail().filter(|m| !m.is_read) {
            // Keep the opened message in the reader even when a read filter hides its row.
            self.set_active_mail_read(mail.id.clone(), true);
        }
    }

    fn set_active_mail_read(&mut self, id: String, new_read: bool) {
        if let Some(m) = self.mail_messages.iter_mut().find(|m| m.id == id) {
            m.is_read = new_read;
        }
        if let Some(m) = self.mail_detail_cache.get_mut(&id) {
            m.is_read = new_read;
        }
        if let Some(ref mut m) = self.pinned_mail {
            if m.id == id {
                m.is_read = new_read;
            }
        }
        self.bump_mail_gen();
        self.bump_flags_gen();
        let _ = self.storage.set_mail_read_local(&id, new_read);
        self.refresh_mail_folders_from_storage();

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            if let Err(err) = graph.set_mail_read(&id, new_read).await {
                let (st, restore_id) = (storage.clone(), id.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    st.set_mail_read_local(&restore_id, !new_read)
                })
                .await;
                let _ = tx.send(UiMsg::MailFlagReverted {
                    id,
                    is_read: Some(!new_read),
                    flagged: None,
                    label: "Mark read".to_string(),
                    error: format!("Failed to update read state: {err}"),
                });
            }
        });
    }

    pub fn toggle_mail_flag(&mut self, ui: &mut UiState) {
        let Some((id, new_flag)) = self.active_mail().map(|m| (m.id.clone(), !m.flagged)) else {
            return;
        };
        let prev_sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
        if let Some(m) = self.mail_messages.iter_mut().find(|m| m.id == id) {
            m.flagged = new_flag;
        }
        if let Some(m) = self.mail_detail_cache.get_mut(&id) {
            m.flagged = new_flag;
        }
        if let Some(ref mut m) = self.pinned_mail {
            if m.id == id {
                m.flagged = new_flag;
            }
        }
        self.bump_mail_gen();
        self.bump_flags_gen();
        let _ = self.storage.set_mail_flagged_local(&id, new_flag);
        if !self.active_mail_is_visible(ui) {
            self.reselect_after_removal(ui, prev_sel);
        }
        ui.info(if new_flag { "Flagged" } else { "Unflagged" });

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            if let Err(err) = graph.set_mail_flag(&id, new_flag).await {
                let (st, restore_id) = (storage.clone(), id.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    st.set_mail_flagged_local(&restore_id, !new_flag)
                })
                .await;
                let _ = tx.send(UiMsg::MailFlagReverted {
                    id,
                    is_read: None,
                    flagged: Some(!new_flag),
                    label: "Flag email".to_string(),
                    error: format!("Failed to update flag: {err}"),
                });
            }
        });
    }

    pub fn archive_selected_mail(&mut self, ui: &mut UiState) {
        let Some(id) = self.active_mail_id.clone() else {
            return;
        };
        let archive_id =
            find_folder_by_wellknown(&self.mail_folders, "archive", &["Archive", "보관함"])
                .map(|f| f.id.clone())
                .unwrap_or_else(|| "archive".to_string());

        let prev_msg = self.mail_snapshot(&id);
        let prev_sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
        if self.active_folder_id != archive_id {
            self.mail_messages.retain(|m| m.id != id);
            self.mail_detail_cache.remove(&id);
            self.mail_detail_missing.remove(&id);
            self.expanded_thread_ids.remove(&id);
            if self.pinned_mail.as_ref().is_some_and(|p| p.id == id) {
                self.pinned_mail = None;
            }
            self.bump_mail_gen();
        }
        let _ = self.storage.move_mail_folder_local(&id, &archive_id);
        self.refresh_mail_folders_from_storage();
        self.reselect_after_removal(ui, prev_sel);
        ui.success("Archived");

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            match graph.move_mail_message_with_meta(&id, &archive_id).await {
                Ok((moved, attachments_expanded)) => {
                    let old_id = id.clone();
                    let moved_for_db = moved.clone();
                    let persisted = tokio::task::spawn_blocking(move || {
                        storage.replace_moved_mail_local_ex(
                            &old_id,
                            &moved_for_db,
                            attachments_expanded,
                        )
                    })
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(moved);
                    let _ = tx.send(UiMsg::MailMoved {
                        moves: vec![(id, persisted)],
                    });
                }
                Err(err) => {
                    let restored: Vec<MailMessage> = prev_msg.into_iter().collect();
                    restore_mail_folders_local(&storage, &restored).await;
                    let _ = tx.send(UiMsg::MailMoveFailed {
                        restored,
                        label: "Archive".to_string(),
                        error: err.to_string(),
                    });
                }
            }
        });
    }

    /// The cached row for `id` (falling back to the list row) as it is before an optimistic change,
    /// so a failed Graph call can put it back.
    pub(in crate::ui::app) fn mail_snapshot(&self, id: &str) -> Option<MailMessage> {
        self.storage
            .get_mail_message(id)
            .ok()
            .flatten()
            .or_else(|| self.mail_messages.iter().find(|m| m.id == id).cloned())
    }

    pub fn delete_selected_mail(&mut self, ui: &mut UiState) {
        let Some(id) = self.active_mail_id.clone() else {
            return;
        };
        let trash_id = self
            .find_trash_folder_id()
            .unwrap_or_else(|| "deleteditems".to_string());
        let in_trash = self.active_folder_id == trash_id
            || self.active_folder_id.eq_ignore_ascii_case("deleteditems");

        let prev_msg = self
            .storage
            .get_mail_message(&id)
            .ok()
            .flatten()
            .or_else(|| self.mail_messages.iter().find(|m| m.id == id).cloned());
        let prev_folder_id = prev_msg.as_ref().and_then(|m| m.folder_id.clone());

        let prev_sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
        self.mail_messages.retain(|m| m.id != id);
        self.mail_detail_cache.remove(&id);
        self.mail_detail_missing.remove(&id);
        self.expanded_thread_ids.remove(&id);
        if self.pinned_mail.as_ref().is_some_and(|p| p.id == id) {
            self.pinned_mail = None;
        }
        self.bump_mail_gen();
        self.bump_flags_gen();
        if in_trash {
            let _ = self
                .storage
                .delete_mail_messages_by_ids(std::slice::from_ref(&id));
        } else {
            let _ = self.storage.move_mail_folder_local(&id, &trash_id);
        }
        if let Ok(folders) = self.storage.list_mail_folders() {
            self.mail_folders = folders;
            self.bump_folders_gen();
        }
        self.reselect_after_removal(ui, prev_sel);
        ui.info(if in_trash {
            "Deleted permanently"
        } else {
            "Moved to Trash"
        });

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            if in_trash {
                if let Err(err) = graph.delete_mail_message(&id).await {
                    if let Some(ref restore_msg) = prev_msg {
                        let st = storage.clone();
                        let restore_clone = restore_msg.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            st.upsert_mail_messages(std::slice::from_ref(&restore_clone))
                        })
                        .await;
                    }
                    let _ = tx.send(UiMsg::MailDeleteFailed {
                        original_id: id,
                        original_message: prev_msg,
                        error: err.to_string(),
                    });
                }
            } else {
                match graph.move_mail_message_with_meta(&id, &trash_id).await {
                    Ok((moved, attachments_expanded)) => {
                        let old_id = id.clone();
                        let moved_for_db = moved.clone();
                        let persisted = tokio::task::spawn_blocking(move || {
                            storage.replace_moved_mail_local_ex(
                                &old_id,
                                &moved_for_db,
                                attachments_expanded,
                            )
                        })
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(moved);
                        let _ = tx.send(UiMsg::MailMoved {
                            moves: vec![(id, persisted)],
                        });
                    }
                    Err(err) => {
                        if let Some(orig_fid) = prev_folder_id {
                            let st = storage.clone();
                            let restore_id = id.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                st.move_mail_folder_local(&restore_id, &orig_fid)
                            })
                            .await;
                        }
                        let _ = tx.send(UiMsg::MailDeleteFailed {
                            original_id: id,
                            original_message: prev_msg,
                            error: err.to_string(),
                        });
                    }
                }
            }
        });
    }

    pub fn move_mail_to_folder(
        &mut self,
        ui: &mut UiState,
        message_ids: Vec<String>,
        destination_folder_id: String,
        destination_name: String,
    ) {
        let snapshots: Vec<MailMessage> = message_ids
            .iter()
            .filter_map(|id| self.mail_snapshot(id))
            .collect();
        let prev_sel = ui.mail_list_scroll.selected_idx.unwrap_or(0);
        if self.active_folder_id != destination_folder_id {
            let id_set: HashSet<&str> = message_ids.iter().map(String::as_str).collect();
            self.mail_messages
                .retain(|m| !id_set.contains(m.id.as_str()));
            self.mail_detail_cache
                .retain(|id, _| !id_set.contains(id.as_str()));
            self.mail_detail_missing
                .retain(|id| !id_set.contains(id.as_str()));
            self.expanded_thread_ids
                .retain(|id| !id_set.contains(id.as_str()));
            if self
                .pinned_mail
                .as_ref()
                .is_some_and(|p| id_set.contains(p.id.as_str()))
            {
                self.pinned_mail = None;
            }
            self.bump_mail_gen();
        }
        for id in &message_ids {
            let _ = self
                .storage
                .move_mail_folder_local(id, &destination_folder_id);
        }
        self.refresh_mail_folders_from_storage();
        self.reselect_after_removal(ui, prev_sel);
        ui.success(format!("Moved to {destination_name}"));

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let mut moves = Vec::with_capacity(message_ids.len());
            for (attempt, id) in message_ids.iter().enumerate() {
                match graph
                    .move_mail_message_with_meta(id, &destination_folder_id)
                    .await
                {
                    Ok((moved, attachments_expanded)) => {
                        let st = storage.clone();
                        let old_id = id.clone();
                        let moved_for_db = moved.clone();
                        let persisted = tokio::task::spawn_blocking(move || {
                            st.replace_moved_mail_local_ex(
                                &old_id,
                                &moved_for_db,
                                attachments_expanded,
                            )
                        })
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(moved);
                        moves.push((id.clone(), persisted));
                    }
                    Err(err) => {
                        if !moves.is_empty() {
                            let _ = tx.send(UiMsg::MailMoved { moves });
                        }
                        // The failed message and every one not attempted yet go back where they were.
                        let not_moved: HashSet<&str> =
                            message_ids[attempt..].iter().map(String::as_str).collect();
                        let restored: Vec<MailMessage> = snapshots
                            .into_iter()
                            .filter(|m| not_moved.contains(m.id.as_str()))
                            .collect();
                        restore_mail_folders_local(&storage, &restored).await;
                        let _ = tx.send(UiMsg::MailMoveFailed {
                            restored,
                            label: "Move email".to_string(),
                            error: err.to_string(),
                        });
                        return;
                    }
                }
            }
            let _ = tx.send(UiMsg::MailMoved { moves });
        });
    }
}

/// Puts the cache rows of `snapshots` back into the folder each one was in before an optimistic move.
async fn restore_mail_folders_local(storage: &Storage, snapshots: &[MailMessage]) {
    let targets: Vec<(String, String)> = snapshots
        .iter()
        .filter_map(|m| Some((m.id.clone(), m.folder_id.clone()?)))
        .collect();
    if targets.is_empty() {
        return;
    }
    let st = storage.clone();
    let _ = tokio::task::spawn_blocking(move || {
        for (id, folder_id) in &targets {
            let _ = st.move_mail_folder_local(id, folder_id);
        }
    })
    .await;
}
