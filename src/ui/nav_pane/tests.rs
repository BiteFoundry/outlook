use std::collections::HashSet;

use tokio::sync::{mpsc, watch};
use unicode_width::UnicodeWidthStr;

use crate::{
    auth::AuthManager,
    config::AppConfig,
    graph::GraphClient,
    models::MailFolder,
    storage::Storage,
    sync::{FocusTarget, SyncController},
    ui::app::{AppState, Focus, UiState},
};

use super::{render::render_nav_row, rows::build_mail_nav_rows, *};

fn make_nav_app() -> (AppState, UiState) {
    let cfg = AppConfig::default();
    let auth = AuthManager::new(cfg.clone()).unwrap();
    let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (focus_tx, _) = watch::channel(FocusTarget::default());
    let (cmd_tx, _) = mpsc::unbounded_channel();
    let sync_ctrl = SyncController::from_channels(focus_tx, cmd_tx);
    let (ui_tx, _) = mpsc::unbounded_channel();
    let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let ui = UiState::from_config(&cfg);
    (app, ui)
}

fn folder(id: &str, name: &str, wk: Option<&str>, parent: Option<&str>, unread: i32) -> MailFolder {
    MailFolder {
        id: id.into(),
        display_name: name.into(),
        well_known_name: wk.map(str::to_string),
        parent_folder_id: parent.map(str::to_string),
        child_folder_count: 0,
        unread_item_count: unread,
        total_item_count: unread + 5,
    }
}

#[test]
fn inbox_subfolders_render_indented_without_duplicating_and_korean_sent_maps() {
    let (mut app, ui) = make_nav_app();
    app.mail_folders = vec![
        folder("f-inbox", "받은 편지함", None, Some("msgfolderroot"), 4),
        folder("f-proj", "Projects", None, Some("f-inbox"), 2),
        folder("f-2026", "2026", None, Some("f-proj"), 1),
        folder("f-sent", "보낸 편지함", None, Some("msgfolderroot"), 0),
        folder("f-drafts", "임시 보관함", None, Some("msgfolderroot"), 0),
        folder("f-arch", "보관함", None, Some("msgfolderroot"), 0),
        folder("f-trash", "지운 편지함", None, Some("msgfolderroot"), 0),
        folder("f-custom", "Clients", None, Some("msgfolderroot"), 3),
        folder("f-custom-child", "Acme", None, Some("f-custom"), 1),
    ];

    let rows = build_mail_nav_rows(&app, &HashSet::new());

    // Find Inbox and verify Projects (depth 1) & 2026 (depth 2) are immediately beneath it.
    let inbox_pos = rows
        .iter()
        .position(|r| matches!(r, NavRow::MailFolder { folder_id, .. } if folder_id == "f-inbox"))
        .expect("Inbox row missing");
    assert_eq!(
        rows[inbox_pos],
        NavRow::MailFolder {
            folder_id: "f-inbox".into(),
            display_name: "Inbox".into(),
            unread: 4,
            is_virtual: false,
            depth: 0,
            has_children: true,
            expanded: true,
        }
    );
    assert_eq!(
        rows[inbox_pos + 1],
        NavRow::MailFolder {
            folder_id: "f-proj".into(),
            display_name: "Projects".into(),
            unread: 2,
            is_virtual: false,
            depth: 1,
            has_children: true,
            expanded: true,
        }
    );
    assert_eq!(
        rows[inbox_pos + 2],
        NavRow::MailFolder {
            folder_id: "f-2026".into(),
            display_name: "2026".into(),
            unread: 1,
            is_virtual: false,
            depth: 2,
            has_children: false,
            expanded: false,
        }
    );

    // Korean "보낸 편지함" maps to Sent in FAVORITES and does not duplicate under FOLDERS.
    assert!(rows.iter().any(|r| matches!(
        r,
        NavRow::MailFolder { folder_id, display_name, depth: 0, .. }
        if folder_id == "f-sent" && display_name == "Sent"
    )));

    let folders_header_pos = rows
        .iter()
        .position(|r| matches!(r, NavRow::SectionHeader { label: "FOLDERS" }))
        .expect("FOLDERS section missing");
    let under_folders: Vec<&NavRow> = rows[folders_header_pos + 1..].iter().collect();
    assert_eq!(under_folders.len(), 2);
    assert!(matches!(
        under_folders[0],
        NavRow::MailFolder { folder_id, depth: 0, .. } if folder_id == "f-custom"
    ));
    assert!(matches!(
        under_folders[1],
        NavRow::MailFolder { folder_id, depth: 1, .. } if folder_id == "f-custom-child"
    ));

    // Verify indented rendering with right-aligned unread count.
    let line = render_nav_row(&rows[inbox_pos + 1], 24, false, false, &ui);
    let rendered: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(rendered.starts_with("   ▾ Projects"));
    assert!(rendered.ends_with(" 2"));
    assert_eq!(UnicodeWidthStr::width(rendered.as_str()), 24);

    // Verify hierarchical display paths helper.
    let paths = folder_display_paths(&app.mail_folders);
    assert_eq!(
        paths.get("f-2026").map(String::as_str),
        Some("받은 편지함 / Projects / 2026")
    );
}

fn row_of<'a>(rows: &'a [NavRow], id: &str) -> Vec<(usize, &'a NavRow)> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, NavRow::MailFolder { folder_id, .. } if folder_id == id))
        .collect()
}

fn depth_of(row: &NavRow) -> u8 {
    match row {
        NavRow::MailFolder { depth, .. } => *depth,
        other => panic!("not a folder row: {other:?}"),
    }
}

fn rendered_text(row: &NavRow, ui: &UiState) -> String {
    render_nav_row(row, 24, false, false, ui)
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect()
}

fn well_known_tree() -> Vec<MailFolder> {
    vec![
        folder("f-inbox", "Inbox", Some("inbox"), Some("root"), 3),
        folder("f-proj", "Projects", None, Some("f-inbox"), 1),
        folder("f-drafts", "Drafts", Some("drafts"), Some("root"), 0),
        folder("f-tmpl", "Templates", None, Some("f-drafts"), 0),
        folder("f-sent", "Sent Items", Some("sentitems"), Some("root"), 0),
        folder("f-rcpt", "Receipts", None, Some("f-sent"), 2),
        folder("f-rcpt-26", "2026", None, Some("f-rcpt"), 1),
        folder("f-arch", "Archive", Some("archive"), Some("root"), 0),
        folder("f-old", "Old Projects", None, Some("f-arch"), 0),
        folder(
            "f-trash",
            "Deleted Items",
            Some("deleteditems"),
            Some("root"),
            0,
        ),
        folder("f-recov", "Recovered", None, Some("f-trash"), 0),
        folder("f-clients", "Clients", None, Some("root"), 0),
        folder("f-acme", "Acme", None, Some("f-clients"), 0),
        folder("f-misc", "Misc", None, Some("root"), 0),
    ]
}

#[test]
fn well_known_and_favorite_subfolders_nest_under_their_parent_not_depth0_folders() {
    let (mut app, _ui) = make_nav_app();
    app.mail_folders = well_known_tree();
    // A custom favorite with a child, and an Inbox subfolder pinned as a favorite.
    app.config.favorite_folders = vec!["f-clients".into(), "f-proj".into()];

    let rows = build_mail_nav_rows(&app, &HashSet::new());

    for (parent, children) in [
        ("f-drafts", vec![("f-tmpl", 1)]),
        ("f-sent", vec![("f-rcpt", 1), ("f-rcpt-26", 2)]),
        ("f-arch", vec![("f-old", 1)]),
        ("f-trash", vec![("f-recov", 1)]),
        ("f-clients", vec![("f-acme", 1)]),
    ] {
        let found = row_of(&rows, parent);
        assert_eq!(found.len(), 1, "{parent} listed once");
        let (pos, parent_row) = found[0];
        assert_eq!(depth_of(parent_row), 0);
        assert!(matches!(
            parent_row,
            NavRow::MailFolder {
                has_children: true,
                expanded: true,
                ..
            }
        ));
        for (offset, (child, depth)) in children.into_iter().enumerate() {
            let child_rows = row_of(&rows, child);
            assert_eq!(child_rows.len(), 1, "{child} listed exactly once");
            assert_eq!(
                child_rows[0].0,
                pos + 1 + offset,
                "{child} sits right under {parent}"
            );
            assert_eq!(
                depth_of(child_rows[0].1),
                depth,
                "{child} keeps its tree depth"
            );
        }
    }

    // FOLDERS only holds the genuinely custom root; nothing floats there at depth 0.
    let folders_pos = rows
        .iter()
        .position(|r| matches!(r, NavRow::SectionHeader { label: "FOLDERS" }))
        .expect("FOLDERS section");
    let under_folders: Vec<&str> = rows[folders_pos + 1..]
        .iter()
        .filter_map(|r| match r {
            NavRow::MailFolder { folder_id, .. } => Some(folder_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(under_folders, ["f-misc"]);

    // The Inbox subfolder favorite is not swallowed by the Inbox subtree: it is nested under
    // Inbox and also listed as a FAVORITES shortcut.
    let proj = row_of(&rows[..folders_pos], "f-proj");
    assert_eq!(proj.len(), 2);
    assert_eq!(depth_of(proj[0].1), 1, "nested under Inbox");
    assert_eq!(depth_of(proj[1].1), 0, "favorite shortcut row");
}

#[test]
fn folder_chevrons_only_on_parents_and_left_right_space_collapse_expand() {
    use crate::ui::action::dispatch;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui) = make_nav_app();
    app.mail_folders = well_known_tree();
    ui.active_nav_tab = TAB_MAIL;
    ui.set_focus(Focus::Nav);

    let press = |app: &mut AppState, ui: &mut UiState, code: KeyCode| {
        let action = ui
            .keymap
            .resolve_for_tab(
                Focus::Nav,
                TAB_MAIL,
                KeyEvent::new(code, KeyModifiers::NONE),
            )
            .expect("bound in the folder pane");
        dispatch(action, app, ui);
    };
    let select = |app: &AppState, ui: &mut UiState, id: &str| {
        let rows = build_nav_rows_cached(app, ui);
        ui.nav_selected = row_of(&rows, id)[0].0;
    };
    let sent_row = |app: &AppState, ui: &UiState| {
        let rows = build_nav_rows_cached(app, ui);
        row_of(&rows, "f-sent")[0].1.clone()
    };
    let receipts_visible =
        |app: &AppState, ui: &UiState| !row_of(&build_nav_rows(app, ui), "f-rcpt").is_empty();

    // Leaves never get a chevron; parents show an open one.
    let rows = build_nav_rows(&app, &ui);
    for leaf in ["f-tmpl", "f-rcpt-26", "f-misc", "f-acme"] {
        let text = rendered_text(row_of(&rows, leaf)[0].1, &ui);
        assert!(
            !text.contains('▸') && !text.contains('▾'),
            "leaf {leaf}: {text:?}"
        );
    }
    assert!(rendered_text(row_of(&rows, "f-misc")[0].1, &ui).starts_with(" • Misc"));
    assert!(rendered_text(row_of(&rows, "f-tmpl")[0].1, &ui).starts_with("   ↳ Templates"));
    assert!(rendered_text(&sent_row(&app, &ui), &ui).starts_with(" ▾ Sent"));

    // Left collapses the selected parent: its subtree disappears and does not float to FOLDERS.
    select(&app, &mut ui, "f-sent");
    press(&mut app, &mut ui, KeyCode::Left);
    assert!(ui.collapsed_folder_ids.contains("f-sent"));
    assert!(!receipts_visible(&app, &ui));
    assert!(row_of(&build_nav_rows(&app, &ui), "f-rcpt-26").is_empty());
    assert!(rendered_text(&sent_row(&app, &ui), &ui).starts_with(" ▸ Sent"));
    assert_eq!(ui.focus(), Focus::Nav);

    // Right expands a collapsed parent without leaving the folder pane...
    press(&mut app, &mut ui, KeyCode::Right);
    assert!(receipts_visible(&app, &ui));
    assert!(rendered_text(&sent_row(&app, &ui), &ui).starts_with(" ▾ Sent"));
    assert_eq!(ui.focus(), Focus::Nav);

    // ...and Space toggles it both ways.
    press(&mut app, &mut ui, KeyCode::Char(' '));
    assert!(!receipts_visible(&app, &ui));
    press(&mut app, &mut ui, KeyCode::Char(' '));
    assert!(receipts_visible(&app, &ui));

    // Left on a leaf jumps to its parent; Left again collapses that parent, then climbs to Sent.
    select(&app, &mut ui, "f-rcpt-26");
    press(&mut app, &mut ui, KeyCode::Char('h'));
    assert_eq!(
        ui.nav_selected,
        row_of(&build_nav_rows(&app, &ui), "f-rcpt")[0].0
    );
    press(&mut app, &mut ui, KeyCode::Char('h'));
    assert!(ui.collapsed_folder_ids.contains("f-rcpt"));
    let rows = build_nav_rows(&app, &ui);
    assert!(row_of(&rows, "f-rcpt-26").is_empty());
    assert!(rendered_text(row_of(&rows, "f-rcpt")[0].1, &ui).starts_with("   ▸ Receipts"));
    press(&mut app, &mut ui, KeyCode::Char('h'));
    assert_eq!(
        ui.nav_selected,
        row_of(&build_nav_rows(&app, &ui), "f-sent")[0].0
    );

    // Space on a leaf changes nothing; Right on a leaf (or expanded parent) opens it in the list.
    select(&app, &mut ui, "f-misc");
    let before = ui.collapsed_folder_ids.clone();
    press(&mut app, &mut ui, KeyCode::Char(' '));
    assert_eq!(ui.collapsed_folder_ids, before);
    press(&mut app, &mut ui, KeyCode::Char('l'));
    assert_eq!(ui.focus(), Focus::List);
    assert_eq!(app.active_folder_id, "f-misc");
}
