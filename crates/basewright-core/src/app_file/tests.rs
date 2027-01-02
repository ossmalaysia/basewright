use super::*;
use crate::auth;
use crate::db::test_sqlite::Sqlite;
use crate::files::FileStore;
use crate::http::{Request, Server};
use std::cell::RefCell;
use std::rc::Rc;

const APP: &str = r#"
app: {name: shop, title: Corner shop}
roles:
  staff: {title: Staff}
entities:
  Customer:
    fields:
      name: {type: text, required: true}
      keeper: {type: user}
      photo: {type: file}
      number: {type: text, numbering: {pattern: "C-{seq:4}"}}
  Order:
    fields:
      customer: {type: ref, entity: Customer}
      total: {type: money}
automations:
  remind:
    title: Remind
    run_as: staff
    every: daily at 09:00
    for: {entity: Customer}
    do:
      - update: {set: {name: "'Called'"}}
"#;

#[derive(Default)]
struct Files(RefCell<BTreeMap<String, Vec<u8>>>);

impl FileStore for Files {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        self.0.borrow_mut().insert(id.into(), bytes.into());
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

#[derive(Default)]
struct File(BTreeMap<String, Vec<u8>>, Vec<String>);

impl Sink for File {
    fn member(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        self.0.insert(name.into(), bytes.into());
        self.1.push(name.into());
        Ok(())
    }
}

impl File {
    fn text(&self, name: &str) -> String {
        String::from_utf8(self.0[name].clone()).unwrap()
    }
    fn manifest(&self) -> Value {
        serde_json::from_slice(&self.0["manifest.json"]).unwrap()
    }
    fn start(&self) -> Value {
        json!({"manifest": self.manifest(), "contract": self.text("contract.yaml")})
    }
    /// The file with another part `n`, and the manifest that fits it.
    fn with_part(mut self, n: usize, text: &str) -> Self {
        let mut m = self.manifest();
        m["parts"][n]["sha256"] = json!(sha(text.as_bytes()));
        self.0.insert("manifest.json".into(), m.to_string().into());
        self.0.insert(format!("parts/{n:06}.jsonl"), text.into());
        self
    }
    fn part_of(&self, table: &str) -> usize {
        self.manifest()["parts"].as_array().unwrap().iter().position(|p| p["table"] == table).unwrap()
    }
}

fn app(contract: Option<&str>) -> (App, Rc<Files>) {
    let db = Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    for ensure in [changes::ensure, users::ensure, auth::ensure, crate::oauth::ensure, crate::push::ensure] {
        ensure(&db).unwrap();
    }
    let parsed = contract.map(|y| changes::parse_and_check(y).unwrap()).unwrap_or(Value::Null);
    crate::ensure_tables(&db, &parsed).unwrap();
    if let Some(yaml) = contract {
        changes::record_version(&db, yaml, "ann", None, "first").unwrap();
    }
    let files = Rc::new(Files::default());
    (App { db, contract: parsed, contract_path: String::new(), files: Some(files.clone()), throttle: Default::default() }, files)
}

fn owner_actor() -> Actor {
    auth::dev_actor()
}

fn call(app: &mut App, method: &str, path: &str, body: &str) -> Result<Value, ApiErr> {
    crate::route(app, &owner_actor(), method, &format!("/api/v1/{path}"), body).map(|(_, v)| v)
}

fn count(app: &App, sql: &str) -> i64 {
    app.db.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn signs_in(db: &Connection, name: &str, password: &str) -> bool {
    matches!(users::verify(db, &mut Default::default(), name, password, None), users::Login::Ok(..))
}

fn text(app: &App, sql: &str) -> String {
    app.db.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// An app in use: people, records, a file, an email that waits, an AI
/// employee with a job, and a running automation.
fn source() -> (App, File) {
    let (mut app, files) = app(Some(APP));
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('ann', 'owner', '', 'ann-secret', 1, 'then'), ('bob', 'use', '', 'x', 1, 'then'), ('gone', 'use', '', 'x', 1, 'then')", []).unwrap();
    app.db.execute("INSERT INTO _suspended_users (name) VALUES ('gone')", []).unwrap();
    app.db.execute("UPDATE _users SET roles = '[\"staff\"]' WHERE name = 'bob'", []).unwrap();
    let c = call(&mut app, "POST", "records/Customer", &json!({"name": "Zoë \"Z\"\u{2028}Tan", "keeper": "bob"}).to_string()).unwrap();
    let id = c["id"].as_str().unwrap().to_string();
    call(&mut app, "PATCH", &format!("records/Customer/{id}"), &json!({"name": "Zoë Tan"}).to_string()).unwrap();
    call(&mut app, "POST", "records/Order", &json!({"customer": id, "total": 12.5}).to_string()).unwrap();
    app.db.execute("INSERT INTO _files (id, name, mime, size, sha256, uploaded_by, created_at, entity, record_id, field) VALUES ('f1', 'a.bin', 'application/octet-stream', 3, ?1, 'bob', ?2, 'Customer', ?3, 'photo')",
        params![sha(&[0, 255, 7]), crate::now(), id]).unwrap();
    files.put("f1", &[0, 255, 7]).unwrap();
    for (send, state) in [("s1", "queued"), ("s2", "sending"), ("s3", "sent"), ("s4", "unknown")] {
        app.db.execute("INSERT INTO _sends (id, entity, record, connector, record_version, attempt, state, tag, mailbox, recipients, created_at, updated_at, due_at) VALUES (?1, 'Order', ?1, 'mail', 1, 1, ?2, ?1, 'm', '[]', ?3, ?3, 1)",
            params![send, state, crate::now()]).unwrap();
    }
    app.db.execute("UPDATE _sends SET content = 'made-up'", []).unwrap();
    app.db.execute("INSERT INTO _agents (name, title, manager, provider, model, instructions, must_ask, skills, max_steps, created_at, created_by) VALUES ('helper', 'Helper', 'ann', 'p', 'm', '', '[]', '[]', 5, 'then', 'ann')", []).unwrap();
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('helper', 'use', '', '!', 1, ?1)", params![crate::now()]).unwrap();
    app.db.execute("INSERT INTO _agent_jobs (id, agent, title, kind, task, enabled, next_due) VALUES ('j1', 'helper', 'Daily', 'schedule', 'look', 1, 5)", []).unwrap();
    let mut file = File::default();
    export(&app, &mut file).unwrap();
    (app, file)
}

fn send_all(app: &mut App, file: &File) {
    for n in 0..file.manifest()["parts"].as_array().unwrap().len() {
        call(app, "PUT", &format!("app-import/parts/{n}"), &file.text(&format!("parts/{n:06}.jsonl"))).unwrap();
    }
    for (name, bytes) in file.0.iter().filter(|(n, _)| n.starts_with("files/")) {
        put_file(app, &owner_actor(), &name[6..], bytes).unwrap();
    }
}

fn dump(app: &App, table: &str) -> Vec<String> {
    let columns: Vec<String> = app.db.prepare(&format!("SELECT name FROM pragma_table_info('{table}')")).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let mut rows = vec![];
    each_row(&app.db, table, &columns.iter().map(String::as_str).collect::<Vec<_>>(), |r| {
        rows.push(Value::Array(r).to_string());
        Ok(())
    }).unwrap();
    rows
}

#[test]
fn every_table_and_column_goes_along_or_stays_behind_on_purpose() {
    let (app, _) = app(Some(APP));
    for t in table_names(&app.db).unwrap().iter().filter(|t| t.starts_with('_')) {
        let listed = TABLES.iter().find(|l| l.name == *t);
        assert!(listed.is_some() != LEFT_OUT.contains(&t.as_str()), "{t} must be in one of TABLES and LEFT_OUT");
        let Some(listed) = listed else { continue };
        let columns: Vec<String> = app.db.prepare(&format!("SELECT name FROM pragma_table_info('{t}')")).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        for c in &columns {
            let left = NOT_COPIED.contains(&(t.as_str(), c.as_str()));
            assert!(listed.columns.contains(&c.as_str()) != left, "{t}.{c} must be in one of TABLES and NOT_COPIED");
        }
        assert_eq!(listed.columns.len() + NOT_COPIED.iter().filter(|(l, _)| l == t).count(), columns.len(), "{t} lists a column it doesn't have");
        assert!(listed.people.iter().all(|c| listed.columns.contains(c)), "{t}");
    }
    for t in TABLES {
        assert!(table_names(&app.db).unwrap().contains(t.name), "there is no table {}", t.name);
    }
}

#[test]
fn an_app_comes_over_whole_and_at_rest() {
    let (from, file) = source();
    assert_eq!(file.1.last().unwrap(), "manifest.json", "a file cut short has no manifest");
    let all: String = file.0.iter().filter(|(n, _)| !n.starts_with("files/")).map(|(n, _)| file.text(n)).collect();
    assert!(!all.contains("ann-secret"), "no password hash leaves the app");
    assert_eq!(file.manifest()["warnings"].as_array().unwrap().len(), 1);

    let (mut to, files) = app(None);
    let started = call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap();
    assert_eq!((started["running"].clone(), started["title"].clone()), (json!(true), json!("Corner shop")));
    assert_eq!(call(&mut to, "POST", "app-import/finish", "").unwrap_err().1, "import_incomplete");
    send_all(&mut to, &file);
    assert!(to.contract.is_null(), "nothing shows before the end");
    assert_eq!(crate::connectors::sending::next_due(&to.db), None);
    assert_eq!(count(&to, "SELECT COUNT(*) FROM _sends WHERE due_at IS NOT NULL OR apply_at < 9999999999"), 0);
    assert_eq!(count(&to, "SELECT COUNT(*) FROM _users") + count(&to, "SELECT COUNT(*) FROM _contract_versions"), 0);
    let done = call(&mut to, "POST", "app-import/finish", "").unwrap();
    assert_eq!(done, json!({"title": "Corner shop", "people": 4, "automations_paused": 1, "employees_off": 1}));

    for t in ["Customer", "Order", "_history", "_files", "_contract_versions", "_sequences", "_file_links"] {
        assert_eq!(dump(&from, t), dump(&to, t), "{t}");
    }
    let audit = dump(&to, "_audit");
    assert!(dump(&from, "_audit").iter().all(|r| audit.contains(r)));
    assert_eq!(to.contract, from.contract);
    assert_eq!(*files.0.borrow(), BTreeMap::from([("f1".to_string(), vec![0, 255, 7])]));
    // at rest
    assert_eq!(count(&to, "SELECT COUNT(*) FROM _automation_settings WHERE paused = 1"), 1);
    assert_eq!(count(&to, "SELECT enabled FROM _agents") + count(&to, "SELECT enabled FROM _agent_jobs"), 0);
    assert_eq!(text(&to, "SELECT group_concat(state) FROM (SELECT state FROM _sends ORDER BY id)"), "failed,failed,sent,failed");
    assert_eq!(count(&to, "SELECT COUNT(*) FROM _sends WHERE due_at IS NOT NULL"), 0);
    // the records of those emails learn it at once, and nothing is left to send
    assert_eq!(text(&to, "SELECT group_concat(id) FROM (SELECT id FROM _sends WHERE apply_at BETWEEN 1 AND 9999999999 AND error LIKE 'Not sent from here%' ORDER BY id)"), "s1,s2,s4");
    assert_eq!(count(&to, "SELECT COUNT(*) FROM _sends WHERE content IS NOT NULL"), 0, "none can go again by itself after a sign-in");
    assert!(crate::connectors::sending::take_queued(), "a host without a loop is told to look");
    // nobody can sign in with a password, and a suspended person stays out
    assert!(!signs_in(&to.db, "ann", "correct horse battery"));
    assert_eq!(text(&to, "SELECT group_concat(hash) FROM (SELECT hash FROM _users ORDER BY name)"), "moved,moved,moved,!");
    assert!(!users::active(&to.db, "gone") && users::active(&to.db, "bob"));
    // it works on
    assert!(!running(&to.db));
    let next = call(&mut to, "POST", "records/Customer", r#"{"name": "New"}"#).unwrap();
    assert_eq!(next["number"], "C-0002");
    assert_eq!(call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap_err().1, "workspace_exists");
    assert_eq!(call(&mut to, "GET", "app-import", "").unwrap(), json!({"running": false, "by_link": false}));
}

#[test]
fn people_can_get_their_name_here() {
    let (_, file) = source();
    let (mut to, _) = app(None);
    users::create(&to.db, "ann@example.com", "correct horse battery", Scope::Owner).unwrap();
    users::create(&to.db, "gone", "correct horse battery", Scope::Use).unwrap();
    let mut start = file.start();
    for (people, why) in [
        (json!({"nobody": "x"}), "no person named"),
        (json!({"helper": "x"}), "no person named"),
        (json!({"bob": "a b"}), "bob"),
        (json!({"bob": "ann"}), "both be ann"),
        (json!({"bob": "x", "ann": "x"}), "both be x"),
    ] {
        start["people"] = people;
        let e = call(&mut to, "POST", "app-import", &start.to_string()).unwrap_err();
        assert!(e.1 == "invalid_people" && e.2.contains(why), "{e:?}");
        assert!(!running(&to.db));
    }
    start["people"] = json!({"ann": "ann@example.com", "bob": "bob@example.com"});
    call(&mut to, "POST", "app-import", &start.to_string()).unwrap();
    send_all(&mut to, &file);
    call(&mut to, "POST", "app-import/finish", "").unwrap();
    assert!(signs_in(&to.db, "ann@example.com", "correct horse battery"), "an account that was here keeps its password");
    assert_eq!(text(&to, "SELECT role FROM _users WHERE name = 'ann@example.com'"), "owner");
    assert_eq!(text(&to, "SELECT roles FROM _users WHERE name = 'bob@example.com'"), "[\"staff\"]");
    assert!(users::active(&to.db, "gone"), "an import suspends nobody who was here");
    assert!(text(&to, "SELECT data FROM Customer").contains("\"keeper\":\"bob@example.com\""));
    assert_eq!(count(&to, "SELECT COUNT(*) FROM _users WHERE name IN ('ann', 'bob')"), 0);
    assert_eq!(text(&to, "SELECT manager FROM _agents"), "ann@example.com");
    assert_eq!(text(&to, "SELECT uploaded_by FROM _files"), "bob@example.com");
}

#[test]
fn an_import_that_broke_off_carries_on() {
    let (_, file) = source();
    let (mut to, _) = app(None);
    let start = file.start().to_string();
    call(&mut to, "POST", "app-import", &start).unwrap();
    let customer = file.part_of("Customer");
    let part = file.text(&format!("parts/{customer:06}.jsonl"));
    let path = format!("app-import/parts/{customer}");
    let damaged = part.replace("Tan", "Tam");
    assert_eq!(call(&mut to, "PUT", &path, &damaged).unwrap_err().1, "damaged_part");
    for _ in 0..2 {
        call(&mut to, "PUT", &path, &part).unwrap();
        assert_eq!(count(&to, "SELECT COUNT(*) FROM Customer"), 1);
    }
    let again = call(&mut to, "POST", "app-import", &start).unwrap();
    assert_eq!(again["parts"], json!([customer]));
    let mut other = file.start();
    other["manifest"]["id"] = json!("another");
    assert_eq!(call(&mut to, "POST", "app-import", &other.to_string()).unwrap_err().1, "import_running");
    // nothing else may start the app meanwhile
    assert_eq!(call(&mut to, "POST", "workspace", r#"{"blank": true}"#).unwrap_err().1, "import_running");
    assert_eq!(call(&mut to, "POST", "changes/x/approve", "{}").unwrap_err().1, "import_running");
    assert_eq!(put_file(&to, &owner_actor(), "f1", b"x").unwrap_err().1, "not_found");
    send_all(&mut to, &file);
    assert_eq!(put_file(&to, &owner_actor(), "f1", b"x").unwrap_err().1, "damaged_part");
    // the host could not store the file after all
    crate::files::forget_unstored(&to.db, "f1", &[0, 255, 7]);
    assert_eq!(call(&mut to, "POST", "app-import/finish", "").unwrap_err().1, "import_incomplete");
    put_file(&to, &owner_actor(), "f1", &[0, 255, 7]).unwrap();
    call(&mut to, "POST", "app-import/finish", "").unwrap();
}

#[test]
fn a_cancelled_import_leaves_the_empty_app_as_it_was() {
    let (_, file) = source();
    let (mut to, files) = app(None);
    users::create(&to.db, "ann", "correct horse battery", Scope::Owner).unwrap();
    crate::audit_checked(&to.db, "_users", "ann", "before").unwrap();
    let tables = |app: &App| {
        let mut names: Vec<String> = table_names(&app.db).unwrap().into_iter().collect();
        names.sort();
        names.into_iter().map(|t| (t.clone(), dump(app, &t))).collect::<Vec<_>>()
    };
    let before = tables(&to);
    call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap();
    send_all(&mut to, &file);
    // somebody signs up meanwhile
    users::create(&to.db, "new", "correct horse battery", Scope::Use).unwrap();
    assert_eq!(call(&mut to, "DELETE", "app-import", "").unwrap(), json!({"left": 0}));
    assert!(files.0.borrow().is_empty());
    assert!(users::exists(&to.db, "new"));
    to.db.execute("DELETE FROM _users WHERE name = 'new'", []).unwrap();
    for (b, a) in before.iter().zip(tables(&to).iter()) {
        assert_eq!(b, a);
    }
    assert_eq!(call(&mut to, "DELETE", "app-import", "").unwrap_err().1, "no_import");
    // and it can start again
    call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap();
    send_all(&mut to, &file);
    call(&mut to, "POST", "app-import/finish", "").unwrap();
}

#[test]
fn a_cancel_with_many_files_takes_more_than_one_request() {
    let (from, _) = source();
    for n in 0..250 {
        let id = format!("x{n}");
        from.db.execute("INSERT INTO _files (id, name, mime, size, sha256, uploaded_by, created_at) VALUES (?1, 'x', 'text/plain', 1, 'x', 'bob', 'now')", params![id]).unwrap();
        from.files.as_ref().unwrap().put(&id, b"x").unwrap();
    }
    let mut file = File::default();
    export(&from, &mut file).unwrap();
    let (mut to, files) = app(None);
    call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap();
    send_all(&mut to, &file);
    assert_eq!(call(&mut to, "DELETE", "app-import", "").unwrap(), json!({"left": 51}));
    for (method, path) in [("PUT", "app-import/parts/0"), ("POST", "app-import/finish")] {
        assert_eq!(call(&mut to, method, path, "").unwrap_err().1, "import_cancelled");
    }
    assert_eq!(put_file(&to, &owner_actor(), "x1", b"x").unwrap_err().1, "import_cancelled");
    assert_eq!(call(&mut to, "DELETE", "app-import", "").unwrap(), json!({"left": 0}));
    assert!(files.0.borrow().is_empty() && !running(&to.db));
}

#[test]
fn only_a_signed_in_owner_moves_an_app() {
    let (mut from, file) = source();
    let (mut to, _) = app(None);
    let mut editor = owner_actor();
    editor.scope = Scope::Use;
    let mut key = owner_actor();
    key.key = true;
    let start = file.start().to_string();
    for actor in [&editor, &key] {
        for (method, path, body) in [("GET", "", ""), ("POST", "", start.as_str()), ("PUT", "/parts/0", ""), ("POST", "/finish", ""), ("DELETE", "", "")] {
            assert_eq!(crate::route(&mut to, actor, method, &format!("/api/v1/app-import{path}"), body).unwrap_err().0, 403, "{method} {path}");
        }
        assert_eq!(put_file(&to, actor, "f1", b"x").unwrap_err().0, 403);
        assert_eq!(crate::route(&mut from, actor, "GET", "/api/v1/app-export", "").unwrap_err().0, 403);
    }
    assert!(!running(&to.db));
    assert!(call(&mut from, "GET", "app-export", "").unwrap()["file"].as_str().unwrap().starts_with("shop-"));
    assert_eq!(call(&mut to, "GET", "app-export", "").unwrap_err().1, "empty_app");
    assert_eq!(call(&mut from, "POST", "app-import", &start).unwrap_err().1, "workspace_exists");
}

#[test]
fn a_file_that_does_not_fit_is_refused_before_anything_comes_in() {
    let (_, file) = source();
    let (mut to, _) = app(None);
    let good = file.start();
    let cases: Vec<(&str, Value, &str)> = vec![
        ("/manifest/format", json!("zip"), "invalid_file"),
        ("/manifest/format_version", json!(2), "update_first"),
        ("/manifest/engine", json!("99.0.0"), "update_first"),
        ("/manifest/contract_sha256", json!("0"), "invalid_file"),
        ("/manifest/files/largest", json!(PIECE_MAX + 1), "file_too_large"),
        ("/manifest/parts/0/table", json!("_keys"), "invalid_file"),
        ("/manifest/parts/0/table", json!("sqlite_master"), "invalid_file"),
        ("/manifest/records", json!(-1), "invalid_file"),
        ("/contract", json!("app: {}"), "invalid_file"),
    ];
    for (at, value, code) in cases {
        let mut b = good.clone();
        *b.pointer_mut(at).unwrap() = value;
        assert_eq!(call(&mut to, "POST", "app-import", &b.to_string()).unwrap_err().1, code, "{at}");
        assert!(!running(&to.db));
    }
    // limits hold for what comes in too, whatever the manifest says
    limits::configure(&to.db, true, |k| (k == "BASEWRIGHT_MAX_RECORDS").then(|| "1".into()), |_| {}).unwrap();
    assert_eq!(call(&mut to, "POST", "app-import", &good.to_string()).unwrap_err().1, "limit_reached");
    let mut less = good.clone();
    less["manifest"]["records"] = json!(1);
    call(&mut to, "POST", "app-import", &less.to_string()).unwrap();
    let parts = |n: usize| (format!("app-import/parts/{n}"), file.text(&format!("parts/{n:06}.jsonl")));
    let (path, body) = parts(file.part_of("Customer"));
    call(&mut to, "PUT", &path, &body).unwrap();
    let (path, body) = parts(file.part_of("Order"));
    assert_eq!(call(&mut to, "PUT", &path, &body).unwrap_err().1, "limit_reached");
    assert_eq!(count(&to, "SELECT COUNT(*) FROM \"Order\""), 0);
}

#[test]
fn a_part_can_only_hold_what_its_table_has() {
    let bad = [
        ("Customer", "[\"id\",\"data\",\"x\"]\n[\"a\",\"{}\",1]\n"),
        ("Customer", "[\"id\",\"data\",\"data\"]\n[\"a\",\"{}\",\"{}\"]\n"),
        ("Customer", "[\"id\",\"data\",\"version\"]\n[\"a\",\"{}\"]\n"),
        ("Customer", "[\"id\",\"data\"]\n[\"a\",\"no\"]\n"),
        ("Customer", "[\"id\",\"data\"]\n[[1],\"{}\"]\n"),
        ("Customer", "nothing"),
        ("_app_files", "[\"id\",\"sha256\",\"size\"]\n[\"../x\",\"0\",1]\n"),
        ("_users", "[\"name\",\"role\",\"hash\"]\n[\"eve\",\"owner\",\"x\"]\n"),
    ];
    for (table, part) in bad {
        let (_, file) = source();
        let n = file.part_of(table);
        let file = file.with_part(n, part);
        let (mut to, _) = app(None);
        call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap();
        assert_eq!(call(&mut to, "PUT", &format!("app-import/parts/{n}"), part).unwrap_err().1, "invalid_part", "{part}");
        assert_eq!(count(&to, "SELECT COUNT(*) FROM Customer"), 0);
    }
}

#[test]
fn a_file_goes_in_as_bytes_over_http() {
    let (_, file) = source();
    let (mut to, files) = app(None);
    call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap();
    let n = file.part_of(FILES);
    call(&mut to, "PUT", &format!("app-import/parts/{n}"), &file.text(&format!("parts/{n:06}.jsonl"))).unwrap();
    let mut server = Server::new(to, "http://127.0.0.1:8000", true, true);
    let mut put = |body: &[u8]| {
        server.handle(&Request { method: "PUT".into(), path: "/api/v1/app-import/files/f1".into(), query: String::new(), body: body.into(), headers: vec![("Host".into(), "127.0.0.1:8000".into())], peer_loopback: true, peer_ip: None }).status
    };
    assert_eq!((put(&[0, 255, 8]), put(&[0, 255, 7])), (422, 200));
    assert_eq!(files.0.borrow()["f1"], [0, 255, 7]);
    assert_eq!(body_limit("PUT", "/api/v1/app-import/files/f1"), Some(PIECE_MAX));
    assert_eq!((body_limit("POST", "/api/v1/app-import/files/f1"), body_limit("PUT", "/api/v1/files")), (None, None));
}

#[test]
fn large_tables_are_cut_into_parts() {
    let (from, _) = source();
    from.db.transaction(|| (0..4500).try_for_each(|n| from.db.execute("INSERT INTO \"Order\" (id, data, version, created_at, updated_at) VALUES (?1, '{\"total\":1}', 1, 'a', 'a')", params![format!("o{n}")]).map(|_| ()))).unwrap().unwrap();
    let mut file = File::default();
    let m = export(&from, &mut file).unwrap();
    let rows: Vec<&Value> = m["parts"].as_array().unwrap().iter().filter(|p| p["table"] == "Order").map(|p| &p["rows"]).collect();
    assert_eq!(rows, [2000, 2000, 501]);
    let (mut to, _) = app(None);
    call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap();
    send_all(&mut to, &file);
    call(&mut to, "POST", "app-import/finish", "").unwrap();
    assert_eq!(dump(&from, "Order"), dump(&to, "Order"));
}

#[test]
fn an_account_here_is_not_taken_for_a_digital_employee() {
    let (_, file) = source();
    let (mut to, _) = app(None);
    users::create(&to.db, "helper", "correct horse battery", Scope::Owner).unwrap();
    let e = call(&mut to, "POST", "app-import", &file.start().to_string()).unwrap_err();
    assert_eq!((e.0, e.1), (409, "name_taken"), "{e:?}");
    assert!(!running(&to.db));
    assert_eq!(text(&to, "SELECT role FROM _users WHERE name = 'helper'"), "owner");
}
