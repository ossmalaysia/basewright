use crate::documents_tests::workspace;
use basewright_core::changes::parse_and_check;
use serde_json::{json, Value};

const CONTRACT: &str = r#"
app: { name: Orders }
entities:
  Order:
    fields:
      company: { type: ref, entity: Company }
      person: { type: ref, entity: Person, filter_by: { company: company, active: active } }
      open: { type: bool }
      priority: { type: number }
    computed:
      active: { type: bool, expr: open }
  Person:
    fields:
      name: { type: text }
      company: { type: ref, entity: Company }
      active: { type: bool }
      priority: { type: number }
      stage: { type: enum, values: [OPEN, CLOSED] }
      attachment: { type: file }
      labels: { type: text }
    computed:
      display_name: { type: text, expr: name }
  Company:
    fields:
      name: { type: text }
"#;

fn with_filters(mut contract: Value, option: Value) -> String {
    contract["entities"]["Order"]["fields"]["person"]["filter_by"] = option;
    serde_yaml::to_string(&contract).unwrap()
}

#[test]
fn ref_filter_accepts_constants_and_mixed_pairs() {
    let contract = parse_and_check(CONTRACT).unwrap();
    for option in [
        json!({"active": true}),
        json!({"active": {"value": true}}),
        json!({"priority": 2.5}),
        json!({"stage": {"value": "OPEN"}}),
        json!({"company": "company", "active": true, "stage": {"value": "OPEN"}}),
    ] {
        let checked = parse_and_check(&with_filters(contract.clone(), option.clone())).unwrap();
        assert_eq!(checked["entities"]["Order"]["fields"]["person"]["filter_by"], option);
    }
}

#[test]
fn ref_filter_validates_contract_pairs() {
    let contract = parse_and_check(CONTRACT).unwrap();
    for (option, expected) in [
        (json!({"unknown": "company"}), "target `Person.unknown`"),
        (json!({"company": "unknown"}), "source `unknown` is not a field of Order"),
        (json!({"company": "open"}), "`Person.company` and `Order.open` must have the same field type"),
        (json!({"company": "person"}), "`Person.company` and `Order.person` must have the same field type"),
        (json!({"display_name": "open"}), "target `Person.display_name` must be a stored field"),
        (json!({"attachment": "open"}), "target `Person.attachment` must be a stored field that supports exact-match filters"),
        (json!({"labels": "open"}), "target `Person.labels` must be a stored field that supports exact-match filters"),
        (json!({"company": true}), "constant for `Person.company` is not allowed on a ref field"),
        (json!({"active": 1}), "constant for `Person.active` must be a boolean"),
        (json!({"stage": {"value": "PENDING"}}), "must be one of the target enum's values"),
        (json!({"stage": "OPEN"}), "source `OPEN` is not a field of Order"),
        (json!({"active": null}), "constant for `Person.active` cannot be null"),
        (json!({"active": {"value": null}}), "constant for `Person.active` cannot be null"),
        (json!({"active": {"is": true}}), "must use an object with exactly one `value` key"),
        (json!({"active": {"value": true, "other": false}}), "must use an object with exactly one `value` key"),
        (json!({"active": {"value": [true]}}), "holding a string, boolean, or number"),
        (json!({}), "use a nonempty map"),
        (json!("company"), "use a nonempty map"),
    ] {
        let errors = parse_and_check(&with_filters(contract.clone(), option)).unwrap_err();
        assert!(errors.iter().any(|e| e.starts_with("Order.person.filter_by:") && e.contains(expected)), "{errors:?}");
    }
    let mut bad = contract;
    bad["entities"]["Order"]["fields"]["open"]["filter_by"] = json!({"active": "active"});
    let errors = parse_and_check(&serde_yaml::to_string(&bad).unwrap()).unwrap_err();
    assert!(errors.iter().any(|e| e == "Order.open.filter_by: only allowed on stored ref fields"), "{errors:?}");
}

#[test]
fn ref_filter_appears_in_meta_describe_app_and_openapi() {
    let option = json!({"company": "company", "active": true, "priority": {"value": 2.5}, "stage": {"value": "OPEN"}});
    let contract = with_filters(parse_and_check(CONTRACT).unwrap(), option.clone());
    let mut t = workspace(&contract);
    let key = t.admin.clone();
    let (code, meta) = t.json(&key, "GET", "/api/v1/meta", Value::Null);
    assert_eq!(code, 200);
    assert_eq!(meta["entities"]["Order"]["fields"]["person"]["filter_by"], option);
    let (code, response) = t.json(&key, "POST", "/mcp", json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "describe_app", "arguments": {}}
    }));
    assert_eq!(code, 200);
    let described: Value = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(described["entities"]["Order"]["fields"]["person"]["filter_by"], option);
    let (code, api) = t.json(&key, "GET", "/api/v1/openapi.json", Value::Null);
    assert_eq!(code, 200);
    assert_eq!(api["components"]["schemas"]["OrderInput"]["properties"]["person"]["x-filter-by"], option);
}

#[test]
fn ref_filter_uses_list_filters_and_does_not_restrict_writes() {
    let mut t = workspace(CONTRACT);
    let key = t.admin.clone();
    let mut create = |entity, data| {
        let (code, record) = t.json(&key, "POST", &format!("/api/v1/records/{entity}"), data);
        assert_eq!(code, 201, "{record}");
        record["id"].clone()
    };
    let north = create("Company", json!({"name": "North"}));
    let south = create("Company", json!({"name": "South"}));
    let ava = create("Person", json!({"name": "Ava", "company": north, "active": false, "priority": 1.0}));
    let ben = create("Person", json!({"name": "Ben", "company": south, "active": false, "priority": 1}));
    let aaron = create("Person", json!({"name": "Aaron", "company": north, "active": true, "priority": 1}));
    create("Order", json!({"company": north, "person": ben, "open": true}));
    let path = format!("/api/v1/records/Person?company={}&active=false&priority=1&q=av&labels=1&fields=id", north.as_str().unwrap());
    let (code, list) = t.json(&key, "GET", &path, Value::Null);
    assert_eq!(code, 200, "{list}");
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["id"], ava);

    let (code, list) = t.json(&key, "GET", "/api/v1/records/Person?active=true", Value::Null);
    assert_eq!(code, 200, "{list}");
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["id"], aaron);
}
