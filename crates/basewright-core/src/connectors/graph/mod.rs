//! Reading Microsoft 365 mail through Microsoft Graph: everything that is the
//! same on every host. The native server and the Cloudflare Worker each supply
//! four parts: web calls and waiting (`Http`), where settings and sign-ins are
//! kept (`Store`), where a change goes once it is read (`Sink`), and what
//! starts a run.
//!
//! The code is written `async` because a Worker can only wait that way. A host
//! whose web calls block (the native server) runs it with `block_on`.
//!
//! Two ways to get a token (`auth` in the settings):
//! - `signin` (the default for a new connection): a person signs in with the
//!   OAuth 2.0 device authorization grant. This app is a public client: no
//!   secret. The refresh token is kept in the host's store, rotated on every refresh and saved before the new access
//!   token is used. Delegated permissions: what the signed-in account can open.
//! - `app` (advanced; settings saved before `auth` existed are this): client
//!   credentials of the business's own app registration.
//!
//! One sign-in reads a list of mailboxes (`mailboxes`), each of a kind found
//! once when it is chosen: `user` (an ordinary or a shared mailbox) or `group`
//! (a Microsoft 365 group). Settings with a single `mailbox` are one user
//! mailbox whose provider ids stay Graph's own (`bare_ids`), so records made
//! before keep matching; every other mailbox's ids are `<address>|<id>`.
//!
//! - A user mailbox: delta per folder (`inbox`, `sentitems`); each message
//!   read again by its id with its plain body and headers; `@removed` looked
//!   up by id (gone or in Deleted Items is a removal, elsewhere the same mail).
//! - A group mailbox: conversations threads, then their posts. No delta: the
//!   position is a watermark (`<received time>|<post id>`, inclusive); a page
//!   takes at most `GROUP_POSTS` posts, the oldest first, and the watermark
//!   stops at the last one taken.
//! - Position keys per stream: `<sub>` for the `bare_ids` mailbox (as before),
//!   `<address>:<sub>` for the others, with `.state`; `last`, the stream whose
//!   round started last; `<address>.ok` and `<address>.error` per mailbox.
//! - 429 and 503: wait for Retry-After (capped), a few times, then give up so
//!   the next run starts again from the saved position. A 401 gets a new
//!   token, once.
//! - No secret, refresh or access token is ever put in an error, a position
//!   or a log line.
use super::microsoft365_mail::{self as mail, ATTACHMENT_MAX, TEXT_MAX};
use super::sending::TAG_HEADER;
use super::{Change, Filed, KNOWN_REQUIRED};
use crate::{is_email, path_encode};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

mod client;
pub mod send;
mod wait;
pub use client::{Client, Page};
pub use mail::NAME;
pub use wait::{block_on, Taken, Turn};

/// An answer from a server, whatever its status.
pub struct Answer {
    pub status: u16,
    /// `Retry-After`, when it is a number of seconds.
    pub retry_after: Option<Duration>,
    /// The body, or why it could not be read (`BODY_MAX` is the most read).
    pub body: Result<Vec<u8>, GErr>,
}

/// The host's web client. An `Err` says in a few words why there was no
/// answer at all. No redirect is followed.
#[allow(async_fn_in_trait)] // both hosts run it on one thread
pub trait Http {
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Answer, String>;
    /// Each on a connection of its own: a pooled one may have quietly died.
    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Answer, String>;
    /// Sends an email: once, on a connection of its own, never repeated.
    async fn post_mail(&self, url: &str, token: &str, content_type: &str, body: &str) -> Result<Posted, NoAnswer>;
    async fn sleep(&self, time: Duration);
}

/// The answer to an email's POST.
pub struct Posted {
    pub answer: Answer,
    /// `WWW-Authenticate`: why a token was not enough.
    pub authenticate: Option<String>,
}

/// Why an email's POST got no answer. A host says `Unsure` unless it knows
/// that nothing left: only then may the email be sent again unseen.
pub enum NoAnswer {
    /// Nothing reached Microsoft; worth another try.
    NotReached(String),
    /// Nothing left, and another try would go the same way.
    Refused(String),
    Unsure,
}

/// Where a host keeps an entity's private settings and its sign-in.
pub trait Store {
    /// The settings as saved; an error when there are none yet.
    fn raw(&self, entity: &str) -> Result<Value, String>;
    fn signed_in(&self, entity: &str) -> Result<Option<Value>, String>;
    fn store_sign_in(&self, entity: &str, v: &Value) -> Result<(), String>;
    fn remove_sign_in(&self, entity: &str) -> Result<(), String>;
}

/// Takes each change as soon as it is read, so a host with little memory
/// never holds a whole page of mail with its attachments.
#[allow(async_fn_in_trait)]
pub trait Sink {
    async fn take(&mut self, change: Change) -> Result<(), String>;
}

impl Sink for Vec<Change> {
    async fn take(&mut self, change: Change) -> Result<(), String> {
        self.push(change);
        Ok(())
    }
}

pub const LOGIN: &str = "https://login.microsoftonline.com";
pub const GRAPH: &str = "https://graph.microsoft.com/v1.0";
/// The shared "Basewright" app registration for sign-in: multitenant, a public
/// client with no secret, registered 2026-12-04 (publisher domain
/// anchorsprint.com). It is an identifier, not a secret. An operator may set
/// their own instead (`signin_client_id`).
pub const DEFAULT_CLIENT_ID: &str = "cb983681-f1bd-4ab5-b37c-b38f26e7f8d5";
/// Work and school accounts only: `Mail.Read.Shared` is for them alone.
pub const DEFAULT_TENANT: &str = "organizations";
/// What every sign-in asks for: none needs an administrator's consent.
pub const BASE_SCOPES: &str = "offline_access openid profile User.Read Mail.Read.Shared";
/// Added for a group mailbox, by an administrator's sign-in (both need admin consent).
pub const GROUP_SCOPES: &str = "GroupMember.Read.All Group-Conversation.Read.All";
/// Both preferences in one header: immutable ids (a mail moved between
/// folders keeps its id) and the body as plain text; and a page size, which the client adds.
pub const PREFER: &str = "IdType=\"ImmutableId\", outlook.body-content-type=\"text\", odata.maxpagesize=";
/// Mails in one page, unless the host asks for less.
pub const PAGE: usize = 50;
/// The properties read from a delta page.
pub const SELECT: &str = "subject,bodyPreview,from,toRecipients,ccRecipients,receivedDateTime,sentDateTime,conversationId,internetMessageId,webLink,hasAttachments,parentFolderId";
/// What a GET by id adds: the plain body and the internet headers.
pub const DETAIL: &str = "body,internetMessageHeaders";
/// A response body larger than this is refused (a 25 MB attachment is about 34 MB in base64).
pub const BODY_MAX: u64 = 40 * 1024 * 1024;
/// Posts of a group taken by one page (the oldest first).
pub const GROUP_POSTS: usize = 25;
/// Pages of 25 threads listed by one page of a group, newest first, down to the
/// watermark. A group with more is not read: threads left out could not be caught up.
pub const GROUP_THREAD_PAGES: usize = 400;
/// Pages of one thread's posts read by one page.
pub const GROUP_POST_PAGES: usize = 10;
pub const THREAD_SELECT: &str = "id,topic,lastDeliveredDateTime,toRecipients,ccRecipients";
pub const POST_SELECT: &str = "id,body,from,sender,receivedDateTime,hasAttachments,conversationId";

/// The kind of a mailbox, found once when it is chosen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// An ordinary or a shared mailbox (Graph models a shared mailbox as a user).
    User,
    /// A Microsoft 365 group.
    Group,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::User => "user",
            Kind::Group => "group",
        }
    }
}

/// One mailbox an entity reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Mailbox {
    pub address: String,
    pub kind: Kind,
    pub group_id: Option<String>,
    /// Provider ids are Graph's own, unprefixed (the single mailbox of settings from before lists).
    pub bare_ids: bool,
    pub folders: Option<Vec<String>>,
    pub known_only: Option<bool>,
}

impl Mailbox {
    pub fn new(address: String, kind: Kind, group_id: Option<String>, bare_ids: bool) -> Self {
        Self { address, kind, group_id, bare_ids, folders: None, known_only: None }
    }

    pub fn value(&self) -> Value {
        let mut value = self.public_value();
        value["group_id"] = json!(self.group_id);
        value["bare_ids"] = json!(self.bare_ids);
        value
    }

    pub fn public_value(&self) -> Value {
        let mut value = json!({"address": self.address, "kind": self.kind.as_str(), "known_only": self.known_only()});
        if let Some(folders) = self.folders.as_ref().filter(|_| self.kind == Kind::User) {
            value["folders"] = json!(folders);
        }
        value
    }

    pub fn parse(v: &Value) -> Option<Mailbox> {
        let address = v.get("address").and_then(|a| a.as_str()).map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty())?;
        let kind = if v.get("kind").and_then(|k| k.as_str()) == Some("group") { Kind::Group } else { Kind::User };
        let mut mailbox = Self::new(address, kind, v["group_id"].as_str().map(String::from), v["bare_ids"].as_bool().unwrap_or(false));
        if kind == Kind::User {
            mailbox.folders = v["folders"].as_array().map(|folders| folders.iter().filter_map(Value::as_str).map(String::from).collect());
        }
        mailbox.known_only = v["known_only"].as_bool();
        Some(mailbox)
    }

    pub fn known_only(&self) -> bool {
        self.known_only.unwrap_or(self.kind == Kind::User)
    }

    pub fn upsert(&self, id: String, facts: Map<String, Value>, attachment_error: Option<String>) -> Change {
        if self.known_only() { Change::KnownOnly { id, facts, attachment_error } } else { Change::Upsert { id, facts } }
    }

    pub fn effective_folders(&self, options: &Map<String, Value>) -> Vec<&'static str> {
        let allowed = mail::folders(options);
        mail::FOLDERS.iter().filter(|(name, graph)| {
            allowed.contains(graph) && self.folders.as_ref().is_none_or(|folders| folders.iter().any(|folder| folder == name))
        }).map(|(name, _)| *name).collect()
    }
    /// The position key of one of its streams.
    pub fn key(&self, sub: &str) -> String {
        if self.bare_ids {
            sub.to_string()
        } else {
            format!("{}:{}", self.address, sub)
        }
    }
    /// A provider id: unique across the mailboxes of one entity.
    pub fn pid(&self, raw: &str) -> String {
        if self.bare_ids {
            raw.to_string()
        } else {
            format!("{}|{}", self.address, raw)
        }
    }
}

/// The mailboxes of a settings file: `mailboxes`, or (settings from before) `mailbox`.
pub fn mailboxes_of(v: &Value) -> Vec<Mailbox> {
    if let Some(list) = v.get("mailboxes").and_then(|m| m.as_array()) {
        return list.iter().filter_map(Mailbox::parse).collect();
    }
    v.get("mailbox").and_then(|m| m.as_str()).map(|m| m.trim().to_lowercase()).filter(|m| !m.is_empty()).map(|address| vec![Mailbox::new(address, Kind::User, None, true)]).unwrap_or_default()
}

/// How the connector gets its tokens.
#[derive(Clone, PartialEq)]
pub enum Auth {
    /// Client credentials of the business's own app registration.
    App { tenant_id: String, client_id: String, client_secret: String },
    /// A person's sign-in (device code); the refresh token is in the token store.
    SignIn { tenant: String, client_id: String },
}

/// The private settings of one connector entity.
#[derive(Clone, PartialEq)]
pub struct Settings {
    pub auth: Auth,
    pub mailboxes: Vec<Mailbox>,
    /// The first sync reads mail received from this date (YYYY-MM-DD) or time on.
    pub start_date: Option<String>,
    /// For tests: where the sign-in service and Graph are (default: Microsoft's).
    pub login_url: Option<String>,
    pub graph_url: Option<String>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let auth = match &self.auth {
            Auth::App { tenant_id, client_id, .. } => format!("app (tenant {}, client {}, secret hidden)", tenant_id, client_id),
            Auth::SignIn { tenant, client_id } => format!("signin (tenant {}, client {})", tenant, client_id),
        };
        f.debug_struct("Settings").field("auth", &auth).field("mailboxes", &self.mailboxes).field("start_date", &self.start_date).finish()
    }
}

/// Where sign-in happens, from the settings (whatever `auth` is).
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub login: String,
    pub graph: String,
    pub tenant: String,
    pub client_id: String,
}

/// The sign-in target of a settings file: its own client id, else the
/// built-in one. Without either, sign-in is not possible, and the words say why.
pub fn target_of(v: &Value) -> Result<Target, String> {
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
    let client_id = text("signin_client_id").unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string());
    if client_id.is_empty() {
        return Err("sign-in needs a Microsoft app ID: no Microsoft app (client id) is set yet; enter it under Connection".into());
    }
    Ok(Target {
        login: text("login_url").unwrap_or_else(|| LOGIN.into()).trim_end_matches('/').to_string(),
        graph: text("graph_url").unwrap_or_else(|| GRAPH.into()).trim_end_matches('/').to_string(),
        tenant: text("signin_tenant").unwrap_or_else(|| DEFAULT_TENANT.into()),
        client_id,
    })
}

/// The mode of a settings file: `auth`, or, without it, `app` when it holds
/// an app registration (settings saved before sign-in existed) and `signin`
/// otherwise (a new connection).
pub fn auth_mode(v: &Value) -> &'static str {
    match v.get("auth").and_then(|a| a.as_str()) {
        Some("signin") => "signin",
        Some(_) => "app",
        None if ["tenant_id", "client_id", "client_secret"].iter().any(|k| v.get(*k).and_then(|x| x.as_str()).is_some_and(|x| !x.is_empty())) => "app",
        None => "signin",
    }
}

impl Settings {
    /// From the JSON of a settings file. Mailboxes may still be missing (a
    /// sign-in comes before choosing them).
    pub fn parse(v: &Value) -> Result<Settings, String> {
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|x| x.trim().to_string()).unwrap_or_default();
        let opt = |k: &str| Some(text(k)).filter(|x| !x.is_empty());
        let auth = if auth_mode(v) == "signin" {
            let t = target_of(v)?;
            Auth::SignIn { tenant: t.tenant, client_id: t.client_id }
        } else {
            let s = Auth::App { tenant_id: text("tenant_id"), client_id: text("client_id"), client_secret: v.get("client_secret").and_then(|x| x.as_str()).unwrap_or_default().to_string() };
            if let Auth::App { tenant_id, client_id, client_secret } = &s {
                let missing: Vec<&str> = [("tenant_id", tenant_id), ("client_id", client_id), ("client_secret", client_secret)].iter().filter(|(_, v)| v.is_empty()).map(|(k, _)| *k).collect();
                if !missing.is_empty() {
                    return Err(format!("the connector settings are missing {}", missing.join(", ")));
                }
            }
            s
        };
        let s = Settings { auth, mailboxes: mailboxes_of(v), start_date: opt("start_date"), login_url: opt("login_url"), graph_url: opt("graph_url") };
        if let Some(d) = &s.start_date {
            start_time(d).ok_or_else(|| format!("start_date must be a date (YYYY-MM-DD) or a date and time with a time zone, not `{}`", d))?;
        }
        Ok(s)
    }
    pub fn login(&self) -> &str {
        self.login_url.as_deref().unwrap_or(LOGIN).trim_end_matches('/')
    }
    pub fn graph(&self) -> &str {
        self.graph_url.as_deref().unwrap_or(GRAPH).trim_end_matches('/')
    }
    pub fn user_path(&self, address: &str) -> String {
        format!("{}/users/{}", self.graph(), crate::path_encode(address))
    }
    pub fn group_path(&self, group_id: &str) -> String {
        format!("{}/groups/{}", self.graph(), crate::path_encode(group_id))
    }
}

/// `2026-12-01` (midnight UTC) or a date and time with a zone, as Graph's filter wants it.
pub fn start_time(s: &str) -> Option<String> {
    let s = s.trim();
    if s.len() == 10 && crate::is_iso_date(s) {
        return Some(format!("{}T00:00:00Z", s));
    }
    basewright_expr::normalize_datetime(s)
}

/// What went wrong talking to Microsoft, in words safe to show.
#[derive(Debug, Clone, PartialEq)]
pub enum GErr {
    /// Sign-in refused or not reachable: the words say why.
    SignIn(String),
    /// The saved sign-in is no longer accepted: a person must sign in again.
    Reconnect(String),
    /// No one has signed in yet.
    NotConnected,
    /// Still 429 or 503 after waiting.
    Throttled,
    /// Another HTTP status, with Graph's error code if it gave one.
    Status(u16, String),
    /// The service could not be reached.
    Network(String),
    /// This host could not keep a change (its database, its file store).
    Host(String),
}

/// The words a stopped sync gives when the saved sign-in is refused; the
/// server looks for them to show "reconnect needed".
pub const RECONNECT: &str = "reconnect: sign in again";

/// The words when the sign-in service gave no usable answer (not a refusal).
pub const SIGN_IN_UNREACHABLE: &str = "the Microsoft sign-in service could not be reached";

impl GErr {
    pub fn words(&self) -> String {
        match self {
            GErr::SignIn(w) => format!("sign-in failed: {}", w),
            GErr::Reconnect(w) => format!("{} ({})", RECONNECT, w),
            GErr::NotConnected => "not connected: sign in with Microsoft".into(),
            GErr::Throttled => "Microsoft Graph is busy (throttled); the next run continues from here".into(),
            GErr::Status(403, code) => format!("Microsoft refused access to this item (403{})", if code.is_empty() { String::new() } else { format!(" {}", code) }),
            GErr::Status(c, code) if code.is_empty() => format!("Microsoft Graph answered {}", c),
            GErr::Status(c, code) => format!("Microsoft Graph answered {} ({})", c, code),
            GErr::Network(k) => format!("Microsoft could not be reached ({})", k),
            GErr::Host(w) => w.clone(),
        }
    }
    /// Microsoft gave no answer at all (nothing was refused): worth trying again later.
    pub fn unreachable(&self) -> bool {
        match self {
            GErr::Network(_) => true,
            GErr::SignIn(w) => w.starts_with(SIGN_IN_UNREACHABLE),
            _ => false,
        }
    }
    /// Microsoft no longer knows the saved place in a folder (a delta link has
    /// no promised lifetime): the folder must be read afresh.
    pub fn place_lost(&self) -> bool {
        match self {
            GErr::Status(410, _) => true,
            GErr::Status(400..=409, code) => ["syncstatenotfound", "resyncrequired"].contains(&code.to_lowercase().as_str()),
            _ => false,
        }
    }
    /// Does it stop the whole pull (rather than only the item it was about)?
    pub fn stops_pull(&self) -> bool {
        // a 403 on one message or attachment is that message's; lost permission shows on the page request
        matches!(self, GErr::SignIn(_) | GErr::Reconnect(_) | GErr::NotConnected | GErr::Throttled | GErr::Network(_) | GErr::Host(_) | GErr::Status(401, _))
    }
}

/// The start of a sign-in: what the person types, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// One poll of a sign-in in progress.
#[derive(Clone, Debug, PartialEq)]
pub enum Poll {
    Pending,
    SlowDown,
    Declined,
    Expired,
    Done { refresh_token: String, access_token: String, scopes: String, tid: Option<String> },
    Failed(String),
}

/// A mailbox that cannot be chosen: a short code and plain words.
pub type Refused = (&'static str, String);

pub fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// A form POST to the sign-in service. `Err(body)`: refused; `Err(String)`:
/// no usable answer, saying why (a network fault, or an answer that was
/// not a sign-in result), safe to show and to log.
/// A network fault is tried once more on a new connection: asking for a
/// token twice is harmless. `allow` is asked before each try.
pub async fn token_request<H: Http>(http: &H, url: &str, form: &[(&str, &str)], allow: Option<&dyn Fn() -> bool>) -> Result<Value, Value> {
    let allowed = || if allow.is_some_and(|allow| !allow()) { Err(json!("the calendar request was deferred")) } else { Ok(()) };
    allowed()?;
    let answer = match http.post_form(url, form).await {
        Err(_) => {
            allowed()?;
            http.post_form(url, form).await
        }
        ok => ok,
    }.map_err(|why| json!(why))?;
    let status = answer.status;
    let body = answer.body.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if status < 400 {
        return body.ok_or_else(|| json!(format!("it answered {} without a sign-in result", status)));
    }
    if (400..500).contains(&status) && status != 429 {
        if let Some(body) = body.filter(|b| b["error"].as_str().is_some()) {
            return Err(body);
        }
    }
    Err(json!(format!("it answered {} without a sign-in result", status)))
}

/// Asks Microsoft for a code for a person to type at `verification_uri`.
pub async fn device_start<H: Http>(http: &H, t: &Target, scopes: &str) -> Result<DeviceCode, String> {
    let url = format!("{}/{}/oauth2/v2.0/devicecode", t.login, crate::path_encode(&t.tenant));
    let v = token_request(http, &url, &[("client_id", t.client_id.as_str()), ("scope", scopes)], None).await.map_err(|b| match b {
        Value::String(why) => unreachable_words(&why),
        b => format!("Microsoft refused to start the sign-in: {}", sign_in_words(&b)),
    })?;
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from).filter(|x| !x.is_empty());
    let num = |k: &str, d: u64| v.get(k).and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).unwrap_or(d);
    Ok(DeviceCode {
        device_code: text("device_code").ok_or("Microsoft gave no sign-in code")?,
        user_code: text("user_code").ok_or("Microsoft gave no sign-in code")?,
        verification_uri: text("verification_uri").unwrap_or_else(|| "https://microsoft.com/devicelogin".into()),
        expires_in: num("expires_in", 900),
        interval: num("interval", 5),
    })
}

/// Asks once whether the person has signed in.
pub async fn device_poll<H: Http>(http: &H, t: &Target, device_code: &str) -> Poll {
    let url = format!("{}/{}/oauth2/v2.0/token", t.login, crate::path_encode(&t.tenant));
    let form = [("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("client_id", t.client_id.as_str()), ("device_code", device_code)];
    match token_request(http, &url, &form, None).await {
        Ok(v) => {
            let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
            if text("refresh_token").is_empty() || text("access_token").is_empty() {
                return Poll::Failed("Microsoft gave no lasting sign-in (offline_access was not granted)".into());
            }
            Poll::Done {
                refresh_token: text("refresh_token"), access_token: text("access_token"),
                scopes: scope_with_offline(&text("scope")), tid: response_tenant(&v),
            }
        }
        Err(Value::String(_)) => Poll::Pending,
        Err(b) => match b.get("error").and_then(|e| e.as_str()).unwrap_or("") {
            "authorization_pending" => Poll::Pending,
            "slow_down" => Poll::SlowDown,
            "authorization_declined" => Poll::Declined,
            "expired_token" | "bad_verification_code" => Poll::Expired,
            _ => Poll::Failed(sign_in_words(&b)),
        },
    }
}

// Read claims only from tokens received directly from the configured OAuth
// server in response to our token request. Graph access tokens can be opaque.
pub fn response_tenant(response: &Value) -> Option<String> {
    ["id_token", "access_token"].into_iter().find_map(|key| {
        let mut parts = response[key].as_str()?.split('.');
        let (header, payload, signature) = (parts.next()?, parts.next()?, parts.next()?);
        if header.is_empty() || signature.is_empty() || parts.next().is_some() {
            return None;
        }
        let claims: Value = serde_json::from_slice(&crate::push::b64url_decode(payload)?).ok()?;
        let tid = claims["tid"].as_str()?;
        is_tenant_id(tid).then(|| tid.to_ascii_lowercase())
    })
}

/// A tenant's own id (a UUID), not one of its domain names.
pub fn is_tenant_id(tid: &str) -> bool {
    let mut groups = tid.split('-');
    [8, 4, 4, 4, 12].into_iter().all(|len| {
        groups.next().is_some_and(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }) && groups.next().is_none()
}

pub async fn refresh_request<H: Http>(http: &H, url: &str, client_id: &str, refresh: &str, scopes: &str, allow: Option<&dyn Fn() -> bool>) -> Result<Value, Value> {
    token_request(http, url, &[("client_id", client_id), ("grant_type", "refresh_token"), ("refresh_token", refresh), ("scope", scopes)], allow).await
}

pub fn rotated_sign_in(saved: &Value, response: &Value) -> Value {
    let mut next = saved.clone();
    if let Some(rotated) = response["refresh_token"].as_str().filter(|r| !r.is_empty()) {
        next["refresh_token"] = json!(rotated);
    }
    if let Some(scopes) = response["scope"].as_str() {
        next["scopes"] = json!(scope_with_offline(scopes));
    }
    next
}

/// An access token and how long to use it: until five minutes before it
/// expires, or half its life if shorter.
pub fn access_token(v: &Value) -> Option<(String, Duration)> {
    let token = v["access_token"].as_str().filter(|t| !t.is_empty())?;
    let life = expires_in(v);
    Some((token.into(), Duration::from_secs(life.saturating_sub(300).max(life / 2))))
}

pub fn expires_in(v: &Value) -> u64 {
    v.get("expires_in").and_then(|e| e.as_u64().or_else(|| e.as_str().and_then(|s| s.parse().ok()))).unwrap_or(3600)
}

/// The scopes to ask for on refresh: what was granted (Graph names them in
/// full URLs or short), keeping `offline_access`.
pub fn scope_with_offline(granted: &str) -> String {
    let mut out: Vec<String> = granted.split_whitespace().map(|x| x.trim_start_matches("https://graph.microsoft.com/").to_string()).filter(|x| !x.is_empty()).collect();
    if !out.iter().any(|x| x == "offline_access") {
        out.push("offline_access".into());
    }
    out.join(" ")
}

/// An item-level outcome: an error that is only this item's becomes a failed
/// item (asked for again next pull); one that stops the pull is returned.
pub fn item_change(id: &str, r: Result<Change, GErr>) -> Result<Change, GErr> {
    match r {
        Ok(c) => Ok(c),
        Err(e) if e.stops_pull() => Err(e),
        Err(e) => Ok(Change::Failed { id: id.to_string(), error: e.words() }),
    }
}

pub fn codes_of(body: &Value) -> (Vec<u64>, String) {
    let codes: Vec<u64> = body.get("error_codes").and_then(|c| c.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
    (codes, body.get("error_description").and_then(|d| d.as_str()).unwrap_or("").to_string())
}

/// The words for no usable answer from the sign-in service, with why, so a
/// failed send says whether the name, the connection or the answer failed.
pub fn unreachable_words(why: &str) -> String {
    format!("{} ({})", SIGN_IN_UNREACHABLE, why)
}

/// Sign-in errors in words, by their AADSTS code; never the description itself.
pub fn sign_in_words(body: &Value) -> String {
    let (codes, desc) = codes_of(body);
    let has = |n: u64| codes.contains(&n) || desc.contains(&format!("AADSTS{}:", n));
    if has(90002) || has(900023) {
        "the tenant id was not found".into()
    } else if has(700016) {
        "the client id (application id) was not found in that tenant".into()
    } else if has(7000215) || has(7000222) || has(7000216) {
        "the client secret is wrong or has expired".into()
    } else if has(7000218) {
        "the app registration does not allow public client flows (turn on \"Allow public client flows\")".into()
    } else if has(53003) || has(530036) {
        "your organisation's Conditional Access policy blocks this sign-in; use an app registration instead (Advanced)".into()
    } else if has(65001) || has(90094) || has(90095) {
        "an administrator must approve this app for your organisation first".into()
    } else {
        let e: String = body.get("error").and_then(|e| e.as_str()).unwrap_or("unknown").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(60).collect();
        format!("Microsoft refused the sign-in ({})", e)
    }
}

/// Why Microsoft refused a saved sign-in, in words (`refresh_token` grant).
pub fn refresh_words(body: &Value) -> String {
    let (codes, desc) = codes_of(body);
    let has = |n: u64| codes.contains(&n) || desc.contains(&format!("AADSTS{}:", n));
    if has(50173) || has(50133) {
        "the password was changed or reset".into()
    } else if has(70008) || has(700082) {
        "the sign-in expired after a long time unused".into()
    } else if has(50076) || has(50079) || has(50078) {
        "a multi-factor sign-in is required again".into()
    } else if has(65001) {
        "the permission for this app was withdrawn".into()
    } else if has(53003) || has(530036) || has(70043) {
        "the organisation's Conditional Access policy refused it".into()
    } else {
        "Microsoft no longer accepts the saved sign-in".into()
    }
}

/// An address that is an email, lower-cased; anything else (Exchange's
/// legacy DN for internal senders, `/O=EXCHANGELABS/...`, or none) is None.
pub fn email(v: Option<&Value>) -> Option<String> {
    v.and_then(|a| a.as_str()).map(|a| a.trim().to_lowercase()).filter(|a| crate::is_email(a))
}

pub fn addresses(v: Option<&Value>) -> Value {
    let list: Vec<String> = v.and_then(|v| v.as_array()).into_iter().flatten().filter_map(|r| email(r.pointer("/emailAddress/address"))).collect();
    if list.is_empty() {
        Value::Null
    } else {
        json!(list.join(", "))
    }
}

pub fn cut(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Is this the mailbox's own copy of a mail it sent, wherever it lies now? It
/// is from this address and was never delivered: a mail to oneself has a
/// second copy that was, and that one names the servers it came through.
pub fn sent_copy(m: &Value, address: &str) -> bool {
    let delivered = m["internetMessageHeaders"].as_array().into_iter().flatten().any(|h| h["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("Received")));
    !delivered && email(m.pointer("/from/emailAddress/address")).is_some_and(|from| from.eq_ignore_ascii_case(address))
}

/// The facts of a message (without its attachments), as found in `folder`.
pub fn facts_of(folder: &str, m: &Value) -> Map<String, Value> {
    let s = |p: &str| m.pointer(p).and_then(|v| v.as_str()).filter(|v| !v.is_empty()).map(|v| json!(v)).unwrap_or(Value::Null);
    let sent = folder == "sentitems";
    let text = cut(m.pointer("/body/content").and_then(|c| c.as_str()).unwrap_or(""), TEXT_MAX);
    let header = |name: &str| {
        m.get("internetMessageHeaders").and_then(|h| h.as_array()).into_iter().flatten().find(|h| h.get("name").and_then(|n| n.as_str()).map(|n| n.eq_ignore_ascii_case(name)).unwrap_or(false)).and_then(|h| h.get("value").and_then(|v| v.as_str())).map(|v| v.trim().to_string())
    };
    let auto = header("Auto-Submitted").is_some_and(|v| !v.eq_ignore_ascii_case("no"))
        || header("X-Auto-Response-Suppress").is_some()
        || header("X-Basewright-Automated").is_some_and(|v| v.eq_ignore_ascii_case("yes"))
        || header("Precedence").is_some_and(|v| ["bulk", "auto_reply", "list"]
            .iter().any(|kind| v.eq_ignore_ascii_case(kind)));
    // received time in the Inbox, sent time in Sent Items
    let at = if sent { Some(s("/sentDateTime")).filter(|v| !v.is_null()).unwrap_or_else(|| s("/receivedDateTime")) } else { s("/receivedDateTime") };
    let mut f = Map::new();
    f.insert("subject".into(), s("/subject"));
    f.insert("text".into(), if text.is_empty() { Value::Null } else { json!(text) });
    f.insert("preview".into(), s("/bodyPreview"));
    f.insert("from".into(), email(m.pointer("/from/emailAddress/address")).map(Value::String).unwrap_or(Value::Null));
    f.insert("from_name".into(), s("/from/emailAddress/name"));
    f.insert("to".into(), addresses(m.get("toRecipients")));
    f.insert("cc".into(), addresses(m.get("ccRecipients")));
    f.insert("at".into(), at);
    f.insert("direction".into(), json!(if sent { "OUT" } else { "IN" }));
    f.insert("thread".into(), s("/conversationId"));
    f.insert("internet_message_id".into(), s("/internetMessageId"));
    // Existing contracts store mappings to this connector fact.
    f.insert("keelson_send".into(), if sent { json!(send_tag(m)) } else { Value::Null });
    f.insert("has_attachments".into(), json!(m.get("hasAttachments").and_then(|h| h.as_bool()).unwrap_or(false)));
    f.insert("auto_reply".into(), json!(auto));
    f.insert("list_mail".into(), json!(["List-Id", "List-Post", "List-Unsubscribe"].iter().any(|name| header(name).is_some())));
    f.insert("web_link".into(), s("/webLink"));
    f
}

/// The facts of a group post (`t`: its thread). A post has no subject (the
/// thread's topic is used), no internet message id, no headers (so
/// `auto_reply` and `list_mail` are always false), no web link and no To or
/// Cc of its own (the thread's are used). It is always IN.
pub fn post_facts(t: &Value, p: &Value) -> Map<String, Value> {
    let s = |v: &Value, ptr: &str| v.pointer(ptr).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(|x| json!(x)).unwrap_or(Value::Null);
    let text = cut(p.pointer("/body/content").and_then(|c| c.as_str()).unwrap_or(""), TEXT_MAX);
    let who = if p.pointer("/sender/emailAddress").is_some() { "/sender/emailAddress" } else { "/from/emailAddress" };
    let mut f = Map::new();
    f.insert("subject".into(), s(t, "/topic"));
    f.insert("preview".into(), if text.trim().is_empty() { Value::Null } else { json!(cut(text.trim(), 255)) });
    f.insert("text".into(), if text.is_empty() { Value::Null } else { json!(text) });
    f.insert("from".into(), email(p.pointer(&format!("{}/address", who))).map(Value::String).unwrap_or(Value::Null));
    f.insert("from_name".into(), s(p, &format!("{}/name", who)));
    f.insert("to".into(), addresses(t.get("toRecipients")));
    f.insert("cc".into(), addresses(t.get("ccRecipients")));
    f.insert("at".into(), s(p, "/receivedDateTime"));
    f.insert("direction".into(), json!("IN"));
    let thread = s(p, "/conversationId");
    f.insert("thread".into(), if thread.is_null() { s(t, "/id") } else { thread });
    f.insert("internet_message_id".into(), Value::Null);
    f.insert("has_attachments".into(), json!(p.get("hasAttachments").and_then(|h| h.as_bool()).unwrap_or(false)));
    f.insert("auto_reply".into(), json!(false));
    f.insert("list_mail".into(), json!(false));
    f.insert("web_link".into(), Value::Null);
    f
}

/// The streams of an entity: each user mailbox's folders, each group.
pub fn streams<'a>(s: &'a Settings, options: &Map<String, Value>) -> Vec<(&'a Mailbox, &'static str)> {
    let mut out = vec![];
    for mb in &s.mailboxes {
        match mb.kind {
            Kind::User => {
                let folders = mb.effective_folders(options);
                out.extend(mail::FOLDERS.iter().filter(|(name, _)| folders.contains(name)).map(|(_, graph)| (mb, *graph)));
            }
            Kind::Group => out.push((mb, "group")),
        }
    }
    out
}

pub fn mailbox_for_id<'a>(s: &'a Settings, id: &'a str) -> Option<(&'a Mailbox, &'a str)> {
    match id.split_once('|') {
        Some((addr, raw)) => s.mailboxes.iter().find(|m| !m.bare_ids && m.address == addr).map(|m| (m, raw)),
        None => s.mailboxes.iter().find(|m| m.bare_ids).map(|m| (m, id)),
    }
}

// ---- what sending leaves on a mail, which reading looks for

pub const SEND_SCOPE: &str = "Mail.Send.Shared";
// The property name is stored on sent items and used to reconcile existing sends.
pub const SENT_PROPERTY_ID: &str = "String {00020386-0000-0000-C000-000000000046} Name X-Keelson-Send";

/// Graph cannot list Send As rights. These are the addresses an owner can choose. A sign-in may use its own account
/// and the user mailboxes it reads. An app registration has no account: its
/// senders are the user mailboxes it reads and those an owner names in
/// `send_from`; Microsoft limits it to the mailboxes its admin allowed.
pub fn can_send_from(raw: &Value, token: Option<&Value>) -> Vec<String> {
    let mailboxes = mailboxes_of(raw);
    let app = auth_mode(raw) == "app";
    let account = token.filter(|_| !app).and_then(|t| t.pointer("/account/address")).and_then(Value::as_str);
    let named = raw["send_from"].as_array().filter(|_| app).into_iter().flatten().filter_map(Value::as_str);
    let mut list = vec![];
    for address in account.into_iter().chain(named).chain(mailboxes.iter().filter(|m| m.kind == Kind::User).map(|m| m.address.as_str())) {
        if address_ok(address) && !mailboxes.iter().any(|m| m.kind == Kind::Group && m.address.eq_ignore_ascii_case(address)) {
            let address = address.to_ascii_lowercase();
            if !list.contains(&address) { list.push(address); }
        }
    }
    list
}

pub fn address_ok(address: &str) -> bool {
    is_email(address) && !address.chars().any(|c| c.is_control() || ",;<>".contains(c))
}

pub fn scope_allows_send(token: &Value) -> bool {
    token["scopes"].as_str().is_some_and(|scopes| scopes.split_whitespace().any(|s| {
        s.trim_start_matches("https://graph.microsoft.com/").eq_ignore_ascii_case(SEND_SCOPE)
    }))
}

pub fn named_value<'a>(item: &'a Value, list: &str, key: &str, name: &str) -> Option<&'a str> {
    item[list].as_array()?.iter().find_map(|v| {
        if !v[key].as_str()?.eq_ignore_ascii_case(name) { return None; }
        v["value"].as_str().map(str::trim).filter(|s| !s.is_empty())
    })
}

pub fn header<'a>(item: &'a Value, name: &str) -> Option<&'a str> {
    named_value(item, "internetMessageHeaders", "name", name)
}

pub fn property<'a>(item: &'a Value, id: &str) -> Option<&'a str> {
    named_value(item, "singleValueExtendedProperties", "id", id)
}

pub fn send_tag(item: &Value) -> Option<&str> {
    property(item, SENT_PROPERTY_ID).or_else(|| header(item, TAG_HEADER))
}

pub fn expand_property(id: &str) -> String {
    path_encode(&format!("singleValueExtendedProperties($filter=id eq '{}')", id))
}
