//! Access-checked summaries, charts, dashboards and calendars.
use crate::*;
use basewright_expr::{Expr, Kind};
use measures::Measure;
use std::collections::{BTreeMap, BTreeSet};

mod buckets;
mod calendar;
mod checks;
pub(crate) mod dashboard;
mod layout;
mod measures;
pub(crate) use measures::condition;
pub(crate) mod periods;
mod render;
mod scan;

pub(crate) use calendar::{calendar_bounds, calendar_date, calendar_offset};
use calendar::{calendar_fields, calendar_meta, check_calendar, run_calendar};
pub use checks::check;
use checks::check_view;
use layout::{Chart, Layout};
use scan::execute;

pub const RECORD_CAP: usize = 20_000;
#[cfg(feature = "test-hooks")]
thread_local! { static CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(RECORD_CAP) }; }
#[cfg(feature = "test-hooks")]
pub fn set_record_cap(cap: usize) {
    CAP.with(|v| v.set(cap));
}
/// The most records a calendar, or a related section that filters record by
/// record, reads (lowered by tests).
pub(crate) fn record_cap() -> usize {
    #[cfg(feature = "test-hooks")]
    {
        CAP.with(|v| v.get())
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        RECORD_CAP
    }
}
fn strings<'a>(v: &'a Value, key: &str) -> Vec<&'a str> {
    v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
fn field<'a>(e: &'a Value, f: &str) -> Option<&'a Value> {
    e["fields"].get(f).or_else(|| e["computed"].get(f))
}
fn typ<'a>(e: &'a Value, f: &str) -> Option<&'a str> {
    if matches!(f, "created_at" | "updated_at") {
        Some("datetime")
    } else {
        field(e, f).and_then(|v| v["type"].as_str())
    }
}
fn own(e: &Value, f: &str) -> bool {
    !f.contains('.') && (field(e, f).is_some() || matches!(f, "created_at" | "updated_at"))
}
fn function_parts(s: &str) -> Option<(&str, &str)> {
    let (name, tail) = s.split_once('(')?;
    Some((name, tail.strip_suffix(')')?))
}

fn group_field(s: &str) -> &str {
    buckets::parse(s).map_or_else(|| s.split_once('.').map_or(s, |(link, _)| link), |(_, f)| f)
}

fn unknown_group(entry: &str) -> ApiErr {
    unknown(buckets::parse(entry).map_or(entry, |(_, field)| field))
}

// Older tables have no type or currency keys.
fn new_settings<'a>(v: &Value, mut measures: impl Iterator<Item = &'a Measure>) -> bool {
    v.get("chart").is_some()
        || v.get("layout").is_some()
        || periods::configured(v)
        || strings(v, "group_by")
            .iter()
            .any(|g| g.contains('.') || buckets::parse(g).is_some_and(|(b, _)| b.new_setting()))
        || measures.any(|m| !m.legacy())
}

fn readable_group(c: &Value, e: &Value, actor: &Actor, hidden: &BTreeSet<String>, g: &str) -> bool {
    let f = group_field(g);
    if hidden.contains(f) {
        return false;
    }
    let Some((link, key)) = g.split_once('.') else {
        return own(e, f);
    };
    let Some(target) = lookups::ref_target(e, link) else {
        return false;
    };
    let t = &c["entities"][target];
    access::may_ever(c, t, actor, "read")
        && t["fields"].get(key).is_some()
        && !access::discovery_hidden(c, t, actor).contains(key)
}

fn valid_name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn pinned<'a>(e: &'a Expr, field: &str) -> Option<&'a str> {
    match &e.kind {
        Kind::Bin(op, a, b) if op == "&&" => pinned(a, field).or_else(|| pinned(b, field)),
        Kind::Bin(op, a, b) if op == "==" => match (&a.kind, &b.kind) {
            (Kind::Path(p), Kind::Lit(Value::String(code))) if p == &[field] => Some(code),
            _ => None,
        },
        _ => None,
    }
}

fn paths(value: &Value) -> Option<Vec<&str>> {
    if let Some(s) = value.as_str() {
        return Some(vec![s]);
    }
    value
        .as_array()
        .filter(|a| (1..=3).contains(&a.len()))?
        .iter()
        .map(Value::as_str)
        .collect()
}

fn stored_path_field<'a>(c: &'a Value, e: &'a Value, path: &str) -> Option<&'a Value> {
    if let Some((link, f)) = path.split_once('.') {
        if f.contains('.') {
            return None;
        }
        let target = lookups::ref_target(e, link)?;
        c["entities"][target]["fields"].get(f)
    } else {
        field(e, path)
    }
}

/// Shared visibility decision for discovery, execution and the served contract.
pub(crate) fn visible(c: &Value, actor: &Actor, v: &Value) -> Option<BTreeSet<String>> {
    prepare(c, actor, v).map(|(_, _, hidden)| hidden)
}

type Prepared = (Vec<Measure>, Chart, BTreeSet<String>);

fn prepare(c: &Value, actor: &Actor, v: &Value) -> Option<Prepared> {
    let parsed = measures::parse(c, v, None).ok()?;
    let chart = Chart::parse(c, v, &parsed).ok()?;
    let hidden = visible_with(c, actor, v, &parsed, &chart)?;
    Some((parsed, chart, hidden))
}

fn visible_with(
    c: &Value,
    actor: &Actor,
    v: &Value,
    parsed: &[Measure],
    chart: &Chart,
) -> Option<BTreeSet<String>> {
    let e = c["entities"].get(v["on"].as_str()?)?;
    if !access::may_ever(c, e, actor, "read") {
        return None;
    }
    let hidden = access::discovery_hidden(c, e, actor);
    if v["where"]
        .as_str()
        .is_some_and(|s| access::expr_reveals(s, &hidden))
        || strings(v, "group_by")
            .iter()
            .any(|g| !readable_group(c, e, actor, &hidden, g))
        || strings(v, "filters").iter().any(|f| hidden.contains(*f))
        || v["date"].as_str().is_some_and(|f| hidden.contains(f))
    {
        return None;
    }
    if chart.layout == Layout::Calendar {
        return ["date", "end", "lane"]
            .iter()
            .all(|k| {
                v["calendar"][*k]
                    .as_str()
                    .is_none_or(|f| !hidden.contains(f))
            })
            .then(BTreeSet::new);
    }
    let mut measures: BTreeSet<_> = parsed
        .iter()
        .filter(|m| m.paths.iter().any(|path| hidden.contains(&path[0])))
        .map(|m| m.name.clone())
        .collect();
    measures::hide_parts(parsed, &mut measures);
    if actor.external.is_some() && measures.len() == parsed.len() {
        return None;
    }
    // Every summary has a limit, including the default of 100.
    if v["sort"]
        .as_str()
        .is_some_and(|s| measures.contains(s.strip_prefix('-').unwrap_or(s)))
    {
        return None;
    }
    chart.readable(&measures).then_some(measures)
}
pub(crate) fn readable_calendar(c: &Value, actor: &Actor, v: &Value) -> Value {
    calendar_fields(c, actor, v, false)
}

pub fn filter_contract(c: &Value, actor: &Actor, out: &mut Value) {
    if let Some(vs) = out.get_mut("views").and_then(Value::as_object_mut) {
        vs.retain(|_, v| {
            if v["layout"] == "dashboard" {
                let Some(filtered) = dashboard::visible(c, actor, v) else {
                    return false;
                };
                *v = filtered;
                return true;
            }
            let Some((_, chart, hidden)) = prepare(c, actor, v) else {
                return false;
            };
            if chart.layout == Layout::Calendar {
                v["calendar"] = readable_calendar(c, actor, v);
            } else if let Some(m) = v["measures"].as_object_mut() {
                m.retain(|k, _| !hidden.contains(k));
                if chart.show_is_filtered(&hidden) {
                    v["chart"]["show"] = json!(chart.shown(&hidden));
                }
            }
            true
        });
    }
}
pub fn list(c: &Value, actor: &Actor) -> Vec<Value> {
    c["views"].as_object().into_iter().flatten().filter_map(|(name, v)| {
        if v["layout"] == "dashboard" {
            let mut item = dashboard::visible(c, actor, v)?;
            item["name"] = json!(name);
            item["label"] = json!(v["label"].as_str().unwrap_or(name));
            return Some(item);
        }
        let (parsed, chart, hidden) = prepare(c, actor, v)?;
        let mut item = json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"], "on": v["on"], "date": v["date"], "filters": strings(v,"filters"), "group_by": strings(v,"group_by"), "measures": measures::meta(v, &parsed, &hidden, actor)});
        if chart.layout == Layout::Calendar {
            item["layout"] = json!("calendar");
            item["calendar"] = calendar_meta(c, actor, v, false);
            item["date"] = item["calendar"]["date"].clone();
        }
        chart.metadata(&mut item, &hidden);
        for key in ["period", "compare"] {
            if let Some(value) = v.get(key) {
                item[key] = value.clone();
            }
        }
        Some(item)
    }).collect()
}
fn bad(s: impl Into<String>) -> ApiErr {
    (400, "bad_request", s.into(), None)
}
fn scalar(v: &Value) -> Result<String, ApiErr> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(_) | Value::Number(_) | Value::Null => Ok(v.to_string()),
        _ => Err(bad("filter values must be scalars")),
    }
}
pub fn query_args(query: &str) -> Result<Value, ApiErr> {
    let mut args = json!({});
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if let Some(g) = k.strip_prefix("group.") {
            if args.get("group").is_none() {
                args["group"] = json!({});
            }
            args["group"][g] = match serde_json::from_str(&v) {
                Ok(Value::Number(_)) if buckets::parse(g).is_some() => json!(v),
                Ok(value) => value,
                Err(_) => json!(v),
            };
        } else {
            if k == "group" {
                return Err(bad("use group.<entry> for drill-down arguments"));
            }
            args[k.as_ref()] = json!(v);
        }
    }
    Ok(args)
}
type LinkedRows = BTreeMap<String, BTreeMap<String, LinkedRecord>>;

fn linked_rows(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    e: &Value,
    groups: &[&str],
    items: &[Value],
) -> Result<LinkedRows, ApiErr> {
    let mut fields = BTreeMap::<&str, BTreeSet<String>>::new();
    for g in groups {
        if let Some((link, f)) = g.split_once('.') {
            fields.entry(link).or_default().insert(f.into());
        }
    }
    let mut rows = LinkedRows::new();
    for (link, wanted) in fields {
        let target = lookups::ref_target(e, link).ok_or_else(|| unknown(link))?;
        let ids = items.iter().filter_map(|r| r[link].as_str());
        rows.insert(
            link.into(),
            link_rows(db, c, actor, target, wanted, None, ids)?,
        );
    }
    Ok(rows)
}

fn group_value(g: &str, row: &Value, linked: &LinkedRows) -> Value {
    let value = if let Some((link, f)) = g.split_once('.') {
        row[link]
            .as_str()
            .and_then(|id| linked.get(link)?.get(id)?.row.get(f))
    } else {
        row.get(g)
    };
    value.filter(|x| nonempty(x)).cloned().unwrap_or_default()
}

fn cmp(a: &Value, b: &Value, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a.is_null(), b.is_null()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let o = match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        _ => a
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| a.to_string())
            .cmp(
                &b.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| b.to_string()),
            ),
    };
    if desc {
        o.reverse()
    } else {
        o
    }
}

// Never include database text. It can contain stored values.
fn read_error() -> ApiErr {
    (
        500,
        "db_error",
        "the view could not be read".to_string(),
        None,
    )
}

fn missing_view() -> ApiErr {
    (404, "not_found", "no such view".into(), None)
}

pub fn run(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    args: &Value,
) -> Result<Value, ApiErr> {
    let v = c["views"].get(name).ok_or_else(missing_view)?;
    if v["layout"] == "dashboard" {
        let board = dashboard::visible(c, actor, v).ok_or_else(missing_view)?;
        return dashboard::run(db, c, actor, name, board, args);
    }
    let prepared = prepare(c, actor, v).ok_or_else(missing_view)?;
    run_prepared(db, c, actor, name, v, args, &prepared)
}

fn run_prepared(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    v: &Value,
    args: &Value,
    prepared: &Prepared,
) -> Result<Value, ApiErr> {
    let (parsed, chart, hidden) = prepared;
    let args = args
        .as_object()
        .ok_or_else(|| bad("arguments must be an object"))?;
    let period = periods::requested(v, args)?;
    if chart.layout == Layout::Calendar {
        return run_calendar(db, c, actor, name, v, args);
    }
    set_clock(c);
    let mut resolved;
    let args = if let Some(named) = period {
        resolved = args.clone();
        named.resolve(&mut resolved);
        &resolved
    } else {
        args
    };
    let filters = strings(v, "filters");
    let groups = strings(v, "group_by");
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    let mut applied = Map::new();
    for (k, val) in args {
        match k.as_str() {
            "group" => {}
            "period" if period.is_some() => {}
            "from" | "to" => {
                let date = v["date"]
                    .as_str()
                    .ok_or_else(|| bad(format!("{k}: this view has no date field")))?;
                let s = val
                    .as_str()
                    .ok_or_else(|| bad(format!("{k} must be a date or datetime")))?;
                if v.get("compare").is_none() {
                    query.append_pair(&format!("{date}.{k}"), s);
                }
            }
            _ if filters.contains(&k.as_str()) => {
                query.append_pair(k, &scalar(val)?);
                applied.insert(k.clone(), val.clone());
            }
            _ => return Err(bad(format!("unknown argument `{k}`"))),
        }
    }
    let drill = args
        .get("group")
        .map(|g| g.as_object().ok_or_else(|| bad("group must be an object")))
        .transpose()?;
    if let Some(g) = drill {
        if chart.layout != Layout::Table && g.contains_key("_other") {
            return Err(bad("an _other group cannot be opened"));
        }
        if g.len() != groups.len() || g.keys().any(|k| !groups.contains(&k.as_str())) {
            return Err(bad("group must name exactly the group_by entries"));
        }
    }
    execute(
        db,
        c,
        actor,
        name,
        v,
        hidden,
        parsed,
        chart,
        args,
        period,
        Value::Object(applied),
        query.finish(),
        drill,
        false,
    )
}

fn matches_where(expr: Option<&Expr>, e: &Value, row: &Value) -> bool {
    expr.is_none_or(|x| {
        basewright_expr::eval(x, &basewright_engine::bindings(e, row)).ok() == Some(json!(true))
    })
}

fn calendar_day(value: &Value, offset: i32) -> Option<String> {
    let date = value.as_str()?;
    if date.len() == 10 {
        Some(date.into())
    } else {
        basewright_expr::time::format_datetime(date, offset, "YYYY-MM-DD")
    }
}

struct LinkedRecord {
    row: Value,
    label: Option<String>,
}

fn link_rows<'a>(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    target: &str,
    mut fields: BTreeSet<String>,
    template: Option<&str>,
    ids: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, LinkedRecord>, ApiErr> {
    let t = &c["entities"][target];
    if !access::may_ever(c, t, actor, "read") {
        return Ok(BTreeMap::new());
    }
    if let Some(template) = template {
        fields.extend(labels::fields_of(template).into_iter().map(|path| {
            path.split_once('.')
                .map_or(path.as_str(), |(link, _)| link)
                .to_string()
        }));
    }
    let hidden = access::hidden(c, t, actor);
    fields.retain(|f| !hidden.contains(f));
    if fields.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<_> = ids
        .filter(|id| !id.trim().is_empty())
        .map(String::from)
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    let access_links = access::Links::new(db, c);
    let mut found = Vec::new();
    for chunk in ids.chunks(100) {
        let rows = access::read_ids(db, target, chunk).map_err(listing::scan_error)?;
        found.extend(access::readable(&access_links, t, actor, rows));
    }
    let names = template
        .map(|template| labels::item_names(db, c, t, actor, template, &found))
        .unwrap_or_else(|| vec![None; found.len()]);
    let grants = access::field_rules(c, t, actor, "read");
    if let Some(rules) = &grants {
        access_links.prefetch_field_rules(t, rules, &found);
    }
    for row in &mut found {
        if let Some(grants) = &grants {
            grants.project(&access_links, t, actor, row);
        }
        row.as_object_mut()
            .unwrap()
            .retain(|field, _| field == "id" || fields.contains(field));
    }
    Ok(found
        .into_iter()
        .zip(names)
        .filter_map(|(row, label)| {
            Some((row["id"].as_str()?.to_string(), LinkedRecord { row, label }))
        })
        .collect())
}

fn nonempty(value: &Value) -> bool {
    !value.is_null() && value != ""
}

pub const CANDIDATE_CAP: usize = 1_000_000;
pub const GROUP_CAP: usize = 50_000;

#[cfg(feature = "test-hooks")]
thread_local! {
    static CANDIDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(CANDIDATE_CAP) };
    static GROUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(GROUP_CAP) };
}
#[cfg(feature = "test-hooks")]
pub fn set_candidate_cap(cap: usize) {
    CANDIDATES.with(|v| v.set(cap));
}
#[cfg(feature = "test-hooks")]
pub fn set_group_cap(cap: usize) {
    GROUPS.with(|v| v.set(cap));
}

pub(crate) fn check_candidates(count: usize) -> Result<(), ApiErr> {
    #[cfg(feature = "test-hooks")]
    let limit = CANDIDATES.with(|v| v.get());
    #[cfg(not(feature = "test-hooks"))]
    let limit = CANDIDATE_CAP;
    if count > limit {
        let max = if limit == CANDIDATE_CAP {
            "1,000,000".into()
        } else {
            limit.to_string()
        };
        return Err((
            422,
            "too_many_records",
            format!("this view reads more than {max} records: narrow it with from/to"),
            None,
        ));
    }
    Ok(())
}

fn check_groups(count: usize) -> Result<(), ApiErr> {
    #[cfg(feature = "test-hooks")]
    let limit = GROUPS.with(|v| v.get());
    #[cfg(not(feature = "test-hooks"))]
    let limit = GROUP_CAP;
    if count > limit {
        let max = if limit == GROUP_CAP {
            "50,000".into()
        } else {
            limit.to_string()
        };
        return Err((
            422,
            "too_many_groups",
            format!("this view has more than {max} groups: group by fewer fields"),
            None,
        ));
    }
    Ok(())
}

#[derive(Default)]
struct Totals {
    rows: BTreeMap<String, Group>,
    unmatched: Vec<Group>,
    hidden: BTreeSet<String>,
    records: usize,
    best: Vec<Hit>,
    matches: usize,
}

struct Group {
    records: usize,
    row: Value,
    totals: Vec<measures::Total>,
    through_today: Option<Vec<measures::Total>>,
    previous: Option<Vec<measures::Total>>,
}

struct Hit {
    id: String,
    value: Value,
}

impl Totals {
    fn keep_matches(
        &mut self,
        db: &Connection,
        ent: &str,
        rows: &[Value],
        edef: &Value,
        field: &str,
        names: Option<&Value>,
        desc: bool,
    ) -> Result<(), ApiErr> {
        let value_cmp = field_cmp(edef, field);
        self.matches += rows.len();
        for row in rows {
            let value = if let Some(names) = names {
                listing::ref_name(names, &row[field])
                    .map(Value::String)
                    .unwrap_or_default()
            } else {
                row[field].clone()
            };
            self.best.push(Hit {
                id: row["id"].as_str().unwrap().into(),
                value,
            });
        }
        // Ask the database for the stable list order of just these candidates.
        // PostgreSQL's default collation can differ from the scan cursor's.
        let ids = serde_json::to_string(&self.best.iter().map(|hit| &hit.id).collect::<Vec<_>>())
            .unwrap();
        let ids_sql = if db.is_postgres() {
            "SELECT jsonb_array_elements_text(CAST(?1 AS TEXT)::jsonb)"
        } else {
            "SELECT value FROM json_each(?1)"
        };
        let sql = format!(
            r#"SELECT id FROM "{ent}" WHERE id IN ({ids_sql}) ORDER BY {}"#,
            db.order_tail()
        );
        let order = db
            .prepare(&sql)
            .map_err(listing::scan_error)?
            .query_map(params![ids], |r| r.get::<_, String>(0))
            .map_err(listing::scan_error)?
            .enumerate()
            .map(|(i, id)| id.map(|id| (id, i)))
            .collect::<Result<BTreeMap<_, _>, _>>()
            .map_err(listing::scan_error)?;
        self.best.sort_by(|a, b| {
            let tie = order[&a.id].cmp(&order[&b.id]);
            match (a.value.is_null(), b.value.is_null()) {
                (true, true) => return tie,
                (true, false) => return std::cmp::Ordering::Greater,
                (false, true) => return std::cmp::Ordering::Less,
                _ => {}
            }
            // Descending ref order reverses equal names too.
            let cmp = value_cmp(&a.value, &b.value);
            let cmp = if names.is_some() { cmp.then(tie) } else { cmp };
            (if desc { cmp.reverse() } else { cmp }).then(tie)
        });
        self.best.truncate(500);
        Ok(())
    }
}

fn unknown(f: &str) -> ApiErr {
    (
        400,
        "unknown_filter",
        format!("cannot filter on `{f}`: it is not a field"),
        Some(f.into()),
    )
}

/// Structured summaries share validation and execution with contract views.
pub fn summarize(db: &Connection, c: &Value, actor: &Actor, spec: &Value) -> Result<Value, ApiErr> {
    let obj = spec
        .as_object()
        .ok_or_else(|| bad("spec must be an object"))?;
    for k in obj.keys() {
        if !["entity", "filters", "group_by", "measures", "sort", "limit"].contains(&k.as_str()) {
            return Err(bad(format!("unknown argument `{k}`")));
        }
    }
    let ent = spec["entity"]
        .as_str()
        .ok_or_else(|| bad("entity is required"))?;
    let e = c["entities"]
        .get(ent)
        .filter(|e| access::may_ever(c, e, actor, "read"))
        .ok_or_else(|| (404, "not_found", "no such entity".into(), None))?;
    let hidden = access::discovery_hidden(c, e, actor);
    let mut v = json!({"on": ent});
    for k in ["group_by", "measures", "sort", "limit"] {
        if let Some(x) = spec.get(k) {
            v[k] = x.clone();
        }
    }
    for g in strings(&v, "group_by") {
        if !readable_group(c, e, actor, &hidden, g) {
            return Err(unknown_group(g));
        }
    }
    let parsed = measures::parse(c, &v, Some(&hidden))?;
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    let mut pins = BTreeSet::new();
    let empty = vec![];
    let filters = spec
        .get("filters")
        .map(|x| x.as_array().ok_or_else(|| bad("filters must be a list")))
        .transpose()?
        .unwrap_or(&empty);
    for filter in filters {
        let o = filter
            .as_object()
            .ok_or_else(|| bad("each filter must be an object"))?;
        if o.keys()
            .any(|k| !["field", "op", "value"].contains(&k.as_str()))
        {
            return Err(bad("filter accepts only field, op and value"));
        }
        let f = filter["field"]
            .as_str()
            .ok_or_else(|| bad("filter field is required"))?;
        if !own(e, f) || hidden.contains(f) {
            return Err(unknown(f));
        }
        // These names control listing rather than selecting a field.
        if ["q", "fields", "labels", "quick_total", "sort", "limit", "offset"].contains(&f) {
            return Err(bad("this field cannot be used as a list filter"));
        }
        let value = filter
            .get("value")
            .ok_or_else(|| bad("filter value is required"))?;
        let op = filter["op"].as_str().unwrap_or("");
        let (key, value) = match op {
            "eq" => {
                pins.insert(f.to_string());
                (
                    f.to_string(),
                    if value.is_null() {
                        String::new()
                    } else {
                        scalar(value)?
                    },
                )
            }
            "is_null" if value == true => (f.to_string(), String::new()),
            "from" | "to" => (format!("{f}.{op}"), scalar(value)?),
            "in" => {
                let values = value
                    .as_array()
                    .filter(|a| (1..=50).contains(&a.len()))
                    .ok_or_else(|| bad("in needs 1 to 50 scalars"))?;
                let values = values.iter().map(scalar).collect::<Result<Vec<_>, _>>()?;
                if values
                    .iter()
                    .any(|s| s.contains(',') || s.trim().is_empty())
                {
                    return Err(bad("in values must be non-empty and cannot contain commas"));
                }
                (format!("{f}.in"), values.join(","))
            }
            _ => return Err(bad("op must be eq, in, from, to, or is_null (value true)")),
        };
        query.append_pair(&key, &value);
    }
    let errors = check_view(c, "summarize", &v, &pins, &parsed, true);
    if !errors.is_empty() {
        // An invalid summary cannot select rows. Keep conditional field
        // names out of its validation errors just as in view discovery.
        let conditional = access::conditional_fields(c, e, actor);
        if let Some(entry) = strings(&v, "group_by")
            .into_iter()
            .find(|g| conditional.contains(group_field(g)))
        {
            return Err(unknown_group(entry));
        }
        return Err(bad(errors.join("; ")));
    }
    let query = query.finish();
    listing::parse(c, e, actor, &query)?;
    set_clock(c);
    execute(
        db,
        c,
        actor,
        "summarize",
        &v,
        &BTreeSet::new(),
        &parsed,
        &Chart::default(),
        &Map::new(),
        None,
        json!(filters),
        query,
        None,
        true,
    )
}

fn row_filter(base: &str, groups: &[&str], row: &Value) -> Result<String, ApiErr> {
    let mut query = url::form_urlencoded::Serializer::new(base.to_string());
    for g in groups {
        let f = group_field(g);
        let val = &row[*g];
        if val.is_null() || f == *g {
            query.append_pair(
                f,
                &if val.is_null() {
                    String::new()
                } else {
                    scalar(val)?
                },
            );
        } else {
            let date = val.as_str().ok_or_else(|| bad("invalid date bucket"))?;
            let (from, to) = buckets::parse(g)
                .and_then(|(b, _)| b.bounds(date))
                .ok_or_else(|| bad("invalid date bucket"))?;
            query.append_pair(&format!("{f}.from"), &from);
            query.append_pair(&format!("{f}.to"), &to);
        }
    }
    Ok(query.finish())
}

/// The structured API shape, shared by REST documentation and MCP discovery.
pub fn summarize_schema() -> Value {
    json!({"type":"object", "additionalProperties":false, "required":["entity","group_by","measures"], "properties": {
        "entity":{"type":"string"},
        "filters":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["field","op","value"],"properties":{
            "field":{"type":"string"},"op":{"enum":["eq","in","from","to","is_null"]},
            "value":{"oneOf":[{"type":["string","number","boolean","null"]},{"type":"array","minItems":1,"maxItems":50,"items":{"type":["string","number","boolean","null"]}}]}}}},
        "group_by":{"type":"array","items":{"type":"string"}},
        "measures":{"type":"object","minProperties":1,"additionalProperties":{"type":"string","pattern":"^(count\\(\\)|(sum|avg|min|max)\\([a-zA-Z_][a-zA-Z0-9_]*\\)|(ratio|percent)\\([a-z][a-z0-9_]*, *[a-z][a-z0-9_]*\\))$"}},
        "sort":{"type":"string"}, "limit":{"type":"integer","minimum":1,"maximum":1000}
    }})
}

/// Named-view arguments used by MCP and contract cases.
pub fn action_args(a: &Value) -> Result<Value, ApiErr> {
    let o = a
        .as_object()
        .ok_or_else(|| bad("view action must be an object"))?;
    if let Some(k) = o.keys().find(|k| {
        ![
            "name", "as", "from", "to", "period", "filters", "group", "offset",
        ]
        .contains(&k.as_str())
    }) {
        return Err(bad(format!("unknown argument `{k}`")));
    }
    let mut args = a.get("filters").cloned().unwrap_or_else(|| json!({}));
    let o = args
        .as_object_mut()
        .ok_or_else(|| bad("filters must be an object"))?;
    if o.keys()
        .any(|k| matches!(k.as_str(), "from" | "to" | "group" | "offset"))
    {
        return Err(bad("filters must contain only declared filter fields"));
    }
    if o.contains_key("period") && a.get("period").is_some() {
        return Err(bad("period was given twice"));
    }
    for k in ["from", "to", "period", "group", "offset"] {
        if let Some(v) = a.get(k) {
            o.insert(k.into(), v.clone());
        }
    }
    Ok(args)
}
