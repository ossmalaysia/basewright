//! Send and lookup against the local Graph stub.
use basewright_core::connectors::graph::send::{json_mail, reply_mime};
use crate::backup::Scratch;
use crate::connector_m365::{self as m365, GErr, MailPuller, BASE_SCOPES, NAME, SEND_SCOPE, SENT_PROPERTY_ID, SIGN_IN_UNREACHABLE};
use crate::connector_m365_tests::{stub, Seen, Stub, CONTRACT, MAILBOX};
use crate::connector_server::Manager;
use basewright_core::auth::{Actor, Scope};
use basewright_core::assets::{base64, unbase64};
use basewright_core::connectors::service::Host;
use basewright_core::connectors::sending::{self, Attachment, Delivery, Lookup, Message, Recipients, Reply, SendAuthority, SendOutcome, Sender, Settings, TAG_HEADER};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::Duration;

const OUT: &str = "OutgoingMail";
const OWN: &str = "owner@example.test";
const GROUP: &str = "group@example.test";
const TAG: &str = "send-attempt";
const SINCE: &str = "2026-12-05T01:00:00Z";
const SENT: &str = "2026-12-05T01:02:00Z";

const OUTGOING: &str = r#"
  OutgoingMail:
    send:
      connector: microsoft365.mail
      on: queue
      for: drafted_for
      results: { sent: Sent, failed: Failed, unknown: Unknown }
      recipients: { entity: Recipient, address: email, kind: kind }
    fields:
      stage: { type: enum, values: [Draft, Sending, Sent, Failed, Unknown], default: Draft }
      mailbox: { type: email, to: from }
      subject: { type: text, to: subject }
      drafted_for: { type: user, write: [system] }
      body: { type: text, to: text }
      original: { type: ref, entity: Mail, to: reply_to }
    lifecycle:
      field: stage
      initial: Draft
      lock_states: [Sending]
      transitions:
        - { name: queue, from: [Draft, Failed], to: Sending }
        - { name: sent, from: [Sending], to: Sent, roles: [connector] }
        - { name: failed, from: [Sending], to: Failed, roles: [connector] }
        - { name: unknown, from: [Sending], to: Unknown, roles: [connector] }
        - { name: recovered_sent, from: [Unknown], to: Sent, roles: [connector] }
        - { name: recovered_failed, from: [Unknown], to: Failed, roles: [connector] }
  Recipient:
    fields:
      mail: { type: ref, entity: OutgoingMail, required: true, part_of: true }
      email: { type: email }
      kind: { type: enum, values: [TO, CC] }
"#;

fn settings(s: &Stub) -> Value {
    s.signin_settings(json!([{"address": MAILBOX, "kind": "user"}, {"address": GROUP, "kind": "group", "group_id": "group-1"}]))
}

fn token(refresh: &str, send: bool) -> Value {
    let scopes = if send { format!("{} {}", BASE_SCOPES, SEND_SCOPE) } else { BASE_SCOPES.into() };
    json!({"refresh_token": refresh, "scopes": scopes, "account": {"name": "Owner", "address": OWN}})
}

fn sender(s: &Stub) -> MailPuller {
    MailPuller::with_settings(settings(s)).with_token(token("out-refresh", true))
}

fn write_settings(dir: &Path, entity: &str, value: &Value) {
    crate::remote_access::ensure_dir(&dir.join("connectors")).unwrap();
    crate::remote_access::write_private(&m365::settings_path(dir, entity), &value.to_string()).unwrap();
}

fn message() -> Message {
    Message {
        automatic_reply: false,
        tag: TAG.into(), from: MAILBOX.into(), from_name: Some("Shared".into()),
        authority: SendAuthority::default(),
        recipients: Recipients { to: vec!["one@example.test".into(), "two@example.test".into()], cc: vec!["copy@example.test".into()] },
        subject: "Estimate".into(), text: "Here is the estimate.".into(), html: "<p>Here is the estimate.</p>".into(),
        reply_to: None, attachments: vec![Attachment { name: "Estimate.pdf".into(), mime: "application/pdf".into(), bytes: b"%PDF-made-up".to_vec(), url: None, from: "Attach quotation".into() }],
    }
}

fn reply(id: Option<&str>, provider_id: Option<&str>) -> Reply {
    Reply {
        entity: "Mail".into(), record: "basewright-record".into(), connector: NAME.into(),
        internet_message_id: id.map(String::from), provider_id: provider_id.map(String::from),
    }
}

fn send(p: &MailPuller, m: &Message) -> SendOutcome {
    p.send(OUT, &Map::new(), m)
}

fn posts(s: &Stub) -> Vec<Seen> {
    s.seen().into_iter().filter(|r| r.url.ends_with("/sendMail")).collect()
}

fn sent(result: SendOutcome) {
    match result {
        SendOutcome::Sent { sent_at, message_id } => {
            assert!(basewright_expr::normalize_datetime(&sent_at).is_some());
            assert!(message_id.is_empty());
        }
        other => panic!("expected Sent, got {:?}", other),
    }
}

#[test]
fn mail_payloads_preserve_bodies_and_keep_newlines_out_of_headers() {
    let mut m = message();
    m.text.push_str("\n\n________________________________\nFrom: Dana\n\nOriginal question");
    m.html.push_str("<div><hr><b>From:</b> Dana<br><br>Original question</div>");
    let json = json_mail(&m, &m.subject);
    assert_eq!(json["message"]["body"]["content"], m.html);
    assert_eq!(json["message"]["singleValueExtendedProperties"][0]["id"], SENT_PROPERTY_ID);
    m.subject = "Estimate —\r\nBcc: extra@example.test".into();
    m.attachments[0].name = "估价.pdf\r\nX-Injection: yes".into();
    let parent = "<parent@example.test>";
    let mime = reply_mime(&m, &m.subject, parent, &[parent.into()]);
    assert!(mime.contains("Subject: =?UTF-8?B?"));
    assert!(mime.contains("filename*=UTF-8''%E4%BC%B0%E4%BB%B7.pdf"));
    for (kind, expected) in [("plain", &m.text), ("html", &m.html)] {
        let header = format!("Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
        let (_, body) = mime.split_once(&header).unwrap();
        let (encoded, _) = body.split_once("\r\n--basewright-body").unwrap();
        assert_eq!(unbase64(&encoded.replace("\r\n", "")).unwrap(), expected.as_bytes());
    }
    assert!(!mime.contains("\r\nBcc:") && !mime.contains("\r\nX-Injection:"));
}

#[test]
fn new_mail_sends_json_and_saves_both_tags() {
    let s = stub();
    sent(send(&sender(&s), &message()));
    let requests = posts(&s);
    assert_eq!(requests.len(), 1);
    let r = &requests[0];
    assert_eq!(r.method, "POST");
    assert_eq!(r.url, "/v1.0/users/shared%40example.test/sendMail");
    assert_eq!(r.header("Content-Type"), Some("application/json"));
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v, json!({
        "message": {
            "from": {"emailAddress": {"address": MAILBOX, "name": "Shared"}},
            "subject": "Estimate", "body": {"contentType": "HTML", "content": "<p>Here is the estimate.</p>"},
            "toRecipients": [{"emailAddress": {"address": "one@example.test"}}, {"emailAddress": {"address": "two@example.test"}}],
            "ccRecipients": [{"emailAddress": {"address": "copy@example.test"}}],
            "attachments": [{"@odata.type": "#microsoft.graph.fileAttachment", "name": "Estimate.pdf",
                "contentType": "application/pdf", "contentBytes": base64(b"%PDF-made-up")}],
            "internetMessageHeaders": [{"name": TAG_HEADER, "value": TAG}],
            "singleValueExtendedProperties": [{"id": SENT_PROPERTY_ID, "value": TAG}],
        },
        "saveToSentItems": true,
    }));
    let mut plain = message();
    plain.html.clear();
    sent(send(&sender(&s), &plain));
    let v: Value = serde_json::from_str(&posts(&s)[1].body).unwrap();
    assert_eq!(v["message"]["body"], json!({"contentType": "Text", "content": plain.text}));
}

#[test]
fn mime_reply_reads_headers_with_the_reading_sign_in() {
    let s = stub();
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let mut reader = settings(&s);
    // A mailbox saved before the list kept bare provider ids.
    reader.as_object_mut().unwrap().remove("mailboxes");
    reader["mailbox"] = json!(MAILBOX);
    write_settings(&dir.0, "Mail", &reader);
    write_settings(&dir.0, OUT, &settings(&s));
    let p = MailPuller::from_dir(dir.0.clone());
    p.save_sign_in("Mail", &token("read-refresh", false)).unwrap();
    p.save_sign_in(OUT, &token("out-refresh", true)).unwrap();
    s.message("original", "inbox", "Estimate");
    s.w().messages.get_mut("original").unwrap()["internetMessageHeaders"] = json!([
        {"name": "References", "value": "<root@example.test>\r\n <earlier@example.test>"},
    ]);

    let mut m = message();
    m.reply_to = Some(reply(None, Some("original")));
    sent(send(&p, &m));

    assert_eq!(s.w().refresh_seen, ["read-refresh", "out-refresh"]);
    let original = s.seen().into_iter().find(|r| r.url.contains("/messages/original?")).unwrap();
    assert_eq!(original.header("Authorization"), Some("Bearer sat-1"));
    let requests = posts(&s);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("Authorization"), Some("Bearer sat-2"));
    assert_eq!(requests[0].header("Content-Type"), Some("text/plain"));
    let mime = String::from_utf8(unbase64(&requests[0].body).unwrap()).unwrap();
    for part in [
        "From: shared@example.test", "To: one@example.test,\r\n two@example.test", "Cc: copy@example.test",
        "Subject: RE: Estimate", "In-Reply-To: <original@example.test>",
        "References: <root@example.test>\r\n <earlier@example.test>\r\n <original@example.test>",
        "X-Keelson-Send: send-attempt", "multipart/mixed", "multipart/alternative", "text/plain", "text/html",
        "Content-Type: application/pdf; name=\"Estimate.pdf\"", "filename=\"Estimate.pdf\"",
        &base64(b"%PDF-made-up"), &base64(m.text.as_bytes()), &base64(m.html.as_bytes()),
    ] {
        assert!(mime.contains(part), "missing {} in {}", part, mime);
    }
}

#[test]
fn big_mime_reply_and_group_reply_go_as_new_mail() {
    let s = stub();
    let p = sender(&s);
    let mut big = message();
    big.attachments[0].bytes.resize(5 * 1024 * 1024 / 2, b'a');
    big.reply_to = Some(reply(Some("<original@example.test>"), None));
    sent(send(&p, &big));
    let mut group = message();
    group.reply_to = Some(reply(None, Some("group@example.test|thread|post")));
    sent(send(&p, &group));
    let requests = posts(&s);
    assert_eq!(requests.len(), 2);
    for r in &requests {
        assert_eq!(r.header("Content-Type"), Some("application/json"));
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(v["message"]["subject"], "RE: Estimate");
        assert_eq!(v["message"]["internetMessageHeaders"], json!([{"name": TAG_HEADER, "value": TAG}]));
    }
    let v: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(unbase64(v["message"]["attachments"][0]["contentBytes"].as_str().unwrap()).unwrap(), big.attachments[0].bytes);
    assert!(!s.seen().iter().any(|r| r.url.contains("/groups/")));
}

#[test]
fn oversize_attachment_fails_before_any_request() {
    let p = MailPuller::with_settings(json!({}));
    let mut m = message();
    m.reply_to = Some(reply(Some("<original@example.test>"), Some("shared@example.test|original")));
    m.attachments[0].bytes.resize(3 * 1024 * 1024 + 1, 0);
    match send(&p, &m) {
        SendOutcome::Failed { error, code: None, retry_after: None } => assert_eq!(error, "The attachment Estimate.pdf is larger than 3 MB"),
        other => panic!("expected size failure, got {:?}", other),
    }
}

#[test]
fn graph_refusals_have_plain_errors_and_only_temporary_ones_retry() {
    for (status, code, words, retry, expected, error) in [
        (401, "InvalidAuthenticationToken", "rejected", None, "401", "Sign in again to allow sending"),
        (403, "ErrorSendAsDenied", "denied", None, "403", "The signed-in account has no Send As right on shared@example.test"),
        (403, "ErrorAccessDenied", "SendAs is missing", None, "403", "The signed-in account has no Send As right on shared@example.test"),
        (403, "ErrorGroupIsUsedInNonGroupURI", "", None, "403", "Microsoft 365 group mailboxes cannot send email"),
        (400, "ErrorInvalidRequest", "Invalid sender sat-1 / out-refresh / rt-2", None, "400", "Invalid sender (hidden) / (hidden) / (hidden)"),
        (429, "TooManyRequests", "", Some("35"), "429", "Microsoft 365 is limiting how fast email can be sent"),
        (503, "ErrorServerBusy", "", None, "503", "Microsoft 365 is temporarily unavailable"),
    ] {
        let s = stub();
        s.w().send_answers.push_back((status, retry.map(String::from), json!({"error": {"code": code, "message": words}})));
        match send(&sender(&s), &message()) {
            SendOutcome::Failed { error: actual, code, retry_after } => {
                assert_eq!(actual, error);
                assert_eq!(code.as_deref(), Some(expected));
                assert_eq!(retry_after, retry.map(|r| Duration::from_secs(r.parse().unwrap())));
            }
            other => panic!("expected {} failure, got {:?}", status, other),
        }
        assert_eq!(posts(&s).len(), 1);
    }
}

#[test]
fn timeout_and_other_server_errors_leave_the_send_unknown() {
    let s = stub();
    let mut p = sender(&s);
    p.http.poster = ureq::AgentBuilder::new().redirects(0).timeout(Duration::from_millis(200)).build();
    s.w().send_delay = Duration::from_millis(450);
    assert!(matches!(send(&p, &message()), SendOutcome::Unknown { error } if error.contains("Checking Sent Items")));
    assert_eq!(posts(&s).len(), 1);

    let s = stub();
    s.w().send_answers.push_back((500, None, json!({"error": {"message": "sat-1"}})));
    assert!(matches!(send(&sender(&s), &message()), SendOutcome::Unknown { error } if error.contains("500") && !error.contains("sat-1")));
    assert_eq!(posts(&s).len(), 1);

    // a gateway timeout may come after Microsoft took the mail: looked up, never retried blindly
    let s = stub();
    s.w().send_answers.push_back((504, Some("8".into()), json!({"error": {"code": "Timeout"}})));
    assert!(matches!(send(&sender(&s), &message()), SendOutcome::Unknown { error } if error.contains("504")));
    assert_eq!(posts(&s).len(), 1);
}

fn lookup(p: &MailPuller) -> Lookup {
    p.lookup(OUT, &Map::new(), MAILBOX, TAG, SINCE)
}

#[test]
fn lookup_matches_the_property_or_header_and_returns_the_internet_id() {
    let s = stub();
    for marker in [
        json!({"singleValueExtendedProperties": [{"id": SENT_PROPERTY_ID.to_lowercase(), "value": TAG}]}),
        json!({"internetMessageHeaders": [{"name": TAG_HEADER.to_lowercase(), "value": TAG}]}),
    ] {
        let mut item = json!({"id": "graph-id", "internetMessageId": "<sent@example.test>", "sentDateTime": SENT});
        item.as_object_mut().unwrap().extend(marker.as_object().unwrap().clone());
        s.page("found", vec![item], None, None);
        s.w().pages.insert("lookup:initial".into(), json!({"value": [], "@odata.nextLink": s.link("found").0}));
        assert!(matches!(lookup(&sender(&s)), Lookup::Found { sent_at, message_id } if sent_at == SENT && message_id == "<sent@example.test>"));
    }
    let initial = s.seen().into_iter().find(|r| r.url.contains("/SentItems/messages?")).unwrap();
    let url = basewright_core::path_decode(&initial.url);
    assert!(url.contains(&format!("$filter=sentDateTime ge {}", SINCE)), "{}", url);
    assert!(url.contains("$select=id,sentDateTime,internetMessageId,internetMessageHeaders"));
    assert!(url.contains(&format!("$expand=singleValueExtendedProperties($filter=id eq '{}')", SENT_PROPERTY_ID)));
    assert!(url.contains("$top=50"));
}

#[test]
fn lookup_distinguishes_complete_from_failed_or_unread_pages() {
    let s = stub();
    let p = sender(&s);
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: false }));
    s.w().pages.insert("lookup:initial".into(), json!({"value": []}));
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: true }));

    s.w().pages.insert("lookup:initial".into(), json!({"value": [], "@odata.nextLink": s.link("missing").0}));
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: false }));
    s.w().pages.insert("lookup:initial".into(), json!({"value": [], "@odata.nextLink": s.link("1").0}));
    for (page, next) in [("1", "2"), ("2", "3"), ("3", "4"), ("4", "5")] {
        s.page(page, vec![], Some(next), None);
    }
    s.page("5", vec![], None, None);
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: false }));
    assert!(!s.seen().iter().any(|r| r.url == s.link("5").1));
    s.page("4", vec![], None, None);
    assert!(matches!(lookup(&p), Lookup::NotFound { complete: true }));
}

#[test]
fn ready_requires_the_scope_in_the_saved_sign_in() {
    let p = MailPuller::with_settings(json!({"auth": "signin"})).with_token(token("read-refresh", false));
    assert_eq!(p.ready(OUT, &Map::new()).unwrap_err(), "Sign in again to allow sending");
}

fn manager(dir: &Path, mail: MailPuller) -> (Manager, basewright_core::App) {
    let path = dir.join("contract.yaml");
    std::fs::write(&path, format!("{}{}", CONTRACT, OUTGOING)).unwrap();
    let db = dir.join("basewright.db");
    let (path, db) = (path.to_str().unwrap(), db.to_str().unwrap());
    let app = crate::open_app(path, db).unwrap();
    (Manager::with_puller(path, db, mail), app)
}

const HOUR: u64 = 3_600_000;
const AT: u64 = 1_797_000_000_000;

fn send_only(s: &Stub) -> (Scratch, Manager, basewright_core::App) {
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    write_settings(&dir.0, OUT, &json!({
        "auth": "signin", "signin_client_id": "client-made-up", "login_url": s.base,
        "graph_url": format!("{}/v1.0", s.base), "send_from": [OWN],
    }));
    let path = dir.0.join("contract.yaml");
    std::fs::write(&path, format!("{}{}", CONTRACT, OUTGOING)).unwrap();
    let db = dir.0.join("basewright.db");
    let (path, db) = (path.to_str().unwrap(), db.to_str().unwrap());
    let app = crate::open_app(path, db).unwrap();
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('root', 'owner', '', '', 1, '2026-01-01')", basewright_core::params![]).unwrap();
    let mut mail = MailPuller::from_dir(dir.0.clone());
    mail.personal = Some(m365::personal::PersonalSending::with_target(&dir.0, m365::target_of(&settings(s)).unwrap()));
    let mgr = Manager::with_delivery(path, db, mail, basewright_core::connectors::sending::Delivery { production: true, redirect: None }, false);
    (dir, mgr, app)
}

fn mfa() -> Value {
    json!({"error": "invalid_grant", "error_codes": [50076], "error_description": "AADSTS50076: made-up out-refresh"})
}

fn save_send_signin(mgr: &Manager, scopes: bool) {
    let mut signed_in = token("out-refresh", scopes);
    signed_in["connected_at"] = json!(basewright_core::iso(AT));
    signed_in["tid"] = json!(crate::connector_m365_tests::TENANT);
    mgr.mail().save_sign_in(OUT, &signed_in).unwrap();
}

fn send_notices(app: &basewright_core::App, title: &str) -> Vec<String> {
    basewright_core::push::ensure(&app.db).unwrap();
    app.db.prepare("SELECT body FROM _notifications WHERE title = ?1 ORDER BY created_at").unwrap()
        .query_map(basewright_core::params![title], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

fn send_health_tick(mgr: &Manager, at: u64) {
    basewright_core::set_time(Some(at));
    assert!(!mgr.tick());
    basewright_core::set_time(None);
}

#[test]
fn send_health_refreshes_a_cached_signin_and_alerts_once_per_outage() {
    let s = stub();
    let (_dir, mgr, mut app) = send_only(&s);
    save_send_signin(&mgr, true);
    sent(send(mgr.mail(), &Message { from: OWN.into(), ..message() }));
    s.w().refresh_reject = Some(mfa());
    for at in [AT, AT + 1000, AT + HOUR] { send_health_tick(&mgr, at); }
    assert_eq!(s.w().refresh_seen.len(), 3, "the first check ignored the cached access token");
    let status = mgr.status(&app.contract);
    let c = status["connectors"].as_array().unwrap().iter().find(|c| c["entity"] == OUT).unwrap();
    let reason = "Microsoft no longer accepts the saved sign-in (a multi-factor sign-in is required again). Sign in again so emails can be sent.";
    assert_eq!(c["reason"], reason);
    assert_eq!(c["reconnect_needed"], true);
    basewright_core::connectors::service::set_host(Some(std::sync::Arc::new(mgr.clone())));
    let mcp = basewright_core::mcp::handle(&mut app, &crate::test_support::root(), &json!({"id": 1, "method": "tools/call",
        "params": {"name": "connector_status", "arguments": {}}})).unwrap();
    basewright_core::connectors::service::set_host(None);
    assert!(mcp["result"]["content"][0]["text"].as_str().unwrap().contains(reason), "{mcp}");
    let down = send_notices(&app, "Email sending stopped");
    assert_eq!(down.len(), 1, "{down:?}");
    for words in [OWN, "a multi-factor sign-in is required again", "Settings > Connectors > OutgoingMail", "approved"] {
        assert!(down[0].to_lowercase().contains(&words.to_lowercase()), "{down:?}");
    }
    assert!(!down[0].contains("out-refresh") && !down[0].contains("sync"));
    s.w().refresh_reject = None;
    send_health_tick(&mgr, AT + 2 * HOUR);
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    send_health_tick(&mgr, AT + 3 * HOUR);
    assert_eq!(send_notices(&app, "Email sending working again").len(), 1);
    s.w().refresh_reject = Some(mfa());
    send_health_tick(&mgr, AT + 4 * HOUR);
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 2, "no email went out between the outages");
}

#[test]
fn send_health_waits_for_first_signin_and_retries_temporary_errors_in_five_minutes() {
    let s = stub();
    let (dir, mgr, app) = send_only(&s);
    send_health_tick(&mgr, AT);
    assert!(s.w().refresh_seen.is_empty());
    save_send_signin(&mgr, true);
    s.w().refresh_status = Some(503);
    send_health_tick(&mgr, AT + 1);
    assert_eq!(s.w().refresh_seen.len(), 1);
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    send_health_tick(&mgr, AT + 300_000);
    assert_eq!(s.w().refresh_seen.len(), 1);
    s.w().refresh_status = Some(429);
    send_health_tick(&mgr, AT + 300_001);
    assert_eq!(s.w().refresh_seen.len(), 2);
    assert!(!mgr.state(OUT).reconnect_needed);
    let mut raw = m365::read_raw(&dir.0, OUT).unwrap().unwrap();
    raw["login_url"] = json!("http://127.0.0.1:1");
    write_settings(&dir.0, OUT, &raw);
    send_health_tick(&mgr, AT + 600_001);
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    assert!(send_notices(&app, "Email sending stopped").is_empty());
}

fn sign_in_again(s: &Stub, mgr: &Manager) {
    s.w().me = json!({"displayName": "Owner", "mail": OWN});
    s.w().device.push_back("ok_send".into());
    mgr.connect(OUT, false, true).unwrap();
    for _ in 0..400 {
        if mgr.connect_state(OUT)["state"] == "connected" { return; }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the new sign-in did not finish");
}

#[test]
fn send_health_drops_an_answer_for_a_signin_replaced_during_the_check() {
    let s = stub();
    let (_dir, mgr, app) = send_only(&s);
    save_send_signin(&mgr, true);
    s.w().refresh_reject = Some(mfa());
    let (started, wait) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    s.w().refresh_gate = Some((started, gate));
    std::thread::scope(|threads| {
        let checking = threads.spawn(|| send_health_tick(&mgr, AT + 1));
        wait.recv_timeout(Duration::from_secs(2)).expect("the health check did not refresh");
        sign_in_again(&s, &mgr);
        release.send(()).unwrap();
        checking.join().unwrap();
    });
    assert!(!mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    assert!(send_notices(&app, "Email sending stopped").is_empty());
}

#[test]
fn send_refresh_http_failures_are_retryable() {
    let s = stub();
    let p = sender(&s);
    for status in [429, 503] {
        s.w().refresh_status = Some(status);
        assert!(matches!(send(&p, &message()), SendOutcome::Failed { code: None, retry_after: Some(_), .. }));
    }
    assert!(posts(&s).is_empty());
}

fn draft_outgoing(app: &mut basewright_core::App, subject: &str, mailbox: &str, drafted_for: Option<&str>) -> String {
    let root = crate::test_support::root();
    let (_, draft) = basewright_core::route(app, &root, "POST", "/api/v1/records/OutgoingMail",
        &json!({"mailbox": mailbox, "subject": subject, "body": "Draft to send", "drafted_for": drafted_for}).to_string()).unwrap();
    let id = draft["id"].as_str().unwrap();
    basewright_core::route(app, &root, "POST", "/api/v1/records/Recipient",
        &json!({"mail": id, "kind": "TO", "email": MAILBOX}).to_string()).unwrap();
    id.to_string()
}

#[test]
fn send_refusals_mark_the_outage_and_signin_or_health_recovery_resends_once() {
    let s = stub();
    let (dir, mgr, mut app) = send_only(&s);
    let registered = Box::leak(Box::new(mgr.clone()));
    basewright_core::connectors::sending::register_sender(registered.mail());
    let queue_from = |app: &mut basewright_core::App, subject: &str, mailbox: &str, drafted_for: Option<&str>, approver: &Actor| {
        let id = draft_outgoing(app, subject, mailbox, drafted_for);
        basewright_core::route(app, approver, "PATCH", &format!("/api/v1/records/OutgoingMail/{id}"), r#"{"stage":"Sending"}"#).unwrap();
        id
    };
    let root = crate::test_support::root();
    let queue = |app: &mut basewright_core::App, subject: &str| queue_from(app, subject, OWN, None, &root);
    let stage = |app: &basewright_core::App, id: &str| basewright_core::get_one(&app.db, OUT, id).unwrap()["stage"].clone();
    basewright_core::set_time(Some(AT));
    save_send_signin(&mgr, false);
    let old = queue(&mut app, "Old sign-in failure");
    send_health_tick(&mgr, AT);
    assert_eq!(stage(&app, &old), "Failed");
    assert!(mgr.state(OUT).reconnect_needed, "ready refused");
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 1);

    // A healthy first tick alone leaves failed mail alone.
    std::fs::remove_file(dir.0.join("connectors/OutgoingMail.status.json")).unwrap();
    save_send_signin(&mgr, true);
    let restarted = Manager::for_server(dir.0.join("contract.yaml").to_str().unwrap(),
        dir.0.join("basewright.db").to_str().unwrap(), basewright_core::connectors::sending::Delivery { production: true, redirect: None });
    send_health_tick(&restarted, AT + 1);
    assert_eq!(stage(&app, &old), "Failed");

    // The saved token passes ready(), but the refresh in send() is refused.
    basewright_core::set_time(Some(AT + 2));
    save_send_signin(&mgr, true);
    s.w().refresh_reject = Some(mfa());
    let refused = queue(&mut app, "Refresh refused");
    send_health_tick(&mgr, AT + 2);
    assert_eq!(stage(&app, &refused), "Failed");
    assert!(mgr.state(OUT).last_error.unwrap().contains("multi-factor"));
    send_health_tick(&mgr, AT + HOUR + 2);
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 1);

    // A completed device sign-in and a successful health tick can both see recovery.
    s.w().refresh_reject = None;
    sign_in_again(&s, &mgr);
    send_health_tick(&mgr, AT + 2 * HOUR + 2);
    send_health_tick(&mgr, AT + 2 * HOUR + 3);
    assert_eq!(stage(&app, &old), "Sent");
    assert_eq!(stage(&app, &refused), "Sent");
    assert_eq!(posts(&s).len(), 2);
    assert_eq!(send_notices(&app, "Sending 2 emails again").len(), 1);
    assert_eq!(send_notices(&app, "Email sending working again").len(), 1);

    // A fresh token does not make sendMail's 401 disappear.
    basewright_core::set_time(Some(AT + 2 * HOUR + 4));
    s.w().send_answers.push_back((401, None, json!({"error": {"code": "InvalidAuthenticationToken"}})));
    let unauthorized = queue(&mut app, "Unauthorized");
    send_health_tick(&mgr, AT + 2 * HOUR + 4);
    assert_eq!(stage(&app, &unauthorized), "Failed");
    assert!(mgr.state(OUT).reconnect_needed);
    assert!(mgr.state(OUT).last_error.is_none());
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 2);
    send_health_tick(&mgr, AT + 3 * HOUR + 4);
    send_health_tick(&mgr, AT + 3 * HOUR + 5);
    assert_eq!(stage(&app, &unauthorized), "Sent");
    assert!(!mgr.state(OUT).reconnect_needed);
    assert_eq!(posts(&s).len(), 4);
    assert_eq!(send_notices(&app, "Email sending working again").len(), 2);

    let support = add_staff(&app, "support");
    let sales = add_staff(&app, "sales");
    let personal_at = AT + 4 * HOUR;
    let own_id = connect_personal(&s, &mgr, &mut app, &support, OWN, personal_at);
    let other_id = connect_personal(&s, &mgr, &mut app, &sales, MAILBOX, personal_at);
    basewright_core::set_time(Some(personal_at));
    let refused = queue_from(&mut app, "Draft and approval belong to someone else", OWN, Some(&sales.name), &root);
    let requests = s.seen().len();
    sending::tick(&app, &Delivery { production: true, redirect: None }, || personal_at as i64,
        |_| Settings { send_from: vec![OWN.into()], ..Settings::default() }).unwrap();
    assert_eq!(stage(&app, &refused), "Failed");
    let error: String = app.db.query_row("SELECT error FROM _sends WHERE record = ?1", basewright_core::params![refused], |row| row.get(0)).unwrap();
    assert_eq!(error, format!("Only {OWN} can send from their own connection; it must be drafted for or approved by them"));
    assert_eq!(s.seen().len(), requests, "a refused send must make no provider request");
    for id in [&own_id, &other_id] {
        let file = personal_file(&dir.0, id);
        let mut saved = read_personal_file(&file);
        saved["refresh_token"] = Value::Null;
        crate::remote_access::write_private(&file, &saved.to_string()).unwrap();
    }
    let own_mail = queue_from(&mut app, "Drafted for the connection owner", OWN, Some(&support.name), &root);
    let owner_approved = queue_from(&mut app, "Approved by the connection owner", OWN, Some(&sales.name), &support);
    let other_mail = queue_from(&mut app, "Unrelated personal failure", MAILBOX, Some(&sales.name), &root);
    send_health_tick(&mgr, personal_at);
    assert_eq!(stage(&app, &own_mail), "Failed");
    assert_eq!(stage(&app, &owner_approved), "Failed");
    assert_eq!(stage(&app, &other_mail), "Failed");
    assert_eq!(posts(&s).len(), 4);
    assert!(!mgr.state(OUT).reconnect_needed);
    let last_admin = mgr.status(&app.contract)["connectors"].as_array().unwrap().iter()
        .find(|c| c["entity"] == OUT).unwrap()["last_sent"].clone();

    connect_personal(&s, &mgr, &mut app, &support, OWN, personal_at + 1);
    send_health_tick(&mgr, personal_at + 1);
    send_health_tick(&mgr, personal_at + 2);
    assert_eq!(stage(&app, &own_mail), "Sent");
    assert_eq!(stage(&app, &owner_approved), "Sent");
    assert_eq!(stage(&app, &other_mail), "Failed");
    assert_eq!(posts(&s).len(), 6);
    assert!(posts(&s)[..4].iter().all(|post| post.url.starts_with("/v1.0/users/")));
    assert!(posts(&s)[4..].iter().all(|post| post.url == "/v1.0/me/sendMail"));
    assert_eq!(send_notices(&app, "Email sending stopped").len(), 2);
    let status = mgr.personal_sending(&app, "support", false, "GET", &[]).unwrap();
    assert_eq!(status["connection"]["last_sent"], basewright_core::iso(personal_at + 1));
    let status = mgr.status(&app.contract);
    let admin = status["connectors"].as_array().unwrap().iter().find(|c| c["entity"] == OUT).unwrap();
    assert_eq!(admin["send_status"], "ready");
    assert_eq!(admin["enabled"], true);
    assert_eq!(admin["last_sent"], last_admin);
    assert_eq!(admin["last_run"], last_admin);

    // The sender registry keeps one instance per connector for the process.
    assert_api_key_cannot_use_personal_connection(&s, &mgr, &mut app, &support);

    // from here on only the shared connection sends
    for id in [&own_id, &other_id] { std::fs::remove_file(personal_file(&dir.0, id)).unwrap(); }
    moving_to_an_app_registration_ends_the_call_to_sign_in_and_sends_what_failed(&s, &dir, &mgr, &mut app);
}

/// A sign-in that is refused, then the same connector with an app registration.
/// Part of the test above: the sender is registered once for all tests.
fn moving_to_an_app_registration_ends_the_call_to_sign_in_and_sends_what_failed(s: &Stub, dir: &Scratch, mgr: &Manager, app: &mut basewright_core::App) {
    let root = crate::test_support::root();
    let stage = |app: &basewright_core::App, id: &str| basewright_core::get_one(&app.db, OUT, id).unwrap()["stage"].clone();
    let registration = json!({"auth": "app", "tenant_id": "tenant-1", "client_id": "client-1", "client_secret": "made-up-secret", "send_from": [OWN]});
    save_send_signin(mgr, true);
    let mut at = AT + 100 * HOUR;
    // the change of settings notes it, or (one made with an older version) the next look
    for noted in [true, false] {
        at += HOUR;
        mgr.update(OUT, &json!({"auth": "signin"})).unwrap();
        basewright_core::set_time(Some(at));
        s.w().refresh_reject = Some(mfa());
        let id = draft_outgoing(app, "Refused", OWN, None);
        basewright_core::route(app, &root, "PATCH", &format!("/api/v1/records/OutgoingMail/{id}"), r#"{"stage":"Sending"}"#).unwrap();
        send_health_tick(mgr, at);
        assert_eq!(stage(app, &id), "Failed");
        assert!(mgr.state(OUT).reconnect_needed);
        let sent_before = posts(s).len();
        if noted {
            let status = mgr.update(OUT, &registration).unwrap();
            assert_eq!((&status["send_status"], &status["reason"], &status["reconnect_needed"]), (&json!("ready"), &Value::Null, &json!(false)));
            assert!(!mgr.state(OUT).reconnect_needed);
        } else {
            let mut raw = m365::read_raw(&dir.0, OUT).unwrap().unwrap();
            raw["auth"] = json!("app");
            write_settings(&dir.0, OUT, &raw);
            assert!(mgr.state(OUT).reconnect_needed);
            let status = mgr.status(&app.contract);
            assert_eq!(status["connectors"].as_array().unwrap().iter().find(|c| c["entity"] == OUT).unwrap()["send_status"], "ready");
        }
        send_health_tick(mgr, at + 1000);
        send_health_tick(mgr, at + 2000);
        assert_eq!(stage(app, &id), "Sent");
        assert_eq!(posts(s).len(), sent_before + 1, "once");
        assert!(!mgr.state(OUT).reconnect_needed && !mgr.state(OUT).resend_pending);
    }
    basewright_core::set_time(None);
}

const PERSONAL: &str = "/api/v1/connectors/personal-sending";

fn add_staff(app: &basewright_core::App, name: &str) -> Actor {
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES (?1, 'use', '', '', 1, '2026-01-01')",
        basewright_core::params![name]).unwrap();
    crate::test_support::who(name, &[])
}

fn personal_route(mgr: &Manager, app: &mut basewright_core::App, user: &Actor, method: &str, suffix: &str, body: &str)
    -> Result<Value, basewright_core::ApiErr> {
    basewright_core::connectors::service::set_host(Some(std::sync::Arc::new(mgr.clone())));
    let result = basewright_core::route(app, user, method, &format!("{PERSONAL}{suffix}"), body).map(|(_, value)| value);
    basewright_core::connectors::service::set_host(None);
    result
}

fn connect_personal(s: &Stub, mgr: &Manager, app: &mut basewright_core::App, user: &Actor, address: &str, now: u64) -> String {
    s.w().me = json!({"mail": address});
    s.w().device.push_back("ok_personal".into());
    basewright_core::set_time(Some(now));
    assert_eq!(personal_route(mgr, app, user, "POST", "/connect", "{}").unwrap()["state"], "waiting");
    assert_eq!(personal_route(mgr, app, user, "GET", "/connect", "").unwrap()["address"], address.to_ascii_lowercase());
    basewright_core::set_time(None);
    m365::personal::account_id(&user.name)
}

fn personal_file(data: &Path, id: &str) -> std::path::PathBuf {
    data.join("connectors").join(format!("send-account-{id}.token.json"))
}

fn read_personal_file(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn stored_personal_connection() -> (Scratch, Manager, basewright_core::App, String) {
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let raw = json!({
        "auth": "signin", "send_from": [OWN],
        "login_url": "http://127.0.0.1:1", "graph_url": "http://127.0.0.1:1/v1.0",
    });
    write_settings(&dir.0, OUT, &raw);
    let mut mail = MailPuller::from_dir(dir.0.clone());
    mail.personal = Some(m365::personal::PersonalSending::with_target(&dir.0, m365::target_of(&raw).unwrap()));
    let (mgr, app) = manager(&dir.0, mail);
    app.db.execute("INSERT INTO _users (name, role, salt, hash, rounds, created_at) VALUES ('root', 'owner', '', '', 1, '2026-01-01')",
        basewright_core::params![]).unwrap();
    save_send_signin(&mgr, true);
    let staff = add_staff(&app, "staff");
    let id = m365::personal::account_id(&staff.name);
    let token = json!({
        "user_id": staff.name, "address": OWN, "refresh_token": "personal-refresh",
        "created_at": "2026-01-01", "tid": crate::connector_m365_tests::TENANT,
    });
    crate::remote_access::write_private(&personal_file(&dir.0, &id), &token.to_string()).unwrap();
    (dir, mgr, app, id)
}

#[test]
fn preview_checks_the_drafted_for_user_and_the_prospective_or_queued_owner() {
    let (_dir, mgr, mut app, _) = stored_personal_connection();
    let root = crate::test_support::root();
    let staff = crate::test_support::who("staff", &[]);
    let drafted = draft_outgoing(&mut app, "Drafted for staff", OWN, Some("staff"));
    let other = draft_outgoing(&mut app, "Drafted for root", OWN, Some("root"));
    let approved = draft_outgoing(&mut app, "Approved by staff", OWN, None);
    let path = |id: &str| format!("/api/v1/records/OutgoingMail/{id}");
    let problems = |app: &mut basewright_core::App, actor: &Actor, id: &str| {
        basewright_core::connectors::service::set_host(Some(std::sync::Arc::new(mgr.clone())));
        let result = basewright_core::route(app, actor, "GET", &format!("{}/email", path(id)), "");
        basewright_core::connectors::service::set_host(None);
        result.unwrap().1["problems"].clone()
    };
    let refused = json!([format!("Only {OWN} can send from their own connection; it must be drafted for or approved by them")]);
    assert_eq!(problems(&mut app, &root, &drafted), json!([]));
    assert_eq!(problems(&mut app, &root, &other), refused);
    assert_eq!(problems(&mut app, &staff, &other), json!([]));

    basewright_core::route(&mut app, &root, "PATCH", &path(&other), r#"{"stage":"Sending"}"#).unwrap();
    assert_eq!(problems(&mut app, &staff, &other), refused);
    basewright_core::route(&mut app, &staff, "PATCH", &path(&approved), r#"{"stage":"Sending"}"#).unwrap();
    assert_eq!(problems(&mut app, &root, &approved), json!([]));
}

fn assert_api_key_cannot_use_personal_connection(s: &Stub, mgr: &Manager, app: &mut basewright_core::App, owner: &Actor) {
    let id = draft_outgoing(app, "Queued by an API key", OWN, None);
    let path = format!("/api/v1/records/{OUT}/{id}");
    let secret = basewright_core::auth::create_for(&app.db, "integration", Scope::Use, &[], Some(&owner.name)).unwrap();
    let key = basewright_core::auth::authenticate(&app.db, Some(&secret)).unwrap();

    basewright_core::connectors::service::set_host(Some(std::sync::Arc::new(mgr.clone())));
    let preview = basewright_core::route(app, &key, "GET", &format!("{path}/email"), "");
    basewright_core::connectors::service::set_host(None);
    let refused = format!("Only {OWN} can send from their own connection; it must be drafted for or approved by them");
    assert_eq!(preview.unwrap().1["problems"], json!([refused]));

    basewright_core::route(app, &key, "PATCH", &path, r#"{"stage":"Sending"}"#).unwrap();
    let requests = s.seen().len();
    sending::tick(app, &Delivery { production: true, redirect: None }, || basewright_core::unix_millis() as i64,
        |_| Settings { send_from: vec![OWN.into()], ..Settings::default() }).unwrap();
    let (_, record) = basewright_core::route(app, &key, "GET", &path, "").unwrap();
    assert_eq!(record["stage"], "Failed");
    let (attributed_to, error): (String, String) = app.db.query_row("SELECT owner, error FROM _sends WHERE record = ?1",
        basewright_core::params![id], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!(attributed_to, owner.name);
    assert_eq!(error, refused);
    assert_eq!(s.seen().len(), requests);
}

#[test]
fn a_personal_signin_from_a_foreign_tenant_cannot_claim_an_admin_tenant_address() {
    let s = stub();
    let (dir, mgr, mut app) = send_only(&s);
    save_send_signin(&mgr, true);
    let staff = add_staff(&app, "staff");
    s.w().me = json!({"mail": OWN});
    s.w().device.push_back("foreign_personal".into());

    personal_route(&mgr, &mut app, &staff, "POST", "/connect", "{}").unwrap();
    let refused = personal_route(&mgr, &mut app, &staff, "GET", "/connect", "").unwrap_err();
    assert_eq!(refused.0, 409);
    assert!(refused.2.contains("tenant"));
    assert!(!s.seen().iter().any(|r| r.url.starts_with("/v1.0/me?")));
    assert!(!personal_file(&dir.0, &m365::personal::account_id(&staff.name)).exists());
    assert!(mgr.mail().personal_connection(&app, OUT, OWN, &SendAuthority::default()).unwrap().is_none());
}

#[test]
fn a_personal_signin_cannot_start_without_a_known_admin_tenant() {
    let (_dir, mgr, mut app, _) = stored_personal_connection();
    let staff = crate::test_support::who("staff", &[]);
    mgr.mail().save_sign_in(OUT, &token("out-refresh", true)).unwrap();
    let refused = personal_route(&mgr, &mut app, &staff, "POST", "/connect", "{}").unwrap_err();
    assert_eq!(refused.0, 409);
    assert_eq!(refused.2, "An admin must connect the Microsoft mail connector first");
}

#[test]
fn a_personal_signin_requires_a_known_admin_tenant_at_completion() {
    let s = stub();
    let (dir, mgr, mut app) = send_only(&s);
    let staff = add_staff(&app, "staff");
    mgr.mail().save_sign_in(OUT, &token("out-refresh", true)).unwrap();

    // An existing admin sign-in can learn its tenant on its next refresh.
    send_health_tick(&mgr, AT);
    assert_eq!(mgr.mail().signed_in(OUT).unwrap().unwrap()["tid"], crate::connector_m365_tests::TENANT);
    personal_route(&mgr, &mut app, &staff, "POST", "/connect", "{}").unwrap();
    mgr.mail().forget_sign_in(OUT).unwrap();
    s.w().device.push_back("ok_personal".into());
    assert_eq!(personal_route(&mgr, &mut app, &staff, "GET", "/connect", "").unwrap_err().2,
        "An admin must connect the Microsoft mail connector first");
    assert!(!personal_file(&dir.0, &m365::personal::account_id(&staff.name)).exists());
}

#[test]
fn personal_routes_are_refused_after_the_admin_tenant_changes() {
    let (_dir, mgr, app, id) = stored_personal_connection();
    assert_eq!(mgr.mail().personal_for(&app, OWN, &SendAuthority { owner: Some("staff".into()), drafted_for: None }).unwrap().as_deref(), Some(id.as_str()));

    let mut admin = mgr.mail().signed_in(OUT).unwrap().unwrap();
    admin["tid"] = json!(crate::connector_m365_tests::FOREIGN_TENANT);
    mgr.mail().save_sign_in(OUT, &admin).unwrap();
    assert!(mgr.mail().personal_connection(&app, OUT, OWN, &SendAuthority::default()).unwrap().is_none());
    let from = Message { from: OWN.into(), ..message() };
    assert!(matches!(mgr.mail().send_via(&app, OUT, &Map::new(), &from, Some(&id)),
        SendOutcome::Failed { error, .. } if error == super::RECONNECT));
}

#[test]
fn removing_a_user_deletes_their_connection_and_disables_the_personal_route() {
    let (dir, mgr, mut app, id) = stored_personal_connection();
    let file = personal_file(&dir.0, &id);
    assert!(file.is_file());
    assert_eq!(mgr.mail().personal_for(&app, OWN, &SendAuthority { owner: Some("staff".into()), drafted_for: None }).unwrap().as_deref(), Some(id.as_str()));

    basewright_core::connectors::service::set_host(Some(std::sync::Arc::new(mgr.clone())));
    let result = basewright_core::route(&mut app, &crate::test_support::root(), "DELETE", "/api/v1/users/staff", "");
    basewright_core::connectors::service::set_host(None);
    assert_eq!(result.unwrap().0, 200);
    assert!(!file.exists());
    assert!(mgr.mail().personal_connection(&app, OUT, OWN, &SendAuthority::default()).unwrap().is_none());
}

#[test]
fn re_created_user_cannot_inherit_a_leftover_connection_and_the_hourly_check_deletes_it() {
    let (dir, mgr, mut app, id) = stored_personal_connection();
    let file = personal_file(&dir.0, &id);

    // Simulate a file left over from a removal before credential cleanup.
    basewright_core::users::remove(&app.db, "staff").unwrap();
    assert!(mgr.mail().personal_for(&app, OWN, &SendAuthority { owner: Some("staff".into()), drafted_for: None }).unwrap().is_none());
    let staff = add_staff(&app, "staff");
    app.db.execute("UPDATE _users SET created_at = '2026-02-01' WHERE name = 'staff'", basewright_core::params![]).unwrap();
    assert!(file.is_file());
    assert!(mgr.mail().personal_connection(&app, OUT, OWN, &SendAuthority::default()).unwrap().is_none());
    let admin = personal_route(&mgr, &mut app, &crate::test_support::root(), "GET", "", "").unwrap();
    assert_eq!(admin["connections"], json!([]));
    assert!(personal_route(&mgr, &mut app, &staff, "GET", "", "").unwrap()["connection"].is_null());
    mgr.mail().personal.as_ref().unwrap().tick(&app, mgr.mail(), AT + HOUR).unwrap();
    assert!(!file.exists());
}

#[test]
fn personal_device_signin_is_bound_to_the_screen_user_and_the_graph_identity() {
    let s = stub();
    let (dir, mgr, mut app) = send_only(&s);
    let first = add_staff(&app, "first");
    let second = add_staff(&app, "second");
    let admin = crate::test_support::root();
    save_send_signin(&mgr, true);
    let first_id = connect_personal(&s, &mgr, &mut app, &first, "First@Example.test", AT);
    let first_path = personal_file(&dir.0, &first_id);
    let first_token = read_personal_file(&first_path);
    assert_eq!(first_token["user_id"], "first");
    assert_eq!(first_token["created_at"], "2026-01-01");
    assert_eq!(first_token["tid"], crate::connector_m365_tests::TENANT);
    assert_eq!(first_token["address"], "first@example.test");
    assert_eq!(first_token["refresh_token"], "personal-refresh");
    assert!(dir.0.join("connectors").join(format!("send-account-{first_id}.lock")).is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&first_path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let requests = s.seen();
    let start = requests.iter().find(|r| r.url.ends_with("/devicecode")).unwrap();
    assert_eq!(crate::connector_m365_tests::form(&start.body, "scope"), "offline_access openid User.Read Mail.Send");
    assert!(requests.iter().any(|r| r.url.starts_with("/v1.0/me?") && r.header("Authorization") == Some("Bearer personal-access")));

    let protected = format!("/{first_id}");
    assert_eq!(personal_route(&mgr, &mut app, &second, "POST", &format!("{protected}/connect"), "{}").unwrap_err().0, 404);
    assert_eq!(personal_route(&mgr, &mut app, &admin, "POST", &format!("{protected}/connect"), "{}").unwrap_err().0, 404);
    assert_eq!(personal_route(&mgr, &mut app, &second, "POST", "/connect", r#"{"address":"spoof@example.test"}"#).unwrap_err().0, 400);
    assert_eq!(personal_route(&mgr, &mut app, &second, "DELETE", &protected, "").unwrap_err().0, 403);
    let key = Actor { key: true, ..admin.clone() };
    for (method, path) in [("POST", "/connect"), ("GET", "/connect"), ("DELETE", protected.as_str())] {
        assert_eq!(personal_route(&mgr, &mut app, &key, method, path, "").unwrap_err().1, "screen_only");
    }
    let second_status = personal_route(&mgr, &mut app, &second, "GET", "", "").unwrap();
    assert!(second_status["connection"].is_null() && second_status.get("connections").is_none());

    s.w().me = json!({"mail": null, "userPrincipalName": "FIRST@example.test"});
    s.w().device.push_back("ok_personal".into());
    personal_route(&mgr, &mut app, &second, "POST", "/connect", "{}").unwrap();
    assert_eq!(personal_route(&mgr, &mut app, &second, "GET", "/connect", "").unwrap_err().1, "send_address_connected");
    assert_eq!(read_personal_file(&first_path), first_token);
    s.w().me = json!({"mail": null, "userPrincipalName": "Second@Example.test"});
    s.w().device.push_back("ok_personal".into());
    personal_route(&mgr, &mut app, &second, "POST", "/connect", "{}").unwrap();
    assert_eq!(personal_route(&mgr, &mut app, &second, "GET", "/connect", "").unwrap()["address"], "second@example.test");
    let status = personal_route(&mgr, &mut app, &admin, "GET", "", "").unwrap();
    assert_eq!(status["connections"].as_array().unwrap().len(), 2);
    assert_eq!(status["connections"][0]["connected_by"], "first");
    assert_eq!(status["connections"][1]["connected_by"], "second");
    assert!(!status.to_string().contains("personal-refresh"));
    let second_id = status["connections"][1]["id"].as_str().unwrap();
    assert!(personal_file(&dir.0, second_id).is_file());
    personal_route(&mgr, &mut app, &admin, "DELETE", &protected, "").unwrap();
    personal_route(&mgr, &mut app, &second, "DELETE", &format!("/{second_id}"), "").unwrap();
    assert!(!first_path.exists() && !personal_file(&dir.0, second_id).exists());
}

#[test]
fn sending_prefers_a_matching_personal_connection_and_keeps_lapsed_signins_on_that_route() {
    let s = stub();
    let (dir, mgr, mut app) = send_only(&s);
    save_send_signin(&mgr, true);
    let user = add_staff(&app, "sales");
    let id = connect_personal(&s, &mgr, &mut app, &user, OWN, AT);
    let file = personal_file(&dir.0, &id);
    let from = Message { from: OWN.to_ascii_uppercase(), authority: SendAuthority { owner: Some(user.name.clone()), drafted_for: None }, ..message() };
    s.w().token_file = Some(file.clone());
    let send_from = |app: &basewright_core::App, message: &Message| {
        match mgr.mail().personal_connection(app, OUT, &message.from, &message.authority) {
            Ok(personal) => mgr.mail().send_via(app, OUT, &Map::new(), message, personal.as_deref()),
            Err(error) => SendOutcome::Failed { error, code: None, retry_after: None },
        }
    };
    sent(send_from(&app, &from));
    sent(send_from(&app, &from));
    assert_eq!(posts(&s).iter().map(|post| post.url.as_str()).collect::<Vec<_>>(), ["/v1.0/me/sendMail"; 2]);
    assert_eq!(s.w().refresh_seen, ["personal-refresh"]);
    assert_eq!(s.w().file_at_graph, ["Bearer sat-1 rt-2"; 2]);
    let refresh = s.seen().into_iter().find(|r| r.body.contains("grant_type=refresh_token")).unwrap();
    assert_eq!(crate::connector_m365_tests::form(&refresh.body, "scope"), "offline_access openid User.Read Mail.Send");

    let refusal = |message: &Message| match send_from(&app, message) {
        SendOutcome::Failed { error, .. } => error,
        other => panic!("expected refusal, got {other:?}"),
    };
    let mut saved = read_personal_file(&file);
    saved["refresh_token"] = json!("needs-mfa");
    crate::remote_access::write_private(&file, &saved.to_string()).unwrap();
    s.w().refresh_reject_by_token.insert("needs-mfa".into(), mfa());
    assert_eq!(refusal(&from), super::RECONNECT);
    let mut saved = read_personal_file(&file);
    saved["refresh_token"] = Value::Null;
    saved["outage"] = Value::Null;
    crate::remote_access::write_private(&file, &saved.to_string()).unwrap();
    assert_eq!(refusal(&from), super::RECONNECT);
    let unknown = Message { from: "unknown@example.test".into(), ..message() };
    assert_eq!(refusal(&unknown), "unknown@example.test is not one of the connector's sender choices");
    assert_eq!(posts(&s).len(), 2);
    personal_route(&mgr, &mut app, &user, "DELETE", &format!("/{id}"), "").unwrap();
    sent(send_from(&app, &from));
    assert!(posts(&s)[2].url.starts_with("/v1.0/users/"));
}

#[test]
fn hourly_personal_signin_check_notifies_only_the_owner_once_per_outage() {
    let s = stub();
    let (_dir, mgr, mut app) = send_only(&s);
    let first = add_staff(&app, "first");
    let second = add_staff(&app, "second");
    save_send_signin(&mgr, true);
    connect_personal(&s, &mgr, &mut app, &first, OWN, AT);
    connect_personal(&s, &mgr, &mut app, &second, MAILBOX, AT);
    let store = mgr.mail().personal.as_ref().unwrap();
    store.tick(&app, mgr.mail(), AT).unwrap();
    assert_eq!(s.w().refresh_seen.len(), 2);
    s.w().refresh_reject_by_token.insert("rt-2".into(), mfa());
    store.tick(&app, mgr.mail(), AT + HOUR - 1).unwrap();
    assert_eq!(s.w().refresh_seen.len(), 2, "the accounts are checked hourly");
    store.tick(&app, mgr.mail(), AT + HOUR).unwrap();
    store.tick(&app, mgr.mail(), AT + 2 * HOUR).unwrap();
    let user: String = app.db.query_row("SELECT \"user\" FROM _notifications WHERE title = ?1",
        basewright_core::params![format!("Sign in again to send as {OWN}")], |r| r.get(0)).unwrap();
    assert_eq!(user, "first");
    assert_eq!(send_notices(&app, &format!("Sign in again to send as {OWN}")).len(), 1);
    assert!(send_notices(&app, "Email sending stopped").is_empty());
    let status = personal_route(&mgr, &mut app, &crate::test_support::root(), "GET", "", "").unwrap();
    assert_eq!(status["connections"][0]["needs_sign_in"], true);
    assert_eq!(status["connections"][1]["needs_sign_in"], false);
    s.w().refresh_reject_by_token.clear();
    store.tick(&app, mgr.mail(), AT + 3 * HOUR).unwrap();
    let user: String = app.db.query_row("SELECT \"user\" FROM _notifications WHERE title = 'Email sending working again'",
        basewright_core::params![], |r| r.get(0)).unwrap();
    assert_eq!(user, "first");
}

#[test]
fn a_saved_personal_address_without_a_refresh_token_still_owns_its_route() {
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let p = MailPuller::from_dir(dir.0.clone());
    write_settings(&dir.0, OUT, &json!({"send_from": [OWN],
        "login_url": "http://127.0.0.1:1", "graph_url": "http://127.0.0.1:1/v1.0"}));
    let (mgr, mut app) = manager(&dir.0, p);
    save_send_signin(&mgr, true);
    let owner = add_staff(&app, "staff");
    let other = add_staff(&app, "other");
    let id = m365::personal::account_id(&owner.name);
    let file = personal_file(&dir.0, &id);
    crate::remote_access::write_private(&file, &json!({"user_id": owner.name, "address": OWN,
        "created_at": "2026-01-01", "tid": crate::connector_m365_tests::TENANT}).to_string()).unwrap();

    let from = Message { from: OWN.to_ascii_uppercase(), authority: SendAuthority { owner: Some(owner.name.clone()), drafted_for: None }, ..message() };
    let personal = mgr.mail().personal_connection(&app, OUT, &from.from, &from.authority).unwrap();
    assert_eq!(personal.as_deref(), Some(id.as_str()));
    assert!(matches!(mgr.mail().send_via(&app, OUT, &Map::new(), &from, personal.as_deref()),
        SendOutcome::Failed { error, .. } if error == super::RECONNECT));
    let store = mgr.mail().personal.as_ref().unwrap();
    for now in [AT, AT + HOUR] { store.tick(&app, mgr.mail(), now).unwrap(); }
    let mut query = app.db.prepare("SELECT \"user\" FROM _notifications WHERE title = ?1").unwrap();
    let owners: Vec<String> = query.query_map(basewright_core::params![format!("Sign in again to send as {OWN}")], |r| r.get(0))
        .unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(owners, ["staff"]);
    drop(query);

    let path = format!("/{id}");
    assert_eq!(personal_route(&mgr, &mut app, &other, "DELETE", &path, "").unwrap_err().0, 403);
    let key = Actor { key: true, ..owner.clone() };
    assert_eq!(personal_route(&mgr, &mut app, &key, "POST", "/connect", "{}").unwrap_err().1, "screen_only");
    assert_eq!(personal_route(&mgr, &mut app, &key, "DELETE", &path, "").unwrap_err().1, "screen_only");
    let status = personal_route(&mgr, &mut app, &owner, "GET", "", "").unwrap();
    assert_eq!(status["connection"]["needs_sign_in"], true);
    personal_route(&mgr, &mut app, &owner, "DELETE", &path, "").unwrap();
    assert!(mgr.mail().personal_connection(&app, OUT, OWN, &SendAuthority::default()).unwrap().is_none());
}

#[test]
fn sending_entity_signs_in_with_the_send_scope() {
    let s = stub();
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let p = MailPuller::from_dir(dir.0.clone());
    write_settings(&dir.0, OUT, &s.signin_settings(json!([{"address": MAILBOX, "kind": "user"}])));
    s.w().me = json!({"displayName": "Owner", "mail": OWN});
    s.w().device.push_back("ok_send".into());
    let (manager, app) = manager(&dir.0, p);
    let call = |action, body| manager.call(&app.contract, action, Some(OUT), &body);
    call("connect", json!({})).unwrap();
    let started = s.seen().into_iter().find(|r| r.url.ends_with("/devicecode")).unwrap();
    assert!(started.body.contains(SEND_SCOPE) && !started.body.contains("Group-Conversation"));
    for _ in 0..400 {
        if manager.connect_state(OUT)["state"] != "waiting" { break; }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(manager.connect_state(OUT)["state"], "connected");
    manager.mail().ready(OUT, &Map::new()).unwrap();
    assert_eq!(manager.mail().signed_in(OUT).unwrap().unwrap()["tid"], crate::connector_m365_tests::TENANT);
    assert!(manager.mail().signed_in("Mail").unwrap().is_none());
}

#[test]
fn send_settings_offer_the_account_and_shared_mailboxes_and_reject_other_senders() {
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    let p = MailPuller::from_dir(dir.0.clone());
    write_settings(&dir.0, OUT, &json!({"mailboxes": [
        {"address": MAILBOX, "kind": "user"}, {"address": GROUP, "kind": "group", "group_id": "group-1"},
    ]}));
    p.save_sign_in(OUT, &token("out-refresh", true)).unwrap();
    let (manager, app) = manager(&dir.0, p);
    let call = |action, body| manager.call(&app.contract, action, Some(OUT), &body);
    let settings = call("settings", json!({"send_from": [OWN.to_uppercase(), MAILBOX]})).unwrap();
    assert_eq!(settings["can_send_from"], json!([OWN, MAILBOX]));
    assert_eq!(settings["settings"]["can_send_from"], json!([OWN, MAILBOX]));
    assert_eq!(settings["settings"]["send_from"], json!([OWN, MAILBOX]));
    assert!(settings["reason"].is_null());
    for address in [GROUP, "other@example.test"] {
        let (status, _, error) = call("settings", json!({"send_from": [address]})).unwrap_err();
        assert_eq!(status, 400);
        assert_eq!(error, format!("{} is not one of the connector's sender choices", address));
    }
    assert_eq!(call("settings", json!({})).unwrap()["settings"]["send_from"], json!([OWN, MAILBOX]));
}

#[test]
fn an_unreachable_sign_in_service_is_tried_again_and_sends_nothing() {
    // After a restart cleared the token cache, a brief sign-in outage caused
    // a permanent send failure before any mail was sent.
    let s = stub();
    let mut raw = settings(&s);
    raw["login_url"] = json!("http://127.0.0.1:1");
    let p = MailPuller::with_settings(raw).with_token(token("out-refresh", true));
    match send(&p, &message()) {
        SendOutcome::Failed { error, code: None, retry_after: Some(_) } => assert!(error.starts_with("sign-in failed: the Microsoft sign-in service could not be reached (") && error.contains("Connection Failed"), "{}", error),
        other => panic!("expected a retryable failure, got {:?}", other),
    }
    assert!(posts(&s).is_empty());

    // a refusal by the sign-in service is not "unreachable": it stays final
    assert!(GErr::SignIn(SIGN_IN_UNREACHABLE.into()).unreachable() && GErr::Network("Dns".into()).unreachable());
    assert!(!GErr::SignIn("AADSTS70008: made-up".into()).unreachable() && !GErr::Reconnect("made-up".into()).unreachable());
}

/// A sign-in service on a local port: the first connection is closed without an answer,
/// the rest get a token, keep-alive. Gives the URL and the count of connections.
fn flaky_sign_in() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let n = seen.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(_) if n == 0 => return,
                        Ok(_) => {
                            let body = r#"{"access_token":"at-1","expires_in":3600}"#;
                            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n", body.len());
                            if conn.write_all(format!("{}{}", head, body).as_bytes()).is_err() { return; }
                        }
                    }
                }
            });
        }
    });
    (url, count)
}

#[test]
fn a_sign_in_request_never_reuses_a_connection_and_a_dropped_one_is_tried_again() {
    // A sign-in POST on a pooled connection that has quietly died can fail
    // immediately with "Network Error" because ureq does not retry it.
    let (url, connections) = flaky_sign_in();
    let p = sender(&stub());
    // the first connection is dropped without an answer: asked again on a new one
    assert_eq!(p.token_request(&url, &[("grant_type", "refresh_token")]).unwrap()["access_token"], "at-1");
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 2);
    // the server keeps the connection open, yet the next request opens its own
    assert_eq!(p.token_request(&url, &[("grant_type", "refresh_token")]).unwrap()["access_token"], "at-1");
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 3);
}

fn app_settings(s: &Stub, send_from: Value) -> Value {
    json!({"auth": "app", "tenant_id": "tenant-1", "client_id": "client-1", "client_secret": "made-up-secret", "send_from": send_from,
        "mailboxes": [{"address": MAILBOX, "kind": "user"}, {"address": GROUP, "kind": "group", "group_id": "group-1"}],
        "login_url": s.base, "graph_url": format!("{}/v1.0", s.base)})
}

#[test]
fn an_app_registration_sends_without_anyones_sign_in() {
    let s = stub();
    let p = MailPuller::with_settings(app_settings(&s, json!([OWN])));
    assert!(p.ready(OUT, &Map::new()).is_ok());
    for from in [OWN, MAILBOX] {
        sent(send(&p, &Message { from: from.into(), ..message() }));
    }
    let seen = posts(&s);
    assert_eq!(seen.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["/v1.0/users/owner%40example.test/sendMail", "/v1.0/users/shared%40example.test/sendMail"]);
    assert!(seen.iter().all(|r| r.header("Authorization") == Some("Bearer tok-1")));
    // only the mailboxes named: the registration itself could reach more
    for from in [GROUP, "other@example.test"] {
        let SendOutcome::Failed { error, .. } = send(&p, &Message { from: from.into(), ..message() }) else { panic!("{from} was sent from") };
        assert_eq!(error, format!("{} is not one of the connector's sender choices", from));
    }
    assert_eq!(posts(&s).len(), 2);
    // a sign-in left over from before gives its account no say
    let p = MailPuller::with_settings(app_settings(&s, json!([]))).with_token(token("left-over", true));
    assert!(matches!(send(&p, &Message { from: OWN.into(), ..message() }), SendOutcome::Failed { .. }));
    assert!(s.w().refresh_seen.is_empty());
}

#[test]
fn an_app_registrations_refusals_say_what_to_do() {
    let s = stub();
    let p = MailPuller::with_settings(app_settings(&s, json!([OWN])));
    let from_own = Message { from: OWN.into(), ..message() };
    s.w().send_answers.push_back((403, None, json!({"error": {"code": "ErrorAccessDenied"}})));
    let SendOutcome::Failed { error, retry_after: None, .. } = send(&p, &from_own) else { panic!() };
    assert_eq!(error, "The app registration may not send from owner@example.test. In Exchange Online, an admin must give it the role Application Mail.Send for this mailbox. A change there can take up to 2 hours to work");
    // a token refused before anything left is tried again with a new one
    s.w().send_answers.push_back((401, None, json!({})));
    assert!(matches!(send(&p, &from_own), SendOutcome::Failed { retry_after: Some(Duration::ZERO), code: None, .. }));
    sent(send(&p, &from_own));
    assert_eq!(posts(&s).last().unwrap().header("Authorization"), Some("Bearer tok-2"));
    // an expired secret stops every email: the admins are told
    let p = MailPuller::with_settings(app_settings(&s, json!([OWN])));
    s.w().token_error = Some(json!({"error": "invalid_client", "error_codes": [7000222]}));
    let SendOutcome::Failed { error, code: None, retry_after: None } = send(&p, &from_own) else { panic!() };
    assert_eq!(error, "Microsoft did not accept the app registration (the client secret is wrong or has expired)");
    assert!(p.refuses_all(&error));
}

#[test]
fn app_registration_settings_name_their_senders_and_tenant() {
    let s = stub();
    let dir = Scratch::new(&std::env::temp_dir()).unwrap();
    write_settings(&dir.0, OUT, &json!({"login_url": s.base, "graph_url": format!("{}/v1.0", s.base)}));
    let (manager, app) = manager(&dir.0, MailPuller::from_dir(dir.0.clone()));
    let call = |body| manager.call(&app.contract, "settings", Some(OUT), &body);
    let tenant = "33333333-3333-4333-8333-33333333333A";
    let registration = json!({"auth": "app", "tenant_id": tenant, "client_id": "client-1", "client_secret": "made-up-secret"});
    let status = call(registration.clone()).unwrap();
    assert_eq!(status["send_status"], "sign_in_again");
    assert_eq!(status["reason"], "No address to send from is chosen yet");
    let status = call(json!({"send_from": [OWN.to_uppercase()]})).unwrap();
    assert_eq!((&status["send_status"], &status["can_send_from"]), (&json!("ready"), &json!([OWN])));
    assert!(!status.to_string().contains("made-up-secret"));
    // people's own sending connections must be of the same business
    assert_eq!(manager.mail().admin_tenant(&app.contract).unwrap(), Some(tenant.to_lowercase()));
    call(json!({"tenant_id": "example.test"})).unwrap();
    assert_eq!(manager.mail().admin_tenant(&app.contract).unwrap(), None);
}
