# Sign-in links

A person who has signed in at the trusted site can open Basewright without typing a second password. The trusted site decides who may enter and can grant full control of this app. Enable this only for a site you trust with that authority.

**Whoever opens a link signs in as the person it names.** This includes a browser where someone else is signed in. The trusted site must authenticate the person, choose their identity and role on the server, and send them directly to a fresh link it made for that person right then. Protect the open action against cross-site requests. Keep the link out of logs, analytics, messages, shared pages and caches. Redact the query string at the proxy. Use a server-to-server request to end access.

## Settings

Set these on the server or as Worker bindings. Use a secret for the key.

| Setting | Value |
| --- | --- |
| BASEWRIGHT_LINK_KEY | An independent random secret shared only with the trusted site, at least 32 characters after normalization |
| BASEWRIGHT_LINK_URL | The trusted site's page for opening this app, for example `https://example.com/open` |
| BASEWRIGHT_LINK_HOME | Optional address of the trusted site's list of apps, for example `https://example.com/apps`. An invalid address logs a warning and hides Your apps. Sign-in links stay on. |
| BASEWRIGHT_LINK_TITLE | Optional label after “Continue with”. Defaults to the host of the link URL |
| BASEWRIGHT_PUBLIC_URL | The public origin of this app, for example `https://app.example.com` |

Use HTTPS. HTTP is accepted only on loopback. Set the public origin explicitly, without a path, query or fragment. An incoming Host header is chosen by the caller. Links are off unless all three required settings pass validation. Restart or redeploy after changes. With links on, GET /api/v1/auth/state includes a `link` object with `title` and `url`. When configured, `link.home` supplies the Your apps destination. Contracts cannot read link settings.

Trim surrounding whitespace, remove a leading byte-order mark (including the three misread bytes of a UTF-8 byte-order mark), then trim again. Count Unicode characters after this step and use the UTF-8 bytes with letter case preserved. Both servers must use exactly the same bytes.

The opening page receives `next` as a query parameter. Keep the local path, query and fragment intact when signing it. In particular, preserve the complete authorization query when someone connects an assistant. Validate the local destination before signing it. The browser never needs the key.

## Making a link

Encode a UTF-8 JSON object as unpadded base64url. Call that text P. Compute HMAC-SHA256 with the shared key over the ASCII bytes of `basewright link v1.` immediately followed by P, including the dot in the prefix. Encode the 32 raw result bytes as unpadded base64url S. The token is `P.S`. It must fit in 8,192 bytes.

| Field | Meaning |
| --- | --- |
| aud | Exact public origin including scheme and non-default port, without a trailing slash |
| act | `enter` or `end` |
| sub | Permanent unique person ID at the trusted site, 1–200 characters without control characters. Never recycle it |
| iat, exp | Integer Unix seconds. Expiry must be after issue and at most 60 seconds later. The server allows 10 seconds ahead for issue and 10 seconds past expiry |
| jti | Fresh random identifier for each attempt, 16–128 ASCII letters, digits, hyphens or underscores. Use at least 128 random bits in production |
| name | Required for enter. Stable unique account name, 1–64 ASCII letters, digits or any of `-_.@+` |
| role | Required for enter. `use`, `build` or `owner` |
| next | Optional local destination for enter. Defaults to / |

Unknown fields are ignored. Send a browser to `GET /auth/link?t=P.S`. A destination must start with a single slash. No backslash, whitespace, control characters or non-ASCII bytes are allowed. Use at most 4,000 characters. A query and fragment are fine. The destination cannot lead back to /auth/link.

A successful request ends the browser's previous session and returns 303 with a fresh session cookie and the destination. A refused link returns 403 with a way back to the trusted site. Generate a fresh token after every attempt, including after an error.

### Worked example

At Unix second 1700000000, with the example key `0123456789abcdef0123456789ABCDEF`, the exact JSON bytes, without a trailing newline, are

```json
{"aud":"https://app.example.com","act":"enter","sub":"person-42","name":"lee+work","role":"use","iat":1700000000,"exp":1700000060,"jti":"6gS2qf_iwZA5lW-3","next":"/tasks?mine=1#today"}
```

The full token is

```text
eyJhdWQiOiJodHRwczovL2FwcC5leGFtcGxlLmNvbSIsImFjdCI6ImVudGVyIiwic3ViIjoicGVyc29uLTQyIiwibmFtZSI6ImxlZSt3b3JrIiwicm9sZSI6InVzZSIsImlhdCI6MTcwMDAwMDAwMCwiZXhwIjoxNzAwMDAwMDYwLCJqdGkiOiI2Z1MycWZfaXdaQTVsVy0zIiwibmV4dCI6Ii90YXNrcz9taW5lPTEjdG9kYXkifQ.6wp5Pe7IUAGbmAaM_pPPS_pmk0Ws7NMUvxFAfdEcHnY
```

## Accounts and removal

The first account needs an owner link and takes the place of first-admin setup. A new account has no usable password. Admins can set one. A linked account keeps its local name and contract roles. A change to the proposed name does not rename the account. Choose the name once and keep sending it. Reserve a distinct name for each person. For a new account, a collision with a person or a digital employee refuses the link. Basewright never joins accounts by name.

Use and build set initial access. Later changes in Settings → People take precedence. Owner always grants admin access and clears a removal. A suspension still blocks every link.

Removing someone keeps the trusted site’s ID blocked. An admin can list removals with GET /api/v1/users/removed. Each item has an opaque id, name, removed_at and removed_by. POST /api/v1/users/removed/{id}/allow with an empty JSON object lets them return. Their next valid link creates a fresh account. Historical records keep names. Choose a new name if record permissions or business rules depend on the old one.

## Ending access

Send POST /api/v1/auth/link/end with Content-Type application/json and body `{"t":"P.S"}`. Sign a new token with act end and the same aud and sub, plus iat, exp and a fresh jti. Success returns 200 and `{"ended":true}` even for an unknown person. Invalid tokens return 403. After a server error retry with a fresh jti.

End closes the account to sign-in and use of personal API keys. It revokes browser sessions, authorization codes, access and refresh tokens, push subscriptions and private downloads. It preserves the password, personal key definitions, account, admin status, local roles and data. Standalone command-line keys keep working. End does not sign anyone out of the trusted site or revoke an external provider's credentials.

A fresh enter must have an iat strictly later than the greatest end iat for that person. Wait for the next second if necessary. A delayed end closes access again and the time barrier never moves backwards. Keep the trusted site's clocks synchronized. After re-entry the existing password and personal keys work again. Sessions and grants must be created afresh. Suspension and administrative removal have their own recovery rules.

## Rotation and recovery

Rotate by pausing issuance, replacing the secret on both sides and every server instance, restarting or redeploying, then resuming issuance. Outstanding links signed with the previous key fail. Existing sessions continue. Use end to revoke access. Keep the same identity namespace when changing keys. Back up the database, including accounts and link state. After restoring an older copy, reconcile later removals and ends and rotate the secret before accepting traffic.

## Operations

GET /api/v1/whoami includes a boolean has_password. A new account created by link reports false. Owners can set a password through the ordinary account settings.

Scheduled exports use the current permissions of whoever holds the run_as name. Removing a manager leaves digital employees enabled as configured. An admin can choose a new manager. Check the record history and current assignments before reusing a name.

Native account creation uses a transaction. End records the closure first so a cleanup failure leaves the account closed. A Worker can retain earlier writes. Repeat an interrupted removal to finish it. For a failed end, issue a fresh end. A one-use ID stays spent when a later step fails. Keep consumed IDs until the expiry allowance passes. A subject's latest end and removal survive account deletion.
