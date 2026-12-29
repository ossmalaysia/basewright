mod employee;

use super::{contract, message::Draft, result_fact, sender, text, Delivery, Lookup, Message, SendOutcome};
use crate::agents::email;
use crate::auth::{Actor, Scope};
use crate::db::OptionalExtension;
use crate::{access, approvals, connectors, dberr, get_one, iso, new_id, params, ApiErr, App, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

pub(crate) const DDL: &str = "
CREATE TABLE IF NOT EXISTS _sends (
    id TEXT PRIMARY KEY, entity TEXT NOT NULL, record TEXT NOT NULL, connector TEXT NOT NULL, record_version INTEGER NOT NULL,
    attempt INTEGER NOT NULL, state TEXT NOT NULL, tag TEXT NOT NULL, mailbox TEXT, recipients TEXT, error TEXT, provider_code TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL, owner TEXT, due_at BIGINT, attempt_at BIGINT, first_empty BIGINT,
    apply_at BIGINT, apply_error TEXT, sent_at TEXT, message_id TEXT, content TEXT, personal_connection TEXT, personal_approver TEXT,
    employee TEXT, employee_mailbox TEXT, employee_auto BIGINT NOT NULL DEFAULT 0,
    UNIQUE (entity, record, record_version, attempt)
);
CREATE INDEX IF NOT EXISTS _sends_due ON _sends (due_at);
CREATE INDEX IF NOT EXISTS _sends_apply ON _sends (apply_at);
CREATE INDEX IF NOT EXISTS _sends_log ON _sends (entity, created_at, id);
CREATE INDEX IF NOT EXISTS _sends_waiting ON _sends (entity, created_at) WHERE state = 'queued';
";

pub(crate) fn migrate(db: &Connection) {
    let if_missing = if db.is_postgres() { "IF NOT EXISTS " } else { "" };
    for column in ["content TEXT", "personal_connection TEXT", "personal_approver TEXT",
        "employee TEXT", "employee_mailbox TEXT", "employee_auto BIGINT NOT NULL DEFAULT 0"] {
        let _ = db.execute(&format!("ALTER TABLE _sends ADD COLUMN {if_missing}{column}"), params![]);
    }
    let _ = db.execute("CREATE INDEX IF NOT EXISTS _sends_employee ON _sends (employee, attempt_at) WHERE employee IS NOT NULL", params![]);
}

pub fn last_sent(db: &Connection, entity: Option<&str>, personal: Option<&str>, address: Option<&str>) -> Option<String> {
    db.query_row(
        "SELECT MAX(sent_at) FROM _sends WHERE state = 'sent'
            AND (?1 IS NULL OR entity = ?1) AND COALESCE(personal_connection, '') = ?2
            AND (?3 IS NULL OR LOWER(mailbox) = LOWER(?3))",
        params![entity, personal.unwrap_or_default(), address], |r| r.get(0),
    ).ok().flatten()
}

const MINUTE: i64 = 60_000;
const CLAIM: i64 = 5 * MINUTE;
const POLL: i64 = 30_000;

pub struct Waiting {
    pub waiting: i64,
    pub oldest_at: String,
}

/// Count attempts that have yet to be claimed, grouped by sending entity.
pub fn waiting(db: &Connection) -> Result<std::collections::HashMap<String, Waiting>, ApiErr> {
    let mut stmt = db.prepare("SELECT entity, COUNT(*), MIN(created_at) FROM _sends WHERE state = 'queued' GROUP BY entity").map_err(dberr)?;
    stmt.query_map(params![], |row| Ok((row.get(0)?, Waiting { waiting: row.get(1)?, oldest_at: row.get(2)? })))
        .map_err(dberr)?.collect::<Result<_, _>>().map_err(dberr)
}

/// For a readable record in its queue stage, report a stall only if its
/// latest attempt has yet to be claimed. The record's own queue time is the
/// time of its approval move. No worker diagnostics are needed here.
pub(crate) fn stalled_record(db: &Connection, ent: &str, edef: &Value, id: &str, record: &Value) -> Option<(u64, String)> {
    let since = connectors::service::stalled_since()?;
    let connector = super::connector_of(edef)?;
    let stage = record.get(edef["lifecycle"]["field"].as_str()?)?;
    if stage != &contract::on_move(edef)?["to"] { return None; }
    let (state, at, provider): (String, String, String) = db.query_row(
        "SELECT latest.state, COALESCE(first.created_at, latest.created_at), latest.connector
         FROM _sends AS latest LEFT JOIN _sends AS first ON first.entity = latest.entity AND first.record = latest.record
             AND first.record_version = latest.record_version AND first.attempt = 1
         WHERE latest.entity = ?1 AND latest.record = ?2 ORDER BY latest.record_version DESC, latest.attempt DESC LIMIT 1",
        params![ent, id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional().ok().flatten()?;
    (state == "queued" && provider == connector).then_some((since, at))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue(db: &Connection, ent: &str, edef: &Value, id: &str, version: i64, mv: Option<&Value>, actor: &Actor, automatic: bool) -> Result<(), ApiErr> {
    let Some(connector) = super::connector_of(edef) else { return Ok(()) };
    if !is_on(edef, mv) || email::practice_active(db) { return Ok(()); }
    let authored = email::authored(db, ent, id)?;
    let approver = if authored.is_some() {
        email::human_screen(db, actor).then(|| actor.name.as_str())
    } else {
        personal_approver(actor)
    };
    let employee = authored.as_ref().map(|d| d.employee.as_str());
    let send_from = authored.as_ref().and_then(|d| d.send_from.as_deref());
    let tag = new_id();
    let now = crate::unix_millis() as i64;
    db.execute(
        "INSERT INTO _sends (id, entity, record, connector, record_version, attempt, state, tag, created_at, updated_at, owner, due_at,
            personal_approver, employee, employee_mailbox, employee_auto)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, 'queued', ?1, ?6, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![tag, ent, id, connector, version, iso(now.max(0) as u64), actor.owner, now, approver, employee, send_from, automatic as i64],
    ).map_err(dberr)?;
    wake();
    Ok(())
}

pub(super) fn personal_approver(actor: &Actor) -> Option<&str> {
    // For API keys, owner identifies the key's creator for attribution.
    actor.owner.as_deref().filter(|_| !actor.key)
}

fn enqueue_attempt(db: &Connection, ent: &str, id: &str, connector: &str, version: i64, (owner, approver): (Option<&str>, Option<&str>), now: i64) -> Result<(), ApiErr> {
    let tag = new_id();
    db.execute(
        "INSERT INTO _sends (id, entity, record, connector, record_version, attempt, state, tag, created_at, updated_at, owner, due_at, personal_approver) VALUES (?1, ?2, ?3, ?4, ?5, 1, 'queued', ?1, ?6, ?6, ?7, ?8, ?9)",
        params![tag, ent, id, connector, version, iso(now.max(0) as u64), owner, now, approver],
    ).map_err(dberr)?;
    Ok(())
}

pub(crate) fn is_on(edef: &Value, mv: Option<&Value>) -> bool {
    mv.is_some_and(|m| edef.pointer("/send/on").is_some_and(|on| m.get("name") == Some(on)))
}

pub(crate) fn enters_send_state(edef: &Value, old: Option<&Value>, record: &Value) -> bool {
    contract::on_move(edef)
        .zip(edef["lifecycle"]["field"].as_str())
        .is_some_and(|(mv, field)| record[field] == mv["to"] && old.is_none_or(|old| old[field] != record[field]))
}

struct Attempt {
    id: String,
    entity: String,
    record: String,
    connector: String,
    attempt: i64,
    state: String,
    mailbox: Option<String>,
    due_at: Option<i64>,
    attempt_at: Option<i64>,
    first_empty: Option<i64>,
    apply_at: Option<i64>,
    error: Option<String>,
    sent_at: Option<String>,
    message_id: Option<String>,
    owner: Option<String>,
    personal_approver: Option<String>,
    employee: Option<String>,
    employee_mailbox: Option<String>,
    employee_auto: bool,
    record_version: i64,
}

fn due(db: &Connection, now: i64) -> Result<Vec<Attempt>, ApiErr> {
    let mut st = db.prepare(&format!("SELECT {ATTEMPT_COLS} FROM _sends
        WHERE due_at <= ?1 OR apply_at <= ?1 ORDER BY COALESCE(apply_at, due_at), id LIMIT 50")).map_err(dberr)?;
    st.query_map(params![now], attempt_from).map_err(dberr)?.collect::<Result<_, _>>().map_err(dberr)
}

const ATTEMPT_COLS: &str = "id, entity, record, connector, attempt, state, mailbox, due_at, attempt_at, first_empty, apply_at, error,
    sent_at, message_id, owner, personal_approver, employee, employee_mailbox, employee_auto, record_version";

fn attempt_from(r: &crate::db::Row) -> Result<Attempt, crate::db::DbErr> {
    Ok(Attempt {
        id: r.get(0)?, entity: r.get(1)?, record: r.get(2)?, connector: r.get(3)?,
        attempt: r.get(4)?, state: r.get(5)?, mailbox: r.get(6)?, due_at: r.get(7)?, attempt_at: r.get(8)?,
        first_empty: r.get(9)?, apply_at: r.get(10)?, error: r.get(11)?, sent_at: r.get(12)?, message_id: r.get(13)?,
        owner: r.get(14)?, personal_approver: r.get(15)?,
        employee: r.get(16)?, employee_mailbox: r.get(17)?, employee_auto: r.get::<_, i64>(18)? != 0, record_version: r.get(19)?,
    })
}

impl Attempt {
    fn is_latest(&self, db: &Connection) -> Result<bool, ApiErr> {
        db.query_row(
            "SELECT id FROM _sends WHERE entity = ?1 AND record = ?2 ORDER BY record_version DESC, attempt DESC LIMIT 1",
            params![self.entity, self.record], |r| r.get::<_, String>(0),
        ).map(|id| id == self.id).map_err(dberr)
    }

    // The original state and due time are the compare-and-set. The new due
    // time is the lease; a late answer cannot overwrite another worker.
    fn claim(&self, db: &Connection, state: &str, now: i64) -> Result<Option<i64>, ApiErr> {
        let lease = now + CLAIM;
        let started = (self.state == "queued").then_some(now).or(self.attempt_at);
        let n = db.execute(
            "UPDATE _sends SET state = ?2, due_at = ?3, attempt_at = ?4, updated_at = ?5 WHERE id = ?1 AND state = ?6 AND due_at = ?7",
            params![self.id, state, lease, started, iso(now as u64), self.state, self.due_at],
        ).map_err(dberr)?;
        Ok((n == 1).then_some(lease))
    }
}

/// The settings that the host uses for sending, and words to scrub from errors.
#[derive(Default)]
pub struct Settings {
    pub send_from: Vec<String>,
    pub secrets: Vec<String>,
    /// The host can diagnose a sign-in refusal and send the shared down alert.
    pub signin_managed: bool,
    pub reconnect_needed: bool,
}

impl Settings {
    pub(super) fn allows(&self, mailbox: &str) -> bool {
        super::message::address_ok(mailbox) && self.send_from.iter().any(|a| a.eq_ignore_ascii_case(mailbox))
    }

    fn redact(&self, mut error: String) -> String {
        for secret in self.secrets.iter().filter(|s| !s.is_empty()) {
            error = error.replace(secret, "(hidden)");
        }
        error
    }
}

/// Run due sends and apply any recorded outcomes. The clock is read again
/// after talking to a provider, so delays start when its answer arrived.
pub fn tick(app: &App, delivery: &Delivery, clock: impl Fn() -> i64, settings: impl Fn(&str) -> Settings) -> Result<HashSet<String>, ApiErr> {
    let mut refused = HashSet::new();
    if email::practice_active(&app.db) { return Ok(refused); }
    for row in due(&app.db, clock())? {
        let now = clock();
        if row.apply_at.is_some_and(|t| t <= now) {
            apply(app, &row, now)?;
            continue;
        }
        if !row.due_at.is_some_and(|t| t <= now) { continue; }
        match row.state.as_str() {
            "queued" => process_queued(app, row, delivery, &clock, &settings, &mut refused)?,
            "sending" => interrupted(app, &row, now)?,
            "unknown" => {
                if let Some(lease) = row.claim(&app.db, "unknown", now)? {
                    let started = row.attempt_at.unwrap_or_else(&clock);
                    let lookup = look(app, &row, now);
                    looked(app, Claim { row, lease, started, settings: Settings::default() }, lookup, clock())?;
                }
            }
            _ => {}
        }
    }
    for (entity, id, employee, version) in employee::pending_employee_drafts(&app.db)? {
        if let Some(row) = employee::send_submitted_employee_draft(app, &entity, &id, &employee, version, delivery, clock())? {
            process_queued(app, row, delivery, &clock, &settings, &mut refused)?;
        }
    }
    // Apply outcomes written by this turn without waiting for the next poll.
    let now = clock();
    for row in due(&app.db, now)?.into_iter().filter(|row| row.apply_at.is_some_and(|t| t <= now)) {
        apply(app, &row, now)?;
    }
    Ok(refused)
}

/// A send or a lookup this host has claimed. The claim is saved before the
/// provider is asked, so a host that stops midway never sends the email again:
/// the next turn finds the claim and looks for the email instead.
pub struct Claim {
    row: Attempt,
    lease: i64,
    started: i64,
    settings: Settings,
}

impl Claim {
    pub fn entity(&self) -> &str { &self.row.entity }
}

/// What only the provider can do.
pub enum Job {
    Send(Claim),
    /// Did the email leave? Ask with these.
    Look { claim: Claim, mailbox: String, tag: String, since: String },
}

/// An email ready to leave.
pub struct Ready {
    pub message: Message,
    /// The personal connection it leaves by; none: the shared one.
    pub personal: Option<String>,
    /// Only for an AI staff member's email: must it stay in its thread?
    pub employee_thread_required: Option<bool>,
}

/// How a send ended.
pub struct Ended {
    pub outcome: SendOutcome,
    /// The connection itself failed, not this email alone.
    down: bool,
    personal: bool,
}

impl Ended {
    fn stopped(error: String) -> Ended {
        Ended { outcome: SendOutcome::Failed { error, code: None, retry_after: None }, down: false, personal: false }
    }

    pub fn of(ready: &Ready, outcome: SendOutcome) -> Ended {
        let down = matches!(&outcome, SendOutcome::Failed { code: Some(c), .. } if c == "401" || c == "403");
        Ended { outcome, down, personal: ready.personal.is_some() }
    }
}

// For a host that can only wait for the provider without holding the app (the
// Cloudflare Worker): `take` a job, `prepare` the email, send it, then
// `settle`. The native server's `tick` goes through the same steps in one turn.

/// Does everything due that needs no provider, and claims the first job that does.
pub fn take(app: &App, delivery: &Delivery, now: i64, settings: impl Fn(&str) -> Settings) -> Result<Option<Job>, ApiErr> {
    if email::practice_active(&app.db) { return Ok(None); }
    for row in due(&app.db, now)? {
        if row.apply_at.is_some_and(|t| t <= now) {
            apply(app, &row, now)?;
            continue;
        }
        match row.state.as_str() {
            "queued" => if let Some(claim) = claim_send(app, row, &settings, now)? { return Ok(Some(Job::Send(claim))); },
            "sending" => interrupted(app, &row, now)?,
            "unknown" => if let Some(lease) = row.claim(&app.db, "unknown", now)? {
                let edef = &app.contract["entities"][&row.entity];
                let since = looked_since(&row, now);
                let mailbox = row.mailbox.clone().or_else(|| row.employee_mailbox.clone());
                let started = row.attempt_at.unwrap_or(now);
                let tag = row.id.clone();
                let claim = Claim { row, lease, started, settings: Settings::default() };
                match mailbox.filter(|_| super::connector_of(edef) == Some(claim.row.connector.as_str())) {
                    Some(mailbox) => return Ok(Some(Job::Look { claim, mailbox, tag, since })),
                    None => looked(app, claim, Lookup::CannotLook, now)?,
                }
            },
            _ => {}
        }
    }
    for (entity, id, employee, version) in employee::pending_employee_drafts(&app.db)? {
        if let Some(row) = employee::send_submitted_employee_draft(app, &entity, &id, &employee, version, delivery, now)? {
            if let Some(claim) = claim_send(app, row, &settings, now)? { return Ok(Some(Job::Send(claim))); }
        }
    }
    Ok(None)
}

/// Builds the email of a claim, or says why it cannot be sent. It may run
/// again for the same claim, when the host first had to fetch a file.
pub fn prepare(app: &App, claim: &Claim, delivery: &Delivery, now: i64) -> Result<Result<Ready, Ended>, ApiErr> {
    let def = &app.contract["entities"][&claim.row.entity];
    let Some(employee) = claim.row.employee.as_deref() else {
        return prepare_shared(app, &claim.row, def, delivery, &claim.settings, claim.lease);
    };
    app.db.transaction(|| {
        let account = email::account(&app.db, employee, true)?;
        employee::prepare(app, &claim.row, def, delivery, claim.lease, now, account.as_ref())
    }).map_err(dberr)?.map(|ready| ready.map_err(Ended::stopped))
}

/// Saves how a send ended and tells whom it concerns. Gives the entity whose
/// connection was refused.
pub fn settle(app: &App, claim: Claim, ended: Ended, now: i64) -> Result<Option<String>, ApiErr> {
    let Claim { row, lease, started, settings } = claim;
    if row.employee.is_some() {
        return finish(app, &row, "sending", lease, ended.outcome, &settings, started, now).map(|_| None);
    }
    let Ended { outcome, down, personal } = ended;
    let (error, signin) = match &outcome {
        SendOutcome::Failed { error, code, .. } => (
            Some(settings.redact(error.clone())),
            code.as_deref().is_none_or(|c| c == "401") &&
                sender(&row.connector).is_some_and(|s| s.refuses_all(error)),
        ),
        _ => (None, false),
    };
    let done = finish(app, &row, "sending", lease, outcome, &settings, started, now)?;
    if personal { return Ok(None); }
    let refused = done == Some("failed") && signin;
    if done == Some("failed") && (down || signin) && !(signin && settings.signin_managed) {
        let _ = attempt_down(app, &row, error.as_deref(), now);
    } else if done == Some("sent") && !settings.reconnect_needed {
        let _ = connection_up(app, &row.entity);
    }
    Ok(refused.then_some(row.entity))
}

/// When this queue next has something to do.
pub fn next_due(db: &Connection) -> Option<u64> {
    let one = |sql: &str| db.query_row(sql, params![], |r| r.get::<_, Option<i64>>(0)).ok().flatten().map(|at| at.max(0) as u64);
    let drafts = one("SELECT COUNT(*) FROM _employee_mail_drafts WHERE pending_version IS NOT NULL").filter(|n| *n > 0).map(|_| 0);
    [one("SELECT MIN(due_at) FROM _sends"), one("SELECT MIN(apply_at) FROM _sends"), drafts].into_iter().flatten().filter(|at| *at < crate::app_file::APPLY_LATER as u64).min()
}

thread_local! {
    static QUEUED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// There is something to see to in the queue.
pub(crate) fn wake() {
    QUEUED.with(|q| q.set(true));
}

/// Was an email queued since this was last asked? A host without a loop sets its timer then.
pub fn take_queued() -> bool {
    QUEUED.with(|q| q.replace(false))
}

fn claim_send(app: &App, row: Attempt, settings: &impl Fn(&str) -> Settings, now: i64) -> Result<Option<Claim>, ApiErr> {
    let Some(lease) = row.claim(&app.db, "sending", now)? else { return Ok(None) };
    let settings = settings(&row.entity);
    Ok(Some(Claim { row, lease, started: now, settings }))
}

/// A claim nobody finished: the host stopped while it was sending.
fn interrupted(app: &App, row: &Attempt, now: i64) -> Result<(), ApiErr> {
    if let Some(lease) = row.claim(&app.db, "sending", now)? {
        let outcome = SendOutcome::Unknown { error: "The server stopped before the send result was saved".into() };
        finish(app, row, "sending", lease, outcome, &Settings::default(), row.attempt_at.unwrap_or(now), now)?;
    }
    Ok(())
}

fn process_queued(app: &App, row: Attempt, delivery: &Delivery, clock: &impl Fn() -> i64,
    settings: &impl Fn(&str) -> Settings, refused: &mut HashSet<String>) -> Result<(), ApiErr> {
    let Some(mut claim) = claim_send(app, row, settings, clock())? else { return Ok(()); };
    if let Some(employee) = claim.row.employee.clone() {
        // Claim first, durably, as for all sends. Hold the employee row lock
        // from revalidation and cap check through dispatch and outcome storage.
        app.db.transaction(|| {
            let def = &app.contract["entities"][&claim.row.entity];
            let account = email::account(&app.db, &employee, true)?;
            let started = clock();
            let ended = match employee::prepare(app, &claim.row, def, delivery, claim.lease, started, account.as_ref())? {
                Ok(ready) => Ended::of(&ready, dispatch(app, &claim.row, &ready)),
                Err(error) => Ended::stopped(error),
            };
            finish(app, &claim.row, "sending", claim.lease, ended.outcome, &claim.settings, started, clock()).map(|_| ())
        }).map_err(dberr)??;
        return Ok(());
    }
    // an outage seen in this turn is not over with the next email
    claim.settings.reconnect_needed |= refused.contains(&claim.row.entity);
    let ended = match prepare(app, &claim, delivery, clock())? {
        Ok(ready) => { let outcome = dispatch(app, &claim.row, &ready); Ended::of(&ready, outcome) }
        Err(ended) => ended,
    };
    refused.extend(settle(app, claim, ended, clock())?);
    Ok(())
}

/// Hands the email to the connector on a host that can wait for it here.
fn dispatch(app: &App, row: &Attempt, ready: &Ready) -> SendOutcome {
    let (Some(sender), Some(options)) = (sender(&row.connector), app.contract["entities"][&row.entity]["send"].as_object()) else {
        return Ended::stopped("This server has no sender for the connector".into()).outcome;
    };
    match ready.employee_thread_required {
        Some(required) => sender.send_employee(&row.entity, options, &ready.message, required),
        None => sender.send_via(app, &row.entity, options, &ready.message, ready.personal.as_deref()),
    }
}

fn prepare_shared(app: &App, row: &Attempt, edef: &Value, delivery: &Delivery, settings: &Settings, lease: i64) -> Result<Result<Ready, Ended>, ApiErr> {
    let failed = |error| Ok(Err(Ended::stopped(error)));
    if email::practice_active(&app.db) { return failed("Practice runs cannot send email".into()); }
    if email::authored(&app.db, &row.entity, &row.record)?.is_some() {
        return failed("The employee draft needs a new approval".into());
    }
    if super::connector_of(edef) != Some(row.connector.as_str()) {
        return failed("The record's sending connector has changed".into());
    }
    let stage = text(&edef["lifecycle"], "field");
    let Some(on) = contract::on_move(edef) else { return failed("The send move no longer exists".into()) };
    let rec = match get_one(&app.db, &row.entity, &row.record) {
        Ok(rec) if rec[stage] == on["to"] && row.is_latest(&app.db)? => rec,
        _ => return failed("The record is no longer waiting for this send".into()),
    };
    let mut draft = match Draft::load(app, &row.entity, edef, &row.record, &row.id, rec, None) {
        Ok(draft) => draft,
        Err(error) => return failed(error),
    };
    draft.message.authority.owner.clone_from(&row.personal_approver);
    let mailbox = &draft.message.from;
    let recipients = draft.message.recipients.clone();
    let logged = app.db.execute("UPDATE _sends SET mailbox = ?2, recipients = ?3, content = ?4 WHERE id = ?1 AND state = 'sending' AND due_at = ?5",
        params![row.id, mailbox, recipients.log().to_string(), draft.content_hash(), lease]).map_err(dberr)?;
    if logged == 0 { return failed("The send claim expired".into()); }
    let redirect = match delivery.target() { Ok(target) => target, Err(error) => return failed(error) };
    let Some(sender) = sender(&row.connector) else { return failed("This server has no sender for the connector".into()) };
    let Some(options) = edef["send"].as_object() else { return failed("The sending connector has no options".into()) };
    let personal = match sender.personal_connection(app, &row.entity, mailbox, &draft.message.authority) {
        Ok(personal) => personal,
        Err(error) => return failed(error),
    };
    if personal.is_none() {
        if let Err(error) = sender.ready(&row.entity, options) {
            return Ok(Err(Ended { down: true, ..Ended::stopped(error) }));
        }
        if !settings.allows(mailbox) {
            return failed(super::MAILBOX_NOT_ALLOWED.into());
        }
    }
    match draft.finish(app, &row.connector, redirect, row.owner.as_deref()) {
        Ok((message, intended)) => {
            // A reply can get its To address from the answered email.
            if personal.is_some() || intended != recipients {
                let logged = app.db.execute("UPDATE _sends SET recipients = ?2, personal_connection = ?3 WHERE id = ?1 AND state = 'sending' AND due_at = ?4",
                    params![row.id, intended.log().to_string(), personal, lease]).map_err(dberr)?;
                if logged == 0 { return failed("The send claim expired".into()); }
            }
            Ok(Ok(Ready { message, personal, employee_thread_required: None }))
        }
        Err(error) => failed(error),
    }
}

fn retry_ms(attempt: i64, code: Option<&str>, after: Option<std::time::Duration>) -> Option<i64> {
    let code = code.and_then(|c| c.parse::<u16>().ok());
    if after.is_none() && !code.is_some_and(|c| c == 429 || (500..600).contains(&c)) { return None; }
    let delay = match attempt {
        1 => MINUTE,
        2 => 5 * MINUTE,
        3 => 30 * MINUTE,
        _ => return None,
    };
    Some(delay.max(after.map(|d| d.as_millis().min(i64::MAX as u128) as i64).unwrap_or(0)))
}

#[allow(clippy::too_many_arguments)]
/// Saves the outcome. Returns the final state when this attempt settled the
/// send (`sent`, `failed` or `unknown`), `None` when another attempt follows
/// or the claim had expired.
fn finish(app: &App, row: &Attempt, held: &str, lease: i64, outcome: SendOutcome, settings: &Settings, started: i64, now: i64) -> Result<Option<&'static str>, ApiErr> {
    let (state, error, code, sent_at, message_id, next, retry) = match outcome {
        SendOutcome::Sent { sent_at, message_id } => {
            let sent_at = if row.employee.is_some() {
                basewright_expr::normalize_datetime(&sent_at).unwrap_or_else(|| iso(now.max(0) as u64))
            } else {
                sent_at
            };
            ("sent", None, None, Some(sent_at), Some(message_id), None, None)
        }
        SendOutcome::Unknown { error } => ("unknown", Some(settings.redact(error)), None, None, None, Some(now), None),
        SendOutcome::Failed { error, code, retry_after } => {
            let retry = (held == "sending").then(|| retry_ms(row.attempt, code.as_deref(), retry_after)).flatten();
            ("failed", Some(settings.redact(error)), code.map(|c| settings.redact(c)), None, None, None, retry)
        }
    };
    let db = &app.db;
    let at = iso(now as u64);
    db.transaction(|| {
        let apply = retry.is_none().then_some(now);
        let n = db.execute(
            "UPDATE _sends SET state = ?2, error = ?3, provider_code = ?4, sent_at = ?5, message_id = ?6, due_at = ?7, apply_at = ?8, apply_error = NULL, updated_at = ?9, attempt_at = ?10
             WHERE id = ?1 AND state = ?11 AND due_at = ?12",
            params![row.id, state, error, code, sent_at, message_id, next, apply, at, started, held, lease],
        ).map_err(dberr)?;
        if n == 0 { return Ok(None); }
        if let Some(delay) = retry {
            let tag = new_id();
            let due = now.saturating_add(delay);
            db.execute(
                "INSERT INTO _sends (id, entity, record, connector, record_version, attempt, state, tag, mailbox, recipients, created_at, updated_at, owner, due_at, personal_approver, employee, employee_mailbox, employee_auto)
                 SELECT ?2, entity, record, connector, record_version, attempt + 1, 'queued', ?2, mailbox, recipients, ?3, ?3, owner, ?4,
                     personal_approver, employee, employee_mailbox, employee_auto FROM _sends WHERE id = ?1",
                params![row.id, tag, at, due],
            ).map_err(dberr)?;
            return Ok(None);
        } else if let Some(employee) = &row.employee {
            if state == "sent" {
                db.execute("INSERT INTO _audit (entity, record_id, action, at, actor, surface)
                    VALUES (?1, ?2, 'send email', ?3, ?4, 'agent')",
                    params![row.entity, row.record, at, employee]).map_err(dberr)?;
            } else {
                email::notify_manager(app, employee, &row.entity, &row.record, &row.id,
                    error.as_deref().unwrap_or("Check the outgoing email log before sending again."))?;
            }
        } else if matches!(state, "failed" | "unknown") {
            notify(app, row, state, error.as_deref())?;
        }
        Ok(Some(state))
    }).map_err(dberr)?
}

const DOWN: &str = "Email sending stopped";
const UP: &str = "Email sending working again";

/// The last alert's outage mark and time. These ids also identify alerts
/// written before periodic sign-in checks existed.
fn connection_notice(db: &Connection, entity: &str, kind: &str, title: &str) -> Result<Option<(String, String)>, ApiErr> {
    let prefix = format!("send-{}-{}-", kind, entity);
    let pattern = format!("{}%", prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut st = db.prepare("SELECT id, \"user\", created_at FROM _notifications WHERE id LIKE ?1 ESCAPE '\\' AND title = ?2 ORDER BY created_at DESC, id DESC").map_err(dberr)?;
    let rows = st.query_map(params![pattern, title], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).map_err(dberr)?;
    for row in rows {
        let (id, user, at) = row.map_err(dberr)?;
        if let Some(mark) = id.strip_prefix(&prefix).and_then(|id| id.strip_suffix(&format!("-{}", user)))
            .filter(|mark| *mark == "never" || basewright_expr::normalize_datetime(mark).is_some()) {
            return Ok(Some((mark.into(), at)));
        }
    }
    Ok(None)
}

/// Tell admins once per outage, whether seen by a send or a sign-in check.
pub fn connection_down(app: &App, entity: &str, body: &str) -> Result<(), ApiErr> {
    let db = &app.db;
    db.transaction(|| {
        let up = connection_notice(db, entity, "up", UP)?;
        let down = connection_notice(db, entity, "down", DOWN)?;
        if down.is_some() && down.as_ref().map(|n| &n.0) != up.as_ref().map(|n| &n.0) { return Ok(()); }
        let sent: Option<String> = db.query_row("SELECT MAX(sent_at) FROM _sends WHERE entity = ?1 AND state = 'sent' AND personal_connection IS NULL",
            params![entity], |r| r.get(0)).map_err(dberr)?;
        let mark = sent.into_iter().chain(up.map(|n| n.1)).max().unwrap_or_else(|| "never".into());
        crate::push::notify_admins_checked(db, &format!("send-down-{}-{}", entity, mark), DOWN, body, "#/Connectors")?;
        Ok(())
    }).map_err(dberr)?
}

/// Close an outage if admins were told it began.
pub fn connection_up(app: &App, entity: &str) -> Result<(), ApiErr> {
    let db = &app.db;
    db.transaction(|| {
        let Some((mark, _)) = connection_notice(db, entity, "down", DOWN)? else { return Ok(()) };
        if connection_notice(db, entity, "up", UP)?.is_some_and(|n| n.0 == mark) { return Ok(()); }
        let body = format!("Email sending resumed at {}. Approved emails that failed only because of the sign-in are sent again automatically if still eligible. Send other failed emails again from their records.",
            crate::local_time(&app.contract, crate::unix_millis()));
        crate::push::notify_admins_checked(db, &format!("send-up-{}-{}", entity, mark), UP, &body, "#/Connectors")?;
        Ok(())
    }).map_err(dberr)?
}

/// A personal outage has exactly one recipient and a stable id across retries.
pub fn personal_connection_notice(app: &App, owner: &str, address: &str, outage: &str, recovered: bool) -> Result<(), ApiErr> {
    let db = &app.db;
    db.transaction(|| {
        let down = format!("send-personal-down-{outage}");
        let (id, title, body) = if recovered {
            let was_told = db.query_row("SELECT 1 FROM _notifications WHERE id = ?1 AND \"user\" = ?2", params![down, owner], |_| Ok(()))
                .optional().map_err(dberr)?.is_some();
            if !was_told { return Ok(()); }
            (format!("send-personal-up-{outage}"), UP.into(),
                format!("Email sending resumed for {address}. Approved emails that failed because of the sign-in are sent again automatically if still eligible."))
        } else {
            (down, format!("Sign in again to send as {address}"),
                "Open Settings > Connectors > Send email as me and sign in again with Microsoft.".into())
        };
        crate::push::enqueue(db, owner, &id, (&title, Some(&body), Some("#/Connectors")), None, None)
    }).map_err(dberr)?
}

fn attempt_down(app: &App, row: &Attempt, error: Option<&str>, now: i64) -> Result<(), ApiErr> {
    // The mailbox is logged during the attempt, after `row` was read.
    let mailbox: Option<String> = app.db.query_row("SELECT mailbox FROM _sends WHERE id = ?1", params![row.id], |r| r.get(0)).map_err(dberr)?;
    let from = mailbox.or_else(|| row.mailbox.clone()).filter(|m| !m.is_empty()).map(|m| format!(" from {}", m)).unwrap_or_default();
    let error = error.unwrap_or("the connector is not ready").trim().trim_end_matches('.');
    let signin = sender(&row.connector).and_then(|s| s.signin_error()).is_none_or(|e| e == error);
    let body = format!(
        "An email{} could not be sent at {}: {}. Every email will fail the same way until this is fixed, and the person who sent each one is told. Open Settings > Connectors and {}.",
        from, crate::local_time(&app.contract, now.max(0) as u64), error, if signin { "press Connect again" } else { "check the connection" },
    );
    connection_down(app, &row.entity, &body)
}

/// The sent copy is dated by the provider's clock, so look from a little before.
fn looked_since(row: &Attempt, now: i64) -> String {
    iso(row.attempt_at.unwrap_or(now).saturating_sub(2 * MINUTE).max(0) as u64)
}

fn look(app: &App, row: &Attempt, now: i64) -> Lookup {
    let edef = &app.contract["entities"][&row.entity];
    match (sender(&row.connector), edef["send"].as_object(), row.mailbox.as_deref().or(row.employee_mailbox.as_deref())) {
        (Some(sender), Some(options), Some(mailbox)) if super::connector_of(edef) == Some(row.connector.as_str()) => {
            sender.lookup(&row.entity, options, mailbox, &row.id, &looked_since(row, now))
        }
        _ => Lookup::CannotLook,
    }
}

/// Saves what a lookup found: sent, not sent (not found twice, ten minutes
/// apart), or look again later.
pub fn looked(app: &App, claim: Claim, lookup: Lookup, now: i64) -> Result<(), ApiErr> {
    let Claim { ref row, lease, started, .. } = claim;
    let (next, first) = match lookup {
        Lookup::Found { sent_at, message_id } => {
            return finish(app, row, "unknown", lease, SendOutcome::Sent { sent_at, message_id }, &Settings::default(), started, now).map(|_| ());
        }
        Lookup::CannotLook => (None, row.first_empty),
        Lookup::NotFound { complete: false } => (Some(now + POLL), row.first_empty),
        Lookup::NotFound { complete: true } => match row.first_empty {
            Some(first) if now >= first + 10 * MINUTE => {
                let outcome = SendOutcome::Failed { error: "The email did not leave".into(), code: None, retry_after: None };
                return finish(app, row, "unknown", lease, outcome, &Settings::default(), started, now).map(|_| ());
            }
            Some(first) => (Some(first + 10 * MINUTE), Some(first)),
            None if now >= started + 3 * MINUTE => (Some(now + 10 * MINUTE), Some(now)),
            None => (Some(started + 3 * MINUTE), None),
        },
    };
    app.db.execute("UPDATE _sends SET due_at = ?2, first_empty = ?3 WHERE id = ?1 AND state = 'unknown' AND due_at = ?4",
        params![row.id, next, first, lease]).map_err(dberr)?;
    Ok(())
}

fn apply(app: &App, row: &Attempt, now: i64) -> Result<(), ApiErr> {
    let db = &app.db;
    crate::limits::settle(db, &app.contract, 1)?;
    let res = db.transaction(|| {
        let n = db.execute("UPDATE _sends SET apply_at = NULL, apply_error = NULL WHERE id = ?1 AND apply_at = ?2 AND state = ?3",
            params![row.id, row.apply_at, row.state]).map_err(dberr)?;
        if n == 0 || !row.is_latest(db)? { return Ok(()); }
        let edef = &app.contract["entities"][&row.entity];
        if super::connector_of(edef) != Some(row.connector.as_str()) { return Ok(()); }
        let Some(on) = contract::on_move(edef) else { return Ok(()) };
        let field = text(&edef["lifecycle"], "field");
        let to = text(&edef["send"]["results"], &row.state);
        let Ok(rec) = get_one(db, &row.entity, &row.record) else { return Ok(()) };
        let from = text(&rec, field);
        if from == to || (rec[field] != on["to"] && rec[field] != edef["send"]["results"]["unknown"]) { return Ok(()); }
        if !contract::moves(edef).any(|m| contract::from(m, from) && m["to"] == to && contract::allows_connector(m)) {
            return Err((422, "transition_not_allowed", "The record has no connector move for this send result".into(), None));
        }
        let mut body = json!({(field): to, "version": rec["version"]});
        for (f, _, fact) in connectors::from_fields(edef).into_iter().filter(|(_, _, f)| result_fact(edef, f).is_some()) {
            body[f] = match fact {
                "error" => json!(row.error),
                "sent_at" => json!(row.sent_at),
                "internet_message_id" => json!(row.message_id),
                _ => Value::Null,
            };
        }
        let actor = connectors::actor(&row.connector);
        let (name, surface) = crate::ctx();
        crate::set_ctx(&actor.name, "connector");
        let path = format!("/api/v1/records/{}/{}", row.entity, crate::path_encode(&row.record));
        let store = crate::documents::current_store();
        crate::documents::set_store(app.files.clone());
        let saved = crate::handle(db, &app.contract, &actor, "PATCH", &path, &body.to_string());
        crate::documents::set_store(store);
        crate::set_ctx(&name, &surface);
        saved.map(|_| ())
    }).map_err(dberr)?;
    if let Err(e) = res {
        let error = if e.1 == "transition_not_allowed" { "The record has no connector move for this send result" } else { "The record refused the send result move" };
        db.execute("UPDATE _sends SET apply_at = ?2, apply_error = ?3 WHERE id = ?1 AND apply_at = ?4 AND state = ?5",
            params![row.id, now + POLL, error, row.apply_at, row.state]).map_err(dberr)?;
    }
    Ok(())
}

struct Refused {
    id: String,
    record: String,
    version: i64,
    owner: Option<String>,
    recipients: Option<String>,
    content: Option<String>,
    approved: String,
    personal_approver: Option<String>,
}

/// Continue an earlier approval after its sending connector recovers.
/// The host owns the recovery trigger. Each record is isolated inside the
/// transaction so its move, audit and enqueue commit with the owner's notice.
pub fn resend_refused(app: &App, entity: &str, now: i64, settings: &Settings, can_send: impl Fn(&str) -> bool) -> Result<(), ApiErr> {
    resend_connection(app, entity, now, None, |message| settings.allows(&message.from) && can_send(&message.from))
}

pub fn resend_personal(app: &App, entity: &str, now: i64, id: &str, address: &str, connection_owner: &str) -> Result<(), ApiErr> {
    resend_connection(app, entity, now, Some(id), |message| {
        address.eq_ignore_ascii_case(&message.from) && message.authority.allows(connection_owner)
    })
}

fn resend_connection(app: &App, entity: &str, now: i64, personal: Option<&str>, can_send: impl Fn(&Message) -> bool) -> Result<(), ApiErr> {
    if email::practice_active(&app.db) { return Ok(()); }
    let edef = &app.contract["entities"][entity];
    if connectors::source_of(edef).is_some() || !app.db.sends() { return Ok(()); }
    let Some(connector) = super::connector_of(edef) else { return Ok(()) };
    let (Some(error), Some(on)) = (sender(connector).and_then(|s| s.signin_error()), contract::on_move(edef)) else { return Ok(()) };
    let db = &app.db;
    let since = iso(now.saturating_sub(7 * 24 * 60 * MINUTE).max(0) as u64);
    let at = iso(now.max(0) as u64);
    let (actor, surface) = crate::ctx();
    crate::set_ctx(&connectors::actor(connector).name, "connector");
    let done = db.transaction(|| {
        let mut stmt = db.prepare(
            "SELECT s.id, s.record, s.record_version, s.owner, s.recipients, s.content, first.created_at, s.personal_approver
             FROM _sends s JOIN _sends first ON first.entity = s.entity AND first.record = s.record
                AND first.record_version = s.record_version AND first.attempt = 1
             WHERE s.entity = ?1 AND s.connector = ?2 AND s.state = 'failed' AND s.error = ?3 AND s.employee IS NULL
                AND COALESCE(s.personal_connection, '') = ?6
                AND (s.provider_code IS NULL OR s.provider_code = '401')
                AND s.updated_at BETWEEN ?4 AND ?5 AND s.apply_at IS NULL AND s.apply_error IS NULL
                AND s.id = (SELECT latest.id FROM _sends latest WHERE latest.entity = s.entity AND latest.record = s.record
                    ORDER BY latest.record_version DESC, latest.attempt DESC LIMIT 1)
                AND (SELECT COUNT(*) FROM _sends f WHERE f.entity = s.entity AND f.record = s.record
                    AND f.state = 'failed' AND f.error = ?3 AND (f.provider_code IS NULL OR f.provider_code = '401')
                    AND f.updated_at BETWEEN ?4 AND ?5) <= 3
             ORDER BY s.updated_at, s.id"
        ).map_err(dberr)?;
        let rows = stmt.query_map(params![entity, connector, error, since, at, personal.unwrap_or_default()], |r| Ok(Refused {
            id: r.get(0)?, record: r.get(1)?, version: r.get(2)?, owner: r.get(3)?, recipients: r.get(4)?, content: r.get(5)?,
            approved: r.get(6)?, personal_approver: r.get(7)?,
        })).map_err(dberr)?.collect::<Result<Vec<_>, _>>().map_err(dberr)?;
        let mut notices = BTreeMap::<String, Vec<(String, String)>>::new();
        let mut error = None;
        for row in rows {
            let Some(owner) = row.owner.as_deref().and_then(|name| crate::users::actor_for(db, name)) else { continue };
            match db.savepoint(|| resend_one(app, entity, edef, connector, on, &row, &owner, &can_send, now)).map_err(dberr)? {
                Ok(Some(label)) => notices.entry(owner.name).or_default().push((row.id, label)),
                Ok(None) => {}
                Err(e) => { error.get_or_insert(e); }
            }
        }
        for (user, emails) in notices {
            let n = emails.len();
            let title = if n == 1 { "Sending 1 email again".into() } else { format!("Sending {} emails again", n) };
            let mut body = "The saved sign-in expired. These approved emails failed because of it and are being sent now:".to_string();
            for (_, label) in emails.iter().take(10) { body.push_str(&format!("\n• {}", label)); }
            if n > 10 { body.push_str(&format!("\nand {} more", n - 10)); }
            let id = format!("send-again-{}", emails[0].0);
            crate::push::enqueue(db, &user, &id, (&title, Some(&body), None), None, None)?;
        }
        Ok::<_, ApiErr>(error)
    });
    crate::set_ctx(&actor, &surface);
    match done.map_err(dberr)?? {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn resend_one(app: &App, entity: &str, edef: &Value, connector: &str, on: &Value, row: &Refused, owner: &Actor,
    can_send: &impl Fn(&Message) -> bool, now: i64) -> Result<Option<String>, ApiErr> {
    let Some(content) = row.content.as_deref() else { return Ok(None) };
    let db = &app.db;
    if email::authored(db, entity, &row.record)?.is_some() { return Ok(None); }
    crate::documents::lock_template_writes(db, &app.contract)?;
    let stage = text(&edef["lifecycle"], "field");
    let Some((raw, created, updated)) = db.query_row(
        &format!("SELECT data, created_at, updated_at FROM \"{}\" WHERE id = ?1 AND version = ?2", entity),
        params![row.record, row.version + 1], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
    ).optional().map_err(dberr)? else { return Ok(None) };
    let Ok(mut data) = serde_json::from_str::<serde_json::Map<String, Value>>(&raw) else { return Ok(None) };
    if data.get(stage) != edef["send"]["results"].get("failed") { return Ok(None); }
    let cur = crate::record(&row.record, row.version + 1, &created, &updated, &raw);
    if !access::can(db, &app.contract, edef, owner, "update", &cur) || !approvals::may_move_for(&app.contract, edef, owner, on) {
        return Ok(None);
    }
    let old = Value::Object(data.clone());
    data.insert(stage.into(), on["to"].clone());
    let at = iso(now.max(0) as u64);
    let version = row.version + 2;
    let mut worked = Value::Object(data);
    let values = crate::record(&row.record, version, &created, &at, &worked.to_string());
    let mut draft = Draft::load(app, entity, edef, &row.record, &row.id, values.clone(), None)
        .map_err(|message| (500, "db_error", message, None))?;
    draft.message.authority.owner.clone_from(&row.personal_approver);
    if draft.content_hash() != content || draft.bad_recipient || !can_send(&draft.message) ||
        super::check_refs(db, &app.contract, edef, owner, &draft.values).is_err() {
        return Ok(None);
    }
    let loader = crate::lookups::Loader::new(db, &app.contract);
    let mut old_worked = old.clone();
    crate::work_out(&loader, entity, edef, Some(&row.record), &mut old_worked);
    crate::work_out(&loader, entity, edef, Some(&row.record), &mut worked);
    if !basewright_engine::check_transition_as(edef, Some(&old_worked), &worked, Some(&access::user_binding(&app.contract, owner))).is_empty() ||
        !basewright_engine::check_invariants(edef, &worked).is_empty() {
        return Ok(None);
    }
    let mut recipients = draft.message.recipients;
    let logged = row.recipients.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
    let before_reply = recipients.log();
    for (field, def) in super::to_fields(edef) {
        let id = text(&draft.values, field);
        if id.is_empty() { continue; }
        let target = text(def, "entity");
        match text(def, "to") {
            "attach_document" => {
                let newer = db.query_row("SELECT 1 FROM _documents WHERE entity = ?1 AND record_id = ?2 AND rendered_at > ?3 LIMIT 1",
                    params![target, id, row.approved], |_| Ok(())).optional().map_err(dberr)?;
                if newer.is_some() { return Ok(None); }
            }
            "reply_to" => {
                let (answered, from) = super::quote::reply_since(app, target, id, &row.approved)?;
                if answered { return Ok(None); }
                if recipients.to.is_empty() && super::message::address_ok(&from) { recipients.to.push(from); }
            }
            _ => {}
        }
    }
    if recipients.to.is_empty() || !logged.is_some_and(|r| r == before_reply || r == recipients.log()) { return Ok(None); }
    crate::lookups::detach(&mut worked);
    let loader = crate::lookups::Loader::new(db, &app.contract);
    let _access = crate::documents::scope_template_write_access(&loader, owner)?;
    // the same cross-record checks as any save (overlaps, unique fields and keys)
    crate::check_unique(db, entity, edef, worked.as_object_mut().unwrap(), Some(&row.record))?;
    let before = crate::documents::templates_before_write(&loader, Some(owner))?;
    let n = db.execute(&format!("UPDATE \"{}\" SET data = ?1, version = version + 1, updated_at = ?2 WHERE id = ?3 AND version = ?4", entity),
        params![worked.to_string(), at, row.record, row.version + 1]).map_err(dberr)?;
    if n == 0 { return Ok(None); }
    crate::history::record(db, entity, edef, &row.record, version, Some(&cur), worked.as_object().unwrap())?;
    crate::stored_rollups::on_write(db, &app.contract, entity, Some(&old), Some(&worked))?;
    let loader = crate::lookups::Loader::new(db, &app.contract);
    crate::documents::check_template_write(&loader, &before, Some(owner), |ent, id| ent == entity && id == row.record)?;
    crate::audit_checked(db, entity, &row.record, "update")?;
    let authority = (Some(owner.name.as_str()), row.personal_approver.as_deref());
    enqueue_attempt(db, entity, &row.record, connector, version, authority, now)?;
    crate::automations::on_write(db, &app.contract, entity, &row.record, Some(&old), worked.as_object().unwrap(), Some(on), version)?;
    let label = crate::access::can(db, &app.contract, edef, owner, "read", &values)
        .then(|| mail_label(app, edef, owner, &values)).flatten();
    Ok(Some(label.unwrap_or_else(|| "Email".into())))
}

fn mail_label(app: &App, edef: &Value, user: &Actor, rec: &Value) -> Option<String> {
    crate::labels::item_template(&app.contract, edef, user).and_then(|t| crate::labels::item_name(&app.db, &app.contract, edef, user, &t, rec))
        .map(|n| n.chars().take(120).collect())
}

/// Tells the person who sent it. The body names the email and gives the
/// error itself (already redacted), so the notification alone says what
/// happened; both only when the person may still read the email.
fn notify(app: &App, row: &Attempt, state: &str, error: Option<&str>) -> Result<(), ApiErr> {
    let Some(user) = row.owner.as_deref().and_then(|u| crate::users::actor_for(&app.db, u)) else { return Ok(()) };
    let edef = &app.contract["entities"][&row.entity];
    let rec = get_one(&app.db, &row.entity, &row.record).ok().filter(|rec| crate::access::can(&app.db, &app.contract, edef, &user, "read", rec));
    let can_open = rec.is_some();
    let (title, next) = if state == "failed" {
        ("Email send failed", "Open the email to check it and send it again.")
    } else {
        ("Email send result unknown", "Check the email log before trying to send again.")
    };
    let error = error.map(|e| e.trim().trim_end_matches('.')).filter(|e| !e.is_empty());
    let error = error.filter(|_| rec.as_ref().is_some_and(|record| {
        crate::access::field_rules(&app.contract, edef, &user, "read").is_none_or(|grants|
            grants.allowed(&crate::access::Links::new(&app.db, &app.contract), edef, &user, record).is_none())
    }));
    let body = match (&rec, error) {
        (Some(rec), Some(error)) => {
            let name = mail_label(app, edef, &user, rec).map(|n| format!("“{}”: ", n)).unwrap_or_default();
            format!("{}{}. {}", name, error, next)
        }
        _ if state == "failed" => "Open the record or email log to see what happened.".to_string(),
        _ => next.to_string(),
    };
    let id = format!("send-{}-{}", row.id, state);
    let url = format!("#/{}/{}", row.entity, crate::path_encode(&row.record));
    let record = can_open.then_some((row.entity.as_str(), row.record.as_str()));
    crate::push::enqueue(&app.db, &user.name, &id, (title, Some(body.as_str()), can_open.then_some(url.as_str())), record, None)
}

pub(crate) fn list(app: &App, actor: &Actor, entity: &str, query: &str) -> Result<Value, ApiErr> {
    crate::need(actor, Scope::Build)?;
    let def = app.contract["entities"].get(entity).ok_or_else(|| (404, "unknown_entity", format!("unknown entity `{}`", entity), None))?;
    if super::connector_of(def).is_none() {
        return Err((422, "not_a_connector_entity", format!("{} has no `send` connector", entity), None));
    }
    let q: std::collections::HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
    let num = |name: &str, default| match q.get(name) {
        Some(v) => v.parse::<i32>().ok().filter(|n| *n >= 0).ok_or_else(|| (400, "bad_request", format!("{} must be a non-negative number", name), Some(name.into()))),
        None => Ok(default),
    };
    let limit = num("limit", 100)?.clamp(1, 500);
    let offset = num("offset", 0)?;
    let mut st = app.db.prepare("SELECT id, created_at, record, mailbox, recipients, state, COALESCE(error, apply_error), provider_code
        FROM _sends WHERE entity = ?1 ORDER BY created_at DESC, record_version DESC, attempt DESC, id DESC LIMIT ?2 OFFSET ?3").map_err(dberr)?;
    let items: Vec<Value> = st.query_map(params![entity, limit + 1, offset], |r| {
        let recipients = r.get::<_, Option<String>>(4)?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
        Ok(json!({"id": r.get::<_, String>(0)?, "when": r.get::<_, String>(1)?, "record": r.get::<_, String>(2)?, "mailbox": r.get::<_, Option<String>>(3)?,
            "recipients": recipients, "state": r.get::<_, String>(5)?, "error": r.get::<_, Option<String>>(6)?, "provider_code": r.get::<_, Option<String>>(7)?}))
    }).map_err(dberr)?.collect::<Result<_, _>>().map_err(dberr)?;
    let next = (items.len() as i32 > limit).then_some(i64::from(offset) + i64::from(limit));
    // a line shows recipients and mailbox: only for an email record the caller may read
    // (the page may then hold fewer lines than `limit`; `next_offset` still pages the log)
    let template = crate::labels::item_template(&app.contract, def, actor);
    let grants = crate::access::field_rules(&app.contract, def, actor, "read").filter(|_| actor.external.is_none());
    let links = crate::access::Links::new(&app.db, &app.contract);
    let items: Vec<Value> = items.into_iter().take(limit as usize).filter_map(|mut item| {
        let record = get_one(&app.db, entity, text(&item, "record")).ok();
        if !actor.all_data && !record.as_ref().is_some_and(|r| crate::access::can(&app.db, &app.contract, def, actor, "read", r)) {
            return None;
        }
        if grants.as_ref().zip(record.as_ref()).is_some_and(|(grants, record)| grants.allowed(&links, def, actor, record).is_some()) {
            for field in ["mailbox", "recipients", "state", "error", "provider_code"] {
                item.as_object_mut().unwrap().remove(field);
            }
        }
        item["label"] = json!(template.as_deref().zip(record.as_ref()).and_then(|(t, r)| crate::labels::item_name(&app.db, &app.contract, def, actor, t, r)));
        Some(item)
    }).collect();
    Ok(json!({"items": items, "next_offset": next}))
}
