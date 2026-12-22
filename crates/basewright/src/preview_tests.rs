//! `preview:` on an entity: a person who can read a draft makes a link that
//! opens it on the website; the website's key reads it with the token as that
//! person, for an hour: only that record and what is part of it, and only what
//! the key could read at all.
use crate::documents_tests::{workspace, T};
use basewright_core::http::Request;
use serde_json::{json, Value};

const SITE: &str = r#"
basewright: 1
app: { name: site, title: Site }
roles:
  writer: { title: Writer }
  site:   { title: Website }
entities:
  Article:
    preview: { site: "https://www.example.com", path: "/blog/{slug}" }
    fields:
      title: { type: text, required: true }
      slug: { type: text, required: true }
      status: { type: enum, values: [Draft, Published], default: Draft }
    access:
      - { roles: [site], allow: [read], where: "status == 'Published'" }
      - { roles: [writer], allow: [all] }
  Section:
    fields:
      article: { type: ref, entity: Article, required: true, part_of: true }
      heading: { type: text }
    access:
      - { roles: [site], allow: [read], where: "article.status == 'Published'" }
      - { roles: [writer], allow: [all] }
  Enquiry:
    fields:
      name: { type: text }
    access:
      - { roles: [site], allow: [create] }
      - { roles: [writer], allow: [all] }
"#;

fn get(t: &mut T, key: &str, path: &str, token: Option<&str>) -> (u16, Value) {
    let mut headers = vec![("Host".to_string(), "localhost".to_string()), ("Authorization".to_string(), format!("Bearer {key}"))];
    if let Some(tk) = token {
        headers.push((basewright_core::preview::HEADER.to_string(), tk.to_string()));
    }
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let r = t.s.handle(&Request { method: "GET".into(), path: path.into(), query: query.into(), body: vec![], headers, peer_loopback: true, peer_ip: Some("127.0.0.1".into()) });
    (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
}

#[test]
fn a_preview_link_shows_a_draft_to_the_website_for_an_hour() {
    let mut t = workspace(SITE);
    let db = &t.s.app.db;
    let key = |name: &str, roles: &[&str]| basewright_core::auth::create(db, name, basewright_core::auth::Scope::Use, &roles.iter().map(|r| r.to_string()).collect::<Vec<_>>()).unwrap();
    let (site, writer_key) = (key("website", &["site"]), key("wendy-key", &["writer"]));
    basewright_core::users::create(db, "wendy", "a long password 1", basewright_core::auth::Scope::Use).unwrap();
    basewright_core::users::set_roles(db, "wendy", &["writer".to_string()]).unwrap();
    let session = basewright_core::users::start_session(db, "wendy").unwrap();
    let as_wendy = |t: &mut T, method: &str, path: &str| -> (u16, Value) {
        let headers = vec![("Host".to_string(), "localhost".to_string()), ("Cookie".to_string(), format!("{}={}", basewright_core::users::COOKIE, session)), ("Content-Type".to_string(), "application/json".to_string())];
        let r = t.s.handle(&Request { method: method.into(), path: path.into(), query: String::new(), body: vec![], headers, peer_loopback: true, peer_ip: Some("127.0.0.1".into()) });
        (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
    };
    let writer = writer_key.clone();
    let (c, a) = t.json(&writer, "POST", "/api/v1/records/Article", json!({"title": "Hello", "slug": "hello world"}));
    assert_eq!(c, 201, "{a}");
    let id = a["id"].as_str().unwrap().to_string();
    t.json(&writer, "POST", "/api/v1/records/Enquiry", json!({"name": "Private"}));
    assert_eq!(get(&mut t, &site, &format!("/api/v1/records/Article/{id}"), None).0, 404, "the site cannot see a draft");

    // the writer makes a link; the meta tells the screen it can
    let (_, meta) = t.json(&writer, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(meta["entities"]["Article"]["preview"]["path"], "/blog/{slug}");
    assert_eq!(t.json(&writer, "POST", &format!("/api/v1/records/Article/{id}/preview"), Value::Null).0, 403, "an API key cannot make one");
    let (c, p) = as_wendy(&mut t, "POST", &format!("/api/v1/records/Article/{id}/preview"));
    assert_eq!(c, 201, "{p}");
    let url = p["url"].as_str().unwrap();
    assert!(url.starts_with("https://www.example.com/api/preview?token="), "{url}");
    assert_eq!(p["path"], "/blog/hello+world");
    let token = url.split("token=").nth(1).unwrap().split('&').next().unwrap().to_string();

    // the website checks it, then reads the draft as the writer
    let (c, info) = get(&mut t, &site, "/api/v1/preview", Some(&token));
    assert_eq!((c, info["id"].as_str()), (200, Some(id.as_str())), "{info}");
    let (c, rec) = get(&mut t, &site, &format!("/api/v1/records/Article/{id}"), Some(&token));
    assert_eq!((c, rec["status"].as_str()), (200, Some("Draft")), "{rec}");
    assert_eq!(get(&mut t, &site, "/api/v1/records/Article", Some(&token)).1["items"].as_array().unwrap().len(), 1);
    let (_, by_slug) = get(&mut t, &site, "/api/v1/records/Article?slug=hello%20world&limit=1", Some(&token));
    assert_eq!(by_slug["items"][0]["id"].as_str(), Some(id.as_str()), "the site finds the draft by its slug: {by_slug}");

    // only that draft and what is part of it: not the writer's other drafts, history or related reads
    let (c, other) = t.json(&writer, "POST", "/api/v1/records/Article", json!({"title": "Secret", "slug": "secret"}));
    assert_eq!(c, 201, "{other}");
    let other_id = other["id"].as_str().unwrap().to_string();
    t.json(&writer, "POST", "/api/v1/records/Section", json!({"article": id, "heading": "Intro"}));
    t.json(&writer, "POST", "/api/v1/records/Section", json!({"article": other_id, "heading": "Hidden"}));
    let (_, list) = get(&mut t, &site, "/api/v1/records/Article", Some(&token));
    let ids: Vec<&str> = list["items"].as_array().unwrap().iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(ids, vec![id.as_str()], "another draft never shows through the token: {list}");
    assert_eq!(get(&mut t, &site, &format!("/api/v1/records/Article/{other_id}"), Some(&token)).0, 404);
    let (_, sections) = get(&mut t, &site, "/api/v1/records/Section", Some(&token));
    let headings: Vec<&str> = sections["items"].as_array().unwrap().iter().filter_map(|r| r["heading"].as_str()).collect();
    assert_eq!(headings, vec!["Intro"], "the draft's own sections show, no other: {sections}");
    assert_ne!(get(&mut t, &site, &format!("/api/v1/records/Article/{id}/history"), Some(&token)).0, 200, "no history through a token");

    // never what the site's key cannot read at all, never a write, never a bad token
    let (c, e) = get(&mut t, &site, "/api/v1/records/Enquiry", Some(&token));
    assert!(c != 200 || e["items"].as_array().is_some_and(|i| i.is_empty()), "the token does not open what the site cannot read: {c} {e}");
    assert_eq!(get(&mut t, &site, &format!("/api/v1/records/Article/{id}"), Some("0123456789abcdef0123456789abcdef")).0, 404);
    assert_eq!(get(&mut t, &site, "/api/v1/preview", Some("0123456789abcdef0123456789abcdef")).0, 404);
    let r = t.call(&site, "PATCH", &format!("/api/v1/records/Article/{id}"), br#"{"title":"Defaced"}"#.to_vec(), &[("Content-Type", "application/json"), (basewright_core::preview::HEADER, &token)]);
    assert_ne!(r.status, 200, "a token never lends a write");

    // a record the person cannot read cannot be previewed; an entity without preview has none
    let nobody = t.nobody.clone();
    assert_ne!(t.json(&nobody, "POST", &format!("/api/v1/records/Article/{id}/preview"), Value::Null).0, 201);
    let (_, e) = t.json(&writer, "GET", "/api/v1/records/Enquiry", Value::Null);
    let eid = e["items"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(as_wendy(&mut t, "POST", &format!("/api/v1/records/Enquiry/{eid}/preview")).0, 404);

    // an hour later the link no longer works
    t.s.app.db.execute("UPDATE _preview_links SET expires_at = 1", basewright_core::params![]).unwrap();
    assert_eq!(get(&mut t, &site, &format!("/api/v1/records/Article/{id}"), Some(&token)).0, 404);
}
