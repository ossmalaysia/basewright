use super::*;
use crate::auth::{resolve_subject, ExternalActor, Via};
use crate::db::{test_sqlite::Sqlite, Db};

const CONTRACT: &str = r#"
external:
  subject_entity: Member
  identities:
    dialing: { field: phone, match: phone }
    mailbox: { field: email, match: lower }
    local_id: { field: local_id, match: lid }
    handle: name
  access_flag: enabled
  exclude_where: "account.status == 'CLOSED'"
roles:
  subscriber: { external: true }
  staff: {}
  ai_agent: {}
  worker: {}
entities:
  Account:
    fields:
      name: { type: text }
      status: { type: text }
    access:
      - { roles: [subscriber], allow: [read], where: "id == user.subject.account", fields: [name, order_total] }
      - { roles: [staff], allow: [all] }
    computed:
      order_total: { type: number, rollup: { entity: Order, via: account, op: sum, field: amount } }
    related:
      orders: { entity: Order, via: account }
    documents:
      statement:
        template: '<p>{{ record.name }}</p>'
        lines: { entity: Order, via: account }
  Member:
    fields:
      name: { type: text }
      account: { type: ref, entity: Account }
      phone: { type: phone }
      email: { type: email }
      local_id: { type: text }
      enabled: { type: bool }
    access:
      - { roles: [subscriber], allow: [read], where: "id == user.subject", fields: [name] }
  Order:
    label: title
    fields:
      title: { type: text }
      member: { type: ref, entity: Member }
      account: { type: ref, entity: Account }
      peer: { type: ref, entity: Order }
      status: { type: text }
      amount: { type: number }
      extra: { type: text, searchable: true }
      secret: { type: text, searchable: true }
    access:
      - roles: [subscriber]
        allow: [read]
        where: "member == user.subject && status in ['OPEN', 'DONE']"
        fields: [title, member, account, peer, amount, status]
      - roles: [subscriber]
        allow: [read]
        where: "member == user.subject && status == 'OPEN'"
        fields: [title, member, account, peer, amount, status, extra]
      - roles: [subscriber]
        allow: [create, update]
        where: "member == user.subject"
        fields: [title, member, account, peer, amount, status]
      - { roles: [staff, worker], allow: [all] }
      - { roles: [ai_agent], allow: [read], where: "user.via == 'mcp'" }
  Notice:
    fields:
      title: { type: text }
      member: { type: ref, entity: Member }
    access:
      - { roles: [subscriber], allow: [read], public: true, where: "member == user.subject || title == 'Public'", fields: [title] }
  Note:
    fields:
      title: { type: text }
"#;

fn seed(db: &Db, entity: &str, id: &str, value: Value) {
    db.execute(
        &format!(r#"INSERT INTO "{entity}" (id, version, created_at, updated_at, data) VALUES (?1, 1, ?2, ?2, ?3)"#),
        params![id, "2026-01-01T00:00:00.000Z", value.to_string()],
    ).unwrap();
}

fn fixture() -> App {
    let contract = changes::parse_and_check(CONTRACT).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    for (id, name, status) in [("a1", "First account", "OPEN"), ("a2", "Second account", "OPEN"), ("a3", "Closed account", "CLOSED")] {
        seed(&db, "Account", id, json!({"name": name, "status": status}));
    }
    for (id, account, email, phone, enabled) in [
        ("m1", "a1", "First@Example.com", " +60123456789 ", true),
        ("m2", "a2", "second@example.com", "+60987654321", true),
        ("disabled", "a1", "first@example.com", "+60123456789", false),
        ("closed", "a3", "first@example.com", "+60123456789", true),
    ] {
        seed(&db, "Member", id, json!({"name": id, "account": account, "email": email, "phone": phone, "enabled": enabled}));
    }
    seed(&db, "Order", "o1", json!({"title": "First order", "member": "m1", "account": "a1", "peer": "o2", "status": "OPEN", "amount": 10, "extra": "Visible detail", "secret": "Hidden detail"}));
    seed(&db, "Order", "o2", json!({"title": "Second order", "member": "m2", "account": "a1", "status": "OPEN", "amount": 200}));
    seed(&db, "Order", "o3", json!({"title": "Done order", "member": "m1", "account": "a1", "peer": "o1", "status": "DONE", "amount": 20, "extra": "Conditional detail"}));
    seed(&db, "Order", "o4", json!({"title": "Unowned order", "account": "a1", "status": "OPEN", "amount": 400}));
    seed(&db, "Notice", "n1", json!({"title": "Public"}));
    seed(&db, "Notice", "n2", json!({"title": "Private", "member": "m1"}));
    seed(&db, "Notice", "n3", json!({"title": "Private and unassigned"}));
    seed(&db, "Note", "note", json!({"title": "Open to internal actors"}));
    App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None }
}

fn channel(app: &App, subject: &str) -> Actor {
    Actor {
        mailbox: None,
        send_from: None,
        via: Via::Mcp, name: "channel".into(), owner: None, client: None, key: true,
        roles: vec!["subscriber".into()], scope: Scope::Use, all_data: false,
        external: Some(ExternalActor {
            channel: "channel".into(), subject: subject.into(),
            subject_id: resolve_subject(&app.contract, &app.db, subject),
        }),
    }
}

fn get(app: &mut App, actor: &Actor, path: &str) -> Result<Value, ApiErr> {
    route(app, actor, "GET", &format!("/api/v1/{path}"), "").map(|(_, v)| v)
}

fn ids(out: &Value) -> Vec<&str> {
    out["items"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect()
}

#[test]
fn resolves_one_enabled_unexcluded_identity() {
    let mut app = fixture();
    for subject in ["mailbox:first@example.com", "mailbox:FIRST@example.COM", "dialing:60 (123) 456-789"] {
        assert_eq!(resolve_subject(&app.contract, &app.db, subject).as_deref(), Some("m1"));
    }
    for subject in ["mailbox:first@exampl", "dialing:+60123456780", "phone:+60123456789", "mailbox:"] {
        assert!(resolve_subject(&app.contract, &app.db, subject).is_none(), "{subject}");
    }
    app.db.execute(r#"UPDATE "Member" SET data = json_set(data, '$.name', 'Exact Name') WHERE id = 'm1'"#, []).unwrap();
    assert_eq!(resolve_subject(&app.contract, &app.db, "handle:Exact Name").as_deref(), Some("m1"));
    assert!(resolve_subject(&app.contract, &app.db, "handle:exact name").is_none());
    app.db.execute(r#"UPDATE "Member" SET data = json_set(data, '$.local_id', '12-34:56@lid') WHERE id = 'm1'"#, []).unwrap();
    assert_eq!(resolve_subject(&app.contract, &app.db, "local_id:1234:999@lid").as_deref(), Some("m1"));
    seed(&app.db, "Member", "unicode", json!({"email": "ÄΣ@example.com", "enabled": true, "account": "a1"}));
    assert_eq!(resolve_subject(&app.contract, &app.db, "mailbox:äς@example.com").as_deref(), Some("unicode"));
    // A full first page of excluded identities cannot hide a later valid one.
    for id in ["before-1", "before-2", "before-3"] {
        seed(&app.db, "Member", id, json!({"email": "FIRST@EXAMPLE.COM", "enabled": true, "account": "a3"}));
    }
    assert_eq!(resolve_subject(&app.contract, &app.db, "mailbox:first@example.com").as_deref(), Some("m1"));
    seed(&app.db, "Member", "duplicate", json!({"email": "FIRST@EXAMPLE.COM", "enabled": true, "account": "a1"}));
    let ambiguous = channel(&app, "mailbox:first@example.com");
    assert!(ambiguous.external.as_ref().unwrap().subject_id.is_none());
    assert!(ids(&get(&mut app, &ambiguous, "records/Order").unwrap()).is_empty());
    let unknown = channel(&app, "mailbox:none@example.com");
    for unresolved in [&ambiguous, &unknown] {
        assert_eq!(ids(&get(&mut app, unresolved, "records/Notice").unwrap()), ["n1"]);
        assert_eq!(get(&mut app, unresolved, "records/Order/o4").unwrap_err().1, "not_found");
    }
    app.db.execute(r#"UPDATE "Member" SET data = json_set(data, '$.enabled', json('false')) WHERE id = ?1"#, params!["duplicate"]).unwrap();
    assert_eq!(resolve_subject(&app.contract, &app.db, "mailbox:first@example.com").as_deref(), Some("m1"));
}

#[test]
fn external_reads_are_scoped_and_project_each_record() {
    let mut app = fixture();
    let actor = channel(&app, "mailbox:first@example.com");
    let records = get(&mut app, &actor, "records/Order?labels=1").unwrap();
    assert_eq!(ids(&records), ["o1", "o3"]);
    assert_eq!(records["total"], 2);
    assert_eq!(records["items"][0]["extra"], "Visible detail");
    for field in ["secret", "version", "created_at", "updated_at"] {
        assert!(records["items"][0].get(field).is_none(), "{field}");
    }
    assert!(records["items"][1].get("extra").is_none());
    assert_eq!(records["_labels"]["Order"], json!({"o1": "First order", "o3": "Done order"}));
    assert_eq!(get(&mut app, &actor, "records/Order/o2").unwrap_err().1, "not_found");
    assert_eq!(get(&mut app, &actor, "records/Account/a2").unwrap_err().1, "not_found");
    assert_eq!(get(&mut app, &actor, "records/Note/note").unwrap_err().1, "not_found");
    assert!(ids(&get(&mut app, &actor, "records/Note").unwrap()).is_empty());
    assert_eq!(get(&mut app, &actor, "records/Order/o1?fields=extra").unwrap(), json!({"id":"o1", "extra":"Visible detail"}));
    assert_eq!(get(&mut app, &actor, "records/Order/o3?fields=extra").unwrap(), json!({"id":"o3"}));
    assert_eq!(get(&mut app, &actor, "records/Order?secret=Hidden").unwrap_err().1, "unknown_filter");
    assert!(ids(&get(&mut app, &actor, "records/Order?q=Conditional").unwrap()).is_empty());
    assert_eq!(ids(&get(&mut app, &actor, "search?entity=Order&q=order").unwrap()), ["o1", "o3"]);
    for q in ["Second", "Conditional", "Hidden"] {
        assert!(ids(&get(&mut app, &actor, &format!("search?entity=Order&q={q}")).unwrap()).is_empty());
    }
    let own = get(&mut app, &actor, "records/Order/o1?labels=1").unwrap();
    assert_eq!(own["_labels"]["Order"], json!({"o1": "First order"}));
    app.contract["entities"]["Order"]["label"] = json!("{title} {peer.title}");
    let labels = get(&mut app, &actor, "records/Order?labels=1").unwrap();
    assert_eq!(labels["_labels"]["Order"], json!({"o1": "First order", "o3": "Done order First order"}));
    let account = get(&mut app, &actor, "records/Account/a1").unwrap();
    assert_eq!(account, json!({"id": "a1", "name": "First account"}));
    let related = get(&mut app, &actor, "records/Account/a1/related/orders").unwrap();
    assert_eq!(ids(&related), ["o1", "o3"]);
    assert_eq!(related["total"], 2);
    assert!(related["items"][1].get("extra").is_none());
    assert_eq!(get(&mut app, &actor, "records/Account/a2/related/orders").unwrap_err().1, "not_found");
    let statement = get(&mut app, &actor, "documents/Account/a1/statement?format=json").unwrap();
    assert_eq!(statement["record"], account);
    let lines = statement["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|line| line["member"] == "m1" && line.get("secret").is_none()));
    assert!(lines.iter().find(|line| line["id"] == "o3").unwrap().get("extra").is_none());
    assert_eq!(get(&mut app, &actor, "documents/Account/a2/statement?format=json").unwrap_err().1, "not_found");

    let (_, total) = route(&mut app, &actor, "POST", "/api/v1/summarize", r#"{"entity":"Order","measures":{"amount":"sum(amount)","orders":"count()"} }"#).unwrap();
    assert_eq!(total["rows"][0]["amount"].as_f64(), Some(30.0), "{total}");
    assert_eq!(total["rows"][0]["orders"], 2, "{total}");
}

#[test]
fn external_search_uses_read_rule_fields() {
    let mut app = fixture();
    let actor = channel(&app, "mailbox:first@example.com");
    let order = &app.contract["entities"]["Order"];
    assert_eq!(search::fields_for(&app.contract, order, &actor), ["title"]);

    for i in 0..search::SCAN {
        seed(&app.db, "Order", &format!("other-{i}"), json!({
            "title": "Other order", "member": "m2", "status": "OPEN", "secret": "private-token"
        }));
    }

    let hidden = get(&mut app, &actor, "search?entity=Order&q=private-token").unwrap();
    let missing = get(&mut app, &actor, "search?entity=Order&q=absent-token").unwrap();
    assert_eq!(hidden, missing);
    assert_eq!(missing, json!({"items": [], "truncated": false}));
}

#[test]
fn external_search_excludes_conditional_fields() {
    let mut app = fixture();
    let actor = channel(&app, "mailbox:first@example.com");

    // These orders are readable through the rule that does not list `extra`.
    for i in 0..search::SCAN {
        seed(&app.db, "Order", &format!("done-{i}"), json!({
            "title": "Done order", "member": "m1", "status": "DONE", "extra": "conditional-token"
        }));
    }

    let hidden = get(&mut app, &actor, "search?entity=Order&q=conditional-token").unwrap();
    let missing = get(&mut app, &actor, "search?entity=Order&q=absent-token").unwrap();
    assert_eq!(hidden, missing);
    assert_eq!(missing, json!({"items": [], "truncated": false}));
}

#[test]
fn external_search_caps_untranslatable_reads() {
    let mut app = fixture();
    let actor = channel(&app, "mailbox:first@example.com");
    let order = &mut app.contract["entities"]["Order"];
    order["access"][0]["where"] = json!("member == user.subject && amount > 0");
    assert!(matches!(
        access::read_sql(&app.db, &app.contract, &app.contract["entities"]["Order"], &actor),
        access::AccessSql::Untranslatable
    ));

    for i in 0..search::SCAN {
        seed(&app.db, "Order", &format!("other-{i}"), json!({
            "title": "Other order", "member": "m2", "status": "OPEN", "amount": 10
        }));
    }
    // Put one readable order on each side of the scan cap.
    app.db.execute(
        r#"UPDATE "Order" SET updated_at = ?1 WHERE id = ?2"#,
        params!["2026-01-02T00:00:00.000Z", "o1"],
    ).unwrap();
    app.db.execute(
        r#"UPDATE "Order" SET updated_at = ?1 WHERE id = ?2"#,
        params!["2025-12-31T00:00:00.000Z", "o3"],
    ).unwrap();

    let result = get(&mut app, &actor, "search?entity=Order&q=order").unwrap();
    assert_eq!(result["truncated"], true);
    assert_eq!(ids(&result), ["o1"]);
    let missing = get(&mut app, &actor, "search?entity=Order&q=absent-token").unwrap();
    assert_eq!(missing, json!({"items": [], "truncated": true}));
}

#[test]
fn subject_equalities_translate_to_sql_binds() {
    let app = fixture();
    let actor = channel(&app, "mailbox:first@example.com");
    for (entity, subject) in [("Order", "m1"), ("Account", "a1")] {
        let access::AccessSql::Pred(sql, binds) = access::read_sql(&app.db, &app.contract, &app.contract["entities"][entity], &actor) else { panic!("{entity} has no SQL predicate") };
        assert!(sql.contains("?1") && !sql.contains(subject), "{sql}");
        assert!(matches!(binds.first(), Some(db::Param::Text(s)) if s == subject), "{binds:?}");
    }
    let mut no_subject = actor.clone();
    no_subject.external.as_mut().unwrap().subject_id = None;
    assert!(matches!(
        access::read_sql(&app.db, &app.contract, &app.contract["entities"]["Order"], &no_subject),
        access::AccessSql::Pred(sql, binds) if sql == "1 = 0" && binds.is_empty()
    ));
    let entities = &app.contract["entities"];
    let mut account = entities["Account"].clone();
    account["access"][0]["where"] = json!("status == user.subject.account.status");
    let predicate = access::read_sql(&app.db, &app.contract, &account, &actor);
    assert!(matches!(predicate, access::AccessSql::Pred(_, binds)
        if matches!(binds.as_slice(), [db::Param::Text(s)] if s == "OPEN")));
}

#[test]
fn external_writes_require_allowed_fields_and_readable_refs() {
    let mut app = fixture();
    let actor = channel(&app, "mailbox:first@example.com");
    let create = |app: &mut App, data: Value| route(app, &actor, "POST", "/api/v1/records/Order", &data.to_string());
    for peer in ["o2", "missing"] {
        let err = create(&mut app, json!({"title":"New order", "member":"m1", "account":"a1", "peer":peer, "status":"OPEN"})).unwrap_err();
        assert_eq!((err.0, err.1), (404, "not_found"));
    }
    let err = create(&mut app, json!({"title":"New order", "member":"m2", "account":"a1", "status":"OPEN"})).unwrap_err();
    assert_eq!((err.0, err.1), (404, "not_found"));
    assert_eq!(create(&mut app, json!({"member":"m1", "status":"OPEN", "secret":"private"})).unwrap_err().1, "field_not_allowed");
    let (status, order) = create(&mut app, json!({"title":"New order", "member":"m1", "account":"a1", "peer":"o1", "status":"OPEN"})).unwrap();
    assert_eq!(status, 201);
    assert_eq!(order["peer"], "o1");
    let path = format!("/api/v1/records/Order/{}", order["id"].as_str().unwrap());
    assert_eq!(route(&mut app, &actor, "PATCH", &path, r#"{"extra":"Can read only"}"#).unwrap_err().1, "field_not_allowed");
    assert_eq!(route(&mut app, &actor, "PATCH", &path, r#"{"peer":"o2"}"#).unwrap_err().1, "not_found");
    assert_eq!(route(&mut app, &actor, "PATCH", &path, r#"{"title":"Revised"}"#).unwrap().1["title"], "Revised");
}

#[test]
fn existing_internal_principals_keep_their_access() {
    let mut app = fixture();
    let staff = Actor { via: Via::Screen, roles: vec!["staff".into()], all_data: false, scope: Scope::Use, ..auth::dev_actor() };
    let agent = Actor { via: Via::Mcp, roles: vec!["ai_agent".into()], ..staff.clone() };
    let automation = automations::actor("maintain", &json!({"run_as": "worker"}));
    for actor in [&staff, &agent, &automation] {
        assert_eq!(get(&mut app, actor, "records/Order/o1").unwrap()["secret"], "Hidden detail");
        assert_eq!(get(&mut app, actor, "records/Order").unwrap()["total"], 4);
        assert_eq!(get(&mut app, actor, "records/Note/note").unwrap()["id"], "note");
        assert!(access::user_binding(&app.contract, actor)["subject"].is_null());
    }
    assert_eq!(get(&mut app, &staff, "records/Account/a1").unwrap()["order_total"].as_f64(), Some(630.0));
    assert_eq!(get(&mut app, &Actor { via: Via::Screen, ..agent }, "records/Order/o1").unwrap_err().1, "not_found");
    let legacy_assignment = Actor { roles: vec!["subscriber".into()], ..staff };
    assert_eq!(get(&mut app, &legacy_assignment, "records/Notice/n1").unwrap_err().1, "not_found");
    assert_eq!(roles_from(&app.contract, json!({"roles":["subscriber"]}).as_object().unwrap()).unwrap_err().1, "invalid_role");
    let mut mixed = channel(&app, "mailbox:first@example.com");
    mixed.roles.push("staff".into());
    mixed.all_data = true;
    assert_eq!(get(&mut app, &mixed, "records/Order/o1").unwrap_err().1, "not_found");
}

#[test]
fn contract_checks_external_configuration_and_rules() {
    let cases = [
        ("/external/subject_entity", json!("Missing"), "external.subject_entity"),
        ("/external/identities/mailbox", json!("missing"), "external.identities.mailbox"),
        ("/external/identities/mailbox/match", json!("fuzzy"), "must be exact, lower, phone or lid"),
        ("/external/access_flag", json!("missing"), "external.access_flag"),
        ("/external/access_flag", json!("name"), "bool field"),
        ("/external/exclude_where", json!("account.status =="), "does not parse"),
        ("/external/exclude_where", json!("account.missing == 'CLOSED'"), "does not resolve"),
        ("/external/exclude_where", json!("user.name == 'CLOSED'"), "does not resolve"),
        ("/entities/Member/access/0/fields", Value::Null, "requires a `fields` list"),
        ("/entities/Member/access/0/fields", json!(["missing"]), "is not a field of Member"),
        ("/entities/Member/access/0/where", json!("name == 'user.subject'"), "referencing `user.subject`"),
        ("/entities/Member/access/0/roles", json!(["staff", "subscriber"]), "cannot mix external and internal"),
        ("/entities/Member/access/0/where", json!("name == user.subject.missing"), "does not resolve to a stored field"),
    ];
    let source = changes::parse_and_check(CONTRACT).unwrap();
    let errors = |contract: &Value| changes::parse_and_check(&serde_yaml::to_string(contract).unwrap()).unwrap_err().join("\n");
    for (path, value, expected) in cases {
        let mut contract = source.clone();
        *contract.pointer_mut(path).unwrap() = value;
        let errors = errors(&contract);
        assert!(errors.contains(expected), "{path}: {errors}");
    }
    let mut contract = source.clone();
    contract.as_object_mut().unwrap().remove("external");
    assert!(errors(&contract).contains("requires the `external` section"));
    for action in ["create", "update", "all"] {
        let mut contract = source.clone();
        contract["entities"]["Member"]["access"][0]["allow"] = json!([action]);
        contract["entities"]["Member"]["access"][0]["fields"] = json!(["enabled"]);
        assert!(errors(&contract).contains("cannot write the `external.access_flag` field"));
    }
}

const VIEW_DEFS: &str = r#"
views:
  notes: {on: Note, measures: {n: 'count()'}}
  by_secret: {on: Order, group_by: [secret], measures: {n: 'count()'}}
  filtered: {on: Order, filters: [secret], measures: {n: 'count()'}}
  measured: {on: Order, layout: number, measures: {n: "count(secret == 'Hidden detail')"}}
  sorted:
    on: Order
    group_by: [status]
    sort: private_count
    measures: {n: 'count()', private_count: "count(secret == 'Hidden detail')"}
  restricted: {on: Order, where: "secret == 'Hidden detail'", measures: {n: 'count()'}}
  orders: {on: Order, measures: {n: 'count()', total: 'sum(amount)'}}
  by_status: {on: Order, group_by: [status], measures: {n: 'count()', total: 'sum(amount)'}}
  private_only: {on: Order, group_by: [status], measures: {private: "count(extra == 'Visible detail')"}}
  private_board:
    layout: dashboard
    tiles: [{view: private_only, label: Concealed}]
  conditional: {on: Order, where: "extra == 'Visible detail'", measures: {n: 'count()'}}
  details: {on: Order, group_by: [extra], measures: {n: 'count()'}}
  matching: {on: Order, filters: [extra], measures: {n: 'count()'}}
  peers: {on: Order, group_by: [peer], measures: {n: 'count()'}}
  accounts: {on: Order, group_by: [account], measures: {n: 'count()'}}
  account_status: {on: Order, group_by: [account.status], measures: {n: 'count()'}}
  names: {on: Order, group_by: [account.name], measures: {n: 'count()'}}
  titles: {on: Order, group_by: [peer.title], measures: {n: 'count()'}}
  peer_details: {on: Order, group_by: [peer.extra], measures: {n: 'count()'}}
  mixed:
    layout: dashboard
    filters: [secret]
    tiles:
      - {view: orders}
      - {view: filtered, label: Classified}
      - {view: private_only, label: Concealed}
  withheld:
    layout: dashboard
    tiles: [{view: filtered, label: Classified}]
"#;

fn view_fixture() -> (App, Actor) {
    let mut app = fixture();
    app.contract = changes::parse_and_check(&format!("{CONTRACT}{VIEW_DEFS}")).unwrap();
    let actor = channel(&app, "mailbox:first@example.com");
    (app, actor)
}

fn run_view(app: &App, actor: &Actor, name: &str, args: Value) -> Result<Value, ApiErr> {
    views::run(&app.db, &app.contract, actor, name, &args)
}

#[test]
fn external_view_discovery_and_dashboards_conceal_unreadable_inputs() {
    let (app, actor) = view_fixture();
    let list = views::list(&app.contract, &actor);
    let served = access::contract_for(&app.contract, &actor);
    let run = |name: &str| run_view(&app, &actor, name, json!({}));
    let absent = run("absent").unwrap_err();
    assert_eq!((absent.0, absent.1), (404, "not_found"));
    for name in [
        "notes", "by_secret", "filtered", "measured", "sorted", "restricted", "account_status", "withheld",
        "details", "matching", "conditional", "peer_details", "private_only", "private_board",
    ] {
        assert!(!list.iter().any(|v| v["name"] == name), "{name}");
        assert_eq!(run(name).unwrap_err(), absent, "{name}");
        assert!(served["views"].get(name).is_none(), "{name}");
    }
    for (name, args) in [
        ("private_only", json!({"group":{"status":"OPEN"}})),
        ("details", json!({"group":{"extra":"Conditional detail"}})),
        ("matching", json!({"extra":"Conditional detail"})),
        ("peer_details", json!({"group":{"peer.extra":"Visible detail"}})),
    ] {
        let error = |view: &str| run_view(&app, &actor, view, args.clone()).unwrap_err();
        assert_eq!(error(name), error("absent"), "{name}");
    }
    let board = run("mixed").unwrap();
    let item = list.iter().find(|v| v["name"] == "mixed").unwrap();
    for answer in [item, &served["views"]["mixed"], &board] {
        assert_eq!(answer["tiles"].as_array().unwrap().len(), 1);
        assert_eq!(answer["tiles"][0]["view"], "orders");
        for word in ["\"filtered\"", "Classified", "private_only", "Concealed", "secret", "\"error\""] {
            assert!(!answer.to_string().contains(word), "{answer}");
        }
    }
    assert_eq!(board["tiles"][0]["result"]["records"], 2);
    let refused = |args| run_view(&app, &actor, "mixed", args).unwrap_err();
    let hidden = refused(json!({"secret":"x"}));
    let unknown = refused(json!({"missing":"x"}));
    assert_eq!((hidden.0, hidden.1, hidden.2.replace("secret", "missing"), hidden.3), unknown);
}

#[test]
fn external_view_rows_and_drills_match_projected_orders() {
    let (app, actor) = view_fixture();
    let list = |query: &str| {
        listing::list(&app.db, &app.contract, &actor, "Order", &app.contract["entities"]["Order"], query).unwrap()
    };
    let orders = list("");
    assert_eq!(ids(&orders), ["o1", "o3"]);
    let check = |row: &Value, listed: &Value| {
        let items = listed["items"].as_array().unwrap();
        let total: f64 = items.iter().map(|item| item["amount"].as_f64().unwrap()).sum();
        assert_eq!(row["n"], listed["total"]);
        assert_eq!(row["total"].as_f64(), Some(total));
    };
    let out = run_view(&app, &actor, "orders", json!({})).unwrap();
    assert_eq!(out["records"], orders["total"]);
    assert_eq!(out["rows"].as_array().unwrap().len(), 1);
    check(&out["rows"][0], &orders);
    assert_eq!(out["rows"][0]["n"], 2);
    assert_eq!(out["rows"][0]["total"].as_f64(), Some(30.0));
    let all = run_view(&app, &actor, "orders", json!({"group":{}})).unwrap();
    assert_eq!(all["records"], json!(ids(&orders)));

    let grouped = run_view(&app, &actor, "by_status", json!({})).unwrap();
    let spec = json!({"entity":"Order","group_by":["status"],"measures":{"n":"count()","total":"sum(amount)"}});
    let summary = views::summarize(&app.db, &app.contract, &actor, &spec).unwrap();
    for answer in [&out, &all, &grouped, &summary] {
        for hidden in ["o2", "o4", "Conditional detail"] {
            assert!(!answer.to_string().contains(hidden), "{answer}");
        }
    }
    for answer in [&grouped, &summary] {
        assert_eq!(answer["records"], orders["total"]);
        assert_eq!(answer["rows"].as_array().unwrap().len(), 2);
    }
    for item in orders["items"].as_array().unwrap() {
        let status = &item["status"];
        let drill = run_view(&app, &actor, "by_status", json!({"group":{"status":status}})).unwrap();
        assert_eq!(drill["records"], json!([item["id"]]));
        let matching = list(&format!("status={}", status.as_str().unwrap()));
        assert_eq!(drill["records"], json!(ids(&matching)));
        for answer in [&grouped, &summary] {
            let row = answer["rows"].as_array().unwrap().iter().find(|r| r["status"] == *status).unwrap();
            check(row, &matching);
        }
        let row = summary["rows"].as_array().unwrap().iter().find(|r| r["status"] == *status).unwrap();
        let filter = row["list_filter"].as_str().unwrap();
        assert!(!filter.contains("Conditional"));
        assert_eq!(ids(&list(filter)), ids(&matching));
    }
}

#[test]
fn external_view_measures_use_only_granted_values() {
    let (mut app, actor) = view_fixture();
    let contract = CONTRACT.replace("extra: { type: text, searchable: true }", "extra: { type: number }");
    app.contract = changes::parse_and_check(&format!(r#"{contract}
views:
  amounts:
    on: Order
    measures:
      n: "count()"
      positive: "count(extra > 0)"
      total: "sum(extra)"
      low: "min(extra)"
      high: "max(extra)"
  by_state:
    on: Order
    layout: bar
    group_by: [status]
    measures: {{n: "count()", positive: "count(extra > 0)"}}
    chart: {{show: [positive, n]}}
  overview:
    layout: dashboard
    tiles: [{{view: amounts}}, {{view: by_state}}]
"#)).unwrap();
    app.db.execute(r#"UPDATE "Order" SET data = json_set(data, '$.extra', CASE id WHEN 'o1' THEN 7 ELSE 987654 END)"#, []).unwrap();
    let list = get(&mut app, &actor, "records/Order").unwrap();
    assert_eq!(list["items"][0]["extra"], 7);
    assert!(list["items"][1].get("extra").is_none());
    let out = run_view(&app, &actor, "amounts", json!({})).unwrap();
    assert_eq!(out["rows"], json!([{"n":2,"n_empty":0}]));
    let chart = run_view(&app, &actor, "by_state", json!({})).unwrap();
    assert_eq!(chart["rows"].as_array().unwrap().len(), 2);
    assert!(chart["rows"].as_array().unwrap().iter().all(|row| row["n"] == 1));
    let board = run_view(&app, &actor, "overview", json!({})).unwrap();
    let listed = views::list(&app.contract, &actor);
    let served = access::contract_for(&app.contract, &actor);
    let clean = |answer: &Value| {
        let text = answer.to_string();
        for forbidden in ["extra", "987654", "987661", "hidden"] {
            assert!(!text.contains(forbidden), "{answer}");
        }
        for name in ["positive", "total", "low", "high"] {
            assert!(!text.contains(&format!("\"{name}\"")), "{answer}");
            assert!(!text.contains(&format!("\"{name}_empty\"")), "{answer}");
        }
    };
    clean(&board);
    assert_eq!(board["tiles"].as_array().unwrap().len(), 2);
    for (name, result) in [("amounts", &out), ("by_state", &chart)] {
        let item = listed.iter().find(|v| v["name"] == name).unwrap();
        let definition = &served["views"][name];
        let tile = board["tiles"].as_array().unwrap().iter().find(|t| t["view"] == name).unwrap();
        assert_eq!(definition["measures"], json!({"n":"count()"}));
        clean(definition);
        for answer in [result, item, &tile["result"]] {
            clean(answer);
            let measures = answer["measures"].as_array().unwrap();
            assert_eq!(measures.len(), 1);
            assert_eq!(measures[0]["name"], "n");
            assert_eq!(measures[0]["of"], "count()");
            if name == "amounts" {
                assert_eq!(measures[0], json!({"name":"n","of":"count()"}));
            } else {
                assert_eq!(answer["chart"]["show"], json!(["n"]));
            }
        }
        assert_eq!(tile["result"]["rows"], result["rows"]);
    }
}

#[test]
fn external_view_link_groups_respect_target_access_and_field_grants() {
    let (app, actor) = view_fixture();
    seed(&app.db, "Order", "o5", json!({"member":"m1","status":"OPEN","peer":"o3","account":"a2","title":"Another order"}));
    for (view, field, permitted) in [
        ("peers", "peer_label", "First order"), ("accounts", "account_label", "First account"),
        ("titles", "peer.title", "First order"), ("names", "account.name", "First account"),
    ] {
        let out = run_view(&app, &actor, view, json!({})).unwrap();
        assert!(out["rows"].as_array().unwrap().iter().any(|row| row[field] == permitted), "{out}");
        for text in ["Second order", "Second account", "Conditional detail", "Hidden detail"] {
            assert!(!out.to_string().contains(text), "{out}");
        }
        if field.contains('.') {
            assert!(out["rows"].as_array().unwrap().iter().any(|row| row[field].is_null()), "{out}");
        }
    }
}

#[test]
fn external_summaries_treat_hidden_fields_as_missing() {
    let (app, actor) = view_fixture();
    for (field, mut spec) in [
        ("extra", json!({"group_by":["extra"]})),
        ("extra", json!({"filters":[{"field":"extra","op":"eq","value":"Conditional detail"}]})),
        ("extra", json!({"measures":{"total":"sum(extra)"}})),
        ("secret", json!({"group_by":["secret"]})),
        ("status", json!({"group_by":["account.status"]})),
        ("secret", json!({"filters":[{"field":"secret","op":"eq","value":"x"}]})),
        ("secret", json!({"measures":{"total":"sum(secret)"}})),
    ] {
        spec["entity"] = json!("Order");
        if spec.get("measures").is_none() { spec["measures"] = json!({"n":"count()"}); }
        let other: Value = serde_json::from_str(&spec.to_string().replace(field, "missing")).unwrap();
        let error = |input: &Value| views::summarize(&app.db, &app.contract, &actor, input).unwrap_err();
        let hidden = error(&spec);
        let unknown = error(&other);
        assert_eq!(json!(hidden).to_string().replace(field, "missing"), json!(unknown).to_string());
    }
}

#[test]
fn external_view_scan_matches_one_batch() {
    let (app, actor) = view_fixture();
    let run = || run_view(&app, &actor, "orders", json!({})).unwrap()["rows"].clone();
    let expected = run();
    assert_eq!(expected[0]["n"], 2);

    #[cfg(feature = "test-hooks")]
    {
        listing::set_scan_batch(1);
        let batched = run();
        listing::set_scan_batch(2_000);
        assert_eq!(batched, expected);
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        for i in 0..2_000 {
            seed(&app.db, "Order", &format!("o2-other-{i}"), json!({"member":"m2","status":"OPEN","amount":999}));
        }
        assert_eq!(run(), expected);
    }
}

#[test]
fn external_tools_exclude_views_and_workspace() {
    let (mut app, actor) = view_fixture();
    let allowed = mcp::EXTERNAL_TOOLS.map(String::from);
    let mut rpc = |method: &str, params: Value| mcp::handle_message(&mut app, &actor, &json!({
        "jsonrpc":"2.0", "id":1, "method":method, "params":params
    }), None, Some(&allowed), None).1.unwrap();
    let listed = rpc("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "get_record"));
    for name in ["run_view", "list_views", "summarize", "open_workspace", "show_card"] {
        assert!(!tools.iter().any(|t| t["name"] == name));
        let reply = rpc("tools/call", json!({"name":name,"arguments":{}}));
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(reply["error"]["message"], format!("unknown tool `{name}`"));
    }
}
