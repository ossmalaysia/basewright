# Using Basewright in a chat

This guide covers the unreleased v0.0.18 changes on the main branch.
Basewright serves one interactive workspace over the existing MCP connection.
The workspace reads the live contract. The server updates its internal user table
automatically. You can use your existing contracts and chat provider without
adding a service or configuring an AI key in Basewright.

## Connect

1. Upgrade the server and keep its public HTTPS address. Use the exact URL
   shown on Basewright's **Connect** page, such as `https://example.org/mcp`.
   See [Remote access](remote-access.md) if the server is on your computer.
2. Add the URL as a [custom Claude connector](https://claude.com/docs/connectors/custom/add-unlisted)
   or [connect it in ChatGPT](https://developers.openai.com/apps-sdk/deploy/connect-chatgpt/).
   Each host manages its own connections. Sign in with your Basewright account
   and grant record access. Workspace and plan settings may restrict custom
   connectors, interactive results or writes.
3. If already connected, start a new conversation. If the host has cached
   the old tools, refresh connector metadata where available, or reconnect.
   Allow the host to display the app if prompted.

Ask “Open my Basewright workspace”, “Show my opportunities on a board” or
“Open a new expense claim”. The model can use `open_workspace` to open the
requested screen directly. Opening a screen alone never saves a change.
Clients that only support text can still use the ordinary data tools.

## Quick answers and the workspace

The model chooses between a plain answer and a card. The read tools
(`list_records`, `get_record`, `summarize` and the others below) return data
only and never open a card. To show one, the model calls `show_card` with the
read tool and its arguments:

```json
{"name":"show_card","arguments":{"tool":"list_records","arguments":{"entity":"Deal","labels":true}}}
```

The result has the same data, so the model needs no second call. Say “show me
my deals in a card” or “just tell me, no card” to decide yourself. After
upgrading from 0.0.25 or earlier, refresh the connector's tools: a host that
kept the old tool list still opens a card for every read.

| `show_card` with | What opens |
| --- | --- |
| `list_records` | Table or phone list, page search, paging and record details. Ask for `labels: true` for linked names. |
| `search_records` | Matches across readable entities. |
| `get_record` | Record details and eligible single-field edits. |
| `my_pending_approvals` | Pending decisions and review with supported decision inputs. |
| `run_view` | Interactive charts and dashboards with record drill-down, summary tables or a calendar agenda. Read-only hosts show a list. |
| `summarize` | Group by dates or a linked field and calculate totals, averages, ranges and ratios. |

`open_workspace` is a separate tool. It opens the shared Thin UI screens inside
the chat.

Select **Workspace** on a quick answer to continue working in the same frame.
Quick cards show 5 rows on a phone and 8 otherwise. **Next page** steps
through loaded rows, then asks the server for more. The filter searches all
loaded records. When more records are on the server, the filter shows how
many records match and how many are loaded. Search in the full record list
queries the server.
Record details show up to six lines per value, with **Show all** and **Show less** for longer values.
Long approvals and confirmations show buttons above and below the values.
Use the top selector to switch screens. Panels at least 1,000 pixels wide
also show the Thin UI sidebar. English, Bahasa Melayu and
Simplified Chinese use the Thin UI dictionaries and template translations.
Language changes apply to the current panel.

### Remember your theme

Open the sun or moon menu. **Follow chat** is the default and follows
changes to the host theme. **Light** and **Dark** override it. For signed-in
users Basewright saves this choice on the account, so a new chat panel restores
it. Choose **Follow chat** again to remove the override. API key sessions
and panels where the host blocks saving keep changes in memory only.
The standalone Thin UI has its own preference.

### Ask AI

Open a record and choose **Ask AI** → **Draft email**. Check the request
and remove any details you prefer to keep private from **Data to share**.
**Send to chat** asks your host to add the request to the conversation.
Review the draft there. The button never sends an email or saves the record.

You can also ask about a saved record, compare selected rows, analyse a
report, look for anomalies or write a question. The preview uses up to 50
rows from the current page and clips formatted row data after 5,900
characters. A partial preview is marked. The complete message, including
your request, is limited to 8,000 characters. Unsaved form edits stay local.

**Share selection with chat** is optional and starts off in each panel.
When enabled, changes to the screen, entity, view, layout and selected
record IDs can update the chat context. Automatic updates exclude search
terms, field values and drafts. Turning it off requests that the host clear
the selection context. Messages already sent remain in your conversation.

### Work in the same panel

After opening the workspace, try a second message such as “Use this
workspace to filter deals for Cedar Works and switch to the board.” Hosts
that support [app tools](https://claude.com/docs/connectors/building/mcp-apps/app-tools)
can call these tools on the open panel. They are separate from the server
tools listed by the connector.

| Panel tool | What it does |
| --- | --- |
| `get_selection` | Read the current page, entity, selected IDs (up to 50), layout, search and filters or editable field names and unsaved status. An explicit tool call works independently of automatic sharing. |
| `navigate` | Open a page using the screen arguments below. |
| `filter` | Change the current list's `q`, `filters` or `layout`. Use an empty query and an empty filters object to reset them. |
| `select_record` | Open an accessible record by `id` and optional `entity`. |
| `refresh` | Reload the open workspace screen. |
| `prefill_form` | Supply `values` for 1–50 editable fields on an open new or existing record. Review the result and choose **Save** or **Discard**. |

The panel refuses changes while an edit or dialog needs your attention.
Prefill supports eligible text, email, URL, phone, number, money, choice,
date and boolean fields. Use the form for links, files, rich text and
workflow transitions. These six controls cannot save a record. The
connector's ordinary data tools can still write under existing permissions.

Hosts advertise messaging, context sharing and app tools independently.
If **Ask AI** is missing, check whether the host supports text messages
from apps. If a new panel opens for each request, check app tool support
and approval settings in your chat client. In Claude web, refresh the
connector's tools after upgrading. Claude recommends testing app tools in
a new conversation in the unified Claude experience with **Manual**
permissions. Ask Claude to open Basewright, then ask it to change the open
panel in a second message. Availability varies by organization.

### Open a screen directly

```json
{"name":"open_workspace","arguments":{"page":"records","entity":"Deal","layout":"board"}}
```

Use the entity and view names in the current contract. For `records`, supply
an optional `id` to open a record, or `q` for list search. Use `new` with an
entity to fill in a form. Other pages are `overview`, `summaries`, `dashboard`
(with an optional `view`, defaulting to the first dashboard you can open), `calendar`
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
files, native printing or an unsupported host action, open Basewright directly.
Administration, credentials, connector setup, contract approval, camera and
device push settings stay in Basewright.

Refresh after switching accounts or changing the contract. After a timeout,
check the latest server state before retrying. The server rechecks access,
workflow rules and submitted versions. Host consent rules still govern direct
model calls. Consider which workspace data your chat provider can process.

## Implementation and verification

The server links `show_card` and `open_workspace` to one versioned `ui://`
resource through `_meta.ui.resourceUri`. A host decides from this link in the
tool list, not from a result, so a tool that should not open a card must not
carry it. The resource is static across contracts. It includes
the CSS and marked JavaScript sections in [the Thin UI](../ui/index.html).
Keep the `mcp-shared:start` and `mcp-shared:end` markers around complete
components. The [adapter](../crates/basewright-core/src/mcp/embedded.js) handles
in-frame routing, local preferences and host transport. The frame receives
no Basewright credentials and makes no direct network calls.

The result of `open_workspace` acknowledges the request. Only the host
knows whether the user saw a panel. In performance history, look for
`MCP initialize (Apps)`, `MCP tools/list`, `MCP workspace resource` and
`MCP workspace_read`. A host may cache the resource or tools across
requests. `MCP unknown UI resource` can indicate an outdated link.

The ordinary record tools handle writes. App-only screen tools use a fixed
list of permitted operations and the same server-side checks as the Thin UI.
App-only visibility is a presentation hint, never an authorization check.
PDF.js is loaded on demand and both modules are checked against the SHA-256
digests of the vendored files.

Run `cargo test --workspace` and `node --test ui/*.test.cjs`. After
`cargo build --workspace`, run `python3 scripts/smoke.py target/debug/basewright`
and the [browser test](../scripts/mcp-apps-smoke.py). The browser test runs
the official MCP Apps AppBridge and Chromium against every bundled template.
It exercises CRM, HR and distribution workflows, checks navigation in the
other templates and emulates the host's file-save callback. Verify the
connector separately in the actual chat host.
