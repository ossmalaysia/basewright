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
    Ok(())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn hash(key: &str) -> String {
    hex(&Sha256::digest(key.as_bytes()))
}

/// Creates a key and returns the secret. Only its SHA-256 hash is stored.
pub fn create(db: &Connection, name: &str, scope: Scope, roles: &[String]) -> Result<String, String> {
    create_for(db, name, scope, roles, None)
}

pub fn create_for(db: &Connection, name: &str, scope: Scope, roles: &[String], owner: Option<&str>) -> Result<String, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        return Err("key name must be letters, digits, '-', '_' or '.'".into());
    }
    let mut buf = [0u8; 24];
    getrandom::getrandom(&mut buf).map_err(|e| format!("no secure random source: {}", e))?;
    let key = format!("kl_{}", hex(&buf));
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
    let scope = match owner.as_deref() {
        Some(person) => match crate::users::role_of(db, person) {
            Some(theirs) if theirs < scope => theirs,
            Some(_) => scope,
            None => return Err(()),
        },
        None => scope,
    };
    Ok(Actor { mailbox: None, send_from: None, via: Via::Api, owner, client: Some(name.clone()), name, scope, roles: parse_roles(roles), all_data: scope == Scope::Owner, key: true })
}

pub(crate) fn bearer_actor(db: &Connection, bearer: &str) -> Option<Actor> {
    if crate::agents::training::is_token(bearer) { return None; }
    crate::oauth::lookup(db, bearer).or_else(|| authenticate(db, Some(bearer)).ok()).or_else(|| crate::agents::token_actor(db, bearer))
}

pub(crate) fn dev_actor() -> Actor {
    Actor { mailbox: None, send_from: None, via: Via::Api, client: None, owner: None, key: false, name: "dev".into(), scope: Scope::Owner, roles: vec![], all_data: true }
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
