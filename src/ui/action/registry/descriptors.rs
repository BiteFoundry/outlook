//! Static action descriptor table backing [`super::OUTLOOK_ACTIONS`].

use bitefoundry_tui_chrome::ActionDescriptor;

use super::{OutlookActionId, OutlookActionScope};

const BROWSE_SCOPES: &[OutlookActionScope] = &[
    OutlookActionScope::Nav,
    OutlookActionScope::List,
    OutlookActionScope::Reader,
];
const LIST_PANE_SCOPES: &[OutlookActionScope] =
    &[OutlookActionScope::Nav, OutlookActionScope::List];
const CONTENT_SCOPES: &[OutlookActionScope] =
    &[OutlookActionScope::List, OutlookActionScope::Reader];
const READER_ONLY: &[OutlookActionScope] = &[OutlookActionScope::Reader];

const GROUP_NAV: &str = "Navigation & Go (g)";
const GROUP_YANK: &str = "Preview & Yank (y)";
const GROUP_MAIL: &str = "Mail Triage & Reader";
const GROUP_WORKSPACE: &str = "Calendar, Tasks & Workspace";

macro_rules! desc {
    ($id:ident, $keys:expr, $label:literal, $group:expr, $scopes:expr, $priority:expr) => {
        ActionDescriptor {
            id: OutlookActionId::$id,
            keys: $keys,
            leader: None,
            chord: None,
            label: $label,
            group: $group,
            scopes: $scopes,
            priority: $priority,
            hint_label: None,
        }
    };
    ($id:ident, $keys:expr, $label:literal, $group:expr, $scopes:expr, $priority:expr, hint $hint:literal) => {
        ActionDescriptor {
            id: OutlookActionId::$id,
            keys: $keys,
            leader: None,
            chord: None,
            label: $label,
            group: $group,
            scopes: $scopes,
            priority: $priority,
            hint_label: Some($hint),
        }
    };
    ($id:ident, $keys:expr, $label:literal, $group:expr, $scopes:expr, $priority:expr, chord $leader:literal => $chord:literal) => {
        ActionDescriptor {
            id: OutlookActionId::$id,
            keys: $keys,
            leader: Some($leader),
            chord: Some($chord),
            label: $label,
            group: $group,
            scopes: $scopes,
            priority: $priority,
            hint_label: None,
        }
    };
}

/// Static descriptor table backing [`super::OUTLOOK_ACTIONS`].
pub const OUTLOOK_ACTION_DESCRIPTORS: &[ActionDescriptor<OutlookActionId, OutlookActionScope>] = &[
    // --- Navigation & Go Leader (`g`) ---
    desc!(
        OpenCommandPalette,
        &["Ctrl+K"],
        "Omni-Switcher (>cmd #folder @contact /search)",
        GROUP_NAV,
        &[],
        1,
        hint "Jump"
    ),
    desc!(
        GoFolders,
        &["g", "f"],
        "Go to Folders",
        GROUP_NAV,
        BROWSE_SCOPES,
        20,
        chord 'g' => 'f'
    ),
    desc!(
        GoMailList,
        &["g", "l"],
        "Go to Mail List",
        GROUP_NAV,
        BROWSE_SCOPES,
        21,
        chord 'g' => 'l'
    ),
    desc!(
        GoReader,
        &["g", "r"],
        "Go to Reader",
        GROUP_NAV,
        BROWSE_SCOPES,
        22,
        chord 'g' => 'r'
    ),
    desc!(
        GoCalendar,
        &["g", "c"],
        "Go to Calendar",
        GROUP_NAV,
        BROWSE_SCOPES,
        23,
        chord 'g' => 'c'
    ),
    desc!(
        GoTasks,
        &["g", "t"],
        "Go to Tasks",
        GROUP_NAV,
        BROWSE_SCOPES,
        24,
        chord 'g' => 't'
    ),
    desc!(
        GoTop,
        &["g", "g"],
        "Jump to top",
        GROUP_NAV,
        BROWSE_SCOPES,
        25,
        chord 'g' => 'g'
    ),
    desc!(
        GoBottom,
        &["G"],
        "Jump to bottom",
        GROUP_NAV,
        BROWSE_SCOPES,
        26
    ),
    desc!(
        SelectMailTab,
        &["1 / Alt+1"],
        "Switch to Mail Tab",
        GROUP_NAV,
        BROWSE_SCOPES,
        5,
        hint "Mail"
    ),
    desc!(
        SelectCalendarTab,
        &["2 / Alt+2"],
        "Switch to Calendar Tab",
        GROUP_NAV,
        BROWSE_SCOPES,
        6,
        hint "Cal"
    ),
    desc!(
        SelectTasksTab,
        &["3 / Alt+3"],
        "Switch to Tasks Tab",
        GROUP_NAV,
        BROWSE_SCOPES,
        7,
        hint "Tasks"
    ),
    desc!(
        OpenSearch,
        &["/ / Ctrl+F"],
        "Search Mail",
        GROUP_NAV,
        BROWSE_SCOPES,
        8,
        hint "Search"
    ),
    desc!(
        NextFocus,
        &["Tab"],
        "Cycle pane focus (Folders / List / Reader)",
        GROUP_NAV,
        BROWSE_SCOPES,
        30
    ),
    // --- Preview & Yank Leader (`y`) ---
    desc!(
        YankMessageBody,
        &["y", "m"],
        "Copy message body",
        GROUP_YANK,
        BROWSE_SCOPES,
        31,
        chord 'y' => 'm'
    ),
    desc!(
        YankMessageQuick,
        &["y", "y"],
        "Copy message body (quick)",
        GROUP_YANK,
        BROWSE_SCOPES,
        32,
        chord 'y' => 'y'
    ),
    desc!(
        YankWebLink,
        &["y", "l"],
        "Copy web / meeting link",
        GROUP_YANK,
        BROWSE_SCOPES,
        33,
        chord 'y' => 'l'
    ),
    desc!(
        YankMessageId,
        &["y", "i"],
        "Copy message / item ID",
        GROUP_YANK,
        BROWSE_SCOPES,
        34,
        chord 'y' => 'i'
    ),
    desc!(
        YankSubject,
        &["y", "s"],
        "Copy subject / title",
        GROUP_YANK,
        BROWSE_SCOPES,
        35,
        chord 'y' => 's'
    ),
    desc!(
        PreviewScrollDown,
        &["J"],
        "Scroll preview down 3 lines",
        GROUP_YANK,
        LIST_PANE_SCOPES,
        9,
        hint "Preview ↓"
    ),
    desc!(
        PreviewScrollUp,
        &["K"],
        "Scroll preview up 3 lines",
        GROUP_YANK,
        LIST_PANE_SCOPES,
        10,
        hint "Preview ↑"
    ),
    desc!(
        PreviewScrollHalfPageDown,
        &["Ctrl+D"],
        "Scroll preview half-page down",
        GROUP_YANK,
        LIST_PANE_SCOPES,
        36
    ),
    desc!(
        PreviewScrollHalfPageUp,
        &["Ctrl+U"],
        "Scroll preview half-page up",
        GROUP_YANK,
        LIST_PANE_SCOPES,
        37
    ),
    // --- Mail Triage & Reader ---
    desc!(
        OpenMailCompose,
        &["c"],
        "Compose New Email",
        GROUP_MAIL,
        BROWSE_SCOPES,
        3,
        hint "New"
    ),
    desc!(
        StartNewMailCompose,
        &["C"],
        "Start Separate New Email Draft",
        GROUP_MAIL,
        BROWSE_SCOPES,
        40
    ),
    desc!(
        MailReply,
        &["r"],
        "Reply to Email",
        GROUP_MAIL,
        CONTENT_SCOPES,
        4,
        hint "Reply"
    ),
    desc!(
        MailReplyAll,
        &["R"],
        "Reply All",
        GROUP_MAIL,
        CONTENT_SCOPES,
        41
    ),
    desc!(
        MailForward,
        &["f"],
        "Forward Email",
        GROUP_MAIL,
        CONTENT_SCOPES,
        42
    ),
    desc!(
        MailArchive,
        &["e"],
        "Archive Email",
        GROUP_MAIL,
        CONTENT_SCOPES,
        43
    ),
    desc!(
        DeleteItem,
        &["Del / #"],
        "Delete item (Shift+Y for permanent delete)",
        GROUP_MAIL,
        CONTENT_SCOPES,
        44
    ),
    desc!(
        MailToggleRead,
        &["u"],
        "Toggle Read / Unread",
        GROUP_MAIL,
        CONTENT_SCOPES,
        45
    ),
    desc!(
        MailToggleFlag,
        &["s"],
        "Toggle Flag / Star",
        GROUP_MAIL,
        CONTENT_SCOPES,
        46
    ),
    desc!(
        OpenFolderPicker,
        &["m"],
        "Move Email to Folder",
        GROUP_MAIL,
        CONTENT_SCOPES,
        47
    ),
    desc!(
        ToggleGroupThreads,
        &["t"],
        "Toggle Thread Grouping",
        GROUP_MAIL,
        CONTENT_SCOPES,
        48
    ),
    desc!(
        ToggleThreadMessages,
        &["E"],
        "Expand / Collapse Older Thread Messages",
        GROUP_MAIL,
        READER_ONLY,
        49
    ),
    desc!(
        ToggleFocusedOnly,
        &["F"],
        "Toggle Focused / All Mail",
        GROUP_MAIL,
        CONTENT_SCOPES,
        50
    ),
    desc!(
        ToggleUnreadFilter,
        &["U"],
        "Toggle Unread Filter",
        GROUP_MAIL,
        CONTENT_SCOPES,
        51
    ),
    desc!(
        ToggleQuotedHistory,
        &["q"],
        "Toggle Quoted Reply History",
        GROUP_MAIL,
        READER_ONLY,
        52
    ),
    desc!(
        DownloadLatestAttachment,
        &["d"],
        "Download Latest Attachment",
        GROUP_MAIL,
        CONTENT_SCOPES,
        53
    ),
    desc!(
        OpenAttachments,
        &["A"],
        "View Attachments",
        GROUP_MAIL,
        CONTENT_SCOPES,
        54
    ),
    desc!(
        OpenImagePreview,
        &["v / Alt+v"],
        "Preview Image Attachment",
        GROUP_MAIL,
        BROWSE_SCOPES,
        55
    ),
    desc!(
        OpenHtmlPreview,
        &["H"],
        "Open Interactive HTML Preview",
        GROUP_MAIL,
        CONTENT_SCOPES,
        56
    ),
    desc!(
        OpenLinkExtractor,
        &["L"],
        "Extract Links from Item",
        GROUP_MAIL,
        CONTENT_SCOPES,
        57
    ),
    desc!(
        ToggleShowLinkUrls,
        &["h"],
        "Toggle Inline Link URLs (href)",
        GROUP_MAIL,
        CONTENT_SCOPES,
        58
    ),
    desc!(
        OpenActiveLink,
        &["o"],
        "Open Active Meeting / Web Link",
        GROUP_MAIL,
        CONTENT_SCOPES,
        59
    ),
    desc!(LoadOlderMail, &[], "Load Older Mail", GROUP_MAIL, &[], 60),
    desc!(
        OpenFilePicker,
        &["Ctrl+F"],
        "Attach File (File Picker)",
        GROUP_MAIL,
        &[],
        61
    ),
    // --- Calendar, Tasks & Workspace ---
    desc!(
        ToggleZoom,
        &["z"],
        "Toggle Pane Zoom",
        GROUP_WORKSPACE,
        BROWSE_SCOPES,
        2,
        hint "Zoom"
    ),
    desc!(
        OpenEventForm,
        &["n"],
        "New Calendar Event",
        GROUP_WORKSPACE,
        BROWSE_SCOPES,
        62
    ),
    desc!(
        OpenNewTodoTask,
        &[],
        "New To Do Task",
        GROUP_WORKSPACE,
        &[],
        63
    ),
    desc!(
        CalendarRsvpAccept,
        &["a"],
        "RSVP Accept Meeting",
        GROUP_WORKSPACE,
        CONTENT_SCOPES,
        64
    ),
    desc!(
        CalendarRsvpTentative,
        &["M"],
        "RSVP Tentative Meeting",
        GROUP_WORKSPACE,
        CONTENT_SCOPES,
        65
    ),
    desc!(
        CalendarRsvpDecline,
        &["x"],
        "RSVP Decline Meeting",
        GROUP_WORKSPACE,
        CONTENT_SCOPES,
        66
    ),
    desc!(
        ToggleNavRail,
        &["Ctrl+B"],
        "Toggle Left Sidebar",
        GROUP_WORKSPACE,
        &[],
        67
    ),
    desc!(
        ToggleDensity,
        &["Ctrl+D"],
        "Toggle Message Density (Cozy / Compact)",
        GROUP_WORKSPACE,
        READER_ONLY,
        68
    ),
    desc!(
        OpenThemePicker,
        &["Ctrl+T"],
        "Theme: Switch Theme",
        GROUP_WORKSPACE,
        &[],
        69
    ),
    desc!(
        CycleTheme,
        &[],
        "Cycle Color Theme",
        GROUP_WORKSPACE,
        &[],
        70
    ),
    desc!(
        RefreshAll,
        &["Ctrl+R / F5"],
        "Sync / Refresh All",
        GROUP_WORKSPACE,
        &[],
        71,
        hint "Sync"
    ),
    desc!(
        ToggleNotify,
        &[],
        "Toggle Notifications",
        GROUP_WORKSPACE,
        &[],
        72
    ),
    desc!(
        ToggleInlineImages,
        &[],
        "Toggle Inline Image Previews",
        GROUP_WORKSPACE,
        &[],
        73
    ),
    desc!(
        CycleTypography,
        &[],
        "Cycle desktop masthead typography (Off / Sans / Serif)",
        GROUP_WORKSPACE,
        &[],
        73
    ),
    desc!(
        CheckForUpdates,
        &[],
        "Check for Updates",
        GROUP_WORKSPACE,
        &[],
        74
    ),
    desc!(
        ApplySelfUpdate,
        &[],
        "Install Self-Update",
        GROUP_WORKSPACE,
        &[],
        75
    ),
    desc!(
        OpenSettings,
        &["Ctrl+,"],
        "Settings",
        GROUP_WORKSPACE,
        &[],
        11,
        hint "Settings"
    ),
    desc!(
        OpenHelp,
        &["?"],
        "Keyboard Shortcuts Help",
        GROUP_WORKSPACE,
        BROWSE_SCOPES,
        12,
        hint "Help"
    ),
    desc!(
        QuitConfirm,
        &["Ctrl+Q"],
        "Quit Outlook",
        GROUP_WORKSPACE,
        &[],
        13,
        hint "Quit"
    ),
];
