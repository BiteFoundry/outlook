//! Root UI module facade: exports leaf chrome helpers, top-level render pipeline, and submodules.

pub mod action;
pub mod app;
pub mod calendar_view;
pub mod chrome;
pub mod composer;
pub mod event;
pub mod hitmap;
pub mod keymap;
pub mod mail_view;
pub mod masthead;
pub mod nav_pane;
pub mod notification;
pub mod overlays;
pub mod render;
pub mod theme;
pub mod toast;
pub mod todo_view;

pub use self::chrome::truncate_width;
pub use self::render::{compute_layout, draw, layout_mode, LayoutMode, LayoutPlan};

pub(crate) fn open_url(url: &str) -> anyhow::Result<()> {
    anyhow::ensure!(bitefoundry_runtime::is_openable_url(url), "Unsupported URL");
    Ok(open::that(url.trim())?)
}
