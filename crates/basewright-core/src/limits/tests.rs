use super::*;
use crate::db::test_sqlite::Sqlite;

fn setup() -> Connection {
    let db = Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    crate::ensure_tables(&db, &json!({"entities":{}})).unwrap();
    db
}

#[test]
fn settings_are_per_database_and_do_not_write_on_every_open() {
    let db = setup();
    let host = |key: &str| match key {
        "BASEWRIGHT_MAX_RECORDS" => Some("8".into()),
        "BASEWRIGHT_MAX_FILES_MB" => Some("1.5".into()),
        "BASEWRIGHT_LIMIT_MESSAGE" => Some("  Enough  ".into()),
        _ => None,
    };
    configure(&db, true, host, |_| panic!()).unwrap();
    let changes = || {
        db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let n = changes();
    configure(&db, true, host, |_| panic!()).unwrap();
    assert_eq!(changes(), n);
    let site = json!({"iat":42,"limits":{"records":{"max":0,"message":"  Stop  "},"files":{"max":2000000}}});
    assert!(apply(&db, &site).unwrap());
    let report = usage(&db, &json!({})).unwrap();
    assert_eq!(report["limits"]["records"]["set_by"], "site");
    assert_eq!(report["limits"]["files"]["set_by"], "server");
    assert_eq!(report["limits_set"]["server"]["files"], 1572864);
    assert_eq!(records(&db, &Value::Null, 1, true).unwrap_err().2, "Stop");
    assert_eq!(upload(&db, 1572865).unwrap_err().2, "Enough");
    assert!(in_force(&setup()).unwrap().records.is_none());
    configure(&db, true, |_| None, |_| panic!()).unwrap();
    assert_eq!(in_force(&db).unwrap().files.unwrap().max, 2000000);
    configure(&db, false, |_| Some(" ".into()), |_| panic!()).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM _limits", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn invalid_settings_are_logged_by_name_and_the_marker_never_limits() {
    let db = setup();
    let warnings = std::cell::RefCell::new(Vec::new());
    configure(
        &db,
        true,
        |k| {
            Some(match k {
                "BASEWRIGHT_LIMIT_MESSAGE" => "a".repeat(301),
                "BASEWRIGHT_MAX_RECORDS" => "-1".into(),
                _ => "NaN".into(),
            })
        },
        |s| warnings.borrow_mut().push(s.to_string()),
    )
    .unwrap();
    assert_eq!(warnings.borrow().len(), 3);
    assert!(apply(&db, &json!({"iat":7,"limits":{}})).unwrap());
    let active = in_force(&db).unwrap();
    assert!(active.records.is_none() && active.files.is_none());
    assert_eq!(active.sources["site"], json!({"records":null,"files":null}));
    records(&db, &Value::Null, 1, true).unwrap();
    upload(&db, 1).unwrap();
    assert!(!apply(&db, &json!({"iat":6,"limits":{"records":{"max":0}}})).unwrap());
}

#[test]
fn messages_and_safe_integer_boundaries() {
    assert!(parse(&json!({"files":{"max":MAX},"records":null})).is_ok());
    assert!(parse(&json!({"files":{"max":MAX+1}})).is_err());
    assert!(parse(&json!({"files":{"max":1,"message":"é".repeat(300)}})).is_ok());
    for (max, records, expected) in [
        (1, true, "1 record."),
        (5000, true, "5,000 records"),
        (1, false, "1 byte for files"),
        (1023, false, "1023 bytes for files"),
        ((1 << 20) - 1, false, "1 MB for files"),
        (3 << 19, false, "1.5 MB for files"),
        ((1 << 30) - 1, false, "1 GB for files"),
        (1 << 30, false, "1 GB for files"),
        (5_000_000_000, false, "4.66 GB for files"),
    ] {
        let l = Limit {
            max,
            source: "server".into(),
            message: None,
        };
        let e = refusal(&l, records);
        assert_eq!((e.0, e.1, e.3), (403, "limit_reached", None));
        assert!(e.2.contains(expected), "{}", e.2);
    }
}

#[test]
fn a_busy_report_keeps_the_old_time_but_a_refusal_requires_a_real_count() {
    let db = setup();
    let c = json!({"entities":{"Example":{}}});
    crate::ensure_tables(&db, &c).unwrap();
    let start = 1_800_000_000_000;
    crate::set_time(Some(start));
    db.execute("INSERT INTO Example(id,data) VALUES ('a','{}')", [])
        .unwrap();
    let first = usage(&db, &c).unwrap();
    db.execute("INSERT INTO _record_counts(entity,n,counted) VALUES ('Gone',999,0)", [])
        .unwrap();
    assert_eq!(usage(&db, &c).unwrap()["records"]["total"], 1);
    db.execute("DELETE FROM _record_counts WHERE entity='Gone'", [])
        .unwrap();
    db.execute("UPDATE _record_counts SET n=8", []).unwrap();
    crate::set_time(Some(start + 86_401_000));
    db.execute_batch("PRAGMA query_only=ON").unwrap();
    let old = usage(&db, &c).unwrap();
    assert_eq!(old["records"]["counted_at"], first["records"]["counted_at"]);
    assert_eq!(old["records"]["total"], 8);
    assert!(counts(&db, &c, Some(HOUR), false).is_err());
    db.execute_batch("PRAGMA query_only=OFF").unwrap();
    assert_eq!(usage(&db, &c).unwrap()["records"]["total"], 1);
    crate::set_time(None);
}
