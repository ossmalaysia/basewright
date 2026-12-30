//! Outbound webhooks: an automation's `webhook` action tells another system
//! that something happened, such as a website that should rebuild a page
//! once an article is published.
//!
//! ```yaml
//! webhooks:
//!   site:
//!     url: https://www.example.com/api/revalidate   # or url_env: SITE_WEBHOOK_URL
//!     secret_env: SITE_WEBHOOK_SECRET               # optional: sign each delivery
//! automations:
//!   tell_the_site:
//!     run_as: site_bot
//!     when: { entity: Article, moves: [publish, unpublish] }
//!     do:
//!       - webhook: { to: site, fields: [slug, status] }   # or just `webhook: site`
//! ```
//!
//! - Off unless a contract names one. A `webhook` step is part of the
//!   automation's run: it puts one delivery in `_webhook_outbox` and moves the
//!   run on, together. The host sends it (the native program in its runner,
//!   the Cloudflare Worker in its alarm), never during a request.
//! - The body is JSON: `{webhook, automation, entity, id, at, data}`. `data`
//!   has only the stored fields the action lists (never a file field).
//! - Each POST carries `X-Basewright-Webhook`, `X-Basewright-Delivery` (the
//!   delivery's id, the same on each retry), and with `secret_env`,
//!   `X-Basewright-Timestamp` and `X-Basewright-Signature: sha256=<hex>`, the
//!   HMAC-SHA256 of `<timestamp>.<body>` with the secret.
//! - Addresses come only from the contract (owner-approved) or the server's
//!   environment: `https://`, or `http://` to localhost for development. No
//!   redirect is followed. Secrets are never in the contract.
//! - 2xx is sent. 408, 429, 5xx or no answer is tried again after 1 minute,
//!   10 minutes and an hour, then `failed`; any other answer is `failed` at
//!   once. `GET /api/v1/webhooks/deliveries` lists them for builders.
use crate::auth::Actor;
use crate::{params, ApiErr, App, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _webhook_outbox (id TEXT PRIMARY KEY, webhook TEXT NOT NULL, automation TEXT, entity TEXT, record_id TEXT, body TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, due_at BIGINT NOT NULL, status TEXT NOT NULL, error TEXT, created_at TEXT, updated_at TEXT);
CREATE INDEX IF NOT EXISTS kq_webhook_outbox_due ON _webhook_outbox (status, due_at);
";

/// When a delivery that failed is tried again, by attempt.
pub const RETRY_MS: [u64; 3] = [60_000, 600_000, 3_600_000];
/// Deliveries sent in one pass at most.
pub const SEND_SLICE: usize = 20;
/// How long a delivery may stay claimed before another sender may take it again.
pub const CLAIM_MS: u64 = 5 * 60_000;

const KEYS: [&str; 4] = ["url", "url_env", "secret_env", "title"];

fn env_name_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') && !s.starts_with(|c: char| c.is_ascii_digit())
}

/// Where a webhook may post: https, or http to this machine (development).
pub fn url_ok(raw: &str) -> Result<(), String> {
    let u = url::Url::parse(raw).map_err(|_| format!("`{}` is not a web address", raw))?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match u.scheme() {
        "https" if u.host_str().is_some() => {}
        "http" if local => {}
        _ => return Err(format!("`{}`: a webhook posts only to an https:// address (or http://localhost while developing)", raw)),
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(format!("`{}`: put no user name or password in the address; use secret_env to sign deliveries", raw));
    }
    Ok(())
}

/// The contract's `webhooks:` section.
pub fn check(c: &Value) -> Vec<String> {
    let Some(w) = c.get("webhooks") else { return vec![] };
    let Some(map) = w.as_object() else { return vec!["webhooks: a map of names to { url or url_env, secret_env }".into()] };
    let mut errs = vec![];
    for (name, d) in map {
        let at = format!("webhooks.{}", name);
        if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
            errs.push(format!("{}: a name is letters, digits and '_'", at));
        }
        let Some(o) = d.as_object() else {
            errs.push(format!("{}: a map with url (or url_env) and, optionally, secret_env", at));
            continue;
        };
        for k in o.keys().filter(|k| !KEYS.contains(&k.as_str())) {
            errs.push(format!("{}: `{}` is not part of a webhook (use url or url_env, secret_env, title)", at, k));
        }
        for field in ["url_env", "secret_env"] {
            if o.get(field).and_then(Value::as_str).is_some_and(crate::env::private) {
                errs.push(format!("{at}.{field}: this server setting is reserved"));
            }
        }
        match (o.get("url"), o.get("url_env")) {
            (Some(Value::String(u)), None) => {
                if let Err(e) = url_ok(u) {
                    errs.push(format!("{}.url: {}", at, e));
                }
            }
            (None, Some(Value::String(e))) if env_name_ok(e) => {}
            (None, Some(_)) => errs.push(format!("{}.url_env: the name of a server setting, e.g. SITE_WEBHOOK_URL", at)),
            (Some(_), Some(_)) => errs.push(format!("{}: give url or url_env, not both", at)),
            _ => errs.push(format!("{}: give url (an https:// address) or url_env (a server setting that holds it)", at)),
        }
        match o.get("secret_env") {
            None => {}
            Some(Value::String(s)) if env_name_ok(s) => {}
            Some(_) => errs.push(format!("{}.secret_env: the name of a server setting that holds the signing secret, e.g. SITE_WEBHOOK_SECRET", at)),
        }
    }
    errs
}

/// The webhook an action names, and the fields it sends.
fn parts(action: &Value) -> (Option<&str>, Vec<&str>) {
    match action {
        Value::String(s) => (Some(s.as_str()), vec![]),
        Value::Object(o) => (
            o.get("to").and_then(|t| t.as_str()),
            o.get("fields").and_then(|f| f.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default(),
        ),
        _ => (None, vec![]),
    }
}

/// One `webhook:` action of an automation on `ename`.
pub fn check_action(c: &Value, ename: &str, edef: &Value, at: &str, a: &Value) -> Vec<String> {
    let mut errs = vec![];
    if let Some(o) = a.as_object() {
        for k in o.keys().filter(|k| !crate::strict::extension(k)).filter(|k| !["to", "fields"].contains(&k.as_str())) {
            errs.push(format!("{}: `{}` is not part of a webhook action (use to, fields)", at, k));
        }
        if o.get("fields").is_some_and(|f| !f.as_array().is_some_and(|a| a.iter().all(|x| x.is_string()))) {
            errs.push(format!("{}.fields: a list of {} field names", at, ename));
        }
    } else if !a.is_string() {
        return vec![format!("{}: the name of a webhook, or {{ to: <webhook>, fields: [..] }}", at)];
    }
    let (to, fields) = parts(a);
    match to {
        Some(n) if c.pointer(&format!("/webhooks/{}", n)).is_some() => {}
        Some(n) => errs.push(format!("{}: `{}` is not a webhook; declare it under webhooks:", at, n)),
        None => errs.push(format!("{}.to: the name of a webhook declared under webhooks:", at)),
    }
    for f in fields {
        match edef.pointer(&format!("/fields/{}", f)) {
            Some(fd) if fd.get("type").and_then(|t| t.as_str()) == Some("file") => errs.push(format!("{}.fields: `{}` is a file field; a webhook sends no files", at, f)),
            Some(_) => {}
            None => errs.push(format!("{}.fields: `{}` is not a stored field of {}", at, f, ename)),
        }
    }
    errs
}

/// Queues one delivery for a `webhook` action on record `rec`. Runs inside the
/// automation step's transaction.
pub fn enqueue(app: &App, automation: &str, ent: &str, rec: &Value, action: &Value) -> Result<String, ApiErr> {
    let (to, fields) = parts(action);
    let to = to.ok_or((422, "rule_error", "a webhook action names no webhook".to_string(), None))?;
    let mut data = Map::new();
    for f in fields {
        data.insert(f.to_string(), rec.get(f).cloned().unwrap_or(Value::Null));
    }
    let id = crate::new_id();
    let rid = rec.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let body = json!({"webhook": to, "automation": automation, "entity": ent, "id": rid, "at": crate::now(), "data": data}).to_string();
    app.db
        .execute(
            "INSERT INTO _webhook_outbox (id, webhook, automation, entity, record_id, body, attempts, due_at, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, 'queued', ?8, ?8)",
            params![id, to, automation, ent, rid, body, crate::unix_millis() as i64, crate::now()],
        )
        .map_err(crate::dberr)?;
    Ok(id)
}

// ---- delivery, for the host that sends

/// One delivery to send.
#[derive(Debug, Clone)]
pub struct Due {
    pub id: String,
    pub webhook: String,
    pub body: String,
    pub attempts: i64,
}

/// The deliveries due now (queued, or claimed by a sender that stopped), at most `max`.
pub fn due(db: &Connection, max: usize) -> Vec<Due> {
    if crate::pause::on(db) {
        return vec![];
    }
    let now = crate::unix_millis() as i64;
    let Ok(mut st) = db.prepare("SELECT id, webhook, body, attempts FROM _webhook_outbox WHERE status IN ('queued', 'sending') AND due_at <= ?1 ORDER BY due_at LIMIT ?2") else { return vec![] };
    st.query_map(params![now, max as i64], |r| Ok(Due { id: r.get(0)?, webhook: r.get(1)?, body: r.get(2)?, attempts: r.get(3)? })).map(|rows| rows.filter_map(|x| x.ok()).collect()).unwrap_or_default()
}

/// When the next queued delivery is due (unix ms), if any.
pub fn next_due(db: &Connection) -> Option<u64> {
    if crate::pause::on(db) {
        return None;
    }
    db.query_row("SELECT MIN(due_at) FROM _webhook_outbox WHERE status IN ('queued', 'sending')", params![], |r| r.get::<_, Option<i64>>(0)).ok().flatten().map(|n| n.max(0) as u64)
}

/// Takes a due delivery; one compare-and-set, so two senders never both send it.
pub fn claim(db: &Connection, d: &Due) -> bool {
    if crate::pause::on(db) {
        return false;
    }
    let now = crate::unix_millis();
    db.execute(
        "UPDATE _webhook_outbox SET status = 'sending', due_at = ?2, updated_at = ?3 WHERE id = ?1 AND status IN ('queued', 'sending') AND due_at <= ?4",
        params![d.id, (now + CLAIM_MS) as i64, crate::now(), now as i64],
    )
    .map(|n| n == 1)
    .unwrap_or(false)
}

/// A delivery ready to post: the address, headers and body.
#[derive(Debug)]
pub struct Post {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// The POST for delivery `d`, with the address and secret looked up in the
/// server's settings by `env`. An error is a setting that is missing or wrong:
/// the delivery fails with it (no retry), so the owner sees what to fix.
pub fn prepare(contract: &Value, d: &Due, env: &dyn Fn(&str) -> Option<String>, now_secs: u64) -> Result<Post, String> {
    let def = contract.pointer(&format!("/webhooks/{}", d.webhook)).ok_or_else(|| format!("the webhook `{}` is no longer in the contract", d.webhook))?;
    for field in ["url_env", "secret_env"] {
        if def.get(field).and_then(Value::as_str).is_some_and(crate::env::private) {
            return Err("this server setting is reserved".into());
        }
    }
    let url = match (def.get("url").and_then(|u| u.as_str()), def.get("url_env").and_then(|u| u.as_str())) {
        (Some(u), _) => u.to_string(),
        (None, Some(name)) => env(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).ok_or_else(|| format!("the server setting {} (the webhook's address) is not set", name))?,
        _ => return Err(format!("the webhook `{}` has no address", d.webhook)),
    };
    // the setting may hold something else by mistake, and builders read this error
    url_ok(&url).map_err(|e| match def.get("url_env").and_then(Value::as_str) {
        Some(name) => format!("the server setting {name} does not hold a web address a webhook can post to (https://, without a user name or password)"),
        None => e,
    })?;
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("User-Agent".to_string(), "Basewright-Webhook".to_string()),
        ("X-Basewright-Webhook".to_string(), d.webhook.clone()),
        ("X-Basewright-Delivery".to_string(), d.id.clone()),
    ];
    if let Some(name) = def.get("secret_env").and_then(|s| s.as_str()) {
        let secret = env(name).filter(|v| !v.is_empty()).ok_or_else(|| format!("the server setting {} (the webhook's signing secret) is not set", name))?;
        let ts = now_secs.to_string();
        let sig = hmac_sha256(secret.as_bytes(), format!("{}.{}", ts, d.body).as_bytes());
        headers.push(("X-Basewright-Timestamp".to_string(), ts));
        headers.push(("X-Basewright-Signature".to_string(), format!("sha256={}", hex(&sig))));
    }
    Ok(Post { url, headers, body: d.body.clone().into_bytes() })
}

/// What became of one delivery.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Sent,
    /// Try again later while retries remain (408, 429, 5xx, no answer).
    Retry(String),
    /// Refused for good.
    Failed(String),
}

/// The outcome an answer's status code means.
pub fn outcome_of(status: u16) -> Outcome {
    match status {
        200..=299 => Outcome::Sent,
        408 | 429 | 500..=599 => Outcome::Retry(format!("answered {}", status)),
        _ => Outcome::Failed(format!("answered {}", status)),
    }
}

/// Records what became of delivery `d`.
pub fn delivered(db: &Connection, d: &Due, outcome: Outcome) {
    let now = crate::now();
    let attempts = d.attempts + 1;
    let (status, due, error) = match outcome {
        Outcome::Sent => ("sent", crate::unix_millis(), None),
        Outcome::Retry(e) => match usize::try_from(attempts).ok().and_then(|a| RETRY_MS.get(a - 1)) {
            Some(ms) => ("queued", crate::unix_millis() + ms, Some(e)),
            None => ("failed", crate::unix_millis(), Some(e)),
        },
        Outcome::Failed(e) => ("failed", crate::unix_millis(), Some(e)),
    };
    let _ = db.execute(
        "UPDATE _webhook_outbox SET status = ?2, attempts = ?3, due_at = ?4, error = ?5, updated_at = ?6 WHERE id = ?1",
        params![d.id, status, attempts, due as i64, error, now],
    );
}

pub const STATUSES: [&str; 4] = ["queued", "sending", "sent", "failed"];

/// `GET /api/v1/webhooks/deliveries`: newest first; `?status=`, `?webhook=`,
/// `?limit=` (default 50, at most 200) and `?offset=`. Bodies are shown only
/// to someone who may read all data.
pub fn list(db: &Connection, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    let (mut status, mut webhook, mut limit, mut offset) = (String::new(), String::new(), 50i64, 0i64);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (crate::pct(k), crate::pct(v));
        let num = |name: &str| v.parse::<i64>().ok().filter(|n| *n >= 0).ok_or((400, "bad_request", format!("{} must be a number", name), Some(name.to_string())));
        match k.as_str() {
            "status" if STATUSES.contains(&v.as_str()) => status = v,
            "status" => return Err((400, "bad_request", format!("status must be one of {}", STATUSES.join(", ")), Some("status".into()))),
            "webhook" => webhook = v,
            "limit" => limit = num("limit")?.clamp(1, 200),
            "offset" => offset = num("offset")?,
            other => return Err((400, "unknown_filter", format!("deliveries take status, webhook, limit and offset, not `{}`", other), Some(other.to_string()))),
        }
    }
    let filter = "(?1 = '' OR status = ?1) AND (?2 = '' OR webhook = ?2)";
    let total: i64 = db.query_row(&format!("SELECT COUNT(*) FROM _webhook_outbox WHERE {}", filter), params![status, webhook], |r| r.get(0)).map_err(crate::dberr)?;
    let mut st = db
        .prepare(&format!("SELECT id, webhook, automation, entity, record_id, body, attempts, due_at, status, error, created_at, updated_at FROM _webhook_outbox WHERE {} ORDER BY created_at DESC, id DESC LIMIT ?3 OFFSET ?4", filter))
        .map_err(crate::dberr)?;
    let all = actor.all_data;
    let items: Vec<Value> = st
        .query_map(params![status, webhook, limit, offset], |r| {
            let body: String = r.get(5)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?, "webhook": r.get::<_, String>(1)?, "automation": r.get::<_, Option<String>>(2)?,
                "entity": r.get::<_, Option<String>>(3)?, "record_id": r.get::<_, Option<String>>(4)?,
                "body": if all { serde_json::from_str::<Value>(&body).unwrap_or(Value::Null) } else { Value::Null },
                "attempts": r.get::<_, i64>(6)?, "due_at": crate::iso(r.get::<_, i64>(7)?.max(0) as u64), "status": r.get::<_, String>(8)?,
                "error": r.get::<_, Option<String>>(9)?, "created_at": r.get::<_, Option<String>>(10)?, "updated_at": r.get::<_, Option<String>>(11)?,
            }))
        })
        .map_err(crate::dberr)?
        .filter_map(|x| x.ok())
        .collect();
    let n = items.len() as i64;
    let mut out = json!({"items": items, "total": total});
    if offset + n < total {
        out["next_offset"] = json!(offset + n);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231_case_2() {
        assert_eq!(hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn only_https_or_local_http() {
        assert!(url_ok("https://www.example.com/api/revalidate").is_ok());
        assert!(url_ok("http://localhost:3000/api/revalidate").is_ok());
        assert!(url_ok("http://127.0.0.1:3000/x").is_ok());
        assert!(url_ok("http://www.example.com/x").is_err());
        assert!(url_ok("ftp://example.com/x").is_err());
        assert!(url_ok("https://user:pw@example.com/x").is_err());
        assert!(url_ok("not a url").is_err());
    }

    #[test]
    fn outcomes() {
        assert_eq!(outcome_of(204), Outcome::Sent);
        assert!(matches!(outcome_of(503), Outcome::Retry(_)));
        assert!(matches!(outcome_of(429), Outcome::Retry(_)));
        assert!(matches!(outcome_of(404), Outcome::Failed(_)));
        assert!(matches!(outcome_of(301), Outcome::Failed(_)));
    }

    #[test]
    fn prepare_signs_with_the_secret_from_settings() {
        let c = json!({"webhooks": {"site": {"url_env": "SITE_URL", "secret_env": "SITE_SECRET"}, "open": {"url": "https://example.com/hook"}}});
        let env = |k: &str| match k {
            "SITE_URL" => Some("https://example.com/api/revalidate".to_string()),
            "SITE_SECRET" => Some("s3cret".to_string()),
            _ => None,
        };
        let d = Due { id: "d1".into(), webhook: "site".into(), body: "{\"a\":1}".into(), attempts: 0 };
        let p = prepare(&c, &d, &env, 1_700_000_000).unwrap();
        assert_eq!(p.url, "https://example.com/api/revalidate");
        let h = |n: &str| p.headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default();
        assert_eq!(h("X-Basewright-Delivery"), "d1");
        assert_eq!(h("X-Basewright-Timestamp"), "1700000000");
        assert_eq!(h("X-Basewright-Signature"), format!("sha256={}", hex(&hmac_sha256(b"s3cret", b"1700000000.{\"a\":1}"))));
        let open = prepare(&c, &Due { webhook: "open".into(), ..d.clone() }, &env, 1).unwrap();
        assert!(open.headers.iter().all(|(k, _)| k != "X-Basewright-Signature"));
        let none = |_: &str| None;
        assert!(prepare(&c, &d, &none, 1).unwrap_err().contains("SITE_URL"));
        assert!(prepare(&c, &Due { webhook: "gone".into(), ..d }, &env, 1).is_err());
    }

    /// The delivery log is shown to builders, so it names a wrong setting and never says what is in it.
    #[test]
    fn a_wrong_setting_is_named_without_its_value() {
        let d = Due { webhook: "site".into(), id: "d1".into(), attempts: 0, body: "{}".into() };
        for value in ["postgres://app:hunter2@db/app", "sk-hunter2", "https://app:hunter2@example.com/x"] {
            let why = prepare(&json!({"webhooks": {"site": {"url_env": "SITE_URL"}}}), &d, &|_| Some(value.into()), 1).unwrap_err();
            assert!(why.contains("SITE_URL") && !why.contains("hunter2"), "{why}");
        }
        for name in ["BASEWRIGHT_SECRETS_KEY", "KEELSON_SETUP_CODE", "BASEWRIGHT_DATABASE_URL", "BASEWRIGHT_LINK_KEY"] {
            for field in ["url_env", "secret_env"] {
                let mut c = json!({"webhooks": {"site": {"url": "https://example.com/x"}}});
                if field == "url_env" { c = json!({"webhooks": {"site": {}}}); }
                c["webhooks"]["site"][field] = json!(name);
                assert!(check(&c).join("\n").contains("reserved"), "{c}");
                assert!(prepare(&c, &d, &|_| Some("https://example.com".into()), 1).unwrap_err().contains("reserved"), "{c}");
            }
        }
    }

    #[test]
    fn contract_check() {
        let ok = json!({"webhooks": {"site": {"url": "https://example.com/x", "secret_env": "SITE_SECRET"}, "b": {"url_env": "B_URL"}}});
        assert!(check(&ok).is_empty(), "{:?}", check(&ok));
        for (bad, want) in [
            (json!({"webhooks": {"s": {"url": "http://example.com/x"}}}), "https://"),
            (json!({"webhooks": {"s": {"url": "https://a.com", "url_env": "A"}}}), "not both"),
            (json!({"webhooks": {"s": {}}}), "give url"),
            (json!({"webhooks": {"s": {"url_env": "lower"}}}), "server setting"),
            (json!({"webhooks": {"s": {"url": "https://a.com", "secret": "x"}}}), "not part of a webhook"),
            (json!({"webhooks": {"s": {"url": "https://a.com", "secret_env": "x y"}}}), "signing secret"),
            (json!({"webhooks": []}), "a map"),
        ] {
            let errs = check(&bad).join("\n");
            assert!(errs.contains(want), "{bad}: {errs}");
        }
    }
}
