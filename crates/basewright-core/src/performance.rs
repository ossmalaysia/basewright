use crate::{auth::{Actor, Scope}, ApiErr};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{cell::RefCell, sync::Arc};

pub const SCREENS_PATH: &str = "/api/v1/performance/screens";
pub const SCREEN_BODY_LIMIT: usize = 16 * 1024;
pub const SCREEN_BATCH_LIMIT: usize = 20;
const PAGES: &[&str] = &[
    "Summaries", "Changes", "Contract", "Workflows", "Tests", "Automations", "Assets", "Connect",
    "Settings", "Backups", "Performance", "Connectors", "Calendars", "Employees", "Remote", "Notifications", "Downloads", "Approvals", "Files", "Audit", "_start", "_ready",
];

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Screen { List, Record, New, Calendar, Page }

impl Screen {
    pub fn as_str(self) -> &'static str {
        match self { Self::List => "list", Self::Record => "record", Self::New => "new", Self::Calendar => "calendar", Self::Page => "page" }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "list" => Self::List, "record" => Self::Record, "new" => Self::New, "calendar" => Self::Calendar,
            "page" => Self::Page, _ => return None,
        })
    }

    fn knows(self, name: &str, contract: &Value) -> bool {
        match self {
            Self::List | Self::Record | Self::New => contract["entities"].get(name).is_some(),
            Self::Calendar => contract["views"].get(name).is_some_and(|view| view["layout"] == "calendar"),
            Self::Page => PAGES.contains(&name),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenTiming {
    pub screen: Screen,
    pub name: String,
    pub total: f64,
    pub network: f64,
    pub server: f64,
    pub drawing: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenBatch { screens: Vec<ScreenTiming> }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window { Hour, Day, Week }

impl Window {
    pub fn as_str(self) -> &'static str {
        match self { Self::Hour => "1h", Self::Day => "24h", Self::Week => "7d" }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Range {
    #[default]
    Kept,
    Legacy(Window),
    Rolling(Window),
    Dates { from: Option<i64>, to: Option<i64> }, // inclusive UTC milliseconds
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    Name,
    Count,
    P50,
    #[default]
    P95,
    Max,
}

impl Sort {
    pub fn as_str(self) -> &'static str {
        match self { Self::Name => "name", Self::Count => "count", Self::P50 => "p50", Self::P95 => "p95", Self::Max => "max" }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    Asc,
    #[default]
    Desc,
}

impl Order {
    pub fn as_str(self) -> &'static str {
        match self { Self::Asc => "asc", Self::Desc => "desc" }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub range: Range,
    pub sort: Sort,
    pub order: Order,
}

pub(crate) fn parameters() -> Value {
    json!({
        "from": {"type":"string", "format":"date", "description":"First app-local day (YYYY-MM-DD, inclusive). Omit for the start of retained history."},
        "to": {"type":"string", "format":"date", "description":"Last app-local day (YYYY-MM-DD, inclusive). Omit to include today up to now."},
        "period": {"type":"string", "enum":["last-hour","last-24-hours"], "description":"Rolling range ending now. Use by itself or choose from/to for calendar dates."},
        "window": {"type":"string", "enum":["1h","24h","7d"], "description":"Legacy rolling range ending now. Cannot be combined with from, to or period."},
        "sort": {"type":"string", "enum":["name","count","p50","p95","max"], "default":"p95", "description":"Rank both screens and calls before limiting each to 100 rows."},
        "order": {"type":"string", "enum":["asc","desc"], "description":"Defaults to asc for name and desc for numeric sorts."}
    })
}

pub trait Host: Send + Sync {
    fn status(&self, query: Query) -> Value;
    fn record_screens(&self, _screens: Vec<ScreenTiming>) {}
}

thread_local! {
    static HOST: RefCell<Option<Arc<dyn Host>>> = const { RefCell::new(None) };
}

pub fn set_host(host: Option<Arc<dyn Host>>) { HOST.with(|h| *h.borrow_mut() = host); }

pub(crate) fn record_screens(body: &[u8], contract: &Value) -> Result<(), ApiErr> {
    if body.len() > SCREEN_BODY_LIMIT {
        return Err((413, "too_large", "the request is larger than 16 KB".into(), None));
    }
    let wrong_shape = || (400, "bad_request", "expected a screens array of screen names and times".into(), Some("screens".into()));
    let value: Value = serde_json::from_slice(body).map_err(|_| wrong_shape())?;
    let entries = value.get("screens").and_then(Value::as_array).ok_or_else(wrong_shape)?;
    if entries.len() > SCREEN_BATCH_LIMIT {
        return Err((400, "bad_request", "send at most 20 screen timings".into(), Some("screens".into())));
    }
    if !entries.iter().all(|entry| entry.get("screen").is_some_and(Value::is_string)) {
        return Err(wrong_shape());
    }
    let mut batch: ScreenBatch = serde_json::from_value(value).map_err(|_| wrong_shape())?;
    for entry in &mut batch.screens {
        for time in [&mut entry.total, &mut entry.network, &mut entry.server, &mut entry.drawing] {
            if !time.is_finite() || *time < 0.0 {
                return Err((400, "bad_request", "screen times must be finite and non-negative".into(), Some("screens".into())));
            }
            *time = (*time).min(60_000.0);
        }
    }
    batch.screens.retain(|entry| entry.screen.knows(&entry.name, contract));
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() { host.record_screens(batch.screens); }
    });
    Ok(())
}

fn bad(field: &str, message: impl Into<String>) -> ApiErr {
    (400, "bad_request", message.into(), Some(field.into()))
}

fn parse(args: &Value, offset_min: i32) -> Result<Query, ApiErr> {
    use basewright_expr::time::local_day_start;

    let field = |key: &str| args.get(key).map(|v| v.as_str().ok_or_else(|| bad(key, format!("{key} must be a string")))).transpose();
    let has_dates = args.get("from").is_some() || args.get("to").is_some();
    let range = if let Some(window) = field("window")? {
        if has_dates || args.get("period").is_some() {
            return Err(bad("window", "window cannot be combined with from, to or period"));
        }
        Range::Legacy(match window {
            "1h" => Window::Hour, "24h" => Window::Day, "7d" => Window::Week,
            _ => return Err(bad("window", "window must be 1h, 24h or 7d")),
        })
    } else if let Some(period) = field("period")? {
        if has_dates { return Err(bad("period", "period cannot be combined with from or to")); }
        Range::Rolling(match period {
            "last-hour" => Window::Hour, "last-24-hours" => Window::Day,
            _ => return Err(bad("period", "period must be last-hour or last-24-hours")),
        })
    } else if has_dates {
        let day = |key: &str| args.get(key).map(|v| crate::views::calendar_date(v, key)
            .map_err(|(_, _, message, _)| bad(key, message))).transpose();
        let from = day("from")?.map(|day| local_day_start(day, offset_min) * 1000);
        let to = day("to")?.map(|day| local_day_start(day + 1, offset_min) * 1000 - 1);
        if matches!((from, to), (Some(from), Some(to)) if from > to) {
            return Err(bad("from", "from must be on or before to"));
        }
        Range::Dates { from, to }
    } else {
        Range::Kept
    };
    let sort = match field("sort")? {
        Some("name") => Sort::Name, Some("count") => Sort::Count, Some("p50") => Sort::P50,
        None | Some("p95") => Sort::P95, Some("max") => Sort::Max,
        _ => return Err(bad("sort", "sort must be name, count, p50, p95 or max")),
    };
    let order = match field("order")? {
        Some("asc") => Order::Asc, Some("desc") => Order::Desc,
        None if sort == Sort::Name => Order::Asc,
        None => Order::Desc,
        _ => return Err(bad("order", "order must be asc or desc")),
    };
    Ok(Query { range, sort, order })
}

pub(crate) fn status(actor: &Actor, args: &Value, contract: &Value) -> Result<Value, ApiErr> {
    crate::need(actor, Scope::Owner)?;
    let query = parse(args, crate::timezone_offset(contract).unwrap_or(0))?;
    Ok(HOST.with(|h| h.borrow().as_ref().map_or_else(unavailable, |host| host.status(query))))
}

pub fn unavailable() -> Value { json!({"available": false}) }

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Label {
    pub name: String,
    pub kind: &'static str,
    pub entity: Option<String>,
    pub background: bool,
}

impl Label {
    fn new(name: impl Into<String>, kind: &'static str, entity: Option<&str>) -> Self {
        Self { name: name.into(), kind, entity: entity.map(str::to_owned), background: false }
    }

    pub fn other() -> Self { Self::new("other", "other", None) }
}

pub fn mcp_tool(message: &Value) -> Option<&str> {
    (message["method"] == "tools/call").then(|| message["params"]["name"].as_str()).flatten()
}

// Only route words, contract keys and tool names from these lists can reach the store.
pub fn label(method: &str, path: &str, message: Option<&Value>, contract: &Value) -> Option<Label> {
    let path = path.split('?').next().unwrap_or(path);
    let entity = |name: &str| contract["entities"].get(name).is_some();
    if path == crate::channels::MCP_PATH && method == "POST" {
        let tool = message.and_then(mcp_tool).filter(|tool| crate::mcp::EXTERNAL_TOOLS.contains(tool)).unwrap_or("other");
        return Some(Label::new(format!("MCP external {tool}"), "mcp", None));
    }
    if path == crate::channels::TOKEN_PATH && method == "POST" {
        return Some(Label::new("POST /api/v1/external/tokens", "rest", None));
    }
    if path == "/mcp" && method == "POST" {
        if let Some(label) = message.and_then(crate::mcp::discovery_label) {
            return Some(Label::new(label, "mcp", None));
        }
        let name = message.and_then(mcp_tool).unwrap_or("");
        let args = message.and_then(|m| m.pointer("/params/arguments"));
        let ent = args.and_then(|a| a["entity"].as_str()).filter(|n| entity(n));
        return match name {
            "performance_status" => None,
            "workspace_html_document" | "open_workspace" | "summarize" | "list_records" | "related" | "record_history" | "start_from" | "get_record" | "create_record" | "update_record"
            | "delete_record" | "preview_merge" | "merge_records" | "list_documents" | "preview_email"
            | "get_document" | "get_document_data" | "explain_record" | "connector_sends" | "connector_settings"
            | "connector_sync_now" | "connector_reread" | "my_pending_approvals" | "list_files" => Some(match ent {
                Some(ent) => Label::new(format!("MCP {name} {ent}"), "mcp", Some(ent)),
                None => Label::new(format!("MCP {name}"), "mcp", None),
            }),
            "show_card" | "workspace_theme" | "workspace_read" | "workspace_action" | "workspace_pdf_module" | "list_exports" | "run_export" | "list_views" | "run_view" | "describe_app" | "first_app_guide" | "describe_workflows" | "search_records" | "list_notifications"
            | "mark_notifications_read" | "clear_notifications" | "send_test_notification" | "batch_records" | "upload_file"
            | "create_upload_link" | "read_file" | "list_assets" | "backup_status" | "connector_status"
            | "get_contract" | "validate_change" | "propose_change" | "check_access" | "list_changes" | "get_change"
            | "list_automations" | "list_automation_runs" | "list_tests" | "get_test" | "run_tests" | "remote_access_status"
            | "connector_restart_jobs" | "backup_now" | "list_people" | "retry_automation_run" | "run_automation_on_existing"
            | "save_test" | "delete_test" | "try_automation" | "draft_test_from_trial" | "pause_automation"
            | "calendar_status" | "calendar_events" | "calendar_preview" | "calendar_choices" | "calendar_set" | "calendar_remove"
            | "training_cases" | "training_case" | "save_training_case" | "delete_training_case" | "training_case_from_record"
            | "run_training" | "stop_training" | "training_runs" | "training_run" | "training_judge" | "teach_employee" => {
                Some(Label::new(format!("MCP {name}"), "mcp", None))
            }
            _ => Some(Label::new("MCP other", "mcp", None)),
        };
    }
    if matches!(path, "/healthz" | "/" | "/index.html" | "/connect/callback" | "/manifest.webmanifest" | "/sw.js" | "/app-icon.png")
        || crate::asset(path).is_some() {
        return None;
    }
    let parts: Vec<_> = path.trim_matches('/').split('/').take(8).map(crate::path_decode).collect();
    let parts: Vec<_> = parts.iter().map(String::as_str).collect();
    let p = match parts.as_slice() {
        ["api", "v1", p @ ..] => p,
        ["oauth", action @ ("authorize" | "register" | "token")] if method == "POST" || (method == "GET" && *action == "authorize") => {
            return Some(Label::new(format!("{method} /oauth/{action}"), "rest", None));
        }
        _ => return Some(Label::other()),
    };
    let (shape, kind, ent) = match (method, p) {
        (_, ["performance"] | ["performance", "screens"] | ["live", "stream"]) => return None,
        ("GET", ["live"]) => {
            let mut label = Label::new(format!("{method} /api/v1/live"), "rest", None);
            label.background = true;
            return Some(label);
        }
        ("GET", ["records", ent]) if entity(ent) => (format!("records/{ent}"), "list", Some(*ent)),
        ("POST", ["records", ent]) if entity(ent) => (format!("records/{ent}"), "create", Some(*ent)),
        ("GET" | "PATCH" | "DELETE", ["records", ent, _]) if entity(ent) => {
            let kind = match method { "GET" => "read", "PATCH" => "update", _ => "delete" };
            (format!("records/{ent}/:id"), kind, Some(*ent))
        }
        ("GET", ["records", ent, _, part @ ("related" | "history" | "create_from" | "moves" | "email")])
        | ("POST", ["records", ent, _, part @ "merge"]) if entity(ent) => (format!("records/{ent}/:id/{part}"), "rest", Some(*ent)),
        ("GET", ["records", ent, _, part @ ("related" | "create_from"), _]) if entity(ent) => (format!("records/{ent}/:id/{part}/:id"), "rest", Some(*ent)),
        ("POST", ["exports", name]) if contract["exports"].get(name).is_some() => (format!("exports/{name}"), "export", None),
        ("GET", ["views", name]) if contract["views"].get(name).is_some() => (format!("views/{name}"), "view", None),
        ("GET", [route @ ("explain" | "documents"), ent, _]) if entity(ent) => (format!("{route}/{ent}/:id"), "rest", Some(*ent)),
        ("GET", ["documents", ent, _, _]) if entity(ent) => (format!("documents/{ent}/:id/:id"), "rest", Some(*ent)),
        ("GET", ["connectors", ent, action @ ("sends" | "connect" | "mailboxes")])
        | ("POST", ["connectors", ent, action @ ("connect" | "disconnect" | "check" | "sync" | "reread")])
        | ("PUT", ["connectors", ent, action @ "settings"]) if entity(ent) => (format!("connectors/{ent}/{action}"), "rest", Some(*ent)),
        ("PUT", ["sequences", ent, _]) if entity(ent) => (format!("sequences/{ent}/:id"), "rest", Some(*ent)),
        ("GET", ["calendars"]) => ("calendars".into(), "rest", None),
        ("GET", ["calendars", "events"]) => ("calendars/events".into(), "rest", None),
        ("POST", ["calendars", "accounts"]) => ("calendars/accounts".into(), "rest", None),
        ("GET" | "POST", ["calendars", "accounts", _, action @ "connect"])
        | ("GET", ["calendars", "accounts", _, action @ "choices"]) => (format!("calendars/accounts/:id/{action}"), "rest", None),
        ("DELETE", ["calendars", "accounts", _]) => ("calendars/accounts/:id".into(), "rest", None),
        ("PUT" | "DELETE", ["calendars", _]) => ("calendars/:id".into(), "rest", None),
        ("GET", ["calendars", _, action @ "preview"])
        | ("POST", ["calendars", _, action @ "send"]) => (format!("calendars/:id/{action}"), "rest", None),
        ("POST", ["calendars", "events", _, "resolve"]) => ("calendars/events/:id/resolve".into(), "rest", None),
        ("GET", [route @ ("whoami" | "templates" | "remote-access" | "connectors" | "backups" | "notifications"
            | "files" | "search" | "inbox" | "sequences" | "users" | "people" | "automations" | "tests" | "access" | "keys"
            | "meta" | "first-app" | "openapi.json" | "assets" | "documents" | "contract" | "changes" | "versions" | "downloads" | "exports" | "views" | "audit")])
        | ("POST", [route @ ("uploads" | "files" | "batch" | "users" | "keys" | "workspace" | "appearance" | "changes" | "summarize")]) => ((*route).into(), "rest", None),
        ("GET", [route @ "auth", action @ "state"] | [route @ "dev", action @ "status"] | [route @ "connectors", action @ "jobs"]
            | [route @ "push", action @ "key"] | [route @ "automations", action @ "runs"] | [route @ "webhooks", action @ "deliveries"] | [route @ "remote-access", action @ "login"])
        | ("POST", [route @ "auth", action @ ("setup" | "login" | "logout")] | [route @ "backups", action @ ("run" | "check")]
            | [route @ "notifications", action @ ("read" | "clear" | "read-all" | "clear-read")] | [route @ "push", action @ ("test" | "subscriptions")]
            | [route @ "tests", action @ "run"] | [route @ "account", action @ "password"] | [route @ "changes", action @ "validate"]
            | [route @ "remote-access", action @ ("login" | "named" | "quick" | "off" | "token")])
        | ("DELETE", [route @ "push", action @ "subscriptions"]) | ("PUT", [route @ "backups", action @ "settings"]) => (format!("{route}/{action}"), "rest", None),
        ("GET", [route @ ("assets" | "files" | "changes" | "tests" | "downloads"), _]) | ("PUT", [route @ ("assets" | "tests"), _])
        | ("PUT" | "POST", [route @ "uploads", _])
        | ("DELETE", [route @ ("users" | "keys" | "tests"), _]) => (format!("{route}/:id"), "rest", None),
        ("POST", [route @ "users", _, action @ ("role" | "roles" | "password" | "reactivate")]
            | [route @ "downloads", _, action @ ("cancel" | "retry")]
            | [route @ "automations", _, action @ ("try" | "existing")]
            | [route @ "notifications", _, action @ ("read" | "clear")]
            | [route @ "assets", _, action @ "restore"] | [route @ "tests", _, action @ "run"]
            | [route @ "changes", _, action @ ("approve" | "reject")] | [route @ "versions", _, action @ "rollback"])
        | ("PUT", [route @ "automations", _, action @ "paused"]) => (format!("{route}/:id/{action}"), "rest", None),
        ("POST", ["backups", area @ "r2", action @ ("verify" | "buckets" | "create-bucket")]
            | ["backups", area @ "cloudflare", action @ ("start" | "finish" | "disconnect")]) => (format!("backups/{area}/{action}"), "rest", None),
        ("POST", ["connectors", "jobs", "restart"]) => ("connectors/jobs/restart".into(), "rest", None),
        ("POST", ["automations", "runs", _, "retry"]) => ("automations/runs/:id/retry".into(), "rest", None),
        ("POST", ["automations", _, "try", "case"]) => ("automations/:id/try/case".into(), "rest", None),
        _ => return Some(Label::other()),
    };
    Some(Label::new(format!("{method} /api/v1/{shape}"), kind, ent))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> Value { json!({"entities": {"Widget": {}}, "views": {"ByYear": {}, "Board":{"layout":"dashboard"}}}) }

    #[test]
    fn parses_ranges_and_sort_defaults() {
        assert_eq!(parse(&json!({}), 0), Ok(Query::default()));
        for (window, expected) in [("1h", Window::Hour), ("24h", Window::Day), ("7d", Window::Week)] {
            assert_eq!(parse(&json!({"window":window}), 0).unwrap().range, Range::Legacy(expected));
        }
        for (period, expected) in [("last-hour", Window::Hour), ("last-24-hours", Window::Day)] {
            assert_eq!(parse(&json!({"period":period}), 0).unwrap().range, Range::Rolling(expected));
        }
        let query = parse(&json!({"from":"1970-01-02", "to":"1970-01-02", "sort":"name"}), 480).unwrap();
        assert_eq!(query, Query { range: Range::Dates { from: Some(57_600_000), to: Some(143_999_999) }, sort: Sort::Name, order: Order::Asc });
        assert_eq!(parse(&json!({"from":"1970-01-01", "sort":"count", "order":"asc"}), -330).unwrap(),
            Query { range: Range::Dates { from: Some(19_800_000), to: None }, sort: Sort::Count, order: Order::Asc });
        for (sort, expected) in [("count", Sort::Count), ("p50", Sort::P50), ("p95", Sort::P95), ("max", Sort::Max)] {
            assert_eq!(parse(&json!({"sort":sort}), 0).unwrap(), Query { sort: expected, ..Query::default() });
        }
    }

    #[test]
    fn refuses_invalid_performance_parameters_and_non_owners() {
        let mut actor = Actor { mailbox: None, send_from: None, external: None, via: crate::auth::Via::Mcp, owner: None, client: None,
            name: "test".into(), scope: Scope::Owner, roles: vec![], all_data: true, key: true };
        for (args, field) in [
            (json!({"from":"2026-2-01"}), "from"),
            (json!({"to":"2026-02-29"}), "to"),
            (json!({"from":20261201}), "from"),
            (json!({"from":"2026-12-02", "to":"2026-12-01"}), "from"),
            (json!({"period":"yesterday"}), "period"),
            (json!({"sort":"avg"}), "sort"),
            (json!({"order":"up"}), "order"),
            (json!({"window":"90d"}), "window"),
            (json!({"window":"1h", "from":"2026-12-01"}), "window"),
            (json!({"window":"24h", "to":"2026-12-01"}), "window"),
            (json!({"window":"7d", "period":"last-hour"}), "window"),
            (json!({"period":"last-hour", "to":"2026-12-01"}), "period"),
        ] {
            let (code, kind, _, named) = status(&actor, &args, &contract()).unwrap_err();
            assert_eq!((code, kind, named.as_deref()), (400, "bad_request", Some(field)), "{args}");
        }
        for scope in [Scope::Use, Scope::Build] {
            actor.scope = scope;
            let (code, kind, _, _) = status(&actor, &json!({"sort":"invalid"}), &contract()).unwrap_err();
            assert_eq!((code, kind), (403, "forbidden"));
        }
    }

    #[test]
    fn screen_page_allowlist_matches_the_ui() {
        let ui = include_str!("../../../ui/index.html");
        let pages = ui.split_once("const PAGES={").unwrap().1.split_once("};").unwrap().0;
        let mut expected: Vec<_> = pages.split(',').map(|page| page.split_once(':').unwrap().0.trim()).collect();
        expected.push("Audit");
        expected.sort_unstable();
        let mut actual = PAGES.to_vec();
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[test]
    fn labels_only_keep_route_words_and_contract_names() {
        let c = contract();
        let rest = |m: &str, p: &str| label(m, p, None, &c).map(|l| l.name);
        assert_eq!(rest("GET", "/api/v1/records/%57idget/sensitive%2Fid?name=private"), Some("GET /api/v1/records/Widget/:id".into()));
        assert_eq!(rest("GET", "/api/v1/records/Widget/sensitive/related/secret"), Some("GET /api/v1/records/Widget/:id/related/:id".into()));
        assert_eq!(rest("GET", "/api/v1/records/unknown"), Some("other".into()));
        assert_eq!(rest("GET", "/api/v1/views/Board"), Some("GET /api/v1/views/Board".into()));
        assert_eq!(rest("GET", "/api/v1/views/unknown"), Some("other".into()));
        assert_eq!(rest("GET", "/api/v1/views/ByYear"), Some("GET /api/v1/views/ByYear".into()));
        assert_eq!(rest("GET", "/api/v1/search?q=private"), Some("GET /api/v1/search".into()));
        assert_eq!(rest("PRIVATE", "/api/v1/search"), Some("other".into()));
        for (method, route, shape) in [
            ("GET", "", ""),
            ("GET", "/events?calendar=private", "/events"),
            ("POST", "/accounts", "/accounts"),
            ("GET", "/accounts/private/connect", "/accounts/:id/connect"),
            ("POST", "/accounts/private/connect", "/accounts/:id/connect"),
            ("GET", "/accounts/private/choices", "/accounts/:id/choices"),
            ("DELETE", "/accounts/private", "/accounts/:id"),
            ("PUT", "/private%2Fcalendar", "/:id"),
            ("DELETE", "/events", "/:id"),
            ("GET", "/private%2Fcalendar/preview", "/:id/preview"),
            ("POST", "/private%2Fcalendar/send", "/:id/send"),
            ("POST", "/events/private/resolve", "/events/:id/resolve"),
        ] {
            assert_eq!(rest(method, &format!("/api/v1/calendars{route}")),
                Some(format!("{method} /api/v1/calendars{shape}")));
        }
        assert_eq!(rest("POST", "/api/v1/calendars/private/private"), Some("other".into()));
        for path in ["/healthz", "/assets/icon.png", "/api/v1/live/stream", "/api/v1/%70erformance/?window=7d"] {
            assert_eq!(rest("GET", path), None, "{path}");
        }
        assert!(label("GET", "/api/v1/live", None, &c).unwrap().background);
        let mcp = |name, arguments| label("POST", "/mcp", Some(&json!({"method":"tools/call", "params":{
            "name":name, "arguments":arguments
        }})), &c);
        assert_eq!(mcp("get_record", json!({"entity":"Widget", "id":"sensitive"})),
            Some(Label::new("MCP get_record Widget", "mcp", Some("Widget"))));
        for arguments in [json!({}), json!({"entity":"unknown"})] {
            assert_eq!(mcp("list_records", arguments), Some(Label::new("MCP list_records", "mcp", None)));
        }
        assert_eq!(mcp("secret_tool", json!({"entity":"Widget"})), Some(Label::new("MCP other", "mcp", None)));
        assert_eq!(mcp("search_records", json!({"entity":"unknown", "q":"private"})), Some(Label::new("MCP search_records", "mcp", None)));
        for name in ["calendar_status", "calendar_events", "calendar_preview", "calendar_choices", "calendar_set", "calendar_remove"] {
            let arguments = json!({"entity":"Widget", "name":"private", "calendar":"private", "account":"private", "calendar_id":"private"});
            assert_eq!(mcp(name, arguments), Some(Label::new(format!("MCP {name}"), "mcp", None)));
        }
        assert_eq!(mcp("performance_status", json!({})), None);
    }

    #[test]
    fn fuzz_junk_paths_only_produce_known_labels() {
        let c = contract();
        let mut seed = 1u64;
        for i in 0..5000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let junk = format!("%{seed:x}-{i}-@%3F%2F");
            let (path, expected) = match seed % 7 {
                0 => (format!("/api/v1/records/Widget/{junk}"), "GET /api/v1/records/Widget/:id"),
                1 => (format!("/api/v1/records/{junk}/Widget"), "other"),
                2 => (format!("/api/v1/records/Widget/x/{junk}"), "other"),
                3 => (format!("/api/v1/search?q={junk}"), "GET /api/v1/search"),
                4 => (format!("/api/v1/views/{junk}"), "other"),
                5 => (format!("/api/v1/files/{junk}"), "GET /api/v1/files/:id"),
                _ => (format!("/{junk}/records/Widget"), "other"),
            };
            assert_eq!(label("GET", &path, None, &c).unwrap().name, expected);
        }
    }

    #[test]
    fn no_host_reports_unavailable_only_to_owner() {
        for scope in [Scope::Use, Scope::Build, Scope::Owner] {
            let actor = Actor { mailbox: None, send_from: None, external: None, scope, name: "test".into(), via: crate::auth::Via::Mcp, client: None, owner: None, key: true, roles: vec![], all_data: false };
            let answer = status(&actor, &json!({}), &contract());
            if scope == Scope::Owner { assert_eq!(answer.unwrap(), json!({"available":false})); }
            else { assert_eq!(answer.unwrap_err().0, 403); }
        }
    }
}
