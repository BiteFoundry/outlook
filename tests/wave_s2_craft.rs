//! Wave S2 UX Craft integration tests for `outlook-cli`:
//! - S2.1 Single-Key Pane Zoom (`z`/`Z`, Korean `ㅋ`, `Esc`, zoomed badge & `[z] Unzoom` hitmap)
//! - S2.2 List-Focus Preview Scroll (`J`/`K`, `Ctrl+D`/`Ctrl+U` + Korean 2-beolsik IME)
//! - S2.3 Destructive Confirm Modal (`DestructiveUppercaseY` rejects `Enter`/`y`/`ㅛ`, accepts `Shift+Y`/`Shift+ㅛ`)
//! - S2.4 Single-Source-of-Truth `OUTLOOK_ACTIONS` + `which-key` leader popups (`g`, `y`) & expiry
//! - S2.6 4-Color-Tier + `ASCII_ICONS` matrix rendering

use std::time::{Duration, Instant};

use bitefoundry_tui_chrome::{
    ConfirmFriction, IconSet, LeaderState, ASCII_ICONS, UNICODE_ICONS, WHICH_KEY_TIMEOUT,
};
use outlook_cli::{
    auth::{AuthManager, StoredTokens},
    config::{AppConfig, DensityMode, ImageProtocolPreference, ThemePreset},
    graph::GraphClient,
    img_preview::{TerminalGraphicsCaps, TerminalImageProtocol},
    models::{CalendarEvent, EmailRecipient, MailFolder, MailMessage, TodoList, TodoTask},
    storage::Storage,
    sync::{FocusTarget, SyncController},
    ui::{
        self,
        action::{self, Action, OutlookActionScope, OUTLOOK_ACTIONS},
        app::{AppState, Focus, UiState},
        event::resolve_key_with_leader,
        hitmap::{ButtonId, HitTarget},
        nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS},
        overlays::{mail_compose::MailComposeOverlay, Overlay},
        theme::Theme,
    },
};
use ratatui::{
    backend::TestBackend,
    buffer::{Buffer, CellDiffOption},
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    Terminal,
};
use tokio::sync::{mpsc, watch};

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn buf_to_string(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in buf.area.top()..buf.area.bottom() {
        for x in buf.area.left()..buf.area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                if cell.diff_option == CellDiffOption::Skip {
                    continue;
                }
                let sym = cell.symbol();
                out.push_str(if sym.is_empty() { " " } else { sym });
            }
        }
        out.push('\n');
    }
    out
}

fn draw_frame(app: &mut AppState, ui: &mut UiState, w: u16, h: u16) -> String {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).expect("test terminal");
    terminal
        .draw(|frame| {
            let _ = ui::draw(frame, app, ui);
        })
        .expect("draw frame");
    buf_to_string(terminal.backend().buffer())
}

fn make_fixture() -> (AppState, UiState) {
    let cfg = AppConfig {
        theme: ThemePreset::Dark,
        density: DensityMode::Cozy,
        show_nav_rail: true,
        group_threads: true,
        inline_images: false,
        image_protocol: ImageProtocolPreference::Halfblock,
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        StoredTokens {
            access_token: "test-token".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "test-client".into(),
            tenant_id: "test-tenant".into(),
            user_id: Some("u-test".into()),
            user_display_name: Some("Alex Rivera".into()),
            user_email: Some("alex@acme.dev".into()),
            auth_mode: "access_token".into(),
        },
    );
    let graph = GraphClient::new(cfg.clone(), auth.clone()).expect("graph");
    let storage = Storage::open_in_memory().expect("sqlite");
    let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
    let sync_ctrl = SyncController::from_channels(focus_tx, cmd_tx);
    let (ui_tx, _ui_rx) = mpsc::unbounded_channel();

    let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    app.my_email = "alex@acme.dev".into();
    app.sync_summary = "Synced".into();
    app.mail_folders = vec![
        MailFolder {
            id: "f-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 2,
            total_item_count: 5,
        },
        MailFolder {
            id: "f-trash".into(),
            display_name: "Trash".into(),
            well_known_name: Some("deleteditems".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 1,
        },
    ];
    app.active_folder_id = "f-inbox".into();

    let long_body_html = (1..=60)
        .map(|i| format!("<p>Paragraph line {i}: Release benchmark telemetry detail.</p>"))
        .collect::<String>();
    let long_body_plain = (1..=60)
        .map(|i| format!("Paragraph line {i}: Release benchmark telemetry detail."))
        .collect::<Vec<_>>()
        .join("\n");

    app.mail_messages = vec![
        MailMessage {
            id: "mail-1".into(),
            conversation_id: Some("conv-1".into()),
            folder_id: Some("f-inbox".into()),
            subject: "Q4 Release Sign-Off".into(),
            from: Some(EmailRecipient {
                name: Some("Elena Park".into()),
                address: "elena@acme.dev".into(),
            }),
            received_at: "2026-11-30T09:15:00".into(),
            is_read: false,
            flagged: true,
            body_loaded: true,
            preview: "All checks green.".into(),
            body_html: long_body_html,
            body_plain: long_body_plain,
            web_link: Some("https://outlook.office.com/mail/id/mail-1".into()),
            ..Default::default()
        },
        MailMessage {
            id: "mail-2".into(),
            conversation_id: Some("conv-2".into()),
            folder_id: Some("f-inbox".into()),
            subject: "Incident Runbook".into(),
            from: Some(EmailRecipient {
                name: Some("Marcus Chen".into()),
                address: "marcus@acme.dev".into(),
            }),
            received_at: "2026-11-30T08:00:00".into(),
            is_read: true,
            flagged: false,
            body_loaded: true,
            preview: "Runbook refreshed.".into(),
            body_html: "<p>Runbook refreshed.</p>".into(),
            body_plain: "Runbook refreshed.".into(),
            ..Default::default()
        },
    ];
    app.active_mail_id = Some("mail-1".into());

    app.calendar_events = vec![CalendarEvent {
        id: "ev-1".into(),
        subject: "Go / No-Go Review".into(),
        start_iso: "2026-11-30T14:00:00".into(),
        end_iso: "2026-11-30T14:45:00".into(),
        time_zone: "UTC".into(),
        online_meeting_url: Some("https://teams.microsoft.com/l/meetup-join/ev-1".into()),
        body_plain: "Final rollout decision.".into(),
        ..Default::default()
    }];
    app.active_event_id = Some("ev-1".into());

    app.todo_lists = vec![TodoList {
        id: "list-1".into(),
        display_name: "Release".into(),
        wellknown_list_name: Some("defaultList".into()),
        is_owner: true,
        is_shared: false,
    }];
    app.active_todo_list_id = Some("list-1".into());
    app.todo_tasks = vec![TodoTask {
        etag: None,
        id: "task-1".into(),
        list_id: "list-1".into(),
        title: "Publish checksums".into(),
        status: "notStarted".into(),
        importance: "high".into(),
        body_plain: Some("Attach SHA256SUMS to GitHub Release.".into()),
        due_date_iso: None,
        reminder_iso: None,
        completed_at: None,
        created_at: None,
        updated_at: None,
    }];
    app.active_todo_task_id = Some("task-1".into());

    let mut ui = UiState::from_config(&cfg);
    ui.theme = Theme::midnight_dark();
    ui.graphics_caps = TerminalGraphicsCaps {
        protocol: TerminalImageProtocol::Halfblock,
        cell_px: (8, 16),
        cell_px_exact: false,
    };
    ui.focus = Focus::List;
    ui.mail_list_scroll.selected_idx = Some(0);
    (app, ui)
}

#[test]
fn s2_1_pane_zoom_toggles_with_z_korean_ime_and_esc_and_ignores_text_input() {
    let (mut app, mut ui) = make_fixture();
    ui.focus = Focus::Reader;

    // Default unzoomed frame shows 3 panes (nav, list, reader).
    let unzoomed = draw_frame(&mut app, &mut ui, 120, 30);
    assert!(ui.nav_area.width > 0);
    assert!(ui.mail_list_scroll.area.width > 0);
    assert!(ui.mail_read_scroll.area.width > 0);
    assert!(!unzoomed.contains("[z] Unzoom"));

    // Press 'z' -> zooms active Reader pane to full width, hiding Nav & List.
    let act = resolve_key_with_leader(key(KeyCode::Char('z'), KeyModifiers::NONE), &mut ui);
    assert_eq!(act, Some(Action::ToggleZoom));
    let _ = action::dispatch(act.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, Some(Focus::Reader));

    let zoomed = draw_frame(&mut app, &mut ui, 120, 30);
    assert_eq!(ui.nav_area.width, 0);
    assert_eq!(ui.mail_list_scroll.area.width, 0);
    assert_eq!(ui.mail_read_scroll.area.width, 120);
    assert!(zoomed.contains("ZOOM"), "zoomed frame:\n{zoomed}");
    assert!(zoomed.contains("[z] Unzoom"), "zoomed frame:\n{zoomed}");
    assert!(ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::ZoomToggle))
        .is_some());

    // Press Esc -> exits zoom cleanly (without changing pane).
    let esc_act = resolve_key_with_leader(key(KeyCode::Esc, KeyModifiers::NONE), &mut ui);
    assert_eq!(esc_act, Some(Action::CloseOverlay));
    let _ = action::dispatch(esc_act.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);

    // Korean 2-beolsik 'ㅋ' (physical 'z') toggles zoom on List pane, and Shift+'ㅋ' unzooms.
    ui.focus = Focus::List;
    let ko_z = resolve_key_with_leader(key(KeyCode::Char('ㅋ'), KeyModifiers::NONE), &mut ui);
    assert_eq!(ko_z, Some(Action::ToggleZoom));
    let _ = action::dispatch(ko_z.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, Some(Focus::List));
    let list_zoomed = draw_frame(&mut app, &mut ui, 120, 30);
    assert_eq!(ui.mail_list_scroll.area.width, 120);
    assert_eq!(ui.mail_read_scroll.area.width, 0);
    assert!(list_zoomed.contains("ZOOM"));
    assert!(list_zoomed.contains("[z] Unzoom"));

    let ko_shift_z =
        resolve_key_with_leader(key(KeyCode::Char('ㅋ'), KeyModifiers::SHIFT), &mut ui);
    assert_eq!(ko_shift_z, Some(Action::ToggleZoom));
    let _ = action::dispatch(ko_shift_z.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);

    // Inside text input (Search / MailCompose), 'z' types a literal character instead of zooming!
    ui.push_overlay(Overlay::search());
    let search_z = resolve_key_with_leader(key(KeyCode::Char('z'), KeyModifiers::NONE), &mut ui);
    assert_eq!(search_z, Some(Action::Input('z')));
    let _ = action::dispatch(search_z.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);
    ui.close_top_overlay();
}

#[test]
fn s2_2_list_and_nav_preview_scroll_works_with_ascii_and_korean_ime_without_moving_focus() {
    let (mut app, mut ui) = make_fixture();
    ui.focus = Focus::List;
    let _ = draw_frame(&mut app, &mut ui, 120, 24);
    assert!(ui.mail_read_scroll.total_lines > ui.mail_read_scroll.area.height as usize);
    assert_eq!(ui.mail_read_scroll.offset, 0);

    // Shift+J scrolls preview down +3 lines without moving focus.
    let a = resolve_key_with_leader(key(KeyCode::Char('J'), KeyModifiers::SHIFT), &mut ui);
    assert_eq!(a, Some(Action::PreviewScrollDown));
    let _ = action::dispatch(a.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.focus(), Focus::List);
    assert_eq!(ui.mail_read_scroll.offset, 3);

    // Korean Shift+ㅓ (physical Shift+J) scrolls another +3 lines.
    let a = resolve_key_with_leader(key(KeyCode::Char('ㅓ'), KeyModifiers::SHIFT), &mut ui);
    assert_eq!(a, Some(Action::PreviewScrollDown));
    let _ = action::dispatch(a.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.mail_read_scroll.offset, 6);

    // Korean Shift+ㅏ (physical Shift+K) scrolls up -3 lines.
    let a = resolve_key_with_leader(key(KeyCode::Char('ㅏ'), KeyModifiers::SHIFT), &mut ui);
    assert_eq!(a, Some(Action::PreviewScrollUp));
    let _ = action::dispatch(a.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.mail_read_scroll.offset, 3);

    // Ctrl+D and Korean Ctrl+ㅇ scroll half-page down from Focus::Nav without moving focus.
    ui.focus = Focus::Nav;
    let before = ui.mail_read_scroll.offset;
    let half = (ui.mail_read_scroll.area.height as usize / 2).max(4);
    let a = resolve_key_with_leader(key(KeyCode::Char('ㅇ'), KeyModifiers::CONTROL), &mut ui);
    assert_eq!(a, Some(Action::PreviewScrollHalfPageDown));
    let _ = action::dispatch(a.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.focus(), Focus::Nav);
    assert_eq!(ui.mail_read_scroll.offset, before + half);

    // Korean Ctrl+ㅕ (physical Ctrl+U) scrolls half-page back up.
    let a = resolve_key_with_leader(key(KeyCode::Char('ㅕ'), KeyModifiers::CONTROL), &mut ui);
    assert_eq!(a, Some(Action::PreviewScrollHalfPageUp));
    let _ = action::dispatch(a.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.focus(), Focus::Nav);
    assert_eq!(ui.mail_read_scroll.offset, before);
}

#[test]
fn s2_3_destructive_confirm_protects_permanent_mail_and_event_deletes_while_standard_allows_quit() {
    let (mut app, mut ui) = make_fixture();

    // 1. Permanent mail delete from Trash opens DestructiveUppercaseY modal with blast_radius.
    app.active_folder_id = "f-trash".into();
    app.mail_messages[0].folder_id = Some("f-trash".into());
    app.active_mail_id = Some("mail-1".into());
    let _ = action::dispatch(Action::DeleteItem, &mut app, &mut ui);

    match ui.overlays.last() {
        Some(Overlay::Confirm(dialog)) => {
            assert_eq!(dialog.spec.friction, ConfirmFriction::DestructiveUppercaseY);
            assert!(
                !dialog.spec.blast_radius.is_empty(),
                "destructive confirm must include blast_radius"
            );
        }
        other => panic!("expected destructive confirm overlay, got {other:?}"),
    }

    // Enter, lowercase 'y', and unshifted Korean 'ㅛ' MUST be ignored!
    for ignored in [
        key(KeyCode::Enter, KeyModifiers::NONE),
        key(KeyCode::Char('y'), KeyModifiers::NONE),
        key(KeyCode::Char('ㅛ'), KeyModifiers::NONE),
    ] {
        let act = resolve_key_with_leader(ignored, &mut ui).unwrap();
        let _ = action::dispatch(act, &mut app, &mut ui);
        assert!(
            matches!(ui.overlays.last(), Some(Overlay::Confirm(_))),
            "key {ignored:?} must NOT dismiss destructive confirm"
        );
        assert!(app.mail_messages.iter().any(|m| m.id == "mail-1"));
    }

    // Korean Shift+ㅛ confirms and permanently deletes the Trash message!
    let confirm_act =
        resolve_key_with_leader(key(KeyCode::Char('ㅛ'), KeyModifiers::SHIFT), &mut ui).unwrap();
    let _ = action::dispatch(confirm_act, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert!(!app.mail_messages.iter().any(|m| m.id == "mail-1"));

    // 2. Calendar event delete uses DestructiveUppercaseY; Shift+Y confirms.
    ui.active_nav_tab = TAB_CALENDAR;
    let _ = action::dispatch(Action::DeleteItem, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::Confirm(d)) if d.spec.friction == ConfirmFriction::DestructiveUppercaseY
    ));
    let _ = action::dispatch(Action::Activate, &mut app, &mut ui);
    assert_eq!(app.calendar_events.len(), 1); // Enter ignored
    let _ = action::dispatch(Action::Input('Y'), &mut app, &mut ui);
    assert!(app.calendar_events.is_empty());

    // 3. Safe local QuitConfirm with unsent draft uses Standard friction (Enter confirms).
    let mut compose = MailComposeOverlay::new();
    compose.subject = "Unsent draft".into();
    ui.push_overlay(Overlay::mail_compose(compose));
    let quit_now = action::dispatch(Action::QuitConfirm, &mut app, &mut ui);
    assert!(!quit_now);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::Confirm(d)) if d.spec.friction == ConfirmFriction::Standard
    ));
    let quit_after_enter = action::dispatch(Action::Activate, &mut app, &mut ui);
    assert!(quit_after_enter);
}

#[test]
fn s2_4_action_registry_which_key_go_and_yank_leaders_work_with_korean_ime_and_expiry() {
    let (mut app, mut ui) = make_fixture();

    // SSOT registry sanity
    assert!(OUTLOOK_ACTIONS.help_groups().len() >= 3);
    assert!(OUTLOOK_ACTIONS.is_leader('g', OutlookActionScope::List));
    assert!(OUTLOOK_ACTIONS.is_leader('y', OutlookActionScope::List));

    // Press 'g' -> leader active, which-key popup renders with Go chords & [Esc] Cancel
    let a = resolve_key_with_leader(key(KeyCode::Char('g'), KeyModifiers::NONE), &mut ui).unwrap();
    assert_eq!(a, Action::BeginLeader('g'));
    let _ = action::dispatch(a, &mut app, &mut ui);
    assert_eq!(ui.leader.map(|l| l.leader), Some('g'));

    let rendered = draw_frame(&mut app, &mut ui, 120, 30);
    assert!(rendered.contains("g · Go"), "rendered:\n{rendered}");
    assert!(rendered.contains("Go to Folders"), "rendered:\n{rendered}");
    assert!(rendered.contains("Go to Calendar"), "rendered:\n{rendered}");
    assert!(rendered.contains("Esc Cancel"), "rendered:\n{rendered}");

    // Complete chord 'f' (gf -> GoFolders)
    let a = resolve_key_with_leader(key(KeyCode::Char('f'), KeyModifiers::NONE), &mut ui).unwrap();
    assert_eq!(a, Action::LeaderChord('f'));
    let _ = action::dispatch(a, &mut app, &mut ui);
    assert_eq!(ui.leader, None);
    assert_eq!(ui.focus(), Focus::Nav);

    // Korean IME chord 'ㅎ' + 'ㅣ' (gl -> GoMailList)
    let a = resolve_key_with_leader(key(KeyCode::Char('ㅎ'), KeyModifiers::NONE), &mut ui).unwrap();
    let _ = action::dispatch(a, &mut app, &mut ui);
    let a = resolve_key_with_leader(key(KeyCode::Char('ㅣ'), KeyModifiers::NONE), &mut ui).unwrap();
    let _ = action::dispatch(a, &mut app, &mut ui);
    assert_eq!(ui.focus(), Focus::List);
    assert_eq!(ui.active_nav_tab, TAB_MAIL);

    // gr -> GoReader, gc -> GoCalendar, gt -> GoTasks, gl -> Mail List
    for (chord, expect_tab, expect_focus) in [
        ('r', TAB_MAIL, Focus::Reader),
        ('c', TAB_CALENDAR, Focus::List),
        ('t', TAB_TASKS, Focus::List),
        ('l', TAB_MAIL, Focus::List),
    ] {
        let _ = action::dispatch(Action::BeginLeader('g'), &mut app, &mut ui);
        let _ = action::dispatch(Action::LeaderChord(chord), &mut app, &mut ui);
        assert_eq!(ui.active_nav_tab, expect_tab);
        assert_eq!(ui.focus(), expect_focus);
    }

    // gg (top) and G (bottom)
    let _ = action::dispatch(Action::ScrollBottom, &mut app, &mut ui);
    assert_eq!(ui.mail_list_scroll.selected_idx, Some(1));
    let _ = action::dispatch(Action::BeginLeader('g'), &mut app, &mut ui);
    let _ = action::dispatch(Action::LeaderChord('g'), &mut app, &mut ui);
    assert_eq!(ui.mail_list_scroll.selected_idx, Some(0));

    // Press 'y' -> which-key popup renders Yank chords; ym/yy/yl/yi/ys populate OSC 52
    let _ = action::dispatch(Action::BeginLeader('y'), &mut app, &mut ui);
    let yank_rendered = draw_frame(&mut app, &mut ui, 120, 30);
    assert!(yank_rendered.contains("y · Yank"));
    assert!(yank_rendered.contains("Copy message body"));
    assert!(yank_rendered.contains("Copy subject / title"));

    for chord in ['m', 'y', 'l', 'i', 's'] {
        ui.osc52_pending = None;
        let _ = action::dispatch(Action::BeginLeader('y'), &mut app, &mut ui);
        let _ = action::dispatch(Action::LeaderChord(chord), &mut app, &mut ui);
        assert!(
            ui.osc52_pending
                .as_deref()
                .is_some_and(|s| s.contains("\x1b]52;")),
            "yank chord y{chord} must emit OSC 52 payload"
        );
    }

    // Expired leader clears automatically on render
    ui.leader = Some(LeaderState::new(
        'g',
        Instant::now() - WHICH_KEY_TIMEOUT - Duration::from_secs(1),
    ));
    let after_expiry = draw_frame(&mut app, &mut ui, 120, 30);
    assert_eq!(ui.leader, None);
    assert!(!after_expiry.contains("g · Go"));
}

#[test]
fn s2_6_four_color_tiers_and_ascii_icons_matrix_render_cleanly() {
    assert_eq!(IconSet::resolve_with_env(true, None, None), ASCII_ICONS);
    assert_eq!(
        IconSet::resolve_with_env(false, Some("1"), None),
        ASCII_ICONS
    );
    assert_eq!(
        IconSet::resolve_with_env(false, None, Some("dumb")),
        ASCII_ICONS
    );
    assert_eq!(IconSet::resolve_with_env(false, None, None), UNICODE_ICONS);
    assert!(ASCII_ICONS.is_ascii());

    let tiers = [
        ("TrueColor", Theme::midnight_dark()),
        ("Ansi256", Theme::ansi256()),
        ("Ansi16", Theme::ansi16()),
        ("NoColor", Theme::no_color()),
    ];

    for (name, theme) in tiers {
        for icons in [UNICODE_ICONS, ASCII_ICONS] {
            let (mut app, mut ui) = make_fixture();
            ui.theme = theme.clone();
            ui.icons = icons;
            let frame = draw_frame(&mut app, &mut ui, 140, 30);
            assert!(
                frame.contains("Q4 Release Sign-Off"),
                "tier={name} ascii={} missing subject",
                icons.is_ascii()
            );
            if icons.is_ascii() {
                // Status bar uses ASCII '+' success glyph and '|' vertical pane divider.
                assert!(
                    frame.contains("+ Synced"),
                    "ASCII status bar should use '+' glyph:\n{frame}"
                );
                assert!(
                    frame.contains('|'),
                    "ASCII dividers should use '|':\n{frame}"
                );
                // Zoom badge uses ASCII '[Z]' icon cleanly.
                ui.zoomed_pane = Some(Focus::Reader);
                let zoomed = draw_frame(&mut app, &mut ui, 120, 30);
                assert!(zoomed.contains("[READ|ZOOM]"), "zoomed:\n{zoomed}");
                assert!(zoomed.contains("[[Z] ZOOM]"), "zoomed:\n{zoomed}");
            }
        }
    }
}
