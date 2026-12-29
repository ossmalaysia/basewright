//! Record history (`history: true`): what each save changed, who may see it,
//! and that entities without it store nothing.
use crate::{documents_tests::workspace, test_support::who};
use basewright_core::handle;
use serde_json::{json, Value};

const APP: &str = r#"
basewright: 1
app: { name: hist }
roles:
  writer: {}
  editor: {}
entities:
  Article:
    history: true
    fields:
      title: { type: text, required: true }
      body: { type: text, format: markdown }
      note: { type: text, read: [editor] }
    access:
      - { roles: [writer, editor], allow: [read, create, update, delete] }
  Tag:
    fields:
      name: { type: text, required: true }
    access:
      - { roles: [writer], allow: [read, create, update] }
"#;

#[test]
fn history_keeps_each_change_for_entities_that_ask_and_hides_unreadable_fields() {
    let t = workspace(APP);
    let app = &t.s.app;
    let db = &app.db;
    let writer = who("wendy", &["writer"]);
    let editor = who("ed", &["editor"]);
    let hist = |actor, ent: &str, id: &str, q: &str| basewright_core::history::list(db, &app.contract, actor, ent, id, q).map_err(|e| (e.0, e.1.to_string(), e.2));
    let call = |actor, method: &str, path: &str, data: Value| {
        handle(db, &app.contract, actor, method, &format!("/api/v1/{path}"), &data.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string(), e.2))
    };
    basewright_core::set_ctx("wendy", "mcp");
    let a = call(&writer, "POST", "records/Article", json!({"title":"Draft", "body":"One."})).unwrap();
    let id = a["id"].as_str().unwrap().to_owned();
    call(&writer, "PATCH", &format!("records/Article/{id}"), json!({"body":"One. Two.", "version": 1})).unwrap();
    call(&writer, "PATCH", &format!("records/Article/{id}"), json!({"body":"One. Two."})).unwrap(); // no change: no entry
    basewright_core::set_ctx("ed", "screen");
    call(&editor, "PATCH", &format!("records/Article/{id}"), json!({"title":"Final", "note":"secret"})).unwrap();

    let h = hist(&editor, "Article", &id, "").unwrap();
    assert_eq!(h["enabled"], true);
    assert_eq!(h["total"], 3, "{h}");
    let items = h["items"].as_array().unwrap();
    assert_eq!(items[0]["actor"], "ed");
    assert_eq!(items[0]["surface"], "screen");
    assert_eq!(items[0]["changes"]["title"], json!({"from":"Draft", "to":"Final"}));
    assert_eq!(items[0]["changes"]["note"]["to"], "secret");
    assert_eq!(items[1]["changes"]["body"], json!({"from":"One.", "to":"One. Two."}));
    assert_eq!(items[1]["surface"], "mcp");
    assert_eq!(items[2]["changes"]["title"], json!({"from":null, "to":"Draft"}));

    // a field the reader may not read is left out of every entry
    let w = hist(&writer, "Article", &id, "").unwrap();
    assert!(w["items"][0]["changes"].get("note").is_none());
    assert_eq!(w["items"][0]["changes"]["title"]["to"], "Final");

    // paging and one version
    let p = hist(&editor, "Article", &id, "limit=1").unwrap();
    assert_eq!(p["items"].as_array().unwrap().len(), 1);
    assert_eq!(p["next_offset"], 1);
    let v = hist(&editor, "Article", &id, "version=2").unwrap();
    assert_eq!(v["items"][0]["version"], 2);
    assert!(hist(&editor, "Article", &id, "q=x").is_err());

    // undo = an ordinary update with the old values, itself recorded
    call(&editor, "PATCH", &format!("records/Article/{id}"), json!({"title":"Draft", "version": 4})).unwrap();
    assert_eq!(hist(&editor, "Article", &id, "").unwrap()["total"], 4);

    // an entity without history stores nothing
    let tag = call(&writer, "POST", "records/Tag", json!({"name":"a"})).unwrap();
    call(&writer, "PATCH", &format!("records/Tag/{}", tag["id"].as_str().unwrap()), json!({"name":"b"})).unwrap();
    let th = hist(&writer, "Tag", tag["id"].as_str().unwrap(), "").unwrap();
    assert_eq!(th, json!({"enabled": false, "items": [], "total": 0}));
    let rows: i64 = db.query_row("SELECT COUNT(*) FROM _history WHERE entity = 'Tag'", basewright_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(rows, 0);

    // deleting the record removes its history
    call(&editor, "DELETE", &format!("records/Article/{id}"), Value::Null).unwrap();
    let rows: i64 = db.query_row("SELECT COUNT(*) FROM _history WHERE entity = 'Article'", basewright_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn history_must_be_true_or_left_out() {
    let bad = APP.replace("history: true", "history: yes please");
    let errs = basewright_core::changes::parse_and_check(&bad).unwrap_err();
    assert!(errs.iter().any(|e| e.contains("Article.history")), "{errs:?}");
}

#[test]
fn a_version_in_any_writing_is_compared_before_a_record_changes() {
    let mut t = workspace(APP);
    let root = crate::test_support::root();
    let mut call = |method: &str, path: &str, data: Value| basewright_core::route(&mut t.s.app, &root, method, &format!("/api/v1/{path}"), &data.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string()));
    let id = call("POST", "records/Article", json!({"title": "Draft"})).unwrap()["id"].as_str().unwrap().to_owned();
    let path = format!("records/Article/{id}");
    call("PATCH", &path, json!({"title": "Theirs"})).unwrap();
    for stale in [json!(1), json!("1"), json!(1.0)] {
        for method in ["PATCH", "DELETE"] {
            assert_eq!(call(method, &path, json!({"title": "Mine", "version": stale})).unwrap_err(), (409, "conflict".into()), "{method} {stale}");
        }
        let op = json!({"operations": [{"method": "PATCH", "path": format!("/api/v1/{path}"), "body": {"title": "Mine", "version": stale}}]});
        assert_eq!(call("POST", "batch", op).unwrap()["error"]["code"], "conflict", "batch {stale}");
    }
    for wrong in [json!("one"), json!(""), json!(1.5), json!(1e300), json!(true), json!([2])] {
        for method in ["PATCH", "DELETE"] {
            assert_eq!(call(method, &path, json!({"title": "Mine", "version": wrong})).unwrap_err(), (422, "invalid_version".into()), "{method} {wrong}");
        }
    }
    assert_eq!(call("GET", &path, json!(null)).unwrap()["title"], "Theirs");
    let mcp = basewright_core::mcp::handle(&mut t.s.app, &root, &json!({"id": 1, "method": "tools/call", "params": {"name": "update_record",
        "arguments": {"entity": "Article", "id": id, "data": {"title": "Mine", "version": "1"}}}})).unwrap();
    assert!(mcp["result"]["isError"] == true && mcp.to_string().contains("conflict"), "{mcp}");
    let mut call = |method: &str, path: &str, data: Value| basewright_core::route(&mut t.s.app, &root, method, &format!("/api/v1/{path}"), &data.to_string()).map(|(_, r)| r).map_err(|e| (e.0, e.1.to_string()));
    for (n, right) in [json!("2"), json!(3.0), json!(4), json!(null)].into_iter().enumerate() {
        assert_eq!(call("PATCH", &path, json!({"title": format!("Mine {n}"), "version": right})).unwrap()["version"], n + 3);
    }
    call("DELETE", &path, json!({"version": "6"})).unwrap();
}
