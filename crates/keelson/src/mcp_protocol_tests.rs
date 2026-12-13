use crate::documents_tests::{workspace, T};
use keelson_core::auth::{self, Scope};
use serde_json::{json, Value};

const MODERN: &str = "2026-07-28";
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const CONTRACT: &str = r#"
keelson: 1
app: { name: work, title: Work }
roles:
  ai_agent: { title: Agent }
entities:
  Playbook:
    skills: { name: slug, description: summary, body: steps }
    fields:
      slug: { type: text, unique: true }
      summary: { type: text }
      steps: { type: text, format: markdown }
    access:
      - { roles: [ai_agent], allow: [read], where: "user.via == 'mcp'" }
"#;

fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": "request", "method": method, "params": params})
}

fn modern(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({(VERSION): MODERN, (CAPABILITIES): {}});
    rpc(method, params)
}

fn post(t: &mut T, key: &str, message: &Value, headers: &[(&str, &str)]) -> (u16, Value) {
    let response = t.call(key, "POST", "/mcp", message.to_string().into_bytes(), headers);
    (response.status, serde_json::from_slice(&response.body).unwrap())
}

fn request(t: &mut T, key: &str, method: &str, params: Value) -> (u16, Value) {
    let mut headers = vec![("MCP-Protocol-Version", MODERN), ("Mcp-Method", method)];
    if let Some(name) = match method {
        "resources/read" => params["uri"].as_str(),
        "prompts/get" | "tools/call" => params["name"].as_str(),
        _ => None,
    } {
        headers.push(("Mcp-Name", name));
    }
    post(t, key, &modern(method, params.clone()), &headers)
}

fn assert_cacheable(result: &Value) {
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], 0);
    assert_eq!(result["cacheScope"], "private");
}

#[test]
fn discovery_advertises_both_eras_and_the_callers_capabilities() {
    let mut t = workspace(CONTRACT);
    let builder = t.builder.clone();
    let versions = [MODERN, "2025-06-18", "2025-03-26", "2024-11-05"];
    let (status, discovery) = request(&mut t, &builder, "server/discover", json!({}));
    assert_eq!(status, 200, "{discovery}");
    assert_eq!(discovery["id"], "request");
    let result = &discovery["result"];
    assert_cacheable(result);
    assert_eq!(result["supportedVersions"], json!(versions));
    assert_eq!(result["capabilities"], json!({"tools": {}, "prompts": {}, "resources": {}, "extensions": {"io.modelcontextprotocol/skills": {}}}));

    for (want, expected) in [(versions[1], versions[1]), (versions[2], versions[2]), (versions[3], versions[3]), (MODERN, versions[1])] {
        let (status, initialize) = t.json(&builder, "POST", "/mcp", rpc("initialize", json!({"protocolVersion": want})));
        assert_eq!(status, 200);
        let legacy = &initialize["result"];
        assert_eq!(legacy["protocolVersion"], expected);
        assert!(legacy.get("resultType").is_none());
        assert_eq!(legacy["capabilities"]["resources"], json!({"listChanged": false, "subscribe": false}));
        assert_eq!(result["_meta"]["io.modelcontextprotocol/serverInfo"], legacy["serverInfo"]);
        assert_eq!(result["instructions"], legacy["instructions"]);
    }
}

#[test]
fn malformed_modern_metadata_and_unsupported_versions_return_bad_request() {
    let mut t = workspace(CONTRACT);
    let key = t.sales.clone();
    let method = "tools/list";
    let headers = [("MCP-Protocol-Version", MODERN), ("Mcp-Method", method)];
    let mut message = modern(method, json!({}));
    for field in [VERSION, CAPABILITIES] {
        let original = message["params"]["_meta"].as_object_mut().unwrap().remove(field).unwrap();
        let (status, error) = post(&mut t, &key, &message, &headers);
        assert_eq!(status, 400);
        assert_eq!(error["id"], "request");
        assert_eq!(error["error"]["code"], -32602);
        assert!(error["error"]["message"].as_str().unwrap().contains(field));
        message["params"]["_meta"][field] = original;
    }
    message["params"]["_meta"][VERSION] = json!("1900-01-01");
    let (status, error) = post(&mut t, &key, &message, &[("MCP-Protocol-Version", "1900-01-01"), ("Mcp-Method", method)]);
    assert_eq!(status, 400);
    assert_eq!(error["error"]["code"], -32022);
    assert_eq!(error["error"]["data"], json!({"requested": "1900-01-01", "supported": [MODERN, "2025-06-18", "2025-03-26", "2024-11-05"]}));
}

#[test]
fn modern_http_headers_match_the_body_and_decode_names() {
    let mut t = workspace(CONTRACT);
    let key = t.sales.clone();
    let message = modern("tools/call", json!({"name": "describe_app"}));
    let version = ("MCP-Protocol-Version", MODERN);
    let method = ("mcp-method", "tools/call");
    let name = ("Mcp-Name", "describe_app");
    for (headers, field) in [
        ([version, method, ("Mcp-Name", "list_records")], "Mcp-Name"),
        ([version, method, ("Mcp-Name", "=?base64?%%%?=")], "Mcp-Name"),
        ([version, ("mcp-method", "TOOLS/CALL"), name], "Mcp-Method"),
        ([("MCP-Protocol-Version", "2025-06-18"), method, name], "MCP-Protocol-Version"),
    ] {
        let (status, error) = post(&mut t, &key, &message, &headers);
        assert_eq!(status, 400);
        assert_eq!(error["error"]["code"], -32020);
        assert!(error["error"]["message"].as_str().unwrap().contains(field));
    }
    for headers in [[method, name], [version, name], [version, method]] {
        let (status, error) = post(&mut t, &key, &message, &headers);
        assert_eq!(status, 400);
        assert_eq!(error["error"]["code"], -32020);
    }
    let uri = "keelson://café";
    let message = modern("resources/read", json!({"uri": uri}));
    let escaped = format!("=?base64?{}?=", keelson_core::assets::base64(uri.as_bytes()));
    let (status, error) = post(&mut t, &key, &message, &[version, ("Mcp-Method", "resources/read"), ("Mcp-Name", &escaped)]);
    assert_eq!(status, 200);
    assert_eq!(error["error"]["code"], -32602);

    let (_, legacy) = t.json(&key, "POST", "/mcp", rpc("resources/read", json!({"uri": uri})));
    assert_eq!(legacy["error"]["code"], -32002);
    let (status, ping) = request(&mut t, &key, "ping", json!({}));
    assert_eq!(status, 404);
    assert_eq!(ping["error"]["code"], -32601);
    let (status, ping) = post(&mut t, &key, &rpc("ping", json!({"_meta": {"progressToken": 1}})), &[version, method]);
    assert_eq!(status, 200);
    assert_eq!(ping["result"], json!({}));
}

#[test]
fn stateless_requests_preserve_tool_order_skills_and_key_access() {
    let mut t = workspace(CONTRACT);
    let owner = t.admin.clone();
    let agent = auth::create(&t.s.app.db, "agent", Scope::Use, &["ai_agent".into()]).unwrap();
    let (status, _) = t.json(&owner, "POST", "/api/v1/records/Playbook", json!({"slug": "guide", "summary": "A guide", "steps": "Do this."}));
    assert_eq!(status, 201);

    let list = modern("tools/list", json!({}));
    let extra = [("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/list"), ("Mcp-Session-Id", "ignored")];
    let response = t.call(&agent, "POST", "/mcp", list.to_string().into_bytes(), &extra);
    assert_eq!(response.status, 200);
    assert!(T::header(&response, "Mcp-Session-Id").is_empty());
    let modern_list: Value = serde_json::from_slice(&response.body).unwrap();
    assert_cacheable(&modern_list["result"]);
    let (_, legacy_list) = t.json(&agent, "POST", "/mcp", rpc("tools/list", json!({})));
    assert!(legacy_list["result"].get("resultType").is_none());
    let tools = &modern_list["result"]["tools"];
    assert_eq!(tools, &legacy_list["result"]["tools"]);
    assert_eq!(tools, &request(&mut t, &agent, "tools/list", json!({})).1["result"]["tools"]);
    let has = |tools: &Value, name: &str| tools.as_array().unwrap().iter().any(|tool| tool["name"] == name);
    assert!(has(tools, "describe_app"));
    for restricted in ["propose_change", "list_people"] {
        assert!(!has(tools, restricted));
        assert!(has(&request(&mut t, &owner, "tools/list", json!({})).1["result"]["tools"], restricted));
        assert_eq!(request(&mut t, &agent, "tools/call", json!({"name": restricted})).1["error"]["code"], -32602);
    }
    let (status, response) = request(&mut t, &agent, "tools/call", json!({
        "name": "list_records", "arguments": {"entity": "Playbook"},
    }));
    assert_eq!(status, 200);
    assert_eq!(response["result"]["resultType"], "complete");
    assert_eq!(response["result"]["isError"], false);

    let uri = "skill://guide/SKILL.md";
    for (method, params) in [
        ("skills/list", json!({})), ("skills/get", json!({"uri": uri})), ("resources/read", json!({"uri": uri})),
    ] {
        let (status, response) = request(&mut t, &agent, method, params.clone());
        assert_eq!(status, 200);
        assert_cacheable(&response["result"]);
        assert!(response["result"].to_string().contains(uri));
        assert_eq!(response, t.json(&agent, "POST", "/mcp", rpc(method, params)).1);
    }
    for (method, params) in [
        ("resources/list", json!({})), ("resources/templates/list", json!({})), ("prompts/list", json!({})),
        ("resources/read", json!({"uri": "keelson://app/guide"})),
    ] {
        let (status, response) = request(&mut t, &agent, method, params);
        assert_eq!(status, 200);
        assert_cacheable(&response["result"]);
    }
    let (status, prompt) = request(&mut t, &agent, "prompts/get", json!({"name": "work-with-this-app"}));
    assert_eq!(status, 200);
    assert_eq!(prompt["result"]["resultType"], "complete");

    for method in ["GET", "DELETE"] {
        for headers in [&[][..], &extra[..]] {
            let response = t.call(&agent, method, "/mcp", Vec::new(), headers);
            assert_eq!(response.status, 405);
            assert_eq!(T::header(&response, "Allow"), "POST");
            assert!(T::header(&response, "Mcp-Session-Id").is_empty());
        }
    }
}
