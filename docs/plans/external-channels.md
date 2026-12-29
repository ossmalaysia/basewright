# External channels (phase 1)

A chat agent can talk to many people through one connection. External channels let the
contract define which entity represents each person, how the engine matches their identity,
and which records and fields the agent can access on their behalf.

## Contract: `external:` section

```yaml
external:
  subject_entity: Member           # the entity an outside person resolves to
  identities:                      # subject kind -> field on subject_entity
    phone: { field: phone, match: phone }
    email: { field: email, match: lower }
    # short form `kind: field` means `{ field, match: exact }`
    # match rules: exact | lower | phone (keep ASCII digits, prefix `+`) |
    #   lid (keep the digits before any `:device` suffix, append `@lid`)
    # Both the presented value and the stored field are normalised with the same rule.
    # Store identity values in normalised form for indexed matching.
    # Several kinds may point at one subject entity; a subject resolves when exactly one
    # record with the access flag matches the presented kind; two or more = no subject.
  access_flag: external_access  # bool field on subject_entity; only true rows can match
  exclude_where: "status == 'ARCHIVED'"  # optional; matching rows never resolve
```

Validation (`basewright validate`):
- `subject_entity` must exist; every identity field and `access_flag` must be fields on it;
  `access_flag` must be `type: bool`; `exclude_where` must parse and use only paths that
  resolve from the subject entity.
- Any role with `external: true` requires the `external:` section.
- An access rule whose `roles` include an external role:
  - must have a `fields: [...]` list naming fields of that entity (`id` is always returned);
  - must reference `user.subject` (or `user.subject.<path>`) in its `where`, unless the rule
    says `public: true`;
  - may not be combined in one rule with non-external roles (keep the rules separate).
- The `access_flag` field should be written only by non-external roles; validation errors if
  an external role's rule allows create/update on the subject entity with `access_flag` in
  its `fields`.

## Roles

`roles: { member_agent: { external: true, ... } }` marks a role as external. External roles
are only ever held by channel principals. A person, key or OAuth client cannot hold one, and a
channel principal holds exactly one external role and nothing else (validation of the
channel and of role assignment refuse otherwise).

## Channel principal

- Created only on screen by an admin/owner: name, the subject kinds it may present (from the contract's `identities`), the external
  role, and an allowed tool list (subset of the external MCP tools). The channel secret is
  shown once; only its SHA-256 is stored. Channels can be disabled and deleted.
- A channel actor: `all_data: false`, scope `use`, roles = [its external role], a new
  `Actor.external` marker carrying channel name and the resolved subject (or none).
- A channel secret is accepted only by `POST /api/v1/external/tokens`.
  A subject token is accepted only by `POST /mcp/external`.
- Admin, owner, person, key and OAuth tokens are refused on `/mcp/external`.

## Per-subject tokens

`POST /api/v1/external/tokens`, `Authorization: Bearer <channel secret>`,
body `{"subject": "phone:+12025550101"}` or `{"subject": "email:member@example.com"}`.
The contract defines the kinds, and each channel lists the kinds it may present. A chat
channel must only submit identifiers the messaging platform verified for that sender.
The endpoint returns
`{"token": "...", "expires_in": 900}`. The token is opaque, stored hashed, bound server-side
to the channel and subject string, and expires after 15 minutes. Each channel allows up to
10 exchanges per normalized subject and 120 exchanges total per minute. Excess exchanges
return HTTP 429.

Resolution happens on each call (so a cleared flag takes effect at once): the subject string
resolves to exactly one `subject_entity` record where the identity field equals the value,
`access_flag` is true and `exclude_where` is not true. Zero or several matches means no
subject. No subject means only `public: true` rules grant anything.

## Rule language

`user.subject` is the resolved record id (null without a subject). Paths through its refs are
allowed: `user.subject.account` is the subject record's `account` ref value. These bind in
`can`/`can_with` and in `translate_read`, so list queries stay SQL-filtered and indexed:
`member == user.subject` and `account == user.subject.account` become parameter binds.
With no subject they are false (`1 = 0`), never true. Internal actors have no `user.subject`
(null), and existing internal rules keep their behavior.

```yaml
roles:
  member_agent: { external: true }
entities:
  Order:
    access:
      - roles: [member_agent]
        allow: [read]
        where: "member == user.subject"
        fields: [number, status, total]
```

## Enforcement for external actors

1. Deny by default: an entity with no `access` block is invisible to external actors
   (internal behaviour unchanged: still open to everyone signed in).
2. Field allowlist: only the rule's `fields` (plus `id`) are returned, on list, get, search,
   related lists, labels/display, documents, totals. Several granting rules → union of fields
   of the rules that match the record.
3. Rollups/totals/related counts computed over records the actor cannot read must not leak.
4. Writes: every ref value the write sets must point at a record the actor can read;
   otherwise `not_found` (same as an unreadable get). A link already on the record and left
   alone is not checked. An error never names an id the actor did not send. Writes also obey
   the allowlist.
5. Audit: every read (list/get/search/related) and write by an external actor is logged with
   channel name and subject string.

## MCP: `POST /mcp/external`

Same protocol as `/mcp`, trimmed tool list, further limited by the channel's allowed tools:
`describe_app` (external view: only entities/fields the role can see), `list_records`,
`get_record`, `search_records`, `create_record`, `update_record`. With `related: true`,
`get_record` returns the first page of each readable related section.

## Not in phase 1

Email sender verification (DKIM), OAuth consent for channels, the channel activity page.
