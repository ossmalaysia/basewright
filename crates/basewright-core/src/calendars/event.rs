use crate::{access, auth::Actor, lookups::Loader, work_out, Connection};
use basewright_expr::{eval, normalize_datetime, parse, time::days_from_civil, Clock};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const MINUTE: i64 = 60_000;
pub(super) const DAY: i64 = 24 * 60 * MINUTE;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShowAs { Free, Tentative, Busy, OutOfOffice, WorkingElsewhere, Unknown }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub title: String,
    /// UTC instants, in Unix milliseconds. All-day dates span a UTC midnight
    /// to the next midnight. Wall-clock times use the workspace's offset.
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub location: Option<String>,
    pub show_as: ShowAs,
    pub attendee: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Desired {
    Keep,
    Remove,
    Ended,
    Invalid(String),
    Event(Event),
}

/// An event or its status can reveal any input used to select or build it.
pub(super) fn visible(links: &access::Links, actor: &Actor, ent: &str, id: &str) -> bool {
    if actor.all_data { return true; }
    let Some(edef) = links.contract["entities"].get(ent) else {
        return !access::has_field_grants(links.contract, actor);
    };
    let limited = access::field_rules(links.contract, edef, actor, "read").is_some()
        || super::expressions(edef).any(|src| parse(src).is_ok_and(|expr|
            basewright_expr::paths(&expr).iter().any(|path|
                access::path_has_field_grants(links.contract, edef, actor, path))));
    if !limited { return true; }
    let Ok(Some(row)) = links.get(ent, id) else { return false };
    access::can_with(links, edef, actor, "read", &row)
        && super::expressions(edef).all(|src| access::expression_visible(links, edef, actor, &row, src))
        && edef["calendar_push"]["keep_by_hand"].as_str().is_none_or(|field|
            access::field_visible(links, edef, actor, &row, field))
}

pub(super) fn desired(db: &Connection, contract: &Value, ent: &str, calendar: &str, rec: Option<Value>, address: Option<&str>, now: i64) -> Desired {
    let edef = &contract["entities"][ent];
    let Some(name) = super::contract::name(edef) else { return Desired::Keep };
    if name != calendar { return Desired::Keep; }
    let Some(mut rec) = rec else { return Desired::Remove };
    let push = &edef["calendar_push"];
    if push["keep_by_hand"].as_str().is_some_and(|key| rec[key] == true) {
        return Desired::Keep;
    }
    let old = basewright_engine::clock();
    let clock = Clock { now_ms: now, offset_min: crate::timezone_offset(contract).unwrap_or_default() };
    basewright_engine::set_clock(Some(clock));
    let id = rec["id"].as_str().map(str::to_string);
    let loader = Loader::new(db, contract);
    work_out(&loader, ent, edef, id.as_deref(), &mut rec);
    loader.attach_for_all(ent, edef, &mut rec, 0, &super::expressions(edef).collect::<Vec<_>>());
    let bindings = basewright_engine::bindings(edef, &rec);
    basewright_engine::set_clock(old);
    let get = |value: &Value, field| -> Result<Value, String> {
        let src = value[field].as_str().ok_or_else(|| format!("Missing calendar expression for {field}"))?;
        parse(src).and_then(|e| eval(&e, &bindings)).map_err(|_| format!("Could not work out calendar {field}"))
    };
    let result = (|| {
        match get(push, "where")? {
            Value::Bool(true) => {},
            Value::Bool(false) | Value::Null => return Ok(Desired::Remove),
            _ => return Err("Calendar where must be true or false".into()),
        }
        let event = &push["event"];
        let get = |key| get(event, key);
        let text = |key| get(key)?.as_str().map(str::to_string).ok_or_else(|| format!("Calendar {key} must be text"));
        let (start, end, all_day) = if event.get("date").is_some() {
            let day = text("date")?;
            if day.len() != 10 || normalize_datetime(&format!("{day}T00:00:00Z")).is_none() {
                return Err("Calendar date must be YYYY-MM-DD".into());
            }
            let midnight = millis(&format!("{day}T00:00:00Z")).unwrap();
            if event.get("start_time").is_none() {
                (midnight, midnight + DAY, true)
            } else {
                let wall_time = |key| -> Result<i64, String> {
                    let value = text(key)?;
                    let time = value.as_bytes();
                    if time.len() != 5 || time[2] != b':' || !time[..2].iter().chain(&time[3..]).all(u8::is_ascii_digit) {
                        return Err(format!("Calendar {key} must be HH:MM"));
                    }
                    millis(&format!("{day}T{value}:00Z")).map(|n| n - i64::from(clock.offset_min) * MINUTE)
                        .ok_or_else(|| format!("Calendar {key} must be HH:MM"))
                };
                (wall_time("start_time")?, wall_time("end_time")?, false)
            }
        } else {
            let datetime = |key| millis(&text(key)?).ok_or_else(|| format!("Calendar {key} must be a datetime with a time zone"));
            let start = datetime("start")?;
            let end = if event.get("end").is_some() { datetime("end")? } else { start + 30 * MINUTE };
            (start, end, false)
        };
        if end <= start {
            return Err("Calendar end must be after its start".into());
        }
        if end <= now {
            return Ok(Desired::Ended);
        }
        let optional = |key| match event.get(key) {
            None => Ok(None),
            Some(_) => match get(key)? {
                Value::Null => Ok(None),
                Value::String(text) if text.trim().is_empty() => Ok(None),
                Value::String(text) => Ok(Some(text)),
                _ => Err(format!("Calendar {key} must be text or null")),
            }
        };
        let title = text("title")?;
        if title.trim().is_empty() {
            return Err("Calendar title must not be empty".into());
        }
        let show_as = match if event.get("show_as").is_some() { text("show_as")? } else { "busy".into() }.as_str() {
            "free" => ShowAs::Free,
            "tentative" => ShowAs::Tentative,
            "busy" => ShowAs::Busy,
            _ => return Err("Calendar show_as must be free, tentative or busy".into()),
        };
        let attendee = optional("attendee")?.map(|a| a.trim().to_ascii_lowercase());
        if attendee.as_ref().is_some_and(|a| !crate::is_email(a) || a.chars().any(char::is_control) || basewright_expr::address(a).as_deref() != Some(a)) {
            return Err("Calendar attendee must be one email address".into());
        }
        let attendee = attendee.filter(|a| !address.is_some_and(|b| a.eq_ignore_ascii_case(b)));
        Ok(Desired::Event(Event { title, start, end, all_day, location: optional("location")?, show_as, attendee }))
    })();
    result.unwrap_or_else(Desired::Invalid)
}

fn millis(value: &str) -> Option<i64> {
    let time = normalize_datetime(value)?;
    let n = |range: std::ops::Range<usize>| time[range].parse::<i64>().unwrap();
    Some(days_from_civil(n(0..4), n(5..7), n(8..10)) * DAY + n(11..13) * 60 * MINUTE + n(14..16) * MINUTE + n(17..19) * 1000)
}
