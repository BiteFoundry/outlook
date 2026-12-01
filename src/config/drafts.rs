use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use bitefoundry_auth::write_atomic_0600;
use serde::{Deserialize, Serialize};

use super::paths::drafts_path;

/// Structured draft entry for composing, replying to, or forwarding an email.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailDraftEntry {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub reply_to_id: Option<String>,
    pub forward_of_id: Option<String>,
    pub compose_id: String,
    pub draft_id: Option<String>,
    pub attachments: Vec<PathBuf>,
    pub inline_images: Vec<crate::models::InlineImageUpload>,
    pub thread_headers: Option<MailDraftHeaders>,
    pub synced: MailDraftSync,
}

/// Last acknowledged Graph write for this composition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailDraftSync {
    pub fields: Option<MailDraftFields>,
    pub files: Vec<PathBuf>,
    pub image_ids: Vec<String>,
    pub thread_quote_html: Option<String>,
    pub thread_creation_pending: bool,
    pub send_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailDraftHeaders {
    pub subject: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailDraftFields {
    pub subject: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub body_hash: String,
}

impl MailDraftEntry {
    pub fn is_empty(&self) -> bool {
        self.to.trim().is_empty()
            && self.cc.trim().is_empty()
            && self.bcc.trim().is_empty()
            && self.subject.trim().is_empty()
            && self.body.trim().is_empty()
            && self.draft_id.is_none()
            && self.attachments.is_empty()
            && self.inline_images.is_empty()
    }
}

/// Persistent draft store backed by a per-user `drafts/<bucket>.json` (`0600` permissions on Unix).
/// Supports structured `MailDraftEntry` records alongside simple string entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftStore {
    pub mail: HashMap<String, MailDraftEntry>,
    pub text: HashMap<String, String>,
}

impl DraftStore {
    pub fn load() -> Self {
        Self::load_from(&drafts_path()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        if let Ok(store) = serde_json::from_str::<Self>(&raw) {
            let object: HashMap<String, serde_json::Value> = serde_json::from_str(&raw)?;
            if object.contains_key("mail") || object.contains_key("text") {
                return Ok(store);
            }
        }
        if let Ok(mail_map) = serde_json::from_str::<HashMap<String, MailDraftEntry>>(&raw) {
            return Ok(Self {
                mail: mail_map,
                text: HashMap::new(),
            });
        }
        if let Ok(text_map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
            return Ok(Self {
                mail: HashMap::new(),
                text: text_map,
            });
        }
        Ok(serde_json::from_str::<Self>(&raw)?)
    }

    pub fn save(&self) -> Result<()> {
        #[cfg(test)]
        if std::env::var_os("OUTLOOK_CONFIG_DIR").is_none() {
            return Ok(());
        }
        self.save_to(&drafts_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic_0600(path, &bytes)
    }

    pub fn get_mail(&self, key: &str) -> Option<&MailDraftEntry> {
        self.mail.get(key)
    }

    pub fn set_mail(&mut self, key: impl Into<String>, draft: MailDraftEntry) {
        let key = key.into();
        if draft.is_empty() {
            self.mail.remove(&key);
        } else {
            self.mail.insert(key, draft);
        }
    }

    pub fn remove_mail(&mut self, key: &str) -> Option<MailDraftEntry> {
        self.mail.remove(key)
    }

    pub fn get_text(&self, key: &str) -> Option<&str> {
        self.text.get(key).map(String::as_str)
    }

    pub fn set_text(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if value.trim().is_empty() {
            self.text.remove(&key);
        } else {
            self.text.insert(key, value);
        }
    }
}

pub fn load_drafts_from(path: &Path) -> Result<HashMap<String, String>> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
        return Ok(map);
    }
    Ok(DraftStore::load_from(path)?.text)
}

pub fn save_drafts_to(drafts: &HashMap<String, String>, path: &Path) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(drafts)?;
    write_atomic_0600(path, &bytes)
}
