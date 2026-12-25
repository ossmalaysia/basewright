use crate::test_support::*;
use basewright_core::{access, set_time, views};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: {timezone: "+00:00"}
roles:
  full: {title: Full}
  limited: {title: Limited}
  blocked: {title: Blocked}
entities:
  Deal:
    fields:
      day: {type: date}
      area: {type: text}
      stage: {type: enum, values: [new, won]}
      secret: {type: number, read: [full]}
    access:
      - {roles: [full], allow: [read]}
      - {roles: [limited], allow: [read], fields: [area, day, stage], where: "area == user.name"}
views:
  deals:
    on: Deal
    layout: number
    filters: [area]
    date: day
    compare: previous_period
    measures: {n: "count()"}
  private_total:
    on: Deal
    where: "secret > 0"
    filters: [stage]
    measures: {amount: "sum(secret)"}
  board:
    layout: dashboard
    period: this_month
    filters: [area, stage]
    tiles:
      - {view: private_total, label: Restricted}
      - {view: deals}
"#;

fn each(test: fn(&mut basewright_core::App)) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_time(None);
            views::set_candidate_cap(views::CANDIDATE_CAP);
        }
    }
    let _reset = Reset;
    for (db, c) in [Some(open(CONTRACT)), pg(CONTRACT)].into_iter().flatten() {
        set_time(Some(1_795_982_400_000));
        for area in ["north", "south"] {
            insert_raw(
                &db,
                "Deal",
                area,
                Some("2026-01-01"),
                Some("2026-01-01"),
                &json!({"area":area,"stage":"won","day":"2026-01-01","secret":73}).to_string(),
            );
        }
        test(&mut basewright_core::App {
            db,
            contract: c,
            contract_path: String::new(),
            throttle: Default::default(),
            files: None,
        });
    }
}

#[test]
fn view_dashboard_access() {
    each(|app| {
        for (role, n) in [("full", 2), ("limited", 1), ("blocked", 0)] {
            let actor = who("north", &[role]);
            let meta = basewright_core::route(app, &actor, "GET", "/api/v1/meta", "")
                .unwrap()
                .1;
            let (db, c) = (&app.db, &app.contract);
            let run = |name, args: &Value| views::run(db, c, &actor, name, args);
            let served = access::contract_for(c, &actor);
            let list = json!(views::list(c, &actor));

            let item = list
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["name"] == "board");
            assert_eq!(item.is_some(), n > 0);
            for answer in [&served, &meta] {
                assert_eq!(answer["views"].get("board").is_some(), n > 0);
            }
            let counts = json!({"entity":"Deal","measures":{"n":"count()"}});
            let by_role = views::summarize(db, c, &actor, &counts);
            if n == 0 {
                assert_eq!(by_role.unwrap_err().0, 404);
            } else {
                let counts = by_role.unwrap();
                assert_eq!(counts["records"], n);
                let deals = run("deals", &json!({})).unwrap();
                assert_eq!(counts["rows"][0]["n"], deals["rows"][0]["n"]);
            }
            let summary = |field: &str| {
                let spec = json!({"entity":"Deal","measures":{"amount":format!("sum({field})")}});
                views::summarize(db, c, &actor, &spec)
            };
            if role == "full" {
                assert_eq!(summary("secret").unwrap()["rows"][0]["amount"], 146.0);
            } else {
                let error = summary("secret").unwrap_err();
                let missing = summary("missing").unwrap_err();
                assert_eq!((error.0, error.1), (missing.0, missing.1));
                assert_eq!(error.2.replace("secret", "missing"), missing.2);
                assert!(!error.2.contains("private_total"));
            }
            if n == 0 {
                for answer in [&served["views"], &meta["views"], &list] {
                    assert!(!answer.to_string().contains("private_total"), "{answer}");
                    assert!(!answer.to_string().contains("Restricted"), "{answer}");
                }
                assert_eq!(
                    run("board", &json!({})).unwrap_err(),
                    run("absent", &json!({})).unwrap_err()
                );
                continue;
            }
            let args = json!({"area":"north","period":"this_year"});
            let out = run("board", &args).unwrap();
            assert_eq!(out["tiles"].as_array().unwrap().len(), n);
            let last = &out["tiles"][n - 1];
            assert_eq!(last["width"], 1);
            assert_eq!(last["result"], run("deals", &args).unwrap());
            assert_eq!(last["result"]["as_of"], out["as_of"]);
            assert_eq!(out["date"]["from"], "2026-01-01");
            if role == "full" {
                assert_eq!(served["views"]["board"], c["views"]["board"]);
                assert_eq!(out["tiles"][0]["not_filtered_by"], json!(["area", "date"]));
                assert_eq!(out["tiles"][0]["width"], 4);
            } else {
                for answer in [&served["views"], &meta["views"], &list, &out] {
                    for word in ["private_total", "Restricted", "stage"] {
                        assert!(!answer.to_string().contains(word), "{answer}");
                    }
                }
                assert_eq!(
                    run("board", &json!({"stage":"won"})).unwrap_err().2,
                    "unknown argument `stage`"
                );
                assert_eq!(item.unwrap()["tiles"], json!([{"view":"deals"}]));
            }
        }
        let out = basewright_core::mcp::handle(app,&who("north",&["limited"]),&json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_view","arguments":{"name":"board","period":"today"}}
        })).unwrap();
        let data: Value =
            serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["date"]["period"], "today", "{out}");
        assert_eq!(data["tiles"].as_array().unwrap().len(), 1);
        let api = basewright_core::openapi::build(
            &access::contract_for(&app.contract, &who("north", &["limited"])),
            "http://localhost",
            1,
        );
        assert!(!api.to_string().contains("private_total"));
        assert!(api["paths"]["/api/v1/views/{name}"]["get"]["description"]
            .as_str()
            .unwrap()
            .contains("dashboard"));
        let report = basewright_core::changes::report(&app.db, &Value::Null, &app.contract);
        let admin = basewright_core::changes::report_for(report.clone(), true);
        let lines = admin["changes"].as_array().unwrap();
        for text in [
            "Role full sees the whole dashboard board",
            "Role limited sees 1 of 2 tiles on dashboard board",
            "Role blocked sees nothing of dashboard board (withheld)",
        ] {
            assert!(lines.iter().any(|line| line["text"] == text), "{admin}");
        }
        let reviewer = basewright_core::changes::report_for(report, false);
        assert!(!reviewer.to_string().contains("sees"));
        assert!(!reviewer.to_string().contains("2 tiles"));
    });
}

#[test]
fn view_dashboard_period_and_tile_error() {
    each(|app| {
        let (db, c) = (&app.db, &mut app.contract);
        c["views"]["deals"]["period"] = json!("last_year");
        c["views"]["board"]["tiles"][1]["period"] = json!("today");
        let run = |args: Value| views::run(db, c, &root(), "board", &args);
        for (args, reason) in [
            (
                json!({"from":"2026-01-01T00:00:00Z"}),
                "from must be a date (YYYY-MM-DD)",
            ),
            (
                json!({"to":"2026-01-01T23:59:59Z"}),
                "to must be a date (YYYY-MM-DD)",
            ),
            (
                json!({"from":"2026-01-02","to":"2026-01-01"}),
                "from must not be after to",
            ),
        ] {
            let error = run(args).unwrap_err();
            assert_eq!((error.0, error.2.as_str()), (400, reason));
        }
        let out = run(json!({"period":"this_year"})).unwrap();
        assert_eq!(
            out["tiles"][1]["result"],
            views::run(db, c, &root(), "deals", &json!({"period":"today"})).unwrap()
        );
        assert_eq!(out["tiles"][1]["not_filtered_by"], json!(["stage", "date"]));
        for args in [
            json!({"group":{}}),
            json!({"from":"2026-01-01","period":"today"}),
            json!({"period":"never"}),
        ] {
            assert_eq!(run(args).unwrap_err().0, 400);
        }
        views::set_candidate_cap(1);
        let out = run(json!({})).unwrap();
        assert_eq!(
            out["tiles"][0]["error"]["code"], "too_many_records",
            "{out}"
        );
        assert_eq!(out["tiles"][0]["error"].as_object().unwrap().len(), 2);
        assert!(out["tiles"][1]["result"].is_object());
    });
}

#[test]
fn view_dashboard_contract_errors() {
    let (_, c) = open(CONTRACT);
    assert!(views::check(&c).is_empty(), "{:?}", views::check(&c));
    for (patch, word) in [
        (json!({"on":"Deal"}), "unknown key"),
        (json!({"tiles":[]}), "1 to 20"),
        (
            json!({"tiles":[{"view":"deals","width":0}]}),
            "width must be an integer from 1 to 4",
        ),
        (json!({"tiles":[{}]}), "tiles[0].view is required"),
        (json!({"tiles":[false]}), "tiles[0] must be a map"),
        (
            json!({"tiles":[{"view":"deals","label":1}]}),
            "tiles[0].label must be text",
        ),
        (
            json!({"tiles":[{"view":"private_total","period":"today"}]}),
            "tiles[0].period needs a view that accepts a date period",
        ),
        (json!({"label":false}), "label must be text"),
        (json!({"description":false}), "description must be text"),
        (json!({"filters":"area"}), "filters must be a list of fields"),
        (
            json!({"filters":["area","area"]}),
            "filters must be distinct",
        ),
        (json!({"tiles":vec![json!({"view":"deals"});21]}), "1 to 20"),
        (
            json!({"tiles":[{"view":"events"}]}),
            "calendar or dashboard",
        ),
        (json!({"tiles":[{"view":"missing"}]}), "unknown view"),
        (json!({"tiles":[{"view":"board"}]}), "calendar or dashboard"),
        (json!({"tiles":[{"view":"deals","width":5}]}), "width"),
        (json!({"tiles":[{"view":"deals","size":1}]}), "unknown key"),
        (
            json!({"tiles":[{"view":"deals","period":"never"}]}),
            "period",
        ),
        (json!({"period":"never"}), "period"),
        (json!({"filters":["period"]}), "reserved"),
        (json!({"filters":["unknown"]}), "no tile"),
    ] {
        let mut invalid = c.clone();
        invalid["views"]["events"] =
            json!({"layout":"calendar","on":"Deal","calendar":{"date":"day"}});
        invalid["views"]["board"]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let errors = views::check(&invalid);
        assert!(
            errors.iter().any(|x| x.contains(word)),
            "{patch} {errors:?}"
        );
    }
}

#[test]
fn view_dashboard_case() {
    basewright_core::cases::set_scratch(crate::scratch_db);
    let (_, c) = open(CONTRACT);
    let case = json!({"name":"visible tiles","given":{},"when":{"view":{"name":"board","as":"limited","period":"today","filters":{"area":"north"}}},"expect":{"view":{"tiles":["deals"]}}});
    assert!(basewright_core::cases::check(&c, &case).is_empty());
    let mut bad_case = case.clone();
    bad_case["when"]["view"]["filters"] = json!({"missing":"x"});
    assert!(!basewright_core::cases::check(&c, &bad_case).is_empty());
    let result = basewright_core::cases::run(&c, &case);
    assert_eq!(result["passed"], true, "{result}");
}

#[test]
fn view_dashboard_dynamic_access_and_dates() {
    each(|app| {
        let (db, c) = (&app.db, &mut app.contract);
        c["roles"]["partial"] = json!({"title":"Partial"});
        c["entities"]["Deal"]["fields"]["secret"]["read"] = json!(["full", "partial"]);
        c["entities"]["Deal"]["access"]
            .as_array_mut()
            .unwrap()
            .extend([
                json!({"roles":["partial"],"allow":["read"],"fields":["area","stage","day"]}),
                json!({"roles":["partial"],"allow":["read"],"where":"area == user.name"}),
            ]);
        c["views"]["private_total"] = json!({"on":"Deal","layout":"number","filters":["stage"],"measures":{"amount":"sum(secret)"}});
        let actor = who("north", &["partial"]);
        assert_eq!(
            access::contract_for(c, &actor)["views"]["board"]["tiles"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let summary = views::summarize(
            db,
            c,
            &actor,
            &json!({"entity":"Deal","measures":{"amount":"sum(secret)"}}),
        )
        .unwrap();
        assert_eq!(summary["measures"], json!([{"name":"amount","hidden":true}]));
        assert!(!summary.to_string().contains("secret"));
        let list = views::list(c, &actor);
        let board = list.iter().find(|v| v["name"] == "board").unwrap();
        assert_eq!(board["tiles"].as_array().unwrap().len(), 2);
        let run = |args: Value| views::run(db, c, &actor, "board", &args);
        let result = run(json!({"from":"2026-01-01","to":"2026-01-31"})).unwrap();
        assert_eq!(result["tiles"].as_array().unwrap().len(), 1, "{result}");
        assert_eq!(result["tiles"][0]["not_filtered_by"], json!([]));
        assert!(!result.to_string().contains("Restricted"));
        assert_eq!(run(json!({"stage":"won"})).unwrap_err().0, 400);
        c["views"]["board"]["tiles"] = json!([{"view":"private_total"}]);
        let error = views::run(db, c, &actor, "board", &json!({})).unwrap_err();
        assert_eq!(
            error,
            views::run(db, c, &actor, "absent", &json!({})).unwrap_err()
        );
    });
}

#[test]
fn view_dashboard_shared_filter_types() {
    let (_, mut c) = open(CONTRACT);
    c["views"]["other"] = json!({"on":"Invoice","filters":["area"],"measures":{"n":"count()"}});
    c["views"]["board"]["tiles"][0]["view"] = json!("other");
    c["views"]["board"]["filters"] = json!(["area"]);
    for (a, b) in [
        (json!({"type":"text"}), json!({"type":"bool"})),
        (
            json!({"type":"enum","values":["a","b"]}),
            json!({"type":"enum","values":["a","c"]}),
        ),
        (
            json!({"type":"ref","entity":"Customer"}),
            json!({"type":"ref","entity":"Deal"}),
        ),
    ] {
        c["entities"]["Deal"]["fields"]["area"] = a;
        c["entities"]["Invoice"]["fields"]["area"] = b;
        assert!(views::check(&c).iter().any(|e| e.contains("same type")));
    }
}

#[test]
fn view_dashboard_strict_settings_and_conditions() {
    let (_, mut c) = open(CONTRACT);
    c["views"]["deals"]["measures"]["n"] = json!("count(area * 2)");
    c["views"]["deals"]["measures"]["other"] = json!("sum(secret, area * 2)");
    c["views"]["deals"]["charrt"] = json!({});
    c["views"]["deals"]["chart"] = json!({"shwo":"n"});
    c["views"]["board"]["tiles"][0]["widht"] = json!(1);
    c["views"]["events"] = json!({"layout":"calendar","on":"Deal","calendar":{"datte":"day"}});
    let findings = basewright_core::strict::check(&c);
    for path in [
        "measures.n",
        "measures.other",
        "charrt",
        "shwo",
        "widht",
        "datte",
    ] {
        assert!(
            findings.iter().any(|f| f.message.contains(path)),
            "{path} {findings:?}"
        );
    }
}

#[test]
fn view_dashboard_database_failure_aborts_the_snapshot() {
    each(|app| {
        let (db, c) = (&app.db, &mut app.contract);
        // A contract whose backing table has disappeared, on either backend.
        c["entities"]["Invoice"] = c["entities"]["Deal"].clone();
        c["views"]["missing_rows"] = json!({"on":"Invoice","measures":{"n":"count()"}});
        c["views"]["board"]["tiles"][0]["view"] = json!("missing_rows");
        let run = |name| views::run(db, c, &root(), name, &json!({}));
        let failure = run("missing_rows").unwrap_err();
        assert_eq!(failure.0, 500);
        assert_eq!(run("board").unwrap_err(), failure);
        assert!(!failure.2.contains("Invoice"));
        assert!(run("deals").is_ok());
    });
}

#[test]
fn view_dashboard_snapshot_and_filter_order() {
    each(|app| {
        let (db, c) = (&app.db, &mut app.contract);
        c["views"]["board"]["tiles"] =
            json!([{"view":"deals"},{"view":"deals","width":3,"label":"Again"}]);
        c["views"]["board"]
            .as_object_mut()
            .unwrap()
            .remove("period");
        c["views"]["board"]["filters"] = json!(["area"]);
        let run = |args: Value| views::run(db, c, &root(), "board", &args);
        assert!(run(json!({})).unwrap()["date"].is_null());
        let args = json!({"from":"2026-01-01","to":"2026-01-31","area":"north"});
        let out = db.read_snapshot(|| run(args.clone())).unwrap().unwrap();
        assert_eq!(out["tiles"][0]["result"], out["tiles"][1]["result"]);
        assert_eq!(
            out["tiles"][0]["result"],
            views::run(db, c, &root(), "deals", &args).unwrap()
        );
        assert_eq!(out["tiles"][1]["width"], 3);
        assert_eq!(out["tiles"][1]["label"], "Again");
        assert_eq!(out["tiles"][1]["result"]["records"], 1);
        assert_eq!(out["filters_applied"], json!({"area":"north"}));
    });
}

#[test]
fn view_dashboard_documented_case() {
    basewright_core::cases::set_scratch(crate::scratch_db);
    let sample = |doc: &'static str, marker: &str| {
        doc.split("```yaml\n")
            .filter_map(|chunk| chunk.split_once("```"))
            .map(|(yaml, _)| yaml)
            .find(|yaml| yaml.contains(marker))
            .unwrap()
    };
    let contract = sample(include_str!("../../../docs/spec.md"), "layout: dashboard");
    let (_, sales) = open(contract);
    let cases = sample(
        include_str!("../../../docs/contract-tests.md"),
        "tiles: [win_rate, sales_by_month]",
    );
    let examples = basewright_core::cases::parse(cases).unwrap();
    assert_eq!(examples.len(), 1);
    let example = &examples[0];
    let errors = basewright_core::cases::check(&sales, example);
    assert!(errors.is_empty(), "{errors:?}");
    let result = basewright_core::cases::run(&sales, example);
    assert_eq!(result["passed"], true, "{result}");
}
