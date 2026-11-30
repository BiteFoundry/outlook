//! Search, modal overlay dispatch, theme picker handling, and inline/HTML/image previews.

use std::path::PathBuf;

use crate::img_preview;
use crate::parser;
use crate::sync::SyncCommand;
use crate::ui::app::{AppState, Focus, NarrowPane, UiState};
use crate::ui::nav_pane::TAB_MAIL;
use crate::ui::overlays::html_preview::HtmlPreviewOverlay;
use crate::ui::overlays::image_preview::ImagePreviewOverlay;
use crate::ui::overlays::search::SearchOverlay;
use crate::ui::overlays::{Overlay, OverlayKind, OverlayOutcome};
use crate::ui::theme::Theme;

use super::{dispatch, Action, DispatchOutcome};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> DispatchOutcome {
    match action {
        // Search
        Action::OpenSearch => {
            ui.close_overlays_of(OverlayKind::Search);
            ui.push_overlay(Overlay::search());
        }
        Action::OpenSearchWithQuery(query) => {
            ui.close_overlays_of(OverlayKind::Search);
            let search = SearchOverlay {
                query: query.clone(),
                ..SearchOverlay::default()
            };
            ui.push_overlay(Overlay::Search(search));
            if !query.trim().is_empty() {
                app.search_local_mail(ui, query);
            }
        }
        Action::SearchLocalMail(query) => {
            app.search_local_mail(ui, query);
        }
        Action::SearchRemoteMail(query) => {
            app.search_remote_mail(ui, query);
        }
        Action::JumpToSearchHit(idx) => {
            if let Some(hit) = app.search_results.get(idx).cloned() {
                ui.active_nav_tab = TAB_MAIL;
                let stored_msg = app.storage.get_mail_message(&hit.id).ok().flatten();
                let target_folder = hit
                    .folder_id
                    .clone()
                    .or_else(|| stored_msg.as_ref().and_then(|m| m.folder_id.clone()));
                if let Some(fid) = target_folder {
                    app.select_mail_folder(ui, fid);
                } else {
                    app.pinned_mail = None;
                    app.bump_mail_gen();
                }
                let mut needs_hydrate = true;
                if let Some(msg) = stored_msg {
                    needs_hydrate = !msg.body_loaded;
                    if ui.focused_only && !msg.is_focused() {
                        ui.focused_only = false;
                    }
                    app.pinned_mail = Some(msg.clone());
                    if !app.mail_messages.iter().any(|m| m.id == msg.id) {
                        app.mail_messages
                            .insert(0, AppState::mail_summary_from(&msg));
                    }
                    app.cache_loaded_mail_detail(msg);
                }
                app.set_active_mail_id(Some(hit.id.clone()));
                app.sync_displayed_mail_details(ui.group_threads, false);
                app.push_focus_to_sync();
                if needs_hydrate {
                    app.sync_ctrl.request(SyncCommand::HydrateMessage {
                        message_id: hit.id.clone(),
                    });
                }
                app.sync_mail_list_selection_to_active(ui);
                ui.mail_read_scroll.offset = 0;
                ui.set_focus(Focus::Reader);
            }
        }

        // Overlays
        Action::OpenOverlay(kind) => {
            ui.close_overlays_of(kind);
            match kind {
                OverlayKind::CommandPalette => ui.push_overlay(Overlay::command_palette()),
                OverlayKind::Settings => ui.push_overlay(Overlay::settings()),
                OverlayKind::ThemePicker => {
                    let dirs = bitefoundry_theme::default_theme_dirs(&crate::config::config_dir());
                    let dir_refs: Vec<&std::path::Path> =
                        dirs.iter().map(PathBuf::as_path).collect();
                    let catalog = bitefoundry_theme::discover_themes(&dir_refs);
                    let current_id = ui.current_theme_id();
                    ui.theme_before_picker = Some(ui.theme.clone());
                    ui.theme_picker_hover = None;
                    ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
                    let picker = bitefoundry_theme::ThemePickerState::new(catalog, &current_id);
                    ui.push_overlay(Overlay::theme_picker(picker));
                }
                OverlayKind::Search => ui.push_overlay(Overlay::search()),
                OverlayKind::Attachments => ui.push_overlay(Overlay::attachments()),
                OverlayKind::PathInput => ui.push_overlay(Overlay::path_input()),
                OverlayKind::FilePicker => ui.push_overlay(Overlay::file_picker()),
                OverlayKind::Links => {
                    let _ = dispatch(Action::OpenLinkExtractor, app, ui);
                }
                OverlayKind::MailCompose => {
                    let _ = dispatch(Action::OpenMailCompose, app, ui);
                }
                OverlayKind::EventForm => ui.push_overlay(Overlay::event_form()),
                OverlayKind::Help => ui.push_overlay(Overlay::help()),
                OverlayKind::ImagePreview => {
                    let _ = dispatch(Action::OpenImagePreview, app, ui);
                }
                OverlayKind::HtmlPreview => {
                    let _ = dispatch(Action::OpenHtmlPreview, app, ui);
                }
                _ => {}
            }
        }
        Action::CloseOverlay => {
            if ui.leader.take().is_some() {
                return DispatchOutcome::Handled(false);
            }
            if ui.zoomed_pane.take().is_some() {
                return DispatchOutcome::Handled(false);
            }
            if ui.medium_reader_fullscreen {
                ui.medium_reader_fullscreen = false;
                ui.set_focus(Focus::List);
            } else if ui.focus() == Focus::Reader {
                ui.set_focus(Focus::List);
                ui.narrow_pane = NarrowPane::List;
            }
        }
        Action::ShowToast(msg) => ui.info(msg),

        // Inline images & preview
        Action::ToggleInlineImages => {
            ui.inline_images = !ui.inline_images;
            app.config.inline_images = ui.inline_images;
            let _ = app.config.save();
            ui.info(if ui.inline_images {
                "Inline image previews: On"
            } else {
                "Inline image previews: Off"
            });
        }
        Action::OpenImagePreview => {
            if let Some(msg) = app.active_mail() {
                if let Some(overlay) = ImagePreviewOverlay::from_mail_message(msg, None) {
                    ui.close_overlays_of(OverlayKind::ImagePreview);
                    ui.push_overlay(Overlay::ImagePreview(overlay));
                    load_current_preview_image(app, ui);
                } else {
                    ui.info("No image attachments in selected email");
                }
            }
        }
        Action::OpenMailImagePreview {
            msg_id,
            attach_index,
        } => {
            if let Some(msg) = app.resolve_mail_for_action(&msg_id) {
                if let Some(overlay) = ImagePreviewOverlay::from_mail_message(&msg, attach_index) {
                    ui.close_overlays_of(OverlayKind::ImagePreview);
                    ui.push_overlay(Overlay::ImagePreview(overlay));
                    load_current_preview_image(app, ui);
                }
            }
        }
        Action::LoadPreviewImage => {
            load_current_preview_image(app, ui);
        }
        Action::CycleImageProtocol => {
            ui.graphics_caps.protocol = ui.graphics_caps.protocol.next_manual();
            app.config.image_protocol = match ui.graphics_caps.protocol {
                img_preview::TerminalImageProtocol::Kitty => {
                    crate::config::ImageProtocolPreference::Kitty
                }
                img_preview::TerminalImageProtocol::ITerm2 => {
                    crate::config::ImageProtocolPreference::Iterm2
                }
                img_preview::TerminalImageProtocol::Sixel => {
                    crate::config::ImageProtocolPreference::Sixel
                }
                img_preview::TerminalImageProtocol::Halfblock => {
                    crate::config::ImageProtocolPreference::Halfblock
                }
            };
            let _ = app.config.save();
            ui.info(format!(
                "Image protocol: {}",
                ui.graphics_caps.protocol.label()
            ));
            load_current_preview_image(app, ui);
        }
        Action::DownloadPreviewImage => {
            if let Some(Overlay::ImagePreview(ref preview)) = ui.overlays.last() {
                if let Some(cur) = preview.current() {
                    let msg_id = cur.owner_id().to_string();
                    let att_id = cur.att_id().to_string();
                    if let Some(msg) = app.resolve_mail_for_action(&msg_id) {
                        if let Some(idx) = parser::effective_mail_attachments(&msg)
                            .iter()
                            .position(|a| a.id == att_id)
                        {
                            app.download_mail_attachment(ui, msg_id, idx);
                        }
                    }
                }
            }
        }
        Action::OpenHtmlPreview => {
            if let Some(msg) = app.active_mail().cloned() {
                let title = msg.effective_subject().to_string();
                let html = if !msg.body_html.trim().is_empty() {
                    Some(msg.body_html)
                } else if !msg.body_plain.trim().is_empty() {
                    Some(format!("<pre>{}</pre>", escape_html_text(&msg.body_plain)))
                } else if !msg.preview.trim().is_empty() {
                    Some(format!("<pre>{}</pre>", escape_html_text(&msg.preview)))
                } else {
                    None
                };
                if let Some(html) = html {
                    ui.close_overlays_of(OverlayKind::HtmlPreview);
                    let mut overlay = HtmlPreviewOverlay::new(Some(title), html);
                    overlay.show_link_urls = ui.show_link_urls;
                    ui.push_overlay(Overlay::html_preview(overlay));
                } else {
                    ui.info("Selected email has no HTML content");
                }
            } else {
                ui.info("Select an email to open HTML preview");
            }
        }
        Action::OpenMailHtmlAttachment {
            msg_id,
            attach_index,
        } => {
            app.open_mail_html_attachment(ui, msg_id, attach_index);
        }
        Action::ServeHtmlPreview => {
            if let Some(Overlay::HtmlPreview(preview)) = ui.overlays.last() {
                let title = preview.title_or_default();
                let html = preview.session.serve_html();
                app.serve_html_in_browser(ui, title, html);
            }
        }
        other => return DispatchOutcome::Unhandled(other),
    }

    DispatchOutcome::Handled(false)
}

fn escape_html_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn handle_theme_picker_action(
    picker: &mut bitefoundry_theme::ThemePickerState,
    action: &Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> OverlayOutcome {
    let wheel_step = match action {
        Action::MouseScroll { delta, .. } if *delta < 0 => Some(Action::MoveUp),
        Action::MouseScroll { delta, .. } if *delta > 0 => Some(Action::MoveDown),
        _ => None,
    };
    let effective = wheel_step.as_ref().unwrap_or(action);

    match effective {
        Action::MoveUp | Action::PrevFocus => {
            if let Some(tokens) = picker.move_up().map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::MoveDown | Action::Tab => {
            if let Some(tokens) = picker.move_down().map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::ScrollPageUp => {
            if let Some(tokens) = picker.page_up(8).map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::ScrollPageDown => {
            if let Some(tokens) = picker.page_down(8).map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::ScrollTop => {
            let jump = picker.filtered.len().max(1);
            if let Some(tokens) = picker.page_up(jump).map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::ScrollBottom => {
            let jump = picker.filtered.len().max(1);
            if let Some(tokens) = picker.page_down(jump).map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::OpenSearch if !picker.filter_active => {
            picker.filter_active = true;
            OverlayOutcome::Handled
        }
        Action::Input('/') if !picker.filter_active => {
            picker.filter_active = true;
            OverlayOutcome::Handled
        }
        Action::Input(ch) if picker.filter_active => {
            if let Some(tokens) = picker.push_filter_char(*ch).map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::Paste(text) if picker.filter_active => {
            let mut last_tokens = None;
            for ch in text.chars() {
                if !ch.is_control() {
                    if let Some(entry) = picker.push_filter_char(ch) {
                        last_tokens = Some(entry.tokens.clone());
                    }
                }
            }
            if let Some(tokens) = last_tokens {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::Backspace if picker.filter_active || !picker.query.is_empty() => {
            if let Some(tokens) = picker.pop_filter_char().map(|e| e.tokens.clone()) {
                ui.theme = Theme::from_tokens(&tokens);
            }
            OverlayOutcome::Handled
        }
        Action::Activate | Action::OverlaySubmit => {
            confirm_theme_picker(picker, app, ui);
            OverlayOutcome::Close
        }
        Action::CloseOverlay => {
            if picker.filter_active || !picker.query.is_empty() {
                if let Some(tokens) = picker.clear_filter().map(|e| e.tokens.clone()) {
                    ui.theme = Theme::from_tokens(&tokens);
                }
                OverlayOutcome::Handled
            } else {
                cancel_theme_picker(picker, app, ui);
                OverlayOutcome::Close
            }
        }
        Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
        _ => OverlayOutcome::Handled,
    }
}

pub(super) fn confirm_theme_picker(
    picker: &mut bitefoundry_theme::ThemePickerState,
    app: &mut AppState,
    ui: &mut UiState,
) {
    if let Some(entry) = picker.confirm() {
        let id = entry.id.clone();
        let label = entry.label.clone();
        let tokens = entry.tokens.clone();
        ui.theme = Theme::from_tokens(&tokens);
        ui.active_theme_name = Some(id.clone());
        ui.theme_before_picker = None;
        app.config.theme_name = Some(id);
        let _ = app.config.save();
        app.clear_rendered_image_cache();
        ui.info(format!("Theme: {label}"));
    } else {
        ui.theme_before_picker = None;
    }
    ui.theme_picker_hover = None;
    ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
}

pub(super) fn cancel_theme_picker(
    picker: &bitefoundry_theme::ThemePickerState,
    app: &AppState,
    ui: &mut UiState,
) {
    if let Some(orig) = ui.theme_before_picker.take() {
        ui.theme = orig;
    } else if let Some(entry) = picker.original_entry() {
        ui.theme = Theme::from_tokens(&entry.tokens);
    } else if let Some(orig_id) = picker.original_id() {
        ui.theme = Theme::resolve_theme(
            app.config.theme,
            Some(orig_id),
            None,
            &crate::config::config_dir(),
        );
    }
    ui.theme_picker_hover = None;
    ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
}

pub fn load_current_preview_image(app: &mut AppState, ui: &mut UiState) {
    let Some(Overlay::ImagePreview(ref preview)) = ui.overlays.last() else {
        return;
    };
    let Some(target) = preview.current().cloned() else {
        return;
    };
    let fit = preview.fit_box(ui.term_width, ui.term_height);
    let caps = ui.graphics_caps;
    let bg_rgb = img_preview::color_to_rgb(ui.theme.bg_elevated, (28, 32, 46));
    app.request_preview_image(&target, fit, caps, bg_rgb);
}
