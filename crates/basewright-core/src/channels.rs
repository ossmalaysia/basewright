//! Screen-managed external principals and short-lived subject credentials.
use crate::auth::{self, Actor, ExternalActor, Scope, Via};
use crate::{audit, dberr, params, ApiErr, App, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::{LazyLock, Mutex};

pub const MCP_PATH: &str = "/mcp/external";
pub(crate) const ADMIN_PATH: &str = "/api/v1/external/channels";
pub const TOKEN_PATH: &str = "/api/v1/external/tokens";
const SECRET_PREFIX: &str = "kl_channel_";
const TOKEN_PREFIX: &str = "kl_subject_";
const TTL: i64 = 900;
const SUBJECT_LIMIT: u32 = 10;
const CHANNEL_LIMIT: u32 = 120;

pub(crate) fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS _external_channels (
            name TEXT PRIMARY KEY, hash TEXT NOT NULL UNIQUE, subject_kinds TEXT NOT NULL,
            role TEXT NOT NULL, tools TEXT NOT NULL, enabled INTEGER NOT NULL,
            created_by TEXT NOT NULL, created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS _external_tokens (
            hash TEXT PRIMARY KEY, channel_hash TEXT NOT NULL, subject TEXT NOT NULL, expires BIGINT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS _external_tokens_expiry ON _external_tokens (expires);
        CREATE INDEX IF NOT EXISTS _external_tokens_channel ON _external_tokens (channel_hash);
    ").map_err(|e| e.to_string())
}

pub(crate) fn credential(value: &str) -> bool {
    value.starts_with(SECRET_PREFIX) || value.starts_with(TOKEN_PREFIX)
}

fn unauthorized() -> ApiErr {
    (
        401,
        "unauthorized",
        "an active external credential is required".into(),
        None,
    )
}

fn invalid(field: &str, message: &str) -> ApiErr {
    (422, "invalid_channel", message.into(), Some(field.into()))
}

/// Only called by HTTP after checking that the caller has a browser session.
pub(crate) fn manage(
    app: &App,
    actor: &Actor,
    method: &str,
    path: &[&str],
    body: &str,
) -> Result<(u16, Value), ApiErr> {
    crate::need(actor, Scope::Owner)?;
    let db = &app.db;
    match (method, path) {
        ("GET", []) => {
            let mut stmt = db.prepare("SELECT name, subject_kinds, role, tools, enabled, created_by, created_at FROM _external_channels ORDER BY name").map_err(dberr)?;
            let items = stmt.query_map([], |r| Ok(json!({
                "name": r.get::<_, String>(0)?,
                "subject_kinds": auth::parse_roles(r.get(1)?),
                "role": r.get::<_, String>(2)?,
                "tools": auth::parse_roles(r.get(3)?),
                "enabled": r.get::<_, i64>(4)? == 1,
                "created_by": r.get::<_, String>(5)?,
                "created_at": r.get::<_, String>(6)?,
            }))).map_err(dberr)?.collect::<Result<Vec<_>, _>>().map_err(dberr)?;
            let subject_kinds: Vec<_> = app.contract["external"]["identities"].as_object().into_iter().flat_map(|m| m.keys()).collect();
            let roles: Vec<_> = app.contract["roles"].as_object().into_iter().flat_map(|m| m.keys())
                .filter(|role| crate::access::external_role(&app.contract, role)).collect();
            Ok((200, json!({"items": items, "subject_kinds": subject_kinds, "roles": roles, "tools": crate::mcp::EXTERNAL_TOOLS})))
        }
        ("POST", []) => {
            let data = crate::parse_body(body)?;
            let name = data.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if matches!(name, "" | "." | "..") || name.len() > 100 || !name.bytes().all(|ch| ch.is_ascii_alphanumeric() || b"-_.".contains(&ch)) {
                return Err(invalid("name", "use up to 100 letters, digits, '-', '_' or '.'"));
            }
            let role = data.get("role").and_then(Value::as_str).filter(|r| crate::access::external_role(&app.contract, r))
                .ok_or_else(|| invalid("role", "choose an external contract role"))?;
            let allowed = |field: &str, accepts: &dyn Fn(&str) -> bool| {
                data.get(field).and_then(Value::as_array).and_then(|values| values.iter()
                    .map(|value| value.as_str().filter(|name| accepts(name))).collect::<Option<BTreeSet<_>>>())
                    .ok_or_else(|| invalid(field, "choose only values allowed by the contract and external MCP"))
            };
            let kinds = allowed("subject_kinds", &|kind| app.contract["external"]["identities"].get(kind).is_some())?;
            if kinds.is_empty() {
                return Err(invalid("subject_kinds", "choose at least one subject kind"));
            }
            let tools = allowed("tools", &|tool| crate::mcp::EXTERNAL_TOOLS.contains(&tool))?;
            let secret = auth::secret(SECRET_PREFIX).map_err(|e| (500, "server_error", e, None))?;
            let created = db.execute("INSERT INTO _external_channels
                (name, hash, subject_kinds, role, tools, enabled, created_by, created_at)
                VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7) ON CONFLICT (name) DO NOTHING",
                params![name, auth::hash(&secret), json!(kinds).to_string(), role, json!(tools).to_string(), actor.name, crate::now()]
            ).map_err(dberr)?;
            if created == 0 {
                return Err((409, "channel_exists", "a channel already has that name".into(), Some("name".into())));
            }
            audit(db, "_external_channel", name, "create");
            Ok((201, json!({"name": name, "secret": secret})))
        }
        ("POST", [name, "disable"]) => {
            change(db, name, "UPDATE _external_channels SET enabled = 0 WHERE name = ?1", "disable")
        }
        ("DELETE", [name]) => db.transaction(|| {
            db.execute("DELETE FROM _external_tokens WHERE channel_hash IN (SELECT hash FROM _external_channels WHERE name = ?1)", params![name]).map_err(dberr)?;
            change(db, name, "DELETE FROM _external_channels WHERE name = ?1", "delete")
        }).map_err(dberr)?,
        _ => Err((404, "not_found", "no such channel route".into(), None)),
    }
}

fn change(db: &Connection, name: &str, sql: &str, action: &str) -> Result<(u16, Value), ApiErr> {
    if db.execute(sql, params![name]).map_err(dberr)? == 0 {
        return Err((404, "not_found", "no channel with that name".into(), None));
    }
    audit(db, "_external_channel", name, action);
    Ok((200, json!({"name": name, "changed": true})))
}

#[derive(Default)]
struct Window {
    minute: i64,
    channels: HashMap<String, ChannelCount>,
}

#[derive(Default)]
struct ChannelCount {
    total: u32,
    subjects: HashMap<(String, String), u32>,
}

fn allow_exchange(channel: &str, kind: &str, value: String, now: i64) -> Result<(), ApiErr> {
    static LIMITS: LazyLock<Mutex<Window>> = LazyLock::new(|| Mutex::new(Window::default()));
    let mut window = LIMITS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if window.minute != now / 60 {
        *window = Window {
            minute: now / 60,
            ..Window::default()
        };
    }
    let count = window.channels.entry(channel.into()).or_default();
    let limited = || {
        (
            429,
            "rate_limited",
            "too many subject token requests this minute".into(),
            None,
        )
    };
    if count.total >= CHANNEL_LIMIT {
        return Err(limited());
    }
    let subject = count.subjects.entry((kind.into(), value)).or_default();
    count.total += 1;
    if *subject >= SUBJECT_LIMIT {
        return Err(limited());
    }
    *subject += 1;
    Ok(())
}

fn epoch() -> i64 {
    (crate::unix_millis() / 1000) as i64
}

pub(crate) fn exchange(
    app: &App,
    bearer: Option<&str>,
    body: &str,
) -> Result<(u16, Value), ApiErr> {
    let digest = auth::hash(
        bearer
            .filter(|s| s.starts_with(SECRET_PREFIX))
            .ok_or_else(unauthorized)?,
    );
    let db = &app.db;
    let (kinds, role) = db
        .query_row(
            "SELECT subject_kinds, role FROM _external_channels WHERE hash = ?1 AND enabled = 1",
            params![digest],
            |r| Ok((auth::parse_roles(r.get(0)?), r.get::<_, String>(1)?)),
        )
        .map_err(|_| unauthorized())?;
    if !crate::access::external_role(&app.contract, &role) {
        return Err(unauthorized());
    }
    let body = crate::parse_body(body)?;
    let subject = body
        .get("subject")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 512)
        .unwrap_or("");
    let (kind, value) = auth::subject_parts(&app.contract, subject)
        .filter(|(kind, _)| kinds.iter().any(|allowed| allowed == kind))
        .ok_or((
            422,
            "invalid_subject",
            "use kind:value with a subject kind allowed by this channel".into(),
            Some("subject".into()),
        ))?;
    let now = epoch();
    allow_exchange(&digest, kind, value, now)?;
    let token = auth::secret(TOKEN_PREFIX).map_err(|e| (500, "server_error", e, None))?;
    db.execute(
        "DELETE FROM _external_tokens WHERE expires <= ?1",
        params![now],
    )
    .map_err(dberr)?;
    let issued = db
        .execute(
            "INSERT INTO _external_tokens (hash, channel_hash, subject, expires)
        SELECT ?1, hash, ?2, ?3 FROM _external_channels WHERE hash = ?4 AND enabled = 1",
            params![auth::hash(&token), subject, now + TTL, digest],
        )
        .map_err(dberr)?;
    if issued == 0 {
        return Err(unauthorized());
    }
    Ok((200, json!({"token": token, "expires_in": TTL})))
}

pub(crate) fn authenticate(
    app: &App,
    bearer: Option<&str>,
) -> Result<(Actor, Vec<String>), ApiErr> {
    let digest = auth::hash(
        bearer
            .filter(|s| s.starts_with(TOKEN_PREFIX))
            .ok_or_else(unauthorized)?,
    );
    let (channel, subject, role, kinds, tools) = app.db.query_row(
        "SELECT c.name, t.subject, c.role, c.subject_kinds, c.tools FROM _external_tokens t
         JOIN _external_channels c ON t.channel_hash = c.hash WHERE t.hash = ?1 AND t.expires > ?2 AND c.enabled = 1",
        params![digest, epoch()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
            auth::parse_roles(r.get(3)?), auth::parse_roles(r.get(4)?))),
    ).map_err(|_| unauthorized())?;
    if !crate::access::external_role(&app.contract, &role)
        || !auth::subject_parts(&app.contract, &subject)
            .is_some_and(|(kind, _)| kinds.iter().any(|allowed| allowed == kind))
    {
        return Err(unauthorized());
    }
    let subject_id = auth::resolve_subject(&app.contract, &app.db, &subject);
    let actor = Actor {
        mailbox: None,
        send_from: None,
        name: channel.clone(),
        client: None,
        owner: None,
        via: Via::Mcp,
        scope: Scope::Use,
        key: false,
        all_data: false,
        roles: vec![role],
        external: Some(ExternalActor {
            channel,
            subject,
            subject_id,
        }),
    };
    Ok((actor, tools))
}
