use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};

use super::{StoredTokens, INSUFFICIENT_PERMISSIONS_PREFIX};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenScopeDiagnostics {
    pub scopes: Vec<String>,
    pub roles: Vec<String>,
    pub has_scope_claims: bool,
    pub can_read_mail: bool,
    pub mail_read_basic_only: bool,
    pub can_send_mail: bool,
    pub can_read_calendar: bool,
    pub can_write_calendar: bool,
    pub can_read_contacts: bool,
    pub can_read_tasks: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct JwtClaims {
    pub(super) exp: Option<i64>,
    pub(super) user_id: Option<String>,
    pub(super) user_display_name: Option<String>,
    pub(super) user_email: Option<String>,
    pub(super) tenant_id: Option<String>,
    pub(super) client_id: Option<String>,
    pub(super) scopes: Vec<String>,
    pub(super) roles: Vec<String>,
}

pub(super) fn token_has_outlook_scopes(token: &str) -> bool {
    let Some(claims) = parse_jwt_claims(token) else {
        return false;
    };
    claims
        .scopes
        .iter()
        .chain(claims.roles.iter())
        .any(|s| is_outlook_scope_name(s))
}

pub(super) fn token_is_outlook_eligible_or_opaque(token: &str) -> bool {
    let Some(claims) = parse_jwt_claims(token) else {
        return true;
    };
    if claims.scopes.is_empty() && claims.roles.is_empty() {
        return true;
    }
    claims
        .scopes
        .iter()
        .chain(claims.roles.iter())
        .any(|s| is_outlook_scope_name(s))
}

fn is_outlook_scope_name(scope: &str) -> bool {
    let lower = scope.trim().to_ascii_lowercase();
    lower.starts_with("mail.")
        || lower.starts_with("calendars.")
        || lower.starts_with("tasks.")
        || lower.starts_with("contacts.")
}

/// Inspects JWT `scp` / `roles` claims on an access token to detect missing Outlook Graph permissions.
pub fn diagnose_access_token_scopes(access_token: &str) -> TokenScopeDiagnostics {
    let Some(claims) = parse_jwt_claims(access_token) else {
        return TokenScopeDiagnostics::default();
    };
    let has_scope_claims = !claims.scopes.is_empty() || !claims.roles.is_empty();
    let has_any = |candidates: &[&str]| -> bool {
        candidates.iter().any(|target| {
            claims
                .scopes
                .iter()
                .chain(claims.roles.iter())
                .any(|s| s.eq_ignore_ascii_case(target))
        })
    };

    let can_read_mail = has_any(&[
        "Mail.Read",
        "Mail.ReadWrite",
        "Mail.Read.Shared",
        "Mail.ReadWrite.Shared",
        "Mail.Read.All",
        "Mail.ReadWrite.All",
    ]);
    let has_mail_basic = has_any(&["Mail.ReadBasic", "Mail.ReadBasic.All"]);
    let mail_read_basic_only = has_mail_basic && !can_read_mail;
    let can_send_mail = has_any(&["Mail.Send", "Mail.Send.Shared", "Mail.Send.All"]);
    let can_read_calendar = has_any(&[
        "Calendars.Read",
        "Calendars.ReadWrite",
        "Calendars.Read.Shared",
        "Calendars.ReadWrite.Shared",
        "Calendars.Read.All",
        "Calendars.ReadWrite.All",
    ]);
    let can_write_calendar = has_any(&[
        "Calendars.ReadWrite",
        "Calendars.ReadWrite.Shared",
        "Calendars.ReadWrite.All",
    ]);
    let can_read_contacts = has_any(&[
        "Contacts.Read",
        "Contacts.ReadWrite",
        "Contacts.Read.Shared",
        "Contacts.ReadWrite.Shared",
        "Contacts.Read.All",
        "Contacts.ReadWrite.All",
    ]);
    let can_read_tasks = has_any(&[
        "Tasks.Read",
        "Tasks.ReadWrite",
        "Tasks.Read.Shared",
        "Tasks.ReadWrite.Shared",
        "Tasks.Read.All",
        "Tasks.ReadWrite.All",
    ]);

    let mut warnings = Vec::new();
    if has_scope_claims {
        if mail_read_basic_only {
            warnings.push(
                "Current token only has `Mail.ReadBasic` without `Mail.Read` or `Mail.ReadWrite`; reading email bodies and attachments is restricted.".to_string(),
            );
        } else if !can_read_mail {
            warnings.push(
                "Current token lacks `Mail.Read` or `Mail.ReadWrite`; reading mail folders and messages may be denied.".to_string(),
            );
        }
        if !can_send_mail {
            warnings.push(
                "Current token lacks `Mail.Send`; sending, replying to, or forwarding emails may be denied.".to_string(),
            );
        }
        if !can_read_calendar {
            warnings.push(
                "Current token lacks `Calendars.Read` or `Calendars.ReadWrite`; reading calendar events may be denied.".to_string(),
            );
        } else if !can_write_calendar {
            warnings.push(
                "Current token lacks `Calendars.ReadWrite`; creating, updating, or responding to calendar events may be denied.".to_string(),
            );
        }
        if !can_read_contacts {
            warnings.push(
                "Current token lacks `Contacts.Read`; reading Outlook contacts may be denied."
                    .to_string(),
            );
        }
        if !can_read_tasks {
            warnings.push(
                "Current token lacks `Tasks.Read` or `Tasks.ReadWrite`; accessing Microsoft To Do tasks may be denied.".to_string(),
            );
        }
    }

    TokenScopeDiagnostics {
        scopes: claims.scopes,
        roles: claims.roles,
        has_scope_claims,
        can_read_mail,
        mail_read_basic_only,
        can_send_mail,
        can_read_calendar,
        can_write_calendar,
        can_read_contacts,
        can_read_tasks,
        warnings,
    }
}

fn contains_http_403_token(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] == b"403" {
            let prev_ok = if i == 0 {
                true
            } else {
                let p = bytes[i - 1];
                !p.is_ascii_alphanumeric() && p != b':' && p != b'/'
            };
            let next_ok = if i + 3 == bytes.len() {
                true
            } else {
                !bytes[i + 3].is_ascii_alphanumeric()
            };
            if prev_ok && next_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Converts a raw Graph 403 / insufficient-privileges error into an actionable English explanation with Outlook scope context.
pub fn explain_graph_permission_error(err_msg: &str, access_token: Option<&str>) -> Option<String> {
    let detail = err_msg.split_once("): ").map(|(_, d)| d).unwrap_or(err_msg);
    let lower = detail.to_ascii_lowercase();
    let looks_forbidden = contains_http_403_token(&lower)
        || lower.contains("forbidden")
        || lower.contains("authorization_requestdenied")
        || lower.contains("erroraccessdenied")
        || lower.contains("insufficient privileges")
        || lower.contains("missing scope")
        || lower.contains("aclcheckfailed");
    if !looks_forbidden {
        return None;
    }
    if let Some(tok) = access_token {
        let diag = diagnose_access_token_scopes(tok);
        let full_lower = err_msg.to_ascii_lowercase();
        let targeted = if full_lower.contains("/sendmail")
            || full_lower.contains("/reply")
            || full_lower.contains("/forward")
        {
            (!diag.can_send_mail).then(|| {
                "Current token lacks `Mail.Send`; sending, replying to, or forwarding emails may be denied."
                    .to_string()
            })
        } else if full_lower.contains("/calendar") || full_lower.contains("/events") {
            if !diag.can_read_calendar {
                Some(
                    "Current token lacks `Calendars.Read` or `Calendars.ReadWrite`; reading calendar events may be denied."
                        .to_string(),
                )
            } else if !diag.can_write_calendar {
                Some(
                    "Current token lacks `Calendars.ReadWrite`; creating, updating, or responding to calendar events may be denied."
                        .to_string(),
                )
            } else {
                None
            }
        } else if full_lower.contains("/todo") {
            (!diag.can_read_tasks).then(|| {
                "Current token lacks `Tasks.Read` or `Tasks.ReadWrite`; accessing Microsoft To Do tasks may be denied."
                    .to_string()
            })
        } else if full_lower.contains("/contacts") {
            (!diag.can_read_contacts).then(|| {
                "Current token lacks `Contacts.Read`; reading Outlook contacts may be denied."
                    .to_string()
            })
        } else {
            None
        };
        if let Some(msg) = targeted.or_else(|| diag.warnings.into_iter().next()) {
            return Some(format!("{INSUFFICIENT_PERMISSIONS_PREFIX} {msg}"));
        }
        if !diag.scopes.is_empty() || !diag.roles.is_empty() {
            return Some(format!(
                "{INSUFFICIENT_PERMISSIONS_PREFIX} the token carries the required Outlook scopes; access to this resource is restricted (item or mailbox permissions, or tenant policy)."
            ));
        }
    }
    Some(format!(
        "{INSUFFICIENT_PERMISSIONS_PREFIX} current token lacks required Outlook scopes (`Mail.ReadWrite`, `Mail.Send`, `Calendars.ReadWrite`, `Contacts.Read`, `Tasks.ReadWrite`) or access to this resource is restricted."
    ))
}

pub(super) fn strip_bearer_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        trimmed[7..].trim()
    } else {
        trimmed
    }
}

pub(super) fn parse_jwt_claims(token: &str) -> Option<JwtClaims> {
    let token = strip_bearer_prefix(token);
    let payload_b64 = token.split('.').nth(1)?.trim();
    if payload_b64.is_empty() {
        return None;
    }
    let normalized: String = payload_b64
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            _ => c,
        })
        .collect();
    let decoded = URL_SAFE_NO_PAD.decode(&normalized).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&decoded).ok()?;

    let claim_str = |key: &str| -> Option<String> {
        val.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let exp = val
        .get("exp")
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)));

    let scopes = match val.get("scp") {
        Some(serde_json::Value::String(s)) => s
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    let roles = match val.get("roles") {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::String(s)) => s
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };

    Some(JwtClaims {
        exp,
        user_id: claim_str("oid").or_else(|| claim_str("sub")),
        user_display_name: claim_str("name"),
        user_email: claim_str("upn")
            .or_else(|| claim_str("preferred_username"))
            .or_else(|| claim_str("email")),
        tenant_id: claim_str("tid"),
        client_id: claim_str("appid").or_else(|| claim_str("azp")),
        scopes,
        roles,
    })
}

pub(super) fn stored_tokens_from_jwt_with_claims(
    token: String,
    claims: JwtClaims,
    refresh_token: Option<String>,
    expires_at_override: Option<i64>,
    fallback_client_id: &str,
    fallback_tenant_id: &str,
    auth_mode: &str,
) -> StoredTokens {
    let expires_at = expires_at_override
        .or(claims.exp)
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
    StoredTokens {
        access_token: token,
        refresh_token,
        expires_at,
        client_id: claims
            .client_id
            .unwrap_or_else(|| fallback_client_id.to_string()),
        tenant_id: claims
            .tenant_id
            .unwrap_or_else(|| fallback_tenant_id.to_string()),
        user_id: claims.user_id,
        user_display_name: claims.user_display_name,
        user_email: claims.user_email,
        auth_mode: auth_mode.to_string(),
    }
}

pub(super) fn stored_tokens_from_jwt(
    raw_token: &str,
    refresh_token: Option<String>,
    expires_at_override: Option<i64>,
    fallback_client_id: &str,
    fallback_tenant_id: &str,
    auth_mode: &str,
) -> StoredTokens {
    let token = strip_bearer_prefix(raw_token).to_string();
    let claims = parse_jwt_claims(&token).unwrap_or_default();
    stored_tokens_from_jwt_with_claims(
        token,
        claims,
        refresh_token,
        expires_at_override,
        fallback_client_id,
        fallback_tenant_id,
        auth_mode,
    )
}
