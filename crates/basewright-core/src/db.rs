//! The one door to the database. The rest of the core writes SQLite-flavoured
//! SQL with `?1` placeholders and calls `Db`; a `Backend` does the real work.
//! Backends exist for SQLite and PostgreSQL (native program) and for the
//! SQLite storage of a Cloudflare Durable Object (Worker build). The few
//! places where the dialects truly differ (JSON field access, insertion
//! order) go through helper methods here.
#[derive(Debug, Clone)]
pub struct DbErr {
    pub message: String,
    pub no_rows: bool,
}
impl std::fmt::Display for DbErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}
pub fn fail<T>(e: impl std::fmt::Display) -> Result<T, DbErr> {
    Err(DbErr { message: e.to_string(), no_rows: false })
}

#[derive(Debug, Clone)]
pub enum Param {
    Null,
    Int(i64),
    Text(String),
}
pub trait ToParam {
    fn to_param(&self) -> Param;
}
impl ToParam for str {
    fn to_param(&self) -> Param {
        Param::Text(self.to_string())
    }
}
impl ToParam for String {
    fn to_param(&self) -> Param {
        Param::Text(self.clone())
    }
}
impl ToParam for std::borrow::Cow<'_, str> {
    fn to_param(&self) -> Param {
        Param::Text(self.to_string())
    }
}
macro_rules! int_param {
    ($($t:ty),*) => {$(impl ToParam for $t { fn to_param(&self) -> Param { Param::Int(*self as i64) } })*};
}
int_param!(i64, i32, u32, usize);
impl<T: ToParam> ToParam for Option<T> {
    fn to_param(&self) -> Param {
        self.as_ref().map(|v| v.to_param()).unwrap_or(Param::Null)
    }
}
impl<T: ToParam + ?Sized> ToParam for &T {
    fn to_param(&self) -> Param {
        (**self).to_param()
    }
}

/// `params![a, b]`: the values for `?1`, `?2`, ...
#[macro_export]
macro_rules! params {
    ($($x:expr),* $(,)?) => { vec![$($crate::db::ToParam::to_param(&$x)),*] as Vec<$crate::db::Param> };
}

pub struct Params(pub Vec<Param>);
impl From<Vec<Param>> for Params {
    fn from(v: Vec<Param>) -> Self {
        Params(v)
    }
}
impl From<[Param; 0]> for Params {
    fn from(_: [Param; 0]) -> Self {
        Params(vec![])
    }
}

#[derive(Debug, Clone)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}
pub trait FromCell: Sized {
    fn from_cell(c: &Cell) -> Option<Self>;
}
impl FromCell for String {
    fn from_cell(c: &Cell) -> Option<Self> {
        match c {
            Cell::Text(s) => Some(s.clone()),
            Cell::Int(i) => Some(i.to_string()),
            _ => None,
        }
    }
}
impl FromCell for i64 {
    fn from_cell(c: &Cell) -> Option<Self> {
        match c {
            Cell::Int(i) => Some(*i),
            Cell::Real(f) => Some(*f as i64),
            _ => None,
        }
    }
}
impl FromCell for u32 {
    fn from_cell(c: &Cell) -> Option<Self> {
        i64::from_cell(c).and_then(|i| u32::try_from(i).ok())
    }
}
impl<T: FromCell> FromCell for Option<T> {
    fn from_cell(c: &Cell) -> Option<Self> {
        match c {
            Cell::Null => Some(None),
            other => T::from_cell(other).map(Some),
        }
    }
}

pub trait Idx {
    fn idx(self) -> usize;
}
impl Idx for usize {
    fn idx(self) -> usize {
        self
    }
}
impl Idx for i32 {
    fn idx(self) -> usize {
        self as usize
    }
}

pub struct Row(pub Vec<Cell>);
impl Row {
    pub fn get<I: Idx, T: FromCell>(&self, i: I) -> Result<T, DbErr> {
        let i = i.idx();
        match self.0.get(i).and_then(T::from_cell) {
            Some(v) => Ok(v),
            None => fail(format!("column {} is missing or has an unexpected type", i)),
        }
    }
}

/// `.optional()`: a query that found nothing becomes `Ok(None)`.
pub trait OptionalExtension<T> {
    fn optional(self) -> Result<Option<T>, DbErr>;
}
impl<T> OptionalExtension<T> for Result<T, DbErr> {
    fn optional(self) -> Result<Option<T>, DbErr> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.no_rows => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

/// What a database must be able to do for Basewright.
pub trait Backend {
    fn size(&self) -> Option<i64> { None }
    fn dialect(&self) -> Dialect;
    fn has_identity_normalizer(&self) -> bool { false }
    fn execute(&self, sql: &str, params: &[Param]) -> Result<usize, DbErr>;
    fn execute_batch(&self, sql: &str) -> Result<(), DbErr>;
    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr>;
    fn rollback_scan(&self) -> Result<(), DbErr> {
        self.execute_batch("ROLLBACK TO SAVEPOINT view_scan")
    }
    fn begin_read(&self) -> Result<(), DbErr> { Ok(()) }
    /// Start a transaction. Backends that cannot run one through this
    /// interface leave the default, which does nothing: the statements then
    /// run one by one, as they did before transactions existed.
    fn begin(&self) -> Result<(), DbErr> {
        Ok(())
    }
    fn commit(&self) -> Result<(), DbErr> {
        Ok(())
    }
    fn rollback(&self) -> Result<(), DbErr> {
        Ok(())
    }
    /// Run `work` as one transaction, for a database that offers one only as a
    /// call around the work (Cloudflare's `transactionSync`) and not as the
    /// three steps above. `work` answers whether to keep what it wrote, and
    /// must run at most once. `None`, without running it: use the steps above.
    /// Called inside itself, it undoes the inner work alone.
    fn scoped(&self, _work: &mut dyn FnMut() -> bool) -> Option<Result<(), DbErr>> {
        None
    }
    /// Can a failed group of writes be undone, by `rollback` or by `scoped`?
    /// Backends that leave the defaults above cannot, so all-or-nothing
    /// batches are refused on them.
    fn transactional(&self) -> bool {
        false
    }
    /// Does this host also run work outside a request: the job queue,
    /// schedules, connectors, calendars and AI staff?
    fn background(&self) -> bool {
        false
    }
    /// Does this host send the emails that are queued?
    fn sends(&self) -> bool {
        self.background()
    }
    /// Does this host push records to calendars?
    fn calendars(&self) -> bool {
        self.background()
    }
    /// A consistent copy of the whole database, where the backend can make one.
    fn backup_to(&self, _dest: &str) -> Result<(), DbErr> {
        fail("this database is backed up by its provider, not by `basewright backup`")
    }
}

pub struct Db {
    backend: Box<dyn Backend>,
    in_tx: std::cell::Cell<bool>,
    practice: bool,
    reads: std::cell::Cell<Reads>,
    #[cfg(not(target_arch = "wasm32"))]
    time: std::cell::Cell<std::time::Duration>,
}

/// How much has been read through a `Db` since it was opened: the queries
/// run and the rows they returned. Tests use it to pin how much an operation
/// reads, so a change that makes it read more per record shows up as a
/// failure rather than as a slow server.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reads {
    pub queries: u64,
    pub rows: u64,
}

pub struct Stmt<'a> {
    db: &'a Db,
    sql: String,
}
impl Stmt<'_> {
    pub fn query_map<P: Into<Params>, T, F: FnMut(&Row) -> Result<T, DbErr>>(&mut self, params: P, f: F) -> Result<std::vec::IntoIter<Result<T, DbErr>>, DbErr> {
        Ok(self.db.query(&self.sql, &params.into().0)?.iter().map(f).collect::<Vec<_>>().into_iter())
    }
}

impl Db {
    pub fn new(backend: Box<dyn Backend>) -> Db {
        Db { backend, in_tx: std::cell::Cell::new(false), practice: false, reads: std::cell::Cell::new(Reads::default()),
            #[cfg(not(target_arch = "wasm32"))]
            time: Default::default() }
    }

    pub(crate) fn mark_practice(&mut self) { self.practice = true; }

    pub(crate) fn is_practice(&self) -> bool { self.practice }

    /// What has been read so far (see `Reads`).
    pub(crate) fn has_identity_normalizer(&self) -> bool {
        self.backend.has_identity_normalizer()
    }

    pub fn reads(&self) -> Reads {
        self.reads.get()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn time(&self) -> std::time::Duration { self.time.get() }

    fn timed<T>(&self, f: impl FnOnce(&dyn Backend) -> T) -> T {
        #[cfg(not(target_arch = "wasm32"))]
        let start = std::time::Instant::now();
        let result = f(self.backend.as_ref());
        #[cfg(not(target_arch = "wasm32"))]
        self.time.set(self.time.get().saturating_add(start.elapsed()));
        result
    }

    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>, DbErr> {
        let rows = self.timed(|db| db.query(sql, params))?;
        let r = self.reads.get();
        self.reads.set(Reads { queries: r.queries + 1, rows: r.rows + rows.len() as u64 });
        Ok(rows)
    }

    pub fn is_postgres(&self) -> bool {
        self.backend.dialect() == Dialect::Postgres
    }

    /// The text of JSON field `?n` of a JSON column. Bind `json_key(field)` to `?n`.
    pub fn json_text(&self, column: &str, n: usize) -> String {
        if self.is_postgres() {
            format!("({}::jsonb ->> ?{})", column, n)
        } else {
            format!("json_extract({}, ?{})", column, n)
        }
    }
    /// A typed comparison of JSON field `?n` with the JSON value in `?m`.
    pub fn json_equals(&self, column: &str, n: usize, m: usize) -> String {
        if self.is_postgres() {
            format!("({}::jsonb -> ?{}) = CAST(?{} AS TEXT)::jsonb", column, n, m)
        } else {
            format!("json_extract({}, ?{}) = json_extract(?{}, '$')", column, n, m)
        }
    }
    /// The text of a field of the `data` column, with the field name written
    /// into the SQL so that an index on the same expression (`ensure_indexes`)
    /// can serve the query. Only for names the contract allows: letters,
    /// digits and `_`, which `check_contract` enforces; anything else is dropped.
    pub fn data_field(&self, field: &str) -> String {
        let f: String = field.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if self.is_postgres() {
            format!("(data::jsonb ->> '{}')", f)
        } else {
            format!("json_extract(data, '$.\"{}\"')", f)
        }
    }
    pub fn json_key(&self, field: &str) -> String {
        if self.is_postgres() {
            field.to_string()
        } else {
            format!("$.\"{}\"", field)
        }
    }
    /// A column that follows insertion order, for tables that need one.
    pub fn insertion_order(&self) -> &'static str {
        if self.is_postgres() {
            "seq"
        } else {
            "rowid"
        }
    }

    pub fn execute<P: Into<Params>>(&self, sql: &str, params: P) -> Result<usize, DbErr> {
        self.timed(|db| db.execute(sql, &params.into().0))
    }

    pub(crate) fn rollback_scan(&self) -> Result<(), DbErr> {
        self.timed(|db| db.rollback_scan())
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        self.timed(|db| db.execute_batch(sql))
    }

    pub fn query_row<P: Into<Params>, T, F: FnOnce(&Row) -> Result<T, DbErr>>(&self, sql: &str, params: P, f: F) -> Result<T, DbErr> {
        match self.query(sql, &params.into().0)?.first() {
            Some(r) => f(r),
            None => Err(DbErr { message: "no rows".into(), no_rows: true }),
        }
    }

    pub fn prepare(&self, sql: &str) -> Result<Stmt<'_>, DbErr> {
        Ok(Stmt { db: self, sql: sql.to_string() })
    }

    pub(crate) fn in_transaction(&self) -> bool {
        self.in_tx.get()
    }

    /// Database allocation in bytes, if the backend exposes it.
    pub fn size(&self) -> Option<i64> { self.backend.size() }

    /// Can this database undo a failed transaction? True on every host shipped.
    pub fn transactional(&self) -> bool {
        self.backend.transactional()
    }

    /// Can this host run work outside a request (jobs, schedules, connectors,
    /// calendars, AI staff)? That work needs transactions too. Not on the
    /// Cloudflare Worker.
    pub fn background(&self) -> bool {
        self.transactional() && self.backend.background()
    }

    /// Can this host send email? The queue needs transactions.
    pub fn sends(&self) -> bool {
        self.transactional() && self.backend.sends()
    }

    /// Can this host push records to calendars?
    pub fn calendars(&self) -> bool {
        self.transactional() && self.backend.calendars()
    }

    pub fn backup_to(&self, dest: &str) -> Result<(), DbErr> {
        self.backend.backup_to(dest)
    }

    /// Run `f`, which only reads, on one consistent view of the data. A call
    /// inside a running transaction joins it.
    pub fn read_snapshot<T, E>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<Result<T, E>, DbErr> {
        if self.in_tx.get() {
            return Ok(f());
        }
        self.timed(|db| db.begin_read())?;
        self.in_tx.set(true);
        let r = f();
        self.in_tx.set(false);
        if r.is_ok() {
            if let Err(e) = self.timed(|db| db.commit()) {
                let _ = self.timed(|db| db.rollback());
                return Err(e);
            }
        } else {
            let _ = self.timed(|db| db.rollback());
        }
        Ok(r)
    }

    /// Run `f` in one transaction: everything it writes is kept if it returns
    /// `Ok`, and undone if it returns `Err` (the `Err` is handed back). The
    /// outer `Result` is the database failing to begin or commit. A call
    /// inside a running transaction joins it.
    pub fn transaction<T, E>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<Result<T, E>, DbErr> {
        // After a refusal, a failed undo is the database's to clean up.
        self.transact(f).map(|(r, _)| r)
    }

    /// `transaction`, with how the undo went when `f` returned `Err`.
    fn transact<T, E>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<(Result<T, E>, Result<(), DbErr>), DbErr> {
        if self.in_tx.get() {
            return Ok((f(), Ok(())));
        }
        let mut f = Some(f);
        let mut done = None;
        let scoped = self.backend.scoped(&mut || {
            let Some(f) = f.take() else { return false };
            self.in_tx.set(true);
            let r = f();
            self.in_tx.set(false);
            let keep = r.is_ok();
            done = Some(r);
            keep
        });
        if let Some(outcome) = scoped {
            outcome?;
            return done.map_or_else(|| fail("the database did not run the transaction"), |r| Ok((r, Ok(()))));
        }
        let Some(f) = f else { return fail("the database ran a transaction it does not offer") };
        self.timed(|db| db.begin())?;
        self.in_tx.set(true);
        let r = f();
        self.in_tx.set(false);
        let mut undone = Ok(());
        if r.is_ok() {
            if let Err(e) = self.timed(|db| db.commit()) {
                let _ = self.timed(|db| db.rollback());
                return Err(e);
            }
        } else {
            undone = self.timed(|db| db.rollback());
        }
        Ok((r, undone))
    }

    /// Inside a running transaction: undoes what `f` wrote if it returns
    /// `Err`, and the transaction goes on. On its own, a transaction.
    pub fn savepoint<T, E>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<Result<T, E>, DbErr> {
        if !self.in_tx.get() {
            return self.transaction(f);
        }
        let mut f = Some(f);
        let mut done = None;
        let scoped = self.backend.scoped(&mut || {
            let Some(f) = f.take() else { return false };
            let r = f();
            let keep = r.is_ok();
            done = Some(r);
            keep
        });
        if let Some(outcome) = scoped {
            outcome?;
            return done.map_or_else(|| fail("the database did not run the step"), Ok);
        }
        let Some(f) = f else { return fail("the database ran a step it does not offer") };
        self.execute_batch("SAVEPOINT step")?;
        let r = f();
        self.execute_batch(if r.is_ok() { "RELEASE SAVEPOINT step" } else { "ROLLBACK TO SAVEPOINT step; RELEASE SAVEPOINT step" })?;
        Ok(r)
    }

    /// Run `f` and undo everything it wrote, whatever it answers. Not inside a
    /// running transaction: it would undo that one's writes too, or none.
    pub fn rehearse<T>(&self, f: impl FnOnce() -> T) -> Result<T, DbErr> {
        if self.in_tx.get() {
            return fail("a rehearsal cannot start inside a transaction");
        }
        let mut answer = None;
        let (_, undone): (Result<(), ()>, _) = self.transact(|| {
            answer = Some(f());
            Err(())
        })?;
        undone?;
        answer.map_or_else(|| fail("the database did not run the rehearsal"), Ok)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKind { Text, Number }

pub fn sortable_fields(edef: &serde_json::Value) -> Vec<(String, SortKind)> {
    crate::indexed_fields(edef).into_iter().filter_map(|f| {
        let kind = match edef["fields"][&f]["type"].as_str()? {
            "text" | "email" | "phone" | "url" | "enum" | "date" | "datetime" => SortKind::Text,
            "number" | "money" => SortKind::Number,
            _ => return None,
        };
        Some((f, kind))
    }).collect()
}

impl Db {
    /// SQL that is true when the list `field` holds the text in parameter `mark` (`?1`): a `refs` field.
    pub fn data_list_has(&self, field: &str, mark: &str) -> String {
        let f: String = field.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if self.is_postgres() {
            format!("(jsonb_typeof(data::jsonb -> '{f}') = 'array' AND (data::jsonb -> '{f}') @> jsonb_build_array(CAST({mark} AS TEXT)))")
        } else {
            format!("(json_type(data, '$.\"{f}\"') = 'array' AND EXISTS (SELECT 1 FROM json_each(data, '$.\"{f}\"') WHERE value = {mark}))")
        }
    }

    pub fn data_kind(&self, field: &str) -> String {
        let f: String = field.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if self.is_postgres() { format!("jsonb_typeof(data::jsonb -> '{f}')") }
        else { format!("json_type(data, '$.\"{f}\"')") }
    }

    pub fn sort_key(&self, field: &str, kind: SortKind) -> String {
        let e = self.data_field(field);
        match (self.is_postgres(), kind) {
            (false, SortKind::Text) => e,
            (true, SortKind::Text) => format!("{e} COLLATE \"C\""),
            (false, SortKind::Number) => format!("(CASE WHEN {} IN ('integer', 'real') THEN CAST({e} AS REAL) END)", self.data_kind(field)),
            (true, SortKind::Number) => format!("(CASE WHEN {} = 'number' THEN {e}::float8 END)", self.data_kind(field)),
        }
    }

    pub fn offkind(&self, field: &str, kind: SortKind) -> String {
        let allowed = match (self.is_postgres(), kind) {
            (false, SortKind::Text) => "'text', 'null'",
            (true, SortKind::Text) => "'string', 'null'",
            (false, SortKind::Number) => "'integer', 'real', 'null'",
            (true, SortKind::Number) => "'number', 'null'",
        };
        format!("(CASE WHEN {} NOT IN ({allowed}) THEN 1 END)", self.data_kind(field))
    }

    pub fn order_tail(&self) -> &'static str { if self.is_postgres() { "created_at, id" } else { "created_at, rowid" } }

    pub fn sort_index_name(&self, ent: &str, field: &str, suffix: &str) -> String {
        let mut name = format!("kx_{ent}_{field}~{suffix}");
        if self.is_postgres() && name.len() > 63 {
            // With an empty field a long entity name can swallow the suffix.
            let changed = field.is_empty() && suffix == "changed";
            let key = if changed { name.as_str() } else { field };
            let hash = key.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
            if changed { return format!("kx_{hash:016x}~changed"); }
            name = format!("kx_{ent}_{hash:016x}~{suffix}");
            name.truncate(63);
        }
        name
    }

    pub fn list_indexes(&self, ent: &str, edef: &serde_json::Value) -> Vec<(String, String)> {
        // Keep the base count plan on fresh SQLite databases. On upgrades the
        // changed index comes last and may serve the count at the same cost.
        let mut out = vec![
            (self.sort_index_name(ent, "", "changed"), if self.is_postgres() { "\"updated_at\" COLLATE \"C\" DESC, created_at, id" } else { "updated_at DESC, created_at" }.into()),
            (self.sort_index_name(ent, "", "base"), if self.is_postgres() { "created_at, id" } else { "created_at, updated_at" }.into()),
        ];
        // The count index has updated_at between created_at and rowid;
        // it cannot serve the reference tie order without a temporary sort.
        if !self.is_postgres() { out.push((self.sort_index_name(ent, "", "order"), "created_at".into())); }
        for (f, kind) in sortable_fields(edef) {
            let key = self.sort_key(&f, kind);
            let tail = if self.is_postgres() { "created_at, id" } else { "created_at" };
            out.push((self.sort_index_name(ent, &f, "a"), format!("{key}, {tail}")));
            out.push((self.sort_index_name(ent, &f, "d"), format!("{key} DESC, {tail}")));
            out.push((self.sort_index_name(ent, &f, "k"), self.offkind(&f, kind)));
        }
        out
    }
}

pub(crate) fn add_text_column(db: &Db, table: &str, column: &str) -> Result<(), String> {
    if db.is_postgres() {
        db.execute(&format!("ALTER TABLE IF EXISTS {table} ADD COLUMN IF NOT EXISTS {column} TEXT"), []).map_err(|e| e.to_string())?;
    } else {
        // The Worker supports PRAGMA table_info but limits other PRAGMAs.
        let columns = db
            .prepare(&format!("PRAGMA table_info({table})"))
            .and_then(|mut q| q.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<Vec<_>, _>>())
            .map_err(|e| e.to_string())?;
        // The account CLI can open a database without an upload table.
        if !columns.is_empty() && !columns.iter().any(|name| name == column) {
            db.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"), []).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_sqlite;

#[cfg(test)]
mod scoped_tests {
    use super::{test_sqlite::Sqlite, *};
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone, Copy, PartialEq)]
    enum Host {
        Works,
        NeverRuns,
        FailsBefore,
        FailsAfter,
    }
    /// Transactions only as one call around the work, as on Cloudflare.
    struct Scoped(Sqlite, Rc<Cell<Host>>);
    impl Backend for Scoped {
        fn dialect(&self) -> Dialect { Dialect::Sqlite }
        fn execute(&self, sql: &str, p: &[Param]) -> Result<usize, DbErr> { self.0.execute(sql, p) }
        fn execute_batch(&self, sql: &str) -> Result<(), DbErr> { self.0.execute_batch(sql) }
        fn query(&self, sql: &str, p: &[Param]) -> Result<Vec<Row>, DbErr> { self.0.query(sql, p) }
        fn begin(&self) -> Result<(), DbErr> { fail("not offered") }
        fn transactional(&self) -> bool { true }
        fn scoped(&self, work: &mut dyn FnMut() -> bool) -> Option<Result<(), DbErr>> {
            Some(match self.1.get() {
                Host::NeverRuns => Ok(()),
                Host::FailsBefore => fail("no space"),
                // a savepoint on its own is a transaction, and one can be inside another
                host => self.0.execute_batch("SAVEPOINT scoped").and_then(|()| {
                    let keep = work();
                    if keep && host == Host::Works { return self.0.execute_batch("RELEASE scoped"); }
                    self.0.execute_batch("ROLLBACK TO scoped; RELEASE scoped")?;
                    if host == Host::FailsAfter { fail("no space") } else { Ok(()) }
                }),
            })
        }
    }

    #[test]
    fn the_work_is_kept_or_undone_whole() {
        let host = Rc::new(Cell::new(Host::Works));
        let db = Db::new(Box::new(Scoped(Sqlite(rusqlite::Connection::open_in_memory().unwrap()), host.clone())));
        assert!(db.transactional() && !db.background());
        db.execute_batch("CREATE TABLE t (n INTEGER)").unwrap();
        let add = |n: i64| db.execute("INSERT INTO t VALUES (?1)", crate::params![n]).unwrap();
        let sum = || db.query_row("SELECT COALESCE(SUM(n), 0) FROM t", [], |r| r.get::<_, i64>(0)).unwrap();

        // kept, with a transaction inside that joins it
        let kept = db.transaction(|| -> Result<&str, ()> {
            add(1);
            assert!(db.in_transaction());
            db.transaction(|| { add(2); Ok::<_, ()>(()) }).unwrap()?;
            Ok("done")
        });
        assert_eq!((kept.unwrap(), sum(), db.in_transaction()), (Ok("done"), 3, false));

        // undone, what the inner one wrote included, and the refusal handed back
        let refused = db.transaction(|| -> Result<(), &str> {
            db.transaction(|| { add(10); Ok::<_, &str>(()) }).unwrap()?;
            add(20);
            Err("refused")
        });
        assert_eq!((refused.unwrap(), sum(), db.in_transaction()), (Err("refused"), 3, false));

        // a rehearsal is always undone, and never joins
        assert_eq!((db.rehearse(|| { add(5); sum() }).unwrap(), sum()), (8, 3));
        let inside = db.transaction(|| { add(1); Ok::<_, ()>(db.rehearse(|| add(5)).is_err()) });
        assert_eq!((inside.unwrap(), sum()), (Ok(true), 4));

        // the database itself failing is the outer error, and nothing stays marked as running
        for fault in [Host::NeverRuns, Host::FailsBefore, Host::FailsAfter] {
            host.set(fault);
            assert!(db.transaction(|| { add(100); Ok::<_, ()>(()) }).is_err());
            assert!(!db.in_transaction());
        }
        host.set(Host::Works);
        assert_eq!(sum(), 4);
    }

    #[test]
    fn a_refused_step_is_undone_and_the_transaction_goes_on() {
        let plain = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
        let scoped = Db::new(Box::new(Scoped(Sqlite(rusqlite::Connection::open_in_memory().unwrap()), Rc::new(Cell::new(Host::Works)))));
        for db in [plain, scoped] {
            db.execute_batch("CREATE TABLE t (n INTEGER)").unwrap();
            let add = |n: i64| db.execute("INSERT INTO t VALUES (?1)", crate::params![n]).unwrap();
            let sum = || db.query_row("SELECT COALESCE(SUM(n), 0) FROM t", [], |r| r.get::<_, i64>(0)).unwrap();
            let steps = || db.transaction(|| {
                add(1);
                let refused = db.savepoint(|| { add(10); Err::<(), _>("refused") }).unwrap();
                assert_eq!((refused, sum(), db.in_transaction()), (Err("refused"), 1, true));
                db.savepoint(|| { add(2); Ok::<_, ()>(()) }).unwrap()
            }).unwrap();
            assert_eq!((steps(), sum()), (Ok(()), 3));
            let undone = db.transaction(|| { db.savepoint(|| { add(5); Ok::<_, ()>(()) }).unwrap()?; Err::<(), _>(()) });
            assert_eq!((undone.unwrap(), sum()), (Err(()), 3));
            assert_eq!((db.savepoint(|| { add(7); Err::<(), _>(()) }).unwrap(), sum(), db.in_transaction()), (Err(()), 3, false));
        }
    }
}

#[cfg(test)]
mod list_index_names_tests {
    use super::*;
    struct NamesOnly;
    impl Backend for NamesOnly {
        fn dialect(&self) -> Dialect { Dialect::Postgres }
        fn execute(&self, _: &str, _: &[Param]) -> Result<usize, DbErr> { fail("names only") }
        fn execute_batch(&self, _: &str) -> Result<(), DbErr> { fail("names only") }
        fn query(&self, _: &str, _: &[Param]) -> Result<Vec<Row>, DbErr> { fail("names only") }
    }
    // T6 does not need a PostgreSQL connection.
    #[test]
    fn long_index_names_fit_postgres() {
        let db = Db::new(Box::new(NamesOnly));
        let long = "E".repeat(59);
        let changed = db.sort_index_name(&long, "", "changed");
        assert!(changed.len() <= 63);
        assert_ne!(changed, db.sort_index_name(&long, "", "base"));
        let names: Vec<String> = ["a", "d", "k"].iter().map(|s| db.sort_index_name(&"E".repeat(40), &"f".repeat(40), s)).collect();
        assert!(names.iter().all(|n| n.len() <= 63));
        assert_ne!(names[0], names[1]);
        assert_ne!(names[0], names[2]);
        assert_ne!(names[1], names[2]);
        assert_eq!(db.sort_index_name("E", "f", "a"), "kx_E_f~a");
    }
}
