use crate::test_support::*;
use basewright_core::{access, check_contract, db::Db, views};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: {timezone: "+08:00", currency: MYR}
roles:
  team: {title: Team}
  limited: {title: Limited}
  partial: {title: Partial}
entities:
  Account:
    label: name
    fields:
      name: {type: text}
    access:
      - {roles: [team], allow: [read]}
  Customer:
    fields:
      region: {type: text}
      owner: {type: text}
      since: {type: date}
      account: {type: ref, entity: Account}
      file: {type: file}
    computed:
      zone: {type: text, expr: "lower(region)"}
    access:
      - {roles: [team], allow: [read], where: "owner == user.name"}
      - {roles: [partial], allow: [read], fields: [owner]}
      - {roles: [partial], allow: [read], where: "owner == user.name"}
  Deal:
    fields:
      customer: {type: ref, entity: Customer}
      owner: {type: text}
      due: {type: datetime}
      amount: {type: number}
      cost: {type: money}
      fee: {type: money, currency: USD}
      code: {type: text}
      other: {type: text}
      price: {type: money, currency: code}
      tax: {type: money, currency: other}
      private_flag: {type: number, read: [limited]}
    computed:
      buyer: {type: text, expr: "owner"}
    access:
      - {roles: [team, limited], allow: [read]}
      - {roles: [partial], allow: [read], fields: [owner, customer]}
      - {roles: [partial], allow: [read], where: "owner == user.name"}
views:
  regions:
    on: Deal
    group_by: [customer.region]
    measures: {n: "count()"}
  accounts:
    on: Deal
    group_by: [customer.account]
    measures: {n: "count()"}
  totals:
    on: Deal
    measures:
      n: "count()"
      selected: "count(amount > 0)"
      total: "sum(amount, max(1, 2) == 2 && owner == 'a')"
      errors: "count(1 / 0 == 1)"
      mean: "avg(amount)"
      low: "min(amount)"
      high: "max(amount)"
      spent: "sum(cost)"
      average: "avg(cost)"
      unit: "ratio(spent, n)"
      share: "percent(selected, n)"
      relative: "ratio(spent, average)"
      zero: "ratio(n, errors)"
      restricted: "sum(private_flag)"
      flagged: "count(private_flag > 0)"
      subtotal: "sum(amount, private_flag > 0)"
      fraction: "ratio(flagged, n)"
      rate: "percent(n, restricted)"
"#;

fn each(test: fn(Db, Value)) {
    for (db, c) in [Some(open(CONTRACT)), pg(CONTRACT)].into_iter().flatten() {
        for (entity, id, data) in [
            ("Account", "k", json!({"name":"Main"})),
            (
                "Customer",
                "x",
                json!({"owner":"a","region":"North","account":"k"}),
            ),
            (
                "Customer",
                "y",
                json!({"owner":"b","region":"Restricted","account":"k"}),
            ),
            (
                "Deal",
                "a",
                json!({"owner":"a","customer":"x","amount":1.004,"cost":1.004,"due":"2026-12-31T16:00:00Z","private_flag":98765}),
            ),
            (
                "Deal",
                "b",
                json!({"owner":"b","customer":"y","amount":2.004,"cost":2.004,"due":"2024-12-29T16:00:00Z"}),
            ),
            (
                "Deal",
                "c",
                json!({"owner":"a","customer":"missing","due":"invalid"}),
            ),
        ] {
            insert_raw(
                &db,
                entity,
                id,
                Some("2026-01-01"),
                Some("2026-01-01"),
                &data.to_string(),
            );
        }
        test(db, c);
    }
}

#[test]
fn view_measure_values() {
    each(|db, mut c| {
        // Strict validation rejects this condition. Exercise the evaluator directly.
        c["views"]["totals"]["measures"]["neither"] = json!("count(amount)");
        let out = views::run(&db, &c, &root(), "totals", &json!({})).unwrap();
        let row = &out["rows"][0];
        for (k, v) in [
            ("n", json!(3)),
            ("selected", json!(2)),
            ("total", json!(1.0)),
            ("total_empty", json!(1)),
            ("errors", json!(0)),
            ("neither", json!(0)),
            ("mean", json!(1.504)),
            ("average", json!(1.5)),
            ("low", json!(1.004)),
            ("high", json!(2.004)),
            ("spent", json!(3.0)),
            ("unit", json!(1.0027)),
            ("share", json!(66.67)),
            ("relative", json!(2.0)),
            ("zero", Value::Null),
        ] {
            assert_eq!(row[k], v, "{k}");
        }
        for m in out["measures"].as_array().unwrap() {
            let name = m["name"].as_str().unwrap();
            assert_eq!(
                row[format!("{name}_empty")],
                match name {
                    "restricted" => 2,
                    "mean" | "average" | "low" | "high" | "spent" | "total" => 1,
                    _ => 0,
                },
                "{name}"
            );
            match name {
                "average" | "spent" | "unit" => {
                    assert_eq!(m["type"], "money");
                    assert_eq!(m["currency"], "MYR");
                }
                "mean" | "relative" | "low" | "high" | "zero" => assert_eq!(m["type"], "number"),
                "share" | "rate" => assert_eq!(m["type"], "percent"),
                "selected" | "n" | "errors" | "neither" | "flagged" => {
                    assert_eq!(m["type"], "count")
                }
                _ => assert_eq!(m["type"], "number"),
            }
        }
        assert_eq!(out["rows"][0]["flagged"], 1);
        assert_eq!(out["rows"][0]["subtotal"], 1.0);
        let mut spec = json!({"entity":"Deal","group_by":["code"],"measures":{"n":"count()","a":"avg(price)","b":"min(price)","c":"max(price)","d":"sum(price)","r":"ratio(a,n)","p":"percent(a,d)"}});
        let out = views::summarize(&db, &c, &root(), &spec).unwrap();
        for m in out["measures"].as_array().unwrap() {
            if m["type"] == "money" {
                assert_eq!(m["currency_field"], "code");
            }
        }
        for k in ["a", "b", "c", "r", "p"] {
            assert!(out["rows"][0][k].is_null());
        }
        assert_eq!(out["rows"][0]["d"], 0.0);
        spec["measures"] = json!({"n":"count()","a":"sum(amount)","b":"avg(amount)","c":"min(amount)","d":"max(amount)","r":"ratio(a,n)","p":"percent(n,n)"});
        let summary = views::summarize(&db, &c, &root(), &spec).unwrap();
        assert_eq!(summary["rows"][0]["r"], 1.0027);
        assert_eq!(summary["rows"][0]["p"], 100.0);
        spec["group_by"] = json!([]);
        spec["measures"] = json!({"a":"avg(price)"});
        let err = views::summarize(&db, &c, &root(), &spec).unwrap_err();
        assert!(err.2.contains("currencies") && !err.2.contains("code"));
        spec["filters"] = json!([{"field":"code","op":"eq","value":"USD"}]);
        let pinned = views::summarize(&db, &c, &root(), &spec).unwrap();
        assert_eq!(pinned["measures"][0]["currency_field"], "code");
        for of in ["count(owner == 'a')", "sum(amount, true)"] {
            spec["measures"] = json!({"n":of});
            let err = views::summarize(&db, &c, &root(), &spec).unwrap_err();
            assert_eq!(err.0, 400);
            assert!(err.2.contains("only for views in the contract"));
        }
    });
}

#[test]
fn view_measure_empty_sums_in_division() {
    each(|db, mut c| {
        c["views"]["results"] = json!({"on":"Deal","measures":{
            "won":"sum(amount, owner == 'z')",
            "total":"sum(amount)",
            "share":"percent(won, total)",
            "fraction":"ratio(won, total)",
            "inverse":"percent(total, won)",
            "missing":"avg(price)",
            "relative":"ratio(missing, total)"
        },"group_by":["code"]});
        let out = views::run(&db, &c, &root(), "results", &json!({})).unwrap();
        let row = &out["rows"][0];
        assert_eq!(row["won"], 0.0);
        assert_eq!(row["share"], 0.0);
        assert_eq!(row["fraction"], 0.0);
        assert_eq!(row.get("inverse"), Some(&Value::Null));
        assert_eq!(row.get("relative"), Some(&Value::Null));
    });
}

#[test]
fn view_measure_bucket_drill() {
    each(|db, mut c| {
        c["app"]["timezone"] = json!("+00:00");
        for (entry, value) in [
            ("year(due)", "2026"),
            ("week(due)", "2026-W53"),
            ("quarter(due)", "2026-Q4"),
            ("month(due)", "2026-12"),
            ("day(due)", "2026-12-31"),
        ] {
            c["views"]["dates"] =
                json!({"on":"Deal","group_by":[entry],"measures":{"n":"count()"}});
            let args = json!({"group":{(entry):value}});
            let expected = views::run(&db, &c, &root(), "dates", &args).unwrap();
            assert_eq!(expected["records"], json!(["a"]));
            for sent in [value.to_owned(), format!("%22{value}%22")] {
                let path = format!("/api/v1/views/dates?group.{entry}={sent}");
                let out = basewright_core::handle(&db, &c, &root(), "GET", &path, "").unwrap();
                assert_eq!(out, (200, expected.clone()), "{path}");
            }
        }
        let args =
            views::query_args("group.amount=2026&group.customer.region=2026&group.year(due)=null")
                .unwrap();
        assert_eq!(
            args["group"],
            json!({"amount":2026,"customer.region":2026,"year(due)":null})
        );
    });
}

#[test]
fn view_measure_dates() {
    each(|db, c| {
        for (kind, value, first, last) in [
            ("day", "2027-01-01", "2027-01-01", "2027-01-01"),
            ("week", "2026-W53", "2026-12-28", "2027-01-03"),
            ("week", "2025-W01", "2024-12-30", "2025-01-05"),
            ("month", "2027-01", "2027-01-01", "2027-01-31"),
            ("quarter", "2027-Q1", "2027-01-01", "2027-03-31"),
            ("year", "2027", "2027-01-01", "2027-12-31"),
        ] {
            let key = format!("{kind}(due)");
            let spec = json!({"entity":"Deal","group_by":[key],"measures":{"n":"count()"}});
            let out = views::summarize(&db, &c, &root(), &spec).unwrap();
            let rows = out["rows"].as_array().unwrap();
            let row = rows.iter().find(|r| r[&key] == value).unwrap();
            assert_eq!(
                row["list_filter"],
                format!("due.from={first}&due.to={last}")
            );
            let list = basewright_core::listing::list(
                &db,
                &c,
                &root(),
                "Deal",
                &c["entities"]["Deal"],
                row["list_filter"].as_str().unwrap(),
            )
            .unwrap();
            assert_eq!(list["total"], row["n"]);
            assert_eq!(rows.last().unwrap()["list_filter"], "due=");
            assert_eq!(
                out["measures"][0].get("type").is_some(),
                !matches!(kind, "day" | "month")
            );
        }
    });
}

#[test]
fn view_measure_links() {
    each(|db, mut c| {
        let actor = who("a", &["team"]);
        for (who, key, n) in [(&actor, "North", 1), (&actor, "null", 2)] {
            let path = format!("/api/v1/views/regions?group.customer.region={key}");
            let drill = basewright_core::handle(&db, &c, who, "GET", &path, "")
                .unwrap()
                .1;
            assert_eq!(drill["records"].as_array().unwrap().len(), n);
            let value = if key == "null" {
                Value::Null
            } else {
                json!(key)
            };
            assert_eq!(
                drill,
                views::run(
                    &db,
                    &c,
                    who,
                    "regions",
                    &json!({"group":{"customer.region":value}})
                )
                .unwrap()
            );
        }
        for actor in [actor, who("a", &["partial"])] {
            let spec =
                json!({"entity":"Deal","group_by":["customer.region"],"measures":{"n":"count()"}});
            let summary = views::summarize(&db, &c, &actor, &spec).unwrap();
            let out = views::run(&db, &c, &actor, "regions", &json!({})).unwrap();
            assert!(!summary.to_string().contains("Restricted"), "{summary}");
            assert_eq!(summary["records"], out["records"]);
            assert_eq!(summary["rows"].as_array().unwrap().len(), 2);
            for (row, expected) in summary["rows"]
                .as_array()
                .unwrap()
                .iter()
                .zip(out["rows"].as_array().unwrap())
            {
                assert_eq!(row["customer.region"], expected["customer.region"]);
                assert_eq!(row["n"], expected["n"]);
            }
            assert_eq!(out["records"], 3);
            assert_eq!(out["rows"][0]["customer.region"], "North");
            assert_eq!(
                out["rows"][1],
                json!({"customer.region":null,"n":2,"n_empty":0})
            );
            assert!(!out.to_string().contains("Restricted"));
            assert!(summary["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["list_filter"].is_null()));
            assert!(views::list(&c, &actor)
                .iter()
                .any(|x| x["name"] == "regions"));
            assert!(access::contract_for(&c, &actor)["views"]
                .get("regions")
                .is_some());
            let accounts = views::run(&db, &c, &actor, "accounts", &json!({})).unwrap();
            assert_eq!(accounts["rows"][0]["customer.account"], "k");
            assert_eq!(
                accounts["rows"][0].get("customer.account_label").is_some(),
                actor.roles == ["team"]
            );
        }
        let mixed = json!({"entity":"Deal","group_by":["customer.account","year(due)"],"measures":{"n":"count()"}});
        let summary = views::summarize(&db, &c, &who("a", &["team"]), &mixed).unwrap();
        assert!(summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["list_filter"].is_null()));
        assert!(summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["customer.account_label"] == "Main"));
        let spec = json!({"entity":"Deal","filters":[{"field":"customer.region","op":"eq","value":"North"}],"measures":{"n":"count()"}});
        assert_eq!(
            views::summarize(&db, &c, &root(), &spec).unwrap_err().1,
            "unknown_filter"
        );
        c["entities"]["Deal"]["access"][1]["fields"] = json!(["owner"]);
        let actor = who("a", &["partial"]);
        let out = views::run(&db, &c, &actor, "regions", &json!({})).unwrap();
        assert_eq!(out["records"], 2);
        for group in ["customer.unknown", "customer.region"] {
            for limit in [10, 0] {
                let spec = json!({"entity":"Deal","group_by":[group],"measures":{"n":"count()"},"limit":limit});
                let err = views::summarize(&db, &c, &actor, &spec).unwrap_err();
                assert_eq!(err, refusal(group));
            }
        }
    });
}

fn refusal(field: &str) -> basewright_core::ApiErr {
    (
        400,
        "unknown_filter",
        format!("cannot filter on `{field}`: it is not a field"),
        Some(field.into()),
    )
}

#[test]
fn view_measure_bucket_refusals() {
    each(|db, c| {
        let actor = who("a", &["team"]);
        for kind in ["day", "week", "month", "quarter", "year"] {
            for field in ["private_flag", "unknown"] {
                let entry = format!("{kind}({field})");
                let spec = json!({"entity":"Deal","group_by":[entry],"measures":{"n":"count()"}});
                assert_eq!(
                    views::summarize(&db, &c, &actor, &spec).unwrap_err(),
                    refusal(field)
                );
            }
        }
    });
}

#[test]
fn view_measure_condition_access() {
    each(|db, mut c| {
        let actor = who("a", &["team"]);
        c["views"]["selected"] = json!({
            "on":"Deal",
            "measures":{
                "all":"count()",
                "chosen":"count(private_flag > 0)",
                "part":"ratio(chosen, all)"
            }
        });
        let out = views::run(&db, &c, &actor, "selected", &json!({})).unwrap();
        let list = json!(views::list(&c, &actor));
        let served = access::contract_for(&c, &actor);
        let item = list
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "selected")
            .unwrap();
        for reply in [&out, item, &served["views"]] {
            assert!(!reply.to_string().contains("private_flag"), "{reply}");
        }
        assert_eq!(
            served["views"]["selected"]["measures"],
            json!({"all":"count()"})
        );
        assert_eq!(out["rows"][0], json!({"all":3,"all_empty":0}));
        for field in ["private_flag", "missing"] {
            let spec = json!({
                "entity": "Deal",
                "measures": {
                    "chosen": format!("count({field} > 0)"),
                    "all": "count()",
                    "part": "ratio(chosen, all)"
                }
            });
            let err = views::summarize(&db, &c, &actor, &spec).unwrap_err();
            assert_eq!(err.0, 400);
            assert_eq!(err.2, "chosen: expressions are only for views in the contract");
        }
    });
}

#[test]
fn view_measure_visibility() {
    each(|db, mut c| {
        let actor = who("a", &["team"]);
        let partial = who("a", &["partial"]);
        for user in [&actor, &partial] {
            let list = json!(views::list(&c, user));
            let served = access::contract_for(&c, user);
            let run = views::run(&db, &c, user, "totals", &json!({})).unwrap();
            for answer in [&list, &served["views"], &run] {
                assert!(!answer.to_string().contains("private_flag"));
                assert!(!answer.to_string().contains("98765"));
            }
            for name in ["restricted", "flagged", "subtotal", "fraction", "rate"] {
                assert!(run["rows"][0].get(name).is_none());
                assert!(served["views"]["totals"]["measures"].get(name).is_none());
            }
            let spec = json!({"entity":"Deal","group_by":[],"measures":{"a":"avg(private_flag)","n":"count()","r":"ratio(a,n)"}});
            assert_eq!(
                views::summarize(&db, &c, user, &spec).unwrap_err().1,
                "unknown_filter"
            );
        }
        let spec = json!({"entity":"Deal","group_by":[],"measures":{"n":"count()","a":"avg(amount)","b":"percent(a,n)"}});
        let summary = views::summarize(&db, &c, &partial, &spec).unwrap();
        for name in ["a", "b"] {
            assert!(summary["rows"][0].get(name).is_none());
            assert!(summary["rows"][0].get(format!("{name}_empty")).is_none());
        }
        let out = views::run(&db, &c, &partial, "totals", &json!({})).unwrap();
        for k in [
            "mean", "spent", "unit", "relative", "total", "selected", "share",
        ] {
            assert!(out["rows"][0].get(k).is_none(), "{k}");
        }
        c["views"]["totals"]["sort"] = json!("-rate");
        assert_eq!(
            views::run(&db, &c, &actor, "totals", &json!({}))
                .unwrap_err()
                .0,
            404
        );
        assert!(!views::list(&c, &actor)
            .iter()
            .any(|x| x["name"] == "totals"));
        assert!(access::contract_for(&c, &actor)["views"]
            .get("totals")
            .is_none());
        c["views"]["totals"]["sort"] = json!("-unit");
        assert_eq!(
            views::run(&db, &c, &partial, "totals", &json!({}))
                .unwrap_err()
                .0,
            404
        );
        for (entity, field) in [
            ("Deal", "customer"),
            ("Customer", "region"),
            ("Customer", ""),
        ] {
            let mut restricted = c.clone();
            if field.is_empty() {
                restricted["entities"][entity]["access"] =
                    json!([{"roles":["limited"],"allow":["read"]}]);
            } else {
                restricted["entities"][entity]["fields"][field]["read"] = json!(["limited"]);
            }
            let err = views::run(&db, &restricted, &actor, "regions", &json!({})).unwrap_err();
            assert_eq!(
                err,
                views::run(&db, &restricted, &actor, "absent", &json!({})).unwrap_err()
            );
            assert!(!views::list(&restricted, &actor)
                .iter()
                .any(|x| x["name"] == "regions"));
            assert!(access::contract_for(&restricted, &actor)["views"]
                .get("regions")
                .is_none());
            let report = basewright_core::changes::report(&db, &json!({}), &restricted);
            assert!(report["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|line| line["text"] == "Role team gets nothing (withheld) for view regions"));
            for path in ["customer.region", "customer.unknown", "missing.region"] {
                let spec = json!({"entity":"Deal","group_by":[path],"measures":{"n":"count()"}});
                let err = views::summarize(&db, &restricted, &actor, &spec).unwrap_err();
                assert_eq!((err.0, err.1), (400, "unknown_filter"));
                assert_eq!(
                    err.2,
                    format!("cannot filter on `{path}`: it is not a field")
                );
            }
        }
    });
}

#[test]
fn view_measure_contract_errors() {
    let mut c: Value = serde_yaml::from_str(CONTRACT).unwrap();
    assert_eq!(check_contract(&c), Vec::<String>::new());
    for (entry, msg) in [
        ("customer.created_at", "stored ref"),
        ("customer.zone", "stored ref"),
        ("customer.file", "stored ref"),
        ("customer.account.name", "stored ref"),
        ("buyer.region", "stored ref"),
        ("owner.region", "stored ref"),
        ("month(customer.since)", "own date"),
        ("week(amount)", "own date"),
    ] {
        c["views"]["regions"]["group_by"] = json!([entry]);
        assert!(
            check_contract(&c).iter().any(|s| s.contains(msg)),
            "{entry}"
        );
    }
    c["views"]["regions"]["group_by"] = json!(["code", "other"]);
    for (of, msg) in [
        ("sum(customer.owner, true)", "own field"),
        ("avg(owner)", "own field"),
        ("min(customer.owner)", "own field"),
        ("count(customer.region == 'West')", "own field"),
        ("sum(amount, absent)", "own field"),
        ("count(owner ==)", "expression:"),
        ("ratio(x,n)", "itself"),
        ("percent(absent,n)", "unknown measure"),
        ("ratio(n)", "two measure names"),
        ("percent(r,n)", "ratio or percent"),
        ("ratio(costs,fees)", "same fixed currency"),
        ("percent(prices,taxes)", "same currency field"),
        ("median(amount)", "count()"),
    ] {
        c["views"]["regions"]["measures"] = json!({"x":of,"n":"count()","r":"ratio(n,n)","costs":"sum(cost)","fees":"max(fee)","prices":"min(price)","taxes":"avg(tax)"});
        let errors = check_contract(&c);
        assert!(errors.iter().any(|s| s.contains(msg)), "{of}: {errors:?}");
    }
    c["views"]["regions"]["measures"] =
        json!({"a":"avg(price)","b":"min(price)","x":"percent(a,b)"});
    assert!(check_contract(&c).is_empty());
    c["views"]["regions"]["group_by"] = json!([]);
    for of in ["avg(price)", "min(price)", "max(price)", "sum(price, true)"] {
        c["views"]["regions"]["measures"] = json!({"x":of});
        assert!(check_contract(&c)
            .iter()
            .any(|s| s.contains("add code to group_by")));
    }
}

#[test]
fn view_measure_legacy_and_currency() {
    each(|db, mut c| {
        let mut spec =
            json!({"entity":"Deal","group_by":[],"measures":{"n":"count()","s":"sum(cost)"}});
        let legacy = views::summarize(&db, &c, &root(), &spec).unwrap();
        assert_eq!(
            legacy["measures"],
            json!([{"name":"n","of":"count()"},{"name":"s","of":"sum(cost)"}])
        );
        let partial = who("a", &["partial"]);
        for groups in [json!([]), json!(["year(created_at)"])] {
            let expected = json!({"name":"s","hidden":true});
            c["views"]["summary"] =
                json!({"on":"Deal","measures":spec["measures"],"group_by":groups});
            let out = views::run(&db, &c, &partial, "summary", &json!({})).unwrap();
            assert_eq!(out["measures"][1], expected);
        }
        spec["measures"] = json!({"s":"max(fee)","t":"sum(cost)","n":"count()","r":"ratio(s,n)"});
        let typed = views::summarize(&db, &c, &root(), &spec).unwrap();
        for m in typed["measures"].as_array().unwrap() {
            if m["name"] == "s" || m["name"] == "r" {
                assert_eq!(m["currency"], "USD");
            }
        }
        c["entities"]["Deal"]["fields"]["code"]["read"] = json!(["limited"]);
        let actor = who("a", &["team"]);
        spec["measures"] = json!({"n":"count()","x":"avg(price)"});
        let err = views::summarize(&db, &c, &actor, &spec).unwrap_err();
        assert_eq!(err.1, "unknown_filter");
        assert!(!err.2.contains("code"));
        c["views"]["prices"] = json!({"on":"Deal","group_by":["code"],"measures":spec["measures"]});
        assert_eq!(
            views::run(&db, &c, &actor, "prices", &json!({}))
                .unwrap_err()
                .0,
            404
        );
        assert!(access::contract_for(&c, &actor)["views"]
            .get("prices")
            .is_none());
        assert!(!views::list(&c, &actor)
            .iter()
            .any(|v| v["name"] == "prices"));
    });
}

#[test]
fn view_hidden_definitions() {
    each(|db, mut c| {
        let measures = json!({"n":"count()","s":"sum(private_flag)","t":"sum(cost)"});
        c["views"] = json!({"summary":{"on":"Deal","measures":measures}});
        let mut app = basewright_core::App {
            db,
            contract: c,
            contract_path: String::new(),
            throttle: basewright_core::users::Throttle::default(),
            files: None,
        };
        let actor = who("a", &["partial"]);
        let clean = |answer: &Value| {
            assert!(!answer.to_string().contains("private_flag"), "{answer}");
        };
        let list = json!(views::list(&app.contract, &actor));
        clean(&list);
        assert_eq!(list[0]["measures"][1], json!({"name":"s","hidden":true}));
        let run = views::run(&app.db, &app.contract, &actor, "summary", &json!({})).unwrap();
        clean(&run);
        assert!(!run.to_string().contains("cost"));
        for path in ["/api/v1/views", "/api/v1/views/summary"] {
            let (status, answer) = basewright_core::handle(
                &app.db, &app.contract, &actor, "GET", path, "",
            ).unwrap();
            assert_eq!(status, 200);
            clean(&answer);
            if path.ends_with("/summary") {
                assert!(!answer.to_string().contains("cost"));
            }
        }
        let (_, meta) = basewright_core::route(&mut app, &actor, "GET", "/api/v1/meta", "").unwrap();
        clean(&meta);
        for (name, args) in [
            ("list_views", json!({})),
            ("run_view", json!({"name":"summary"})),
            ("describe_app", json!({})),
        ] {
            let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":args}});
            let answer = basewright_core::mcp::handle(&mut app, &actor, &request).unwrap();
            assert_ne!(answer["result"]["isError"], true, "{answer}");
            clean(&answer);
            if name == "run_view" {
                assert!(!answer.to_string().contains("cost"));
            }
        }
        let mut spec = json!({"entity":"Deal","group_by":[],"measures":measures});
        let err = views::summarize(&app.db, &app.contract, &actor, &spec).unwrap_err();
        assert_eq!(err, refusal("private_flag"));
        spec["measures"]["s"] = json!("sum(absent)");
        let missing = views::summarize(&app.db, &app.contract, &actor, &spec).unwrap_err();
        assert_eq!(
            json!(err).to_string().replace("private_flag", "FIELD"),
            json!(missing).to_string().replace("absent", "FIELD")
        );
        spec["measures"].as_object_mut().unwrap().remove("s");
        let summary = views::summarize(&app.db, &app.contract, &actor, &spec).unwrap();
        assert_eq!(summary["measures"][1], json!({"name":"t","hidden":true}));
        assert!(!summary.to_string().contains("cost"));
    });
}
