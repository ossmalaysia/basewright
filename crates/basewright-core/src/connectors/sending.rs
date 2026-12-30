//! One row per send attempt. Provider outcomes survive a refused result move.
mod contract;
mod message;
pub(crate) mod preview;
mod quote;
mod queue;

pub(crate) use contract::check;
pub use message::{Attachment, Delivery, NOT_SET_UP, Message, Recipients, Reply, SendAuthority};
pub(crate) use queue::{enqueue, enters_send_state, is_on, list, migrate, stalled_record, DDL};
pub(crate) use queue::wake;
pub use queue::{connection_down, connection_up, last_sent, looked, next_due, personal_connection_notice, prepare, resend_personal, resend_refused, settle, take, take_queued, tick, waiting,
    Claim, Ended, Job, Ready, Settings, Waiting};

use super::{Fact, FactType};
use crate::auth::Actor;
use crate::App;
use serde_json::{Map, Value};
use std::sync::{Arc, RwLock};
use std::time::Duration;

// The header is stored on existing outgoing messages.
pub const TAG_HEADER: &str = "X-Keelson-Send";

const STATES: [&str; 3] = ["sent", "failed", "unknown"];
const MAILBOX_NOT_ALLOWED: &str = "The From mailbox is not allowed to send for this connector";

const fn fact(name: &'static str, kind: FactType) -> Fact {
    Fact { name, kind, always: false }
}

pub(super) static INPUTS: &[Fact] = &[
    fact("from", FactType::Email),
    fact("from_name", FactType::Text),
    fact("subject", FactType::Text),
    fact("text", FactType::Text),
    fact("signature_html", FactType::Text),
    fact("reply_to", FactType::Ref),
    fact("attachments", FactType::File { multiple: true }),
    fact("attach_document", FactType::Ref),
];

pub(super) static RESULTS: &[Fact] = &[
    fact("error", FactType::Text),
    fact("sent_at", FactType::Datetime),
    fact("internet_message_id", FactType::Text),
];

#[derive(Debug)]
pub enum SendOutcome {
    Sent { sent_at: String, message_id: String },
    /// Not sent. Retried (1, 5, 30 minutes) when `code` is 429 or 5xx, or when
    /// `retry_after` is set: a connector marks "nothing reached the provider"
    /// with `retry_after: Some(Duration::ZERO)` and no code.
    Failed { error: String, code: Option<String>, retry_after: Option<Duration> },
    Unknown { error: String },
}

#[derive(Debug)]
pub enum Lookup {
    Found { sent_at: String, message_id: String },
    NotFound { complete: bool },
    CannotLook,
}

/// The host supplies the service that talks to the provider.
pub trait Sender: Send + Sync {
    fn connector(&self) -> &'static str;
    /// The final refusal text that identifies an expired or unusable sign-in.
    fn signin_error(&self) -> Option<&'static str> { None }
    /// Will every send fail with this error until someone changes the connection?
    fn refuses_all(&self, error: &str) -> bool { self.signin_error() == Some(error) }
    /// Check that the connector is signed in and has permission to send.
    fn ready(&self, entity: &str, options: &Map<String, Value>) -> Result<(), String>;
    /// Verify the shared connection and its explicit send-as allowlist for an
    /// employee. Connectors must opt in. Read mailboxes and personal sign-ins
    /// do not grant unattended sending authority.
    fn employee_send_as(&self, _entity: &str, _options: &Map<String, Value>, _mailbox: &str) -> Result<(), String> {
        Err("This connector has no shared sending connection for digital employees".into())
    }
    /// Send from the shared connection after checking its current authority.
    /// A connector must guarantee a threaded reply before opting in to it.
    fn send_employee(&self, entity: &str, options: &Map<String, Value>, message: &Message, require_thread: bool) -> SendOutcome {
        let unavailable = "This connector cannot guarantee a threaded reply";
        let ready = self.employee_send_as(entity, options, &message.from)
            .and_then(|_| if require_thread { Err(unavailable.into()) } else { Ok(()) });
        match ready {
            Ok(()) => self.send(entity, options, message),
            Err(error) => SendOutcome::Failed { error, code: None, retry_after: None },
        }
    }
    /// Select a personal connection for this address. The queue records the
    /// choice before sending and checks shared readiness when there is none.
    fn personal_connection(&self, _app: &App, _entity: &str, _mailbox: &str, _authority: &SendAuthority) -> Result<Option<String>, String> { Ok(None) }
    /// Write `message.tag_header()` on the outgoing mail.
    /// Error text and codes are safe to show, without credentials or mail content.
    fn send(&self, entity: &str, options: &Map<String, Value>, message: &Message) -> SendOutcome;
    fn send_via(&self, _app: &App, entity: &str, options: &Map<String, Value>, message: &Message, _personal: Option<&str>) -> SendOutcome {
        self.send(entity, options, message)
    }
    fn lookup(&self, entity: &str, options: &Map<String, Value>, mailbox: &str, tag: &str, since: &str) -> Lookup;
}

static SENDERS: RwLock<Vec<&'static dyn Sender>> = RwLock::new(Vec::new());

pub fn register_sender(sender: &'static dyn Sender) {
    let mut list = SENDERS.write().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|s| s.connector() == sender.connector()) {
        list.push(sender);
    }
}

/// A sender registered for the whole program, or the one of this turn's host
/// (a Worker may hold several workspaces, each with its own).
enum Found {
    Registered(&'static dyn Sender),
    Host(Arc<dyn super::service::Host>),
}

impl std::ops::Deref for Found {
    type Target = dyn Sender;
    fn deref(&self) -> &Self::Target {
        match self {
            Found::Registered(sender) => *sender,
            Found::Host(host) => host.sender().expect("checked when found"),
        }
    }
}

fn sender(connector: &str) -> Option<Found> {
    let registered = SENDERS.read().unwrap_or_else(|e| e.into_inner()).iter().copied().find(|s| s.connector() == connector);
    registered.map(Found::Registered).or_else(|| {
        super::service::host().filter(|host| host.sender().is_some_and(|s| s.connector() == connector)).map(Found::Host)
    })
}

pub fn connector_of(edef: &Value) -> Option<&str> {
    edef.pointer("/send/connector")?.as_str()
}

pub(crate) fn employee_send_as(entity: &str, def: &Value, mailbox: &str) -> Result<(), String> {
    let connector = connector_of(def).and_then(sender).ok_or("The outgoing mail connector is unavailable")?;
    let options = def["send"].as_object().ok_or("The sending connector has no options")?;
    connector.employee_send_as(entity, options, mailbox)
}

pub(super) fn result_fact(edef: &Value, name: &str) -> Option<&'static Fact> {
    super::find(connector_of(edef)?)?.send_results().iter().find(|f| f.name == name)
}

/// At the send move: the record a `to: attach_document` or `to: reply_to` field names must be one
/// the person making the move may read, or its document or thread would go out under their name.
pub(crate) fn check_refs(db: &crate::Connection, contract: &Value, edef: &Value, actor: &Actor, rec: &Value) -> Result<(), crate::ApiErr> {
    for (f, def) in to_fields(edef) {
        let what = match text(def, "to") { "attach_document" => "attached", "reply_to" => "answered", _ => continue };
        let id = text(rec, f);
        if id.is_empty() { continue; }
        let target = text(def, "entity");
        let refused = || (403, "not_allowed", format!("You cannot read the {} {} by this email", target, what), Some(f.clone()));
        let found = crate::get_one(db, target, id).map_err(|_| refused())?;
        if !crate::access::can(db, contract, &contract["entities"][target], actor, "read", &found) {
            return Err(refused());
        }
    }
    Ok(())
}

fn to_fields(edef: &Value) -> Vec<(&String, &Value)> {
    ["fields", "computed"].into_iter().flat_map(|k| edef[k].as_object().into_iter().flatten()).filter(|(_, d)| d.get("to").is_some()).collect()
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn fills_result(actor: &Actor, edef: &Value, field: &str, old: &Value, new: &Map<String, Value>) -> bool {
    let Some(connector) = connector_of(edef) else { return false };
    let stage = text(&edef["lifecycle"], "field");
    let to = new.get(stage).and_then(Value::as_str).unwrap_or("");
    super::is_connector(actor) && actor.name == format!("connector:{}", connector)
        && result_fact(edef, text(&edef["fields"][field], "from")).is_some()
        && STATES.iter().any(|state| edef["send"]["results"][state] == to)
        && contract::moves(edef).any(|m| contract::from(m, text(old, stage)) && m["to"] == to && contract::allows_connector(m))
}
