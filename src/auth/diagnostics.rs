//! JWT claim inspection and Outlook Microsoft Graph 403 permission diagnostics
//! backed by [`bitefoundry_auth::jwt`] and [`bitefoundry_auth::m365::diagnostics`].

use bitefoundry_auth::{decode_jwt_claims_unverified, looks_like_graph_403};
use serde::{Deserialize, Serialize};

pub use bitefoundry_auth::strip_bearer_prefix;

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
    let Some(claims) = decode_jwt_claims_unverified(access_token) else {
        return TokenScopeDiagnostics::default();
    };
    let has_scope_claims = !claims.scp.is_empty() || !claims.roles.is_empty();

    let can_read_mail = claims.has_any_scope(&[
        "Mail.Read",
        "Mail.ReadWrite",
        "Mail.Read.Shared",
        "Mail.ReadWrite.Shared",
        "Mail.Read.All",
        "Mail.ReadWrite.All",
    ]);
    let has_mail_basic = claims.has_any_scope(&["Mail.ReadBasic", "Mail.ReadBasic.All"]);
    let mail_read_basic_only = has_mail_basic && !can_read_mail;
    let can_send_mail = claims.has_any_scope(&["Mail.Send", "Mail.Send.Shared", "Mail.Send.All"]);
    let can_read_calendar = claims.has_any_scope(&[
        "Calendars.Read",
        "Calendars.ReadWrite",
        "Calendars.Read.Shared",
        "Calendars.ReadWrite.Shared",
        "Calendars.Read.All",
        "Calendars.ReadWrite.All",
    ]);
    let can_write_calendar = claims.has_any_scope(&[
        "Calendars.ReadWrite",
        "Calendars.ReadWrite.Shared",
        "Calendars.ReadWrite.All",
    ]);
    let can_read_contacts = claims.has_any_scope(&[
        "Contacts.Read",
        "Contacts.ReadWrite",
        "Contacts.Read.Shared",
        "Contacts.ReadWrite.Shared",
        "Contacts.Read.All",
        "Contacts.ReadWrite.All",
    ]);
    let can_read_tasks = claims.has_any_scope(&[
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
        scopes: claims.scp,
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

/// Converts a raw Graph 403 / insufficient-privileges error into an actionable English explanation with Outlook scope context.
pub fn explain_graph_permission_error(err_msg: &str, access_token: Option<&str>) -> Option<String> {
    if !looks_like_graph_403(err_msg) {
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

pub(super) fn parse_jwt_claims(token: &str) -> Option<JwtClaims> {
    let raw = decode_jwt_claims_unverified(token)?;
    Some(JwtClaims {
        exp: raw.exp,
        user_id: raw.oid.or(raw.sub),
        user_display_name: raw.name,
        user_email: raw.upn.or(raw.preferred_username).or(raw.email),
        tenant_id: raw.tid,
        client_id: raw.appid,
        scopes: raw.scp,
        roles: raw.roles,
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
