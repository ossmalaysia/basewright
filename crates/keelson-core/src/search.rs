//! Search across the app: `GET /api/v1/search?q=text` (MCP `search_records`)
//! finds records of every entity the person may read by their name (`label`)
//! and their `searchable` fields, for a go-to box or an AI agent that has a
//! name and not an entity.
//!
//! ```yaml
//! entities:
//!   Customer:
//!     fields:
//!       name: { type: text, required: true, searchable: true }
//!   ExchangeRate:
//!     search: false          # never in the search (default: in it when shown in the menu)
//!   QuotationLine:
//!     menu: false
//!     search: true           # in it although not in the menu
//! ```
//!
//! - Searched: an entity with `search: true`, or, without `search`, one shown
//!   in the menu; in either case only if it has a label or a `searchable`
//!   field. Its fields searched are those of its label and its `searchable`
//!   fields (excluding `ref`, `file` and `bool`). Search excludes hidden fields
//!   and, for external actors, fields with rule-dependent visibility.
//! - A match is a value containing the text, ignoring case. Records the
//!   person may not read are left out. Entities come in menu order; within
//!   one, records whose name starts with the text first, then the most
//!   recently changed.
//! - The cost is bounded: each entity is one indexed-or-not `LIKE` query that
//!   reads at most `SCAN` rows, at most `per_entity` (default 5, at most 20)
//!   come back from each, `limit` (default 20, at most 50) in all, and once
//!   `BUDGET_MS` have passed no further entity is read. Any of these cutting
//!   the answer short sets `truncated: true`. For an external actor, searching
//!   an entity without a SQL read predicate also sets `truncated: true`.
//! - Each item is `{ entity, id, label, match: { field, value } }`: `label` is
//!   the record's name (`null` when it has none, or the person may not read
//!   a field it is made from) and `match` the field that matched and its value.
use crate::auth::Actor;
use crate::{access, db, display, labels, pct, record, ApiErr, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Rows one entity's query reads at most (records the person may not read
/// are dropped after it, so it reads more than it returns).
pub const SCAN: usize = 100;
/// After this long no further entity is searched.
pub const BUDGET_MS: u64 = 400;

fn ftype<'a>(edef: &'a Value, f: &str) -> Option<&'a str> {
    edef.get("fields")?.get(f)?.get("type")?.as_str()
}

/// Is this entity in the search at all (before anyone's access)?
pub fn searched(edef: &Value) -> bool {
    match edef.get("search").and_then(|s| s.as_bool()) {
        Some(on) => on,
        None => display::menu_path(edef).is_some(),
    }
}

/// The fields searched for this person: the label's and the `searchable`
/// ones, minus what they may not read. Label fields first.
pub fn fields_for(contract: &Value, edef: &Value, actor: &Actor) -> Vec<String> {
    let hide = access::hidden(contract, edef, actor);
    let mut out: Vec<String> = vec![];
    let mut add = |f: &str| {
        let ok = matches!(ftype(edef, f), Some(t) if !matches!(t, "ref" | "file" | "bool"));
        if ok && !hide.contains(f) && !out.iter().any(|x| x == f) {
            out.push(f.to_string());
        }
    };
    if let Some(t) = labels::template(edef) {
        for f in labels::fields_of(&t) {
            add(&f);
        }
    }
    for (f, d) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if d.get("searchable").and_then(|s| s.as_bool()) == Some(true) {
            add(f);
        }
    }
    if actor.external.is_some() {
        let allowed = access::read_rule_fields(contract, edef, actor);
        // Matches count toward the scan cap before per-record field projection.
        let conditional = access::conditional_fields(contract, edef, actor);
        out.retain(|f| allowed.contains(f.as_str()) && !conditional.contains(f));
    }
    out
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `GET /api/v1/search?q=&limit=&per_entity=&entity=` (entity repeatable: only those).
pub fn run(db: &Connection, contract: &Value, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    crate::audit_external(db, actor, "", None, "search")?;
    let mut q = String::new();
    let mut limit = 20usize;
    let mut per = 5usize;
    let mut only: BTreeSet<String> = BTreeSet::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = pct(v);
        let num = |name: &str| v.parse::<usize>().map_err(|_| (400, "bad_request", format!("{} must be a number", name), Some(name.to_string())));
        match pct(k).as_str() {
            "q" => q = v.trim().to_string(),
            "limit" => limit = num("limit")?.clamp(1, 50),
            "per_entity" => per = num("per_entity")?.clamp(1, 20),
            "entity" => {
                only.insert(v);
            }
            other => return Err((400, "unknown_filter", format!("search takes q, limit, per_entity and entity, not `{}`", other), Some(other.to_string()))),
        }
    }
    let needle = q.to_lowercase();
    if needle.is_empty() {
        return Ok(json!({"items": [], "truncated": false}));
    }
    let Some(ents) = contract.get("entities").and_then(|e| e.as_object()) else { return Ok(json!({"items": [], "truncated": false})) };
    for e in &only {
        if !ents.contains_key(e) {
            return Err((404, "unknown_entity", format!("unknown entity `{}`", e), Some("entity".to_string())));
        }
    }
    // menu order first, then any searched entity that is not in the menu
    let all: Vec<String> = ents.keys().cloned().collect();
    let mut order = display::menu_sequence(contract, &all);
    for n in &all {
        if !order.contains(n) {
            order.push(n.clone());
        }
    }
    let like = format!("%{}%", needle.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let started = crate::unix_millis();
    let mut items: Vec<Value> = vec![];
    let mut truncated = false;
    for ent in order {
        let edef = &ents[&ent];
        if !(only.is_empty() && searched(edef) || only.contains(&ent)) || !access::may_ever(contract, edef, actor, "read") {
            continue;
        }
        let fields = fields_for(contract, edef, actor);
        if fields.is_empty() {
            continue;
        }
        if items.len() >= limit || crate::unix_millis().saturating_sub(started) > BUDGET_MS {
            truncated = true;
            break;
        }
        let (access_predicate, mut binds) = match actor.external.as_ref().map(|_| access::read_sql(db, contract, edef, actor)) {
            Some(access::AccessSql::Pred(sql, params)) => (format!(" AND ({sql})"), params),
            Some(_) => {
                // A capped scan without a SQL read predicate can include unreadable rows.
                truncated = true;
                (String::new(), vec![])
            }
            None => (String::new(), vec![]),
        };
        let mark = binds.len() + 1;
        binds.push(db::ToParam::to_param(&like));
        let ors: Vec<String> = fields.iter().map(|f| format!("LOWER(CAST({} AS TEXT)) LIKE ?{mark} ESCAPE '\\'", db.data_field(f))).collect();
        let predicate = format!("({}){access_predicate}", ors.join(" OR "));
        let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {predicate} ORDER BY updated_at DESC LIMIT {SCAN}");
        let Ok(mut st) = db.prepare(&sql) else { continue };
        let rows: Vec<Value> = match st.query_map(binds, |r| Ok(record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))) {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => continue,
        };
        if !truncated && rows.len() >= SCAN {
            truncated = true;
        }
        let label = labels::item_template(contract, edef, actor);
        let mut found: Vec<(bool, Value)> = vec![];
        let links = access::Links::new(db, contract);
        for mut r in access::readable(&links, edef, actor, rows) {
            if actor.external.is_some() {
                let fields = access::record_fields(&links, edef, actor, "read", &r);
                access::retain_fields(&mut r, &fields);
            }
            let Some((field, value)) = fields.iter().find_map(|f| r.get(f).and_then(text_of).filter(|s| s.to_lowercase().contains(&needle)).map(|s| (f.clone(), s))) else { continue };
            let name = label.as_deref().and_then(|t| labels::item_name(db, contract, edef, actor, t, &r));
            let starts = name.as_deref().unwrap_or(&value).to_lowercase().starts_with(&needle);
            let value: String = if value.chars().count() > 120 { value.chars().take(120).collect::<String>() + "…" } else { value };
            found.push((starts, json!({"entity": ent, "id": r["id"], "label": name, "match": {"field": field, "value": value}})));
        }
        // names that start with the text first; the query's order (most recently changed) otherwise
        found.sort_by_key(|(starts, _)| !*starts);
        if found.len() > per {
            truncated = true;
        }
        for (_, it) in found.into_iter().take(per) {
            if items.len() >= limit {
                truncated = true;
                break;
            }
            items.push(it);
        }
    }
    Ok(json!({"items": items, "truncated": truncated}))
}
