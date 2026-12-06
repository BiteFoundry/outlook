//! Opt-in fixed desktop-typography masthead for the mail reader (`typography = "sans" | "serif"`).
//!
//! With typography on and a reader body at least [`MIN_READER_ROWS`] tall, the thread subject
//! leaves the scrolled stream for a fixed [`MASTHEAD_ROWS`]-row band under the reader toolbar.
//! The band always carries the native subject (drag-copy, headless frames, fallback) with the
//! flag/importance/count badges beside it. When the terminal shows pixel graphics on a color
//! surface, a desktop-font rendering of the subject is placed over the title part of the band.
//! Font faces come from [`TypographyPreference::font_role`], so new faces need no change here.

use std::sync::Arc;

use bitefoundry_media::{render_typo_slot, DecodedImageCache, TypoSlot, TypographyPreference};
use ratatui::{
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
    Frame,
};

use crate::{
    img_preview::{color_to_rgb, ActivePixelGraphic},
    ui::{app::UiState, render::toast_occupied_rect, theme::Theme},
};

/// Rows of the fixed masthead band.
pub const MASTHEAD_ROWS: u16 = 2;
/// Shortest reader body that gets a masthead; shorter bodies keep the subject in the stream.
pub const MIN_READER_ROWS: u16 = 8;
/// Columns left of the title, matching the stream's two-column indent.
const TITLE_INSET: u16 = 2;

/// Masthead geometry of the frame being drawn; reset before every frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MastheadFrameState {
    /// The fixed band, also the subject's selection pane (scroll offset 0). Empty: no masthead.
    pub rect: Rect,
    /// Part of the band holding the subject text and its desktop-font graphic (badges excluded).
    pub title_rect: Rect,
    /// Subject shown in the band.
    pub title: String,
}

/// Splits `area` into the masthead band and the body below it, or `None` when typography is
/// off or `area` is shorter than [`MIN_READER_ROWS`].
pub fn split_reader_with_masthead(
    area: Rect,
    typography: TypographyPreference,
) -> Option<(Rect, Rect)> {
    if !typography.is_enabled() || area.height < MIN_READER_ROWS {
        return None;
    }
    let band = Rect {
        height: MASTHEAD_ROWS,
        ..area
    };
    let body = Rect {
        y: area.y + MASTHEAD_ROWS,
        height: area.height - MASTHEAD_ROWS,
        ..area
    };
    Some((band, body))
}

/// The opaque bar surface under the band, or `None` to leave the canvas as it is (no-color,
/// non-truecolor tiers, or themes without a tonal bar surface).
fn band_surface(theme: &Theme) -> Option<(u8, u8, u8)> {
    match theme.bar_surface_bg() {
        Color::Rgb(r, g, b) if !theme.no_color => Some((r, g, b)),
        _ => None,
    }
}

/// Paints the band: the bar surface, the native subject inside the title rect and `badges`
/// right-aligned beside it. Returns the frame state.
pub fn draw_masthead(
    frame: &mut Frame,
    band: Rect,
    title: &str,
    badges: Vec<Span<'static>>,
    theme: &Theme,
) -> MastheadFrameState {
    let surface_bg = band_surface(theme);
    let surface = surface_bg.map_or_else(Style::default, |(r, g, b)| {
        Style::default().bg(Color::Rgb(r, g, b))
    });
    if surface_bg.is_some() {
        frame.render_widget(Block::default().style(surface), band);
    }
    let badge_w = (Line::from(badges.clone()).width() as u16).min(band.width / 2);
    let title_rect = Rect {
        x: band.x + TITLE_INSET.min(band.width),
        width: band.width.saturating_sub(TITLE_INSET + badge_w),
        ..band
    };
    frame.render_widget(
        Paragraph::new(title.to_string())
            .style(
                surface
                    .patch(theme.subject_style())
                    .add_modifier(Modifier::BOLD),
            )
            .wrap(Wrap { trim: true }),
        title_rect,
    );
    if badge_w > 0 {
        frame.render_widget(
            Paragraph::new(Line::from(badges)).alignment(Alignment::Right),
            Rect {
                x: title_rect.right(),
                width: band.right().saturating_sub(title_rect.right()),
                height: 1,
                ..band
            },
        );
    }
    MastheadFrameState {
        rect: band,
        title_rect,
        title: title.to_string(),
    }
}

/// `true` while something is drawn over (or selected in) the band, so the native subject must
/// show: an overlay, a toast over the band, the which-key popup, a drag ghost, a subject
/// selection, or a theme without color.
fn band_obstructed(ui: &UiState) -> bool {
    let band = ui.masthead.rect;
    let screen = Rect::new(0, 0, ui.term_width, ui.term_height);
    let toast_over = ui
        .toasts
        .current()
        .and_then(|toast| toast_occupied_rect(screen, &toast.message))
        .is_some_and(|toast| toast.intersects(band));
    let title_selected = ui.drag_selection.is_active_or_selected()
        && ui
            .drag_selection
            .pane()
            .is_some_and(|pane| pane.intersects(band));
    !ui.overlays.is_empty()
        || toast_over
        || ui.leader.is_some()
        || ui.item_drag.is_active()
        || title_selected
        || ui.theme.no_color
        || ui.theme.ansi16_only
}

/// The desktop-font graphic of this frame's masthead and its payload, or `None` while the
/// native subject should show (see [`band_obstructed`]), fonts are still warming up, or the
/// terminal/title cannot render it. Call after the frame is drawn.
pub fn prepare_masthead_pixel(
    ui: &UiState,
    typography: TypographyPreference,
    cache: &mut DecodedImageCache,
) -> Option<(ActivePixelGraphic, Arc<str>)> {
    let font = typography.font_role()?;
    let state = &ui.masthead;
    if state.title_rect.is_empty() || band_obstructed(ui) || !bitefoundry_media::fonts_ready() {
        return None;
    }
    let bg = band_surface(&ui.theme)?;
    let slot = TypoSlot {
        font,
        ..TypoSlot::heading(
            &state.title,
            color_to_rgb(ui.theme.fg_primary, (235, 235, 240)),
            Some(bg),
        )
    };
    let graphic = render_typo_slot(&slot, state.title_rect, ui.graphics_caps, cache).ok()??;
    let payload = cache.get(&graphic.cache_key)?.pixel_payload.clone()?;
    Some((graphic, payload))
}
