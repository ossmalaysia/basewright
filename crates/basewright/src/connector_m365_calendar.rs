//! The native server's parts of Microsoft 365 calendars: a blocking web client
//! and private files. What is asked of Microsoft and how is shared with the
//! other hosts (basewright_core::calendars::microsoft).
use crate::{connector_m365 as m365, remote_access};
use basewright_core::{
    calendars::{
        microsoft::{not_done, Failure, Flow, Microsoft, Vault, Web},
        Account, Choice, Destination, Event, Guest, Outcome, Provider, Remote, RemoteEvent,
    },
    connectors::graph::{block_on, Answer, Http, NoAnswer, Posted},
    file_lock::FileLock,
    unix_millis,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};

type Result<T> = std::result::Result<T, Failure>;

pub(crate) struct MicrosoftCalendar(Microsoft<Calls, Files>);

impl MicrosoftCalendar {
    pub(crate) fn new(private_data: &Path, target: m365::Target) -> Self {
        // Disable pooled connections so the HTTP client cannot replay a write.
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .max_idle_connections(0)
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build();
        let files = Files { dir: private_data.join("connectors"), flows: Mutex::default() };
        Self(Microsoft::new(Calls(agent), files, target))
    }

    pub(crate) fn sign_in(&self, account: &Account, start: bool) -> Outcome<basewright_core::calendars::service::SignIn> {
        block_on(self.0.sign_in(account, start))
    }

    pub(crate) fn remove_sign_in(&self, account: &Account) -> Outcome<()> {
        block_on(self.0.remove_sign_in(account))
    }

    #[cfg(test)]
    fn connect(&self, account: &Account, user: &str, address: &str, refresh: &str) -> Outcome<bool> {
        block_on(self.0.connect(account, user, address, refresh))
    }
}

struct Calls(ureq::Agent);

impl Web for Calls {
    fn http(&self) -> impl Http + '_ {
        m365::Post(&self.0)
    }

    async fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> std::result::Result<Posted, NoAnswer> {
        let request = headers.iter().fold(self.0.request(method, url), |r, (k, v)| r.set(k, v));
        match body.map_or_else(|| request.clone().call(), |body| request.clone().send_string(body)) {
            Ok(r) | Err(ureq::Error::Status(_, r)) => {
                let authenticate = r.header("WWW-Authenticate").map(String::from);
                let answer = Answer { status: r.status(), retry_after: retry_after(&r), body: m365::read_body(r) };
                Ok(Posted { answer, authenticate })
            }
            // Connection setup failures occur before the request can be sent.
            Err(ureq::Error::Transport(e)) => Err(match e.kind() {
                ureq::ErrorKind::Dns
                | ureq::ErrorKind::ProxyConnect
                | ureq::ErrorKind::ConnectionFailed => NoAnswer::NotReached(e.kind().to_string()),
                _ => NoAnswer::Unsure,
            }),
        }
    }
}

fn retry_after(response: &ureq::Response) -> Option<Duration> {
    m365::retry_after_seconds(response).or_else(|| {
        let date = httpdate::parse_http_date(response.header("Retry-After")?.trim()).ok()?;
        Some(date.duration_since(SystemTime::now()).unwrap_or_default())
    })
}

/// Each account's sign-in in a private file. Sign-ins in progress are in memory.
struct Files {
    dir: PathBuf,
    flows: Mutex<HashMap<String, Flow>>,
}

impl Files {
    // The punctuation keeps this namespace distinct from every entity name.
    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("calendar-account-{id}.token.json"))
    }

    fn flows(&self) -> std::sync::MutexGuard<'_, HashMap<String, Flow>> {
        self.flows.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Vault for Files {
    type Turn<'a> = FileLock;

    async fn turn(&self, id: &str, wait: bool) -> Result<FileLock> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(not_done(false));
        }
        remote_access::ensure_dir(&self.dir).map_err(|_| not_done(true))?;
        let file =
            remote_access::file_lock(&self.dir.join(format!("calendar-account-{id}.lock")), !wait)
                .map_err(|_| not_done(true))?;
        // std's file lock also works on non-Unix platforms.
        #[cfg(not(unix))]
        if wait { file.lock().map_err(|_| not_done(true))?; }
        else { file.try_lock().map_err(|_| not_done(true))?; }
        Ok(file)
    }

    fn read(&self, id: &str) -> Result<Option<Value>> {
        m365::read_private(&self.path(id), id, "calendar sign-in").map_err(|_| not_done(false))
    }

    fn save(&self, id: &str, sign_in: &Value) -> Result<()> {
        remote_access::write_private(&self.path(id), &sign_in.to_string()).map_err(|_| not_done(true))
    }

    fn remove(&self, id: &str) -> Result<()> {
        match fs::remove_file(self.path(id)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(not_done(true)),
            _ => Ok(()),
        }
    }

    fn flow(&self, id: &str) -> Option<Flow> {
        self.flows().get(id).cloned()
    }

    fn save_flow(&self, id: &str, flow: &Flow) -> Result<()> {
        let now = unix_millis() as i64;
        let mut flows = self.flows();
        flows.retain(|_, flow| flow.expires_at > now);
        flows.insert(id.into(), flow.clone());
        Ok(())
    }

    fn remove_flow(&self, id: &str) {
        self.flows().remove(id);
    }
}

/// The shared calls, each run to its end on the calling thread.
impl Provider for MicrosoftCalendar {
    fn list_calendars(&self, account: &Account) -> Outcome<Vec<Choice>> {
        block_on((&&self.0).list_calendars(account))
    }
    fn find_by_tag(&self, to: Destination<'_>, tag: &str) -> Outcome<Option<RemoteEvent>> {
        block_on((&&self.0).find_by_tag(to, tag))
    }
    fn get(&self, to: Destination<'_>, id: &str) -> Outcome<RemoteEvent> {
        block_on((&&self.0).get(to, id))
    }
    fn create(&self, to: Destination<'_>, tag: &str, transaction_id: &str, event: &Event, app_title: &str, offset_min: i32) -> Outcome<RemoteEvent> {
        block_on((&&self.0).create(to, tag, transaction_id, event, app_title, offset_min))
    }
    fn update(&self, to: Destination<'_>, id: &str, revision: Option<&str>, event: &Event, guests: &[Guest], offset_min: i32) -> Outcome<()> {
        block_on((&&self.0).update(to, id, revision, event, guests, offset_min))
    }
    fn delete(&self, to: Destination<'_>, id: &str, revision: Option<&str>) -> Outcome<()> {
        block_on((&&self.0).delete(to, id, revision))
    }
}

#[cfg(test)]
#[path = "connector_m365_calendar_tests.rs"]
mod tests;
