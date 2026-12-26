# Dashboard and chart screens (approved 2026-12-26)

The screens for the view layouts in [view-layouts.md](view-layouts.md). The owner
approved the look on 2026-12-26. These pictures are the reference for layout and
spacing: [dashboard](view-screens/dashboard.png), [dark](view-screens/dashboard-dark.png),
[phone](view-screens/dashboard-phone.png) and
[chart types](view-screens/chart-types.png). The yellow strip at the top is not part of
the design. Build with the `ui.*` helpers, tokens and patterns of `ui/index.html`,
following `docs/ui.md`: one file, no framework, no library, nothing fetched.

**2026-12-26.** Built. The engine calls the ring `donut` and the pivot `pivot`. The owner dashboard has three numbers. Receivables show current balances and monthly sales keeps a rolling year. An empty number tile shows one muted line. The smoke check uses 820 and 1280 px for tablet and desktop.

The engine works out every figure, total, comparison, "other" row and order. The screen
only draws them. If a number is missing from the result, fix the engine rather than
adding it up here.

## Where things appear
- Each dashboard gets its own menu entry in a **Dashboards** group above the entity
  groups, and its own address `#/Dashboard/<name>`, with `?period=`, `from`, `to` and
  one parameter per filter, so a link opens the same figures. The menu, the search box
  (go to) and the page title use its label. Without a dashboard there is no group.
- `#/Summaries` keeps its address and lists every view that is not a calendar or a
  dashboard. Views with a layout draw as that layout, the rest as the table they are
  today. Replace the hint with "Worked out now from the records you can see."
- The Modern Workspace Overview stays as it is.

## A dashboard
- Header: the label, the description under it if there is one, and Refresh.
- One row of filters: Period first, then one control per filter the server returned.
  Use the existing period select and custom dates, extended with the other names in
  view-layouts.md section 4. Use the same controls as list filters (choice, yes/no,
  person, link picker). Beside them, the range in words and what it is compared with:
  "1–26 Dec 2026, compared with 1–26 Nov". If tiles compare with different ranges,
  each tile says its own instead.
- A grid of four columns above 1100 px, two columns from 769 to 1100 px (`width` 3 and
  4 take the full row) and, on a phone, numbers two to a row and every other tile full
  width. Tiles in a row share a height, and a plot grows to fill it.
- One request, `GET /api/v1/views/<name>`, fills every tile. While it reloads, keep the
  last figures at reduced opacity. Skeletons only on the first load. Live updates work
  as on Summaries, over the entities of all tiles.
- A tile that does not follow a filter in use says so in muted text: "Not filtered by
  customer". A tile without a date says "Any period". A tile with its own period names
  it: "Last 12 months".
- A tile with `error` shows "This tile could not be loaded", the server's message and
  Try again. The others are unaffected.

## The tiles

| Layout | Drawing |
|---|---|
| `number` | Name, the value large with its currency small beside it, then the change: an arrow, the percent (or points) and "from <earlier value>". Other measures as one muted line. |
| `bar`, first group not a bucket | Horizontal bars, one colour, value at the end of each bar. The `_other` row last, in grey, named "Other (11)". |
| `bar`, first group a bucket | Columns, at most 24 px wide, with the total above each. |
| two groups | `stacked`: segments with a 2 px gap. Otherwise bars side by side. Legend above. |
| `line` | 2 px lines, a dot and the value at the last point. With `compare`, the earlier period is a grey line and the legend names both. |
| `donut` | Up to 6 slices with the total in the middle, and a list of names and amounts beside it, or below it in a narrow tile. Negative amounts cannot be a slice: draw the bars instead. |
| `pivot` | A table with fixed first column on phones, a total row and total column, "–" for no records, and a light accent tint that grows with the amount. |
| table | As on Summaries today. |

- More than one currency: one chart at a time with a small segmented control naming the
  currencies, the largest number of records first. A `number` lists one value per
  currency instead.
- One axis only, starting at zero (below zero when there are negative values, with the
  zero line drawn). Round ticks, short numbers from 10,000 ("150K").
- `better` decides the colour of a change: green or red text with the arrow. Without it
  the change is muted text. Never colour alone.
- Every chart has **Show as table** / **Show as chart** in its header. The table holds
  every figure of the chart, the earlier period and the change. The choice lasts until
  the page is left.
- Hover, keyboard focus and tap show the same tooltip: the group, each series with its
  value, share or change. Lines have a crosshair that snaps to the nearest point. The
  target is at least 24 px, 44 px on a phone. Build tooltips with `textContent` only.
- Clicking a bar, slice, point, segment, cell or row opens the record sheet Summaries
  already has, with the tile's range and filters. `_other` and totals do not open.
- Empty: "Nothing in this period." with a hint to choose a longer one; without a date,
  "Nothing to show yet."
- Labels are measured before they are drawn. Long names end in "…" with the full name
  in the tooltip. Axis labels thin out instead of overlapping.

## Colour
Add these tokens in the `tokens` block, for both designs and all three theme
selectors, and use them in this order. They pass a colour-blindness check in this
order, so do not reorder or add to them.

| Token | Classic light | Classic dark | Modern light | Modern dark |
|---|---|---|---|---|
| `--color-series-1` | `#1848c4` | `#3b74ee` | `#4f46e5` | `#8478f2` |
| `--color-series-2` | `#f47230` | `#e76624` | `#f47230` | `#e76624` |
| `--color-series-3` | `#00b894` | `#00a888` | `#00b894` | `#00a888` |
| `--color-series-4` | `#f2a600` | `#d28e05` | `#f2a600` | `#d28e05` |
| `--color-series-5` | `#ee7fac` | `#e24d8b` | `#ee7fac` | `#e24d8b` |
| `--color-series-6` | `#008a17` | `#0aac23` | `#008a17` | `#0aac23` |
| `--color-series-7` | `#6a4ce2` | `#9887ef` | `#257de0` | `#338ced` |
| `--color-series-8` | `#ec4647` | `#eb6263` | `#ec4647` | `#eb6263` |
| `--color-series-other` | `#8b90a0` | `#7d8296` | `#8b90a0` | `#7d8296` |

- A single series is always series 1. A value keeps its colour while the dashboard is
  filtered: assign colours from the unfiltered order of an enum's declared values, or
  the first order seen, and keep the map for the life of the page.
- Text always uses the text tokens, never a series colour.

## Accessibility
Each chart is a labelled group with a one-sentence summary; each mark is reachable by
keyboard with arrow keys inside one Tab stop per chart and reads its group and value.
The table is the full equivalent. Respect reduced motion. In forced colours, marks
keep a visible outline.

## Words
New text goes through `uiText`, with Bahasa Melayu and Simplified Chinese in the
dictionaries. Month, date, number and currency formats use the helpers already there.

## Templates
Give `templates/accounting` an "Owner dashboard" with net profit, sales, money owed to
us and sales by month, spending by account, receivables ageing (pivot, columns in age
order) and top customers, and give the existing views the layout that suits them. Add
their translated labels. Keep the figures the same: only `layout`, `chart`, `period`
and `compare` are added to existing views. Update its README and screenshots the way
the `template-builder` skill says. Do the CRM template too if its data has money.

## Checks
- `ui/view-charts.test.cjs` for the pure helpers: ticks, label thinning, colour
  assignment, period words, currency split and drill-down arguments.
- A browser script beside the others in `scripts/`, on a disposable accounting
  database with sample data: each layout, table toggle, drill-down, filter, custom
  dates, a tile error, a role that sees fewer tiles, keyboard use, at 390, 820 and
  1280 px, light and dark, both designs, three languages. No sideways page scroll.
- `docs/ui.md` (a Dashboards section, Summaries, tokens), `docs/spec.md`,
  `skills/basewright/SKILL.md` and the release note say what a person now sees.
