//! Named, access-checked summaries and calendars.
use crate::*;
use basewright_expr::{Expr, Kind};
use std::collections::{BTreeMap, BTreeSet};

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
    cap()
}
fn cap() -> usize {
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
fn call<'a>(s: &'a str, fun: &str) -> Option<&'a str> {
    s.strip_prefix(fun)?.strip_prefix('(')?.strip_suffix(')')
}
fn group_field(s: &str) -> &str {
    call(s, "month").or_else(|| call(s, "day")).unwrap_or(s)
}
fn valid_name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn pinned(e: &Expr, field: &str) -> bool {
    match &e.kind {
        Kind::Bin(op, a, b) if op == "&&" => pinned(a, field) || pinned(b, field),
        Kind::Bin(op, a, b) if op == "==" => {
            matches!((&a.kind, &b.kind), (Kind::Path(p), Kind::Lit(Value::String(_))) if p == &[field])
        }
        _ => false,
    }
}

pub fn check(c: &Value) -> Vec<String> {
    let mut errors = vec![];
    let Some(views) = c.get("views") else {
        return errors;
    };
    let Some(views) = views.as_object() else {
        return vec!["views: must be a map".into()];
    };
    for (name, v) in views {
        errors.extend(check_view(c, name, v, &BTreeSet::new()));
    }
    errors
}

fn check_view(c: &Value, name: &str, v: &Value, pins: &BTreeSet<String>) -> Vec<String> {
    let mut errors = vec![];
    let mut error = |s: String| errors.push(format!("views.{name}: {s}"));
    if !valid_name(name) {
        error("name must match [a-z][a-z0-9_]*".into());
    }
    let Some(obj) = v.as_object() else {
        error("must be a map".into());
        return errors;
    };
    for k in obj.keys() {
        if ![
            "label",
            "description",
            "on",
            "where",
            "date",
            "filters",
            "group_by",
            "measures",
            "sort",
            "limit",
            "layout",
            "calendar",
        ]
        .contains(&k.as_str())
        {
            error(format!("unknown key `{k}`"));
        }
    }
    for k in ["label", "description", "where", "date", "sort"] {
        if v.get(k).is_some_and(|x| !x.is_string()) {
            error(format!("{k} must be text"));
        }
    }
    let Some(e) = v["on"].as_str().and_then(|s| c["entities"].get(s)) else {
        error("on must name an entity".into());
        return errors;
    };
    let expr = v["where"]
        .as_str()
        .and_then(|s| match basewright_expr::parse(s) {
            Ok(x) => {
                for p in basewright_expr::paths(&x) {
                    if p.len() != 1 || !own(e, &p[0]) {
                        error(format!("where: `{}` is not an own field", p.join(".")));
                    }
                }
                Some(x)
            }
            Err(x) => {
                error(format!("where: {x}"));
                None
            }
        });
    for k in ["filters", "group_by"] {
        if v.get(k).is_some_and(|x| {
            x.as_array()
                .is_none_or(|a| a.iter().any(|x| !x.is_string()))
        }) {
            error(format!("{k} must be a list of fields"));
        }
    }
    let groups = strings(v, "group_by");
    for g in &groups {
        let f = group_field(g);
        if !own(e, f)
            || if f != *g {
                !matches!(typ(e, f), Some("date" | "datetime"))
            } else {
                typ(e, f) == Some("file")
            }
        {
            error(format!("group_by: `{g}` must be an own non-file field or month/date bucket of a date or datetime"));
        }
    }
    if let Some(f) = v["date"].as_str() {
        if !matches!(typ(e, f), Some("date" | "datetime")) {
            error(format!("date: `{f}` must be a date or datetime own field"));
        }
    }
    for f in strings(v, "filters") {
        if !e["fields"].get(f).is_some_and(|d| {
            matches!(
                d["type"].as_str(),
                Some("text" | "enum" | "ref" | "user" | "email" | "bool")
            )
        }) {
            error(format!(
                "filters: `{f}` must be a stored text, enum, ref, user, email or bool field"
            ));
        }
    }
    if let Some(layout) = v.get("layout") {
        if layout == "calendar" {
            check_calendar(c, e, v, &mut error);
        } else {
            error("layout must be calendar".into());
        }
        check_limit(v, &mut error);
        return errors;
    }
    if v.get("calendar").is_some() {
        error("calendar requires layout: calendar".into());
    }
    let measures = v["measures"].as_object();
    if measures.is_none_or(|m| m.is_empty()) {
        error("measures must contain at least one measure".into());
    }
    for (m, of) in measures.into_iter().flatten() {
        if !valid_name(m) {
            error(format!("measure `{m}` must match [a-z][a-z0-9_]*"));
        }
        let s = of.as_str().unwrap_or("");
        if s == "count()" {
            continue;
        }
        let Some(f) =
            call(s, "sum").filter(|f| own(e, f) && matches!(typ(e, f), Some("number" | "money")))
        else {
            error(format!(
                "{m}: must be count() or sum(f) of a number or money own field"
            ));
            continue;
        };
        if typ(e, f) == Some("money") {
            if let Some(currency) = field(e, f)
                .and_then(|d| d["currency"].as_str())
                .filter(|s| own(e, s))
            {
                if !groups.contains(&currency)
                    && !pins.contains(currency)
                    && !expr.as_ref().is_some_and(|x| pinned(x, currency))
                {
                    error(format!(
                        "{m} adds up {f} in different currencies: add {currency} to group_by"
                    ));
                }
            }
        }
    }
    if let Some(s) = v["sort"].as_str() {
        let s = s.strip_prefix('-').unwrap_or(s);
        if !groups.contains(&s) && !measures.is_some_and(|m| m.contains_key(s)) {
            error(format!("sort: `{s}` is not a group entry or measure name"));
        }
    }
    check_limit(v, &mut error);
    errors
}

fn check_limit(v: &Value, error: &mut impl FnMut(String)) {
    if v.get("limit")
        .is_some_and(|n| !n.as_u64().is_some_and(|n| (1..=1000).contains(&n)))
    {
        error("limit must be 1..1000".into());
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

fn calendar_path_field<'a>(c: &'a Value, e: &'a Value, path: &str) -> Option<&'a Value> {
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

fn check_calendar(c: &Value, e: &Value, v: &Value, error: &mut impl FnMut(String)) {
    if strings(v, "filters").contains(&"offset") {
        error("filters: offset is reserved for calendar paging".into());
    }
    for k in ["group_by", "measures", "sort"] {
        if v.get(k).is_some() {
            error(format!("{k} is not allowed for a calendar"));
        }
    }
    let cal = &v["calendar"];
    let Some(obj) = cal.as_object() else {
        error("layout: calendar requires a calendar map".into());
        return;
    };
    for k in obj.keys() {
        if !["date", "end", "lane", "colour_by", "label"].contains(&k.as_str()) {
            error(format!("calendar: unknown key `{k}`"));
        }
    }
    for k in ["date", "end"] {
        if (k == "date" || cal.get(k).is_some())
            && !cal[k]
                .as_str()
                .is_some_and(|f| own(e, f) && matches!(typ(e, f), Some("date" | "datetime")))
        {
            error(format!(
                "calendar.{k} must name an own date or datetime field"
            ));
        }
    }
    if v.get("date").is_some_and(|f| f != &cal["date"]) {
        error("date must equal calendar.date".into());
    }
    if cal.get("lane").is_some_and(|f| {
        !f.as_str()
            .and_then(|f| e["fields"].get(f))
            .is_some_and(|d| {
                matches!(
                    d["type"].as_str(),
                    Some("ref" | "enum" | "text" | "user" | "email" | "bool")
                )
            })
    }) {
        error("calendar.lane must name a stored ref, enum, text, user, email or bool field".into());
    }
    for k in ["colour_by", "label"] {
        let Some(value) = cal.get(k) else { continue };
        let Some(paths) = paths(value) else {
            error(format!(
                "calendar.{k} must be a path or a list of 1 to 3 paths"
            ));
            continue;
        };
        for path in paths {
            let linked = path.contains('.');
            let valid = if linked {
                calendar_path_field(c, e, path)
                    .is_some_and(|f| !matches!(f["type"].as_str(), Some("file" | "ref")))
            } else {
                own(e, path)
                    && match typ(e, path) {
                        Some("file") => false,
                        Some("ref") => k == "label" && lookups::ref_target(e, path).is_some(),
                        _ => true,
                    }
            };
            if !valid {
                error(format!("calendar.{k}: `{path}` must name an own non-file field or one link to a stored non-file, non-ref field{}", if k == "colour_by" { "; an own ref cannot supply a colour" } else { "" }));
            }
        }
    }
}

/// Shared visibility decision for discovery, execution and the served contract.
pub(crate) fn visible(c: &Value, actor: &Actor, v: &Value) -> Option<BTreeSet<String>> {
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
            .any(|g| hidden.contains(group_field(g)))
        || strings(v, "filters").iter().any(|f| hidden.contains(*f))
        || v["date"].as_str().is_some_and(|f| hidden.contains(f))
    {
        return None;
    }
    if v["layout"] == "calendar" {
        return ["date", "end", "lane"]
            .iter()
            .all(|k| {
                v["calendar"][*k]
                    .as_str()
                    .is_none_or(|f| !hidden.contains(f))
            })
            .then(BTreeSet::new);
    }
    let measures: BTreeSet<String> = v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, of)| {
            of.as_str()
                .and_then(|s| call(s, "sum"))
                .is_some_and(|f| hidden.contains(f))
        })
        .map(|(m, _)| m.clone())
        .collect();
    // Every summary has a limit, including the default of 100.
    if v["sort"]
        .as_str()
        .is_some_and(|s| measures.contains(s.strip_prefix('-').unwrap_or(s)))
    {
        return None;
    }
    Some(measures)
}
fn measure_meta(v: &Value, hidden: &BTreeSet<String>) -> Vec<Value> {
    v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(m, of)| {
            let mut x = json!({"name": m, "of": of});
            if hidden.contains(m) {
                x["hidden"] = json!(true);
            }
            x
        })
        .collect()
}

pub(crate) fn readable_calendar(c: &Value, actor: &Actor, v: &Value) -> Value {
    calendar_fields(c, actor, v, false)
}

fn calendar_fields(c: &Value, actor: &Actor, v: &Value, records: bool) -> Value {
    let e = &c["entities"][v["on"].as_str().unwrap()];
    let hidden = if records { access::possible_hidden(c, e, actor) } else { access::hidden(c, e, actor) };
    let readable = |path: &str| {
        let (own, linked) = path
            .split_once('.')
            .map_or((path, None), |(r, f)| (r, Some(f)));
        if hidden.contains(own) {
            return false;
        }
        let Some(target) = lookups::ref_target(e, own) else {
            return true;
        };
        let target = &c["entities"][target];
        access::may_ever(c, target, actor, "read")
            && match linked {
                Some(f) => !access::hidden(c, target, actor).contains(f),
                None => {
                    labels::template(target).is_none()
                        || if records { labels::item_template(c, target, actor).is_some() }
                            else { labels::template_for(c, target, actor).is_some() }
                }
            }
    };
    let mut cal = v["calendar"].as_object().unwrap().clone();
    for k in ["colour_by", "label"] {
        match cal.get_mut(k) {
            Some(Value::Array(a)) => {
                a.retain(|p| p.as_str().is_some_and(readable));
                if a.is_empty() {
                    cal.remove(k);
                }
            }
            Some(p) if !p.as_str().is_some_and(readable) => {
                cal.remove(k);
            }
            _ => {}
        }
    }
    Value::Object(cal)
}

fn calendar_meta(c: &Value, actor: &Actor, v: &Value, records: bool) -> Value {
    let mut cal = calendar_fields(c, actor, v, records);
    for k in ["colour_by", "label"] {
        if let Some(path) = cal[k].as_str() {
            cal[k] = json!([path]);
        }
    }
    cal
}

pub fn filter_contract(c: &Value, actor: &Actor, out: &mut Value) {
    if let Some(vs) = out.get_mut("views").and_then(Value::as_object_mut) {
        vs.retain(|_, v| {
            let Some(hidden) = visible(c, actor, v) else {
                return false;
            };
            if v["layout"] == "calendar" {
                v["calendar"] = readable_calendar(c, actor, v);
            } else if let Some(m) = v["measures"].as_object_mut() {
                m.retain(|k, _| !hidden.contains(k));
            }
            true
        });
    }
}
pub fn list(c: &Value, actor: &Actor) -> Vec<Value> {
    c["views"].as_object().into_iter().flatten().filter_map(|(name, v)| {
        let hidden = visible(c, actor, v)?;
        let mut item = json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"], "on": v["on"], "date": v["date"], "filters": strings(v,"filters"), "group_by": strings(v,"group_by"), "measures": measure_meta(v, &hidden)});
        if v["layout"] == "calendar" {
            item["layout"] = json!("calendar");
            item["calendar"] = calendar_meta(c, actor, v, false);
            item["date"] = item["calendar"]["date"].clone();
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
            args["group"][g] = serde_json::from_str(&v).unwrap_or_else(|_| json!(v));
        } else {
            if k == "group" {
                return Err(bad("use group.<entry> for drill-down arguments"));
            }
            args[k.as_ref()] = json!(v);
        }
    }
    Ok(args)
}
fn bucket(g: &str, row: &Value, e: &Value) -> Value {
    let f = group_field(g);
    if f == g {
        return if row[f] == "" {
            Value::Null
        } else {
            row[f].clone()
        };
    }
    let pattern = if g.starts_with("month(") {
        "YYYY-MM"
    } else {
        "YYYY-MM-DD"
    };
    basewright_expr::parse(&format!("date({f}, '{pattern}')"))
        .and_then(|x| basewright_expr::eval(&x, &basewright_engine::bindings(e, row)))
        .unwrap_or(Value::Null)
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

pub fn run(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    args: &Value,
) -> Result<Value, ApiErr> {
    let not_found = || (404, "not_found", "no such view".into(), None);
    let v = c["views"].get(name).ok_or_else(not_found)?;
    let hidden = visible(c, actor, v).ok_or_else(not_found)?;
    let args = args
        .as_object()
        .ok_or_else(|| bad("arguments must be an object"))?;
    if v["layout"] == "calendar" {
        return run_calendar(db, c, actor, name, v, args);
    }
    let filters = strings(v, "filters");
    let groups = strings(v, "group_by");
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    let mut applied = Map::new();
    for (k, val) in args {
        match k.as_str() {
            "group" => {}
            "from" | "to" => {
                let date = v["date"]
                    .as_str()
                    .ok_or_else(|| bad(format!("{k}: this view has no date field")))?;
                let s = val
                    .as_str()
                    .ok_or_else(|| bad(format!("{k} must be a date or datetime")))?;
                query.append_pair(&format!("{date}.{k}"), s);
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
        &hidden,
        args,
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

fn check_cap(total: usize) -> Result<(), ApiErr> {
    let cap = cap();
    if total > cap {
        let max = if cap == RECORD_CAP {
            "20,000".into()
        } else {
            cap.to_string()
        };
        return Err((
            422,
            "too_many_records",
            format!("this view reads {total} records, more than {max}: narrow it with from/to"),
            None,
        ));
    }
    Ok(())
}

pub(crate) fn calendar_date(value: &Value, key: &str) -> Result<i64, ApiErr> {
    use basewright_expr::time::days_from_civil;
    let date = value
        .as_str()
        .filter(|s| is_iso_date(s) && !s.starts_with("0000"))
        .ok_or_else(|| bad(format!("{key} must be a date (YYYY-MM-DD)")))?;
    Ok(days_from_civil(
        date[..4].parse().unwrap(),
        date[5..7].parse().unwrap(),
        date[8..].parse().unwrap(),
    ))
}

// REST query arguments arrive as text. MCP and contract cases use integers.
pub(crate) fn calendar_offset(value: &Value) -> Result<usize, ApiErr> {
    let n = match value {
        Value::String(s) if s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u64>().ok(),
        _ => value.as_u64(),
    };
    n.filter(|&n| n <= RECORD_CAP as u64)
        .map(|n| n as usize)
        .ok_or_else(|| bad(format!("offset must be an integer from 0 to {RECORD_CAP}")))
}

pub(crate) fn calendar_bounds(args: &Map<String, Value>) -> Result<Option<(i64, i64)>, ApiErr> {
    match (args.get("from"), args.get("to")) {
        (Some(from), Some(to)) => {
            let from = calendar_date(from, "from")?;
            let to = calendar_date(to, "to")?;
            if from > to {
                return Err(bad("from must be on or before to"));
            }
            Ok(Some((from, to)))
        }
        (None, None) => Ok(None),
        _ => Err(bad("a calendar needs both from and to, or neither")),
    }
}

fn calendar_range(args: &Map<String, Value>, millis: u64, offset: i32) -> Result<(i64, i64), ApiErr> {
    use basewright_expr::time::{civil_from_days, days_from_civil};
    if let Some(bounds) = calendar_bounds(args)? {
        return Ok(bounds);
    }
    let local_day = ((millis / 1000) as i64 + i64::from(offset) * 60).div_euclid(86_400);
    let (y, m, _) = civil_from_days(local_day);
    let next = if m == 12 {
        days_from_civil(y + 1, 1, 1)
    } else {
        days_from_civil(y, m + 1, 1)
    };
    Ok((days_from_civil(y, m, 1), next - 1))
}

fn calendar_day(value: &Value, offset: i32) -> Option<String> {
    let date = value.as_str()?;
    if date.len() == 10 {
        Some(date.into())
    } else {
        basewright_expr::time::format_datetime(date, offset, "YYYY-MM-DD")
    }
}

struct CalendarLink { row: Value, label: Option<String> }

fn calendar_link_rows<'a>(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    target: &str,
    mut fields: BTreeSet<String>,
    template: Option<&str>,
    ids: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, CalendarLink>, ApiErr> {
    let t = &c["entities"][target];
    if !access::may_ever(c, t, actor, "read") {
        return Ok(BTreeMap::new());
    }
    if let Some(template) = template {
        fields.extend(labels::fields_of(template).into_iter().map(|path| {
            path.split_once('.').map_or(path.as_str(), |(link, _)| link).to_string()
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
        let rows = access::read_ids(db, target, chunk).map_err(dberr)?;
        found.extend(access::readable(&access_links, t, actor, rows));
    }
    let names = template.map(|template| labels::item_names(db, c, t, actor, template, &found))
        .unwrap_or_else(|| vec![None; found.len()]);
    let grants = access::field_rules(c, t, actor, "read");
    for row in &mut found {
        if let Some(grants) = &grants { grants.project(&access_links, t, actor, row); }
        row.as_object_mut().unwrap().retain(|field, _| field == "id" || fields.contains(field));
    }
    Ok(found.into_iter().zip(names).filter_map(|(row, label)| {
        Some((row["id"].as_str()?.to_string(), CalendarLink { row, label }))
    }).collect())
}

fn nonempty(value: &Value) -> bool {
    !value.is_null() && value != ""
}

fn run_calendar(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    v: &Value,
    args: &Map<String, Value>,
) -> Result<Value, ApiErr> {
    use basewright_expr::time::civil_from_days;
    let ent = v["on"].as_str().unwrap();
    let e = &c["entities"][ent];
    let cal = calendar_meta(c, actor, v, true);
    let date = cal["date"].as_str().unwrap();
    let end = cal["end"].as_str();
    let lane = cal["lane"].as_str();
    let lane_target = lane.and_then(|f| lookups::ref_target(e, f));
    let colours_by = strings(&cal, "colour_by");
    let labels_by = strings(&cal, "label");
    let paths = || colours_by.iter().chain(&labels_by).copied();
    let expr = v["where"]
        .as_str()
        .and_then(|s| basewright_expr::parse(s).ok());
    let checked: Vec<_> = expr.as_ref().map(basewright_expr::paths).unwrap_or_default().into_iter()
        .chain(end.into_iter().chain(lane).map(|field| vec![field.to_owned()]))
        .filter(|path| access::path_has_field_grants(c, e, actor, path)).collect();
    let mut fields = BTreeSet::from(["id".to_string(), date.to_string()]);
    fields.extend(end.into_iter().chain(lane).map(String::from));
    fields.extend(paths().map(|p| p.split_once('.').map_or(p, |(r, _)| r).to_string()));
    if let Some(x) = &expr {
        fields.extend(basewright_expr::paths(x).into_iter().map(|p| p[0].clone()));
    }
    let mut base = url::form_urlencoded::Serializer::new(String::new());
    base.append_pair("fields", &fields.into_iter().collect::<Vec<_>>().join(","));
    base.append_pair("sort", "id");
    let filters = strings(v, "filters");
    let mut applied = Map::new();
    let mut page_offset = 0;
    for (k, val) in args {
        match k.as_str() {
            "from" | "to" => {}
            "offset" => page_offset = calendar_offset(val)?,
            "group" => return Err(bad("group is not allowed for a calendar")),
            _ if filters.contains(&k.as_str()) => {
                base.append_pair(k, &scalar(val)?);
                applied.insert(k.clone(), val.clone());
            }
            _ => return Err(bad(format!("unknown argument `{k}`"))),
        }
    }
    set_clock(c);
    let clock = basewright_engine::clock().unwrap();
    let millis = clock.now_ms as u64;
    let offset = clock.offset_min;
    let (first, last) = calendar_range(args, millis, offset)?;
    let day_string = |days| {
        let (y, m, d) = civil_from_days(days);
        format!("{y:04}-{m:02}-{d:02}")
    };
    let (from, to) = (day_string(first), day_string(last));
    let base = base.finish();
    let range_query = |a, from: &str, b, to: &str| {
        url::form_urlencoded::Serializer::new(base.clone())
            .append_pair(&format!("{a}.from"), from)
            .append_pair(&format!("{b}.to"), to)
            .finish()
    };
    let mut queries = vec![range_query(date, &from, date, &to)];
    if let Some(end) = end.filter(|_| civil_from_days(first - 1).0 >= 1) {
        queries.push(range_query(end, &from, date, &day_string(first - 1)));
    }
    let mut colours = vec![];
    for path in &colours_by {
        if let Some(f) = calendar_path_field(c, e, path).filter(|f| f["type"] == "enum") {
            for value in f["values"].as_array().into_iter().flatten() {
                colours.push(json!({"field": path, "value": value, "index": colours.len()}));
            }
        }
    }
    let limit = v["limit"].as_u64().unwrap_or(500) as usize;
    db.read_snapshot(|| {
        let mut total = 0;
        for query in &queries {
            let count = listing::list(db, c, actor, ent, e, &format!("{query}&limit=1"))?;
            total += count["total"].as_u64().unwrap_or(0) as usize;
        }
        check_cap(total)?;
        let mut items = vec![];
        let access_links = access::Links::new(db, c);
        for query in &queries {
            let mut data = listing::list(db, c, actor, ent, e, &format!("{query}&limit={RECORD_CAP}"))?;
            if let Value::Array(page) = data["items"].take() {
                access_links.prefetch_projection(ent, &page, &checked);
                items.extend(page.into_iter().filter(|r| {
                    checked.iter().all(|path| access::projected_path_visible(&access_links, ent, e, actor, r, path))
                        && matches_where(expr.as_ref(), e, r)
                }));
            }
        }
        // Lane labels break sort ties, so resolve these before choosing the page.
        let mut lane_labels = BTreeMap::new();
        if let Some((lane, target)) = lane.zip(lane_target) {
            if let Some(t) = labels::item_template(c, &c["entities"][target], actor) {
                let ids = items.iter().filter_map(|r| r[lane].as_str());
                let linked = calendar_link_rows(db, c, actor, target, BTreeSet::new(), Some(&t), ids)?;
                lane_labels.extend(linked.into_iter().filter_map(|(id, r)| Some((id, r.label?))));
            }
        }
        let mut rows: Vec<_> = items.into_iter().filter_map(|r| {
            let day = calendar_day(&r[date], offset)?;
            let end_value = end.map_or(&Value::Null, |f| &r[f]);
            let end_day = calendar_day(end_value, offset).filter(|d| {
                let (start, end) = (r[date].as_str().unwrap(), end_value.as_str().unwrap());
                // Whole days are inclusive. Within a day, compare the instants when both have times.
                d >= &day && (d != &day || start.len() == 10 || end.len() == 10
                    || start.trim_end_matches('Z') <= end.trim_end_matches('Z'))
            });
            let end_value = if end_day.is_some() { end_value } else { &Value::Null };
            let lane_value = lane.and_then(|f| r.get(f)).filter(|val| nonempty(val)).unwrap_or(&Value::Null);
            let lane_label = if lane_target.is_some() {
                json!(lane_value.as_str().and_then(|id| lane_labels.get(id)))
            } else {
                lane_value.clone()
            };
            let out = json!({"id": r["id"], "date": r[date], "end": end_value, "day": day,
                "end_day": end_day.as_ref().unwrap_or(&day), "lane": lane_value, "lane_label": lane_label});
            Some((r, out))
        }).collect();
        rows.sort_by(|(_, a), (_, b)| ["date", "end", "lane_label", "id"].iter()
            .map(|k| cmp(&a[*k], &b[*k], false)).find(|o| !o.is_eq()).unwrap_or(std::cmp::Ordering::Equal));
        // Page the combined, visible result, never the individual start/overlap queries.
        let records = rows.len();
        let rows: Vec<_> = rows.into_iter().skip(page_offset).take(limit).collect();
        let next = page_offset + rows.len();

        let links: BTreeSet<_> = paths().filter_map(|p| {
            p.split_once('.').map(|(r, _)| r).or_else(|| lookups::ref_target(e, p).map(|_| p))
        }).collect();
        let mut linked = BTreeMap::new();
        for link in links {
            let target = lookups::ref_target(e, link).unwrap();
            let template = if Some(link) != lane && labels_by.contains(&link) {
                labels::item_template(c, &c["entities"][target], actor)
            } else { None };
            let fields = paths().filter_map(|p| {
                let (r, f) = p.split_once('.')?;
                (r == link).then(|| f.to_string())
            }).collect();
            let ids = rows.iter().filter_map(|(r, _)| r[link].as_str());
            let values = calendar_link_rows(db, c, actor, target, fields, template.as_deref(), ids)?;
            linked.insert(link, (template, values));
        }
        let rows: Vec<_> = rows.into_iter().map(|(r, mut out)| {
            let value = |path: &str| {
                if let Some((link, f)) = path.split_once('.') {
                    r[link].as_str().and_then(|id| linked[link].1.get(id)).map_or(Value::Null, |r| r.row[f].clone())
                } else if let Some((_, rows)) = linked.get(path) {
                    if Some(path) == lane {
                        return out["lane_label"].clone();
                    }
                    json!(r[path].as_str().and_then(|id| rows.get(id)?.label.as_deref()))
                } else {
                    r[path].clone()
                }
            };
            let choose = |paths: &[&str]| paths.iter().find_map(|p| {
                let v = value(p);
                nonempty(&v).then(|| (v, json!(p)))
            }).unwrap_or_default();
            let (colour, colour_field) = choose(&colours_by);
            let (label, label_field) = choose(&labels_by);
            out["colour"] = colour;
            out["colour_field"] = colour_field;
            out["label"] = label;
            out["label_field"] = label_field;
            out
        }).collect();
        let static_calendar = calendar_meta(c, actor, v, false);
        let mut calendar = cal.clone();
        for (setting, used) in [("label", "label_field"), ("colour_by", "colour_field")] {
            if let Some(paths) = calendar.get_mut(setting).and_then(Value::as_array_mut) {
                paths.retain(|path| static_calendar[setting].as_array().is_some_and(|known| known.contains(path))
                    || rows.iter().any(|row| row[used] == *path));
                if paths.is_empty() { calendar.as_object_mut().unwrap().remove(setting); }
            }
        }
        let mut page = json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"],
            "on": ent, "where": v["where"], "layout": "calendar", "date": {"field": date, "from": from, "to": to},
            "calendar": calendar, "filters_applied": applied, "timezone": c["app"]["timezone"].as_str().unwrap_or("+00:00"),
            "as_of": iso(millis), "rows": rows, "colours": colours, "records": records, "limit": limit,
            "offset": page_offset, "truncated": next < records});
        if next < records {
            page["next_offset"] = json!(next);
        }
        Ok(page)
    }).map_err(|_| (500, "db_error", "the view could not be read".to_string(), None))?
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
        let max = if limit == CANDIDATE_CAP { "1,000,000".into() } else { limit.to_string() };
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
        let max = if limit == GROUP_CAP { "50,000".into() } else { limit.to_string() };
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
    hidden: BTreeSet<String>,
    records: usize,
    best: Vec<Hit>,
    matches: usize,
}

struct Group {
    row: Value,
    sums: Vec<i64>,
    empty: Vec<usize>,
}

impl Group {
    fn new(row: Value, width: usize) -> Self {
        Self { row, sums: vec![0; width], empty: vec![0; width] }
    }

    fn add(&mut self, row: &Value, measures: &[(&str, Option<&str>)]) {
        for (i, (_, field)) in measures.iter().enumerate() {
            match field {
                None => self.sums[i] += 1,
                Some(field) => match row[*field].as_f64() {
                    Some(n) => self.sums[i] = self.sums[i].saturating_add((n * 100.0).round() as i64),
                    None => self.empty[i] += 1,
                },
            }
        }
    }

    fn finish(mut self, measures: &[(&str, Option<&str>)], hidden: &BTreeSet<String>) -> Value {
        for (i, (name, field)) in measures.iter().enumerate() {
            if hidden.contains(*name) {
                continue;
            }
            self.row[*name] =
                if field.is_none() { json!(self.sums[i]) } else { json!(self.sums[i] as f64 / 100.0) };
            self.row[format!("{name}_empty")] = json!(self.empty[i]);
        }
        self.row
    }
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
        field: &str,
        names: Option<&Value>,
        desc: bool,
    ) -> Result<(), ApiErr> {
        self.matches += rows.len();
        for row in rows {
            let value = if let Some(names) = names {
                listing::ref_name(names, &row[field]).map(Value::String).unwrap_or_default()
            } else {
                row[field].clone()
            };
            self.best.push(Hit { id: row["id"].as_str().unwrap().into(), value });
        }
        // Ask the database for the stable list order of just these candidates.
        // PostgreSQL's default collation can differ from the scan cursor's.
        let ids = serde_json::to_string(&self.best.iter().map(|hit| &hit.id).collect::<Vec<_>>()).unwrap();
        let ids_sql = if db.is_postgres() {
            "SELECT jsonb_array_elements_text(CAST(?1 AS TEXT)::jsonb)"
        } else {
            "SELECT value FROM json_each(?1)"
        };
        let sql = format!(r#"SELECT id FROM "{ent}" WHERE id IN ({ids_sql}) ORDER BY {}"#, db.order_tail());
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

#[allow(clippy::too_many_arguments)]
fn execute(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    v: &Value,
    hidden: &BTreeSet<String>,
    args: &Map<String, Value>,
    applied: Value,
    base_query: String,
    drill: Option<&Map<String, Value>>,
    list_filters: bool,
) -> Result<Value, ApiErr> {
    let ent = v["on"].as_str().unwrap();
    let e = &c["entities"][ent];
    let groups = strings(v, "group_by");
    let mut query = url::form_urlencoded::Serializer::new(base_query.clone());
    let expr = v["where"]
        .as_str()
        .and_then(|s| basewright_expr::parse(s).ok());
    let mut fields: BTreeSet<String> = groups.iter().map(|g| group_field(g).to_string()).collect();
    fields.insert("id".into());
    if let Some(x) = &expr {
        fields.extend(basewright_expr::paths(x).into_iter().map(|p| p[0].clone()));
    }
    if let Some(f) = v["date"].as_str() {
        fields.insert(f.into());
    }
    let measures: Vec<_> = v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(m, _)| !hidden.contains(*m))
        .map(|(m, of)| (m.as_str(), of.as_str().and_then(|s| call(s, "sum"))))
        .collect();
    for (_, f) in &measures {
        if let Some(f) = f {
            fields.insert((*f).into());
        }
    }
    query.append_pair("fields", &fields.into_iter().collect::<Vec<_>>().join(","));
    let query = query.finish();
    set_clock(c);
    db.read_snapshot(|| {
        let mut candidates = 0;
        let dynamic = |path: &Vec<String>| access::path_has_field_grants(c, e, actor, path);
        let where_paths: Vec<_> = expr.as_ref().map(basewright_expr::paths).unwrap_or_default()
            .into_iter().filter(dynamic).collect();
        let group_paths: Vec<_> = groups.iter().map(|group| vec![group_field(group).to_owned()])
            .filter(dynamic).collect();
        let measure_paths: Vec<_> = measures.iter().filter_map(|(measure, field)|
            field.map(|f| (*measure, vec![f.to_owned()]))).filter(|(_, path)| dynamic(path)).collect();
        let checked: Vec<_> = where_paths.iter().chain(&group_paths).chain(measure_paths.iter().map(|(_, path)| path))
            .cloned().collect();
        let visit = |totals: &mut Totals, items: Vec<Value>, sort: Option<&(String, bool)>| {
            let links = access::Links::new(db, c);
            let mut selected = Vec::new();
            links.prefetch_projection(ent, &items, &checked);
            for item in items {
                let row = &item;
                let visible = |path: &[String]| access::projected_path_visible(&links, ent, e, actor, row, path);
                if where_paths.iter().any(|path| !visible(path)) || !matches_where(expr.as_ref(), e, row) {
                    continue;
                }
                if let Some(path) = group_paths.iter().find(|path| !visible(path)) {
                    if name == "summarize" {
                        let field = &path[0];
                        return Err((
                            400,
                            "unknown_filter",
                            format!("cannot filter on `{field}`: it is not a field"),
                            Some(field.clone()),
                        ));
                    }
                    continue;
                }
                for (measure, path) in &measure_paths {
                    if !visible(path) {
                        totals.hidden.insert((*measure).into());
                    }
                }
                let keys: Vec<Value> = groups.iter().map(|g| bucket(g, row, e)).collect();
                if let Some(g) = drill {
                    if groups.iter().zip(&keys).all(|(k, val)| &g[*k] == val) {
                        selected.push(item);
                    }
                    continue;
                }
                totals.records += 1;
                let key = serde_json::to_string(&keys).unwrap();
                let next = totals.rows.len() + 1;
                let group = match totals.rows.entry(key) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        check_groups(next)?;
                        let mut out = json!({});
                        for (g, val) in groups.iter().zip(keys) {
                            out[*g] = val;
                        }
                        entry.insert(Group::new(out, measures.len()))
                    }
                };
                group.add(row, &measures);
            }
            if let Some((field, desc)) = sort {
                if selected.is_empty() {
                    return Ok(());
                }
                let names = (typ(e, field) == Some("ref"))
                    .then(|| listing::sort_names(db, c, actor, ent, &selected, field));
                totals.keep_matches(db, ent, &selected, field, names.as_ref(), *desc)?;
            }
            Ok(())
        };
        let mut totals = listing::scan(db, c, actor, ent, &query, drill.is_some(), &mut candidates, visit)?;
        if drill.is_some() {
            let ids: Vec<_> = totals.best.into_iter().map(|hit| hit.id).collect();
            return Ok(json!({"records": ids, "truncated": totals.matches > 500}));
        }
        let records = totals.records;
        let mut rows = totals.rows;
        if groups.is_empty() && rows.is_empty() {
            rows.insert("[]".into(), Group::new(json!({}), measures.len()));
        }
        totals.hidden.extend(hidden.iter().cloned());
        let hidden = totals.hidden;
        let mut rows: Vec<Value> = rows.into_values().map(|group| group.finish(&measures, &hidden)).collect();
        rows.sort_by(|a, b| {
            if let Some(s) = v["sort"].as_str() { let k = s.strip_prefix('-').unwrap_or(s); let o = cmp(&a[k], &b[k], s.starts_with('-')); if !o.is_eq() { return o; } }
            groups.iter().map(|g| cmp(&a[*g], &b[*g], false)).find(|o| !o.is_eq()).unwrap_or(std::cmp::Ordering::Equal)
        });
        if list_filters {
            for row in &mut rows {
                row["list_filter"] = json!(row_filter(&base_query, &groups, row)?);
            }
        }
        let groups_total = rows.len();
        let limit = v["limit"].as_u64().unwrap_or(100) as usize;
        rows.truncate(limit);
        let refs: BTreeSet<_> =
            groups.iter().filter(|g| typ(e, g) == Some("ref")).map(|g| g.to_string()).collect();
        if !refs.is_empty() {
            let names = labels::for_items(db, c, actor, ent, e, &rows, Some(&refs));
            for row in &mut rows {
                for field in &refs {
                    let target = e["fields"][field]["entity"].as_str().unwrap();
                    let key = format!("{field}_label");
                    if row.get(&key).is_some() {
                        continue;
                    }
                    if let Some(label) = row[field].as_str().and_then(|id| names[target].get(id)) {
                        row[key] = label.clone();
                    }
                }
            }
        }
        Ok(json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"], "on": ent, "where": v["where"], "date": v["date"].as_str().map(|f| json!({"field": f, "from": args.get("from"), "to": args.get("to")})), "filters_applied": applied, "timezone": c["app"].get("timezone").unwrap_or(&json!("+00:00")), "as_of": now(), "group_by": groups, "measures": measure_meta(v, &hidden), "rows": rows, "records": records, "groups_total": groups_total, "truncated": groups_total > limit}))
    }).map_err(|_| (500, "db_error", "the view could not be read".to_string(), None))?
    // no database text: it can contain stored data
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
    let readable = |f: &str| -> Result<(), ApiErr> {
        if !own(e, f) || hidden.contains(f) {
            Err((
                400,
                "unknown_filter",
                format!("cannot filter on `{f}`: it is not a field"),
                Some(f.into()),
            ))
        } else {
            Ok(())
        }
    };
    let mut v = json!({"on": ent});
    for k in ["group_by", "measures", "sort", "limit"] {
        if let Some(x) = spec.get(k) {
            v[k] = x.clone();
        }
    }
    for g in strings(&v, "group_by") {
        readable(group_field(g))?;
    }
    for of in v["measures"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, of)| of)
    {
        if let Some(f) = of.as_str().and_then(|s| call(s, "sum")) {
            readable(f)?;
        }
    }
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
        readable(f)?;
        // These names control listing rather than selecting a field.
        if ["q", "fields", "labels", "sort", "limit", "offset"].contains(&f) {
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
    let errors = check_view(c, "summarize", &v, &pins);
    if !errors.is_empty() {
        // An invalid summary cannot select rows. Keep conditional field
        // names out of its validation errors just as in view discovery.
        let conditional = access::conditional_fields(c, e, actor);
        if let Some(field) = strings(&v, "group_by").into_iter().map(group_field).find(|f| conditional.contains(*f)) {
            return Err((400, "unknown_filter", format!("cannot filter on `{field}`: it is not a field"), Some(field.into())));
        }
        return Err(bad(errors.join("; ")));
    }
    let query = query.finish();
    listing::parse(c, e, actor, &query)?;
    execute(
        db,
        c,
        actor,
        "summarize",
        &v,
        &BTreeSet::new(),
        &Map::new(),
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
            let (from, to) = if g.starts_with("month(") {
                let (year, month) = date
                    .split_once('-')
                    .ok_or_else(|| bad("invalid month bucket"))?;
                let y: i64 = year.parse().map_err(|_| bad("invalid year"))?;
                let m: i64 = month.parse().map_err(|_| bad("invalid month"))?;
                let next = basewright_expr::time::days_from_civil(
                    if m == 12 { y + 1 } else { y },
                    if m == 12 { 1 } else { m + 1 },
                    1,
                );
                let (_, _, last) = basewright_expr::time::civil_from_days(next - 1);
                (format!("{date}-01"), format!("{date}-{last:02}"))
            } else {
                (date.into(), date.into())
            };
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
        "measures":{"type":"object","minProperties":1,"additionalProperties":{"type":"string","pattern":"^(count\\(\\)|sum\\([a-zA-Z_][a-zA-Z0-9_]*\\))$"}},
        "sort":{"type":"string"}, "limit":{"type":"integer","minimum":1,"maximum":1000}
    }})
}

/// Named-view arguments used by MCP and contract cases.
pub fn action_args(a: &Value) -> Result<Value, ApiErr> {
    let o = a
        .as_object()
        .ok_or_else(|| bad("view action must be an object"))?;
    if let Some(k) = o
        .keys()
        .find(|k| !["name", "as", "from", "to", "filters", "group", "offset"].contains(&k.as_str()))
    {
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
    for k in ["from", "to", "group", "offset"] {
        if let Some(v) = a.get(k) {
            o.insert(k.into(), v.clone());
        }
    }
    Ok(args)
}
