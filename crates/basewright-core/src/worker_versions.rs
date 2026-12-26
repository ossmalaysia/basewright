//! Durable Object recovery points, kept outside the workspace contract.
use crate::db::{Db, DbErr, OptionalExtension};
use crate::params;

pub struct Upgrade {
    from: Option<String>,
    existing: bool,
}

/// Check before even creating the history table.
pub fn pending(db: &Db, version: &str) -> Result<Option<Upgrade>, DbErr> {
    let history: i64 = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='_worker_versions')",
        [],
        |r| r.get(0),
    )?;
    let from: Option<String> = if history == 0 {
        None
    } else {
        db.query_row(
            "SELECT to_version FROM _worker_versions ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?
    };
    if from.as_deref() == Some(version) {
        return Ok(None);
    }
    let existing = history != 0
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table'
             AND name NOT GLOB '_cf_*' AND name NOT GLOB '__miniflare_*'
             AND name NOT GLOB 'sqlite_*')",
            [],
            |r| r.get::<_, i64>(0),
        )? != 0;
    Ok(Some(Upgrade { from, existing }))
}

impl Upgrade {
    pub fn needs_bookmark(&self) -> bool {
        self.existing
    }

    /// Returns false when an existing workspace lacked a usable recovery point.
    pub fn record(self, db: &Db, version: &str, bookmark: Option<String>) -> Result<bool, DbErr> {
        let available = !self.needs_bookmark() || bookmark.is_some();
        // Durable Object SQLite groups synchronous writes automatically.
        db.transaction(|| {
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS _worker_versions (
                id INTEGER PRIMARY KEY, from_version TEXT, to_version TEXT NOT NULL,
                at INTEGER NOT NULL, bookmark TEXT)",
            )?;
            db.execute(
                "INSERT INTO _worker_versions (from_version, to_version, at, bookmark)
                        VALUES (?1, ?2, ?3, ?4)",
                params![self.from, version, crate::unix_millis() as i64, bookmark],
            )?;
            db.execute(
                "DELETE FROM _worker_versions WHERE id < (
                SELECT id FROM _worker_versions ORDER BY id DESC LIMIT 1 OFFSET 19)",
                [],
            )?;
            Ok(available)
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_sqlite::Sqlite;

    fn database() -> Db {
        Db::new(Box::new(Sqlite(
            rusqlite::Connection::open_in_memory().unwrap(),
        )))
    }

    fn note(db: &Db, version: &str, bookmark: Option<&str>) {
        let change = pending(db, version).unwrap().unwrap();
        assert_eq!(change.needs_bookmark(), bookmark.is_some());
        change
            .record(db, version, bookmark.map(String::from))
            .unwrap();
    }

    fn history(db: &Db) -> Vec<(Option<String>, String, Option<String>)> {
        db.prepare("SELECT from_version, to_version, bookmark FROM _worker_versions ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn new_workspace_skips_bookmark_and_same_version_skips_write() {
        let db = database();
        db.execute_batch(
            "CREATE TABLE _cf_KV (key TEXT);
             CREATE TABLE __miniflare_do_name (name TEXT)",
        )
        .unwrap();
        note(&db, "1", None);
        assert!(pending(&db, "1").unwrap().is_none());
        assert_eq!(history(&db), [(None, "1".into(), None)]);
    }

    #[test]
    fn legacy_workspace_records_before_a_failed_open() {
        let db = database();
        db.execute_batch(
            "CREATE TABLE _worker_meta (key TEXT, value TEXT);
                          CREATE TABLE _contract_versions (version INTEGER, yaml TEXT);
                          INSERT INTO _contract_versions VALUES (1, '[')",
        )
        .unwrap();
        note(&db, "2", Some("before"));
        let yaml = crate::changes::current_yaml(&db).unwrap();
        assert!(crate::changes::parse_and_check(&yaml).is_err());
        assert_eq!(history(&db), [(None, "2".into(), Some("before".into()))]);
    }

    #[test]
    fn downgrade_then_upgrade_follows_insertion_order() {
        let db = database();
        note(&db, "2", None);
        note(&db, "1", Some("a"));
        note(&db, "2", Some("b"));
        assert_eq!(
            history(&db),
            [
                (None, "2".into(), None),
                (Some("2".into()), "1".into(), Some("a".into())),
                (Some("1".into()), "2".into(), Some("b".into())),
            ]
        );
    }

    #[test]
    fn unavailable_bookmark_is_final_even_after_restore() {
        let db = database();
        note(&db, "1", None);
        note(&db, "2", Some("old"));
        db.execute("DELETE FROM _worker_versions WHERE id = 2", [])
            .unwrap();
        let change = pending(&db, "2").unwrap().unwrap();
        assert!(change.needs_bookmark());
        change.record(&db, "2", None).unwrap();
        assert!(pending(&db, "2").unwrap().is_none());
        assert_eq!(history(&db)[1], (Some("1".into()), "2".into(), None));
    }

    #[test]
    fn keeps_twenty_most_recent_versions() {
        let db = database();
        note(&db, "0", None);
        for i in 1..=25 {
            note(&db, &i.to_string(), Some("point"));
        }
        let rows = history(&db);
        assert_eq!(rows.len(), 20);
        assert_eq!(rows[0].1, "6");
        assert_eq!(rows[19].1, "25");
    }
}
