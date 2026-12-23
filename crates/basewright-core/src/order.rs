//! A hand-set order for records, such as the pages of a wiki under each
//! parent page: the `order:` option of an entity.
//!
//! ```yaml
//! WikiPage:
//!   sort: position                              # lists follow it
//!   order: { field: position, within: parent }  # `within` is optional
//!   fields:
//!     position: { type: number }
//!     parent: { type: ref, entity: WikiPage }
//! ```
//!
//! - A new record with no position goes last among its siblings (the records
//!   with the same `within` value, or every record without `within`): the
//!   largest position there plus 10.
//! - `POST /api/v1/records/{Entity}/{id}/move` with `{"to": "up" | "down" |
//!   "first" | "last"}`, `{"before": id}` or `{"after": id}` moves it among
//!   its siblings. It writes the new position as an ordinary update (the
//!   writer needs write access to the field, rules and history apply), taking
//!   the gap between the two neighbours; when there is none, the siblings are
//!   numbered again 10, 20, 30, ... and only those whose number changes are
//!   written, in one transaction where the database has them.
//! - Moving to another parent is an ordinary update of the `within` field.
use crate::auth::Actor;
use crate::db::Db as Connection;
use crate::ApiErr;
use serde_json::{json, Map, Value};

pub const STEP: i64 = 10;
/// Siblings one move may renumber: beyond this, split them under parents.
pub const MAX_SIBLINGS: usize = 1000;

/// (field, within) of an entity's `order:`.
pub fn spec(edef: &Value) -> Option<(&str, Option<&str>)> {
    let o = edef.get("order")?;
    Some((o.get("field")?.as_str()?, o.get("within").and_then(|w| w.as_str())))
}

pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (name, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        let Some(o) = edef.get("order") else { continue };
        let ftype = |f: &str| edef.pointer(&format!("/fields/{}/type", f)).and_then(|t| t.as_str()).map(String::from);
        let Some(field) = o.get("field").and_then(|f| f.as_str()) else {
            errs.push(format!("{}.order: write `order: {{ field: position }}` naming a number field, with `within: <ref field>` to order records under each parent", name));
            continue;
        };
        if let Some(extra) = o.as_object().and_then(|m| m.keys().find(|k| !matches!(k.as_str(), "field" | "within"))) {
            errs.push(format!("{}.order: unknown option `{}` (use field and within)", name, extra));
        }
        if ftype(field).as_deref() != Some("number") {
            errs.push(format!("{}.order.field: `{}` must be a number field of {}", name, field, name));
        } else if edef.pointer(&format!("/fields/{}/computed", field)).is_some() {
            errs.push(format!("{}.order.field: `{}` is computed; the order needs a stored number", name, field));
        }
        if let Some(w) = o.get("within") {
            match w.as_str() {
                Some(w) if ftype(w).as_deref() == Some("ref") => {}
                _ => errs.push(format!("{}.order.within: name a ref field of {} (such as parent); siblings are the records with the same value", name, name)),
            }
        }
    }
    errs
}

fn scope_value(rec: &Map<String, Value>, within: Option<&str>) -> Option<String> {
    within.and_then(|w| rec.get(w)).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from)
}

/// The siblings in order: (id, position), unnumbered ones last by creation.
fn siblings(db: &Connection, ent: &str, field: &str, within: Option<&str>, scope: Option<&str>) -> Result<Vec<(String, Option<i64>)>, ApiErr> {
    let fail = |_| (500, "database_error", "could not read the records' order".to_string(), None);
    let (cond, params) = match (within, scope) {
        (Some(w), Some(s)) => (format!("{} = ?1", db.data_field(w)), vec![crate::db::Param::Text(s.to_string())]),
        (Some(w), None) => (format!("({0} IS NULL OR {0} = '')", db.data_field(w)), vec![]),
        (None, _) => ("1 = 1".to_string(), vec![]),
    };
    let sql = format!("SELECT id, data, created_at FROM \"{}\" WHERE {} LIMIT {}", ent, cond, MAX_SIBLINGS + 1);
    let mut st = db.prepare(&sql).map_err(fail)?;
    let rows: Vec<(String, String, String)> = st.query_map(crate::db::Params(params), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).map_err(fail)?.flatten().collect();
    if rows.len() > MAX_SIBLINGS {
        return Err((409, "too_many_siblings", format!("more than {} records share this order; group them under parents (`within`)", MAX_SIBLINGS), None));
    }
    let mut out: Vec<(String, Option<f64>, String)> = rows.into_iter().map(|(id, data, created)| {
        let pos = serde_json::from_str::<Value>(&data).ok().and_then(|d| d.get(field).and_then(|v| v.as_f64()));
        (id, pos, created)
    }).collect();
    out.sort_by(|a, b| match (a.1, b.1) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.2.cmp(&b.2)).then_with(|| a.0.cmp(&b.0)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)),
    });
    Ok(out.into_iter().map(|(id, p, _)| (id, p.filter(|p| p.fract() == 0.0).map(|p| p as i64))).collect())
}

/// On create: a record with no position goes last among its siblings.
pub fn fill(db: &Connection, ent: &str, edef: &Value, input: &mut Map<String, Value>) -> Result<(), ApiErr> {
    let Some((field, within)) = spec(edef) else { return Ok(()) };
    if input.get(field).is_some_and(|v| !v.is_null()) {
        return Ok(());
    }
    let scope = scope_value(input, within);
    let last = siblings(db, ent, field, within, scope.as_deref())?.iter().filter_map(|(_, p)| *p).max().unwrap_or(0);
    input.insert(field.to_string(), json!(last + STEP));
    Ok(())
}

/// `POST /api/v1/records/{ent}/{id}/move`.
pub fn move_record(db: &Connection, contract: &Value, actor: &Actor, ent: &str, id: &str, body: &str) -> Result<(u16, Value), ApiErr> {
    let edef = contract.pointer(&format!("/entities/{}", ent)).ok_or_else(|| (404, "unknown_entity", format!("unknown entity `{}`", ent), None))?;
    let (field, within) = spec(edef).ok_or_else(|| (400, "no_order", format!("{} has no hand-set order (`order:` in the contract)", ent), None))?;
    let b = crate::parse_body(body)?;
    let bad = |m: &str| (400, "bad_request", m.to_string(), None);
    // read through the API, so a record the person may not read is not found
    let (_, rec) = crate::handle(db, contract, actor, "GET", &format!("/api/v1/records/{}/{}", ent, crate::path_encode(id)), "")?;
    let links = crate::access::Links::new(db, contract);
    let restricted = crate::access::field_rules(contract, edef, actor, "read").is_some();
    let visible_order = |row: &Value| [Some(field), within].into_iter().flatten().all(|key|
        crate::access::field_visible(&links, edef, actor, row, key));
    let denied = || crate::denied("read the order of these records");
    if restricted && !links.get(ent, id).ok().flatten().is_some_and(|row| visible_order(&row)) {
        return Err(denied());
    }
    let scope = rec.as_object().and_then(|r| scope_value(r, within));
    let mut ids: Vec<(String, Option<i64>)> = siblings(db, ent, field, within, scope.as_deref())?;
    if restricted {
        links.load(ent, &ids.iter().map(|(id, _)| id.clone()).collect());
        if ids.iter().any(|(id, _)| !links.get(ent, id).ok().flatten().is_some_and(|row|
            crate::access::can_with(&links, edef, actor, "read", &row) && visible_order(&row))) {
            return Err(denied());
        }
    }
    let from = ids.iter().position(|(i, _)| i == id).ok_or_else(|| (404, "not_found", format!("{} `{}` not found", ent, id), None))?;
    let target = |other: &str, ids: &[(String, Option<i64>)]| ids.iter().position(|(i, _)| i == other).ok_or_else(|| (422, "not_a_sibling", format!("`{}` is not under the same {} as `{}`", other, within.unwrap_or("order"), id), None));
    // where it goes, counted in the list without it
    let to = match (b.get("to").and_then(|v| v.as_str()), b.get("before").and_then(|v| v.as_str()), b.get("after").and_then(|v| v.as_str())) {
        (Some("up"), None, None) => from.saturating_sub(1),
        (Some("down"), None, None) => (from + 1).min(ids.len() - 1),
        (Some("first"), None, None) => 0,
        (Some("last"), None, None) => ids.len() - 1,
        (None, Some(o), None) if o != id => { let t = target(o, &ids)?; if t > from { t - 1 } else { t } }
        (None, None, Some(o)) if o != id => { let t = target(o, &ids)?; if t > from { t } else { t + 1 } }
        _ => return Err(bad("give one of {\"to\": \"up\" | \"down\" | \"first\" | \"last\"}, {\"before\": id} or {\"after\": id} (another record)")),
    };
    let moving = ids.remove(from);
    ids.insert(to, moving);
    let pos = |i: usize| ids.get(i).and_then(|(_, p)| *p);
    let next = (to + 1 < ids.len()).then(|| pos(to + 1));
    let gap = match (to.checked_sub(1).map(pos), next) {
        _ if ids.iter().enumerate().any(|(i, (_, p))| i != to && p.is_none()) => None,
        (None, None) => Some(STEP),
        (None, Some(Some(n))) => Some(n - STEP),
        (Some(Some(p)), None) => Some(p + STEP),
        (Some(Some(p)), Some(Some(n))) if n - p >= 2 => Some(p + (n - p) / 2),
        _ => None,
    };
    let writes: Vec<(String, i64)> = match gap {
        Some(p) if pos(to) == Some(p) => vec![],
        Some(p) => vec![(id.to_string(), p)],
        None => ids.iter().enumerate().filter_map(|(i, (rid, p))| {
            let want = (i as i64 + 1) * STEP;
            (*p != Some(want)).then(|| (rid.clone(), want))
        }).collect(),
    };
    let write = |rid: &str, p: i64| crate::handle(db, contract, actor, "PATCH", &format!("/api/v1/records/{}/{}", ent, crate::path_encode(rid)), &json!({field: p}).to_string()).map(|_| ());
    if db.transactional() && writes.len() > 1 {
        db.transaction(|| -> Result<(), ApiErr> {
            for (rid, p) in &writes {
                write(rid, *p)?;
            }
            Ok(())
        }).map_err(|_| (500, "database_error", "could not save the new order".to_string(), None))??;
    } else {
        for (rid, p) in &writes {
            write(rid, *p)?;
        }
    }
    let (_, rec) = crate::handle(db, contract, actor, "GET", &format!("/api/v1/records/{}/{}", ent, crate::path_encode(id)), "")?;
    Ok((200, json!({"record": rec, "position": to, "siblings": ids.len(), "renumbered": gap.is_none() && writes.len() > 1})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_is_checked() {
        let c = |o: Value| json!({"entities": {"Page": {"order": o, "fields": {"position": {"type": "number"}, "parent": {"type": "ref", "entity": "Page"}, "title": {"type": "text"}}}}});
        assert!(check(&c(json!({"field": "position", "within": "parent"}))).is_empty());
        assert!(check(&c(json!({"field": "position"}))).is_empty());
        for bad in [json!("position"), json!({"field": "title"}), json!({"field": "nope"}), json!({"field": "position", "within": "title"}), json!({"field": "position", "by": "x"})] {
            assert!(!check(&c(bad.clone())).is_empty(), "{}", bad);
        }
    }
}
