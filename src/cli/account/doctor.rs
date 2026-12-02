//! Diagnostics (`outlook doctor`), scope inspection, TLS trust reporting, and live Graph probes.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use bitefoundry_runtime::tls::CaReport;
use serde_json::{json, Value};

use crate::{
    auth::{diagnose_access_token_scopes, AuthManager, StoredTokens, TokenScopeDiagnostics},
    config::{self, AppConfig, Persona},
    daemon::DaemonStatus,
    graph::GraphClient,
    img_preview::{self, TerminalGraphicsCaps},
    storage::Storage,
};

use super::super::format::{
    default_calendar_window, format_unix_ts, truncate_single_line, wrap_graph_permission_error,
};
use super::auth_source_label;

/// Configured scopes the current access token does not carry, so `doctor` can tell existing users to
/// sign in again after the default list grows. Empty when the token exposes no `scp` claim.
pub(in crate::cli) fn missing_configured_scopes(
    configured: &[String],
    token_scopes: &[String],
) -> Vec<String> {
    if token_scopes.is_empty() {
        return Vec::new();
    }
    let granted = |wanted: &str| {
        token_scopes.iter().any(|have| {
            have.eq_ignore_ascii_case(wanted)
                // A read/write grant covers the read-only scope of the same resource.
                || (wanted.to_ascii_lowercase().ends_with(".read")
                    && have.eq_ignore_ascii_case(&format!("{wanted}Write")))
        })
    };
    configured
        .iter()
        .map(|scope| scope.trim())
        .filter(|scope| !scope.is_empty() && !scope.eq_ignore_ascii_case("offline_access"))
        .filter(|scope| !granted(scope))
        .map(str::to_string)
        .collect()
}

/// Which built-in trust roots clients use, for `doctor`.
pub(super) fn tls_roots_label(native_roots: bool) -> &'static str {
    let env_redirect = ["SSL_CERT_FILE", "SSL_CERT_DIR"]
        .iter()
        .any(|var| std::env::var(var).is_ok_and(|v| !v.trim().is_empty()));
    match (native_roots, env_redirect) {
        (false, _) => "webpki (SSL_CERT_FILE unusable, OS store off)",
        // rustls-native-certs reads these instead of the OS store.
        (true, true) => "webpki+SSL_CERT_FILE/SSL_CERT_DIR",
        (true, false) => "webpki+os",
    }
}

#[derive(Default, serde::Serialize)]
struct CacheCounts {
    mail_folders: usize,
    mail_messages: usize,
    calendar_events: usize,
    contacts: usize,
    todo_lists: usize,
}

fn collect_cache_counts(db: &Path) -> Result<CacheCounts> {
    if !db.try_exists()? {
        return Ok(CacheCounts::default());
    }
    let storage = Storage::open_readonly(db)?;
    Ok(CacheCounts {
        mail_folders: storage.list_mail_folders()?.len(),
        mail_messages: storage
            .list_mail_messages(None, false, false, false, 10_000)?
            .len(),
        calendar_events: storage.list_calendar_events(None, None, 10_000)?.len(),
        contacts: storage.list_contacts(None, 10_000)?.len(),
        todo_lists: storage.list_todo_lists()?.len(),
    })
}

fn format_extra_ca_json(
    extra_ca_sources: &std::result::Result<Vec<CaReport>, String>,
) -> Vec<Value> {
    match extra_ca_sources {
        Ok(reports) => reports
            .iter()
            .map(|r| {
                let error = r.warnings.first().cloned();
                json!({
                    "source": r.env_var,
                    "path": r.source,
                    "loaded": r.loaded_certs > 0,
                    "certs": r.loaded_certs,
                    "skipped": r.skipped_certs,
                    "error": error,
                })
            })
            .collect(),
        Err(err) => vec![json!({
            "source": crate::http::EXTRA_CA_ENV,
            "path": std::env::var(crate::http::EXTRA_CA_ENV).unwrap_or_default(),
            "loaded": false,
            "certs": 0,
            "error": err,
        })],
    }
}

async fn run_online_probes(
    cfg: &AppConfig,
    auth: &AuthManager,
    user_id: Option<&str>,
) -> Result<Value> {
    let mut graph = GraphClient::new(cfg.clone(), auth.clone())?;
    if let Some(uid) = user_id {
        graph = graph.with_my_user_id(uid);
    }
    let (start_iso, end_iso) = default_calendar_window(None, None, 1)?;
    let (me_res, mail_res, cal_res, contacts_res, todo_res) = tokio::join!(
        graph.get_me(),
        graph.list_mail_folders(),
        graph.list_calendar_view(&start_iso, &end_iso, 5),
        graph.list_contacts(5),
        graph.list_todo_lists(),
    );

    let format_probe = |res: Result<usize>| -> Value {
        match res {
            Ok(count) => json!({ "ok": true, "count": count }),
            Err(err) => json!({ "ok": false, "error": format!("{err:#}") }),
        }
    };

    let me_val = match me_res {
        Ok(me) => json!({ "ok": true, "user": me }),
        Err(err) => {
            let wrapped = wrap_graph_permission_error(&graph, err).await;
            json!({ "ok": false, "error": format!("{wrapped:#}") })
        }
    };
    let mail_val = format_probe(mail_res.map(|v| v.len()));
    let cal_val = format_probe(cal_res.map(|v| v.len()));
    let contacts_val = format_probe(contacts_res.map(|v| v.len()));
    let todo_val = format_probe(todo_res.map(|v| v.len()));
    let all_ok = me_val["ok"].as_bool().unwrap_or(false)
        && mail_val["ok"].as_bool().unwrap_or(false)
        && cal_val["ok"].as_bool().unwrap_or(false)
        && contacts_val["ok"].as_bool().unwrap_or(false)
        && todo_val["ok"].as_bool().unwrap_or(false);

    Ok(json!({
        "ok": all_ok,
        "me": me_val,
        "mail": mail_val,
        "calendar": cal_val,
        "contacts": contacts_val,
        "todo": todo_val,
    }))
}

struct DoctorSnapshot {
    persona: Persona,
    token_diag: TokenScopeDiagnostics,
    configured_scopes: Vec<String>,
    missing_scopes: Vec<String>,
    cfg_path: PathBuf,
    cred_path: PathBuf,
    drafts: PathBuf,
    db: PathBuf,
    dl_dir: PathBuf,
    auth_source: &'static str,
    keyring_status: String,
    token_file: Option<PathBuf>,
    token_refresh_cmd_configured: bool,
    auth_mode: Option<String>,
    token_expires_at: Option<String>,
    logged_in: bool,
    cache_counts: Result<CacheCounts>,
    db_on_network_fs: bool,
    daemon_status: DaemonStatus,
    graphics_caps: TerminalGraphicsCaps,
    tls_roots: &'static str,
    extra_ca_sources: std::result::Result<Vec<CaReport>, String>,
    probe_results: Option<Value>,
}

fn build_doctor_json(cfg: &AppConfig, snap: &DoctorSnapshot) -> Value {
    let extra_ca_json = format_extra_ca_json(&snap.extra_ca_sources);
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "persona": snap.persona,
        "scopes": snap.token_diag.scopes,
        "roles": snap.token_diag.roles,
        "scope_warnings": snap.token_diag.warnings,
        "configured_scopes": snap.configured_scopes,
        "missing_scopes": snap.missing_scopes,
        "config_path": snap.cfg_path,
        "config_exists": snap.cfg_path.exists(),
        "credentials_fallback_path": snap.cred_path,
        "credentials_fallback_exists": snap.cred_path.exists(),
        "drafts_path": snap.drafts,
        "db_path": snap.db,
        "db_exists": snap.db.exists(),
        "db_on_network_fs": snap.db_on_network_fs,
        "db_error": snap.cache_counts.as_ref().err().map(|err| format!("{err:#}")),
        "download_dir": snap.dl_dir,
        "github_repo": cfg.github_repo,
        "client_id": cfg.client_id,
        "tenant_id": cfg.tenant_id,
        "graph_base_url": cfg.graph_base_url,
        "auth_base_url": cfg.auth_base_url,
        "auth_source": snap.auth_source,
        "share_m365_auth": cfg.share_m365_auth,
        "keyring_status": snap.keyring_status,
        "token_file": snap.token_file,
        "token_file_exists": snap.token_file.as_ref().map(|p| p.exists()),
        "token_refresh_cmd_configured": snap.token_refresh_cmd_configured,
        "token_refresh_mins": cfg.token_refresh_mins,
        "auth_mode": snap.auth_mode,
        "token_expires_at": snap.token_expires_at,
        "logged_in": snap.logged_in,
        "cache_counts": snap.cache_counts.as_ref().ok(),
        "daemon": {
            "running": snap.daemon_status.running,
            "pid": snap.daemon_status.pid,
            "transport": snap.daemon_status.transport,
            "endpoint": snap.daemon_status.endpoint,
            "attached_clients": snap.daemon_status.attached_clients,
            "auto_daemon": cfg.auto_daemon,
        },
        "image_protocol": snap.graphics_caps.protocol.as_str(),
        "image_protocol_preference": cfg.image_protocol.as_str(),
        "cell_px": [snap.graphics_caps.cell_px.0, snap.graphics_caps.cell_px.1],
        "tls": {
            "roots": snap.tls_roots,
            "extra_ca": extra_ca_json,
        },
        "online_check": snap.probe_results,
    })
}

fn print_doctor_tls_and_scopes(cfg: &AppConfig, snap: &DoctorSnapshot) {
    println!("tls_roots: {}", snap.tls_roots);
    match &snap.extra_ca_sources {
        Ok(reports) if reports.is_empty() => {
            println!("tls_extra_ca: (none; set OUTLOOK_EXTRA_CA_PEM to add a root CA)");
        }
        Ok(reports) => {
            for report in reports {
                match report.warnings.first() {
                    None => println!(
                        "tls_extra_ca: {}={} (loaded, {} certs)",
                        report.env_var, report.source, report.loaded_certs
                    ),
                    Some(error) => println!(
                        "tls_extra_ca: {}={} (loaded={}, {} certs): {error}",
                        report.env_var,
                        report.source,
                        report.loaded_certs > 0,
                        report.loaded_certs
                    ),
                }
            }
        }
        Err(error) => {
            println!(
                "tls_extra_ca: {}={} (loaded=false, 0 certs): {error}",
                crate::http::EXTRA_CA_ENV,
                std::env::var(crate::http::EXTRA_CA_ENV).unwrap_or_default()
            );
        }
    }
    println!("github_repo: {}", cfg.github_repo);
    println!(
        "configured_scopes ({}): {}",
        snap.configured_scopes.len(),
        snap.configured_scopes.join(", ")
    );
    if !snap.token_diag.scopes.is_empty() {
        println!(
            "token_scopes ({}): {}",
            snap.token_diag.scopes.len(),
            snap.token_diag.scopes.join(" ")
        );
    } else if snap.logged_in {
        println!("token_scopes: (no JWT scp claims)");
    }
    if !snap.token_diag.roles.is_empty() {
        println!(
            "token_roles ({}): {}",
            snap.token_diag.roles.len(),
            snap.token_diag.roles.join(" ")
        );
    }
    for warning in &snap.token_diag.warnings {
        println!("scope_warning: {warning}");
    }
    if !snap.missing_scopes.is_empty() {
        println!(
            "missing_scopes ({}): {}",
            snap.missing_scopes.len(),
            snap.missing_scopes.join(" ")
        );
        println!(
            "hint: Run 'outlook login' to grant: {}",
            snap.missing_scopes.join(" ")
        );
    }
}

fn print_doctor_text(cfg: &AppConfig, snap: &DoctorSnapshot) {
    println!(
        "{} v{} (persona={})",
        snap.persona.bin_name(),
        env!("CARGO_PKG_VERSION"),
        snap.persona.bin_name()
    );
    println!(
        "config.toml: {} (exists={})",
        snap.cfg_path.display(),
        snap.cfg_path.exists()
    );
    println!(
        "credentials.json: {} (exists={})",
        snap.cred_path.display(),
        snap.cred_path.exists()
    );
    println!("drafts: {}", snap.drafts.display());
    println!(
        "cache.db: {} (exists={})",
        snap.db.display(),
        snap.db.exists()
    );
    println!("db_on_network_fs: {}", snap.db_on_network_fs);
    if snap.db_on_network_fs {
        println!("SQLite uses DELETE journal mode on detected network filesystems. For WAL, use a local disk.");
    }
    match &snap.cache_counts {
        Ok(counts) => println!(
            "cache_counts: folders={}, messages={}, events={}, contacts={}, todo_lists={}",
            counts.mail_folders,
            counts.mail_messages,
            counts.calendar_events,
            counts.contacts,
            counts.todo_lists,
        ),
        Err(err) => println!("db_error: {err:#}"),
    }
    println!("download_dir: {}", snap.dl_dir.display());
    print_doctor_tls_and_scopes(cfg, snap);
    println!("client_id: {}", cfg.client_id);
    println!("tenant_id: {}", cfg.tenant_id);
    println!("graph_base_url: {}", cfg.graph_base_url);
    println!("auth_base_url: {}", cfg.auth_base_url);
    println!("auth_source: {}", snap.auth_source);
    println!("keyring_status: {}", snap.keyring_status);
    println!(
        "daemon: running={}, pid={}, endpoint={}, attached_clients={}, auto_daemon={}",
        snap.daemon_status.running,
        snap.daemon_status
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".to_string()),
        snap.daemon_status.endpoint.as_deref().unwrap_or("-"),
        snap.daemon_status.attached_clients,
        cfg.auto_daemon,
    );
    println!(
        "token_file: {}",
        snap.token_file
            .as_ref()
            .map(|p| format!("{} (exists={})", p.display(), p.exists()))
            .unwrap_or_else(|| "(unset)".to_string())
    );
    println!(
        "token_refresh_cmd_configured: {} (token_refresh_mins={})",
        snap.token_refresh_cmd_configured, cfg.token_refresh_mins
    );
    println!("auth_mode: {}", snap.auth_mode.as_deref().unwrap_or("-"));
    println!(
        "token_expires_at: {}",
        snap.token_expires_at.as_deref().unwrap_or("-")
    );
    let cell_suffix = if snap.graphics_caps.cell_px_exact {
        ""
    } else {
        " est."
    };
    println!(
        "Image protocol: {} (preference: {}, cell: {}x{}px{})",
        snap.graphics_caps.protocol.label(),
        cfg.image_protocol.as_str(),
        snap.graphics_caps.cell_px.0,
        snap.graphics_caps.cell_px.1,
        cell_suffix,
    );
    if let Some(ref online_val) = snap.probe_results {
        println!(
            "online_check: ok={} (me={}, mail={}, calendar={}, contacts={}, todo={})",
            online_val["ok"].as_bool().unwrap_or(false),
            format_probe_status(&online_val["me"]),
            format_probe_status(&online_val["mail"]),
            format_probe_status(&online_val["calendar"]),
            format_probe_status(&online_val["contacts"]),
            format_probe_status(&online_val["todo"]),
        );
    }
}

pub(in crate::cli) async fn cmd_doctor(
    cfg: &AppConfig,
    persona: Persona,
    online: bool,
    json_out: bool,
) -> Result<()> {
    let auth = AuthManager::new(cfg.clone())?;
    let tokens = auth.current_tokens().await;
    let user_id = tokens.as_ref().and_then(|t| t.user_id.as_deref());
    let token_diag = tokens
        .as_ref()
        .map(|t| diagnose_access_token_scopes(&t.access_token))
        .unwrap_or_default();

    let cfg_path = config::config_file_path();
    let cred_path = config::credential_fallback_path();
    let drafts = config::drafts_path_for(user_id);
    let db = config::db_path(user_id);
    let dl_dir = cfg.resolved_download_dir();
    let configured_scopes = cfg.effective_scopes();
    let missing_scopes = missing_configured_scopes(&configured_scopes, &token_diag.scopes);
    let token_file = cfg.resolved_token_file();
    let token_refresh_cmd_configured = !cfg.token_refresh_cmd.trim().is_empty();
    let auth_mode = tokens.as_ref().map(|t| t.auth_mode.clone());
    let auth_source = auth_source_label(tokens.as_ref(), cfg);
    let token_expires_at = tokens.as_ref().map(|t| format_unix_ts(t.expires_at));
    let keyring_status = describe_keyring_status(tokens.as_ref(), &cred_path, cfg);
    let cache_counts = collect_cache_counts(&db)
        .with_context(|| format!("Failed to read SQLite cache at {}", db.display()));
    let db_on_network_fs = bitefoundry_sqlite::is_network_filesystem(&db);

    let daemon_status = crate::daemon::query_daemon_status(cfg)
        .await
        .unwrap_or_default();
    let graphics_caps = img_preview::detect_graphics_caps(cfg.image_protocol);
    let extra_ca_sources = crate::http::inspect_ca_sources();
    let native_roots = !matches!(
        &extra_ca_sources,
        Ok(reports) if reports.iter().any(|r| r.env_var == "SSL_CERT_FILE" && r.loaded_certs == 0)
    );
    let tls_roots = tls_roots_label(native_roots);
    let probe_results = if online {
        Some(run_online_probes(cfg, &auth, user_id).await?)
    } else {
        None
    };

    let snap = DoctorSnapshot {
        persona,
        token_diag,
        configured_scopes,
        missing_scopes,
        cfg_path,
        cred_path,
        drafts,
        db,
        dl_dir,
        auth_source,
        keyring_status,
        token_file,
        token_refresh_cmd_configured,
        auth_mode,
        token_expires_at,
        logged_in: tokens.is_some(),
        cache_counts,
        db_on_network_fs,
        daemon_status,
        graphics_caps,
        tls_roots,
        extra_ca_sources,
        probe_results,
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&build_doctor_json(cfg, &snap))?
        );
    } else {
        print_doctor_text(cfg, &snap);
    }

    Ok(())
}

pub(super) fn format_probe_status(val: &Value) -> String {
    if val["ok"].as_bool().unwrap_or(false) {
        if let Some(cnt) = val.get("count").and_then(|v| v.as_u64()) {
            format!("ok({cnt})")
        } else if let Some(name) = val
            .get("user")
            .and_then(|u| u.get("display_name"))
            .and_then(|v| v.as_str())
        {
            format!("ok({name})")
        } else {
            "ok".to_string()
        }
    } else {
        val.get("error")
            .and_then(|e| e.as_str())
            .map(|e| format!("err({})", truncate_single_line(e, 48)))
            .unwrap_or_else(|| "err".to_string())
    }
}

pub(super) fn describe_keyring_status(
    tokens: Option<&StoredTokens>,
    fallback_path: &Path,
    cfg: &AppConfig,
) -> String {
    match tokens {
        None => "not signed in (no stored token)".to_string(),
        Some(tok) if tok.auth_mode == "env_token" => {
            "env_token (using OUTLOOK_ACCESS_TOKEN)".to_string()
        }
        Some(tok) if tok.auth_mode == "token_file" => {
            "token_file (using OUTLOOK_TOKEN_FILE)".to_string()
        }
        Some(_) if fallback_path.exists() => {
            "using outlook-cli credentials.json file fallback".to_string()
        }
        Some(_) if auth_source_label(tokens, cfg).starts_with("teams-cli") => {
            "shared teams-cli session active".to_string()
        }
        Some(_) => "OS keyring active (token loaded)".to_string(),
    }
}
