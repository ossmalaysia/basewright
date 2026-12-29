//! Daily backups of an app on a host without files or threads of its own: the
//! Cloudflare Worker with a second R2 bucket (docs/deploy-cloudflare-worker.md).
//!
//! A backup holds what `app_file::export` writes, so it is restored the way an
//! app is moved: download it and import it into an empty app. In the bucket
//! its pieces lie apart, because one request can't hold them all:
//!
//! - `backups/<name>/contract.yaml` and `backups/<name>/parts/*.jsonl`
//! - `files/<id>`: attachments, assets and kept documents. They never change,
//!   so each is copied once and shared by all backups.
//! - `manifests/<name>.json`, written last. Without it there is no backup.
//!
//! The host asks for one `Step` at a time, carries it out and says so; the
//! place it has reached is in the database, so a backup that broke off goes
//! on. People work on meanwhile. Each table being copied therefore has
//! triggers that keep a row as it was before its first change, and the copy
//! reads those: the backup shows the app at the one moment it began.
use crate::app_file::{self, cell, quoted, sha, table_names, FILES, FILE_COLUMNS, PART_BYTES, PART_ROWS, RECORD_COLUMNS, TABLES};
use crate::auth::Actor;
use crate::db::{Cell, Db as Connection, OptionalExtension};
use crate::{changes, params, ApiErr, App};
use serde_json::{json, Value};
use std::cell::{Cell as Flag, RefCell};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

pub const DOWNLOAD_PATH: &str = "/api/v1/backups/download";
pub const PATH: &str = "/api/v1/backups";
const ENGINE: &str = env!("CARGO_PKG_VERSION");
const DAY: i64 = 86_400_000;
/// After so many failures in a row the admins are told.
const TELL_AFTER: i64 = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Minutes after midnight in the app's time zone.
    pub minute: i64,
    /// How many days' backups are kept.
    pub keep: usize,
}

impl Settings {
    /// `BASEWRIGHT_BACKUP_TIME` (01:00) and `BASEWRIGHT_BACKUP_KEEP` (30).
    pub fn load(setting: impl Fn(&str) -> Option<String>, warn: impl Fn(&str)) -> Self {
        let mut out = Settings { minute: 60, keep: 30 };
        if let Some(text) = setting("BASEWRIGHT_BACKUP_TIME").filter(|t| !t.trim().is_empty()) {
            let time = text.trim().split_once(':').and_then(|(h, m)| Some((h.parse::<u8>().ok()?, m.parse::<u8>().ok()?)));
            match time.filter(|(h, m)| *h < 24 && *m < 60) {
                Some((h, m)) => out.minute = h as i64 * 60 + m as i64,
                None => warn("BASEWRIGHT_BACKUP_TIME must be HH:MM; using 01:00"),
            }
        }
        if let Some(text) = setting("BASEWRIGHT_BACKUP_KEEP").filter(|t| !t.trim().is_empty()) {
            match text.trim().parse::<usize>().ok().filter(|n| (1..=365).contains(n)) {
                Some(n) => out.keep = n,
                None => warn("BASEWRIGHT_BACKUP_KEEP must be 1 to 365 days; using 30"),
            }
        }
        out
    }
}

/// A finished backup, as the bucket lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    pub name: String,
    pub created_at: String,
    pub size: i64,
    pub records: i64,
    pub files: i64,
}

thread_local! {
    static SETTINGS: Flag<Option<Settings>> = const { Flag::new(None) };
    static LISTED: RefCell<Result<Vec<Kept>, ()>> = const { RefCell::new(Ok(vec![])) };
    static ASKED: Flag<bool> = const { Flag::new(false) };
}

/// The host keeps backups. Without this call it has none.
pub fn configure(settings: Option<Settings>) {
    SETTINGS.set(settings);
}
pub fn enabled() -> bool {
    SETTINGS.get().is_some()
}
/// What the bucket holds, for the request that is about to be handled.
pub fn set_listed(list: Result<Vec<Kept>, ()>) {
    LISTED.with(|l| *l.borrow_mut() = list);
}
/// Did this request ask for a backup now? The host then sets its alarm.
pub fn take_asked() -> bool {
    ASKED.take()
}

const DDL: &str = "
CREATE TABLE IF NOT EXISTS _backup_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS _backup_files (id TEXT PRIMARY KEY, sha256 TEXT NOT NULL, size INTEGER NOT NULL, last TEXT NOT NULL);";
/// These exist only while a backup is made.
const RUN_DDL: &str = "
CREATE TABLE _backup_run (singleton INTEGER PRIMARY KEY, name TEXT NOT NULL, engine TEXT NOT NULL, started INTEGER NOT NULL, contract TEXT NOT NULL, warnings TEXT NOT NULL, phase INTEGER NOT NULL DEFAULT 0, place INTEGER, seen INTEGER NOT NULL DEFAULT 0, largest INTEGER NOT NULL DEFAULT 0);
CREATE TABLE _backup_tables (n INTEGER PRIMARY KEY, tbl TEXT NOT NULL, rows INTEGER NOT NULL);
CREATE TABLE _backup_parts (n INTEGER PRIMARY KEY, tbl TEXT NOT NULL, rows INTEGER NOT NULL, size INTEGER NOT NULL, sha256 TEXT NOT NULL);
CREATE TABLE _backup_people (n INTEGER PRIMARY KEY, person TEXT NOT NULL);
CREATE TABLE _backup_wanted (n INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, missing INTEGER NOT NULL DEFAULT 0);";
const RUN_TABLES: [&str; 5] = ["_backup_run", "_backup_tables", "_backup_parts", "_backup_people", "_backup_wanted"];
/// A row as it was when the backup began; `_gone` for a row that wasn't there.
const OLD: &str = "_backup_old_";

// what a backup is doing (`_backup_run.phase`)
const CONTRACT: i64 = 0;
const ROWS: i64 = 1;
const LOOK: i64 = 2;
const COPY: i64 = 3;
const LIST: i64 = 4;
const MANIFEST: i64 = 5;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch(DDL).map_err(err)
}
fn has(db: &Connection, table: &str) -> Result<bool, String> {
    db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", params![table], |r| r.get::<_, i64>(0)).map(|n| n > 0).map_err(err)
}
fn meta(db: &Connection, key: &str) -> Result<Option<String>, String> {
    db.query_row("SELECT value FROM _backup_meta WHERE key = ?1", params![key], |r| r.get(0)).optional().map_err(err)
}
fn number(db: &Connection, key: &str) -> Result<Option<i64>, String> {
    Ok(meta(db, key)?.and_then(|v| v.parse().ok()))
}
fn set(db: &Connection, key: &str, value: impl ToString) -> Result<(), String> {
    db.execute("INSERT INTO _backup_meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, value.to_string()]).map(|_| ()).map_err(err)
}
fn unset(db: &Connection, key: &str) -> Result<(), String> {
    db.execute("DELETE FROM _backup_meta WHERE key = ?1", params![key]).map(|_| ()).map_err(err)
}
fn in_one<T>(db: &Connection, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    db.transaction(f).map_err(err)?
}

struct Run {
    name: String,
    engine: String,
    started: i64,
    contract: String,
    warnings: Vec<String>,
    phase: i64,
    /// The last row copied of the table in hand.
    place: Option<i64>,
    seen: i64,
    largest: i64,
}

fn run(db: &Connection) -> Result<Option<Run>, String> {
    if !has(db, "_backup_run")? {
        return Ok(None);
    }
    db.query_row("SELECT name, engine, started, contract, warnings, phase, place, seen, largest FROM _backup_run", [], |r| {
        Ok(Run { name: r.get(0)?, engine: r.get(1)?, started: r.get(2)?, contract: r.get(3)?, warnings: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(), phase: r.get(5)?, place: r.get(6)?, seen: r.get(7)?, largest: r.get(8)? })
    }).optional().map_err(err)
}

/// The start of a backup's name: `2026-12-29T050000Z`.
fn moment(at: &str) -> String {
    format!("{}T{}Z", &at[..10], at[11..19].replace(':', ""))
}
fn some_letters() -> String {
    let id = crate::new_id();
    id[id.len() - 6..].into()
}

/// Which backups in the bucket this app made. Another app may use the bucket
/// too: someone whose app no longer opens gets at its backups that way.
pub struct Owner {
    /// Between the time and the last letters of the names.
    mark: String,
    /// The times of backups this app made before names had a mark.
    before: Vec<String>,
}

impl Owner {
    pub fn of(db: &Connection) -> Result<Owner, String> {
        ensure(db)?;
        if let Some(mark) = meta(db, "mark")? {
            let before = meta(db, "before_mark")?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            return Ok(Owner { mark, before });
        }
        let runs: Vec<Value> = meta(db, "runs")?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let made = runs.iter().filter(|r| r["error"].is_null()).filter_map(|r| r["created_at"].as_str()).map(moment);
        let unfinished = run(db)?.map(|r| moment(&crate::iso(r.started as u64)));
        let owner = Owner { mark: some_letters(), before: made.chain(unfinished).collect() };
        set(db, "before_mark", json!(owner.before))?;
        set(db, "mark", &owner.mark)?;
        Ok(owner)
    }
    pub fn made(&self, name: &str) -> bool {
        let mut parts = name.splitn(2, "Z-");
        let (at, rest) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        match rest.split_once('-') {
            Some((mark, _)) => mark == self.mark,
            None => self.before.iter().any(|b| b.strip_suffix('Z') == Some(at)),
        }
    }
}

/// The next time the daily backup is due after `now`.
fn next_slot(contract: &Value, minute: i64, now: i64) -> i64 {
    let shift = crate::timezone_offset(contract).unwrap_or(0) as i64 * 60_000 - minute * 60_000;
    ((now + shift).div_euclid(DAY) + 1) * DAY - shift
}

/// When the host should next call `step`, in milliseconds since 1970. An app
/// that never had a backup gets its first at once.
pub fn next_due(db: &Connection, contract: &Value) -> Option<u64> {
    SETTINGS.get()?;
    if contract.is_null() {
        return None;
    }
    let due = || -> Result<i64, String> {
        ensure(db)?;
        if let Some(at) = number(db, "retry_at")? {
            return Ok(at);
        }
        if run(db)?.is_some() || meta(db, "asked")?.is_some() {
            return Ok(0);
        }
        Ok(number(db, "next_at")?.unwrap_or(0))
    };
    match due() {
        Ok(at) => Some(at.max(0) as u64),
        Err(e) => {
            crate::log_diagnostic(&format!("cannot read when the next backup is due: {e}"));
            None
        }
    }
}

/// Takes out what a backup in the making keeps in the database.
fn drop_run(db: &Connection) -> Result<(), String> {
    let names = |kind: &str, prefix: &str| -> Result<Vec<String>, String> {
        db.prepare("SELECT name FROM sqlite_master WHERE type = ?1 AND substr(name, 1, ?2) = ?3")
            .and_then(|mut s| s.query_map(params![kind, prefix.len(), prefix], |r| r.get(0))?.collect()).map_err(err)
    };
    for t in names("trigger", OLD)? {
        db.execute_batch(&format!("DROP TRIGGER {}", quoted(&t))).map_err(err)?;
    }
    for t in names("table", OLD)? {
        db.execute_batch(&format!("DROP TABLE {}", quoted(&t))).map_err(err)?;
    }
    RUN_TABLES.iter().try_for_each(|t| db.execute_batch(&format!("DROP TABLE IF EXISTS {t}")).map_err(err))
}

fn columns_of(table: &str) -> &'static [&'static str] {
    TABLES.iter().find(|t| t.name == table).map_or(RECORD_COLUMNS, |t| t.columns)
}

/// From now on `table` keeps each row it changes as it was.
fn watch(db: &Connection, table: &str) -> Result<(), String> {
    let old = quoted(&format!("{OLD}{table}"));
    let on = quoted(table);
    let columns: Vec<String> = columns_of(table).iter().map(|c| quoted(c)).collect();
    let list = columns.join(", ");
    let was: Vec<String> = columns.iter().map(|c| format!("OLD.{c}")).collect();
    let first = |row: &str| format!("WHERE NOT EXISTS (SELECT 1 FROM {old} WHERE _row = {row}.rowid)");
    let keep = format!("INSERT INTO {old} (_row, _gone, {list}) SELECT OLD.rowid, 0, {} {};", was.join(", "), first("OLD"));
    let new = format!("INSERT INTO {old} (_row, _gone) SELECT NEW.rowid, 1 {};", first("NEW"));
    let trigger = |kind: &str| quoted(&format!("{OLD}{kind}_{table}"));
    // one statement at a time: a trigger holds semicolons of its own
    for sql in [
        format!("CREATE TABLE {old} (_row INTEGER PRIMARY KEY, _gone INTEGER NOT NULL, {list})"),
        format!("CREATE TRIGGER {} AFTER INSERT ON {on} BEGIN {new} END", trigger("i")),
        format!("CREATE TRIGGER {} AFTER UPDATE ON {on} BEGIN {keep} {new} END", trigger("u")),
        format!("CREATE TRIGGER {} AFTER DELETE ON {on} BEGIN {keep} END", trigger("d")),
    ] {
        db.execute_batch(&sql).map_err(|e| format!("{table}: {e}"))?;
    }
    Ok(())
}

fn unwatch(db: &Connection, table: &str) -> Result<(), String> {
    for kind in ["i", "u", "d"] {
        db.execute_batch(&format!("DROP TRIGGER IF EXISTS {}", quoted(&format!("{OLD}{kind}_{table}")))).map_err(err)?;
    }
    db.execute_batch(&format!("DROP TABLE IF EXISTS {}", quoted(&format!("{OLD}{table}")))).map_err(err)
}

/// Begins a backup of the app as it is now.
fn begin(db: &Connection, settings: Settings, now: i64) -> Result<(), String> {
    in_one(db, || {
        // before the run it may claim is gone
        let owner = Owner::of(db)?;
        drop_run(db)?;
        db.execute_batch(RUN_DDL).map_err(err)?;
        let yaml = changes::read_current_yaml(db).map_err(err)?.ok_or("this app has nothing in it yet")?;
        let contract = changes::parse_and_check(&yaml).map_err(|e| e.join("; "))?;
        let present = table_names(db)?;
        let entities = contract["entities"].as_object().into_iter().flatten().map(|(name, _)| name.as_str());
        let tables: Vec<&str> = entities.chain(TABLES.iter().map(|t| t.name).filter(|t| present.contains(*t))).collect();
        for (n, table) in tables.into_iter().enumerate() {
            let rows: i64 = db.query_row(&format!("SELECT COUNT(*) FROM {}", quoted(table)), [], |r| r.get(0)).map_err(|e| format!("{table}: {e}"))?;
            if rows > 0 {
                watch(db, table)?;
                db.execute("INSERT INTO _backup_tables (n, tbl, rows) VALUES (?1, ?2, ?3)", params![n, table, rows]).map_err(err)?;
            }
        }
        let warnings = app_file::warnings_of(db, &contract, &present)?;
        // sorted by time, then whose it is, and nobody can guess the name of another app's backup
        let name = format!("{}-{}-{}", moment(&crate::iso(now as u64)), owner.mark, some_letters());
        db.execute("INSERT INTO _backup_run (singleton, name, engine, started, contract, warnings) VALUES (1, ?1, ?2, ?3, ?4, ?5)",
            params![name, ENGINE, now, yaml, json!(warnings).to_string()]).map_err(err)?;
        set(db, "next_at", next_slot(&contract, settings.minute, now))?;
        unset(db, "asked")
    })
}

/// One thing for the host to do. After it is done the host calls `done`,
/// `looked` or `copied` with what came of it, then `step` again.
#[derive(Debug)]
pub enum Step {
    /// Nothing is due.
    Idle,
    /// Write these bytes at this key.
    Put { key: String, bytes: Vec<u8>, then: Then },
    /// List every object under `files/`, for `looked`.
    Look,
    /// Copy this stored file to `files/<id>` if it is `sound`, then say `copied`.
    Copy { id: String },
    /// Write the manifest with these facts beside it. Then the backup exists: call `finished`.
    Finish { key: String, bytes: Vec<u8>, facts: Kept },
}

/// What `done` notes once the bytes are in the bucket.
#[derive(Debug)]
pub struct Then {
    run: String,
    part: Option<Part>,
}
#[derive(Debug)]
struct Part {
    table: String,
    rows: i64,
    size: i64,
    sha256: String,
    place: i64,
    largest: i64,
    people: Vec<Value>,
    files: Vec<String>,
}

fn part_step(db: &Connection, run: &Run, table: &str, columns: &[&str], place: i64, rows: Vec<Vec<Value>>) -> Result<Step, String> {
    let (mut people, mut files) = (vec![], vec![]);
    if let Some(t) = TABLES.iter().find(|t| t.name == table) {
        rows.iter().for_each(|r| app_file::mentions(db, t, r, &mut people, &mut files));
    }
    let text = app_file::part_text(columns, &rows);
    let n: i64 = db.query_row("SELECT COUNT(*) FROM _backup_parts", [], |r| r.get(0)).map_err(err)?;
    let largest = text.lines().skip(1).map(str::len).max().unwrap_or(0) as i64;
    let part = Part { table: table.into(), rows: rows.len() as i64, size: text.len() as i64, sha256: sha(text.as_bytes()), place, largest, people, files };
    Ok(Step::Put { key: format!("backups/{}/parts/{n:06}.jsonl", run.name), bytes: text.into_bytes(), then: Then { run: run.name.clone(), part: Some(part) } })
}

/// The next rows of a table as they were when the backup began, and the place of the last.
fn old_rows(db: &Connection, table: &str, after: i64) -> Result<Option<(i64, Vec<Vec<Value>>)>, String> {
    let columns: Vec<String> = columns_of(table).iter().map(|c| quoted(c)).collect();
    let (on, old) = (quoted(table), quoted(&format!("{OLD}{table}")));
    let both = |what: &str, until: &str| format!(
        "SELECT rowid AS _row, {what} FROM {on} AS t WHERE rowid > ?1{} AND NOT EXISTS (SELECT 1 FROM {old} AS o WHERE o._row = t.rowid)
         UNION ALL SELECT _row, {what} FROM {old} WHERE _row > ?1{} AND _gone = 0 ORDER BY 1",
        until.replace("PLACE", "rowid"), until.replace("PLACE", "_row"));
    // sizes first, so that no more than one part is ever in memory
    let size: Vec<String> = columns.iter().map(|c| format!("COALESCE(LENGTH({c}), 4)")).collect();
    let sizes: Vec<(i64, i64)> = db.prepare(&format!("{} LIMIT {PART_ROWS}", both(&size.join(" + "), "")))
        .and_then(|mut s| s.query_map(params![after], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()).map_err(|e| format!("{table}: {e}"))?;
    let (mut last, mut total) = (None, 0);
    for (place, size) in sizes {
        total += size;
        if last.is_some() && total > PART_BYTES as i64 {
            break;
        }
        last = Some(place);
    }
    let Some(last) = last else { return Ok(None) };
    let rows: Vec<Vec<Cell>> = db.prepare(&both(&columns.join(", "), " AND PLACE <= ?2"))
        .and_then(|mut s| s.query_map(params![after, last], |r| Ok(r.0.clone()))?.collect()).map_err(|e| format!("{table}: {e}"))?;
    Ok(Some((last, rows.into_iter().map(|r| r.into_iter().skip(1).map(cell).collect()).collect())))
}

fn enter(db: &Connection, phase: i64) -> Result<(), String> {
    db.execute("UPDATE _backup_run SET phase = ?1, place = NULL, seen = 0", params![phase]).map(|_| ()).map_err(err)
}

/// Is there work now? The host asks before it takes some steps, and says
/// `rest` after them. If it never did, it crashed in the middle: that counts as
/// a failure and waits its turn, so a backup that can't be made never stands
/// in the way of the automations that share the alarm.
pub fn start(db: &Connection, contract: &Value, now: u64) -> Result<bool, String> {
    if next_due(db, contract).is_none_or(|at| at > now) {
        return Ok(false);
    }
    if meta(db, "at_work")?.is_some() {
        rest(db)?;
        failed(db, "the server stopped in the middle", now)?;
        return Ok(false);
    }
    set(db, "at_work", 1)?;
    unset(db, "retry_at")?;
    Ok(true)
}
pub fn rest(db: &Connection) -> Result<(), String> {
    unset(db, "at_work")
}

/// What to do next. Begins a backup when one is due.
pub fn step(db: &Connection, contract: &Value, now: u64) -> Result<Step, String> {
    let now = now as i64;
    let Some(settings) = SETTINGS.get() else { return Ok(Step::Idle) };
    let given_up = |r: &Run| -> Result<bool, String> { Ok(r.engine != ENGINE || number(db, "next_at")?.is_some_and(|at| at <= now)) };
    let current = match run(db)? {
        // another version may lay out its tables differently, and a day later a new backup is due anyway
        Some(r) if given_up(&r)? => None,
        other => other,
    };
    if current.is_none() {
        if next_due(db, contract).is_none_or(|at| at as i64 > now) {
            return Ok(Step::Idle);
        }
        set(db, "attempt_at", now)?;
        begin(db, settings, now)?;
    }
    // each round answers or goes on to a later phase or table
    loop {
        let run = run(db)?.ok_or("the backup is gone")?;
        match run.phase {
            CONTRACT => return Ok(Step::Put {
                key: format!("backups/{}/contract.yaml", run.name), bytes: run.contract.clone().into_bytes(), then: Then { run: run.name, part: None },
            }),
            ROWS => {
                let table: Option<(i64, String, i64)> = db.query_row("SELECT n, tbl, rows FROM _backup_tables ORDER BY n LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(err)?;
                let Some((n, table, rows)) = table else {
                    enter(db, LOOK)?;
                    continue;
                };
                if let Some((place, some)) = old_rows(db, &table, run.place.unwrap_or(i64::MIN))? {
                    return part_step(db, &run, &table, columns_of(&table), place, some);
                }
                if run.seen != rows {
                    return Err(format!("{table}: read {} of {rows} rows", run.seen));
                }
                in_one(db, || {
                    unwatch(db, &table)?;
                    db.execute("DELETE FROM _backup_tables WHERE n = ?1", params![n]).map_err(err)?;
                    enter(db, ROWS)
                })?;
            }
            LOOK => return Ok(Step::Look),
            COPY => {
                let id: Option<String> = db.query_row("SELECT w.id FROM _backup_wanted w LEFT JOIN _backup_files f ON f.id = w.id WHERE f.id IS NULL AND w.missing = 0 ORDER BY w.n LIMIT 1", [], |r| r.get(0)).optional().map_err(err)?;
                match id {
                    Some(id) => return Ok(Step::Copy { id }),
                    None => enter(db, LIST)?,
                }
            }
            LIST => {
                let files: Vec<(i64, Vec<Value>)> = db.prepare(&format!("SELECT w.n, f.id, f.sha256, f.size FROM _backup_wanted w JOIN _backup_files f ON f.id = w.id WHERE w.missing = 0 AND w.n > ?1 ORDER BY w.n LIMIT {PART_ROWS}"))
                    .and_then(|mut s| s.query_map(params![run.place.unwrap_or(0)], |r| Ok((r.get(0)?, r.0.iter().skip(1).cloned().map(cell).collect())))?.collect()).map_err(err)?;
                match files.last() {
                    Some((place, _)) => {
                        let place = *place;
                        return part_step(db, &run, FILES, FILE_COLUMNS, place, files.into_iter().map(|(_, f)| f).collect());
                    }
                    None => enter(db, MANIFEST)?,
                }
            }
            _ => return manifest(db, &run),
        }
    }
}

fn manifest(db: &Connection, run: &Run) -> Result<Step, String> {
    let contract = changes::parse_and_check(&run.contract).map_err(|e| e.join("; "))?;
    let lines = |sql: &str| -> Result<Vec<Value>, String> {
        db.prepare(sql).and_then(|mut s| s.query_map([], |r| Ok(serde_json::from_str(&r.get::<_, String>(0)?).unwrap_or_default()))?.collect()).map_err(err)
    };
    let parts = lines("SELECT json_object('table', tbl, 'rows', rows, 'size', size, 'sha256', sha256) FROM _backup_parts ORDER BY n")?;
    let people = lines("SELECT person FROM _backup_people ORDER BY n")?;
    let missing: Vec<String> = db.prepare("SELECT id FROM _backup_wanted WHERE missing = 1 ORDER BY n").and_then(|mut s| s.query_map([], |r| r.get(0))?.collect()).map_err(err)?;
    let mut warnings = run.warnings.clone();
    if !missing.is_empty() {
        warnings.push(format!("{} files could not be read from this server's storage, so they are not in the export: {}", missing.len(), missing.iter().take(10).cloned().collect::<Vec<_>>().join(", ")));
    }
    let (count, bytes, largest): (i64, i64, i64) = db.query_row("SELECT COUNT(*), COALESCE(SUM(f.size), 0), COALESCE(MAX(f.size), 0) FROM _backup_wanted w JOIN _backup_files f ON f.id = w.id WHERE w.missing = 0", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?;
    let sum = |key: &str, all: bool| -> i64 { parts.iter().filter(|p| all || p["table"].as_str().is_some_and(|t| !t.starts_with('_'))).filter_map(|p| p[key].as_i64()).sum() };
    let created_at = crate::iso(run.started as u64);
    let facts = Kept { name: run.name.clone(), created_at: created_at.clone(), size: bytes + sum("size", true), records: sum("rows", false), files: count };
    let manifest = json!({
        "format": app_file::FORMAT, "format_version": app_file::FORMAT_VERSION, "id": run.name, "engine": ENGINE, "created_at": created_at,
        "app": {"name": contract["app"]["name"], "title": contract["app"]["title"]}, "contract_sha256": sha(run.contract.as_bytes()), "contract_size": run.contract.len(),
        "records": facts.records, "files": {"count": count, "bytes": bytes, "largest": largest}, "largest_row": run.largest,
        "people": people, "parts": parts, "warnings": warnings,
    });
    Ok(Step::Finish { key: format!("manifests/{}.json", run.name), bytes: manifest.to_string().into_bytes(), facts })
}

fn still(db: &Connection, name: &str) -> Result<Run, String> {
    run(db)?.filter(|r| r.name == name).ok_or_else(|| "another backup began meanwhile".into())
}

/// The bytes of a `Put` are in the bucket.
pub fn done(db: &Connection, then: Then) -> Result<(), String> {
    in_one(db, || {
        let run = still(db, &then.run)?;
        let Some(p) = &then.part else { return enter(db, ROWS) };
        db.execute("INSERT INTO _backup_parts (n, tbl, rows, size, sha256) SELECT COUNT(*), ?1, ?2, ?3, ?4 FROM _backup_parts", params![p.table, p.rows, p.size, p.sha256]).map_err(err)?;
        for person in &p.people {
            db.execute("INSERT INTO _backup_people (person) VALUES (?1)", params![person.to_string()]).map_err(err)?;
        }
        for id in &p.files {
            db.execute("INSERT INTO _backup_wanted (id) VALUES (?1) ON CONFLICT (id) DO NOTHING", params![id]).map_err(err)?;
        }
        db.execute("UPDATE _backup_run SET place = ?1, seen = seen + ?2, largest = ?3", params![p.place, p.rows, run.largest.max(p.largest)]).map(|_| ()).map_err(err)
    })
}

/// The files the bucket holds and their sizes. One that was noted as copied
/// but isn't there, or not whole, is copied again: so each backup checks them all.
pub fn looked(db: &Connection, stored: &HashMap<String, i64>) -> Result<(), String> {
    let noted: Vec<(String, i64)> = db.prepare("SELECT id, size FROM _backup_files").and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()).map_err(err)?;
    in_one(db, || {
        for (id, _) in noted.iter().filter(|(id, size)| stored.get(id) != Some(size)) {
            db.execute("DELETE FROM _backup_files WHERE id = ?1", params![id]).map_err(err)?;
        }
        enter(db, COPY)
    })
}

/// Is this what the app noted about the file? If not, or if (`None`) the app's
/// own storage doesn't have it, the backup goes on without it. Asked before
/// the file is written.
pub fn sound(db: &Connection, id: &str, bytes: Option<&[u8]>) -> Result<bool, String> {
    // An import refuses a file of another size, so such a one is better reported as missing.
    let wrong = |b: &[u8]| -> Result<bool, String> {
        db.query_row("SELECT EXISTS (SELECT 1 FROM _files WHERE id = ?1 AND (size <> ?2 OR sha256 <> ?3))
            OR EXISTS (SELECT 1 FROM _asset_versions WHERE file_id = ?1 AND (size <> ?2 OR sha256 <> ?3))
            OR EXISTS (SELECT 1 FROM _documents WHERE file_id = ?1 AND size <> ?2) OR EXISTS (SELECT 1 FROM _documents WHERE pdf_file_id = ?1 AND pdf_size <> ?2)",
            params![id, b.len(), sha(b)], |r| r.get::<_, i64>(0)).map(|n| n != 0).map_err(err)
    };
    match bytes {
        Some(b) if !wrong(b)? => Ok(true),
        _ => {
            db.execute("UPDATE _backup_wanted SET missing = 1 WHERE id = ?1", params![id]).map_err(err)?;
            Ok(false)
        }
    }
}

/// The file is in the bucket. Never said before it is: after a crash the backup
/// goes on from here, and would take a file for copied that never arrived.
pub fn copied(db: &Connection, id: &str, bytes: &[u8]) -> Result<(), String> {
    let run = run(db)?.ok_or("the backup is gone")?;
    db.execute("INSERT INTO _backup_files (id, sha256, size, last) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (id) DO NOTHING", params![id, sha(bytes), bytes.len(), run.name]).map(|_| ()).map_err(err)
}

/// The manifest is in the bucket: the backup exists.
pub fn finished(db: &Connection, facts: &Kept, now: u64) -> Result<(), String> {
    in_one(db, || {
        let run = still(db, &facts.name)?;
        db.execute("UPDATE _backup_files SET last = ?1 WHERE id IN (SELECT id FROM _backup_wanted)", params![run.name]).map_err(err)?;
        let missing: i64 = db.query_row("SELECT COUNT(*) FROM _backup_wanted WHERE missing = 1", [], |r| r.get(0)).map_err(err)?;
        drop_run(db)?;
        if number(db, "failures")?.unwrap_or(0) >= TELL_AFTER {
            tell(db, "Backups are working again", now)?;
        }
        for key in ["failures", "error"] {
            unset(db, key)?;
        }
        set(db, "success_at", run.started)?;
        set(db, "size", facts.size)?;
        set(db, "missing", missing)?;
        set(db, "took", (now as i64 - run.started).max(0))?;
        note_run(db, run.started, None)
    })
}

/// A step failed. The backup goes on from the same place later.
pub fn failed(db: &Connection, why: &str, now: u64) -> Result<(), String> {
    ensure(db)?;
    in_one(db, || {
        let n = number(db, "failures")?.unwrap_or(0) + 1;
        let minutes = [1, 5, 15, 30].get(n as usize - 1).copied().unwrap_or(60);
        unset(db, "at_work")?;
        set(db, "failures", n)?;
        set(db, "error", why)?;
        set(db, "retry_at", now as i64 + minutes * 60_000)?;
        if n == TELL_AFTER {
            tell(db, "Backup failed", now)?;
        }
        note_run(db, now as i64, Some("Backup failed. It is tried again by itself."))
    })
}

fn note_run(db: &Connection, at: i64, error: Option<&str>) -> Result<(), String> {
    let mut runs: Vec<Value> = meta(db, "runs")?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    runs.insert(0, json!({"created_at": crate::iso(at as u64), "error": error}));
    runs.truncate(20);
    set(db, "runs", json!(runs))
}

fn tell(db: &Connection, title: &str, now: u64) -> Result<(), String> {
    db.execute("INSERT INTO _notifications (id, \"user\", title, body, url, created_at) SELECT ?1 || name, name, ?2, 'Open Settings > Backups for details.', '#/Backups', ?3 FROM _users WHERE role = 'owner' ON CONFLICT (id) DO NOTHING",
        params![format!("backup-{now}-"), title, crate::iso(now)]).map(|_| ()).map_err(err)
}

/// Which of the app's own backups stay: all of the newest day, and of each
/// day before it the last one, for as many days as are kept. So pressing
/// "Back up now" often never pushes the older days out.
pub fn kept(all: &[Kept]) -> HashSet<String> {
    let days = SETTINGS.get().map_or(usize::MAX, |s| s.keep);
    let mut names: Vec<&str> = all.iter().map(|k| k.name.as_str()).collect();
    names.sort_unstable_by(|a, b| b.cmp(a));
    let day = |name: &str| name.get(..10).unwrap_or(name).to_string();
    let newest = names.first().map(|n| day(n));
    let mut seen = HashSet::new();
    names.into_iter().filter(|n| {
        let d = day(n);
        let first = seen.insert(d.clone());
        seen.len() <= days && (first || Some(d) == newest)
    }).map(String::from).collect()
}

/// Files that no backup from `oldest` on needs any more, some at a time.
pub fn unneeded(db: &Connection, oldest: &str) -> Result<Vec<String>, String> {
    db.prepare("SELECT id FROM _backup_files WHERE last < ?1 LIMIT 500").and_then(|mut s| s.query_map(params![oldest], |r| r.get(0))?.collect()).map_err(err)
}
/// Before they are deleted from the bucket: a file noted as copied must be there.
pub fn forget(db: &Connection, ids: &[String]) -> Result<(), String> {
    in_one(db, || ids.iter().try_for_each(|id| db.execute("DELETE FROM _backup_files WHERE id = ?1", params![id]).map(|_| ()).map_err(err)))
}

// ---- what people see

fn refusal(status: u16, code: &'static str, message: &str) -> ApiErr {
    (status, code, message.into(), None)
}

/// `/api/v1/backups...` where the host keeps the backups (`enabled`).
pub fn route(app: &App, actor: &Actor, method: &str, rest: &[&str], query: &str) -> Result<Value, ApiErr> {
    let broken = |e: String| refusal(500, "db_error", &e);
    let db = &app.db;
    ensure(db).map_err(broken)?;
    match (method, rest) {
        ("GET", []) => {
            crate::need(actor, crate::auth::Scope::Build)?;
            status(app).map_err(broken)
        }
        ("POST", ["run"]) => {
            crate::need(actor, crate::auth::Scope::Owner)?;
            if app.contract.is_null() {
                return Err(refusal(409, "empty_app", "There is nothing to back up yet."));
            }
            if run(db).map_err(broken)?.is_none() {
                set(db, "asked", 1).map_err(broken)?;
            }
            // one that failed is tried again now, not after its pause
            unset(db, "retry_at").map_err(broken)?;
            ASKED.set(true);
            Ok(json!({"started": true}))
        }
        ("GET", ["download"]) => {
            app_file::owner(actor)?;
            let value = |key: &str| query.split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='));
            let found = LISTED.with(|l| l.borrow().iter().flatten().find(|k| Some(k.name.as_str()) == value("name")).cloned());
            let k = found.ok_or_else(|| refusal(404, "not_found", "This backup does not exist any more."))?;
            // the host fetches a large one in several requests
            if value("from").and_then(|n| n.parse::<usize>().ok()).unwrap_or(0) == 0 {
                crate::audit_checked(db, "_workspace", app.contract["app"]["name"].as_str().unwrap_or("app"), "download a backup")?;
            }
            Ok(json!({"name": k.name, "file": app_file::file_name(&app.contract).replace(&crate::now()[..10], &k.name)}))
        }
        _ => Err(refusal(409, "unavailable", "Whoever runs this server sets when backups are made and how many are kept.")),
    }
}

fn status(app: &App) -> Result<Value, String> {
    let db = &app.db;
    let s = SETTINGS.get().unwrap_or(Settings { minute: 0, keep: 0 });
    let time = |key: &str| -> Result<Option<String>, String> { Ok(number(db, key)?.map(|at| crate::iso(at.max(0) as u64))) };
    let (list, list_error) = LISTED.with(|l| match &*l.borrow() {
        Ok(all) => (all.clone(), None),
        Err(()) => (vec![], Some("Cannot list backups. Try again in a moment.")),
    });
    let mut list = list;
    list.sort_by(|a, b| b.name.cmp(&a.name));
    let missing = number(db, "missing")?.unwrap_or(0);
    let last_error = match meta(db, "error")? {
        Some(_) => Some("The last backup failed. It is tried again by itself.".to_string()),
        None if missing > 0 => Some(format!("{missing} files are missing from this app's own storage, so they are not in the last backup.")),
        None => None,
    };
    let next = next_due(db, &app.contract).map(|at| crate::iso(at.max(crate::unix_millis())));
    Ok(json!({
        "available": true, "hosted": true, "configured": true, "running": run(db)?.is_some() || meta(db, "asked")?.is_some(),
        "settings": {"time": format!("{:02}:{:02}", s.minute / 60, s.minute % 60), "keep": s.keep, "enabled": true},
        "status": {
            "last_attempt": time("attempt_at")?, "last_success": time("success_at")?, "last_error": last_error, "size": number(db, "size")?.unwrap_or(0),
            "duration_ms": number(db, "took")?.unwrap_or(0), "next_run": next, "failures": number(db, "failures")?.unwrap_or(0),
            "runs": meta(db, "runs")?.and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_else(|| json!([])),
        },
        "backups": list.iter().map(|k| json!({"name": k.name, "created_at": k.created_at, "size": k.size, "records": k.records, "files": k.files})).collect::<Vec<_>>(),
        "list_error": list_error,
    }))
}
