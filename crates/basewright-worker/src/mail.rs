//! Reading mail on Cloudflare. What to read and how is the core's
//! (`connectors::graph`, `connectors::manage`), the same as on the native
//! server. This file supplies the parts that differ here:
//! - web calls and waiting: the Worker's own `fetch` and timers;
//! - private settings: rows of `_connector_private`, secrets encrypted (`seal`);
//! - attachments: each is stored in R2 as soon as its mail is saved;
//! - what starts a run: the workspace's one alarm. It reads one page, saves
//!   the position and sets itself again, so a long first sync is many short steps.
//!
//! Nothing of the workspace is borrowed while a web call is awaited: people
//! go on working in the app meanwhile.
use crate::{FileOp, Workspace, FILES_BINDING};
use basewright_core::connectors::graph::{self as m365, Answer, Client, GErr, Http, Poll, Sink, Store};
use basewright_core::connectors::manage::{self, Facts, SignIn, Source, State};
use basewright_core::connectors::service::{self, Host};
use basewright_core::connectors::{self, Applier, Change, PagePlan, Report};
use basewright_core::db::Db;
use basewright_core::remote_access::Refusal;
use basewright_core::{params, unix_millis, App};
use futures_util::StreamExt;
use seal::Key;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use worker::send::SendWrapper;
use worker::*;

mod seal;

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
const NO_KEY: &str = "This app has no key to protect a mail sign-in with. Add a secret named BASEWRIGHT_SECRETS_KEY (32 characters or more) to the Worker, then try again.";
const NO_SENDING: &str = "Sending email does not work on Cloudflare yet";

struct Web;

impl Web {
    async fn send(method: Method, url: &str, headers: &[(&str, &str)], body: Option<String>) -> std::result::Result<Answer, String> {
        // the address may hold a mailbox: it is never part of the words
        let words = |_: worker::Error| "no connection".to_string();
        let set = Headers::new();
        for (k, v) in headers {
            set.set(k, v).map_err(words)?;
        }
        let mut init = RequestInit::new();
        init.with_method(method).with_headers(set).with_redirect(RequestRedirect::Manual).with_body(body.map(|b| wasm_bindgen::JsValue::from_str(&b)));
        let request = Request::new_with_init(url, &init).map_err(words)?;
        let stop = AbortController::default();
        let signal = stop.signal();
        let work = std::pin::pin!(async {
            let mut answer = Fetch::Request(request).send_with_signal(&signal).await.map_err(words)?;
            let retry_after = answer.headers().get("Retry-After").ok().flatten().and_then(|v| v.trim().parse().ok()).map(Duration::from_secs);
            Ok(Answer { status: answer.status_code(), retry_after, body: read(&mut answer).await })
        });
        match futures_util::future::select(work, std::pin::pin!(Delay::from(TIMEOUT))).await {
            futures_util::future::Either::Left((answer, _)) => answer,
            futures_util::future::Either::Right(_) => {
                stop.abort();
                Err("timed out".into())
            }
        }
    }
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
    async fn sleep(&self, time: Duration) {
        Delay::from(time).await
    }
}

/// The private rows of each connector entity:
/// - `settings`: as the native server's file, without the client secret;
/// - `secret`, `signin`, `pending`: the client secret, the sign-in, and one in
///   progress, encrypted;
/// - `state`: the last run and totals.
struct Private {
    db: Rc<Db>,
    key: Option<Key>,
    /// Where the sign-in service and Graph are, for tests on this machine only.
    urls: [(&'static str, Option<String>); 2],
}

impl Private {
    fn row(&self, ent: &str, kind: &str) -> Option<String> {
        self.db.query_row("SELECT value FROM _connector_private WHERE entity = ?1 AND kind = ?2", params![ent, kind], |r| r.get::<_, String>(0)).ok()
    }

    fn save(&self, ent: &str, kind: &str, value: &str) -> std::result::Result<(), String> {
        self.db
            .execute("INSERT INTO _connector_private (entity, kind, value) VALUES (?1, ?2, ?3) ON CONFLICT (entity, kind) DO UPDATE SET value = ?3", params![ent, kind, value])
            .map(|_| ())
            .map_err(|_| "cannot save the connector's private data".into())
    }

    fn forget(&self, ent: &str, kind: &str) -> std::result::Result<(), String> {
        self.db.execute("DELETE FROM _connector_private WHERE entity = ?1 AND kind = ?2", params![ent, kind]).map(|_| ()).map_err(|_| "cannot change the connector's private data".into())
    }

    fn save_sealed(&self, ent: &str, kind: &str, text: &str) -> std::result::Result<(), String> {
        let sealed = self.key.as_ref().ok_or(NO_KEY)?.seal(&format!("{}/{}", ent, kind), text).ok_or("cannot protect the connector's secret")?;
        self.save(ent, kind, &sealed)
    }

    /// None when there is none, or it was kept with another key: a person signs in again.
    fn sealed(&self, ent: &str, kind: &str) -> Option<String> {
        self.key.as_ref()?.open(&format!("{}/{}", ent, kind), &self.row(ent, kind)?)
    }

    fn sealed_json(&self, ent: &str, kind: &str) -> Option<Value> {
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

    fn at_test_urls(&self, raw: &mut Value) {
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

impl Store for Private {
    fn raw(&self, entity: &str) -> std::result::Result<Value, String> {
        self.settings(entity).ok_or_else(|| format!("{} is not set up yet", entity))
    }
    fn signed_in(&self, entity: &str) -> std::result::Result<Option<Value>, String> {
        Ok(self.token(entity))
    }
    fn store_sign_in(&self, entity: &str, v: &Value) -> std::result::Result<(), String> {
        self.save_sealed(entity, "signin", &v.to_string())
    }
    fn remove_sign_in(&self, entity: &str) -> std::result::Result<(), String> {
        self.forget(entity, "signin")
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
            "expires_at": s.expires_at, "interval": s.interval, "admin": s.admin, "message": s.message})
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
                sends: false,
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
    client: Client<Web, Private>,
    running: RefCell<Option<String>>,
    /// Runs with pages still to read: when each began, its pages and counts so
    /// far. Only for the numbers shown: losing it loses no mail.
    runs: RefCell<HashMap<String, (u64, usize, Report)>>,
    asked: RefCell<Option<Ask>>,
    told: RefCell<Option<(Ask, Told)>>,
    /// The alarm must be set again: a due time changed.
    wake: Cell<bool>,
}

impl Mail {
    /// `file_max`: the largest attachment kept, in bytes; 0 when there is nowhere to keep one.
    pub fn open(db: Rc<Db>, file_max: u64, setting: impl Fn(&str) -> Option<String>) -> std::result::Result<Mail, String> {
        db.execute_batch(DDL).map_err(|e| e.to_string())?;
        let key = ["BASEWRIGHT_SECRETS_KEY", "BASEWRIGHT_LINK_KEY"].iter().find_map(|name| setting(name)).and_then(|s| Key::new(&s));
        let local = |name: &str| setting(name).filter(|url| url.starts_with("http://127.0.0.1:"));
        let urls = [("login_url", local("BASEWRIGHT_TEST_LOGIN_URL")), ("graph_url", local("BASEWRIGHT_TEST_GRAPH_URL"))];
        let mut client = Client::new(Web, Private { db, key, urls });
        client.page = PAGE;
        client.attachment_max = client.attachment_max.min(file_max);
        client.mail_max = MAIL_MAX;
        // the next alarm is a better place to wait than this one
        client.max_wait = Duration::from_secs(10);
        client.tries = 3;
        Ok(Mail { client, running: RefCell::default(), runs: RefCell::default(), asked: RefCell::default(), told: RefCell::default(), wake: Cell::new(true) })
    }

    /// The service as the core's routes reach it.
    pub fn host(mail: &Rc<Mail>) -> Arc<dyn Host> {
        Arc::new(Desk(SendWrapper::new(mail.clone())))
    }

    fn private(&self) -> &Private {
        &self.client.store
    }

    pub fn take_wake(&self) -> bool {
        self.wake.take()
    }

    fn blocked(&self, ent: &str, raw: Option<&Value>) -> Option<String> {
        manage::blocked(raw, self.private().token(ent).is_some(), self.private().state(ent).reconnect_needed)
    }

    /// When mail next needs the alarm: a sync that is due, or a look at whether someone has signed in.
    pub fn next_due(&self, contract: &Value) -> Option<u64> {
        mail_entities(contract).filter_map(|ent| {
            let poll = self.private().pending(&ent).filter(Pending::waiting).map(|p| p.next_poll);
            let sync = self.blocked(&ent, self.private().settings(&ent).as_ref()).is_none().then(|| self.private().state(&ent).next_run.unwrap_or(0));
            poll.into_iter().chain(sync).min()
        }).min()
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
            "connect" => self.connect(ent, raw, ask.body["admin"] == true).await,
            "check" => Ok(manage::check(&self.client, ent, &manage::secrets(raw.as_ref(), self.private().token(ent).as_ref())).await),
            _ => {
                let mut raw = raw.unwrap_or_else(|| json!({}));
                self.private().at_test_urls(&mut raw);
                manage::mailboxes(&self.client, ent, &raw, ask.body["verify"].as_str()).await
            }
        }
    }

    async fn update(&self, ent: &str, edef: &Value, previous: Option<Value>, body: &Value) -> Told {
        let mut raw = manage::merge_settings(previous.as_ref(), body)?;
        if let Some(list) = body["mailboxes"].as_array() {
            let sign_in = self.private().token(ent);
            manage::choose_mailboxes(&self.client, ent, edef, &mut raw, list).await?;
            if self.private().settings(ent) != previous || manage::sign_in_id(sign_in.as_ref()) != manage::sign_in_id(self.private().token(ent).as_ref()) {
                return Err((409, "conflict", "The connector changed while the mailboxes were checked. Try again.".into()));
            }
        }
        let raw = Value::Object(raw);
        manage::check_senders(edef, &raw, self.private().token(ent).as_ref())?;
        self.private().save_settings(ent, raw)?;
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
    async fn connect(&self, ent: &str, raw: Option<Value>, admin: bool) -> Told {
        if self.private().key.is_none() {
            return Err((409, "no_secrets_key", NO_KEY.into()));
        }
        let mut raw = raw.unwrap_or_else(|| json!({}));
        self.private().at_test_urls(&mut raw);
        let target = m365::target_of(&raw).map_err(|e| (409, "no_client_id", e))?;
        if let Some(p) = self.private().pending(ent).filter(|p| p.waiting() && p.shown.expires_at > unix_millis() && p.shown.admin == admin) {
            return Ok(p.shown.view());
        }
        let code = m365::device_start(&Web, &target, &manage::scopes(admin, false)).await.map_err(|e| (502, "signin_failed", e))?;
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
                sends: false,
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

    /// One step: the sign-ins to look at, then one page of the mail that has waited longest.
    pub async fn tick(&self, workspace: &Workspace) {
        let Some(contract) = workspace.server.borrow().as_ref().map(|s| s.app.contract.clone()) else { return };
        let now = unix_millis();
        let mut due = vec![];
        for ent in mail_entities(&contract) {
            if let Some(p) = self.private().pending(&ent).filter(|p| p.waiting() && p.next_poll <= now) {
                self.look(&ent, p).await;
            }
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
    async fn look(&self, ent: &str, mut p: Pending) {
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
                    if let Err(e) = self.signed_in(ent, &saved) {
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

    fn signed_in(&self, ent: &str, saved: &Value) -> std::result::Result<(), Refusal> {
        let failed = |e: String| (500, "state_unwritable", e);
        self.client.save_sign_in(ent, saved).map_err(failed)?;
        // from now on this entity reads with the sign-in
        let mut raw = self.private().settings(ent).unwrap_or_else(|| json!({}));
        raw["auth"] = json!("signin");
        self.private().save_settings(ent, raw)?;
        let mut st = self.private().state(ent);
        st.reconnect_needed = false;
        self.private().save_state(ent, &st)?;
        self.run_soon(ent)?;
        self.private().forget(ent, "pending").map_err(failed)
    }

    fn tell_blocked(&self, ent: &str, raw: Option<&Value>, contract: &Value) {
        let mut st = self.private().state(ent);
        let token = self.private().token(ent);
        let source = Source { entity: ent, raw, token: token.as_ref(), contract, sends: false };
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
        let read = self.read(workspace, ent, &mut report).await;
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
        let source = Source { entity: ent, raw: raw.as_ref(), token: token.as_ref(), contract, sends: false };
        let failed_now = manage::failed(Some(db), ent).1;
        let alerts = source.record_run(&mut st, started, &report, read.as_ref().map(|_| ()).map_err(String::as_str), failed_now);
        // a long run is not followed at once by the next
        st.next_run = Some(unix_millis() + manage::interval(raw.as_ref()) * 60_000);
        self.private().save_state(ent, &st)?;
        for (kind, title, body) in alerts {
            manage::notify(db, ent, kind, &st.last_run.clone().unwrap_or_default(), &title, &body);
        }
        Ok(())
    }

    async fn read(&self, workspace: &Workspace, ent: &str, report: &mut Report) -> std::result::Result<bool, String> {
        let words = |e: basewright_core::ApiErr| e.2;
        let plan = workspace.server.borrow().as_ref().map(|s| PagePlan::new(&s.app, ent)).ok_or("the workspace is not open")?.map_err(words)?;
        // copies of documents' images are not worth their memory now
        *workspace.fetched.borrow_mut() = Default::default();
        let db = self.private().db.clone();
        let filed = |id: &str| connectors::is_filed(&db, ent, id);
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
        let blocked = if connectors::source_of(&contract["entities"][ent]).is_none() {
            Some(NO_SENDING.into())
        } else if !ours {
            Some(format!("this build does not sync `{}`", connector))
        } else {
            self.blocked(ent, raw.as_ref())
        };
        let running = self.running.borrow().as_deref() == Some(ent) || self.runs.borrow().contains_key(ent);
        manage::entity_status(Some(&store.db), contract, ent, connector, Facts { state: store.state(ent), token: store.token(ent), syncs: ours, running, raw, blocked })
    }
}

/// The entities whose mail is read.
fn mail_entities(contract: &Value) -> impl Iterator<Item = String> {
    service::entities(contract).into_iter().filter(|(_, connector)| connector == m365::NAME).map(|(ent, _)| ent)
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
        if let Some(error) = self.workspace.apply_file_ops(&bucket, ops).await {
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

impl Host for Desk {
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
        if action != "reread" {
            if connector_of(ent) != m365::NAME {
                return Err((409, "not_synced", format!("this build does not sync `{}`", connector_of(ent))));
            }
            if connectors::source_of(&contract["entities"][ent]).is_none() && !matches!(action, "connect_state" | "disconnect") {
                return Err((409, "unavailable", format!("{}.", NO_SENDING)));
            }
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
