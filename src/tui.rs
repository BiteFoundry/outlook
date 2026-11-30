//! TUI entry shell: terminal raw mode, mouse capture, keyboard enhancement, event loop, external editor,
//! backed by [`bitefoundry_tui_chrome::terminal`] and [`bitefoundry_media::pixel_layer`].

use std::io::{self, BufWriter, Stdout, Write};
use std::time::{Duration, Instant};

use anyhow::Result;
use bitefoundry_media::pixel_layer::{flush_kitty_cleanup_if_used, PixelLayerTracker};
#[cfg(test)]
use bitefoundry_media::pixel_layer::{mark_always_update_rects, parse_pixel_key};
#[cfg(windows)]
use bitefoundry_tui_chrome::refresh_cell_px_paused;
use bitefoundry_tui_chrome::{
    earliest_deadline, event_invalidates_hitmap as chrome_event_invalidates_hitmap,
    install_panic_hook, next_loop_deadline, register_panic_cleanup, run_with_suspended_tui,
    EventReader, FramePacer, PasteBurstDetector, TermEventBacklog, TerminalGuard, TerminalOptions,
    BATCH_EVENT_CAP, BATCH_TIME_CAP, WHICH_KEY_TIMEOUT,
};
use ratatui::backend::CrosstermBackend;
#[cfg(test)]
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{Event as CrosstermEvent, MouseEvent, MouseEventKind};
#[cfg(test)]
use ratatui::layout::Rect;
use ratatui::Terminal;
use tokio::sync::{mpsc, watch};

#[path = "tui_runtime.rs"]
mod runtime;

use runtime::{
    clear_active_pixels, draw_frame, process_terminal_event_with_burst, spawn_sync_supervisor,
    LoopStep, SyncSupervisorArgs,
};
#[cfg(test)]
use runtime::{handle_terminal_event, pixel_graphics_allowed_for_overlays};

use crate::auth::AuthManager;
use crate::config::{AppConfig, ImageProtocolPreference, Persona};
use crate::graph::GraphClient;
#[cfg(test)]
use crate::img_preview::ActivePixelGraphic;
use crate::img_preview::{self, TerminalGraphicsCaps};
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{FocusTarget, SyncCommand, SyncController};
use crate::ui::{
    self,
    app::{AppState, UiMsg, UiState},
    composer,
    overlays::Overlay,
};
#[cfg(windows)]
use crate::ui::{action, action::Action};

const SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(120);

type TuiTerminal = Terminal<CrosstermBackend<BufWriter<Stdout>>>;

#[cfg(windows)]
const VT_ENABLE_FOCUS: &str = "\x1b[?1004h";

fn enter_tui_terminal(
    image_protocol: ImageProtocolPreference,
) -> Result<(TerminalGuard, TuiTerminal, TerminalGraphicsCaps)> {
    register_panic_cleanup(|| {
        let mut stdout = io::stdout();
        let _ = flush_kitty_cleanup_if_used(&mut stdout, false);
    });
    install_panic_hook();

    // Enter raw mode & alternate screen without mouse capture first so Windows ConPTY
    // snapshots the original shell mode before probing graphics & cell pixel dimensions.
    let guard = TerminalGuard::enter_with_options(TerminalOptions {
        mouse: false,
        bracketed_paste: cfg!(not(windows)),
        focus_change: true,
        keyboard_enhancement: true,
    })?;
    let graphics_caps = img_preview::probe_terminal_graphics_caps(image_protocol);
    guard.set_mouse_capture(true)?;

    #[cfg(windows)]
    {
        let mut stdout = io::stdout();
        let _ = stdout.write_all(VT_ENABLE_FOCUS.as_bytes());
        let _ = stdout.flush();
    }

    let backend = CrosstermBackend::new(BufWriter::with_capacity(64 * 1024, io::stdout()));
    let mut terminal = Terminal::new(backend)?;
    terminal.hide_cursor()?;
    terminal.clear()?;

    Ok((guard, terminal, graphics_caps))
}

fn has_active_spinner(app: &AppState, ui: &UiState) -> bool {
    ui.poll_retrying || app.syncing || ui.tasks.first_running().is_some()
}

#[cfg(test)]
fn next_ui_deadline(app: &AppState, ui: &UiState, now: Instant) -> Option<Instant> {
    next_loop_deadline(
        has_active_spinner(app, ui),
        SPINNER_TICK_INTERVAL,
        ui.toasts.next_expiry(),
        ui.leader.map(|l| l.expiry(WHICH_KEY_TIMEOUT)),
        None,
        None,
        now,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutSnapshot {
    overlays_len: usize,
    top_overlay: Option<ui::overlays::OverlayKind>,
    active_nav_tab: usize,
    show_nav_rail: bool,
    medium_reader_fullscreen: bool,
    narrow_pane: ui::app::NarrowPane,
    zoomed_pane: Option<ui::app::Focus>,
    leader: Option<char>,
    active_mail_epoch: u64,
    mail_data_gen: u64,
    mail_folders_gen: u64,
    nav_fold_gen: u64,
    nav_width_override: Option<u16>,
    list_width_override: Option<u16>,
    term_size: (u16, u16),
}

impl LayoutSnapshot {
    fn capture(app: &AppState, ui: &UiState) -> Self {
        Self {
            overlays_len: ui.overlays.len(),
            top_overlay: ui.overlays.last().map(Overlay::kind),
            active_nav_tab: ui.active_nav_tab,
            show_nav_rail: ui.show_nav_rail,
            medium_reader_fullscreen: ui.medium_reader_fullscreen,
            narrow_pane: ui.narrow_pane,
            zoomed_pane: ui.zoomed_pane,
            leader: ui.leader.map(|l| l.leader),
            active_mail_epoch: app.active_mail_epoch,
            mail_data_gen: app.mail_data_gen,
            mail_folders_gen: app.mail_folders_gen,
            nav_fold_gen: ui.nav_fold_gen,
            nav_width_override: ui.nav_width_override,
            list_width_override: ui.list_width_override,
            term_size: (ui.term_width, ui.term_height),
        }
    }
}

fn event_invalidates_hitmap(ev: &CrosstermEvent) -> bool {
    chrome_event_invalidates_hitmap(ev)
        || matches!(
            ev,
            CrosstermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Up(_),
                ..
            })
        )
}

pub async fn run(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
) -> Result<()> {
    run_with_options(config, auth, graph, storage, None, false).await
}

pub async fn run_with_theme(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    theme_override: Option<String>,
) -> Result<()> {
    run_with_options(config, auth, graph, storage, theme_override, false).await
}

pub async fn run_with_options(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    theme_override: Option<String>,
    no_nerd_fonts: bool,
) -> Result<()> {
    run_with_persona_and_theme(
        config,
        Persona::detect(),
        auth,
        graph,
        storage,
        theme_override,
        no_nerd_fonts,
    )
    .await
}

pub async fn run_with_persona_and_theme(
    config: AppConfig,
    _persona: Persona,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    theme_override: Option<String>,
    no_nerd_fonts: bool,
) -> Result<()> {
    let (mut guard, mut terminal, graphics_caps) = enter_tui_terminal(config.image_protocol)?;
    let mut pixel_tracker = PixelLayerTracker::new();

    let (core_tx, mut core_rx) = mpsc::unbounded_channel::<CoreEvent>();
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    let (proxy_focus_tx, proxy_focus_rx) = watch::channel(FocusTarget::default());
    let (proxy_nudge_tx, proxy_nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
    let sync_ctrl = SyncController::from_channels(proxy_focus_tx, proxy_nudge_tx);

    crate::config::adopt_legacy_drafts(graph.my_user_id());

    let mut ui =
        UiState::from_config_with_options(&config, theme_override.as_deref(), no_nerd_fonts);
    if let Ok(sz) = terminal.size() {
        ui.term_width = sz.width;
        ui.term_height = sz.height;
    }
    ui.graphics_caps = graphics_caps;
    ui.kitty_keyboard_supported = guard.keyboard_enhancement_enabled();
    let mut app = AppState::new(
        config.clone(),
        auth.clone(),
        graph.clone(),
        storage.clone(),
        sync_ctrl.clone(),
        ui_tx.clone(),
    );
    app.load_cached_startup(&mut ui);
    draw_frame(&mut terminal, &mut app, &mut ui, &mut pixel_tracker)?;

    spawn_sync_supervisor(SyncSupervisorArgs {
        config,
        auth,
        graph,
        storage,
        core_tx,
        ui_tx,
        proxy_focus_rx,
        proxy_nudge_rx,
    });

    let (term_ev_tx, mut term_ev_rx) = mpsc::unbounded_channel::<CrosstermEvent>();
    let event_reader = EventReader::spawn(move |ev| term_ev_tx.send(ev).is_ok())?;
    let mut pacer = FramePacer::default();
    pacer.mark_rendered(Instant::now());
    let mut dirty = false;
    let mut force_immediate_draw = false;
    let mut next_spinner_at: Option<Instant> = None;
    let mut term_backlog = TermEventBacklog::new();
    let mut last_activity_sent: Option<Instant> = None;
    let mut last_focus_sync: Option<Instant> = None;

    loop {
        if ui.editor_requested {
            ui.editor_requested = false;
            clear_active_pixels(&mut terminal, &mut ui, &mut pixel_tracker);
            let initial_body = match ui.overlays.last() {
                Some(Overlay::MailCompose(c)) => c.body.text().to_string(),
                _ => String::new(),
            };
            let result =
                run_with_suspended_tui(&mut terminal, &mut guard, Some(&event_reader), || {
                    composer::external_edit(&initial_body)
                });
            let _ = guard.set_mouse_capture(ui.hover.capture_enabled);
            dirty = true;
            force_immediate_draw = true;
            match result {
                Ok(edited) => {
                    if let Some(Overlay::MailCompose(ref mut c)) = ui.overlays.last_mut() {
                        c.body.load_text(&edited);
                    }
                    ui.info("Updated email body from external editor");
                }
                Err(err) => ui.error(format!("External editor error: {err}")),
            }
        }

        #[cfg(windows)]
        if ui.cell_px_refresh_pending {
            ui.cell_px_refresh_pending = false;
            refresh_cell_px_paused(Some(&event_reader), &guard, || {
                let _ = img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
            });
            let _ = guard.set_mouse_capture(ui.hover.capture_enabled);
            let mut stdout = io::stdout();
            let _ = stdout.write_all(VT_ENABLE_FOCUS.as_bytes());
            let _ = stdout.flush();
            dirty = true;
            force_immediate_draw = true;
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                let _ = action::dispatch(Action::LoadPreviewImage, &mut app, &mut ui);
            }
        }

        if ui.mouse_capture_sync_needed {
            ui.mouse_capture_sync_needed = false;
            let _ = guard.set_mouse_capture(ui.hover.capture_enabled);
        }

        if let Some(seq) = ui.osc52_pending.take() {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(seq.as_bytes());
            let _ = stdout.flush();
        }

        if dirty {
            let now = Instant::now();
            if force_immediate_draw || pacer.next_render_delay(now).is_none() {
                draw_frame(&mut terminal, &mut app, &mut ui, &mut pixel_tracker)?;
                pacer.mark_rendered(Instant::now());
                dirty = false;
                force_immediate_draw = false;
            }
        }

        let mut should_quit = false;
        let mut need_redraw_before_coalesce = false;
        if term_backlog.is_empty() {
            let now = Instant::now();
            next_spinner_at = if !has_active_spinner(&app, &ui) {
                None
            } else {
                next_spinner_at.or(Some(now + SPINNER_TICK_INTERVAL))
            };
            let wake_deadline = earliest_deadline(
                next_loop_deadline(
                    false,
                    Duration::ZERO,
                    ui.toasts.next_expiry(),
                    ui.leader.map(|l| l.expiry(WHICH_KEY_TIMEOUT)),
                    dirty.then(|| pacer.next_render_deadline(now)).flatten(),
                    next_spinner_at,
                    now,
                ),
                None,
            );

            tokio::select! {
                () = async {
                    match wake_deadline {
                        Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let tick_now = Instant::now();
                    dirty |= ui.toasts.tick(tick_now) || ui.tasks.prune_stale(tick_now) > 0;
                    if ui.leader.is_some_and(|l| l.is_expired(tick_now, WHICH_KEY_TIMEOUT)) {
                        ui.leader = None;
                        dirty = true;
                    }
                    if has_active_spinner(&app, &ui) {
                        if next_spinner_at.is_none_or(|at| tick_now >= at) {
                            ui.spinner_tick = ui.spinner_tick.wrapping_add(1);
                            next_spinner_at = Some(tick_now + SPINNER_TICK_INTERVAL);
                            dirty = true;
                        }
                    } else {
                        next_spinner_at = None;
                    }
                }
                maybe_core = core_rx.recv() => match maybe_core {
                    Some(ev) => {
                        let before = LayoutSnapshot::capture(&app, &ui);
                        app.handle_core_event(&mut ui, ev);
                        dirty = true;
                        need_redraw_before_coalesce |= LayoutSnapshot::capture(&app, &ui) != before;
                    }
                    None => should_quit = true,
                },
                maybe_ui = ui_rx.recv() => if let Some(msg) = maybe_ui {
                    let before = LayoutSnapshot::capture(&app, &ui);
                    app.handle_ui_msg(&mut ui, msg);
                    dirty = true;
                    need_redraw_before_coalesce |= LayoutSnapshot::capture(&app, &ui) != before;
                },
                maybe_ev = term_ev_rx.recv() => match maybe_ev {
                    Some(ev) => {
                        term_backlog.push(ev);
                        while matches!(
                            term_backlog.peek(),
                            Some(CrosstermEvent::Mouse(MouseEvent { kind: MouseEventKind::Moved, .. }))
                        ) {
                            match term_ev_rx.try_recv() {
                                Ok(next_ev) => {
                                    let moved = matches!(
                                        next_ev,
                                        CrosstermEvent::Mouse(MouseEvent { kind: MouseEventKind::Moved, .. })
                                    );
                                    term_backlog.push(next_ev);
                                    if !moved { break; }
                                }
                                Err(mpsc::error::TryRecvError::Disconnected) => { should_quit = true; break; }
                                Err(mpsc::error::TryRecvError::Empty) => break,
                            }
                        }
                    }
                    None => should_quit = true,
                },
            }
        }
        if should_quit {
            break;
        }

        let batch_start = Instant::now();
        let mut drained = 0usize;
        while drained < BATCH_EVENT_CAP
            && batch_start.elapsed() < BATCH_TIME_CAP
            && !ui.editor_requested
            && !need_redraw_before_coalesce
        {
            let mut progressed = false;
            while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
                match core_rx.try_recv() {
                    Ok(ev) => {
                        let before = LayoutSnapshot::capture(&app, &ui);
                        app.handle_core_event(&mut ui, ev);
                        dirty = true;
                        drained += 1;
                        progressed = true;
                        if LayoutSnapshot::capture(&app, &ui) != before {
                            need_redraw_before_coalesce = true;
                            break;
                        }
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        should_quit = true;
                        break;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            if should_quit || need_redraw_before_coalesce {
                break;
            }
            while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
                match ui_rx.try_recv() {
                    Ok(msg) => {
                        let before = LayoutSnapshot::capture(&app, &ui);
                        app.handle_ui_msg(&mut ui, msg);
                        dirty = true;
                        drained += 1;
                        progressed = true;
                        if LayoutSnapshot::capture(&app, &ui) != before {
                            need_redraw_before_coalesce = true;
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if need_redraw_before_coalesce {
                break;
            }
            while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
                match term_ev_rx.try_recv() {
                    Ok(ev) => {
                        let stop = event_invalidates_hitmap(&ev)
                            || matches!(
                                ev,
                                CrosstermEvent::Key(ref k)
                                    if ui.accepts_text_input()
                                        && PasteBurstDetector::is_candidate_key(k)
                            );
                        term_backlog.push(ev);
                        drained += 1;
                        progressed = true;
                        if stop {
                            break;
                        }
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        should_quit = true;
                        break;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            for ev in term_backlog.drain_batch(BATCH_EVENT_CAP - drained, BATCH_TIME_CAP) {
                if ui.editor_requested {
                    term_backlog.push(ev);
                    break;
                }
                let invalidates = event_invalidates_hitmap(&ev);
                let before = LayoutSnapshot::capture(&app, &ui);
                progressed = true;
                if matches!(
                    process_terminal_event_with_burst(
                        ev,
                        &mut term_ev_rx,
                        &mut app,
                        &mut ui,
                        &mut dirty,
                        &mut last_activity_sent,
                        &mut last_focus_sync,
                    )
                    .await,
                    LoopStep::Quit
                ) {
                    should_quit = true;
                    break;
                }
                if invalidates || LayoutSnapshot::capture(&app, &ui) != before {
                    need_redraw_before_coalesce = true;
                    break;
                }
            }
            if should_quit || need_redraw_before_coalesce || !progressed {
                break;
            }
        }
        if need_redraw_before_coalesce {
            force_immediate_draw = true;
        }
        if should_quit {
            break;
        }
    }

    if let Some(Overlay::MailCompose(c)) = ui.overlays.last() {
        app.stash_compose_draft(c)?;
    }
    sync_ctrl.request(SyncCommand::Shutdown);
    event_reader.pause();
    drop(event_reader);
    drop(guard);
    Ok(())
}

#[cfg(test)]
#[path = "tui_tests.rs"]
mod tests;
