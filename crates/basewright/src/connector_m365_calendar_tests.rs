use super::*;
use crate::{
    backup::{self, Scratch},
    calendar_server::CalendarHost,
    connector_m365_tests::Seen,
    connector_server::Manager,
};
use basewright_core::{
    calendars::{microsoft::{graph_failure, managed, write_time, PROPERTY_ID, SCOPES}, service::Host, ShowAs},
    connectors::sending::Delivery,
    http::{Request, Server},
    users,
};
use serde_json::json;
use std::{
    collections::VecDeque,
    io::Write,
    sync::{mpsc, Arc},
    thread,
};

const ACCESS: &str = "graph-access-test-secret";
const REFRESH: &str = "first-refresh-test-secret";
const ROTATED: &str = "rotated-refresh-test-secret";
const DEVICE: &str = "device-code-test-secret";
const OWNER: &str = "owner@example.test";
const GUEST: &str = "guest@example.test";
const TITLE: &str = "Confidential event";
const START: i64 = 1_798_761_600_000;
const CALENDAR: &str = "A+B/C=";
const CALENDAR_PATH: &str = "/v1.0/me/calendars/A%2BB%2FC%3D/events";
const EVENT_ID: &str = "ev+id/=";
const CONTRACT: &str = r#"
app: {name: calendar-tests, title: Calendar tests}
entities:
  Booking:
    fields:
      title: {type: text}
      day: {type: date}
      status: {type: enum, values: [CONFIRMED, CANCELLED]}
      invitee: {type: email}
    calendar_push:
      calendar: training
      where: "status == 'CONFIRMED'"
      event: {title: title, date: day, attendee: invitee}
"#;

type Reply = (u16, Vec<(&'static str, String)>, Value);

fn reply(status: u16, body: Value) -> Reply {
    (status, vec![], body)
}

struct Mock {
    base: String,
    server: Arc<tiny_http::Server>,
    worker: Option<thread::JoinHandle<()>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    fn new(
        make_handler: impl FnOnce(&str) -> Box<dyn FnMut(&Seen) -> Option<Reply> + Send>,
    ) -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let base = format!("http://{}", server.server_addr());
        let mut handle = make_handler(&base);
        let seen = Arc::new(Mutex::new(vec![]));
        let worker = {
            let (server, seen) = (server.clone(), seen.clone());
            thread::spawn(move || {
                while let Ok(mut request) = server.recv() {
                    let mut item = Seen {
                        method: request.method().as_str().into(),
                        url: request.url().into(),
                        headers: request
                            .headers()
                            .iter()
                            .map(|h| (h.field.as_str().to_string(), h.value.as_str().into()))
                            .collect(),
                        body: String::new(),
                    };
                    request.as_reader().read_to_string(&mut item.body).unwrap();
                    seen.lock().unwrap().push(item.clone());
                    if let Some((status, headers, body)) = handle(&item) {
                        let text = if status == 204 {
                            String::new()
                        } else {
                            body.to_string()
                        };
                        let mut response =
                            tiny_http::Response::from_string(text).with_status_code(status);
                        for (name, value) in headers {
                            response.add_header(
                                tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
                                    .unwrap(),
                            );
                        }
                        let _ = request.respond(response);
                    } else {
                        let mut writer = request.into_writer();
                        let _ = writer.write_all(b"broken response\r\n");
                        let _ = writer.flush();
                    }
                }
            })
        };
        Self {
            base,
            server,
            worker: Some(worker),
            seen,
        }
    }

    fn target(&self) -> m365::Target {
        m365::Target {
            login: self.base.clone(),
            graph: format!("{}/v1.0", self.base),
            tenant: "tenant".into(),
            client_id: "public-client".into(),
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn graph(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|r| r.url.starts_with("/v1.0/"))
            .collect()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.server.unblock();
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn form(request: &Seen, key: &str) -> String {
    request
        .body
        .split('&')
        .find_map(|field| {
            let (k, v) = field.split_once('=')?;
            (k == key).then(|| basewright_core::pct(v))
        })
        .unwrap()
}

fn token(access: &str, refresh: &str) -> Reply {
    reply(
        200,
        json!({"access_token":access,"refresh_token":refresh,"expires_in":3600,"scope":"User.Read Calendars.ReadWrite"}),
    )
}

fn account() -> Account {
    Account {
        id: "testaccount".into(),
        provider: "microsoft365".into(),
        user_id: Some("owner-id".into()),
        address: Some(OWNER.into()),
        signed_in: true,
        sign_in: None,
    }
}

fn provider(mock: &Mock, dir: &Path, account: &Account) -> MicrosoftCalendar {
    let provider = MicrosoftCalendar::new(dir, mock.target());
    assert_eq!(
        provider.connect(account, "owner-id", OWNER, REFRESH),
        Outcome::Done(true)
    );
    provider
}

fn destination(account: &Account) -> Destination<'_> {
    Destination {
        account,
        calendar_id: CALENDAR,
        allow_request: None,
    }
}

fn event() -> Event {
    Event {
        title: TITLE.into(),
        start: START,
        end: START + 86_400_000,
        all_day: true,
        location: Some("Room 7".into()),
        show_as: ShowAs::Tentative,
        attendee: Some(GUEST.into()),
    }
}

fn calendar(id: &str, editable: bool, owner: &str) -> Value {
    json!({"id":id,"name":id,"canEdit":editable,"owner":{"address":owner}})
}

fn check_headers(request: &Seen, access: &str) {
    assert_eq!(
        request.header("prefer"),
        Some("IdType=\"ImmutableId\", outlook.timezone=\"UTC\"")
    );
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {access}").as_str())
    );
    if matches!(request.method.as_str(), "POST" | "PATCH") {
        assert_eq!(request.header("content-type"), Some("application/json"));
    }
}

#[test]
fn calendar_graph_writes_exact_payloads_and_keeps_attendee_details() {
    let mock = Mock::new(|_| {
        Box::new(|r| {
            Some(match r.method.as_str() {
                "POST" if r.url.ends_with("/token") => token(ACCESS, ROTATED),
                "POST" => reply(201, json!({"id":EVENT_ID})),
                "GET" => reply(
                    200,
                    json!({
                        "id":EVENT_ID, "@odata.etag":"W/\"opaque+/=\"", "subject":"Hand edited", "isAllDay":false,
                        "start":{"dateTime":"2027-01-01T00:00:00.1234567","timeZone":"UTC"},
                        "end":{"dateTime":"2027-01-01T00:00:00.9876543","timeZone":"UTC"},
                        "location":{"displayName":"Room 7"},"showAs":"workingElsewhere","isCancelled":false,
                        "attendees":[{"emailAddress":{"address":GUEST,"name":"Guest Name"},"type":"optional"}]
                    }),
                ),
                "PATCH" => reply(200, json!({})),
                "DELETE" => reply(204, Value::Null),
                other => panic!("Unexpected method {other}"),
            })
        })
    });
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let account = account();
    let provider = provider(&mock, &scratch.0, &account);
    let to = destination(&account);
    let event = event();
    let tag = "Booking/id/training";
    let Outcome::Done(created) =
        provider.create(to, tag, "transaction-id", &event, "Calendar tests", 480)
    else {
        panic!("Could not create");
    };
    assert_eq!(created.id, EVENT_ID);
    let Outcome::Done(remote) = provider.get(to, EVENT_ID) else {
        panic!("Could not read")
    };
    assert_eq!(remote.event.start, START + 123);
    assert_eq!(remote.event.end, START + 987);
    assert_eq!(remote.event.show_as, ShowAs::WorkingElsewhere);
    assert_eq!(remote.event.location.as_deref(), Some("Room 7"));
    assert_eq!(remote.event.title, "Hand edited");
    assert!(!remote.event.all_day);

    let mut update = event.clone();
    update.location = None;
    update.show_as = ShowAs::Free;
    assert_eq!(
        provider.update(to, EVENT_ID, remote.revision.as_deref(), &update, &remote.guests, 480),
        Outcome::Done(())
    );
    assert_eq!(provider.delete(to, EVENT_ID, remote.revision.as_deref()), Outcome::Done(()));
    let requests = mock.graph();
    let [create, read, patch, delete] = &requests[..] else {
        panic!("Expected four Graph operations")
    };
    for request in &requests {
        check_headers(request, ACCESS);
    }
    assert_eq!(create.method, "POST");
    assert_eq!(create.url, CALENDAR_PATH);
    let event_path = format!("{CALENDAR_PATH}/ev%2Bid%2F%3D");
    assert_eq!(read.url, format!("{event_path}?$select=id,subject,start,end,isAllDay,location,showAs,attendees,isCancelled"));
    assert_eq!(patch.method, "PATCH");
    assert_eq!(patch.header("if-match"), Some("W/\"opaque+/=\""));
    assert_eq!(patch.url, event_path);
    assert_eq!(delete.method, "DELETE");
    assert_eq!(delete.header("if-match"), patch.header("if-match"));
    assert_eq!(delete.url, event_path);
    assert!(delete.body.is_empty());
    assert_eq!(delete.header("content-type"), None);

    let mut expected = json!({
        "subject":TITLE,"start":{"dateTime":"2027-01-01T00:00:00.000","timeZone":"UTC"},
        "end":{"dateTime":"2027-01-02T00:00:00.000","timeZone":"UTC"},"isAllDay":true,
        "location":{"displayName":"Room 7"},"showAs":"tentative",
        "attendees":[{"emailAddress":{"address":GUEST},"type":"required"}]
    });
    let mut create_body = expected.clone();
    create_body["body"] = json!({"contentType":"text","content":"Managed in Calendar tests. Change it there, not here."});
    create_body["transactionId"] = json!("transaction-id");
    create_body["singleValueExtendedProperties"] = json!([{
        "id":"String {00020386-0000-0000-C000-000000000046} Name X-Keelson-Calendar","value":tag
    }]);
    assert_eq!(
        serde_json::from_str::<Value>(&create.body).unwrap(),
        create_body
    );
    expected["location"]["displayName"] = json!("");
    expected["showAs"] = json!("free");
    expected["attendees"] =
        json!([{"emailAddress":{"address":GUEST,"name":"Guest Name"},"type":"optional"}]);
    assert_eq!(
        serde_json::from_str::<Value>(&patch.body).unwrap(),
        expected
    );
}

#[test]
fn calendar_writes_timed_events_in_mapped_zones_and_falls_back_to_utc() {
    let event = Event {
        start: START + 3_600_000,
        end: START + 17 * 3_600_000,
        all_day: false,
        ..event()
    };
    let singapore = managed(&event, &[], 480);
    assert_eq!(
        singapore["start"],
        json!({"dateTime":"2027-01-01T09:00:00.000","timeZone":"Singapore Standard Time"})
    );
    assert_eq!(
        singapore["end"],
        json!({"dateTime":"2027-01-02T01:00:00.000","timeZone":"Singapore Standard Time"})
    );

    let unmapped = managed(&event, &[], 345);
    assert_eq!(
        unmapped["start"],
        json!({"dateTime":"2027-01-01T01:00:00.000","timeZone":"UTC"})
    );
    assert_eq!(
        unmapped["end"],
        json!({"dateTime":"2027-01-01T17:00:00.000","timeZone":"UTC"})
    );
}

fn tagged_event(property_id: &str, tag: &str) -> Value {
    json!({"id":"first","subject":"Training","isAllDay":true,
        "start":write_time(START, 0),"end":write_time(START + 86_400_000, 0),"attendees":[],
        "singleValueExtendedProperties":[{"id":property_id,"value":tag}]})
}

#[test]
fn calendar_pages_and_quotes_tags_without_adopting_duplicates() {
    const TAG: &str = "Session/owner's event & +?/training";
    let tagged = |value: &str| tagged_event(PROPERTY_ID, value);
    let mock = Mock::new(|base| {
        let base = base.to_owned();
        Box::new(move |r| {
            Some(match r.url.split('?').next().unwrap() {
                "/tenant/oauth2/v2.0/token" => token(ACCESS, ROTATED),
                "/v1.0/me/calendars" => reply(
                    200,
                    json!({
                        "value":[calendar("owned", true, "OWNER@example.test"),calendar("locked", false, OWNER),
                            calendar("shared", true, "other@example.test")],
                        "@odata.nextLink":format!("{base}/v1.0/calendar-page?cursor=%2B")
                    }),
                ),
                "/v1.0/calendar-page" => {
                    reply(200, json!({"value":[calendar("second", true, OWNER)]}))
                }
                CALENDAR_PATH if r.url.contains("%2Fempty%2F") => reply(200, json!({"value":[]})),
                CALENDAR_PATH if r.url.contains("%2Fnear%2F") => reply(200, json!({"value":[tagged("Session/Near/training")]})),
                CALENDAR_PATH if r.url.contains("%2Fone%2F") => reply(200, json!({"value":[tagged("Session/One/training"),tagged("Session/one/training")]})),
                CALENDAR_PATH => reply(
                    200,
                    json!({
                        "value":[tagged(TAG)],"@odata.nextLink":format!("{base}/v1.0/event-page")
                    }),
                ),
                "/v1.0/event-page" => reply(200, json!({"value":[tagged(TAG)]})),
                _ => panic!("Unexpected mock path"),
            })
        })
    });
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let account = account();
    let provider = provider(&mock, &scratch.0, &account);
    assert_eq!(
        provider.list_calendars(&account),
        Outcome::Done(vec![
            Choice {
                id: "owned".into(),
                name: "owned".into()
            },
            Choice {
                id: "second".into(),
                name: "second".into()
            },
        ])
    );
    let to = destination(&account);
    assert_eq!(
        provider.find_by_tag(to, TAG),
        Outcome::NotDone {
            retryable: false,
            retry_after: None
        }
    );
    assert_eq!(
        provider.find_by_tag(to, "Session/empty/training"),
        Outcome::Done(None)
    );
    assert_eq!(provider.find_by_tag(to, "Session/near/training"), Outcome::Done(None));
    assert!(matches!(provider.find_by_tag(to, "Session/one/training"), Outcome::Done(Some(event)) if event.id == "first"));
    let requests = mock.graph();
    assert_eq!(requests.len(), 7);
    assert_eq!(requests[1].url, "/v1.0/calendar-page?cursor=%2B");
    let (query, expand) = requests[2].url.split_once("$filter=").unwrap().1.split_once("&$expand=").unwrap();
    assert_eq!(basewright_core::pct(expand), format!("singleValueExtendedProperties($filter=id eq '{PROPERTY_ID}')"));
    assert!(query.contains("owner%27%27s%20event%20%26%20%2B%3F"));
    assert_eq!(basewright_core::pct(query), format!(
        "singleValueExtendedProperties/any(p:p/id eq '{PROPERTY_ID}' and p/value eq 'Session/owner''s event & +?/training')"
    ));
    for request in &requests {
        check_headers(request, ACCESS);
    }
}

#[test]
fn calendar_finds_a_tag_with_a_lowercase_property_guid() {
    const TAG: &str = "Session/case/training";
    let mock = Mock::new(|_| {
        Box::new(|request| {
            Some(if request.url.ends_with("/token") {
                token(ACCESS, ROTATED)
            } else {
                let item = tagged_event(
                    "String {00020386-0000-0000-c000-000000000046} Name X-Keelson-Calendar",
                    TAG,
                );
                reply(200, json!({"value":[item]}))
            })
        })
    });
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let account = account();
    let provider = provider(&mock, &scratch.0, &account);
    assert!(matches!(
        provider.find_by_tag(destination(&account), TAG),
        Outcome::Done(Some(event)) if event.id == "first"
    ));
}

#[test]
fn calendar_retries_a_lookup_when_a_returned_event_lacks_the_tag_property() {
    const TAG: &str = "Session/missing/training";
    let mut items = VecDeque::from([
        json!({"id":"first"}),
        json!({"id":"first","singleValueExtendedProperties":[]}),
        tagged_event("String {00020386-0000-0000-C000-000000000046} Name Other", TAG),
    ]);
    let mock = Mock::new(|_| {
        Box::new(move |request| {
            Some(if request.url.ends_with("/token") {
                token(ACCESS, ROTATED)
            } else {
                reply(200, json!({"value":[items.pop_front().unwrap()]}))
            })
        })
    });
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let account = account();
    let provider = provider(&mock, &scratch.0, &account);
    for _ in 0..3 {
        assert_eq!(
            provider.find_by_tag(destination(&account), TAG),
            Outcome::NotDone {
                retryable: true,
                retry_after: None,
            }
        );
    }
}

#[test]
fn calendar_refresh_is_once_and_persisted_before_graph_uses_each_token() {
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let file = scratch
        .0
        .join("connectors/calendar-account-testaccount.token.json");
    let mock = Mock::new(|_| {
        let file = file.clone();
        let mut refreshes = 0;
        Box::new(move |r| {
            Some(if r.url.ends_with("/token") {
                refreshes += 1;
                assert_eq!(form(r, "grant_type"), "refresh_token");
                assert_eq!(
                    form(r, "scope"),
                    "offline_access openid profile User.Read Calendars.ReadWrite"
                );
                assert_eq!(
                    form(r, "refresh_token"),
                    match refreshes {
                        1 => REFRESH,
                        2 => ROTATED,
                        3 => "final-refresh-value",
                        _ => panic!("Refresh was attempted again"),
                    }
                );
                match refreshes {
                    1 => token(ACCESS, ROTATED),
                    2 => token("new-graph-access", "final-refresh-value"),
                    _ => reply(
                        400,
                        json!({"error":"invalid_grant","error_description":REFRESH}),
                    ),
                }
            } else {
                let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                check_headers(
                    r,
                    if refreshes == 1 {
                        ACCESS
                    } else {
                        "new-graph-access"
                    },
                );
                assert_eq!(
                    saved["refresh_token"],
                    if refreshes == 1 {
                        ROTATED
                    } else {
                        "final-refresh-value"
                    }
                );
                assert!(saved.get("access_token").is_none());
                reply(
                    401,
                    json!({"error":{"message":format!("{ACCESS} {TITLE} {GUEST}")}}),
                )
            })
        })
    });
    let account = account();
    let provider = provider(&mock, &scratch.0, &account);
    let to = destination(&account);
    assert_eq!(provider.delete(to, EVENT_ID, None), Outcome::SignInRefused);
    assert_eq!(mock.graph().len(), 2);
    assert_eq!(provider.get(to, EVENT_ID), Outcome::SignInRefused);
    assert_eq!(mock.graph().len(), 3);
    assert_eq!(
        mock.seen()
            .iter()
            .filter(|r| r.url.ends_with("/token"))
            .count(),
        3
    );
}

#[test]
fn calendar_classifies_graph_failures_and_never_replays_ambiguous_writes() {
    let wait = |status| (status, vec![("Retry-After", "42".into())], Value::Null);
    let denied =
        json!({"error":{"code":"ErrorAccessDenied","message":format!("{ACCESS} {TITLE} {GUEST}")}});
    let mut answers = VecDeque::from([
        Some(reply(404, Value::Null)),
        Some(reply(410, Value::Null)),
        Some(reply(400, denied.clone())),
        Some(reply(403, denied.clone())),
        Some(reply(409, Value::Null)),
        Some(reply(412, Value::Null)),
        Some(reply(422, Value::Null)),
        Some(reply(
            403,
            json!({"error":{"message":"Either scp or roles claim need to be present in the token."}}),
        )),
        Some(wait(429)),
        Some(wait(503)),
        Some(reply(503, Value::Null)),
        Some(reply(500, denied)),
        Some(reply(504, Value::Null)),
        None,
        Some(reply(200, json!({"id":EVENT_ID,"isCancelled":true}))),
    ]);
    let mock = Mock::new(|_| {
        Box::new(move |r| {
            if r.url.ends_with("/token") {
                Some(token(ACCESS, ROTATED))
            } else {
                answers.pop_front().expect("Unexpected retry")
            }
        })
    });
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let account = account();
    let provider = provider(&mock, &scratch.0, &account);
    let to = destination(&account);
    let rejected = Outcome::NotDone {
        retryable: false,
        retry_after: None,
    };
    let retry = Outcome::NotDone {
        retryable: true,
        retry_after: Some(Duration::from_secs(42)),
    };
    for expected in [
        Outcome::Gone,
        Outcome::Gone,
        rejected.clone(),
        rejected.clone(),
        rejected.clone(),
        Outcome::NotDone {
            retryable: true,
            retry_after: None,
        },
        rejected,
        Outcome::SignInRefused,
        retry.clone(),
        retry,
        Outcome::Unknown,
        Outcome::Unknown,
        Outcome::Unknown,
        Outcome::Unknown,
    ] {
        assert_eq!(provider.delete(to, EVENT_ID, None), expected);
    }
    assert_eq!(provider.get(to, EVENT_ID), Outcome::Gone);
    assert_eq!(mock.graph().len(), 15);
    assert!(mock.graph().iter().all(|request| request.header("if-match").is_none()));
}

#[test]
fn calendar_http_precondition_failure_is_retryable() {
    let posted = Posted { answer: Answer { status: 412, retry_after: None, body: Ok(b"{}".to_vec()) }, authenticate: None };
    assert_eq!(graph_failure(posted, true), not_done(true));
}

#[test]
fn calendar_graph_errors_keep_secrets_titles_and_addresses_out_of_logs() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "connector_m365_calendar::tests::calendar_classifies_graph_failures_and_never_replays_ambiguous_writes",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for private in [ACCESS, REFRESH, ROTATED, TITLE, OWNER, GUEST] {
        assert!(
            !stdout.contains(private) && !stderr.contains(private),
            "Calendar logs contain private data"
        );
    }
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{stderr}"
    );
}

#[test]
fn calendar_timeout_after_a_write_is_unknown() {
    let mock = Mock::new(|_| {
        Box::new(|request| {
            if request.url.ends_with("/token") {
                return Some(token(ACCESS, ROTATED));
            }
            thread::sleep(Duration::from_millis(750));
            Some(reply(204, Value::Null))
        })
    });
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let account = account();
    let mut provider = provider(&mock, &scratch.0, &account);
    provider.0.web.0 = ureq::AgentBuilder::new()
        .max_idle_connections(0)
        .timeout(Duration::from_millis(350))
        .build();
    assert_eq!(
        provider.delete(destination(&account), EVENT_ID, None),
        Outcome::Unknown
    );
    assert_eq!(mock.graph().len(), 1);
}

struct Fixture {
    dir: Scratch,
    manager: Manager,
    server: Server,
    cookie: String,
}

impl Fixture {
    fn new(mock: &Mock) -> Self {
        basewright_core::set_time(Some(START as u64));
        let dir = Scratch::new(&std::env::temp_dir()).unwrap();
        let contract = dir.0.join("contract.yaml");
        let db = dir.0.join("basewright.db");
        fs::write(&contract, CONTRACT).unwrap();
        let app = crate::open_app(contract.to_str().unwrap(), db.to_str().unwrap()).unwrap();
        users::create_first_admin(&app.db, "owner", "calendar test password").unwrap();
        let cookie = format!(
            "{}={}",
            users::COOKIE,
            users::start_session(&app.db, "owner").unwrap()
        );
        let host = Arc::new(CalendarHost::with_target(&dir.0, true, mock.target()));
        let manager = Manager::for_server(
            contract.to_str().unwrap(),
            db.to_str().unwrap(),
            Delivery {
                production: true,
                redirect: None,
            },
        )
        .with_calendar_host(host);
        let mut server = Server::new(app, "http://localhost", false, true);
        server.calendars = Some(manager.calendars());
        server.connectors = Some(Arc::new(manager.clone()));
        Self {
            dir,
            manager,
            server,
            cookie,
        }
    }

    fn request(&mut self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let response = self.server.handle(&Request {
            method: method.into(),
            path: path.into(),
            query: String::new(),
            body: body.to_string().into_bytes(),
            headers: vec![("Cookie".into(), self.cookie.clone())],
            peer_loopback: true,
            peer_ip: None,
        });
        for secret in [
            ACCESS,
            REFRESH,
            ROTATED,
            DEVICE,
            "first-device-access",
            "second-device-access",
            "other-user-refresh",
        ] {
            assert!(!String::from_utf8_lossy(&response.body).contains(secret));
            assert!(!response
                .headers
                .iter()
                .any(|(_, value)| value.contains(secret)));
        }
        (
            response.status,
            serde_json::from_slice(&response.body).unwrap(),
        )
    }

    fn call(&mut self, method: &str, path: &str, body: Value) -> Value {
        let (status, body) = self.request(method, path, body);
        assert!(
            (200..300).contains(&status),
            "{method} {path} answered {status} {body}"
        );
        body
    }

    fn sign_in_and_name(&mut self) -> String {
        let pending = self.call("POST", "/api/v1/calendars/accounts", json!({}));
        assert_eq!(pending["state"], "pending");
        assert_eq!(pending["user_code"], "LOGIN-CODE");
        assert_eq!(
            pending["verification_uri"],
            "https://example.test/devicelogin"
        );
        let id = pending["id"].as_str().unwrap().to_owned();
        let path = format!("/api/v1/calendars/accounts/{id}/connect");
        assert_eq!(self.call("GET", &path, json!({}))["state"], "pending");
        advance_poll_time();
        let connected = self.call("GET", &path, json!({}));
        assert_eq!(
            connected,
            json!({"id":id,"state":"connected","address":OWNER})
        );
        let choices = self.call(
            "GET",
            &format!("/api/v1/calendars/accounts/{id}/choices"),
            json!({}),
        );
        assert_eq!(choices["items"], json!([{"id":CALENDAR,"name":CALENDAR}]));
        let named = self.call(
            "PUT",
            "/api/v1/calendars/training",
            json!({"account":id,"calendar_id":CALENDAR}),
        );
        assert_eq!(named["enabled"], false);
        id
    }

    fn book(&mut self) -> String {
        self.call(
            "POST",
            "/api/v1/records/Booking",
            json!({
                "title":TITLE,"day":"2027-02-01","status":"CONFIRMED","invitee":GUEST
            }),
        )["id"]
            .as_str()
            .unwrap()
            .into()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        basewright_core::set_time(None);
    }
}

fn advance_poll_time() {
    basewright_core::set_time(Some(basewright_core::unix_millis() + 1000));
}

type Gate = (mpsc::Sender<()>, mpsc::Receiver<()>);

fn booking_graph(mut gate: Option<(&'static str, Gate)>) -> Mock {
    Mock::new(|_| {
        let mut polls = 0;
        let mut event: Option<Value> = None;
        Box::new(move |r| {
            let path = r.url.split('?').next().unwrap();
            if gate
                .as_ref()
                .is_some_and(|(method, _)| *method == r.method && path == CALENDAR_PATH)
            {
                let (_, (entered, resume)) = gate.take().unwrap();
                entered.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(10)).unwrap();
            }
            Some(match (r.method.as_str(), path) {
                ("POST", "/tenant/oauth2/v2.0/devicecode") => {
                    assert_eq!(
                        form(r, "scope"),
                        "offline_access openid profile User.Read Calendars.ReadWrite"
                    );
                    assert_eq!(form(r, "client_id"), "public-client");
                    reply(
                        200,
                        json!({"device_code":DEVICE,"user_code":"LOGIN-CODE","interval":1,
                        "verification_uri":"https://example.test/devicelogin","expires_in":120}),
                    )
                }
                ("POST", "/tenant/oauth2/v2.0/token")
                    if form(r, "grant_type") == "refresh_token" =>
                {
                    assert_eq!(form(r, "scope"), SCOPES);
                    assert!([REFRESH, ROTATED].contains(&form(r, "refresh_token").as_str()));
                    token(ACCESS, ROTATED)
                }
                ("POST", "/tenant/oauth2/v2.0/token") => {
                    assert_eq!(form(r, "device_code"), DEVICE);
                    assert_eq!(
                        form(r, "grant_type"),
                        "urn:ietf:params:oauth:grant-type:device_code"
                    );
                    polls += 1;
                    if polls == 1 {
                        token("first-device-access", REFRESH)
                    } else {
                        token("second-device-access", "other-user-refresh")
                    }
                }
                ("GET", "/v1.0/me") => {
                    assert!(r.url.ends_with("?$select=id,mail,userPrincipalName"));
                    if polls == 1 {
                        check_headers(r, "first-device-access");
                        reply(
                            200,
                            json!({"id":"owner-id","mail":OWNER,"userPrincipalName":"alternative@example.test"}),
                        )
                    } else {
                        check_headers(r, "second-device-access");
                        // Keep the address the same. Identity is decided by /me id.
                        reply(200, json!({"id":"different-user","mail":OWNER}))
                    }
                }
                ("GET", "/v1.0/me/calendars") => {
                    reply(200, json!({"value":[calendar(CALENDAR, true, OWNER)]}))
                }
                ("GET", CALENDAR_PATH) => {
                    reply(200, json!({"value":event.iter().collect::<Vec<_>>()}))
                }
                ("POST", CALENDAR_PATH) => {
                    assert!(event.is_none());
                    let mut sent: Value = serde_json::from_str(&r.body).unwrap();
                    sent["id"] = json!(EVENT_ID);
                    sent["isCancelled"] = json!(false);
                    event = Some(sent);
                    reply(201, json!({"id":EVENT_ID}))
                }
                ("GET", "/v1.0/me/calendars/A%2BB%2FC%3D/events/ev%2Bid%2F%3D") => {
                    reply(200, event.clone().unwrap())
                }
                ("PATCH", "/v1.0/me/calendars/A%2BB%2FC%3D/events/ev%2Bid%2F%3D") => {
                    let update: Value = serde_json::from_str(&r.body).unwrap();
                    let event = event.as_mut().unwrap().as_object_mut().unwrap();
                    event.extend(update.as_object().unwrap().clone());
                    reply(204, Value::Null)
                }
                ("DELETE", "/v1.0/me/calendars/A%2BB%2FC%3D/events/ev%2Bid%2F%3D") => {
                    assert!(event.take().is_some());
                    reply(204, Value::Null)
                }
                _ => panic!("Unexpected Graph request {} {}", r.method, r.url),
            })
        })
    })
}

#[test]
fn calendar_http_sign_in_preview_send_tick_cancellation_and_remove_account() {
    let mock = booking_graph(None);
    let mut f = Fixture::new(&mock);
    let account = f.sign_in_and_name();
    let file = f
        .dir
        .0
        .join(format!("connectors/calendar-account-{account}.token.json"));
    let old = fs::read(&file).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let settings = f.dir.0.join("connectors/calendars.settings.json");
        assert_eq!(
            fs::metadata(settings).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let connect_path = format!("/api/v1/calendars/accounts/{account}/connect");
    assert_eq!(f.call("POST", &connect_path, json!({}))["state"], "pending");
    advance_poll_time();
    let refusal = f.request("GET", &connect_path, json!({}));
    assert_eq!(refusal.0, 409);
    assert_eq!(refusal.1["error"]["code"], "different_user");
    assert_eq!(fs::read(&file).unwrap(), old);

    let record = f.book();
    let shown = f.call("GET", "/api/v1/calendars/training/preview", json!({}));
    assert_eq!(shown["items"][0]["action"], "create");
    assert_eq!(shown["items"][0]["would_email"], json!([GUEST]));
    let sent = f.call(
        "POST",
        "/api/v1/calendars/training/send",
        json!({"entity":"Booking","record":record,"account":shown["account"],"calendar_id":shown["calendar_id"],"expected_event":shown["items"][0]["event"]}),
    );
    assert_eq!(sent["state"], "synced");
    assert_eq!(sent["provider_event_id"], EVENT_ID);
    let writes = || {
        mock.graph()
            .into_iter()
            .filter(|r| r.method != "GET")
            .map(|r| r.method)
            .collect::<Vec<_>>()
    };
    assert_eq!(writes(), ["POST"]);
    assert_eq!(
        f.call("PUT", "/api/v1/calendars/training", json!({"enabled":true,"account":shown["account"],"calendar_id":shown["calendar_id"]}))["enabled"],
        true
    );
    f.manager.tick_calendars();
    assert_eq!(writes(), ["POST"]);
    let jobs = f.call("GET", "/api/v1/connectors/jobs", json!({}));
    let job = jobs["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "calendar")
        .unwrap();
    assert!(job["enabled"].as_bool().unwrap());
    assert!(job["last_run"].is_string());

    let proposed = CONTRACT.replace(
        "title: title, date:",
        "title: \"title + ' (approved)'\", date:",
    );
    let proposal = f.call(
        "POST",
        "/api/v1/changes",
        json!({"contract":proposed,"summary":"Change the calendar title"}),
    );
    f.call(
        "POST",
        &format!(
            "/api/v1/changes/{}/approve",
            proposal["id"].as_str().unwrap()
        ),
        json!({}),
    );
    fs::write(f.dir.0.join("contract.yaml"), CONTRACT).unwrap();
    f.manager.tick_calendars();
    assert_eq!(writes(), ["POST", "PATCH"]);
    let update = mock
        .graph()
        .into_iter()
        .find(|r| r.method == "PATCH")
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&update.body).unwrap()["subject"],
        format!("{TITLE} (approved)")
    );

    f.call(
        "PATCH",
        &format!("/api/v1/records/Booking/{record}"),
        json!({"status":"CANCELLED"}),
    );
    f.manager.tick_calendars();
    let listed = f.call("GET", "/api/v1/calendars/events", json!({}));
    assert_eq!(listed["items"][0]["state"], "removed");
    assert_eq!(writes(), ["POST", "PATCH", "DELETE"]);
    assert_eq!(
        f.call(
            "DELETE",
            &format!("/api/v1/calendars/accounts/{account}"),
            json!({})
        )["removed"],
        true
    );
    assert!(!file.exists());
}

#[test]
fn calendar_http_sign_in_reports_refusal_and_expiry() {
    let mock = Mock::new(|_| {
        Box::new(|r| {
            Some(match r.url.as_str() {
                "/tenant/oauth2/v2.0/devicecode" => reply(
                    200,
                    json!({"device_code":DEVICE,"user_code":"LOGIN-CODE","interval":1,
                        "verification_uri":"https://example.test/devicelogin","expires_in":120}),
                ),
                "/tenant/oauth2/v2.0/token" => reply(400, json!({"error":"authorization_declined"})),
                _ => panic!("Unexpected sign-in request {} {}", r.method, r.url),
            })
        })
    });
    let mut f = Fixture::new(&mock);
    let pending = f.call("POST", "/api/v1/calendars/accounts", json!({}));
    let path = format!("/api/v1/calendars/accounts/{}/connect", pending["id"].as_str().unwrap());
    advance_poll_time();
    assert_eq!(f.call("GET", &path, json!({}))["state"], "refused");
    let again = f.call("POST", &path, json!({}));
    basewright_core::set_time(Some(again["expires_at"].as_u64().unwrap()));
    assert_eq!(f.call("GET", &path, json!({}))["state"], "expired");
    assert_eq!(f.call("GET", "/api/v1/calendars", json!({}))["accounts"][0]["signed_in"], false);
}

#[test]
fn calendar_backup_excludes_connectors_and_a_full_nonproduction_copy_cannot_write() {
    let mock = booking_graph(None);
    let mut f = Fixture::new(&mock);
    let account = f.sign_in_and_name();
    let record = f.book();
    let shown = f.call("GET", "/api/v1/calendars/training/preview", json!({}));
    f.call("PUT", "/api/v1/calendars/training", json!({"enabled":true,"account":shown["account"],"calendar_id":shown["calendar_id"]}));
    let db = f.dir.0.join("basewright.db");
    let contract = f.dir.0.join("contract.yaml");
    let archive = f.dir.0.join("archives");
    let key = [7; 32];
    let (name, _, _) = crate::backup_cli::publish(
        db.to_str().unwrap(),
        contract.to_str().unwrap(),
        &backup::Folder(archive.clone()),
        &key,
    )
    .unwrap();
    let copy = f.dir.0.join("copy");
    backup::restore(&archive.join(name), &key, &copy).unwrap();
    assert!(!copy.join("connectors").exists());

    let original = f.dir.0.join("connectors");
    fs::create_dir(copy.join("connectors")).unwrap();
    for name in [
        "calendars.settings.json".to_string(),
        format!("calendar-account-{account}.token.json"),
    ] {
        fs::copy(original.join(&name), copy.join("connectors").join(&name)).unwrap();
    }
    let copy_contract = copy.join("contract.yaml");
    let copy_db = copy.join(crate::backup::ARCHIVE_DB);
    let copy_manager = Manager::for_server(
        copy_contract.to_str().unwrap(),
        copy_db.to_str().unwrap(),
        Delivery::default(),
    )
    .with_calendar_host(Arc::new(CalendarHost::with_target(
        &copy,
        false,
        mock.target(),
    )));
    let before = mock.seen().len();
    assert!(!copy_manager.calendars().settings().enabled().unwrap());
    copy_manager.tick_calendars();
    let copy_app =
        crate::open_app(copy_contract.to_str().unwrap(), copy_db.to_str().unwrap()).unwrap();
    let mut server = Server::new(copy_app, "http://localhost", false, true);
    server.calendars = Some(copy_manager.calendars());
    let response = server.handle(&Request {
        method: "POST".into(),
        path: "/api/v1/calendars/training/send".into(),
        query: String::new(),
        body: json!({"entity":"Booking","record":record,"account":shown["account"],"calendar_id":shown["calendar_id"],"expected_event":shown["items"][0]["event"]})
            .to_string()
            .into_bytes(),
        headers: vec![("Cookie".into(), f.cookie.clone())],
        peer_loopback: true,
        peer_ip: None,
    });
    assert_eq!(response.status, 409);
    assert!(String::from_utf8_lossy(&response.body).contains("not running in production mode"));
    assert_eq!(mock.seen().len(), before);
    let dev = Manager::for_server_mode(
        contract.to_str().unwrap(),
        db.to_str().unwrap(),
        Delivery {
            production: true,
            redirect: None,
        },
        true,
    );
    assert!(!dev.calendars().settings().enabled().unwrap());
    dev.tick_calendars();
    assert_eq!(mock.seen().len(), before);
}

#[test]
fn calendar_slow_rest_send_and_mcp_preview_leave_the_native_write_queue_free() {
    for (method, path, graph_method) in [
        ("POST", "/api/v1/calendars/training/send", "POST"),
        ("POST", "/mcp", "GET"),
    ] {
        let (entered, in_graph) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let mock = booking_graph(Some((graph_method, (entered, resume))));
        let mut f = Fixture::new(&mock);
        f.sign_in_and_name();
        let record = f.book();
        let payload = if path == "/mcp" {
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"calendar_preview","arguments":{"name":"training"}
            }})
        } else {
            let shown = f.call("GET", "/api/v1/calendars/training/preview", json!({}));
            json!({"entity":"Booking","record":record,"account":shown["account"],"calendar_id":shown["calendar_id"],"expected_event":shown["items"][0]["event"]})
        };
        let http = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let base = format!("http://{}", http.server_addr());
        let write_lock = crate::performance::WriteQueue::default();
        let timings = crate::performance::Store::new(f.dir.0.join("performance.json"), 1, 2, basewright_core::unix_millis);
        let database = f.dir.0.join("basewright.db");
        let contract = f.dir.0.join("contract.yaml");
        let streams =
            crate::live_stream::Streams::start(database.to_str().unwrap(), Default::default())
                .unwrap();
        thread::scope(|scope| {
            for _ in 0..2 {
                let (http, streams, host) = (http.clone(), streams.clone(), f.manager.calendars());
                let (database, contract, write_lock, timings) = (&database, &contract, &write_lock, &timings);
                let (opened, ready) = mpsc::channel();
                scope.spawn(move || {
                    basewright_core::set_time(Some(START as u64 + 1000));
                    let app =
                        crate::open_app(contract.to_str().unwrap(), database.to_str().unwrap())
                            .unwrap();
                    let mut server = Server::new(app, "http://localhost", false, true);
                    server.calendars = Some(host);
                    opened.send(()).unwrap();
                    let (kick, _) = mpsc::channel();
                    crate::answer(
                        http.recv_timeout(Duration::from_secs(15)).unwrap().unwrap(),
                        &mut server,
                        &crate::filestore::LocalDir::new(database.to_str().unwrap()),
                        1_000_000,
                        1.0,
                        Some(write_lock),
                        &crate::Runner::Kick(kick),
                        &streams,
                        timings,
                    );
                });
                ready.recv_timeout(Duration::from_secs(6)).unwrap();
            }
            let cookie = &f.cookie;
            let base_ref = &base;
            let slow = scope.spawn(move || {
                let agent = ureq::AgentBuilder::new()
                    .timeout(Duration::from_secs(12))
                    .build();
                let response = agent
                    .request(method, &format!("{base_ref}{path}"))
                    .set("Cookie", cookie)
                    .send_json(payload)
                    .unwrap();
                response.into_json::<Value>().unwrap()
            });
            in_graph.recv_timeout(Duration::from_secs(6)).unwrap();
            let agent = ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(3))
                .build();
            let result = agent
                .post(&format!("{base}/api/v1/records/Booking"))
                .set("Cookie", cookie)
                .send_json(json!({
                    "title":"Concurrent write","day":"2027-02-02","status":"CANCELLED"
                }));
            release.send(()).unwrap();
            assert_eq!(result.unwrap().status(), 201);
            let body = slow.join().unwrap();
            if path == "/mcp" {
                assert_eq!(body["result"]["isError"], false);
            } else {
                assert_eq!(body["state"], "synced");
            }
        });
        streams.stop();
    }
}
