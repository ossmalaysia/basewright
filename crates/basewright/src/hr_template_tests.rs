//! Exercise the embedded HR template on a real SQLite database.
use crate::{backends, documents_tests::{workspace, workspace_in, T}, filestore, test_support::who};
use basewright_core::{auth::Scope, handle, template_list, template_text, users};
use serde_json::{json, Value};

#[test]
fn hr_template_scopes_staff_and_enforces_leave_and_reimbursement_decisions() {
    let gallery = template_list();
    assert!(gallery["items"].as_array().unwrap().iter()
        .any(|t| t["id"] == "hr" && t["title"] == "Human Resources"));
    staff_leave_and_claims(workspace(&template_text("hr").unwrap()));
}

#[test]
fn hr_template_works_on_a_host_like_the_worker() {
    staff_leave_and_claims(workspace_in(
        &template_text("hr").unwrap(),
        |d| std::rc::Rc::new(filestore::LocalDir { dir: d.join("files") }),
        backends::open_like_worker,
    ));
}

fn staff_leave_and_claims(t: T) {
    let app = &t.s.app;
    let db = &app.db;
    basewright_engine::set_clock(Some(basewright_engine::Clock { now_ms: 1_795_982_400_000, offset_min: 480 }));
    users::create(db, "root", "a long password 1", Scope::Owner).unwrap();
    let root = users::actor_for(db, "root").unwrap();
    for n in ["staff", "lead", "other", "people"] {
        users::create(db, n, "a long password 1", Scope::Use).unwrap();
    }
    users::set_roles(db, "people", &["hr".to_owned()]).unwrap();
    let hr = users::actor_for(db, "people").unwrap();
    let lead = who("lead", &["employee", "manager"]);
    let staff = who("staff", &["employee"]);
    let other = who("other", &["employee", "manager"]);
    let call = |actor, method: &str, path: &str, data: Value| {
        handle(db, &app.contract, actor, method, &format!("/api/v1/records/{path}"), &data.to_string())
            .map(|(_, row)| row).map_err(|e| (e.0, e.1.to_string(), e.2))
    };
    let create = |actor, entity: &str, data| {
        call(actor, "POST", entity, data).unwrap_or_else(|e| panic!("{entity}: {e:?}"))["id"].as_str().unwrap().to_owned()
    };
    let get = |actor, path: &str| call(actor, "GET", path, Value::Null);
    let patch = |actor, path: &str, data| call(actor, "PATCH", path, data);
    let department = create(&hr, "Department", json!({"name":"Support"}));
    let employee = create(&root, "Employee", json!({
        "name":"Test Employee", "job_title":"Support rep", "department":department,
        "login":"staff", "work_email":"staff@example.org", "manager":"lead",
        "joined_on":"2026-01-01", "hr_note":"Restricted"
    }));
    let profile = format!("Employee/{employee}");
    patch(&hr, &profile, json!({"status":"Active"})).unwrap();
    assert_eq!(get(&hr, &profile).unwrap()["hr_note"], "Restricted");
    for reader in [&lead, &staff] {
        assert!(get(reader, &profile).unwrap().get("hr_note").is_none());
        assert!(patch(reader, &profile, json!({"manager":"other"})).is_err());
    }
    assert_eq!(get(&other, &profile).unwrap_err().0, 404);
    let task = create(&hr, "StaffTask", json!({"employee":employee, "task":"Read handbook", "due_on":"2026-01-02"}));
    let task = format!("StaffTask/{task}");
    assert!(patch(&staff, &task, json!({"task":"Changed"})).is_err());
    assert_eq!(patch(&staff, &task, json!({"status":"Done"})).unwrap()["completed_by"], "staff");

    let balance = create(&hr, "LeaveBalance", json!({"employee":employee, "year":"2026", "allowance":3}));
    let account = format!("LeaveBalance/{balance}");
    assert!(patch(&staff, &account, json!({"allowance":30})).is_err());
    let request = |start: &str, end: &str| json!({"balance":balance, "starts_on":start, "ends_on":end});
    for invalid in [request("2026-12-02", "2026-12-01"), request("2026-12-31", "2027-01-01")] {
        assert!(call(&staff, "POST", "LeaveRequest", invalid).is_err());
    }
    let mixed_up = call(&staff, "POST", "LeaveRequest", request("2026-12-02", "2026-12-01")).unwrap_err();
    assert_eq!(mixed_up.2, "End date must be on or after start date");
    let days = request("2026-12-01", "2026-12-02");
    assert!(call(&other, "POST", "LeaveRequest", days.clone()).is_err());
    let leave = format!("LeaveRequest/{}", create(&staff, "LeaveRequest", days));
    assert!(patch(&staff, &leave, json!({"feedback":"Pretend decision"})).is_err());
    let submit = |path: &str| patch(&staff, path, json!({"status":"Pending"})).unwrap();
    assert_eq!(submit(&leave)["requester"], "staff");
    assert_eq!(get(&staff, &account).unwrap()["pending"].as_f64(), Some(2.0));
    assert!(patch(&staff, &leave, json!({"ends_on":"2026-12-05"})).is_err());
    let approve = |actor, path: &str| patch(actor, path, json!({"status":"Approved"}));
    assert!(approve(&other, &leave).is_err());
    assert!(approve(&staff, &leave).is_err());
    let promoted = who("staff", &["employee", "manager"]);
    assert!(approve(&promoted, &leave).is_err());
    assert_eq!(approve(&lead, &leave).unwrap()["reviewer"], "lead");
    assert!(patch(&staff, &leave, json!({"starts_on":"2026-12-02"})).is_err());
    let over = format!("LeaveRequest/{}", create(&staff, "LeaveRequest", request("2026-12-10", "2026-12-11")));
    submit(&over);
    assert_eq!(approve(&lead, &over).unwrap_err().1, "invariant_failed");
    assert_eq!(get(&staff, &account).unwrap()["remaining"].as_f64(), Some(1.0));
    assert!(patch(&lead, &over, json!({"status":"Declined"})).is_err());
    patch(&lead, &over, json!({"status":"Declined", "feedback":"Only one day left"})).unwrap();
    assert_eq!(get(&lead, &account).unwrap()["pending"].as_f64(), Some(0.0));

    let calendar = create(&hr, "WorkCalendar", json!({
        "name":"Support 2026", "holidays":"2026-12-14", "extra_dates":"2026-12-12"
    }));
    let family = create(&hr, "LeaveBalance", json!({
        "employee":employee, "year":"2026", "kind":"Family", "allowance":3.5, "calendar":calendar
    }));
    let missing_calendar = json!({"balance":family,"starts_on":"2026-12-11","ends_on":"2026-12-14"});
    assert!(call(&staff, "POST", "LeaveRequest", missing_calendar).is_err());
    let draft = |start: &str, end: &str, portion: &str| {
        let data = json!({"balance":family,"calendar":calendar,"starts_on":start,"ends_on":end,"portion":portion});
        format!("LeaveRequest/{}", create(&staff, "LeaveRequest", data))
    };
    let overlap = draft("2026-12-02", "2026-12-03", "Full");
    assert_eq!(patch(&staff, &overlap, json!({"status":"Pending"})).unwrap_err().1, "overlap");
    assert!(patch(&hr, &leave, json!({"status":"Cancelled"})).is_err());
    let cancelled = patch(&hr, &leave, json!({"status":"Cancelled","cancellation_note":"Trip cancelled"})).unwrap();
    assert_eq!(cancelled["cancelled_by"], "people");
    assert_eq!(get(&staff, &account).unwrap()["remaining"].as_f64(), Some(3.0));
    submit(&overlap);
    let morning = draft("2026-12-12", "2026-12-12", "Morning");
    let afternoon = draft("2026-12-12", "2026-12-12", "Afternoon");
    submit(&morning);
    submit(&afternoon);
    let whole = draft("2026-12-11", "2026-12-14", "Full");
    assert_eq!(get(&lead, &whole).unwrap()["days"].as_f64(), Some(2.0));
    assert!(patch(&lead, &whole, json!({"handover":"Changed"})).is_err());
    assert_eq!(patch(&staff, &whole, json!({"status":"Pending"})).unwrap_err().1, "overlap");
    approve(&lead, &morning).unwrap();
    assert_eq!(get(&staff, &format!("LeaveBalance/{family}")).unwrap()["remaining"].as_f64(), Some(3.0));

    let claim = create(&staff, "ExpenseClaim", json!({"employee":employee, "purpose":"Taxi", "category":"Travel", "amount":48, "spent_on":"2026-10-01"}));
    let claim = format!("ExpenseClaim/{claim}");
    assert!(patch(&staff, &claim, json!({"payment_ref":"Fake payment"})).is_err());
    let refused = |data| patch(&staff, &claim, data).unwrap_err().2;
    assert_eq!(refused(json!({"status":"Pending"})), "Attach the receipt, and enter its issuer and number");
    assert_eq!(refused(json!({"vendor":"City|Taxi"})), "Leave the sign | out of the receipt issuer and number");
    let receipt = basewright_core::files::upload(app, &staff, "taxi.pdf", "application/pdf", b"%PDF-1.4 test %%EOF").unwrap();
    patch(&staff, &claim, json!({"receipt":receipt["id"],"receipt_no":"A-01","vendor":"City Taxi"})).unwrap();
    submit(&claim);
    assert!(approve(&other, &claim).is_err());
    approve(&lead, &claim).unwrap();
    assert!(patch(&staff, &claim, json!({"amount":480})).is_err());
    let pay = json!({"status":"Paid","payment_ref":"TX-01"});
    assert!(patch(&lead, &claim, pay.clone()).is_err());
    assert!(patch(&hr, &claim, json!({"status":"Paid"})).is_err());
    assert_eq!(patch(&hr, &claim, pay).unwrap()["paid_by"], "people");
    assert!(patch(&hr, &claim, json!({"amount":49})).is_err());

    let other_receipt = basewright_core::files::upload(app, &staff, "return.pdf", "application/pdf", b"%PDF-1.4 return %%EOF").unwrap();
    let second = create(&staff, "ExpenseClaim", json!({
        "employee":employee,"purpose":"Return trip","category":"Travel","amount":49,"spent_on":"2026-10-02",
        "receipt":other_receipt["id"],"vendor":" city TAXI ","receipt_no":"a-01"
    }));
    let second = format!("ExpenseClaim/{second}");
    assert_eq!(patch(&staff, &second, json!({"status":"Pending"})).unwrap_err().1, "not_unique");
    patch(&staff, &second, json!({"receipt_no":"A-02"})).unwrap();
    submit(&second);
    approve(&lead, &second).unwrap();
    assert_eq!(patch(&hr, &second, json!({"status":"Paid","payment_ref":" tx-01 "})).unwrap_err().1, "not_unique");

    let session = users::start_session(db, "staff").unwrap();
    assert!(patch(&hr, &profile, json!({"login":"other"})).is_err());
    assert!(patch(&hr, &profile, json!({"status":"Exited","left_on":"2027-01-01"})).is_err());
    assert!(users::session(db, &session).is_some());
    let exit = patch(&hr, &profile, json!({"status":"Exited","left_on":"2026-11-30"})).unwrap();
    assert_eq!(exit["offboarded_by"], "people");
    assert!(users::session(db, &session).is_none());
    assert!(users::actor_for(db, "staff").is_none());
    assert!(approve(&lead, &afternoon).is_err());
}
