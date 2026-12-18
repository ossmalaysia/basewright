//! Entity-wide range exclusions. Like a unique key, an occupied range counts
//! even if the caller cannot see its record. Never include that record in errors.
use crate::{db::Param, dberr, params, ApiErr, Connection};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule<'a> {
    start: &'a str,
    end: &'a str,
    #[serde(default)]
    group_by: Vec<&'a str>,
    states: Option<Vec<&'a str>>,
    slot: Option<Slot<'a>>,
    message: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot<'a> {
    field: &'a str,
    all: &'a str,
}

pub(super) fn check(name: &str, def: &Value) -> Vec<String> {
    let Some(raw) = def.get("no_overlap") else { return vec![] };
    let Some(list) = raw.as_array().filter(|a| !a.is_empty()) else {
        return vec![format!("{name}.no_overlap: supply a list of rules with start and end fields")];
    };
    let mut errors = vec![];
    if def.get("source").is_some() {
        errors.push(format!("{name}.no_overlap: connector-managed records cannot reserve ranges"));
    }
    for (i, value) in list.iter().enumerate() {
        let mut error = |s: &str| errors.push(format!("{name}.no_overlap[{i}]: {s}"));
        let rule = match Rule::deserialize(value) {
            Ok(r) if value.is_object() && value.get("slot").is_none_or(Value::is_object) => r,
            Ok(_) => { error("each rule and its optional slot must be maps"); continue; }
            Err(e) => { error(&e.to_string()); continue; }
        };
        let fields = &def["fields"];
        let kind = &fields[rule.start]["type"];
        if !matches!(kind.as_str(), Some("date" | "datetime")) || &fields[rule.end]["type"] != kind {
            error("start and end must name stored fields of the same type, date or datetime");
        }
        let mut seen = BTreeSet::new();
        for field in rule.group_by {
            if !seen.insert(field) || !matches!(fields[field]["type"].as_str(), Some("ref" | "text" | "user" | "enum" | "email" | "phone" | "url")) {
                error(&format!("group_by must name distinct stored links, users or text-valued fields, check `{field}`"));
            }
        }
        if let Some(states) = rule.states {
            let lc = &def["lifecycle"];
            let known = lc["states"].as_array();
            if states.is_empty() || lc["field"].as_str().is_none() || states.iter().any(|s| !known.is_some_and(|a| a.iter().any(|v| v == s))) {
                error("states must list one or more declared lifecycle states");
            }
        }
        if let Some(slot) = rule.slot {
            let field = &fields[slot.field];
            if kind != "date" || field["type"] != "enum" || slot.all.is_empty()
                || !field["values"].as_array().is_some_and(|a| a.iter().any(|v| v == slot.all))
            {
                error("slot needs a date range, an enum field and an all value from that enum");
            }
        }
        if rule.message.is_some_and(|s| s.trim().is_empty()) {
            error("message must have text");
        }
    }
    errors
}

fn rules(def: &Value) -> impl Iterator<Item = &Value> {
    def.get("no_overlap").and_then(Value::as_array).into_iter().flatten()
}

/// Index equality keys before the first range condition.
pub(super) fn indexes(def: &Value) -> impl Iterator<Item = Vec<String>> + '_ {
    rules(def).filter_map(|v| Rule::deserialize(v).ok()).map(|rule| {
        rule.group_by.into_iter().chain([rule.start]).map(str::to_string).collect()
    })
}

pub(super) fn redact(e: &mut Value, hidden: &BTreeSet<String>) {
    if hidden.is_empty() { return }
    let hidden_state = e.pointer("/lifecycle/field").and_then(Value::as_str).is_some_and(|f| hidden.contains(f));
    let Some(list) = e.get_mut("no_overlap").and_then(Value::as_array_mut) else { return };
    list.retain(|v| Rule::deserialize(v).is_ok_and(|r| {
        !(hidden_state && r.states.is_some())
            && [r.start, r.end].into_iter().chain(r.group_by).chain(r.slot.map(|s| s.field)).all(|f| !hidden.contains(f))
    }));
    if list.is_empty() {
        e.as_object_mut().unwrap().remove("no_overlap");
    }
}

/// Called with final values inside the same transaction as the record write.
/// SQLite begins with BEGIN IMMEDIATE. On PostgreSQL a separate lock statement
/// before the lookup ensures the next READ COMMITTED snapshot sees prior writers.
pub(super) fn enforce(db: &Connection, ent: &str, def: &Value, data: &Map<String, Value>, own: Option<&str>) -> Result<(), ApiErr> {
    if def.get("no_overlap").is_none() { return Ok(()) }
    if db.is_postgres() {
        db.query_row("SELECT pg_advisory_xact_lock(1262830925, hashtext(?1))", params![ent], |_| Ok(())).map_err(dberr)?;
    }
    preview(db, ent, def, data, own)
}

/// Read-only check for previews. Always repeat at save time under the write lock.
pub(super) fn preview(db: &Connection, ent: &str, def: &Value, data: &Map<String, Value>, own: Option<&str>) -> Result<(), ApiErr> {
    let get = |name: &str| data.get(name).and_then(Value::as_str).filter(|s| !s.is_empty());
    let invalid = |msg: &str| (422, "invalid_range", msg.to_string(), None);
    for v in rules(def) {
        let r = Rule::deserialize(v).map_err(|_| invalid("invalid range rule"))?;
        let mut terms = vec![];
        let mut args = vec![];
        let mut bind = |s: &str| {
            args.push(Param::Text(s.into()));
            format!("?{}", args.len())
        };
        if let Some(id) = own {
            terms.push(format!("id != {}", bind(id)));
        }
        if let Some(states) = r.states {
            let field = def["lifecycle"]["field"].as_str().ok_or_else(|| invalid("missing lifecycle field"))?;
            if !get(field).is_some_and(|s| states.contains(&s)) { continue }
            let active = states.into_iter().map(&mut bind).collect::<Vec<_>>().join(", ");
            terms.push(format!("{} IN ({active})", db.data_field(field)));
        }
        for key in r.group_by {
            let value = get(key).ok_or_else(|| invalid("a reserved range needs all grouping values"))?;
            terms.push(format!("{} = {}", db.data_field(key), bind(value)));
        }
        let (Some(start), Some(end)) = (get(r.start), get(r.end)) else {
            return Err(invalid("a reserved range needs both endpoints"));
        };
        // Dates are inclusive. Datetimes are normalized to UTC on entry and
        // use a half-open interval so adjacent reservations can share a boundary.
        let date = def["fields"][r.start]["type"] == "date";
        if start > end || (!date && start == end) {
            return Err(invalid(if date { "end must be on or after start" } else { "end must be after start" }));
        }
        let eq = if date { "=" } else { "" };
        terms.push(format!("{} <{eq} {}", db.data_field(r.start), bind(end)));
        terms.push(format!("{} >{eq} {}", db.data_field(r.end), bind(start)));
        if let Some(slot) = r.slot {
            // Records with no slot reserve every slot, including older records.
            if let Some(part) = get(slot.field).filter(|s| *s != slot.all) {
                if start != end {
                    return Err(invalid("choose a single date for a specific slot"));
                }
                terms.push(format!("COALESCE({}, '') IN ('', {}, {})", db.data_field(slot.field), bind(slot.all), bind(part)));
            }
        }
        let sql = format!("SELECT COUNT(*) FROM (SELECT 1 FROM \"{ent}\" WHERE {} LIMIT 1) AS conflicts", terms.join(" AND "));
        let found: i64 = db.query_row(&sql, args, |row| row.get(0)).map_err(dberr)?;
        if found != 0 {
            return Err((422, "overlap", r.message.unwrap_or("This range overlaps an existing record").into(), None));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::dev_actor, changes, db::test_sqlite::Sqlite, ensure_tables, handle, import};
    use serde_json::json;

    const SPEC: &str = r#"
entities:
  Booking:
    fields:
      room: {type: text}
      begins: {type: date}
      ends: {type: date}
      segment: {type: enum, values: [Whole, First, Second]}
      status: {type: enum, values: [Draft, Held, Booked, Cancelled], default: Draft}
    lifecycle:
      field: status
      states: [Draft, Held, Booked, Cancelled]
      initial: Draft
      transitions:
        - {name: hold, from: [Draft], to: Held}
        - {name: confirm, from: [Held], to: Booked}
        - {name: cancel, from: [Booked], to: Cancelled}
    no_overlap:
      - group_by: [room]
        start: begins
        end: ends
        states: [Held, Booked]
        slot: {field: segment, all: Whole}
        message: Range taken
  Slot:
    fields:
      begins: {type: datetime}
      ends: {type: datetime}
    no_overlap: [{start: begins, end: ends}]
"#;

    fn open() -> (Connection, Value) {
        let db = Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
        let c = changes::parse_and_check(SPEC).unwrap();
        ensure_tables(&db, &c).unwrap();
        (db, c)
    }

    fn save(db: &Connection, c: &Value, path: &str, value: Value) -> Result<String, ApiErr> {
        let method = if path.contains('/') { "PATCH" } else { "POST" };
        let (_, r) = handle(db, c, &dev_actor(), method, &format!("/api/v1/records/{path}"), &value.to_string())?;
        Ok(format!("{}/{}", path.split('/').next().unwrap(), r["id"].as_str().unwrap()))
    }

    #[test]
    fn validate_configuration_and_hide_private_rules() {
        for (from, to) in [
            ("group_by: [room]", "group_by: [bad]"),
            ("group_by: [room]", "group_by: [room, room]"),
            ("group_by: [room]", "group: [room]"),
            ("states: [Held, Booked]", "states: [Missing]"),
            ("start: begins", "start: room"),
            ("all: Whole", "all: Invalid"),
            ("start: begins, end: ends", "start: begins, end: ends, slot: {field: segment, all: Whole}"),
        ] {
            assert!(changes::parse_and_check(&SPEC.replacen(from, to, 1)).unwrap_err().join(" ").contains("no_overlap"), "{to}");
        }
        let mut c = changes::parse_and_check(SPEC).unwrap();
        let def = &mut c["entities"]["Booking"];
        redact(def, &BTreeSet::from(["room".into()]));
        assert!(def.get("no_overlap").is_none());
    }

    #[test]
    fn active_ranges_block_intersections_across_states_and_release_on_exit() {
        let (db, c) = open();
        let book = |room: &str, from: u8, to: u8, part: &str| {
            let id = save(&db, &c, "Booking", json!({
                "room":room, "begins": format!("2026-07-{from:02}"), "ends":format!("2026-07-{to:02}"), "segment":part
            })).unwrap();
            save(&db, &c, &id, json!({"status":"Held"}))
        };
        let first = book("A", 6, 8, "Whole").unwrap();
        assert_eq!(book("A", 5, 6, "Whole").unwrap_err().1, "overlap");
        save(&db, &c, &first, json!({"status":"Booked"})).unwrap();
        for (from, to) in [(8, 9), (5, 10), (7, 7), (6, 8)] {
            let err = book("A", from, to, "Whole").unwrap_err();
            assert_eq!((err.0, err.1, err.2.as_str()), (422, "overlap", "Range taken"));
        }
        let other = book("B", 7, 7, "Second").unwrap();
        assert_eq!(save(&db, &c, &other, json!({"room":"A"})).unwrap_err().1, "overlap");
        book("A", 9, 11, "Whole").unwrap();
        assert_eq!(book("A", 6, 6, "First").unwrap_err().1, "overlap");
        save(&db, &c, &first, json!({"status":"Cancelled"})).unwrap();
        book("A", 6, 6, "First").unwrap();
        book("A", 6, 6, "Second").unwrap();
        assert_eq!(book("A", 6, 6, "First").unwrap_err().1, "overlap");
        assert_eq!(book("A", 6, 6, "Whole").unwrap_err().1, "overlap");
        assert_eq!(book("A", 7, 8, "First").unwrap_err().1, "invalid_range");
        assert_eq!(book("A", 8, 7, "Whole").unwrap_err().1, "invalid_range");
        assert_eq!(book("", 7, 7, "Whole").unwrap_err().1, "invalid_range");
        let blank = save(&db, &c, "Booking", json!({"room":"A"})).unwrap();
        assert_eq!(save(&db, &c, &blank, json!({"status":"Held"})).unwrap_err().1, "invalid_range");
        let count: i64 = db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='kx_Booking_room+begins'", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn datetimes_use_utc_and_permit_adjacent_boundaries() {
        let (db, c) = open();
        let slot = |a: &str, b: &str| save(&db, &c, "Slot", json!({"begins":a,"ends":b}));
        slot("2026-03-01T08:00:00+08:00", "2026-03-01T09:00:00+08:00").unwrap();
        slot("2026-03-01T01:00:00Z", "2026-03-01T02:00:00Z").unwrap();
        assert_eq!(slot("2026-03-01T00:15:00Z", "2026-03-01T00:45:00Z").unwrap_err().1, "overlap");
        assert_eq!(slot("2026-03-01T05:00:00Z", "2026-03-01T05:00:00Z").unwrap_err().1, "invalid_range");
    }

    #[test]
    fn conflicting_import_rolls_back_as_a_unit() {
        let (db, c) = open();
        let rows = ["a", "b"].map(|id| json!({
            "entity":"Booking", "id":id, "data":{"room":"A","begins":"2026-03-01","ends":"2026-03-02","status":"Held"}
        }).to_string()).join("\n");
        let errors = import::run(&db, &c, None, &|_| Err("no files".into()), &rows, &import::Options::default()).unwrap_err();
        assert!(errors.join(" ").contains("Range taken"), "{errors:?}");
        let count: i64 = db.query_row("SELECT COUNT(*) FROM Booking", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn separate_sqlite_connections_cannot_reserve_the_same_range() {
        let path = std::env::temp_dir().join(format!("basewright-overlap-{}.db", crate::new_id()));
        let c = changes::parse_and_check(SPEC).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let connect = || Connection::new(Box::new(Sqlite(rusqlite::Connection::open(&path).unwrap())));
        ensure_tables(&connect(), &c).unwrap();
        let reserve = || {
            let db = connect();
            barrier.wait();
            save(&db, &c, "Slot", json!({"begins":"2026-03-01T00:00:00Z","ends":"2026-03-01T01:00:00Z"}))
        };
        let (a, b) = std::thread::scope(|s| {
            let other = s.spawn(reserve);
            (reserve(), other.join().unwrap())
        });
        std::fs::remove_file(path).unwrap();
        assert_ne!(a.is_ok(), b.is_ok(), "{a:?} {b:?}");
        assert_eq!(a.err().or(b.err()).unwrap().1, "overlap");
    }
}
