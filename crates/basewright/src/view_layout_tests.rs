use crate::test_support::*;
use basewright_core::{access, db::Db, set_time, views};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: {timezone: "+00:00"}
roles:
  limited: {title: Limited}
  partial: {title: Partial}
entities:
  Deal:
    fields:
      day: {type: date}
      area: {type: text}
      stage: {type: enum, values: [new, won, lost]}
      amount: {type: number}
      secret: {type: number, read: [partial]}
      code: {type: text}
      price: {type: money, currency: code}
    access:
      - {roles: [limited], allow: [read]}
      - {roles: [partial], allow: [read], fields: [area, day, stage, amount, code, price]}
      - {roles: [partial], allow: [read], where: "area == user.name"}
views:
  deals:
    on: Deal
    date: day
    group_by: [area]
    measures:
      total: "sum(amount)"
      n: "count()"
      mean: "avg(amount)"
      unit: "ratio(total, n)"
      won: "count(stage == 'won')"
      rate: "percent(won, n)"
      high: "max(amount)"
      low: "min(amount)"
      private: "sum(secret)"
"#;

fn each(test: fn(&Db, &mut Value)) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_time(None)
        }
    }
    let _reset = Reset;
    for (db, mut c) in [Some(open(CONTRACT)), pg(CONTRACT)].into_iter().flatten() {
        set_time(Some(
            (basewright_expr::time::days_from_civil(2026, 2, 15) * 86400000) as u64,
        ));
        for (i, (day, area, stage, amount, code)) in [
            ("2026-01-01", "a", "lost", 10, "USD"),
            ("2026-01-31", "b", "lost", 4, "USD"),
            ("2026-02-01", "a", "won", 30, "USD"),
            ("2026-02-02", "b", "won", 6, "USD"),
            ("2026-02-02", "b", "new", 2, "USD"),
            ("2026-02-28", "b", "won", 10, "USD"),
            ("2026-02-28", "c", "lost", 4, "EUR"),
            ("2026-04-01", "d", "new", 8, "EUR"),
        ]
        .into_iter()
        .enumerate()
        {
            let row = json!({"day":day,"area":area,"stage":stage,"amount":amount,"secret":99999,"code":code,"price":amount});
            insert_raw(
                &db,
                "Deal",
                &format!("d{i}"),
                Some(day),
                Some(day),
                &row.to_string(),
            );
        }
        test(&db, &mut c);
    }
}

fn configure(c: &mut Value, options: Value) {
    let v = &mut c["views"]["deals"];
    v.as_object_mut()
        .unwrap()
        .retain(|k, _| ["on", "date", "measures"].contains(&k.as_str()));
    v.as_object_mut()
        .unwrap()
        .append(&mut options.as_object().unwrap().clone());
}

fn run(db: &Db, c: &Value, args: Value) -> Value {
    views::run(db, c, &root(), "deals", &args).unwrap()
}

#[test]
fn view_layout_validation() {
    let (_, mut c) = open(CONTRACT);
    let base = c.clone();
    for (options, message) in [
        (json!({"layout":"grid"}), "layout must be calendar"),
        (json!({"chart":1}), "chart must be a map"),
        (json!({"chart":{"bad":1}}), "unknown key `bad`"),
        (
            json!({"chart":{"show":"n"}}),
            "chart.show is not allowed on a table",
        ),
        (
            json!({"layout":"calendar","chart":{}}),
            "chart is not allowed for a calendar",
        ),
        (
            json!({"layout":"number","group_by":["area"]}),
            "number needs no groups",
        ),
        (
            json!({"layout":"number","chart":{"show":["won","n"]}}),
            "number shows one measure",
        ),
        (json!({"layout":"bar"}), "bar needs one or two groups"),
        (
            json!({"layout":"bar","group_by":["area","area"]}),
            "group_by entries for a chart must be distinct",
        ),
        (
            json!({"layout":"pivot","group_by":["area","stage"],"chart":{"columns":["stage"]}}),
            "pivot requires chart.columns",
        ),
        (
            json!({"layout":"line","group_by":["month(day)"],"chart":{"stacked":true}}),
            "chart.stacked is not allowed on a line",
        ),
        (
            json!({"layout":"donut","group_by":["area"],"chart":{"better":"up"}}),
            "chart.better is not allowed on a donut",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"order":{"area":["a","a"]}}}),
            "chart.order.area: repeated value",
        ),
        (
            json!({"layout":"number","chart":{"order":{}}}),
            "chart.order is not allowed on a number",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"show":["n","won","total","mean","unit"]}}),
            "chart.show allows at most four measures",
        ),
        (
            json!({"layout":"bar","group_by":["area","stage","code"]}),
            "bar needs one or two groups",
        ),
        (json!({"layout":"line"}), "line needs one or two groups"),
        (
            json!({"layout":"line","group_by":["area"]}),
            "line needs a date bucket",
        ),
        (
            json!({"layout":"donut","group_by":["area","stage"]}),
            "donut needs one group",
        ),
        (
            json!({"layout":"donut","group_by":["area"],"chart":{"show":"mean"}}),
            "donut needs a count or sum",
        ),
        (
            json!({"layout":"pivot","group_by":["area"]}),
            "pivot needs two to five groups",
        ),
        (
            json!({"layout":"pivot","group_by":["area","stage","code","day","amount","secret"]}),
            "pivot needs two to five groups",
        ),
        (
            json!({"layout":"pivot","group_by":["area","stage"]}),
            "pivot requires chart.columns",
        ),
        (
            json!({"layout":"pivot","group_by":["area","stage"],"chart":{"columns":"day"}}),
            "chart.columns: `day` is not a group entry",
        ),
        (
            json!({"layout":"pivot","group_by":["area","code","stage"],"measures":{"n":"count()","value":"sum(price)"},"chart":{"columns":"code"}}),
            "chart.columns cannot be a currency field",
        ),
        (
            json!({"layout":"bar","group_by":["code"],"measures":{"n":"count()","value":"sum(price)"}}),
            "bar needs one or two groups",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"show":"oops"}}),
            "unknown measure `oops`",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"show":[]}}),
            "chart.show needs a measure name",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"show":[1]}}),
            "chart.show needs measure names",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"show":["n","n"]}}),
            "repeated measure `n`",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"show":["n","won","mean","total","unit"]}}),
            "at most four measures",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"show":["total","n"]}}),
            "must have the same type",
        ),
        (
            json!({"layout":"bar","group_by":["area","stage"],"chart":{"show":["n","won"]}}),
            "two groups shows one measure",
        ),
        (
            json!({"layout":"line","group_by":["day(day)","stage"],"chart":{"show":["n","won"]}}),
            "two groups shows one measure",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"stacked":true}}),
            "chart.stacked needs two groups",
        ),
        (
            json!({"layout":"bar","group_by":["area"],"chart":{"stacked":1}}),
            "chart.stacked must be true or false",
        ),
        (
            json!({"layout":"bar","group_by":["area","stage"],"chart":{"stacked":true,"show":"mean"}}),
            "chart.stacked needs a count or sum",
        ),
        (
            json!({"layout":"number","chart":{"better":"left"}}),
            "chart.better must be up or down",
        ),
        (json!({"chart":{"order":1}}), "chart.order must be a map"),
        (
            json!({"chart":{"order":{"area":[]}}}),
            "chart.order: `area` is not a group entry",
        ),
        (
            json!({"group_by":["area"],"chart":{"order":{"area":1}}}),
            "chart.order.area must be a list",
        ),
        (
            json!({"group_by":["area"],"chart":{"order":{"area":[{}]}}}),
            "chart.order.area needs scalar values",
        ),
        (
            json!({"group_by":["area"],"chart":{"order":{"area":["a","a"]}}}),
            "chart.order.area: repeated value",
        ),
        (
            json!({"group_by":["stage"],"chart":{"order":{"stage":["closed"]}}}),
            "chart.order.stage: unknown enum value",
        ),
    ] {
        c = base.clone();
        configure(&mut c, options.clone());
        let errors = views::check(&c);
        assert!(
            errors.iter().any(|x| x.contains(message)),
            "{options}: {errors:?} expected {message}"
        );
    }
    for name in ["_records", "_share", "_other_by"] {
        c["entities"]["Deal"]["fields"][name] = json!({"type":"text"});
        configure(&mut c, json!({"group_by":[name]}));
        let message = format!("views.deals: group_by: `{name}` is reserved for view results");
        assert!(views::check(&c).contains(&message));
    }
    for name in ["_other", "_groups", "_previous", "_change", "_compared"] {
        c["entities"]["Deal"]["fields"][name] = json!({"type":"text"});
        configure(&mut c, json!({"group_by":[name]}));
        assert!(views::check(&c)
            .join(" ")
            .contains("reserved for view results"));
    }
}

#[test]
fn view_layout_other_and_comparison() {
    each(|db, c| {
        configure(
            c,
            json!({"layout":"bar","group_by":["area"],"limit":1,"period":"this_month","compare":"previous_period","chart":{"show":"mean"}}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["rows"][0]["area"], "a");
        let other = &out["rows"][1];
        assert_eq!(other["_groups"], 2);
        assert_eq!(other["_other"], true);
        assert_eq!(other["unit"], 5.5);
        assert_eq!(other["mean"], 5.5);
        assert_eq!(other["low"], 2);
        assert_eq!(other["high"], 10);
        assert_eq!(other["rate"], 50.0);
        assert_eq!(out["totals"][0]["mean"], 10.4);
        for (row, sum, mean, rate, earlier, delta) in [
            (other, 8., 4., 50., 0., Value::Null),
            (&out["totals"][0], 38., 12.6667, 66.67, 10., json!(280.0)),
        ] {
            assert_eq!(row["_compared"]["total"], sum);
            assert_eq!(row["_compared"]["mean"], mean);
            if row["rate"] != rate {
                assert_eq!(row["_compared"]["rate"], rate)
            } else {
                assert!(row["_compared"].get("rate").is_none())
            }
            assert_eq!(row["_previous"]["total"], earlier);
            assert_eq!(row["_change"]["total"], delta);
            assert_eq!(
                row["_change"]["rate"],
                if earlier == 0.0 {
                    Value::Null
                } else {
                    json!(66.67)
                }
            );
        }
        assert_eq!(
            views::run(
                db,
                c,
                &root(),
                "deals",
                &json!({"group":{"area":null,"_other":true}})
            )
            .unwrap_err()
            .0,
            400
        );
        c["views"]["deals"]["limit"] = json!(3);
        let all = run(db, c, json!({}));
        let future = &all["rows"][2];
        assert_eq!(future["_compared"]["mean"], Value::Null);
        assert_eq!(future["_compared"]["total"], 0.0);
        assert_eq!(future["_compared"]["rate"], Value::Null);
        assert_eq!(all["rows"][1]["_compared"]["mean"], 4.0);
    })
}

#[test]
fn view_layout_pivot_margins() {
    each(|db, c| {
        configure(
            c,
            json!({"layout":"pivot","group_by":["area","stage"],"chart":{"columns":"stage","show":"mean"},"limit":1}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["row_totals"].as_array().unwrap().len(), 1);
        assert_eq!(out["row_totals"][0]["mean"], 20.0);
        assert_eq!(out["column_totals"][0]["stage"], "new");
        assert_eq!(out["column_totals"][0]["mean"], 5.0);
        assert_eq!(out["totals"][0]["mean"], 9.25);
        assert_eq!(out["totals"][0]["_records"], 8);
        assert_eq!(out["rows"].as_array().unwrap().len(), 2);
        assert_eq!(out["truncated"], true);
    })
}

#[test]
fn view_layout_fill_counts_all_currencies() {
    each(|db, c| {
        for i in 0..9 {
            let row = json!({"day":"2026-02-01","code":format!("C{i}"),"price":1});
            insert_raw(
                db,
                "Deal",
                &format!("extra{i}"),
                Some("2026-02-01"),
                Some("2026-02-01"),
                &row.to_string(),
            );
        }
        configure(
            c,
            json!({"layout":"line","group_by":["code","day(day)"],"measures":{"total":"sum(price)"}}),
        );
        let range = json!({"from":"2026-02-01","to":"2026-02-03"});
        c["views"]["monthly"] = c["views"]["deals"].clone();
        c["views"]["monthly"]["group_by"] = json!(["code","month(day)"]);
        c["views"]["board"] = json!({"layout":"dashboard","tiles":[
            {"view":"deals"},{"view":"monthly"},{"view":"monthly"}
        ]});
        views::set_group_cap(29);
        let err = views::run(db, c, &root(), "deals", &range).unwrap_err();
        let shorter = run(db, c, json!({"from":"2026-02-01","to":"2026-02-02"}));
        views::set_group_cap(19);
        let board = views::run(db, c, &root(), "board", &range).unwrap();
        views::set_group_cap(30);
        let exact = run(db, c, range);
        views::set_group_cap(views::GROUP_CAP);
        assert_eq!((err.0, err.1), (422, "too_many_buckets"));
        assert!(err.2.contains("narrow the date range or the filters"));
        assert_eq!(board["tiles"][0]["error"]["code"], "too_many_buckets");
        for i in [1, 2] {
            let rows = board["tiles"][i]["result"]["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 10);
        }
        assert_eq!(shorter["rows"].as_array().unwrap().len(), 20);
        assert_eq!(exact["rows"].as_array().unwrap().len(), 30);
    })
}

#[test]
fn view_layout_gaps_and_unpaired_days() {
    each(|db, c| {
        for layout in ["line", "bar"] {
            configure(
                c,
                json!({"layout":layout,"group_by":["month(day)"],"limit":1}),
            );
            let out = run(db, c, json!({}));
            assert_eq!(out["groups_total"], 3);
            assert_eq!(out["records"], 8);
            let gap = &out["rows"][2];
            assert_eq!(gap["month(day)"], "2026-03");
            assert_eq!(gap["n"], 0);
            assert_eq!(gap["total"], 0.0);
            assert_eq!(gap["mean"], Value::Null);
            assert_eq!(
                run(db, c, json!({"group":{"month(day)":"2026-03"}}))["records"],
                json!([])
            );
            let bounded = run(db, c, json!({"from":"2025-12-01","to":"2026-05-01"}));
            assert_eq!(bounded["rows"].as_array().unwrap().len(), 6);
            let err = views::run(
                db,
                c,
                &root(),
                "deals",
                &json!({"from":"1900-01-01","to":"2026-05-01"}),
            )
            .unwrap_err();
            assert_eq!((err.0, err.1), (422, "too_many_buckets"));
        }
        configure(
            c,
            json!({"layout":"bar","group_by":["day(day)","area"],"compare":"previous_period"}),
        );
        let out = run(db, c, json!({"from":"2026-02-01","to":"2026-02-28"}));
        assert_eq!(out["totals"][0]["_previous"]["total"], 10.0);
        assert_eq!(out["rows"][6]["_previous"]["total"], 0.0);
        set_time(Some(
            (basewright_expr::time::days_from_civil(2026, 3, 1) * 86400000) as u64,
        ));
        let out = run(db, c, json!({"from":"2026-02-01","to":"2026-02-28"}));
        assert_eq!(out["totals"][0]["_previous"]["total"], 14.0);
        assert_eq!(out["totals"][0]["_change"]["total"], 271.43);
        assert_eq!(out["rows"].as_array().unwrap().len(), 84);
    })
}

#[test]
fn view_layout_currencies_series_and_order() {
    each(|db, c| {
        configure(
            c,
            json!({"layout":"bar","group_by":["code","area","stage"],"measures":{"money":"sum(price)","n":"count()"},"chart":{"show":"money","stacked":true},"limit":1}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["totals"][0]["code"], "USD");
        assert_eq!(out["totals"][0]["_records"], 6);
        assert_eq!(out["totals"][1]["money"], 12.0);
        assert_eq!(out["rows"][0]["area"], "a");
        assert_eq!(out["rows"][0]["stage"], "won");
        assert_eq!(out["rows"][2]["_other"], true);
        assert_eq!(out["axis_totals"][0]["money"], 40.0);
        assert_eq!(out["axis_totals"][1]["money"], 22.0);
        assert_eq!(out["rows"][2]["stage"], "new");
        configure(
            c,
            json!({"layout":"donut","group_by":["stage"],"chart":{"show":"n"},"limit":1}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["rows"][0]["stage"], "won");
        assert_eq!(out["rows"][0]["_share"]["n"], 37.5);
        assert_eq!(out["rows"][1]["_share"]["n"], 62.5);
        configure(
            c,
            json!({"group_by":["stage"],"chart":{"order":{"stage":["lost"]}}}),
        );
        let table = run(db, c, json!({}));
        assert_eq!(table["rows"][0]["stage"], "lost");
        assert_eq!(table["rows"][1]["stage"], "new");
    })
}

#[test]
fn view_layout_access() {
    each(|db, c| {
        for (layout, groups) in [
            ("number", json!([])),
            ("bar", json!(["area"])),
            ("line", json!(["month(day)"])),
            ("donut", json!(["stage"])),
            ("pivot", json!(["area", "stage"])),
        ] {
            configure(
                c,
                json!({"layout":layout,"group_by":groups,"chart":{"show":"private"},"period":"this_month","compare":"previous_period"}),
            );
            let v = &mut c["views"]["deals"];
            if layout == "pivot" {
                v["chart"]["columns"] = json!("stage")
            }
            assert_eq!(views::check(c), Vec::<String>::new());
            for role in ["limited", "partial"] {
                let actor = who("a", &[role]);
                let discoverable = role == "partial";
                assert_eq!(views::list(c, &actor).len(), usize::from(discoverable));
                assert_eq!(
                    access::contract_for(c, &actor)["views"]
                        .get("deals")
                        .is_some(),
                    discoverable
                );
                assert_eq!(
                    views::run(db, c, &actor, "deals", &json!({}))
                        .unwrap_err()
                        .0,
                    404
                );
            }
            c["views"]["deals"]["chart"]["show"] = if layout == "number" {
                json!("total")
            } else {
                json!(["private", "total"])
            };
            for role in ["limited", "partial"] {
                let actor = who("a", &[role]);
                let out = views::run(db, c, &actor, "deals", &json!({})).unwrap();
                assert_eq!(out["chart"]["show"], json!(["total"]));
                assert!(!out.to_string().contains("99999"));
                for section in ["rows", "totals", "row_totals", "column_totals"] {
                    for row in out[section].as_array().into_iter().flatten() {
                        for data in [row, &row["_previous"], &row["_change"], &row["_compared"]] {
                            assert!(data.get("private").is_none());
                        }
                    }
                }
                if role == "limited" {
                    assert_eq!(views::list(c, &actor)[0]["chart"]["show"], json!(["total"]));
                    let served = access::contract_for(c, &actor);
                    let show = &served["views"]["deals"]["chart"]["show"];
                    if layout == "number" {
                        assert_eq!(show, "total");
                    } else {
                        assert_eq!(show, &json!(["total"]));
                    }
                    assert!(served["views"]["deals"]["measures"]
                        .get("private")
                        .is_none());
                }
            }
        }
    })
}

#[test]
fn view_layout_legacy_table_equality() {
    each(|db, c| {
        configure(c, json!({"group_by":["area"],"measures":{"n":"count()"}}));
        let out = run(db, c, json!({}));
        let mut expected = json!({"name":"deals","label":"deals","description":null,"on":"Deal","where":null,
            "date":{"field":"day","from":null,"to":null},"filters_applied":{},"timezone":"+00:00","as_of":out["as_of"],
            "group_by":["area"],"measures":[{"name":"n","of":"count()"}],"records":8,"groups_total":4,"truncated":false,
            "rows":[]});
        for (area, n) in [("a", 2), ("b", 4), ("c", 1), ("d", 1)] {
            expected["rows"]
                .as_array_mut()
                .unwrap()
                .push(json!({"area":area,"n":n,"n_empty":0}));
        }
        assert_eq!(out, expected);
    })
}

#[test]
fn view_layout_series_limit_and_null() {
    each(|db, c| {
        for i in 0..11 {
            let row =
                json!({"day":"2026-05-01","area":format!("group{i:02}"),"amount":i,"stage":"new"});
            insert_raw(
                db,
                "Deal",
                &format!("extra{i}"),
                Some("2026-05-01"),
                Some("2026-05-01"),
                &row.to_string(),
            );
        }
        configure(
            c,
            json!({"layout":"bar","group_by":["month(day)","area"],"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({"from":"2026-05-01","to":"2026-06-30"}));
        assert_eq!(out["rows"].as_array().unwrap().len(), 18);
        assert_eq!(out["rows"][8]["_other"], true);
        assert_eq!(out["rows"][8]["_groups"], 3);
        assert_eq!(out["rows"][8]["total"], 3.0);
        assert_eq!(out["rows"][17]["_groups"], 3);
        assert_eq!(out["rows"][17]["total"], 0.0);
        assert_eq!(out["axis_totals"][0]["total"], 55.0);
        assert_eq!(out["axis_totals"][1]["n"], 0);
        insert_raw(
            db,
            "Deal",
            "empty",
            Some("2026-05-01"),
            Some("2026-05-01"),
            &json!({"day":"2026-05-01","amount":50}).to_string(),
        );
        configure(
            c,
            json!({"layout":"bar","group_by":["area"],"limit":1,"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({"from":"2026-05-01"}));
        assert_eq!(out["rows"][0]["area"], Value::Null);
        assert!(out["rows"][0].get("_other").is_none());
        assert_eq!(out["rows"][1]["area"], Value::Null);
        assert_eq!(out["rows"][1]["_other"], true);
        assert_eq!(
            run(db, c, json!({"group":{"area":null}}))["records"],
            json!(["empty"])
        );
    })
}

#[test]
fn view_layout_pivot_bounds() {
    each(|db, c| {
        for i in 0..101 {
            let row = json!({"area":format!("area{i}"),"code":format!("value{}",i%50),"day":"2026-07-01","amount":1});
            insert_raw(
                db,
                "Deal",
                &format!("extra{i}"),
                Some("2026-07-01"),
                Some("2026-07-01"),
                &row.to_string(),
            );
        }
        configure(
            c,
            json!({"layout":"pivot","group_by":["area","code"],"chart":{"columns":"code","show":"mean"}}),
        );
        let args = json!({"from":"2026-07-01"});
        let out = run(db, c, args.clone());
        assert_eq!(out["row_totals"].as_array().unwrap().len(), 100);
        assert_eq!(out["column_totals"].as_array().unwrap().len(), 50);
        assert_eq!(out["totals"][0]["n"], 101);
        assert_eq!(out["rows"].as_array().unwrap().len(), 100);
        insert_raw(
            db,
            "Deal",
            "extra_column",
            Some("2026-07-01"),
            Some("2026-07-01"),
            &json!({"area":"extra","code":"another","day":"2026-07-01"}).to_string(),
        );
        let err = views::run(db, c, &root(), "deals", &args).unwrap_err();
        assert_eq!((err.0, err.1), (422, "too_many_columns"));
    })
}

#[test]
fn view_layout_pivot_unpaired_comparison() {
    each(|db, c| {
        set_time(Some(
            (basewright_expr::time::days_from_civil(2026, 3, 1) * 86400000) as u64,
        ));
        configure(
            c,
            json!({"layout":"pivot","group_by":["area","day(day)"],"compare":"previous_period","chart":{"columns":"day(day)","show":"mean"}}),
        );
        let out = run(db, c, json!({"from":"2026-02-01","to":"2026-02-28"}));
        assert_eq!(out["row_totals"][1]["area"], "b");
        assert_eq!(out["row_totals"][1]["_previous"]["mean"], 4.0);
        assert_eq!(out["row_totals"][1]["_change"]["mean"], 50.0);
        assert_eq!(out["totals"][0]["_previous"]["mean"], 7.0);
        assert!(out["totals"][0].get("_compared").is_none());
        assert!(out["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["day(day)"] != "2026-02-31"));
    })
}

#[test]
fn view_layout_default_order_ignores_hidden() {
    each(|db, c| {
        configure(
            c,
            json!({"layout":"bar","group_by":["area"],"chart":{"show":"total"},"measures":{"private":"sum(secret)","total":"sum(amount)"}}),
        );
        for role in ["limited", "partial"] {
            let actor = who("a", &[role]);
            let out = views::run(db, c, &actor, "deals", &json!({})).unwrap();
            assert_eq!(out["rows"][0]["area"], "a");
            assert_eq!(out["rows"][1]["area"], "b");
            assert_eq!(out["measures"][0], json!({"name":"private","hidden":true}));
        }
        c["views"]["deals"]["sort"] = json!("total");
        assert_eq!(run(db, c, json!({}))["rows"][0]["area"], "c");
    })
}

#[test]
fn view_layout_compared_future_figures() {
    each(|db, c| {
        let row = json!({"day":"2026-02-20","area":"b","amount":2,"stage":"lost"});
        insert_raw(
            db,
            "Deal",
            "later",
            Some("2026-02-20"),
            Some("2026-02-20"),
            &row.to_string(),
        );
        let lost = json!({"day":"2026-02-21","area":"b","amount":3,"stage":"lost"});
        insert_raw(
            db,
            "Deal",
            "last",
            Some("2026-02-21"),
            Some("2026-02-21"),
            &lost.to_string(),
        );
        for limit in [1, 3] {
            configure(
                c,
                json!({"layout":"bar","group_by":["area"],"limit":limit,"period":"this_month","compare":"previous_period","chart":{"show":"rate"}}),
            );
            let out = run(db, c, json!({}));
            let cell = &out["rows"][1];
            assert_eq!(cell["_other"] == true, limit == 1);
            for (r, sum, mean, rate) in [
                (cell, 8.0, 4.0, 50.0),
                (&out["totals"][0], 38.0, 12.6667, 66.67),
            ] {
                assert_eq!(r["_compared"]["total"], sum);
                assert_eq!(r["_compared"]["mean"], mean);
                assert_eq!(r["_compared"]["rate"], rate);
                assert_ne!(r["rate"], rate);
            }
            assert_eq!(out["date"]["compared_to"], "2026-02-15");
            assert_eq!(out["totals"][0]["_previous"]["rate"], 0.0);
            assert_eq!(out["totals"][0]["_change"]["rate"], 66.67);
            assert_eq!(out["totals"][0]["_previous"]["mean"], 10.0);
            assert_eq!(out["totals"][0]["_change"]["mean"], 26.67);
            assert_eq!(out["totals"][0]["_change"]["total"], 280.0);
        }
    })
}

#[test]
fn view_layout_pivot_partial_change() {
    each(|db, c| {
        configure(
            c,
            json!({"layout":"pivot","group_by":["stage","area"],"chart":{"columns":"area","show":"mean"},"period":"this_month","compare":"previous_period"}),
        );
        let out = run(db, c, json!({}));
        for (section, field, name, amount) in [
            ("column_totals", "area", "b", 8.),
            ("row_totals", "stage", "won", 36.),
        ] {
            let value = out[section]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r[field] == name)
                .unwrap();
            assert_eq!(value["_compared"]["total"], amount);
            assert_eq!(value["_previous"]["total"], 0.0);
            assert_eq!(value["_change"]["total"], Value::Null);
        }
    })
}

#[test]
fn view_layout_default_show_and_table_order() {
    each(|db, c| {
        for (layout, groups) in [
            ("number", json!([])),
            ("bar", json!(["stage"])),
            ("donut", json!(["stage"])),
            ("line", json!(["month(day)"])),
        ] {
            configure(
                c,
                json!({"layout":layout,"group_by":groups,"measures":{"n":"count()","won":"count(stage == 'won')"}}),
            );
            assert!(views::check(c).is_empty());
            let out = run(db, c, json!({}));
            assert_eq!(out["chart"]["show"], json!(["n"]));
            assert_eq!(out["totals"][0]["n"], 8);
            assert_eq!(views::list(c, &root())[0]["chart"]["show"], json!(["n"]));
        }
        configure(
            c,
            json!({"group_by":["area"],"measures":{"n":"count()"},"chart":{"order":{"area":["c"]}}}),
        );
        let out = run(db, c, json!({}));
        let areas: Vec<_> = out["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["area"].as_str().unwrap())
            .collect();
        assert_eq!(areas, ["c", "a", "b", "d"]);
        assert!(out.get("totals").is_none());
    })
}

#[test]
fn view_layout_filled_comparison() {
    each(|db, c| {
        configure(
            c,
            json!({"layout":"line","group_by":["day(day)"],"chart":{"show":"mean"},"period":"this_month","compare":"previous_period"}),
        );
        let out = run(db, c, json!({}));
        let empty = &out["rows"][2];
        for section in [empty, &empty["_previous"]] {
            assert_eq!(section["n"], 0);
            assert_eq!(section["total"], 0.0);
            assert_eq!(section["mean"], Value::Null);
        }
        assert_eq!(empty["_change"]["total"], Value::Null);
        assert!(empty.get("_compared").is_none());
        assert_eq!(out["rows"][27]["_compared"]["mean"], Value::Null);
        let empty = run(db, c, json!({"from":"2027-01-01","to":"2027-01-04"}));
        assert_eq!(empty["rows"].as_array().unwrap().len(), 4);
        assert_eq!(empty["records"], 0);
        assert_eq!(empty["groups_total"], 0);
    })
}

#[test]
fn view_layout_other_includes_unpaired_series_day() {
    each(|db, c| {
        set_time(Some(
            (basewright_expr::time::days_from_civil(2026, 3, 1) * 86400000) as u64,
        ));
        for day in 3..=10 {
            let date = format!("2026-02-{day:02}");
            let row = json!({"day":date,"area":"b","amount":1});
            insert_raw(
                db,
                "Deal",
                &format!("day{day}"),
                Some(&date),
                Some(&date),
                &row.to_string(),
            );
        }
        configure(
            c,
            json!({"layout":"bar","group_by":["area","day(day)"],"compare":"previous_period","chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({"from":"2026-02-01","to":"2026-02-28"}));
        let other = out["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["area"] == "b" && r["_other"] == true)
            .unwrap();
        assert_eq!(other["_previous"]["total"], 4.0);
        assert_eq!(other["_previous"]["mean"], 4.0);
        assert_eq!(other["total"], 12.0);
        assert_eq!(other["_change"]["total"], 200.0);
        assert_eq!(out["totals"][0]["_previous"]["total"], 14.0);
        let axis = out["axis_totals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["area"] == "b")
            .unwrap();
        assert_eq!(axis["_previous"]["total"], 4.0);
    })
}

#[test]
fn view_layout_bucket_limits_and_enum() {
    each(|db, c| {
        for (bucket, first, last, expected) in [
            (
                "week(day)",
                "2025-12-29",
                "2026-01-06",
                vec!["2026-W01", "2026-W02"],
            ),
            (
                "quarter(day)",
                "2025-12-31",
                "2026-04-01",
                vec!["2025-Q4", "2026-Q1", "2026-Q2"],
            ),
            (
                "year(day)",
                "2024-12-31",
                "2026-01-02",
                vec!["2024", "2025", "2026"],
            ),
        ] {
            configure(
                c,
                json!({"layout":"line","group_by":[bucket],"chart":{"show":"total"}}),
            );
            let out = run(db, c, json!({"from":first,"to":last}));
            let actual: Vec<_> = out["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r[bucket].as_str().unwrap())
                .collect();
            assert_eq!(actual, expected);
        }
        configure(
            c,
            json!({"layout":"bar","group_by":["stage"],"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["rows"][0]["stage"], "new");
        assert_eq!(out["rows"][1]["stage"], "won");
        assert_eq!(out["rows"][2]["stage"], "lost");
        configure(c, json!({"layout":"line","group_by":["day(day)"]}));
        let out = run(db, c, json!({"from":"2026-01-01","to":"2027-02-04"}));
        assert_eq!(out["rows"].as_array().unwrap().len(), 400);
        assert_eq!(
            views::run(
                db,
                c,
                &root(),
                "deals",
                &json!({"from":"2026-01-01","to":"2027-02-05"})
            )
            .unwrap_err()
            .1,
            "too_many_buckets"
        );
    })
}

#[test]
fn view_layout_line_sorts_only_series() {
    each(|db, c| {
        let args = json!({"from":"2026-01-01","to":"2026-04-30"});
        for (layout, sort, months) in [
            (
                "line",
                "total",
                ["2026-01", "2026-02", "2026-03", "2026-04"],
            ),
            (
                "line",
                "-total",
                ["2026-01", "2026-02", "2026-03", "2026-04"],
            ),
            (
                "line",
                "-month(day)",
                ["2026-01", "2026-02", "2026-03", "2026-04"],
            ),
            (
                "bar",
                "-total",
                ["2026-02", "2026-01", "2026-04", "2026-03"],
            ),
        ] {
            configure(
                c,
                json!({"layout":layout,"group_by":["month(day)","area"],"sort":sort,"chart":{"show":"total"}}),
            );
            let out = run(db, c, args.clone());
            let rows = out["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 16);
            for (cells, month) in rows.chunks_exact(4).zip(months) {
                assert!(cells.iter().all(|r| r["month(day)"] == month));
                let names: Vec<_> = cells.iter().map(|r| r["area"].as_str().unwrap()).collect();
                if sort == "total" {
                    assert_eq!(names, ["c", "d", "b", "a"]);
                } else {
                    assert_eq!(names, ["a", "b", "d", "c"]);
                }
            }
        }
    })
}

#[test]
fn view_layout_sort_one_dimension() {
    each(|db, c| {
        // b has the largest count. Its stage names sort differently from enum order.
        configure(
            c,
            json!({"layout":"bar","group_by":["area","stage"],"measures":{"n":"count()","total":"sum(amount)"},"sort":"stage","limit":1}),
        );
        let out = run(db, c, json!({}));
        let rows = &out["rows"];
        for (i, stage) in ["lost", "new", "won"].iter().enumerate() {
            assert_eq!(rows[i]["area"], "b");
            assert_eq!(rows[i]["stage"], *stage);
        }
        configure(
            c,
            json!({"layout":"bar","group_by":["stage","area"],"sort":"-area","limit":1,"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["rows"][0]["stage"], "won");
        assert_eq!(out["rows"][0]["area"], "b");
        configure(
            c,
            json!({"layout":"bar","group_by":["stage","area"],"sort":"stage","measures":{"total":"sum(amount)"},"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["rows"][0]["stage"], "lost");
        assert_eq!(out["rows"][0]["area"], "a", "{}", out["rows"]);
        assert_eq!(out["rows"][1]["area"], "b");
    })
}

fn keys<'a>(rows: &'a Value, field: &str) -> Vec<&'a str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r[field].as_str().unwrap())
        .collect()
}

#[test]
fn view_layout_measure_sort_keeps_pivot_bucket_order() {
    each(|db, c| {
        for (day, area, amount) in [("2026-07-01", "a", 1), ("2026-10-01", "b", 9)] {
            let row = json!({"day":day,"area":area,"amount":amount});
            insert_raw(db, "Deal", day, Some(day), Some(day), &row.to_string());
        }
        for (column, names, values) in [
            (
                "quarter(day)",
                vec!["2026-Q1", "2026-Q2", "2026-Q3", "2026-Q4"],
                vec![66, 8, 1, 9],
            ),
            (
                "month(day)",
                vec!["2026-01", "2026-02", "2026-04", "2026-07", "2026-10"],
                vec![14, 52, 8, 1, 9],
            ),
        ] {
            configure(
                c,
                json!({
                    "layout":"pivot", "group_by":["area",column], "sort":"-total",
                    "chart":{"columns":column,"show":"total"}
                }),
            );
            let out = run(db, c, json!({}));
            assert_eq!(keys(&out["row_totals"], "area"), ["a", "b", "d", "c"]);
            assert_eq!(keys(&out["column_totals"], column), names);
            for (i, value) in values.iter().enumerate() {
                assert_eq!(out["column_totals"][i]["total"], *value as f64);
            }
            for (i, value) in [41.0, 31.0, 8.0, 4.0].iter().enumerate() {
                assert_eq!(out["row_totals"][i]["total"], *value);
            }
            assert_eq!(out["totals"][0]["total"], 84.0);
            assert_eq!(out["totals"][0]["_records"], 10);

            c["views"]["deals"]["sort"] = json!(format!("-{column}"));
            let descending = run(db, c, json!({}));
            assert_eq!(
                keys(&descending["column_totals"], column),
                names.into_iter().rev().collect::<Vec<_>>()
            );
            assert_eq!(descending["totals"], out["totals"]);
        }
    })
}

#[test]
fn view_layout_measure_sort_keeps_choice_columns_and_named_series() {
    each(|db, c| {
        let order = json!(["lost", "new", "won"]);
        for layout in ["pivot", "bar"] {
            let mut chart = json!({"show":"total","order":{"stage":order}});
            if layout == "pivot" {
                chart["columns"] = json!("stage");
            }
            configure(
                c,
                json!({
                    "layout":layout, "group_by":["area","stage"], "sort":"-total", "chart":chart
                }),
            );
            let out = run(db, c, json!({}));
            let section = if layout == "pivot" {
                "row_totals"
            } else {
                "axis_totals"
            };
            assert_eq!(keys(&out[section], "area"), ["a", "b", "d", "c"]);
            assert_eq!(
                keys(&out["rows"], "stage"),
                ["lost", "won", "lost", "new", "won", "new", "lost"]
            );
            for (i, value) in [40.0, 22.0, 8.0, 4.0].iter().enumerate() {
                assert_eq!(out[section][i]["total"], *value);
            }
            assert_eq!(out["totals"][0]["total"], 74.0);
            assert_eq!(out["totals"][0]["_records"], 8);
            if layout == "pivot" {
                let cols = &out["column_totals"];
                assert_eq!(keys(cols, "stage"), ["lost", "new", "won"]);
                assert_eq!(cols[0]["total"], 18.0);
                assert_eq!(cols[1]["total"], 10.0);
                assert_eq!(cols[2]["total"], 46.0);
            }

            let v = &mut c["views"]["deals"];
            v["sort"] = json!("-stage");
            let by_name = run(db, c, json!({}));
            assert_eq!(
                keys(&by_name["rows"], "stage"),
                ["won", "lost", "won", "new", "lost", "new", "lost"]
            );
            if layout == "pivot" {
                assert_eq!(
                    keys(&by_name["column_totals"], "stage"),
                    ["won", "new", "lost"]
                );
            }

            c["views"]["deals"]["chart"]
                .as_object_mut()
                .unwrap()
                .remove("order");
            c["views"]["deals"]["sort"] = json!("-total");
            let declared = run(db, c, json!({}));
            if layout == "pivot" {
                assert_eq!(
                    keys(&declared["column_totals"], "stage"),
                    ["new", "won", "lost"]
                );
            } else {
                // A declared choice order alone does not protect a series.
                assert_eq!(
                    keys(&declared["rows"], "stage"),
                    ["won", "lost", "won", "lost", "new", "new", "lost"]
                );
            }
        }
        // A text column has no inherent order. The measure also ranks choice row levels.
        configure(
            c,
            json!({
                "layout":"pivot","group_by":["stage","area"],"sort":"-total",
                "chart":{"columns":"area","show":"total"}
            }),
        );
        let out = run(db, c, json!({}));
        assert_eq!(keys(&out["row_totals"], "stage"), ["won", "lost", "new"]);
        assert_eq!(keys(&out["column_totals"], "area"), ["a", "b", "d", "c"]);
    })
}

#[test]
fn view_layout_measure_sort_keeps_columns_within_each_currency() {
    each(|db, c| {
        configure(
            c,
            json!({
                "layout":"pivot","group_by":["stage","code","area"],"sort":"-sales",
                "measures":{"sales":"sum(price)"},
                "chart":{"columns":"stage","order":{"stage":["lost","new","won"]}}
            }),
        );
        let out = run(db, c, json!({}));
        let cols = &out["column_totals"];
        assert_eq!(keys(cols, "code"), ["USD", "USD", "USD", "EUR", "EUR"]);
        assert_eq!(keys(cols, "stage"), ["lost", "new", "won", "lost", "new"]);
        for (i, val) in [14.0, 2.0, 46.0, 4.0, 8.0].iter().enumerate() {
            assert_eq!(cols[i]["sales"], *val);
        }
        assert_eq!(keys(&out["row_totals"], "area"), ["a", "b", "d", "c"]);
        assert_eq!(keys(&out["totals"], "code"), ["USD", "EUR"]);
        assert_eq!(out["totals"][0]["sales"], 62.0);
        assert_eq!(out["totals"][1]["sales"], 12.0);
    })
}

#[test]
fn view_layout_pivot_orders_each_level() {
    each(|db, c| {
        let row = json!({"day":"2026-02-03","area":"e","amount":35,"stage":"new","code":"EUR"});
        insert_raw(
            db,
            "Deal",
            "extra",
            Some("2026-02-03"),
            Some("2026-02-03"),
            &row.to_string(),
        );
        for (sort, areas) in [
            (Value::Null, ["a", "b", "e", "d"]),
            (json!("-total"), ["a", "b", "e", "d"]),
            (json!("total"), ["c", "d", "e", "b"]),
        ] {
            configure(
                c,
                json!({"layout":"pivot","group_by":["code","area","stage"],"limit":4,"chart":{"columns":"stage"}}),
            );
            if !sort.is_null() {
                c["views"]["deals"]["sort"] = sort;
            }
            let out = run(db, c, json!({}));
            let margins = out["row_totals"].as_array().unwrap();
            assert_eq!(
                margins
                    .iter()
                    .map(|r| r["area"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                areas
            );
            let mut cells = Vec::new();
            for row in out["rows"].as_array().unwrap() {
                cells.push(row["area"].as_str().unwrap());
            }
            cells.dedup();
            assert_eq!(cells, areas);
        }
        configure(
            c,
            json!({"layout":"pivot","group_by":["code","stage","area","day"],"sort":"-total","limit":3,"chart":{"columns":"stage"}}),
        );
        let out = run(db, c, json!({}));
        let margins = &out["row_totals"];
        assert_eq!(margins[0]["day"], "2026-02-01");
        assert_eq!(margins[1]["day"], "2026-01-01");
        assert_eq!(margins[2]["area"], "b");
        assert_eq!(margins[2]["day"], "2026-02-28");
    })
}

#[test]
fn view_layout_pivot_explicit_limit_above_default() {
    each(|db, c| {
        for i in 0..102 {
            let row =
                json!({"day":"2026-07-01","area":format!("group{i}"),"stage":"won","amount":1});
            insert_raw(
                db,
                "Deal",
                &format!("item{i}"),
                Some("2026-07-01"),
                Some("2026-07-01"),
                &row.to_string(),
            );
        }
        for (limit, count) in [(101, 101), (1000, 102)] {
            configure(
                c,
                json!({"layout":"pivot","group_by":["area","stage"],"limit":limit,"chart":{"columns":"stage"}}),
            );
            assert!(views::check(c).is_empty());
            let out = run(db, c, json!({"from":"2026-07-01"}));
            assert_eq!(out["rows"].as_array().unwrap().len(), count);
            assert_eq!(out["row_totals"].as_array().unwrap().len(), count);
            assert_eq!(out["truncated"], count < 102);
            assert_eq!(out["column_totals"][0]["n"], 102);
        }
    })
}

#[test]
fn view_layout_margins_only_at_returned_positions() {
    each(|db, c| {
        set_time(Some(
            (basewright_expr::time::days_from_civil(2026, 12, 1) * 86400000) as u64,
        ));
        for (day, amount) in [("2026-10-31", 7), ("2026-11-02", 9)] {
            let row = json!({"day":day,"area":"a","amount":amount});
            insert_raw(db, "Deal", day, Some(day), Some(day), &row.to_string());
        }
        for (layout, section) in [("pivot", "column_totals"), ("bar", "axis_totals")] {
            let mut options = json!({"layout":layout,"group_by":["day(day)","area"],"compare":"previous_period","chart":{"show":"total"}});
            if layout == "pivot" {
                options["chart"]["columns"] = json!("day(day)");
            }
            configure(c, options);
            let out = run(db, c, json!({"from":"2026-11-01","to":"2026-11-30"}));
            let margins = out[section].as_array().unwrap();
            let rows = out["rows"].as_array().unwrap();
            assert_eq!(margins.len(), rows.len());
            for margin in margins {
                assert!(rows.iter().any(|r| r["day(day)"] == margin["day(day)"]));
                assert_eq!(margin["_previous"]["total"], 0.0);
            }
            assert_eq!(out["totals"][0]["_previous"]["total"], 7.0);
            if layout == "pivot" {
                assert_eq!(out["row_totals"][0]["_previous"]["total"], 7.0);
            }
        }
    })
}

#[test]
fn view_layout_other_counts_per_dimension() {
    each(|db, c| {
        let extra = json!({"day":"2026-05-02","area":"third","code":"EUR","price":1,"stage":"won"});
        insert_raw(
            db,
            "Deal",
            "third",
            Some("2026-05-02"),
            Some("2026-05-02"),
            &extra.to_string(),
        );
        configure(
            c,
            json!({"layout":"bar","group_by":["code","area","stage"],"limit":1,"measures":{"total":"sum(price)"}}),
        );
        let split = run(db, c, json!({"to":"2026-05-02"}));
        for (currency, count) in [("USD", 1), ("EUR", 2)] {
            let joined: Vec<_> = split["rows"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["code"] == currency && r["_other"] == true)
                .collect();
            assert!(!joined.is_empty());
            for row in joined {
                assert_eq!(row["_other_by"], json!({"area":count}));
                assert_eq!(row["_groups"], count);
            }
        }
        for i in 0..12 {
            let row = json!({"day":"2026-07-01","area":format!("g{i:02}"),"code":format!("c{i:02}"),"amount":1});
            insert_raw(
                db,
                "Deal",
                &format!("s{i}"),
                Some("2026-07-01"),
                Some("2026-07-01"),
                &row.to_string(),
            );
        }
        configure(
            c,
            json!({"layout":"bar","group_by":["area","code"],"limit":1,"sort":"area","measures":{"total":"sum(amount)"},"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({"from":"2026-07-01","to":"2026-07-01"}));
        assert_eq!(out["rows"].as_array().unwrap().len(), 9, "{}", out["rows"]);
        for r in out["rows"].as_array().unwrap().iter().skip(1) {
            assert_eq!(r["_groups"], 11);
            assert_eq!(r["_other_by"]["area"], 11);
            if r["code"].is_null() {
                assert_eq!(r["_other_by"], json!({"area":11,"code":4}));
            } else {
                assert_eq!(r["_other_by"], json!({"area":11}));
            }
        }
        assert_eq!(out["axis_totals"][1]["_groups"], 11);
        assert_eq!(out["axis_totals"][1]["_other_by"], json!({"area":11}));
        configure(
            c,
            json!({"layout":"bar","group_by":["month(day)","code"],"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({"from":"2026-07-01","to":"2026-08-31"}));
        for i in [8, 17] {
            assert_eq!(out["rows"][i]["_other_by"], json!({"code":4}));
            assert_eq!(out["rows"][i]["_groups"], 4);
        }
        assert_eq!(out["rows"][17]["_records"], 0);
    })
}

#[test]
fn view_layout_served_show_preserves_shape() {
    each(|db, c| {
        let actor = who("a", &["limited"]);
        for show in [
            json!("total"),
            json!(["total"]),
            json!(["total", "mean"]),
            json!(["total", "private"]),
        ] {
            configure(
                c,
                json!({"layout":"bar","group_by":["area"],"chart":{"show":show}}),
            );
            let served = access::contract_for(c, &actor);
            let expected = if show == json!(["total", "private"]) {
                json!(["total"])
            } else {
                show.clone()
            };
            assert_eq!(served["views"]["deals"]["chart"]["show"], expected);
            let names = if expected.is_string() {
                json!([expected])
            } else {
                expected
            };
            assert_eq!(views::list(c, &actor)[0]["chart"]["show"], names);
            assert_eq!(
                views::run(db, c, &actor, "deals", &json!({})).unwrap()["chart"]["show"],
                names
            );
        }
    })
}

#[test]
fn view_layout_table_compared_to() {
    each(|db, c| {
        configure(c, json!({"compare":"previous_period","group_by":["area"]}));
        for (end, expected) in [
            ("2026-02-28", json!("2026-02-15")),
            ("2026-02-15", Value::Null),
            ("2026-02-04", Value::Null),
        ] {
            let out = run(db, c, json!({"from":"2026-02-01","to":end}));
            assert_eq!(out["date"]["compared_to"], expected);
            assert_eq!(
                out["date"].get("compared_to").is_some(),
                !expected.is_null()
            );
        }
    })
}

#[test]
fn view_layout_choice_axis_limit() {
    each(|db, c| {
        c["entities"]["Deal"]["fields"]["stage"]["values"] = json!(["new", "lost", "won"]);
        for layout in ["donut", "bar"] {
            configure(
                c,
                json!({"layout":layout,"group_by":["stage"],"limit":2,"chart":{"show":"total"}}),
            );
            let out = run(db, c, json!({}));
            let rows = &out["rows"];
            assert_eq!(rows[0]["stage"], "lost");
            assert_eq!(rows[1]["stage"], "won");
            assert_eq!(rows[2]["_other"], true);
            assert_eq!(rows[2]["total"], 10.0);
            assert_eq!(rows[2]["_other_by"], json!({"stage":1}));
            assert_eq!(out["totals"][0]["total"], 74.0);

            let v = &mut c["views"]["deals"];
            v["limit"] = json!(1);
            v["chart"]["show"] = json!("n");
            let tied = run(db, c, json!({}));
            assert_eq!(tied["rows"][0]["stage"], "lost");

            c["views"]["deals"]["chart"] = json!({"show":"total","order":{"stage":["new"]}});
            assert_eq!(run(db, c, json!({}))["rows"][0]["stage"], "new");
            c["views"]["deals"]["chart"] = json!({"show":"total"});
            for (sort, first) in [("stage", "lost"), ("n", "new")] {
                c["views"]["deals"]["sort"] = json!(sort);
                assert_eq!(run(db, c, json!({}))["rows"][0]["stage"], first);
            }
        }
        configure(
            c,
            json!({"layout":"bar","group_by":["stage","area"],"limit":1,"chart":{"show":"total"}}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["axis_totals"][0]["stage"], "won");
        assert_eq!(out["axis_totals"][0]["total"], 46.0);
        assert_eq!(out["axis_totals"][1]["_other"], true);
        assert_eq!(out["axis_totals"][1]["total"], 28.0);
    })
}

#[test]
fn view_layout_choice_series_limit() {
    each(|db, c| {
        let stages = ["new", "lost", "c", "d", "e", "f", "g", "h", "i", "won"];
        c["entities"]["Deal"]["fields"]["stage"]["values"] = json!(stages);
        for (i, stage) in stages.iter().enumerate() {
            let day = "2026-05-01";
            let row = json!({"day":day,"stage":stage,"amount":([2,1,2,4,3,6,5,8,7,9][i])});
            insert_raw(
                db,
                "Deal",
                &format!("s{i}"),
                Some(day),
                Some(day),
                &row.to_string(),
            );
        }
        for layout in ["bar", "line"] {
            configure(
                c,
                json!({"layout":layout,"group_by":["month(day)","stage"],"chart":{"show":"total"}}),
            );
            let out = run(db, c, json!({"from":"2026-05-01","to":"2026-05-31"}));
            let rows = out["rows"].as_array().unwrap();
            let kept: Vec<_> = rows.iter().map(|r| r["stage"].clone()).collect();
            assert_eq!(
                json!(kept),
                json!(["new", "d", "e", "f", "g", "h", "i", "won", null])
            );
            assert_eq!(rows[8]["_other"], true);
            assert_eq!(rows[8]["_groups"], 2);
            assert_eq!(rows[8]["total"], 3.0);

            // An explicit series order selects the eight, including the two smallest.
            let v = &mut c["views"]["deals"];
            v["sort"] = json!("-total");
            v["chart"]["order"] = json!({"stage":["lost","new","h","g","f","e","d","c","i","won"]});
            let sorted = run(db, c, json!({"from":"2026-05-01","to":"2026-05-31"}));
            let rows = sorted["rows"].as_array().unwrap();
            let kept: Vec<_> = rows.iter().map(|r| r["stage"].clone()).collect();
            assert_eq!(json!(kept), json!(["lost","new","h","g","f","e","d","c",null]));
            assert_eq!(rows[8]["_other_by"], json!({"stage":2}));
            assert_eq!(rows[8]["total"], 16.0);
            assert_eq!(sorted["totals"], out["totals"]);
            if layout == "bar" {
                assert_eq!(sorted["axis_totals"], out["axis_totals"]);
            }
        }
    })
}

#[test]
fn view_layout_pinned_money_names_the_code_in_catalogue_and_result() {
    each(|db, c| {
        configure(c, json!({
            "layout":"number", "where":"stage == 'won' && code == 'USD'",
            "measures":{"sales":"sum(price)"}
        }));
        for result in [views::list(c, &root())[0].clone(), run(db, c, json!({}))] {
            let m = &result["measures"][0];
            assert_eq!(m["currency_field"], "code");
            assert_eq!(m["currency"], "USD");
        }
    })
}

#[test]
fn view_layout_pinned_money_stays_private_when_currency_is_hidden() {
    each(|db, c| {
        configure(c, json!({
            "layout":"number", "where":"code == 'USD'",
            "measures":{"sales":"sum(price)", "n":"count()"}
        }));
        let actor = who("b", &["limited"]);
        assert_eq!(views::list(c, &actor).len(), 1);
        c["entities"]["Deal"]["fields"]["code"]["read"] = json!(["partial"]);
        // The condition itself would expose an unreadable field.
        assert!(views::list(c, &actor).is_empty());
        assert!(views::run(db, c, &actor, "deals", &json!({})).is_err());
    })
}

#[test]
fn view_layout_plain_pinned_summary_keeps_legacy_metadata() {
    each(|db, c| {
        configure(c, json!({
            "where":"code == 'USD'", "measures":{"sales":"sum(price)"}
        }));
        for result in [views::list(c, &root())[0].clone(), run(db, c, json!({}))] {
            let m = &result["measures"][0];
            assert_eq!(m, &json!({"name":"sales","of":"sum(price)"}));
        }
        // A named period also requests typed measures, independently of layouts.
        c["views"]["deals"]["period"] = json!("this_year");
        let result = run(db, c, json!({}));
        let m = &result["measures"][0];
        assert_eq!(m["currency_field"], "code");
        assert!(m.get("currency").is_none());
    })
}

#[test]
fn view_layout_choice_visible_measure_and_currency() {
    each(|db, c| {
        configure(
            c,
            json!({"layout":"bar","group_by":["stage"],"limit":1,"chart":{"show":["private","total"]},
                "measures":{"n":"count(stage == 'new')","private":"sum(secret, stage == 'lost')","total":"sum(amount)"}}),
        );
        let actor = who("a", &["limited"]);
        let out = views::run(db, c, &actor, "deals", &json!({})).unwrap();
        assert_eq!(out["chart"]["show"], json!(["total"]));
        assert_eq!(out["rows"][0]["stage"], "won");
        assert!(out["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("private").is_none()));
        assert_eq!(run(db, c, json!({}))["rows"][0]["stage"], "lost");

        configure(
            c,
            json!({"layout":"donut","group_by":["code","stage"],"limit":1,
                "measures":{"money":"sum(price)"},"chart":{"show":"money"}}),
        );
        let out = run(db, c, json!({}));
        assert_eq!(out["rows"][0]["code"], "USD");
        assert_eq!(out["rows"][0]["stage"], "won");
        assert_eq!(out["rows"][1]["money"], 16.0);
        assert_eq!(out["rows"][2]["code"], "EUR");
        assert_eq!(out["rows"][2]["stage"], "new");
        assert_eq!(out["rows"][3]["money"], 4.0);
    })
}
