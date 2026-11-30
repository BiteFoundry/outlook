//! TUI entry shell: terminal raw mode, mouse capture, keyboard enhancement, event loop, external editor.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, BufWriter, Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use bitefoundry_tui_chrome::{
    coalesce_pushed_event, earliest_deadline, is_actionable_key, is_safe_terminal_area,
    printable_text_char, restore_terminal_best_effort, EventReader, FramePacer, PasteBurstDetector,
    SyncGuard, BATCH_EVENT_CAP, BATCH_TIME_CAP,
};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::crossterm::cursor;
#[cfg(not(windows))]
use ratatui::crossterm::event::EnableBracketedPaste;
use ratatui::crossterm::event::{
    DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture,
    Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers, KeyboardEnhancementFlags, MouseEvent,
    MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::terminal::{
    enable_raw_mode, supports_keyboard_enhancement, EnterAlternateScreen,
};
use ratatui::crossterm::{execute, queue};
use ratatui::layout::Rect;
use ratatui::Terminal;
use tokio::sync::{mpsc, watch};

use crate::auth::AuthManager;
use crate::config::{AppConfig, ImageProtocolPreference, Persona};
use crate::graph::GraphClient;
use crate::img_preview::{self, ActivePixelGraphic, TerminalGraphicsCaps, TerminalImageProtocol};
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{self, FocusTarget, SyncCommand, SyncController};
use crate::ui::{
    self, action,
    action::Action,
    app::{AppState, UiMsg, UiState},
    composer, event,
    overlays::Overlay,
};

static KITTY_USED_GLOBAL: AtomicBool = AtomicBool::new(false);

/// VT DECSET sequences for X10 + button-motion + any-event hover (`?1003h`) + SGR mouse reporting.
/// Uses `bitefoundry_tui_mouse` helpers so hover (`Moved`), drag (`Drag`), and release (`Up`)
/// work consistently across ConPTY / Windows Terminal, macOS, Linux, and xterm.js.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const VT_ENABLE_FOCUS: &str = "\x1b[?1004h";
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const VT_DISABLE_FOCUS: &str = "\x1b[?1004l";

pub(crate) fn write_vt_mouse_enable(w: &mut impl io::Write) -> io::Result<()> {
    bitefoundry_tui_mouse::write_enable_mouse_any(w)
}

pub(crate) fn write_vt_mouse_disable(w: &mut impl io::Write) -> io::Result<()> {
    bitefoundry_tui_mouse::write_disable_mouse(w)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn write_vt_focus_enable(w: &mut impl io::Write) -> io::Result<()> {
    w.write_all(VT_ENABLE_FOCUS.as_bytes())?;
    w.flush()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn write_vt_focus_disable(w: &mut impl io::Write) -> io::Result<()> {
    w.write_all(VT_DISABLE_FOCUS.as_bytes())?;
    w.flush()
}

#[cfg(windows)]
mod win_console {
    use std::ptr::null_mut;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const INVALID_HANDLE_VALUE: isize = -1;
    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;

    const ENABLE_WINDOW_INPUT: u32 = 0x0008;
    const ENABLE_MOUSE_INPUT: u32 = 0x0010;
    const ENABLE_QUICK_EDIT_MODE: u32 = 0x0040;
    pub const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;

    /// Raw-mode + ConPTY mouse capture console input mode (`0x0098`):
    /// enables `ENABLE_WINDOW_INPUT | ENABLE_MOUSE_INPUT | ENABLE_EXTENDED_FLAGS`,
    /// explicitly clearing `ENABLE_QUICK_EDIT_MODE`, `ENABLE_VIRTUAL_TERMINAL_INPUT`,
    /// `ENABLE_LINE_INPUT`, `ENABLE_ECHO_INPUT`, and `ENABLE_PROCESSED_INPUT`.
    pub const TUI_MOUSE_CAPTURE_MODE: u32 =
        ENABLE_WINDOW_INPUT | ENABLE_MOUSE_INPUT | ENABLE_EXTENDED_FLAGS;

    /// Raw-mode console input mode with mouse capture released (`0x00C8`):
    /// restores `ENABLE_QUICK_EDIT_MODE | ENABLE_EXTENDED_FLAGS` for native terminal text
    /// selection while keeping `ENABLE_WINDOW_INPUT` and raw keyboard input active (`Alt+M`).
    pub const TUI_MOUSE_RELEASED_MODE: u32 =
        ENABLE_WINDOW_INPUT | ENABLE_QUICK_EDIT_MODE | ENABLE_EXTENDED_FLAGS;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *mut std::ffi::c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: isize,
        ) -> isize;
        fn CloseHandle(h_object: isize) -> i32;
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn GetConsoleMode(h_console_handle: isize, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: isize, dw_mode: u32) -> i32;
    }

    fn with_conin_handle<T>(f: impl FnOnce(isize) -> Option<T>) -> Option<T> {
        const CONIN_WIDE: [u16; 7] = [
            b'C' as u16,
            b'O' as u16,
            b'N' as u16,
            b'I' as u16,
            b'N' as u16,
            b'$' as u16,
            0,
        ];
        let conin = unsafe {
            CreateFileW(
                CONIN_WIDE.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                0,
            )
        };
        if conin != 0 && conin != INVALID_HANDLE_VALUE {
            let res = f(conin);
            unsafe {
                CloseHandle(conin);
            }
            return res;
        }
        let std_in = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if std_in != 0 && std_in != INVALID_HANDLE_VALUE {
            f(std_in)
        } else {
            None
        }
    }

    pub fn snapshot_console_mode() -> Option<u32> {
        with_conin_handle(|h| {
            let mut mode = 0u32;
            if unsafe { GetConsoleMode(h, &mut mode) } != 0 {
                Some(mode)
            } else {
                None
            }
        })
    }

    pub fn enforce_windows_mouse_capture() {
        let _ = with_conin_handle(|h| {
            unsafe {
                SetConsoleMode(h, TUI_MOUSE_CAPTURE_MODE);
            }
            Some(())
        });
    }

    pub fn release_windows_mouse_capture() {
        let _ = with_conin_handle(|h| {
            unsafe {
                SetConsoleMode(h, TUI_MOUSE_RELEASED_MODE);
            }
            Some(())
        });
    }

    pub fn restore_console_mode(orig_mode: Option<u32>) {
        if let Some(mode) = orig_mode {
            let _ = with_conin_handle(|h| {
                unsafe {
                    SetConsoleMode(h, mode | ENABLE_EXTENDED_FLAGS);
                }
                Some(())
            });
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PixelReconcilePlan {
    erase_and_redraw: bool,
    delete_kitty: bool,
    erase_rects: Vec<Rect>,
    emit_desired: bool,
}

#[derive(Debug, Default)]
struct PixelLayerTracker {
    active: Vec<ActivePixelGraphic>,
    last_term_size: (u16, u16),
}

impl PixelLayerTracker {
    fn plan_transition(
        &self,
        desired: &[ActivePixelGraphic],
        term_size: (u16, u16),
        kitty_used: bool,
    ) -> PixelReconcilePlan {
        let term_resized = self.last_term_size != term_size;
        if self.active == desired && !term_resized {
            return PixelReconcilePlan {
                erase_and_redraw: false,
                delete_kitty: false,
                erase_rects: Vec::new(),
                emit_desired: false,
            };
        }

        let had_active = !self.active.is_empty();
        let delete_kitty = had_active
            && (kitty_used
                || self
                    .active
                    .iter()
                    .any(|g| g.protocol == TerminalImageProtocol::Kitty));
        let erase_rects = self
            .active
            .iter()
            .map(|prev| {
                Rect::new(
                    prev.rect.x,
                    prev.rect.y,
                    prev.rect.width.max(prev.cols),
                    prev.rect.height.max(prev.rows),
                )
            })
            .collect();

        PixelReconcilePlan {
            erase_and_redraw: had_active,
            delete_kitty,
            erase_rects,
            emit_desired: !desired.is_empty(),
        }
    }

    fn commit(&mut self, desired: Vec<ActivePixelGraphic>, term_size: (u16, u16)) {
        self.active = desired;
        self.last_term_size = term_size;
    }

    fn clear(&mut self) {
        self.active.clear();
    }
}

/// Overlay Z-order guard: blocks inline pixel graphics whenever any modal overlay is active,
/// allows `ImagePreview` modal graphics only when `ImagePreview` is topmost,
/// allows `HtmlPreview` inline graphics (`html:...`) only when `HtmlPreview` is topmost,
/// and blocks everything when another modal (e.g., `ConfirmDialog`) sits on top.
fn pixel_graphics_allowed_for_overlays(overlays: &[Overlay], cache_key: &str) -> bool {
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

fn parse_pixel_key(key: &str) -> (&str, Option<(u16, u16, u16, u16)>) {
    if let Some((base, crop_str)) = key.rsplit_once("#crop:") {
        let mut parts = crop_str.split(',');
        if let (Some(sx), Some(sy), Some(vw), Some(vh), None) = (
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next(),
        ) {
            return (base, Some((sx, sy, vw, vh)));
        }
    }
    (key, None)
}

struct TerminalGuard {
    keyboard_enhanced: bool,
    kitty_used: bool,
    pixel_tracker: PixelLayerTracker,
    #[cfg(windows)]
    orig_conin_mode: Option<u32>,
}

type TuiTerminal = Terminal<CrosstermBackend<BufWriter<Stdout>>>;

impl TerminalGuard {
    fn enter(
        image_protocol: ImageProtocolPreference,
    ) -> Result<(Self, TuiTerminal, TerminalGraphicsCaps)> {
        #[cfg(windows)]
        let orig_conin_mode = win_console::snapshot_console_mode();

        enable_raw_mode()?;
        // Probe graphics & cell pixel dimensions while raw mode is active, BEFORE entering
        // alternate screen / mouse capture so Windows VT probe never clobbers ConPTY mouse mode.
        let graphics_caps = img_preview::probe_terminal_graphics_caps(image_protocol);

        let mut stdout = io::stdout();
        #[cfg(not(windows))]
        {
            execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste,
                EnableFocusChange
            )?;
            let _ = write_vt_mouse_enable(&mut stdout);
        }
        #[cfg(windows)]
        {
            execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableFocusChange
            )?;
            write_vt_mouse_enable(&mut stdout)?;
            let _ = write_vt_focus_enable(&mut stdout);
        }

        let keyboard_enhanced = if supports_keyboard_enhancement().unwrap_or(false) {
            execute!(
                stdout,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            )
            .is_ok()
        } else {
            false
        };

        #[cfg(windows)]
        {
            win_console::enforce_windows_mouse_capture();
            let _ = write_vt_mouse_enable(&mut stdout);
            let _ = write_vt_focus_enable(&mut stdout);
        }

        let backend = CrosstermBackend::new(BufWriter::with_capacity(64 * 1024, stdout));
        let mut terminal = Terminal::new(backend)?;
        terminal.hide_cursor()?;
        terminal.clear()?;

        Ok((
            Self {
                keyboard_enhanced,
                kitty_used: false,
                pixel_tracker: PixelLayerTracker::default(),
                #[cfg(windows)]
                orig_conin_mode,
            },
            terminal,
            graphics_caps,
        ))
    }

    fn restore(&self) {
        let mut stdout = io::stdout();
        if self.kitty_used || KITTY_USED_GLOBAL.load(Ordering::Relaxed) {
            let _ = stdout.write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
            let _ = stdout.write_all(img_preview::kitty_delete_all_sequence().as_bytes());
            let _ = stdout.flush();
        }
        if self.keyboard_enhanced {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        #[cfg(windows)]
        let _ = write_vt_focus_disable(&mut stdout);
        let _ = execute!(stdout, DisableFocusChange);
        restore_terminal_best_effort();
        #[cfg(windows)]
        win_console::restore_console_mode(self.orig_conin_mode);
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn install_panic_hook(keyboard_enhanced: bool, orig_conin_mode: Option<u32>) {
    #[cfg(not(windows))]
    let _ = orig_conin_mode;
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut stdout = io::stdout();
        if KITTY_USED_GLOBAL.load(Ordering::Relaxed) {
            let _ = stdout.write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
            let _ = stdout.write_all(img_preview::kitty_delete_all_sequence().as_bytes());
            let _ = stdout.flush();
        }
        if keyboard_enhanced {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        #[cfg(windows)]
        let _ = write_vt_focus_disable(&mut stdout);
        let _ = execute!(stdout, DisableFocusChange);
        restore_terminal_best_effort();
        #[cfg(windows)]
        win_console::restore_console_mode(orig_conin_mode);
        prev(info);
    }));
}

const ACTIVITY_THROTTLE: Duration = Duration::from_secs(5);
const FOCUS_SYNC_DEBOUNCE: Duration = Duration::from_secs(2);
const PASTE_BURST_POLL: Duration = Duration::from_millis(2);
const MAX_PASTE_BURST_EVENTS: usize = 4096;
const SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(120);

fn has_active_spinner(app: &AppState, ui: &UiState) -> bool {
    ui.poll_retrying || app.syncing || ui.tasks.first_running().is_some()
}

fn next_ui_deadline(app: &AppState, ui: &UiState, now: Instant) -> Option<Instant> {
    let spinner = has_active_spinner(app, ui).then(|| now + SPINNER_TICK_INTERVAL);
    earliest_deadline(spinner, ui.toasts.next_expiry())
}

/// Returns `true` when `key` is a candidate for Windows ConPTY paste-burst coalescing.
///
/// Accepts plain `Enter` and any printable character via [`printable_text_char`] (including
/// Windows European AltGr symbols like `@`, `€`, `{`, `}`, `[`, `]`, `\\` and key repeats).
fn is_paste_burst_candidate(key: &KeyEvent) -> bool {
    if !is_actionable_key(*key) {
        return false;
    }
    match key.code {
        KeyCode::Enter => key.modifiers == KeyModifiers::NONE,
        KeyCode::Char(_) => printable_text_char(*key).is_some(),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutSnapshot {
    overlays_len: usize,
    top_overlay: Option<ui::overlays::OverlayKind>,
    active_nav_tab: usize,
    show_nav_rail: bool,
    medium_reader_fullscreen: bool,
    narrow_pane: ui::app::NarrowPane,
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
    matches!(
        ev,
        CrosstermEvent::Resize(_, _)
            | CrosstermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(_)
                    | MouseEventKind::Up(_)
                    | MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown,
                ..
            })
    )
}

enum LoopStep {
    Continue,
    Quit,
}

fn apply_mouse_capture_mode(enabled: bool) {
    let mut stdout = io::stdout();
    if enabled {
        let _ = execute!(stdout, EnableMouseCapture);
        #[cfg(windows)]
        win_console::enforce_windows_mouse_capture();
        let _ = write_vt_mouse_enable(&mut stdout);
    } else {
        let _ = write_vt_mouse_disable(&mut stdout);
        let _ = execute!(stdout, DisableMouseCapture);
        #[cfg(windows)]
        win_console::release_windows_mouse_capture();
    }
}

async fn process_terminal_event_with_burst(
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
    if !ui.accepts_text_input() || !is_paste_burst_candidate(&first_key) {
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
    let mut trailing_event: Option<CrosstermEvent> = None;
    let mut stream_ended = false;

    while detector.len() < MAX_PASTE_BURST_EVENTS {
        let has_enter = detector.has_enter();
        let next_ev = match events.try_recv() {
            Ok(ev) => Some(ev),
            Err(mpsc::error::TryRecvError::Disconnected) => {
                stream_ended = true;
                break;
            }
            Err(mpsc::error::TryRecvError::Empty) => {
                if !has_enter {
                    break;
                }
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
            Some(CrosstermEvent::Key(k)) if !is_actionable_key(k) => {
                continue;
            }
            Some(CrosstermEvent::Key(k)) if is_paste_burst_candidate(&k) => {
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
                        last_focus_sync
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

fn notify_activity_throttled(app: &AppState, last_activity_sent: &mut Option<Instant>) {
    if last_activity_sent.is_none_or(|t| t.elapsed() >= ACTIVITY_THROTTLE) {
        app.sync_ctrl.request(SyncCommand::NotifyUserActivity);
        *last_activity_sent = Some(Instant::now());
    }
}

/// Forces Ratatui 0.30's diff engine to repaint every non-continuation cell inside `rects`
/// without calling `terminal.clear()` (preventing full-screen flicker after pixel graphic erase).
fn mark_rects_always_update(buf: &mut Buffer, rects: &[Rect]) {
    for rect in rects {
        let clipped = rect.intersection(buf.area);
        for y in clipped.top()..clipped.bottom() {
            for x in clipped.left()..clipped.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    if cell.diff_option != CellDiffOption::Skip {
                        cell.set_diff_option(CellDiffOption::AlwaysUpdate);
                    }
                }
            }
        }
    }
}

fn draw_frame(
    terminal: &mut Terminal<CrosstermBackend<BufWriter<Stdout>>>,
    app: &mut AppState,
    ui: &mut UiState,
    guard: &mut TerminalGuard,
) -> Result<()> {
    let size = terminal.size()?;
    if !is_safe_terminal_area(Rect::new(0, 0, size.width, size.height)) {
        return Ok(());
    }

    let sync_guard = SyncGuard::begin()?;

    let mut cursor_pos = None;
    let mut cursor_set_in_draw = false;
    let had_active_pixels = !guard.pixel_tracker.active.is_empty();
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
    let mut desired: Vec<ActivePixelGraphic> = Vec::new();
    let mut desired_payloads: Vec<Option<String>> = Vec::new();

    for pg in ui.pending_pixel_graphics.clone() {
        if !pixel_graphics_allowed_for_overlays(&ui.overlays, &pg.cache_key) {
            continue;
        }
        // Never allow any pixel graphic to touch the bottom-most status row.
        let safe_max_h = ui.term_height.saturating_sub(1).saturating_sub(pg.rect.y);
        let safe_max_w = ui.term_width.saturating_sub(pg.rect.x);
        if let Some(payload) = pg.payload {
            let draw_cols = pg.rect.width;
            let draw_rows = pg.rect.height;
            if draw_cols > 0 && draw_rows > 0 && draw_cols <= safe_max_w && draw_rows <= safe_max_h
            {
                let placement_rect = Rect::new(pg.rect.x, pg.rect.y, draw_cols, draw_rows);
                desired.push(ActivePixelGraphic {
                    cache_key: pg.cache_key,
                    rect: placement_rect,
                    protocol: pg.protocol,
                    cols: draw_cols,
                    rows: draw_rows,
                    payload_len: payload.len(),
                });
                desired_payloads.push(Some(payload));
            }
        } else {
            // Defer expensive `viewport_pixel_payload` encoding until after `plan_transition`
            // confirms pixels must actually be emitted on this frame.
            let (base_key, crop) = parse_pixel_key(&pg.cache_key);
            if let Some(rendered) = app.image_cache.get(base_key) {
                if let Some(payload_len) = rendered.pixel_payload.as_deref().map(str::len) {
                    let dims = match crop {
                        Some((sx, sy, vw, vh)) => {
                            rendered.viewport_cell_dims(sx, sy, vw, vh).or_else(|| {
                                (rendered.cols <= vw && rendered.rows <= vh)
                                    .then_some((rendered.cols, rendered.rows))
                            })
                        }
                        None => Some((rendered.cols, rendered.rows)),
                    };
                    if let Some((draw_cols, draw_rows)) = dims {
                        if draw_cols > 0
                            && draw_rows > 0
                            && draw_cols <= safe_max_w
                            && draw_rows <= safe_max_h
                        {
                            let placement_rect =
                                Rect::new(pg.rect.x, pg.rect.y, draw_cols, draw_rows);
                            desired.push(ActivePixelGraphic {
                                cache_key: pg.cache_key,
                                rect: placement_rect,
                                protocol: pg.protocol,
                                cols: draw_cols,
                                rows: draw_rows,
                                payload_len,
                            });
                            desired_payloads.push(None);
                        }
                    }
                }
            }
        }
    }

    fn resolve_pixel_payload<'a>(
        graphic: &ActivePixelGraphic,
        prebuilt: Option<String>,
        app: &'a AppState,
    ) -> Option<Cow<'a, str>> {
        if let Some(p) = prebuilt {
            return Some(Cow::Owned(p));
        }
        let (base_key, crop) = parse_pixel_key(&graphic.cache_key);
        app.image_cache.get(base_key).and_then(|rendered| {
            if let Some((sx, sy, vw, vh)) = crop {
                rendered
                    .viewport_pixel_payload(sx, sy, vw, vh)
                    .map(|(p, _, _)| Cow::Owned(p))
                    .or_else(|| {
                        if rendered.cols <= vw && rendered.rows <= vh {
                            rendered.pixel_payload.as_deref().map(Cow::Borrowed)
                        } else {
                            None
                        }
                    })
            } else {
                rendered.pixel_payload.as_deref().map(Cow::Borrowed)
            }
        })
    }

    // Fast-path: avoid full `terminal.clear()` flicker when only the `#crop:...` viewport
    // changed on the exact same rect, base image, and terminal size for Sixel.
    let sixel_crop_only_update = guard.pixel_tracker.last_term_size == term_size
        && guard.pixel_tracker.active.len() == 1
        && desired.len() == 1
        && guard.pixel_tracker.active[0].protocol == TerminalImageProtocol::Sixel
        && desired[0].protocol == TerminalImageProtocol::Sixel
        && guard.pixel_tracker.active[0].rect == desired[0].rect
        && guard.pixel_tracker.active[0].cache_key != desired[0].cache_key
        && parse_pixel_key(&guard.pixel_tracker.active[0].cache_key).0
            == parse_pixel_key(&desired[0].cache_key).0;

    let mut pixels_touched = false;
    if sixel_crop_only_update {
        let prebuilt = desired_payloads.into_iter().next().flatten();
        if let Some(payload) = resolve_pixel_payload(&desired[0], prebuilt, app) {
            let graphic = &desired[0];
            queue!(
                terminal.backend_mut(),
                cursor::MoveTo(graphic.rect.x, graphic.rect.y)
            )?;
            terminal.backend_mut().write_all(payload.as_bytes())?;
            terminal.backend_mut().flush()?;
            ui.active_pixel_graphics =
                vec![(graphic.cache_key.clone(), graphic.rect, graphic.protocol)];
            guard.pixel_tracker.commit(desired, term_size);
            pixels_touched = true;
        }
    } else {
        let plan = guard
            .pixel_tracker
            .plan_transition(&desired, term_size, guard.kitty_used);

        if plan.erase_and_redraw {
            pixels_touched = true;
            if plan.delete_kitty {
                terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_preview_sequence().as_bytes())?;
                terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_all_sequence().as_bytes())?;
            }
            for rect in &plan.erase_rects {
                let erase = img_preview::erase_pixel_rect_sequence(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    ui.term_width,
                    ui.term_height,
                );
                if !erase.is_empty() {
                    terminal.backend_mut().write_all(erase.as_bytes())?;
                }
            }
            terminal.backend_mut().flush()?;
            ui.active_pixel_graphics.clear();
            let redraw_size = terminal.size()?;
            if is_safe_terminal_area(Rect::new(0, 0, redraw_size.width, redraw_size.height)) {
                if let Some(mut saved_buf) = rendered_buf_for_pixel_erase {
                    mark_rects_always_update(&mut saved_buf, &plan.erase_rects);
                    terminal.draw(|frame| {
                        let dst = frame.buffer_mut();
                        if dst.area == saved_buf.area {
                            *dst = saved_buf;
                        } else {
                            cursor_pos = ui::draw(frame, app, ui);
                            mark_rects_always_update(frame.buffer_mut(), &plan.erase_rects);
                        }
                    })?;
                }
            }
        }

        if plan.emit_desired {
            pixels_touched = true;
            let any_kitty = desired
                .iter()
                .any(|g| g.protocol == TerminalImageProtocol::Kitty);
            if any_kitty {
                terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_preview_sequence().as_bytes())?;
                terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_all_sequence().as_bytes())?;
                guard.kitty_used = true;
                KITTY_USED_GLOBAL.store(true, Ordering::Relaxed);
            }
            let mut committed: Vec<ActivePixelGraphic> = Vec::with_capacity(desired.len());
            for (idx, (graphic, prebuilt)) in desired.into_iter().zip(desired_payloads).enumerate()
            {
                let Some(payload) = resolve_pixel_payload(&graphic, prebuilt, app) else {
                    continue;
                };
                let emitted: Cow<'_, str> =
                    if graphic.protocol == TerminalImageProtocol::Kitty && idx > 0 {
                        let from = format!(",i={},", img_preview::KITTY_PREVIEW_IMAGE_ID);
                        let to = format!(
                            ",i={},",
                            img_preview::KITTY_PREVIEW_IMAGE_ID.saturating_add(idx as u32)
                        );
                        Cow::Owned(payload.replacen(&from, &to, 1))
                    } else {
                        payload
                    };
                queue!(
                    terminal.backend_mut(),
                    cursor::MoveTo(graphic.rect.x, graphic.rect.y)
                )?;
                terminal.backend_mut().write_all(emitted.as_bytes())?;
                committed.push(graphic);
            }
            terminal.backend_mut().flush()?;
            ui.active_pixel_graphics = committed
                .iter()
                .map(|g| (g.cache_key.clone(), g.rect, g.protocol))
                .collect();
            guard.pixel_tracker.commit(committed, term_size);
        } else {
            if plan.delete_kitty {
                guard.kitty_used = false;
                ui.active_pixel_graphics.clear();
            } else if desired.is_empty() {
                ui.active_pixel_graphics.clear();
            }
            guard.pixel_tracker.commit(desired, term_size);
        }
    }

    if pixels_touched || !cursor_set_in_draw {
        if let Some((cx, cy)) = cursor_pos {
            let _ = terminal.show_cursor();
            let _ = terminal.set_cursor_position((cx, cy));
        } else {
            let _ = terminal.hide_cursor();
        }
    }

    terminal.backend_mut().flush()?;
    sync_guard.finish()?;
    Ok(())
}

fn handle_terminal_event(
    ev: CrosstermEvent,
    app: &mut AppState,
    ui: &mut UiState,
    dirty: &mut bool,
    last_activity_sent: &mut Option<Instant>,
    last_focus_sync: &mut Option<Instant>,
) -> LoopStep {
    match ev {
        CrosstermEvent::Key(key) => {
            let act = event::key_to_action_for_tab(
                key,
                ui.focus(),
                ui.active_nav_tab,
                &ui.keymap,
                ui.accepts_text_input(),
            )
            .or_else(|| {
                (is_actionable_key(key) && key.code == KeyCode::BackTab)
                    .then_some(Action::PrevFocus)
            });
            if let Some(act) = act {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                if action::dispatch(act, app, ui) {
                    return LoopStep::Quit;
                }
            }
        }
        CrosstermEvent::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                if action::dispatch(
                    Action::MouseScroll {
                        delta: -3,
                        column: mouse.column,
                        row: mouse.row,
                    },
                    app,
                    ui,
                ) {
                    return LoopStep::Quit;
                }
            }
            MouseEventKind::ScrollDown => {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                if action::dispatch(
                    Action::MouseScroll {
                        delta: 3,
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
                let active_gesture = ui.divider_drag.is_dragging()
                    || ui.scrollbar_drag.is_dragging()
                    || ui.drag_selection.is_pending()
                    || ui.drag_selection.is_active();
                if active_gesture {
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
                let _ = img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
                if matches!(
                    ui.overlays.last(),
                    Some(ui::overlays::Overlay::ImagePreview(_))
                ) {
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

struct SyncSupervisorArgs {
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    core_tx: mpsc::UnboundedSender<CoreEvent>,
    ui_tx: mpsc::UnboundedSender<UiMsg>,
    proxy_focus_rx: watch::Receiver<FocusTarget>,
    proxy_nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
}

fn spawn_sync_supervisor(args: SyncSupervisorArgs) {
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
                    ev = conn.events_rx.recv() => {
                        match ev {
                            Some(core_ev) => {
                                if core_tx.send(core_ev).is_err() {
                                    return;
                                }
                            }
                            None => {
                                fell_back_from_daemon = true;
                                break;
                            }
                        }
                    }
                    cmd = proxy_nudge_rx.recv() => {
                        match cmd {
                            None | Some(SyncCommand::Shutdown) => return,
                            Some(cmd) => conn.sync_ctrl.request(cmd),
                        }
                    }
                    changed = proxy_focus_rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let focus = proxy_focus_rx.borrow_and_update().clone();
                        conn.sync_ctrl.set_focus(focus);
                    }
                }
            }
        }

        if core_tx.is_closed() {
            return;
        }

        let local_ctrl = sync::spawn_sync_engine(config, graph, storage, core_tx);
        if fell_back_from_daemon {
            let _ = ui_tx.send(UiMsg::DaemonDetached);
        } else {
            let _ = ui_tx.send(UiMsg::StartLocalBootstrap);
        }

        let current_focus = proxy_focus_rx.borrow_and_update().clone();
        if current_focus != FocusTarget::default() {
            local_ctrl.set_focus(current_focus);
        }

        loop {
            tokio::select! {
                cmd = proxy_nudge_rx.recv() => {
                    match cmd {
                        None | Some(SyncCommand::Shutdown) => {
                            local_ctrl.request(SyncCommand::Shutdown);
                            break;
                        }
                        Some(cmd) => local_ctrl.request(cmd),
                    }
                }
                changed = proxy_focus_rx.changed() => {
                    if changed.is_err() {
                        local_ctrl.request(SyncCommand::Shutdown);
                        break;
                    }
                    let focus = proxy_focus_rx.borrow_and_update().clone();
                    local_ctrl.set_focus(focus);
                }
            }
        }
    });
}

pub async fn run(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
) -> Result<()> {
    run_with_persona_and_theme(config, Persona::detect(), auth, graph, storage, None).await
}

pub async fn run_with_theme(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    theme_override: Option<String>,
) -> Result<()> {
    run_with_persona_and_theme(
        config,
        Persona::detect(),
        auth,
        graph,
        storage,
        theme_override,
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
) -> Result<()> {
    // Enter raw mode, probe graphics caps BEFORE alternate screen / mouse capture,
    // and enforce Windows CONIN$ mouse capture.
    let (mut guard, mut terminal, graphics_caps) = TerminalGuard::enter(config.image_protocol)?;
    #[cfg(windows)]
    let orig_conin_mode = guard.orig_conin_mode;
    #[cfg(not(windows))]
    let orig_conin_mode = None;
    install_panic_hook(guard.keyboard_enhanced, orig_conin_mode);

    let (core_tx, mut core_rx) = mpsc::unbounded_channel::<CoreEvent>();
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();

    let (proxy_focus_tx, proxy_focus_rx) = watch::channel(FocusTarget::default());
    let (proxy_nudge_tx, proxy_nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
    let sync_ctrl = SyncController::from_channels(proxy_focus_tx, proxy_nudge_tx);

    // Drafts written before per-account draft files existed go to the first account that opens the TUI.
    crate::config::adopt_legacy_drafts(graph.my_user_id());

    let mut ui = UiState::from_config_with_theme(&config, theme_override.as_deref());
    if let Ok(sz) = terminal.size() {
        ui.term_width = sz.width;
        ui.term_height = sz.height;
    }
    ui.graphics_caps = graphics_caps;
    ui.kitty_keyboard_supported = guard.keyboard_enhanced;
    let mut app = AppState::new(
        config.clone(),
        auth.clone(),
        graph.clone(),
        storage.clone(),
        sync_ctrl.clone(),
        ui_tx.clone(),
    );
    app.load_cached_startup(&mut ui);
    draw_frame(&mut terminal, &mut app, &mut ui, &mut guard)?;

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
    let mut term_backlog: VecDeque<CrosstermEvent> = VecDeque::new();
    let mut last_activity_sent: Option<Instant> = None;
    let mut last_focus_sync: Option<Instant> = None;

    loop {
        if ui.editor_requested {
            ui.editor_requested = false;
            event_reader.pause();
            if guard.kitty_used
                || ui
                    .active_pixel_graphics
                    .iter()
                    .any(|(_, _, p)| *p == TerminalImageProtocol::Kitty)
            {
                let _ = terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
                let _ = terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_all_sequence().as_bytes());
                let _ = terminal.backend_mut().flush();
            }
            for prev in &guard.pixel_tracker.active {
                let erase = img_preview::erase_pixel_rect_sequence(
                    prev.rect.x,
                    prev.rect.y,
                    prev.rect.width.max(prev.cols),
                    prev.rect.height.max(prev.rows),
                    ui.term_width,
                    ui.term_height,
                );
                if !erase.is_empty() {
                    let _ = terminal.backend_mut().write_all(erase.as_bytes());
                }
            }
            let _ = terminal.backend_mut().flush();
            guard.pixel_tracker.clear();
            ui.active_pixel_graphics.clear();
            guard.restore();
            let initial_body = match ui.overlays.last() {
                Some(Overlay::MailCompose(c)) => c.body.text().to_string(),
                _ => String::new(),
            };
            let result = composer::external_edit(&initial_body);
            let mut stdout = io::stdout();
            enable_raw_mode()?;
            #[cfg(not(windows))]
            execute!(
                stdout,
                EnterAlternateScreen,
                EnableBracketedPaste,
                EnableFocusChange
            )?;
            #[cfg(windows)]
            {
                execute!(stdout, EnterAlternateScreen, EnableFocusChange)?;
                let _ = write_vt_focus_enable(&mut stdout);
            }
            if guard.keyboard_enhanced {
                let _ = execute!(
                    stdout,
                    PushKeyboardEnhancementFlags(
                        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                    )
                );
            }
            apply_mouse_capture_mode(ui.hover.capture_enabled);
            #[cfg(windows)]
            {
                let _ = write_vt_focus_enable(&mut stdout);
            }
            terminal.clear()?;
            event_reader.resume();
            dirty = true;
            force_immediate_draw = true;

            match result {
                Ok(edited) => {
                    if let Some(ui::overlays::Overlay::MailCompose(ref mut c)) =
                        ui.overlays.last_mut()
                    {
                        c.body.load_text(&edited);
                    }
                    ui.info("Updated email body from external editor");
                }
                Err(err) => {
                    ui.error(format!("External editor error: {err}"));
                }
            }
        }

        #[cfg(windows)]
        if ui.cell_px_refresh_pending {
            ui.cell_px_refresh_pending = false;
            event_reader.pause();
            let _ = img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
            apply_mouse_capture_mode(ui.hover.capture_enabled);
            let mut stdout = io::stdout();
            let _ = write_vt_focus_enable(&mut stdout);
            event_reader.resume();
            dirty = true;
            force_immediate_draw = true;
            if matches!(
                ui.overlays.last(),
                Some(ui::overlays::Overlay::ImagePreview(_))
            ) {
                let _ = action::dispatch(Action::LoadPreviewImage, &mut app, &mut ui);
            }
        }

        if ui.mouse_capture_sync_needed {
            ui.mouse_capture_sync_needed = false;
            apply_mouse_capture_mode(ui.hover.capture_enabled);
        }

        if let Some(seq) = ui.osc52_pending.take() {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(seq.as_bytes());
            let _ = stdout.flush();
        }

        if dirty {
            let now = Instant::now();
            if force_immediate_draw || pacer.next_render_delay(now).is_none() {
                draw_frame(&mut terminal, &mut app, &mut ui, &mut guard)?;
                pacer.mark_rendered(Instant::now());
                dirty = false;
                force_immediate_draw = false;
            }
        }

        let mut should_quit = false;
        let mut need_redraw_before_coalesce = false;
        if term_backlog.is_empty() {
            let now = Instant::now();
            if !has_active_spinner(&app, &ui) {
                next_spinner_at = None;
            } else if next_spinner_at.is_none() {
                next_spinner_at = Some(now + SPINNER_TICK_INTERVAL);
            }
            let ui_deadline = if let Some(sp_at) = next_spinner_at {
                earliest_deadline(Some(sp_at), ui.toasts.next_expiry())
            } else {
                next_ui_deadline(&app, &ui, now)
            };
            let render_deadline = if dirty {
                pacer.next_render_deadline(now)
            } else {
                None
            };
            let wake_deadline = earliest_deadline(ui_deadline, render_deadline);

            tokio::select! {
                () = async {
                    match wake_deadline {
                        Some(deadline) => {
                            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let tick_now = Instant::now();
                    let before = ui.toasts.len();
                    ui.toasts.tick(tick_now);
                    if ui.toasts.len() != before {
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
                maybe_core = core_rx.recv() => {
                    match maybe_core {
                        Some(ev) => {
                            let before = LayoutSnapshot::capture(&app, &ui);
                            app.handle_core_event(&mut ui, ev);
                            dirty = true;
                            if LayoutSnapshot::capture(&app, &ui) != before {
                                need_redraw_before_coalesce = true;
                            }
                        }
                        None => should_quit = true,
                    }
                }
                maybe_ui = ui_rx.recv() => {
                    if let Some(msg) = maybe_ui {
                        let before = LayoutSnapshot::capture(&app, &ui);
                        app.handle_ui_msg(&mut ui, msg);
                        dirty = true;
                        if LayoutSnapshot::capture(&app, &ui) != before {
                            need_redraw_before_coalesce = true;
                        }
                    }
                }
                maybe_ev = term_ev_rx.recv() => {
                    match maybe_ev {
                        Some(ev) => {
                            let mut coalesced = Vec::with_capacity(1);
                            coalesce_pushed_event(&mut coalesced, ev);
                            while matches!(
                                coalesced.last(),
                                Some(CrosstermEvent::Mouse(MouseEvent {
                                    kind: MouseEventKind::Moved,
                                    ..
                                }))
                            ) {
                                match term_ev_rx.try_recv() {
                                    Ok(next_ev) => {
                                        let is_moved = matches!(
                                            next_ev,
                                            CrosstermEvent::Mouse(MouseEvent {
                                                kind: MouseEventKind::Moved,
                                                ..
                                            })
                                        );
                                        coalesce_pushed_event(&mut coalesced, next_ev);
                                        if !is_moved {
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
                            term_backlog.extend(coalesced);
                        }
                        None => should_quit = true,
                    }
                }
            }
        }
        if should_quit {
            break;
        }

        if let Some(ev) = term_backlog.pop_front() {
            let invalidates = event_invalidates_hitmap(&ev);
            let before = LayoutSnapshot::capture(&app, &ui);
            if matches!(
                process_terminal_event_with_burst(
                    ev,
                    &mut term_ev_rx,
                    &mut app,
                    &mut ui,
                    &mut dirty,
                    &mut last_activity_sent,
                    &mut last_focus_sync
                )
                .await,
                LoopStep::Quit
            ) {
                should_quit = true;
            }
            if invalidates || LayoutSnapshot::capture(&app, &ui) != before {
                need_redraw_before_coalesce = true;
            }
        }
        if should_quit {
            break;
        }

        // Dual-bounded event draining (BATCH_EVENT_CAP = 4096, BATCH_TIME_CAP = 16ms) with
        // hover-storm coalescing, stopping immediately after clicks, wheel scrolls, resizes,
        // or any layout/overlay/tab change so subsequent clicks hit-test a fresh hitmap.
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
            if term_backlog.is_empty() {
                let mut coalesced: Vec<CrosstermEvent> = Vec::new();
                while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
                    match term_ev_rx.try_recv() {
                        Ok(ev) => {
                            let is_paste_key = matches!(
                                ev,
                                CrosstermEvent::Key(ref k)
                                    if ui.accepts_text_input() && is_paste_burst_candidate(k)
                            );
                            let stops_pull = event_invalidates_hitmap(&ev) || is_paste_key;
                            coalesce_pushed_event(&mut coalesced, ev);
                            drained += 1;
                            progressed = true;
                            if stops_pull {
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
                term_backlog.extend(coalesced);
            }
            while let Some(ev) = term_backlog.pop_front() {
                if ui.editor_requested {
                    term_backlog.push_front(ev);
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
                        &mut last_focus_sync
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
                if batch_start.elapsed() >= BATCH_TIME_CAP {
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

    if let Some(ui::overlays::Overlay::MailCompose(c)) = ui.overlays.last() {
        app.stash_compose_draft(c)?;
    }
    sync_ctrl.request(SyncCommand::Shutdown);
    event_reader.pause();
    drop(event_reader);
    drop(guard);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn make_tui_test_app() -> (AppState, UiState) {
        let cfg = AppConfig::default();
        let auth = AuthManager::new(cfg.clone()).unwrap();
        let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
        let (nudge_tx, _nudge_rx) = mpsc::unbounded_channel();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
        let (ui_tx, _) = mpsc::unbounded_channel();
        let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        let ui = UiState::from_config(&cfg);
        (app, ui)
    }

    #[test]
    fn paste_burst_detector_coalesces_multiline_burst() {
        let mut d = PasteBurstDetector::default();
        for ch in ['h', 'i'] {
            let k = press(KeyCode::Char(ch), KeyModifiers::NONE);
            assert!(is_paste_burst_candidate(&k));
            d.push(k);
        }
        let altgr_at = press(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert!(is_paste_burst_candidate(&altgr_at));
        d.push(altgr_at);
        d.push(press(KeyCode::Enter, KeyModifiers::NONE));
        d.push(press(KeyCode::Char('b'), KeyModifiers::SHIFT));
        assert_eq!(d.into_paste_or_keys(), Ok("hi@\nb".to_string()));
    }

    #[test]
    fn paste_burst_detector_preserves_single_enter_and_plain_typing() {
        let mut single_enter = PasteBurstDetector::default();
        single_enter.push(press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(single_enter.into_paste_or_keys().is_err());

        let mut plain_typing = PasteBurstDetector::default();
        plain_typing.push(press(KeyCode::Char('a'), KeyModifiers::NONE));
        plain_typing.push(press(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(plain_typing.into_paste_or_keys().is_err());

        let mut only_enters = PasteBurstDetector::default();
        only_enters.push(press(KeyCode::Enter, KeyModifiers::NONE));
        only_enters.push(press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(only_enters.into_paste_or_keys().is_err());

        assert!(!is_paste_burst_candidate(&press(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_paste_burst_candidate(&press(
            KeyCode::Enter,
            KeyModifiers::ALT
        )));
    }

    #[test]
    fn test_parse_pixel_key_extracts_base_and_crop() {
        assert_eq!(
            parse_pixel_key("msg-1:att-1:92x100:sixel#crop:2,10,80,25"),
            ("msg-1:att-1:92x100:sixel", Some((2, 10, 80, 25)))
        );
        assert_eq!(
            parse_pixel_key("msg-1:att-1:92x100:sixel"),
            ("msg-1:att-1:92x100:sixel", None)
        );
        assert_eq!(
            parse_pixel_key("msg-1:att-1:92x100:sixel#crop:bad"),
            ("msg-1:att-1:92x100:sixel#crop:bad", None)
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_windows_mouse_capture_mode_bits() {
        // 0x0098 = ENABLE_WINDOW_INPUT (0x0008) | ENABLE_MOUSE_INPUT (0x0010) | ENABLE_EXTENDED_FLAGS (0x0080)
        assert_eq!(win_console::TUI_MOUSE_CAPTURE_MODE, 0x0098);
        assert_eq!(win_console::TUI_MOUSE_CAPTURE_MODE & 0x0040, 0); // QuickEdit cleared
        assert_eq!(win_console::TUI_MOUSE_CAPTURE_MODE & 0x0200, 0); // VTInput cleared

        // 0x00C8 = ENABLE_WINDOW_INPUT (0x0008) | ENABLE_QUICK_EDIT_MODE (0x0040) | ENABLE_EXTENDED_FLAGS (0x0080)
        assert_eq!(win_console::TUI_MOUSE_RELEASED_MODE, 0x00C8);
        assert_ne!(win_console::TUI_MOUSE_RELEASED_MODE & 0x0040, 0); // QuickEdit restored
        assert_eq!(win_console::TUI_MOUSE_RELEASED_MODE & 0x0010, 0); // MouseInput cleared
    }

    #[test]
    fn test_vt_mouse_enable_and_disable_ansi_sequences() {
        let mut enable_buf = Vec::new();
        write_vt_mouse_enable(&mut enable_buf).unwrap();
        let enable_str = String::from_utf8(enable_buf).unwrap();
        assert_eq!(enable_str, bitefoundry_tui_mouse::VT_ENABLE_MOUSE_ANY);
        assert!(enable_str.contains("\x1b[?1003h"));

        let mut disable_buf = Vec::new();
        write_vt_mouse_disable(&mut disable_buf).unwrap();
        let disable_str = String::from_utf8(disable_buf).unwrap();
        assert_eq!(disable_str, bitefoundry_tui_mouse::VT_DISABLE_MOUSE);
        assert!(disable_str.contains("\x1b[?1003l"));

        let mut focus_en = Vec::new();
        write_vt_focus_enable(&mut focus_en).unwrap();
        assert_eq!(String::from_utf8(focus_en).unwrap(), "\x1b[?1004h");

        let mut focus_dis = Vec::new();
        write_vt_focus_disable(&mut focus_dis).unwrap();
        assert_eq!(String::from_utf8(focus_dis).unwrap(), "\x1b[?1004l");
    }

    #[test]
    fn test_focus_gained_triggers_active_view_sync_and_debounces() {
        use crate::ui::nav_pane::TAB_CALENDAR;

        let cfg = AppConfig::default();
        let auth = AuthManager::new(cfg.clone()).unwrap();
        let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
        let (nudge_tx, mut nudge_rx) = mpsc::unbounded_channel();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
        let (ui_tx, _) = mpsc::unbounded_channel();
        let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        let mut ui = UiState::from_config(&cfg);
        ui.active_nav_tab = TAB_CALENDAR;

        let mut dirty = false;
        let mut last_activity = None;
        let mut last_focus = None;

        // First FocusGained wakes activity and immediately dispatches SyncCalendar
        handle_terminal_event(
            CrosstermEvent::FocusGained,
            &mut app,
            &mut ui,
            &mut dirty,
            &mut last_activity,
            &mut last_focus,
        );
        let mut cmds = Vec::new();
        while let Ok(c) = nudge_rx.try_recv() {
            cmds.push(c);
        }
        assert!(cmds
            .iter()
            .any(|c| matches!(c, SyncCommand::NotifyUserActivity)));
        assert!(cmds.iter().any(|c| matches!(c, SyncCommand::SyncCalendar)));

        // Immediate second FocusGained within debounce window skips duplicate SyncCalendar
        handle_terminal_event(
            CrosstermEvent::FocusGained,
            &mut app,
            &mut ui,
            &mut dirty,
            &mut last_activity,
            &mut last_focus,
        );
        let mut cmds2 = Vec::new();
        while let Ok(c) = nudge_rx.try_recv() {
            cmds2.push(c);
        }
        assert!(!cmds2.iter().any(|c| matches!(c, SyncCommand::SyncCalendar)));
    }

    fn sample_graphic(
        key: &str,
        rect: Rect,
        protocol: TerminalImageProtocol,
        payload_len: usize,
    ) -> ActivePixelGraphic {
        ActivePixelGraphic {
            cache_key: key.to_string(),
            rect,
            protocol,
            cols: rect.width,
            rows: rect.height,
            payload_len,
        }
    }

    #[test]
    fn test_pixel_tracker_image_to_non_image_triggers_erase_and_redraw() {
        let mut tracker = PixelLayerTracker::default();
        let img_a = sample_graphic(
            "msg-1:att-1:80x24:sixel#crop:0,0,80,24",
            Rect::new(4, 3, 60, 20),
            TerminalImageProtocol::Sixel,
            4096,
        );
        tracker.commit(vec![img_a.clone()], (120, 36));

        let plan = tracker.plan_transition(&[], (120, 36), false);
        assert!(plan.erase_and_redraw);
        assert!(!plan.delete_kitty);
        assert_eq!(plan.erase_rects, vec![img_a.rect]);
        assert!(!plan.emit_desired);
    }

    #[test]
    fn test_pixel_tracker_image_a_to_image_b_erases_and_emits_b() {
        let mut tracker = PixelLayerTracker::default();
        let img_a = sample_graphic(
            "msg-1:att-1:80x24:kitty",
            Rect::new(4, 3, 60, 20),
            TerminalImageProtocol::Kitty,
            4096,
        );
        let img_b = sample_graphic(
            "msg-2:att-2:80x24:kitty",
            Rect::new(4, 3, 50, 18),
            TerminalImageProtocol::Kitty,
            3072,
        );
        tracker.commit(vec![img_a.clone()], (120, 36));

        let plan = tracker.plan_transition(&[img_b], (120, 36), true);
        assert!(plan.erase_and_redraw);
        assert!(plan.delete_kitty);
        assert_eq!(plan.erase_rects, vec![img_a.rect]);
        assert!(plan.emit_desired);
    }

    #[test]
    fn test_pixel_tracker_unchanged_spinner_tick_skips_erase_and_reemit() {
        let mut tracker = PixelLayerTracker::default();
        let img_a = sample_graphic(
            "msg-1:att-1:80x24:sixel",
            Rect::new(4, 3, 60, 20),
            TerminalImageProtocol::Sixel,
            4096,
        );
        tracker.commit(vec![img_a.clone()], (120, 36));

        let plan = tracker.plan_transition(std::slice::from_ref(&img_a), (120, 36), false);
        assert!(!plan.erase_and_redraw);
        assert!(!plan.delete_kitty);
        assert!(plan.erase_rects.is_empty());
        assert!(!plan.emit_desired);

        // Terminal resize with the same rect still forces erase + redraw + re-emit
        let resize_plan = tracker.plan_transition(&[img_a], (130, 36), false);
        assert!(resize_plan.erase_and_redraw);
        assert!(resize_plan.emit_desired);
    }

    #[test]
    fn test_overlay_z_order_guard_suppresses_pixels_under_non_image_modals() {
        use crate::models::{MailAttachment, MailMessage};
        use crate::ui::overlays::image_preview::ImagePreviewOverlay;

        let msg = MailMessage {
            id: "m1".into(),
            internet_message_id: None,
            conversation_id: None,
            folder_id: Some("inbox".into()),
            subject: "Photos".into(),
            from: None,
            to_recipients: vec![],
            cc_recipients: vec![],
            bcc_recipients: vec![],
            reply_to: vec![],
            received_at: "2026-11-20T00:00:00Z".into(),
            sent_at: None,
            last_modified_at: None,
            is_read: false,
            is_draft: false,
            flagged: false,
            importance: "normal".into(),
            inference_classification: None,
            has_attachments: true,
            body_loaded: true,
            preview: String::new(),
            body_html: String::new(),
            body_plain: String::new(),
            attachments: vec![MailAttachment {
                id: "att1".into(),
                name: "photo.png".into(),
                content_type: "image/png".into(),
                size: 1024,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            }],
            meeting_request: None,
            web_link: None,
            ..Default::default()
        };
        let modal = ImagePreviewOverlay::from_mail_message(&msg, None).unwrap();

        // ImagePreview on top: modal allowed, inline blocked
        let only_img = vec![Overlay::ImagePreview(modal.clone())];
        assert!(pixel_graphics_allowed_for_overlays(
            &only_img,
            "m1:att1:80x24:sixel#crop:0,0,80,24"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &only_img,
            "inline:m1:att1"
        ));

        // CommandPalette active: blocked
        let cmd_palette = vec![Overlay::command_palette()];
        assert!(!pixel_graphics_allowed_for_overlays(
            &cmd_palette,
            "m1:att1:80x24:sixel"
        ));

        // ConfirmDialog stacked over ImagePreview: blocked so Sixel/Kitty gets erased cleanly
        let stacked = vec![
            Overlay::ImagePreview(modal),
            Overlay::confirm("Quit Outlook?", None),
        ];
        assert!(!pixel_graphics_allowed_for_overlays(
            &stacked,
            "m1:att1:80x24:sixel"
        ));

        // HtmlPreview on top: html: graphics allowed, inline: blocked; ConfirmDialog over HtmlPreview blocks html:
        let html_only = vec![Overlay::html_preview(
            crate::ui::overlays::html_preview::HtmlPreviewOverlay::new(
                Some("Chart".into()),
                "<p>Hi</p>".into(),
            ),
        )];
        assert!(pixel_graphics_allowed_for_overlays(
            &html_only,
            "html:3:80x8:sixel:crop:0,0,80,8"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &html_only,
            "inline:m1:att1"
        ));
        let html_stacked = vec![
            Overlay::html_preview(crate::ui::overlays::html_preview::HtmlPreviewOverlay::new(
                Some("Chart".into()),
                "<p>Hi</p>".into(),
            )),
            Overlay::confirm("Quit Outlook?", None),
        ];
        assert!(!pixel_graphics_allowed_for_overlays(
            &html_stacked,
            "html:3:80x8:sixel:crop:0,0,80,8"
        ));
    }

    #[test]
    fn mark_rects_always_update_marks_only_non_skip_cells_inside_rects() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 4));
        buf[(2, 1)].set_diff_option(CellDiffOption::Skip);
        mark_rects_always_update(&mut buf, &[Rect::new(1, 1, 3, 2)]);

        assert_eq!(buf[(0, 1)].diff_option, CellDiffOption::None);
        assert_eq!(buf[(1, 1)].diff_option, CellDiffOption::AlwaysUpdate);
        assert_eq!(buf[(2, 1)].diff_option, CellDiffOption::Skip);
        assert_eq!(buf[(3, 2)].diff_option, CellDiffOption::AlwaysUpdate);
        assert_eq!(buf[(4, 1)].diff_option, CellDiffOption::None);
    }

    #[test]
    fn event_invalidates_hitmap_for_clicks_scrolls_and_resizes() {
        use ratatui::crossterm::event::MouseButton;

        let click = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        let release = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        let scroll = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        let moved = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert!(event_invalidates_hitmap(&click));
        assert!(event_invalidates_hitmap(&release));
        assert!(event_invalidates_hitmap(&scroll));
        assert!(event_invalidates_hitmap(&CrosstermEvent::Resize(100, 30)));
        assert!(!event_invalidates_hitmap(&moved));
        assert!(!event_invalidates_hitmap(&CrosstermEvent::Key(press(
            KeyCode::Char('a'),
            KeyModifiers::NONE
        ))));
    }

    #[tokio::test]
    async fn event_reader_channel_try_recv_is_non_blocking_and_wakes_immediately() {
        let (tx, mut rx) = mpsc::unbounded_channel::<CrosstermEvent>();

        // Empty queue returns immediately without blocking.
        let t0 = Instant::now();
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(t0.elapsed() < Duration::from_millis(5));

        // Async recv wakes immediately on single keystroke without waiting for any tick.
        let tx_bg = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let _ = tx_bg.send(CrosstermEvent::Key(press(
                KeyCode::Char('a'),
                KeyModifiers::NONE,
            )));
        });
        let t1 = Instant::now();
        let ev = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("recv must wake immediately");
        assert!(matches!(
            ev,
            Some(CrosstermEvent::Key(KeyEvent {
                code: KeyCode::Char('a'),
                ..
            }))
        ));
        assert!(t1.elapsed() < Duration::from_millis(80));

        // Subsequent try_recv does not poison future async recv wakers.
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let _ = tx.send(CrosstermEvent::Key(press(
            KeyCode::Char('b'),
            KeyModifiers::NONE,
        )));
        let ev2 = tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .expect("second recv must wake immediately after try_recv");
        assert!(matches!(
            ev2,
            Some(CrosstermEvent::Key(KeyEvent {
                code: KeyCode::Char('b'),
                ..
            }))
        ));

        // Dropping all senders reports clean EOF.
        drop(tx);
        assert!(rx.recv().await.is_none());
    }

    #[test]
    fn next_ui_deadline_returns_none_when_idle_and_earliest_when_active() {
        let (mut app, mut ui) = make_tui_test_app();
        let now = Instant::now();

        // Completely idle: no spinner, no running task, no toasts -> None (0 wakeups/sec).
        assert_eq!(next_ui_deadline(&app, &ui, now), None);

        // Syncing active -> 120ms spinner deadline.
        app.syncing = true;
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        app.syncing = false;

        // Poll retrying active -> 120ms spinner deadline.
        ui.poll_retrying = true;
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        ui.poll_retrying = false;

        // Running background task -> 120ms spinner deadline.
        ui.tasks.begin("Loading mail");
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );
        ui.tasks.finish("Loading mail", None);
        assert_eq!(next_ui_deadline(&app, &ui, now), None);

        // Toast active while otherwise idle -> exact toast expiry deadline.
        let toast_expiry = now + Duration::from_secs(4);
        ui.toasts.push(crate::ui::toast::Toast {
            message: "Saved".to_string(),
            kind: crate::ui::toast::ToastKind::Success,
            created: now,
            ttl: Duration::from_secs(4),
        });
        assert_eq!(next_ui_deadline(&app, &ui, now), Some(toast_expiry));

        // Both spinner (120ms) and toast (4s) active -> earliest deadline (spinner).
        app.syncing = true;
        assert_eq!(
            next_ui_deadline(&app, &ui, now),
            Some(now + SPINNER_TICK_INTERVAL)
        );

        // Toast expiring sooner than 120ms wins over spinner.
        let soon_expiry = now + Duration::from_millis(40);
        ui.toasts.push(crate::ui::toast::Toast {
            message: "Urgent".to_string(),
            kind: crate::ui::toast::ToastKind::Info,
            created: now,
            ttl: Duration::from_millis(40),
        });
        assert_eq!(next_ui_deadline(&app, &ui, now), Some(soon_expiry));
    }

    #[test]
    fn layout_snapshot_is_copy_and_tracks_active_mail_epoch_and_overlays() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<LayoutSnapshot>();

        let (mut app, mut ui) = make_tui_test_app();
        let snap1 = LayoutSnapshot::capture(&app, &ui);
        let snap1_copy = snap1;
        assert_eq!(snap1, snap1_copy);

        app.set_active_mail_id(Some("msg-alpha".to_string()));
        let snap2 = LayoutSnapshot::capture(&app, &ui);
        assert_ne!(snap1, snap2);
        assert_eq!(snap2.active_mail_epoch, snap1.active_mail_epoch + 1);

        // Setting the exact same ID does not spuriously bump the epoch.
        app.set_active_mail_id(Some("msg-alpha".to_string()));
        assert_eq!(LayoutSnapshot::capture(&app, &ui), snap2);

        app.set_active_mail_id(Some("msg-beta".to_string()));
        let snap3 = LayoutSnapshot::capture(&app, &ui);
        assert_ne!(snap2, snap3);

        // Opening an overlay changes snapshot so the coalesce loop flushes immediately.
        ui.push_overlay(Overlay::settings());
        let snap4 = LayoutSnapshot::capture(&app, &ui);
        assert_ne!(snap3, snap4);
    }
}
