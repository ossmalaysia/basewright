//! User accounts and browser sessions. The first account created on a server
//! is its admin (owner role). Passwords are stored as salted
//! PBKDF2-HMAC-SHA256 hashes; sessions as SHA-256 hashes of random tokens.
pub(crate) mod suspension;
pub mod links;

use crate::auth::{Actor, Scope};
use crate::db::Db as Connection;
use crate::params;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const ROUNDS: u32 = 600_000;
const SESSION_TTL: i64 = 14 * 24 * 3600;
const MAX_FAILS: u32 = 5;
const LOCK_SECS: i64 = 60;

pub fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS _users (name TEXT PRIMARY KEY, role TEXT NOT NULL, salt TEXT NOT NULL, hash TEXT NOT NULL, rounds INTEGER NOT NULL, created_at TEXT);
         CREATE TABLE IF NOT EXISTS _sessions (hash TEXT PRIMARY KEY, \"user\" TEXT NOT NULL, expires INTEGER NOT NULL);",
    )
    .map_err(|e| e.to_string())?;
    links::ensure(db)?;
    crate::db::add_text_column(db, "_upload_links", "account")?;
    db.execute_batch(suspension::DDL).map_err(|e| e.to_string())?;
    let _ = db.execute("ALTER TABLE _users ADD COLUMN roles TEXT", params![]); // databases from before roles
    // The preference belongs to this account and disappears with it. Existing
    // accounts and accounts without a choice follow the chat host.
    let sql = if db.is_postgres() {
        "ALTER TABLE _users ADD COLUMN IF NOT EXISTS mcp_theme TEXT"
    } else {
        "ALTER TABLE _users ADD COLUMN mcp_theme TEXT"
    };
    let _ = db.execute(sql, params![]);
    Ok(())
}

fn epoch() -> i64 {
    (crate::unix_millis() / 1000) as i64
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

fn random_hex(n: usize) -> Result<String, String> {
    let mut buf = vec![0u8; n];
    getrandom::getrandom(&mut buf).map_err(|e| format!("no secure random source: {}", e))?;
    Ok(hex(&buf))
}

fn derive(password: &str, salt: &str, rounds: u32) -> String {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt.as_bytes(), rounds, &mut out);
    hex(&out)
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Whether anyone has an account. An error is not "nobody": the caller must not
/// offer the first admin's form because the database could not be read.
pub fn claimed(db: &Connection) -> Result<bool, crate::db::DbErr> {
    db.query_row("SELECT COUNT(*) FROM _users", params![], |r| r.get::<_, i64>(0)).map(|n| n > 0)
}

pub fn created_at(db: &Connection, name: &str) -> Result<Option<String>, crate::db::DbErr> {
    use crate::db::OptionalExtension;
    db.query_row("SELECT created_at FROM _users WHERE name = ?1", params![name], |r| r.get::<_, Option<String>>(0))
        .optional().map(Option::flatten)
}

pub fn exists(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT 1 FROM _users WHERE name = ?1", params![name], |_| Ok(())).is_ok()
}

pub(crate) fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@+".contains(c)) {
        return Err("user name must be 1-64 letters, digits, '-', '_', '.', '+' or '@'".into());
    }
    Ok(())
}

fn check_password(pw: &str) -> Result<(), String> {
    if pw.chars().count() < 10 {
        return Err("password must be at least 10 characters".into());
    }
    if pw.len() > 256 {
        return Err("password is too long".into());
    }
    Ok(())
}

pub fn create(db: &Connection, name: &str, password: &str, role: Scope) -> Result<(), String> {
    check_name(name)?;
    check_password(password)?;
    let salt = random_hex(16)?;
    let hash = derive(password, &salt, ROUNDS);
    db.transaction(|| -> Result<(), String> {
        clear_name(db, name, false)?;
        db.execute(
            "INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![name, role.as_str(), salt, hash, ROUNDS, crate::now()],
        )
        .map_err(|_| format!("a user named `{}` already exists", name))?;
        Ok(())
    }).map_err(|e| e.to_string())?
}

/// An account for a digital employee: it has roles like a person, and no
/// password can match its hash, so nobody signs in as it.
pub fn create_bot(db: &Connection, name: &str) -> Result<(), String> {
    check_name(name)?;
    db.transaction(|| -> Result<(), String> {
        clear_name(db, name, false)?;
        db.execute(
            "INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, 'use', '', '!', 1, ?2)",
            params![name, crate::now()],
        )
        .map_err(|_| format!("a user named `{}` already exists", name))?;
        Ok(())
    }).map_err(|e| e.to_string())?
}

/// Create the very first account as admin. Atomic: fails if any user exists.
pub fn create_first_admin(db: &Connection, name: &str, password: &str) -> Result<(), String> {
    check_name(name)?;
    check_password(password)?;
    let salt = random_hex(16)?;
    let hash = derive(password, &salt, ROUNDS);
    db.transaction(|| -> Result<(), String> {
        clear_name(db, name, false)?;
        if db.is_postgres() {
            db.execute_batch("LOCK TABLE _users IN SHARE ROW EXCLUSIVE MODE").map_err(|e| e.to_string())?;
        }
        let n = db
            .execute(
                "INSERT INTO _users (name, role, salt, hash, rounds, created_at) SELECT CAST(?1 AS TEXT), 'owner', CAST(?2 AS TEXT), CAST(?3 AS TEXT), CAST(?4 AS BIGINT), CAST(?5 AS TEXT) WHERE NOT EXISTS (SELECT 1 FROM _users)",
                params![name, salt, hash, ROUNDS, crate::now()],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("this server already has an admin".into());
        }
        Ok(())
    }).map_err(|e| e.to_string())?
}

pub fn set_password(db: &Connection, name: &str, password: &str) -> Result<(), String> {
    check_password(password)?;
    let salt = random_hex(16)?;
    let n = db
        .execute("UPDATE _users SET salt = ?2, hash = ?3, rounds = ?4 WHERE name = ?1", params![name, salt, derive(password, &salt, ROUNDS), ROUNDS])
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("no user named `{}`", name));
    }
    // changing a password signs that user out everywhere
    sign_out_everywhere(db, name);
    Ok(())
}

/// Ends every sign-in of this user: browser sessions and the OAuth grants AI
/// clients hold. Tokens are tied to the name only, so they must go too, or a
/// leaked password keeps working after a reset, and a re-created user of the
/// same name would inherit them.
fn sign_out_everywhere(db: &Connection, name: &str) {
    let _ = db.execute("DELETE FROM _sessions WHERE \"user\" = ?1", params![name]);
    let _ = db.execute("DELETE FROM _oauth_tokens WHERE actor = ?1", params![name]);
    let _ = db.execute("DELETE FROM _oauth_codes WHERE actor = ?1", params![name]);
}

fn owners(db: &Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM _users WHERE role = 'owner'", params![], |r| r.get(0)).unwrap_or(0)
}

pub(crate) const AVAILABLE: &str = "NOT EXISTS (SELECT 1 FROM _suspended_users s WHERE s.name=_users.name)
    AND NOT EXISTS (SELECT 1 FROM _link_state l WHERE l.subject=_users.link_subject AND (l.closed=1 OR l.removed_at IS NOT NULL))";

pub fn has_password(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT 1 FROM _users WHERE name=?1 AND length(hash)=64", params![name], |_| Ok(())).is_ok()
}

pub(crate) fn active(db: &Connection, name: &str) -> bool {
    role_of(db, name).is_some()
}

pub(crate) fn role_of(db: &Connection, name: &str) -> Option<Scope> {
    db.query_row(&format!("SELECT role FROM _users WHERE name = ?1 AND {AVAILABLE}"), params![name], |r| r.get::<_, String>(0)).ok().and_then(|r| Scope::parse(&r))
}

// Downloads and their private notices belong to the permissions with
// which they were produced. The user CLI can run before app tables exist.
fn forget_downloads(db: &Connection, name: &str) -> Result<(), String> {
    if !db.background() { return Ok(()); } // No download jobs or notices on Workers.
    crate::jobs::forget_user(db, name)?;
    let sql = if db.is_postgres() {
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = '_notifications'"
    } else {
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_notifications'"
    };
    let notices: i64 = db.query_row(sql, [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if notices != 0 {
        db.execute("DELETE FROM _notifications WHERE \"user\" = ?1 AND entity = '_download'",
            params![name]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// Serialize all access changes on the same account row as suspension.
// SQLite already holds its write lock when this runs.
fn account_for_update(db: &Connection, name: &str) -> Result<(Scope, Vec<String>), String> {
    let lock = if db.is_postgres() { " FOR UPDATE" } else { "" };
    let (role, roles) = db.query_row(&format!("SELECT role, roles FROM _users WHERE name = ?1{lock}"),
        params![name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))
        .map_err(|e| if e.no_rows { format!("no user named `{}`", name) } else { e.to_string() })?;
    let scope = Scope::parse(&role).ok_or_else(|| "unknown account scope".to_string())?;
    Ok((scope, crate::auth::parse_roles(roles)))
}

pub fn set_role(db: &Connection, name: &str, role: Scope) -> Result<(), String> {
    db.transaction(|| -> Result<(), String> {
        let (cur, _) = account_for_update(db, name)?;
        if cur == Scope::Owner && role != Scope::Owner && owners(db) <= 1 {
            return Err("this is the only admin; make someone else an admin first".into());
        }
        let n = db.execute("UPDATE _users SET role = ?2 WHERE name = ?1 AND NOT EXISTS (SELECT 1 FROM _suspended_users WHERE name = ?1)",
            params![name, role.as_str()]).map_err(|e| e.to_string())?;
        if n == 0 { return Err("account is unavailable".into()); }
        if role != cur { forget_downloads(db, name)?; }
        Ok(())
    }).map_err(|e| e.to_string())?
}

/// Contract roles assigned to a person.
pub fn roles_of(db: &Connection, name: &str) -> Vec<String> {
    crate::auth::parse_roles(db.query_row("SELECT roles FROM _users WHERE name = ?1", params![name], |r| r.get::<_, Option<String>>(0)).ok().flatten())
}

pub fn set_roles(db: &Connection, name: &str, roles: &[String]) -> Result<(), String> {
    db.transaction(|| -> Result<(), String> {
        let (_, cur) = account_for_update(db, name)?;
        let n = db.execute("UPDATE _users SET roles = ?2 WHERE name = ?1 AND NOT EXISTS (SELECT 1 FROM _suspended_users WHERE name = ?1)",
            params![name, serde_json::to_string(roles).unwrap_or_default()]).map_err(|e| e.to_string())?;
        if n == 0 { return Err("account is unavailable".into()); }
        if roles != cur.as_slice() { forget_downloads(db, name)?; }
        Ok(())
    }).map_err(|e| e.to_string())?
}

/// The person `name` as they act (their access, roles and contract roles), if they have an account.
pub fn actor_for(db: &Connection, name: &str) -> Option<Actor> {
    let scope = role_of(db, name)?;
    if crate::agents::is_bot(db, name) {
        return crate::agents::bot_actor(db, name).map(|employee| Actor {
            via: crate::auth::Via::Screen, client: None, ..employee
        });
    }
    Some(actor(db, name, scope))
}

fn actor(db: &Connection, name: &str, scope: Scope) -> Actor {
    Actor { mailbox: None, send_from: None, external: None, via: crate::auth::Via::Screen, client: None, owner: Some(name.into()), key: false, name: name.to_string(), scope, roles: roles_of(db, name), all_data: scope == Scope::Owner }
}

fn account_tables(db: &Connection) -> Result<std::collections::HashSet<String>, String> {
    let catalog = if db.is_postgres() {
        "SELECT table_name FROM information_schema.tables WHERE table_schema=current_schema()"
    } else {
        "SELECT name FROM sqlite_master WHERE type='table'"
    };
    db.prepare(catalog).and_then(|mut q| {
        q.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<std::collections::HashSet<_>, _>>()
    }).map_err(|e| e.to_string())
}

// CLI databases can contain just the account tables. Inspect the catalog once
// so a missing optional table is harmless and a failed deletion is fatal.
fn clear_name(db: &Connection, name: &str, removing: bool) -> Result<(), String> {
    if !removing && db.query_row(
        "SELECT COUNT(*) FROM _users WHERE name=?1", params![name], |r| r.get::<_, i64>(0)
    ).map_err(|e| e.to_string())? != 0 {
        return Err(format!("a user named `{name}` already exists"));
    }
    forget_downloads(db, name)?;
    let tables = account_tables(db)?;
    for (table, column) in [
        ("_push_outbox", "notification_id IN (SELECT id FROM _notifications WHERE \"user\"=?1)"),
        ("_push_outbox", "subscription_id IN (SELECT id FROM _push_subscriptions WHERE \"user\"=?1)"),
        ("_sessions", "\"user\"=?1"),
        ("_oauth_tokens", "actor=?1"),
        ("_oauth_codes", "actor=?1"),
        ("_keys", "created_by=?1"),
        ("_push_subscriptions", "\"user\"=?1"),
        ("_notifications", "\"user\"=?1"),
        ("_preview_links", "created_by=?1"),
        ("_upload_links", "account=?1 AND used_at IS NULL"),
        ("_merge_tokens", "actor=?1"),
        ("_suspension_links", "account=?1"),
        ("_suspended_users", "name=?1"),
    ] {
        if tables.contains(table) {
            db.execute(&format!("DELETE FROM {table} WHERE {column}"), params![name]).map_err(|e| e.to_string())?;
        }
    }
    if tables.contains("_files") {
        // Pending uploads are private. Detaching preserves attribution.
        db.execute("UPDATE _files SET detached_at=?2 WHERE uploaded_by=?1 AND record_id IS NULL AND detached_at IS NULL",
            params![name, crate::now()]).map_err(|e| e.to_string())?;
    }
    if tables.contains("_sends") {
        db.execute("UPDATE _sends SET personal_approver=NULL, state=CASE WHEN state='queued' THEN 'failed' ELSE state END,
            error='Account removed' WHERE personal_approver=?1 AND state NOT IN ('sent','delivered')",params![name]).map_err(|e| e.to_string())?;
    }
    if tables.contains("_agents") {
        // A personal conversation must never be visible to the next holder.
        db.execute("DELETE FROM _agent_tokens WHERE run IN (SELECT id FROM _agent_runs WHERE origin='chat' AND requested_by=?1)", params![name]).map_err(|e| e.to_string())?;
        db.execute("UPDATE _agent_runs SET requested_by='', hidden_at=?2,
            status=CASE WHEN status IN ('queued','running','waiting') THEN 'stopped' ELSE status END
            WHERE origin='chat' AND requested_by=?1",params![name, crate::now()]).map_err(|e| e.to_string())?;
        db.execute("UPDATE _agents SET manager='' WHERE manager=?1", params![name]).map_err(|e| e.to_string())?;
        db.execute("UPDATE _agent_questions SET manager='' WHERE manager=?1", params![name]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn remove(db: &Connection, name: &str) -> Result<(), String> {
    remove_by(db, name, "")
}

pub(crate) fn remove_by(db: &Connection, name: &str, by: &str) -> Result<(), String> {
    // Active and suspended accounts can both be removed. Never reactivate
    // one to remove it, or carry over a suspension link to a reused name.
    db.transaction(|| -> Result<(), String> {
        let (role, _) = account_for_update(db, name)?;
        if role == Scope::Owner && owners(db) <= 1 {
            return Err("this is the only admin and cannot be removed".into());
        }
        links::mark_removed(db, name, by)?;
        clear_name(db, name, true)?;
        db.execute("DELETE FROM _users WHERE name = ?1", params![name]).map_err(|e| e.to_string())?;
        Ok(())
    }).map_err(|e| e.to_string())??;
    crate::connectors::service::user_removed(db, name);
    Ok(())
}

pub fn list(db: &Connection) -> Vec<(String, String, String, Vec<String>)> {
    let mut out = vec![];
    if let Ok(mut st) = db.prepare("SELECT name, role, created_at, roles FROM _users ORDER BY created_at") {
        if let Ok(rows) = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, crate::auth::parse_roles(r.get(3)?)))) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// Wrong passwords from one client address before that address is locked out
/// of every sign-in, and for how long (each wrong one restarts the window).
pub const IP_MAX_FAILS: u32 = 20;
pub const IP_WINDOW_SECS: i64 = 600;
/// Wrong passwords for one user name from all addresses together before the
/// name is locked even for addresses that have not failed yet. Caps guessing
/// spread over many addresses; one address alone (IP_MAX_FAILS) cannot reach it.
pub const NAME_MAX_FAILS_ALL: u32 = 50;

/// In-memory brute-force brake. Clones share one count, so a server answering
/// on several threads keeps one brake for all of them.
///
/// When the client address is known and reliable (`crate::throttle_ip`):
/// - MAX_FAILS wrong passwords for a name *from one address* lock that name for
///   that address for LOCK_SECS. A stranger cannot lock the real person out:
///   the person signs in from another address.
/// - IP_MAX_FAILS wrong passwords from one address (any names) lock that
///   address out of all sign-ins for IP_WINDOW_SECS.
/// - NAME_MAX_FAILS_ALL wrong passwords for a name from all addresses lock the
///   name for IP_WINDOW_SECS, so rotating addresses (or a forged
///   `X-Forwarded-For` behind a proxy that appends) gives no unlimited guesses.
///
/// When it is not (this machine, or a proxy that is not trusted, where every
/// client shares one address), MAX_FAILS wrong passwords lock the name for
/// LOCK_SECS, as before.
#[derive(Default, Clone)]
pub struct Throttle {
    fails: std::sync::Arc<std::sync::Mutex<HashMap<String, (u32, i64)>>>,
}

/// The counters one sign-in attempt is checked against: key, limit, window.
fn buckets(name: &str, ip: Option<&str>) -> Vec<(String, u32, i64)> {
    let name = name.to_lowercase();
    let ip = ip.map(address_block);
    match ip.as_deref() {
        Some(ip) => vec![
            (format!("ip:{}", ip), IP_MAX_FAILS, IP_WINDOW_SECS),
            (format!("all:{}", name), NAME_MAX_FAILS_ALL, IP_WINDOW_SECS),
            (format!("name-ip:{}|{}", name, ip), MAX_FAILS, LOCK_SECS),
        ],
        None => vec![(format!("name:{}", name), MAX_FAILS, LOCK_SECS)],
    }
}

/// What the brake counts as one client: an IPv4 address, or an IPv6 /64 (one
/// home or office line gets a whole /64 and can pick any address in it).
pub fn address_block(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        Ok(std::net::IpAddr::V6(v6)) => v6.to_ipv4_mapped().map(|v4| v4.to_string()).unwrap_or_default(),
        _ => ip.to_string(),
    }
}

impl Throttle {
    fn fails(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u32, i64)>> {
        // a thread that panicked while holding it left valid data behind
        self.fails.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Seconds left if this attempt is locked out, `None` if it may go ahead.
    pub fn locked(&self, name: &str, ip: Option<&str>, now: i64) -> Option<i64> {
        let fails = self.fails();
        buckets(name, ip)
            .iter()
            .filter_map(|(k, max, _)| fails.get(k).filter(|(n, until)| *n >= *max && *until > now).map(|(_, until)| *until - now))
            .max()
    }

    /// Counts one wrong password.
    pub fn record_failure(&self, name: &str, ip: Option<&str>, now: i64) {
        let mut fails = self.fails();
        if fails.len() > 10_000 {
            fails.retain(|_, (_, until)| *until > now);
            if fails.len() > 10_000 {
                fails.clear();
            }
        }
        for (k, _, window) in buckets(name, ip) {
            let e = fails.entry(k).or_insert((0, 0));
            if e.1 <= now {
                e.0 = 0; // a quiet window: start counting again
            }
            e.0 += 1;
            e.1 = now + window;
        }
    }

    /// A right password: the name's own counters start again. The address
    /// counter and the all-addresses one do not, so one valid account cannot
    /// be used to reset them.
    pub fn record_success(&self, name: &str, ip: Option<&str>) {
        let mut fails = self.fails();
        for (k, _, _) in buckets(name, ip) {
            if k.starts_with("name:") || k.starts_with("name-ip:") {
                fails.remove(&k);
            }
        }
    }
}

pub enum Login {
    Ok(Actor),
    Wrong,
    Locked(i64),
}

/// Checks a user name and password, under the brute-force brake. `ip` is the
/// client address when it is reliable (`crate::throttle_ip`), else `None`.
pub fn verify(db: &Connection, throttle: &mut Throttle, name: &str, password: &str, ip: Option<&str>) -> Login {
    let now = epoch();
    if let Some(secs) = throttle.locked(name, ip, now) {
        return Login::Locked(secs);
    }
    // the slow password check runs without holding the brake's lock
    let row: Option<(String, String, u32)> =
        db.query_row(&format!("SELECT salt, hash, rounds FROM _users WHERE name = ?1 AND {AVAILABLE}"),
            params![name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).ok();
    let ok = match &row {
        Some((salt, hash, rounds)) if hash.len() == 64 => same(&derive(password, salt, *rounds), hash),
        _ => {
            // spend the same time for unknown names
            let _ = derive(password, "0000000000000000", ROUNDS);
            false
        }
    };
    if ok {
        // Re-check access after the expensive password calculation.
        if let Some(person) = actor_for(db, name) {
            throttle.record_success(name, ip);
            return Login::Ok(person);
        }
    }
    throttle.record_failure(name, ip, now);
    Login::Wrong
}

/// `verify` for someone signing in, with a line in the audit log for each
/// answer about a real account. A name nobody has is left out: people type
/// their password there by mistake. The brake bounds how many lines a
/// stranger can cause, because an attempt it stops leaves none.
pub(crate) fn sign_in(db: &Connection, throttle: &mut Throttle, name: &str, password: &str, surface: &str) -> Login {
    let ip = crate::throttle_ip();
    let answer = verify(db, throttle, name, password, ip.as_deref());
    let action = match &answer {
        Login::Ok(_) => "sign in",
        Login::Wrong if throttle.locked(name, ip.as_deref(), epoch()).is_some() => "sign-in refused, too many wrong passwords",
        Login::Wrong => "sign-in refused, wrong password",
        Login::Locked(_) => return answer,
    };
    if exists(db, name) {
        // nobody is signed in after a refusal, so the line names no actor
        crate::set_ctx(if matches!(answer, Login::Ok(_)) { name } else { "" }, surface);
        crate::audit(db, "_user", name, action);
    }
    answer
}

/// Start a browser session; returns the cookie value.
pub fn start_session(db: &Connection, user: &str) -> Result<String, String> {
    let _ = db.execute("DELETE FROM _sessions WHERE expires < ?1", params![epoch()]);
    insert_session(db, user)
}

fn insert_session(db: &Connection, user: &str) -> Result<String, String> {
    let token = random_hex(32)?;
    let inserted = db.execute(&format!("INSERT INTO _sessions (hash, \"user\", expires) SELECT ?1, name, ?3 FROM _users WHERE name = ?2 AND {AVAILABLE}"),
        params![hex(&Sha256::digest(token.as_bytes())), user, epoch() + SESSION_TTL]).map_err(|e| e.to_string())?;
    // A unique account can yield at most one session.
    if inserted == 0 { return Err("account is unavailable".into()); }
    Ok(token)
}

pub fn end_session(db: &Connection, token: &str) {
    let _ = db.execute("DELETE FROM _sessions WHERE hash = ?1", params![hex(&Sha256::digest(token.as_bytes()))]);
}

pub fn session(db: &Connection, token: &str) -> Option<Actor> {
    session_hash(db, &hex(&Sha256::digest(token.as_bytes())))
}

pub(crate) fn session_hash(db: &Connection, digest: &str) -> Option<Actor> {
    let (user, expires): (String, i64) = db
        .query_row("SELECT \"user\", expires FROM _sessions WHERE hash = ?1", params![digest], |r| Ok((r.get(0)?, r.get(1)?)))
        .ok()?;
    if expires < epoch() {
        return None;
    }
    actor_for(db, &user)
}

pub const COOKIE: &str = "basewright_session";
const LEGACY_COOKIE: &str = "keelson_session";

pub(crate) fn session_cookies(header: &str) -> [Option<&str>; 2] {
    let pairs = header.split(';').filter_map(|part| part.trim().split_once('='));
    [COOKIE, LEGACY_COOKIE].map(|name| {
        pairs.clone().find(|(key, _)| *key == name).map(|(_, token)| token)
    })
}

pub fn set_cookie(token: &str, secure: bool) -> String {
    format!("{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}", COOKIE, token, SESSION_TTL, if secure { "; Secure" } else { "" })
}

pub(crate) fn clear_cookies() -> [String; 2] {
    [COOKIE, LEGACY_COOKIE].map(|name| format!("{name}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"))
}

/// Short code printed on the server console; needed to create the admin
/// account from anywhere other than this machine.
///
/// 64 random bits in four groups (`XXXX-XXXX-XXXX-XXXX`): too many to guess
/// over the network before the owner claims the server.
pub fn setup_code() -> String {
    let h = random_hex(8).expect("no secure random source for the setup code").to_uppercase();
    format!("{}-{}-{}-{}", &h[..4], &h[4..8], &h[8..12], &h[12..])
}

pub struct SetupCode {
    pub code: String,
    pub store: bool,
    pub line: Option<String>,
}

pub fn choose_setup_code(supplied: Option<&str>, stored: Option<String>, generated: String, has_admin: bool) -> SetupCode {
    if let Some(code) = supplied.filter(|s| !s.trim().is_empty()) {
        return SetupCode {
            code: normalize_setup_code(code),
            store: false,
            line: (!has_admin).then(|| "basewright: no admin account yet. Use the setup code set as BASEWRIGHT_SETUP_CODE.".to_string()),
        };
    }
    let store = stored.is_none();
    let code = stored.unwrap_or(generated);
    let line = (!has_admin).then(|| format!("basewright: no admin account yet. Setup code: {}", code));
    SetupCode { code, store, line }
}

/// The name wrong setup codes are counted under in the sign-in brake: one no
/// account can have, as names never hold a control character.
const SETUP_BRAKE: &str = "\u{1}setup";

/// Whether `given` is the setup code, under the sign-in brake: wrong codes
/// count like wrong passwords (per address, and for all addresses together),
/// and the comparison takes the same time whatever matches.
pub fn check_setup_code(throttle: &Throttle, expected: &str, given: Option<&str>, ip: Option<&str>) -> Result<(), Option<i64>> {
    let now = epoch();
    if let Some(secs) = throttle.locked(SETUP_BRAKE, ip, now) {
        return Err(Some(secs));
    }
    let given = given.map(normalize_setup_code).unwrap_or_default();
    if !expected.is_empty() && same(&given, &normalize_setup_code(expected)) {
        return Ok(());
    }
    throttle.record_failure(SETUP_BRAKE, ip, now);
    Err(None)
}

/// The form a setup code is compared in: surrounding spaces, letter case and
/// stray marks (such as the byte-order mark Windows PowerShell adds when a
/// code is piped into `wrangler secret put`) make no difference.
pub fn normalize_setup_code(code: &str) -> String {
    trim_secret(code).to_uppercase()
}

fn trim_secret(code: &str) -> &str {
    code.trim().trim_start_matches(['\u{feff}', '\u{ef}', '\u{bb}', '\u{bf}']).trim()
}

#[cfg(test)]
mod setup_code_tests {
    use super::{check_setup_code, choose_setup_code, normalize_setup_code, setup_code, Throttle};

    #[test]
    fn generated_setup_code_is_stored_and_logged() {
        let choice = choose_setup_code(None, None, "NEW".into(), false);
        assert_eq!(choice.code, "NEW");
        assert!(choice.store);
        assert_eq!(choice.line.as_deref(), Some("basewright: no admin account yet. Setup code: NEW"));
    }

    #[test]
    fn stored_setup_code_is_reused_and_logged() {
        let choice = choose_setup_code(None, Some("OLD".into()), "NEW".into(), false);
        assert_eq!(choice.code, "OLD");
        assert!(!choice.store);
        assert_eq!(choice.line.as_deref(), Some("basewright: no admin account yet. Setup code: OLD"));
    }

    #[test]
    fn supplied_setup_code_wins_and_stays_private_with_or_without_a_stored_code() {
        for stored in [None, Some("OLD".into())] {
            let choice = choose_setup_code(Some("my-secret"), stored, "NEW".into(), false);
            assert_eq!(choice.code, "MY-SECRET");
            assert!(!choice.store);
            let line = choice.line.unwrap();
            assert!(!line.to_uppercase().contains("MY-SECRET"));
            assert_eq!(line, "basewright: no admin account yet. Use the setup code set as BASEWRIGHT_SETUP_CODE.");
        }
    }

    #[test]
    fn blank_setup_code_counts_as_absent() {
        let choice = choose_setup_code(Some("   "), None, "NEW".into(), false);
        assert_eq!(choice.code, "NEW");
        assert!(choice.store);
        assert_eq!(choice.line.as_deref(), Some("basewright: no admin account yet. Setup code: NEW"));
    }

    #[test]
    fn existing_admin_suppresses_setup_line() {
        for supplied in [None, Some("my-secret")] {
            assert!(choose_setup_code(supplied, None, "NEW".into(), true).line.is_none());
        }
    }

    #[test]
    fn setup_code_has_64_bits_and_wrong_codes_hit_the_brake() {
        let code = setup_code();
        assert_eq!(code.len(), 19, "{code}");
        assert_eq!(code.split('-').count(), 4, "{code}");
        assert_ne!(code, setup_code());
        let t = Throttle::default();
        assert_eq!(check_setup_code(&t, &code, Some(&code.to_lowercase()), Some("203.0.113.9")), Ok(()));
        assert_eq!(check_setup_code(&t, "", Some(""), Some("203.0.113.9")), Err(None), "an empty code never matches");
        for _ in 0..super::IP_MAX_FAILS {
            let _ = check_setup_code(&t, &code, Some("0000-0000-0000-0000"), Some("203.0.113.9"));
        }
        assert!(matches!(check_setup_code(&t, &code, Some(&code), Some("203.0.113.9")), Err(Some(_))), "that address is braked, even with the right code");
        assert_eq!(check_setup_code(&t, &code, Some(&code), Some("198.51.100.7")), Ok(()), "another address is not");
    }

    #[test]
    fn setup_code_ignores_case_spaces_and_byte_order_marks() {
        assert_eq!(normalize_setup_code(" ab12-cd34\r\n"), "AB12-CD34");
        assert_eq!(normalize_setup_code("\u{feff}AB12-CD34"), "AB12-CD34");
        // A byte-order mark read as Latin-1, as Windows PowerShell 5.1 pipes it.
        assert_eq!(normalize_setup_code("\u{ef}\u{bb}\u{bf}AB12-CD34"), "AB12-CD34");
        assert_eq!(normalize_setup_code("my-own-code"), "MY-OWN-CODE");
    }
}
