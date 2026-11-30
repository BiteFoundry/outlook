# `outlook` Engineering Design

This document describes the architecture, verified runtime invariants, design tradeoffs, explicit non-goals, security model, and terminal compatibility contract of `@bitefoundry/outlook` (`BiteFoundry/outlook`).

---

## 1. Architecture Overview

`@bitefoundry/outlook` compiles into a single native binary (`outlook`) that shares one authentication layer, one Microsoft Graph client, one bundled SQLite WAL + FTS5 local cache with a 4-reader pool, and one adaptive two-lane sync engine across four user and agent interfaces: interactive 3-pane TUI (**Mail**, **Calendar**, **Microsoft To Do**), scriptable CLI, local Axum 0.8 HTTP JSON API (`127.0.0.1:3939`), and stdio MCP server (24 tools).

```mermaid
flowchart LR
    subgraph Auth["Auth & Credentials (src/auth/)"]
        KR["OS Keychain (keyring)<br/>+ atomic 0600 credentials.json"]
        EXT["External Token Brokers<br/>OUTLOOK_ACCESS_TOKEN /<br/>TOKEN_FILE / REFRESH_CMD"]
        OAUTH["OAuth 2.0 PKCE /<br/>Device Code / Client Secret"]
        M365["Shared M365 Bootstrap<br/>(optional teams-cli session)"]
    end

    subgraph Cloud["Microsoft Cloud"]
        GRAPH["Microsoft Graph v1.0<br/>(Mail, Folders, Delta, $batch,<br/>Calendar, To Do, Contacts, Entra)"]
    end

    subgraph Core["Local Core (Single Binary)"]
        HTTP["reqwest + rustls<br/>(Mozilla + OS Roots /<br/>OUTLOOK_EXTRA_CA_PEM)"]
        SYNC["2-Lane Adaptive Sync Engine (src/sync/)<br/>Lane 1: Interactive Focus + $batch Prefetch<br/>Lane 2: Delta + Quiet Poll / IPC Daemon"]
        DB["SQLite WAL + 4-Reader Pool (cache.db)<br/>FTS5 trigram/unicode61 + LIKE fallback<br/>sync_cursors & history pagination"]
    end

    subgraph Surfaces["4-in-1 Interfaces"]
        TUI["3-Pane Minimal-Chrome TUI<br/>(src/tui.rs, src/ui/)<br/>Ratatui 0.30 + bitefoundry-tui-chrome"]
        CLI["Scriptable CLI (src/cli/)<br/>--json / -p --print / --pager"]
        API["Local HTTP JSON API (src/serve.rs)<br/>Axum 0.8 on 127.0.0.1:3939"]
        MCP["MCP Server (src/mcp/)<br/>stdio JSON-RPC 2.0 (24 tools)"]
    end

    KR --> HTTP
    EXT --> HTTP
    OAUTH --> KR
    M365 --> KR
    HTTP <--> GRAPH
    HTTP <--> SYNC
    SYNC <--> DB
    DB <--> TUI
    DB <--> CLI
    DB <--> API
    DB <--> MCP
    SYNC --> TUI
    SYNC --> API
```

---

## 2. Measured Footprint & Performance Characteristics

All claims below separate **code-verified invariants** (enforced in automated tests) from **reproducible local measurements** (no fabricated benchmark numbers).

### Verified Runtime & Rendering Invariants

- **Zero-wakeup idle loop (`0.0%` steady-state idle UI CPU)**:
  - Terminal input is read on a dedicated OS-blocking `EventReader` (`bitefoundry_tui_chrome::EventReader`, `src/tui.rs`) feeding an unbounded `mpsc` channel instead of polling crossterm on a fixed timer.
  - `next_ui_deadline(app, ui, now)` returns `None` whenever no sync spinner (`app.syncing`), poll-retry indicator (`ui.poll_retrying`), active background task (`ui.tasks`), toast expiry, or `which-key` leader timeout (`WHICH_KEY_TIMEOUT`) is active, allowing `tokio::select!` to sleep indefinitely until the next input or sync event. Verified by `tui::tests::next_ui_deadline_returns_none_when_idle_and_earliest_when_active`.
- **Incremental per-message mail reader cache (`0` hover/scroll/overlay rebuilds, `1`-message toggle rebuild)**:
  - `src/ui/mail_view.rs` maintains a thread-local `MailMsgRenderCache` backed by `FxHashMap<MailMsgRenderKey, (u64, u64, Arc<[RenderedLine]>)>` (`MAIL_MSG_RENDER_CACHE_MAX = 256` with LRU half-eviction to `128`), layered with a `DualHasher`-keyed `LineSliceCache` and `SmallVec<[(u16, u16, HitTarget); 2]>` inline hit targets.
  - Verified by `ui::mail_view::tests::incremental_reader_cache_zero_invalidation_on_hover_scroll_search_and_single_msg_rebuild` (scroll, hover, overlay open/close, and unrelated `mail_data_gen` bumps cause **0** message re-renders; toggling quoted history or expanding an older thread message re-renders **only that 1 message**) and `ui::mail_view::tests::msg_render_cache_bounded_lru_half_eviction`.
- **Bounded frame pacing & allocation-free layout invalidation**:
  - `FramePacer` (`bitefoundry_tui_chrome::FramePacer`) paces frame rendering while dual-bounded event draining (`BATCH_EVENT_CAP = 4096`, `BATCH_TIME_CAP = 16ms`) coalesces burst `Moved` events (`coalesce_pushed_event`) and stops draining immediately whenever a click, release, scroll, resize, or layout transition invalidates the hitmap.
  - `LayoutSnapshot` is `Copy` (statically checked via `assert_copy::<LayoutSnapshot>()` in `tui::tests::layout_snapshot_is_copy_and_tracks_active_mail_epoch_and_overlays`), so per-event layout invalidation performs zero heap allocations.
- **Minimal CLI runtime overhead**:
  - `try_fast_help_or_version()` (`src/cli/parse.rs`) handles fast `--version` / `--help` invocations before constructing a Tokio runtime or installing a rustls crypto provider.
  - `needs_multi_thread_runtime()` (`src/main.rs`) selects `tokio::runtime::Builder::new_current_thread()` for one-shot CLI commands (`mail`, `read`, `send`, `calendar`, `tasks`, `contacts`, etc.) and spawns a multi-thread runtime only for long-lived interactive or server modes (`tui`, `serve`/`api`, `mcp`/`mcp-server`, `daemon run`).

### Reproducible Local Measurement Commands

```sh
# 1. Verify zero-wakeup idle deadline, Copy LayoutSnapshot, and incremental reader cache invariants
cargo nextest run --all-targets -E 'test(next_ui_deadline) | test(layout_snapshot) | test(incremental_reader_cache) | test(msg_render_cache)'

# 2. Measure stripped release binary size (opt-level="s", lto="fat", codegen-units=1, panic="abort")
cargo build --release --locked
ls -lh target/release/outlook   # or: (Get-Item target\release\outlook.exe).Length

# 3. Observe steady-state idle CPU & RSS of the TUI
# Launch `outlook`, wait ~5s for initial sync to settle, then inspect with
# `ps -o pid,%cpu,rss,comm -p "$(pgrep -n outlook)"` or `Get-Process outlook`.
```

Qualitatively, `outlook` eliminates the Electron/WebView2 runtime, Chromium DOM layout engine, and multi-process browser overhead of modern web-backed mail clients by running directly on native Rust, Ratatui cell diffs, and bundled SQLite.

---

## 3. Core Design Tradeoffs

| Decision | Chosen Design | Alternative Rejected | Rationale |
| --- | --- | --- | --- |
| **Embedded SQLite WAL + 4-reader pool** | Bundled `rusqlite` in WAL mode (`PRAGMA journal_mode = WAL`, `synchronous = NORMAL`, `mmap_size = 64 MiB`, `cache_size = -8000`, `MAX_READER_POOL_SIZE = 4`) + FTS5 `trigram` (fallback `unicode61`) + `LIKE` fallback (`src/storage/mod.rs`, `src/storage/db.rs`) | External search daemon or online-only Graph queries | Zero-dependency single binary, instant `--offline`/`--cached` reads, concurrent UI/CLI reads without blocking background sync writes, and accurate CJK/Korean substring search. |
| **Dual-lane adaptive sync engine** | Two cooperating Tokio lanes (`src/sync/`): Lane 1 fast interactive focus (`mail_lane1.rs`, `LANE1_FOLDER_CONCURRENCY = 4`, `$batch` neighbor prefetch & on-demand body hydration); Lane 2 quiet background delta (`delta.rs`, bounded `INTERACTIVE_DELTA_MAX_PAGES = 40`), folder/calendar/tasks/contacts polling, idle/deep-idle/error backoff, and capability circuit breakers (`backoff.rs`, `scheduler.rs`) | Naive fixed-interval full-folder polling or unbounded initial delta sync | Keeps active mail switching responsive, prevents Graph `429` throttling, returns newest mail immediately on huge folders (`sync_complete: false` until caught up), and degrades gracefully on restricted scopes. |
| **Incremental reader cache** | Per-message `MailMsgRenderCache` (`FxHashMap`, `256 → 128` LRU half-eviction) + `DualHasher` `LineSliceCache` (`src/ui/mail_view.rs`) | Re-parsing HTML and rebuilding the entire thread on every frame | Keeps hover, scroll, overlay toggles, and thread/quote toggles fast while bounding heap memory across long sessions. |
| **Shared M365 session bootstrap** | `share_m365_auth = true` (`src/auth/session.rs`) optionally reuses or upgrades an existing `@bitefoundry/teams` session when no `outlook-cli` token exists | Requiring a separate browser OAuth login per BiteFoundry M365 tool | Reduces login friction across the BiteFoundry suite while remaining strictly opt-out (`OUTLOOK_SHARE_M365_AUTH=0`). |
| **Crash & binary size profile** | Release profile `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"` (with `opt-level = 3` overrides for image/compression crates), paired with `ChromeTerminalGuard` + panic-hook terminal & Kitty cleanup (`src/tui.rs`) | `panic = "unwind"` with large unwind tables | Small static binary and fast image decoding without leaving the terminal stuck in raw mode, alternate screen, or mouse capture on a panic. |
| **Single `OUTLOOK_ACTIONS` registry** | Static `OUTLOOK_ACTION_DESCRIPTORS` (`src/ui/action/registry.rs`) feeds `?` Help, docked `which-key` leader popups (`g`, `y`), scoped footer hints, and Command Palette; verified against `README.md` by `tests/docs_sync.rs` | Separate hand-maintained keymaps, help text, and README tables | Prevents keybinding and documentation drift across TUI overlays and docs. |

---

## 4. Explicit Non-Goals

- **No IMAP, SMTP, or POP3 transport**: `outlook` is built specifically for Microsoft 365 / Outlook via Microsoft Graph v1.0 (`Mail`, `Calendar`, `To Do`, `Contacts`, and Entra directory) and does not implement legacy IMAP/SMTP servers or non-Microsoft mail providers.
- **No Electron / Chromium browser engine**: HTML emails are parsed into terminal-native `RichBlock`s (and optional sandboxed `bitefoundry-html` preview via `H`), rather than embedding a full webview or executing remote email tracking scripts.
- **No silent background auto-updater**: `outlook` never replaces its own binary automatically; upgrades occur only when the user explicitly runs `outlook update` or upgrades via their package manager (`brew`, `npm`, `cargo-binstall`).
- **No telemetry or usage analytics**: No analytics SDKs, crash-report uploads, or phone-home beacons exist anywhere in the codebase.

---

## 5. Security & Privacy Model

- **Zero telemetry**: Outbound network connections target only Microsoft Entra ID and Microsoft Graph endpoints (plus GitHub Releases exclusively when the user invokes `outlook update`). Foreign pagination / `@odata.nextLink` hosts are rejected before forwarding Bearer tokens.
- **Credential storage & corporate TLS (`src/auth/`, `src/http.rs`)**:
  - OAuth tokens are stored in the native OS keychain via `keyring` (Windows Credential Manager, macOS Keychain, Linux Secret Service) with atomic file fallback (`credentials.json`), external token brokers (`OUTLOOK_ACCESS_TOKEN`, `OUTLOOK_TOKEN_FILE`, `OUTLOOK_TOKEN_REFRESH_CMD`), keyring opt-out (`OUTLOOK_DISABLE_KEYRING=1`), and optional shared `teams-cli` session bootstrap (`OUTLOOK_SHARE_M365_AUTH`).
  - Every `reqwest` client uses `rustls` trusting bundled Mozilla roots plus the OS native trust store, and honors additive corporate root CA PEM bundles via `OUTLOOK_EXTRA_CA_PEM`, `SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS`.
- **Hardened local HTTP JSON API (`outlook serve`, default `127.0.0.1:3939`, `src/serve.rs`)**:
  - Binds to loopback `127.0.0.1:3939` (`config::DEFAULT_SERVE_PORT`) by default. Non-loopback binds require `--api-key` (alias `--token`) unless `OUTLOOK_ALLOW_INSECURE_SERVE=1` is explicitly set.
  - Every route except `GET /health` requires `Authorization: Bearer <key>` or `x-api-key: <key>` by default; omitting `--api-key` on loopback generates a random 32-byte (64-hex-char) per-run token printed once to `stderr`. `--allow-keyless` is loopback-only and conflicts with `--api-key`.
  - Requests carrying a browser `Origin` header receive `403` (including preflight) unless that exact origin was allowlisted via `--cors-origin` (no wildcard CORS).
  - Keyless servers enforce a `Host` header DNS-rebinding guard (`403` on every route including `/health`) accepting only loopback names or entries listed in `OUTLOOK_SERVE_ALLOWED_HOSTS`.
- **Intentional destructive friction across all surfaces**:
  - TUI irreversible deletions (permanently deleting mail in Trash, deleting a calendar event, or deleting a To Do task) open a `ConfirmFriction::DestructiveUppercaseY` modal (`src/ui/overlays/confirm.rs`) with blast-radius summary rows where `Enter` and lowercase `y` are ignored and only `Shift+Y` (or Korean `Shift+ㅛ`) dispatches the deletion.
  - MCP `delete_message` and `delete_event` reject any call lacking literal JSON boolean `"confirm": true` before contacting Microsoft Graph.
  - CLI `delete --json`, `delete-event --json`, and `delete-task --json` require `--yes`.
- **Supply-chain & CI hardening**:
  - `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` is enforced on both library (`src/lib.rs`) and binary (`src/main.rs`) crate roots.
  - Release binaries are compiled with `cargo auditable` (and `cargo-zigbuild` targeting Linux GLIBC `<= 2.28`) to embed dependency SBOM metadata, and verified with `cargo deny` (`audit.yml`) and `cargo machete` (`ci.yml`).
  - Every GitHub Action in `.github/workflows/` is pinned to a full 40-character commit SHA with minimal `permissions`, enforced by `actionlint`, `pinact`, and `zizmor` (`persona: "pedantic"`) in `.github/workflows/workflow-security.yml`.

---

## 6. Terminal Compatibility Contract

- **Theme & 4-tier color degradation**:
  - Resolution precedence: `NO_COLOR` (non-empty) > `--theme <name>` / `OUTLOOK_THEME` / `BITEFOUNDRY_THEME` > persisted `config.theme_name` > `ThemePreset::Auto` (OSC 11 background luminance and color-tier detection via `bitefoundry-theme`).
  - Quantizes cleanly across **TrueColor (24-bit)** → **ANSI 256** → **ANSI 16** → **`NO_COLOR`**, attaching Outlook Blue `OUTLOOK_BRAND` (`#0078D4` light / `#4BA0E8` dark) across **14 built-in themes** plus drop-in custom `.toml` themes.
- **Synchronized frames (DEC Mode 2026)**:
  - TUI frame writes are bracketed in `SyncGuard::begin()` (`CSI ? 2026 h` … `CSI ? 2026 l`) to prevent partial-frame tearing on modern emulators while degrading cleanly where unsupported.
- **Pure ASCII & non-interactive print modes**:
  - `--no-nerd-fonts`, `BITEFOUNDRY_ASCII=1`, or `TERM=dumb` switches `IconSet` to pure 7-bit ASCII glyphs.
  - `outlook mail -p` / `outlook read -p` (`--print`) and `--pager` render styled ANSI output outside alternate-screen raw mode (respecting `NO_COLOR=1`).
- **Inline & fullscreen terminal graphics**:
  - Active capability probing degrades cleanly across **Kitty** → **iTerm2 (`OSC 1337`)** → **Sixel (`DCS q`)** → **24-bit Unicode Half-Blocks (`▀`)**.
  - `PixelLayerTracker` (`src/tui.rs`) enforces overlay Z-order guards (allowing pixels only when `ImagePreview` or `HtmlPreview` is the topmost overlay and erasing stale regions cleanly under modals) and marks erased cell rects with `CellDiffOption::AlwaysUpdate` for flicker-free partial repaints.
- **Windows ConPTY & European AltGr safety**:
  - `ChromeTerminalGuard` snapshots and restores the original Windows console mode across enter, exit, and panic.
  - `is_actionable_key` filters duplicate `KeyEventKind::Release` events emitted by Windows ConPTY, and `printable_text_char` preserves European AltGr symbols (`@`, `€`, `\`, `{`, `}`, `[`, `]`) in text inputs.
  - VT SGR mouse reporting (`bitefoundry-tui-mouse`) delivers consistent hover, drag, wheel, and click interaction across Windows Terminal, ConPTY, xterm.js, and Unix terminals.
- **Korean 2-beolsik IME normalization**:
  - In command/browse modes, `which-key` leader chords (`g`, `y`), pane zoom (`ㅋ` → `z`), preview scroll, and destructive confirmation dialogs (`Shift+ㅛ` → `Shift+Y`), Hangul 2-beolsik jamo are normalized to physical QWERTY keystrokes (`src/ui/event.rs`, `src/ui/overlays/confirm.rs`), while text-input overlays (`MailCompose`, `Search`, `CommandPalette`, `EventForm`, `QuickInput`, etc.) pass Hangul through unmodified.
