//! Calendar and Microsoft To Do `UiMsg` handlers.

use crate::sync::SyncCommand;

use super::super::{AppState, UiMsg, UiState};

impl AppState {
    pub(super) fn handle_calendar_msg(&mut self, ui: &mut UiState, msg: UiMsg) {
        match msg {
            UiMsg::CalendarEventCreated(created) => {
                let created_id = created.id.clone();
                self.calendar_events.push(created);
                self.calendar_events
                    .sort_by(|a, b| a.start_iso.cmp(&b.start_iso));
                self.active_event_id = Some(created_id.clone());
                let vis = self.visible_calendar_events(ui);
                ui.cal_list_scroll.selected_idx = vis.iter().position(|e| e.id == created_id);
                ui.cal_detail_scroll.offset = 0;
                if self.daemon_attached {
                    self.sync_ctrl.request(SyncCommand::SyncCalendar);
                }
            }
            UiMsg::CalendarEventDeleted(id) => {
                self.calendar_events.retain(|e| e.id != id);
                self.reconcile_calendar_selection(ui);
                if self.daemon_attached {
                    self.sync_ctrl.request(SyncCommand::SyncCalendar);
                }
            }
            UiMsg::CalendarEventDeleteFailed {
                original_event,
                error,
            } => {
                if let Some(ev) = original_event {
                    let ev_id = ev.id.clone();
                    if !self.calendar_events.iter().any(|e| e.id == ev_id) {
                        self.calendar_events.push(ev);
                        self.calendar_events
                            .sort_by(|a, b| a.start_iso.cmp(&b.start_iso));
                    }
                    if self.active_event_id.is_none() {
                        self.active_event_id = Some(ev_id);
                    }
                    self.reconcile_calendar_selection(ui);
                }
                ui.tasks.finish("Delete event", Some(error.clone()));
                ui.toasts.error(format!("Delete failed: {error}"));
            }
            UiMsg::CalendarRsvpDone {
                event_id,
                response_status,
            } => {
                if let Some(ev) = self.calendar_events.iter_mut().find(|e| e.id == event_id) {
                    ev.response_status = response_status;
                }
                if self.daemon_attached {
                    self.sync_ctrl.request(SyncCommand::SyncCalendar);
                }
            }
            UiMsg::CalendarRsvpFailed {
                event_id,
                prev_status,
                prev_mail_statuses,
                error,
            } => {
                if let Some(old_status) = prev_status {
                    if let Some(ev) = self.calendar_events.iter_mut().find(|e| e.id == event_id) {
                        ev.response_status = old_status;
                    }
                }
                for (msg_id, old_mail_status) in prev_mail_statuses {
                    if let Some(m) = self.mail_messages.iter_mut().find(|m| m.id == msg_id) {
                        if let Some(ref mut mr) = m.meeting_request {
                            mr.response_status = old_mail_status.clone();
                        }
                    }
                    if let Some(m) = self.mail_detail_cache.get_mut(&msg_id) {
                        if let Some(ref mut mr) = m.meeting_request {
                            mr.response_status = old_mail_status.clone();
                        }
                    }
                    if let Some(m) = self.pinned_mail.as_mut().filter(|m| m.id == msg_id) {
                        if let Some(ref mut mr) = m.meeting_request {
                            mr.response_status = old_mail_status;
                        }
                    }
                }
                self.bump_mail_gen();
                ui.tasks.finish("Calendar RSVP", Some(error.clone()));
                ui.toasts.error(format!("RSVP failed: {error}"));
            }
            _ => {} // Pre-filtered by handle_ui_msg.
        }
    }

    pub(super) fn handle_todo_msg(&mut self, ui: &mut UiState, msg: UiMsg) {
        match msg {
            UiMsg::TodoListCreated(list) => {
                let lid = list.id.clone();
                self.todo_lists.push(list);
                self.select_todo_list(ui, lid);
            }
            UiMsg::TodoTasksLoaded { list_id, tasks } => {
                if self.active_todo_list_id.as_deref() == Some(list_id.as_str()) {
                    self.todo_tasks = tasks;
                    self.reconcile_todo_selection(ui);
                }
            }
            UiMsg::TodoTaskCreated(task) => {
                if self.active_todo_list_id.as_deref() == Some(task.list_id.as_str()) {
                    self.active_todo_task_id = Some(task.id.clone());
                    self.todo_tasks.insert(0, task);
                    self.reconcile_todo_selection(ui);
                }
            }
            UiMsg::TodoTaskUpdated(task) => {
                if let Some(existing) = self.todo_tasks.iter_mut().find(|t| t.id == task.id) {
                    *existing = task;
                }
                self.reconcile_todo_selection(ui);
            }
            UiMsg::TodoTaskToggleFailed {
                original_task,
                error,
            } => {
                if let Some(existing) = self
                    .todo_tasks
                    .iter_mut()
                    .find(|t| t.id == original_task.id)
                {
                    *existing = original_task;
                }
                self.reconcile_todo_selection(ui);
                ui.tasks.finish("Update task", Some(error.clone()));
                ui.toasts.error(format!("Task update failed: {error}"));
            }
            UiMsg::TodoTaskDeleted(task_id) => {
                self.todo_tasks.retain(|t| t.id != task_id);
                self.reconcile_todo_selection(ui);
            }
            UiMsg::TodoTaskDeleteFailed {
                original_task,
                error,
            } => {
                if let Some(task) = original_task {
                    if self.active_todo_list_id.as_deref() == Some(task.list_id.as_str()) {
                        if let Ok(sorted) = self.storage.list_todo_tasks(Some(&task.list_id), true)
                        {
                            if !sorted.is_empty() {
                                self.todo_tasks = sorted;
                            } else if !self.todo_tasks.iter().any(|t| t.id == task.id) {
                                self.todo_tasks.push(task.clone());
                            }
                        } else if !self.todo_tasks.iter().any(|t| t.id == task.id) {
                            self.todo_tasks.push(task.clone());
                        }
                        if self.active_todo_task_id.is_none() {
                            self.active_todo_task_id = Some(task.id);
                        }
                        self.reconcile_todo_selection(ui);
                    }
                }
                ui.tasks.finish("Delete task", Some(error.clone()));
                ui.toasts.error(format!("Delete failed: {error}"));
            }
            _ => {} // Pre-filtered by handle_ui_msg.
        }
    }
}
