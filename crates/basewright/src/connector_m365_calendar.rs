//! Microsoft Graph calendar operations and the account's delegated credentials.
use crate::{connector_m365 as m365, remote_access};
use basewright_core::{
    calendars::{
        Account, Choice, Destination, Event, Guest, Outcome, Provider, RemoteEvent, ShowAs,
    },
    file_lock::FileLock, path_encode,
};
use basewright_expr::time::{civil_from_days, days_from_civil};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

pub(crate) const SCOPES: &str = "offline_access openid profile User.Read Calendars.ReadWrite";
const PREFER: &str = "IdType=\"ImmutableId\", outlook.timezone=\"UTC\"";
// The property name is stored on existing Microsoft 365 calendar events.
const PROPERTY_ID: &str = "String {00020386-0000-0000-C000-000000000046} Name X-Keelson-Calendar";
const SELECT: &str = "id,subject,start,end,isAllDay,location,showAs,attendees,isCancelled";

type Failure = Outcome<Infallible>;
type Result<T> = std::result::Result<T, Failure>;

fn outcome<T>(result: Result<T>) -> Outcome<T> {
    match result {
        Ok(value) => Outcome::Done(value),
        Err(Outcome::NotDone {
            retryable,
            retry_after,
        }) => Outcome::NotDone {
            retryable,
            retry_after,
        },
        Err(Outcome::Unknown) => Outcome::Unknown,
        Err(Outcome::Gone) => Outcome::Gone,
        Err(Outcome::SignInRefused) => Outcome::SignInRefused,
        Err(Outcome::Done(impossible)) => match impossible {},
    }
}

fn not_done(retryable: bool) -> Failure {
    Outcome::NotDone {
        retryable,
        retry_after: None,
    }
}

struct CachedToken {
    refresh: String,
    access: String,
    until: Instant,
}

pub(crate) struct MicrosoftCalendar {
    dir: PathBuf,
    target: m365::Target,
    // Disable pooled connections so the HTTP client cannot replay a write.
    agent: ureq::Agent,
    tokens: Mutex<HashMap<String, CachedToken>>,
}

impl MicrosoftCalendar {
    pub(crate) fn new(private_data: &Path, target: m365::Target) -> Self {
        Self {
            dir: private_data.join("connectors"),
            target,
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .max_idle_connections(0)
                .timeout_connect(Duration::from_secs(5))
                .timeout(Duration::from_secs(15))
                .build(),
            tokens: Mutex::default(),
        }
    }

    pub(crate) fn start(&self) -> std::result::Result<m365::DeviceCode, String> {
        m365::device_start(&self.agent, &self.target, SCOPES)
    }

    pub(crate) fn poll(&self, code: &str) -> m365::Poll {
        m365::device_poll(&self.agent, &self.target, code)
    }

    pub(crate) fn identity(&self, token: &str) -> Option<(String, String)> {
        let url = format!("{}/me?$select=id,mail,userPrincipalName", self.target.graph);
        let response = self.request("GET", &url, token).call().ok()?;
        let me = response_json(response).ok()?;
        let id = nonempty(&me["id"])?;
        let address = nonempty(&me["mail"]).or_else(|| nonempty(&me["userPrincipalName"]))?;
        Some((id.into(), address.to_ascii_lowercase()))
    }

    // The punctuation keeps this namespace distinct from every entity name.
    fn credentials_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("calendar-account-{id}.token.json"))
    }

    fn credentials_lock(&self, id: &str, nonblocking: bool) -> Result<FileLock> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(not_done(false));
        }
        remote_access::ensure_dir(&self.dir).map_err(|_| not_done(true))?;
        let file =
            remote_access::file_lock(&self.dir.join(format!("calendar-account-{id}.lock")), nonblocking)
                .map_err(|_| not_done(true))?;
        // std's file lock also works on non-Unix platforms.
        #[cfg(not(unix))]
        if nonblocking { file.try_lock().map_err(|_| not_done(true))?; }
        else { file.lock().map_err(|_| not_done(true))?; }
        Ok(file)
    }

    fn read(&self, id: &str) -> Result<Option<Value>> {
        m365::read_private(&self.credentials_path(id), id, "calendar sign-in")
            .map_err(|_| not_done(false))
    }

    fn save(&self, id: &str, value: &Value) -> Result<()> {
        remote_access::write_private(&self.credentials_path(id), &value.to_string())
            .map_err(|_| not_done(true))
    }

    /// Check both settings and any existing credentials before replacing them.
    /// The latter also covers an interruption before settings were published.
    pub(crate) fn connect(
        &self,
        account: &Account,
        user: &str,
        address: &str,
        refresh: &str,
    ) -> Outcome<bool> {
        outcome((|| {
            let _lock = self.credentials_lock(&account.id, false)?;
            let saved = self.read(&account.id)?;
            if account.user_id.as_deref().is_some_and(|id| id != user)
                || saved
                    .as_ref()
                    .and_then(|v| nonempty(&v["user_id"]))
                    .is_some_and(|id| id != user)
            {
                return Ok(false);
            }
            self.save(
                &account.id,
                &json!({"user_id":user,"address":address,"refresh_token":refresh}),
            )?;
            self.tokens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&account.id);
            Ok(true)
        })())
    }

    pub(crate) fn forget(&self, account: &Account) -> Outcome<()> {
        outcome((|| {
            let _lock = self.credentials_lock(&account.id, false)?;
            match fs::remove_file(self.credentials_path(&account.id)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(not_done(true)),
            }
            self.tokens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&account.id);
            Ok(())
        })())
    }

    fn token(&self, to: Destination<'_>, rejected: Option<&str>) -> Result<String> {
        let account = to.account;
        let _lock = self.credentials_lock(&account.id, to.allow_request.is_some())?;
        let saved = self.read(&account.id)?.ok_or(Outcome::SignInRefused)?;
        if !account.signed_in || nonempty(&saved["user_id"]) != account.user_id.as_deref() {
            return Err(Outcome::SignInRefused);
        }
        let refresh = nonempty(&saved["refresh_token"]).ok_or(Outcome::SignInRefused)?;
        {
            let mut tokens = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(token) = tokens.get(&account.id).filter(|t| {
                t.refresh == refresh
                    && Instant::now() < t.until
                    && rejected != Some(t.access.as_str())
            }) {
                return Ok(token.access.clone());
            }
            tokens.remove(&account.id);
        }
        let url = format!(
            "{}/{}/oauth2/v2.0/token",
            self.target.login,
            path_encode(&self.target.tenant)
        );
        let response =
            m365::refresh_request(&self.agent, &url, &self.target.client_id, refresh, SCOPES, to.allow_request)
                .map_err(|body| {
                    if body.is_string() {
                        not_done(true)
                    } else {
                        Outcome::SignInRefused
                    }
                })?;
        let next = m365::rotated_sign_in(&saved, &response);
        if next != saved {
            // A rotated refresh token must reach disk before its access token is used.
            self.save(&account.id, &next)?;
        }
        let (access, until) = m365::access_token(&response).ok_or_else(|| not_done(true))?;
        let token = CachedToken {
            refresh: nonempty(&next["refresh_token"]).unwrap_or(refresh).into(),
            access: access.clone(),
            until,
        };
        self.tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account.id.clone(), token);
        Ok(access)
    }

    fn request(&self, method: &str, url: &str, token: &str) -> ureq::Request {
        self.agent
            .request(method, url)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Prefer", PREFER)
    }

    fn graph(
        &self,
        to: Destination<'_>,
        method: &str,
        url: &str,
        body: Option<Value>,
        revision: Option<&str>,
    ) -> Result<ureq::Response> {
        let send = |token: &str| {
            if to.allow_request.is_some_and(|allow| !allow()) { return Err(not_done(true)); }
            let request = self.request(method, url, token);
            let request = if let Some(revision) = revision { request.set("If-Match", revision) } else { request };
            Ok(match &body {
                Some(body) => request.send_json(body),
                None => request.call(),
            })
        };
        let token = self.token(to, None)?;
        let response = match send(&token)? {
            Err(ureq::Error::Status(401, _)) => send(&self.token(to, Some(&token))?)?,
            result => result,
        };
        let write = method != "GET";
        match response {
            Ok(response) if (200..300).contains(&response.status()) => Ok(response),
            Ok(_) => Err(not_done(false)),
            Err(ureq::Error::Status(status, response)) => {
                Err(graph_failure(status, response, write))
            }
            Err(ureq::Error::Transport(error)) => {
                // Connection setup failures occur before the request can be sent.
                let unsent = matches!(
                    error.kind(),
                    ureq::ErrorKind::Dns
                        | ureq::ErrorKind::ProxyConnect
                        | ureq::ErrorKind::ConnectionFailed
                );
                Err(if write && !unsent {
                    Outcome::Unknown
                } else {
                    not_done(true)
                })
            }
        }
    }

    fn events_url(&self, to: Destination<'_>) -> String {
        format!(
            "{}/me/calendars/{}/events",
            self.target.graph,
            path_encode(to.calendar_id)
        )
    }

    fn pages(
        &self,
        to: Destination<'_>,
        mut url: String,
        mut collect: impl FnMut(&[Value]) -> Result<()>,
    ) -> Result<()> {
        let trusted = format!("{}/", self.target.graph);
        let mut seen = HashSet::new();
        loop {
            if !url.starts_with(&trusted) || !seen.insert(url.clone()) {
                return Err(not_done(false));
            }
            let page = response_json(self.graph(to, "GET", &url, None, None)?)?;
            collect(page["value"].as_array().ok_or_else(|| not_done(true))?)?;
            match page.get("@odata.nextLink") {
                None | Some(Value::Null) => return Ok(()),
                Some(link) => url = nonempty(link).ok_or_else(|| not_done(true))?.into(),
            }
        }
    }
}

impl Provider for MicrosoftCalendar {
    fn list_calendars(&self, account: &Account) -> Outcome<Vec<Choice>> {
        outcome((|| {
            let address = account.address.as_deref().ok_or(Outcome::SignInRefused)?;
            let mut calendars = Vec::new();
            self.pages(
                Destination { account, calendar_id: "", allow_request: None },
                format!(
                    "{}/me/calendars?$select=id,name,canEdit,owner",
                    self.target.graph
                ),
                |items| {
                    calendars.extend(items.iter().filter_map(|item| {
                        let owner = item["owner"]["address"].as_str()?;
                        if item["canEdit"] != true || !owner.eq_ignore_ascii_case(address) {
                            return None;
                        }
                        Some(Choice {
                            id: nonempty(&item["id"])?.into(),
                            name: item["name"].as_str()?.into(),
                        })
                    }));
                    Ok(())
                },
            )?;
            Ok(calendars)
        })())
    }

    fn find_by_tag(&self, to: Destination<'_>, tag: &str) -> Outcome<Option<RemoteEvent>> {
        outcome((|| {
            let filter = format!(
                "singleValueExtendedProperties/any(p:p/id eq '{PROPERTY_ID}' and p/value eq '{}')",
                tag.replace('\'', "''")
            );
            let url = format!(
                "{}?$select={SELECT}&$filter={}&$expand=singleValueExtendedProperties({})",
                self.events_url(to),
                path_encode(&filter),
                path_encode(&format!("$filter=id eq '{PROPERTY_ID}'")),
            );
            let mut found = None;
            self.pages(to, url, |items| {
                for item in items {
                    let properties = item["singleValueExtendedProperties"]
                        .as_array()
                        .ok_or_else(|| not_done(true))?;
                    // A missing tag cannot confirm that it is safe to create an event.
                    let value = properties
                        .iter()
                        .find(|property| {
                            property["id"]
                                .as_str()
                                .is_some_and(|id| id.eq_ignore_ascii_case(PROPERTY_ID))
                        })
                        .and_then(|property| property["value"].as_str())
                        .ok_or_else(|| not_done(true))?;
                    if value == tag {
                        if found.is_some() {
                            return Err(not_done(false));
                        }
                        found = Some(item.clone());
                    }
                }
                Ok(())
            })?;
            found.as_ref().map(remote_event).transpose()
        })())
    }

    fn get(&self, to: Destination<'_>, id: &str) -> Outcome<RemoteEvent> {
        outcome((|| {
            let url = format!(
                "{}/{}?$select={SELECT}",
                self.events_url(to),
                path_encode(id)
            );
            remote_event(&response_json(self.graph(to, "GET", &url, None, None)?)?)
        })())
    }

    fn create(
        &self,
        to: Destination<'_>,
        tag: &str,
        transaction_id: &str,
        event: &Event,
        app_title: &str,
        offset_min: i32,
    ) -> Outcome<RemoteEvent> {
        outcome((|| {
            let guests: Vec<_> = event.attendee.iter().map(Guest::new).collect();
            let mut body = managed(event, &guests, offset_min);
            body["transactionId"] = json!(transaction_id);
            body["singleValueExtendedProperties"] = json!([{"id":PROPERTY_ID,"value":tag}]);
            body["body"] = json!({"contentType":"text","content":format!("Managed in {app_title}. Change it there, not here.")});
            let response = self.graph(to, "POST", &self.events_url(to), Some(body), None)?;
            let value = response_json(response).map_err(|_| Outcome::Unknown)?;
            let id = nonempty(&value["id"]).ok_or(Outcome::Unknown)?;
            Ok(RemoteEvent {
                id: id.into(),
                revision: value["@odata.etag"].as_str().map(String::from),
                event: event.clone(),
                guests,
            })
        })())
    }

    fn update(
        &self,
        to: Destination<'_>,
        id: &str,
        revision: Option<&str>,
        event: &Event,
        guests: &[Guest],
        offset_min: i32,
    ) -> Outcome<()> {
        let url = format!("{}/{}", self.events_url(to), path_encode(id));
        let body = managed(event, guests, offset_min);
        outcome(self.graph(to, "PATCH", &url, Some(body), revision).map(|_| ()))
    }

    fn delete(&self, to: Destination<'_>, id: &str, revision: Option<&str>) -> Outcome<()> {
        let url = format!("{}/{}", self.events_url(to), path_encode(id));
        outcome(self.graph(to, "DELETE", &url, None, revision).map(|_| ()))
    }
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn response_json(response: ureq::Response) -> Result<Value> {
    m365::read_body(response)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| not_done(true))
}

fn retry_after(response: &ureq::Response) -> Option<Duration> {
    m365::retry_after_seconds(response).or_else(|| {
        let date = httpdate::parse_http_date(response.header("Retry-After")?.trim()).ok()?;
        Some(date.duration_since(SystemTime::now()).unwrap_or_default())
    })
}

fn graph_failure(status: u16, response: ureq::Response, write: bool) -> Failure {
    let wait = retry_after(&response);
    match status {
        401 => Outcome::SignInRefused,
        403 if explicitly_missing_permission(response) => Outcome::SignInRefused,
        404 | 410 => Outcome::Gone,
        412 => not_done(true),
        429 => Outcome::NotDone {
            retryable: true,
            retry_after: wait,
        },
        503 if wait.is_some() => Outcome::NotDone {
            retryable: true,
            retry_after: wait,
        },
        500..=599 if write => Outcome::Unknown,
        500..=599 => not_done(true),
        _ => not_done(false),
    }
}

fn explicitly_missing_permission(response: ureq::Response) -> bool {
    if response.header("WWW-Authenticate").is_some_and(|h| {
        h.to_ascii_lowercase()
            .contains("error=\"insufficient_scope\"")
    }) {
        return true;
    }
    let Ok(value) = response_json(response) else {
        return false;
    };
    let code = value["error"]["code"].as_str().unwrap_or_default();
    let message = value["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    code.eq_ignore_ascii_case("insufficient_scope")
        || message.contains("either scp or roles claim need to be present in the token")
        || message.contains("the token contains no permissions")
        || (message.contains("calendars.readwrite")
            && (message.contains("token") || message.contains("scope")))
}

// Graph's dateTimeTimeZone returns UTC wall time, usually with seven
// fractional digits and no suffix. The core stores milliseconds.
fn read_time(value: &Value) -> Option<i64> {
    if !value["timeZone"].as_str()?.eq_ignore_ascii_case("UTC") {
        return None;
    }
    let text = value["dateTime"].as_str()?;
    let text = text.strip_suffix('Z').unwrap_or(text);
    let normalized = basewright_expr::normalize_datetime(&format!("{text}Z"))?;
    let n = |range: std::ops::Range<usize>| normalized.get(range)?.parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?);
    let fraction = text.split_once('.').map_or("", |(_, fraction)| fraction);
    let millis = fraction
        .bytes()
        .chain([b'0'; 3])
        .take(3)
        .fold(0, |n, b| 10 * n + i64::from(b - b'0'));
    Some(
        days * 86_400_000
            + n(11..13)? * 3_600_000
            + n(14..16)? * 60_000
            + n(17..19)? * 1000
            + millis,
    )
}

fn remote_event(value: &Value) -> Result<RemoteEvent> {
    if value["isCancelled"] == true {
        return Err(Outcome::Gone);
    }
    let invalid = || not_done(true);
    let id = nonempty(&value["id"]).ok_or_else(invalid)?;
    let show_as = match value["showAs"].as_str() {
        Some("free") => ShowAs::Free,
        Some("tentative") => ShowAs::Tentative,
        Some("busy") => ShowAs::Busy,
        Some("oof") => ShowAs::OutOfOffice,
        Some("workingElsewhere") => ShowAs::WorkingElsewhere,
        _ => ShowAs::Unknown,
    };
    let guests = value["attendees"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|guest| {
            Some(Guest {
                address: nonempty(&guest["emailAddress"]["address"])?.into(),
                name: guest["emailAddress"]["name"].as_str().map(String::from),
                kind: guest["type"].as_str().filter(|kind| matches!(*kind, "required" | "optional" | "resource")).map(String::from),
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid)?;
    Ok(RemoteEvent {
        id: id.into(),
        revision: value["@odata.etag"].as_str().map(String::from),
        event: Event {
            title: value["subject"].as_str().ok_or_else(invalid)?.into(),
            start: read_time(&value["start"]).ok_or_else(invalid)?,
            end: read_time(&value["end"]).ok_or_else(invalid)?,
            all_day: value["isAllDay"].as_bool().ok_or_else(invalid)?,
            location: nonempty(&value["location"]["displayName"]).map(String::from),
            show_as,
            attendee: None,
        },
        guests,
    })
}

fn write_time(millis: i64, offset_min: i32) -> Value {
    // These Windows zones keep the same offset year-round.
    let zone = match offset_min {
        330 => Some("India Standard Time"),
        420 => Some("SE Asia Standard Time"),
        480 => Some("Singapore Standard Time"),
        540 => Some("Tokyo Standard Time"),
        _ => None,
    };
    let (millis, zone) = zone.map_or((millis, "UTC"), |zone| {
        (millis + i64::from(offset_min) * 60_000, zone)
    });
    let (year, month, day) = civil_from_days(millis.div_euclid(86_400_000));
    let seconds = millis.div_euclid(1000).rem_euclid(86_400);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let ms = millis.rem_euclid(1000);
    json!({"dateTime":format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}"),"timeZone":zone})
}

fn managed(event: &Event, guests: &[Guest], offset_min: i32) -> Value {
    // The core uses UTC midnights for all-day dates, and Graph requires midnight wall times.
    let offset_min = if event.all_day { 0 } else { offset_min };
    let show_as = match event.show_as {
        ShowAs::Free => "free",
        ShowAs::Tentative => "tentative",
        ShowAs::Busy => "busy",
        ShowAs::OutOfOffice => "oof",
        ShowAs::WorkingElsewhere => "workingElsewhere",
        ShowAs::Unknown => "unknown",
    };
    let attendees: Vec<_> = guests
        .iter()
        .map(|guest| {
            let mut email = json!({"address":guest.address});
            if let Some(name) = &guest.name {
                email["name"] = json!(name);
            }
            json!({"emailAddress":email,"type":guest.kind.as_deref().unwrap_or("required")})
        })
        .collect();
    json!({"subject":event.title,"start":write_time(event.start, offset_min),"end":write_time(event.end, offset_min),
        "isAllDay":event.all_day,"location":{"displayName":event.location.as_deref().unwrap_or_default()},
        "showAs":show_as,"attendees":attendees})
}

#[cfg(test)]
#[path = "connector_m365_calendar_tests.rs"]
mod tests;
