//! Microsoft 365 calendars through Microsoft Graph, the same on every host. A
//! host supplies its web client (`Web`) and where the private sign-ins are
//! kept (`Vault`).
use super::{
    service::SignIn, Account, Choice, Destination, Event, Guest, Outcome, Remote, RemoteEvent,
    ShowAs,
};
use crate::{
    connectors::graph::{self as m365, Answer, DeviceCode, Http, NoAnswer, Poll, Posted, Target},
    path_encode, unix_millis,
};
use basewright_expr::time::{civil_from_days, days_from_civil};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    sync::Mutex,
};

pub const SCOPES: &str = "offline_access openid profile User.Read Calendars.ReadWrite";
const PREFER: &str = "IdType=\"ImmutableId\", outlook.timezone=\"UTC\"";
// The property name is stored on existing Microsoft 365 calendar events.
pub const PROPERTY_ID: &str = "String {00020386-0000-0000-C000-000000000046} Name X-Keelson-Calendar";
const SELECT: &str = "id,subject,start,end,isAllDay,location,showAs,attendees,isCancelled";

pub type Failure = Outcome<Infallible>;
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

pub fn not_done(retryable: bool) -> Failure {
    Outcome::NotDone {
        retryable,
        retry_after: None,
    }
}

struct CachedToken {
    refresh: String,
    access: String,
    /// Unix milliseconds.
    until: u64,
}

/// The host's web client for calendars. No redirect is followed.
#[allow(async_fn_in_trait)] // every host runs it on one thread
pub trait Web {
    /// For the sign-in service.
    fn http(&self) -> impl Http + '_;
    /// One request to Graph: on a connection of its own, never repeated.
    /// `Retry-After` may be a date here. `NotReached` only when nothing left.
    async fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> std::result::Result<Posted, NoAnswer>;
}

/// Where a host keeps the sign-in of each account (by the account's id).
#[allow(async_fn_in_trait)]
pub trait Vault {
    type Turn<'a>
    where
        Self: 'a;
    /// One at a time may read and replace a sign-in. Without `wait` the host
    /// may refuse when another has the turn.
    async fn turn(&self, id: &str, wait: bool) -> Result<Self::Turn<'_>>;
    fn read(&self, id: &str) -> Result<Option<Value>>;
    fn save(&self, id: &str, sign_in: &Value) -> Result<()>;
    fn remove(&self, id: &str) -> Result<()>;
    /// A sign-in in progress.
    fn flow(&self, id: &str) -> Option<Flow>;
    fn save_flow(&self, id: &str, flow: &Flow) -> Result<()>;
    fn remove_flow(&self, id: &str);
}

#[derive(Clone)]
pub struct Flow {
    pub code: DeviceCode,
    /// Unix milliseconds.
    pub expires_at: i64,
    pub next_poll: i64,
}

impl Flow {
    fn public(&self) -> SignIn {
        SignIn::Pending {
            verification_uri: self.code.verification_uri.clone(),
            user_code: self.code.user_code.clone(),
            expires_at: self.expires_at,
        }
    }

    /// For a host that keeps it as text. It holds the device code: a secret.
    pub fn value(&self) -> Value {
        json!({"device_code": self.code.device_code, "user_code": self.code.user_code,
            "verification_uri": self.code.verification_uri, "interval": self.code.interval,
            "expires_in": self.code.expires_in, "expires_at": self.expires_at, "next_poll": self.next_poll})
    }

    pub fn parse(v: &Value) -> Option<Flow> {
        let text = |k: &str| v[k].as_str().map(String::from);
        Some(Flow {
            code: DeviceCode {
                device_code: text("device_code")?,
                user_code: text("user_code")?,
                verification_uri: text("verification_uri")?,
                expires_in: v["expires_in"].as_u64()?,
                interval: v["interval"].as_u64()?,
            },
            expires_at: v["expires_at"].as_i64()?,
            next_poll: v["next_poll"].as_i64()?,
        })
    }
}

pub struct Microsoft<W, V> {
    pub web: W,
    pub vault: V,
    pub target: Target,
    tokens: Mutex<HashMap<String, CachedToken>>,
}

impl<W: Web, V: Vault> Microsoft<W, V> {
    pub fn new(web: W, vault: V, target: Target) -> Self {
        Self { web, vault, target, tokens: Mutex::default() }
    }

    fn forget_token(&self, id: &str) {
        self.tokens.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(id);
    }

    // ---- signing in

    /// Begins a sign-in, or looks whether the person has finished it.
    pub async fn sign_in(&self, account: &Account, start: bool) -> Outcome<SignIn> {
        if account.provider != "microsoft365" {
            return outcome(Err(not_done(false)));
        }
        outcome(if start { self.begin(account).await } else { self.poll(account).await })
    }

    async fn begin(&self, account: &Account) -> Result<SignIn> {
        let code = m365::device_start(&self.web.http(), &self.target, SCOPES)
            .await
            .map_err(|_| not_done(false))?;
        let now = unix_millis() as i64;
        let flow = Flow {
            expires_at: now.saturating_add(ms(code.expires_in)),
            next_poll: now.saturating_add(ms(code.interval.max(1))),
            code,
        };
        self.vault.save_flow(&account.id, &flow)?;
        Ok(flow.public())
    }

    async fn poll(&self, account: &Account) -> Result<SignIn> {
        // The service's settings claim serializes start, poll and removal.
        let now = unix_millis() as i64;
        let Some(mut flow) = self.vault.flow(&account.id) else {
            return Ok(match (&account.user_id, &account.address) {
                (Some(user), Some(address)) if account.signed_in => SignIn::Connected {
                    user_id: user.clone(),
                    address: address.clone(),
                },
                _ => SignIn::Disconnected,
            });
        };
        if flow.expires_at <= now {
            self.vault.remove_flow(&account.id);
            return Ok(SignIn::Expired);
        }
        if flow.next_poll > now {
            return Ok(flow.public());
        }
        match m365::device_poll(&self.web.http(), &self.target, &flow.code.device_code).await {
            poll @ (Poll::Pending | Poll::SlowDown) => {
                if poll == Poll::SlowDown {
                    flow.code.interval = flow.code.interval.saturating_add(5);
                }
                flow.next_poll =
                    (unix_millis() as i64).saturating_add(ms(flow.code.interval.max(1)));
                self.vault.save_flow(&account.id, &flow)?;
                Ok(flow.public())
            }
            Poll::Done { refresh_token, access_token, .. } => {
                self.vault.remove_flow(&account.id);
                let (user_id, address) =
                    self.identity(&access_token).await.ok_or_else(|| not_done(false))?;
                match self.connect(account, &user_id, &address, &refresh_token).await {
                    Outcome::Done(true) => Ok(SignIn::Connected { user_id, address }),
                    Outcome::Done(false) => Ok(SignIn::DifferentUser),
                    _ => Err(not_done(false)),
                }
            }
            result => {
                self.vault.remove_flow(&account.id);
                match result {
                    Poll::Declined => Ok(SignIn::Refused),
                    Poll::Expired => Ok(SignIn::Expired),
                    _ => Err(not_done(false)),
                }
            }
        }
    }

    async fn identity(&self, token: &str) -> Option<(String, String)> {
        let url = format!("{}/me?$select=id,mail,userPrincipalName", self.target.graph);
        let posted = self.request("GET", &url, token, None, None).await.ok()?;
        if posted.answer.status >= 400 {
            return None;
        }
        let me = response_json(posted.answer).ok()?;
        let id = nonempty(&me["id"])?;
        let address = nonempty(&me["mail"]).or_else(|| nonempty(&me["userPrincipalName"]))?;
        Some((id.into(), address.to_ascii_lowercase()))
    }

    /// Check both settings and any existing credentials before replacing them.
    /// The latter also covers an interruption before settings were published.
    pub async fn connect(
        &self,
        account: &Account,
        user: &str,
        address: &str,
        refresh: &str,
    ) -> Outcome<bool> {
        outcome(async {
            let _turn = self.vault.turn(&account.id, true).await?;
            let saved = self.vault.read(&account.id)?;
            if account.user_id.as_deref().is_some_and(|id| id != user)
                || saved
                    .as_ref()
                    .and_then(|v| nonempty(&v["user_id"]))
                    .is_some_and(|id| id != user)
            {
                return Ok(false);
            }
            self.vault.save(
                &account.id,
                &json!({"user_id":user,"address":address,"refresh_token":refresh}),
            )?;
            self.forget_token(&account.id);
            Ok(true)
        }.await)
    }

    pub async fn remove_sign_in(&self, account: &Account) -> Outcome<()> {
        self.vault.remove_flow(&account.id);
        outcome(async {
            let _turn = self.vault.turn(&account.id, true).await?;
            self.vault.remove(&account.id)?;
            self.forget_token(&account.id);
            Ok(())
        }.await)
    }

    // ---- requests

    async fn token(&self, to: Destination<'_>, rejected: Option<&str>) -> Result<String> {
        let account = to.account;
        let _turn = self.vault.turn(&account.id, to.allow_request.is_none()).await?;
        let saved = self.vault.read(&account.id)?.ok_or(Outcome::SignInRefused)?;
        if !account.signed_in || nonempty(&saved["user_id"]) != account.user_id.as_deref() {
            return Err(Outcome::SignInRefused);
        }
        let refresh = nonempty(&saved["refresh_token"]).ok_or(Outcome::SignInRefused)?;
        {
            let mut tokens = self.tokens.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(token) = tokens.get(&account.id).filter(|t| {
                t.refresh == refresh
                    && unix_millis() < t.until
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
        let response = m365::refresh_request(
            &self.web.http(), &url, &self.target.client_id, refresh, SCOPES, to.allow_request,
        )
        .await
        .map_err(|body| if body.is_string() { not_done(true) } else { Outcome::SignInRefused })?;
        let next = m365::rotated_sign_in(&saved, &response);
        if next != saved {
            // A rotated refresh token must be stored before its access token is used.
            self.vault.save(&account.id, &next)?;
        }
        let (access, life) = m365::access_token(&response).ok_or_else(|| not_done(true))?;
        let token = CachedToken {
            refresh: nonempty(&next["refresh_token"]).unwrap_or(refresh).into(),
            access: access.clone(),
            until: unix_millis().saturating_add(life.as_millis() as u64),
        };
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(account.id.clone(), token);
        Ok(access)
    }

    async fn request(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&str>,
        revision: Option<&str>,
    ) -> std::result::Result<Posted, NoAnswer> {
        let bearer = format!("Bearer {token}");
        let mut headers = vec![("Authorization", bearer.as_str()), ("Prefer", PREFER)];
        if body.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        if let Some(revision) = revision {
            headers.push(("If-Match", revision));
        }
        self.web.send(method, url, &headers, body).await
    }

    async fn graph(
        &self,
        to: Destination<'_>,
        method: &str,
        url: &str,
        body: Option<Value>,
        revision: Option<&str>,
    ) -> Result<Answer> {
        let body = body.map(|body| body.to_string());
        let deferred = || to.allow_request.is_some_and(|allow| !allow());
        let mut token = self.token(to, None).await?;
        let mut again = true;
        let response = loop {
            if deferred() {
                return Err(not_done(true));
            }
            let response = self.request(method, url, &token, body.as_deref(), revision).await;
            if again && matches!(&response, Ok(posted) if posted.answer.status == 401) {
                again = false;
                token = self.token(to, Some(&token)).await?;
                continue;
            }
            break response;
        };
        let write = method != "GET";
        match response {
            Ok(posted) => match posted.answer.status {
                200..=299 => Ok(posted.answer),
                400.. => Err(graph_failure(posted, write)),
                _ => Err(not_done(false)),
            },
            Err(NoAnswer::Unsure) if write => Err(Outcome::Unknown),
            Err(_) => Err(not_done(true)),
        }
    }

    fn events_url(&self, to: Destination<'_>) -> String {
        format!(
            "{}/me/calendars/{}/events",
            self.target.graph,
            path_encode(to.calendar_id)
        )
    }

    async fn pages(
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
            let page = response_json(self.graph(to, "GET", &url, None, None).await?)?;
            collect(page["value"].as_array().ok_or_else(|| not_done(true))?)?;
            match page.get("@odata.nextLink") {
                None | Some(Value::Null) => return Ok(()),
                Some(link) => url = nonempty(link).ok_or_else(|| not_done(true))?.into(),
            }
        }
    }
}

impl<W: Web, V: Vault> Remote for &Microsoft<W, V> {
    async fn list_calendars(&self, account: &Account) -> Outcome<Vec<Choice>> {
        outcome(async {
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
            ).await?;
            Ok(calendars)
        }.await)
    }

    async fn find_by_tag(&self, to: Destination<'_>, tag: &str) -> Outcome<Option<RemoteEvent>> {
        outcome(async {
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
            }).await?;
            found.as_ref().map(remote_event).transpose()
        }.await)
    }

    async fn get(&self, to: Destination<'_>, id: &str) -> Outcome<RemoteEvent> {
        outcome(async {
            let url = format!(
                "{}/{}?$select={SELECT}",
                self.events_url(to),
                path_encode(id)
            );
            remote_event(&response_json(self.graph(to, "GET", &url, None, None).await?)?)
        }.await)
    }

    async fn create(
        &self,
        to: Destination<'_>,
        tag: &str,
        transaction_id: &str,
        event: &Event,
        app_title: &str,
        offset_min: i32,
    ) -> Outcome<RemoteEvent> {
        outcome(async {
            let guests: Vec<_> = event.attendee.iter().map(Guest::new).collect();
            let mut body = managed(event, &guests, offset_min);
            body["transactionId"] = json!(transaction_id);
            body["singleValueExtendedProperties"] = json!([{"id":PROPERTY_ID,"value":tag}]);
            body["body"] = json!({"contentType":"text","content":format!("Managed in {app_title}. Change it there, not here.")});
            let response = self.graph(to, "POST", &self.events_url(to), Some(body), None).await?;
            let value = response_json(response).map_err(|_| Outcome::Unknown)?;
            let id = nonempty(&value["id"]).ok_or(Outcome::Unknown)?;
            Ok(RemoteEvent {
                id: id.into(),
                revision: value["@odata.etag"].as_str().map(String::from),
                event: event.clone(),
                guests,
            })
        }.await)
    }

    async fn update(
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
        outcome(self.graph(to, "PATCH", &url, Some(body), revision).await.map(|_| ()))
    }

    async fn delete(&self, to: Destination<'_>, id: &str, revision: Option<&str>) -> Outcome<()> {
        let url = format!("{}/{}", self.events_url(to), path_encode(id));
        outcome(self.graph(to, "DELETE", &url, None, revision).await.map(|_| ()))
    }
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn response_json(answer: Answer) -> Result<Value> {
    answer
        .body
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| not_done(true))
}

/// What a refusal from Graph means. After a write, a fault of its own (5xx)
/// leaves open whether it was carried out.
pub fn graph_failure(posted: Posted, write: bool) -> Failure {
    let status = posted.answer.status;
    let wait = posted.answer.retry_after;
    match status {
        401 => Outcome::SignInRefused,
        403 if explicitly_missing_permission(posted) => Outcome::SignInRefused,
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

fn explicitly_missing_permission(posted: Posted) -> bool {
    if posted.authenticate.is_some_and(|h| {
        h.to_ascii_lowercase()
            .contains("error=\"insufficient_scope\"")
    }) {
        return true;
    }
    let Ok(value) = response_json(posted.answer) else {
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

pub fn write_time(millis: i64, offset_min: i32) -> Value {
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

pub fn managed(event: &Event, guests: &[Guest], offset_min: i32) -> Value {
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

fn ms(seconds: u64) -> i64 {
    seconds.saturating_mul(1000).min(i64::MAX as u64) as i64
}
