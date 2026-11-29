//! Shared terminal image preview engine re-exported from [`bitefoundry_media`].

pub use bitefoundry_media::*;

/// Stable cache key for modal image previews across viewport dimensions, zoom, and protocol.
pub fn preview_image_cache_key(
    owner_id: &str,
    att_id: &str,
    view_cols: u16,
    view_rows: u16,
    zoom_pct: u16,
    cell_px: (u16, u16),
    protocol: TerminalImageProtocol,
) -> String {
    format!(
        "{owner_id}:{att_id}:{view_cols}x{view_rows}:{zoom_pct}%:{}x{}:{}",
        cell_px.0,
        cell_px.1,
        protocol.as_str()
    )
}
