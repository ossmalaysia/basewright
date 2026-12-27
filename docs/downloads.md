# Downloads

Open **Downloads → Available exports**, choose an export and enter any filters.
A small export can download immediately. For queued work, keep using the app
or close the tab. Return to **My downloads** to check progress, cancel a
queued or running job, or retrieve a ready file. By default, an in-app
notification links to the job when it succeeds or fails.

## Eligibility and execution

Background downloads require an active account signed in directly to a
native Basewright server using SQLite or PostgreSQL. API keys, delegated clients
and Cloudflare Workers cannot use the queue. Check `background_exports` in
`GET /api/v1/meta` for the current session.

- `execution: immediate` returns the file in the response.
- `execution: auto` queues work above 500 readable source records after
  exact filters and before `where`. It runs immediately when the queue
  feature is unavailable to the caller.
- `execution: background` uses the queue. On a server that has one, a caller
  who cannot use it receives HTTP 409 with `background_unavailable`. A host
  with no queue (`export_queue: false` in `GET /api/v1/meta`, as on Cloudflare
  Workers) returns the file in the response instead.

The native server polls every second when idle and drains pending jobs
on a dedicated database connection. Private in-memory SQLite runs inline.
Jobs read records at generation time. Keep the server running for processing
and cleanup. [Recurring exports](exports.md#recurring-exports) require
`--production` outside dev mode and always queue for the configured account.

## API example

With the [active_items definition](exports.md#named-file-exports), send this
request from the signed-in session.

```http
POST /api/v1/exports/active_items
Content-Type: application/json

{"group":"g1"}
```

HTTP 200 contains the file. HTTP 202 returns a queued job with an `id`.
Use that ID for the following requests.

| Request | Result |
|---|---|
| `GET /api/v1/downloads` | The latest 100 jobs in `items` and permitted export definitions in `available`. |
| `GET /api/v1/downloads/{id}` | The ready file in the [export response format](exports.md#api-and-permissions). Decode `content` according to `encoding`. |
| `POST /api/v1/downloads/{id}/cancel` | Cancel queued or running work. |
| `POST /api/v1/downloads/{id}/retry` | Create a new job from a failed or cancelled job. Track the new ID. |

Send `{}` for cancel and retry. Request a fresh export for an expired or
revoked file.

## Limits and privacy

- Each account can have five queued or running jobs and 64 MiB of ready
  files. Workspace limits are 64 active jobs and 512 MiB of ready files.
  A full queue returns HTTP 429. A file that exceeds remaining storage fails.
- Keep serialized filters within 16 KiB. The usual export limits apply,
  including 20,000 readable source records before `where` and 16 MiB per file.
- Unfinished jobs expire after 24 hours. Ready files expire seven days
  after completion by default. Set `retention` between `1h` and `30d`.
  Cleanup clears expired results and filters. Expired and revoked history
  can remain visible temporarily.
- History and files belong to the requesting account. Basewright checks export
  permissions and the contract version. An access or contract change can
  invalidate a job. For dynamic row permissions, Basewright regenerates the
  file and compares its digest before delivery. A data change can require a
  fresh export. Protect the workspace database and backups, which can
  contain filters and generated files. Expiry cannot recall saved copies.
