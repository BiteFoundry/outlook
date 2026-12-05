//! Mail MCP tool handlers and response projection helpers.

mod format;
mod list;
mod read;
mod write;

pub(super) use list::{handle_list_mail_folders, handle_list_messages};
pub(super) use read::{handle_download_attachment, handle_get_message, handle_search_mail};
pub(super) use write::{
    handle_create_draft, handle_delete_message, handle_forward_mail, handle_reply_mail,
    handle_send_draft, handle_send_mail, handle_update_draft, handle_update_message,
};
