//! Top-level CLI [`Command`] subcommand definitions.

use std::path::PathBuf;

use clap::Subcommand;

use crate::config;

use super::DaemonCommand;

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Sign in with Microsoft Entra ID (OAuth 2.0) and store tokens
    #[command(visible_alias = "in")]
    Login {
        #[arg(long)]
        client_id: Option<String>,
        #[arg(long)]
        tenant_id: Option<String>,
        #[arg(long)]
        device_code: bool,
        #[arg(long)]
        client_secret: Option<String>,
        #[arg(long, visible_alias = "token")]
        access_token: Option<String>,
        #[arg(long, value_name = "PATH")]
        token_file: Option<PathBuf>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        json: bool,
    },
    /// Remove stored authentication tokens
    #[command(visible_alias = "out")]
    Logout {
        #[arg(long)]
        json: bool,
    },
    /// Display the currently signed-in user profile, token expiry, scopes, and auth source
    Whoami {
        #[arg(long)]
        json: bool,
    },
    /// Show config/DB/keyring paths, image protocol, and optional live Graph diagnostics
    Doctor {
        /// Probe live Graph connectivity across Mail, Calendar, Contacts, and To Do
        #[arg(long, visible_alias = "probe")]
        online: bool,
        #[arg(long)]
        json: bool,
    },
    /// List Outlook mail folders with unread and total item counts
    Folders {
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        offline: bool,
        /// Read from local SQLite cache first (skips network requests when populated)
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
        /// Maximum number of items to return (with --json the default is 50)
        #[arg(long, visible_alias = "top")]
        limit: Option<usize>,
        /// With --json, continue from a previous response's next_cursor
        #[arg(
            long,
            requires = "json",
            conflicts_with = "refresh",
            value_name = "CURSOR"
        )]
        cursor: Option<String>,
    },
    /// List messages in Inbox or a specified mail folder
    #[command(visible_aliases = ["ls", "inbox"])]
    Mail {
        /// Folder name, well-known alias (inbox/sent/drafts/archive/trash/junk), or ID
        #[arg(long, default_value = "inbox")]
        folder: String,
        /// Maximum number of messages to return (a first online listing of a folder syncs the whole folder once)
        #[arg(long, visible_alias = "top", default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        unread: bool,
        #[arg(long)]
        flagged: bool,
        #[arg(long)]
        focused: bool,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        offline: bool,
        /// Read from local SQLite cache first (falls back to network if empty)
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
        /// With --json, return every cached field for each message (no attachment bytes)
        #[arg(long, requires = "json", conflicts_with = "compact")]
        full: bool,
        /// With --json, continue from a previous response's next_cursor
        #[arg(
            long,
            requires = "json",
            conflicts_with = "refresh",
            value_name = "CURSOR"
        )]
        cursor: Option<String>,
        /// With --json, same as the default list output (kept for compatibility)
        #[arg(long, requires = "json")]
        compact: bool,
        /// Render styled ANSI terminal output using the TUI theme (respects NO_COLOR=1)
        #[arg(short = 'p', long = "print", conflicts_with = "json")]
        print: bool,
        /// Pipe styled ANSI output through $PAGER (implies --print)
        #[arg(long, conflicts_with = "json")]
        pager: bool,
    },
    /// Read a mail message with full headers, body, and attachments
    #[command(visible_alias = "cat")]
    Read {
        message_id: String,
        /// Print raw HTML body instead of plain text / Markdown
        #[arg(long = "raw-html")]
        raw_html: bool,
        /// Mark the message as read on Microsoft Graph
        #[arg(long = "mark-read")]
        mark_read: bool,
        /// Render image attachments directly in the terminal
        #[arg(long = "preview-images")]
        preview_images: bool,
        #[arg(long)]
        offline: bool,
        /// Read from local SQLite cache first
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
        /// With --json, return every field including HTML and attachment metadata
        #[arg(long, requires = "json", conflicts_with = "compact")]
        full: bool,
        /// With --json, same as the default compact output (kept for compatibility)
        #[arg(long, requires = "json", conflicts_with_all = ["raw_html", "preview_images"])]
        compact: bool,
        /// Render styled ANSI terminal output using the TUI mail renderer (respects NO_COLOR=1)
        #[arg(short = 'p', long = "print", conflicts_with = "json")]
        print: bool,
        /// Pipe styled ANSI output through $PAGER (implies --print)
        #[arg(long, conflicts_with = "json")]
        pager: bool,
    },
    /// Compose and send a new email (supports Markdown, attachments, and inline images)
    #[command(visible_alias = "compose")]
    Send {
        /// Recipient email address (repeatable)
        #[arg(long = "to", required = true, value_name = "ADDR")]
        to: Vec<String>,
        /// CC email address (repeatable)
        #[arg(long = "cc", value_name = "ADDR")]
        cc: Vec<String>,
        /// BCC email address (repeatable)
        #[arg(long = "bcc", value_name = "ADDR")]
        bcc: Vec<String>,
        /// Email subject line
        #[arg(long, required = true, value_name = "SUBJ")]
        subject: String,
        /// Markdown email body (reads from stdin when omitted)
        #[arg(long = "body", value_name = "MD")]
        body: Option<String>,
        /// Read the Markdown body from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH")]
        body_file: Option<PathBuf>,
        /// File attachment path (repeatable)
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
        /// Inline image path embedded via CID (repeatable)
        #[arg(long = "inline", value_name = "IMG_PATH")]
        inline: Vec<PathBuf>,
        /// Message importance (normal, high, low)
        #[arg(long, default_value = "normal", value_parser = ["normal", "high", "low"])]
        importance: String,
        #[arg(long)]
        json: bool,
    },
    /// Reply to a mail message
    Reply {
        message_id: String,
        #[arg(required_unless_present = "body_file")]
        body_md: Option<String>,
        /// Read the Markdown reply from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH")]
        body_file: Option<PathBuf>,
        /// Reply to all recipients
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Forward a mail message to one or more recipients
    Forward {
        message_id: String,
        #[arg(long = "to", required = true, value_name = "ADDR")]
        to: Vec<String>,
        #[arg(value_name = "COMMENT_MD")]
        comment_md: Option<String>,
        /// Read the Markdown comment from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH")]
        comment_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Edit an existing Outlook draft
    #[command(group(clap::ArgGroup::new("draft_edit").args(["subject", "body", "body_file", "body_html", "body_html_file"]).multiple(true).required(true)))]
    EditDraft {
        message_id: String,
        #[arg(long)]
        subject: Option<String>,
        /// Replace the body with rendered Markdown
        #[arg(long, conflicts_with_all = ["body_html", "body_html_file"])]
        body: Option<String>,
        /// Read the Markdown body from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH", conflicts_with_all = ["body_html", "body_html_file"])]
        body_file: Option<PathBuf>,
        /// Replace the body with the supplied HTML
        #[arg(long)]
        body_html: Option<String>,
        /// Read the HTML body from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH")]
        body_html_file: Option<PathBuf>,
        /// Only change the draft while it still has this etag (from its --json output)
        #[arg(long, value_name = "ETAG")]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update read/unread or flag status on a mail message
    Mark {
        message_id: String,
        #[arg(long, conflicts_with = "unread")]
        read: bool,
        #[arg(long, conflicts_with = "read")]
        unread: bool,
        #[arg(long, conflicts_with = "unflag")]
        flag: bool,
        #[arg(long, conflicts_with = "flag")]
        unflag: bool,
        #[arg(long)]
        json: bool,
    },
    /// Move a mail message to another folder (accepts folder name, alias, or ID)
    Move {
        message_id: String,
        dest_folder: String,
        #[arg(long)]
        json: bool,
        /// With --json, include the full moved message (no attachment bytes)
        #[arg(long, requires = "json")]
        full: bool,
    },
    /// Archive a mail message (shortcut for `outlook move <MESSAGE_ID> archive`)
    Archive {
        message_id: String,
        #[arg(long)]
        json: bool,
        /// With --json, include the full moved message (no attachment bytes)
        #[arg(long, requires = "json")]
        full: bool,
    },
    /// Delete a mail message
    #[command(visible_alias = "rm")]
    Delete {
        message_id: String,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        json: bool,
    },
    /// Search messages in local SQLite FTS5 or remotely via Graph KQL `$search`
    Search {
        query: String,
        #[arg(long)]
        folder: Option<String>,
        /// Query Microsoft Graph KQL `$search` in addition to local cache
        #[arg(long)]
        remote: bool,
        /// Maximum number of results to return
        #[arg(long, visible_alias = "top", default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
        /// With --json, return full message fields in remote results (no attachment bytes)
        #[arg(long, requires = "json")]
        full: bool,
        /// With --remote --json, continue from a previous response's next_cursor
        #[arg(long, requires_all = ["remote", "json"], value_name = "CURSOR")]
        cursor: Option<String>,
    },
    /// Download a mail attachment to disk
    #[command(visible_alias = "dl")]
    Download {
        message_id: String,
        /// Attachment 0-based index, attachment ID, or filename
        #[arg(long, value_name = "IDX_OR_NAME")]
        attachment: Option<String>,
        /// Output directory (defaults to configured download_dir)
        #[arg(long, visible_alias = "out", value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Use the cached message and cached attachment bytes without calling Graph
        #[arg(long)]
        offline: bool,
        #[arg(long)]
        json: bool,
    },
    /// Render a mail image attachment directly in the terminal
    Preview {
        message_id: String,
        /// Attachment 0-based index, attachment ID, or filename
        #[arg(long, value_name = "IDX_OR_NAME")]
        attachment: Option<String>,
        #[arg(long)]
        offline: bool,
        #[arg(long)]
        cols: Option<u16>,
        #[arg(long)]
        rows: Option<u16>,
        /// Image rendering protocol override (auto, kitty, iterm2, sixel, halfblock)
        #[arg(long, value_name = "PROTO")]
        protocol: Option<String>,
    },
    /// Render a local image file in the terminal
    #[command(name = "preview-file")]
    PreviewFile {
        image_path: PathBuf,
        #[arg(long)]
        cols: Option<u16>,
        #[arg(long)]
        rows: Option<u16>,
        /// Image rendering protocol override (auto, kitty, iterm2, sixel, halfblock)
        #[arg(long, value_name = "PROTO")]
        protocol: Option<String>,
    },
    /// List upcoming calendar events
    #[command(visible_aliases = ["cal", "events"])]
    Calendar {
        /// Number of days to show starting from `--from` (or today)
        #[arg(long, default_value_t = 7)]
        days: i64,
        /// Window start timestamp (ISO-8601 or YYYY-MM-DD)
        #[arg(long, visible_alias = "start", value_name = "ISO")]
        from: Option<String>,
        /// Window end timestamp (ISO-8601 or YYYY-MM-DD)
        #[arg(long, visible_alias = "end", value_name = "ISO")]
        to: Option<String>,
        /// Maximum number of events to return
        #[arg(long, visible_alias = "top", default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        offline: bool,
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
        /// With --json, include body_html on each event
        #[arg(long, requires = "json")]
        full: bool,
    },
    /// Read full details and attendees of a calendar event
    Event {
        event_id: String,
        #[arg(long)]
        offline: bool,
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
        /// With --json, return every field including body_html
        #[arg(long, requires = "json", conflicts_with = "compact")]
        full: bool,
        /// With --json, same as the default compact output (kept for compatibility)
        #[arg(long, requires = "json")]
        compact: bool,
    },
    /// Create a new calendar event
    #[command(name = "create-event")]
    CreateEvent {
        #[arg(long, required = true)]
        subject: String,
        /// Start: RFC3339 (exact instant), wall clock `YYYY-MM-DD HH:MM` (machine zone, or --time-zone), or `YYYY-MM-DD` with --all-day
        #[arg(long, required = true, value_name = "ISO")]
        start: String,
        /// End, in the same form as --start. With --all-day the end date is exclusive
        #[arg(long, required = true, value_name = "ISO")]
        end: String,
        #[arg(long)]
        location: Option<String>,
        #[arg(long = "attendee", visible_alias = "to", value_name = "EMAIL")]
        attendee: Vec<String>,
        #[arg(long)]
        body: Option<String>,
        /// Read the event body from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH")]
        body_file: Option<PathBuf>,
        #[arg(long = "online", visible_alias = "teams-meeting")]
        online: bool,
        /// All-day event: --start and --end must be `YYYY-MM-DD`; end is exclusive (next day for a one-day event)
        #[arg(long = "all-day")]
        all_day: bool,
        /// IANA or Windows zone. Wall-clock times are read in this zone; RFC3339 times stay exact instants (UTC)
        #[arg(long)]
        time_zone: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update the subject, times, location, or body of an existing calendar event
    #[command(group(clap::ArgGroup::new("event_edit").args(["subject", "start", "end", "location", "body"]).multiple(true).required(true)))]
    UpdateEvent {
        event_id: String,
        #[arg(long, visible_alias = "title")]
        subject: Option<String>,
        /// RFC3339, wall-clock time in the event's zone, or an all-day date
        #[arg(long)]
        start: Option<String>,
        /// RFC3339, wall-clock time in the event's zone, or an exclusive all-day end date
        #[arg(long)]
        end: Option<String>,
        #[arg(long)]
        location: Option<String>,
        /// Replace the body with rendered Markdown (an online meeting keeps its join block)
        #[arg(long)]
        body: Option<String>,
        /// Only change the event while it still has this etag (from its --json output)
        #[arg(long, value_name = "ETAG")]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Respond (RSVP) to a calendar event invitation (`accept`, `tentative`, `decline`)
    Rsvp {
        event_id: String,
        response: String,
        #[arg(long, value_name = "TEXT")]
        comment: Option<String>,
        /// Read the comment from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH")]
        comment_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a calendar event
    #[command(name = "delete-event")]
    DeleteEvent {
        event_id: String,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        json: bool,
    },
    /// List Microsoft To Do tasks
    #[command(visible_alias = "todo")]
    Tasks {
        #[arg(long, default_value = "tasks", value_name = "NAME_OR_ID")]
        list: String,
        /// Include completed tasks
        #[arg(long)]
        all: bool,
        /// Maximum number of tasks to return
        #[arg(long, visible_alias = "top", default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        offline: bool,
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
    },
    /// List Microsoft To Do task lists
    #[command(name = "task-lists")]
    TaskLists {
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        offline: bool,
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
        /// Maximum number of items to return (with --json the default is 50)
        #[arg(long, visible_alias = "top")]
        limit: Option<usize>,
        /// With --json, continue from a previous response's next_cursor
        #[arg(
            long,
            requires = "json",
            conflicts_with = "refresh",
            value_name = "CURSOR"
        )]
        cursor: Option<String>,
    },
    /// Add a new Microsoft To Do task
    #[command(name = "add-task")]
    AddTask {
        title: String,
        #[arg(long, default_value = "tasks", value_name = "NAME_OR_ID")]
        list: String,
        #[arg(long, value_name = "YYYY-MM-DD")]
        due: Option<String>,
        #[arg(long, default_value = "normal", value_parser = ["normal", "high", "low"])]
        importance: String,
        #[arg(long, visible_alias = "body", value_name = "TEXT")]
        notes: Option<String>,
        /// Read the notes from a file (`-` reads stdin)
        #[arg(long, value_name = "PATH")]
        notes_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Mark a Microsoft To Do task as completed (or incomplete with `--undo`)
    Done {
        task_id: String,
        #[arg(long, default_value = "tasks", value_name = "NAME_OR_ID")]
        list: String,
        #[arg(long)]
        undo: bool,
        #[arg(long)]
        json: bool,
    },
    /// Update an existing Microsoft To Do task's title or due date
    #[command(group(clap::ArgGroup::new("task_edit").args(["title", "due"]).multiple(true).required(true)))]
    UpdateTask {
        task_id: String,
        #[arg(long, default_value = "tasks", value_name = "NAME_OR_ID")]
        list: String,
        #[arg(long)]
        title: Option<String>,
        /// New due date (YYYY-MM-DD at midnight UTC, or RFC3339)
        #[arg(long)]
        due: Option<String>,
        /// Only change the task while it still has this etag (from its --json output)
        #[arg(long, value_name = "ETAG")]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a Microsoft To Do task
    #[command(name = "delete-task")]
    DeleteTask {
        task_id: String,
        #[arg(long, default_value = "tasks", value_name = "NAME_OR_ID")]
        list: String,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        json: bool,
    },
    /// List or search personal Outlook contacts and org directory
    Contacts {
        #[arg(long, visible_alias = "q", value_name = "Q")]
        query: Option<String>,
        #[arg(long, visible_alias = "top", default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        offline: bool,
        #[arg(long, visible_alias = "fast")]
        cached: bool,
        #[arg(long)]
        json: bool,
    },
    /// Perform a full sync of mail folders, inbox, calendar, tasks, and contacts to SQLite
    Sync {
        /// Calendar lookahead window in days
        #[arg(long, default_value_t = 14)]
        days: i64,
        /// Maximum items per domain to sync
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Check for or apply updates from GitHub Releases
    Update {
        #[arg(long)]
        check: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Launch the interactive terminal UI (TUI)
    Tui,
    /// Start the local HTTP JSON API server for agents
    #[command(visible_alias = "api")]
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        #[arg(long, default_value_t = config::DEFAULT_SERVE_PORT)]
        port: u16,
        /// Secret Bearer API key (mandatory when binding to a non-loopback address). Without it a
        /// loopback server generates a random token for the run and prints it to stderr
        #[arg(long = "api-key", visible_alias = "token", value_name = "KEY")]
        api_key: Option<String>,
        /// Serve loopback clients without authentication instead of generating a token
        #[arg(long = "allow-keyless", conflicts_with = "api_key")]
        allow_keyless: bool,
        /// Browser origin allowed to call the API, e.g. http://localhost:5173 (repeatable; none by default)
        #[arg(long = "cors-origin", value_name = "ORIGIN")]
        cors_origin: Vec<String>,
        /// Expose write tools on `POST /mcp` (read-only tools only by default)
        #[arg(long = "mcp-allow-write")]
        mcp_allow_write: bool,
        /// Character threshold for truncating `POST /mcp` tool results
        #[arg(long = "mcp-max-output-chars", value_name = "CHARS", default_value_t = bitefoundry_mcp::DEFAULT_MAX_OUTPUT_CHARS)]
        mcp_max_output_chars: usize,
    },
    /// Start the stdio MCP (JSON-RPC 2.0) server for agents
    #[command(visible_alias = "mcp-server")]
    Mcp {
        /// Hide write tools and reject calls to them
        #[arg(long)]
        read_only: bool,
        /// Character threshold for truncating tool results
        #[arg(long, value_name = "CHARS", default_value_t = crate::mcp::DEFAULT_MAX_OUTPUT_CHARS)]
        max_output_chars: usize,
    },
    /// Control the background sync daemon (`start` | `stop` | `status` | `restart` | `run`)
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
}
