//! The native file store: one file per upload in a `files/` folder.
use basewright_core::files::FileStore;
use std::path::PathBuf;

pub struct LocalDir {
    pub dir: PathBuf,
}

impl LocalDir {
    pub fn new(db_path: &str) -> Self { Self { dir: files_dir(db_path) } }

    /// The path for an id; ids are made by Basewright, but a store still refuses anything that is not plain letters and digits.
    fn path(&self, id: &str) -> Result<PathBuf, String> {
        if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err("not a valid file id".to_string());
        }
        Ok(self.dir.join(id))
    }
}

/// Parse one HTTP byte range into a half-open interval. Ignore unsupported
/// syntax (including multipart requests) and reject unsatisfiable ranges.
fn byte_range(header: &str, size: u64) -> Result<Option<std::ops::Range<u64>>, ()> {
    let Some((unit, spec)) = header.trim().split_once('=') else { return Ok(None) };
    if !unit.eq_ignore_ascii_case("bytes") { return Ok(None); }
    let Some((start, end)) = spec.split_once('-') else { return Ok(None) };
    if !start.bytes().chain(end.bytes()).all(|b| b.is_ascii_digit()) { return Ok(None); }
    let span = if start.is_empty() {
        if end.is_empty() { return Ok(None); }
        size.saturating_sub(end.parse().unwrap_or(u64::MAX))..size
    } else {
        let start = start.parse::<u64>().map_err(|_| ())?;
        let end = end.parse::<u64>().unwrap_or(u64::MAX);
        if end < start { return Ok(None); }
        start..size.min(end.saturating_add(1))
    };
    if span.is_empty() { Err(()) } else { Ok(Some(span)) }
}

impl LocalDir {
    /// Stream from one open handle, without buffering the entire file in Rust.
    /// Reuse all headers from the authorized response, including its sandbox.
    pub fn respond(&self, req: tiny_http::Request, mut resp: tiny_http::Response<std::io::Cursor<Vec<u8>>>, id: &str) {
        use std::io::{Read, Seek, SeekFrom};
        let header = |key: &str, value: &str| tiny_http::Header::from_bytes(key.as_bytes(), value.as_bytes()).unwrap();
        // There is no validator for If-Range, so send a full representation in that case.
        let mut ranges = req.headers().iter().filter(|h| h.field.equiv("Range"));
        let range = ranges.next().filter(|_| ranges.next().is_none() && !req.headers().iter().any(|h| h.field.equiv("If-Range")));
        let opened = (|| -> std::io::Result<_> {
            let path = self.path(id).map_err(std::io::Error::other)?;
            let mut file = std::fs::File::open(path)?;
            let meta = file.metadata()?;
            if !meta.is_file() { return Err(std::io::Error::other("not a file")); }
            let size = meta.len();
            let span = byte_range(range.map_or("", |h| h.value.as_str()), size);
            if let Ok(Some(part)) = &span { file.seek(SeekFrom::Start(part.start))?; }
            Ok((file, size, span))
        })();
        let Ok((file, size, span)) = opened else {
            let body = br#"{"error":{"code":"file_store_error","message":"Could not read the file.","field":null}}"#;
            let _ = req.respond(resp.with_status_code(500).with_header(header("Content-Type", "application/json"))
                .with_data(&body[..], Some(body.len())));
            return;
        };
        resp.add_header(header("Accept-Ranges", "bytes"));
        let length = match span {
            Ok(None) => size,
            Ok(Some(part)) => {
                resp = resp.with_status_code(206);
                resp.add_header(header("Content-Range", &format!("bytes {}-{}/{}", part.start, part.end - 1, size)));
                part.end - part.start
            }
            Err(()) => {
                resp.add_header(header("Content-Range", &format!("bytes */{}", size)));
                let _ = req.respond(resp.with_status_code(416));
                return;
            }
        };
        let _ = req.respond(resp.with_chunked_threshold(usize::MAX).with_data(file.take(length), usize::try_from(length).ok()));
    }
}

impl FileStore for LocalDir {
    fn put(&self, id: &str, bytes: &[u8]) -> Result<(), String> {
        let path = self.path(id)?;
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }
    fn get(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        std::fs::read(self.path(id)?).map(Some).map_err(|e| e.to_string())
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        match std::fs::remove_file(self.path(id)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

/// Where uploaded files live: a `files` folder beside the SQLite file, or, with
/// PostgreSQL, inside the data folder (`BASEWRIGHT_DATA_DIR`, else the current one).
pub fn files_dir(db_path: &str) -> PathBuf {
    if crate::backends::is_postgres_url(db_path) {
        let base = basewright_core::env::get("BASEWRIGHT_DATA_DIR").filter(|v| !v.is_empty()).unwrap_or_else(|| ".".to_string());
        PathBuf::from(base).join("files")
    } else {
        std::path::Path::new(db_path).parent().map(|p| p.join("files")).unwrap_or_else(|| PathBuf::from("files"))
    }
}

/// Copy a folder and everything in it.
pub fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if src.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_ranges_are_bounded() {
        assert_eq!(byte_range("bytes=0-0", 42), Ok(Some(0..1)));
        assert_eq!(byte_range("bytes=5-", 42), Ok(Some(5..42)));
        assert_eq!(byte_range("bytes=-4", 42), Ok(Some(38..42)));
        assert_eq!(byte_range("bytes=41-100", 42), Ok(Some(41..42)));
        assert_eq!(byte_range("bytes=0-18446744073709551615", 42), Ok(Some(0..42)));
        assert_eq!(byte_range("bytes=42-", 42), Err(()));
        assert_eq!(byte_range("bytes=-0", 42), Err(()));
        assert_eq!(byte_range("bytes=0-", 0), Err(()));
        for header in ["bytes=0-2,5-7", "bytes=7-3", "pixels=2-3", "bytes=-", "bytes=+1-2"] {
            assert_eq!(byte_range(header, 42), Ok(None));
        }
    }

    #[test]
    fn store_round_trip_and_bad_ids() {
        let dir = std::env::temp_dir().join(format!("basewright-fs-{}", std::process::id()));
        let s = LocalDir { dir: dir.join("files") };
        s.put("ab12", b"hello").unwrap();
        assert_eq!(s.get("ab12").unwrap().unwrap(), b"hello");
        s.delete("ab12").unwrap();
        assert!(s.get("ab12").is_err());
        assert!(s.delete("ab12").is_ok());
        assert!(s.put("../x", b"no").is_err() && s.get("a/b").is_err() && s.get("").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dir_beside_the_database() {
        assert_eq!(files_dir("basewright.db"), PathBuf::from("files"));
        assert_eq!(files_dir("data/basewright.db"), PathBuf::from("data").join("files"));
    }
}
