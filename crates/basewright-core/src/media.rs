//! Smaller copies of public images. A `public` file field that lists
//! `sizes: [320, 640, 1280]` serves `/media/{id}?w=640`: the image scaled
//! down to that width (never up), made on the first request and kept in the
//! file store beside the original, so later requests only read it. JPEG, PNG
//! and WebP are scaled; GIF and AVIF are always served as uploaded.
use crate::files::{FileRow, FileStore};
use crate::App;
use serde_json::Value;

/// At most this many widths per field: each is a copy kept in the file store.
pub const MAX_SIZES: usize = 8;
pub const MIN_WIDTH: u64 = 16;
pub const MAX_WIDTH: u64 = 4096;
/// Types that are scaled; each keeps its type.
pub const RESIZABLE: &[&str] = &["image/jpeg", "image/png", "image/webp"];
/// Larger images are served as uploaded: decoding one would need more memory
/// than a Worker has (four bytes a pixel).
pub const MAX_PIXELS: u64 = 16_000_000;
const JPEG_QUALITY: u8 = 82;

/// The file store key of one width of a file. File ids are hex, so this never
/// names another file.
pub fn variant_key(id: &str, width: u32) -> String {
    format!("{}w{}", id, width)
}

/// Checks a file field's `sizes:`.
pub fn check_sizes(where_: &str, fdef: &Value) -> Vec<String> {
    let Some(s) = fdef.get("sizes") else { return vec![] };
    let mut errs = vec![];
    let list = s.as_array().filter(|l| !l.is_empty() && l.len() <= MAX_SIZES);
    let widths: Option<Vec<u64>> = list.and_then(|l| l.iter().map(|x| x.as_u64().filter(|w| (MIN_WIDTH..=MAX_WIDTH).contains(w))).collect());
    match widths {
        None => errs.push(format!("{}.sizes: a list of 1 to {} widths in pixels, each {} to {}, e.g. [320, 640, 1280]", where_, MAX_SIZES, MIN_WIDTH, MAX_WIDTH)),
        Some(w) => {
            let mut d = w.clone();
            d.sort_unstable();
            d.dedup();
            if d.len() != w.len() {
                errs.push(format!("{}.sizes: each width once", where_));
            }
        }
    }
    if !matches!(fdef.get("public"), Some(Value::Bool(true)) | Some(Value::String(_))) {
        errs.push(format!("{}.sizes: only a `public` image field has sizes (they are served at /media/{{id}}?w=)", where_));
    }
    errs
}

fn field_sizes(contract: &Value, ent: &str, field: &str) -> Vec<u32> {
    contract.pointer(&format!("/entities/{}/fields/{}/sizes", ent, field))
        .and_then(|s| s.as_array())
        .map(|l| l.iter().filter_map(|x| x.as_u64()).map(|w| w as u32).collect())
        .unwrap_or_default()
}

/// The widths a public file comes in: those of the field holding it, and of
/// any field it is linked from.
pub fn sizes_for(app: &App, f: &FileRow) -> Vec<u32> {
    let mut out = vec![];
    if let (Some(e), Some(fl)) = (&f.entity, &f.field) {
        out.extend(field_sizes(&app.contract, e, fl));
    }
    for (e, _, fl) in crate::files::links_of(&app.db, &f.id) {
        out.extend(field_sizes(&app.contract, &e, &fl));
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// `w` from a query string: `None` when absent, `Err` when not a number.
pub fn requested_width(query: &str) -> Option<Result<u32, ()>> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "w")
        .map(|(_, v)| v.parse::<u32>().map_err(|_| ()))
}

/// The image scaled down to `width` (the same type), or the original bytes
/// when it is no wider. `Err` when it cannot be read or is too large to
/// scale: the caller then serves the original.
pub fn resize(bytes: &[u8], mime: &str, width: u32) -> Result<Vec<u8>, String> {
    use image::{ImageDecoder, ImageFormat};
    let format = match mime {
        "image/jpeg" => ImageFormat::Jpeg,
        "image/png" => ImageFormat::Png,
        "image/webp" => ImageFormat::WebP,
        _ => return Err(format!("{} is not scaled", mime)),
    };
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(MAX_PIXELS * 4 + 8 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (w, h) = decoder.dimensions();
    if (w as u64) * (h as u64) > MAX_PIXELS {
        return Err(format!("{}x{} is larger than {} pixels", w, h, MAX_PIXELS));
    }
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    img.apply_orientation(orientation);
    if img.width() <= width && orientation == image::metadata::Orientation::NoTransforms {
        return Ok(bytes.to_vec());
    }
    if img.width() > width {
        let height = ((img.height() as u64 * width as u64 + img.width() as u64 / 2) / img.width() as u64).max(1) as u32;
        img = img.resize_exact(width, height, image::imageops::FilterType::CatmullRom);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    match format {
        ImageFormat::Jpeg => {
            let rgb = img.to_rgb8();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY).encode_image(&rgb).map_err(|e| e.to_string())?;
        }
        ImageFormat::Png => img.write_to(&mut out, ImageFormat::Png).map_err(|e| e.to_string())?,
        // the WebP encoder is lossless only; still smaller than the original once scaled
        _ => {
            let rgba = img.to_rgba8();
            image::codecs::webp::WebPEncoder::new_lossless(&mut out).encode(rgba.as_raw(), rgba.width(), rgba.height(), image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
        }
    }
    Ok(out.into_inner())
}

/// One width of a file from a store that answers synchronously: the kept copy,
/// else made now and kept. Falls back to the original when it cannot be scaled.
pub fn cached(store: &dyn FileStore, id: &str, mime: &str, width: u32) -> Result<Vec<u8>, String> {
    let key = variant_key(id, width);
    if let Ok(Some(b)) = store.get(&key) {
        return Ok(b);
    }
    let original = store.read(id)?;
    match resize(&original, mime, width) {
        Ok(b) => {
            let _ = store.put(&key, &b);
            Ok(b)
        }
        Err(_) => Ok(original),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn dims(b: &[u8]) -> (u32, u32) {
        image::ImageReader::new(std::io::Cursor::new(b)).with_guessed_format().unwrap().into_dimensions().unwrap()
    }

    #[test]
    fn scales_down_keeping_shape_and_type() {
        let src = png(800, 400);
        assert_eq!(dims(&resize(&src, "image/png", 200).unwrap()), (200, 100));
        // never up
        assert_eq!(resize(&src, "image/png", 1600).unwrap(), src);
        let jpg = {
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(image::RgbImage::new(640, 480)).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
            out.into_inner()
        };
        let small = resize(&jpg, "image/jpeg", 320).unwrap();
        assert_eq!(&small[..2], &[0xFF, 0xD8]);
        assert_eq!(dims(&small), (320, 240));
        let webp = {
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image::RgbaImage::new(300, 300)).write_to(&mut out, image::ImageFormat::WebP).unwrap();
            out.into_inner()
        };
        let small = resize(&webp, "image/webp", 100).unwrap();
        assert_eq!(&small[8..12], b"WEBP");
        assert_eq!(dims(&small), (100, 100));
        assert!(resize(&src, "image/gif", 100).is_err());
        assert!(resize(b"not an image", "image/png", 100).is_err());
    }

    #[test]
    fn sizes_are_checked() {
        let ok = json!({"type": "file", "public": true, "accept": ["image/png"], "sizes": [320, 640]});
        assert!(check_sizes("Article.cover", &ok).is_empty());
        for bad in [json!([]), json!([8]), json!([5000]), json!([320, 320]), json!("640"), json!([1, 2, 3, 4, 5, 6, 7, 8, 9])] {
            let f = json!({"type": "file", "public": true, "sizes": bad});
            assert!(!check_sizes("A.f", &f).is_empty(), "{}", bad);
        }
        assert!(!check_sizes("A.f", &json!({"type": "file", "sizes": [320]})).is_empty());
    }

    #[test]
    fn width_from_query() {
        assert_eq!(requested_width(""), None);
        assert_eq!(requested_width("w=640"), Some(Ok(640)));
        assert_eq!(requested_width("x=1&w=abc"), Some(Err(())));
    }
}
