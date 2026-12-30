use super::{
    contract, event::{desired, Desired, DAY, MINUTE},
    storage::{self, random_id, Attention, Tracked},
    Account, Blocking, Calendar, Destination, Event, Guest, Outcome, Provider, Remote, RemoteEvent, Settings, SettingsStore,
};
use crate::{access, auth::Actor, connectors::graph::block_on, db::OptionalExtension, dberr, params, ApiErr, App, Connection};
use serde_json::{json, Value};
use std::{borrow::Cow, cell::Cell, collections::{BTreeSet, HashMap}, time::Duration};

const WRITE_LIMIT: usize = 20;
const CALL_LIMIT: usize = 2 * WRITE_LIMIT;
const ROW_LIMIT: usize = 200;
const TICK_TIME: Duration = Duration::from_secs(25);
/// "Not again by itself": the last time JavaScript can hold, so every host stores it exactly.
pub(super) const NEVER: i64 = 8_640_000_000_000_000;

/// Time that has passed. A Worker has no steady clock.
fn elapsed() -> Duration {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }
    #[cfg(target_arch = "wasm32")]
    { Duration::from_millis(crate::unix_millis()) }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Resolution { Keep, Approve, Recreate }

pub(super) fn blocked(production: bool, enabled: bool, account: Option<&Account>) -> Option<&'static str> {
    if !production { Some("The server is not running in production mode") }
    else if !enabled { Some("The calendar is switched off") }
    else if !account.is_some_and(|a| a.signed_in) { Some("The account needs to sign in") }
    else { None }
}

/// Run this on the native SQLite job runner. The settings claim serializes
/// calendar decisions across the runner and requests, including across DB
/// connections. Provider operations run after their intent is committed.
pub fn tick(app: &App, provider: &dyn Provider, store: &SettingsStore, clock: impl Fn() -> i64) -> Result<(), ApiErr> {
    block_on(run_due(app, &Blocking(provider), store, clock, CALL_LIMIT)).map(|_| ())
}

/// The same for a host that waits: at most `calls` provider operations. True
/// when records are left to look at, so the host runs it again soon.
pub async fn run_due(app: &App, provider: &impl Remote, store: &SettingsStore, clock: impl Fn() -> i64, calls: usize) -> Result<bool, ApiErr> {
    let deadline = elapsed() + TICK_TIME;
    if !store.production || !storage::backend_ok(&app.db) || crate::pause::on(&app.db) { return Ok(false) }
    outside_transaction(app)?;
    let Some(_claim) = store.claim()? else { return Ok(true) };
    let mut run = Run::new(app, provider, store, &clock)?;
    run.call_limit = calls;
    run.deadline = Some(deadline);
    if !run.settings.calendars.values().any(|c| c.enabled) { return Ok(false) }
    // Never locked while the provider is awaited: the claim keeps runs apart.
    let set_cursor = |at| *store.cursor.lock().unwrap_or_else(|e| e.into_inner()) = at;
    let cursor = store.cursor.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let after = cursor.as_ref().map_or(("", "", ""), |(e, r, c)| (e.as_str(), r.as_str(), c.as_str()));
    let mut work: Vec<_> = storage::active_after(&app.db, after, ROW_LIMIT as i64)?.into_iter()
        .map(|row| ((row.entity.clone(), row.record.clone(), row.calendar.clone()), Some(row))).collect();
    let mut entities: Vec<_> = run.contract["entities"].as_object().into_iter().flatten().collect();
    entities.sort_unstable_by_key(|(entity, _)| *entity);
    let mut remaining = ROW_LIMIT;
    for (entity, edef) in entities {
        if remaining == 0 { break }
        if entity.as_str() < after.0 { continue }
        let Some(name) = contract::name(edef) else { continue };
        let Some(to) = run.settings.calendars.get(name) else { continue };
        if run.ready(name, &to.account, false).is_err() { continue }
        let ids = app.db.prepare(&format!("SELECT r.id FROM \"{entity}\" r WHERE (?1,r.id,?2) > (?3,?4,?5) AND NOT EXISTS
            (SELECT 1 FROM _calendar_events c WHERE c.entity=?1 AND c.calendar=?2 AND c.record_id=r.id AND c.state<>'removed')
            ORDER BY r.id LIMIT ?6"))
            .map_err(dberr)?.query_map(params![entity, name, after.0, after.1, after.2, remaining as i64], |r| r.get::<_, String>(0)).map_err(dberr)?;
        remaining -= ids.len();
        for id in ids { work.push(((entity.clone(), id.map_err(dberr)?, name.into()), None)); }
    }
    work.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let more = work.len() >= ROW_LIMIT;
    for ((entity, id, name), row) in work.into_iter().take(ROW_LIMIT) {
        if crate::pause::on(&app.db) { return Ok(false) }
        if !run.has_time() || run.calls + 2 > run.call_limit || run.requests.get() >= 2 * run.call_limit { return Ok(true) }
        set_cursor(Some((entity.clone(), id.clone(), name.clone())));
        if let Some(mut row) = row {
            let account = run.destination(&row).map_or(row.account.as_str(), |to| &to.account);
            if run.current_destination(&name, account) {
                let rec = load(&app.db, &run.contract, &entity, &id)?;
                run.compare(&mut row, rec, None).await?;
            }
        } else if let Some(to) = run.settings.calendars.get(&name).cloned().filter(|to| run.current_destination(&name, &to.account)) {
            if let Some(rec) = load(&app.db, &run.contract, &entity, &id)? {
                run.new_record(&entity, &id, &name, &to, rec).await?;
            }
        }
    }
    if !more { set_cursor(None); }
    Ok(more)
}

fn outside_transaction(app: &App) -> Result<(), ApiErr> {
    if app.db.in_transaction() {
        return Err((500, "calendar_transaction", "Calendar work must start outside a database transaction".into(), None));
    }
    Ok(())
}

fn not_ready(message: &str) -> ApiErr { (409, "not_ready", message.into(), None) }
fn missing_event() -> ApiErr { (404, "not_found", "Calendar event not found".into(), None) }
fn missing_name() -> ApiErr { (404, "not_found", "Calendar name is not set up".into(), None) }
fn stale() -> ApiErr { (409, "event_changed", "The desired event or guest list changed. Open the calendar event again before deciding.".into(), None) }
pub(super) fn destination_changed() -> ApiErr { (409, "event_changed", "The calendar changed. Open the preview again.".into(), None) }
fn parse_live(yaml: &str) -> Result<Value, ApiErr> {
    crate::changes::parse_and_check(yaml).map_err(|_| (500, "calendar_contract", "The live contract could not be loaded".into(), None))
}

/// Perform the comparison for one record, allowing a switched-off name in
/// production. The same claim and recovery rules apply.
#[allow(clippy::too_many_arguments)]
pub fn send_one(app: &App, provider: &dyn Provider, store: &SettingsStore, clock: impl Fn() -> i64,
    name: &str, entity: &str, record: &str, account: &str, calendar_id: &str, expected: Event) -> Result<Value, ApiErr> {
    block_on(send_one_as(app, &Blocking(provider), store, clock, name, entity, record, account, calendar_id, expected, None))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_one_as(app: &App, provider: &impl Remote, store: &SettingsStore, clock: impl Fn() -> i64,
    name: &str, entity: &str, record: &str, account: &str, calendar_id: &str, expected: Event, actor: Option<&Actor>) -> Result<Value, ApiErr> {
    outside_transaction(app)?;
    let _claim = store.claim_request()?;
    let mut run = Run::new(app, provider, store, &clock)?;
    if actor.is_some_and(|actor| !super::event::visible(&access::Links::new(&app.db, &run.contract), actor, entity, record)) {
        return Err(missing_event());
    }
    let to = run.settings.calendars.get(name).filter(|c| c.account == account && c.calendar_id == calendar_id)
        .cloned().ok_or_else(destination_changed)?;
    let row = storage::live(&app.db, entity, record, name)?;
    run.ready(name, account, true)?;
    let rec = load(&app.db, &run.contract, entity, record)?;
    if rec.is_none() || contract::name(&run.contract["entities"][entity]) != Some(name) ||
        row.as_ref().is_some_and(|r| r.state != "creating" || r.provider_id.is_some() || r.ends_at.is_some_and(|end| end <= clock())) ||
        (row.is_none() && storage::was_removed(&app.db, entity, record, name)?) {
        return Err(stale());
    }
    if row.as_ref().is_some_and(|r| r.uncertain && (r.account != account || r.calendar_id != calendar_id)) {
        return Err(destination_changed());
    }
    run.expected_create = Some(expected);
    if let Some(mut row) = row {
        run.compare(&mut row, rec, None).await?;
        return Ok(row.public());
    }
    Ok(run.new_record(entity, record, name, &to, rec.unwrap()).await?.map_or(json!({"action":"none"}), |r| r.public()))
}

pub fn resolve(app: &App, provider: &dyn Provider, store: &SettingsStore, clock: impl Fn() -> i64, id: &str, decision: Resolution) -> Result<Value, ApiErr> {
    block_on(resolve_as(app, &Blocking(provider), store, clock, id, decision, None))
}

pub(super) async fn resolve_as(app: &App, provider: &impl Remote, store: &SettingsStore, clock: impl Fn() -> i64,
    id: &str, decision: Resolution, actor: Option<&Actor>) -> Result<Value, ApiErr> {
    outside_transaction(app)?;
    let _claim = store.claim_request()?;
    let mut run = Run::new(app, provider, store, &clock)?;
    let (id, revision) = id.split_once('.').map_or((id, None), |(id, revision)| (id, Some(revision)));
    let mut row = storage::by_id(&app.db, id)?.ok_or_else(missing_event)?;
    if actor.is_some_and(|actor| !super::event::visible(&access::Links::new(&app.db, &run.contract), actor, &row.entity, &row.record)) {
        return Err(missing_event());
    }
    if revision.is_some_and(|revision| row.state != "attention" || row.attention.as_ref().is_none_or(|a| a.revision != revision)) {
        return Err(stale());
    }
    let now = clock();
    if row.done() { return Ok(row.public()) }
    if decision != Resolution::Keep {
        run.ready(&row.calendar, &row.account, false)?;
    }
    if row.ends_at.is_some_and(|end| end <= now) {
        finish(&mut row, "finished");
        row.save(&app.db, now)?;
        return Ok(row.public());
    }
    if decision == Resolution::Keep {
        finish(&mut row, "kept");
        row.save(&app.db, now)?;
        return Ok(row.public());
    }
    if revision.is_none() { return Err(stale()) }
    let rec = load(&app.db, &run.contract, &row.entity, &row.record)?;
    run.compare(&mut row, rec, Some(decision)).await?;
    Ok(row.public())
}

fn load(db: &Connection, contract: &Value, entity: &str, id: &str) -> Result<Option<Value>, ApiErr> {
    if contract["entities"].get(entity).is_none() { return Ok(None) }
    db.query_row(&format!("SELECT id,version,created_at,updated_at,data FROM \"{entity}\" WHERE id=?1"), params![id], record_values)
        .optional().map_err(dberr).map(|r| r.map(|(_, rec)| rec))
}

fn record_values(r: &crate::db::Row) -> Result<(String, Value), crate::db::DbErr> {
    let id: String = r.get(0)?;
    let rec = crate::record(&id, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?);
    Ok((id, rec))
}

fn records(app: &App, entity: &str) -> Result<Vec<(String, Value)>, ApiErr> {
    app.db.prepare(&format!("SELECT id,version,created_at,updated_at,data FROM \"{entity}\" ORDER BY id"))
        .map_err(dberr)?.query_map([], record_values).map_err(dberr)?.map(|r| r.map_err(dberr)).collect()
}

struct Run<'a, R> {
    app: &'a App,
    provider: &'a R,
    store: &'a SettingsStore,
    settings: Settings,
    yaml: Option<String>,
    contract: Cow<'a, Value>,
    offset_min: i32,
    clock: &'a dyn Fn() -> i64,
    writes: HashMap<String, usize>,
    expected_create: Option<Event>,
    deadline: Option<Duration>,
    calls: usize,
    call_limit: usize,
    requests: Cell<usize>,
}

impl<'a, R: Remote> Run<'a, R> {
    fn new(app: &'a App, provider: &'a R, store: &'a SettingsStore, clock: &'a dyn Fn() -> i64) -> Result<Self, ApiErr> {
        let yaml = crate::changes::read_current_yaml(&app.db).map_err(dberr)?;
        let contract = yaml.as_deref().map(parse_live).transpose()?.map_or(Cow::Borrowed(&app.contract), Cow::Owned);
        let offset_min = crate::timezone_offset(&contract).unwrap_or_default();
        Ok(Self { app, provider, store, settings: store.load()?, yaml, contract, offset_min, clock, writes: HashMap::new(),
            expected_create: None, deadline: None, calls: 0, call_limit: CALL_LIMIT, requests: Cell::new(0) })
    }

    fn has_time(&self) -> bool { self.deadline.is_none_or(|end| elapsed() < end) }

    fn current_destination(&self, name: &str, account: &str) -> bool {
        self.ready(name, account, self.expected_create.is_some()).is_ok() && self.store.load().is_ok_and(|settings| {
            settings.calendars.get(name) == self.settings.calendars.get(name) &&
                settings.accounts.get(account) == self.settings.accounts.get(account)
        })
    }

    fn call_slot(&mut self, row: &Tracked) -> bool {
        if !self.has_time() || self.calls >= self.call_limit || !self.current_destination(&row.calendar, &row.account) { return false }
        self.calls += 1;
        true
    }

    fn request_ready(&self, row: &Tracked, ends: &[i64]) -> bool {
        self.has_time() && (self.deadline.is_none() || self.requests.get() < 2 * self.call_limit) &&
            self.current_destination(&row.calendar, &row.account) && {
                let now = (self.clock)();
                ends.iter().all(|&end| end > now)
            }
    }

    fn allow_request(&self, row: &Tracked, ends: &[i64]) -> bool {
        if !self.request_ready(row, ends) { return false }
        self.requests.set(self.requests.get() + 1);
        true
    }

    fn after_read(&self, row: &Tracked, want: &Desired, account: &Account) -> Result<bool, ApiErr> {
        if !self.current_destination(&row.calendar, &row.account) { return Ok(false) }
        let db = &self.app.db;
        db.read_snapshot(|| {
            let yaml = crate::changes::read_current_yaml(db).map_err(dberr)?;
            let contract = if yaml == self.yaml { Cow::Borrowed(self.contract.as_ref()) }
                else { yaml.as_deref().map(parse_live).transpose()?.map_or(Cow::Borrowed(&self.app.contract), Cow::Owned) };
            let rec = load(db, &contract, &row.entity, &row.record)?;
            Ok(desired(db, &contract, &row.entity, &row.calendar, rec, account.address.as_deref(), (self.clock)()) == *want &&
                contract["app"]["title"] == self.contract["app"]["title"] &&
                (!matches!(want, Desired::Event(event) if !event.all_day) ||
                    crate::timezone_offset(&contract).unwrap_or_default() == self.offset_min))
        }).map_err(dberr)?
    }

    fn ready(&self, name: &str, account: &str, allow_off: bool) -> Result<(), ApiErr> {
        let cal = self.settings.calendars.get(name).ok_or_else(missing_name)?;
        blocked(self.store.production, allow_off || cal.enabled, self.settings.accounts.get(account)).map_or(Ok(()), |why| Err(not_ready(why)))
    }

    fn destination(&self, row: &Tracked) -> Option<&Calendar> {
        // Once a write could have created an event, even without an answer,
        // its original destination remains authoritative.
        (row.provider_id.is_none() && !row.uncertain).then(|| self.settings.calendars.get(&row.calendar)).flatten()
    }

    async fn new_record(&mut self, entity: &str, id: &str, name: &str, to: &Calendar, rec: Value) -> Result<Option<Tracked>, ApiErr> {
        let now = (self.clock)();
        let account = self.settings.accounts[&to.account].clone();
        let want = desired(&self.app.db, &self.contract, entity, name, Some(rec), account.address.as_deref(), now);
        if self.expected_create.is_none() && matches!(want, Desired::Keep | Desired::Remove | Desired::Ended) { return Ok(None) }
        let mut row = Tracked::new(entity, id, name, to, now)?;
        self.process(&mut row, want, &account, None).await?;
        Ok(Some(row))
    }

    async fn compare(&mut self, row: &mut Tracked, rec: Option<Value>, decision: Option<Resolution>) -> Result<(), ApiErr> {
        let now = (self.clock)();
        if row.done() { return Ok(()) }
        if row.ends_at.is_some_and(|end| end <= now) {
            finish(row, "finished");
            return row.save(&self.app.db, now);
        }
        if let Some(to) = self.destination(row).filter(|to| to.account != row.account || to.calendar_id != row.calendar_id) {
            row.account.clone_from(&to.account);
            row.calendar_id.clone_from(&to.calendar_id);
            row.transaction_id = random_id()?;
            row.desired = None;
            row.retry_after = None;
        }
        let account = self.settings.accounts[&row.account].clone();
        let want = desired(&self.app.db, &self.contract, &row.entity, &row.calendar, rec, account.address.as_deref(), now);
        self.process(row, want, &account, decision).await
    }

    async fn process(&mut self, row: &mut Tracked, want: Desired, account: &Account, decision: Option<Resolution>) -> Result<(), ApiErr> {
        let now = (self.clock)();
        if self.expected_create.as_ref().is_some_and(|event| !matches!(&want, Desired::Event(wanted) if wanted == event)) {
            return Err(stale());
        }
        if want == Desired::Ended { return if decision.is_some() { Err(stale()) } else { Ok(()) } }
        if decision == Some(Resolution::Recreate) {
            if row.attention_kind.as_deref() != Some("deleted") {
                return Err(not_ready("Only a deleted event can be recreated"));
            }
            if !row.attention.as_ref().is_some_and(|a| a.desired == want) {
                self.attention(row, "deleted", want, vec![])?;
                return Err(stale());
            }
            if !matches!(want, Desired::Event(_)) {
                return Err(not_ready("Only an event that is still due can be recreated"));
            }
            row.provider_id = None;
            row.last_sent = None;
            row.attendee = None;
            row.ends_at = None;
            row.transaction_id = random_id()?;
            finish(row, "creating");
            row.desired = None;
        }
        if want == Desired::Keep {
            finish(row, "kept");
            return row.save(&self.app.db, now);
        }
        if decision == Some(Resolution::Approve) && row.attention_kind.as_deref() != Some("guests") {
            return Err(not_ready("Only attention for extra guests can be approved"));
        }
        if let Desired::Invalid(message) = &want {
            if decision.is_some() { return Err(stale()) }
            if row.state != "attention" && row.desired.as_ref() != Some(&want) {
                row.state = "error".into();
                row.error = Some(message.clone());
                row.desired = Some(want);
                row.save(&self.app.db, now)?;
            }
            return Ok(());
        }
        if row.state == "attention" && decision.is_none() { return Ok(()) }
        if row.desired.as_ref() != Some(&want) && decision.is_none() {
            row.attempts = 0;
            row.next_try = None;
        }
        if row.retry_after.is_some_and(|next| next > now) {
            return if decision.is_some() { Err(not_ready("The provider asked Basewright to wait before trying again")) } else { Ok(()) };
        }
        if decision.is_none() && row.next_try.is_some_and(|next| next > now) { return Ok(()) }
        if decision.is_none() { row.desired = Some(want.clone()); }
        if row.provider_id.is_none() {
            return self.create(row, want, account, decision == Some(Resolution::Recreate)).await;
        }
        self.compare_remote(row, want, account, decision.is_some()).await
    }

    async fn create(&mut self, row: &mut Tracked, want: Desired, account: &Account, recreate: bool) -> Result<(), ApiErr> {
        let now = (self.clock)();
        if want == Desired::Remove && !row.uncertain {
            finish(row, "removed");
            return row.save(&self.app.db, now);
        }
        let calendar = row.calendar_id.clone();
        if !self.call_slot(row) { return Ok(()) }
        row.state = "creating".into();
        // Keep a recreate decision intact until its lookup is revalidated.
        if !recreate { row.save(&self.app.db, now)?; }
        let answer = {
            let allow = || self.allow_request(row, &[]);
            self.provider.find_by_tag(Destination { account, calendar_id: &calendar, allow_request: Some(&allow) }, &row.tag).await
        };
        if !self.after_read(row, &want, account)? {
            return if recreate || self.expected_create.is_some() { Err(stale()) } else { Ok(()) };
        }
        match answer {
            Outcome::Done(Some(_)) if self.expected_create.is_some() && !row.uncertain => return Err(stale()),
            Outcome::Done(Some(remote)) => {
                let at = (self.clock)();
                row.last_read = Some(at);
                row.ends_at = Some(remote.event.end);
                let adopted = adopted_values(&remote, row.last_sent.as_ref());
                row.attendee.clone_from(&adopted.attendee);
                row.last_sent = Some(adopted);
                row.provider_id = Some(remote.id.clone());
                row.uncertain = false;
                row.empty_lookup_at = None;
                row.attempts = 0;
                row.next_try = None;
                if self.expected_create.is_some() { finish(row, "synced"); }
                row.save(&self.app.db, at)?;
                if self.expected_create.is_some() { return Ok(()) }
                return self.observed(row, want, account, remote, false).await;
            }
            Outcome::Done(None) => {},
            other => {
                row.empty_lookup_at = None;
                let words = tag_error(&other);
                return self.failure(row, account, other, words);
            }
        }
        let now = (self.clock)();
        if row.uncertain {
            match row.empty_lookup_at {
                None => {
                    row.empty_lookup_at = Some(now);
                    row.next_try = Some(now + MINUTE);
                    return row.save(&self.app.db, now);
                }
                Some(first) if now - first < MINUTE => return Ok(()),
                Some(_) => {}
            }
        }
        let Desired::Event(event) = want else {
            finish(row, "removed");
            return row.save(&self.app.db, now);
        };
        if event.end <= now {
            finish(row, "finished");
            return row.save(&self.app.db, now);
        }
        if !self.call_slot(row) || !self.write_slot(account) { return Ok(()) }
        // If the process stops before saving the reply, recovery needs both
        // the unknown outcome and the payload that could have been sent.
        row.ends_at = Some(event.end);
        row.last_sent = Some(event.clone());
        row.uncertain = true;
        row.empty_lookup_at = None;
        row.save(&self.app.db, now)?;
        let title = self.contract["app"]["title"].as_str().unwrap_or("Basewright");
        let answer = {
            let allow = || self.allow_request(row, &[event.end]);
            if self.request_ready(row, &[event.end]) {
                self.provider.create(Destination { account, calendar_id: &calendar, allow_request: Some(&allow) }, &row.tag, &row.transaction_id, &event, title, self.offset_min).await
            } else { Outcome::NotDone { retryable: true, retry_after: None } }
        };
        match answer {
            Outcome::Done(remote) => {
                row.provider_id = Some(remote.id);
                row.last_read = Some((self.clock)());
                sent(row, event);
                row.save(&self.app.db, (self.clock)())
            }
            Outcome::Unknown => {
                row.error = Some("The provider did not confirm creation".into());
                row.next_try = None;
                row.save(&self.app.db, (self.clock)())
            }
            answer => {
                if matches!(answer, Outcome::NotDone { .. } | Outcome::SignInRefused | Outcome::Gone) {
                    row.uncertain = false;
                    row.ends_at = None;
                    row.last_sent = None;
                }
                self.failure(row, account, answer, "The provider did not confirm creation")
            }
        }
    }

    async fn compare_remote(&mut self, row: &mut Tracked, want: Desired, account: &Account, approve: bool) -> Result<(), ApiErr> {
        let now = (self.clock)();
        let changed = match &want {
            Desired::Event(event) => row.last_sent.as_ref() != Some(event),
            Desired::Remove => true,
            _ => unreachable!(),
        };
        let daily = row.last_read.is_none_or(|at| now - at >= DAY);
        if !approve && !changed && !daily && !row.uncertain {
            if row.state == "error" {
                finish(row, "synced");
                row.save(&self.app.db, now)?;
            }
            return Ok(());
        }
        let calendar = row.calendar_id.clone();
        if !self.call_slot(row) { return Ok(()) }
        let answer = {
            let allow = || self.allow_request(row, &[]);
            self.provider.get(Destination { account, calendar_id: &calendar, allow_request: Some(&allow) }, row.provider_id.as_deref().unwrap()).await
        };
        if !self.after_read(row, &want, account)? { return if approve { Err(stale()) } else { Ok(()) }; }
        let now = (self.clock)();
        match answer {
            Outcome::Done(remote) => self.observed(row, want, account, remote, approve).await,
            Outcome::Gone => {
                row.last_read = Some(now);
                if want == Desired::Remove {
                    finish(row, "removed");
                    row.save(&self.app.db, now)
                } else {
                    self.attention(row, "deleted", want, vec![])?;
                    if approve { Err(stale()) } else { Ok(()) }
                }
            }
            other if approve => self.approval_failure(row, account, other, "The provider could not check the guests. Try again when it is available."),
            other => self.failure(row, account, other, "The provider could not read the event"),
        }
    }

    async fn observed(&mut self, row: &mut Tracked, want: Desired, account: &Account, remote: RemoteEvent, approve: bool) -> Result<(), ApiErr> {
        let now = (self.clock)();
        row.last_read = Some(now);
        if remote.event.end <= now || row.ends_at.is_some_and(|end| end <= now) {
            finish(row, "finished");
            return row.save(&self.app.db, now);
        }
        if want == Desired::Keep {
            finish(row, "kept");
            return row.save(&self.app.db, now);
        }
        let guests = guest_list(&remote);
        let extras = extra_guests(&remote, &guests, row.attendee.as_deref(), account.address.as_deref());
        if let Desired::Event(event) = &want {
            if approve && row.uncertain && row.attention.as_ref().is_some_and(|a| {
                let mut actual = remote.event.clone();
                actual.attendee = event.attendee.clone();
                a.desired == want && actual == *event &&
                    other_guests(&guests, None, account.address.as_deref()) ==
                    attendee_list(event, &other_guests(&a.guests, row.attendee.as_deref(), account.address.as_deref()))
            }) {
                sent(row, event.clone());
                return row.save(&self.app.db, now);
            }
        }
        if approve && !row.attention.as_ref().is_some_and(|a| a.desired == want && a.guests == guests) {
            self.attention(row, "guests", want, guests)?;
            return Err(stale());
        }
        if let Desired::Event(event) = &want {
            let actual_guests = attendee_list(event, &extras);
            // A retry after an uncertain update can observe its own write.
            let mut actual = remote.event.clone();
            actual.attendee = event.attendee.clone();
            let actual_set = other_guests(&guests, None, account.address.as_deref());
            if row.uncertain && actual == *event && actual_guests == actual_set {
                sent(row, event.clone());
                return row.save(&self.app.db, now);
            }
            if !approve && row.last_sent.as_ref() == Some(event) && !row.uncertain {
                finish(row, "synced");
                return row.save(&self.app.db, now);
            }
        }
        if !approve && !extras.is_empty() {
            return self.attention(row, "guests", want, guests);
        }
        if !self.call_slot(row) || !self.write_slot(account) {
            return Ok(());
        }
        let calendar = row.calendar_id.clone();
        let id = row.provider_id.clone().unwrap();
        let wanted_end = match &want { Desired::Event(event) => event.end, _ => i64::MAX };
        let ends = [remote.event.end, row.ends_at.unwrap_or(i64::MAX), wanted_end];
        if !self.request_ready(row, &ends) { return Ok(()) }
        row.uncertain = true;
        row.desired = Some(want.clone());
        row.save(&self.app.db, now)?;
        let allow = || self.allow_request(row, &ends);
        let to = Destination { account, calendar_id: &calendar, allow_request: Some(&allow) };
        let revision = remote.revision.as_deref();
        let answer = if !self.request_ready(row, &ends) {
            Outcome::NotDone { retryable: true, retry_after: None }
        } else {
            match &want {
                Desired::Event(event) => {
                    let attendees = attendee_list(event, &extras).into_iter().map(|address| {
                        remote.guests.iter().find(|g| g.address.eq_ignore_ascii_case(&address))
                            .cloned().unwrap_or_else(|| Guest::new(address))
                    }).collect::<Vec<_>>();
                    self.provider.update(to, &id, revision, event, &attendees, self.offset_min).await
                }
                Desired::Remove => self.provider.delete(to, &id, revision).await,
                _ => unreachable!(),
            }
        };
        let now = (self.clock)();
        match (answer, want) {
            (Outcome::Done(()), Desired::Event(event)) => sent(row, event),
            (Outcome::Done(()) | Outcome::Gone, Desired::Remove) => finish(row, "removed"),
            (Outcome::Gone, want) => return self.attention(row, "deleted", want, vec![]),
            (answer, _) if approve => {
                row.uncertain = matches!(answer, Outcome::Unknown);
                return self.approval_failure(row, account, answer, "The provider did not confirm the approved change. Open the event again to check it.");
            }
            (answer, _) => {
                row.uncertain = matches!(answer, Outcome::Unknown);
                return self.failure(row, account, answer, "The provider did not confirm the calendar change");
            }
        }
        row.save(&self.app.db, now)
    }

    fn write_slot(&mut self, account: &Account) -> bool {
        let writes = self.writes.entry(account.provider.clone()).or_default();
        if *writes >= WRITE_LIMIT { return false }
        *writes += 1;
        true
    }

    fn approval_failure<T>(&mut self, row: &mut Tracked, account: &Account, outcome: Outcome<T>, words: &str) -> Result<(), ApiErr> {
        let now = (self.clock)();
        row.retry_after = retry_after(&outcome, now);
        row.save(&self.app.db, now)?;
        if matches!(outcome, Outcome::SignInRefused) { self.sign_in_refused(account)?; }
        Err(not_ready(words))
    }

    fn failure<T>(&mut self, row: &mut Tracked, account: &Account, outcome: Outcome<T>, words: &str) -> Result<(), ApiErr> {
        let now = (self.clock)();
        if matches!(&outcome, Outcome::SignInRefused) {
            row.save(&self.app.db, now)?;
            return self.sign_in_refused(account);
        }
        row.retry_after = retry_after(&outcome, now);
        let permanent = matches!(outcome, Outcome::NotDone { retryable: false, .. }) && !row.uncertain;
        let retry = match row.attempts { 0 => 1, 1 => 5, 2 => 30, _ => 60 } * MINUTE;
        row.attempts = row.attempts.saturating_add(1);
        let next = if permanent { NEVER } else { now.saturating_add(retry) };
        row.next_try = Some(next.max(row.retry_after.unwrap_or(next)));
        row.error = Some(words.into());
        row.state = if row.provider_id.is_none() && row.uncertain { "creating" } else { "error" }.into();
        row.save(&self.app.db, now)
    }

    fn attention(&self, row: &mut Tracked, kind: &str, want: Desired, guests: Vec<String>) -> Result<(), ApiErr> {
        let first = row.state != "attention";
        let revision = random_id()?;
        finish(row, "attention");
        row.attention_kind = Some(kind.into());
        row.attention = Some(Attention { revision: revision.clone(), desired: want, guests });
        let db = &self.app.db;
        db.transaction(|| {
            row.save(db, (self.clock)())?;
            if first {
                crate::push::notify_admins_checked(db, &format!("calendar-event-{}-{revision}", row.id), "Calendar event needs attention",
                    if kind == "guests" { "A calendar event has extra guests. Open Settings > Calendars to review it." }
                    else { "A tracked event was deleted on the calendar. Open Settings > Calendars to review it." }, "#/Calendars")?;
            }
            Ok(())
        }).map_err(dberr)?
    }

    fn sign_in_refused(&mut self, account: &Account) -> Result<(), ApiErr> {
        super::service::sign_in_refused(self.app, self.store, &mut self.settings, account)
    }
}

fn adopted_values(remote: &RemoteEvent, saved_create: Option<&Event>) -> Event {
    let mut event = remote.event.clone();
    event.attendee = saved_create.and_then(|saved| saved.attendee.clone());
    event
}

fn retry_after<T>(answer: &Outcome<T>, now: i64) -> Option<i64> {
    match answer {
        Outcome::NotDone { retry_after: Some(wait), .. } => Some(now.saturating_add(wait.as_millis().min(NEVER as u128) as i64).min(NEVER)),
        _ => None,
    }
}

fn tag_error<T>(outcome: &Outcome<T>) -> &'static str {
    if matches!(outcome, Outcome::NotDone { retryable: false, .. }) {
        "Check the calendar for duplicate matches or a refused event tag lookup."
    } else {
        "The provider could not check the event tag"
    }
}

fn guest_list(remote: &RemoteEvent) -> Vec<String> {
    remote.guests.iter().map(|g| g.address.to_ascii_lowercase()).collect::<BTreeSet<_>>().into_iter().collect()
}

fn other_guests(guests: &[String], attendee: Option<&str>, account: Option<&str>) -> Vec<String> {
    guests.iter().filter(|a| ![attendee, account].into_iter().flatten().any(|b| a.eq_ignore_ascii_case(b))).cloned().collect()
}

fn extra_guests(remote: &RemoteEvent, guests: &[String], attendee: Option<&str>, account: Option<&str>) -> Vec<String> {
    let mut extras = other_guests(guests, attendee, account);
    extras.extend(remote.guests.iter().filter(|g| !matches!(g.kind.as_deref(), Some("required" | "optional" | "resource")))
        .map(|g| g.address.to_ascii_lowercase()));
    extras.sort_unstable();
    extras.dedup();
    extras
}

fn attendee_list(event: &Event, extras: &[String]) -> Vec<String> {
    extras.iter().cloned().chain(event.attendee.clone()).collect::<BTreeSet<_>>().into_iter().collect()
}

fn finish(row: &mut Tracked, state: &str) {
    row.state = state.into();
    row.error = None;
    row.attention_kind = None;
    row.attention = None;
    row.attempts = 0;
    row.next_try = None;
    row.uncertain = false;
    row.empty_lookup_at = None;
    row.retry_after = None;
}

fn sent(row: &mut Tracked, event: Event) {
    row.ends_at = Some(event.end);
    row.attendee = event.attendee.clone();
    row.last_sent = Some(event);
    finish(row, "synced");
}

/// Preview reads stored rows and, when a change is due, reads the calendar
/// to account for guests and deletions. It neither claims nor saves anything.
pub fn preview(app: &App, provider: &dyn Provider, store: &SettingsStore, clock: impl Fn() -> i64, name: &str) -> Result<Value, ApiErr> {
    block_on(preview_as(app, &Blocking(provider), store, clock, name, None))
}

pub(super) async fn preview_as(app: &App, provider: &impl Remote, store: &SettingsStore, clock: impl Fn() -> i64,
    name: &str, actor: Option<&Actor>) -> Result<Value, ApiErr> {
    outside_transaction(app)?;
    let settings = store.load()?;
    let to = settings.calendars.get(name).ok_or_else(missing_name)?;
    let now = clock();
    let mut items = vec![];
    let links = access::Links::new(&app.db, &app.contract);
    let visible = |entity: &str, id: &str| actor.is_none_or(|actor| super::event::visible(&links, actor, entity, id));
    let mut seen = BTreeSet::new();
    for (entity, def) in app.contract["entities"].as_object().into_iter().flatten() {
        if contract::name(def) != Some(name) { continue }
        for (id, rec) in records(app, entity)? {
            if !visible(entity, &id) { continue; }
            let row = storage::live(&app.db, entity, &id, name)?;
            let mut item = preview_one(app, provider, &settings, to, name, entity, &id, Some(rec), row.as_ref(), now).await;
            if item["action"] == "create" {
                let can_send = match row.as_ref() {
                    None => !storage::was_removed(&app.db, entity, &id, name)?,
                    Some(r) => r.state == "creating" && (!r.uncertain || (r.account == to.account && r.calendar_id == to.calendar_id)),
                };
                item["can_send"] = json!(can_send);
            }
            items.push(item);
            seen.insert((entity.clone(), id));
        }
    }
    for row in storage::active(&app.db, Some(name))? {
        if seen.contains(&(row.entity.clone(), row.record.clone())) || !visible(&row.entity, &row.record) { continue }
        let rec = load(&app.db, &app.contract, &row.entity, &row.record)?;
        items.push(preview_one(app, provider, &settings, to, name, &row.entity, &row.record, rec, Some(&row), now).await);
    }
    Ok(json!({"account":to.account,"calendar_id":to.calendar_id,"items":items}))
}

#[allow(clippy::too_many_arguments)]
async fn preview_one(app: &App, provider: &impl Remote, settings: &Settings, calendar: &Calendar, name: &str,
    ent: &str, id: &str, rec: Option<Value>, row: Option<&Tracked>, now: i64) -> Value {
    let pinned = row.filter(|r| r.provider_id.is_some() || r.uncertain);
    let account = settings.accounts.get(pinned.map_or(&calendar.account, |r| &r.account));
    let want = desired(&app.db, &app.contract, ent, name, rec, account.and_then(|a| a.address.as_deref()), now);
    let event = if let Desired::Event(e) = &want { Some(e) } else { row.and_then(|r| r.last_sent.as_ref()) };
    let result = |action, event, email: &[String], error: Option<&str>| json!({"entity":ent,"record":id,"action":action,"event":event,"would_email":email,"error":error});
    let ended = || {
        let mut item = result("none", event, &[], None);
        if matches!(want, Desired::Event(_)) {
            item["note"] = json!("The previous event already ended. Moving the record to a future date will not create a new event.");
        }
        item
    };
    if row.is_some_and(|r| r.state == "finished" || r.ends_at.is_some_and(|end| end <= now)) {
        return ended();
    }
    if row.is_some_and(Tracked::done) || matches!(want, Desired::Keep | Desired::Ended) {
        return result("none", event, &[], None);
    }
    if row.is_some_and(|r| r.state == "attention") { return result("attention", event, &[], None); }
    if let Desired::Invalid(error) = &want { return result("error", event, &[], Some(error)); }
    if (want == Desired::Remove && pinned.is_none()) || row.is_some_and(|r| event == r.last_sent.as_ref() && !r.uncertain && want != Desired::Remove) {
        return result("none", event, &[], None);
    }
    let Some(account) = account.filter(|a| a.signed_in) else {
        return result("error", event, &[], Some("The account needs to sign in to check this event"));
    };
    let to = Destination { account, calendar_id: pinned.map_or(calendar.calendar_id.as_str(), |r| &r.calendar_id), allow_request: None };
    let provider_id = pinned.and_then(|r| r.provider_id.as_deref());
    let remote = match provider_id {
        Some(id) => match provider.get(to, id).await {
            Outcome::Gone => return result(if want == Desired::Remove { "none" } else { "attention" }, event, &[], None),
            Outcome::Done(remote) => Some(remote),
            _ => return result("error", event, &[], Some("The provider could not check this event")),
        },
        None => match provider.find_by_tag(to, &format!("{ent}/{id}/{name}")).await {
            Outcome::Done(remote) => remote,
            other => return result("error", event, &[], Some(tag_error(&other))),
        },
    };
    let Some(remote) = remote else {
        return match &want {
            Desired::Event(e) => result("create", event, &attendee_list(e, &[]), None),
            _ => result("none", event, &[], None),
        };
    };
    let adopted = provider_id.is_none().then(|| adopted_values(&remote, row.and_then(|r| r.last_sent.as_ref())));
    if remote.event.end <= now { return ended(); }
    if matches!((&want, &adopted), (Desired::Event(e), Some(a)) if e == a) {
        return result("none", event, &[], None);
    }
    let old_attendee = adopted.as_ref().and_then(|e| e.attendee.as_deref()).or_else(|| row.and_then(|r| r.attendee.as_deref()));
    let guests = guest_list(&remote);
    let extras = extra_guests(&remote, &guests, old_attendee, account.address.as_deref());
    let event = event.or(Some(&remote.event));
    if !extras.is_empty() { return result("attention", event, &[], None); }
    let guests = other_guests(&guests, None, account.address.as_deref());
    match want {
        Desired::Remove => result("remove", event, &guests, None),
        Desired::Event(ref e) => result("update", event, &attendee_list(e, &guests), None),
        _ => unreachable!(),
    }
}
