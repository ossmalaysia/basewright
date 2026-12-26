//! `forms:` takes entries from a website's form with no key and no sign-in:
//! only the listed fields, through the kernel as `run_as`, limited per
//! address, with CORS only for the listed origins.
use crate::documents_tests::{workspace, T};
use basewright_core::http::Request;
use serde_json::Value;

const SITE: &str = r#"
basewright: 1
app: { name: site, title: Site }
roles:
  staff: { title: Staff }
  web:   { title: Website forms }
entities:
  Enquiry:
    fields:
      name: { type: text, required: true }
      email: { type: email, required: true }
      message: { type: text, required: true, max: 200 }
      priority: { type: enum, values: [Low, High], default: Low }
      status: { type: enum, values: [New, Done], default: New }
    lifecycle: { field: status, initial: New, states: [New, Done], transitions: [ { name: done, from: [New], to: Done } ] }
    access:
      - { roles: [web], allow: [create] }
      - { roles: [staff], allow: [all] }
  Event:
    fields:
      title: { type: text, required: true }
      open: { type: bool, default: true }
    access:
      - { roles: [staff], allow: [all] }
  Signup:
    fields:
      event: { type: ref, entity: Event, required: true }
      email: { type: email, required: true }
    access:
      - { roles: [web], allow: [create], where: "event.open == true" }
      - { roles: [staff], allow: [all] }
forms:
  contact:
    entity: Enquiry
    run_as: web
    fields: [name, email, message]
    origins: [https://www.example.com]
    limit: 2
    honeypot: website
  signup: { entity: Signup, run_as: web, fields: [event, email] }
  checked: { entity: Enquiry, run_as: web, fields: [name, email, message], turnstile_secret_env: BW_TEST_TURNSTILE_UNSET }
"#;

fn post(t: &mut T, method: &str, path: &str, body: &str, ctype: &str, origin: Option<&str>, ip: &str, extra: &[(&str, &str)]) -> (u16, Value, Vec<(String, String)>) {
    let mut headers = vec![("Host".to_string(), "api.example.com".to_string()), ("Content-Type".to_string(), ctype.to_string())];
    if let Some(o) = origin {
        headers.push(("Origin".into(), o.into()));
    }
    for (k, v) in extra {
        headers.push((k.to_string(), v.to_string()));
    }
    let req = Request { method: method.into(), path: path.into(), query: String::new(), body: body.as_bytes().to_vec(), headers, peer_loopback: false, peer_ip: Some(ip.into()) };
    let r = t.s.handle(&req);
    (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null), r.headers)
}

fn count(t: &mut T, ent: &str) -> usize {
    let staff = t.admin.clone();
    let r = t.call(&staff, "GET", &format!("/api/v1/records/{ent}"), vec![], &[]);
    serde_json::from_slice::<Value>(&r.body).unwrap()["items"].as_array().unwrap().len()
}

#[test]
fn a_public_form_creates_records_without_a_key() {
    let mut t = workspace(SITE);
    let json = "application/json";
    let (c, v, h) = post(&mut t, "POST", "/forms/contact", r#"{"name":"Ana","email":"ana@example.com","message":"Hi","priority":"High","status":"Done"}"#, json, Some("https://www.example.com"), "203.0.113.5", &[]);
    assert_eq!((c, &v), (201, &serde_json::json!({"ok": true})), "{v}");
    assert!(h.iter().any(|(k, v)| k == "Access-Control-Allow-Origin" && v == "https://www.example.com"));
    let staff = t.admin.clone();
    let r = t.call(&staff, "GET", "/api/v1/records/Enquiry", vec![], &[]);
    let rows: Value = serde_json::from_slice(&r.body).unwrap();
    let row = &rows["items"][0];
    assert_eq!((row["name"].as_str(), row["priority"].as_str(), row["status"].as_str()), (Some("Ana"), Some("Low"), Some("New")), "fields not listed are ignored");

    // an HTML form works too; the engine's refusal says what is wrong
    let (c, v, _) = post(&mut t, "POST", "/forms/contact", "name=Bo&email=not-an-email&message=Hello", "application/x-www-form-urlencoded", None, "203.0.113.6", &[]);
    assert_eq!(c, 422, "{v}");
    assert_eq!(v["error"]["field"], "email");

    // the hidden field: thanked, nothing kept
    let (c, _, _) = post(&mut t, "POST", "/forms/contact", r#"{"name":"Bot","email":"b@example.com","message":"spam","website":"http://spam"}"#, json, None, "203.0.113.7", &[]);
    assert_eq!(c, 201);
    assert_eq!(count(&mut t, "Enquiry"), 1);

    // per-address limit (2 an hour); a refused entry does not count
    for i in 0..2 {
        let (c, v, _) = post(&mut t, "POST", "/forms/contact", &format!(r#"{{"name":"C{i}","email":"c@example.com","message":"x"}}"#), json, None, "198.51.100.1", &[]);
        assert_eq!(c, 201, "{v}");
    }
    let (c, v, _) = post(&mut t, "POST", "/forms/contact", r#"{"name":"C","email":"c@example.com","message":"x"}"#, json, None, "198.51.100.1", &[]);
    assert_eq!((c, v["error"]["code"].as_str()), (429, Some("too_many")));
    let (c, _, _) = post(&mut t, "POST", "/forms/contact", r#"{"name":"D","email":"d@example.com","message":"x"}"#, json, None, "198.51.100.2", &[]);
    assert_eq!(c, 201, "another address is not limited");

    // CORS: the preflight for a listed origin; any other browser origin is refused
    let (c, _, h) = post(&mut t, "OPTIONS", "/forms/contact", "", json, Some("https://www.example.com"), "203.0.113.5", &[]);
    assert_eq!(c, 204);
    assert!(h.iter().any(|(k, v)| k == "Access-Control-Allow-Methods" && v.contains("POST")));
    let (c, _, h) = post(&mut t, "POST", "/forms/contact", r#"{"name":"E","email":"e@example.com","message":"x"}"#, json, Some("https://evil.example"), "203.0.113.9", &[]);
    assert_eq!(c, 403);
    assert!(!h.iter().any(|(k, _)| k == "Access-Control-Allow-Origin"));

    // access `where` applies: a closed event's form is closed, and says nothing more
    let ev = t.call(&staff, "POST", "/api/v1/records/Event", br#"{"title":"Workshop","open":false}"#.to_vec(), &[("Content-Type", "application/json")]);
    let ev: Value = serde_json::from_slice(&ev.body).unwrap();
    let (c, v, _) = post(&mut t, "POST", "/forms/signup", &format!(r#"{{"event":"{}","email":"f@example.com"}}"#, ev["id"].as_str().unwrap()), json, None, "203.0.113.10", &[]);
    assert_eq!((c, v["error"]["code"].as_str()), (404, Some("form_closed")), "{v}");

    // Turnstile: a mark sent by the client is never trusted
    let req = Request { method: "POST".into(), path: "/forms/checked".into(), query: String::new(), body: br#"{"name":"G","email":"g@example.com","message":"x"}"#.to_vec(),
        headers: vec![("Content-Type".into(), json.into()), (basewright_core::forms::VERIFIED_HEADER.into(), "checked".into())], peer_loopback: false, peer_ip: Some("203.0.113.11".into()) };
    let req = crate::form_turnstile(req, &t.s);
    let r = t.s.handle(&req);
    assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));

    // an unknown form is just not found; other routes still need a key
    let (c, _, _) = post(&mut t, "POST", "/forms/nope", "{}", json, None, "203.0.113.12", &[]);
    assert_eq!(c, 404);
}

#[test]
fn a_public_form_keeps_the_limit_message_private() {
    let mut t = workspace(SITE);
    basewright_core::limits::configure(
        &t.s.app.db,
        true,
        |k| match k {
            "BASEWRIGHT_MAX_RECORDS" => Some("0".into()),
            "BASEWRIGHT_LIMIT_MESSAGE" => Some("private message".into()),
            _ => None,
        },
        |_| panic!(),
    )
    .unwrap();
    let (status, v, _) = post(
        &mut t,
        "POST",
        "/forms/contact",
        r#"{"name":"Ana","email":"ana@example.com","message":"Hi"}"#,
        "application/json",
        Some("https://www.example.com"),
        "203.0.113.10",
        &[],
    );
    assert_eq!(status, 404, "{v}");
    assert_eq!(v["error"]["code"], "form_closed");
    assert!(!v.to_string().contains("private message"));
}
