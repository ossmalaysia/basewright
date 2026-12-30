# Moving a whole app

An app can move from one Basewright to another in one file: from your own
computer to a server, or to Basewright on [Cloudflare](deploy-cloudflare-worker.md).
To bring data from *another system* into Basewright, see [migrate.md](migrate.md).

## Export

An admin opens **Settings** and presses **Export this app**. On the server, the same with a command:

```
basewright export --app [--out app.basewright] [--contract contract.yaml] [--db basewright.db | --database-url postgres://...] [--json]
```

The app keeps running, and the file shows it as it was at one moment. The
server needs free disk space for the whole file while it makes it.
The file holds all records and attachments, unencrypted. Keep it as safe as the app itself.

An app on Cloudflare has no export button. If it has a [backup bucket](deploy-cloudflare-worker.md#backups),
press **Back up now** under **Settings → Backups** and download the result: it is the same kind of file.

## Import

1. Open a new, empty Basewright and sign in as its admin. It must run the same version as the old app or a newer one.
2. At the bottom of the start page, press **Import an app from a file** and choose the file.
3. Check **Who is who**. Where people sign in with their email address, give each person that address. Their records, roles and history then follow them.
4. Press **Start the import** and keep the page open.

The browser sends the file in pieces, so its size doesn't matter much. If the
connection breaks or the page closes, open the app again and choose the same
file: it carries on where it stopped. Until the import is finished the app stays
empty. **Cancel the import** takes out what came in.

Try it with a copy first. The export changes nothing in the old app.

## What comes over

- the contract with its earlier versions, and proposed changes
- all records with their ids, dates, versions and numbers; number series go on where they were
- attachments, assets and kept documents, byte for byte
- people, roles and suspensions; an account the new app already has keeps its sign-in and gets the roles of the file
- the audit log, record history and merges (the text of old changes keeps the old names)
- digital employees with their jobs, memory and training cases, and AI models without their keys
- which emails and calendar entries were read already, so connecting again adds nothing twice

## What stays behind

- **Passwords, sign-ins and API keys.** On your own server an admin gives each person a new password under **Settings**. Where people come in through a [trusted site](sign-in-links.md), the first visit with the right name gets the account.
- **The connection of email, calendars, backups and other services.** Connect them again. For calendars, [choose the same calendar](calendars.md#moving-an-app), so the app goes on with the events it made.
- **Emails still waiting to be sent.** The imported app marks them as failed and never sends them by itself, because the old app may still do so. Check there before you send one again. On Cloudflare no email leaves at all until you [switch sending on](deploy-cloudflare-worker.md#sending-email).
- **Automations and digital employees arrive switched off.** Turn them on when the old app no longer runs, or both will act. An automation that is turned on may run for what came due since the import.
- **Channels for outside chat agents** and their secrets. Create the channel again in **Settings** and give the agent the new secret and address.
- The approval for an AI model to use the server's own command-line login. It is asked again on the new server.
- Notifications, the run history of automations and digital employees, AI apps that were connected, and push notifications on devices.

## Limits

- The app must be empty, and [limits](limits.md) on records and files hold.
- One attachment can be at most 25 MB. On Cloudflare, one record can be at most 2 MB.
- Importing into PostgreSQL isn't possible yet. Exporting from it is.
- Only a signed-in admin can export or import, not an API key.

## The file

A `.basewright` file is a plain tar:

| member | holds |
|---|---|
| `contract.yaml` | the live contract |
| `parts/000000.jsonl` ... | rows of one table each: a line with the column names, then one JSON list per row |
| `files/<id>` | the bytes of a file |
| `manifest.json` | the version, the totals, the people, and every part with its SHA-256. Written last, so a file without it is not complete |

`GET /api/v1/app-export` says whether the app can be exported, and with `?download=1` answers with the file.
An import is `POST /api/v1/app-import` with `{manifest, contract, people: {"old name": "name here"}}`,
then `PUT /api/v1/app-import/parts/{n}` in order, `PUT /api/v1/app-import/files/{id}`, and
`POST /api/v1/app-import/finish`. `GET /api/v1/app-import` lists what has arrived, and sending a
piece twice does no harm. `DELETE /api/v1/app-import` cancels; repeat it until `left` is 0.
