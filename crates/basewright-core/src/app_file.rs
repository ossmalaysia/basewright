//! A whole app in one file (docs/move-app.md): `basewright export --app` or
//! Settings writes it, and an app with nothing in it reads it back, on this
//! server or another one, the Cloudflare Worker included.
//!
//! The file is a plain tar. `parts/*.jsonl` hold table rows, each part small
//! enough to send in one request: a first line with the column names, then one
//! JSON list per row. `files/<id>` hold the bytes of attachments, assets and
//! kept documents. `contract.yaml` is the live contract and `manifest.json`,
//! written last, lists the parts with their checksums.
//!
//! The screen reads the file and sends it piece by piece (`route`,
//! `put_file`), so a host with little memory never holds more than one piece,
//! and an import that broke off carries on. Until `finish` the app stays
//! empty: rows wait in tables no contract names yet, and `cancel` takes them
//! out again.
//!
//! Secrets, sign-ins and work in progress stay behind (`LEFT_OUT`). Nothing
//! an import brings starts by itself: automations and AI staff arrive
//! switched off and an email that was waiting is not sent.
use crate::auth::{Actor, Scope};
use crate::db::{Cell, Db as Connection, Param};
use crate::{changes, dberr, limits, need, params, users, ApiErr, App};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

#[cfg(test)]
mod tests;

pub const FORMAT: &str = "basewright-app";
pub const FORMAT_VERSION: i64 = 1;
/// Rows go into a new part past this many bytes or `PART_ROWS`.
pub const PART_BYTES: usize = 1024 * 1024;
pub const PART_ROWS: usize = 2000;
/// The largest piece an import takes, even where the upload cap is lower.
pub const PIECE_MAX: u64 = 25 * 1024 * 1024;
/// Durable Object SQLite keeps at most 2 MB in one row.
const SMALL_ROW: i64 = 2_000_000;
/// The table name of the parts that list the files (id, sha256, size).
pub const FILES: &str = "_app_files";
pub(crate) const FILE_COLUMNS: &[&str] = &["id", "sha256", "size"];
pub(crate) const RECORD_COLUMNS: &[&str] = &["id", "data", "version", "created_at", "updated_at"];
const PATH: &str = "/api/v1/app-import/";

/// The password hash of an account that came with an import. No password
/// matches it. An admin sets one, or the trusted site's first link takes the
/// account over (users/links.rs): nobody else can know a password for it.
pub(crate) const MOVED: &str = "moved";

pub struct Table {
    pub name: &'static str,
    pub columns: &'static [&'static str],
    /// The columns that hold the name of an account.
    people: &'static [&'static str],
}

const fn table(name: &'static str, columns: &'static [&'static str], people: &'static [&'static str]) -> Table {
    Table { name, columns, people }
}

/// Basewright's own tables that go along. A new column is added here or to
/// `NOT_COPIED`; a test compares both with the database.
pub const TABLES: &[Table] = &[
    table("_contract_versions", &["version", "yaml", "applied_at", "applied_by", "change_id", "note", "cases"], &["applied_by"]),
    table("_users", &["name", "role", "roles", "created_at"], &["name"]),
    table("_suspended_users", &["name"], &["name"]),
    table("_suspension_links", &["entity", "record_id", "field", "account"], &["account"]),
    table("_changes", &["id", "status", "summary", "yaml", "base_version", "report", "created_by", "surface", "created_at", "decided_by", "decided_at", "note", "cases", "base_cases"], &["created_by", "decided_by"]),
    table("_audit", &["entity", "record_id", "action", "at", "actor", "surface", "ip", "channel", "subject"], &["actor"]),
    table("_history", &["entity", "record_id", "version", "at", "actor", "surface", "changes"], &["actor"]),
    table("_merges", &["id", "entity", "keep_id", "drop_id", "at", "actor", "surface", "plan"], &["actor"]),
    table("_sequences", &["entity", "field", "series", "last"], &[]),
    table("_files", &["id", "name", "mime", "size", "sha256", "uploaded_by", "created_at", "entity", "record_id", "field", "detached_at"], &["uploaded_by"]),
    table("_file_links", &["file_id", "entity", "record_id", "field", "linked_by", "linked_at", "removed_at"], &["linked_by"]),
    table("_assets", &["name", "kind", "title", "current_version", "flags"], &[]),
    table("_asset_versions", &["name", "version", "file_id", "sha256", "mime", "size", "original_name", "uploaded_by", "uploaded_at"], &["uploaded_by"]),
    table("_documents", &["id", "entity", "record_id", "doc", "version", "file_id", "html", "sha256", "size", "contract_version", "assets", "data", "hidden", "filename", "rendered_at", "rendered_by", "pdf_file_id", "pdf", "pdf_size", "origin", "template_ref"], &["rendered_by"]),
    table("_workspace_appearance", &["singleton", "design"], &[]),
    // which mail and calendar entries are here already, so connecting again adds nothing twice
    table("_connector_items", &["entity", "provider_id", "record_id", "removed", "error", "reread", "match_key", "place", "alias", "mail_thread", "mail_context", "limited", "first_seen", "last_seen"], &[]),
    table("_calendar_events", &["id", "entity", "record_id", "calendar", "account", "calendar_id", "provider_event_id", "tag", "transaction_id", "state", "last_sent", "attendee", "ends_at", "error", "attention_kind", "attention", "attempts", "next_try", "last_read", "created_at", "updated_at", "desired", "uncertain", "empty_lookup_at", "retry_after"], &[]),
    table("_sends", &["id", "entity", "record", "connector", "record_version", "attempt", "state", "tag", "mailbox", "recipients", "error", "provider_code", "created_at", "updated_at", "owner", "due_at", "attempt_at", "first_empty", "apply_at", "apply_error", "sent_at", "message_id", "content", "employee", "employee_mailbox", "employee_auto"], &["owner"]),
    table("_model_providers", &["name", "title", "mode", "kind", "base_url", "model", "price_in", "price_out", "enabled", "created_at", "created_by", "supports_effort", "isolation"], &["created_by"]),
    table("_agents", &["name", "title", "manager", "provider", "model", "instructions", "must_ask", "tools", "skills", "max_steps", "monthly_tokens", "monthly_budget", "enabled", "created_at", "created_by", "effort", "display_name", "mailbox", "mailboxes", "send_from", "email"], &["manager", "created_by"]),
    table("_agent_jobs", &["id", "agent", "title", "kind", "entity", "event", "every_minutes", "task", "enabled", "next_due", "position"], &[]),
    table("_agent_memory", &["id", "agent", "subject", "fact", "source", "run", "created_at", "created_by"], &["created_by"]),
    table("_agent_cases", &["id", "agent", "name", "starts", "job", "task", "given", "checks", "rubric", "answers", "source", "entity", "record_id", "version", "created_by", "created_at", "updated_at"], &["created_by"]),
    table("_agent_training_settings", &["id", "provider", "model"], &[]),
    table("_employee_mail_drafts", &["entity", "record", "employee", "mailbox", "connector", "pending_version", "inbound_sender"], &[]),
    table("_employee_mail_received", &["employee", "connector", "message_id", "job", "entity", "record", "brief", "sender"], &[]),
];

/// Tables that stay behind: secrets and sign-ins, what belongs to this server
/// or its address, and work in progress or worked out again.
pub const LEFT_OUT: &[&str] = &[
    "_keys", "_sessions", "_oauth_clients", "_oauth_codes", "_oauth_tokens", "_link_used", "_link_state", "_upload_links", "_preview_links",
    "_merge_tokens", "_agent_tokens", "_push_keys", "_push_subscriptions", "_push_outbox", "_notifications", "_limits", "_record_counts", "_paused",
    "_connector_state", "_connector_private", "_agent_private", "_automation_runs", "_automation_settings", "_automation_children", "_webhook_outbox", "_form_hits", "_jobs",
    "_export_schedules", "_agent_runs", "_agent_job_proposals", "_agent_questions", "_agent_case_runs", "_stored_computed", "_rollup_defs",
    "_rollup_values", "_worker_meta", "_worker_versions", "_backup_meta", "_backup_files", "_external_channels", "_external_tokens",
];

/// Columns of `TABLES` that stay behind.
pub const NOT_COPIED: &[(&str, &str)] = &[
    ("_users", "salt"), ("_users", "hash"), ("_users", "rounds"), ("_users", "mcp_theme"), ("_users", "link_subject"),
    ("_sends", "personal_connection"), ("_sends", "personal_approver"),
    // using a server's own command-line login is approved on each server
    ("_model_providers", "native_login_approved"),
];

pub(crate) fn sha(bytes: &[u8]) -> String {
    crate::auth::hex(&Sha256::digest(bytes))
}

fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> ApiErr {
    (status, code, message.into(), None)
}

pub(crate) fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// ---- writing the file

/// Where an export puts the pieces of the file.
pub trait Sink {
    fn member(&mut self, name: &str, bytes: &[u8]) -> Result<(), String>;
}

struct Parts<'a> {
    sink: &'a mut dyn Sink,
    list: Vec<Value>,
    largest_row: usize,
    table: String,
    columns: &'static [&'static str],
    text: String,
    rows: usize,
}

impl Parts<'_> {
    fn start(&mut self, table: &str, columns: &'static [&'static str]) -> Result<(), String> {
        self.close()?;
        self.table = table.into();
        self.columns = columns;
        Ok(())
    }
    fn row(&mut self, row: &[Value]) -> Result<(), String> {
        let line = Value::Array(row.to_vec()).to_string();
        if self.rows > 0 && (self.rows >= PART_ROWS || self.text.len() + line.len() > PART_BYTES) {
            self.close()?;
        }
        if self.rows == 0 {
            self.text = json!(self.columns).to_string() + "\n";
        }
        self.largest_row = self.largest_row.max(line.len());
        self.text += &line;
        self.text.push('\n');
        self.rows += 1;
        Ok(())
    }
    fn close(&mut self) -> Result<(), String> {
        if self.rows == 0 {
            return Ok(());
        }
        let name = format!("parts/{:06}.jsonl", self.list.len());
        self.sink.member(&name, self.text.as_bytes())?;
        self.list.push(json!({"table": self.table, "rows": self.rows, "size": self.text.len(), "sha256": sha(self.text.as_bytes())}));
        self.rows = 0;
        self.text.clear();
        Ok(())
    }
}

pub(crate) fn table_names(db: &Connection) -> Result<HashSet<String>, String> {
    let sql = if db.is_postgres() {
        "SELECT table_name FROM information_schema.tables WHERE table_schema = current_schema()"
    } else {
        "SELECT name FROM sqlite_master WHERE type = 'table'"
    };
    db.prepare(sql).and_then(|mut s| s.query_map([], |r| r.get(0))?.collect()).map_err(|e| e.to_string())
}

pub(crate) fn cell(c: Cell) -> Value {
    match c {
        Cell::Null => Value::Null,
        Cell::Int(i) => json!(i),
        Cell::Real(r) => json!(r),
        Cell::Text(s) => json!(s),
    }
}

/// Every row of a table, a page at a time, in the order it was added.
fn each_row(db: &Connection, table: &str, columns: &[&str], mut f: impl FnMut(Vec<Value>) -> Result<(), String>) -> Result<(), String> {
    const PAGE: usize = 200;
    // PostgreSQL has no row number of its own; the place on disk doesn't change within one snapshot
    let (key, from, start) = match (db.is_postgres(), table) {
        (false, _) => ("rowid", "rowid > ?1", Param::Int(i64::MIN)),
        (true, "_audit") => ("seq", "seq > ?1", Param::Int(-1)),
        (true, _) => ("ctid", "ctid > CAST(CAST(?1 AS TEXT) AS tid)", Param::Text("(0,0)".into())),
    };
    // named, because `ORDER BY ctid` would otherwise sort this text, not the place
    let shown = if key == "ctid" { "CAST(ctid AS TEXT) AS place" } else { key };
    let list: Vec<String> = columns.iter().map(|c| quoted(c)).collect();
    let sql = format!("SELECT {shown}, {} FROM {} WHERE {from} ORDER BY {key} LIMIT {PAGE}", list.join(", "), quoted(table));
    let mut last = start;
    let mut seen = 0i64;
    loop {
        let rows: Vec<Vec<Cell>> = db.prepare(&sql).and_then(|mut s| s.query_map(vec![last.clone()], |r| Ok(r.0.clone()))?.collect())
            .map_err(|e| format!("{table}: {e}"))?;
        let n = rows.len();
        for mut row in rows {
            let key = row.remove(0);
            f(row.into_iter().map(cell).collect())?;
            last = match key {
                Cell::Int(i) => Param::Int(i),
                Cell::Text(s) => Param::Text(s),
                _ => return Err(format!("{table}: a row without a place")),
            };
        }
        seen += n as i64;
        if n < PAGE {
            let all: i64 = db.query_row(&format!("SELECT COUNT(*) FROM {}", quoted(table)), [], |r| r.get(0)).map_err(|e| format!("{table}: {e}"))?;
            return if seen == all { Ok(()) } else { Err(format!("{table}: read {seen} of {all} rows")) };
        }
    }
}

/// What the person exporting should know about what the file leaves out.
pub(crate) fn warnings_of(db: &Connection, contract: &Value, present: &HashSet<String>) -> Result<Vec<String>, String> {
    let mut warnings: Vec<String> = vec![];
    let mut hidden: Vec<&String> = present.iter().filter(|t| !t.starts_with('_') && !t.starts_with("sqlite_") && !contract["entities"].get(t.as_str()).is_some()).collect();
    hidden.sort();
    if !hidden.is_empty() {
        let names: Vec<&str> = hidden.iter().map(|s| s.as_str()).collect();
        warnings.push(format!("Not in the file, because the app no longer has these record types: {}", names.join(", ")));
    }
    let waiting: i64 = db.query_row("SELECT COUNT(*) FROM _sends WHERE state IN ('queued', 'sending')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if waiting > 0 {
        warnings.push(format!("{waiting} emails are still waiting to be sent. The imported app will not send them."));
    }
    Ok(warnings)
}

/// What a row of one of `TABLES` adds to the manifest: a person, and the ids of the files it needs.
pub(crate) fn mentions(db: &Connection, t: &Table, row: &[Value], people: &mut Vec<Value>, files: &mut Vec<String>) {
    if t.name == "_users" {
        let name = row[0].as_str().unwrap_or_default();
        people.push(json!({"name": name, "role": row[1], "roles": crate::auth::parse_roles(row[2].as_str().map(String::from)), "employee": crate::agents::is_bot(db, name)}));
    }
    // the bytes of a file taken out of its record may be gone: its row stays, for the history
    if t.name != "_files" || row[10].is_null() {
        files.extend(t.columns.iter().zip(row)
            .filter(|(c, _)| matches!((t.name, **c), ("_files", "id") | ("_asset_versions" | "_documents", "file_id") | ("_documents", "pdf_file_id")))
            .filter_map(|(_, v)| v.as_str().map(String::from)));
    }
}

/// One piece of a table: the line with the column names, then one line for each row.
pub(crate) fn part_text(columns: &[&str], rows: &[Vec<Value>]) -> String {
    std::iter::once(json!(columns).to_string()).chain(rows.iter().map(|r| json!(r).to_string())).map(|line| line + "\n").collect()
}

/// The header of one member of a `.basewright` file, which is a plain tar.
pub fn tar_header(name: &str, size: u64) -> Result<[u8; 512], String> {
    if name.is_empty() || name.len() > 100 {
        return Err("a name that does not fit".into());
    }
    let mut h = [0; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    for (at, width, value) in [(100, 7, 0o600), (108, 7, 0), (116, 7, 0), (124, 11, size), (136, 11, 0)] {
        let text = format!("{value:0width$o}");
        if text.len() > width {
            return Err("a file that is too large".into());
        }
        h[at..at + width].copy_from_slice(text.as_bytes());
    }
    h[148..156].fill(b' ');
    h[156] = b'0';
    h[257..265].copy_from_slice(b"ustar\x0000");
    let sum: u64 = h.iter().map(|b| *b as u64).sum();
    h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    Ok(h)
}

/// Writes the whole app to `sink`, as it is at one moment. Answers the
/// manifest, which has a `warnings` list for the person exporting.
pub fn export(app: &App, sink: &mut dyn Sink) -> Result<Value, String> {
    app.db.read_snapshot(|| export_now(app, sink)).map_err(|e| e.to_string())?
}

fn export_now(app: &App, sink: &mut dyn Sink) -> Result<Value, String> {
    let db = &app.db;
    let yaml = changes::read_current_yaml(db).map_err(|e| e.to_string())?.ok_or("this app has nothing in it yet")?;
    let contract = changes::parse_and_check(&yaml).map_err(|e| e.join("; "))?;
    let entities: Vec<&String> = contract["entities"].as_object().into_iter().flat_map(|e| e.keys()).collect();
    let present = table_names(db)?;
    let mut warnings = warnings_of(db, &contract, &present)?;

    sink.member("contract.yaml", yaml.as_bytes())?;
    let mut parts = Parts { sink, list: vec![], largest_row: 0, table: String::new(), columns: &[], text: String::new(), rows: 0 };
    let mut records = 0i64;
    for ent in entities {
        parts.start(ent, RECORD_COLUMNS)?;
        each_row(db, ent, RECORD_COLUMNS, |row| {
            records += 1;
            parts.row(&row)
        })?;
    }
    let mut people = vec![];
    let mut wanted: Vec<String> = vec![];
    for t in TABLES.iter().filter(|t| present.contains(t.name)) {
        parts.start(t.name, t.columns)?;
        each_row(db, t.name, t.columns, |row| {
            mentions(db, t, &row, &mut people, &mut wanted);
            parts.row(&row)
        })?;
    }
    parts.start(FILES, FILE_COLUMNS)?;
    let (mut count, mut bytes, mut largest, mut missing) = (0i64, 0i64, 0usize, vec![]);
    let mut seen = HashSet::new();
    for id in wanted.into_iter().filter(|id| seen.insert(id.clone())) {
        let store = app.files.as_deref().ok_or("this server has no file storage, so its files cannot be exported")?;
        match store.read(&id) {
            Ok(b) => {
                parts.sink.member(&format!("files/{id}"), &b)?;
                parts.row(&[json!(id), json!(sha(&b)), json!(b.len())])?;
                count += 1;
                bytes += b.len() as i64;
                largest = largest.max(b.len());
            }
            Err(_) => missing.push(id),
        }
    }
    parts.close()?;
    if !missing.is_empty() {
        warnings.push(format!("{} files could not be read from this server's storage, so they are not in the export: {}", missing.len(), missing.iter().take(10).cloned().collect::<Vec<_>>().join(", ")));
    }
    let manifest = json!({
        "format": FORMAT, "format_version": FORMAT_VERSION, "id": crate::new_id(), "engine": env!("CARGO_PKG_VERSION"), "created_at": crate::now(),
        "app": {"name": contract["app"]["name"], "title": contract["app"]["title"]}, "contract_sha256": sha(yaml.as_bytes()),
        "records": records, "files": {"count": count, "bytes": bytes, "largest": largest}, "largest_row": parts.largest_row,
        "people": people, "parts": parts.list, "warnings": warnings,
    });
    sink.member("manifest.json", manifest.to_string().as_bytes())?;
    Ok(manifest)
}

/// The name an export is saved under.
pub fn file_name(contract: &Value) -> String {
    let name: String = contract["app"]["name"].as_str().unwrap_or("app").chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    format!("{name}-{}.basewright", &crate::now()[..10])
}

// ---- reading it back

const STATE: &str = "
CREATE TABLE _app_import (singleton INTEGER PRIMARY KEY, file TEXT NOT NULL, title TEXT, contract TEXT NOT NULL, people TEXT NOT NULL, earlier TEXT NOT NULL, started_by TEXT NOT NULL, started_at TEXT NOT NULL);
CREATE TABLE _app_import_parts (n INTEGER PRIMARY KEY, tbl TEXT NOT NULL, sha256 TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0);
CREATE TABLE _app_import_files (id TEXT PRIMARY KEY, sha256 TEXT NOT NULL, size INTEGER NOT NULL, done INTEGER NOT NULL DEFAULT 0);
CREATE TABLE _app_import_rows (tbl TEXT NOT NULL, line TEXT NOT NULL);";
/// These rows wait until the end. A contract version makes the app live, and
/// the others touch what an empty app has already: people and its design.
const STAGED: [&str; 4] = ["_contract_versions", "_users", "_suspended_users", "_workspace_appearance"];
const STATE_TABLES: [&str; 4] = ["_app_import", "_app_import_parts", "_app_import_files", "_app_import_rows"];

struct Running {
    file: String,
    title: Option<String>,
    yaml: String,
    /// The old name of a person and the name here, where they differ.
    people: BTreeMap<String, String>,
    /// The last row each table had before.
    earlier: BTreeMap<String, i64>,
    started_by: String,
    started_at: String,
}

/// Is an import under way? Until it is finished or cancelled the app can't be
/// started another way.
pub fn running(db: &Connection) -> bool {
    !db.is_postgres() && db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_app_import'", [], |r| r.get::<_, i64>(0)).is_ok_and(|n| n > 0)
}

pub(crate) fn busy() -> ApiErr {
    refuse(409, "import_running", "An app is being imported here. Finish or cancel the import first.")
}

fn state(db: &Connection) -> Result<Running, ApiErr> {
    if !running(db) {
        return Err(refuse(409, "no_import", "No import is running here."));
    }
    let corrupt = |e: serde_json::Error| refuse(500, "db_error", e.to_string());
    let (file, title, yaml, people, earlier, started_by, started_at): (String, Option<String>, String, String, String, String, String) = db
        .query_row("SELECT file, title, contract, people, earlier, started_by, started_at FROM _app_import", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        })
        .map_err(dberr)?;
    Ok(Running { file, title, yaml, people: serde_json::from_str(&people).map_err(corrupt)?, earlier: serde_json::from_str(&earlier).map_err(corrupt)?, started_by, started_at })
}

/// The import, when it can still go on: once cancelling began it can't.
fn open_import(db: &Connection) -> Result<Running, ApiErr> {
    state(db).and_then(|s| if s.file.is_empty() { Err(refuse(409, "import_cancelled", "This import is being cancelled.")) } else { Ok(s) })
}

/// The largest request body for this path: one piece of an import may be
/// larger than an ordinary upload.
pub fn body_limit(method: &str, path: &str) -> Option<u64> {
    (method == "PUT" && path.starts_with(PATH)).then_some(PIECE_MAX)
}

/// The id in `PUT /api/v1/app-import/files/{id}`, whose body is bytes.
pub fn file_id<'a>(method: &str, path: &'a str) -> Option<&'a str> {
    (method == "PUT").then(|| path.strip_prefix(PATH)?.strip_prefix("files/")).flatten()
}

pub(crate) fn owner(actor: &Actor) -> Result<(), ApiErr> {
    need(actor, Scope::Owner)?;
    if actor.key {
        return Err(refuse(403, "screen_only", "A whole app can only be exported or imported by a signed-in owner on the screen, not with an API key."));
    }
    Ok(())
}

/// The query with which the host answers `GET /api/v1/app-export` with the
/// file itself. Without it the answer says whether and as what it would come.
pub const DOWNLOAD: &str = "download=1";
pub const EXPORT_PATH: &str = "/api/v1/app-export";

pub fn may_export(app: &App, actor: &Actor, download: bool) -> Result<Value, ApiErr> {
    owner(actor)?;
    if app.contract.is_null() {
        return Err(refuse(409, "empty_app", "There is nothing to export yet."));
    }
    if !app.db.background() {
        return Err(refuse(501, "not_here", "On Cloudflare, download a backup under Settings > Backups instead. It can be imported the same way."));
    }
    if download {
        crate::audit_checked(&app.db, "_workspace", app.contract["app"]["name"].as_str().unwrap_or("app"), "export app to a file")?;
    }
    Ok(json!({"file": file_name(&app.contract)}))
}

/// `/api/v1/app-import...`, except the files (`put_file`).
pub fn route(app: &mut App, actor: &Actor, method: &str, rest: &[&str], body: &str) -> Result<(u16, Value), ApiErr> {
    owner(actor)?;
    match (method, rest) {
        ("GET", []) => Ok((200, status(&app.db)?)),
        ("POST", []) => start(app, actor, body).map(|v| (201, v)),
        ("PUT", ["parts", n]) => put_part(app, n.parse().map_err(|_| refuse(404, "not_found", "no such part"))?, body).map(|v| (200, v)),
        ("POST", ["finish"]) => finish(app, actor).map(|v| (200, v)),
        ("DELETE", []) => cancel(app).map(|v| (200, v)),
        _ => Err(refuse(404, "not_found", "no such route")),
    }
}

fn status(db: &Connection) -> Result<Value, ApiErr> {
    // do people come in through the site this app belongs to? Then no password is set for them here
    let by_link: i64 = db.query_row("SELECT COUNT(*) FROM _users WHERE link_subject IS NOT NULL", [], |r| r.get(0)).map_err(dberr)?;
    if !running(db) {
        return Ok(json!({"running": false, "by_link": by_link > 0}));
    }
    let s = state(db)?;
    let list = |sql: &str| -> Result<Vec<Value>, ApiErr> {
        db.prepare(sql).and_then(|mut q| q.query_map([], |r| Ok(match &r.0[0] { Cell::Int(i) => json!(i), Cell::Text(t) => json!(t), _ => Value::Null }))?.collect()).map_err(dberr)
    };
    // R2 is written after the database: if the server stopped in between, the
    // newest files are noted here but not stored. They are sent again.
    let files = list("SELECT id FROM _app_import_files WHERE done > 0 AND done <= (SELECT MAX(done) FROM _app_import_files) - 8")?;
    Ok(json!({"running": true, "by_link": by_link > 0, "file": s.file, "title": s.title, "started_by": s.started_by, "started_at": s.started_at,
        "parts": list("SELECT n FROM _app_import_parts WHERE done = 1 ORDER BY n")?, "files": files}))
}

fn version_of(text: &str) -> Vec<u64> {
    text.split(['.', '-']).map(|n| n.parse().unwrap_or(0)).collect()
}

fn start(app: &mut App, actor: &Actor, body: &str) -> Result<Value, ApiErr> {
    let db = &app.db;
    let b = crate::parse_body(body)?;
    let bad = |why: &str| refuse(422, "invalid_file", format!("This is not a complete Basewright app file: {why}."));
    let m = b.get("manifest").ok_or_else(|| bad("it has no manifest"))?;
    let file = m["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 64).ok_or_else(|| bad("it has no id"))?;
    if m["format"] != FORMAT {
        return Err(bad("the format is another one"));
    }
    if db.is_postgres() {
        return Err(refuse(501, "not_here", "An app can't be imported into PostgreSQL yet. Use a server with its own database file, or Basewright on Cloudflare."));
    }
    if running(db) {
        return if state(db)?.file == file { status(db) } else { Err(busy()) };
    }
    if !app.contract.is_null() || changes::current_version(db) > 0 {
        return Err(refuse(409, "workspace_exists", "This app already has something in it. Import into a new, empty app."));
    }
    let made_by = m["engine"].as_str().unwrap_or_default();
    if m["format_version"] != FORMAT_VERSION || version_of(made_by) > version_of(env!("CARGO_PKG_VERSION")) {
        return Err(refuse(409, "update_first", format!("The file comes from Basewright {made_by}, and this app runs {}. Import it after this app is updated.", env!("CARGO_PKG_VERSION"))));
    }
    let yaml = b.get("contract").and_then(Value::as_str).filter(|y| m["contract_sha256"] == sha(y.as_bytes())).ok_or_else(|| bad("its contract is missing or damaged"))?;
    let contract = changes::parse_and_check(yaml).map_err(|e| refuse(422, "invalid_contract", format!("This version of Basewright can't run the app in the file: {}", e.join("; "))))?;
    let number = |v: &Value| v.as_i64().filter(|n| *n >= 0).ok_or_else(|| bad("its totals are missing"));
    let (records, files, bytes, largest, row) = (number(&m["records"])?, number(&m["files"]["count"])?, number(&m["files"]["bytes"])?, number(&m["files"]["largest"])?, number(&m["largest_row"])?);
    if files > 0 && app.files.is_none() {
        return Err(crate::files::not_configured());
    }
    let mb = |n: i64| format!("{:.1} MB", n as f64 / 1_048_576.0);
    if largest > PIECE_MAX as i64 {
        return Err(refuse(422, "file_too_large", format!("The largest file in the app is {}. An import takes files up to {}.", mb(largest), mb(PIECE_MAX as i64))));
    }
    if row > SMALL_ROW && !db.background() {
        return Err(refuse(422, "row_too_large", format!("The largest record in the app is {}. Cloudflare keeps at most 2 MB in one.", mb(row))));
    }
    let people = people_of(&b, m)?;
    no_account_is_an_employee(db, m)?;
    let mut parts = vec![];
    for p in m["parts"].as_array().ok_or_else(|| bad("it lists no parts"))? {
        let (table, sum) = (p["table"].as_str().unwrap_or_default(), p["sha256"].as_str().unwrap_or_default());
        columns_of(&contract, table).ok_or_else(|| bad(&format!("it holds the unknown table {table}")))?;
        parts.push((table, sum));
    }

    crate::ensure_tables(db, &contract).map_err(|e| refuse(500, "db_error", e))?;
    for ent in entity_names(&contract) {
        if db.query_row(&format!("SELECT COUNT(*) FROM {}", quoted(ent)), [], |r| r.get::<_, i64>(0)).map_err(dberr)? > 0 {
            return Err(refuse(409, "workspace_exists", format!("This app already holds {ent} records. Import into a new, empty app.")));
        }
    }
    limits::records(db, &contract, records, true)?;
    if bytes > 0 {
        limits::upload(db, bytes as usize)?;
    }
    db.transaction(|| {
        db.execute_batch(STATE).map_err(dberr)?;
        let present = table_names(db).map_err(|e| refuse(500, "db_error", e))?;
        let mut earlier = BTreeMap::new();
        for t in TABLES.iter().filter(|t| present.contains(t.name) && !STAGED.contains(&t.name)) {
            let last: i64 = db.query_row(&format!("SELECT COALESCE(MAX(rowid), 0) FROM {}", t.name), [], |r| r.get(0)).map_err(dberr)?;
            earlier.insert(t.name, last);
        }
        db.execute("INSERT INTO _app_import VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![file, m["app"]["title"].as_str(), yaml, json!(people).to_string(), json!(earlier).to_string(), actor.name, crate::now()]).map_err(dberr)?;
        for (n, (table, sum)) in parts.iter().enumerate() {
            db.execute("INSERT INTO _app_import_parts (n, tbl, sha256) VALUES (?1, ?2, ?3)", params![n, *table, *sum]).map_err(dberr)?;
        }
        Ok(())
    }).map_err(dberr)??;
    status(db)
}

/// `people: {"old name": "name here"}`: who the people of the file are here.
fn people_of(b: &Map<String, Value>, m: &Value) -> Result<BTreeMap<String, String>, ApiErr> {
    let field = |why: String| (422, "invalid_people", why, Some("people".to_string()));
    let listed: Vec<&Value> = m["people"].as_array().into_iter().flatten().collect();
    let mut out = BTreeMap::new();
    for (old, new) in b.get("people").and_then(Value::as_object).into_iter().flatten() {
        let new = new.as_str().map(str::trim).unwrap_or_default();
        if !listed.iter().any(|p| p["name"] == *old && p["employee"] != true) {
            return Err(field(format!("The file has no person named {old}")));
        }
        users::check_name(new).map_err(|e| field(format!("{old}: {e}")))?;
        if new != old {
            out.insert(old.clone(), new.to_string());
        }
    }
    let mut names = HashSet::new();
    for p in listed {
        let old = p["name"].as_str().unwrap_or_default();
        let name = out.get(old).map(String::as_str).unwrap_or(old);
        if !names.insert(name.to_string()) {
            return Err(field(format!("Two people can't both be {name}")));
        }
    }
    Ok(out)
}

/// An account with the name of a digital employee would act as that employee:
/// an admin would lose the import, and the app with it.
fn no_account_is_an_employee(db: &Connection, m: &Value) -> Result<(), ApiErr> {
    for p in m["people"].as_array().into_iter().flatten().filter(|p| p["employee"] == true) {
        let name = p["name"].as_str().unwrap_or_default();
        if users::exists(db, name) && !crate::agents::is_bot(db, name) {
            return Err((409, "name_taken", format!("The app has a digital employee named {name}, and so is an account here. Import it into a new, empty app where nobody has that name."), Some("people".to_string())));
        }
    }
    Ok(())
}

fn entity_names(contract: &Value) -> impl Iterator<Item = &String> {
    contract["entities"].as_object().into_iter().flat_map(|e| e.keys())
}

/// The columns an import takes for a table, and those of them that name people.
fn columns_of(contract: &Value, table: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    if table == FILES {
        return Some((FILE_COLUMNS, &[]));
    }
    if let Some(t) = TABLES.iter().find(|t| t.name == table) {
        return Some((t.columns, t.people));
    }
    (!table.starts_with('_') && contract["entities"].get(table).is_some()).then_some((RECORD_COLUMNS, &[]))
}

fn param(v: &Value) -> Option<Param> {
    match v {
        Value::Null => Some(Param::Null),
        Value::String(s) => Some(Param::Text(s.clone())),
        Value::Number(n) => n.as_i64().map(Param::Int),
        _ => None,
    }
}

fn put_part(app: &App, n: i64, body: &str) -> Result<Value, ApiErr> {
    let db = &app.db;
    let run = open_import(db)?;
    let (table, sum, done): (String, String, i64) = db
        .query_row("SELECT tbl, sha256, done FROM _app_import_parts WHERE n = ?1", params![n], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(|_| refuse(404, "not_found", "The file has no such part."))?;
    // sent again after an answer that never arrived
    if done != 0 {
        return Ok(json!({"part": n}));
    }
    if sha(body.as_bytes()) != sum {
        return Err(refuse(422, "damaged_part", format!("Part {n} of the file is damaged. Export the app again.")));
    }
    let contract = changes::parse_and_check(&run.yaml).map_err(|e| refuse(500, "db_error", e.join("; ")))?;
    let invalid = |why: String| refuse(422, "invalid_part", format!("Part {n} of the file ({table}) can't be read: {why}"));
    let (allowed, people) = columns_of(&contract, &table).ok_or_else(|| invalid("unknown table".into()))?;
    let mut lines = body.lines();
    let columns: Vec<String> = serde_json::from_str(lines.next().unwrap_or_default()).map_err(|e| invalid(e.to_string()))?;
    if columns.is_empty() || columns.iter().collect::<HashSet<_>>().len() != columns.len() || columns.iter().any(|c| !allowed.contains(&c.as_str())) {
        return Err(invalid("unknown columns".into()));
    }
    let entity = !table.starts_with('_');
    let users_fields: Vec<&String> = contract["entities"][&table]["fields"].as_object().into_iter().flatten().filter(|(_, d)| d["type"] == "user").map(|(k, _)| k).collect();
    let staged = STAGED.contains(&table.as_str());
    // a table only some hosts have (calendars)
    let absent = !entity && table != FILES && !table_names(db).map_err(|e| refuse(500, "db_error", e))?.contains(&table);
    let target = if table == FILES { "_app_import_files" } else { &table };
    // an AI provider set up here already keeps its settings and its key
    let or = if table == "_model_providers" { "OR IGNORE " } else { "" };
    let insert = format!("INSERT {or}INTO {} ({}) VALUES ({})", quoted(target), columns.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(", "),
        (1..=columns.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", "));
    db.transaction(|| {
        let mut rows = 0i64;
        for line in lines.filter(|_| !absent) {
            let values: Vec<Value> = serde_json::from_str(line).map_err(|e| invalid(e.to_string()))?;
            if values.len() != columns.len() {
                return Err(invalid("a row of another length".into()));
            }
            let mut row: Map<String, Value> = columns.iter().cloned().zip(values).collect();
            for c in people {
                if let Some(new) = row.get(*c).and_then(Value::as_str).and_then(|old| run.people.get(old)) {
                    row.insert(c.to_string(), json!(new));
                }
            }
            if entity {
                let text = row.get("data").and_then(Value::as_str).unwrap_or_default();
                let mut data: Map<String, Value> = serde_json::from_str(text).map_err(|e| invalid(format!("a record: {e}")))?;
                let mut changed = false;
                for f in &users_fields {
                    if let Some(new) = data.get(*f).and_then(Value::as_str).and_then(|old| run.people.get(old)) {
                        data.insert(f.to_string(), json!(new));
                        changed = true;
                    }
                }
                if changed {
                    row.insert("data".into(), json!(Value::Object(data).to_string()));
                }
            }
            if table == FILES && !row.get("id").and_then(Value::as_str).is_some_and(|id| (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())) {
                return Err(invalid("a file without a proper id".into()));
            }
            at_rest(&table, &mut row);
            if staged {
                db.execute("INSERT INTO _app_import_rows (tbl, line) VALUES (?1, ?2)", params![table, Value::Object(row).to_string()]).map_err(dberr)?;
            } else {
                let values = columns.iter().map(|c| param(&row[c])).collect::<Option<Vec<_>>>().ok_or_else(|| invalid("a value of another kind".into()))?;
                db.execute(&insert, values).map_err(|e| invalid(e.to_string()))?;
            }
            rows += 1;
        }
        if entity {
            limits::change(db, &table, rows)?;
            limits::records(db, &contract, rows, false)?;
        }
        if table == FILES {
            // the sizes `put_file` holds each file to
            let total: i64 = db.query_row("SELECT COALESCE(SUM(size), 0) FROM _app_import_files", [], |r| r.get(0)).map_err(dberr)?;
            limits::files_fit(db, total)?;
        }
        db.execute("UPDATE _app_import_parts SET done = 1 WHERE n = ?1", params![n]).map_err(dberr)?;
        Ok(json!({"part": n}))
    }).map_err(dberr)?
}

/// Never due: a send result that waits for the end of the import.
pub(crate) const APPLY_LATER: i64 = 1 << 52;

/// Nothing an import brings acts by itself.
fn at_rest(table: &str, row: &mut Map<String, Value>) {
    let mut set = |column: &str, v: Value| {
        if let Some(old) = row.get_mut(column) {
            *old = v;
        }
    };
    match table {
        "_agents" | "_agent_jobs" => set("enabled", json!(0)),
        "_employee_mail_drafts" => set("pending_version", Value::Null),
        "_sends" => {
            set("due_at", Value::Null);
            // without it, no email that failed for a lost sign-in goes again when someone signs in here
            set("content", Value::Null);
            // The old app may still send these, or has just done so.
            let open = matches!(row.get("state").and_then(Value::as_str), Some("queued" | "sending" | "unknown"));
            if open {
                row.insert("state".into(), json!("failed"));
                row.insert("error".into(), json!("Not sent from here: the app was moved while this email was on its way. Check in the old app whether it was sent, before you send it again."));
            }
            // the record takes in the result once the app is live (`finish`)
            if open || row.get("apply_at").is_some_and(|at| !at.is_null()) {
                row.insert("apply_at".into(), json!(APPLY_LATER));
            }
        }
        _ => {}
    }
}

pub fn put_file(app: &App, actor: &Actor, id: &str, bytes: &[u8]) -> Result<Value, ApiErr> {
    owner(actor)?;
    let db = &app.db;
    open_import(db)?;
    let store = app.files.as_ref().ok_or_else(crate::files::not_configured)?;
    let (sum, size): (String, i64) = db
        .query_row("SELECT sha256, size FROM _app_import_files WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| refuse(404, "not_found", "The import doesn't list this file."))?;
    if bytes.len() as i64 != size || sha(bytes) != sum {
        return Err(refuse(422, "damaged_part", format!("The file {id} in the export is damaged. Export the app again.")));
    }
    store.put(id, bytes).map_err(|e| refuse(500, "file_store_error", format!("could not store the file: {e}")))?;
    db.execute("UPDATE _app_import_files SET done = (SELECT MAX(done) + 1 FROM _app_import_files) WHERE id = ?1", params![id]).map_err(dberr)?;
    Ok(json!({"file": id}))
}

/// The host could not store this file after all. True when it belongs to a
/// running import, which then asks for it again.
pub(crate) fn unstored(db: &Connection, id: &str) -> bool {
    running(db) && db.execute("UPDATE _app_import_files SET done = 0 WHERE id = ?1", params![id]).is_ok_and(|n| n > 0)
}

fn finish(app: &mut App, actor: &Actor) -> Result<Value, ApiErr> {
    let db = &app.db;
    let run = open_import(db)?;
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).map_err(dberr);
    let (parts, files) = (count("SELECT COUNT(*) FROM _app_import_parts WHERE done = 0")?, count("SELECT COUNT(*) FROM _app_import_files WHERE done = 0")?);
    if parts + files > 0 {
        return Err(refuse(409, "import_incomplete", format!("The import still misses {parts} parts and {files} files.")));
    }
    let contract = changes::parse_and_check(&run.yaml).map_err(|e| refuse(500, "db_error", e.join("; ")))?;
    // the usage an app reports comes from these rows, so they must say what was stored
    for (table, id, size) in [("_files", "id", "size"), ("_asset_versions", "file_id", "size"), ("_documents", "file_id", "size"), ("_documents", "pdf_file_id", "pdf_size")] {
        if count(&format!("SELECT COUNT(*) FROM {table} t JOIN _app_import_files f ON f.id = t.{id} WHERE t.{size} IS NULL OR t.{size} <> f.size"))? > 0 {
            return Err(refuse(422, "invalid_file", format!("The sizes in {table} don't fit the files. Export the app again.")));
        }
    }
    limits::after_import(db, Some(0))?;
    // Where there is a disk, the contract is also kept as a file.
    let path = (!cfg!(target_arch = "wasm32") && !app.contract_path.is_empty()).then(|| std::path::PathBuf::from(&app.contract_path));
    if path.as_ref().is_some_and(|p| p.exists()) {
        return Err(refuse(409, "workspace_exists", format!("{} already exists", app.contract_path)));
    }
    let mut written = false;
    let made = db.transaction(|| {
        staged_rows(db, "_contract_versions", |row| {
            let columns = TABLES[0].columns;
            let values = columns.iter().map(|c| param(row.get(*c).unwrap_or(&Value::Null))).collect::<Option<Vec<_>>>().ok_or_else(|| refuse(422, "invalid_file", "a contract version can't be read"))?;
            db.execute(&format!("INSERT INTO _contract_versions ({}) VALUES ({})", columns.join(", "), (1..=columns.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ")), values).map_err(dberr)?;
            Ok(())
        })?;
        if changes::current_yaml(db).as_deref() != Some(&run.yaml) {
            return Err(refuse(422, "invalid_file", "The file's newest contract version is not its contract. Export the app again."));
        }
        let people = add_people(db)?;
        staged_rows(db, "_workspace_appearance", |row| {
            let design = row.get("design").and_then(Value::as_str);
            db.execute("INSERT INTO _workspace_appearance (singleton, design) VALUES (1, ?1) ON CONFLICT (singleton) DO UPDATE SET design = excluded.design", params![design]).map_err(dberr)?;
            Ok(())
        })?;
        // first versions an assistant had suggested for the empty app
        let before = run.earlier.get("_changes").copied().unwrap_or(0);
        let open: Vec<String> = db.prepare("SELECT id FROM _changes WHERE status = 'proposed' AND rowid <= ?1").and_then(|mut s| s.query_map(params![before], |r| r.get(0))?.collect()).map_err(dberr)?;
        for id in open {
            changes::reject(db, &id, &actor.name, "The app was started from an import.")?;
        }
        // worked out for the empty app: they are worked out again below
        for t in ["_automation_settings", "_stored_computed", "_rollup_defs", "_rollup_values"] {
            db.execute(&format!("DELETE FROM {t}"), []).map_err(dberr)?;
        }
        let automations = crate::automations::all(&contract);
        for (name, _) in &automations {
            db.execute("INSERT INTO _automation_settings (name, paused, updated_at, updated_by) VALUES (?1, 1, ?2, ?3)", params![name, crate::now(), actor.name]).map_err(dberr)?;
        }
        crate::audit_checked(db, "_workspace", contract["app"]["name"].as_str().unwrap_or("app"), "import app from a file")?;
        db.execute("UPDATE _sends SET apply_at = ?1 WHERE apply_at = ?2", params![(crate::unix_millis() / 1000) as i64, APPLY_LATER]).map_err(dberr)?;
        let staff = count("SELECT COUNT(*) FROM _agents")?;
        drop_state(db)?;
        // Last, because a running server opens the file as soon as it is there.
        if let Some(path) = &path {
            let io = |e: std::io::Error| refuse(500, "io_error", format!("cannot create {}: {e}", app.contract_path));
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(io)?;
            }
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(io)?;
            written = true;
            std::io::Write::write_all(&mut file, run.yaml.as_bytes()).map_err(io)?;
        }
        Ok(json!({"title": contract["app"]["title"], "people": people, "automations_paused": automations.len(), "employees_off": staff}))
    }).map_err(dberr).and_then(|r| r);
    if made.is_err() && written {
        let _ = std::fs::remove_file(&app.contract_path);
    }
    let made = made?;
    // arms the automations from now and works out what is kept with the records
    crate::ensure_tables(db, &contract).map_err(|e| refuse(500, "db_error", e))?;
    app.contract = contract;
    crate::connectors::sending::wake();
    Ok(made)
}

fn staged_rows(db: &Connection, table: &str, mut f: impl FnMut(&Map<String, Value>) -> Result<(), ApiErr>) -> Result<(), ApiErr> {
    let mut last = 0i64;
    loop {
        // one at a time: a contract with its tests can be large
        let next: Vec<(i64, String)> = db.prepare("SELECT rowid, line FROM _app_import_rows WHERE tbl = ?1 AND rowid > ?2 ORDER BY rowid LIMIT 1")
            .and_then(|mut s| s.query_map(params![table, last], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()).map_err(dberr)?;
        let Some((at, line)) = next.into_iter().next() else { return Ok(()) };
        last = at;
        f(&serde_json::from_str(&line).map_err(|e| refuse(500, "db_error", e.to_string()))?)?;
    }
}

/// Adds the people without a way to sign in yet. Whoever has an account here
/// already keeps it and gets the roles of the file.
fn add_people(db: &Connection) -> Result<i64, ApiErr> {
    let mut added = 0;
    staged_rows(db, "_users", |row| {
        let text = |c: &str| row.get(c).and_then(Value::as_str);
        let name = text("name").unwrap_or_default();
        let role = text("role").and_then(Scope::parse).ok_or_else(|| refuse(422, "invalid_file", format!("The account {name} has an unknown role.")))?;
        users::check_name(name).map_err(|e| refuse(422, "invalid_file", format!("{name}: {e}")))?;
        let n = db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at, roles) VALUES (?1, ?2, '', ?3, 1, ?4, ?5) ON CONFLICT (name) DO UPDATE SET roles = excluded.roles",
            params![name, role.as_str(), if crate::agents::is_bot(db, name) { "!" } else { MOVED }, text("created_at"), text("roles")]).map_err(dberr)?;
        added += n as i64;
        Ok(())
    })?;
    // only the accounts that came along: whoever was here already stays in
    staged_rows(db, "_suspended_users", |row| {
        let name = row.get("name").and_then(Value::as_str).unwrap_or_default();
        db.execute("INSERT INTO _suspended_users (name) SELECT name FROM _users WHERE name = ?1 AND (hash = ?2 OR ?3 = 1) ON CONFLICT DO NOTHING",
            params![name, MOVED, i64::from(crate::agents::is_bot(db, name))]).map_err(dberr)?;
        Ok(())
    })?;
    Ok(added)
}

fn drop_state(db: &Connection) -> Result<(), ApiErr> {
    STATE_TABLES.iter().try_for_each(|t| db.execute_batch(&format!("DROP TABLE {t}")).map_err(dberr))
}

/// Takes out what came in. Stored files go first, some at a time: a host may
/// limit how much one request does. The caller asks again until `left` is 0.
fn cancel(app: &App) -> Result<Value, ApiErr> {
    const AT_ONCE: usize = 200;
    let db = &app.db;
    let run = state(db)?;
    // A file whose storing failed or broke off may be there too.
    let ids: Vec<String> = db.prepare(&format!("SELECT id FROM _app_import_files LIMIT {AT_ONCE}")).and_then(|mut s| s.query_map([], |r| r.get(0))?.collect()).map_err(dberr)?;
    if let Some(store) = &app.files {
        for id in &ids {
            store.delete(id).map_err(|e| refuse(500, "file_store_error", format!("could not remove a file: {e}")))?;
        }
    }
    let contract = changes::parse_and_check(&run.yaml).map_err(|e| refuse(500, "db_error", e.join("; ")))?;
    db.transaction(|| {
        for id in &ids {
            db.execute("DELETE FROM _app_import_files WHERE id = ?1", params![id]).map_err(dberr)?;
        }
        // from now on it can only be cancelled: no part may come in again
        db.execute("UPDATE _app_import SET file = ''", []).map_err(dberr)?;
        let left: i64 = db.query_row("SELECT COUNT(*) FROM _app_import_files", [], |r| r.get(0)).map_err(dberr)?;
        if left == 0 {
            for ent in entity_names(&contract) {
                db.execute_batch(&format!("DROP TABLE IF EXISTS {}", quoted(ent))).map_err(dberr)?;
                db.execute("DELETE FROM _record_counts WHERE entity = ?1", params![ent]).map_err(dberr)?;
            }
            for (table, last) in &run.earlier {
                // people also signed in meanwhile: those lines are later than the import's start
                let until = if table == "_audit" { "at" } else { "NULL" };
                db.execute(&format!("DELETE FROM {table} WHERE rowid > ?1 AND COALESCE({until}, '') < ?2"), params![last, run.started_at]).map_err(dberr)?;
            }
            for t in ["_automation_settings", "_stored_computed", "_rollup_defs", "_rollup_values"] {
                db.execute(&format!("DELETE FROM {t}"), []).map_err(dberr)?;
            }
            drop_state(db)?;
        }
        Ok(json!({"left": left}))
    }).map_err(dberr)?
}
