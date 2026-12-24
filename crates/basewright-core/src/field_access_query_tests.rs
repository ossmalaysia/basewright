use super::*;
use crate::db::{test_sqlite::Sqlite, Db};

const CONTRACT: &str = r#"
roles:
  staff: {}
  limited: {}
entities:
  Parent:
    fields:
      title: { type: text }
    related:
      entries: { entity: Entry, via: parent, where: "amount > 5" }
      history:
        timeline:
          - { entity: Entry, via: parent, at: day, title: caption, where: "amount > 5" }
  Detail:
    fields:
      code: { type: text }
      name: { type: text }
  Entry:
    fields:
      parent: { type: ref, entity: Parent }
      detail: { type: ref, entity: Detail }
      amount: { type: number }
      day: { type: date }
    computed:
      caption: { type: text, expr: "upper(detail.name)" }
exports:
  entries:
    entity: Entry
    format: csv
    columns: [{ field: amount }]
    where: "amount > 5"
"#;

fn queries(limited: bool, all_data: bool, combine_rules: bool) -> [u64; 4] {
    let mut contract: Value = serde_yaml::from_str(CONTRACT).unwrap();
    if limited {
        contract["entities"]["Detail"]["access"] = json!([
            {"roles": ["limited"], "allow": ["read"], "fields": ["code"]},
            {"roles": ["staff"], "allow": ["read"]},
        ]);
        if combine_rules {
            contract["entities"]["Detail"]["access"][1]["where"] = json!("code == 'PUBLIC'");
        }
    }
    let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    let seed = |entity, id: &str, data: Value| {
        db.execute(&format!(r#"INSERT INTO "{entity}" (id, version, created_at, updated_at, data)
            VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"#), params![id, data.to_string()]).unwrap();
    };
    seed("Parent", "parent", json!({"title": "Parent"}));
    for i in 0..100 {
        seed("Detail", &format!("detail-{i:03}"), json!({"name": format!("detail {i}"), "code": "PUBLIC"}));
        seed("Entry", &format!("entry-{i:03}"), json!({"parent": "parent", "detail": format!("detail-{i:03}"), "amount": 10, "day": "2026-01-01"}));
    }
    let mut app = App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None };
    let roles = match (combine_rules, all_data) {
        (true, _) => vec!["staff".into(), "limited".into()],
        (_, true) => vec!["limited".into()],
        _ => vec!["staff".into()],
    };
    let actor = Actor { roles, all_data, ..auth::dev_actor() };
    let mut read = |method, path| {
        let before = app.db.reads().queries;
        let result = route(&mut app, &actor, method, path, "{}").unwrap().1;
        (result, app.db.reads().queries - before)
    };
    let (list, list_queries) = read("GET", "/api/v1/records/Entry?sort=id&limit=100");
    assert_eq!(list["total"], 100);
    for (i, item) in list["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(item["caption"], format!("DETAIL {i}"));
    }
    let (export, export_queries) = read("POST", "/api/v1/exports/entries");
    assert_eq!(export["rows"], 100);
    let (related, related_queries) = read("GET", "/api/v1/records/Parent/parent/related/entries?limit=100");
    assert_eq!(related["total"], 100);
    let (timeline, timeline_queries) = read("GET", "/api/v1/records/Parent/parent/related/history?limit=100");
    assert_eq!(timeline["total"], 100);
    [list_queries, export_queries, related_queries, timeline_queries]
}

#[test]
fn list_export_and_related_keep_the_pre_field_grant_query_counts() {
    for (limited, all_data) in [(false, false), (false, true), (true, false), (true, true)] {
        // Measured on public main (5c92ba6c) in this order: list, export, related list, timeline.
        assert_eq!(queries(limited, all_data, false), [3, 4, 6, 4], "limited={limited}, all_data={all_data}");
    }
}

#[test]
fn a_limited_lookup_reuses_the_prefetched_rows_for_its_field_checks() {
    assert_eq!(queries(true, false, true), [3, 4, 6, 4]);
}

fn count_lookup_matches(rule: &str, limited: bool) -> (Value, db::Reads) {
    let mut contract: Value = serde_yaml::from_str(CONTRACT).unwrap();
    let entry = &mut contract["entities"]["Entry"];
    entry["fields"]["owner"] = json!({"type": "text"});
    entry["access"] = json!([{"roles": ["staff"], "allow": ["read"], "where": rule}]);
    if limited {
        entry["access"][0]["fields"] = json!(["day"]);
    }
    let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    for i in 0..1_000 {
        let (owner, amount) = if i == 999 { ("lee", 1) } else { ("other", 0) };
        let data = json!({"day": "2026-01-01", "owner": owner, "amount": amount});
        db.execute(r#"INSERT INTO "Entry" (id, version, created_at, updated_at, data)
            VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"#,
            params![format!("entry-{i:04}"), data.to_string()]).unwrap();
    }
    let actor = Actor { name: "lee".into(), roles: vec!["staff".into()], all_data: false, ..auth::dev_actor() };
    let finder = lookups::Finding { db: &db, contract: &contract, actor: &actor, used: &std::cell::Cell::new(0) };
    let before = db.reads();
    let expr = basewright_expr::parse("count(Entry, day, '2026-01-01')").unwrap();
    let result = basewright_expr::eval_with(&expr, &json!({}), &finder).unwrap();
    let after = db.reads();
    (result, db::Reads { queries: after.queries - before.queries, rows: after.rows - before.rows })
}

#[test]
fn a_lookup_without_limited_rules_reads_one_capped_page() {
    let (result, reads) = count_lookup_matches("amount > 0", false);
    assert_eq!(reads, db::Reads { queries: 1, rows: lookups::MAX_MATCHES as u64 + 1 });
    assert_eq!(result, Value::Null);
}

#[test]
fn a_limited_lookup_stops_at_its_scan_limit() {
    let (result, reads) = count_lookup_matches("amount > 0", true);
    assert_eq!(reads.rows, 800);
    assert_eq!(result, Value::Null);
}

#[test]
fn a_limited_lookup_pushes_translatable_row_access_into_sql() {
    let (result, reads) = count_lookup_matches("owner == user.name", true);
    assert_eq!(reads, db::Reads { queries: 1, rows: 1 });
    assert_eq!(result, 1);
}

#[test]
fn another_roles_limited_rule_does_not_expose_legacy_hidden_computed_fields() {
    let mut contract: Value = serde_yaml::from_str(CONTRACT).unwrap();
    contract["entities"]["Detail"]["access"] = json!([
        {"roles": ["staff"], "allow": ["read"], "where": "code == 'PUBLIC'"},
        {"roles": ["limited"], "allow": ["read"], "fields": ["code"]},
    ]);
    let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    for (entity, id, data) in [
        ("Detail", "detail", json!({"code": "PUBLIC", "name": "linked name"})),
        ("Entry", "entry", json!({"detail": "detail", "amount": 10})),
    ] {
        db.execute(&format!(r#"INSERT INTO "{entity}" (id, version, created_at, updated_at, data)
            VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"#),
            params![id, data.to_string()]).unwrap();
    }
    let mut app = App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None };
    let staff = Actor { roles: vec!["staff".into()], all_data: false, ..auth::dev_actor() };
    let list = route(&mut app, &staff, "GET", "/api/v1/records/Entry?limit=1", "").unwrap().1;
    let record = route(&mut app, &staff, "GET", "/api/v1/records/Entry/entry", "").unwrap().1;
    assert!(list["items"][0].get("caption").is_none(), "{list}");
    assert!(record.get("caption").is_none(), "{record}");
}

#[cfg(feature = "test-hooks")]
#[test]
fn filtering_on_a_conditionally_visible_field_bounds_candidate_reads() {
    let mut contract: Value = serde_yaml::from_str(CONTRACT).unwrap();
    contract["entities"]["Entry"]["access"] = json!([
        {"roles": ["staff"], "allow": ["read"], "fields": ["day"]},
        {"roles": ["staff"], "allow": ["read"], "where": "day == '2026-01-01'"},
    ]);
    let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    for i in 0..50 {
        db.execute(r#"INSERT INTO "Entry" (id, version, created_at, updated_at, data)
            VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"#,
            params![i.to_string(), json!({"day": "2026-01-02", "amount": 10}).to_string()]).unwrap();
    }
    let mut app = App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None };
    let actor = Actor { roles: vec!["staff".into()], all_data: false, ..auth::dev_actor() };
    let before = app.db.reads();
    views::set_record_cap(10);
    let result = route(&mut app, &actor, "GET", "/api/v1/records/Entry?amount=10&limit=1", "");
    views::set_record_cap(views::RECORD_CAP);
    assert_eq!(app.db.reads().rows - before.rows, 11);
    assert!(matches!(result, Err((422, "too_many_records", _, _))), "{result:?}");
}

#[cfg(feature = "test-hooks")]
#[test]
fn filtering_on_a_computed_field_with_limited_inputs_bounds_candidate_reads() {
    let mut contract: Value = serde_yaml::from_str(CONTRACT).unwrap();
    contract["entities"]["Detail"]["access"] = json!([
        {"roles": ["staff"], "allow": ["read"], "fields": ["code"]},
        {"roles": ["staff"], "allow": ["read"], "where": "code == 'PUBLIC'"},
    ]);
    let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    db.execute(r#"INSERT INTO "Detail" (id, version, created_at, updated_at, data)
        VALUES ('detail', 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?1)"#,
        params![json!({"code": "PRIVATE", "name": "Detail"}).to_string()]).unwrap();
    for i in 0..50 {
        db.execute(r#"INSERT INTO "Entry" (id, version, created_at, updated_at, data)
            VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"#,
            params![i.to_string(), json!({"detail": "detail"}).to_string()]).unwrap();
    }
    let mut app = App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None };
    let actor = Actor { roles: vec!["staff".into()], all_data: false, ..auth::dev_actor() };
    let before = app.db.reads();
    views::set_record_cap(10);
    let result = route(&mut app, &actor, "GET", "/api/v1/records/Entry?caption=DETAIL&limit=1", "");
    views::set_record_cap(views::RECORD_CAP);
    assert_eq!(app.db.reads().rows - before.rows, 11, "{result:?}");
    assert!(matches!(result, Err((422, "too_many_records", _, _))), "{result:?}");
}

#[test]
fn checking_visibility_of_a_stored_rollup_bounds_child_reads() {
    let mut contract: Value = serde_yaml::from_str(CONTRACT).unwrap();
    contract["entities"]["Parent"]["computed"] = json!({
        "entry_total": {"type": "number", "rollup": {"entity": "Entry", "via": "parent", "op": "sum", "field": "amount", "store": true}}
    });
    contract["entities"]["Entry"]["access"] = json!([
        {"roles": ["staff"], "allow": ["read"], "fields": ["parent", "amount"]},
    ]);
    let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    for i in 0..1_000 {
        db.execute(r#"INSERT INTO "Entry" (id, version, created_at, updated_at, data)
            VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"#,
            params![i.to_string(), json!({"parent": "parent", "amount": 10}).to_string()]).unwrap();
    }
    let actor = Actor { roles: vec!["staff".into()], all_data: false, ..auth::dev_actor() };
    let loader = lookups::Loader::new(&db, &contract);
    let links = access::Links::with_loader(&loader);
    let before = db.reads();
    let visible = access::field_visible(&links, &contract["entities"]["Parent"], &actor,
        &json!({"id": "parent"}), "entry_total");
    assert_eq!(db.reads().rows - before.rows, 800);
    assert!(!visible);
}
