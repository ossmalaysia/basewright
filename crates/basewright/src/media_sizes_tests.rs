//! `sizes:` on a `public` image field: `/media/{id}?w=640` serves the image
//! scaled down to one of the listed widths, made on the first request and kept
//! in the file store. Other widths are refused; GIFs are served as uploaded.
use crate::documents_tests::{workspace, T};
use basewright_core::http::Request;
use serde_json::{json, Value};

const SITE: &str = r#"
basewright: 1
app: { name: site, title: Site }
roles:
  sales:   { title: Writer }
entities:
  Article:
    fields:
      title: { type: text, required: true }
      cover: { type: file, public: true, accept: [image/png, image/jpeg, image/webp, image/gif], sizes: [320, 640] }
      logo: { type: file, public: true, accept: [png] }
    access:
      - { roles: [sales], allow: [all] }
"#;

fn anon(t: &mut T, path: &str, query: &str) -> basewright_core::http::Response {
    t.s.handle(&Request { method: "GET".into(), path: path.into(), query: query.into(), body: vec![], headers: vec![("Host".into(), "localhost".into())], peer_loopback: true, peer_ip: Some("127.0.0.1".into()) })
}

fn encode(w: u32, h: u32, format: image::ImageFormat) -> Vec<u8> {
    let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(w, h, image::Rgba([20, 120, 200, 255])));
    let img = if format == image::ImageFormat::Jpeg { image::DynamicImage::ImageRgb8(img.to_rgb8()) } else { img };
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn dims(b: &[u8]) -> (u32, u32) {
    image::ImageReader::new(std::io::Cursor::new(b)).with_guessed_format().unwrap().into_dimensions().unwrap()
}

fn article(t: &mut T, name: &str, mime: &str, bytes: Vec<u8>) -> String {
    let sales = t.sales.clone();
    let r = t.call(&sales, "POST", "/api/v1/files", bytes, &[("X-Filename", name), ("Content-Type", mime)]);
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let id = serde_json::from_slice::<Value>(&r.body).unwrap()["id"].as_str().unwrap().to_string();
    let (c, a) = t.json(&sales, "POST", "/api/v1/records/Article", json!({"title": name, "cover": id}));
    assert_eq!(c, 201, "{a}");
    id
}

#[test]
fn listed_widths_are_scaled_once_and_kept() {
    let mut t = workspace(SITE);
    let original = encode(1200, 800, image::ImageFormat::Jpeg);
    let id = article(&mut t, "cover.jpg", "image/jpeg", original.clone());

    // no `w`: the original, as before
    let r = anon(&mut t, &format!("/media/{id}"), "");
    assert_eq!((r.status, r.body.len()), (200, original.len()));

    let r = anon(&mut t, &format!("/media/{id}"), "w=640");
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.content_type, "image/jpeg");
    assert_eq!(dims(&r.body), (640, 427));
    assert!(T::header(&r, "Content-Security-Policy").contains("sandbox"));
    // kept beside the original, and served from there next time
    let kept = t.dir.join("files").join(basewright_core::media::variant_key(&id, 640));
    assert_eq!(std::fs::read(&kept).unwrap(), r.body);
    std::fs::write(&kept, b"kept copy").unwrap();
    assert_eq!(anon(&mut t, &format!("/media/{id}"), "w=640").body, b"kept copy");

    // a width the field does not list, or not a number: refused, naming the widths
    for q in ["w=500", "w=big"] {
        let r = anon(&mut t, &format!("/media/{id}"), q);
        assert_eq!(r.status, 400);
        assert!(String::from_utf8_lossy(&r.body).contains("320, 640"));
    }
    // a field with no sizes says so
    let sales = t.sales.clone();
    let r = t.call(&sales, "POST", "/api/v1/files", encode(64, 64, image::ImageFormat::Png), &[("X-Filename", "logo.png"), ("Content-Type", "image/png")]);
    let logo = serde_json::from_slice::<Value>(&r.body).unwrap()["id"].as_str().unwrap().to_string();
    let (c, _) = t.json(&sales, "POST", "/api/v1/records/Article", json!({"title": "logo", "logo": logo}));
    assert_eq!(c, 201);
    let r = anon(&mut t, &format!("/media/{logo}"), "w=320");
    assert_eq!(r.status, 400);
    assert!(String::from_utf8_lossy(&r.body).contains("no `sizes`"));
}

#[test]
fn small_images_png_webp_and_gif() {
    let mut t = workspace(SITE);
    // never scaled up: the original bytes
    let small = encode(200, 100, image::ImageFormat::Png);
    let id = article(&mut t, "small.png", "image/png", small.clone());
    assert_eq!(anon(&mut t, &format!("/media/{id}"), "w=640").body, small);
    // PNG stays PNG, WebP stays WebP
    let id = article(&mut t, "wide.png", "image/png", encode(1000, 500, image::ImageFormat::Png));
    let r = anon(&mut t, &format!("/media/{id}"), "w=320");
    assert_eq!((r.content_type.as_str(), dims(&r.body)), ("image/png", (320, 160)));
    let id = article(&mut t, "wide.webp", "image/webp", encode(800, 800, image::ImageFormat::WebP));
    let r = anon(&mut t, &format!("/media/{id}"), "w=320");
    assert_eq!(r.content_type, "image/webp");
    assert_eq!(&r.body[8..12], b"WEBP");
    assert_eq!(dims(&r.body), (320, 320));
    // a GIF (it may move) is served as uploaded
    let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;".to_vec();
    let id = article(&mut t, "dot.gif", "image/gif", gif.clone());
    assert_eq!(anon(&mut t, &format!("/media/{id}"), "w=320").body, gif);
}

#[test]
fn sizes_need_a_public_image_field() {
    let bad = SITE.replace("logo: { type: file, public: true, accept: [png] }", "logo: { type: file, accept: [png], sizes: [320] }");
    let err = format!("{:?}", basewright_core::changes::parse_and_check(&bad).unwrap_err());
    assert!(err.contains("only a `public` image field has sizes"), "{err}");
    let bad = SITE.replace("sizes: [320, 640]", "sizes: [320, 9000]");
    assert!(basewright_core::changes::parse_and_check(&bad).is_err());
}
