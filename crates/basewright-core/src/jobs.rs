//! Native, per-account download queue. Claims are short transactions.
//! Rendering happens in a separate read snapshot, never under the queue lock.
//! The claim token is a fence against cancellation, expiration and old workers.
use crate::{
    audit_checked,
    auth::{Actor, Via},
    changes,
    db::{Db, OptionalExtension},
    dberr, exports, iso, new_id, params, push, unix_millis, users, ApiErr,
};
use serde_json::{json, Map, Value};

pub(crate) const DDL: &str = "
CREATE TABLE IF NOT EXISTS _jobs (
    id TEXT PRIMARY KEY, owner TEXT NOT NULL, kind TEXT NOT NULL,
    name TEXT NOT NULL, title TEXT NOT NULL, args TEXT NOT NULL,
    revision BIGINT NOT NULL, fingerprint TEXT NOT NULL,
    created BIGINT NOT NULL, expires BIGINT NOT NULL, retention BIGINT NOT NULL,
    notify BIGINT NOT NULL, status TEXT NOT NULL,
    lease BIGINT NOT NULL DEFAULT 0, token TEXT, attempts BIGINT NOT NULL DEFAULT 0,
    result TEXT, size_bytes BIGINT, row_count BIGINT, filename TEXT, problem TEXT
);
CREATE INDEX IF NOT EXISTS _jobs_queue ON _jobs(status,created,id);
CREATE INDEX IF NOT EXISTS _jobs_history ON _jobs(owner,created,id);
CREATE INDEX IF NOT EXISTS _jobs_expiry ON _jobs(expires);
";

const DAY: i64 = 86_400_000;
const LEASE: i64 = 300_000;
const USER_LIMIT: i64 = 5;
const GLOBAL_LIMIT: i64 = 64;

fn now() -> i64 {
    unix_millis() as i64
}
fn err(code: u16, kind: &'static str, text: &str) -> ApiErr {
    (code, kind, text.into(), None)
}
fn missing() -> ApiErr {
    err(404, "not_found", "No such download")
}
fn unavailable() -> ApiErr {
    err(
        409,
        "not_available",
        "This file is no longer available. Request a new export.",
    )
}
fn quota() -> ApiErr {
    err(429, "job_limit", "The download queue is full. Try again later.")
}

pub(crate) fn forget_user(db: &Db, name: &str) -> Result<(), String> {
    if !db.background() {
        return Ok(());
    }
    let sql = if db.is_postgres() {
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = '_jobs'"
    } else {
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_jobs'"
    };
    let tables: i64 = db.query_row(sql, [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if tables != 0 {
        db.execute("DELETE FROM _jobs WHERE owner = ?1", params![name])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn supported(db: &Db, actor: &Actor) -> bool {
    db.background()
        && !actor.key
        && actor.owner.as_deref() == Some(&actor.name)
        && users::active(db, &actor.name)
        // A queued job runs later as its account. Never widen a restricted
        // connector session to the full account's permissions.
        && (actor.via == Via::Screen
            || (actor.via == Via::Mcp && users::actor_for(db, &actor.name).is_some_and(|user|
                user.scope == actor.scope && user.roles == actor.roles && user.all_data == actor.all_data)))
}

fn person(db: &Db, user: &str, lock: bool) -> Result<Actor, ApiErr> {
    if lock && db.is_postgres() {
        db.query_row(
            "SELECT name FROM _users WHERE name = ?1 FOR UPDATE",
            params![user],
            |_| Ok(()),
        )
        .optional()
        .map_err(dberr)?
        .ok_or_else(missing)?;
    }
    users::actor_for(db, user).ok_or_else(missing)
}

// First serialize the account, then global admission. A database-wide quota
// must stay true even when several native instances share a workspace.
fn admission(db: &Db) -> Result<(), ApiErr> {
    if db.is_postgres() {
        db.query_row("SELECT pg_advisory_xact_lock(1262830926, 1)", [], |_| Ok(()))
            .map_err(dberr)?;
    }
    Ok(())
}

fn fingerprint(c: &Value, actor: &Actor, name: &str) -> String {
    use sha2::{Digest, Sha256};
    let material = json!([actor.name, actor.scope.as_str(), actor.roles, c["exports"][name]]);
    crate::auth::hex(&Sha256::digest(material.to_string().as_bytes()))
}

fn enqueue(
    db: &Db,
    c: &Value,
    actor: &Actor,
    name: &str,
    args: &Map<String, Value>,
    version: i64,
    plan: exports::Plan,
) -> Result<Value, ApiErr> {
    let owner = &actor.name;
    let current = person(db, owner, true)?;
    let signature = fingerprint(c, actor, name);
    if signature != fingerprint(c, &current, name)
        || !exports::allowed(c, &current, name)
        || version < 1
        || version != changes::current_version(db)
    {
        return Err(unavailable());
    }
    let args = Value::Object(args.clone()).to_string();
    if args.len() > 16384 {
        return Err(err(413, "filters_too_large", "Export filters exceed 16 KiB"));
    }
    admission(db)?;
    let (all, own): (i64, i64) = db.query_row(
        "SELECT COUNT(*),COUNT(CASE WHEN owner=?1 THEN 1 END) FROM _jobs WHERE status IN ('queued','running')",
        params![owner], |r| Ok((r.get(0)?, r.get(1)?))).map_err(dberr)?;
    if all >= GLOBAL_LIMIT || own >= USER_LIMIT {
        return Err(quota());
    }
    let id = new_id();
    let start = now();
    db.execute("INSERT INTO _jobs (id,owner,kind,name,title,args,revision,fingerprint,created,expires,retention,notify,status)
        VALUES (?1,?2,'export',?3,?4,?5,?6,?7,?8,?9,?10,?11,'queued')",
        params![id,owner,name,plan.title,args,version,signature,start,start+DAY,plan.retention_ms,plan.notify as i64]).map_err(dberr)?;
    audit_checked(db, "_download", &id, &format!("queue export {name}"))?;
    Ok(
        json!({"id":id,"title":plan.title,"name":name,"status":"queued","progress":0,"created_at":iso(start as u64)}),
    )
}

pub fn schedule(
    db: &Db,
    c: &Value,
    actor: &Actor,
    name: &str,
    args: &Map<String, Value>,
    version: i64,
) -> Result<Value, ApiErr> {
    if !db.background() || !db.in_transaction() {
        return Err(unavailable());
    }
    let plan = exports::plan(db, c, actor, name, args)?;
    enqueue(db, c, actor, name, args, version, plan)
}

pub(crate) fn request(
    db: &Db,
    c: &Value,
    actor: &Actor,
    name: &str,
    args: &Map<String, Value>,
) -> Result<(u16, Value), ApiErr> {
    let plan = exports::plan(db, c, actor, name, args)?;
    if plan.background {
        if supported(db, actor) {
            let version = changes::current_version(db);
            let job = db
                .transaction(|| enqueue(db, c, actor, name, args, version, plan))
                .map_err(dberr)??;
            return Ok((202, job));
        }
        // A host with no queue at all has only the request to make it in.
        if plan.execution == "background" && db.background() {
            return Err(err(
                409,
                "background_unavailable",
                "Sign in directly on a native server to run a background export",
            ));
        }
    }
    Ok((200, exports::run(db, c, actor, name, args)?))
}

struct Job {
    id: String,
    owner: String,
    name: String,
    args: String,
    revision: i64,
    signature: String,
    status: String,
    expires: i64,
    retention: i64,
    notify: bool,
    attempts: i64,
}

fn lookup(db: &Db, owner: &str, id: &str) -> Result<Job, ApiErr> {
    db.query_row(
        "SELECT name,args,revision,fingerprint,status,expires,retention,notify,attempts FROM _jobs
        WHERE id=?1 AND owner=?2 AND kind='export'",
        params![id, owner],
        |r| {
            Ok(Job {
                id: id.into(),
                owner: owner.into(),
                name: r.get(0)?,
                args: r.get(1)?,
                revision: r.get(2)?,
                signature: r.get(3)?,
                status: r.get(4)?,
                expires: r.get(5)?,
                retention: r.get(6)?,
                notify: r.get::<_, i64>(7)? != 0,
                attempts: r.get(8)?,
            })
        },
    )
    .optional()
    .map_err(dberr)?
    .ok_or_else(missing)
}

impl Job {
    fn check(&self, db: &Db, c: &Value, actor: &Actor) -> bool {
        self.owner == actor.name
            && self.expires > now()
            && self.revision == changes::current_version(db)
            && self.signature == fingerprint(c, actor, &self.name)
            && exports::allowed(c, actor, &self.name)
    }
    fn generate(&self, db: &Db, c: &Value, actor: &Actor) -> Result<Value, ApiErr> {
        exports::generate(db, c, actor, &self.name, &crate::parse_body(&self.args)?)
    }
}

fn claim(db: &Db, id: &str, owner: &str, token: &str, at: i64) -> Result<Option<Job>, ApiErr> {
    db.transaction(|| {
        let n=db.execute("UPDATE _jobs SET status='running',lease=?1,token=?2,attempts=attempts+1
            WHERE id=?3 AND owner=?4 AND expires>?5 AND (status='queued' OR (status='running' AND lease<=?5))",
            params![at+LEASE,token,id,owner,at]).map_err(dberr)?;
        if n==1 { lookup(db,owner,id).map(Some) } else { Ok(None) }
    }).map_err(dberr)?
}

fn stored_bytes(file: &Value) -> i64 {
    let s = file["content"].as_str().unwrap_or("");
    if file["encoding"] == "base64" {
        (s.len() / 4 * 3 - (s.len() - s.trim_end_matches('=').len())) as i64
    } else {
        s.len() as i64
    }
}

// The worker must still own this exact claim before publishing or notifying.
// A concurrent cancellation or change of identity discards the rendered bytes.
fn finish(db: &Db, c: &Value, job: &Job, token: &str, result: Result<Value, ApiErr>) -> Result<(), ApiErr> {
    db.transaction(|| {
        let actor = match person(db, &job.owner, true) {
            Ok(a) => a,
            Err(e) if e.0 == 404 => return Ok(()),
            Err(e) => return Err(e),
        };
        let valid = job.check(db, c, &actor);
        let mut file = result.as_ref().ok().filter(|_| valid);
        let mut problem = match result.as_ref().err().map(|e| e.1) {
            Some("too_many_records") => "Too many rows. Narrow the export filters.",
            Some("invalid_export") => "Check the required fields, values and file size.",
            Some("lease_limit") => "The worker could not finish after multiple attempts.",
            _ => "The file could not be generated. Retry or contact an administrator.",
        };
        if let Some(output) = file {
            admission(db)?;
            // PostgreSQL returns NUMERIC for SUM(bigint). Cast to a portable signed count.
            let (all, own): (i64, i64) = db
                .query_row(
                    "SELECT CAST(COALESCE(SUM(size_bytes),0) AS BIGINT),
                CAST(COALESCE(SUM(CASE WHEN owner=?1 THEN size_bytes ELSE 0 END),0) AS BIGINT)
                FROM _jobs WHERE status='ready'",
                    params![job.owner],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(dberr)?;
            let size = stored_bytes(output);
            if all + size > 512 * 1024 * 1024 || own + size > 64 * 1024 * 1024 {
                file = None;
                problem = "Temporary file storage is full. Retry after older files expire.";
            }
        }
        let status = if !valid {
            "revoked"
        } else if file.is_some() {
            "ready"
        } else {
            "failed"
        };
        let n = db
            .execute(
                "UPDATE _jobs SET status=?1, expires=?2, result=?3,size_bytes=?4,row_count=?5,
            filename=?6,problem=?7,token=NULL,lease=0,args=CASE WHEN ?1='revoked' THEN '{}' ELSE args END
            WHERE id=?8 AND owner=?9 AND status='running' AND token=?10",
                params![
                    status,
                    now() + job.retention,
                    file.map(Value::to_string),
                    file.map(stored_bytes),
                    file.and_then(|v| v["rows"].as_i64()),
                    file.and_then(|v| v["filename"].as_str()),
                    (status == "failed").then_some(problem),
                    job.id,
                    job.owner,
                    token
                ],
            )
            .map_err(dberr)?;
        if n == 1 {
            let digest = file.and_then(|f| f["sha256"].as_str()).unwrap_or("");
            audit_checked(
                db,
                "_download",
                &job.id,
                &format!("{status} export {} {digest}", job.name),
            )?;
            if job.notify && valid {
                push::download_notice(db, &job.owner, &job.id, file.is_some())?;
            }
        }
        Ok(())
    })
    .map_err(dberr)?
}

fn cleanup(db: &Db, at: i64, version: i64) -> Result<(), ApiErr> {
    let due=db.prepare("SELECT id FROM _jobs WHERE ((expires<=?1 OR revision<>?2)
        AND status NOT IN ('expired','revoked')) OR (status IN ('expired','revoked') AND expires<=?3) LIMIT 64")
        .map_err(dberr)?.query_map(params![at,version,at-7*DAY],|r|r.get::<_,String>(0)).map_err(dberr)?
        .collect::<Result<Vec<_>,_>>().map_err(dberr)?;
    if due.is_empty() {
        return Ok(());
    }
    db.transaction(||{
        if changes::current_version(db)!=version { return Ok(()) }
        for id in due {
            let n=db.execute("UPDATE _jobs SET status=CASE WHEN revision<>?1 THEN 'revoked' ELSE 'expired' END,
                result=NULL,args='{}',token=NULL,problem=NULL,size_bytes=NULL,filename=NULL,row_count=NULL,expires=?2
                WHERE id=?3 AND status NOT IN ('expired','revoked') AND (expires<=?2 OR revision<>?1)",
                params![version,at,id]).map_err(dberr)?;
            if n==1 { push::on_delete(db,"_download",&id)?; }
            db.execute("DELETE FROM _jobs WHERE id=?1 AND status IN ('expired','revoked') AND expires<=?2",
                params![id,at-7*DAY]).map_err(dberr)?;
        }
        Ok(())
    }).map_err(dberr)?
}

pub fn tick(db: &Db, c: &Value, version: i64) -> Result<bool, ApiErr> {
    let at = now();
    if !db.background() || version <= 0 || changes::current_version(db) != version {
        return Ok(false);
    }
    cleanup(db, at, version)?;
    let next: Option<(String, String)> = db
        .query_row(
            "SELECT id,owner FROM _jobs WHERE kind='export' AND expires>?1 AND revision=?2
         AND (status='queued' OR (status='running' AND lease<=?1)) ORDER BY created,id LIMIT 1",
            params![at, version],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(dberr)?;
    let Some((id, owner)) = next else { return Ok(false) };
    let token = new_id();
    let Some(job) = claim(db, &id, &owner, &token, at)? else {
        return Ok(false);
    };
    let result = match person(db, &owner, false) {
        Ok(actor) if job.check(db, c, &actor) && job.attempts <= 3 => job.generate(db, c, &actor),
        _ => Err(err(409, "lease_limit", "Job not available")),
    };
    let old = crate::ctx();
    crate::set_ctx(&owner, "worker");
    let saved = finish(db, c, &job, &token, result);
    crate::set_ctx(&old.0, &old.1);
    saved.map(|_| true)
}

fn history(db: &Db, c: &Value, actor: &Actor) -> Result<Value, ApiErr> {
    let version = changes::current_version(db);
    let at = now();
    let jobs=db.prepare("SELECT id,name,title,status,created,expires,revision,row_count,size_bytes,filename,problem
        FROM _jobs WHERE owner=?1 ORDER BY created DESC,id DESC LIMIT 100").map_err(dberr)?
        .query_map(params![actor.name],|r|{
            let expires=r.get::<_,i64>(5)?;
            let status=r.get::<_,String>(3)?;
            let state=if r.get::<_,i64>(6)?!=version || status=="revoked" {"revoked"}
                else if expires<=at {"expired"} else {&status};
            let mut item=json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"title":r.get::<_,String>(2)?,
                "status":state,"created_at":iso(r.get::<_,i64>(4)? as u64),"expires_at":iso(expires as u64)});
            if state=="ready" {
                item["rows"]=json!(r.get::<_,Option<i64>>(7)?);
                item["bytes"]=json!(r.get::<_,Option<i64>>(8)?);
                item["filename"]=json!(r.get::<_,Option<String>>(9)?);
                item["progress"]=json!(100);
            } else if state=="failed" {item["error"]=json!(r.get::<_,Option<String>>(10)?);}
            Ok(item)
        }).map_err(dberr)?.collect::<Result<Vec<_>,_>>().map_err(dberr)?;
    let available: Vec<_> = exports::list(c, actor)
        .into_iter()
        .filter(|e| {
            e["placement"]
                .as_array()
                .is_some_and(|a| a.iter().any(|p| p == "downloads"))
        })
        .collect();
    Ok(json!({"items":jobs,"available":available}))
}

fn download(db: &Db, c: &Value, actor: &Actor, id: &str) -> Result<(u16, Value), ApiErr> {
    let job = lookup(db, &actor.name, id)?;
    if job.status != "ready" || !job.check(db, c, actor) {
        return Err(unavailable());
    }
    let file: String = db
        .query_row(
            "SELECT result FROM _jobs WHERE owner=?1 AND id=?2 AND status='ready'",
            params![actor.name, id],
            |r| r.get(0),
        )
        .optional()
        .map_err(dberr)?
        .ok_or_else(unavailable)?;
    let file: Value = serde_json::from_str(&file).map_err(|_| unavailable())?;
    if exports::scoped(c, actor, &job.name)
        && job.generate(db, c, actor).map_err(|_| unavailable())?["sha256"] != file["sha256"]
    {
        return Err(unavailable());
    }
    db.transaction(|| {
        let current = person(db, &actor.name, true)?;
        let live = lookup(db, &actor.name, id)?;
        if live.status != "ready" || !live.check(db, c, &current) {
            return Err(unavailable());
        }
        audit_checked(
            db,
            "_download",
            id,
            &format!("download {} {}", live.name, file["sha256"].as_str().unwrap_or("")),
        )?;
        Ok((200, file))
    })
    .map_err(dberr)?
}

pub(crate) fn route(
    db: &Db,
    c: &Value,
    actor: &Actor,
    method: &str,
    path: &[&str],
    body: &str,
) -> Result<(u16, Value), ApiErr> {
    if !supported(db, actor) {
        return Err(missing());
    }
    if !body.trim().is_empty() && !crate::parse_body(body)?.is_empty() {
        return Err(err(400, "bad_request", "Download actions take no parameters"));
    }
    let current = person(db, &actor.name, false)?;
    match (method,path) {
        ("GET",[])=>Ok((200,history(db,c,&current)?)),
        ("GET",[id])=>download(db,c,&current,id),
        ("POST",[id,action @ ("cancel"|"retry")])=>db.transaction(||{
            let current=person(db,&actor.name,true)?;
            let job=lookup(db,&actor.name,id)?;
            if !job.check(db,c,&current){return Err(unavailable())}
            if *action=="cancel"{
                let n=db.execute("UPDATE _jobs SET status='cancelled',token=NULL,lease=0,expires=?3+retention WHERE owner=?1 AND id=?2 AND status IN ('queued','running')",
                    params![actor.name,id,now()]).map_err(dberr)?;
                if n!=1{return Err(unavailable())}
                audit_checked(db,"_download",id,"cancel export")?;
                Ok((200,json!({"id":id,"status":"cancelled"})))
            }else{
                if !matches!(job.status.as_str(),"failed"|"cancelled"){return Err(unavailable())}
                let args=crate::parse_body(&job.args)?;
                let plan=exports::plan(db,c,&current,&job.name,&args)?;
                Ok((202,enqueue(db,c,&current,&job.name,&args,job.revision,plan)?))
            }
        }).map_err(dberr)?,
        _=>Err(missing()),
    }
}

#[cfg(test)]
mod tests;
