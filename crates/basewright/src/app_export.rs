//! The whole app in one file (docs/move-app.md): `basewright export --app`,
//! and the download behind Settings. The core decides what goes in
//! (`app_file::export`); this writes it as a tar.
use crate::backup::{private_file, Scratch};
use basewright_core::app_file::{self, tar_header};
use serde_json::{json, Value};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

pub const USAGE: &str = "usage: basewright export --app [--out app.basewright] [--contract contract.yaml] [--db basewright.db | --database-url postgres://...] [--json]";

struct Tar<W: Write>(W);

impl<W: Write> app_file::Sink for Tar<W> {
    fn member(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let header = tar_header(name, bytes.len() as u64).map_err(|e| format!("{name}: {e}"))?;
        let padding = [0; 512];
        [&header[..], bytes, &padding[..(512 - bytes.len() % 512) % 512]].iter().try_for_each(|b| self.0.write_all(b)).map_err(|e| format!("cannot write the file: {e}"))
    }
}

/// Writes the app to the new file `to`. A failed export leaves no file.
fn write(app: &basewright_core::App, to: &Path) -> Result<Value, String> {
    let at = |e: std::io::Error| format!("cannot write {}: {e}", to.display());
    let file = private_file(to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    let result = (|| {
        let mut tar = Tar(BufWriter::new(file));
        let manifest = app_file::export(app, &mut tar)?;
        tar.0.write_all(&[0; 1024]).map_err(at)?;
        tar.0.into_inner().map_err(|e| at(e.into_error()))?.sync_all().map_err(at)?;
        Ok(manifest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

pub fn main(rest: &[String]) -> i32 {
    let mut args = rest.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--app" | "--json" => {}
            "--out" | "--contract" | "--db" | "--database-url" if args.next().is_some() => {}
            other => {
                eprintln!("error: unexpected or incomplete {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let as_json = rest.iter().any(|a| a == "--json");
    let contract = crate::opt(rest, "--contract", "contract.yaml");
    let db = crate::database_target(rest, "basewright.db");
    let result = (|| {
        // opening a database that isn't there would make a new, empty one
        if !crate::backends::is_postgres_url(&db) && !Path::new(&db).exists() {
            return Err(format!("no database at {db}"));
        }
        let app = crate::open_app(&contract, &db)?;
        let out = crate::opt(rest, "--out", &app_file::file_name(&app.contract));
        write(&app, Path::new(&out)).map(|m| (out, m))
    })();
    match result {
        Ok((out, m)) => {
            if as_json {
                println!("{:#}", json!({"ok": true, "file": out, "records": m["records"], "files": m["files"], "people": m["people"].as_array().map_or(0, Vec::len), "warnings": m["warnings"]}));
            } else {
                for w in m["warnings"].as_array().into_iter().flatten() {
                    eprintln!("warning: {}", w.as_str().unwrap_or(""));
                }
                println!("exported {} records and {} files to {out}", m["records"], m["files"]["count"]);
                println!("Import it on the start page of an app with nothing in it yet. It holds all the data of this app, so keep it safe.");
            }
            0
        }
        Err(e) => {
            if as_json {
                println!("{}", json!({"ok": false, "errors": [e]}));
            } else {
                eprintln!("error: {e}");
            }
            1
        }
    }
}

static SOURCE: OnceLock<(String, String)> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);

/// The contract and database of the app this process serves.
pub fn set_source(contract: &str, db: &str) {
    let _ = SOURCE.set((contract.into(), db.into()));
}

struct Turn;
impl Turn {
    fn take() -> Option<Self> {
        (!RUNNING.swap(true, Ordering::AcqRel)).then_some(Self)
    }
}
impl Drop for Turn {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

fn refuse(req: tiny_http::Request, status: u16, code: &str, message: &str) {
    let body = json!({"error": {"code": code, "message": message, "field": null}}).to_string();
    let _ = req.respond(tiny_http::Response::from_string(body).with_status_code(status).with_header(header("Content-Type", "application/json")));
}

fn header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("a plain header")
}

/// Makes the file beside the database, sends it and removes it again. `allowed`
/// is the core's answer, with the file's name.
pub fn respond(req: tiny_http::Request, allowed: basewright_core::http::Response) {
    let Some((contract, db)) = SOURCE.get() else { return refuse(req, 501, "not_here", "This server can't export the app.") };
    let Some(turn) = Turn::take() else {
        return refuse(req, 409, "export_running", "An export of this app is being made already. Try again when it is done.");
    };
    std::thread::spawn(move || {
        let _turn = turn;
        let made = (|| {
            let folder = crate::filestore::files_dir(db).parent().map(Path::to_path_buf).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("."));
            let scratch = Scratch::new(&folder).map_err(|e| e.to_string())?;
            let path = scratch.0.join("app");
            write(&crate::open_app(contract, db)?, &path)?;
            let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
            let size = file.metadata().map_err(|e| e.to_string())?.len();
            Ok::<_, String>((scratch, file, size))
        })();
        let (_scratch, file, size) = match made {
            Ok(made) => made,
            Err(e) => {
                eprintln!("basewright: could not export the app: {e}");
                return refuse(req, 500, "export_failed", &format!("Could not export the app: {e}"));
            }
        };
        let name = serde_json::from_slice::<Value>(&allowed.body).ok().and_then(|v| v["file"].as_str().map(String::from)).unwrap_or_else(|| "app.basewright".into());
        let mut headers: Vec<tiny_http::Header> = allowed.headers.iter().filter_map(|(k, v)| tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).ok()).collect();
        headers.push(header("Content-Type", "application/octet-stream"));
        headers.push(header("Content-Disposition", &format!("attachment; filename=\"{name}\"")));
        let _ = req.respond(tiny_http::Response::new(tiny_http::StatusCode(200), headers, file, usize::try_from(size).ok(), None).with_chunked_threshold(usize::MAX));
    });
}
