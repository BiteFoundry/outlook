//! CLI argument definitions (`Cli`, `Command`, `DaemonCommand`).

mod command;

pub use command::Command;

use clap::{Parser, Subcommand};

pub(super) const DELETE_JSON_REQUIRES_YES: &str = "Deleting with --json requires passing --yes.";

pub(super) const ENV_AFTER_HELP: &str = "\
Environment Variables:
  OUTLOOK_TOKEN_FILE=<PATH>             Load an external token file (JWT or JSON) directly (skips OS keyring)
  OUTLOOK_TOKEN_REFRESH_CMD=<CMD>       Command hook to run automatically when the token is about to expire
  OUTLOOK_TOKEN_REFRESH_MINS=<MINS>     Minutes remaining before triggering refresh hook [default: 5]
  OUTLOOK_ACCESS_TOKEN=<JWT>            Inject a Bearer access token directly (skips OS keyring)
  OUTLOOK_SHARE_M365_AUTH=<1|0>         Reuse stored teams-cli / TEAMS_TOKEN_FILE session when no outlook-cli token exists [default: 1]
  OUTLOOK_DISABLE_KEYRING=1             Disable the OS keyring (use credentials.json file only)
  OUTLOOK_CLIENT_ID / OUTLOOK_TENANT_ID Override Entra app Client ID / Tenant ID
  OUTLOOK_CONFIG_DIR / OUTLOOK_DATA_DIR Override config and local SQLite cache directories
  OUTLOOK_SERVE_ALLOWED_HOSTS=<HOSTS>   Extra Host names (comma-separated) a keyless `serve` accepts besides loopback
  OUTLOOK_CLI_CACHE_SECS=<SECS>         Local cache TTL in seconds for CLI/HTTP/MCP listings [default: 60; 0 always fetches; --cached/--fast prefers cache]
  OUTLOOK_AUTO_DAEMON=1                 Auto-start/connect to background sync daemon (config.toml: auto_daemon = true) [default: false]
  OUTLOOK_IMAGE_PROTOCOL=<PROTO>        Terminal image protocol (auto, kitty, iterm2, sixel, halfblock)

Background Sync Daemon:
  outlook daemon start | status | stop | restart";

#[derive(Parser, Debug)]
#[command(
    name = "outlook",
    version,
    about = "Microsoft Outlook terminal client (CLI · TUI · HTTP API · MCP)",
    long_about = "Terminal client for Microsoft Outlook (Mail, Calendar, To Do, Contacts) powered by Microsoft Graph v1.0.\n\
                  Running without a subcommand checks authentication and launches the interactive TUI.",
    after_help = ENV_AFTER_HELP
)]
pub struct Cli {
    /// Override color theme for this session without saving config.toml (e.g. default, midnight-dark,
    /// catppuccin-mocha, tokyo-night, nord, dracula, warm-paper, or custom .toml theme name)
    #[arg(long, global = true, value_name = "NAME")]
    pub theme: Option<String>,

    /// Use pure 7-bit ASCII glyphs instead of Unicode icons (also enabled by BITEFOUNDRY_ASCII=1 or TERM=dumb)
    #[arg(long, global = true)]
    pub no_nerd_fonts: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum DaemonCommand {
    /// Start the background sync daemon (returns status if already running)
    Start {
        #[arg(long)]
        json: bool,
    },
    /// Stop the running background sync daemon
    Stop {
        #[arg(long)]
        json: bool,
    },
    /// Query the background sync daemon status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Restart the background sync daemon
    Restart {
        #[arg(long)]
        json: bool,
    },
    /// Run the background sync daemon in the foreground (internal use)
    Run,
}

impl Command {
    pub(crate) fn json_requested(&self) -> bool {
        match self {
            Command::Login { json, .. }
            | Command::Logout { json }
            | Command::Whoami { json }
            | Command::Doctor { json, .. }
            | Command::Folders { json, .. }
            | Command::Mail { json, .. }
            | Command::Read { json, .. }
            | Command::Send { json, .. }
            | Command::Reply { json, .. }
            | Command::Forward { json, .. }
            | Command::EditDraft { json, .. }
            | Command::Mark { json, .. }
            | Command::Move { json, .. }
            | Command::Archive { json, .. }
            | Command::Delete { json, .. }
            | Command::Search { json, .. }
            | Command::Download { json, .. }
            | Command::Calendar { json, .. }
            | Command::Event { json, .. }
            | Command::CreateEvent { json, .. }
            | Command::UpdateEvent { json, .. }
            | Command::Rsvp { json, .. }
            | Command::DeleteEvent { json, .. }
            | Command::Tasks { json, .. }
            | Command::TaskLists { json, .. }
            | Command::AddTask { json, .. }
            | Command::Done { json, .. }
            | Command::UpdateTask { json, .. }
            | Command::DeleteTask { json, .. }
            | Command::Contacts { json, .. }
            | Command::Sync { json, .. }
            | Command::Update { json, .. } => *json,
            Command::Daemon { command } => match command {
                DaemonCommand::Start { json }
                | DaemonCommand::Stop { json }
                | DaemonCommand::Status { json }
                | DaemonCommand::Restart { json } => *json,
                DaemonCommand::Run => false,
            },
            Command::Preview { .. }
            | Command::PreviewFile { .. }
            | Command::Tui
            | Command::Serve { .. }
            | Command::Mcp { .. } => false,
        }
    }
}
