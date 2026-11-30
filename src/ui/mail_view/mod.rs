//! Tab 1 (`Mail`): Message List Pane (Cozy / Compact, thread grouping, Focused/Unread filters)
//! and Rich HTML Email Reading Pane (`Table`, `CodeBlock`, `QuotedHistory` folding, Meeting Invite
//! RSVP banner, and viewport-driven Halfblock inline thumbnails clickable for HD Sixel preview).

mod body;
mod cache;
mod list;
mod reader;
mod text;
mod thread_msg;

#[cfg(test)]
mod tests;

pub use bitefoundry_tui_chrome::DualHasher;

pub use cache::{hash_theme_sig, render_scrolled_lines, LineSliceCache, RenderedLine};
pub(crate) use cache::{retain_latest_reader_layout, ReaderMailContent};
pub use list::draw_list;
pub use reader::{build_reader_lines, build_reader_lines_with_opts, draw_reader};
pub use text::{format_full_time, format_short_time, truncate, wrap_plain_text_line};
