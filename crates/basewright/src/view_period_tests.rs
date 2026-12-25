use crate::test_support::*;
use basewright_core::{cases, db::Db, handle, set_time, views};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: {timezone: "+08:00"}
roles:
  own: {title: Own}
  limited: {title: Limited}
  partial: {title: Partial}
entities:
  Customer:
    label: title
    fields:
      title: {type: text}
    access:
      - {roles: [limited], allow: [read], where: "title == user.name"}
  Deal:
    fields:
      customer: {type: ref, entity: Customer}
      due: {type: date}
      at: {type: datetime}
      period: {type: text}
      owner: {type: text}
      amount: {type: number}
      secret: {type: number, read: [partial]}
    access:
      - {roles: [own], allow: [read], where: "owner == user.name"}
      - {roles: [limited], allow: [read]}
      - {roles: [partial], allow: [read], fields: [owner, due, at, period]}
      - {roles: [partial], allow: [read], where: "owner == user.name"}
views:
  deals:
    on: Deal
    date: due
    period: this_month
    compare: previous_period
    measures:
      n: "count()"
      total: "sum(amount)"
      mean: "avg(amount)"
      won: "count(amount > 0)"
      rate: "percent(won, n)"
      restricted: "sum(secret)"
  plain:
    on: Deal
    date: due
    measures: {n: "count()"}
  legacy:
    on: Deal
    filters: [period]
    measures: {n: "count()"}
"#;

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        set_time(None);
        views::set_group_cap(views::GROUP_CAP);
        views::set_candidate_cap(views::CANDIDATE_CAP);
    }
}

fn clock(day: &str) {
    let y = day[..4].parse().unwrap();
    let m = day[5..7].parse().unwrap();
    let d = day[8..].parse().unwrap();
    let days = basewright_expr::time::days_from_civil(y, m, d);
    // The preceding UTC day, just after local midnight.
    set_time(Some((days * 86400 - 7 * 3600) as u64 * 1000));
}

fn each(test: fn(Db, Value)) {
    let _reset = Reset;
    for (db, c) in [Some(open(CONTRACT)), pg(CONTRACT)].into_iter().flatten() {
        clock("2026-12-25");
        insert_raw(
            &db,
            "Customer",
            "b",
            Some("2026-01-01"),
            Some("2026-01-01"),
            &json!({"title":"Earlier"}).to_string(),
        );
        for (id, day, owner, amount, period) in [
            ("a", "2026-11-01", "b", 10, "base"),
            ("b", "2026-11-25", "b", 0, "old"),
            ("c", "2026-11-26", "b", 88, "late"),
            ("d", "2026-12-01", "a", 15, "base"),
            ("e", "2026-12-25", "a", 5, "new"),
            ("f", "2026-12-31", "a", 80, "new"),
        ] {
            let at = format!("{day}T00:00:00+08:00");
            let utc = basewright_expr::normalize_datetime(&at).unwrap();
            insert_raw(&db,"Deal",id,Some(&utc),Some(&utc),&json!({"customer":owner,"due":day,"at":utc,"owner":owner,"amount":amount,"period":period,"secret":1234}).to_string());
        }
        test(db, c);
    }
}

fn run(db: &Db, c: &Value, args: Value) -> Value {
    views::run(db, c, &root(), "deals", &args).unwrap()
}

#[test]
fn view_period_ranges() {
    each(|db, c| {
        for (today, name, from, to) in [
            ("2024-02-29", "today", "2024-02-29", "2024-02-29"),
            ("2021-01-01", "this_week", "2020-12-28", "2021-01-03"),
            ("2027-01-01", "last_week", "2026-12-21", "2026-12-27"),
            ("2026-12-31", "this_month", "2026-12-01", "2026-12-31"),
            ("2024-03-01", "last_month", "2024-02-01", "2024-02-29"),
            ("2026-12-25", "this_quarter", "2026-10-01", "2026-12-31"),
            ("2027-01-01", "last_quarter", "2026-10-01", "2026-12-31"),
            ("2026-01-01", "this_year", "2026-01-01", "2026-12-31"),
            ("2025-01-01", "last_year", "2024-01-01", "2024-12-31"),
            ("2027-01-01", "last_7_days", "2026-12-26", "2027-01-01"),
            ("2024-03-01", "last_30_days", "2024-02-01", "2024-03-01"),
            ("2024-03-30", "last_90_days", "2024-01-01", "2024-03-30"),
            ("2024-02-20", "last_12_months", "2023-03-01", "2024-02-29"),
        ] {
            clock(today);
            let out = run(&db, &c, json!({"period":name}));
            let mut expected = json!({"field":"due","period":name,"from":from,"to":to});
            if from <= today && today < to {
                expected["compared_to"] = json!(today);
            } else {
                assert!(out["date"].get("compared_to").is_none());
            }
            assert_eq!(out["date"], expected);
        }
    });
}

#[test]
fn view_period_named_shifts() {
    each(|db, mut c| {
        // Each fixed-day range starts on the first. Wednesday cuts the week short.
        for (name, today, start, end) in [
            ("today", "2026-06-01", "2026-05-31", "2026-05-31"),
            ("last_7_days", "2026-06-07", "2026-05-25", "2026-05-31"),
            ("last_30_days", "2026-03-30", "2026-01-30", "2026-02-28"),
            ("last_90_days", "2026-03-31", "2025-10-03", "2025-12-31"),
            ("this_week", "2026-06-03", "2026-05-25", "2026-05-27"),
            ("last_week", "2026-06-10", "2026-05-25", "2026-05-31"),
            ("this_month", "2026-06-03", "2026-05-01", "2026-05-03"),
            ("last_month", "2026-06-03", "2026-04-01", "2026-04-30"),
            ("this_quarter", "2026-06-03", "2026-01-01", "2026-03-03"),
            ("this_quarter", "2026-11-03", "2026-07-01", "2026-08-03"),
            ("last_quarter", "2026-06-03", "2025-10-01", "2025-12-31"),
            ("this_year", "2026-06-03", "2025-01-01", "2025-06-03"),
            ("last_year", "2026-06-03", "2024-01-01", "2024-12-31"),
            ("last_12_months", "2026-06-03", "2024-07-01", "2025-06-03"),
        ] {
            clock(today);
            let out = run(&db, &c, json!({"period":name}));
            assert_eq!(
                out["compare"],
                json!({"to":"previous_period","from":start,"to_date":end}),
                "{name}"
            );
        }
        clock("2026-06-03");
        c["views"]["deals"]["period"] = json!("this_week");
        let default = run(&db, &c, json!({}));
        assert_eq!(default["compare"]["from"], "2026-05-25");
        let explicit = run(&db, &c, json!({"from":"2026-06-01","to":"2026-06-07"}));
        assert_eq!(
            explicit["compare"],
            json!({"to":"previous_period","from":"2026-05-01","to_date":"2026-05-03"})
        );
        c["views"]["deals"]["compare"] = json!("previous_year");
        let year = run(&db, &c, json!({}));
        assert_eq!(
            year["compare"],
            json!({"to":"previous_year","from":"2025-06-01","to_date":"2025-06-03"})
        );
    });
}

#[test]
fn view_period_shifts() {
    each(|db, mut c| {
        clock("2026-11-30");
        for (from, start, end) in [
            ("2026-10-01", "2026-07-01", "2026-08-31"),
            ("2026-11-28", "2026-11-25", "2026-11-27"),
        ] {
            let out = run(&db, &c, json!({"from":from,"to":"2026-12-31"}));
            assert_eq!(
                out["compare"],
                json!({"to":"previous_period","from":start,"to_date":end}),
                "{from}"
            );
        }
        clock("2030-01-01");
        for (mode, from, to, start, end) in [
            (
                "previous_period",
                "2026-12-01",
                "2026-12-25",
                "2026-11-01",
                "2026-11-25",
            ),
            (
                "previous_period",
                "2026-10-01",
                "2026-12-31",
                "2026-07-01",
                "2026-09-30",
            ),
            (
                "previous_period",
                "2025-03-01",
                "2025-03-31",
                "2025-02-01",
                "2025-02-28",
            ),
            (
                "previous_period",
                "2024-03-01",
                "2024-03-30",
                "2024-02-01",
                "2024-02-29",
            ),
            (
                "previous_period",
                "2024-03-02",
                "2024-03-05",
                "2024-02-27",
                "2024-03-01",
            ),
            (
                "previous_period",
                "2024-03-02",
                "2024-03-02",
                "2024-03-01",
                "2024-03-01",
            ),
            (
                "previous_year",
                "2024-02-29",
                "2024-02-29",
                "2023-02-28",
                "2023-02-28",
            ),
            (
                "previous_year",
                "2027-02-01",
                "2027-02-28",
                "2026-02-01",
                "2026-02-28",
            ),
            (
                "previous_year",
                "2025-02-01",
                "2025-02-28",
                "2024-02-01",
                "2024-02-29",
            ),
            (
                "previous_year",
                "2024-02-29",
                "2024-03-02",
                "2023-02-28",
                "2023-03-02",
            ),
        ] {
            c["views"]["deals"]["compare"] = json!(mode);
            let out = run(&db, &c, json!({"from":from,"to":to}));
            assert_eq!(
                out["compare"],
                json!({"to":mode,"from":start,"to_date":end}),
                "{from} {to}"
            );
        }
    });
}

#[test]
fn view_period_bounds_and_drill() {
    each(|db, mut c| {
        for field in ["due", "at"] {
            c["views"]["deals"]["date"] = json!(field);
            for (query, args, count) in [
                ("", json!({}), 3),
                ("period=last_month", json!({"period":"last_month"}), 3),
                ("period=today", json!({"period":"today"}), 1),
                ("period=all", json!({"period":"all"}), 6),
                ("from=2026-12-25", json!({"from":"2026-12-25"}), 2),
                ("to=2026-11-01", json!({"to":"2026-11-01"}), 1),
            ] {
                let out = run(&db, &c, args.clone());
                assert_eq!(out["records"], count, "{out}");
                if query.starts_with("from=") || query.starts_with("to=") || query == "period=all" {
                    assert_eq!(out["compare"], Value::Null);
                    assert!(out["rows"][0].get("_previous").is_none());
                }
                let path = format!("/api/v1/views/deals?{query}");
                assert_eq!(
                    handle(&db, &c, &root(), "GET", &path, "").unwrap(),
                    (200, out)
                );
            }
            c["views"]["deals"]["group_by"] = json!(["period"]);
            for (query, args, ids) in [
                (
                    "group.period=base",
                    json!({"group":{"period":"base"}}),
                    json!(["d"]),
                ),
                (
                    "period=last_month&group.period=base",
                    json!({"period":"last_month","group":{"period":"base"}}),
                    json!(["a"]),
                ),
            ] {
                let out = run(&db, &c, args);
                assert_eq!(out["records"], ids);
                let path = format!("/api/v1/views/deals?{query}");
                assert_eq!(
                    handle(&db, &c, &root(), "GET", &path, "").unwrap(),
                    (200, out)
                );
            }
            c["views"]["deals"]["group_by"] = json!([]);
        }
        for (first, last, valid) in [
            ("2026-11-30T16:00:00Z", "2026-12-25T15:59:59Z", true),
            ("2026-11-30T16:00:01Z", "2026-12-25T15:59:59Z", false),
            ("2026-12-01", "2026-12-25T16:00:00Z", false),
        ] {
            let out = run(&db, &c, json!({"from":first,"to":last}));
            assert_eq!(out["compare"].is_object(), valid, "{out}");
            if valid {
                assert_eq!(out["compare"]["to_date"], "2026-11-25");
                assert_eq!(
                    out["date"],
                    json!({"field":"at","from":"2026-12-01","to":"2026-12-25"})
                );
            }
        }
    });
}

#[test]
fn view_period_figures() {
    each(|db, mut c| {
        let out = run(&db, &c, json!({}));
        assert_eq!(
            out["compare"],
            json!({"to":"previous_period","from":"2026-11-01","to_date":"2026-11-25"})
        );
        assert_eq!(
            out["date"],
            json!({"field":"due","period":"this_month","from":"2026-12-01","to":"2026-12-31","compared_to":"2026-12-25"})
        );
        let row = &out["rows"][0];
        assert_eq!(row["total"], 100.0);
        assert_eq!(row["_previous"]["total"], 10.0);
        assert_eq!(row["_change"]["total"], 100.0);
        assert_eq!(row["_change"]["rate"], 50.0);
        assert_eq!(row["_change"]["n"], 0.0);
        assert!(out["measures"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "rate" && m["change"] == "points"));
        let open = run(&db, &c, json!({"from":"2026-12-01"}));
        assert_eq!(open["compare"], Value::Null);
        assert!(open["date"].get("compared_to").is_none());
        c["views"]["deals"]
            .as_object_mut()
            .unwrap()
            .remove("compare");
        let plain = run(&db, &c, json!({}));
        let mut main = row.clone();
        main.as_object_mut()
            .unwrap()
            .retain(|k, _| !k.starts_with('_'));
        assert_eq!(main, plain["rows"][0]);
        assert_eq!(plain["records"], out["records"]);
        assert!(plain.get("compare").is_none());
        assert!(plain["date"].get("compared_to").is_none());
    });
}

#[test]
fn view_period_groups_and_limits() {
    each(|db, mut c| {
        c["views"]["deals"]["group_by"] = json!(["period"]);
        let out = run(&db, &c, json!({}));
        let rows = &out["rows"];
        assert_eq!(rows[0]["period"], "base");
        assert_eq!(rows[1]["period"], "new");
        assert_eq!(rows[1]["_previous"]["n"], 0);
        assert_eq!(rows[1]["_change"]["n"], Value::Null);
        assert_eq!(rows[2]["period"], "old");
        assert_eq!(rows[2]["n"], 0);
        assert_eq!(rows[2]["total"], 0.0);
        assert_eq!(rows[2]["total_empty"], 0);
        assert_eq!(rows[2]["mean"], Value::Null);
        assert_eq!(rows[2]["_change"]["total"], Value::Null);
        assert_eq!(rows[2]["_change"]["n"], -100.0);
        c["views"]["deals"]["sort"] = json!("n");
        c["views"]["deals"]["limit"] = json!(1);
        let limited = run(&db, &c, json!({}));
        assert_eq!(limited["groups_total"], 3);
        assert_eq!(limited["rows"], json!([rows[2]]));
        views::set_group_cap(3);
        assert_eq!(
            views::run(&db, &c, &root(), "deals", &json!({}))
                .unwrap_err()
                .1,
            "too_many_groups"
        );
        views::set_group_cap(views::GROUP_CAP);
        views::set_candidate_cap(4);
        assert_eq!(
            views::run(&db, &c, &root(), "deals", &json!({}))
                .unwrap_err()
                .1,
            "too_many_records"
        );
        let drill = run(&db, &c, json!({"group":{"period":"base"}}));
        assert_eq!(drill["records"], json!(["d"]));
        views::set_candidate_cap(views::CANDIDATE_CAP);
    });
}

#[test]
fn view_period_access() {
    each(|db, mut c| {
        let out = views::run(&db, &c, &who("a", &["own"]), "deals", &json!({})).unwrap();
        assert_eq!(out["records"], 3);
        assert_eq!(out["rows"][0]["_previous"]["n"], 0);
        for (role, name) in [("limited", "restricted"), ("partial", "total")] {
            let actor = who("a", &[role]);
            let mut plain = c.clone();
            let listed = |contract: &Value| {
                let list = views::list(contract, &actor);
                list.iter().find(|item| item["name"] == "deals").unwrap()["measures"].clone()
            };
            plain["views"]["deals"]
                .as_object_mut()
                .unwrap()
                .remove("period");
            assert_eq!(listed(&c), listed(&plain));
            plain["views"]["deals"]
                .as_object_mut()
                .unwrap()
                .remove("compare");
            let mut measures = listed(&c);
            // Point changes are described only when comparison is configured.
            for item in measures.as_array_mut().unwrap() {
                item.as_object_mut().unwrap().remove("change");
            }
            assert_eq!(measures, listed(&plain));
            let served = |contract: &Value| {
                basewright_core::access::contract_for(contract, &actor)["views"]["deals"]
                    ["measures"]
                    .clone()
            };
            assert_eq!(served(&c), served(&plain));
            assert_eq!(served(&c).get(name).is_some(), role == "partial");
            let current =
                views::run(&db, &c, &actor, "deals", &json!({"from":"2026-12-01"})).unwrap();
            if role == "partial" {
                assert_eq!(current["rows"][0]["total"], 100.0);
            }
            let out = views::run(&db, &c, &actor, "deals", &json!({})).unwrap();
            let row = &out["rows"][0];
            for key in [name, &format!("{name}_empty")] {
                assert!(row.get(key).is_none(), "{out}");
            }
            for section in ["_previous", "_change"] {
                assert!(row[section].get(name).is_none());
            }
            assert!(out["measures"]
                .as_array()
                .unwrap()
                .contains(&json!({"name":name,"hidden":true})));
            if role == "partial" {
                assert!(row.get("rate").is_none());
            }
        }
        c["views"]["deals"]["group_by"] = json!(["customer"]);
        let out = run(&db, &c, json!({}));
        assert_eq!(out["rows"][1]["customer_label"], "Earlier");
        let limited = views::run(&db, &c, &who("a", &["limited"]), "deals", &json!({})).unwrap();
        assert!(!limited.to_string().contains("Earlier"));
        assert_eq!(limited["rows"][1]["customer_label"], Value::Null);
        c["views"]["deals"]["group_by"] = json!([]);
        c["views"]["deals"]["sort"] = json!("-total");
        let err = views::run(&db, &c, &who("a", &["partial"]), "deals", &json!({})).unwrap_err();
        assert_eq!((err.0, err.2), (404, "no such view".into()));
    });
}

#[test]
fn view_period_validation() {
    each(|db, mut c| {
        let names="period must be one of: today, this_week, last_week, this_month, last_month, this_quarter, last_quarter, this_year, last_year, last_7_days, last_30_days, last_90_days, last_12_months, all";
        for (name, args, message) in [
            ("plain", json!({"period":"invalid"}), names),
            ("plain", json!({"period":1}), names),
            (
                "deals",
                json!({"period":"all","from":"2026-01-01"}),
                "period cannot be used with from or to",
            ),
            (
                "deals",
                json!({"period":"today","to":"2026-01-01"}),
                "period cannot be used with from or to",
            ),
            (
                "plain",
                json!({"compare":"previous_period"}),
                "unknown argument `compare`",
            ),
        ] {
            let err = views::run(&db, &c, &root(), name, &args).unwrap_err();
            assert_eq!((err.0, err.2.as_str()), (400, message));
        }
        c["views"]["undated"] = json!({"on":"Deal","measures":{"n":"count()"}});
        c["views"]["schedule"] = json!({"on":"Deal","layout":"calendar","calendar":{"date":"due"}});
        for (name, message) in [
            ("undated", "period: this view has no date field"),
            ("schedule", "period is not allowed for a calendar"),
        ] {
            let err = views::run(&db, &c, &root(), name, &json!({"period":"today"})).unwrap_err();
            assert_eq!((err.0, err.2.as_str()), (400, message));
        }
        for (name, key, value, message) in [
            ("undated", "period", "today", "period needs date"),
            ("undated", "compare", "previous_year", "compare needs date"),
            ("plain", "period", "other", names),
            (
                "plain",
                "compare",
                "other",
                "compare must be previous_period or previous_year",
            ),
            (
                "schedule",
                "period",
                "today",
                "period is not allowed on a calendar",
            ),
            (
                "schedule",
                "compare",
                "previous_year",
                "compare is not allowed on a calendar",
            ),
            (
                "legacy",
                "period",
                "today",
                "filters cannot declare period with period or compare",
            ),
            (
                "legacy",
                "compare",
                "previous_year",
                "filters cannot declare period with period or compare",
            ),
        ] {
            let mut invalid = c.clone();
            invalid["views"]["legacy"]["date"] = json!("due");
            invalid["views"][name][key] = json!(value);
            let errors = basewright_core::check_contract(&invalid);
            assert!(errors.iter().any(|s| s.contains(message)), "{errors:?}");
        }
        for key in ["period", "compare", "layout", "chart"] {
            let mut spec = json!({"entity":"Deal","group_by":[],"measures":{"n":"count()"}});
            spec[key] = json!("all");
            let err = views::summarize(&db, &c, &root(), &spec).unwrap_err();
            assert_eq!((err.0, err.2), (400, format!("unknown argument `{key}`")));
        }
    });
}

#[test]
fn view_period_cases_and_legacy() {
    cases::set_scratch(crate::scratch_db);
    each(|db, c| {
        for (name, options) in [
            ("legacy", json!({"filters":{"period":"base"}})),
            ("deals", json!({"period":"all"})),
        ] {
            let mut body = options;
            body["name"] = json!(name);
            let case = json!({"name":"range","when":{"view":body},"expect":{"view":{"records":0}}});
            assert!(
                cases::check(&c, &case).is_empty(),
                "{:?}",
                cases::check(&c, &case)
            );
            let result = cases::run(&c, &case);
            assert_eq!(result["passed"], true, "{result}");
            let args = views::action_args(&body).unwrap();
            let out = views::run(&db, &c, &root(), name, &args).unwrap();
            if name == "legacy" {
                assert_eq!(out["records"], 2);
                assert_eq!(out["filters_applied"], json!({"period":"base"}));
                assert_eq!(out["date"], Value::Null);
            }
        }
        let bad = json!({"name":"range","when":{"view":{"name":"deals","period":"other"}}});
        assert!(cases::check(&c, &bad)
            .join(" ")
            .contains("period must be one of"));
        let plain = views::run(&db, &c, &root(), "plain", &json!({"to":"2026-11-25"})).unwrap();
        assert_eq!(
            plain["date"],
            json!({"field":"due","from":null,"to":"2026-11-25"})
        );
        assert_eq!(plain["measures"], json!([{"name":"n","of":"count()"}]));
        assert_eq!(plain["rows"], json!([{"n":2,"n_empty":0}]));
        assert!(plain.get("compare").is_none());
        let list = json!(views::list(&c, &root()));
        let item = list
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "deals")
            .unwrap();
        assert_eq!(item["period"], "this_month");
        assert_eq!(item["compare"], "previous_period");
    });
}

#[test]
fn view_period_bucket_positions() {
    each(|db, mut c| {
        clock("2030-01-01");
        for (bucket, want) in [
            ("month", "2026-12"),
            ("quarter", "2026-Q4"),
            ("year", "2026"),
            ("week", "2026-W53"),
            ("day", "2026-12-25"),
        ] {
            let g = format!("{bucket}(due)");
            c["views"]["deals"]["group_by"] = json!([g, "period"]);
            let out = run(&db, &c, json!({"from":"2026-12-01","to":"2026-12-31"}));
            let old = out["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["period"] == "old")
                .unwrap();
            assert_eq!(old[&g], want, "{out}");
            assert_eq!(old["_previous"]["n"], 1);
            assert_eq!(old["n"], 0);
            let base = &out["rows"][0];
            assert_eq!(base["_previous"]["n"], 1, "{out}");
        }
        c["views"]["deals"]["group_by"] = json!(["week(due)"]);
        c["views"]["deals"]["compare"] = json!("previous_year");
        insert_raw(
            &db,
            "Deal",
            "w",
            Some("2026-01-01"),
            Some("2026-01-01"),
            &json!({"due":"2020-12-31"}).to_string(),
        );
        let out = run(&db, &c, json!({"from":"2021-12-31","to":"2022-01-02"}));
        assert_eq!(out["rows"][0]["week(due)"], "2021-W52");
        assert_eq!(out["rows"][0]["_previous"]["n"], 1);
        c["views"]["deals"]["group_by"] = json!(["day(due)"]);
        insert_raw(
            &db,
            "Deal",
            "leap",
            Some("2026-01-01"),
            Some("2026-01-01"),
            &json!({"due":"2024-02-29"}).to_string(),
        );
        let out = run(&db, &c, json!({"from":"2025-02-01","to":"2025-02-28"}));
        assert_eq!(out["rows"], json!([]));
        c["views"]["deals"]["group_by"] = json!([]);
        let out = run(&db, &c, json!({"from":"2025-02-01","to":"2025-02-28"}));
        assert_eq!(out["rows"][0]["_previous"]["n"], 1);
    });
}

#[test]
fn view_period_api() {
    each(|db, c| {
        let api = basewright_core::openapi::build(&c, "http://localhost", 1);
        let params = &api["paths"]["/api/v1/views/{name}"]["get"]["parameters"];
        assert!(params
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "period" && p["in"] == "query"));
        let mut app = basewright_core::App {
            db,
            contract: c,
            contract_path: String::new(),
            throttle: basewright_core::users::Throttle::default(),
            files: None,
        };
        let tools = basewright_core::mcp::handle(
            &mut app,
            &root(),
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .unwrap();
        let tool = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "run_view")
            .unwrap();
        assert_eq!(
            tool["inputSchema"]["properties"]["period"]["type"],
            "string"
        );
        let answer=basewright_core::mcp::handle(&mut app,&root(),&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_view","arguments":{"name":"deals","period":"today"}}})).unwrap();
        let data: Value =
            serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data, run(&app.db, &app.contract, json!({"period":"today"})));
        let err =
            views::action_args(&json!({"period":"today","filters":{"period":"base"}})).unwrap_err();
        assert_eq!((err.0, err.2.as_str()), (400, "period was given twice"));
    });
}

#[test]
fn view_period_filters_and_change() {
    each(|db, mut c| {
        c["views"]["deals"]["filters"] = json!(["owner"]);
        c["views"]["deals"]["where"] = json!("amount > 0");
        let result = run(&db, &c, json!({"owner":"b"}));
        assert_eq!(result["records"], 0);
        assert_eq!(result["rows"][0]["_previous"]["n"], 1);
        assert_eq!(result["rows"][0]["_change"]["n"], -100.0);
        assert_eq!(result["rows"][0]["_change"]["mean"], Value::Null);
        let result = run(&db, &c, json!({"owner":"a"}));
        assert_eq!(result["rows"][0]["_previous"]["n"], 0);
        assert_eq!(result["rows"][0]["_change"]["mean"], Value::Null);
        c["views"]["deals"]["where"] = json!("amount >= 0");
        let out = run(&db, &c, json!({"from":"2026-12-01","to":"2026-12-31"}));
        assert_eq!(out["rows"][0]["_change"]["mean"], 100.0);
        let out = run(&db, &c, json!({"from":"2026-12-01","to":"2026-12-01"}));
        assert_eq!(out["rows"][0]["_change"]["total"], 50.0);
        let out = run(&db, &c, json!({"period":"all"}));
        assert_eq!(
            out["date"],
            json!({"field":"due","from":null,"to":null,"period":"all"})
        );
        assert_eq!(out["compare"], Value::Null);
        let out = run(&db, &c, json!({"to":"2026-12-01"}));
        assert_eq!(
            out["date"],
            json!({"field":"due","from":null,"to":"2026-12-01"})
        );
        assert_eq!(out["compare"], Value::Null);
    });
}

#[test]
fn view_period_signed_and_percent_changes() {
    each(|db, mut c| {
        for (id, day, amount) in [
            ("p1", "2026-01-01", -100),
            ("p2", "2026-01-02", 0),
            ("q1", "2026-02-01", -50),
            ("q2", "2026-02-02", 0),
            ("r1", "2026-03-01", 100000),
            ("s1", "2026-04-01", 99999),
        ] {
            insert_raw(
                &db,
                "Deal",
                id,
                Some(day),
                Some(day),
                &json!({"due":day,"amount":amount}).to_string(),
            );
        }
        c["views"]["deals"]["measures"]["won"] = json!("count(amount == -50)");
        let result = run(&db, &c, json!({"from":"2026-02-01","to":"2026-02-28"}));
        let row = &result["rows"][0];
        assert_eq!(row["_previous"]["rate"], 0.0);
        assert_eq!(row["rate"], 50.0);
        assert_eq!(row["_change"]["rate"], 50.0);
        assert_eq!(row["_change"]["won"], Value::Null);
        assert_eq!(row["_previous"]["total"], -100.0);
        assert_eq!(row["total"], -50.0);
        assert_eq!(row["_change"]["total"], 50.0);
        let result = run(&db, &c, json!({"from":"2026-04-01","to":"2026-04-30"}));
        let delta = &result["rows"][0]["_change"]["total"];
        assert_eq!(delta, 0.0);
        assert!(delta.as_f64().unwrap().is_sign_positive());
    });
}
