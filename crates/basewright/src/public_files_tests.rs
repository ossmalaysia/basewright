//! `public:` on a file field: its images are served at `/media/{id}` without
//! sign-in, for websites that read the app as a headless CMS. `true` makes
//! every file in the field public; a condition makes them public only while it
//! holds on the record. Anything else under `/media/` is "not found", exactly
//! like an id that never existed.
use crate::documents_tests::{png, workspace, T};
use basewright_core::http::Request;
use serde_json::{json, Value};

const SITE: &str = r#"
basewright: 1
app: { name: site, title: Site }
roles:
  sales:   { title: Writer }
  manager: { title: Publisher, inherits: [sales] }
entities:
  Article:
    fields:
      title: { type: text, required: true }
      status: { type: enum, values: [Draft, Published], default: Draft }
      cover: { type: file, public: "status == 'Published'", accept: [image/png, image/jpeg] }
      logo: { type: file, public: true, accept: [png] }
      contract: { type: file }
    access:
      - { roles: [sales], allow: [all] }
"#;

fn anon(t: &mut T, path: &str) -> basewright_core::http::Response {
    t.s.handle(&Request { method: "GET".into(), path: path.into(), query: String::new(), body: vec![], headers: vec![("Host".into(), "localhost".into())], peer_loopback: true, peer_ip: Some("127.0.0.1".into()) })
}

fn upload(t: &mut T, name: &str, mime: &str, bytes: Vec<u8>) -> String {
    let sales = t.sales.clone();
    let r = t.call(&sales, "POST", "/api/v1/files", bytes, &[("X-Filename", name), ("Content-Type", mime)]);
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    v["id"].as_str().unwrap().to_string()
}

#[test]
fn public_images_are_served_without_sign_in() {
    let mut t = workspace(SITE);
    let sales = t.sales.clone();
    let cover = upload(&mut t, "cover.png", "image/png", png("cover"));
    let logo = upload(&mut t, "logo.png", "image/png", png("logo"));
    let pdf = upload(&mut t, "terms.pdf", "application/pdf", b"%PDF-1.4 terms".to_vec());
    let (c, a) = t.json(&sales, "POST", "/api/v1/records/Article", json!({"title": "Hello", "cover": cover, "logo": logo, "contract": pdf}));
    assert_eq!(c, 201, "{a}");
    let id = a["id"].as_str().unwrap().to_string();

    // `public: true`: served now, inline, cached, sandboxed
    let r = anon(&mut t, &format!("/media/{logo}"));
    assert_eq!(r.status, 200);
    assert_eq!(r.content_type, "image/png");
    assert_eq!(r.body, png("logo"));
    assert!(T::header(&r, "Content-Disposition").starts_with("inline"));
    assert_eq!(T::header(&r, "Cache-Control"), "public, max-age=3600");
    assert_eq!(T::header(&r, "X-Content-Type-Options"), "nosniff");
    assert!(T::header(&r, "Content-Security-Policy").contains("sandbox"));

    // a condition: not found while it does not hold, served once it does
    let ghost = anon(&mut t, "/media/0123456789abcdef0123456789abcdef");
    assert_eq!(ghost.status, 404);
    let r = anon(&mut t, &format!("/media/{cover}"));
    assert_eq!(r.status, 404);
    assert_eq!(String::from_utf8_lossy(&r.body), String::from_utf8_lossy(&ghost.body).replace("0123456789abcdef0123456789abcdef", &cover));
    let (c, _) = t.json(&sales, "PATCH", &format!("/api/v1/records/Article/{id}"), json!({"status": "Published"}));
    assert_eq!(c, 200);
    assert_eq!(anon(&mut t, &format!("/media/{cover}")).status, 200);
    let (c, _) = t.json(&sales, "PATCH", &format!("/api/v1/records/Article/{id}"), json!({"status": "Draft"}));
    assert_eq!(c, 200);
    assert_eq!(anon(&mut t, &format!("/media/{cover}")).status, 404);

    // a file in a field that is not public, and a file in no record: not found
    assert_eq!(anon(&mut t, &format!("/media/{pdf}")).status, 404);
    let loose = upload(&mut t, "loose.png", "image/png", png("loose"));
    assert_eq!(anon(&mut t, &format!("/media/{loose}")).status, 404);
    // the signed-in download is unchanged: still an attachment, still needs a key
    assert_eq!(anon(&mut t, &format!("/api/v1/files/{logo}")).status, 401);
}

#[test]
fn public_needs_image_only_accept() {
    let bad = |field: &str| SITE.replace("logo: { type: file, public: true, accept: [png] }", field);
    for (field, want) in [
        ("logo: { type: file, public: true }", "list the image types"),
        ("logo: { type: file, public: true, accept: [png, pdf] }", "list the image types"),
        ("logo: { type: file, public: true, accept: [image/svg+xml] }", "list the image types"),
        ("logo: { type: file, public: 3, accept: [png] }", "`true`, or a condition"),
        ("logo: { type: file, public: \"status ==\", accept: [png] }", "does not parse"),
    ] {
        let err = format!("{:?}", basewright_core::changes::parse_and_check(&bad(field)).err().unwrap_or_else(|| panic!("{field} should be refused")));
        assert!(err.contains(want), "{field}: {err}");
    }
    assert!(basewright_core::changes::parse_and_check(&bad("logo: { type: file, public: false }")).is_ok());
}
