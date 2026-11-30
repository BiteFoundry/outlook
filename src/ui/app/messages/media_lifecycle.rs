//! Media decoding, HTML attachment preview, daemon lifecycle, and task toast `UiMsg` handlers.

use crate::ui::overlays::html_preview::{classify_markup_content, HtmlPreviewOverlay};
use crate::ui::overlays::{Overlay, OverlayKind};
use crate::ui::toast::ToastKind;

use super::super::{AppState, UiMsg, UiState};

impl AppState {
    pub(super) fn handle_media_msg(&mut self, ui: &mut UiState, msg: UiMsg) {
        match msg {
            UiMsg::ClipboardImageEncoded {
                unix_ms,
                path,
                width,
                height,
                preview,
            } => {
                if let Some(Overlay::MailCompose(ref mut compose)) = ui.overlays.last_mut() {
                    let file_name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("outlook-pasted.png")
                        .to_string();
                    compose.attach_file(path);
                    compose.body.pending_preview = preview;
                    let prefix = if compose.body.has_no_text()
                        || compose.body.text().ends_with(['\n', ' '])
                    {
                        ""
                    } else {
                        " "
                    };
                    compose
                        .body
                        .insert_str(&format!("{prefix}[Image {unix_ms}]"));
                    compose.field = 4;
                    ui.success(format!(
                        "Attached clipboard image: {file_name} ({width}x{height})"
                    ));
                }
            }
            UiMsg::ImageDecoded {
                cache_key,
                rendered,
            } => {
                self.insert_image_cache(cache_key, rendered);
            }
            UiMsg::ImageBytesFetched { raw_key, bytes } => {
                self.insert_raw_image_cache(raw_key, bytes);
            }
            UiMsg::ImageDecodeFailed {
                cache_key,
                owner_id,
                att_id,
                error,
            } => {
                self.image_pending.remove(&cache_key);
                self.insert_image_error(cache_key, error.clone());
                if let Some(Overlay::ImagePreview(preview)) = ui.overlays.last_mut() {
                    if let Some(cur) = preview.current() {
                        if cur.owner_id() == owner_id && cur.att_id() == att_id {
                            preview.error = Some(error);
                        }
                    }
                }
            }
            UiMsg::ImageFetchReturnedHtml {
                cache_key,
                owner_id,
                att_id,
                title,
                html,
                from_preview,
            } => {
                self.image_pending.remove(&cache_key);
                self.insert_image_error(
                    cache_key,
                    "HTML content auto-routed to HTML Preview".to_string(),
                );
                let matching_preview = matches!(
                    ui.overlays.last(),
                    Some(Overlay::ImagePreview(preview))
                        if preview
                            .current()
                            .is_some_and(|c| c.owner_id() == owner_id && c.att_id() == att_id)
                );
                if matching_preview
                    || (from_preview
                        && matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_)) | None))
                {
                    ui.close_overlays_of(OverlayKind::ImagePreview);
                    ui.close_overlays_of(OverlayKind::HtmlPreview);
                    ui.push_overlay(Overlay::html_preview(HtmlPreviewOverlay::new(
                        Some(title),
                        html,
                    )));
                    ui.info("Received HTML content — opened in interactive HTML Preview");
                }
            }
            UiMsg::HtmlAttachmentLoaded {
                title,
                content_type,
                html,
            } => {
                let kind =
                    classify_markup_content(content_type.as_deref(), Some(&title), html.as_bytes());
                let mut overlay = if kind == bitefoundry_html::ContentKind::Markdown {
                    HtmlPreviewOverlay::new_markdown(Some(title), html)
                } else {
                    HtmlPreviewOverlay::new(Some(title), html)
                };
                overlay.show_link_urls = ui.show_link_urls;
                ui.close_overlays_of(OverlayKind::HtmlPreview);
                ui.push_overlay(Overlay::html_preview(overlay));
            }
            _ => {} // Pre-filtered by handle_ui_msg.
        }
    }

    pub(super) fn handle_lifecycle_msg(&mut self, ui: &mut UiState, msg: UiMsg) {
        match msg {
            UiMsg::UpdateChecked(_) => {}
            UiMsg::DaemonAttached { pid, sync_busy } => {
                self.daemon_attached = true;
                self.daemon_pid = pid;
                self.syncing = sync_busy;
                self.sync_summary = "Synced".to_string();
                self.push_focus_to_sync();
                if self.my_profile.is_none() {
                    self.spawn_me_profile_if_needed();
                }
            }
            UiMsg::DaemonDetached => {
                self.daemon_attached = false;
                self.daemon_pid = None;
                self.push_focus_to_sync();
            }
            UiMsg::StartLocalBootstrap => {
                self.daemon_attached = false;
                self.daemon_pid = None;
                self.spawn_bootstrap(ui);
            }
            UiMsg::ProfileLoaded { me, scope_warning } => {
                if let Some(u) = me {
                    self.my_email = u.email.clone().unwrap_or_default();
                    self.my_display_name = u.display_name.clone();
                    self.my_profile = Some(u);
                }
                self.emit_scope_warning_once(ui, scope_warning);
            }
            UiMsg::TaskDone {
                label,
                error,
                toast,
            } => {
                ui.tasks.finish(&label, error);
                if let Some((text, kind)) = toast {
                    match kind {
                        ToastKind::Info => ui.toasts.info(text),
                        ToastKind::Success => ui.toasts.success(text),
                        ToastKind::Warning => ui.toasts.warn(text),
                        ToastKind::Error => ui.toasts.error(text),
                    }
                }
            }
            _ => {} // Pre-filtered by handle_ui_msg.
        }
    }
}
