//! List execution and the permanent in-memory reference implementation.
use crate::*;
use crate::db::Db;
use std::collections::BTreeSet;

/// Keyset paging, for a caller inside the engine (never a query word, so no
/// field name is taken): only records with a value in the sort field, in the
/// sort's order with ties broken by `id` in the same direction, and with
/// `after` only those strictly after that (value, id). The total counts every
/// record with a value, wherever the page starts; `next_after` is the last
/// item's (value, id) when more follow, and `missing` counts the records the
/// list would hold but for an empty sort field. A number field takes a number
/// value, any other field a text value. `uncounted` skips both counts (and
/// their full access re-check for a role with a row rule), for a page after
/// the first: the answer then has neither `total` nor `missing`.
#[derive(Clone, Debug, Default)]
pub struct Seek { pub after: Option<(Value, String)>, pub uncounted: bool }

pub struct ListQuery {
    pub filters: Vec<(String, String)>,
    pub needles: Vec<String>,
    pub sort: Option<(String, bool)>,
    pub limit: Option<usize>,
    pub offset: usize,
    pub fields: Option<BTreeSet<String>>,
    pub labels: bool,
    pub quick_total: bool,
    pub seek: Option<Seek>,
}

fn list_flags(edef: &Value, query: &str) -> (String, bool, bool) {
    let (query, quick) = list_flag(query, "quick_total");
    let (query, labels) = labels_flag(edef, &query);
    (query, labels, quick)
}

pub fn parse(contract: &Value, edef: &Value, actor: &Actor, query: &str) -> Result<ListQuery, ApiErr> {
    let (query, labels, quick_total) = list_flags(edef, query);
    let (query, fields) = fields_param(&query);
    let hide = access::discovery_hidden(contract, edef, actor);
    if let Some(k) = query.split('&').filter_map(|p| p.split('=').next()).map(pct).find(|k| hide.contains(filter_key(k).0)) {
        return Err((400, "unknown_filter", format!("cannot filter on `{}`: it is not a field", k), Some(k)));
    }
    query_page_at(edef, &query, vec![], timezone_offset(contract).unwrap_or(0), None)?;
    let mut out = ListQuery { filters: vec![], needles: vec![], sort: None, limit: None, offset: 0, fields: None, labels, quick_total, seek: None };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (pct(k), pct(v));
        match k.as_str() {
            "q" => { let n = v.trim().to_lowercase(); if !n.is_empty() { out.needles.push(n); } }
            "limit" => out.limit = Some(v.parse().unwrap()),
            "offset" => out.offset = v.parse().unwrap(),
            "sort" => { let f = v.strip_prefix('-').unwrap_or(&v); out.sort = (!hide.contains(f)).then(|| (f.into(), v.starts_with('-'))); }
            _ => { let v = prepare_filter(edef, &k, v, timezone_offset(contract).unwrap_or(0))?; out.filters.push((k, v)); }
        }
    }
    out.fields = check_fields(contract, edef, actor, fields)?;
    Ok(out)
}

/// The request with the entity's own starting order (`sort: -at` in the
/// contract) added when it names none and the person may see that field;
/// without one, the newest record made comes first (`-created_at`).
/// Every path below reads the order from the request, so it is put there.
fn with_starting_order(contract: &Value, actor: &Actor, edef: &Value, query: &str, seek: bool) -> String {
    let hide = access::discovery_hidden(contract, edef, actor);
    // a sort on a field the person may not see is dropped, so it counts as
    // none; keyset paging keeps it, to refuse a walk on a hidden field
    let asked = query.split('&').filter_map(|p| p.split_once('=').or(Some((p, "")))).any(|(k, v)| pct(k) == "sort" && (seek || { let v = pct(v); !hide.contains(v.strip_prefix('-').unwrap_or(&v)) }));
    let v = match edef.get("sort").and_then(|s| s.as_str()) {
        Some(v) if !hide.contains(v.strip_prefix('-').unwrap_or(v)) => v,
        _ if actor.external.is_some() => "id",
        _ => "-created_at",
    };
    if asked { query.to_string() } else if query.is_empty() { format!("sort={}", v) } else { format!("{}&sort={}", query, v) }
}

pub fn list(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr> {
    list_with(db, contract, actor, ent, edef, query, None)
}

/// The sort field and direction a keyset page walks, once the request is
/// known to allow one.
fn seek_parse(edef: &Value, q: &mut ListQuery, seek: Option<&Seek>) -> Result<(), ApiErr> {
    let Some(seek) = seek else { return Ok(()) };
    let bad = |m: &str| (400, "bad_request", m.to_string(), Some("sort".to_string()));
    let Some((f, _)) = &q.sort else { return Err(bad("keyset paging needs a sort on a field the caller may read")) };
    if q.offset != 0 { return Err(bad("keyset paging starts after a record, not at an offset")); }
    if let Some((v, _)) = &seek.after {
        let number = matches!(filter_type(edef, f), "number" | "money");
        if (number && !v.is_number()) || (!number && !v.is_string()) { return Err(bad("the keyset value does not fit the sort field")); }
    }
    q.seek = Some(seek.clone());
    Ok(())
}

/// `list`, with keyset paging when `seek` is given (see `Seek`).
pub fn list_with(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, seek: Option<&Seek>) -> Result<Value, ApiErr> {
    run(db, contract, actor, ent, edef, query, seek, &Map::new())
}

/// `list`, only records that hold exactly these JSON values as the caller
/// sees them: `true` is not `"true"`, as a filter in the query would have it.
/// Only a number may be written in any way (`100`, `100.0`, `"100"`). A name
/// that is not a field is refused, as in the query.
pub fn list_typed(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, typed: &Map<String, Value>) -> Result<Value, ApiErr> {
    for (field, v) in typed {
        prepare_filter(edef, field, v.to_string(), 0)?;
    }
    run(db, contract, actor, ent, edef, query, None, typed)
}

#[allow(clippy::too_many_arguments)]
fn run(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, seek: Option<&Seek>, typed: &Map<String, Value>) -> Result<Value, ApiErr> {
    let query = &with_starting_order(contract, actor, edef, query, seek.is_some());
    #[cfg(feature = "test-hooks")]
    if STRATEGY.with(|s| s.get()) == Strategy::Reference && typed.is_empty() { return reference_with(db, contract, actor, ent, edef, query, seek); }
    let mut q = parse(contract, edef, actor, query)?;
    seek_parse(edef, &mut q, seek)?;
    let mut wheres = vec![];
    let mut binds = vec![];
    let mut exact = q.needles.is_empty() && typed.is_empty();
    let access = access::read_sql(db, contract, edef, actor);
    #[cfg(feature = "test-hooks")]
    let access = if STRATEGY.with(|s| s.get()) == Strategy::CorruptAccess && !matches!(access, access::AccessSql::All) { access::AccessSql::Pred("1 = 1".into(), vec![]) } else { access };
    let verify_total = matches!(access, access::AccessSql::Pred(..));
    // For channel rules, verify all SQL candidates before counting them.
    // This keeps the reference check within the subject's SQL predicate.
    exact &= actor.external.is_none() || !verify_total;
    match access {
        access::AccessSql::All => {},
        access::AccessSql::Pred(sql, params) => { wheres.push(format!("({sql})")); binds.extend(params); },
        access::AccessSql::Untranslatable => exact = false,
    }
    let conditional = access::conditional_fields(contract, edef, actor);
    let scan_cap = field_grant_scan_cap(contract, edef, actor, &q);
    exact &= q.sort.as_ref().is_none_or(|(f, _)| !conditional.contains(f));
    exact &= push_filters(db, edef, &q.filters, &conditional, &mut wheres, &mut binds);
    push_filters(db, edef, &typed_hints(edef, typed), &conditional, &mut wheres, &mut binds);
    let hide = list_hidden(contract, edef, actor);
    let (filters, _, _) = list_flags(edef, query);
    exact &= !needs_computed_for(edef, &fields_param(&filters).0, &hide);
    let sort_kind = q.sort.as_ref().and_then(|(f, _)| crate::db::sortable_fields(edef).into_iter().find(|(n, _)| n == f).map(|(_, k)| k));
    if let Some((f, _)) = &q.sort { exact &= matches!(f.as_str(), "id" | "created_at" | "updated_at" | "version") || sort_kind.is_some(); }
    // keyset pages in SQL only on an indexed sort field; otherwise the rows are paged here
    exact &= q.seek.is_none() || sort_kind.is_some();
    let visible_computed = edef.get("computed").and_then(Value::as_object).is_some_and(|c| c.keys().any(|k| !hide.contains(k)));
    if !visible_computed && actor.external.is_none() && conditional.is_empty() {
        for n in &q.needles {
            if let Some(pattern) = search_pattern(n) {
                let mark = bind(&mut binds, &pattern);
                let op = if db.is_postgres() { "ILIKE" } else { "LIKE" };
                wheres.push(format!("({})", ["data", "id", "created_at", "updated_at"].iter().map(|c| format!("{c} {op} {mark} ESCAPE '\\'")).collect::<Vec<_>>().join(" OR ")));
            }
        }
    }
    let predicate = if wheres.is_empty() { "1 = 1".into() } else { wheres.join(" AND ") };
    // On Postgres, do not run lists in a caller's open write transaction:
    // a SQL error aborts it and the reference fallback would fail too.
    if exact {
        match db.read_snapshot(|| exact_page(db, contract, actor, ent, edef, query, &q, &predicate, &binds, sort_kind, verify_total)) {
            Ok(Ok(Some(out))) => { return Ok(out); }
            Ok(Ok(None)) => {},
            _ => {
                // Do not include the database error: it can contain stored data.
                crate::log_diagnostic(&format!("list of {ent}: the exact query failed; answered from the full check"));
                return full(db, contract, actor, ent, edef, query, seek, typed);
            }
        }
    }
    match db.read_snapshot(|| {
        let out = walk(db, contract, actor, ent, edef, query, &q, typed, &predicate, &binds, scan_cap)?;
        note_path(1);
        Ok::<_, ApiErr>(out)
    }) {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) if e.1 == "too_many_records" => Err(e),
        _ => {
            crate::log_diagnostic(&format!("list of {ent}: the narrowed query failed; answered from the full check"));
            full(db, contract, actor, ent, edef, query, seek, typed)
        }
    }
}

/// The answer from every record and the access rules alone, with nothing
/// decided in SQL: the same as `reference_with`, a batch of records at a time.
#[allow(clippy::too_many_arguments)]
fn full(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, seek: Option<&Seek>, typed: &Map<String, Value>) -> Result<Value, ApiErr> {
    note_path(2);
    every(db, contract, actor, ent, edef, query, seek, typed)
}

#[allow(clippy::too_many_arguments)]
fn every(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, seek: Option<&Seek>, typed: &Map<String, Value>) -> Result<Value, ApiErr> {
    let query = &with_starting_order(contract, actor, edef, query, seek.is_some());
    let mut q = parse(contract, edef, actor, query)?;
    seek_parse(edef, &mut q, seek)?;
    let cap = field_grant_scan_cap(contract, edef, actor, &q);
    db.read_snapshot(|| walk(db, contract, actor, ent, edef, query, &q, typed, "1 = 1", &[], cap)).map_err(dberr)?
}

/// Does this record, as the caller sees it, hold the JSON value `v`?
fn typed_match(edef: &Value, field: &str, v: &Value, r: &Value) -> bool {
    let held = r.get(field);
    if held == Some(v) {
        return true;
    }
    if !held.is_some_and(Value::is_number) || !matches!(filter_type(edef, field), "number" | "money") {
        return false;
    }
    match v {
        Value::Number(n) => matches_filter(edef, field, &n.to_string(), r),
        Value::String(s) => matches_filter(edef, field, s, r),
        _ => false,
    }
}

/// Filters every record with these typed values also passes, for SQL to leave
/// records out early; `walk` compares the values themselves.
fn typed_hints(edef: &Value, typed: &Map<String, Value>) -> Vec<(String, String)> {
    typed.iter().filter(|(k, _)| !k.contains('.') && (matches!(k.as_str(), "id" | "created_at" | "updated_at") || edef["fields"].get(k.as_str()).is_some_and(|f| !matches!(f["type"].as_str(), Some("refs" | "file" | "lines")))))
        .filter_map(|(k, v)| Some((k.clone(), match v {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            _ => return None,
        })))
        .collect()
}

/// A record that belongs in the list: where it was made, for ties, and what
/// the list is sorted by. Its other values are read again for the page.
struct Found { id: String, key: Value, made: (String, i64) }

/// One page of a list that SQL alone can't answer. Every candidate is checked
/// as this person sees it, a batch at a time, and only the places in the order
/// are kept: an app on Cloudflare has 128 MB, and 75,000 small records held
/// at once took 150 MB.
#[allow(clippy::too_many_arguments)]
fn walk(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, q: &ListQuery, typed: &Map<String, Value>, predicate: &str, binds: &[crate::db::Param], cap: Option<usize>) -> Result<Value, ApiErr> {
    let sort = q.sort.as_ref().map(|(f, desc)| (f.as_str(), *desc));
    // A link sorts by the name of the record it points at, as this person
    // may see it (a name they may not read counts as none and goes last),
    // never by its id. Keyset paging keeps the id order.
    let by_name = q.seek.is_none() && sort.is_some_and(|(f, _)| edef["fields"][f]["type"] == "ref");
    let hide = list_hidden(contract, edef, actor);
    let slim = ListQuery {
        filters: q.filters.clone(), needles: q.needles.clone(), sort: q.sort.clone(), limit: None, offset: 0,
        fields: Some(sort.iter().map(|(f, _)| f.to_string()).chain(typed.keys().filter(|k| declared(edef, k) && !hide.contains(*k)).cloned()).collect()),
        labels: false, quick_total: false, seek: q.seek.clone(),
    };
    let filters = query.split('&').filter(|p| !matches!(pct(p.split('=').next().unwrap_or("")).as_str(), "sort" | "limit" | "offset")).collect::<Vec<_>>().join("&");
    let value_cmp = sort.map_or(text_cmp as fn(&Value, &Value) -> _, |(f, _)| field_cmp(edef, f));
    let order = |a: &Found, b: &Found| {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let Some((_, desc)) = sort else { return a.made.cmp(&b.made) };
        let turn = |ord: std::cmp::Ordering| if desc { ord.reverse() } else { ord };
        // records with no value go last either way
        match (a.key.is_null(), b.key.is_null()) {
            (true, true) => a.made.cmp(&b.made),
            (true, false) => Greater,
            (false, true) => Less,
            (false, false) => match value_cmp(&a.key, &b.key) {
                Equal if q.seek.is_some() => turn(a.id.cmp(&b.id)),
                Equal if by_name => turn(a.made.cmp(&b.made)),
                Equal => a.made.cmp(&b.made),
                ord => turn(ord),
            },
        }
    };
    let want = q.offset.saturating_add(q.limit.unwrap_or(usize::MAX));
    // PostgreSQL has its own order of times and ids, so there it is asked
    // for them all at once; it runs on a server, not inside these 128 MB.
    let part = if db.is_postgres() { i64::MAX as usize } else { batch_size().min(PAGE_READ) };
    let mut found: Vec<Found> = vec![];
    let mut names: std::collections::HashMap<String, Value> = Default::default();
    let (mut total, mut missing, mut open, mut checked) = (0, 0, 0, 0);
    let mut last = -1;
    let mut small: Option<Vec<Value>> = None;
    loop {
        // one more than may be checked says that there are too many
        let batch = cap.map_or(part, |cap| part.min(cap + 1 - checked));
        let sql = if db.is_postgres() {
            format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {predicate} ORDER BY {} LIMIT {batch}", db.order_tail())
        } else {
            format!("SELECT id, version, created_at, updated_at, data, rowid FROM \"{ent}\" WHERE ({predicate}) AND rowid > {last} ORDER BY rowid LIMIT {batch}")
        };
        let mut read = 0;
        let mut made: std::collections::HashMap<String, (String, i64)> = Default::default();
        let mut rows = vec![];
        for row in db.prepare(&sql).map_err(dberr)?.query_map(binds.to_vec(), |r| {
            read += 1;
            last = if db.is_postgres() { last + 1 } else { r.get(5)? };
            // As in exact pages, omit imported records with unreadable columns.
            Ok(r.get::<_, String>(0).and_then(|id| stored_row(r, &id)).ok().map(|row| (row, last)))
        }).map_err(dberr)? {
            let Some((row, at)) = row.map_err(dberr)? else { continue };
            let time = if db.is_postgres() { "" } else { row["created_at"].as_str().unwrap_or("") };
            if want > 0 { made.insert(row["id"].as_str().unwrap_or("").into(), (time.into(), at)); }
            rows.push(row);
        }
        checked += rows.len();
        // A small table is read once: the page is taken from what is here.
        if checked == rows.len() && read < batch.min(PAGE_READ) { small = Some(rows.clone()); }
        if let Some(cap) = cap.filter(|cap| checked > *cap) { return Err(too_many(cap)); }
        let Value::Array(rows) = render(db, contract, actor, ent, edef, &filters, &slim, rows, Page::Scan)? else { unreachable!() };
        let mut rows: Vec<Value> = rows.into_iter().filter(|r| typed.iter().all(|(k, v)| typed_match(edef, k, v, r))).collect();
        if let (true, Some((f, _))) = (by_name, sort) {
            let ids: BTreeSet<&str> = rows.iter().filter_map(|r| r[f].as_str()).filter(|id| !names.contains_key(*id)).collect();
            let links: Vec<Value> = ids.iter().map(|id| json!({ f: id })).collect();
            let known = sort_names(db, contract, actor, ent, &links, f);
            names.extend(ids.into_iter().map(|id| (id.to_string(), json!(ref_name(&known, &json!(id))))));
        }
        for row in &mut rows {
            let id = row["id"].as_str().unwrap_or("").to_string();
            let key = match sort {
                Some((f, _)) if by_name => row[f].as_str().and_then(|to| names.get(to)).cloned().unwrap_or_default(),
                Some((f, _)) => row.get_mut(f).map(Value::take).unwrap_or_default(),
                None => Value::Null,
            };
            if let (Some(seek), Some((_, desc))) = (&q.seek, sort) {
                if key.is_null() || key.as_str() == Some("") { missing += 1; continue; }
                total += 1;
                if let Some((v, after)) = &seek.after {
                    let ord = value_cmp(&key, v).then_with(|| id.as_str().cmp(after));
                    if if desc { !ord.is_lt() } else { !ord.is_gt() } { continue; }
                }
            } else { total += 1; }
            open += 1;
            if let Some(made) = made.remove(&id) { found.push(Found { id, key, made }); }
        }
        if found.len() >= want.saturating_mul(2).saturating_add(PAGE_READ) {
            found.sort_unstable_by(order);
            found.truncate(want);
        }
        if read < batch || db.is_postgres() { break; }
    }
    drop(names);
    found.sort_unstable_by(order);
    let page: Vec<String> = found.into_iter().skip(q.offset).take(q.limit.unwrap_or(usize::MAX)).map(|f| f.id).collect();
    let end = q.offset.saturating_add(page.len());
    let next = (q.limit.is_some() && end < open).then_some(end);
    let mut out = Value::Null;
    let mut chunks = page.chunks(PAGE_READ);
    loop {
        let ids = chunks.next().unwrap_or(&[]);
        if ids.is_empty() && !out.is_null() { return Ok(out); }
        let raw = match small.take() {
            Some(rows) => rows,
            None if ids.is_empty() => vec![],
            None => {
                let mut params = vec![];
                let marks = ids.iter().map(|id| bind(&mut params, id)).collect::<Vec<_>>().join(",");
                read_rows(db, &format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE id IN ({marks})"), params)?
            }
        };
        let mut rows: std::collections::HashMap<String, Value> = raw.into_iter().filter_map(|r| Some((r["id"].as_str()?.to_string(), r))).collect();
        let rows = ids.iter().filter_map(|id| rows.remove(id)).collect();
        let mut part = render(db, contract, actor, ent, edef, query, q, rows, Page::Exact(Some(total), next, missing))?;
        if out.is_null() { out = part; continue; }
        if let (Some(all), Some(more)) = (out["items"].as_array_mut(), part["items"].as_array_mut()) { all.append(more); }
        for (to, more) in part["_labels"].as_object_mut().into_iter().flatten() {
            match (out["_labels"].get_mut(to), more) {
                (Some(Value::Object(all)), Value::Object(more)) => all.append(more),
                (_, more) => out["_labels"][to.as_str()] = more.take(),
            }
        }
        if let Some(after) = part.get_mut("next_after") { out["next_after"] = after.take(); }
    }
}

fn too_many(cap: usize) -> ApiErr {
    (422, "too_many_records", format!("this list requires checking field access on more than {cap} records: narrow it with a filter"), None)
}

pub fn reference(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str) -> Result<Value, ApiErr> {
    reference_with(db, contract, actor, ent, edef, query, None)
}

/// The reference implementation, with keyset paging when `seek` is given.
pub fn reference_with(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, seek: Option<&Seek>) -> Result<Value, ApiErr> {
    let query = &with_starting_order(contract, actor, edef, query, seek.is_some());
    let mut parsed = parse(contract, edef, actor, query)?;
    seek_parse(edef, &mut parsed, seek)?;
    let scan_cap = field_grant_scan_cap(contract, edef, actor, &parsed);
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" ORDER BY {}", db.order_tail());
    db.read_snapshot(|| {
        let items = read_candidates(db, &sql, vec![], scan_cap)?;
        render(db, contract, actor, ent, edef, query, &parsed, items, Page::Candidates)
    }).map_err(dberr)?
}

const SCAN_BATCH: usize = 2_000;
/// Whole records `walk` holds at a time.
const PAGE_READ: usize = 500;
#[cfg(feature = "test-hooks")]
thread_local! {
    static BATCH: std::cell::Cell<usize> = const { std::cell::Cell::new(SCAN_BATCH) };
}
#[cfg(feature = "test-hooks")]
pub fn set_scan_batch(size: usize) {
    BATCH.with(|n| n.set(size.clamp(1, SCAN_BATCH)));
}

fn batch_size() -> usize {
    #[cfg(feature = "test-hooks")]
    return BATCH.with(|v| v.get());
    #[cfg(not(feature = "test-hooks"))]
    SCAN_BATCH
}

pub(crate) fn scan_error(_: crate::db::DbErr) -> ApiErr {
    (500, "db_error", "the view could not be read".into(), None)
}

/// Walk inside the caller's snapshot. A retry owns a fresh accumulator so
/// even a failure late in the walk cannot add any record twice.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan<T: Default>(
    db: &Db,
    contract: &Value,
    actor: &Actor,
    ent: &str,
    query: &str,
    ordered: bool,
    candidates: &mut usize,
    mut visit: impl FnMut(&mut T, Vec<Value>, Option<&(String, bool)>) -> Result<(), ApiErr>,
) -> Result<T, ApiErr> {
    let edef = &contract["entities"][ent];
    let mut parsed = parse(contract, edef, actor, query)?;
    // Only a drill needs the sort field. Keep it through projection but
    // leave ordering to the bounded set of matches.
    let sort = if ordered {
        let start = with_starting_order(contract, actor, edef, "", false);
        let sort = parse(contract, edef, actor, &start)?.sort;
        if let (Some((field, _)), Some(fields)) = (&sort, &mut parsed.fields) {
            fields.insert(field.clone());
        }
        sort
    } else {
        None
    };
    let conditional = access::conditional_fields(contract, edef, actor);
    let mut binds = vec![];
    let mut clauses = vec![];
    push_filters(db, edef, &parsed.filters, &conditional, &mut clauses, &mut binds);
    let size = batch_size();
    let start = *candidates;
    let mut narrowed = !clauses.is_empty();
    'retry: loop {
        let mut state = T::default();
        let mut last: Option<String> = None;
        loop {
            let mut params = binds.clone();
            let mut terms = clauses.clone();
            // Use the primary key's collation for both the comparison and the order.
            if let Some(id) = &last {
                terms.push(format!("id > {}", bind(&mut params, id)));
            }
            let predicate =
                if terms.is_empty() { String::new() } else { format!(" WHERE {}", terms.join(" AND ")) };
            let sql = format!(
                r#"SELECT id, version, created_at, updated_at, data FROM "{ent}"{predicate} ORDER BY id LIMIT {size}"#
            );
            #[cfg(feature = "test-hooks")]
            let sql = if narrowed && last.is_some() && STRATEGY.with(|s| s.get()) == Strategy::SqlError {
                "SELECT basewright_missing_list_function()".to_owned()
            } else {
                sql
            };
            let (items, cursor, n) = match read_batch(db, &sql, params, narrowed) {
                Ok(batch) => batch,
                Err(_) if narrowed => {
                    narrowed = false;
                    clauses.clear();
                    binds.clear();
                    *candidates = start;
                    continue 'retry;
                }
                Err(err) => return Err(scan_error(err)),
            };
            last = cursor;
            if n == 0 {
                break;
            }
            *candidates += n;
            views::check_candidates(*candidates)?;
            let page =
                render(db, contract, actor, ent, edef, query, &parsed, items, Page::Scan).map_err(|err| {
                    if err.1 == "db_error" {
                        (500, "db_error", "the view could not be read".into(), None)
                    } else {
                        err
                    }
                })?;
            let Value::Array(items) = page else { unreachable!() };
            visit(&mut state, items, sort.as_ref())?;
            if n < size {
                break;
            }
        }
        return Ok(state);
    }
}

fn read_batch(
    db: &Db,
    sql: &str,
    params: Vec<crate::db::Param>,
    narrowed: bool,
) -> Result<(Vec<Value>, Option<String>, usize), crate::db::DbErr> {
    // Keep the same snapshot if a failed PostgreSQL statement aborts the read.
    let save = narrowed && db.is_postgres();
    if save {
        db.execute_batch("SAVEPOINT view_scan")?;
    }
    let mut last = None;
    let result = db.prepare(sql).and_then(|mut stmt| {
        stmt.query_map(params, |row| {
            // A missing timestamp skips the record, but its id still advances the cursor.
            let id: String = row.get(0)?;
            let item = stored_row(row, &id).ok();
            last = Some(id);
            Ok(item)
        })?
        .collect::<Result<Vec<_>, _>>()
    });
    if save {
        if result.is_err() {
            db.rollback_scan()?;
        }
        db.execute_batch("RELEASE SAVEPOINT view_scan")?;
    }
    let rows = result?;
    let count = rows.len();
    Ok((rows.into_iter().flatten().collect(), last, count))
}

fn field_grant_scan_cap(contract: &Value, edef: &Value, actor: &Actor, q: &ListQuery) -> Option<usize> {
    if actor.external.is_some() || actor.all_data {
        return None;
    }
    let limited = |field: &str| access::path_has_field_grants(contract, edef, actor, &[field.to_owned()]);
    let checks_fields = access::field_rules(contract, edef, actor, "read").is_some()
        || q.filters.iter().any(|(key, _)| limited(filter_key(key).0))
        || q.sort.as_ref().is_some_and(|(field, _)| limited(field))
        || (!q.needles.is_empty() && edef["computed"].as_object().into_iter().flat_map(|f| f.keys()).any(|field| limited(field)));
    checks_fields.then(views::record_cap)
}

fn read_candidates(db: &Db, sql: &str, binds: Vec<crate::db::Param>, cap: Option<usize>) -> Result<Vec<Value>, ApiErr> {
    let Some(cap) = cap else { return read_rows(db, sql, binds) };
    let rows = read_rows(db, &format!("{sql} LIMIT {}", cap + 1), binds)?;
    if rows.len() > cap {
        return Err(too_many(cap));
    }
    Ok(rows)
}

fn stored_row(r: &crate::db::Row, id: &str) -> Result<Value, crate::db::DbErr> {
    Ok(record(id, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))
}

fn read_rows(db: &Db, sql: &str, binds: Vec<crate::db::Param>) -> Result<Vec<Value>, ApiErr> {
    let rows = db
        .prepare(sql)
        .map_err(dberr)?
        .query_map(binds, |r| stored_row(r, &r.get::<_, String>(0)?))
        .map_err(dberr)?;
    // As in exact pages, omit imported records with unreadable columns.
    Ok(rows.filter_map(Result::ok).collect())
}

pub(crate) fn sort_names(
    db: &Db,
    contract: &Value,
    actor: &Actor,
    ent: &str,
    items: &[Value],
    field: &str,
) -> Value {
    let edef = &contract["entities"][ent];
    let target = edef["fields"][field]["entity"].as_str().unwrap_or("");
    let mut names =
        labels::for_items(db, contract, actor, ent, edef, items, Some(&BTreeSet::from([field.into()])));
    names.as_object_mut().and_then(|map| map.remove(target)).unwrap_or_default()
}

pub(crate) fn ref_name(names: &Value, value: &Value) -> Option<String> {
    value.as_str().and_then(|id| names.get(id)?.as_str()).map(str::to_lowercase)
}

enum Page {
    Candidates,
    Exact(Option<usize>, Option<usize>, usize),
    Scan,
}

#[allow(clippy::too_many_arguments)]
fn render(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, parsed: &ListQuery, items: Vec<Value>, page: Page) -> Result<Value, ApiErr> {
    let (exact, scan) = match page {
        Page::Exact(total, next, missing) => (Some((total, next, missing)), false),
        Page::Candidates => (None, false),
        Page::Scan => (None, true),
    };
    let hide = list_hidden(contract, edef, actor);
    let (query, want_labels, _) = list_flags(edef, query);
    let (query, _) = fields_param(&query);
    let query = query.as_str();
    // Computed values and rollups are worked out only for the page
    // returned, unless the list is searched, sorted or filtered on
    // something that needs them first. Hidden fields are removed
    // before any search or sort either way.
    let grants = access::field_rules(contract, edef, actor, "read");
    let (only, reads_links) = closure_for(edef, parsed, actor.external.as_ref().map(|_| &hide));
    let checked: BTreeSet<_> = if !access::has_field_grants(contract, actor) {
        BTreeSet::new()
    } else {
        let static_hidden = access::hidden(contract, edef, actor);
        only.iter().filter(|field| !hide.contains(*field) && (static_hidden.contains(*field)
            || access::path_has_field_grants(contract, edef, actor, &[(*field).clone()]))).cloned().collect()
    };
    let computed = basewright_engine::Computed::compile_only(edef, &only);
    let all_first = if scan {
        grants.is_some() || !only.is_empty() || reads_links
    } else {
        exact.is_none() && (grants.is_some() || needs_computed_for(edef, query, &hide))
    };
    // One loader for the returned page: shared links are read once.
    let loader = lookups::Loader::new(db, contract);
    // Exact execution has only the page. The reference re-reads raw page
    // inputs after paging, rather than retaining every full record twice.
    let raw_page = (exact.is_some() && (!only.is_empty() || reads_links)).then(|| items.clone());
    if let Some(raw) = &raw_page { for r in raw { loader.know_stored(ent, r); } }
    let prefetch = |items: &mut Vec<Value>| -> Result<(), ApiErr> {
        let ids: Vec<String> = items.iter().filter_map(|r| r.get("id").and_then(Value::as_str).map(String::from)).collect();
        let raw: Vec<Value> = if exact.is_none() && (!only.is_empty() || reads_links) {
            let mut raw = Vec::with_capacity(ids.len());
            // Bound parameters; one read for normal pages, below SQLite's limit.
            for chunk in ids.chunks(500) {
                let mut binds = vec![];
                let marks = chunk.iter().map(|id| bind(&mut binds, id)).collect::<Vec<_>>().join(",");
                raw.extend(read_rows(db, &format!(r#"SELECT id, version, created_at, updated_at, data FROM "{ent}" WHERE id IN ({marks})"#), binds)?);
            }
            // The snapshot keeps rows stable. Defensively omit missing raw
            // inputs rather than returning half-rendered computed records.
            let found: BTreeSet<_> = raw.iter().filter_map(|r| r["id"].as_str()).collect();
            items.retain(|r| r["id"].as_str().is_some_and(|id| found.contains(id)));
            raw
        } else { raw_page.as_deref().unwrap_or(items).to_vec() };
        if exact.is_none() && !only.is_empty() { for r in &raw { loader.know_stored(ent, r); } }
        loader.prefetch_rollups_checked(ent, edef, &ids, Some(&only), &checked, 0);
        if reads_links { loader.prefetch_links_for(ent, edef, &raw, Some(&only), &[]); }
        Ok(())
    };
    let finish = |loader: &lookups::Loader, links: &access::Links, rec: Value| -> Option<Value> {
        let fields = grants.as_ref().and_then(|rules| rules.allowed(links, edef, actor, &rec));
        let mut hidden = std::borrow::Cow::Borrowed(&hide);
        for field in &checked {
            if access::field_visible(links, edef, actor, &rec, field) {
                hidden.to_mut().remove(field);
            } else {
                hidden.to_mut().insert(field.clone());
            }
        }
        let denied = |field: &str| hidden.contains(field)
            || fields.as_ref().is_some_and(|allowed| !allowed.contains(field));
        if actor.external.is_none() && exact.is_none()
            && (parsed.filters.iter().any(|(key, _)| denied(filter_key(key).0))
                || (parsed.seek.is_some() && parsed.sort.as_ref().is_some_and(|(field, _)| denied(field))))
        {
            return None;
        }
        let mut rec = rec;
        let id = rec.get("id").and_then(|i| i.as_str()).map(|s| s.to_string());
        rollups_at(loader, ent, edef, id.as_deref(), &mut rec, 0, 0, Some(&only));
        if reads_links { loader.attach_only(ent, edef, &mut rec, 0, Some(&only), &[]); }
        computed.apply(edef, &mut rec);
        let mut r = visible(edef, rec);
        access::strip(&mut r, &hidden);
        if let Some(fields) = &fields {
            access::retain_fields(&mut r, fields);
        }
        Some(r)
    };
    // what access rules read through links is read for all rows at once
    // Exact pages were already checked inside their snapshot. Narrowed
    // rows always pass the full batched access check here.
    let items = if exact.is_some() { items } else { access::readable(&access::Links::new(db, contract), edef, actor, items) };
    let items: Vec<Value> = if all_first {
        // Bound raw/computed caches even when search or sort needs every
        // record. Batching preserves shared-link/rollup reads within a chunk.
        let mut input = items.into_iter();
        let mut output = Vec::new();
        let batch_size = 100;
        loop {
            let batch: Vec<_> = input.by_ref().take(batch_size).collect();
            if batch.is_empty() { break; }
            let batch_loader = lookups::Loader::new(db, contract);
            let ids: Vec<String> = batch.iter().filter_map(|r| r["id"].as_str().map(String::from)).collect();
            for r in &batch { batch_loader.know_stored(ent, r); }
            batch_loader.prefetch_rollups_checked(ent, edef, &ids, Some(&only), &checked, 0);
            if reads_links { batch_loader.prefetch_links_for(ent, edef, &batch, Some(&only), &[]); }
            let links = access::Links::with_loader(&batch_loader);
            if let Some(grants) = &grants { links.prefetch_field_rules(edef, grants, &batch); }
            output.extend(batch.into_iter().filter_map(|r| finish(&batch_loader, &links, r)));
        }
        output
    } else if exact.is_some() || actor.external.is_some() {
        items
    } else {
        items.into_iter().map(|r| {
            let mut v = visible(edef, r);
            access::strip(&mut v, &hide);
            v
        }).collect()
    };
    if scan {
        // Scan queries have no paging or ordering. Recheck every filter on
        // the same visible values as the inexact list, before projection.
        let (mut items, ..) = query_page_at(edef, query, items, timezone_offset(contract).unwrap_or(0), None)?;
        for row in &mut items { project(row, parsed.fields.as_ref()); }
        return Ok(Value::Array(items));
    }
    // A link sorts by the name of the record it points at, as this person
    // may see it (a name they may not read counts as none and goes last),
    // never by its id. Keyset paging keeps the id order.
    let by_name = match (&exact, &parsed.sort, &parsed.seek) {
        (None, Some((f, desc)), None) if edef["fields"][f.as_str()]["type"] == "ref" => Some((f.clone(), *desc)),
        _ => None,
    };
    let unsorted;
    let (items, query) = match by_name {
        Some((f, desc)) => {
            let mut items = items;
            let names = sort_names(db, contract, actor, ent, &items, &f);
            let name_of = |r: &Value| ref_name(&names, &r[f.as_str()]);
            items.sort_by_cached_key(|r| name_of(r));
            // records with no name go last either way
            let (mut named, none): (Vec<Value>, Vec<Value>) = items.into_iter().partition(|r| name_of(r).is_some());
            if desc { named.reverse(); }
            named.extend(none);
            unsorted = query.split('&').filter(|p| pct(p.split('=').next().unwrap_or("")) != "sort").collect::<Vec<_>>().join("&");
            (named, unsorted.as_str())
        }
        None => (items, query),
    };
    let (mut items, next_offset, total, missing) = match exact {
        Some((total, next, missing)) => (items, next, total, missing),
        None => {
            let (items, next, total, missing) = query_page_at(edef, query, items, timezone_offset(contract).unwrap_or(0), parsed.seek.as_ref())?;
            (items, next, Some(total), missing)
        }
    };
    if !all_first { prefetch(&mut items)?; }
    let links = access::Links::with_loader(&loader);
    if !all_first {
        if let Some(grants) = &grants { links.prefetch_field_rules(edef, grants, &items); }
    }
    let items: Vec<Value> = if all_first { items } else { items.into_iter().filter_map(|r| finish(&loader, &links, r)).collect() };
    #[cfg(feature = "test-hooks")]
    LAST_CACHE.with(|n| n.set(loader.stored_len()));
    let mut out = json!({ "items": items });
    if !parsed.seek.as_ref().is_some_and(|s| s.uncounted) {
        if let Some(n) = total { out["total"] = json!(n); }
        if parsed.seek.is_some() { out["missing"] = json!(missing); }
    }
    match (&parsed.seek, &parsed.sort, next_offset) {
        // keyset: where the next page starts, before any `fields` leave the sort field out
        (Some(_), Some((f, _)), Some(_)) => if let Some(last) = out["items"].as_array().and_then(|a| a.last()) { out["next_after"] = json!([last[f.as_str()], last["id"]]); },
        (Some(_), _, _) => {}
        (None, _, Some(n)) => out["next_offset"] = json!(n),
        (None, _, None) => {}
    }
    if want_labels {
        out["_labels"] = labels::for_items(db, contract, actor, ent, edef, out["items"].as_array().map(|a| a.as_slice()).unwrap_or(&[]), parsed.fields.as_ref());
    }
    for r in out["items"].as_array_mut().unwrap() { project(r, parsed.fields.as_ref()); }
    Ok(out)
}

pub fn get_one_shown(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, rec: Value, query: &str) -> Result<Value, ApiErr> {
    let (_, names) = fields_param(query);
    let fields = check_fields(contract, edef, actor, names)?;
    let labels = labels_flag(edef, query).1;
    let q = ListQuery { filters: vec![], needles: vec![], sort: None, limit: None, offset: 0, fields, labels, quick_total: false, seek: None };
    let hide = list_hidden(contract, edef, actor);
    let (only, reads_links) = closure_for(edef, &q, actor.external.as_ref().map(|_| &hide));
    let loader = lookups::Loader::new(db, contract);
    let links = access::Links::with_loader(&loader);
    let fields = access::field_rules(contract, edef, actor, "read").filter(|_| actor.external.is_some())
        .and_then(|rules| rules.allowed(&links, edef, actor, &rec));
    let hide = if access::has_field_grants(contract, actor) {
        access::record_hidden(&links, edef, actor, &rec)
    } else { hide };
    let raw = (labels && access::field_rules(contract, edef, actor, "read").is_some()).then(|| rec.clone());
    let mut r = rec;
    let id = r.get("id").and_then(Value::as_str).map(String::from);
    rollups_at(&loader, ent, edef, id.as_deref(), &mut r, 0, 0, Some(&only));
    if reads_links { loader.attach_only(ent, edef, &mut r, 0, Some(&only), &[]); }
    basewright_engine::Computed::compile_only(edef, &only).apply(edef, &mut r);
    let mut r = visible(edef, r);
    access::strip(&mut r, &hide);
    if let Some(fields) = &fields {
        access::retain_fields(&mut r, fields);
    }
    let names = labels.then(|| labels::for_items_with_raw(db, contract, actor, ent, edef, std::slice::from_ref(&r), q.fields.as_ref(), raw.as_ref()));
    project(&mut r, q.fields.as_ref());
    if let Some(names) = names { r["_labels"] = names; }
    Ok(r)
}

pub fn fields_param(query: &str) -> (String, Option<Vec<String>>) {
    let mut fields = None;
    let mut rest = vec![];
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if pct(k) == "fields" {
            let names = fields.get_or_insert_with(Vec::new);
            names.extend(pct(v).split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
        } else { rest.push(pair); }
    }
    (rest.join("&"), fields)
}

pub fn check_fields(contract: &Value, edef: &Value, actor: &Actor, fields: Option<Vec<String>>) -> Result<Option<BTreeSet<String>>, ApiErr> {
    let Some(fields) = fields else { return Ok(None) };
    if fields.is_empty() { return Err((400, "bad_request", "fields must name at least one field".into(), Some("fields".into()))); }
    let hide = list_hidden(contract, edef, actor);
    for f in &fields {
        if !declared(edef, f) || hide.contains(f) {
            return Err((400, "unknown_field", format!("cannot return `{f}`: it is not a field"), Some("fields".into())));
        }
    }
    Ok(Some(fields.into_iter().collect()))
}

fn list_hidden(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    access::possible_hidden(contract, edef, actor)
}

pub fn project(rec: &mut Value, fields: Option<&BTreeSet<String>>) {
    if let (Some(fields), Some(o)) = (fields, rec.as_object_mut()) {
        o.retain(|k, _| matches!(k.as_str(), "id" | "version" | "created_at" | "updated_at") || fields.contains(k));
    }
}

pub fn computed_closure(edef: &Value, seeds: &BTreeSet<String>) -> (BTreeSet<String>, bool) {
    let is_computed = |n: &str| edef.get("computed").and_then(|c| c.get(n)).is_some();
    let mut only: BTreeSet<String> = seeds.iter().filter(|n| is_computed(n)).cloned().collect();
    let mut links = false;
    loop {
        let before = only.len();
        for n in only.clone() {
            if let Some(src) = edef["computed"][&n]["expr"].as_str() {
                if let Ok(ast) = basewright_expr::parse(src) {
                    for p in basewright_expr::paths(&ast) {
                        if let Some(first) = p.first() {
                            if is_computed(first) { only.insert(first.clone()); }
                            links |= p.len() > 1 && lookups::ref_target(edef, first).is_some();
                        }
                    }
                }
            }
        }
        if only.len() == before { break; }
    }
    (only, links)
}

fn closure_for(edef: &Value, q: &ListQuery, hide: Option<&BTreeSet<String>>) -> (BTreeSet<String>, bool) {
    let mut seeds = q.fields.clone().unwrap_or_else(|| edef.get("computed").and_then(Value::as_object).into_iter().flat_map(|c| c.keys().cloned()).collect());
    if !q.needles.is_empty() { seeds.extend(edef.get("computed").and_then(Value::as_object).into_iter().flat_map(|c| c.keys().cloned())); }
    seeds.extend(q.filters.iter().map(|(k, _)| filter_key(k).0.to_string()));
    if let Some((f, _)) = &q.sort { seeds.insert(f.clone()); }
    if q.labels { if let Some(t) = labels::template(edef) { seeds.extend(labels::fields_of(&t)); } }
    if let Some(hide) = hide {
        seeds.retain(|f| !hide.contains(f));
    }
    computed_closure(edef, &seeds)
}


pub fn needs_computed_for(edef: &Value, query: &str, hide: &BTreeSet<String>) -> bool {
    let mut def = edef.clone();
    if let Some(c) = def.get_mut("computed").and_then(Value::as_object_mut) { c.retain(|k, _| !hide.contains(k)); }
    needs_computed(&def, query)
}

/// Split the operator from an own-field name (never a linked field path).
pub fn filter_key(key: &str) -> (&str, &str) {
    key.split_once('.').unwrap_or((key, "eq"))
}

pub(crate) fn filter_type<'a>(edef: &'a Value, field: &str) -> &'a str {
    if matches!(field, "created_at" | "updated_at") { return "stamp"; }
    if field == "id" { return "id"; }
    edef["fields"].get(field).or_else(|| edef["computed"].get(field))
        .and_then(|f| f["type"].as_str()).unwrap_or("")
}

pub(crate) fn prepare_filter(edef: &Value, key: &str, v: String, offset: i32) -> Result<String, ApiErr> {
    let (field, op) = filter_key(key);
    if !declared(edef, field) || (key.contains('.') && !matches!(op, "from" | "to" | "in")) {
        return Err((400, "unknown_filter", format!("cannot filter on `{key}`: it is not a field"), Some(key.into())));
    }
    let bad = |msg: String| (400, "bad_filter", msg, Some(key.into()));
    let ty = filter_type(edef, field);
    if op == "eq" {
        if is_file_field(edef, field) {
            return Err((400, "unknown_filter", format!("cannot filter on `{key}`: it is a file field"), Some(key.into())));
        }
        return Ok(if ty == "datetime" { basewright_expr::normalize_datetime(&v).unwrap_or(v) } else { v });
    }
    if op == "in" {
        if !matches!(ty, "text" | "enum" | "ref" | "user" | "email" | "id") {
            return Err(bad("`in` works on text, enums, refs, users and email".into()));
        }
        if v.split(',').count() > 50 || v.split(',').any(|s| s.trim().is_empty()) {
            return Err(bad("`in` needs 1 to 50 non-empty values".into()));
        }
        return Ok(v);
    }
    if !matches!(ty, "date" | "datetime" | "stamp" | "number" | "money") {
        return Err(bad(format!("`{op}` works on dates, times and numbers")));
    }
    let normalized = match ty {
        "number" | "money" => v.parse::<f64>().ok().filter(|n| n.is_finite()).map(|_| v.clone()),
        "date" => (v.len() == 10 && basewright_expr::normalize_datetime(&format!("{v}T00:00:00Z")).is_some()).then(|| v.clone()),
        "datetime" | "stamp" if v.len() == 10 => {
            let time = if op == "from" { "00:00:00" } else { "23:59:59" };
            let sign = if offset < 0 { "-" } else { "+" };
            basewright_expr::normalize_datetime(&format!("{v}T{time}{sign}{:02}:{:02}", offset.abs() / 60, offset.abs() % 60))
        }
        _ => basewright_expr::normalize_datetime(&v),
    };
    // `created_at`/`updated_at` keep milliseconds (`...T16:00:00.123Z`), and
    // text order puts `.` before `Z`: write the bound with them too.
    let normalized = if ty == "stamp" {
        normalized.map(|n| n.trim_end_matches('Z').to_string() + if op == "from" { ".000Z" } else { ".999Z" })
    } else { normalized };
    normalized.ok_or_else(|| bad(format!("invalid {ty} value for `{key}`")))
}

pub(crate) fn matches_filter(edef: &Value, key: &str, v: &str, r: &Value) -> bool {
    let (field, op) = filter_key(key);
    let value = r.get(field).unwrap_or(&Value::Null);
    match op {
        "in" => value.as_str().is_some_and(|s| v.split(',').any(|x| x == s)),
        "from" | "to" => {
            let ord = if matches!(filter_type(edef, field), "number" | "money") {
                value.as_f64().and_then(|n| n.partial_cmp(&v.parse::<f64>().unwrap()))
            } else { value.as_str().map(|s| s.cmp(v)) };
            ord.is_some_and(|o| if op == "from" { !o.is_lt() } else { !o.is_gt() })
        }
        _ => match value {
            Value::Array(a) if filter_type(edef, field) == "refs" => if v.is_empty() { a.is_empty() } else { a.iter().any(|x| x.as_str() == Some(v)) },
            Value::String(s) => s == v,
            Value::Null => v.is_empty(),
            Value::Number(n) if matches!(filter_type(edef, field), "number" | "money") => {
                v.parse::<serde_json::Number>().is_ok_and(|v| {
                    n == &v || (n.is_f64() || v.is_f64()) && n.as_f64() == v.as_f64()
                })
            }
            #[allow(clippy::cmp_owned)] // Compare with the JSON spelling of mixed stored kinds.
            other => other.to_string() == v,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum FilterClass { Plain, Bool, Empty, Rust }
pub fn classify_filter(v: &str) -> FilterClass {
    if v.is_empty() { FilterClass::Empty }
    else if matches!(v, "true" | "false") { FilterClass::Bool }
    else { match serde_json::from_str::<Value>(v) { Err(_) | Ok(Value::String(_)) | Ok(Value::Null) => FilterClass::Plain, _ => FilterClass::Rust } }
}

fn bind(binds: &mut Vec<crate::db::Param>, v: &str) -> String {
    binds.push(crate::db::Param::Text(v.into())); format!("?{}", binds.len())
}

/// A number bound as text. PostgreSQL must be told that it is text: from
/// the cast alone it expects a number, and refuses the value.
fn as_number(db: &Db, mark: &str) -> String {
    if db.is_postgres() { format!("CAST(CAST({mark} AS TEXT) AS DOUBLE PRECISION)") } else { format!("CAST({mark} AS REAL)") }
}

fn push_filters(
    db: &Db,
    edef: &Value,
    filters: &[(String, String)],
    conditional: &BTreeSet<String>,
    clauses: &mut Vec<String>,
    binds: &mut Vec<crate::db::Param>,
) -> bool {
    let mut exact = true;
    for (key, value) in filters {
        if conditional.contains(filter_key(key).0) {
            exact = false;
            continue;
        }
        let before = binds.len();
        if let Some(sql) = filter_sql(db, edef, key, value, binds) {
            clauses.push(format!("({sql})"));
        } else {
            binds.truncate(before);
            exact = false;
        }
    }
    exact
}

fn filter_sql(db: &Db, edef: &Value, f: &str, v: &str, binds: &mut Vec<crate::db::Param>) -> Option<String> {
    let (f, op) = filter_key(f);
    if op != "eq" {
        if edef["computed"].get(f).is_some() { return None; }
        let ty = filter_type(edef, f);
        let e = db.data_field(f);
        let kind = db.data_kind(f);
        if op == "in" {
            let marks = v.split(',').map(|v| bind(binds, v)).collect::<Vec<_>>().join(",");
            if f == "id" { return Some(format!("\"id\" IN ({marks})")); }
            let text = if db.is_postgres() { "string" } else { "text" };
            return Some(format!("({kind} = '{text}' AND {e} IN ({marks}))"));
        }
        let cmp = if op == "from" { ">=" } else { "<=" };
        let mark = bind(binds, v);
        if ty == "stamp" { return Some(format!("\"{f}\" {cmp} {mark}")); }
        if matches!(ty, "number" | "money") {
            let e = db.sort_key(f, crate::db::SortKind::Number);
            return Some(format!("{e} {cmp} {}", as_number(db, &mark)));
        }
        let text = if db.is_postgres() { "string" } else { "text" };
        return Some(format!("({kind} = '{text}' AND {e} {cmp} {mark})"));
    }
    // a `refs` field: the records whose list holds this id
    if edef["fields"][f]["type"] == "refs" {
        if v.is_empty() { let k = db.data_kind(f); return Some(format!("({k} IS NULL OR {k} <> 'array' OR {} = '[]')", db.data_field(f))); }
        let mark = bind(binds, v);
        return Some(db.data_list_has(f, &mark));
    }
    if matches!(f, "id" | "created_at" | "updated_at") { return Some(format!("\"{f}\" = {}", bind(binds, v))); }
    if f == "version" { return Some(format!("CAST(version AS TEXT) = {}", bind(binds, v))); }
    if edef.get("computed").and_then(|c| c.get(f)).is_some() { return None; }
    let e = db.data_field(f);
    Some(match classify_filter(v) {
        FilterClass::Empty => format!("({e} IS NULL OR {e} = '')"),
        FilterClass::Plain => format!("{e} = {}", bind(binds, v)),
        FilterClass::Bool if db.is_postgres() => format!("{e} = {}", bind(binds, v)),
        FilterClass::Bool => format!("({e} = {} OR {} = {})", bind(binds, v), db.data_kind(f), bind(binds, v)),
        FilterClass::Rust => return None,
    })
}

#[allow(clippy::too_many_arguments)]
fn exact_page(db: &Db, contract: &Value, actor: &Actor, ent: &str, edef: &Value, query: &str, q: &ListQuery, predicate: &str, binds: &[crate::db::Param], kind: Option<crate::db::SortKind>, verify_total: bool) -> Result<Option<Value>, ApiErr> {
    #[cfg(feature = "test-hooks")]
    if STRATEGY.with(|s| s.get()) == Strategy::SqlError {
        db.execute_batch("SELECT basewright_missing_list_function()").map_err(dberr)?;
    }
    if let (Some((f, _)), Some(k)) = (&q.sort, kind) {
        use crate::db::OptionalExtension;
        if db.query_row(&format!("SELECT 1 FROM \"{ent}\" WHERE {} = 1 LIMIT 1", db.offkind(f, k)), [], |r| r.get::<_, i64>(0)).optional().map_err(dberr)?.is_some() { return Ok(None); }
    }
    let mut base = format!("created_at IS NOT NULL AND updated_at IS NOT NULL AND ({predicate})");
    // keyset: only records with a value in the (indexed) sort field; `empty` is the rest
    let mut empty = None;
    let seek_key = match (&q.seek, &q.sort, kind) {
        (Some(_), Some((f, _)), Some(k)) => {
            let key = db.sort_key(f, k);
            let text = matches!(k, crate::db::SortKind::Text);
            empty = Some(format!("{base} AND ({key} IS NULL{})", if text { format!(" OR {key} = ''") } else { String::new() }));
            base.push_str(&if text { format!(" AND {key} IS NOT NULL AND {key} <> ''") } else { format!(" AND {key} IS NOT NULL") });
            Some((key, k))
        }
        _ => None,
    };
    let count_in = |cond: &str| -> Result<usize, ApiErr> { db.query_row(&format!("SELECT COUNT(*) FROM \"{ent}\" WHERE {cond}"), binds.to_vec(), |r| r.get::<_, i64>(0)).map(|n| n as usize).map_err(dberr) };
    let count = |extra: &str| -> Result<usize, ApiErr> { count_in(&format!("{base} {extra}")) };
    let uncounted = q.seek.as_ref().is_some_and(|s| s.uncounted);
    // Seek already decides whether to count. An empty window needs the normal count.
    let quick = q.quick_total && q.seek.is_none() && q.limit != Some(0);
    let limit = if quick { q.limit.map(|n| n.saturating_add(1)) } else { q.limit };
    let mut total = if uncounted || quick { None } else { Some(count("")?) };
    let count_if_needed = |known: Option<usize>| match known {
        Some(n) => Ok(n),
        None => count(""),
    };
    let fetch = |extra: &str, order: &str, limit: Option<usize>, offset: usize| -> Result<Vec<Value>, ApiErr> {
        let mut params = binds.to_vec();
        let mut sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {base} {extra} ORDER BY {order}");
        if let Some(n) = limit {
            params.push(crate::db::Param::Int(n.min(i64::MAX as usize) as i64));
            sql.push_str(&format!(" LIMIT ?{}", params.len()));
        } else if !db.is_postgres() { sql.push_str(" LIMIT -1"); }
        params.push(crate::db::Param::Int(offset.min(i64::MAX as usize) as i64));
        sql.push_str(&format!(" OFFSET ?{}", params.len()));
        read_rows(db, &sql, params)
    };
    let mut more = false;
    let mut items = if let (Some((key, k)), Some((_, desc)), Some(seek)) = (&seek_key, &q.sort, &q.seek) {
        // keyset: (value, id) in the sort's direction; one row past the page says whether more follow
        let (direction, op) = if *desc { ("DESC", "<") } else { ("ASC", ">") };
        let id = if db.is_postgres() { "\"id\" COLLATE \"C\"" } else { "\"id\"" };
        let mut params = binds.to_vec();
        let mut sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {base}");
        if let Some((v, after)) = &seek.after {
            let text = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
            let mark = bind(&mut params, &text);
            let mark = if matches!(k, crate::db::SortKind::Number) { as_number(db, &mark) } else { mark };
            let after = bind(&mut params, after);
            sql.push_str(&format!(" AND ({key} {op} {mark} OR ({key} = {mark} AND {id} {op} {after}))"));
        }
        sql.push_str(&format!(" ORDER BY {key} {direction}, {id} {direction}"));
        if let Some(n) = q.limit {
            params.push(crate::db::Param::Int(n.saturating_add(1).min(i64::MAX as usize) as i64));
            sql.push_str(&format!(" LIMIT ?{}", params.len()));
        }
        let mut rows = read_rows(db, &sql, params)?;
        if let Some(n) = q.limit { more = rows.len() > n; rows.truncate(n); }
        rows
    } else if let Some((f, desc)) = &q.sort {
        let direction = if *desc { "DESC" } else { "ASC" };
        if let Some(k) = kind {
            let key = db.sort_key(f, k);
            let mut rows = fetch(&format!("AND {key} IS NOT NULL"), &format!("{key} {direction}, {}", db.order_tail()), limit, q.offset)?;
            if limit.is_none_or(|n| rows.len() < n) {
                let nn = if !rows.is_empty() { q.offset.saturating_add(rows.len()) } else {
                    let n = count_if_needed(total)?;
                    total = Some(n);
                    n - count(&format!("AND {key} IS NULL"))?
                };
                let rest = fetch(&format!("AND {key} IS NULL"), db.order_tail(), limit.map(|n| n - rows.len()), q.offset.saturating_sub(nn))?;
                rows.extend(rest);
            }
            rows
        } else {
            // The reference compares JSON numbers as f64, including version.
            // Large imported integers can tie after rounding to f64.
            let key = if f == "version" {
                if db.is_postgres() { "version::float8".into() } else { "CAST(version AS REAL)".into() }
            } else if db.is_postgres() { format!("\"{f}\" COLLATE \"C\"") } else { format!("\"{f}\"") };
            fetch("", &format!("{key} {direction}, {}", db.order_tail()), limit, q.offset)?
        }
    } else { fetch("", db.order_tail(), limit, q.offset)? };
    if quick {
        if let Some(n) = q.limit {
            more = items.len() > n;
        }
        // With a row rule the shape of the answer must depend only on visible rows.
        // Even a bounded probe of the whole table would reveal its size.
        if !more && items.is_empty() && q.offset > 0 {
            total = Some(count_if_needed(total)?);
        } else if more && total.is_none() && !verify_total {
            let sql = format!("SELECT COUNT(*) FROM (SELECT 1 FROM \"{ent}\" LIMIT 2001) AS few");
            let size: i64 = db.query_row(&sql, [], |r| r.get(0)).map_err(dberr)?;
            if size <= 2000 { total = Some(count("")?); }
        }
    }
    let missing = match &empty { Some(cond) if !uncounted => count_in(cond)?, _ => 0 };
    if let Some(total) = total.filter(|_| verify_total) {
        // S6: SQL is an optimization, never the authority for visibility.
        // The reference count also detects under-inclusive translations.
        let count_query = format!("{query}&limit=0&offset=0");
        let checked = every(db, contract, actor, ent, edef, &count_query, q.seek.as_ref(), &Map::new())?;
        if checked["total"].as_u64() != Some(total as u64) || (q.seek.is_some() && checked["missing"].as_u64() != Some(missing as u64)) {
            crate::log_diagnostic(&format!("list of {ent}: SQL and access rules count differently; answered from the full check"));
            note_disagreement();
            return full(db, contract, actor, ent, edef, query, q.seek.as_ref(), &Map::new()).map(Some);
        }
    }
    let readable = access::readable(&access::Links::new(db, contract), edef, actor, items.clone());
    if readable.len() != items.len() {
        crate::log_diagnostic(&format!("list of {ent}: SQL and access rules disagreed; answered from the full check"));
        note_disagreement();
        return full(db, contract, actor, ent, edef, query, q.seek.as_ref(), &Map::new()).map(Some);
    }
    // The extra row must also be readable before we report another page.
    if let (true, Some(n)) = (quick, q.limit) { items.truncate(n); }
    note_path(0);
    let next = q.offset.saturating_add(items.len());
    if quick && !more && total.is_none() { total = Some(next); }
    let next = if q.seek.is_some() || quick { more.then_some(next) } else { (q.limit.is_some() && total.is_some_and(|n| next < n)).then_some(next) };
    render(db, contract, actor, ent, edef, query, q, items, Page::Exact(total, next, missing)).map(Some)
}


#[cfg(feature = "test-hooks")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Strategy { Auto, Reference, CorruptAccess, SqlError }
#[cfg(feature = "test-hooks")]
thread_local! { static STRATEGY: std::cell::Cell<Strategy> = const { std::cell::Cell::new(Strategy::Auto) }; }
#[cfg(feature = "test-hooks")]
pub fn set_strategy(s: Strategy) { STRATEGY.with(|v| v.set(s)); }


/// A `LIKE` pattern that every value with `needle` in it fits; it may fit
/// others too. At most 50 bytes: Cloudflare refuses a longer one, and the list
/// then read every record.
pub fn search_pattern(needle: &str) -> Option<String> {
    if needle.is_empty() || needle.chars().any(|c| !(' '..='~').contains(&c) || c == '"' || c == '\\') { return None; }
    let mut out = String::from("%");
    for c in needle.chars() {
        if out.len() > 47 { break; }
        match c { '%' | '_' => { out.push('\\'); out.push(c); }, 'k' | 'i' => out.push('_'), _ => out.push(c) }
    }
    out.push('%'); Some(out)
}

#[cfg(feature = "test-hooks")]
thread_local! {
    static PATHS: std::cell::Cell<[usize; 3]> = const { std::cell::Cell::new([0; 3]) };
    static LAST_CACHE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
fn note_path(path: usize) {
    #[cfg(feature = "test-hooks")]
    PATHS.with(|n| { let mut v = n.get(); v[path] += 1; n.set(v); });
    #[cfg(not(feature = "test-hooks"))]
    let _ = path;
}
#[cfg(feature = "test-hooks")]
pub fn path_counts() -> [usize; 3] { PATHS.with(|n| n.replace([0; 3])) }
#[cfg(feature = "test-hooks")]
pub fn last_loader_cache_size() -> usize { LAST_CACHE.with(|n| n.get()) }

fn note_disagreement() {
    #[cfg(feature = "test-hooks")]
    DISAGREEMENTS.with(|n| n.set(n.get() + 1));
}
#[cfg(feature = "test-hooks")]
thread_local! { static DISAGREEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(feature = "test-hooks")]
pub fn disagreement_fallbacks() -> usize { DISAGREEMENTS.with(|n| n.replace(0)) }
