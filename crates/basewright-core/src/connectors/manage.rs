//! What every host does with a mail connector's settings, sign-in and status:
//! which settings may change and how, why an entity does not sync, what a run
//! leaves behind and whom it tells. The host keeps the settings (files on the
//! native server, encrypted rows on Cloudflare), says when to run, and stops
//! two changes from overlapping.
use super::graph::{self as m365, Client, Http, Store};
use super::{microsoft365_mail, sending, Report};
use crate::remote_access::Refusal;
use crate::{App, Connection};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Sync failing this long tells the admins.
pub const ALERT_AFTER_MS: u64 = 15 * 60 * 1000;
/// Default minutes between runs.
pub const DEFAULT_INTERVAL: u64 = 2;
/// At most this many failed items are listed in the status.
pub const FAILED_LISTED: usize = 20;
/// The settings a caller may change. `login_url` and `graph_url` (tests
/// only) are never taken from a request.
pub const SETTABLE: [&str; 12] = ["send_from", "auth", "mailboxes", "signin_client_id", "signin_tenant", "tenant_id", "client_id", "client_secret", "mailbox", "start_date", "interval_minutes", "enabled"];
/// Never taken from a request: the test addresses, and the sign-in itself
/// (only a sign-in makes one).
pub const IGNORED: [&str; 3] = ["login_url", "graph_url", "refresh_token"];

pub fn bad(msg: impl Into<String>) -> Refusal {
    (400, "invalid_settings", msg.into())
}

pub fn signin_reason(error: Option<&str>) -> Option<&str> {
    error?.strip_prefix(m365::RECONNECT)?.strip_prefix(" (")?.strip_suffix(')')
        .filter(|why| !why.is_empty() && *why != "Microsoft no longer accepts the saved sign-in")
}

pub fn sign_in_id(token: Option<&Value>) -> Option<&Value> {
    token.map(|t| &t["connected_at"])
}

/// What the status file keeps.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct State {
    pub last_run: Option<String>,
    pub last_success: Option<String>,
    pub last_error: Option<String>,
    pub last_counts: Option<Value>,
    pub totals: [u64; 4],
    pub failing_since: Option<u64>,
    pub failing_alerted: bool,
    pub had_failed_items: bool,
    /// Mailboxes that fail while the others are read: since when, and whether the admins were told.
    pub failing_mailboxes: BTreeMap<String, (u64, bool)>,
    pub next_run: Option<u64>,
    /// The saved sign-in was refused: someone must sign in again.
    pub reconnect_needed: bool,
    /// Resume eligible approved emails after a send-only sign-in recovers.
    pub resend_pending: bool,
}

impl State {
    pub fn parse(v: &Value) -> State {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
        let t = |k: &str| v.pointer(&format!("/totals/{}", k)).and_then(|x| x.as_u64()).unwrap_or(0);
        State {
            last_run: s("last_run"),
            last_success: s("last_success"),
            last_error: s("last_error"),
            last_counts: v.get("last_counts").filter(|c| c.is_object()).cloned(),
            totals: [t("created"), t("updated"), t("removed"), t("failed")],
            failing_since: v.get("failing_since").and_then(|x| x.as_u64()),
            failing_alerted: v.get("failing_alerted").and_then(|x| x.as_bool()).unwrap_or(false),
            had_failed_items: v.get("had_failed_items").and_then(|x| x.as_bool()).unwrap_or(false),
            failing_mailboxes: v["failing_mailboxes"].as_object().into_iter().flatten()
                .filter_map(|(m, f)| Some((m.clone(), (f["since"].as_u64()?, f["alerted"].as_bool().unwrap_or(false))))).collect(),
            next_run: v.get("next_run").and_then(|x| x.as_u64()),
            reconnect_needed: v.get("reconnect_needed").and_then(|x| x.as_bool()).unwrap_or(false),
            resend_pending: v.get("resend_pending").and_then(Value::as_bool).unwrap_or(false),
        }
    }
    pub fn value(&self) -> Value {
        json!({
            "last_run": self.last_run, "last_success": self.last_success, "last_error": self.last_error, "last_counts": self.last_counts,
            "totals": {"created": self.totals[0], "updated": self.totals[1], "removed": self.totals[2], "failed": self.totals[3]},
            "failing_since": self.failing_since, "failing_alerted": self.failing_alerted, "had_failed_items": self.had_failed_items, "next_run": self.next_run,
            "failing_mailboxes": self.failing_mailboxes.iter().map(|(m, (since, alerted))| (m.clone(), json!({"since": since, "alerted": alerted}))).collect::<Map<_, _>>(),
            "reconnect_needed": self.reconnect_needed,
            "resend_pending": self.resend_pending,
        })
    }
}

/// A date `YYYY-MM-DD`, optionally followed by a time (`T...`).
pub fn valid_since(s: &str) -> bool {
    let s = s.trim();
    let b = s.as_bytes();
    s.len() >= 10
        && s.is_char_boundary(10)
        && b[..10].iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
        && (s.len() == 10 || b[10] == b'T' || b[10] == b' ')
}

/// Never a secret in a message, whatever the source said.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for s in secrets.iter().filter(|s| s.len() >= 4) {
        out = out.replace(s.as_str(), "(hidden)");
    }
    out
}

/// An error as the end of a sentence.
pub fn sentence(error: &str) -> String {
    let e = error.trim();
    if e.ends_with(['.', '!', '?']) { e.to_string() } else { format!("{}.", e) }
}

/// A notification for every admin, in the app and as a push to their
/// devices, once (a stable id per event).
pub fn notify(db: &Connection, ent: &str, kind: &str, at: &str, title: &str, body: &str) {
    crate::push::notify_admins(db, &format!("connector-{}-{}-{}", ent, kind, at), title, body, "#/Connectors");
}

/// The failed items of an entity (at most `FAILED_LISTED`) and how many there are.
pub fn failed(db: Option<&Connection>, ent: &str) -> (Vec<Value>, i64) {
    let Some(db) = db else { return (vec![], 0) };
    let count: i64 = db.query_row("SELECT COUNT(*) FROM _connector_items WHERE entity = ?1 AND error IS NOT NULL", crate::params![ent], |r| r.get(0)).unwrap_or(0);
    let items = db
        .prepare("SELECT provider_id, error, last_seen FROM _connector_items WHERE entity = ?1 AND error IS NOT NULL ORDER BY last_seen DESC, provider_id LIMIT ?2")
        .and_then(|mut st| {
            st.query_map(crate::params![ent, FAILED_LISTED as i64], |r| Ok(json!({"id": r.get::<_, String>(0)?, "error": r.get::<_, String>(1)?, "at": r.get::<_, String>(2)?})))
                .map(|it| it.filter_map(|x| x.ok()).collect::<Vec<_>>())
        })
        .unwrap_or_default();
    (items, count)
}

pub fn interval(raw: Option<&Value>) -> u64 {
    raw.and_then(|r| r.get("interval_minutes")).and_then(|i| i.as_u64()).filter(|i| *i >= 1).unwrap_or(DEFAULT_INTERVAL)
}

/// The settings as anyone with the status may see them: no secret.
pub fn public(raw: Option<&Value>, can_send_from: &[String]) -> Value {
    let r = raw.cloned().unwrap_or(Value::Null);
    let text = |k: &str| r.get(k).and_then(|v| v.as_str()).map(|s| json!(s)).unwrap_or(Value::Null);
    json!({
        "auth": m365::auth_mode(&r),
        "mailboxes": m365::mailboxes_of(&r).iter().map(m365::Mailbox::public_value).collect::<Vec<_>>(),
        "signin_client_id": text("signin_client_id"), "signin_tenant": text("signin_tenant"),
        "signin_default_client": !m365::DEFAULT_CLIENT_ID.is_empty(),
        "tenant_id": text("tenant_id"), "client_id": text("client_id"), "mailbox": text("mailbox"), "start_date": text("start_date"),
        "interval_minutes": interval(raw), "enabled": r.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false),
        "send_from": r.get("send_from").cloned().unwrap_or_else(|| json!([])),
        "can_send_from": can_send_from,
        "client_secret_set": r.get("client_secret").and_then(|s| s.as_str()).map(|s| !s.is_empty()).unwrap_or(false),
    })
}

/// Why the settings do not let this entity sync now, if they do not.
pub fn blocked(raw: Option<&Value>, signed_in: bool, reconnect_needed: bool) -> Option<String> {
    let Some(raw) = raw else {
        return Some(match m365::target_of(&json!({})) {
            Err(e) => e,
            Ok(_) => "not set up yet: sign in with Microsoft".into(),
        });
    };
    if m365::auth_mode(raw) == "signin" {
        if let Err(e) = m365::target_of(raw) {
            return Some(e);
        }
        if !signed_in {
            return Some("not connected: sign in with Microsoft".into());
        }
        if reconnect_needed {
            return Some(format!("{}: Microsoft no longer accepts the saved sign-in", m365::RECONNECT));
        }
    } else if let Err(e) = m365::Settings::parse(raw) {
        return Some(format!("settings incomplete: {}", e.trim_start_matches("the connector settings are ")));
    }
    if m365::mailboxes_of(raw).is_empty() {
        return Some("no mailbox chosen yet".into());
    }
    if raw.get("start_date").and_then(|d| d.as_str()).filter(|d| !d.trim().is_empty()).is_none() {
        return Some("no start date: nothing is read until one is set".into());
    }
    if raw.get("enabled").and_then(|e| e.as_bool()) != Some(true) {
        return Some("turned off".into());
    }
    None
}

/// Does this entity send through Microsoft 365, and read nothing?
pub fn send_only(edef: &Value) -> bool {
    sending::connector_of(edef) == Some(m365::NAME) && super::source_of(edef).is_none()
}

/// Does this entity use a person's sign-in, not an app registration?
pub fn uses_sign_in(raw: Option<&Value>) -> bool {
    m365::auth_mode(raw.unwrap_or(&Value::Null)) == "signin"
}

/// An entity that now uses an app registration needs no one to sign in again.
/// What an entity that only sends could not send for that reason is sent
/// again. Answers whether the state changed.
pub fn left_sign_in(st: &mut State, raw: Option<&Value>, send_only: bool) -> bool {
    if !st.reconnect_needed || uses_sign_in(raw) { return false; }
    st.reconnect_needed = false;
    if send_only {
        st.last_error = None;
        st.resend_pending = true;
    }
    true
}

/// Why an entity that only sends cannot send now, if it cannot. `ready`: what the client says.
pub fn send_blocked(st: &State, raw: Option<&Value>, ready: Result<(), String>) -> Option<String> {
    if !st.reconnect_needed || !uses_sign_in(raw) { return ready.err(); }
    let why = signin_reason(st.last_error.as_deref()).map(|why| format!(" ({})", why)).unwrap_or_default();
    Some(format!("Microsoft no longer accepts the saved sign-in{}. Sign in again so emails can be sent.", why))
}

/// What a look at the sign-in of an entity that only sends has changed.
#[derive(Debug, PartialEq)]
pub enum SendConnection {
    Same,
    /// Refused; the words for the admins.
    Down(String),
    Up,
}

impl SendConnection {
    pub fn tell(&self, app: &App, ent: &str) -> Result<(), crate::ApiErr> {
        match self {
            SendConnection::Same => Ok(()),
            SendConnection::Down(body) => sending::connection_down(app, ent, body),
            SendConnection::Up => sending::connection_up(app, ent),
        }
    }
}

/// Minutes until the next look at a sign-in.
pub fn send_check_minutes(answer: &Result<(), m365::GErr>) -> u64 {
    match answer {
        Ok(()) | Err(m365::GErr::Reconnect(_)) => 60,
        Err(_) => 5,
    }
}

/// Notes in the state whether the sign-in still works. `refused_send`: a send was just refused for it.
pub fn note_send_check(st: &mut State, contract: &Value, ent: &str, token: Option<&Value>, secrets: &[String], answer: &Result<(), m365::GErr>, refused_send: bool) -> SendConnection {
    let before = st.reconnect_needed;
    let refused = matches!(answer, Err(m365::GErr::Reconnect(_)));
    if let Err(e @ m365::GErr::Reconnect(_)) = answer {
        st.last_error = Some(redact(&e.words(), secrets));
        st.reconnect_needed = true;
    } else if refused_send {
        st.reconnect_needed = true;
    } else if answer.is_ok() {
        st.resend_pending |= st.reconnect_needed;
        st.reconnect_needed = false;
        st.last_error = None;
    }
    if st.reconnect_needed && (refused_send || refused) {
        let for_account = token.and_then(|t| ["address", "name"].into_iter().find_map(|f|
            t["account"][f].as_str().filter(|a| !a.is_empty()))).map(|a| format!(" for {}", a)).unwrap_or_default();
        let why = signin_reason(st.last_error.as_deref()).map(|why| format!(": {}", why)).unwrap_or_default();
        let title = contract["entities"][ent]["title"].as_str().unwrap_or(ent);
        return SendConnection::Down(format!("Emails cannot be sent. Microsoft no longer accepts the saved sign-in{}{}. Sign in again in Settings > Connectors > {}. Approved emails that fail only because of the sign-in are sent again automatically after that if still eligible.",
            for_account, why, title));
    }
    if before && !st.reconnect_needed { SendConnection::Up } else { SendConnection::Same }
}

/// The addresses an owner chose to send from.
pub fn send_from(raw: Option<&Value>) -> Vec<String> {
    raw.and_then(|r| r["send_from"].as_array()).into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
}

/// Sends again what failed only because of the sign-in, now that it works.
/// `personal`: addresses with a connection of their own, left to those.
pub fn resend(app: &App, ent: &str, raw: Option<&Value>, token: Option<&Value>, personal: &[&str], now: i64) -> Result<(), crate::ApiErr> {
    let choices = m365::can_send_from(raw.unwrap_or(&Value::Null), token);
    sending::connection_up(app, ent)?;
    let settings = sending::Settings { send_from: send_from(raw), ..sending::Settings::default() };
    sending::resend_refused(app, ent, now, &settings, |mailbox|
        choices.iter().any(|a| a.eq_ignore_ascii_case(mailbox)) && !personal.iter().any(|a| a.eq_ignore_ascii_case(mailbox)))
}

/// What the host knows about an entity, for its status.
pub struct Facts {
    pub raw: Option<Value>,
    pub state: State,
    /// The saved sign-in.
    pub token: Option<Value>,
    /// Does this host sync the connector at all?
    pub syncs: bool,
    pub running: bool,
    /// Why nothing is read (or, for an entity that only sends, sent) now.
    pub blocked: Option<String>,
}

/// The status of one connector entity: never a secret.
pub fn entity_status(db: Option<&Connection>, contract: &Value, ent: &str, connector: &str, facts: Facts) -> Value {
    let Facts { raw, state: st, token, syncs, running, blocked } = facts;
    let edef = &contract["entities"][ent];
    let reads = super::source_of(edef).is_some();
    let sends = sending::connector_of(edef) == Some(connector);
    let mail_source = edef["source"].as_object().filter(|_| super::source_of(edef) == Some(m365::NAME));
    let allowed_folders: Vec<_> = mail_source.map(|options| {
        let graph_folders = microsoft365_mail::folders(options);
        microsoft365_mail::FOLDERS.iter().filter(|(_, graph)| graph_folders.contains(graph)).map(|(name, _)| *name).collect()
    }).unwrap_or_default();
    let send_only = sends && !reads && connector == m365::NAME;
    let (failed, failed_count) = failed(db, ent);
    let rereading = db.and_then(|db| super::rereading(db, ent).ok()).unwrap_or(0);
    // the signed-in account (never the token), and each mailbox's last read
    let last_sent = if send_only {
        db.and_then(|db| sending::last_sent(db, Some(ent), None, None))
    } else { None };
    let can_send_from = if connector == m365::NAME {
        m365::can_send_from(raw.as_ref().unwrap_or(&Value::Null), token.as_ref())
    } else { vec![] };
    let position = db.and_then(|db| super::position(db, ent).ok()).unwrap_or_default();
    let mailboxes: Vec<Value> = raw.as_ref().map(m365::mailboxes_of).unwrap_or_default().iter().map(|m| {
        let pos = |k: &str| position.get(&format!("{}.{}", m.address, k)).filter(|v| !v.is_empty()).cloned();
        let mut value = m.public_value();
        value["last_success"] = json!(pos("ok"));
        value["error"] = json!(pos("error"));
        if let Some(options) = mail_source.filter(|_| m.kind == m365::Kind::User) {
            value["effective_folders"] = json!(m.effective_folders(options));
        }
        value
    }).collect();
    json!({
        "auth": raw.as_ref().map(m365::auth_mode).unwrap_or("signin"),
        "account": token.as_ref().and_then(|t| t.get("account")).cloned().unwrap_or(Value::Null),
        "connected": token.is_some(),
        "signin_ready": m365::target_of(raw.as_ref().unwrap_or(&json!({}))).is_ok(),
        "group_access": token.as_ref().and_then(|t| t.get("scopes")).and_then(|x| x.as_str()).map(|x| x.contains("Group-Conversation.Read.All")).unwrap_or(false),
        "reconnect_needed": st.reconnect_needed && uses_sign_in(raw.as_ref()),
        "mailboxes": mailboxes,
        "mail_folders": allowed_folders,
        "known_available": mail_source.is_some_and(|source| source.contains_key("known")),
        "known_label": super::known_label(mail_source.and_then(|source| source.get("known"))),
        "can_send_from": can_send_from,
        "entity": ent, "connector": connector,
        "syncs": syncs && reads,
        "reason": blocked,
        "enabled": if send_only { blocked.is_none() } else { raw.as_ref().and_then(|r| r.get("enabled")).and_then(Value::as_bool).unwrap_or(false) },
        "send_status": send_only.then_some(match blocked.as_deref() {
            None => "ready",
            Some(sending::NOT_SET_UP) => "not_set_up",
            Some(_) => "sign_in_again",
        }),
        "last_sent": last_sent,
        "start_date": raw.as_ref().and_then(|r| r.get("start_date")).cloned().unwrap_or(Value::Null),
        "settings_complete": raw.as_ref().map(|r| m365::Settings::parse(r).is_ok()).unwrap_or(false),
        "settings": public(raw.as_ref(), &can_send_from),
        "running": running,
        "last_run": if send_only { last_sent } else { st.last_run }, "last_success": st.last_success, "last_error": st.last_error,
        "last_counts": st.last_counts,
        "totals": {"created": st.totals[0], "updated": st.totals[1], "removed": st.totals[2], "failed": st.totals[3]},
        "failed_items": failed, "failed_count": failed_count,
        "rereading": rereading,
        "next_run": if blocked.is_none() { st.next_run.map(crate::iso) } else { None },
    })
}

/// The settings with a request's fields put in: only the settable ones; a
/// secret left out or empty keeps the saved one. Mailboxes are checked with
/// Microsoft first (`choose_mailboxes`).
pub fn merge_settings(previous: Option<&Value>, body: &Value) -> Result<Map<String, Value>, Refusal> {
    let fields = body.as_object().ok_or_else(|| bad("settings must be an object"))?;
    let mut raw = previous.and_then(Value::as_object).cloned().unwrap_or_default();
    for (k, v) in fields {
        if IGNORED.contains(&k.as_str()) {
            continue;
        }
        if !SETTABLE.contains(&k.as_str()) {
            return Err(bad(format!("`{}` is not a connector setting (use {})", k, SETTABLE.join(", "))));
        }
        match k.as_str() {
            "client_secret" => match v {
                Value::Null => {}
                Value::String(s) if s.is_empty() => {}
                Value::String(_) => {
                    raw.insert(k.clone(), v.clone());
                }
                _ => return Err(bad("client_secret must be text")),
            },
            "enabled" => {
                raw.insert(k.clone(), json!(v.as_bool().ok_or_else(|| bad("enabled must be true or false"))?));
            }
            "auth" => match v.as_str() {
                Some(a @ ("signin" | "app")) => {
                    raw.insert(k.clone(), json!(a));
                }
                _ => return Err(bad("auth must be signin or app")),
            },
            "send_from" => {
                let list = v.as_array().ok_or_else(|| bad("send_from must be a list of email addresses"))?;
                let mut addresses = vec![];
                for value in list {
                    let address = value.as_str().map(str::trim).filter(|a| crate::is_email(a))
                        .ok_or_else(|| bad("send_from must be a list of email addresses"))?.to_ascii_lowercase();
                    if !addresses.contains(&address) { addresses.push(address); }
                }
                raw.insert(k.clone(), json!(addresses));
            }
            "mailboxes" => {
                // checked below, once the other fields are in place
                v.as_array().ok_or_else(|| bad("mailboxes must be a list of addresses"))?;
            }
            "interval_minutes" => {
                let n = v.as_u64().filter(|n| *n >= 1 && *n <= 24 * 60).ok_or_else(|| bad("interval_minutes must be a whole number of minutes from 1 to 1440"))?;
                raw.insert(k.clone(), json!(n));
            }
            "start_date" => match v {
                Value::Null => {
                    raw.remove(k);
                }
                Value::String(d) if d.trim().is_empty() => {
                    raw.remove(k);
                }
                Value::String(d) => {
                    m365::start_time(d).ok_or_else(|| bad("start_date must be a date (YYYY-MM-DD) or a date and time with a time zone"))?;
                    raw.insert(k.clone(), json!(d.trim()));
                }
                _ => return Err(bad("start_date must be a date (YYYY-MM-DD)")),
            },
            _ => {
                let s = v.as_str().ok_or_else(|| bad(format!("{} must be text", k)))?;
                raw.insert(k.clone(), json!(s.trim()));
            }
        }
    }
    Ok(raw)
}

/// Puts the chosen mailboxes in: a chosen one keeps its settings unless
/// supplied, and each new one is looked up first.
pub async fn choose_mailboxes<H: Http, S: Store>(client: &Client<H, S>, ent: &str, edef: &Value, raw: &mut Map<String, Value>, list: &[Value]) -> Result<(), Refusal> {
    let reads_mail = super::source_of(edef) == Some(m365::NAME);
    let known = edef["source"].get("known");
    let saved = m365::mailboxes_of(&Value::Object(raw.clone()));
    let settings = m365::Settings::parse(&Value::Object(raw.clone())).map_err(|e| (409, "not_connected", format!("connect first: {}", e)))?;
    let mut chosen: Vec<m365::Mailbox> = vec![];
    for entry in list {
        let address = entry.as_str().or_else(|| entry.get("address").and_then(|a| a.as_str())).map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty()).ok_or_else(|| bad("each mailbox is an address"))?;
        if chosen.iter().any(|m| m.address == address) {
            continue;
        }
        let mut mb = match saved.iter().find(|m| m.address == address) {
            Some(m) => m.clone(),
            None => client.detect(ent, &settings, &address).await.map_err(|(code, words)| (422, code, words))?,
        };
        if reads_mail {
            if let Some(value) = entry.get("folders") {
                let folders = if value.is_null() {
                    None
                } else {
                    let list = value.as_array().ok_or_else(|| bad("Choose Inbox, Sent Items, or both for the mailbox folders."))?;
                    let mut folders = Vec::new();
                    for folder in list {
                        let name = folder.as_str().filter(|name| microsoft365_mail::FOLDERS.iter().any(|(allowed, _)| allowed == name))
                            .ok_or_else(|| bad("The mailbox folders must be Inbox or Sent Items."))?;
                        if !folders.iter().any(|f| f == name) { folders.push(name.to_string()); }
                    }
                    Some(folders)
                };
                if mb.kind == m365::Kind::User { mb.folders = folders; }
            }
            if let Some(value) = entry.get("known_only") {
                mb.known_only = Some(value.as_bool().ok_or_else(|| {
                    bad(format!("Keep only mail with {} must be true or false.", super::known_label(known)))
                })?);
            }
        }
        chosen.push(mb);
    }
    if reads_mail && known.is_none() && chosen.iter().any(m365::Mailbox::known_only) {
        return Err(bad(super::KNOWN_REQUIRED));
    }
    raw.insert("mailboxes".into(), Value::Array(chosen.iter().map(|m| m.value()).collect()));
    raw.remove("mailbox");
    Ok(())
}

/// Every sender must be one the sign-in may send from.
pub fn check_senders(edef: &Value, raw: &Value, token: Option<&Value>) -> Result<(), Refusal> {
    if sending::connector_of(edef) != Some(m365::NAME) {
        return Ok(());
    }
    let allowed = m365::can_send_from(raw, token);
    for address in raw["send_from"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !allowed.iter().any(|a| a.eq_ignore_ascii_case(address)) {
            return Err(bad(format!("{} is not one of the connector's sender choices", address)));
        }
    }
    Ok(())
}

/// The secrets of an entity (the client secret, the refresh token), to scrub from any text shown.
pub fn secrets(raw: Option<&Value>, token: Option<&Value>) -> Vec<String> {
    [raw.map(|r| &r["client_secret"]), token.map(|t| &t["refresh_token"])].into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

/// A sign-in (device code) of one entity, waiting or just ended.
#[derive(Clone, Debug)]
pub struct SignIn {
    pub state: &'static str,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at: u64,
    pub interval: u64,
    pub admin: bool,
    pub sends: bool,
    pub message: Option<String>,
    pub account: Option<Value>,
    pub generation: u64,
}

impl SignIn {
    pub fn view(&self) -> Value {
        let mut v = json!({"state": self.state, "admin": self.admin});
        match self.state {
            "waiting" => {
                v["user_code"] = json!(self.user_code);
                v["verification_uri"] = json!(self.verification_uri);
                v["expires_at"] = json!(crate::iso(self.expires_at));
                v["interval"] = json!(self.interval);
            }
            "failed" => v["message"] = json!(self.message),
            _ => v["account"] = self.account.clone().unwrap_or(Value::Null),
        }
        v
    }
}

/// What a sign-in asks for. `admin`: the group permissions too.
pub fn scopes(admin: bool, sends: bool) -> String {
    let mut scopes = vec![m365::BASE_SCOPES];
    if sends { scopes.push(m365::SEND_SCOPE); }
    if admin { scopes.push(m365::GROUP_SCOPES); }
    scopes.join(" ")
}

pub const CODE_EXPIRED: &str = "The code expired before anyone signed in. Start again.";
pub const DECLINED: &str = "The sign-in was declined.";

/// A finished sign-in as it is kept. Its time differs from the former one's:
/// that is how a run that started before it knows.
pub fn sign_in_record(former: Option<&Value>, refresh_token: &str, scopes: &str, account: &Value, tid: Option<&str>) -> Value {
    let now = crate::unix_millis();
    let at = crate::iso(now);
    let at = if former.and_then(|t| t["connected_at"].as_str()) == Some(&at) { crate::iso(now + 1) } else { at };
    json!({"refresh_token": refresh_token, "scopes": scopes, "account": account, "connected_at": at, "tid": tid})
}

/// The state of a saved sign-in: connected, needs_admin or not_connected.
pub fn connect_state(raw: Option<&Value>, token: Option<&Value>, reconnect_needed: bool) -> Value {
    let Some(token) = token else { return json!({"state": "not_connected"}) };
    let account = token.get("account").cloned().unwrap_or(Value::Null);
    let group_access = token.get("scopes").and_then(|x| x.as_str()).map(|x| x.contains("Group-Conversation.Read.All")).unwrap_or(false);
    let has_group = raw.is_some_and(|r| m365::mailboxes_of(r).iter().any(|m| m.kind == m365::Kind::Group));
    if has_group && !group_access {
        return json!({"state": "needs_admin", "account": account, "message": "A group mailbox is chosen: an administrator must sign in once to approve group access."});
    }
    json!({"state": "connected", "account": account, "group_access": group_access, "reconnect_needed": reconnect_needed})
}

/// The mailboxes the signed-in account may choose, or one address checked.
pub async fn mailboxes<H: Http, S: Store>(client: &Client<H, S>, ent: &str, raw: &Value, verify: Option<&str>) -> Result<Value, Refusal> {
    let settings = m365::Settings::parse(raw).map_err(|e| (409, "not_connected", format!("connect first: {}", e)))?;
    if let Some(address) = verify.filter(|a| !a.trim().is_empty()) {
        let mb = client.detect(ent, &settings, address).await.map_err(|(code, words)| (422, code, words))?;
        return Ok(json!({"address": mb.address, "kind": mb.kind.as_str(), "group_id": mb.group_id}));
    }
    if m365::auth_mode(raw) != "signin" {
        return Ok(json!({"account": null, "choices": [], "shared_hint": "With an app registration, type each mailbox's address."}));
    }
    let mut out = client.choices(ent, &settings).await.map_err(|e| (502, "not_listed", e))?;
    let chosen: Vec<String> = m365::mailboxes_of(raw).iter().map(|m| m.address.clone()).collect();
    for c in out["choices"].as_array_mut().into_iter().flatten() {
        c["chosen"] = json!(chosen.iter().any(|a| Some(a.as_str()) == c["address"].as_str()));
    }
    Ok(out)
}

/// The mailboxes already set up for reading, without asking Microsoft.
pub fn configured_mailboxes(raw: Option<&Value>, signed_in: bool) -> Value {
    let settings = raw.filter(|raw| m365::auth_mode(raw) != "signin" || signed_in).and_then(|raw| m365::Settings::parse(raw).ok());
    json!({"choices": settings.into_iter().flat_map(|s| s.mailboxes).map(|m| m.public_value()).collect::<Vec<_>>()})
}

/// "Check connection" with the saved settings.
pub async fn check<H: Http, S: Store>(client: &Client<H, S>, ent: &str, secrets: &[String]) -> Value {
    match client.check_connection(ent).await {
        Ok(m) => json!({"ok": true, "message": redact(&m, secrets)}),
        Err(m) => json!({"ok": false, "message": redact(&m, secrets)}),
    }
}

/// "Read again": marks the entity's items (with `since`, those first seen
/// on or after that date) to be read again from the source by the next
/// runs, without counting them as failed.
pub fn reread(db: &Connection, ent: &str, body: &Value) -> Result<Value, Refusal> {
    let since = match body.get("since") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if valid_since(s) => Some(s.trim().to_string()),
        Some(_) => return Err((400, "bad_request", "`since` must be a date (YYYY-MM-DD) or a datetime".into())),
    };
    let marked = super::mark_reread(db, ent, since.as_deref()).map_err(|e| (e.0, e.1, e.2))?;
    let rereading = super::rereading(db, ent).map_err(|e| (e.0, e.1, e.2))?;
    Ok(json!({"entity": ent, "marked": marked, "rereading": rereading}))
}

/// One notification for the admins: its kind, title and text.
pub type Alert = (&'static str, String, String);

/// The words of an alert: what the entity reads, as whom, and whether it sends too.
pub struct Source<'a> {
    pub entity: &'a str,
    pub raw: Option<&'a Value>,
    pub token: Option<&'a Value>,
    pub contract: &'a Value,
    pub sends: bool,
}

impl Source<'_> {
    /// What the entity reads, for people: its mailboxes, or the entity's name.
    fn reads(&self) -> String {
        let r = self.raw.unwrap_or(&Value::Null);
        let mut list: Vec<String> = r["mailboxes"].as_array().into_iter().flatten()
            .filter_map(|m| m["address"].as_str().or(m.as_str()).map(String::from)).collect();
        if list.is_empty() {
            if let Some(m) = r["mailbox"].as_str().filter(|m| !m.trim().is_empty()) { list.push(m.to_string()); }
        }
        if list.is_empty() { "its source".into() } else { list.join(", ") }
    }

    /// The alert for a sign-in the provider no longer accepts.
    fn signin_alert(&self, since: u64, error: &str) -> (String, String) {
        let ent = self.entity;
        let account = self.token.and_then(|t| t.pointer("/account/address")).and_then(|a| a.as_str()).map(|a| format!(" for {}", a)).unwrap_or_default();
        // "reconnect: sign in again (a multi-factor sign-in is required again)" → the part in brackets
        let why = error.split_once('(').and_then(|(_, r)| r.rsplit_once(')')).map(|(w, _)| w.trim().to_string()).filter(|w| !w.is_empty());
        let sends = if self.sends { ", and email sent from the app fails" } else { "" };
        (
            format!("{} sync stopped: sign in to Microsoft again", ent),
            format!(
                "{} stopped reading {} at {}. Microsoft no longer accepts the saved sign-in{}{}. Nothing new comes in{} until someone signs in again. Open Settings > Connectors > {} and press Connect again.",
                ent, self.reads(), crate::local_time(self.contract, since), account,
                why.map(|w| format!(": {}", w)).unwrap_or_default(), sends, ent,
            ),
        )
    }

    /// The chosen mailboxes whose last read failed, and why. One that waits for
    /// the contract to define known contacts is a setting, not a failure.
    fn failing_mailboxes(&self, position: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        m365::mailboxes_of(self.raw.unwrap_or(&Value::Null)).into_iter().filter_map(|m| {
            let error = position.get(&format!("{}.error", m.address)).filter(|e| !e.is_empty() && *e != super::KNOWN_REQUIRED)?;
            Some((m.address, error.clone()))
        }).collect()
    }

    /// Tells the admins about a mailbox that stays unread while the others are read.
    fn note_mailboxes(&self, st: &mut State, now: u64, position: &BTreeMap<String, String>, alerts: &mut Vec<Alert>) {
        let ent = self.entity;
        let failing = self.failing_mailboxes(position);
        for (mailbox, _) in st.failing_mailboxes.iter().filter(|(m, f)| f.1 && !failing.contains_key(*m)) {
            alerts.push(("mailbox-recovered", format!("{} is read again", mailbox), format!(
                "{} read {} again at {}, or it is no longer chosen.", ent, mailbox, crate::local_time(self.contract, now),
            )));
        }
        st.failing_mailboxes.retain(|m, _| failing.contains_key(m));
        for (mailbox, error) in failing {
            let (since, alerted) = st.failing_mailboxes.entry(mailbox.clone()).or_insert((now, false));
            if !*alerted && now.saturating_sub(*since) >= ALERT_AFTER_MS {
                *alerted = true;
                alerts.push(("mailbox-failing", format!("{} could not be read for 15 minutes", mailbox), format!(
                    "{} has not read all mail of {} since {}; other mailboxes are read as usual. Last error: {} It keeps trying every {} minute(s). If this goes on, open Settings > Connectors > {} and check this mailbox.",
                    ent, mailbox, crate::local_time(self.contract, *since), sentence(&redact(&error, &secrets(self.raw, self.token))), interval(self.raw), ent,
                )));
            }
        }
    }

    /// Notes in the state how a run that began at `now` went, and gives the
    /// alerts to send. `failed_now`: the items failed now, from any run;
    /// `position`: how far each mailbox is read, with its last error.
    pub fn record_run(&self, st: &mut State, now: u64, report: &Report, result: Result<(), &str>, failed_now: i64, position: &BTreeMap<String, String>) -> Vec<Alert> {
        let ent = self.entity;
        st.last_run = Some(crate::iso(now));
        st.last_counts = Some(json!({"created": report.created, "updated": report.updated, "unchanged": report.unchanged, "removed": report.removed, "skipped": report.skipped, "failed": report.failed.len()}));
        st.totals[0] += report.created as u64;
        st.totals[1] += report.updated as u64;
        st.totals[2] += report.removed as u64;
        st.totals[3] += report.failed.len() as u64;
        st.next_run = Some(now + interval(self.raw) * 60_000);
        let mut alerts: Vec<Alert> = vec![];
        match result {
            Ok(()) => {
                st.last_success = st.last_run.clone();
                st.last_error = None;
                st.reconnect_needed = false;
                if st.failing_alerted {
                    alerts.push(("recovered", format!("{} sync is working again", ent), format!(
                        "{} read {} again at {}. {} new item(s) came in on this run.",
                        ent, self.reads(), crate::local_time(self.contract, now), report.created,
                    )));
                }
                st.failing_since = None;
                st.failing_alerted = false;
                self.note_mailboxes(st, now, position, &mut alerts);
            }
            Err(e) => {
                let error = redact(e, &secrets(self.raw, self.token));
                st.last_error = Some(error.clone());
                let since = *st.failing_since.get_or_insert(now);
                // the saved sign-in was refused: it cannot come back by itself, so tell the admins at once
                if e.contains(m365::RECONNECT) {
                    st.reconnect_needed = true;
                    if !st.failing_alerted {
                        st.failing_alerted = true;
                        let (title, body) = self.signin_alert(since, &error);
                        alerts.push(("signin", title, body));
                    }
                } else if !st.failing_alerted && now.saturating_sub(since) >= ALERT_AFTER_MS {
                    st.failing_alerted = true;
                    alerts.push(("failing", format!("{} sync failing for 15 minutes", ent), format!(
                        "{} has not read {} since {}. Last error: {} It keeps trying every {} minute(s). If this goes on, open Settings > Connectors > {} and press Check connection.",
                        ent, self.reads(), crate::local_time(self.contract, since), sentence(&error), interval(self.raw), ent,
                    )));
                }
            }
        }
        if failed_now > 0 && !st.had_failed_items {
            alerts.push(("items", format!("{} {} item(s) could not be synced", failed_now, ent), "Open Settings > Connectors to see which and why; they are tried again on each run.".into()));
        }
        st.had_failed_items = failed_now > 0;
        alerts
    }

    /// A sync stopped by a refused sign-in is not run again, so the admins are
    /// told here (once) when the run itself did not (a state saved before this
    /// check existed, or a refusal seen outside a run). Gives the time it began too.
    pub fn blocked_alert(&self, st: &mut State, now: u64) -> Option<(u64, Alert)> {
        if !st.reconnect_needed || st.failing_alerted { return None; }
        let since = *st.failing_since.get_or_insert(now);
        st.failing_alerted = true;
        let error = st.last_error.clone().unwrap_or_else(|| m365::RECONNECT.into());
        let (title, body) = self.signin_alert(since, &error);
        Some((since, ("signin", title, body)))
    }
}
