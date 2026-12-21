//! Fixed desktop-typography masthead: layout, native fallback, selection and pixel gating.

use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol, TypographyPreference};
use ratatui::{
    backend::TestBackend,
    layout::{Position, Rect},
    style::Color,
    Terminal,
};

use super::{
    draw,
    tests::{make_ui_test_harness, sample_mail_msg},
    toast_occupied_rect,
};
use crate::ui::{
    action::{self, Action, OutlookActionId, OUTLOOK_ACTIONS},
    app::{AppState, OutlookDragPayload, UiState},
    hitmap::HitTarget,
    masthead::{prepare_masthead_pixel, split_reader_with_masthead, MASTHEAD_ROWS},
    overlays::Overlay,
    theme::Theme,
};

const LATEST_SUBJECT: &str = "Re: Quarterly plan";

fn redraw(term: &mut Terminal<TestBackend>, app: &mut AppState, ui: &mut UiState) {
    term.draw(|f| {
        let _ = draw(f, app, ui);
    })
    .unwrap();
}

fn row_text(term: &Terminal<TestBackend>, area: Rect, y: u16) -> String {
    (area.x..area.right())
        .map(|x| term.backend().buffer()[(x, y)].symbol())
        .collect()
}

/// A three-message thread whose middle item is selected; the newest is flagged, high
/// importance, has an attachment and is long enough to scroll.
fn thread_harness(typography: TypographyPreference) -> (AppState, UiState) {
    let (mut app, mut ui) = make_ui_test_harness();
    app.config.typography = typography;
    ui.theme = Theme::from_tokens(&bitefoundry_theme::editorial_dark());
    let rows: Vec<String> = (0..60).map(|i| format!("Row {i:02} alpha")).collect();
    let mut oldest = sample_mail_msg("t-0", "Quarterly plan", "2026-11-23T10:00:00Z");
    oldest.conversation_id = Some("conv-t".into());
    let mut older = sample_mail_msg("t-1", "Quarterly plan draft", "2026-11-24T10:00:00Z");
    older.conversation_id = Some("conv-t".into());
    let mut latest = sample_mail_msg("t-2", LATEST_SUBJECT, "2026-11-25T10:00:00Z");
    latest.conversation_id = Some("conv-t".into());
    latest.flagged = true;
    latest.importance = "high".into();
    latest.has_attachments = true;
    latest.attachments = vec![crate::models::MailAttachment {
        id: "att-1".into(),
        name: "plan.pdf".into(),
        content_type: "application/pdf".into(),
        size: 2048,
        is_inline: false,
        content_id: None,
        content_bytes_b64: None,
    }];
    latest.body_html = rows.iter().map(|r| format!("<p>{r}</p>")).collect();
    latest.body_plain = rows.join("\n");
    app.mail_messages = vec![latest, older, oldest];
    app.active_mail_id = Some("t-1".into());
    ui.mail_list_scroll.selected_idx = Some(0);
    (app, ui)
}

fn kitty_caps() -> TerminalGraphicsCaps {
    TerminalGraphicsCaps {
        protocol: TerminalImageProtocol::Kitty,
        cell_px: (10, 20),
        cell_px_exact: true,
    }
}

#[test]
fn masthead_needs_typography_and_eight_body_rows() {
    let area = |h| Rect::new(3, 4, 50, h);
    assert_eq!(
        split_reader_with_masthead(area(7), TypographyPreference::Sans),
        None
    );
    assert_eq!(
        split_reader_with_masthead(area(20), TypographyPreference::Off),
        None
    );
    let (band, body) = split_reader_with_masthead(area(8), TypographyPreference::Serif).unwrap();
    assert_eq!(band, Rect::new(3, 4, 50, MASTHEAD_ROWS));
    assert_eq!(body, Rect::new(3, 6, 50, 6));
}

#[test]
fn fixed_masthead_shows_latest_subject_with_badges_outside_title_and_shrinks_body() {
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();

    let (mut app, mut ui) = thread_harness(TypographyPreference::Off);
    redraw(&mut term, &mut app, &mut ui);
    assert_eq!(ui.masthead, Default::default());
    let off_body = ui.mail_read_scroll.area;
    let off_total = ui.mail_read_scroll.total_lines;
    assert!(row_text(&term, off_body, off_body.y).contains(LATEST_SUBJECT));

    // Same reader with typography on: the subject moves into the fixed band.
    app.config.typography = TypographyPreference::Sans;
    redraw(&mut term, &mut app, &mut ui);
    let band = ui.masthead.rect;
    let title = ui.masthead.title_rect;
    assert_eq!(band, Rect::new(off_body.x, off_body.y, off_body.width, 2));
    assert_eq!(
        ui.masthead.title, LATEST_SUBJECT,
        "newest item, not the selected one"
    );
    let body = ui.mail_read_scroll.area;
    assert_eq!(body.y, band.bottom());
    assert_eq!(body.height, off_body.height - MASTHEAD_ROWS);
    // Only the one-line subject segment left the stream; per-message segments stay.
    assert_eq!(ui.mail_read_scroll.total_lines, off_total - 1);
    assert!(!row_text(&term, body, body.y).contains(LATEST_SUBJECT));

    let band_row = row_text(&term, band, band.y);
    assert!(band_row.contains(LATEST_SUBJECT), "{band_row}");
    let title_text = row_text(&term, title, band.y);
    assert!(title_text.contains(LATEST_SUBJECT));
    for badge in ["⚑", "High", "[3 messages]"] {
        assert!(band_row.contains(badge), "{badge} missing: {band_row}");
        assert!(!title_text.contains(badge), "{badge} inside the title rect");
    }

    // Reader hit targets (thread headers, attachments) all sit below the band.
    let reader_targets: Vec<(Rect, HitTarget)> = ui
        .hitmap
        .regions()
        .filter(|(_, t)| {
            matches!(
                t,
                HitTarget::ThreadItem(_)
                    | HitTarget::Attachment { .. }
                    | HitTarget::QuotedToggle(_)
            )
        })
        .copied()
        .collect();
    assert!(reader_targets
        .iter()
        .any(|(_, t)| matches!(t, HitTarget::ThreadItem(_))));
    assert!(reader_targets
        .iter()
        .any(|(_, t)| matches!(t, HitTarget::Attachment { .. })));
    assert!(
        reader_targets.iter().all(|(r, _)| r.y >= body.y),
        "{reader_targets:?}"
    );

    // A short reader keeps the subject in the stream.
    let mut short = Terminal::new(TestBackend::new(140, 9)).unwrap();
    redraw(&mut short, &mut app, &mut ui);
    assert!(ui.mail_read_scroll.area.height < 8);
    assert_eq!(ui.masthead, Default::default());
}

#[test]
fn masthead_surface_follows_theme_tier_and_never_paints_reset_canvas() {
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    let (mut app, mut ui) = thread_harness(TypographyPreference::Serif);
    for (name, theme, painted) in [
        (
            "editorial-dark",
            Theme::from_tokens(&bitefoundry_theme::editorial_dark()),
            true,
        ),
        ("fresh auto (truecolor)", Theme::midnight_dark(), true),
        (
            "default",
            Theme::resolve_theme(
                crate::config::ThemePreset::Dark,
                Some("default"),
                None,
                std::path::Path::new("."),
            ),
            false,
        ),
        ("no-color", Theme::no_color(), false),
    ] {
        ui.theme = theme;
        redraw(&mut term, &mut app, &mut ui);
        let band = ui.masthead.rect;
        let body = ui.mail_read_scroll.area;
        let band_bg = term.backend().buffer()[(band.right() - 1, band.bottom() - 1)].bg;
        let body_bg = term.backend().buffer()[(body.right() - 1, body.bottom() - 1)].bg;
        if painted {
            assert!(matches!(band_bg, Color::Rgb(..)), "{name}: {band_bg:?}");
            assert_eq!(band_bg, ui.theme.bar_surface_bg(), "{name}");
        } else {
            assert_eq!(band_bg, body_bg, "{name}: band must keep the canvas");
        }
        if ui.theme.bg_canvas == Color::Reset {
            assert_eq!(
                body_bg,
                Color::Reset,
                "{name}: no bg_card fill over the canvas"
            );
        }
        assert!(
            row_text(&term, band, band.y).contains(LATEST_SUBJECT),
            "{name}"
        );
    }
}

#[test]
fn title_selection_copies_subject_at_scroll_zero_while_body_is_scrolled() {
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    let (mut app, mut ui) = thread_harness(TypographyPreference::Sans);
    redraw(&mut term, &mut app, &mut ui);
    ui.mail_read_scroll.offset = 5;
    redraw(&mut term, &mut app, &mut ui);
    let band = ui.masthead.rect;
    let title = ui.masthead.title_rect;
    let x0 = title.x;
    let end = x0 + LATEST_SUBJECT.len() as u16 - 1;

    for act in [
        Action::Click {
            column: x0,
            row: band.y,
        },
        Action::MouseDrag {
            column: x0 + 4,
            row: band.y,
        },
        Action::MouseDrag {
            column: end,
            row: band.y,
        },
        Action::MouseUp {
            column: end,
            row: band.y,
        },
    ] {
        action::dispatch(act, &mut app, &mut ui);
        redraw(&mut term, &mut app, &mut ui);
    }
    assert_eq!(ui.drag_selection.pane(), Some(band));
    assert_eq!(ui.selection_scroll(), 0);
    assert_eq!(
        ui.mail_read_scroll.offset, 5,
        "title selection never scrolls the body"
    );
    assert_eq!(
        ui.drag_selection.selected_text().as_deref(),
        Some(LATEST_SUBJECT)
    );

    // Body selections keep using the body's scroll offset.
    let body = ui.mail_read_scroll.area;
    action::dispatch(
        Action::Click {
            column: body.x + 2,
            row: body.y + 1,
        },
        &mut app,
        &mut ui,
    );
    action::dispatch(
        Action::MouseDrag {
            column: body.x + 8,
            row: body.y + 1,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.drag_selection.pane(), Some(body));
    assert_eq!(ui.selection_scroll(), 5);

    // The wheel over the band scrolls the body like the rest of the reader.
    action::dispatch(
        Action::MouseScroll {
            delta: 3,
            column: band.x + 4,
            row: band.y,
        },
        &mut app,
        &mut ui,
    );
    assert_ne!(ui.mail_read_scroll.offset, 5);
}

#[test]
fn toast_rect_fits_narrow_terminals_without_panicking() {
    for (width, toast_w) in [(24u16, 12u16), (32, 16)] {
        let (mut app, mut ui) = make_ui_test_harness();
        ui.theme = crate::ui::theme::Theme::midnight_dark();
        let mut term = Terminal::new(TestBackend::new(width, 12)).unwrap();
        ui.info("Desktop masthead typography: Serif");
        redraw(&mut term, &mut app, &mut ui);
        let screen = Rect::new(0, 0, width, 12);
        let rect = toast_occupied_rect(screen, "Desktop masthead typography: Serif").unwrap();
        assert_eq!(rect, Rect::new(width - toast_w - 2, 8, toast_w, 3));
        let toast_row = row_text(&term, rect, rect.y + 1);
        assert!(toast_row.starts_with("▎ Desktop"), "{toast_row:?}");
    }
    assert_eq!(toast_occupied_rect(Rect::new(0, 0, 23, 12), "hi"), None);
}

#[test]
fn desktop_font_title_shows_only_on_an_unobstructed_color_band() {
    assert!(bitefoundry_media::warm_fonts_blocking() || !cfg!(feature = "svg-graphics"));
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    let (mut app, mut ui) = thread_harness(TypographyPreference::Sans);
    ui.graphics_caps = kitty_caps();
    redraw(&mut term, &mut app, &mut ui);
    let typo = app.config.typography;
    let shows = |ui: &UiState, app: &mut AppState| {
        prepare_masthead_pixel(ui, typo, &mut app.typo_cache).is_some()
    };

    if !cfg!(feature = "svg-graphics") {
        assert!(!shows(&ui, &mut app));
        return;
    }
    let (graphic, payload) = prepare_masthead_pixel(&ui, typo, &mut app.typo_cache).unwrap();
    assert!(graphic.cache_key.starts_with("typo:"));
    assert_eq!(graphic.rect, ui.masthead.title_rect);
    assert!(!payload.is_empty());
    assert!(prepare_masthead_pixel(&ui, TypographyPreference::Off, &mut app.typo_cache).is_none());

    // Overlay, which-key popup, drag ghost.
    ui.overlays.push(Overlay::command_palette());
    assert!(!shows(&ui, &mut app));
    ui.overlays.clear();
    ui.leader = Some(bitefoundry_tui_chrome::LeaderState::new(
        'g',
        std::time::Instant::now(),
    ));
    assert!(!shows(&ui, &mut app));
    ui.leader = None;
    let payload = OutlookDragPayload {
        message_ids: vec!["t-2".into()],
        label: LATEST_SUBJECT.into(),
        source_folder_id: "inbox".into(),
    };
    ui.item_drag
        .begin_pending(payload, LATEST_SUBJECT, Position::new(5, 5));
    let _ = ui.item_drag.on_drag(Position::new(40, 12));
    assert!(ui.item_drag.is_active());
    assert!(!shows(&ui, &mut app));
    ui.item_drag.cancel();
    assert!(shows(&ui, &mut app));

    // A toast hides the title only where it overlaps the band.
    ui.info("Saved");
    assert!(
        shows(&ui, &mut app),
        "toast at the bottom leaves the band alone"
    );
    let screen = Rect::new(0, 0, ui.term_width, ui.term_height);
    let toast = toast_occupied_rect(screen, "Saved").unwrap();
    let real = ui.masthead.clone();
    ui.masthead.rect = Rect {
        y: toast.y,
        ..real.rect
    };
    assert!(!shows(&ui, &mut app));
    ui.masthead = real;

    // Active and committed title selections show native text; body selections do not.
    let band = ui.masthead.rect;
    ui.drag_selection
        .on_down_at(band, Position::new(band.x + 2, band.y), 0);
    ui.drag_selection
        .on_drag_at(Position::new(band.x + 9, band.y), 0);
    assert!(ui.drag_selection.is_active());
    assert!(!shows(&ui, &mut app));
    ui.drag_selection
        .on_up_at(Position::new(band.x + 9, band.y), 0);
    assert!(ui.drag_selection.has_selection());
    assert!(!shows(&ui, &mut app));
    let body = ui.mail_read_scroll.area;
    ui.drag_selection
        .on_down_at(body, Position::new(body.x + 2, body.y + 1), 0);
    ui.drag_selection
        .on_drag_at(Position::new(body.x + 9, body.y + 1), 0);
    assert!(shows(&ui, &mut app));
    ui.drag_selection.clear();

    // Color tiers without a truecolor band surface keep native text.
    for theme in [Theme::no_color(), Theme::ansi16()] {
        let saved = std::mem::replace(&mut ui.theme, theme);
        assert!(!shows(&ui, &mut app));
        ui.theme = saved;
    }

    // Korean renders with desktop fonts; emoji falls back to native text.
    ui.masthead.title = "분기 계획 검토".into();
    assert!(shows(&ui, &mut app));
    ui.masthead.title = "분기 계획 🚀".into();
    assert!(!shows(&ui, &mut app));
}

#[test]
fn palette_action_cycles_typography_and_reports_it() {
    let desc = OUTLOOK_ACTIONS
        .all()
        .iter()
        .find(|d| d.id == OutlookActionId::CycleTypography)
        .unwrap();
    assert!(desc.label.contains("Cycle desktop masthead typography"));
    assert!(matches!(desc.id.to_action(), Action::CycleTypography));

    let (mut app, mut ui) = make_ui_test_harness();
    assert_eq!(app.config.typography, TypographyPreference::Off);
    for expected in [
        TypographyPreference::Sans,
        TypographyPreference::Serif,
        TypographyPreference::Off,
    ] {
        action::dispatch(Action::CycleTypography, &mut app, &mut ui);
        assert_eq!(app.config.typography, expected);
        assert_eq!(
            ui.toasts.current().map(|t| t.message.clone()),
            Some(format!("Desktop masthead typography: {}", expected.label()))
        );
    }
}
