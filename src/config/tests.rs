use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use bitefoundry_auth::write_atomic_0600;

use super::*;

pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct EnvVarGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvVarGuard {
    pub(crate) fn set(vars: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(vars.len());
        for &(key, val) in vars {
            saved.push((key, std::env::var(key).ok()));
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        Self { saved }
    }

    pub(crate) fn clear_auth_env() -> Self {
        Self::set(&[
            ("OUTLOOK_CONFIG_DIR", None),
            ("OUTLOOK_DATA_DIR", None),
            ("OUTLOOK_CLIENT_ID", None),
            ("OUTLOOK_TENANT_ID", None),
            ("OUTLOOK_CLIENT_SECRET", None),
            ("OUTLOOK_GRAPH_BASE_URL", None),
            ("OUTLOOK_AUTH_BASE_URL", None),
            ("OUTLOOK_GITHUB_REPO", None),
            ("OUTLOOK_TOKEN_FILE", None),
            ("OUTLOOK_TOKEN_REFRESH_CMD", None),
            ("OUTLOOK_TOKEN_REFRESH_MINS", None),
            ("OUTLOOK_SHARE_M365_AUTH", None),
            ("OUTLOOK_CLI_CACHE_SECS", None),
            ("OUTLOOK_AUTO_DAEMON", None),
            ("OUTLOOK_IMAGE_PROTOCOL", None),
            ("OUTLOOK_ACCESS_TOKEN", None),
            ("OUTLOOK_DISABLE_KEYRING", None),
            ("OUTLOOK_NO_BROWSER", None),
            ("OUTLOOK_TOKEN_ORIGIN", None),
            ("TEAMS_CONFIG_DIR", None),
            ("TEAMS_DATA_DIR", None),
            ("TEAMS_CLIENT_ID", None),
            ("TEAMS_TENANT_ID", None),
            ("TEAMS_IMAGE_PROTOCOL", None),
            ("TEAMS_TOKEN_FILE", None),
            ("TEAMS_NO_BROWSER", None),
            ("TEAMS_ACCESS_TOKEN", None),
            ("AZURE_CLIENT_ID", None),
            ("AZURE_TENANT_ID", None),
            ("AZURE_CLIENT_SECRET", None),
        ])
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        for (key, orig) in self.saved.drain(..) {
            match orig {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[test]
fn test_app_config_toml_parses_legacy_unknown_keys_and_outlook_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("legacy.toml");
    fs::write(
        &legacy_path,
        "notify = false\nactive_poll_ms = 7500\nbackground_all_personas = true\ncli_cache_ttl_secs = 45\ngroup_threads = false\nfocused_only = true\n",
    )
    .unwrap();

    let _lock = TEST_ENV_LOCK.blocking_lock();
    let _guard = EnvVarGuard::set(&[
        ("OUTLOOK_CLI_CACHE_SECS", None),
        ("OUTLOOK_SHARE_M365_AUTH", None),
    ]);

    let cfg = AppConfig::load_from(&legacy_path).unwrap();
    assert!(!cfg.notify);
    assert_eq!(cfg.active_poll_ms, 7500);
    assert_eq!(cfg.mail_poll_ms, 15_000);
    assert_eq!(cfg.calendar_poll_ms, 60_000);
    assert_eq!(cfg.cli_cache_ttl_secs, 45);
    assert!(!cfg.group_threads);
    assert!(cfg.focused_only);
    assert!(cfg.share_m365_auth);
    assert_eq!(cfg.theme_name, None);

    // `theme_name` is omitted from TOML when None and roundtrips cleanly when Some.
    let serialized_default = toml::to_string_pretty(&cfg).unwrap();
    assert!(!serialized_default.contains("theme_name"));
    let mut with_named_theme = cfg.clone();
    with_named_theme.theme_name = Some("catppuccin-mocha".to_string());
    let named_path = dir.path().join("named_theme.toml");
    with_named_theme.save_to(&named_path).unwrap();
    let reloaded = AppConfig::load_from(&named_path).unwrap();
    assert_eq!(reloaded.theme_name.as_deref(), Some("catppuccin-mocha"));
    assert_eq!(reloaded.theme, cfg.theme);
}

#[test]
fn typography_defaults_off_for_legacy_config_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("legacy.toml");
    fs::write(&legacy, "notify = false\n").unwrap();
    let base = AppConfig::load_from(&legacy).unwrap();
    assert_eq!(base.typography, TypographyPreference::Off);
    for (pref, stored) in [
        (TypographyPreference::Off, "off"),
        (TypographyPreference::Sans, "sans"),
        (TypographyPreference::Serif, "serif"),
    ] {
        let cfg = AppConfig {
            typography: pref,
            ..base.clone()
        };
        let path = dir.path().join(format!("{stored}.toml"));
        cfg.save_to(&path).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains(&format!("typography = \"{stored}\"")), "{raw}");
        assert_eq!(AppConfig::load_from(&path).unwrap().typography, pref);
    }
}

#[test]
fn test_app_config_env_overrides_and_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    fs::write(
        &cfg_path,
        "cli_cache_ttl_secs = 15\nshare_m365_auth = true\n",
    )
    .unwrap();

    let _lock = TEST_ENV_LOCK.blocking_lock();
    let dir_str = dir.path().to_string_lossy().into_owned();

    {
        let _guard = EnvVarGuard::set(&[
            ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
            ("TEAMS_CONFIG_DIR", Some("/should/not/affect/outlook")),
            ("OUTLOOK_CLI_CACHE_SECS", Some("120")),
            ("OUTLOOK_CLIENT_ID", Some("outlook-cid")),
            ("TEAMS_CLIENT_ID", Some("teams-cid")),
            ("OUTLOOK_TENANT_ID", None),
            ("TEAMS_TENANT_ID", Some("teams-tid")),
            ("AZURE_TENANT_ID", Some("azure-tid")),
            ("OUTLOOK_SHARE_M365_AUTH", Some("false")),
            ("OUTLOOK_TOKEN_FILE", Some("/tmp/outlook-token.txt")),
        ]);
        let cfg = AppConfig::load();
        assert_eq!(config_dir(), PathBuf::from(&dir_str));
        assert_eq!(cfg.cli_cache_ttl_secs, 120);
        assert_eq!(cfg.client_id, "outlook-cid");
        assert_eq!(cfg.tenant_id, "teams-tid");
        assert!(!cfg.share_m365_auth);
        assert_eq!(cfg.token_file, "/tmp/outlook-token.txt");
        assert_eq!(
            legacy_teams_config_dir(),
            Some(PathBuf::from("/should/not/affect/outlook"))
        );
    }

    {
        let _guard = EnvVarGuard::set(&[
            ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
            ("OUTLOOK_DATA_DIR", Some(&dir_str)),
            ("TEAMS_CONFIG_DIR", None),
            ("TEAMS_DATA_DIR", Some("/should/not/affect/data")),
            ("OUTLOOK_CLI_CACHE_SECS", None),
            ("OUTLOOK_CLIENT_ID", None),
            ("TEAMS_CLIENT_ID", None),
            ("AZURE_CLIENT_ID", Some("azure-cid")),
            ("OUTLOOK_SHARE_M365_AUTH", None),
        ]);
        assert_eq!(data_dir(), PathBuf::from(&dir_str));
        let def = AppConfig::default();
        assert_eq!(def.cli_cache_ttl_secs, 60);
        assert_eq!(def.client_id, "azure-cid");
        assert!(def.share_m365_auth);
        assert!(def.group_threads);
        assert!(!def.focused_only);
        let scopes = def.effective_scopes();
        assert!(scopes.iter().any(|s| s == "Mail.ReadWrite"));
        assert!(scopes.iter().any(|s| s == "Mail.Send"));
        assert!(scopes.iter().any(|s| s == "Calendars.ReadWrite"));
        assert!(scopes.iter().any(|s| s == "Contacts.Read"));
        assert!(scopes.iter().any(|s| s == "User.ReadBasic.All"));
        assert!(!scopes.iter().any(|s| s == "Contacts.ReadWrite"));
        assert!(scopes.iter().any(|s| s == "Tasks.ReadWrite"));
        assert!(!scopes.iter().any(|s| s.starts_with("Chat.")));
        assert!(!scopes.iter().any(|s| s.starts_with("Channel")));
        assert!(!scopes.iter().any(|s| s.starts_with("Notes.")));

        if let Some(legacy_dir) = legacy_teams_config_dir() {
            assert_eq!(
                legacy_dir.file_name().and_then(|n| n.to_str()),
                Some(LEGACY_TEAMS_APP_DIR_NAME)
            );
        }
    }

    {
        // `0` in the environment always fetches, over config.toml and the default of 60.
        let _guard = EnvVarGuard::set(&[
            ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
            ("OUTLOOK_CLI_CACHE_SECS", Some("0")),
        ]);
        assert_eq!(AppConfig::load().cli_cache_ttl_secs, 0);
        let configured = AppConfig {
            cli_cache_ttl_secs: 60,
            ..AppConfig::default()
        };
        assert_eq!(crate::cli::cli_cache_ttl_secs(&configured), 0);
    }
    assert_eq!(Persona::detect(), Persona::Outlook);
    assert_eq!(Persona::Outlook.bin_name(), "outlook");
    assert_eq!(DEFAULT_SERVE_PORT, 3939);
    assert_eq!(
        default_download_dir().file_name().and_then(|n| n.to_str()),
        Some("outlook")
    );
}

#[test]
fn saving_preserves_disk_settings_and_removes_environment_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "graph_base_url = 'https://disk.example'\n").unwrap();
    let _lock = TEST_ENV_LOCK.blocking_lock();
    let _clean = EnvVarGuard::clear_auth_env();
    let _env = EnvVarGuard::set(&[
        ("OUTLOOK_CONFIG_DIR", dir.path().to_str()),
        ("OUTLOOK_CLIENT_ID", Some(" ")),
        ("AZURE_CLIENT_ID", Some("az-id")),
        ("OUTLOOK_TENANT_ID", Some("env-tenant")),
        ("OUTLOOK_GRAPH_BASE_URL", Some("https://env.example")),
        ("OUTLOOK_AUTH_BASE_URL", Some("https://auth.example")),
        ("OUTLOOK_GITHUB_REPO", Some("test/env")),
        ("OUTLOOK_TOKEN_FILE", Some("env-token")),
        ("OUTLOOK_TOKEN_REFRESH_CMD", Some("env-refresh")),
        ("OUTLOOK_TOKEN_REFRESH_MINS", Some("7")),
        ("OUTLOOK_SHARE_M365_AUTH", Some("false")),
        ("OUTLOOK_CLI_CACHE_SECS", Some("120")),
        ("OUTLOOK_AUTO_DAEMON", Some("true")),
        ("TEAMS_IMAGE_PROTOCOL", Some("sixel")),
    ]);
    let mut cfg = AppConfig::load();
    assert_eq!(cfg.client_id, "az-id");
    assert_eq!(cfg.graph_base_url, "https://env.example");
    assert_eq!(cfg.cli_cache_ttl_secs, 120);
    assert!(!cfg.share_m365_auth);
    cfg.github_repo = "test/edited".into();
    cfg.save().unwrap();

    let expected = AppConfig {
        graph_base_url: "https://disk.example".into(),
        github_repo: "test/edited".into(),
        ..AppConfig::builtin_defaults()
    };
    assert_eq!(AppConfig::load_from(&path).unwrap(), expected);
}

#[test]
fn save_refuses_to_overwrite_unparseable_config_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "tenant_id = \"contoso\"\ntypography = \"Serif\"\n";
    fs::write(&path, original).unwrap();
    let _lock = TEST_ENV_LOCK.blocking_lock();
    let _clean = EnvVarGuard::clear_auth_env();
    let _env = EnvVarGuard::set(&[("OUTLOOK_CONFIG_DIR", dir.path().to_str())]);

    let cfg = AppConfig::load();
    assert_eq!(cfg.tenant_id, DEFAULT_TENANT_ID);
    let err = cfg.save().unwrap_err().to_string();
    assert!(err.contains("left unchanged"), "{err}");
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn test_parse_env_bool_values() {
    assert_eq!(parse_env_bool("1"), Some(true));
    assert_eq!(parse_env_bool(" true "), Some(true));
    assert_eq!(parse_env_bool("TRUE"), Some(true));
    assert_eq!(parse_env_bool("0"), Some(false));
    assert_eq!(parse_env_bool("false"), Some(false));
    assert_eq!(parse_env_bool("invalid"), None);
}

#[test]
fn test_write_atomic_and_draft_store_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("sub/settings.toml");
    write_atomic_config(&target, b"first = 1\n").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"first = 1\n");

    write_atomic_config(&target, b"second = 2\n").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"second = 2\n");

    let drafts_file = dir.path().join("sub/drafts.json");
    let mut store = DraftStore::default();
    store.set_mail(
        "compose",
        MailDraftEntry {
            to: "alice@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "Quarterly update".to_string(),
            body: "Hello Alice".to_string(),
            reply_to_id: Some("msg-1".to_string()),
            forward_of_id: None,
            draft_id: Some("draft-graph-id".to_string()),
            ..Default::default()
        },
    );
    store.set_text("quick", "Note");
    store.save_to(&drafts_file).unwrap();

    let reloaded = DraftStore::load_from(&drafts_file).unwrap();
    assert_eq!(reloaded, store);
    DraftStore::default().save_to(&drafts_file).unwrap();
    assert_eq!(
        DraftStore::load_from(&drafts_file).unwrap(),
        DraftStore::default()
    );

    let legacy_drafts_file = dir.path().join("sub/legacy_drafts.json");
    let mut raw_map = HashMap::new();
    raw_map.insert("inbox:m1".to_string(), "Reply text".to_string());
    save_drafts_to(&raw_map, &legacy_drafts_file).unwrap();
    assert_eq!(load_drafts_from(&legacy_drafts_file).unwrap(), raw_map);
    let loaded_store = DraftStore::load_from(&legacy_drafts_file).unwrap();
    assert_eq!(loaded_store.get_text("inbox:m1"), Some("Reply text"));

    let leftovers: Vec<_> = fs::read_dir(dir.path().join("sub"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name();
            let s = n.to_string_lossy();
            s.ends_with(".tmp") || s.contains(".tmp.") || s.ends_with(".bak")
        })
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn test_drafts_are_per_user_and_legacy_file_is_adopted_once() {
    let _lock = TEST_ENV_LOCK.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let dir_str = dir.path().to_string_lossy().to_string();
    let _env = EnvVarGuard::set(&[
        ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
        ("OUTLOOK_DATA_DIR", Some(&dir_str)),
    ]);

    // One file per account, named with the same bucket as the account's cache directory.
    assert_ne!(drafts_path_for(Some("a")), drafts_path_for(Some("b")));
    assert_eq!(
        drafts_path_for(Some("a")),
        dir.path().join("drafts").join("a.json")
    );
    assert_eq!(
        drafts_path_for(None),
        dir.path().join("drafts").join("default.json")
    );
    let odd_id = "user@contoso.com/../x";
    assert_eq!(user_bucket(Some(odd_id)), "user_contoso_com____x");
    assert_eq!(
        drafts_path_for(Some(odd_id)).file_stem(),
        db_path(Some(odd_id)).parent().and_then(|p| p.file_name())
    );
    assert_eq!(user_bucket(Some("  ")), "default");

    // No legacy file: adoption only names the per-user path and creates nothing.
    assert_eq!(adopt_legacy_drafts(Some("a")), drafts_path_for(Some("a")));
    assert!(!drafts_path_for(Some("a")).exists());

    // The legacy shared file goes to the first account that asks, and only to that one.
    let mut legacy = DraftStore::default();
    legacy.set_text("quick", "written before the upgrade");
    legacy.save_to(&drafts_path()).unwrap();
    let path_a = adopt_legacy_drafts(Some("a"));
    assert!(
        !drafts_path().exists(),
        "the legacy file is moved, not copied"
    );
    assert_eq!(DraftStore::load_from(&path_a).unwrap(), legacy);
    let path_b = adopt_legacy_drafts(Some("b"));
    assert!(!path_b.exists());
    assert_eq!(
        DraftStore::load_from(&path_b).unwrap(),
        DraftStore::default()
    );

    // An account that already has drafts keeps them; a legacy file that shows up later is left alone.
    let mut stray = DraftStore::default();
    stray.set_text("quick", "stray legacy file");
    stray.save_to(&drafts_path()).unwrap();
    assert_eq!(adopt_legacy_drafts(Some("a")), path_a);
    assert_eq!(DraftStore::load_from(&path_a).unwrap(), legacy);
    assert!(drafts_path().exists());
}

#[test]
fn test_image_protocol_preference_and_outlook_env_override() {
    assert_eq!(
        ImageProtocolPreference::parse_str("iterm"),
        Some(ImageProtocolPreference::Iterm2)
    );
    assert_eq!(
        ImageProtocolPreference::parse_str("halfblocks"),
        Some(ImageProtocolPreference::Halfblock)
    );

    let dir = tempfile::tempdir().unwrap();
    let dir_str = dir.path().to_string_lossy().into_owned();
    let _lock = TEST_ENV_LOCK.blocking_lock();
    let _guard = EnvVarGuard::set(&[
        ("OUTLOOK_CONFIG_DIR", Some(&dir_str)),
        ("OUTLOOK_IMAGE_PROTOCOL", Some("kitty")),
        ("TEAMS_IMAGE_PROTOCOL", Some("sixel")),
    ]);
    let cfg = AppConfig::load();
    assert_eq!(cfg.image_protocol, ImageProtocolPreference::Kitty);
}

#[test]
fn test_canonicalize_existing_ancestor_and_tilde_env_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let nested_missing = dir.path().join("alpha").join("beta").join("cache.db");
    let resolved = canonicalize_existing_ancestor(&nested_missing);
    let canon_root = fs::canonicalize(dir.path()).unwrap();
    assert_eq!(
        resolved,
        canon_root.join("alpha").join("beta").join("cache.db")
    );

    // Existing path canonicalizes directly.
    let existing = dir.path().join("real.txt");
    fs::write(&existing, b"ok").unwrap();
    assert_eq!(
        canonicalize_existing_ancestor(&existing),
        fs::canonicalize(&existing).unwrap()
    );

    // Relative non-existent path resolves under canonicalized cwd.
    let rel = canonicalize_existing_ancestor(Path::new("nonexistent-outlook-subdir/file.txt"));
    assert!(rel.is_absolute());
    assert!(rel.ends_with(Path::new("nonexistent-outlook-subdir/file.txt")));

    // Tilde expansion on OUTLOOK_CONFIG_DIR, OUTLOOK_DATA_DIR, TEAMS_CONFIG_DIR.
    if let Some(home) = dirs::home_dir() {
        let _lock = TEST_ENV_LOCK.blocking_lock();
        let _guard = EnvVarGuard::set(&[
            ("OUTLOOK_CONFIG_DIR", Some("~/outlook-cfg-test")),
            ("OUTLOOK_DATA_DIR", Some("~/outlook-data-test")),
            ("TEAMS_CONFIG_DIR", Some("~/teams-cfg-test")),
        ]);
        assert_eq!(config_dir(), home.join("outlook-cfg-test"));
        assert_eq!(data_dir(), home.join("outlook-data-test"));
        assert_eq!(legacy_teams_config_dir(), Some(home.join("teams-cfg-test")));
    }
}

#[test]
fn test_write_atomic_symlink_hardening() {
    let dir = tempfile::tempdir().unwrap();
    let target_dir = dir.path().join("dotfiles");
    let link_dir = dir.path().join("config");
    fs::create_dir_all(&target_dir).unwrap();
    fs::create_dir_all(&link_dir).unwrap();

    let real_cfg = target_dir.join("config.toml");
    fs::write(&real_cfg, b"old = true\n").unwrap();
    let cfg_link = link_dir.join("config.toml");

    let real_cred = target_dir.join("credentials.json");
    fs::write(&real_cred, b"{\"old\":true}").unwrap();
    let cred_link = link_dir.join("credentials.json");

    let dangling_link = link_dir.join("dangling.toml");
    let dir_link = link_dir.join("dir_link.toml");

    #[cfg(unix)]
    let create_file_symlink = |src: &Path, dst: &Path| std::os::unix::fs::symlink(src, dst);
    #[cfg(windows)]
    let create_file_symlink = |src: &Path, dst: &Path| std::os::windows::fs::symlink_file(src, dst);

    #[cfg(unix)]
    let create_dir_symlink = |src: &Path, dst: &Path| std::os::unix::fs::symlink(src, dst);
    #[cfg(windows)]
    let create_dir_symlink = |src: &Path, dst: &Path| std::os::windows::fs::symlink_dir(src, dst);

    if let Err(err) = create_file_symlink(&real_cfg, &cfg_link) {
        // Unprivileged Windows environments without Developer Mode return ERROR_PRIVILEGE_NOT_HELD (1314).
        if cfg!(windows) && err.raw_os_error() == Some(1314) {
            return;
        }
        panic!("failed to create symlink: {err}");
    }
    create_file_symlink(&real_cred, &cred_link).unwrap();
    create_file_symlink(&target_dir.join("does-not-exist.toml"), &dangling_link).unwrap();
    create_dir_symlink(&target_dir, &dir_link).unwrap();

    // 1. Non-secret write through symlink resolves target and preserves the symlink itself.
    write_atomic_config(&cfg_link, b"new = true\n").unwrap();
    assert!(fs::symlink_metadata(&cfg_link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read(&real_cfg).unwrap(), b"new = true\n");

    // 2. Secret write (0600) refuses symlink without touching target.
    let err = write_atomic_0600(&cred_link, b"{\"new\":true}").unwrap_err();
    assert!(err.to_string().contains("symlink"), "unexpected err: {err}");
    assert_eq!(fs::read(&real_cred).unwrap(), b"{\"old\":true}");

    let err_draft = DraftStore::default().save_to(&cred_link).unwrap_err();
    assert!(
        err_draft.to_string().contains("symlink"),
        "unexpected err: {err_draft}"
    );
    assert_eq!(fs::read(&real_cred).unwrap(), b"{\"old\":true}");

    let err2 = write_atomic_0600(&cfg_link, b"secret").unwrap_err();
    assert!(
        err2.to_string().contains("symlink"),
        "unexpected err: {err2}"
    );

    // 3. Dangling symlink is rejected.
    let dangling_err = write_atomic_config(&dangling_link, b"x").unwrap_err();
    assert!(
        dangling_err.to_string().contains("broken symlink"),
        "unexpected err: {dangling_err}"
    );

    // 4. Symlink pointing to directory is rejected.
    let dir_err = write_atomic_config(&dir_link, b"x").unwrap_err();
    assert!(
        dir_err.to_string().contains("directory"),
        "unexpected err: {dir_err}"
    );
}
