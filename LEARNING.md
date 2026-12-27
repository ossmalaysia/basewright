# Learning

What did not work, so it is not repeated. One line each:
`- <area>: <what failed> -> <do this instead> (<why>)`.
Keep it under 60 lines: merge, replace, or delete lines that code, tests or
docs now enforce. Hooks in `.claude/settings.json` prompt for entries.

- git: assumed branch was current -> `git fetch origin main` and compare before claiming a gap (concurrency had already merged)
- agents: parallel subagents hit the 5-hour usage limit -> resume them with SendMessage after reset, never respawn (work is kept)
- git: commits without `Signed-off-by` fail the `dco` check -> ask the owner; with their OK: `git -c user.name=.. -c user.email=.. rebase --signoff origin/main` + force-with-lease
- shell: `rm` in compound commands is blocked by the safety check -> write to a fresh file name instead of deleting
- approvals: `set` fields were editable after the move -> engine refuses changes to them outside their move
- documents: setting entity `access` aside for an outside audience let rollups/lookups/lines the viewer cannot read leak -> hide `outside_hidden` (read lists only) PLUS the viewer's own `access::hidden`, and filter lines by the viewer (documents.rs `hidden_for`)
- worker: re-running a request after fetching R2 bytes repeated committed writes -> core refuses with `fetch_needed`, keeping nothing it wrote, and the worker re-runs only then (`files::take_fetch_refused`)
- documents: a freeze worked values out with a plain `Loader`, so lines read the stored parent, not the write -> render inside a write with `Loader::with_pending` (as parts.rs does); in a batch, render at the end from the final records
- documents: anything shown for a kept version (list: filename, hash, size) leaks like the version itself -> gate it with `may_open`, as serving is
- worker: SQL `BEGIN`/`SAVEPOINT` is refused in a Durable Object -> transactions go through `transactionSync` (`Backend::scoped`); undo a trial with `Db::rehearse`, never with raw SQL
- worker: Durable Object SQLite takes at most 100 bound values per statement -> the Worker's backend packs longer lists into one JSON value (`bindings`); a swallowed query error had shown totals as 0
- pdf tests: lopdf `extract_text` returns nothing for CID (Identity-H) fonts -> read text back through each font's ToUnicode map (layout_tests `page_text`); `pdftotext` is the second opinion
- pdf viewer: a PDF in a `sandbox` iframe, or served with CSP `sandbox`/`object-src 'none'`, is blocked by browsers' viewers -> PDFs get `frame-ancestors 'self'` only and an unsandboxed frame (documents.rs `pdf_headers`, ui `viewDoc`)
- pdf: a row/box taller than a page emitted all its ops on every page it spans (quadratic: 40k lines = 66 s, 3 GB) -> each page takes only the ops whose extent meets it (`Pager::place_tall`), and chars/ops/pages are capped before the work
- pdf images: decoding a whole PNG into memory let a 280 KB file take ~714 MB -> refuse by header size first, inflate/convert/re-deflate a row at a time (Predictor 15), never hold samples uncompressed
- lookups: a linked record was loaded with all its rollups, so a line reading `quotation.tax_rate` re-summed every line on each write (quadratic: 199-line batch 7.4 s) -> work out its computed values only when a path reads one (`lookups::prefixes`), a `Loader` reads each record/children list once; pin it by rows read (`Db::reads`), not time
- postgres: a NULL parameter was sent as a text null, refused for a BIGINT column (`pdf_size` of a document kept without a PDF) -> `backends::AnyNull` accepts every type; test kept documents on PostgreSQL too (kept_import_tests)
- automations: a `move:` action sent as PATCH {state: to} let `find_move` make another transition to that state -> check the named move is in its `from` states and is the one `find_move` picks (`run::named_move`)
- access: a `where` on the linked entity made every lookup, total, `{link.code}` number and document across the link hidden or refused for scoped roles -> accept the link when the linked rule is the same condition seen through it (`access::reaches`/`implied`, compared by structure, whole conditions only); a `can` without the database would silently deny link rules, so `can` takes it and lists prefetch (`Links`)
- ui tests: `ui/*.test.cjs` are not in CI, and one case of `markdown.test.cjs` ("read and edit switches...") fails on main -> run `node --test ui/*.test.cjs` by hand and compare with main (a broken one merged unseen)
- ui checks: the app's service worker answered with the old page -> open the browser context with `serviceWorkers: 'block'`; to try an edited `ui/index.html` without a build, answer `/` with it and fill in `__BUILD__`
- ui texts: every change appended to the end of `ui/i18n/*.json`, so parallel pull requests clashed -> add new texts somewhere in the middle
- strict checker: a new contract setting was reported as unknown -> add it to `strict/settings.rs` in the same change
- limits: records written by new code were missing from the usage count -> code that inserts or deletes records directly calls `limits::change` in the same transaction
- approvals: a guard that reads the move's inputs can't be decided beforehand, so the request showed on too many people's lists -> put that rule in an invariant; to say nobody misses a request, compare the list with the waiting records
- guarantees: `never: { who: [role] }` breaks through accounts that also hold a stronger role -> use `only:` with the roles that may
- rollups: a total over records with many worked-out fields computes each one in full and made pages 4 to 5 times slower -> total over a light record that automations keep
- worker: crate `worker` stays at 0.9.0 -> 0.10.0's build changes the files in the release bundle that installers expect
- ci: "build (aarch64-apple-darwin)" cancelled with "not acquired by Runner" means GitHub had no Mac free -> re-run the failed job once
