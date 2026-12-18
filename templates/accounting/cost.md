# What this template cost to build

Token spend and time to build this accounting system with Basewright and an LLM
agent, against an estimate for the same system built by the same agent with
no Basewright (a bespoke backend and UI).

Recorded 11 Dec 2026 for the first version of the template (PR #98).

## Summary

| | Basewright + LLM (actual) | Pure LLM, no Basewright (estimate) |
|---|---|---|
| What gets written | `contract.yaml` (1,409 lines, ~23k tokens), `starter.jsonl` (58 records), README, one Rust test | Backend, database schema and migrations, auth, roles and row access, audit trail, document locks, numbering, approvals, PDFs, REST API and UI: roughly 12–20k lines |
| Output tokens | ~60k | ~300–600k, counting fix rounds |
| Input tokens (mostly cached) | ~7M | ~30–80M |
| Time to a reviewable PR | 47 min (CI green at about 25 min of work) | 1–3 days of agent work, plus a security review of the ledger and role rules |
| Tested | 60 end-to-end checks as five users, Rust template test, smoke test (348 checks) | Would need the same tests written from scratch |

Roughly **5–10x fewer tokens** and **20–50x less time** with Basewright.

## How the numbers were made

- **Basewright + LLM** is this build: the contract, starter data, tests,
  screenshots and README, from a fresh checkout to an open PR. Output tokens
  are estimated from what was written (the contract is 89 KB, about 23k
  tokens) plus tool calls and replies. Input tokens are estimated from the
  session's context size and number of turns; most of it is prompt cache.
  There is no exact token meter inside the session, so treat these as
  estimates to within about 30%.
- **Pure LLM** is sized against what Basewright already supplies and the agent
  did not have to write: about 54k lines of Rust engine and a 2.8k-line UI
  (measured on `main`, 13 Dec 2026). An accounting system needs only part of
  that, so the estimate takes 12–20k lines, written in several passes with
  fix rounds, at about 25 output tokens a line.
- Time for the pure-LLM path assumes the same agent working without stops.
  It leaves out the human review a hand-written ledger needs before anyone
  trusts it with real books: in Basewright the engine enforces that postings
  are written only by posting moves, that posted documents lock and that
  closed periods refuse new postings.

## What this leaves out

- Engine work found along the way. The slow contract check (#100) was one
  small core change and is not counted above.
- Running costs. Both paths need hosting; Basewright runs as one binary.
- Later changes. With Basewright a change is an edit to the contract, checked
  by the engine before it goes live; a bespoke system needs a code change,
  a migration and new tests each time.
