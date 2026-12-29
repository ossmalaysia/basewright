//! The puller for `microsoft365.mail`: reads mailboxes through Microsoft
//! Graph and hands the framework one page at a time (basewright_core::connectors).
//! The description (facts, options) is in basewright-core; this is only the part
//! that talks to Microsoft.
//!
//! Two ways to get a token (`auth` in the settings):
//! - `signin` (the default for a new connection): a person signs in with the
//!   OAuth 2.0 device authorization grant. This app is a public client: no
//!   secret. The refresh token is kept in `<Entity>.token.json` beside the
//!   settings (0600), rotated on every refresh and saved before the new access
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
use basewright_core::connectors::microsoft365_mail::{self as mail, ATTACHMENT_MAX, TEXT_MAX};
use basewright_core::connectors::{Batch, Change, Filed, Puller, KNOWN_REQUIRED};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[path = "connector_m365_send.rs"]
mod send;
#[path = "connector_m365_personal.rs"]
pub(crate) mod personal;
pub use send::{can_send_from, SEND_SCOPE};
pub use mail::NAME;

const LOGIN: &str = "https://login.microsoftonline.com";
const GRAPH: &str = "https://graph.microsoft.com/v1.0";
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
/// folders keeps its id) and the body as plain text; and a page size.
pub const PREFER: &str = "IdType=\"ImmutableId\", outlook.body-content-type=\"text\", odata.maxpagesize=50";
/// The properties read from a delta page.
pub const SELECT: &str = "subject,bodyPreview,from,toRecipients,ccRecipients,receivedDateTime,sentDateTime,conversationId,internetMessageId,webLink,hasAttachments,parentFolderId";
/// What a GET by id adds: the plain body and the internet headers.
const DETAIL: &str = "body,internetMessageHeaders";
/// A response body larger than this is refused (a 25 MB attachment is about 34 MB in base64).
const BODY_MAX: u64 = 40 * 1024 * 1024;
/// Posts of a group taken by one page (the oldest first).
pub const GROUP_POSTS: usize = 25;
/// Pages of a group's threads listed by one page, newest first, down to the watermark.
const GROUP_THREAD_PAGES: usize = 40;
/// Pages of one thread's posts read by one page.
const GROUP_POST_PAGES: usize = 10;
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
    fn new(address: String, kind: Kind, group_id: Option<String>, bare_ids: bool) -> Self {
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

    fn parse(v: &Value) -> Option<Mailbox> {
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

    fn upsert(&self, id: String, facts: Map<String, Value>, attachment_error: Option<String>) -> Change {
        if self.known_only() { Change::KnownOnly { id, facts, attachment_error } } else { Change::Upsert { id, facts } }
    }

    pub fn effective_folders(&self, options: &Map<String, Value>) -> Vec<&'static str> {
        let allowed = mail::folders(options);
        mail::FOLDERS.iter().filter(|(name, graph)| {
            allowed.contains(graph) && self.folders.as_ref().is_none_or(|folders| folders.iter().any(|folder| folder == name))
        }).map(|(name, _)| *name).collect()
    }
    /// The position key of one of its streams.
    fn key(&self, sub: &str) -> String {
        if self.bare_ids {
            sub.to_string()
        } else {
            format!("{}:{}", self.address, sub)
        }
    }
    /// A provider id: unique across the mailboxes of one entity.
    fn pid(&self, raw: &str) -> String {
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
    fn login(&self) -> &str {
        self.login_url.as_deref().unwrap_or(LOGIN).trim_end_matches('/')
    }
    fn graph(&self) -> &str {
        self.graph_url.as_deref().unwrap_or(GRAPH).trim_end_matches('/')
    }
    fn user_path(&self, address: &str) -> String {
        format!("{}/users/{}", self.graph(), basewright_core::path_encode(address))
    }
    fn group_path(&self, group_id: &str) -> String {
        format!("{}/groups/{}", self.graph(), basewright_core::path_encode(group_id))
    }
}

/// Where an entity's settings file is: `<data dir>/connectors/<Entity>.json`.
pub fn settings_path(data_dir: &Path, entity: &str) -> PathBuf {
    data_dir.join("connectors").join(format!("{}.json", entity))
}

/// Where an entity's sign-in is kept: `<data dir>/connectors/<Entity>.token.json`.
/// A file of its own, so a change of settings can never overwrite a token
/// rotated meanwhile.
pub fn token_path(data_dir: &Path, entity: &str) -> PathBuf {
    data_dir.join("connectors").join(format!("{}.token.json", entity))
}

/// Reads an entity's settings, if it has a settings file. The file must be
/// a plain file readable by this user only (mode 0600).
#[cfg_attr(not(test), allow(dead_code))]
pub fn load(data_dir: &Path, entity: &str) -> Result<Option<Settings>, String> {
    read_raw(data_dir, entity)?.map(|v| Settings::parse(&v)).transpose()
}

/// The settings file as it is (with the generic `enabled` and
/// `interval_minutes` the server uses), checked as `load` checks it.
pub fn read_raw(data_dir: &Path, entity: &str) -> Result<Option<Value>, String> {
    read_private(&settings_path(data_dir, entity), entity, "settings")
}

/// The saved sign-in of an entity (refresh token, scopes, account), if any.
pub fn read_token(data_dir: &Path, entity: &str) -> Result<Option<Value>, String> {
    read_private(&token_path(data_dir, entity), entity, "sign-in")
}

/// Saves the sign-in, atomically and privately.
pub fn write_token(data_dir: &Path, entity: &str, v: &Value) -> Result<(), String> {
    check_entity(entity)?;
    crate::remote_access::ensure_dir(&data_dir.join("connectors")).map_err(|_| "cannot prepare the private connectors folder".to_string())?;
    crate::remote_access::write_private(&token_path(data_dir, entity), &v.to_string()).map_err(|_| "cannot save the sign-in".to_string())
}

/// Forgets the sign-in.
pub fn remove_token(data_dir: &Path, entity: &str) -> Result<(), String> {
    check_entity(entity)?;
    match std::fs::remove_file(token_path(data_dir, entity)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("cannot forget the sign-in".into()),
    }
}

fn check_entity(entity: &str) -> Result<(), String> {
    if entity.is_empty() || !entity.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("not an entity name".into());
    }
    Ok(())
}

pub(crate) fn read_private(path: &Path, entity: &str, what: &str) -> Result<Option<Value>, String> {
    check_entity(entity)?;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read the connector {} of {}: {}", what, entity, e)),
    };
    if !meta.is_file() {
        return Err(format!("the connector {} of {} must be a plain file", what, entity));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!("the connector {} of {} must be readable by this user only (mode 0600)", what, entity));
        }
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read the connector {} of {}: {}", what, entity, e))?;
    let v: Value = serde_json::from_str(&text).map_err(|_| format!("the connector {} of {} are not valid JSON", what, entity))?;
    Ok(Some(v))
}

/// `2026-12-01` (midnight UTC) or a date and time with a zone, as Graph's filter wants it.
pub(crate) fn start_time(s: &str) -> Option<String> {
    let s = s.trim();
    if s.len() == 10 && basewright_core::is_iso_date(s) {
        return Some(format!("{}T00:00:00Z", s));
    }
    basewright_expr::normalize_datetime(s)
}

/// What went wrong talking to Microsoft, in words safe to show.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum GErr {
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
}

/// The words a stopped sync gives when the saved sign-in is refused; the
/// server looks for them to show "reconnect needed".
pub const RECONNECT: &str = "reconnect: sign in again";

/// The words when the sign-in service gave no usable answer (not a refusal).
pub(crate) const SIGN_IN_UNREACHABLE: &str = "the Microsoft sign-in service could not be reached";

impl GErr {
    pub(crate) fn words(&self) -> String {
        match self {
            GErr::SignIn(w) => format!("sign-in failed: {}", w),
            GErr::Reconnect(w) => format!("{} ({})", RECONNECT, w),
            GErr::NotConnected => "not connected: sign in with Microsoft".into(),
            GErr::Throttled => "Microsoft Graph is busy (throttled); the next run continues from here".into(),
            GErr::Status(403, code) => format!("Microsoft refused access to this item (403{})", if code.is_empty() { String::new() } else { format!(" {}", code) }),
            GErr::Status(c, code) if code.is_empty() => format!("Microsoft Graph answered {}", c),
            GErr::Status(c, code) => format!("Microsoft Graph answered {} ({})", c, code),
            GErr::Network(k) => format!("Microsoft could not be reached ({})", k),
        }
    }
    /// Microsoft gave no answer at all (nothing was refused): worth trying again later.
    pub(crate) fn unreachable(&self) -> bool {
        match self {
            GErr::Network(_) => true,
            GErr::SignIn(w) => w.starts_with(SIGN_IN_UNREACHABLE),
            _ => false,
        }
    }
    /// Microsoft no longer knows the saved place in a folder (a delta link has
    /// no promised lifetime): the folder must be read afresh.
    fn place_lost(&self) -> bool {
        match self {
            GErr::Status(410, _) => true,
            GErr::Status(400..=409, code) => ["syncstatenotfound", "resyncrequired"].contains(&code.to_lowercase().as_str()),
            _ => false,
        }
    }
    /// Does it stop the whole pull (rather than only the item it was about)?
    fn stops_pull(&self) -> bool {
        // a 403 on one message or attachment is that message's; lost permission shows on the page request
        matches!(self, GErr::SignIn(_) | GErr::Reconnect(_) | GErr::NotConnected | GErr::Throttled | GErr::Network(_) | GErr::Status(401, _))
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

/// Where the settings and the sign-in come from.
#[cfg_attr(not(test), allow(dead_code))]
enum Source {
    Dir(PathBuf),
    Fixed { settings: Value, token: Mutex<Option<Value>> },
}

/// The Microsoft 365 mail puller.
pub struct MailPuller {
    source: Source,
    pub(crate) personal: Option<personal::PersonalSending>,
    agent: ureq::Agent,
    /// For POSTs (sign-in, sending): keeps no idle connection, so each opens
    /// its own. ureq repeats a request on a pooled connection that has
    /// quietly died only for GET and the like, never a POST; such a POST
    /// can fail with "Network Error".
    pub(crate) poster: ureq::Agent,
    /// Access tokens by entity and credentials, until shortly before they expire.
    tokens: Mutex<HashMap<String, (String, Instant)>>,
    /// One refresh at a time, so two never race to save a rotated token.
    refreshing: Mutex<()>,
    /// Serialize token writes, allowing a new sign-in while a refresh is in flight.
    sign_in_write: Mutex<()>,
    /// The ids of Sent Items and Deleted Items, per mailbox.
    folder_ids: Mutex<HashMap<String, (String, String)>>,
    /// The longest wait for one Retry-After.
    pub max_wait: Duration,
    /// How many times a throttled request is sent in all.
    pub tries: u32,
    /// How much longer to wait between polls after `slow_down` (5 s; tests less).
    pub slow_down_step: Duration,
}

impl MailPuller {
    fn new(source: Source) -> MailPuller {
        MailPuller {
            source,
            personal: None,
            agent: agent(true),
            poster: agent(false),
            tokens: Mutex::default(),
            refreshing: Mutex::default(),
            sign_in_write: Mutex::default(),
            folder_ids: Mutex::default(),
            max_wait: Duration::from_secs(60),
            tries: 4,
            slow_down_step: Duration::from_secs(5),
        }
    }
    /// Reads each entity's settings from `<data_dir>/connectors/<Entity>.json`.
    pub fn from_dir(data_dir: PathBuf) -> MailPuller {
        let personal = personal::PersonalSending::new(&data_dir);
        let mut puller = MailPuller::new(Source::Dir(data_dir));
        puller.personal = Some(personal);
        puller
    }
    /// The same settings (a settings file's JSON) for every entity, with the
    /// sign-in kept in memory (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_settings(settings: Value) -> MailPuller {
        MailPuller::new(Source::Fixed { settings, token: Mutex::new(None) })
    }
    /// The same, signed in already (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_token(self, token: Value) -> MailPuller {
        if let Source::Fixed { token: t, .. } = &self.source {
            *t.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
        }
        self
    }

    fn raw(&self, entity: &str) -> Result<Value, String> {
        match &self.source {
            Source::Fixed { settings, .. } => Ok(settings.clone()),
            Source::Dir(d) => read_raw(d, entity)?.ok_or_else(|| format!("{} has no connector settings yet", entity)),
        }
    }

    pub fn settings(&self, entity: &str) -> Result<Settings, String> {
        Settings::parse(&self.raw(entity)?)
    }

    /// The saved sign-in (refresh token, scopes, account), if any.
    pub fn signed_in(&self, entity: &str) -> Result<Option<Value>, String> {
        match &self.source {
            Source::Fixed { token, .. } => Ok(token.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            Source::Dir(d) => read_token(d, entity),
        }
    }

    /// Personal senders belong to the tenant of the signed-in admin sending
    /// connector. A workspace with conflicting admin tenants has no single tenant.
    pub(crate) fn admin_tenant(&self, contract: &Value) -> Result<Option<String>, String> {
        let mut tenant = None;
        for (entity, def) in contract["entities"].as_object().into_iter().flatten() {
            if basewright_core::connectors::sending::connector_of(def) != Some(NAME) {
                continue;
            }
            let Some(saved) = self.signed_in(entity)? else { continue };
            let Some(tid) = saved["tid"].as_str().filter(|s| !s.is_empty()) else { continue };
            if auth_mode(&self.raw(entity)?) != "signin" {
                continue;
            }
            if tenant.as_deref().is_some_and(|current| current != tid) {
                return Ok(None);
            }
            tenant = Some(tid.to_owned());
        }
        Ok(tenant)
    }

    /// Saves a new sign-in and forgets the previous access tokens.
    pub fn save_sign_in(&self, entity: &str, v: &Value) -> Result<(), String> {
        let _one = self.sign_in_write.lock().unwrap_or_else(|e| e.into_inner());
        self.store_sign_in(entity, v)?;
        self.clear_tokens(entity);
        Ok(())
    }

    fn store_sign_in(&self, entity: &str, v: &Value) -> Result<(), String> {
        match &self.source {
            Source::Fixed { token, .. } => {
                *token.lock().unwrap_or_else(|e| e.into_inner()) = Some(v.clone());
                Ok(())
            }
            Source::Dir(d) => write_token(d, entity, v),
        }
    }

    /// Forgets a sign-in and the access tokens made from it.
    pub fn forget_sign_in(&self, entity: &str) -> Result<(), String> {
        let _one = self.sign_in_write.lock().unwrap_or_else(|e| e.into_inner());
        self.clear_tokens(entity);
        match &self.source {
            Source::Fixed { token, .. } => {
                *token.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Ok(())
            }
            Source::Dir(d) => remove_token(d, entity),
        }
    }

    /// Forgets the access tokens of an entity (a new sign-in was saved).
    fn clear_tokens(&self, entity: &str) {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| !k.starts_with(&format!("{}|", entity)));
    }

    fn token_key(entity: &str, s: &Settings) -> String {
        match &s.auth {
            Auth::App { tenant_id, client_id, .. } => format!("{}|app|{}|{}|{}", entity, s.login(), tenant_id, client_id),
            Auth::SignIn { tenant, client_id } => format!("{}|signin|{}|{}|{}", entity, s.login(), tenant, client_id),
        }
    }

    fn token(&self, entity: &str, s: &Settings) -> Result<String, GErr> {
        self.token_for(entity, s, None)
    }

    /// Refresh this saved sign-in even when its access token is still cached.
    pub(crate) fn check_sign_in(&self, entity: &str, checked: &Value) -> Result<(), GErr> {
        let s = self.settings(entity).map_err(GErr::SignIn)?;
        if !matches!(s.auth, Auth::SignIn { .. }) { return Err(GErr::NotConnected); }
        self.token_for(entity, &s, Some(checked)).map(|_| ())
    }

    fn token_for(&self, entity: &str, s: &Settings, checked: Option<&Value>) -> Result<String, GErr> {
        let key = MailPuller::token_key(entity, s);
        let cached = || self.tokens.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
            .filter(|(_, until)| Instant::now() < *until).map(|(t, _)| t.clone());
        if let Some(t) = checked.is_none().then(cached).flatten() { return Ok(t); }
        let _one = self.refreshing.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = checked.is_none().then(cached).flatten() { return Ok(t); }
        let v = match &s.auth {
            Auth::App { tenant_id, client_id, client_secret } => {
                let url = format!("{}/{}/oauth2/v2.0/token", s.login(), basewright_core::path_encode(tenant_id));
                let form = [("client_id", client_id.as_str()), ("client_secret", client_secret.as_str()), ("scope", "https://graph.microsoft.com/.default"), ("grant_type", "client_credentials")];
                self.token_request(&url, &form).map_err(|b| match b {
                    Value::String(why) => GErr::SignIn(unreachable_words(&why)),
                    b => GErr::SignIn(sign_in_words(&b)),
                })?
            }
            Auth::SignIn { tenant, client_id } => {
                let saved = self.signed_in(entity).map_err(|_| GErr::NotConnected)?.ok_or(GErr::NotConnected)?;
                let changed = || GErr::SignIn("the saved sign-in changed during the refresh".into());
                if checked.is_some_and(|t| t.get("connected_at") != saved.get("connected_at")) { return Err(changed()); }
                let refresh = saved.get("refresh_token").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).ok_or(GErr::NotConnected)?.to_string();
                let mut scopes = saved["scopes"].as_str().unwrap_or(BASE_SCOPES).to_string();
                if saved["tid"].is_null() && send::scope_allows_send(&saved)
                    && !scopes.split_whitespace().any(|s| s == "openid") {
                    scopes.push_str(" openid");
                }
                let url = format!("{}/{}/oauth2/v2.0/token", s.login(), basewright_core::path_encode(tenant));
                let answer = refresh_request(&self.poster, &url, client_id, &refresh, &scopes, None);
                let _write = self.sign_in_write.lock().unwrap_or_else(|e| e.into_inner());
                if self.signed_in(entity).map_err(GErr::SignIn)?.as_ref() != Some(&saved) { return Err(changed()); }
                let v = match answer {
                    Ok(v) => v,
                    Err(Value::String(why)) => return Err(GErr::SignIn(unreachable_words(&why))),
                    Err(body) => {
                        self.drop_token(entity, s);
                        return Err(GErr::Reconnect(refresh_words(&body)));
                    }
                };
                // the new refresh token is saved before its access token is used:
                // a crash between the two must never lose the only valid token
                let mut next = rotated_sign_in(&saved, &v);
                if saved["tid"].is_null() {
                    if let Some(tid) = response_tenant(&v) {
                        next["tid"] = json!(tid);
                    }
                }
                if next != saved {
                    self.store_sign_in(entity, &next).map_err(|_| GErr::SignIn("the new sign-in could not be saved".into()))?;
                }
                return self.cache_token(key, &v);
            }
        };
        self.cache_token(key, &v)
    }

    fn cache_token(&self, key: String, v: &Value) -> Result<String, GErr> {
        let (token, until) = access_token(v).ok_or_else(|| GErr::SignIn("the sign-in service gave no token".into()))?;
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).insert(key, (token.clone(), until));
        Ok(token)
    }

    pub(crate) fn token_request(&self, url: &str, form: &[(&str, &str)]) -> Result<Value, Value> {
        token_request(&self.poster, url, form, None)
    }

    fn drop_token(&self, entity: &str, s: &Settings) {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).remove(&MailPuller::token_key(entity, s));
    }

    /// A GET to Graph: with a token (a 401 gets a new one, once), both
    /// preferences, and waits on 429 and 503.
    fn get(&self, entity: &str, s: &Settings, url: &str) -> Result<Value, GErr> {
        serde_json::from_slice(&self.get_bytes(entity, s, url)?).map_err(|_| GErr::Status(200, "not JSON".into()))
    }

    /// The same GET, giving the body as it came (a file's bytes from `/$value`).
    fn get_bytes(&self, entity: &str, s: &Settings, url: &str) -> Result<Vec<u8>, GErr> {
        let mut refreshed = false;
        let mut sent = 0;
        loop {
            let token = self.token(entity, s)?;
            sent += 1;
            match self.agent.get(url).set("Authorization", &format!("Bearer {}", token)).set("Prefer", PREFER).call() {
                Ok(r) => return read_body(r),
                Err(ureq::Error::Status(401, _)) if !refreshed => {
                    self.drop_token(entity, s);
                    refreshed = true;
                }
                Err(ureq::Error::Status(429 | 503, r)) => {
                    if sent >= self.tries {
                        return Err(GErr::Throttled);
                    }
                    let wait = retry_after_seconds(&r).unwrap_or_else(|| Duration::from_secs(1 << sent.min(5)));
                    std::thread::sleep(wait.min(self.max_wait));
                }
                Err(ureq::Error::Status(c, r)) => {
                    let code = read_body(r).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.pointer("/error/code").and_then(|c| c.as_str()).map(String::from)).unwrap_or_default();
                    return Err(GErr::Status(c, code.chars().filter(|c| c.is_ascii_alphanumeric()).take(80).collect()));
                }
                Err(ureq::Error::Transport(t)) => return Err(GErr::Network(t.kind().to_string())),
            }
        }
    }

    // ---- signing in (device authorization grant)

    pub fn device_start(&self, t: &Target, scopes: &str) -> Result<DeviceCode, String> {
        device_start(&self.poster, t, scopes)
    }

    pub fn device_poll(&self, t: &Target, device_code: &str) -> Poll {
        device_poll(&self.poster, t, device_code)
    }

    /// The signed-in account: its name and address (`/me`).
    pub fn account(&self, t: &Target, access_token: &str) -> Result<(String, String), String> {
        let r = self.agent.get(&format!("{}/me?$select=displayName,mail,userPrincipalName", t.graph)).set("Authorization", &format!("Bearer {}", access_token)).call();
        let v: Value = match r {
            Ok(r) => read_body(r).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null),
            Err(_) => return Err("signed in, but the account could not be read".into()),
        };
        let name = v.get("displayName").and_then(|n| n.as_str()).unwrap_or_default().to_string();
        let address = v.get("mail").and_then(|m| m.as_str()).filter(|m| !m.is_empty()).or_else(|| v.get("userPrincipalName").and_then(|m| m.as_str())).unwrap_or_default().to_lowercase();
        Ok((name, address))
    }

    // ---- choosing mailboxes

    /// Which door a mailbox opens with: a user (ordinary or shared) mailbox,
    /// or a group. "Not allowed to look" is kept apart from "not found".
    pub fn detect(&self, entity: &str, s: &Settings, address: &str) -> Result<Mailbox, Refused> {
        let address = address.trim().to_lowercase();
        if !basewright_core::is_email(&address) {
            return Err(("invalid_address", format!("`{}` is not an email address", address)));
        }
        let stop = |e: GErr| ("unreachable", format!("{} could not be checked: {}", address, e.words()));
        let mut denied = false;
        match self.get(entity, s, &format!("{}/mailFolders/inbox?$select=id", s.user_path(&address))) {
            Ok(_) => return Ok(Mailbox::new(address, Kind::User, None, false)),
            Err(GErr::Status(403, _)) => denied = true,
            Err(GErr::Status(400 | 404, _)) => {}
            Err(e) if e.stops_pull() => return Err(stop(e)),
            Err(_) => {}
        }
        let needs_admin = || ("needs_admin", format!("{} is a Microsoft 365 group. Reading a group's mail needs an administrator to sign in once and approve group access.", address));
        let filter = basewright_core::path_encode(&format!("mail eq '{}'", address.replace('\'', "''")));
        let found = match self.get(entity, s, &format!("{}/groups?$select=id&$filter={}", s.graph(), filter)) {
            Ok(v) => v.pointer("/value/0/id").and_then(|i| i.as_str()).map(String::from),
            // Resolving an address to a group needs a group permission. Without it we were not
            // allowed to look, so this may be a group (Microsoft answers 403 for a group's inbox
            // too) or a shared mailbox the account has no rights to: say both, and offer the
            // administrator's sign-in.
            Err(GErr::Status(403, _)) => {
                return Err(("needs_admin", format!("{} cannot be opened with this sign-in yet. If it is a Microsoft 365 group, an administrator must sign in once to approve reading group mail. If it is a shared mailbox, ask for Full Access to it in Exchange.", address)))
            }
            Err(e) if e.stops_pull() => return Err(stop(e)),
            Err(_) => None,
        };
        if let Some(id) = found {
            return match self.get(entity, s, &format!("{}/conversations?$top=1", s.group_path(&id))) {
                Ok(_) => Ok(Mailbox::new(address, Kind::Group, Some(id), false)),
                Err(GErr::Status(403, _)) => Err(needs_admin()),
                Err(e) => Err(("unreadable", format!("{} is a group, but its conversations could not be read ({})", address, e.words()))),
            };
        }
        if denied {
            Err(("denied", format!("The signed-in account is not allowed to open {}. Ask for Full Access to it in Exchange, or sign in as an account that has it.", address)))
        } else {
            Err(("not_found", format!("No mailbox or group {} was found that the signed-in account can open. Check the address.", address)))
        }
    }

    /// The mailboxes the signed-in account may choose: its own first, then the
    /// Microsoft 365 groups it belongs to. Shared mailboxes cannot be listed
    /// by Microsoft Graph: they are typed.
    pub fn choices(&self, entity: &str, s: &Settings) -> Result<Value, String> {
        let me = self.get(entity, s, &format!("{}/me?$select=displayName,mail,userPrincipalName", s.graph())).map_err(|e| e.words())?;
        let own = me.get("mail").and_then(|m| m.as_str()).filter(|m| !m.is_empty()).or_else(|| me.get("userPrincipalName").and_then(|m| m.as_str())).unwrap_or_default().to_lowercase();
        let mut list = vec![json!({"address": own, "name": me.get("displayName").and_then(|n| n.as_str()).unwrap_or_default(), "kind": "user", "own": true})];
        let group_scopes = self.signed_in(entity).ok().flatten().and_then(|t| t.get("scopes").and_then(|x| x.as_str()).map(String::from)).map(|sc| sc.contains("Group-Conversation.Read.All")).unwrap_or(false);
        let mut groups_note = None;
        match self.get(entity, s, &format!("{}/me/memberOf?$select=id,displayName,mail,groupTypes&$top=100", s.graph())) {
            Ok(v) => {
                for g in v.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
                    let unified = g.get("groupTypes").and_then(|t| t.as_array()).map(|t| t.iter().any(|x| x == "Unified")).unwrap_or(false);
                    let Some(mail) = g.get("mail").and_then(|m| m.as_str()).filter(|m| !m.is_empty()) else { continue };
                    if !unified {
                        continue;
                    }
                    list.push(json!({"address": mail.to_lowercase(), "name": g.get("displayName").and_then(|n| n.as_str()).unwrap_or_default(), "kind": "group", "group_id": g.get("id"), "needs_admin": !group_scopes}));
                }
            }
            Err(e) if e.stops_pull() => return Err(e.words()),
            Err(_) => groups_note = Some("Your groups could not be listed with this sign-in; type a group's address to check it."),
        }
        if list.len() == 1 && groups_note.is_none() && !group_scopes {
            groups_note = Some("Microsoft 365 groups are listed only after an administrator has signed in once. Until then, type a group's address to check it.");
        }
        Ok(json!({"account": {"name": me.get("displayName"), "address": own}, "choices": list, "groups_note": groups_note,
            "shared_hint": "Shared mailboxes cannot be listed by Microsoft; type the address."}))
    }

    // ---- reading a user mailbox

    /// The ids of Sent Items and Deleted Items, read once per mailbox.
    fn folder_ids(&self, entity: &str, s: &Settings, mb: &Mailbox) -> Result<(String, String), GErr> {
        let key = s.user_path(&mb.address);
        if let Some(ids) = self.folder_ids.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(ids.clone());
        }
        let id = |name: &str| -> Result<String, GErr> {
            let v = self.get(entity, s, &format!("{}/mailFolders/{}?$select=id", key, name))?;
            Ok(v.get("id").and_then(|i| i.as_str()).unwrap_or_default().to_string())
        };
        let ids = (id("sentitems")?, id("deleteditems")?);
        self.folder_ids.lock().unwrap_or_else(|e| e.into_inner()).insert(key, ids.clone());
        Ok(ids)
    }

    /// The change for one message seen in `folder`'s delta (`detailed`: `m`
    /// is already the whole message, read by its id). The facts always come
    /// from the message read by its id, never from the delta entry.
    /// `filed`: the message already made its record; its attachments never
    /// change once received or sent, so they are not read again and their
    /// facts are left out (the fields stay as they are).
    #[allow(clippy::too_many_arguments)]
    fn message(&self, entity: &str, s: &Settings, mb: &Mailbox, folder: &str, m: &Value, detailed: bool, filed: Filed) -> Result<Change, GErr> {
        let raw = m.get("id").and_then(|i| i.as_str()).unwrap_or_default().to_string();
        let id = mb.pid(&raw);
        let m = if detailed {
            m.clone()
        } else {
            match self.get(entity, s, &self.by_id_url(s, mb, &raw)) {
                Ok(v) => v,
                // gone since the page was made
                Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
                Err(e) => return Err(e),
            }
        };
        let mut facts = facts_of(folder, &m);
        facts.insert("mailbox".into(), json!(mb.address));
        facts.insert("mailboxes".into(), json!(mb.address));
        if filed(&id) {
            return Ok(mb.upsert(id, facts, None));
        }
        let has_attachments = m["hasAttachments"].as_bool() == Some(true);
        self.mail_change(mb, id, facts, has_attachments.then(|| {
            let base = format!("{}/messages/{}/attachments", s.user_path(&mb.address), basewright_core::path_encode(&raw));
            (entity, s, base, false)
        }))
    }

    fn mail_change(&self, mb: &Mailbox, id: String, mut facts: Map<String, Value>, attachments: Option<(&str, &Settings, String, bool)>) -> Result<Change, GErr> {
        let mut names = None;
        let mut attachment_error = None;
        if let Some((entity, settings, base, post)) = attachments {
            match self.attachments(entity, settings, &base, post, &mut names) {
                Ok(files) => { facts.insert("attachments".into(), Value::Array(files)); }
                Err(e) if mb.known_only() && !e.stops_pull() => { attachment_error = Some(e.words()); }
                Err(e) => return Err(e),
            }
        } else {
            facts.insert("attachments".into(), Value::Null);
            names = Some(vec![]);
        }
        if let Some(names) = names {
            facts.insert("attachment_names".into(), if names.is_empty() { Value::Null } else { json!(names.join(", ")) });
        }
        Ok(mb.upsert(id, facts, attachment_error))
    }

    /// The file attachments kept (up to 25 MB each, not inline), and the names of all.
    ///
    /// `post`: a group post's. Microsoft refuses a post's attachment as a
    /// resource (403) and serves its content at `/$value`, so
    /// its bytes are read there. A post's file that still cannot be read is
    /// named only: the mail is kept without it, since nothing a retry does
    /// would change the answer.
    fn attachments(&self, entity: &str, s: &Settings, base: &str, post: bool, names: &mut Option<Vec<String>>) -> Result<Vec<Value>, GErr> {
        let name_of = |a: &Value| a.get("name").and_then(Value::as_str).unwrap_or("attachment").to_string();
        // A post's list is refused as a sub-resource (403) and served as an expansion of the
        // post, to the same caller.
        // The inner $select keeps the bytes out of the list.
        let list = if post {
            let post_url = base.trim_end_matches("/attachments");
            match self.get(entity, s, &format!("{}?$select=id&$expand=attachments($select=id,name,contentType,size,isInline)", post_url)) {
                Ok(p) => json!({"value": p.get("attachments").cloned().unwrap_or(json!([]))}),
                Err(GErr::Status(403, _)) => {
                    *names = Some(vec![]);
                    return Ok(vec![]);
                }
                Err(e) => return Err(e),
            }
        } else {
            self.get(entity, s, &format!("{}?$select=id,name,contentType,size,isInline", base))?
        };
        let mut files = vec![];
        let entries = list.get("value").and_then(Value::as_array).into_iter().flatten();
        *names = Some(entries.clone().map(name_of).collect());
        for a in entries {
            let name = name_of(a);
            let kind = a.get("@odata.type").and_then(|t| t.as_str()).unwrap_or("");
            let inline = a.get("isInline").and_then(|i| i.as_bool()) == Some(true);
            let size = a.get("size").and_then(|n| n.as_u64()).unwrap_or(0);
            // a post's list may leave the type out: anything not marked as an item or a link is a file
            let not_file = if post { kind.ends_with("itemAttachment") || kind.ends_with("referenceAttachment") } else { !kind.ends_with("fileAttachment") };
            if not_file || inline || size > ATTACHMENT_MAX {
                continue;
            }
            let aid = a.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let data = if post {
                match self.get_bytes(entity, s, &format!("{}/{}/$value", base, basewright_core::path_encode(aid))) {
                    Ok(bytes) => basewright_core::assets::base64(&bytes),
                    Err(GErr::Status(..)) => continue,
                    Err(e) => return Err(e),
                }
            } else {
                let full = self.get(entity, s, &format!("{}/{}", base, basewright_core::path_encode(aid)))?;
                full.get("contentBytes").and_then(|c| c.as_str()).ok_or_else(|| GErr::Status(200, "attachmentWithoutContent".into()))?.to_string()
            };
            let mime = a.get("contentType").and_then(|c| c.as_str()).filter(|c| !c.is_empty()).unwrap_or("application/octet-stream");
            files.push(json!({"name": name, "mime": mime, "data": data}));
        }
        Ok(files)
    }

    fn by_id_url(&self, s: &Settings, mb: &Mailbox, raw: &str) -> String {
        format!("{}/messages/{}?$select={},{}&$expand={}", s.user_path(&mb.address), basewright_core::path_encode(raw), SELECT, DETAIL,
            send::expand_property(send::SENT_PROPERTY_ID))
    }

    /// A message looked up by its id (a retry, or `@removed` in a folder's
    /// delta): gone or in Deleted Items is a removal; anywhere else, its facts.
    fn by_id(&self, entity: &str, s: &Settings, mb: &Mailbox, raw: &str, selected: &[&str], filed: Filed) -> Result<Change, GErr> {
        let id = mb.pid(raw);
        let m = match self.get(entity, s, &self.by_id_url(s, mb, raw)) {
            Ok(m) => m,
            Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
            Err(e) => return Err(e),
        };
        let (sent, deleted) = self.folder_ids(entity, s, mb)?;
        let parent = m.get("parentFolderId").and_then(|p| p.as_str()).unwrap_or_default();
        if !deleted.is_empty() && parent == deleted {
            return Ok(Change::Remove { id });
        }
        // older than the start date (moved out of a folder, never synced): not one of ours
        let start = s.start_date.as_deref().and_then(start_time);
        let received = m.get("receivedDateTime").and_then(|r| r.as_str()).and_then(basewright_expr::normalize_datetime);
        if let (Some(start), Some(received)) = (start, received) {
            if received < start {
                return Ok(Change::Remove { id });
            }
        }
        let (name, folder) = if !sent.is_empty() && parent == sent { ("sent", "sentitems") } else { ("inbox", "inbox") };
        if mb.folders.is_some() && !selected.contains(&name) {
            return Ok(Change::Skip { id });
        }
        self.message(entity, s, mb, folder, &m, true, filed)
    }

    /// One page of one folder's delta.
    fn user_page(&self, entity: &str, s: &Settings, mb: &Mailbox, folder: &str, url: &str, selected: &[&str], filed: Filed) -> Result<(Vec<Change>, String, bool), GErr> {
        let page = self.get(entity, s, url)?;
        let mut changes = vec![];
        for m in page.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(raw) = m.get("id").and_then(|i| i.as_str()) else { continue };
            let r = if m.get("@removed").is_some() { self.by_id(entity, s, mb, raw, selected, filed) } else { self.message(entity, s, mb, folder, m, false, filed) };
            changes.push(item_change(&mb.pid(raw), r)?);
        }
        match (page.get("@odata.nextLink").and_then(|l| l.as_str()), page.get("@odata.deltaLink").and_then(|l| l.as_str())) {
            (Some(next), _) => Ok((changes, next.to_string(), true)),
            (None, Some(delta)) => Ok((changes, delta.to_string(), false)),
            (None, None) => Err(GErr::Status(200, "noNextOrDeltaLink".into())),
        }
    }

    // ---- reading a group mailbox

    /// One page of a group: the posts at or after the watermark, the oldest
    /// `GROUP_POSTS` of them. Returns the changes, the new watermark and
    /// whether more is waiting.
    fn group_page(&self, entity: &str, s: &Settings, mb: &Mailbox, watermark: &str, filed: Filed) -> Result<(Vec<Change>, String, bool), GErr> {
        let gid = mb.group_id.as_deref().filter(|g| !g.is_empty()).ok_or_else(|| GErr::Status(400, "groupWithoutId".into()))?;
        let start = s.start_date.as_deref().and_then(start_time).unwrap_or_default();
        let (wm_at, wm_id) = match watermark.split_once('|') {
            Some((at, id)) if !at.is_empty() => (at.to_string(), id.to_string()),
            _ => (start, String::new()),
        };
        // the threads delivered to at or after the watermark: Graph lists them
        // newest first and cannot filter on the time, so the listing stops at the first older one
        let mut threads: Vec<Value> = vec![];
        let mut url = format!("{}/threads?$select={}&$top=25", s.group_path(gid), THREAD_SELECT);
        let mut floor: Option<String> = None;
        'pages: for n in 0..GROUP_THREAD_PAGES {
            let page = self.get(entity, s, &url)?;
            for t in page.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
                let at = t.get("lastDeliveredDateTime").and_then(|d| d.as_str()).and_then(basewright_expr::normalize_datetime).unwrap_or_default();
                if at < wm_at {
                    break 'pages;
                }
                threads.push(t.clone());
            }
            match page.get("@odata.nextLink").and_then(|l| l.as_str()) {
                Some(next) if next.starts_with(&format!("{}/", s.graph())) => url = next.to_string(),
                _ => break,
            }
            if n + 1 == GROUP_THREAD_PAGES {
                // listing stopped above the watermark: older threads were not seen, so the watermark may not pass them
                floor = threads.last().and_then(|t| t.get("lastDeliveredDateTime").and_then(|d| d.as_str()).and_then(basewright_expr::normalize_datetime));
            }
        }
        // Their posts at or after the watermark. A filtered mailbox can pass its
        // last post without classifying it again. Failed reads still retry by id.
        let mut posts: Vec<(String, String, Value, Value)> = vec![];
        for t in &threads {
            let tid = t.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let mut url = format!("{}/threads/{}/posts?$select={}", s.group_path(gid), basewright_core::path_encode(tid), POST_SELECT);
            for _ in 0..GROUP_POST_PAGES {
                let page = self.get(entity, s, &url)?;
                for p in page.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
                    let at = p.get("receivedDateTime").and_then(|d| d.as_str()).and_then(basewright_expr::normalize_datetime).unwrap_or_default();
                    let pid = p.get("id").and_then(|i| i.as_str()).unwrap_or_default().to_string();
                    let post_position = (at.as_str(), pid.as_str());
                    let watermark = (wm_at.as_str(), wm_id.as_str());
                    if post_position > watermark || (post_position == watermark && !mb.known_only()) {
                        posts.push((at, pid, p.clone(), t.clone()));
                    }
                }
                match page.get("@odata.nextLink").and_then(|l| l.as_str()) {
                    Some(next) if next.starts_with(&format!("{}/", s.graph())) => url = next.to_string(),
                    _ => break,
                }
            }
        }
        // the oldest first: taking the newest and moving past them would strand the older ones
        posts.sort_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));
        let more = posts.len() > GROUP_POSTS;
        posts.truncate(GROUP_POSTS);
        let mut changes = vec![];
        for (_, pid, p, t) in &posts {
            let tid = t.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let id = mb.pid(&format!("{}|{}", tid, pid));
            changes.push(item_change(&id, self.post(entity, s, mb, gid, t, p, &id, filed))?);
        }
        let mut next = match posts.last() {
            Some((at, pid, _, _)) => format!("{}|{}", at, pid),
            None => format!("{}|{}", wm_at, wm_id),
        };
        if let Some(f) = floor {
            if next.split('|').next().unwrap_or("") > f.as_str() {
                next = format!("{}|", f);
            }
        }
        Ok((changes, next, more))
    }

    /// The change for one group post (`t`: its thread).
    #[allow(clippy::too_many_arguments)]
    fn post(&self, entity: &str, s: &Settings, mb: &Mailbox, gid: &str, t: &Value, p: &Value, id: &str, filed: Filed) -> Result<Change, GErr> {
        let mut facts = post_facts(t, p);
        facts.insert("mailbox".into(), json!(mb.address));
        facts.insert("mailboxes".into(), json!(mb.address));
        // A group has no Sent Items: a post written from the group's own domain is the business's
        // own mail (OUT), anything else came in. Exact domain, never a suffix.
        let domain = |a: &str| a.rsplit_once('@').map(|(_, d)| d.trim().to_lowercase()).unwrap_or_default();
        let ours = facts.get("from").and_then(|f| f.as_str()).is_some_and(|f| !domain(f).is_empty() && domain(f) == domain(&mb.address));
        facts.insert("direction".into(), json!(if ours { "OUT" } else { "IN" }));
        if filed(id) {
            return Ok(mb.upsert(id.to_string(), facts, None));
        }
        let has_attachments = p["hasAttachments"].as_bool() == Some(true);
        self.mail_change(mb, id.to_string(), facts, has_attachments.then(|| {
            let tid = t.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let pid = p.get("id").and_then(|i| i.as_str()).unwrap_or_default();
            let base = format!("{}/threads/{}/posts/{}/attachments", s.group_path(gid), basewright_core::path_encode(tid), basewright_core::path_encode(pid));
            (entity, s, base, true)
        }))
    }

    /// A group post asked for again by its id (`<thread>|<post>`).
    fn group_by_id(&self, entity: &str, s: &Settings, mb: &Mailbox, raw: &str, filed: Filed) -> Result<Change, GErr> {
        let id = mb.pid(raw);
        let gid = mb.group_id.as_deref().unwrap_or_default();
        let Some((tid, pid)) = raw.split_once('|') else { return Ok(Change::Failed { id, error: "not a group post id".into() }) };
        let t = match self.get(entity, s, &format!("{}/threads/{}?$select={}", s.group_path(gid), basewright_core::path_encode(tid), THREAD_SELECT)) {
            Ok(t) => t,
            Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
            Err(e) => return Err(e),
        };
        let p = match self.get(entity, s, &format!("{}/threads/{}/posts/{}?$select={}", s.group_path(gid), basewright_core::path_encode(tid), basewright_core::path_encode(pid), POST_SELECT)) {
            Ok(p) => p,
            Err(GErr::Status(404, _)) => return Ok(Change::Remove { id }),
            Err(e) => return Err(e),
        };
        self.post(entity, s, mb, gid, &t, &p, &id, filed)
    }

    /// "Check connection": a token, then one message of each mailbox. Plain words saying which step failed.
    pub fn check_connection(&self, entity: &str) -> Result<String, String> {
        let s = self.settings(entity)?;
        self.token(entity, &s).map_err(|e| match e {
            GErr::SignIn(w) => format!("Sign-in failed: {}.", w),
            e => format!("{}.", capitalised(&e.words())),
        })?;
        if s.mailboxes.is_empty() {
            return Err("Signed in, but no mailbox is chosen yet.".into());
        }
        let app = matches!(s.auth, Auth::App { .. });
        let mut said = vec![];
        for mb in &s.mailboxes {
            let url = match mb.kind {
                Kind::User => format!("{}/mailFolders/inbox/messages?$top=1&$select=id", s.user_path(&mb.address)),
                Kind::Group => format!("{}/conversations?$top=1", s.group_path(mb.group_id.as_deref().unwrap_or_default())),
            };
            match self.get(entity, &s, &url) {
                Ok(v) => {
                    let n = v.get("value").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
                    let what = if mb.kind == Kind::Group { "conversation" } else { "message" };
                    said.push(format!("read {} {}{} from {}", n, what, if n == 1 { "" } else { "s" }, mb.address));
                }
                Err(GErr::Status(404, _)) => return Err(format!("Signed in, but the mailbox {} was not found. Check the mailbox address.", mb.address)),
                Err(GErr::Status(401 | 403, _)) if mb.kind == Kind::Group => {
                    return Err(format!("Signed in, but {} is a group and reading it needs an administrator's sign-in that approves group access.", mb.address))
                }
                Err(GErr::Status(401 | 403, _)) if app => {
                    return Err(format!(
                        "Signed in, but the app may not read the mailbox {}: give it the application permission Mail.Read with admin consent, and check that the mailbox is in the app's access policy.",
                        mb.address
                    ))
                }
                Err(GErr::Status(401 | 403, _)) => return Err(format!("Signed in, but the signed-in account may not open {}. Ask for Full Access to it in Exchange.", mb.address)),
                Err(GErr::SignIn(w)) => return Err(format!("Sign-in failed: {}.", w)),
                Err(e) => return Err(format!("{}.", capitalised(&e.words()))),
            }
        }
        Ok(format!("Connected: signed in and {}.", said.join("; ")))
    }
}

fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// A form POST to the sign-in service. `Err(body)`: refused; `Err(String)`:
/// no usable answer, saying why (a network fault, or an answer that was
/// not a sign-in result), safe to show and to log.
/// A network fault is tried once more on a new connection: asking for a
/// token twice is harmless.
pub(crate) fn token_request(agent: &ureq::Agent, url: &str, form: &[(&str, &str)], allow: Option<&dyn Fn() -> bool>) -> Result<Value, Value> {
    let send = || {
        if allow.is_some_and(|allow| !allow()) { return Err(json!("the calendar request was deferred")); }
        Ok(agent.post(url).send_form(form))
    };
    let answer = match send()? {
        Err(ureq::Error::Transport(_)) => send()?,
        other => other,
    };
    match answer {
        Ok(r) => {
            let status = r.status();
            read_body(r).ok().and_then(|b| serde_json::from_slice(&b).ok())
                .ok_or_else(|| json!(format!("it answered {} without a sign-in result", status)))
        }
        Err(ureq::Error::Status(status, r)) => {
            if (400..500).contains(&status) && status != 429 {
                if let Some(body) = read_body(r).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .filter(|b| b["error"].as_str().is_some()) {
                    return Err(body);
                }
            }
            Err(json!(format!("it answered {} without a sign-in result", status)))
        }
        Err(ureq::Error::Transport(t)) => Err(json!(t.kind().to_string())),
    }
}

/// Asks Microsoft for a code for a person to type at `verification_uri`.
pub(crate) fn device_start(agent: &ureq::Agent, t: &Target, scopes: &str) -> Result<DeviceCode, String> {
    let url = format!("{}/{}/oauth2/v2.0/devicecode", t.login, basewright_core::path_encode(&t.tenant));
    let v = token_request(agent, &url, &[("client_id", t.client_id.as_str()), ("scope", scopes)], None).map_err(|b| match b {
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
pub(crate) fn device_poll(agent: &ureq::Agent, t: &Target, device_code: &str) -> Poll {
    let url = format!("{}/{}/oauth2/v2.0/token", t.login, basewright_core::path_encode(&t.tenant));
    let form = [("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("client_id", t.client_id.as_str()), ("device_code", device_code)];
    match token_request(agent, &url, &form, None) {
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


pub(crate) fn agent(reuse_connections: bool) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new().redirects(0)
        .timeout_connect(Duration::from_secs(20)).timeout(Duration::from_secs(120));
    if !reuse_connections {
        builder = builder.max_idle_connections(0).max_idle_connections_per_host(0);
    }
    builder.build()
}

// Read claims only from tokens received directly from the configured OAuth
// server in response to our token request. Graph access tokens can be opaque.
fn response_tenant(response: &Value) -> Option<String> {
    ["id_token", "access_token"].into_iter().find_map(|key| {
        let mut parts = response[key].as_str()?.split('.');
        let (header, payload, signature) = (parts.next()?, parts.next()?, parts.next()?);
        if header.is_empty() || signature.is_empty() || parts.next().is_some() {
            return None;
        }
        let claims: Value = serde_json::from_slice(&basewright_core::push::b64url_decode(payload)?).ok()?;
        let tid = claims["tid"].as_str()?;
        let mut groups = tid.split('-');
        if [8, 4, 4, 4, 12].into_iter().all(|len| {
            groups.next().is_some_and(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
        }) && groups.next().is_none() {
            Some(tid.to_ascii_lowercase())
        } else {
            None
        }
    })
}

pub(crate) fn refresh_request(agent: &ureq::Agent, url: &str, client_id: &str, refresh: &str, scopes: &str, allow: Option<&dyn Fn() -> bool>) -> Result<Value, Value> {
    token_request(agent, url, &[("client_id", client_id), ("grant_type", "refresh_token"), ("refresh_token", refresh), ("scope", scopes)], allow)
}

pub(crate) fn rotated_sign_in(saved: &Value, response: &Value) -> Value {
    let mut next = saved.clone();
    if let Some(rotated) = response["refresh_token"].as_str().filter(|r| !r.is_empty()) {
        next["refresh_token"] = json!(rotated);
    }
    if let Some(scopes) = response["scope"].as_str() {
        next["scopes"] = json!(scope_with_offline(scopes));
    }
    next
}

pub(crate) fn access_token(v: &Value) -> Option<(String, Instant)> {
    let token = v["access_token"].as_str().filter(|t| !t.is_empty())?;
    let life = expires_in(v);
    // Use the token until five minutes before it expires, or half its life if shorter.
    let until = Instant::now().checked_add(Duration::from_secs(life.saturating_sub(300).max(life / 2)))?;
    Some((token.into(), until))
}

pub(crate) fn retry_after_seconds(r: &ureq::Response) -> Option<Duration> {
    r.header("Retry-After")?.trim().parse().ok().map(Duration::from_secs)
}

fn expires_in(v: &Value) -> u64 {
    v.get("expires_in").and_then(|e| e.as_u64().or_else(|| e.as_str().and_then(|s| s.parse().ok()))).unwrap_or(3600)
}

/// The scopes to ask for on refresh: what was granted (Graph names them in
/// full URLs or short), keeping `offline_access`.
fn scope_with_offline(granted: &str) -> String {
    let mut out: Vec<String> = granted.split_whitespace().map(|x| x.trim_start_matches("https://graph.microsoft.com/").to_string()).filter(|x| !x.is_empty()).collect();
    if !out.iter().any(|x| x == "offline_access") {
        out.push("offline_access".into());
    }
    out.join(" ")
}

/// An item-level outcome: an error that is only this item's becomes a failed
/// item (asked for again next pull); one that stops the pull is returned.
fn item_change(id: &str, r: Result<Change, GErr>) -> Result<Change, GErr> {
    match r {
        Ok(c) => Ok(c),
        Err(e) if e.stops_pull() => Err(e),
        Err(e) => Ok(Change::Failed { id: id.to_string(), error: e.words() }),
    }
}

fn codes_of(body: &Value) -> (Vec<u64>, String) {
    let codes: Vec<u64> = body.get("error_codes").and_then(|c| c.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
    (codes, body.get("error_description").and_then(|d| d.as_str()).unwrap_or("").to_string())
}

/// Sign-in errors in words, by their AADSTS code; never the description itself.
/// The words for no usable answer from the sign-in service, with why, so a
/// failed send says whether the name, the connection or the answer failed.
fn unreachable_words(why: &str) -> String {
    format!("{} ({})", SIGN_IN_UNREACHABLE, why)
}

fn sign_in_words(body: &Value) -> String {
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
fn refresh_words(body: &Value) -> String {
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

/// The body of a response, refusing one too large.
pub(crate) fn read_body(r: ureq::Response) -> Result<Vec<u8>, GErr> {
    let mut out = vec![];
    r.into_reader().take(BODY_MAX + 1).read_to_end(&mut out).map_err(|e| GErr::Network(e.kind().to_string()))?;
    if out.len() as u64 > BODY_MAX {
        return Err(GErr::Status(200, "responseTooLarge".into()));
    }
    Ok(out)
}

/// An address that is an email, lower-cased; anything else (Exchange's
/// legacy DN for internal senders, `/O=EXCHANGELABS/...`, or none) is None.
fn email(v: Option<&Value>) -> Option<String> {
    v.and_then(|a| a.as_str()).map(|a| a.trim().to_lowercase()).filter(|a| basewright_core::is_email(a))
}

fn addresses(v: Option<&Value>) -> Value {
    let list: Vec<String> = v.and_then(|v| v.as_array()).into_iter().flatten().filter_map(|r| email(r.pointer("/emailAddress/address"))).collect();
    if list.is_empty() {
        Value::Null
    } else {
        json!(list.join(", "))
    }
}

fn cut(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// The facts of a message (without its attachments), as found in `folder`.
pub(crate) fn facts_of(folder: &str, m: &Value) -> Map<String, Value> {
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
    f.insert("keelson_send".into(), if sent { json!(send::send_tag(m)) } else { Value::Null });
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
pub(crate) fn post_facts(t: &Value, p: &Value) -> Map<String, Value> {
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
fn streams<'a>(s: &'a Settings, options: &Map<String, Value>) -> Vec<(&'a Mailbox, &'static str)> {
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

/// How far before the last complete read of a folder a fresh read starts, to
/// see mail that was moved or deleted around then.
const READ_AGAIN_MS: u64 = 7 * 24 * 60 * 60 * 1000;

impl Puller for MailPuller {
    fn connector(&self) -> &'static str {
        mail::NAME
    }

    /// One page of one stream. Streams still paging go first, then streams
    /// never read, then, round by round, each stream in turn. A mailbox that
    /// cannot be read is noted (`<address>.error`) and passed over; the
    /// others go on.
    fn next(&self, entity: &str, options: &Map<String, Value>, position: &BTreeMap<String, String>, filed: Filed) -> Result<Batch, String> {
        let s = self.settings(entity)?;
        let start = s.start_date.as_deref().and_then(start_time).ok_or_else(|| format!("{} has no start date: no mail is read until one is set", entity))?;
        if s.mailboxes.is_empty() {
            return Err(format!("{} has no mailbox chosen", entity));
        }
        let missing_known = |mb: &Mailbox| mb.known_only() && !options.contains_key("known");
        let mut pos: BTreeMap<_, _> = s.mailboxes.iter().filter(|mb| missing_known(mb))
            .map(|mb| (format!("{}.error", mb.address), KNOWN_REQUIRED.into())).collect();
        let list: Vec<_> = streams(&s, options).into_iter().filter(|(mb, _)| !missing_known(mb)).collect();
        if list.is_empty() {
            return Ok(Batch { position: pos, ..Batch::default() });
        }
        let keys: Vec<String> = list.iter().map(|(mb, sub)| mb.key(sub)).collect();
        let state = |k: &str| position.get(&format!("{}.state", k)).map(String::as_str);
        let (i, starts_round) = if let Some(i) = keys.iter().position(|k| state(k) == Some("next")) {
            (i, false)
        } else if let Some(i) = keys.iter().position(|k| !position.contains_key(k)) {
            (i, true)
        } else {
            let last = position.get("last").and_then(|l| keys.iter().position(|k| k == l));
            (last.map(|i| (i + 1) % keys.len()).unwrap_or(0), true)
        };
        let (mb, sub) = list[i];
        let key = &keys[i];
        let saved = position.get(key).cloned().unwrap_or_default();
        let read = match mb.kind {
            Kind::User => {
                let url = if saved.is_empty() {
                    // read before, but its link was lost: from shortly before the last complete read
                    let again = position.get(&format!("{}.read", key)).and_then(|at| at.parse::<u64>().ok())
                        .and_then(|at| start_time(&basewright_core::iso(at.saturating_sub(READ_AGAIN_MS))));
                    let start = again.filter(|again| *again > start).unwrap_or(start);
                    format!("{}/mailFolders/{}/messages/delta?$select={}&$filter=receivedDateTime%20ge%20{}", s.user_path(&mb.address), sub, SELECT, start)
                } else {
                    saved.clone()
                };
                // a saved link is only ever followed to Graph itself
                if !url.starts_with(&format!("{}/", s.graph())) {
                    return Err(format!("the saved link for {} does not lead to Microsoft Graph; clear the position to start again", key));
                }
                self.user_page(entity, &s, mb, sub, &url, &mb.effective_folders(options), filed)
            }
            Kind::Group => self.group_page(entity, &s, mb, &saved, filed),
        };
        let paging = match read {
            Ok((changes, link, paging)) => {
                pos.insert(key.clone(), link);
                pos.insert(format!("{}.state", key), if paging { "next" } else { "delta" }.to_string());
                pos.insert(format!("{}.ok", mb.address), basewright_core::now());
                pos.insert(format!("{}.failed", key), String::new());
                if !paging {
                    pos.insert(format!("{}.read", key), basewright_core::unix_millis().to_string());
                }
                // another folder of this mailbox may still fail
                let failed = list.iter().zip(&keys).filter(|((other, _), k)| other.address == mb.address && *k != key)
                    .find_map(|(_, k)| position.get(&format!("{}.failed", k)).filter(|e| !e.is_empty()));
                pos.insert(format!("{}.error", mb.address), failed.cloned().unwrap_or_default());
                if starts_round {
                    pos.insert("last".into(), key.clone());
                }
                let unread = keys.iter().any(|k| k != key && !position.contains_key(k));
                return Ok(Batch { changes, position: pos, more: paging || unread || keys.last() != Some(key) });
            }
            Err(e) if e.stops_pull() => return Err(e.words()),
            // read this folder afresh, next; what is filed already is known by its id
            Err(e) if e.place_lost() && !saved.is_empty() && mb.kind == Kind::User => {
                pos.insert(key.clone(), String::new());
                pos.insert(format!("{}.state", key), "next".into());
                pos.insert("last".into(), key.clone());
                return Ok(Batch { changes: vec![], position: pos, more: true });
            }
            Err(e) => e,
        };
        // this mailbox cannot be read now: note it, keep its place, go on with the others
        pos.insert(key.clone(), saved);
        pos.insert(format!("{}.state", key), "delta".into());
        pos.insert(format!("{}.failed", key), paging.words());
        pos.insert(format!("{}.error", mb.address), paging.words());
        pos.insert("last".into(), key.clone());
        let unread = keys.iter().any(|k| k != key && !position.contains_key(k));
        Ok(Batch { changes: vec![], position: pos, more: unread || keys.last() != Some(key) })
    }

    fn fetch(&self, entity: &str, options: &Map<String, Value>, ids: &[String], filed: Filed) -> Result<Vec<Change>, String> {
        let s = self.settings(entity)?;
        let mut out = vec![];
        for id in ids {
            // `<address>|<raw>`, or a raw id of the mailbox kept from before lists
            let Some((mb, raw)) = mailbox_for_id(&s, id) else {
                out.push(Change::Failed { id: id.clone(), error: "its mailbox is no longer chosen".into() });
                continue;
            };
            if mb.known_only() && !options.contains_key("known") {
                continue;
            }
            let r = match mb.kind {
                Kind::User => self.by_id(entity, &s, mb, raw, &mb.effective_folders(options), filed),
                Kind::Group => self.group_by_id(entity, &s, mb, raw, filed),
            };
            out.push(item_change(id, r).map_err(|e| e.words())?);
        }
        Ok(out)
    }
}

fn mailbox_for_id<'a>(s: &'a Settings, id: &'a str) -> Option<(&'a Mailbox, &'a str)> {
    match id.split_once('|') {
        Some((addr, raw)) => s.mailboxes.iter().find(|m| !m.bare_ids && m.address == addr).map(|m| (m, raw)),
        None => s.mailboxes.iter().find(|m| m.bare_ids).map(|m| (m, id)),
    }
}
