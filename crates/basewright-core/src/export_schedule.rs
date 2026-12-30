//! Timed named exports on native production servers. Claim the most recent
//! elapsed slot and enqueue its job in one transaction across all instances.
use crate::{
    automations::{clock, def_hash},
    db::{Db, OptionalExtension},
    dberr, params, ApiErr,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

struct Schedule<'a> {
    every: clock::Every,
    run_as: &'a str,
    filters: Map<String, Value>,
}

fn parse(def: &Value) -> Result<Schedule<'_>, &'static str> {
    let schedule = &def["schedule"];
    let opts = schedule
        .as_object()
        .ok_or("expected a map with every, run_as and optional filters")?;
    if opts
        .keys()
        .any(|k| !matches!(k.as_str(), "every" | "run_as" | "filters"))
    {
        return Err("use only every, run_as and filters");
    }
    let every =
        clock::every(schedule).ok_or("every must specify an hourly, daily, weekly or monthly schedule")?;
    let run_as = schedule["run_as"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.@+".contains(&b))
        })
        .ok_or("run_as must be a user name")?;
    let mut filters = Map::new();
    if let Some(raw) = opts.get("filters") {
        if raw.to_string().len() > 16_384 {
            return Err("filters exceed the 16 KiB job limit");
        }
        for (key, val) in raw.as_object().ok_or("filters must be a map")? {
            if !def["filters"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(key.as_str())))
                || !(val.is_string() || val.is_boolean() || val.is_number())
            {
                return Err("filters must use declared export filters with scalar values");
            }
            filters.insert(key.clone(), val.clone());
        }
    }
    Ok(Schedule {
        every,
        run_as,
        filters,
    })
}

pub fn check(name: &str, def: &Value) -> Vec<String> {
    if def.get("schedule").is_none() {
        return vec![];
    }
    parse(def)
        .err()
        .map(|e| format!("exports.{name}.schedule: {e}"))
        .into_iter()
        .collect()
}

pub fn ensure(db: &Db) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS _export_schedules (
        name TEXT PRIMARY KEY, armed_hash TEXT NOT NULL, last_slot BIGINT NOT NULL
    );",
    )
    .map_err(|e| e.to_string())
}

/// Called only by the native production runner. The first tick arms a new or
/// changed definition, so installing a schedule never replays an earlier slot.
pub fn tick(db: &Db, c: &Value, version: i64) -> Result<(), ApiErr> {
    tick_at(db, c, version, crate::unix_millis() as i64)
}

// Check the version under the same lock as a contract change. A stale runner
// may neither revive a removed schedule nor enqueue a job under old permissions.
fn current(db: &Db, version: i64) -> Result<bool, ApiErr> {
    if db.is_postgres() {
        db.query_row("SELECT pg_advisory_xact_lock(1262830924, 1)", [], |_| Ok(()))
            .map_err(dberr)?;
    }
    db.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM _contract_versions",
        [],
        |r| Ok(r.get::<_, i64>(0)? == version),
    )
    .map_err(dberr)
}

fn tick_at(db: &Db, c: &Value, version: i64, now: i64) -> Result<(), ApiErr> {
    if !db.background() || crate::pause::on(db) {
        return Ok(());
    }
    let tz = crate::timezone_offset(c).map_err(|e| (422, "invalid_timezone", e, None))?;
    // Usually no schedule is due. A single read avoids taking a write lock
    // every idle period. The conditional writes below resolve concurrent ticks.
    let mut active = db
        .prepare("SELECT name, armed_hash, last_slot FROM _export_schedules WHERE armed_hash <> ''")
        .map_err(dberr)?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, i64>(2)?),
            ))
        })
        .map_err(dberr)?
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(dberr)?;
    let mut first_error = None;
    for (name, def) in c["exports"].as_object().into_iter().flatten() {
        if def.get("schedule").is_none() {
            continue;
        }
        let previous = active.remove(name);
        let schedule = parse(def).map_err(|s| (422, "invalid_export_schedule", s.into(), None))?;
        let fingerprint = format!("{}@{tz}", def_hash(def));
        let slot = schedule.every.latest(now, tz);
        if previous.is_some_and(|(hash, last)| hash == fingerprint && last >= slot) {
            continue;
        }

        // Keep failures isolated. A failed job insert rolls back just its own
        // claim, ready to retry on the next tick while other exports proceed.
        let result = db
            .transaction(|| {
                if !current(db, version)? {
                    return Ok(());
                }
                if !claim(db, name, &fingerprint, slot)? {
                    return Ok(());
                }
                // Serialize with access changes on this account. SQLite already
                // owns the write lock. Never substitute the server's own actor.
                let exists = !db.is_postgres()
                    || db
                        .query_row(
                            "SELECT name FROM _users WHERE name = ?1 FOR UPDATE",
                            params![schedule.run_as],
                            |_| Ok(()),
                        )
                        .optional()
                        .map_err(dberr)?
                        .is_some();
                let actor = if exists {
                    crate::users::actor_for(db, schedule.run_as)
                } else {
                    None
                };
                let old = crate::ctx();
                crate::set_ctx(schedule.run_as, "schedule");
                let outcome = match actor.filter(|actor| crate::exports::allowed(c, actor, name)) {
                    Some(actor) => {
                        crate::jobs::schedule(db, c, &actor, name, &schedule.filters, version).map(|_| ())
                    }
                    // Never retry an unauthorized slot under later, possibly broader access.
                    None => crate::audit_checked(
                        db,
                        "_exports",
                        name,
                        "scheduled export skipped (account or permission unavailable)",
                    )
                    .map(|_| ()),
                };
                crate::set_ctx(&old.0, &old.1);
                outcome
            })
            .map_err(dberr)?;
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }

    // Keep the last slot even while disabled, including across a clock rewind.
    if !active.is_empty() {
        db.transaction(|| {
            if current(db, version)? {
                for (name, (hash, _)) in active {
                    db.execute(
                        "UPDATE _export_schedules SET armed_hash = '' WHERE name = ?1 AND armed_hash = ?2",
                        params![name, hash],
                    )
                    .map_err(dberr)?;
                }
            }
            Ok::<_, ApiErr>(())
        })
        .map_err(dberr)??;
    }
    first_error.map_or(Ok(()), Err)
}

/// First sighting or definition change sets the watermark without firing.
/// For an existing definition exactly one writer can advance it per slot.
fn claim(db: &Db, name: &str, hash: &str, slot: i64) -> Result<bool, ApiErr> {
    db.execute(
        "INSERT INTO _export_schedules (name, armed_hash, last_slot) VALUES (?1, ?2, ?3)
         ON CONFLICT (name) DO UPDATE SET armed_hash = excluded.armed_hash,
            last_slot = CASE WHEN _export_schedules.last_slot > excluded.last_slot THEN _export_schedules.last_slot ELSE excluded.last_slot END
         WHERE _export_schedules.armed_hash <> excluded.armed_hash",
        params![name, hash, slot],
    ).map_err(dberr)?;
    let advanced = db.execute("UPDATE _export_schedules SET last_slot = ?3 WHERE name = ?1 AND armed_hash = ?2 AND last_slot < ?3",
        params![name, hash, slot]).map_err(dberr)?;
    Ok(advanced == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_sqlite::Sqlite;
    use serde_json::json;

    fn contract() -> Value {
        json!({
            "app":{"timezone":"+08:00"},
            "roles":{"reader":{}},
            "entities":{"Item":{"fields":{"code":{"type":"text"}}}},
            "exports":{"items":{
                "roles":["reader"], "entity":"Item", "format":"csv",
                "columns":[{"field":"code"}], "filters":["code"],
                "schedule":{"every":"monthly on 1 at 09:00","run_as":"reporter","filters":{"code":"X"}}
            }}
        })
    }

    fn open(c: &Value) -> Db {
        let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
        crate::changes::ensure(&db).unwrap();
        crate::users::ensure(&db).unwrap();
        crate::ensure_tables(&db, c).unwrap();
        ensure(&db).unwrap();
        db
    }

    #[test]
    fn validate_every_account_and_filters() {
        assert!(parse(&json!({"schedule":{"every":"hourly","run_as":"lee+work"}})).is_ok());
        let mut c = contract();
        assert!(crate::exports::check(&c).is_empty());
        for value in [
            Value::Null,
            json!([]),
            json!({}),
            json!({"every":"hourly"}),
            json!({"every":"hourly","run_as":" "}),
            json!({"every":"hourly","run_as":"a","roles":["reader"]}),
            json!({"every":"monthly on 32 at 01:00","run_as":"a"}),
            json!({"every":"hourly","run_as":"a","filters":null}),
            json!({"every":"hourly","run_as":"a","filters":{"limit":1}}),
            json!({"every":"hourly","run_as":"a","filters":{"code":[]}}),
        ] {
            c["exports"]["items"]["schedule"] = value;
            assert!(
                crate::exports::check(&c)
                    .iter()
                    .any(|e| e.contains("items.schedule")),
                "{c}"
            );
        }
    }

    #[test]
    fn claims_are_atomic_idempotent_and_rollback_on_failure() {
        let db = open(&contract());
        assert!(!claim(&db, "items", "v1", 1).unwrap());
        let refused = db
            .transaction(|| {
                assert!(claim(&db, "items", "v1", 2).unwrap());
                Err::<(), _>("insert failed")
            })
            .unwrap();
        assert_eq!(refused, Err("insert failed"));
        assert!(claim(&db, "items", "v1", 2).unwrap());
        assert!(!claim(&db, "items", "v1", 2).unwrap());
        assert!(!claim(&db, "items", "v1", 1).unwrap());
        assert!(!claim(&db, "items", "v2", 5).unwrap());
        assert!(claim(&db, "items", "v2", 6).unwrap());
    }

    #[test]
    fn two_separate_runners_share_one_claim() {
        let path = std::env::temp_dir().join(format!("basewright-schedule-{}.db", crate::new_id()));
        let connect = || Db::new(Box::new(Sqlite(rusqlite::Connection::open(&path).unwrap())));
        let db = connect();
        ensure(&db).unwrap();
        assert!(!claim(&db, "items", "v1", 1).unwrap());
        drop(db);
        let barrier = std::sync::Barrier::new(2);
        let compete = || {
            let db = connect();
            barrier.wait();
            db.transaction(|| claim(&db, "items", "v1", 2)).unwrap().unwrap()
        };
        let (a, b) = std::thread::scope(|s| {
            let other = s.spawn(compete);
            (compete(), other.join().unwrap())
        });
        std::fs::remove_file(path).unwrap();
        assert_ne!(a, b);
    }

    fn month(m: i64) -> i64 {
        // 09:00 in UTC+08 on the first day of this month.
        basewright_expr::time::days_from_civil(2026, m, 1) * 86_400_000 + 3_600_000
    }

    #[test]
    fn scheduled_interactive_export_queues_only_once_and_rolls_back_on_failure() {
        let mut c = contract();
        c["exports"]["items"]["execution"] = json!("immediate");
        let db = open(&c);
        let version = crate::changes::record_version(&db, &c.to_string(), "owner", None, "initial").unwrap();
        db.execute("INSERT INTO _users (name, role, salt, hash, rounds, roles) VALUES ('reporter', 'use', '', '', 1, ?1)",
            params![json!(["reader"]).to_string()]).unwrap();
        let old = crate::ctx();
        tick_at(&db, &c, version, month(1)).unwrap();
        db.execute_batch(
            "CREATE TRIGGER refuse_job BEFORE INSERT ON _jobs BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
        assert!(tick_at(&db, &c, version, month(2)).is_err());
        assert_eq!(crate::ctx(), old);
        db.execute_batch("DROP TRIGGER refuse_job;").unwrap();
        tick_at(&db, &c, version, month(2)).unwrap();
        tick_at(&db, &c, version, month(2) + 2000).unwrap();
        let count: i64 = db.query_row(
            "SELECT COUNT(*) FROM _jobs WHERE owner = 'reporter' AND name = 'items' AND status = 'queued' AND args = ?1",
            params![json!({"code":"X"}).to_string()], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
        let audited: i64 = db.query_row(
            "SELECT COUNT(*) FROM _audit WHERE actor = 'reporter' AND surface = 'schedule' AND action = 'queue export items'",
            [], |r| r.get(0)).unwrap();
        assert_eq!(audited, 1);
        assert_eq!(crate::ctx(), old);
    }

    #[test]
    fn a_paused_app_starts_no_export_and_goes_on_with_the_newest_slot() {
        let c = contract();
        let db = open(&c);
        let tried = || db.query_row("SELECT COUNT(*) FROM _audit WHERE surface = 'schedule'", [], |r| r.get::<_, i64>(0)).unwrap();
        tick_at(&db, &c, 0, month(1)).unwrap();
        db.execute("INSERT INTO _paused VALUES (1,1,0)", []).unwrap();
        tick_at(&db, &c, 0, month(2)).unwrap();
        tick_at(&db, &c, 0, month(3)).unwrap();
        assert_eq!(tried(), 0);
        db.execute("UPDATE _paused SET paused=0", []).unwrap();
        tick_at(&db, &c, 0, month(3) + 1000).unwrap();
        assert_eq!(tried(), 1);
    }

    #[test]
    fn missed_slots_skip_unauthorized_actors_and_rearm_after_removal() {
        let mut c = contract();
        let db = open(&c);
        let skipped = || {
            db.query_row("SELECT COUNT(*) FROM _audit WHERE actor = 'reporter' AND surface = 'schedule' AND action LIKE 'scheduled export skipped%'", [], |r| r.get::<_, i64>(0)).unwrap()
        };
        let old = crate::ctx();
        tick_at(&db, &c, 0, month(1)).unwrap();
        tick_at(&db, &c, 0, month(2) - 1).unwrap();
        assert_eq!(skipped(), 0);
        // Absent account and three missed cycles. Only April is attempted.
        tick_at(&db, &c, 0, month(4)).unwrap();
        tick_at(&db, &c, 0, month(4) + 1000).unwrap();
        assert_eq!(skipped(), 1);
        db.execute(
            "INSERT INTO _users (name, role, salt, hash, rounds) VALUES ('reporter', 'use', '', '', 1)",
            [],
        )
        .unwrap();
        tick_at(&db, &c, 0, month(5)).unwrap(); // missing role
        assert_eq!(skipped(), 2);
        crate::users::set_roles(&db, "reporter", &["reader".into()]).unwrap();
        db.execute("INSERT INTO _suspended_users (name) VALUES ('reporter')", [])
            .unwrap();
        tick_at(&db, &c, 0, month(6)).unwrap();
        assert_eq!(skipped(), 3);
        assert_eq!(crate::ctx(), old);
        c["exports"]["items"]["schedule"]["filters"]["code"] = json!("Y");
        tick_at(&db, &c, 0, month(7)).unwrap(); // changed definition
        tick_at(&db, &json!({}), 0, month(8)).unwrap(); // removed
        tick_at(&db, &c, 0, month(9)).unwrap(); // restored
        tick_at(&db, &c, 1, month(10)).unwrap(); // version mismatch
        assert_eq!(skipped(), 3);
        tick_at(&db, &c, 0, month(10)).unwrap();
        assert_eq!(skipped(), 4);
    }
}
