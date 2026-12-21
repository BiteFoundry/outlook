<div align="center">

# `outlook`

**Manage Outlook mail, calendar events, contacts, and Microsoft To Do from the terminal.**

[![npm version](https://img.shields.io/npm/v/%40bitefoundry%2Foutlook?color=7aa2f7&label=%40bitefoundry%2Foutlook&logo=npm)](https://www.npmjs.com/package/@bitefoundry/outlook)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-565f89)](https://github.com/BiteFoundry/outlook/blob/master/docs/NPM.md)
[![Built with Rust & Ratatui](https://img.shields.io/badge/Rust-Ratatui-e0af68?logo=rust&logoColor=white)](https://ratatui.rs)
[![License: MIT](https://img.shields.io/badge/License-MIT-9ece6a)](https://github.com/BiteFoundry/outlook/blob/master/LICENSE)
[![BiteFoundry/outlook MCP server](https://glama.ai/mcp/servers/BiteFoundry/outlook/badges/score.svg)](https://glama.ai/mcp/servers/BiteFoundry/outlook)

[BiteFoundry](https://bitefoundry.dev/#app-outlook) · [Latest release notes](https://github.com/BiteFoundry/outlook/releases/latest)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://bitefoundry.dev/assets/demos/outlook-dark.avif?v=20261221-4" type="image/avif">
  <source media="(prefers-color-scheme: light)" srcset="https://bitefoundry.dev/assets/demos/outlook-light.avif?v=20261221-4" type="image/avif">
  <img alt="Outlook TUI Demo" src="https://bitefoundry.dev/assets/demos/outlook.gif?v=20261221-4">
</picture>

</div>

---

## Highlights

| Pillar | What You Get |
| --- | --- |
| **Minimal-Chrome TUI** | 3-tier responsive `ratatui` workspace across **Mail** (`1`), **Calendar** (`2`), and **Microsoft To Do** (`3`) with HTML-rendered email preview, single-key **Pane Zoom (`z`)**, list-focus **Preview Scroll (`J`/`K`/`Ctrl+D`/`Ctrl+U`)**, docked **`which-key` leader popups** (`g` Go, `y` Yank), `Shift+Y` destructive confirmation, inline `href` toggle (`h`), Link Extractor (`L`), quoted-reply folding (`q`), interactive HTML preview (`H`), structured Compose modal (`c`), `zoxide` File Picker (`Ctrl+F`), `Ctrl+K` Omni-Switcher, and a **Live-Preview Theme Picker (`Ctrl+T` / `T`)** across **14 built-in themes** (including Terminal Inherit `default`) plus drop-in custom `.toml` themes. |
| **High-Res Terminal Images** | Embedded email images render inline across **Kitty**, **iTerm2 (`OSC 1337`)**, **Sixel (`DCS q`)**, and **24-bit Half-Blocks (`▀`)** fallback with live zoom (`+`/`-`/`0`) and protocol cycling (`p`). Enable **Load external images** in Settings to fetch public HTTP(S) images. |
| **Local SQLite FTS5 + IPC Daemon** | Bundled SQLite WAL + FTS5 cache (`cache.db`) with incremental delta sync, `$batch` neighbor hydration, optimistic triage (`archive`, `flag`, `mark-read`, `complete`), offline search, and cached CLI reads via `outlook daemon`. |
| **4-in-1 Agent Interface** | One static binary (Windows, macOS, Linux **GLIBC 2.28 / AlmaLinux 8+**) delivers **TUI**, scriptable **CLI (`--json`, `-p`/`--print`, `--pager`)**, **Axum HTTP REST API (`outlook serve`, `127.0.0.1:3939`)**, and **stdio MCP server (`outlook mcp`, 26 tools)**. |

---

## Quick Start

Install the native binary — zero Node.js required unless installing via npm ([bitefoundry.dev/outlook](https://bitefoundry.dev/outlook)):

```bash
# Homebrew (macOS / Linux)
brew install bitefoundry/tap/outlook

# Shell installer (macOS / Linux, zero-Node)
curl -fsSL https://bitefoundry.dev/i | sh -s outlook

# PowerShell installer (Windows, zero-Node)
& ([scriptblock]::Create((irm https://bitefoundry.dev/w))) outlook

# npm (Windows / macOS / Linux)
npm i -g @bitefoundry/outlook
```

```bash
# Authenticate with Microsoft Entra ID (or automatically reuse your @bitefoundry/teams M365 session!)
outlook login

# Launch the interactive TUI
outlook
```

```sh
outlook read MESSAGE_ID --json
```

Read a message and its attachment metadata. To save a file, use `outlook download MESSAGE_ID --attachment ATTACHMENT_ID --dir .`. For full detail, add `--full` in the CLI or pass `compact: false` to `get_message` in MCP.

For a company registration, use `outlook login --client-id YOUR_CLIENT_ID --tenant-id YOUR_TENANT_ID`. Without an override, Outlook uses the Microsoft Graph Command Line Tools client for its own interactive login. [Register a desktop app](https://github.com/BiteFoundry/teams/blob/master/docs/ENTERPRISE.md) · [Outlook delegated permissions](https://github.com/BiteFoundry/outlook/blob/master/docs/NPM.md#required-microsoft-graph-delegated-scopes)

> **Shared M365 Session & Token Brokers:** When `share_m365_auth = true` (default), `outlook` seamlessly reuses or upgrades an existing `@bitefoundry/teams` session without a second browser login. Also supports `--device-code`, `OUTLOOK_ACCESS_TOKEN`, `OUTLOOK_TOKEN_FILE`, `OUTLOOK_TOKEN_REFRESH_CMD` (`az account get-access-token`), and custom Entra ID apps. Run `outlook whoami` or `outlook doctor --online` for JWT scope diagnostics.

> **Corporate TLS proxies:** `outlook` trusts the bundled Mozilla roots and the OS trust store. If your network re-signs HTTPS with a private root CA, export it as PEM and set `OUTLOOK_EXTRA_CA_PEM` (`SSL_CERT_FILE` and `NODE_EXTRA_CA_CERTS` also work). `outlook doctor` shows which CA files were loaded. [Details](https://github.com/BiteFoundry/outlook/blob/master/docs/NPM.md#corporate-tls-proxies-and-private-root-cas)

Update a global npm install with `npm install -g @bitefoundry/outlook@latest`. For a standalone binary from [GitHub Releases](https://github.com/BiteFoundry/outlook/releases), use `outlook update`.

---

## Keybindings Cheat Sheet

Press `?` for keyboard help, or press `g` (Go) or `y` (Yank) to see the available leader chords.

| Key | Context | Action |
| --- | --- | --- |
| `1 / Alt+1`, `2 / Alt+2`, `3 / Alt+3` | Global | Switch **Mail** / **Calendar** / **To Do Tasks** tabs |
| `Ctrl+K` | Global | **Omni-Switcher / Command Palette** (`>` commands, `#` folders, `@` contacts, `/` search) |
| `g f` / `g l` / `g r` / `g c` / `g t` | `which-key` Go | Jump to **Folders** / **Mail List** / **Reader** / **Calendar** / **Tasks** |
| `g g` / `G` | Global | Jump to top / jump to bottom |
| `j` / `k` / `↑` / `↓` / `Tab` / `Esc` | Global | Move selection, cycle pane focus (`Folders ↔ List ↔ Reader`), or close modal |
| `J` / `K` / `Ctrl+D` / `Ctrl+U` | List / Nav | Scroll preview pane down/up 3 lines or half-page without moving focus |
| `y m` / `y y` / `y l` / `y i` / `y s` | `which-key` Yank | Copy message body / quick body / web or meeting link / item ID / subject |
| `z` | Global | **Toggle Pane Zoom** (`Esc` also unzooms) |
| `c` / `C` / `r` / `R` / `f` | Mail | **Compose** / separate draft / **Reply** / **Reply-All** / **Forward** (`Ctrl+F` attach, `Ctrl+S` save draft) |
| `Enter` / double-click | Mail List | Open the selected message in Reader and mark it read. Single-click and arrow navigation preview it. **Mark mail read** in Settings also offers manual and immediate modes. |
| `e` / `s` / `u` / `m` / `Del / #` | Mail | **Archive** / **Flag** / **Toggle Read** (List and Reader) / **Move** / **Delete** (`Shift+Y` for permanent delete) |
| `t` / `E` / `F` / `U` | Mail | Toggle **Thread grouping** / expand older thread messages / **Focused** / **Unread** |
| `h` / `L` / `q` / `o` / `H` | Mail Reader | Toggle inline `href` URLs / **Link Extractor** / fold quoted reply history / open active link / interactive HTML preview |
| `v / Alt+v` / `d` / `A` | Mail Reader | High-res **Image Preview** / download latest attachment / attachment picker |
| `n` / `a` / `M` / `x` | Calendar | **New Event** / RSVP **Accept** (`a`), **Tentative** (`M`), **Decline** (`x`) |
| `Space` / `n` / `N` | Tasks | Toggle completion / create a task (List or Reader) or list (Nav) / create a list |
| `/ / Ctrl+F` / `Ctrl+D` / `Ctrl+B` | Global | Search mail (FTS5 + Graph KQL) / toggle **Cozy / Compact** density (Reader) / toggle sidebar |
| `Ctrl+T` / `T` | Browse | **Live-Preview Theme Picker** (14 built-in + custom `.toml`) |
| `Ctrl+,` / `,` | Browse | **Settings** |
| `Ctrl+R / F5` | Global | Sync & refresh all |
| `?` / `Ctrl+Q` | Global | Full help overlay / safe quit |

### Themes & Customization

Press `Ctrl+T` or `T` from Nav, List, or Reader to browse **14 built-in themes** with live preview (`default` Terminal Inherit, `midnight-dark`, `obsidian-dark`, `daylight-light`, `warm-paper`, `catppuccin-mocha`, `catppuccin-latte`, `tokyo-night`, `gruvbox-dark`, `gruvbox-light`, `nord`, `dracula`, `everforest-dark`, `rose-pine`), plus `ANSI 256/16` and `NO_COLOR`.

```bash
# Override theme or force pure 7-bit ASCII icons for a single session
outlook --theme catppuccin-mocha
outlook --theme default          # inherit terminal background & foreground
outlook --no-nerd-fonts          # pure ASCII glyphs (also BITEFOUNDRY_ASCII=1 or TERM=dumb)
```

Drop custom `.toml` theme files into `~/.config/outlook-cli/themes/*.toml` (or `~/.config/bitefoundry/themes/*.toml` to share across all BiteFoundry apps) — they appear automatically in the Theme Picker with a `[User]` badge.

---

## CLI, HTTP API & MCP

### CLI Examples

```bash
# Mail: inspect inbox, read (JSON, styled ANSI -p/--print, or --pager), reply, and send Markdown
outlook mail --folder inbox --unread --limit 20 --json
outlook mail --folder inbox -p                # styled ANSI output (or --print / --pager)
outlook read AAMkAGI2... --json
outlook read AAMkAGI2... --json --full
outlook read AAMkAGI2... --mark-read --pager
outlook send --to elena.park@acme.dev --subject "v2.4 Release" \
  --body "**All canary checks passed.** See attached benchmarks." \
  --attach ./v24-benchmarks.pdf --importance high

# Calendar & To Do: view agenda, schedule Teams meeting, RSVP, and manage tasks
outlook calendar --days 7
outlook create-event --subject "Go / No-Go Review" \
  --start "2026-11-20T14:00:00Z" --end "2026-11-20T14:45:00Z" \
  --attendee elena.park@acme.dev --online
outlook add-task "Promote canary to 100%" --due 2026-11-20 --importance high
outlook daemon start
```

**All CLI subcommands:**
- **Auth & Diagnostics:** `login`, `logout`, `whoami`, `doctor`, `sync`, `update`, `tui`, `serve`, `mcp`, `daemon`
- **Mail:** `folders`, `mail`, `read`, `send`, `reply`, `forward`, `edit-draft`, `mark`, `move`, `archive`, `delete`, `search`, `download`, `preview`, `preview-file`
- **Calendar, To Do & Contacts:** `calendar`, `event`, `create-event`, `update-event`, `rsvp`, `delete-event`, `tasks`, `task-lists`, `add-task`, `done`, `update-task`, `delete-task`, `contacts`

JSON output for `mail`, `read`, `move`, `archive`, `search --remote`, `calendar`, and `event` is compact by default. Pass `--full` with `--json` for full cached fields, HTML bodies, and attachment metadata (`content_bytes_b64` is never embedded in CLI/MCP JSON; fetch attachment bytes with `outlook download`, or `outlook download --offline` for cached bytes). `--compact` remains a compatibility alias and conflicts with `--full`. Paginated JSON listings (`mail`, `search --remote`, `folders`, `task-lists`) include `returned`, `has_more`, and `next_cursor`; continue with `--cursor <CURSOR>`. Cursors are bound to the originating command, folder, query, and filter, while `--limit` and `--full` may change between pages. In `mail --json`, `folder` is the canonical folder ID string, and the first online listing of an uncached folder syncs the folder delta: up to 40 delta pages (about 2,000 messages) per call. A larger folder returns the newest messages right away with `"sync_complete": false` and continues the sync on the following listings (or in the TUI / `serve` background sync) until it is complete; the key is absent otherwise. In `search --remote --json`, `hits` holds local cache matches while `remote` holds Graph results, so the same message ID can appear in both arrays.

For `read`, `message_id` is an exact message ID; subject and ID-prefix resolution apply only to CLI `read --offline` (online callers should locate IDs with `search` first). Runtime failures with `--json` emit a structured JSON error object on stdout (`{"ok": false, "error": {"code": ..., "message": ...}}`) with exit code `1`; exit code `2` indicates a CLI usage/parsing error printed as plain text on stderr. For `sync --json` (and `doctor --online --json`), check the `ok` field in the JSON output to determine overall success.

Use `outlook mark` for read and flag changes, and `outlook move` to change folders. MCP `update_message` supports both. In the TUI, `Ctrl+S` saves the current composition. Reopening and saving reuses the draft ID. Reply, reply-all, and forward drafts retain their source message relationship and quoted HTML.

```sh
outlook edit-draft DRAFT_ID --subject "Revised release notes" --json
outlook edit-draft DRAFT_ID --body 'The **final** checklist is attached.' --json
outlook update-event EVENT_ID --start 2026-11-23T09:00 --end 2026-11-23T09:30 --json
outlook update-task TASK_ID --list tasks --due 2026-11-25 --json
```

Each edit sends the specified fields. A draft subject change preserves the original body and its markup. Use `--body-html` to supply replacement HTML directly. Calendar edits send only the given subject, times, `--location`, or `--body` (an online meeting keeps its join block); attendees and recurrence stay out of the request. To Do edits leave the body and checklist out of the request. [Message updates](https://learn.microsoft.com/en-us/graph/api/message-update?view=graph-rest-1.0) · [Event updates](https://learn.microsoft.com/en-us/graph/api/event-update?view=graph-rest-1.0) · [To Do updates](https://learn.microsoft.com/en-us/graph/api/todotask-update?view=graph-rest-1.0)

`--if-match ETAG` on `edit-draft`, `update-event`, and `update-task` sends the `etag` from `--json` output as `If-Match`; where Graph enforces it, an item changed since then fails with `precondition_failed` and is not written. `send`, `reply`, `forward`, `edit-draft`, `create-event`, `rsvp`, and `add-task` read long text from a file with `--body-file` (`--comment-file` for `forward` and `rsvp`, `--notes-file` for `add-task`, `--body-html-file` for `edit-draft`); `-` reads stdin.

For `create-event`, RFC3339 times are exact instants and wall-clock times such as `"2026-11-23 09:00"` are read in the machine's time zone, or in `--time-zone` when given. `--all-day` needs `YYYY-MM-DD` for both `--start` and `--end`, with an exclusive end date (`--start 2026-11-23 --end 2026-11-24` is one day).

For `update-event`, calendar wall-clock times such as `2026-11-23T09:00` use the event's original Graph time zone. Use date-only values with all-day events and give the exclusive end date. RFC3339 values such as `2026-11-23T09:00:00+09:00` are sent in UTC for timed events. Non-UTC recurring events require wall-clock times. To Do dates use midnight UTC, and RFC3339 To Do timestamps are converted to UTC. [Event time and recurrence](https://learn.microsoft.com/en-us/graph/api/resources/event?view=graph-rest-1.0)

### Local HTTP REST API (`outlook serve`)

Start an Axum JSON server on `127.0.0.1:3939` (with live `/openapi.json`). Requests need a Bearer key: pass your own with `--api-key`, or use the random token the server prints to stderr at startup.

```bash
outlook serve --port 3939 --api-key "$OUTLOOK_API_KEY"
curl -H "Authorization: Bearer $OUTLOOK_API_KEY" \
  "http://127.0.0.1:3939/v1/mail/messages?folder=inbox&unread=true"
curl -X POST http://127.0.0.1:3939/v1/mail/send \
  -H "Authorization: Bearer $OUTLOOK_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"to":["elena.park@acme.dev"],"subject":"Build green","markdown":"All checks passed!"}'
```

`POST /mcp` serves the MCP tools over Streamable HTTP with the same key, read-only unless `--mcp-allow-write` is given. `--allow-keyless` serves loopback clients without a key. Browser apps are refused unless their origin is passed with `--cors-origin`; see [Security](https://github.com/BiteFoundry/outlook/blob/master/docs/API.md#security).

Full endpoint & schema docs: **[docs/API.md](https://github.com/BiteFoundry/outlook/blob/master/docs/API.md)** · **[docs/openapi.yaml](https://github.com/BiteFoundry/outlook/blob/master/docs/openapi.yaml)**

### MCP Server (`outlook mcp`)

Exposes **26 Microsoft Outlook tools** over newline-delimited stdio JSON-RPC 2.0: `whoami`, `list_mail_folders`, `list_messages`, `get_message`, `send_mail`, `reply_mail`, `forward_mail`, `update_message`, `delete_message`, `download_attachment`, `search_mail`, `list_events`, `get_event`, `create_event`, `respond_event`, `delete_event`, `list_todo_lists`, `list_tasks`, `create_task`, `complete_task`, `search_contacts`, `update_draft`, `update_event`, `update_task`, `create_draft`, and `send_draft`.

```bash
# Claude Code
claude mcp add outlook -- outlook mcp
```

```json
// Claude Desktop / Cursor / Windsurf MCP config
{
  "mcpServers": {
    "outlook": {
      "command": "outlook",
      "args": ["mcp"]
    }
  }
}
```

Use `outlook mcp --read-only` to hide write tools and reject direct calls to them. Use `--max-output-chars CHARS` to set the truncation threshold (default 120,000 characters). Successful tool results include structured JSON alongside text. Large listings can be shortened as structured JSON, and other oversized results fall back to truncated text.

Full tool schemas, engineering design & client setups: **[docs/MCP.md](https://github.com/BiteFoundry/outlook/blob/master/docs/MCP.md)** · **[docs/design.md](https://github.com/BiteFoundry/outlook/blob/master/docs/design.md)** · **[docs/NPM.md](https://github.com/BiteFoundry/outlook/blob/master/docs/NPM.md)**

## Security & Privacy

- Outlook uses delegated Microsoft Graph permissions. Sign-in tokens are stored in the OS keyring when available, with a local `credentials.json` fallback. Mail, calendar, contacts, and tasks can be cached in a local SQLite database. `outlook doctor` shows the paths in use. [Authentication and configuration](https://github.com/BiteFoundry/outlook/blob/master/docs/NPM.md)
- MCP tools can return mailbox and workspace data to the connected client. Use `--read-only` for clients that only need to read, and pass `offline: true` to supported tools to read from the local cache. Outlook's HTTP server binds to loopback by default. [HTTP API security](https://github.com/BiteFoundry/outlook/blob/master/docs/API.md#security)

### Verifying Release Binaries

Download the release asset and its matching `SHA256SUMS.txt` from the same GitHub Release. Current releases publish `SHA256SUMS.txt` and GitHub build-provenance attestations for release archives (`.tar.gz`/`.zip`), standalone Windows x64 `outlook.exe`, and `SHA256SUMS.txt` itself (npm packages also publish with `--provenance`):

```sh
# Verify build provenance for a downloaded archive or outlook.exe (and optionally SHA256SUMS.txt)
gh attestation verify outlook.exe --repo BiteFoundry/outlook
gh attestation verify SHA256SUMS.txt --repo BiteFoundry/outlook

# Verify SHA-256 checksum (confirm your downloaded filename prints "OK")
sha256sum -c SHA256SUMS.txt --ignore-missing
```

Windows executables are not yet Authenticode-signed; verify downloaded binaries with `gh attestation verify` or `SHA256SUMS.txt` before running.

---

## `@bitefoundry` Enterprise Terminal Suite

| Package | Command | Domain | Interfaces |
| --- | --- | --- | --- |
| [`@bitefoundry/teams`](https://github.com/BiteFoundry/teams) | `teams` | Microsoft Teams (Chats, Channels, Threads, Presence) | TUI · CLI · HTTP · MCP |
| **`@bitefoundry/outlook`** *(this repo)* | `outlook` | Microsoft Outlook (Mail, Calendar, To Do, Contacts) | TUI · CLI · HTTP · MCP |
| [`@bitefoundry/onenote`](https://github.com/BiteFoundry/onenote) | `onenote` | Microsoft OneNote (Notebooks, Sections, Pages) | TUI · CLI · HTTP · MCP |
| [`@bitefoundry/sharepoint`](https://github.com/BiteFoundry/sharepoint) | `sharepoint`, `bitefoundry-onedrive` | SharePoint & OneDrive (Sites, Drives, Lists, Files) | TUI · CLI · HTTP · MCP |
| [`@bitefoundry/atlassian`](https://github.com/BiteFoundry/atlassian) | `atlassian`, `confluence`, `conf` | Jira & Confluence (Issues, Boards, Sprints, Wiki) | TUI · CLI · HTTP · MCP |
| [`@bitefoundry/notion`](https://github.com/BiteFoundry/notion) | `notion` | Notion (Pages, Databases, Blocks, Comments) | TUI · CLI · HTTP · MCP |
| [`@bitefoundry/obsidian`](https://github.com/BiteFoundry/obsidian) | `bitefoundry-obsidian` | Obsidian (Local Vaults, Backlinks & Knowledge Graph) | TUI · CLI · HTTP · MCP |
| [`@bitefoundry/gdocs`](https://github.com/BiteFoundry/google) | `gdocs` | Google Docs (Documents) | TUI · CLI · HTTP · MCP |
| [`@bitefoundry/linear`](https://github.com/BiteFoundry/linear) | `linear` | Linear (Issues, Cycles, Projects, Documents) | TUI · CLI · HTTP · MCP |

---

## License & Disclaimer

Licensed under the [MIT License](https://opensource.org/license/mit).

Unofficial terminal client for Microsoft Outlook. Not affiliated with, endorsed by, or sponsored by Microsoft Corporation.
