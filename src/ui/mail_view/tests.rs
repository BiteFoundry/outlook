use std::sync::Arc;

use bitefoundry_tui_chrome::FrameLruCache;
use ratatui::style::Style;
use rustc_hash::FxBuildHasher;
use unicode_width::UnicodeWidthStr;

use crate::{
    models::{
        EmailRecipient, EventRsvpAction, MailAttachment, MailMessage, MeetingRequestInfo, RichSpan,
        TextStyleFlags,
    },
    ui::{
        app::{AppState, Focus, MailListRow, UiState},
        hitmap::{ButtonId, HitMap, HitTarget},
        theme::Theme,
    },
};

use super::{
    body::render_table_block,
    cache::{
        MailMsgRenderKey, MAIL_MSG_RENDER_CACHE, MAIL_MSG_RENDER_CACHE_MAX, MAIL_READER_CACHE,
        MSG_FLAG_EXPANDED, RENDERED_MAIL_MESSAGES,
    },
    list::{format_compact_row, format_cozy_row_line1},
    *,
};

fn sample_mail(id: &str, conv_id: &str, body_html: &str) -> MailMessage {
    MailMessage {
        id: id.into(),
        internet_message_id: None,
        conversation_id: Some(conv_id.into()),
        folder_id: Some("inbox".into()),
        subject: "Quarterly Review".into(),
        from: Some(EmailRecipient {
            name: Some("Alice".into()),
            address: "alice@contoso.com".into(),
        }),
        to_recipients: vec![EmailRecipient {
            name: Some("Bob".into()),
            address: "bob@contoso.com".into(),
        }],
        cc_recipients: vec![],
        bcc_recipients: vec![],
        reply_to: vec![],
        received_at: "2026-11-19T09:00:00Z".into(),
        sent_at: None,
        last_modified_at: None,
        is_read: false,
        is_draft: false,
        flagged: true,
        importance: "high".into(),
        inference_classification: Some("focused".into()),
        has_attachments: false,
        body_loaded: true,
        preview: "Agenda".into(),
        body_html: body_html.into(),
        body_plain: String::new(),
        attachments: vec![],
        meeting_request: Some(MeetingRequestInfo {
            meeting_message_type: Some("meetingRequest".into()),
            event_id: Some("ev-1".into()),
            start_iso: Some("2026-11-19T14:00:00Z".into()),
            end_iso: Some("2026-11-19T15:00:00Z".into()),
            location: Some("Room 404".into()),
            online_meeting_url: Some("https://teams.microsoft.com/l/meetup-join/123".into()),
            response_status: None,
        }),
        web_link: None,
        ..Default::default()
    }
}

#[test]
fn renders_meeting_banner_table_and_folded_quoted_history() {
    let html = r#"
            <p>Hello team</p>
            <table><tr><th>Metric</th><th>Value</th></tr><tr><td>Users</td><td>42</td></tr></table>
            <div id="divRplyFwdMsg"><p>Previous email line 1</p><p>Previous email line 2</p></div>
        "#;
    let msg = sample_mail("m1", "c1", html);
    let theme = Theme::default();
    let expanded_threads = std::collections::HashSet::new();
    let mut expanded_quoted = std::collections::HashSet::new();

    let folded_lines = build_reader_lines(
        std::slice::from_ref(&msg),
        &expanded_threads,
        &expanded_quoted,
        &theme,
        80,
        None,
        (24, 8),
    );
    let folded_text: String = folded_lines
        .iter()
        .map(|l| {
            l.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    assert!(folded_text.contains("Meeting Invite"));
    assert!(folded_text.contains("[Accept (a)]"));
    assert!(folded_text.contains("[Join Online]"));
    assert!(folded_text.contains("Metric"));
    assert!(folded_text.contains("42"));
    assert!(folded_text.contains("▸ Quoted reply"));
    assert!(folded_text.contains("press q to expand"));
    assert!(!folded_text.contains("Previous email line 1"));

    // Expanding quoted history reveals nested lines
    expanded_quoted.insert(msg.id.clone());
    let expanded_lines = build_reader_lines(
        &[msg],
        &expanded_threads,
        &expanded_quoted,
        &theme,
        80,
        None,
        (24, 8),
    );
    let expanded_text: String = expanded_lines
        .iter()
        .map(|l| {
            l.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(expanded_text.contains("▾ Quoted reply"));
    assert!(expanded_text.contains("press q to collapse"));
    assert!(expanded_text.contains("Previous email line 1"));

    // Ensure RichBlock::Table renders cleanly directly as well
    let mut table_out = Vec::new();
    render_table_block(
        &mut table_out,
        &[vec![RichSpan {
            text: "Col".into(),
            style: TextStyleFlags::default(),
        }]],
        &[vec![vec![RichSpan::plain("Val")]]],
        "  ",
        40,
        &theme,
        false,
    );
    assert!(table_out.len() >= 4);
}

fn lines_to_text(lines: &[RenderedLine]) -> String {
    lines
        .iter()
        .map(|l| {
            l.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn headings_render_hierarchy_without_raw_markdown_hashes() {
    use ratatui::style::Modifier;

    let html = "<h1>Weekly Update</h1><h2>Agenda Items</h2><h3>Notes Section</h3><p>Body text</p>";
    let msg = sample_mail("hdg-1", "hdg-c1", html);
    let theme = Theme::default();
    let none = std::collections::HashSet::new();
    let lines = build_reader_lines(&[msg], &none, &none, &theme, 80, None, (24, 8));
    let text = lines_to_text(&lines);
    for heading in [
        "Weekly Update",
        "Agenda Items",
        "Notes Section",
        "Body text",
    ] {
        assert!(text.contains(heading), "missing {heading:?} in:\n{text}");
    }
    for line in text.lines() {
        let trimmed = line.trim_start();
        for raw in ["# ", "## ", "### "] {
            assert!(
                !trimmed.starts_with(raw),
                "raw heading prefix {raw:?} in {line:?}"
            );
        }
    }

    let span_of = |needle: &str| {
        lines
            .iter()
            .flat_map(|l| l.line.spans.iter())
            .find(|s| s.content.contains(needle))
            .map(|s| s.style)
            .unwrap_or_else(|| panic!("no span for {needle:?}"))
    };
    let (h1, h2, h3) = (
        span_of("Weekly Update"),
        span_of("Agenda Items"),
        span_of("Notes Section"),
    );
    assert!(h1
        .add_modifier
        .contains(Modifier::BOLD | Modifier::UNDERLINED));
    assert_eq!(h1.fg, theme.accent_style().fg);
    assert!(h2.add_modifier.contains(Modifier::BOLD));
    assert!(!h2.add_modifier.contains(Modifier::UNDERLINED));
    assert_eq!(h2.fg, theme.accent_style().fg);
    assert!(h3.add_modifier.contains(Modifier::BOLD));
    assert_ne!(h3.fg, theme.accent_style().fg);
}

#[test]
fn unhydrated_message_wraps_preview_and_shows_loading_indicator() {
    let mut msg = sample_mail("m-unhydrated", "c-unhydrated", "");
    msg.body_loaded = false;
    msg.meeting_request = None;
    msg.preview = "This is a long preview snippet from header-only sync that should wrap cleanly across lines rather than getting truncated.".into();
    msg.body_plain = msg.preview.clone();

    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();
    let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 44, None, (24, 8));
    let rendered = lines_to_text(&lines);

    assert!(rendered.contains("This is a long preview snippet"));
    assert!(rendered.contains("rather than getting"));
    assert!(rendered.contains("truncated."));
    assert!(rendered.contains("Loading full message…"));
}

#[test]
fn plain_text_body_wraps_long_ascii_and_cjk_without_truncation() {
    let ascii = "Please review https://example.com/very/long/path/to/the/quarterly/report and share feedback.";
    let wrapped_ascii = wrap_plain_text_line(ascii, 24);
    assert!(wrapped_ascii.len() >= 4);
    assert_eq!(wrapped_ascii[0], "Please review");
    assert!(wrapped_ascii.concat().contains("quarterly/report"));
    assert!(wrapped_ascii.last().unwrap().contains("feedback."));
    for w in &wrapped_ascii {
        assert!(UnicodeWidthStr::width(w.as_str()) <= 24);
    }

    let korean = "안녕하세요반갑습니다오늘오후세시에회의가있으니참석부탁드립니다감사합니다";
    let wrapped_ko = wrap_plain_text_line(korean, 16);
    assert!(wrapped_ko.len() >= 4);
    assert_eq!(wrapped_ko.concat(), korean);
    for w in &wrapped_ko {
        assert!(UnicodeWidthStr::width(w.as_str()) <= 16);
    }

    let mut msg = sample_mail("m-plain", "c-plain", "");
    msg.body_loaded = true;
    msg.meeting_request = None;
    msg.body_plain = format!("{ascii}\n{korean}");
    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();
    let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 32, None, (24, 8));
    let rendered = lines_to_text(&lines);

    let body_lines: Vec<&str> = rendered
        .lines()
        .skip_while(|l| !l.contains('─'))
        .skip(1)
        .collect();
    for line in &body_lines {
        assert!(
            UnicodeWidthStr::width(*line) <= 32,
            "rendered body line exceeded width 32: {line:?}"
        );
    }
    let cjk_lines: Vec<&str> = body_lines
        .iter()
        .copied()
        .filter(|l| l.chars().any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c)))
        .collect();
    assert!(
        cjk_lines.len() >= 2,
        "expected CJK run to wrap across multiple lines, got: {cjk_lines:?}"
    );
    let joined_body: String = body_lines.iter().map(|l| l.trim()).collect();
    let joined_cjk: String = cjk_lines.iter().map(|l| l.trim()).collect();

    assert!(rendered.contains("share feedback."));
    assert!(joined_body.contains("참석부탁드립니다감사합니다"));
    assert_eq!(joined_cjk, korean);
}

#[test]
fn html_body_falls_back_to_plain_when_blocks_are_empty_or_hidden() {
    let mut msg = sample_mail(
        "m-empty-html",
        "c-empty-html",
        r#"<div style="display:none">Hidden preheader</div>"#,
    );
    msg.meeting_request = None;
    msg.body_plain = "Fallback plain body text must still render.".into();

    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();
    let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 50, None, (24, 8));
    let rendered = lines_to_text(&lines);

    assert!(rendered.contains("Fallback plain body text must still render."));
}

#[test]
fn sent_and_drafts_rows_display_to_recipient_with_fallback() {
    let msg = sample_mail("m-sent", "c-sent", "<p>Hi</p>");
    let row = MailListRow {
        primary_msg_idx: 0,
        thread_msg_indices: vec![0],
        count: 1,
        unread_count: 0,
        any_flagged: false,
        any_attachments: false,
    };
    let theme = Theme::default();
    let cozy = format_cozy_row_line1(&msg, &row, 60, &theme, Style::default(), false, true);
    let cozy_str: String = cozy.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(cozy_str.contains("To: Bob"), "cozy row was: {cozy_str:?}");

    let compact = format_compact_row(&msg, &row, 60, &theme, Style::default(), false, true);
    let compact_str: String = compact.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        compact_str.contains("To: Bob"),
        "compact row was: {compact_str:?}"
    );

    // Non-sent folder falls back to sender
    let inbox_cozy = format_cozy_row_line1(&msg, &row, 60, &theme, Style::default(), false, false);
    let inbox_str: String = inbox_cozy
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(inbox_str.contains("Alice"));
    assert!(!inbox_str.contains("To: Bob"));
}

#[test]
fn show_link_urls_toggle_appends_href_for_named_links_without_duplicating_bare_urls() {
    let html = r#"<p>See <a href="https://docs.example.com/q4">Q4 Report</a> and <a href="https://bare.example.com">https://bare.example.com</a></p>"#;
    let mut msg = sample_mail("m-href", "c-href", html);
    msg.meeting_request = None;
    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();

    let hidden = build_reader_lines_with_opts(
        &[msg.clone()],
        &expanded,
        &expanded,
        &theme,
        100,
        None,
        (24, 8),
        false,
    );
    let hidden_text = lines_to_text(&hidden);
    assert!(hidden_text.contains("Q4 Report"));
    assert!(!hidden_text.contains("(https://docs.example.com/q4)"));

    let shown = build_reader_lines_with_opts(
        &[msg],
        &expanded,
        &expanded,
        &theme,
        100,
        None,
        (24, 8),
        true,
    );
    let shown_text = lines_to_text(&shown);
    assert!(
        shown_text.contains("Q4 Report (https://docs.example.com/q4)"),
        "expected inline href on named link, got:\n{shown_text}"
    );
    assert!(
        !shown_text.contains("(https://bare.example.com)"),
        "bare URL should not be duplicated in parens, got:\n{shown_text}"
    );
}

fn make_reader_test_app() -> (AppState, UiState) {
    let cfg = crate::config::AppConfig::default();
    let auth = crate::auth::AuthManager::new(cfg.clone()).unwrap();
    let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = crate::storage::Storage::open_in_memory().unwrap();
    let (focus_tx, _) = tokio::sync::watch::channel(crate::sync::FocusTarget::default());
    let (cmd_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let sync_ctrl = crate::sync::SyncController::from_channels(focus_tx, cmd_tx);
    let (ui_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let ui = UiState::from_config(&cfg);
    (app, ui)
}

fn render_reader_text(app: &mut AppState, ui: &mut UiState) -> (String, HitMap) {
    use ratatui::{backend::TestBackend, Terminal};

    let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
    let mut hitmap = HitMap::default();
    terminal
        .draw(|f| draw_reader(f, f.area(), app, ui, &mut hitmap))
        .unwrap();
    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            text.push_str(buf[(x, y)].symbol());
        }
        text.push('\n');
    }
    (text, hitmap)
}

#[test]
fn reader_and_list_render_summaries_with_lazy_loaded_expanded_thread() {
    let (mut app, mut ui) = make_reader_test_app();
    ui.group_threads = true;

    app.storage
        .upsert_mail_folders(&[crate::models::MailFolder {
            id: "f-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 1,
            total_item_count: 2,
        }])
        .unwrap();

    let mut older = sample_mail("m-old", "conv-1", "<p>OLDER_LAZY_BODY_TOKEN</p>");
    older.folder_id = Some("f-inbox".into());
    older.received_at = "2026-11-19T08:00:00Z".into();
    older.preview = "Older collapsed preview".into();
    older.meeting_request = None;

    let mut newer = sample_mail("m-new", "conv-1", "<p>NEWER_LAZY_BODY_TOKEN</p>");
    newer.folder_id = Some("f-inbox".into());
    newer.received_at = "2026-11-19T10:00:00Z".into();
    newer.preview = "Newer preview".into();
    newer.meeting_request = None;

    app.storage.upsert_mail_messages(&[older, newer]).unwrap();
    app.select_mail_folder(&mut ui, "f-inbox".into());
    assert!(app.mail_messages.iter().all(|m| m.body_html.is_empty()));

    let (collapsed, _) = render_reader_text(&mut app, &mut ui);
    assert!(collapsed.contains("NEWER_LAZY_BODY_TOKEN"));
    assert!(collapsed.contains("Older collapsed preview"));
    assert!(!collapsed.contains("OLDER_LAZY_BODY_TOKEN"));

    // Expanding older thread item lazily loads and renders its body
    app.expanded_thread_ids.insert("m-old".into());
    let (expanded, _) = render_reader_text(&mut app, &mut ui);
    assert!(expanded.contains("NEWER_LAZY_BODY_TOKEN"));
    assert!(expanded.contains("OLDER_LAZY_BODY_TOKEN"));
}

#[test]
fn search_jump_to_older_thread_message_opens_it_and_e_toggles_older_items() {
    use crate::models::MailSearchHit;
    use crate::ui::action::{dispatch, Action};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui) = make_reader_test_app();
    ui.group_threads = true;
    ui.inline_images = false;
    app.storage
        .upsert_mail_folders(&[crate::models::MailFolder {
            id: "f-inbox".into(),
            display_name: "Inbox".into(),
            well_known_name: Some("inbox".into()),
            parent_folder_id: None,
            child_folder_count: 0,
            unread_item_count: 0,
            total_item_count: 3,
        }])
        .unwrap();
    let mail = |id: &str, hour: u32, token: &str| {
        let mut m = sample_mail(id, "conv-jump", &format!("<p>{token}</p>"));
        m.folder_id = Some("f-inbox".into());
        m.received_at = format!("2026-11-19T{hour:02}:00:00Z");
        m.preview = format!("{id} preview");
        m.meeting_request = None;
        m
    };
    app.storage
        .upsert_mail_messages(&[
            mail("m-a", 8, "ALPHA_BODY_TOKEN"),
            mail("m-b", 9, "BRAVO_BODY_TOKEN"),
            mail("m-c", 10, "CHARLIE_BODY_TOKEN"),
        ])
        .unwrap();
    app.search_results = vec![MailSearchHit {
        id: "m-a".into(),
        conversation_id: Some("conv-jump".into()),
        folder_id: Some("f-inbox".into()),
        subject: "Quarterly Review".into(),
        from_display: "Alice".into(),
        received_at: "2026-11-19T08:00:00Z".into(),
        snippet: "ALPHA".into(),
        has_attachments: false,
        is_read: false,
        flagged: false,
    }];

    // Jumping to the oldest message of the thread opens it even though it is not the newest.
    dispatch(Action::JumpToSearchHit(0), &mut app, &mut ui);
    assert_eq!(app.active_mail_id.as_deref(), Some("m-a"));
    assert_eq!(ui.focus(), Focus::Reader);
    let (jumped, _) = render_reader_text(&mut app, &mut ui);
    assert!(
        jumped.contains("ALPHA_BODY_TOKEN"),
        "search hit must render expanded:\n{jumped}"
    );
    assert!(jumped.contains("CHARLIE_BODY_TOKEN"));
    assert!(!jumped.contains("BRAVO_BODY_TOKEN"));
    assert!(
        jumped.contains("▸ Alice"),
        "other older item stays a collapsed header"
    );

    // `E` in the reader expands every collapsed older item; open ones show a `▾` fold marker.
    let press_e = |app: &mut AppState, ui: &mut UiState| {
        let action = ui
            .keymap
            .resolve_for_tab(
                Focus::Reader,
                ui.active_nav_tab,
                KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT),
            )
            .expect("E is bound in the reader");
        assert_eq!(action, Action::ToggleThreadMessages);
        dispatch(action, app, ui);
    };
    press_e(&mut app, &mut ui);
    let (expanded, _) = render_reader_text(&mut app, &mut ui);
    assert!(expanded.contains("ALPHA_BODY_TOKEN"));
    assert!(
        expanded.contains("BRAVO_BODY_TOKEN"),
        "E must expand collapsed items:\n{expanded}"
    );
    assert!(expanded.contains("CHARLIE_BODY_TOKEN"));
    assert!(expanded.contains("▾ From: Alice"));

    // `E` again folds the older items back, but the selected message stays open.
    press_e(&mut app, &mut ui);
    let (folded, _) = render_reader_text(&mut app, &mut ui);
    assert!(folded.contains("ALPHA_BODY_TOKEN"));
    assert!(!folded.contains("BRAVO_BODY_TOKEN"));
    assert!(folded.contains("CHARLIE_BODY_TOKEN"));
}

#[test]
fn leaving_mail_keeps_the_layout_reused_on_return_at_the_same_scroll_offset() {
    use crate::ui::{
        action::{dispatch, Action},
        nav_pane::{TAB_CALENDAR, TAB_MAIL},
    };

    let (mut app, mut ui) = make_reader_test_app();
    for i in 0..6 {
        let id = format!("mail-{i}");
        let body: String = (0..1200)
            .map(|j| format!("<p>Mail {i}, line {j}</p>"))
            .collect();
        app.mail_messages.push(sample_mail(&id, &id, &body));
        app.select_mail_row(&mut ui, i);
        render_reader_text(&mut app, &mut ui);
    }
    ui.mail_read_scroll.offset = 33;
    let (before, _) = render_reader_text(&mut app, &mut ui);
    let latest_ptr = MAIL_READER_CACHE.with(|cache| {
        let cache = cache.borrow();
        assert_eq!(cache.len(), 6);
        cache.latest.as_ref().unwrap().1 .0.segments().as_ptr()
    });
    dispatch(Action::SelectNavTab(TAB_CALENDAR), &mut app, &mut ui);
    MAIL_READER_CACHE.with(|cache| assert_eq!(cache.borrow().len(), 1));

    dispatch(Action::SelectNavTab(TAB_MAIL), &mut app, &mut ui);
    let (after, _) = render_reader_text(&mut app, &mut ui);
    assert_eq!(ui.mail_read_scroll.offset, 33);
    assert_eq!(before, after);
    MAIL_READER_CACHE.with(|cache| {
        let cache = cache.borrow();
        assert_eq!(cache.len(), 1);
        assert_eq!(
            cache.latest.as_ref().unwrap().1 .0.segments().as_ptr(),
            latest_ptr
        );
    });
}

#[test]
fn warm_oversized_mail_skips_dom_parsing_and_tracks_same_id_quote_edits() {
    use crate::models::CoreEvent;
    use crate::parser::html_in::DOM_PARSE_COUNT;
    use crate::ui::action::{dispatch, Action};

    let pad = |html: String| {
        let padding = "x".repeat(259 * 1024 - 7 - html.len());
        format!("{html}<!--{padding}-->")
    };
    let body = "<p>Mail body</p>".repeat(60);
    let mut mail = sample_mail("m-quote", "m-quote", &pad(body.clone()));
    mail.meeting_request = None;
    let (mut app, mut ui) = make_reader_test_app();
    ui.inline_images = false;
    app.mail_messages.push(mail.clone());
    app.select_mail_row(&mut ui, 0);
    let quote = HitTarget::Button(ButtonId::ExpandQuoted);
    let before = DOM_PARSE_COUNT.with(|count| count.get());
    let (_, hitmap) = render_reader_text(&mut app, &mut ui);
    assert!(hitmap.region_of(quote).is_none());
    let warm = DOM_PARSE_COUNT.with(|count| count.get());
    assert_eq!(warm - before, 1);
    for offset in 1..=12 {
        ui.mail_read_scroll.offset = offset;
        render_reader_text(&mut app, &mut ui);
    }
    assert_eq!(DOM_PARSE_COUNT.with(|count| count.get()), warm);

    ui.mail_read_scroll.top();
    let quoted = r#"<div id="divRplyFwdMsg"><p>OLDER_QUOTED_TEXT</p></div>"#;
    let added = pad(format!("<p>Edited body</p>{quoted}"));
    mail.body_html = added;
    app.handle_core_event(
        &mut ui,
        CoreEvent::MailMessageHydrated(Box::new(mail.clone())),
    );
    let (folded, hitmap) = render_reader_text(&mut app, &mut ui);
    assert!(hitmap.region_of(quote).is_some());
    assert!(!folded.contains("OLDER_QUOTED_TEXT"));
    dispatch(Action::ToggleQuotedHistory, &mut app, &mut ui);
    let (opened, _) = render_reader_text(&mut app, &mut ui);
    assert!(opened.contains("OLDER_QUOTED_TEXT"));
    assert_eq!(DOM_PARSE_COUNT.with(|count| count.get()), warm + 1);

    mail.body_html = pad("<p>Edited again</p>".into());
    app.handle_core_event(&mut ui, CoreEvent::MailMessageHydrated(Box::new(mail)));
    let (removed, hitmap) = render_reader_text(&mut app, &mut ui);
    assert!(hitmap.region_of(quote).is_none());
    assert!(removed.contains("Edited again"));
    assert!(!removed.contains("OLDER_QUOTED_TEXT"));
    assert_eq!(DOM_PARSE_COUNT.with(|count| count.get()), warm + 2);
}

#[test]
fn plain_text_content_type_three_line_email_renders_three_distinct_lines() {
    let graph_body = crate::graph::mail::GraphOutlookBody {
        content_type: Some("text".into()),
        content: Some("Alpha line & details\nBeta line < 2\nGamma line end".into()),
    };
    let (body_html, body_plain) =
        crate::graph::mail::normalize_outlook_body(Some(&graph_body), "Alpha");
    assert!(body_html.is_empty());
    assert_eq!(
        body_plain,
        "Alpha line & details\nBeta line < 2\nGamma line end"
    );

    let mut msg = sample_mail("m-text-3l", "c-text-3l", &body_html);
    msg.meeting_request = None;
    msg.body_plain = body_plain;

    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();
    let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, 60, None, (24, 8));
    let body_lines: Vec<String> = lines
        .iter()
        .skip_while(|l| !l.line.to_string().contains('─'))
        .skip(1)
        .map(|l| l.line.to_string())
        .collect();
    assert_eq!(
        body_lines,
        vec![
            "  Alpha line & details",
            "  Beta line < 2",
            "  Gamma line end",
        ]
    );

    // Direct plain-text path through `html_in::parse_message_blocks` also keeps 3 lines.
    let mut direct_msg = sample_mail("m-direct-3l", "c-direct-3l", "Line 1\nLine 2\nLine 3");
    direct_msg.meeting_request = None;
    let direct_lines = build_reader_lines(
        &[direct_msg],
        &expanded,
        &expanded,
        &theme,
        60,
        None,
        (24, 8),
    );
    let direct_body: Vec<String> = direct_lines
        .iter()
        .skip_while(|l| !l.line.to_string().contains('─'))
        .skip(1)
        .map(|l| l.line.to_string())
        .collect();
    assert_eq!(direct_body, vec!["  Line 1", "  Line 2", "  Line 3"]);
}

#[test]
fn six_column_html_table_at_width_60_respects_width_and_preserves_all_cells() {
    let html = r#"
            <table>
                <thead>
                    <tr>
                        <th>Service</th>
                        <th>Region</th>
                        <th>Owner</th>
                        <th>Latency</th>
                        <th>Status</th>
                        <th>Notes</th>
                    </tr>
                </thead>
                <tbody>
                    <tr>
                        <td>MailSync</td>
                        <td>SeoulKR</td>
                        <td>김서연</td>
                        <td>142ms</td>
                        <td>Healthy</td>
                        <td>Zero packet loss observed</td>
                    </tr>
                    <tr>
                        <td>CalendarAPI</td>
                        <td>TokyoJP</td>
                        <td>박지훈</td>
                        <td>289ms</td>
                        <td>Degraded</td>
                        <td>Retry queue draining smoothly</td>
                    </tr>
                </tbody>
            </table>
        "#;
    let mut msg = sample_mail("m-table6", "c-table6", html);
    msg.meeting_request = None;

    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();
    let width = 60usize;
    let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, width, None, (24, 8));

    for (idx, rl) in lines.iter().enumerate() {
        assert!(
            rl.line.width() <= width,
            "table mail line {idx} exceeded width {width}: width={} text={:?}",
            rl.line.width(),
            rl.line.to_string()
        );
    }

    // Reconstruct each column's vertical text from `│`-delimited box rows so wrapped
    // cells like `"Servic"` + `"e"` or `"김"` + `"서"` + `"연"` verify lossless preservation.
    let mut cols_combined = vec![String::new(); 6];
    for rl in &lines {
        let text = rl.line.to_string();
        let trimmed = text.trim();
        if trimmed.starts_with('│') && trimmed.ends_with('│') {
            let inner = &trimmed['│'.len_utf8()..trimmed.len() - '│'.len_utf8()];
            let cells: Vec<&str> = inner.split('│').collect();
            assert_eq!(
                cells.len(),
                6,
                "expected 6 columns per table row, got {cells:?}"
            );
            for (ci, cell) in cells.iter().enumerate() {
                cols_combined[ci].push_str(cell.trim());
            }
        }
    }
    let all_cols = cols_combined.join("\n");
    for (ci, expected_tokens) in [
        (0, vec!["Service", "MailSync", "CalendarAPI"]),
        (1, vec!["Region", "SeoulKR", "TokyoJP"]),
        (2, vec!["Owner", "김서연", "박지훈"]),
        (3, vec!["Latency", "142ms", "289ms"]),
        (4, vec!["Status", "Healthy", "Degraded"]),
        (
            5,
            vec![
                "Notes", "Zero", "packet", "loss", "observed", "Retry", "queue", "draining",
                "smoothly",
            ],
        ),
    ] {
        for token in expected_tokens {
            assert!(
                cols_combined[ci].contains(token),
                "missing table cell token {token:?} in col {ci}:\n{all_cols}\nfull:\n{}",
                lines_to_text(&lines)
            );
        }
    }
}

#[test]
fn rsvp_banner_at_42_cols_preserves_decline_text_and_hit_target() {
    let msg = sample_mail("m-rsvp42", "c-rsvp42", "<p>Join us for review.</p>");
    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();
    let width = 42usize;
    let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, width, None, (24, 8));

    for (idx, rl) in lines.iter().enumerate() {
        assert!(
            rl.line.width() <= width,
            "rsvp mail line {idx} exceeded width {width}: width={} text={:?}",
            rl.line.width(),
            rl.line.to_string()
        );
    }

    let rendered = lines_to_text(&lines);
    assert!(rendered.contains("[Accept (a)]"), "got:\n{rendered}");
    assert!(rendered.contains("[Tentative (M)]"), "got:\n{rendered}");
    assert!(rendered.contains("[Decline (x)]"), "got:\n{rendered}");

    let decline_hit = lines.iter().find_map(|rl| {
        rl.inline_targets.iter().find(|&&(col, w, t)| {
            t == HitTarget::MeetingRsvp(EventRsvpAction::Decline)
                && (col as usize) + (w as usize) <= width
        })
    });
    assert!(
        decline_hit.is_some(),
        "expected HitTarget::MeetingRsvp(Decline) within {width} cols"
    );
}

#[test]
fn headers_attachments_and_code_block_wrap_losslessly_within_width() {
    let mut msg = sample_mail(
        "m-wrap-all",
        "c-wrap-all",
        "<pre><code>let very_long_identifier_for_wrapping_check = compute_lossless_layout(first_arg, second_arg, third_arg);\n\tindented_second_line();</code></pre>",
    );
    msg.meeting_request = None;
    msg.to_recipients = vec![
        EmailRecipient {
            name: Some("Alice Johnson".into()),
            address: "alice.johnson@contoso.com".into(),
        },
        EmailRecipient {
            name: Some("Bob Martinez".into()),
            address: "bob.martinez@contoso.com".into(),
        },
        EmailRecipient {
            name: Some("Carol Kim".into()),
            address: "carol.kim@contoso.com".into(),
        },
    ];
    msg.cc_recipients = vec![
        EmailRecipient {
            name: Some("Dave Park".into()),
            address: "dave.park@contoso.com".into(),
        },
        EmailRecipient {
            name: Some("Eve Choi".into()),
            address: "eve.choi@contoso.com".into(),
        },
    ];
    msg.attachments = vec![
        MailAttachment {
            id: "a1".into(),
            name: "architecture-overview-2026.pdf".into(),
            content_type: "application/pdf".into(),
            size: 1024,
            is_inline: false,
            content_id: None,
            content_bytes_b64: None,
        },
        MailAttachment {
            id: "a2".into(),
            name: "release-notes.md".into(),
            content_type: "text/markdown".into(),
            size: 512,
            is_inline: false,
            content_id: None,
            content_bytes_b64: None,
        },
        MailAttachment {
            id: "a3".into(),
            name: "screenshot-final.png".into(),
            content_type: "image/png".into(),
            size: 2048,
            is_inline: false,
            content_id: None,
            content_bytes_b64: None,
        },
    ];

    let theme = Theme::default();
    let expanded = std::collections::HashSet::new();
    let width = 44usize;
    let lines = build_reader_lines(&[msg], &expanded, &expanded, &theme, width, None, (24, 8));

    for (idx, rl) in lines.iter().enumerate() {
        assert!(
            rl.line.width() <= width,
            "wrapped mail line {idx} exceeded width {width}: width={} text={:?}",
            rl.line.width(),
            rl.line.to_string()
        );
        for &(col, w, _) in &rl.inline_targets {
            assert!(
                (col as usize) + (w as usize) <= width,
                "inline target ({col}, {w}) exceeded width {width} on line {idx}"
            );
        }
    }

    let rendered = lines_to_text(&lines);
    assert!(rendered.contains("carol.kim@contoso.com"));
    assert!(rendered.contains("eve.choi@contoso.com"));
    assert!(rendered.contains("[FILE architecture-overview-2026.pdf]"));
    assert!(rendered.contains("[MD release-notes.md]"));
    assert!(rendered.contains("[IMG screenshot-final.png]"));

    // Verify all 3 attachment chip hit targets exist in the attachment bar.
    for expected_idx in 0..3 {
        assert!(
            lines.iter().any(|rl| {
                rl.inline_targets.iter().any(|&(_, _, t)| {
                    t == HitTarget::Attachment {
                        thread_pos: 0,
                        attach_index: expected_idx,
                    }
                })
            }),
            "missing HitTarget::Attachment for index {expected_idx}"
        );
    }

    // Verify code block wraps with `│ ` continuation prefix and loses zero text.
    let code_lines: Vec<String> = lines
        .iter()
        .map(|rl| rl.line.to_string())
        .filter(|s| s.contains("│ "))
        .collect();
    assert!(
        code_lines.len() >= 3,
        "expected wrapped code block lines with │ prefix, got: {code_lines:?}"
    );
    let code_joined: String = code_lines
        .iter()
        .map(|l| l.split_once("│ ").map(|(_, r)| r.trim()).unwrap_or(""))
        .collect();
    assert!(code_joined.contains("very_long_identifier_for_wrapping_check"));
    assert!(code_joined.contains("third_arg);"));
    assert!(code_joined.contains("indented_second_line();"));
}

#[tokio::test]
async fn reader_cache_hit_reissues_memoized_inline_images_and_new_attachment_rebuilds_them() {
    MAIL_READER_CACHE.with(|c| c.borrow_mut().clear());
    let (mut app, mut ui) = make_reader_test_app();
    ui.inline_images = true;
    let image = |id: &str| MailAttachment {
        id: id.into(),
        name: format!("{id}.png"),
        content_type: "image/png".into(),
        size: 10,
        is_inline: false,
        content_id: None,
        content_bytes_b64: None,
    };
    let mut mail = sample_mail("img-1", "conv-img", "<p>Photo attached</p>");
    mail.has_attachments = true;
    mail.attachments = vec![image("att-a")];
    app.mail_messages = vec![mail.clone()];
    app.set_active_mail_id(Some("img-1".into()));
    let requested = |app: &AppState, att: &str| {
        app.image_pending
            .iter()
            .any(|key| key.starts_with(&format!("img-1:{att}:")))
    };

    render_reader_text(&mut app, &mut ui);
    assert!(requested(&app, "att-a"));

    // A cache hit still requests the memoized images (the decode may have been dropped since).
    app.image_pending.clear();
    render_reader_text(&mut app, &mut ui);
    MAIL_READER_CACHE.with(|c| assert_eq!(c.borrow().len(), 1));
    assert!(requested(&app, "att-a"));

    // A new attachment changes the reader signature, so the descriptors are rebuilt.
    mail.attachments.push(image("att-b"));
    app.mail_messages = vec![mail];
    app.bump_mail_gen();
    render_reader_text(&mut app, &mut ui);
    assert!(requested(&app, "att-b"));
}

#[test]
fn incremental_reader_cache_zero_invalidation_on_hover_scroll_search_and_single_msg_rebuild() {
    use crate::ui::{
        action::{dispatch, Action},
        overlays::Overlay,
    };

    MAIL_READER_CACHE.with(|c| c.borrow_mut().clear());
    MAIL_MSG_RENDER_CACHE.with(|c| c.borrow_mut().clear());
    RENDERED_MAIL_MESSAGES.with(|c| c.set(0));

    let (mut app, mut ui) = make_reader_test_app();
    ui.inline_images = false;
    ui.group_threads = true;

    let make_msg = |id: &str, hour: u32, html: &str| {
        let mut m = sample_mail(id, "conv-inc", html);
        m.received_at = format!("2026-11-19T{hour:02}:00:00Z");
        m.meeting_request = None;
        m
    };
    let m1 = make_msg("inc-1", 8, "<p>First message body</p>");
    let m2 = make_msg("inc-2", 9, "<p>Second message body</p>");
    let m3 = make_msg(
        "inc-3",
        10,
        r#"<p>Latest message body</p><div id="divRplyFwdMsg"><p>Quoted history line</p></div>"#,
    );
    app.mail_messages = vec![m3.clone(), m2.clone(), m1.clone()];
    app.mail_detail_cache.insert(m1.id.clone(), m1.clone());
    app.mail_detail_cache.insert(m2.id.clone(), m2.clone());
    app.mail_detail_cache.insert(m3.id.clone(), m3.clone());
    app.set_active_mail_id(Some("inc-3".into()));

    // Initial render of 3-message thread renders all 3 messages.
    let (text0, hitmap0) = render_reader_text(&mut app, &mut ui);
    assert!(text0.contains("Latest message body"));
    assert!(hitmap0.region_of(HitTarget::ThreadItem(0)).is_some());
    assert!(hitmap0.region_of(HitTarget::ThreadItem(1)).is_some());
    assert!(hitmap0.region_of(HitTarget::QuotedToggle(2)).is_some());
    assert_eq!(RENDERED_MAIL_MESSAGES.with(|c| c.get()), 3);

    // Scroll, hover movement, and opening/closing Search overlay -> 0 re-renders.
    ui.mail_read_scroll.offset = 2;
    ui.hover.set_coords(12, 5);
    render_reader_text(&mut app, &mut ui);
    ui.push_overlay(Overlay::search());
    render_reader_text(&mut app, &mut ui);
    ui.close_top_overlay();
    ui.mail_read_scroll.offset = 0;
    render_reader_text(&mut app, &mut ui);
    assert_eq!(
        RENDERED_MAIL_MESSAGES.with(|c| c.get()),
        3,
        "hover, scroll, and search overlay must cause zero reader re-renders"
    );

    // Unrelated `mail_data_gen` bump still reuses all 3 per-message cache entries -> 0 re-renders.
    app.bump_mail_gen();
    render_reader_text(&mut app, &mut ui);
    assert_eq!(
        RENDERED_MAIL_MESSAGES.with(|c| c.get()),
        3,
        "unrelated mail_data_gen bump must hit per-message FxHashMap cache"
    );

    // Expanding quoted history on m3 re-renders ONLY m3 (1 message), reusing m1 and m2.
    dispatch(Action::ToggleQuotedHistory, &mut app, &mut ui);
    let (expanded_q, _) = render_reader_text(&mut app, &mut ui);
    assert!(expanded_q.contains("Quoted history line"));
    assert_eq!(
        RENDERED_MAIL_MESSAGES.with(|c| c.get()),
        4,
        "toggling quoted history must only re-render the affected message"
    );

    // Expanding older thread message m2 re-renders ONLY m2 (1 message), reusing m1 and m3.
    app.expanded_thread_ids.insert("inc-2".into());
    let (expanded_t, _) = render_reader_text(&mut app, &mut ui);
    assert!(expanded_t.contains("Second message body"));
    assert_eq!(
        RENDERED_MAIL_MESSAGES.with(|c| c.get()),
        5,
        "expanding one older thread message must only re-render that message"
    );
}

#[test]
fn msg_render_cache_bounded_lru_half_eviction() {
    let mut cache =
        FrameLruCache::with_capacity_and_hasher(MAIL_MSG_RENDER_CACHE_MAX, FxBuildHasher);
    let empty: Arc<[RenderedLine]> = Arc::from([]);

    // Insert MAIL_MSG_RENDER_CACHE_MAX + 1 entries across distinct frames.
    for i in 0..=(MAIL_MSG_RENDER_CACHE_MAX as u64) {
        let frame = cache.bump_frame();
        let key = MailMsgRenderKey {
            msg_id_hash: i,
            rev_hash: 1,
            env_sig: 1,
            width: 80,
            flags: MSG_FLAG_EXPANDED,
        };
        cache.insert(key, frame, Arc::clone(&empty));
    }

    assert!(
        cache.len() <= MAIL_MSG_RENDER_CACHE_MAX / 2 + 1,
        "expected half-eviction to <= {}, got {}",
        MAIL_MSG_RENDER_CACHE_MAX / 2 + 1,
        cache.len()
    );
    // Most recently inserted key must still be retained.
    let hottest = MailMsgRenderKey {
        msg_id_hash: MAIL_MSG_RENDER_CACHE_MAX as u64,
        rev_hash: 1,
        env_sig: 1,
        width: 80,
        flags: MSG_FLAG_EXPANDED,
    };
    let frame = cache.bump_frame();
    assert!(cache.get(&hottest, frame).is_some());
}
