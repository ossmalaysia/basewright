//! A single, static MCP Apps resource. Never interpolate user or contract data
//! into the HTML. Presentation hints accompany only a successful tool result.
use crate::{access, auth::Actor, display, App};
use serde_json::{json, Value};

pub(super) const URI: &str = concat!(
    "ui://basewright/workspace-",
    env!("CARGO_PKG_VERSION"),
    ".html"
);
// Hosts may have cached a tool definition under the old resource URI.
const LEGACY_URI: &str = concat!("ui://keelson/workspace-", env!("CARGO_PKG_VERSION"), ".html");

pub(super) fn accepts_uri(uri: &str) -> bool {
    matches!(uri, URI | LEGACY_URI)
}

const MIME: &str = "text/html;profile=mcp-app";
const HTML: &str = include_str!("workspace.html");

const THIN: &str = include_str!("../../../../ui/index.html");

// Keep discovery distinguishable from opening the workspace and its subsequent
// data calls. Never copy a client name, URL or other request data into timings.
pub(crate) fn discovery_label(message: &Value) -> Option<&'static str> {
    let params = &message["params"];
    match message["method"].as_str()? {
        "initialize" => {
            let ui = &params["capabilities"]["extensions"]["io.modelcontextprotocol/ui"];
            let supported = ui["mimeTypes"]
                .as_array()
                .is_some_and(|types| types.iter().any(|t| t == MIME));
            Some(if supported {
                "MCP initialize (Apps)"
            } else {
                "MCP initialize"
            })
        }
        "tools/list" => Some("MCP tools/list"),
        "resources/read" if accepts_uri(params["uri"].as_str()?) => Some("MCP workspace resource"),
        "resources/read" if params["uri"].as_str()?.starts_with("ui://") => {
            Some("MCP unknown UI resource")
        }
        _ => None,
    }
}

// The screen and the MCP resource ship from the same sources. Only marked
// components are embedded. Login, administration, persistence and network
// transports stay in the browser shell.
fn html() -> String {
    let style = THIN
        .split_once("<style>")
        .unwrap()
        .1
        .split_once("</style>")
        .unwrap()
        .0;
    let mut js = String::new();
    for section in THIN.split("// mcp-shared:start").skip(1) {
        js.push_str(section.split_once("// mcp-shared:end").unwrap().0);
    }
    use sha2::{Digest, Sha256};
    let digest = |bytes: &[u8]| crate::auth::hex(&Sha256::digest(bytes));
    let page = crate::pwa::page(
        &HTML
            .replace("@VERSION@", env!("CARGO_PKG_VERSION"))
            .replace("/*thin-style*/", style)
            .replace("/*embedded-style*/", include_str!("embedded.css"))
            .replace("/*embedded-adapter*/", include_str!("embedded.js"))
            .replace("/*thin-components*/", &js)
            .replace("/*chat-controls*/", include_str!("chat.js"))
            .replace(
                "@PDF_SHA@",
                &digest(include_bytes!("../../../../vendor/pdfjs/pdf.min.mjs")),
            )
            .replace(
                "@WORKER_SHA@",
                &digest(include_bytes!(
                    "../../../../vendor/pdfjs/pdf.worker.min.mjs"
                )),
            ),
    );
    with_script_hashes(&page)
}

// The page allows only its own inline scripts, by hash, never 'unsafe-inline'.
// Hashes are taken from the page as served, after every substitution.
fn with_script_hashes(page: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut sources = Vec::new();
    for part in page.split("<script>").skip(1) {
        let body = part.split_once("</script>").expect("inline script is closed").0;
        let b64 = crate::push::b64url(&Sha256::digest(body.as_bytes()))
            .replace('-', "+")
            .replace('_', "/");
        sources.push(format!("'sha256-{b64}='"));
    }
    assert!(!sources.is_empty(), "workspace page has an inline script");
    page.replacen("@SCRIPT_HASHES@", &sources.join(" "), 1)
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        super::tool("open_workspace", "Open the interactive Basewright workspace in the chat, for when the person asks to open, browse or edit something on screen. To answer a question or do a task yourself, use the data tools instead. Use records with entity and optional id or layout, or new for an empty form. Use view to name a dashboard or calendar. The first one you can open is the default. If a workspace is already open and its app tools are available, prefer navigate, filter, select_record or refresh there. Opening never changes data. The result acknowledges the request only. It cannot tell whether the host displayed the workspace.",
            json!({"page":{"type":"string","enum":["overview","records","new","dashboard","calendar","summaries","approvals","notifications","files","downloads"]},
                "entity":{"type":"string"},"id":{"type":"string"},"view":{"type":"string"},"q":{"type":"string"},"at":{"type":"string","format":"date"},
                "layout":{"type":"string","enum":["auto","table","cards","board","grid","timeline"]}}), &[], true, false),
        super::tool("workspace_theme", "Remember a chat appearance for the signed-in account.", json!({"theme":{"type":"string","enum":["host","light","dark"]}}), &["theme"],false,false),
        super::tool("workspace_read", "Read a permitted workspace screen.", json!({"path":{"type":"string"}}), &["path"],true,false),
        super::tool("workspace_action", "Run a permitted export, download or notification action.", json!({"path":{"type":"string"},"body":{"type":"object"}}), &["path"],false,false),
        super::tool("workspace_pdf_module", "Load a bundled PDF viewer module.", json!({"worker":{"type":"boolean"}}), &["worker"],true,false),
    ]
}

/// The read tools whose answer `show_card` can draw. On their own they return
/// data only: a host draws a card for every call of a tool that links to the
/// UI resource, whatever the result says, so the link belongs to a tool the
/// model calls only when a card helps.
pub(super) const CARD_TOOLS: [&str; 6] = [
    "list_records",
    "search_records",
    "get_record",
    "my_pending_approvals",
    "summarize",
    "run_view",
];

pub(super) fn card_tool() -> Value {
    let mut card = super::tool("show_card", "Run one read tool and show its answer to the person as an interactive card in the chat. Use it only when the person asks to see, browse or review something, or when a table, summary or approval list is itself the answer. For a lookup, a check, a step in a longer task or an answer you can give in a sentence, call the read tool directly: it returns the same data and shows no card. The result includes the data, so do not call the read tool as well, and do not repeat the whole card in text. Show at most one card per answer unless the person asks for more.",
        json!({"tool":{"type":"string","enum":CARD_TOOLS,"description":"The read tool to run"},
            "arguments":{"type":"object","description":"That tool's own arguments, e.g. {\"entity\": \"Deal\", \"labels\": true}. Pass labels=true for list_records and get_record so linked records show their names."}}), &["tool"], true, false);
    link(&mut card);
    card
}

/// The read tool and arguments a `show_card` call asks for.
pub(super) fn card_request(args: &Value) -> Result<(&'static str, Value), String> {
    if let Some(k) = args.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| !["tool", "arguments"].contains(&k.as_str())) {
        return Err(format!("unknown argument `{k}`: put the read tool's own arguments inside `arguments`"));
    }
    let name = CARD_TOOLS
        .into_iter()
        .find(|t| args["tool"] == *t)
        .ok_or_else(|| format!("`tool` must be one of {}", CARD_TOOLS.join(", ")))?;
    match args.get("arguments") {
        None | Some(Value::Null) => Ok((name, json!({}))),
        Some(a) if a.is_object() => Ok((name, a.clone())),
        Some(_) => Err("`arguments` must be an object".into()),
    }
}

// Visibility is only a host hint. Validate the complete route here, then run
// the same authorization, write gate and validation as the native interface.
// In particular this is never a general-purpose proxy to admin or auth APIs.
pub(super) fn request(name: &str, args: &Value) -> Result<(&'static str, String, String), String> {
    let path = args["path"].as_str().unwrap_or_default();
    let route = path.split('?').next().unwrap_or_default();
    let parts: Vec<_> = route.split('/').collect();
    if !path.starts_with('/')
        || path.contains('#')
        || parts.iter().skip(1).any(|s| matches!(*s, "" | "." | ".."))
    {
        return Err("invalid workspace path".into());
    }
    let method = match (name, &parts[1..]) {
        (
            "workspace_read",
            ["meta" | "whoami" | "views" | "people" | "inbox" | "files" | "notifications"
            | "downloads" | "search" | "documents"]
            | ["views" | "downloads" | "records" | "documents", _]
            | ["records" | "documents" | "explain", _, _]
            | ["records", _, _, "related" | "create_from" | "moves" | "email"]
            | ["records", _, _, "related" | "create_from", _],
        ) => "GET",
        (
            "workspace_action",
            ["exports", _]
            | ["downloads", _, "retry" | "cancel"]
            | ["notifications", "read-all" | "clear-read" | "read" | "clear"]
            | ["notifications", _, "read" | "clear"],
        ) => "POST",
        _ => return Err("unavailable workspace operation".into()),
    };
    let body = if method == "GET" {
        String::new()
    } else {
        args.get("body").cloned().unwrap_or(json!({})).to_string()
    };
    Ok((method, format!("/api/v1{path}"), body))
}

/// Results that carry presentation hints. An open card calls the read tools
/// itself to page, refresh and drill down, so they keep the hints too.
fn renders(name: &str) -> bool {
    name == "open_workspace" || CARD_TOOLS.contains(&name)
}

pub(super) fn link(tool: &mut Value) {
    let name = tool["name"].as_str().unwrap_or_default();
    if matches!(name, "open_workspace" | "show_card") {
        // Match registerAppTool, including the key used by older host versions.
        let mut meta =
            json!({"ui":{"resourceUri":URI, "visibility":["model","app"]}, "ui/resourceUri":URI});
        if name == "open_workspace" {
            // Hosts with a direct launcher can call this tool with no arguments.
            meta["openai/ui"] = json!({"entrypoints":[{"type":"global"}]});
            tool["title"] = json!("Basewright workspace");
        }
        tool["_meta"] = meta;
    } else if name.starts_with("workspace_") {
        tool["_meta"] = json!({"ui":{"visibility":["app"]}});
    } else if name == "update_record" || CARD_TOOLS.contains(&name) {
        // Callable from an open card, but never opens one.
        tool["_meta"] = json!({"ui":{"visibility":["model","app"]}});
    }
}

pub(super) fn resource() -> Value {
    json!({"uri": URI, "name":"basewright-workspace", "title":"Basewright workspace", "mimeType":MIME,
           "description":"Browse records, review decisions and explore summaries and calendars."})
}

pub(super) fn read(uri: &str) -> Value {
    static RESOURCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    // The host owns authentication. No cookies, stable origin or external
    // requests are needed inside the frame.
    json!({"contents":[{"uri":uri, "mimeType":MIME, "text":RESOURCE.get_or_init(html),
        "_meta":{"ui":{"prefersBorder":true, "csp":{"connectDomains":[], "resourceDomains":[]}}}}]})
}

// Currency may name a field on this record. Do not advertise that name
// unless the input actually contains the readable discriminator.
fn money_hint(e: &Value, d: &Value, rows: &[&Value], hint: &mut Value) {
    if d["type"] != "money" {
        return;
    }
    hint["type"] = json!("money");
    if let Some(code) = d["currency"].as_str() {
        if !crate::declared(e, code) {
            hint["currency"] = json!(code);
        } else if rows.iter().any(|r| r.get(code).is_some()) {
            hint["currencyField"] = json!(code);
        }
    }
}

// Reduce the contract to labels and input hints for fields actually returned.
// This is only a hint: update_record rechecks the version, access and rules.
fn fields(app: &App, actor: &Actor, ent: &str, rows: &[&Value], detail: bool) -> Value {
    let c = &app.contract;
    let e = &c["entities"][ent];
    let links = access::Links::new(&app.db, c);
    let current = rows.first().filter(|_| detail).and_then(|row| {
        let cur = crate::get_one(&app.db, ent, row["id"].as_str()?).ok()?;
        (cur["version"] == row["version"] && crate::lock_of(e, &cur).is_none()
            && access::can_with(&links, e, actor, "update", &cur)).then_some(cur)
    });
    let editable = current.is_some();
    let update_fields = current.as_ref().and_then(|cur|
        access::field_rules(c, e, actor, "update").and_then(|rules| rules.allowed(&links, e, actor, cur))
    );
    let blocked = editable
        .then(|| access::unwritable(c, e, actor))
        .unwrap_or_default();
    let mut defs = json!({});
    for section in ["fields", "computed"] {
        for (key, d) in e[section].as_object().into_iter().flatten() {
            if !rows.iter().any(|r| r.get(key).is_some()) {
                continue;
            }
            let mut hint = json!({"title":d["label"].as_str().unwrap_or(&display::humanise(key)), "type":d["type"]});
            if let Some(target) = d["entity"].as_str() {
                hint["entity"] = json!(target);
            }
            money_hint(e, d, rows, &mut hint);
            let lifecycle = &e["lifecycle"];
            let managed = editable
                && (lifecycle["field"] == *key
                    || lifecycle["transitions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|t| {
                            t["set"].get(key).is_some()
                                || t["inputs"]
                                    .as_array()
                                    .is_some_and(|a| a.contains(&json!(key)))
                        }));
            if editable
                && section == "fields"
                && !managed
                && !blocked.contains(key)
                && update_fields.as_ref().is_none_or(|fields| fields.contains(key))
                && d.get("from").is_none()
                && d.get("numbering").is_none()
                && d["readonly"] != true
            {
                hint["editable"] = json!(true);
                hint["required"] = json!(d["required"] == true);
                if d["type"] == "enum" {
                    hint["values"] = d["values"].clone();
                }
            }
            defs[key] = hint;
        }
    }
    let list: Vec<_> = e["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|k| defs.get(k).is_some())
        .collect();
    json!({"title":e["title"].as_str().unwrap_or(&display::humanise(ent)), "fields":defs, "list":list})
}

fn signed_in(actor: &Actor) -> bool {
    !actor.key && actor.owner.as_deref() == Some(actor.name.as_str())
}

fn theme(app: &App, actor: &Actor) -> Option<String> {
    if !signed_in(actor) {
        return None;
    }
    app.db
        .query_row(
            "SELECT COALESCE(mcp_theme, 'host') FROM _users WHERE name = ?1",
            crate::params![actor.name],
            |r| r.get(0),
        )
        .ok()
}

pub(super) fn set_theme(app: &App, actor: &Actor, args: &Value) -> Result<Value, String> {
    if !signed_in(actor) {
        return Err("Sign in to remember your theme.".into());
    }
    let choice = match args["theme"].as_str() {
        Some(t @ ("host" | "light" | "dark")) if args.as_object().is_some_and(|o| o.len() == 1) => {
            t
        }
        _ => return Err("Choose host, light or dark.".into()),
    };
    match app.db.execute(
        "UPDATE _users SET mcp_theme = ?1 WHERE name = ?2",
        crate::params![choice, actor.name],
    ) {
        Ok(1) => Ok(json!({"theme":choice})),
        _ => Err("Unable to remember this theme.".into()),
    }
}

pub(super) fn result(app: &App, actor: &Actor, name: &str, args: &Value, data: Value) -> Value {
    if name.starts_with("workspace_") {
        // Some hosts drop metadata from the initial model tool result. Such
        // panels can recover their preference with the existing identity call.
        let mut data = data;
        if name == "workspace_read" && args["path"] == "/whoami?theme=1" {
            if let Some(choice) = theme(app, actor) {
                data["mcp_theme"] = json!(choice);
            }
        }
        return json!({"content":[], "_meta":{"basewrightData":data, "keelsonData":data}, "isError":false});
    }
    // Preserve the existing machine-readable text for clients without Apps.
    let mut out = json!({"content":[{"type":"text", "text":serde_json::to_string_pretty(&data).unwrap_or_default()}], "isError":false});
    if renders(name) && data.is_object() {
        let mut meta = json!({"tool":name, "workspace":app.contract["app"]["title"]});
        if matches!(name, "get_record" | "list_records") {
            if let Some(ent) = args["entity"].as_str() {
                let rows = if name == "get_record" {
                    vec![&data]
                } else {
                    data["items"].as_array().into_iter().flatten().collect()
                };
                meta["entity"] = json!(ent);
                meta["display"] = fields(
                    app,
                    actor,
                    ent,
                    &rows,
                    name == "get_record" && args.get("fields").is_none(),
                );
            }
        }
        if name == "my_pending_approvals" {
            let mut summaries = std::collections::BTreeMap::<&str, Vec<&Value>>::new();
            for item in data["items"].as_array().into_iter().flatten() {
                if let Some(ent) = item["entity"].as_str() {
                    summaries.entry(ent).or_default().push(&item["summary"]);
                }
            }
            for (ent, rows) in summaries {
                meta["summaries"][ent] = fields(app, actor, ent, &rows, false);
            }
        }
        if matches!(name, "summarize" | "run_view") && data["measures"].is_array() {
            let entity = &app.contract["entities"][data["on"].as_str().unwrap_or_default()];
            let rows = data["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            for measure in data["measures"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["hidden"] != true)
            {
                let Some(key) = measure["of"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("sum(")?.strip_suffix(')'))
                else {
                    continue;
                };
                let Some(d) = entity["fields"]
                    .get(key)
                    .or_else(|| entity["computed"].get(key))
                else {
                    continue;
                };
                if let Some(k) = measure["name"].as_str() {
                    let mut hint = json!({});
                    money_hint(entity, d, &rows, &mut hint);
                    if hint["type"] == "money" {
                        meta["measures"][k] = hint;
                    }
                }
            }
        }
        if name == "run_view" && data["layout"] != "dashboard" && data["records"].is_array() {
            if let Some(view) = args["name"].as_str() {
                meta["entity"] = app.contract["views"][view]["on"].clone();
            }
        }
        if let Some(choice) = theme(app, actor) {
            meta["theme"] = json!(choice);
        }
        // Older open panels still consume the original metadata keys.
        out["_meta"] = json!({"basewright":meta, "keelson":meta});
        out["structuredContent"] = data;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_and_chat_offer_the_same_pages() {
        let workspace = tools()
            .into_iter()
            .find(|t| t["name"] == "open_workspace")
            .unwrap();
        let pages = &workspace["inputSchema"]["properties"]["page"]["enum"];
        let list = include_str!("chat.js")
            .split_once("const page = {type:'string',enum:")
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0
            .replace('\'', "\"");
        assert_eq!(pages, &serde_json::from_str::<Value>(&list).unwrap());
        assert!(pages.as_array().unwrap().contains(&json!("dashboard")));
    }

    #[test]
    fn discovery_timings_distinguish_ui_support_and_stale_links_without_logging_input() {
        let check = |method, params| {
            let msg = json!({"method":method, "params":params});
            crate::performance::label("POST", "/mcp", Some(&msg), &Value::Null)
                .unwrap()
                .name
        };
        let init = |mime| json!({"capabilities":{"extensions":{"io.modelcontextprotocol/ui":{"mimeTypes":[mime]}}}});
        assert_eq!(check("initialize", init(MIME)), "MCP initialize (Apps)");
        assert_eq!(check("initialize", init("text/plain")), "MCP initialize");
        assert_eq!(check("initialize", json!({})), "MCP initialize");
        assert_eq!(check("tools/list", json!({})), "MCP tools/list");
        assert_eq!(
            check("resources/read", json!({"uri":URI})),
            "MCP workspace resource"
        );
        assert_eq!(
            check("resources/read", json!({"uri":"ui://secret/old"})),
            "MCP unknown UI resource"
        );
        assert_eq!(
            check("resources/read", json!({"uri":"file:///private"})),
            "MCP other"
        );
    }

    #[test]
    fn mcp_dashboard_card_handles_rows_and_refusals() {
        let input = json!({"tool":"run_view","arguments":{"name":"board","period":"today"}});
        let (_, args) = card_request(&input).unwrap();
        assert_eq!(args["period"], "today");
        assert!(HTML.contains("data.layout === 'dashboard'"));
        assert!(HTML.contains("for (const tile of data.tiles)"));
        assert!(HTML.contains("tile.error.message"));
        assert!(HTML.contains("heading(data.label);"));
        assert!(HTML.contains("canCall && name === 'run_view'"));
        assert!(HTML.contains("workspace().charts(next"));
        assert!(HTML.contains("screen===next && area.isConnected"));
    }

    #[test]
    fn the_workspace_allows_only_its_own_inline_script() {
        use sha2::{Digest, Sha256};
        let page = html();
        assert!(!page.contains("@SCRIPT_HASHES@"));
        assert_eq!(page.matches("<script").count(), 1, "one inline script, no attributes");
        let csp = page.split_once("Content-Security-Policy\" content=\"").unwrap().1.split_once('"').unwrap().0;
        let script_src = csp.split(';').find(|d| d.trim().starts_with("script-src")).unwrap();
        assert!(!script_src.contains("unsafe-inline"), "{script_src}");
        let body = page.split_once("<script>").unwrap().1.split_once("</script>").unwrap().0;
        let b64 = crate::push::b64url(&Sha256::digest(body.as_bytes())).replace('-', "+").replace('_', "/");
        assert!(script_src.contains(&format!("'sha256-{b64}='")), "{script_src}");
    }
}
