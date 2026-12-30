# The admin screen

The admin screen is the web page you get at `/` when you open a Basewright server: sign in, browse and edit records, review changes, read the contract, connect an AI client, manage people and keys.

It is one file, `ui/index.html`, with its styles and script inline. The server embeds it in the program (`include_str!`) and inserts the interface dictionaries and build tag, so the same file runs in the binary, the container and the Cloudflare Worker. There is no framework, no build step and nothing fetched from the internet (no CDN, no web fonts), so it works offline and inside a Worker. Keep it that way: Basewright is a backend, and this screen is the built-in way to look after it, not a product front-end.

## Opening PDFs

The viewer shows the request, bytes received and elapsed time while loading. A percentage appears when the file size is known. Preparing and rendering use an indeterminate bar until the first page is ready. Close the viewer to cancel, or use **Retry** after a failed request.

For attachments of 2 MiB or more, the viewer asks the native server for the first 512 KiB and then requests the parts PDF.js needs. A large image on the first page may still require most of the file. Generated documents and hosts that ignore ranges use the full response. The viewer renders nearby pages, discards canvases as they leave that area and preserves the measured page heights. Printing and opening a separate tab retrieve the rest of a partial preview. Download saves the complete file.

Run `python3 scripts/pdf-viewer-smoke.py target/debug/basewright` with Playwright and Chromium to test two synthetic 24-page attachments in a disposable workspace. Set `BASEWRIGHT_SCREENSHOTS` to a directory for desktop and phone screenshots.

## Workspace appearance

An admin signed in through the screen can choose **Classic** or **Modern Workspace** under **Settings → Workspace appearance**. Classic is the default. The shared choice is stored in the workspace database independently of the contract. The change takes effect immediately in the current tab. Other users pick it up on their next page load. Personal colour and language preferences remain local to each browser.

`GET /api/v1/meta` includes `appearance.design`. The screen saves it with `POST /api/v1/appearance` and a body of `{"design":"classic"}` or `{"design":"modern"}`. This route requires a signed-in admin session. It rejects API keys and extra fields. The change is audited.

Modern Workspace uses the same permissions, workflow and record editor as Classic. It derives its presentation from the visible contract.

- **Overview** at `#/Summaries/overview` links to the first visible menu entity and, where available, its initial lifecycle state. It shows the current user's approval queue and a week of the first visible calendar. All totals come from the authorized endpoints.
- **Record lists** use the existing list and card settings. On wide screens, opening a row shows a preview with previous, next and full-record controls. View columns changes the current session's column selection. The filter tabs use the existing enum values. A visible single-image file in the list can supply a portrait (JPEG, PNG or WebP up to 1 MiB). Other records use initials. All files still go through the authenticated file route.
- **Small screens** open the preview as a page. The full editor stays at the existing record URL. The preview shows visible properties, record activity timestamps and accessible file fields. On tablets the sidebar starts collapsed unless the browser already has a menu preference.

## Language and translation files

Choose English, Bahasa Melayu or Simplified Chinese at sign-in, in the sidebar or under **Settings → Language**. Switching languages reloads the same address after the normal unsaved-change check. The initial language is English. The browser stores the selection in `basewright.language`. Users on a shared browser inherit its last selection.

A site that opens a workspace can pass the language its visitor uses, as `lang` in the address: `https://app.example.com/?lang=ms#/Tasks`. The screen takes it out of the address and stores it in `basewright.language.site`. It replaces English as the default until the site passes another one. A language picked in the workspace always wins, and one the workspace doesn't have shows English.

Interface strings use the original English wording as keys in `ui/i18n/ms.json` and `ui/i18n/zh-CN.json`. The server embeds these files in the page. Their contents contribute to the installed app's cache version. Use `uiText` for UI copy and retain named placeholders: `uiText('Delete {name}?', name)`, or an object for more than one, `uiText('Move {name} to {stage}?', {name, stage})`. Buttons, banners, toasts and empty states look up their own text, so pass them the English wording. Record contents, input values, IDs and expressions must stay untouched.

Template labels live under `templates/<app.name>/i18n/`. For a native deployment, add an `i18n` directory beside `contract.yaml` to supply workspace-specific overrides. For example, a custom workspace can provide `i18n/ms.json` containing the following labels.

```json
{
  "app.title": "Pengurusan pelanggan",
  "group.Sales": "Jualan",
  "entity.Deal": "Peluang jualan",
  "field.Deal.title": "Tajuk",
  "action.Deal.win": "Tandakan berjaya",
  "section.Deal.Details": "Butiran",
  "enum.Won": "Berjaya",
  "view.pipeline": "Saluran jualan"
}
```

The screen requests `GET /api/v1/meta?lang=ms` or `?lang=zh-CN`. The server applies labels after access filtering and display defaults. Only matching keys are used. A template's translation is used only where the workspace still has the template's wording: a title or label that its owner changed is shown as they wrote it, in every language, unless the workspace's own `i18n` file translates it. Enum captions are supplied as `enum_labels`, while the stored values, URLs and transition identifiers remain stable. A missing translation keeps the source label. The default metadata response and the contract file keep their original language. Include the optional override files when moving a workspace.

Run `node --test ui/*.test.cjs` for UI tests and dictionary checks. After building the native binary, run `python3 scripts/appearance-smoke.py` with Python Playwright and Chromium to exercise sign-in, all three languages and responsive layouts on a disposable CRM database. The embedded outline icons use Tabler Icons under the [MIT licence](../ui/tabler-icons-LICENSE).

Run `python3 scripts/dashboards-smoke.py target/debug/basewright` with the same
browser tools. It creates a temporary accounting workspace, issues invoices and
posts journals through REST. It checks the charts, record sheets and dashboard
at 390, 820 and 1280 px in both designs, themes and all three languages. Pass
`--screenshots templates/accounting/screenshots` to capture the owner dashboard
on desktop and phone. The temporary contract adds a daily chart and a restricted
reader for the checks.

## Design tokens

Every colour, size and gap comes from a CSS custom property declared at the top of the `<style>`. Each design has light and dark variants. The base light colours are in `:root`, dark in `:root[data-theme=dark]` and, repeated, inside `@media (prefers-color-scheme:dark){:root:not([data-theme=light])...}` so that with no stored choice the page follows the operating system.

| Token family | Used for |
|---|---|
| `--color-bg`, `--color-surface`, `--color-surface-sunken`, `--color-surface-raised` | Page, controls, quiet fills and overlays |
| `--color-text`, `--color-text-muted`, `--color-text-disabled`, `--color-text-inverse` | Text roles |
| `--color-border`, `--color-border-input`, `--color-border-strong`, `--color-focus` | Dividers, control edges and focus rings |
| `--color-accent`, `--color-accent-hover`, `--color-on-accent`, `--color-accent-subtle`, `--color-accent-subtle-text` | Primary actions and accent chips |
| `--color-danger*`, `--color-on-danger`, `--color-success*`, `--color-warning*`, `--color-info-*`, `--color-neutral-*` | Semantic solid, text and subtle-fill tones |
| `--color-hover`, `--color-selected`, `--color-link`, `--color-overlay`, `--color-paper` | Interaction, links, scrims and preview backgrounds |
| `--color-toast-bg`, `--color-toast-text` | Inverse notifications |
| `--space-0` through `--space-8` | Spacing: 0, 4, 8, 12, 16, 20, 24, 32, 48 px |
| `--font`, `--mono`, `--text-xs` through `--text-2xl`, `--leading-*`, `--weight-*` | Typography |
| `--radius-sm`, `--radius-md`, `--radius-lg`, `--radius-full`, `--shadow-1` through `--shadow-3` | Corners and elevation |
| `--control-h-sm`, `--control-h-md`, `--control-pad-x`, `--control-pad-x-sm`, `--tap` | Control sizes; 28/36 px desktop and 44 px phone targets |
| `--border-w`, `--focus-w`, `--focus-offset`, `--icon-*` | Borders, outlines and icons |
| `--dur-fast`, `--dur-base`, `--ease-out`, `--dur-debounce`, `--dur-toast` | Motion, picker debounce and toast lifetime |
| `--z-*` | Sticky, popover, drawer, dialog, palette, sign-in, banner and toast layers |
| `--side-w`, `--rail-w`, `--topbar-h`, `--drawer-w`, `--measure-*` | Shell dimensions and content widths |
| `--size-*`, `--bar-w`, `--bar-w-lg` | Component dimensions, including table limits and the retained 84 px card image height (`--size-card-image`) |

Charts use `--color-series-1` through `--color-series-8` in order and
`--color-series-other` for folded groups and previous periods. Each design
defines the series in light, explicit dark and system dark. The `--chart-*`
tokens size the bars, gaps, strokes, dots, plot, ring, targets and tooltip.

Raw palette tokens stay inside the single `tokens:start` / `tokens:end` block.
Components use semantic tokens. The old compatibility aliases have been removed.
`--banner-stack-h` is published by the banner stack's resize observer;
`--share` is the Table bar's runtime percentage (default 0%) and
`--email-height` is the Email card's measured frame height. Breakpoint conditions remain literal 768/769 px values.

## Components

Screen renderers compose the shared `ui.*` helpers:

- Actions: `ui.button`, `ui.iconButton`, `ui.icon`, `ui.link`; button kinds are primary, secondary, ghost, danger and danger-secondary, with md/sm sizes.
- Values: `ui.chip` with `ui.toneFor` lifecycle tones, and `ui.counter`. Enum values retain `humanEnum` formatting.
- Forms: `ui.input`, `ui.textarea`, `ui.select`, `ui.checkbox`, `ui.toggle`, `ui.fileInput`, `ui.refPicker`, `ui.field` and `ui.formError`. `.field-grid` lays out fields; `.form-row` wraps fields and their action. `.field-label.is-sr` preserves accessible labels when the visible control is self-describing.
- Read view: `dl.read-list` contains `.read-item` with `dt.read-label` above `dd.read-value`; `.read-item-full` spans long text/files. `details.read-section` retains folded contract sections and `.read-heading` introduces Worked out. Read-only dialogs widen past six values.
- Markdown fields span the full width in forms and record pages. `markdownView` opens on Preview with a Preview / Source control above the text. `markdownInput` uses the same control and opens on Edit with a Preview option. The `.md` content uses the current theme and keeps wide tables in keyboard-focusable scroll regions.
- Code view: `pre.code-view` holds `.code-line` rows, each with a `.tok-ln` line number and `.tok-key`, `.tok-str`, `.tok-num`, `.tok-com` spans coloured from the semantic text tokens; a search match is a `mark`. The Contract page uses it for reading (parts fold as `details.read-section`), beside the plain editor.
- Content and feedback: `ui.card`, `ui.banner`, `ui.appBanner`, `ui.toast`, `ui.empty`, `ui.skeleton`. Card/File subparts include `.card-image` and `.file-preview`; inbox summaries use `.meta-list` and notifications use `.notice-item`.
- Email: a sending record starts with a `ui.card` that shows addresses, subject,
  attachment names and sizes, preview problems, and the latest send status. The
  `.email-message` contains a white, sandboxed `.email-frame` and a hidden
  `.email-measure` that sizes the frame to the message. Approval items open this
  record page by subject. The Connectors email log uses `ui.table` with phone
  cards and Load more.
- Overlays: `ui.dialog`, `ui.sheet`, `ui.menu`, and promise-based `ui.confirm`, `ui.prompt`, `ui.notice`, with focus trapping/return and explicit layer tokens.
- Lists: `ui.table`, `ui.listItem`, `ui.pager`, `ui.loadMore`; tables retain numeric alignment, sortable headers, one record-link Tab stop per row, truncation titles, optional phone cards and scrolling inside `.table-wrap`.
- Related records: `relatedSections` shows one loading card, then a card for each section with records or an error. A list uses a `ui.table` with phone cards, and a timeline uses a list with Load more. A table row whose entity has its own sections ends with a chevron IconButton ("Show related for …", `aria-expanded`, `aria-controls`) that opens a `tr.related-nested` under the row with that record's cards, one level deep, kept between toggles. If no cards are left, the nested row says "Nothing related to show."
- Layout: `ui.pageHeader`, `ui.toolbar`, `ui.actionBar`. Moves, tools and destructive/dismiss actions remain separate; phones show one action plus More at equal widths. On phones a page title with two or more controls takes its own line, so a word is never cut. `ui.saveBar` publishes its height as `--save-bar-h`: the page's end space, its scroll padding and the toasts use it, so errors and focused fields stop above the bar. Phones show only the number of changes; the names stay for screen readers.
- Navigation uses `ui.navItem`, `ui.navGroup`, `ui.segmented`, `ui.user`, and IconButtons for the collapse control and top bar (the top title hides while the page heading is visible). The expanded sidebar and phone drawer show a compact signed-in block, indented groups with guides and right-hand chevrons, and right-aligned counters, while the rail pairs counters with centered tiles.

The lower-priority `base` layer keeps shell layout, native element defaults and
rules that still have JS users: `.p` for offline retry, `.mut`/`.er` for routing
and Explain messages, `.crumbs` for record-error navigation, `.xp`/`.sub` for
Explain details, and the compact `cardEl` renderer's `.rc`, `.rm`, `.rt`, `.rs`,
`.rr`, `.ra` and base `.chip`. `.fbtn` and `.cbtn` remain review-fixture hooks.
Remove a rule only after its last user disappears; the class test checks both
directions. Default component variants and structural subparts have explicit
selectors sharing their existing styles.

## Preferences

Saved in the browser's `localStorage`. Every access is wrapped in `try/catch`, so a browser that blocks storage still works.

| Key | Values | Meaning |
|---|---|---|
| `basewright.language` | `en`, `ms`, `zh-CN` | Browser display language, picked in the workspace |
| `basewright.language.site` | a language code | The language that the site which opened the workspace passed as `?lang=`. Used while nothing is picked |
| `basewright.theme` | `system`, `light`, `dark` | Theme. `system` (or nothing) follows the operating system |
| `basewright.menu` | `rail`, `full` | Desktop menu collapsed to a narrow rail, or full |
| `basewright.fold` | JSON, for example `{"build":1}` | Which menu groups are folded |

A small script in `<head>` sets `data-theme` and the rail before the page paints, so there is no flash of the wrong theme.

## Phones

At 768 px wide or less the menu leaves the page and becomes a drawer. A top bar shows the app name and a menu button; tapping a menu item, the dimmed backdrop or Escape closes it. Content uses the full width, the search box takes its own row, tables scroll sideways inside their card, the record dialog fills the screen, and controls use 44 px touch targets. The rail and the collapse button are desktop only. Lists turn into a stack of cards (each cell labelled with its column through `data-l`), a record's buttons stay at the bottom of the screen while it scrolls, and tap targets are at least 44 px (`--tap`).

## Addresses, search and records

- Every screen has an address, so a link can be shared and Back works: `#/Customer` (a list; `?q=`, `sort=`, `offset=` and `field=value` filters are kept in it), `#/Customer/<id>` (one record on its own page), `#/Customer/new`, `#/Approvals` (the approval inbox, `GET /api/v1/inbox`), and `#/Notifications`, `#/Settings` and the other pages. `hashchange` is the one way a screen opens (`route()`). An address without the `#`, such as `/login`, gives a browser a 404 page with **Open the app**, and a program JSON.
- The menu is `/meta`'s `menu` tree: groups inside groups, each folding (remembered in `basewright.fold`); the order is the engine's, never worked out here.
- Search and go to: `/` or Ctrl/Cmd+K (or the search box at the top of the menu, and the magnifier on phones) opens a box that matches menu entries by name and records anywhere through `GET /api/v1/search`.
- Lists: choices show as chips, numbers line up on the right, dates are written the reader's way (a datetime at midnight as a date; when a record was made or changed as "5 minutes ago"), and a row of filters offers each column that is a choice, yes/no, a person or a link to a short list (the list endpoint's own `?field=value`). An empty list says so and offers New; an empty search offers to clear it.
- A record's page shows its stage and a button for each move the person may make (from `/meta`: `allowed`, and each move's `title`); a move that asks for fields (`inputs`) asks in a dialog, and the server's message (a guard) is shown there. Locked records say why. Leaving a page with changes not saved asks first. Lines open over their header.

Record pages use the available content width. On wide screens, a record with long text or related sections shows them on the left and a growing Details column on the right. Long field text stays at a readable width inside its card, and Details scrolls with the page. A record with only Details uses one field column in a narrow content area and grows to as many as four columns as space allows.

## Calendars settings

`#/Calendars` is in the Account menu, Settings, and page search. Owners always
see it. Builders see it when the contract uses calendar push. Builders can read
status and counts. Admins with build scope can also see previews, the events table,
and **Needs a decision** at the top of the page.

**Accounts** uses the same Microsoft sign-in instructions as Connectors and
checks the sign-in until it finishes. **Calendars** lists configured names first,
each with its switch state, details and available actions. Names that still need
setup appear on a single line with **Choose a calendar** for owners. The app
keeps the Outlook calendar's name for display.

**Preview** shows changes in start order and counts unchanged records. Notes
and errors appear under **What will happen**. In production, **Switch on** gets
a new preview for its event and email counts. **Send this one** confirms the
recipients for a single new event. Both actions use the destination in that
preview. If it changes, the screen reloads Calendars and asks the owner to open
Preview again. **Switch off** is available while a check is running. Timed
events show the start and end in the app's time zone,
including both dates when they differ. All-day events show the date.

**Needs a decision** shows each event's link and date, what happened, any extra
guests and the pending change, with actions below. It shows proposed values
only for fields that change and asks before applying a decision. If the event
or guest list changes, the card reloads for another review. **Events** can be
filtered by state and paged, with errors under **State**. Accounts, Preview and
Events tables stack into labelled rows on phones and omit empty cells.

## Live updates

The screen takes a live cursor before its first data load. Visible tabs for the same signed-in person share one event stream using a Web Lock and BroadcastChannel when both are available. The screen checks on returning to view and on push. If streaming is unavailable, it checks every three seconds, or every fifteen seconds after five minutes without input, and retries the stream with jitter if the server supports it. With `stream: false` the screen keeps polling and skips stream attempts until a check omits the flag. After forty seconds of stream silence it checks the cursor, at most once a minute. If the session ends or a sign-in gate answers, a banner offers **Sign in**.

The person who runs the server can set `BASEWRIGHT_LIVE_POLL_SECONDS` from 3 to 60. The server then sends `poll_seconds`. Without a stream, the screen checks at that interval. After five idle minutes it waits four times as long, between 15 and 60 seconds. Local timers check for input every three seconds at most. Employee chat and task screens keep the usual pace. With the setting, Overview and Summaries wait five minutes between automatic refreshes. Opening a page or choosing Refresh reads it at once.

Admins’ screens check background jobs at startup, every minute and on returning to view. With `poll_seconds` they check about every five minutes, allowing half a minute for timer drift. With `background_jobs: false` they skip automatic checks. Opening a jobs page reads the status immediately.

With `background_jobs: false` in `/meta` (a server without background jobs, such as a Cloudflare Worker), the menu, search and Settings leave out Remote access, Backups and Performance. Digital employees and their AI models stay when `/meta` also has `employees: true`, and the provider dialog offers only the `modes` in `GET /agents`. Connectors and Calendars stay when the contract uses them (`pageWorks`). The address of Remote access then says that the app is online.

A quiet list refresh can reuse the last count for a minute, or five minutes above 2,000 records. If the server leaves out the count, the page asks again when that time runs out. Saving a change clears the remembered counts. Overview follows the same rules.

The open list, including an admin's Audit log, checks changed record types from its links, lines, related sections and worked-out fields. It compares the returned rows and labels, keeps the search, filters, sort, focus, scroll and pages loaded with **Load more**, and catches up when an open control or selection is finished. The bell follows the live unread count. Notifications and the current Calendar period refresh quietly. Approvals and its count refresh at most every fifteen seconds and wait for an open decision. By default, Summaries refresh at most every thirty seconds and keep the selected **Period**. Date-based pages check again when the local day changes. Screens such as Settings, Changes, Files and Backups keep their own loading behavior.

An open record shows **This record has new information** when a newer version or changed details are available. An edit or move shows **This record was changed by someone else** when that record's version advances. **Load latest** keeps the page's scroll position and asks before discarding edits. A record that is no longer readable is shown as unavailable.

## Installed app

`/manifest.webmanifest` and `/sw.js` (see `crates/basewright-core/src/pwa.rs` and `ui/sw.js`) make the screen installable. The service worker caches the page and its icons. Requests to `/api/`, `/mcp`, `/oauth/`, documents and files go straight to the server. Without a connection the page says so (`#off`) instead of showing anything kept. Sign-in has its own layer (`#si`), so a session that ends mid-edit asks for the password over the open form instead of replacing it.

The latest push replaces one still waiting for an offline device. The device
checks the unread list on push and remembers which items it has announced.
More than three pending items share a pop-up that opens Notifications. Open
pop-ups close or shrink as items are read.

## Changing it

Follow [the design-system rules](plans/ui-design-system.md#41-rules-for-every-step):

1. Use tokens only: no literal colours, sizes or durations outside the marked block. The automated check permits breakpoint conditions and 0/1 px; write borders with `--border-w`. Keep the dark blocks identical and preserve the contrast thresholds.
2. No inline styles: no HTML `style=`, JS `style:` props, `.style.` assignments or `cssText`. Only `style.setProperty('--…', …)` for a runtime custom property is allowed.
3. Compose components. A new class must belong to a component in plan section 3, or be documented there and here in the same change.
4. No native `confirm`, `alert` or `prompt`; use the asynchronous `ui` helpers. The install event's `prompt()` is allowed.
5. Preserve URLs, API calls, localStorage keys, permissions and behaviour. List every UI text change in the change report or commit message.
6. Do one migration step at a time. Run the gallery and tests, and record the step's checklist. Review the whole gallery at 390/1440 in light/dark, including keyboard, screen-reader and reduced-motion passes; only tables may scroll sideways. Screenshots are reviewer work when assigned that way.
7. Keep existing tests passing. Start with `grep -n "index.html" crates/*/src/*.rs` from `engine/` to find source assertions. Never remove assertions to make a migration pass.

Keep the one-file/plain-JS/no-build/no-external-resource constraint. From `engine/`, run:

```sh
cargo test -p basewright ui_ -j 4
cargo test -p basewright remote_ -j 4
node --test ui/case-text.test.cjs   # the Tests page's own text reader and writer
node --test ui/live.test.cjs        # live feed and refresh scheduling
node --test ui/fail-text.test.cjs   # the message of a failed answer is never empty
node --test ui/sw-push.test.cjs     # push pop-ups and unread checks
node --test ui/start.test.cjs       # what the page shows when the app can't start
node -e "const s=require('fs').readFileSync('ui/index.html','utf8');new Function([...s.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map(x=>x[1]).join('\n'));console.log('ok')"
```

`crates/basewright/src/ui_tests.rs` is registered in `main.rs`. Its checks cover the
single token block, theme parity, defined tokens, contrast, strict colour and
inline-style bans, native dialogs, Unicode icons, component composition and
retained behaviour. `ui_classes_exist` compares class assignments (including
finite helper variants) with CSS selectors in both directions;
`ui_no_literal_sizes` checks sizes, motion durations and layer values globally.
The gallery validation/import test checks all 264 fixture records. No browser,
server or additional dependency is needed for these tests. Screenshot and
interactive verification remain separate from these source checks.

## Build > Contract > Versions

Open **Versions** on `#/Contract` to load the latest ten changes. The history groups entries by day and marks the live version. Expand a row to read the full note and author. Search for text in a note or author, or enter `v123` for an exact match. Switching tabs preserves the editor contents. An owner can expand a past version and confirm a rollback, which applies the contract as a new version and keeps the record data.

`GET /api/v1/versions` requires build access and accepts `q`, `limit` and `offset`. Search runs across the entire history. The default and maximum page size is 200. Results include `items`, `current`, `total`, `limit`, `offset` and, when more matches exist, `next_offset`. The current version is independent of the search results.

Run `python3 scripts/history-smoke.py target/debug/basewright` with Python Playwright and Chromium to exercise a temporary workspace with 225 versions. Set `BASEWRIGHT_SCREENSHOTS` to an output directory for desktop and mobile captures.

## Build > Changes

`#/Changes` shows 25 changes per page with proposals first and the newest in each group first. Cards show the proposer and status, plus the applied contract version, breaking-change hint and test counts when available. “Show details” loads the report and failed test names and messages on first open. Proposals open automatically, and owners get “Approve and apply” and “Reject” after the report loads. The pager shows the page number and range and returns focus to the list after a page turn.

## Build > Tests

`#/Tests` (build scope and up, beside Changes and Contract) has three cards: the kept test cases (run one or all; results live only while the page is open), a form that writes a new case (owner), and a trial of one rule on one record that can be kept as a case (owner). The form writes the case as YAML text and the text is what Check runs and Save keeps: a hand edit stops the form rewriting it. The page reads and writes that text itself (`caseText`, `caseRead`: the shapes cases use, no library; `node --test ui/case-text.test.cjs`). The kept cases are a compact list (`.test-list`, a `.list` whose menus may overflow it): one `.test-row` per case, a `<details>` whose summary is a `.list-item` (name, what it does in words, a Passed / Failed / Not run chip; one line each, wrapped in full once the row is open) and whose `.test-row-body` holds the notes, the failures as danger banners, the rules that ran, Run and, for an owner, a More menu (Edit, Delete). Above it: the totals line, then `.test-tools` (a toolbar whose search takes a whole line on a phone): a search by name, All / Failed / Passed, and Run all. 25 rows show at a time with Load more. After Run all the filter goes to Failed when any failed (up to 5 failed rows open themselves) and All lists failed first, then not run, then passed. One rule lets text wrap inside a table cell that holds a folding row or a hint. `ui/fixtures/capture-tests.js` answers the page's calls with made-up data for each state (empty, several, after a run, the form filled in, a trace, a draft).

## Build > Automations

`#/Automations` is available to people with build scope or above, after Tests in the Build menu. It appears when the start-up `GET /api/v1/automations` finds at least one rule.

**Failed runs** comes first. It shows “No rule has failed.” when empty. The list follows the API’s newest-first order. Each row shows the record label as a link, the rule title, the time, the step and the full error with backticks removed. The attempt count appears after the first attempt. Owners get “Run again” and a More menu with “Try the rule.” The latter hands the rule and record to `#/Tests` through `triedPreset`, so “Try a rule” selects them and runs the trial. When the API reports more failures than it returned, the card says how many of the newest runs it received.

**Rules** shows the total number of rules, how many have failures and how many are paused. Search matches the title, the trigger in words or the rule name. The All, Failed and Paused filters use the same order, with failing rules first, then paused rules, then remaining rules in API order. Rows start closed and show the title, trigger and a failure or pause chip where applicable. If the title falls back to the rule name, the page shows it as words. Open a row for the counts of done, skipped, failed and any waiting runs. Owners can Pause or Resume from there. Pause asks for confirmation. The notification and AI client hint is a line of text.

Both lists reuse the Tests styling and show 10 rows at a time. Load more moves focus to the first new row. Actions use the existing REST calls, show errors in the affected card and refresh both cards while preserving the search, filter, open rows and number shown. `ui/fixtures/capture-automations.js` provides 31 made-up rules and 12 failed runs for captures of the empty, populated, after-retry, paused and action-error states.

## Build > Workflows

`#/Workflows/<Entity>` uses the same Build access as Contract. Its entity picker
shows state and move counts. The cards read `GET /api/v1/workflows` for the live
contract version, states, moves and automation effects. Select a state to
highlight related moves, or select a move arrow or chip to open its row. The
Other automations card lists additional triggers, child entity automations and
links to related workflows.

The `.workflow-*` styles arrange the picker, cards, diagram and detail rows.
The SVG flows down below 700 px and across on wider screens. It scales to the
card with a 70% floor and scrolls inside the diagram region when wider. The
layout is tested with `node --test ui/workflows.test.cjs`.

## Dashboards

Each visible dashboard has a link in **Dashboards** above the entity groups.
The sidebar, search and page heading use its label. The collapsed sidebar
shows the Summaries icon for each dashboard. A shared address such as
`#/Dashboard/sales?period=this_quarter&paid=false` reopens the same selection.
Changes replace the current history entry. Back returns to the preceding page.
When an entity is called Dashboard, its records still open unless the name
matches a dashboard in the signed-in person's catalogue.

The period picker sends the selected name to the server. Custom dates use
`from` and `to`. Leaving the period out uses the dashboard's default or each
summary's own period. **All time** clears the range for tiles that follow it.
The remaining controls use the list's choice, yes/no, person and linked-record
filters. **All** clears that filter. A shared link looks up the selected
record's label with the same access checks as a list.

Click inside the linked-record picker to browse, or type to search. Its arrow
and clear button sit inside the input.

The filters show one comparison for tiles that compare and follow the page
period. If those comparisons differ, each comparing tile that follows the
page shows its own dates. With no such comparison the controls show the page
range. A tile with its own period shows its description followed by the
period name or **Any period** if undated. A tile also names selected filters it skips. Number tiles put
these notes and any description below the amount and its change. Numbers
following the page omit the repeated period. Other charts show the currency
and named period when available. Custom dates stay beside the controls.

One `GET /api/v1/views/<name>` supplies the tiles and the time beside **Refresh**.
On a phone the heading and **Refresh** icon share the first row. The timestamp
sits below the heading. The `.dashboard-controls` row wraps above the `.dashboard-grid`. The grid keeps
the returned order and widths in four columns above 1100 px and two on tablets.
A tile alone in a two-column row takes the full width. At 768 px and below
only adjacent numbers share a row. The grid resizes in place, keeping table
mode, currency, scroll position and unfinished dates. Plots fill the space
below their legends. Tables and pivots report missing groups when an **Other**
entry does not cover them. Cards share the Summaries chart, table and record sheet.
Opening a group passes the tile's own dates and applied filters to its view.
An empty number tile shows “Nothing to show yet.” in a single muted line.
The grid uses `--dashboard-columns` and each card uses `--dashboard-span`.
The pure helpers between the dashboard markers cover widths, addresses, filter
availability and comparison ranges. The calendar and chart helpers share
`calDateSpan` for Chinese ranges, with the year first.

Live updates watch the tiles' record types at the same interval as Summaries.
Figures dim during a refresh. A failed request leaves the last figures and
their timestamp in place with **Try again**. A tile error has its own retry
button that reloads the dashboard. In the chat workspace, **Ask AI** on a
tile shares the same report as its Summaries card.

## Summaries

`#/Summaries` is available to every signed-in person beside Notifications when one
startup `GET /api/v1/views` returns summary views. The cached catalogue supplies
cards in API order. Calendar views and dashboards have their own links and stay out of
the Summaries period controls and cards. Each card runs `GET /api/v1/views/<name>`.
The heading is “Summaries” and the hint is “Worked out now from the records you can see.”
The period bar (`.sum-period`) appears when a view has a date. If any view
declares a period, the select starts with **Each summary's own period**.
The request omits bounds and each card shows the period and dates returned
by the engine. **All time** (`?period=all`) clears dated views’ own periods.
Otherwise the first option stays **All time**. Presets include the last 7 or 30
days, this month, last month, this quarter, this year, and custom dates. Presets
use the app's time zone and keep their names in the hash so links stay relative.
Rolling ranges include today, and month, quarter, and year presets cover the
whole calendar period. “Custom dates” shows “From” and “To” beside the select on
a desktop and side by side below it on a phone. Custom bounds stay in the hash,
and older links with a bound open as Custom dates. The hint shows resolved
preset dates and names the views the period applies to. Cards for views without
a date say “All time”.

Cards with a layout use `ui.viewChart({view,result,onOpen,state})`. The
`.view-chart` component owns the `.chart-*` controls, marks, legends, tooltip
and tables. Number, bar, line, donut and pivot use the visible measures,
comparisons, shares and totals in the answer. Negative slices use bars.
The caller passes `chart.actions` to the card's header. A single currency
precedes the caption. The currency selector stays above the plot.
**Show as table** and **Show as chart** switch presentations on bars,
lines and donuts. Numbers list every visible measure and pivots use a table.
When **All time** overrides a default, the affected card names that period.
Arrow keys move between marks. Enter opens the grouped records for the
displayed bounds. Currency, presentation, focus and scroll survive live refreshes.
The Charts section of the component gallery exercises all five layouts.
`ui.viewChart` reads the returned rows, chart settings and totals. Use
`view.<name>.measure.<key>` in a template dictionary to name a visible measure
and `view.<board>.tile.<name>` to label its tile. Translate a summary’s caption with
`view.<name>.description`. The record sheet uses
`ui.sheet`, `ui.pager` and `ui.loadMore` with the current language.

On a desktop each plain summary card shows the label, muted description, and a `cardsOnPhone`
table of groups and visible measures. Enums, reference labels, calendar buckets,
counts and money are formatted for the reader. Table subpart `.table-bar` uses
`--share` for its width, `--color-accent-subtle`, `--radius-sm`, and
`--size-handle-h`. The bar follows the first money measure whose currency is
grouped (else the first measure) and is scaled separately for each grouped
currency. The default `--share` lives in the token block; the plain table sets it on each bar.

On a phone the plain summary list (`.sum-list`) splits groups by every grouped currency. Each part
has a `.sum-head` (the currency, “No currency” last, and the part's totals of
every visible measure, added in cents within that one currency and left out when
groups were truncated), then one `ui.listItem` per group: the other group keys as
the title (“All records” when none), the bar measure as the amount, the other
measures and “N without <measure>” as the subtitle, and the bar under them. A view
without a grouped currency gets a “Total” heading when it has more than one group.
Totals never add different currencies.

Footers say “N records · as of <time>”, “M without <measure name>” when applicable,
and “Showing X of Y groups” when truncated. A null group is named after its field
(“No currency”, “No customer”); a sum whose every record lacks the field (known
when the view also counts) says “No <measure>” instead of 0.00. An empty view says
“Nothing in this period.” (dated) or “Nothing to show yet.”: an empty state on a
desktop, one line on a phone. Skeletons show pending calls; server errors stay
inside their card, including the `too_many_records` message.

A plain summary row has one Tab stop. It calls the same view with JSON scalar `group.<entry>`
values and the selected bounds, then opens a record sheet. The sheet loads up to 500 matching IDs, 20 at a time, through
`GET /api/v1/records/<Entity>?id.in=...&labels=1&limit=20&fields=...`.
Each fetch checks access again. Desktop shows a paged table. Phones with
a card layout use **Load more**. A record opens at `#/<Entity>/<id>`.
The sheet shows a notice if the server cut the list short.

`ui/fixtures/capture-summaries.js` fakes the catalogue, view and label calls for
several views, an empty period, truncation, a `too_many_records` error, a record
sheet, and preset and custom periods at 390/1280 in light/dark. Browser capture and interaction review
are assigned to the reviewer; the script also checks currency bar widths,
request bounds, label chunk sizes and one Tab stop per row.

## Calendar views

A view with `layout: calendar` appears by its label at the start of its entity's
menu group and in the command palette. For an ungrouped entity it appears just
before the entity, and for an entity outside the menu it appears beside Summaries.
Both pages use the startup `GET /api/v1/views` catalogue.

`#/Calendar/<name>?at=YYYY-MM-DD&show=month|week` opens the period containing `at`.
The defaults are today in the workspace time zone and Month. Previous, Today,
Next, the Month/Week switch and the declared enum and reference filters update
the address. Back and Forward restore that selection, and the address can be
shared. Reference filters use the record picker. The selected filters are sent
with the inclusive `from` and `to` dates to `GET /api/v1/views/<name>`.

On desktop, Month shows four to six Monday-first weeks and requests every day it
shows, including the muted days from adjacent months. A day shows up to three
record links and a “more” button opens all its records in a sheet. Week shows
seven days with one row per lane, sorted by label. The lane headings stay in
view when scrolling sideways. Without configured lanes the week has one
unlabelled row. On phones, Month and Week show an agenda of days with records.
Month on a phone covers the named month, and Week covers Monday through Sunday.
Records spanning days appear on each covered day in the displayed range.

Chips link to the records and have accessible labels with the record label, lane
when available, colour value and date. The legend lists the colour values shown
in the result and uses “Other” for records without a colour. An empty desktop
period keeps its grid. A truncated result shows the number of records shown and
the total, with a prompt to filter or shorten the period.

## HTTP caching

The HTML (`/` and `/index.html`) and `/manifest.webmanifest` carry strong
ETags computed from the exact response bytes and `Cache-Control: no-cache`:
browsers may store them but must revalidate before reuse. App icons also carry
ETags and use `public, max-age=86400`. `/sw.js` always uses `no-store`.
Matching `If-None-Match` validators (including lists and weak tags) return an
empty 304 with the same security and cache headers.

The service worker returns the cached page for root navigations and revalidates
it in the background. Changed HTML updates the shell cache and shows
“A new version is available — Reload”; reloading
still checks for unsaved edits. Cache names include the engine version and page
hash; activation removes obsolete shell caches. The device's push announcement
history is kept in a separate cache. Other navigations, API, MCP, OAuth,
documents and files are never served by the worker.

`GET /api/v1/meta` uses `Cache-Control: private, no-cache` and
`Vary: Cookie, Authorization`. Its ETag hashes the serialized response and the
authenticated identity, scope and roles, so contract versions, visible labels,
menus and permissions participate in validation. Authentication and metadata
calculation run before a 304 is considered. Never share this cache between users.
The built-in page keeps its latest meta in memory for the current session and
uses default fetch caching, allowing the browser to revalidate on each load.
Custom front-ends can do the same, or retain the body and ETag per authenticated
session, send `If-None-Match`, and reuse that body on 304. Clear retained metadata
when the session changes. Every other `/api/v1/*` response (including errors)
uses `no-store`; data is not available offline.

Lists request only their visible table and phone-card columns with `fields=`; record pages and line editors fetch the full record before opening a form. Reference and user pickers load on first focus or pointer interaction, sharing cached requests. Ref pickers request ids and labels only; large lists offer server search. Filter choices also load lazily, showing a disabled “First 200 shown” option when truncated. Opening a list or read view does not load picker records or people.

## Component helpers and gallery

The `ui` helpers in `ui/index.html` serve production screens and the hidden
component gallery. Component styles are grouped after the tokens and use
`data-ui`; the lower-priority `base` layer retains active shared defaults.

The component families are buttons/icon buttons/links; chips/counters; inputs,
textareas, selects, checkboxes, toggles, files and fields; reference pickers;
cards, banners, toasts, empty states and skeletons; dialogs/sheets and
menus; tables/list items; page headers/toolbars/action bars; and navigation,
segmented controls, avatars, pagers and Load more. Their subparts use the same
component prefixes. Helpers return elements or `{el, ...}` handles; fields
associate labels, hints and errors with their controls (`hideLabel: true` keeps the label for
screen readers only, `.field-label.is-sr`, where the control already says what it is, as a
list's search box). A row of fields with its button (a password change, adding a person, a key)
is `.form-row`: left to right, wrapping, the fields sharing the width; `ui.toolbar` is for a
page's search, filters and actions, which sit at the right. Icons are original inline
SVG paths in `ICONS`, with token-sized CSS dimensions.

Enable the gallery with `localStorage.setItem('basewright.dev','1')`, then visit
`#/_gallery` after signing in. It is absent from the navigation and search
palette. Remove that storage key to disable it. Use its theme switch to inspect
light/dark, and review at 390 and 1440 pixels. Button kinds, sizes, disabled and
loading states, control types, semantic tones and component variants have
examples. Hover/active/focus states are exercised with pointer and keyboard;
the menu opens from its trigger. The picker uses local records and demonstrates
empty and error results without making API requests.

Production overlays use `ui.dialog` and `ui.sheet`, with `ui.confirm`,
`ui.prompt` and `ui.notice` returning promises. Dialogs have labelled titles,
trapped focus, Escape/backdrop dismissal, focus return and inert backgrounds.
Sign-in is non-dismissible and sits above other dialogs. The record, nested,
palette and sign-in layers retain their `ov`, `dl`, `pal` and `si` IDs; documents
use `dv`. The `preview` option keeps component-gallery examples detached.
Dialogs can host a form, an initial focus target and an asynchronous dismissal
guard. Unsaved navigation restores the current hash before awaiting one shared
confirmation; cancellation retains both the form and its address.

`ui.appBanner(id, options|null)` manages the fixed banner stack. Its resize
observer publishes `--banner-stack-h`, keeping `ui.toast` above the stack on
both phone and desktop. Offline banners use the specified `neutral-inverse`
tone. Toasts last four seconds, pause on hover/focus, and have a Close control;
danger toasts stay until dismissed. `--dur-toast` holds the four-second lifetime. The document iframe lives in the scrolling
dialog body. Overlay styles use the layer tokens and existing component classes.
Document previews use `md` footer buttons, with Download primary for PDFs and Print / Save as PDF primary for HTML. Download and Open in new tab use `ui.button({href,…})`.

Step 3 replaces native confirmations, the password prompt (now masked, with a
10-character minimum), and the password-change alert (now a toast followed by
sign-in). Leave and delete confirmations and move confirmations use the plan's
wording. Dialog headers add accessible Close controls and titles; confirmations
use Cancel/OK when no specific action label is supplied.

Primitive controls use `--control-h-md` (36) on desktop and `--tap` (44) on
phones; the explicitly specified `sm` button and segmented-control variant uses
`--control-h-sm` (28) on desktop. This follows component sections 3.1 and 3.16
where the step checklist's “every button” shorthand would otherwise conflict.
Phone inputs use `--text-lg`. Hover rules are limited to hover-capable devices;
focus rings and reduced-motion handling use tokens. `--dur-debounce` (300 ms)
is the reference-picker search delay, separate from animation durations.

The automated checks above are strict across the file: no colour or inline-style
allowances remain. Overlay checks also pin the async hash guard and banner
capture helpers. Screenshot, keyboard and screen-reader review remains manual.

Step 4 migrates entity lists and Audit to PageHeader, Toolbar, Table, ListItem,
Empty, Pager/Load more and Skeleton. Filters retain lazy loading and apply
immediately; visible labels, an active count and removable accent chips expose
the current state. The existing `fbtn` selector remains for the review fixture.
Lists show lifecycle tones from `/meta` and keep `humanEnum` labels.

Sortable headers contain buttons with `aria-sort` on the header. Numeric
headers and values align, and cells retain full text/date tooltips. Each record
row has one native record-link Tab stop in its first cell; other cell links
remain clickable but are removed from the Tab sequence. If the first cell
already contains links, an arrow record link precedes them to avoid nested
anchors. Phone lists use semantic lists of ListItem links; Audit retains
labelled stacked cells. The Files page on a phone is a list of compact rows
(`li.rc.fr`, about 88 px each): a file icon, the name (its link is stretched
over the whole row, so a tap anywhere opens it, a PDF in the viewer) and its
version chip; the document type and the record's link (raised above the
stretched link, 44 px tall); then type, size and date in muted text. On desktop
list pages, the `tall` table scrolls in the space left by the header, filters,
pager, and banners. It keeps the `--size-table-min` floor, so the page can
scroll on very short windows. Phones use the page scrollbar. Outside a list
page, `tall` uses the viewport-offset token on desktop.

Existing empty-state and paging wording is preserved. Added text comprises
visible “Search this list” and filter labels, “N filters”, active “Label: value”
chips and their “Remove Label: value” accessible names, and the skeleton's
“Loading” accessible label. Empty-state New is secondary so the page retains
one primary action. List errors use the shared error banner or toast.

Step 4 shrinks the inline-style allowance and adds source checks for list
component composition, native row links, sorting and lifecycle chips.
Screenshots and the four-variant keyboard/visual checklist remain reviewer work.

Step 6 migrates navigation to `ui.navItem`, `ui.navGroup`, `ui.segmented`,
`ui.user`, `ui.counter` and `ui.iconButton`. Sidebar/Drawer subparts use the
`nav-search`, `nav-collapse`, and `nav-footer` classes; `nav-tile-icon` gives
fixed-page SVGs a transparent tile. The current item retains a subtle tint
and accent edge, inset from the sidebar. Entity tiles show up to two initials;
fixed pages use the plan's named SVG icons. Counters sit outside the tile's
letters, hide at zero and cap at 99+. Their accessible names include the count.
Nested groups indent equally on desktop and phones, with spaced SVG chevrons.
Fold preferences, the phone's current-group expansion, rail links, permissions,
and routes are preserved. Folded groups remain available in the desktop rail.

The top bar uses three matching ghost IconButtons. Its title stays hidden
while the page heading is visible; `head()` does not set the title. Escape
closes an open drawer and returns focus to Menu. The theme switch uses radio
semantics and arrow-key selection. The signed-in person has an avatar and
access-role chip, retaining additional role text. Release notes retain their
address and open in a new tab. Breadcrumb separators now use SVG chevrons.
The existing `cbtn` hook is retained for the reviewer’s capture script.
Visible navigation labels are unchanged; count-aware accessible labels and
entity initials are updated. Source checks cover icons, navigation composition,
fold state, title behavior, counters, and drawer focus return. The Step 6
four-variant screenshot and keyboard checklist remains reviewer verification.

Step 7 migrates Approvals to cards with linked titles, lifecycle chips, labelled
`dl.meta-list` summaries and a counter beside the heading. Money normalises
negative zero before formatting. Decision controls use danger-secondary for
negative moves and at most one primary per page; confirmation, input, version
and permission handling stay the same.

Notifications use flush cards of `.notice-item` links, with semibold titles,
muted times, an accent dot and hidden “Unread” text for unread items. The push
card follows with the card's `--space-4` margin. Its labelled toggle keeps the
existing permission/subscription requests and browser guidance, disables during
the request, and reports errors through `ui.formError`.

The palette keeps its dialog, focus trap and navigation guard. The input sits
in the padded header, results form a listbox with visible selection, and the
hint sits in the footer. It has no native clear or separate Close button.
Desktop uses `--measure-palette` at 10vh from the top; phones use the full-screen
md dialog. All new styles use existing tokens and section 3.23 components.

Text changes: approval summary field titles are now visible, the “N waiting”
chip becomes a numeric counter, and unread notifications gain hidden “Unread”.
The palette listbox gains the accessible name “Search results”. Existing empty,
push, decision and search guidance wording is preserved. The notification empty
message is split into a title and description. Source checks cover these
components, negative-zero formatting, and retained request/navigation paths.
The four-variant approvals, notifications and palette screenshot checklist
remains reviewer work.

Step 8 migrates Settings, Remote access, Contract, Changes, Assets, Connect,
setup/sign-in and the template picker to shared components. People, keys
and assets have header rows and `cardsOnPhone` tables. People access
selects and labelled role toggles still save immediately; reset passwords retain
the masked prompt. Access descriptions use definition lists inside a card.
Contract and summary controls have visible associated labels. Remote status uses
success/info/danger banners, retaining detached-page polling guards and immediate
token clearing. Changes and asset uploads have no primary action. Remote access also
has a "Sign-in gate" card (plain words from `gate` in the status, shown also when changes
are not allowed here, no header names); `ui/fixtures/capture-gate.js` fakes the status for
four states (gate seen with AI clients past it, seen without, not seen, off and not seen).

Sign-in and setup use non-dismissible sign-in-layer dialogs containing cards and
associated fields, with the local logo and app name above the title. Setup hides
the empty sidebar until account creation succeeds. Template choices remain
keyboard-operable action cards. `card-image` and `file-preview` are Card and File
component subparts; both use existing tokens. Warning chips optionally carry the
alert icon. Connect instructions are grouped in cards.

Text changes are the visible field labels and table headings (Name, Access,
Roles, Actions; Version, Applied at, Applied by, Note; Preview, Title, Used by),
the asset file control's “Choose a file or drop it here” and type/size hint,
and the new “Copy” action. “Copy this key now. It is not shown again.” is split
into the specified banner title “Copy this key now” and text “It is not shown
again.” The key name clears after creation. Logo/app-name text is shown above
auth titles. Existing instructions, errors, permissions, endpoints and navigation
are preserved. Audit already uses the shared components from Step 4.

The final inline-style exceptions are removed. `ui_tests` remains registered in
`main.rs`; Step 8 adds checks for admin tables, key disclosure, auth and remote
guards. The remote token assertion now pins the exact `ui.input` password control
with `autocomplete:'new-password'`. Run `cargo test -p basewright ui_ -j 4`,
`cargo test -p basewright remote_ -j 4`, and the JS parse check. The four-variant
screenshots and interactive label/keyboard review remain reviewer verification.
Step 9 removes unused CSS and all compatibility token aliases, while retaining
classes that still have JS users and the newer read-list, field-row and words-only
sidebar rules. `.empty-note` has no remaining user and is removed. Remaining base
sizes use tokens without changing their values. UI text and JavaScript behaviour
are unchanged. The class and literal-size checks are enabled; full-gallery visual
and interactive verification remains reviewer work.
