//! Navigation sidebar row construction and folder-tree caching.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::{
    models::{find_folder_by_wellknown, MailFolder},
    ui::{
        app::{AppState, CalendarRangeFilter, MailNavRowsCache, MailNavRowsKey, UiState},
        hitmap::ButtonId,
    },
};

use super::{
    NavRow, TAB_CALENDAR, TAB_MAIL, TAB_TASKS, VIRTUAL_FLAGGED_FOLDER, VIRTUAL_UNREAD_FOLDER,
};

fn hash_collapsed_set(collapsed: &HashSet<String>) -> u64 {
    let mut acc = 0u64;
    for s in collapsed {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut h);
        acc ^= h.finish();
    }
    acc
}

pub fn build_nav_rows_cached(app: &AppState, ui: &UiState) -> Arc<[NavRow]> {
    match ui.active_nav_tab {
        TAB_MAIL => {
            let key = MailNavRowsKey {
                mail_folders_gen: app.mail_folders_gen,
                mail_data_gen: app.mail_data_gen,
                flags_gen: app.flags_gen,
                folders_len: app.mail_folders.len(),
                folders_ptr: app.mail_folders.as_ptr() as usize,
                favs_len: app.config.favorite_folders.len(),
                favs_ptr: app.config.favorite_folders.as_ptr() as usize,
                nav_fold_gen: ui.nav_fold_gen,
                collapsed_len: ui.collapsed_folder_ids.len(),
                collapsed_xor_hash: hash_collapsed_set(&ui.collapsed_folder_ids),
            };
            if let Some(ref cached) = *app.mail_nav_rows_cache.borrow() {
                if cached.key == key {
                    return Arc::clone(&cached.rows);
                }
            }
            let built: Arc<[NavRow]> =
                Arc::from(build_mail_nav_rows(app, &ui.collapsed_folder_ids));
            *app.mail_nav_rows_cache.borrow_mut() = Some(MailNavRowsCache {
                key,
                rows: Arc::clone(&built),
            });
            built
        }
        TAB_CALENDAR => Arc::from(build_calendar_nav_rows()),
        TAB_TASKS => Arc::from(build_todo_nav_rows(app)),
        _ => Arc::from([]),
    }
}

pub fn build_nav_rows(app: &AppState, ui: &UiState) -> Vec<NavRow> {
    build_nav_rows_cached(app, ui).to_vec()
}

pub fn nav_row_count(app: &AppState, ui: &UiState) -> usize {
    build_nav_rows_cached(app, ui).len()
}

/// Parent -> children index of the cached folder list, plus the user's collapsed folders.
struct FolderTree<'a> {
    children: HashMap<&'a str, Vec<&'a MailFolder>>,
    collapsed: &'a HashSet<String>,
}

impl<'a> FolderTree<'a> {
    fn new(folders: &'a [MailFolder], collapsed: &'a HashSet<String>) -> Self {
        let mut children: HashMap<&str, Vec<&MailFolder>> = HashMap::new();
        for folder in folders {
            if let Some(pid) = folder.parent_folder_id.as_deref().map(str::trim) {
                if !pid.is_empty() && pid != folder.id {
                    children.entry(pid).or_default().push(folder);
                }
            }
        }
        for list in children.values_mut() {
            list.sort_by(|a, b| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
                    .then_with(|| a.display_name.cmp(&b.display_name))
            });
        }
        Self {
            children,
            collapsed,
        }
    }

    fn has_children(&self, folder: &MailFolder) -> bool {
        folder.child_folder_count > 0 || self.children.contains_key(folder.id.as_str())
    }

    /// Pushes `folder` (already claimed in `shown_ids` by the caller) and, unless it is collapsed,
    /// its subfolders nested beneath it.
    fn push_folder(
        &self,
        folder: &MailFolder,
        display_name: String,
        depth: u8,
        shown_ids: &mut HashSet<String>,
        rows: &mut Vec<NavRow>,
    ) {
        let has_children = self.has_children(folder);
        let expanded = has_children && !self.collapsed.contains(&folder.id);
        rows.push(NavRow::MailFolder {
            folder_id: folder.id.clone(),
            display_name,
            unread: folder.unread_item_count,
            is_virtual: false,
            depth,
            has_children,
            expanded,
        });
        self.append_descendants(
            &folder.id,
            depth.saturating_add(1),
            expanded,
            shown_ids,
            rows,
        );
    }

    /// Claims every descendant of `parent_id` in `shown_ids` (so none resurfaces as a depth-0 root
    /// under `FOLDERS`) and lists them when `visible`; a collapsed subtree is claimed but hidden.
    fn append_descendants(
        &self,
        parent_id: &str,
        depth: u8,
        visible: bool,
        shown_ids: &mut HashSet<String>,
        rows: &mut Vec<NavRow>,
    ) {
        let Some(children) = self.children.get(parent_id) else {
            return;
        };
        for child in children {
            if !shown_ids.insert(child.id.clone()) {
                continue;
            }
            if visible {
                self.push_folder(child, child.display_name.clone(), depth, shown_ids, rows);
            } else {
                self.append_descendants(&child.id, depth.saturating_add(1), false, shown_ids, rows);
            }
        }
    }
}

fn placeholder_folder_row(folder_id: &str, label: &str, unread: i32) -> NavRow {
    NavRow::MailFolder {
        folder_id: folder_id.to_string(),
        display_name: label.to_string(),
        unread,
        is_virtual: false,
        depth: 0,
        has_children: false,
        expanded: false,
    }
}

fn virtual_folder_row(folder_id: &str, label: &str, count: i32) -> NavRow {
    NavRow::MailFolder {
        folder_id: folder_id.to_string(),
        display_name: label.to_string(),
        unread: count,
        is_virtual: true,
        depth: 0,
        has_children: false,
        expanded: false,
    }
}

pub(super) fn build_mail_nav_rows(app: &AppState, collapsed: &HashSet<String>) -> Vec<NavRow> {
    let mut rows = Vec::new();
    let mut shown_ids: HashSet<String> = HashSet::new();
    let tree = FolderTree::new(&app.mail_folders, collapsed);

    rows.push(NavRow::SectionHeader { label: "FAVORITES" });

    // 1. Inbox + recursive subfolders
    let mut fixed_ids: HashSet<String> = HashSet::new();
    if let Some(inbox) =
        find_folder_by_wellknown(&app.mail_folders, "inbox", &["Inbox", "받은 편지함"])
    {
        shown_ids.insert(inbox.id.clone());
        fixed_ids.insert(inbox.id.clone());
        tree.push_folder(inbox, "Inbox".to_string(), 0, &mut shown_ids, &mut rows);
    } else {
        shown_ids.insert("inbox".to_string());
        rows.push(placeholder_folder_row(
            "inbox",
            "Inbox",
            app.unread_inbox_count(),
        ));
    }

    // 2. Virtual smart views (mailbox-wide counts from folders/SQLite, never just loaded slice)
    let (smart_unread, smart_flagged) = app.smart_counts();
    rows.push(virtual_folder_row(
        VIRTUAL_UNREAD_FOLDER,
        "Unread",
        smart_unread,
    ));
    rows.push(virtual_folder_row(
        VIRTUAL_FLAGGED_FOLDER,
        "Flagged",
        smart_flagged,
    ));

    // 3. Well-known folders + their subfolders nested beneath them
    let well_known_specs: [(&str, &str, &[&str]); 4] = [
        ("drafts", "Drafts", &["Drafts", "임시 보관함"]),
        ("sentitems", "Sent", &["Sent Items", "Sent", "보낸 편지함"]),
        ("archive", "Archive", &["Archive", "보관함"]),
        (
            "deleteditems",
            "Trash",
            &["Deleted Items", "Trash", "지운 편지함"],
        ),
    ];
    for (wk_id, label, aliases) in well_known_specs {
        if let Some(folder) = find_folder_by_wellknown(&app.mail_folders, wk_id, aliases) {
            shown_ids.insert(folder.id.clone());
            fixed_ids.insert(folder.id.clone());
            tree.push_folder(folder, label.to_string(), 0, &mut shown_ids, &mut rows);
        } else {
            shown_ids.insert(wk_id.to_string());
            rows.push(placeholder_folder_row(wk_id, label, 0));
        }
    }

    // 4. User favorite_folders from config. A favorite is a shortcut, so it is listed even when its
    // folder already sits in another displayed subtree (e.g. an Inbox subfolder); there it stays a
    // flat row instead of duplicating that subtree. Otherwise its subfolders nest beneath it.
    let mut favorite_ids: HashSet<&str> = HashSet::new();
    for fav_id in &app.config.favorite_folders {
        let Some(folder) = app.mail_folders.iter().find(|f| &f.id == fav_id) else {
            continue;
        };
        if fixed_ids.contains(&folder.id) || !favorite_ids.insert(folder.id.as_str()) {
            continue;
        }
        if shown_ids.insert(folder.id.clone()) {
            tree.push_folder(
                folder,
                folder.display_name.clone(),
                0,
                &mut shown_ids,
                &mut rows,
            );
        } else {
            rows.push(NavRow::MailFolder {
                folder_id: folder.id.clone(),
                display_name: folder.display_name.clone(),
                unread: folder.unread_item_count,
                is_virtual: false,
                depth: 0,
                has_children: false,
                expanded: false,
            });
        }
    }

    // 5. Custom folders (hierarchical tree)
    let unshown: Vec<&MailFolder> = app
        .mail_folders
        .iter()
        .filter(|f| !shown_ids.contains(&f.id))
        .collect();
    if !unshown.is_empty() {
        rows.push(NavRow::SectionHeader { label: "FOLDERS" });
        let unshown_ids: HashSet<&str> = unshown.iter().map(|f| f.id.as_str()).collect();
        let mut roots: Vec<&MailFolder> = unshown
            .iter()
            .copied()
            .filter(|f| {
                let Some(pid) = f.parent_folder_id.as_deref().map(str::trim) else {
                    return true;
                };
                pid.is_empty() || pid == f.id || !unshown_ids.contains(pid)
            })
            .collect();
        roots.sort_by(|a, b| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
                .then_with(|| a.display_name.cmp(&b.display_name))
        });
        for root in roots {
            if !shown_ids.insert(root.id.clone()) {
                continue;
            }
            tree.push_folder(
                root,
                root.display_name.clone(),
                0,
                &mut shown_ids,
                &mut rows,
            );
        }
        // Safety sweep for any disconnected cyclic folders
        let mut remaining: Vec<&MailFolder> = unshown
            .into_iter()
            .filter(|f| !shown_ids.contains(&f.id))
            .collect();
        remaining.sort_by(|a, b| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
        });
        for f in remaining {
            if shown_ids.insert(f.id.clone()) {
                tree.push_folder(f, f.display_name.clone(), 0, &mut shown_ids, &mut rows);
            }
        }
    }

    rows
}

fn build_calendar_nav_rows() -> Vec<NavRow> {
    vec![
        NavRow::SectionHeader {
            label: "QUICK RANGES",
        },
        NavRow::CalendarRange {
            label: "Today",
            range: CalendarRangeFilter::Today,
        },
        NavRow::CalendarRange {
            label: "Tomorrow",
            range: CalendarRangeFilter::Tomorrow,
        },
        NavRow::CalendarRange {
            label: "Next 7 Days",
            range: CalendarRangeFilter::Next7Days,
        },
        NavRow::CalendarRange {
            label: "This Month",
            range: CalendarRangeFilter::ThisMonth,
        },
        NavRow::CalendarRange {
            label: "All Upcoming",
            range: CalendarRangeFilter::AllUpcoming,
        },
    ]
}

fn build_todo_nav_rows(app: &AppState) -> Vec<NavRow> {
    let mut rows = vec![NavRow::SectionHeader {
        label: "TASK LISTS",
    }];
    let mut lists = app.todo_lists.clone();
    lists.sort_by(|a, b| {
        let rank = |l: &crate::models::TodoList| match l.wellknown_list_name.as_deref() {
            Some("defaultList") => 0,
            Some("flaggedEmails") => 1,
            _ => 2,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    for list in lists {
        rows.push(NavRow::TodoList {
            list_id: list.id,
            display_name: list.display_name,
            wellknown: list.wellknown_list_name,
        });
    }
    rows.push(NavRow::ActionButton {
        label: "+ New List (n)",
        action_id: ButtonId::NewTodoList,
    });
    rows
}
