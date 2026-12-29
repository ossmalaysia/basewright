# Named file exports

Define exports at the top level of a contract. Pick an export on the entity list or in Downloads, enter any optional filters and request the file. The server reads the complete matching set under the caller's permissions, independent of the page currently displayed.

```yaml
roles:
  reader: {}
entities:
  Group:
    fields:
      title: { type: text }
  Item:
    fields:
      code: { type: text }
      group: { type: ref, entity: Group }
      enabled: { type: bool }
      size: { type: number }
    computed:
      twice: { type: number, expr: "size * 2" }
exports:
  active_items:
    title: Active items
    entity: Item
    format: csv
    filename: active-items.csv
    execution: auto
    placement: [entity_list, downloads]
    retention: 7d
    notify: true
    roles: [reader]
    where: "enabled == true"
    filters: [group]
    sort: code
    columns:
      - { field: code, label: Code, required: true }
      - { field: group.title, label: Group }
      - { field: twice, label: Size }
  codes:
    entity: Item
    format: fixed
    columns:
      - { field: code, width: 12 }
      - { field: size, width: 6, align: right, pad: "0", required: true }
```

## Contract

Use a lowercase name matching `[a-z][a-z0-9_]*` up to 100 characters. Each definition needs an entity, format and one to 128 columns. A column selects a scalar field, including a computed field on the source or a stored value one reference away. File fields are excluded. Labels default to the field path and must be unique. With `required: true`, a null, unreadable or blank value stops the entire export.

- `title` defaults to the export name. `filename` defaults to that name and the format extension, with `.txt` for fixed width. Use at most 128 ASCII letters, digits, hyphens, underscores and dots. Start with a letter or digit and include the correct extension.
- `roles` optionally restricts access to members of any named role, including inherited roles. Without it, anyone with sufficient read access can use the export. The usual all-data administrator privilege applies.
- `where` is a boolean expression over the source record's own scalar fields. It runs after exact filters. A failed or non-boolean evaluation stops the export.
- `filters` lists optional exact-match fields. Use scalar fields on the source. The reserved list controls `fields`, `limit`, `offset`, `sort`, `q`, `labels` and `quick_total` are unavailable as filters. Omit a filter to include every otherwise visible record. An empty string is an explicit value.
- `sort` names a source field, with an optional leading minus for descending order. The default is `id`.

## Delivery settings

| Field | Default | Effect |
|---|---|---|
| `execution` | `auto` | `immediate` returns the file with the request. `background` requests a queued job, or returns the file with the request on a host with no queue (Cloudflare Workers). `auto` selects a background job when more than 500 source records are readable after exact filters, before applying `where`. |
| `placement` | `[entity_list, downloads]` | List one or both locations, without duplicates. Placement controls discovery. Access still depends on the caller's role and record permissions. |
| `retention` | `7d` | Keep a generated background file for the specified duration. Enter a whole number of hours or days, from `1h` through `720h` or `1d` through `30d`. |
| `notify` | `true` | Request a notification about the background export. Set this to `false` to opt out. |

Basewright chooses the delivery mode from the contract. The request body can supply only declared filters. For background availability, job states, retrieval and expiry, see [Downloads](downloads.md).

## Formats

| Format | Output |
|---|---|
| `csv`, `tsv` | Comma or tab separated UTF-8 with CRLF endings. All cells are quoted. Internal quotes are doubled. Formula-like text starts with a protective apostrophe. Use JSON for lossless interchange of strings that may look like formulas. A file saved from the screen starts with a byte order mark when it holds letters outside ASCII, because Excel needs it to show them. The API and MCP return the content without it. |
| `xlsx` | A single worksheet named Export. Text remains literal, including leading zeros and formula-like strings. Numbers with more than 15 digits use text to avoid losing precision. The maximum cell text length is 32,767 UTF-16 code units. |
| `fixed` | UTF-8 text with CRLF endings. Each column needs a byte width from 1 to 4,096. Content aligns left by default. Set `align: right` to align right. Use a space or the string `"0"` for `pad`. Overlong values and control characters stop the export. |
| `json` | An array of objects keyed by column label. JSON scalar types and nulls are preserved. |
| `xml` | UTF-8 with a `records` root, one `record` per row and `field` elements with the label in a `name` attribute. Text and attributes are escaped. Invalid XML characters stop the export. |

CSV, TSV and XLSX include column headers by default. Set `header: false` to omit them. Null values produce blank cells or empty text before padding in formats other than JSON.

## API and permissions

`GET /api/v1/exports` lists available names, titles, entities, formats, filters and delivery settings. The same metadata appears in `/api/v1/meta` under `exports`. Restricted definitions are omitted. Changing the contract's exports follows the ordinary change review process.

`POST /api/v1/exports/active_items` accepts a JSON object such as `{"group":"g1"}`. Pass `{}` for no filters. An immediate response contains `filename`, `mime`, `rows` excluding the header, `content`, `encoding` and `sha256`. Decode `content` according to `encoding`, either `utf-8` or `base64` for XLSX. The digest covers the exact decoded file bytes. MCP offers `list_exports` and `run_export` with `name` and optional `filters`.

The server applies source record rules, target record rules, field masks and export roles. A hidden field in a column, condition, sort or filter hides the export. A linked record masked by a row rule contributes null. Mark the column required to reject an incomplete row. Attempts to run a hidden export receive HTTP 404. Undeclared filters receive HTTP 400.

The server refuses to return partial results. Narrow the source with filters if it exceeds 20,000 visible records before `where` or the file exceeds 16 MiB. An immediate export requires an audit entry containing the definition name, format, row count and file digest under the calling identity. The audit entry omits filter values and file content. Immediate exports return the file directly. Background files follow the [Downloads](downloads.md) retention and access rules.

## Recurring exports

To produce a file automatically, add a `schedule` to a named export. The native production server checks schedules in the background. Every scheduled occurrence queues a job, even when interactive requests use `execution: immediate`. The following definition prepares a report for the active account `reporter` at 09:00 on the first day of each month.

```yaml
exports:
  active_codes:
    entity: Item
    format: csv
    roles: [reader]
    filters: [enabled]
    columns:
      - { field: code }
    schedule:
      every: "monthly on 1 at 09:00"
      run_as: reporter
      filters: { enabled: true }
```

- `every` follows the automation clock and the workspace's UTC offset. Other examples include `hourly`, `daily at 17:00`, `weekly on monday at 08:30` and `monthly on last at 18:00`. In a short month, a later requested day falls on the last day.
- `run_as` names the account whose permissions govern the export. Choose an account with only the access the report requires. An unavailable, suspended or unauthorized account skips that occurrence with an audit entry. Granting access later leaves the skipped occurrence closed.
- `schedule.filters` is an optional map of constant text, number or boolean values for the export's declared filters. The serialized map must fit within 16 KiB. Omit it or use `{}` to include all otherwise eligible records. The schedule controls when the job is queued. The report reads the records visible when the job runs.
- The first scheduler check arms the export for its next occurrence. Changes to the schedule, output definition or workspace offset rearm it. After downtime only the most recent elapsed occurrence is eligible. Multiple instances on one database can queue at most one job per export and occurrence. A failed queue insertion rolls back the claim for retry.
- Scheduled jobs follow the [Downloads](downloads.md) access and retention rules. Remove `schedule` to stop new occurrences. Manual exports remain available under the existing permissions.
