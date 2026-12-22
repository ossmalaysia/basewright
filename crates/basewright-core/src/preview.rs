//! Draft preview links: a person who can read a draft opens it on the real
//! website, with the site's design, before it is approved.
//!
//! ```yaml
//! entities:
//!   Article:
//!     preview:
//!       site: https://www.example.com
//!       path: "/blog/{slug}"        # the page that shows the record
//! ```
//!
//! - `POST /api/v1/records/<entity>/<id>/preview` (anyone who can read the
//!   record) makes a link that works for an hour:
//!   `<site>/api/preview?token=<token>&path=<path>`. Only a hash of the token
//!   is stored.
//! - The website's preview route checks the token with
//!   `GET /api/v1/preview` (its own key plus `X-Basewright-Preview: <token>`),
//!   turns on its draft mode, and sends the same header with its reads.
//! - A read with the website's key and a good token shows the link's record,
//!   and the records that are part of it (a page's sections), as the person
//!   who made the link sees them, so the draft shows. Every other record comes
//!   with the key's own access: the token is no wider than the one draft. Only
//!   reads (GET) of records and files, and only of entities the key itself
//!   may read: the token never opens enquiries or anything else the site
//!   cannot see, nor history, related records or other drafts.
use crate::auth::Actor;
use crate::{params, ApiErr, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _preview_links (hash TEXT PRIMARY KEY, entity TEXT NOT NULL, record_id TEXT NOT NULL, created_by TEXT NOT NULL, expires_at BIGINT NOT NULL);
";
/// The header the website sends its token in.
pub const HEADER: &str = "X-Basewright-Preview";
/// How long a link works.
pub const TTL_MS: u64 = 3_600_000;

const KEYS: [&str; 2] = ["site", "path"];

fn site_ok(s: &str) -> bool {
    let Ok(u) = url::Url::parse(s) else { return false };
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    (u.scheme() == "https" || (u.scheme() == "http" && local)) && u.host_str().is_some() && u.query().is_none() && u.username().is_empty()
}

/// `preview:` on each entity.
pub fn check(c: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (name, edef) in c.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let Some(p) = edef.get("preview") else { continue };
        let at = format!("{}.preview", name);
        let Some(o) = p.as_object() else {
            errs.push(format!("{}: a map with site and path", at));
            continue;
        };
        for k in o.keys() {
            if !KEYS.contains(&k.as_str()) {
                errs.push(format!("{}: `{}` is not part of a preview (use site and path)", at, k));
            }
        }
        if !o.get("site").and_then(|s| s.as_str()).map(site_ok).unwrap_or(false) {
            errs.push(format!("{}.site: the website's address, e.g. https://www.example.com (http only for localhost)", at));
        }
        match o.get("path").and_then(|p| p.as_str()) {
            Some(path) if path.starts_with('/') => {
                for part in path.split('{').skip(1) {
                    let Some((field, _)) = part.split_once('}') else {
                        errs.push(format!("{}.path: close each {{field}}", at));
                        break;
                    };
                    if edef.pointer(&format!("/fields/{}", field)).is_none() && field != "id" {
                        errs.push(format!("{}.path: `{}` is not a field of {}", at, field, name));
                    }
                }
            }
            _ => errs.push(format!("{}.path: the page that shows the record, starting with /, e.g. /blog/{{slug}}", at)),
        }
    }
    errs
}

fn hash(token: &str) -> String {
    crate::auth::hex(&Sha256::digest(format!("basewright-preview:{}", token).as_bytes()))
}

/// The record's page on the website, with each {field} filled in.
fn fill(path: &str, rec: &Value) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(j) = after.find('}') else { break };
        let v = match rec.get(&after[..j]) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(x) => x.to_string(),
        };
        // a slug may hold / between levels (services/writing); anything else is encoded
        out.push_str(&v.split('/').map(|seg| url::form_urlencoded::byte_serialize(seg.as_bytes()).collect::<String>()).collect::<Vec<_>>().join("/"));
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

/// Makes a preview link for a record the actor can read.
pub fn create(db: &Connection, contract: &Value, actor: &Actor, ent: &str, id: &str) -> Result<Value, ApiErr> {
    let def = contract.pointer(&format!("/entities/{}/preview", ent)).ok_or((404, "not_found", format!("{} has no preview on a website", ent), None))?;
    // the link reads as a person, with their access as it is when it is used
    if actor.key || crate::users::actor_for(db, &actor.name).is_none() {
        return Err((403, "forbidden", "sign in as a person to make a preview link; an API key cannot".into(), None));
    }
    // read through the kernel: what this person may not read, they may not preview
    let (_, rec) = crate::handle(db, contract, actor, "GET", &format!("/api/v1/records/{}/{}", ent, id), "")?;
    let site = def.get("site").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let mut buf = [0u8; 24];
    getrandom::getrandom(&mut buf).map_err(|e| (500, "server_error", format!("no secure random source: {e}"), None))?;
    let token = crate::auth::hex(&buf);
    let now = crate::unix_millis();
    let _ = db.execute("DELETE FROM _preview_links WHERE expires_at < ?1", params![now as i64]);
    db.execute(
        "INSERT INTO _preview_links (hash, entity, record_id, created_by, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![hash(&token), ent, id, actor.name, (now + TTL_MS) as i64],
    )
    .map_err(crate::dberr)?;
    let path = fill(def.get("path").and_then(|p| p.as_str()).unwrap_or("/"), &rec);
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("token", &token).append_pair("path", &path);
    let url = format!("{}/api/preview?{}", site.trim_end_matches('/'), q.finish());
    Ok(json!({"url": url, "path": path, "expires_at": crate::iso(now + TTL_MS)}))
}

/// A live link: (entity, record id, who made it, expires at ms).
pub fn find(db: &Connection, token: &str) -> Option<(String, String, String, u64)> {
    if token.len() < 16 || token.len() > 128 {
        return None;
    }
    let now = crate::unix_millis() as i64;
    db.query_row(
        "SELECT entity, record_id, created_by, expires_at FROM _preview_links WHERE hash = ?1 AND expires_at > ?2",
        params![hash(token), now],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)? as u64)),
    )
    .ok()
}

/// What a website key that sent a good token may read as the person who made
/// the link: the one record the link was made for, and the records that are
/// part of it (a page's sections), nothing else. Everything else the key reads
/// with its own access, as if no token had been sent.
pub struct Grant {
    /// The person who made the link, for this read only.
    pub creator: Actor,
    entity: String,
    record_id: String,
}

/// The fields of `edef` that make its records part of a record of `parent`.
fn part_of_fields<'a>(edef: &'a Value, parent: &str) -> Vec<&'a str> {
    edef.get("fields").and_then(Value::as_object).into_iter().flatten()
        .filter(|(_, f)| f.get("type").and_then(Value::as_str) == Some("ref") && f.get("entity").and_then(Value::as_str) == Some(parent) && f.get("part_of").and_then(Value::as_bool) == Some(true))
        .map(|(k, _)| k.as_str())
        .collect()
}

/// A grant for a GET of records or files with a website key and a live token.
/// `None` keeps the key as it is. Only entities the key may read at all, and
/// only the link's entity or entities that are part of it: the token never
/// opens enquiries or anything else the site cannot see, nor sub-resources
/// such as history or related records.
pub fn reader(db: &Connection, contract: &Value, key: &Actor, method: &str, path: &str, token: &str) -> Option<Grant> {
    if method != "GET" || !key.key {
        return None;
    }
    let (entity, record_id, by, _) = find(db, token)?;
    let reachable = |ent: &str| {
        contract.pointer(&format!("/entities/{}", ent)).is_some_and(|edef| {
            crate::access::may_ever(contract, edef, key, "read") && (ent == entity || !part_of_fields(edef, &entity).is_empty())
        })
    };
    let segs: Vec<String> = path.trim_matches('/').split('/').map(crate::path_decode).collect();
    let ok = match segs.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
        ["api", "v1", "records", ent] | ["api", "v1", "records", ent, _] => reachable(ent),
        ["api", "v1", "files", id] => crate::files::row(db, id).and_then(|f| f.entity).is_some_and(|e| reachable(&e)),
        _ => false,
    };
    if !ok {
        return None;
    }
    let creator = crate::users::actor_for(db, &by).map(|a| Actor { via: crate::auth::Via::Api, client: Some("preview".into()), ..a })?;
    Some(Grant { creator, entity, record_id })
}

impl Grant {
    /// Whether `rec` of `ent` is the link's record or part of it.
    pub fn covers(&self, contract: &Value, ent: &str, rec: &Value) -> bool {
        let id = rec.get("id").and_then(Value::as_str);
        if ent == self.entity && id == Some(self.record_id.as_str()) {
            return true;
        }
        let Some(edef) = contract.pointer(&format!("/entities/{}", ent)) else { return false };
        part_of_fields(edef, &self.entity).iter().any(|f| rec.get(*f).and_then(Value::as_str) == Some(self.record_id.as_str()))
    }

    /// Whether a file belongs to the link's record or a record part of it.
    pub fn covers_file(&self, db: &Connection, contract: &Value, id: &str) -> bool {
        let Some(f) = crate::files::row(db, id) else { return false };
        let (Some(ent), Some(rid)) = (f.entity, f.record_id) else { return false };
        if ent == self.entity {
            return rid == self.record_id;
        }
        match crate::handle(db, contract, &self.creator, "GET", &format!("/api/v1/records/{}/{}", ent, rid), "") {
            Ok((200, rec)) => self.covers(contract, &ent, &rec),
            _ => false,
        }
    }

    /// The answer to a records GET: the key's own answer, with the link's
    /// record (and records part of it) as the person who made the link sees
    /// them. `path` is the request path, `as_key` the key's own answer and
    /// `as_creator` the same read as the person who made the link.
    pub fn merge(&self, contract: &Value, path: &str, as_key: Result<(u16, Value), ApiErr>, as_creator: Result<(u16, Value), ApiErr>) -> Result<(u16, Value), ApiErr> {
        let segs: Vec<String> = path.trim_matches('/').split('/').map(crate::path_decode).collect();
        let Some(ent) = segs.get(3).cloned() else { return as_key };
        let Ok((200, theirs)) = as_creator else { return as_key };
        if segs.len() == 5 {
            // one record: theirs only when the link covers it
            return if self.covers(contract, &ent, &theirs) { Ok((200, theirs)) } else { as_key };
        }
        let covered: Vec<Value> = theirs.get("items").and_then(Value::as_array).into_iter().flatten().filter(|r| self.covers(contract, &ent, r)).cloned().collect();
        let (code, mut mine) = match as_key {
            Ok(ok) => ok,
            // the key could not list at all: answer with the covered records only
            Err(_) if !covered.is_empty() => (200, json!({"items": []})),
            Err(e) => return Err(e),
        };
        if covered.is_empty() {
            return Ok((code, mine));
        }
        let Some(items) = mine.get_mut("items").and_then(Value::as_array_mut) else { return Ok((code, mine)) };
        let before = items.len();
        for rec in covered.into_iter().rev() {
            match items.iter().position(|r| r.get("id") == rec.get("id")) {
                Some(i) => items[i] = rec,
                None => items.insert(0, rec),
            }
        }
        // keep the page size the site asked for
        if before > 0 && items.len() > before {
            items.truncate(before);
        }
        Ok((code, mine))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_preview_and_fills_the_path() {
        let with = |p: Value| json!({"entities": {"Article": {"fields": {"slug": {"type": "text"}}, "preview": p}}});
        assert!(check(&with(json!({"site": "https://www.example.com", "path": "/blog/{slug}"}))).is_empty());
        assert!(check(&with(json!({"site": "http://localhost:3000", "path": "/p/{id}"}))).is_empty());
        for (p, want) in [
            (json!({"path": "/x"}), "website's address"),
            (json!({"site": "ftp://x", "path": "/x"}), "website's address"),
            (json!({"site": "http://a.com", "path": "/x"}), "website's address"),
            (json!({"site": "https://a.com", "path": "blog"}), "starting with /"),
            (json!({"site": "https://a.com", "path": "/blog/{nope}"}), "not a field"),
            (json!({"site": "https://a.com", "path": "/x", "ttl": 5}), "not part of a preview"),
        ] {
            let e = check(&with(p)).join("\n");
            assert!(e.contains(want), "{want}: {e}");
        }
        assert_eq!(fill("/blog/{slug}", &json!({"slug": "a b"})), "/blog/a+b");
        assert_eq!(fill("/{slug}", &json!({"slug": "services/technical-writing"})), "/services/technical-writing");
    }
}
