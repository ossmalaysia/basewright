//! Public forms: a website's contact or sign-up form posts straight to the
//! app, with no key and no sign-in, and each entry becomes a record.
//!
//! ```yaml
//! forms:
//!   contact:
//!     entity: Enquiry
//!     run_as: site_forms            # the role the entry is created as
//!     fields: [name, email, topic, message]
//!     origins: [https://www.example.com]   # browsers on these sites may post (CORS)
//!     limit: 5                      # entries per address per hour (default 5)
//!     honeypot: website             # a hidden input people leave empty
//!     turnstile_secret_env: TURNSTILE_SECRET   # also needs a Cloudflare Turnstile token
//! ```
//!
//! - Off unless a contract names a form. `POST /forms/<name>` takes JSON or an
//!   HTML form (`application/x-www-form-urlencoded`) and answers
//!   `201 {"ok": true}`; it never returns the record or anything else stored.
//! - Only the listed fields are taken. The record is created through the
//!   kernel as `run_as`, so required fields, enums, refs, invariants, `unique`
//!   and the role's `create` access (with its `where`) all apply. A refusal
//!   says what is wrong with the entry (`This event is full`); a refusal by
//!   access is `404 form_closed`, naming nothing.
//! - Each address may send `limit` entries an hour, and a form takes at most
//!   20 times that from everyone in an hour: then `429 too_many`. Addresses
//!   are kept only as a hash, for a day.
//! - A filled `honeypot` field is answered as if it was taken, and stored
//!   nowhere.
//! - With `turnstile_secret_env`, the host checks the entry's
//!   `cf-turnstile-response` token with Cloudflare before the core sees it and
//!   marks a good one with `VERIFIED_HEADER` (which it first removes from what
//!   the client sent); without that mark the entry is refused.
//! - A browser on another site may post only from a listed origin; it gets
//!   the CORS headers for it (`OPTIONS` answers the preflight). A request
//!   with no `Origin` (a server) is not limited by `origins`.
use crate::auth::{Actor, Scope, Via};
use crate::{params, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _form_hits (form TEXT NOT NULL, addr TEXT NOT NULL, at BIGINT NOT NULL);
CREATE INDEX IF NOT EXISTS kq_form_hits ON _form_hits (form, at);
";

/// Where forms are posted: `/forms/<name>`.
pub const PREFIX: &str = "/forms/";
/// Set by the host on a request whose Turnstile token it checked and found
/// good (the value is the form's name). The host removes any copy the client
/// sent before it looks.
pub const VERIFIED_HEADER: &str = "X-Basewright-Turnstile";
/// The token field a Turnstile widget adds to the form.
pub const TOKEN_FIELD: &str = "cf-turnstile-response";

const KEYS: [&str; 8] = ["entity", "run_as", "fields", "origins", "limit", "honeypot", "turnstile_secret_env", "title"];
const DEFAULT_LIMIT: u64 = 5;
const HOUR_MS: u64 = 3_600_000;
const KEEP_MS: u64 = 24 * HOUR_MS;

fn env_name_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') && !s.starts_with(|c: char| c.is_ascii_digit())
}

fn origin_ok(s: &str) -> bool {
    let Ok(u) = url::Url::parse(s) else { return false };
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    (u.scheme() == "https" || (u.scheme() == "http" && local)) && u.host_str().is_some() && u.path() == "/" && !s.ends_with('/') && u.query().is_none() && u.username().is_empty()
}

/// The contract's `forms:` section.
pub fn check(c: &Value) -> Vec<String> {
    let Some(f) = c.get("forms") else { return vec![] };
    let Some(map) = f.as_object() else { return vec!["forms: a map of form names to { entity, run_as, fields }".into()] };
    let mut errs = vec![];
    for (name, def) in map {
        let at = format!("forms.{}", name);
        if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_') {
            errs.push(format!("{}: a form's name is its address (/forms/{}): use lowercase letters, digits, - and _", at, name));
        }
        let Some(o) = def.as_object() else {
            errs.push(format!("{}: a map with entity, run_as and fields", at));
            continue;
        };
        for k in o.keys() {
            if !KEYS.contains(&k.as_str()) {
                errs.push(format!("{}: `{}` is not part of a form (use entity, run_as, fields, origins, limit, honeypot, turnstile_secret_env, title)", at, k));
            }
        }
        let ename = o.get("entity").and_then(|e| e.as_str()).unwrap_or("");
        let edef = c.pointer(&format!("/entities/{}", ename));
        if edef.is_none() {
            errs.push(format!("{}.entity: `{}` is not an entity", at, ename));
        }
        match o.get("run_as").and_then(|r| r.as_str()) {
            None => errs.push(format!("{}.run_as: name the role entries are created as (one declared under `roles`)", at)),
            Some(r) if c.pointer(&format!("/roles/{}", r)).is_none() => errs.push(format!("{}.run_as: `{}` is not a role declared under `roles`", at, r)),
            _ => {}
        }
        match o.get("fields").and_then(|f| f.as_array()) {
            Some(list) if !list.is_empty() => {
                for f in list {
                    let Some(fname) = f.as_str() else {
                        errs.push(format!("{}.fields: field names", at));
                        continue;
                    };
                    let Some(fdef) = edef.and_then(|e| e.pointer(&format!("/fields/{}", fname))) else {
                        if edef.is_some() {
                            errs.push(format!("{}.fields: `{}` is not a field of {}", at, fname, ename));
                        }
                        continue;
                    };
                    let ty = fdef.get("type").and_then(|t| t.as_str()).unwrap_or("text");
                    if matches!(ty, "file" | "user" | "computed") {
                        errs.push(format!("{}.fields: `{}` is a {} field; a public form takes only values people type or pick", at, fname, ty));
                    }
                    if edef.and_then(|e| e.pointer("/lifecycle/field")).and_then(|x| x.as_str()) == Some(fname) {
                        errs.push(format!("{}.fields: `{}` is the lifecycle field; a form entry always starts in the first state", at, fname));
                    }
                }
            }
            _ => errs.push(format!("{}.fields: list the fields a visitor fills in", at)),
        }
        if let Some(orig) = o.get("origins") {
            match orig.as_array() {
                Some(list) => {
                    for x in list {
                        if !x.as_str().map(origin_ok).unwrap_or(false) {
                            errs.push(format!("{}.origins: `{}` is not a site origin such as https://www.example.com (no path or trailing /)", at, x.as_str().unwrap_or("?")));
                        }
                    }
                }
                None => errs.push(format!("{}.origins: a list of site origins such as [https://www.example.com]", at)),
            }
        }
        if let Some(l) = o.get("limit") {
            if !l.as_u64().map(|n| (1..=100).contains(&n)).unwrap_or(false) {
                errs.push(format!("{}.limit: entries per address per hour, 1 to 100", at));
            }
        }
        if let Some(h) = o.get("honeypot") {
            let hp = h.as_str().unwrap_or("");
            let taken = o.get("fields").and_then(|f| f.as_array()).map(|l| l.iter().any(|x| x.as_str() == Some(hp))).unwrap_or(false);
            if hp.is_empty() || taken || hp == TOKEN_FIELD {
                errs.push(format!("{}.honeypot: the name of a hidden input that is not one of the form's fields", at));
            }
        }
        if let Some(t) = o.get("turnstile_secret_env") {
            if t.as_str().is_some_and(crate::env::private) {
                errs.push(format!("{at}.turnstile_secret_env: this server setting is reserved"));
            }
            if !t.as_str().map(env_name_ok).unwrap_or(false) {
                errs.push(format!("{}.turnstile_secret_env: the name of a server setting that holds the Turnstile secret, e.g. TURNSTILE_SECRET", at));
            }
        }
    }
    errs
}

fn form<'a>(contract: &'a Value, name: &str) -> Option<&'a Value> {
    contract.get("forms").and_then(|f| f.get(name))
}

/// The form a path names, if the contract has it (`/forms/contact` → `contact`).
pub fn name_of<'a>(contract: &Value, path: &'a str) -> Option<&'a str> {
    let name = path.strip_prefix(PREFIX)?;
    form(contract, name).map(|_| name)
}

/// For the host: the setting that holds the Turnstile secret of the form this
/// POST is for, when that form asks for a token.
pub fn turnstile_for<'a>(contract: &'a Value, method: &str, path: &str) -> Option<&'a str> {
    if method != "POST" {
        return None;
    }
    let name = path.strip_prefix(PREFIX)?;
    form(contract, name)?.get("turnstile_secret_env")?.as_str().filter(|n| !crate::env::private(n))
}

/// For the host: the Turnstile token in a form entry (JSON or urlencoded).
pub fn token(body: &[u8], content_type: &str) -> Option<String> {
    entry(body, content_type).ok()?.get(TOKEN_FIELD).and_then(|t| t.as_str()).map(|s| s.to_string()).filter(|s| !s.is_empty())
}

/// The form body for Cloudflare's siteverify call.
pub fn siteverify_body(secret: &str, token: &str, ip: Option<&str>) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    s.append_pair("secret", secret).append_pair("response", token);
    if let Some(ip) = ip {
        s.append_pair("remoteip", ip);
    }
    s.finish()
}
pub const SITEVERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

/// Whether siteverify's answer says the token is good.
pub fn siteverify_ok(answer: &str) -> bool {
    serde_json::from_str::<Value>(answer).ok().and_then(|v| v.get("success").and_then(|s| s.as_bool())).unwrap_or(false)
}

fn entry(body: &[u8], content_type: &str) -> Result<Map<String, Value>, String> {
    let ct = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if ct == "application/x-www-form-urlencoded" {
        let mut m = Map::new();
        for (k, v) in url::form_urlencoded::parse(body) {
            m.insert(k.into_owned(), Value::String(v.into_owned()));
        }
        return Ok(m);
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err("send the entry as a JSON object or an HTML form".into()),
    }
}

/// CORS headers for a browser on `origin`, when the form lists it.
pub fn cors(contract: &Value, name: &str, origin: Option<&str>) -> Vec<(String, String)> {
    let Some(o) = origin else { return vec![] };
    let listed = form(contract, name).and_then(|f| f.get("origins")).and_then(|x| x.as_array()).map(|l| l.iter().any(|x| x.as_str() == Some(o))).unwrap_or(false);
    if !listed {
        return vec![];
    }
    vec![
        ("Access-Control-Allow-Origin".into(), o.to_string()),
        ("Access-Control-Allow-Methods".into(), "POST, OPTIONS".into()),
        ("Access-Control-Allow-Headers".into(), "Content-Type".into()),
        ("Access-Control-Max-Age".into(), "86400".into()),
        ("Vary".into(), "Origin".into()),
    ]
}

/// Whether a browser on `origin` may post to the form (no `Origin`: a server, yes).
pub fn origin_allowed(contract: &Value, name: &str, origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => !cors(contract, name, Some(o)).is_empty(),
    }
}

pub(crate) fn addr_hash(form: &str, ip: &str) -> String {
    crate::auth::hex(&Sha256::digest(format!("basewright-form:{}:{}", form, ip).as_bytes()))[..32].to_string()
}

fn refuse(status: u16, code: &str, message: &str, field: Option<String>) -> (u16, Value) {
    (status, json!({"error": {"code": code, "message": message, "field": field}}))
}

/// Takes one entry for form `name`. `verified`: the host checked its
/// Turnstile token. `ip`: the client address, for the hourly limit.
pub fn submit(db: &Connection, contract: &Value, name: &str, body: &[u8], content_type: &str, ip: Option<&str>, verified: bool) -> (u16, Value) {
    let Some(def) = form(contract, name) else { return refuse(404, "not_found", "no such form", None) };
    let mut data = match entry(body, content_type) {
        Ok(d) => d,
        Err(e) => return refuse(400, "bad_request", &e, None),
    };
    if def["turnstile_secret_env"].as_str().is_some_and(crate::env::private) {
        return refuse(403, "reserved", "this server setting is reserved", None);
    }
    if def.get("turnstile_secret_env").is_some() && !verified {
        return refuse(403, "not_verified", "Please confirm you are not a robot and send the form again.", None);
    }
    // a bot filled the hidden field: say thanks, keep nothing
    if let Some(hp) = def.get("honeypot").and_then(|h| h.as_str()) {
        if data.get(hp).map(|v| !v.is_null() && v.as_str() != Some("")).unwrap_or(false) {
            return (201, json!({"ok": true}));
        }
    }
    let now = crate::unix_millis();
    let limit = def.get("limit").and_then(|l| l.as_u64()).unwrap_or(DEFAULT_LIMIT);
    let addr = addr_hash(name, ip.unwrap_or("unknown"));
    let since = (now.saturating_sub(HOUR_MS)) as i64;
    let mine = db.query_row("SELECT COUNT(*) FROM _form_hits WHERE form = ?1 AND addr = ?2 AND at > ?3", params![name, addr, since], |r| r.get::<_, i64>(0)).unwrap_or(0) as u64;
    let all = db.query_row("SELECT COUNT(*) FROM _form_hits WHERE form = ?1 AND at > ?2", params![name, since], |r| r.get::<_, i64>(0)).unwrap_or(0) as u64;
    if mine >= limit || all >= limit * 20 {
        return refuse(429, "too_many", "Too many entries from here. Please try again in an hour.", None);
    }
    let fields: Vec<&str> = def.get("fields").and_then(|f| f.as_array()).map(|l| l.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    data.retain(|k, _| fields.contains(&k.as_str()));
    // an empty input is a value left out, so a default or `required` applies
    data.retain(|_, v| !(v.is_null() || v.as_str().map(|s| s.trim().is_empty()).unwrap_or(false)));
    let _ = db.execute("DELETE FROM _form_hits WHERE at < ?1", params![(now.saturating_sub(KEEP_MS)) as i64]);
    let _ = db.execute("INSERT INTO _form_hits (form, addr, at) VALUES (?1, ?2, ?3)", params![name, addr, now as i64]);
    let entity = def.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let role = def.get("run_as").and_then(|r| r.as_str()).unwrap_or("").to_string();
    let actor = Actor { mailbox: None, send_from: None, external: None, via: Via::Api, client: Some(format!("form:{}", name)), owner: None, name: format!("form:{}", name), scope: Scope::Use, roles: vec![role], all_data: false, key: true };
    match crate::handle(db, contract, &actor, "POST", &format!("/api/v1/records/{}", entity), &Value::Object(data).to_string()) {
        Ok(_) => (201, json!({"ok": true})),
        Err((403 | 404, ..)) => refuse(404, "form_closed", "This form is not taking entries now.", None),
        Err((status, code, message, field)) => {
            // the entry is not stored, so it does not count against the address
            let _ = db.execute("DELETE FROM _form_hits WHERE form = ?1 AND addr = ?2 AND at = ?3", params![name, addr, now as i64]);
            refuse(status, code, &message, field.filter(|f| fields.contains(&f.as_str())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_a_form() {
        let c = json!({"roles": {"web": {}}, "entities": {"Enquiry": {"fields": {"name": {"type": "text"}, "cv": {"type": "file"}, "status": {"type": "enum", "values": ["New"]}}, "lifecycle": {"field": "status"}}}});
        let with = |f: Value| {
            let mut c = c.clone();
            c["forms"] = f;
            check(&c).join("\n")
        };
        assert_eq!(with(json!({"contact": {"entity": "Enquiry", "run_as": "web", "fields": ["name"], "origins": ["https://www.example.com"], "limit": 3, "honeypot": "website"}})), "");
        for (f, want) in [
            (json!({"Contact": {"entity": "Enquiry", "run_as": "web", "fields": ["name"]}}), "lowercase"),
            (json!({"c": {"entity": "Nope", "run_as": "web", "fields": ["name"]}}), "not an entity"),
            (json!({"c": {"entity": "Enquiry", "run_as": "nobody", "fields": ["name"]}}), "not a role"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": []}}), "list the fields"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["cv"]}}), "file field"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["status"]}}), "lifecycle field"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["name"], "origins": ["https://a.com/"]}}), "site origin"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["name"], "origins": ["http://a.com"]}}), "site origin"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["name"], "limit": 0}}), "1 to 100"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["name"], "honeypot": "name"}}), "hidden input"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["name"], "turnstile_secret_env": "lower"}}), "server setting"),
            (json!({"c": {"entity": "Enquiry", "run_as": "web", "fields": ["name"], "redirect": "/x"}}), "not part of a form"),
        ] {
            let e = with(f);
            assert!(e.contains(want), "{want}: {e}");
        }
    }

    #[test]
    fn cors_only_for_listed_origins() {
        let c = json!({"forms": {"contact": {"origins": ["https://www.example.com"]}}});
        assert!(cors(&c, "contact", Some("https://www.example.com")).iter().any(|(k, v)| k == "Access-Control-Allow-Origin" && v == "https://www.example.com"));
        assert!(cors(&c, "contact", Some("https://evil.example")).is_empty());
        assert!(origin_allowed(&c, "contact", None));
        assert!(!origin_allowed(&c, "contact", Some("https://evil.example")));
    }

    #[test]
    fn reads_the_token_from_json_or_a_form() {
        assert_eq!(token(br#"{"cf-turnstile-response":"abc"}"#, "application/json").as_deref(), Some("abc"));
        assert_eq!(token(b"name=A&cf-turnstile-response=xyz", "application/x-www-form-urlencoded; charset=UTF-8").as_deref(), Some("xyz"));
        assert!(siteverify_ok(r#"{"success":true}"#) && !siteverify_ok(r#"{"success":false}"#) && !siteverify_ok("nope"));
        assert!(siteverify_body("s", "t", Some("1.2.3.4")).contains("remoteip=1.2.3.4"));
    }
}
