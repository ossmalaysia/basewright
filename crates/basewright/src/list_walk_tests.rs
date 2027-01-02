//! Lists that SQL alone can't answer: long tables are read a part at a time,
//! and odd stored values have a place in the order.
use crate::test_support::*;
use basewright_core::{listing, views};
use serde_json::{json, Map, Value};

const CONTRACT: &str = r#"
basewright: 1
app: {name: walk, title: Walk}
roles:
  boss: {title: Boss}
  own: {title: Own}
entities:
  Group:
    label: name
    fields:
      name: {type: text}
      parent: {type: ref, entity: Group}
  Deal:
    label: title
    fields:
      title: {type: text}
      note: {type: text, index: true}
      amount: {type: money}
      size: {type: number, index: true}
      done: {type: bool}
      due: {type: datetime}
      owner: {type: text}
      group: {type: ref, entity: Group}
      tags: {type: refs, entity: Group}
      secret: {type: number, read: [boss]}
    computed:
      double: {type: money, expr: "amount * 2"}
    access:
      - {roles: [boss], allow: [read]}
      - {roles: [own], allow: [read], where: "owner == user.name"}
views:
  by_done: {on: Deal, group_by: [done], measures: {n: "count()"}}
"#;

fn day(i: usize) -> String {
    format!("2026-01-{:02}T00:00:00.000Z", 1 + (i * 7) % 28)
}

fn deals(n: usize) -> (basewright_core::db::Db, Value) {
    let (db, c) = open(CONTRACT);
    for i in 0..n {
        let data = json!({"title": format!("Deal {}", i % 50), "amount": (i * 37) % 1000, "done": i % 3 == 0, "owner": if i % 2 == 0 { "a" } else { "b" }});
        insert_raw(&db, "Deal", &format!("d{i:05}"), Some(&day(i)), Some(&day(i)), &data.to_string());
    }
    (db, c)
}

#[test]
fn a_long_table_is_read_a_part_at_a_time() {
    let (db, c) = deals(1_700);
    let e = &c["entities"]["Deal"];
    for q in ["sort=amount", "sort=-double", "q=deal 4", "amount=37", "sort=-amount&q=deal"] {
        let before = db.reads();
        let out = listing::list(&db, &c, &root(), "Deal", e, &format!("{q}&limit=20&offset=20")).unwrap();
        let after = db.reads();
        let page = usize::from(!out["items"].as_array().unwrap().is_empty());
        assert_eq!((after.queries - before.queries) as usize, 4 + page, "four parts of at most 500, and the page: {q}");
        assert_eq!(out, listing::reference(&db, &c, &root(), "Deal", e, &format!("{q}&limit=20&offset=20")).unwrap(), "{q}");
    }
    // more than one part in the answer itself, with the names of its links
    for q in ["sort=amount&labels=1", "sort=amount&limit=1200&labels=1", "sort=title&limit=1200&offset=900&fields=title"] {
        assert_eq!(listing::list(&db, &c, &root(), "Deal", e, q).unwrap(), listing::reference(&db, &c, &root(), "Deal", e, q).unwrap(), "{q}");
    }
}

#[test]
fn a_count_for_a_person_with_a_row_rule_reads_parts_too() {
    let (db, c) = deals(1_200);
    let before = db.reads();
    let out = listing::list(&db, &c, &who("a", &["own"]), "Deal", &c["entities"]["Deal"], "limit=5").unwrap();
    assert_eq!((out["total"].as_u64(), out["next_offset"].as_u64()), (Some(600), Some(5)));
    assert_eq!(db.reads().queries - before.queries, 5, "the page, its count, and the check of the count in three parts");
}

/// A field keeps what it held when its type is changed, so a number field can
/// hold "12" and 7. Rust's sort stops the program for an order that isn't one.
#[test]
fn numbers_and_text_in_one_field_have_an_order() {
    let (db, c) = open(CONTRACT);
    let mut r = rng(3);
    for i in 0..900 {
        let n = r.below(20_000);
        let value = if r.chance(25) { json!(n.to_string()) } else if r.chance(3) { json!(format!("{n} or so")) } else if r.chance(3) { Value::Null } else { json!(n) };
        insert_raw(&db, "Deal", &format!("d{i:05}"), Some(&day(i)), Some(&day(i)), &json!({"amount": value, "size": value, "note": value, "title": value}).to_string());
    }
    let e = &c["entities"]["Deal"];
    for field in ["amount", "size", "note", "title"] {
        for sort in [field.to_string(), format!("-{field}")] {
            let q = format!("sort={sort}");
            let out = listing::list(&db, &c, &root(), "Deal", e, &q).unwrap();
            assert_eq!(out, listing::reference(&db, &c, &root(), "Deal", e, &q).unwrap(), "{q}");
            let mut got: Vec<&Value> = out["items"].as_array().unwrap().iter().map(|r| &r[field]).collect();
            assert!(got.iter().skip_while(|v| !v.is_null()).all(|v| v.is_null()), "no value goes last: {q}");
            got.retain(|v| !v.is_null());
            if sort.starts_with('-') { got.reverse(); }
            assert_eq!(got.len(), out["items"].as_array().unwrap().iter().filter(|r| !r[field].is_null()).count());
            let text = |v: &Value| v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
            for pair in got.windows(2) {
                let ok = if matches!(field, "note" | "title") { text(pair[0]) <= text(pair[1]) } else {
                    let number = |v: &Value| text(v).parse::<f64>().ok();
                    match (number(pair[0]), number(pair[1])) {
                        (Some(a), Some(b)) => a <= b,
                        (a, b) => b.is_none() && (a.is_some() || text(pair[0]) <= text(pair[1])),
                    }
                };
                assert!(ok, "{q}: {} before {}", pair[0], pair[1]);
            }
        }
    }
    // the records behind a number on a dashboard are sorted by the same rule
    let mut sorted = c.clone();
    sorted["entities"]["Deal"]["sort"] = json!("-amount");
    let args = json!({"group": {"done": null}});
    let _ = views::run(&db, &sorted, &root(), "by_done", &args).unwrap();
}

/// A link sorts by the name of its record, also where that is the same kind
/// of record and lies in another part of the table.
#[test]
fn a_link_sorts_by_name_across_parts() {
    listing::set_scan_batch(5);
    let (db, c) = open(CONTRACT);
    for i in 0..60 {
        let mut data = json!({"name": format!("Group {}", (i * 17) % 23)});
        if i % 4 != 0 { data["parent"] = json!(format!("g{}", (i * 11) % 70)); }
        insert_raw(&db, "Group", &format!("g{i}"), Some(&day(i)), Some(&day(i)), &data.to_string());
        insert_raw(&db, "Deal", &format!("d{i}"), Some(&day(i)), Some(&day(i)), &json!({"title": "x", "owner": if i % 2 == 0 { "a" } else { "b" }, "group": format!("g{}", (i * 13) % 65)}).to_string());
    }
    for (ent, field) in [("Group", "parent"), ("Deal", "group")] {
        for actor in [root(), who("a", &["boss"]), who("a", &["own"])] {
            for q in [format!("sort={field}"), format!("sort=-{field}&limit=9&offset=4&labels=1"), format!("sort=-{field}&fields=id&limit=50"), format!("sort={field}&q=1&limit=3")] {
                assert_eq!(listing::list(&db, &c, &actor, ent, &c["entities"][ent], &q), listing::reference(&db, &c, &actor, ent, &c["entities"][ent], &q), "{ent} {q} as {}", actor.name);
            }
        }
    }
}

/// Values given as JSON match only the same JSON, whatever SQL can leave out first.
#[test]
fn typed_values_match_as_json() {
    listing::set_scan_batch(6);
    let (db, c) = open(CONTRACT);
    let mut r = rng(11);
    let pool = [json!(5), json!("5"), json!(5.0), json!(true), json!("true"), json!(false), json!(""), Value::Null, json!("x"), json!(["g1"]), json!("2026-01-01T00:00:00Z"), json!("2026-01-01T08:00:00+08:00"), json!(0)];
    let fields = ["title", "amount", "size", "done", "due", "owner", "group", "tags", "secret", "note"];
    for i in 0..150 {
        let mut data = Map::new();
        for f in fields { if r.chance(85) { data.insert(f.into(), r.pick(&pool).clone()); } }
        if r.chance(50) { data.insert("owner".into(), json!("a")); }
        insert_raw(&db, "Deal", &format!("d{i:05}"), Some(&day(i)), Some(&day(i)), &Value::Object(data).to_string());
    }
    let e = &c["entities"]["Deal"];
    let mut found = 0;
    for round in 0..400 {
        let actor = if round % 3 == 0 { who("a", &["own"]) } else { root() };
        let all = listing::reference(&db, &c, &actor, "Deal", e, "").unwrap();
        let mut typed = Map::new();
        for _ in 0..1 + r.below(2) {
            let key = *r.pick(&["title", "amount", "size", "done", "due", "owner", "group", "tags", "secret", "note", "double", "id", "version", "created_at", "nope"]);
            typed.insert(key.into(), match key { "id" => json!("d00007"), "version" => json!(1), "created_at" => json!(day(3)), "double" => json!(10), _ => r.pick(&pool).clone() });
        }
        if typed.contains_key("nope") {
            assert_eq!(listing::list_typed(&db, &c, &actor, "Deal", e, "", &typed).unwrap_err().1, "unknown_filter");
            continue;
        }
        // a number may be written in any way, every other value only as it is
        let number = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()));
        let holds = |row: &Value, k: &str, v: &Value| row.get(k) == Some(v)
            || ["amount", "size", "secret", "double"].contains(&k) && row.get(k).is_some_and(|held| held.is_number() && held.as_f64() == number(v));
        let want: Vec<&Value> = all["items"].as_array().unwrap().iter().filter(|row| typed.iter().all(|(k, v)| holds(row, k, v))).collect();
        found += want.len();
        let (limit, offset) = (r.below(5), r.below(4));
        let out = listing::list_typed(&db, &c, &actor, "Deal", e, &format!("limit={limit}&offset={offset}"), &typed).unwrap();
        assert_eq!(out["total"], want.len(), "{typed:?} as {}", actor.name);
        let page: Vec<&Value> = want.iter().skip(offset).take(limit).copied().collect();
        assert_eq!(out["items"].as_array().unwrap().iter().collect::<Vec<_>>(), page, "{typed:?} as {}", actor.name);
        assert_eq!(out["next_offset"].as_u64(), (offset + page.len() < want.len()).then_some((offset + page.len()) as u64), "{typed:?}");
    }
    assert!(found > 500, "the values are found at all: {found}");
}
