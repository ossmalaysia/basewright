//! Native background work. A dedicated connection reads the database's
//! current contract and drains ready jobs without occupying an HTTP thread.
//! Core owns job claims, version checks, result publication and expiry.
use crate::backends;
use basewright_core::changes;
use basewright_core::db::{Db, OptionalExtension};
use serde_json::Value;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(super) const POLL: Duration = Duration::from_secs(1);

/// A second connection to a private SQLite database would see an empty app.
pub(super) fn private_db(target: &str) -> bool {
    target.is_empty()
        || target == ":memory:"
        || target.strip_prefix("file:").is_some_and(|uri| {
            let (file, query) = uri.split_once('?').unwrap_or((uri, ""));
            file.is_empty() || file == ":memory:" || query.split('&').any(|p| p == "mode=memory")
        })
}

/// Schedules are opt-in. Their cadence survives reconnects and failed ticks.
pub(super) struct Schedule(Option<Instant>);

impl Schedule {
    pub(super) fn new(production: bool) -> Self {
        Self(production.then(Instant::now))
    }

    fn due(&mut self, now: Instant) -> bool {
        if self.0.is_some_and(|at| now >= at) {
            self.0 = Some(now + Duration::from_secs(30));
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(super) struct Active(Option<(i64, Value)>);

impl Active {
    /// Read the version and its YAML in one statement, keeping large
    /// unchanged contracts off the wire. Never fall back to stale rules
    /// when the read or contract validation fails.
    fn refresh(&mut self, db: &Db) -> Result<Option<&(i64, Value)>, &'static str> {
        let known = self.0.as_ref().map(|(v, _)| *v);
        let latest = db
            .query_row(
                "SELECT version, CASE WHEN version = ?1 THEN NULL ELSE yaml END
             FROM _contract_versions ORDER BY version DESC LIMIT 1",
                basewright_core::params![known],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(|_| "contract_read")?;
        match latest {
            None => self.0 = None, // workspace setup
            Some((version, Some(text))) => {
                let contract = changes::parse_and_check(&text).map_err(|_| "invalid_contract")?;
                self.0 = Some((version, contract));
            }
            Some((version, None)) if Some(version) == known => {}
            _ => return Err("contract_read"),
        }
        Ok(self.0.as_ref())
    }

    pub(super) fn tick(&mut self, db: &Db, schedule: &mut Schedule) -> Result<bool, &'static str> {
        let Some((version, contract)) = self.refresh(db)? else {
            return Ok(false);
        };
        if schedule.due(Instant::now()) {
            basewright_core::set_clock(contract);
            if let Err(e) = basewright_core::export_schedule::tick(db, contract, *version) {
                eprintln!("basewright: export schedule check failed ({})", e.1);
            }
        }
        basewright_core::set_clock(contract);
        basewright_core::jobs::tick(db, contract, *version).map_err(|e| e.1)
    }
}

/// Dropping the sender ends the loop after the current job. Always poll on
/// startup and after idle periods, including on servers that receive no HTTP
/// requests of their own. No process-local write lock spans the job.
pub(super) fn start(target: &str, production: bool) -> std::io::Result<mpsc::Sender<()>> {
    let target = target.to_owned();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("basewright-jobs".into())
        .spawn(move || {
            let mut schedule = Schedule::new(production);
            let mut connection = None;
            let mut delay = Duration::ZERO;
            let mut last_error = None;
            while !matches!(rx.recv_timeout(delay), Err(mpsc::RecvTimeoutError::Disconnected)) {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if connection.is_none() {
                        connection = Some((
                            backends::open(&target).map_err(|_| "connection")?,
                            Active::default(),
                        ));
                    }
                    let (db, active) = connection.as_mut().unwrap();
                    active.tick(db, &mut schedule)
                }))
                .unwrap_or(Err("worker_panic"));
                match outcome {
                    Ok(processed) => {
                        last_error = None;
                        delay = if processed { Duration::ZERO } else { POLL };
                    }
                    Err(code) => {
                        // A failed transaction or connection must not affect
                        // the next attempt. Keep credentials and job data out of logs.
                        connection = None;
                        if last_error != Some(code) {
                            eprintln!("basewright: background job runner failed ({code}), retrying");
                            last_error = Some(code);
                        }
                        delay = Duration::from_secs(3);
                    }
                }
            }
        })?;
    Ok(tx)
}

/// Training uses its own connection and worker, separate from scheduled jobs and live staff runs.
pub(super) fn start_training(target: &str, manager: crate::agent_server::Manager, lock: Option<std::sync::Arc<crate::performance::WriteQueue>>) -> std::io::Result<()> {
    use basewright_core::agents::{self, training};
    let target = target.to_owned();
    let wake = manager.training_waker();
    std::thread::Builder::new().name("basewright-training".into()).spawn(move || {
        let mut connection = None;
        let mut active = Active::default();
        let mut delay = Duration::ZERO;
        loop {
            if matches!(wake.recv_timeout(delay), Err(mpsc::RecvTimeoutError::Disconnected)) { return; }
            while wake.try_recv().is_ok() {}
            let result = (|| -> Result<bool, String> {
                if connection.is_none() {
                    let db = backends::open(&target).map_err(|_| "connection")?;
                    connection = Some(basewright_core::App {
                        db, contract: Value::Null, contract_path: String::new(),
                        throttle: Default::default(), files: None,
                    });
                }
                let app = connection.as_mut().unwrap();
                let work = {
                    let _write = lock.as_ref().map(|l| l.lock("Training"));
                    let Some((_, contract)) = active.refresh(&app.db)? else { return Ok(false) };
                    app.contract.clone_from(contract);
                    basewright_core::set_clock(&app.contract);
                    agents::set_host(Some(std::sync::Arc::new(manager.clone())));
                    let work = training::claim(app);
                    agents::set_host(None);
                    work.map_err(|e| e.1)?
                };
                let Some(work) = work else { return Ok(false) };
                let id = work.id.clone();
                let output = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| training::execute(work, &app.db,
                    |p, r| manager.chat(p, r), |p, j| manager.delegate(p, j), || {
                        let _write = lock.as_ref().map(|l| l.lock("Training"));
                        training::heartbeat(&app.db, &id)
                    },
                )));
                let _write = lock.as_ref().map(|l| l.lock("Training"));
                match output {
                    Ok(Ok(value)) => training::finish(&app.db, &id, &value),
                    Ok(Err(e)) => training::fail(&app.db, &id, &e.2),
                    Err(_) => training::fail(&app.db, &id, "The practice worker panicked"),
                }.map_err(|e| e.1)?;
                Ok(true)
            })();
            delay = match result {
                Ok(true) => Duration::ZERO,
                Ok(false) => crate::agent_server::POLL,
                Err(code) => {
                    eprintln!("basewright: training worker failed ({code}), retrying");
                    connection = None;
                    active = Active::default();
                    Duration::from_secs(3)
                }
            };
        }
    }).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_follows_contract_changes_from_another_connection_and_fails_closed() {
        let first = "app: { name: demo }\nentities: { Item: { fields: { title: { type: text } } } }";
        let t = crate::documents_tests::workspace(first);
        let db = backends::open(t.dir.join("k.db").to_str().unwrap()).unwrap();
        let mut active = Active::default();
        assert_eq!(active.refresh(&db).unwrap().unwrap().1["app"]["name"], "demo");
        let writer = &t.s.app.db;
        let second =
            changes::record_version(writer, &first.replace("demo", "updated"), "test", None, "test").unwrap();
        for _ in 0..2 {
            let (v, c) = active.refresh(&db).unwrap().unwrap();
            assert_eq!(*v, second);
            assert_eq!(c["app"]["name"], "updated");
        }
        changes::record_version(writer, "bad: [", "test", None, "test").unwrap();
        assert_eq!(active.refresh(&db).unwrap_err(), "invalid_contract");
        let restored = changes::record_version(writer, first, "test", None, "test").unwrap();
        assert_eq!(active.refresh(&db).unwrap().unwrap().0, restored);
    }

    #[test]
    fn schedules_require_production_and_only_run_every_thirty_seconds() {
        let mut enabled = Schedule::new(true);
        let mut disabled = Schedule::new(false);
        let now = Instant::now();
        assert!(enabled.due(now));
        assert!(!enabled.due(now + Duration::from_secs(29)));
        assert!(enabled.due(now + Duration::from_secs(30)));
        assert!(!enabled.due(now + Duration::from_secs(31)));
        assert!(!disabled.due(now));
        assert!(!disabled.due(now + Duration::from_secs(60)));
    }

    #[test]
    fn private_sqlite_runs_inline() {
        assert!(private_db(":memory:"));
        assert!(private_db("file:scratch?mode=memory"));
        assert!(!private_db("app.db"));
        assert!(!private_db("postgresql://localhost/app"));
    }
}
