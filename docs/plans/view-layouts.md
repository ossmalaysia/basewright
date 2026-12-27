# Charts and dashboards on views (approved 2026-12-26)

## Why
A view is a named total, and until now it could only be shown as a table or a
calendar. The owner decided on 2026-12-26 that charts and dashboards are built in,
as more view layouts. This replaces the older non-goal ("no dashboards, charts") in
`docs/intents.md` and the first lines of `docs/plans/views.md`. Custom pages and
theming stay out.

The engine works out every number. A layout says how to show the result, so the
screen, REST, MCP and contract tests all read the same figures under the same access
rules. This plan covers the engine. [View screens](view-screens.md) covers the built-in charts and dashboard pages.

```yaml
app: {currency: MYR}
roles:
  finance: {title: Finance}
entities:
  Invoice:
    fields:
      issued_on: {type: date}
      status: {type: text}
      customer: {type: text}
      currency: {type: text}
      total: {type: money, currency: currency}
      open_amount: {type: money, currency: currency}
      age: {type: text}
    access:
      - {roles: [finance], allow: [read]}
  Deal:
    fields:
      closed_at: {type: datetime}
      status: {type: text}
    access:
      - {roles: [finance], allow: [read]}
views:
  sales_by_month:
    label: Sales by month
    on: Invoice
    where: "status != 'VOID' && currency == 'MYR'"
    date: issued_on
    period: last_12_months
    compare: previous_year
    filters: [customer]
    group_by: ["month(issued_on)"]
    measures: { sales: "sum(total)" }
    layout: line

  win_rate:
    label: Win rate
    on: Deal
    date: closed_at
    group_by: []
    measures:
      won: "count(status == 'WON')"
      closed: "count()"
      rate: "percent(won, closed)"
    layout: number
    chart: { show: rate }

  receivables_ageing:
    label: Receivables ageing
    on: Invoice
    where: "open_amount > 0 && currency == 'MYR'"
    group_by: [customer, age]
    measures: { owed: "sum(open_amount)" }
    layout: pivot
    chart:
      columns: age
      order: { age: [Not due, 1-30 days, 31-60 days, 61-90 days, Over 90 days] }

  owner_dashboard:
    label: Owner dashboard
    layout: dashboard
    period: this_month
    filters: [customer]
    tiles:
      - { view: win_rate }
      - { view: sales_by_month, width: 3, period: last_12_months }
      - { view: receivables_ageing, width: 4, label: Who owes us }
```

A view that uses none of the new settings must give byte-for-byte the same result as
today, apart from the raised record limit and the omission of `of` on hidden measures.
The definition can name a field the caller cannot read.

## 1. Date buckets
Add `week(f)`, `quarter(f)` and `year(f)` beside `month(f)` and `day(f)`, for the same
own date or datetime fields and in `app.timezone`.

| Bucket | Value | Note |
|---|---|---|
| `week(f)` | `2026-W52` | ISO week, Monday first; the ISO week-year, so 1 Jan can be `2026-W53` |
| `quarter(f)` | `2026-Q4` | calendar quarter |
| `year(f)` | `2026` | text, as the other buckets are |

`summarize` rows keep `list_filter` for all five, using the first and last day of the
bucket.

## 2. Grouping by a linked field
`group_by: [customer.region]` follows one stored `ref` field to a stored non-file field
of the linked record. If that field is itself a `ref`, group by its id and add the
access-checked label. One link only. The row key is the entry as written
(`"customer.region"`), with `"customer.region_label"` for a ref.

- Withhold the view when the link field, the linked entity or the linked field is
  hidden from the caller, as for a hidden group today.
- A record whose linked record is missing or not readable by the caller groups under
  null. Missing and unreadable must look the same. The totals still include it.
- Read the linked records in batches with row and field access applied, the way
  calendar link paths do. Never one query per record.
- `summarize` accepts these too and answers hidden and unknown paths with the same
  400 `unknown_filter`. Its rows have `list_filter: null` when a group is linked,
  because a list cannot be filtered that way.

## 3. Measures

| Written as | Gives |
|---|---|
| `count()` | all matching records |
| `count(<expression>)` | records where the expression is exactly true |
| `sum(f)` | total across matching records |
| `sum(f, <expression>)` | total of `f` over records where the expression is exactly true |
| `avg(f)` | average over records with a value |
| `min(f)`, `max(f)` | lowest, highest value |
| `ratio(a, b)` | measure `a` divided by measure `b` of the same view |
| `percent(a, b)` | the same times 100 |

- `f` is an own number or money field. The expression follows the rules of `where`
  (own fields only, evaluation error = not counted). Parse the comma in
  `sum(f, expr)` at the first comma; `f` is a plain name.
- `a` and `b` name other measures of the view that are not themselves `ratio` or
  `percent`. A zero or empty divisor gives null, never an error.
- Money averages round to 2 decimals, number averages to 4, `ratio` to 4 and
  `percent` to 2. Work from the unrounded totals. `min` and `max` return the stored
  value. Empty sums are zero. Empty averages and extremes are null.
- `<measure>_empty` keeps its meaning for `sum`, `avg`, `min`, `max` and is 0 for
  the others.
- The currency rule covers every money measure, including `avg`, `min`, `max` and a
  `ratio` or `percent` of money measures.
- `summarize` accepts all of these except the forms with an expression: callers still
  never submit expression text.
- A measure is hidden when its field, any field in its expression, or either measure
  it divides is hidden, both by role and by the per-record field grants worked out
  during the run.
- Result metadata gains `type` (`count`, `number`, `money` or `percent`) and, for
  money, `currency` (a fixed code) or `currency_field`. A `ratio` of money by a
  non-money measure is `money`; other ratios are `number`.

## 4. Period and comparison
`period` is the range used when the caller gives neither `from` nor `to`. It needs
`date`. Values: `today`, `this_week`, `last_week`, `this_month`, `last_month`,
`this_quarter`, `last_quarter`, `this_year`, `last_year`, `last_7_days`,
`last_30_days`, `last_90_days`, `last_12_months` (this month and the 11 before it).
`this_*` runs to the end of the period, using the engine clock and `app.timezone`.

A caller may also pass `period` on a dated summary or dashboard.
`all` clears the range. `period` together with `from` or `to` is a 400. An existing view whose
`filters` declares a field called `period` keeps today's meaning; a dashboard or a view
that sets `period` or `compare` may not declare such a filter.
The result’s `date` gives the bounds and any named `period` used.

`compare: previous_period | previous_year` needs `date`. It applies when both ends of
the range are known whole days; otherwise the result says `compare: null`.

- `previous_year`: both ends one year earlier; 29 Feb becomes 28 Feb; a range that
  ends on the last day of a month still ends on the last day.
- `previous_period`: if `from` is the first of a month, go back as many months as the
  range touches and keep the end day (the last day stays the last day, and a day that
  does not exist becomes the last day). So 1–25 Dec compares with 1–25 Nov, and
  1 Oct–31 Dec with 1 Jul–30 Sep. Otherwise take the same number of days just before.
  For `today`, `last_7_days`, `last_30_days` and `last_90_days`, shift both ends back
  1, 7, 30 and 90 days respectively, even when the range starts on the first.
  For `this_week` and `last_week`, shift both ends back 7 days after cutting an
  unfinished week at today.
- An unfinished current period: when `to` is after today and `from` is not, compare
  up to today only, so that this month so far is set against the same days last month.
  When `previous_period` shifts by months, count the months in the full range from
  `from` to `to`, then shift the range ending today by that many months.
  The main figures still use the full range. Report the bounds used.
- Each row gains `_previous: {measure: value}` and `_change: {measure: percent}`
  rounded to 2 decimals, with zero written as 0. A null on either side gives null.
  For a percent measure, `_change` is the difference in points even when the earlier
  value is zero, and the metadata says so. For other measures, divide the difference
  by the absolute earlier value and multiply by 100. A zero divisor gives null.
- When comparison stops at today, `_compared` gives the figure used for each
  visible measure whose rounded value through today differs from the full figure.
  Include null when the shorter range has no value. Omit the key when nothing
  differs or the range is complete. This applies to rows, including `_other`, and
  all totals, using the combined records for each figure.
- Rows are matched by group value. A group that is a bucket of the `date` field is
  matched by position from the start of its own range instead, so December this year
  sits beside December last year.
- A group present only in the earlier period appears with zero counts and sums and
  null for the rest. `where` and filters are the same for both ranges.
- The result has `compare: {to: previous_year, from, to_date}` with the range used.
- Both ranges are read in one snapshot. Access is applied to each on its own.

## 5. Layouts
`layout` accepts `calendar`, `number`, `bar`, `line`, `donut`, `pivot` and
`dashboard`. Omit `layout` for a table. Tables accept `chart.order`.
Options sit in `chart:`. Unknown keys are errors.

A currency field in `group_by` (the `currency:` of a money measure) never becomes an
axis or a series: it splits the view into one chart per currency. "Groups" below means
the entries other than those.

| Layout | Groups | `chart` keys |
|---|---|---|
| `number` | none | `show`, `better` |
| `bar` | 1 or 2 | `show`, `stacked`, `order`, `better` |
| `line` | 1 or 2; the first is a date bucket | `show`, `order`, `better` |
| `donut` | 1 | `show`, `order` |
| `pivot` | 2 to 5 | `columns` (required, one entry), `order`, `show` |

- The first group is the axis, the second the series. `show` is a measure name or a
  list of up to 4 distinct names (`number`: one). It defaults to the first
  measure. A bar or line with two groups shows one measure.
  Measures shown together must have the same `type`: one axis, never two.
- `stacked: true` needs two groups and a `count` or `sum` measure. `donut` needs a
  `count` or `sum` measure.
- `better: up | down` on a number, bar or line marks which direction is good.
  The engine leaves this unset unless the contract specifies it.
- `order: {entry: [values]}` lists values in the order to show them. Unlisted values
  follow, sorted. On an enum field the declared order is the default. `order` also
  works on a table view.
- Lines run in date order. Sorting by an entry orders that entry. A measure
  sort ranks bar and donut axes and pivot rows. It also ranks pivot columns
  unless they have `chart.order`, date buckets or a declared choice order,
  and bar or line series unless they have `chart.order`.
- Each group that `sort` leaves out keeps its default order: buckets and ordered
  entries in their own order, anything else by the first measure this person can
  see, largest first.
- `line`, and `bar` on a bucket, include every bucket between the ends of the range
  (or the first and last with data), so a quiet month reads as zero.
  More than 400 buckets per currency or 50,000 groups across currencies after filling
  gaps gives 422 `too_many_buckets`.
- `limit` counts axis values per currency: default 12 for `bar`, 6 for `donut`, 100 rows for
  `pivot`; buckets are never cut by it. What is cut from a bar or donut is added up in
  one last row per currency (and series) with `_other: true` and null for the axis
  value. Series beyond the first 8 are joined the same way. When a bar or donut axis
  or a bar or line series follows a choice field’s declared order, keep the largest
  values of the first shown measure the caller can see in each currency, with null
  last. Break ties and draw the kept values in declared order. An explicit `order`
  for that entry or a `sort` that applies to it decides what to keep instead.
  `_other_by` gives the counts joined per dimension in each currency, and
  `_groups` gives the axis count if joined, otherwise the series count.
- A pivot orders each level within its parent by that level's order or totals.
  Its `limit` counts row combinations per currency and defaults to 100, with up to 1,000 allowed.
  A pivot has at most 50 columns per currency (422 `too_many_columns` beyond).
- Return `totals` (one row per currency) for
  each number, bar, line, donut and pivot; for `pivot` also `row_totals` and
  `column_totals`. Return margins for kept positions only. Each margin covers all
  matching records at its position. Grand totals include rows beyond the limit. An
  average, lowest, highest, ratio or percent is worked out from the records, never by
  adding up rows.
- `currency_fields` names the currency groups, with currencies shown by record
  count, largest first. Each row and total gives its record count in `_records`.
  A donut gives each slice's percentage by measure in `_share`, and a two-group
  bar gives `axis_totals` for its displayed positions.
- When comparison stops at today, `date.compared_to` gives the last current day
  used, including on a table.
- `rows` keep today's flat shape for every layout, so drill-down and existing clients
  work unchanged. `_other` rows cannot be drilled into.
- A chart or number whose shown measures are all hidden from a person is withheld.

`_`-prefixed row keys must not collide with field names; check that the contract
already refuses such names and refuse them in views if not.

## 6. Dashboards
Set `layout: dashboard` and `tiles`. Optional keys are `label`, `description`,
`period` and `filters`. Other keys, including `on`, are errors. Dashboard bounds
are whole dates (`YYYY-MM-DD`). Filter names must be distinct. Reserve `from`,
`to`, `period`, `group` and `date`.

- 1 to 20 tiles: `view` (required), `label`, `width` (1 to 4 columns; default 1 for
  `number`, 4 for `pivot` and tables, 2 for the rest), `period` (this tile keeps its
  own range, whatever the dashboard shows).
- A tile names a table, number, bar, line, donut or pivot view.
- A tile with `period` needs a dated view that accepts named ranges. Other
  dated tiles follow the dashboard range. A field filter called `period` prevents
  a tile from following a named range. In that case it can still follow
  explicit bounds.
- Each filter must be declared by at least one tile's view, and views that share one must
  agree on its type (same enum values, same linked entity). It goes to the tiles that
  declare it.
- A run returns `{name, label, description, layout, date, filters_applied, as_of,
  timezone, tiles}`. Each tile has `view`, `label`, `width`, `layout`, `result` (the
  same object as running that view) and `not_filtered_by` (filters or `date` that this
  tile does not follow, even when the caller supplied no value). All tiles share
  one snapshot. Translate a tile label with `view.<dashboard>.tile.<view>`.
- A tile over a limit carries `error: {code, message}`.
  Other tiles still answer. A database or server error stops the run.
- A tile with every measure hidden is omitted. Record grants can remove a tile
  and the last filter it accepts during the run.
- A tile withheld by role is left out of the run, `list_views`, the
  served contract and the change report's role lines, without naming it. A dashboard
  with no tiles left is withheld (404). A dashboard filter that no visible tile
  declares is left out too.
- `group` on a dashboard is a 400. Drill down on the tile's own view.

## 7. The 20,000-record limit
Summaries scan candidates in batches. Calendar and export limits still apply.

- Add a scan to `listing.rs` beside `list_with`: same query words, filters, computed
  fields and access, but it walks the entity by `id` in batches (2,000) inside the
  caller's snapshot and hands each batch to a callback. It keeps one batch in memory.
- Access stays decided in Rust for every record. SQL may narrow by the filters that
  `filter_sql` can translate; do not narrow by the access predicate, because the exact
  list path only trusts it after a full recount.
- Build link loaders per batch so memory stays flat, and prefetch as today.
- The new limits: 1,000,000 candidate records read per run (422 `too_many_records`,
  same wording with the new number) and 50,000 groups (422 `too_many_groups`: "this
  view has more than 50,000 groups: group by fewer fields"). Add test hooks to lower
  both. A comparison counts both ranges.
- Unchanged at 20,000: calendars, lists that check field grants record by record,
  related sections and exports.
- Labels for ref groups are looked up only for the rows returned.
- Drill-down returns the same 500 ids in the same order as today.
- Target on a laptop, release build, SQLite: 200,000 records grouped by month over
  stored fields in under 3 seconds, and memory that does not grow with the record
  count. Measure and report before and after for 19,000 records too; that case must
  not get slower by more than 20%.

## 8. Every place that reads views
Dashboards have no `on`, so check every reader of `contract.views`: `changes.rs`
(review lines and role access), `cases.rs` (argument checks and `actor`), `i18n.rs`,
`strict.rs` (type-check measure expressions like `where`), `performance.rs`,
`openapi.rs`, `mcp.rs`, `mcp/apps.rs`, `lib.rs` (`meta`), the UI.

- `list_views` adds `layout`, `chart`, `period`, `compare` and, for a dashboard,
  `tiles` with the visible views.
- MCP `run_view` and contract cases accept `period`. A case on a dashboard may check
  `tiles: [view names]`, which is how a contract tests who sees what.
- MCP tool descriptions tell an agent how to add a chart or a dashboard with
  `propose_change`, and that `summarize` accepts the new buckets and measures.
- Summaries draws each chart in its declared layout and keeps plain tables.
  Dashboards open from their own menu group.

## 9. Documentation
`docs/spec.md` §4.12, `skills/basewright/SKILL.md` (Views, with one full dashboard
example and advice on which layout answers which question), `docs/contract-tests.md`,
`docs/intents.md`, `docs/plans/views.md` (a dated note at the top), `docs/roadmap.md`
items 8 and 9, and one entry under `next` in `release-notes.json`.

## 10. Tests
One table-driven test per rule above, in `crates/basewright/src/view_tests.rs` or a new
`view_layout_tests.rs`, run on SQLite and on Postgres where the suite already does.
They must include:

- Access: a hidden measure field, a hidden field used only in a measure expression, a
  ratio over a hidden measure, a hidden link, an unreadable linked entity, an
  unreadable linked record, per-record field grants, a role with a row rule, and a
  dashboard seen by three roles. For each, check the run, `list_views`, the served
  contract and `summarize`, and that no message names what is hidden.
- The scan against the old path: for random data, roles, filters and `where`, the
  result equals the reference list summed by hand, with a batch size of 3.
- Above 20,000 records the figure is right, not merely returned.
- Comparison: month end, 29 February, a partial month, week 53, a group on one side
  only, and a zero earlier value.
- Totals of a pivot with an average, and `_other` with a ratio.
- Every contract error listed above, with its message.

## Not in this change
Screens, personal or agent-drafted report records, subtotals and statements, PDF,
Excel of a view, scheduled email, targets, funnel and waterfall, financial years that
do not start in January, and SQL grouping as a faster path.
