//! Presentation and interaction state (`UiState`).

use std::collections::HashSet;

use bitefoundry_theme::ThemePickerLayout;
use bitefoundry_tui_chrome::{IconSet, LeaderState};
use bitefoundry_tui_mouse::{
    ClickTracker, DragDropState, DragSelectionState, HoverState, PaneDividerDrag, ScrollbarDrag,
};
use chrono::{Local, NaiveDate};
use ratatui::layout::Rect;

use crate::config::{AppConfig, DensityMode, ThemePreset};
use crate::img_preview::{self, TerminalGraphicsCaps, TerminalImageProtocol};
use crate::ui::hitmap::{DividerId, HitMap, HitTarget, ScrollbarId};
use crate::ui::keymap::Keymap;
use crate::ui::mail_view::ReaderMailContent;
use crate::ui::masthead::MastheadFrameState;
use crate::ui::nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS};
use crate::ui::overlays::{Overlay, OverlayKind};
use crate::ui::theme::Theme;
use crate::ui::toast::{TaskBoard, ToastQueue};

use super::types::{
    CalendarRangeFilter, Focus, NarrowPane, OutlookDragPayload, OutlookDropTarget,
    PendingPixelGraphic, ScrollState,
};

pub struct UiState {
    pub focus: Focus,
    pub overlays: Vec<Overlay>,
    pub hitmap: HitMap,
    pub toasts: ToastQueue,
    pub tasks: TaskBoard,
    pub keymap: Keymap,
    pub theme: Theme,
    pub active_nav_tab: usize,
    pub nav_selected: usize,
    pub nav_area: Rect,
    /// Mail folders whose subfolders are hidden in the folder pane (empty = fully expanded).
    pub collapsed_folder_ids: HashSet<String>,
    pub nav_fold_gen: u64,
    pub mail_list_scroll: ScrollState,
    pub mail_read_scroll: ScrollState,
    pub(crate) mail_reader_content: Option<ReaderMailContent>,
    /// Fixed desktop-typography masthead of the frame being drawn (empty when none).
    pub masthead: MastheadFrameState,
    pub cal_list_scroll: ScrollState,
    pub cal_detail_scroll: ScrollState,
    pub todo_list_scroll: ScrollState,
    pub todo_detail_scroll: ScrollState,
    pub show_nav_rail: bool,
    pub group_threads: bool,
    pub focused_only: bool,
    pub mail_unread_only: bool,
    pub todo_hide_completed: bool,
    pub inline_images: bool,
    pub show_link_urls: bool,
    pub zoomed_pane: Option<Focus>,
    pub leader: Option<LeaderState>,
    pub icons: IconSet,
    pub medium_reader_fullscreen: bool,
    pub narrow_pane: NarrowPane,
    pub editor_requested: bool,
    pub notify: bool,
    pub term_width: u16,
    pub term_height: u16,
    pub density: DensityMode,
    pub theme_preset: ThemePreset,
    /// Active named theme ID (from `--theme`, `config.theme_name`, or Theme Picker).
    pub active_theme_name: Option<String>,
    /// Snapshot of `theme` captured when opening the Theme Picker so `Esc` reverts losslessly.
    pub theme_before_picker: Option<Theme>,
    pub theme_picker_layout: ThemePickerLayout,
    pub theme_picker_hover: Option<usize>,
    pub kitty_keyboard_supported: bool,
    pub cal_range: CalendarRangeFilter,
    pub cal_month_cursor: NaiveDate,
    pub clicks: ClickTracker,
    pub last_click_target: Option<HitTarget>,
    pub drag_selection: DragSelectionState,
    pub divider_drag: PaneDividerDrag<DividerId>,
    pub scrollbar_drag: ScrollbarDrag<ScrollbarId>,
    pub item_drag: DragDropState<OutlookDragPayload, OutlookDropTarget>,
    pub hover: HoverState,
    pub osc52_pending: Option<String>,
    pub mouse_capture_sync_needed: bool,
    pub nav_width_override: Option<u16>,
    pub list_width_override: Option<u16>,
    pub poll_retrying: bool,
    pub spinner_tick: u8,
    pub graphics_caps: TerminalGraphicsCaps,
    pub cell_px_refresh_pending: bool,
    pub pending_pixel_graphics: Vec<PendingPixelGraphic>,
    pub active_pixel_graphics: Vec<(String, Rect, TerminalImageProtocol)>,
}

impl Default for UiState {
    fn default() -> Self {
        Self::new()
    }
}

impl UiState {
    pub fn new() -> Self {
        let today = Local::now().date_naive();
        Self {
            focus: Focus::List,
            overlays: Vec::new(),
            hitmap: HitMap::default(),
            toasts: ToastQueue::new(),
            tasks: TaskBoard::default(),
            keymap: Keymap::default_outlook(),
            theme: Theme::default(),
            active_nav_tab: TAB_MAIL,
            nav_selected: 1,
            nav_area: Rect::default(),
            collapsed_folder_ids: HashSet::new(),
            nav_fold_gen: 0,
            mail_list_scroll: ScrollState::default(),
            mail_read_scroll: ScrollState::default(),
            mail_reader_content: None,
            masthead: MastheadFrameState::default(),
            cal_list_scroll: ScrollState::default(),
            cal_detail_scroll: ScrollState::default(),
            todo_list_scroll: ScrollState::default(),
            todo_detail_scroll: ScrollState::default(),
            show_nav_rail: true,
            group_threads: true,
            focused_only: false,
            mail_unread_only: false,
            todo_hide_completed: false,
            inline_images: true,
            show_link_urls: false,
            zoomed_pane: None,
            leader: None,
            icons: IconSet::unicode(),
            medium_reader_fullscreen: false,
            narrow_pane: NarrowPane::List,
            editor_requested: false,
            notify: true,
            term_width: 120,
            term_height: 40,
            density: DensityMode::default(),
            theme_preset: ThemePreset::default(),
            active_theme_name: None,
            theme_before_picker: None,
            theme_picker_layout: ThemePickerLayout::default(),
            theme_picker_hover: None,
            kitty_keyboard_supported: false,
            cal_range: CalendarRangeFilter::AllUpcoming,
            cal_month_cursor: today,
            clicks: ClickTracker::new(),
            last_click_target: None,
            drag_selection: DragSelectionState::default(),
            divider_drag: PaneDividerDrag::new(),
            scrollbar_drag: ScrollbarDrag::new(),
            item_drag: DragDropState::new(),
            hover: HoverState::new(),
            osc52_pending: None,
            mouse_capture_sync_needed: false,
            nav_width_override: None,
            list_width_override: None,
            poll_retrying: false,
            spinner_tick: 0,
            graphics_caps: TerminalGraphicsCaps::default(),
            cell_px_refresh_pending: false,
            pending_pixel_graphics: Vec::new(),
            active_pixel_graphics: Vec::new(),
        }
    }

    pub fn from_config(config: &AppConfig) -> Self {
        Self::from_config_with_theme(config, None)
    }

    pub fn from_config_with_theme(config: &AppConfig, cli_theme: Option<&str>) -> Self {
        let mut s = Self::from_config_with_options(config, cli_theme, false);
        s.icons = IconSet::unicode();
        s
    }

    pub fn from_config_with_options(
        config: &AppConfig,
        cli_theme: Option<&str>,
        no_nerd_fonts: bool,
    ) -> Self {
        let mut s = Self::new();
        s.icons = IconSet::resolve(no_nerd_fonts);
        s.show_nav_rail = config.show_nav_rail;
        s.group_threads = config.group_threads;
        s.focused_only = config.focused_only;
        s.notify = config.notify;
        s.inline_images = config.inline_images;
        s.density = config.density;
        s.theme_preset = config.theme;
        s.active_theme_name = cli_theme
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .or_else(|| {
                config
                    .theme_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
            });
        s.theme = Theme::resolve_theme(
            config.theme,
            config.theme_name.as_deref(),
            cli_theme,
            &crate::config::config_dir(),
        );
        s.graphics_caps = img_preview::detect_graphics_caps(config.image_protocol);
        s
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoomed_pane.is_some()
    }

    /// Rendered-row scroll offset of `pane` when it is the active tab's list or detail pane
    /// (0 for overlays and the folder rail), so drag selections stay anchored to document rows.
    pub fn pane_scroll_offset(&self, pane: Rect) -> usize {
        let (list, detail) = match self.active_nav_tab {
            TAB_CALENDAR => (&self.cal_list_scroll, &self.cal_detail_scroll),
            TAB_TASKS => (&self.todo_list_scroll, &self.todo_detail_scroll),
            _ => (&self.mail_list_scroll, &self.mail_read_scroll),
        };
        let cozy_mail = self.active_nav_tab == TAB_MAIL && self.density == DensityMode::Cozy;
        if pane == detail.area {
            detail.offset
        } else if pane == list.area {
            list.offset * if cozy_mail { 2 } else { 1 }
        } else {
            0
        }
    }

    /// Scroll offset of the pane holding the current drag selection.
    pub fn selection_scroll(&self) -> usize {
        self.drag_selection
            .pane()
            .map_or(0, |pane| self.pane_scroll_offset(pane))
    }

    /// Returns the canonical theme ID currently active (used to pre-select the Theme Picker).
    pub fn current_theme_id(&self) -> String {
        if let Some(ref name) = self.active_theme_name {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        match self.theme_preset {
            ThemePreset::Auto => "midnight-dark".to_string(),
            other => other.canonical_id().to_string(),
        }
    }

    pub fn focus(&self) -> Focus {
        if !self.overlays.is_empty() {
            Focus::Overlay
        } else {
            self.focus
        }
    }

    pub fn accepts_text_input(&self) -> bool {
        self.overlays.last().is_some_and(Overlay::accepts_text)
    }

    pub fn push_overlay(&mut self, overlay: Overlay) {
        self.leader = None;
        self.clicks.reset();
        self.last_click_target = None;
        self.item_drag.cancel();
        self.drag_selection.clear();
        self.overlays.push(overlay);
    }

    pub fn close_top_overlay(&mut self) -> Option<Overlay> {
        let popped = self.overlays.pop();
        self.clicks.reset();
        self.last_click_target = None;
        if matches!(popped, Some(Overlay::ThemePicker(_))) {
            self.theme_picker_hover = None;
            self.theme_picker_layout = ThemePickerLayout::default();
        }
        popped
    }

    pub fn close_overlays_of(&mut self, kind: OverlayKind) {
        if kind == OverlayKind::ThemePicker {
            self.theme_picker_hover = None;
            self.theme_picker_layout = ThemePickerLayout::default();
        }
        let before = self.overlays.len();
        self.overlays.retain(|o| o.kind() != kind);
        if self.overlays.len() != before {
            self.clicks.reset();
            self.last_click_target = None;
        }
    }

    pub fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.toasts.info(msg);
    }

    pub fn success(&mut self, msg: impl Into<String>) {
        self.toasts.success(msg);
    }

    pub fn error(&mut self, msg: impl Into<String>) {
        self.toasts.error(msg);
    }

    pub fn bump_nav_fold_gen(&mut self) {
        self.nav_fold_gen = self.nav_fold_gen.wrapping_add(1);
    }
}
