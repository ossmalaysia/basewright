# CMS template: build cost

Recorded on 21 December 2026 for version 0.1.0.

| | Basewright + LLM (actual) | Pure LLM, no Basewright (estimate) |
| --- | --- | --- |
| What gets written | `contract.yaml` 437 lines (about 5,300 tokens), starter content 68 records (about 6,800 tokens), Next.js site 775 lines (about 9,000 tokens) | A CMS backend: data models, sign-in, roles and row rules, review and approval flow, approvals inbox, scheduled publishing, file uploads, audit log, admin screens for 13 content types, an MCP server for AI writers: about 7,000 to 10,000 lines. Plus the same Next.js site |
| Output tokens | about 35,000 (files above, tests, fixes, replies) | about 200,000 to 300,000 (about 25 tokens a line, with fix rounds) |
| Input tokens (mostly cached) | about 4 million | about 15 to 25 million |
| Time to a reviewable PR | about 2 hours | 3 to 5 working days |
| What was tested | 51 REST checks as five roles (publisher, writer, AI writer, site key, automations), a Rust test on a real database, the site built and every page rendered, forms and redirects | Would need the same, plus the backend itself |

Roughly 6 to 8 times fewer output tokens and 10 times less time.

## How the numbers were made

Line and byte counts are measured; tokens are bytes divided by 4. There is no
exact token meter in the session, so output tokens are estimated from what was
written plus tool calls and replies, and input from the context size times the
number of turns. The pure-LLM path is sized against the engine features this
template uses (records API, access rules, lifecycles and approvals, automations
with date triggers, files, the built-in screens and MCP), counting the share of
`crates/` and `ui/index.html` those features take on main.

## What this leaves out

The engine changes proposed alongside the template (record history, public
images, webhooks, slugs, Markdown prefill in the MCP app), hosting cost, and
later content changes.
