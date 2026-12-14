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
        ("m1", "a1", "First@Example.com", " +12025550101 ", true),
        ("m2", "a2", "second@example.com", "+12025550102", true),
        ("disabled", "a1", "first@example.com", "+12025550101", false),
        ("closed", "a3", "first@example.com", "+12025550101", true),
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
    for subject in ["mailbox:first@example.com", "mailbox:FIRST@example.COM", "dialing:1 (202) 555-0101"] {
        assert_eq!(resolve_subject(&app.contract, &app.db, subject).as_deref(), Some("m1"));
    }
    for subject in ["mailbox:first@exampl", "dialing:+12025550103", "phone:+12025550101", "mailbox:"] {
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
    let staff = Actor { external: None, via: Via::Screen, roles: vec!["staff".into()], all_data: false, scope: Scope::Use, ..auth::dev_actor() };
    let agent = Actor { external: None, via: Via::Mcp, roles: vec!["ai_agent".into()], ..staff.clone() };
    let automation = automations::actor("maintain", &json!({"run_as": "worker"}));
    for actor in [&staff, &agent, &automation] {
        assert_eq!(get(&mut app, actor, "records/Order/o1").unwrap()["secret"], "Hidden detail");
        assert_eq!(get(&mut app, actor, "records/Order").unwrap()["total"], 4);
        assert_eq!(get(&mut app, actor, "records/Note/note").unwrap()["id"], "note");
        assert!(access::user_binding(&app.contract, actor)["subject"].is_null());
    }
    assert_eq!(get(&mut app, &staff, "records/Account/a1").unwrap()["order_total"].as_f64(), Some(630.0));
    assert_eq!(get(&mut app, &Actor { external: None, via: Via::Screen, ..agent }, "records/Order/o1").unwrap_err().1, "not_found");
    let legacy_assignment = Actor { external: None, roles: vec!["subscriber".into()], ..staff };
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
