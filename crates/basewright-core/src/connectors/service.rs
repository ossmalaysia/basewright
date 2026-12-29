//! The connector service of the host (settings, status, check, sync
//! now), shared by REST and MCP like backups (`backups.rs`). Reading the
//! status needs build scope; anything that changes or runs something needs
//! owner scope. The host returns public fields only: never a secret.
use super::sending::SendAuthority;
use crate::auth::{Actor, Scope, Via};
use crate::remote_access::Refusal;
use crate::App;
use serde_json::{json, Value};
use std::{cell::RefCell, collections::{BTreeMap, BTreeSet}, sync::Arc};

pub trait Host: Send + Sync {
    /// `action`: status or restart_jobs (all entities, `entity` None); for one entity:
    /// settings, check, sync, reread (mark items to be read again;
    /// `{"since": date}` optional), connect (start a sign-in), connect_state,
    /// disconnect, mailboxes (the choices after sign-in; `{"verify": address}`
    /// checks one address; `{"configured": true}` lists mailboxes set up for reading).
    fn call(&self, contract: &Value, action: &str, entity: Option<&str>, body: &Value) -> Result<Value, Refusal>;

    /// What this host sends with, if it did not register a sender for the whole program.
    fn sender(&self) -> Option<&(dyn super::sending::Sender + 'static)> { None }
    fn send_from(&self, _entity: &str) -> Vec<String> { vec![] }
    fn personal_from(&self, _app: &App, _connector: &str, _mailbox: &str, _authority: &SendAuthority) -> Result<bool, String> { Ok(false) }
    fn user_removed(&self, _db: &crate::Connection, _user: &str) {}
    fn personal_sending(&self, _app: &App, _user: &str, _admin: bool, _method: &str, _path: &[&str]) -> Result<Value, Refusal> {
        Ok(json!({"available": false}))
    }
    fn stalled_since(&self) -> Option<u64> { None }
    /// Null on a host without a background job loop to show.
    fn jobs_status(&self, _app: &App) -> Value { no_jobs() }
}

pub const JOB_INTERVAL_SECONDS: u64 = 30;

fn no_jobs() -> Value {
    json!({"state": "not_started", "last_tick": null, "interval_seconds": JOB_INTERVAL_SECONDS,
        "stalled_since": null, "last_error": null, "restarts": 0,
        "queue": {"waiting": null, "oldest_at": null}, "rows": []})
}

thread_local! {
    static HOST: RefCell<Option<Arc<dyn Host>>> = const { RefCell::new(None) };
}

pub fn set_host(host: Option<Arc<dyn Host>>) {
    HOST.with(|h| *h.borrow_mut() = host);
}

pub(super) fn host() -> Option<Arc<dyn Host>> {
    HOST.with(|h| h.borrow().clone())
}

pub(super) fn send_from(entity: &str) -> Vec<String> {
    HOST.with(|h| h.borrow().as_ref().map(|host| host.send_from(entity)).unwrap_or_default())
}

pub(super) fn personal_from(app: &App, connector: &str, mailbox: &str, authority: &SendAuthority) -> Result<bool, String> {
    HOST.with(|h| h.borrow().as_ref().map_or(Ok(false), |host| host.personal_from(app, connector, mailbox, authority)))
}

pub(crate) fn user_removed(db: &crate::Connection, user: &str) {
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            host.user_removed(db, user);
        }
    });
}

pub(super) fn stalled_since() -> Option<u64> {
    HOST.with(|h| h.borrow().as_ref().and_then(|host| host.stalled_since()))
}

pub(crate) fn status(actor: &Actor, app: &App) -> Result<Value, Refusal> {
    let mut status = call(actor, &app.contract, "status", None, &Value::Null)?;
    if crate::remote_access::is_admin(actor) {
        let jobs = jobs(actor, app)?;
        if !jobs.is_null() {
            status["jobs"] = jobs;
        }
    }
    Ok(status)
}

pub(crate) fn jobs(actor: &Actor, app: &App) -> Result<Value, Refusal> {
    if actor.scope < Scope::Build || !crate::remote_access::is_admin(actor) {
        return Err((403, "forbidden", "Background jobs are shown to admins with build scope or higher".into()));
    }
    Ok(HOST.with(|h| h.borrow().as_ref().map_or_else(no_jobs, |host| host.jobs_status(app))))
}

pub(crate) fn personal_sending(app: &App, actor: &Actor, method: &str, path: &[&str], body: &str) -> Result<Value, Refusal> {
    if actor.key || actor.via != Via::Screen {
        return Err((403, "screen_only", "Manage personal sending connections in Settings > Connectors on the screen".into()));
    }
    if !crate::users::exists(&app.db, &actor.name) {
        return Err((403, "forbidden", "Sign in as a staff user to manage personal sending connections".into()));
    }
    if method == "POST" && !body.trim().is_empty() && serde_json::from_str::<Value>(body).ok() != Some(json!({})) {
        return Err((400, "bad_request", "Microsoft supplies the address after you sign in".into()));
    }
    let admin = crate::remote_access::is_admin(actor);
    HOST.with(|h| match h.borrow().as_ref() {
        Some(host) => host.personal_sending(app, &actor.name, admin, method, path),
        None if method == "GET" && path.is_empty() => Ok(json!({"available": false})),
        None => Err((409, "unavailable", "Personal sending connections need the native Basewright server".into())),
    })
}

/// The connector entities of a contract: (entity, connector).
pub fn entities(contract: &Value) -> Vec<(String, String)> {
    contract
        .get("entities")
        .and_then(|e| e.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(n, d)| super::source_of(d).map(|c| (n.clone(), c.to_string())))
        .collect()
}

/// The settings and status list includes entities that only send.
pub fn configured(contract: &Value) -> Vec<(String, String)> {
    contract["entities"].as_object().into_iter().flatten()
        .filter_map(|(n, d)| super::source_of(d).or_else(|| super::sending::connector_of(d)).map(|c| (n.clone(), c.to_string())))
        .collect()
}

/// The addresses available for assignment, without requiring a provider round trip.
pub(crate) fn employee_mailboxes(contract: &Value) -> Vec<String> {
    HOST.with(|h| {
        let host = h.borrow();
        let Some(host) = host.as_ref() else { return vec![] };
        let mut addresses = BTreeSet::new();
        for (entity, def) in contract["entities"].as_object().into_iter().flatten() {
            if !super::mail_source(def) {
                continue;
            }
            let Ok(list) = host.call(contract, "mailboxes", Some(entity), &json!({"configured": true})) else { continue };
            addresses.extend(list["choices"].as_array().into_iter().flatten()
                .filter_map(|choice| choice["address"].as_str())
                .filter(|address| super::mailbox_address(address))
                .map(str::to_ascii_lowercase));
        }
        addresses.into_iter().collect()
    })
}

pub(crate) fn employee_send_addresses(contract: &Value) -> BTreeMap<&str, BTreeSet<String>> {
    let mut addresses = BTreeMap::<_, BTreeSet<_>>::new();
    for (entity, def) in contract["entities"].as_object().into_iter().flatten() {
        let Some(connector) = super::sending::connector_of(def) else { continue };
        addresses.entry(connector).or_default().extend(send_from(entity).into_iter()
            .map(|address| address.to_ascii_lowercase())
            .filter(|address| super::sending::employee_send_as(entity, def, address).is_ok()));
    }
    addresses
}

pub fn call(actor: &Actor, contract: &Value, action: &str, entity: Option<&str>, body: &Value) -> Result<Value, Refusal> {
    let scope = if action == "status" { Scope::Build } else { Scope::Owner };
    if actor.scope < scope {
        let message = if action == "restart_jobs" { "Restarting background jobs needs owner scope" } else {
            "connector status needs build scope; changing settings, checking, syncing and reading again need owner scope"
        };
        return Err((403, "forbidden", message.into()));
    }
    if let Some(ent) = entity {
        match contract.get("entities").and_then(|e| e.get(ent)) {
            None => return Err((404, "unknown_entity", format!("unknown entity `{}`", ent))),
            Some(d) if super::source_of(d).is_none() && !(matches!(action, "settings" | "connect" | "connect_state" | "disconnect" | "mailboxes") && super::sending::connector_of(d).is_some()) => return Err((422, "not_a_connector_entity", format!("{} has no `source`: it is not filled by a connector", ent))),
            _ => {}
        }
    }
    HOST.with(|h| match h.borrow().as_ref() {
        Some(host) => host.call(contract, action, entity, body),
        None if action == "status" => Ok(json!({
            "available": false,
            "note": "Connectors sync only on the native Basewright server. This server validates contracts that use them but does not sync.",
            "connectors": configured(contract).into_iter().map(|(e, c)| json!({"entity": e, "connector": c, "syncs": false, "reason": "this server does not sync"})).collect::<Vec<_>>(),
        })),
        None => Err((409, "unavailable", "connectors sync only on the native Basewright server".into())),
    })
}
