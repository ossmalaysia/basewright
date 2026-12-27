# Deploying Basewright to the cloud

You choose two things: **where the data lives** and **where the program runs**.

| Database | What it is | Program needs |
|---|---|---|
| **SQLite** (default) | One file beside the program | A persistent disk and exactly one instance |
| **PostgreSQL** | Supabase, Render PostgreSQL, Neon, or your own | No disk, and it can be replaced or restarted freely. Still one instance at a time |

- Start with SQLite on one small server if you want the fewest moving parts.
- Choose PostgreSQL if you want managed backups, a host without persistent
  disks, or your data in a database service you already use.

The choice is one setting. Everything else (contract, rules, roles, API, MCP)
behaves the same; the same end-to-end test suite runs against both.

## PostgreSQL

Give Basewright the connection string and it uses PostgreSQL instead of a file:

```bash
basewright serve --database-url "postgres://user:password@host:5432/dbname"
```

or set `BASEWRIGHT_DATABASE_URL` (or `DATABASE_URL`). Basewright creates its own
tables in that database. Use a database dedicated to Basewright.

**The database is the source of truth.** It holds the records, accounts, audit
log and every version of the contract, so a server with an empty disk comes
back with the same app.

**Run one instance at a time.** Each instance saves changes one at a time
within itself, and that is what keeps a rule such as "stock cannot go below
zero" true when two people act at the same moment. Two instances on the same
database do not wait for each other, so two picks of the last unit in stock,
one on each instance, can both succeed. A standby that starts only when the
first instance has stopped is fine. Several active instances on one database
are not supported yet.

### Supabase

In the Supabase dashboard open **Connect** and copy a connection string
([Supabase: connecting to Postgres](https://supabase.com/docs/guides/database/connecting-to-postgres)):

| String | Use it? |
|---|---|
| **Session pooler** (`...pooler.supabase.com:5432`) | Yes. Works from IPv4-only hosts. |
| **Direct connection** (`db.<project>.supabase.co:5432`) | Yes, if your host has IPv6 or you have Supabase's IPv4 add-on. |
| **Transaction pooler** (port `6543`) | **No.** It does not support prepared statements, which Basewright uses. |

### Render PostgreSQL

Create a PostgreSQL database in Render and use its **internal** connection
string when Basewright also runs on Render, or the **external** one from
elsewhere. [`render.yaml`](../render.yaml) in this repository is a Blueprint
that creates both the web service and the database; it has not yet been
deployed for real by this project.

### Connection security

Basewright follows the standard `sslmode` setting in the connection string and
prints which mode is in effect when it starts.

| `sslmode` | Encrypted | Server identity checked | Notes |
|---|---|---|---|
| (not set), `prefer` | If the server offers it | No | Same default as `psql` |
| `require` | Always | No | Render requires TLS for external connections |
| `verify-full` | Always | Yes | Recommended across the public internet |
| `disable` | No | No | Private networks only |

For `verify-full`, providers that sign with their own authority (Supabase
does) need their root certificate: download it from the provider and set
`BASEWRIGHT_DB_CA_FILE=/path/to/root.crt`.

### Backups with PostgreSQL

Use your provider's backups or `pg_dump`. `basewright backup` is for SQLite.

### Moving from SQLite to PostgreSQL

There is no migration tool yet. A new PostgreSQL workspace starts empty;
re-create it with `basewright propose` for the contract and the REST API for the
records.

## SQLite on one server

One small server, the container image, and a Cloudflare Tunnel in front. No
inbound ports are opened, TLS is handled by Cloudflare, and the data stays on a
disk you choose the region for.

## What a host must provide for SQLite

| Need | Why |
|---|---|
| A **persistent disk** mounted at `/data` | The database and contract live there. Without it, a restart loses everything. |
| **Exactly one instance** | The database is SQLite on local disk. Two instances would each have their own data. |
| **Always on** (no scale-to-zero) | Sessions and the database are local to the instance. |
| HTTPS in front | Sign-in cookies and AI client sign-in require it. A tunnel or the platform's proxy provides it. |

This rules out serverless platforms that start several copies or stop idle
ones. It fits a virtual machine, or a container platform that offers a
persistent volume and a fixed single instance.

**Data residency.** Pick the provider region where the disk lives. If your data
must stay in Malaysia, choose a provider with a Malaysia region and confirm it
with them; the Cloudflare Tunnel only carries traffic, it does not store your
records.

## Recommended: one server with Docker and a Cloudflare Tunnel

1. On the server, install Docker, then fetch the compose file:

   ```bash
   curl -fsSLO https://raw.githubusercontent.com/ossmalaysia/basewright/main/docker-compose.yml
   ```

2. In the Cloudflare dashboard create a tunnel with a public hostname pointing
   at `http://basewright:8080`, and copy its token
   (see [deploy-cloudflare.md](deploy-cloudflare.md) for the tunnel steps).

3. Beside the compose file, create `.env`:

   ```bash
   BASEWRIGHT_PUBLIC_URL=https://basewright.example.com
   TUNNEL_TOKEN=<the tunnel token>
   ```

4. Start Basewright first, without the tunnel:

   ```bash
   docker compose up -d
   ```

5. Read the setup code, then create the admin account. From the server itself
   open `http://localhost:8080` (or use an SSH port forward) and enter the code:

   ```bash
   docker compose logs
   ```

6. Only then publish it:

   ```bash
   docker compose --profile tunnel up -d
   ```

Creating the admin before the tunnel is up means nobody else can reach the
sign-up page first. The setup code is a second safeguard, not a substitute.

## Without Docker

Install the program and run it as a service on the server, then point a
tunnel at it. See [operations.md](operations.md).

```bash
curl -fsSL https://raw.githubusercontent.com/ossmalaysia/basewright/main/install.sh | sh
```

```bash
sudo basewright service install --dir /srv/basewright --public-url https://basewright.example.com
```

## Configuration

Flags win; these environment variables are the fallback.

| Variable | Flag | Default | Meaning |
|---|---|---|---|
| `BASEWRIGHT_DATA_DIR` | `--contract`, `--db` | current folder (`/data` in the image) | Folder holding `contract.yaml` and `basewright.db` |
| `BASEWRIGHT_HOST` | `--host` | `127.0.0.1` (`0.0.0.0` in the image) | Address to listen on |
| `BASEWRIGHT_PORT` or `PORT` | `--port` | `8080` | Port |
| `BASEWRIGHT_PUBLIC_URL` | `--public-url` | none | Public https address; required for AI client sign-in |
| `BASEWRIGHT_APP_TITLE` | | none | What an app is called until its first version gives it a title ([start with Claude or ChatGPT](first-app.md)) |
| `BASEWRIGHT_DATABASE_URL` or `DATABASE_URL` | `--database-url` | none (SQLite) | PostgreSQL connection string (an explicit `--db` or `--database-url` flag wins over it) |
| `BASEWRIGHT_DB_CA_FILE` | | none | Extra root certificate for `sslmode=verify-full` |

For [sign-in links from the trusted site](sign-in-links.md), configure `BASEWRIGHT_PUBLIC_URL`, `BASEWRIGHT_LINK_KEY`, `BASEWRIGHT_LINK_URL`, `BASEWRIGHT_LINK_TITLE`, and `BASEWRIGHT_LINK_HOME`. The title and the URL for the trusted site’s list of apps are optional. Keep the key in a secret. Send browsers to `/auth/start` on the app. The trusted site receives `next` and `state` and signs both after authenticating the person.

`GET /healthz` returns `200` when the server and its database are up. It needs
no sign-in and reveals no data.

## Backups

`basewright backup` writes a consistent copy of the database and the contract
while the server keeps running.

```bash
docker compose exec keelson basewright backup --out /data/backups/2026-11-28
```

Copy that folder off the server (object storage, another machine). A backup
that stays on the same disk does not protect against losing the disk. To
restore, stop Basewright and copy the backup's `keelson.db` to the path your
server uses for its database. Restore `contract.yaml` and the `files/` folder
beside it, then start Basewright.

## Upgrading

```bash
docker compose pull && docker compose up -d
```

Take a backup first. The data folder is untouched by an upgrade.

## Limits

- One instance, with SQLite or PostgreSQL alike: suited to a small team. Several threads answer requests (one per processor, up to 8; set `BASEWRIGHT_WORKERS` to change it), so a slow list does not hold up the rest. Changes are saved one at a time.
- With SQLite there is no high availability; recovery is restoring a backup.
- With PostgreSQL each request thread has its own connection, and every
  request makes a few round trips to the database: keep the two in the same
  region.
- No tool yet to move an existing SQLite workspace into PostgreSQL.
- No built-in scheduled backups: run the backup command from the server's
  scheduler.
