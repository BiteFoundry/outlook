//! Application domain state (`AppState`) and constructor/generation helpers.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{atomic::AtomicU64, Arc};

use tokio::sync::mpsc;

use crate::auth::AuthManager;
use crate::config::{drafts_path_for, AppConfig, DraftStore};
use crate::graph::GraphClient;
use crate::img_preview::RenderedTerminalImage;
use crate::models::{
    CalendarEvent, ContactItem, MailFolder, MailMessage, MailSearchHit, TodoList, TodoTask,
    UserProfile,
};
use crate::storage::Storage;
use crate::sync::{ActiveView, SyncController};

use super::types::{MailNavRowsCache, PendingDraftWrite, VisibleMailRowsCache};
use super::ui_msg::UiMsg;

/// `((mail_folders_gen, flags_gen), (smart_unread, smart_flagged))`.
type SmartCounts = ((u64, u64), (i32, i32));

pub struct AppState {
    pub config: AppConfig,
    pub auth: AuthManager,
    pub graph: GraphClient,
    pub storage: Storage,
    pub sync_ctrl: SyncController,
    pub my_profile: Option<UserProfile>,
    pub my_email: String,
    pub my_display_name: String,
    pub active_view: ActiveView,
    pub mail_folders: Vec<MailFolder>,
    pub active_folder_id: String,
    pub mail_messages: Vec<MailMessage>,
    pub mail_detail_cache: HashMap<String, MailMessage>,
    pub(in crate::ui::app) mail_detail_missing: HashSet<String>,
    pub active_mail_id: Option<String>,
    /// Monotonic epoch bumped whenever `active_mail_id` changes via `set_active_mail_id`.
    pub active_mail_epoch: u64,
    pub expanded_thread_ids: HashSet<String>,
    pub expanded_quoted_ids: HashSet<String>,
    /// Monotonic generation counter bumped whenever mail list/detail/thread/quote state changes.
    pub mail_data_gen: u64,
    /// Monotonic generation counter bumped whenever mail folders or favorite folders change.
    pub mail_folders_gen: u64,
    /// Monotonic generation counter bumped whenever cached read/flag state or mailbox membership changes.
    pub flags_gen: u64,
    pub(crate) smart_counts_cache: Cell<Option<SmartCounts>>,
    pub(crate) visible_mail_rows_cache: RefCell<Option<VisibleMailRowsCache>>,
    pub(crate) mail_nav_rows_cache: RefCell<Option<MailNavRowsCache>>,
    pub calendar_events: Vec<CalendarEvent>,
    pub active_event_id: Option<String>,
    pub contacts: Vec<ContactItem>,
    pub todo_lists: Vec<TodoList>,
    pub active_todo_list_id: Option<String>,
    pub todo_tasks: Vec<TodoTask>,
    pub active_todo_task_id: Option<String>,
    pub draft_store: DraftStore,
    pub(in crate::ui::app) draft_store_path: PathBuf,
    pub(in crate::ui::app) draft_writes: HashMap<String, PendingDraftWrite>,
    pub download_dir: PathBuf,
    pub loading_mail: bool,
    pub loading_older_mail: bool,
    pub mail_oldest_reached: bool,
    pub mail_history_seq: u64,
    pub(in crate::ui::app) mail_history_boundary: Option<(String, String)>,
    pub syncing: bool,
    pub sync_summary: String,
    pub daemon_attached: bool,
    pub daemon_pid: Option<u32>,
    pub searching: bool,
    pub search_query: String,
    pub search_results: Vec<MailSearchHit>,
    pub search_generation: u64,
    pub search_gen_atomic: Arc<AtomicU64>,
    pub search_remote_inflight: bool,
    pub search_remote_done: bool,
    pub search_error: Option<String>,
    pub pinned_mail: Option<MailMessage>,
    pub scope_warned: bool,
    pub image_cache: HashMap<String, RenderedTerminalImage>,
    pub image_cache_order: VecDeque<String>,
    pub image_cache_bytes: usize,
    pub image_cache_gen: u64,
    pub image_pending: HashSet<String>,
    pub image_errors: HashMap<String, String>,
    pub image_errors_order: VecDeque<String>,
    pub image_raw_cache: HashMap<String, Arc<[u8]>>,
    pub image_raw_order: VecDeque<String>,
    pub image_raw_bytes: usize,
    /// Desktop-font masthead renders, kept apart so they never evict inline images.
    pub(crate) typo_cache: bitefoundry_media::DecodedImageCache,
    pub html_server: bitefoundry_html::NativeHtmlServer,
    pub ui_tx: mpsc::UnboundedSender<UiMsg>,
}

impl AppState {
    pub fn new(
        config: AppConfig,
        auth: AuthManager,
        graph: GraphClient,
        storage: Storage,
        sync_ctrl: SyncController,
        ui_tx: mpsc::UnboundedSender<UiMsg>,
    ) -> Self {
        let download_dir = config.resolved_download_dir();
        // Drafts are per account. The one-time move of the legacy shared file happens in `tui::run`,
        // not here, so constructing an `AppState` never renames files.
        let draft_store_path = drafts_path_for(graph.my_user_id());
        let mut draft_store = DraftStore::load_from(&draft_store_path).unwrap_or_default();
        for entry in draft_store.mail.values_mut() {
            if entry.compose_id.is_empty() {
                entry.compose_id = crate::new_uuid_v4();
            }
        }
        Self {
            config,
            auth,
            graph,
            storage,
            sync_ctrl,
            my_profile: None,
            my_email: String::new(),
            my_display_name: String::new(),
            active_view: ActiveView::Mail,
            mail_folders: Vec::new(),
            active_folder_id: "inbox".to_string(),
            mail_messages: Vec::new(),
            mail_detail_cache: HashMap::new(),
            mail_detail_missing: HashSet::new(),
            active_mail_id: None,
            active_mail_epoch: 0,
            expanded_thread_ids: HashSet::new(),
            expanded_quoted_ids: HashSet::new(),
            mail_data_gen: 0,
            mail_folders_gen: 0,
            flags_gen: 0,
            smart_counts_cache: Cell::new(None),
            visible_mail_rows_cache: RefCell::new(None),
            mail_nav_rows_cache: RefCell::new(None),
            calendar_events: Vec::new(),
            active_event_id: None,
            contacts: Vec::new(),
            todo_lists: Vec::new(),
            active_todo_list_id: None,
            todo_tasks: Vec::new(),
            active_todo_task_id: None,
            draft_store,
            draft_store_path,
            draft_writes: HashMap::new(),
            download_dir,
            loading_mail: false,
            loading_older_mail: false,
            mail_oldest_reached: false,
            mail_history_seq: 0,
            mail_history_boundary: None,
            syncing: false,
            sync_summary: "Synced".to_string(),
            daemon_attached: false,
            daemon_pid: None,
            searching: false,
            search_query: String::new(),
            search_results: Vec::new(),
            search_generation: 0,
            search_gen_atomic: Arc::new(AtomicU64::new(0)),
            search_remote_inflight: false,
            search_remote_done: false,
            search_error: None,
            pinned_mail: None,
            scope_warned: false,
            image_cache: HashMap::new(),
            image_cache_order: VecDeque::new(),
            image_cache_bytes: 0,
            image_cache_gen: 0,
            image_pending: HashSet::new(),
            image_errors: HashMap::new(),
            image_errors_order: VecDeque::new(),
            image_raw_cache: HashMap::new(),
            image_raw_order: VecDeque::new(),
            image_raw_bytes: 0,
            typo_cache: bitefoundry_media::DecodedImageCache::with_limits(1024 * 1024, 32),
            html_server: bitefoundry_html::NativeHtmlServer::new(),
            ui_tx,
        }
    }

    #[inline]
    pub fn set_active_mail_id(&mut self, id: Option<String>) {
        if self.active_mail_id != id {
            self.active_mail_id = id;
            self.active_mail_epoch = self.active_mail_epoch.wrapping_add(1);
        }
    }

    #[inline]
    pub fn bump_mail_gen(&mut self) {
        self.mail_data_gen = self.mail_data_gen.wrapping_add(1);
    }

    #[inline]
    pub fn bump_folders_gen(&mut self) {
        self.mail_folders_gen = self.mail_folders_gen.wrapping_add(1);
    }

    #[inline]
    pub fn bump_flags_gen(&mut self) {
        self.flags_gen = self.flags_gen.wrapping_add(1);
    }
}
