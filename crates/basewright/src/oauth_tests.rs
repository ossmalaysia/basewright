//! Connecting an AI client through the sign-in page, as a browser submits it.
//!
//! Locks two rules that pull against each other: the server refuses
//! `Origin: null` (sandboxed iframes and data: pages on any site), and its own
//! sign-in page must therefore never use `Referrer-Policy: no-referrer`, under
//! which browsers send `Origin: null` with the page's own form. v0.0.6 broke
//! this: clicking Allow returned `cross_site`.
use basewright_core::http::{Request, Response, Server};
use basewright_core::{changes, users, App};
use serde_json::Value;

const HOST: &str = "basewright.example";
const CB: &str = "https://claude.ai/api/mcp/auth_callback";

fn server() -> Server {
    let db = crate::open_db(":memory:").unwrap(); // with the sign-in and OAuth tables
    let contract = changes::parse_and_check("app: { name: t }\nentities:\n  Note:\n    fields:\n      title: { type: text }\n").unwrap();
    basewright_core::ensure_tables(&db, &contract).unwrap();
    users::create_first_admin(&db, "aisha", "aisha long password").unwrap();
    let app = App { db, contract, contract_path: String::new(), throttle: users::Throttle::default(), files: None };
    Server::new(app, &format!("https://{}", HOST), false, false)
}

fn send(s: &mut Server, method: &str, path: &str, query: &str, body: &str, headers: &[(&str, &str)]) -> Response {
    let mut h: Vec<(String, String)> = vec![("Host".into(), HOST.into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    s.handle(&Request { method: method.into(), path: path.into(), query: query.into(), body: body.as_bytes().to_vec(), headers: h, peer_loopback: false, peer_ip: None })
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{:02X}", b) }).collect()
}

/// A registered client and the authorize query it sends.
fn client(s: &mut Server) -> String {
    let r = send(s, "POST", "/oauth/register", "", &format!(r#"{{"client_name":"Claude","redirect_uris":["{}"]}}"#, CB), &[("Content-Type", "application/json")]);
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let id = serde_json::from_slice::<Value>(&r.body).unwrap()["client_id"].as_str().unwrap().to_string();
    let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    format!("response_type=code&client_id={}&redirect_uri={}&state=s1&code_challenge={}&code_challenge_method=S256", enc(&id), enc(CB), challenge)
}

/// The `Origin` a browser puts on a form submitted from a page with this
/// `Referrer-Policy` back to the page's own server (Fetch: "serializing a
/// request origin" gives "null" under no-referrer).
fn browser_origin(policy: Option<&str>) -> String {
    match policy.map(|p| p.rsplit(',').next().unwrap_or("").trim().to_ascii_lowercase()) {
        Some(p) if p == "no-referrer" => "null".into(),
        _ => format!("https://{}", HOST),
    }
}

#[test]
fn sign_in_page_never_uses_no_referrer() {
    let mut s = server();
    let q = client(&mut s);
    let page = send(&mut s, "GET", "/oauth/authorize", &q, "", &[]);
    assert_eq!(page.status, 200);
    let policy = header(&page, "Referrer-Policy");
    assert!(
        matches!(policy, Some("same-origin") | Some("strict-origin") | Some("strict-origin-when-cross-origin")),
        "the sign-in page's Referrer-Policy is {:?}: under no-referrer (or none set to it) the browser sends `Origin: null` with the page's own form and the cross-site check refuses Allow",
        policy
    );
}

#[test]
fn allow_on_the_sign_in_page_reaches_the_client() {
    let mut s = server();
    let q = client(&mut s);
    let page = send(&mut s, "GET", "/oauth/authorize", &q, "", &[]);
    let origin = browser_origin(header(&page, "Referrer-Policy"));
    let form = format!("{}&username=aisha&password={}&grant_scope=use&action=allow", q, enc("aisha long password"));
    let r = send(&mut s, "POST", "/oauth/authorize", "", &form, &[
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("Origin", &origin),
        ("Sec-Fetch-Site", "same-origin"),
    ]);
    assert_eq!(r.status, 302, "Allow was refused: {}", String::from_utf8_lossy(&r.body));
    assert!(header(&r, "Location").unwrap_or("").starts_with(CB));
}

#[test]
fn a_form_from_another_site_or_a_sandbox_is_still_refused() {
    for origin in ["null", "https://evil.example"] {
        let mut s = server();
        let q = client(&mut s);
        let form = format!("{}&username=aisha&password={}&grant_scope=use&action=allow", q, enc("aisha long password"));
        let r = send(&mut s, "POST", "/oauth/authorize", "", &form, &[("Content-Type", "application/x-www-form-urlencoded"), ("Origin", origin)]);
        assert_eq!(r.status, 403, "Origin {} was let through", origin);
        assert!(header(&r, "Location").is_none());
    }
}

#[test]
fn trusted_site_returns_to_the_exact_consent_request() {
    let mut s = server();
    let query = client(&mut s).replace("state=s1", "state=x%2By%26z+%2520") + "&extra=a%20b&grant_scope=build";
    let get = |s: &mut Server, headers: &[(&str, &str)]| {
        let r = send(s, "GET", "/oauth/authorize", &query, "", headers);
        assert_eq!(r.status, 200);
        String::from_utf8(r.body).unwrap()
    };
    let original = get(&mut s, &[]);
    assert!(!original.contains("Continue with"));
    assert!(original.contains("required autofocus"));
    assert!(!original.contains("<details"));
    assert!(original.contains("Allow</button><button name=\"action\" value=\"deny\" formnovalidate>Cancel"));
    let cookie = format!("{}={}", users::COOKIE, users::start_session(&s.app.db, "aisha").unwrap());
    let signed = get(&mut s, &[("Cookie", &cookie)]);
    assert!(signed.contains("aisha") && !signed.contains("name=\"password\""));
    s.links = users::links::Settings::load(|k| Some(match k {
        "BASEWRIGHT_LINK_KEY" => "a".repeat(32),
        "BASEWRIGHT_PUBLIC_URL" => "https://example.com".into(),
        "BASEWRIGHT_LINK_TITLE" => r#"Site "<x>&"#.into(),
        "BASEWRIGHT_LINK_URL" => r#"https://example.com/open?a=1&b="<x>""#.into(),
        _ => return None,
    })).unwrap();
    let html = get(&mut s, &[]);
    assert!(html.contains("Continue with Site &quot;&lt;x&gt;&amp;"));
    assert!(!html.contains("<x>"));
    assert!(html.contains("<details><summary") && html.contains("Use a password"));
    assert!(!html.contains("https://example.com/open"));
    assert!(html.contains("/auth/start?next="), "{html}");
    let next = html.split_once("next=").unwrap().1.split('"').next().unwrap();
    let target = format!("/oauth/authorize?{query}");
    assert_eq!(next, enc(&target));
    assert!(html.contains("value=\"build\" checked"));
    assert!(signed.contains("value=\"build\" checked"));
    assert!(!html.contains("<script"));
    let mut rest = html.as_str();
    for part in ["under your name", "Continue with", "<details><summary", "Use a password",
                 "name=\"username\"", "name=\"password\"", "What may it do?", "id=\"s1\"", "id=\"s2\"",
                 ">Allow</button>", "</details>", "value=\"deny\" formnovalidate>Cancel", "</form>"] {
        rest = rest.split_once(part).unwrap_or_else(|| panic!("missing or out of order: {part}")).1;
    }
    assert_eq!(get(&mut s, &[("Cookie", &cookie)]), signed);
    let refusal = send(&mut s, "GET", "/auth/link", "t=bad", "", &[]);
    let page = String::from_utf8(refusal.body).unwrap();
    assert!(page.contains("Try again") && !page.contains("<script"));
    assert!(page.contains("prefers-color-scheme:dark") && page.contains("href=\"/auth/start\""));
}

#[test]
fn closed_password_disclosure_allows_cancel_and_failed_login_reopens_it() {
    let mut s = server();
    let query = client(&mut s);
    s.links = users::links::Settings::load(|k| Some(match k {
        "BASEWRIGHT_LINK_KEY" => "a".repeat(32),
        "BASEWRIGHT_PUBLIC_URL" => "https://example.com".into(),
        "BASEWRIGHT_LINK_URL" => "https://example.com/open".into(),
        _ => return None,
    })).unwrap();
    let origin = browser_origin(None);
    let headers = [("Content-Type", "application/x-www-form-urlencoded"), ("Origin", origin.as_str())];
    let cancel = send(&mut s, "POST", "/oauth/authorize", &query, &format!("{query}&action=deny"), &headers);
    assert_eq!(cancel.status, 302);
    assert_eq!(header(&cancel, "Location"), Some(format!("{CB}?error=access_denied&state=s1").as_str()));

    let form = format!("{query}&username=aisha&password=wrong&grant_scope=build&action=allow");
    let failed = send(&mut s, "POST", "/oauth/authorize", &query, &form, &headers);
    assert_eq!(failed.status, 400);
    let html = String::from_utf8(failed.body).unwrap();
    assert!(html.contains("were not accepted"));
    let fields = html.split_once("<details open>").unwrap().1.split_once("</details>").unwrap().0;
    assert!(fields.contains("value=\"build\" checked"));
    assert!(!fields.contains("value=\"use\" checked"));
}

fn register_from(s: &mut Server, ip: &str, uri: &str) -> u16 {
    let body = serde_json::json!({"client_name": "Claude", "redirect_uris": [uri]}).to_string();
    s.handle(&Request {
        method: "POST".into(), path: "/oauth/register".into(), query: String::new(), body: body.into_bytes(),
        headers: vec![("Host".into(), HOST.into()), ("Content-Type".into(), "application/json".into())],
        peer_loopback: false, peer_ip: Some(ip.into()),
    }).status
}

fn count(s: &Server, sql: &str) -> i64 {
    s.app.db.query_row(sql, basewright_core::params![], |r| r.get(0)).unwrap()
}

#[test]
fn registration_is_small_and_limited_per_address() {
    let mut s = server();
    let long = format!("{CB}?x={}", "a".repeat(2000));
    assert_eq!(register_from(&mut s, "192.0.2.1", &long), 400);
    assert_eq!(register_from(&mut s, "192.0.2.1", &format!("{CB}?x={}", "a".repeat(20_000))), 413);
    assert_eq!(count(&s, "SELECT COUNT(*) FROM _oauth_clients"), 0);

    for _ in 0..30 {
        assert_eq!(register_from(&mut s, "192.0.2.1", CB), 201);
    }
    assert_eq!(register_from(&mut s, "192.0.2.1", CB), 429);
    assert_eq!(register_from(&mut s, "192.0.2.2", "http://localhost:3118/callback"), 201);
    // the address is kept only as a hash, and only for the hour
    assert_eq!(count(&s, "SELECT COUNT(*) FROM _form_hits WHERE addr LIKE '%192.0%'"), 0);
    s.app.db.execute("UPDATE _form_hits SET at = at - 3600000", basewright_core::params![]).unwrap();
    assert_eq!(register_from(&mut s, "192.0.2.1", CB), 201);
    assert_eq!(count(&s, "SELECT COUNT(*) FROM _form_hits"), 1);
}

#[test]
fn unused_clients_make_room_and_connected_ones_stay() {
    let mut s = server();
    s.app.db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 502)
         INSERT INTO _oauth_clients SELECT 'c' || i, 'Old', '[]', i FROM n;
         INSERT INTO _oauth_tokens VALUES ('h', 'refresh', 'c1', 'aisha', 'use', 9999999999);
         INSERT INTO _oauth_codes VALUES ('h', 'c2', '', '', 'aisha', 'use', 9999999999);",
    ).unwrap();
    assert_eq!(register_from(&mut s, "192.0.2.1", CB), 201);
    assert_eq!(count(&s, "SELECT COUNT(*) FROM _oauth_clients WHERE client_id IN ('c1', 'c2')"), 2);
    assert_eq!(count(&s, "SELECT COUNT(*) FROM _oauth_clients"), 403);
    // someone who is about to sign in is not pushed out
    s.app.db.execute_batch(&format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
         INSERT INTO _oauth_clients SELECT 'n' || i, 'New', '[]', {} FROM n;
         DELETE FROM _oauth_clients WHERE name = 'Old';", basewright_core::unix_millis() / 1000)).unwrap();
    assert_eq!(register_from(&mut s, "192.0.2.2", CB), 429);
    assert_eq!(count(&s, "SELECT COUNT(*) FROM _oauth_clients WHERE name = 'New'"), 500);
}
