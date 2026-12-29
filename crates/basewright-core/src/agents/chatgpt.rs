//! Sign in with ChatGPT: a person lets the employees they work with use their
//! own ChatGPT plan, for the chats and tasks that this person starts.
//!
//! OpenAI's rules shape it: one person's plan never serves another person's
//! request, work in the background needs the person's own yes (`tasks`), and
//! the sign-in stays on a server its owner controls. So it is off unless the
//! server's owner switches it on, and a job never uses it.
//!
//! The sign-in ends at an address on the person's own computer, where nothing
//! listens. They paste that address here. All that is kept is one secret per
//! person with the host (`Host::secret`), never a row that an export holds.
use super::{chat_person, need_host, Host, Run};
use crate::auth::Actor;
use crate::db::OptionalExtension;
use crate::push::{b64url, b64url_decode};
use crate::{audit, params, unix_millis, ApiErr, App, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const KIND: &str = "chatgpt";
pub const AUTH: &str = "https://auth.openai.com";
pub const API: &str = "https://api.openai.com/v1";
const REDIRECT: &str = "http://127.0.0.1:1455/auth/callback";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const NEEDED: &str = "chatgpt.tokens.use.direct";
/// What stands in for a client id until OpenAI has issued one.
const FIRST_CLIENT: &str = "dynamic_agent_client";
/// A sign-in has to be finished in this time.
const PENDING_MS: u64 = 15 * 60_000;
/// Tokens are renewed this long before they run out.
const EARLY_MS: u64 = 2 * 60_000;
/// Not a name a provider or a person can have.
const HOST_ID: &str = "chatgpt:host";
pub const AGAIN: &str = "Your ChatGPT sign-in has ended. Sign in again under Settings, or turn it off there";

fn place(person: &str) -> String {
    format!("chatgpt/{person}")
}

fn err(status: u16, code: &'static str, msg: impl Into<String>) -> ApiErr {
    (status, code, msg.into(), None)
}

fn random() -> Result<String, ApiErr> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| err(500, "no_randomness", "This server could not make a safe random value"))?;
    Ok(b64url(&bytes))
}

/// Tells one account from a later one with the same name.
fn account(db: &Connection, person: &str) -> Option<String> {
    db.query_row("SELECT created_at FROM _users WHERE name = ?1", params![person], |r| r.get(0)).optional().ok().flatten()
}

fn load(host: &dyn Host, db: &Connection, person: &str) -> Value {
    host.secret(&place(person)).and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|s| s["account"].as_str() == account(db, person).as_deref())
        .unwrap_or_else(|| json!({}))
}

fn save(host: &dyn Host, db: &Connection, person: &str, mut kept: Value) -> Result<(), ApiErr> {
    host.keeps_secrets().map_err(|why| err(409, "no_secrets_key", why))?;
    kept["account"] = json!(account(db, person));
    host.set_secret(&place(person), Some(&kept.to_string())).map_err(|e| err(500, "state_unwritable", e))
}

fn status(kept: &Value) -> Value {
    let signed_in = kept["refresh_token"].is_string();
    json!({"signed_in": signed_in, "email": kept["email"], "on": kept["on"] == true, "tasks": kept["tasks"] == true,
        "model": kept["model"], "ended": kept["on"] == true && !signed_in})
}

// ---- what a run uses

/// The provider that stands in for the employee's own, when the person who
/// started this run has chosen to use their plan for it.
pub(super) fn provider_for(db: &Connection, run: &Run) -> Option<Value> {
    let host = super::host()?;
    let urls = host.chatgpt()?;
    if !matches!(run.origin.as_str(), "chat" | "task") {
        return None;
    }
    let kept = load(&*host, db, &run.requested_by);
    if kept["on"] != true || (run.origin == "task" && kept["tasks"] != true) {
        return None;
    }
    Some(provider(&run.requested_by, &urls, &kept))
}

fn provider(person: &str, urls: &Value, kept: &Value) -> Value {
    json!({"name": place(person), "title": "ChatGPT", "mode": "api", "kind": KIND, "base_url": urls["api"], "auth_url": urls["auth"],
        "model": kept["model"], "supports_effort": true, "enabled": true})
}

/// What an answer that came through a person's plan is shown and priced as.
pub(super) fn answered_by() -> Value {
    json!({"title": "ChatGPT", "price_in": 0, "price_out": 0})
}

/// What a host does before it asks the model with a person's plan.
pub enum Access {
    Ready(String),
    /// Send this, then give the answer to `renewed`.
    Renew(FormCall),
    Ended,
}

/// A form to post.
#[derive(Clone, Debug, PartialEq)]
pub struct FormCall {
    pub url: String,
    pub form: String,
}

pub fn access(provider: &Value, secret: Option<&str>) -> Access {
    let kept: Value = secret.and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
    let Some(refresh) = kept["refresh_token"].as_str() else { return Access::Ended };
    match kept["access_token"].as_str() {
        Some(token) if kept["expires"].as_u64().unwrap_or(0) > unix_millis() + EARLY_MS => Access::Ready(token.to_string()),
        _ => Access::Renew(FormCall {
            url: token_url(provider["auth_url"].as_str().unwrap_or(AUTH)),
            form: form(&[("grant_type", "refresh_token"), ("client_id", kept["client_id"].as_str().unwrap_or("")), ("refresh_token", refresh), ("resource", API)]),
        }),
    }
}

/// Is this still the sign-in that was being renewed? Only its settings may have changed.
pub fn same_sign_in(a: Option<&str>, b: Option<&str>) -> bool {
    let token = |s: Option<&str>| s.and_then(|s| serde_json::from_str::<Value>(s).ok()).and_then(|v| v["refresh_token"].as_str().map(String::from));
    token(a).is_some() && token(a) == token(b)
}

/// The secret to keep after `Access::Renew` (`None`: keep the old one), and the token.
pub fn renewed(secret: Option<&str>, status: u16, text: &str) -> (Option<String>, Result<String, String>) {
    let mut kept: Value = secret.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_else(|| json!({}));
    let said: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    if (400..500).contains(&status) && matches!(oauth_error(&said), "invalid_grant" | "invalid_client" | "unauthorized_client") {
        forget_tokens(&mut kept);
        return (Some(kept.to_string()), Err(AGAIN.into()));
    }
    if !(200..300).contains(&status) || !take_tokens(&mut kept, &said) {
        return (None, Err(format!("ChatGPT could not renew the sign-in ({status}). Try again later")));
    }
    let token = kept["access_token"].as_str().unwrap_or("").to_string();
    (Some(kept.to_string()), Ok(token))
}

fn oauth_error(said: &Value) -> &str {
    said["error"].as_str().or(said["error"]["code"].as_str()).unwrap_or("")
}

fn forget_tokens(kept: &mut Value) {
    for k in ["access_token", "refresh_token", "expires"] {
        kept[k] = Value::Null;
    }
}

/// The new tokens replace the old ones together: a refresh token works once.
fn take_tokens(kept: &mut Value, said: &Value) -> bool {
    let Some(access) = said["access_token"].as_str().filter(|t| !t.is_empty()) else { return false };
    kept["access_token"] = json!(access);
    kept["expires"] = json!(unix_millis() + said["expires_in"].as_u64().unwrap_or(3600) * 1000);
    for k in ["refresh_token", "id_token"] {
        if said[k].is_string() {
            kept[k] = said[k].clone();
        }
    }
    kept["refresh_token"].is_string()
}

fn token_url(auth: &str) -> String {
    format!("{auth}/api/accounts/oauth/token")
}

fn form(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

// ---- the person's own page

/// `/agents/chatgpt`: about the caller's own sign-in only.
pub(super) fn route(app: &App, actor: &Actor, method: &str, path: &[&str], b: &Map<String, Value>) -> Result<Value, ApiErr> {
    let host = need_host()?;
    let urls = host.chatgpt().ok_or_else(|| err(409, "unavailable", "Sign in with ChatGPT is not switched on for this server"))?;
    let person = chat_person(actor).ok_or_else(|| err(403, "screen_only", "Only a signed-in person can use their ChatGPT plan"))?;
    let (db, kept) = (&app.db, load(&*host, &app.db, person));
    match (method, path) {
        ("GET", []) => Ok(status(&kept)),
        ("POST", ["start"]) => start(&*host, db, person, &urls, kept),
        ("POST", ["finish"]) => finish(&*host, db, person, &urls, kept, b.get("address").and_then(Value::as_str).unwrap_or("")),
        ("PUT", []) => set(&*host, db, person, kept, b),
        ("GET", ["models"]) => {
            if kept["refresh_token"].is_string() {
                host.models(&provider(person, &urls, &kept)).map_err(|e| err(409, "provider_unreachable", e))
            } else {
                Ok(json!({"models": []}))
            }
        }
        ("DELETE", []) => {
            host.invalidate_models(&place(person));
            host.set_secret(&place(person), None).map_err(|e| err(500, "state_unwritable", e))?;
            audit(db, "_agent", person, "sign out of ChatGPT");
            Ok(status(&json!({})))
        }
        _ => Err(err(404, "not_found", "No such digital employee route")),
    }
}

fn start(host: &dyn Host, db: &Connection, person: &str, urls: &Value, mut kept: Value) -> Result<Value, ApiErr> {
    let host_id = match host.secret(HOST_ID) {
        Some(id) => id,
        None => {
            host.keeps_secrets().map_err(|why| err(409, "no_secrets_key", why))?;
            let mut b = [0u8; 16];
            getrandom::getrandom(&mut b).map_err(|_| err(500, "no_randomness", "This server could not make a safe random value"))?;
            (b[6], b[8]) = (b[6] & 0x0f | 0x40, b[8] & 0x3f | 0x80);
            let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
            let id = format!("urn:uuid:{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);
            host.set_secret(HOST_ID, Some(&id)).map_err(|e| err(500, "state_unwritable", e))?;
            id
        }
    };
    let (state, nonce, verifier) = (random()?, random()?, random()?);
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    let client = kept["client_id"].as_str().map(String::from);
    let mut q = vec![("client_id", client.as_deref().unwrap_or(FIRST_CLIENT)), ("ext_agent_host_id", &host_id), ("response_type", "code"), ("redirect_uri", REDIRECT),
        ("scope", SCOPE), ("resource", API), ("state", &state), ("nonce", &nonce), ("code_challenge_method", "S256"), ("code_challenge", &challenge)];
    if client.is_none() {
        q.push(("agent_name_hint", "Basewright"));
    } else if let Some(email) = kept["email"].as_str() {
        q.push(("login_hint", email));
    }
    let to = format!("{}/api/accounts/authorize?{}", urls["auth"].as_str().unwrap_or(AUTH), form(&q));
    kept["pending"] = json!({"state": state, "nonce": nonce, "verifier": verifier, "until": unix_millis() + PENDING_MS});
    save(host, db, person, kept)?;
    Ok(json!({"url": to}))
}

fn finish(host: &dyn Host, db: &Connection, person: &str, urls: &Value, mut kept: Value, address: &str) -> Result<Value, ApiErr> {
    let bad = |msg: &str| (422, "invalid_address", msg.to_string(), Some("address".to_string()));
    let pending = kept["pending"].clone();
    if pending["until"].as_u64().unwrap_or(0) < unix_millis() {
        return Err(err(409, "sign_in_expired", "This sign-in took too long. Start again"));
    }
    let back = url::Url::parse(address.trim()).ok().filter(|u| u.path() == "/auth/callback").ok_or_else(|| bad("Paste the whole address of the page ChatGPT sent you to. It starts with http://127.0.0.1:1455/auth/callback"))?;
    let q = |k: &str| back.query_pairs().find(|(key, _)| key == k).map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty());
    if q("state").as_deref() != pending["state"].as_str() {
        return Err(bad("This address belongs to another sign-in. Start again"));
    }
    if let Some(e) = q("error") {
        return Err(bad(if e == "access_denied" { "ChatGPT was not allowed. Start again if you want to use your plan" } else { "ChatGPT refused the sign-in. Start again" }));
    }
    let code = q("code").ok_or_else(|| bad("This address has no sign-in code. Start again"))?;
    let client = match (kept["client_id"].as_str(), q("client_id")) {
        (Some(known), Some(new)) if known != new => return Err(bad("This address belongs to another sign-in. Start again")),
        (Some(known), _) => known.to_string(),
        (None, Some(new)) => new,
        (None, None) => return Err(bad("This address is not complete. Copy all of it, or start again")),
    };
    let (status_, text) = host.post_form(&FormCall {
        url: token_url(urls["auth"].as_str().unwrap_or(AUTH)),
        form: form(&[("grant_type", "authorization_code"), ("client_id", &client), ("code", &code), ("code_verifier", pending["verifier"].as_str().unwrap_or("")), ("redirect_uri", REDIRECT), ("resource", API)]),
    }).map_err(|e| err(409, "provider_unreachable", e))?;
    let said: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    // the code works once, so this sign-in is over either way
    kept["pending"] = Value::Null;
    if !(200..300).contains(&status_) {
        save(host, db, person, kept)?;
        return Err(err(409, "sign_in_failed", format!("ChatGPT did not accept the sign-in ({status_}). Start again")));
    }
    let refused = match identity(&said, &client, pending["nonce"].as_str().unwrap_or("")) {
        Err(why) => Some(why),
        Ok(_) if !said["scope"].as_str().unwrap_or("").split(' ').any(|s| s == NEEDED) => Some("ChatGPT did not allow Basewright to use your plan. Start again and allow it"),
        Ok(who) => {
            kept["email"] = who["email"].clone();
            kept["client_id"] = json!(client);
            (!take_tokens(&mut kept, &said)).then_some("ChatGPT's answer was not complete. Start again")
        }
    };
    if let Some(why) = refused {
        forget_tokens(&mut kept);
        save(host, db, person, kept)?;
        return Err(err(409, "sign_in_failed", why));
    }
    kept["on"] = json!(true);
    save(host, db, person, kept.clone())?;
    host.invalidate_models(&place(person));
    audit(db, "_agent", person, "sign in with ChatGPT");
    Ok(status(&kept))
}

/// Who signed in. The token came straight from OpenAI over TLS, which is what
/// vouches for it (OpenID Connect Core, 3.1.3.7, 6); it decides nothing here
/// but the address shown to the person themselves.
fn identity(said: &Value, client: &str, nonce: &str) -> Result<Value, &'static str> {
    const NOT_OURS: &str = "ChatGPT's answer did not belong to this sign-in. Start again";
    let claims: Value = said["id_token"].as_str().and_then(|t| t.split('.').nth(1)).and_then(b64url_decode)
        .and_then(|b| serde_json::from_slice(&b).ok()).ok_or(NOT_OURS)?;
    let for_us = claims["aud"] == client || claims["aud"].as_array().is_some_and(|a| a.iter().any(|a| a == client));
    let ours = claims["iss"].as_str().is_some_and(|i| i.trim_end_matches('/') == AUTH) && for_us && !nonce.is_empty() && claims["nonce"] == nonce
        && claims["exp"].as_u64().unwrap_or(0) * 1000 > unix_millis();
    if ours { Ok(claims) } else { Err(NOT_OURS) }
}

fn set(host: &dyn Host, db: &Connection, person: &str, mut kept: Value, b: &Map<String, Value>) -> Result<Value, ApiErr> {
    for k in ["on", "tasks"] {
        if let Some(v) = b.get(k).and_then(Value::as_bool) {
            kept[k] = json!(v);
        }
    }
    if let Some(m) = b.get("model") {
        kept["model"] = m.as_str().map(str::trim).filter(|m| !m.is_empty() && m.len() <= 200).map_or(Value::Null, |m| json!(m));
    }
    if kept["on"] == true && !kept["refresh_token"].is_string() {
        return Err(err(409, "not_signed_in", "Sign in with ChatGPT first"));
    }
    save(host, db, person, kept.clone())?;
    audit(db, "_agent", person, "change use of ChatGPT plan");
    Ok(status(&kept))
}
