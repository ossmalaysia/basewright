//! The approval inbox (inbox.rs): `GET /api/v1/inbox` and MCP
//! `my_pending_approvals` list the records waiting for a decision the caller
//! may make right now, never a record they may not read, with unresolved
//! guards checked in full when the caller decides.
use crate::documents_tests::{workspace, T};
use serde_json::{json, Value};

const APP: &str = r#"
basewright: 1
app: { name: inbox, title: Inbox }
roles:
  sales:    { title: Sales }
  manager:  { title: Manager, inherits: [sales] }
entities:
  Expense:
    label: title
    list: [title, amount, owner, status]
    fields:
      title: { type: text, required: true }
      amount: { type: money, required: true }
      owner: { type: text }
      dept: { type: text }
      reason: { type: text }
      status: { type: enum, values: [Draft, Pending, Approved, Paid], default: Draft }
    access:
      - { roles: [sales], allow: [read, create, update], where: "owner == user.name" }
      - { roles: [manager], allow: [read, update], where: "dept != 'board'" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Pending, Approved, Paid]
      terminal: [Paid]
      lock_states: [Pending, Approved]
      transitions:
        - { name: submit, from: [Draft], to: Pending }
        - name: approve
          from: [Pending]
          to: Approved
          roles: [manager]
          guard: "owner != user.name && amount <= 5000"
          message: "Not your own, and at most 5,000"
          approval: true
        - name: send_back
          title: Send back
          from: [Pending, Approved]
          to: Draft
          roles: [manager]
          inputs: [reason]
          guard: "trim(reason) != ''"
          message: "Say why"
          approval: { title: Return to sender, from: [Pending] }
        - { name: pay, from: [Approved], to: Paid, roles: [manager] }
  Leave:
    label: who
    fields:
      who: { type: text, required: true }
      days: { type: number }
      status: { type: enum, values: [Asked, Granted], default: Asked }
    access:
      - { roles: [sales], allow: [read, create] }
      - { roles: [manager], allow: [all] }
    lifecycle:
      field: status
      initial: Asked
      states: [Asked, Granted]
      transitions:
        - { name: grant, from: [Asked], to: Granted, roles: [manager], approval: true }
  Note:
    fields:
      text: { type: text }
"#;

fn add(t: &mut T, ent: &str, body: Value) -> String {
    let admin = t.admin.clone();
    let (c, r) = t.json(&admin, "POST", &format!("/api/v1/records/{}", ent), body);
    assert_eq!(c, 201, "{}", r);
    r["id"].as_str().unwrap().to_string()
}

fn mv(t: &mut T, ent: &str, id: &str, body: Value) -> (u16, Value) {
    let admin = t.admin.clone();
    t.json(&admin, "PATCH", &format!("/api/v1/records/{}/{}", ent, id), body)
}

fn inbox(t: &mut T, key: &str, q: &str) -> Value {
    let (c, r) = t.json(key, "GET", &format!("/api/v1/inbox{}", q), Value::Null);
    assert_eq!(c, 200, "{}", r);
    r
}

fn listed(r: &Value) -> Vec<(String, Vec<String>)> {
    let mut v: Vec<(String, Vec<String>)> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["label"].as_str().unwrap_or("").to_string(), i["decisions"].as_array().unwrap().iter().map(|d| d["move"].as_str().unwrap().to_string()).collect()))
        .collect();
    v.sort();
    v
}

/// A pending expense: created as a draft, then submitted.
fn pending(t: &mut T, title: &str, amount: f64, owner: &str, dept: &str) -> String {
    let id = add(t, "Expense", json!({"title": title, "amount": amount, "owner": owner, "dept": dept}));
    let (c, r) = mv(t, "Expense", &id, json!({"status": "Pending"}));
    assert_eq!(c, 200, "{}", r);
    id
}

fn seeded() -> (T, String) {
    let mut t = workspace(APP);
    let manager = t.manager.clone();
    let me = t.json(&manager, "GET", "/api/v1/whoami", Value::Null).1["actor"].as_str().unwrap().to_string();
    pending(&mut t, "Taxi", 40.0, "sam", "ops");
    pending(&mut t, "Laptop", 9000.0, "sam", "ops"); // above the guard's limit: only send back
    pending(&mut t, "Own trip", 100.0, &me, "ops"); // the manager's own: only send back
    pending(&mut t, "Board dinner", 300.0, "sam", "board"); // the manager may not read it
    let approved = pending(&mut t, "Hotel", 200.0, "sam", "ops");
    assert_eq!(mv(&mut t, "Expense", &approved, json!({"status": "Approved"})).0, 200);
    add(&mut t, "Expense", json!({"title": "Draft lunch", "amount": 10, "owner": "sam", "dept": "ops"}));
    add(&mut t, "Leave", json!({"who": "Siti", "days": 2}));
    (t, me)
}

#[test]
fn an_approver_sees_what_waits_for_them_and_only_the_decisions_they_may_make() {
    let (mut t, _) = seeded();
    let manager = t.manager.clone();
    let r = inbox(&mut t, &manager, "");
    assert_eq!(r["can_approve"], json!(true));
    assert_eq!(r["count"], json!(4), "{}", r);
    assert_eq!(
        listed(&r),
        vec![
            ("Laptop".to_string(), vec!["send_back".to_string()]),
            ("Own trip".to_string(), vec!["send_back".to_string()]),
            ("Siti".to_string(), vec!["grant".to_string()]),
            ("Taxi".to_string(), vec!["approve".to_string(), "send_back".to_string()]),
        ]
    );
    // a hidden record (Board dinner), an approved one (Hotel: send_back is no
    // decision there) and a draft are never listed
    let s = r.to_string();
    assert!(!s.contains("Board dinner") && !s.contains("Hotel") && !s.contains("Draft lunch"), "{}", s);
    // each item says what to send to decide
    let taxi = r["items"].as_array().unwrap().iter().find(|i| i["label"] == "Taxi").unwrap();
    assert_eq!(taxi["entity"], "Expense");
    assert_eq!(taxi["state"], "Pending");
    assert!(taxi["waiting_since"].is_string());
    assert_eq!(taxi["summary"]["amount"], json!(40.0));
    assert!(taxi["summary"].get("status").is_none(), "the state is not repeated in the summary");
    let back = &taxi["decisions"][1];
    assert_eq!(back["title"], "Return to sender");
    assert_eq!(back["field"], "status");
    assert_eq!(back["to"], "Draft");
    assert_eq!(back["needs_input"], json!(true));
    assert_eq!(back["inputs"][0]["field"], "reason");
    assert_eq!(taxi["decisions"][0]["needs_input"], json!(false));
    assert_eq!(taxi["decisions"][0]["title"], "Approve");
    // only one entity, and a limit
    assert_eq!(listed(&inbox(&mut t, &manager, "?entity=Leave")).len(), 1);
    let one = inbox(&mut t, &manager, "?limit=1");
    assert_eq!((one["items"].as_array().unwrap().len(), one["count"].clone(), one["truncated"].clone()), (1, json!(4), json!(true)));
    let (c, _) = t.json(&manager, "GET", "/api/v1/inbox?entity=Nope", Value::Null);
    assert_eq!(c, 404);
    let (c, _) = t.json(&manager, "GET", "/api/v1/inbox?sort=x", Value::Null);
    assert_eq!(c, 400);
}

#[test]
fn someone_who_cannot_approve_has_an_empty_inbox_and_an_admin_sees_everything() {
    let (mut t, _) = seeded();
    for key in [t.sales.clone(), t.nobody.clone()] {
        let r = inbox(&mut t, &key, "");
        assert_eq!((r["can_approve"].clone(), r["count"].clone()), (json!(false), json!(0)), "{}", r);
    }
    let admin = t.admin.clone();
    let r = inbox(&mut t, &admin, "");
    // admins may make any move and read every record; guards still apply
    let names: Vec<String> = listed(&r).into_iter().map(|x| x.0).collect();
    assert_eq!(names, vec!["Board dinner", "Laptop", "Own trip", "Siti", "Taxi"]);
}

#[test]
fn a_decision_is_an_ordinary_update_and_leaves_the_inbox() {
    let (mut t, _) = seeded();
    let manager = t.manager.clone();
    let r = inbox(&mut t, &manager, "");
    let taxi = r["items"].as_array().unwrap().iter().find(|i| i["label"] == "Taxi").unwrap().clone();
    let path = format!("/api/v1/records/Expense/{}", taxi["id"].as_str().unwrap());
    // the guard that reads the input refuses without it, as needs_input said
    let (c, e) = t.json(&manager, "PATCH", &path, json!({"status": "Draft", "version": taxi["version"]}));
    assert_eq!(c, 422, "{}", e);
    let (c, e) = t.json(&manager, "PATCH", &path, json!({"status": "Approved", "version": taxi["version"]}));
    assert_eq!(c, 200, "{}", e);
    let after = listed(&inbox(&mut t, &manager, ""));
    assert!(!after.iter().any(|x| x.0 == "Taxi"), "{:?}", after);
    // sending back with a reason
    let laptop = r["items"].as_array().unwrap().iter().find(|i| i["label"] == "Laptop").unwrap().clone();
    let (c, e) = t.json(&manager, "PATCH", &format!("/api/v1/records/Expense/{}", laptop["id"].as_str().unwrap()), json!({"status": "Draft", "reason": "too dear", "version": laptop["version"]}));
    assert_eq!(c, 200, "{}", e);
    assert_eq!(inbox(&mut t, &manager, "")["count"], json!(2));
}

#[test]
fn mcp_my_pending_approvals_is_the_same_inbox() {
    let (mut t, _) = seeded();
    let manager = t.manager.clone();
    let (_, tools) = t.json(&manager, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tool = tools["result"]["tools"].as_array().unwrap().iter().find(|x| x["name"] == "my_pending_approvals").cloned().expect("the tool is listed");
    assert_eq!(tool["annotations"]["readOnlyHint"], json!(true));
    let (_, out) = t.json(&manager, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "my_pending_approvals", "arguments": {"entity": "Expense"}}}));
    assert_eq!(out["result"]["isError"], json!(false), "{}", out);
    let r: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r["count"], json!(3), "{}", r);
    let sales = t.sales.clone();
    let (_, out) = t.json(&sales, "POST", "/mcp", json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "my_pending_approvals", "arguments": {}}}));
    let r: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!((r["count"].clone(), r["can_approve"].clone()), (json!(0), json!(false)));
    // and the REST description names it
    let admin = t.admin.clone();
    let (_, spec) = t.json(&admin, "GET", "/api/v1/openapi.json", Value::Null);
    assert!(spec["paths"].get("/api/v1/inbox").is_some());
}

#[test]
fn contract_checks() {
    let with = |approval: &str| APP.replace("approval: { title: Return to sender, from: [Pending] }", approval);
    let errs = |approval: &str| basewright_core::changes::parse_and_check(&with(approval)).err().unwrap_or_default().join("\n");
    assert_eq!(errs("approval: { title: Return to sender, from: [Pending] }"), "");
    assert_eq!(errs("approval: false"), "");
    assert!(errs("approval: yes please").contains("must be true, or { title, from }"));
    assert!(errs("approval: { from: [Paid] }").contains("`Paid` is not one of the states this move leaves"));
    assert!(errs("approval: { from: Pending }").contains("must be a list of states"));
    assert!(errs("approval: { who: [manager] }").contains("unknown option `who`"));
    assert!(errs("approval: { title: 3 }").contains("title: must be text"));
}

fn seed_at(t: &T, entity: &str, id: &str, at: &str, data: Value) {
    t.s.app.db.execute(
        &format!("INSERT INTO \"{entity}\" (id, version, created_at, updated_at, data) VALUES (?1, 1, ?2, ?2, ?3)"),
        basewright_core::params![id, at, data.to_string()],
    ).unwrap();
}

#[test]
fn paging_across_equal_timestamps_survives_a_decision_and_a_new_submission() {
    let mut t = workspace(APP);
    let manager = t.manager.clone();
    let stamp = "2026-01-02T00:00:00Z";
    for i in 0..203 {
        let id = format!("r{i:03}");
        seed_at(&t, "Leave", &id, stamp, json!({"who":id,"status":"Asked"}));
    }
    seed_at(&t, "Expense", "r000", stamp, json!({"title":"Supplies","amount":5,"dept":"ops","status":"Pending"}));
    let mut page = inbox(&mut t, &manager, "?limit=200");
    assert!(page["truncated"].as_bool().unwrap());
    assert_eq!(page["items"][0]["id"], "r202");
    assert_eq!(mv(&mut t, "Leave", "r202", json!({"status":"Granted"})).0, 200);
    seed_at(&t, "Leave", "new", "2026-01-03T00:00:00Z", json!({"who":"new","status":"Asked"}));
    let mut ids = vec![];
    loop {
        for row in page["items"].as_array().unwrap() {
            ids.push(format!("{}/{}", row["entity"].as_str().unwrap(), row["id"].as_str().unwrap()));
        }
        let Some(cursor) = page["next_cursor"].as_str() else { break };
        assert!(ids.len() <= 204);
        page = inbox(&mut t, &manager, &format!("?limit=200&cursor={}", basewright_core::path_encode(cursor)));
    }
    let mut expected: Vec<String> = (0..203).rev().map(|i| format!("Leave/r{i:03}")).collect();
    expected.push("Expense/r000".to_string());
    assert_eq!(ids, expected);
    assert_eq!(page["truncated"], false);
}

#[test]
fn empty_filtered_window_continues_without_leaking_hidden_record_keys() {
    let mut t = workspace(APP);
    let manager = t.manager.clone();
    for i in 0..200 {
        seed_at(&t, "Expense", &format!("private{i:03}"), "2026-01-02T00:00:00Z",
            json!({"title":"Private request","amount":5,"dept":"board","status":"Pending"}));
    }
    seed_at(&t, "Expense", "target", "2026-01-01T00:00:00Z", json!({"title":"Supplies","amount":5,"dept":"ops","status":"Pending"}));
    let page = inbox(&mut t, &manager, "?entity=Expense");
    assert_eq!(page["items"], json!([]));
    assert_eq!(page["truncated"], true);
    let text = page.to_string();
    assert!(!text.contains("private") && !text.contains("Private request") && !text.contains("2026-01-02"));
    let (_, out) = t.json(&manager, "POST", "/mcp", json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"my_pending_approvals","arguments":{"entity":"Expense","cursor":page["next_cursor"]}}}));
    assert_eq!(out["result"]["isError"], false, "{out}");
    let next: Value = serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(next["items"][0]["id"], "target");
    assert_eq!(next["truncated"], false);
    for cursor in ["oops", "[null,{\"Expense\":-1}]"] {
        let (status, _) = t.json(&manager, "GET", &format!("/api/v1/inbox?cursor={}", basewright_core::path_encode(cursor)), Value::Null);
        assert_eq!(status, 400);
    }
}

#[test]
fn translatable_access_is_filtered_before_the_inbox_scan() {
    let mut t = workspace(&APP.replace("dept != 'board'", "dept == 'ops'"));
    let manager = t.manager.clone();
    for i in 0..201 {
        seed_at(&t, "Expense", &format!("hidden{i:03}"), "2026-01-02T00:00:00Z",
            json!({"title":"Private request","amount":5,"dept":"board","status":"Pending"}));
    }
    seed_at(&t, "Expense", "target", "2026-01-01T00:00:00Z", json!({"title":"Supplies","amount":5,"dept":"ops","status":"Pending"}));
    let page = inbox(&mut t, &manager, "?entity=Expense");
    assert_eq!(page["items"][0]["id"], "target");
    assert_eq!(page["truncated"], false);
}

#[test]
fn read_links_guards_and_labels_are_batched_for_a_page() {
    let t = workspace(r#"
basewright: 1
app: { name: review, title: Review }
roles:
  manager: { title: Manager }
entities:
  Group:
    label: name
    fields:
      name: { type: text }
      reviewer: { type: text }
  Request:
    label: title
    fields:
      title: { type: text }
      team: { type: ref, entity: Group }
      state: { type: enum, values: [Open, Done], default: Open }
    access:
      - { roles: [manager], allow: [read, update], where: "team.reviewer == user.name" }
    lifecycle:
      field: state
      initial: Open
      states: [Open, Done]
      transitions:
        - { name: accept, from: [Open], to: Done, guard: "team.name != ''", approval: true }
"#);
    for i in 0..40 {
        let id = format!("g{i}");
        seed_at(&t, "Group", &id, "2026-01-01T00:00:00Z", json!({"name":id,"reviewer":"reviewer"}));
        seed_at(&t, "Request", &id, "2026-01-01T00:00:00Z", json!({"title":id,"team":id,"state":"Open"}));
    }
    let db = &t.s.app.db;
    let before = db.reads().queries;
    let page = basewright_core::inbox::run(db, &t.s.app.contract, &crate::test_support::who("reviewer", &["manager"]), "").unwrap();
    let queries = db.reads().queries - before;
    assert_eq!(page["count"], 40);
    assert_eq!(page["_labels"]["Group"].as_object().unwrap().len(), 40);
    assert!(queries <= 6, "expected batched link reads, got {queries} queries");
}

const TEAM: &str = r#"
basewright: 1
app: { name: team, title: Team }
roles:
  manager: { title: Manager }
entities:
  Employee:
    label: login
    fields:
      login: { type: text }
      supervisor: { type: text }
      active: { type: text }
    access:
      - { roles: [manager], allow: [read], where: "supervisor == user.name" }
  Balance:
    fields:
      employee: { type: ref, entity: Employee }
    access:
      - { roles: [manager], allow: [read] }
  Request:
    label: title
    list: [title, state]
    fields:
      title: { type: text }
      balance: { type: ref, entity: Balance }
      state: { type: enum, values: [Open, Accepted, Declined], default: Open }
    access:
      - { roles: [manager], allow: [read, update] }
    lifecycle:
      field: state
      initial: Open
      states: [Open, Accepted, Declined]
      transitions:
        - name: approve
          from: [Open]
          to: Accepted
          guard: "balance.employee.login != user.name && balance.employee.active == 'active'"
          approval: true
        - { name: decline, from: [Open], to: Declined, approval: true }
"#;

fn team_request(t: &T, id: &str, supervisor: &str, active: &str) {
    let at = "2026-01-01T00:00:00Z";
    seed_at(t, "Employee", id, at, json!({"login":"private-login","supervisor":supervisor,"active":active}));
    seed_at(t, "Balance", id, at, json!({"employee":id}));
    seed_at(t, "Request", id, at, json!({"title":id,"balance":id,"state":"Open"}));
}

#[test]
fn approval_checks_the_linked_person_on_this_team_only() {
    for grant in ["", ", fields: [login, supervisor, active]"] {
        let yaml = TEAM.replace("allow: [read], where:", &format!("allow: [read]{grant}, where:"));
        let mut t = workspace(&yaml);
        let manager = t.manager.clone();
        let me = t.json(&manager, "GET", "/api/v1/whoami", Value::Null).1["actor"].as_str().unwrap().to_string();
        team_request(&t, "away", &me, "inactive");
        team_request(&t, "here", &me, "active");
        let page = inbox(&mut t, &manager, "");
        assert_eq!(listed(&page), vec![("away".to_string(), vec!["decline".to_string()]), ("here".to_string(), vec!["approve".to_string(), "decline".to_string()])]);
        for item in page["items"].as_array().unwrap() {
            for d in item["decisions"].as_array().unwrap() {
                assert_eq!(d["guard_hidden"], false);
                assert_eq!(d["needs_input"], false);
            }
        }
        let (code, body) = t.json(&manager, "PATCH", "/api/v1/records/Request/here", json!({"state":"Accepted","version":1}));
        assert_eq!(code, 200, "{body}");

        let hidden = |value: &str| {
            let t = workspace(&yaml);
            team_request(&t, "other", "another", value);
            basewright_core::inbox::run(&t.s.app.db, &t.s.app.contract, &crate::test_support::who("reviewer", &["manager"]), "").unwrap()
        };
        let page = hidden("active");
        assert_eq!(page, hidden("inactive"));
        assert_eq!(page["items"][0]["decisions"][0]["guard_hidden"], true);
        for word in ["Employee", "employee", "active", "private-login"] {
            assert!(!page.to_string().contains(word), "{page}");
        }
    }
}

#[test]
fn hidden_guards_and_inputs_use_only_visible_facts_after_set() {
    let yaml = APP.replace("      dept: { type: text }", "      dept: { type: text }\n      reviewer: { type: text }\n      rating: { type: text, read: [boss] }")
        .replace("  sales:    { title: Sales }", "  sales:    { title: Sales }\n  boss: { title: Boss }")
        .replace("owner != user.name && amount <= 5000", "user.name == owner && rating == 'allowed'")
        .replace("guard: \"trim(reason) != ''\"", "set: { reviewer: dept }\n          guard: \"reviewer != owner && trim(reason) != ''\"");
    let page = |app: &str, rating: &str, name: &str| {
        let t = workspace(app);
        seed_at(&t, "Expense", "one", "2026-01-01T00:00:00Z", json!({"title":"One","amount":1,"status":"Pending","owner":"sam","dept":"sam","rating":rating}));
        seed_at(&t, "Expense", "two", "2026-01-01T00:00:00Z", json!({"title":"Two","amount":1,"status":"Pending","owner":"lee","dept":"sam","rating":rating}));
        basewright_core::inbox::run(&t.s.app.db, &t.s.app.contract, &crate::test_support::who(name, &["manager"]), "").unwrap()
    };
    let r = page(&yaml, "allowed", "sam");
    assert_eq!(r, page(&yaml, "denied", "sam"));
    assert_eq!(listed(&r), vec![("One".to_string(), vec!["approve".to_string()]), ("Two".to_string(), vec!["send_back".to_string()])]);
    for word in ["rating", "allowed", "denied"] {
        assert!(!r.to_string().contains(word), "{r}");
    }
    for item in r["items"].as_array().unwrap() {
        let d = &item["decisions"][0];
        assert_eq!(d["guard_hidden"], item["id"] == "one");
        assert_eq!(d["needs_input"], item["id"] == "two");
    }
    assert_eq!(listed(&page(&yaml, "allowed", "pat")), vec![("Two".to_string(), vec!["send_back".to_string()])]);
    let granted = yaml.replace("allow: [read, update], where:", "allow: [read, update], fields: [title, amount, owner, dept, reason, reviewer, status], where:");
    assert_eq!(r, page(&granted, "allowed", "sam"));
    assert_eq!(r, page(&granted, "denied", "sam"));

    let either = yaml.replace("user.name == owner && rating == 'allowed'", "(user.name == owner && rating == 'allowed') || (user.name == dept && rating == 'allowed')");
    assert_eq!(listed(&page(&either, "allowed", "pat")), vec![("Two".to_string(), vec!["send_back".to_string()])]);
    let owner = page(&either, "allowed", "lee");
    assert!(listed(&owner).contains(&("Two".to_string(), vec!["approve".to_string(), "send_back".to_string()])));
    assert_eq!(owner["items"][0]["decisions"][0]["guard_hidden"], true);

    let mixed = yaml.replace("reviewer != owner", "(reviewer != owner || rating == 'allowed')");
    let r = page(&mixed, "allowed", "pat");
    assert_eq!(r, page(&mixed, "denied", "pat"));
    assert_eq!(r["count"], 2);
    for item in r["items"].as_array().unwrap() {
        let d = &item["decisions"][0];
        assert_eq!(d["needs_input"], true);
        assert_eq!(d["guard_hidden"], item["id"] == "one");
    }
}

#[test]
fn computed_guard_checks_the_link_after_set() {
    let yaml = TEAM.replace("      balance: { type: ref, entity: Balance }", "      balance: { type: ref, entity: Balance }\n      next_balance: { type: ref, entity: Balance }")
        .replace("    list: [title, state]", "    list: [title, state]\n    computed:\n      eligibility: { type: text, expr: balance.employee.active }")
        .replace("guard: \"balance.employee.login != user.name && balance.employee.active == 'active'\"", "set: { balance: next_balance }\n          guard: \"eligibility == 'active'\"");
    let page = |value: &str| {
        let t = workspace(&yaml);
        let at = "2026-01-01T00:00:00Z";
        seed_at(&t, "Employee", "other", at, json!({"login":"private-login","supervisor":"another","active":value}));
        seed_at(&t, "Balance", "other", at, json!({"employee":"other"}));
        seed_at(&t, "Employee", "mine", at, json!({"login":"local","supervisor":"reviewer","active":"active"}));
        seed_at(&t, "Balance", "mine", at, json!({"employee":"mine"}));
        seed_at(&t, "Request", "mine", at, json!({"title":"Mine","balance":"mine","next_balance":"other","state":"Open"}));
        basewright_core::inbox::run(&t.s.app.db, &t.s.app.contract, &crate::test_support::who("reviewer", &["manager"]), "").unwrap()
    };
    let r = page("active");
    assert_eq!(r, page("inactive"));
    assert_eq!(r["items"][0]["id"], "mine");
    assert_eq!(r["items"][0]["decisions"][0]["move"], "approve");
    assert_eq!(r["items"][0]["decisions"][0]["guard_hidden"], true);
    for word in ["eligibility", "active", "private-login"] {
        assert!(!r.to_string().contains(word), "{r}");
    }
}

#[test]
fn team_guard_visibility_reads_are_batched() {
    let yaml = TEAM.replace("      balance: { type: ref", "      reviewer: { type: text }\n      balance: { type: ref")
        .replace("guard: \"balance.employee.login", "set: { reviewer: title }\n          guard: \"reviewer == title && balance.employee.login");
    check_team_reads(&yaml, false);
    let rule = TEAM.replace("      balance: { type: ref", "      note: { type: text }\n      balance: { type: ref")
        .replace("    lifecycle:", "    invariants:\n      - { id: noted, expr: \"state != 'Accepted' || (balance.employee.active == 'active' && trim(coalesce(note, '')) != '')\", message: Add a note }\n    lifecycle:")
        .replace("          to: Accepted", "          to: Accepted\n          inputs: [note]");
    check_team_reads(&rule, true);
}

fn check_team_reads(yaml: &str, needs_input: bool) {
    let t = workspace(yaml);
    let db = &t.s.app.db;
    let measure = |count| {
        let before = db.reads().queries;
        let page = basewright_core::inbox::run(db, &t.s.app.contract, &crate::test_support::who("reviewer", &["manager"]), "").unwrap();
        let queries = db.reads().queries - before;
        assert_eq!(page["count"], count);
        for row in page["items"].as_array().unwrap() {
            let decision = &row["decisions"][0];
            assert_eq!(decision["move"], "approve");
            assert_eq!(decision["guard_hidden"], false);
            assert_eq!(decision["needs_input"], needs_input);
        }
        queries
    };
    team_request(&t, "first", "reviewer", "active");
    let one = measure(1);
    for i in 1..40 {
        team_request(&t, &format!("r{i}"), "reviewer", "active");
    }
    assert!(measure(40) <= one, "link reads grew with the page");
}

#[test]
fn a_conflicting_reservation_cannot_be_approved_from_the_inbox() {
    let yaml = APP.replace("    label: who", "    label: who\n    no_overlap: [{ start: begins, end: ends, states: [Granted] }]")
        .replace("      days: { type: number }", "      begins: { type: date }\n      ends: { type: date }");
    let mut t = workspace(&yaml);
    let manager = t.manager.clone();
    for (id, state, day) in [("reserved", "Granted", "01"), ("conflict", "Asked", "02"), ("free", "Asked", "03")] {
        let first = format!("2026-01-{day}");
        let last = if id == "reserved" { "2026-01-02" } else { first.as_str() };
        seed_at(&t, "Leave", id, "2026-01-01T00:00:00Z", json!({"who":id, "status":state, "begins":first, "ends":last}));
    }
    let page = inbox(&mut t, &manager, "?entity=Leave");
    assert_eq!(page["count"], 1);
    assert_eq!(page["items"][0]["id"], "free");
    assert_eq!(mv(&mut t, "Leave", "conflict", json!({"status":"Granted"})).0, 422);
}

const REVIEW: &str = r#"
basewright: 1
app: { name: review, title: Review }
roles:
  manager: { title: Manager }
  boss: { title: Boss }
entities:
  Request:
    label: title
    fields:
      title: { type: text, required: true }
      checker: { type: text }
      amount: { type: money }
      rating: { type: text, read: [boss] }
      note: { type: text }
      reason: { type: text }
      checked_at: { type: datetime }
      status: { type: enum, values: [Draft, Waiting, Confirmed], default: Draft }
    access:
      - { roles: [manager], allow: [all] }
    invariants:
      - { id: noted, expr: "status != 'Confirmed' || checked_at == null || trim(coalesce(note, '')) != ''", message: Add your comment }
      - { id: explained, expr: "status != 'Draft' || checked_at == null || trim(reason) != ''", message: Give a reason }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Waiting, Confirmed]
      transitions:
        - { name: submit, from: [Draft], to: Waiting }
        - { name: confirm, from: [Waiting], to: Confirmed, roles: [manager], approval: true, inputs: [note], set: { checked_at: now }, guard: "user.name == checker" }
        - { name: back, from: [Waiting], to: Draft, roles: [manager], approval: true, inputs: [reason], set: { checked_at: now }, guard: "user.name == checker" }
"#;

#[test]
fn decision_invariants_wait_for_the_comment_on_save() {
    let mut t = workspace(REVIEW);
    let manager = t.manager.clone();
    let checker = t.json(&manager, "GET", "/api/v1/whoami", Value::Null).1["actor"].clone();
    let id = add(&mut t, "Request", json!({"title":"Trip","checker":checker}));
    assert_eq!(mv(&mut t, "Request", &id, json!({"status":"Waiting"})).0, 200);
    let page = inbox(&mut t, &manager, "");
    assert_eq!(listed(&page), vec![("Trip".into(), vec!["confirm".into(), "back".into()])]);
    for d in page["items"][0]["decisions"].as_array().unwrap() {
        assert_eq!(d["needs_input"], true);
        assert_eq!(d["guard_hidden"], false);
    }
    let other = crate::test_support::who("another", &["manager"]);
    assert!(listed(&basewright_core::inbox::run(&t.s.app.db, &t.s.app.contract, &other, "").unwrap()).is_empty());
    let path = format!("/api/v1/records/Request/{id}");
    let version = &page["items"][0]["version"];
    let (code, error) = t.json(&manager, "PATCH", &path, json!({"status":"Confirmed","version":version}));
    assert_eq!(code, 422, "{error}");
    assert!(error.to_string().contains("Add your comment"), "{error}");
    assert_eq!(page, inbox(&mut t, &manager, ""));
    let (code, result) = t.json(&manager, "PATCH", &path, json!({"status":"Confirmed","version":version,"note":"Checked"}));
    assert_eq!(code, 200, "{result}");
    assert!(listed(&inbox(&mut t, &manager, "")).is_empty());
}

#[test]
fn decision_rules_use_visible_facts_and_follow_computed_inputs() {
    let app = REVIEW.replace("checked_at == null || trim(coalesce(note, '')) != ''", "amount <= 100 && trim(coalesce(note, '')) != ''")
        .replace("name: back, from: [Waiting], to: Draft, roles: [manager], approval: true", "name: back, from: [Waiting], to: Draft, roles: [manager], approval: false");
    let page = |yaml: &str, amount: i32, rating: &str| {
        let t = workspace(yaml);
        seed_at(&t, "Request", "one", "2026-01-01T00:00:00Z", json!({"title":"Trip","checker":"sam","status":"Waiting","amount":amount,"rating":rating}));
        basewright_core::inbox::run(&t.s.app.db, &t.s.app.contract, &crate::test_support::who("sam", &["manager"]), "").unwrap()
    };
    assert_eq!(page(&app, 500, "allowed")["count"], 0);
    assert_eq!(page(&app, 50, "allowed")["items"][0]["decisions"][0]["needs_input"], true);
    let fixed = app.replace(" && trim(coalesce(note, '')) != ''", "");
    assert_eq!(page(&fixed, 500, "allowed")["count"], 0);

    assert_eq!(page(&fixed, 50, "allowed")["items"][0]["decisions"][0]["needs_input"], false);

    let comment = "trim(coalesce(note, '')) != ''";
    let rule = |expr: &str| app.replace("amount <= 100 && trim(coalesce(note, '')) != ''", expr);
    let error = "1 / amount > 5";
    assert_eq!(page(&rule(&format!("{comment} || {error}")), 0, "allowed")["items"][0]["decisions"][0]["needs_input"], true);
    assert_eq!(page(&rule(&format!("{comment} && {error}")), 0, "allowed")["count"], 0);
    assert_eq!(page(&rule(&format!("{error} || {comment}")), 0, "allowed")["count"], 0);
    let guarded = |op: &str| fixed.replace("user.name == checker", &format!("null {op} {comment}"));
    assert_eq!(page(&guarded("||"), 50, "allowed")["items"][0]["decisions"][0]["needs_input"], true);
    assert_eq!(page(&guarded("&&"), 50, "allowed")["count"], 0);

    let nullable = app.replace("amount <= 100", "null");
    assert_eq!(page(&nullable, 50, "allowed")["items"][0]["decisions"][0]["needs_input"], true);
    let satisfied = nullable.replace("null && trim", "null || trim");
    assert_eq!(page(&satisfied, 50, "allowed")["items"][0]["decisions"][0]["needs_input"], false);

    let hidden = app.replace("amount <= 100", "rating == 'allowed'");
    let r = page(&hidden, 50, "allowed");
    assert_eq!(r, page(&hidden, 50, "denied"));
    assert_eq!(r["items"][0]["decisions"][0]["guard_hidden"], true);
    assert_eq!(r["items"][0]["decisions"][0]["needs_input"], true);
    for word in ["rating", "allowed", "denied"] {
        assert!(!r.to_string().contains(word), "{r}");
    }

    let conditional = hidden.replace(", read: [boss]", "")
        .replace("allow: [all]", "allow: [read, update], fields: [title, checker, amount, note, reason, checked_at, status] }\n      - { roles: [manager], allow: [read], fields: [rating], where: \"status == 'Confirmed'\"");
    let mixed = rule("comment == 'allowed'").replace("    access:", "    computed:\n      comment: { type: text, expr: \"trim(coalesce(note, rating))\" }\n    access:");
    for yaml in [conditional, mixed] {
        let r = page(&yaml, 50, "allowed");
        assert_eq!(r, page(&yaml, 50, "denied"));
        assert_eq!(r["items"][0]["decisions"][0]["guard_hidden"], true);
        assert_eq!(r["items"][0]["decisions"][0]["needs_input"], true);
    }

    let computed = app.replace("    access:", "    computed:\n      cleaned: { type: text, expr: trim(note) }\n      comment: { type: text, expr: cleaned }\n    access:")
        .replace("trim(coalesce(note, ''))", "comment");
    assert_eq!(page(&computed, 50, "allowed")["items"][0]["decisions"][0]["needs_input"], true);
    let guard = computed.replace("amount <= 100 && comment != ''", "amount <= 100")
        .replace("user.name == checker", "comment != ''");
    assert_eq!(page(&guard, 50, "allowed")["items"][0]["decisions"][0]["needs_input"], true);
}

#[test]
fn decision_rule_follows_a_copied_note() {
    for (source, computed) in [("note", ""), ("cleaned", "    computed:\n      cleaned: { type: text, expr: trim(note) }\n")] {
        let app = REVIEW.replace("      note:", "      final_note: { type: text }\n      note:")
            .replace("    access:", &format!("{computed}    access:"))
            .replace("inputs: [note], set: { checked_at: now }", &format!("inputs: [note], set: {{ checked_at: now, final_note: {source} }}"))
            .replace("checked_at == null || trim(coalesce(note, '')) != ''", "trim(coalesce(final_note, '')) != ''");
        let mut t = workspace(&app);
        let manager = t.manager.clone();
        let checker = t.json(&manager, "GET", "/api/v1/whoami", Value::Null).1["actor"].clone();
        let id = add(&mut t, "Request", json!({"title":"Trip","checker":checker}));
        assert_eq!(mv(&mut t, "Request", &id, json!({"status":"Waiting"})).0, 200);
        let page = inbox(&mut t, &manager, "");
        let decision = &page["items"][0]["decisions"][0];
        assert_eq!(decision["move"], "confirm");
        assert_eq!(decision["needs_input"], true);
        let path = format!("/api/v1/records/Request/{id}");
        let (code, result) = t.json(&manager, "PATCH", &path, json!({"status":"Confirmed","version":page["items"][0]["version"],"note":"Checked"}));
        assert_eq!(code, 200, "{result}");
    }
}

#[test]
fn a_record_says_which_moves_its_guards_rule_out() {
    let mut t = workspace(r#"
basewright: 1
app: { name: moves, title: Moves }
roles:
  staff: { title: Staff }
  manager: { title: Manager }
entities:
  Quote:
    fields:
      title: { type: text }
      second: { type: text }
      limit: { type: number, read: [staff] }
      reason: { type: text }
      done: { type: text }
      status: { type: enum, values: [Pending, Approved, Second, Draft, Hidden, Filled, Staff], default: Pending }
    access:
      - { roles: [manager], allow: [read, update], where: "title != 'secret'" }
    lifecycle:
      field: status
      initial: Pending
      transitions:
        - { name: approve, title: Approve, from: [Pending], to: Approved, guard: "user.via == 'api' && second == ''" }
        - { name: approve_first, title: Approve, from: [Pending], to: Second, guard: "user.via == 'api' && second != ''" }
        - { name: send_back, from: [Pending], to: Draft, inputs: [reason], guard: "trim(reason) != ''" }
        - { name: check_limit, from: [Pending], to: Hidden, guard: "limit > 10" }
        - { name: fill, from: [Pending], to: Filled, set: { done: title }, guard: "done != null" }
        - { name: staff_only, from: [Pending], to: Staff, roles: [staff], guard: "second != second" }
"#);
    let manager = t.manager.clone();
    let mut ask = |body: Value| {
        let id = add(&mut t, "Quote", body);
        t.json(&manager, "GET", &format!("/api/v1/records/Quote/{id}/moves"), Value::Null)
    };
    let (code, r) = ask(json!({"title": "one", "limit": 1}));
    assert_eq!(code, 200, "{r}");
    // open: Draft waits for its input, Hidden reads an unreadable field, Filled reads what the move sets
    assert_eq!((&r["state"], &r["ruled_out"]), (&json!("Pending"), &json!(["Second"])));
    assert_eq!(ask(json!({"title": "two", "second": "mei"})).1["ruled_out"], json!(["Approved"]));
    assert_eq!(ask(json!({"title": "secret"})).0, 404);
}
