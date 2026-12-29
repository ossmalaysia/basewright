# Push app records to a calendar

Calendar push puts app records on an outside calendar. The app remains the
place to change or cancel an event. Changes on linked records are picked up
as well.

Microsoft 365 calendar push is available on the native SQLite server and on
[Cloudflare](#on-cloudflare). The contract can use `calendar_push` on other
servers too; nothing is pushed there.

The native server checks the records on its 30-second tick. Calendar writes
require `basewright serve --production`. Dev mode blocks calendar writes even
if that flag is present. Only one production server may push to a given calendar.

## Set up a destination

1. Find the name in your contract's [`calendar_push` section](spec.md#472-calendar-push).
   A name such as `training` is an alias for one editable calendar of one
   account. The status lists any names that still need a destination.
2. On the Basewright screen, open **Settings > Calendars** as an owner. Select
   **Add a Microsoft account** and follow the sign-in instructions. Use
   **Sign in again** for the same person. Add another account for a different
   person.
3. Select **Choose a calendar** for the contract name, select the account and
   one of its editable calendars, then select **Save calendar**. A new name
   starts off. Pointing it at a different calendar also switches it off.
   Events already created keep their original destination.
4. With admin and build scope, open **Preview** and review the times, changes
   and who would receive email. In production, an owner can use **Send this
   one** on a new event as a test. **Switch on** checks again and shows how
   many events would be created and how many people would be emailed.
   If someone changes the destination, open Preview again before confirming.
   **Switch off** takes effect before the worker's next provider request.

Calendar providers may send email on creation, change and cancellation.
Microsoft 365 sends it when an event has attendees. Test with a record
whose invitee is expecting the message.

Microsoft 365 writes timed events in the app's local time when `app.timezone`
maps to a Windows time zone without daylight saving. Reads, all-day writes,
and writes for unmapped offsets use UTC.

### Microsoft 365 sign-in

Sign in with a work or school account that owns an editable Outlook
calendar. Calendar sign-in requests the delegated scopes
`offline_access`, `openid`, `profile`, `User.Read`, and
`Calendars.ReadWrite`. Calendar and mail have separate sign-ins and scopes.
If your tenant restricts user consent, ask a Microsoft Entra administrator
to grant consent for the calendar permissions, then start sign-in again.

The native server uses Basewright's public-client registration by default.
For your own registration, enable **Allow public client flows** in
Microsoft Entra, configure the delegated permissions above, and set
`BASEWRIGHT_CALENDAR_CLIENT_ID` on the server to use a registration separate
from mail. Set `BASEWRIGHT_CALENDAR_TENANT`
to your tenant ID for a single-tenant registration. The default is
`organizations`. The account selected during device sign-in determines
which calendars are available.

## Review status and attention

Build scope can read account and calendar states, counts, and unset names.
An admin with build scope or higher can read event titles, invitees,
and previews. Each configured calendar gives a reason when it cannot run.

| State | Meaning |
| --- | --- |
| `creating` | The worker is checking for the tagged event or still has to confirm creation. |
| `synced` | The last desired values are on the tracked event. Hand edits can be overwritten the next time the app record changes. |
| `error` | The record has invalid values or the provider could not confirm the operation. Read the error and the retry time. |
| `attention` | An admin decision is needed because the event has extra guests or was deleted by hand. |
| `kept` | A person manages the event from now on. |
| `finished` | The tracked event ended. The worker leaves it alone even if its record is cancelled. |
| `removed` | The event was deleted or was already gone when the worker checked. |

- For an unset name, point it at an account's editable calendar. If the name
  is off, review a preview before switching it on. If production mode is off,
  ask the server operator to check the deployment.
- If a sign-in has been refused, the worker stops all calendars on that
  account and tells the admins once. Sign back in on the screen. Waiting
  changes resume automatically.
- For invalid values, correct the app record or the contract. Other records
  continue. Retryable provider failures wait 1, 5 and 30 minutes, then an
  hour between attempts. The worker also observes provider retry times.
- After an uncertain creation, give the worker time to check the tag.
  It adopts an exact tag match. Only the attendee in the saved create
  counts as app-managed. It tries creating again only after two confirmed
  empty lookups at least a minute apart, using the original transaction ID.
  If Microsoft returns multiple events with the same tag, inspect that
  calendar before trying again.
- Choose **Keep by hand** on the screen to leave an event where it is and stop
  managing it. Clearing a record's keep field later leaves a kept event
  under manual control.
- For extra guests, choose **Approve the change** after checking the proposed change
  and the guest list. An approved update replaces the app's attendee and
  leaves the other guests on the event. A changed guest list or proposed
  event requires another review. An attendee whose type is missing or
  unrecognized is treated as an extra guest for automatic changes.
- For a manual deletion, choose **Create it again** to make a new event if the
  record still calls for one.

Deleting a record removes its upcoming event after the same guest check.
Removing `calendar_push` from an entity leaves its events in place.
Renaming the contract's `calendar` leaves its old events in place and
makes new events under the new name after it is configured and enabled.
Moving a record to a future date after its tracked event ended creates no
new event. The preview explains that decision in `note`.
Removing a calendar name or account requires confirmation when it has
upcoming events. The confirmation gives the count and leaves those events
under manual control.

## On Cloudflare

Set it up on the same screen. Two settings of the Worker come first:

- `BASEWRIGHT_SECRETS_KEY`, the key that [protects sign-ins](deploy-cloudflare-worker.md#reading-mail).
  Without it (or `BASEWRIGHT_LINK_KEY`), signing in is refused.
- `BASEWRIGHT_PRODUCTION = "1"`, which says that this is the app in use. Until then no
  event is created, changed or deleted, so a copy stays silent. You can sign in,
  choose a calendar and open the preview before. With `BASEWRIGHT_SEND_REDIRECT`
  set, the calendars stay silent too, because an event may invite people.

`BASEWRIGHT_CALENDAR_CLIENT_ID` and `BASEWRIGHT_CALENDAR_TENANT` work as above.

A change to a record is pushed a few seconds later. All records are compared
again about every 5 minutes, which also finds what only time has changed. One
run makes at most 12 calls to the calendar and the next follows at once, so a
first push of many events takes some minutes.

## Moving an app

[A moved app](move-app.md) knows the events it made before, but not the
account. To go on with the same events:

1. Switch the calendar off in the old app, or stop that app. Two apps would
   both write to the calendar.
2. In the new app, sign in as the same person and choose the **same calendar**
   for the same name. The events then belong to the new sign-in. Any other
   calendar leaves them unmanaged.
3. Open **Preview**, then **Switch on**.

## REST and MCP

REST paths below are relative to `/api/v1/calendars`. APIs that need a
calendar provider return `409 unavailable` when the host has none.
The status endpoint returns `available: false` in that case.

| REST | MCP | Access |
| --- | --- | --- |
| `GET /` | `calendar_status` | Build scope |
| `GET /events?calendar=&state=&limit=&offset=` | `calendar_events` | Admin with build scope |
| `GET /{name}/preview` | `calendar_preview` | Admin with build scope |
| `GET /accounts/{id}/choices` | `calendar_choices` | Owner scope |
| `PUT /{name}` | `calendar_set` | Owner scope. Switching on requires the screen. |
| `DELETE /{name}` | `calendar_remove` | Owner scope. Use `confirm: true` to keep upcoming events. |
| `POST /accounts`, `POST /accounts/{id}/connect`, `GET /accounts/{id}/connect`, `DELETE /accounts/{id}` | | Owner on the screen |
| `POST /{name}/send` with `{entity, record, account, calendar_id, expected_event}` | | Owner on the screen in production |
| `POST /events/{id}/resolve` with `{action}` | | Admin on the screen |

A new name and `enabled: true` both require `account` and `calendar_id` in
the PUT body. To enable a name, submit both identifiers from Preview on a
production server. Other updates can supply only the fields they change. The server saves the
provider's calendar name when you choose it and returns it as `calendar_name`
in admin status. For settings saved before this field existed, choose the
calendar again to fill in the name. Preview returns `account` and
`calendar_id`. A send requires both and the item's event as `expected_event`.
Send creates new events and can resume unfinished creates. A different
destination returns `409 event_changed` with “The calendar changed. Open the
preview again.” Pass the current event ID from the event list when resolving a
decision. A stale ID requires opening the event again before deciding.
Screen-only actions require a signed-in browser session.

The database tracks events in `_calendar_events`. The private data
folder stores account and calendar settings in
`connectors/calendars.settings.json` and each account's sign-in in
`connectors/calendar-account-<id>.token.json`. On Cloudflare both are in the
app's database, the sign-ins encrypted. Both files use mode
`0600` on Unix. Keep the sign-in files private. Reading Outlook may renew
and save credentials, including during a preview. Pending device sign-ins
expire and are held in memory until completed.

Basewright backups contain the database, contract and uploads. The
`connectors/` folder stays on the original server, so a restore needs
its own calendar settings and sign-ins unless the operator also restores
that folder. A full data-directory copy can include the credentials and
enabled switches. Serve a test copy without `--production` to prevent
calendar writes.

Before restoring a database backup, switch calendars off. After restoring,
open **Preview** and check the calendar events and records you chose to keep
before switching on. The backup may predate later events or Keep decisions.
