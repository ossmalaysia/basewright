//! One-use assertions from the trusted site.
use super::{
    account_for_update, check_name, clear_name, epoch, hex, insert_session, random_hex, same, session_cookies,
    set_cookie, suspension, trim_secret,
};
use crate::db::{Db as Connection, DbErr, OptionalExtension};
use crate::http::{Request, Response, Server};
use crate::params;
use crate::push::{b64url, b64url_decode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

pub(super) fn ensure(db: &Connection) -> Result<(), String> {
    crate::db::add_text_column(db, "_users", "link_subject")?;
    db.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS user_link ON _users(link_subject);
        CREATE TABLE IF NOT EXISTS _link_used (digest TEXT PRIMARY KEY, expires BIGINT NOT NULL);
        CREATE INDEX IF NOT EXISTS link_expiry ON _link_used(expires);
        CREATE TABLE IF NOT EXISTS _link_state (subject TEXT PRIMARY KEY, ended BIGINT, closed BIGINT NOT NULL DEFAULT 0,
            removal TEXT UNIQUE, removed_at TEXT, removed_by TEXT, old_name TEXT);").map_err(|e| e.to_string())
}

#[derive(Clone)]
pub struct Settings {
    key: String,
    origin: String,
    url: url::Url,
    pub(crate) title: String,
    pub(crate) home: Option<String>,
}

impl Settings {
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, &'static str> {
        let Some(raw) = get("BASEWRIGHT_LINK_KEY") else { return Ok(None) };
        let key = trim_secret(&raw);
        if key.chars().count() < 32 {
            return Err("BASEWRIGHT_LINK_KEY needs at least 32 characters");
        }
        let address = |name, error| {
            let raw = get(name).ok_or(error)?;
            let u = url::Url::parse(&raw).map_err(|_| error)?;
            let local = match u.host() {
                Some(url::Host::Domain(host)) => {
                    host == "localhost" || (host.ends_with(".localhost") && host.split('.').all(|label| !label.is_empty()))
                }
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            };
            if !raw.split_once("://").is_some_and(|(_, rest)| {
                !rest.is_empty()
                    && !rest.starts_with('/')
                    && !rest.split(['/', '?', '#']).next().unwrap_or_default().contains('@')
            }) || !u.has_host()
                || !u.username().is_empty()
                || u.password().is_some()
                || raw.contains(['\\', '\r', '\n', '\t', ' '])
                || !(u.scheme() == "https" || (u.scheme() == "http" && local))
            {
                return Err(error);
            }
            Ok(u)
        };
        let url = address("BASEWRIGHT_LINK_URL", "BASEWRIGHT_LINK_URL needs an HTTPS address (HTTP only on loopback)")?;
        let public =
            address("BASEWRIGHT_PUBLIC_URL", "BASEWRIGHT_PUBLIC_URL needs an HTTPS origin (HTTP only on loopback)")?;
        if public.path() != "/" || public.query().is_some() || public.fragment().is_some() {
            return Err("BASEWRIGHT_PUBLIC_URL must be an origin without a path, query or fragment");
        }
        let title = get("BASEWRIGHT_LINK_TITLE")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| url.host_str().unwrap_or_default().into());
        let home = address("BASEWRIGHT_LINK_HOME", "invalid home").ok().map(String::from);
        Ok(Some(Self { home, key: key.into(), origin: public.origin().ascii_serialization(), url, title }))
    }

    pub fn home_configured(&self) -> bool {
        self.home.is_some()
    }

    fn destination<'a>(&self, path: &'a str) -> Option<&'a str> {
        if path.len() > 4000 || !path.starts_with('/') || path.starts_with("//")
            || path.contains('\\') || !path.bytes().all(|b| b.is_ascii_graphic())
            || matches!(url::Url::parse(&self.origin).ok()?.join(path).ok()?.path(), "/auth/link" | "/auth/start")
        {
            return None;
        }
        Some(path)
    }

    fn browser_cookie<'a>(&self, req: &'a Request) -> (&'static str, Option<&'a str>) {
        let name = if self.origin.starts_with("https://") { "__Host-basewright-link" } else { "basewright-link" };
        let mut values = req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Cookie"))
            .flat_map(|(_, value)| value.split(';'))
            .map(str::trim)
            .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
            .filter_map(|(key, value)| (key == name).then_some(value));
        let value = values.next().filter(|v| {
            values.next().is_none() && v.len() == 64 && v.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        (name, value)
    }

    fn start(&self, req: &Request, headers: &mut Vec<(String, String)>) -> Result<(), Refusal> {
        let (name, cookie) = self.browser_cookie(req);
        let value = match cookie {
            Some(v) => v.to_owned(),
            None => random_hex(32).map_err(Refusal::Failed)?,
        };
        let secure = if self.origin.starts_with("https://") { "; Secure" } else { "" };
        headers.push(("Set-Cookie".into(), format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=3600{secure}")));
        let query = crate::oauth::parse_form(&req.query);
        let next = query.get("next").and_then(|path| self.destination(path)).unwrap_or("/");
        let mut url = self.url.clone();
        url.query_pairs_mut().clear()
            .extend_pairs(self.url.query_pairs().filter(|(key, _)| key != "next" && key != "state"))
            .append_pair("next", next).append_pair("state", &state(&value));
        headers.push(("Location".into(), url.into()));
        Ok(())
    }

    fn verify(&self, token: &str, act: &str, now: i64, retry_url: &mut String) -> Option<Value> {
        if token.len() > 8192 {
            return None;
        }
        let (first, sig) = token.split_once('.')?;
        let mac = crate::webhooks::hmac_sha256(self.key.as_bytes(), format!("basewright link v1.{first}").as_bytes());
        if !same(&b64url(&mac), sig) {
            return None;
        }
        let data = b64url_decode(first)?;
        if b64url(&data) != first {
            return None;
        }
        let v: Value = serde_json::from_slice(&data).ok()?;
        if let Some(next) = v["next"].as_str().and_then(|path| self.destination(path)) {
            *retry_url = retry(next);
        }
        let account = matches!(act, "enter" | "end");
        let sub = if account { v["sub"].as_str()? } else { "" };
        let id = v["jti"].as_str()?;
        let iat = v["iat"].as_i64()?;
        let exp = v["exp"].as_i64()?;
        if v["aud"] != self.origin
            || v["act"] != act
            || (account && !(1..=200).contains(&sub.chars().count()))
            || sub.chars().any(char::is_control)
            || !(16..=128).contains(&id.len())
            || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            || iat > now + 10
            || exp < now - 10
            || exp <= iat
            || exp > iat.saturating_add(60)
        {
            return None;
        }
        if act == "enter" {
            v["name"].as_str()?;
            if !matches!(v["role"].as_str()?, "use" | "build" | "owner") {
                return None;
            }
            if let Some(next) = v.get("next") {
                self.destination(next.as_str()?)?;
            }
        }
        Some(v)
    }
}

fn state(cookie: &str) -> String {
    b64url(&Sha256::digest(format!("basewright link state v1.{cookie}").as_bytes()))
}

pub(crate) fn retry(next: &str) -> String {
    format!("/auth/start?next={}", crate::oauth::pct_encode(next))
}

enum Refusal {
    Invalid,
    Removed,
    Taken(String),
    /// The link is right, what it asks for is not: a code and why.
    Unusable(&'static str, String),
    Failed(String),
}
impl From<DbErr> for Refusal {
    fn from(e: DbErr) -> Self {
        Self::Failed(e.message)
    }
}

fn consume(
    db: &Connection,
    settings: &Settings,
    t: &str,
    act: &str,
    cookie: Option<&str>,
    retry_url: &mut String,
) -> Result<(Value, bool), Refusal> {
    let now = epoch();
    let v = settings.verify(t, act, now, retry_url).ok_or(Refusal::Invalid)?;
    // Only a new account needs a usable local name. Reject malformed
    // proposals for new accounts before recording the one-use ID.
    if act == "enter" && check_name(v["name"].as_str().ok_or(Refusal::Invalid)?).is_err()
        && linked(db, &subject(&v))?.is_none()
    {
        return Err(Refusal::Invalid);
    }
    if act == "enter" {
        let expected = state(cookie.ok_or(Refusal::Invalid)?);
        if !same(&expected, v["state"].as_str().ok_or(Refusal::Invalid)?) {
            return Err(Refusal::Invalid);
        }
    }
    // Observe the first-claim condition before competing for a write lock.
    // Recheck it inside the guarded insert.
    let first = act == "enter" && db.query_row("SELECT COUNT(*) FROM _users", [], |r| r.get::<_, i64>(0))? == 0;
    let digest = hex(&Sha256::digest(v["jti"].as_str().ok_or(Refusal::Invalid)?.as_bytes()));
    // Autocommit before any account transaction, including on a refused entry.
    let used = db.execute("INSERT INTO _link_used (digest,expires) VALUES (?1,?2)", params![digest, v["exp"].as_i64()]);
    if let Err(error) = used {
        // The primary key arbitrates concurrent attempts.
        return if db.query_row("SELECT 1 FROM _link_used WHERE digest=?1", params![digest], |_| Ok(())).is_ok() {
            Err(Refusal::Invalid)
        } else {
            Err(error.into())
        };
    }
    if act != "end" {
        expire(db, now)?;
    }

    Ok((v, first))
}

fn expire(db: &Connection, now: i64) -> Result<(), DbErr> {
    // Keep the digest through the last accepted second, including skew.
    db.execute("DELETE FROM _link_used WHERE expires < ?1", params![now - 10])?;
    Ok(())
}

fn subject(v: &Value) -> String {
    hex(&Sha256::digest(v["sub"].as_str().unwrap_or_default().as_bytes()))
}

fn linked(db: &Connection, sub: &str) -> Result<Option<String>, DbErr> {
    db.query_row("SELECT name FROM _users WHERE link_subject=?1", params![sub], |r| r.get(0)).optional()
}

fn end(db: &Connection, v: &Value) -> Result<(), Refusal> {
    let sub = subject(v);
    // Persist the denial first. Even if native cleanup subsequently rolls
    // back, every credential sees a closed account. Entry finishes cleanup
    // before reopening it.
    db.execute("INSERT INTO _link_state(subject,ended,closed) VALUES (?1,?2,1)
            ON CONFLICT(subject) DO UPDATE SET closed=1, ended=CASE WHEN _link_state.ended IS NULL OR _link_state.ended<excluded.ended THEN excluded.ended ELSE _link_state.ended END",
            params![sub, v["iat"].as_i64()])?;
    db.transaction(|| -> Result<(), Refusal> {
        let lock = if db.is_postgres() { " FOR UPDATE" } else { "" };
        let closed = db.query_row(&format!("SELECT closed FROM _link_state WHERE subject=?1{lock}"),
            params![sub], |r| r.get::<_,i64>(0))?;
        // A concurrent, newer enter may have already completed the revocation.
        if closed != 0 {
            if let Some(name) = linked(db, &sub)? {
                suspension::revoke(db, &name).map_err(|e| Refusal::Failed(e.2))?;
            }
        }
        expire(db, epoch())?;
        Ok(())
    })?
}

fn enter(db: &Connection, v: &Value, first: bool, cookies: [Option<&str>; 2]) -> Result<String, Refusal> {
    let sub = subject(v);
    let owner = v["role"] == "owner";
    let requested = v["name"].as_str().ok_or(Refusal::Invalid)?;
    db.transaction(|| {
        if first && db.is_postgres() {
            db.execute_batch("LOCK TABLE _users IN SHARE ROW EXCLUSIVE MODE")?;
        }
        let state = check_entry(db, &sub, v, first, requested, owner)?;
        // The trusted site's immutable ID selects the account even if its
        // proposed name has changed. Never take over someone else's name.
        let name = state.existing.as_deref().unwrap_or(requested);
        crate::set_ctx(name, "ui");
        if state.existing.is_none() {
            create_account(db, name, &sub, v, first, owner)?;
        } else {
            prepare_account(db, name, &sub, v, owner, &state)?;
        }
        open_account(db, name, &sub, v, owner, cookies)
    })?
}

struct EntryState {
    existing: Option<String>,
    closed: i64,
    removed: i64,
}

fn check_entry(
    db: &Connection,
    sub: &str,
    v: &Value,
    first: bool,
    requested: &str,
    owner: bool,
) -> Result<EntryState, Refusal> {
    // Serialize end and enter even before the first account exists.
    db.execute(
        "INSERT INTO _link_state(subject) VALUES (?1) ON CONFLICT(subject) DO UPDATE SET subject=excluded.subject",
        params![sub],
    )?;
    let (closed, removed, stale): (i64, i64, i64) = db.query_row(
        "SELECT closed, CASE WHEN removal IS NULL THEN 0 ELSE 1 END,
        CASE WHEN ended>=?2 THEN 1 ELSE 0 END FROM _link_state WHERE subject=?1",
        params![sub, v["iat"].as_i64()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if stale != 0 {
        return Err(Refusal::Invalid);
    }
    let mut existing = linked(db, sub)?;
    // An account that came with an import has no password and never had a
    // link. Nobody else can get into it, so it is this person's.
    if existing.is_none() && db.execute("UPDATE _users SET link_subject=?1, hash='!' WHERE name=?2 AND hash=?3 AND link_subject IS NULL",
        params![sub, requested, crate::app_file::MOVED])? != 0
    {
        audit(db, requested, "link imported account")?;
        existing = Some(requested.into());
    }
    if first && existing.is_some() {
        return Err(Refusal::Invalid);
    }
    if existing.is_none()
        && db.query_row("SELECT COUNT(*) FROM _users WHERE name=?1", params![requested], |r| r.get::<_, i64>(0))?
            != 0
    {
        return Err(Refusal::Taken(requested.into()));
    }
    if removed != 0 && !owner {
        return Err(Refusal::Removed);
    }
    Ok(EntryState { existing, closed, removed })
}

fn create_account(db: &Connection, name: &str, sub: &str, v: &Value, first: bool, owner: bool) -> Result<(), Refusal> {
    // The old account may have been removed since validation.
    check_name(name).map_err(|_| Refusal::Invalid)?;
    clear_name(db, name, false).map_err(Refusal::Failed)?;
    let role = v["role"].as_str().ok_or(Refusal::Invalid)?;
    let guard = if first {
        if !owner {
            return Err(Refusal::Invalid);
        }
        "NOT EXISTS"
    } else {
        "EXISTS"
    };
    let n = db.execute(
        &format!(
            "INSERT INTO _users(name,role,salt,hash,rounds,created_at,link_subject)
        SELECT CAST(?1 AS TEXT), CAST(?2 AS TEXT),'','!',1,CAST(?3 AS TEXT),CAST(?4 AS TEXT)
        WHERE {guard} (SELECT 1 FROM _users) AND EXISTS
        (SELECT 1 FROM _link_state WHERE subject=?4 AND (ended IS NULL OR ended<?5))"
        ),
        params![name, role, crate::now(), sub, v["iat"].as_i64()],
    )?;
    if n == 0 {
        return Err(Refusal::Invalid);
    }
    audit(db, name, "create account by link")?;
    Ok(())
}

fn prepare_account(
    db: &Connection,
    name: &str,
    sub: &str,
    v: &Value,
    owner: bool,
    state: &EntryState,
) -> Result<(), Refusal> {
    if db.is_postgres() {
        account_for_update(db, name).map_err(Refusal::Failed)?;
    }
    if db.query_row("SELECT COUNT(*) FROM _suspended_users WHERE name=?1", params![name], |r| {
        r.get::<_, i64>(0)
    })? != 0
    {
        return Err(Refusal::Invalid);
    }
    // Finish a partially applied end before making any credential usable.
    if state.closed != 0 || state.removed != 0 {
        suspension::revoke(db, name).map_err(|e| Refusal::Failed(e.2))?;
    }
    if owner
        && db.execute("UPDATE _users SET role='owner' WHERE link_subject=?1 AND role<>'owner'", params![sub])?
            != 0
    {
        audit(db, name, "promote to owner by link")?;
    }
    // The trusted site ended this person's access. Admin access comes back
    // only when it sends owner again, even if that leaves the app without an
    // admin for now: an owner link always restores one.
    if state.closed != 0 && !owner {
        let role = v["role"].as_str().ok_or(Refusal::Invalid)?;
        if db.execute("UPDATE _users SET role=?2 WHERE link_subject=?1 AND role='owner'", params![sub, role])? != 0 {
            audit(db, name, &format!("change role from owner to {role} by link"))?;
        }
    }
    Ok(())
}

fn open_account(
    db: &Connection,
    name: &str,
    sub: &str,
    v: &Value,
    owner: bool,
    cookies: [Option<&str>; 2],
) -> Result<String, Refusal> {
    if db.execute(
        "UPDATE _link_state SET closed=0, removal=NULL, removed_at=NULL, removed_by=NULL, old_name=NULL
        WHERE subject=?1 AND (ended IS NULL OR ended<?2) AND (removal IS NULL OR CAST(?3 AS BIGINT)=1)",
        params![sub, v["iat"].as_i64(), owner as i32],
    )? == 0
    {
        return Err(Refusal::Invalid);
    }
    for cookie in cookies.into_iter().flatten() {
        db.execute("DELETE FROM _sessions WHERE hash=?1", params![hex(&Sha256::digest(cookie.as_bytes()))])?;
    }
    audit(db, name, "sign in by link")?;
    insert_session(db, name).map_err(Refusal::Failed)
}

fn audit(db: &Connection, name: &str, action: &str) -> Result<(), Refusal> {
    crate::audit_checked(db, "_user", name, action).map_err(|e| Refusal::Failed(e.2))?;
    Ok(())
}

pub(super) fn mark_removed(db: &Connection, name: &str, by: &str) -> Result<(), String> {
    db.execute(
        "UPDATE _link_state SET removal=?2, removed_at=?3, removed_by=?4, old_name=?1
        WHERE subject=(SELECT link_subject FROM _users WHERE name=?1) AND removal IS NULL",
        params![name, random_hex(16)?, crate::now(), by],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn removed(db: &Connection) -> Result<Value, crate::ApiErr> {
    let mut q = db.prepare(
        "SELECT removal,old_name,removed_at,removed_by FROM _link_state WHERE removal IS NOT NULL ORDER BY removed_at"
    ).map_err(crate::dberr)?;
    let rows = q
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
                "removed_at": r.get::<_, String>(2)?, "removed_by": r.get::<_, String>(3)?
            }))
        })
        .map_err(crate::dberr)?;
    Ok(json!({"items":rows.collect::<Result<Vec<_>,_>>().map_err(crate::dberr)?}))
}

pub(crate) fn allow(db: &Connection, id: &str) -> Result<Value, crate::ApiErr> {
    if db
        .execute(
            "UPDATE _link_state SET removal=NULL, removed_at=NULL, removed_by=NULL, old_name=NULL
        WHERE removal=?1 AND NOT EXISTS (SELECT 1 FROM _users WHERE link_subject=_link_state.subject)",
            params![id],
        )
        .map_err(crate::dberr)?
        == 0
    {
        return Err((404, "not_found", "No such removal or removal still in progress".into(), None));
    }
    Ok(json!({"allowed":true}))
}

pub(crate) fn answer(server: &Server, settings: &Settings, req: &Request) -> Response {
    let db = &server.app.db;
    let mut headers =
        vec![("Cache-Control".into(), "no-store".into()), ("Referrer-Policy".into(), "no-referrer".into())];
    let mut retry_url = "/auth/start".to_string();
    let (status, kind, body) = if req.path == "/auth/start" {
        match settings.start(req, &mut headers) {
            Ok(()) => (303, "text/plain", String::new()),
            Err(e) => refusal(e, &retry_url),
        }
    } else if req.path == "/auth/link" {
        let t = req.query.strip_prefix("t=").unwrap_or("");
        let cookie = req.header("Cookie").unwrap_or_default();
        let result = consume(db, settings, t, "enter", settings.browser_cookie(req).1, &mut retry_url).and_then(|(v, first)| {
            let token = enter(db, &v, first, session_cookies(&cookie))?;
            Ok((token, v, first))
        });
        match result {
            Ok((token, v, first)) => {
                if first {
                    if let Some(path) = &server.setup_code_file {
                        let _ = std::fs::remove_file(path);
                    }
                }
                headers.push(("Set-Cookie".into(), set_cookie(&token, settings.origin.starts_with("https://"))));
                headers.push(("Location".into(), v["next"].as_str().unwrap_or("/").into()));
                (303, "text/plain", String::new())
            }
            Err(e) => refusal(e, &retry_url),
        }
    } else {
        let b = serde_json::from_slice::<Value>(&req.body).unwrap_or_default();
        let t = b["t"].as_str().unwrap_or("");
        let act = req.path.rsplit('/').next().unwrap_or("end");
        let (status, value) = match consume(db, settings, t, act, None, &mut retry_url).and_then(|(v, _)| service(server, act, &v)) {
            Ok(value) => (200, value),
            Err(Refusal::Unusable(code, msg)) => (422, json!({"error":{"code":code,"message":msg,"field":null}})),
            Err(Refusal::Failed(reason)) => {
                log_failure(&reason);
                (500, json!({"error":{"code":"internal_error","message":"Something went wrong. Try again.","field":null}}))
            }
            _ => (403, json!({"error":{"code":"forbidden","message":"Link refused","field":null}})),
        };
        (status, "application/json", value.to_string())
    };
    Response {
        status,
        headers,
        body: body.into_bytes(),
        content_type: kind.into(),
        serve_file: None,
        serve_width: None,
    }
}

fn service(server: &Server, act: &str, v: &Value) -> Result<Value, Refusal> {
    let db = &server.app.db;
    if act == "end" {
        end(db, v)?;
        return Ok(json!({"ended":true}));
    }
    let failed = |e: crate::ApiErr| if e.0 == 422 { Refusal::Unusable(e.1, e.2) } else { Refusal::Failed(e.2) };
    let apply = match act {
        "limits" => Some(crate::limits::apply as fn(&Connection, &Value) -> Result<bool, crate::ApiErr>),
        "pause" => Some(crate::pause::apply as _),
        _ => None,
    };
    let applied = apply.map(|apply| {
        let saved = crate::ctx();
        crate::set_ctx("site", "link");
        let result = apply(db, v);
        crate::set_ctx(&saved.0, &saved.1);
        result
    }).transpose().map_err(failed)?;
    if act == "pause" {
        return Ok(json!({"applied":applied,"paused":crate::pause::stored(db).map_err(failed)?}));
    }
    let mut usage = crate::limits::usage(db, &server.app.contract).map_err(failed)?;
    if let Some(applied) = applied { usage["applied"] = json!(applied); }
    Ok(usage)
}

fn log_failure(reason: &str) {
    crate::log_diagnostic(&format!("sign-in link: {}", reason.lines().next().unwrap_or("database error")));
}

fn refusal(error: Refusal, url: &str) -> (u16, &'static str, String) {
    let (status, message): (u16, String) = match error {
        Refusal::Removed => (403, "Your access was removed. Ask an admin of this app.".into()),
        Refusal::Taken(name) => (403, format!("This app already has an account named {name}. Ask an admin of this app to remove it, then try again.")),
        Refusal::Invalid | Refusal::Unusable(..) => (403, "This link did not work or was used already. If this happens again, allow cookies for this site in your browser.".into()),
        Refusal::Failed(reason) => {
            log_failure(&reason);
            (500, "Something went wrong. Try again.".into())
        }
    };
    (status, "text/html; charset=utf-8", crate::oauth::link_refusal(&message, url))
}
