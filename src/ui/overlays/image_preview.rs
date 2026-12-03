//! Full-screen inline terminal image preview modal (`v` / `Alt+v` or clicking `[IMG ...]`),
//! backed by [`bitefoundry_tui_preview::ImagePreviewState`] and
//! [`bitefoundry_tui_preview::draw_image_preview_modal`].

use bitefoundry_media::ActivePixelGraphic;
use bitefoundry_theme::SemanticStyles;
use bitefoundry_tui_preview::{
    draw_image_preview_modal, ImagePreviewOutcome, ImagePreviewState, ImageRenderContext,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{layout::Rect, Frame};

use crate::{
    img_preview::{self, FitBox},
    models::{MailAttachment, MailMessage},
    parser,
    ui::{
        action::Action,
        app::{AppState, PendingPixelGraphic, UiState},
        hitmap::{ButtonId, HitMap, HitTarget, ScrollbarId},
        overlays::OverlayOutcome,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewTarget {
    Mail {
        msg_id: String,
        attachment: MailAttachment,
    },
}

impl PreviewTarget {
    pub fn owner_id(&self) -> &str {
        match self {
            PreviewTarget::Mail { msg_id, .. } => msg_id,
        }
    }

    pub fn att_id(&self) -> &str {
        match self {
            PreviewTarget::Mail { attachment, .. } => &attachment.id,
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            PreviewTarget::Mail { attachment, .. } => {
                if attachment.name.trim().is_empty() {
                    format!("image_{}", attachment.id)
                } else {
                    attachment.name.clone()
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImagePreviewOverlay {
    pub items: Vec<PreviewTarget>,
    pub index: usize,
    /// Zoom percentage (`25..=300`, default `100`).
    pub zoom_pct: u16,
    pub scroll_y: u16,
    pub scroll_x: u16,
    pub error: Option<String>,
    state: ImagePreviewState,
}

impl ImagePreviewOverlay {
    pub fn from_mail_message(msg: &MailMessage, preferred_att_idx: Option<usize>) -> Option<Self> {
        let mut items = Vec::new();
        let mut start = 0usize;
        for (raw_idx, att) in parser::effective_mail_attachments(msg).iter().enumerate() {
            if img_preview::is_image_mime_or_name(&att.content_type, Some(&att.name)) {
                if preferred_att_idx == Some(raw_idx) {
                    start = items.len();
                }
                items.push(PreviewTarget::Mail {
                    msg_id: msg.id.clone(),
                    attachment: att.clone(),
                });
            }
        }
        if items.is_empty() {
            return None;
        }
        let title = items[start].display_name();
        let state = ImagePreviewState::new(title, start, items.len()).with_open_hint(false);
        Some(Self {
            items,
            index: start,
            zoom_pct: state.zoom_pct,
            scroll_y: 0,
            scroll_x: 0,
            error: None,
            state,
        })
    }

    pub fn current(&self) -> Option<&PreviewTarget> {
        self.items.get(self.index)
    }

    pub fn modal_rect(area: Rect) -> Rect {
        ImagePreviewState::modal_rect(area)
    }

    pub fn viewport_dimensions(term_width: u16, term_height: u16) -> (u16, u16) {
        ImagePreviewState::viewport_dimensions(Rect::new(0, 0, term_width, term_height))
    }

    pub fn fit_box(&self, term_width: u16, term_height: u16) -> FitBox {
        let (view_cols, view_rows) = Self::viewport_dimensions(term_width, term_height);
        FitBox::scrollable(view_cols, view_rows, self.zoom_pct)
    }

    fn sync_to_state(&mut self) {
        self.state.count = self.items.len();
        self.state.index = self.index.min(self.items.len().saturating_sub(1));
        self.state.title = self
            .current()
            .map(PreviewTarget::display_name)
            .unwrap_or_default();
        self.state.zoom_pct = self.zoom_pct;
        self.state.pan_x = self.scroll_x;
        self.state.pan_y = self.scroll_y;
        self.state.error = self.error.clone();
    }

    fn sync_from_state(&mut self) {
        self.index = self.state.index;
        self.zoom_pct = self.state.zoom_pct;
        self.scroll_x = self.state.pan_x;
        self.scroll_y = self.state.pan_y;
        self.error = self.state.error.clone();
    }

    pub fn next_image(&mut self) {
        self.sync_to_state();
        if self.state.next_image() {
            self.sync_from_state();
        }
    }

    pub fn prev_image(&mut self) {
        self.sync_to_state();
        if self.state.prev_image() {
            self.sync_from_state();
        }
    }

    pub fn zoom_in(&mut self) {
        self.sync_to_state();
        let _ = self.state.zoom_in();
        self.sync_from_state();
    }

    pub fn zoom_out(&mut self) {
        self.sync_to_state();
        let _ = self.state.zoom_out();
        self.sync_from_state();
    }

    pub fn reset_zoom(&mut self) {
        self.sync_to_state();
        self.state.reset_fit();
        self.sync_from_state();
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        self.sync_to_state();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let outcome = match action {
            Action::CloseOverlay | Action::OpenImagePreview => return OverlayOutcome::Close,
            Action::Quit
            | Action::QuitConfirm
            | Action::LoadPreviewImage
            | Action::DownloadPreviewImage
            | Action::CycleImageProtocol => return OverlayOutcome::NotHandled,
            Action::MoveUp => self.state.handle_key(key(KeyCode::Up)),
            Action::MoveDown => self.state.handle_key(key(KeyCode::Down)),
            Action::ScrollPageUp => self.state.handle_key(key(KeyCode::PageUp)),
            Action::ScrollPageDown => self.state.handle_key(key(KeyCode::PageDown)),
            Action::CursorHome | Action::ScrollTop => self.state.handle_key(key(KeyCode::Home)),
            Action::CursorEnd | Action::ScrollBottom | Action::Input('G') => {
                self.state.pan_y = u16::MAX;
                ImagePreviewOutcome::Continue
            }
            Action::CursorLeft => self.state.handle_key(key(KeyCode::Left)),
            Action::CursorRight => self.state.handle_key(key(KeyCode::Right)),
            Action::MouseScroll { delta, .. } => self.state.handle_scroll(*delta),
            Action::DownloadLatestAttachment => ImagePreviewOutcome::SaveAs,
            Action::Input(ch) => self.state.handle_key(key(KeyCode::Char(*ch))),
            _ => ImagePreviewOutcome::Continue,
        };
        self.sync_from_state();
        match outcome {
            ImagePreviewOutcome::Close => OverlayOutcome::Close,
            ImagePreviewOutcome::PrevImage
            | ImagePreviewOutcome::NextImage
            | ImagePreviewOutcome::ZoomChanged => {
                OverlayOutcome::Dispatch(Action::LoadPreviewImage)
            }
            ImagePreviewOutcome::ProtocolChanged => {
                OverlayOutcome::Dispatch(Action::CycleImageProtocol)
            }
            ImagePreviewOutcome::SaveAs => OverlayOutcome::Dispatch(Action::DownloadPreviewImage),
            ImagePreviewOutcome::Continue | ImagePreviewOutcome::OpenExternal => {
                OverlayOutcome::Handled
            }
        }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        app: &AppState,
        ui: &UiState,
        hitmap: &mut HitMap,
    ) {
        self.draw_inner(frame, area, app, ui, None, hitmap);
    }

    pub fn draw_sync(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        app: &AppState,
        ui: &mut UiState,
        hitmap: &mut HitMap,
    ) {
        let mut pending = Vec::new();
        self.draw_inner(frame, area, app, ui, Some(&mut pending), hitmap);
        ui.pending_pixel_graphics = pending;
    }

    fn draw_inner(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        app: &AppState,
        ui: &UiState,
        pending_out: Option<&mut Vec<PendingPixelGraphic>>,
        hitmap: &mut HitMap,
    ) {
        self.sync_to_state();
        self.state.protocol = ui.graphics_caps.protocol;

        let (view_cols, view_rows) = Self::viewport_dimensions(area.width, area.height);
        let (cache_key, rendered, err_opt) = if let Some(cur) = self.current() {
            let key = img_preview::preview_image_cache_key(
                cur.owner_id(),
                cur.att_id(),
                view_cols,
                view_rows,
                self.zoom_pct,
                ui.graphics_caps.cell_px,
                ui.graphics_caps.protocol,
            );
            let cached = app.image_cache.get(&key);
            let err = self
                .error
                .clone()
                .or_else(|| app.image_errors.get(&key).cloned());
            (key, cached, err)
        } else {
            (String::new(), None, self.error.clone())
        };
        self.state.error = err_opt;

        let semantic = SemanticStyles::new(ui.theme.to_tokens());
        let active_pixels: Vec<ActivePixelGraphic> = ui
            .active_pixel_graphics
            .iter()
            .map(|(k, r, p)| ActivePixelGraphic::new(k.clone(), *r, *p, 0))
            .collect();
        let hovered_pos = ui.hover.pos.map(|p| (p.x, p.y));
        let ctx = ImageRenderContext::new(&semantic, &cache_key, rendered)
            .with_graphics_caps(ui.graphics_caps)
            .with_active_pixels(&active_pixels)
            .with_hovered_pos(hovered_pos);

        let mut placements = Vec::new();
        let layout = draw_image_preview_modal(frame, area, &mut self.state, &ctx, &mut placements);
        self.scroll_x = self.state.pan_x;
        self.scroll_y = self.state.pan_y;

        if !layout.is_empty() {
            hitmap.add(layout.modal, HitTarget::OverlayBody);
            for (rect, btn) in [
                (layout.close_button, ButtonId::ConfirmCancel),
                (layout.prev_button, ButtonId::ImgPrev),
                (layout.next_button, ButtonId::ImgNext),
                (layout.zoom_out_button, ButtonId::ImgZoomOut),
                (layout.zoom_in_button, ButtonId::ImgZoomIn),
                (layout.fit_button, ButtonId::ImgZoomFit),
                (layout.protocol_button, ButtonId::ImgProtocol),
            ] {
                if rect.width > 0 && rect.height > 0 {
                    hitmap.add(rect, HitTarget::Button(btn));
                }
            }
            if let Some(geom) = layout.v_scrollbar_geom {
                hitmap.add(
                    layout.v_scrollbar,
                    HitTarget::Scrollbar {
                        id: ScrollbarId::ImagePreview,
                        geom,
                    },
                );
            }
        }

        if let Some(out) = pending_out {
            out.extend(placements.into_iter().map(|p| PendingPixelGraphic {
                cache_key: p.cache_key,
                rect: p.rect,
                protocol: p.protocol,
                payload: p.payload,
            }));
        }
    }
}

#[cfg(test)]
#[path = "image_preview_tests.rs"]
mod tests;
