use super::*;
use crate::auth::Via;
use crate::db::{test_sqlite::Sqlite, Db};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

const CONTRACT: &str = r#"
roles:
  clerk: {}
  lead: { inherits: [clerk] }
  reviewer: {}
  auditor: {}
  system: {}
entities:
  Account:
    fields:
      name: { type: text }
    computed:
      order_value: { type: number, rollup: { entity: Order, via: account, op: sum, field: amount } }
  Order:
    label: detail
    history: true
    fields:
      title: { type: text }
      account: { type: ref, entity: Account }
      assignee: { type: text }
      detail: { type: text, searchable: true }
      amount: { type: number, default: 7 }
      attachment: { type: file, multiple: true }
      approval_note: { type: text }
      approved_at: { type: datetime }
      status: { type: text, default: draft }
      accounting: { type: text, read: [auditor] }
    lifecycle:
      field: status
      initial: draft
      states: [draft, approved]
      transitions:
        - name: approve
          from: [draft]
          to: approved
          set: { approved_at: now }
          creates:
            - entity: MoveNote
              data: { text: "'Approved by move'" }
    access:
      - { roles: [clerk], allow: [read, create, update], fields: [title, account] }
      - { roles: [clerk], allow: [read, create, update], fields: [approval_note] }
      - { roles: [clerk], allow: [read, create, update], where: "assignee == user.name" }
      - { roles: [reviewer], allow: [read], fields: [amount] }
      - { roles: [auditor, system], allow: [all] }
    documents:
      sheet:
        template: '<p>{{ record.title }}</p>'
  MoveNote:
    fields:
      text: { type: text }
    access:
      - { roles: [clerk], allow: [read] }
      - { roles: [clerk], allow: [create], fields: [] }
  Shipment:
    fields:
      order: { type: ref, entity: Order }
    computed:
      order_title: { type: text, expr: "order.title" }
      order_detail: { type: text, expr: "order.detail" }
exports:
  orders:
    entity: Order
    format: csv
    columns: [{ field: title }, { field: detail }, { field: amount }]
  shipments:
    entity: Shipment
    format: csv
    columns: [{ field: order.detail }]
views:
  orders:
    on: Order
    measures: { orders: "count()", total: "sum(amount)" }
"#;

#[derive(Default)]
struct MemoryFiles(RefCell<BTreeMap<String, Vec<u8>>>);

impl files::FileStore for MemoryFiles {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        self.0.borrow_mut().insert(id.to_owned(), bytes.to_vec());
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.borrow().get(id).cloned())
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        self.0.borrow_mut().remove(id);
        Ok(())
    }
}

fn actor(roles: &[&str]) -> Actor {
    Actor {
        name: "lee".into(), roles: roles.iter().map(|r| (*r).into()).collect(),
        all_data: false, scope: Scope::Use, via: Via::Screen, ..auth::dev_actor()
    }
}

fn call(app: &mut App, actor: &Actor, method: &str, path: &str, data: Value) -> Result<Value, ApiErr> {
    route(app, actor, method, &format!("/api/v1/{path}"), &data.to_string()).map(|(_, value)| value)
}

fn get(app: &mut App, actor: &Actor, path: &str) -> Value {
    call(app, actor, "GET", path, Value::Null).unwrap()
}

fn create(app: &mut App, actor: &Actor, entity: &str, data: Value) -> Value {
    call(app, actor, "POST", &format!("records/{entity}"), data).unwrap()
}

fn id(row: &Value) -> &str {
    row["id"].as_str().unwrap()
}

fn ids(out: &Value) -> Vec<&str> {
    out["items"].as_array().unwrap().iter().map(id).collect()
}

fn kept_document_app(limited: bool) -> App {
    let mut contract: Value = serde_yaml::from_str(r#"
roles:
  admin: {}
  staff: {}
  owner: {}
  limited: {}
entities:
  Paper:
    fields:
      title: { type: text }
      private_note: { type: text, read: [admin] }
      stage: { type: text, default: Draft }
    lifecycle:
      field: stage
      initial: Draft
      states: [Draft, Issued]
      transitions: [{ name: issue, from: [Draft], to: Issued }]
    access:
      - { roles: [admin, owner], allow: [all] }
      - { roles: [staff], allow: [read] }
    documents:
      sheet: { template: '<p>{{ record.title }} {{ record.private_note }}</p>', freeze_on: issue }
"#).unwrap();
    if limited {
        contract["entities"]["Paper"]["access"].as_array_mut().unwrap().extend([
            json!({"roles": ["staff"], "allow": ["read"], "fields": ["title"]}),
            json!({"roles": ["limited", "owner"], "allow": ["read"], "fields": ["title"]}),
        ]);
    }
    let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None }
}

fn import_sparse_document(app: &App, record: &Value) {
    documents::keep_import(&app.db, &app.contract, None, "Paper", id(record), documents::Import {
        doc: "sheet".into(),
        html: Some(b"<p>Private note</p>".to_vec()),
        data: Some(json!({"record": {"id": record["id"], "title": record["title"]}, "lines": []})),
        hidden: Some(json!({"record": [], "lines": []})),
        ..Default::default()
    }, false, &mut Vec::new()).unwrap();
}

fn assert_sparse_import_is_refused(limited: bool) {
    let mut app = kept_document_app(limited);
    let paper = create(&mut app, &actor(&["admin"]), "Paper", json!({"title": "Paper", "private_note": "Private note"}));
    import_sparse_document(&app, &paper);
    let reader = actor(&["staff"]);
    let path = format!("documents/Paper/{}/sheet?version=1&format=json", id(&paper));
    let opened = call(&mut app, &reader, "GET", &path, Value::Null);
    assert!(matches!(opened, Err((403, "not_allowed", _, _))), "{opened:?}");
    assert!(documents::newest_kept(&app, "Paper", id(&paper), Some(&reader), true).is_err());
    assert!(documents::newest_kept(&app, "Paper", id(&paper), Some(&reader), false).is_err());
}

#[test]
fn sparse_import_is_refused_without_limited_rules() {
    assert_sparse_import_is_refused(false);
}

#[test]
fn sparse_import_is_refused_with_limited_rules() {
    assert_sparse_import_is_refused(true);
}

#[test]
fn an_unconditional_attachment_refuses_a_sparse_import() {
    let mut app = kept_document_app(false);
    let paper = create(&mut app, &actor(&["admin"]), "Paper", json!({"title": "Paper", "private_note": "Private note"}));
    import_sparse_document(&app, &paper);
    assert!(documents::newest_kept(&app, "Paper", id(&paper), Some(&actor(&["staff"])), false).is_err());
}

#[test]
fn a_full_rule_opens_an_engine_copy_and_a_limited_rule_cannot() {
    let mut app = kept_document_app(true);
    let owner = actor(&["owner"]);
    let paper = create(&mut app, &owner, "Paper", json!({"title": "Paper"}));
    let record = format!("records/Paper/{}", id(&paper));
    call(&mut app, &owner, "PATCH", &record, json!({"stage": "Issued"})).unwrap();
    let path = format!("documents/Paper/{}/sheet?version=1&format=json", id(&paper));
    let opened = get(&mut app, &owner, &path);
    assert_eq!(opened["record"]["stage"], "Issued");
    let limited = call(&mut app, &actor(&["limited"]), "GET", &path, Value::Null);
    assert!(matches!(limited, Err((403, "not_allowed", _, _))), "{limited:?}");
}

#[test]
fn deleted_document_lines_require_saved_rule_inputs() {
    for limited in [false, true] {
        let mut app = kept_document_app(false);
        let mut line_def = json!({
            "fields": {
                "paper": {"type": "ref", "entity": "Paper", "part_of": true},
                "title": {"type": "text"},
                "kind": {"type": "enum", "values": ["PUBLIC", "PRIVATE"]},
            },
            "access": [
                {"roles": ["admin"], "allow": ["all"]},
                {"roles": ["staff"], "allow": ["read"], "where": "kind != 'PRIVATE'"},
                {"roles": ["owner"], "allow": ["read"], "where": "paper.title == user.name"},
            ],
        });
        if limited {
            line_def["access"].as_array_mut().unwrap().push(json!({
                "roles": ["staff"], "allow": ["read"], "where": "kind == 'PUBLIC'", "fields": ["paper", "title", "kind"],
            }));
        }
        app.contract["entities"]["Paper"]["fields"]["private_note"].as_object_mut().unwrap().remove("read");
        app.contract["entities"]["Paper"]["documents"]["sheet"]["lines"] = json!({"entity": "PaperLine", "via": "paper"});
        app.contract["entities"]["PaperLine"] = line_def;
        app.contract = changes::parse_and_check(&serde_yaml::to_string(&app.contract).unwrap()).unwrap();
        ensure_tables(&app.db, &app.contract).unwrap();

        let admin = auth::dev_actor();
        let staff = actor(&["staff"]);
        let owner = actor(&["staff", "owner"]);
        let paper = create(&mut app, &admin, "Paper", json!({"title": "lee"}));
        let line = create(&mut app, &admin, "PaperLine", json!({"paper": id(&paper), "title": "Included", "kind": "PUBLIC"}));
        call(&mut app, &admin, "PATCH", &format!("records/Paper/{}", id(&paper)), json!({"stage": "Issued"})).unwrap();
        let path = format!("documents/Paper/{}/sheet?version=1&format=json", id(&paper));
        if limited {
            app.db.execute("UPDATE _documents SET hidden = json_remove(hidden, '$.coverage'), origin = 'import'", params![]).unwrap();
            assert_eq!(get(&mut app, &staff, &path)["lines"][0]["kind"], "PUBLIC");
            let unlisted = create(&mut app, &admin, "PaperLine", json!({"paper": id(&paper), "title": "Unlisted", "kind": "PRIVATE"}));
            let opened = call(&mut app, &staff, "GET", &path, Value::Null);
            assert!(matches!(opened, Err((403, "not_allowed", _, _))), "unlisted private line: {opened:?}");
            call(&mut app, &admin, "DELETE", &format!("records/PaperLine/{}", id(&unlisted)), Value::Null).unwrap();
        }
        call(&mut app, &admin, "DELETE", &format!("records/PaperLine/{}", id(&line)), Value::Null).unwrap();
        assert_eq!(get(&mut app, &staff, &path)["lines"][0]["kind"], "PUBLIC");

        app.db.execute("UPDATE _documents SET hidden = json_set(hidden, '$.lines', json('[\"kind\"]'))", params![]).unwrap();
        let opened = call(&mut app, &staff, "GET", &path, Value::Null);
        assert!(matches!(opened, Err((403, "not_allowed", _, _))), "hidden kind, limited={limited}: {opened:?}");
        app.db.execute("UPDATE _documents SET hidden = json_set(hidden, '$.lines', json('[]')), data = json_remove(data, '$.lines[0].kind', '$.lines[0].paper')", params![]).unwrap();
        let opened = call(&mut app, &staff, "GET", &path, Value::Null);
        assert!(matches!(opened, Err((403, "not_allowed", _, _))), "missing kind, limited={limited}: {opened:?}");
        assert_eq!(get(&mut app, &owner, &path)["lines"][0]["title"], "Included");
    }
}

#[test]
fn kept_documents_require_static_line_exclusions_even_without_lines() {
    let mut app = kept_document_app(false);
    app.contract["entities"]["Paper"]["fields"]["private_note"].as_object_mut().unwrap().remove("read");
    app.contract["entities"]["Paper"]["documents"]["sheet"]["lines"] = json!({"entity": "PaperLine", "via": "paper"});
    app.contract["entities"]["PaperLine"] = json!({
        "fields": {
            "paper": {"type": "ref", "entity": "Paper", "part_of": true},
            "private_note": {"type": "text", "read": ["admin"]},
        },
        "access": [
            {"roles": ["admin"], "allow": ["all"]},
            {"roles": ["staff"], "allow": ["read"], "fields": ["paper", "private_note"]},
        ],
    });
    app.contract = changes::parse_and_check(&serde_yaml::to_string(&app.contract).unwrap()).unwrap();
    ensure_tables(&app.db, &app.contract).unwrap();

    let admin = auth::dev_actor();
    let staff = actor(&["staff"]);
    let paper = create(&mut app, &admin, "Paper", json!({"title": "Paper"}));
    let paper_id = id(&paper);
    let line = create(&mut app, &admin, "PaperLine", json!({"paper": paper_id, "private_note": "Private note"}));
    import_sparse_document(&app, &paper);
    call(&mut app, &admin, "DELETE", &format!("records/PaperLine/{}", id(&line)), Value::Null).unwrap();

    let path = format!("documents/Paper/{paper_id}/sheet?format=json");
    let imported = call(&mut app, &staff, "GET", &format!("{path}&version=1"), Value::Null);
    assert!(matches!(imported, Err((403, "not_allowed", _, _))), "imported copy: {imported:?}");

    call(&mut app, &admin, "PATCH", &format!("records/Paper/{paper_id}"), json!({"stage": "Issued"})).unwrap();
    let issued = call(&mut app, &staff, "GET", &format!("{path}&version=2"), Value::Null);
    assert!(matches!(issued, Err((403, "not_allowed", _, _))), "engine-issued copy: {issued:?}");
}

struct Fixture {
    app: App,
    account: Value,
    own: Value,
    other: Value,
    shipment: Value,
}

fn fixture() -> Fixture {
    let contract = changes::parse_and_check(CONTRACT).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    let mut app = App {
        db, contract, contract_path: String::new(), throttle: users::Throttle::default(),
        files: Some(Rc::new(MemoryFiles::default())),
    };
    let admin = auth::dev_actor();
    let account = create(&mut app, &admin, "Account", json!({"name": "Sample Account"}));
    let mut order = |title, assignee, detail, amount| {
        let file = files::upload(&app, &admin, "invoice.txt", "text/plain", b"invoice").unwrap();
        create(&mut app, &admin, "Order", json!({
            "title": title, "account": account["id"], "assignee": assignee,
            "detail": detail, "amount": amount, "attachment": [file["id"]],
            "approval_note": "Pending", "accounting": "Account 1",
        }))
    };
    let own = order("First order", "lee", "Visible sapphire", 20);
    let other = order("Second order", "kim", "Hidden ruby", 1);
    let shipment = create(&mut app, &admin, "Shipment", json!({"order": other["id"]}));
    Fixture { app, account, own, other, shipment }
}

#[test]
fn lists_reads_filters_sorts_and_search_use_each_records_field_grants() {
    let Fixture { mut app, own, other, .. } = fixture();
    let clerk = actor(&["clerk"]);
    let list = get(&mut app, &clerk, "records/Order?sort=amount");
    assert_eq!(ids(&list), [id(&own), id(&other)]);
    assert_eq!(list["items"][0]["detail"], own["detail"]);
    let limited = get(&mut app, &clerk, &format!("records/Order/{}", id(&other)));
    assert_eq!(list["items"][1], limited);
    for field in META.into_iter().chain(["title", "account", "approval_note"]) {
        assert_eq!(limited.get(field), other.get(field), "{field}");
        assert!(limited.get(field).is_some(), "{field}");
    }
    for field in ["detail", "amount", "accounting", "attachment", "assignee", "status"] {
        assert!(limited.get(field).is_none(), "{field}: {limited}");
    }
    assert_eq!(ids(&get(&mut app, &clerk, "records/Order?amount.from=2")), [id(&own)]);
    assert!(ids(&get(&mut app, &clerk, "records/Order?amount=1")).is_empty());
    assert!(ids(&get(&mut app, &clerk, "records/Order?detail=")).is_empty());
    assert_eq!(ids(&get(&mut app, &clerk, "records/Order?q=sapphire")), [id(&own)]);
    assert!(ids(&get(&mut app, &clerk, "records/Order?q=ruby")).is_empty());
    for mode in ["text", "words"] {
        assert_eq!(ids(&get(&mut app, &clerk, &format!("search?entity=Order&q=sapphire&match={mode}"))), [id(&own)]);
        assert!(ids(&get(&mut app, &clerk, &format!("search?entity=Order&q=ruby&match={mode}"))).is_empty());
    }
    let inherited = get(&mut app, &actor(&["lead"]), "records/Order?sort=amount");
    assert_eq!(inherited, list);
    let both = get(&mut app, &actor(&["lead", "reviewer"]), &format!("records/Order/{}", id(&other)));
    assert_eq!(both["amount"], other["amount"]);
    assert!(both.get("detail").is_none());
    for unrestricted in [actor(&["auditor"]), auth::dev_actor()] {
        let all = get(&mut app, &unrestricted, "records/Order?sort=amount");
        assert_eq!(ids(&all), [id(&other), id(&own)]);
        assert_eq!(all["items"][0]["detail"], other["detail"]);
    }
}

#[test]
fn reports_exports_links_history_and_files_use_visible_values() {
    let Fixture { mut app, account, own, other, shipment } = fixture();
    let clerk = actor(&["clerk"]);
    let auditor = actor(&["auditor"]);
    let account_path = format!("records/Account/{}", id(&account));
    assert!(get(&mut app, &clerk, &account_path).get("order_value").is_none());
    assert_eq!(get(&mut app, &auditor, &account_path)["order_value"].as_f64(), Some(21.0));
    let view = get(&mut app, &clerk, "views/orders");
    assert_eq!(view["rows"][0]["orders"], 2);
    let group = call(&mut app, &clerk, "POST", "summarize", json!({"entity": "Order", "group_by": ["amount"]}));
    assert!(matches!(group, Err((400, "unknown_filter", _, _))));
    assert!(view["rows"][0].get("total").is_none());
    let report = call(&mut app, &clerk, "POST", "exports/orders", json!({})).unwrap();
    let csv = report["content"].as_str().unwrap();
    assert!(csv.contains("Visible sapphire"), "{csv}");
    assert!(!csv.contains("Hidden ruby"), "{csv}");
    let linked = call(&mut app, &clerk, "POST", "exports/shipments", json!({})).unwrap();
    assert!(!linked["content"].as_str().unwrap().contains("Hidden ruby"));
    let shipping = get(&mut app, &clerk, &format!("records/Shipment/{}?labels=1", id(&shipment)));
    assert_eq!(shipping["order_title"], other["title"]);
    assert!(shipping.get("order_detail").is_none(), "{shipping}");
    assert!(shipping["_labels"]["Order"].get(id(&other)).is_none());
    let own_shipment = create(&mut app, &auth::dev_actor(), "Shipment", json!({"order": own["id"]}));
    let shipping = get(&mut app, &clerk, &format!("records/Shipment/{}?labels=1", id(&own_shipment)));
    assert_eq!(shipping["_labels"]["Order"][id(&own)], own["detail"]);
    let labels = get(&mut app, &clerk, "records/Order?labels=1");
    assert_eq!(labels["_labels"]["Order"][id(&own)], own["detail"]);
    for (row, visible) in [(&own, true), (&other, false)] {
        let data = get(&mut app, &clerk, &format!("documents/Order/{}/sheet?format=json", id(row)));
        assert_eq!(data["record"].get("detail").is_some(), visible, "{data}");
        let history = get(&mut app, &clerk, &format!("records/Order/{}/history", id(row)));
        assert_eq!(history["items"][0]["changes"].get("detail").is_some(), visible, "{history}");
        let attachment = row["attachment"][0]["id"].as_str().unwrap();
        let download = files::download(&app, &clerk, attachment);
        if visible {
            assert_eq!(download.unwrap().1.unwrap(), b"invoice");
        } else {
            assert!(matches!(download, Err((404, "not_found", _, _))));
        }
    }
}

#[test]
fn writes_check_client_fields_and_keep_defaults_system_writes_and_moves() {
    let Fixture { mut app, own, other, .. } = fixture();
    let clerk = actor(&["clerk"]);
    let other_path = format!("records/Order/{}", id(&other));
    let patch = |app: &mut App, path, data| call(app, &clerk, "PATCH", path, data);
    let denied = patch(&mut app, &other_path, json!({"amount": 55})).unwrap_err();
    assert_eq!((denied.0, denied.1, denied.3.as_deref()), (403, "field_not_allowed", Some("amount")));
    let own_path = format!("records/Order/{}", id(&own));
    assert_eq!(patch(&mut app, &own_path, json!({"detail": "Changed"})).unwrap()["detail"], "Changed");
    assert_eq!(patch(&mut app, &own_path, json!({"accounting": "Changed"})).unwrap_err().1, "field_not_allowed");
    assert_eq!(patch(&mut app, &other_path, json!({"title": "Revised", "approval_note": "Checked"})).unwrap()["approval_note"], "Checked");
    patch(&mut app, &other_path, json!({"status": "approved"})).unwrap();
    assert!(get(&mut app, &auth::dev_actor(), &other_path)["approved_at"].is_string());
    assert_eq!(get(&mut app, &clerk, "records/MoveNote")["items"][0]["text"], "Approved by move");
    assert_eq!(call(&mut app, &clerk, "POST", "records/MoveNote", json!({"text": "Client supplied"})).unwrap_err().1, "field_not_allowed");
    let new = create(&mut app, &clerk, "Order", json!({"title": "New"}));
    assert!(new.get("amount").is_none());
    assert_eq!(get(&mut app, &auth::dev_actor(), &format!("records/Order/{}", id(&new)))["amount"], 7);
    let denied = call(&mut app, &clerk, "POST", "records/Order", json!({"title": "New", "amount": 50})).unwrap_err();
    assert_eq!((denied.0, denied.1, denied.3.as_deref()), (403, "field_not_allowed", Some("amount")));
    assert_eq!(create(&mut app, &clerk, "Order", json!({"title": "Mine", "assignee": "lee", "amount": 50}))["amount"], 50);
    let system = automations::actor("maintain", &json!({"run_as": "system"}));
    assert_eq!(create(&mut app, &system, "Order", json!({"title": "System", "amount": 40}))["amount"], 40);
}

#[test]
fn mcp_and_access_summary_use_the_same_grants() {
    let Fixture { mut app, own, other, .. } = fixture();
    let clerk = actor(&["clerk"]);
    let mut tool = |name, arguments| {
        let reply = mcp::handle(&mut app, &clerk, &json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        })).unwrap();
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let other_order = tool("get_record", json!({"entity":"Order", "id":other["id"]}));
    assert!(other_order.get("detail").is_none(), "{other_order}");
    let list = tool("list_records", json!({"entity":"Order", "all_fields":true}));
    assert_eq!(list["total"], 2);
    assert_eq!(list["items"].as_array().unwrap().iter().find(|r| id(r) == id(&own)).unwrap()["detail"], own["detail"]);
    let summary = access::summary(&app.contract);
    assert_eq!(summary["roles"]["lead"]["entities"]["Order"]["read"],
        "only title, account; only approval_note; all fields where assignee == user.name");
    let order = &app.contract["entities"]["Order"];
    let shipment = &app.contract["entities"]["Shipment"];
    assert!(access::lookup_leak(&app.contract, shipment, "id", &["order".into(), "detail".into()]).is_some());
    assert!(access::copy_leak(&app.contract, shipment, "order_title", order, &["detail".into()]).is_some());
}

#[test]
fn live_progress_names_only_records_with_visible_label_fields() {
    let Fixture { app, own, other, .. } = fixture();
    let steps = json!([
        {"tool": "get_record", "turn": 1, "record": {"entity": "Order", "id": own["id"]}},
        {"tool": "get_record", "turn": 1, "record": {"entity": "Order", "id": other["id"]}},
    ]);
    let progress = agents::progress_steps(&app.db, &app.contract, &actor(&["clerk"]), &steps, Some(1));
    assert_eq!(progress[0]["name"], "Order Visible sapphire");
    assert!(progress[1]["name"].is_null());
}

const PARITY: &str = r#"
roles:
  clerk: {}
  auditor: {}
entities:
  Project:
    fields:
      name: { type: text }
      stage: { type: enum, values: [Open, Closed] }
    lifecycle:
      field: stage
      initial: Open
      transitions:
        - name: close
          from: [Open]
          to: Closed
          creates:
            - entity: Marker
              for_each: { entity: Entry, via: project, where: "amount > 0" }
              data: { text: "'Marked'" }
    related:
      entries: { entity: Entry, via: project, where: "amount > 0", sort: -amount }
    computed:
      total: { type: number, rollup: { entity: Entry, via: project, op: sum, field: amount } }
  Marker:
    fields:
      text: { type: text }
    access:
      - { roles: [clerk], allow: [create], fields: [] }
      - { roles: [auditor], allow: [read] }
  Entry:
    label: "{code} {name}"
    fields:
      code: { type: text, index: true }
      project: { type: ref, entity: Project }
      owner: { type: text }
      processor: { type: text }
      name: { type: text }
      amount: { type: number }
      reviewed: { type: bool }
    access:
      - { roles: [clerk], allow: [read, update], where: "owner == user.name || processor == user.name" }
      - { roles: [auditor], allow: [read] }
    merge:
      roles: [clerk]
      drop: delete
  Task:
    label: "{entry.name}"
    fields:
      title: { type: text }
      entry: { type: ref, entity: Entry }
      stage: { type: enum, values: [Waiting, Approved] }
    computed:
      entry_name: { type: text, expr: "entry.name" }
    lifecycle:
      field: stage
      initial: Waiting
      transitions:
        - { name: approve, from: [Waiting], to: Approved, approval: true, guard: "entry.amount > 0" }
    documents:
      details:
        template: "<p>{{ record.entry_name }}</p>"
      with_layout:
        layout_from: { entity: Design, source: source, where: active, sort: -rank }
        layout: [{ text: "Fallback {title}" }]
  Design:
    fields:
      code: { type: text }
      owner: { type: text }
      source: { type: text }
      active: { type: bool }
      rank: { type: number }
    access:
      - { roles: [clerk], allow: [read], where: "owner == user.name" }
  Letter:
    send:
      connector: microsoft365.mail
      on: send
      recipients: { entity: Recipient, address: email, kind: kind }
      results: { sent: Sent, failed: Failed, unknown: Unknown }
    fields:
      code: { type: text }
      owner: { type: text }
      stage: { type: enum, values: [Draft, Sending, Sent, Failed, Unknown] }
      from: { type: email, to: from }
      subject: { type: text, to: subject }
      body: { type: text, to: text }
      reply: { type: ref, entity: Mail, to: reply_to }
    access:
      - { roles: [clerk], allow: [read, update], where: "owner == user.name" }
    lifecycle:
      field: stage
      initial: Draft
      lock_states: [Sending, Unknown]
      transitions:
        - { name: send, from: [Draft], to: Sending }
        - { name: sent, from: [Sending], to: Sent, roles: [connector] }
        - { name: failed, from: [Sending], to: Failed, roles: [connector] }
        - { name: unknown, from: [Sending], to: Unknown, roles: [connector] }
        - { name: recovered_sent, from: [Unknown], to: Sent, roles: [connector] }
        - { name: recovered_failed, from: [Unknown], to: Failed, roles: [connector] }
  Recipient:
    fields:
      letter: { type: ref, entity: Letter, part_of: true }
      email: { type: email }
      kind: { type: enum, values: [TO, CC] }
      owner: { type: text }
    access:
      - { roles: [clerk], allow: [read], where: "owner == user.name" }
  Mail:
    source: { connector: microsoft365.mail }
    fields:
      code: { type: text }
      owner: { type: text }
      subject: { type: text, from: subject }
      body: { type: text, from: text }
      sender: { type: email, from: from }
      thread: { type: text, from: thread }
      direction: { type: enum, values: [IN, OUT], from: direction }
      at: { type: datetime, from: at }
      message_id: { type: text, from: internet_message_id }
    access:
      - { roles: [clerk], allow: [read], where: "owner == user.name" }
exports:
  entries:
    entity: Entry
    format: csv
    columns: [{ field: code }, { field: name }]
  tasks:
    entity: Task
    format: csv
    columns: [{ field: entry.name }, { field: entry_name }]
views:
  entries:
    on: Entry
    measures: { entries: "count()", total: "sum(amount)" }
automations:
  review_entries:
    run_as: clerk
    when: { entity: Project, changed: [name] }
    do:
      - for_each:
          entity: Entry
          via: project
          where: "amount > 0"
          do:
            - update: { set: { reviewed: "true" } }
"#;

#[test]
fn conditional_full_grants_have_owner_parity_across_surfaces() {
    fn results(limited: bool, owned: bool) -> Map<String, Value> {
        let mut contract: Value = serde_yaml::from_str(PARITY).unwrap();
        // Test the same definitions and rows with and without their limited read rules.
        if limited {
            for (entity, fields) in [("Entry", json!(["code", "project"])),
                ("Design", json!(["code"])), ("Letter", json!(["code"])), ("Mail", json!(["code"])),
                ("Recipient", json!(["letter"]))] {
                contract["entities"][entity]["access"].as_array_mut().unwrap()
                    .insert(0, json!({"roles": ["clerk"], "allow": ["read"], "fields": fields}));
            }
        }
        let contract = changes::parse_and_check(&serde_yaml::to_string(&contract).unwrap()).unwrap();
        let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
        ensure_tables(&db, &contract).unwrap();
        let mut app = App {
            db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None,
        };
        let owner = if owned { "lee" } else { "kim" };
        let processor = if owned { "automation:review_entries" } else { "" };
        let seed = |entity, id, data: Value| {
            app.db.execute(&format!("INSERT INTO \"{entity}\" (id, version, created_at, updated_at, data)
                VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"),
                params![id, data.to_string()]).unwrap();
        };
        seed("Project", "project", json!({"name": "Project", "stage": "Open"}));
        seed("Entry", "entry", json!({"code": "PUBLIC", "project": "project", "owner": owner,
            "processor": processor, "name": "Private quartz", "amount": 97, "reviewed": false}));
        seed("Entry", "keep", json!({"code": "KEEP", "owner": owner}));
        seed("Task", "task", json!({"title": "Task", "entry": "entry", "stage": "Waiting"}));
        seed("Design", "design", json!({"code": "DESIGN", "owner": owner, "active": true, "rank": 97,
            "source": "layout: [{ text: 'Private quartz {title}' }]"}));
        seed("Letter", "letter", json!({"code": "LETTER", "owner": owner, "stage": "Draft",
            "from": "sender@example.test", "subject": "Private quartz draft", "body": "Private quartz body", "reply": "mail"}));
        seed("Letter", "public-draft", json!({"code": "OPEN", "owner": "lee", "stage": "Draft",
            "from": "sender@example.test", "subject": "Draft", "body": "Public body", "reply": "mail"}));
        seed("Recipient", "recipient", json!({"letter": "letter", "email": "private@example.test", "kind": "TO", "owner": owner}));
        seed("Mail", "mail", json!({"code": "MAIL", "owner": owner, "thread": "thread", "direction": "IN",
            "message_id": "latest", "at": "2026-01-02T00:00:00Z", "sender": "private@example.test",
            "subject": "Private quartz subject", "body": "Private quartz answer"}));
        seed("Mail", "older", json!({"code": "OLDER", "owner": owner, "thread": "thread", "direction": "IN",
            "message_id": "earlier", "at": "2026-01-01T00:00:00Z", "sender": "private@example.test",
            "subject": "Private quartz older subject", "body": "Private quartz older answer"}));
        users::ensure(&app.db).unwrap();
        users::create_bot(&app.db, "lee").unwrap();
        users::set_roles(&app.db, "lee", &["clerk".into()]).unwrap();
        let clerk = actor(&["clerk"]);
        let mut out = Map::new();
        for (surface, path) in [
            ("entry", "records/Entry/entry?labels=1"), ("computed", "records/Task/task?labels=1"),
            ("rollup", "records/Project/project"), ("related", "records/Project/project/related/entries"),
            ("inbox", "inbox?entity=Task"), ("document", "documents/Task/task/details?format=json"),
            ("layout", "documents/Task/task/with_layout?format=json"),
            ("template", "documents?entity=Design&template=design"),
            ("email", "records/Letter/letter/email"), ("quote", "records/Letter/public-draft/email"),
            ("answered_mail", "records/Mail/mail"), ("view", "views/entries"),
        ] {
            let mut value = call(&mut app, &clerk, "GET", path, Value::Null).unwrap_or_else(|err| json!({"error": err.1, "message": err.2}));
            if let Some(obj) = value.as_object_mut() { obj.remove("as_of"); }
            out.insert(surface.into(), value);
        }
        for export in ["entries", "tasks"] {
            let value = call(&mut app, &clerk, "POST", &format!("exports/{export}"), json!({})).unwrap();
            out.insert(format!("export_{export}"), value["content"].clone());
        }
        let mut merge = call(&mut app, &clerk, "POST", "records/Entry/keep/merge", json!({"drop": "entry"}))
            .unwrap_or_else(|err| json!({"error": err.1, "message": err.2}));
        let merge_token = merge.as_object_mut().unwrap().remove("confirm_token");
        merge.as_object_mut().unwrap().remove("expires_at");
        out.insert("merge".into(), merge);
        let finder = lookups::Finding { db: &app.db, contract: &app.contract, actor: &clerk, used: &std::cell::Cell::new(0) };
        for (surface, source) in [
            ("find", "find(Entry, code, 'PUBLIC').name"),
            ("count", "count(Entry, amount, 97)"),
            ("first", "first(Entry, code, 'PUBLIC', amount).name"),
        ] {
            let expr = basewright_expr::parse(source).unwrap();
            out.insert(surface.into(), basewright_expr::eval_with(&expr, &json!({}), &finder).unwrap());
        }
        let task = fresh(&app.db, &app.contract, "Task", &app.contract["entities"]["Task"],
            get_one(&app.db, "Task", "task").unwrap());
        let notified = push::notify_deciding(&app, "test_notice", &[], "Task", &app.contract["entities"]["Task"], &task,
            &json!({"notify": {"to": "clerk", "title": "{entry_name}"}})).unwrap();
        out.insert("notification".into(), json!(notified));
        let dry_run = automations::run::try_run(&mut app, "review_entries", "project", None).unwrap();
        out.insert("for_each".into(), json!({
            "status": dry_run["status"], "reviewed": dry_run["linked_records"].to_string().contains("\"done\""),
        }));
        let closed = call(&mut app, &clerk, "PATCH", "records/Project/project", json!({"stage": "Closed"}));
        let markers = get(&mut app, &actor(&["auditor"]), "records/Marker");
        out.insert("move_creates".into(), json!({
            "stage": closed.map(|v| v["stage"].clone()).unwrap_or(Value::Null),
            "markers": markers["total"],
        }));
        let merged = merge_token.is_some_and(|token| {
            call(&mut app, &clerk, "POST", "records/Entry/keep/merge", json!({"drop": "entry", "confirm_token": token}))
                .is_ok_and(|result| result["merged"] == true)
        });
        out.insert("merge_confirmed".into(), json!(merged));
        out
    }

    let owned = results(true, true);
    let baseline = results(false, true);
    for (surface, expected) in baseline {
        assert_eq!(owned[&surface], expected, "{surface}");
    }
    assert_eq!(owned["computed"]["entry_name"], "Private quartz");
    assert_eq!(owned["rollup"]["total"].as_f64(), Some(97.0));
    assert_eq!(owned["notification"], 1);
    assert_eq!(owned["find"], "Private quartz");
    assert_eq!(owned["count"], 1);
    assert_eq!(owned["first"], "Private quartz");
    assert_eq!(owned["inbox"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(owned["inbox"]["items"][0]["decisions"][0]["guard_hidden"], false);
    assert!(owned["email"]["text"].as_str().is_some_and(|text| text.contains("Private quartz older answer")), "{}", owned["email"]);
    assert!(owned["document"].to_string().contains("Private quartz"));
    assert_eq!(owned["template"]["items"][0]["in_use"], true);
    assert_eq!(owned["layout"]["doc"]["template"]["id"], "design");
    assert_eq!(owned["merge"]["fill"]["name"], "Private quartz");
    assert_eq!(owned["merge_confirmed"], true);
    assert_eq!(owned["view"]["rows"][0]["total"].as_f64(), Some(97.0));
    assert_eq!(owned["related"]["total"], 1);
    assert_eq!(owned["for_each"]["reviewed"], true);
    assert_eq!(owned["move_creates"], json!({"stage": "Closed", "markers": 1}));

    let restricted = results(true, false);
    for (surface, value) in &restricted {
        let serialized = value.to_string();
        assert!(!serialized.contains("Private quartz") && !serialized.contains("private@example.test"), "{surface} leaked: {serialized}");
    }
    assert_eq!(restricted["entry"]["code"], "PUBLIC");
    assert_eq!(restricted["entry"]["project"], "project");
    assert!(restricted["entry"].as_object().unwrap().keys().all(|key|
        META.contains(&key.as_str()) || ["code", "project", "_labels"].contains(&key.as_str())));
    assert_eq!(restricted["merge_confirmed"], false);
    assert!(restricted["computed"].get("entry_name").is_none());
    assert!(restricted["rollup"].get("total").is_none());
    assert!(restricted["view"]["rows"][0].get("total").is_none());
    assert_eq!(restricted["count"], 0);
    assert!(restricted["find"].is_null() && restricted["first"].is_null());
    assert_eq!(restricted["notification"], 0);
    // The person can read and move the task, so it stays listed. Only the detail its rule reads is hidden.
    assert_eq!(restricted["inbox"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(restricted["inbox"]["items"][0]["decisions"][0]["guard_hidden"], true);
    let inbox = restricted["inbox"].to_string();
    assert!(!inbox.contains("amount") && !inbox.contains("97"), "{inbox}");
    assert_eq!(restricted["related"]["total"], 0);
    assert_eq!(restricted["for_each"]["reviewed"], false);
    assert_eq!(restricted["move_creates"], json!({"stage": null, "markers": 0}));
}

const DISCOVERY: &str = r#"
roles:
  clerk: {}
  auditor: {}
entities:
  Portfolio:
    fields:
      title: { type: text }
    related:
      cards: { entity: Card, via: portfolio, where: "amount > 0", sort: -amount }
  Card:
    label: name
    fields:
      code: { type: text }
      owner: { type: text, read: [auditor], default: lee }
      name: { type: text }
      amount: { type: number }
      portfolio: { type: ref, entity: Portfolio }
    computed:
      caption: { type: text, expr: "upper(name)" }
    access:
      - { roles: [clerk], allow: [read, update], where: "owner == user.name" }
      - { roles: [clerk], allow: [create] }
    create_from:
      copy:
        create: Copy
        fill: { title: caption }
  Copy:
    fields:
      title: { type: text }
views:
  cards:
    on: Card
    group_by: [caption]
    filters: [name]
    where: "amount > 0"
    measures: { count: "count()", total: "sum(amount)" }
    sort: -total
"#;

fn discovery(limited: bool, owner: &str) -> App {
    let contract = if limited {
        DISCOVERY.replace("      - { roles: [clerk], allow: [read, update]",
            "      - { roles: [clerk], allow: [read, update], fields: [code] }\n      - { roles: [clerk], allow: [read, update]")
    } else {
        DISCOVERY.to_owned()
    };
    let contract = changes::parse_and_check(&contract).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    ensure_tables(&db, &contract).unwrap();
    for (entity, id, data) in [
        ("Portfolio", "portfolio", json!({"title": "Portfolio"})),
        ("Card", "card", json!({"code": "C1", "owner": owner, "name": "Quartz", "amount": 97, "portfolio": "portfolio"})),
    ] {
        db.execute(&format!(r#"INSERT INTO "{entity}" (id, version, created_at, updated_at, data)
            VALUES (?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)"#), params![id, data.to_string()]).unwrap();
    }
    App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None }
}

#[test]
fn owner_discovery_matches_without_limited_rule() {
    fn surfaces(app: &mut App) -> Value {
        let clerk = actor(&["clerk"]);
        let meta = get(app, &clerk, "meta");
        let view = get(app, &clerk, "views/cards");
        let related = get(app, &clerk, "records/Portfolio/portfolio/related/cards");
        assert_eq!(view["records"], 1);
        assert_eq!(view["rows"][0]["count"], 1);
        assert_eq!(view["rows"][0]["total"].as_f64(), Some(97.0));
        assert_eq!(related["total"], 1);
        json!([
            meta["views"]["cards"],
            meta["entities"]["Portfolio"]["related"]["cards"],
            meta["entities"]["Card"]["create_from"]["copy"],
            meta["entities"]["Card"]["computed"]["caption"],
            get(app, &clerk, "records/Card/card/create_from")["buttons"][0],
            view["rows"][0],
            related["items"][0],
        ])
    }
    let baseline = surfaces(&mut discovery(false, "lee"));
    assert!(baseline.as_array().unwrap().iter().all(Value::is_object), "{baseline}");
    assert_eq!(surfaces(&mut discovery(true, "lee")), baseline);
}

#[test]
fn owner_labels_and_write_replies_match_without_limited_rule() {
    fn surfaces(limited: bool) -> Value {
        let mut app = discovery(limited, "lee");
        let clerk = actor(&["clerk"]);
        let row = get(&mut app, &clerk, "records/Card/card?labels=1");
        let list = get(&mut app, &clerk, "records/Card?fields=code&labels=1");
        let patch = call(&mut app, &clerk, "PATCH", "records/Card/card", json!({"name": "Ruby"})).unwrap();
        let made = create(&mut app, &clerk, "Card", json!({"code": "C2", "name": "Jade"}));
        json!([row["_labels"]["Card"]["card"], list["_labels"]["Card"]["card"], patch["caption"], made["caption"]])
    }
    let baseline = surfaces(false);
    assert_eq!(baseline, json!(["Quartz", "Quartz", "RUBY", "JADE"]));
    assert_eq!(surfaces(true), baseline);
}

#[test]
fn conditional_discovery_checks_records_before_showing_values_counts_or_totals() {
    let mut app = discovery(true, "kim");
    let clerk = actor(&["clerk"]);
    let meta = get(&mut app, &clerk, "meta");
    let row = get(&mut app, &clerk, "records/Card/card?labels=1");
    assert_eq!(row["code"], "C1");
    for field in ["owner", "name", "amount", "portfolio", "caption"] {
        assert!(row.get(field).is_none(), "{field}: {row}");
    }
    assert!(row["_labels"]["Card"].get("card").is_none());
    assert_eq!(get(&mut app, &clerk, "records/Card/card/create_from")["buttons"], json!([]));
    assert!(matches!(call(&mut app, &clerk, "GET", "records/Card/card/create_from/copy", Value::Null), Err((404, _, _, _))));
    let view = get(&mut app, &clerk, "views/cards");
    assert_eq!(view["rows"], json!([]));
    assert_eq!(view["records"], 0);
    assert_eq!(view["groups_total"], 0);
    let related = get(&mut app, &clerk, "records/Portfolio/portfolio/related/cards");
    assert_eq!(related["items"], json!([]));
    assert_eq!(related["total"], 0);
    let patch = call(&mut app, &clerk, "PATCH", "records/Card/card", json!({"code": "C3"})).unwrap();
    assert!(patch.get("caption").is_none());
    assert!(meta["views"]["cards"].is_object());
    assert!(meta["entities"]["Portfolio"]["related"]["cards"].is_object());
    assert!(meta["entities"]["Card"]["create_from"]["copy"].is_object());
}
