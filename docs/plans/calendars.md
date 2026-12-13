# Calendars: push records to an outside calendar

Agreed with the owner on 2026-12-11. The app is the master. A record that should be on a calendar
becomes one event there, and later changes and cancellations follow. Nothing is read back as data.
The first provider is Microsoft 365 (Outlook). Another provider is another account kind on the same
screen; the contract does not change.

Why core: automations can only change records in the app. They cannot call an outside service.

## Words

- **Account**: one sign-in with a provider. An app may have several.
- **Calendar**: a short name (`training`) that an owner points at one calendar of one account. The
  contract uses only the name.
- **Event**: one record on one calendar, tracked in `_calendar_events`.

## Contract

```yaml
TrainingSession:
  calendar_push:
    calendar: training
    where: "status == 'ACTIVE' && kind == 'TRAINING' && booking.status in ['HELD', 'CONFIRMED']"
    keep_by_hand: kept_by_hand        # optional: a bool field; true = stop managing, leave the event
    event:
      title: "booking.title"
      date: "day"
      start_time: "coalesce(starts, '09:00')"
      end_time: "coalesce(ends, '17:00')"
      location: "booking.venue"
      show_as: "if(booking.status == 'CONFIRMED', 'busy', 'tentative')"
      attendee: "if(booking.status == 'CONFIRMED', trainer.email, null)"
```

- One `calendar_push` per entity. `calendar` is a lower-case name (`^[a-z][a-z0-9_]{0,39}$`).
- Every value under `event`, and `where`, is an expression over the record, with the same functions and
  link depth as a computed field. Validation checks syntax, names and result types where the engine
  can already tell them, as it does for other expressions.
- `title` is required. Time is given in one of two ways, never both:
  - `date`, with `start_time` and `end_time` as `HH:MM` in `app.timezone`. Both times left out of the
    contract means an all-day event. One without the other is refused.
  - `start` (a datetime), with an optional `end` (a datetime). Without `end` the event is 30 minutes.
- `show_as` is `free`, `tentative` or `busy` (default `busy`). `location` and `attendee` are optional.
  Blank or whitespace-only values for either field count as absent. `attendee` is one email address or
  null. A record with a missing invitee address creates an event without an attendee.
- `keep_by_hand` names a stored bool field of the entity.
- A bad value at run time (a time that is not `HH:MM`, an end not after the start, an invalid address,
  an unknown `show_as`, an empty title) puts that record in `error` with plain words. It never sends
  a guess, and it does not stop other records.
- An entity with `calendar_push` may not have `source:`.
- Validation cannot know the names on a server. A name not set up is not a contract error.

## Rules the worker keeps

The worker runs in the existing 30 second tick, on the native server with SQLite only. It compares, it
does not react to triggers, so a change on a linked record is caught too.

For each entity with `calendar_push` it looks at records whose event would end in the future, and at
every event it tracks that has not finished.

1. **Off by default.** A calendar sends only when it is set up, switched on, its account is signed in,
   and the server runs with `--production`. Otherwise nothing is written outside and no event row
   changes. The status gives one plain reason per calendar. A name that is not set up gives one line,
   not an error for each record.
2. **Past events are never touched**: when the tracked event's end has passed it becomes `finished`,
   whatever its record says now. This is checked before any change or removal. A record whose event
   would already have ended is never created. Moving the record to a future date after its tracked
   event ended creates no replacement event. The preview explains this in its `note` field.
3. **Kept by hand**: `keep_by_hand` true, or a person choosing Keep, sets `kept`. The portal makes no
   call for it again. A record with the mark and no event is skipped. Clearing the mark does not take
   an event back.
4. **Create**: save the row first (`creating`, with a random `transaction_id`), then look for the
   event by tag, and create only when the provider says there is none. This covers a lost reply and a
   restored backup. A found event is adopted and then compared like any other.
   When a create gives no certain answer, the row stays `creating` and the next tick looks it up
   again; it may create again only after two lookups at least one minute apart both found nothing,
   with the same `transaction_id`. When the provider cannot answer a lookup, nothing is created.
5. **Change or remove**: read the event first.
   - Gone at the provider: on a removal, the row is `removed`. On a change, `attention` (`deleted`).
     Never create it again without a person.
   - Guests: the only expected ones are the attendee last sent and the account itself. Any other
     address means `attention` (`guests`), with the event untouched. This holds for a lapsed hold too.
   - Otherwise update or delete. An update sends every managed field, so a hand-moved event comes
     back to the portal's values when the record next changes.
6. **Attendee equal to the account's own address** is dropped: the event is on that calendar already.
7. **Change of attendee** is one update with the new list. On an approved change of an event with
   extra guests, the extra guests stay on the list; only the portal's own attendee is replaced.
8. **Daily look**: an event not read for 24 hours is read once. Deleted at the provider means
   `attention` (`deleted`). Nothing is written by this look.
9. The event keeps the account and calendar it was made on. Pointing a name at another calendar
   affects new events only. Renaming `calendar` in the contract leaves old events in place and
   makes new ones under the new name once that name is set up and enabled.
10. At most 20 writes to a provider per tick. Failures are tried again after 1, 5 and 30 minutes, then
    every 60 minutes, and at once when the desired event changes. A 429 respects Retry-After.
11. A refused sign-in stops that account's calendars at once and tells the admins once. After the next
    sign-in the worker catches up by itself.
12. A record that no longer exists, or whose entity lost its `calendar_push`, is treated as: deleted
    record = remove; contract section gone = leave the event, row `kept`.
13. Reads and writes to the provider never happen while a database write lock is held.

`attention` is shown until a person decides, and tells the admins once. The decisions:

- `keep`: stop managing it; sends nothing.
- `approve` (for `guests`): do this change or removal once. It is bound to the desired state and the
  guest list the person saw; when either differs at the time, ask again.
- `recreate` (for `deleted`): create it again.

## Storage

- `_calendar_events` in the database: id, entity, record, calendar, account id, provider calendar id,
  provider event id, tag, transaction_id, state (`creating`, `synced`, `error`, `attention`, `kept`,
  `finished`, `removed`), what was last sent (JSON), attendee last sent, ends_at, error words,
  attention kind and details, attempts, next try, last read, created and updated times. One live row
  per entity, record and calendar.
- The tag is `<entity>/<record id>/<calendar>`, saved on the event as a hidden property.
- `connectors/calendars.settings.json` in the private data folder (0600, written atomically): accounts
  and named calendars. The extra filename component avoids colliding with a mail connector's
  `<Entity>.json`. Sign-ins use the same device-code flow as mail and live beside the settings in
  `calendar-account-<id>.token.json`, one file per account. Tokens are never returned or logged.
- An account remembers the provider's user id. Signing in again with another user is refused: it must be
  added as a new account.

## Who can do what

| Action | Who | Over an AI client (MCP) or API key |
| --- | --- | --- |
| See accounts, calendars, states, counts | build scope, as connector status today | yes |
| See events and the preview (titles, invitee addresses) | admin (`is_admin`) with build scope or higher | yes |
| Add an account, sign in, remove an account | owner scope | no, screen only |
| Name a calendar, point it elsewhere, switch it off, remove it | owner scope | yes |
| Switch a calendar on, send one event as a test | owner scope | no, screen only |
| Keep an event by hand | admin | no, screen only |
| Approve a change with extra guests, recreate a deleted event | admin | no, screen only |

Screen only means `actor.via == Via::Screen`, and not a key. The reason: these can send email.
Pointing a name at another calendar switches it off when it was on, so a person turns it on again.

Removing a name or an account that has upcoming events is refused with their number unless
`confirm: true`; then those events become `kept`.

## REST

- `GET /api/v1/calendars`: `{available, production, accounts, calendars, unset}`; `unset` lists names the
  contract uses that are not set up.
- `POST /api/v1/calendars/accounts` starts a sign-in for a new account;
  `POST|GET /api/v1/calendars/accounts/{id}/connect` signs in again / gives the state;
  `GET /api/v1/calendars/accounts/{id}/choices` lists the calendars the account owns and can edit;
  `DELETE /api/v1/calendars/accounts/{id}`.
- `PUT /api/v1/calendars/{name}` `{account, calendar_id, enabled}` (each optional after the first time);
  `DELETE /api/v1/calendars/{name}`.
- `GET /api/v1/calendars/{name}/preview`: for each record what would happen (`create`, `update`, `remove`,
  `none`, `attention`, `error`), the event's values, and who would be emailed. It works while the calendar
  is off and makes only provider reads. A read that rotates credentials still saves the renewed token.
- `POST /api/v1/calendars/{name}/send` `{entity, record}`: does one record now, while the calendar is off.
- `GET /api/v1/calendars/events?calendar=&state=&limit=&offset=`.
- `POST /api/v1/calendars/events/{id}/resolve` `{action}`.

MCP: `calendar_status`, `calendar_events`, `calendar_preview`, `calendar_choices`, `calendar_set`,
`calendar_remove`. Refusals on the screen-only actions say where to do it.

## Microsoft 365

- Scopes for a calendar account: `offline_access openid profile User.Read Calendars.ReadWrite`. No mail
  permission is asked for, and mail sign-ins do not gain a calendar permission.
- Paths under `/me`. Choices from `/me/calendars` with `canEdit` true and the owner being the account.
- The tag is a single-value extended property and is found with `$filter` on the calendar's own events.
  Multiple matches require someone to check the calendar before continuing.
- Times are sent in UTC with `timeZone: "UTC"`. All-day events use midnight to midnight.
- `transactionId` on create. `Prefer: IdType="ImmutableId"` on every call.
- The body is set on create only ("Managed in <app title>. Change it there, not here.") and never
  patched, because patching the body of an online meeting can remove its link.
- Microsoft emails the attendees on create, change and delete, and gives no way to turn that off.
  Deleting without attendees emails nobody.

## Left out

Reading events back, guests other than one attendee, online meeting links, taking over events made by
hand, free/busy of other people, other providers.
