//! Focus, navigation rail/tabs/rows, folder expand/collapse, scrolling, and workspace preferences.

use std::time::Instant;

use bitefoundry_tui_chrome::LeaderState;

use crate::sync::SyncCommand;
use crate::ui::app::{AppState, CalendarRangeFilter, Focus, NarrowPane, ScrollState, UiState};
use crate::ui::hitmap::ButtonId;
use crate::ui::mail_view::retain_latest_reader_layout;
use crate::ui::nav_pane::{
    build_nav_rows_cached, nav_row_count, NavRow, TAB_CALENDAR, TAB_COUNT, TAB_MAIL, TAB_TASKS,
};
use crate::ui::overlays::Overlay;
use crate::ui::theme::Theme;

use super::{
    dispatch, overlays::load_current_preview_image, Action, DispatchOutcome, OutlookActionScope,
    OUTLOOK_ACTIONS,
};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> DispatchOutcome {
    match action {
        // Focus & layout
        Action::Focus(focus) => {
            ui.set_focus(focus);
        }
        Action::NextFocus => cycle_focus(ui, true),
        Action::PrevFocus => cycle_focus(ui, false),
        Action::ToggleZoom => {
            ui.leader = None;
            if ui.zoomed_pane.is_some() {
                ui.zoomed_pane = None;
            } else {
                let target = match ui.focus() {
                    Focus::Nav => Focus::Nav,
                    Focus::List => Focus::List,
                    Focus::Reader | Focus::Overlay => Focus::Reader,
                };
                ui.zoomed_pane = Some(target);
            }
        }
        Action::BeginLeader(ch) => {
            let scope = OutlookActionScope::from_focus(ui.focus());
            if OUTLOOK_ACTIONS.is_leader(ch, scope) {
                ui.leader = Some(LeaderState::new(ch, Instant::now()));
            } else {
                ui.leader = None;
            }
        }
        Action::LeaderChord(ch) => {
            let pending = ui.leader.take();
            if let Some(leader) = pending {
                let scope = OutlookActionScope::from_focus(ui.focus());
                if let Some(action_id) =
                    OUTLOOK_ACTIONS.resolve_leader_chord(leader.leader, ch, scope)
                {
                    let quit = dispatch(action_id.to_action(), app, ui);
                    return DispatchOutcome::Handled(quit);
                }
            }
        }
        Action::CancelLeader => {
            ui.leader = None;
        }
        Action::GoFolders => {
            ui.leader = None;
            ui.zoomed_pane = None;
            ui.show_nav_rail = true;
            ui.narrow_pane = NarrowPane::Folders;
            ui.set_focus(Focus::Nav);
        }
        Action::GoMailList => {
            ui.leader = None;
            ui.zoomed_pane = None;
            if ui.active_nav_tab != TAB_MAIL {
                let _ = dispatch(Action::SelectNavTab(TAB_MAIL), app, ui);
            }
            ui.medium_reader_fullscreen = false;
            ui.narrow_pane = NarrowPane::List;
            ui.set_focus(Focus::List);
        }
        Action::GoReader => {
            ui.leader = None;
            ui.zoomed_pane = None;
            ui.narrow_pane = NarrowPane::Read;
            ui.set_focus(Focus::Reader);
        }
        Action::GoCalendar => {
            ui.leader = None;
            ui.zoomed_pane = None;
            let _ = dispatch(Action::SelectNavTab(TAB_CALENDAR), app, ui);
        }
        Action::GoTasks => {
            ui.leader = None;
            ui.zoomed_pane = None;
            let _ = dispatch(Action::SelectNavTab(TAB_TASKS), app, ui);
        }
        Action::ToggleNavRail => {
            ui.zoomed_pane = None;
            ui.show_nav_rail = !ui.show_nav_rail;
            app.config.show_nav_rail = ui.show_nav_rail;
            let _ = app.config.save();
        }
        Action::SelectNarrowPane(pane) => {
            ui.narrow_pane = pane;
            match pane {
                NarrowPane::Folders => ui.set_focus(Focus::Nav),
                NarrowPane::List => ui.set_focus(Focus::List),
                NarrowPane::Read => ui.set_focus(Focus::Reader),
            }
        }
        Action::ToggleNotify => {
            ui.notify = !ui.notify;
            app.config.notify = ui.notify;
            let _ = app.config.save();
            ui.info(if ui.notify {
                "Desktop notifications: On"
            } else {
                "Desktop notifications: Off"
            });
        }
        Action::ToggleDensity => {
            ui.density = ui.density.toggle();
            app.config.density = ui.density;
            let _ = app.config.save();
            ui.info(format!("List density: {}", ui.density.label()));
        }
        Action::CycleTheme => {
            ui.theme_preset = ui.theme_preset.next();
            ui.theme = Theme::detect(ui.theme_preset);
            ui.active_theme_name = None;
            app.config.theme = ui.theme_preset;
            app.config.theme_name = None;
            let _ = app.config.save();
            app.clear_rendered_image_cache();
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                load_current_preview_image(app, ui);
            }
            ui.info(format!("Theme: {}", ui.theme_preset.label()));
        }
        Action::ShowDownloadDir => {
            ui.info(format!("Downloads folder: {}", app.download_dir.display()));
        }

        // Tabs & navigation
        Action::SelectNavTab(tab) => {
            ui.item_drag.cancel();
            ui.show_nav_rail = true;
            if ui.active_nav_tab == TAB_MAIL && tab != TAB_MAIL {
                retain_latest_reader_layout();
            }
            ui.active_nav_tab = tab.min(TAB_COUNT - 1);
            ui.medium_reader_fullscreen = false;
            ui.nav_selected = 1;
            ui.narrow_pane = NarrowPane::List;
            ui.set_focus(Focus::List);
            if ui.active_nav_tab == TAB_CALENDAR && app.active_event_id.is_none() {
                let vis = app.visible_calendar_events(ui);
                app.active_event_id = vis.first().map(|e| e.id.clone());
                if !vis.is_empty() {
                    ui.cal_list_scroll.selected_idx = Some(0);
                }
            } else if ui.active_nav_tab == TAB_TASKS && app.active_todo_task_id.is_none() {
                let vis = app.visible_todo_tasks(ui);
                app.active_todo_task_id = vis.first().map(|t| t.id.clone());
                if !vis.is_empty() {
                    ui.todo_list_scroll.selected_idx = Some(0);
                }
            }
            app.request_sync_for_active_view(ui.active_nav_tab);
        }
        Action::SelectNavRow(idx) => {
            activate_nav_row(app, ui, idx);
        }
        Action::NavCollapseFolder => nav_collapse_or_select_parent(app, ui),
        Action::NavExpandFolder => nav_expand_or_activate(app, ui),
        Action::NavToggleFolder => nav_toggle_folder(app, ui),
        Action::SelectCalendarDate(date) => {
            ui.cal_range = CalendarRangeFilter::SpecificDate(date);
            ui.cal_month_cursor = date;
            let vis = app.visible_calendar_events(ui);
            app.active_event_id = vis.first().map(|e| e.id.clone());
            ui.cal_list_scroll.selected_idx = (!vis.is_empty()).then_some(0);
            ui.cal_list_scroll.offset = 0;
            ui.cal_detail_scroll.offset = 0;
            ui.set_focus(Focus::List);
        }

        // Movement & scrolling
        Action::MoveUp => move_selection(app, ui, -1),
        Action::MoveDown => move_selection(app, ui, 1),
        Action::PreviewScrollDown => scroll_reader(ui, 3),
        Action::PreviewScrollUp => scroll_reader(ui, -3),
        Action::PreviewScrollHalfPageDown => scroll_reader(ui, reader_half_page(ui) as isize),
        Action::PreviewScrollHalfPageUp => scroll_reader(ui, -(reader_half_page(ui) as isize)),
        Action::ScrollPageUp => scroll_reader(ui, -(reader_half_page(ui) as isize)),
        Action::ScrollPageDown => scroll_reader(ui, reader_half_page(ui) as isize),
        Action::ScrollTop => match ui.focus() {
            Focus::Nav => ui.nav_selected = 1,
            Focus::List => move_list_edge(app, ui, true),
            Focus::Reader => active_detail_scroll_mut(ui).top(),
            Focus::Overlay => {}
        },
        Action::ScrollBottom => match ui.focus() {
            Focus::Nav => {
                let count = nav_row_count(app, ui);
                if count > 0 {
                    ui.nav_selected = count - 1;
                }
            }
            Focus::List => move_list_edge(app, ui, false),
            Focus::Reader => {
                let h = active_detail_scroll_mut(ui).area.height as usize;
                active_detail_scroll_mut(ui).bottom(h);
            }
            Focus::Overlay => {}
        },
        Action::Activate => handle_activate(app, ui),
        Action::SpaceAction => {
            if ui.active_nav_tab == TAB_TASKS {
                app.toggle_todo_completed(ui);
            } else {
                scroll_reader(ui, reader_half_page(ui) as isize);
            }
        }
        Action::ContextNew => match ui.active_nav_tab {
            TAB_CALENDAR => {
                let _ = dispatch(Action::OpenEventForm, app, ui);
            }
            TAB_TASKS => {
                if ui.focus() == Focus::Nav {
                    let _ = dispatch(Action::OpenNewTodoList, app, ui);
                } else {
                    let _ = dispatch(Action::OpenNewTodoTask, app, ui);
                }
            }
            _ => {
                let _ = dispatch(Action::OpenMailCompose, app, ui);
            }
        },
        Action::RefreshAll => {
            app.syncing = true;
            app.sync_summary = "Syncing...".to_string();
            app.sync_ctrl.request(SyncCommand::RefreshAll);
        }
        Action::CheckForUpdates => app.check_for_updates(ui, true, false),
        Action::ApplySelfUpdate => app.check_for_updates(ui, false, false),
        other => return DispatchOutcome::Unhandled(other),
    }

    DispatchOutcome::Handled(false)
}

fn cycle_focus(ui: &mut UiState, forward: bool) {
    let next = match (ui.focus(), forward) {
        (Focus::Nav, true) => {
            ui.narrow_pane = NarrowPane::List;
            Focus::List
        }
        (Focus::List, true) => {
            ui.narrow_pane = NarrowPane::Read;
            Focus::Reader
        }
        (Focus::Reader, true) => {
            ui.show_nav_rail = true;
            ui.narrow_pane = NarrowPane::Folders;
            Focus::Nav
        }
        (Focus::Nav, false) => {
            ui.narrow_pane = NarrowPane::Read;
            Focus::Reader
        }
        (Focus::List, false) => {
            ui.show_nav_rail = true;
            ui.narrow_pane = NarrowPane::Folders;
            Focus::Nav
        }
        (Focus::Reader, false) => {
            ui.narrow_pane = NarrowPane::List;
            Focus::List
        }
        (Focus::Overlay, _) => Focus::Overlay,
    };
    ui.set_focus(next);
}

pub(super) fn activate_nav_row(app: &mut AppState, ui: &mut UiState, idx: usize) {
    let rows = build_nav_rows_cached(app, ui);
    let Some(row) = rows.get(idx).cloned() else {
        return;
    };
    ui.nav_selected = idx;
    match row {
        NavRow::SectionHeader { .. } => {}
        NavRow::MailFolder { folder_id, .. } => {
            app.select_mail_folder(ui, folder_id);
            ui.narrow_pane = NarrowPane::List;
            ui.set_focus(Focus::List);
        }
        NavRow::CalendarRange { range, .. } => {
            ui.cal_range = range;
            let vis = app.visible_calendar_events(ui);
            app.active_event_id = vis.first().map(|e| e.id.clone());
            ui.cal_list_scroll.selected_idx = (!vis.is_empty()).then_some(0);
            ui.narrow_pane = NarrowPane::List;
            ui.set_focus(Focus::List);
        }
        NavRow::TodoList { list_id, .. } => {
            app.select_todo_list(ui, list_id);
            ui.narrow_pane = NarrowPane::List;
            ui.set_focus(Focus::List);
        }
        NavRow::ActionButton { action_id, .. } => {
            if action_id == ButtonId::NewTodoList {
                let _ = dispatch(Action::OpenNewTodoList, app, ui);
            }
        }
    }
}

/// The folder-pane rows and the index of the selected one (clamped), when there are rows.
fn selected_nav_row(app: &AppState, ui: &UiState) -> Option<(std::sync::Arc<[NavRow]>, usize)> {
    let rows = build_nav_rows_cached(app, ui);
    let idx = ui.nav_selected.min(rows.len().checked_sub(1)?);
    Some((rows, idx))
}

fn nav_collapse_or_select_parent(app: &mut AppState, ui: &mut UiState) {
    let Some((rows, idx)) = selected_nav_row(app, ui) else {
        return;
    };
    let NavRow::MailFolder {
        folder_id,
        depth,
        expanded,
        ..
    } = &rows[idx]
    else {
        return;
    };
    if *expanded {
        ui.collapsed_folder_ids.insert(folder_id.clone());
        ui.bump_nav_fold_gen();
        ui.nav_selected = idx;
    } else if *depth > 0 {
        // Rows are a pre-order listing, so the nearest row one level up is the parent.
        if let Some(parent) = rows[..idx].iter().rposition(
            |r| matches!(r, NavRow::MailFolder { depth: d, .. } if d.saturating_add(1) == *depth),
        ) {
            ui.nav_selected = parent;
        }
    }
}

fn nav_expand_or_activate(app: &mut AppState, ui: &mut UiState) {
    if let Some((rows, idx)) = selected_nav_row(app, ui) {
        if let NavRow::MailFolder {
            folder_id,
            has_children: true,
            expanded: false,
            ..
        } = &rows[idx]
        {
            ui.collapsed_folder_ids.remove(folder_id);
            ui.bump_nav_fold_gen();
            ui.nav_selected = idx;
            return;
        }
    }
    handle_activate(app, ui);
}

fn nav_toggle_folder(app: &mut AppState, ui: &mut UiState) {
    let Some((rows, idx)) = selected_nav_row(app, ui) else {
        return;
    };
    if let NavRow::MailFolder {
        folder_id,
        has_children: true,
        expanded,
        ..
    } = &rows[idx]
    {
        if *expanded {
            ui.collapsed_folder_ids.insert(folder_id.clone());
        } else {
            ui.collapsed_folder_ids.remove(folder_id);
        }
        ui.bump_nav_fold_gen();
        ui.nav_selected = idx;
    }
}

pub(super) fn move_selection(app: &mut AppState, ui: &mut UiState, delta: i32) {
    match ui.focus() {
        Focus::Nav => {
            let rows = build_nav_rows_cached(app, ui);
            if rows.is_empty() {
                return;
            }
            let mut idx = ui.nav_selected.min(rows.len() - 1);
            for _ in 0..rows.len() {
                idx = if delta < 0 {
                    if idx == 0 {
                        rows.len() - 1
                    } else {
                        idx - 1
                    }
                } else {
                    (idx + 1) % rows.len()
                };
                if rows[idx].is_selectable() {
                    ui.nav_selected = idx;
                    break;
                }
            }
        }
        Focus::List => match ui.active_nav_tab {
            TAB_MAIL => {
                let rows = app.visible_mail_rows_cached(ui);
                if rows.is_empty() {
                    return;
                }
                let cur = ui.mail_list_scroll.selected_idx.unwrap_or(0);
                let next = if delta < 0 {
                    cur.saturating_sub((-delta) as usize)
                } else {
                    (cur + delta as usize).min(rows.len() - 1)
                };
                app.select_mail_row(ui, next);
            }
            TAB_CALENDAR => {
                let vis = app.visible_calendar_events(ui);
                if vis.is_empty() {
                    return;
                }
                let cur = ui.cal_list_scroll.selected_idx.unwrap_or(0);
                let next = if delta < 0 {
                    cur.saturating_sub((-delta) as usize)
                } else {
                    (cur + delta as usize).min(vis.len() - 1)
                };
                ui.cal_list_scroll.selected_idx = Some(next);
                app.active_event_id = Some(vis[next].id.clone());
                ui.cal_detail_scroll.offset = 0;
            }
            TAB_TASKS => {
                let vis = app.visible_todo_tasks(ui);
                if vis.is_empty() {
                    return;
                }
                let cur = ui.todo_list_scroll.selected_idx.unwrap_or(0);
                let next = if delta < 0 {
                    cur.saturating_sub((-delta) as usize)
                } else {
                    (cur + delta as usize).min(vis.len() - 1)
                };
                ui.todo_list_scroll.selected_idx = Some(next);
                app.active_todo_task_id = Some(vis[next].id.clone());
                ui.todo_detail_scroll.offset = 0;
            }
            _ => {}
        },
        Focus::Reader => {
            scroll_reader(ui, delta as isize);
        }
        Focus::Overlay => {}
    }
}

fn move_list_edge(app: &mut AppState, ui: &mut UiState, top: bool) {
    match ui.active_nav_tab {
        TAB_MAIL => {
            let len = app.visible_mail_rows_cached(ui).len();
            if len > 0 {
                app.select_mail_row(ui, if top { 0 } else { len - 1 });
            }
        }
        TAB_CALENDAR => {
            let vis = app.visible_calendar_events(ui);
            if !vis.is_empty() {
                let idx = if top { 0 } else { vis.len() - 1 };
                ui.cal_list_scroll.selected_idx = Some(idx);
                app.active_event_id = Some(vis[idx].id.clone());
            }
        }
        TAB_TASKS => {
            let vis = app.visible_todo_tasks(ui);
            if !vis.is_empty() {
                let idx = if top { 0 } else { vis.len() - 1 };
                ui.todo_list_scroll.selected_idx = Some(idx);
                app.active_todo_task_id = Some(vis[idx].id.clone());
            }
        }
        _ => {}
    }
}

fn active_detail_scroll_mut(ui: &mut UiState) -> &mut ScrollState {
    match ui.active_nav_tab {
        TAB_CALENDAR => &mut ui.cal_detail_scroll,
        TAB_TASKS => &mut ui.todo_detail_scroll,
        _ => &mut ui.mail_read_scroll,
    }
}

fn reader_half_page(ui: &UiState) -> usize {
    let h = match ui.active_nav_tab {
        TAB_CALENDAR => ui.cal_detail_scroll.area.height,
        TAB_TASKS => ui.todo_detail_scroll.area.height,
        _ => ui.mail_read_scroll.area.height,
    };
    (h as usize / 2).max(4)
}

pub(super) fn scroll_reader(ui: &mut UiState, delta: isize) {
    let scroll = active_detail_scroll_mut(ui);
    let h = scroll.area.height as usize;
    if delta < 0 {
        scroll.scroll_up((-delta) as usize);
    } else {
        scroll.scroll_down(delta as usize, h);
    }
}

fn handle_activate(app: &mut AppState, ui: &mut UiState) {
    match ui.focus() {
        Focus::Nav => {
            activate_nav_row(app, ui, ui.nav_selected);
        }
        Focus::List => match ui.active_nav_tab {
            TAB_TASKS => app.toggle_todo_completed(ui),
            _ => {
                if ui.active_nav_tab == TAB_MAIL
                    && app.config.mark_read_mode != crate::config::MarkReadMode::Manual
                {
                    app.mark_active_mail_read();
                }
                if ui.term_width >= 80 && ui.term_width < 120 {
                    ui.medium_reader_fullscreen = true;
                }
                ui.narrow_pane = NarrowPane::Read;
                ui.set_focus(Focus::Reader);
            }
        },
        Focus::Reader => {
            let _ = dispatch(Action::OpenActiveLink, app, ui);
        }
        Focus::Overlay => {}
    }
}
