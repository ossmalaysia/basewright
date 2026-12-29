//! Digital employees on Cloudflare. What they may do and what a run does next
//! is the core's (`agents`), the same as on the native server. This file
//! supplies the parts that differ here:
//! - the model is asked with the Worker's own `fetch` (API providers only:
//!   there is no command line to start);
//! - a provider's key is a row of `_agent_private`, encrypted (`seal`);
//! - the workspace's one alarm works through the queue. A run is saved after
//!   every step, so the next alarm, or the next object, goes on with it.
//!
//! Nothing of the workspace is borrowed while a model is thinking: people go
//! on working in the app, and what else is due is done meanwhile.
use crate::mail::{seal::Key, secrets_key, Web};
use crate::{FileOp, Workspace, FETCH_ROUNDS, FILES_BINDING};
use basewright_core::agents::chatgpt::{self, Access, FormCall};
use basewright_core::agents::{self, wire, Step, Turn};
use basewright_core::connectors::service;
use basewright_core::db::Db;
use basewright_core::{params, unix_millis, App};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use worker::send::SendWrapper;
use worker::*;

const DDL: &str = "CREATE TABLE IF NOT EXISTS _agent_private (name TEXT PRIMARY KEY, value TEXT NOT NULL);";
const NO_KEY: &str = "This app has no key to protect an API key with. Add a secret named BASEWRIGHT_SECRETS_KEY (32 characters or more) to the Worker, then try again.";
/// One answer of a model may take this long.
const CHAT_TIMEOUT: Duration = Duration::from_secs(300);
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);
const MODELS_TTL_MS: u64 = 600_000;
/// One alarm begins no step after this long: Cloudflare ends an alarm after 15
/// minutes, and the last step may take five.
const WORK_MS: u64 = 5 * 60_000;
/// With nothing to do although something seemed due, the runner looks again after this long.
const REST_MS: u64 = 10_000;
/// A run that was cut off when the object ended is picked up after this long.
const PICK_UP_MS: i64 = 15_000;

/// Something only a provider can answer.
#[derive(Clone, PartialEq)]
pub struct Ask {
    models: bool,
    provider: Value,
    /// A form for OpenAI's sign-in instead.
    form: Option<FormCall>,
}
type Told = std::result::Result<Value, String>;

pub struct Staff {
    db: Rc<Db>,
    key: Option<Key>,
    asked: RefCell<Option<Ask>>,
    told: RefCell<Option<(Ask, Told)>>,
    chatgpt: Option<Value>,
    models: RefCell<HashMap<String, (u64, Value, Value)>>,
    /// The alarm must be set again: there is work.
    wake: Cell<bool>,
    /// No work before then (Unix milliseconds), unless someone hands some over.
    rest: Cell<u64>,
}

impl Staff {
    pub fn open(db: Rc<Db>, setting: impl Fn(&str) -> Option<String>) -> std::result::Result<Staff, String> {
        db.execute_batch(DDL).map_err(|e| e.to_string())?;
        // this object is the only one to run the workspace, and it has only just begun
        agents::abandoned(&db, PICK_UP_MS).map_err(|e| e.2)?;
        let chatgpt = setting("BASEWRIGHT_CHATGPT_SIGNIN").filter(|v| v.trim() == "1").map(|_| json!({
            "auth": setting("BASEWRIGHT_TEST_CHATGPT_AUTH_URL").unwrap_or_else(|| chatgpt::AUTH.into()),
            "api": setting("BASEWRIGHT_TEST_CHATGPT_API_URL").unwrap_or_else(|| chatgpt::API.into()),
        }));
        Ok(Staff { db, key: secrets_key(setting), chatgpt, asked: RefCell::default(), told: RefCell::default(), models: RefCell::default(), wake: Cell::new(true), rest: Cell::new(0) })
    }

    /// The staff's model providers as the core's routes reach them.
    pub fn host(staff: &Rc<Staff>) -> Arc<dyn agents::Host> {
        Arc::new(Desk(SendWrapper::new(staff.clone())))
    }

    pub fn take_wake(&self) -> bool {
        self.wake.take()
    }

    /// When the queue next needs the alarm.
    pub fn next_due(&self, app: &App) -> Option<u64> {
        match agents::next_due(app) {
            Ok(at) => at.map(|at| (at.max(0) as u64).max(self.rest.get())),
            Err(e) => {
                console_error!("basewright: digital employees: {}", e.2);
                None
            }
        }
    }

    fn secret(&self, provider: &str) -> Option<String> {
        let sealed = self.db.query_row("SELECT value FROM _agent_private WHERE name = ?1", params![provider], |r| r.get::<_, String>(0)).ok()?;
        self.key.as_ref()?.open(&place(provider), &sealed)
    }

    fn keep(&self, name: &str, value: Option<&str>) -> std::result::Result<(), String> {
        match value {
            Some(value) => {
                let sealed = self.key.as_ref().ok_or(NO_KEY)?.seal(&place(name), value).ok_or("cannot protect the provider's key")?;
                self.db.execute("INSERT INTO _agent_private (name, value) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET value = ?2", params![name, sealed])
            }
            None => self.db.execute("DELETE FROM _agent_private WHERE name = ?1", params![name]),
        }.map(|_| ()).map_err(|_| "cannot save the provider's key".into())
    }

    /// What to show the provider: its saved key, or a token of the person whose ChatGPT plan it is.
    async fn key(&self, provider: &Value, name: &str) -> std::result::Result<Option<String>, String> {
        if provider["kind"] != chatgpt::KIND {
            return Ok(self.secret(name));
        }
        let kept = self.secret(name);
        match chatgpt::access(provider, kept.as_deref()) {
            Access::Ready(token) => Ok(Some(token)),
            Access::Ended => Err(chatgpt::AGAIN.into()),
            Access::Renew(call) => {
                let answer = post_form(&call).await;
                // someone else renewed it, or the person signed out, while this waited
                let now = self.secret(name);
                if !chatgpt::same_sign_in(kept.as_deref(), now.as_deref()) {
                    return match chatgpt::access(provider, now.as_deref()) {
                        Access::Ready(token) => Ok(Some(token)),
                        _ => Err(chatgpt::AGAIN.into()),
                    };
                }
                let (status, text) = answer?;
                let (keep, token) = chatgpt::renewed(now.as_deref(), status, &text);
                if let Some(keep) = keep {
                    self.keep(name, Some(&keep))?;
                }
                token.map(Some)
            }
        }
    }

    // ---- questions a request asks

    /// What the last request asked of a provider, if it was answered without.
    pub fn asked(&self) -> Option<Ask> {
        self.asked.take()
    }

    /// The answer, for the same request run again.
    pub fn give(&self, ask: Ask, told: Told) {
        *self.told.borrow_mut() = Some((ask, told));
    }

    pub async fn answer(&self, ask: &Ask) -> Told {
        if let Some(call) = &ask.form {
            let (status, text) = post_form(call).await?;
            return Ok(json!([status, text]));
        }
        let p = &ask.provider;
        if !ask.models {
            return self.chat(p, &wire::check_request(p)).await.map(|reply| wire::checked(p, &reply));
        }
        let name = p["name"].as_str().unwrap_or("");
        let mut result = self.list_models(p, name).await.unwrap_or_else(|error| json!({"models": [], "source": "none", "error": error}));
        result["default"] = json!(agents::effective_default_model(p, None));
        self.models.borrow_mut().insert(name.to_string(), (unix_millis() + MODELS_TTL_MS, p.clone(), result.clone()));
        Ok(result)
    }

    async fn list_models(&self, provider: &Value, name: &str) -> Told {
        let key = self.key(provider, name).await?;
        let key = key.as_deref();
        let (mut models, mut after) = (vec![], None);
        for _ in 0..wire::MODEL_PAGES {
            let (url, headers) = wire::models_call(provider, key, after.as_deref())?;
            let (status, text) = send(Method::Get, &url, &headers, None, MODELS_TIMEOUT).await.map_err(|_| "The provider could not be reached.")?;
            let (page, next) = wire::models_answered(provider, status, &text).map_err(|e| wire::scrub(key, &e))?;
            models.extend(page);
            after = next;
            if after.is_none() { break }
        }
        Ok(wire::models_shown(models, key))
    }

    async fn chat(&self, provider: &Value, request: &Value) -> Told {
        let key = self.key(provider, provider["name"].as_str().unwrap_or("")).await?;
        let call = wire::chat(provider, key.as_deref(), request)?;
        let mut headers = call.headers;
        headers.push(("content-type", "application/json".into()));
        let (status, text) = send(Method::Post, &call.url, &headers, Some(call.body.to_string()), CHAT_TIMEOUT).await
            .map_err(|why| format!("the provider could not be reached ({why})"))?;
        wire::answered(provider, key.as_deref(), status, &text)
    }

    // ---- the alarm

    /// Queues what is due, then works through the queue.
    pub async fn work(&self, workspace: &Workspace) {
        if let Err(e) = self.queue(workspace).await {
            console_error!("basewright: digital employees: {}", e);
            self.rest.set(unix_millis() + REST_MS);
        }
    }

    async fn queue(&self, workspace: &Workspace) -> std::result::Result<(), String> {
        let end = unix_millis() + WORK_MS;
        if self.step(workspace, |app| agents::next_due(app)).await?.is_none_or(|at| at > unix_millis() as i64) {
            return Ok(());
        }
        self.step(workspace, agents::tick).await?;
        let mut worked = false;
        while unix_millis() < end {
            let Some(run) = self.step(workspace, |app| agents::claim(&app.db)).await? else {
                if !worked {
                    self.rest.set(unix_millis() + REST_MS);
                }
                return Ok(());
            };
            worked = true;
            self.run(workspace, &run, end).await?;
        }
        Ok(())
    }

    /// One run, until it ends, waits for a person or the time of this alarm is up.
    async fn run(&self, workspace: &Workspace, run: &str, end: u64) -> std::result::Result<(), String> {
        loop {
            match self.step(workspace, |app| agents::prepare(app, run)).await? {
                Step::Idle => return Ok(()),
                Step::Delegate { .. } => {
                    let why = "Its model provider starts a command line, which this server can't do. Choose a provider with an API key.";
                    return self.step(workspace, |app| agents::record_delegate(app, run, Err(why.into()))).await;
                }
                Step::Chat { provider, request } => {
                    let reply = self.chat(&provider, &request).await;
                    let mut turn = self.step(workspace, |app| agents::record_turn(app, run, reply, true)).await?;
                    let mut round = 0;
                    while turn == Turn::Fetch {
                        round += 1;
                        turn = self.step(workspace, |app| agents::continue_calls(app, run, round < FETCH_ROUNDS)).await?;
                    }
                    if turn == Turn::Over {
                        return Ok(());
                    }
                }
            }
            if unix_millis() >= end {
                return self.step(workspace, |app| agents::release(&app.db, run)).await;
            }
        }
    }

    /// One step of the core with the app, as the hosts it may ask. What it
    /// wants from R2 is fetched and the files it made are stored before the next.
    async fn step<T>(&self, workspace: &Workspace, step: impl FnOnce(&mut App) -> std::result::Result<T, basewright_core::ApiErr>) -> std::result::Result<T, String> {
        let (done, ops, wanted) = {
            let mut server = workspace.server.borrow_mut();
            let server = server.as_mut().ok_or("the workspace is not open")?;
            server.follow_contract();
            basewright_core::set_clock(&server.app.contract);
            basewright_core::files::set_upload_max((workspace.max_upload_mb() * 1024.0 * 1024.0) as u64);
            service::set_host(server.connectors.clone());
            agents::set_host(server.agents.clone());
            let done = step(&mut server.app);
            agents::set_host(None);
            service::set_host(None);
            // taken before anything is awaited: a request may run meanwhile and use the shared lists
            let ops: Vec<FileOp> = std::mem::take(&mut *workspace.file_ops.borrow_mut());
            (done, ops, std::mem::take(&mut workspace.fetched.borrow_mut().wanted))
        };
        workspace.fetch_into_memory(wanted).await;
        if let (false, Ok(bucket)) = (ops.is_empty(), workspace.env.bucket(FILES_BINDING)) {
            if let Some(e) = workspace.apply_file_ops(&bucket, ops, vec![]).await {
                console_error!("basewright: a digital employee's file was not stored: {}", e);
            }
        }
        done.map_err(|e| e.2)
    }
}

fn place(provider: &str) -> String {
    format!("agents/{provider}")
}

async fn send(method: Method, url: &str, headers: &[(&'static str, String)], body: Option<String>, timeout: Duration) -> std::result::Result<(u16, String), String> {
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let request = Web::request(method, url, &headers, body.as_deref()).map_err(|_| "the address or key is not usable")?;
    let answer = Web::ask(request, timeout).await?.answer;
    let text = answer.body.map_err(|_| "its answer broke off or was too large")?;
    Ok((answer.status, String::from_utf8_lossy(&text).into_owned()))
}

async fn post_form(call: &FormCall) -> std::result::Result<(u16, String), String> {
    let headers = [("content-type", "application/x-www-form-urlencoded".to_string())];
    send(Method::Post, &call.url, &headers, Some(call.form.clone()), MODELS_TIMEOUT).await.map_err(|_| "ChatGPT could not be reached. Try again".into())
}

/// The core's side. It answers at once, so what needs a provider is noted and
/// given when the request is run again.
struct Desk(SendWrapper<Rc<Staff>>);

impl Desk {
    fn ask(&self, ask: Ask) -> Told {
        if let Some((_, told)) = self.0.told.take().filter(|(of, _)| *of == ask) {
            return told;
        }
        *self.0.asked.borrow_mut() = Some(ask);
        Err("waiting for the provider; try again".into())
    }
}

impl agents::Host for Desk {
    fn modes(&self) -> &'static [&'static str] {
        &["api"]
    }
    fn keeps_secrets(&self) -> std::result::Result<(), String> {
        self.0.key.as_ref().map(|_| ()).ok_or_else(|| NO_KEY.into())
    }
    fn set_secret(&self, provider: &str, key: Option<&str>) -> std::result::Result<(), String> {
        self.0.keep(provider, key)
    }
    fn chatgpt(&self) -> Option<Value> {
        self.0.chatgpt.clone()
    }
    fn secret(&self, name: &str) -> Option<String> {
        self.0.secret(name)
    }
    fn post_form(&self, call: &FormCall) -> std::result::Result<(u16, String), String> {
        let told = self.ask(Ask { models: false, provider: Value::Null, form: Some(call.clone()) })?;
        Ok((told[0].as_u64().unwrap_or(0) as u16, told[1].as_str().unwrap_or("").to_string()))
    }
    fn has_secret(&self, provider: &str) -> bool {
        self.0.secret(provider).is_some_and(|k| !k.is_empty())
    }
    fn check(&self, provider: &Value) -> Told {
        self.ask(Ask { models: false, provider: provider.clone(), form: None })
    }
    fn models(&self, provider: &Value) -> Told {
        if provider["mode"] != "api" {
            return Ok(json!({"models": [], "source": "none"}));
        }
        let cached = self.0.models.borrow().get(provider["name"].as_str().unwrap_or("")).filter(|(until, of, _)| *until > unix_millis() && of == provider).map(|c| c.2.clone());
        cached.map_or_else(|| self.ask(Ask { models: true, provider: provider.clone(), form: None }), Ok)
    }
    fn invalidate_models(&self, provider: &str) {
        self.0.models.borrow_mut().remove(provider);
    }
    fn commands(&self, _providers: &[Value]) -> Value {
        json!({})
    }
    fn kick(&self) {
        self.0.rest.set(0);
        self.0.wake.set(true);
    }
}
