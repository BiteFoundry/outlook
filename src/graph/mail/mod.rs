//! Microsoft Graph v1.0 Outlook Mail operations (`/me/mailFolders`, `/me/messages`, `/me/sendMail`,
//! drafts, inline `cid:` images, attachments, remote search, and delta sync).

mod attachments;
mod compose;
mod folders;
mod messages;
mod send_draft;
#[cfg(test)]
pub(crate) mod tests;
mod wire;

#[cfg(test)]
use compose::splice_draft_body_preserving_quote;
pub use compose::DraftSaveChange;
pub(crate) use compose::{rewrite_inline_image_cids, splice_body_before};
pub use messages::MailDeltaPage;
pub(crate) use messages::{canonical_delta_url_key, canonical_pagination_key};
#[cfg(test)]
use wire::GraphMailMessage;
pub(crate) use wire::{
    extract_teams_meetup_url, html_to_plain_text, normalize_outlook_body, GraphEmailAddress,
    GraphOutlookBody, GraphRecipient,
};

pub(super) const MAIL_SMALL_ATTACHMENT_LIMIT: u64 = 3 * 1024 * 1024; // 3 MiB
pub(super) const MAIL_UPLOAD_CHUNK_SIZE: usize = 3_276_800; // 3.2 MiB
pub(super) const MAX_FOLDER_DEPTH: usize = 6;
pub(super) const WELL_KNOWN_FOLDER_NAMES: [&str; 6] = [
    "inbox",
    "sentitems",
    "drafts",
    "archive",
    "deleteditems",
    "junkemail",
];

pub(super) const MAIL_HEADER_SELECT_FIELDS: &str = "id,internetMessageId,conversationId,parentFolderId,subject,from,sender,toRecipients,ccRecipients,bccRecipients,replyTo,receivedDateTime,sentDateTime,lastModifiedDateTime,isRead,isDraft,flag,importance,inferenceClassification,categories,hasAttachments,bodyPreview,webLink";
pub(super) const MAIL_FULL_SELECT_FIELDS: &str = "id,internetMessageId,conversationId,parentFolderId,subject,from,sender,toRecipients,ccRecipients,bccRecipients,replyTo,receivedDateTime,sentDateTime,lastModifiedDateTime,isRead,isDraft,flag,importance,inferenceClassification,categories,hasAttachments,bodyPreview,body,webLink";
