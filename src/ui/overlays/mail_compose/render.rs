//! Terminal rendering for [`MailComposeOverlay`].

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::{
    models::ContactItem,
    ui::{
        app::UiState,
        composer::{slice_display_window, truncate_display},
        hitmap::{ButtonId, HitMap, HitTarget},
        overlays::centered_rect,
        theme::Theme,
    },
};

use super::MailComposeOverlay;

impl MailComposeOverlay {
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        contacts: &[ContactItem],
        ui: &UiState,
        hitmap: &mut HitMap,
    ) -> Option<(u16, u16)> {
        let theme = &ui.theme;
        let rect = centered_rect(
            area,
            area.width.saturating_sub(4).min(96),
            area.height.saturating_sub(2).min(30),
        );
        bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), rect);
        hitmap.add(rect, HitTarget::OverlayBody);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::default().bg(theme.bg_elevated).fg(theme.fg))
            .title(Line::from(Span::styled(
                crate::ui::chrome::truncate_width(
                    self.title(),
                    rect.width.saturating_sub(2) as usize,
                ),
                theme.title(true),
            )))
            .border_style(theme.border_style(true));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        if inner.width < 12 || inner.height < 8 {
            return None;
        }

        let mut y = inner.y;
        let mut cursor_pos = self.draw_header_fields(frame, inner, theme, hitmap, &mut y);
        self.draw_attachments_row(frame, inner, ui, &mut y);
        if let Some(body_cursor) = self.draw_body_section(frame, inner, theme, hitmap, &mut y) {
            cursor_pos = Some(body_cursor);
        }
        self.draw_footer(frame, inner, theme, hitmap, &mut y);
        self.draw_contact_suggestions(frame, inner, contacts, theme, hitmap);

        cursor_pos
    }

    fn draw_header_fields(
        &self,
        frame: &mut Frame,
        inner: Rect,
        theme: &Theme,
        hitmap: &mut HitMap,
        y: &mut u16,
    ) -> Option<(u16, u16)> {
        let mut cursor_pos: Option<(u16, u16)> = None;
        let header_fields: [(usize, &str, &str); 4] = [
            (0, "To:      ", &self.to),
            (1, "Cc:      ", &self.cc),
            (2, "Bcc:     ", &self.bcc),
            (3, "Subject: ", &self.subject),
        ];

        for (idx, label, value) in header_fields {
            if *y >= inner.bottom().saturating_sub(4) {
                break;
            }
            let lw = UnicodeWidthStr::width(label);
            let max_v = (inner.width as usize).saturating_sub(lw + 2);
            let (shown, ccol) = if self.field == idx {
                slice_display_window(value, value.len(), max_v)
            } else {
                (truncate_display(value, max_v), 0)
            };
            let label_style = if self.field == idx {
                theme.accent_style().add_modifier(Modifier::BOLD)
            } else {
                theme.muted_style()
            };
            let line = Line::from(vec![
                Span::styled(format!(" {label}"), label_style),
                Span::raw(shown),
            ]);
            frame.render_widget(Paragraph::new(line), Rect::new(inner.x, *y, inner.width, 1));
            hitmap.add_line(inner.x, *y, inner.width, HitTarget::ComposeField(idx));
            if self.field == idx {
                cursor_pos = Some((
                    inner
                        .x
                        .saturating_add(1 + lw as u16 + ccol as u16)
                        .min(inner.right().saturating_sub(1)),
                    *y,
                ));
            }
            *y = y.saturating_add(1);
        }

        cursor_pos
    }

    fn draw_attachments_row(&self, frame: &mut Frame, inner: Rect, ui: &UiState, y: &mut u16) {
        if self.attachments.is_empty() && self.body.pending_images.is_empty() {
            return;
        }
        let theme = &ui.theme;
        let mut spans = vec![Span::styled(" Attach:  ", theme.muted_style())];
        for path in &self.attachments {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
            spans.push(Span::styled(
                format!("[FILE {name}] "),
                theme.accent_style().add_modifier(Modifier::BOLD),
            ));
        }
        for img in &self.body.pending_images {
            spans.push(Span::styled(
                format!("[IMG {} (cid)] ", img.file_name),
                Style::default()
                    .fg(theme.success)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(inner.x, *y, inner.width, 1),
        );
        *y = y.saturating_add(1);

        if ui.inline_images {
            if let Some(ref preview) = self.body.pending_preview {
                for thumb_line in preview.lines.iter().take(3) {
                    if *y >= inner.bottom().saturating_sub(4) {
                        break;
                    }
                    frame.render_widget(
                        Paragraph::new(thumb_line.clone()),
                        Rect::new(inner.x + 1, *y, inner.width.saturating_sub(1), 1),
                    );
                    *y = y.saturating_add(1);
                }
            }
        }
    }

    fn draw_body_section(
        &mut self,
        frame: &mut Frame,
        inner: Rect,
        theme: &Theme,
        hitmap: &mut HitMap,
        y: &mut u16,
    ) -> Option<(u16, u16)> {
        // Hairline separator above Body
        if *y < inner.bottom().saturating_sub(2) {
            let rule_prefix = if self.field == 4 {
                "─ Body (Markdown · Ctrl+V paste image · Ctrl+F attach · Ctrl+E $EDITOR) "
            } else {
                "─ Body (Markdown) "
            };
            let mut rule = truncate_display(rule_prefix, inner.width as usize);
            let used = UnicodeWidthStr::width(rule.as_str());
            for _ in used..(inner.width as usize) {
                rule.push('─');
            }
            let rule_style = if self.field == 4 {
                theme.accent_style()
            } else {
                theme.subtle_style()
            };
            frame.render_widget(
                Paragraph::new(Span::styled(rule, rule_style)),
                Rect::new(inner.x, *y, inner.width, 1),
            );
            *y = y.saturating_add(1);
        }

        let footer_rows: u16 = if self.error.is_some() { 2 } else { 1 };
        let body_bottom = inner.bottom().saturating_sub(footer_rows);
        if body_bottom > *y {
            let body_area = Rect::new(
                inner.x.saturating_add(1),
                *y,
                inner.width.saturating_sub(2),
                body_bottom - *y,
            );
            let body_bg = if theme.no_color {
                Style::default()
            } else {
                Style::default().bg(theme.bg_elevated).fg(theme.fg)
            };
            let body_cursor = self.body.draw_editor(
                frame,
                body_area,
                theme,
                self.field == 4,
                "Write email in Markdown…",
                body_bg,
            );
            hitmap.add(body_area, HitTarget::ComposeField(4));
            *y = body_bottom;
            if self.field == 4 {
                return body_cursor;
            }
        }
        None
    }

    fn draw_footer(
        &self,
        frame: &mut Frame,
        inner: Rect,
        theme: &Theme,
        hitmap: &mut HitMap,
        y: &mut u16,
    ) {
        if let Some(err) = &self.error {
            if *y < inner.bottom().saturating_sub(1) {
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        crate::ui::chrome::truncate_width(
                            &format!(" Error: {err}"),
                            inner.width as usize,
                        ),
                        Style::default().fg(theme.error),
                    )),
                    Rect::new(inner.x, *y, inner.width, 1),
                );
                *y = y.saturating_add(1);
            }
        }

        // Action buttons row
        if *y < inner.bottom() {
            let full_specs = [
                (" [Send (Ctrl+Enter)] ", ButtonId::ComposeSend),
                (" [+ Attach (Ctrl+F)] ", ButtonId::ComposeAttach),
                (" [Save Draft (Ctrl+S)] ", ButtonId::ComposeSaveDraft),
                (" [Cancel (Esc)] ", ButtonId::ComposeCancel),
            ];
            let compact_specs = [
                ("[Send]", ButtonId::ComposeSend),
                ("[+Attach]", ButtonId::ComposeAttach),
                ("[Draft]", ButtonId::ComposeSaveDraft),
                ("[Cancel]", ButtonId::ComposeCancel),
            ];
            let full_w: u16 = full_specs
                .iter()
                .map(|(label, _)| UnicodeWidthStr::width(*label) as u16 + 1)
                .sum();
            let btn_specs = if full_w <= inner.width.saturating_sub(1) {
                &full_specs
            } else {
                &compact_specs
            };
            let mut bx = inner.x.saturating_add(1);
            for (idx, (label, btn_id)) in btn_specs.iter().enumerate() {
                let w = UnicodeWidthStr::width(*label) as u16;
                if bx.saturating_add(w) > inner.right() {
                    break;
                }
                let st = if self.field == 5 && self.button_idx == idx {
                    theme.selection()
                } else if idx == 0 {
                    theme.accent_style().add_modifier(Modifier::BOLD)
                } else {
                    theme.muted_style()
                };
                let r = Rect::new(bx, *y, w, 1);
                frame.render_widget(Paragraph::new(Span::styled(*label, st)), r);
                hitmap.add(r, HitTarget::Button(*btn_id));
                bx = bx.saturating_add(w + 1);
            }
        }
    }

    fn draw_contact_suggestions(
        &self,
        frame: &mut Frame,
        inner: Rect,
        contacts: &[ContactItem],
        theme: &Theme,
        hitmap: &mut HitMap,
    ) {
        // Render live Contacts/Directory autocomplete dropdown OVER the body when typing in To/Cc/Bcc
        let suggestions = self.matching_contacts(contacts);
        if self.field > 2 || suggestions.is_empty() {
            return;
        }
        let anchor_y = inner.y + (self.field as u16) + 1;
        let drop_h = (suggestions.len() as u16 + 2).min(inner.bottom().saturating_sub(anchor_y));
        if drop_h < 3 {
            return;
        }
        let drop_w = inner.width.saturating_sub(10).clamp(24, 68);
        let drop_rect = Rect::new(inner.x.saturating_add(10), anchor_y, drop_w, drop_h);
        bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), drop_rect);
        hitmap.add(drop_rect, HitTarget::OverlayBody);
        let drop_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::default().bg(theme.bg_sidebar).fg(theme.fg))
            .title(Line::from(Span::styled(
                " Contacts · Tab/Enter Insert ",
                theme.muted_style(),
            )))
            .border_style(theme.border_style(true));
        let drop_inner = drop_block.inner(drop_rect);
        frame.render_widget(drop_block, drop_rect);

        let active_sel = self.suggestion_idx.min(suggestions.len() - 1);
        for (i, (contact, email)) in suggestions.iter().enumerate() {
            if i as u16 >= drop_inner.height {
                break;
            }
            let ry = drop_inner.y + i as u16;
            let is_sel = i == active_sel;
            let style = if is_sel {
                theme.selection()
            } else {
                Style::default()
            };
            let tag = if contact.source == "directory" {
                "[Dir]"
            } else {
                "[Contact]"
            };
            let label = format!(" {} <{}> {tag}", contact.display_name, email);
            frame.render_widget(
                Paragraph::new(Span::styled(
                    crate::ui::chrome::truncate_width(&label, drop_inner.width as usize),
                    style,
                )),
                Rect::new(drop_inner.x, ry, drop_inner.width, 1),
            );
            hitmap.add_line(
                drop_inner.x,
                ry,
                drop_inner.width,
                HitTarget::ComposeContactSuggestion(i),
            );
        }
    }
}
