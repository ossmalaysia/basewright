# Usage and limits

An admin can read `GET /api/v1/usage` with a session or an admin API key. A limit stops additions. People can still open, edit, delete and export existing records. Lowering a limit leaves every record and file in place.

## Server settings

Leave these empty for no server limit. Restart after changing a setting. An invalid value logs the setting name and falls back to the default.

| Setting | Meaning |
| --- | --- |
| BASEWRIGHT_MAX_RECORDS | Maximum number of records across all current types. Use a whole number. |
| BASEWRIGHT_MAX_FILES_MB | Maximum combined file size in MB. Fractions are allowed. One MB is 1,048,576 bytes. |
| BASEWRIGHT_LIMIT_MESSAGE | Optional message for either refusal. Surrounding spaces are trimmed. Use 1 to 300 characters without control characters. |

Zero switches off additions of that kind. The lower of the server and trusted site values wins. The server wins a tie. Opening the database with command-line tools respects the stored settings. Starting the server with sign-in links disabled clears the site's settings, including its last issue time. Practice and test copies have their own databases.

## What counts

Each current record counts once. System data, audit and older versions of a record are excluded. The first report or record check counts each type. Later writes keep those totals up to date. The report refreshes counts older than a day. Before refusing an addition the app refreshes counts older than an hour. If another writer holds the database busy, the report can show the last saved numbers. Check `counted_at` for the oldest full count.

The file total includes uploads waiting to be attached, attached files, all asset versions and each kept document with its PDF. A document kept during a move may take the app over the limit. Detached files stay in storage and appear under `removed_bytes`. Scaled copies and completed exports have no separate file row and use none of this allowance. Database size is reported separately and includes system data and indexes. With PostgreSQL it covers the current database. An unavailable size is null.

A record or file addition over the limit returns `403 limit_reached` with the configured message or a description of the limit. A public form returns `404 form_closed`. A move that makes records must fit as a whole. A refused automation ends as failed. A connector keeps refused items and waits an hour before retrying them, up to 20 per pull.

A batch checks the final record total. An import checks the final record and byte totals, including in a dry run. A template's starter records must fit too, or no workspace is made; it can be made without them. A total can stay the same or go down even above the limit. When people save at the same moment, the app can end up a few records or files over the limit.

## Reading the report

For example, the site set a lower record limit than the server. The app can still add records.

```json
{
  "at": "2026-12-26T02:00:00Z",
  "paused": false,
  "records": {"total": 1234, "by_type": {"Order": 1200, "Account": 34}, "counted_at": "<oldest full count>"},
  "files": {"count": 12, "bytes": 3456789, "removed_bytes": 1200},
  "database": {"bytes": 9876543},
  "limits": {"records": {"max": 5000, "reached": false, "set_by": "site"}, "files": null},
  "limits_set": {"server": {"records": 20000, "files": null}, "site": {"records": 5000, "files": null}}
}
```

The report gives totals and type names, and whether the trusted site has [paused the app](sign-in-links.md#pausing-an-app). It omits people, field values, messages and filenames. Each active limit gives its maximum, whether usage has reached it and which source set it. A missing limit is null. File limits in the report and signed calls use bytes.

## Signed requests

Use the key and [signing procedure](sign-in-links.md) for ending access. POST JSON with body `{"t":"P.S"}` to `/api/v1/auth/link/usage` or `/api/v1/auth/link/limits`. Match `act` to the final path component. Omit `sub`. Use a new one-time ID and at most 60 seconds of validity. Neither call starts a browser session. Disabled links return 404, invalid or reused tokens return 403 and a server error returns 500.

The usage call returns the report. The limits call replaces the site's settings and returns the report with `applied`. An earlier issue time gives false. A later or equal time gives true. Use `{"records":{"max":5000},"files":{"max":1073741824}}` as the signed `limits` field for 5,000 records and 1 GB. Each maximum is a whole number from 0 through 9,007,199,254,740,991. Each kind can include its own `message` with the same rules as the server setting. Omit a kind or send null to lift it. Send `{}` to lift both. A malformed field or unknown kind gives `422 invalid_limits` and leaves the settings in place.

## Worked examples

At Unix second 1700000000, use the example key `0123456789abcdef0123456789ABCDEF`. Each JSON line gives the exact UTF-8 bytes without a final newline. The next block gives the full token.

### limits

```json
{"aud":"https://app.example.com","act":"limits","iat":1700000000,"exp":1700000060,"jti":"example-id-00001","limits":{"records":{"max":5000}}}
```

```text
eyJhdWQiOiJodHRwczovL2FwcC5leGFtcGxlLmNvbSIsImFjdCI6ImxpbWl0cyIsImlhdCI6MTcwMDAwMDAwMCwiZXhwIjoxNzAwMDAwMDYwLCJqdGkiOiJleGFtcGxlLWlkLTAwMDAxIiwibGltaXRzIjp7InJlY29yZHMiOnsibWF4Ijo1MDAwfX19.7X3-5ohOgTNdkGiJHm29wS42Z5aJXMabcrHpD64H3CI
```

### usage

```json
{"aud":"https://app.example.com","act":"usage","iat":1700000000,"exp":1700000060,"jti":"example-id-00002"}
```

```text
eyJhdWQiOiJodHRwczovL2FwcC5leGFtcGxlLmNvbSIsImFjdCI6InVzYWdlIiwiaWF0IjoxNzAwMDAwMDAwLCJleHAiOjE3MDAwMDAwNjAsImp0aSI6ImV4YW1wbGUtaWQtMDAwMDIifQ.q_nH8OCm3EjzdT5T747ehQiirSvLnqnr5RZP4K3HDgM
```
