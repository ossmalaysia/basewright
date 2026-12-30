use basewright_core::auth::{self, Scope};
use basewright_core::channels::{MCP_PATH, TOKEN_PATH};
use basewright_core::http::{Request, Server};
use basewright_core::{params, users, App};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const CHANNELS: &str = "/api/v1/external/channels";
const TOOLS: [&str; 6] = [
    "describe_app",
    "list_records",
    "get_record",
    "search_records",
    "create_record",
    "update_record",
];
const CONTRACT: &str = r#"
external:
  subject_entity: Member
  identities:
    mailbox: { field: address, match: lower }
    dialing: { field: number, match: phone }
    local: { field: local, match: lid }
    handle: name
  access_flag: enabled
roles:
  subscriber: { external: true }
  staff: {}
entities:
  Member:
    fields:
      name: { type: text }
      address: { type: text }
      number: { type: text }
      local: { type: text }
      account: { type: ref, entity: Account }
      enabled: { type: bool }
    access:
      - { roles: [subscriber], allow: [read], where: "id == user.subject", fields: [name] }
  Account:
    fields:
      name: { type: text }
    computed:
      order_total: { type: number, rollup: { entity: Order, via: account, op: sum, field: amount } }
    access:
      - { roles: [subscriber], allow: [read], where: "id == user.subject.account", fields: [name, order_total] }
    related:
      orders: { entity: Order, via: account }
  Order:
    label: "{name} {peer.name}"
    fields:
      name: { type: text, searchable: true }
      member: { type: ref, entity: Member }
      account: { type: ref, entity: Account }
      peer: { type: ref, entity: Order }
      amount: { type: number }
      private_note: { type: text, searchable: true }
    access:
      - { roles: [subscriber], allow: [read, create, update], where: "member == user.subject", fields: [name, member, account, peer, amount] }
  Notice:
    fields:
      name: { type: text }
      member: { type: ref, entity: Member }
    access:
      - { roles: [subscriber], allow: [read], public: true, where: "name == 'Public' || member == user.subject", fields: [name] }
  Internal:
    fields:
      name: { type: text }
"#;

fn seed(server: &Server, entity: &str, id: &str, data: Value) {
    server.app.db.execute(
        &format!(r#"INSERT INTO "{entity}" (id, version, created_at, updated_at, data) VALUES (?1, 1, ?2, ?2, ?3)"#),
        params![id, "2026-01-01T00:00:00Z", data.to_string()],
    ).unwrap();
}

fn fixture() -> (Server, (String, String)) {
    let (db, contract) = crate::test_support::open(CONTRACT);
    auth::ensure(&db).unwrap();
    users::ensure(&db).unwrap();
    users::create(&db, "admin", "test-admin-password", Scope::Owner).unwrap();
    let cookie = session(&db, "admin");
    let app = App {
        db,
        contract,
        contract_path: String::new(),
        throttle: Default::default(),
        files: None,
    };
    let server = Server::new(app, "", false, false);
    seed(&server, "Account", "a1", json!({"name":"Shared account"}));
    seed(
        &server,
        "Member",
        "m1",
        json!({"name":"First", "account":"a1", "address":"First@Example.COM", "number":"(01) 23", "local":"10-20:9@lid", "enabled":true}),
    );
    seed(
        &server,
        "Member",
        "m2",
        json!({"name":"Second", "account":"a1", "address":"second@example.com", "enabled":true}),
    );
    seed(
        &server,
        "Order",
        "o1",
        json!({"name":"First order", "member":"m1", "account":"a1", "peer":"o2", "amount":12, "private_note":"Hidden detail"}),
    );
    seed(
        &server,
        "Order",
        "o2",
        json!({"name":"Second order", "member":"m2", "account":"a1", "amount":24}),
    );
    seed(&server, "Notice", "pub", json!({"name":"Public"}));
    seed(
        &server,
        "Notice",
        "priv",
        json!({"name":"Private", "member":"m1"}),
    );
    (server, cookie)
}

fn session(db: &basewright_core::Connection, name: &str) -> (String, String) {
    (
        "Cookie".into(),
        format!(
            "{}={}",
            users::COOKIE,
            users::start_session(db, name).unwrap()
        ),
    )
}

fn bearer(value: &str) -> (String, String) {
    ("Authorization".into(), format!("Bearer {value}"))
}

fn request(
    server: &mut Server,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: Value,
) -> (u16, Value) {
    let res = server.handle(&Request {
        method: method.into(),
        path: path.into(),
        query: String::new(),
        body: body.to_string().into_bytes(),
        headers: headers.to_vec(),
        peer_loopback: false,
        peer_ip: None,
    });
    (
        res.status,
        serde_json::from_slice(&res.body).unwrap_or(Value::Null),
    )
}

fn channel(tools: &[&str]) -> Value {
    json!({"name":"agent", "role":"subscriber", "subject_kinds":["mailbox", "dialing", "local"], "tools":tools})
}

fn create(server: &mut Server, cookie: &(String, String), tools: &[&str]) -> String {
    let (status, body) = request(
        server,
        "POST",
        CHANNELS,
        std::slice::from_ref(cookie),
        channel(tools),
    );
    assert_eq!(status, 201, "{body}");
    body["secret"].as_str().unwrap().into()
}

fn exchange(server: &mut Server, secret: &str, subject: &str) -> (u16, Value) {
    request(
        server,
        "POST",
        TOKEN_PATH,
        &[bearer(secret)],
        json!({"subject":subject}),
    )
}

fn issue(server: &mut Server, secret: &str, subject: &str) -> String {
    let (status, body) = exchange(server, secret, subject);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["expires_in"], 900);
    body["token"].as_str().unwrap().into()
}

fn call(server: &mut Server, token: &str, tool: &str, args: Value) -> Result<Value, Value> {
    let (status, response) = request(
        server,
        "POST",
        MCP_PATH,
        &[bearer(token)],
        json!({
            "jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":tool,"arguments":args}
        }),
    );
    assert_eq!(status, 200, "{response}");
    if response.get("error").is_some() {
        return Err(response["error"].clone());
    }
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let data = serde_json::from_str(text).unwrap_or_else(|_| json!(text));
    if response["result"]["isError"] == true {
        Err(data)
    } else {
        Ok(data)
    }
}

fn ids(data: &Value) -> Vec<&str> {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect()
}

#[test]
fn channel_management_and_credentials_are_restricted_to_their_endpoints() {
    let (mut server, cookie) = fixture();
    let owner_key = auth::create(&server.app.db, "owner-key", Scope::Owner, &[]).unwrap();
    let owner = std::slice::from_ref(&cookie);
    users::create(&server.app.db, "viewer", "test-viewer-password", Scope::Use).unwrap();
    let viewer = [session(&server.app.db, "viewer")];
    assert_eq!(
        request(&mut server, "POST", CHANNELS, &viewer, channel(&TOOLS)).0,
        403
    );
    assert_eq!(
        request(
            &mut server,
            "GET",
            CHANNELS,
            &[bearer(&owner_key)],
            Value::Null
        )
        .0,
        403
    );
    for (field, value) in [
        ("role", json!("staff")),
        ("subject_kinds", json!(["unknown"])),
        ("tools", json!(["related"])),
    ] {
        let mut data = channel(&TOOLS);
        data[field] = value;
        let (status, body) = request(&mut server, "POST", CHANNELS, owner, data);
        assert_eq!(status, 422);
        assert_eq!(body["error"]["field"], field);
    }

    let secret = create(&mut server, &cookie, &["get_record", "describe_app"]);
    let (_, listed) = request(&mut server, "GET", CHANNELS, owner, Value::Null);
    assert_eq!(listed["items"][0]["created_by"], "admin");
    assert_eq!(listed["items"][0]["enabled"], true);
    assert!(!listed.to_string().contains(&secret));
    let stored: String = server
        .app
        .db
        .query_row(
            "SELECT hash FROM _external_channels WHERE name = 'agent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, basewright_core::auth::hex(&Sha256::digest(secret.as_bytes())));
    assert_eq!(
        exchange(&mut server, "kl_channel_wrong", "mailbox:first@example.com").0,
        401
    );
    for subject in ["handle:First", "unknown:First", "mailbox:", "untyped"] {
        assert_eq!(exchange(&mut server, &secret, subject).0, 422, "{subject}");
    }
    let token = issue(&mut server, &secret, "mailbox:first@example.com");
    let digest: String = server
        .app
        .db
        .query_row("SELECT hash FROM _external_tokens", [], |r| r.get(0))
        .unwrap();
    assert_eq!(digest, basewright_core::auth::hex(&Sha256::digest(token.as_bytes())));
    let tools = json!({"jsonrpc":"2.0", "method":"tools/list", "id":1});
    for credential in [
        vec![bearer(&owner_key)],
        vec![bearer(&secret)],
        vec![cookie.clone()],
        vec![],
    ] {
        assert_eq!(
            request(&mut server, "POST", MCP_PATH, &credential, tools.clone()).0,
            401
        );
    }
    for credential in [&token, &secret] {
        for (method, path) in [
            ("POST", "/mcp"),
            ("GET", "/api/v1/records/Order"),
            ("GET", "/"),
            ("GET", MCP_PATH),
        ] {
            assert_eq!(
                request(
                    &mut server,
                    method,
                    path,
                    &[bearer(credential), cookie.clone()],
                    tools.clone()
                )
                .0,
                401,
                "{path}"
            );
        }
    }
    assert_eq!(
        exchange(&mut server, &token, "mailbox:first@example.com").0,
        401
    );
    let (status, listed) = request(
        &mut server,
        "POST",
        MCP_PATH,
        &[bearer(&token)],
        tools.clone(),
    );
    assert_eq!(status, 200);
    let names: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["describe_app", "get_record"]);
    for tool in [
        "related", "list_records", "get_contract", "ask_manager", "save_skill",
        "open_workspace", "workspace_theme", "workspace_read", "workspace_action",
        "workspace_html_document", "workspace_pdf_module",
    ] {
        assert_eq!(
            call(&mut server, &token, tool, json!({"entity":"Order"})).unwrap_err()["code"],
            -32602,
            "{tool}"
        );
    }

    server
        .app
        .db
        .execute("UPDATE _external_tokens SET expires = 0", [])
        .unwrap();
    assert_eq!(
        request(
            &mut server,
            "POST",
            MCP_PATH,
            &[bearer(&token)],
            tools.clone()
        )
        .0,
        401
    );
    let active = issue(&mut server, &secret, "mailbox:first@example.com");
    assert_eq!(
        request(
            &mut server,
            "POST",
            &format!("{CHANNELS}/agent/disable"),
            owner,
            Value::Null
        )
        .0,
        200
    );
    assert_eq!(
        exchange(&mut server, &secret, "mailbox:first@example.com").0,
        401
    );
    assert_eq!(
        request(
            &mut server,
            "POST",
            MCP_PATH,
            &[bearer(&active)],
            tools.clone()
        )
        .0,
        401
    );
    assert_eq!(
        request(
            &mut server,
            "DELETE",
            &format!("{CHANNELS}/agent"),
            owner,
            Value::Null
        )
        .0,
        200
    );
    let replacement = create(&mut server, &cookie, &TOOLS);
    assert_ne!(replacement, secret);
    assert_eq!(
        request(&mut server, "POST", MCP_PATH, &[bearer(&active)], tools).0,
        401
    );
}

#[test]
fn exchange_limits_each_normalized_subject_and_the_whole_channel() {
    let (mut server, cookie) = fixture();
    let secret = create(&mut server, &cookie, &TOOLS);
    issue(&mut server, &secret, "dialing:(01) 23");
    assert!((0..22).any(|n| {
        let subject = if n % 2 == 0 {
            "dialing:0123"
        } else {
            "dialing:+01-23"
        };
        exchange(&mut server, &secret, subject).0 == 429
    }));
    issue(&mut server, &secret, "dialing:4567");
    assert!((0..242).any(|n| exchange(&mut server, &secret, &format!("local:{n}@lid")).0 == 429));
}

#[test]
fn external_mcp_applies_subject_access_to_records_labels_related_totals_and_writes() {
    let (mut server, cookie) = fixture();
    let secret = create(&mut server, &cookie, &TOOLS);
    let token = issue(&mut server, &secret, "mailbox:first@example.com");
    let other = issue(&mut server, &secret, "mailbox:second@example.com");
    let desc = call(&mut server, &token, "describe_app", json!({})).unwrap();
    assert!(desc["entities"].get("Internal").is_none());
    assert!(desc["entities"]["Order"]["fields"]
        .get("private_note")
        .is_none());
    assert!(desc["entities"]["Account"]["fields"]
        .get("order_total")
        .is_none());
    assert!(desc["entities"]["Order"]["fields"].get("name").is_some());

    let orders = json!({"entity":"Order","labels":true});
    let list = call(&mut server, &token, "list_records", orders.clone()).unwrap();
    assert_eq!(ids(&list), ["o1"]);
    assert_eq!(list["total"], 1);
    assert_eq!(list["_labels"]["Order"], json!({"o1":"First order"}));
    assert!(list["items"][0].get("private_note").is_none());
    assert_eq!(
        ids(&call(&mut server, &other, "list_records", orders.clone()).unwrap()),
        ["o2"]
    );
    assert_eq!(
        call(
            &mut server,
            &token,
            "get_record",
            json!({"entity":"Order","id":"o2"})
        )
        .unwrap_err()["code"],
        "not_found"
    );
    let got = call(
        &mut server,
        &token,
        "get_record",
        json!({"entity":"Order","id":"o1","labels":true}),
    )
    .unwrap();
    assert!(got.get("private_note").is_none());
    assert_eq!(got["_labels"]["Order"], json!({"o1":"First order"}));
    for q in ["Second order", "Hidden detail"] {
        assert!(
            ids(&call(&mut server, &token, "search_records", json!({"q":q})).unwrap()).is_empty()
        );
    }
    assert_eq!(
        ids(&call(
            &mut server,
            &token,
            "search_records",
            json!({"q":"First order"})
        )
        .unwrap()),
        ["o1"]
    );
    let account = call(
        &mut server,
        &token,
        "get_record",
        json!({"entity":"Account","id":"a1","related":true}),
    )
    .unwrap();
    assert!(account.get("order_total").is_none());
    assert_eq!(account["_related"][0]["total"], 1);
    assert_eq!(ids(&account["_related"][0]), ["o1"]);

    let mut data = json!({"name":"New order","member":"m1","account":"a1","peer":"o2"});
    assert_eq!(
        call(
            &mut server,
            &token,
            "create_record",
            json!({"entity":"Order","data":data})
        )
        .unwrap_err()["code"],
        "not_found"
    );
    data["peer"] = json!("o1");
    let mut blocked = data.clone();
    blocked["private_note"] = json!("no");
    assert_eq!(
        call(
            &mut server,
            &token,
            "create_record",
            json!({"entity":"Order","data":blocked})
        )
        .unwrap_err()["code"],
        "field_not_allowed"
    );
    let created = call(
        &mut server,
        &token,
        "create_record",
        json!({"entity":"Order","data":data}),
    )
    .unwrap();
    let edited = call(
        &mut server,
        &token,
        "update_record",
        json!({"entity":"Order","id":created["id"],"data":{"name":"Revised"}}),
    )
    .unwrap();
    assert_eq!(edited["name"], "Revised");
    // Staff linked o1 to o2, which this person may not read: their other changes still save.
    // Setting such a link themselves is still refused.
    let mut change = |data: Value| call(&mut server, &token, "update_record", json!({"entity":"Order","id":"o1","data":data}));
    let edited = change(json!({"name":"First again"})).unwrap();
    assert_eq!(edited["name"], "First again");
    assert_eq!(change(json!({"peer":"o2"})).unwrap_err()["code"], "not_found");
    let (_, kept) = request(&mut server, "GET", "/api/v1/records/Order/o1", &[cookie.clone()], Value::Null);
    assert_eq!(kept["peer"], "o2");

    let (_, log) = request(&mut server, "GET", "/api/v1/audit", &[cookie], Value::Null);
    let items = log["items"].as_array().unwrap();
    for action in ["get", "list", "search", "related", "create", "update"] {
        assert!(
            items.iter().any(|row| row["action"] == action
                && row["channel"] == "agent"
                && row["subject"] == "mailbox:first@example.com"
                && row["surface"] == "mcp"),
            "{action}: {log}"
        );
    }
    let none = issue(&mut server, &secret, "mailbox:none@example.com");
    seed(
        &server,
        "Member",
        "duplicate",
        json!({"address":"FIRST@EXAMPLE.COM", "enabled":true}),
    );
    for unresolved in [&none, &token] {
        assert_eq!(
            call(&mut server, unresolved, "list_records", orders.clone()).unwrap()["total"],
            0
        );
        assert_eq!(
            ids(&call(
                &mut server,
                unresolved,
                "list_records",
                json!({"entity":"Notice"})
            )
            .unwrap()),
            ["pub"]
        );
    }
    let lid = issue(&mut server, &secret, "local:1020:700@lid");
    assert_eq!(
        call(
            &mut server,
            &lid,
            "get_record",
            json!({"entity":"Order","id":"o1"})
        )
        .unwrap()["id"],
        "o1"
    );
    server.app.db.execute(r#"UPDATE "Member" SET data = json_set(data, '$.enabled', json('false')) WHERE id = 'm1'"#, []).unwrap();
    assert_eq!(
        call(&mut server, &lid, "list_records", orders).unwrap()["total"],
        0
    );
}
