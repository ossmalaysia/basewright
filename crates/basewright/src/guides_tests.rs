//! The guides over MCP: resources, prompts and instructions per scope, and the
//! guide to one app showing only what the caller may know.
use crate::test_support::{open, root, who};
use basewright_core::auth::{Actor, Scope};
use basewright_core::{guides, mcp, App};
use serde_json::{json, Value};

const CONTRACT: &str = r#"
basewright: 1
app: { name: buying, title: Purchasing }
roles:
  staff:   { title: Staff }
  manager: { title: Sales manager, inherits: [staff] }
entities:
  PurchaseRequest:
    fields:
      title: { type: text, required: true }
      amount: { type: money, required: true }
      supplier_cost: { type: money, read: [manager], write: [manager] }
      status: { type: enum, values: [Draft, Submitted, Approved], default: Draft }
    invariants:
      - { id: positive, expr: "amount > 0", message: "Amount must be more than zero" }
    access:
      - { roles: [staff], allow: [read, create, update] }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Submitted, Approved]
      terminal: [Approved]
      transitions:
        - { name: submit, from: [Draft], to: Submitted }
        - { name: approve, from: [Submitted], to: Approved, roles: [manager] }
  Budget:
    fields:
      year: { type: number, required: true }
    access:
      - { roles: [manager], allow: [all] }
"#;

fn app() -> App {
    let (db, contract) = open(CONTRACT);
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn builder(roles: &[&str]) -> Actor {
    Actor { scope: Scope::Build, ..who("bea", roles) }
}

fn rpc(app: &mut App, actor: &Actor, method: &str, params: Value) -> Value {
    mcp::handle(app, actor, &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).unwrap()
}

fn uris(v: &Value, key: &str, field: &str) -> Vec<String> {
    v["result"][key].as_array().unwrap().iter().map(|r| r[field].as_str().unwrap().to_string()).collect()
}

#[test]
fn initialize_advertises_resources_and_prompts_and_names_only_what_the_caller_may_read() {
    let field_guidance = "For a new field choose the type and rules from what the value is (enum, ref, money, number, date, email, phone, url, bool, computed; required, unique, read/write roles) and keep text for free words; see the build guide.";
    let mut a = app();
    let r = rpc(&mut a, &builder(&[]), "initialize", json!({"protocolVersion": "2025-06-18"}));
    assert!(r["result"]["capabilities"]["resources"].is_object() && r["result"]["capabilities"]["prompts"].is_object(), "{}", r);
    let text = r["result"]["instructions"].as_str().unwrap();
    assert!(text.contains(guides::BUILD_URI) && text.contains(guides::PORT_URI) && text.contains("propose_change"), "{}", text);
    assert!(text.contains(field_guidance), "{text}");
    let r = rpc(&mut a, &who("sam", &["staff"]), "initialize", json!({}));
    let text = r["result"]["instructions"].as_str().unwrap();
    assert!(text.contains(guides::APP_URI) && text.contains("describe_app"));
    assert!(!text.contains(guides::BUILD_URI) && !text.contains("propose_change") && !text.contains("port-an-app"), "{}", text);
    assert!(!text.contains(field_guidance), "{text}");
}

#[test]
fn change_tools_advertise_field_type_warnings() {
    let mut a = app();
    let list = rpc(&mut a, &builder(&[]), "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    for name in ["validate_change", "propose_change"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains("Give new fields a proper type and rules, not text by default; a new text field whose name suggests another type is flagged in `impact`."), "{description}");
        assert!(description.contains("tests-only") && description.contains("approval on screen"), "{description}");
        let props = &tool["inputSchema"]["properties"];
        assert!(props.get("cases").is_some());
        assert_eq!(props["case_edits"]["properties"]["upsert"]["type"], "array");
        assert_eq!(props["case_edits"]["properties"]["remove"]["items"]["type"], "string");
    }
}

#[test]
fn resources_per_scope() {
    let mut a = app();
    let sam = who("sam", &["staff"]);
    let list = rpc(&mut a, &sam, "resources/list", json!({}));
    let ui = concat!("ui://basewright/workspace-", env!("CARGO_PKG_VERSION"), ".html");
    assert_eq!(uris(&list, "resources", "uri"), [guides::APP_URI, ui]);
    let list = rpc(&mut a, &builder(&[]), "resources/list", json!({}));
    assert_eq!(uris(&list, "resources", "uri"), [guides::APP_URI, guides::BUILD_URI, guides::PORT_URI, ui]);
    assert_eq!(list["result"]["resources"][1]["mimeType"], "text/markdown");
    assert!(list["result"]["resources"][2]["description"].as_str().unwrap().contains("Port an existing app"));

    // a build guide is not there for a use-scope client, even by its address
    let r = rpc(&mut a, &sam, "resources/read", json!({"uri": guides::PORT_URI}));
    assert_eq!(r["error"]["code"], -32002, "{}", r);
    let r = rpc(&mut a, &sam, "resources/read", json!({"uri": "basewright://nope"}));
    assert_eq!(r["error"]["code"], -32002);
    let r = rpc(&mut a, &builder(&[]), "resources/read", json!({"uri": guides::BUILD_URI}));
    let text = r["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("# Building with Basewright") && text.contains("basewright propose"), "the guide without its front matter");
    assert!(text.contains("### Choosing a new field's type and rules"));
    let r = rpc(&mut a, &builder(&[]), "resources/read", json!({"uri": guides::PORT_URI}));
    assert!(r["result"]["contents"][0]["text"].as_str().unwrap().starts_with("# Port an existing app onto Basewright"));
    let r = rpc(&mut a, &sam, "resources/templates/list", json!({}));
    assert_eq!(r["result"]["resourceTemplates"], json!([]));
}

#[test]
fn the_app_guide_shows_only_what_the_caller_may_know() {
    let mut a = app();
    let read = |a: &mut App, actor: &Actor| {
        let r = rpc(a, actor, "resources/read", json!({"uri": guides::APP_URI}));
        r["result"]["contents"][0]["text"].as_str().unwrap_or_else(|| panic!("{}", r)).to_string()
    };
    let staff = read(&mut a, &who("sam", &["staff"]));
    assert!(staff.starts_with("# Working with Purchasing"), "{}", staff);
    assert!(staff.contains("### Purchase request (`PurchaseRequest`)") && staff.contains("You can: read, create, update."), "{}", staff);
    assert!(staff.contains("`amount` (money, required)") && staff.contains("`status` (one of Draft, Submitted, Approved)"), "{}", staff);
    assert!(staff.contains("Amount must be more than zero"));
    assert!(staff.contains("- submit: Draft -> Submitted\n"), "{}", staff);
    assert!(staff.contains("- approve: Submitted -> Approved - needs Sales manager; you may not: ask someone who may"), "{}", staff);
    assert!(!staff.contains("supplier_cost"), "a field the caller cannot read is not named");
    assert!(!staff.contains("Budget"), "nor an entity");
    assert!(!staff.contains("propose_change") && staff.contains("not open to your account"));
    assert!(staff.contains("transition_not_allowed") && staff.contains("confirm=true"));

    let manager = read(&mut a, &who("mei", &["manager"]));
    assert!(manager.contains("`supplier_cost` (money)") && manager.contains("### Budget (`Budget`)"), "{}", manager);
    assert!(manager.contains("- approve: Submitted -> Approved - needs Sales manager; you may make it"), "{}", manager);

    let b = read(&mut a, &builder(&["staff"]));
    assert!(b.contains("propose_change") && b.contains("human admin approves"), "{}", b);
    assert!(read(&mut a, &root()).contains("You can: read, create, update, delete."));

    // a workspace not set up yet says so
    let mut empty = App { contract: Value::Null, ..app() };
    assert!(read(&mut empty, &root()).contains("not set up yet"));
}

#[test]
fn prompts_per_scope_carry_their_guide() {
    let mut a = app();
    let sam = who("sam", &["staff"]);
    assert_eq!(uris(&rpc(&mut a, &sam, "prompts/list", json!({})), "prompts", "name"), ["work-with-this-app"]);
    let all = rpc(&mut a, &builder(&[]), "prompts/list", json!({}));
    assert_eq!(uris(&all, "prompts", "name"), ["work-with-this-app", "build-an-app", "port-an-app"]);
    assert_eq!(all["result"]["prompts"][1]["arguments"][0]["name"], "description");
    assert_eq!(all["result"]["prompts"][2]["arguments"][0]["required"], true);

    let r = rpc(&mut a, &sam, "prompts/get", json!({"name": "work-with-this-app", "arguments": {"task": "submit my request"}}));
    let msgs = r["result"]["messages"].as_array().unwrap_or_else(|| panic!("{}", r));
    assert!(msgs[0]["content"]["text"].as_str().unwrap().contains("In this app: submit my request"));
    assert_eq!(msgs[1]["content"]["resource"]["uri"], guides::APP_URI);
    assert!(!msgs[1]["content"]["resource"]["text"].as_str().unwrap().contains("supplier_cost"));

    // build prompts: not for a use-scope client, and their argument is needed
    assert_eq!(rpc(&mut a, &sam, "prompts/get", json!({"name": "port-an-app", "arguments": {"source": "x"}}))["error"]["code"], -32602);
    let r = rpc(&mut a, &builder(&[]), "prompts/get", json!({"name": "build-an-app", "arguments": {}}));
    assert!(r["error"]["message"].as_str().unwrap().contains("`description`"), "{}", r);
    let r = rpc(&mut a, &builder(&[]), "prompts/get", json!({"name": "port-an-app", "arguments": {"source": "our ticket desk on PostgreSQL"}}));
    let msgs = r["result"]["messages"].as_array().unwrap();
    let ask = msgs[0]["content"]["text"].as_str().unwrap();
    assert!(ask.contains("our ticket desk on PostgreSQL") && ask.contains(guides::PORT_URI) && ask.contains(guides::BUILD_URI), "{}", ask);
    assert_eq!(msgs[1]["content"]["resource"]["uri"], guides::PORT_URI);
    let r = rpc(&mut a, &builder(&[]), "prompts/get", json!({"name": "build-an-app", "arguments": {"description": "a leave tracker"}}));
    assert!(r["result"]["messages"][1]["content"]["resource"]["text"].as_str().unwrap().starts_with("# Building with Basewright"));
}

#[test]
fn mcp_app_links_one_static_resource_and_only_describes_returned_fields() {
    let mut a = app();
    let sam = who("sam", &["staff"]);
    let list = rpc(&mut a, &sam, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let uri = |name: &str| &tools.iter().find(|t| t["name"] == name).unwrap()["_meta"]["ui"]["resourceUri"];
    let resource = uri("show_card");
    assert!(resource.as_str().unwrap().starts_with("ui://basewright/"));
    for name in ["get_record", "search_records", "summarize", "run_view", "my_pending_approvals", "list_records", "update_record"] {
        assert!(uri(name).is_null(), "{name} must not open a card by itself");
    }
    let read = rpc(&mut a, &sam, "resources/read", json!({"uri":resource}));
    let content = &read["result"]["contents"][0];
    assert_eq!(content["mimeType"], "text/html;profile=mcp-app");
    assert_eq!(content["_meta"]["ui"]["csp"]["connectDomains"], json!([]));
    assert!(!content["text"].as_str().unwrap().contains("Purchasing"));

    let made = rpc(&mut a, &root(), "tools/call", json!({"name":"create_record","arguments":{
        "entity":"PurchaseRequest","data":{"title":"New chairs","amount":99,"supplier_cost":50}
    }}));
    let record: Value = serde_json::from_str(made["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let mut args = json!({"entity":"PurchaseRequest","id":record["id"]});
    let get = |a: &mut App, who: &Actor, args: &Value| rpc(a, who, "tools/call", json!({"name":"get_record","arguments":args}))["result"].clone();
    let r = get(&mut a, &sam, &args);
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"], serde_json::from_str::<Value>(r["content"][0]["text"].as_str().unwrap()).unwrap());
    assert!(!r.to_string().contains("supplier_cost"));
    let card = |a: &mut App, actor: &Actor, args: &Value| rpc(a, actor, "tools/call", json!({
        "name":"show_card","arguments":{"tool":"get_record","arguments":args}
    }))["result"].clone();
    let shown = card(&mut a, &sam, &args);
    assert_eq!(shown, r);
    assert!(!shown.to_string().contains("supplier_cost"));
    let fields = &r["_meta"]["basewright"]["display"]["fields"];
    assert_eq!(fields["title"]["editable"], true);
    assert!(fields["status"].get("editable").is_none());
    assert_eq!(get(&mut a, &root(), &args)["structuredContent"]["supplier_cost"].as_f64(), Some(50.0));
    args["fields"] = json!(["title"]);
    let partial = get(&mut a, &sam, &args);
    assert!(!partial.to_string().contains("amount"));
    assert!(!partial.to_string().contains("editable"));
    let guest = who("guest", &[]);
    let denied = get(&mut a, &guest, &args);
    assert_eq!(card(&mut a, &guest, &args), denied);
    assert_eq!(denied["isError"], true);
    assert!(denied.get("_meta").is_none() && denied.get("structuredContent").is_none());
}

#[test]
fn show_card_returns_what_the_read_tool_returns_and_runs_nothing_else() {
    let mut a = app();
    let sam = who("sam", &["staff"]);
    let mut call = |name: &str, args: Value| rpc(&mut a, &sam, "tools/call", json!({"name":name,"arguments":args}))["result"].clone();
    let args = json!({"entity":"PurchaseRequest","labels":true});
    let card = call("show_card", json!({"tool":"list_records","arguments":args}));
    assert_eq!(card["isError"], false, "{card}");
    assert_eq!(card, call("list_records", args));
    assert_eq!(card["_meta"]["basewright"]["tool"], "list_records");
    assert_eq!(call("show_card", json!({"tool":"my_pending_approvals"}))["isError"], false);
    for bad in [
        json!({}),
        json!({"tool":"create_record","arguments":{"entity":"PurchaseRequest","data":{"title":"x"}}}),
        json!({"tool":"show_card","arguments":{"tool":"list_records"}}),
        json!({"tool":"list_records","entity":"PurchaseRequest"}),
        json!({"tool":"list_records","arguments":"PurchaseRequest"}),
        json!({"tool":"list_records","arguments":{"entity":"Missing"}}),
    ] {
        let r = call("show_card", bad.clone());
        assert!(r["isError"] == true && r.get("structuredContent").is_none(), "{bad}: {r}");
    }
}

#[test]
fn same_mcp_app_serves_every_bundled_contract() {
    let mut html = None;
    for template in basewright_core::template_ids() {
        let (db, contract) = open(&basewright_core::template_text(&template).unwrap());
        let entities: Vec<_> = contract["entities"].as_object().unwrap().keys().cloned().collect();
        let mut app = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
        let tools = rpc(&mut app, &root(), "tools/list", json!({}));
        let list = tools["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "show_card").unwrap();
        let uri = &list["_meta"]["ui"]["resourceUri"];
        let r = rpc(&mut app, &root(), "resources/read", json!({"uri":uri}));
        let text = r["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(html.get_or_insert_with(|| text.to_string()), text);
        for name in entities {
            let list = rpc(&mut app, &root(), "tools/call", json!({"name":"list_records","arguments":{"entity":name,"labels":true}}));
            assert_eq!(list["result"]["structuredContent"]["items"], json!([]), "{template} {name}: {list}");
            assert_eq!(list["result"]["_meta"]["basewright"]["entity"], name);
        }
    }
}

#[test]
fn workspace_tools_are_scoped_and_have_no_admin_or_record_write_shortcut() {
    let mut a = app();
    let sam = who("sam", &["staff"]);
    let tools = rpc(&mut a, &sam, "tools/list", json!({}));
    let listed = tools["result"]["tools"].as_array().unwrap();
    let tool = |name: &str| listed.iter().find(|t| t["name"] == name).unwrap();
    let uri = &tool("open_workspace")["_meta"]["ui"]["resourceUri"];
    assert_eq!(*uri, tool("show_card")["_meta"]["ui"]["resourceUri"]);
    for t in listed {
        let meta = &t["_meta"];
        assert_eq!(meta["ui"]["resourceUri"], meta["ui/resourceUri"], "{}", t["name"]);
        if t["name"] != "open_workspace" && t["name"] != "show_card" {
            assert!(meta["ui"]["resourceUri"].is_null(), "{}", t["name"]);
        }
        if t["name"] == "open_workspace" {
            assert_eq!(meta["openai/ui"]["entrypoints"], json!([{"type":"global"}]));
        } else {
            assert!(meta.get("openai/ui").is_none());
        }
    }
    for args in [json!({}), json!({"page":"overview"})] {
        let open = rpc(&mut a, &sam, "tools/call", json!({"name":"open_workspace","arguments":args}));
        let result = &open["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"]["workspace"], true);
        assert_eq!(result["_meta"]["basewright"]["tool"], "open_workspace");
    }
    for name in ["workspace_read", "workspace_theme", "workspace_action", "workspace_pdf_module", "workspace_html_document"] {
        assert_eq!(tool(name)["_meta"]["ui"]["visibility"], json!(["app"]));
    }
    let call = |a: &mut App, actor: &Actor, name: &str, args: Value| {
        rpc(a, actor, "tools/call", json!({"name":name,"arguments":args}))["result"].clone()
    };
    for path in ["/users", "/keys", "/auth/state", "/contract", "/changes", "//meta", "/records/../x/merge", "/records/a/b/%65mail/x", "/workspace"] {
        assert_eq!(call(&mut a, &root(), "workspace_read", json!({"path":path}))["isError"], true, "{path}");
    }
    for path in ["/records/PurchaseRequest", "/batch", "/keys", "/users", "/changes/1/approve", "/exports/x/other"] {
        assert_eq!(call(&mut a, &root(), "workspace_action", json!({"path":path}))["isError"], true, "{path}");
    }
    let made = call(&mut a, &root(), "create_record", json!({"entity":"PurchaseRequest","data":{"title":"Tables","amount":25,"supplier_cost":12}}));
    let row: Value = serde_json::from_str(made["content"][0]["text"].as_str().unwrap()).unwrap();
    for path in ["/meta".into(), "/records/PurchaseRequest?labels=1".into(), format!("/records/PurchaseRequest/{}", row["id"].as_str().unwrap())] {
        let r = call(&mut a, &sam, "workspace_read", json!({"path":path}));
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(r["content"], json!([]));
        assert!(r["_meta"]["basewrightData"].is_object());
        assert!(!r.to_string().contains("supplier_cost"), "{path}");
    }
    let mut args = json!({"entity":"PurchaseRequest","id":row["id"],"version":row["version"],"confirm":true});
    assert_eq!(call(&mut a, &sam, "delete_record", args.clone())["isError"], true);
    let edit = call(&mut a, &root(), "update_record", json!({"entity":"PurchaseRequest","id":row["id"],"data":{"amount":33}}));
    assert_eq!(edit["isError"], false);
    let stale = call(&mut a, &root(), "delete_record", args.clone());
    assert_eq!(stale["isError"], true);
    assert!(stale.to_string().contains("conflict"));
    args["version"] = json!(row["version"].as_i64().unwrap()+1);
    assert_eq!(call(&mut a, &root(), "delete_record", args)["isError"], false);
}

#[test]
fn workspace_downloads_do_not_inherit_a_more_privileged_account() {
    let mut a = app();
    basewright_core::users::ensure(&a.db).unwrap();
    basewright_core::users::create(&a.db, "root", "a strong test password", Scope::Owner).unwrap();
    let read = |a: &mut App, actor: &Actor, path: &str| {
        rpc(a, actor, "tools/call", json!({"name":"workspace_read","arguments":{"path":path}}))["result"].clone()
    };
    assert_eq!(read(&mut a, &root(), "/meta")["_meta"]["basewrightData"]["background_exports"], true);
    assert_eq!(read(&mut a, &root(), "/downloads")["isError"], false);
    for actor in [
        Actor { scope: Scope::Build, ..root() },
        Actor { roles: vec!["staff".into()], ..root() },
        Actor { all_data: false, ..root() },
        Actor { key: true, ..root() },
        Actor { owner: None, ..root() },
    ] {
        assert_eq!(read(&mut a, &actor, "/meta")["_meta"]["basewrightData"]["background_exports"], false);
        assert_eq!(read(&mut a, &actor, "/downloads")["isError"], true);
    }
}

#[test]
fn mcp_theme_is_private_to_the_signed_in_account_and_can_follow_the_host_again() {
    use basewright_core::users;
    let mut a = app();
    users::ensure(&a.db).unwrap();
    users::ensure(&a.db).unwrap();
    for name in ["alex", "bea"] {
        users::create(&a.db, name, "a strong test password", Scope::Use).unwrap();
    }
    let alex = users::actor_for(&a.db, "alex").unwrap();
    let bea = users::actor_for(&a.db, "bea").unwrap();
    let call = |a: &mut App, actor: &Actor, name: &str, args: Value| {
        rpc(a, actor, "tools/call", json!({"name":name,"arguments":args}))["result"].clone()
    };
    let get = |a: &mut App, actor: &Actor| {
        call(a, actor, "open_workspace", json!({}))["_meta"]["basewright"]["theme"].clone()
    };
    assert_eq!(get(&mut a, &alex), "host");
    assert_eq!(call(&mut a, &alex, "workspace_theme", json!({"theme":"dark"}))["isError"], false);
    let key = Actor { key:true, ..alex.clone() };
    assert!(get(&mut a, &key).is_null());
    for (actor, args) in [(&key, json!({"theme":"light"})), (&bea, json!({"theme":"light","name":"alex"})), (&alex, json!({"theme":"invalid"}))] {
        assert_eq!(call(&mut a, actor, "workspace_theme", args)["isError"], true);
    }
    assert_eq!(get(&mut a, &alex), "dark");
    assert_eq!(get(&mut a, &bea), "host");
    assert_eq!(call(&mut a, &alex, "workspace_theme", json!({"theme":"host"}))["isError"], false);
    assert_eq!(get(&mut a, &alex), "host");
}

/// The website features of an entity (history, slugs, public images,
/// Markdown, multi-links, hand-set order) are named in the app guide, so an
/// agent editing a site's content knows how to use them.
#[test]
fn the_app_guide_names_website_features() {
    let yaml = r#"
basewright: 1
app: { name: site, title: Site }
roles:
  editor: { title: Editor }
entities:
  Tag:
    fields:
      name: { type: text, required: true }
  Article:
    history: true
    fields:
      title: { type: text, required: true }
      slug: { type: text, unique: true, code: { from: title, style: slug } }
      cover: { type: file, public: true, accept: [image/png] }
      body: { type: text, format: markdown }
    access:
      - { roles: [editor], allow: [all] }
"#;
    let (db, contract) = open(yaml);
    let mut a = App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None };
    let g = guides::app_guide(&mut a, &who("eva", &["editor"]));
    for want in ["record_history", "`version`", "web address made from the name", "public image at /media/{id}", "`body` (Markdown text)"] {
        assert!(g.contains(want), "missing {want}:\n{g}");
    }
}
