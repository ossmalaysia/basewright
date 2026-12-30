//! Reading and sending mail on Cloudflare. What to read or send and how is the
//! core's (`connectors::graph`, `connectors::manage`, `connectors::sending`),
//! the same as on the native server. This file supplies the parts that differ here:
//! - web calls and waiting: the Worker's own `fetch` and timers;
//! - private settings: rows of `_connector_private`, secrets encrypted (`seal`);
//! - attachments: each is stored in R2 as soon as its mail is saved;
//! - what starts a run: the workspace's one alarm. It reads one page, saves
//!   the position and sets itself again, so a long first sync is many short steps.
//!   Emails that are due leave before it.
//!
//! Nothing of the workspace is borrowed while a web call is awaited: people
//! go on working in the app meanwhile.
//!
//! No email is sent twice. The queue saves its claim before the one POST, and
//! Cloudflare holds an outgoing request back until what was written before it
//! is stored. An object that stops in between finds the claim when it starts
//! again, and looks in Sent Items instead of sending.
use crate::{FileOp, Workspace, FETCH_ROUNDS, FILES_BINDING};
use basewright_core::connectors::graph::{self as m365, send, Answer, Client, GErr, Http, NoAnswer, Poll, Posted, Sink, Store};
use basewright_core::connectors::manage::{self, Facts, SignIn, Source, State};
use basewright_core::connectors::sending::{self, Delivery, Ended, Job, Lookup, Message, SendOutcome, Sender};
use basewright_core::connectors::service::{self, Host};
use basewright_core::connectors::{self, Applier, Change, PagePlan, Report};
use basewright_core::db::{Db, OptionalExtension};
use basewright_core::remote_access::Refusal;
use basewright_core::{params, pause, unix_millis, App};
use futures_util::StreamExt;
use seal::Key;
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use worker::send::SendWrapper;
use worker::*;

pub mod seal;

const DDL: &str = "CREATE TABLE IF NOT EXISTS _connector_private (entity TEXT NOT NULL, kind TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (entity, kind));";
/// Mails read by one alarm: a step short enough for the limits of one Worker run.
const PAGE: usize = 10;
/// At most this many pages in one run; the rest waits for the next.
const MAX_PAGES: usize = 500;
/// The attachments of one mail kept in all. A mail is held in memory several
/// times over while it is saved, and a Worker has 128 MB for everything.
const MAIL_MAX: u64 = 12 * 1024 * 1024;
/// The largest answer read (an attachment comes as base64, a third larger).
const ANSWER_MAX: usize = 18 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);
pub const NO_KEY: &str = "This app has no key to protect a Microsoft 365 sign-in with. Add a secret named BASEWRIGHT_SECRETS_KEY (32 characters or more) to the Worker, then try again.";
/// Emails sent (or looked for) by one alarm, and for how long; the rest waits for the next.
const SENDS: usize = 20;
const SEND_MS: u64 = 60_000;
/// The attachments of one email in all. Graph takes no request this large; past it the memory is at risk.
const SEND_MAX: usize = 8 * 1024 * 1024;
/// How long the queue rests when it could not do what was due.
const REST_MS: u64 = 30_000;
/// Emails that could not be put back in the queue are tried again after this pause.
const RESEND_AGAIN_MS: u64 = 5 * 60_000;

pub struct Web;

impl Web {
    async fn send(method: Method, url: &str, headers: &[(&str, &str)], body: Option<String>) -> std::result::Result<Answer, String> {
        // the address may hold a mailbox: it is never part of the words
        let request = Web::request(method, url, headers, body.as_deref()).map_err(|_| "no connection")?;
        Web::ask(request, TIMEOUT).await.map(|p| p.answer)
    }

    pub fn request(method: Method, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> Result<Request> {
        let set = Headers::new();
        for (k, v) in headers {
            set.set(k, v)?;
        }
        let mut init = RequestInit::new();
        init.with_method(method).with_headers(set).with_redirect(RequestRedirect::Manual).with_body(body.map(wasm_bindgen::JsValue::from_str));
        Request::new_with_init(url, &init)
    }

    pub async fn ask(request: Request, timeout: Duration) -> std::result::Result<Posted, String> {
        let stop = AbortController::default();
        let signal = stop.signal();
        let work = std::pin::pin!(async {
            let mut answer = Fetch::Request(request).send_with_signal(&signal).await.map_err(|_| "no connection".to_string())?;
            let header = |name: &str| answer.headers().get(name).ok().flatten();
            let retry_after = header("Retry-After").and_then(|v| retry_after(v.trim()));
            let authenticate = header("WWW-Authenticate");
            Ok(Posted { answer: Answer { status: answer.status_code(), retry_after, body: read(&mut answer).await }, authenticate })
        });
        match futures_util::future::select(work, std::pin::pin!(Delay::from(timeout))).await {
            futures_util::future::Either::Left((answer, _)) => answer,
            futures_util::future::Either::Right(_) => {
                stop.abort();
                Err("timed out".into())
            }
        }
    }
}

/// Seconds, or a date.
fn retry_after(text: &str) -> Option<Duration> {
    if let Ok(seconds) = text.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let at = js_sys::Date::parse(text);
    at.is_finite().then(|| Duration::from_millis((at as u64).saturating_sub(unix_millis())))
}

async fn read(answer: &mut Response) -> std::result::Result<Vec<u8>, GErr> {
    let too_large = || GErr::Status(200, "responseTooLarge".into());
    let length = answer.headers().get("Content-Length").ok().flatten().and_then(|v| v.trim().parse::<usize>().ok());
    if length.is_some_and(|n| n > ANSWER_MAX) {
        return Err(too_large());
    }
    let mut out = Vec::with_capacity(length.unwrap_or(0));
    // an answer without a body has no stream
    let Ok(mut body) = answer.stream() else { return Ok(out) };
    while let Some(part) = body.next().await {
        let part = part.map_err(|_| GErr::Network("the connection broke".into()))?;
        if out.len() + part.len() > ANSWER_MAX {
            return Err(too_large());
        }
        out.extend_from_slice(&part);
    }
    Ok(out)
}

impl Http for Web {
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> std::result::Result<Answer, String> {
        Web::send(Method::Get, url, headers, None).await
    }
    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> std::result::Result<Answer, String> {
        let body = form.iter().map(|(k, v)| format!("{}={}", k, basewright_core::path_encode(v))).collect::<Vec<_>>().join("&");
        Web::send(Method::Post, url, &[("Content-Type", "application/x-www-form-urlencoded")], Some(body)).await
    }
    async fn post_mail(&self, url: &str, token: &str, content_type: &str, body: &str) -> std::result::Result<Posted, NoAnswer> {
        let bearer = format!("Bearer {token}");
        let request = Web::request(Method::Post, url, &[("Authorization", &bearer), ("Content-Type", content_type)], Some(body))
            .map_err(|_| NoAnswer::Refused("the request could not be made".into()))?;
        // a Worker is not told whether a broken request had left
        Web::ask(request, TIMEOUT).await.map_err(|_| NoAnswer::Unsure)
    }
    async fn sleep(&self, time: Duration) {
        Delay::from(time).await
    }
}

/// The private rows of each connector entity:
/// - `settings`: as the native server's file, without the client secret;
/// - `secret`, `signin`, `pending`: the client secret, the sign-in, and one in
///   progress, encrypted;
/// - `state`: the last run and totals.
pub struct Private {
    pub db: Rc<Db>,
    key: Option<Key>,
    /// Where the sign-in service and Graph are, for tests on this machine only.
    urls: [(&'static str, Option<String>); 2],
}

impl Private {
    pub fn open(db: Rc<Db>, setting: impl Fn(&str) -> Option<String>) -> std::result::Result<Private, String> {
        db.execute_batch(DDL).map_err(|e| e.to_string())?;
        let key = secrets_key(&setting);
        let local = |name: &str| setting(name).filter(|url| url.starts_with("http://127.0.0.1:"));
        let urls = [("login_url", local("BASEWRIGHT_TEST_LOGIN_URL")), ("graph_url", local("BASEWRIGHT_TEST_GRAPH_URL"))];
        Ok(Private { db, key, urls })
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// As `row`, telling a fault from a row that is not there.
    pub fn find(&self, ent: &str, kind: &str) -> std::result::Result<Option<String>, ()> {
        self.db.query_row("SELECT value FROM _connector_private WHERE entity = ?1 AND kind = ?2", params![ent, kind], |r| r.get::<_, String>(0)).optional().map_err(|_| ())
    }

    fn row(&self, ent: &str, kind: &str) -> Option<String> {
        self.db.query_row("SELECT value FROM _connector_private WHERE entity = ?1 AND kind = ?2", params![ent, kind], |r| r.get::<_, String>(0)).ok()
    }

    pub fn save(&self, ent: &str, kind: &str, value: &str) -> std::result::Result<(), String> {
        self.db
            .execute("INSERT INTO _connector_private (entity, kind, value) VALUES (?1, ?2, ?3) ON CONFLICT (entity, kind) DO UPDATE SET value = ?3", params![ent, kind, value])
            .map(|_| ())
            .map_err(|_| "cannot save the connector's private data".into())
    }

    pub fn forget(&self, ent: &str, kind: &str) -> std::result::Result<(), String> {
        self.db.execute("DELETE FROM _connector_private WHERE entity = ?1 AND kind = ?2", params![ent, kind]).map(|_| ()).map_err(|_| "cannot change the connector's private data".into())
    }

    pub fn save_sealed(&self, ent: &str, kind: &str, text: &str) -> std::result::Result<(), String> {
        let sealed = self.key.as_ref().ok_or(NO_KEY)?.seal(&format!("{}/{}", ent, kind), text).ok_or("cannot protect the connector's secret")?;
        self.save(ent, kind, &sealed)
    }

    /// None when there is none, or it was kept with another key: a person signs in again.
    fn sealed(&self, ent: &str, kind: &str) -> Option<String> {
        self.key.as_ref()?.open(&format!("{}/{}", ent, kind), &self.row(ent, kind)?)
    }

    pub fn sealed_json(&self, ent: &str, kind: &str) -> Option<Value> {
        serde_json::from_str(&self.sealed(ent, kind)?).ok()
    }

    fn settings(&self, ent: &str) -> Option<Value> {
        let mut raw: Value = serde_json::from_str(&self.row(ent, "settings")?).ok().filter(Value::is_object)?;
        if let Some(secret) = self.sealed(ent, "secret") {
            raw["client_secret"] = json!(secret);
        }
        self.at_test_urls(&mut raw);
        Some(raw)
    }

    pub fn at_test_urls(&self, raw: &mut Value) {
        for (k, url) in &self.urls {
            if let Some(url) = url {
                raw[*k] = json!(url);
            }
        }
    }

    fn save_settings(&self, ent: &str, mut raw: Value) -> std::result::Result<(), Refusal> {
        let failed = |e: String| if e == NO_KEY { (409, "no_secrets_key", e) } else { (500, "state_unwritable", e) };
        let fields = raw.as_object_mut().ok_or_else(|| failed("the connector settings are not readable".into()))?;
        if let Some(secret) = fields.remove("client_secret").as_ref().and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.save_sealed(ent, "secret", secret).map_err(failed)?;
        }
        for (k, _) in &self.urls {
            fields.remove(*k);
        }
        self.save(ent, "settings", &raw.to_string()).map_err(failed)
    }

    fn state(&self, ent: &str) -> State {
        self.row(ent, "state").and_then(|v| serde_json::from_str(&v).ok()).map(|v| State::parse(&v)).unwrap_or_default()
    }

    fn save_state(&self, ent: &str, st: &State) -> std::result::Result<(), Refusal> {
        self.save(ent, "state", &st.value().to_string()).map_err(|e| (500, "state_unwritable", e))
    }

    fn token(&self, ent: &str) -> Option<Value> {
        self.sealed_json(ent, "signin")
    }

    fn pending(&self, ent: &str) -> Option<Pending> {
        self.sealed_json(ent, "pending").and_then(|v| Pending::parse(&v))
    }
}

/// The private rows, as the mail client asks for them.
struct Kept(Rc<Private>);

impl Store for Kept {
    fn raw(&self, entity: &str) -> std::result::Result<Value, String> {
        self.0.settings(entity).ok_or_else(|| format!("{} is not set up yet", entity))
    }
    fn signed_in(&self, entity: &str) -> std::result::Result<Option<Value>, String> {
        Ok(self.0.token(entity))
    }
    fn store_sign_in(&self, entity: &str, v: &Value) -> std::result::Result<(), String> {
        self.0.save_sealed(entity, "signin", &v.to_string())
    }
    fn remove_sign_in(&self, entity: &str) -> std::result::Result<(), String> {
        self.0.forget(entity, "signin")
    }
}

/// A sign-in in progress. It is kept in the database: the workspace may leave
/// memory between two looks at whether the person has signed in.
struct Pending {
    device_code: String,
    next_poll: u64,
    shown: SignIn,
}

impl Pending {
    fn value(&self) -> Value {
        let s = &self.shown;
        json!({"device_code": self.device_code, "next_poll": self.next_poll, "state": s.state, "user_code": s.user_code, "verification_uri": s.verification_uri,
            "expires_at": s.expires_at, "interval": s.interval, "admin": s.admin, "sends": s.sends, "message": s.message})
    }

    fn parse(v: &Value) -> Option<Pending> {
        let text = |k: &str| v[k].as_str().map(String::from);
        Some(Pending {
            device_code: text("device_code")?,
            next_poll: v["next_poll"].as_u64()?,
            shown: SignIn {
                state: if v["state"] == "waiting" { "waiting" } else { "failed" },
                user_code: text("user_code")?,
                verification_uri: text("verification_uri")?,
                expires_at: v["expires_at"].as_u64()?,
                interval: v["interval"].as_u64()?,
                admin: v["admin"] == true,
                sends: v["sends"] == true,
                message: text("message"),
                account: None,
                generation: 0,
            },
        })
    }

    fn waiting(&self) -> bool {
        self.shown.state == "waiting"
    }
}

/// Something only the mail service can answer.
#[derive(Clone, PartialEq)]
pub struct Ask {
    action: String,
    entity: String,
    edef: Value,
    body: Value,
}

type Told = std::result::Result<Value, Refusal>;

/// The connector service of one workspace.
pub struct Mail {
    client: Client<Web, Kept>,
    running: RefCell<Option<String>>,
    /// Runs with pages still to read: when each began, its pages and counts so
    /// far. Only for the numbers shown: losing it loses no mail.
    runs: RefCell<HashMap<String, (u64, usize, Report)>>,
    asked: RefCell<Option<Ask>>,
    told: RefCell<Option<(Ask, Told)>>,
    /// The alarm must be set again: a due time changed.
    wake: Cell<bool>,
    delivery: Delivery,
    /// The queue rests until then (Unix milliseconds): what was due could not be done.
    rest: Cell<u64>,
}

impl Mail {
    /// `file_max`: the largest attachment kept, in bytes; 0 when there is nowhere to keep one.
    pub fn open(private: Rc<Private>, file_max: u64, setting: impl Fn(&str) -> Option<String>) -> std::result::Result<Mail, String> {
        let mut client = Client::new(Web, Kept(private));
        client.page = PAGE;
        client.attachment_max = client.attachment_max.min(file_max);
        client.mail_max = MAIL_MAX;
        // the next alarm is a better place to wait than this one
        client.max_wait = Duration::from_secs(10);
        client.tries = 3;
        let delivery = Delivery {
            production: setting("BASEWRIGHT_PRODUCTION").is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")),
            redirect: setting("BASEWRIGHT_SEND_REDIRECT"),
        };
        Ok(Mail { client, delivery, rest: Cell::new(0), running: RefCell::default(), runs: RefCell::default(), asked: RefCell::default(), told: RefCell::default(), wake: Cell::new(true) })
    }

    /// The service as the core's routes reach it.
    pub fn host(mail: &Rc<Mail>) -> Arc<dyn Host> {
        Arc::new(Desk(SendWrapper::new(mail.clone())))
    }

    fn private(&self) -> &Private {
        &self.client.store.0
    }

    /// Is this the app in use, whose events may reach people? Not one whose
    /// emails all go to a test address.
    pub fn in_use(&self) -> bool {
        self.delivery.production && self.delivery.redirect.as_ref().is_none_or(|to| to.trim().is_empty())
    }

    pub fn take_wake(&self) -> bool {
        self.wake.take()
    }

    fn blocked(&self, ent: &str, raw: Option<&Value>) -> Option<String> {
        manage::blocked(raw, self.private().token(ent).is_some(), self.private().state(ent).reconnect_needed)
    }

    /// When mail next needs the alarm: a sync that is due, or a look at whether someone has signed in.
    pub fn next_due(&self, contract: &Value) -> Option<u64> {
        if pause::on(&self.private().db) {
            return None;
        }
        let queue = sending::next_due(&self.private().db).map(|at| at.max(self.rest.get()));
        connected_entities(contract).filter_map(|ent| {
            let poll = self.private().pending(&ent).filter(Pending::waiting).map(|p| p.next_poll);
            let due = if manage::send_only(&contract["entities"][&ent]) {
                self.keeps_sign_in(&ent) || self.sends_again(&ent)
            } else {
                self.blocked(&ent, self.private().settings(&ent).as_ref()).is_none()
            };
            poll.into_iter().chain(due.then(|| self.private().state(&ent).next_run.unwrap_or(0))).min()
        }).chain(queue).min()
    }

    // ---- questions a request asks

    /// What the last request asked of the mail service, if it was refused for it.
    pub fn asked(&self) -> Option<Ask> {
        self.asked.take()
    }

    /// The answer, for the same request run again.
    pub fn give(&self, ask: Ask, told: Told) {
        *self.told.borrow_mut() = Some((ask, told));
    }

    pub async fn answer(&self, ask: &Ask) -> Told {
        let ent = ask.entity.as_str();
        let raw = self.private().settings(ent);
        match ask.action.as_str() {
            "settings" => self.update(ent, &ask.edef, raw, &ask.body).await,
            "connect" => self.connect(ent, raw, ask.body["admin"] == true, sends(&ask.edef)).await,
            "check" => Ok(manage::check(&self.client, ent, &manage::secrets(raw.as_ref(), self.private().token(ent).as_ref())).await),
            _ => {
                let mut raw = raw.unwrap_or_else(|| json!({}));
                self.private().at_test_urls(&mut raw);
                manage::mailboxes(&self.client, ent, &raw, ask.body["verify"].as_str()).await
            }
        }
    }

    async fn update(&self, ent: &str, edef: &Value, previous: Option<Value>, body: &Value) -> Told {
        let mut raw = Value::Object(manage::merge_settings(previous.as_ref(), body)?);
        self.private().at_test_urls(&mut raw);
        let Value::Object(mut raw) = raw else { unreachable!() };
        if let Some(list) = body["mailboxes"].as_array() {
            let sign_in = self.private().token(ent);
            manage::choose_mailboxes(&self.client, ent, edef, &mut raw, list).await?;
            if self.private().settings(ent) != previous || manage::sign_in_id(sign_in.as_ref()) != manage::sign_in_id(self.private().token(ent).as_ref()) {
                return Err((409, "conflict", "The connector changed while the mailboxes were checked. Try again.".into()));
            }
        }
        let raw = Value::Object(raw);
        manage::check_senders(edef, &raw, self.private().token(ent).as_ref())?;
        let mut st = self.private().state(ent);
        let changed = manage::left_sign_in(&mut st, Some(&raw), manage::send_only(edef));
        self.private().save_settings(ent, raw)?;
        if changed {
            self.private().save_state(ent, &st)?;
        }
        self.run_soon(ent)?;
        // the caller gives the new status
        Ok(Value::Null)
    }

    fn run_soon(&self, ent: &str) -> std::result::Result<(), Refusal> {
        let mut st = self.private().state(ent);
        st.next_run = Some(unix_millis());
        self.wake.set(true);
        self.private().save_state(ent, &st)
    }

    /// Starts a sign-in, or gives the one still waiting.
    async fn connect(&self, ent: &str, raw: Option<Value>, admin: bool, sends: bool) -> Told {
        if self.private().key.is_none() {
            return Err((409, "no_secrets_key", NO_KEY.into()));
        }
        let mut raw = raw.unwrap_or_else(|| json!({}));
        self.private().at_test_urls(&mut raw);
        let target = m365::target_of(&raw).map_err(|e| (409, "no_client_id", e))?;
        if let Some(p) = self.private().pending(ent).filter(|p| p.waiting() && p.shown.expires_at > unix_millis() && p.shown.admin == admin && p.shown.sends == sends) {
            return Ok(p.shown.view());
        }
        let code = m365::device_start(&Web, &target, &manage::scopes(admin, sends)).await.map_err(|e| (502, "signin_failed", e))?;
        let now = unix_millis();
        let pending = Pending {
            device_code: code.device_code,
            next_poll: now + code.interval * 1000,
            shown: SignIn {
                state: "waiting",
                user_code: code.user_code,
                verification_uri: code.verification_uri,
                expires_at: now + code.expires_in * 1000,
                interval: code.interval,
                admin,
                sends,
                message: None,
                account: None,
                generation: 0,
            },
        };
        self.private().save_sealed(ent, "pending", &pending.value().to_string()).map_err(|e| (500, "state_unwritable", e))?;
        self.wake.set(true);
        Ok(pending.shown.view())
    }

    // ---- the alarm

    /// One step: the sign-ins to look at, the emails to send, then one page of the mail that has waited longest.
    pub async fn tick(&self, workspace: &Workspace) {
        if pause::on(&self.private().db) { return }
        let Some(contract) = workspace.server.borrow().as_ref().map(|s| s.app.contract.clone()) else { return };
        let now = unix_millis();
        for ent in connected_entities(&contract) {
            if let Some(p) = self.private().pending(&ent).filter(|p| p.waiting() && p.next_poll <= now) {
                self.look(&ent, &contract, p).await;
            }
        }
        if let Err(e) = self.send_due(workspace, &contract).await {
            console_error!("basewright: sending email: {}", e);
            self.rest.set(unix_millis() + REST_MS);
        }
        // it may have been paused while the emails went out
        if pause::on(&self.private().db) { return }
        let mut due = vec![];
        for ent in mail_entities(&contract) {
            let raw = self.private().settings(&ent);
            if self.blocked(&ent, raw.as_ref()).is_some() {
                self.runs.borrow_mut().remove(&ent);
                self.tell_blocked(&ent, raw.as_ref(), &contract);
                continue;
            }
            let next = self.private().state(&ent).next_run.unwrap_or(0);
            if next <= now {
                due.push((next, ent));
            }
        }
        let Some((_, ent)) = due.into_iter().min() else { return };
        *self.running.borrow_mut() = Some(ent.clone());
        if let Err(e) = self.page(workspace, &ent, &contract).await {
            console_error!("basewright: {} sync: {}", ent, e.2);
        }
        *self.running.borrow_mut() = None;
    }

    /// Looks once whether the person has signed in.
    async fn look(&self, ent: &str, contract: &Value, mut p: Pending) {
        let mut raw = self.private().settings(ent).unwrap_or_else(|| json!({}));
        self.private().at_test_urls(&mut raw);
        let poll = match m365::target_of(&raw) {
            Err(e) => Poll::Failed(e),
            Ok(_) if unix_millis() > p.shown.expires_at => Poll::Expired,
            Ok(target) => {
                let poll = m365::device_poll(&Web, &target, &p.device_code).await;
                if let Poll::Done { refresh_token, access_token, scopes, tid } = &poll {
                    let (name, address) = self.client.account(&target, access_token).await.unwrap_or_default();
                    // cancelled or started again while Microsoft was asked
                    if self.changed(ent, &p) { return }
                    let account = json!({"name": name, "address": address});
                    let saved = manage::sign_in_record(self.private().token(ent).as_ref(), refresh_token, scopes, &account, tid.as_deref());
                    if let Err(e) = self.signed_in(ent, contract, &saved) {
                        self.end(ent, p, format!("Signed in, but it could not be saved: {}.", e.2));
                    }
                    return;
                }
                poll
            }
        };
        if self.changed(ent, &p) { return }
        match poll {
            Poll::Expired => return self.end(ent, p, manage::CODE_EXPIRED.into()),
            Poll::Declined => return self.end(ent, p, manage::DECLINED.into()),
            Poll::Failed(w) => return self.end(ent, p, format!("Sign-in failed: {}.", w)),
            Poll::SlowDown => p.shown.interval += 5,
            _ => {}
        }
        p.next_poll = unix_millis() + p.shown.interval * 1000;
        if let Err(e) = self.private().save_sealed(ent, "pending", &p.value().to_string()) {
            console_error!("basewright: {} sign-in: {}", ent, e);
        }
    }

    fn changed(&self, ent: &str, p: &Pending) -> bool {
        self.private().pending(ent).is_none_or(|now| !now.waiting() || now.device_code != p.device_code)
    }

    fn end(&self, ent: &str, mut p: Pending, message: String) {
        p.shown.state = "failed";
        p.shown.message = Some(message);
        if let Err(e) = self.private().save_sealed(ent, "pending", &p.value().to_string()) {
            console_error!("basewright: {} sign-in: {}", ent, e);
        }
    }

    fn signed_in(&self, ent: &str, contract: &Value, saved: &Value) -> std::result::Result<(), Refusal> {
        let failed = |e: String| (500, "state_unwritable", e);
        self.client.save_sign_in(ent, saved).map_err(failed)?;
        // from now on this entity reads with the sign-in
        let mut raw = self.private().settings(ent).unwrap_or_else(|| json!({}));
        raw["auth"] = json!("signin");
        self.private().save_settings(ent, raw)?;
        let mut st = self.private().state(ent);
        st.reconnect_needed = false;
        if manage::send_only(&contract["entities"][ent]) {
            st.last_error = None;
            st.resend_pending = true;
        }
        self.private().save_state(ent, &st)?;
        self.run_soon(ent)?;
        self.private().forget(ent, "pending").map_err(failed)
    }

    // ---- sending

    /// Is there a sign-in to look after between emails?
    fn keeps_sign_in(&self, ent: &str) -> bool {
        self.private().settings(ent).is_some_and(|raw| m365::auth_mode(&raw) == "signin") && self.private().token(ent).is_some()
    }

    /// Are there emails to send again with an app registration, now that it can send?
    fn sends_again(&self, ent: &str) -> bool {
        !manage::uses_sign_in(self.private().settings(ent).as_ref()) && self.private().state(ent).resend_pending && self.client.send_settings(ent).is_ok()
    }

    /// Runs one step of the core with the app, as the host it may ask, then
    /// stores the files it made.
    async fn with_app<T>(&self, workspace: &Workspace, step: impl FnOnce(&App) -> std::result::Result<T, basewright_core::ApiErr>) -> std::result::Result<T, String> {
        let (done, ops) = {
            let server = workspace.server.borrow();
            let server = server.as_ref().ok_or("the workspace is not open")?;
            basewright_core::set_clock(&server.app.contract);
            service::set_host(server.connectors.clone());
            let done = step(&server.app);
            service::set_host(None);
            // taken before anything is awaited, as in `Keep::take`
            (done, std::mem::take(&mut *workspace.file_ops.borrow_mut()))
        };
        if let (false, Ok(bucket)) = (ops.is_empty(), workspace.env.bucket(FILES_BINDING)) {
            if let Some(e) = workspace.apply_file_ops(&bucket, ops, vec![]).await {
                console_error!("basewright: a file made after sending an email was not stored: {}", e);
            }
        }
        done.map_err(|e| e.2)
    }

    /// Looks at the sign-ins that are due, then sends what is waiting.
    async fn send_due(&self, workspace: &Workspace, contract: &Value) -> std::result::Result<(), String> {
        for ent in connected_entities(contract).filter(|ent| manage::send_only(&contract["entities"][ent])) {
            let keeps = self.keeps_sign_in(&ent);
            if keeps && self.private().state(&ent).next_run.unwrap_or(0) <= unix_millis() {
                self.check_sign_in(workspace, &ent, false).await?;
            }
            let mut st = self.private().state(&ent);
            let raw = self.private().settings(&ent);
            if !keeps {
                // switched to an app registration before a change of settings noted it
                manage::left_sign_in(&mut st, raw.as_ref(), true);
                if !st.resend_pending || manage::uses_sign_in(raw.as_ref()) {
                    continue;
                }
                // nothing else moves this on, so a failure waits its turn
                st.next_run = Some(unix_millis() + RESEND_AGAIN_MS);
                self.private().save_state(&ent, &st).map_err(|e| e.2)?;
            }
            if !st.resend_pending || st.reconnect_needed || self.client.send_settings(&ent).is_err() {
                continue;
            }
            let token = self.private().token(&ent);
            // tried again on the next alarm, and not in the way of the queue
            if let Err(e) = self.with_app(workspace, |app| manage::resend(app, &ent, raw.as_ref(), token.as_ref(), &[], unix_millis() as i64)).await {
                console_error!("basewright: sending again: {}", e);
                continue;
            }
            st.resend_pending = false;
            self.private().save_state(&ent, &st).map_err(|e| e.2)?;
        }
        let due = || sending::next_due(&self.private().db).is_some_and(|at| at <= unix_millis());
        if self.rest.get() > unix_millis() || !due() {
            return Ok(());
        }
        let start = unix_millis();
        for _ in 0..SENDS {
            let job = self.with_app(workspace, |app| sending::take(app, &self.delivery, unix_millis() as i64, |ent| self.send_facts(contract, ent))).await;
            // files that the record's move after a send needs: there for its next try
            let wanted = std::mem::take(&mut workspace.fetched.borrow_mut().wanted);
            workspace.fetch_into_memory(wanted).await;
            match job? {
                None => {
                    // nothing could be done, yet something is due: never in a circle
                    if due() { self.rest.set(unix_millis() + REST_MS); }
                    return Ok(());
                }
                Some(Job::Look { claim, mailbox, tag, since }) => {
                    let found = self.client.find_sent(claim.entity(), &mailbox, &tag, &since).await;
                    self.with_app(workspace, |app| sending::looked(app, claim, found, unix_millis() as i64)).await?;
                }
                Some(Job::Send(claim)) => {
                    let ended = self.send(workspace, &claim).await?;
                    if let Some(ent) = self.with_app(workspace, |app| sending::settle(app, claim, ended, unix_millis() as i64)).await? {
                        if manage::send_only(&contract["entities"][&ent]) && self.keeps_sign_in(&ent) {
                            self.check_sign_in(workspace, &ent, true).await?;
                        }
                    }
                }
            }
            if unix_millis() > start + SEND_MS { break; }
        }
        Ok(())
    }

    async fn send(&self, workspace: &Workspace, claim: &sending::Claim) -> std::result::Result<Ended, String> {
        let mut round = 0;
        let ready = loop {
            let ready = self.with_app(workspace, |app| sending::prepare(app, claim, &self.delivery, unix_millis() as i64)).await?;
            let _ = basewright_core::files::take_fetch_refused();
            let wanted = std::mem::take(&mut workspace.fetched.borrow_mut().wanted);
            round += 1;
            if wanted.is_empty() || round > FETCH_ROUNDS { break ready; }
            // an attachment: fetch it and build the email again
            workspace.fetch_into_memory(wanted).await;
        };
        // the email holds its own copies
        *workspace.fetched.borrow_mut() = Default::default();
        let ready = match ready {
            Ok(ready) => ready,
            Err(ended) => return Ok(ended),
        };
        let outcome = if ready.message.attachments.iter().map(|a| a.bytes.len()).sum::<usize>() > SEND_MAX {
            send::refused(format!("The attachments are larger than {} MB together", SEND_MAX / 1024 / 1024))
        } else {
            self.client.send_mail(claim.entity(), &ready.message, ready.employee_thread_required).await
        };
        Ok(Ended::of(&ready, outcome))
    }

    fn send_facts(&self, contract: &Value, ent: &str) -> sending::Settings {
        let raw = self.private().settings(ent);
        let signin_managed = manage::send_only(&contract["entities"][ent]) && self.keeps_sign_in(ent);
        sending::Settings {
            send_from: manage::send_from(raw.as_ref()),
            secrets: manage::secrets(raw.as_ref(), self.private().token(ent).as_ref()),
            signin_managed,
            reconnect_needed: signin_managed && self.private().state(ent).reconnect_needed,
        }
    }

    /// Asks Microsoft whether the sign-in of an entity that only sends still works.
    async fn check_sign_in(&self, workspace: &Workspace, ent: &str, refused_send: bool) -> std::result::Result<(), String> {
        let Some(token) = self.private().token(ent) else { return Ok(()) };
        let answer = self.client.check_sign_in(ent, &token).await;
        let now = self.private().token(ent);
        // disconnected, or signed in again, while Microsoft was asked
        if !self.keeps_sign_in(ent) || manage::sign_in_id(Some(&token)) != manage::sign_in_id(now.as_ref()) {
            return Ok(());
        }
        let mut st = self.private().state(ent);
        let secrets = manage::secrets(self.private().settings(ent).as_ref(), now.as_ref());
        st.next_run = Some(unix_millis() + manage::send_check_minutes(&answer) * 60_000);
        self.with_app(workspace, |app| {
            let change = manage::note_send_check(&mut st, &app.contract, ent, now.as_ref(), &secrets, &answer, refused_send);
            self.private().save_state(ent, &st).map_err(|e| (e.0, e.1, e.2, None))?;
            change.tell(app, ent)
        }).await
    }

    fn tell_blocked(&self, ent: &str, raw: Option<&Value>, contract: &Value) {
        let mut st = self.private().state(ent);
        let token = self.private().token(ent);
        let source = Source { entity: ent, raw, token: token.as_ref(), contract, sends: !manage::send_from(raw).is_empty() };
        let Some((since, (kind, title, body))) = source.blocked_alert(&mut st, unix_millis()) else { return };
        if self.private().save_state(ent, &st).is_ok() {
            manage::notify(&self.private().db, ent, kind, &basewright_core::iso(since), &title, &body);
        }
    }

    /// Reads one page. The run is over when nothing more is waiting: only then
    /// is it noted how it went.
    async fn page(&self, workspace: &Workspace, ent: &str, contract: &Value) -> std::result::Result<(), Refusal> {
        let (started, pages, mut report) = self.runs.borrow_mut().remove(ent).unwrap_or_else(|| (unix_millis(), 0, Report::default()));
        let sign_in = self.private().token(ent);
        let read = self.read(workspace, ent, contract, &mut report).await;
        let token = self.private().token(ent);
        if manage::sign_in_id(sign_in.as_ref()) != manage::sign_in_id(token.as_ref()) {
            return Ok(());
        }
        if read == Ok(true) && pages + 1 < MAX_PAGES {
            // still due: the alarm is set again at once
            self.runs.borrow_mut().insert(ent.to_string(), (started, pages + 1, report));
            return Ok(());
        }
        let raw = self.private().settings(ent);
        let mut st = self.private().state(ent);
        let db = &self.private().db;
        let source = Source { entity: ent, raw: raw.as_ref(), token: token.as_ref(), contract, sends: !manage::send_from(raw.as_ref()).is_empty() };
        let failed_now = manage::failed(Some(db), ent).1;
        let position = connectors::position(db, ent).unwrap_or_default();
        let alerts = source.record_run(&mut st, started, &report, read.as_ref().map(|_| ()).map_err(String::as_str), failed_now, &position);
        // a long run is not followed at once by the next
        st.next_run = Some(unix_millis() + manage::interval(raw.as_ref()) * 60_000);
        self.private().save_state(ent, &st)?;
        for (kind, title, body) in alerts {
            // several mailboxes can fail in one run: the title tells them apart
            manage::notify(db, ent, kind, &format!("{}-{}", st.last_run.as_deref().unwrap_or_default(), title), &title, &body);
        }
        Ok(())
    }

    async fn read(&self, workspace: &Workspace, ent: &str, contract: &Value, report: &mut Report) -> std::result::Result<bool, String> {
        let words = |e: basewright_core::ApiErr| e.2;
        let own = self.client.user_mailboxes(ent);
        let plan = workspace.server.borrow().as_ref().map(|s| PagePlan::new(&s.app, ent, &own)).ok_or("the workspace is not open")?.map_err(words)?;
        // copies of documents' images are not worth their memory now
        *workspace.fetched.borrow_mut() = Default::default();
        let db = self.private().db.clone();
        let filed = connectors::Stored { db: &db, contract, entity: ent };
        let mut keep = Keep { workspace, ent, applier: Applier::default(), report };
        if !plan.retry.is_empty() {
            self.client.fetch(ent, &plan.options, &plan.retry, &filed, &mut keep).await?;
        }
        if !plan.reread.is_empty() {
            self.client.fetch(ent, &plan.options, &plan.reread, &filed, &mut keep).await?;
            plan.reread_done(&db, ent).map_err(words)?;
        }
        let page = self.client.next(ent, &plan.options, &plan.position, &filed, &mut keep).await?;
        connectors::save_page(&db, ent, page.position, page.more).map_err(words)?;
        Ok(page.more)
    }

    // ---- for the pages and tools

    fn entity_status(&self, contract: &Value, ent: &str, connector: &str) -> Value {
        let store = self.private();
        let raw = store.settings(ent);
        let ours = connector == m365::NAME;
        let blocked = if ours && manage::send_only(&contract["entities"][ent]) {
            self.delivery.ready().err().or_else(|| manage::send_blocked(&store.state(ent), raw.as_ref(), self.client.send_settings(ent).map(|_| ())))
        } else if !ours {
            Some(format!("this build does not sync `{}`", connector))
        } else {
            self.blocked(ent, raw.as_ref())
        };
        let running = self.running.borrow().as_deref() == Some(ent) || self.runs.borrow().contains_key(ent);
        manage::entity_status(Some(&store.db), contract, ent, connector, Facts { state: store.state(ent), token: store.token(ent), syncs: ours, running, raw, blocked })
    }
}

/// What this workspace's sign-ins and keys are encrypted with.
pub fn secrets_key(setting: impl Fn(&str) -> Option<String>) -> Option<Key> {
    ["BASEWRIGHT_SECRETS_KEY", "BASEWRIGHT_LINK_KEY"].iter().find_map(|name| setting(name)).and_then(|s| Key::new(&s))
}

/// The entities whose mail is read.
fn mail_entities(contract: &Value) -> impl Iterator<Item = String> {
    service::entities(contract).into_iter().filter(|(_, connector)| connector == m365::NAME).map(|(ent, _)| ent)
}

/// The entities with a Microsoft 365 connection: read, sent from, or both.
fn connected_entities(contract: &Value) -> impl Iterator<Item = String> {
    service::configured(contract).into_iter().filter(|(_, connector)| connector == m365::NAME).map(|(ent, _)| ent)
}

fn sends(edef: &Value) -> bool {
    sending::connector_of(edef) == Some(m365::NAME)
}

/// Saves each mail as soon as it is read, its attachments too, so only one is in memory.
struct Keep<'a> {
    workspace: &'a Workspace,
    ent: &'a str,
    applier: Applier,
    report: &'a mut Report,
}

impl Sink for Keep<'_> {
    async fn take(&mut self, change: Change) -> std::result::Result<(), String> {
        let id = change.id().to_string();
        let ops = {
            let server = self.workspace.server.borrow();
            let app = &server.as_ref().ok_or("the workspace is not open")?.app;
            basewright_core::files::set_upload_max((self.workspace.max_upload_mb() * 1024.0 * 1024.0) as u64);
            let done = self.applier.apply(app, self.ent, change);
            // taken before anything is awaited: a request may run meanwhile and use the shared list
            let ops: Vec<FileOp> = std::mem::take(&mut *self.workspace.file_ops.borrow_mut());
            self.report.add(done.map_err(|e| e.2)?);
            ops
        };
        if ops.is_empty() {
            return Ok(());
        }
        let bucket = self.workspace.env.bucket(FILES_BINDING).map_err(|_| "file storage (R2) is not set up")?;
        if let Some(error) = self.workspace.apply_file_ops(&bucket, ops, vec![]).await {
            // the mail is kept, and read again in full by the next run
            let server = self.workspace.server.borrow();
            let app = &server.as_ref().ok_or("the workspace is not open")?.app;
            connectors::mark_failed(&app.db, self.ent, &id, &error).map_err(|e| e.2)?;
            self.report.failed.push((id, error));
        }
        Ok(())
    }
}

/// The core's side of the service. It answers at once, so what needs a web
/// call is noted, refused, and given when the request is run again.
struct Desk(SendWrapper<Rc<Mail>>);

impl Desk {
    fn ask(&self, contract: &Value, action: &str, ent: &str, body: &Value) -> Told {
        let ask = Ask { action: action.into(), entity: ent.into(), edef: contract["entities"][ent].clone(), body: body.clone() };
        if let Some((_, told)) = self.0.told.take().filter(|(of, _)| *of == ask) {
            return told;
        }
        *self.0.asked.borrow_mut() = Some(ask);
        Err((409, "asking_mail_service", "waiting for the mail service; try again".into()))
    }
}

/// What the core asks before an email leaves. The email itself is sent by the
/// alarm (`Mail::send`): only there can it be waited for.
impl Sender for Desk {
    fn connector(&self) -> &'static str {
        m365::NAME
    }
    fn signin_error(&self) -> Option<&'static str> {
        Some(send::RECONNECT)
    }
    fn refuses_all(&self, error: &str) -> bool {
        send::refuses_all(error)
    }
    fn ready(&self, entity: &str, _: &Map<String, Value>) -> std::result::Result<(), String> {
        self.0.client.send_settings(entity).map(|_| ())
    }
    fn employee_send_as(&self, entity: &str, _: &Map<String, Value>, mailbox: &str) -> std::result::Result<(), String> {
        self.0.client.employee_send_as(entity, mailbox)
    }
    fn send(&self, _: &str, _: &Map<String, Value>, _: &Message) -> SendOutcome {
        send::refused("Email is sent by the alarm here".into())
    }
    fn lookup(&self, _: &str, _: &Map<String, Value>, _: &str, _: &str, _: &str) -> Lookup {
        Lookup::NotFound { complete: false }
    }
}

impl Host for Desk {
    fn sender(&self) -> Option<&(dyn Sender + 'static)> {
        Some(self)
    }

    fn send_from(&self, entity: &str) -> Vec<String> {
        manage::send_from(self.0.private().settings(entity).as_ref())
    }

    fn jobs_status(&self, _app: &App) -> Value {
        Value::Null
    }

    fn call(&self, contract: &Value, action: &str, entity: Option<&str>, body: &Value) -> Told {
        let mail = &self.0;
        let store = mail.private();
        let connector_of = |ent: &str| service::configured(contract).into_iter().find(|(e, _)| e == ent).map(|(_, c)| c).unwrap_or_default();
        let Some(ent) = entity else {
            return match action {
                "status" => {
                    let list: Vec<Value> = service::configured(contract).iter().map(|(e, c)| mail.entity_status(contract, e, c)).collect();
                    Ok(json!({"available": true, "connectors": list}))
                }
                _ => Err((409, "unavailable", "There are no background jobs to restart here".into())),
            };
        };
        if action == "mailboxes" && body["configured"] == true {
            return Ok(if connector_of(ent) == m365::NAME { manage::configured_mailboxes(store.settings(ent).as_ref(), store.token(ent).is_some()) } else { json!({"choices": []}) });
        }
        if action != "reread" && connector_of(ent) != m365::NAME {
            return Err((409, "not_synced", format!("this build does not sync `{}`", connector_of(ent))));
        }
        match action {
            "settings" => {
                self.ask(contract, action, ent, body)?;
                Ok(mail.entity_status(contract, ent, m365::NAME))
            }
            "connect" | "check" | "mailboxes" => self.ask(contract, action, ent, body),
            "sync" => {
                if let Some(why) = mail.blocked(ent, store.settings(ent).as_ref()) {
                    return Err((409, "not_ready", format!("{} does not sync: {}", ent, why)));
                }
                if mail.running.borrow().as_deref() == Some(ent) || mail.runs.borrow().contains_key(ent) {
                    return Err((409, "sync_running", format!("a sync of {} is running; try again when it has finished", ent)));
                }
                mail.run_soon(ent)?;
                Ok(json!({"started": true, "entity": ent}))
            }
            "reread" => manage::reread(&store.db, ent, body),
            "connect_state" => Ok(match store.pending(ent) {
                Some(p) => p.shown.view(),
                None => manage::connect_state(store.settings(ent).as_ref(), store.token(ent).as_ref(), store.state(ent).reconnect_needed),
            }),
            "disconnect" => {
                store.forget(ent, "pending").and_then(|_| mail.client.forget_sign_in(ent)).map_err(|e| (500, "state_unwritable", e))?;
                Ok(json!({"state": "not_connected"}))
            }
            _ => Err((400, "bad_request", "unknown connector action".into())),
        }
    }
}
