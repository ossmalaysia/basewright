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

Try asking “Show me my pending approvals in Keelson”, “Find records matching
Orchid”, “List my deals with company names and amounts” or “Show the approved
leave calendar for December 2026”. Choose entities and views your account can read.
If a client only supports text, the same tools still return JSON as text.

## Inside the app

| MCP tool | What opens |
| --- | --- |
| `list_records` | A table or narrow-screen list with page filtering and paging. Ask for `labels: true` for linked names. Open a row for the current record. |
| `search_records` | Matching records across readable entities. |
| `get_record` | Field details. Full records can offer single-field edits for eligible text, email, phone, URL, number, money, date, boolean and enum fields. |
| `my_pending_approvals` | The caller's pending decisions, review screens and supported decision inputs. Use Keelson for specialised inputs such as attachments or record pickers. |
| `run_view` | A named summary with group drill-down or a paged agenda for calendar views. |
| `summarize` | Grouped results for ad hoc questions. Bars compare counts. The app never adds money values across groups. |

Filtering searches only the loaded page. **Refresh** reruns the current query.
A result shown in an earlier conversation may be out of date. Review edits
and decisions before pressing **Confirm**. The app calls `update_record` with
the reviewed version. A stale write is refused. Refresh, review and decide
again if necessary. After a timeout, refresh to verify the outcome before retrying.
Host approval prompts and Keelson access checks still apply. These buttons
handle record decisions only. An owner still reviews contract changes in Keelson.

## Implementation and verification

The shared Rust server links tools to a versioned `ui://` resource through
`_meta.ui.resourceUri`. The resource contains only static HTML, CSS and
JavaScript. No app-specific data, network requests, cookies or external assets
are needed in the frame. The host handles authentication and proxies follow-up
calls through the MCP Apps bridge. Consider which records your chat provider
can process before connecting it.

Each successful linked call returns the same data in `structuredContent` and
the existing text fallback. The `_meta.keelson` hints describe returned fields.
The core still checks authorization, workflow guards, invariants and record
versions on the actual write. The UI confirmation applies to app buttons.
Direct model calls remain governed by the host's tool policy and Keelson's
normal checks. Grant only the access the user needs.

Run `cargo test --workspace` and `python3 scripts/smoke.py target/debug/keelson`
for contract coverage, authentication and protocol tests. The optional
[browser test](../scripts/mcp-apps-smoke.py) uses the official MCP Apps
AppBridge and Chromium against temporary CRM and HR servers. It tests the
embedded app locally. Verify the connector separately in the actual chat host.
