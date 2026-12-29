# Security

## Reporting a vulnerability

Please report privately through GitHub: **Security → Report a vulnerability**
on this repository. Do not open a public issue for a suspected vulnerability.
Include what you did, what happened, and the version or commit.

## What to know before exposing Basewright

- Create the admin account on the server machine before publishing it. From
  any other machine, creating the first admin needs the setup code from the
  server console or `basewright-setup-code.txt`.
- Unless the contract defines `roles` and `access` rules, everyone who can
  sign in sees all records.
- There is no two-factor sign-in. Five wrong passwords lock that user name
  for a minute.
- `basewright dev` skips sign-in for requests made directly on that machine. Do
  not use it for real data.
- API keys and passwords are stored only as hashes. A key is shown once.
- Whoever may change the contract decides where its webhooks send data. Give
  the `build` right only to people and agents you would trust with that.

## What we follow

We check Basewright against two public lists from OWASP: the
[Top 10:2025](https://owasp.org/Top10/2025/) (what goes wrong most often) and the
[Top 10 Proactive Controls](https://top10proactive.owasp.org/) (what to build in).

| Topic | In Basewright |
|---|---|
| Access control | Roles, record filters and field rules in the contract are checked by the engine on every read and write, the same for the UI, REST and MCP. |
| Safe settings | A new workspace needs a setup code or the server machine to make its first admin. The main page allows only its own scripts (Content-Security-Policy) and can't be put in another site's frame. |
| Supply chain | Rust and npm versions are locked. CI checks them against the RustSec and npm advisory lists on every change and once a day. New versions wait a week before we take them; security updates don't. |
| Cryptography | Passwords are hashed with a salt. API keys and sessions are stored as hashes. On Cloudflare, connector sign-ins are encrypted too. |
| Injection | Values reach the database as parameters, never as SQL text. Contract rules run in a small expression language without access to files or the network. |
| Sign-in | Repeated wrong passwords lock the name for a minute. Sessions end when a password is reset. |
| Integrity | Programs are published with SHA-256 checksums, which `basewright update` checks. npm publishing uses a one-time credential, no stored token. |
| Records | Changes, approvals, sign-ins and refused sign-ins of real accounts are in the audit log. |
| Errors | A refused write changes nothing: every write is one transaction. |
| Outgoing requests | Webhooks go to `https` addresses only (or localhost while developing), follow no redirect and can't use Basewright's own secret settings. |

Every fix comes with a test that fails without it.

Supported version: the latest release.
