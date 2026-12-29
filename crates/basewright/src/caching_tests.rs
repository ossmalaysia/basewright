//! HTTP validators and cache isolation for the built-in UI and REST API.
use crate::documents_tests::{workspace, T, SAMPLE};

#[test]
fn caching_shell_validators_and_security_headers() {
    let mut t = workspace(SAMPLE);
    t.s.public_url = "https://localhost".into();
    for path in ["/", "/index.html", "/manifest.webmanifest", "/assets/icon.png", "/assets/icon-512.png", "/assets/icon-maskable-512.png", "/assets/badge.png"] {
        let first = t.call("", "GET", path, vec![], &[]);
        assert_eq!(first.status, 200);
        let tag = T::header(&first, "ETag");
        assert!(tag.starts_with('"') && tag.ends_with('"') && !tag.starts_with("W/"));
        assert_eq!(tag, T::header(&t.call("", "GET", path, vec![], &[]), "ETag"));
        // the page says it twice, for a service worker behind something that takes the ETag off HTML
        let page = matches!(path, "/" | "/index.html");
        assert_eq!(T::header(&first, "X-Page-Tag"), if page { tag.clone() } else { String::new() }, "{path}");
        for value in [tag.clone(), format!("\"a\", W/{tag}, \"b\""), format!("\"a,b\", {tag}"), "*".into()] {
            let r = t.call("", "GET", path, vec![], &[("If-None-Match", &value)]);
            assert_eq!(r.status, 304, "{path}: {value}");
            assert!(r.body.is_empty() && r.serve_file.is_none());
            for h in ["ETag", "Cache-Control", "X-Content-Type-Options", "X-Frame-Options", "Referrer-Policy", "Strict-Transport-Security", "Content-Security-Policy"] {
                if h == "Content-Security-Policy" && !page { continue; }
                assert!(!T::header(&first, h).is_empty());
                assert_eq!(T::header(&r, h), T::header(&first, h));
            }
        }
        let r = t.call("", "GET", path, vec![], &[("If-None-Match", "\"a\", \"b\"")]);
        assert_eq!(r.status, 200);
        assert_eq!(r.body, first.body);
    }
    let old = t.call("", "GET", "/manifest.webmanifest", vec![], &[]);
    let page = t.call("", "GET", "/", vec![], &[]);
    t.s.app.contract["app"]["title"] = serde_json::json!("Changed title");
    // the page holds nothing of the app, so a kept one stays right when the app gets another name
    assert_eq!(t.call("", "GET", "/", vec![], &[]).body, page.body);
    let new = t.call("", "GET", "/manifest.webmanifest", vec![], &[("If-None-Match", &T::header(&old, "ETag"))]);
    assert_eq!(new.status, 200);
    assert_ne!(T::header(&old, "ETag"), T::header(&new, "ETag"));
}

#[test]
fn open_pages_answer_a_monitor_that_asks_with_head() {
    let mut t = workspace(SAMPLE);
    for path in ["/", "/index.html", "/healthz", "/manifest.webmanifest", "/sw.js", "/assets/icon.png", "/favicon.ico"] {
        let get = t.call("", "GET", path, vec![], &[]);
        let head = t.call("", "HEAD", path, vec![], &[]);
        assert_eq!((get.status, head.status), (200, 200), "{path}");
        assert_eq!((head.content_type, head.headers, head.body.len()), (get.content_type, get.headers, get.body.len()), "{path}");
    }
    // Reading these can use up a link or show someone's data, so only GET does it.
    for path in ["/auth/link", "/auth/start", "/oauth/authorize", "/nowhere"] {
        assert_eq!(t.call("", "HEAD", path, vec![], &[]).status, 404, "{path}");
    }
    assert_eq!(t.call("", "HEAD", "/api/v1/meta", vec![], &[]).status, 401);
}

#[test]
fn caching_meta_is_private_and_bound_to_caller_and_contract() {
    let mut t = workspace(SAMPLE);
    let sales = t.sales.clone();
    let manager = t.manager.clone();
    let a = t.call(&sales, "GET", "/api/v1/meta", vec![], &[]);
    assert_eq!(a.status, 200);
    assert_eq!(T::header(&a, "Cache-Control"), "private, no-cache");
    assert_eq!(T::header(&a, "Vary"), "Cookie, Authorization");
    let tag = T::header(&a, "ETag");
    assert!(!tag.is_empty());
    let same = t.call(&sales, "GET", "/api/v1/meta", vec![], &[("If-None-Match", &tag)]);
    assert_eq!(same.status, 304);
    assert!(same.body.is_empty());
    assert_eq!(T::header(&same, "Cache-Control"), "private, no-cache");
    assert_eq!(T::header(&same, "Vary"), "Cookie, Authorization");
    assert_eq!(T::header(&same, "X-Content-Type-Options"), "nosniff");
    let other = t.call(&manager, "GET", "/api/v1/meta", vec![], &[("If-None-Match", &tag)]);
    assert_eq!(other.status, 200);
    assert_ne!(tag, T::header(&other, "ETag"));
    // Even two principals with identical roles and response bytes are isolated.
    let second = basewright_core::auth::create(&t.s.app.db, "other-sales", basewright_core::auth::Scope::Use, &["sales".into()]).unwrap();
    let other = t.call(&second, "GET", "/api/v1/meta", vec![], &[("If-None-Match", &tag)]);
    assert_eq!(other.status, 200);
    assert_eq!(a.body, other.body);
    let denied = t.call("invalid", "GET", "/api/v1/meta", vec![], &[("If-None-Match", &tag)]);
    assert_eq!(denied.status, 401);
    assert_eq!(T::header(&denied, "Cache-Control"), "no-store");
    t.s.app.contract["app"]["title"] = serde_json::json!("New title");
    let changed = t.call(&sales, "GET", "/api/v1/meta", vec![], &[("If-None-Match", &tag)]);
    assert_eq!(changed.status, 200);
    assert_ne!(tag, T::header(&changed, "ETag"));
    let tag = T::header(&changed, "ETag");
    basewright_core::changes::record_version(&t.s.app.db, SAMPLE, "test", None, "test").unwrap();
    let version = t.call(&sales, "GET", "/api/v1/meta", vec![], &[("If-None-Match", &tag)]);
    assert_eq!(version.status, 200);
    assert_ne!(tag, T::header(&version, "ETag"));
}

#[test]
fn caching_data_and_worker_are_never_stored() {
    let mut t = workspace(SAMPLE);
    let admin = t.admin.clone();
    for path in ["/api/v1/records/Quotation", "/api/v1/inbox", "/api/v1/notifications", "/api/v1/search?q=test", "/api/v1/audit", "/api/v1/documents/missing", "/api/v1/files/missing", "/api/v1/whoami", "/api/v1/auth/state", "/api/v1/remote/status", "/api/v1/missing", "/sw.js"] {
        let r = t.call(&admin, "GET", path, vec![], &[("If-None-Match", "*")]);
        assert_ne!(r.status, 304, "{path}");
        assert!(T::header(&r, "Cache-Control").split(',').any(|v| v.trim() == "no-store"), "{path}");
        if path == "/api/v1/records/Quotation" || path == "/sw.js" { assert_eq!(r.status, 200); }
    }
}

#[test]
fn caching_uploaded_icon_hashes_the_served_bytes() {
    let mut t = workspace("basewright: 1\napp: {name: test}\nassets:\n  logo: {kind: image}\nentities:\n  Item:\n    fields:\n      name: {type: text}\n");
    let admin = t.admin.clone();
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(256u32.to_be_bytes());
    png.extend(256u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(t.upload_asset(&admin, "logo", png.clone()).0, 201);
    let first = t.call("", "GET", "/app-icon.png", vec![], &[]);
    assert_eq!(first.body, png);
    assert_eq!(T::header(&first, "Cache-Control"), "public, max-age=86400");
    let tag = T::header(&first, "ETag");
    assert!(!tag.is_empty());
    assert_eq!(t.call("", "GET", "/app-icon.png", vec![], &[("If-None-Match", &tag)]).status, 304);
    png.push(1);
    assert_eq!(t.upload_asset(&admin, "logo", png.clone()).0, 201);
    let changed = t.call("", "GET", "/app-icon.png", vec![], &[("If-None-Match", &tag)]);
    assert_eq!(changed.status, 200);
    assert_eq!(changed.body, png);
    assert_ne!(tag, T::header(&changed, "ETag"));
}
