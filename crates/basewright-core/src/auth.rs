//! API keys and scopes (spec §8.6, minimal): use < build < owner.
//! Keys are for programs and scripts; people sign in with a user account.
use crate::db::Db as Connection;
use crate::params;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    Use = 1,
    Build = 2,
    Owner = 3,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "use" => Some(Scope::Use),
            "build" => Some(Scope::Build),
            "owner" => Some(Scope::Owner),
            _ => None,
        }
    }
    pub fn min_with(self, cap: Scope) -> Scope {
        if self > cap {
            cap
        } else {
            self
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Use => "use",
            Scope::Build => "build",
            Scope::Owner => "owner",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Via {
    Screen,
    Mcp,
    Api,
    System,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Screen => "screen",
            Self::Mcp => "mcp",
            Self::Api => "api",
            Self::System => "system",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "serde_json::Value")]
pub struct Mailboxes(Vec<String>);

impl Mailboxes {
    pub fn new(addresses: Vec<String>) -> Option<Self> {
        (!addresses.is_empty()).then_some(Self(addresses))
    }

    pub fn first(&self) -> &str { &self.0[0] }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    pub fn contains(&self, address: &str) -> bool {
        self.iter().any(|a| a.eq_ignore_ascii_case(address))
    }
}

impl TryFrom<serde_json::Value> for Mailboxes {
    type Error = &'static str;

    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        if let serde_json::Value::String(address) = value {
            return Ok(Self(vec![address]));
        }
        serde_json::from_value(value).ok().and_then(Self::new).ok_or("Expected one or more mailboxes")
    }
}

impl serde::Serialize for Mailboxes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.0.len() == 1 { serializer.serialize_str(self.first()) } else { self.0.serialize(serializer) }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Actor {
    /// The digital employee's assigned read mailboxes, when set.
    pub mailbox: Option<Mailboxes>,
    /// The digital employee's configured sending address, when set.
    pub send_from: Option<String>,
    pub via: Via,
    pub owner: Option<String>,
    /// The caller's client label, used only as descriptive context.
    pub client: Option<String>,
    pub name: String,
    pub scope: Scope,
    /// Roles from the contract's `roles` section assigned to this person or key.
    pub roles: Vec<String>,
    /// Admins and trusted local tools are not limited by access rules.
    pub all_data: bool,
    /// Acting through an API key, not as a signed-in person. A key may share a
    /// name with an account, so the name alone does not tell.
    pub key: bool,
    pub external: Option<ExternalActor>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ExternalActor {
    pub channel: String,
    pub subject: String,
    pub subject_id: Option<String>,
}

/// An identity's short form uses an exact match.
pub(crate) fn identity_field(def: &serde_json::Value) -> Option<&str> {
    def.as_str().or_else(|| def.get("field")?.as_str())
}

pub(crate) fn identity_rule(def: &serde_json::Value) -> Option<&str> {
    if def.is_string() {
        return Some("exact");
    }
    def.get("match")?.as_str().filter(|rule| matches!(*rule, "exact" | "lower" | "phone" | "lid"))
}

/// Shared by the resolver and the native SQLite expression index.
pub fn normalize_identity(rule: &str, value: &str) -> Option<String> {
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let normalized = match rule {
        "exact" => value.to_string(),
        "lower" => value.to_lowercase(),
        "phone" => format!("+{}", digits(value)),
        "lid" => format!("{}@lid", digits(value.split(':').next().unwrap_or(""))),
        _ => return None,
    };
    let has_value = match rule {
        "phone" => normalized != "+",
        "lid" => normalized != "@lid",
        _ => !normalized.is_empty(),
    };
    has_value.then_some(normalized)
}

pub(crate) fn subject_parts<'a>(contract: &serde_json::Value, subject: &'a str) -> Option<(&'a str, String)> {
    let (kind, value) = subject.split_once(':')?;
    let rule = identity_rule(contract.get("external")?.get("identities")?.get(kind)?)?;
    Some((kind, normalize_identity(rule, value)?))
}

/// The indexed expression where supported. The hosted SQLite backend uses
/// the standard SQLite functions to select legacy spellings as well.
pub(crate) fn identity_sql(db: &Connection, field: &str, rule: &str) -> String {
    let field = db.data_field(field);
    if rule == "exact" {
        return field;
    }
    if db.has_identity_normalizer() {
        return format!("basewright_identity('{rule}', {field})");
    }
    if rule == "lower" {
        // Compare ASCII case independently of the server's locale.
        let collation = if db.is_postgres() { " COLLATE \"C\"" } else { "" };
        return format!("LOWER({field}{collation})");
    }
    if db.is_postgres() {
        return if rule == "phone" {
            format!("'+' || regexp_replace({field}, '[^0-9]', '', 'g')")
        } else {
            format!("regexp_replace(split_part({field}, ':', 1), '[^0-9]', '', 'g') || '@lid'")
        };
    }
    let input = if rule == "phone" { field } else { format!("substr({field}, 1, instr({field} || ':', ':') - 1)") };
    let digits = format!("(WITH RECURSIVE chars(rest, digits) AS (
        SELECT {input}, '' UNION ALL
        SELECT substr(rest, 2), digits || CASE WHEN substr(rest, 1, 1) GLOB '[0-9]' THEN substr(rest, 1, 1) ELSE '' END
        FROM chars WHERE length(rest) > 0
    ) SELECT digits FROM chars WHERE rest = '')");
    if rule == "phone" { format!("'+' || {digits}") } else { format!("{digits} || '@lid'") }
}

/// Rows that require the portable fallback. A partial index keeps the fallback
/// off canonically stored rows. Database lowercasing varies by Unicode locale,
/// so include non-ASCII text for comparison in Rust on those backends.
pub(crate) fn identity_legacy_sql(db: &Connection, field: &str, rule: &str) -> Option<String> {
    if db.has_identity_normalizer() {
        return None;
    }
    let field = db.data_field(field);
    match rule {
        "lower" => {
            let bytes = if db.is_postgres() { format!("octet_length({field})") } else { format!("length(CAST({field} AS BLOB))") };
            Some(format!("{bytes} <> length({field})"))
        }
        "phone" if !db.is_postgres() => Some(format!("(substr({field}, 1, 1) <> '+' OR substr({field}, 2) GLOB '*[^0-9]*')")),
        "lid" if !db.is_postgres() => Some(format!("(substr({field}, -4) <> '@lid' OR substr({field}, 1, length({field}) - 4) GLOB '*[^0-9]*')")),
        _ => None,
    }
}

/// Resolves the identity anew for each call using the current subject records.
pub fn resolve_subject(contract: &serde_json::Value, db: &Connection, subject: &str) -> Option<String> {
    let (kind, value) = subject_parts(contract, subject)?;
    let external = contract.get("external")?;
    let entity = external.get("subject_entity")?.as_str()?;
    let def = contract.get("entities")?.get(entity)?;
    let identity = external.get("identities")?.get(kind)?;
    let field = identity_field(identity)?;
    let rule = identity_rule(identity)?;
    let flag = external.get("access_flag")?.as_str()?;
    if !entity.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
        return None;
    }
    let exclusion = match external.get("exclude_where") {
        Some(src) => Some((src.as_str()?, basewright_expr::parse(src.as_str()?).ok()?)),
        None => None,
    };
    let flag_kind = db.data_kind(flag);
    let flag_field = db.data_field(flag);
    let enabled = if db.is_postgres() {
        format!("{flag_kind} = 'boolean' AND {flag_field} = 'true'")
    } else {
        format!("{flag_kind} = 'true'")
    };
    let kind = if db.is_postgres() { "string" } else { "text" };
    let select = format!(r#"SELECT id, version, created_at, updated_at, data FROM "{entity}"
        WHERE {enabled} AND {} = '{kind}'"#, db.data_kind(field));
    let matched = identity_sql(db, field, rule);
    let candidates = match identity_legacy_sql(db, field, rule) {
        Some(legacy) if rule == "lower" => format!(
            "{select} AND {matched} = ?1 UNION ALL {select} AND {legacy} AND {matched} <> ?1"
        ),
        Some(legacy) => {
            let stored = db.data_field(field);
            format!("{select} AND {stored} = ?1 UNION ALL {select} AND {legacy} AND ({matched}) = ?1")
        }
        None => format!("{select} AND ({matched}) = ?1"),
    };
    let sql = format!("{candidates} ORDER BY id LIMIT 3 OFFSET ?2");
    // Excluded rows may fill a batch. Keep looking in the same snapshot
    // until a second valid match is found or all candidates are exhausted.
    let resolve = || {
        let mut stmt = db.prepare(&sql).ok()?;
        let loader = crate::lookups::Loader::new(db, contract);
        let mut found = None;
        let mut offset = 0;
        loop {
            let rows = stmt.query_map(params![value, offset], |r| Ok(crate::record(
                &r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?,
                &r.get::<_, String>(3)?, &r.get::<_, String>(4)?,
            ))).ok()?;
            let count = rows.len();
            for row in rows {
                let mut row = row.ok()?;
                if row.get(flag).and_then(|v| v.as_bool()) != Some(true)
                    || row.get(field).and_then(|v| normalize_identity(rule, v.as_str()?)).as_deref() != Some(value.as_str())
                {
                    continue;
                }
                let id = row.get("id")?.as_str()?.to_string();
                if let Some((src, expr)) = &exclusion {
                    crate::work_out(&loader, entity, def, Some(&id), &mut row);
                    loader.attach_for(entity, def, &mut row, 0, Some(src));
                    if basewright_expr::eval(expr, &basewright_engine::bindings(def, &row)).ok()?.as_bool() == Some(true) {
                        continue;
                    }
                }
                if found.replace(id).is_some() {
                    return None;
                }
            }
            if count < 3 {
                return found;
            }
            offset += count;
        }
    };
    db.read_snapshot(|| Ok::<_, ()>(resolve())).ok()?.ok()?
}

pub fn parse_roles(stored: Option<String>) -> Vec<String> {
    stored.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok()).unwrap_or_default()
}

pub fn ensure(db: &Connection) -> Result<(), String> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS _keys (name TEXT PRIMARY KEY, scope TEXT NOT NULL, hash TEXT NOT NULL UNIQUE, created_at TEXT, roles TEXT, created_by TEXT);")
        .map_err(|e| e.to_string())?;
    let _ = db.execute("ALTER TABLE _keys ADD COLUMN roles TEXT", params![]); // databases from before roles
    let add_owner = if db.is_postgres() { "ALTER TABLE _keys ADD COLUMN IF NOT EXISTS created_by TEXT" } else { "ALTER TABLE _keys ADD COLUMN created_by TEXT" };
    let _ = db.execute(add_owner, params![]);
    crate::channels::ensure(db)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub(crate) fn hash(key: &str) -> String {
    hex(&Sha256::digest(key.as_bytes()))
}

pub(crate) fn secret(prefix: &str) -> Result<String, String> {
    let mut buf = [0u8; 24];
    getrandom::getrandom(&mut buf).map_err(|e| format!("no secure random source: {e}"))?;
    Ok(format!("{prefix}{}", hex(&buf)))
}

/// Creates a key and returns the secret. Only its SHA-256 hash is stored.
pub fn create(db: &Connection, name: &str, scope: Scope, roles: &[String]) -> Result<String, String> {
    create_for(db, name, scope, roles, None)
}

pub fn create_for(db: &Connection, name: &str, scope: Scope, roles: &[String], owner: Option<&str>) -> Result<String, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        return Err("key name must be letters, digits, '-', '_' or '.'".into());
    }
    let key = secret("kl_")?;
    db.execute(
        "INSERT INTO _keys (name, scope, hash, created_at, roles, created_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![name, scope.as_str(), hash(&key), crate::now(), serde_json::to_string(roles).unwrap_or_default(), owner],
    )
    .map_err(|e| format!("cannot create key `{}`: {}", name, e))?;
    Ok(key)
}

pub fn list(db: &Connection) -> Vec<(String, String, String, Vec<String>)> {
    let mut out = vec![];
    if let Ok(mut st) = db.prepare("SELECT name, scope, created_at, roles FROM _keys ORDER BY created_at") {
        if let Ok(rows) = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, parse_roles(r.get(3)?)))) {
            out.extend(rows.flatten());
        }
    }
    out
}

pub fn revoke(db: &Connection, name: &str) -> usize {
    db.execute("DELETE FROM _keys WHERE name = ?1", params![name]).unwrap_or(0)
}

/// Resolve an API key. `Err(())` = missing or wrong.
#[allow(clippy::result_unit_err)]
pub fn authenticate(db: &Connection, bearer: Option<&str>) -> Result<Actor, ()> {
    authenticate_hash(db, &hash(bearer.ok_or(())?))
}

pub(crate) fn authenticate_hash(db: &Connection, digest: &str) -> Result<Actor, ()> {
    let (name, scope, roles, owner): (String, String, Option<String>, Option<String>) = db
        .query_row("SELECT name, scope, roles, created_by FROM _keys WHERE hash = ?1", params![digest], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|_| ())?;
    let scope = Scope::parse(&scope).ok_or(())?;
    if let Some(employee) = owner.as_deref().filter(|owner| crate::agents::is_bot(db, owner)) {
        let actor = crate::agents::bot_actor(db, employee).filter(|_| crate::users::active(db, employee)).ok_or(())?;
        return Ok(Actor { via: Via::Api, client: Some(name), key: true, ..actor });
    }
    // A key a person made never does more than that person may now: none while
    // they are suspended or removed, and no more than their current role after
    // a demotion. Keys made without a person (the command line) stand alone.
    let mut roles = parse_roles(roles);
    let scope = match owner.as_deref() {
        Some(person) => {
            let theirs = crate::users::role_of(db, person).ok_or(())?;
            if theirs != Scope::Owner {
                keep_held(db, person, &mut roles);
            }
            if theirs < scope { theirs } else { scope }
        }
        None => scope,
    };
    Ok(Actor { mailbox: None, send_from: None, external: None, via: Via::Api, owner, client: Some(name.clone()), name, scope, roles, all_data: scope == Scope::Owner, key: true })
}

/// Only an admin gives a key contract roles. Once its maker is no longer one,
/// the key keeps those the maker holds now, inherited ones included.
fn keep_held(db: &Connection, person: &str, roles: &mut Vec<String>) {
    if roles.is_empty() {
        return;
    }
    let held = crate::users::roles_of(db, person);
    let inherited = crate::changes::current_yaml(db)
        .and_then(|yaml| crate::changes::parse_and_check(&yaml).ok())
        .map(|contract| crate::access::effective(&contract, &held))
        .unwrap_or_default();
    roles.retain(|role| held.contains(role) || inherited.contains(role));
}

pub(crate) fn bearer_actor(db: &Connection, bearer: &str) -> Option<Actor> {
    if crate::agents::training::is_token(bearer) { return None; }
    crate::oauth::lookup(db, bearer).or_else(|| authenticate(db, Some(bearer)).ok()).or_else(|| crate::agents::token_actor(db, bearer))
}

pub(crate) fn dev_actor() -> Actor {
    Actor { mailbox: None, send_from: None, external: None, via: Via::Api, client: None, owner: None, key: false, name: "dev".into(), scope: Scope::Owner, roles: vec![], all_data: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_actor_mailboxes() {
        assert!(Mailboxes::new(vec![]).is_none());
        let mut saved = json!(dev_actor());
        for value in [json!("a@example.test"), json!(["a@example.test", "b@example.test"])] {
            saved["mailbox"] = value;
            let actor: Actor = serde_json::from_value(saved.clone()).unwrap();
            assert_eq!(actor.mailbox.as_ref().unwrap().first(), "a@example.test");
            assert_eq!(json!(actor), saved);
        }
        for value in [json!([]), json!({}), json!(["a@example.test", 42])] {
            saved["mailbox"] = value;
            assert!(serde_json::from_value::<Actor>(saved.clone()).is_err());
        }
    }
}
