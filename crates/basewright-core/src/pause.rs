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

/// The signed call: `paused` and the time it was issued.
pub(crate) fn apply(db: &Connection, v: &Value) -> Result<bool, ApiErr> {
    let Some(paused) = v["paused"].as_bool() else {
        return Err((422, "invalid_pause", "paused must be true or false".into(), None));
    };
    set(db, paused, v["iat"].as_i64().unwrap_or_default())
}

/// Pauses the app or lets it go on. False when a later call has been here already.
pub fn set(db: &Connection, paused: bool, issued: i64) -> Result<bool, ApiErr> {
    let applied = db
        .transaction(|| {
            let before = stored(db)?;
            let n = db
                .execute(
                    "INSERT INTO _paused(singleton,paused,issued) VALUES (1,?1,?2)
                ON CONFLICT(singleton) DO UPDATE SET paused=excluded.paused,issued=excluded.issued
                WHERE _paused.issued <= excluded.issued",
                    params![i64::from(paused), issued],
                )
                .map_err(dberr)?;
            if n > 0 && before != paused {
                crate::audit_checked(db, "_paused", "site", if paused { "pause" } else { "resume" })?;
                if !paused {
                    end_late(db, issued)?;
                }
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

/// What was due longer ago than this when the app goes on isn't done by itself any more.
const LATE_MS: i64 = 24 * 3_600_000;
const LATE: &str = "The app was paused when this was due, more than a day ago. Start it again if it is still needed.";

/// After a long pause nobody should get weeks of email at once. Work that is
/// too late ends as failed, where a person can start it again, and the admins
/// are told once.
fn end_late(db: &Connection, issued: i64) -> Result<(), ApiErr> {
    let (now, at) = (crate::unix_millis() as i64, crate::now());
    let before = now - LATE_MS;
    let run = |sql: &str, values: Vec<crate::db::Param>| db.execute(sql, values).map_err(dberr);
    // the record takes in the result at the queue's next turn, as after any send
    let emails = run(
        "UPDATE _sends SET state='failed', error=?1, due_at=NULL, apply_at=?2, updated_at=?3 WHERE state='queued' AND due_at<=?4",
        params![LATE, now, at, before],
    )?;
    let webhooks = run(
        "UPDATE _webhook_outbox SET status='failed', error=?1, updated_at=?2 WHERE status IN ('queued','sending') AND due_at<=?3",
        params![LATE, at, before],
    )?;
    let automations = run(
        "UPDATE _automation_runs SET status='failed', error=?1, updated_at=?2 WHERE status='queued' AND due_at<=?3
            AND automation NOT IN (SELECT name FROM _automation_settings WHERE paused=1)",
        params![LATE, at, before],
    )?;
    let tasks = crate::agents::end_late(db, before, LATE)?;
    run(
        "UPDATE _push_outbox SET status='dropped', updated_at=?1 WHERE status IN ('queued','sending') AND due_at<=?2",
        params![at, before],
    )?;
    // no due time says how old these are, so the manager decides
    run("UPDATE _employee_mail_drafts SET pending_version=NULL WHERE pending_version IS NOT NULL", params![])?;

    let left: Vec<String> = [
        (emails, "email", "emails"),
        (webhooks, "webhook delivery", "webhook deliveries"),
        (automations, "automation run", "automation runs"),
        (tasks, "task of a digital employee", "tasks of digital employees"),
    ]
    .into_iter()
    .filter(|(n, ..)| *n > 0)
    .map(|(n, one, many)| format!("{n} {}", if n == 1 { one } else { many }))
    .collect();
    if !left.is_empty() {
        let body = format!("Due more than a day ago, so not done: {}. Start again what is still needed.", left.join(", "));
        let url = if automations > 0 { "#/Automations" } else { "#/Connectors" };
        crate::push::notify_admins_checked(db, &format!("pause-late-{issued}"), "This app was paused", &body, url)?;
    }
    Ok(())
}
