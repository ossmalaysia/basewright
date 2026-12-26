//! Account suspension is a privileged effect of an approved contract.
//! Bind the account separately from editable or imported record data.
//! All changes below participate in the enclosing record transaction.
use super::{actor_for, Actor, Connection, Scope};
use crate::{audit_checked, auth::Via, dberr, params, ApiErr};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS _suspended_users (name TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS _suspension_links (
    entity TEXT NOT NULL, record_id TEXT NOT NULL, field TEXT NOT NULL,
    account TEXT NOT NULL, PRIMARY KEY (entity, record_id, field)
);";

fn transitions(edef: &Value) -> impl Iterator<Item = &Value> {
    edef.pointer("/lifecycle/transitions").and_then(Value::as_array).into_iter().flatten()
}

pub(crate) fn enabled(edef: &Value) -> bool {
    transitions(edef).any(|t| t.get("suspend_user").is_some())
}

pub(crate) fn check(contract: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    for (ent, def) in contract["entities"].as_object().into_iter().flatten() {
        for t in transitions(def).filter(|t| t.get("suspend_user").is_some()) {
            let at = format!("{}.lifecycle.{}.suspend_user", ent, t["name"].as_str().unwrap_or("?"));
            let field = t["suspend_user"].as_str().unwrap_or("");
            let f = &def["fields"][field];
            if field.is_empty() || f["type"] != "user" || f["required"] != true || f["unique"] != true {
                errs.push(format!("{at} must name a required, unique user field"));
            }
            if !t["roles"].as_array().is_some_and(|roles| !roles.is_empty() && roles.iter().all(|r| {
                r.as_str().is_some_and(|key| key != "connector" && contract["roles"].get(key).is_some())
            })) {
                errs.push(format!("{at} needs explicit contract roles on the move"));
            }
            if transitions(def).any(|m| m["set"].get(field).is_some() || m["inputs"].as_array().is_some_and(|a| a.contains(&t["suspend_user"]))) {
                errs.push(format!("{at} must be immutable, remove it from move inputs and set"));
            }
            if t["to"] == def["lifecycle"]["initial"] || transitions(def).any(|m| m["to"] == t["to"] && m["suspend_user"] != t["suspend_user"]) {
                errs.push(format!("{at} needs a non-initial destination with the same suspension rule on all incoming moves"));
            }
        }
    }
    errs
}

fn forbidden(message: &str) -> ApiErr {
    (403, "suspension_forbidden", message.into(), None)
}

fn screen(db: &Connection, actor: &Actor) -> Result<Actor, ApiErr> {
    // Require a fresh account lookup as well as a browser session. Development
    // access, owner keys, automation and delegated OAuth tokens cannot do this.
    if actor.via == Via::Screen && !actor.key && actor.owner.as_deref() == Some(actor.name.as_str()) {
        if let Some(current) = actor_for(db, &actor.name) {
            if actor.scope == current.scope && actor.roles == current.roles && actor.all_data == current.all_data {
                return Ok(current);
            }
        }
    }
    Err(forbidden("Sign in directly with a current account to perform this action"))
}

fn transactional(db: &Connection) -> Result<(), ApiErr> {
    if db.transactional() { return Ok(()); }
    Err((409, "suspension_unavailable", "Account suspension needs a transactional database".into(), None))
}

// On PostgreSQL lock before checking the binding. A concurrent deletion,
// name reuse or role change cannot interleave with the check and effect.
fn account_role(db: &Connection, name: &str) -> Result<String, ApiErr> {
    let lock = if db.is_postgres() { " FOR UPDATE" } else { "" };
    db.query_row(&format!("SELECT role FROM _users WHERE name = ?1{lock}"),
        params![name], |r| r.get(0)).map_err(dberr)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn on_write(db: &Connection, ent: &str, id: &str, contract: &Value, actor: &Actor, old: Option<&Value>, data: &Map<String, Value>, mv: Option<&Value>) -> Result<(), ApiErr> {
    // Requests can wait behind another writer after authentication. Re-check
    // the approving person before accepting an in-flight decision.
    if mv.is_some_and(|t| t.get("approval").is_some()) && !actor.key
        && contract["entities"].as_object().is_some_and(|defs| defs.values().any(enabled)) {
        if let Some(owner) = actor.owner.as_deref() {
            if !super::active(db, owner) {
                return Err(forbidden("A current account is required to approve"));
            }
        }
    }
    let def = &contract["entities"][ent];
    if !enabled(def) { return Ok(()); }
    transactional(db)?;
    let fields = transitions(def).filter_map(|m| m["suspend_user"].as_str()).collect::<BTreeSet<_>>();
    for field in fields {
        let name = data.get(field).and_then(Value::as_str).filter(|s| !s.is_empty())
            .ok_or_else(|| forbidden("A suspension link requires an account"))?;
        if let Some(before) = old {
            if before[field] != name {
                return Err(forbidden("The account linked for suspension cannot be changed"));
            }
        } else {
            let signer = screen(db, actor)?;
            if signer.scope != Scope::Owner && signer.name != name {
                return Err(forbidden("Only a signed-in admin can link another person's account for suspension"));
            }
            if db.is_postgres() { account_role(db, name)?; }
            db.execute("INSERT INTO _suspension_links (entity, record_id, field, account) VALUES (?1, ?2, ?3, ?4)",
                params![ent, id, field, name]).map_err(dberr)?;
        }
    }
    let Some(field) = mv.and_then(|t| t["suspend_user"].as_str()) else { return Ok(()) };
    let signer = screen(db, actor)?;
    let name = data[field].as_str().ok_or_else(|| forbidden("Missing account link"))?;
    if signer.name == name {
        return Err(forbidden("Another person must suspend this account"));
    }
    let role = account_role(db, name)?;
    // Imports and records made before this feature have no authority to
    // suspend accounts. An owner may review and make the move personally.
    if signer.scope != Scope::Owner && db.query_row(
        "SELECT COUNT(*) FROM _suspension_links WHERE entity = ?1 AND record_id = ?2 AND field = ?3 AND account = ?4",
        params![ent, id, field, name], |r| r.get::<_, i64>(0)).map_err(dberr)? != 1 {
        return Err(forbidden("An admin must review and suspend an unverified account link"));
    }
    if role != "use" {
        return Err(forbidden("A lifecycle move cannot suspend an admin or builder"));
    }
    db.execute("INSERT INTO _suspended_users (name) VALUES (?1) ON CONFLICT (name) DO NOTHING", params![name]).map_err(dberr)?;
    revoke(db, name)?;
    audit_checked(db, "_user", name, &format!("suspend via {ent}/{id}"))?;
    Ok(())
}

// An error revoking credentials must roll back the move as well. Revoke
// again before reactivation to discard any in-flight grant or session.
pub(super) fn revoke(db: &Connection, name: &str) -> Result<(), ApiErr> {
    super::forget_downloads(db, name).map_err(|e| (500, "download_cleanup_failed", e, None))?;
    if super::account_tables(db).map_err(|e| (500, "upload_cleanup_failed", e, None))?.contains("_upload_links") {
        db.execute("DELETE FROM _upload_links WHERE account=?1 AND used_at IS NULL",
            params![name]).map_err(dberr)?;
    }
    for sql in [
        "DELETE FROM _sessions WHERE \"user\" = ?1",
        "DELETE FROM _oauth_tokens WHERE actor = ?1",
        "DELETE FROM _oauth_codes WHERE actor = ?1",
        "DELETE FROM _push_outbox WHERE subscription_id IN (SELECT id FROM _push_subscriptions WHERE \"user\"=?1)",
        "DELETE FROM _push_subscriptions WHERE \"user\" = ?1",
    ] {
        db.execute(sql, params![name]).map_err(dberr)?;
    }
    Ok(())
}

pub(crate) fn reactivate(db: &Connection, actor: &Actor, name: &str) -> Result<(), ApiErr> {
    transactional(db)?;
    db.transaction(|| {
        if screen(db, actor)?.scope != Scope::Owner {
            return Err(forbidden("Only a signed-in admin can reactivate an account"));
        }
        if db.execute("DELETE FROM _suspended_users WHERE name = ?1", params![name]).map_err(dberr)? != 1 {
            return Err((409, "not_suspended", "This account is not suspended".into(), None));
        }
        revoke(db, name)?;
        audit_checked(db, "_user", name, "reactivate")?;
        Ok(())
    }).map_err(dberr)?
}

pub(crate) fn names(db: &Connection) -> Result<BTreeSet<String>, ApiErr> {
    db.prepare("SELECT name FROM _suspended_users").map_err(dberr)?
        .query_map([], |r| r.get(0)).map_err(dberr)?.collect::<Result<_, _>>().map_err(dberr)
}

#[cfg(test)]
mod tests;
