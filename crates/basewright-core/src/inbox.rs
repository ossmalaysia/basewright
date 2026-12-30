//! The approval inbox: `GET /api/v1/inbox` (MCP `my_pending_approvals`)
//! lists every record, of every entity, on which the caller may make an
//! approval decision right now.
//!
//! ```yaml
//! lifecycle:
//!   transitions:
//!     - { name: submit, from: [Draft], to: Pending }
//!     - name: approve
//!       from: [Pending]
//!       to: Approved
//!       roles: [manager]
//!       approval: true                       # a decision someone is waiting for
//!     - name: send_back
//!       from: [Pending, Approved]
//!       to: Draft
//!       roles: [manager]
//!       inputs: [reject_reason]
//!       guard: "trim(reject_reason) != ''"
//!       approval: { title: Send back, from: [Pending] }
//! ```
//!
//! - `approval: true` marks a move as an approval decision. The map form
//!   takes `title` (what the decision button says; default: the move's
//!   title) and `from` (the states in which the move is a decision someone is
//!   waiting for; default: all of the move's `from`). A state is *waiting for
//!   approval* when an approval move leaves it (within its `from`): above,
//!   `Pending` is, `Approved` is not although `send_back` also leaves it.
//! - A record is listed when the caller may read it and make at least one of
//!   those moves on it right now, with every check the save itself makes:
//!   update access, the move's `roles`, its guard, the record's invariants,
//!   locks and fields the caller may not write. Treat inputs
//!   and unreadable values as unknown. Omit a move if visible facts rule it
//!   out. Set `guard_hidden` if unreadable details leave a rule open.
//!   `needs_input` means a rule reads the decision's inputs, so the result
//!   is known only once they are filled in.
//! - Each item: `{ entity, id, version, label, state, waiting_since,
//!   summary, decisions: [{ move, title, to, inputs: [{ field, title, type,
//!   values }], needs_input, guard_hidden }] }`. `summary` holds the entity's `list`
//!   columns the caller may read (not the stage, nor what the label shows); `waiting_since` is the record's last
//!   change (`updated_at`), which is when it arrived when the waiting state
//!   is one of `lock_states` (nothing but a move changes it there).
//!   `_labels` names the records and the records their links point at.
//! - Newest waiting first, at most `limit` (default 50, at most 200);
//!   `count` is how many were found and `truncated` is true when there may
//!   be more. Pass `next_cursor` as `cursor` with the same entity filters,
//!   even after an empty page. `count` is local to the bounded scan.
//!   `can_approve` is false when no entity has a decision the
//!   caller's roles allow (a front-end hides its inbox then).
//! - The cost is bounded: only entities with approval moves the caller's
//!   roles allow are read, each with one query on the (indexed) lifecycle
//!   field. The merged scan checks at most `SCAN` candidates and yields
//!   a continuation when the time budget runs out.
//! - A decision is made with the ordinary record update (`PATCH
//!   /api/v1/records/{Entity}/{id}` with the lifecycle field set to `to` and
//!   the inputs; MCP `update_record`), so every rule applies there again.
use crate::auth::Actor;
use crate::{access, approvals, display, labels, parts, pct, record, ApiErr, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum candidates checked per request, plus one lookahead row.
pub const SCAN: usize = 200;
/// Yield between decision checks after this many milliseconds.
pub const BUDGET_MS: u64 = 600;

fn strs(v: Option<&Value>) -> Vec<&str> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

fn transitions(edef: &Value) -> &[Value] {
    edef.pointer("/lifecycle/transitions").and_then(|t| t.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

/// Is move `t` an approval decision, and in which states?
pub fn approval_from(t: &Value) -> Option<Vec<String>> {
    let own = || strs(t.get("from")).into_iter().map(String::from).collect::<Vec<_>>();
    match t.get("approval") {
        Some(Value::Bool(true)) => Some(own()),
        Some(Value::Object(m)) => Some(match m.get("from") {
            Some(f) => strs(Some(f)).into_iter().map(String::from).collect(),
            None => own(),
        }),
        _ => None,
    }
}

/// The states of `edef` that are waiting for approval.
pub fn waiting_states(edef: &Value) -> BTreeSet<String> {
    transitions(edef).iter().filter_map(approval_from).flatten().collect()
}

fn move_title(t: &Value) -> String {
    let from = |v: Option<&Value>| v.and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(String::from);
    from(t.pointer("/approval/title"))
        .or_else(|| from(t.get("title")))
        .or_else(|| from(t.get("name")).map(|n| display::humanise(&n)))
        .unwrap_or_else(|| format!("Move to {}", t.get("to").and_then(|x| x.as_str()).unwrap_or("?")))
}

/// Contract checks for `approval` on a move.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for (i, t) in transitions(edef).iter().enumerate() {
            let Some(a) = t.get("approval") else { continue };
            let at = format!("{}.lifecycle.{}.approval", ename, t.get("name").and_then(|n| n.as_str()).map(String::from).unwrap_or_else(|| i.to_string()));
            match a {
                Value::Bool(_) => {}
                Value::Object(m) => {
                    for k in m.keys().filter(|k| !matches!(k.as_str(), "title" | "from")) {
                        errs.push(format!("{}: unknown option `{}` (use title, from)", at, k));
                    }
                    if m.get("title").map(|v| !v.is_string()).unwrap_or(false) {
                        errs.push(format!("{}.title: must be text", at));
                    }
                    if let Some(f) = m.get("from") {
                        let own = strs(t.get("from"));
                        match f.as_array() {
                            Some(list) if !list.is_empty() && list.iter().all(|s| s.is_string()) => {
                                for s in strs(Some(f)).into_iter().filter(|s| !own.contains(s)) {
                                    errs.push(format!("{}.from: `{}` is not one of the states this move leaves ({})", at, s, own.join(", ")));
                                }
                            }
                            _ => errs.push(format!("{}.from: must be a list of states the move leaves, e.g. [{}]", at, own.first().copied().unwrap_or("Pending"))),
                        }
                    }
                }
                _ => errs.push(format!("{}: must be true, or {{ title, from }}", at)),
            }
            if t.get("approval").is_some() && t.get("to").and_then(|x| x.as_str()).is_none() {
                errs.push(format!("{}: an approval move needs `to`", at));
            }
        }
        // a terminal state never waits: nothing can leave it
        let terminal = strs(edef.pointer("/lifecycle/terminal"));
        for s in waiting_states(edef).iter().filter(|s| terminal.contains(&s.as_str())) {
            errs.push(format!("{}.lifecycle: `{}` is terminal, so no approval can be waiting in it", ename, s));
        }
    }
    errs
}

/// Could this caller ever make one of `edef`'s approval decisions (roles and
/// access, before any record is read)?
fn may_decide(contract: &Value, edef: &Value, actor: &Actor) -> bool {
    access::may_ever(contract, edef, actor, "read")
        && access::may_ever(contract, edef, actor, "update")
        && transitions(edef).iter().any(|t| approval_from(t).is_some() && approvals::may_move_for(contract, edef, actor, t))
}

/// Access plans, rule lookups and rollups are shared for one read only.
struct Scan<'a> {
    links: access::Links<'a>,
    loader: &'a crate::lookups::Loader<'a>,
    actor: &'a Actor,
}

struct Columns {
    hide: BTreeSet<String>,
    no_write: BTreeSet<String>,
    summary: Vec<String>,
}

fn input_fields<'a>(edef: &'a Value, t: &'a Value, inputs: &[&'a str]) -> BTreeSet<&'a str> {
    let mut fields: BTreeSet<_> = inputs.iter().copied().collect();
    if fields.is_empty() { return fields; }
    let computed: Vec<_> = edef["computed"].as_object().into_iter().flatten().filter_map(|(name, def)| {
        let expr = basewright_expr::parse(def["expr"].as_str()?).ok()?;
        Some((name.as_str(), basewright_expr::paths(&expr)))
    }).collect();
    loop {
        let before = fields.len();
        for (name, value) in t["set"].as_object().into_iter().flatten() {
            if let Some(source) = value.as_str().and_then(|s| s.split('.').next()) {
                if fields.contains(source) {
                    fields.insert(name.as_str());
                }
            }
        }
        for &(name, ref paths) in &computed {
            if paths.iter().any(|p| fields.contains(p[0].as_str())) {
                fields.insert(name);
            }
        }
        if fields.len() == before { break; }
    }
    fields
}

enum Guard {
    Known(bool),
    Error,
    Open { hidden: bool },
}

/// Only && and || can settle a guard with unknown paths. A settled branch
/// contributes no hidden dependency, even when another branch needs input.
fn partial_guard(expr: &basewright_expr::Expr, unseen: &[Vec<String>], inputs: &BTreeSet<&str>, bindings: &Value, null_passes: bool) -> Guard {
    let paths = basewright_expr::paths(expr);
    if paths.iter().all(|path| !inputs.contains(path[0].as_str()) && !unseen.contains(path)) {
        return match basewright_expr::eval(expr, bindings) {
            Ok(Value::Bool(v)) => Guard::Known(v),
            // In && and ||, null behaves like false for a guard and true for
            // an invariant when all we need to know is whether the result passes.
            Ok(Value::Null) => Guard::Known(null_passes),
            _ => Guard::Error,
        };
    }
    if let basewright_expr::Kind::Bin(op, left, right) = &expr.kind {
        if op == "&&" || op == "||" {
            let decisive = op == "||";
            let mut open = None;
            for side in [left, right] {
                match partial_guard(side, unseen, inputs, bindings, null_passes) {
                    Guard::Error if open.is_some() && !decisive => return Guard::Known(false),
                    Guard::Error => return open.map_or(Guard::Error, |hidden| Guard::Open { hidden }),
                    Guard::Known(value) if value == decisive => return Guard::Known(value),
                    Guard::Open { hidden } => open = Some(open.unwrap_or(false) || hidden),
                    _ => {}
                }
            }
            return open.map_or(Guard::Known(!decisive), |hidden| Guard::Open { hidden });
        }
    }
    Guard::Open { hidden: paths.iter().any(|p| unseen.contains(p)) }
}

/// The decisions `actor` may make on `cur` (a stored record of `ent`) right now.
fn decisions(scan: &Scan, ent: &str, edef: &Value, cur: &Value, cols: &Columns, mail: bool) -> Vec<Value> {
    let (db, contract, actor) = (scan.loader.db, scan.loader.contract, scan.actor);
    let grants = access::field_rules(contract, edef, actor, "read").filter(|_| actor.external.is_none());
    let allowed = grants.as_ref().and_then(|g| g.allowed(&scan.links, edef, actor, cur));
    let Some(field) = edef.pointer("/lifecycle/field").and_then(|f| f.as_str()) else { return vec![] };
    let state = cur.get(field).and_then(|s| s.as_str()).unwrap_or("");
    if cols.no_write.contains(field)
        || allowed.as_ref().is_some_and(|fields| !fields.contains(field))
        || !access::can_with(&scan.links, edef, actor, "update", cur) {
        return vec![];
    }
    // a part of a locked header cannot move (as a save would be refused)
    if parts::check_locks(db, contract, actor, ent, &parts::parents(db, contract, edef, cur)).is_err() {
        return vec![];
    }
    let fields = edef.get("fields").and_then(|f| f.as_object());
    let base: Map<String, Value> = cur.as_object().into_iter().flatten().filter(|(k, _)| fields.map(|f| f.contains_key(*k)).unwrap_or(false)).map(|(k, v)| (k.clone(), v.clone())).collect();
    let old = Value::Object(base.clone());
    let mut out = vec![];
    'moves: for t in transitions(edef) {
        let send = mail && crate::connectors::sending::is_on(edef, Some(t));
        let send_back = mail && t["to"] == edef["lifecycle"]["initial"];
        let from = match approval_from(t) {
            Some(from) if !mail || send || send_back => from,
            None if send || send_back => strs(t.get("from")).into_iter().map(String::from).collect(),
            _ => continue,
        };
        let Some(to) = t.get("to").and_then(|x| x.as_str()) else { continue };
        if !from.iter().any(|s| s == state) || !strs(t.get("from")).contains(&state) || !approvals::may_move_for(contract, edef, actor, t) {
            continue;
        }
        let inputs = strs(t.get("inputs"));
        // an input the caller may not write or see would refuse the save
        if inputs.iter().any(|k| cols.no_write.contains(*k) || cols.hide.contains(*k)
            || allowed.as_ref().is_some_and(|fields| !fields.contains(*k))) {
            continue;
        }
        let Ok(guard) = t["guard"].as_str().map(basewright_expr::parse).transpose() else { continue };
        let expr = guard.as_ref();
        let paths = expr.map(basewright_expr::paths).unwrap_or_default();
        let affected = input_fields(edef, t, &inputs);
        let reads_input = |path: &Vec<String>| affected.contains(path[0].as_str());
        let mut needs_input = paths.iter().any(reads_input);
        let mut rules = vec![];
        if !inputs.is_empty() {
            for (i, rule) in edef["invariants"].as_array().into_iter().flatten().enumerate() {
                let Some(expr) = rule["expr"].as_str().and_then(|src| basewright_expr::parse(src).ok()) else { continue };
                if basewright_expr::paths(&expr).iter().any(reads_input) {
                    rules.push((i, expr));
                }
            }
        }
        let unseen_now = |path: &Vec<String>| actor.external.is_none() && !access::record_path_seen(&scan.links, edef, actor, cur, path);
        // A move can redirect a visible path to a record the caller cannot read.
        let computed = |key: &str| edef["computed"].get(key).is_some();
        let deferred = needs_input || paths.iter().any(unseen_now) || paths.iter().any(|p| p[0] == field || t["set"].get(&p[0]).is_some()
            || (t.get("set").is_some() && computed(&p[0])));
        let mut input = Map::new();
        input.insert(field.to_string(), json!(to));
        let Ok(validated) = crate::validate(edef, &input, Some(base.clone())) else { continue };
        let proposed = if deferred || !rules.is_empty() {
            // Check every other rule before inspecting the result of set:.
            let mut e2 = edef.clone();
            for (i, _) in rules.iter().rev() {
                e2["invariants"].as_array_mut().unwrap().remove(*i);
            }
            if deferred {
                if let Some(ts) = e2.pointer_mut("/lifecycle/transitions").and_then(|x| x.as_array_mut()) {
                    for x in ts.iter_mut().filter(|x| x.get("to") == t.get("to") && x.get("from") == t.get("from")) {
                        if let Some(o) = x.as_object_mut() {
                            o.remove("guard");
                        }
                    }
                }
            }
            dry_run(scan, ent, &e2, cur, &old, validated)
        } else {
            dry_run(scan, ent, edef, cur, &old, validated)
        };
        let Some(mut proposed) = proposed else { continue };
        let mut guard_hidden = false;
        if deferred || !rules.is_empty() {
            crate::work_out(scan.loader, ent, edef, cur["id"].as_str(), &mut proposed);
            let mut bindings = basewright_engine::bindings(edef, &proposed);
            let unseen_paths = |paths: Vec<Vec<String>>| paths.into_iter().filter(|path| {
                let key = path[0].as_str();
                unseen_now(path) || ((computed(key) || cur[key] != proposed[key])
                    && actor.external.is_none() && !access::record_path_seen(&scan.links, edef, actor, &proposed, path))
            }).collect::<Vec<_>>();
            for (_, rule) in &rules {
                let unseen = unseen_paths(basewright_expr::paths(rule));
                match partial_guard(rule, &unseen, &affected, &bindings, true) {
                    Guard::Error | Guard::Known(false) => continue 'moves,
                    Guard::Known(true) => {}
                    Guard::Open { hidden } => {
                        needs_input = true;
                        guard_hidden |= hidden;
                    }
                }
            }
            if let Some(expr) = expr.filter(|_| deferred) {
                let unseen = unseen_paths(paths);
                bindings["user"] = access::user_binding(contract, actor);
                match partial_guard(expr, &unseen, &affected, &bindings, false) {
                    Guard::Error | Guard::Known(false) => continue,
                    Guard::Known(true) => {}
                    Guard::Open { hidden } => guard_hidden |= hidden,
                }
            }
        }
        let ins: Vec<Value> = inputs
            .iter()
            .filter_map(|k| {
                let d = edef.pointer(&format!("/fields/{}", k))?;
                Some(json!({"field": k, "title": crate::label(k, d), "type": d.get("type"), "values": d.get("values")}))
            })
            .collect();
        out.push(json!({"move": t.get("name"), "title": move_title(t), "field": field, "to": to, "inputs": ins, "needs_input": needs_input, "guard_hidden": guard_hidden}));
    }
    out
}

/// Return the proposed record if the save passes the remaining checks. Nothing is written.
fn dry_run(scan: &Scan, ent: &str, edef: &Value, cur: &Value, old: &Value, validated: Map<String, Value>) -> Option<Value> {
    let id = cur.get("id").and_then(|i| i.as_str());
    if crate::check_lock_moves(ent, edef, old, &validated).is_err() {
        return None;
    }
    match crate::rules_with_loader(scan.loader, ent, id, edef, Some(old), validated, scan.actor) {
        Ok(data) => {
            // If a decision asks for inputs affecting a reservation, the
            // actual dates and group are known only at the final write.
            if edef.get("no_overlap").is_some() {
                let proposed = Value::Object(data.clone());
                let inputs = strs(basewright_engine::find_move(edef, Some(old), &proposed).and_then(|t| t.get("inputs")));
                let deferred = edef["no_overlap"].as_array().into_iter().flatten().any(|rule| {
                    let group = strs(rule.get("group_by"));
                    inputs.iter().any(|k| group.contains(k) || rule["start"] == *k || rule["end"] == *k || rule["slot"]["field"] == *k)
                });
                if !deferred && crate::overlaps::preview(scan.loader.db, ent, edef, &data, id).is_err() {
                    return None;
                }
            }
            let proposed = Value::Object(data);
            access::can_with(&scan.links, &scan.loader.contract["entities"][ent], scan.actor, "update", &proposed).then_some(proposed)
        }
        Err(_) => None,
    }
}

/// A keyset boundary always refers to an item the caller has received.
/// If a whole window fails the access/decision checks, continue by the number
/// examined per source instead of including a hidden id or timestamp.
#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Cursor(Option<(String, String, String)>, BTreeMap<String, i64>);

fn candidates(
    scan: &Scan, ent: &str, edef: &Value, field: &str, waiting: BTreeSet<String>, cursor: &Cursor,
) -> Result<Vec<Value>, ApiErr> {
    use crate::db::ToParam;
    let db = scan.loader.db;
    // Only the predicates the ordinary list can push down safely. A final
    // access check still runs on each record, including untranslatable rules.
    let (predicate, mut binds) = match access::read_sql(db, scan.loader.contract, edef, scan.actor) {
        access::AccessSql::Pred(sql, params) => (sql, params),
        _ => ("1 = 1".into(), vec![]),
    };
    let mut bind = |v: &str| {
        binds.push(v.to_param());
        format!("?{}", binds.len())
    };
    let (at, id) = if db.is_postgres() { ("updated_at COLLATE \"C\"", "id COLLATE \"C\"") } else { ("updated_at", "id") };
    let mut condition = format!("({predicate})");
    let conditional = access::conditional_fields(scan.loader.contract, edef, scan.actor);
    if scan.actor.external.is_some() || !conditional.contains(field) {
        let marks = waiting.iter().map(|v| bind(v)).collect::<Vec<_>>().join(",");
        condition.push_str(&format!(" AND {} IN ({marks})", db.data_field(field)));
    }
    if let Some((since, name, last)) = &cursor.0 {
        let mark = bind(since);
        // Merge order is (updated_at, entity name, id), all descending.
        match ent.cmp(name.as_str()) {
            std::cmp::Ordering::Less => condition.push_str(&format!(" AND {at} <= {mark}")),
            std::cmp::Ordering::Greater => condition.push_str(&format!(" AND {at} < {mark}")),
            std::cmp::Ordering::Equal => condition.push_str(&format!(" AND ({at} < {mark} OR ({at} = {mark} AND {id} < {}))", bind(last))),
        }
    }
    let offset = cursor.1.get(ent).copied().unwrap_or_default();
    let sql = format!(
        "SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {condition} ORDER BY {at} DESC, {id} DESC LIMIT {} OFFSET {offset}",
        SCAN + 1
    );
    let mut st = db.prepare(&sql).map_err(crate::dberr)?;
    let rows = st.query_map(binds, |r| Ok(record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))).map_err(crate::dberr)?;
    rows.collect::<Result<_, _>>().map_err(crate::dberr)
}

fn key<'a>(ent: &'a str, row: &'a Value) -> (&'a str, &'a str, &'a str) {
    (row["updated_at"].as_str().unwrap_or(""), ent, row["id"].as_str().unwrap_or(""))
}

/// `GET /api/v1/inbox?limit=&entity=&cursor=` (entity repeatable: only those).
pub fn run(db: &Connection, contract: &Value, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    let mut limit = 50usize;
    let mut only = BTreeSet::new();
    let mut cursor = Cursor::default();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = pct(v);
        match pct(k).as_str() {
            "limit" => limit = v.parse::<usize>().map_err(|_| (400, "bad_request", "limit must be a number".to_string(), Some("limit".to_string())))?.clamp(1, SCAN),
            "entity" => { only.insert(v); }
            "cursor" => {
                let bad = || (400, "bad_request", "pass next_cursor as it came".into(), Some("cursor".into()));
                cursor = serde_json::from_str(&v).map_err(|_| bad())?;
                if cursor.1.values().any(|n| !(0..=i64::MAX - SCAN as i64).contains(n)) {
                    return Err(bad());
                }
            }
            other => return Err((400, "unknown_filter", format!("the inbox takes limit, entity and cursor, not `{}`", other), Some(other.to_string()))),
        }
    }
    let empty = Map::new();
    let ents = contract.get("entities").and_then(|e| e.as_object()).unwrap_or(&empty);
    for e in &only {
        if !ents.contains_key(e) {
            return Err((404, "unknown_entity", format!("unknown entity `{}`", e), Some("entity".to_string())));
        }
    }
    let started = crate::unix_millis();
    let loader = crate::lookups::Loader::new(db, contract);
    let scan = Scan { links: access::Links::with_loader(&loader), loader: &loader, actor };
    let mut can_approve = false;
    let mut merged: Vec<(&str, Value)> = vec![];
    for (ent, edef) in ents {
        if (!only.is_empty() && !only.contains(ent)) || !may_decide(contract, edef, actor) {
            continue;
        }
        let Some(field) = edef.pointer("/lifecycle/field").and_then(Value::as_str) else { continue };
        if actor.external.is_none() && access::field_rules(contract, edef, actor, "read").is_some()
            && access::hidden(contract, edef, actor).contains(field) {
            continue;
        }
        let waiting: BTreeSet<_> = transitions(edef).iter()
            .filter(|t| approvals::may_move_for(contract, edef, actor, t))
            .filter_map(approval_from).flatten().collect();
        if waiting.is_empty() { continue; }
        can_approve = true;
        let rows = candidates(&scan, ent, edef, field, waiting, &cursor)?;
        if rows.is_empty() { continue; }
        merged.extend(rows.into_iter().map(|r| (ent.as_str(), r)));
        merged.sort_unstable_by(|(a, x), (b, y)| key(b, y).cmp(&key(a, x)));
        merged.truncate(SCAN + 1);
    }
    let mut truncated = merged.len() > SCAN;
    merged.truncate(SCAN);
    // Materialize linked values and field permissions once per entity, not
    // once per possible decision. Load the full guard paths before any dry
    // run that omits the guard because its inputs are still being collected.
    let mut grouped: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (ent, r) in &merged {
        grouped.entry(ent).or_default().push(r.clone());
    }
    let mut columns = BTreeMap::new();
    for (ent, rows) in grouped {
        let edef = &ents[ent];
        // Keep rollup and label queries away from rows this user cannot read.
        let rows = access::readable(&scan.links, edef, actor, rows);
        scan.links.prefetch(edef, actor, "update", &rows);
        scan.loader.prefetch_links(ent, edef, &rows);
        let ids: Vec<String> = rows.iter().filter_map(|r| r["id"].as_str().map(String::from)).collect();
        scan.loader.prefetch_rollups(ent, edef, &ids, None, 0);
        let hide = access::possible_hidden(contract, edef, actor);
        let no_write = access::unwritable(contract, edef, actor);
        let in_label = labels::item_template(contract, edef, actor).as_deref().map(labels::fields_of).unwrap_or_default();
        let mut summary: Vec<String> = match edef.get("list").and_then(|l| l.as_array()) {
            Some(l) => l.iter().filter_map(|c| c.as_str()).map(String::from).collect(),
            None => edef.get("fields").and_then(|f| f.as_object()).map(|f| f.keys().take(6).cloned().collect()).unwrap_or_default(),
        };
        summary.retain(|c| !hide.contains(c) && c.as_str() != edef["lifecycle"]["field"] && !in_label.contains(c));
        columns.insert(ent, Columns { hide, no_write, summary });
    }
    let mut count = 0;
    let mut items = vec![];
    let mut returned: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (i, (ent, cur)) in merged.into_iter().enumerate() {
        // Always make progress even when a single expensive check takes the budget.
        if i > 0 && crate::unix_millis().saturating_sub(started) > BUDGET_MS {
            truncated = true;
            break;
        }
        let edef = &ents[ent];
        let cols = &columns[ent];
        let ds = if access::can_with(&scan.links, edef, actor, "read", &cur) {
            decisions(&scan, ent, edef, &cur, cols, false)
        } else { vec![] };
        if ds.is_empty() {
            if items.is_empty() { *cursor.1.entry(ent.into()).or_default() += 1; }
            continue;
        }
        count += 1;
        if count > limit {
            truncated = true;
            continue;
        }
        let (at, _, id) = key(ent, &cur);
        cursor = Cursor(Some((at.into(), ent.into(), id.into())), BTreeMap::new());
        let allowed = access::field_rules(contract, edef, actor, "read").filter(|_| actor.external.is_none())
            .and_then(|g| g.allowed(&scan.links, edef, actor, &cur));
        let hide = access::record_hidden(&scan.links, edef, actor, &cur);
        let mut r = crate::fresh_with(scan.loader, ent, edef, cur);
        if let Some(fields) = &allowed { access::retain_fields(&mut r, fields); }
        access::strip(&mut r, &hide);
        let summary: Map<String, Value> = cols.summary.iter().filter_map(|c| r.get(c).map(|v| (c.clone(), v.clone()))).collect();
        let field = edef["lifecycle"]["field"].as_str().unwrap_or("");
        let mut item = json!({
            "entity": ent, "id": r["id"], "version": r["version"],
            "state": r.get(field), "waiting_since": r["updated_at"],
            "summary": summary, "decisions": ds,
        });
        if crate::connectors::sending::connector_of(edef).is_some() {
            item["subject"] = json!(crate::connectors::sending::preview::subject(db, contract, actor, edef, &r));
        }
        returned.entry(ent).or_default().push(r);
        items.push(item);
    }
    // Only fetch labels for items actually returned. for_items batches each
    // entity's ref reads and checks access to the linked records.
    let mut names: Map<String, Value> = Map::new();
    for (ent, rows) in returned {
        if let Value::Object(m) = labels::for_items(db, contract, actor, ent, &ents[ent], &rows, None) {
            for (e, ids) in m {
                let slot = names.entry(e).or_insert_with(|| json!({}));
                for (id, l) in ids.as_object().into_iter().flatten() {
                    slot[id] = l.clone();
                }
            }
        }
    }
    for item in &mut items {
        let name = item["entity"].as_str().and_then(|e| names.get(e)).and_then(|m| item["id"].as_str().and_then(|id| m.get(id)));
        item["label"] = name.cloned().unwrap_or(Value::Null);
    }
    let mut result = json!({"items": items, "count": count, "truncated": truncated, "can_approve": can_approve, "_labels": names});
    if truncated {
        result["next_cursor"] = json!(json!(cursor).to_string());
    }
    Ok(result)
}


/// `GET /api/v1/records/{Entity}/{id}/moves`: `{ entity, id, state, ruled_out }`.
/// `ruled_out` holds the states whose move the caller's role allows from here,
/// but whose guard already refuses it. A guard still open on the move's inputs,
/// on what the move itself changes or on details the caller can't see is not
/// ruled out. The save checks everything again.
pub fn ruled_out(db: &Connection, contract: &Value, actor: &Actor, ent: &str, id: &str) -> Result<Value, ApiErr> {
    crate::set_clock(contract);
    let edef = contract["entities"].get(ent).ok_or_else(|| (404, "unknown_entity", format!("unknown entity `{ent}`"), None))?;
    let cur = crate::get_one(db, ent, id)?;
    let loader = crate::lookups::Loader::new(db, contract);
    let links = access::Links::with_loader(&loader);
    if !access::can_with(&links, edef, actor, "read", &cur) {
        return Err((404, "not_found", format!("{ent} `{id}` not found"), None));
    }
    let field = edef["lifecycle"]["field"].as_str().unwrap_or("");
    let path = [field.to_string()];
    let state = cur[field].as_str().filter(|_| access::record_path_seen(&links, edef, actor, &cur, &path));
    let mut out: Vec<&str> = vec![];
    if let Some(state) = state {
        let mut worked = cur.clone();
        crate::work_out(&loader, ent, edef, Some(id), &mut worked);
        let mut bindings = basewright_engine::bindings(edef, &worked);
        bindings["user"] = access::user_binding(contract, actor);
        let mut seen = BTreeSet::new();
        for t in transitions(edef).iter().filter(|t| strs(t.get("from")).contains(&state)) {
            let Some(to) = t["to"].as_str() else { continue };
            // a save uses the first move that leads there
            if !seen.insert(to) || !approvals::may_move_for(contract, edef, actor, t) { continue; }
            let Some(Ok(guard)) = t["guard"].as_str().map(basewright_expr::parse) else { continue };
            let mut changes = strs(t.get("inputs"));
            changes.push(field);
            changes.extend(t["set"].as_object().into_iter().flatten().map(|(k, _)| k.as_str()));
            let unseen: Vec<_> = basewright_expr::paths(&guard).into_iter()
                .filter(|p| !access::record_path_seen(&links, edef, actor, &cur, p)).collect();
            if matches!(partial_guard(&guard, &unseen, &input_fields(edef, t, &changes), &bindings, false), Guard::Known(false) | Guard::Error) {
                out.push(to);
            }
        }
    }
    Ok(json!({"entity": ent, "id": id, "state": state, "ruled_out": out}))
}

pub(crate) fn mail_waiting(edef: &Value, state: &str) -> bool {
    crate::connectors::sending::connector_of(edef).is_some()
        && !edef["send"]["results"].as_object().is_some_and(|r| r.values().any(|v| v == state))
        && transitions(edef).iter().any(|t| crate::connectors::sending::is_on(edef, Some(t)) && strs(t.get("from")).contains(&state))
}

/// A known outgoing record, checked with the same access and dry-run checks
/// as the inbox. Some sending contracts name the send move without an approval label.
pub(crate) fn mail_decision(app: &crate::App, actor: &Actor, ent: &str, id: &str) -> Result<Option<Value>, ApiErr> {
    let (db, contract) = (&app.db, &app.contract);
    let edef = &contract["entities"][ent];
    if crate::connectors::sending::connector_of(edef).is_none() { return Ok(None); }
    let cur = match crate::get_one(db, ent, id) {
        Ok(cur) => cur,
        Err(e) if e.0 == 404 => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(field) = edef["lifecycle"]["field"].as_str() else { return Ok(None) };
    let Some(state) = cur[field].as_str() else { return Ok(None) };
    // Failed and uncertain sends are handled on their record pages.
    if !mail_waiting(edef, state) { return Ok(None); }
    let loader = crate::lookups::Loader::new(db, contract);
    let scan = Scan { links: access::Links::with_loader(&loader), loader: &loader, actor };
    let hide = access::hidden(contract, edef, actor);
    if hide.contains(field) || !access::can_with(&scan.links, edef, actor, "read", &cur) { return Ok(None); }
    let cols = Columns { hide, no_write: access::unwritable(contract, edef, actor), summary: vec![] };
    loader.prefetch_links(ent, edef, std::slice::from_ref(&cur));
    let mut moves = decisions(&scan, ent, edef, &cur, &cols, true);
    for decision in &mut moves {
        decision["kind"] = json!(if decision["move"] == edef["send"]["on"] { "send" } else { "send_back" });
    }
    if moves.is_empty() { return Ok(None); }
    let subject_and_to = crate::connectors::sending::preview::summary(app, actor, ent, edef, id, cur.clone());
    Ok(Some(json!({"entity": ent, "id": id, "version": cur["version"], "state": state,
        "subject": subject_and_to.0, "to": subject_and_to.1, "decisions": moves})))
}
