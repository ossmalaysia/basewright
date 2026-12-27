//! An empty app from the owner's start page to its first version: connect an assistant as a
//! browser does, let it read the guide and send a version over MCP, then approve it on the screen.
use basewright_core::auth::Scope;
use basewright_core::http::{Request, Response, Server};
use basewright_core::{changes, first_app, users, App};
use serde_json::{json, Value};

const HOST: &str = "app.example.com";
const BACK: &str = "https://claude.ai/api/mcp/auth_callback";

struct Host {
    server: Server,
    dir: std::path::PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A new server nobody has chosen anything on, with its owner.
fn empty_app(name: &str) -> Host {
    let dir = std::env::temp_dir().join(format!("basewright-first-app-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = crate::open_db(":memory:").unwrap();
    basewright_core::ensure_tables(&db, &Value::Null).unwrap();
    users::create_first_admin(&db, "aisha", "aisha long password").unwrap();
    // the folder is not there yet, as on a new computer
    let path = dir.join("new/contract.yaml").to_string_lossy().into_owned();
    let app = App { db, contract: Value::Null, contract_path: path, throttle: users::Throttle::default(), files: None };
    let mut server = Server::new(app, &format!("https://{HOST}"), false, false);
    server.app_title = first_app::host_title(Some(" Smile Dental\n"));
    Host { server, dir }
}

impl Host {
    fn send(&mut self, method: &str, path: &str, body: &str, headers: &[(&str, String)]) -> Response {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let mut h: Vec<(String, String)> = vec![("Host".into(), HOST.into())];
        h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.clone())));
        self.server.handle(&Request { method: method.into(), path: path.into(), query: query.into(), body: body.as_bytes().to_vec(), headers: h, peer_loopback: false, peer_ip: None })
    }

    /// `who`, signed in: aisha owns the app, bala may build, chen works with records.
    fn cookie(&self, who: &str) -> String {
        if !users::exists(&self.server.app.db, who) {
            let role = if who == "bala" { Scope::Build } else { Scope::Use };
            users::create(&self.server.app.db, who, "a long password", role).unwrap();
        }
        format!("{}={}", users::COOKIE, users::start_session(&self.server.app.db, who).unwrap())
    }

    /// What the signed-in person's screen asks for.
    fn screen(&mut self, who: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
        let cookie = self.cookie(who);
        let r = self.send(method, &format!("/api/v1{path}"), &if body.is_null() { String::new() } else { body.to_string() }, &[("Cookie", cookie)]);
        (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
    }

    fn state(&mut self) -> Value {
        let (status, state) = self.screen("aisha", "GET", "/first-app", Value::Null);
        assert_eq!(status, 200, "{state}");
        state
    }

    /// The consent page's query for a newly registered client.
    fn register(&mut self, client: &str) -> String {
        let r = self.send("POST", "/oauth/register", &json!({"client_name": client, "redirect_uris": [BACK]}).to_string(), &[]);
        let id = serde_json::from_slice::<Value>(&r.body).unwrap()["client_id"].as_str().unwrap().to_string();
        format!("response_type=code&client_id={id}&redirect_uri={}&state=s&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256", BACK.replace(':', "%3A").replace('/', "%2F"))
    }

    fn consent(&mut self, who: Option<&str>, query: &str) -> String {
        let headers: Vec<_> = who.map(|w| ("Cookie", self.cookie(w))).into_iter().collect();
        String::from_utf8(self.send("GET", &format!("/oauth/authorize?{query}"), "", &headers).body).unwrap()
    }

    /// Press Allow and let the client fetch its access. Returns the bearer token.
    fn connect(&mut self, who: &str, client: &str, scope: &str) -> String {
        let query = self.register(client);
        let cookie = self.cookie(who);
        let r = self.send("POST", "/oauth/authorize", &format!("{query}&grant_scope={scope}&action=allow"), &[("Cookie", cookie), ("Origin", format!("https://{HOST}"))]);
        let back = r.headers.iter().find(|(k, _)| k == "Location").unwrap_or_else(|| panic!("not allowed: {}", String::from_utf8_lossy(&r.body))).1.clone();
        let code = back.split("code=").nth(1).unwrap().split('&').next().unwrap();
        let id = query.split("client_id=").nth(1).unwrap().split('&').next().unwrap();
        let form = format!("grant_type=authorization_code&code={code}&client_id={id}&redirect_uri={}&code_verifier=dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", BACK.replace(':', "%3A").replace('/', "%2F"));
        let r = self.send("POST", "/oauth/token", &form, &[]);
        serde_json::from_slice::<Value>(&r.body).unwrap()["access_token"].as_str().unwrap().to_string()
    }

    fn mcp(&mut self, token: &str, method: &str, params: Value) -> Value {
        let r = self.send("POST", "/mcp", &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string(), &[("Authorization", format!("Bearer {token}"))]);
        serde_json::from_slice::<Value>(&r.body).unwrap()["result"].clone()
    }

    /// A tool's answer as text, and whether it was refused.
    fn tool(&mut self, token: &str, name: &str, args: Value) -> (String, bool) {
        let r = self.mcp(token, "tools/call", json!({"name": name, "arguments": args}));
        (r["content"][0]["text"].as_str().unwrap_or_default().to_string(), r["isError"] == true)
    }

    fn propose(&mut self, token: &str, contract: &str, summary: &str) -> Value {
        let (text, refused) = self.tool(token, "propose_change", json!({"contract": contract, "summary": summary}));
        assert!(!refused, "{text}");
        serde_json::from_str(&text).unwrap()
    }
}

/// The complete example inside the guide.
fn example(guide: &str) -> String {
    guide.split("```yaml\n").nth(1).unwrap().split("```").next().unwrap().to_string()
}

fn changed(yaml: &str, from: &str, to: &str) -> String {
    assert!(yaml.contains(from));
    yaml.replacen(from, to, 1)
}

#[test]
fn an_owner_goes_from_nothing_to_a_live_app() {
    let mut h = empty_app("whole");
    let s = h.state();
    assert_eq!((&s["empty"], &s["title"], &s["address"], &s["public"]), (&json!(true), &json!("Smile Dental"), &json!("https://app.example.com/mcp"), &json!(true)));
    assert_eq!((&s["connections"], &s["version"]), (&json!([]), &Value::Null));

    let token = h.connect("aisha", "Claude", "build");
    assert_eq!(h.state()["connections"], json!([{"name": "Claude", "can_build": true, "started": false}]));

    // the assistant is told what to do wherever it looks first
    let hello = h.mcp(&token, "initialize", json!({}));
    assert!(hello["instructions"].as_str().unwrap().starts_with("This app is empty: nothing is built yet. Call first_app_guide"));
    assert_eq!(hello["serverInfo"]["title"], "Basewright - Smile Dental");
    assert_eq!(h.mcp(&token, "tools/list", json!({}))["tools"][0]["name"], "first_app_guide");
    assert!(h.tool(&token, "describe_app", json!({})).0.contains("Call first_app_guide"));
    assert_eq!(h.state()["connections"][0]["started"], false, "looking around is not the start");

    let (guide, refused) = h.tool(&token, "first_app_guide", json!({}));
    assert!(!refused && guide.starts_with("# Build the first version of Smile Dental"));
    assert!(guide.contains("Give them the address: https://app.example.com") && !guide.contains("{app}") && !guide.contains("{where}"));
    h.tool(&token, "first_app_guide", json!({}));
    assert_eq!(h.state()["connections"][0]["started"], true);
    let rows: i64 = h.server.app.db.query_row("SELECT COUNT(*) FROM _audit WHERE entity = '_first_app'", basewright_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(rows, 1, "read twice, noted once");

    // the example in the guide is accepted as it is, and the person can read what is in it
    let first = h.propose(&token, &example(&guide), "Repair jobs, customers and payments");
    assert!(first["next"].as_str().unwrap().contains("open https://app.example.com to check it"));
    let better = changed(&example(&guide), "title: Bike repairs", "title: Bike workshop");
    let second = h.propose(&token, &better, "The name is Bike workshop");
    let version = h.state()["version"].clone();
    assert_eq!((&version["id"], &version["summary"]), (&second["id"], &json!("The name is Bike workshop")), "the newest one is shown");
    let c = &version["contents"];
    assert_eq!(c["title"], "Bike workshop");
    assert_eq!(c["records"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap()).collect::<Vec<_>>(), ["Repair job", "Customer", "Payment", "Closed day"]);
    assert_eq!(c["records"][0]["steps"], json!(["Booked", "In repair", "Ready", "Collected", "Cancelled"]));
    let fields = c["records"][0]["fields"].as_array().unwrap();
    assert!(fields.contains(&json!("Promised for")) && fields.contains(&json!("Still owed")) && !fields.contains(&json!("Status")), "{fields:?}");
    assert!(c["rules"].as_array().unwrap().contains(&json!({"record": "Repair job", "says": "A payment can't be more than what is owed"})));
    assert!(c["rules"].as_array().unwrap().contains(&json!({"record": "Customer", "once": ["Phone"]})));
    assert!(c["rules"].as_array().unwrap().contains(&json!({"record": "Closed day", "once": ["Date", "Name"]})));
    assert!(c["rules"].as_array().unwrap().contains(&json!({"record": "Repair job", "step": "Hand over", "only": ["Counter staff"]})));
    assert!(c["rules"].as_array().unwrap().contains(&json!({"record": "Repair job", "step": "Mark ready", "says": "Fill in the price first"})));
    let all = |names: &[&str]| json!(names.iter().map(|n| json!({"record": n, "some": false})).collect::<Vec<_>>());
    assert_eq!(c["people"], json!([
        {"title": "Mechanic", "sees": all(&["Repair job", "Customer", "Closed day"]), "adds": all(&["Repair job"]), "changes": all(&["Repair job"]), "deletes": [],
            "hidden": [{"record": "Repair job", "fields": ["Paid", "Still owed"]}, {"record": "Payment"}]},
        {"title": "Counter staff", "sees": all(&["Repair job", "Customer", "Payment", "Closed day"]), "adds": all(&["Repair job", "Customer", "Payment", "Closed day"]),
            "changes": all(&["Repair job", "Customer", "Closed day"]), "deletes": all(&["Closed day"]), "hidden": []},
    ]));
    assert_eq!((&c["open"], &c["public"], &c["other"], &version["removes"]), (&json!([]), &json!([]), &json!([]), &json!([])));
    assert_eq!((&version["created_by"], &version["mine"]), (&json!("aisha"), &json!(true)));

    // the assistant can't turn it on, a builder can't either, the owner can
    let id = second["id"].as_str().unwrap().to_string();
    let r = h.send("POST", &format!("/api/v1/changes/{id}/approve"), "", &[("Authorization", format!("Bearer {token}"))]);
    assert_eq!(r.status, 403);
    assert_eq!(h.screen("bala", "POST", &format!("/changes/{id}/approve"), Value::Null).0, 403);
    assert!(h.server.app.contract.is_null());
    let (status, done) = h.screen("aisha", "POST", &format!("/changes/{id}/approve"), Value::Null);
    assert_eq!((status, &done["status"]), (200, &json!("applied")), "{done}");
    assert_eq!(h.state(), json!({"empty": false}));
    assert_eq!(std::fs::read_to_string(&h.server.app.contract_path).unwrap(), better);
    let (_, meta) = h.screen("aisha", "GET", "/meta", Value::Null);
    assert_eq!((&meta["app"]["title"], &meta["contract_version"]), (&json!("Bike workshop"), &json!(1)));
    let (status, saved) = h.screen("aisha", "POST", "/records/Customer", json!({"name": "Mei", "phone": "+60123456789"}));
    assert_eq!(status, 201, "{saved}");
    // the example keeps the rules the page showed: no payment above what is owed
    let (_, job) = h.screen("aisha", "POST", "/records/Job", json!({"customer": saved["id"], "bike": "Red city bike", "due_on": "2027-01-05", "price": 100}));
    let mut pay = |amount: i64| h.screen("aisha", "POST", "/records/Payment", json!({"job": job["id"], "amount": amount}));
    let (status, answer) = pay(150);
    assert!(status == 422 && answer.to_string().contains("A payment can't be more than what is owed"), "{answer}");
    assert_eq!(pay(100).0, 201);

    // the version it replaced is closed, not left to be asked about; nothing is deleted
    let (_, old) = h.screen("aisha", "GET", &format!("/changes/{}", first["id"].as_str().unwrap()), Value::Null);
    assert_eq!((&old["status"], &old["note"]), (&json!("rejected"), &json!("The app was started from another first version.")));
    assert!(old["contract"].as_str().unwrap().contains("Bike repairs"));

    // from here on the assistant changes the live app
    assert!(!h.mcp(&token, "tools/list", json!({})).to_string().contains("first_app_guide"));
    let (text, refused) = h.tool(&token, "first_app_guide", json!({}));
    assert!(!refused && text.starts_with("This app is live already."), "a client that kept the old list is told so: {text}");
    assert!(!h.tool(&token, "describe_app", json!({})).0.contains("\"next\""));
    assert!(h.mcp(&token, "initialize", json!({}))["instructions"].as_str().unwrap().starts_with("Basewright is"));
}

#[test]
fn a_ready_made_app_closes_the_versions_that_waited() {
    let mut h = empty_app("template");
    let token = h.connect("aisha", "Claude", "build");
    let (guide, _) = h.tool(&token, "first_app_guide", json!({}));
    let sent = h.propose(&token, &example(&guide), "Repairs");
    assert_eq!(h.screen("aisha", "POST", "/workspace", json!({"template": "crm"})).0, 201);
    let (_, old) = h.screen("aisha", "GET", &format!("/changes/{}", sent["id"].as_str().unwrap()), Value::Null);
    assert_eq!(old["status"], "rejected");
    assert_eq!(h.state(), json!({"empty": false}));
}

#[test]
fn an_app_started_empty_gets_its_first_version_the_same_way() {
    let mut h = empty_app("started");
    assert_eq!(h.screen("aisha", "POST", "/workspace", json!({"template": "empty"})).0, 201);
    let s = h.state();
    assert_eq!((&s["empty"], &s["title"]), (&json!(true), &json!("Smile Dental")), "the template's own title says nothing");
    let token = h.connect("aisha", "ChatGPT", "build");
    let (guide, _) = h.tool(&token, "first_app_guide", json!({}));
    let one = h.propose(&token, &example(&guide), "One");
    let two = h.propose(&token, &changed(&example(&guide), "Bike repairs", "Bikes"), "Two");
    assert_eq!(h.state()["version"]["id"], two["id"]);
    let (status, done) = h.screen("aisha", "POST", &format!("/changes/{}/approve", two["id"].as_str().unwrap()), Value::Null);
    assert_eq!(status, 200, "{done}");
    assert_eq!(h.screen("aisha", "GET", &format!("/changes/{}", one["id"].as_str().unwrap()), Value::Null).1["status"], "rejected");
    assert_eq!(h.screen("aisha", "GET", "/meta", Value::Null).1["app"]["title"], "Bikes");
}

#[test]
fn settings_an_empty_app_already_has_are_not_lost_unseen() {
    let mut h = empty_app("settings");
    assert_eq!(h.screen("aisha", "POST", "/workspace", json!({"template": "empty"})).0, 201);
    let settings = "basewright: 1\napp: { name: workspace, title: New workspace, theme_color: \"#0f766e\" }\nroles:\n  partner: { title: Partner }\nentities: {}\n";
    let (status, sent) = h.screen("aisha", "POST", "/changes", json!({"contract": settings, "summary": "A role and a colour"}));
    assert_eq!(status, 201, "{sent}");
    assert_eq!(h.state()["version"], Value::Null, "a change to the settings is not a first version");
    assert_eq!(h.screen("aisha", "POST", &format!("/changes/{}/approve", sent["id"].as_str().unwrap()), Value::Null).0, 200);

    let token = h.connect("aisha", "Claude", "build");
    let (guide, _) = h.tool(&token, "first_app_guide", json!({}));
    let has = guide.split("## What the app already has").nth(1).expect("the guide says what is there");
    assert!(has.contains("call it Smile Dental") && has.contains("theme_color: \"#0f766e\"") && has.contains("partner: { title: Partner }"), "{has}");
    h.propose(&token, &example(&guide), "Without them");
    assert_eq!(h.state()["version"]["removes"], json!(["Remove role partner"]));
}

#[test]
fn a_version_somebody_else_sent_says_who() {
    let mut h = empty_app("sender");
    let token = h.connect("bala", "Claude", "build");
    let (guide, _) = h.tool(&token, "first_app_guide", json!({}));
    h.propose(&token, &example(&guide), "From Bala");
    let version = h.state()["version"].clone();
    assert_eq!((&version["created_by"], &version["mine"]), (&json!("bala"), &json!(false)));
}

/// The owner decides on this summary, so it says exactly what each kind of person may do.
#[test]
fn the_summary_tells_every_limit_or_names_what_it_cannot_tell() {
    let mut h = empty_app("summary");
    let contract = r#"
basewright: 1
app: { name: rooms, title: Rooms }
roles:
  desk: { title: Front desk }
  cleaner: {}
entities:
  Booking:
    label: guest
    fields:
      guest: { type: text, required: true }
      room: { type: text, required: true }
      begins: { type: datetime, required: true }
      ends: { type: datetime, required: true }
      price: { type: money, write: [desk] }
      photo: { type: file, accept: [image/png], public: true }
      status: { type: enum, values: [Held, Booked], default: Held }
    invariants:
      - { id: priced, expr: "price == null || price >= 0" }
    no_overlap:
      - { group_by: [room], start: begins, end: ends }
    lifecycle:
      field: status
      initial: Held
      states: [Held, Booked]
      transitions:
        - { name: confirm_stay, from: [Held], to: Booked, roles: [desk], guard: "price != null" }
    access:
      - { roles: [desk], allow: [read, create, delete] }
      - { roles: [cleaner], allow: [read] }
      - { roles: [cleaner], allow: [update], where: "guest == user.name" }
  Note:
    label: text
    fields:
      text: { type: text, required: true }
views:
  bookings: { on: Booking, group_by: [room], measures: { stays: count() } }
"#;
    let (status, sent) = h.screen("aisha", "POST", "/changes", json!({"contract": contract, "summary": "Rooms"}));
    assert_eq!(status, 201, "{sent}");
    let c = h.state()["version"]["contents"].clone();
    assert_eq!(c["people"], json!([
        {"title": "Front desk", "sees": [{"record": "Booking", "some": false}], "adds": [{"record": "Booking", "some": false}], "changes": [], "deletes": [{"record": "Booking", "some": false}], "hidden": []},
        {"title": "Cleaner", "sees": [{"record": "Booking", "some": false}], "adds": [], "changes": [{"record": "Booking", "some": true, "except": ["Price"]}], "deletes": [], "hidden": []},
    ]), "{c}");
    assert_eq!((&c["open"], &c["public"]), (&json!(["Note"]), &json!([{"record": "Booking", "field": "Photo"}])));
    assert_eq!(c["rules"], json!([
        {"record": "Booking", "says": "price == null || price >= 0"},
        {"record": "Booking", "apart": ["Room"]},
        {"record": "Booking", "step": "Confirm stay", "only": ["Front desk"]},
        {"record": "Booking", "step": "Confirm stay", "says": "price != null"},
    ]));
    assert_eq!(c["other"], json!([{"part": "views"}]));
}

#[test]
fn a_connection_for_records_only_is_told_to_connect_again() {
    let mut h = empty_app("records");
    let token = h.connect("aisha", "Claude", "use");
    assert_eq!(h.state()["connections"], json!([{"name": "Claude", "can_build": false, "started": false}]));
    assert!(!h.mcp(&token, "tools/list", json!({})).to_string().contains("first_app_guide"));
    let (text, _) = h.tool(&token, "first_app_guide", json!({}));
    assert!(text.contains("choose \"Build the app with me\""), "{text}");
    assert_eq!(h.state()["connections"][0]["started"], false);
    // connected again the right way, the newest connection of that name counts
    h.connect("aisha", "Claude", "build");
    // expiry has whole seconds, so put the first one a little behind
    h.server.app.db.execute("UPDATE _oauth_tokens SET expires = expires - 5 WHERE scope = 'use'", basewright_core::params![]).unwrap();
    assert_eq!(h.state()["connections"], json!([{"name": "Claude", "can_build": true, "started": false}]));
}

#[test]
fn only_the_owner_sees_the_start_page_and_only_their_own_connections() {
    let mut h = empty_app("owner");
    h.connect("bala", "Claude", "build");
    assert_eq!(h.state()["connections"], json!([]));
    for who in ["bala", "chen"] {
        assert_eq!(h.screen(who, "GET", "/first-app", Value::Null).0, 403, "{who}");
    }
    assert_eq!(h.send("GET", "/api/v1/first-app", "", &[]).status, 401);
    // a person who may only work with records can't send a first version
    let sent = h.screen("chen", "POST", "/changes", json!({"contract": "basewright: 1", "summary": "x"}));
    assert_eq!(sent.0, 403);
}

#[test]
fn a_first_version_with_a_mistake_is_refused_with_the_reason() {
    let mut h = empty_app("mistake");
    let token = h.connect("aisha", "Claude", "build");
    let (guide, _) = h.tool(&token, "first_app_guide", json!({}));
    let (text, refused) = h.tool(&token, "propose_change", json!({"contract": changed(&example(&guide), "type: phone", "type: telephone"), "summary": "x"}));
    assert!(refused && text.contains("telephone"), "{text}");
    let (text, refused) = h.tool(&token, "propose_change", json!({"edits": [{"old": "a", "new": "b"}], "base_version": 0, "summary": "x"}));
    assert!(refused && text.contains("no_contract"), "{text}");
    assert_eq!(h.state()["version"], Value::Null);
}

#[test]
fn the_permission_page_offers_building_first_on_an_empty_app() {
    let mut h = empty_app("consent");
    let query = h.register("Claude");
    let page = h.consent(Some("aisha"), &query);
    assert!(page.contains("<h1>Allow Claude to use Smile Dental?</h1>") && page.contains("you go back to <code>claude.ai</code>"), "{page}");
    assert!(page.contains("value=\"build\" checked") && page.find("Build the app with me") < page.find("Only work with records"));
    assert!(h.consent(None, &query).contains("value=\"build\" checked"), "not signed in yet");
    assert!(h.consent(Some("chen"), &query).contains("value=\"use\" checked"), "their account can't build");
    assert!(h.consent(Some("aisha"), &format!("{query}&grant_scope=use")).contains("value=\"use\" checked"), "their choice is kept");

    assert_eq!(h.screen("aisha", "POST", "/workspace", json!({"template": "crm"})).0, 201);
    let page = h.consent(Some("aisha"), &query);
    assert!(page.contains("value=\"use\" checked") && page.find("Only work with records") < page.find("Build the app with me"));
}

#[test]
fn approving_a_first_version_never_overwrites_a_contract_file() {
    let mut h = empty_app("file");
    let token = h.connect("aisha", "Claude", "build");
    let (guide, _) = h.tool(&token, "first_app_guide", json!({}));
    let sent = h.propose(&token, &example(&guide), "Repairs");
    let path = std::path::PathBuf::from(&h.server.app.contract_path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "someone else's").unwrap();
    let (status, answer) = h.screen("aisha", "POST", &format!("/changes/{}/approve", sent["id"].as_str().unwrap()), Value::Null);
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("workspace_exists")));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "someone else's");
    assert!(h.server.app.contract.is_null());
}

#[test]
fn an_address_the_internet_cannot_reach_is_marked() {
    let mut h = empty_app("address");
    for (address, public) in [("https://shop.example.com", true), ("https://203.0.113.9:8443", true), ("http://shop.example.com", false), ("http://localhost:8080", false),
        ("https://localhost", false), ("https://192.168.1.4", false), ("https://10.0.0.4", false), ("https://nas.local", false), ("https://server", false)] {
        h.server.public_url = address.into();
        assert_eq!(h.state()["public"], public, "{address}");
    }
}

#[test]
fn an_empty_app_shows_the_name_its_host_gave_it() {
    let mut h = empty_app("name");
    assert_eq!(h.screen("aisha", "GET", "/meta", Value::Null).1["app"], json!({"title": "Smile Dental"}));
    // the same after "Start with an empty app", until the first version brings a name
    assert_eq!(h.screen("aisha", "POST", "/workspace", json!({"template": "empty"})).0, 201);
    assert_eq!(h.screen("aisha", "GET", "/meta", Value::Null).1["app"]["title"], "Smile Dental");

    let mut h = empty_app("no-name");
    h.server.app_title = None;
    assert_eq!(h.screen("aisha", "GET", "/meta", Value::Null).1.get("app"), None);
}

#[test]
fn the_hosts_name_is_one_short_line_and_gives_way_to_the_apps_own() {
    assert_eq!(first_app::host_title(Some("  Ali\r\nTrading ")).as_deref(), Some("Ali  Trading"));
    assert_eq!(first_app::host_title(Some(" \n ")), None);
    assert_eq!(first_app::host_title(None), None);
    assert_eq!(first_app::host_title(Some(&"x".repeat(200))).unwrap().len(), 80);
    first_app::set_host_title(Some("Host"));
    let app = |yaml: &str| changes::parse_and_check(yaml).unwrap();
    assert_eq!(first_app::title(&Value::Null).as_deref(), Some("Host"));
    assert_eq!(first_app::title(&app("app: { name: a, title: Mine }\nentities: {}\n")).as_deref(), Some("Mine"));
    assert_eq!(first_app::title(&app("app: { name: a, title: New workspace }\nentities:\n  A:\n    fields:\n      x: { type: text }\n")).as_deref(), Some("New workspace"));
    first_app::set_host_title(None);
    assert_eq!(first_app::title(&Value::Null), None);
}
