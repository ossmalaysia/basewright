# Operating Basewright

## Where the data lives

One folder holds everything for a workspace:

| File | What |
|---|---|
| `contract.yaml` | The live contract |
| `basewright.db` (+ `-wal`, `-shm`) | All records, accounts, keys, audit log, contract versions |
| `basewright-setup-code.txt` | Present only until the admin account exists |
| `performance.json` | Private recent server timings |

## Run as a service

Needs administrator rights: `sudo` on Linux and macOS, an elevated terminal on Windows.

```bash
basewright service install --dir /srv/basewright --port 8080 --public-url https://basewright.example.com
```

| Option | Default | Meaning |
|---|---|---|
| `--dir` | current folder | Data folder (created if missing) |
| `--port` | `8080` | Port on the local machine |
| `--host` | `127.0.0.1` | Address to listen on; keep the default behind a tunnel |
| `--public-url` | none | Public address, used for AI client sign-in |
| `--name` | `basewright` | Service name, to run more than one workspace |

```bash
basewright service status
```

`basewright service stop`, `start` and `uninstall` take the same `--name`.
Uninstalling leaves the data folder untouched.

| System | How it is registered | Logs |
|---|---|---|
| Linux | systemd unit `/etc/systemd/system/<name>.service`, runs as the user who ran `sudo` | `journalctl -u <name>` |
| macOS | launchd daemon `/Library/LaunchDaemons/com.basewright.<name>.plist`, runs as the user who ran `sudo` | `basewright.log` in the data folder |
| Windows | Windows service `<name>`, automatic start, runs as Local System | none yet |

The program must stay where it was when you installed the service. To
upgrade: stop the service, replace the program file, start the service.

### Finding an error someone reports

Every answer of 500 or more leaves one line in the log, on every kind of host:

```
basewright: request failed: PATCH /api/v1/customers answered 500 (db_error), request 3f2b8c1a-0d4e-4f6a-9b7c-1a2b3c4d5e6f
```

It names the kind of request, the status and the error's code, never a record,
a search or a person. The request id is there when a proxy in front sends
`X-Request-Id` (8 to 64 letters, digits and hyphens). Basewright sends the same
id back, and the message on screen ends with its first eight characters:
"Reference: 3f2b8c1a".

### First admin on a service

Open `http://localhost:<port>` on the server itself and create the admin. From
another machine you also need the code in `basewright-setup-code.txt` in the data
folder.

## Backup

Before real data goes in, open **Settings → Backups**. Choose R2, an
S3-compatible store, or a folder on another disk or network mount. Set the
daily time (UTC) and retention, save, and store the recovery key in a password
manager. Use **Check connection**, then **Back up now**. Review last success
and admin notifications. `basewright serve` checks the schedule each minute and
catches up after downtime.

`basewright backup --out <new folder>` makes a consistent unencrypted local copy
with the database saved as `keelson.db`. `basewright backup --to settings` runs
the saved encrypted backup settings.
Restore with `basewright restore <file> --key <recovery key> --out <new folder>`.
Never restore over the running app. See [Backups](backups.md) for setup, REST,
MCP, key rotation, the file format and recovery instructions.

## Performance

Open **Account → Performance** and choose a **Period**. It defaults to **All time**,
which shows the retained timings. Select a column header to sort both rankings,
or use **Sort by** on a phone. The page address keeps the period and sort order.

Use `GET /api/v1/performance` or the `performance_status` HTTP MCP tool with the
same optional parameters. Both require owner scope. The response contains no
person names, record contents, record IDs, search terms, query strings or SQL.

- `from` and `to` are inclusive app-local days in `YYYY-MM-DD` form. Either
  can be omitted to use the corresponding edge of retained history.
- `period=last-hour` or `period=last-24-hours` selects a rolling range ending
  now. The legacy `window=1h`, `window=24h` and `window=7d` still work. Use
  only one range form (`from`/`to`, `period` or `window`).
- `sort` accepts `name`, `count`, `p50`, `p95` (default) or `max`. `order`
  accepts `asc` or `desc` and defaults to ascending for `name` and descending
  for numbers. Name order uses the call label or the screen type and name.
  Numeric ties use ascending label order. Both rankings are sorted before
  each is limited to 100 rows. Invalid parameter values and conflicting
  ranges return `400 bad_request` with the field named.

- `available` is false on hosts without a timing store. `since` is the UTC
  time when measurement began. `cores` and `threads` describe the server's
  capacity.
- `from` and `to` give the inclusive UTC bounds after clipping to the last
  `kept_days` (7). When the requested dates fall entirely outside those
  bounds, `empty_range` is true and both timestamps give the nearest edge.
  `sort` and `order` echo the ranking used.
- `screens` lists up to 100 ranked screens. Each row has `screen`,
  `name`, `count`, approximate `p50` and `p95`, and `max`. The `network`,
  `server` and `drawing` fields are averages in milliseconds.
- `calls` lists up to 100 ranked calls. Each row has a safe
  `label`, `kind`, optional `entity`, `background` flag, `count`, HTTP 5xx
  `errors`, approximate `p50` and `p95`, and `max`. `wait`, `database`,
  `server_work`, `core` and `held` are averages in milliseconds. Server work
  is total time minus queue wait and database time. Core time includes
  database time. Held time is the time the call held the write queue.
  `queries` is the average number of successful read queries per call.
- `slow_calls` lists the newest 100 calls that took at least a second. Each
  has `at`, `label`, HTTP `status`, times in milliseconds (`total`, `wait`,
  `core`, `database`, `held`), `queries`, the queue `holder` if observed, and
  the latest sampled one-minute `load`. Load is null where unavailable.
- `moments` lists up to 20 runs of neighbouring five-minute slots with slow
  calls. Each has the first and last call times (`from`, `to`), `count`,
  `labels` and `causes`. A cause is a `kind` with an optional `holder`.
  `machine_busy` means the slot's load reached the core count. `threads_busy`
  means all request threads were answering. `waiting` and `database` mean a
  call spent at least half its time there. `server_work` means a call had none
  of those observations.

The server groups recent timings in five-minute slots and folds slots older
than 25 hours into hourly totals. The rankings include a whole slot when it
overlaps the chosen range. It keeps up to seven days and the latest
500 slow calls. Live refreshes stay out of the ranked calls. Body reads and
response sending are outside the timings. If the collection buffer fills,
the server drops measurements so it can keep answering requests.

`performance.json` is saved atomically every five minutes and on orderly
stop, beside the SQLite database or beside the contract for PostgreSQL. A
missing or damaged file starts a new history.

The screen sends openings to `POST /api/v1/performance/screens` as an object
with a `screens` array. Each entry has `screen`, `name`, `total`, `network`,
`server` and `drawing`. Any signed-in person can send it with a same-origin
browser session. API keys and OAuth credentials receive 403, including those
used by the AI agent over MCP. Requests without sign-in receive 401. The body
may contain up to 20 entries and be at most 16 KB. Times must be finite and
non-negative and are clamped to 60,000 ms. `list`, `record` and `new` use a
contract entity name, `calendar` uses a contract calendar view name, and
`page` uses a built-in page name. Unknown names are silently dropped with
the same 204 response as accepted entries.

Screen timings use their own slots and the same retention and percentiles as
calls. Each slot keeps up to 400 screen labels. The store keeps aggregate
counts and times, with no person names, record IDs or URLs. Reporting opens
no records, writes nothing to the database, skips the write queue, and stays
out of `calls`. A host without a store accepts valid reports and discards them.

Native API answers carry `Server-Timing: app;dur=<milliseconds>` with one
decimal, including the time spent waiting for the write queue. The live stream
and 401 answers omit the header. For a screen, total starts at navigation (at
page load for the first screen) and ends two animation frames after the page
function completes. Waiting is the union of the API call spans contained in
that opening, with live checks excluded. The server share is the sum of the
reported server durations, each capped at its call's length, divided by the
sum of all those call lengths. Multiply waiting by that share for server time.
The rest of waiting is network time, and total minus waiting is drawing time.
A call with no timing header contributes its length and zero server time.

## Connectors

An entity can be filled from an outside source, such as a Microsoft 365 mailbox. Its
connection settings are private files beside the database (`connectors/`, mode 0600, never in
the contract or git); set them up in Settings > Connectors. See [Connectors](connectors.md).

## Recovery

Run these on the server, as the user that owns the data folder, with `--db`
pointing at its `basewright.db`.

| Problem | Command |
|---|---|
| Admin forgot the password | `basewright user reset-password --name <admin> --db <path>` |
| No admin can sign in | `basewright user add --name <new> --role owner --db <path>` |
| A change broke something | Contract page → Versions → *Roll back to this* |
| See who has access | `basewright user list --db <path>`, `basewright key list --db <path>` |

## Limits to plan around

- Intended for a small team. Several threads answer requests (one per processor, up to 8; set `BASEWRIGHT_WORKERS` to change it), so a slow list does not hold up the rest. Changes are saved one at a time.
- SQLite on local disk. Keep the data folder off network drives.
- Scheduled backups need the server to be running (on Cloudflare, [a backup bucket](deploy-cloudflare-worker.md#backups)); there is no high availability.
