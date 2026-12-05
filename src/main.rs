#![cfg_attr(not(test), deny(clippy::unwrap_used))]

use std::ffi::OsStr;

use anyhow::Result;
use bitefoundry_runtime::cli::DEFAULT_MULTI_THREAD_CMDS;

const OUTLOOK_FLAGS_WITH_VALUE: &[&str] = &["--theme"];

fn needs_multi_thread_runtime<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    bitefoundry_runtime::cli::needs_multi_thread_runtime(
        args,
        OUTLOOK_FLAGS_WITH_VALUE,
        DEFAULT_MULTI_THREAD_CMDS,
    )
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(version) = bitefoundry_runtime::cli::try_fast_help_or_version(
        &args,
        "outlook",
        env!("CARGO_PKG_VERSION"),
    ) {
        println!("{version}");
        return Ok(());
    }

    let multi_thread = needs_multi_thread_runtime(std::env::args_os());
    bitefoundry_runtime::cli::run_with_adaptive_runtime(multi_thread, move || async move {
        if let Some(res) = outlook_cli::cli::try_fast_help_or_version() {
            return res;
        }

        let _ = rustls::crypto::ring::default_provider().install_default();
        if multi_thread {
            tokio::task::spawn_blocking(outlook_cli::updater::cleanup_stale_old_binary);
        } else {
            outlook_cli::updater::cleanup_stale_old_binary();
        }
        outlook_cli::cli::run_from_env().await
    })
}

#[cfg(test)]
mod tests {
    use super::needs_multi_thread_runtime;

    #[test]
    fn detects_multi_thread_commands_only_for_tui_serve_mcp_and_daemon_run() {
        assert!(needs_multi_thread_runtime(["outlook"]));
        assert!(needs_multi_thread_runtime([
            "outlook", "--theme", "dracula"
        ]));
        assert!(needs_multi_thread_runtime([
            "outlook",
            "--theme=nord",
            "tui"
        ]));
        assert!(needs_multi_thread_runtime(["outlook", "--no-nerd-fonts"]));
        assert!(needs_multi_thread_runtime([
            "outlook",
            "--no-nerd-fonts",
            "tui"
        ]));
        assert!(!needs_multi_thread_runtime([
            "outlook",
            "--no-nerd-fonts",
            "mail"
        ]));
        assert!(!needs_multi_thread_runtime([
            "outlook", "--theme", "nord", "mail"
        ]));
        assert!(needs_multi_thread_runtime(["outlook", "tui"]));
        assert!(needs_multi_thread_runtime(["outlook", "serve"]));
        assert!(needs_multi_thread_runtime(["outlook", "api"]));
        assert!(!needs_multi_thread_runtime(["outlook", "mcp"]));
        assert!(!needs_multi_thread_runtime(["outlook", "mcp-server"]));
        assert!(needs_multi_thread_runtime(["outlook", "daemon", "run"]));

        for sub in ["status", "stop", "start", "restart"] {
            assert!(
                !needs_multi_thread_runtime(["outlook", "daemon", sub]),
                "daemon {sub}"
            );
        }

        for cmd in [
            "folders",
            "mail",
            "read",
            "send",
            "reply",
            "forward",
            "mark",
            "move",
            "archive",
            "delete",
            "search",
            "download",
            "preview",
            "preview-file",
            "calendar",
            "event",
            "create-event",
            "rsvp",
            "delete-event",
            "tasks",
            "task-lists",
            "add-task",
            "done",
            "delete-task",
            "contacts",
            "sync",
            "whoami",
            "doctor",
            "--help",
            "-h",
            "--version",
            "-V",
        ] {
            assert!(!needs_multi_thread_runtime(["outlook", cmd]), "{cmd}");
        }
    }
}
