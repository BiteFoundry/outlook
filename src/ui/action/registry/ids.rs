//! Canonical scope and action IDs for [`super::OUTLOOK_ACTIONS`].

use super::super::Action;
use crate::models::EventRsvpAction;
use crate::ui::app::Focus;
use crate::ui::overlays::OverlayKind;

/// Logical UI scope for filtering [`super::OUTLOOK_ACTIONS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlookActionScope {
    Nav,
    List,
    Reader,
}

impl OutlookActionScope {
    #[must_use]
    pub const fn from_focus(focus: Focus) -> Self {
        match focus {
            Focus::Nav => Self::Nav,
            Focus::List | Focus::Overlay => Self::List,
            Focus::Reader => Self::Reader,
        }
    }
}

/// Canonical identifier for every action declared in [`super::OUTLOOK_ACTIONS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlookActionId {
    // Leader `g` (Go)
    GoFolders,
    GoMailList,
    GoReader,
    GoCalendar,
    GoTasks,
    GoTop,
    GoBottom,

    // Leader `y` (Yank)
    YankMessageBody,
    YankMessageQuick,
    YankWebLink,
    YankMessageId,
    YankSubject,

    // Navigation, Tabs & Preview Scroll
    OpenCommandPalette,
    OpenSearch,
    SelectMailTab,
    SelectCalendarTab,
    SelectTasksTab,
    NextFocus,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewScrollHalfPageDown,
    PreviewScrollHalfPageUp,
    RefreshAll,

    // Mail Triage & Reader
    OpenMailCompose,
    StartNewMailCompose,
    MailReply,
    MailReplyAll,
    MailForward,
    MailArchive,
    DeleteItem,
    MailToggleRead,
    MailToggleFlag,
    OpenFolderPicker,
    ToggleGroupThreads,
    ToggleThreadMessages,
    ToggleFocusedOnly,
    ToggleUnreadFilter,
    ToggleQuotedHistory,
    DownloadLatestAttachment,
    OpenAttachments,
    OpenImagePreview,
    OpenHtmlPreview,
    OpenLinkExtractor,
    ToggleShowLinkUrls,
    OpenActiveLink,
    LoadOlderMail,
    OpenFilePicker,

    // Calendar & Tasks
    OpenEventForm,
    OpenNewTodoTask,
    CalendarRsvpAccept,
    CalendarRsvpTentative,
    CalendarRsvpDecline,

    // View & Workspace
    ToggleZoom,
    ToggleNavRail,
    ToggleDensity,
    OpenThemePicker,
    CycleTheme,
    ToggleNotify,
    ToggleInlineImages,
    CycleTypography,
    CheckForUpdates,
    ApplySelfUpdate,
    OpenSettings,
    OpenHelp,
    QuitConfirm,
}

impl OutlookActionId {
    /// Converts a registry identifier into a dispatchable [`Action`].
    #[must_use]
    pub fn to_action(self) -> Action {
        match self {
            Self::GoFolders => Action::GoFolders,
            Self::GoMailList => Action::GoMailList,
            Self::GoReader => Action::GoReader,
            Self::GoCalendar => Action::GoCalendar,
            Self::GoTasks => Action::GoTasks,
            Self::GoTop => Action::ScrollTop,
            Self::GoBottom => Action::ScrollBottom,
            Self::YankMessageBody | Self::YankMessageQuick => Action::YankMessageBody,
            Self::YankWebLink => Action::YankWebLink,
            Self::YankMessageId => Action::YankMessageId,
            Self::YankSubject => Action::YankSubject,
            Self::OpenCommandPalette => Action::OpenOverlay(OverlayKind::CommandPalette),
            Self::OpenSearch => Action::OpenSearch,
            Self::SelectMailTab => Action::SelectNavTab(0),
            Self::SelectCalendarTab => Action::SelectNavTab(1),
            Self::SelectTasksTab => Action::SelectNavTab(2),
            Self::NextFocus => Action::NextFocus,
            Self::PreviewScrollDown => Action::PreviewScrollDown,
            Self::PreviewScrollUp => Action::PreviewScrollUp,
            Self::PreviewScrollHalfPageDown => Action::PreviewScrollHalfPageDown,
            Self::PreviewScrollHalfPageUp => Action::PreviewScrollHalfPageUp,
            Self::RefreshAll => Action::RefreshAll,
            Self::OpenMailCompose => Action::OpenMailCompose,
            Self::StartNewMailCompose => Action::StartNewMailCompose,
            Self::MailReply => Action::MailReply { reply_all: false },
            Self::MailReplyAll => Action::MailReply { reply_all: true },
            Self::MailForward => Action::MailForward,
            Self::MailArchive => Action::MailArchive,
            Self::DeleteItem => Action::DeleteItem,
            Self::MailToggleRead => Action::MailToggleRead,
            Self::MailToggleFlag => Action::MailToggleFlag,
            Self::OpenFolderPicker => Action::OpenFolderPicker,
            Self::ToggleGroupThreads => Action::ToggleGroupThreads,
            Self::ToggleThreadMessages => Action::ToggleThreadMessages,
            Self::ToggleFocusedOnly => Action::ToggleFocusedOnly,
            Self::ToggleUnreadFilter => Action::ToggleUnreadFilter,
            Self::ToggleQuotedHistory => Action::ToggleQuotedHistory,
            Self::DownloadLatestAttachment => Action::DownloadLatestAttachment,
            Self::OpenAttachments => Action::OpenOverlay(OverlayKind::Attachments),
            Self::OpenImagePreview => Action::OpenImagePreview,
            Self::OpenHtmlPreview => Action::OpenHtmlPreview,
            Self::OpenLinkExtractor => Action::OpenLinkExtractor,
            Self::ToggleShowLinkUrls => Action::ToggleShowLinkUrls,
            Self::OpenActiveLink => Action::OpenActiveLink,
            Self::LoadOlderMail => Action::LoadOlderMail,
            Self::OpenFilePicker => Action::OpenFilePicker,
            Self::OpenEventForm => Action::OpenEventForm,
            Self::OpenNewTodoTask => Action::OpenNewTodoTask,
            Self::CalendarRsvpAccept => Action::CalendarRsvp(EventRsvpAction::Accept),
            Self::CalendarRsvpTentative => Action::CalendarRsvp(EventRsvpAction::TentativelyAccept),
            Self::CalendarRsvpDecline => Action::CalendarRsvp(EventRsvpAction::Decline),
            Self::ToggleZoom => Action::ToggleZoom,
            Self::ToggleNavRail => Action::ToggleNavRail,
            Self::ToggleDensity => Action::ToggleDensity,
            Self::OpenThemePicker => Action::OpenOverlay(OverlayKind::ThemePicker),
            Self::CycleTheme => Action::CycleTheme,
            Self::ToggleNotify => Action::ToggleNotify,
            Self::ToggleInlineImages => Action::ToggleInlineImages,
            Self::CycleTypography => Action::CycleTypography,
            Self::CheckForUpdates => Action::CheckForUpdates,
            Self::ApplySelfUpdate => Action::ApplySelfUpdate,
            Self::OpenSettings => Action::OpenOverlay(OverlayKind::Settings),
            Self::OpenHelp => Action::OpenOverlay(OverlayKind::Help),
            Self::QuitConfirm => Action::QuitConfirm,
        }
    }
}
