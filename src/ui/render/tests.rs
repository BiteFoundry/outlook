use ratatui::{layout::Rect, style::Modifier};

use crate::ui::{
    action,
    app::{AppState, Focus, NarrowPane, UiState},
    hitmap::{ButtonId, DividerId, HitTarget, ScrollbarId},
    nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS},
};

use super::*;

#[test]
fn narrow_list_headers_keep_rendering_and_hit_targets_inside_the_pane() {
    use crate::ui::{app::CalendarRangeFilter, calendar_view, mail_view, todo_view};
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    app.active_folder_id = "Inbox".into();
    ui.zoomed_pane = Some(Focus::List);
    ui.focused_only = true;
    ui.group_threads = true;
    let specific_date =
        CalendarRangeFilter::SpecificDate(chrono::NaiveDate::from_ymd_opt(2026, 11, 24).unwrap());
    let mut term = Terminal::new(TestBackend::new(45, 1)).unwrap();
    for width in 23..=30 {
        let pane = Rect::new(8, 0, width, 1);
        for (tab, range) in [
            (TAB_MAIL, CalendarRangeFilter::Today),
            (TAB_CALENDAR, CalendarRangeFilter::Today),
            (TAB_CALENDAR, specific_date),
            (TAB_TASKS, CalendarRangeFilter::Today),
        ] {
            let mut hitmap = HitMap::new();
            ui.cal_range = range;
            term.draw(|frame| {
                for x in (0..pane.x).chain(pane.right()..45) {
                    frame.buffer_mut()[(x, 0)].set_symbol("|");
                }
                match tab {
                    TAB_MAIL => mail_view::draw_list(frame, pane, &mut app, &mut ui, &mut hitmap),
                    TAB_CALENDAR => {
                        calendar_view::draw_list(frame, pane, &mut app, &mut ui, &mut hitmap)
                    }
                    _ => todo_view::draw_list(frame, pane, &mut app, &mut ui, &mut hitmap),
                }
            })
            .unwrap();
            let buf = term.backend().buffer();
            for x in (0..pane.x).chain(pane.right()..45) {
                assert_eq!(buf[(x, 0)].symbol(), "|", "tab={tab}, width={width}");
            }
            assert!(hitmap
                .regions()
                .all(|(r, _)| r.x >= pane.x && r.right() <= pane.right()));
            let header: String = (pane.x..pane.right())
                .map(|x| buf[(x, 0)].symbol())
                .collect();
            if tab == TAB_MAIL {
                assert!(header.contains("Inbox"), "{header}");
                assert!(hitmap.is_empty());
            } else if tab == TAB_CALENDAR && width <= 24 {
                assert!(header.contains("Agenda ·"), "{header}");
                assert!(hitmap.is_empty());
            } else if tab == TAB_TASKS && width == 23 {
                assert!(header.contains("Tasks"), "{header}");
                assert!(hitmap.is_empty());
            }
        }
    }
}

#[test]
fn status_bar_shows_rsvp_and_density_keys_for_the_correct_focus() {
    use ratatui::{backend::TestBackend, Terminal};

    let (app, mut ui) = make_ui_test_harness();
    let mut term = Terminal::new(TestBackend::new(160, 1)).unwrap();
    for tab in [TAB_CALENDAR, TAB_TASKS] {
        ui.active_nav_tab = tab;
        for focus in [Focus::Nav, Focus::List, Focus::Reader] {
            ui.set_focus(focus);
            let mut hitmap = HitMap::new();
            term.draw(|frame| bars::draw_status_bar(frame, frame.area(), &app, &ui, &mut hitmap))
                .unwrap();
            let buf = term.backend().buffer();
            let status: String = (0..160).map(|x| buf[(x, 0)].symbol()).collect();
            assert_eq!(
                status.contains("a/M/x RSVP"),
                tab == TAB_CALENDAR,
                "{status}"
            );
            assert_eq!(
                status.contains("Ctrl+D"),
                focus == Focus::Reader,
                "{status}"
            );
            assert!(hitmap
                .region_of(HitTarget::Button(ButtonId::DensityToggle))
                .is_some());
        }
    }
}

#[test]
fn responsive_3pane_layout_breakpoints() {
    assert_eq!(layout_mode(160), LayoutMode::Wide);
    assert_eq!(layout_mode(120), LayoutMode::Wide);
    assert_eq!(layout_mode(119), LayoutMode::Medium);
    assert_eq!(layout_mode(80), LayoutMode::Medium);
    assert_eq!(layout_mode(79), LayoutMode::Narrow);
}

#[test]
fn wide_3pane_layout_allocates_nav_list_and_reader_with_hairlines() {
    let area = Rect::new(0, 0, 140, 40);
    let plan = compute_layout(area, true, false, NarrowPane::List);
    assert_eq!(plan.mode, Some(LayoutMode::Wide));
    assert!(plan.compact_bar.is_none());

    let nav = plan.nav.expect("wide mode includes nav pane");
    let list = plan.list.expect("wide mode includes middle list pane");
    let reader = plan.reader.expect("wide mode includes right reading pane");

    assert_eq!(nav.width, 24);
    assert_eq!(
        nav.right() + 1,
        list.x,
        "1-cell vertical hairline between nav and list"
    );
    assert_eq!(list.width, 42);
    assert_eq!(
        list.right() + 1,
        reader.x,
        "1-cell vertical hairline between list and reader"
    );
    assert!(reader.width >= 70);
    assert_eq!(plan.status.y, 39);
    assert_eq!(plan.status.height, 1);

    // Hiding left nav gives full space to list + reader.
    let hidden = compute_layout(area, false, false, NarrowPane::List);
    assert!(hidden.nav.is_none());
    assert!(hidden.list.is_some());
    assert!(hidden.reader.is_some());
    assert_eq!(hidden.list.unwrap().x, 0);
}

#[test]
fn medium_layout_splits_list_and_reader_or_fullscreen() {
    let area = Rect::new(0, 0, 100, 32);
    let stacked = compute_layout(area, true, false, NarrowPane::List);
    assert_eq!(stacked.mode, Some(LayoutMode::Medium));
    let nav = stacked.nav.expect("medium nav visible");
    let list = stacked.list.expect("medium list visible on top");
    let reader = stacked.reader.expect("medium reader visible below");

    assert_eq!(nav.width, 22);
    assert_eq!(nav.right() + 1, list.x);
    assert_eq!(list.x, reader.x);
    assert_eq!(
        list.bottom() + 1,
        reader.y,
        "1-row horizontal hairline between list and reader"
    );
    assert!(reader.height > list.height);

    let full = compute_layout(area, true, true, NarrowPane::Read);
    assert!(full.list.is_none());
    assert!(full.reader.is_some());
    assert_eq!(full.reader.unwrap().height, area.height - 1);
}

#[test]
fn narrow_layout_switches_single_pane_with_compact_bar() {
    let area = Rect::new(0, 0, 72, 24);
    let folders = compute_layout(area, true, false, NarrowPane::Folders);
    assert_eq!(folders.mode, Some(LayoutMode::Narrow));
    assert_eq!(folders.compact_bar.map(|r| r.height), Some(1));
    assert!(folders.nav.is_some());
    assert!(folders.list.is_none());
    assert!(folders.reader.is_none());

    let list = compute_layout(area, true, false, NarrowPane::List);
    assert!(list.nav.is_none());
    assert!(list.list.is_some());
    assert!(list.reader.is_none());

    let read = compute_layout(area, true, false, NarrowPane::Read);
    assert!(read.nav.is_none());
    assert!(read.list.is_none());
    assert!(read.reader.is_some());
}

#[tokio::test]
async fn audited_buttons_are_registered_and_dispatched_on_mouse_click() {
    use crate::models::{EmailRecipient, MailAttachment, MailMessage};
    use crate::ui::action::{self, Action};
    use crate::ui::overlays::mail_compose::MailComposeOverlay;
    use crate::ui::overlays::{Overlay, OverlayKind};
    use ratatui::{backend::TestBackend, Terminal};

    let cfg = crate::config::AppConfig::default();
    let auth = crate::auth::AuthManager::new(cfg.clone()).unwrap();
    let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = crate::storage::Storage::open_in_memory().unwrap();
    let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
    let sync_ctrl =
        crate::sync::spawn_sync_engine(cfg.clone(), graph.clone(), storage.clone(), event_tx);
    let (ui_tx, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let mut ui = UiState::from_config(&cfg);

    let msg = MailMessage {
        id: "msg-btn-1".into(),
        internet_message_id: None,
        conversation_id: Some("conv-btn-1".into()),
        folder_id: Some("inbox".into()),
        subject: "Budget Review".into(),
        from: Some(EmailRecipient {
            name: Some("Alice".into()),
            address: "alice@contoso.com".into(),
        }),
        to_recipients: vec![],
        cc_recipients: vec![],
        bcc_recipients: vec![],
        reply_to: vec![],
        received_at: "2026-11-20T09:00:00Z".into(),
        sent_at: None,
        last_modified_at: None,
        is_read: false,
        is_draft: false,
        flagged: false,
        importance: "normal".into(),
        inference_classification: Some("focused".into()),
        has_attachments: true,
        body_loaded: true,
        preview: "See attached".into(),
        body_html: r#"<p>Latest update</p><div id="divRplyFwdMsg"><p>Older reply</p></div>"#.into(),
        body_plain: "Latest update".into(),
        attachments: vec![MailAttachment {
            id: "att-1".into(),
            name: "report.pdf".into(),
            content_type: "application/pdf".into(),
            size: 4096,
            is_inline: false,
            content_id: None,
            content_bytes_b64: None,
        }],
        meeting_request: None,
        web_link: None,
        ..Default::default()
    };
    app.mail_messages.push(msg);
    app.active_mail_id = Some("msg-btn-1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    let mut terminal = Terminal::new(TestBackend::new(140, 36)).unwrap();
    terminal
        .draw(|frame| {
            let _ = draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // Status bar & mail reader toolbar buttons must all be registered
    for required in [
        ButtonId::Search,
        ButtonId::Settings,
        ButtonId::Refresh,
        ButtonId::Attachments,
        ButtonId::ExpandQuoted,
    ] {
        assert!(
            ui.hitmap.region_of(HitTarget::Button(required)).is_some(),
            "expected ButtonId::{required:?} in HitMap"
        );
    }
    let flag = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::MailToggleFlag))
        .unwrap();
    let buf = terminal.backend().buffer();
    let flag_label: String = (flag.x..flag.right())
        .map(|x| buf[(x, flag.y)].symbol())
        .collect();
    assert!(
        matches!(flag_label.as_str(), "[s]" | "[s Flag]"),
        "{flag_label}"
    );

    // Click Search -> opens Search overlay
    let search_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::Search))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: search_r.x,
            row: search_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.last().map(Overlay::kind),
        Some(OverlayKind::Search)
    );
    ui.close_top_overlay();

    // Click Settings -> opens Settings overlay
    let settings_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::Settings))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: settings_r.x,
            row: settings_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.last().map(Overlay::kind),
        Some(OverlayKind::Settings)
    );
    ui.close_top_overlay();

    // Click Attachments -> opens Attachments overlay
    let attach_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::Attachments))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: attach_r.x,
            row: attach_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.last().map(Overlay::kind),
        Some(OverlayKind::Attachments)
    );
    ui.close_top_overlay();

    // Click ExpandQuoted -> toggles expanded_quoted_ids for active mail
    assert!(!app.expanded_quoted_ids.contains("msg-btn-1"));
    let quote_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::ExpandQuoted))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: quote_r.x,
            row: quote_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(app.expanded_quoted_ids.contains("msg-btn-1"));

    // Click Refresh -> dispatches cleanly without opening an overlay or panicking
    let refresh_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::Refresh))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: refresh_r.x,
            row: refresh_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());

    // Compose overlay buttons must ALL be registered & clickable even on an 80-col terminal
    let mut narrow_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    ui.push_overlay(Overlay::mail_compose(MailComposeOverlay::new()));
    narrow_term
        .draw(|frame| {
            let _ = draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    for compose_btn in [
        ButtonId::ComposeSend,
        ButtonId::ComposeAttach,
        ButtonId::ComposeSaveDraft,
        ButtonId::ComposeCancel,
    ] {
        assert!(
            ui.hitmap
                .region_of(HitTarget::Button(compose_btn))
                .is_some(),
            "expected ButtonId::{compose_btn:?} in 80-col MailCompose HitMap"
        );
    }

    // Click ComposeSend with empty To -> triggers validation error cleanly
    let send_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::ComposeSend))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: send_r.x,
            row: send_r.y,
        },
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::MailCompose(ref c)) = ui.overlays.last() {
        assert!(c.error.is_some());
    } else {
        panic!("expected MailCompose to remain open with validation error");
    }

    // Click ComposeAttach -> opens FilePicker overlay on top of MailCompose
    let c_attach_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::ComposeAttach))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: c_attach_r.x,
            row: c_attach_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.last().map(Overlay::kind),
        Some(OverlayKind::FilePicker)
    );
    ui.close_top_overlay();

    // Click ComposeSaveDraft -> dispatches cleanly
    let c_draft_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::ComposeSaveDraft))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: c_draft_r.x,
            row: c_draft_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.last().map(Overlay::kind),
        Some(OverlayKind::MailCompose)
    );

    // Click ComposeCancel -> closes MailCompose overlay
    let c_cancel_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::ComposeCancel))
        .unwrap();
    action::dispatch(
        Action::Click {
            column: c_cancel_r.x,
            row: c_cancel_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());

    app.sync_ctrl.request(crate::sync::SyncCommand::Shutdown);
}

pub(super) fn make_ui_test_harness() -> (AppState, UiState) {
    use crate::{
        auth::AuthManager,
        config::AppConfig,
        graph::GraphClient,
        storage::Storage,
        sync::{FocusTarget, SyncController},
    };
    let cfg = AppConfig::default();
    let auth = AuthManager::new(cfg.clone()).unwrap();
    let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (focus_tx, _) = tokio::sync::watch::channel(FocusTarget::default());
    let (nudge_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
    let (ui_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let ui = UiState::from_config(&cfg);
    (app, ui)
}

pub(super) fn sample_mail_msg(
    id: &str,
    subj: &str,
    received_at: &str,
) -> crate::models::MailMessage {
    crate::models::MailMessage {
        id: id.into(),
        conversation_id: Some(format!("conv-{id}")),
        folder_id: Some("inbox".into()),
        subject: subj.into(),
        received_at: received_at.into(),
        is_read: false,
        body_loaded: true,
        body_plain: format!("Body of {id}\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10\nline 11\nline 12"),
        ..Default::default()
    }
}

#[test]
fn right_click_selects_clicked_item_and_blocks_over_modals() {
    use crate::models::{CalendarEvent, TodoTask};
    use crate::ui::action::Action;
    use crate::ui::overlays::context_menu::ContextTarget;
    use crate::ui::overlays::{Overlay, OverlayKind};
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    ui.group_threads = false;
    app.mail_messages = vec![
        sample_mail_msg("m1", "First", "2026-11-25T10:00:00Z"),
        sample_mail_msg("m2", "Second", "2026-11-25T09:00:00Z"),
    ];
    app.active_mail_id = Some("m1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();

    // Right-click second mail item -> selects m2 BEFORE building ContextMenu
    let r_m2 = ui.hitmap.region_of(HitTarget::ListItem(1)).unwrap();
    action::dispatch(
        Action::OpenContextMenuAt {
            column: r_m2.x,
            row: r_m2.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_mail_id.as_deref(), Some("m2"));
    assert_eq!(ui.mail_list_scroll.selected_idx, Some(1));
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ContextMenu(m)) if m.context == ContextTarget::MailItem(1)
    ));

    // Right-click while ContextMenu is open replaces it instead of stacking
    action::dispatch(
        Action::OpenContextMenuAt { column: 5, row: 5 },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.overlays.len(), 1);
    assert_eq!(
        ui.overlays.last().map(Overlay::kind),
        Some(OverlayKind::ContextMenu)
    );
    ui.close_top_overlay();

    // Right-click while a modal (Settings) is open is blocked (no stacking)
    ui.push_overlay(Overlay::settings());
    action::dispatch(
        Action::OpenContextMenuAt {
            column: r_m2.x,
            row: r_m2.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.overlays.len(), 1);
    assert_eq!(
        ui.overlays.last().map(Overlay::kind),
        Some(OverlayKind::Settings)
    );
    ui.close_top_overlay();

    // Calendar right-click selects clicked event
    ui.active_nav_tab = TAB_CALENDAR;
    app.calendar_events = vec![
        CalendarEvent {
            id: "ev1".into(),
            subject: "Standup".into(),
            start_iso: "2026-11-25T09:00:00Z".into(),
            end_iso: "2026-11-25T09:30:00Z".into(),
            ..Default::default()
        },
        CalendarEvent {
            id: "ev2".into(),
            subject: "Design".into(),
            start_iso: "2026-11-25T11:00:00Z".into(),
            end_iso: "2026-11-25T12:00:00Z".into(),
            ..Default::default()
        },
    ];
    app.active_event_id = Some("ev1".into());
    ui.cal_list_scroll.selected_idx = Some(0);
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let r_ev2 = ui.hitmap.region_of(HitTarget::ListItem(1)).unwrap();
    action::dispatch(
        Action::OpenContextMenuAt {
            column: r_ev2.x,
            row: r_ev2.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_event_id.as_deref(), Some("ev2"));
    assert_eq!(ui.cal_list_scroll.selected_idx, Some(1));
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ContextMenu(m)) if m.context == ContextTarget::CalendarEvent(1)
    ));
    ui.close_top_overlay();

    // Tasks right-click on TodoCheckbox selects clicked task and opens Task Menu (not Global)
    ui.active_nav_tab = TAB_TASKS;
    app.todo_tasks = vec![
        TodoTask {
            etag: None,
            id: "t1".into(),
            list_id: "l1".into(),
            title: "Task 1".into(),
            status: "notStarted".into(),
            importance: "normal".into(),
            body_plain: None,
            due_date_iso: None,
            reminder_iso: None,
            completed_at: None,
            created_at: None,
            updated_at: None,
        },
        TodoTask {
            etag: None,
            id: "t2".into(),
            list_id: "l1".into(),
            title: "Task 2".into(),
            status: "notStarted".into(),
            importance: "high".into(),
            body_plain: None,
            due_date_iso: None,
            reminder_iso: None,
            completed_at: None,
            created_at: None,
            updated_at: None,
        },
    ];
    app.active_todo_task_id = Some("t1".into());
    ui.todo_list_scroll.selected_idx = Some(0);
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let r_cb2 = ui.hitmap.region_of(HitTarget::TodoCheckbox(1)).unwrap();
    action::dispatch(
        Action::OpenContextMenuAt {
            column: r_cb2.x,
            row: r_cb2.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_todo_task_id.as_deref(), Some("t2"));
    assert_eq!(ui.todo_list_scroll.selected_idx, Some(1));
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ContextMenu(m)) if m.context == ContextTarget::TodoTask(1)
    ));
}

#[test]
fn backdrop_click_on_mail_compose_stashes_draft() {
    use crate::ui::action::Action;
    use crate::ui::overlays::mail_compose::MailComposeOverlay;
    use crate::ui::overlays::Overlay;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut compose = MailComposeOverlay::new();
    compose.to = "alice@contoso.com".into();
    compose.subject = "Important Draft".into();
    compose.body.insert_str("Do not lose this body!");
    let draft_key = compose.mode.draft_key();
    ui.push_overlay(Overlay::mail_compose(compose));

    let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();

    // Click at (0, 0) outside the centered compose modal
    action::dispatch(Action::Click { column: 0, row: 0 }, &mut app, &mut ui);
    assert!(
        ui.overlays.is_empty(),
        "backdrop click should close compose"
    );
    let saved = app
        .draft_store
        .get_mail(&draft_key)
        .expect("unsent draft must be stashed on backdrop click");
    assert_eq!(saved.subject, "Important Draft");
    assert_eq!(saved.body, "Do not lose this body!");
}

#[test]
fn event_form_field_clicks_focus_without_advancing_and_cancel_does_not_create() {
    use crate::ui::action::Action;
    use crate::ui::overlays::event_form::EventFormOverlay;
    use crate::ui::overlays::{Overlay, OverlayOutcome};
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut form = EventFormOverlay::new();
    form.subject = "Quarterly Sync".into();
    form.start = "2026-11-26 10:00".into();
    form.end = "2026-11-26 11:00".into();
    form.field = 2;

    // Ctrl+S (SaveDraft) submits the form cleanly
    let save_outcome = form.clone().handle(&Action::SaveDraft);
    assert!(matches!(
        save_outcome,
        OverlayOutcome::CloseAndDispatch(Action::CreateCalendarEvent(_))
    ));

    ui.push_overlay(Overlay::EventForm(form));
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();

    // Click field 0 (Subject) -> focuses field 0 and does NOT advance to 1
    let f0 = ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: 0 })
        .unwrap();
    action::dispatch(
        Action::Click {
            column: f0.x,
            row: f0.y,
        },
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::EventForm(ref ef)) = ui.overlays.last() {
        assert_eq!(ef.field, 0, "clicking Subject must keep focus on field 0");
    } else {
        panic!("EventForm should stay open");
    }

    // Click field 4 (Location) -> focuses field 4 and does NOT advance to 5
    let f4 = ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: 4 })
        .unwrap();
    action::dispatch(
        Action::Click {
            column: f4.x,
            row: f4.y,
        },
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::EventForm(ref ef)) = ui.overlays.last() {
        assert_eq!(ef.field, 4, "clicking Location must keep focus on field 4");
    } else {
        panic!("EventForm should stay open");
    }

    // Submit and Cancel must be two distinct buttons; Cancel closes without creating an event
    let submit_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::EventFormSubmit))
        .expect("EventFormSubmit button registered");
    let cancel_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::EventFormCancel))
        .expect("EventFormCancel button registered");
    assert!(submit_r.x + submit_r.width <= cancel_r.x);

    action::dispatch(
        Action::Click {
            column: cancel_r.x,
            row: cancel_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(
        ui.overlays.is_empty(),
        "clicking Cancel must close EventForm"
    );
    assert!(
        app.calendar_events.is_empty(),
        "clicking Cancel must never create an event"
    );
}

#[test]
fn sidebar_calendar_today_and_tasks_pills_never_toggle_mail_unread() {
    use crate::ui::action::Action;
    use crate::ui::app::CalendarRangeFilter;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();

    // Calendar tab: [Today] pill jumps to Today and does NOT touch mail_unread_only
    ui.active_nav_tab = TAB_CALENDAR;
    ui.cal_range = CalendarRangeFilter::AllUpcoming;
    ui.mail_unread_only = false;
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let today_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::CalendarToday))
        .expect("[Today] pill registered as CalendarToday");
    action::dispatch(
        Action::Click {
            column: today_r.x,
            row: today_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.cal_range, CalendarRangeFilter::Today);
    assert!(!ui.mail_unread_only);

    // Tasks tab: [Tasks] pill toggles todo_hide_completed and does NOT touch mail_unread_only
    ui.active_nav_tab = TAB_TASKS;
    ui.todo_hide_completed = false;
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let tasks_r = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::TodoFilterToggle))
        .expect("[Tasks] pill registered as TodoFilterToggle");
    action::dispatch(
        Action::Click {
            column: tasks_r.x,
            row: tasks_r.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.todo_hide_completed);
    assert!(!ui.mail_unread_only);
}

#[test]
fn fullscreen_reader_clears_stale_list_area_and_pane_clicks_focus_panes() {
    use crate::ui::action::Action;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    app.mail_messages = vec![
        sample_mail_msg("m1", "Long email", "2026-11-25T10:00:00Z"),
        sample_mail_msg("m2", "Second email", "2026-11-25T09:00:00Z"),
    ];
    app.mail_messages[0].body_plain = (0..60)
        .map(|i| format!("Paragraph line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.active_mail_id = Some("m1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    // First draw Wide (populates mail_list_scroll.area)
    let mut wide = Terminal::new(TestBackend::new(140, 32)).unwrap();
    wide.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert!(ui.mail_list_scroll.area.height > 0);
    let reader_area = ui.mail_read_scroll.area;
    let list_area = ui.mail_list_scroll.area;
    let nav_area = ui.nav_area;

    // Clicking inside Reading pane focuses Focus::Reader; empty List/Nav focus List/Nav
    ui.set_focus(Focus::List);
    action::dispatch(
        Action::Click {
            column: reader_area.x + 2,
            row: reader_area.bottom().saturating_sub(1),
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus(), Focus::Reader);

    action::dispatch(
        Action::Click {
            column: nav_area.x + 1,
            row: nav_area.bottom().saturating_sub(1),
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus(), Focus::Nav);

    action::dispatch(
        Action::Click {
            column: list_area.x + 1,
            row: list_area.bottom().saturating_sub(1),
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus(), Focus::List);

    // Switch to Medium fullscreen -> plan.list is None -> stale mail_list_scroll.area MUST be cleared!
    ui.medium_reader_fullscreen = true;
    let mut medium = Terminal::new(TestBackend::new(100, 24)).unwrap();
    medium
        .draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.mail_list_scroll.area, Rect::default());
    assert!(ui.mail_read_scroll.area.height > 0);

    // Wheel scroll over upper reader area scrolls mail_read_scroll instead of changing mail list selection
    let rx = ui.mail_read_scroll.area.x + 2;
    let ry = ui.mail_read_scroll.area.y + 1;
    action::dispatch(
        Action::MouseScroll {
            delta: 3,
            column: rx,
            row: ry,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_mail_id.as_deref(), Some("m1"));
    assert!(ui.mail_read_scroll.offset > 0);
}

#[test]
fn overlay_scroll_windowing_for_settings_context_menu_event_form_help_and_compose() {
    use crate::ui::action::Action;
    use crate::ui::overlays::context_menu::ContextTarget;
    use crate::ui::overlays::event_form::EventFormOverlay;
    use crate::ui::overlays::mail_compose::MailComposeOverlay;
    use crate::ui::overlays::settings::SettingsState;
    use crate::ui::overlays::Overlay;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut short = Terminal::new(TestBackend::new(80, 9)).unwrap();

    // Settings scroll window keeps item 11 visible & clickable in short terminal
    let settings = SettingsState { selected: 11 };
    ui.push_overlay(Overlay::Settings(settings));
    short
        .draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert!(ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: 11 })
        .is_some());
    ui.close_top_overlay();

    // ContextMenu scroll window keeps last item visible & clickable in short terminal
    let mut menu = app.build_context_menu(ContextTarget::Global, (0, 0));
    let last_idx = menu.items.len() - 1;
    menu.selected = last_idx;
    ui.push_overlay(Overlay::ContextMenu(menu));
    short
        .draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert!(ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: last_idx })
        .is_some());
    ui.close_top_overlay();

    // EventForm scroll window keeps field 6 visible + buttons pinned at bottom in short terminal
    let mut form = EventFormOverlay::new();
    form.field = 6;
    ui.push_overlay(Overlay::EventForm(form));
    short
        .draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
    assert!(ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: 6 })
        .is_some());
    assert!(ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::EventFormCancel))
        .is_some());
    ui.close_top_overlay();

    // HelpOverlay scrolls down with MouseScroll in short terminal
    ui.push_overlay(Overlay::help());
    short
        .draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
    action::dispatch(
        Action::MouseScroll {
            delta: 3,
            column: 10,
            row: 4,
        },
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::Help(h)) = ui.overlays.last() {
        assert!(h.max_scroll > 0);
        assert!(h.scroll > 0);
    } else {
        panic!("expected Help overlay");
    }
    ui.close_top_overlay();

    // MailComposeOverlay body scrolls up with MouseScroll
    let mut compose = MailComposeOverlay::new();
    compose.field = 4;
    compose.body.load_text(
        &(0..30)
            .map(|i| format!("Compose line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    ui.push_overlay(Overlay::mail_compose(compose));
    let mut medium = Terminal::new(TestBackend::new(80, 18)).unwrap();
    medium
        .draw(|f| {
            let _ = draw(f, &mut app, &mut ui);
        })
        .unwrap();
    let before_off = match ui.overlays.last() {
        Some(Overlay::MailCompose(c)) => c.body.scroll_offset,
        _ => unreachable!(),
    };
    assert!(before_off > 0);
    action::dispatch(
        Action::MouseScroll {
            delta: -3,
            column: 20,
            row: 10,
        },
        &mut app,
        &mut ui,
    );
    let after_off = match ui.overlays.last() {
        Some(Overlay::MailCompose(c)) => c.body.scroll_offset,
        _ => unreachable!(),
    };
    assert!(
        after_off < before_off,
        "compose body wheel-up must scroll offset up"
    );
}

#[test]
fn theme_picker_mouse_hover_filter_preview_confirm_and_cancel() {
    use crate::ui::action::Action;
    use crate::ui::overlays::{Overlay, OverlayKind};
    use ratatui::{backend::TestBackend, Terminal};

    let _lock = crate::config::TEST_ENV_LOCK.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let dir_str = dir.path().to_string_lossy().to_string();
    let _env = crate::config::EnvVarGuard::set(&[
        ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
        ("NO_COLOR", None),
    ]);

    let (mut app, mut ui) = make_ui_test_harness();
    let orig_theme = ui.theme.clone();
    let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();

    action::dispatch(
        Action::OpenOverlay(OverlayKind::ThemePicker),
        &mut app,
        &mut ui,
    );
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert!(
        ui.theme_picker_layout.row_rects.len() >= 2,
        "expected at least 2 theme rows in ThemePickerLayout"
    );

    // Hover over second visible row updates theme_picker_hover
    let (target_idx, target_rect) = ui.theme_picker_layout.row_rects[1];
    assert!(action::handle_mouse_move(
        target_rect.x + 1,
        target_rect.y,
        &mut ui
    ));
    assert_eq!(ui.theme_picker_hover, Some(target_idx));

    // Clicking the filter bar activates typing mode
    let filter_r = ui.theme_picker_layout.filter_area;
    action::dispatch(
        Action::Click {
            column: filter_r.x + 1,
            row: filter_r.y,
        },
        &mut app,
        &mut ui,
    );
    match ui.overlays.last() {
        Some(Overlay::ThemePicker(p)) => assert!(p.filter_active),
        other => panic!("expected ThemePicker overlay, got {other:?}"),
    }

    // Single-clicking an unselected row live-previews that theme
    let other_row = ui
        .theme_picker_layout
        .row_rects
        .iter()
        .copied()
        .find(|(idx, _)| match ui.overlays.last() {
            Some(Overlay::ThemePicker(p)) => p.selected != *idx,
            _ => false,
        })
        .expect("expected at least one unselected theme row");
    action::dispatch(
        Action::Click {
            column: other_row.1.x + 1,
            row: other_row.1.y,
        },
        &mut app,
        &mut ui,
    );
    match ui.overlays.last() {
        Some(Overlay::ThemePicker(p)) => assert_eq!(p.selected, other_row.0),
        other => panic!("expected ThemePicker still open after first click, got {other:?}"),
    }

    // Clicking outside modal cancels and reverts to the original theme
    action::dispatch(Action::Click { column: 0, row: 0 }, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert_eq!(ui.theme.bg_canvas, orig_theme.bg_canvas);
    assert_eq!(ui.theme_picker_hover, None);

    // Re-open, click a row to preview, then click same selected row to confirm
    action::dispatch(
        Action::OpenOverlay(OverlayKind::ThemePicker),
        &mut app,
        &mut ui,
    );
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let pick_row = ui
        .theme_picker_layout
        .row_rects
        .iter()
        .copied()
        .find(|(idx, _)| match ui.overlays.last() {
            Some(Overlay::ThemePicker(p)) => p.selected != *idx,
            _ => false,
        })
        .expect("expected unselected row");
    action::dispatch(
        Action::Click {
            column: pick_row.1.x + 1,
            row: pick_row.1.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
    action::dispatch(
        Action::Click {
            column: pick_row.1.x + 1,
            row: pick_row.1.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(
        ui.overlays.is_empty(),
        "clicking selected theme row must confirm and close modal"
    );
    assert!(ui.active_theme_name.is_some());
}

#[test]
fn image_preview_toolbar_mouse_pills_drive_navigation_zoom_and_protocol() {
    use crate::models::MailAttachment;
    use crate::ui::action::Action;
    use crate::ui::overlays::image_preview::ImagePreviewOverlay;
    use crate::ui::overlays::Overlay;
    use ratatui::{backend::TestBackend, Terminal};

    let _lock = crate::config::TEST_ENV_LOCK.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let dir_str = dir.path().to_string_lossy().to_string();
    let _env = crate::config::EnvVarGuard::set(&[
        ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
        ("NO_COLOR", None),
    ]);

    let (mut app, mut ui) = make_ui_test_harness();
    let mut msg = sample_mail_msg("img-1", "Screenshots", "2026-11-25T10:00:00Z");
    msg.attachments = vec![
        MailAttachment {
            id: "a1".into(),
            name: "one.png".into(),
            content_type: "image/png".into(),
            size: 100,
            is_inline: false,
            content_id: None,
            content_bytes_b64: None,
        },
        MailAttachment {
            id: "a2".into(),
            name: "two.png".into(),
            content_type: "image/png".into(),
            size: 100,
            is_inline: false,
            content_id: None,
            content_bytes_b64: None,
        },
    ];
    let overlay = ImagePreviewOverlay::from_mail_message(&msg, None).unwrap();
    ui.push_overlay(Overlay::ImagePreview(overlay));

    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();

    for btn in [
        ButtonId::ImgPrev,
        ButtonId::ImgNext,
        ButtonId::ImgZoomOut,
        ButtonId::ImgZoomIn,
        ButtonId::ImgZoomFit,
        ButtonId::ImgProtocol,
    ] {
        assert!(
            ui.hitmap.region_of(HitTarget::Button(btn)).is_some(),
            "expected ImagePreview toolbar pill {btn:?} in hitmap"
        );
    }

    let click_btn = |btn: ButtonId, app: &mut AppState, ui: &mut UiState| {
        let r = ui
            .hitmap
            .region_of(HitTarget::Button(btn))
            .expect("pill region");
        action::dispatch(
            Action::Click {
                column: r.x,
                row: r.y,
            },
            app,
            ui,
        );
    };

    click_btn(ButtonId::ImgNext, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ImagePreview(p)) if p.index == 1
    ));
    click_btn(ButtonId::ImgPrev, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ImagePreview(p)) if p.index == 0
    ));

    click_btn(ButtonId::ImgZoomIn, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ImagePreview(p)) if p.zoom_pct == 125
    ));
    click_btn(ButtonId::ImgZoomIn, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ImagePreview(p)) if p.zoom_pct == 150
    ));
    click_btn(ButtonId::ImgZoomFit, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ImagePreview(p)) if p.zoom_pct == 100
    ));
    click_btn(ButtonId::ImgZoomOut, &mut app, &mut ui);
    assert!(matches!(
        ui.overlays.last(),
        Some(Overlay::ImagePreview(p)) if p.zoom_pct == 75
    ));

    let prev_proto = ui.graphics_caps.protocol;
    click_btn(ButtonId::ImgProtocol, &mut app, &mut ui);
    assert_ne!(ui.graphics_caps.protocol, prev_proto);
}

#[test]
fn drag_selection_persists_until_explicit_copy_or_esc() {
    use crate::ui::action::Action;
    use crate::ui::event::resolve_key_with_leader;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut msg = sample_mail_msg("sel-1", "Hello Drag Selection", "2026-11-25T10:00:00Z");
    msg.body_html = "<p>Copy this exact phrase from the reader</p>".into();
    msg.body_plain = "Copy this exact phrase from the reader".into();
    app.mail_messages = vec![msg];
    app.active_mail_id = Some("sel-1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let reader = ui.mail_read_scroll.area;
    assert!(reader.width >= 20 && reader.height >= 4);

    // Press inside reader -> enters Pending
    let start_col = reader.x + 2;
    let start_row = reader.y;
    action::dispatch(
        Action::Click {
            column: start_col,
            row: start_row,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_pending());

    // 1-cell jitter stays Pending
    action::dispatch(
        Action::MouseDrag {
            column: start_col + 1,
            row: start_row,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_pending());

    // Drag >= 2 cells activates selection and renders REVERSED highlight
    let end_col = start_col + 12;
    action::dispatch(
        Action::MouseDrag {
            column: end_col,
            row: start_row,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());

    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let reversed = |term: &Terminal<TestBackend>, x: u16, y: u16| {
        term.backend().buffer()[(x, y)]
            .modifier
            .contains(Modifier::REVERSED)
    };
    assert!(
        reversed(&term, start_col, start_row),
        "expected REVERSED selection highlight on dragged cells"
    );

    // Release commits the selection: the highlight stays and nothing is auto-copied.
    action::dispatch(
        Action::MouseUp {
            column: end_col,
            row: start_row,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.has_selection());
    assert!(ui.osc52_pending.is_none(), "mouse-up must not auto-copy");
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert!(
        reversed(&term, start_col, start_row),
        "committed selection must stay highlighted after release"
    );
    assert!(ui
        .drag_selection
        .selected_text()
        .is_some_and(|t| !t.is_empty()));

    // Ctrl+C copies (clipboard + OSC 52 + toast) instead of quitting.
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let act = resolve_key_with_leader(ctrl_c, &mut ui);
    assert_eq!(act, Some(Action::CopySelection));
    assert!(
        !action::dispatch(act.unwrap(), &mut app, &mut ui),
        "Ctrl+C with a selection must not quit"
    );
    let osc52 = ui.osc52_pending.take().expect("expected OSC 52 sequence");
    assert!(
        osc52.contains("]52;c;"),
        "unexpected OSC 52 payload: {osc52}"
    );
    let toast_msg = ui
        .toasts
        .current()
        .map(|t| t.message.as_str())
        .unwrap_or("");
    assert!(
        toast_msg.starts_with("Copied selection ("),
        "unexpected toast: {toast_msg}"
    );
    assert!(
        ui.drag_selection.has_selection(),
        "copy keeps the selection"
    );

    // `y` copies as well while browsing.
    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
    let act = resolve_key_with_leader(y, &mut ui);
    assert_eq!(act, Some(Action::CopySelection));
    action::dispatch(act.unwrap(), &mut app, &mut ui);
    assert!(ui.osc52_pending.take().is_some());

    // Esc clears the selection (consumed) and the highlight disappears.
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(resolve_key_with_leader(esc, &mut ui), Some(Action::Noop));
    assert!(!ui.drag_selection.has_selection());
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert!(!reversed(&term, start_col, start_row));

    // Without a selection the keys keep their normal bindings.
    assert_eq!(resolve_key_with_leader(ctrl_c, &mut ui), Some(Action::Quit));
    assert_ne!(
        resolve_key_with_leader(y, &mut ui),
        Some(Action::CopySelection)
    );
}

#[test]
fn drag_selection_copies_offscreen_rows_and_clears_on_click_or_navigation() {
    use crate::ui::action::Action;
    use ratatui::{backend::TestBackend, Terminal};

    fn redraw(term: &mut Terminal<TestBackend>, app: &mut AppState, ui: &mut UiState) {
        term.draw(|f| {
            let _ = draw(f, app, ui);
        })
        .unwrap();
    }
    fn mouse(act: Action, app: &mut AppState, ui: &mut UiState) {
        action::dispatch(act, app, ui);
    }

    let (mut app, mut ui) = make_ui_test_harness();
    let rows: Vec<String> = (0..80).map(|i| format!("Row {i:02} alpha")).collect();
    let mut msg = sample_mail_msg("scroll-1", "Long scrolling body", "2026-11-25T10:00:00Z");
    msg.body_html = rows.iter().map(|r| format!("<p>{r}</p>")).collect();
    msg.body_plain = rows.join("\n");
    let older = sample_mail_msg("scroll-2", "Older message", "2026-11-24T10:00:00Z");
    app.mail_messages = vec![msg, older];
    app.active_mail_id = Some("scroll-1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    redraw(&mut term, &mut app, &mut ui);
    let reader = ui.mail_read_scroll.area;
    let ascii_row = |term: &Terminal<TestBackend>, y: u16| -> String {
        (reader.x..reader.right())
            .map(|x| {
                let sym = term.backend().buffer()[(x, y)].symbol();
                if sym.len() == 1 {
                    sym.chars().next().unwrap_or(' ')
                } else {
                    '?'
                }
            })
            .collect()
    };
    let (x0, y0) = (reader.y..reader.bottom())
        .find_map(|y| {
            ascii_row(&term, y)
                .find("Row 00 alpha")
                .map(|c| (reader.x + c as u16, y))
        })
        .expect("first body row visible");

    // Drag from "Row 00" and keep dragging below the reader: each step auto-scrolls it.
    mouse(
        Action::Click {
            column: x0,
            row: y0,
        },
        &mut app,
        &mut ui,
    );
    mouse(
        Action::MouseDrag {
            column: x0 + 4,
            row: y0,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    for _ in 0..reader.height + 6 {
        let below = reader.bottom();
        mouse(
            Action::MouseDrag {
                column: x0 + 5,
                row: below,
            },
            &mut app,
            &mut ui,
        );
        redraw(&mut term, &mut app, &mut ui);
    }
    let offset = ui.mail_read_scroll.offset;
    assert!(
        offset > usize::from(y0 - reader.y),
        "edge drag must scroll the first selected row offscreen (offset {offset})"
    );
    let last_row = reader.bottom() - 1;
    mouse(
        Action::MouseUp {
            column: x0 + 5,
            row: last_row,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.has_selection());

    // Copy includes the rows that scrolled offscreen during the drag.
    let copied = ui.drag_selection.selected_text().expect("selected text");
    assert_eq!(copied.lines().next(), Some("Row 00 alpha"));
    assert!(copied.contains("Row 01 alpha"));
    assert!(copied.lines().count() > usize::from(reader.height));
    mouse(Action::CopySelection, &mut app, &mut ui);
    let in_tmux = std::env::var_os("TMUX").is_some();
    assert_eq!(
        ui.osc52_pending.take(),
        Some(bitefoundry_tui_mouse::encode_osc52_with_tmux(
            &copied, in_tmux
        ))
    );

    // Scrolling back projects the committed highlight onto the anchor row again.
    redraw(&mut term, &mut app, &mut ui);
    assert!(term.backend().buffer()[(x0, last_row)]
        .modifier
        .contains(Modifier::REVERSED));
    ui.mail_read_scroll.offset = 0;
    redraw(&mut term, &mut app, &mut ui);
    assert!(term.backend().buffer()[(x0, y0)]
        .modifier
        .contains(Modifier::REVERSED));

    // A plain click clears the committed selection.
    mouse(
        Action::Click {
            column: x0,
            row: y0,
        },
        &mut app,
        &mut ui,
    );
    mouse(
        Action::MouseUp {
            column: x0,
            row: y0,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.drag_selection.has_selection());

    // Switching message (or tab) clears it; focus changes alone keep it.
    let select = |app: &mut AppState, ui: &mut UiState| {
        mouse(
            Action::Click {
                column: x0,
                row: y0,
            },
            app,
            ui,
        );
        mouse(
            Action::MouseDrag {
                column: x0 + 6,
                row: y0,
            },
            app,
            ui,
        );
        mouse(
            Action::MouseUp {
                column: x0 + 6,
                row: y0,
            },
            app,
            ui,
        );
        assert!(ui.drag_selection.has_selection());
    };
    select(&mut app, &mut ui);
    mouse(Action::Focus(Focus::List), &mut app, &mut ui);
    assert!(ui.drag_selection.has_selection());
    mouse(Action::MoveDown, &mut app, &mut ui);
    assert_eq!(app.active_mail_id.as_deref(), Some("scroll-2"));
    assert!(!ui.drag_selection.has_selection());

    mouse(Action::MoveUp, &mut app, &mut ui);
    redraw(&mut term, &mut app, &mut ui);
    select(&mut app, &mut ui);
    mouse(Action::SelectNavTab(TAB_CALENDAR), &mut app, &mut ui);
    assert!(!ui.drag_selection.has_selection());
}

#[test]
fn mail_read_modes_distinguish_preview_from_open() {
    use crate::{config::MarkReadMode, ui::action::Action};
    use ratatui::{backend::TestBackend, Terminal};

    for mode in [
        MarkReadMode::OnOpen,
        MarkReadMode::Manual,
        MarkReadMode::Immediate,
    ] {
        for double_click in [false, true] {
            let (mut app, mut ui) = make_ui_test_harness();
            assert_eq!(app.config.mark_read_mode, MarkReadMode::OnOpen);
            app.config.mark_read_mode = mode;
            app.mail_messages = vec![
                sample_mail_msg("m1", "First", "2026-11-25T10:00:00Z"),
                sample_mail_msg("m2", "Second", "2026-11-25T09:00:00Z"),
            ];
            ui.active_nav_tab = TAB_MAIL;
            ui.set_focus(Focus::List);
            let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
            term.draw(|f| {
                let _ = draw(f, &mut app, &mut ui);
            })
            .unwrap();
            let row = ui.hitmap.region_of(HitTarget::ListItem(0)).unwrap();
            let click = Action::Click {
                column: row.x + 2,
                row: row.y,
            };
            action::dispatch(click.clone(), &mut app, &mut ui);
            assert_eq!(
                app.active_mail().unwrap().is_read,
                mode == MarkReadMode::Immediate
            );
            assert_eq!(ui.focus(), Focus::List);
            if double_click {
                action::dispatch(click, &mut app, &mut ui);
            } else {
                let first = app.active_mail_id.clone();
                action::dispatch(Action::MoveDown, &mut app, &mut ui);
                assert_ne!(app.active_mail_id, first);
                assert_eq!(
                    app.active_mail().unwrap().is_read,
                    mode == MarkReadMode::Immediate
                );
                action::dispatch(Action::Activate, &mut app, &mut ui);
            }
            assert_eq!(ui.focus(), Focus::Reader);
            assert_eq!(
                app.active_mail().unwrap().is_read,
                mode != MarkReadMode::Manual
            );
        }
    }
}

#[tokio::test]
async fn reader_queues_embedded_images_only_by_default() {
    use ratatui::{backend::TestBackend, Terminal};
    let (mut app, mut ui) = make_ui_test_harness();
    let mut msg = sample_mail_msg("msg", "Pictures", "2026-11-25T10:00:00Z");
    msg.body_html =
        r#"<img src="https://cdn.example.com/photo.png"><img src="data:image/png;base64,AAAA">"#
            .into();
    app.set_active_mail_id(Some(msg.id.clone()));
    app.mail_messages = vec![msg];
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert_eq!(app.image_pending.len(), 1);
    assert!(app
        .image_pending
        .iter()
        .next()
        .unwrap()
        .contains("data:image/"));
}

#[test]
fn open_url_reports_unsupported_schemes() {
    use crate::ui::action::Action;
    let (mut app, mut ui) = make_ui_test_harness();
    for url in [
        "file:///C:/document.txt",
        r"\\server\share",
        "javascript:void(0)",
        "ms-settings:",
    ] {
        action::dispatch(Action::OpenUrl(url.into()), &mut app, &mut ui);
        assert!(ui
            .toasts
            .current()
            .unwrap()
            .message
            .contains("Unsupported URL"));
    }
}

#[test]
fn click_tracker_double_click_across_mail_calendar_tasks_and_file_picker() {
    use crate::models::{CalendarEvent, TodoList, TodoTask};
    use crate::ui::action::Action;
    use crate::ui::overlays::file_picker::FilePickerOverlay;
    use crate::ui::overlays::Overlay;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    app.mail_messages = vec![sample_mail_msg("m1", "Mail One", "2026-11-25T10:00:00Z")];
    app.active_mail_id = Some("m1".into());
    app.calendar_events = vec![CalendarEvent {
        id: "ev1".into(),
        subject: "Standup".into(),
        start_iso: "2026-11-25T09:00:00".into(),
        end_iso: "2026-11-25T09:30:00".into(),
        time_zone: "UTC".into(),
        ..Default::default()
    }];
    app.todo_lists = vec![TodoList {
        id: "tl1".into(),
        display_name: "Tasks".into(),
        wellknown_list_name: Some("defaultList".into()),
        is_owner: true,
        is_shared: false,
    }];
    app.active_todo_list_id = Some("tl1".into());
    app.todo_tasks = vec![TodoTask {
        etag: None,
        id: "tk1".into(),
        list_id: "tl1".into(),
        title: "Ship Wave M1".into(),
        status: "notStarted".into(),
        importance: "normal".into(),
        body_plain: None,
        due_date_iso: None,
        reminder_iso: None,
        completed_at: None,
        created_at: None,
        updated_at: None,
    }];

    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();

    // 1. Mail: single click keeps Focus::List, double click activates Focus::Reader
    ui.active_nav_tab = TAB_MAIL;
    ui.set_focus(Focus::List);
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let mail_row = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("mail row");
    ui.clicks.reset();
    action::dispatch(
        Action::Click {
            column: mail_row.x + 2,
            row: mail_row.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus(), Focus::List);
    action::dispatch(
        Action::Click {
            column: mail_row.x + 2,
            row: mail_row.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus(), Focus::Reader);

    // 2. Calendar: single click selects, double click focuses Focus::Reader
    ui.active_nav_tab = TAB_CALENDAR;
    ui.set_focus(Focus::List);
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let cal_row = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("calendar row");
    ui.clicks.reset();
    action::dispatch(
        Action::Click {
            column: cal_row.x + 2,
            row: cal_row.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus(), Focus::List);
    action::dispatch(
        Action::Click {
            column: cal_row.x + 2,
            row: cal_row.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.focus(), Focus::Reader);

    // 3. Tasks: single click selects without toggling, double click toggles completion
    ui.active_nav_tab = TAB_TASKS;
    ui.set_focus(Focus::List);
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let task_row = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("task row");
    ui.clicks.reset();
    // Click past the [ ] checkbox (which is at x+1..x+4) so we hit ListItem(0)
    let click_x = task_row.x + 8;
    action::dispatch(
        Action::Click {
            column: click_x,
            row: task_row.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(!app.todo_tasks[0].is_completed());
    action::dispatch(
        Action::Click {
            column: click_x,
            row: task_row.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(app.todo_tasks[0].is_completed());

    // 4. FilePicker: single click selects directory without descending, double click descends
    let root = tempfile::tempdir().unwrap();
    let sub = root.path().join("subdir");
    std::fs::create_dir(&sub).unwrap();
    ui.push_overlay(Overlay::FilePicker(FilePickerOverlay::new_in_dir(
        root.path().to_path_buf(),
    )));
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let fp_row = ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: 0 })
        .expect("file picker dir row");
    ui.clicks.reset();
    action::dispatch(
        Action::Click {
            column: fp_row.x + 2,
            row: fp_row.y,
        },
        &mut app,
        &mut ui,
    );
    match ui.overlays.last() {
        Some(Overlay::FilePicker(fp)) => assert_eq!(fp.current_dir, root.path()),
        other => panic!("expected FilePicker still in root, got {other:?}"),
    }
    action::dispatch(
        Action::Click {
            column: fp_row.x + 2,
            row: fp_row.y,
        },
        &mut app,
        &mut ui,
    );
    match ui.overlays.last() {
        Some(Overlay::FilePicker(fp)) => assert_eq!(fp.current_dir, sub),
        other => panic!("expected FilePicker descended into sub, got {other:?}"),
    }
}

#[test]
fn pane_divider_drag_resizes_nav_and_list_with_clamping() {
    use crate::ui::action::Action;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert_eq!(ui.nav_area.width, 24);
    assert_eq!(ui.mail_list_scroll.area.width, 42);

    // Drag Nav/List divider right by 6 columns
    let nav_div = ui
        .hitmap
        .region_of(HitTarget::PaneDivider(DividerId::NavList))
        .expect("NavList divider hit target");
    let start_x = nav_div.x;
    action::dispatch(
        Action::Click {
            column: start_x,
            row: nav_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.divider_drag.active_id(), Some(DividerId::NavList));
    action::dispatch(
        Action::MouseDrag {
            column: start_x + 6,
            row: nav_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.nav_width_override, Some(30));
    // Drag far left clamps to minimum 16
    action::dispatch(
        Action::MouseDrag {
            column: 0,
            row: nav_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.nav_width_override, Some(16));
    action::dispatch(
        Action::MouseUp {
            column: 0,
            row: nav_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.divider_drag.is_dragging());

    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert_eq!(ui.nav_area.width, 16);

    // Drag List/Reader divider wider by 8 columns
    let list_div = ui
        .hitmap
        .region_of(HitTarget::PaneDivider(DividerId::ListReader))
        .expect("ListReader divider hit target");
    let prev_list_w = ui.mail_list_scroll.area.width;
    action::dispatch(
        Action::Click {
            column: list_div.x,
            row: list_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.divider_drag.active_id(), Some(DividerId::ListReader));
    action::dispatch(
        Action::MouseDrag {
            column: list_div.x + 8,
            row: list_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    action::dispatch(
        Action::MouseUp {
            column: list_div.x + 8,
            row: list_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.list_width_override, Some(prev_list_w + 8));
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    assert_eq!(ui.mail_list_scroll.area.width, prev_list_w + 8);
}

#[test]
fn divider_hover_redraws_only_when_the_hovered_target_changes() {
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let div = ui
        .hitmap
        .region_of(HitTarget::PaneDivider(DividerId::NavList))
        .expect("NavList divider hit target");

    assert!(action::handle_mouse_move(div.x, div.y + 2, &mut ui));
    assert!(
        !action::handle_mouse_move(div.x, div.y + 3, &mut ui),
        "moving along the same divider must not redraw"
    );
    assert!(action::handle_mouse_move(
        div.right() + 3,
        div.y + 3,
        &mut ui
    ));
}

#[test]
fn scrollbar_track_click_and_thumb_drag_scroll_mail_reader() {
    use crate::ui::action::Action;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    let mut msg = sample_mail_msg("long-1", "Long Thread", "2026-11-25T10:00:00Z");
    msg.body_plain = (0..120)
        .map(|i| format!("Body paragraph line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    msg.body_html = String::new();
    app.mail_messages = vec![msg];
    app.active_mail_id = Some("long-1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();

    let (sb_rect, geom) = ui
        .hitmap
        .regions()
        .find_map(|(r, t)| match *t {
            HitTarget::Scrollbar {
                id: ScrollbarId::MailReader,
                geom,
            } => Some((*r, geom)),
            _ => None,
        })
        .expect("expected MailReader Scrollbar in hitmap");
    assert!(geom.is_scrollable());

    // Click track below thumb -> PageDown
    action::dispatch(
        Action::Click {
            column: sb_rect.x,
            row: sb_rect.bottom().saturating_sub(1),
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.mail_read_scroll.offset > 0);

    // Re-draw, grab thumb, drag to bottom, release
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let geom2 = ui
        .hitmap
        .regions()
        .find_map(|(_, t)| match *t {
            HitTarget::Scrollbar {
                id: ScrollbarId::MailReader,
                geom,
            } => Some(geom),
            _ => None,
        })
        .expect("expected updated MailReader Scrollbar");
    action::dispatch(
        Action::Click {
            column: geom2.track.x,
            row: geom2.thumb_top,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.scrollbar_drag.active_id(), Some(ScrollbarId::MailReader));
    action::dispatch(
        Action::MouseDrag {
            column: geom2.track.x,
            row: geom2.track.bottom().saturating_sub(1),
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.mail_read_scroll.offset, geom2.max_scroll());
    action::dispatch(
        Action::MouseUp {
            column: geom2.track.x,
            row: geom2.track.bottom().saturating_sub(1),
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.scrollbar_drag.is_dragging());
}

#[test]
fn alt_m_toggles_mouse_capture_and_clears_active_state() {
    use crate::ui::action::Action;
    use crate::ui::keymap::Keymap;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let map = Keymap::default_outlook();
    assert_eq!(
        map.resolve(
            Focus::List,
            KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)
        ),
        Some(Action::ToggleMouseCapture)
    );

    let (mut app, mut ui) = make_ui_test_harness();
    assert!(ui.hover.capture_enabled);
    ui.hover.set_coords(10, 10);
    action::dispatch(Action::ToggleMouseCapture, &mut app, &mut ui);
    assert!(!ui.hover.capture_enabled);
    assert_eq!(ui.hover.pos, None);
    assert!(ui.mouse_capture_sync_needed);

    ui.mouse_capture_sync_needed = false;
    action::dispatch(Action::ToggleMouseCapture, &mut app, &mut ui);
    assert!(ui.hover.capture_enabled);
    assert!(ui.mouse_capture_sync_needed);
}

fn setup_mail_drag_harness() -> (
    AppState,
    UiState,
    ratatui::Terminal<ratatui::backend::TestBackend>,
) {
    use crate::models::MailFolder;
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_ui_test_harness();
    ui.group_threads = false;
    let folders = vec![
        MailFolder {
            id: "f-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 2,
            total_item_count: 2,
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
        MailFolder {
            id: "f-trash".into(),
            display_name: "Deleted Items".into(),
            well_known_name: Some("deleteditems".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        },
        MailFolder {
            id: "f-projects".into(),
            display_name: "Projects".into(),
            well_known_name: None,
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 0,
        },
    ];
    app.storage.upsert_mail_folders(&folders).unwrap();
    app.mail_folders = folders;
    app.active_folder_id = "f-inbox".into();

    let mut m1 = sample_mail_msg("m-drag-1", "Q4 Roadmap", "2026-11-25T10:00:00Z");
    m1.folder_id = Some("f-inbox".into());
    let mut m2 = sample_mail_msg("m-drag-2", "Design Review", "2026-11-25T09:00:00Z");
    m2.folder_id = Some("f-inbox".into());
    app.storage
        .upsert_mail_messages(&[m1.clone(), m2.clone()])
        .unwrap();
    app.mail_messages = vec![m1, m2];
    app.active_mail_id = Some("m-drag-1".into());
    ui.mail_list_scroll.selected_idx = Some(0);

    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    (app, ui, term)
}

fn find_mail_folder_nav_rect(app: &AppState, ui: &UiState, target_folder_id: &str) -> Rect {
    let rows = crate::ui::nav_pane::build_nav_rows_cached(app, ui);
    let nav_idx = rows
        .iter()
        .position(|r| {
            matches!(
                r,
                crate::ui::nav_pane::NavRow::MailFolder { folder_id, .. }
                    if folder_id == target_folder_id
            )
        })
        .unwrap_or_else(|| panic!("expected NavRow for folder {target_folder_id}"));
    ui.hitmap
        .region_of(HitTarget::NavRow(nav_idx))
        .unwrap_or_else(|| panic!("expected HitTarget::NavRow({nav_idx}) for {target_folder_id}"))
}

#[test]
fn mail_drag_and_drop_moves_to_real_folders_and_renders_overlay() {
    use crate::ui::action::Action;

    let (mut app, mut ui, mut term) = setup_mail_drag_harness();

    // 1. Drag first mail item from Inbox onto custom folder "Projects"
    let mail_rect = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("mail row 0");
    let projects_rect = find_mail_folder_nav_rect(&app, &ui, "f-projects");

    action::dispatch(
        Action::Click {
            column: mail_rect.x + 2,
            row: mail_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_pending());
    assert!(!ui.drag_selection.is_pending());

    action::dispatch(
        Action::MouseDrag {
            column: projects_rect.x + 2,
            row: projects_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    let fb = ui
        .item_drag
        .active_feedback()
        .expect("valid drop feedback over Projects");
    assert!(fb.valid);
    assert_eq!(fb.label, "Projects");

    // Rendering during active drag paints ghost & drop indicator cleanly without panicking
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let frame_text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        frame_text.contains("Q4 Roadmap"),
        "expected drag ghost to include mail subject"
    );

    action::dispatch(
        Action::MouseUp {
            column: projects_rect.x + 2,
            row: projects_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(
        !app.mail_messages.iter().any(|m| m.id == "m-drag-1"),
        "moved message must be removed from Inbox list"
    );
    let stored = app
        .storage
        .get_mail_message("m-drag-1")
        .unwrap()
        .expect("moved message still in SQLite");
    assert_eq!(stored.folder_id.as_deref(), Some("f-projects"));
    assert_eq!(
        ui.toasts.current().map(|t| t.message.as_str()),
        Some("Moved to Projects")
    );

    // 2. Redraw and drag remaining mail item onto recoverable Trash ("Deleted Items")
    term.draw(|f| {
        let _ = draw(f, &mut app, &mut ui);
    })
    .unwrap();
    let next_mail_rect = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("remaining mail row");
    let trash_rect = find_mail_folder_nav_rect(&app, &ui, "f-trash");
    action::dispatch(
        Action::Click {
            column: next_mail_rect.x + 2,
            row: next_mail_rect.y,
        },
        &mut app,
        &mut ui,
    );
    action::dispatch(
        Action::MouseDrag {
            column: trash_rect.x + 2,
            row: trash_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.active_feedback().is_some_and(|fb| fb.valid));
    action::dispatch(
        Action::MouseUp {
            column: trash_rect.x + 2,
            row: trash_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let stored_trash = app
        .storage
        .get_mail_message("m-drag-2")
        .unwrap()
        .expect("trashed message still in SQLite");
    assert_eq!(stored_trash.folder_id.as_deref(), Some("f-trash"));
}

#[test]
fn mail_drag_and_drop_rejects_virtual_and_same_folders() {
    use crate::ui::action::Action;
    use crate::ui::nav_pane::{VIRTUAL_FLAGGED_FOLDER, VIRTUAL_UNREAD_FOLDER};

    let (mut app, mut ui, _term) = setup_mail_drag_harness();
    let mail_rect = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("mail row 0");

    for (target_id, expected_label) in [
        (VIRTUAL_UNREAD_FOLDER, "Virtual folder"),
        (VIRTUAL_FLAGGED_FOLDER, "Virtual folder"),
        ("f-inbox", "Already in folder"),
    ] {
        let target_rect = find_mail_folder_nav_rect(&app, &ui, target_id);
        ui.clicks.reset();
        action::dispatch(
            Action::Click {
                column: mail_rect.x + 2,
                row: mail_rect.y,
            },
            &mut app,
            &mut ui,
        );
        action::dispatch(
            Action::MouseDrag {
                column: target_rect.x + 2,
                row: target_rect.y,
            },
            &mut app,
            &mut ui,
        );
        let fb = ui
            .item_drag
            .active_feedback()
            .unwrap_or_else(|| panic!("expected invalid feedback over {target_id}"));
        assert!(!fb.valid, "{target_id} must be rejected");
        assert_eq!(fb.label, expected_label);

        action::dispatch(
            Action::MouseUp {
                column: target_rect.x + 2,
                row: target_rect.y,
            },
            &mut app,
            &mut ui,
        );
        assert!(ui.item_drag.is_idle());
        assert!(
            app.mail_messages.iter().any(|m| m.id == "m-drag-1"),
            "dropping on {target_id} must not move message"
        );
        let stored = app.storage.get_mail_message("m-drag-1").unwrap().unwrap();
        assert_eq!(stored.folder_id.as_deref(), Some("f-inbox"));
    }
}

#[test]
fn mail_drag_and_drop_cancels_on_esc_right_click_and_overlay() {
    use crate::ui::action::Action;
    use crate::ui::overlays::Overlay;

    let (mut app, mut ui, _term) = setup_mail_drag_harness();
    let mail_rect = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("mail row 0");
    let archive_rect = find_mail_folder_nav_rect(&app, &ui, "f-archive");

    // 1. Esc (Action::CloseOverlay) cancels active drag without moving
    action::dispatch(
        Action::Click {
            column: mail_rect.x + 2,
            row: mail_rect.y,
        },
        &mut app,
        &mut ui,
    );
    action::dispatch(
        Action::MouseDrag {
            column: archive_rect.x + 2,
            row: archive_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    action::dispatch(Action::CloseOverlay, &mut app, &mut ui);
    assert!(ui.item_drag.is_idle());
    action::dispatch(
        Action::MouseUp {
            column: archive_rect.x + 2,
            row: archive_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(app.mail_messages.iter().any(|m| m.id == "m-drag-1"));

    // 2. Right-click during active drag cancels drag without opening context menu
    ui.clicks.reset();
    action::dispatch(
        Action::Click {
            column: mail_rect.x + 2,
            row: mail_rect.y,
        },
        &mut app,
        &mut ui,
    );
    action::dispatch(
        Action::MouseDrag {
            column: archive_rect.x + 2,
            row: archive_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    action::dispatch(
        Action::OpenContextMenuAt {
            column: archive_rect.x + 2,
            row: archive_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.overlays.is_empty());

    // 3. Opening any overlay cancels active drag
    ui.clicks.reset();
    action::dispatch(
        Action::Click {
            column: mail_rect.x + 2,
            row: mail_rect.y,
        },
        &mut app,
        &mut ui,
    );
    action::dispatch(
        Action::MouseDrag {
            column: archive_rect.x + 2,
            row: archive_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    ui.push_overlay(Overlay::settings());
    assert!(ui.item_drag.is_idle());
    assert!(app.mail_messages.iter().any(|m| m.id == "m-drag-1"));
}

#[test]
fn mail_drag_preserves_reader_text_selection_and_alt_drag_selection() {
    use crate::ui::action::Action;

    let (mut app, mut ui, _term) = setup_mail_drag_harness();

    // 1. Mail reading pane text selection is completely unaffected
    let reader = ui.mail_read_scroll.area;
    action::dispatch(
        Action::Click {
            column: reader.x + 2,
            row: reader.y + 1,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.drag_selection.is_pending());
    action::dispatch(
        Action::MouseDrag {
            column: reader.x + 10,
            row: reader.y + 1,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    assert!(ui.item_drag.is_idle());
    action::dispatch(
        Action::MouseUp {
            column: reader.x + 10,
            row: reader.y + 1,
        },
        &mut app,
        &mut ui,
    );

    // 2. Alt+Drag on a mail list row uses DragSelectionState instead of item drag
    let mail_rect = ui
        .hitmap
        .region_of(HitTarget::ListItem(0))
        .expect("mail row 0");
    action::dispatch(
        Action::AltClick {
            column: mail_rect.x + 2,
            row: mail_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.drag_selection.is_pending());
    action::dispatch(
        Action::MouseDrag {
            column: mail_rect.x + 8,
            row: mail_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    assert!(ui.item_drag.is_idle());
}
