---
name: template-builder
description: Build or update a Basewright gallery template (templates/<id>/). Use when asked to build a new use case as a template (WMS, accounting, HR, ...), add one to the gallery, or refresh a template's screenshots or cost record. Lists every file a template must ship, the plumbing to wire it in, how to test it, and the engine-change rule.
---

# Building a Basewright template

A template is a ready-made app in the gallery: `templates/<id>/`. Model it on
`templates/accounting/` and `templates/wms/`. For contract syntax, read
`skills/basewright/SKILL.md`.

## The rule on the engine

Never change the core engine (`crates/`, other than the template plumbing
below) without the owner's yes. When the template needs something the
engine lacks, work around it in the contract, then propose the engine change
on its own: the gap, what the capability is for, other use cases beyond this
template, and the workaround in use. Build it only after the owner says yes,
in its own PR with its own tests. The template PR carries no engine change.

## What every template ships

| File | What it holds |
|---|---|
| `contract.yaml` | The app. `app.title`, `app.version`, a one-line `app.description` (shown on the gallery card). Roles for each kind of user plus a bot role for automations. |
| `starter.jsonl` | Optional starter records (fixed ids such as `acc-1100`), offered by the gallery and loaded with `basewright import`. Embed the file and name it in `crates/basewright-core/src/starter.rs`; records with files load by import only. |
| `README.md` | Screenshots first, then what is in it, how its key flow works (ledger, stock, ...), setup steps, roles, known limits, and **Engine findings**: each gap, its workaround and its status (proposed / PR / merged). Link `cost.md`. |
| `cost.md` | **Required.** Build cost with and without Basewright; see below. |
| `screenshots/` | PNGs of every main screen, list, form, report, approval inbox, phone view and each printed document (PDF rendered to PNG). Quantize to 128 colours; keep the folder around 1 MB. |

## cost.md: the cost declaration

Record it when the template is first built, and add a dated section when a
large change is made. Copy the shape of `templates/accounting/cost.md`:

1. **Summary table**, two columns: *Basewright + LLM (actual)* and *Pure LLM, no
   Basewright (estimate)*. Rows: what gets written (contract lines and tokens vs
   the bespoke backend/UI lines), output tokens, input tokens (mostly
   cached), time to a reviewable PR, what was tested. End with the ratio
   (N x fewer tokens, N x less time).
2. **How the numbers were made.** Say which numbers are measured and which
   are estimates. There is no exact token meter in a session: estimate
   output from what was written (bytes / 4 for YAML) plus tool calls and
   replies; input from context size times turns. Size the pure-LLM path
   against the engine features the template uses (count lines in `crates/`
   and `ui/index.html` on main, take the share the template needs, ~25
   output tokens a line, with fix rounds).
3. **What this leaves out**: engine work found along the way, running cost,
   later changes.

Track time from the first commit of work to the PR opening, and note when CI
first went green.

## Website and wiki templates (headless CMS)

Start from `templates/cms` and its Next.js site in `examples/cms-site`. Use the
engine's opt-in website features rather than workarounds; each is described in
`skills/basewright/SKILL.md`:

- `history: true` on content entities (what each save changed, MCP `record_history`)
- `code: { from: title, style: slug }` for web addresses
- `public:` on image fields (served at `/media/{id}`), with `sizes:` for responsive widths
- `format: markdown` bodies with `images:` for inline images
- `type: refs` for tags and related items
- `preview:` for draft links to the site
- `order:` for hand-set page order (wikis, menus)
- top-level `webhooks:` plus a `webhook:` automation to refresh the site
- top-level `forms:` for public contact or registration forms
- search with `match=words` for the site's search box

The site reads with a server-side key (`site_bot` role), never from the browser.

## Plumbing (part of the template PR)

- `crates/basewright-core/src/lib.rs`: add the id to `template_text` (an
  `include_str!` of the contract) and to `template_ids`, and the
  `/assets/template-<id>.jpg` route.
- `ui/assets/template-<id>.jpg`: gallery card image, 472x165, and add the id
  to `TEMPLATE_IMAGES` in `ui/index.html`.
- `crates/basewright/src/<id>_template_tests.rs` plus `#[cfg(test)] mod` in
  `main.rs`: the contract passes the check, the gallery offers it, and its
  core flow holds on a real database (each role allowed and refused where it
  should be, totals that must balance do).
- `scripts/smoke.py`: add the id to the templates check and assert its
  entity count.
- Tests that look templates up must find them by id, not by position: the
  gallery sorts by id.

## Testing it locally

1. `cargo build --release`, start a server on its own port with the
   template, import `starter.jsonl`, create one user per role (use
   `127.0.0.1`, not `localhost`).
2. Write an end-to-end script over REST that walks the real flow as each
   user, including what each role must be refused. All checks must pass.
3. Screenshot every screen with Playwright (`chromium.launch()`, no
   install), and each document via
   `/api/v1/documents/<Entity>/<id>/<doc>?format=pdf` then
   `pdftoppm -r 110`.
4. Time the contract check (server start). Over about 1 s is an engine
   finding.
5. `cargo test -p basewright <id>_template`, `cargo test -p basewright-core`,
   smoke (`cargo build` first: it uses `target/debug/basewright`).

## PRs

- One PR for the template and its plumbing; one PR for each engine change.
- Merge only when the owner asks, and not while another session is cutting a
  release; wait for it to land.
- After an engine change merges, update the template README's Engine
  findings and retake the screenshots.
