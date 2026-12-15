//! Exercise the embedded HR template on a real SQLite database.
use crate::test_support::{open, who};
use keelson_core::{auth::Scope, handle, template_list, template_text, users};
use serde_json::{json, Value};

#[test]
fn hr_template_scopes_staff_and_enforces_leave_and_reimbursement_decisions() {
    let gallery = template_list();
    assert!(gallery["items"].as_array().unwrap().iter()
        .any(|t| t["id"] == "hr" && t["title"] == "Human Resources"));
    let (db, c) = open(&template_text("hr").unwrap());
    users::ensure(&db).unwrap();
    for n in ["staff", "lead", "other", "people"] {
        users::create(&db, n, "a long password 1", Scope::Use).unwrap();
    }
    let hr = who("people", &["employee", "hr"]);
    let lead = who("lead", &["employee", "manager"]);
    let staff = who("staff", &["employee"]);
    let other = who("other", &["employee", "manager"]);
    let call = |actor, method: &str, path: &str, data: Value| {
        handle(&db, &c, actor, method, &format!("/api/v1/records/{path}"), &data.to_string())
            .map(|(_, row)| row).map_err(|e| (e.0, e.1.to_string(), e.2))
    };
    let create = |actor, entity: &str, data| {
        call(actor, "POST", entity, data).unwrap_or_else(|e| panic!("{entity}: {e:?}"))["id"].as_str().unwrap().to_owned()
    };
    let get = |actor, path: &str| call(actor, "GET", path, Value::Null);
    let patch = |actor, path: &str, data| call(actor, "PATCH", path, data);
    let department = create(&hr, "Department", json!({"name":"Support"}));
    let employee = create(&hr, "Employee", json!({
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
    let days = request("2026-12-01", "2026-12-02");
    assert!(call(&other, "POST", "LeaveRequest", days.clone()).is_err());
    let leave = format!("LeaveRequest/{}", create(&staff, "LeaveRequest", days));
    assert!(patch(&staff, &leave, json!({"feedback":"Pretend decision"})).is_err());
    let submit = |path| patch(&staff, path, json!({"status":"Pending"})).unwrap();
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

    let claim = create(&staff, "ExpenseClaim", json!({"employee":employee, "purpose":"Taxi", "category":"Travel", "amount":48, "spent_on":"2026-10-01"}));
    let claim = format!("ExpenseClaim/{claim}");
    assert!(patch(&staff, &claim, json!({"payment_ref":"Fake payment"})).is_err());
    submit(&claim);
    assert!(approve(&other, &claim).is_err());
    approve(&lead, &claim).unwrap();
    assert!(patch(&staff, &claim, json!({"amount":480})).is_err());
    let pay = json!({"status":"Paid","payment_ref":"TX-01"});
    assert!(patch(&lead, &claim, pay.clone()).is_err());
    assert!(patch(&hr, &claim, json!({"status":"Paid"})).is_err());
    assert_eq!(patch(&hr, &claim, pay).unwrap()["paid_by"], "people");
    assert!(patch(&hr, &claim, json!({"amount":49})).is_err());
}
