//! What a host with transactions but no work outside a request (the
//! Cloudflare Worker) does, and what it leaves off. The templates and the
//! moves that make records run on such a host in their own tests.
use crate::documents_tests::{workspace_in, Fetching, T};
use crate::filestore::LocalDir;
use crate::test_support::{open, open_like_worker, root};
use basewright_core::auth::{Actor, Via};
use basewright_core::db::Db;
use basewright_core::files::FileStore;
use basewright_core::{handle, params, App};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

const CONTRACT: &str = r#"
app: { name: host }
roles:
  clerk: { title: Clerk }
entities:
  Item:
    fields:
      title: { type: text, required: true }
exports:
  catalog:
    entity: Item
    format: csv
    execution: background
    columns: [{ field: title, label: Title }]
"#;

fn call(db: &Db, c: &Value, a: &Actor, method: &str, path: &str, body: Value) -> Result<(u16, Value), (u16, String)> {
    handle(db, c, a, method, &format!("/api/v1/{path}"), &body.to_string()).map_err(|e| (e.0, e.1.to_string()))
}

fn meta(db: Db, contract: Value) -> Value {
    let mut app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    basewright_core::route(&mut app, &root(), "GET", "/api/v1/meta", "").unwrap().1
}

#[test]
fn an_export_marked_background_is_made_at_once_where_there_is_no_queue() {
    let (db, c) = open_like_worker(CONTRACT);
    call(&db, &c, &root(), "POST", "records/Item", json!({"title": "Amber"})).unwrap();
    let (status, file) = call(&db, &c, &root(), "POST", "exports/catalog", json!({})).unwrap();
    assert_eq!((status, file["rows"].as_i64()), (200, Some(1)), "{file}");
    assert_eq!(file["content"], "\"Title\"\r\n\"Amber\"\r\n");
    let m = meta(db, c);
    assert_eq!((&m["export_queue"], &m["background_exports"]), (&json!(false), &json!(false)));

    // a server with a queue still refuses a caller who may not use it
    let (db, c) = open(CONTRACT);
    let key = Actor { key: true, via: Via::Api, owner: None, ..root() };
    assert_eq!(call(&db, &c, &key, "POST", "exports/catalog", json!({})).unwrap_err(), (409, "background_unavailable".into()));
    assert_eq!(meta(db, c)["export_queue"], json!(true));
}

#[test]
fn the_tables_of_work_outside_a_request_are_not_made() {
    let tables = |db: &Db| -> Vec<String> {
        let mut q = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
        q.query_map(params![], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    };
    let (server, worker) = (tables(&open(CONTRACT).0), tables(&open_like_worker(CONTRACT).0));
    let missing: Vec<&String> = server.iter().filter(|t| !worker.contains(t)).collect();
    assert_eq!(missing, ["_calendar_events", "_export_schedules", "_jobs"]);
    assert!(worker.iter().all(|t| server.contains(t)));
}

#[test]
fn a_batch_that_fails_leaves_nothing() {
    let (db, c) = open_like_worker(CONTRACT);
    let add = |title: Value| json!({"method": "POST", "path": "/api/v1/records/Item", "body": {"title": title}});
    let batch = |ops: Value| basewright_core::parts::batch(&db, &c, &root(), &json!({"operations": ops}).to_string()).unwrap();
    assert_eq!(batch(json!([add(json!("A")), add(json!("B"))])).0, 200);
    let (status, r) = batch(json!([add(json!("C")), add(Value::Null)]));
    assert_eq!((status, &r["error"]["operation"]), (422, &json!(1)), "{r}");
    assert_eq!(call(&db, &c, &root(), "GET", "records/Item", Value::Null).unwrap().1["total"], 2);
}

/// A document that only the finished record can tell (`when`), showing a file of its own.
const RECEIPT: &str = r#"basewright: 1
app: { name: t, title: T }
roles:
  sales: { title: Sales }
entities:
  Receipt:
    fields:
      number: { type: text, numbering: { pattern: "R-{seq:4}", on: issue } }
      shown: { type: bool, default: true }
      photo: { type: file, accept: [image/*] }
      status: { type: enum, values: [Draft, Issued], default: Draft }
    lifecycle:
      field: status
      initial: Draft
      transitions:
        - { name: issue, from: [Draft], to: Issued }
    documents:
      receipt:
        when: shown
        freeze_on: issue
        layout: [{ image: { field: photo, height: 20mm } }]
"#;

/// `Fetching`, with every file it was asked for, as the Worker notes them.
struct Asked(Fetching, Rc<RefCell<Vec<String>>>);

impl FileStore for Asked {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        self.0.put(id, bytes)
    }
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        self.0.get(id)
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        self.0.delete(id)
    }
    fn read(&self, id: &str) -> Result<Vec<u8>, String> {
        self.1.borrow_mut().push(id.to_string());
        self.0.read(id)
    }
    fn fetching(&self, id: &str) -> bool {
        self.0.fetching(id)
    }
}

#[test]
fn a_write_waiting_for_files_keeps_nothing_and_names_them_all() {
    let (pending, asked): (Rc<RefCell<HashSet<String>>>, Rc<RefCell<Vec<String>>>) = Default::default();
    let (waiting, noted) = (pending.clone(), asked.clone());
    let mut t = workspace_in(RECEIPT, move |d| Rc::new(Asked(Fetching { inner: LocalDir { dir: d.join("files") }, pending: waiting }, noted)), crate::backends::open_like_worker);
    let admin = t.admin.clone();
    let mut receipt = |side: u32| {
        let mut png = std::io::Cursor::new(vec![]);
        image::DynamicImage::new_rgb8(side, side).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let r = t.call(&admin, "POST", "/api/v1/files", png.into_inner(), &[("X-Filename", "photo.png"), ("Content-Type", "image/png")]);
        let photo = serde_json::from_slice::<Value>(&r.body).unwrap()["id"].as_str().unwrap().to_string();
        let (status, made) = t.json(&admin, "POST", "/api/v1/records/Receipt", json!({"photo": photo}));
        assert_eq!(status, 201, "{made}");
        (format!("/api/v1/records/Receipt/{}", made["id"].as_str().unwrap()), photo)
    };
    let (one, two, three) = (receipt(4), receipt(5), receipt(6));
    pending.borrow_mut().extend([&one.1, &two.1, &three.1].map(String::clone));
    let state = |t: &T| -> (i64, i64, usize) {
        let n = |sql: &str| t.s.app.db.query_row(sql, params![], |r| r.get(0)).unwrap();
        (n("SELECT COALESCE(MAX(last), 0) FROM _sequences"), n("SELECT COUNT(*) FROM _documents"), std::fs::read_dir(t.dir.join("files")).unwrap().count())
    };
    let before = state(&t);
    assert_eq!((before.0, before.1), (0, 0));
    let issue = |path: &str| json!({"method": "PATCH", "path": path, "body": {"status": "Issued"}});

    asked.borrow_mut().clear();
    let _ = basewright_core::files::take_fetch_refused();
    let (status, e) = t.json(&admin, "PATCH", &one.0, json!({"status": "Issued"}));
    assert_eq!((status, &e["error"]["code"]), (503, &json!("fetch_needed")), "{e}");
    assert!(basewright_core::files::take_fetch_refused());
    assert_eq!(*asked.borrow(), [one.1.clone()]);

    asked.borrow_mut().clear();
    let both = json!({"operations": [issue(&two.0), issue(&three.0)]});
    let (status, e) = t.json(&admin, "POST", "/api/v1/batch", both.clone());
    assert_eq!((status, &e["error"]["code"], &e["error"]["operation"]), (503, &json!("fetch_needed"), &json!(0)), "{e}");
    assert!(basewright_core::files::take_fetch_refused());
    assert_eq!(*asked.borrow(), [two.1.clone(), three.1.clone()], "one more run is enough");
    assert_eq!(state(&t), before);
    for (path, _) in [&one, &two, &three] {
        let r = t.json(&admin, "GET", path, Value::Null).1;
        assert_eq!((&r["status"], &r["version"], &r["number"]), (&json!("Draft"), &json!(1), &Value::Null), "{r}");
    }

    // fetched: the same requests go through, from the first number on
    pending.borrow_mut().clear();
    assert_eq!(t.json(&admin, "PATCH", &one.0, json!({"status": "Issued"})).1["number"], "R-0001");
    let (status, done) = t.json(&admin, "POST", "/api/v1/batch", both);
    assert_eq!((status, &done["results"][1]["body"]["number"]), (200, &json!("R-0003")), "{done}");
    assert_eq!((state(&t).0, state(&t).1), (3, 3));
}
