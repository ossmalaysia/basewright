//! Pushing records to Microsoft 365 calendars on Cloudflare. What to push and
//! how is the core's (`calendars`), the same as on the native server. This file
//! supplies the parts that differ here:
//! - web calls: the Worker's own `fetch`;
//! - settings and sign-ins: rows of `_connector_private`, secrets encrypted;
//! - what starts a run: the workspace's one alarm, soon after a record changed
//!   and every few minutes besides (time passes, and an event can be changed by hand).
//!
//! A run has a database handle and a contract of its own, so nothing of the
//! workspace is borrowed while Microsoft is awaited.
//!
//! No event is made twice. The core saves that a write is on its way before the
//! one request, and Cloudflare holds that request back until this is stored. If
//! the answer is lost, the event is looked up by its tag.
use crate::mail::{Private, Web as Fetcher, NO_KEY};
use crate::{open_db, Workspace};
use basewright_core::calendars::microsoft::{not_done, Failure, Flow, Microsoft, Vault, Web};
use basewright_core::calendars::service::{self, Ask, Desk, SignIn, Waiting};
use basewright_core::calendars::{self, Account, Outcome, Place, Remote, SettingsStore};
use basewright_core::connectors::graph::{self, Http, NoAnswer, Posted, Taken, Turn};
use basewright_core::{live, pause, unix_millis, ApiErr, App};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use worker::send::SendWrapper;
use worker::*;

/// The rows of `_connector_private` for the settings. No entity has such a name.
const PLACE: &str = ":calendars";
const TIMEOUT: Duration = Duration::from_secs(15);
/// Calls to the provider by one alarm. Cloudflare's free plan allows 50 web
/// requests in one run, and mail needs some too.
const CALLS: usize = 12;
/// Every record is looked at this often, whatever happened.
const EVERY_MS: u64 = 5 * 60_000;
/// From a change to the push: a few changes in a row are one run.
const SOON_MS: u64 = 3000;
const NEXT_MS: u64 = 1000;
const FAILED_MS: u64 = 60_000;

type Told = std::result::Result<Value, ApiErr>;

pub struct Calendars {
    store: SettingsStore,
    microsoft: Microsoft<Calls, Rows>,
    private: Rc<Private>,
    asked: RefCell<Option<Ask>>,
    told: RefCell<Option<(Ask, Told)>>,
    /// When to look at the records next (Unix milliseconds).
    due: Cell<u64>,
    /// The newest line of the audit log at the last look.
    seen: Cell<i64>,
    wake: Cell<bool>,
}

impl Calendars {
    /// `production`: this app is the one in use. Without it no calendar is written to.
    pub fn open(private: Rc<Private>, production: bool, setting: impl Fn(&str) -> Option<String>) -> std::result::Result<Calendars, String> {
        let mut at = json!({"signin_client_id": setting("BASEWRIGHT_CALENDAR_CLIENT_ID"), "signin_tenant": setting("BASEWRIGHT_CALENDAR_TENANT")});
        private.at_test_urls(&mut at);
        let rows = Rows { private: private.clone(), turn: Turn::default() };
        Ok(Calendars {
            store: SettingsStore::hosted(Box::new(Settings(SendWrapper::new(private.clone()))), production),
            microsoft: Microsoft::new(Calls, rows, graph::target_of(&at)?),
            private,
            asked: RefCell::default(),
            told: RefCell::default(),
            due: Cell::new(0),
            seen: Cell::new(0),
            wake: Cell::new(true),
        })
    }

    /// The service as the core's routes reach it.
    pub fn desk(calendars: &Rc<Calendars>) -> Arc<dyn Desk> {
        Arc::new(Counter(SendWrapper::new(calendars.clone())))
    }

    fn on(&self) -> bool {
        self.store.enabled().unwrap_or(false) && !pause::on(&self.private.db)
    }

    /// When the records are next compared with the calendars; None while nothing is switched on.
    pub fn next_due(&self) -> Option<u64> {
        self.on().then(|| self.due.get())
    }

    /// After a request or an alarm: did a record change? True when the alarm must be set again.
    pub fn look(&self) -> bool {
        let head = live::head(&self.private.db);
        if self.seen.replace(head) != head && self.on() {
            self.sooner(SOON_MS);
        }
        self.wake.take()
    }

    fn sooner(&self, wait: u64) {
        let at = unix_millis() + wait;
        if at < self.due.get() {
            self.due.set(at);
            self.wake.set(true);
        }
    }

    // ---- questions a request asks

    pub fn asked(&self) -> Option<Ask> {
        self.asked.take()
    }

    pub async fn answer(&self, workspace: &Workspace, ask: Ask) {
        let told = if ask.starts_sign_in() && !self.private.has_key() {
            Err((409, "no_secrets_key", NO_KEY.into(), None))
        } else {
            match app(workspace) {
                Some(app) => service::perform(&app, self, &ask).await,
                None => Err((500, "not_open", "The workspace is not open".into(), None)),
            }
        };
        // switched on, or given another calendar
        self.due.set(self.due.get().min(unix_millis() + NEXT_MS));
        self.wake.set(true);
        *self.told.borrow_mut() = Some((ask, told));
    }

    // ---- the alarm

    pub async fn tick(&self, workspace: &Workspace) {
        if !self.on() || self.due.get() > unix_millis() {
            return;
        }
        let Some(app) = app(workspace) else { return };
        // a change from here on is seen by `look`, and the records are compared again
        self.due.set(unix_millis() + EVERY_MS);
        self.seen.set(live::head(&self.private.db));
        let done = calendars::run_due(&app, &self.remote(), &self.store, || self.clock(), CALLS).await;
        let now = unix_millis();
        let next = match done {
            Ok(true) => now + NEXT_MS,
            Ok(false) => calendars::next_due(&app.db, now as i64).map_or(now + EVERY_MS, |at| (at as u64).min(now + EVERY_MS)),
            Err(e) => {
                // the message of a database fault may hold a record's words
                console_error!("basewright: calendar push could not finish ({})", e.1);
                now + FAILED_MS
            }
        };
        self.due.set(self.due.get().min(next));
    }
}

/// The app with a database handle of its own.
fn app(workspace: &Workspace) -> Option<App> {
    let server = workspace.server.borrow();
    let app = &server.as_ref()?.app;
    basewright_core::set_clock(&app.contract);
    Some(App { db: open_db(&workspace.state, &workspace.file_ops), contract: app.contract.clone(), contract_path: String::new(), throttle: Default::default(), files: None })
}

impl Waiting for Calendars {
    fn settings(&self) -> &SettingsStore {
        &self.store
    }
    fn remote(&self) -> impl Remote + '_ {
        &self.microsoft
    }
    async fn sign_in(&self, account: &Account, start: bool) -> Outcome<SignIn> {
        self.microsoft.sign_in(account, start).await
    }
    async fn remove_sign_in(&self, account: &Account) -> Outcome<()> {
        self.microsoft.remove_sign_in(account).await
    }
}

/// The core's side. What needs Microsoft is noted, refused, and given when the
/// request is run again.
struct Counter(SendWrapper<Rc<Calendars>>);

impl Desk for Counter {
    fn settings(&self) -> &SettingsStore {
        &self.0.store
    }
    fn clock(&self) -> i64 {
        unix_millis() as i64
    }
    fn answer(&self, _: &App, ask: Ask) -> Told {
        if let Some((_, told)) = self.0.told.take().filter(|(of, _)| of.is(&ask)) {
            return told;
        }
        *self.0.asked.borrow_mut() = Some(ask);
        Err((409, "asking_calendar", "Waiting for the calendar. Try again.".into(), None))
    }
}

struct Calls;

impl Web for Calls {
    fn http(&self) -> impl Http + '_ {
        Fetcher
    }
    async fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> std::result::Result<Posted, NoAnswer> {
        let method = match method {
            "GET" => Method::Get,
            "POST" => Method::Post,
            "PATCH" => Method::Patch,
            "DELETE" => Method::Delete,
            _ => return Err(NoAnswer::Refused("unknown method".into())),
        };
        let request = Fetcher::request(method, url, headers, body).map_err(|_| NoAnswer::Refused("the request could not be made".into()))?;
        // a Worker is not told whether a broken request had left
        Fetcher::ask(request, TIMEOUT).await.map_err(|_| NoAnswer::Unsure)
    }
}

struct Settings(SendWrapper<Rc<Private>>);

impl Place for Settings {
    fn read(&self) -> std::result::Result<Option<String>, ()> {
        self.0.find(PLACE, "settings")
    }
    fn write(&self, text: &str) -> std::result::Result<(), ()> {
        self.0.save(PLACE, "settings", text).map_err(|_| ())
    }
}

/// The sign-in of each account, and one in progress: the workspace may leave
/// memory between two looks at whether the person has signed in.
struct Rows {
    private: Rc<Private>,
    turn: Turn,
}

fn place(id: &str) -> String {
    format!("{PLACE}/{id}")
}

impl Vault for Rows {
    type Turn<'a> = Taken<'a>;

    async fn turn(&self, _: &str, _: bool) -> std::result::Result<Taken<'_>, Failure> {
        Ok(self.turn.take().await)
    }
    fn read(&self, id: &str) -> std::result::Result<Option<Value>, Failure> {
        // one kept with another key cannot be read: the person signs in again
        Ok(self.private.sealed_json(&place(id), "signin"))
    }
    fn save(&self, id: &str, sign_in: &Value) -> std::result::Result<(), Failure> {
        self.private.save_sealed(&place(id), "signin", &sign_in.to_string()).map_err(|_| not_done(true))
    }
    fn remove(&self, id: &str) -> std::result::Result<(), Failure> {
        self.private.forget(&place(id), "signin").map_err(|_| not_done(true))
    }
    fn flow(&self, id: &str) -> Option<Flow> {
        Flow::parse(&self.private.sealed_json(&place(id), "pending")?)
    }
    fn save_flow(&self, id: &str, flow: &Flow) -> std::result::Result<(), Failure> {
        self.private.save_sealed(&place(id), "pending", &flow.value().to_string()).map_err(|_| not_done(true))
    }
    fn remove_flow(&self, id: &str) {
        let _ = self.private.forget(&place(id), "pending");
    }
}
