//! Basewright on Cloudflare: the portable core compiled to WebAssembly, running
//! inside a Durable Object whose built-in SQLite database holds the workspace.
//!
//! One Durable Object is one workspace: a single, always-consistent instance,
//! which is exactly the model the native program has with its SQLite file.
//! The Worker's fetch handler only forwards each request to that object.
use basewright_core::connectors::sending;
use basewright_core::db::{Backend, Cell, Db, DbErr, Dialect, Param, Row};
use basewright_core::files::FileStore;
use basewright_core::http::{Request as CoreRequest, Server};
use basewright_core::{auth, changes, ensure_tables, oauth, params, users, App};
use serde_json::{json, Value};
use futures_util::future::{select, Either};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::{poll_fn, Future};
use std::ops::Range;
use std::rc::Rc;
use std::task::Poll;
use worker::wasm_bindgen::{self, prelude::wasm_bindgen, JsCast, JsValue};
use worker::wasm_bindgen_futures::JsFuture;
use worker::*;

mod backup;
mod calendars;
mod mail;
mod push;
mod staff;

/// The R2 bucket binding that turns attachments on. Without it, file routes
/// answer 501 files_not_configured; the contract does not change either way.
const FILES_BINDING: &str = "FILES";
/// How often the alarm looks for other due work while a model is thinking.
const LOOK: std::time::Duration = std::time::Duration::from_secs(1);
/// After a change, work of the digital employees that is due this soon sets the alarm.
const SOON_MS: u64 = 60_000;

/// A file change the core asked for during one request. R2 can only be
/// reached asynchronously, so the Durable Object carries these out after the
/// core has answered and before the reply is sent.
#[cfg_attr(test, derive(Debug, PartialEq))]
enum FileOp {
    Put(String, Vec<u8>),
    /// These bytes of the request's own body. A file may be a fifth of the
    /// Worker's 128 MB, so an upload is not copied, only pointed at.
    Body(String, Range<usize>),
    Delete(String),
}

/// How often one request or slice of automations may ask for more bytes from
/// R2 and be run again. One round is the rule; a document that only the
/// finished record can tell may need the next.
const FETCH_ROUNDS: usize = 5;

/// Ends a transaction for the files asked for inside it: `queue` holds those,
/// `before` the earlier ones. An undone one leaves no trace in R2 either.
fn settle_files(queue: &mut Vec<FileOp>, mut before: Vec<FileOp>, kept: bool) {
    if kept {
        before.append(queue);
    }
    *queue = before;
}

/// The bytes of one upload. A body that is a single file is handed over, not copied.
fn from_body(body: &mut Vec<u8>, part: Range<usize>, only: bool) -> Vec<u8> {
    if only && part == (0..body.len()) {
        return std::mem::take(body);
    }
    body[part].to_vec()
}

#[test]
fn an_upload_is_pointed_at_and_not_copied() {
    let ops = Rc::new(RefCell::new(vec![]));
    let mut body = b"--one--two".to_vec();
    let at = Rc::new(std::cell::Cell::new(place(&body)));
    let store = R2Store(ops.clone(), Rc::default(), at.clone());
    store.put("whole", &body).unwrap();
    store.put("part", &body[2..5]).unwrap();
    store.put("made", b"document").unwrap();
    store.put("empty", b"").unwrap();
    store.put("dropped", &body[7..]).unwrap();
    store.delete("dropped").unwrap();
    store.delete("old").unwrap();
    let expected = [
        FileOp::Body("whole".into(), 0..10),
        FileOp::Body("part".into(), 2..5),
        FileOp::Put("made".into(), b"document".to_vec()),
        FileOp::Put("empty".into(), vec![]),
        FileOp::Delete("old".into()),
    ];
    assert_eq!(*ops.borrow(), expected);
    // the next request's body may lie in the same place
    at.set(NO_BODY);
    store.put("later", &body).unwrap();
    assert_eq!(ops.borrow().last(), Some(&FileOp::Put("later".into(), body.clone())));

    assert_eq!(from_body(&mut body, 2..5, true), b"one");
    assert_eq!(from_body(&mut body, 0..10, false), b"--one--two");
    let place = body.as_ptr();
    let whole = from_body(&mut body, 0..10, true);
    assert_eq!((whole.as_ptr(), whole.len(), body.len()), (place, 10, 0));
}

#[test]
fn files_of_an_undone_transaction_are_forgotten() {
    let earlier = || vec![FileOp::Body("upload".into(), 0..1)];
    let inside = || vec![FileOp::Put("invoice".into(), vec![2]), FileOp::Delete("old".into())];
    let mut queue = inside();
    settle_files(&mut queue, earlier(), false);
    assert_eq!(queue, earlier());
    let mut queue = inside();
    settle_files(&mut queue, earlier(), true);
    assert_eq!(queue, earlier().into_iter().chain(inside()).collect::<Vec<_>>());
}

/// Bytes read from R2 that the core needs inside a request (assets and
/// images that a document embeds). Every stored object is written once under
/// a new id and never changed, so a copy is good for as long as it is kept.
#[derive(Default)]
struct Fetched {
    bytes: HashMap<String, Vec<u8>>,
    total: usize,
    /// Ids the core asked for that were not here. If the core refused the
    /// request for them (`fetch_needed`, keeping nothing it wrote), they are
    /// fetched and the request is run again.
    wanted: Vec<String>,
    /// Ids R2 did not have when fetched: read answers that they are missing
    /// (no second fetch, no second run).
    missing: std::collections::HashSet<String>,
}

/// Keep at most this much in memory; past it the copies are dropped and fetched again when needed.
const FETCHED_MAX: usize = 32 * 1024 * 1024;

/// Where the body of the request lies that the core is working on: its first
/// address and the one after its last. Only compared with, never read.
type BodyAt = Rc<std::cell::Cell<(usize, usize)>>;
const NO_BODY: (usize, usize) = (0, 0);

fn place(bytes: &[u8]) -> (usize, usize) {
    let start = bytes.as_ptr() as usize;
    (start, start + bytes.len())
}

/// Uploaded files in R2, one object per file, named by the file's id.
struct R2Store(Rc<RefCell<Vec<FileOp>>>, Rc<RefCell<Fetched>>, BodyAt);

impl FileStore for R2Store {
    /// Bytes the core needs itself. Only what is already fetched can be
    /// answered here (R2 is asynchronous); anything else is noted, and the
    /// Durable Object fetches it and runs the request again.
    fn read(&self, id: &str) -> std::result::Result<Vec<u8>, String> {
        let mut f = self.1.borrow_mut();
        if let Some(b) = f.bytes.get(id) {
            return Ok(b.clone());
        }
        if f.missing.contains(id) {
            return Err("its stored copy is missing from file storage (R2)".to_string());
        }
        if !f.wanted.iter().any(|w| w == id) {
            f.wanted.push(id.to_string());
        }
        Err("its bytes are being fetched from R2".to_string())
    }
    fn fetching(&self, id: &str) -> bool {
        self.1.borrow().wanted.iter().any(|w| w == id)
    }
    fn put(&self, id: &str, bytes: &[u8]) -> std::result::Result<(), String> {
        let ((first, last), (start, end)) = (self.2.get(), place(bytes));
        let op = if !bytes.is_empty() && first <= start && end <= last {
            FileOp::Body(id.to_string(), start - first..end - first)
        } else {
            FileOp::Put(id.to_string(), bytes.to_vec())
        };
        self.0.borrow_mut().push(op);
        Ok(())
    }
    /// Served by the Durable Object from R2, after the core's checks.
    fn get(&self, _id: &str) -> std::result::Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
    fn delete(&self, id: &str) -> std::result::Result<(), String> {
        let mut ops = self.0.borrow_mut();
        // a put this request queued (a kept document of a write that was then
        // refused) is simply dropped: nothing reaches R2
        let before = ops.len();
        ops.retain(|op| !matches!(op, FileOp::Put(p, _) | FileOp::Body(p, _) if p == id));
        if ops.len() == before {
            ops.push(FileOp::Delete(id.to_string()));
        }
        Ok(())
    }
}

fn json_error(status: u16, code: &str, message: &str) -> Result<Response> {
    Ok(Response::from_json(&json!({"error": {"code": code, "message": message, "field": null}}))?.with_status(status))
}

fn db_err(e: worker::Error) -> DbErr {
    DbErr { message: e.to_string(), no_rows: false }
}

/// The most values Durable Object SQLite binds in one statement.
const MAX_BOUND: usize = 100;

/// The statement and its values as Durable Object SQL takes them. More than it
/// can bind (a page of linked records read at once) go in as one JSON list.
fn bindings(sql: &str, params: &[Param]) -> (String, Vec<SqlStorageValue>) {
    let mut values = vec![];
    let plain = placeholders(sql, |n| {
        values.push(match params.get(n.wrapping_sub(1)) {
            Some(Param::Int(v)) => SqlStorageValue::Integer(*v),
            Some(Param::Text(s)) => SqlStorageValue::String(s.clone()),
            Some(Param::Null) | None => SqlStorageValue::Null,
        });
        "?".to_string()
    });
    if values.len() <= MAX_BOUND {
        return (plain, values);
    }
    let list: Vec<Value> = params.iter().map(|p| match p {
        Param::Int(v) => json!(v),
        Param::Text(s) => json!(s),
        Param::Null => Value::Null,
    }).collect();
    let packed = placeholders(sql, |n| format!("json_extract(?1, '$[{}]')", n.wrapping_sub(1)));
    (packed, vec![SqlStorageValue::String(Value::Array(list).to_string())])
}

#[test]
fn long_lists_are_bound_as_one_value() {
    let sql = |n: usize| format!("SELECT '?1' FROM t WHERE a = ?2 AND id IN ({})", (1..=n).map(|i| format!("?{i}")).collect::<Vec<_>>().join(","));
    let params: Vec<Param> = (0..100).map(|i| match i {
        0 => Param::Text("it's".into()),
        1 => Param::Null,
        _ => Param::Int(i),
    }).collect();
    let (short, values) = bindings(&sql(99), &params);
    assert!(short.starts_with("SELECT '?1' FROM t WHERE a = ? AND id IN (?,?,"), "{short}");
    assert_eq!(values.len(), 100);
    // one more use of a value is one more to bind
    let (long, values) = bindings(&sql(100), &params);
    assert!(long.starts_with("SELECT '?1' FROM t WHERE a = json_extract(?1, '$[1]') AND id IN (json_extract(?1, '$[0]'),"), "{long}");
    assert!(long.ends_with("json_extract(?1, '$[99]'))"), "{long}");
    let [SqlStorageValue::String(list)] = values.as_slice() else { panic!("one value") };
    assert!(list.starts_with("[\"it's\",null,2,"), "{list}");
}

/// The core writes `?1, ?2, ...`. Rewrites each one outside quotes.
fn placeholders(sql: &str, mut write: impl FnMut(usize) -> String) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                out.push(c);
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                out.push(c);
            }
            None if c == '?' && chars.get(i + 1).map(|d| d.is_ascii_digit()).unwrap_or(false) => {
                let mut n = 0usize;
                while let Some(d) = chars.get(i + 1).and_then(|d| d.to_digit(10)) {
                    n = n * 10 + d as usize;
                    i += 1;
                }
                out.push_str(&write(n));
            }
            None => out.push(c),
        }
        i += 1;
    }
    out
}

struct DurableSqlite {
    sql: SqlStorage,
    storage: Storage,
    file_ops: Rc<RefCell<Vec<FileOp>>>,
}

fn open_db(state: &State, file_ops: &Rc<RefCell<Vec<FileOp>>>) -> Db {
    let storage = state.storage();
    Db::new(Box::new(DurableSqlite { sql: storage.sql(), storage, file_ops: file_ops.clone() }))
}

// worker 0.9 has no transactionSync method.
#[wasm_bindgen::prelude::wasm_bindgen(wasm_bindgen = worker::wasm_bindgen)]
extern "C" {
    type SyncTransactions;
    #[wasm_bindgen(method, catch, js_name = transactionSync)]
    fn transaction_sync(
        this: &SyncTransactions,
        work: &mut dyn FnMut() -> std::result::Result<(), JsValue>,
    ) -> std::result::Result<(), JsValue>;
}

// Index writes inflate the cursor count. Schema statements can report writes
// while changes() still holds the count from an earlier statement.
fn changed_rows(
    sql: &str,
    written: usize,
    changes: impl FnOnce() -> std::result::Result<usize, DbErr>,
) -> std::result::Result<usize, DbErr> {
    let verb = sql.split_whitespace().next().unwrap_or_default();
    if written == 0
        || ["CREATE", "ALTER", "DROP"]
            .iter()
            .any(|op| verb.eq_ignore_ascii_case(op))
    {
        return Ok(0);
    }
    changes()
}

#[test]
fn direct_changes_only() {
    for (sql, written) in [
        ("", 0),
        ("SELECT 1", 0),
        ("PRAGMA table_info(t)", 0),
        ("DELETE FROM t WHERE id='missing'", 0),
        ("CREATE TABLE t (id TEXT)", 2),
        ("  \n\taLtEr TABLE t ADD v", 2),
        ("drop table t", 2),
    ] {
        let count = changed_rows(sql, written, || panic!("unexpected query for {sql}"));
        assert_eq!(count.unwrap(), 0);
    }
    let delete = "WITH c AS (SELECT 1) DELETE FROM t WHERE id IN (SELECT * FROM c)";
    assert_eq!(changed_rows(delete, 4, || Ok(1)).unwrap(), 1);
    assert_eq!(
        changed_rows("insert into t values (1)", 3, || Ok(1)).unwrap(),
        1
    );
    assert_eq!(changed_rows("Update t set v=1", 6, || Ok(2)).unwrap(), 2);
    assert_eq!(
        changed_rows("REPLACE INTO t VALUES (1)", 1, || Ok(0)).unwrap(),
        0
    );
    let failed = changed_rows("DELETE FROM t", 2, || {
        basewright_core::db::fail("query failed")
    });
    assert!(failed.is_err());
}

impl DurableSqlite {
    fn run(&self, sql: &str, params: &[Param]) -> std::result::Result<SqlCursor, DbErr> {
        let (sql, values) = bindings(sql, params);
        self.sql.exec(&sql, values).map_err(db_err)
    }

    fn drain(&self, sql: &str, params: &[Param]) -> std::result::Result<usize, DbErr> {
        if sql.trim().is_empty() {
            return Ok(0);
        }
        let cursor = self.run(sql, params)?;
        for row in cursor.raw() {
            row.map_err(db_err)?;
        }
        Ok(cursor.rows_written())
    }
}

impl Backend for DurableSqlite {
    fn size(&self) -> Option<i64> {
        Some(self.sql.database_size() as i64)
    }
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }
    fn transactional(&self) -> bool {
        true
    }
    /// By the alarm (`calendars`).
    fn calendars(&self) -> bool {
        true
    }
    /// By the alarm (`mail`).
    fn sends(&self) -> bool {
        true
    }
    /// A Durable Object refuses `BEGIN` and `ROLLBACK` as SQL. Its own call
    /// keeps what the work wrote unless the work throws.
    fn scoped(&self, work: &mut dyn FnMut() -> bool) -> Option<std::result::Result<(), DbErr>> {
        #[derive(PartialEq)]
        enum Work {
            NotRun,
            Started,
            Kept,
            Undone,
        }
        const UNDO: &str = "basewright: undo";
        let mut state = Work::NotRun;
        let before = std::mem::take(&mut *self.file_ops.borrow_mut());
        // A panic is thrown on below, so nothing it left half done is seen again.
        let mut run = std::panic::AssertUnwindSafe((work, &mut state));
        let storage: &SyncTransactions = self.storage.as_raw().unchecked_ref();
        let result = storage.transaction_sync(&mut move || {
            let (work, state) = &mut *run;
            **state = Work::Started;
            let keep = work();
            **state = if keep { Work::Kept } else { Work::Undone };
            if keep { Ok(()) } else { Err(UNDO.into()) }
        });
        settle_files(&mut self.file_ops.borrow_mut(), before, result.is_ok());
        Some(match result {
            Ok(()) => Ok(()),
            // Not an error of the database: the work itself broke off.
            Err(e) if state == Work::Started => wasm_bindgen::throw_val(e),
            Err(e) if state == Work::Undone && e.as_string().as_deref() == Some(UNDO) => Ok(()),
            Err(e) => Err(db_err(e.into())),
        })
    }
    fn execute(&self, sql: &str, params: &[Param]) -> std::result::Result<usize, DbErr> {
        let written = self.drain(sql, params)?;
        changed_rows(sql, written, || {
            let rows = self.query("SELECT changes()", &[])?;
            if let [row] = rows.as_slice() {
                let n: i64 = row.get(0)?;
                if let Ok(count) = usize::try_from(n) {
                    return Ok(count);
                }
            }
            basewright_core::db::fail("invalid changes() result")
        })
    }
    fn execute_batch(&self, sql: &str) -> std::result::Result<(), DbErr> {
        self.drain(sql, &[]).map(|_| ())
    }
    fn query(&self, sql: &str, params: &[Param]) -> std::result::Result<Vec<Row>, DbErr> {
        let mut out = vec![];
        for row in self.run(sql, params)?.raw() {
            out.push(Row(row
                .map_err(db_err)?
                .into_iter()
                .map(|v| match v {
                    SqlStorageValue::Null | SqlStorageValue::Blob(_) => Cell::Null,
                    SqlStorageValue::Boolean(b) => Cell::Int(b as i64),
                    SqlStorageValue::Integer(i) => Cell::Int(i),
                    // JavaScript has one number type: whole numbers come back as floats
                    SqlStorageValue::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Cell::Int(f as i64),
                    SqlStorageValue::Float(f) => Cell::Real(f),
                    SqlStorageValue::String(s) => Cell::Text(s),
                })
                .collect()));
        }
        Ok(out)
    }
}

// worker 0.9 exposes the underlying storage but has no bookmark method.
async fn current_bookmark(storage: &Storage) -> Option<String> {
    let raw = storage.as_raw();
    let method = js_sys::Reflect::get(raw, &"getCurrentBookmark".into())
        .ok()?
        .dyn_into::<js_sys::Function>().ok()?;
    let promise = method.call0(raw).ok()?.dyn_into::<js_sys::Promise>().ok()?;
    let mut bookmark = JsFuture::from(promise);
    // Leave ample room before blockConcurrencyWhile's 30-second reset.
    let mut timeout = Delay::from(std::time::Duration::from_secs(5));
    poll_fn(|cx| {
        if let Poll::Ready(value) = std::pin::Pin::new(&mut bookmark).poll(cx) {
            return Poll::Ready(value.ok().and_then(|v| v.as_string()));
        }
        std::pin::Pin::new(&mut timeout).poll(cx).map(|_| None)
    })
    .await
}

#[durable_object]
pub struct Workspace {
    state: State,
    env: Env,
    server: RefCell<Option<Server>>,
    version_checked: Rc<std::cell::Cell<bool>>,
    file_ops: Rc<RefCell<Vec<FileOp>>>,
    fetched: Rc<RefCell<Fetched>>,
    body_at: BodyAt,
    /// Is the alarm set for the first backup? From then on each alarm sets the next.
    backup_armed: std::cell::Cell<bool>,
    mail: RefCell<Option<Rc<mail::Mail>>>,
    staff: RefCell<Option<Rc<staff::Staff>>>,
    calendars: RefCell<Option<Rc<calendars::Calendars>>>,
}

impl Workspace {
    /// Open the workspace the first time this object is asked for anything.
    fn open(&self) -> std::result::Result<Server, String> {
        basewright_core::set_logger(|message| console_error!("basewright: {}", message));
        let db = open_db(&self.state, &self.file_ops);
        auth::ensure(&db)?;
        oauth::ensure(&db)?;
        users::ensure(&db)?;
        changes::ensure(&db)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS _worker_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);").map_err(|e| e.to_string())?;
        // The database is the only store here, so it is the source of truth for the contract.
        let contract = match changes::current_yaml(&db) {
            Some(yaml) => changes::parse_and_check(&yaml).map_err(|e| e.join("\n"))?,
            None => Value::Null,
        };
        ensure_tables(&db, &contract)?;
        let setting = |key: &str| basewright_core::env::get_with(key, |name| {
            self.env.secret(name).ok().map(|v| v.to_string()).or_else(|| self.env.var(name).ok().map(|v| v.to_string()))
        });
        basewright_core::push::configure(setting);
        if push::ensure_keys(&db).is_err() {
            console_error!("Could not make the push key. Push notifications are disabled.");
        }
        let public_url = setting("BASEWRIGHT_PUBLIC_URL").unwrap_or_default();
        // backups are on when the Worker has a second bucket bound as BACKUPS
        basewright_core::hosted_backup::configure(self.env.bucket(backup::BINDING).ok().map(|_| basewright_core::hosted_backup::Settings::load(setting, |why| console_error!("{}", why))));
        // attachments are on when the Worker has an R2 bucket bound as FILES
        let files: Option<Rc<dyn FileStore>> = self.env.bucket(FILES_BINDING).ok().map(|_| Rc::new(R2Store(self.file_ops.clone(), self.fetched.clone(), self.body_at.clone())) as Rc<dyn FileStore>);
        let app = App { db, contract, contract_path: "contract.yaml".to_string(), throttle: users::Throttle::default(), files };
        let mut server = Server::new(app, &public_url, false, true);
        server.links = users::links::Settings::load(setting)
            .unwrap_or_else(|why| { console_error!("Sign-in links disabled: {}", why); None });
        server.app_title = basewright_core::first_app::host_title(setting("BASEWRIGHT_APP_TITLE").as_deref());
        basewright_core::limits::configure(&server.app.db, server.links.is_some(), setting, |msg| console_error!("{}", msg))?;
        if server.links.as_ref().is_some_and(|s| !s.home_configured()) && setting("BASEWRIGHT_LINK_HOME").is_some() {
            console_error!("BASEWRIGHT_LINK_HOME needs an HTTPS address (HTTP only on loopback)");
        }
        let pace = basewright_core::env::get_with("BASEWRIGHT_LIVE_POLL_SECONDS", |name| self.env.var(name).ok());
        server.poll_seconds = basewright_core::live::poll_seconds(pace.map(|v| v.to_string()).as_deref(), |message| console_error!("{}", message));
        // The first admin must present a setup code, because a Worker is public
        // from the moment it is deployed. Set it yourself as the secret
        // BASEWRIGHT_SETUP_CODE, or read the generated one from the Worker's logs.
        // Only generated codes are kept in the database across restarts.
        let supplied = basewright_core::env::get_with("BASEWRIGHT_SETUP_CODE", |name| self.env.secret(name).ok()).map(|s| s.to_string());
        let stored = server.app.db.query_row("SELECT value FROM _worker_meta WHERE key = 'setup_code'", params![], |r| r.get::<_, String>(0)).ok();
        let choice = users::choose_setup_code(supplied.as_deref(), stored, server.setup_code, users::claimed(&server.app.db).unwrap_or(true));
        server.setup_code = choice.code;
        if choice.store {
            let _ = server.app.db.execute("INSERT INTO _worker_meta (key, value) VALUES ('setup_code', ?1)", params![server.setup_code]);
        }
        if let Some(line) = choice.line {
            console_log!("{}", line);
        }
        let file_max = if server.app.files.is_some() { (self.max_upload_mb() * 1024.0 * 1024.0) as u64 } else { 0 };
        let private = Rc::new(mail::Private::open(Rc::new(open_db(&self.state, &self.file_ops)), setting)?);
        let mail = Rc::new(mail::Mail::open(private.clone(), file_max, setting)?);
        let staff = Rc::new(staff::Staff::open(Rc::new(open_db(&self.state, &self.file_ops)), setting)?);
        server.agents = Some(staff::Staff::host(&staff));
        *self.staff.borrow_mut() = Some(staff);
        server.connectors = Some(mail::Mail::host(&mail));
        let calendars = Rc::new(calendars::Calendars::open(private, mail.in_use(), setting)?);
        server.calendars = Some(calendars::Calendars::desk(&calendars));
        *self.mail.borrow_mut() = Some(mail);
        *self.calendars.borrow_mut() = Some(calendars);
        Ok(server)
    }
}

impl Workspace {
    /// Reads objects from R2 into memory for the core (see `Fetched`).
    async fn fetch_into_memory(&self, ids: Vec<String>) {
        let missing: Vec<String> = ids.into_iter().filter(|id| !self.fetched.borrow().bytes.contains_key(id)).collect();
        if missing.is_empty() {
            return;
        }
        let Ok(bucket) = self.env.bucket(FILES_BINDING) else { return };
        for id in missing {
            let got = match bucket.get(&id).execute().await {
                Ok(Some(obj)) => match obj.body() {
                    Some(body) => body.bytes().await.ok(),
                    None => None,
                },
                _ => None,
            };
            let Some(bytes) = got else {
                console_error!("basewright: object {} is missing from the R2 bucket (or could not be read); a document that needs it will say so", id);
                self.fetched.borrow_mut().missing.insert(id);
                continue;
            };
            let mut f = self.fetched.borrow_mut();
            if f.total + bytes.len() > FETCHED_MAX {
                f.bytes.clear();
                f.total = 0;
            }
            f.total += bytes.len();
            f.bytes.insert(id, bytes);
        }
    }
}

impl Workspace {
    // Both entry points pass here before any workspace write. Keep the
    // bookmark and synchronous SQL in the same gate. Always resolve it, even
    // on storage errors, since rejecting the callback resets the object.
    async fn note_version(&self) {
        if self.version_checked.get() {
            return;
        }
        let checked = self.version_checked.clone();
        let db = open_db(&self.state, &self.file_ops);
        let storage = self.state.storage();
        let result = self.state.block_concurrency_while(async move {
            if checked.get() {
                return Ok(true);
            }
            let version = env!("CARGO_PKG_VERSION");
            let change = match basewright_core::worker_versions::pending(&db, version) {
                Ok(Some(change)) => change,
                other => {
                    checked.set(true);
                    return Ok(other.is_ok());
                }
            };
            let bookmark = if change.needs_bookmark() {
                current_bookmark(&storage).await
            } else {
                None
            };
            let recorded = change.record(&db, version, bookmark).unwrap_or(false);
            checked.set(true);
            Ok(recorded)
        }).await;
        if !matches!(result, Ok(true)) {
            console_error!("basewright: could not save the upgrade recovery point");
        }
    }

    /// Opens the workspace if this object has not yet.
    async fn ensure_open(&self) -> std::result::Result<(), String> {
        self.note_version().await;
        let mut slot = self.server.borrow_mut();
        if slot.is_none() {
            *slot = Some(self.open()?);
        }
        Ok(())
    }

    /// Carries out the file changes the core asked for, in R2. The database
    /// has already committed: a put that fails is repaired there
    /// (`forget_unstored`) so no row points at a missing object. Returns the
    /// error to report when an upload or asset version had to be removed; a
    /// kept document is moved into its database row and the write stands.
    /// `body` is the request's, for the uploads in it.
    async fn apply_file_ops(&self, bucket: &Bucket, ops: Vec<FileOp>, mut body: Vec<u8>) -> Option<String> {
        let mut failed: Option<String> = None;
        let only = ops.iter().filter(|op| matches!(op, FileOp::Body(..))).count() == 1;
        for op in ops {
            // Only a document made here is needed again when it can't be stored.
            let (id, bytes, kept) = match op {
                FileOp::Put(id, bytes) => (id, bytes.clone(), bytes),
                FileOp::Body(id, part) => (id, from_body(&mut body, part, only), vec![]),
                FileOp::Delete(id) => {
                    let _ = bucket.delete(&id).await;
                    continue;
                }
            };
            if let Err(e) = bucket.put(&id, bytes).execute().await {
                let what = self.server.borrow().as_ref().map(|s| basewright_core::files::forget_unstored(&s.app.db, &id, &kept));
                console_error!("basewright: could not store object {} in R2 ({}): {:?}", id, e, what);
                if !matches!(what, Some(basewright_core::files::Unstored::Document)) && failed.is_none() {
                    failed = Some(format!("could not store the file: {}", e));
                }
            }
        }
        failed
    }

    /// Sends the webhook deliveries that are due (`basewright_core::webhooks`),
    /// a slice at a time: no redirect is followed, and nothing is borrowed while
    /// a delivery is awaited.
    async fn send_webhooks(&self) {
        let due = self.server.borrow().as_ref().map(|s| basewright_core::webhooks::due(&s.app.db, basewright_core::webhooks::SEND_SLICE)).unwrap_or_default();
        for d in due {
            let prepared = {
                let guard = self.server.borrow();
                let Some(s) = guard.as_ref() else { return };
                if !basewright_core::webhooks::claim(&s.app.db, &d) {
                    continue;
                }
                let env = |name: &str| self.env.secret(name).ok().map(|v| v.to_string()).or_else(|| self.env.var(name).ok().map(|v| v.to_string()));
                basewright_core::webhooks::prepare(&s.app.contract, &d, &env, basewright_core::unix_millis() / 1000)
            };
            let outcome = match prepared {
                Ok(p) => match post_webhook(&p).await {
                    Ok(code) => basewright_core::webhooks::outcome_of(code),
                    Err(e) => basewright_core::webhooks::Outcome::Retry(e),
                },
                Err(e) => basewright_core::webhooks::Outcome::Failed(e),
            };
            if let Some(s) = self.server.borrow().as_ref() {
                basewright_core::webhooks::delivered(&s.app.db, &d, outcome);
            }
        }
    }

    /// What is due now except the digital employees' work: automations, pushes, webhooks and mail.
    async fn run_due(&self) {
        // The file changes a slice asks for are taken at once, before anything
        // is awaited: while this waits, a request may run and clear the
        // shared list.
        let mut ops: Vec<FileOp> = vec![];
        for _ in 0..FETCH_ROUNDS {
            let _ = basewright_core::files::take_fetch_refused();
            let slice = self.server.borrow_mut().as_mut().map(|s| s.run_automations(100, 200)).unwrap_or_default();
            ops.append(&mut self.file_ops.borrow_mut());
            let wanted = std::mem::take(&mut self.fetched.borrow_mut().wanted);
            if !(slice.fetch && !wanted.is_empty()) {
                break;
            }
            self.fetch_into_memory(wanted).await;
        }
        if let (false, Ok(bucket)) = (ops.is_empty(), self.env.bucket(FILES_BINDING)) {
            if let Some(e) = self.apply_file_ops(&bucket, ops, vec![]).await {
                console_error!("basewright: an automation's file was not stored: {}", e);
            }
        }
        self.send_pushes().await;
        self.send_webhooks().await;
        // last, the emails that are due and a page of mail: slow mail never holds up a run that is due
        let mail = self.mail.borrow().clone();
        if let Some(mail) = mail {
            mail.tick(self).await;
        }
        let calendars = self.calendars.borrow().clone();
        if let Some(calendars) = calendars {
            calendars.tick(self).await;
        }
        self.look_at_calendars();
        self.work_on_backup().await;
    }

    /// A record may have changed: its calendar push is then due soon.
    fn look_at_calendars(&self) {
        if let Some(calendars) = self.calendars.borrow().as_ref() {
            calendars.look();
        }
    }

    fn max_upload_mb(&self) -> f64 {
        basewright_core::env::get_with("BASEWRIGHT_MAX_UPLOAD_MB", |name| self.env.var(name).ok()).and_then(|v| v.to_string().trim().parse::<f64>().ok()).filter(|n| *n > 0.0).unwrap_or(10.0)
    }

    /// When the alarm next has something to do besides the digital employees' work.
    fn next_due(&self) -> Option<u64> {
        self.server.borrow().as_ref().and_then(|s| {
            let runs = basewright_core::automations::next_due(&s.app.db, &s.app.contract);
            let hooks = basewright_core::webhooks::next_due(&s.app.db);
            let backup = basewright_core::hosted_backup::next_due(&s.app.db, &s.app.contract);
            self.backup_armed.set(backup.is_some());
            let mail = self.mail.borrow().as_ref().and_then(|m| m.next_due(&s.app.contract));
            let calendars = self.calendars.borrow().as_ref().and_then(|c| c.next_due());
            runs.into_iter().chain(basewright_core::push::next_due(&s.app.db)).chain(hooks).chain(mail).chain(calendars).chain(backup).min()
        })
    }

    fn staff_due(&self) -> Option<u64> {
        let (server, staff) = (self.server.borrow(), self.staff.borrow());
        staff.as_ref()?.next_due(&server.as_ref()?.app)
    }

    /// Sets the alarm to when the earliest queued automation run, webhook
    /// delivery, email, mail sync, sign-in check, calendar push, backup or work of a digital employee is due.
    async fn schedule_automations(&self) {
        if let Some(at) = self.next_due().into_iter().chain(self.staff_due()).min() {
            let offset = (at as i64 - basewright_core::unix_millis() as i64).max(0);
            if let Err(e) = self.state.storage().set_alarm(offset).await {
                console_error!("basewright: could not set the automation alarm: {}", e);
            }
        }
    }
}

// A crash (a panic, no memory or stack left) ends the program, but not the object it ran for: every request that was
// under way would wait for an answer that never comes, for as long as its caller does. Ending the object too answers
// them all with an error at once, and the next request opens a new one. In JavaScript, because after a crash nothing
// of the program itself can run. The runtime library listens first: it logs the crash and starts the program again.
#[wasm_bindgen(inline_js = "
let object;
function crashed({ error }) {
    // The last is the library's own word for a call to JavaScript that failed where the program can't go on.
    if (error instanceof WebAssembly.RuntimeError || error instanceof RangeError || error?.message === 'Critical error')
        object.abort('basewright: the program crashed; the lines before this one say where');
}
export function end_after_a_crash(state) {
    if (!object) addEventListener('error', crashed);
    object = state;
}
")]
extern "C" {
    fn end_after_a_crash(state: &JsValue);
}

impl DurableObject for Workspace {
    fn new(state: State, env: Env) -> Self {
        end_after_a_crash(state.as_raw());
        Workspace { state, env, server: RefCell::new(None), version_checked: Rc::default(), file_ops: Rc::new(RefCell::new(Vec::new())), fetched: Rc::new(RefCell::new(Fetched::default())), body_at: Rc::default(), mail: RefCell::new(None), calendars: RefCell::new(None), staff: RefCell::new(None), backup_armed: std::cell::Cell::new(false) }
    }

    /// Automations: one slice of the queued runs that are due (about 200 ms or
    /// 100 runs), then the alarm is set again for the next one due. A run that
    /// needs file bytes (a document it issues) waits while they are fetched.
    async fn alarm(&self) -> Result<Response> {
        if let Err(e) = self.ensure_open().await {
            return not_open(&e);
        }
        self.run_due().await;
        // A model may think for minutes. What falls due meanwhile is not held up by it.
        let staff = self.staff.borrow().clone();
        if let Some(staff) = staff {
            let mut work = std::pin::pin!(staff.work(self));
            while let Either::Right(_) = select(work.as_mut(), Delay::from(LOOK)).await {
                self.look_at_calendars();
                if self.next_due().is_some_and(|at| at <= basewright_core::unix_millis()) {
                    self.run_due().await;
                }
            }
        }
        // the staff may have changed records that belong on a calendar
        self.look_at_calendars();
        self.schedule_automations().await;
        Response::ok("")
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        if let Err(e) = self.ensure_open().await {
            return not_open(&e);
        }
        // the same cap on request bodies, uploads included, as the native
        // program; a font asset may be larger (`assets::body_limit`). It is
        // held once here and once by the runtime, on its way in and then on
        // its way to R2: a 25 MB file is about 50 MB of the Worker's 128 MB.
        let url = req.url()?;
        let max_mb = self.max_upload_mb();
        let host_max = (max_mb * 1024.0 * 1024.0) as u64;
        basewright_core::files::set_upload_max(host_max);
        let limit = self.server.borrow().as_ref().map(|s| basewright_core::assets::body_limit(&s.app.contract, &req.method().to_string(), url.path(), host_max)).unwrap_or(host_max);
        let max = limit as usize;
        let too_large = || json_error(413, "too_large", &basewright_core::assets::too_large_message(limit, host_max, max_mb));
        if req.headers().get("Content-Length")?.and_then(|v| v.trim().parse::<usize>().ok()).map(|n| n > max).unwrap_or(false) {
            return too_large();
        }
        let body = req.bytes().await.unwrap_or_default();
        if body.len() > max {
            return too_large();
        }
        let mut headers: Vec<(String, String)> = req.headers().entries().collect();
        // a public form's Turnstile mark comes only from here, never from the client
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case(basewright_core::forms::VERIFIED_HEADER));
        let turnstile = self.server.borrow().as_ref().and_then(|s| basewright_core::forms::turnstile_for(&s.app.contract, &req.method().to_string(), url.path()).map(|n| n.to_string()));
        if let Some(env_name) = turnstile {
            let ctype = req.headers().get("Content-Type").ok().flatten().unwrap_or_default();
            let secret = self.env.secret(&env_name).ok().map(|v| v.to_string()).or_else(|| self.env.var(&env_name).ok().map(|v| v.to_string())).filter(|v| !v.is_empty());
            if let (Some(secret), Some(token)) = (secret, basewright_core::forms::token(&body, &ctype)) {
                let ip = req.headers().get("CF-Connecting-IP").ok().flatten();
                if turnstile_ok(&secret, &token, ip.as_deref()).await {
                    headers.push((basewright_core::forms::VERIFIED_HEADER.to_string(), url.path()[basewright_core::forms::PREFIX.len()..].to_string()));
                }
            }
        }
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-forwarded-proto")) {
            headers.push(("X-Forwarded-Proto".to_string(), url.scheme().to_string()));
        }
        let mut request = CoreRequest {
            method: req.method().to_string(),
            path: url.path().to_string(),
            query: url.query().unwrap_or("").to_string(),
            body,
            headers,
            // nothing reaches a Worker "from this machine"
            peer_loopback: false,
            // set by Cloudflare itself on a Worker, for the audit log
            peer_ip: req.headers().get("CF-Connecting-IP").ok().flatten(),
        };
        // A write may issue a document, which embeds its assets: fetch those
        // first (only the assets of documents this write may keep, a font
        // only when a layout uses it), so the write does not have to run twice.
        if request.method != "GET" && request.method != "HEAD" {
            let ids = self.server.borrow().as_ref().map(|s| basewright_core::documents::prefetch_file_ids(&s.app.db, &s.app.contract, &request.path)).unwrap_or_default();
            self.fetch_into_memory(ids).await;
        }
        self.list_backups(&request.method, &request.path, &request.body).await;
        let _ = basewright_core::files::take_fetch_refused();
        self.body_at.set(place(&request.body));
        let mut out = self.server.borrow_mut().as_mut().unwrap().handle(&request);
        // The core needed bytes it did not have (a document's images) and
        // refused the request with `fetch_needed`, keeping nothing it wrote, a
        // document number included: fetch them and run it again. A request that
        // was not refused that way is never run again (it may have written),
        // whatever it asked for.
        for _ in 0..FETCH_ROUNDS {
            let wanted = std::mem::take(&mut self.fetched.borrow_mut().wanted);
            if !basewright_core::files::take_fetch_refused() || wanted.is_empty() {
                break;
            }
            self.file_ops.borrow_mut().clear();
            self.body_at.set(NO_BODY);
            self.fetch_into_memory(wanted).await;
            self.body_at.set(place(&request.body));
            out = self.server.borrow_mut().as_mut().unwrap().handle(&request);
        }
        self.body_at.set(NO_BODY);
        let _ = basewright_core::files::take_fetch_refused();
        self.fetched.borrow_mut().wanted.clear();
        // The request asked something of the mail service (a sign-in, a
        // check), which can only be waited for here: get the answer, then
        // run the request again to give it. The core has already checked who asks.
        let mut wake = false;
        let mail = self.mail.borrow().clone();
        if let Some(mail) = mail {
            if let Some(ask) = mail.asked() {
                self.file_ops.borrow_mut().clear();
                let answer = mail.answer(&ask).await;
                mail.give(ask, answer);
                out = self.server.borrow_mut().as_mut().unwrap().handle(&request);
            }
            wake = mail.take_wake();
        }
        // the same for a question to a digital employee's model provider
        let staff = self.staff.borrow().clone();
        if let Some(staff) = staff {
            if let Some(ask) = staff.asked() {
                self.file_ops.borrow_mut().clear();
                let answer = staff.answer(&ask).await;
                staff.give(ask, answer);
                out = self.server.borrow_mut().as_mut().unwrap().handle(&request);
            }
            wake |= staff.take_wake();
        }
        // a change may be what a job waits for, or have made or changed one
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            // Not only what is due by now: the clock can move on while this is
            // worked out, and staff who found nothing to do rest a few seconds.
            let soon = if request.path.starts_with("/api/v1/agents/") { u64::MAX } else { basewright_core::unix_millis() + SOON_MS };
            wake |= self.staff_due().is_some_and(|at| at <= soon);
        }
        // the same for a calendar
        let calendars = self.calendars.borrow().clone();
        if let Some(calendars) = calendars {
            let asked = calendars.asked();
            let look = asked.is_some() || (request.method != "GET" && request.method != "HEAD");
            if let Some(ask) = asked {
                self.file_ops.borrow_mut().clear();
                calendars.answer(self, ask).await;
                out = self.server.borrow_mut().as_mut().unwrap().handle(&request);
            }
            // a record may have changed
            wake |= look && calendars.look();
        }
        // No borrow of the server is held from here on: other requests may run
        // while something is awaited.
        let ops: Vec<FileOp> = std::mem::take(&mut *self.file_ops.borrow_mut());
        // a write that queued automation runs or an email, or a backup someone asked for: the alarm sees to them
        let asked = basewright_core::hosted_backup::take_asked();
        let first_backup = !self.backup_armed.get() && basewright_core::hosted_backup::enabled();
        if basewright_core::automations::take_queued() | basewright_core::push::take_queued() | sending::take_queued() | wake | asked | first_backup {
            self.schedule_automations().await;
        }
        if out.status == 200 && request.method == "GET" && request.path == basewright_core::hosted_backup::DOWNLOAD_PATH {
            return self.send_backup(&out, &request.query).await;
        }
        let body = std::mem::take(&mut request.body);
        let mut stored = None;
        if !ops.is_empty() || out.serve_file.is_some() {
            let bucket = self.env.bucket(FILES_BINDING)?;
            if let Some(msg) = self.apply_file_ops(&bucket, ops, body).await {
                return json_error(500, "file_store_error", &msg);
            }
            // a public image at one of its `sizes`: the kept copy, else scaled now and kept
            if let (Some(id), Some(w), 200) = (out.serve_file.clone(), out.serve_width, out.status) {
                let key = basewright_core::media::variant_key(&id, w);
                let kept = match bucket.get(&key).execute().await {
                    Ok(Some(obj)) => match obj.body() {
                        Some(b) => b.bytes().await.ok(),
                        None => None,
                    },
                    _ => None,
                };
                let made = match kept {
                    Some(b) => Some(b),
                    None => match bucket.get(&id).execute().await {
                        Ok(Some(obj)) => match obj.body() {
                            Some(b) => match b.bytes().await {
                                Ok(original) => match basewright_core::media::resize(&original, &out.content_type, w) {
                                    Ok(small) => {
                                        if let Err(e) = bucket.put(&key, small.clone()).execute().await {
                                            console_error!("basewright: could not keep the {}px copy of {} in R2: {}", w, id, e);
                                        }
                                        Some(small)
                                    }
                                    Err(e) => {
                                        console_error!("basewright: serving {} as uploaded, not at {}px: {}", id, w, e);
                                        Some(original)
                                    }
                                },
                                Err(_) => None,
                            },
                            None => None,
                        },
                        _ => None,
                    },
                };
                if let Some(b) = made {
                    out.serve_file = None;
                    out.body = b;
                }
            }
            if let Some(id) = out.serve_file.take() {
                // straight from R2 to the browser: a page with twenty photos asks for all of them at once
                stored = match bucket.get(&id).execute().await? {
                    Some(obj) => obj.body().map(|b| b.response_body()).transpose()?,
                    None => {
                        console_error!("basewright: object {} is recorded but missing from the R2 bucket", id);
                        return json_error(500, "file_missing", &format!("the stored copy of `{}` is missing from file storage (R2); it may not have been stored. See the Worker's logs.", id));
                    }
                };
            }
        }
        let mut resp = match stored {
            Some(file) => Response::from_body(file)?,
            None if out.body.is_empty() => Response::empty()?,
            None => Response::from_bytes(out.body)?,
        }
        .with_status(out.status);
        let h = resp.headers_mut();
        h.set("Content-Type", &out.content_type)?;
        for (k, v) in out.headers {
            h.append(&k, &v)?;
        }
        Ok(resp)
    }
}

/// The workspace did not open: said in the log too, where only the owner looks.
fn not_open(why: &str) -> Result<Response> {
    console_error!("basewright: could not open the workspace: {}", why);
    Response::error(format!("Basewright could not open its workspace: {}", why), 500)
}

async fn ask_workspace(env: &Env, req: Request) -> Result<Response> {
    let namespace = env.durable_object("WORKSPACE")?;
    let id = namespace.id_from_name("workspace")?;
    let setting = env.var("BASEWRIGHT_LOCATION_HINT").ok().map(|v| v.to_string());
    let stub = match basewright_core::env::worker_location_hint(setting.as_deref()) {
        Some(hint) => id.get_stub_with_location_hint(hint)?,
        None => id.get_stub()?,
    };
    stub.fetch_with_request(req).await
}

/// Every request goes to the one Durable Object that is this workspace.
#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let (path, reads) = (req.path(), matches!(req.method(), Method::Get | Method::Head));
    let again = if reads { Some(req.clone()?) } else { None };
    // a backup may take several requests to put together
    let backup = if path == basewright_core::hosted_backup::DOWNLOAD_PATH && req.method() == Method::Get { Some(req.clone()?) } else { None };
    if backup.is_some() && backup::asks_for_pieces(&req.url()?) {
        return json_error(400, "bad_request", "A backup is downloaded whole. Leave out `from`.");
    }
    let mut answer = ask_workspace(&env, req).await;
    if let (Some(again), Ok(_)) = (&backup, &answer) {
        return backup::whole_download(env, again.clone()?, answer?).await;
    }
    // The object ended, after a crash or for an update. The next request opens it again, and to read twice is safe.
    if let (Err(why), Some(again)) = (&answer, again) {
        if !why.to_string().contains("overloaded") {
            answer = ask_workspace(&env, again).await;
        }
    }
    answer.or_else(|why| {
        console_error!("basewright: workspace did not answer: {}. If this app has never been opened, check BASEWRIGHT_LOCATION_HINT", why);
        no_answer(&path, reads)
    })
}

/// What someone reads when the workspace ended while it worked on their request. A change may have been saved by then.
fn no_answer(path: &str, reads: bool) -> Result<Response> {
    let message = if reads { "This app didn’t answer. Try again in a moment" } else { "This app didn’t answer. Check if your change was saved before you try again" };
    let body = match path {
        "/mcp" => json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32000, "message": message}}),
        _ => json!({"error": {"code": "no_answer", "message": message, "field": null}}),
    };
    Ok(Response::from_json(&body)?.with_status(503))
}

/// One webhook POST from the Worker; answers the status code, or why there was none.
/// Asks Cloudflare whether a public form's Turnstile token is good.
async fn turnstile_ok(secret: &str, token: &str, ip: Option<&str>) -> bool {
    let headers = Headers::new();
    if headers.set("Content-Type", "application/x-www-form-urlencoded").is_err() {
        return false;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post).with_headers(headers).with_redirect(RequestRedirect::Manual).with_body(Some(wasm_bindgen::JsValue::from_str(&basewright_core::forms::siteverify_body(secret, token, ip))));
    let Ok(req) = Request::new_with_init(basewright_core::forms::SITEVERIFY_URL, &init) else { return false };
    match Fetch::Request(req).send().await {
        Ok(mut resp) => resp.text().await.map(|t| basewright_core::forms::siteverify_ok(&t)).unwrap_or(false),
        Err(_) => false,
    }
}

async fn post_webhook(p: &basewright_core::webhooks::Post) -> std::result::Result<u16, String> {
    let headers = Headers::new();
    for (k, v) in &p.headers {
        headers.set(k, v).map_err(|e| e.to_string())?;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post).with_headers(headers).with_redirect(RequestRedirect::Manual).with_body(Some(wasm_bindgen::JsValue::from_str(&String::from_utf8_lossy(&p.body))));
    let req = Request::new_with_init(&p.url, &init).map_err(|e| e.to_string())?;
    let resp = Fetch::Request(req).send().await.map_err(|e| e.to_string())?;
    Ok(resp.status_code())
}
