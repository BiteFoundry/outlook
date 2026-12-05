# `outlook` MCP Server

`outlook mcp` (alias `mcp-server`) runs a [Model Context Protocol](https://modelcontextprotocol.io/) server over **stdio** using newline-delimited JSON-RPC 2.0. It exposes pure **Microsoft Outlook** capabilities (**Mail**, **Calendar**, **Microsoft To Do**, and **Contacts & Entra Directory**) to MCP-capable agents such as Claude Desktop, Claude Code, and OpenAI Codex.

## Requirements

1. Install or build the `outlook` binary:
   ```bash
   npm install -g @bitefoundry/outlook
   # or from source:
   cargo build --release
   ```
2. Authenticate once (the MCP server never prompts interactively on stdin):
   ```bash
   outlook login
   ```
   Or configure `OUTLOOK_ACCESS_TOKEN` / `OUTLOOK_TOKEN_FILE` (+ optional `OUTLOOK_TOKEN_REFRESH_CMD`), or rely on the automatic M365 shared-session bootstrap from `teams-cli` / `TEAMS_TOKEN_FILE` (`OUTLOOK_SHARE_M365_AUTH=true`).
3. Ensure `outlook` (e.g. `target/release/outlook.exe` on Windows or on `PATH`) is accessible to your MCP host.

## Starting manually

```bash
outlook mcp          # stdio: one JSON-RPC 2.0 object per line
outlook mcp-server   # alias
```

`stdout` is strictly reserved for single-line JSON-RPC 2.0 responses; diagnostics and startup warnings are written to `stderr` only.

### Streamable HTTP (`outlook serve`)

`outlook serve` also answers MCP at `POST /mcp`, behind the same Bearer key as the REST API ([API.md](API.md#starting-the-server)). It is read-only unless started with `--mcp-allow-write`: write tools are hidden and rejected, and `get_message` with `mark_read: true` counts as a write. `--mcp-max-output-chars` sets its truncation threshold (default 32,000 characters; stdio keeps 120,000). A remote client cannot name files on the server host: `attachments` on `send_mail`/`create_draft` and `output_dir` on `download_attachment` are rejected, and `download_attachment` saves into the configured download directory and returns `path` as the file name there.

## Client configuration

### Claude Desktop

`claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "outlook": {
      "command": "outlook",
      "args": ["mcp"]
    }
  }
}
```

On Windows with an explicit executable path:

```json
{
  "mcpServers": {
    "outlook": {
      "command": "C:\\Users\\me\\source\\outlook\\target\\release\\outlook.exe",
      "args": ["mcp"]
    }
  }
}
```

### Claude Code

```bash
claude mcp add outlook -- outlook mcp
# or with an explicit binary path:
claude mcp add outlook -- C:\Users\me\source\outlook\target\release\outlook.exe mcp
```

### OpenAI Codex

`~/.codex/config.toml`:

```toml
[mcp_servers.outlook]
command = "outlook"
args = ["mcp"]
```

## Protocol

- **Transport**: JSON-RPC 2.0 over stdio, **newline-delimited JSON** (one JSON object per line, no `Content-Length` headers; maximum `8 MiB` per request line).
- **Supported `protocolVersion`s**: `2024-11-05`, `2025-03-26`, `2025-06-18` (unknown versions fall back to `2025-06-18`).
- **`serverInfo`**: The server name is `outlook` and the version matches `CARGO_PKG_VERSION`.
- **Startup**: `initialize` responds immediately; on an empty cache, initial mail folder bootstrap runs asynchronously in the background.
- **Notifications**: requests without `id` or methods starting with `notifications/` (such as `notifications/initialized`) emit no response.
- **`ping`**: returns `{}`.
- **Error codes**: `-32700` parse error, `-32600` invalid JSON-RPC envelope (or oversized line > `8 MiB`), `-32601` method not found.
- **`tools/call`**: returns `{ "content": [{ "type": "text", "text": "<pretty JSON>" }], "isError": false }` on success, or `"isError": true` with an error message (including JWT `scp`/`roles` permission diagnostics on `403`) on validation/Graph failures.

## Microsoft Outlook Tools (26)

Mail `folder` arguments accept a canonical folder ID, display name/prefix, or well-known alias (`inbox`, `sent`, `drafts`, `archive`, `trash`, `junk`). To Do `list` arguments accept a list ID, display name, or `'tasks'` / `'defaultList'`.

| # | Tool | Domain | Arguments | Returns |
| --- | --- | --- | --- | --- |
| 1 | `whoami` | Auth | *(none)* | `{ "authenticated": bool, "user_id": ..., "email": ..., "auth_mode": ..., "auth_source": ..., "scopes": [...] }` |
| 2 | `list_mail_folders` | Mail | `limit?` (1..200, default 50), `cursor?`, `refresh?` (bool), `offline?` (bool) | `{ "folders": [...], "returned": n, "has_more": bool, "next_cursor": string\|null }`, plus `warnings` when Graph could not list the whole folder tree (cached folders fill the gaps) |
| 3 | `list_messages` | Mail | `folder?` (default `'inbox'`), `limit?` (1..200), `cursor?`, `unread?`, `flagged?`, `focused?`, `refresh?`, `offline?`, `compact?` (default `true`) | `{ "folder": {...}, "messages": [...], "returned": n, "has_more": bool\|null, "next_cursor": string\|null }`, plus `"sync_complete": false` while a large folder's first sync is still in progress |
| 4 | `get_message` | Mail | `message_id` (exact ID, req), `mark_read?`, `compact?` (default `true`), `fields?`, `offline?` | `{ "message": {...} }` (compact includes `omitted`, `hint`; `fields` returns selective field projection) |
| 5 | `send_mail` | Mail | `to` (`string[]`, req), `subject` (req), `body` (Markdown, req), `cc?`, `bcc?`, `importance?` (`low\|normal\|high`), `attachments?`, `save_to_sent_items?` | `{ "ok": true, "to": [...], "subject": "..." }` |
| 6 | `reply_mail` | Mail | `message_id` (req), `body` (req), `reply_all?` | `{ "ok": true, "message_id": "...", "reply_all": bool }` |
| 7 | `forward_mail` | Mail | `message_id` (req), `to` (`string[]`, req), `comment?` | `{ "ok": true, "message_id": "...", "to": [...] }` |
| 8 | `update_message` | Mail | `message_id` (req), `is_read?`, `flagged?`, `destination_folder?`, `compact?` (default `true`) | `{ "ok": true, "message_id": "...", "is_read": ..., "flagged": ..., "moved": { "id": "...", "folder_id": "..." }\|null }` (`compact: false` returns full public message) |
| 9 | `delete_message` | Mail | `message_id` (req), `confirm` (must be literal `true`) | `{ "ok": true, "message_id": "..." }` |
| 10 | `download_attachment` | Mail | `message_id` (req), `attachment_index?` (>=0), `attachment?` (ID/name/index), `output_dir?`, `offline?` | `{ "ok": true, "message_id": "...", "attachment_id": "...", "path": "...", "file_name": "...", "mime_type": "...", "size_bytes": n, "is_image": bool }` |
| 11 | `search_mail` | Mail | `query` (req), `folder?`, `limit?` (1..200), `cursor?`, `compact?` (default `true`), `offline?` | `{ "query": "...", "hits": [...] }` (offline) or `{ "query": "...", "messages": [...], "returned": n, "has_more": bool, "next_cursor": string\|null }` (online, compact by default, no 100-item cap) |
| 12 | `list_events` | Calendar | `from?` (`ISO-8601\|YYYY-MM-DD`), `to?`, `days?` (1..365), `limit?` (1..200), `compact?` (default `true`), `offline?` | `{ "start": "...", "end": "...", "events": [...], "returned": n, "has_more": bool }` (compact omits `body_html` and `recurrence`) |
| 13 | `get_event` | Calendar | `event_id` (req), `compact?` (default `true`), `fields?`, `offline?` | `{ "event": {...} }` (compact omits `body_html`; `fields` returns selective field projection) |
| 14 | `create_event` | Calendar | `subject` (req), `start` (req), `end` (req), `time_zone?`, `is_all_day?`, `location?`, `body?`, `attendees?`, `is_online_meeting?`. RFC3339 `start`/`end` are exact instants; wall-clock values are read in `time_zone` (machine zone when omitted). With `is_all_day`, both must be `YYYY-MM-DD` and `end` is exclusive. | `{ "ok": true, "event": {...} }` |
| 15 | `respond_event` | Calendar | `event_id` (req), `response` (`accept\|tentative\|decline`, req), `comment?` | `{ "ok": true, "event_id": "...", "response": "..." }` |
| 16 | `delete_event` | Calendar | `event_id` (req), `confirm` (must be literal `true`) | `{ "ok": true, "event_id": "..." }` |
| 17 | `list_todo_lists` | To Do | `limit?` (1..200, default 50), `cursor?`, `refresh?`, `offline?` | `{ "lists": [...], "returned": n, "has_more": bool, "next_cursor": string\|null }` |
| 18 | `list_tasks` | To Do | `list?`, `include_completed?`, `limit?` (1..200), `offline?` | `{ "list": {...}, "list_id": "...", "tasks": [...], "returned": n, "has_more": bool }` |
| 19 | `create_task` | To Do | `title` (req), `list?`, `notes?`, `due?` (`YYYY-MM-DD\|ISO-8601`), `importance?` (`low\|normal\|high`) | `{ "ok": true, "task": {...} }` |
| 20 | `complete_task` | To Do | `task_id` (req), `list?`, `completed?` (default `true`) | `{ "ok": true, "task": {...} }` |
| 21 | `search_contacts` | Contacts | `query?`, `limit?` (1..200), `offline?` | `{ "contacts": [...], "directory": { "status": "ok\|forbidden\|error\|not_queried", "error": string\|null } }` |
| 22 | `update_draft` | Mail | `message_id` (req), `subject?`, `body?` (Markdown), `body_html?` (HTML), `if_match?` | `{ "ok": true, "message_id": "...", "etag": "..." }` |
| 23 | `update_event` | Calendar | `event_id` (req), `subject?`, `start?`, `end?`, `location?`, `body?` (Markdown), `body_html?`, `if_match?` | `{ "ok": true, "event": {...} }` |
| 24 | `update_task` | To Do | `task_id` (req), `list?` (default `'tasks'`), `title?`, `due?`, `if_match?` | `{ "ok": true, "task": {...} }` |
| 25 | `create_draft` | Mail | `to` (`string[]`, req), `subject` (req), `body` (Markdown, req), `cc?`, `bcc?`, `importance?`, `attachments?` | `{ "ok": true, "message_id": "...", "etag": "...", "subject": "..." }` |
| 26 | `send_draft` | Mail | `message_id` (req) | `{ "ok": true, "message_id": "..." }` |

### Graph request cost

Tool descriptions state what a call costs, so an agent can prefer the cache:

- Every `offline` flag: read the local cache only; no Graph request.
- `list_mail_folders`: 1 request plus 1 batch per folder nesting level, skipped while the cache is younger than `OUTLOOK_CLI_CACHE_SECS` (default 60). `refresh`: force a full folder-tree fetch even when the cache is fresh; use only when a folder is missing.
- `list_messages`: usually 1-2 requests. The first call on a large folder syncs at most 40 pages (`sync_complete: false` until done); `unread`/`flagged`/`focused` filters scan at most 20 pages. A folder whose delta sync finished within `OUTLOOK_CLI_CACHE_SECS` is read from the cache (0 requests); `refresh: true` fetches anyway.
- `get_message`: 1 request unless `offline` (plus 1 when `mark_read` changes the state); `compact: false` can be large.
- `send_mail`, `create_draft`: attachments over 3 MiB are uploaded in chunks, which takes several requests.
- `send_draft`: 1 request. A send Graph did not confirm is reported, never repeated.
- `download_attachment`: fetches the full attachment bytes unless `offline` reads them from the cache; time grows with file size.
- `search_mail`: remote search is 1 request per page and is rate-limited by Exchange; prefer `offline: true` (local FTS, no request) for mail that is already synced.
- `list_events`: 1 request per 100 events in the window.
- `get_event`: 1 request unless `offline` reads the local cache.
- `list_todo_lists`: 1 request per page of lists, skipped while the cache is younger than `OUTLOOK_CLI_CACHE_SECS`. `refresh`: force a refetch even when the cache is fresh.
- `list_tasks`: 1 request per 100 tasks unless `offline`.
- `search_contacts`: a query reads personal contacts and the organization directory: 2-3 requests.

### Destructive tool guard (`confirm: true`)

`delete_message` and `delete_event` require `"confirm": true` as a literal JSON boolean. Omitting `confirm`, passing `false`, `"true"`, or `1` is rejected during argument validation before any Graph API call is made.

### Example JSON-RPC session

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"agent","version":"1.0"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_messages","arguments":{"folder":"inbox","unread":true,"limit":20}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"send_mail","arguments":{"to":["alice@contoso.com"],"subject":"Release v0.1.0","body":"Build **passed**!"}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"create_event","arguments":{"subject":"Design Sync","start":"2026-11-20T09:00:00Z","end":"2026-11-20T10:00:00Z","is_online_meeting":true}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"delete_message","arguments":{"message_id":"AAMkAGI2...","confirm":true}}}
```

## Notes and limitations

- `send_mail`/`create_draft` `attachments` paths and `download_attachment` `output_dir` paths are resolved on the host running `outlook mcp`, not on the MCP client; `POST /mcp` rejects them.
- Pass `"offline": true` on read/search tools (`list_mail_folders`, `list_messages`, `get_message`, `search_mail`, `list_events`, `list_todo_lists`, `list_tasks`, `search_contacts`) to query the local SQLite cache (`cache.db`) without network calls.
- `list_messages`, `get_message`, `search_mail` (online), and `list_events` default to `"compact": true` and reject unknown arguments. Pass `"compact": false` to return full cached fields, HTML bodies, and attachment metadata (`content_bytes_b64` is never included; use `download_attachment` to retrieve attachment bytes). `get_message` requires an exact `message_id`; subject and ID-prefix resolution are available only in CLI `outlook read --offline` (online callers should find IDs with `search_mail` first). Compact `get_message` responses include `omitted` (`attachments` is the known count, `0` when the message has no attachments, or `null` when attachment metadata has not been fetched yet; `fields` lists omitted scalar fields) and a follow-up `hint`.
- `next_cursor` is an opaque pagination token valid only for the same tool, `folder`, `query`, and filter combination (`limit` and `compact` may change between pages). Reusing a cursor with a different tool, folder, query, or filter fails before any network call with `invalid cursor: issued for a different command, folder, query or filter`.
- `list_messages` bounds the first sync of a folder to 40 delta pages (about 2,000 messages) per call. When a folder is larger, the response carries `"sync_complete": false`, `messages` still holds the newest messages, and each later call continues the sync where the previous one stopped. The key is absent once the folder is fully synced.
- `update_message` accepts read and flag changes or a destination folder. An unsupported argument such as `subject` fails validation before any write. Use `update_draft` for a draft's subject or body.

## Partial edits

- **Drafts.** `update_draft` checks the message's current draft status in Graph. A subject-only edit preserves the stored HTML and attachments. To replace the body, send either `body` for rendered Markdown or `body_html` for the supplied HTML. The HTML value can include existing CID references that you want to keep. `create_draft` saves a new draft and returns its `message_id`, which `update_draft` and `send_draft` take. [Microsoft Graph message update](https://learn.microsoft.com/en-us/graph/api/message-update?view=graph-rest-1.0)
- **Calendar.** `update_event` sends only the supplied subject, start, end, location, and body. Attendees and recurrence stay out of the PATCH, and a body edit on an online meeting keeps its join block. A wall-clock value such as `2026-11-23T09:00` uses the original zone for that endpoint. An RFC3339 timestamp represents an instant and is converted to UTC. For a recurring event in a non-UTC zone, use wall-clock values to keep the series in its original zone. For all-day events, use `YYYY-MM-DD` in the original zone and provide an exclusive end date. Graph may send meeting updates and can reject occurrences moved across their neighbors. [Microsoft Graph event update](https://learn.microsoft.com/en-us/graph/api/event-update?view=graph-rest-1.0) · [Event time zones](https://learn.microsoft.com/en-us/graph/api/resources/event?view=graph-rest-1.0)
- **To Do.** `update_task` sends only the supplied title and due date. The checklist, body, recurrence, and completion state stay outside the PATCH. A due date of `2026-11-25` means midnight UTC on that date. A due timestamp must be RFC3339 and is converted to UTC. [Microsoft Graph To Do update](https://learn.microsoft.com/en-us/graph/api/todotask-update?view=graph-rest-1.0)
- **Conditional edits.** Mail, event, and task results carry the item's `etag` (Graph `@odata.etag`). `update_draft`, `update_event`, and `update_task` send `if_match` verbatim (a weak `W/"…"` value included) as `If-Match`. Graph v1.0 does not document `If-Match` for these updates: where Graph enforces it, a stale value fails with `precondition_failed` (HTTP 412) and nothing is written; elsewhere the edit is applied.
- `search_mail` with `"offline": false` (default) queries Microsoft Graph KQL `$search` and caches matched messages into SQLite.
