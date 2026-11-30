//! Structured Mail Compose / Reply / Reply-All / Forward overlay (`c`, `r`, `R`, `f`).
//!
//! Fields: `To:`, `Cc:`, `Bcc:` (with live Contacts/Directory autocomplete dropdown),
//! `Subject:`, multiline soft-wrapped Markdown `Body` (`ComposerState`), file attachments,
//! and clipboard inline `cid:` screenshot staging.

mod input;
mod render;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use crate::{
    config::{MailDraftEntry, MailDraftHeaders},
    models::{ContactItem, MailMessage},
    ui::{action::Action, composer::ComposerState, overlays::OverlayOutcome},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailComposeMode {
    New,
    Reply { message_id: String },
    ReplyAll { message_id: String },
    Forward { message_id: String },
}

impl MailComposeMode {
    pub fn draft_key(&self) -> String {
        match self {
            Self::New => "compose:new".to_string(),
            Self::Reply { message_id } => format!("compose:reply:{message_id}"),
            Self::ReplyAll { message_id } => format!("compose:reply_all:{message_id}"),
            Self::Forward { message_id } => format!("compose:forward:{message_id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailComposeOverlay {
    pub mode: MailComposeMode,
    pub compose_id: String,
    pub draft_id: Option<String>,
    pub thread_headers: Option<MailDraftHeaders>,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: ComposerState,
    pub attachments: Vec<PathBuf>,
    /// `0` = To, `1` = Cc, `2` = Bcc, `3` = Subject, `4` = Body, `5` = Action buttons.
    pub field: usize,
    /// `0` = Send, `1` = Attach, `2` = Save Draft, `3` = Cancel.
    pub button_idx: usize,
    pub suggestion_idx: usize,
    pub suggestion_dismissed: bool,
    pub contacts_sync_requested: bool,
    pub error: Option<String>,
}

impl Default for MailComposeOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl MailComposeOverlay {
    pub fn new() -> Self {
        Self {
            mode: MailComposeMode::New,
            compose_id: crate::new_uuid_v4(),
            draft_id: None,
            thread_headers: None,
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: String::new(),
            body: ComposerState::new(),
            attachments: Vec::new(),
            field: 0,
            button_idx: 0,
            suggestion_idx: 0,
            suggestion_dismissed: false,
            contacts_sync_requested: false,
            error: None,
        }
    }

    pub fn new_to(recipient: impl Into<String>) -> Self {
        let mut s = Self::new();
        s.to = format!("{}, ", recipient.into().trim().trim_end_matches(','));
        s.field = 3; // jump to Subject
        s
    }

    pub fn from_draft_entry(mode: MailComposeMode, draft: &MailDraftEntry) -> Self {
        let mut s = Self::new();
        s.mode = mode;
        if !draft.compose_id.is_empty() {
            s.compose_id.clone_from(&draft.compose_id);
        }
        s.draft_id.clone_from(&draft.draft_id);
        s.thread_headers.clone_from(&draft.thread_headers);
        s.to = draft.to.clone();
        s.cc = draft.cc.clone();
        s.bcc = draft.bcc.clone();
        s.subject = draft.subject.clone();
        s.body.load_text(&draft.body);
        s.body.pending_images.clone_from(&draft.inline_images);
        s.attachments.clone_from(&draft.attachments);
        s.field = if s.to.trim().is_empty() { 0 } else { 4 };
        s
    }

    pub fn to_draft_entry(&self) -> MailDraftEntry {
        let (reply_to_id, forward_of_id) = match &self.mode {
            MailComposeMode::New => (None, None),
            MailComposeMode::Reply { message_id } | MailComposeMode::ReplyAll { message_id } => {
                (Some(message_id.clone()), None)
            }
            MailComposeMode::Forward { message_id } => (None, Some(message_id.clone())),
        };
        MailDraftEntry {
            to: self.to.clone(),
            cc: self.cc.clone(),
            bcc: self.bcc.clone(),
            subject: self.subject.clone(),
            body: self.body.text().to_string(),
            reply_to_id,
            forward_of_id,
            compose_id: self.compose_id.clone(),
            draft_id: self.draft_id.clone(),
            attachments: self.attachments.clone(),
            inline_images: self.body.pending_images.clone(),
            thread_headers: self.thread_headers.clone(),
            ..Default::default()
        }
    }

    pub fn has_unsent_content(&self) -> bool {
        self.draft_id.is_some()
            || !self.body.is_empty()
            || !self.attachments.is_empty()
            || !self.body.pending_images.is_empty()
            || (!self.cc.trim().is_empty() && matches!(self.mode, MailComposeMode::New))
            || (!self.bcc.trim().is_empty() && matches!(self.mode, MailComposeMode::New))
            || (!self.subject.trim().is_empty() && matches!(self.mode, MailComposeMode::New))
            || (!self.to.trim().is_empty() && matches!(self.mode, MailComposeMode::New))
    }

    pub fn reply(mail: &MailMessage, reply_all: bool, my_email: &str) -> Self {
        let mut recipients: Vec<_> = mail.reply_to.iter().map(|r| r.address.clone()).collect();
        if recipients.is_empty() {
            recipients.extend(mail.from.iter().map(|r| r.address.clone()));
        }
        if reply_all {
            for r in &mail.to_recipients {
                let addr = r.address.trim();
                if !addr.is_empty()
                    && !addr.eq_ignore_ascii_case(my_email.trim())
                    && !recipients.iter().any(|x| x.eq_ignore_ascii_case(addr))
                {
                    recipients.push(addr.to_string());
                }
            }
        }
        let to = recipients.join(", ");
        let cc = if reply_all {
            mail.cc_recipients
                .iter()
                .map(|r| r.address.trim())
                .filter(|addr| !addr.is_empty() && !addr.eq_ignore_ascii_case(my_email.trim()))
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            String::new()
        };
        let subject = if mail.subject.to_ascii_lowercase().starts_with("re:") {
            mail.subject.clone()
        } else {
            format!("Re: {}", mail.subject)
        };
        let mut s = Self::new();
        s.mode = if reply_all {
            MailComposeMode::ReplyAll {
                message_id: mail.id.clone(),
            }
        } else {
            MailComposeMode::Reply {
                message_id: mail.id.clone(),
            }
        };
        s.to = to;
        s.cc = cc;
        s.subject = subject;
        s.field = 4; // focus Body directly
        s.thread_headers = Some(s.headers());
        s
    }

    pub fn forward(mail: &MailMessage) -> Self {
        let subject = if mail.subject.to_ascii_lowercase().starts_with("fwd:") {
            mail.subject.clone()
        } else {
            format!("Fwd: {}", mail.subject)
        };
        let mut s = Self::new();
        s.mode = MailComposeMode::Forward {
            message_id: mail.id.clone(),
        };
        s.subject = subject;
        s.field = 0; // focus To:
        s.thread_headers = Some(s.headers());
        s
    }

    pub fn headers(&self) -> MailDraftHeaders {
        MailDraftHeaders {
            subject: self.subject.trim().to_string(),
            to: self.parsed_to(),
            cc: self.parsed_cc(),
            bcc: self.parsed_bcc(),
        }
    }

    pub fn resume_thread_draft(self, draft: &MailDraftEntry) -> Self {
        let mut restored = Self::from_draft_entry(self.mode, draft);
        restored.thread_headers = restored.thread_headers.or(self.thread_headers);
        restored
    }

    pub fn title(&self) -> &'static str {
        match self.mode {
            MailComposeMode::New => {
                " New Email · Tab Next · Ctrl+Enter/Alt+Enter Send · Ctrl+S Draft · Esc Close "
            }
            MailComposeMode::Reply { .. } => {
                " Reply · Tab Next · Ctrl+Enter/Alt+Enter Send · Ctrl+S Draft · Esc Close "
            }
            MailComposeMode::ReplyAll { .. } => {
                " Reply All · Tab Next · Ctrl+Enter/Alt+Enter Send · Ctrl+S Draft · Esc Close "
            }
            MailComposeMode::Forward { .. } => {
                " Forward Email · Tab Next · Ctrl+Enter/Alt+Enter Send · Ctrl+S Draft · Esc Close "
            }
        }
    }

    pub fn select_field(&mut self, index: usize) {
        if index <= 5 {
            self.field = index;
            self.suggestion_idx = 0;
            self.suggestion_dismissed = false;
        }
    }

    pub fn parsed_to(&self) -> Vec<String> {
        split_emails(&self.to)
    }

    pub fn parsed_cc(&self) -> Vec<String> {
        split_emails(&self.cc)
    }

    pub fn parsed_bcc(&self) -> Vec<String> {
        split_emails(&self.bcc)
    }

    pub fn matching_contacts<'a>(
        &self,
        contacts: &'a [ContactItem],
    ) -> Vec<(&'a ContactItem, &'a str)> {
        if self.suggestion_dismissed || self.field > 2 {
            return Vec::new();
        }
        let raw = match self.field {
            0 => &self.to,
            1 => &self.cc,
            2 => &self.bcc,
            _ => return Vec::new(),
        };
        let token = raw.rsplit([',', ';']).next().unwrap_or("").trim();
        let query = token.strip_prefix('@').unwrap_or(token).trim();
        if query.is_empty() && !token.starts_with('@') {
            return Vec::new();
        }
        let q = query.to_lowercase();
        let mut out: Vec<(&'a ContactItem, &'a str)> = contacts
            .iter()
            .filter_map(|c| {
                let email = c.primary_email()?;
                let name_l = c.display_name.to_lowercase();
                let email_l = email.to_lowercase();
                if q.is_empty() || name_l.contains(&q) || email_l.contains(&q) {
                    Some((c, email))
                } else {
                    None
                }
            })
            .collect();
        out.sort_by(|(ca, ea), (cb, eb)| {
            let a_starts = !q.is_empty()
                && (ca.display_name.to_lowercase().starts_with(&q)
                    || ea.to_lowercase().starts_with(&q));
            let b_starts = !q.is_empty()
                && (cb.display_name.to_lowercase().starts_with(&q)
                    || eb.to_lowercase().starts_with(&q));
            b_starts
                .cmp(&a_starts)
                .then_with(|| ca.display_name.cmp(&cb.display_name))
        });
        out.truncate(5);
        out
    }

    pub fn apply_contact_suggestion(&mut self, email: &str) {
        let target = match self.field {
            0 => &mut self.to,
            1 => &mut self.cc,
            2 => &mut self.bcc,
            _ => return,
        };
        if let Some(sep_idx) = target.rfind([',', ';']) {
            let prefix = target[..=sep_idx].trim_end();
            *target = format!("{prefix} {email}, ");
        } else {
            *target = format!("{email}, ");
        }
        self.suggestion_idx = 0;
        self.suggestion_dismissed = false;
    }

    pub fn attach_file(&mut self, path: PathBuf) {
        if !self.attachments.contains(&path) {
            self.attachments.push(path);
        }
        self.error = None;
    }

    pub(super) fn active_header_mut(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.to),
            1 => Some(&mut self.cc),
            2 => Some(&mut self.bcc),
            3 => Some(&mut self.subject),
            _ => None,
        }
    }

    pub fn submit(&mut self) -> OverlayOutcome {
        let to = self.parsed_to();
        let cc = self.parsed_cc();
        let bcc = self.parsed_bcc();
        match &self.mode {
            MailComposeMode::New => {
                if to.is_empty() && cc.is_empty() && bcc.is_empty() {
                    self.field = 0;
                    self.error = Some("Enter at least one recipient (To/Cc/Bcc)".to_string());
                    return OverlayOutcome::Handled;
                }
                if self.subject.trim().is_empty() {
                    self.field = 3;
                    self.error = Some("Enter an email subject".to_string());
                    return OverlayOutcome::Handled;
                }
            }
            MailComposeMode::Forward { .. } => {
                if to.is_empty() {
                    self.field = 0;
                    self.error = Some("Enter a recipient to forward to".to_string());
                    return OverlayOutcome::Handled;
                }
            }
            MailComposeMode::Reply { .. } | MailComposeMode::ReplyAll { .. } => {
                if self.body.is_empty() && self.attachments.is_empty() {
                    self.field = 4;
                    self.error = Some("Enter a reply message".to_string());
                    return OverlayOutcome::Handled;
                }
            }
        }
        OverlayOutcome::Dispatch(Action::SubmitMailCompose)
    }

    pub fn claim_contacts_sync(&mut self) -> bool {
        if self.field <= 2 && !self.contacts_sync_requested {
            self.contacts_sync_requested = true;
            true
        } else {
            false
        }
    }
}

pub fn split_emails(raw: &str) -> Vec<String> {
    raw.split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}
