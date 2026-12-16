# Using Keelson in a chat

Keelson v0.0.17 serves one interactive workspace over the existing MCP connection.
The workspace reads the live contract. Existing installations need no contract edit,
database migration, additional service or AI provider key.

## Connect

1. Upgrade the server and keep its public HTTPS address. Use the exact URL
   shown on Keelson's **Connect** page, such as `https://example.org/mcp`.
   See [Remote access](remote-access.md) if the server is on your computer.
2. Add the URL as a [custom Claude connector](https://claude.com/docs/connectors/custom/add-unlisted)
   or [connect it in ChatGPT](https://developers.openai.com/apps-sdk/deploy/connect-chatgpt/).
   Each host manages its own connections. Sign in with your Keelson account
   and grant record access. Workspace and plan settings may restrict custom
   connectors, interactive results or writes.
3. If already connected, start a new conversation. If the host has cached
   the old tools, refresh connector metadata where available, or reconnect.
   Allow the host to display the app if prompted.

Ask “Open my Keelson workspace”, “Show my opportunities on a board” or
“Open a new expense claim”. The model can use `open_workspace` to open the
requested screen directly. Opening a screen alone never saves a change.
Clients that only support text can still use the ordinary data tools.

## Quick answers and the workspace

| MCP tool | What opens |
| --- | --- |
| `list_records` | Table or phone list, page search, paging and record details. Ask for `labels: true` for linked names. |
| `search_records` | Matches across readable entities. |
| `get_record` | Record details and eligible single-field edits. |
| `my_pending_approvals` | Pending decisions and review with supported decision inputs. |
| `run_view` | Named summary with group drill-down or a calendar agenda. |
| `summarize` | Ad hoc grouped results and count comparisons. |
| `open_workspace` | The shared Thin UI screens inside the chat. |

Select **Workspace** on a quick answer to continue working in the same frame.
Quick search filters the current page. Search in the full record list queries
the server. Use the top selector to switch entities and open other screens.
The theme and language controls affect this frame. English, Bahasa Melayu
and Simplified Chinese use the same UI dictionaries and template translations
as Keelson.

### Open a screen directly

```json
{"name":"open_workspace","arguments":{"page":"records","entity":"Deal","layout":"board"}}
```

Use the entity and view names in the current contract. For `records`, supply
an optional `id` to open a record, or `q` for list search. Use `new` with an
entity to fill in a form. Other pages are `overview`, `summaries`, `calendar`
(with an optional `view` and ISO date `at`), `approvals`, `notifications`,
`files` and `downloads`.

- **Lists** support automatic layout, table and cards. Board groups the
  displayed page by lifecycle stage or the first enum. Timeline groups it by
  the first date or datetime field. Open a card to make an allowed move.
- **Edit grid** supports a single cell or one change to selected rows. Review
  the old and new values before saving. The batch is atomic and versioned.
  Use the record form for references, files, rich text and workflow fields.
- **Records** use the shared forms for creation, edits, linked records, line
  items, workflow inputs, approvals, merge previews and deletion. Duplicate
  opens an unsaved form. Check the defaults and fill in unique and generated
  details as needed. Children, attachments and history stay on the original.
- **Reports and files** use authorized views and named exports. Background
  jobs require a native server and a signed-in user whose session matches
  the account's scope and data permissions. API keys and restricted sessions
  cannot acquire the account's background privileges. Use **Downloads** to
  refresh status, download, cancel or retry. Ready notifications depend on
  the export definition.

### Host limits

The host must support MCP Apps and follow-up tool calls. A host can require
approval for a call, restrict writes, limit message sizes or disable file
transfer. File saving uses `ui/download-file`. The MCP file and document tools
return metadata only above 5 MiB. PDF preview also requires a secure context
and a host that allows the bundled viewer modules and worker. For larger
files, native printing or an unsupported host action, open Keelson directly.
Administration, credentials, connector setup, contract approval, camera and
device push settings stay in Keelson.

Refresh after switching accounts or changing the contract. After a timeout,
check the latest server state before retrying. The server rechecks access,
workflow rules and submitted versions. Host consent rules still govern direct
model calls. Consider which workspace data your chat provider can process.

## Implementation and verification

The server links tools to one versioned `ui://` resource through
`_meta.ui.resourceUri`. The resource is static across contracts. It includes
the CSS and marked JavaScript sections in [the Thin UI](../ui/index.html).
Keep the `mcp-shared:start` and `mcp-shared:end` markers around complete
components. The [adapter](../crates/keelson-core/src/mcp/embedded.js) handles
in-frame routing, local preferences and host transport. The frame receives
no Keelson credentials and makes no direct network calls.

The ordinary record tools handle writes. App-only screen tools use a fixed
list of permitted operations and the same server-side checks as the Thin UI.
App-only visibility is a presentation hint, never an authorization check.
PDF.js is loaded on demand and both modules are checked against the SHA-256
digests of the vendored files.

Run `cargo test --workspace` and `node --test ui/*.test.cjs`. After
`cargo build --workspace`, run `python3 scripts/smoke.py target/debug/keelson`
and the [browser test](../scripts/mcp-apps-smoke.py). The browser test runs
the official MCP Apps AppBridge and Chromium against every bundled template.
It exercises CRM, HR and distribution workflows, checks navigation in the
other templates and emulates the host's file-save callback. Verify the
connector separately in the actual chat host.
