//! Limits belong to this database. A missing counter stays missing until
//! somebody needs a total, even if the type has seen years of writes.
use crate::db::OptionalExtension;
use crate::{dberr, params, ApiErr, Connection};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _limits (
    source TEXT NOT NULL, kind TEXT NOT NULL, max BIGINT NOT NULL, message TEXT,
    issued BIGINT NOT NULL DEFAULT 0, set_at TEXT, PRIMARY KEY(source, kind));
    CREATE TABLE IF NOT EXISTS _record_counts (
    entity TEXT PRIMARY KEY, n BIGINT NOT NULL, counted BIGINT NOT NULL);";

const HOUR: i64 = 3600;
const HEADROOM: i64 = 200;
type Result<T> = std::result::Result<T, ApiErr>;

#[derive(Default)]
struct Limits {
    records: Option<Limit>,
    files: Option<Limit>,
    sources: Value,
}

struct Limit {
    max: i64,
    message: Option<String>,
    source: String,
}

fn in_force(db: &Connection) -> Result<Limits> {
    let empty = json!({"records":null,"files":null});
    let mut limits = Limits {
        sources: json!({"server":empty,"site":empty}),
        ..Default::default()
    };
    let mut q = db
        .prepare("SELECT source,kind,max,message FROM _limits WHERE kind IN ('records','files') ORDER BY source")
        .map_err(dberr)?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,
                Limit {
                    source: r.get(0)?,
                    max: r.get(2)?,
                    message: r.get(3)?,
                },
            ))
        })
        .map_err(dberr)?;
    for row in rows {
        let (kind, limit) = row.map_err(dberr)?;
        limits.sources[limit.source.as_str()][kind.as_str()] = json!(limit.max);
        let slot = if kind == "records" {
            &mut limits.records
        } else {
            &mut limits.files
        };
        if slot.as_ref().is_none_or(|old| old.max > limit.max) {
            *slot = Some(limit);
        }
    }
    Ok(limits)
}

pub(crate) fn change(db: &Connection, ent: &str, delta: i64) -> Result<()> {
    db.execute(
        "UPDATE _record_counts SET n=CASE WHEN n + ?1 < 0 THEN 0 ELSE n + ?1 END WHERE entity=?2",
        params![delta, ent],
    )
    .map_err(dberr)?;
    Ok(())
}

#[derive(Default)]
struct Counts {
    by_type: BTreeMap<String, i64>,
    oldest: Option<i64>,
}

impl Counts {
    fn total(&self) -> i64 {
        self.by_type.values().sum()
    }
}

fn recount(db: &Connection, ent: &str, cutoff: i64) -> Result<(i64, i64)> {
    db.transaction(|| {
        // SQLite already holds the immediate writer lock. On PostgreSQL,
        // serialize with the UPDATE every insert and delete makes.
        if db.is_postgres() {
            db.execute(
                "INSERT INTO _record_counts(entity,n,counted) VALUES (?1,0,-1) ON CONFLICT DO NOTHING",
                params![ent],
            )
            .map_err(dberr)?;
            let pair: (i64, i64) = db
                .query_row(
                    "SELECT n,counted FROM _record_counts WHERE entity=?1 FOR UPDATE",
                    params![ent],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(dberr)?;
            if pair.1 >= cutoff && pair.1 >= 0 {
                return Ok(pair);
            }
        } else {
            // A report waiting for BEGIN IMMEDIATE may have been beaten to it.
            let fresh = db
                .query_row(
                    "SELECT n,counted FROM _record_counts WHERE entity=?1 AND counted>=?2",
                    params![ent, cutoff],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()
                .map_err(dberr)?;
            if let Some(pair) = fresh {
                return Ok(pair);
            }
        }
        let n: i64 = db
            .query_row(
                &format!("SELECT COUNT(*) FROM \"{}\"", ent.replace('"', "\"\"")),
                [],
                |r| r.get(0),
            )
            .map_err(dberr)?;
        let at = (crate::unix_millis() / 1000) as i64;
        db.execute(
            "INSERT INTO _record_counts(entity,n,counted) VALUES (?1,?2,?3)
            ON CONFLICT(entity) DO UPDATE SET n=excluded.n, counted=excluded.counted",
            params![ent, n, at],
        )
        .map_err(dberr)?;
        Ok((n, at))
    })
    .map_err(dberr)?
}

// Only the report may fall back to old numbers when another writer is busy.
fn busy(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    [
        "locked",
        "busy",
        "lock timeout",
        "could not obtain lock",
        "read-only",
        "readonly",
        "read only",
    ]
    .iter()
    .any(|s| lower.contains(*s))
}

fn counts(db: &Connection, c: &Value, age: Option<i64>, report: bool) -> Result<Counts> {
    let mut out = Counts::default();
    let mut q = db
        .prepare("SELECT entity,n,counted FROM _record_counts")
        .map_err(dberr)?;
    let saved = q
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))
        })
        .map_err(dberr)?
        .collect::<std::result::Result<BTreeMap<_, _>, _>>()
        .map_err(dberr)?;
    let now = (crate::unix_millis() / 1000) as i64;
    for ent in c["entities"].as_object().into_iter().flat_map(|m| m.keys()) {
        let mut pair = saved.get(ent).copied();
        // Even a cheap check must include types that predate the limit.
        if let Some(age) = age.or_else(|| pair.is_none().then_some(HOUR)) {
            if (!report || !db.in_transaction()) && pair.is_none_or(|(_, at)| at < 0 || at < now - age) {
                match recount(db, ent, now - age) {
                    Ok(fresh) => pair = Some(fresh),
                    Err(e) if report && busy(&e.2) => (),
                    Err(e) => return Err(e),
                }
            }
        }
        let (n, at) = pair.unwrap_or_default();
        out.by_type.insert(ent.clone(), n);
        out.oldest = Some(out.oldest.unwrap_or(at).min(at));
    }
    Ok(out)
}

/// An upper bound lets a batch persist any needed recount before
/// finding out which move each operation selects.
pub(crate) fn possible_creates(c: &Value, ent: &str) -> usize {
    c["entities"][ent]["lifecycle"]["transitions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| move_rows(Some(m)))
        .max()
        .unwrap_or_default()
}

pub(crate) fn move_rows(mv: Option<&Value>) -> usize {
    mv.and_then(|m| m["creates"].as_array())
        .into_iter()
        .flatten()
        .map(|entry| {
            if entry.get("for_each").is_some() {
                crate::move_creates::MAX_ROWS
            } else {
                1
            }
        })
        .sum()
}

/// A refusal rolls back the caller's transaction. Refresh near the
/// ceiling first, otherwise every retry would repeat the same full scans.
pub(crate) fn settle(db: &Connection, c: &Value, adding: usize) -> Result<()> {
    if adding == 0 || db.in_transaction() {
        return Ok(());
    }
    if let Some(limit) = in_force(db)?.records {
        if limit.max == 0 {
            return Ok(());
        }
        let headroom = adding.max(HEADROOM as usize) as i64;
        if counts(db, c, None, false)?.total().saturating_add(headroom) > limit.max {
            counts(db, c, Some(HOUR), false)?;
        }
    }
    Ok(())
}

/// Do not put a host message on the field: it belongs to the whole save.
fn refusal(limit: &Limit, records: bool) -> ApiErr {
    let kind = if records { "records" } else { "files" };
    let message = limit.message.clone().unwrap_or_else(|| {
        if limit.max == 0 {
            return format!("Adding {kind} is switched off for this app.");
        }
        let amount = if records {
            let mut n = limit.max.to_string();
            let len = n.len();
            for i in (1..len).rev() {
                if (len - i) % 3 == 0 {
                    n.insert(i, ',');
                }
            }
            if limit.max == 1 {
                "1 record".into()
            } else {
                format!("{n} records")
            }
        } else {
            let mut size = limit.max as f64;
            let mut unit = if limit.max == 1 { "byte" } else { "bytes" };
            for next in ["KB", "MB", "GB"] {
                // Promote before rounding would display 1024 of the smaller unit.
                if size < 1024.0 - 0.005 {
                    break;
                }
                size /= 1024.0;
                unit = next;
            }
            let shown = format!("{size:.2}");
            format!("{} {unit} for files", shown.trim_end_matches('0').trim_end_matches('.'))
        };
        format!(
            "This app has reached its limit of {amount}. You can still open, change, delete and export what is here."
        )
    });
    (403, "limit_reached", message, None)
}

// At the end of a transaction the counters already include the net change.
pub(crate) fn records(db: &Connection, c: &Value, net: i64, pending: bool) -> Result<()> {
    if net <= 0 {
        return Ok(());
    }
    let Some(limit) = in_force(db)?.records else {
        return Ok(());
    };
    let extra = if pending { net } else { 0 };
    if limit.max == 0
        || (counts(db, c, None, false)?.total().saturating_add(extra) > limit.max
            && counts(db, c, Some(HOUR), false)?.total().saturating_add(extra) > limit.max)
    {
        return Err(refusal(&limit, true));
    }
    Ok(())
}

#[derive(Default)]
struct Files {
    count: i64,
    bytes: i64,
    removed: i64,
}

fn files(db: &Connection) -> Result<Files> {
    let mut used = db
        .query_row(
            "SELECT COUNT(CASE WHEN detached_at IS NULL THEN 1 END),
        CAST(COALESCE(SUM(CASE WHEN detached_at IS NULL THEN size ELSE 0 END),0) AS BIGINT),
        CAST(COALESCE(SUM(CASE WHEN detached_at IS NOT NULL THEN size ELSE 0 END),0) AS BIGINT)
        FROM _files",
            [],
            |r| {
                Ok(Files {
                    count: r.get(0)?,
                    bytes: r.get(1)?,
                    removed: r.get(2)?,
                })
            },
        )
        .map_err(dberr)?;
    for sql in [
        "SELECT COUNT(*), CAST(COALESCE(SUM(size),0) AS BIGINT) FROM _asset_versions",
        "SELECT COUNT(*), CAST(COALESCE(SUM(size + COALESCE(pdf_size,0)),0) AS BIGINT) FROM _documents",
    ] {
        let (n, size): (i64, i64) = db.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?))).map_err(dberr)?;
        used.count += n;
        used.bytes += size;
    }
    Ok(used)
}

pub(crate) fn upload(db: &Connection, size: usize) -> Result<()> {
    if let Some(limit) = in_force(db)?.files {
        if limit.max == 0 || files(db)?.bytes.saturating_add(size as i64) > limit.max {
            return Err(refusal(&limit, false));
        }
    }
    Ok(())
}

/// May this many bytes of files be here in all?
pub(crate) fn files_fit(db: &Connection, bytes: i64) -> Result<()> {
    match in_force(db)?.files {
        Some(limit) if bytes > limit.max => Err(refusal(&limit, false)),
        _ => Ok(()),
    }
}

pub(crate) fn before_import(db: &Connection) -> Result<Option<i64>> {
    in_force(db)?.files.map(|_| files(db).map(|f| f.bytes)).transpose()
}

pub(crate) fn after_import(db: &Connection, before: Option<i64>) -> Result<()> {
    if let Some(before) = before {
        if let Some(limit) = in_force(db)?.files {
            let after = files(db)?.bytes;
            if after > before && after > limit.max {
                return Err(refusal(&limit, false));
            }
        }
    }
    Ok(())
}

pub(crate) fn usage(db: &Connection, contract: &Value) -> Result<Value> {
    let limits = in_force(db)?;
    let rows = counts(db, contract, Some(24 * HOUR), true)?;
    let used = files(db)?;
    let current = |limit: Option<Limit>, n: i64| {
        limit.map(|l| {
            json!({
                "max":l.max, "reached":n >= l.max, "set_by":l.source
            })
        })
    };
    let total = rows.total();
    Ok(json!({
        "at":crate::now(),
        "paused":crate::pause::stored(db)?,
        "records":{"total":total,"by_type":rows.by_type,"counted_at":rows.oldest.filter(|at| *at>0).map(|at| crate::iso(at as u64*1000))},
        "files":{"count":used.count,"bytes":used.bytes,"removed_bytes":used.removed},
        "database":{"bytes":db.size()},
        "limits":{"records":current(limits.records,total),"files":current(limits.files,used.bytes)},
        "limits_set":limits.sources
    }))
}

const MAX: i64 = 9_007_199_254_740_991;
type Settings = BTreeMap<String, (i64, Option<String>)>;

fn message(s: &str) -> Option<String> {
    let text = s.trim();
    (!text.is_empty() && text.chars().count() <= 300 && !s.chars().any(char::is_control)).then(|| text.into())
}

fn invalid(why: impl Into<String>) -> ApiErr {
    (422, "invalid_limits", why.into(), None)
}

fn parse(v: &Value) -> Result<Settings> {
    let mut settings = Settings::new();
    for (kind, item) in v.as_object().ok_or_else(|| invalid("limits must be an object"))? {
        if !matches!(kind.as_str(), "records" | "files") {
            return Err(invalid(format!("Unknown limit: {kind}")));
        }
        if item.is_null() {
            continue;
        }
        if let Some(key) = item
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .find(|k| !matches!(k.as_str(), "max" | "message"))
        {
            return Err(invalid(format!("Unknown field: {kind}.{key}")));
        }
        let max = item["max"]
            .as_i64()
            .filter(|n| (0..=MAX).contains(n))
            .ok_or_else(|| invalid(format!("{kind}.max must be a whole number from 0 to {MAX}")))?;
        let text = item
            .get("message")
            .map(|m| {
                m.as_str().and_then(message).ok_or_else(|| {
                    invalid(format!(
                        "{kind}.message must be 1 to 300 characters without control characters"
                    ))
                })
            })
            .transpose()?;
        settings.insert(kind.clone(), (max, text));
    }
    Ok(settings)
}

fn stored(db: &Connection, source: &str) -> Result<Settings> {
    let mut q = db
        .prepare("SELECT kind,max,message FROM _limits WHERE source=?1 AND kind <> 'all'")
        .map_err(dberr)?;
    q.query_map(params![source], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?),
        ))
    })
    .map_err(dberr)?
    .collect::<std::result::Result<Settings, _>>()
    .map_err(dberr)
}

fn replace(db: &Connection, source: &str, values: &Settings, issued: i64) -> Result<()> {
    db.execute("DELETE FROM _limits WHERE source=?1 AND kind <> 'all'", params![source])
        .map_err(dberr)?;
    for (kind, (max, text)) in values {
        db.execute(
            "INSERT INTO _limits(source,kind,max,message,issued,set_at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![source, kind, max, text, issued, crate::now()],
        )
        .map_err(dberr)?;
    }
    Ok(())
}

pub(crate) fn apply(db: &Connection, v: &Value) -> Result<bool> {
    let values = parse(&v["limits"])?;
    let issued = v["iat"].as_i64().unwrap_or_default();
    db.transaction(|| {
        // Keep the ordering barrier even when both limits have been lifted.
        let n = db
            .execute(
                "INSERT INTO _limits(source,kind,max,issued,set_at) VALUES ('site','all',0,?1,?2)
            ON CONFLICT(source,kind) DO UPDATE SET issued=excluded.issued,set_at=excluded.set_at
            WHERE _limits.issued <= excluded.issued",
                params![issued, crate::now()],
            )
            .map_err(dberr)?;
        if n == 0 {
            return Ok(false);
        }
        if stored(db, "site")? != values {
            replace(db, "site", &values, issued)?;
            crate::audit_checked(db, "_limits", "site", "set limits")?;
        }
        Ok(true)
    })
    .map_err(dberr)?
}

/// Called once by each server at open, never by request threads or tools.
/// Opening a database with the same settings must leave it untouched.
pub fn configure(
    db: &Connection,
    links: bool,
    get: impl Fn(&str) -> Option<String>,
    warn: impl Fn(&str),
) -> std::result::Result<(), String> {
    let setting = |key: &str| get(key).filter(|v| !v.trim().is_empty());
    let text = setting("BASEWRIGHT_LIMIT_MESSAGE").and_then(|s| {
        let text = message(&s);
        if text.is_none() {
            warn("Ignoring invalid BASEWRIGHT_LIMIT_MESSAGE");
        }
        text
    });
    let mut values = Settings::new();
    for (key, kind) in [
        ("BASEWRIGHT_MAX_RECORDS", "records"),
        ("BASEWRIGHT_MAX_FILES_MB", "files"),
    ] {
        let Some(s) = setting(key) else { continue };
        let limit = if kind == "records" {
            s.trim().parse::<i64>().ok().filter(|n| *n >= 0)
        } else {
            s.trim()
                .parse::<f64>()
                .ok()
                .map(|mb| mb * 1048576.0)
                .filter(|bytes| (0.0..=MAX as f64).contains(bytes))
                .map(|bytes| bytes as i64)
        };
        if let Some(n) = limit {
            values.insert(kind.into(), (n, text.clone()));
        } else {
            warn(&format!("Ignoring invalid {key}"));
        }
    }
    let sync = || -> Result<()> {
        let changed = stored(db, "server")? != values;
        let clear = !links
            && db
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM _limits WHERE source='site') + (SELECT COUNT(*) FROM _paused)",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(dberr)?
                > 0;
        if !changed && !clear {
            return Ok(());
        }
        db.transaction(|| {
            if changed {
                replace(db, "server", &values, 0)?;
            }
            if clear {
                // Without sign-in links nobody could lift these or end a pause.
                crate::pause::set(db, false, i64::MAX)?;
                db.execute_batch("DELETE FROM _limits WHERE source='site'; DELETE FROM _paused;")
                    .map_err(dberr)?;
            }
            Ok(())
        })
        .map_err(dberr)?
    };
    sync().map_err(|e| e.2)
}
