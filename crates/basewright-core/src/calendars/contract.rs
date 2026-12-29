use basewright_expr::{Expr, Kind};
use serde_json::Value;

const KEYS: &[&str] = &["calendar", "where", "keep_by_hand", "event"];
const EVENT: &[&str] = &["title", "date", "start_time", "end_time", "start", "end", "location", "show_as", "attendee"];

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 40 && name.as_bytes()[0].is_ascii_lowercase()
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(super) fn name(edef: &Value) -> Option<&str> {
    edef.pointer("/calendar_push/calendar")?.as_str()
}

pub(crate) fn expressions(edef: &Value) -> impl Iterator<Item = &str> {
    let push = &edef["calendar_push"];
    push["where"].as_str().into_iter().chain(push["event"].as_object().into_iter().flat_map(|m| m.values()).filter_map(Value::as_str))
}

pub(crate) fn check(contract: &Value) -> Vec<String> {
    let mut errors = vec![];
    for (ent, edef) in contract["entities"].as_object().into_iter().flatten() {
        let Some(push) = edef.get("calendar_push") else { continue };
        let at = format!("{ent}.calendar_push");
        let Some(map) = push.as_object() else {
            errors.push(format!("{at}: must be a map"));
            continue;
        };
        unknown(&mut errors, &at, map, KEYS);
        if !name(edef).is_some_and(valid_name) {
            errors.push(format!("{at}.calendar: use 1 to 40 lower-case letters, digits or underscores, starting with a letter"));
        }
        if edef.get("source").is_some() {
            errors.push(format!("{at}: cannot be used with source"));
        }
        if let Some(keep) = push.get("keep_by_hand") {
            if !keep.as_str().is_some_and(|field| edef["fields"][field]["type"] == "bool") {
                errors.push(format!("{at}.keep_by_hand: must name a stored bool field"));
            }
        }
        check_expr(&mut errors, contract, ent, edef, &format!("{at}.where"), "where", push.get("where"));
        let Some(event) = push["event"].as_object() else {
            errors.push(format!("{at}.event: must be a map"));
            continue;
        };
        let at = format!("{at}.event");
        unknown(&mut errors, &at, event, EVENT);
        let date = event.contains_key("date");
        let start = event.contains_key("start");
        let start_time = event.contains_key("start_time");
        let end_time = event.contains_key("end_time");
        if date == start || (date && event.contains_key("end")) || (!date && (start_time || end_time)) {
            errors.push(format!("{at}: give date with optional start_time and end_time, or start with optional end"));
        } else if start_time != end_time {
            errors.push(format!("{at}: give both start_time and end_time for a timed date"));
        }
        for key in EVENT {
            if *key == "title" || event.contains_key(*key) {
                check_expr(&mut errors, contract, ent, edef, &format!("{at}.{key}"), key, event.get(*key));
            }
        }
    }
    errors
}

fn unknown(errors: &mut Vec<String>, at: &str, map: &serde_json::Map<String, Value>, keys: &[&str]) {
    for key in map.keys().filter(|key| !keys.contains(&key.as_str())) {
        errors.push(format!("{at}: unknown key `{key}`"));
    }
}

fn check_expr(errors: &mut Vec<String>, contract: &Value, ent: &str, edef: &Value, at: &str, key: &str, value: Option<&Value>) {
    let Some(src) = value.and_then(Value::as_str) else {
        errors.push(format!("{at}: must be an expression"));
        return;
    };
    let problems = crate::changes::expr_errors(contract, at, ent, edef, src, &[]);
    if !problems.is_empty() {
        errors.extend(problems);
        return;
    }
    let Ok(expr) = basewright_expr::parse(src) else { return };
    let fits = |kind| match kind {
        "unknown" => true,
        "null" => matches!(key, "where" | "attendee" | "location"),
        "date" => key == "date" || matches!(key, "title" | "location"),
        "datetime" => matches!(key, "start" | "end" | "title" | "location"),
        "bool" => key == "where",
        "text" => key != "where",
        _ => false,
    };
    if types(contract, edef, &expr).into_iter().any(|kind| !fits(kind)) {
        let expected = match key {
            "where" => "a bool", "date" => "a date", "start" | "end" => "a datetime",
            _ => "text",
        };
        errors.push(format!("{at}: expression must return {expected}"));
    }
}

fn types(contract: &Value, edef: &Value, expr: &Expr) -> Vec<&'static str> {
    let kind = match &expr.kind {
        Kind::Lit(Value::String(_)) => "text",
        Kind::Lit(Value::Bool(_)) | Kind::Not(_) | Kind::In(..) => "bool",
        Kind::Lit(Value::Null) => "null",
        Kind::Lit(_) | Kind::Neg(_) | Kind::List(_) => "other",
        Kind::Path(p) => {
            let def = match p.as_slice() {
                [n] => edef["fields"].get(n).or_else(|| edef["computed"].get(n)),
                _ => crate::lookups::resolve(contract, edef, p).ok().map(|t| t.def),
            };
            match def.and_then(|d| d["type"].as_str()) {
                Some("date") => "date",
                Some("datetime") => "datetime",
                Some("bool") => "bool",
                Some("number" | "money" | "file") => "other",
                Some(_) if def.is_some_and(|d| d["multiple"] == true) => "other",
                Some(_) => "text",
                None => "unknown",
            }
        }
        Kind::Bin(op, ..) if matches!(op.as_str(), "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||") => "bool",
        Kind::Bin(op, ..) if op != "+" => "other",
        Kind::Call(name, args) => match name.as_str() {
            "if" => return args.iter().skip(1).flat_map(|e| types(contract, edef, e)).collect(),
            "coalesce" => return args.iter().flat_map(|e| types(contract, edef, e)).filter(|t| *t != "null").collect(),
            "today" | "date" => "date",
            "now" => "datetime",
            "starts_with" | "contains" | "matches" | "is_email" => "bool",
            "trim" | "lower" | "upper" | "domain" | "labelled" => "text",
            "abs" | "round" | "round_exact" | "len" | "days_between" | "working_days" | "hours_between" | "addresses" => "other",
            _ => "unknown",
        },
        Kind::Bin(..) => "unknown",
    };
    vec![kind]
}
