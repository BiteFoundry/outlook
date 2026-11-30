//! Frame drawing, pixel-graphics reconciliation, and background sync/daemon supervisor
//! for the TUI event loop.

use std::borrow::Cow;
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::Result;
use bitefoundry_media::pixel_layer::{
    clamp_pixel_rect_above_status, emit_pixel_payloads, erase_pixel_plan, mark_always_update_rects,
    parse_pixel_key, reconcile_and_emit_pixels, PixelLayerTracker,
};
use bitefoundry_tui_chrome::{
    is_actionable_key, is_safe_terminal_area, PasteBurstDetector, SyncGuard,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{Event as CrosstermEvent, MouseEventKind};
use ratatui::layout::Rect;
use tokio::sync::{mpsc, watch};

use super::TuiTerminal;
use crate::auth::AuthManager;
use crate::config::AppConfig;
use crate::graph::GraphClient;
use crate::img_preview::ActivePixelGraphic;
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{self, FocusTarget, SyncCommand};
use crate::ui::{
    self, action,
    action::Action,
    app::{AppState, UiMsg, UiState},
    event,
    overlays::Overlay,
};

const ACTIVITY_THROTTLE: Duration = Duration::from_secs(5);
const FOCUS_SYNC_DEBOUNCE: Duration = Duration::from_secs(2);
const PASTE_BURST_POLL: Duration = Duration::from_millis(2);
const MAX_PASTE_BURST_EVENTS: usize = 4096;

pub(super) enum LoopStep {
    Continue,
    Quit,
}

fn notify_activity_throttled(app: &AppState, last_activity_sent: &mut Option<Instant>) {
    if last_activity_sent.is_none_or(|t| t.elapsed() >= ACTIVITY_THROTTLE) {
        app.sync_ctrl.request(SyncCommand::NotifyUserActivity);
        *last_activity_sent = Some(Instant::now());
    }
}

pub(super) async fn process_terminal_event_with_burst(
    first_ev: CrosstermEvent,
    events: &mut mpsc::UnboundedReceiver<CrosstermEvent>,
    app: &mut AppState,
    ui: &mut UiState,
    dirty: &mut bool,
    last_activity_sent: &mut Option<Instant>,
    last_focus_sync: &mut Option<Instant>,
) -> LoopStep {
    let CrosstermEvent::Key(first_key) = first_ev else {
        return handle_terminal_event(
            first_ev,
            app,
            ui,
            dirty,
            last_activity_sent,
            last_focus_sync,
        );
    };
    if !ui.accepts_text_input() || !PasteBurstDetector::is_candidate_key(&first_key) {
        return handle_terminal_event(
            CrosstermEvent::Key(first_key),
            app,
            ui,
            dirty,
            last_activity_sent,
            last_focus_sync,
        );
    }

    let mut detector = PasteBurstDetector::default();
    detector.push(first_key);
    let mut trailing_event = None;
    let mut stream_ended = false;

    while detector.len() < MAX_PASTE_BURST_EVENTS {
        let next_ev = match events.try_recv() {
            Ok(ev) => Some(ev),
            Err(mpsc::error::TryRecvError::Disconnected) => {
                stream_ended = true;
                break;
            }
            Err(mpsc::error::TryRecvError::Empty) if !detector.has_enter() => break,
            Err(mpsc::error::TryRecvError::Empty) => {
                match tokio::time::timeout(PASTE_BURST_POLL, events.recv()).await {
                    Ok(Some(ev)) => Some(ev),
                    Ok(None) => {
                        stream_ended = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
        };
        match next_ev {
            Some(CrosstermEvent::Key(k)) if !is_actionable_key(k) => continue,
            Some(CrosstermEvent::Key(k)) if PasteBurstDetector::is_candidate_key(&k) => {
                detector.push(k);
            }
            Some(other) => {
                trailing_event = Some(other);
                break;
            }
            None => break,
        }
    }

    match detector.into_paste_or_keys() {
        Ok(coalesced) => {
            notify_activity_throttled(app, last_activity_sent);
            *dirty = true;
            if action::dispatch(Action::Paste(coalesced), app, ui) {
                return LoopStep::Quit;
            }
        }
        Err(keys) => {
            for k in keys {
                if matches!(
                    handle_terminal_event(
                        CrosstermEvent::Key(k),
                        app,
                        ui,
                        dirty,
                        last_activity_sent,
                        last_focus_sync,
                    ),
                    LoopStep::Quit
                ) {
                    return LoopStep::Quit;
                }
            }
        }
    }

    if let Some(extra) = trailing_event {
        if matches!(
            handle_terminal_event(extra, app, ui, dirty, last_activity_sent, last_focus_sync),
            LoopStep::Quit
        ) {
            return LoopStep::Quit;
        }
    }

    if stream_ended {
        LoopStep::Quit
    } else {
        LoopStep::Continue
    }
}

pub(super) fn handle_terminal_event(
    ev: CrosstermEvent,
    app: &mut AppState,
    ui: &mut UiState,
    dirty: &mut bool,
    last_activity_sent: &mut Option<Instant>,
    last_focus_sync: &mut Option<Instant>,
) -> LoopStep {
    match ev {
        CrosstermEvent::Key(key) => {
            if let Some(act) = event::resolve_key_with_leader(key, ui) {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                if action::dispatch(act, app, ui) {
                    return LoopStep::Quit;
                }
            }
        }
        CrosstermEvent::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                let delta = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    -3
                } else {
                    3
                };
                if action::dispatch(
                    Action::MouseScroll {
                        delta,
                        column: mouse.column,
                        row: mouse.row,
                    },
                    app,
                    ui,
                ) {
                    return LoopStep::Quit;
                }
            }
            MouseEventKind::Moved => {
                if action::handle_mouse_move(mouse.column, mouse.row, ui) {
                    *dirty = true;
                }
            }
            MouseEventKind::Drag(_) => {
                let active = ui.divider_drag.is_dragging()
                    || ui.scrollbar_drag.is_dragging()
                    || ui.item_drag.is_engaged()
                    || ui.drag_selection.is_pending()
                    || ui.drag_selection.is_active();
                if active {
                    if let Some(act) = event::mouse_to_action(mouse, &ui.hitmap) {
                        *dirty = true;
                        if action::dispatch(act, app, ui) {
                            return LoopStep::Quit;
                        }
                    }
                }
            }
            _ => {
                if let Some(act) = event::mouse_to_action(mouse, &ui.hitmap) {
                    notify_activity_throttled(app, last_activity_sent);
                    *dirty = true;
                    if action::dispatch(act, app, ui) {
                        return LoopStep::Quit;
                    }
                }
            }
        },
        CrosstermEvent::Paste(text) => {
            notify_activity_throttled(app, last_activity_sent);
            *dirty = true;
            if action::dispatch(Action::Paste(text), app, ui) {
                return LoopStep::Quit;
            }
        }
        CrosstermEvent::Resize(w, h) => {
            ui.term_width = w;
            ui.term_height = h;
            *dirty = true;
            #[cfg(not(windows))]
            {
                let _ = crate::img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
                if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                    let _ = action::dispatch(Action::LoadPreviewImage, app, ui);
                }
            }
            #[cfg(windows)]
            {
                ui.cell_px_refresh_pending = true;
            }
        }
        CrosstermEvent::FocusGained => {
            let now = Instant::now();
            app.sync_ctrl.notify_activity();
            *last_activity_sent = Some(now);
            if last_focus_sync
                .is_none_or(|t| now.saturating_duration_since(t) >= FOCUS_SYNC_DEBOUNCE)
            {
                *last_focus_sync = Some(now);
                app.request_sync_for_active_view(ui.active_nav_tab);
                if let Some(Overlay::MailCompose(c)) = ui.overlays.last() {
                    if c.field <= 2 {
                        app.request_contacts_sync();
                    }
                }
            }
        }
        _ => {}
    }
    LoopStep::Continue
}

/// Overlay Z-order guard: blocks inline pixel graphics whenever any modal overlay is active,
/// allows `ImagePreview` modal graphics only when `ImagePreview` is topmost,
/// allows `HtmlPreview` inline graphics (`html:...`) only when `HtmlPreview` is topmost,
/// and blocks everything when another modal (e.g., `ConfirmDialog`) sits on top.
pub(super) fn pixel_graphics_allowed_for_overlays(overlays: &[Overlay], cache_key: &str) -> bool {
    if overlays.is_empty() {
        !cache_key.starts_with("modal:") && !cache_key.starts_with("html:")
    } else if matches!(overlays.last(), Some(Overlay::ImagePreview(_))) {
        !cache_key.starts_with("inline:") && !cache_key.starts_with("html:")
    } else if matches!(overlays.last(), Some(Overlay::HtmlPreview(_))) {
        cache_key.starts_with("html:")
    } else {
        false
    }
}

fn build_desired_pixels(
    app: &AppState,
    ui: &UiState,
) -> (Vec<ActivePixelGraphic>, Vec<Option<String>>) {
    let mut desired = Vec::new();
    let mut payloads = Vec::new();
    for pg in &ui.pending_pixel_graphics {
        if !pixel_graphics_allowed_for_overlays(&ui.overlays, &pg.cache_key) {
            continue;
        }
        let Some(clamped) = clamp_pixel_rect_above_status(pg.rect, ui.term_width, ui.term_height)
        else {
            continue;
        };
        if let Some(ref payload) = pg.payload {
            if pg.rect.width <= clamped.width && pg.rect.height <= clamped.height {
                desired.push(ActivePixelGraphic::new(
                    pg.cache_key.clone(),
                    pg.rect,
                    pg.protocol,
                    payload.len(),
                ));
                payloads.push(Some(payload.clone()));
            }
            continue;
        }
        let parsed = parse_pixel_key(&pg.cache_key);
        let Some(rendered) = app.image_cache.get(parsed.base_key) else {
            continue;
        };
        let Some(payload_len) = rendered.pixel_payload.as_deref().map(str::len) else {
            continue;
        };
        let dims = match parsed.crop {
            Some((sx, sy, vw, vh)) => rendered.viewport_cell_dims(sx, sy, vw, vh).or_else(|| {
                (rendered.cols <= vw && rendered.rows <= vh)
                    .then_some((rendered.cols, rendered.rows))
            }),
            None => Some((rendered.cols, rendered.rows)),
        };
        let Some((draw_cols, draw_rows)) = dims else {
            continue;
        };
        if draw_cols > 0
            && draw_rows > 0
            && draw_cols <= ui.term_width.saturating_sub(pg.rect.x)
            && draw_rows <= ui.term_height.saturating_sub(1).saturating_sub(pg.rect.y)
        {
            desired.push(ActivePixelGraphic {
                cache_key: pg.cache_key.clone(),
                rect: Rect::new(pg.rect.x, pg.rect.y, draw_cols, draw_rows),
                protocol: pg.protocol,
                cols: draw_cols,
                rows: draw_rows,
                payload_len,
            });
            payloads.push(None);
        }
    }
    (desired, payloads)
}

fn resolve_pixel_payload<'a>(
    graphic: &ActivePixelGraphic,
    prebuilt: Option<String>,
    app: &'a AppState,
) -> Option<Cow<'a, str>> {
    if let Some(p) = prebuilt {
        return Some(Cow::Owned(p));
    }
    let parsed = parse_pixel_key(&graphic.cache_key);
    let rendered = app.image_cache.get(parsed.base_key)?;
    if let Some((sx, sy, vw, vh)) = parsed.crop {
        rendered
            .viewport_pixel_payload(sx, sy, vw, vh)
            .map(|(p, _, _)| Cow::Owned(p))
            .or_else(|| {
                (rendered.cols <= vw && rendered.rows <= vh)
                    .then(|| rendered.pixel_payload.as_deref().map(Cow::Borrowed))
                    .flatten()
            })
    } else {
        rendered.pixel_payload.as_deref().map(Cow::Borrowed)
    }
}

pub(super) fn clear_active_pixels(
    terminal: &mut TuiTerminal,
    ui: &mut UiState,
    pixel_tracker: &mut PixelLayerTracker,
) {
    let clear_plan = pixel_tracker.plan_transition(&[], (ui.term_width, ui.term_height));
    let _ = erase_pixel_plan(
        terminal.backend_mut().inner_mut(),
        &clear_plan,
        (ui.term_width, ui.term_height),
    );
    pixel_tracker.clear();
    ui.active_pixel_graphics.clear();
}

pub(super) fn draw_frame(
    terminal: &mut TuiTerminal,
    app: &mut AppState,
    ui: &mut UiState,
    pixel_tracker: &mut PixelLayerTracker,
) -> Result<()> {
    let size = terminal.size()?;
    if !is_safe_terminal_area(Rect::new(0, 0, size.width, size.height)) {
        return Ok(());
    }

    let sync_guard = SyncGuard::begin()?;
    let mut cursor_pos = None;
    let mut cursor_set_in_draw = false;
    let had_active_pixels = pixel_tracker.has_active();
    let mut rendered_buf_for_pixel_erase: Option<Buffer> = None;

    terminal.draw(|frame| {
        cursor_pos = ui::draw(frame, app, ui);
        if ui.drag_selection.is_pending() || ui.drag_selection.is_active() {
            ui.last_frame_buf = Some(frame.buffer_mut().clone());
        } else if ui.last_frame_buf.is_some() {
            ui.last_frame_buf = None;
        }
        if had_active_pixels {
            rendered_buf_for_pixel_erase = Some(frame.buffer_mut().clone());
        }
        if ui.pending_pixel_graphics.is_empty() {
            if let Some((cx, cy)) = cursor_pos {
                frame.set_cursor_position((cx, cy));
                cursor_set_in_draw = true;
            }
        }
    })?;

    let term_size = (ui.term_width, ui.term_height);
    let (desired, mut prebuilt_payloads) = build_desired_pixels(app, ui);
    let plan = pixel_tracker.plan_transition(&desired, term_size);

    let (committed, pixels_touched) = if plan.erase_and_redraw {
        let erased = erase_pixel_plan(terminal.backend_mut().inner_mut(), &plan, term_size)?;
        ui.active_pixel_graphics.clear();
        let redraw_size = terminal.size()?;
        if is_safe_terminal_area(Rect::new(0, 0, redraw_size.width, redraw_size.height)) {
            if let Some(mut saved_buf) = rendered_buf_for_pixel_erase {
                mark_always_update_rects(&mut saved_buf, &plan.erase_rects);
                terminal.draw(|frame| {
                    let dst = frame.buffer_mut();
                    if dst.area == saved_buf.area {
                        *dst = saved_buf;
                    } else {
                        cursor_pos = ui::draw(frame, app, ui);
                        mark_always_update_rects(frame.buffer_mut(), &plan.erase_rects);
                    }
                })?;
            }
        }
        let committed = emit_pixel_payloads(
            terminal.backend_mut().inner_mut(),
            &desired,
            &plan,
            |idx, graphic| {
                resolve_pixel_payload(
                    graphic,
                    prebuilt_payloads.get_mut(idx).and_then(Option::take),
                    app,
                )
            },
        )?;
        let emitted = plan.emit_desired && !committed.is_empty();
        pixel_tracker.commit_with_plan(committed.clone(), term_size, &plan);
        (committed, erased || emitted)
    } else {
        let outcome = reconcile_and_emit_pixels(
            pixel_tracker,
            terminal.backend_mut().inner_mut(),
            &desired,
            term_size,
            |_, _| Ok(()),
            |idx, graphic| {
                resolve_pixel_payload(
                    graphic,
                    prebuilt_payloads.get_mut(idx).and_then(Option::take),
                    app,
                )
            },
        )?;
        (outcome.committed, outcome.pixels_touched)
    };

    ui.active_pixel_graphics = committed
        .iter()
        .map(|g| (g.cache_key.clone(), g.rect, g.protocol))
        .collect();

    if pixels_touched || !cursor_set_in_draw {
        if let Some((cx, cy)) = cursor_pos {
            let _ = terminal.show_cursor();
            let _ = terminal.set_cursor_position((cx, cy));
        } else {
            let _ = terminal.hide_cursor();
        }
    }

    terminal.backend_mut().inner_mut().flush()?;
    sync_guard.finish()?;
    Ok(())
}

pub(super) struct SyncSupervisorArgs {
    pub(super) config: AppConfig,
    pub(super) auth: AuthManager,
    pub(super) graph: GraphClient,
    pub(super) storage: Storage,
    pub(super) core_tx: mpsc::UnboundedSender<CoreEvent>,
    pub(super) ui_tx: mpsc::UnboundedSender<UiMsg>,
    pub(super) proxy_focus_rx: watch::Receiver<FocusTarget>,
    pub(super) proxy_nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
}

pub(super) fn spawn_sync_supervisor(args: SyncSupervisorArgs) {
    let SyncSupervisorArgs {
        config,
        auth,
        graph,
        storage,
        core_tx,
        ui_tx,
        mut proxy_focus_rx,
        mut proxy_nudge_rx,
    } = args;
    tokio::spawn(async move {
        let expected_user_id = auth
            .current_tokens()
            .await
            .and_then(|t| t.user_id)
            .filter(|id| !id.is_empty());
        if core_tx.is_closed() {
            return;
        }
        if config.auto_daemon {
            let _ = crate::daemon::ensure_daemon_started(&config).await;
        }
        if core_tx.is_closed() {
            return;
        }

        let mut fell_back_from_daemon = false;
        if let Some(mut conn) =
            crate::daemon::try_connect_tui(&config, expected_user_id.as_deref()).await
        {
            let _ = ui_tx.send(UiMsg::DaemonAttached {
                pid: conn.status.pid,
                sync_busy: conn.status.sync_busy,
            });
            let initial_focus = proxy_focus_rx.borrow_and_update().clone();
            if initial_focus != FocusTarget::default() {
                conn.sync_ctrl.set_focus(initial_focus);
            }
            loop {
                tokio::select! {
                    ev = conn.events_rx.recv() => match ev {
                        Some(core_ev) => {
                            if core_tx.send(core_ev).is_err() {
                                return;
                            }
                        }
                        None => { fell_back_from_daemon = true; break; }
                    },
                    cmd = proxy_nudge_rx.recv() => match cmd {
                        None | Some(SyncCommand::Shutdown) => return,
                        Some(cmd) => conn.sync_ctrl.request(cmd),
                    },
                    changed = proxy_focus_rx.changed() => {
                        if changed.is_err() { return; }
                        conn.sync_ctrl.set_focus(proxy_focus_rx.borrow_and_update().clone());
                    }
                }
            }
        }
        if core_tx.is_closed() {
            return;
        }

        let local_ctrl = sync::spawn_sync_engine(config, graph, storage, core_tx);
        let _ = ui_tx.send(if fell_back_from_daemon {
            UiMsg::DaemonDetached
        } else {
            UiMsg::StartLocalBootstrap
        });
        let current_focus = proxy_focus_rx.borrow_and_update().clone();
        if current_focus != FocusTarget::default() {
            local_ctrl.set_focus(current_focus);
        }
        loop {
            tokio::select! {
                cmd = proxy_nudge_rx.recv() => match cmd {
                    None | Some(SyncCommand::Shutdown) => { local_ctrl.request(SyncCommand::Shutdown); break; }
                    Some(cmd) => local_ctrl.request(cmd),
                },
                changed = proxy_focus_rx.changed() => {
                    if changed.is_err() { local_ctrl.request(SyncCommand::Shutdown); break; }
                    local_ctrl.set_focus(proxy_focus_rx.borrow_and_update().clone());
                }
            }
        }
    });
}
