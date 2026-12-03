//! Interactive native HTML & Markdown viewer modal (`H` on emails, `.html`/`.htm`/`.md`
//! attachments, or auto-routed when an image preview fetch returns HTML bytes),
//! backed by [`bitefoundry_tui_preview::HtmlPreviewState`] and
//! [`bitefoundry_tui_preview::draw_html_preview_modal`].

use std::fmt;
use std::ops::{Deref, DerefMut};

use bitefoundry_html::{ContentKind, HtmlTheme};
use bitefoundry_media::ActivePixelGraphic;
use bitefoundry_theme::SemanticStyles;
use bitefoundry_tui_preview::{
    draw_html_preview_modal, html_theme_from_tokens, HtmlPreviewOutcome, HtmlPreviewState,
    HtmlRenderContext,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{layout::Rect, Frame};

use crate::ui::{
    action::Action,
    app::{PendingPixelGraphic, UiState},
    hitmap::{ButtonId, HitMap, HitTarget, ScrollbarId},
    overlays::OverlayOutcome,
    theme::Theme,
};

/// Returns `true` when MIME type or filename identifies HTML content.
pub fn is_html_mime_or_name(content_type: &str, file_name: Option<&str>) -> bool {
    let mime = (!content_type.trim().is_empty()).then_some(content_type);
    bitefoundry_html::sniff_content_kind(mime, file_name, None) == ContentKind::Html
        || bitefoundry_html::sniff_content_kind(None, file_name, None) == ContentKind::Html
}

/// Returns `true` when MIME type or filename identifies Markdown content.
pub fn is_markdown_mime_or_name(content_type: &str, file_name: Option<&str>) -> bool {
    let mime = (!content_type.trim().is_empty()).then_some(content_type);
    bitefoundry_html::sniff_content_kind(mime, file_name, None) == ContentKind::Markdown
        || bitefoundry_html::sniff_content_kind(None, file_name, None) == ContentKind::Markdown
}

/// Returns `true` when MIME type or filename identifies previewable markup (HTML or Markdown).
pub fn is_markup_mime_or_name(content_type: &str, file_name: Option<&str>) -> bool {
    is_html_mime_or_name(content_type, file_name)
        || is_markdown_mime_or_name(content_type, file_name)
}

/// Classifies fetched markup attachment bytes as HTML or Markdown while honoring explicit
/// Markdown filenames when servers send `text/plain` or `application/octet-stream`.
pub fn classify_markup_content(
    content_type: Option<&str>,
    file_name: Option<&str>,
    bytes: &[u8],
) -> ContentKind {
    let mime = content_type.map(str::trim).filter(|s| !s.is_empty());
    let kind = bitefoundry_html::sniff_content_kind(mime, file_name, Some(bytes));
    if kind == ContentKind::PlainText
        && bitefoundry_html::sniff_content_kind(None, file_name, Some(bytes))
            == ContentKind::Markdown
    {
        ContentKind::Markdown
    } else {
        kind
    }
}

/// Maps Outlook's active `Theme` palette onto `bitefoundry_html::HtmlTheme`.
pub fn html_theme_from_ui(theme: &Theme) -> HtmlTheme {
    html_theme_from_tokens(&theme.to_tokens())
}

/// Interactive HTML Preview overlay backed by [`bitefoundry_tui_preview::HtmlPreviewState`].
pub struct HtmlPreviewOverlay {
    pub state: HtmlPreviewState,
    pub content_area: Rect,
    pub last_viewport_height: u16,
}

impl Deref for HtmlPreviewOverlay {
    type Target = HtmlPreviewState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl DerefMut for HtmlPreviewOverlay {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

impl fmt::Debug for HtmlPreviewOverlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.state.fmt(f)
    }
}

impl HtmlPreviewOverlay {
    fn from_state(state: HtmlPreviewState) -> Self {
        Self {
            state,
            content_area: Rect::default(),
            last_viewport_height: 20,
        }
    }

    pub fn new(title: Option<String>, raw_html: String) -> Self {
        Self::from_state(HtmlPreviewState::new(title, raw_html))
    }

    pub fn new_markdown(title: Option<String>, raw_md: String) -> Self {
        Self::from_state(HtmlPreviewState::new_markdown(title, raw_md))
    }

    pub fn from_content(title: Option<String>, kind: ContentKind, raw: String) -> Self {
        Self::from_state(HtmlPreviewState::from_content(title, kind, raw))
    }

    pub fn modal_rect(area: Rect) -> Rect {
        HtmlPreviewState::modal_rect(area)
    }

    pub fn is_editing_input(&self) -> bool {
        self.state.is_editing_input()
    }

    pub fn title_or_default(&self) -> String {
        self.state.title().to_string()
    }

    fn map_outcome(outcome: HtmlPreviewOutcome) -> OverlayOutcome {
        match outcome {
            HtmlPreviewOutcome::Close => OverlayOutcome::Close,
            HtmlPreviewOutcome::OpenInBrowser => OverlayOutcome::Dispatch(Action::ServeHtmlPreview),
            HtmlPreviewOutcome::OpenUrl(url) => OverlayOutcome::Dispatch(Action::OpenUrl(url)),
            HtmlPreviewOutcome::Toast(msg) => OverlayOutcome::Dispatch(Action::ShowToast(msg)),
            HtmlPreviewOutcome::CopyRaw => OverlayOutcome::Dispatch(Action::CopyPreviewSource),
            HtmlPreviewOutcome::Continue
            | HtmlPreviewOutcome::ToggleMode
            | HtmlPreviewOutcome::ScrollChanged
            | HtmlPreviewOutcome::RequestReRender => OverlayOutcome::Handled,
        }
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        if matches!(
            action,
            Action::Quit
                | Action::QuitConfirm
                | Action::CopyPreviewSource
                | Action::ServeHtmlPreview
                | Action::OpenUrl(_)
                | Action::ShowToast(_)
        ) {
            return OverlayOutcome::NotHandled;
        }

        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        if self.state.is_editing_input() {
            let outcome = match action {
                Action::Input(ch) => self.state.handle_key(key(KeyCode::Char(*ch))),
                Action::Paste(text) => self.state.handle_paste(text),
                Action::Backspace => self.state.handle_key(key(KeyCode::Backspace)),
                Action::Activate | Action::OverlaySubmit => {
                    self.state.handle_key(key(KeyCode::Enter))
                }
                Action::CloseOverlay => self.state.handle_key(key(KeyCode::Esc)),
                Action::Tab => self.state.handle_key(key(KeyCode::Tab)),
                Action::PrevFocus => self.state.handle_key(key(KeyCode::BackTab)),
                Action::MouseScroll { delta, .. } => self.state.handle_scroll(*delta),
                _ => HtmlPreviewOutcome::Continue,
            };
            return Self::map_outcome(outcome);
        }

        let outcome = match action {
            Action::CloseOverlay => self.state.handle_key(key(KeyCode::Esc)),
            Action::Tab => self.state.handle_key(key(KeyCode::Tab)),
            Action::PrevFocus => self.state.handle_key(key(KeyCode::BackTab)),
            Action::Activate | Action::OverlaySubmit => self.state.handle_key(key(KeyCode::Enter)),
            Action::SpaceAction => self.state.handle_key(key(KeyCode::Char(' '))),
            Action::MoveUp | Action::Input('k') => self.state.handle_scroll(-1),
            Action::MoveDown | Action::Input('j') => self.state.handle_scroll(1),
            Action::ScrollPageUp => {
                let step = i32::from(self.last_viewport_height.saturating_sub(2).max(6));
                self.state.handle_scroll(-step)
            }
            Action::ScrollPageDown => {
                let step = i32::from(self.last_viewport_height.saturating_sub(2).max(6));
                self.state.handle_scroll(step)
            }
            Action::CursorHome | Action::ScrollTop => self.state.handle_key(key(KeyCode::Home)),
            Action::CursorEnd | Action::ScrollBottom => self.state.handle_key(key(KeyCode::End)),
            Action::MouseScroll { delta, .. } => self.state.handle_scroll(*delta),
            Action::Input(ch) => self.state.handle_key(key(KeyCode::Char(*ch))),
            _ => HtmlPreviewOutcome::Continue,
        };
        Self::map_outcome(outcome)
    }

    /// Translates terminal `(column, row)` coordinates within `self.content_area` to
    /// document `(line_index, col)` and invokes `HtmlViewSession::click_at`.
    pub fn click_at_screen(&mut self, column: u16, row: u16) -> OverlayOutcome {
        let layout = self.state.last_layout;
        if layout.viewport.width == 0 || layout.viewport.height == 0 {
            return OverlayOutcome::Handled;
        }
        Self::map_outcome(self.state.handle_mouse_click(column, row, &layout))
    }

    /// Directly invokes `HtmlViewSession::click_at(line_index, col)` and applies effects.
    pub fn click_at_content(&mut self, line_index: usize, col: u16) -> OverlayOutcome {
        let layout = self.state.last_layout;
        if layout.viewport.width == 0 || layout.viewport.height == 0 {
            return OverlayOutcome::Handled;
        }
        let Some(rel_y) = line_index.checked_sub(usize::from(self.state.session.scroll_y)) else {
            return OverlayOutcome::Handled;
        };
        if rel_y >= usize::from(layout.viewport.height) || col >= layout.viewport.width {
            return OverlayOutcome::Handled;
        }
        let screen_col = layout.viewport.x.saturating_add(col);
        let screen_row = layout.viewport.y.saturating_add(rel_y as u16);
        Self::map_outcome(
            self.state
                .handle_mouse_click(screen_col, screen_row, &layout),
        )
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, ui: &mut UiState, hitmap: &mut HitMap) {
        let saved_show_urls = self.state.show_link_urls;
        self.state.show_link_urls = saved_show_urls || ui.show_link_urls;

        let semantic = SemanticStyles::new(ui.theme.to_tokens());
        let active_pixels: Vec<ActivePixelGraphic> = ui
            .active_pixel_graphics
            .iter()
            .map(|(k, r, p)| ActivePixelGraphic::new(k.clone(), *r, *p, 0))
            .collect();
        let ctx = HtmlRenderContext::new(&semantic)
            .with_graphics_caps(ui.graphics_caps)
            .with_active_pixels(&active_pixels)
            .with_hovered_pos(ui.hover.pos.map(|p| (p.x, p.y)));

        let mut placements = Vec::new();
        let layout = draw_html_preview_modal(frame, area, &mut self.state, &ctx, &mut placements);
        self.state.show_link_urls = saved_show_urls;
        self.content_area = layout.viewport;
        if layout.viewport.height > 0 {
            self.last_viewport_height = layout.viewport.height;
        }

        if !layout.is_empty() {
            hitmap.add(layout.modal, HitTarget::OverlayBody);
            if layout.viewport.width > 0 && layout.viewport.height > 0 {
                hitmap.add(layout.viewport, HitTarget::HtmlPreviewBody);
            }
            if let Some(geom) = layout.scrollbar_geom {
                hitmap.add(
                    layout.scrollbar,
                    HitTarget::Scrollbar {
                        id: ScrollbarId::HtmlPreview,
                        geom,
                    },
                );
            }
            for (rect, btn) in [
                (layout.mode_button, ButtonId::HtmlToggleRaw),
                (layout.browser_button, ButtonId::HtmlOpenBrowser),
                (layout.close_button, ButtonId::ConfirmCancel),
            ] {
                if rect.width > 0 && rect.height > 0 {
                    hitmap.add(rect, HitTarget::Button(btn));
                }
            }
        }

        ui.pending_pixel_graphics
            .extend(placements.into_iter().map(|p| PendingPixelGraphic {
                cache_key: p.cache_key,
                rect: p.rect,
                protocol: p.protocol,
                payload: p.payload,
            }));
    }
}

#[cfg(test)]
#[path = "html_preview_tests.rs"]
mod tests;
