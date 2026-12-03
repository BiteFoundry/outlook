use bitefoundry_html::SourceKind;
use bitefoundry_media::TerminalImageProtocol;
use ratatui::{backend::TestBackend, Terminal};

use super::*;

fn render_overlay_text(overlay: &mut HtmlPreviewOverlay, width: u16, height: u16) -> String {
    let mut ui = UiState::new();
    let area = Rect::new(0, 0, width, height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut hitmap = HitMap::default();
    terminal
        .draw(|frame| {
            overlay.draw(frame, area, &mut ui, &mut hitmap);
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn button_onclick_quickjs_and_click_at_mutate_dom() {
    let html = r#"
        <html>
          <head><title>Interactive Mail</title></head>
          <body>
            <p id="status">Pending</p>
            <button id="approve" onclick="document.getElementById('status').textContent = 'Approved!'">Approve</button>
          </body>
        </html>
    "#;
    let mut overlay = HtmlPreviewOverlay::new(None, html.to_string());
    assert!(
        overlay.session.js_active,
        "QuickJS should activate for onclick"
    );

    let before = render_overlay_text(&mut overlay, 90, 24);
    assert!(before.contains("Pending"));
    assert!(!before.contains("Approved!"));

    let theme = HtmlTheme::dark();
    let w = overlay.content_area.width.max(12);
    let ctrl = overlay.session.render(w, &theme, false).controls[0].clone();
    let click_col = overlay.content_area.x + ctrl.col_start + 1;
    let click_row = overlay.content_area.y + ctrl.line as u16;
    let outcome = overlay.click_at_screen(click_col, click_row);
    assert_eq!(outcome, OverlayOutcome::Handled);

    let after = render_overlay_text(&mut overlay, 90, 24);
    assert!(
        after.contains("Approved!"),
        "Expected onclick handler to update DOM text, got:\n{after}"
    );
}

#[test]
fn tab_focus_space_activate_raw_toggle_and_native_browser_dispatch() {
    let html = r#"
        <div>
          <details><summary>More info</summary><p>Secret details</p></details>
          <input type="text" name="note" value="hi" />
          <a href="https://outlook.office.com/mail">Open Outlook</a>
        </div>
    "#;
    let mut overlay = HtmlPreviewOverlay::new(Some("Newsletter".into()), html.to_string());
    assert!(
        !overlay.session.js_active,
        "Static HTML must use 0 MB JS runtime"
    );

    let initial = render_overlay_text(&mut overlay, 96, 24);
    assert!(initial.contains("More info"));
    assert!(!initial.contains("Secret details"));

    assert_eq!(overlay.handle(&Action::Tab), OverlayOutcome::Handled);
    assert_eq!(overlay.session.focused_control, Some(0));
    assert_eq!(overlay.handle(&Action::Input(' ')), OverlayOutcome::Handled);
    let expanded = render_overlay_text(&mut overlay, 96, 24);
    assert!(expanded.contains("Secret details"));

    assert_eq!(overlay.handle(&Action::Tab), OverlayOutcome::Handled);
    assert_eq!(overlay.handle(&Action::Activate), OverlayOutcome::Handled);
    assert!(overlay.is_editing_input());
    assert_eq!(overlay.handle(&Action::Input('!')), OverlayOutcome::Handled);
    assert_eq!(overlay.handle(&Action::Backspace), OverlayOutcome::Handled);
    assert_eq!(overlay.handle(&Action::Input('?')), OverlayOutcome::Handled);
    assert_eq!(overlay.handle(&Action::Activate), OverlayOutcome::Handled);
    assert!(!overlay.is_editing_input());

    assert_eq!(overlay.handle(&Action::Tab), OverlayOutcome::Handled);
    assert_eq!(
        overlay.handle(&Action::Activate),
        OverlayOutcome::Dispatch(Action::OpenUrl("https://outlook.office.com/mail".into()))
    );

    assert!(!overlay.session.raw_mode);
    assert_eq!(overlay.handle(&Action::Input('m')), OverlayOutcome::Handled);
    assert!(overlay.session.raw_mode);
    let raw_view = render_overlay_text(&mut overlay, 96, 24);
    assert!(raw_view.contains("<details>"));
    assert!(raw_view.contains("[RAW]") || raw_view.contains("[Raw]"));
    assert_eq!(overlay.handle(&Action::Input('m')), OverlayOutcome::Handled);
    assert!(!overlay.session.raw_mode);

    assert_eq!(
        overlay.handle(&Action::Input('o')),
        OverlayOutcome::Dispatch(Action::ServeHtmlPreview)
    );

    assert_eq!(
        overlay.handle(&Action::Input('y')),
        OverlayOutcome::Dispatch(Action::CopyPreviewSource)
    );
    assert_eq!(overlay.handle(&Action::Input('q')), OverlayOutcome::Close);
    assert_eq!(overlay.handle(&Action::CloseOverlay), OverlayOutcome::Close);
}

#[test]
fn scroll_and_scrollbar_render_on_tall_html() {
    let mut html = String::from("<html><body>");
    for i in 1..=50 {
        html.push_str(&format!("<p>Paragraph line number {i}</p>"));
    }
    html.push_str("</body></html>");

    let mut overlay = HtmlPreviewOverlay::new(Some("Tall Doc".into()), html);
    let top = render_overlay_text(&mut overlay, 80, 16);
    assert!(top.contains("Paragraph line number 1"));

    overlay.handle(&Action::Input('j'));
    assert_eq!(overlay.session.scroll_y, 1);
    overlay.handle(&Action::MouseScroll {
        delta: 3,
        column: 20,
        row: 8,
    });
    assert_eq!(overlay.session.scroll_y, 4);
    overlay.handle(&Action::ScrollPageDown);
    assert!(overlay.session.scroll_y > 4);

    let scrolled = render_overlay_text(&mut overlay, 80, 16);
    assert!(!scrolled.contains("Paragraph line number 1\n"));
    overlay.handle(&Action::Input('g'));
    assert_eq!(overlay.session.scroll_y, 0);

    overlay.session.editing_input = Some(bitefoundry_html::DomNodeId(0));
    assert_eq!(
        overlay.handle(&Action::MouseScroll {
            delta: 3,
            column: 20,
            row: 8,
        }),
        OverlayOutcome::Handled
    );
    assert_eq!(overlay.session.scroll_y, 3);
    assert_eq!(
        overlay.handle(&Action::MouseScroll {
            delta: -3,
            column: 20,
            row: 8,
        }),
        OverlayOutcome::Handled
    );
    assert_eq!(overlay.session.scroll_y, 0);
}

fn make_test_app_ui() -> (
    crate::ui::app::AppState,
    UiState,
    tokio::sync::mpsc::UnboundedReceiver<crate::ui::app::UiMsg>,
) {
    let cfg = crate::config::AppConfig::default();
    let auth = crate::auth::AuthManager::new(cfg.clone()).unwrap();
    let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = crate::storage::Storage::open_in_memory().unwrap();
    let (focus_tx, _) = tokio::sync::watch::channel(crate::sync::FocusTarget::default());
    let (cmd_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let sync_ctrl = crate::sync::SyncController::from_channels(focus_tx, cmd_tx);
    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel();
    let app = crate::ui::app::AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let ui = UiState::from_config(&cfg);
    (app, ui, ui_rx)
}

fn sample_html_mail(
    id: &str,
    body_html: &str,
    attachments: Vec<crate::models::MailAttachment>,
) -> crate::models::MailMessage {
    crate::models::MailMessage {
        id: id.to_string(),
        internet_message_id: None,
        conversation_id: Some(format!("conv-{id}")),
        folder_id: Some("inbox".to_string()),
        subject: "Interactive Newsletter".to_string(),
        from: Some(crate::models::EmailRecipient {
            name: Some("Alice".to_string()),
            address: "alice@contoso.com".to_string(),
        }),
        to_recipients: vec![],
        cc_recipients: vec![],
        bcc_recipients: vec![],
        reply_to: vec![],
        received_at: "2026-11-20T09:00:00Z".to_string(),
        sent_at: None,
        last_modified_at: None,
        is_read: false,
        is_draft: false,
        flagged: false,
        importance: "normal".to_string(),
        inference_classification: Some("focused".to_string()),
        has_attachments: !attachments.is_empty(),
        body_loaded: true,
        preview: "Preview".to_string(),
        body_html: body_html.to_string(),
        body_plain: "Plain fallback".to_string(),
        attachments,
        meeting_request: None,
        web_link: None,
        ..Default::default()
    }
}

#[tokio::test]
async fn email_html_pill_click_opens_overlay_and_native_server_serves_html() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (mut app, mut ui, _ui_rx) = make_test_app_ui();
    let email_html = r#"
        <html><body>
          <p id="msg">Ready</p>
          <button onclick="document.getElementById('msg').textContent = 'Clicked via HitMap'">Run CTA</button>
        </body></html>
    "#;
    let msg = sample_html_mail("m-html", email_html, vec![]);
    app.active_mail_id = Some(msg.id.clone());
    app.mail_messages = vec![msg];

    let area = Rect::new(0, 0, 140, 32);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal
        .draw(|frame| {
            crate::ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    let pill_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::HtmlPreview))
        .expect("[H: HTML] pill must be registered in hitmap");
    let buf = terminal.backend().buffer();
    let pill_text: String = (pill_rect.x..pill_rect.right())
        .map(|x| buf[(x, pill_rect.y)].symbol())
        .collect();
    assert_eq!(pill_text, "[H: HTML]");

    let _ = crate::ui::action::dispatch(
        Action::Click {
            column: pill_rect.x + 1,
            row: pill_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.last().map(crate::ui::overlays::Overlay::kind),
        Some(crate::ui::overlays::OverlayKind::HtmlPreview)
    );

    terminal
        .draw(|frame| {
            crate::ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    let (click_col, click_row, raw_html, title) = {
        let Some(crate::ui::overlays::Overlay::HtmlPreview(preview)) = ui.overlays.last_mut()
        else {
            panic!("expected HtmlPreview overlay");
        };
        let theme = HtmlTheme::dark();
        let w = preview.content_area.width.max(12);
        let ctrl = preview.session.render(w, &theme, false).controls[0].clone();
        (
            preview.content_area.x + ctrl.col_start + 1,
            preview.content_area.y + ctrl.line as u16,
            preview.session.raw_html().to_string(),
            preview.title_or_default(),
        )
    };
    let _ = crate::ui::action::dispatch(
        Action::Click {
            column: click_col,
            row: click_row,
        },
        &mut app,
        &mut ui,
    );

    terminal
        .draw(|frame| {
            crate::ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let screen: String = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("Clicked via HitMap"),
        "expected mouse click through dispatch to run onclick handler"
    );

    let url = app.serve_html_document(&title, &raw_html).await.unwrap();
    assert!(url.starts_with("http://127.0.0.1:"));
    let (host_port, path_tail) = url
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(host_port).await.unwrap();
    let req =
        format!("GET /{path_tail} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).await.unwrap();
    assert!(resp.starts_with("HTTP/1.1 200 OK"));
    assert!(resp
        .to_ascii_lowercase()
        .contains("content-type: text/html; charset=utf-8"));
    assert!(resp.contains("Run CTA"));

    let _ = crate::ui::action::dispatch(Action::Click { column: 0, row: 0 }, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    app.html_server.shutdown();
}

#[tokio::test]
async fn attachments_overlay_routes_html_attachment_to_html_preview() {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let (mut app, mut ui, _ui_rx) = make_test_app_ui();
    let html_payload =
        "<!DOCTYPE html><html><body><h1>Invoice #42</h1><button>Pay</button></body></html>";
    let att = crate::models::MailAttachment {
        id: "att-html-1".to_string(),
        name: "invoice.html".to_string(),
        content_type: "text/html".to_string(),
        size: html_payload.len() as u64,
        is_inline: false,
        content_id: None,
        content_bytes_b64: Some(B64.encode(html_payload.as_bytes())),
    };
    let msg = sample_html_mail("m-att", "<p>See attached HTML</p>", vec![att]);
    app.active_mail_id = Some(msg.id.clone());
    app.mail_messages = vec![msg];

    let _ = crate::ui::action::dispatch(
        Action::OpenOverlay(crate::ui::overlays::OverlayKind::Attachments),
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.overlays.last().map(crate::ui::overlays::Overlay::kind),
        Some(crate::ui::overlays::OverlayKind::Attachments)
    );
    let _ = crate::ui::action::dispatch(Action::Activate, &mut app, &mut ui);
    assert_eq!(
        ui.overlays.last().map(crate::ui::overlays::Overlay::kind),
        Some(crate::ui::overlays::OverlayKind::HtmlPreview)
    );
    let Some(crate::ui::overlays::Overlay::HtmlPreview(preview)) = ui.overlays.last() else {
        panic!("expected HtmlPreview");
    };
    assert_eq!(preview.title_or_default(), "invoice.html");
    assert!(preview.session.raw_html().contains("Invoice #42"));
}

#[tokio::test]
async fn image_preview_fetch_returning_html_bytes_auto_routes_to_html_preview() {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let (mut app, mut ui, mut ui_rx) = make_test_app_ui();
    let fake_img_html = b"<!DOCTYPE html><html><body><h1>Auth Wall</h1><a href=\"https://login.microsoftonline.com\">Sign in</a></body></html>";
    let att = crate::models::MailAttachment {
        id: "att-fake-png".to_string(),
        name: "chart.png".to_string(),
        content_type: "image/png".to_string(),
        size: fake_img_html.len() as u64,
        is_inline: false,
        content_id: None,
        content_bytes_b64: Some(B64.encode(fake_img_html)),
    };
    let msg = sample_html_mail("m-img-html", "<p>Chart</p>", vec![att]);
    app.active_mail_id = Some(msg.id.clone());
    app.mail_messages = vec![msg];

    let _ = crate::ui::action::dispatch(Action::OpenImagePreview, &mut app, &mut ui);
    assert_eq!(
        ui.overlays.last().map(crate::ui::overlays::Overlay::kind),
        Some(crate::ui::overlays::OverlayKind::ImagePreview)
    );

    let msg_ev = tokio::time::timeout(std::time::Duration::from_secs(5), ui_rx.recv())
        .await
        .expect("timed out waiting for UiMsg")
        .expect("ui channel closed");
    assert!(
        matches!(msg_ev, crate::ui::app::UiMsg::ImageFetchReturnedHtml { .. }),
        "expected ImageFetchReturnedHtml instead of ImageDecodeFailed"
    );
    app.handle_ui_msg(&mut ui, msg_ev);

    assert_eq!(
        ui.overlays.last().map(crate::ui::overlays::Overlay::kind),
        Some(crate::ui::overlays::OverlayKind::HtmlPreview)
    );
    let Some(crate::ui::overlays::Overlay::HtmlPreview(preview)) = ui.overlays.last() else {
        panic!("expected HtmlPreview overlay after auto-routing");
    };
    assert!(preview.session.raw_html().contains("Auth Wall"));
}

#[test]
fn html_preview_inline_svg_renders_halfblock_and_preserves_button_click_coordinates() {
    let html = r##"
        <html>
          <body>
            <p id="status">Before click</p>
            <svg width="160" height="80">
              <rect width="160" height="80" fill="#e11d48"/>
              <circle cx="80" cy="40" r="24" fill="#2563eb"/>
            </svg>
            <button onclick="document.getElementById('status').textContent = 'Button Hit!'">Confirm Action</button>
          </body>
        </html>
    "##;
    let mut overlay = HtmlPreviewOverlay::new(Some("SVG Report".into()), html.to_string());
    let mut ui = UiState::new();
    ui.graphics_caps = crate::img_preview::TerminalGraphicsCaps {
        protocol: TerminalImageProtocol::Halfblock,
        cell_px: (8, 16),
        cell_px_exact: true,
    };
    let area = Rect::new(0, 0, 96, 30);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    let mut hitmap = HitMap::default();

    terminal
        .draw(|frame| {
            overlay.draw(frame, area, &mut ui, &mut hitmap);
        })
        .unwrap();

    let html_theme = html_theme_from_ui(&ui.theme);
    let w = overlay.content_area.width.max(12);
    let rendered = overlay.session.render(w, &html_theme, false).clone();
    assert_eq!(rendered.graphics.len(), 1, "expected 1 inline SVG graphic");
    let graphic = &rendered.graphics[0];
    assert!(graphic.line_count >= 3, "expected reserved graphic slot");
    assert!(
        overlay.cached_graphic_count() > 0,
        "expected HtmlPreviewState::graphic_cache to be populated"
    );

    let buf = terminal.backend().buffer();
    let mut halfblock_cells = 0usize;
    for row_off in graphic.line_start..(graphic.line_start + graphic.line_count) {
        let screen_y = overlay.content_area.y + row_off as u16;
        if screen_y >= overlay.content_area.bottom() {
            break;
        }
        for x in overlay.content_area.left()..overlay.content_area.right() {
            if buf[(x, screen_y)].symbol() == "▀" {
                halfblock_cells += 1;
            }
        }
    }
    assert!(
        halfblock_cells > 0,
        "expected Halfblock `▀` glyphs in reserved SVG slot lines {}..{}",
        graphic.line_start,
        graphic.line_start + graphic.line_count
    );

    let btn = rendered
        .controls
        .first()
        .expect("expected <button> control below SVG");
    assert!(
        btn.line >= graphic.line_start + graphic.line_count,
        "button line {} must lie below graphic slot ending at {}",
        btn.line,
        graphic.line_start + graphic.line_count
    );
    let outcome = overlay.click_at_content(btn.line, btn.col_start + 1);
    assert_eq!(outcome, OverlayOutcome::Handled);

    terminal
        .draw(|frame| {
            overlay.draw(frame, area, &mut ui, &mut hitmap);
        })
        .unwrap();
    let after_screen: String = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        after_screen.contains("Button Hit!"),
        "expected clicking <button> below inline SVG to mutate DOM, got:\n{after_screen}"
    );

    ui.graphics_caps.protocol = TerminalImageProtocol::Kitty;
    ui.pending_pixel_graphics.clear();
    ui.active_pixel_graphics.clear();
    terminal
        .draw(|frame| {
            overlay.draw(frame, area, &mut ui, &mut hitmap);
        })
        .unwrap();
    let pending = ui
        .pending_pixel_graphics
        .first()
        .cloned()
        .expect("expected HtmlPreviewOverlay to enqueue Kitty graphic");
    assert!(pending.cache_key.starts_with("html:"));
    assert!(pending
        .payload
        .as_deref()
        .is_some_and(|p| p.contains("\x1b_G")));

    ui.active_pixel_graphics = vec![(pending.cache_key.clone(), pending.rect, pending.protocol)];
    ui.pending_pixel_graphics.clear();
    let mut skipped = 0usize;
    terminal
        .draw(|frame| {
            overlay.draw(frame, area, &mut ui, &mut hitmap);
            let b = frame.buffer_mut();
            for y in pending.rect.top()..pending.rect.bottom() {
                for x in pending.rect.left()..pending.rect.right() {
                    if b[(x, y)].diff_option == ratatui::buffer::CellDiffOption::Skip {
                        skipped += 1;
                    }
                }
            }
        })
        .unwrap();
    assert_eq!(
        skipped,
        (pending.rect.width as usize) * (pending.rect.height as usize),
        "expected active Kitty placement cells to be marked set_skip(true)"
    );
}

#[tokio::test]
async fn md_attachment_preview_badge_routing_raw_toggle_and_serve_html() {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let (mut app, mut ui, _ui_rx) = make_test_app_ui();
    let md_payload = "# Title\n\n**bold** | [link](https://example.com)\n\n- [x] Ready";
    let att_md_mime = crate::models::MailAttachment {
        id: "att-md-1".to_string(),
        name: "README.md".to_string(),
        content_type: "text/markdown".to_string(),
        size: md_payload.len() as u64,
        is_inline: false,
        content_id: None,
        content_bytes_b64: Some(B64.encode(md_payload.as_bytes())),
    };
    let att_md_octet = crate::models::MailAttachment {
        id: "att-md-2".to_string(),
        name: "GUIDE.md".to_string(),
        content_type: "application/octet-stream".to_string(),
        size: md_payload.len() as u64,
        is_inline: false,
        content_id: None,
        content_bytes_b64: Some(B64.encode(md_payload.as_bytes())),
    };
    let msg = sample_html_mail(
        "m-md-att",
        "<p>See attached README</p>",
        vec![att_md_mime, att_md_octet],
    );

    let rows = crate::ui::overlays::attachments::rows_from_mail(&msg);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].is_markdown);
    assert_eq!(rows[0].icon(), "[MD]");
    assert!(rows[1].is_markdown);
    assert_eq!(rows[1].icon(), "[MD]");

    app.active_mail_id = Some(msg.id.clone());
    app.mail_messages = vec![msg];

    let _ = crate::ui::action::dispatch(
        Action::OpenOverlay(crate::ui::overlays::OverlayKind::Attachments),
        &mut app,
        &mut ui,
    );
    let _ = crate::ui::action::dispatch(Action::Activate, &mut app, &mut ui);
    assert_eq!(
        ui.overlays.last().map(crate::ui::overlays::Overlay::kind),
        Some(crate::ui::overlays::OverlayKind::HtmlPreview)
    );

    {
        let Some(crate::ui::overlays::Overlay::HtmlPreview(preview)) = ui.overlays.last_mut()
        else {
            panic!("expected HtmlPreview overlay for README.md");
        };
        assert_eq!(preview.session.source_kind(), SourceKind::Markdown);
        assert!(!preview.session.js_active);
        assert_eq!(preview.title_or_default(), "README.md");

        let rendered_screen = render_overlay_text(preview, 90, 20);
        assert!(
            rendered_screen.contains("Title"),
            "expected heading text in rendered markdown:\n{rendered_screen}"
        );
        assert!(
            rendered_screen.contains("bold"),
            "expected bold text in rendered markdown:\n{rendered_screen}"
        );
        assert!(
            !rendered_screen.contains("**"),
            "rendered markdown must not leak raw **:\n{rendered_screen}"
        );
        assert!(
            !rendered_screen.contains("# Title"),
            "rendered markdown must not show raw # Title before toggle:\n{rendered_screen}"
        );

        assert_eq!(preview.handle(&Action::Input('r')), OverlayOutcome::Handled);
        assert!(preview.session.raw_mode);
        let raw_screen = render_overlay_text(preview, 90, 20);
        assert!(
            raw_screen.contains("# Title"),
            "expected raw '# Title' after pressing r:\n{raw_screen}"
        );

        let served = preview.session.serve_html();
        assert!(served.starts_with("<!DOCTYPE html>"));
        assert!(served.contains("<strong>bold</strong>"));
    }

    ui.overlays.clear();
    app.handle_ui_msg(
        &mut ui,
        crate::ui::app::UiMsg::HtmlAttachmentLoaded {
            title: "NOTES.md".to_string(),
            content_type: Some("application/octet-stream".to_string()),
            html: md_payload.to_string(),
        },
    );
    let Some(crate::ui::overlays::Overlay::HtmlPreview(loaded_preview)) = ui.overlays.last() else {
        panic!("expected HtmlPreview overlay from UiMsg::HtmlAttachmentLoaded");
    };
    assert_eq!(loaded_preview.session.source_kind(), SourceKind::Markdown);
    assert!(!loaded_preview.session.js_active);

    ui.overlays.clear();
    let area = Rect::new(0, 0, 140, 32);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal
        .draw(|frame| {
            crate::ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let chip_rect = ui
        .hitmap
        .region_of(HitTarget::Attachment {
            thread_pos: 0,
            attach_index: 1,
        })
        .expect("expected inline [MD GUIDE.md] chip in hitmap");
    let _ = crate::ui::action::dispatch(
        Action::Click {
            column: chip_rect.x + 1,
            row: chip_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let Some(crate::ui::overlays::Overlay::HtmlPreview(chip_preview)) = ui.overlays.last() else {
        panic!("expected clicking .md chip to open HtmlPreview");
    };
    assert_eq!(chip_preview.title_or_default(), "GUIDE.md");
    assert_eq!(chip_preview.session.source_kind(), SourceKind::Markdown);
}
