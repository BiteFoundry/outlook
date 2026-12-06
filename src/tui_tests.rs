use ratatui::buffer::CellDiffOption;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton};

use super::*;
use crate::img_preview::TerminalImageProtocol;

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
        assert!(PasteBurstDetector::is_candidate_key(&k));
        d.push(k);
    }
    let altgr_at = press(
        KeyCode::Char('@'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    );
    assert!(PasteBurstDetector::is_candidate_key(&altgr_at));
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

    assert!(!PasteBurstDetector::is_candidate_key(&press(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL
    )));
    assert!(!PasteBurstDetector::is_candidate_key(&press(
        KeyCode::Enter,
        KeyModifiers::ALT
    )));
}

#[test]
fn test_parse_pixel_key_extracts_base_and_crop() {
    assert_eq!(
        parse_pixel_key("msg-1:att-1:92x100:sixel#crop:2,10,80,25").as_tuple(),
        ("msg-1:att-1:92x100:sixel", Some((2, 10, 80, 25)))
    );
    assert_eq!(
        parse_pixel_key("msg-1:att-1:92x100:sixel").as_tuple(),
        ("msg-1:att-1:92x100:sixel", None)
    );
    assert_eq!(
        parse_pixel_key("msg-1:att-1:92x100:sixel#crop:bad").as_tuple(),
        ("msg-1:att-1:92x100:sixel#crop:bad", None)
    );
}

#[test]
fn test_vt_mouse_enable_and_disable_ansi_sequences() {
    let mut enable_buf = Vec::new();
    bitefoundry_tui_mouse::write_enable_mouse_any(&mut enable_buf).unwrap();
    let enable_str = String::from_utf8(enable_buf).unwrap();
    assert_eq!(enable_str, bitefoundry_tui_mouse::VT_ENABLE_MOUSE_ANY);
    assert!(enable_str.contains("\x1b[?1003h"));

    let mut disable_buf = Vec::new();
    bitefoundry_tui_mouse::write_disable_mouse(&mut disable_buf).unwrap();
    let disable_str = String::from_utf8(disable_buf).unwrap();
    assert_eq!(disable_str, bitefoundry_tui_mouse::VT_DISABLE_MOUSE);
    assert!(disable_str.contains("\x1b[?1003l"));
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
    ActivePixelGraphic::new(key, rect, protocol, payload_len)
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

    let plan = tracker.plan_transition(&[], (120, 36));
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

    let plan = tracker.plan_transition(&[img_b], (120, 36));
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

    let plan = tracker.plan_transition(std::slice::from_ref(&img_a), (120, 36));
    assert!(!plan.erase_and_redraw);
    assert!(!plan.delete_kitty);
    assert!(plan.erase_rects.is_empty());
    assert!(!plan.emit_desired);

    let resize_plan = tracker.plan_transition(&[img_a], (130, 36));
    assert!(resize_plan.erase_and_redraw);
    assert!(resize_plan.emit_desired);
}

#[test]
fn test_overlay_z_order_guard_suppresses_pixels_under_non_image_modals() {
    use crate::models::{MailAttachment, MailMessage};
    use crate::ui::overlays::image_preview::ImagePreviewOverlay;

    let msg = MailMessage {
        id: "m1".into(),
        folder_id: Some("inbox".into()),
        subject: "Photos".into(),
        received_at: "2026-11-20T00:00:00Z".into(),
        importance: "normal".into(),
        has_attachments: true,
        body_loaded: true,
        attachments: vec![MailAttachment {
            id: "att1".into(),
            name: "photo.png".into(),
            content_type: "image/png".into(),
            size: 1024,
            is_inline: false,
            content_id: None,
            content_bytes_b64: None,
        }],
        ..Default::default()
    };
    let modal = ImagePreviewOverlay::from_mail_message(&msg, None).unwrap();

    let only_img = vec![Overlay::ImagePreview(modal.clone())];
    assert!(pixel_graphics_allowed_for_overlays(
        &only_img,
        "m1:att1:80x24:sixel#crop:0,0,80,24"
    ));
    assert!(!pixel_graphics_allowed_for_overlays(
        &only_img,
        "inline:m1:att1"
    ));

    let cmd_palette = vec![Overlay::command_palette()];
    assert!(!pixel_graphics_allowed_for_overlays(
        &cmd_palette,
        "m1:att1:80x24:sixel"
    ));

    let stacked = vec![
        Overlay::ImagePreview(modal),
        Overlay::confirm("Quit Outlook?", None),
    ];
    assert!(!pixel_graphics_allowed_for_overlays(
        &stacked,
        "m1:att1:80x24:sixel"
    ));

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

    // Desktop-font mastheads show only with no overlay at all.
    let typo = "typo:00ff:80x2:kitty";
    assert!(pixel_graphics_allowed_for_overlays(&[], typo));
    for overlays in [&only_img, &html_only, &cmd_palette, &stacked, &html_stacked] {
        assert!(!pixel_graphics_allowed_for_overlays(overlays, typo));
    }
}

#[test]
fn unchanged_masthead_emits_nothing_and_erase_repaints_its_margin() {
    use std::borrow::Cow;

    use bitefoundry_media::pixel_layer::emit_pixel_payloads;
    use ratatui::{backend::TestBackend, layout::Position};

    use crate::config::TypographyPreference;

    let (mut app, mut ui) = make_tui_test_app();
    app.config.typography = TypographyPreference::Sans;
    let rows: Vec<String> = (0..60).map(|i| format!("Row {i:02} alpha")).collect();
    app.mail_messages = vec![crate::models::MailMessage {
        id: "m1".into(),
        conversation_id: Some("c1".into()),
        folder_id: Some("inbox".into()),
        subject: "Masthead".into(),
        received_at: "2026-11-25T10:00:00Z".into(),
        flagged: true,
        body_loaded: true,
        body_plain: rows.join("\n"),
        body_html: rows.iter().map(|r| format!("<p>{r}</p>")).collect(),
        ..Default::default()
    }];
    app.active_mail_id = Some("m1".into());
    let size = (120, 36);
    let mut term = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
    let mut redraw = |app: &mut AppState, ui: &mut UiState| {
        term.draw(|f| {
            let _ = ui::draw(f, app, ui);
        })
        .unwrap();
        term.backend().buffer().clone()
    };
    let prev = redraw(&mut app, &mut ui);
    let band = ui.masthead.rect;
    let title = ui.masthead.title_rect;
    assert!(!title.is_empty() && title.right() < band.right());

    let typo = ActivePixelGraphic::new("typo:0:80x2:kitty", title, TerminalImageProtocol::Kitty, 9);
    let desired = [typo.clone()];
    let mut tracker = PixelLayerTracker::default();
    tracker.commit(vec![typo], size);

    // Text-only scroll under an unchanged placement: no payload, no native write in the band,
    // even for a title cell whose text changed.
    ui.mail_read_scroll.offset = 3;
    let mut next = redraw(&mut app, &mut ui);
    let plan = tracker.plan_transition(&desired, size);
    assert!(!plan.erase_and_redraw && !plan.emit_desired);
    let mut emitted = Vec::new();
    let _ = emit_pixel_payloads(&mut emitted, &desired, &plan, |_, _| {
        Some(Cow::Borrowed("payload"))
    })
    .unwrap();
    assert!(emitted.is_empty());
    next[(title.x, title.y)].set_symbol("X");
    guard_pixel_cells(&mut next, &plan, &desired);
    let writes = prev.diff(&next);
    assert!(
        writes.iter().any(|(_, y, _)| *y >= band.bottom()),
        "body scrolled"
    );
    assert!(
        !writes
            .iter()
            .any(|(x, y, _)| band.contains(Position::new(*x, *y))),
        "native write inside the masthead"
    );

    // An overlay drops the graphic: the erased cells repaint with the +2/+2 erase margin.
    let erase = tracker.plan_transition(&[], size);
    assert!(erase.erase_and_redraw);
    let mut buf = term.backend().buffer().clone();
    guard_pixel_cells(&mut buf, &erase, &[]);
    for (x, y) in [
        (title.x - 1, title.y),
        (title.x, title.y),
        (title.right() + 1, title.bottom() + 1),
    ] {
        assert_eq!(
            buf[(x, y)].diff_option,
            CellDiffOption::AlwaysUpdate,
            "({x},{y})"
        );
    }
    assert_eq!(
        buf[(title.right() + 2, title.y)].diff_option,
        CellDiffOption::None
    );
    assert_eq!(
        buf[(title.x, title.bottom() + 2)].diff_option,
        CellDiffOption::None
    );
}

#[tokio::test]
async fn font_warmup_starts_once_and_only_with_typography_on() {
    use crate::config::TypographyPreference;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut started = false;
    start_font_warmup_once(&mut started, TypographyPreference::Off, &tx);
    assert!(!started);
    start_font_warmup_once(&mut started, TypographyPreference::Serif, &tx);
    assert_eq!(started, cfg!(feature = "svg-graphics"));
    if started {
        assert!(matches!(rx.recv().await, Some(UiMsg::FontsReady)));
        assert!(bitefoundry_media::fonts_ready());
        start_font_warmup_once(&mut started, TypographyPreference::Serif, &tx);
        assert!(rx.try_recv().is_err(), "warmup runs once");
    }
}

#[test]
fn mark_rects_always_update_marks_only_non_skip_cells_inside_rects() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 4));
    buf[(2, 1)].set_diff_option(CellDiffOption::Skip);
    mark_always_update_rects(&mut buf, &[Rect::new(1, 1, 3, 2)]);

    assert_eq!(buf[(1, 1)].diff_option, CellDiffOption::AlwaysUpdate);
    assert_eq!(buf[(2, 1)].diff_option, CellDiffOption::Skip);
    assert_eq!(buf[(3, 2)].diff_option, CellDiffOption::AlwaysUpdate);
    // kit v0.8.0 also covers the erase sequence's +2 columns right and +2 rows bottom.
    assert_eq!(buf[(5, 3)].diff_option, CellDiffOption::AlwaysUpdate);
    assert_eq!(buf[(6, 1)].diff_option, CellDiffOption::None);
    assert_eq!(buf[(1, 0)].diff_option, CellDiffOption::None);
}

#[test]
fn event_invalidates_hitmap_for_clicks_scrolls_and_resizes() {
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

#[test]
fn next_ui_deadline_returns_none_when_idle_and_earliest_when_active() {
    let (mut app, mut ui) = make_tui_test_app();
    let now = Instant::now();

    assert_eq!(next_ui_deadline(&app, &ui, now), None);

    app.syncing = true;
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );
    app.syncing = false;

    ui.poll_retrying = true;
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );
    ui.poll_retrying = false;

    ui.tasks.begin("Loading mail");
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );
    ui.tasks.finish("Loading mail", None);
    assert_eq!(next_ui_deadline(&app, &ui, now), None);

    let toast_expiry = now + Duration::from_secs(4);
    ui.toasts.push(crate::ui::toast::Toast {
        message: "Saved".to_string(),
        level: crate::ui::toast::ToastKind::Success,
        created_at: now,
        ttl: Duration::from_secs(4),
    });
    assert_eq!(next_ui_deadline(&app, &ui, now), Some(toast_expiry));

    app.syncing = true;
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );

    let soon_expiry = now + Duration::from_millis(40);
    ui.toasts.push(crate::ui::toast::Toast {
        message: "Urgent".to_string(),
        level: crate::ui::toast::ToastKind::Info,
        created_at: now,
        ttl: Duration::from_millis(40),
    });
    assert_eq!(next_ui_deadline(&app, &ui, now), Some(soon_expiry));

    app.syncing = false;
    ui.toasts.clear();
    ui.leader = Some(bitefoundry_tui_chrome::LeaderState::new('g', now));
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + WHICH_KEY_TIMEOUT)
    );
    ui.leader = None;
    assert_eq!(next_ui_deadline(&app, &ui, now), None);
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

    app.set_active_mail_id(Some("msg-alpha".to_string()));
    assert_eq!(LayoutSnapshot::capture(&app, &ui), snap2);

    app.set_active_mail_id(Some("msg-beta".to_string()));
    let snap3 = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(snap2, snap3);

    ui.push_overlay(Overlay::settings());
    let snap4 = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(snap3, snap4);

    ui.close_top_overlay();
    let snap_base = LayoutSnapshot::capture(&app, &ui);
    ui.zoomed_pane = Some(ui::app::Focus::Reader);
    let snap_zoom = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(snap_base, snap_zoom);
    ui.zoomed_pane = None;
    ui.leader = Some(bitefoundry_tui_chrome::LeaderState::new(
        'g',
        Instant::now(),
    ));
    let snap_leader = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(snap_base, snap_leader);
}

#[test]
fn terminal_event_loop_forwards_item_drag_and_executes_drop() {
    use crate::models::{MailFolder, MailMessage};
    use crate::ui::hitmap::HitTarget;
    use crate::ui::nav_pane::{build_nav_rows_cached, NavRow};
    use ratatui::backend::TestBackend;

    let (mut app, mut ui) = make_tui_test_app();
    ui.group_threads = false;
    let folders = vec![
        MailFolder {
            id: "f-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 1,
            total_item_count: 1,
        },
        MailFolder {
            id: "f-archive".into(),
            display_name: "Archive".into(),
            well_known_name: Some("archive".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        },
    ];
    app.storage.upsert_mail_folders(&folders).unwrap();
    app.mail_folders = folders;
    app.active_folder_id = "f-inbox".into();
    let msg = MailMessage {
        id: "m-ev-1".into(),
        folder_id: Some("f-inbox".into()),
        subject: "Event Loop Drag".into(),
        received_at: "2026-11-25T10:00:00Z".into(),
        body_loaded: true,
        body_plain: "Body".into(),
        ..Default::default()
    };
    app.storage
        .upsert_mail_messages(std::slice::from_ref(&msg))
        .unwrap();
    app.mail_messages = vec![msg];
    app.active_mail_id = Some("m-ev-1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    term.draw(|f| {
        let _ = ui::draw(f, &mut app, &mut ui);
    })
    .unwrap();

    let mail_rect = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("mail row 0");
    let rows = build_nav_rows_cached(&app, &ui);
    let archive_idx = rows
        .iter()
        .position(|r| matches!(r, NavRow::MailFolder { folder_id, .. } if folder_id == "f-archive"))
        .expect("Archive nav row");
    let archive_rect = ui
        .hitmap
        .region_of(HitTarget::NavRow(archive_idx))
        .expect("Archive hit rect");

    let mut dirty = false;
    let mut last_activity = None;
    let mut last_focus = None;

    // 1. MouseDown on mail row arms item_drag in Pending
    handle_terminal_event(
        CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: mail_rect.x + 2,
            row: mail_rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut app,
        &mut ui,
        &mut dirty,
        &mut last_activity,
        &mut last_focus,
    );
    assert!(ui.item_drag.is_pending());

    // 2. MouseDrag must NOT be dropped by tui_runtime.rs active gate!
    dirty = false;
    handle_terminal_event(
        CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: archive_rect.x + 2,
            row: archive_rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut app,
        &mut ui,
        &mut dirty,
        &mut last_activity,
        &mut last_focus,
    );
    assert!(dirty);
    assert!(ui.item_drag.is_active());
    assert!(ui.item_drag.active_feedback().is_some_and(|fb| fb.valid));

    // 3. MouseUp executes MoveMailToFolder
    handle_terminal_event(
        CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: archive_rect.x + 2,
            row: archive_rect.y,
            modifiers: KeyModifiers::NONE,
        }),
        &mut app,
        &mut ui,
        &mut dirty,
        &mut last_activity,
        &mut last_focus,
    );
    assert!(ui.item_drag.is_idle());
    let stored = app.storage.get_mail_message("m-ev-1").unwrap().unwrap();
    assert_eq!(stored.folder_id.as_deref(), Some("f-archive"));
}

#[tokio::test]
async fn burst_typing_keeps_backlog_keys_ahead_of_receiver_keys() {
    let (mut app, mut ui) = make_tui_test_app();
    ui.push_overlay(Overlay::command_palette());
    let key = |c| CrosstermEvent::Key(press(KeyCode::Char(c), KeyModifiers::NONE));
    let (_core_tx, core_rx) = mpsc::unbounded_channel();
    let (_ui_tx, ui_rx) = mpsc::unbounded_channel();
    let (term_tx, term_ev_rx) = mpsc::unbounded_channel();
    let mut channels = LoopChannels {
        core_rx,
        ui_rx,
        term_ev_rx,
    };
    let mut pacing = LoopPacing::new();
    pacing.term_backlog.push(key('a'));
    pacing.term_backlog.push(key('b'));
    for c in ['c', 'd', 'e', 'f'] {
        term_tx.send(key(c)).unwrap();
    }

    let (quit, _) = drain_event_batch(&mut app, &mut ui, &mut channels, &mut pacing, false).await;

    assert!(!quit);
    assert!(pacing.term_backlog.is_empty());
    let Some(Overlay::CommandPalette(palette)) = ui.overlays.last() else {
        panic!("command palette should stay open");
    };
    assert_eq!(palette.query, "abcdef");
}
