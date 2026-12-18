use super::*;
use crate::db::test_sqlite::Sqlite;

const APP: &str = r#"
app: {name: downloads}
roles:
  reader: {title: Reader}
entities:
  Item:
    fields:
      title: {type: text}
      account: {type: user}
    access:
      - {roles: [reader], allow: [read], where: "account == user.name"}
exports:
  catalog:
    entity: Item
    format: csv
    roles: [reader]
    execution: background
    retention: 1h
    notify: true
    columns: [{field: title, label: Title}]
"#;

struct Fixture {
    db: Db,
    c: Value,
    a: Actor,
    b: Actor,
    version: i64,
}

impl Fixture {
    fn new() -> Self {
        let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
        let c = changes::parse_and_check(APP).unwrap();
        users::ensure(&db).unwrap();
        changes::ensure(&db).unwrap();
        crate::ensure_tables(&db, &c).unwrap();
        let version = changes::record_version(&db, APP, "test", None, "initial").unwrap();
        for (user, title) in [("a", "Amber"), ("b", "Blue")] {
            db.execute(
                "INSERT INTO _users (name, role, salt, hash, rounds, created_at, roles)
                        VALUES (?1, 'use', '', '', 1, ?2, ?3)",
                params![user, crate::now(), r#"["reader"]"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO \"Item\" (id, data, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                params![
                    user,
                    json!({"title":title,"account":user}).to_string(),
                    crate::now()
                ],
            )
            .unwrap();
        }
        let a = users::actor_for(&db, "a").unwrap();
        let b = users::actor_for(&db, "b").unwrap();
        Self { db, c, a, b, version }
    }

    fn queue(&self) -> String {
        let (code, queued) = request(&self.db, &self.c, &self.a, "catalog", &Map::new()).unwrap();
        assert_eq!(code, 202);
        assert_eq!(queued["status"], "queued");
        assert!(queued.get("content").is_none());
        queued["id"].as_str().unwrap().into()
    }

    fn history(&self, actor: &Actor) -> Vec<Value> {
        let (code, page) = route(&self.db, &self.c, actor, "GET", &[], "").unwrap();
        assert_eq!(code, 200);
        page["items"].as_array().unwrap().clone()
    }

    fn fetch(&self, id: &str) -> Result<(u16, Value), ApiErr> {
        route(&self.db, &self.c, &self.a, "GET", &[id], "")
    }

    fn tick(&self) -> bool {
        tick(&self.db, &self.c, self.version).unwrap()
    }

    fn notices(&self) -> i64 {
        push::unread_count(&self.db, &self.a).unwrap()
    }
}

#[test]
fn one_tick_renders_only_visible_rows_and_history_omits_file_bytes() {
    let f = Fixture::new();
    let id = f.queue();
    assert_eq!(f.history(&f.a)[0]["status"], "queued");
    assert!(f.fetch(&id).is_err());
    assert!(f.tick());
    assert!(!f.tick());
    let h = f.history(&f.a);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["id"], id);
    assert_eq!(h[0]["status"], "ready");
    assert_eq!(h[0]["rows"], 1);
    assert!(h[0].get("result").is_none() && h[0].get("content").is_none());
    let (code, file) = f.fetch(&id).unwrap();
    assert_eq!(code, 200);
    assert_eq!(file["content"], "\"Title\"\r\n\"Amber\"\r\n");
    assert_eq!(h[0]["bytes"], file["content"].as_str().unwrap().len());
    assert_eq!(f.notices(), 1);
    assert_eq!(push::unread_count(&f.db, &f.b).unwrap(), 0);
}

#[test]
fn same_role_does_not_share_downloads_or_controls() {
    let f = Fixture::new();
    let id = f.queue();
    assert!(f.history(&f.b).is_empty());
    for action in ["cancel", "retry"] {
        let error = route(&f.db, &f.c, &f.b, "POST", &[&id, action], "{}").unwrap_err();
        assert_eq!(error.0, 404);
    }
    assert!(f.tick());
    assert_eq!(route(&f.db, &f.c, &f.b, "GET", &[&id], "").unwrap_err().0, 404);
    assert!(f.history(&f.b).is_empty());
    assert!(f.fetch(&id).is_ok());
    let key = Actor {
        key: true,
        via: Via::Api,
        ..f.a.clone()
    };
    assert!(route(&f.db, &f.c, &key, "GET", &[&id], "").is_err());
    assert_eq!(
        request(&f.db, &f.c, &key, "catalog", &Map::new()).unwrap_err().1,
        "background_unavailable"
    );
}

#[test]
fn cancellation_fences_a_running_worker_and_retry_is_a_new_job() {
    let f = Fixture::new();
    let id = f.queue();
    let job = claim(&f.db, &id, "a", "old", now()).unwrap().unwrap();
    let bytes = job.generate(&f.db, &f.c, &f.a).unwrap();
    route(&f.db, &f.c, &f.a, "POST", &[&id, "cancel"], "{}").unwrap();
    finish(&f.db, &f.c, &job, "old", Ok(bytes)).unwrap();
    assert_eq!(f.history(&f.a)[0]["status"], "cancelled");
    assert!(f.fetch(&id).is_err());
    assert_eq!(f.notices(), 0);
    let (code, retry) = route(&f.db, &f.c, &f.a, "POST", &[&id, "retry"], "{}").unwrap();
    assert_eq!(code, 202);
    let next = retry["id"].as_str().unwrap();
    assert_ne!(next, id);
    assert!(f.tick());
    assert!(f.fetch(next).is_ok());
    assert!(f.fetch(&id).is_err());
    assert_eq!(f.history(&f.a).len(), 2);
}

#[test]
fn only_the_reclaimed_lease_can_publish_or_notify() {
    let f = Fixture::new();
    let id = f.queue();
    let start = now();
    let old = claim(&f.db, &id, "a", "old", start).unwrap().unwrap();
    assert!(claim(&f.db, &id, "a", "early", start + LEASE - 1)
        .unwrap()
        .is_none());
    let new = claim(&f.db, &id, "a", "new", start + LEASE).unwrap().unwrap();
    assert_eq!(new.attempts, 2);
    finish(&f.db, &f.c, &old, "old", Err(unavailable())).unwrap();
    assert_eq!(lookup(&f.db, "a", &id).unwrap().status, "running");
    assert_eq!(f.notices(), 0);
    finish(&f.db, &f.c, &new, "new", new.generate(&f.db, &f.c, &f.a)).unwrap();
    assert_eq!(f.notices(), 1);
    assert!(f.fetch(&id).is_ok());
}

#[test]
fn expiry_wipes_the_file_and_archives_its_notice_before_purging_history() {
    let f = Fixture::new();
    let id = f.queue();
    assert!(f.tick());
    let job = lookup(&f.db, "a", &id).unwrap();
    assert_eq!(job.retention, 3_600_000);
    assert_eq!(f.notices(), 1);
    cleanup(&f.db, job.expires, f.version).unwrap();
    assert!(f.fetch(&id).is_err());
    assert_eq!(f.notices(), 0);
    assert_eq!(
        f.db.query_row(
            "SELECT COUNT(*) FROM _jobs WHERE id=?1 AND status='expired'
        AND args='{}' AND result IS NULL AND filename IS NULL AND size_bytes IS NULL",
            params![id],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    cleanup(&f.db, job.expires + 7 * DAY, f.version).unwrap();
    assert!(f.history(&f.a).is_empty());
}

#[test]
fn admission_counts_running_jobs_and_releases_a_slot_after_cancel() {
    let f = Fixture::new();
    let id = f.queue();
    claim(&f.db, &id, "a", "worker", now()).unwrap().unwrap();
    for _ in 1..USER_LIMIT {
        f.queue();
    }
    let e = request(&f.db, &f.c, &f.a, "catalog", &Map::new()).unwrap_err();
    assert_eq!((e.0, e.1), (429, "job_limit"));
    assert_eq!(request(&f.db, &f.c, &f.b, "catalog", &Map::new()).unwrap().0, 202);
    route(&f.db, &f.c, &f.a, "POST", &[&id, "cancel"], "{}").unwrap();
    f.queue();
}

#[test]
fn row_reassignment_and_contract_revision_revoke_previous_results() {
    let f = Fixture::new();
    let id = f.queue();
    assert!(f.tick());
    f.db.execute(
        "UPDATE \"Item\" SET data=?1, version=version+1 WHERE id='a'",
        params![json!({"account":"b","title":"Amber"}).to_string()],
    )
    .unwrap();
    assert!(f.fetch(&id).is_err());
    let next = f.queue();
    let revision = changes::record_version(&f.db, APP, "test", None, "new revision").unwrap();
    assert_ne!(revision, f.version);
    assert!(!tick(&f.db, &f.c, revision).unwrap());
    assert_eq!(lookup(&f.db, "a", &next).unwrap().status, "revoked");
    assert!(f.fetch(&next).is_err());
}

#[test]
fn revoked_access_discards_ready_files_and_in_flight_results() {
    let f = Fixture::new();
    let ready = f.queue();
    assert!(f.tick());
    let running = f.queue();
    let job = claim(&f.db, &running, "a", "worker", now()).unwrap().unwrap();
    let bytes = job.generate(&f.db, &f.c, &f.a).unwrap();
    users::set_roles(&f.db, "a", &[]).unwrap();
    finish(&f.db, &f.c, &job, "worker", Ok(bytes)).unwrap();
    assert_eq!(f.notices(), 0);
    assert!(f.fetch(&ready).is_err());
    assert!(f.fetch(&running).is_err());
    users::set_roles(&f.db, "a", &["reader".into()]).unwrap();
    assert!(f.history(&f.a).is_empty());
    let fresh = f.queue();
    assert!(f.tick());
    users::remove(&f.db, "a").unwrap();
    f.db.execute(
        "INSERT INTO _users (name,role,salt,hash,rounds,roles) VALUES ('a','use','','',1,?1)",
        params![r#"["reader"]"#],
    )
    .unwrap();
    assert!(f.history(&f.a).is_empty());
    assert_eq!(f.notices(), 0);
    assert!(f.fetch(&fresh).is_err());
}

#[test]
fn failed_attempt_redacts_internal_errors_and_can_be_retried() {
    let f = Fixture::new();
    let id = f.queue();
    let job = claim(&f.db, &id, "a", "worker", now()).unwrap().unwrap();
    finish(
        &f.db,
        &f.c,
        &job,
        "worker",
        Err(err(500, "db_error", "private database detail")),
    )
    .unwrap();
    let history = f.history(&f.a);
    assert_eq!(history[0]["status"], "failed");
    assert!(history[0]["error"].is_string());
    assert!(!history[0].to_string().contains("private database detail"));
    assert!(f.fetch(&id).is_err());
    assert_eq!(f.notices(), 1);
    let (code, next) = route(&f.db, &f.c, &f.a, "POST", &[&id, "retry"], "{}").unwrap();
    assert_eq!(code, 202);
    assert!(f.tick());
    let next = next["id"].as_str().unwrap();
    assert!(f.fetch(next).is_ok());
    assert_eq!(f.notices(), 2);
    for op in ["cancel", "retry"] {
        assert_eq!(
            route(&f.db, &f.c, &f.a, "POST", &[next, op], "{}").unwrap_err().0,
            409
        );
    }
}
