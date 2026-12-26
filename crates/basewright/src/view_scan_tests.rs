use crate::test_support::*;
use basewright_core::{access, db::Db, listing, views};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const CONTRACT: &str = r#"
roles:
  own: {title: Own}
  team: {title: Team}
  partial: {title: Partial}
entities:
  Customer:
    label: name
    fields:
      name: {type: text, read: [own, team]}
      owner: {type: text}
    access:
      - {roles: [own, team, partial], allow: [read], where: "owner == user.name"}
  Deal:
    fields:
      customer: {type: ref, entity: Customer}
      owner: {type: text}
      due: {type: date}
      stage: {type: text}
      amount: {type: number}
      secret: {type: number, read: [team]}
    computed:
      doubled: {type: number, expr: "amount * 2"}
    access:
      - {roles: [own], allow: [read], where: "owner == user.name"}
      - {roles: [team], allow: [read], where: "lower(owner) == 'a'"}
      - {roles: [partial], allow: [read], fields: [customer, owner, due]}
      - {roles: [partial], allow: [read], where: "owner == user.name"}
views:
  deals:
    on: Deal
    date: due
    filters: [owner, stage]
    where: "owner != 'c'"
    group_by: [customer]
    measures: {n: "count()", total: "sum(amount)", extra: "sum(secret)"}
  detail:
    on: Deal
    date: due
    filters: [owner, stage]
    where: "owner != 'c'"
    group_by: ["week(due)", "quarter(due)", "year(due)", customer.owner]
    measures:
      n: "count()"
      active: "count(stage == 'open')"
      volume: "sum(amount, stage == 'open')"
      mean: "avg(amount)"
      lo: "min(amount)"
      hi: "max(amount)"
      per: "ratio(volume, n)"
      share: "percent(active, n)"
  months:
    on: Deal
    group_by: ["month(due)"]
    measures: {n: "count()", total: "sum(amount)"}
"#;

#[test]
fn view_scan_reference() {
    check_reference();
}

#[test]
fn view_scan_small_batches() {
    listing::set_scan_batch(3);
    check_reference();
}

fn check_reference() {
    compare(open(CONTRACT));
    if let Some(pair) = pg(CONTRACT) {
        compare(pair);
    }
}

fn compare((db, mut c): (Db, Value)) {
    let entity = &c["entities"]["Deal"];
    assert!(matches!(
        access::read_sql(&db, &c, entity, &who("a", &["own"])),
        access::AccessSql::Pred(..)
    ));
    assert!(matches!(
        access::read_sql(&db, &c, entity, &who("a", &["team"])),
        access::AccessSql::Untranslatable
    ));
    let mut random = rng(421);
    for (id, name, owner) in [("x", "West", "a"), ("y", "East", "a"), ("z", "South", "b")] {
        insert_raw(
            &db,
            "Customer",
            id,
            Some("2026-01-01"),
            Some("2026-01-01"),
            &json!({"name":name,"owner":owner}).to_string(),
        );
    }
    for i in 0..540 {
        let day = format!("2026-01-{:02}", 1 + random.below(28));
        let data = json!({"owner":random.pick(&["a","b","c"]), "customer":random.pick(&["x","y","z","missing"]),
            "due":day,"stage":random.pick(&["open","closed"]),"amount":random.chance(80).then(|| random.below(40)), "secret":random.below(10)});
        let prefix = ["d", "D", "d-", "d_", "é"][i % 5];
        insert_raw(
            &db,
            "Deal",
            &format!("{prefix}{}", 539 - i),
            Some(&day),
            Some(&day),
            &data.to_string(),
        );
    }
    for actor in [
        root(),
        who("a", &["own"]),
        who("a", &["team"]),
        who("a", &["partial"]),
    ] {
        for i in 0..7 {
            let mut args = json!({});
            let mut query = String::from("labels=1&limit=1000");
            if i % 2 == 1 {
                let owner = random.pick(&["a", "b"]);
                args["owner"] = json!(owner);
                query.push_str(&format!("&owner={owner}"));
            }
            if i == 6 {
                args["stage"] = json!("open");
                query.push_str("&stage=open");
            }
            if i >= 2 && i != 4 {
                let from = format!("2026-01-{:02}", 1 + random.below(12));
                args["from"] = json!(from);
                args["to"] = json!("2026-01-21");
                query.push_str(&format!("&due.from={from}&due.to=2026-01-21"));
            }
            if i == 4 {
                args["to"] = json!("2026-01-08");
                query.push_str("&due.to=2026-01-08");
            }
            let list = listing::reference(&db, &c, &actor, "Deal", &c["entities"]["Deal"], &query)
                .unwrap();
            let mut groups = BTreeMap::<&str, Vec<&Value>>::new();
            for item in list["items"].as_array().unwrap() {
                if item["owner"] != "c" {
                    groups
                        .entry(item["customer"].as_str().unwrap())
                        .or_default()
                        .push(item);
                }
            }
            let out = views::run(&db, &c, &actor, "deals", &args).unwrap();
            assert_eq!(out["records"], groups.values().map(Vec::len).sum::<usize>());
            assert_eq!(out["groups_total"], groups.len());
            let hidden = groups.values().flatten().any(|r| {
                r.get("amount").is_none()
                    && r["owner"] == "b"
                    && actor.roles.iter().any(|s| s == "partial")
            });
            let total = out["measures"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["name"] == "total")
                .unwrap();
            assert_eq!(total["hidden"] == true, hidden);
            let mut detail = BTreeMap::new();
            for (&id, items) in &groups {
                let owner = match id {
                    "x" | "y" => Some("a"),
                    "z" if actor.all_data => Some("b"),
                    _ => None,
                };
                for &item in items {
                    let day: usize = item["due"].as_str().unwrap()[8..].parse().unwrap();
                    let week = format!("2026-W{:02}", (day + 2) / 7 + 1);
                    detail
                        .entry((week, owner))
                        .or_insert_with(Vec::new)
                        .push(item);
                }
            }
            let result = views::run(&db, &c, &actor, "detail", &args).unwrap();
            assert_eq!(result["groups_total"], detail.len());
            for row in result["rows"].as_array().unwrap() {
                let key = (
                    row["week(due)"].as_str().unwrap().to_owned(),
                    row["customer.owner"].as_str(),
                );
                let entries = &detail[&key];
                assert_eq!(row["quarter(due)"], "2026-Q1");
                assert_eq!(row["year(due)"], "2026");
                assert_eq!(row["n"], entries.len());
                if hidden {
                    assert!(row.get("active").is_none());
                    assert!(row.get("share").is_none());
                    continue;
                }
                let values: Vec<_> = entries
                    .iter()
                    .filter_map(|r| r["amount"].as_u64())
                    .collect();
                let open: Vec<_> = entries.iter().filter(|r| r["stage"] == "open").collect();
                let amounts: Vec<_> = open.iter().filter_map(|r| r["amount"].as_u64()).collect();
                let sum = amounts.iter().sum::<u64>() as f64;
                let count = entries.len() as f64;
                assert_eq!(row["active"], open.len());
                assert_eq!(row["volume"], sum);
                assert_eq!(row["volume_empty"], open.len() - amounts.len());
                assert_eq!(row["mean_empty"], entries.len() - values.len());
                assert_eq!(row["lo"], json!(values.iter().min()));
                assert_eq!(row["hi"], json!(values.iter().max()));
                let mean = values.iter().sum::<u64>() as f64 / values.len() as f64;
                assert_eq!(row["mean"], json!((mean * 10000.0).round() / 10000.0));
                assert_eq!(row["per"], (sum / count * 10000.0).round() / 10000.0);
                assert_eq!(
                    row["share"],
                    (open.len() as f64 / count * 100.0 * 100.0).round() / 100.0
                );
            }
            let mut expected = vec![];
            for (id, items) in groups {
                let mut row = json!({"customer":id,"n":items.len(),"n_empty":0});
                if let Some(label) = list["_labels"]["Customer"].get(id) {
                    row["customer_label"] = label.clone();
                }
                for (key, f) in [("total", "amount"), ("extra", "secret")] {
                    if (f == "amount" && hidden)
                        || (f == "secret"
                            && !actor.all_data
                            && !actor.roles.iter().any(|s| s == "team"))
                    {
                        continue;
                    }
                    let numbers: Vec<_> = items.iter().filter_map(|r| r[f].as_u64()).collect();
                    row[key] = json!(numbers.iter().sum::<u64>() as f64);
                    row[format!("{key}_empty")] = json!(items.len() - numbers.len());
                }
                expected.push(row);
                args["group"] = json!({"customer":id});
                let drill = views::run(&db, &c, &actor, "deals", &args).unwrap();
                assert_eq!(
                    drill["records"],
                    json!(items.iter().map(|r| &r["id"]).collect::<Vec<_>>())
                );
            }
            assert_eq!(out["rows"], json!(expected));
        }
    }
    c["entities"]["Deal"]["access"][0]["where"] = json!("true");
    for sort in [
        Value::Null,
        json!("customer"),
        json!("-customer"),
        json!("doubled"),
        json!("amount"),
        json!("-amount"),
        json!("secret"),
    ] {
        c["entities"]["Deal"]["sort"] = sort.clone();
        let actor = if sort == "amount" {
            who("a", &["partial"])
        } else {
            who("a", &["own"])
        };
        let list = listing::reference(&db, &c, &actor, "Deal", &c["entities"]["Deal"], "limit=500")
            .unwrap();
        let drill = views::run(
            &db,
            &c,
            &actor,
            "months",
            &json!({"group":{"month(due)":"2026-01"}}),
        )
        .unwrap();
        assert_eq!(drill["truncated"], true);
        assert_eq!(
            drill["records"],
            json!(list["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| &r["id"])
                .collect::<Vec<_>>()),
            "{sort}"
        );
    }
}

#[test]
fn view_scan_ref_labels_after_limit() {
    let (db, mut c) = open(CONTRACT);
    for i in 0..10 {
        let id = format!("c{i}");
        let customer = json!({"name": format!("Customer {i}"), "owner":"a"});
        let deal = json!({"owner":"a", "customer":id});
        insert_raw(
            &db,
            "Customer",
            &id,
            Some("2026-01-01"),
            Some("2026-01-01"),
            &customer.to_string(),
        );
        insert_raw(
            &db,
            "Deal",
            &format!("d{i}"),
            Some("2026-01-01"),
            Some("2026-01-01"),
            &deal.to_string(),
        );
    }
    c["views"]["deals"]["limit"] = json!(1);
    c["views"]["deals"]["sort"] = json!("-customer");
    let before = db.reads();
    let out = views::run(&db, &c, &root(), "deals", &json!({})).unwrap();
    assert_eq!(out["groups_total"], 10);
    assert_eq!(out["rows"][0]["customer_label"], "Customer 9");
    assert_eq!(db.reads().rows - before.rows, 11);
}

#[test]
fn view_scan_skips_unreadable_rows() {
    listing::set_scan_batch(3);
    unreadable_rows(open(CONTRACT));
    if let Some(pair) = pg(CONTRACT) {
        unreadable_rows(pair);
    }
}

fn unreadable_rows((db, mut c): (Db, Value)) {
    c["views"]["totals"] = json!({
        "on":"Deal", "group_by":[], "measures":{"n":"count()", "total":"sum(amount)"}
    });
    let day = Some("2026-01-01");
    // The whole second batch lacks a timestamp. The next batch must still run.
    for i in 0..7 {
        let (created, updated) = match i {
            3 | 5 => (None, day),
            4 => (day, None),
            _ => (day, day),
        };
        let data = json!({"due":"2026-01-01","amount":i + 1});
        insert_raw(
            &db,
            "Deal",
            &format!("d{i}"),
            created,
            updated,
            &data.to_string(),
        );
    }
    views::set_candidate_cap(6);
    let error = views::run(&db, &c, &root(), "totals", &json!({})).unwrap_err();
    assert_eq!(error.1, "too_many_records");
    views::set_candidate_cap(views::CANDIDATE_CAP);

    let totals = views::run(&db, &c, &root(), "totals", &json!({})).unwrap();
    assert_eq!(totals["records"], 4);
    assert_eq!(
        totals["rows"],
        json!([{"n":4,"n_empty":0,"total":13.0,"total_empty":0}])
    );

    let grouped = views::run(&db, &c, &root(), "months", &json!({})).unwrap();
    assert_eq!(grouped["records"], 4);
    assert_eq!(
        grouped["rows"],
        json!([{"month(due)":"2026-01","n":4,"n_empty":0,"total":13.0,"total_empty":0}])
    );

    let drill = views::run(
        &db,
        &c,
        &root(),
        "months",
        &json!({"group":{"month(due)":"2026-01"}}),
    )
    .unwrap();
    assert_eq!(
        drill,
        json!({"records":["d0","d1","d2","d6"],"truncated":false})
    );
}

#[test]
fn view_scan_limits() {
    limits(open(CONTRACT));
    if let Some(pair) = pg(CONTRACT) {
        limits(pair);
    }
}

fn limits((db, c): (Db, Value)) {
    listing::set_scan_batch(3);
    for i in 0..7 {
        let data = json!({"customer":format!("c{i}"),"owner":if i==0 {"a"} else {"b"},"due":"2026-01-01","amount":1});
        insert_raw(
            &db,
            "Deal",
            &format!("d{i}"),
            Some("2026-01-01"),
            Some("2026-01-01"),
            &data.to_string(),
        );
    }
    let actor = who("a", &["own"]);
    views::set_candidate_cap(6);
    let error = views::run(&db, &c, &actor, "deals", &json!({})).unwrap_err();
    assert_eq!(
        error,
        (
            422,
            "too_many_records",
            "this view reads more than 6 records: narrow it with from/to".into(),
            None
        )
    );
    let out = views::run(&db, &c, &actor, "deals", &json!({"owner":"a"})).unwrap();
    assert_eq!(out["records"], 1);
    // A failed second page must discard the first page and its count.
    views::set_candidate_cap(7);
    listing::set_strategy(listing::Strategy::SqlError);
    let retried = views::run(&db, &c, &root(), "deals", &json!({"owner":"b"})).unwrap();
    listing::set_strategy(listing::Strategy::Auto);
    assert_eq!(retried["records"], 6);
    assert_eq!(retried["groups_total"], 6);
    views::set_candidate_cap(views::CANDIDATE_CAP);
    views::set_group_cap(3);
    let error = views::run(&db, &c, &root(), "deals", &json!({})).unwrap_err();
    assert_eq!(
        error,
        (
            422,
            "too_many_groups",
            "this view has more than 3 groups: group by fewer fields".into(),
            None
        )
    );
    assert_eq!(
        views::run(&db, &c, &actor, "deals", &json!({})).unwrap()["groups_total"],
        1
    );
    views::set_group_cap(views::GROUP_CAP);
}

#[test]
fn view_scan_above_old_limit() {
    above_limit(open(CONTRACT));
    if let Some(pair) = pg(CONTRACT) {
        above_limit(pair);
    }
}

fn above_limit((db, c): (Db, Value)) {
    db.execute_batch(r#"WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<20001)
        INSERT INTO "Deal" (id,version,created_at,updated_at,data)
        SELECT 'd'||CAST(i AS TEXT),1,'2026-01-01','2026-01-01','{"amount":2,"due":"2026-01-01"}' FROM seq"#).unwrap();
    let out = views::run(&db, &c, &root(), "months", &json!({})).unwrap();
    assert_eq!(
        out["rows"],
        json!([{"month(due)":"2026-01","n":20001,"n_empty":0,"total":40002.0,"total_empty":0}])
    );
}

#[cfg(unix)]
fn peak_bytes() -> i64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // getrusage writes the structure on success. macOS reports bytes.
    unsafe {
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()), 0);
        usage.assume_init().ru_maxrss * if cfg!(target_os = "macos") { 1 } else { 1024 }
    }
}

#[test]
#[ignore]
#[cfg(unix)]
fn view_scan_timing() {
    let path = std::env::temp_dir().join(format!(
        "view-scan-{}-{}.sqlite",
        std::process::id(),
        basewright_core::now()
    ));
    assert!(!path.exists());
    let db = crate::backends::open(path.to_str().unwrap()).unwrap();
    let c = basewright_core::changes::parse_and_check(CONTRACT).unwrap();
    basewright_core::ensure_tables(&db, &c).unwrap();
    for count in [19000, 200000] {
        db.execute_batch(&format!(r#"WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<{count})
            INSERT OR IGNORE INTO "Deal" (id,version,created_at,updated_at,data)
            SELECT 'd'||CAST(i AS TEXT),1,'2026-01-01','2026-01-01',json_object('amount',2,'due',printf('2026-%02d-01',1+i%12)) FROM seq"#)).unwrap();
        let before = peak_bytes();
        let mut best = u128::MAX;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let out = views::run(&db, &c, &root(), "months", &json!({})).unwrap();
            best = best.min(start.elapsed().as_millis());
            assert_eq!(out["records"], count);
            assert_eq!(
                out["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["total"].as_f64().unwrap())
                    .sum::<f64>(),
                2.0 * count as f64
            );
        }
        eprintln!(
            "{count}: {best} ms, peak growth {} bytes",
            peak_bytes() - before
        );
    }
    drop(db);
    std::fs::remove_file(path).unwrap();
}
