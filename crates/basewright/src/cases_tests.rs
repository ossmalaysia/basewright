//! Contract tests (`basewright_core::cases`), the dry run of an automation and
//! the routes and tools for both, on a small made-up app.
use crate::test_support::{open, root, who};
use basewright_core::auth::{Actor, Scope};
use basewright_core::{cases, changes, handle, params, route, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { title: Case tests, timezone: "+08:00" }
roles:
  sales: { title: Sales }
  boss: { title: Boss }
  bot: { title: Bot }
entities:
  Deal:
    fields:
      name: { type: text, required: true }
      amount: { type: number }
      note: { type: text }
      stage: { type: enum, values: [Open, Won, Lost], default: Open }
    lifecycle:
      field: stage
      initial: Open
      states: [Open, Won, Lost]
      transitions:
        - { name: win, from: [Open], to: Won, guard: "amount > 0", message: "A won deal has an amount" }
        - { name: lose, from: [Open], to: Lost }
    access:
      - { roles: [sales, bot], allow: [read, create, update] }
      - { roles: [boss], allow: [all] }
  Task:
    fields:
      title: { type: text, required: true }
      deal: { type: ref, entity: Deal }
    access:
      - { roles: [sales, bot, boss], allow: [read, create, update] }
automations:
  task_on_win:
    run_as: bot
    when: { entity: Deal, moves: { to: Won } }
    do:
      - create: { entity: Task, data: { title: "'Kick off ' + name", deal: "id" } }
  tell_boss:
    run_as: bot
    when: { entity: Task, created: true }
    do:
      - notify: { to: boss, title: "New task {title}" }
  big_note:
    run_as: bot
    when: { entity: Deal, created: true }
    if: "amount > 1000"
    do:
      - update: { set: { note: "'big'" } }
  broken:
    run_as: bot
    when: { entity: Deal, changed: [note] }
    if: "note == 'explode'"
    do:
      - update: { set: { amount: "1 / 0" } }
"#;

fn setup() {
    cases::set_scratch(crate::scratch_db);
}

fn contract() -> Value {
    changes::parse_and_check(CONTRACT).unwrap()
}

fn run_yaml(yaml: &str) -> Value {
    setup();
    cases::run_all(&contract(), &cases::parse(yaml).unwrap())
}

fn failures(r: &Value) -> Vec<String> {
    r["failures"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect()
}

#[test]
fn each_kind_of_when_and_expect() {
    let out = run_yaml(r#"
- name: create, with an automation that changes it
  when:
    create: { entity: Deal, as: sales, data: { name: Alpha, amount: 5000 } }
  expect:
    Deal: { note: big, stage: Open }
    count: { Deal: 1 }

- name: a move sets off automations in a chain, and one notifies a role
  given:
    Deal: [{ id: d1, name: Alpha, amount: 5, stage: Open }]
  when:
    move: { entity: Deal, id: d1, name: win, as: sales }
  expect:
    d1: { stage: Won }
    count: { Task: { where: { deal: d1 }, is: 1 } }
    notified: [boss]

- name: update, then a list of actions on a record named in the case
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    - update: { entity: Deal, id: d1, as: { user: sam, roles: [sales] }, data: { note: hello } }
    - create: { entity: Deal, name: second, data: { name: Beta } }
    - update: { entity: Deal, id: second, data: { amount: 7 } }
  expect:
    d1: { note: hello }
    second: { name: Beta, amount: 7 }

- name: delete by someone allowed
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    delete: { entity: Deal, id: d1, as: boss }
  expect:
    count: { Deal: 0 }

- name: delete by someone who may not is refused
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    delete: { entity: Deal, id: d1, as: sales }
  expect:
    refused: not_allowed
    count: { Deal: 1 }

- name: a guard refuses a move
  given:
    Deal: [{ id: d1, name: Alpha, stage: Open }]
  when:
    move: { entity: Deal, id: d1, name: win }
  expect:
    refused: guard_failed

- name: run an automation on a record
  given:
    Deal: [{ id: d2, name: Gamma, amount: 9000 }]
  when:
    run: { automation: big_note, id: d2 }
  expect:
    d2: { note: big }

- name: a link checked through to the record it points at
  given:
    Deal: [{ id: d1, name: Alpha }]
  when:
    create: { entity: Task, data: { title: Call, deal: d1 } }
  expect:
    Task: { title: Call, deal: { name: Alpha } }

- name: an automation that fails, expected
  given:
    Deal: [{ id: d1, name: Alpha, amount: 1 }]
  when:
    update: { entity: Deal, id: d1, data: { note: explode } }
  expect:
    failed_runs: [broken]
    d1: { amount: 1 }
"#);
    for r in out["results"].as_array().unwrap() {
        assert_eq!(r["passed"], json!(true), "{}: {:?}", r["name"], failures(r));
    }
    assert_eq!((out["passed"].as_u64(), out["failed"].as_u64()), (Some(9), Some(0)));
}

#[test]
fn a_failing_case_says_what_was_expected_and_what_was_found() {
    let out = run_yaml(r#"
- name: everything wrong
  given:
    Deal: [{ id: d1, name: Alpha, amount: 5 }]
  when:
    update: { entity: Deal, id: d1, data: { note: explode } }
  expect:
    d1: { note: calm, amount: 5 }
    count: { Deal: 3, Task: { where: { deal: d1 }, is: 1 } }
    notified: [boss]
    refused: forbidden

- name: not a valid case
  given:
    Nope: []
  when:
    fly: { entity: Deal }
  expect:
    Deal: { nme: x }
"#);
    let r = &out["results"][0];
    assert_eq!(r["passed"], json!(false));
    let f = failures(r).join("\n");
    for want in [
        "it should have been refused with `forbidden`, but every action was accepted",
        "the automation broken failed on Deal d1: ",
        "boss should have been notified, but was not",
        "there should be 3 Deal records, but there are 1",
        "there should be 1 Task records with deal d1, but there are 0",
        "d1: `note` should be calm, but is explode",
    ] {
        assert!(f.contains(want), "wanted: {}\nin:\n{}", want, f);
    }
    let words = cases::words(r);
    assert!(words.starts_with("FAIL  everything wrong\n      - "), "{words}");
    let bad = failures(&out["results"][1]).join("\n");
    assert!(bad.contains("the case is not valid: given: `Nope` is not an entity") && bad.contains("when[0]: one of create, update, delete, move, run, view or merge"), "{bad}");
    assert_eq!(out["failed"], 2);
}

fn app() -> App {
    setup();
    let (db, contract) = open(CONTRACT);
    changes::ensure(&db).unwrap();
    basewright_core::users::ensure(&db).unwrap();
    changes::record_version(&db, CONTRACT, "test", None, "first").unwrap();
    // an approved change writes the contract file: a made-up place for it
    let dir = std::env::temp_dir().join(format!("basewright-cases-{}", basewright_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("contract.yaml").to_string_lossy().to_string();
    App { db, contract, contract_path: path, throttle: Default::default(), files: None }
}

fn counts(app: &App) -> Vec<i64> {
    ["Deal", "Task", "_audit", "_automation_runs", "_notifications", "_push_outbox", "_users"]
        .iter()
        .map(|t| app.db.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", t), params![], |r| r.get(0)).unwrap())
        .collect()
}

fn build() -> Actor {
    Actor { mailbox: None, send_from: None, external: None, via: basewright_core::auth::Via::Screen, client: None, owner: None, name: "builder".into(), scope: Scope::Build, roles: vec![], all_data: false, key: false }
}

#[test]
fn a_case_never_touches_the_apps_data() {
    let mut app = app();
    handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Deal", r#"{"name": "Real deal", "amount": 99}"#).unwrap();
    let before = counts(&app);
    let case = json!({"name": "sees nothing of the app", "when": {"create": {"entity": "Deal", "data": {"name": "Made up"}}}, "expect": {"count": {"Deal": 1}}});
    let out = route(&mut app, &build(), "POST", "/api/v1/tests/run", &json!({"case": case}).to_string()).unwrap().1;
    assert_eq!(out["passed"], 1, "{}", out);
    assert_eq!(counts(&app), before, "nothing written to the app's database");
    // the thread's time, clock and audit context are put back
    let clocked = json!({"name": "at a time", "clock": "2026-12-04T09:00:00+08:00", "when": {"create": {"entity": "Deal", "data": {"name": "Timed"}}}, "expect": {"Deal": {"created_at": "2026-12-04T01:00:00.000Z"}}});
    let before_time = basewright_core::fixed_time();
    let out = cases::run_all(&app.contract, &[clocked]);
    assert_eq!(out["passed"], 1, "{}", out);
    assert_eq!(basewright_core::fixed_time(), before_time);
}

#[test]
fn cases_are_kept_with_the_contract_and_its_changes() {
    let mut app = app();
    let ok = json!({"when": {"create": {"entity": "Deal", "data": {"name": "A", "amount": 5000}}}, "expect": {"Deal": {"note": "big"}}});
    // scopes: build reads and runs, owner saves and deletes
    assert_eq!(route(&mut app, &build(), "PUT", "/api/v1/tests/big%20deals", &json!({"case": ok}).to_string()).unwrap_err().0, 403);
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "GET", "/api/v1/tests", "").unwrap_err().0, 403);
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "POST", "/api/v1/tests/run", "").unwrap_err().0, 403);
    let saved = route(&mut app, &root(), "PUT", "/api/v1/tests/big%20deals", &json!({"case": ok}).to_string()).unwrap().1;
    assert_eq!(saved["name"], "big deals");
    let bad = route(&mut app, &root(), "PUT", "/api/v1/tests/bad", &json!({"case": {"when": {"create": {"entity": "Nope"}}, "expect": {}}}).to_string()).unwrap_err();
    assert_eq!(bad.1, "invalid_case");
    let list = route(&mut app, &build(), "GET", "/api/v1/tests", "").unwrap().1;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/tests/big%20deals", "").unwrap().1["expect"], ok["expect"]);
    assert_eq!(route(&mut app, &build(), "POST", "/api/v1/tests/big%20deals/run", "").unwrap().1["passed"], 1);
    assert_eq!(route(&mut app, &build(), "POST", "/api/v1/tests/run", "{}").unwrap().1["passed"], 1);
    let v1 = changes::current_version(&app.db);
    // `basewright pull` reads them with the contract
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/contract", "").unwrap().1["cases"][0]["name"], "big deals");
    // a proposed change that breaks a test: the report says so, and it can still be approved
    let breaking = CONTRACT.replace("set: { note: \"'big'\" }", "set: { note: \"'large'\" }");
    let chg = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"contract": breaking, "summary": "say large"}).to_string()).unwrap().1;
    let rep = &chg["report"];
    assert_eq!(rep["tests"]["failed"], 1, "{}", rep);
    assert!(rep["impact"][0].as_str().unwrap().contains("1 of 1 contract tests fail on the proposed contract: big deals"), "{}", rep["impact"]);
    // the same change bringing its own tests: they are run, and kept when it is approved
    let fixed = json!([{"name": "large deals", "when": {"create": {"entity": "Deal", "data": {"name": "A", "amount": 5000}}}, "expect": {"Deal": {"note": "large"}}}]);
    let chg2 = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"contract": breaking, "summary": "say large", "cases": fixed}).to_string()).unwrap().1;
    assert_eq!(chg2["report"]["tests"]["passed"], 1);
    let id = chg2["id"].as_str().unwrap().to_string();
    route(&mut app, &root(), "POST", &format!("/api/v1/changes/{}/approve", id), "").unwrap();
    let now = changes::current_cases(&app.db);
    assert_eq!(now.len(), 1);
    assert_eq!(now[0]["name"], "large deals");
    // a later version made from disk keeps them; a rollback brings back the old ones
    changes::sync_from_disk(&app.db, &format!("{}\n# edited", breaking)).unwrap();
    assert_eq!(changes::current_cases(&app.db)[0]["name"], "large deals");
    route(&mut app, &root(), "POST", &format!("/api/v1/versions/{}/rollback", v1), "").unwrap();
    assert_eq!(changes::current_cases(&app.db)[0]["name"], "big deals", "the tests of the version rolled back to");
    // only tests: a change can carry new tests alone
    let live = changes::current_yaml(&app.db).unwrap();
    let only = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"contract": live, "summary": "a test", "cases": fixed.as_array().unwrap().iter().cloned().chain([ok.clone()]).map(|mut c| { if c.get("name").is_none() { c["name"] = json!("again"); } c }).collect::<Vec<_>>()}).to_string());
    assert!(only.is_ok(), "{:?}", only);
    // deleting
    route(&mut app, &root(), "PUT", "/api/v1/tests/temp", &json!({"case": ok}).to_string()).unwrap();
    assert_eq!(route(&mut app, &build(), "DELETE", "/api/v1/tests/temp", "").unwrap_err().0, 403);
    route(&mut app, &root(), "DELETE", "/api/v1/tests/temp", "").unwrap();
    assert_eq!(route(&mut app, &root(), "DELETE", "/api/v1/tests/temp", "").unwrap_err().0, 404);
}

#[test]
fn the_dry_run_shows_each_step_and_keeps_nothing() {
    let mut app = app();
    let d = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Deal", r#"{"name": "Alpha", "amount": 5}"#).unwrap().1;
    let id = d["id"].as_str().unwrap().to_string();
    let _ = basewright_core::automations::take_queued();
    let before = counts(&app);
    let stored = |app: &App| app.db.query_row("SELECT data FROM Deal WHERE id = ?1", params![id], |r| r.get::<_, String>(0)).unwrap();
    let data_before = stored(&app);
    // scope: admins only (it quotes stored values)
    assert_eq!(route(&mut app, &build(), "POST", "/api/v1/automations/task_on_win/try", &json!({"record": id}).to_string()).unwrap_err().0, 403);
    let t = route(&mut app, &root(), "POST", "/api/v1/automations/task_on_win/try", &json!({"record": id}).to_string()).unwrap().1;
    assert_eq!(t["status"], "done", "{}", t);
    let w = t["steps"].as_array().unwrap().iter().find(|s| s["kind"] == "write").unwrap();
    assert_eq!((w["action"].as_str(), w["entity"].as_str(), w["fields"]["title"].as_str()), (Some("create"), Some("Task"), Some("Kick off Alpha")));
    assert_eq!(t["would_then_run"][0]["automation"], "tell_boss", "listed, not run");
    // an `if` not true: why it stops
    let skip = route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", &json!({"record": id}).to_string()).unwrap().1;
    assert_eq!(skip["status"], "skipped");
    assert_eq!(skip["steps"][0], json!({"kind": "if", "expression": "amount > 1000", "value": false}));
    assert_eq!(counts(&app), before, "no record, audit row, run, notification or push");
    assert_eq!(stored(&app), data_before);
    assert!(!basewright_core::automations::take_queued(), "nothing left queued");
    // a proposed contract's automation, on the live record: tried, and the live contract left as it was
    let proposed = CONTRACT.replace("if: \"amount > 1000\"", "if: \"amount > 1\"").replace("set: { note: \"'big'\" }", "set: { note: \"'tried'\" }");
    let p = route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", &json!({"record": id, "contract": proposed}).to_string()).unwrap().1;
    assert_eq!((p["status"].as_str(), p["proposed"].as_bool()), (Some("done"), Some(true)));
    assert!(p["steps"].as_array().unwrap().iter().any(|s| s["kind"] == "write" && s["fields"]["note"] == "tried"), "{}", p);
    assert!(app.contract.to_string().contains("amount > 1000"));
    assert_eq!(counts(&app), before);
    assert_eq!(route(&mut app, &root(), "POST", "/api/v1/automations/nope/try", &json!({"record": id}).to_string()).unwrap_err().0, 404);
    assert_eq!(route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", r#"{"record": "nope"}"#).unwrap_err().0, 404);
    // in words
    let words = cases::trace_words(&t);
    assert!(words.contains("would create Task") && words.contains("would then run tell_boss"), "{words}");
}

#[test]
fn a_draft_keeps_the_source_of_a_computed_lookup_key() {
    setup();
    let (db, contract) = open(r#"
app: { title: Computed lookup }
roles:
  bot: { title: Bot }
entities:
  Contact:
    label: name
    fields:
      name: { type: text, required: true }
      email: { type: text }
    computed:
      email_key: { type: text, expr: "lower(trim(email))", index: true }
    access:
      - { roles: [bot], allow: [read] }
  Mail:
    fields:
      sender: { type: text }
      contact: { type: ref, entity: Contact }
    access:
      - { roles: [bot], allow: [read, update] }
automations:
  file_mail:
    run_as: bot
    when: { entity: Mail, created: true }
    do:
      - update: { set: { contact: "find(Contact, email_key, sender)" } }
"#);
    let mut app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    let post = |ent: &str, data: &str| {
        let (_, record) = handle(&app.db, &app.contract, &root(), "POST", &format!("/api/v1/records/{ent}"), data).unwrap();
        record["id"].as_str().unwrap().to_string()
    };
    let contact = post("Contact", r#"{"name": "Ana", "email": "Ana@Sales.example"}"#);
    let mail = post("Mail", r#"{"sender": "ana@sales.example"}"#);
    let draft = route(&mut app, &root(), "POST", "/api/v1/automations/file_mail/try/case", &json!({"record": mail}).to_string()).unwrap().1;

    crate::test_support::run_all(&app);
    let filed = handle(&app.db, &app.contract, &root(), "GET", &format!("/api/v1/records/Mail/{mail}"), "").unwrap().1;
    assert_eq!(filed["contact"], contact);

    let case = &draft["case"];
    let given_contact = &case["given"]["Contact"][0];
    assert!(given_contact["email"].is_string(), "{}", case);
    let local = case["when"]["run"]["id"].as_str().unwrap();
    assert_eq!(case["expect"][local]["contact"], given_contact["id"], "{}", case);
}

#[test]
fn the_mcp_tools_follow_the_same_scopes() {
    let mut app = app();
    let names = |scope: Scope| -> Vec<String> {
        let a = Actor { mailbox: None, send_from: None, external: None, via: basewright_core::auth::Via::Screen, client: None, owner: None, name: "x".into(), scope, roles: vec![], all_data: scope == Scope::Owner, key: false };
        let r = basewright_core::mcp::handle(&mut app_for_list(), &a, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap();
        r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    };
    let build_tools = names(Scope::Build);
    let owner_tools = names(Scope::Owner);
    let use_tools = names(Scope::Use);
    for t in ["list_tests", "get_test", "run_tests"] {
        assert!(build_tools.contains(&t.to_string()) && !use_tools.contains(&t.to_string()), "{t}");
    }
    for t in ["save_test", "delete_test", "try_automation", "draft_test_from_trial"] {
        assert!(owner_tools.contains(&t.to_string()) && !build_tools.contains(&t.to_string()), "{t}");
    }
    let call = |app: &mut App, actor: &Actor, name: &str, args: Value| basewright_core::mcp::handle(app, actor, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
    let case = json!({"when": {"create": {"entity": "Deal", "data": {"name": "A", "amount": 5000}}}, "expect": {"Deal": {"note": "big"}}});
    let r = call(&mut app, &root(), "save_test", json!({"name": "via mcp", "case": case}));
    assert!(r["result"]["isError"] != json!(true), "{}", r);
    let r = call(&mut app, &build(), "run_tests", json!({}));
    let text: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["passed"], 1, "{}", r);
    // assistants also send an object as its text: refused in words, and nothing is saved
    for odd in [json!(case.to_string()), json!("{}"), json!(-1), json!(false), json!([case.clone()]), Value::Null] {
        let r = call(&mut app, &root(), "save_test", json!({"name": "odd", "case": odd}));
        assert!(r["result"]["isError"] == json!(true) && r.to_string().contains("a case is a map with name, given, when and expect"), "{odd}: {r}");
    }
    let r = call(&mut app, &build(), "save_test", json!({"name": "no", "case": case}));
    assert!(r["error"]["message"].as_str().unwrap_or("").contains("unknown tool `save_test`"), "a build key does not have it: {}", r);
}

#[test]
fn mcp_tool_input_schemas_are_compatible() {
    let response = basewright_core::mcp::handle(&mut app_for_list(), &root(), &json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list"
    })).unwrap();
    let tools = response["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "list_documents"));
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "{name}: inputSchema must have type object");
        for keyword in ["oneOf", "anyOf", "allOf", "enum", "not"] {
            assert!(schema.get(keyword).is_none(), "{name}: top-level {keyword} in inputSchema");
        }
    }
}

#[test]
fn mcp_list_documents_requires_exactly_one_selector() {
    let mut app = app_for_list();
    for (arguments, message) in [
        (json!({"entity": "Deal"}), "provide either `id` or `template`"),
        (json!({"entity": "Deal", "id": "record", "template": "layout"}), "provide only one of `id` or `template`"),
    ] {
        let response = basewright_core::mcp::handle(&mut app, &root(), &json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "list_documents", "arguments": arguments},
        })).unwrap();
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(response["result"]["content"][0]["text"], message);
    }
}

fn app_for_list() -> App {
    let (db, contract) = open(CONTRACT);
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

#[test]
fn basewright_test_reads_the_tests_folder_and_opens_no_database() {
    setup();
    let dir = std::env::temp_dir().join(format!("basewright-test-cmd-{}", basewright_core::new_id()));
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let contract = dir.join("contract.yaml");
    std::fs::write(&contract, CONTRACT).unwrap();
    std::fs::write(dir.join("tests/deals.yaml"), "- name: a big deal is noted\n  when:\n    create: { entity: Deal, data: { name: A, amount: 5000 } }\n  expect:\n    Deal: { note: big }\n").unwrap();
    let args = |extra: &[&str]| -> Vec<String> { ["--contract", contract.to_str().unwrap()].iter().chain(extra.iter()).map(|s| s.to_string()).collect() };
    assert_eq!(crate::test_cmd(&args(&[])), 0);
    // a failing case: exit 1
    let bad = dir.join("bad.yaml");
    std::fs::write(&bad, "- name: wrong\n  when:\n    create: { entity: Deal, data: { name: A } }\n  expect:\n    Deal: { note: big }\n").unwrap();
    assert_eq!(crate::test_cmd(&args(&[bad.to_str().unwrap(), "--json"])), 1);
    // nothing but the files it was given: no database beside them
    let made: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    assert!(made.iter().all(|f| ["contract.yaml", "tests", "bad.yaml"].contains(&f.as_str())), "{made:?}");
    // the cases `propose` sends: those in tests/
    assert_eq!(crate::local_cases(contract.to_str().unwrap(), &[]).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_declared_role_wins_over_the_word_connector_and_names_repeat_nowhere() {
    setup();
    let with_role = CONTRACT.replace("  bot: { title: Bot }\n", "  bot: { title: Bot }\n  connector: { title: A role that happens to be called connector }\n").replace("      - { roles: [sales, bot], allow: [read, create, update] }\n      - { roles: [boss], allow: [all] }", "      - { roles: [sales, bot, connector], allow: [read, create, update] }\n      - { roles: [boss], allow: [all] }");
    let c = changes::parse_and_check(&with_role).unwrap();
    let case = cases::parse("- name: as the role\n  when:\n    create: { entity: Deal, as: connector, data: { name: A } }\n  expect:\n    Deal: { name: A }\n").unwrap();
    assert_eq!(cases::run_all(&c, &case)["passed"], 1);
    // without such a role, `connector` on an entity no connector fills is refused as a bad case
    let r = cases::run_all(&contract(), &case);
    assert!(r["results"][0]["failures"][0].as_str().unwrap().contains("not filled by a connector"), "{}", r);
    assert_eq!(cases::duplicates(&cases::parse("- name: a\n- name: b\n- name: a\n").unwrap()), ["a"]);
}

#[test]
fn pull_writes_only_the_server_cases_no_local_file_has_and_a_change_names_the_tests_it_drops() {
    let dir = std::env::temp_dir().join(format!("basewright-pull-{}", basewright_core::new_id()));
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let contract = dir.join("contract.yaml");
    std::fs::write(dir.join("tests/mine.yaml"), "- name: local one\n  when: { create: { entity: Deal, data: { name: A } } }\n  expect: { count: { Deal: 1 } }\n").unwrap();
    let server = cases::parse("- name: local one\n- name: made on the server\n").unwrap();
    let pulled = crate::pulled_cases(contract.to_str().unwrap(), &server);
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0]["name"], "made on the server");
    std::fs::write(dir.join("tests/server.yaml"), cases::to_yaml(&pulled)).unwrap();
    assert_eq!(crate::local_cases(contract.to_str().unwrap(), &[]).unwrap().len(), 2, "no name twice after a pull");
    std::fs::write(dir.join("tests/again.yaml"), "- name: local one\n").unwrap();
    assert!(crate::local_cases(contract.to_str().unwrap(), &[]).unwrap_err().contains("two contract tests have the same name: local one"));
    let _ = std::fs::remove_dir_all(&dir);
    // a change that brings tests replaces the kept ones: the report names those it would drop
    let mut app = app();
    let ok = json!({"when": {"create": {"entity": "Deal", "data": {"name": "A"}}}, "expect": {"count": {"Deal": 1}}});
    route(&mut app, &root(), "PUT", "/api/v1/tests/kept%20one", &json!({"case": ok}).to_string()).unwrap();
    let mut other = ok.clone();
    other["name"] = json!("new one");
    let rep = route(&mut app, &build(), "POST", "/api/v1/changes/validate", &json!({"contract": CONTRACT.replace("Case tests", "Case tests 2"), "cases": [other]}).to_string()).unwrap().1;
    assert_eq!(rep["tests_removed"], json!(["kept one"]), "{}", rep);
    assert!(rep["impact"].to_string().contains("1 kept contract tests are not in this change and would be removed: kept one"));
    let dup = route(&mut app, &build(), "POST", "/api/v1/changes/validate", &json!({"contract": CONTRACT, "cases": [other.clone(), other]}).to_string()).unwrap_err();
    assert_eq!(dup.1, "invalid_cases");
}

#[test]
fn a_dry_run_that_would_notify_sends_nothing_and_a_proposed_schema_leaves_none_behind() {
    let mut app = app();
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('bo', 'use', '', '', 1, '')", params![]).unwrap();
    basewright_core::users::set_roles(&app.db, "bo", &["boss".to_string()]).unwrap();
    let t = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Task", r#"{"title": "Call"}"#).unwrap().1;
    crate::test_support::run_all(&app);
    let id = t["id"].as_str().unwrap().to_string();
    let told: i64 = app.db.query_row("SELECT COUNT(*) FROM _notifications", params![], |r| r.get(0)).unwrap();
    assert_eq!(told, 1, "the real one, when the task was made");
    let before = counts(&app);
    let tr = route(&mut app, &root(), "POST", "/api/v1/automations/tell_boss/try", &json!({"record": id}).to_string()).unwrap().1;
    assert_eq!(tr["status"], "done", "{}", tr);
    assert!(tr["steps"].as_array().unwrap().iter().any(|s| s["kind"] == "notify"), "the trace says it would notify: {}", tr);
    assert_eq!(counts(&app), before, "no notification row, no push queued");
    // a proposed contract with a new entity and an indexed computed field
    let schema = |app: &App| -> Vec<String> {
        let mut st = app.db.prepare("SELECT type || ' ' || name FROM sqlite_master ORDER BY name").unwrap();
        st.query_map(params![], |r| r.get::<_, String>(0)).unwrap().flatten().collect()
    };
    let table = |app: &App, t: &str| -> String {
        let mut st = app.db.prepare(&format!("SELECT * FROM {}", t)).unwrap();
        format!("{:?}", st.query_map(params![], |r| r.get::<_, Option<String>>(0)).unwrap().flatten().collect::<Vec<_>>())
    };
    let proposed = CONTRACT.replace("  Task:\n", "  Lead:\n    fields:\n      email: { type: email, index: true }\n    computed:\n      at: { type: text, expr: \"domain(email)\", index: true }\n  Task:\n").replace("      stage: { type: enum, values: [Open, Won, Lost], default: Open }\n", "      stage: { type: enum, values: [Open, Won, Lost], default: Open }\n    computed:\n      shout: { type: text, expr: \"upper(name)\", index: true }\n");
    let d = handle(&app.db, &app.contract, &root(), "POST", "/api/v1/records/Deal", r#"{"name": "Zed", "amount": 5000}"#).unwrap().1;
    crate::test_support::run_all(&app);
    let (s0, k0, a0) = (schema(&app), table(&app, "_stored_computed"), table(&app, "_automation_settings"));
    let tr = route(&mut app, &root(), "POST", "/api/v1/automations/big_note/try", &json!({"record": d["id"], "contract": proposed}).to_string()).unwrap().1;
    assert_eq!(tr["status"], "done", "{}", tr);
    assert_eq!(schema(&app), s0, "no table or index left behind");
    assert_eq!(table(&app, "_stored_computed"), k0);
    assert_eq!(table(&app, "_automation_settings"), a0);
}

#[test]
fn a_change_can_be_sent_as_edits_to_the_version_read_and_an_older_one_is_refused() {
    let mut app = app();
    let v = changes::current_version(&app.db);
    // the outline names each section and entity with its lines; a part is its text as written
    let o = route(&mut app, &build(), "GET", "/api/v1/contract?outline=1", "").unwrap().1;
    assert_eq!(o["version"], v);
    let parts: Vec<&str> = o["outline"].as_array().unwrap().iter().map(|p| p["part"].as_str().unwrap()).collect();
    for p in ["app", "roles", "entities", "Deal", "Task", "automations"] {
        assert!(parts.contains(&p), "{p} in {parts:?}");
    }
    let deal = route(&mut app, &build(), "GET", "/api/v1/contract?part=Deal", "").unwrap().1;
    let text = deal["text"].as_str().unwrap();
    assert!(text.starts_with("  Deal:\n") && text.contains("transitions:") && !text.contains("Task:"), "{text}");
    assert!(CONTRACT.contains(text), "a part is copied exactly");
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/contract?part=Nope", "").unwrap_err().0, 404);
    let whole = route(&mut app, &build(), "GET", "/api/v1/contract?cases=0", "").unwrap().1;
    assert!(whole.get("cases").is_none() && whole["contract"] == CONTRACT);
    // reading and proposing stay build-scope
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "GET", "/api/v1/contract?outline=1", "").unwrap_err().0, 403);
    let edit = json!([{"old": "      note: { type: text }\n", "new": "      note: { type: text }\n      source: { type: text }\n"}]);
    assert_eq!(route(&mut app, &who("sam", &["sales"]), "POST", "/api/v1/changes", &json!({"edits": edit, "base_version": v, "summary": "x"}).to_string()).unwrap_err().0, 403);
    // refusals: no base, a base that is not live, text not found or found twice, both forms at once
    let refused = |app: &mut App, body: Value| route(app, &build(), "POST", "/api/v1/changes", &body.to_string()).unwrap_err();
    assert_eq!(refused(&mut app, json!({"edits": edit, "summary": "x"})).1, "base_version_required");
    let stale = refused(&mut app, json!({"edits": edit, "base_version": v - 1, "summary": "x"}));
    assert_eq!((stale.0, stale.1), (409, "stale_base"));
    assert_eq!(refused(&mut app, json!({"contract": CONTRACT.replace("Case tests", "Other"), "base_version": v + 1, "summary": "x"})).1, "stale_base", "the whole contract too");
    assert_eq!(refused(&mut app, json!({"edits": [{"old": "no such text", "new": ""}], "base_version": v, "summary": "x"})).1, "edit_not_found");
    assert_eq!(refused(&mut app, json!({"edits": [{"old": "type: text", "new": "type: text"}], "base_version": v, "summary": "x"})).1, "edit_not_unique");
    assert_eq!(refused(&mut app, json!({"edits": edit, "contract": CONTRACT, "base_version": v, "summary": "x"})).1, "invalid_edits");
    assert_eq!(refused(&mut app, json!({"edits": [], "base_version": v, "summary": "x"})).1, "invalid_edits");
    // a dry run stores nothing; the proposal holds the live contract with the edit applied
    let rep = route(&mut app, &build(), "POST", "/api/v1/changes/validate", &json!({"edits": edit, "base_version": v}).to_string()).unwrap().1;
    assert_ne!(rep["class"], "none", "{rep}");
    assert_eq!(route(&mut app, &build(), "GET", "/api/v1/changes", "").unwrap().1["items"].as_array().unwrap().len(), 0);
    let chg = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"edits": edit, "base_version": v, "summary": "a source"}).to_string()).unwrap().1;
    let full = route(&mut app, &build(), "GET", &format!("/api/v1/changes/{}", chg["id"].as_str().unwrap()), "").unwrap().1;
    assert_eq!(full["contract"].as_str().unwrap(), CONTRACT.replacen("      note: { type: text }\n", "      note: { type: text }\n      source: { type: text }\n", 1));
    assert_eq!(full["base_version"], v);
    // over MCP: get_contract with no arguments is the outline; propose_change takes edits
    let call = |app: &mut App, name: &str, args: Value| {
        let r = basewright_core::mcp::handle(app, &build(), &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})).unwrap();
        (r["result"]["isError"] == json!(true), serde_json::from_str::<Value>(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap())
    };
    let (err, out) = call(&mut app, "get_contract", json!({}));
    assert!(!err && out["outline"].is_array() && out.get("contract").is_none(), "{out}");
    let (_, out) = call(&mut app, "get_contract", json!({"part": "Task"}));
    assert!(out["text"].as_str().unwrap().starts_with("  Task:"), "{out}");
    let (_, out) = call(&mut app, "get_contract", json!({"full": true}));
    assert!(out["contract"].is_string() && out.get("cases").is_none(), "{out}");
    let (err, out) = call(&mut app, "propose_change", json!({"summary": "a channel", "base_version": v, "edits": [{"old": "      amount: { type: number }\n", "new": "      amount: { type: number }\n      channel: { type: text }\n"}]}));
    assert!(!err && out["status"] == "proposed", "{out}");
    let (err, out) = call(&mut app, "validate_change", json!({"base_version": v - 1, "edits": edit}));
    assert!(err && out["code"] == "stale_base", "{out}");
}

fn deal_case(name: &str) -> Value {
    json!({
        "name": name,
        "when": {"create": {"entity": "Deal", "data": {"name": "Example", "amount": 5000}}},
        "expect": {"Deal": {"note": "big"}}
    })
}

fn report_without_run_traces(mut report: Value) -> Value {
    // Each invocation generates its own scratch record IDs and automation runs.
    for result in report["tests"]["results"].as_array_mut().unwrap() {
        result.as_object_mut().unwrap().remove("runs");
    }
    report
}

#[test]
fn case_edits_change_only_named_tests_and_both_routes_reject_invalid_edits() {
    let mut app = app();
    let v = changes::current_version(&app.db);
    let kept = [deal_case("replace"), deal_case("remove me"), deal_case("keep")];
    changes::set_cases(&app.db, &kept).unwrap();
    let mut replacement = kept[0].clone();
    replacement["notes"] = json!("Updated sample");
    let added = deal_case("new test");
    let expected = json!([replacement, kept[2], added]);
    let edits = json!({"upsert": [replacement, added], "remove": ["remove me"]});
    let body = json!({"base_version": v, "summary": "Update kept tests", "case_edits": edits});
    let validate = "/api/v1/changes/validate";
    let propose = "/api/v1/changes";
    let report = route(&mut app, &build(), "POST", validate, &body.to_string()).unwrap().1;
    assert_eq!(report["tests_added"], json!(["new test"]));
    assert_eq!(report["tests_replaced"], json!(["replace"]));
    assert_eq!(report["tests_removed"], json!(["remove me"]));
    assert_eq!(report["cases_changed"], true);
    assert_eq!(report["tests"]["passed"], 3);
    assert_eq!(report["changes"].as_array().unwrap().len(), 3);
    let full = json!({"base_version": v, "cases": expected});
    let full_report = route(&mut app, &build(), "POST", validate, &full.to_string()).unwrap().1;
    assert_eq!(report_without_run_traces(full_report), report_without_run_traces(report.clone()));
    let change = route(&mut app, &build(), "POST", propose, &body.to_string()).unwrap().1;
    assert_eq!(report_without_run_traces(change["report"].clone()), report_without_run_traces(report));
    assert_eq!(change["cases"], expected);
    assert_eq!(changes::current_cases(&app.db), kept);
    let mut both = body.clone();
    both["edits"] = json!([{"old": "title: Case tests", "new": "title: Revised tests"}]);
    let combined = route(&mut app, &build(), "POST", propose, &both.to_string()).unwrap().1;
    assert_eq!(combined["contract"], CONTRACT.replace("title: Case tests", "title: Revised tests"));
    assert_eq!(combined["cases"], expected);

    let incomplete = json!({"name": "incomplete", "expect": {}});
    let edited = json!({"base_version": v, "case_edits": {"upsert": [incomplete]}});
    let mut full_list = kept.to_vec();
    full_list.push(incomplete);
    let full = json!({"base_version": v, "cases": full_list});
    let invalid_report = route(&mut app, &build(), "POST", validate, &edited.to_string()).unwrap().1;
    let full_report = route(&mut app, &build(), "POST", validate, &full.to_string()).unwrap().1;
    assert_eq!(report_without_run_traces(full_report), report_without_run_traces(invalid_report.clone()));
    assert_eq!(invalid_report["tests"]["failed"], 1);
    assert!(invalid_report["tests"]["results"][3]["failures"][0].as_str().unwrap().contains("when: an action"));

    for path in [propose, validate] {
        for (invalid, message) in [
            (json!({"base_version": v, "case_edits": {"remove": ["missing name"]}}), "missing name"),
            (json!({"base_version": v, "cases": [], "case_edits": {}}), "both"),
            (json!({"base_version": v, "case_edits": {"upsert": [added, added]}}), "new test"),
            (json!({"base_version": v, "case_edits": {"upsert": [{"name": ""}]}}), "needs a case with a name"),
            (json!({"base_version": v, "case_edits": []}), "must be an object"),
        ] {
            let err = route(&mut app, &build(), "POST", path, &invalid.to_string()).unwrap_err();
            assert_eq!((err.0, err.1), (422, "invalid_cases"), "{err:?}");
            assert!(err.2.contains(message), "{err:?}");
        }
        let stale = json!({"base_version": v - 1, "case_edits": edits});
        let err = route(&mut app, &build(), "POST", path, &stale.to_string()).unwrap_err();
        assert_eq!((err.0, err.1), (409, "stale_base"));
        let err = route(&mut app, &build(), "POST", path, &json!({"case_edits": edits}).to_string()).unwrap_err();
        assert_eq!((err.0, err.1), (422, "base_version_required"));
    }
    let empty = route(&mut app, &build(), "POST", propose, &json!({"base_version": v}).to_string()).unwrap_err();
    assert_eq!((empty.0, empty.1), (422, "no_change"));
    for no_op in [json!({}), json!({"upsert": [kept[0]]})] {
        let body = json!({"base_version": v, "case_edits": no_op});
        let err = route(&mut app, &build(), "POST", propose, &body.to_string()).unwrap_err();
        assert_eq!((err.0, err.1), (422, "no_change"), "{err:?}");
        assert!(err.2.contains("kept tests"), "{err:?}");
    }

    let api = basewright_core::openapi::build(&app.contract, "http://localhost", v);
    for path in [propose, validate] {
        let props = &api["paths"][path]["post"]["requestBody"]["content"]["application/json"]["schema"]["properties"];
        assert_eq!(props["case_edits"]["properties"]["upsert"]["items"]["type"], "object");
        assert_eq!(props["case_edits"]["properties"]["remove"]["items"]["type"], "string");
        assert!(props.get("cases").is_some());
    }
}

#[test]
fn mcp_can_propose_a_tests_only_fix_after_approval_and_validation_stores_nothing() {
    use basewright_core::{auth, mcp};

    let mut app = app();
    let kept = deal_case("large deals");
    changes::set_cases(&app.db, &[kept.clone()]).unwrap();
    let yaml = CONTRACT.replace("set: { note: \"'big'\" }", "set: { note: \"'large'\" }");
    let rule = route(&mut app, &build(), "POST", "/api/v1/changes", &json!({"contract": yaml}).to_string()).unwrap().1;
    let approval = |change: &Value| format!("/api/v1/changes/{}/approve", change["id"].as_str().unwrap());
    route(&mut app, &root(), "POST", &approval(&rule), "").unwrap();
    let v = changes::current_version(&app.db);

    auth::ensure(&app.db).unwrap();
    let key = |scope, name| {
        let secret = auth::create(&app.db, name, scope, &[]).unwrap();
        auth::authenticate(&app.db, Some(&secret)).unwrap()
    };
    let builder = key(Scope::Build, "builder");
    let staff = key(Scope::Use, "staff");
    let call = |app: &mut App, actor: &Actor, name: &str, args: &Value| mcp::handle(app, actor, &json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}
    })).unwrap();
    let result = |rpc: Value| {
        assert_eq!(rpc["result"]["isError"], false, "{rpc}");
        serde_json::from_str::<Value>(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(result(call(&mut app, &builder, "run_tests", &json!({})))["failed"], 1);
    let mut fixed = kept.clone();
    fixed["expect"]["Deal"]["note"] = json!("large");
    let args = json!({"base_version": v, "summary": "Update the expectation", "case_edits": {"upsert": [fixed]}});
    let before = counts(&app);
    let changes_before = changes::list(&app.db, 25, 0, true).unwrap();
    let denied = call(&mut app, &staff, "propose_change", &args);
    assert_eq!(denied["error"]["code"], -32602, "{denied}");
    assert!(denied["error"]["message"].as_str().unwrap().contains("unknown tool"));
    let denied = route(&mut app, &staff, "POST", "/api/v1/changes", &args.to_string()).unwrap_err();
    assert_eq!((denied.0, denied.1), (403, "forbidden"));
    let report = result(call(&mut app, &builder, "validate_change", &args));
    assert_eq!(report["tests"]["passed"], 1, "{report}");
    assert_eq!(report["tests_replaced"], json!(["large deals"]));
    let full = json!({"base_version": v, "summary": "Update the expectation", "cases": [fixed]});
    let full_report = result(call(&mut app, &builder, "validate_change", &full));
    assert_eq!(report_without_run_traces(full_report), report_without_run_traces(report.clone()));
    assert_eq!(changes::list(&app.db, 25, 0, true).unwrap(), changes_before);
    assert_eq!(counts(&app), before);
    assert_eq!(changes::current_version(&app.db), v);
    assert_eq!(changes::current_cases(&app.db), [kept.clone()]);

    let proposed = result(call(&mut app, &builder, "propose_change", &args));
    assert_eq!(proposed["status"], "proposed");
    assert_eq!(proposed["contract"], yaml);
    assert_eq!(proposed["cases"], json!([fixed]));
    assert_eq!(report_without_run_traces(proposed["report"].clone()), report_without_run_traces(report));
    assert_eq!(changes::current_cases(&app.db), [kept]);
    assert_eq!(changes::current_version(&app.db), v);
    assert_eq!(route(&mut app, &builder, "POST", &approval(&proposed), "").unwrap_err().0, 403);
    let applied = route(&mut app, &root(), "POST", &approval(&proposed), &json!({"base_version": v}).to_string()).unwrap().1;
    assert_eq!(applied["status"], "applied");
    assert_eq!(changes::current_version(&app.db), v + 1);
    assert_eq!(changes::current_yaml(&app.db).as_deref(), Some(yaml.as_str()));
    assert_eq!(std::fs::read_to_string(&app.contract_path).unwrap(), yaml);
    assert_eq!(changes::current_cases(&app.db), [fixed]);
    assert_eq!(result(call(&mut app, &builder, "run_tests", &json!({})))["passed"], 1);
}

fn live_with_finding() -> (App, String) {
    let mut app = app();
    let yaml = CONTRACT.replace("title: Case tests", "title: Case tests, titlle: Old");
    app.contract = changes::parse_and_check(&yaml).unwrap();
    changes::record_version(&app.db, &yaml, "test", None, "legacy").unwrap();
    std::fs::write(&app.contract_path, yaml).unwrap();
    let findings = basewright_core::strict::check(&app.contract);
    assert_eq!(findings.len(), 1, "{findings:?}");
    (app, findings[0].message.clone())
}

fn check_kept(report: &Value, finding: &str) {
    assert_eq!(report["already_true"].as_array().unwrap().iter().filter(|v| *v == finding).count(), 1, "{report}");
    assert!(!report["impact"].to_string().contains("titlle"), "{report}");
}

#[test]
fn strict_cases_routes_and_approval() {
    for incremental in [false, true] {
        for mcp in [false, true] {
            let (mut app, finding) = live_with_finding();
            let version = changes::current_version(&app.db);
            let case = deal_case("large amount");
            let mut args = json!({"base_version": version, "summary": "Add a test"});
            if incremental {
                args["case_edits"] = json!({"upsert": [case]});
            } else {
                args["cases"] = json!([case]);
            }
            let call = |app: &mut App, validate: bool| {
                if mcp {
                    let tool = if validate { "validate_change" } else { "propose_change" };
                    let rpc = basewright_core::mcp::handle(app, &build(), &json!({
                        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": tool, "arguments": args}
                    })).unwrap();
                    assert_eq!(rpc["result"]["isError"], false, "{rpc}");
                    serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
                } else {
                    let path = if validate { "/api/v1/changes/validate" } else { "/api/v1/changes" };
                    route(app, &build(), "POST", path, &args.to_string()).unwrap().1
                }
            };
            check_kept(&call(&mut app, true), &finding);
            let change = call(&mut app, false);
            check_kept(&change["report"], &finding);
            let id = change["id"].as_str().unwrap();
            if mcp {
                let other = json!({"base_version": version, "summary": "Change title",
                    "edits": [{"old": "title: Case tests", "new": "title: Revised"}]});
                let live = route(&mut app, &build(), "POST", "/api/v1/changes", &other.to_string()).unwrap().1;
                changes::approve(&app.db, &app.contract_path, live["id"].as_str().unwrap(), "admin").unwrap();
                let prepared = changes::prepare_rebase(&app.db, id).unwrap().unwrap();
                assert!(changes::commit_rebase(&app.db, prepared).unwrap());
                let rebased = changes::get(&app.db, id).unwrap();
                assert_eq!(rebased["report"]["rebased"]["to"], version + 1);
                check_kept(&rebased["report"], &finding);
            }
            let approval = format!("/api/v1/changes/{id}/approve");
            let body = json!({"base_version": changes::current_version(&app.db)});
            route(&mut app, &root(), "POST", &approval, &body.to_string()).unwrap();
            assert_eq!(changes::current_cases(&app.db), [case]);
            assert_eq!(changes::current_version(&app.db), version + 1 + i64::from(mcp));
        }
    }
}

#[test]
fn strict_cases_with_contract_edits() {
    let (mut app, _) = live_with_finding();
    let version = changes::current_version(&app.db);
    let before = changes::list(&app.db, 25, 0, true).unwrap();
    let mut args = json!({"base_version": version, "summary": "Edit with tests",
        "case_edits": {"upsert": [deal_case("large amount")]},
        "edits": [{"old": "title: Case tests", "new": "title: Case tests, timezne: UTC"}]});
    for path in ["/api/v1/changes/validate", "/api/v1/changes"] {
        let error = route(&mut app, &build(), "POST", path, &args.to_string()).unwrap_err();
        assert_eq!((error.0, error.1), (422, "invalid_contract"));
        assert!(error.2.contains("timezne") && !error.2.contains("titlle"), "{error:?}");
    }
    assert_eq!(changes::list(&app.db, 25, 0, true).unwrap(), before);
    assert_eq!(changes::current_version(&app.db), version);
    assert!(changes::current_cases(&app.db).is_empty());
    args["edits"] = json!([{"old": ", titlle: Old", "new": ""}]);
    for path in ["/api/v1/changes/validate", "/api/v1/changes"] {
        let result = route(&mut app, &build(), "POST", path, &args.to_string()).unwrap().1;
        let report = result.get("report").unwrap_or(&result);
        assert!(!report["already_true"].to_string().contains("titlle"), "{report}");
        assert_eq!(report["tests"]["passed"], 1);
    }
}
