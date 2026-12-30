use super::{allow, end, enter, linked, mark_removed, removed, retry, state, subject, Settings};
use crate::http::{Request, Response, Server};
use crate::params;
use crate::push::{b64url, b64url_decode};
use crate::users::{
    actor_for, create, create_bot, epoch, exists, has_password, hex, list, random_hex, remove, remove_by, role_of,
    session, session_hash, set_password, set_role, start_session, suspension, verify, Login, Throttle, COOKIE,
};
use crate::{
    auth::{self, Scope},
    db::{test_sqlite::Sqlite, Backend, Db as Connection, DbErr, Dialect, Param, Row},
    oauth,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::rc::Rc;

const KEY: &str = "0123456789abcdef0123456789ABCDEF";
const ORIGIN: &str = "https://app.example.com";

fn settings() -> Settings {
    Settings::load(|k| {
        Some(match k {
            "BASEWRIGHT_LINK_KEY" => format!(" \u{feff}{KEY}\n"),
            "BASEWRIGHT_PUBLIC_URL" => ORIGIN.into(),
            "BASEWRIGHT_LINK_URL" => "https://example.com/open".into(),
            _ => return None,
        })
    })
    .unwrap()
    .unwrap()
}

fn server(db: Connection) -> Server {
    let contract = json!(null);
    crate::ensure_tables(&db, &contract).unwrap();
    ensure_accounts(&db);
    let app = crate::App { db, contract, contract_path: String::new(), files: None, throttle: Throttle::default() };
    let mut s = Server::new(app, ORIGIN, false, false);
    s.links = Some(settings());
    s
}

fn ensure_accounts(db: &Connection) {
    super::super::ensure(db).unwrap();
    auth::ensure(db).unwrap();
    oauth::ensure(db).unwrap();
}

fn fresh() -> Server {
    server(Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap()))))
}

fn sign(first: &str, key: &str) -> String {
    let mac = crate::webhooks::hmac_sha256(key.as_bytes(), format!("basewright link v1.{first}").as_bytes());
    format!("{first}.{}", b64url(&mac))
}

fn token(v: &Value) -> String {
    sign(&b64url(v.to_string().as_bytes()), KEY)
}

const BROWSER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn claims(name: &str, role: &str) -> Value {
    let now = epoch();
    json!({"aud":ORIGIN,"act":"enter","sub":format!("person-{name}"),"name":name,"role":role,
        "state":state(BROWSER),"iat":now,"exp":now+45,"jti":random_hex(16).unwrap()})
}

fn ending(name: &str, at: i64) -> Value {
    json!({"aud":ORIGIN,"act":"end","sub":format!("person-{name}"),"iat":at,"exp":at+60,"jti":random_hex(16).unwrap()})
}

fn send(s: &mut Server, t: &str, end: bool, cookie: &str) -> Response {
    let cookie = format!("__Host-basewright-link={BROWSER}; {cookie}");
    request_link(s, t, end, &cookie)
}

fn request_link(s: &mut Server, t: &str, end: bool, cookie: &str) -> Response {
    let mut req = Request {
        method: "GET".into(),
        path: "/auth/link".into(),
        query: format!("t={t}"),
        body: vec![],
        headers: vec![("Cookie".into(), cookie.into())],
        peer_loopback: false,
        peer_ip: None,
    };
    if end {
        req.path = "/api/v1/auth/link/end".into();
        req.method = "POST".into();
        req.body = json!({"t":t}).to_string().into_bytes();
        req.query.clear();
    }
    let r = s.handle(&req);
    let output = format!("{:?} {}", r.headers, String::from_utf8_lossy(&r.body));
    assert!(!output.contains(KEY) && !output.contains(t));
    if !end && r.status != 404 {
        for h in ["no-store", "no-referrer"] {
            assert!(r.headers.iter().any(|(_, v)| v == h));
        }
    }
    r
}

fn open(s: &mut Server, name: &str, role: &str) -> u16 {
    send(s, &token(&claims(name, role)), false, "").status
}

#[test]
fn cleanup_handles_missing_and_older_upload_tables() {
    let s = fresh();
    let db = &s.app.db;
    db.execute("DROP TABLE _upload_links", []).unwrap();
    suspension::revoke(db, "member").unwrap();
    super::super::ensure(db).unwrap();
    db.execute_batch("CREATE TABLE _upload_links(hash TEXT, uploaded_by TEXT, name TEXT, mime TEXT, expires BIGINT, used_at TEXT)").unwrap();
    db.execute("INSERT INTO _upload_links VALUES (?1,'member','file','text/plain',?2,NULL)",
        params![hex(&Sha256::digest(b"old")),epoch()+600]).unwrap();
    super::super::ensure(db).unwrap();
    assert_eq!(db.query_row("SELECT account FROM _upload_links", [], |r| r.get::<_, Option<String>>(0)).unwrap(), None);
    assert_eq!(crate::uploadlink::take(&s.app, "old", "text/plain", b"hello").unwrap_err().0, 404);
}

#[test]
fn upload_links_follow_the_account() {
    use crate::uploadlink::{create, set_base, take};

    #[derive(Default)]
    struct Store(Cell<usize>);
    impl crate::files::FileStore for Store {
        fn put(&self, _: &str, _: &[u8]) -> Result<(), String> {
            self.0.set(self.0.get() + 1);
            Ok(())
        }
        fn get(&self, _: &str) -> Result<Option<Vec<u8>>, String> { Ok(None) }
        fn delete(&self, _: &str) -> Result<(), String> { Ok(()) }
    }

    let mut s = fresh();
    let store = Rc::new(Store::default());
    s.app.files = Some(store.clone());
    set_base(ORIGIN);
    assert_eq!(open(&mut s, "admin", "owner"), 303);
    assert_eq!(open(&mut s, "member", "use"), 303);
    let app = &s.app;
    let db = &app.db;
    let admin = actor_for(db, "admin").unwrap();
    let member = actor_for(db, "member").unwrap();
    let key = auth::create(db, "member", Scope::Owner, &[]).unwrap();
    let personal = auth::create_for(db, "personal", Scope::Use, &[], Some("member")).unwrap();
    let link = |actor: &crate::auth::Actor| {
        let v = create(app, actor, &json!({"name":"a.txt"})).unwrap();
        v["url"].as_str().unwrap().rsplit('/').next().unwrap().to_string()
    };
    let put = |t: &str| take(app, t, "text/plain", b"hello");
    let unknown = put("unknown").unwrap_err();
    assert_eq!(unknown.0, 404);
    let other = link(&admin);
    let standalone = link(&auth::authenticate(db, Some(&key)).unwrap());
    let used = link(&member);
    put(&used).unwrap();
    let links = || {
        db.execute("INSERT INTO _oauth_tokens(hash,actor,kind,scope,expires) VALUES ('test','member','access','use',?1)", params![epoch()+60]).unwrap();
        let assistant = oauth::lookup_hash(db, "test").unwrap();
        [link(&member), link(&assistant), link(&auth::authenticate(db, Some(&personal)).unwrap())]
    };
    let refused = |tokens: &[String]| {
        for t in tokens {
            assert_eq!(put(t).unwrap_err(), unknown);
        }
    };
    let open = links();
    let at = epoch();
    // Stop end between its durable write and cleanup.
    db.execute("UPDATE _link_state SET closed=1 WHERE subject=(SELECT link_subject FROM _users WHERE name='member')", []).unwrap();
    refused(&open);
    let unused = || db.query_row("SELECT COUNT(*) FROM _upload_links WHERE account='member' AND used_at IS NULL", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(unused(), 3);
    end(db, &ending("member", at)).unwrap_or_else(|_| panic!("end failed"));
    assert_eq!(unused(), 0);
    refused(&open);
    put(&standalone).unwrap();
    put(&other).unwrap();
    let mut v = claims("member", "use");
    v["iat"] = json!(at + 1);
    enter(db, &v, false, [None, None]).unwrap_or_else(|_| panic!("enter failed"));
    refused(&open);
    assert_eq!(put(&used).unwrap_err().0, 409);

    let suspended = links();
    db.execute("INSERT INTO _suspended_users VALUES ('member')", []).unwrap();
    refused(&suspended);
    assert_eq!(unused(), 3);
    suspension::revoke(db, "member").unwrap();
    assert_eq!(unused(), 0);
    suspension::reactivate(db, &admin, "member").unwrap();
    refused(&suspended);

    let removed = links();
    mark_removed(db, "member", "admin").unwrap();
    refused(&removed);
    assert_eq!(unused(), 3);
    remove(db, "member").unwrap();
    refused(&removed);
    super::super::create(db, "member", "another long password", Scope::Use).unwrap();
    refused(&removed);
    assert_eq!(store.0.get(), 3);
}

fn link_addresses(address: &str) -> Result<Option<Settings>, &'static str> {
    Settings::load(|k| Some(if k.ends_with("KEY") { KEY } else { address }.to_owned()))
}

#[test]
fn sign_in_addresses_allow_http_on_loopback() {
    for host in [
        "localhost",
        "LOCALHOST",
        "app.localhost",
        "App.LocalHost:8790",
        "a.b.localhost",
        "127.0.0.1",
        "127.1.2.3",
        "[::1]",
    ] {
        assert!(link_addresses(&format!("http://{host}")).unwrap().unwrap().home.is_some(), "{host}");
    }
    for host in [
        "localhost.example.com",
        "xlocalhost",
        "app.localhost.example.com",
        "app-localhost",
        "localhost.",
        "app.localhost.",
        ".localhost",
        "a..localhost",
        "10.0.0.1",
        "0.0.0.0",
        "example.com",
    ] {
        assert!(link_addresses(&format!("http://{host}")).is_err(), "{host}");
        if !matches!(host, ".localhost" | "a..localhost") {
            assert!(link_addresses(&format!("https://{host}")).unwrap().unwrap().home.is_some(), "{host}");
        }
    }
}

#[test]
fn settings_and_contracts() {
    assert!(Settings::load(|_| None).unwrap().is_none());
    for missing in ["BASEWRIGHT_LINK_KEY", "BASEWRIGHT_LINK_URL", "BASEWRIGHT_PUBLIC_URL"] {
        let result = Settings::load(|k| {
            if k == missing {
                None
            } else if k.ends_with("KEY") {
                Some(KEY.into())
            } else {
                Some(ORIGIN.into())
            }
        });
        if missing.ends_with("KEY") {
            assert!(result.unwrap().is_none());
        } else {
            assert!(result.err().unwrap().contains(missing));
        }
    }
    for prefix in ["BASEWRIGHT", "KEELSON"] {
        assert!(crate::env::reserved(&format!("{prefix}_LINK_HOME")));
        let key = format!("{prefix}_LINK_KEY");
        let form = json!({"forms":{"contact":{"turnstile_secret_env":key}}});
        assert!(crate::forms::check(&form).iter().any(|e| e.contains("reserved")));
        assert!(crate::forms::turnstile_for(&form, "POST", &format!("{}contact", crate::forms::PREFIX)).is_none());
        for def in [json!({"url_env":key}), json!({"url":"https://example.com","secret_env":key})] {
            let c = json!({"webhooks":{"hook":def}});
            assert!(crate::webhooks::check(&c).iter().any(|e| e.contains("reserved")));
            let d = crate::webhooks::Due { id: "a".into(), webhook: "hook".into(), body: "{}".into(), attempts: 0 };
            assert!(crate::webhooks::prepare(&c, &d, &|_| panic!("reserved lookup"), 0)
                .err()
                .unwrap()
                .contains("reserved"));
        }
    }
    for (key, url, origin) in [
        ("short", "https://example.com", ORIGIN),
        (KEY, "http://example.com", ORIGIN),
        (KEY, "https://example.com", "http://app.example.com"),
        (KEY, "https://example.com", "https://app.example.com/a"),
        (KEY, "https://member@example.com", ORIGIN),
    ] {
        let result = Settings::load(|k| {
            Some(
                if k.ends_with("KEY") {
                    key
                } else if k.contains("PUBLIC") {
                    origin
                } else {
                    url
                }
                .to_owned(),
            )
        });
        let error = result.err().unwrap();
        assert!(!error.contains(key) && !error.contains(url) && !error.contains(origin));
    }
    let mut s = fresh();
    let state = Request {
        method: "GET".into(),
        path: "/api/v1/auth/state".into(),
        query: String::new(),
        body: vec![],
        headers: vec![],
        peer_loopback: false,
        peer_ip: None,
    };
    let r = s.handle(&state);
    let info: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(info["link"], json!({"title":"example.com"}));
    for (home, valid) in [
        ("https://example.com/apps?x=1&tag=2", true),
        ("http://127.0.0.1/apps", true),
        ("http://example.com/apps", false),
        ("javascript:void(0)", false),
        ("https://user@example.com", false),
    ] {
        s.links = Settings::load(|k| {
            Some(match k {
                "BASEWRIGHT_LINK_KEY" => KEY,
                "BASEWRIGHT_PUBLIC_URL" => ORIGIN,
                "BASEWRIGHT_LINK_URL" => "https://example.com/open",
                "BASEWRIGHT_LINK_HOME" => home,
                _ => return None,
            }.to_owned())
        }).unwrap();
        let state_json: Value = serde_json::from_slice(&s.handle(&state).body).unwrap();
        assert!(state_json["link"].get("url").is_none());
        assert_eq!(state_json["link"]["title"], "example.com");
        assert_eq!(state_json["link"]["home"].as_str(), valid.then_some(home));
    }
    s.links = None;
    let info: Value = serde_json::from_slice(&s.handle(&state).body).unwrap();
    assert!(info.get("link").is_none());
    for end in [true, false] {
        assert_eq!(send(&mut s, "bad", end, "").status, 404);
    }
}

#[test]
fn validation_and_replay() {
    let mut s = fresh();
    let v = claims("a+1", "owner");
    let now = v["iat"].as_i64().unwrap();
    let t = token(&v);
    let first = t.split_once('.').unwrap().0;
    let mut invalid = vec![sign(first, "wrong"), format!("x{t}"), sign("!!", KEY), "x".repeat(8193), format!("{t}=")];
    for (k, value) in [
        ("aud", json!("https://example.com")),
        ("act", json!("end")),
        ("sub", json!("")),
        ("sub", json!("a\nb")),
        ("sub", json!("a".repeat(201))),
        ("jti", json!("tiny")),
        ("jti", json!("!".repeat(16))),
        ("exp", json!(now + 61)),
        ("iat", json!(now + 40)), // well past the ten seconds allowed, so a slow run still refuses it
        ("exp", json!(now)),
        ("exp", json!(1.5)),
        ("role", json!("other")),
        ("name", json!("bad name")),
        ("next", json!(false)),
    ] {
        let mut bad = v.clone();
        bad[k] = value;
        invalid.push(token(&bad));
    }
    let mut expired = v.clone();
    expired["iat"] = json!(now - 60);
    expired["exp"] = json!(now - 11);
    invalid.push(token(&expired));
    for k in v.as_object().unwrap().keys() {
        let mut bad = v.clone();
        bad.as_object_mut().unwrap().remove(k);
        invalid.push(token(&bad));
    }
    for path in [
        "//x",
        "/\\x",
        "https://example.com",
        "/a\t",
        "/a\n",
        "/a\r\n",
        "/a b",
        "/x\\y",
        "/é",
        "/auth/start?x",
        "/auth/link?x",
        "/auth/link",
        "",
    ] {
        let mut bad = v.clone();
        bad["next"] = json!(path);
        invalid.push(token(&bad));
    }
    let standard = send(&mut s, "bad", false, "").body;
    for bad in invalid {
        let r = send(&mut s, &bad, false, "");
        assert_eq!(r.status, 403);
        assert_eq!(r.body, standard);
    }
    assert_eq!(send(&mut s, &t, true, "").status, 403);
    assert_eq!(send(&mut s, &token(&ending("a", now)), false, "").status, 403);
    assert!(settings().verify(&t, "enter", now - 11, &mut String::new()).is_none());
    assert!(settings().verify(&t, "enter", now - 10, &mut String::new()).is_some());
    assert!(settings().verify(&t, "enter", now + 55, &mut String::new()).is_some());
    assert!(settings().verify(&t, "enter", now + 56, &mut String::new()).is_none());
    assert_eq!(send(&mut s, &t, false, "").status, 303);
    assert_eq!(send(&mut s, &t, false, "").status, 403);
}

#[test]
fn accounts_roles_removals_and_sessions() {
    let mut s = fresh();
    for role in ["use", "build"] {
        assert_eq!(open(&mut s, "a", role), 403);
    }
    assert_eq!(open(&mut s, "a", "owner"), 303);
    assert_eq!(open(&mut s, "a", "use"), 303);
    assert_eq!(role_of(&s.app.db, "a"), Some(Scope::Owner));
    create_bot(&s.app.db, "bot").unwrap();
    assert_eq!(open(&mut s, "bot", "owner"), 403);
    assert_eq!(open(&mut s, "b", "use"), 303);
    assert_eq!(open(&mut s, "b", "build"), 303);
    assert_eq!(role_of(&s.app.db, "b"), Some(Scope::Use));
    set_role(&s.app.db, "b", Scope::Build).unwrap();
    assert_eq!(open(&mut s, "b", "use"), 303);
    assert_eq!(role_of(&s.app.db, "b"), Some(Scope::Build));
    set_role(&s.app.db, "b", Scope::Use).unwrap();
    s.app.db.execute("INSERT INTO _suspended_users(name) VALUES ('b')", []).unwrap();
    assert_eq!(open(&mut s, "b", "owner"), 403);
    s.app.db.execute("DELETE FROM _suspended_users", []).unwrap();
    check_owner_promotion_and_removal(&mut s);
}

fn check_owner_promotion_and_removal(s: &mut Server) {
    let previous = start_session(&s.app.db, "a").unwrap();
    let mut v = claims("b", "owner");
    v["next"] = json!("/x?q=1#part");
    let r = send(s, &token(&v), false, &format!("{COOKIE}={previous}"));
    assert_eq!(r.status, 303);
    assert!(r.headers.iter().any(|(k, v)| k == "Location" && v == "/x?q=1#part"));
    assert!(session(&s.app.db, &previous).is_none());
    assert_eq!(role_of(&s.app.db, "b"), Some(Scope::Owner));
    remove_by(&s.app.db, "b", "a").unwrap();
    for role in ["use", "build"] {
        let r = send(s, &token(&claims("b", role)), false, "");
        assert!(String::from_utf8_lossy(&r.body).contains("Your access was removed"));
        assert!(String::from_utf8_lossy(&r.body).contains("Try again"));
        assert!(!exists(&s.app.db, "b"));
    }
    let rows = removed(&s.app.db).unwrap();
    allow(&s.app.db, rows["items"][0]["id"].as_str().unwrap()).unwrap();
    assert_eq!(open(s, "b", "build"), 303);
    assert_eq!(role_of(&s.app.db, "b"), Some(Scope::Build));
    remove(&s.app.db, "b").unwrap();
    assert_eq!(open(s, "b", "owner"), 303);
    assert_eq!(removed(&s.app.db).unwrap()["items"], json!([]));
}

#[test]
fn end_is_a_clock_barrier_and_revokes_access() {
    let mut s = fresh();
    let now = epoch();
    let t = token(&ending("a", now));
    assert_eq!(send(&mut s, &t, true, "").status, 200);
    assert_eq!(send(&mut s, &t, true, "").status, 403);
    assert_eq!(send(&mut s, &token(&ending("a", now - 2)), true, "").status, 200);
    for delta in [-1, 0, 1] {
        let mut v = claims("a", "owner");
        v["iat"] = json!(now + delta);
        assert_eq!(send(&mut s, &token(&v), false, "").status, if delta > 0 { 303 } else { 403 });
    }
    check_credentials_after_end_and_reentry(&mut s);
}

fn check_credentials_after_end_and_reentry(s: &mut Server) {
    let db = &s.app.db;
    let key = auth::create_for(db, "personal", Scope::Use, &[], Some("a")).unwrap();
    let service = auth::create_for(db, "cli", Scope::Use, &[], None).unwrap();
    let old = start_session(db, "a").unwrap();
    assert!(!has_password(db, "a"));
    set_password(db, "a", "correct horse battery").unwrap();
    assert!(has_password(db, "a"));
    let browser = start_session(db, "a").unwrap();
    let earlier = token(&claims("a", "owner"));
    let at = epoch() + 1;
    assert_eq!(send(s, &token(&ending("a", at)), true, "").status, 200);
    assert_eq!(send(s, &earlier, false, "").status, 403);
    assert!(auth::authenticate(&s.app.db, Some(&key)).is_err());
    assert!(auth::authenticate(&s.app.db, Some(&service)).is_ok());
    assert!(matches!(verify(&s.app.db, &mut s.app.throttle, "a", "correct horse battery", None), Login::Wrong));
    let mut v = claims("a", "use");
    v["iat"] = json!(at + 1);
    assert_eq!(send(s, &token(&v), false, "").status, 303);
    assert!(matches!(verify(&s.app.db, &mut s.app.throttle, "a", "correct horse battery", None), Login::Ok(_)));
    assert!(auth::authenticate(&s.app.db, Some(&key)).is_ok());
    assert!(session(&s.app.db, &browser).is_none() && session(&s.app.db, &old).is_none());
}

// Each iteration interrupts exactly one write, including writes in shared
// account cleanup.
struct Fault {
    race: Option<std::sync::Arc<std::sync::Barrier>>,
    sqlite: Sqlite,
    transactions: bool,
    remaining: Rc<Cell<usize>>,
}
impl Backend for Fault {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }
    fn execute(&self, sql: &str, p: &[Param]) -> Result<usize, DbErr> {
        let n = self.remaining.get();
        if n > 0 {
            self.remaining.set(n - 1);
            if n == 1 {
                return crate::db::fail("injected failure");
            }
        }
        self.sqlite.execute(sql, p)
    }
    fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        self.sqlite.execute_batch(sql)
    }
    fn query(&self, sql: &str, p: &[Param]) -> Result<Vec<Row>, DbErr> {
        let rows = self.sqlite.query(sql, p)?;
        if sql == "SELECT COUNT(*) FROM _users" {
            if let Some(b) = &self.race {
                b.wait();
            }
        }
        Ok(rows)
    }
    fn transactional(&self) -> bool {
        self.transactions
    }
    fn background(&self) -> bool {
        self.transactions
    }
    fn begin(&self) -> Result<(), DbErr> {
        if self.transactions {
            self.sqlite.begin()
        } else {
            Ok(())
        }
    }
    fn commit(&self) -> Result<(), DbErr> {
        if self.transactions {
            self.sqlite.commit()
        } else {
            Ok(())
        }
    }
    fn rollback(&self) -> Result<(), DbErr> {
        if self.transactions {
            self.sqlite.rollback()
        } else {
            Ok(())
        }
    }
}

#[test]
fn interrupted_writes_and_name_reuse() {
    for transactions in [false, true] {
        for action in ["enter", "end", "remove"] {
            check_interrupted_writes(transactions, action);
        }
    }
}

fn check_interrupted_writes(transactions: bool, action: &str) {
    let mut finished = false;
    for nth in 1..60 {
        let remaining = Rc::new(Cell::new(0));
        let mut s = server(Connection::new(Box::new(Fault {
            race: None,
            sqlite: Sqlite(rusqlite::Connection::open_in_memory().unwrap()),
            transactions,
            remaining: remaining.clone(),
        })));
        assert_eq!(open(&mut s, "admin", "owner"), 303);
        let mut old = String::new();
        if action != "enter" {
            assert_eq!(open(&mut s, "member", "use"), 303);
            old = start_session(&s.app.db, "member").unwrap();
        }
        let t = if action == "end" {
            token(&ending("member", epoch() - 1))
        } else {
            token(&claims("member", "use"))
        };
        remaining.set(nth);
        let success = if action == "remove" {
            remove(&s.app.db, "member").is_ok()
        } else {
            let r = send(&mut s, &t, action == "end", "");
            if r.status != 200 && r.status != 303 {
                assert_eq!(r.status, 500);
                assert!(String::from_utf8_lossy(&r.body).contains("Something went wrong. Try again."));
            }
            r.status == if action == "end" { 200 } else { 303 }
        };
        let missed = remaining.replace(0) > 0;
        if missed {
            assert!(success);
            finished = true;
            break;
        }
        assert!(!success, "{action} write {nth}");
        check_recovery_and_name_reuse(&mut s, action, nth, &t, &old);
    }
    assert!(finished);
}

fn check_recovery_and_name_reuse(s: &mut Server, action: &str, nth: usize, t: &str, old: &str) {
    let db = &s.app.db;
    if exists(db, "member") {
        assert_eq!(linked(db, &subject(&claims("member", "use"))).unwrap().as_deref(), Some("member"));
    }
    if action == "remove" {
        remove(db, "member").unwrap();
        create_bot(db, "member").unwrap();
        assert!(session(db, old).is_none());
        return;
    }
    if nth > 1 {
        assert_eq!(send(s, t, action == "end", "").status, 403);
    }
    if action == "end" {
        if nth >= 3 {
            assert!(session(&s.app.db, old).is_none());
        }
        assert_eq!(send(s, &token(&ending("member", epoch() - 1)), true, "").status, 200);
        assert!(session(&s.app.db, old).is_none());
    }
    assert_eq!(open(s, "member", "use"), 303);
    assert!(session(&s.app.db, old).is_none());
}

#[test]
fn two_connections_race_on_one_ticket_and_on_first_claim() {
    for same_ticket in [true, false] {
        let path = std::env::temp_dir().join(format!("links-{}.db", random_hex(12).unwrap()));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let connect = || {
            server(Connection::new(Box::new(Fault {
                race: Some(barrier.clone()),
                sqlite: Sqlite(rusqlite::Connection::open(&path).unwrap()),
                transactions: true,
                remaining: Rc::new(Cell::new(0)),
            })))
        };
        let mut s = connect();
        let t = token(&claims("one", "owner"));
        std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                let mut second = connect();
                send(&mut second, &t, false, "").status
            });
            let token2 = if same_ticket { t.clone() } else { token(&claims("two", "owner")) };
            let a = send(&mut s, &token2, false, "").status;
            let b = other.join().unwrap();
            assert!(matches!((a, b), (303, 403) | (403, 303)), "{a} {b}, same {same_ticket}");
        });
        assert_eq!(s.app.db.query_row("SELECT COUNT(name) FROM _users", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(s);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn worked_example() {
    let doc = include_str!("../../../../../docs/sign-in-links.md");
    let t = doc.lines().find(|line| line.starts_with("eyJ")).unwrap();
    let v = settings().verify(t, "enter", 1700000000, &mut String::new()).unwrap();
    assert_eq!(v["state"], state(BROWSER));
    assert!(doc.contains(BROWSER));
    assert_eq!(v["name"], "lee+work");
    assert_eq!(v["next"], "/tasks?mine=1#today");
    assert!(doc.contains(KEY));
    assert!(doc.contains(std::str::from_utf8(&b64url_decode(t.split_once('.').unwrap().0).unwrap()).unwrap()));
}

#[test]
fn old_private_rows_are_not_inherited_by_any_account_kind() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "a", "owner"), 303);
    for kind in ["linked", "password", "bot"] {
        let db = &s.app.db;
        // Simulate a database from before removal was fail-closed.
        let key = auth::create_for(db, kind, Scope::Use, &[], Some("reused")).unwrap();
        db.execute_batch(r#"
            INSERT INTO _oauth_codes(hash,actor) VALUES ('code','reused');
            INSERT INTO _oauth_tokens(hash,actor) VALUES ('grant','reused');
            INSERT INTO _preview_links VALUES ('preview','Task','1','reused',123);
            INSERT INTO _merge_tokens VALUES ('merge','reused','','Task','1','2','digest',123);
            INSERT INTO _upload_links(hash,uploaded_by,name,mime,created_at,expires,account) VALUES ('upload','key','a','text/plain','then',123,'reused');
            INSERT INTO _push_subscriptions(id,"user",endpoint,p256dh,auth,created_at) VALUES ('sub','reused','https://example.com','pk','auth','then');
            INSERT INTO _notifications(id,"user",title,created_at) VALUES ('notice','reused','mine','then');
            INSERT INTO _push_outbox(id,notification_id,subscription_id,due_at,status) VALUES ('push','notice','sub',0,'queued');
            INSERT INTO _sessions(hash,"user",expires) VALUES ('session','reused',2000000000);
            INSERT INTO _suspended_users(name) VALUES ('reused');
            INSERT INTO _suspension_links VALUES ('Team','42','login','reused');
        "#).unwrap();
        match kind {
            "linked" => assert_eq!(open(&mut s, "reused", "use"), 303),
            "bot" => create_bot(&s.app.db, "reused").unwrap(),
            _ => create(&s.app.db, "reused", "correct horse battery", Scope::Use).unwrap(),
        }
        let db = &s.app.db;
        assert!(auth::authenticate(db, Some(&key)).is_err());
        for table in [
            "_keys",
            "_oauth_codes",
            "_oauth_tokens",
            "_preview_links",
            "_merge_tokens",
            "_upload_links",
            "_push_subscriptions",
            "_notifications",
            "_push_outbox",
            "_suspended_users",
            "_suspension_links",
        ] {
            assert_eq!(
                db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(),
                0,
                "{table}"
            );
        }
        assert!(session_hash(db, "session").is_none());
        remove(db, "reused").unwrap();
    }
}

#[test]
fn end_closes_a_person_with_all_grants_and_reentry_never_recovers_them() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "a", "owner"), 303);
    let db = &s.app.db;
    db.execute_batch(r#"
        INSERT INTO _oauth_codes(hash,actor) VALUES ('code','a');
        INSERT INTO _oauth_tokens(hash,actor) VALUES ('grant','a');
        INSERT INTO _push_subscriptions(id,"user",endpoint,p256dh,auth,created_at) VALUES ('sub','a','https://example.com','pk','auth','then');
        INSERT INTO _notifications(id,"user",title,entity,created_at) VALUES ('notice','a','mine','_download','then');
    "#).unwrap();
    let at = epoch();
    assert_eq!(send(&mut s, &token(&ending("a", at)), true, "").status, 200);
    assert_eq!(send(&mut s, &token(&ending("a", at - 1)), true, "").status, 200);
    let mut v = claims("a", "use");
    v["iat"] = json!(at);
    assert_eq!(send(&mut s, &token(&v), false, "").status, 403);
    v["jti"] = json!(random_hex(16).unwrap());
    v["iat"] = json!(at + 1);
    assert_eq!(send(&mut s, &token(&v), false, "").status, 303);
    for table in ["_oauth_codes", "_oauth_tokens", "_push_subscriptions", "_notifications"] {
        assert_eq!(
            s.app.db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(),
            0
        );
    }
    let rows = s
        .app
        .db
        .prepare("SELECT record_id,actor,action FROM _audit")
        .unwrap()
        .query_map([], |r| {
            Ok(format!("{} {} {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");
    assert!(rows.contains("create account by link") && rows.contains("sign in by link"));
    for secret in [v["sub"].as_str().unwrap(), v["jti"].as_str().unwrap(), KEY, &token(&v)] {
        assert!(!rows.contains(secret));
    }
}

#[test]
fn subject_wins_over_another_accounts_name() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "one", "owner"), 303);
    assert_eq!(open(&mut s, "two", "use"), 303);
    let mut v = claims("two", "build");
    v["name"] = json!("one");
    let r = send(&mut s, &token(&v), false, "");
    assert_eq!(r.status, 303);
    let cookie = r.headers.iter().find(|(k, _)| k == "Set-Cookie").unwrap().1.split(';').next().unwrap();
    assert_eq!(session(&s.app.db, cookie.split_once('=').unwrap().1).unwrap().name, "two");
    assert_eq!(list(&s.app.db).len(), 2);
    assert_eq!(role_of(&s.app.db, "one"), Some(Scope::Owner));
    assert_eq!(role_of(&s.app.db, "two"), Some(Scope::Use));
    let mut renamed = claims("two", "use");
    renamed["name"] = json!("a different display name");
    assert_eq!(send(&mut s, &token(&renamed), false, "").status, 303);
}

#[test]
fn older_account_sql_still_works_after_open_and_cleanup() {
    let s = fresh();
    let db = &s.app.db;
    db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at)
        SELECT CAST(?1 AS TEXT), 'owner', CAST(?2 AS TEXT), CAST(?3 AS TEXT), CAST(?4 AS BIGINT), CAST(?5 AS TEXT)
        WHERE NOT EXISTS (SELECT 1 FROM _users)", params!["admin","s","h",1,"then"]).unwrap();
    super::super::ensure(db).unwrap();
    db.execute_batch("INSERT INTO _users(name,role,salt,hash,rounds,created_at)
        VALUES ('former','use','salt','hash',1,'then');
        INSERT INTO _agents(name,title,manager,provider,model,instructions,must_ask,skills,max_steps,created_at,created_by)
        VALUES ('helper','Helper','former','local','model','','[]','[]',5,'then','admin');").unwrap();
    remove(db, "former").unwrap();
    db.execute("INSERT INTO _users(name,role,salt,hash,rounds,created_at) VALUES ('former','build','s','h',2,'today')", []).unwrap();
    db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, 'use', '', '!', 1, ?2)",
        params!["oldbot","now"]).unwrap();
    let names = db.prepare("SELECT name, role, created_at, roles FROM _users ORDER BY created_at").unwrap()
        .query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?)))
        .unwrap().collect::<Result<Vec<_>,_>>().unwrap();
    assert_eq!(names.len(), 3);
    assert!(names.iter().any(|(name, role, _, roles)| name == "oldbot" && role == "use" && roles.is_none()));
    assert_eq!(db.query_row("SELECT COUNT(*) FROM _users WHERE link_subject IS NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
    let row = db.query_row("SELECT role,salt,hash,rounds FROM _users WHERE name='former'", [],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?))).unwrap();
    assert_eq!(row, ("build".into(),"s".into(),"h".into(),2));
    let employee = db.query_row("SELECT manager,enabled FROM _agents WHERE name='helper'", [],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).unwrap();
    assert_eq!(employee, (String::new(),1));
}

#[test]
fn plus_in_people_paths() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "admin", "owner"), 303);
    assert_eq!(open(&mut s, "lee+work", "use"), 303);
    let actor = actor_for(&s.app.db, "admin").unwrap();
    for (method, path, body) in [
        ("POST", "lee+work/role", r#"{"role":"build"}"#),
        ("POST", "lee%2Bwork/roles", r#"{"roles":[]}"#),
        ("POST", "lee+work/password", r#"{"password":"long enough password"}"#),
        ("POST", "lee+work/reactivate", "{}"),
        ("DELETE", "lee+work", "{}"),
    ] {
        if path.ends_with("/reactivate") {
            s.app.db.execute("INSERT INTO _suspended_users(name) VALUES ('lee+work')", []).unwrap();
        }
        let result = crate::route(&mut s.app, &actor, method, &format!("/api/v1/users/{path}"), body);
        assert!(result.is_ok(), "{path}: {result:?}");
    }
    assert!(!exists(&s.app.db, "lee+work"));
}

#[test]
fn sign_in_by_link_returns_to_the_original_consent_request() {
    let mut s = fresh();
    let (status, client) = oauth::register(&s.app.db, r#"{"client_name":"Assistant","redirect_uris":["https://example.com/cb"]}"#, None);
    assert_eq!(status, 201);
    let query = format!("response_type=code&client_id={}&redirect_uri=https%3A%2F%2Fexample.com%2Fcb&state=a%2Bb%26c&code_challenge={}&code_challenge_method=S256",
        client["client_id"].as_str().unwrap(), "z".repeat(43));
    let mut req = Request {
        method: "GET".into(),
        path: "/oauth/authorize".into(),
        query: query.clone(),
        body: vec![],
        headers: vec![],
        peer_loopback: false,
        peer_ip: None,
    };
    let page = String::from_utf8(s.handle(&req).body).unwrap();
    let href = page.split_once("href=\"/auth/start?").unwrap().1.split('"').next().unwrap();
    let next = oauth::parse_form(&href.replace("&amp;", "&"))["next"].clone();
    assert_eq!(next, format!("/oauth/authorize?{query}"));
    let opening = start(&mut s, "", &next);
    let url = url::Url::parse(header(&opening, "Location")).unwrap();
    let fields = oauth::parse_form(url.query().unwrap());
    let mut v = claims("lee+work", "owner");
    v["next"] = json!(fields["next"]);
    v["state"] = json!(fields["state"]);
    let browser = header(&opening, "Set-Cookie").split(';').next().unwrap();
    let r = request_link(&mut s, &token(&v), false, browser);
    assert_eq!(r.status, 303);
    let dest = &r.headers.iter().find(|(k, _)| k == "Location").unwrap().1;
    assert_eq!(dest, &next);
    let cookie = r.headers.iter().find(|(k, _)| k == "Set-Cookie").unwrap().1.split(';').next().unwrap();
    req.headers.push(("Cookie".into(), cookie.into()));
    let consent = s.handle(&req);
    assert_eq!(consent.status, 200);
    let html = String::from_utf8(consent.body).unwrap();
    assert!(html.contains("lee+work") && !html.contains("Continue with"));
    assert!(html.contains("value=\"a+b&amp;c\"") && html.contains(&"z".repeat(43)));
}

fn start(s: &mut Server, cookie: &str, next: &str) -> Response {
    let req = Request {
        method: "GET".into(),
        path: "/auth/start".into(),
        query: format!("next={}", oauth::pct_encode(next)),
        body: vec![],
        headers: vec![("Cookie".into(), cookie.into())],
        peer_loopback: false,
        peer_ip: None,
    };
    s.handle(&req)
}

#[test]
fn a_browser_that_blocks_cookies_learns_what_to_do() {
    let mut s = fresh();
    let opening = start(&mut s, "", "/");
    let url = url::Url::parse(header(&opening, "Location")).unwrap();
    let mut v = claims("lee+work", "owner");
    v["state"] = json!(oauth::parse_form(url.query().unwrap())["state"]);
    // The browser didn't keep the cookie of the first answer.
    let r = request_link(&mut s, &token(&v), false, "");
    assert_eq!(r.status, 403);
    assert!(String::from_utf8(r.body).unwrap().contains("If this happens again, allow cookies for this site in your browser."));
}

fn header<'a>(r: &'a Response, key: &str) -> &'a str {
    &r.headers.iter().find(|(k, _)| k == key).unwrap().1
}

#[test]
fn start_renews_the_browser_cookie_and_replaces_reserved_parameters() {
    let mut s = fresh();
    s.links = None;
    assert_eq!(start(&mut s, "", "/").status, 404);
    let mut config = settings();
    config.url = url::Url::parse("https://example.com/open?tag=1&next=old&tag=2&st%61te=x&next=y#open").unwrap();
    s.links = Some(config);
    let next = "/tasks?mine=1&sort=a%2Bb#today";
    let before = s.app.db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0)).unwrap();
    let first = start(&mut s, "basewright-link=bad", next);
    assert_eq!(s.app.db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0)).unwrap(), before);
    assert_eq!(first.status, 303);
    assert_eq!(header(&first, "Cache-Control"), "no-store");
    assert_eq!(header(&first, "Referrer-Policy"), "no-referrer");
    let set = header(&first, "Set-Cookie");
    for attr in ["__Host-basewright-link=", "HttpOnly", "Secure", "SameSite=Lax", "Max-Age=3600", "Path=/"] {
        assert!(set.contains(attr));
    }
    assert!(!set.contains("Domain"));
    let cookie = set.split(';').next().unwrap();
    let value = cookie.split_once('=').unwrap().1;
    assert_eq!(value.len(), 64);
    let location = url::Url::parse(header(&first, "Location")).unwrap();
    assert!(!location.as_str().contains(value));
    assert_eq!(location.fragment(), Some("open"));
    assert_eq!(location.query_pairs().into_owned().collect::<Vec<_>>(),
        [("tag".into(),"1".into()),("tag".into(),"2".into()),("next".into(),next.into()),("state".into(),state(value))]);
    for bad in ["//elsewhere", "https://example.com", "/\\evil", "/auth/link?t=x", "/a/../auth/start"] {
        let r = start(&mut s, cookie, bad);
        assert_eq!(header(&r, "Set-Cookie"), set);
        assert_eq!(oauth::parse_form(url::Url::parse(header(&r, "Location")).unwrap().query().unwrap())["next"], "/");
    }
    for bad in [format!("{cookie}; {cookie}"), format!("{cookie}0"), format!("basewright-link={value}")] {
        assert_ne!(header(&start(&mut s, &bad, "/"), "Set-Cookie"), set);
    }
    s.links = link_addresses("https://app.localhost").unwrap();
    let secure = start(&mut s, "", "/");
    assert!(header(&secure, "Set-Cookie").starts_with("__Host-basewright-link="));
    assert!(header(&secure, "Set-Cookie").contains("Secure"));
    s.links = link_addresses("http://app.localhost:8790").unwrap();
    let local = start(&mut s, "", "/");
    assert!(header(&local, "Set-Cookie").starts_with("basewright-link="));
    assert!(!header(&local, "Set-Cookie").contains("Secure"));
}

#[test]
fn only_the_starting_browser_can_spend_an_entry() {
    let mut s = fresh();
    let first = start(&mut s, "", "/a");
    let cookie = header(&first, "Set-Cookie").split(';').next().unwrap();
    let second = start(&mut s, cookie, "/b");
    assert_eq!(header(&first, "Set-Cookie"), header(&second, "Set-Cookie"));
    let other = start(&mut s, "", "/");
    let wrong = header(&other, "Set-Cookie").split(';').next().unwrap();
    for tab in [&first, &second] {
        let url = url::Url::parse(header(tab, "Location")).unwrap();
        let query = oauth::parse_form(url.query().unwrap());
        let mut v = claims("admin", "owner");
        v["next"] = json!(query["next"]);
        v["state"] = json!(query["state"]);
        let t = token(&v);
        for bad in ["", wrong, &format!("{cookie}; {cookie}"), &format!("basewright-link={BROWSER}")] {
            let r = request_link(&mut s, &t, false, bad);
            assert_eq!(r.status, 403);
            assert!(String::from_utf8_lossy(&r.body).contains(&retry(&query["next"])));
        }
        for bad in [Value::Null, json!(1), json!("wrong")] {
            let mut altered = v.clone();
            if bad.is_null() {
                altered.as_object_mut().unwrap().remove("state");
            } else {
                altered["state"] = bad;
            }
            assert_eq!(request_link(&mut s, &token(&altered), false, cookie).status, 403);
        }
        let r = request_link(&mut s, &t, false, cookie);
        assert_eq!(r.status, 303);
        assert_eq!(header(&r, "Location"), query["next"]);
        assert_eq!(request_link(&mut s, &t, false, cookie).status, 403);
    }
    let mut v = ending("admin", epoch());
    v["state"] = json!({"ignored":true});
    assert_eq!(request_link(&mut s, &token(&v), true, "").status, 200);
}

#[test]
fn a_taken_name_is_only_shown_once_to_the_right_browser() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "admin", "owner"), 303);
    let mut v = claims("admin", "use");
    v["sub"] = json!("other");
    v["next"] = json!("/tasks?x=1#today");
    let t = token(&v);
    let bad = sign(t.split_once('.').unwrap().0,"wrong");
    let page = |r: Response| {
        assert_eq!(r.status, 403);
        String::from_utf8(r.body).unwrap()
    };
    assert!(page(send(&mut s, &bad, false, "")).contains("href=\"/auth/start\""));
    let refused = page(request_link(&mut s, &t, false, ""));
    assert!(refused.contains("Try again") && refused.contains(&retry("/tasks?x=1#today")));
    assert!(!refused.contains("named admin"));
    assert!(page(send(&mut s, &t, false, "")).contains("This app already has an account named admin. Ask an admin of this app to remove it, then try again."));
    assert!(!page(send(&mut s, &t, false, "")).contains("named admin"));
}

#[test]
fn storage_errors_are_logged_once_and_kept_out_of_both_answers() {
    thread_local! {
        static LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mut s = fresh();
    s.app.db.execute("DROP TABLE _link_used", []).unwrap();
    crate::set_logger(|message| LOG.with(|lines| lines.borrow_mut().push(message.into())));
    for v in [claims("private-person", "owner"), ending("private-person", epoch())] {
        let r = send(&mut s, &token(&v), v["act"] == "end", "");
        assert_eq!(r.status, 500);
        let body = String::from_utf8(r.body).unwrap();
        assert!(body.contains("Something went wrong. Try again.") && !body.contains("_link_used"));
        LOG.with(|lines| {
            let lines = lines.take();
            assert_eq!(lines.iter().filter(|line| line.contains("_link_used")).count(), 1);
            // and the line every answer of 500 or more leaves
            assert_eq!(lines.iter().filter(|line| line.starts_with("request failed: ")).count(), 1);
            assert_eq!(lines.len(), 2);
            for secret in [KEY, BROWSER, "private-person", &state(BROWSER), &token(&v)] {
                assert!(!lines.iter().any(|line| line.contains(secret)));
            }
        });
    }
    crate::set_logger(|message| eprintln!("basewright: {message}"));
}

fn site(s: &mut Server, act: &str, t: &str) -> (u16, Value) {
    let req = Request {
        method: "POST".into(),
        path: format!("/api/v1/auth/link/{act}"),
        query: String::new(),
        body: json!({"t":t}).to_string().into_bytes(),
        headers: vec![],
        peer_loopback: false,
        peer_ip: None,
    };
    let r = s.handle(&req);
    assert!(!r.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Set-Cookie")));
    if r.status != 404 {
        assert!(r.headers.iter().any(|(_, v)| v == "no-store"));
    }
    (r.status, serde_json::from_slice(&r.body).unwrap())
}

#[test]
fn site_reports_and_replaces_limits_in_issue_order() {
    let mut s = fresh();
    let at = epoch();
    let original = crate::ctx();
    crate::set_ctx("previous", "screen");
    let signed = |act: &str, stamp: i64, limits: Value| {
        let mut v = ending("ignored", stamp);
        v.as_object_mut().unwrap().remove("sub");
        v["act"] = json!(act);
        v["limits"] = limits;
        token(&v)
    };
    let set = |s: &mut Server, i: i64, l: Value| site(s, "limits", &signed("limits", i, l));
    let both = json!({"records":{"max":5,"message":"  Hello  "},"files":{"max":12}});
    let t = signed("limits", at, both.clone());
    assert_eq!(site(&mut s, "end", &t).0, 403);
    assert_eq!(site(&mut s, "limits", &token(&ending("u", at))).0, 403);
    assert_eq!(site(&mut s, "usage", &t).0, 403);
    let payload = t.split_once('.').unwrap().0;
    assert_eq!(site(&mut s, "limits", &sign(payload, "wrong")).0, 403);
    assert_eq!(set(&mut s, at - 100, both.clone()).0, 403);
    let (status, v) = site(&mut s, "limits", &t);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["applied"], true);
    assert_eq!(v["limits_set"]["site"]["records"], 5);
    assert_eq!(crate::ctx(), ("previous".to_string(), "screen".to_string()));
    crate::set_ctx(&original.0, &original.1);
    let log: (String, String) = s
        .app
        .db
        .query_row("SELECT actor,surface FROM _audit WHERE entity='_limits'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(log, ("site".to_string(), "link".to_string()));
    assert_eq!(site(&mut s, "limits", &t).0, 403);
    assert_eq!(set(&mut s, at - 1, json!({})).1["applied"], false);
    for bad in [
        json!(true),
        json!({"other":null}),
        json!({"records":{}}),
        json!({"records":{"max":-1}}),
        json!({"files":{"max":1.5}}),
        json!({"files":{"max":9007199254740992_i64}}),
        json!({"files":{"max":0,"message":"line\nbreak"}}),
        json!({"records":{"max":1,"message":"a".repeat(301)}}),
    ] {
        let (status, v) = set(&mut s, at, bad);
        assert_eq!(status, 422, "{v}");
        assert_eq!(v["error"]["code"], "invalid_limits");
    }
    let t = signed("usage", at, Value::Null);
    assert_eq!(site(&mut s, "limits", &t).0, 403);
    let (status, v) = site(&mut s, "usage", &t);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["limits"]["records"]["max"], 5);
    assert_eq!(site(&mut s, "usage", &t).0, 403);
    let (_, v) = set(&mut s, at, json!({}));
    assert_eq!(v["applied"], true);
    assert_eq!(v["limits"], json!({"records":null,"files":null}));
    assert_eq!(v["limits_set"]["site"], json!({"records":null,"files":null}));
    assert_eq!(set(&mut s, at - 1, both).1["applied"], false);
    assert_eq!(
        s.app
            .db
            .query_row("SELECT COUNT(*) FROM _audit WHERE entity='_limits'", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
    s.links = None;
    for act in ["usage", "limits"] {
        assert_eq!(site(&mut s, act, "bad").0, 404);
    }
}

#[test]
fn the_site_pauses_an_app_and_lets_it_go_on_in_issue_order() {
    let mut s = fresh();
    let at = epoch();
    let signed = |stamp: i64, paused: Value| {
        let mut v = ending("ignored", stamp);
        v.as_object_mut().unwrap().remove("sub");
        v["act"] = json!("pause");
        v["paused"] = paused;
        token(&v)
    };
    let set = |s: &mut Server, stamp: i64, paused: Value| site(s, "pause", &signed(stamp, paused));
    let t = signed(at, json!(true));
    assert_eq!(site(&mut s, "limits", &t).0, 403, "signed for something else");
    assert_eq!(site(&mut s, "pause", &sign(t.split_once('.').unwrap().0, "wrong")).0, 403);
    assert!(!crate::pause::on(&s.app.db));
    for bad in [Value::Null, json!("true"), json!(1)] {
        let (status, v) = set(&mut s, at, bad);
        assert_eq!((status, &v["error"]["code"]), (422, &json!("invalid_pause")));
    }

    crate::automations::take_queued();
    assert_eq!(site(&mut s, "pause", &t), (200, json!({"applied":true,"paused":true})));
    assert_eq!(site(&mut s, "pause", &t).0, 403, "a link works once");
    assert!(crate::pause::on(&s.app.db));
    assert!(!crate::automations::take_queued());
    assert_eq!(set(&mut s, at, json!(true)).1["applied"], true);
    assert_eq!(set(&mut s, at - 1, json!(false)), (200, json!({"applied":false,"paused":true})));
    let usage = |s: &mut Server| {
        let mut v = ending("ignored", at);
        v["act"] = json!("usage");
        site(s, "usage", &token(&v)).1["paused"].clone()
    };
    assert_eq!(usage(&mut s), true);
    assert_eq!(set(&mut s, at, json!(false)), (200, json!({"applied":true,"paused":false})));
    assert_eq!(usage(&mut s), false);
    assert!(crate::automations::take_queued(), "the host sees to what waited");
    let log = {
        let mut q = s.app.db.prepare("SELECT actor || ' ' || surface || ' ' || action FROM _audit WHERE entity='_paused' ORDER BY rowid").unwrap();
        let rows = q.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    assert_eq!(log, ["site link pause", "site link resume"], "a repeated call changes nothing");

    set(&mut s, at, json!(true));
    let open = |s: &Server, links: bool| crate::limits::configure(&s.app.db, links, |_| None, |_| panic!()).unwrap();
    open(&s, true);
    assert!(crate::pause::on(&s.app.db), "a restart changes nothing");
    s.links = None;
    assert_eq!(site(&mut s, "pause", "bad").0, 404);
    open(&s, false);
    assert!(!crate::pause::on(&s.app.db), "nobody could end it");
}

#[test]
fn after_a_long_pause_only_what_was_due_within_a_day_is_done() {
    let s = fresh();
    let db = &s.app.db;
    let now = crate::unix_millis() as i64;
    let run = |sql: &str| db.execute(sql, params![]).unwrap();
    run("INSERT INTO _users (name, role, salt, hash, rounds) VALUES ('ada', 'owner', '', '', 1)");
    run("INSERT INTO _automation_settings (name, paused) VALUES ('off', 1)");
    for (id, hours) in [("old", 25), ("new", 23)] {
        let due = now - hours * 3_600_000;
        run(&format!("INSERT INTO _sends (id, entity, record, connector, record_version, attempt, state, tag, created_at, updated_at, due_at)
            VALUES ('{id}', 'Mail', '{id}', 'test', 1, 1, 'queued', '{id}', '', '', {due})"));
        run(&format!("INSERT INTO _webhook_outbox (id, webhook, body, due_at, status) VALUES ('{id}', 'site', '', {due}, 'queued')"));
        run(&format!("INSERT INTO _push_outbox (id, notification_id, subscription_id, due_at, status) VALUES ('{id}', 'n', 's', {due}, 'queued')"));
        run(&format!("INSERT INTO _agent_runs (id, agent, origin, task, status, provider, mode, model, transcript, log, created, created_at, requested_by, progress_at)
            VALUES ('{id}', 'bot', 'task', '', 'queued', '', '', '', '[]', '[]', {due}, '', 'ada', {due})"));
        for name in ["on", "off"] {
            run(&format!("INSERT INTO _automation_runs (id, \"key\", automation, trigger, entity, record_id, status, due_at, created_at, updated_at, root)
                VALUES ('{name}-{id}', '{name}-{id}', '{name}', '', 'Deal', 'd', 'queued', {due}, '', '', '')"));
        }
    }
    run("INSERT INTO _employee_mail_drafts (entity, record, employee, pending_version) VALUES ('Mail', 'd', 'bot', 1)");
    let states = |table: &str, column: &str| {
        let mut q = db.prepare(&format!("SELECT id || ' ' || {column} FROM {table} ORDER BY id")).unwrap();
        let rows = q.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap().join(", ")
    };

    let at = epoch();
    crate::pause::set(db, false, at).unwrap();
    assert_eq!(states("_sends", "state"), "new queued, old queued", "it wasn't paused");
    crate::pause::set(db, true, at).unwrap();
    crate::pause::set(db, false, at).unwrap();
    assert_eq!(states("_sends", "state"), "new queued, old failed");
    assert_eq!(states("_webhook_outbox", "status"), "new queued, old failed");
    assert_eq!(states("_push_outbox", "status"), "new queued, old dropped");
    assert_eq!(states("_agent_runs", "status"), "new queued, old failed");
    assert_eq!(states("_automation_runs", "status"), "off-new queued, off-old queued, on-new queued, on-old failed");
    let one = |sql: &str| db.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
    for sql in ["SELECT error FROM _sends WHERE id='old' AND due_at IS NULL AND apply_at IS NOT NULL", "SELECT error FROM _webhook_outbox WHERE id='old'",
        "SELECT problem FROM _agent_runs WHERE id='old'", "SELECT error FROM _automation_runs WHERE id='on-old'"] {
        assert!(one(sql).starts_with("The app was paused when this was due"), "{sql}");
    }
    assert_eq!(db.query_row("SELECT COUNT(*) FROM _employee_mail_drafts WHERE pending_version IS NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(one("SELECT body FROM _notifications WHERE title='This app was paused'"),
        "Due more than a day ago, so not done: 1 email, 1 webhook delivery, 1 automation run, 1 task of a digital employee. Start again what is still needed.");
}

#[test]
fn limits_example() {
    let doc = include_str!("../../../../../docs/limits.md");
    let tokens: Vec<_> = doc.lines().filter(|line| line.starts_with("eyJ")).collect();
    assert_eq!(tokens.len(), 2);
    assert!(doc.contains(KEY));
    for (t, act) in tokens.into_iter().zip(["limits", "usage"]) {
        let v = settings().verify(t, act, 1700000000, &mut String::new()).unwrap();
        if act == "limits" {
            assert_eq!(v["limits"]["records"]["max"], 5000);
        }
        let bytes = b64url_decode(t.split_once('.').unwrap().0).unwrap();
        assert!(doc.contains(std::str::from_utf8(&bytes).unwrap()));
    }
}

#[test]
fn pause_example() {
    let doc = include_str!("../../../../../docs/sign-in-links.md");
    let doc = doc.split("## Pausing an app").nth(1).unwrap();
    let t = doc.lines().find(|line| line.starts_with("eyJ")).unwrap();
    let v = settings().verify(t, "pause", 1700000000, &mut String::new()).unwrap();
    assert_eq!(v["paused"], true);
    let bytes = b64url_decode(t.split_once('.').unwrap().0).unwrap();
    assert!(doc.contains(std::str::from_utf8(&bytes).unwrap()));
}

#[test]
fn only_an_admin_session_can_read_the_report() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "owner1", "owner"), 303);
    assert_eq!(open(&mut s, "member1", "use"), 303);
    for (name, code) in [("owner1", 200), ("member1", 403)] {
        let cookie = start_session(&s.app.db, name).unwrap();
        let req = Request {
            method: "GET".into(),
            path: "/api/v1/usage".into(),
            query: String::new(),
            body: vec![],
            headers: vec![("Cookie".into(), format!("{COOKIE}={cookie}"))],
            peer_loopback: false,
            peer_ip: None,
        };
        let out = s.handle(&req);
        assert_eq!(out.status, code);
    }
}

#[test]
fn an_imported_account_goes_to_the_first_link_with_its_name() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "owner", "owner"), 303);
    for (name, hash, subject) in [("moved", "moved", None), ("local", "abc", None), ("other", "moved", Some("someone")), ("out", "moved", None)] {
        s.app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at, roles, link_subject) VALUES (?1, 'use', '', ?2, 1, 'then', '[\"clerk\"]', ?3)",
            params![name, hash, subject]).unwrap();
    }
    s.app.db.execute("INSERT INTO _suspended_users (name) VALUES ('out')", []).unwrap();
    assert_eq!(open(&mut s, "moved", "use"), 303);
    let kept = s.app.db.query_row("SELECT link_subject, hash, roles, created_at FROM _users WHERE name = 'moved'", [], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    }).unwrap();
    assert_eq!(kept, (subject(&claims("moved", "use")), "!".into(), "[\"clerk\"]".into(), "then".into()));
    assert_eq!(open(&mut s, "moved", "use"), 303, "and again");
    // a local account and somebody else's stay theirs, and a suspended person stays out
    for name in ["local", "other", "out"] {
        assert_ne!(open(&mut s, name, "use"), 303, "{name}");
    }
    assert_eq!(s.app.db.query_row("SELECT COUNT(*) FROM _users WHERE link_subject IN (?1, ?2)", params![subject(&claims("local", "use")), subject(&claims("other", "use"))], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

fn call_with_key(s: &mut Server, method: &str, body: &Value, key: &str) -> Response {
    s.handle(&Request {
        method: method.into(),
        path: "/api/v1/keys".into(),
        query: String::new(),
        body: body.to_string().into_bytes(),
        headers: vec![
            ("Authorization".into(), format!("Bearer {key}")),
            ("Content-Type".into(), "application/json".into()),
        ],
        peer_loopback: false,
        peer_ip: None,
    })
}

fn key_made_with(s: &mut Server, name: &str, key: &str) -> String {
    let made = call_with_key(s, "POST", &json!({"name": name, "scope": "owner"}), key);
    assert_eq!(made.status, 201);
    let v: Value = serde_json::from_slice(&made.body).unwrap();
    v["key"].as_str().unwrap().into()
}

fn enter_at(s: &mut Server, name: &str, role: &str, iat: i64) {
    let mut v = claims(name, role);
    v["iat"] = json!(iat);
    assert_eq!(send(s, &token(&v), false, "").status, 303);
}

#[test]
fn a_key_made_with_a_key_follows_the_person() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "a", "owner"), 303);
    assert_eq!(open(&mut s, "b", "owner"), 303);
    let first = auth::create_for(&s.app.db, "first", Scope::Owner, &[], Some("b")).unwrap();
    let second = key_made_with(&mut s, "second", &first);
    let third = key_made_with(&mut s, "third", &second);
    let service = auth::create(&s.app.db, "cli", Scope::Owner, &[]).unwrap();
    let from_service = key_made_with(&mut s, "from-cli", &service);
    let list = |s: &mut Server, key: &str| call_with_key(s, "GET", &Value::Null, key).status;

    set_role(&s.app.db, "b", Scope::Use).unwrap();
    for key in [&first, &second, &third] {
        assert_eq!(list(&mut s, key), 403);
    }
    set_role(&s.app.db, "b", Scope::Owner).unwrap();
    assert_eq!(list(&mut s, &third), 200);
    assert_eq!(send(&mut s, &token(&ending("b", epoch())), true, "").status, 200);
    for key in [&first, &second, &third] {
        assert_eq!(list(&mut s, key), 401);
    }
    remove(&s.app.db, "b").unwrap();
    let left: i64 = s.app.db.query_row("SELECT COUNT(*) FROM _keys", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 2, "only the keys made without a person stay");
    for key in [&service, &from_service] {
        assert_eq!(list(&mut s, key), 200);
    }
}

#[test]
fn an_admin_whose_access_ended_returns_with_the_role_of_the_link() {
    let mut s = fresh();
    assert_eq!(open(&mut s, "a", "owner"), 303);
    let key = auth::create_for(&s.app.db, "personal", Scope::Owner, &[], Some("a")).unwrap();
    let mut at = epoch() - 5;
    for (role, scope) in [("use", Scope::Use), ("build", Scope::Build), ("owner", Scope::Owner)] {
        set_role(&s.app.db, "a", Scope::Owner).unwrap();
        assert_eq!(send(&mut s, &token(&ending("a", at)), true, "").status, 200);
        enter_at(&mut s, "a", role, at + 1);
        assert_eq!(role_of(&s.app.db, "a"), Some(scope));
        assert_eq!(auth::authenticate(&s.app.db, Some(&key)).unwrap().scope, scope);
        at += 2;
    }
    let lowered: i64 = s
        .app
        .db
        .query_row("SELECT COUNT(*) FROM _audit WHERE action LIKE 'change role from owner to % by link'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(lowered, 2);

    // Without an end the People page keeps the last word, and so it does for
    // access below admin after one.
    enter_at(&mut s, "a", "use", at);
    assert_eq!(role_of(&s.app.db, "a"), Some(Scope::Owner));
    enter_at(&mut s, "b", "use", at);
    set_role(&s.app.db, "b", Scope::Build).unwrap();
    assert_eq!(send(&mut s, &token(&ending("b", at)), true, "").status, 200);
    enter_at(&mut s, "b", "use", at + 1);
    assert_eq!(role_of(&s.app.db, "b"), Some(Scope::Build));
}
