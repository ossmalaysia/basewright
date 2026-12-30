//! One HTTP request in, one response out. The native program feeds this from
//! its socket loop and the Cloudflare Worker feeds it from a fetch event, so
//! sign-in, the API, MCP and the built-in screens are the same code on both.
use crate::auth::{self, Actor, Scope};
use crate::{access, asset, assets, audit, changes, channels, documents, ensure_tables, err_json, files, live, mcp, oauth, openapi, params, pct, route_with_write_gate, set_ctx, users, ApiErr, App, WriteGate};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
    /// True only for a connection made directly from the same machine.
    pub peer_loopback: bool,
    /// The address at the other end of the connection, when the host knows it.
    pub peer_ip: Option<String>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
    }

    /// The request carries a header a proxy or tunnel adds to name the client.
    pub fn is_forwarded(&self) -> bool {
        ["X-Forwarded-For", "Cf-Connecting-Ip", "Forwarded"].iter().any(|h| self.header(h).is_some())
    }
}

/// An address as written in a forwarding header (`1.2.3.4`, `::1`,
/// `[::1]:443`, `1.2.3.4:80`), normalised; `None` if it is not one.
fn parse_ip(s: &str) -> Option<std::net::IpAddr> {
    let s = s.trim().trim_matches('"');
    s.parse::<std::net::IpAddr>().ok().or_else(|| s.parse::<std::net::SocketAddr>().ok().map(|a| a.ip()))
}

/// Who the client is: its address, and whether that address can be relied on
/// to tell one client from another (for the per-address login brake).
///
/// Only with `trust_proxy`, and only when the connection itself comes from
/// this machine (a tunnel connector or reverse proxy running here), is the
/// address taken from `Cf-Connecting-Ip`, else the first `X-Forwarded-For`
/// entry. Anyone else could write those headers, so otherwise it is the
/// connection's own address. That address is reliable only for a direct
/// connection from another machine: forwarding headers from a proxy that is
/// not trusted mean every client may share the proxy's address, and this
/// machine is not a stranger.
pub fn client_ip(req: &Request, trust_proxy: bool) -> (Option<String>, bool) {
    let forwarded = req.is_forwarded();
    if trust_proxy && req.peer_loopback && forwarded {
        let named = req
            .header("Cf-Connecting-Ip")
            .and_then(|v| parse_ip(&v))
            .or_else(|| req.header("X-Forwarded-For").and_then(|v| v.split(',').next().and_then(parse_ip)));
        return match named {
            Some(ip) => (Some(ip.to_string()), !ip.is_loopback()),
            None => (req.peer_ip.clone(), false),
        };
    }
    (req.peer_ip.clone(), !forwarded && !req.peer_loopback && req.peer_ip.is_some())
}

/// Headers every response carries unless the route set its own.
/// `Strict-Transport-Security` only when the server is reached over https.
pub fn security_headers(secure: bool) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = vec![
        ("X-Content-Type-Options".into(), "nosniff".into()),
        ("Referrer-Policy".into(), "strict-origin-when-cross-origin".into()),
        // documents set SAMEORIGIN: the UI shows them in a frame
        ("X-Frame-Options".into(), "DENY".into()),
    ];
    if secure {
        h.push(("Strict-Transport-Security".into(), "max-age=31536000".into()));
    }
    h
}

/// Adds `security_headers` that `headers` does not already have.
/// The built-in UI: `ui/index.html` beside the server when there is one (so
/// a change shows without a rebuild), else the copy built into the program.
pub fn ui_page() -> String {
    std::fs::read_to_string("ui/index.html").unwrap_or_else(|_| include_str!("../../../ui/index.html").to_string())
}

pub fn ui_build() -> String {
    static EMBEDDED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    match std::fs::read_to_string("ui/index.html") {
        Ok(page) => crate::pwa::build_tag(&page),
        Err(_) => EMBEDDED.get_or_init(|| crate::pwa::build_tag(include_str!("../../../ui/index.html"))).clone(),
    }
}

/// The current `logo` asset's bytes when it is a PNG.
fn logo_png(app: &App) -> Option<Vec<u8>> {
    let (v, bytes) = assets::download(app, "logo", None).ok()?;
    let b = match bytes {
        Some(b) => b,
        None => app.files.as_ref()?.read(&v.file_id).ok()?,
    };
    crate::pwa::png_size(&b).map(|_| b)
}

pub fn add_security_headers(headers: &mut Vec<(String, String)>, secure: bool) {
    for (k, v) in security_headers(secure) {
        if !headers.iter().any(|(h, _)| h.eq_ignore_ascii_case(&k)) {
            headers.push((k, v));
        }
    }
}

// If-None-Match uses weak comparison for GET (RFC 9110 §13.1.2).
// Scan quoted tags: commas inside an opaque tag are not list separators.
fn matches_etag(value: &str, etag: &str) -> bool {
    if value.trim() == "*" { return true; }
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in value.char_indices().chain(std::iter::once((value.len(), ','))) {
        if c == '"' { quoted = !quoted; }
        if c == ',' && !quoted {
            let tag = value[start..i].trim();
            if tag.strip_prefix("W/").unwrap_or(tag) == etag { return true; }
            start = i + 1;
        }
    }
    false
}

fn revalidate(req: &Request, out: &mut Response) {
    if req.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("If-None-Match")
        && out.headers.iter().any(|(h, tag)| h.eq_ignore_ascii_case("ETag") && matches_etag(v, tag))) {
        out.status = 304;
        out.body.clear();
        out.serve_file = None;
        out.serve_width = None;
    }
}

/// What anyone may read without signing in, and what stays as it is when it is read.
fn open_page(path: &str) -> bool {
    matches!(path, "/" | "/index.html" | "/healthz" | "/manifest.webmanifest" | "/sw.js" | "/app-icon.png") || asset(path).is_some()
}

/// The id a proxy in front gave this request (`X-Request-Id`), when it is safe to log and send back.
fn request_id(req: &Request) -> Option<String> {
    req.header("X-Request-Id").filter(|id| (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// Leaves one line in the log for an answer of 500 or more, so an error someone reports can be found again.
/// The line holds no record, name, search or message: only the kind of request, the status, the error's code and the proxy's request id.
fn trace_failure(req: &Request, out: &mut Response) {
    if out.status < 500 { return; }
    let code = serde_json::from_slice::<Value>(&out.body).ok().and_then(|v| v["error"]["code"].as_str().map(str::to_string)).unwrap_or_default();
    // Not a failure: the host fetches the file it lacks and runs the request again.
    if code == "fetch_needed" { return; }
    let part = match req.path.strip_prefix("/api/v1/") {
        Some(rest) => format!("/api/v1/{}", rest.split('/').next().unwrap_or_default()),
        None => format!("/{}", req.path.trim_start_matches('/').split('/').next().unwrap_or_default()),
    };
    let id = request_id(req);
    let safe = |text: &str| text.chars().filter(|c| c.is_ascii_alphanumeric() || "/_-.".contains(*c)).take(40).collect::<String>();
    crate::log_diagnostic(&format!(
        "request failed: {} {} answered {}{}{}",
        safe(&req.method), safe(&part), out.status,
        if code.is_empty() { String::new() } else { format!(" ({})", safe(&code)) },
        id.as_ref().map(|id| format!(", request {}", id)).unwrap_or_default(),
    ));
    if let Some(id) = id {
        out.headers.push(("X-Request-Id".into(), id));
    }
}

impl Server {
    /// `/api/v1/remote-access[/<action>]`: full status for admins, limited for other signed-in people;
    /// the sign-in and every change only when `can_change`.
    fn remote_access_route(&self, req: &Request, actor: &Actor, can_change: bool, text: &str) -> (u16, Value) {
        use crate::remote_access as ra;
        let fail = |(c, code, m): ra::Refusal| (c, json!({"error": {"code": code, "message": m, "field": null}}));
        let action = req.path.strip_prefix("/api/v1/remote-access").unwrap_or("").trim_start_matches('/');
        if action.is_empty() {
            return match req.method.as_str() {
                "GET" => ra::status(actor, can_change).map(|v| (200, v)).unwrap_or_else(fail),
                _ => (405, json!({"error": {"code": "method_not_allowed", "message": "GET the status; changes are POSTed to /api/v1/remote-access/<login|named|quick|off|token>", "field": null}})),
            };
        }
        if !ra::is_admin(actor) {
            return fail((403, "forbidden", "remote access is managed by admins only".into()));
        }
        if !can_change {
            return fail((403, "local_only", ra::LOCAL_ONLY.into()));
        }
        let Some(host) = self.remote_access.clone() else {
            return fail((404, "not_available", "this server has no tunnel of its own: how it is reached is set where it is hosted".into()));
        };
        if let Some(src) = host.overridden_by() {
            return fail((409, "set_at_start", format!("Remote access is set by {} when the server starts. Remove it there (and restart Basewright) to manage remote access here.", src)));
        }
        match (req.method.as_str(), action) {
            ("GET", "login") => (200, host.login_state()),
            ("POST", "login" | "named" | "quick" | "off" | "token") => {
                let body = if text.trim().is_empty() { json!({}) } else {
                    match serde_json::from_str::<Value>(text) {
                        Ok(v) if v.is_object() => v,
                        _ => return fail((400, "bad_request", "the body must be a JSON object".into())),
                    }
                };
                let out = host.change(action, &body, &actor.name);
                // the action only: a body may hold a tunnel token
                let what = match action {
                    "login" => "start Cloudflare sign-in".to_string(),
                    "named" => format!("set up named tunnel for {}", body["hostname"].as_str().unwrap_or("").chars().take(253).collect::<String>()),
                    "token" => "use a pasted tunnel token".to_string(),
                    "quick" => "turn on a quick tunnel".to_string(),
                    _ => "turn off".to_string(),
                };
                crate::audit(&self.app.db, "_remote_access", action, &format!("remote access: {}{}", what, if out.is_ok() { "" } else { " (refused)" }));
                out.map(|v| (200, v)).unwrap_or_else(fail)
            }
            _ => fail((404, "not_found", "no such remote-access action (login, named, quick, off, token)".into())),
        }
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// A file the caller may download whose bytes the host must add as the
    /// body (see `files::FileStore`); `None` for every other response.
    pub serve_file: Option<String>,
    /// With `serve_file`: serve that public image scaled to this width
    /// instead (`media::variant_key`, else `media::resize` and keep it).
    pub serve_width: Option<u32>,
}

pub struct Server {
    pub app: App,
    pub links: Option<users::links::Settings>,
    pub public_url: String,
    /// Dev mode: direct requests from this machine need no sign-in.
    pub dev: bool,
    pub dev_errors: Vec<String>,
    /// Needed to create the first admin from anywhere but this machine.
    pub setup_code: String,
    pub setup_code_file: Option<String>,
    /// The database, not a file, says which contract is live (PostgreSQL, Workers).
    pub follow_database: bool,
    /// The host can stream authorized attachments itself using Response::serve_file.
    pub defer_attachments: bool,
    /// A tunnel connector or reverse proxy on this machine names the client
    /// in its headers (see `client_ip`). Off unless asked for.
    pub trust_proxy: bool,
    /// Backups stored and scheduled by the native host.
    pub backups: Option<std::sync::Arc<dyn crate::backups::Host>>,
    /// Calendar push settings, sign-in and provider calls on the native host.
    pub calendars: Option<std::sync::Arc<dyn crate::calendars::service::Desk>>,
    pub performance: Option<std::sync::Arc<dyn crate::performance::Host>>,
    /// Connector settings, status and sync, kept and run by the native host.
    pub connectors: Option<std::sync::Arc<dyn crate::connectors::service::Host>>,
    /// Digital employees: the host's model providers and runner (agents.rs).
    pub agents: Option<std::sync::Arc<dyn crate::agents::Host>>,
    /// Remote access (a tunnel run beside the server), when the host has it.
    pub remote_access: Option<std::sync::Arc<dyn crate::remote_access::Host>>,
    /// What was noticed about a sign-in gate in front (memory only); share one
    /// between the threads of a server so every answer tells the same.
    pub gate: std::sync::Arc<crate::remote_access::Gate>,
    loaded_version: i64,
    /// How often screens check for changes without a stream, in seconds.
    pub poll_seconds: Option<u8>,
    /// What the host calls this app until it has a title of its own (`BASEWRIGHT_APP_TITLE`).
    pub app_title: Option<String>,
    live_contract: live::Contract,
}

type AcceptStream<'a> = &'a mut dyn FnMut(live::Subscription) -> Result<(), ApiErr>;

impl Server {
    /// Whether this server is set up to be reached from other machines: its
    /// public address is not this machine. (A tunnel with --trust-proxy always
    /// sends forwarding headers, which `local` already refuses.)
    fn exposed(&self) -> bool {
        let Ok(u) = url::Url::parse(self.public_url.trim()) else { return false };
        let host = match (u.host_str(), u.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_string(),
            _ => return false,
        };
        !oauth::is_loopback_host(&host)
    }

    pub fn new(app: App, public_url: &str, dev: bool, follow_database: bool) -> Server {
        let loaded_version = changes::current_version(&app.db);
        Server { app, links: None, public_url: public_url.to_string(), dev, dev_errors: vec![], setup_code: users::setup_code(), setup_code_file: None, follow_database, defer_attachments: false, trust_proxy: false, remote_access: None, gate: Default::default(), backups: None, calendars: None, performance: None, connectors: None, agents: None, loaded_version, poll_seconds: None, app_title: None, live_contract: Default::default() }
    }

    /// The server's public base URL: explicit --public-url, else what the proxy/tunnel reports.
    fn base_url(&self, req: &Request) -> String {
        if !self.public_url.is_empty() {
            self.public_url.trim_end_matches('/').to_string()
        } else {
            let proto = req.header("X-Forwarded-Proto").filter(|p| p == "https" || p == "http").unwrap_or_else(|| "http".to_string());
            format!("{}://{}", proto, req.header("Host").unwrap_or_default())
        }
    }

    pub fn handle(&mut self, req: &Request) -> Response {
        self.handle_request(req, None, None, None)
    }

    /// A native host has already parsed this MCP message for the write queue.
    pub fn handle_with_mcp(&mut self, req: &Request, message: &Value) -> Response {
        self.handle_request(req, None, Some(message), None)
    }

    /// A host can serialize the schema refresh and proposal writes within a change request.
    pub fn handle_with_write_gate(&mut self, req: &Request, message: Option<&Value>, write_gate: WriteGate<'_>) -> Response {
        self.handle_request(req, None, message, Some(write_gate))
    }

    /// A native host can accept the authenticated stream and supply the transport.
    pub fn handle_with_live(&mut self, req: &Request, accept: AcceptStream<'_>) -> Response {
        self.handle_request(req, Some(accept), None, None)
    }

    fn handle_request(&mut self, req: &Request, accept: Option<AcceptStream<'_>>, message: Option<&Value>, write_gate: Option<WriteGate<'_>>) -> Response {
        // Uptime monitors and link checks ask with HEAD, and a 404 tells them that the app is down.
        // They get what GET answers; both hosts leave the content out. Other addresses keep to GET:
        // reading a sign-in link, for example, uses it up.
        if req.method == "HEAD" && open_page(&req.path) {
            let get = Request {
                method: "GET".into(), path: req.path.clone(), query: req.query.clone(), body: vec![], headers: req.headers.clone(),
                peer_loopback: req.peer_loopback, peer_ip: req.peer_ip.clone(),
            };
            return self.handle_request(&get, accept, message, write_gate);
        }
        crate::agents::clear_current();
        if let Some(response) = crate::agents::training::http(req) { return response; }
        let (ip, reliable) = client_ip(req, self.trust_proxy);
        crate::set_client_ip(ip, reliable);
        crate::remote_access::set_host(self.remote_access.clone());
        crate::remote_access::set_gate(Some(self.gate.clone()));
        crate::backups::set_host(self.backups.clone());
        crate::performance::set_host(self.performance.clone());
        crate::connectors::service::set_host(self.connectors.clone());
        crate::agents::set_host(self.agents.clone());
        crate::calendars::service::set_host(self.calendars.clone());
        let mut out = self.answer(req, accept, message, write_gate);
        let meta = req.path == "/api/v1/meta";
        if req.path.starts_with("/api/v1/") {
            // Also covers errors and early authentication responses.
            if meta && req.method == "GET" && out.status == 200 {
                out.headers.push(("Cache-Control".into(), "private, no-cache".into()));
                out.headers.push(("Vary".into(), "Cookie, Authorization".into()));
                revalidate(req, &mut out);
            } else {
                let resource = req.path["/api/v1/".len()..].split('/').next().unwrap_or_default();
                let no_transform = crate::path_decode(resource) == "documents";
                if let Some((_, value)) = out.headers.iter_mut().find(|(k, v)| k.eq_ignore_ascii_case("Cache-Control") && v.split(',').any(|d| d.trim() == "no-store")) {
                    if no_transform {
                        value.push_str(", no-transform");
                    }
                } else {
                    out.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("Cache-Control"));
                    out.headers.push(("Cache-Control".into(), if no_transform { "no-store, no-transform" } else { "no-store" }.into()));
                }
            }
        } else if req.method == "GET" && out.status == 200
            && (matches!(req.path.as_str(), "/" | "/index.html" | "/connect/callback" | "/manifest.webmanifest" | "/app-icon.png") || asset(&req.path).is_some()) {
            let tag = format!("\"{}\"", crate::auth::hex(&Sha256::digest(&out.body)));
            // Cloudflare can take the ETag off an HTML page. The service worker reads this one then and sends it back
            // as If-None-Match, so an unchanged page isn't loaded again at every opening.
            if matches!(req.path.as_str(), "/" | "/index.html") {
                out.headers.push(("X-Page-Tag".into(), tag.clone()));
            }
            out.headers.push(("ETag".into(), tag));
            revalidate(req, &mut out);
        }
        // threads are reused: nothing after this request is done for its client
        crate::set_client_ip(None, false);
        crate::remote_access::set_host(None);
        crate::remote_access::set_gate(None);
        crate::backups::set_host(None);
        crate::performance::set_host(None);
        crate::connectors::service::set_host(None);
        crate::agents::set_host(None);
        crate::agents::clear_current();
        crate::calendars::service::set_host(None);
        add_security_headers(&mut out.headers, self.base_url(req).starts_with("https://"));
        trace_failure(req, &mut out);
        out
    }

    /// Loads the contract the database says is live, if it is not the one loaded.
    pub fn follow_contract(&mut self) {
        self.follow_contract_with_write_gate(None);
    }

    fn follow_contract_with_write_gate(&mut self, write_gate: Option<WriteGate<'_>>) {
        let mut live = changes::current_version(&self.app.db);
        while live != self.loaded_version {
            if let Some((contract, yaml)) = changes::current_yaml(&self.app.db).and_then(|yaml| {
                changes::parse_and_check(&yaml).ok().map(|contract| (contract, yaml))
            }) {
                let _writing = write_gate.map(|lock| lock());
                if write_gate.is_some() {
                    // An approval may have changed the live version while this worker waited.
                    let current = changes::current_version(&self.app.db);
                    if current != live {
                        live = current;
                        continue;
                    }
                }
                let _ = ensure_tables(&self.app.db, &contract);
                if !self.app.contract_path.is_empty() {
                    let _ = std::fs::write(&self.app.contract_path, &yaml);
                }
                self.app.contract = contract;
            }
            self.loaded_version = live;
        }
    }

    /// Runs the automation runs that are due, on the live contract: a slice of
    /// at most `max_runs` runs or about `budget_ms` (see `automations::run_due`).
    pub fn run_automations(&mut self, max_runs: usize, budget_ms: u64) -> crate::automations::Slice {
        if self.follow_database && !self.dev {
            self.follow_contract();
        }
        crate::automations::run_due(&self.app, max_runs, budget_ms)
    }

    fn answer(&mut self, req: &Request, accept: Option<AcceptStream<'_>>, message: Option<&Value>, write_gate: Option<WriteGate<'_>>) -> Response {
        crate::set_clock(&self.app.contract);
        let bearer = req.header("Authorization").and_then(|value| {
            let (scheme, secret) = value.split_once(' ')?;
            scheme.eq_ignore_ascii_case("Bearer").then(|| secret.trim().to_string())
        });
        let host_hdr = req.header("Host").unwrap_or_default();
        let origin = req.header("Origin");
        let cookie_header = req.header("Cookie").unwrap_or_default();
        let cookies = users::session_cookies(&cookie_header);
        let cookie = cookies[0].or(cookies[1]);
        // "This machine" = a direct loopback connection, not one relayed by a tunnel or proxy.
        // Never from the resolved client address: with --trust-proxy a header
        // could otherwise claim 127.0.0.1 and skip sign-in or the setup code.
        let local = req.peer_loopback && !req.is_forwarded() && oauth::is_loopback_host(&host_hdr);
        // A same-machine reverse proxy (nginx `proxy_pass http://127.0.0.1:PORT`,
        // `ssh -L`, a TCP forwarder) also looks like this machine. When the server
        // is set up to be reached from elsewhere (a public address),
        // the setup code and dev sign-in never rely on looking local.
        let trusted_local = local && !self.exposed();
        let base = self.base_url(req);
        crate::uploadlink::set_base(&base);
        crate::first_app::set_host_title(self.app_title.as_deref());
        let screen_report = req.method == "POST" && req.path == crate::performance::SCREENS_PATH;
        // PostgreSQL may be shared by several instances, or changed by another
        // process: follow the contract the database says is live.
        if self.follow_database && !self.dev && !screen_report && !matches!(req.path.as_str(), "/api/v1/live" | live::STREAM_PATH) {
            self.follow_contract_with_write_gate(write_gate);
        }
        let secure = base.starts_with("https://");
        if (req.method == "GET" && matches!(req.path.as_str(), "/auth/start" | "/auth/link"))
            || (req.method == "POST" && matches!(req.path.as_str(), "/api/v1/auth/link/end" | "/api/v1/auth/link/usage" | "/api/v1/auth/link/limits" | "/api/v1/auth/link/pause")) {
            if let Some(settings) = &self.links {
                return users::links::answer(self, settings, req);
            }
            return Response {
                status: 404, content_type: "application/json".into(),
                headers: vec![("Cache-Control".into(), "no-store".into()), ("Referrer-Policy".into(), "no-referrer".into())],
                body: err_json("not_found", "no such route").into_bytes(),
                serve_file: None, serve_width: None,
            };
        }
        let session_actor = cookie.and_then(|c| users::session(&self.app.db, c));
        // before any refusal, so every request through the tunnel counts (presence of headers only)
        self.gate.note(&req.path, &req.headers, req.is_forwarded(), session_actor.is_some());
        let app_title = crate::first_app::title(&self.app.contract).unwrap_or_else(|| "Basewright".into());

        let mut headers: Vec<(String, String)> = vec![];
        let json_out = |c: u16, v: Value| (c, "application/json", v.to_string().into_bytes());
        let accounts_unreadable = || json_out(503, json!({"error": {"code": "unavailable", "message": "The app can't read its database right now. Try again in a minute.", "field": null}}));
        let external_mcp = req.path == channels::MCP_PATH;
        let exchange = req.path == channels::TOKEN_PATH;
        let channel_admin = req.path.strip_prefix(channels::ADMIN_PATH)
            .filter(|suffix| suffix.is_empty() || suffix.starts_with('/'));
        let external_post = req.method == "POST" && (external_mcp || exchange);
        let protected = external_mcp || req.path == "/mcp" || req.path.starts_with("/api/") || req.path.starts_with("/oauth/");
        // A browser on another site must not drive this server (CSRF / DNS rebinding).
        // `Origin: null` is what a sandboxed iframe or a data: page on any site
        // sends, so it counts as another site. Sec-Fetch-Site covers browsers
        // that leave Origin out of a write; a link followed from elsewhere stays fine.
        let cross_site = origin.as_deref().map(|o| o == "null" || o.split("://").nth(1).unwrap_or("") != host_hdr).unwrap_or(false)
            || (req.method != "GET" && req.method != "HEAD" && req.header("Sec-Fetch-Site").map(|s| s.eq_ignore_ascii_case("cross-site")).unwrap_or(false));

        // Only an upload may carry bytes; everything else is JSON or a form, so text.
        let utf8 = std::str::from_utf8(&req.body).ok();
        let text = utf8.unwrap_or("");
        let is_asset_upload = req.method == "PUT" && req.path.starts_with("/api/v1/assets/");
        let is_link_upload = (req.method == "PUT" || req.method == "POST") && req.path.len() > crate::uploadlink::PATH.len() && req.path.starts_with(crate::uploadlink::PATH);
        let import_file = crate::app_file::file_id(&req.method, &req.path);
        let is_upload = import_file.is_some() || (req.method == "POST" && req.path == "/api/v1/files") || is_asset_upload || is_link_upload;
        let mut dyn_ctype: Option<String> = None;
        let mut serve_file: Option<String> = None;
        let mut serve_width: Option<u32> = None;
        let api_result = |result: Result<(u16, Value), ApiErr>| match result {
            Ok((c, v)) => json_out(c, v),
            Err((c, code, message, field)) => json_out(c, json!({"error": {"code": code, "message": message, "field": field}})),
        };
        let (code, ctype, out): (u16, &str, Vec<u8>) = if bearer.as_deref().is_some_and(channels::credential) && !external_post {
            json_out(401, json!({"error": {"code": "unauthorized", "message": "credential is restricted to its external endpoint"}}))
        } else if utf8.is_none() && !is_upload && !screen_report {
            json_out(400, json!({"error": {"code": "bad_request", "message": "the request body must be UTF-8 text (JSON or a form)", "field": null}}))
        } else if req.method == "GET" && (req.path == "/" || req.path == "/index.html" || req.path == "/connect/callback") {
            // May be stored, but must be revalidated before reuse by the HTTP cache.
            headers.push(("Cache-Control".into(), "no-cache".into()));
            let page = crate::pwa::page(&ui_page());
            headers.push(("Content-Security-Policy".into(), crate::pwa::content_policy(&page)));
            (200, "text/html; charset=utf-8", page.into_bytes())
        } else if req.method == "GET" && req.path == "/manifest.webmanifest" {
            // the installed app: its name, colour and icons, and nothing else (pwa.rs)
            let logo = logo_png(&self.app).as_deref().and_then(crate::pwa::logo_icon_size);
            headers.push(("Cache-Control".into(), "no-cache".into()));
            (200, "application/manifest+json", crate::pwa::manifest(&self.app.contract, logo).to_string().into_bytes())
        } else if req.method == "GET" && req.path == "/sw.js" {
            headers.push(("Cache-Control".into(), "no-store".into()));
            headers.push(("Service-Worker-Allowed".into(), "/".into()));
            (200, "text/javascript; charset=utf-8", crate::pwa::service_worker(&ui_page()).into_bytes())
        } else if req.method == "GET" && req.path == "/app-icon.png" {
            // the `logo` asset as the installed app's icon, only when it suits one (a square PNG)
            match logo_png(&self.app).filter(|b| crate::pwa::logo_icon_size(b).is_some()) {
                Some(b) => {
                    headers.push(("Cache-Control".into(), "public, max-age=86400".into()));
                    (200, "image/png", b)
                }
                None => (404, "application/json", err_json("not_found", "this app has no square PNG logo; the manifest uses Basewright's icon").into_bytes()),
            }
        } else if let (true, Some((ct, bytes))) = (req.method == "GET", asset(&req.path)) {
            headers.push(("Cache-Control".into(), "public, max-age=86400".into()));
            (200, ct, bytes.to_vec())
        } else if req.method == "GET" && req.path.starts_with("/media/") {
            // images in `public` file fields: no sign-in, cached, never a page or a script
            let id = &req.path["/media/".len()..];
            let found = files::public_row(&self.app, id).and_then(|f| {
                // `?w=`: one of the widths the field lists (`sizes:`); GIF and AVIF are served as uploaded
                let width = match crate::media::requested_width(&req.query) {
                    None => None,
                    Some(w) => {
                        let sizes = crate::media::sizes_for(&self.app, &f);
                        match w.ok().filter(|w| sizes.contains(w)) {
                            Some(w) => Some(w).filter(|_| crate::media::RESIZABLE.contains(&f.mime.as_str())),
                            None if sizes.is_empty() => return Err((400, "bad_size", "this image is served only as uploaded: its field lists no `sizes`".to_string(), None)),
                            None => return Err((400, "bad_size", format!("`w` must be one of the widths this image comes in: {}", sizes.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(", ")), None)),
                        }
                    }
                };
                if self.defer_attachments {
                    serve_width = width;
                    Ok((f, None))
                } else {
                    let store = self.app.files.as_ref().ok_or((404, "not_found", "no file store".to_string(), None))?;
                    let bytes = match width {
                        Some(w) => Some(crate::media::cached(store.as_ref(), &f.id, &f.mime, w).map_err(|e| (500, "file_store_error", format!("could not read the file: {}", e), None))?),
                        None => store.get(&f.id).map_err(|e| (500, "file_store_error", format!("could not read the file: {}", e), None))?,
                    };
                    Ok((f, bytes))
                }
            });
            match found {
                Ok((f, bytes)) => {
                    headers.push(("Cache-Control".into(), "public, max-age=3600".into()));
                    headers.push(("X-Content-Type-Options".into(), "nosniff".into()));
                    headers.push(("Content-Security-Policy".into(), "default-src 'none'; sandbox".into()));
                    headers.push(("Content-Disposition".into(), files::disposition(&f.name).replacen("attachment", "inline", 1)));
                    dyn_ctype = Some(f.mime.clone());
                    if bytes.is_none() {
                        serve_file = Some(f.id.clone());
                    }
                    (200, "application/octet-stream", bytes.unwrap_or_default())
                }
                Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
            }
        } else if let (true, Some(form)) = (req.method == "POST" || req.method == "OPTIONS", crate::forms::name_of(&self.app.contract, &req.path)) {
            // public forms: no key, no sign-in; CORS only for the form's listed origins
            let contract = &self.app.contract;
            headers.extend(crate::forms::cors(contract, form, origin.as_deref()));
            headers.push(("Cache-Control".into(), "no-store".into()));
            if !crate::forms::origin_allowed(contract, form, origin.as_deref()) {
                json_out(403, json!({"error": {"code": "cross_site", "message": "this form does not take entries from that site", "field": null}}))
            } else if req.method == "OPTIONS" {
                (204, "text/plain", vec![])
            } else {
                let verified = req.header(crate::forms::VERIFIED_HEADER).as_deref() == Some(form);
                let ip = crate::client_ip();
                let (c, v) = crate::forms::submit(&self.app.db, contract, form, &req.body, &req.header("Content-Type").unwrap_or_default(), ip.as_deref(), verified);
                json_out(c, v)
            }
        } else if req.method == "GET" && req.path == "/healthz" {
            // for load balancers and container platforms; says nothing about the data
            let ok = self.app.db.query_row("SELECT 1", params![], |_| Ok(())).is_ok();
            json_out(if ok { 200 } else { 503 }, json!({"ok": ok, "version": env!("CARGO_PKG_VERSION")}))
        } else if protected && cross_site && req.method != "GET" {
            json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}}))
        } else if exchange && req.method == "POST" {
            api_result(channels::exchange(&self.app, bearer.as_deref(), text))
        } else if let Some(path) = channel_admin {
            let result = (|| {
                let actor = session_actor.as_ref().filter(|_| bearer.is_none())
                    .ok_or((403, "forbidden", "channel management requires an admin browser session".into(), None))?;
                set_ctx(&actor.name, "ui");
                let names: Vec<_> = path.trim_matches('/').split('/').filter(|s| !s.is_empty()).map(crate::path_decode).collect();
                let names: Vec<_> = names.iter().map(String::as_str).collect();
                channels::manage(&self.app, actor, &req.method, &names, text)
            })();
            api_result(result)
        } else if req.method == "GET" && req.path == "/api/v1/auth/state" {
            if let Ok(claimed) = users::claimed(&self.app.db) {
                let mut state = json!({"claimed": claimed, "setup_code_required": !trusted_local, "signed_in": session_actor.is_some(), "dev": self.dev && trusted_local});
                if let Some(s) = &self.links {
                    state["link"] = json!({"title":s.title});
                    if let Some(home) = &s.home {
                        state["link"]["home"] = json!(home);
                    }
                }
                json_out(200, state)
            } else {
                accounts_unreadable()
            }
        } else if req.method == "GET" && req.path == "/api/v1/dev/status" {
            json_out(200, json!({"dev": self.dev, "contract_version": changes::current_version(&self.app.db), "contract_ok": self.dev_errors.is_empty(), "contract_errors": self.dev_errors}))
        } else if req.method == "POST" && req.path == "/api/v1/auth/setup" {
            let b = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            let claimed = users::claimed(&self.app.db);
            if claimed.is_err() {
                accounts_unreadable()
            } else if matches!(claimed, Ok(true)) {
                json_out(409, json!({"error": {"code": "already_claimed", "message": "this server already has an admin; sign in instead", "field": null}}))
            } else if let Some(refused) = (!trusted_local).then(|| users::check_setup_code(&self.app.throttle, &self.setup_code, b["setup_code"].as_str(), crate::throttle_ip().as_deref()).err()).flatten() {
                match refused {
                    Some(secs) => {
                        headers.push(("Retry-After".into(), secs.to_string()));
                        json_out(429, json!({"error": {"code": "too_many_attempts", "message": format!("Too many wrong setup codes. Try again in {} minutes.", (secs + 59) / 60), "field": "setup_code"}}))
                    }
                    None => json_out(403, json!({"error": {"code": "setup_code_required", "field": "setup_code",
                        "message": "Enter the setup code shown in the Basewright server console. It is needed when creating the admin account from another machine."}})),
                }
            } else {
                match users::create_first_admin(&self.app.db, &name, b["password"].as_str().unwrap_or("")).and_then(|_| users::start_session(&self.app.db, &name)) {
                    Ok(tok) => {
                        set_ctx(&name, "ui");
                        audit(&self.app.db, "_user", &name, "create first admin");
                        if let Some(f) = &self.setup_code_file {
                            let _ = std::fs::remove_file(f);
                        }
                        headers.push(("Set-Cookie".into(), users::set_cookie(&tok, secure)));
                        json_out(201, json!({"name": name, "role": "owner"}))
                    }
                    Err(e) => json_out(422, json!({"error": {"code": "invalid_user", "message": e, "field": null}})),
                }
            }
        } else if req.method == "POST" && req.path == "/api/v1/auth/login" {
            let b = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            match users::sign_in(&self.app.db, &mut self.app.throttle, &name, b["password"].as_str().unwrap_or(""), "ui") {
                users::Login::Ok(a) => match users::start_session(&self.app.db, &a.name) {
                    Ok(tok) => {
                        headers.push(("Set-Cookie".into(), users::set_cookie(&tok, secure)));
                        json_out(200, json!({"name": a.name, "role": a.scope.as_str()}))
                    }
                    Err(e) => json_out(500, json!({"error": {"code": "server_error", "message": e, "field": null}})),
                },
                users::Login::Wrong => json_out(401, json!({"error": {"code": "wrong_credentials", "message": "That user name and password were not accepted.", "field": null}})),
                users::Login::Locked(secs) => json_out(429, json!({"error": {"code": "locked", "message": format!("Too many wrong attempts. Try again in {} seconds.", secs), "field": null}})),
            }
        } else if req.method == "POST" && req.path == "/api/v1/auth/logout" {
            for token in cookies.into_iter().flatten() {
                users::end_session(&self.app.db, token);
            }
            headers.extend(users::clear_cookies().map(|value| ("Set-Cookie".into(), value)));
            json_out(200, json!({"signed_out": true}))
        } else if req.method == "GET" && (req.path == "/.well-known/oauth-protected-resource" || req.path == "/.well-known/oauth-protected-resource/mcp") {
            json_out(200, oauth::resource_metadata(&base))
        } else if req.method == "GET" && (req.path == "/.well-known/oauth-authorization-server" || req.path == "/.well-known/oauth-authorization-server/mcp") {
            json_out(200, oauth::server_metadata(&base))
        } else if req.method == "POST" && req.path == "/oauth/register" {
            let (c, v) = oauth::register(&self.app.db, text, crate::throttle_ip().as_deref());
            json_out(c, v)
        } else if req.method == "POST" && req.path == "/oauth/token" {
            headers.push(("Cache-Control".into(), "no-store".into()));
            let (c, v) = oauth::token(&self.app.db, &oauth::parse_form(text));
            json_out(c, v)
        } else if req.path == "/oauth/authorize" && (req.method == "GET" || req.method == "POST") {
            headers.push(("Cache-Control".into(), "no-store".into()));
            headers.push(("X-Frame-Options".into(), "DENY".into()));
            headers.push(("Content-Security-Policy".into(), "frame-ancestors 'none'".into()));
            // Not `no-referrer`: under it a browser sends `Origin: null` with the page's
            // own form, and the cross-site check refuses that. `same-origin` still
            // sends nothing to other sites, including the client the code goes to.
            headers.push(("Referrer-Policy".into(), "same-origin".into()));
            if req.method == "GET" {
                let (c, html) = oauth::page_with_link(&self.app.db, &app_title, crate::first_app::empty(&self.app.contract), &oauth::parse_form(&req.query), None, session_actor.as_ref(), self.links.as_ref().map(|s| (s, req.query.as_str())));
                (c, "text/html; charset=utf-8", html.into_bytes())
            } else if cross_site {
                (403, "text/html; charset=utf-8", b"cross-site request refused".to_vec())
            } else {
                match oauth::submit_with_link(&self.app.db, &mut self.app.throttle, &app_title, crate::first_app::empty(&self.app.contract), &oauth::parse_form(text), session_actor.as_ref(), self.links.as_ref().map(|s| (s, req.query.as_str()))) {
                    Ok(location) => {
                        headers.push(("Location".into(), location));
                        (302, "text/html; charset=utf-8", Vec::new())
                    }
                    Err((c, html)) => (c, "text/html; charset=utf-8", html.into_bytes()),
                }
            }
        } else if is_link_upload {
            // a one-time upload link (uploadlink.rs): the token in the path is the permission, not a sign-in
            headers.push(("Cache-Control".into(), "no-store".into()));
            if cross_site {
                json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}}))
            } else {
                match crate::uploadlink::take(&self.app, &req.path[crate::uploadlink::PATH.len()..], &req.header("Content-Type").unwrap_or_default(), &req.body) {
                    Ok(v) => json_out(201, v),
                    Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                }
            }
        } else if external_mcp || req.path == "/mcp" || req.path.starts_with("/api/") {
            let mut external_tools = None;
            // The external endpoint accepts only subject tokens. Elsewhere a bearer wins over the browser session.
            let actor = if external_mcp {
                headers.push(("Cache-Control".into(), "no-store".into()));
                channels::authenticate(&self.app, bearer.as_deref()).map(|(actor, tools)| {
                    external_tools = Some(tools);
                    actor
                }).map_err(|_| ())
            } else {
                match bearer.as_deref() {
                    Some(b) => auth::bearer_actor(&self.app.db, b).ok_or(()),
                    None if self.dev && trusted_local && session_actor.is_none() && !screen_report => Ok(auth::dev_actor()),
                    None => session_actor.clone().ok_or(()),
                }
            };
            // a website's read with a draft preview token is answered as the person who made the link (preview.rs)
            // (only that record and what is part of it; everything else with the key's own access)
            let preview_token = req.header(crate::preview::HEADER);
            let preview_grant = match (&actor, preview_token.as_deref()) {
                (Ok(a), Some(t)) => crate::preview::reader(&self.app.db, &self.app.contract, a, &req.method, &req.path, t),
                _ => None,
            };
            match actor {
                _ if cross_site => json_out(403, json!({"error": {"code": "cross_site", "message": "requests from other web origins are refused", "field": null}})),
                Err(()) if external_mcp => {
                    headers.push(("WWW-Authenticate".into(), "Bearer realm=\"basewright-external\"".into()));
                    (401, "application/json", err_json("unauthorized", "an active subject token is required").into_bytes())
                }
                Err(()) => {
                    // RFC 9728: tell MCP clients where to start the OAuth flow
                    headers.push(("WWW-Authenticate".into(), format!("Bearer realm=\"basewright\", resource_metadata=\"{}/.well-known/oauth-protected-resource\"", base)));
                    (401, "application/json", err_json("unauthorized", "sign in, or send `Authorization: Bearer <key or token>`").into_bytes())
                }
                Ok(_) if screen_report => {
                    let result: Result<(), ApiErr> = (|| {
                        if bearer.is_some() {
                            return Err((403, "forbidden", "screen timings require a browser session".into(), None));
                        }
                        let contract = if self.follow_database && !self.dev {
                            self.live_contract.get(&self.app.db).map_err(crate::dberr)?.1
                        } else {
                            &self.app.contract
                        };
                        crate::performance::record_screens(&req.body, contract)
                    })();
                    match result {
                        Ok(()) => (204, "application/json", Vec::new()),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if matches!(req.path.as_str(), "/api/v1/live" | live::STREAM_PATH) => {
                    let stream = req.path == live::STREAM_PATH;
                    let allow = if stream { "GET, HEAD" } else { "GET" };
                    if req.method != "GET" && !(stream && req.method == "HEAD") {
                        headers.push(("Allow".into(), allow.into()));
                        json_out(405, json!({"error": {"code": "method_not_allowed", "message": format!("use {allow}"), "field": null}}))
                    } else {
                        let result = (|| {
                            crate::need(&actor, Scope::Use)?;
                            let since = live::since(&req.query)?;
                            if stream {
                                let Some(accept) = accept else {
                                    return Err((501, "stream_not_supported", "use GET /api/v1/live on this server".into(), None));
                                };
                                if req.method == "GET" {
                                    let credentials = match bearer {
                                        Some(token) => live::Credentials::bearer(&token),
                                        None if session_actor.is_some() => live::Credentials::session(cookie.unwrap()),
                                        None => live::Credentials::Dev,
                                    };
                                    accept(live::Subscription { actor, credentials, poll_seconds: self.poll_seconds, since: req.header("Last-Event-ID").or(since) })?;
                                }
                                headers.push(("Cache-Control".into(), "no-store, no-transform".into()));
                                headers.push(("X-Accel-Buffering".into(), "no".into()));
                                Ok((200, "text/event-stream", vec![]))
                            } else {
                                let db = &self.app.db;
                                let data = db.read_snapshot(|| {
                                    let (version, contract) = self.live_contract.get(db)?;
                                    let delta = live::delta(db, since.as_deref())?;
                                    let unread = crate::push::unread_count(db, &actor)?;
                                    let mut data = delta.answer(delta.visible_types(contract, &actor), unread, version, &ui_build(), self.poll_seconds);
                                    if accept.is_none() { data["stream"] = json!(false); }
                                    let runs = live::agent_runs(db, contract, &actor)?;
                                    if runs.as_array().is_some_and(|runs| !runs.is_empty()) {
                                        data["agent_runs"] = runs;
                                    }
                                    Ok(data)
                                }).map_err(crate::dberr)?.map_err(crate::dberr)?;
                                Ok(json_out(200, data))
                            }
                        })();
                        result.unwrap_or_else(|(c, code, message, field)| json_out(c, json!({"error": {"code": code, "message": message, "field": field}})))
                    }
                }
                Ok(actor) if external_mcp || req.path == "/mcp" => {
                    set_ctx(&actor.name, "mcp");
                    if req.method != "POST" {
                        headers.push(("Allow".into(), "POST".into()));
                        (405, "application/json", err_json("method_not_allowed", "this MCP endpoint is stateless: POST JSON-RPC messages only").into_bytes())
                    } else {
                        let parsed;
                        let message = match message {
                            Some(message) => Some(message),
                            None => { parsed = serde_json::from_str::<Value>(text).ok(); parsed.as_ref() }
                        };
                        match message {
                            Some(msg) if msg.is_object() => {
                                let (status, response) = mcp::handle_message(
                                    &mut self.app, &actor, msg, Some(&req.headers), external_tools.as_deref(), write_gate,
                                );
                                match response {
                                    Some(resp) => json_out(status, resp),
                                    None => (status, "application/json", Vec::new()),
                                }
                            }
                            _ => json_out(400, json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "expected one JSON-RPC message object"}})),
                        }
                    }
                }
                Ok(actor) if req.path == "/api/v1/remote-access" || req.path.starts_with("/api/v1/remote-access/") => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    // Changes only from an admin's own UI session over a direct connection
                    // from this machine (`local` already refuses anything relayed by a
                    // tunnel or proxy, whatever its headers say), never with a bearer
                    // credential (API key or OAuth token), never in dev mode.
                    let can_change = local && bearer.is_none() && !actor.key && actor.scope == Scope::Owner && session_actor.is_some() && !self.dev;
                    let (c, v) = self.remote_access_route(req, &actor, can_change, text);
                    headers.push(("Cache-Control".into(), "no-store".into()));
                    json_out(c, v)
                }
                Ok(actor) if req.method == "GET" && req.path == "/api/v1/preview" => {
                    // the website checks a preview link's token before it turns on its draft mode
                    headers.push(("Cache-Control".into(), "no-store".into()));
                    match preview_token.as_deref().and_then(|t| crate::preview::find(&self.app.db, t)) {
                        Some((entity, id, _, expires)) if crate::need(&actor, Scope::Use).is_ok() => json_out(200, json!({"entity": entity, "id": id, "expires_at": crate::iso(expires)})),
                        _ => json_out(404, json!({"error": {"code": "not_found", "message": "this preview link has expired or does not exist", "field": null}})),
                    }
                }
                Ok(actor) if req.method == "GET" && req.path == "/api/v1/openapi.json" => json_out(200, openapi::build(&access::contract_for(&self.app.contract, &actor), &base, changes::current_version(&self.app.db))),
                Ok(actor) if is_asset_upload => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let name = req.path["/api/v1/assets/".len()..].to_string();
                    let file_name = pct(&req.header("X-Filename").unwrap_or_default().replace('+', "%2B"));
                    match assets::upload(&self.app, &actor, &name, &file_name, &req.body) {
                        Ok(v) => json_out(201, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if req.method == "GET" && req.path.starts_with("/api/v1/assets/") && !req.path["/api/v1/assets/".len()..].contains('/') => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let name = &req.path["/api/v1/assets/".len()..];
                    let v = req.query.split('&').find_map(|p| p.strip_prefix("v=")).map(|v| v.parse::<i64>().map_err(|_| ()));
                    let res = match v {
                        Some(Err(())) => Err((400, "bad_request", "v must be a version number".to_string(), Some("v".to_string()))),
                        other => assets::download(&self.app, name, other.and_then(|x| x.ok())),
                    };
                    match res {
                        Ok((ver, bytes)) => {
                            let ext = ver.mime.rsplit('/').next().unwrap_or("bin").replace("jpeg", "jpg");
                            headers.push(("Content-Disposition".into(), files::disposition(&format!("{}-v{}.{}", ver.name, ver.version, ext))));
                            headers.push(("X-Content-Type-Options".into(), "nosniff".into()));
                            headers.push(("Cache-Control".into(), "private, no-store".into()));
                            headers.push(("Content-Security-Policy".into(), "sandbox".into()));
                            dyn_ctype = Some(ver.mime.clone());
                            if bytes.is_none() {
                                serve_file = Some(ver.file_id.clone());
                            }
                            (200, "application/octet-stream", bytes.unwrap_or_default())
                        }
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if req.method == "GET" && documents::is_html(&req.path, &req.query) => {
                    if documents::has_record_templates(&self.app.contract) {
                        crate::set_clock(&self.app.contract);
                    }
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let segs: Vec<String> = req.path.trim_matches('/').split('/').map(crate::path_decode).collect();
                    let p: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
                    match documents::serve(&self.app.db, &self.app.contract, self.app.files.as_deref(), &actor, p[3], p[4], p[5], &req.query, false) {
                        Ok(documents::Served::Html { body, file_id, filename, warnings, .. }) => {
                            headers.extend(documents::headers(&filename));
                            headers.extend(documents::warnings_headers(&warnings));
                            serve_file = file_id;
                            (200, "text/html; charset=utf-8", body.unwrap_or_default())
                        }
                        Ok(documents::Served::Pdf { body, file_id, filename, warnings, .. }) => {
                            headers.extend(documents::pdf_headers(&filename, &warnings));
                            serve_file = file_id;
                            (200, "application/pdf", body.unwrap_or_default())
                        }
                        Ok(documents::Served::Json(v)) => json_out(200, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if import_file.is_some() => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    match crate::app_file::put_file(&self.app, &actor, import_file.unwrap_or_default(), &req.body) {
                        Ok(v) => json_out(200, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if is_upload => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    // '+' is a plus in a file name, not a space
                    let name = pct(&req.header("X-Filename").unwrap_or_default().replace('+', "%2B"));
                    match files::upload(&self.app, &actor, &name, &req.header("Content-Type").unwrap_or_default(), &req.body) {
                        Ok(v) => json_out(201, v),
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) if req.method == "GET" && req.path.starts_with("/api/v1/files/") => {
                    let id = &req.path["/api/v1/files/".len()..];
                    let actor = match &preview_grant {
                        Some(g) if g.covers_file(&self.app.db, &self.app.contract, id) => g.creator.clone(),
                        _ => actor,
                    };
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let download = if self.defer_attachments {
                        files::readable(&self.app, &actor, id).map(|f| (f, None))
                    } else {
                        files::download(&self.app, &actor, id)
                    };
                    match download {
                        Ok((f, bytes)) => {
                            headers.push(("Content-Disposition".into(), files::disposition(&f.name)));
                            headers.push(("X-Content-Type-Options".into(), "nosniff".into()));
                            headers.push(("Cache-Control".into(), "private, no-store".into()));
                            headers.push(("Content-Security-Policy".into(), "sandbox".into()));
                            dyn_ctype = Some(f.mime.clone());
                            if bytes.is_none() {
                                serve_file = Some(f.id.clone());
                            }
                            (200, "application/octet-stream", bytes.unwrap_or_default())
                        }
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
                Ok(actor) => {
                    set_ctx(&actor.name, if bearer.is_some() { "api" } else { "ui" });
                    let target = if req.query.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, req.query) };
                    let answer = route_with_write_gate(&mut self.app, &actor, &req.method, &target, text, write_gate);
                    let answer = match &preview_grant {
                        Some(g) => {
                            let theirs = crate::handle(&self.app.db, &self.app.contract, &g.creator, "GET", &target, "");
                            g.merge(&self.app.contract, &req.path, answer, theirs)
                        }
                        None => answer,
                    };
                    match answer {
                        Ok((c, mut v)) => {
                            let meta = req.method == "GET" && req.path == "/api/v1/meta" && c == 200;
                            if meta && (self.connectors.is_none() || !self.app.db.background()) {
                                v["background_jobs"] = json!(false);
                                v["employees"] = json!(self.agents.is_some());
                            }
                            if meta && self.agents.as_ref().is_some_and(|a| a.chatgpt().is_some()) {
                                v["chatgpt"] = json!(true);
                            }
                            let result = json_out(c, v);
                            if meta {
                                // Hash the exact representation plus authenticated context: even
                                // identical metadata must not validate another caller's cache.
                                let mut hash = Sha256::new();
                                hash.update(serde_json::to_vec(&json!([actor.name, actor.scope.as_str(), actor.roles, actor.all_data, actor.key])).unwrap());
                                hash.update(&result.2);
                                headers.push(("ETag".into(), format!("\"{}\"", crate::auth::hex(&hash.finalize()))));
                            }
                            result
                        }
                        Err((c, code, msg, field)) => json_out(c, json!({"error": {"code": code, "message": msg, "field": field}})),
                    }
                }
            }
        } else if req.method == "GET" && !protected && req.header("Accept").is_some_and(|a| a.contains("text/html")) {
            // someone who typed or followed an old address, not a program
            headers.push(("Cache-Control".into(), "no-store".into()));
            (404, "text/html; charset=utf-8", oauth::missing_page().into_bytes())
        } else {
            (404, "application/json", err_json("not_found", "no such route").into_bytes())
        };
        Response { status: code, content_type: dyn_ctype.unwrap_or_else(|| ctype.to_string()), headers, body: out, serve_file, serve_width }
    }
}

#[cfg(test)]
mod failure_log_tests {
    use super::*;

    thread_local! {
        static LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The lines left in the log and the id sent back, for one answer.
    fn trace(status: u16, body: Value, path: &str, id: Option<&str>) -> (Vec<String>, Option<String>) {
        let req = Request {
            method: "PATCH".into(), path: path.into(), query: "q=private-search".into(), body: b"private-body".to_vec(),
            headers: id.map(|id| ("x-request-id".to_string(), id.to_string())).into_iter().collect(),
            peer_loopback: false, peer_ip: Some("203.0.113.9".into()),
        };
        let mut out = Response { status, content_type: "application/json".into(), headers: vec![], body: body.to_string().into_bytes(), serve_file: None, serve_width: None };
        crate::set_logger(|message| LOG.with(|lines| lines.borrow_mut().push(message.into())));
        trace_failure(&req, &mut out);
        crate::set_logger(crate::to_stderr);
        (LOG.with(|lines| lines.take()), out.headers.into_iter().find(|(k, _)| k == "X-Request-Id").map(|(_, v)| v))
    }

    #[test]
    fn a_failed_answer_leaves_one_line_without_record_content() {
        let failed = json!({"error": {"code": "db", "message": "private-value is not unique", "field": null}});
        let id = "3f2b8c1a-0d4e-4f6a-9b7c-1a2b3c4d5e6f";
        let (lines, back) = trace(500, failed.clone(), "/api/v1/customers/private-id", Some(id));
        assert_eq!(lines, [format!("request failed: PATCH /api/v1/customers answered 500 (db), request {id}")]);
        assert_eq!(back.as_deref(), Some(id));
        // without a proxy's id, and for a page or an answer that is not ours
        assert_eq!(trace(502, failed, "/api/v1/customers", None), (vec!["request failed: PATCH /api/v1/customers answered 502 (db)".to_string()], None));
        assert_eq!(trace(503, json!("private text"), "/auth/link", None).0, ["request failed: PATCH /auth answered 503"]);
    }

    #[test]
    fn an_id_that_is_not_plain_is_neither_logged_nor_sent_back() {
        for id in ["short", "with space 123", "line\nbreak-1234", "someone@example.com", &"a".repeat(65)] {
            let (lines, back) = trace(500, json!({}), "/api/v1/customers", Some(id));
            assert_eq!(lines, ["request failed: PATCH /api/v1/customers answered 500"], "{id}");
            assert_eq!(back, None, "{id}");
        }
    }

    #[test]
    fn refusals_and_a_request_the_host_repeats_leave_no_line() {
        for (status, code) in [(200, ""), (404, "not_found"), (409, "conflict"), (422, "invalid"), (503, "fetch_needed")] {
            assert_eq!(trace(status, json!({"error": {"code": code}}), "/api/v1/customers", Some("12345678")), (vec![], None), "{status}");
        }
    }
}
