//! Outbound webhooks end to end on a real SQLite database: a `webhook` step
//! queues one delivery inside the automation's run, the native sender posts
//! it (a fake network here), and 2xx, retries and refusals land as the
//! contract says. Then the contract checks.
use crate::test_support::{open, root};
use crate::webhook_send::{self, Transport};
use basewright_core::automations::run_due;
use basewright_core::webhooks::{self, Post};
use basewright_core::{changes, handle, params, App};
use serde_json::{json, Value};
use std::cell::RefCell;

const BASE: &str = include_str!("automation_contract.yaml");

const HOOKS: &str = r#"
webhooks:
  site: { url: "http://127.0.0.1:9/api/revalidate", secret_env: BASEWRIGHT_TEST_WEBHOOK_SECRET }
automations:
  tell_the_site:
    run_as: ops_bot
    when: { entity: Deal, moves: win }
    do:
      - webhook: { to: site, fields: [name, stage] }
      - update: { set: { touched: "1" } }
"#;

fn app(yaml: &str) -> App {
    let (db, contract) = open(&format!("{}\n{}", BASE, yaml));
    App { db, contract, contract_path: String::new(), throttle: Default::default(), files: None }
}

fn call(app: &App, method: &str, path: &str, body: Value) -> Value {
    handle(&app.db, &app.contract, &root(), method, path, &body.to_string()).unwrap_or_else(|e| panic!("{:?}", e)).1
}

fn run(app: &App) {
    while run_due(app, 100, 60_000).progressed > 0 {}
}

/// Answers each post with the next code (or no answer), and keeps what was posted.
struct Fake {
    answers: RefCell<Vec<Result<u16, String>>>,
    posts: RefCell<Vec<(String, Vec<(String, String)>, String)>>,
}
impl Fake {
    fn new(answers: Vec<Result<u16, String>>) -> Self {
        Fake { answers: RefCell::new(answers), posts: RefCell::new(vec![]) }
    }
}
impl Transport for Fake {
    fn post(&self, p: &Post) -> Result<u16, String> {
        self.posts.borrow_mut().push((p.url.clone(), p.headers.clone(), String::from_utf8_lossy(&p.body).to_string()));
        self.answers.borrow_mut().remove(0)
    }
}

fn deliveries(app: &App) -> Vec<Value> {
    webhooks::list(&app.db, &root(), "").unwrap()["items"].as_array().unwrap().clone()
}

/// Makes every queued delivery due now (as if its retry wait had passed).
fn due_now(app: &App) {
    app.db.execute("UPDATE _webhook_outbox SET due_at = 0 WHERE status = 'queued'", params![]).unwrap();
}

#[test]
fn a_webhook_step_queues_one_signed_delivery_and_the_sender_posts_it() {
    std::env::set_var("BASEWRIGHT_TEST_WEBHOOK_SECRET", "s3cret");
    let app = app(HOOKS);
    let deal = call(&app, "POST", "/api/v1/records/Deal", json!({"name": "ERP"}));
    let id = deal["id"].as_str().unwrap().to_string();
    call(&app, "PATCH", &format!("/api/v1/records/Deal/{id}"), json!({"stage": "Won"}));
    run(&app);
    // queued with the run, and the run went on to its next step
    let d = deliveries(&app);
    assert_eq!(d.len(), 1);
    assert_eq!((d[0]["status"].as_str(), d[0]["webhook"].as_str(), d[0]["record_id"].as_str()), (Some("queued"), Some("site"), Some(id.as_str())));
    assert_eq!(d[0]["body"]["data"], json!({"name": "ERP", "stage": "Won"}));
    assert_eq!(d[0]["body"]["automation"], "tell_the_site");
    assert_eq!(call(&app, "GET", &format!("/api/v1/records/Deal/{id}"), Value::Null)["touched"], 1);

    let net = Fake::new(vec![Ok(204)]);
    assert_eq!(webhook_send::deliver_for(&app.db, &app.contract, &net, None, 5_000), 1);
    let posts = net.posts.borrow();
    let (url, headers, body) = &posts[0];
    assert_eq!(url, "http://127.0.0.1:9/api/revalidate");
    let h = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default();
    assert_eq!(h("X-Basewright-Delivery"), d[0]["id"].as_str().unwrap());
    let want = webhooks::hmac_sha256(b"s3cret", format!("{}.{}", h("X-Basewright-Timestamp"), body).as_bytes());
    assert_eq!(h("X-Basewright-Signature"), format!("sha256={}", want.iter().map(|b| format!("{:02x}", b)).collect::<String>()));
    assert_eq!(deliveries(&app)[0]["status"], "sent");
    // nothing more to send
    assert_eq!(webhook_send::deliver_for(&app.db, &app.contract, &Fake::new(vec![]), None, 5_000), 0);
}

#[test]
fn a_paused_app_runs_and_posts_nothing_until_it_goes_on() {
    std::env::set_var("BASEWRIGHT_TEST_WEBHOOK_SECRET", "s3cret");
    let app = app(HOOKS);
    let pause = |on: i64| {
        app.db.execute("INSERT INTO _paused VALUES (1,?1,0) ON CONFLICT(singleton) DO UPDATE SET paused=?1", params![on]).unwrap();
    };
    let next = || (basewright_core::automations::next_due(&app.db, &app.contract), webhooks::next_due(&app.db));
    let deal = call(&app, "POST", "/api/v1/records/Deal", json!({"name": "ERP"}));
    pause(1);
    // people go on working; what it starts waits
    call(&app, "PATCH", &format!("/api/v1/records/Deal/{}", deal["id"].as_str().unwrap()), json!({"stage": "Won"}));
    assert_eq!((next(), run_due(&app, 100, 60_000).ran), ((None, None), 0));
    assert!(deliveries(&app).is_empty());
    pause(0);
    assert!(next().0.is_some());
    run(&app);
    assert_eq!(deliveries(&app).len(), 1);

    // paused with a delivery waiting, also one that a sender is about to take
    let due = webhooks::due(&app.db, 10);
    pause(1);
    assert!(!webhooks::claim(&app.db, &due[0]));
    assert_eq!((next().1, webhook_send::deliver_for(&app.db, &app.contract, &Fake::new(vec![]), None, 5_000)), (None, 0));
    pause(0);
    assert_eq!(webhook_send::deliver_for(&app.db, &app.contract, &Fake::new(vec![Ok(204)]), None, 5_000), 1);
    assert_eq!(deliveries(&app)[0]["status"], "sent");
}

#[test]
fn failures_are_retried_three_times_then_failed_and_a_refusal_fails_at_once() {
    std::env::set_var("BASEWRIGHT_TEST_WEBHOOK_SECRET", "s3cret");
    let app = app(HOOKS);
    for name in ["A", "B"] {
        let deal = call(&app, "POST", "/api/v1/records/Deal", json!({"name": name}));
        call(&app, "PATCH", &format!("/api/v1/records/Deal/{}", deal["id"].as_str().unwrap()), json!({"stage": "Won"}));
    }
    run(&app);
    // A: 503, no answer, 429, 500 -> failed after the third retry. B: 404 -> failed at once.
    let net = Fake::new(vec![Ok(503), Ok(404)]);
    assert_eq!(webhook_send::deliver_for(&app.db, &app.contract, &net, None, 5_000), 2);
    let by = |app: &App, status: &str| deliveries(app).into_iter().filter(|d| d["status"] == status).collect::<Vec<_>>();
    assert_eq!(by(&app, "failed").len(), 1);
    assert_eq!(by(&app, "failed")[0]["error"], "answered 404");
    let q = by(&app, "queued");
    assert_eq!((q.len(), q[0]["attempts"].as_i64()), (1, Some(1)));
    // not due again until its wait has passed
    assert_eq!(webhook_send::deliver_for(&app.db, &app.contract, &Fake::new(vec![]), None, 5_000), 0);
    for answer in [Err("connection refused".to_string()), Ok(429), Ok(500)] {
        due_now(&app);
        assert_eq!(webhook_send::deliver_for(&app.db, &app.contract, &Fake::new(vec![answer]), None, 5_000), 1);
    }
    assert_eq!(by(&app, "failed").len(), 2);
    assert_eq!(by(&app, "queued").len(), 0);
}

#[test]
fn a_missing_setting_fails_the_delivery_with_what_to_set() {
    let app = app(&HOOKS.replace("url: \"http://127.0.0.1:9/api/revalidate\"", "url_env: BASEWRIGHT_TEST_WEBHOOK_URL_UNSET"));
    let deal = call(&app, "POST", "/api/v1/records/Deal", json!({"name": "X"}));
    call(&app, "PATCH", &format!("/api/v1/records/Deal/{}", deal["id"].as_str().unwrap()), json!({"stage": "Won"}));
    run(&app);
    let net = Fake::new(vec![]);
    webhook_send::deliver_for(&app.db, &app.contract, &net, None, 5_000);
    assert!(net.posts.borrow().is_empty());
    let d = &deliveries(&app)[0];
    assert_eq!(d["status"], "failed");
    assert!(d["error"].as_str().unwrap().contains("BASEWRIGHT_TEST_WEBHOOK_URL_UNSET"), "{d}");
}

#[test]
fn the_contract_refuses_webhooks_that_cannot_be_sent() {
    let errors = |yaml: &str| changes::parse_and_check(&format!("{}\n{}", BASE, yaml)).err().map(|e| e.join("\n")).unwrap_or_default();
    assert_eq!(errors(HOOKS), "");
    assert_eq!(errors(&HOOKS.replace("webhook: { to: site, fields: [name, stage] }", "webhook: site")), "");
    for (yaml, want) in [
        (HOOKS.replace("to: site,", "to: nope,"), "`nope` is not a webhook"),
        (HOOKS.replace("fields: [name, stage]", "fields: [nope]"), "`nope` is not a stored field of Deal"),
        (HOOKS.replace("fields: [name, stage]", "fields: [name], extra: 1"), "`extra` is not part of a webhook action"),
        (HOOKS.replace("http://127.0.0.1:9", "http://example.com"), "https://"),
        (HOOKS.replace("secret_env: BASEWRIGHT_TEST_WEBHOOK_SECRET", "secret: hunter2"), "`secret` is not part of a webhook"),
        (HOOKS.replace("      - update: { set: { touched: \"1\" } }\n", "      - for_each: { entity: Task, via: deal, do: [ { webhook: site } ] }\n"), "for_each"),
    ] {
        let e = errors(&yaml);
        assert!(e.contains(want), "{want}: {e}");
    }
}
