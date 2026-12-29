use super::{event::Desired, Event};
use crate::{db::{DbErr, OptionalExtension, Row}, dberr, file_lock::FileLock, params, ApiErr, Connection};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs::{self, File, OpenOptions}, io::{self, Write}, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, Ordering}, Arc}};

pub(crate) const DDL: &str = "
CREATE TABLE IF NOT EXISTS _calendar_events (
    id TEXT PRIMARY KEY, entity TEXT NOT NULL, record_id TEXT NOT NULL, calendar TEXT NOT NULL,
    account TEXT NOT NULL, calendar_id TEXT NOT NULL, provider_event_id TEXT,
    tag TEXT NOT NULL, transaction_id TEXT NOT NULL, state TEXT NOT NULL,
    last_sent TEXT, attendee TEXT, ends_at BIGINT, error TEXT, attention_kind TEXT, attention TEXT,
    attempts BIGINT NOT NULL, next_try BIGINT, last_read BIGINT, created_at BIGINT NOT NULL, updated_at BIGINT NOT NULL,
    desired TEXT, uncertain BIGINT NOT NULL, empty_lookup_at BIGINT, retry_after BIGINT
);
CREATE UNIQUE INDEX IF NOT EXISTS _calendar_events_live ON _calendar_events(entity, record_id, calendar) WHERE state <> 'removed';
CREATE INDEX IF NOT EXISTS _calendar_events_name ON _calendar_events(calendar, state);
";
const COLUMNS: &str = "id, entity, record_id, calendar, account, calendar_id, provider_event_id, tag, transaction_id, state, last_sent, attendee, ends_at, error, attention_kind, attention, attempts, next_try, last_read, created_at, updated_at, desired, uncertain, empty_lookup_at, retry_after";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub provider: String,
    pub user_id: Option<String>,
    pub address: Option<String>,
    pub signed_in: bool,
    /// Changes at each successful sign-in. Used to identify a sign-in outage.
    pub sign_in: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calendar {
    pub account: String,
    pub calendar_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar_name: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub accounts: BTreeMap<String, Account>,
    pub calendars: BTreeMap<String, Calendar>,
}

/// Where a host without private files keeps the settings text.
pub trait Place: Send + Sync {
    fn read(&self) -> Result<Option<String>, ()>;
    fn write(&self, text: &str) -> Result<(), ()>;
}

enum Kept {
    /// Shared by the native request threads and its job runner. The lock file is
    /// separate because settings are atomically replaced. It releases on process
    /// exit, including after a crash. It never locks the database.
    File(PathBuf),
    /// One process on one thread has the settings to itself, so a claim is a
    /// flag in memory. It is gone with the process, like a lock file's.
    Host { place: Box<dyn Place>, claimed: Arc<AtomicBool> },
}

/// Calendar work in progress. Dropping it lets the next begin.
pub(super) enum Claim {
    File(#[allow(dead_code)] FileLock),
    Host(Arc<AtomicBool>),
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Claim::Host(claimed) = self { claimed.store(false, Ordering::Release); }
    }
}

pub struct SettingsStore {
    kept: Kept,
    pub(super) production: bool,
    pub(super) cursor: std::sync::Mutex<Option<(String, String, String)>>,
}

impl SettingsStore {
    pub fn new(private_data: impl AsRef<Path>, production: bool) -> Self {
        Self { kept: Kept::File(private_data.as_ref().join("connectors/calendars.settings.json")), production, cursor: Default::default() }
    }

    pub fn hosted(place: Box<dyn Place>, production: bool) -> Self {
        Self { kept: Kept::Host { place, claimed: Default::default() }, production, cursor: Default::default() }
    }

    pub fn enabled(&self) -> Result<bool, ApiErr> {
        Ok(self.production && self.load()?.calendars.values().any(|c| c.enabled))
    }

    pub fn load(&self) -> Result<Settings, ApiErr> {
        let text = match &self.kept {
            Kept::File(path) => match fs::read(path) {
                Ok(text) => Some(text),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(_) => return Err(settings_error()),
            },
            Kept::Host { place, .. } => place.read().map_err(|_| settings_error())?.map(String::into_bytes),
        };
        text.map_or(Ok(Settings::default()), |text| serde_json::from_slice(&text).map_err(|_| settings_error()))
    }

    fn save(path: &Path, settings: &Settings) -> Result<(), ApiErr> {
        let temp = path.with_extension(format!("{}.tmp", random_id()?));
        let save = || -> io::Result<()> {
            let mut file = private_file().write(true).create_new(true).open(&temp)?;
            serde_json::to_writer_pretty(&mut file, settings)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&temp, path)?;
            #[cfg(unix)]
            File::open(path.parent().unwrap())?.sync_all()?;
            Ok(())
        };
        if save().is_err() {
            let _ = fs::remove_file(&temp);
            return Err(settings_error());
        }
        Ok(())
    }

    fn lock_file(path: &Path, extension: &str) -> Result<File, ApiErr> {
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(path.parent().unwrap()).map_err(|_| settings_error())?;
        private_file().read(true).write(true).create(true).open(path.with_extension(extension)).map_err(|_| settings_error())
    }

    pub(super) fn edit<T>(&self, change: impl FnOnce(&mut Settings) -> Result<T, ApiErr>) -> Result<T, ApiErr> {
        // Only the read, edit and publication hold this lock. The work
        // claim can be held across provider calls while switching off.
        let _lock = match &self.kept {
            Kept::File(path) => {
                let file = FileLock::new(Self::lock_file(path, "publish.lock")?);
                file.lock().map_err(|_| settings_error())?;
                Some(file)
            }
            // nothing else runs between the read and the write
            Kept::Host { .. } => None,
        };
        let mut settings = self.load()?;
        let result = change(&mut settings)?;
        match &self.kept {
            Kept::File(path) => Self::save(path, &settings)?,
            Kept::Host { place, .. } => place.write(&json!(settings).to_string()).map_err(|_| settings_error())?,
        }
        Ok(result)
    }

    pub(super) fn claim(&self) -> Result<Option<Claim>, ApiErr> {
        match &self.kept {
            Kept::File(path) => {
                let file = Self::lock_file(path, "lock")?;
                match file.try_lock() {
                    Ok(()) => Ok(Some(Claim::File(FileLock::new(file)))),
                    Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                    Err(_) => Err(settings_error()),
                }
            }
            Kept::Host { claimed, .. } => Ok((!claimed.swap(true, Ordering::Acquire)).then(|| Claim::Host(claimed.clone()))),
        }
    }

    pub(super) fn claim_request(&self) -> Result<Claim, ApiErr> {
        self.claim()?.ok_or((409, "busy", "Calendar work is in progress. Try again shortly.".into(), None))
    }
}

fn private_file() -> OpenOptions {
    let opts = OpenOptions::new();
    #[cfg(unix)]
    let opts = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut opts = opts;
        opts.mode(0o600);
        opts
    };
    opts
}

fn settings_error() -> ApiErr {
    (500, "calendar_settings", "Calendar settings could not be read or saved".into(), None)
}
pub(super) fn random_id() -> Result<String, ApiErr> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| (500, "random", "A secure random ID could not be made".into(), None))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Attention {
    pub revision: String,
    pub desired: Desired,
    pub guests: Vec<String>,
}

#[derive(Debug)]
pub(super) struct Tracked {
    pub id: String,
    pub entity: String,
    pub record: String,
    pub calendar: String,
    pub account: String,
    pub calendar_id: String,
    pub provider_id: Option<String>,
    pub tag: String,
    pub transaction_id: String,
    pub state: String,
    pub last_sent: Option<Event>,
    pub attendee: Option<String>,
    pub ends_at: Option<i64>,
    pub error: Option<String>,
    pub attention_kind: Option<String>,
    pub attention: Option<Attention>,
    pub attempts: i64,
    pub next_try: Option<i64>,
    pub last_read: Option<i64>,
    pub created_at: i64,
    pub desired: Option<Desired>,
    pub uncertain: bool,
    pub empty_lookup_at: Option<i64>,
    pub retry_after: Option<i64>,
}

impl Tracked {
    pub fn new(entity: &str, record: &str, calendar: &str, to: &Calendar, now: i64) -> Result<Self, ApiErr> {
        Ok(Self { id: random_id()?, entity: entity.into(), record: record.into(), calendar: calendar.into(),
            account: to.account.clone(), calendar_id: to.calendar_id.clone(), provider_id: None,
            tag: format!("{entity}/{record}/{calendar}"), transaction_id: random_id()?, state: "creating".into(),
            last_sent: None, attendee: None, ends_at: None, error: None, attention_kind: None, attention: None,
            attempts: 0, next_try: None, last_read: None, created_at: now, desired: None, uncertain: false, empty_lookup_at: None, retry_after: None })
    }

    fn from_row(r: &Row) -> Result<Self, DbErr> {
        fn read<T: DeserializeOwned>(r: &Row, column: usize) -> Result<Option<T>, DbErr> {
            r.get::<_, Option<String>>(column)?.map(|text| serde_json::from_str(&text).map_err(|e| DbErr { message: e.to_string(), no_rows: false })).transpose()
        }
        Ok(Self { id: r.get(0)?, entity: r.get(1)?, record: r.get(2)?, calendar: r.get(3)?, account: r.get(4)?,
            calendar_id: r.get(5)?, provider_id: r.get(6)?, tag: r.get(7)?, transaction_id: r.get(8)?, state: r.get(9)?,
            last_sent: read(r, 10)?, attendee: r.get(11)?, ends_at: r.get(12)?, error: r.get(13)?, attention_kind: r.get(14)?,
            attention: read(r, 15)?, attempts: r.get(16)?, next_try: r.get::<_, Option<i64>>(17)?.map(|at| at.min(super::worker::NEVER)), last_read: r.get(18)?, created_at: r.get(19)?,
            desired: read(r, 21)?, uncertain: r.get::<_, i64>(22)? != 0, empty_lookup_at: r.get(23)?, retry_after: r.get(24)? })
    }

    pub fn save(&self, db: &Connection, now: i64) -> Result<(), ApiErr> {
        db.execute(&format!("INSERT INTO _calendar_events ({COLUMNS})
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25)
            ON CONFLICT(id) DO UPDATE SET account=excluded.account, calendar_id=excluded.calendar_id, provider_event_id=excluded.provider_event_id, transaction_id=excluded.transaction_id,
            state=excluded.state, last_sent=excluded.last_sent, attendee=excluded.attendee, ends_at=excluded.ends_at, error=excluded.error,
            attention_kind=excluded.attention_kind, attention=excluded.attention, attempts=excluded.attempts, next_try=excluded.next_try,
            last_read=excluded.last_read, updated_at=excluded.updated_at, desired=excluded.desired, uncertain=excluded.uncertain,
            empty_lookup_at=excluded.empty_lookup_at, retry_after=excluded.retry_after"),
            params![self.id, self.entity, self.record, self.calendar, self.account, self.calendar_id, self.provider_id, self.tag, self.transaction_id,
                self.state, self.last_sent.as_ref().map(|v| json!(v).to_string()), self.attendee, self.ends_at, self.error, self.attention_kind,
                self.attention.as_ref().map(|v| json!(v).to_string()), self.attempts, self.next_try, self.last_read, self.created_at, now,
                self.desired.as_ref().map(|v| json!(v).to_string()), i64::from(self.uncertain), self.empty_lookup_at, self.retry_after]).map_err(dberr)?;
        Ok(())
    }

    pub fn done(&self) -> bool { matches!(self.state.as_str(), "finished" | "removed" | "kept") }

    /// Attention IDs carry the revision the reader saw. An old tab cannot
    /// approve a newly observed list of guests by submitting its old ID.
    pub fn public(&self) -> Value {
        let id = self.attention.as_ref().map_or_else(|| self.id.clone(), |a| format!("{}.{}", self.id, a.revision));
        json!({"id": id, "entity": self.entity, "record": self.record, "calendar": self.calendar, "account": self.account,
            "calendar_id": self.calendar_id, "provider_event_id": self.provider_id, "state": self.state,
            "event": self.last_sent.as_ref().or_else(|| match &self.desired { Some(Desired::Event(e)) => Some(e), _ => None }),
            "attendee": self.attendee, "ends_at": self.ends_at, "error": self.error, "attention_kind": self.attention_kind,
            "attention": self.attention, "attempts": self.attempts, "next_try": self.next_try, "last_read": self.last_read,
            "created_at": self.created_at})
    }
}

pub(super) fn by_id(db: &Connection, id: &str) -> Result<Option<Tracked>, ApiErr> {
    db.query_row(&format!("SELECT {COLUMNS} FROM _calendar_events WHERE id=?1"), params![id], Tracked::from_row).optional().map_err(dberr)
}

pub(super) fn live(db: &Connection, entity: &str, record: &str, calendar: &str) -> Result<Option<Tracked>, ApiErr> {
    db.query_row(&format!("SELECT {COLUMNS} FROM _calendar_events WHERE entity=?1 AND record_id=?2 AND calendar=?3 AND state<>'removed'"),
        params![entity, record, calendar], Tracked::from_row).optional().map_err(dberr)
}

pub(super) fn was_removed(db: &Connection, entity: &str, record: &str, calendar: &str) -> Result<bool, ApiErr> {
    db.query_row("SELECT EXISTS (SELECT 1 FROM _calendar_events WHERE entity=?1 AND record_id=?2 AND calendar=?3 AND state='removed')",
        params![entity, record, calendar], |r| r.get::<_, i64>(0)).map(|n| n != 0).map_err(dberr)
}

pub(super) fn active(db: &Connection, calendar: Option<&str>) -> Result<Vec<Tracked>, ApiErr> {
    rows(db, &format!("SELECT {COLUMNS} FROM _calendar_events WHERE (?1 IS NULL OR calendar=?1) AND state NOT IN ('removed','kept','finished') ORDER BY created_at,id"), params![calendar])
}

pub(super) fn active_after(db: &Connection, after: (&str, &str, &str), limit: i64) -> Result<Vec<Tracked>, ApiErr> {
    rows(db, &format!("SELECT {COLUMNS} FROM _calendar_events
        WHERE state NOT IN ('removed','kept','finished') AND (entity,record_id,calendar) > (?1,?2,?3)
        ORDER BY entity,record_id,calendar LIMIT ?4"), params![after.0, after.1, after.2, limit])
}

pub(super) fn list(app: &crate::App, actor: &crate::auth::Actor, calendar: Option<&str>, state: Option<&str>, limit: i64, offset: i64) -> Result<Value, ApiErr> {
    let db = &app.db;
    let filter = "(?1 IS NULL OR calendar=?1) AND (?2 IS NULL OR state=?2)";
    if crate::access::has_field_grants(&app.contract, actor) {
        let links = crate::access::Links::new(db, &app.contract);
        let mut total = 0_i64;
        let mut items = Vec::new();
        let mut st = db.prepare(&format!("SELECT {COLUMNS} FROM _calendar_events WHERE {filter} ORDER BY created_at DESC,id DESC")).map_err(dberr)?;
        for row in st.query_map(params![calendar, state], Tracked::from_row).map_err(dberr)? {
            let row = row.map_err(dberr)?;
            if !super::event::visible(&links, actor, &row.entity, &row.record) { continue; }
            if total >= offset && (items.len() as i64) < limit { items.push(row.public()); }
            total += 1;
        }
        let next = offset.saturating_add(items.len() as i64);
        return Ok(json!({"items":items, "total":total, "next_offset":(next < total).then_some(next)}));
    }
    let total: i64 = db.query_row(&format!("SELECT COUNT(*) FROM _calendar_events WHERE {filter}"), params![calendar, state], |r| r.get(0)).map_err(dberr)?;
    let items: Vec<_> = rows(db, &format!("SELECT {COLUMNS} FROM _calendar_events WHERE {filter} ORDER BY created_at DESC,id DESC LIMIT ?3 OFFSET ?4"),
        params![calendar, state, limit, offset])?.into_iter().map(|r| r.public()).collect();
    let next = offset.saturating_add(items.len() as i64);
    Ok(json!({"items": items, "total": total, "next_offset": (next < total).then_some(next)}))
}

fn rows(db: &Connection, sql: &str, args: Vec<crate::db::Param>) -> Result<Vec<Tracked>, ApiErr> {
    db.prepare(sql).map_err(dberr)?.query_map(args, Tracked::from_row).map_err(dberr)?.map(|row| row.map_err(dberr)).collect()
}

/// When a planned retry is next due, or the check after a write without an
/// answer. For a host that sets a timer instead of looking every 30 seconds.
pub fn next_due(db: &Connection, now: i64) -> Option<i64> {
    db.query_row("SELECT MIN(CASE WHEN next_try > ?1 THEN next_try ELSE ?1 + 30000 END) FROM _calendar_events
        WHERE state IN ('creating','synced','error') AND (next_try > ?1 OR uncertain = 1)", params![now], |r| r.get::<_, Option<i64>>(0)).ok().flatten()
}

/// Tracked events of an account that is no longer here (the app was moved or
/// restored) go on under `account` once it is given the same calendar.
pub(super) fn take_over(db: &Connection, settings: &Settings, name: &str, to: &Calendar) -> Result<(), ApiErr> {
    let gone: std::collections::BTreeSet<_> = active(db, Some(name))?.into_iter()
        .filter(|row| row.calendar_id == to.calendar_id && !settings.accounts.contains_key(&row.account)).map(|row| row.account).collect();
    for account in gone {
        db.execute("UPDATE _calendar_events SET account=?1 WHERE account=?2 AND calendar=?3 AND calendar_id=?4", params![to.account, account, name, to.calendar_id]).map_err(dberr)?;
    }
    Ok(())
}

pub(super) fn backend_ok(db: &Connection) -> bool { db.calendars() && !db.is_postgres() }
