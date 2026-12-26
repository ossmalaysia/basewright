# Basewright sales demo (Next.js)

[Try the demo](https://demo.basewright.app). The Next.js pages use the released
Basewright v0.0.26 Worker. The contract sets the stages, allowed moves, lost
reason, weighted forecast and access rules. When a move fails, the card shows
Basewright's message.

The two passwords on the sign-in page are public on purpose. `sales.demo`
sees their own deals, with cost and margin hidden. `manager.demo` sees every
deal and both figures. Anyone can edit the sample data. Use made-up details.
Keep the admin password private. Never put it in the pages or their config.

## Prepare the release

Start in `examples/sales-demo`. Use Node 22.15 or later in the 22 series
and the existing lockfile.
Download `basewright-worker.tar.gz` from the
[v0.0.26 release](https://github.com/ossmalaysia/basewright/releases/tag/v0.0.26)
into `backend/`. Check the digest before unpacking. Stop if the check fails.

```sh
npm ci
cd backend
echo '4e8c5123639904fc3bc12db4b94d03b2839ab4da64b742e06e1f015491762066  basewright-worker.tar.gz' | shasum -a 256 -c -
tar -xzf basewright-worker.tar.gz
```

Keep the package in the ignored `backend/basewright-worker/` directory.
The wrapper imports its `build/index.js` and uses the adjacent Wasm file.
Run Wrangler from `backend/` so it finds `backend/wrangler.jsonc` first.
The file one level up configures the pages.

## Deploy the backend first

Sign in to Wrangler with access to the basewright.app zone. Export
`CLOUDFLARE_ACCOUNT_ID` for that account. Use a private shell or secret
manager to export `BASEWRIGHT_SETUP_CODE` and `DEMO_ADMIN_PASSWORD`.
Choose a fresh setup code and a separate admin password of at least ten
characters. The admin name defaults to `admin`. Set `DEMO_ADMIN_NAME`
if you use another name. Treat the unclaimed Worker's logs as private.
The release logs its setup code until an admin exists.

Deploy from the region where you want the data to live. The database is
placed near the first caller. Run setup from that region immediately after
deploying so it makes the first request, before anyone opens the site.

Wrangler 4.169.0 can upload the setup code with the first deploy. The
commands below create a temporary file in /tmp that only you can read
and remove it when the subshell exits. Run them from `backend/` with
the setup code and admin password already exported.

```sh
export BASEWRIGHT_URL=https://demo-app.basewright.app
export DEMO_SALES_PASSWORD=basewright-demo-sales
export DEMO_MANAGER_PASSWORD=basewright-demo-manager
(
  umask 077
  secrets=$(mktemp /tmp/basewright-demo.XXXXXXXX) || exit 1
  trap 'rm -f "$secrets"' EXIT
  node -e 'const code = process.env.BASEWRIGHT_SETUP_CODE
    if (!code) throw new Error("Missing BASEWRIGHT_SETUP_CODE")
    process.stdout.write(JSON.stringify({ BASEWRIGHT_SETUP_CODE: code }))' > "$secrets" || exit 1
  npx wrangler deploy --secrets-file "$secrets"
) && node setup.mjs setup
```

Setup checks for an existing admin first. On an empty server it creates
the admin and an empty workspace,
proposes and approves the contract, assigns roles, loads the sample records
and registers Sales demo. Only the public OAuth client id goes to stdout.
The default callback is `https://demo.basewright.app/auth/callback`.

If setup stops after creating the admin, it cannot run again on that server.
On a fresh server with only demo data, run `npx wrangler delete basewright-demo`
from `backend/` and confirm deletion. This deletes the database too. Choose a
fresh setup code, then repeat the backend deploy and setup steps.

## Deploy the pages

Return to `examples/sales-demo`. Replace the value of `BASEWRIGHT_CLIENT_ID` in
`wrangler.jsonc` with the client id. The OpenNext adapter deploys the pages
to `demo.basewright.app`.

```sh
cd ..
npm run deploy
```

## Try both parts locally

Use the same release package. In `backend/`, put a fresh
`BASEWRIGHT_SETUP_CODE=...` in the ignored `.dev.vars`. Use a separate
local admin password. Start the Worker with its local public address.

```sh
npx wrangler dev --port 8787 --var BASEWRIGHT_PUBLIC_URL:http://localhost:8787
```

In a second shell in `examples/sales-demo`, export the same local setup
code and local `DEMO_ADMIN_PASSWORD`. Then run:

```sh
export BASEWRIGHT_URL=http://localhost:8787
export DEMO_CALLBACK_URL=http://localhost:3000/auth/callback
export DEMO_SALES_PASSWORD=basewright-demo-sales
export DEMO_MANAGER_PASSWORD=basewright-demo-manager
export BASEWRIGHT_CLIENT_ID="$(node backend/setup.mjs setup)"
npm run dev
```

Open http://localhost:3000. Use either demo account. To show the login hints
locally, copy the `DEMO_ACCOUNTS` value from `wrangler.jsonc` into
`.env.local` as a single-quoted JSON array. You can also keep the local
backend URL and client id there. Each server issues its own id.

## Reset the records

From `backend/`, export the backend URL, admin credentials and both public
passwords as above. Run `node setup.mjs reset`. It restores both passwords,
signs those accounts out, removes **all** tasks, deals, contacts, companies
and agent skills, then loads the examples with fresh due dates. It keeps
the OAuth registration. Run it again if interrupted.

Reset accepts exactly `https://demo-app.basewright.app` or HTTP or HTTPS
on `localhost`, `127.0.0.1` or `[::1]` with an optional local port. It
checks the live app name is `sales-demo` before changing anything. This
protects other workspaces on a developer's machine. Setup also requires
HTTPS outside those local hosts. Both commands refuse redirects to keep
credentials on the chosen server.

The Worker refuses changes to your own password. Otherwise one visitor
could lock everyone else out. Admins can reset passwords through the users
API. Only admins can delete records or write skills. AI clients follow
skill instructions, so visitors may only read them. The pages use no
files and the demo has no storage bucket for uploads.

## Offline checks

From the demo directory, use the v0.0.26 program on your path.

```sh
node --test
basewright validate backend/contract.yaml
basewright test --contract backend/contract.yaml
```

## How sign-in works

People sign in on Basewright with OAuth 2.1 and PKCE. The pages call the
REST API with a token for that person. Basewright applies their role.

| File | Job |
|---|---|
| `app/auth/login/route.ts` | Creates a verifier and state and sends the visitor to `/oauth/authorize` |
| `app/auth/callback/route.ts` | Checks state and trades the code for tokens at `/oauth/token` |
| `app/auth/refresh/route.ts` | Trades the refresh token for a new access token |
| `app/auth/logout/route.ts`, `app/auth/expired/route.ts` | Clear the tokens |
| `lib/session.ts` | Reads HttpOnly cookies and sends signed-out visitors to `/signin` |
| `lib/basewright.ts` | Calls Basewright as the signed-in person |
