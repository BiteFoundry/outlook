use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};

use super::MAIL_SMALL_ATTACHMENT_LIMIT;
use crate::{
    graph::media::guess_mime_type,
    models::{InlineImageUpload, OutgoingMail},
};

pub(super) struct StagedFile<'a> {
    pub(super) path: &'a Path,
    pub(super) name: String,
    pub(super) mime: &'static str,
    pub(super) size: u64,
}

pub enum DraftSaveChange {
    ThreadCreated {
        id: String,
        quoted_html: String,
    },
    Fields {
        id: String,
        included_attachments: bool,
    },
    File(std::path::PathBuf),
    Image(String),
}

pub(super) async fn stage_file_attachments(
    paths: &[std::path::PathBuf],
) -> Result<(Vec<StagedFile<'_>>, u64, bool)> {
    let mut staged = Vec::with_capacity(paths.len());
    let mut total_size: u64 = 0;
    let mut any_over_limit = false;

    for path in paths {
        let meta = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("Attachment file not found: {}", path.display()))?;
        if !meta.is_file() {
            bail!("Only regular files can be attached: {}", path.display());
        }
        let size = meta.len();
        if size > MAIL_SMALL_ATTACHMENT_LIMIT {
            any_over_limit = true;
        }
        total_size = total_size.saturating_add(size);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Invalid attachment file name: {}", path.display()))?
            .to_string();
        let mime = guess_mime_type(path);
        staged.push(StagedFile {
            path,
            name,
            mime,
            size,
        });
    }
    Ok((staged, total_size, any_over_limit))
}

pub(super) fn prepend_to_thread_html(content: &str, quote: &str) -> String {
    let lower = quote.to_ascii_lowercase();
    if let Some(body) = lower.match_indices("<body").find_map(|(index, tag)| {
        let after = index + tag.len();
        let suffix = &lower[after..];
        if suffix.starts_with('>') || suffix.starts_with(char::is_whitespace) {
            suffix.find('>').map(|end| after + end + 1)
        } else {
            None
        }
    }) {
        format!("{}{content}{}", &quote[..body], &quote[body..])
    } else {
        format!("{content}{quote}")
    }
}

fn find_quote_boundary(html: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let needles = [
        "id=\"appendonsend\"",
        "id=\"divrplyfwdmsg\"",
        "id='appendonsend'",
        "id='divrplyfwdmsg'",
    ];
    let mut best: Option<usize> = None;
    for needle in needles {
        for (attr_pos, _) in lower.match_indices(needle) {
            if let Some(tag_start) = html[..attr_pos].rfind('<') {
                if !html[tag_start..attr_pos].contains('>') {
                    best = Some(best.map_or(tag_start, |prev| prev.min(tag_start)));
                    break;
                }
            }
        }
    }
    best
}

pub(super) fn splice_draft_body_preserving_quote(
    existing_html: &str,
    new_html: &str,
) -> (String, bool) {
    let Some(boundary) = find_quote_boundary(existing_html) else {
        return (new_html.to_string(), false);
    };
    let head = &existing_html[..boundary];
    let tail = &existing_html[boundary..];
    let head_lower = head.to_ascii_lowercase();
    if let Some(body_end) = head_lower.match_indices("<body").find_map(|(index, tag)| {
        let after = index + tag.len();
        let suffix = &head_lower[after..];
        if suffix.starts_with('>') || suffix.starts_with(char::is_whitespace) {
            suffix.find('>').map(|end| after + end + 1)
        } else {
            None
        }
    }) {
        let shell = format!("{}{tail}", &head[..body_end]);
        (prepend_to_thread_html(new_html, &shell), true)
    } else {
        (format!("{new_html}{tail}"), true)
    }
}

fn is_cid_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@')
}

fn replace_bounded_token(input: &str, pattern: &str, replacement: &str) -> String {
    if pattern.is_empty() || !input.contains(pattern) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest_idx = 0usize;
    while let Some(rel) = input[rest_idx..].find(pattern) {
        let start = rest_idx + rel;
        let end = start + pattern.len();
        let prev_ok = input[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_cid_token_char(c));
        let next_ok = input[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_cid_token_char(c));
        out.push_str(&input[rest_idx..start]);
        if prev_ok && next_ok {
            out.push_str(replacement);
        } else {
            out.push_str(&input[start..end]);
        }
        rest_idx = end;
    }
    out.push_str(&input[rest_idx..]);
    out
}

pub(crate) fn rewrite_inline_image_cids(
    body_html: &str,
    inline_images: &[InlineImageUpload],
) -> String {
    if inline_images.is_empty() {
        return body_html.to_string();
    }
    let mut html = body_html.to_string();
    for img in inline_images {
        let cid = img
            .content_id
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>');
        if cid.is_empty() {
            continue;
        }
        let cid_uri = format!("cid:{cid}");
        let temp_id = img.temp_id.trim();
        if !temp_id.is_empty() {
            for pattern in [
                format!("../hostedContents/{temp_id}/$value"),
                format!("./hostedContents/{temp_id}/$value"),
                format!("hostedContents/{temp_id}/$value"),
                format!("../hostedContents/{temp_id}"),
                format!("hostedContents/{temp_id}"),
                format!("cid:{temp_id}"),
            ] {
                if html.contains(&pattern) {
                    html = replace_bounded_token(&html, &pattern, &cid_uri);
                }
            }
            // Replace bare `src="<temp_id>"` or `src='<temp_id>'`
            let dq = format!("src=\"{temp_id}\"");
            if html.contains(&dq) {
                html = html.replace(&dq, &format!("src=\"{cid_uri}\""));
            }
            let sq = format!("src='{temp_id}'");
            if html.contains(&sq) {
                html = html.replace(&sq, &format!("src='{cid_uri}'"));
            }
        }
    }
    html
}

pub(super) fn build_inline_image_attachments_json(
    inline_images: &[InlineImageUpload],
) -> Vec<serde_json::Value> {
    inline_images
        .iter()
        .map(|img| {
            let cid = img
                .content_id
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>');
            serde_json::json!({
                "@odata.type": "#microsoft.graph.fileAttachment",
                "name": img.file_name,
                "contentType": img.content_type,
                "isInline": true,
                "contentId": cid,
                "contentBytes": BASE64_STANDARD.encode(&img.bytes),
            })
        })
        .collect()
}

pub(super) fn recipients_to_json(addresses: &[String]) -> Vec<serde_json::Value> {
    addresses
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Some((name_part, rest)) = trimmed.rsplit_once('<') {
                if let Some(addr) = rest.strip_suffix('>') {
                    let addr = addr.trim();
                    let name = name_part.trim().trim_matches('"');
                    if !addr.is_empty() {
                        return Some(if name.is_empty() {
                            serde_json::json!({ "emailAddress": { "address": addr } })
                        } else {
                            serde_json::json!({ "emailAddress": { "name": name, "address": addr } })
                        });
                    }
                }
            }
            Some(serde_json::json!({ "emailAddress": { "address": trimmed } }))
        })
        .collect()
}

pub(super) fn build_outgoing_message_json(mail: &OutgoingMail) -> serde_json::Value {
    let rewritten_html = rewrite_inline_image_cids(&mail.body_html, &mail.inline_images);
    let mut message = serde_json::json!({
        "subject": mail.subject,
        "body": {
            "contentType": "HTML",
            "content": rewritten_html,
        },
        "toRecipients": recipients_to_json(&mail.to),
        "ccRecipients": recipients_to_json(&mail.cc),
        "bccRecipients": recipients_to_json(&mail.bcc),
    });
    if let Some(imp) = mail
        .importance
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        message["importance"] = serde_json::Value::String(imp.to_string());
    }
    message
}
