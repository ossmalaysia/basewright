//! The puller for `microsoft365.mail` on the native server. What is read and
//! how is shared with the other hosts (basewright_core::connectors::graph);
//! this supplies the server's parts: a blocking web client and private files
//! beside the database (`<Entity>.json`, `<Entity>.token.json`, 0600). It runs
//! the shared code to its end on the calling thread.
use basewright_core::connectors::graph::{self, block_on, Answer, Client, Http, NoAnswer, Posted, Store};
use basewright_core::connectors::microsoft365_mail as mail;
use basewright_core::connectors::{Batch, Change, Filed, Puller};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[path = "connector_m365_send.rs"]
mod send;
#[path = "connector_m365_personal.rs"]
pub(crate) mod personal;
pub use graph::*;

/// Where an entity's settings file is: `<data dir>/connectors/<Entity>.json`.
pub fn settings_path(data_dir: &Path, entity: &str) -> PathBuf {
    data_dir.join("connectors").join(format!("{}.json", entity))
}

/// Where an entity's sign-in is kept: `<data dir>/connectors/<Entity>.token.json`.
/// A file of its own, so a change of settings can never overwrite a token
/// rotated meanwhile.
pub fn token_path(data_dir: &Path, entity: &str) -> PathBuf {
    data_dir.join("connectors").join(format!("{}.token.json", entity))
}

/// Reads an entity's settings, if it has a settings file. The file must be
/// a plain file readable by this user only (mode 0600).
#[cfg_attr(not(test), allow(dead_code))]
pub fn load(data_dir: &Path, entity: &str) -> Result<Option<Settings>, String> {
    read_raw(data_dir, entity)?.map(|v| Settings::parse(&v)).transpose()
}

/// The settings file as it is (with the generic `enabled` and
/// `interval_minutes` the server uses), checked as `load` checks it.
pub fn read_raw(data_dir: &Path, entity: &str) -> Result<Option<Value>, String> {
    read_private(&settings_path(data_dir, entity), entity, "settings")
}

/// The saved sign-in of an entity (refresh token, scopes, account), if any.
pub fn read_token(data_dir: &Path, entity: &str) -> Result<Option<Value>, String> {
    read_private(&token_path(data_dir, entity), entity, "sign-in")
}

/// Saves the sign-in, atomically and privately.
pub fn write_token(data_dir: &Path, entity: &str, v: &Value) -> Result<(), String> {
    check_entity(entity)?;
    crate::remote_access::ensure_dir(&data_dir.join("connectors")).map_err(|_| "cannot prepare the private connectors folder".to_string())?;
    crate::remote_access::write_private(&token_path(data_dir, entity), &v.to_string()).map_err(|_| "cannot save the sign-in".to_string())
}

/// Forgets the sign-in.
pub fn remove_token(data_dir: &Path, entity: &str) -> Result<(), String> {
    check_entity(entity)?;
    match std::fs::remove_file(token_path(data_dir, entity)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("cannot forget the sign-in".into()),
    }
}

fn check_entity(entity: &str) -> Result<(), String> {
    if entity.is_empty() || !entity.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("not an entity name".into());
    }
    Ok(())
}

pub(crate) fn read_private(path: &Path, entity: &str, what: &str) -> Result<Option<Value>, String> {
    check_entity(entity)?;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read the connector {} of {}: {}", what, entity, e)),
    };
    if !meta.is_file() {
        return Err(format!("the connector {} of {} must be a plain file", what, entity));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!("the connector {} of {} must be readable by this user only (mode 0600)", what, entity));
        }
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read the connector {} of {}: {}", what, entity, e))?;
    let v: Value = serde_json::from_str(&text).map_err(|_| format!("the connector {} of {} are not valid JSON", what, entity))?;
    Ok(Some(v))
}

/// The body of a response, refusing one too large.
pub(crate) fn read_body(r: ureq::Response) -> Result<Vec<u8>, GErr> {
    let mut out = vec![];
    r.into_reader().take(BODY_MAX + 1).read_to_end(&mut out).map_err(|e| GErr::Network(e.kind().to_string()))?;
    if out.len() as u64 > BODY_MAX {
        return Err(GErr::Status(200, "responseTooLarge".into()));
    }
    Ok(out)
}

pub(crate) fn agent(reuse_connections: bool) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new().redirects(0)
        .timeout_connect(Duration::from_secs(20)).timeout(Duration::from_secs(120));
    if !reuse_connections {
        builder = builder.max_idle_connections(0).max_idle_connections_per_host(0);
    }
    builder.build()
}

pub(crate) fn retry_after_seconds(r: &ureq::Response) -> Option<Duration> {
    r.header("Retry-After")?.trim().parse().ok().map(Duration::from_secs)
}

/// The server's web client, as the shared code asks for it.
pub struct Web {
    getter: ureq::Agent,
    /// For POSTs (sign-in, sending): keeps no idle connection, so each opens
    /// its own. ureq repeats a request on a pooled connection that has
    /// quietly died only for GET and the like, never a POST; such a POST
    /// can fail with "Network Error".
    poster: ureq::Agent,
}

fn answer(r: Result<ureq::Response, ureq::Error>) -> Result<Answer, String> {
    match r {
        Ok(r) | Err(ureq::Error::Status(_, r)) => Ok(Answer { status: r.status(), retry_after: retry_after_seconds(&r), body: read_body(r) }),
        Err(ureq::Error::Transport(t)) => Err(t.kind().to_string()),
    }
}

fn post_mail(agent: &ureq::Agent, url: &str, token: &str, content_type: &str, body: &str) -> Result<Posted, NoAnswer> {
    match agent.post(url).set("Authorization", &format!("Bearer {token}")).set("Content-Type", content_type).send_bytes(body.as_bytes()) {
        Ok(r) | Err(ureq::Error::Status(_, r)) => {
            let authenticate = r.header("WWW-Authenticate").map(String::from);
            Ok(Posted { answer: Answer { status: r.status(), retry_after: retry_after_seconds(&r), body: read_body(r) }, authenticate })
        }
        Err(ureq::Error::Transport(e)) => Err(match e.kind() {
            ureq::ErrorKind::Dns | ureq::ErrorKind::ProxyConnect => NoAnswer::NotReached(e.kind().to_string()),
            ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme | ureq::ErrorKind::InvalidProxyUrl | ureq::ErrorKind::ProxyUnauthorized => NoAnswer::Refused(e.kind().to_string()),
            _ => NoAnswer::Unsure,
        }),
    }
}

/// Holds this thread, as the web calls here do. The server has no async
/// runtime: `block_on` gives each piece of work the caller's own thread, so
/// nothing else is waiting for it.
fn pause(time: Duration) {
    std::thread::sleep(time);
}

impl Http for Web {
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Answer, String> {
        answer(headers.iter().fold(self.getter.get(url), |r, (k, v)| r.set(k, v)).call())
    }
    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Answer, String> {
        Post(&self.poster).post_form(url, form).await
    }
    async fn post_mail(&self, url: &str, token: &str, content_type: &str, body: &str) -> Result<Posted, NoAnswer> {
        post_mail(&self.poster, url, token, content_type, body)
    }
    async fn sleep(&self, time: Duration) {
        pause(time);
    }
}

/// Sign-in requests alone, on the caller's agent (calendars, personal sending).
struct Post<'a>(&'a ureq::Agent);

impl Http for Post<'_> {
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Answer, String> {
        answer(headers.iter().fold(self.0.get(url), |r, (k, v)| r.set(k, v)).call())
    }
    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Answer, String> {
        answer(self.0.post(url).send_form(form))
    }
    async fn post_mail(&self, url: &str, token: &str, content_type: &str, body: &str) -> Result<Posted, NoAnswer> {
        post_mail(self.0, url, token, content_type, body)
    }
    async fn sleep(&self, time: Duration) {
        pause(time);
    }
}

pub(crate) fn device_start(agent: &ureq::Agent, t: &Target, scopes: &str) -> Result<DeviceCode, String> {
    block_on(graph::device_start(&Post(agent), t, scopes))
}

pub(crate) fn device_poll(agent: &ureq::Agent, t: &Target, device_code: &str) -> Poll {
    block_on(graph::device_poll(&Post(agent), t, device_code))
}

pub(crate) fn refresh_request(agent: &ureq::Agent, url: &str, client_id: &str, refresh: &str, scopes: &str, allow: Option<&dyn Fn() -> bool>) -> Result<Value, Value> {
    block_on(graph::refresh_request(&Post(agent), url, client_id, refresh, scopes, allow))
}

pub(crate) fn access_token(v: &Value) -> Option<(String, Instant)> {
    let (token, life) = graph::access_token(v)?;
    Some((token, Instant::now().checked_add(life)?))
}

/// Where the settings and the sign-in come from.
#[cfg_attr(not(test), allow(dead_code))]
pub enum Source {
    Dir(PathBuf),
    Fixed { settings: Value, token: Mutex<Option<Value>> },
}

impl Store for Source {
    fn raw(&self, entity: &str) -> Result<Value, String> {
        match self {
            Source::Fixed { settings, .. } => Ok(settings.clone()),
            Source::Dir(d) => read_raw(d, entity)?.ok_or_else(|| format!("{} has no connector settings yet", entity)),
        }
    }
    fn signed_in(&self, entity: &str) -> Result<Option<Value>, String> {
        match self {
            Source::Fixed { token, .. } => Ok(token.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            Source::Dir(d) => read_token(d, entity),
        }
    }
    fn store_sign_in(&self, entity: &str, v: &Value) -> Result<(), String> {
        match self {
            Source::Fixed { token, .. } => {
                *token.lock().unwrap_or_else(|e| e.into_inner()) = Some(v.clone());
                Ok(())
            }
            Source::Dir(d) => write_token(d, entity, v),
        }
    }
    fn remove_sign_in(&self, entity: &str) -> Result<(), String> {
        match self {
            Source::Fixed { token, .. } => {
                *token.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Ok(())
            }
            Source::Dir(d) => remove_token(d, entity),
        }
    }
}

/// The Microsoft 365 mail puller: the shared client, and sending.
pub struct MailPuller {
    client: Client<Web, Source>,
    pub(crate) personal: Option<personal::PersonalSending>,
}

impl Deref for MailPuller {
    type Target = Client<Web, Source>;
    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

impl DerefMut for MailPuller {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.client
    }
}

impl MailPuller {
    fn new(source: Source) -> MailPuller {
        MailPuller { client: Client::new(Web { getter: agent(true), poster: agent(false) }, source), personal: None }
    }
    /// Reads each entity's settings from `<data_dir>/connectors/<Entity>.json`.
    pub fn from_dir(data_dir: PathBuf) -> MailPuller {
        let personal = personal::PersonalSending::new(&data_dir);
        let mut puller = MailPuller::new(Source::Dir(data_dir));
        puller.personal = Some(personal);
        puller
    }
    /// The same settings (a settings file's JSON) for every entity, with the
    /// sign-in kept in memory (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_settings(settings: Value) -> MailPuller {
        MailPuller::new(Source::Fixed { settings, token: Mutex::new(None) })
    }
    /// The same, signed in already (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_token(self, token: Value) -> MailPuller {
        if let Source::Fixed { token: t, .. } = &self.store {
            *t.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
        }
        self
    }

    fn raw(&self, entity: &str) -> Result<Value, String> {
        self.store.raw(entity)
    }

    /// Personal senders belong to the tenant of the signed-in admin sending
    /// connector, or of its app registration. A workspace with conflicting admin tenants has no single tenant.
    pub(crate) fn admin_tenant(&self, contract: &Value) -> Result<Option<String>, String> {
        let mut tenant = None;
        for (entity, def) in contract["entities"].as_object().into_iter().flatten() {
            if basewright_core::connectors::sending::connector_of(def) != Some(NAME) {
                continue;
            }
            let tid = match self.raw(entity) {
                // an app registration belongs to the tenant it names
                Ok(raw) if auth_mode(&raw) == "app" => raw["tenant_id"].as_str().map(|t| t.trim().to_ascii_lowercase()).filter(|t| is_tenant_id(t)),
                raw => match self.signed_in(entity)?.and_then(|saved| saved["tid"].as_str().filter(|s| !s.is_empty()).map(String::from)) {
                    Some(tid) => { raw?; Some(tid) }
                    None => None,
                },
            };
            let Some(tid) = tid else { continue };
            if tenant.as_ref().is_some_and(|current| *current != tid) {
                return Ok(None);
            }
            tenant = Some(tid);
        }
        Ok(tenant)
    }

    // The shared client's calls, run to their end here.

    fn token(&self, entity: &str, s: &Settings) -> Result<String, GErr> {
        block_on(self.client.token(entity, s))
    }
    fn get(&self, entity: &str, s: &Settings, url: &str) -> Result<Value, GErr> {
        block_on(self.client.get(entity, s, url))
    }
    pub(crate) fn check_sign_in(&self, entity: &str, checked: &Value) -> Result<(), GErr> {
        block_on(self.client.check_sign_in(entity, checked))
    }
    #[cfg(test)]
    pub(crate) fn token_request(&self, url: &str, form: &[(&str, &str)]) -> Result<Value, Value> {
        block_on(graph::token_request(&self.http, url, form, None))
    }
    pub fn device_start(&self, t: &Target, scopes: &str) -> Result<DeviceCode, String> {
        block_on(graph::device_start(&self.http, t, scopes))
    }
    pub fn device_poll(&self, t: &Target, device_code: &str) -> Poll {
        block_on(graph::device_poll(&self.http, t, device_code))
    }
    pub fn account(&self, t: &Target, access_token: &str) -> Result<(String, String), String> {
        block_on(self.client.account(t, access_token))
    }
    pub fn detect(&self, entity: &str, s: &Settings, address: &str) -> Result<Mailbox, Refused> {
        block_on(self.client.detect(entity, s, address))
    }
    pub fn choices(&self, entity: &str, s: &Settings) -> Result<Value, String> {
        block_on(self.client.choices(entity, s))
    }
    pub fn check_connection(&self, entity: &str) -> Result<String, String> {
        block_on(self.client.check_connection(entity))
    }
}

impl Puller for MailPuller {
    fn connector(&self) -> &'static str {
        mail::NAME
    }
    fn next(&self, entity: &str, options: &Map<String, Value>, position: &BTreeMap<String, String>, filed: Filed) -> Result<Batch, String> {
        let mut changes = vec![];
        let page = block_on(self.client.next(entity, options, position, filed, &mut changes))?;
        Ok(Batch { changes, position: page.position, more: page.more })
    }
    fn fetch(&self, entity: &str, options: &Map<String, Value>, ids: &[String], filed: Filed) -> Result<Vec<Change>, String> {
        let mut changes = vec![];
        block_on(self.client.fetch(entity, options, ids, filed, &mut changes))?;
        Ok(changes)
    }
}
