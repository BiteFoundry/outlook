//! Mail attachment download and local/remote mail search requests.

use std::sync::{atomic::Ordering, Arc};

use crate::parser;
use crate::ui::toast::ToastKind;

use super::super::{AppState, UiMsg, UiState};

impl AppState {
    pub fn download_mail_attachment(
        &mut self,
        ui: &mut UiState,
        msg_id: String,
        attach_index: usize,
    ) {
        let Some(msg) = self.resolve_mail_for_action(&msg_id) else {
            ui.info("Email not found");
            return;
        };
        let eff = parser::effective_mail_attachments(&msg);
        let Some(att) = eff.get(attach_index).cloned() else {
            ui.info("Attachment not found");
            return;
        };
        let att_name = if att.name.trim().is_empty() {
            "attachment".to_string()
        } else {
            att.name.clone()
        };
        let task_label = format!("Download {att_name}");
        ui.tasks.begin(task_label.clone());

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let graph = self.graph.clone();
        let dest = self.download_dir.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            match graph.download_mail_attachment(&msg_id, &att, &dest).await {
                Ok(file) => {
                    let msg = format!("Saved: {}", file.path.display());
                    let _ = tx.send(UiMsg::AttachmentDownloaded(file));
                    let _ = tx.send(UiMsg::TaskDone {
                        label: task_label,
                        error: None,
                        toast: Some((msg, ToastKind::Success)),
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::TaskDone {
                        label: task_label,
                        error: Some(err.to_string()),
                        toast: Some((format!("Download failed: {err}"), ToastKind::Error)),
                    });
                }
            }
        });
    }

    pub fn search_local_mail(&mut self, ui: &mut UiState, query: String) {
        self.search_query = query.clone();
        self.search_generation = self.search_generation.wrapping_add(1);
        let generation = self.search_generation;
        self.search_gen_atomic.store(generation, Ordering::SeqCst);
        self.search_remote_inflight = false;
        self.search_remote_done = false;
        self.search_error = None;

        let trimmed_len = query.trim().chars().count();
        if trimmed_len == 0 {
            self.search_results.clear();
            self.searching = false;
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            self.search_results = self
                .storage
                .search_mail(&query, None, 100)
                .unwrap_or_default();
            self.searching = false;
            return;
        }

        self.searching = true;
        self.search_remote_inflight = trimmed_len >= 2;
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        let local_gen_atomic = Arc::clone(&self.search_gen_atomic);
        let local_query = query.clone();
        let task_label = "Search mail".to_string();
        ui.tasks.begin(task_label.clone());
        tokio::spawn(async move {
            let q = local_query.clone();
            let hits = tokio::task::spawn_blocking(move || {
                storage.search_mail(&q, None, 100).unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            if local_gen_atomic.load(Ordering::SeqCst) == generation {
                let _ = tx.send(UiMsg::SearchResults {
                    query: local_query,
                    generation,
                    hits,
                });
            }
            let _ = tx.send(UiMsg::TaskDone {
                label: task_label,
                error: None,
                toast: None,
            });
        });

        if trimmed_len >= 2 {
            let graph = self.graph.clone();
            let storage = self.storage.clone();
            let tx = self.ui_tx.clone();
            let gen_atomic = Arc::clone(&self.search_gen_atomic);
            let remote_query = query;
            let remote_label = "Remote mail search".to_string();
            ui.tasks.begin(remote_label.clone());
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                if gen_atomic.load(Ordering::SeqCst) != generation {
                    let _ = tx.send(UiMsg::TaskDone {
                        label: remote_label,
                        error: None,
                        toast: None,
                    });
                    return;
                }
                match graph.search_mail_remote(&remote_query, 50).await {
                    Ok(messages) => {
                        let st = storage.clone();
                        let to_store = messages.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = st.upsert_mail_messages(&to_store);
                        })
                        .await;
                        if gen_atomic.load(Ordering::SeqCst) == generation {
                            let _ = tx.send(UiMsg::RemoteSearchResults {
                                query: remote_query,
                                generation,
                                messages,
                            });
                        }
                        let _ = tx.send(UiMsg::TaskDone {
                            label: remote_label,
                            error: None,
                            toast: None,
                        });
                    }
                    Err(err) => {
                        let err_msg = err.to_string();
                        if gen_atomic.load(Ordering::SeqCst) == generation {
                            let _ = tx.send(UiMsg::RemoteSearchFailed {
                                query: remote_query,
                                generation,
                                error: err_msg.clone(),
                            });
                        }
                        let _ = tx.send(UiMsg::TaskDone {
                            label: remote_label,
                            error: Some(err_msg),
                            toast: None,
                        });
                    }
                }
            });
        }
    }

    pub fn search_remote_mail(&mut self, ui: &mut UiState, query: String) {
        self.search_query = query.clone();
        self.search_generation = self.search_generation.wrapping_add(1);
        let generation = self.search_generation;
        self.search_gen_atomic.store(generation, Ordering::SeqCst);
        self.search_remote_done = false;
        self.search_error = None;

        if query.trim().is_empty() || tokio::runtime::Handle::try_current().is_err() {
            self.searching = false;
            self.search_remote_inflight = false;
            return;
        }
        self.searching = true;
        self.search_remote_inflight = true;
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        let gen_atomic = Arc::clone(&self.search_gen_atomic);
        let task_label = "Remote mail search".to_string();
        ui.tasks.begin(task_label.clone());
        tokio::spawn(async move {
            match graph.search_mail_remote(&query, 50).await {
                Ok(messages) => {
                    let st = storage.clone();
                    let to_store = messages.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = st.upsert_mail_messages(&to_store);
                    })
                    .await;
                    if gen_atomic.load(Ordering::SeqCst) == generation {
                        let _ = tx.send(UiMsg::RemoteSearchResults {
                            query,
                            generation,
                            messages,
                        });
                    }
                    let _ = tx.send(UiMsg::TaskDone {
                        label: task_label,
                        error: None,
                        toast: None,
                    });
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    if gen_atomic.load(Ordering::SeqCst) == generation {
                        let _ = tx.send(UiMsg::RemoteSearchFailed {
                            query,
                            generation,
                            error: err_msg.clone(),
                        });
                    }
                    let _ = tx.send(UiMsg::TaskDone {
                        label: task_label,
                        error: Some(err_msg.clone()),
                        toast: Some((format!("Search failed: {err_msg}"), ToastKind::Error)),
                    });
                }
            }
        });
    }
}
