//! Record history: what each save changed, field by field, for entities that
//! ask for it. Off unless the contract says so, so other apps store nothing extra.
//!
//! ```yaml
//! entities:
//!   Article:
//!     history: true
//! ```
//!
//! - Every create and update of such a record adds one entry: the version it
//!   made, when, who and through which surface (screen, api, mcp, automation),
//!   and `changes: {field: {from, to}}` for each stored field whose value
//!   changed. A file field shows the file's `{id, name}`; computed values are
//!   not kept (they follow from the stored ones).
//! - `GET /api/v1/records/{Entity}/{id}/history` (MCP `record_history`)
//!   lists the entries newest first, to whoever may read the record, without
//!   the fields that person may not read. `?limit=` (default 20, at most 100)
//!   and `?offset=`; `next_offset` when more follow. `?version=N` gives one
//!   entry. A record of an entity without `history: true` answers
//!   `{ enabled: false, items: [] }`.
//! - To undo, write the `from` values back with an ordinary update (send the
//!   record's current `version` so a newer edit is never overwritten); the
//!   undo is itself an entry. Nothing here bypasses the rules of a save.
//! - Entries are kept while the record exists and removed with it.
use crate::auth::Actor;
use crate::{access, ctx, dberr, get_one, now, params, ApiErr, Connection};
use serde_json::{json, Map, Value};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _history (entity TEXT NOT NULL, record_id TEXT NOT NULL, version BIGINT NOT NULL, at TEXT NOT NULL, actor TEXT, surface TEXT, changes TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS _history_record ON _history (entity, record_id, version);";

const LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

pub fn enabled(edef: &Value) -> bool {
    edef.get("history").and_then(|h| h.as_bool()) == Some(true)
}

pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (name, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        if let Some(h) = edef.get("history") {
            if !h.is_boolean() {
                errs.push(format!("{}.history: write `history: true` to keep what each save changed, or leave it out", name));
            }
        }
    }
    errs
}

/// A stored field's value as the history shows it: a file by its id and name only.
fn shown(v: &Value) -> Value {
    match v {
        Value::Object(o) if o.contains_key("id") && o.contains_key("mime") => json!({"id": o["id"], "name": o.get("name").cloned().unwrap_or(Value::Null)}),
        Value::Array(a) if a.iter().all(|x| x.get("mime").is_some()) && !a.is_empty() => Value::Array(a.iter().map(shown).collect()),
        other => other.clone(),
    }
}

/// The stored fields this save changed: `{field: {from, to}}`.
pub fn diff(edef: &Value, old: Option<&Value>, new: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(fields) = edef.get("fields").and_then(|f| f.as_object()) else { return out };
    for name in fields.keys() {
        let before = old.and_then(|o| o.get(name)).filter(|v| !v.is_null()).map(shown).unwrap_or(Value::Null);
        let after = new.get(name).filter(|v| !v.is_null()).map(shown).unwrap_or(Value::Null);
        if before != after {
            out.insert(name.clone(), json!({"from": before, "to": after}));
        }
    }
    out
}

/// Add the entry for a save, inside the save's own transaction.
pub fn record(db: &Connection, ent: &str, edef: &Value, id: &str, version: i64, old: Option<&Value>, new: &Map<String, Value>) -> Result<(), ApiErr> {
    if !enabled(edef) {
        return Ok(());
    }
    let changes = diff(edef, old, new);
    if changes.is_empty() && old.is_some() {
        return Ok(());
    }
    let (actor, surface) = ctx();
    db.execute(
        "INSERT INTO _history (entity, record_id, version, at, actor, surface, changes) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![ent, id, version, now(), actor, surface, Value::Object(changes).to_string()],
    )
    .map_err(dberr)?;
    Ok(())
}

/// Remove a deleted record's entries.
pub fn forget(db: &Connection, ent: &str, id: &str) {
    let _ = db.execute("DELETE FROM _history WHERE entity = ?1 AND record_id = ?2", params![ent, id]);
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v)
}

/// `GET /api/v1/records/{Entity}/{id}/history`.
pub fn list(db: &Connection, contract: &Value, actor: &Actor, ent: &str, id: &str, query: &str) -> Result<Value, ApiErr> {
    let edef = contract.pointer(&format!("/entities/{}", ent)).ok_or((404, "not_found", format!("unknown entity `{}`", ent), None))?;
    let cur = get_one(db, ent, id)?;
    if !access::can(db, contract, edef, actor, "read", &cur) {
        return Err((404, "not_found", format!("{} `{}` not found", ent, id), None));
    }
    if !enabled(edef) {
        return Ok(json!({"enabled": false, "items": [], "total": 0}));
    }
    for (k, _) in query.split('&').filter_map(|kv| kv.split_once('=')) {
        if !matches!(k, "limit" | "offset" | "version") {
            return Err((400, "unknown_filter", format!("history takes limit, offset and version, not `{}`", k), Some(k.to_string())));
        }
    }
    let num = |k: &str| -> Result<Option<i64>, ApiErr> {
        query_value(query, k).map(|v| v.parse::<i64>().map_err(|_| (400, "bad_query", format!("`{}` must be a whole number", k), Some(k.to_string())))).transpose()
    };
    let limit = num("limit")?.map(|n| n.clamp(1, MAX_LIMIT as i64) as usize).unwrap_or(LIMIT);
    let offset = num("offset")?.unwrap_or(0).max(0) as usize;
    let one = num("version")?;
    let hidden = access::hidden(contract, edef, actor);
    let fields = access::field_rules(contract, edef, actor, "read").filter(|_| actor.external.is_none())
        .and_then(|grants| grants.allowed(&access::Links::new(db, contract), edef, actor, &cur));
    let total: i64 = match one {
        Some(v) => db.query_row("SELECT COUNT(*) FROM _history WHERE entity = ?1 AND record_id = ?2 AND version = ?3", params![ent, id, v], |r| r.get(0)),
        None => db.query_row("SELECT COUNT(*) FROM _history WHERE entity = ?1 AND record_id = ?2", params![ent, id], |r| r.get(0)),
    }
    .map_err(dberr)?;
    let (sql, args) = match one {
        Some(v) => ("SELECT version, at, actor, surface, changes FROM _history WHERE entity = ?1 AND record_id = ?2 AND version = ?3".to_string(), params![ent, id, v]),
        None => (format!("SELECT version, at, actor, surface, changes FROM _history WHERE entity = ?1 AND record_id = ?2 ORDER BY version DESC LIMIT {} OFFSET {}", limit, offset), params![ent, id]),
    };
    let rows: Vec<(i64, String, Option<String>, Option<String>, String)> = db
        .prepare(&sql)
        .map_err(dberr)?
        .query_map(args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .map_err(dberr)?
        .collect::<Result<_, _>>()
        .map_err(dberr)?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|(version, at, who, surface, changes)| {
            let mut ch: Map<String, Value> = serde_json::from_str(&changes).unwrap_or_default();
            ch.retain(|k, _| !hidden.contains(k) && fields.as_ref().is_none_or(|fields| fields.contains(k)));
            json!({"version": version, "at": at, "actor": who, "surface": surface, "changes": ch})
        })
        .collect();
    let mut out = json!({"enabled": true, "items": items, "total": total});
    if one.is_none() && offset + limit < total as usize {
        out["next_offset"] = json!(offset + limit);
    }
    Ok(out)
}
