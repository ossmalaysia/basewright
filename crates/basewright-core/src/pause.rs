//! The trusted site can pause an app it keeps from people. Until it says so
//! again nothing runs by itself: what is due waits in its queue. Every host
//! asks here before it takes the next piece of work, so work in progress stops
//! at its next step too.
use crate::agents::email;
use crate::db::OptionalExtension;
use crate::{dberr, params, ApiErr, Connection};
use serde_json::Value;

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _paused (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1), paused INTEGER NOT NULL, issued BIGINT NOT NULL);";

pub(crate) fn stored(db: &Connection) -> Result<bool, ApiErr> {
    let paused = db.query_row("SELECT paused FROM _paused", [], |r| r.get::<_, i64>(0));
    Ok(paused.optional().map_err(dberr)? == Some(1))
}

/// Is this app paused? Also when that can't be read: nothing may leave a
/// paused app, and what is due only waits for the next look. A practice copy
/// sends nothing and works for whoever started it.
pub fn on(db: &Connection) -> bool {
    !email::practice_active(db) && stored(db).unwrap_or(true)
}

/// Pauses the app or lets it go on. False when a later call has been here already.
pub(crate) fn apply(db: &Connection, v: &Value) -> Result<bool, ApiErr> {
    let Some(paused) = v["paused"].as_bool() else {
        return Err((422, "invalid_pause", "paused must be true or false".into(), None));
    };
    let applied = db
        .transaction(|| {
            let before = stored(db)?;
            let n = db
                .execute(
                    "INSERT INTO _paused(singleton,paused,issued) VALUES (1,?1,?2)
                ON CONFLICT(singleton) DO UPDATE SET paused=excluded.paused,issued=excluded.issued
                WHERE _paused.issued <= excluded.issued",
                    params![i64::from(paused), v["iat"].as_i64()],
                )
                .map_err(dberr)?;
            if n > 0 && before != paused {
                crate::audit_checked(db, "_paused", "site", if paused { "pause" } else { "resume" })?;
            }
            Ok::<_, ApiErr>(n > 0)
        })
        .map_err(dberr)??;
    if applied && !paused {
        // what waited is due now
        crate::automations::mark_queued();
    }
    Ok(applied)
}
