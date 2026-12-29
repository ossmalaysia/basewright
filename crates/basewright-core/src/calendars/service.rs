//! Calendar settings and permissions, shared by REST and MCP. The host
//! registers one instance around requests, as it does for connectors.
use super::{contract, storage, worker, Account, Blocking, Calendar, Outcome, Provider, Remote, Resolution, Settings, SettingsStore};
use crate::{auth::{Actor, Scope, Via}, connectors::graph::block_on, dberr, params, remote_access::is_admin, ApiErr, App};
use serde_json::{json, Map, Value};
use std::{cell::RefCell, collections::{BTreeMap, BTreeSet}, sync::Arc};

/// Only the public part of a device sign-in. The host keeps the device code,
/// access and refresh tokens in its sign-in store.
pub enum SignIn {
    Pending { verification_uri: String, user_code: String, expires_at: i64 },
    Connected { user_id: String, address: String },
    Disconnected,
    DifferentUser,
    Refused,
    Expired,
}

/// What a request reaches. Every `Host` below is one.
pub trait Desk: Send + Sync {
    fn settings(&self) -> &SettingsStore;
    fn clock(&self) -> i64;
    /// Does what was asked (`perform`). The core has checked who asks. A host
    /// that cannot wait here notes it, refuses, and has the answer ready when
    /// it runs the request again.
    fn answer(&self, app: &App, ask: Ask) -> Result<Value, ApiErr>;
}

/// A request that may need the provider or the settings claim.
#[derive(Clone)]
pub struct Ask {
    action: Action,
    id: String,
    body: String,
    actor: Actor,
}

impl Ask {
    /// The same request, run again.
    pub fn is(&self, other: &Ask) -> bool {
        self.action == other.action && self.id == other.id && self.body == other.body
            && self.actor.name == other.actor.name && self.actor.key == other.actor.key
    }

    pub fn starts_sign_in(&self) -> bool {
        matches!(self.action, Action::Add | Action::Connect)
    }
}

/// A host that waits for its provider.
#[allow(async_fn_in_trait)] // every host runs it on one thread
pub trait Waiting {
    fn settings(&self) -> &SettingsStore;
    fn remote(&self) -> impl Remote + '_;
    /// As `Host::sign_in`.
    async fn sign_in(&self, account: &Account, start: bool) -> Outcome<SignIn>;
    async fn remove_sign_in(&self, account: &Account) -> Outcome<()>;
    fn clock(&self) -> i64 { crate::unix_millis() as i64 }
}

/// A host whose calls block.
pub trait Host: Send + Sync {
    fn settings(&self) -> &SettingsStore;
    fn provider(&self) -> &dyn Provider;
    /// The host must refuse a different user_id before replacing credentials
    /// for an existing account. `start` begins the flow, false polls it.
    fn sign_in(&self, account: &Account, start: bool) -> Outcome<SignIn>;
    fn remove_sign_in(&self, account: &Account) -> Outcome<()>;
    fn clock(&self) -> i64 { crate::unix_millis() as i64 }
}

impl<T: Host> Desk for T {
    fn settings(&self) -> &SettingsStore { Host::settings(self) }
    fn clock(&self) -> i64 { Host::clock(self) }
    fn answer(&self, app: &App, ask: Ask) -> Result<Value, ApiErr> { block_on(perform(app, &BlockingHost(self), &ask)) }
}

struct BlockingHost<'a>(&'a dyn Host);

impl Waiting for BlockingHost<'_> {
    fn settings(&self) -> &SettingsStore { self.0.settings() }
    fn remote(&self) -> impl Remote + '_ { Blocking(self.0.provider()) }
    async fn sign_in(&self, account: &Account, start: bool) -> Outcome<SignIn> { self.0.sign_in(account, start) }
    async fn remove_sign_in(&self, account: &Account) -> Outcome<()> { self.0.remove_sign_in(account) }
    fn clock(&self) -> i64 { self.0.clock() }
}

thread_local! {
    static HOST: RefCell<Option<Arc<dyn Desk>>> = const { RefCell::new(None) };
}

pub fn set_host(host: Option<Arc<dyn Desk>>) {
    HOST.with(|slot| *slot.borrow_mut() = host);
}

pub(super) fn unavailable() -> ApiErr {
    (409, "unavailable", "Calendar push is available on the native SQLite server and on Cloudflare".into(), None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action { Status, Events, Preview, Add, Connect, Poll, Choices, RemoveAccount, Set, Remove, Send, Resolve }

fn screen_only() -> ApiErr {
    (403, "screen_only", "Do this in Settings > Calendars on the Basewright screen".into(), None)
}

fn authorize(actor: &Actor, action: Action) -> Result<(), ApiErr> {
    use Action::*;
    let admin = is_admin(actor);
    let scope = actor.scope;
    let allowed = match action {
        Status => scope >= Scope::Build,
        Events | Preview => scope >= Scope::Build && admin,
        Resolve => admin,
        _ => scope >= Scope::Owner,
    };
    if !allowed {
        return Err((403, "forbidden", "Your calendar access does not allow this action".into(), None));
    }
    if matches!(action, Add | Connect | Poll | RemoveAccount | Send | Resolve) && (actor.via != Via::Screen || actor.key) {
        return Err(screen_only());
    }
    Ok(())
}

fn bad(words: &'static str) -> ApiErr { (400, "bad_request", words.into(), None) }
fn not_found(words: &'static str) -> ApiErr { (404, "not_found", words.into(), None) }

pub(crate) fn route(app: &App, actor: &Actor, method: &str, path: &[&str], query: &str, body: &str) -> Result<Value, ApiErr> {
    use Action::*;
    let (action, id) = match (method, path) {
        ("GET", []) => (Status, ""),
        ("GET", ["events"]) => (Events, ""),
        ("GET", [name, "preview"]) => (Preview, *name),
        ("POST", ["accounts"]) => (Add, ""),
        ("POST", ["accounts", id, "connect"]) => (Connect, *id),
        ("GET", ["accounts", id, "connect"]) => (Poll, *id),
        ("GET", ["accounts", id, "choices"]) => (Choices, *id),
        ("DELETE", ["accounts", id]) => (RemoveAccount, *id),
        ("PUT", [name]) => (Set, *name),
        ("DELETE", [name]) => (Remove, *name),
        ("POST", [name, "send"]) => (Send, *name),
        ("POST", ["events", id, "resolve"]) => (Resolve, *id),
        _ => return Err(not_found("No such calendar route")),
    };
    authorize(actor, action)?;
    let host = HOST.with(|slot| slot.borrow().clone()).filter(|_| storage::backend_ok(&app.db));
    let Some(host) = host else {
        return if action == Status { Ok(json!({"available": false, "production": false, "accounts": [], "calendars": [], "unset": unset(app, &Settings::default())})) } else { Err(unavailable()) };
    };
    match action {
        Status => status(app, actor, host.settings(), host.clock()),
        Events => {
            let q = crate::views::query_args(query)?;
            let limit = number(&q, "limit", 50)?.clamp(1, 500);
            let offset = number(&q, "offset", 0)?;
            storage::list(app, actor, q["calendar"].as_str(), q["state"].as_str(), limit, offset)
        }
        _ => host.answer(app, Ask { action, id: id.into(), body: body.into(), actor: actor.clone() }),
    }
}

/// Carries out what `route` allowed.
pub async fn perform<H: Waiting>(app: &App, host: &H, ask: &Ask) -> Result<Value, ApiErr> {
    use Action::*;
    let Ask { action, id, body, actor } = ask;
    let (action, id) = (*action, id.as_str());
    let store = host.settings();
    let clock = || host.clock();
    if action == Preview {
        return worker::preview_as(app, &host.remote(), store, clock, id, Some(actor)).await;
    }
    let body = crate::parse_body(if body.trim().is_empty() { "{}" } else { body })?;
    match action {
        Send => {
            let expected = body.get("expected_event").and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or_else(|| bad("Open the preview to get the event to send"))?;
            return worker::send_one_as(app, &host.remote(), store, clock, id, required(&body, "entity")?, required(&body, "record")?,
                required(&body, "account")?, required(&body, "calendar_id")?, expected, Some(actor)).await;
        }
        Resolve => {
            let decision = match required(&body, "action")? {
                "keep" => Resolution::Keep, "approve" => Resolution::Approve, "recreate" => Resolution::Recreate,
                _ => return Err(bad("Choose keep, approve or recreate")),
            };
            return worker::resolve_as(app, &host.remote(), store, clock, id, decision, Some(actor)).await;
        }
        _ => {}
    }
    let enabled = if action == Set { boolean(&body, "enabled")? } else { None };
    if enabled == Some(true) && (actor.via != Via::Screen || actor.key) { return Err(screen_only()); }
    if enabled == Some(true) && !store.production {
        return Err(provider_error("The server is not running in production mode"));
    }
    if app.db.in_transaction() {
        return Err((500, "calendar_transaction", "Calendar work must start outside a database transaction".into(), None));
    }
    if enabled == Some(false) && !body.contains_key("account") && !body.contains_key("calendar_id") {
        return store.edit(|settings| {
            let calendar = settings.calendars.get_mut(id).ok_or_else(|| not_found("Calendar name is not set up"))?;
            calendar.enabled = false;
            Ok(calendar_value(id, calendar))
        });
    }
    let _claim = store.claim_request()?;
    let mut settings = store.load()?;
    match action {
        Add | Connect | Poll => sign_in(host, &mut settings, action, id, &body).await,
        Choices => {
            let account = account(&settings, id)?.clone();
            choices(app, host, &mut settings, &account).await.map(|items| json!({"items":items.into_iter().map(|c| json!({"id":c.id,"name":c.name})).collect::<Vec<_>>()}))
        }
        Set => set(app, host, &mut settings, id, &body, enabled).await,
        Remove | RemoveAccount => remove(app, host, &mut settings, id, action == RemoveAccount, boolean(&body, "confirm")? == Some(true)).await,
        _ => unreachable!(),
    }
}

fn required<'a>(body: &'a Map<String, Value>, key: &str) -> Result<&'a str, ApiErr> {
    optional(body, key)?.ok_or_else(|| bad("A required calendar setting is missing"))
}

fn optional<'a>(body: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, ApiErr> {
    body.get(key).map(|v| v.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| bad("Calendar identifiers must be nonempty text"))).transpose()
}

fn boolean(body: &Map<String, Value>, key: &str) -> Result<Option<bool>, ApiErr> {
    body.get(key).map(|v| v.as_bool().ok_or_else(|| bad("Calendar switches and confirmations must be true or false"))).transpose()
}

fn number(q: &Value, key: &str, default: i64) -> Result<i64, ApiErr> {
    q.get(key).map(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()).filter(|n| *n >= 0)
        .ok_or_else(|| bad("Limit and offset must be nonnegative integers"))).unwrap_or(Ok(default))
}

fn account<'a>(settings: &'a Settings, id: &str) -> Result<&'a Account, ApiErr> {
    settings.accounts.get(id).ok_or_else(|| not_found("Calendar account not found"))
}

fn unset(app: &App, settings: &Settings) -> BTreeSet<String> {
    app.contract["entities"].as_object().into_iter().flat_map(|m| m.values())
        .filter_map(contract::name).filter(|n| !settings.calendars.contains_key(*n)).map(String::from).collect()
}

fn status(app: &App, actor: &Actor, store: &SettingsStore, now: i64) -> Result<Value, ApiErr> {
    let settings = store.load()?;
    let accounts: Vec<_> = settings.accounts.values().map(|a| {
        let mut out = json!({"id":a.id,"provider":a.provider,"signed_in":a.signed_in});
        if is_admin(actor) { out["address"] = json!(a.address.as_deref()); }
        out
    }).collect();
    let mut counts = BTreeMap::<String, BTreeMap<String, i64>>::new();
    let mut on_calendar = BTreeMap::<String, i64>::new();
    if crate::access::has_field_grants(&app.contract, actor) {
        let links = crate::access::Links::new(&app.db, &app.contract);
        let mut q = app.db.prepare("SELECT entity, record_id, calendar, state,
            CASE WHEN provider_event_id IS NOT NULL AND ends_at > ?1
                AND state IN ('synced','error','attention') AND COALESCE(attention_kind,'') <> 'deleted'
                THEN 1 ELSE 0 END FROM _calendar_events").map_err(dberr)?;
        for row in q.query_map(params![now], |r| Ok((
            r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?,
        ))).map_err(dberr)? {
            let (entity, id, name, state, present) = row.map_err(dberr)?;
            if super::event::visible(&links, actor, &entity, &id) {
                *counts.entry(name.clone()).or_default().entry(state).or_default() += 1;
                *on_calendar.entry(name).or_default() += present;
            }
        }
    } else {
        let mut q = app.db.prepare("SELECT calendar,state,COUNT(*),
            SUM(CASE WHEN provider_event_id IS NOT NULL AND ends_at > ?1
                AND state IN ('synced','error','attention') AND COALESCE(attention_kind,'') <> 'deleted'
                THEN 1 ELSE 0 END) FROM _calendar_events GROUP BY calendar,state").map_err(dberr)?;
        for row in q.query_map(params![now], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)?))).map_err(dberr)? {
            let (name, state, count, present) = row.map_err(dberr)?;
            *on_calendar.entry(name.clone()).or_default() += present;
            counts.entry(name).or_default().insert(state, count);
        }
    }
    let calendars: Vec<_> = settings.calendars.iter().map(|(name, c)| {
        let mut out = json!({"name":name,"account":c.account,"enabled":c.enabled,
            "reason":worker::blocked(store.production, c.enabled, settings.accounts.get(&c.account)),
            "counts":counts.remove(name).unwrap_or_default(), "on_calendar":on_calendar.get(name).copied().unwrap_or_default()});
        if is_admin(actor) {
            out["calendar_id"] = json!(c.calendar_id);
            out["calendar_name"] = json!(c.calendar_name);
        }
        out
    }).collect();
    Ok(json!({"available":true,"production":store.production,"accounts":accounts,"calendars":calendars,"unset":unset(app, &settings)}))
}

async fn sign_in(host: &impl Waiting, settings: &mut Settings, action: Action, id: &str, body: &Map<String, Value>) -> Result<Value, ApiErr> {
    let mut account = if action == Action::Add {
        Account { id: storage::random_id()?, provider: optional(body, "provider")?.unwrap_or("microsoft365").into(),
            user_id: None, address: None, signed_in: false, sign_in: None }
    } else { account(settings, id)?.clone() };
    let before = account.clone();
    let answer = match host.sign_in(&account, action != Action::Poll).await {
        Outcome::Done(SignIn::Pending { verification_uri, user_code, expires_at }) => {
            json!({"id":account.id,"state":"pending","verification_uri":verification_uri,"user_code":user_code,"expires_at":expires_at})
        }
        Outcome::Done(SignIn::Connected { user_id, address }) => {
            if account.user_id.as_ref().is_some_and(|expected| expected != &user_id) {
                return Err(different_user());
            }
            if !account.signed_in {
                account.sign_in = Some(storage::random_id()?);
            }
            account.user_id = Some(user_id);
            account.address = Some(address);
            account.signed_in = true;
            json!({"id":account.id,"state":"connected","address":account.address})
        }
        Outcome::Done(SignIn::Disconnected) => {
            account.signed_in = false;
            json!({"id":account.id,"state":"disconnected"})
        }
        Outcome::Done(SignIn::DifferentUser) => return Err(different_user()),
        Outcome::Done(SignIn::Refused) => json!({"id":account.id,"state":"refused"}),
        Outcome::Done(SignIn::Expired) => json!({"id":account.id,"state":"expired"}),
        _ => return Err(provider_error("The calendar sign-in could not be completed")),
    };
    if account != before || action == Action::Add {
        host.settings().edit(|current| {
            current.accounts.insert(account.id.clone(), account);
            Ok(())
        })?;
    }
    Ok(answer)
}

fn different_user() -> ApiErr {
    (409, "different_user", "You signed in as a different person. Sign in again as the original account, or add a Microsoft account for the other address.".into(), None)
}

fn provider_error(words: &'static str) -> ApiErr { (409, "provider_unavailable", words.into(), None) }

async fn choices(app: &App, host: &impl Waiting, settings: &mut Settings, account: &Account) -> Result<Vec<super::Choice>, ApiErr> {
    if !account.signed_in { return Err(provider_error("The calendar account needs to sign in")); }
    match host.remote().list_calendars(account).await {
        Outcome::Done(choices) => Ok(choices),
        Outcome::SignInRefused => {
            sign_in_refused(app, host.settings(), settings, account)?;
            Err(provider_error("The calendar account needs to sign in"))
        }
        _ => Err(provider_error("The provider could not list calendars")),
    }
}

async fn set(app: &App, host: &impl Waiting, settings: &mut Settings, name: &str, body: &Map<String, Value>, enabled: Option<bool>) -> Result<Value, ApiErr> {
    if !contract::valid_name(name) { return Err(bad("Use a lower-case calendar name starting with a letter, up to 40 characters")); }
    if enabled == Some(true) {
        let account = required(body, "account")?;
        let calendar_id = required(body, "calendar_id")?;
        return host.settings().edit(|current| {
            let calendar = current.calendars.get_mut(name).filter(|c| c.account == account && c.calendar_id == calendar_id)
                .ok_or_else(worker::destination_changed)?;
            calendar.enabled = true;
            Ok(calendar_value(name, calendar))
        });
    }
    let old = settings.calendars.get(name);
    let account_id = optional(body, "account")?.or_else(|| old.map(|c| c.account.as_str())).ok_or_else(|| bad("A new name needs an account"))?;
    let calendar_id = optional(body, "calendar_id")?.or_else(|| old.map(|c| c.calendar_id.as_str())).ok_or_else(|| bad("A new name needs a calendar_id"))?.to_owned();
    let account = account(settings, account_id)?.clone();
    let repointed = old.is_some_and(|c| c.account != account.id || c.calendar_id != calendar_id);
    let choosing = body.contains_key("calendar_id") && body.get("enabled").is_none() && account.signed_in;
    let calendar_name = if old.is_none() || repointed || choosing {
        let choice = choices(app, host, settings, &account).await?.into_iter().find(|c| c.id == calendar_id)
            .ok_or_else(|| bad("Choose a calendar the account owns and can edit"))?;
        Some(choice.name)
    } else {
        old.and_then(|c| c.calendar_name.clone())
    };
    let to = Calendar { account: account.id.clone(), calendar_id: calendar_id.clone(), calendar_name: None, enabled: false };
    let value = host.settings().edit(|current| {
        let enabled = !repointed && enabled.unwrap_or_else(|| current.calendars.get(name).is_some_and(|c| c.enabled));
        let calendar = Calendar { account: account.id, calendar_id, calendar_name, enabled };
        let value = calendar_value(name, &calendar);
        current.calendars.insert(name.into(), calendar);
        Ok(value)
    })?;
    storage::take_over(&app.db, settings, name, &to)?;
    Ok(value)
}

fn calendar_value(name: &str, calendar: &Calendar) -> Value {
    json!({"name":name,"account":calendar.account,"calendar_id":calendar.calendar_id,"calendar_name":calendar.calendar_name,"enabled":calendar.enabled})
}

async fn remove(app: &App, host: &impl Waiting, settings: &mut Settings, id: &str, remove_account: bool, confirm: bool) -> Result<Value, ApiErr> {
    let (account, names) = if remove_account {
        (Some(account(settings, id)?.clone()), settings.calendars.iter().filter(|(_, c)| c.account == id).map(|(n, _)| n.clone()).collect::<BTreeSet<_>>())
    } else {
        if !settings.calendars.contains_key(id) { return Err(not_found("Calendar name is not set up")); }
        (None, BTreeSet::from([id.into()]))
    };
    let now = host.clock();
    let events: Vec<_> = storage::active(&app.db, None)?.into_iter().filter(|r| names.contains(&r.calendar) || (remove_account && r.account == id))
        .filter(|r| r.ends_at.is_some_and(|end| end > now) && (r.provider_id.is_some() || r.uncertain)).collect();
    if !events.is_empty() && !confirm {
        let message = if events.len() == 1 { "1 upcoming event will stay on the calendar. You can manage it there.".into() }
            else { format!("{} upcoming events will stay on the calendar. You can manage them there.", events.len()) };
        return Err((409, "confirm_required", message, None));
    }
    if let Some(account) = account {
        if !matches!(host.remove_sign_in(&account).await, Outcome::Done(()) | Outcome::Gone) {
            return Err(provider_error("The calendar sign-in could not be removed"));
        }
    }
    app.db.transaction(|| {
        for r in &events {
            app.db.execute("UPDATE _calendar_events SET state='kept',error=NULL,attention_kind=NULL,attention=NULL,next_try=NULL,uncertain=0,updated_at=?1 WHERE id=?2", params![now, r.id]).map_err(dberr)?;
        }
        Ok::<_, ApiErr>(())
    }).map_err(dberr)??;
    host.settings().edit(|current| {
        if remove_account { current.accounts.remove(id); }
        current.calendars.retain(|name, _| !names.contains(name));
        Ok(())
    })?;
    Ok(json!({"removed":true,"kept":events.len()}))
}

/// Persist refusal before the next calendar can use this account. A stable
/// notification ID makes retrying a partially saved transition idempotent.
pub(super) fn sign_in_refused(app: &App, store: &SettingsStore, settings: &mut Settings, account: &Account) -> Result<(), ApiErr> {
    if let Some(saved) = settings.accounts.get_mut(&account.id).filter(|a| a.signed_in) {
        crate::push::notify_admins_checked(&app.db, &format!("calendar-sign-in-{}-{}", account.id, account.sign_in.as_deref().unwrap_or("first")),
            "Calendar sign-in stopped", "A provider refused a calendar sign-in. Open Settings > Calendars to sign in again.", "#/Calendars")?;
        saved.signed_in = false;
        store.edit(|current| {
            current.accounts.insert(account.id.clone(), saved.clone());
            Ok(())
        })?;
    }
    Ok(())
}
