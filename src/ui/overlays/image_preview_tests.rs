use super::*;
use crate::img_preview::TerminalImageProtocol;
use crate::models::EmailRecipient;

fn mail_with_attachments() -> MailMessage {
    MailMessage {
        id: "msg-9".to_string(),
        internet_message_id: None,
        conversation_id: Some("conv-9".to_string()),
        folder_id: Some("inbox".to_string()),
        subject: "Quarterly Charts".to_string(),
        from: Some(EmailRecipient {
            name: Some("Alice".to_string()),
            address: "alice@contoso.com".to_string(),
        }),
        to_recipients: vec![],
        cc_recipients: vec![],
        bcc_recipients: vec![],
        reply_to: vec![],
        received_at: "2026-11-19T00:00:00Z".to_string(),
        sent_at: None,
        last_modified_at: None,
        is_read: false,
        is_draft: false,
        flagged: false,
        importance: "normal".to_string(),
        inference_classification: None,
        has_attachments: true,
        body_loaded: true,
        preview: String::new(),
        body_html: "<p>See <img src=\"cid:chart01@outlook\"></p>".to_string(),
        body_plain: String::new(),
        attachments: vec![
            MailAttachment {
                id: "att-pdf".to_string(),
                name: "doc.pdf".to_string(),
                content_type: "application/pdf".to_string(),
                size: 1000,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            },
            MailAttachment {
                id: "att-png".to_string(),
                name: "chart.png".to_string(),
                content_type: "image/png".to_string(),
                size: 2048,
                is_inline: true,
                content_id: Some("<chart01@outlook>".to_string()),
                content_bytes_b64: Some("AQID".to_string()),
            },
            MailAttachment {
                id: "att-jpg".to_string(),
                name: "photo2.jpg".to_string(),
                content_type: "image/jpeg".to_string(),
                size: 4096,
                is_inline: false,
                content_id: None,
                content_bytes_b64: None,
            },
        ],
        meeting_request: None,
        web_link: None,
        ..Default::default()
    }
}

#[test]
fn filters_only_images_and_cycles_and_zooms() {
    let msg = mail_with_attachments();
    let mut overlay = ImagePreviewOverlay::from_mail_message(&msg, Some(2)).unwrap();
    assert_eq!(overlay.items.len(), 2);
    assert_eq!(overlay.index, 1);
    assert_eq!(overlay.current().unwrap().att_id(), "att-jpg");

    assert!(matches!(
        overlay.handle(&Action::Input('[')),
        OverlayOutcome::Dispatch(Action::LoadPreviewImage)
    ));
    assert_eq!(overlay.index, 0);
    assert_eq!(overlay.current().unwrap().att_id(), "att-png");

    overlay.handle(&Action::Input('+'));
    assert_eq!(overlay.zoom_pct, 125);
    let fit_125 = overlay.fit_box(120, 40);
    overlay.handle(&Action::Input('-'));
    let fit_100 = overlay.fit_box(120, 40);
    assert_eq!(fit_125.view_cols, fit_100.view_cols);
    assert_eq!(fit_125.view_rows, fit_100.view_rows);
    assert_eq!(fit_125.zoom_pct, 125);
    assert_eq!(fit_100.zoom_pct, 100);
    assert!(fit_125.scrollable);
    overlay.handle(&Action::Input('-'));
    assert_eq!(overlay.zoom_pct, 75);

    assert!(matches!(
        overlay.handle(&Action::Input('d')),
        OverlayOutcome::Dispatch(Action::DownloadPreviewImage)
    ));
    assert!(matches!(
        overlay.handle(&Action::Input('v')),
        OverlayOutcome::Close
    ));
}

fn make_test_app_and_ui() -> (AppState, UiState) {
    let cfg = crate::config::AppConfig::default();
    let auth = crate::auth::AuthManager::new(cfg.clone()).unwrap();
    let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = crate::storage::Storage::open_in_memory().unwrap();
    let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
    let sync_ctrl =
        crate::sync::spawn_sync_engine(cfg.clone(), graph.clone(), storage.clone(), event_tx);
    let (ui_tx, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
    let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let ui = UiState::from_config(&cfg);
    (app, ui)
}

#[test]
fn zoom_reset_protocol_cycle_and_scroll_wheel_controls() {
    let msg = mail_with_attachments();
    let mut overlay = ImagePreviewOverlay::from_mail_message(&msg, Some(1)).unwrap();
    assert_eq!(overlay.zoom_pct, 100);
    assert_eq!(overlay.scroll_y, 0);

    assert_eq!(
        overlay.handle(&Action::MouseScroll {
            delta: 3,
            column: 10,
            row: 10,
        }),
        OverlayOutcome::Handled
    );
    assert_eq!(overlay.scroll_y, 3);

    assert_eq!(
        overlay.handle(&Action::MouseScroll {
            delta: -3,
            column: 10,
            row: 10,
        }),
        OverlayOutcome::Handled
    );
    assert_eq!(overlay.scroll_y, 0);

    assert_eq!(overlay.handle(&Action::Input('j')), OverlayOutcome::Handled);
    assert_eq!(overlay.scroll_y, 2);
    assert_eq!(
        overlay.handle(&Action::ScrollPageDown),
        OverlayOutcome::Handled
    );
    assert_eq!(overlay.scroll_y, 12);
    assert_eq!(overlay.handle(&Action::Input('k')), OverlayOutcome::Handled);
    assert_eq!(overlay.scroll_y, 10);
    assert_eq!(
        overlay.handle(&Action::ScrollPageUp),
        OverlayOutcome::Handled
    );
    assert_eq!(overlay.scroll_y, 0);

    assert_eq!(
        overlay.handle(&Action::Input('+')),
        OverlayOutcome::Dispatch(Action::LoadPreviewImage)
    );
    assert_eq!(overlay.zoom_pct, 125);

    assert_eq!(
        overlay.handle(&Action::Input('0')),
        OverlayOutcome::Dispatch(Action::LoadPreviewImage)
    );
    assert_eq!(overlay.zoom_pct, 100);

    assert_eq!(
        overlay.handle(&Action::Input('-')),
        OverlayOutcome::Dispatch(Action::LoadPreviewImage)
    );
    assert_eq!(overlay.zoom_pct, 75);

    assert_eq!(
        overlay.handle(&Action::Input('p')),
        OverlayOutcome::Dispatch(Action::CycleImageProtocol)
    );
    assert_eq!(
        overlay.handle(&Action::CycleImageProtocol),
        OverlayOutcome::NotHandled
    );
    assert_eq!(
        overlay.handle(&Action::LoadPreviewImage),
        OverlayOutcome::NotHandled
    );
    assert_eq!(
        overlay.handle(&Action::DownloadPreviewImage),
        OverlayOutcome::NotHandled
    );
}

fn make_tall_png(w: u32, h: u32) -> Vec<u8> {
    use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;

    let img: RgbaImage = ImageBuffer::from_fn(w, h, |x, y| {
        Rgba([
            ((x * 255) / w.max(1)) as u8,
            ((y * 255) / h.max(1)) as u8,
            160,
            255,
        ])
    });
    let mut buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

#[tokio::test]
async fn draw_sync_renders_sixel_badge_for_cid_inline_image_and_skips_active_cells() {
    use ratatui::{backend::TestBackend, Terminal};

    let (mut app, mut ui) = make_test_app_and_ui();
    let mut msg = mail_with_attachments();
    msg.attachments.clear();
    msg.body_html = "<p>Screenshot:</p><img src=\"cid:screenshot.png@outlook\">".to_string();

    let mut overlay = ImagePreviewOverlay::from_mail_message(&msg, None)
        .expect("cid inline img must produce preview overlay");
    assert_eq!(overlay.items.len(), 1);
    assert_eq!(
        overlay.current().unwrap().att_id(),
        "cid:screenshot.png@outlook"
    );

    let area = Rect::new(0, 0, 100, 30);
    let fit = overlay.fit_box(area.width, area.height);

    for (proto, badge) in [
        (img_preview::TerminalImageProtocol::Sixel, "[Sixel]"),
        (img_preview::TerminalImageProtocol::Kitty, "[Kitty]"),
        (img_preview::TerminalImageProtocol::ITerm2, "[iTerm2]"),
        (img_preview::TerminalImageProtocol::Halfblock, "[Halfblock]"),
    ] {
        ui.graphics_caps.protocol = proto;
        ui.active_pixel_graphics.clear();
        ui.pending_pixel_graphics.clear();
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut hitmap = HitMap::default();
        terminal
            .draw(|frame| {
                overlay.draw_sync(frame, area, &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..area.width).map(|x| buf[(x, 1)].symbol()).collect();
        assert!(
            top_row.contains(badge),
            "expected {badge} in title row: {top_row}"
        );
    }

    let proto = img_preview::TerminalImageProtocol::Sixel;
    ui.graphics_caps = img_preview::TerminalGraphicsCaps {
        protocol: proto,
        cell_px: (8, 16),
        cell_px_exact: true,
    };
    let cur = overlay.current().unwrap();
    let cache_key = AppState::preview_image_cache_key(
        cur.owner_id(),
        cur.att_id(),
        fit.view_cols,
        fit.view_rows,
        fit.zoom_pct,
        ui.graphics_caps.cell_px,
        proto,
    );
    let sample_png = make_tall_png(320, 200);
    let rendered = img_preview::decode_and_render_for_protocol(
        &sample_png,
        fit,
        (28, 32, 46),
        ui.graphics_caps,
    )
    .unwrap();
    app.insert_image_cache(cache_key.clone(), rendered);

    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    let mut hitmap = HitMap::default();
    terminal
        .draw(|frame| {
            overlay.draw_sync(frame, area, &app, &mut ui, &mut hitmap);
        })
        .unwrap();
    let pending = ui
        .pending_pixel_graphics
        .first()
        .cloned()
        .expect("pending_pixel_graphics must be populated for Sixel");
    assert!(
        pending.cache_key == cache_key
            || pending.cache_key.starts_with(&format!("{cache_key}#crop:")),
        "unexpected pending cache_key: {}",
        pending.cache_key
    );
    assert_eq!(pending.protocol, proto);

    ui.active_pixel_graphics = vec![(pending.cache_key.clone(), pending.rect, pending.protocol)];

    let mut skipped_inside = 0usize;
    terminal
        .draw(|frame| {
            overlay.draw_sync(frame, area, &app, &mut ui, &mut hitmap);
            let buf = frame.buffer_mut();
            for y in pending.rect.top()..pending.rect.bottom() {
                for x in pending.rect.left()..pending.rect.right() {
                    if buf[(x, y)].diff_option == ratatui::buffer::CellDiffOption::Skip {
                        skipped_inside += 1;
                    }
                }
            }
        })
        .unwrap();
    assert_eq!(
        skipped_inside,
        (pending.rect.width as usize) * (pending.rect.height as usize)
    );

    app.sync_ctrl.request(crate::sync::SyncCommand::Shutdown);
}

#[tokio::test]
async fn tall_image_scroll_clamps_and_renders_scrollbar_for_halfblock_and_sixel() {
    use ratatui::{backend::TestBackend, Terminal};

    let png = make_tall_png(400, 2000);
    let area = Rect::new(0, 0, 100, 30);

    for proto in [
        TerminalImageProtocol::Halfblock,
        TerminalImageProtocol::Sixel,
    ] {
        let (mut app, mut ui) = make_test_app_and_ui();
        ui.term_width = area.width;
        ui.term_height = area.height;
        ui.graphics_caps = img_preview::TerminalGraphicsCaps {
            protocol: proto,
            cell_px: (8, 16),
            cell_px_exact: true,
        };

        let msg = mail_with_attachments();
        let mut overlay = ImagePreviewOverlay::from_mail_message(&msg, Some(1)).unwrap();
        let fit = overlay.fit_box(area.width, area.height);
        let rendered =
            img_preview::decode_and_render_for_protocol(&png, fit, (25, 25, 25), ui.graphics_caps)
                .unwrap();
        let total_rows = if proto == TerminalImageProtocol::Halfblock {
            rendered.lines.len() as u16
        } else {
            rendered.rows
        };
        let rect = ImagePreviewOverlay::modal_rect(area);
        let img_area = Rect::new(
            rect.x + 1,
            rect.y + 1,
            rect.width.saturating_sub(2),
            rect.height.saturating_sub(3),
        );
        let expected_max_scroll = bitefoundry_tui_preview::compute_image_viewport(
            img_area,
            rendered.cols,
            total_rows,
            0,
            0,
            false,
        )
        .max_pan_y;
        assert!(
            expected_max_scroll > 0,
            "expected scrollable tall image for {proto:?}, total_rows={total_rows}, img_h={}",
            img_area.height
        );

        let cur = overlay.current().unwrap();
        let base_key = AppState::preview_image_cache_key(
            cur.owner_id(),
            cur.att_id(),
            fit.view_cols,
            fit.view_rows,
            fit.zoom_pct,
            ui.graphics_caps.cell_px,
            proto,
        );
        app.insert_image_cache(base_key.clone(), rendered);

        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut hitmap = HitMap::new();

        terminal
            .draw(|frame| {
                ui.pending_pixel_graphics.clear();
                hitmap.clear();
                overlay.draw_sync(frame, area, &app, &mut ui, &mut hitmap);
            })
            .unwrap();

        let close_region = hitmap
            .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
            .expect("expected [✕ Esc] close pill hit target");
        assert_eq!(close_region.y, rect.y);
        assert!(close_region.right() <= rect.right());

        let sb_x = rect.right() - 2;
        let buf = terminal.backend().buffer();
        let has_sb_cell = (rect.y + 1..rect.bottom() - 2).any(|y| {
            let sym = buf[(sb_x, y)].symbol();
            !sym.trim().is_empty()
        });
        assert!(
            has_sb_cell,
            "expected scrollbar glyph in right inner column for {proto:?}"
        );

        if proto == TerminalImageProtocol::Sixel {
            let pg0 = ui
                .pending_pixel_graphics
                .first()
                .cloned()
                .expect("expected pending pixel graphic for Sixel");
            assert!(
                pg0.cache_key.starts_with(&format!("{base_key}#crop:0,0,")),
                "unexpected initial crop key: {}",
                pg0.cache_key
            );
        }

        assert_eq!(
            overlay.handle(&Action::ScrollBottom),
            OverlayOutcome::Handled
        );
        assert_eq!(overlay.scroll_y, u16::MAX);
        terminal
            .draw(|frame| {
                ui.pending_pixel_graphics.clear();
                hitmap.clear();
                overlay.draw_sync(frame, area, &app, &mut ui, &mut hitmap);
            })
            .unwrap();
        assert_eq!(overlay.scroll_y, expected_max_scroll);

        if proto == TerminalImageProtocol::Sixel {
            let pg_bottom = ui
                .pending_pixel_graphics
                .first()
                .cloned()
                .expect("expected pending pixel graphic at bottom for Sixel");
            assert!(
                pg_bottom
                    .cache_key
                    .starts_with(&format!("{base_key}#crop:0,{expected_max_scroll},")),
                "unexpected bottom crop key: {}",
                pg_bottom.cache_key
            );
        }

        overlay.handle(&Action::MouseScroll {
            delta: -3,
            column: 50,
            row: 15,
        });
        assert_eq!(overlay.scroll_y, expected_max_scroll.saturating_sub(3));

        app.sync_ctrl.request(crate::sync::SyncCommand::Shutdown);
    }
}

#[test]
fn test_preview_cache_key_includes_cell_px() {
    let k1 = AppState::preview_image_cache_key(
        "msg-1",
        "att-1",
        100,
        30,
        100,
        (10, 20),
        TerminalImageProtocol::Sixel,
    );
    let k2 = AppState::preview_image_cache_key(
        "msg-1",
        "att-1",
        100,
        30,
        100,
        (16, 32),
        TerminalImageProtocol::Sixel,
    );
    let k3 = AppState::preview_image_cache_key(
        "msg-1",
        "att-1",
        100,
        30,
        150,
        (10, 20),
        TerminalImageProtocol::Sixel,
    );
    assert_ne!(
        k1, k2,
        "different cell_px must produce different cache keys"
    );
    assert_ne!(
        k1, k3,
        "different zoom_pct must produce different cache keys"
    );
    assert!(k1.contains("10x20"));
    assert!(k2.contains("16x32"));
    assert!(k3.contains("150%"));
}
