# Sign-in links

A person who has signed in at the trusted site can open Basewright without typing a second password. The trusted site decides who may enter and can grant full control of this app. Enable this only for a site you trust with that authority.

An entry link works only in the browser that started the request. If someone sends their own link to another person, the second browser lacks the matching cookie. A successful entry can still replace an existing session. The trusted site must authenticate the person, check their access to this app and select their ID, name and role on the server. Protect the opening action against cross-site requests and bind the return parameters to the person's own sign-in attempt. Keep tokens out of logs, analytics, messages, shared pages and caches. Redact query strings at the proxy. Use a server-to-server request to end access.

## Settings

Set these on the server or as Worker bindings. Use a secret for the key.

| Setting | Value |
| --- | --- |
| BASEWRIGHT_LINK_KEY | An independent random secret shared only with the trusted site, at least 32 characters after normalization. On a Cloudflare Worker without `BASEWRIGHT_SECRETS_KEY` it also protects [mail sign-ins](deploy-cloudflare-worker.md#reading-mail): after you change it, connect mail again |
| BASEWRIGHT_LINK_URL | The trusted site's page for opening this app, for example `https://example.com/open` |
| BASEWRIGHT_LINK_HOME | Optional address of the trusted site's list of apps, for example `https://example.com/apps`. An invalid address logs a warning and hides Your apps. Sign-in links stay on. |
| BASEWRIGHT_LINK_TITLE | Optional label after “Continue with”. Defaults to the host of the link URL |
| BASEWRIGHT_PUBLIC_URL | The public origin of this app, for example `https://app.example.com` |

Use HTTPS. HTTP is accepted only for `localhost`, names ending in `.localhost` and loopback IP addresses. Set the public origin explicitly, without a path, query or fragment. An incoming Host header is chosen by the caller. Links are off unless all three required settings pass validation. Restart or redeploy after changes. With links on, GET /api/v1/auth/state includes a `link` object with `title`. When configured, `link.home` supplies the Your apps destination. Contracts cannot read link settings.

Trim surrounding whitespace, remove a leading byte-order mark (including the three misread bytes of a UTF-8 byte-order mark), then trim again. Count Unicode characters after this step and use the UTF-8 bytes with letter case preserved. Both servers must use exactly the same bytes.

## Starting in the browser

1. Send the browser to `GET /auth/start?next=%2Ftasks%3Fmine%3D1%23today` on the app. The first-run, sign-in and assistant consent pages do this for **Continue with**. The password option stays under **Use a password**. Even a signed-in browser goes through the trusted site.
2. Basewright sets a host-only, HttpOnly, Secure, SameSite=Lax cookie named `__Host-basewright-link` at path `/`. On loopback HTTP it uses `basewright-link` without Secure. A start renews the same 32 random bytes, written as 64 lowercase hex characters, for one hour so two tabs can finish independently.
3. The browser follows a 303 to `BASEWRIGHT_LINK_URL`. Its query keeps other parameters and replaces any `next` and `state`. Read both once with a query parser. Missing or unsuitable destinations become `/`. The state is unpadded base64url of the raw SHA-256 digest of the ASCII prefix `basewright link state v1.` followed by the cookie text. The trusted site receives the digest, while the cookie stays on the app host. Responses use `Cache-Control: no-store` and `Referrer-Policy: no-referrer`.
4. Keep the pair together through authentication. Preserve the path, query and fragment, including the complete authorization query when connecting an assistant. Sign both values into a fresh enter token and redirect the same browser directly to this app’s `/auth/link?t=P.S`. Keep the key on the server. Use a fixed app origin for the callback.

## Making a link

Encode a UTF-8 JSON object as unpadded base64url. Call that text P. Compute HMAC-SHA256 with the shared key over the ASCII bytes of `basewright link v1.` immediately followed by P, including the dot in the prefix. Encode the 32 raw result bytes as unpadded base64url S. The token is `P.S`. It must fit in 8,192 bytes.

| Field | Meaning |
| --- | --- |
| aud | Exact public origin including scheme and non-default port, without a trailing slash |
| act | `enter`, `end`, `usage`, `limits` or `pause` |
| sub | Required for `enter` and `end`. Ignored for the others. Permanent unique person ID at the trusted site, 1–200 characters without control characters. Never recycle it |
| iat, exp | Integer Unix seconds. Expiry must be after issue and at most 60 seconds later. The server allows 10 seconds ahead for issue and 10 seconds past expiry |
| jti | Fresh random identifier for each attempt, 16–128 ASCII letters, digits, hyphens or underscores. Use at least 128 random bits in production |
| name | Required for enter. Stable unique account name, 1–64 ASCII letters, digits or any of `-_.@+` |
| role | Required for enter. `use`, `build` or `owner` |
| state | Required string for enter. Copy the exact value from the start redirect |
| next | Optional local destination for enter. Defaults to / |

Unknown fields are ignored. Send a browser to `GET /auth/link?t=P.S`. A destination must start with a single slash. No backslash, whitespace, control characters or non-ASCII bytes are allowed. Use at most 4,000 characters. A query and fragment are fine. The destination cannot lead back to `/auth/link` or `/auth/start`.

To open the workspace in the language the person uses on the trusted site, add `lang` to the query of `next`, for example `/?lang=ms#/Tasks`. [Language and translation files](ui.md#language-and-translation-files) says how it is used.

Success ends the previous browser session and returns 303 with a fresh session cookie and the destination. The browser keeps the start cookie. The app checks the signature, fields and browser state before spending the one-use ID. A refusal for the wrong browser leaves the link usable in the original one.

**Try again** starts another trip through `/auth/start`. It carries the local destination only if the signature verified and the path is safe. Issue a fresh token for each attempt.

| Response | Meaning |
| --- | --- |
| 403 “This link did not work or was used already. If this happens again, allow cookies for this site in your browser.” | The link failed validation, the browser did not match or blocks cookies, the ID was spent or the account cannot sign in. Start again in the same browser. |
| 403 “This app already has an account named lee+work. Ask an admin of this app to remove it, then try again.” | The proposed name belongs to another account. Confirm ownership before removing any account. The attempt spent its ID. |
| 403 “Your access was removed. Ask an admin of this app.” | Ask an admin to use **Let back in** on the People page before retrying. |
| 500 “Something went wrong. Try again.” | The server could not finish. Check the server log for the reason. |

### Worked example

For cookie value `0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef`, the state is `HoWpue7ad6P8uRJOPK-ukyhQ95BIJK5AodblCVVwKjk`. At Unix second 1700000000, with the example key `0123456789abcdef0123456789ABCDEF`, the exact JSON bytes, without a trailing newline, are

```json
{"aud":"https://app.example.com","act":"enter","sub":"person-42","name":"lee+work","role":"use","iat":1700000000,"exp":1700000060,"jti":"6gS2qf_iwZA5lW-3","next":"/tasks?mine=1#today","state":"HoWpue7ad6P8uRJOPK-ukyhQ95BIJK5AodblCVVwKjk"}
```

The full token is

```text
eyJhdWQiOiJodHRwczovL2FwcC5leGFtcGxlLmNvbSIsImFjdCI6ImVudGVyIiwic3ViIjoicGVyc29uLTQyIiwibmFtZSI6ImxlZSt3b3JrIiwicm9sZSI6InVzZSIsImlhdCI6MTcwMDAwMDAwMCwiZXhwIjoxNzAwMDAwMDYwLCJqdGkiOiI2Z1MycWZfaXdaQTVsVy0zIiwibmV4dCI6Ii90YXNrcz9taW5lPTEjdG9kYXkiLCJzdGF0ZSI6IkhvV3B1ZTdhZDZQOHVSSk9QSy11a3loUTk1QklKSzVBb2RibENWVndLamsifQ.q3ogT5TGyvISisHiZB8uqmtErhXvjUBPcmdGG1IeQPk
```

## Accounts and removal

To create the first account by link, send an owner role. This skips the setup code. A fresh account has no usable password. Admins can set one. A linked account keeps its local name and contract roles. A change to the proposed name does not rename the account. Choose the name once and keep sending it. Reserve a distinct name for each person. For a new account, a collision with a person or a digital employee refuses the link. Basewright never joins accounts by name.

Use and build set initial access. Later changes in Settings → People take precedence. Owner always grants admin access and clears a removal. Admin access does not outlive an [end](#ending-access): the first link after it sets an admin to the role it sends. A suspension still blocks every link.

Removing someone keeps the trusted site’s ID blocked. An admin can list removals with GET /api/v1/users/removed. Each item has an opaque id, name, removed_at and removed_by. POST /api/v1/users/removed/{id}/allow with an empty JSON object lets them return. Their next valid link creates a fresh account. Historical records keep names. Choose a new name if record permissions or business rules depend on the old one.

For the signed calls `usage` and `limits`, see [Usage and limits](limits.md). For `pause`, see [Pausing an app](#pausing-an-app).

## Ending access

Send POST /api/v1/auth/link/end with Content-Type application/json and body `{"t":"P.S"}`. Sign a new token with act end and the same aud and sub, plus iat, exp and a fresh jti. Success returns 200 and `{"ended":true}` even for an unknown person. Invalid tokens return 403. End ignores state and needs no browser cookie. A server failure returns 500 with “Something went wrong. Try again.” Check the log and retry with a fresh jti.

End closes the account to sign-in and use of personal API keys. It revokes browser sessions, authorization codes, access and refresh tokens, push subscriptions and private downloads. It preserves the password, personal key definitions, account, local roles and data. An admin who returns with `use` or `build` gets that access and is no longer an admin, even if the app then has none; a link with `owner` always restores one. To take admin access away from someone who stays, end their access and send the new role on their next link. End, suspension and removal revoke unused upload links created in the app, through an assistant or with a personal key, even if the key has since been deleted. A key that someone made with one of their own keys is theirs too. Standalone command-line keys keep working, and so do keys made with one. End does not sign anyone out of the trusted site or revoke an external provider's credentials.

A fresh enter must have an iat strictly later than the greatest end iat for that person. Wait for the next second if necessary. A delayed end closes access again and the time barrier never moves backwards. Keep the trusted site's clocks synchronized. After re-entry the existing password and personal keys work again. Sessions and grants must be created afresh. Suspension and administrative removal have their own recovery rules.

## Pausing an app

A trusted site that closes an app to people, for example while a customer's account is stopped, can also stop what the app does by itself. Send POST /api/v1/auth/link/pause with body `{"t":"P.S"}`. Sign a token with act pause, no sub and the field `paused`: true to pause, false to let the app go on. Success returns 200 and `{"applied":true,"paused":true}`. An earlier issue time than the last call's gives `applied` false and changes nothing. A later or equal time applies. A missing or unsuitable `paused` returns 422 `invalid_pause`. Other answers are those of `usage` and `limits`. A version without this call returns another status than 200 or 422 and doesn't pause.

A paused app

- sends no emails, webhook deliveries and push notifications, and reads no mail
- changes no calendars
- runs no automations, scheduled exports or work of digital employees.

What is under way stops at its next step: the email that is being sent still arrives, the next one waits. Digital employees that work through a command line finish the run they are in. Backups go on. What was due waits in its queue.

When the app goes on

- emails, webhook deliveries, automation runs and tasks of digital employees that were due within the last 24 hours are done now
- those that were due earlier end as failed, with the reason, so that nobody gets weeks of email at once. People can send the email or run the automation again. Admins get one notification that says how many there are
- an email that a digital employee was about to send by itself waits for its manager
- mail that came meanwhile is read, calendars are brought up to date, and a schedule runs once for the slots it missed, as after a time when the server was switched off.

Pausing keeps nobody out. People who can still open the app can work in it, and what they set off waits. They aren't told that it is paused, so close the app to them as well. The pause outlasts a restart and an update. It is in the audit log as `pause` and `resume` by `site`, and in the [usage report](limits.md#reading-the-report) as `paused`. Restoring an older copy of the database brings back what applied then, so pause the app again afterwards. Starting the server with sign-in links disabled ends a pause, because nobody could end it any more.

With the example key at Unix second 1700000000:

```json
{"aud":"https://app.example.com","act":"pause","iat":1700000000,"exp":1700000060,"jti":"example-id-00003","paused":true}
```

```text
eyJhdWQiOiJodHRwczovL2FwcC5leGFtcGxlLmNvbSIsImFjdCI6InBhdXNlIiwiaWF0IjoxNzAwMDAwMDAwLCJleHAiOjE3MDAwMDAwNjAsImp0aSI6ImV4YW1wbGUtaWQtMDAwMDMiLCJwYXVzZWQiOnRydWV9.CiJGnXxLNGQH5i-gTHjIpT18co-03_Om-C6k0y-JqAY
```

## Rotation and recovery

Rotate by pausing issuance, replacing the secret on both sides and every server instance, restarting or redeploying, then resuming issuance. Outstanding links signed with the previous key fail. Existing sessions continue. Use end to revoke access. Keep the same identity namespace when changing keys. Back up the database, including accounts and link state. After restoring an older copy, reconcile later removals and ends and rotate the secret before accepting traffic.

## Operations

GET /api/v1/whoami includes a boolean has_password. A new account created by link reports false. Owners can set a password through the ordinary account settings.

Scheduled exports use the current permissions of whoever holds the run_as name. Removing a manager leaves digital employees enabled as configured. An admin can choose a new manager. Check the record history and current assignments before reusing a name.

Account creation uses a transaction. End records the closure first so a cleanup failure leaves the account closed. Repeat an interrupted removal to finish it. For a failed end, issue a fresh end. A one-use ID stays spent when a later step fails. Keep consumed IDs until the expiry allowance passes. A subject's latest end and removal survive account deletion.
