//! Fields unique together and unique indexed computed fields, end to end on
//! a real SQLite database.
use crate::test_support::{open, root, who};
use basewright_core::db::Db;
use basewright_core::import::{self, Options};
use basewright_core::{changes, handle, params};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
roles:
  staff: { title: Staff }
  boss: { title: Boss }
entities:
  Item:
    fields:
      name: { type: text, required: true }
  Price:
    unique: [item, currency]
    fields:
      item: { type: ref, entity: Item, required: true }
      currency: { type: enum, values: [MYR, SGD, USD], label: Currency }
      tier: { type: number }
      amount: { type: money, required: true }
  Slot:
    unique: [[room, day, hour], [booked_by, day, hour]]
    fields:
      room: { type: text, required: true }
      day: { type: date, required: true }
      hour: { type: number, required: true }
      booked_by: { type: text }
      secret: { type: text, read: [boss] }
  Note:
    unique: [title, secret]
    fields:
      title: { type: text }
      secret: { type: text, read: [boss] }
"#;

type Res = Result<Value, (u16, String, String)>;
fn call(db: &Db, c: &Value, method: &str, path: &str, body: Value) -> Res {
    handle(db, c, &root(), method, &format!("/api/v1/records/{}", path), &body.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
}

#[test]
fn a_pair_must_be_unique_on_create_and_update() {
    let (db, c) = open(&CONTRACT.replace("read: [boss]", "read: [staff]"));
    let laptop = call(&db, &c, "POST", "Item", json!({"name": "Laptop"})).unwrap();
    let mouse = call(&db, &c, "POST", "Item", json!({"name": "Mouse"})).unwrap();
    let p = call(&db, &c, "POST", "Price", json!({"item": laptop["id"], "currency": "MYR", "amount": 3000})).unwrap();
    // the same item in another currency, or another item in the same currency, is fine
    call(&db, &c, "POST", "Price", json!({"item": laptop["id"], "currency": "SGD", "amount": 900})).unwrap();
    let m = call(&db, &c, "POST", "Price", json!({"item": mouse["id"], "currency": "MYR", "amount": 40})).unwrap();
    let e = call(&db, &c, "POST", "Price", json!({"item": laptop["id"], "currency": "MYR", "amount": 2900})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "not_unique"), "{}", e.2);
    assert!(e.2.contains("`item` and Currency must be unique together") && !e.2.contains("MYR"), "{}", e.2);
    // a record does not clash with itself; moving onto a pair that is taken does
    call(&db, &c, "PATCH", &format!("Price/{}", p["id"].as_str().unwrap()), json!({"amount": 3100})).unwrap();
    let e = call(&db, &c, "PATCH", &format!("Price/{}", m["id"].as_str().unwrap()), json!({"item": laptop["id"]})).unwrap_err();
    assert_eq!(e.1, "not_unique");
    // an empty member turns the check off (as with a single unique field)
    call(&db, &c, "POST", "Price", json!({"item": mouse["id"], "amount": 1})).unwrap();
    call(&db, &c, "POST", "Price", json!({"item": mouse["id"], "amount": 2})).unwrap();
    // several sets, with numbers and dates: each is checked on its own
    call(&db, &c, "POST", "Slot", json!({"room": "A", "day": "2026-12-01", "hour": 9, "booked_by": "sam"})).unwrap();
    call(&db, &c, "POST", "Slot", json!({"room": "A", "day": "2026-12-01", "hour": 10, "booked_by": "sam"})).unwrap();
    call(&db, &c, "POST", "Slot", json!({"room": "B", "day": "2026-12-01", "hour": 9, "booked_by": "mei"})).unwrap();
    let e = call(&db, &c, "POST", "Slot", json!({"room": "A", "day": "2026-12-01", "hour": 9, "booked_by": "ali"})).unwrap_err();
    assert!(e.2.contains("`room` and `day` and `hour`"), "{}", e.2);
    let e = call(&db, &c, "POST", "Slot", json!({"room": "C", "day": "2026-12-01", "hour": 9, "booked_by": "sam"})).unwrap_err();
    assert!(e.2.contains("`booked_by` and `day` and `hour`"), "{}", e.2);
}

#[test]
fn the_contract_is_checked_and_an_index_serves_the_check() {
    let bad = |from: &str, to: &str| changes::parse_and_check(&CONTRACT.replacen(from, to, 1)).err().unwrap_or_default().join("\n");
    assert!(bad("unique: [item, currency]", "unique: [item, price]").contains("Price.unique: `price` is not a field of Price"));
    assert!(bad("unique: [item, currency]", "unique: [item]").contains("mark the field itself `unique: true`"));
    assert!(bad("unique: [item, currency]", "unique: [item, item]").contains("named twice"));
    assert!(bad("unique: [item, currency]", "unique: true").contains("list the fields"));
    assert!(bad("unique: [item, currency]", "unique: [item, [currency]]").contains("list the fields"));
    let computed = CONTRACT.replacen("unique: [item, currency]", "unique: [item, doubled]", 1).replacen("      amount: { type: money, required: true }\n", "      amount: { type: money, required: true }\n    computed:\n      doubled: { type: money, expr: \"amount * 2\" }\n", 1);
    assert!(changes::parse_and_check(&computed).unwrap_err().join("\n").contains("`doubled` is computed"));

    let (db, c) = open(CONTRACT);
    let names: Vec<String> = {
        let mut st = db.prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'Slot' AND name LIKE 'kx_%' AND name NOT LIKE '%~%' ORDER BY name").unwrap();
        st.query_map(params![], |r| r.get::<_, String>(0)).unwrap().flatten().collect()
    };
    assert_eq!(names, vec!["kx_Slot_booked_by+day+hour", "kx_Slot_room+day+hour"]);
    let sql = format!("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM \"Slot\" WHERE {} = 'A' AND {} = '2026-12-01'", db.data_field("room"), db.data_field("day"));
    let plan: Vec<String> = db.prepare(&sql).unwrap().query_map(params![], |r| r.get::<_, String>(3)).unwrap().flatten().collect();
    assert!(plan.join(" ").contains("kx_Slot_room+day+hour"), "{plan:?}");
    // loading the contract again keeps them (not dropped and made again)
    basewright_core::ensure_tables(&db, &c).unwrap();
    let again: i64 = db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'kx_Slot_%+%'", params![], |r| r.get(0)).unwrap();
    assert_eq!(again, 2);
    // a set that names a field someone may not read is not shown to them
    let mine = basewright_core::access::contract_for(&c, &who("sam", &["staff"]));
    assert_eq!(mine["entities"]["Slot"]["unique"], json!([["room", "day", "hour"], ["booked_by", "day", "hour"]]));
    assert!(mine["entities"]["Note"].get("unique").is_none(), "{}", mine["entities"]["Note"]);
}

#[test]
fn an_import_that_repeats_a_pair_is_refused() {
    let (db, c) = open(CONTRACT);
    let line = |id: &str, item: &str, cur: &str| json!({"entity": "Price", "id": id, "data": {"item": item, "currency": cur, "amount": 1}}).to_string();
    let items = [json!({"entity": "Item", "id": "i1", "data": {"name": "A"}}).to_string(), json!({"entity": "Item", "id": "i2", "data": {"name": "B"}}).to_string()];
    let read = |_: &str| -> Result<Vec<u8>, String> { Err("no files".into()) };
    let ok = [items[0].clone(), items[1].clone(), line("p1", "i1", "MYR"), line("p2", "i2", "MYR")].join("\n");
    import::run(&db, &c, None, &read, &ok, &Options::default()).unwrap_or_else(|e| panic!("{e:?}"));
    let again = line("p3", "i1", "MYR");
    let e = import::run(&db, &c, None, &read, &again, &Options::default()).unwrap_err().join("\n");
    assert!(e.contains("Price `p3`") && e.contains("unique together"), "{e}");
    let n: i64 = db.query_row("SELECT COUNT(*) FROM \"Price\"", params![], |r| r.get(0)).unwrap();
    assert_eq!(n, 2, "nothing of a refused import is kept");
}

const COMPUTED: &str = r#"
roles:
  staff: { title: Staff }
  boss: { title: Boss }
entities:
  Alias:
    fields:
      name: { type: text }
      note: { type: text }
    computed:
      folded_name: { type: text, expr: "if(name == 'no key', null, lower(name))", index: true, unique: true }
"#;

#[test]
fn a_computed_key_must_be_unique_on_create_and_update() {
    let (db, c) = open(COMPUTED);
    let first = call(&db, &c, "POST", "Alias", json!({"name": "Example Supply A"})).unwrap();
    let second = call(&db, &c, "POST", "Alias", json!({"name": "Example Supply B"})).unwrap();
    let path = |r: &Value| format!("Alias/{}", r["id"].as_str().unwrap());
    assert_eq!(first["folded_name"], "example supply a");
    for (method, path) in [("POST", "Alias".to_string()), ("PATCH", path(&second))] {
        let e = call(&db, &c, method, &path, json!({"name": "EXAMPLE SUPPLY A"})).unwrap_err();
        assert_eq!((e.0, e.1.as_str()), (422, "not_unique"));
        assert!(e.2.contains("`folded_name` must be unique"), "{}", e.2);
        assert!(!e.2.to_lowercase().contains("example supply a"), "{}", e.2);
    }
    call(&db, &c, "PATCH", &path(&first), json!({"note": "confirmed"})).unwrap();
    for (name, key) in [("", json!("")), ("no key", Value::Null)] {
        for _ in 0..2 {
            let r = call(&db, &c, "POST", "Alias", json!({"name": name})).unwrap();
            assert_eq!(r["folded_name"], key);
        }
    }
}

#[test]
fn an_import_checks_and_keeps_fresh_computed_keys() {
    let (db, c) = open(COMPUTED);
    let line = |id: &str, name: &str| json!({"entity": "Alias", "id": id, "data": {"name": name}}).to_string();
    let read = |_: &str| -> Result<Vec<u8>, String> { Err("no files".into()) };
    let run = |lines: &[String]| import::run(&db, &c, None, &read, &lines.join("\n"), &Options::default());
    let e = run(&[line("a1", "Example Supply A"), line("a2", "EXAMPLE SUPPLY A")]).unwrap_err().join("\n");
    assert!(e.contains("must be unique") && !e.to_lowercase().contains("example supply a"), "{e}");
    let count: i64 = db.query_row("SELECT COUNT(*) FROM \"Alias\"", params![], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);

    run(&[line("a1", "Example Supply A"), line("a2", "Example Supply B")]).unwrap();
    let update = json!({"entity": "Alias", "id": "a2", "merge": true, "data": {"name": "EXAMPLE SUPPLY A"}});
    let e = run(&[update.to_string()]).unwrap_err().join("\n");
    assert!(e.contains("must be unique"), "{e}");
    let kept: String = db.query_row("SELECT json_extract(data, '$.folded_name') FROM \"Alias\" WHERE id = 'a2'", params![], |r| r.get(0)).unwrap();
    assert_eq!(kept, "example supply b");
}

#[test]
fn a_numbered_writes_computed_key_uses_the_assigned_number() {
    let (db, c) = open(r#"
entities:
  Quote:
    fields:
      number: { type: text, numbering: { pattern: "Q-{seq:3}" } }
    computed:
      folded_number: { type: text, expr: "if(number == '' || number == 'Q-003', 'q-001', lower(number))", index: true, unique: true }
"#);
    call(&db, &c, "POST", "Quote", json!({})).unwrap();
    let second = call(&db, &c, "POST", "Quote", json!({})).unwrap();
    let kept: String = db.query_row("SELECT json_extract(data, '$.folded_number') FROM \"Quote\" WHERE id = ?1", params![second["id"].as_str().unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(kept, "q-002");
    let e = call(&db, &c, "POST", "Quote", json!({})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), (422, "not_unique"));
}

#[test]
fn uniqueness_hides_a_computed_field_that_reads_a_hidden_input() {
    let contract = COMPUTED
        .replace("name: { type: text }", "name: { type: text, read: [boss] }")
        .replace("  Alias:\n", "  Alias:\n    merge: { roles: [staff], drop: delete }\n");
    let (db, old) = open(&contract.replace(", unique: true", ""));
    let first = call(&db, &old, "POST", "Alias", json!({"name": "Example Supply A"})).unwrap();
    let second = call(&db, &old, "POST", "Alias", json!({"name": "EXAMPLE SUPPLY A"})).unwrap();
    // A key kept by an earlier writer can be stale. Loading the new rule
    // refreshes the keys even when existing records already clash.
    let stale = json!({"name": "EXAMPLE SUPPLY A", "folded_name": "stale"}).to_string();
    db.execute("UPDATE \"Alias\" SET data = ?1 WHERE id = ?2", params![stale, second["id"].as_str().unwrap()]).unwrap();
    let c = changes::parse_and_check(&contract).unwrap();
    basewright_core::ensure_tables(&db, &c).unwrap();
    let staff = who("test-staff", &["staff"]);
    let path = format!("/api/v1/records/Alias/{}", first["id"].as_str().unwrap());
    let (_, shown) = handle(&db, &c, &staff, "GET", &path, "").unwrap();
    assert!(shown.get("name").is_none() && shown.get("folded_name").is_none());
    let e = handle(&db, &c, &staff, "PATCH", &path, r#"{"note": "checked"}"#).unwrap_err();
    assert_eq!(e, (422, "not_unique", "this change would break a uniqueness rule of Alias".into(), None));

    let drop = call(&db, &c, "POST", "Alias", json!({"name": "Example Supply B"})).unwrap();
    let merge = |body: Value| basewright_core::merge::run(&db, &c, &staff, "Alias", first["id"].as_str().unwrap(), &body.to_string());
    let (_, preview) = merge(json!({"drop": drop["id"]})).unwrap();
    let body = json!({"drop": drop["id"], "confirm_token": preview["confirm_token"]});
    let e = merge(body).unwrap_err();
    assert_eq!(e, (422, "not_unique", "the merge would break a uniqueness rule of Alias".into(), None));
}

#[test]
fn a_computed_unique_option_must_be_boolean_and_true_requires_an_index() {
    let errors = |from: &str, to: &str| changes::parse_and_check(&COMPUTED.replace(from, to)).unwrap_err().join("\n");
    for invalid in ["unique: 'true'", "unique: 1", "unique: null"] {
        assert!(errors("unique: true", invalid).contains("Alias.computed.folded_name.unique: must be true or false"));
    }
    for without_index in ["unique: true", "index: false, unique: true"] {
        assert!(errors("index: true, unique: true", without_index).contains("Alias.computed.folded_name.unique: requires `index: true`"));
    }
    assert!(changes::parse_and_check(&COMPUTED.replace("index: true, unique: true", "unique: false")).is_ok());
}
