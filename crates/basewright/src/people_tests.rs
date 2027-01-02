// `list_people` (MCP) and GET /api/v1/users: an account's app roles are readable only by an admin
// (owner scope), whoever asks and however (a key, a person through MCP); never a password hash.
use basewright_core::{auth::{self, Actor, Scope, Via}, route, users, App};
use serde_json::json;

fn app() -> App {
    let db = crate::open_db(":memory:").unwrap();
    let contract = json!({"app":{"name":"test"},"roles":{"engineer":{"title":"Engineer"},"admin":{"title":"Administrator"}},"entities":{
        "Staff":{"fields":{"name":{"type":"text"},"login":{"type":"user"}},"access":[{"roles":["engineer"],"allow":["read"]},{"roles":["admin"],"allow":["all"]}]}}});
    basewright_core::ensure_tables(&db, &contract).unwrap();
    users::create(&db, "test-member", "Long-enough-pass-1", Scope::Use).unwrap();
    users::set_roles(&db, "test-member", &["engineer".to_string()]).unwrap();
    App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None }
}

fn actor(scope: Scope, key: bool, roles: &[&str]) -> Actor {
    Actor { mailbox: None, send_from: None, external: None, via: Via::Mcp, client: Some("test".into()), owner: None, name: "caller".into(), scope, all_data: false, key, roles: roles.iter().map(|r| r.to_string()).collect() }
}

#[test]
fn list_people_is_for_admins_only_and_gives_roles() {
    let mut app = app();
    for scope in [Scope::Use, Scope::Build, Scope::Owner] {
        for key in [false, true] {
            // an app role (even the contract's admin) does not unlock account roles: only owner scope does
            let a = actor(scope, key, &["admin", "engineer"]);
            let tools = basewright_core::mcp::handle(&mut app, &a, &json!({"id":1,"method":"tools/list"})).unwrap();
            let names: Vec<_> = tools["result"]["tools"].as_array().unwrap().iter().filter_map(|v| v["name"].as_str()).collect();
            assert_eq!(names.contains(&"list_people"), scope == Scope::Owner, "{scope:?} key={key}");
            let reply = basewright_core::mcp::handle(&mut app, &a, &json!({"id":2,"method":"tools/call","params":{"name":"list_people","arguments":{}}})).unwrap();
            let text = reply.to_string();
            let refused = reply.get("error").is_some() || reply["result"]["isError"] == json!(true);
            assert_eq!(refused, scope != Scope::Owner, "{scope:?} key={key}: {text}");
            if scope == Scope::Owner {
                assert!(text.contains("test-member") && text.contains("engineer"), "{text}");
            } else {
                assert!(!text.contains("engineer"), "roles leaked to {scope:?}: {text}");
            }
            assert!(!text.contains("Long-enough-pass-1") && !text.contains("$argon") && !text.contains("hash"), "{text}");
        }
    }
}

#[test]
fn people_writes_require_a_signed_in_owner() {
    let mut app = app();
    users::create(&app.db, "root", "a long root password", Scope::Owner).unwrap();
    let token = users::start_session(&app.db, "root").unwrap();
    let owner = users::session(&app.db, &token).unwrap();
    let secret = auth::create(&app.db, "owner-key", Scope::Owner, &[]).unwrap();
    let key = auth::authenticate(&app.db, Some(&secret)).unwrap();

    let (status, body) = route(&mut app, &key, "GET", "/api/v1/users", "").unwrap();
    assert_eq!(status, 200);
    assert!(body["items"].as_array().unwrap().iter().any(|u| u["name"] == "test-member" && u["roles"] == json!(["engineer"])));

    for (method, path, body, status) in [
        ("POST", "/api/v1/users", r#"{"name":"bea","password":"a long bea password","role":"owner"}"#, 201),
        ("POST", "/api/v1/users/test-member/role", r#"{"role":"owner"}"#, 200),
        ("POST", "/api/v1/users/test-member/roles", r#"{"roles":["admin"]}"#, 200),
        ("POST", "/api/v1/users/test-member/password", r#"{"password":"a new long password"}"#, 200),
        ("DELETE", "/api/v1/users/test-member", "", 200),
    ] {
        let error = route(&mut app, &key, method, path, body).unwrap_err();
        assert_eq!((error.0, error.1, error.2.as_str(), error.3), (
            403, "screen_only",
            "people and their access can only be changed by a signed-in owner on the screen, not with an API key",
            None,
        ), "{method} {path}");
        assert_eq!(route(&mut app, &owner, method, path, body).unwrap().0, status, "{method} {path}");
    }
}

#[test]
fn command_line_accepts_plus_in_account_names() {
    let dir = std::env::temp_dir().join(format!("people-{}", users::setup_code()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("accounts.db");
    let args = ["add", "lee+work", "--db", path.to_str().unwrap(), "--password", "temporary password"];
    assert_eq!(crate::user_cmd(&args.map(String::from)), 0);
    assert!(users::exists(&crate::open_db(path.to_str().unwrap()).unwrap(), "lee+work"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_key_keeps_only_the_roles_its_maker_still_holds() {
    let contract = r#"
app: { name: keys }
roles:
  clerk: { title: Clerk }
  lead: { title: Lead, inherits: [clerk] }
  manager: { title: Manager }
entities:
  Note:
    fields: { text: { type: text } }
"#;
    let (db, _) = crate::test_support::open(contract);
    basewright_core::changes::ensure(&db).unwrap();
    users::ensure(&db).unwrap();
    auth::ensure(&db).unwrap();
    basewright_core::changes::sync_from_disk(&db, contract).unwrap();
    for name in ["ann", "ben"] {
        users::create(&db, name, "Long-enough-pass-1", Scope::Owner).unwrap();
    }
    let all: Vec<String> = ["clerk", "lead", "manager"].map(String::from).to_vec();
    let key = auth::create_for(&db, "sync", Scope::Use, &all, Some("ann")).unwrap();
    let alone = auth::create(&db, "command-line", Scope::Use, &all).unwrap();
    let roles = |key: &str| auth::authenticate(&db, Some(key)).unwrap().roles;
    assert_eq!(roles(&key), all, "an admin may give a key any role");
    users::set_role(&db, "ann", Scope::Use).unwrap();
    assert!(roles(&key).is_empty(), "no longer an admin, and no role of their own");
    users::set_roles(&db, "ann", &["lead".to_string()]).unwrap();
    assert_eq!(roles(&key), ["clerk", "lead"], "what they hold now, inherited ones included");
    assert_eq!(roles(&alone), all, "a key made on the command line stands alone");
    users::set_role(&db, "ann", Scope::Owner).unwrap();
    assert_eq!(roles(&key), all);
}
