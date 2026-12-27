<p align="center"><img src="ui/assets/icon.png" width="72" alt=""></p>

# Basewright

**The contract is the app. AI proposes, owners approve, the engine enforces.**

Basewright is a small backend for business apps that AI can extend safely. One
file, the *contract*, defines your data, rules and workflow. One program
serves a ready-to-use screen, a REST API and an AI connection (MCP) on top of
it. AI can propose changes to the app; nothing goes live until an admin
approves it, and no stored data is deleted by a change.

> Status: early build (v0.0.x), suitable for trials and small teams. "Basewright"
> is a working name. See [what is not built yet](#not-built-yet).

| | |
|---|---|
| ![Records grid](docs/images/03-records-grid.png) | ![A change waiting for approval](docs/images/05-change-approval.png) |
| Work with records in a grid and form | AI or a developer proposes; an admin approves |

## Who it is for

- **Business owners** who want a working CRM or operations app quickly, want
  to ask AI for new fields and rules, and want to approve each change in plain
  language without risking their data.
- **Developers and agencies** who want a backend they do not rebuild per
  project: contract in git, a stable REST/MCP surface, and a safe path for
  AI-assisted changes from local testing to production.

## Build your app with an AI coding tool

Install Basewright (below), then in an empty project folder:

```bash
basewright skills install
```

Open that folder in your AI coding tool (Codex, Gemini CLI, Claude Code,
Cursor, Copilot or another that reads `AGENTS.md`) and describe the app you
want ("track customers, jobs and technicians; technicians see only their own
jobs"). The AI writes the contract, tests the rules and roles, builds your
front-end on Basewright's API, and starts it.

## Start in five minutes (no coding)

Basewright reads `BASEWRIGHT_*` environment variables first and uses the corresponding `KEELSON_*` variables when the new names are unset.

1. **Install it.** On Windows, in PowerShell:

   ```powershell
   irm https://raw.githubusercontent.com/ossmalaysia/basewright/main/install.ps1 | iex
   ```

   On macOS or Linux:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/ossmalaysia/basewright/main/install.sh | sh
   ```

   Or download the program for your computer from the **Releases** page.
   If you have Node.js, `npm install -g @ossmalaysia/basewright` works too.

2. **Run it** in an empty folder:

   ```bash
   basewright serve
   ```

   If another terminal says `basewright` is not recognized, close it and open a
   new one: it was open before the install.

3. **Open** `http://localhost:8080`. The first person in creates the admin
   account.

   ![Create the admin account](docs/images/01-create-admin.png)

4. **Build your app.** Connect Claude or ChatGPT and answer its questions. It
   sends you a first version, and nothing goes live until you've checked it.
   The page leads you [step by step](docs/first-app.md).

   Or start from a ready-made app: CRM, [Distribution ERP](templates/distribution/README.md), [Human Resources](templates/hr/README.md), Accounting, Company website, Warehouse or an empty one.

   ![Build your app, step by step](docs/images/02-build-your-app.png)

5. **Use it.** Add companies and deals. The rules are enforced for everyone,
   on every screen and for every AI client. Press **Explain** on a record to
   see how a value was calculated.

   ![A rule refusing a change, with the explanation](docs/images/04-rule-and-explain.png)

6. **Add your team** in **Settings → People**.

   ![People and roles](docs/images/06-settings-people.png)

To keep it running after you close the terminal, [run it as a service](#run-it-as-a-service).
To let staff reach it from outside the office, see
[sharing it with your company](#sharing-it-with-your-company).

## Roles

| Role | Can |
|---|---|
| Staff | Read and write records, explain, see the audit log |
| Builder | Also read the contract and propose changes |
| Admin | Also approve, reject and roll back changes; manage people and API keys |

The first account on a new server is the admin. An AI client acts as the
person who connected it and is capped at Builder: it can propose a change but
never approve one.

Those three decide what a person may do to the app. **Who sees which records
and fields** is set in the contract, with roles of your own:

```yaml
roles:
  sales:   { title: Sales }
  manager: { title: Sales manager, inherits: [sales] }
entities:
  Deal:
    fields:
      owner: { type: user, default: current_user }
      cost: { type: money, read: [manager], write: [manager] }
    access:
      - { roles: [sales], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [manager], allow: [all] }
```

Sales people then see only their own deals and never the cost; managers see
everything. The same rules apply on the screen, through the API and to any AI
client. Settings shows a plain "who can do what" summary.

A lifecycle move can need a role, check who is making it, and record who did:

```yaml
- name: approve
  from: [Submitted]
  to: Approved
  roles: [manager]
  guard: "requested_by != user.name"
  message: "You cannot approve your own request"
  set: { approved_by: current_user, approved_on: today }
```

Only managers may approve, never their own request, and Basewright fills in who
approved it and when.

## Changing the app

1. **Propose** a new contract: from the **Contract** page, from an AI client,
   or from a developer's machine with `basewright propose`.
2. **Review**: Basewright shows what changes in plain language and what it means
   for existing data. It also flags a new text field whose name suggests
   another type (a status, an email, an amount, a date), so AI clients give new
   fields a proper type and rules.
3. **Approve**: an admin presses *Approve and apply*. It is live on the next
   request, with no restart. Every version is kept and can be rolled back.

Removing a field or entity hides it; stored values are kept and return if it
is restored.

## Connect an AI client (Claude, ChatGPT, Gemini, Cursor or any MCP client)

![Sign-in page shown when an AI client connects](docs/images/08-ai-sign-in.png)

Add `https://<your-address>/mcp` as a custom connector in Claude (or
`claude mcp add --transport http basewright <url>` in Claude Code). Basewright shows
its sign-in page; the person signs in with their own account and chooses what
the client may do. Every action is recorded under that person's name. The
**Connect** page inside Basewright shows the exact steps for your server.

An app with nothing in it leads you through connecting and
[building the first version](docs/first-app.md) with Claude or ChatGPT.

Clients that support [MCP Apps](docs/mcp-apps.md) can show quick answers
and open a workspace inside the conversation. Use Basewright's shared forms
to create records and handle approvals, review changes in a grid, browse a
board or calendar, and check documents and downloads. The same access rules
and audit trail apply across contracts. Available controls depend on your
permissions and the host's capabilities.

Any MCP client also gets Basewright's guides: the resource `basewright://app/guide`
(this app's records, moves, what needs approval and how errors work, as the
person may see them) and, for a build connection, `basewright://skills/basewright`
and `basewright://skills/port`, with the prompts `work-with-this-app`,
`build-an-app` and `port-an-app`.

## For developers

### Build an app with an AI coding tool

An AI coding tool can build a front-end (for example Next.js) and its Basewright
backend together, test them locally, then propose the backend change to your
real server.

```bash
npx @ossmalaysia/basewright skills install
```

That puts [the Basewright guide](skills/basewright/SKILL.md) and [the port
guide](skills/basewright-port/SKILL.md) where each tool reads them: a marked
section of `AGENTS.md` and `GEMINI.md` (the rest of those files is left
alone), Claude Code skills and Cursor rules. `--for agents|gemini|claude|cursor`
narrows it; `basewright skills print` writes a guide to stdout for anything else.
Then ask your AI tool for the app. It will:

1. run `basewright dev`, a local backend that reloads `contract.yaml` on every
   edit and needs no sign-in on that machine;
2. edit the contract and build the front-end against the REST API
   (`/api/v1/openapi.json` describes it);
3. test the two together;
4. run `basewright diff` and `basewright propose` against your real server, where
   an admin approves.

![Example Next.js front-end on Basewright](docs/images/09-nextjs-example.png)

[`examples/nextjs`](examples/nextjs) is a working example. Front-ends call
Basewright from their server side with an API key (Settings → API keys); browsers
on other origins are refused. With one key, the audit log shows the front-end
rather than the individual person.

### The contract

```yaml
basewright: 1
app: { name: crm, title: CRM }
entities:
  Deal:
    fields:
      title: { type: text, required: true }
      stage: { type: enum, values: [Lead, Qualified, Proposal, Won, Lost], default: Lead }
      amount: { type: money, required: true }
      probability: { type: number, default: 10 }
      lost_reason: { type: text }
    computed:
      weighted_amount: { type: money, expr: "amount * probability / 100" }
    invariants:
      - { id: amount_non_negative, expr: "amount >= 0", message: "Deal amount cannot be negative" }
    lifecycle:
      field: stage
      initial: Lead
      states: [Lead, Qualified, Proposal, Won, Lost]
      transitions:
        - { name: qualify, from: [Lead], to: Qualified }
        - { name: lose, from: [Lead, Qualified, Proposal], to: Lost, guard: "lost_reason != ''" }
```

The full reference is in [the skill](skills/basewright/SKILL.md); the complete
CRM is [`templates/crm/contract.yaml`](templates/crm/contract.yaml).

### Reusable contract features

- Declare [named file exports](docs/exports.md) with columns, filters and optional roles. Choose **Export** on a list or browse **Downloads → Available exports**. Native servers can [prepare files in the background](docs/downloads.md), send a private in-app notice and run scheduled exports. The server applies access checks and records the output digest.
- Use [working days, threshold tables and integer ratios](docs/spec.md#5-expression-language) to calculate quantities from configurable schedules or date ranges. An entity's `no_overlap` rules can prevent conflicting reservations in each group.
- Calendar views and [approval inboxes](docs/approvals.md) can continue to the next page. [Scheduled automations](docs/design-automations.md) support a day of the month or the last day.
- An authorized transition can [suspend a linked account](docs/account-suspension.md). An administrator can reactivate it in **Settings → People**.

### Attachments

A `file` field holds a file, or several with `multiple: true`.

```yaml
quote: { type: file, label: Quote, accept: [pdf, image/*], max_mb: 10, multiple: false }
```

Upload first, then set the field to the returned id:

- `POST /api/v1/files` with the raw file as the body and the headers
  `X-Filename` (percent-encoded) and `Content-Type`. It returns
  `{ id, name, mime, size, sha256 }`. Until a record uses it, the file is
  visible only to the person who uploaded it.
- `GET /api/v1/files/{id}` downloads it. It follows the record's access rules:
  if the caller cannot read the record or the field, the answer is 404.

A record read gives `{ id, name, mime, size }` for the field. Send the id on
create or update; send `null` to remove the file. Where the files are
kept is a server setting, not part of the contract: the program and container
use a `files/` folder next to the database; the Cloudflare Worker uses an R2
bucket bound as `FILES` ([how](docs/deploy-cloudflare-worker.md#attachments)),
and answers 501 without one. Uploads are limited to 10 MB unless you set
`BASEWRIGHT_MAX_UPLOAD_MB`.

Set `BASEWRIGHT_MAX_RECORDS`, `BASEWRIGHT_MAX_FILES_MB` and `BASEWRIGHT_LIMIT_MESSAGE` to [limit additions](docs/limits.md).

The person who runs the server can set `BASEWRIGHT_LIVE_POLL_SECONDS` to a whole number from 3 to 60. This sets how often open screens check for updates when the stream is unavailable.

### Documents and assets

An entity can declare documents, such as a quotation or an invoice, as a
short `layout` of blocks in the contract (header, boxes, a table of lines
with totals, terms, images, text), which Basewright draws as HTML and as a PDF
of its own making, with no browser; a free HTML `template` is the advanced
option. Each says who it is for: a `customer` or
`supplier` document never shows a field with a `read` list (such as cost),
whoever prints it. On a move such as `issue` the document is kept exactly as
it was, and a re-issue keeps a new version.

```yaml
assets:
  logo: { kind: image, title: Company logo, required: true }
entities:
  Quotation:
    documents:
      quotation:
        title: Quotation
        audience: customer
        freeze_on: issue
        lines: { entity: QuotationLine, via: quotation, sort: position }
        layout:
          - header: { logo: logo, title: QUOTATION, text: ["**{company_name}**"] }
          - table:
              rows: lines
              columns: [{ title: DESCRIPTION, text: ["**{title}**"] }, { title: AMOUNT, value: amount, money: true }]
              total: { label: TOTAL, sums: { amount: subtotal } }
```

`GET /api/v1/documents/{Entity}/{id}/{doc}` gives the HTML (a draft until it
is issued), `?format=pdf` the PDF, `?format=json` the data it shows. Logos, stamps and signatures are uploaded once by an admin on
**Build → Assets** (`PUT /api/v1/assets/{name}`), kept as versions that can be
restored. See the [skill](skills/basewright/SKILL.md#documents) for the blocks,
the template language and a full quotation.

### Commands

| Command | Purpose |
|---|---|
| `basewright serve` | Run the server (`--contract`, `--db` or `--database-url`, `--host`, `--port`, `--public-url`) |
| `basewright update` | Replace the program with the latest release (`--check` to only look, `--version v0.0.5` for a chosen one). Data and the contract are unchanged. |
| `basewright service install` | Install as an OS service that starts at boot |
| `basewright dev` | Local build-and-test backend with live reload |
| `basewright validate [file]` | Check a contract |
| `basewright pull` | Fetch another server's live contract to start a change from |
| `basewright diff` / `basewright propose` | Compare a contract with another server; submit it for approval |
| `basewright mcp` | MCP over stdio for a local AI client |
| `basewright backup --out <folder>` | Consistent copy of the database and contract while running |
| `basewright user …` / `basewright key …` | Manage accounts and API keys from the server machine |
| `basewright skills install` / `print` | Put the Basewright guides where AI coding tools read them (`claude-skill` still works) |
| `basewright templates` / `basewright init` | List templates; write one to a folder |

Every command also runs without installing, as `npx @ossmalaysia/basewright <command>`.

### Build from source

```bash
cargo build --release -p basewright
```

```bash
cargo test --workspace && python3 scripts/smoke.py target/release/basewright
```

`scripts/smoke.py` starts real servers and drives REST, MCP, OAuth, accounts,
change approval and the dev/propose flow end to end.

| Path | What |
|---|---|
| `crates/basewright-core` | Everything not tied to a platform: request handling, sign-in, access rules, records, changes, REST, MCP, OpenAPI, the database interface. Compiles to WebAssembly |
| `crates/basewright` | The native program: command line, socket loop, service mode, dev mode, SQLite and PostgreSQL drivers |
| `crates/basewright-worker` | The Cloudflare Worker: the core on Durable Object SQLite |
| `crates/basewright-engine` | Rule engine: computed fields, invariants, lifecycles, explain trace |
| `crates/basewright-expr` | Expression language: parser, evaluator, trace |
| `templates/`, `ui/` | Built-in templates; the single-file UI and its images |
| `skills/`, `examples/nextjs` | Guides for AI tools (build, port); example front-end |
| `npm/`, `install.sh`, `install.ps1` | npm launcher and install scripts |
| `Dockerfile`, `docker-compose.yml` | Container image; Basewright with an optional Cloudflare Tunnel |
| `docs/` | [Technical design](docs/architecture.md), [cloud deployment](docs/deploy-cloud.md), [operations](docs/operations.md), [performance baseline](docs/performance.md), [Cloudflare and Claude setup](docs/deploy-cloudflare.md), [product intents](docs/intents.md), [specification](docs/spec.md) |

## Run it as a service

So Basewright starts with the computer and keeps running. Needs administrator
rights (`sudo` on macOS and Linux, an elevated terminal on Windows).

```bash
basewright service install --dir /path/to/data-folder --port 8080
```

`basewright service status`, `stop`, `start` and `uninstall` manage it. Details,
backups and recovery are in [docs/operations.md](docs/operations.md).

An entity can also be filled from an outside source (first: a Microsoft 365 mailbox); see
[docs/connectors.md](docs/connectors.md).

An admin can also add **digital employees**: accounts a model works through, each with
roles, a manager, jobs and a memory, running on a model API, Claude Code or Codex; see
[docs/digital-employees.md](docs/digital-employees.md).

## Sharing it with your company

Basewright listens only on the local machine by default.

- [Sign-in links from a trusted site](docs/sign-in-links.md) let people open an app after signing in there.
- **In the cloud:** choose the database (the built-in SQLite file, or
  PostgreSQL such as Supabase or Render) and where the program runs. See
  [docs/deploy-cloud.md](docs/deploy-cloud.md).

  ```bash
  docker run -d -p 127.0.0.1:8080:8080 -v keelson-data:/data ghcr.io/ossmalaysia/basewright
  ```

- **On Cloudflare, with no server of your own:** the same logic compiled to
  WebAssembly, with the data in Cloudflare's built-in SQLite. Each release
  includes the built Worker, so deploying needs only Node.js. See
  [docs/deploy-cloudflare-worker.md](docs/deploy-cloudflare-worker.md).

- **From a machine in your office:** publish it through a Cloudflare Tunnel on
  your own domain. See [docs/deploy-cloudflare.md](docs/deploy-cloudflare.md).

Either way, create the admin account before you publish it.

People can install the screen as an app from Chrome. In desktop Chrome, links
to records then open in the app. Open screens update by themselves when
anyone changes a record, on the screen or over the API or MCP (on the
Cloudflare Worker they check every few seconds instead).

## Not built yet

What we may build next is in the [roadmap](docs/roadmap.md).

- Access rules based on teams or reporting lines ("my team's deals"). Rules
  can use the person's own name and roles, and values read through links
  ("jobs of the accounts I own").
- Single sign-on, email password reset, two-factor sign-in.
- Clean-up of files no longer attached to a record (they are kept).
- A parent's rules are re-checked when one of its lines changes only when the
  line's link says `part_of: true`.
- Emailing documents, and making many at once. A free HTML template has no
  PDF from the server (the browser saves it as PDF); layouts do. PDFs do not
  shape scripts that join letters (Tamil, Arabic).
- The full contract format in the specification (this build uses a simplified
  single file), commands, decision tables, automations, views, webhooks.
- Moving an existing SQLite workspace into PostgreSQL.
- AI chat inside Basewright. AI works through a connected client such as Claude.

## Security

See [SECURITY.md](SECURITY.md) for how to report a vulnerability.

## Licence

[Functional Source License 1.1, Apache 2.0 future licence](LICENSE)
(FSL-1.1-ALv2). Copyright 2026 Anchor Sprint Sdn Bhd.

In short: you may use, change and self-host Basewright for free, for your own
business and when you set it up for a client. You may not offer Basewright, or a
product built mainly from it, as a competing commercial service, such as a
hosted Basewright. Two years after each version is released, that version also
becomes available under Apache-2.0 with no such limit.

Versions up to and including 0.0.17 were released under Apache-2.0 and stay
under it.

Contributions are welcome under the [Developer Certificate of Origin](DCO); see [CONTRIBUTING.md](CONTRIBUTING.md).
