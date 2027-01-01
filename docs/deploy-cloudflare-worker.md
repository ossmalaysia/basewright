# Basewright as a Cloudflare Worker

When updating an existing engine Worker, keep its deployed Worker name in your configuration. Its Durable Object workspace is tied to that deployment.

The same Basewright logic, compiled from Rust to WebAssembly, running on
Cloudflare with no server or container of your own. The data lives in the
SQLite database built into a Cloudflare Durable Object.

**Status: deployed to a real Cloudflare account on 2026-11-28 and passed all 56
checks of `scripts/worker-smoke.py` against it** (first admin, CRM template,
rules, MCP, OAuth sign-in for AI clients, roles, change approval, rollback,
audit). It is still an early release; treat a production deployment as a trial.

## How it differs from the program

| | Program or container | Cloudflare Worker |
|---|---|---|
| Runs on | Your machine, a server, a container host | Cloudflare's network |
| Database | SQLite file or PostgreSQL | Durable Object SQLite (one per workspace, up to 10 GB) |
| Portal, REST, MCP, OAuth, roles, change approval | Yes | Yes, the same code |
| Daily backups | Encrypted, to R2, S3 or a folder ([backups](backups.md)) | To a second R2 bucket bound as `BACKUPS` ([below](#backups)) |
| `basewright dev`, service mode, `basewright backup` | Yes | No. Develop locally with the program, then propose to the Worker |
| First admin | Free on the server itself; setup code from elsewhere | Always needs the setup code |
| Attachments | `files/` folder next to the database | R2 bucket bound as `FILES` (optional) |
| Steps that change several records | Yes | Yes. A step that fails keeps nothing |
| Background and scheduled downloads | Yes | No. Every export downloads straight away |
| Reading Microsoft 365 mail | Yes | Yes. See [Reading mail](#reading-mail) |
| Sending email | Yes | From the connections an admin sets up. See [Sending email](#sending-email) |
| [Notifications on devices](#notifications-on-devices) | Yes | Yes |
| [Pushing records to a calendar](calendars.md#on-cloudflare) | Yes | Yes |
| [Digital employees](digital-employees.md) | With an API key, Claude Code or Codex | With an API key. See [Digital employees](#digital-employees) |
| Staff sending from their own account (**Send email as me**) | Yes | Not yet |
| [Moving a whole app](move-app.md) in one file | Export and import | Import. To move an app out, download one of its [backups](#backups) |
| Idle cost | The server keeps running | Scales to zero |

One Durable Object is one workspace: a single, always-consistent instance, the
same model as the program with its SQLite file.

## Deploy from a release (no Rust needed)

You need a Cloudflare account and Node.js.

1. Download `basewright-worker.zip` (or `.tar.gz`) from the
   [latest release](https://github.com/ossmalaysia/basewright/releases/latest)
   and unpack it. It holds the built Worker and a `wrangler.toml`.
2. In that folder, sign in to Cloudflare:

   ```bash
   npx wrangler login
   ```

3. Choose the code that will be needed to create the admin account (any
   text) and store it as a secret. Type it at the prompt:

   ```bash
   npx wrangler secret put BASEWRIGHT_SETUP_CODE
   ```

   On Windows PowerShell 5.1, do not pipe the code into this command
   (`"code" | npx wrangler ...`): PowerShell adds an invisible byte-order mark.
   Basewright 0.0.2 and later ignore it, earlier versions reject the code.

4. Optionally [suggest a region](#where-the-database-is-created) with
   `BASEWRIGHT_LOCATION_HINT` in `wrangler.toml`, then deploy:

   ```bash
   npx wrangler deploy
   ```

5. Set the public address in `wrangler.toml` so AI clients can sign in, and
   deploy again:

   ```toml
   [vars]
   BASEWRIGHT_PUBLIC_URL = "https://keelson.<your-subdomain>.workers.dev"
   ```

For [sign-in links from the trusted site](sign-in-links.md), configure `BASEWRIGHT_PUBLIC_URL`, `BASEWRIGHT_LINK_KEY`, `BASEWRIGHT_LINK_URL`, `BASEWRIGHT_LINK_TITLE`, and `BASEWRIGHT_LINK_HOME`. The title and the URL for the trusted site’s list of apps are optional. Keep the key in a secret. Send browsers to `/auth/start` on the app. The trusted site receives `next` and `state` and signs both after authenticating the person.

Open the address, create the admin with your setup code, and pick a template.
Accounting, distribution and HR can start with their own records, such as a
chart of accounts.

For upgrades, keep the name of your deployed Worker in `wrangler.toml` and
retain the existing `FILES` bucket binding so the workspace and attachments
remain accessible.

If you do not set `BASEWRIGHT_SETUP_CODE`, Basewright generates a code and writes it
to the Worker's log (`npx wrangler tail`). Basewright never logs a code you supply.

Errors are in the same log: see [Finding an error someone reports](operations.md#finding-an-error-someone-reports).

## Notifications on devices

There is nothing to set up. Open **Notifications**. Under **On this device**,
select **Turn on notifications** and allow notifications in the browser.
On an iPhone, add the app to the Home Screen first and open it from there.
Keep the app at the same address because the browser ties permission to that
address.

If visitors share sign-ins, set `BASEWRIGHT_PUSH = "off"` in `[vars]` so a
visitor's device won't receive the next person's notifications. Everyone
can still read the list in the app.

## Reading mail

A Worker reads [Microsoft 365 mail](connectors.md) the same way as the program: sign in with
Microsoft or use an app registration under **Settings > Connectors**.

First give it a key that protects the sign-in:

```bash
npx wrangler secret put BASEWRIGHT_SECRETS_KEY
```

Use at least 32 random characters, such as the output of `openssl rand -base64 32`. Sign-ins and
client secrets are kept in the app's database encrypted with it (AES-256-GCM). Without it, an app
that has `BASEWRIGHT_LINK_KEY` uses that; with neither, connecting is refused. After you change the
key, connect again: nothing kept with the old one can be opened.

What differs from the program:

- Mail is read on the workspace's own timer, 10 mails at a time, so a first sync of an old mailbox
  takes a while and the app stays usable meanwhile.
- A Worker has 128 MB of memory. An attachment is kept up to `BASEWRIGHT_MAX_UPLOAD_MB` (10 MB unless
  you change it), and at most 12 MB for one mail. Larger ones are only named in `attachment_names`.
- Without a `FILES` bucket, mail comes in and all its attachments are only named.
- Reading one mail takes up to three requests, more with attachments. Cloudflare's free plan allows
  few requests in one run; use a paid plan for a busy mailbox.

## Sending email

An entity that [sends](connectors.md) does so from a Worker too, signed in with Microsoft or with an app
registration. It needs the same `BASEWRIGHT_SECRETS_KEY`.

**No email leaves until you say this is the app in use.** Until then each email fails with "This server
is not set up to send to customers". So a copy you make to try things out never writes to a customer:

```toml
[vars]
BASEWRIGHT_PRODUCTION = "1"
```

To test first, set `BASEWRIGHT_SEND_REDIRECT = "you@example.com"` instead: every email goes to that
address, with `[TEST]` in its subject. When you move an app here, stop it in its old place before you set
`BASEWRIGHT_PRODUCTION`, so that only one of them sends.

An email is never sent twice to find out whether it left. The Worker notes the attempt before it asks
Microsoft to send. If the answer is lost, or the Worker stops in between, it looks for the email in the
mailbox's Sent Items. It is marked as sent if it is there, and as failed only after two looks ten minutes
apart did not find it.

What differs from the program:

- The attachments of one email may be 8 MB together (3 MB each, as in the program).
- Staff cannot connect their own account under **Send email as me** yet.

## Digital employees

[Digital employees](digital-employees.md) work here with your own API key, from Anthropic or any
OpenAI-compatible service. The Worker needs the same `BASEWRIGHT_SECRETS_KEY` as for
[mail](#reading-mail): the API key is kept in the app's database encrypted with it. Without it, saving
an API key is refused. After you change `BASEWRIGHT_SECRETS_KEY`, enter the API key again.

Then add a provider under **Settings > AI models** and an employee under **Digital employees**. Tasks,
chat, questions to the manager, jobs on new records and jobs on a schedule work as in the program. The app stays
usable while a model is thinking. If the Worker stops in the middle of a task, it goes on after the last
finished step.

What differs from the program:

- People can use [their own ChatGPT plan](digital-employees.md#your-own-chatgpt-plan) here too, on a Worker in your own account.
  Set `BASEWRIGHT_CHATGPT_SIGNIN = "1"` under `[vars]`.
- Claude Code and Codex are not offered, because a Worker cannot start a command.
- There are no practice runs under **Training**.
- The employees of one app work one task at a time.
- A model has five minutes for one answer.
- Cloudflare counts the time a workspace is awake, also while it waits for a model. Its free plan
  allows few requests in one run; use a paid plan if employees work every day.
- An email an employee sends follows the rules under [Sending email](#sending-email): nothing leaves
  until `BASEWRIGHT_PRODUCTION` is set.

Employees in [an app you move here](move-app.md) arrive paused, without the API key. Add the key, then
turn each one on.

## Where the database is created

By default, Cloudflare creates the workspace near its first request. To suggest
a region, set `BASEWRIGHT_LOCATION_HINT` under `[vars]` before that request.
Cloudflare makes a best effort to place the database near the region you choose.
Changing the hint later cannot move the database.

[Cloudflare lists these location hints](https://developers.cloudflare.com/durable-objects/reference/data-location/):

- `wnam` (western North America), `enam` (eastern North America), `sam` (South America)
- `weur` (western Europe), `eeur` (eastern Europe)
- `apac` (Asia-Pacific), `apac-ne` (northeast Asia-Pacific), `apac-se` (southeast Asia-Pacific)
- `oc` (Oceania), `afr` (Africa), `me` (Middle East)

Cloudflare currently places `sam`, `afr` and `me` objects in nearby supported
regions. If Cloudflare rejects a hint, the request fails with HTTP 503 and the
Worker logs `BASEWRIGHT_LOCATION_HINT`. Correct the setting and redeploy.

## Going back after an upgrade

Before a different Basewright version opens an existing workspace, the Worker
records the previous and incoming versions, the time in Unix milliseconds and,
when available, an exact Cloudflare recovery bookmark. Read the newest row
in the Durable Object’s SQLite console:

```sql
SELECT from_version, to_version, at, bookmark
FROM _worker_versions ORDER BY id DESC LIMIT 1;
```

The Worker keeps 20 rows. A blank (NULL) bookmark means there is no saved
recovery point for that opening. Cloudflare can restore the database to the
bookmark for 30 days. **Restoring loses everything written to the database
since that point**, including the row itself. Files in R2 are separate.
The local runtime has no recovery points, so you can’t use a bookmark recorded
there to restore the database.

Only code inside the Durable Object can [restore the database](https://developers.cloudflare.com/durable-objects/api/sqlite-storage-api/#pitr-point-in-time-recovery-api).
Call `await ctx.storage.onNextSessionRestoreBookmark(bookmark)` and save the
bookmark it returns so you can undo the restore. Then call `ctx.abort()` to
restart the object and apply the restore, and redeploy the older version afterwards.

## Build it yourself

You need Node.js and Rust.

```bash
rustup target add wasm32-unknown-unknown
cargo install worker-build --version 0.9.0 --locked
cd crates/basewright-worker
npx wrangler deploy
```

The repository's `wrangler.toml` runs `worker-build --release` before each
deploy or `wrangler dev`, so `worker-build` must be installed.

## Run it locally

```bash
npx wrangler dev
```

This runs the Worker in Cloudflare's own runtime on your machine, with a local
Durable Object database under `.wrangler/`. A generated setup code appears in the
terminal.

## Attachments

A `file` field stores its files in an R2 bucket. Where files go is a setting
of the Worker, not of the contract, so the same contract works on the program
and on the Worker. Without a bucket, file uploads and downloads answer
`501 files_not_configured`; everything else works.

```bash
npx wrangler r2 bucket create basewright-files
```

Then add to `wrangler.toml` and deploy again:

```toml
[[r2_buckets]]
binding = "FILES"
bucket_name = "basewright-files"
```

Each file is one object, named by its Basewright file id. Downloads are checked by
Basewright (the caller must be able to read the record and the field) and served
through the Worker; the bucket itself stays private. Uploads are capped at
10 MB; set `BASEWRIGHT_MAX_UPLOAD_MB` under `[vars]` to change it.

Set `BASEWRIGHT_APP_TITLE` under `[vars]` to name the app until its first version gives it a title ([start with Claude or ChatGPT](first-app.md)).

Set `BASEWRIGHT_MAX_RECORDS`, `BASEWRIGHT_MAX_FILES_MB` and `BASEWRIGHT_LIMIT_MESSAGE` under `[vars]` to [limit additions](limits.md).

The person who runs the server can set `BASEWRIGHT_LIVE_POLL_SECONDS` under `[vars]` to a whole number from 3 to 60. This sets how often open screens check for updates when the stream is unavailable.

Assets and issued documents live in the same bucket. R2 is written after the
database has committed, so a write to R2 that fails cannot undo it; Basewright
repairs the database instead and logs `could not store object` in the
Worker's logs: an upload or a new asset version is removed and the request
answers `500 file_store_error`; an issued document is kept in its database
row, so the issue stands. An object deleted from the bucket by hand is
answered with `500 file_missing` (downloads, kept documents) or a
`render_failed` naming the asset. A document that embeds an asset or image
the Worker has not read yet is refused with `fetch_needed` before anything is
written, and the Worker fetches the bytes and runs it once more; it never
runs a request again that was not refused that way.

## Backups

Give the Worker a second bucket, and it backs up the app every day, attached
files included:

```bash
npx wrangler r2 bucket create basewright-backups
```

```toml
[[r2_buckets]]
binding = "BACKUPS"
bucket_name = "basewright-backups"
```

Use one bucket for each app, for nothing else, and not the one bound as `FILES`: Basewright
removes old backups from it. Two settings under `[vars]` are optional:

| Setting | Meaning | Default |
|---|---|---|
| `BASEWRIGHT_BACKUP_TIME` | Time of day, `HH:MM`, in the app's time zone | `01:00` |
| `BASEWRIGHT_BACKUP_KEEP` | For how many days a backup is kept, 1 to 365 | `30` |

The first backup starts by itself soon after the app has its first version.
**Settings → Backups** shows an admin when the last one was made, when the next
one is due and what went wrong. **Back up now** makes one at once.

A backup shows the app as it was at one moment, while people go on working.
Each file is stored once, however many backups need it. All backups of the
newest day are kept, and the last one of each earlier day. If a backup fails,
Basewright tries again after 1, 5, 15, 30 and then every 60 minutes, and tells the
admins after the third time.

### Restore

1. In **Settings → Backups**, press **Download** next to the backup. It is an
   [app file](move-app.md#the-file).
2. Open a new, empty Basewright, on Cloudflare or on your own server, and
   [import the file](move-app.md#import) on its start page.

A backup never overwrites the app it came from. Do this once with a real backup
before you rely on it. Passwords, keys and connections are not in it:
see [what stays behind](move-app.md#what-stays-behind).

If the app itself no longer opens, deploy a new Worker with another name, an
empty `FILES` bucket and the same `BACKUPS` bucket. Install a small template
there, and its Backups page lists the old backups too. Download the one you
need and import it into another empty app.

An app only ever removes backups that it made itself. So the old ones stay in
the bucket until you delete them in Cloudflare, however long that takes. While
another app's backups are there, copies of deleted attachments stay as well.

### What it doesn't protect from

The bucket is private and R2 encrypts what it stores, but Basewright adds no
encryption of its own, and the bucket is in the same Cloudflare account as the
app. Someone who loses or can open the account loses or can read both. For a
copy elsewhere, download a backup from time to time and keep it safe.

## Things to know

- **Plan.** Signing in hashes the password, which takes a few hundred
  milliseconds of processor time. In the 2026-11-28 test, creating the admin
  took 1.2 s including hashing and every sign-in worked. Whether the free
  Workers plan's processor-time limit allows this was not measured; if sign-in
  fails on the free plan, use the paid Workers plan.
- **Region.** A [location hint](#where-the-database-is-created) cannot pin
  the data to Malaysia. If residency is a requirement, use the program with a
  database in a region you choose.
- **Backups.** Bind a [backup bucket](#backups). Cloudflare's own point-in-time
  recovery goes back 30 days, but only for the database: files in R2 are not
  covered by it.
- **Size.** The compiled Worker is about 1.4 MB (under 0.5 MB compressed).
- **Changing the app.** Develop against the program (`basewright dev`), then
  `basewright propose --url https://<worker address> --key <build key>`; an admin
  approves in the portal, exactly as with any other Basewright server.
- **D1.** This build uses Durable Object SQLite, not D1. D1 can only be called
  asynchronously, which would mean reworking every database call in the core.
