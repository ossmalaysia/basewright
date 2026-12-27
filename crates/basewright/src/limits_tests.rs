//! The same writes, counts and rollbacks on the two native databases.
use crate::test_support::{open, pg, root, who};
use basewright_core::{handle, limits, params, parts, Connection};
use serde_json::{json, Value};

const C: &str = r#"
app: { name: limits }
entities:
  Note:
    fields:
      title: { type: text, required: true }
  Task:
    fields:
      title: { type: text }
"#;

pub(crate) fn set(db: &Connection, n: i64) {
    limits::configure(
        db,
        true,
        |k| (k == "BASEWRIGHT_MAX_RECORDS").then(|| n.to_string()),
        |_| panic!(),
    )
    .unwrap();
}

pub(crate) fn n(db: &Connection) -> i64 {
    db.query_row(
        "SELECT CAST(COALESCE(SUM(n),0) AS BIGINT) FROM _record_counts",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

pub(crate) fn counted(db: &Connection, entity: &str) -> i64 {
    db.query_row("SELECT counted FROM _record_counts WHERE entity=?1", params![entity], |r| r.get(0))
        .unwrap()
}

#[test]
fn sqlite() {
    exercise(open(C));
}

#[test]
fn postgres() {
    if let Some(pair) = pg(C) {
        exercise(pair);
    }
}

fn exercise((db, c): (Connection, Value)) {
    let call =
        |m: &str, p: &str, b: Value| handle(&db, &c, &root(), m, &format!("/api/v1/{p}"), &b.to_string()).map(|v| v.1);
    let add = || call("POST", "records/Note", json!({"title":"one"}));
    let remove = |id: &Value| call("DELETE", &format!("records/Note/{}", id.as_str().unwrap()), Value::Null).unwrap();
    let usage = || call("GET", "usage", Value::Null).unwrap();
    let a = add().unwrap();
    remove(&a["id"]);
    let a = add().unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM _record_counts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    set(&db, 2);
    let b = add().unwrap();
    assert_eq!(n(&db), 2);
    let e = add().unwrap_err();
    assert_eq!((e.0, e.1, e.3), (403, "limit_reached", None));
    assert!(e.2.contains("2 records"));
    assert_eq!(n(&db), 2);
    assert_eq!(usage()["limits"]["records"]["reached"], true);
    assert!(usage()["database"]["bytes"].is_number());
    assert_eq!(usage()["records"]["by_type"]["Task"], 0);
    assert!(call("POST", "records/Note", json!({})).unwrap_err().0 != 403);
    assert_eq!(n(&db), 2);
    assert_eq!(
        handle(&db, &c, &who("member", &[]), "GET", "/api/v1/usage", "")
            .unwrap_err()
            .0,
        403
    );
    set(&db, 1);
    call(
        "PATCH",
        &format!("records/Note/{}", a["id"].as_str().unwrap()),
        json!({"title":"updated"}),
    )
    .unwrap();
    assert_eq!(add().unwrap_err().0, 403);
    remove(&a["id"]);
    assert_eq!(n(&db), 1);
    let b_id = b["id"].as_str().unwrap();
    let post = json!({"method":"POST","path":"/api/v1/records/Note","body":{"title":"new"}});
    let delete = |id: &str| json!({"method":"DELETE","path":format!("/api/v1/records/Note/{id}")});
    let batch = |ops: Value| parts::batch(&db, &c, &root(), &json!({"operations":ops}).to_string()).unwrap();
    let failed = batch(json!([post, post, delete(b_id)]));
    assert_eq!(failed.0, 403);
    assert_eq!(failed.1["error"]["operation"], 1);
    assert_eq!(n(&db), 1);
    assert_eq!(
        call("GET", "records/Note", Value::Null).unwrap()["items"][0]["id"],
        b_id
    );
    set(&db, 2);
    let d = add().unwrap();
    assert_eq!(
        batch(json!([post, delete(b_id), delete(d["id"].as_str().unwrap())])).0,
        200
    );
    assert_eq!(n(&db), 1);

    let clock = basewright_core::unix_millis();
    basewright_core::set_time(Some(clock + 3_601_000));
    db.execute("UPDATE _record_counts SET n=99 WHERE entity='Note'", [])
        .unwrap();
    let fresh = add().unwrap();
    assert_eq!(n(&db), 2);
    let at = usage()["records"]["counted_at"].clone();
    assert_eq!(add().unwrap_err().0, 403);
    assert_eq!(usage()["records"]["counted_at"], at);
    remove(&fresh["id"]);

    basewright_core::set_time(Some(clock + 7_202_000));
    db.execute("UPDATE _record_counts SET n=99 WHERE entity='Note'", [])
        .unwrap();
    // A stale overestimate must not turn a batch that fits into a refusal.
    assert_eq!(batch(json!([post])).0, 200);
    assert_eq!(n(&db), 2);
    let notes = || call("GET", "records/Note", Value::Null).unwrap()["items"].clone();
    let before = notes();
    assert_eq!(before.as_array().unwrap().len(), 2);
    let full = clock + 10_803_000;
    assert!(counted(&db, "Note") < (full / 1000) as i64 - 3600);
    for at in [full, full + 10_000] {
        basewright_core::set_time(Some(at));
        let (code, r) = batch(json!([post]));
        assert_eq!(code, 403, "{r}");
        assert_eq!(r["error"]["code"], "limit_reached");
        assert_eq!(notes(), before);
        assert_eq!(n(&db), 2);
        // The first recount survives rollback. The second refusal reuses it.
        assert_eq!(counted(&db, "Note"), (full / 1000) as i64);
    }
    db.execute("UPDATE _record_counts SET n=0 WHERE entity='Note'", [])
        .unwrap();
    basewright_core::set_time(Some(full + 86_401_000));
    assert_eq!(usage()["records"]["total"], 2);
    basewright_core::set_time(None);
}

// A refusal on a backend without rollback must precede even the number
// reservation. Include every column of every table, including system state.
fn dump(db: &Connection) -> Vec<(String, Vec<String>)> {
    let names = db
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name <> '_record_counts' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap();
    names
        .map(|name| {
            let name = name.unwrap();
            let mut q = db
                .prepare(&format!("SELECT * FROM \"{}\"", name.replace('"', "\"\"")))
                .unwrap();
            let mut rows = q
                .query_map([], |r| Ok(format!("{:?}", r.0)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rows.sort();
            (name, rows)
        })
        .collect()
}

#[test]
fn a_refusal_without_rollback_consumes_nothing() {
    let db = crate::backends::open_without_transactions(":memory:").unwrap();
    let c = basewright_core::changes::parse_and_check(crate::numbering_tests::CONTRACT).unwrap();
    basewright_core::ensure_tables(&db, &c).unwrap();
    let save = || {
        handle(
            &db,
            &c,
            &root(),
            "POST",
            "/api/v1/records/Quotation",
            r#"{"title":"One"}"#,
        )
    };
    save().unwrap();
    set(&db, 1);
    let before = dump(&db);
    let count_row = || {
        db.query_row("SELECT counted FROM _record_counts WHERE entity='Quotation'", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let at = basewright_core::unix_millis();
    for i in 0..2 {
        basewright_core::set_time(Some(at + i * 10000));
        assert_eq!(save().unwrap_err().1, "limit_reached");
        assert_eq!(dump(&db), before);
        assert_eq!(count_row(), (at / 1000) as i64);
        assert_eq!(n(&db), 1);
    }
    basewright_core::set_time(Some(at + 3_601_000));
    assert_eq!(save().unwrap_err().0, 403);
    assert!(count_row() > (at / 1000) as i64);
    assert_eq!(dump(&db), before);
    basewright_core::set_time(None);
    set(&db, 0);
    db.execute("DELETE FROM _record_counts", params![]).unwrap();
    let before = dump(&db);
    assert_eq!(save().unwrap_err().0, 403);
    assert_eq!(dump(&db), before);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM _record_counts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
