//! MCP tool JSON Schema catalog definitions (24 Microsoft Outlook tools) using [`bitefoundry_mcp`].

use bitefoundry_mcp::{McpToolDef, ToolAnnotations};
use serde_json::{json, Value};

fn read_tool(
    name: &str,
    title: &str,
    open_world: bool,
    description: &str,
    input_schema: Value,
) -> McpToolDef {
    McpToolDef::new(
        name,
        description,
        input_schema,
        ToolAnnotations::read_only()
            .with_title(title)
            .with_idempotent(true)
            .with_open_world(open_world),
    )
}

fn write_tool(
    name: &str,
    title: &str,
    idempotent: bool,
    description: &str,
    input_schema: Value,
) -> McpToolDef {
    McpToolDef::new(
        name,
        description,
        input_schema,
        ToolAnnotations::write()
            .with_title(title)
            .with_idempotent(idempotent)
            .with_open_world(true),
    )
}

fn destructive_tool(name: &str, title: &str, description: &str, input_schema: Value) -> McpToolDef {
    McpToolDef::destructive(name, description, input_schema).with_annotations(
        ToolAnnotations::destructive()
            .with_title(title)
            .with_idempotent(true)
            .with_open_world(true),
    )
}

fn account_tools() -> Vec<McpToolDef> {
    vec![read_tool(
        "whoami",
        "Get Current User Info",
        false,
        "Display the signed-in Microsoft 365 user identity, token expiry, OAuth scopes, and auth source (outlook-cli vs shared teams-cli). Reads local token state only with no Microsoft Graph request. Returns { authenticated, auth_source, user_id, display_name, email, client_id, tenant_id, auth_mode, expires_at, expired, scopes, roles }.",
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    )]
}

fn mail_read_tools() -> Vec<McpToolDef> {
    vec![
        read_tool(
            "list_mail_folders",
            "List Mail Folders",
            true,
            "List Outlook mail folders with unread and total item counts; call this first to discover folder names or IDs for list_messages, search_mail, or update_message. Graph cost: 1 request plus 1 batch per folder nesting level, skipped while the cache is younger than OUTLOOK_CLI_CACHE_SECS (default 60) or when offline: true. Returns { folders, returned, has_more, next_cursor }.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of folders to return (1-200, default 50)." },
                    "cursor": { "type": "string", "description": "Opaque next_cursor from a previous response" },
                    "refresh": { "type": "boolean", "description": "Force a full folder-tree fetch even when the cache is fresh. Use only when a folder is missing." },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_messages",
            "List Mail Messages",
            true,
            "List emails in a mail folder (accepts folder ID, display name/prefix from list_mail_folders, or well-known alias such as 'inbox', 'sent', 'drafts', 'archive', 'trash', 'junk'); use returned message IDs with get_message, reply_mail, or update_message. Usually 1-2 Graph requests: the first call on a large folder syncs at most 40 pages (sync_complete: false until done), unread/flagged/focused filters scan at most 20 pages, a folder fully synced within OUTLOOK_CLI_CACHE_SECS (default 60) is read from the cache, and offline: true reads the cache only. Returns compact { folder, messages, returned, has_more, next_cursor } (plus omitted/hint when compact).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "folder": { "type": "string", "description": "Folder name, alias, or ID (default 'inbox')" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of messages to return (1-200, default 25)." },
                    "cursor": { "type": "string", "description": "Opaque next_cursor from a previous response" },
                    "unread": { "type": "boolean", "description": "If true, return only unread messages." },
                    "flagged": { "type": "boolean", "description": "If true, return only flagged messages." },
                    "focused": { "type": "boolean", "description": "If true, return only Focused Inbox messages." },
                    "compact": { "type": "boolean", "description": "Default true. Set false for every cached field (no attachment bytes)" },
                    "refresh": { "type": "boolean", "description": "Fetch from Graph even when the cached folder is fresh." },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                }
            }),
        ),
        read_tool(
            "get_message",
            "Get Mail Message",
            true,
            "Read an email by ID (get message_id from list_messages or search_mail). Compact by default; pass fields: [...] for selective field projection (e.g. ['cc', 'bcc', 'categories', 'attachments']) without pulling full HTML, or compact: false for HTML and attachment metadata; 1 Graph request unless offline (plus 1 write request when mark_read: true changes read state). Returns { message } (or { message, fields, missing_fields? } when fields is set).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "message_id": { "type": "string", "description": "Message ID from list_messages or search_mail." },
                    "mark_read": { "type": "boolean", "description": "If true, mark the message as read online (default false). Requires the server to run without --read-only." },
                    "compact": { "type": "boolean", "description": "Default true. Set false for HTML and attachment metadata (no attachment bytes)" },
                    "fields": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional selective field projection (e.g. ['cc', 'bcc', 'categories', 'attachments']) returning only matched fields plus missing_fields if unrecognized."
                    },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                },
                "required": ["message_id"]
            }),
        ),
    ]
}

fn mail_action_tools() -> Vec<McpToolDef> {
    vec![
        write_tool(
            "send_mail",
            "Send Mail",
            false,
            "Compose and immediately send a new email with a Markdown body and optional local file attachments (use search_contacts first if you need recipient email addresses). Writes to Microsoft Graph with an irreversible external side effect notifying all recipients; attachments over 3 MiB are uploaded in chunks across multiple requests. Returns { ok, to, subject }.",
            json!({
                "type": "object",
                "properties": {
                    "to": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "Array of recipient email addresses (at least one required)." },
                    "subject": { "type": "string", "description": "Subject line of the outgoing email." },
                    "body": { "type": "string", "description": "Markdown body" },
                    "cc": { "type": "array", "items": { "type": "string" }, "description": "Optional array of CC recipient email addresses." },
                    "bcc": { "type": "array", "items": { "type": "string" }, "description": "Optional array of BCC recipient email addresses." },
                    "importance": { "type": "string", "enum": ["low", "normal", "high"], "description": "Message priority level: low, normal, or high." },
                    "attachments": { "type": "array", "items": { "type": "string" }, "description": "Optional array of local file paths to attach." },
                    "save_to_sent_items": { "type": "boolean", "description": "Save a copy in Sent Items (default true)." }
                },
                "required": ["to", "subject", "body"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "reply_mail",
            "Reply to Mail",
            false,
            "Reply (or reply all) to an existing email using Markdown (get message_id from list_messages or search_mail). Sends immediately via Microsoft Graph as an irreversible external side effect without creating a draft. Returns { ok, message_id, reply_all }.",
            json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string", "description": "Message ID to reply to, from list_messages or search_mail." },
                    "body": { "type": "string", "description": "Reply body content formatted in Markdown." },
                    "reply_all": { "type": "boolean", "description": "If true, reply to all recipients instead of sender only (default false)." }
                },
                "required": ["message_id", "body"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "forward_mail",
            "Forward Mail",
            false,
            "Forward an existing email (including the original message and attachments) to one or more recipients (get message_id from list_messages or search_mail, and recipient addresses from search_contacts). Sends immediately via Microsoft Graph as an irreversible external side effect without creating a draft. Returns { ok, message_id, to }.",
            json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string", "description": "Message ID to forward, from list_messages or search_mail." },
                    "to": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "Array of recipient email addresses (at least one required)." },
                    "comment": { "type": "string", "description": "Optional Markdown note prepended above the forwarded message." }
                },
                "required": ["message_id", "to"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "update_message",
            "Update Mail Message",
            false,
            "Update an email's read state, flag status, or move it to another folder (get message_id from list_messages or search_mail, and folder IDs/names from list_mail_folders; use update_draft to edit a draft's subject or body). Updates Microsoft Graph and the local SQLite cache; moving a message may change its message_id. Returns { ok, message_id, is_read, flagged, moved }.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "message_id": { "type": "string", "description": "Message ID to update, from list_messages or search_mail." },
                    "is_read": { "type": "boolean", "description": "Set true to mark read or false to mark unread." },
                    "flagged": { "type": "boolean", "description": "Set true to flag or false to clear the flag." },
                    "destination_folder": { "type": "string", "description": "Target folder name, alias (e.g. 'archive'), or ID" },
                    "destination_folder_id": { "type": "string", "description": "Alias for destination_folder" },
                    "move_to_folder": { "type": "string", "description": "Alias for destination_folder" },
                    "compact": { "type": "boolean", "description": "Default true. Set false to include full moved message fields (no attachment bytes)" }
                },
                "required": ["message_id"]
            }),
        ),
        destructive_tool(
            "delete_message",
            "Delete Mail Message",
            "Destructive: delete an email message from Outlook and the local SQLite cache (get message_id from list_messages or search_mail). Requires literal confirm: true or the call is rejected before contacting Microsoft Graph. Returns { ok, message_id }.",
            json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string", "description": "Message ID to delete, from list_messages or search_mail." },
                    "confirm": { "type": "boolean", "description": "Must be literal boolean true" }
                },
                "required": ["message_id", "confirm"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "download_attachment",
            "Download Mail Attachment",
            true,
            "Download an Outlook email attachment or inline screenshot to local disk so multimodal AI agents can read media directly (get message_id and attachment metadata from get_message). Fetches full attachment bytes via Microsoft Graph requests unless offline: true reads cached bytes from SQLite; writes a file to output_dir (or configured download_dir). Returns { ok, path, file_name, mime_type, size_bytes, is_image }.",
            json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string", "description": "Outlook message ID" },
                    "attachment_index": { "type": "integer", "minimum": 0, "description": "0-based attachment index (defaults to first image or first attachment)" },
                    "attachment": { "type": "string", "description": "Attachment ID, filename, or 0-based index" },
                    "output_dir": { "type": "string", "description": "Target directory on disk (defaults to configured download_dir)" },
                    "offline": { "type": "boolean", "description": "Read cached message metadata/inline bytes from SQLite without Graph API call" }
                },
                "required": ["message_id"],
                "additionalProperties": false
            }),
        ),
        read_tool(
            "search_mail",
            "Search Mail",
            true,
            "Search emails locally via SQLite FTS5 (offline: true, no Graph request) or remotely via Microsoft Graph KQL $search (use list_mail_folders to find folder filters, and get_message to inspect full hits). Remote search costs 1 Graph request per page and is rate-limited by Exchange; prefer offline: true for mail that is already synced. Returns { query, messages, returned, has_more, next_cursor } online (with omitted/hint when compact) or { query, hits } offline.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "query": { "type": "string", "description": "Search query string (Graph KQL online, or FTS5 terms offline)." },
                    "folder": { "type": "string", "description": "Optional folder name, alias, or ID to restrict search." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of matching messages to return (1-200, default 25)." },
                    "cursor": { "type": "string", "description": "Opaque next_cursor from a previous remote search response" },
                    "compact": { "type": "boolean", "description": "Default true. Set false for full message fields in online results (no attachment bytes)" },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                },
                "required": ["query"]
            }),
        ),
    ]
}

fn calendar_tools() -> Vec<McpToolDef> {
    vec![
        read_tool(
            "list_events",
            "List Calendar Events",
            true,
            "List calendar events within a date/time window (defaults to the next 7 days); use returned event IDs with get_event, update_event, respond_event, or delete_event. Compact by default (omits body_html and recurrence, listed in omitted.fields); costs 1 Graph request per 100 events online or reads the local SQLite cache only when offline: true. Returns { start, end, events, returned, has_more }.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "from": { "type": "string", "description": "Start ISO-8601 or YYYY-MM-DD" },
                    "start": { "type": "string", "description": "Alias for from" },
                    "to": { "type": "string", "description": "End ISO-8601 or YYYY-MM-DD" },
                    "end": { "type": "string", "description": "Alias for to" },
                    "days": { "type": "integer", "minimum": 1, "maximum": 365, "description": "Number of days from start when to/end is omitted (1-365, default 7)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of events to return (1-200, default 50)." },
                    "compact": { "type": "boolean", "description": "Default true. Set false to include body_html and recurrence on each event" },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                }
            }),
        ),
        read_tool(
            "get_event",
            "Get Calendar Event",
            true,
            "Read a calendar event by ID (get event_id from list_events). Compact by default (omits body_html); pass fields: [...] for selective field projection (e.g. ['attendees', 'body_plain', 'recurrence', 'categories']) or compact: false for all fields; costs 1 Graph request online or reads the local cache when offline: true. Returns { event } (or { event, fields, missing_fields? } when fields is set).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "event_id": { "type": "string", "description": "Calendar event ID from list_events." },
                    "compact": { "type": "boolean", "description": "Default true. Set false to include body_html and all fields" },
                    "fields": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional selective field projection (e.g. ['attendees', 'body_plain', 'recurrence', 'categories']) returning only matched fields plus missing_fields if unrecognized."
                    },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                },
                "required": ["event_id"]
            }),
        ),
        write_tool(
            "create_event",
            "Create Calendar Event",
            false,
            "Create a new Outlook calendar event (optionally as an online Teams meeting) using RFC3339 instants, wall-clock dates, or YYYY-MM-DD all-day dates (use search_contacts first for attendee emails). Writes to Microsoft Graph, caches the event locally, and sends calendar invitations to all listed attendees. Returns { ok, event }.",
            json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string", "description": "Title or subject of the calendar event." },
                    "start": { "type": "string", "description": "RFC3339 instant, wall clock 'YYYY-MM-DD HH:MM' (machine zone, or time_zone when given), or 'YYYY-MM-DD' when is_all_day." },
                    "end": { "type": "string", "description": "Same form as start. For all-day events the end date is exclusive (next day for a one-day event)." },
                    "time_zone": { "type": "string", "description": "IANA or Windows zone. Wall-clock start/end are read in this zone; RFC3339 values stay exact instants in UTC." },
                    "is_all_day": { "type": "boolean", "description": "All-day event: start and end must be 'YYYY-MM-DD'." },
                    "location": { "type": "string", "description": "Optional meeting location or room name." },
                    "body": { "type": "string", "description": "Optional event description or agenda in Markdown." },
                    "attendees": { "type": "array", "items": { "type": "string" }, "description": "Optional array of attendee email addresses to invite." },
                    "is_online_meeting": { "type": "boolean", "description": "If true, attach a Microsoft Teams meeting link (default false)." }
                },
                "required": ["subject", "start", "end"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "respond_event",
            "Respond to Calendar Event",
            true,
            "Respond (accept, tentative, or decline) to a calendar event invitation (get event_id from list_events). Calls Microsoft Graph to send your RSVP response and optional comment to the organizer and updates the local SQLite cache. Returns { ok, event_id, response }.",
            json!({
                "type": "object",
                "properties": {
                    "event_id": { "type": "string", "description": "Calendar event ID from list_events." },
                    "response": { "type": "string", "enum": ["accept", "tentative", "decline"], "description": "RSVP decision: accept, tentative, or decline." },
                    "comment": { "type": "string", "description": "Optional plain-text note sent to the organizer with your RSVP." }
                },
                "required": ["event_id", "response"],
                "additionalProperties": false
            }),
        ),
        destructive_tool(
            "delete_event",
            "Delete Calendar Event",
            "Destructive: delete a calendar event from Outlook and the local SQLite cache (get event_id from list_events); cancels and notifies attendees if you are the organizer. Requires literal confirm: true or the call is rejected before contacting Microsoft Graph. Returns { ok, event_id }.",
            json!({
                "type": "object",
                "properties": {
                    "event_id": { "type": "string", "description": "Calendar event ID to delete, from list_events." },
                    "confirm": { "type": "boolean", "description": "Must be literal boolean true" }
                },
                "required": ["event_id", "confirm"],
                "additionalProperties": false
            }),
        ),
    ]
}

fn task_tools() -> Vec<McpToolDef> {
    vec![
        read_tool(
            "list_todo_lists",
            "List To Do Lists",
            true,
            "List Microsoft To Do task lists; call this first to discover list names or IDs for list_tasks, create_task, update_task, and complete_task. Graph cost: 1 request per page of lists, skipped while the cache is younger than OUTLOOK_CLI_CACHE_SECS (default 60) or when offline: true. Returns { lists, returned, has_more, next_cursor }.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of task lists to return (1-200, default 50)." },
                    "cursor": { "type": "string", "description": "Opaque next_cursor from a previous response" },
                    "refresh": { "type": "boolean", "description": "Force a refetch even when the cache is fresh." },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_tasks",
            "List To Do Tasks",
            true,
            "List tasks in a Microsoft To Do list (accepts list name, 'tasks'/'defaultList', or ID from list_todo_lists); use returned task IDs with update_task or complete_task. Costs 1 Graph request per 100 tasks online and updates the local SQLite cache, or reads the cache only when offline: true. Returns { list, list_id, tasks, returned, has_more }.",
            json!({
                "type": "object",
                "properties": {
                    "list": { "type": "string", "description": "To Do list name, alias ('tasks'), or ID from list_todo_lists (default 'tasks')." },
                    "include_completed": { "type": "boolean", "description": "If true, include completed tasks in results (default false)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of tasks to return (1-200, default 50)." },
                    "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "create_task",
            "Create To Do Task",
            false,
            "Create a new task in a Microsoft To Do list (defaults to 'tasks'; call list_todo_lists first to discover custom list names or IDs). Writes a new task to Microsoft Graph and caches it in local SQLite (non-idempotent: repeated calls create duplicate tasks). Returns { ok, task }.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Title of the new To Do task." },
                    "list": { "type": "string", "description": "Target To Do list name, alias, or ID from list_todo_lists (default 'tasks')." },
                    "notes": { "type": "string", "description": "Optional plain-text notes or body for the task." },
                    "body": { "type": "string", "description": "Alias for notes." },
                    "due": { "type": "string", "description": "YYYY-MM-DD or ISO-8601" },
                    "due_date_iso": { "type": "string", "description": "Alias for due." },
                    "importance": { "type": "string", "enum": ["low", "normal", "high"], "description": "Task priority level: low, normal, or high." }
                },
                "required": ["title"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "complete_task",
            "Complete or Reopen To Do Task",
            true,
            "Mark a Microsoft To Do task completed (or reopen it with completed: false); call list_tasks first for task_id and list_todo_lists for list names/IDs. Updates the task status via Microsoft Graph and persists the change to the local SQLite cache. Returns { ok, task }.",
            json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Task ID to update, from list_tasks." },
                    "list": { "type": "string", "description": "Target To Do list name, alias, or ID from list_todo_lists (default 'tasks')." },
                    "completed": { "type": "boolean", "description": "Set true to complete or false to reopen (default true)." }
                },
                "required": ["task_id"],
                "additionalProperties": false
            }),
        ),
    ]
}

fn contact_tools() -> Vec<McpToolDef> {
    vec![read_tool(
        "search_contacts",
        "Search Contacts",
        true,
        "List or search personal Outlook contacts and the Microsoft Entra organization directory to look up email addresses before send_mail, forward_mail, or create_event. An online query reads personal contacts and the organization directory (2-3 Graph requests) and caches results; offline: true searches the local SQLite cache with no Graph request. Returns { contacts, directory }.",
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Optional name or email search string; omit to list personal contacts." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of contacts to return (1-200, default 25)." },
                "offline": { "type": "boolean", "description": "Read the local cache only; no Graph request." }
            },
            "additionalProperties": false
        }),
    )]
}

fn update_tools() -> Vec<McpToolDef> {
    vec![
        write_tool(
            "update_draft",
            "Update Mail Draft",
            true,
            "Edit the subject and/or body of an existing Outlook draft only (not sent or received mail; get draft message_id from list_messages with folder: 'drafts'). Patches the draft via Microsoft Graph and refreshes the local SQLite cache; supply either Markdown body (preserves reply/forward quote) or raw body_html. Returns { ok, message_id, etag?, quote_preserved? }.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["message_id"],
                "properties": {
                    "message_id": { "type": "string", "description": "Draft message ID from list_messages in the drafts folder." },
                    "subject": { "type": "string", "description": "Replacement subject line for the draft." },
                    "body": { "type": "string", "description": "Replacement body in Markdown" },
                    "body_html": { "type": "string", "description": "Replacement body in HTML" },
                    "if_match": { "type": "string", "description": "etag from get_message, sent verbatim as If-Match. Where Graph enforces it, an item changed since that read fails with precondition_failed (412) and is not written." }
                }
            }),
        ),
        write_tool(
            "update_event",
            "Update Calendar Event",
            true,
            "Edit the subject, start/end times, location, and/or body of an existing calendar event (get event_id from list_events; leaves attendees and recurrence unchanged, and keeps an online meeting's join block when the body changes). Patches the event via Microsoft Graph, notifies invited attendees of changes, and updates the local SQLite cache. Returns { ok, event }.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["event_id"],
                "properties": {
                    "event_id": { "type": "string", "description": "Calendar event ID to edit, from list_events." },
                    "subject": { "type": "string", "description": "Replacement title or subject for the event." },
                    "start": { "type": "string", "description": "RFC3339 instant, wall-clock time in the event's zone, or all-day date" },
                    "end": { "type": "string", "description": "RFC3339 instant, wall-clock time in the event's zone, or exclusive all-day end date" },
                    "location": { "type": "string", "description": "Replacement location display name." },
                    "body": { "type": "string", "description": "Replacement body in Markdown" },
                    "body_html": { "type": "string", "description": "Replacement body in HTML" },
                    "if_match": { "type": "string", "description": "etag from get_event, sent verbatim as If-Match. Where Graph enforces it, an item changed since that read fails with precondition_failed (412) and is not written." }
                }
            }),
        ),
        write_tool(
            "update_task",
            "Update To Do Task",
            true,
            "Edit the title and/or due date of an existing Microsoft To Do task (get task_id from list_tasks and list names/IDs from list_todo_lists; leaves body and checklist unchanged). Patches the task via Microsoft Graph and updates the local SQLite cache. Returns { ok, task }.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["task_id"],
                "properties": {
                    "task_id": { "type": "string", "description": "Task ID to edit, from list_tasks." },
                    "list": { "type": "string", "description": "To Do list name, alias, or ID (default tasks)" },
                    "title": { "type": "string", "description": "Replacement title for the To Do task." },
                    "due": { "type": "string", "description": "YYYY-MM-DD at midnight UTC, or RFC3339" },
                    "if_match": { "type": "string", "description": "etag from list_tasks with refresh: true, sent verbatim as If-Match. Where Graph enforces it, an item changed since that read fails with precondition_failed (412) and is not written." }
                }
            }),
        ),
    ]
}

fn draft_tools() -> Vec<McpToolDef> {
    vec![
        write_tool(
            "create_draft",
            "Create Mail Draft",
            false,
            "Save a new email as an Outlook draft without sending it (same fields as send_mail except save_to_sent_items). Writes 1 Microsoft Graph request (plus chunked uploads for attachments over 3 MiB) and caches the draft locally. Returns { ok, message_id, etag, subject }; pass message_id to update_draft or send_draft.",
            json!({
                "type": "object",
                "properties": {
                    "to": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "Array of recipient email addresses (at least one required)." },
                    "subject": { "type": "string", "description": "Subject line of the draft." },
                    "body": { "type": "string", "description": "Markdown body" },
                    "cc": { "type": "array", "items": { "type": "string" }, "description": "Optional array of CC recipient email addresses." },
                    "bcc": { "type": "array", "items": { "type": "string" }, "description": "Optional array of BCC recipient email addresses." },
                    "importance": { "type": "string", "enum": ["low", "normal", "high"], "description": "Message priority level: low, normal, or high." },
                    "attachments": { "type": "array", "items": { "type": "string" }, "description": "Optional array of local file paths to attach." }
                },
                "required": ["to", "subject", "body"],
                "additionalProperties": false
            }),
        ),
        write_tool(
            "send_draft",
            "Send Mail Draft",
            false,
            "Send an existing Outlook draft (message_id from create_draft, or list_messages with folder: 'drafts'). One Microsoft Graph request with an irreversible external side effect notifying all recipients; a send Graph did not confirm is reported, never repeated. Returns { ok, message_id }.",
            json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string", "description": "Draft message ID from create_draft or list_messages." }
                },
                "required": ["message_id"],
                "additionalProperties": false
            }),
        ),
    ]
}

pub(super) fn tool_defs() -> Vec<McpToolDef> {
    let mut defs = Vec::with_capacity(26);
    defs.extend(account_tools());
    defs.extend(mail_read_tools());
    defs.extend(mail_action_tools());
    defs.extend(calendar_tools());
    defs.extend(task_tools());
    defs.extend(contact_tools());
    defs.extend(update_tools());
    defs.extend(draft_tools());
    defs
}

pub fn tool_catalog() -> Vec<Value> {
    bitefoundry_mcp::tool_catalog(&tool_defs(), false)
}
