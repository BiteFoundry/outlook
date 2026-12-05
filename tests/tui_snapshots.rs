//! Deterministic Ratatui `TestBackend` snapshot tests for `outlook-cli`.
//!
//! Uses `insta` to lock rendered TUI frames across core workspace tabs (Mail, Calendar,
//! To Do Tasks), responsive width breakpoints (`120x36` Wide, `80x24` Medium, `72x24` Narrow),
//! and modal overlays (Mail Compose, Event Form, Search, Command Palette, Settings, Confirm, Help).
//!
//! All fixtures use fixed naive ISO-8601 timestamps, a fixed past calendar month (`2025-11`),
//! virtual POSIX paths, explicit `Theme::midnight_dark()` + `Halfblock` graphics caps, and
//! deterministic post-render scrubbers for OS config paths and local timezone offsets so
//! snapshots match byte-for-byte on Windows, macOS, and Linux CI.

use std::path::PathBuf;

use chrono::{Local, NaiveDate};
use outlook_cli::{
    auth::AuthManager,
    config::{
        AppConfig, DensityMode, ImageProtocolPreference, ThemePreset, DEFAULT_AUTH_BASE_URL,
        DEFAULT_GRAPH_BASE_URL,
    },
    graph::GraphClient,
    img_preview::{TerminalGraphicsCaps, TerminalImageProtocol},
    models::{
        CalendarEvent, ContactItem, EmailRecipient, EventAttendee, MailAttachment, MailFolder,
        MailMessage, MailSearchHit, TodoList, TodoTask, UserProfile,
    },
    storage::Storage,
    sync::{FocusTarget, SyncController},
    ui::{
        self,
        action::Action,
        app::{AppState, CalendarRangeFilter, Focus, NarrowPane, UiState},
        nav_pane::{TAB_CALENDAR, TAB_MAIL, TAB_TASKS},
        overlays::{
            command_palette::CommandPalette, event_form::EventFormOverlay,
            mail_compose::MailComposeOverlay, search::SearchOverlay, settings::SettingsState,
            Overlay,
        },
        theme::Theme,
    },
};
use ratatui::{
    backend::TestBackend,
    buffer::{Buffer, CellDiffOption},
    Terminal,
};
use tokio::sync::{mpsc, watch};

/// Converts a Ratatui [`Buffer`] into a deterministic, human-readable UTF-8 string
/// suitable for `insta::assert_snapshot!`.
///
/// Each row is extracted cell-by-cell (skipping continuation cells of double-width
/// glyphs), trailing spaces are trimmed per line, and rows are joined with `\n`.
fn buffer_to_snapshot_string(buf: &Buffer) -> String {
    let area = buf.area;
    let mut lines = Vec::with_capacity(area.height as usize);
    for y in area.top()..area.bottom() {
        let mut row = String::with_capacity(area.width as usize);
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                if cell.diff_option == CellDiffOption::Skip {
                    continue;
                }
                let sym = cell.symbol();
                if sym.is_empty() {
                    row.push(' ');
                } else {
                    row.push_str(sym);
                }
            }
        }
        lines.push(row.trim_end_matches(' ').to_string());
    }
    lines.join("\n")
}

/// Renders a single frame of the full TUI into a `TestBackend` of size `width x height`
/// and returns its deterministic text snapshot representation.
fn render_snapshot(app: &mut AppState, ui: &mut UiState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    terminal
        .draw(|frame| {
            let _ = ui::draw(frame, app, ui);
        })
        .expect("draw test frame");
    buffer_to_snapshot_string(terminal.backend().buffer())
}

/// Normalizes the machine-local UTC offset printed by `calendar_view` (`(+09:00)` / `(-05:00)`)
/// to `(+00:00)` while preserving exact character width.
fn scrub_local_tz_offset(rendered: &str) -> String {
    let local_offset = format!("({})", Local::now().format("%:z"));
    rendered.replace(&local_offset, "(+00:00)")
}

/// Scrubs the OS-specific `Config file` row inside the borderless `Settings` modal to a fixed
/// POSIX path while preserving column alignment for any background pane to the right.
fn scrub_settings_config_path(rendered: &str) -> String {
    const LABEL: &str = " Config file           ";
    const REPLACEMENT: &str = "/config/outlook-cli/config.toml";
    const VALUE_SLOT_WIDTH: usize = 52;

    rendered
        .lines()
        .map(|line| {
            let Some(label_idx) = line.find(LABEL) else {
                return line.to_string();
            };
            let val_start = label_idx + LABEL.len();
            let rest = &line[val_start..];
            let mut consumed = 0usize;
            let mut suffix_byte = rest.len();
            for (byte_idx, ch) in rest.char_indices() {
                if consumed >= VALUE_SLOT_WIDTH {
                    suffix_byte = byte_idx;
                    break;
                }
                consumed += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
            }
            let suffix = &rest[suffix_byte..];
            let repl_width = unicode_width::UnicodeWidthStr::width(REPLACEMENT);
            let padded = if repl_width >= VALUE_SLOT_WIDTH {
                REPLACEMENT
                    .chars()
                    .take(VALUE_SLOT_WIDTH)
                    .collect::<String>()
            } else {
                format!("{REPLACEMENT}{}", " ".repeat(VALUE_SLOT_WIDTH - repl_width))
            };
            format!("{}{}{}", &line[..val_start], padded, suffix)
                .trim_end_matches(' ')
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn recipient(name: &str, address: &str) -> EmailRecipient {
    EmailRecipient {
        name: Some(name.to_string()),
        address: address.to_string(),
    }
}

struct SnapshotFixture {
    app: AppState,
    ui: UiState,
}

impl SnapshotFixture {
    fn new() -> Self {
        let cfg = AppConfig {
            graph_base_url: DEFAULT_GRAPH_BASE_URL.to_string(),
            auth_base_url: DEFAULT_AUTH_BASE_URL.to_string(),
            theme: ThemePreset::Dark,
            density: DensityMode::Cozy,
            show_nav_rail: true,
            group_threads: true,
            focused_only: false,
            notify: true,
            inline_images: false,
            image_protocol: ImageProtocolPreference::Halfblock,
            download_dir: "/downloads/outlook".to_string(),
            favorite_folders: Vec::new(),
            ..AppConfig::default()
        };

        let auth = AuthManager::new(cfg.clone()).expect("auth init");
        let graph = GraphClient::new(cfg.clone(), auth.clone()).expect("graph init");
        let storage = Storage::open_in_memory().expect("in-memory sqlite");
        let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let sync_ctrl = SyncController::from_channels(focus_tx, cmd_tx);
        let (ui_tx, _ui_rx) = mpsc::unbounded_channel();

        let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        app.download_dir = PathBuf::from("/downloads/outlook");
        app.sync_summary = "Synced".to_string();
        app.daemon_attached = false;
        app.daemon_pid = None;
        app.my_display_name = "Alex Rivera".to_string();
        app.my_email = "alex.rivera@acme.dev".to_string();
        app.my_profile = Some(UserProfile {
            id: "u-alex".into(),
            display_name: "Alex Rivera".into(),
            email: Some("alex.rivera@acme.dev".into()),
            job_title: Some("Staff Platform Engineer".into()),
            department: Some("Acme Engineering".into()),
        });

        app.mail_folders = vec![
            MailFolder {
                id: "f-inbox".into(),
                display_name: "Inbox".into(),
                well_known_name: Some("inbox".into()),
                parent_folder_id: None,
                child_folder_count: 1,
                unread_item_count: 3,
                total_item_count: 42,
            },
            MailFolder {
                id: "f-drafts".into(),
                display_name: "Drafts".into(),
                well_known_name: Some("drafts".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 2,
            },
            MailFolder {
                id: "f-sent".into(),
                display_name: "Sent Items".into(),
                well_known_name: Some("sentitems".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 18,
            },
            MailFolder {
                id: "f-archive".into(),
                display_name: "Archive".into(),
                well_known_name: Some("archive".into()),
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 0,
                total_item_count: 124,
            },
            MailFolder {
                id: "f-releases".into(),
                display_name: "Releases".into(),
                well_known_name: None,
                parent_folder_id: None,
                child_folder_count: 0,
                unread_item_count: 1,
                total_item_count: 9,
            },
        ];
        app.active_folder_id = "f-inbox".to_string();

        // Use naive ISO-8601 strings (no trailing `Z` or offset) so `format_short_time` and
        // `format_full_time` take their deterministic slice path instead of converting through
        // `chrono::Local`.
        app.mail_messages = vec![
            MailMessage {
                id: "mail-1".into(),
                internet_message_id: None,
                conversation_id: Some("conv-v24".into()),
                folder_id: Some("f-inbox".into()),
                subject: "Q4 Platform v2.4 Release Sign-Off & Benchmarks".into(),
                from: Some(recipient("Elena Park", "elena.park@acme.dev")),
                to_recipients: vec![
                    recipient("Alex Rivera", "alex.rivera@acme.dev"),
                    recipient("Marcus Chen", "marcus.chen@acme.dev"),
                ],
                cc_recipients: vec![recipient("Priya Patel", "priya.patel@acme.dev")],
                bcc_recipients: vec![],
                reply_to: vec![],
                received_at: "2025-11-19T09:15:00".into(),
                sent_at: Some("2025-11-19T09:14:50".into()),
                last_modified_at: None,
                is_read: false,
                is_draft: false,
                flagged: true,
                importance: "high".into(),
                inference_classification: Some("focused".into()),
                has_attachments: true,
                body_loaded: true,
                preview: "All regional canary checks are green. P99 gateway latency dropped to 19ms."
                    .into(),
                body_html: "<h3>v2.4 Canary Summary</h3>\
                    <p>Hi team — all regional canary checks are <b>green</b> across US-East and EU-West.</p>\
                    <ul>\
                      <li>P99 Gateway Latency: <b>19ms</b> (down from 48ms)</li>\
                      <li>SQLite FTS5 Search: <b>3.2ms</b> cold median</li>\
                      <li>Zero error-budget burn across 24h soak</li>\
                    </ul>\
                    <p>Please sign off on the <a href=\"https://status.acme.dev/releases/v2.4\">Release Dashboard</a> \
                    and review <a href=\"https://github.com/acme/platform/pull/482\">PR #482</a> before 14:00 UTC.</p>\
                    <p>Best,<br/>Elena</p>"
                    .into(),
                body_plain: "v2.4 Canary Summary\nAll regional canary checks are green.".into(),
                attachments: vec![MailAttachment {
                    id: "att-1".into(),
                    name: "v24-benchmarks.pdf".into(),
                    content_type: "application/pdf".into(),
                    size: 842_100,
                    is_inline: false,
                    content_id: None,
                    content_bytes_b64: None,
                }],
                meeting_request: None,
                web_link: None,
                ..Default::default()
            },
            MailMessage {
                id: "mail-2".into(),
                internet_message_id: None,
                conversation_id: Some("conv-sre".into()),
                folder_id: Some("f-inbox".into()),
                subject: "Incident Runbook & On-Call Handoff Links".into(),
                from: Some(recipient("Marcus Chen", "marcus.chen@acme.dev")),
                to_recipients: vec![recipient("Alex Rivera", "alex.rivera@acme.dev")],
                cc_recipients: vec![recipient("Elena Park", "elena.park@acme.dev")],
                bcc_recipients: vec![],
                reply_to: vec![],
                received_at: "2025-11-19T08:42:00".into(),
                sent_at: Some("2025-11-19T08:41:55".into()),
                last_modified_at: None,
                is_read: false,
                is_draft: false,
                flagged: false,
                importance: "normal".into(),
                inference_classification: Some("focused".into()),
                has_attachments: false,
                body_loaded: true,
                preview: "Updated the failover docs and Grafana links ahead of tonight's rotation."
                    .into(),
                body_html: "<p>Hi Alex,</p>\
                    <p>I refreshed all links ahead of tonight's SRE rotation:</p>\
                    <ul>\
                      <li><a href=\"https://docs.acme.dev/runbooks/v24-failover\">Failover Runbook</a></li>\
                      <li><a href=\"https://metrics.acme.dev/d/gw-v24\">Grafana Edge Dashboard</a></li>\
                      <li><a href=\"https://pager.acme.dev/schedules/platform\">On-Call Schedule</a></li>\
                    </ul>\
                    <p>— Marcus</p>"
                    .into(),
                body_plain: "I refreshed all links ahead of tonight's SRE rotation.".into(),
                attachments: vec![],
                meeting_request: None,
                web_link: None,
                ..Default::default()
            },
            MailMessage {
                id: "mail-3".into(),
                internet_message_id: None,
                conversation_id: Some("conv-sec".into()),
                folder_id: Some("f-inbox".into()),
                subject: "Security Audit: Entra ID PKCE Scope Review".into(),
                from: Some(recipient("Priya Patel", "priya.patel@acme.dev")),
                to_recipients: vec![recipient("Alex Rivera", "alex.rivera@acme.dev")],
                cc_recipients: vec![],
                bcc_recipients: vec![],
                reply_to: vec![],
                received_at: "2025-11-19T07:55:00".into(),
                sent_at: None,
                last_modified_at: None,
                is_read: false,
                is_draft: false,
                flagged: true,
                importance: "normal".into(),
                inference_classification: Some("focused".into()),
                has_attachments: true,
                body_loaded: true,
                preview: "Confirmed least-privilege delegated scopes and OS keyring isolation."
                    .into(),
                body_html: "<p>Security review passed with zero findings.</p>".into(),
                body_plain: "Security review passed with zero findings.".into(),
                attachments: vec![MailAttachment {
                    id: "att-2".into(),
                    name: "oauth-scope-audit.md".into(),
                    content_type: "text/markdown".into(),
                    size: 14_320,
                    is_inline: false,
                    content_id: None,
                    content_bytes_b64: None,
                }],
                meeting_request: None,
                web_link: None,
                ..Default::default()
            },
            MailMessage {
                id: "mail-4".into(),
                internet_message_id: None,
                conversation_id: Some("conv-design".into()),
                folder_id: Some("f-inbox".into()),
                subject: "Minimal-Chrome TUI Palette & Accessibility Check".into(),
                from: Some(recipient("Sofia Morales", "sofia.morales@acme.dev")),
                to_recipients: vec![recipient("Alex Rivera", "alex.rivera@acme.dev")],
                cc_recipients: vec![],
                bcc_recipients: vec![],
                reply_to: vec![],
                received_at: "2025-11-18T16:20:00".into(),
                sent_at: None,
                last_modified_at: None,
                is_read: true,
                is_draft: false,
                flagged: false,
                importance: "normal".into(),
                inference_classification: Some("focused".into()),
                has_attachments: false,
                body_loaded: true,
                preview: "Contrast ratios across Midnight Dark and Daylight Light pass WCAG AA."
                    .into(),
                body_html: "<p>Contrast ratios pass WCAG AA.</p>".into(),
                body_plain: "Contrast ratios pass WCAG AA.".into(),
                attachments: vec![],
                meeting_request: None,
                web_link: None,
                ..Default::default()
            },
        ];
        app.active_mail_id = Some("mail-1".to_string());

        // Fixed November 2025 events with naive ISO strings so `event_local_date` and
        // `format_hhmm` never shift across timezones and never hit TODAY/TOMORROW headers.
        app.calendar_events = vec![
            CalendarEvent {
                id: "ev-1".into(),
                subject: "Platform Daily Standup".into(),
                start_iso: "2025-11-19T09:30:00".into(),
                end_iso: "2025-11-19T09:45:00".into(),
                time_zone: "UTC".into(),
                is_all_day: false,
                location: Some("Microsoft Teams Meeting".into()),
                organizer_name: Some("Elena Park".into()),
                organizer_email: Some("elena.park@acme.dev".into()),
                attendees: vec![
                    EventAttendee {
                        name: Some("Elena Park".into()),
                        address: "elena.park@acme.dev".into(),
                        attendee_type: "required".into(),
                        response_status: "organizer".into(),
                    },
                    EventAttendee {
                        name: Some("Alex Rivera".into()),
                        address: "alex.rivera@acme.dev".into(),
                        attendee_type: "required".into(),
                        response_status: "accepted".into(),
                    },
                ],
                response_status: "accepted".into(),
                is_online_meeting: true,
                online_meeting_url: Some(
                    "https://teams.microsoft.com/l/meetup-join/acme-standup".into(),
                ),
                body_html: "<p>Quick sync on v2.4 canary rollout and blockers.</p>".into(),
                body_plain: "Quick sync on v2.4 canary rollout and blockers.".into(),
                is_cancelled: false,
                web_link: None,
                ..Default::default()
            },
            CalendarEvent {
                id: "ev-2".into(),
                subject: "v2.4.0 Production Go / No-Go Review".into(),
                start_iso: "2025-11-19T14:00:00".into(),
                end_iso: "2025-11-19T14:45:00".into(),
                time_zone: "UTC".into(),
                is_all_day: false,
                location: Some("Conf Room 4B / Teams".into()),
                organizer_name: Some("Alex Rivera".into()),
                organizer_email: Some("alex.rivera@acme.dev".into()),
                attendees: vec![
                    EventAttendee {
                        name: Some("Alex Rivera".into()),
                        address: "alex.rivera@acme.dev".into(),
                        attendee_type: "required".into(),
                        response_status: "organizer".into(),
                    },
                    EventAttendee {
                        name: Some("Elena Park".into()),
                        address: "elena.park@acme.dev".into(),
                        attendee_type: "required".into(),
                        response_status: "accepted".into(),
                    },
                    EventAttendee {
                        name: Some("Priya Patel".into()),
                        address: "priya.patel@acme.dev".into(),
                        attendee_type: "required".into(),
                        response_status: "accepted".into(),
                    },
                    EventAttendee {
                        name: Some("Marcus Chen".into()),
                        address: "marcus.chen@acme.dev".into(),
                        attendee_type: "optional".into(),
                        response_status: "tentativelyAccepted".into(),
                    },
                ],
                response_status: "organizer".into(),
                is_online_meeting: true,
                online_meeting_url: Some(
                    "https://teams.microsoft.com/l/meetup-join/acme-gonogo".into(),
                ),
                body_html: "<p>Final telemetry review before promoting US-East and EU-West to 100% traffic.</p>".into(),
                body_plain: "Final telemetry review before promoting US-East and EU-West to 100% traffic.".into(),
                is_cancelled: false,
                web_link: None,
                ..Default::default()
            },
            CalendarEvent {
                id: "ev-3".into(),
                subject: "Q4 Sprint Demo & Retrospective".into(),
                start_iso: "2025-11-20T11:00:00".into(),
                end_iso: "2025-11-20T12:00:00".into(),
                time_zone: "UTC".into(),
                is_all_day: false,
                location: Some("Main Auditorium / Teams".into()),
                organizer_name: Some("Sofia Morales".into()),
                organizer_email: Some("sofia.morales@acme.dev".into()),
                attendees: vec![],
                response_status: "tentativelyAccepted".into(),
                is_online_meeting: true,
                online_meeting_url: Some(
                    "https://teams.microsoft.com/l/meetup-join/acme-retro".into(),
                ),
                body_html: "<p>Live demo of TUI features and sprint retrospective.</p>".into(),
                body_plain: "Live demo of TUI features and sprint retrospective.".into(),
                is_cancelled: false,
                web_link: None,
                ..Default::default()
            },
        ];
        app.active_event_id = Some("ev-2".to_string());

        app.todo_lists = vec![
            TodoList {
                id: "list-release".into(),
                display_name: "v2.4 Release".into(),
                wellknown_list_name: Some("defaultList".into()),
                is_owner: true,
                is_shared: false,
            },
            TodoList {
                id: "list-sre".into(),
                display_name: "SRE & Infra".into(),
                wellknown_list_name: None,
                is_owner: true,
                is_shared: true,
            },
            TodoList {
                id: "list-personal".into(),
                display_name: "Personal".into(),
                wellknown_list_name: None,
                is_owner: true,
                is_shared: false,
            },
        ];
        app.active_todo_list_id = Some("list-release".to_string());
        app.todo_tasks = vec![
            TodoTask {
                etag: None,
                id: "t-1".into(),
                list_id: "list-release".into(),
                title: "Promote EU-West & US-East canary to 100%".into(),
                status: "inProgress".into(),
                importance: "high".into(),
                body_plain: Some(
                    "Confirm zero 5xx spikes on Grafana Latency Board before flipping final weight.\nNotify #platform-release once complete."
                        .into(),
                ),
                due_date_iso: Some("2025-11-19T16:00:00".into()),
                reminder_iso: Some("2025-11-19T15:30:00".into()),
                completed_at: None,
                created_at: None,
                updated_at: None,
            },
            TodoTask {
                etag: None,
                id: "t-2".into(),
                list_id: "list-release".into(),
                title: "Publish release notes & SHA256SUMS checksums".into(),
                status: "notStarted".into(),
                importance: "high".into(),
                body_plain: Some(
                    "Attach AlmaLinux 8 GLIBC 2.28 verification logs to GitHub Release.".into(),
                ),
                due_date_iso: Some("2025-11-19T18:00:00".into()),
                reminder_iso: None,
                completed_at: None,
                created_at: None,
                updated_at: None,
            },
            TodoTask {
                etag: None,
                id: "t-3".into(),
                list_id: "list-release".into(),
                title: "Review PR #482 connection pool backpressure tests".into(),
                status: "notStarted".into(),
                importance: "normal".into(),
                body_plain: Some(
                    "Check edge-case reconnect timeouts under simulated packet loss.".into(),
                ),
                due_date_iso: Some("2025-11-20T12:00:00".into()),
                reminder_iso: None,
                completed_at: None,
                created_at: None,
                updated_at: None,
            },
            TodoTask {
                etag: None,
                id: "t-4".into(),
                list_id: "list-release".into(),
                title: "Verify Entra ID PKCE scopes & keyring fallback".into(),
                status: "completed".into(),
                importance: "normal".into(),
                body_plain: Some("Signed off by Priya Patel in Security Audit.".into()),
                due_date_iso: Some("2025-11-19T09:00:00".into()),
                reminder_iso: None,
                completed_at: Some("2025-11-19T08:15:00".into()),
                created_at: None,
                updated_at: None,
            },
        ];
        app.active_todo_task_id = Some("t-1".to_string());

        app.contacts = vec![
            ContactItem {
                id: "c-elena".into(),
                display_name: "Elena Park".into(),
                given_name: Some("Elena".into()),
                surname: Some("Park".into()),
                email_addresses: vec!["elena.park@acme.dev".into()],
                mobile_phone: None,
                business_phones: vec![],
                company_name: Some("Acme Corp".into()),
                job_title: Some("Principal Engineer".into()),
                department: Some("Platform".into()),
                notes: None,
                source: "directory".into(),
            },
            ContactItem {
                id: "c-marcus".into(),
                display_name: "Marcus Chen".into(),
                given_name: Some("Marcus".into()),
                surname: Some("Chen".into()),
                email_addresses: vec!["marcus.chen@acme.dev".into()],
                mobile_phone: None,
                business_phones: vec![],
                company_name: Some("Acme Corp".into()),
                job_title: Some("Staff SRE".into()),
                department: Some("Reliability".into()),
                notes: None,
                source: "directory".into(),
            },
            ContactItem {
                id: "c-priya".into(),
                display_name: "Priya Patel".into(),
                given_name: Some("Priya".into()),
                surname: Some("Patel".into()),
                email_addresses: vec!["priya.patel@acme.dev".into()],
                mobile_phone: None,
                business_phones: vec![],
                company_name: Some("Acme Corp".into()),
                job_title: Some("Security Lead".into()),
                department: Some("Security".into()),
                notes: None,
                source: "directory".into(),
            },
        ];

        let mut ui = UiState::from_config(&cfg);
        ui.theme = Theme::midnight_dark();
        ui.theme_preset = ThemePreset::Dark;
        ui.density = DensityMode::Cozy;
        ui.show_nav_rail = true;
        ui.inline_images = false;
        ui.graphics_caps = TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Halfblock,
            cell_px: (8, 16),
            cell_px_exact: false,
        };
        ui.active_nav_tab = TAB_MAIL;
        ui.nav_selected = 1; // Inbox
        ui.focus = Focus::List;
        ui.mail_list_scroll.selected_idx = Some(0);
        ui.cal_month_cursor = NaiveDate::from_ymd_opt(2025, 11, 1).unwrap();
        ui.cal_range = CalendarRangeFilter::AllUpcoming;
        ui.spinner_tick = 0;
        ui.toasts.clear();

        Self { app, ui }
    }
}

#[test]
fn snapshot_mail_three_pane_wide_120x36() {
    let mut fx = SnapshotFixture::new();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_mail_medium_stacked_80x24() {
    let mut fx = SnapshotFixture::new();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 80, 24);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_mail_narrow_reader_72x24() {
    let mut fx = SnapshotFixture::new();
    fx.ui.narrow_pane = NarrowPane::Read;
    fx.ui.focus = Focus::Reader;
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 72, 24);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_calendar_agenda_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.active_nav_tab = TAB_CALENDAR;
    fx.ui.cal_range = CalendarRangeFilter::AllUpcoming;
    fx.ui.focus = Focus::List;
    fx.ui.cal_list_scroll.selected_idx = Some(1);
    fx.app.active_event_id = Some("ev-2".to_string());
    let rendered = scrub_local_tz_offset(&render_snapshot(&mut fx.app, &mut fx.ui, 120, 36));
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_todo_tasks_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.active_nav_tab = TAB_TASKS;
    fx.ui.focus = Focus::List;
    fx.ui.todo_list_scroll.selected_idx = Some(0);
    fx.app.active_todo_task_id = Some("t-1".to_string());
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_mail_compose_120x36() {
    let mut fx = SnapshotFixture::new();
    let mut compose = MailComposeOverlay::new();
    compose.to = "elena.park@acme.dev, marcus.chen@acme.dev".to_string();
    compose.cc = "priya.patel@acme.dev".to_string();
    compose.subject = "Re: Q4 Platform v2.4 Release Sign-Off".to_string();
    compose.body.load_text(
        "Approved from Platform SRE!\n\nAttached the final latency summary and rollback checklist.\nPromoting to 100% at 14:00 UTC.",
    );
    compose
        .attachments
        .push(PathBuf::from("/workspace/acme-platform/v24-load-test.pdf"));
    compose
        .attachments
        .push(PathBuf::from("/workspace/acme-platform/latency-p99.png"));
    compose.field = 4;
    compose.suggestion_dismissed = true;
    fx.ui.push_overlay(Overlay::mail_compose(compose));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_event_form_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.active_nav_tab = TAB_CALENDAR;
    let mut form = EventFormOverlay::new();
    form.subject = "v2.4.1 Post-Release Retro & Metrics".to_string();
    form.start = "2025-11-20 14:00".to_string();
    form.end = "2025-11-20 15:00".to_string();
    form.attendees = "elena.park@acme.dev, marcus.chen@acme.dev".to_string();
    form.location = "Conf Room 4B / Teams".to_string();
    form.is_online_meeting = true;
    form.notes = "Review regional rollout latency and error-budget graphs.".to_string();
    form.field = 0;
    fx.ui.push_overlay(Overlay::EventForm(form));
    let rendered = scrub_local_tz_offset(&render_snapshot(&mut fx.app, &mut fx.ui, 120, 36));
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_search_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.app.search_query = "v2.4".to_string();
    fx.app.search_remote_done = false;
    fx.app.searching = false;
    fx.app.search_results = vec![
        MailSearchHit {
            id: "mail-1".into(),
            conversation_id: Some("conv-v24".into()),
            folder_id: Some("f-inbox".into()),
            subject: "Q4 Platform v2.4 Release Sign-Off & Benchmarks".into(),
            from_display: "Elena Park".into(),
            received_at: "2025-11-19T09:15:00".into(),
            snippet: "All regional canary checks are green. P99 gateway latency dropped to 19ms."
                .into(),
            has_attachments: true,
            is_read: false,
            flagged: true,
        },
        MailSearchHit {
            id: "mail-2".into(),
            conversation_id: Some("conv-sre".into()),
            folder_id: Some("f-inbox".into()),
            subject: "Incident Runbook & On-Call Handoff Links".into(),
            from_display: "Marcus Chen".into(),
            received_at: "2025-11-19T08:42:00".into(),
            snippet: "Refreshed failover runbook and Grafana v2.4 edge dashboard links.".into(),
            has_attachments: false,
            is_read: false,
            flagged: false,
        },
    ];
    let overlay = SearchOverlay {
        query: "v2.4".to_string(),
        selected: 0,
    };
    fx.ui.push_overlay(Overlay::Search(overlay));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_command_palette_120x36() {
    let mut fx = SnapshotFixture::new();
    let mut palette = CommandPalette::new();
    palette.query = "@".to_string();
    palette.selected = 0;
    fx.ui.push_overlay(Overlay::CommandPalette(palette));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_settings_120x36() {
    let mut fx = SnapshotFixture::new();
    let settings = SettingsState { selected: 7 };
    fx.ui.push_overlay(Overlay::Settings(settings));
    let rendered = scrub_settings_config_path(&render_snapshot(&mut fx.app, &mut fx.ui, 120, 36));
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_confirm_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.push_overlay(Overlay::confirm(
        "Delete 'Q4 Platform v2.4 Release Sign-Off & Benchmarks'?",
        Some(Action::Noop),
    ));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_help_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.push_overlay(Overlay::help());
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_theme_picker_120x36() {
    let mut fx = SnapshotFixture::new();
    let catalog = bitefoundry_theme::discover_themes(&[]);
    let picker = bitefoundry_theme::ThemePickerState::new(catalog, "midnight-dark");
    fx.ui.push_overlay(Overlay::theme_picker(picker));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}
