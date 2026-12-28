//! Connectors on the native server: private settings, the sync loop, status
//! kept across restarts, and alerts. REST and MCP reach it through
//! basewright_core::connectors::service (scopes are checked there).
//!
//! Files, in `<data dir>/connectors/` (a private folder, each file 0600 and
//! written atomically):
//! - `<Entity>.json`: the settings (with the secret); never returned.
//! - `<Entity>.status.json`: the last run, totals, alert state; no secret.
//! - `<Entity>.lock`: held while a sync of the entity runs, by the loop,
//!   "sync now" and `basewright connector ingest` alike, so they never overlap.
//!
//! The loop runs in `basewright serve` with a SQLite database only: with
//! PostgreSQL several servers may share one database, and the lock is a file
//! on one machine.
use crate::connector_m365::{self as m365, MailPuller};
use crate::remote_access;
use basewright_core::connectors::graph::block_on;
use basewright_core::connectors::manage::{self, notify, redact, sign_in_id, signin_reason, Facts, SignIn, Source};
pub use basewright_core::connectors::manage::State;
#[cfg(test)]
pub use basewright_core::connectors::manage::ALERT_AFTER_MS;
use basewright_core::connectors::sending;
use basewright_core::connectors::{self, service::Host, Puller, Report};
use basewright_core::remote_access::Refusal;
use basewright_core::App;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

mod jobs;

/// At most this many pulls (pages) in one run; the rest waits for the next.
const MAX_PULLS: usize = 500;
fn send_only(edef: &Value) -> bool {
    sending::connector_of(edef) == Some(m365::NAME) && connectors::source_of(edef).is_none()
}

struct Inner {
    dir: PathBuf,
    db: String,
    contract: String,
    mail: MailPuller,
    delivery: connectors::sending::Delivery,
    running: Mutex<HashSet<String>>,
    /// Sign-ins in progress or just ended, per entity (kept in memory: a page
    /// reload asks again; a restart forgets them, and the person starts again).
    signins: Mutex<HashMap<String, SignIn>>,
    /// One read-modify-write of settings or status, or new sign-in, at a time.
    settings_lock: Mutex<()>,
    send_checks: Mutex<HashMap<String, u64>>,
    jobs: jobs::Jobs,
    calendar_jobs: jobs::Jobs,
    calendars: Arc<crate::calendar_server::CalendarHost>,
}

/// The connector service of one server.
#[derive(Clone)]
pub struct Manager(Arc<Inner>);

/// Held while a sync of an entity runs (in this process and, by the lock
/// file, in any other on this machine).
pub struct RunGuard {
    inner: Arc<Inner>,
    entity: String,
    _file: Option<basewright_core::file_lock::FileLock>,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        // The file first: a sync that starts as soon as the entity is free must find it unlocked.
        self._file = None;
        self.inner.running.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.entity);
    }
}

impl Manager {
    pub fn new(contract: &str, db: &str) -> Manager {
        let data = remote_access::Paths::for_server(contract, db).dir;
        Manager::with_puller(contract, db, MailPuller::from_dir(data))
    }

    /// With a puller of the caller's (tests shorten its waits); it must read
    /// the same data folder.
    pub fn with_puller(contract: &str, db: &str, mail: MailPuller) -> Manager {
        Self::with_delivery(contract, db, mail, connectors::sending::Delivery::default(), false)
    }

    #[cfg(test)]
    pub fn for_server(contract: &str, db: &str, delivery: connectors::sending::Delivery) -> Manager {
        Self::for_server_mode(contract, db, delivery, false)
    }

    pub fn for_server_mode(contract: &str, db: &str, delivery: connectors::sending::Delivery, dev: bool) -> Manager {
        let data = remote_access::Paths::for_server(contract, db).dir;
        Self::with_delivery(contract, db, MailPuller::from_dir(data), delivery, dev)
    }

    pub(crate) fn with_delivery(contract: &str, db: &str, mail: MailPuller, delivery: connectors::sending::Delivery, dev: bool) -> Manager {
        let data = remote_access::Paths::for_server(contract, db).dir;
        let calendars = Arc::new(crate::calendar_server::CalendarHost::new(&data, delivery.production && !dev));
        Manager(Arc::new(Inner {
            dir: data.join("connectors"),
            mail,
            delivery,
            db: db.into(),
            contract: contract.into(),
            running: Mutex::default(),
            signins: Mutex::default(),
            settings_lock: Mutex::default(),
            send_checks: Mutex::default(),
            jobs: jobs::Jobs::default(),
            calendar_jobs: jobs::Jobs::default(),
            calendars,
        }))
    }

    pub(crate) fn calendars(&self) -> Arc<crate::calendar_server::CalendarHost> {
        self.0.calendars.clone()
    }

    #[cfg(test)]
    pub(crate) fn with_calendar_host(mut self, host: Arc<crate::calendar_server::CalendarHost>) -> Self {
        Arc::get_mut(&mut self.0).unwrap().calendars = host;
        self
    }

    fn data_dir(&self) -> &Path {
        self.0.dir.parent().unwrap_or(Path::new("."))
    }

    pub fn mail(&self) -> &MailPuller {
        &self.0.mail
    }
    fn status_path(&self, ent: &str) -> PathBuf {
        self.0.dir.join(format!("{}.status.json", ent))
    }

    /// The puller this build has for a connector.
    fn puller(&self, connector: &str) -> Option<&dyn Puller> {
        (connector == self.mail().connector()).then_some(self.mail() as &dyn Puller)
    }

    fn postgres(&self) -> bool {
        crate::backends::is_postgres_url(&self.0.db)
    }

    fn raw(&self, ent: &str) -> Result<Option<Value>, Refusal> {
        m365::read_raw(self.data_dir(), ent).map_err(|e| (500, "settings_unreadable", e))
    }

    pub fn state(&self, ent: &str) -> State {
        std::fs::read(self.status_path(ent)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(|v| State::parse(&v)).unwrap_or_default()
    }

    fn save_state(&self, ent: &str, st: &State) -> Result<(), Refusal> {
        remote_access::ensure_dir(&self.0.dir).map_err(|_| (500, "state_unwritable", "cannot prepare the private connectors folder".into()))?;
        remote_access::write_private(&self.status_path(ent), &st.value().to_string()).map_err(|_| (500, "state_unwritable", "cannot save the connector status".into()))
    }

    /// Takes the run lock of an entity, or says a sync is running.
    pub fn guard(&self, ent: &str) -> Result<RunGuard, Refusal> {
        let busy = || (409, "sync_running", format!("a sync of {} is running; try again when it has finished", ent));
        if !self.0.running.lock().unwrap_or_else(|e| e.into_inner()).insert(ent.to_string()) {
            return Err(busy());
        }
        let file = remote_access::ensure_dir(&self.0.dir)
            .map_err(|_| (500, "state_unwritable", "cannot prepare the private connectors folder".to_string()))
            .and_then(|_| remote_access::file_lock(&self.0.dir.join(format!("{}.lock", ent)), true).map_err(|_| busy()));
        match file {
            Ok(f) => Ok(RunGuard { inner: self.0.clone(), entity: ent.to_string(), _file: Some(f) }),
            Err(e) => {
                self.0.running.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
                Err(e)
            }
        }
    }

    fn running(&self, ent: &str) -> bool {
        match self.guard(ent) {
            Ok(_) => false,
            Err(e) => e.1 == "sync_running",
        }
    }

    /// Why this entity does not sync now, if it does not.
    fn blocked(&self, ent: &str, connector: &str, raw: &Option<Value>) -> Option<String> {
        if self.puller(connector).is_none() {
            return Some(format!("this build does not sync `{}`", connector));
        }
        if self.postgres() {
            return Some("connectors sync only with a SQLite database on one server; with PostgreSQL several servers may share the data".into());
        }
        let signed_in = self.0.mail.signed_in(ent).ok().flatten().is_some();
        manage::blocked(raw.as_ref(), signed_in, self.state(ent).reconnect_needed)
    }

    fn contract(&self) -> Result<Value, Refusal> {
        let text = std::fs::read_to_string(&self.0.contract).map_err(|_| (500, "no_contract", "cannot read the contract".into()))?;
        basewright_core::changes::parse_and_check(&text).map_err(|_| (500, "no_contract", "the contract does not validate".into()))
    }

    fn open(&self) -> Result<App, String> {
        crate::open_app(&self.0.contract, &self.0.db)
    }

    /// The status of one connector entity.
    fn entity_status(&self, app: Option<&App>, contract: &Value, ent: &str, connector: &str) -> Value {
        let raw = self.raw(ent).ok().flatten();
        let state = self.state(ent);
        let blocked = if send_only(&contract["entities"][ent]) && connector == m365::NAME {
            if state.reconnect_needed {
                let why = signin_reason(state.last_error.as_deref()).map(|why| format!(" ({})", why)).unwrap_or_default();
                Some(format!("Microsoft no longer accepts the saved sign-in{}. Sign in again so emails can be sent.", why))
            } else {
                sending::Sender::ready(self.mail(), ent, &Map::new()).err()
            }
        } else {
            self.blocked(ent, connector, &raw)
        };
        manage::entity_status(app.map(|a| &a.db), contract, ent, connector, Facts {
            token: self.0.mail.signed_in(ent).ok().flatten(),
            syncs: self.puller(connector).is_some() && !self.postgres(),
            running: self.running(ent),
            raw, state, blocked,
        })
    }

    pub fn status(&self, contract: &Value) -> Value {
        let app = self.open().ok();
        let list: Vec<Value> = connectors::service::configured(contract).iter().map(|(e, c)| self.entity_status(app.as_ref(), contract, e, c)).collect();
        json!({"available": true, "connectors": list})
    }

    /// Saves settings: only the settable fields; a secret left out or empty keeps the saved one.
    pub fn update(&self, ent: &str, body: &Value) -> Result<Value, Refusal> {
        let mut one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let previous = self.raw(ent)?;
        let mut raw = manage::merge_settings(previous.as_ref(), body)?;
        let contract = self.contract()?;
        let edef = &contract["entities"][ent];
        if let Some(list) = body["mailboxes"].as_array() {
            let sign_in = self.mail().signed_in(ent).ok().flatten();
            // Microsoft is asked without holding up other changes
            drop(one);
            block_on(manage::choose_mailboxes(self.mail(), ent, edef, &mut raw, list))?;
            one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
            let current = self.mail().signed_in(ent).ok().flatten();
            if self.raw(ent)? != previous || sign_in_id(sign_in.as_ref()) != sign_in_id(current.as_ref()) {
                return Err((409, "conflict", "The connector changed while the mailboxes were checked. Try again.".into()));
            }
        }
        let raw = Value::Object(raw);
        manage::check_senders(edef, &raw, self.mail().signed_in(ent).ok().flatten().as_ref())?;
        self.write_settings(ent, raw)?;
        // a change of settings is tried at once (on the loop's next turn)
        let mut st = self.state(ent);
        st.next_run = Some(basewright_core::unix_millis());
        self.save_state(ent, &st)?;
        drop(one);
        let connector = connectors::service::configured(&contract).into_iter().find(|(e, _)| e == ent).map(|(_, c)| c).unwrap_or_default();
        Ok(self.entity_status(self.open().ok().as_ref(), &contract, ent, &connector))
    }

    /// The secrets of an entity, to scrub from any text shown.
    fn secrets(&self, ent: &str) -> Vec<String> {
        manage::secrets(self.raw(ent).ok().flatten().as_ref(), self.0.mail.signed_in(ent).ok().flatten().as_ref())
    }

    fn write_settings(&self, ent: &str, raw: Value) -> Result<(), Refusal> {
        remote_access::ensure_dir(&self.0.dir).map_err(|_| (500, "state_unwritable", "cannot prepare the private connectors folder".into()))?;
        remote_access::write_private(&m365::settings_path(self.data_dir(), ent), &raw.to_string()).map_err(|_| (500, "state_unwritable", "cannot save the connector settings".into()))
    }

    // ---- signing in with Microsoft (device code), on the server

    /// Starts a sign-in, or gives the one still waiting. `admin`: ask for the
    /// group permissions too (an administrator's sign-in).
    pub fn connect(&self, ent: &str, admin: bool, sends: bool) -> Result<Value, Refusal> {
        let raw = self.raw(ent)?.unwrap_or_else(|| json!({}));
        let target = m365::target_of(&raw).map_err(|e| (409, "no_client_id", e))?;
        let now = basewright_core::unix_millis();
        let generation = {
            let all = self.0.signins.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(si) = all.get(ent) {
                if si.state == "waiting" && si.expires_at > now && si.admin == admin && si.sends == sends {
                    return Ok(si.view());
                }
            }
            all.get(ent).map(|s| s.generation + 1).unwrap_or(1)
        };
        let code = self.0.mail.device_start(&target, &manage::scopes(admin, sends)).map_err(|e| (502, "signin_failed", e))?;
        let si = SignIn {
            state: "waiting",
            user_code: code.user_code.clone(),
            verification_uri: code.verification_uri.clone(),
            expires_at: now + code.expires_in * 1000,
            interval: code.interval,
            admin,
            sends,
            message: None,
            account: None,
            generation,
        };
        let view = si.view();
        self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).insert(ent.to_string(), si);
        let (me, ent2) = (self.clone(), ent.to_string());
        std::thread::spawn(move || me.poll_sign_in(&ent2, &target, &code, generation));
        Ok(view)
    }

    /// Asks Microsoft until the person signs in, declines, or the code expires.
    fn poll_sign_in(&self, ent: &str, target: &m365::Target, code: &m365::DeviceCode, generation: u64) {
        let finish = |state: &'static str, message: Option<String>, account: Option<Value>| {
            if let Some(si) = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get_mut(ent).filter(|s| s.generation == generation) {
                si.state = state;
                si.message = message;
                si.account = account;
            }
        };
        let mut wait = std::time::Duration::from_secs(code.interval);
        loop {
            std::thread::sleep(wait);
            let current = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent).map(|s| s.generation == generation && s.state == "waiting").unwrap_or(false);
            if !current {
                return;
            }
            let expires_at = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent).map(|s| s.expires_at).unwrap_or(0);
            if basewright_core::unix_millis() > expires_at {
                return finish("failed", Some(manage::CODE_EXPIRED.into()), None);
            }
            match self.0.mail.device_poll(target, &code.device_code) {
                m365::Poll::Pending => {}
                m365::Poll::SlowDown => wait += self.0.mail.slow_down_step,
                m365::Poll::Declined => return finish("failed", Some(manage::DECLINED.into()), None),
                m365::Poll::Expired => return finish("failed", Some(manage::CODE_EXPIRED.into()), None),
                m365::Poll::Failed(w) => return finish("failed", Some(format!("Sign-in failed: {}.", w)), None),
                m365::Poll::Done { refresh_token, access_token, scopes, tid } => {
                    let (name, address) = self.0.mail.account(target, &access_token).unwrap_or_default();
                    let account = json!({"name": name, "address": address});
                    let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
                    if !self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent)
                        .is_some_and(|si| si.generation == generation && si.state == "waiting") { return; }
                    let mut raw = match self.raw(ent) {
                        Ok(raw) => raw.unwrap_or_else(|| json!({})),
                        Err(e) => return finish("failed", Some(e.2), None),
                    };
                    let former = self.mail().signed_in(ent).ok().flatten();
                    let saved = manage::sign_in_record(former.as_ref(), &refresh_token, &scopes, &account, tid.as_deref());
                    if self.0.mail.save_sign_in(ent, &saved).is_err() {
                        return finish("failed", Some("Signed in, but the sign-in could not be saved on this server.".into()), None);
                    }
                    // from now on this entity reads with the sign-in
                    raw["auth"] = json!("signin");
                    if self.write_settings(ent, raw).is_err() {
                        return finish("failed", Some("Signed in, but the connector settings could not be saved.".into()), None);
                    }
                    let mut st = self.state(ent);
                    if self.contract().ok().is_some_and(|c| send_only(&c["entities"][ent])) {
                        st.last_error = None;
                        st.resend_pending = true;
                        self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
                    }
                    st.reconnect_needed = false;
                    st.next_run = Some(basewright_core::unix_millis());
                    if self.save_state(ent, &st).is_err() {
                        return finish("failed", Some("Signed in, but the connector status could not be saved.".into()), None);
                    }
                    return finish("connected", None, Some(account));
                }
            }
        }
    }

    /// The sign-in's state: waiting (with its code), connected, needs_admin, failed, not_connected.
    pub fn connect_state(&self, ent: &str) -> Value {
        if let Some(si) = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get(ent) {
            if si.state == "waiting" || si.state == "failed" {
                return si.view();
            }
        }
        manage::connect_state(self.raw(ent).ok().flatten().as_ref(), self.0.mail.signed_in(ent).ok().flatten().as_ref(), self.state(ent).reconnect_needed)
    }

    /// Forgets the sign-in (and stops one in progress). Records are kept.
    pub fn disconnect(&self, ent: &str) -> Result<Value, Refusal> {
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(si) = self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).get_mut(ent) {
            si.generation += 1;
            si.state = "failed";
            si.message = Some("Disconnected.".into());
        }
        self.0.signins.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
        self.0.mail.forget_sign_in(ent).map_err(|e| (500, "state_unwritable", e))?;
        self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).remove(ent);
        Ok(json!({"state": "not_connected"}))
    }

    /// The mailboxes the signed-in account may choose, or one address checked.
    pub fn mailboxes(&self, ent: &str, verify: Option<&str>) -> Result<Value, Refusal> {
        let raw = self.raw(ent)?.unwrap_or_else(|| json!({}));
        block_on(manage::mailboxes(self.mail(), ent, &raw, verify))
    }

    fn configured_mailboxes(&self, ent: &str) -> Result<Value, Refusal> {
        Ok(manage::configured_mailboxes(self.raw(ent)?.as_ref(), self.0.mail.signed_in(ent).ok().flatten().is_some()))
    }

    /// "Check connection" with the saved settings.
    fn check(&self, ent: &str, connector: &str) -> Result<Value, Refusal> {
        if connector != self.0.mail.connector() {
            return Err((409, "not_synced", format!("this build does not sync `{}`", connector)));
        }
        Ok(block_on(manage::check(self.mail(), ent, &self.secrets(ent))))
    }

    /// One run: pull until nothing more is waiting, then record how it went.
    pub fn run(&self, ent: &str) -> Result<Value, Refusal> {
        let contract = self.contract()?;
        let connector = connectors::service::entities(&contract).into_iter().find(|(e, _)| e == ent).map(|(_, c)| c).ok_or_else(|| (422, "not_a_connector_entity", format!("{} is not filled by a connector", ent)))?;
        let raw = self.raw(ent)?;
        if let Some(why) = self.blocked(ent, &connector, &raw) {
            return Err((409, "not_ready", format!("{} does not sync: {}", ent, why)));
        }
        let _guard = self.guard(ent)?;
        self.run_held(ent, &connector, &raw)
    }

    fn run_held(&self, ent: &str, connector: &str, raw: &Option<Value>) -> Result<Value, Refusal> {
        let secret = self.secrets(ent);
        let puller = self.puller(connector).ok_or_else(|| (409, "not_synced", format!("this build does not sync `{}`", connector)))?;
        let now = basewright_core::unix_millis();
        let sign_in = self.mail().signed_in(ent).ok().flatten();
        let mut report = Report::default();
        let app = self.open();
        let result: Result<(), String> = match &app {
            Err(_) => Err("the database could not be opened".into()),
            Ok(app) => (|| {
                let mut run = connectors::PullRun::new(app, ent, puller);
                for _ in 0..MAX_PULLS {
                    let (r, more) = run.pull().map_err(|e| e.2)?;
                    report.add(r);
                    if !more {
                        break;
                    }
                }
                Ok(())
            })(),
        };
        let reply = || match &result {
            Ok(()) => Ok(json!({"report": report.to_json()})),
            Err(e) => Err((502, "sync_failed", redact(e, &secret))),
        };
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.mail().signed_in(ent).ok().flatten();
        if sign_in_id(sign_in.as_ref()) != sign_in_id(current.as_ref()) { return reply(); }
        let mut st = self.state(ent);
        let contract = app.as_ref().map(|a| a.contract.clone()).unwrap_or(Value::Null);
        let failed_now = manage::failed(app.as_ref().ok().map(|a| &a.db), ent).1;
        let alerts = self.source(ent, raw, current.as_ref(), &contract).record_run(&mut st, now, &report, result.as_ref().map(|_| ()).map_err(String::as_str), failed_now);
        self.save_state(ent, &st)?;
        if let Ok(app) = &app {
            for (kind, title, body) in alerts {
                notify(&app.db, ent, kind, &st.last_run.clone().unwrap_or_default(), &title, &body);
            }
        }
        reply()
    }

    /// Who and what an alert about this entity names.
    fn source<'a>(&self, ent: &'a str, raw: &'a Option<Value>, token: Option<&'a Value>, contract: &'a Value) -> Source<'a> {
        Source { entity: ent, raw: raw.as_ref(), token, contract, sends: !self.send_from(ent).is_empty() }
    }

    /// Tells the admins once about a sync stopped by a refused sign-in.
    fn alert_blocked_signin(&self, ent: &str, raw: &Option<Value>) {
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state(ent);
        if !st.reconnect_needed || st.failing_alerted { return; }
        let Ok(app) = self.open() else { return };
        let token = self.mail().signed_in(ent).ok().flatten();
        let Some((since, (kind, title, body))) = self.source(ent, raw, token.as_ref(), &app.contract).blocked_alert(&mut st, basewright_core::unix_millis()) else { return };
        if self.save_state(ent, &st).is_err() { return; }
        notify(&app.db, ent, kind, &basewright_core::iso(since), &title, &body);
    }

    /// "Read again": marks the entity's items (with `since`, those first seen
    /// on or after that date) to be read again from the source by the next
    /// runs, without counting them as failed.
    pub fn reread(&self, ent: &str, body: &Value) -> Result<Value, Refusal> {
        let app = self.open().map_err(|_| (500, "db_error", "the database could not be opened".to_string()))?;
        manage::reread(&app.db, ent, body)
    }

    /// "Sync now": checked here, then run in the background.
    fn sync_now(&self, ent: &str, connector: &str) -> Result<Value, Refusal> {
        let raw = self.raw(ent)?;
        if let Some(why) = self.blocked(ent, connector, &raw) {
            return Err((409, "not_ready", format!("{} does not sync: {}", ent, why)));
        }
        let guard = self.guard(ent)?;
        let (me, ent2, connector) = (self.clone(), ent.to_string(), connector.to_string());
        std::thread::spawn(move || {
            let _guard = guard;
            let _ = me.run_held(&ent2, &connector, &raw);
        });
        Ok(json!({"started": true, "entity": ent}))
    }

    pub(crate) fn send_tick(&self, app: &App, clock: impl Fn() -> i64) -> Result<(), basewright_core::ApiErr> {
        let mut error = self.mail().personal.as_ref()
            .and_then(|store| store.tick(app, self.mail(), clock().max(0) as u64).err());
        let mut checked = HashMap::new();
        for (ent, def) in app.contract["entities"].as_object().into_iter().flatten() {
            if !send_only(def) || !self.signin_mode(ent) { continue; }
            let token = match self.mail().signed_in(ent) {
                Ok(token) => token,
                Err(e) => { error.get_or_insert((500, "state_unreadable", e, None)); continue; }
            };
            if let Some(token) = &token {
                let due = self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).get(ent).copied().unwrap_or(0);
                if !self.postgres() && due <= clock().max(0) as u64 {
                    if let Err(e) = self.check_send_signin(app, ent, Some(token), false, &clock) { error.get_or_insert(e); }
                }
            }
            if let Err(e) = self.resend_pending(app, ent, clock()) { error.get_or_insert(e); }
            checked.insert(ent.clone(), token);
        }
        let refused = sending::tick(app, &self.0.delivery, &clock, |entity| sending::Settings {
            send_from: self.admin_send_from(entity), secrets: self.secrets(entity),
            signin_managed: checked.contains_key(entity),
            reconnect_needed: checked.contains_key(entity) && self.state(entity).reconnect_needed,
        })?;
        for ent in refused {
            if let Some(token) = checked.get(&ent) {
                if let Err(e) = self.check_send_signin(app, &ent, token.as_ref(), true, &clock) { error.get_or_insert(e); }
            }
        }
        error.map_or(Ok(()), Err)
    }

    fn signin_mode(&self, ent: &str) -> bool {
        self.raw(ent).is_ok_and(|raw| m365::auth_mode(raw.as_ref().unwrap_or(&Value::Null)) == "signin")
    }

    fn check_send_signin(&self, app: &App, ent: &str, checked: Option<&Value>, refused_send: bool,
        clock: &impl Fn() -> i64) -> Result<(), basewright_core::ApiErr> {
        let answer = checked.map(|t| self.mail().check_sign_in(ent, t)).unwrap_or(Err(m365::GErr::NotConnected));
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.mail().signed_in(ent).map_err(|e| (500, "state_unreadable", e, None))?;
        if !self.signin_mode(ent) || sign_in_id(checked) != sign_in_id(current.as_ref()) { return Ok(()); }
        let mut st = self.state(ent);
        let mut next = match answer {
            Ok(()) | Err(m365::GErr::Reconnect(_)) => 60,
            Err(_) => 5,
        };
        let result = (|| {
            let before = st.clone();
            if let Err(e @ m365::GErr::Reconnect(_)) = &answer {
                st.last_error = Some(redact(&e.words(), &self.secrets(ent)));
                st.reconnect_needed = true;
            } else if refused_send {
                st.reconnect_needed = true;
            } else if answer.is_ok() {
                st.resend_pending |= st.reconnect_needed;
                st.reconnect_needed = false;
                st.last_error = None;
            }
            if st != before { self.save_state(ent, &st).map_err(|e| (e.0, e.1, e.2, None))?; }
            if st.reconnect_needed && (refused_send || matches!(answer, Err(m365::GErr::Reconnect(_)))) {
                let for_account = current.as_ref().and_then(|t| ["address", "name"].into_iter().find_map(|f|
                    t["account"][f].as_str().filter(|a| !a.is_empty()))).map(|a| format!(" for {}", a)).unwrap_or_default();
                let why = signin_reason(st.last_error.as_deref()).map(|why| format!(": {}", why)).unwrap_or_default();
                let title = app.contract["entities"][ent]["title"].as_str().unwrap_or(ent);
                let body = format!("Emails cannot be sent. Microsoft no longer accepts the saved sign-in{}{}. Sign in again in Settings > Connectors > {}. Approved emails that fail only because of the sign-in are sent again automatically after that if still eligible.",
                    for_account, why, title);
                sending::connection_down(app, ent, &body)?;
            } else if before.reconnect_needed && !st.reconnect_needed {
                sending::connection_up(app, ent)?;
            }
            Ok(())
        })();
        if result.is_err() { next = 5; }
        self.0.send_checks.lock().unwrap_or_else(|e| e.into_inner()).insert(ent.into(), clock().max(0) as u64 + next * 60_000);
        result
    }

    fn resend_pending(&self, app: &App, ent: &str, now: i64) -> Result<(), basewright_core::ApiErr> {
        let _one = self.0.settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state(ent);
        if !st.resend_pending || st.reconnect_needed || !self.signin_mode(ent) { return Ok(()); }
        let def = &app.contract["entities"][ent];
        let Some(options) = def["send"].as_object() else { return Ok(()) };
        if sending::Sender::ready(self.mail(), ent, options).is_err() { return Ok(()); }
        let raw = self.raw(ent).map_err(|e| (e.0, e.1, e.2, None))?.unwrap_or(Value::Null);
        let token = self.mail().signed_in(ent).map_err(|e| (500, "state_unreadable", e, None))?;
        let choices = m365::can_send_from(&raw, token.as_ref());
        sending::connection_up(app, ent)?;
        let tenant = self.mail().admin_tenant(&app.contract).map_err(|e| (500, "state_unreadable", e, None))?;
        let personal = self.mail().personal.as_ref().map(|store| store.accounts(&app.db, tenant.as_deref())).transpose()
            .map_err(|e| (e.0, e.1, e.2, None))?.unwrap_or_default();
        let settings = sending::Settings { send_from: self.admin_send_from(ent), ..sending::Settings::default() };
        sending::resend_refused(app, ent, now, &settings, |mailbox|
            choices.iter().any(|a| a.eq_ignore_ascii_case(mailbox))
                && !personal.iter().any(|a| a.address().eq_ignore_ascii_case(mailbox)))?;
        st.resend_pending = false;
        self.save_state(ent, &st).map_err(|e| (e.0, e.1, e.2, None))
    }

    fn admin_send_from(&self, entity: &str) -> Vec<String> {
        let raw = self.raw(entity).ok().flatten().unwrap_or(Value::Null);
        raw["send_from"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
    }

    /// One turn of the loop: every entity that is due and ready is run.
    pub(crate) fn tick(&self) -> bool {
        let report = |message: String| {
            self.job_error(message, basewright_core::unix_millis());
        };
        // A fresh server may be waiting for someone to set up its contract.
        if matches!(Path::new(&self.0.contract).try_exists(), Ok(false)) { return false; }
        let contract = match self.contract() {
            Ok(contract) => contract,
            Err(e) => { report(e.2); return true; }
        };
        let mut failed = false;
        if contract["entities"].as_object().is_some_and(|e| e.values().any(|d| connectors::sending::connector_of(d).is_some())) {
            self.0.jobs.lock().send_last_run = Some(basewright_core::unix_millis());
            match self.open() {
                Ok(app) => {
                    basewright_core::set_clock(&app.contract);
                    if let Err(e) = self.send_tick(&app, || basewright_core::unix_millis() as i64) {
                        report(format!("Email send worker: {}", e.2));
                        failed = true;
                    }
                }
                Err(_) => {
                    report("Email send worker: the database could not be opened".into());
                    failed = true;
                }
            }
        }
        if self.postgres() { return failed; }
        // Syncs have their own schedule. Record their errors without delaying the next tick.
        let now = basewright_core::unix_millis();
        for (ent, connector) in connectors::service::entities(&contract) {
            let raw = match self.raw(&ent) {
                Ok(r) => r,
                Err(e) => { report(format!("{} sync: {}", ent, e.2)); continue; }
            };
            if self.blocked(&ent, &connector, &raw).is_some() {
                self.alert_blocked_signin(&ent, &raw);
                continue;
            }
            if self.state(&ent).next_run.is_some_and(|t| t > now) {
                continue;
            }
            // a sync already running (sync now, ingest) is left to finish
            let _guard = match self.guard(&ent) {
                Ok(guard) => guard,
                Err(e) if e.1 == "sync_running" => continue,
                Err(e) => { report(format!("{} sync: {}", ent, e.2)); continue; }
            };
            if let Err(e) = self.run_held(&ent, &connector, &raw) {
                report(format!("{} sync: {}", ent, e.2));
            }
        }
        failed
    }
}

impl Host for Manager {
    fn jobs_status(&self, app: &App) -> Value {
        self.background_jobs(app)
    }

    fn stalled_since(&self) -> Option<u64> {
        self.0.jobs.lock().stalled_since
    }

    fn send_from(&self, entity: &str) -> Vec<String> {
        self.admin_send_from(entity)
    }

    fn personal_from(&self, app: &App, connector: &str, mailbox: &str, authority: &sending::SendAuthority) -> Result<bool, String> {
        if connector != m365::NAME { return Ok(false); }
        self.mail().personal_for(app, mailbox, authority).map(|id| id.is_some())
    }

    fn user_removed(&self, db: &basewright_core::Connection, user: &str) {
        if let Some(store) = &self.mail().personal {
            if let Err((_, _, message)) = store.user_removed(db, user) {
                eprintln!("{message}");
            }
        }
    }

    fn personal_sending(&self, app: &App, user: &str, admin: bool, method: &str, path: &[&str]) -> Result<Value, Refusal> {
        let unavailable = || (409, "unavailable", "This app has no Microsoft sending connector".into());
        let store = self.mail().personal.as_ref().filter(|_| app.contract["entities"].as_object().into_iter().flatten()
            .any(|(_, def)| sending::connector_of(def) == Some(m365::NAME)));
        let Some(store) = store else {
            return if method == "GET" && path.is_empty() { Ok(json!({"available": false})) } else { Err(unavailable()) };
        };
        let own = m365::personal::account_id(user);
        match (method, path) {
            ("GET", []) => {
                let tenant = self.mail().admin_tenant(&app.contract).map_err(|e| (500, "state_unreadable", e))?;
                let connection = store.connection(&app.db, &own, tenant.as_deref())?.map(|account| account.view(app));
                let mut status = json!({"available": true, "connection": connection});
                if admin {
                    status["connections"] = json!(store.accounts(&app.db, tenant.as_deref())?.iter().map(|account| account.view(app)).collect::<Vec<_>>());
                }
                Ok(status)
            }
            ("POST", ["connect"]) => store.begin(app, self.mail(), user),
            ("GET", ["connect"]) => store.poll(app, self.mail(), user),
            ("DELETE", [id]) if *id == own || admin => {
                store.disconnect(id)?;
                Ok(json!({"state": "disconnected"}))
            }
            ("DELETE", [_]) => Err((403, "forbidden", "You can only disconnect your own personal sending connection".into())),
            _ => Err((404, "not_found", "No such personal sending route".into())),
        }
    }

    fn call(&self, contract: &Value, action: &str, entity: Option<&str>, body: &Value) -> Result<Value, Refusal> {
        let connector = entity.and_then(|e| connectors::service::entities(contract).into_iter().find(|(n, _)| n == e).map(|(_, c)| c)).unwrap_or_default();
        match (action, entity) {
            ("status", _) => Ok(self.status(contract)),
            ("restart_jobs", None) => self.restart_jobs(),
            ("settings", Some(e)) => self.update(e, body),
            ("check", Some(e)) => self.check(e, &connector),
            ("sync", Some(e)) => self.sync_now(e, &connector),
            ("reread", Some(e)) => self.reread(e, body),
            ("connect", Some(e)) => self.connect(e, body.get("admin").and_then(|a| a.as_bool()).unwrap_or(false),
                connectors::sending::connector_of(&contract["entities"][e]) == Some(m365::NAME)),
            ("connect_state", Some(e)) => Ok(self.connect_state(e)),
            ("disconnect", Some(e)) => self.disconnect(e),
            ("mailboxes", Some(e)) if body["configured"] == true => {
                if connector == m365::NAME { self.configured_mailboxes(e) } else { Ok(json!({"choices": []})) }
            }
            ("mailboxes", Some(e)) => self.mailboxes(e, body.get("verify").and_then(|v| v.as_str())),
            _ => Err((400, "bad_request", "unknown connector action".into())),
        }
    }
}

/// For `basewright connector status|sync`: the manager and a contract read from disk.
pub fn local(rest: &[String]) -> Result<(Manager, Value), String> {
    let contract_path = crate::opt(rest, "--contract", "contract.yaml");
    let db = crate::database_target(rest, "basewright.db");
    let m = Manager::new(&contract_path, &db);
    let contract = m.contract().map_err(|e| e.2)?;
    Ok((m, contract))
}
