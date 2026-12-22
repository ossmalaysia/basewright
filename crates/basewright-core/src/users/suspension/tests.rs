use super::*;
use crate::{auth, changes, db::test_sqlite::Sqlite, oauth, route, users, App};
use serde_json::json;

const CONFIG: &str = r#"
app: {name: memberships}
roles:
  operator: {title: Operator}
entities:
  Request:
    fields:
      state: {type: enum, values: [Open, Approved], default: Open}
    lifecycle:
      field: state
      initial: Open
      states: [Open, Approved]
      transitions:
        - {name: approve, from: [Open], to: Approved, approval: true}
  Membership:
    fields:
      login: {type: user, required: true, unique: true}
      state: {type: enum, values: [Open, Closed], default: Open}
    lifecycle:
      field: state
      initial: Open
      states: [Open, Closed]
      terminal: [Closed]
      transitions:
        - {name: close, from: [Open], to: Closed, roles: [operator], suspend_user: login}
"#;

fn setup() -> App {
    let db = Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    let contract = changes::parse_and_check(CONFIG).unwrap();
    crate::ensure_tables(&db, &contract).unwrap();
    users::ensure(&db).unwrap();
    auth::ensure(&db).unwrap();
    oauth::ensure(&db).unwrap();
    for (name, scope) in [("root", "owner"), ("op", "use"), ("design", "build"), ("person", "use"), ("peer", "use")] {
        db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, ?2, '', '', 1, '2026-01-01')",
            params![name, scope]).unwrap();
    }
    users::set_roles(&db, "op", &["operator".to_string()]).unwrap();
    App { db, contract, contract_path: String::new(), files: None, throttle: users::Throttle::default() }
}

fn link(app: &mut App, who: &str) -> String {
    let root = actor_for(&app.db, "root").unwrap();
    let (_, rec) = route(app, &root, "POST", "/api/v1/records/Membership", &json!({"login": who}).to_string()).unwrap();
    format!("/api/v1/records/Membership/{}", rec["id"].as_str().unwrap())
}

const CLOSE: &str = r#"{"state":"Closed"}"#;

#[test]
fn contract_requires_protected_link_and_named_roles() {
    for (key, invalid) in [
        ("unique: true", "unique: false"),
        ("required: true", "required: false"),
        ("type: user", "type: text"),
        ("roles: [operator], ", ""),
        ("roles: [operator]", "roles: []"),
        ("suspend_user: login", "suspend_user: missing"),
        ("suspend_user: login", "suspend_user: login, inputs: [login]"),
    ] {
        let errs = changes::parse_and_check(&CONFIG.replace(key, invalid)).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("suspend_user")), "{errs:?}");
    }
}

#[test]
fn closing_suspends_until_explicit_reactivation_and_never_restores_credentials() {
    let mut app = setup();
    let operator = actor_for(&app.db, "op").unwrap();
    let owner = actor_for(&app.db, "root").unwrap();
    let record = link(&mut app, "person");
    crate::push::download_notice(&app.db, "person", "recent", true).unwrap();
    let password = "sample password";
    users::set_password(&app.db, "person", password).unwrap();
    let check_password = |app: &mut App| matches!(users::verify(&app.db, &mut app.throttle, "person", password, None), users::Login::Ok(_));
    assert!(check_password(&mut app));
    let session = users::start_session(&app.db, "person").unwrap();
    let other = users::start_session(&app.db, "peer").unwrap();
    let key = auth::create_for(&app.db, "example", Scope::Use, &[], Some("person")).unwrap();
    let independent = auth::create(&app.db, "person", Scope::Use, &[]).unwrap();
    app.db.execute_batch("INSERT INTO _oauth_tokens (hash, actor, kind) VALUES ('a','person','refresh'),('b','person','access');
        INSERT INTO _oauth_codes (hash, actor) VALUES ('c','person');").unwrap();
    assert_eq!(route(&mut app, &operator, "PATCH", &record, CLOSE).unwrap().0, 200);
    assert!(users::exists(&app.db, "person"));
    assert_eq!(download_notices(&app.db, "person"), 0);
    assert!(!check_password(&mut app));
    assert!(actor_for(&app.db, "person").is_none());
    assert!(users::session(&app.db, &session).is_none());
    assert!(users::session(&app.db, &other).is_some());
    assert!(users::start_session(&app.db, "person").is_err());
    assert!(users::set_role(&app.db, "person", Scope::Owner).is_err());
    // A key the person made stops working while they are suspended; a key
    // made without a person (the command line) stands alone.
    assert!(auth::authenticate(&app.db, Some(&key)).is_err());
    assert!(auth::authenticate(&app.db, Some(&independent)).is_ok());
    for table in ["_oauth_tokens", "_oauth_codes"] {
        assert_eq!(app.db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
    let list = route(&mut app, &owner, "GET", "/api/v1/users", "").unwrap().1;
    assert!(list["items"].as_array().unwrap().iter().any(|u| u["name"] == "person" && u["suspended"] == true));
    let path = "/api/v1/users/person/reactivate";
    let key = Actor { key: true, ..owner.clone() };
    let delegated = Actor { via: Via::Mcp, ..owner.clone() };
    for actor in [&operator, &key, &delegated] {
        assert_eq!(route(&mut app, actor, "POST", path, "{}").unwrap_err().0, 403);
    }
    assert_eq!(route(&mut app, &owner, "POST", path, "{}").unwrap().0, 200);
    assert!(check_password(&mut app));
    assert!(users::session(&app.db, &session).is_none());
    assert_eq!(route(&mut app, &owner, "GET", &record, "").unwrap().1["state"], "Closed");
    assert_eq!(route(&mut app, &owner, "POST", path, "{}").unwrap_err().0, 409);
    assert_eq!(app.db.query_row("SELECT COUNT(*) FROM _audit WHERE entity = '_user' AND record_id = 'person'", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
}

#[test]
fn cannot_choose_another_account_or_use_an_unverified_import() {
    let mut app = setup();
    let op = actor_for(&app.db, "op").unwrap();
    let owner = actor_for(&app.db, "root").unwrap();
    let peer = actor_for(&app.db, "peer").unwrap();
    let key = Actor { key: true, ..owner.clone() };
    let oauth = Actor { via: Via::Api, ..op.clone() };
    for actor in [&op, &key, &oauth] {
        assert_eq!(route(&mut app, actor, "POST", "/api/v1/records/Membership", r#"{"login":"person"}"#).unwrap_err().0, 403);
    }
    let record = link(&mut app, "person");
    for actor in [&key, &oauth, &peer] {
        assert_eq!(route(&mut app, actor, "PATCH", &record, CLOSE).unwrap_err().0, 403);
    }
    for body in [r#"{"login":"peer"}"#, r#"{"login":"peer","state":"Closed"}"#] {
        assert_eq!(route(&mut app, &op, "PATCH", &record, body).unwrap_err().0, 403);
    }
    for privileged in ["root", "design", "op"] {
        let path = link(&mut app, privileged);
        assert_eq!(route(&mut app, &op, "PATCH", &path, CLOSE).unwrap_err().0, 403);
    }
    // A legacy import bypasses lifecycle checks and carries no authority.
    app.db.execute("INSERT INTO \"Membership\" (id,data,created_at,updated_at) VALUES ('old',?1,'','')",
        params![r#"{"login":"peer","state":"Open"}"#]).unwrap();
    assert_eq!(route(&mut app, &op, "PATCH", "/api/v1/records/Membership/old", CLOSE).unwrap_err().0, 403);
    assert!(names(&app.db).unwrap().is_empty());
    assert_eq!(route(&mut app, &owner, "PATCH", "/api/v1/records/Membership/old", CLOSE).unwrap().0, 200);
}

#[test]
fn suspension_and_record_change_roll_back_together() {
    let mut app = setup();
    let record = link(&mut app, "person");
    let op = actor_for(&app.db, "op").unwrap();
    let session = users::start_session(&app.db, "person").unwrap();
    crate::push::download_notice(&app.db, "person", "recent", true).unwrap();
    app.db.execute_batch("CREATE TRIGGER block_record BEFORE UPDATE ON \"Membership\" BEGIN SELECT RAISE(ABORT, 'test refusal'); END;").unwrap();
    assert!(route(&mut app, &op, "PATCH", &record, CLOSE).is_err());
    assert!(users::session(&app.db, &session).is_some());
    assert_eq!(download_notices(&app.db, "person"), 1);
    assert!(names(&app.db).unwrap().is_empty());
    assert_eq!(route(&mut app, &op, "GET", &record, "").unwrap().1["state"], "Open");
}

#[test]
fn reused_name_does_not_reauthorize_a_previous_account_link() {
    let mut app = setup();
    let record = link(&mut app, "person");
    let op = actor_for(&app.db, "op").unwrap();
    crate::push::download_notice(&app.db, "person", "recent", true).unwrap();
    users::remove(&app.db, "person").unwrap();
    users::create(&app.db, "person", "new account password", Scope::Use).unwrap();
    assert_eq!(download_notices(&app.db, "person"), 0);
    assert_eq!(route(&mut app, &op, "PATCH", &record, CLOSE).unwrap_err().0, 403);
    assert!(users::active(&app.db, "person"));
}

#[test]
fn older_user_tables_migrate_on_startup() {
    let db = Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    db.execute_batch("CREATE TABLE _users (name TEXT PRIMARY KEY, role TEXT, salt TEXT, hash TEXT, rounds INTEGER, created_at TEXT);
        INSERT INTO _users VALUES ('admin', 'owner', '', '', 1, '2025-01-01');").unwrap();
    users::ensure(&db).unwrap();
    users::ensure(&db).unwrap();
    // The standalone user CLI may have no job or notification tables.
    users::set_roles(&db, "admin", &["operator".into()]).unwrap();
    let session = users::start_session(&db, "admin").unwrap();
    assert_eq!(users::session(&db, &session).unwrap().scope, Scope::Owner);
    assert!(names(&db).unwrap().is_empty());
}

#[test]
fn owner_can_remove_a_suspended_account_without_reactivating_it() {
    let mut app = setup();
    let record = link(&mut app, "person");
    let op = actor_for(&app.db, "op").unwrap();
    let owner = actor_for(&app.db, "root").unwrap();
    route(&mut app, &op, "PATCH", &record, CLOSE).unwrap();
    assert!(!users::active(&app.db, "person"));
    route(&mut app, &owner, "DELETE", "/api/v1/users/person", "").unwrap();
    assert!(!users::exists(&app.db, "person"));
    assert!(names(&app.db).unwrap().is_empty());
    users::create(&app.db, "person", "distinct password", Scope::Use).unwrap();
    assert!(users::active(&app.db, "person"));
}

#[test]
fn an_already_authenticated_approver_cannot_act_after_suspension() {
    let mut app = setup();
    let record = link(&mut app, "person");
    let op = actor_for(&app.db, "op").unwrap();
    let person = actor_for(&app.db, "person").unwrap();
    let request = route(&mut app, &op, "POST", "/api/v1/records/Request", "{}").unwrap().1;
    let path = format!("/api/v1/records/Request/{}", request["id"].as_str().unwrap());
    route(&mut app, &op, "PATCH", &record, CLOSE).unwrap();
    let body = r#"{"state":"Approved"}"#;
    assert_eq!(route(&mut app, &person, "PATCH", &path, body).unwrap_err().0, 403);
    route(&mut app, &op, "PATCH", &path, body).unwrap();
}

#[test]
fn contract_approval_names_the_move_that_can_suspend_accounts() {
    let app = setup();
    let new = changes::parse_and_check(CONFIG).unwrap();
    let old = changes::parse_and_check(&CONFIG.replace(", suspend_user: login", "")).unwrap();
    for base in [&old, &json!({})] {
        let report = changes::report(&app.db, base, &new);
        assert!(report["changes"].as_array().unwrap().iter().any(|line| {
            let text = line["text"].as_str().unwrap();
            line["kind"] == "account_suspension" && text.contains("Membership.close")
                && text.contains("login") && text.contains("operator")
        }), "{report}");
    }
    let unchanged = changes::report(&app.db, &new, &new);
    assert!(unchanged["changes"].as_array().unwrap().is_empty());
}

fn download_notices(db: &Connection, name: &str) -> i64 {
    db.query_row("SELECT COUNT(*) FROM _notifications WHERE \"user\" = ?1 AND entity = '_download'",
        params![name], |r| r.get(0)).unwrap()
}

#[test]
fn changing_access_forgets_only_the_affected_accounts_download_notices() {
    let app = setup();
    let db = &app.db;
    crate::push::download_notice(db, "person", "first", true).unwrap();
    crate::push::download_notice(db, "peer", "second", false).unwrap();
    crate::push::enqueue(db, "person", "ordinary", ("Notice", None, None), None, None).unwrap();
    users::set_role(db, "person", Scope::Use).unwrap();
    users::set_roles(db, "person", &[]).unwrap();
    assert_eq!(download_notices(db, "person"), 1);
    users::set_roles(db, "person", &["operator".into()]).unwrap();
    assert_eq!(download_notices(db, "person"), 0);
    crate::push::download_notice(db, "person", "third", false).unwrap();
    users::set_role(db, "person", Scope::Build).unwrap();
    assert_eq!(download_notices(db, "person"), 0);
    assert_eq!(download_notices(db, "peer"), 1);
    assert_eq!(crate::push::unread_count(db, &actor_for(db, "person").unwrap()).unwrap(), 1);
}

#[test]
fn failed_download_cleanup_rolls_back_access_changes() {
    let app = setup();
    let db = &app.db;
    crate::push::download_notice(db, "person", "first", true).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_cleanup BEFORE DELETE ON _notifications
        BEGIN SELECT RAISE(ABORT, 'test refusal'); END;").unwrap();
    assert!(users::set_role(db, "person", Scope::Build).is_err());
    assert!(users::set_roles(db, "person", &["operator".into()]).is_err());
    assert!(users::remove(db, "person").is_err());
    let person = actor_for(db, "person").unwrap();
    assert_eq!(person.scope, Scope::Use);
    assert!(person.roles.is_empty());
    assert_eq!(download_notices(db, "person"), 1);
}

#[test]
fn a_key_never_does_more_than_the_person_who_made_it_may_now() {
    let app = setup();
    let key = auth::create_for(&app.db, "made-by-design", Scope::Owner, &[], Some("design")).unwrap();
    assert_eq!(auth::authenticate(&app.db, Some(&key)).unwrap().scope, Scope::Build, "capped at their role");
    users::set_role(&app.db, "design", Scope::Use).unwrap();
    let after = auth::authenticate(&app.db, Some(&key)).unwrap();
    assert_eq!((after.scope, after.all_data), (Scope::Use, false), "a demotion caps it again");
    users::remove(&app.db, "design").unwrap();
    assert!(auth::authenticate(&app.db, Some(&key)).is_err(), "removing the person removes their keys");
    assert_eq!(app.db.query_row("SELECT COUNT(*) FROM _keys WHERE created_by = 'design'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}
