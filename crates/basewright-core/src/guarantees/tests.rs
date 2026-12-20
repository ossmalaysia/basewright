use super::*;
use crate::{
    changes,
    db::{test_sqlite::Sqlite, Db},
};

fn contract(rule: Value) -> Value {
    json!({
        "app": {"title": "Invoices"},
        "roles": {"ai_agent": {}, "finance": {}, "senior": {"inherits": ["finance"]}},
        "entities": {
            "Invoice": {
                "fields": {
                    "stage": {"type": "enum", "values": ["DRAFT", "VOID"]},
                    "amount": {"type": "number"},
                    "bank": {"type": "text", "write": ["finance"]}
                },
                "access": [
                    {"id": "open_invoices", "roles": ["ai_agent", "finance"], "allow": ["read", "update"]}
                ],
                "lifecycle": {
                    "field": "stage", "initial": "DRAFT", "states": ["DRAFT", "VOID"], "terminal": ["VOID"],
                    "transitions": [{"name": "void", "from": ["DRAFT"], "to": "VOID", "roles": ["finance"]}]
                }
            }
        },
        "guarantees": [{"id": "owner_rule", "says": "Keep the owner's rule.", "never": rule}]
    })
}

fn yaml(contract: &Value) -> String {
    serde_yaml::to_string(contract).unwrap()
}

fn database(live: &Value) -> Db {
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    crate::ensure_tables(&db, live).unwrap();
    changes::ensure(&db).unwrap();
    changes::record_version(&db, &yaml(live), "test", None, "Fixture").unwrap();
    db
}

fn outcome(contract: &Value) -> Status {
    check(contract).remove(0).status
}

fn add_grant(contract: &mut Value, rule: Value) {
    contract["entities"]["Invoice"]["access"].as_array_mut().unwrap().push(rule);
}

#[test]
fn a_new_access_rule_breaks_a_guarantee_before_the_tests() {
    let live = contract(json!({"who": ["ai_agent"], "do": ["delete"], "on": "Invoice"}));
    assert_eq!(outcome(&live), Status::Holds);
    let db = database(&live);
    let mut new = live.clone();
    add_grant(&mut new, json!({"id": "agent_delete", "roles": ["ai_agent"], "allow": ["delete"]}));
    let text = yaml(&new);
    let duplicate_cases = [json!({"name": "same"}), json!({"name": "same"})];
    let error =
        changes::validate_with_tests(&db, &live, &text, Some(&duplicate_cases), true).unwrap_err();
    assert_eq!(error.1, "guarantee_broken");
    assert!(error.2.contains("Keep the owner's rule."));
    assert!(error.2.contains("Invoice access rule `agent_delete`"), "{}", error.2);
    assert_eq!(
        changes::propose(&db, &live, &text, "Grant delete", "admin", "screen").unwrap_err().1,
        "guarantee_broken"
    );
}

#[test]
fn a_where_grant_is_conditional_and_can_be_proposed() {
    let live = contract(json!({"who": ["ai_agent"], "do": ["delete"], "on": "Invoice"}));
    let db = database(&live);
    let mut new = live.clone();
    add_grant(
        &mut new,
        json!({"roles": ["ai_agent"], "allow": ["delete"], "where": "amount == 0"}),
    );
    let Status::Conditional(paths) = outcome(&new) else { panic!("expected a conditional path") };
    assert!(paths.iter().flatten().any(|step| step.contains("amount == 0")));
    let proposal =
        changes::propose(&db, &live, &yaml(&new), "Grant conditional delete", "admin", "screen")
            .unwrap();
    assert_eq!(proposal["report"]["guarantees"][0]["status"], "conditional");
    assert_eq!(proposal["report"]["guarantees_summary"], "0 hold · 1 holds only when · 0 broken");
}

#[test]
fn inheritance_and_combined_roles_are_checked() {
    let mut live = contract(json!({"who": ["senior"], "do": ["delete"], "on": "Invoice"}));
    add_grant(&mut live, json!({"roles": ["finance"], "allow": ["delete"]}));
    assert!(matches!(outcome(&live), Status::Broken(_)));
    let mut mixed = contract(json!({"who": ["ai_agent"], "write": ["Invoice.bank"]}));
    mixed["entities"]["Invoice"]["access"] =
        json!([{"roles": ["ai_agent"], "allow": ["read", "update"]}]);
    let Status::Broken(paths) = outcome(&mixed) else { panic!("the two roles together may edit") };
    assert!(paths.iter().flatten().any(|s| s.contains("ai_agent + finance")));
}

fn split_move_roles() -> Value {
    let mut c = contract(json!({"who": "any", "move": "void", "on": "Invoice"}));
    c["roles"] = json!({"mover": {}, "reader": {}, "writer": {}});
    c["entities"]["Invoice"]["fields"]["bank"].as_object_mut().unwrap().remove("write");
    c["entities"]["Invoice"]["access"] = json!([
        {"roles": ["reader"], "allow": ["read"]},
        {"roles": ["writer"], "allow": ["update"]},
    ]);
    c["entities"]["Invoice"]["lifecycle"]["transitions"][0]["roles"] = json!(["mover"]);
    c
}

fn add_spare_roles(c: &mut Value, count: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            let role = format!("spare_{i}");
            c["roles"][&role] = json!({});
            role
        })
        .collect()
}

#[test]
fn ten_relevant_roles_with_a_three_role_break_are_refused() {
    let started = std::time::Instant::now();
    let mut new = split_move_roles();
    let mut stage_writers = add_spare_roles(&mut new, 7);
    stage_writers.push("writer".into());
    new["entities"]["Invoice"]["fields"]["stage"]["write"] = json!(stage_writers);
    let new = changes::parse_and_check(&yaml(&new)).unwrap();
    let Status::Broken(paths) = outcome(&new) else { panic!("the three roles together may move") };
    assert_eq!(paths[0][0], "mover + reader + writer can make the move void on Invoice");

    let mut live = new.clone();
    live["entities"]["Invoice"]["access"].as_array_mut().unwrap().pop();
    assert_eq!(outcome(&live), Status::Holds);
    let error = changes::validate(&database(&live), &live, &yaml(&new), true).unwrap_err();
    assert_eq!(error.1, "guarantee_broken");
    assert!(error.2.contains("mover + reader + writer can make the move void on Invoice"));
    eprintln!("10-role regression completed in {:?}", started.elapsed());
}

#[test]
fn thirty_declared_roles_with_three_relevant_roles_check_exactly() {
    let mut c = split_move_roles();
    add_spare_roles(&mut c, 27);
    let c = changes::parse_and_check(&yaml(&c)).unwrap();
    assert_eq!(outcome(&c), outcome(&split_move_roles()));
}

#[test]
fn twenty_five_relevant_roles_are_a_contract_error() {
    let mut c = split_move_roles();
    c["entities"]["Invoice"]["fields"]["stage"]["write"] = json!(add_spare_roles(&mut c, 22));
    let error = changes::parse_and_check(&yaml(&c)).unwrap_err().join("\n");
    assert!(error.contains("25 relevant roles; at most 24"), "{error}");
    c.as_object_mut().unwrap().remove("guarantees");
    changes::parse_and_check(&yaml(&c)).unwrap();
}

#[test]
fn sixty_five_guarantees_are_a_contract_error() {
    let mut c = split_move_roles();
    let first = &c["guarantees"][0];
    c["guarantees"] = json!((0..65)
        .map(|i| {
            let mut guarantee = first.clone();
            guarantee["id"] = json!(format!("move_{i}"));
            guarantee
        })
        .collect::<Vec<_>>());
    let error = changes::parse_and_check(&yaml(&c)).unwrap_err().join("\n");
    assert!(error.contains("too many guarantees (65; at most 64)"), "{error}");
}

#[test]
fn the_inspection_budget_counts_guarantees_and_vias() {
    let mut c = split_move_roles();
    c["entities"]["Invoice"]["fields"]["stage"]["write"] = json!(add_spare_roles(&mut c, 21));
    assert!(validate(&c).join("\n").contains("at most 200000 per contract"));
    c["guarantees"][0]["never"]["via"] = json!(["api"]);
    assert!(validate(&c).is_empty());
    let mut second = c["guarantees"][0].clone();
    second["id"] = json!("another_rule");
    c["guarantees"].as_array_mut().unwrap().push(second);
    assert!(validate(&c).join("\n").contains("at most 200000 per contract"));
}

#[test]
fn audience_roles_can_select_an_actor_without_granting_access() {
    let mut c = split_move_roles();
    add_spare_roles(&mut c, 27);
    c["guarantees"][0]["never"]["who"] = json!(["spare_0"]);
    let Status::Broken(paths) = outcome(&c) else { panic!("the selector can be held too") };
    assert!(paths[0][0].contains("mover + reader + spare_0 + writer"));

    c["roles"]["writer"]["inherits"] = json!(["spare_0"]);
    c["guarantees"][0]["never"]["who"] = json!({"any_but": ["spare_0"]});
    assert_eq!(outcome(&c), Status::Holds);
    c["guarantees"][0] = json!({
        "id": "owner_rule", "says": "Keep the owner's rule.",
        "only": {"who": ["spare_0"], "move": "void", "on": "Invoice"}
    });
    assert_eq!(outcome(&c), Status::Holds);
}

#[test]
fn a_move_guard_that_requires_seven_roles_is_conditional() {
    let mut c = split_move_roles();
    let extra = add_spare_roles(&mut c, 27);
    c["entities"]["Invoice"]["lifecycle"]["transitions"][0]["guard"] = json!(extra[..7]
        .iter()
        .map(|r| format!("'{r}' in user.roles"))
        .collect::<Vec<_>>()
        .join(" && "));
    assert!(validate(&c).is_empty());
    let Status::Conditional(paths) = outcome(&c) else { panic!("the union may pass the guard") };
    assert!(paths.iter().flatten().any(|step| step.contains("guard for Invoice.void")));
    assert!(review(&Value::Null, &c).enforce().is_ok());
}

#[test]
fn newly_relevant_roles_do_not_make_standing_breaks_look_new() {
    let live = split_move_roles();
    let mut new = live.clone();
    let stage_roles = add_spare_roles(&mut new, 7);
    new["entities"]["Invoice"]["fields"]["stage"]["write"] =
        json!(stage_roles.into_iter().chain(["writer".into()]).collect::<Vec<_>>());
    let change = review(&live, &new);
    assert!(change.enforce().is_ok());
    assert_eq!(change.already_true.len(), 1);
}

#[test]
fn move_break_displays_one_path_with_the_smallest_role_combination() {
    let mut live = contract(json!({"who": ["ai_agent"], "move": "void", "on": "Invoice"}));
    live["roles"] = json!({"sales": {}, "finance": {}, "ai_agent": {}});
    add_grant(&mut live, json!({"id": "another_read", "roles": ["finance"], "allow": ["read"]}));
    add_grant(&mut live, json!({
        "id": "conditional_read", "roles": ["finance"], "allow": ["read"], "where": "amount == 0"
    }));

    let Status::Broken(paths) = outcome(&live) else { panic!("expected an unconditional move") };
    assert_eq!(paths.len(), 1, "{paths:?}");
    assert_eq!(paths[0][0], "ai_agent + finance can make the move void on Invoice");
    assert_eq!(paths[0].iter().filter(|step| step.ends_with("allows read")).count(), 1);
    assert!(!paths[0].iter().any(|step| step.starts_with("Only when")));

    let (report, _) = review(&live, &live).report();
    assert_eq!(report[0]["paths"], json!(paths));
    assert_eq!(report[0]["more"], 0);

    live["guarantees"][0]["never"]["via"] = json!(["api", "screen"]);
    let error = review(&Value::Null, &live).enforce().unwrap_err();
    assert_eq!(error.1, "guarantee_broken");
    assert!(error.2.contains("ai_agent + finance (via screen, api) can make the move void"));
    assert_eq!(error.2.matches("can make the move void").count(), 1);
}

#[test]
fn reports_and_refusals_count_paths_past_the_preview() {
    let live = contract(json!({"who": ["ai_agent"], "do": ["delete"], "on": "Invoice"}));
    let mut new = live.clone();
    for i in 0..5 {
        add_grant(&mut new, json!({"id": format!("delete_{i}"), "roles": ["ai_agent"], "allow": ["delete"]}));
    }

    let change = review(&live, &new);
    let (report, _) = change.report();
    assert_eq!(report[0]["status"], "broken");
    assert_eq!(report[0]["paths"].as_array().unwrap().len(), 3);
    assert_eq!(report[0]["more"], 2);

    let error = change.enforce().unwrap_err();
    assert_eq!(error.1, "guarantee_broken");
    assert_eq!(error.2.matches("can delete Invoice records").count(), 3);
    assert!(error.2.ends_with("and 2 more ways"));
}

#[test]
fn review_compares_read_alternatives_hidden_from_display() {
    let mut live = contract(json!({"who": ["ai_agent"], "do": ["create", "delete"], "on": "Invoice"}));
    live["entities"]["Invoice"]["access"] = json!([
        {"roles": ["ai_agent"], "allow": ["create", "delete"]},
        {"roles": ["ai_agent"], "allow": ["read"], "where": "amount == 0"},
    ]);
    let mut new = live.clone();
    add_grant(&mut new, json!({"roles": ["ai_agent"], "allow": ["read"], "where": "amount == 1"}));

    assert_eq!(outcome(&live), outcome(&new));
    let error = review(&live, &new).enforce().unwrap_err();
    assert_eq!(error.1, "guarantee_broken");
    assert!(error.2.contains("Only when Invoice read where amount == 1"));
}

#[test]
fn a_via_scoped_move_obeys_its_guard_and_field_write_list() {
    let mut live =
        contract(json!({"who": ["any"], "via": ["mcp"], "move": "void", "on": "Invoice"}));
    live["entities"]["Invoice"]["lifecycle"]["transitions"][0]["guard"] =
        json!("user.via == 'screen'");
    assert_eq!(outcome(&live), Status::Holds);
    live["guarantees"][0]["never"]["via"] = json!(["screen"]);
    assert!(matches!(outcome(&live), Status::Broken(_)));
    live["entities"]["Invoice"]["fields"]["stage"]["write"] = json!([]);
    assert_eq!(outcome(&live), Status::Holds);
}

#[test]
fn a_via_scoped_record_guarantee_ignores_an_access_rule_for_another_surface() {
    let mut live =
        contract(json!({"who": ["any"], "via": ["mcp"], "do": ["delete"], "on": "Invoice"}));
    add_grant(
        &mut live,
        json!({"roles": ["ai_agent"], "allow": ["delete"], "where": "user.via == 'screen'"}),
    );
    assert_eq!(outcome(&live), Status::Holds);
    live["guarantees"][0]["never"]["via"] = json!(["screen"]);
    assert!(matches!(outcome(&live), Status::Conditional(_)));
}

#[test]
fn a_write_list_can_close_every_path_to_a_field() {
    let mut live = contract(json!({"who": {"any_but": ["finance"]}, "write": ["Invoice.bank"]}));
    assert_eq!(outcome(&live), Status::Holds);
    live["entities"]["Invoice"]["fields"]["bank"].as_object_mut().unwrap().remove("write");
    assert!(matches!(outcome(&live), Status::Broken(_)));
}

#[test]
fn see_through_a_lookup_or_rollup_obeys_field_visibility() {
    let mut live = contract(json!({}));
    live["guarantees"][0] = json!({"id": "bank", "says": "Only finance sees the bank.", "only": {"who": ["finance"], "see": "Invoice.bank"}});
    // The agent can read invoices only under the same condition used by the lookup.
    live["entities"]["Invoice"]["access"] = json!([
        {"roles": ["ai_agent"], "allow": ["read"], "where": "amount == 0"},
        {"roles": ["finance"], "allow": ["read"]},
    ]);
    live["entities"]["Summary"] = json!({
        "fields": {"invoice": {"type": "ref", "entity": "Invoice"}},
        "computed": {"bank": {"type": "text", "expr": "invoice.bank"}},
        "access": [{"roles": ["ai_agent"], "allow": ["read"], "where": "invoice.amount == 0"}]
    });
    let Status::Conditional(paths) = outcome(&live) else {
        panic!("the lookup is visible where the record is visible")
    };
    assert!(paths
        .iter()
        .flatten()
        .any(|s| s.contains("Summary.bank shows a value worked out from Invoice.bank")));
    // A rollup on an otherwise unrestricted parent also exposes the source.
    live["entities"]["Invoice"].as_object_mut().unwrap().remove("access");
    live["entities"]["Invoice"]["fields"]["summary"] = json!({"type": "ref", "entity": "Summary"});
    live["entities"]["Summary"].as_object_mut().unwrap().remove("access");
    live["entities"]["Summary"]["computed"]["last_bank"] = json!({
        "type": "text", "rollup": {"entity": "Invoice", "via": "summary", "op": "latest", "field": "bank", "by": "amount"}
    });
    let Status::Broken(paths) = outcome(&live) else { panic!("the lookup and rollup are visible") };
    assert!(paths.iter().flatten().any(|s| s.contains("Summary.bank")));
    assert!(paths.iter().flatten().any(|s| s.contains("Summary.last_bank")));
    live["entities"]["Invoice"]["fields"]["bank"]["read"] = json!(["finance"]);
    assert_eq!(outcome(&live), Status::Holds);
}

#[test]
fn removing_or_editing_a_guarantee_leads_the_impact() {
    let live = contract(json!({"who": ["ai_agent"], "do": ["delete"], "on": "Invoice"}));
    let db = database(&live);
    let mut new = live.clone();
    new["guarantees"] = json!([]);
    add_grant(&mut new, json!({"roles": ["ai_agent"], "allow": ["delete"]}));
    let accepted =
        changes::propose(&db, &live, &yaml(&new), "Remove the rule", "admin", "screen").unwrap();
    assert_eq!(accepted["report"]["impact"][0], "Removes guarantee: Keep the owner's rule.");
    let mut edited = live.clone();
    edited["guarantees"][0]["says"] = json!("Agents cannot delete invoices.");
    let accepted =
        changes::propose(&db, &live, &yaml(&edited), "Clarify the rule", "admin", "screen")
            .unwrap();
    assert_eq!(
        accepted["report"]["impact"][0],
        "Changes guarantee: Keep the owner's rule. → Agents cannot delete invoices."
    );
}

#[test]
fn a_new_false_guarantee_is_refused() {
    let mut new = contract(json!({"who": ["finance"], "do": ["delete"], "on": "Invoice"}));
    add_grant(&mut new, json!({"roles": ["finance"], "allow": ["delete"]}));
    let mut live = new.clone();
    live.as_object_mut().unwrap().remove("guarantees");
    let db = database(&live);
    assert_eq!(changes::validate(&db, &live, &yaml(&new), true).unwrap_err().1, "guarantee_broken");
}

#[test]
fn rest_and_mcp_refuse_the_same_guarantee() {
    let live = contract(json!({"who": ["ai_agent"], "do": ["delete"], "on": "Invoice"}));
    let db = database(&live);
    let mut new = live.clone();
    add_grant(&mut new, json!({"roles": ["ai_agent"], "allow": ["delete"]}));
    let mut app = crate::App {
        db,
        contract: live,
        contract_path: String::new(),
        files: None,
        throttle: crate::users::Throttle::default(),
    };
    let owner = crate::auth::dev_actor();
    let request = json!({"contract": yaml(&new), "summary": "Give agents deletion access"});
    for path in ["/api/v1/changes/validate", "/api/v1/changes"] {
        let refusal =
            crate::route(&mut app, &owner, "POST", path, &request.to_string()).unwrap_err();
        assert_eq!(refusal.1, "guarantee_broken");
    }
    for tool in ["validate_change", "propose_change"] {
        let reply = crate::mcp::handle(
            &mut app,
            &owner,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": tool, "arguments": request},
            }),
        )
        .unwrap();
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(
            reply["result"]["content"][0]["text"].as_str().unwrap().contains("guarantee_broken"),
            "{reply}"
        );
    }
    let unchanged = json!({"contract": yaml(&app.contract)}).to_string();
    let (_, report) =
        crate::route(&mut app, &owner, "POST", "/api/v1/changes/validate", &unchanged).unwrap();
    assert!(report["access_diff"].is_array());
}

#[test]
fn known_breaks_are_reported_and_only_worsening_is_refused() {
    let live = contract(json!({"who": ["ai_agent"], "do": ["read", "delete"], "on": "Invoice"}));
    let db = database(&live);
    let mut unrelated = live.clone();
    unrelated["app"]["title"] = json!("New title");
    unrelated["roles"]["unused"] = json!({});
    let report = changes::validate(&db, &live, &yaml(&unrelated), true).unwrap();
    assert!(report["already_true"][0].as_str().unwrap().contains("Broken guarantee"));
    add_grant(
        &mut unrelated,
        json!({"roles": ["ai_agent"], "allow": ["delete"], "where": "amount == 0"}),
    );
    assert_eq!(
        changes::validate(&db, &live, &yaml(&unrelated), true).unwrap_err().1,
        "guarantee_broken"
    );
}

#[test]
fn approval_also_checks_guarantees_against_the_live_contract() {
    let live = contract(json!({"who": ["ai_agent"], "do": ["read"], "on": "Invoice"}));
    let db = database(&live);
    let mut new = live.clone();
    new["app"]["title"] = json!("Renamed");
    let proposed = changes::propose(&db, &live, &yaml(&new), "Rename", "admin", "screen").unwrap();
    let file = std::env::temp_dir().join(format!("basewright-guarantee-{}.yaml", crate::new_id()));
    changes::approve(&db, file.to_str().unwrap(), proposed["id"].as_str().unwrap(), "admin")
        .unwrap();
    std::fs::remove_file(file).unwrap();
    assert_eq!(changes::current_version(&db), 2);
}

#[test]
fn bad_ids_and_references_are_contract_errors() {
    for (rule, expected) in [
        (json!({"who": ["missing"], "do": ["read"], "on": "Invoice"}), "unknown role `missing`"),
        (json!({"who": ["any"], "write": ["Invoice.missing"]}), "unknown field `Invoice.missing`"),
        (json!({"who": ["any"], "move": "missing", "on": "Invoice"}), "unknown move `missing`"),
        (json!({"who": ["any"], "do": ["delete"], "on": "Missing"}), "unknown entity `Missing`"),
    ] {
        let errors = changes::parse_and_check(&yaml(&contract(rule))).unwrap_err();
        assert!(errors.iter().any(|e| e.contains(expected)), "{errors:?}");
    }
    let mut missing_says = contract(json!({"who": ["any"], "write": ["Invoice.bank"]}));
    let mut duplicate = missing_says["guarantees"][0].clone();
    duplicate.as_object_mut().unwrap().remove("says");
    missing_says["guarantees"].as_array_mut().unwrap().push(duplicate);
    let errors = changes::parse_and_check(&yaml(&missing_says)).unwrap_err().join("\n");
    assert!(
        errors.contains("duplicate id") && errors.contains("says must be non-empty"),
        "{errors}"
    );
}

#[test]
fn access_diff_orders_and_marks_gains_and_losses() {
    let mut live = contract(json!({"who": ["ai_agent"], "move": "void", "on": "Invoice"}));
    live["entities"]["Invoice"]["lifecycle"]["transitions"][0]["guard"] =
        json!("user.via == 'mcp'");
    let mut new = live.clone();
    new["entities"]["Invoice"]["lifecycle"]["transitions"][0]["roles"] =
        json!(["finance", "ai_agent"]);
    new["entities"]["Invoice"]["fields"]["bank"]["read"] = json!(["finance"]);
    let diff = access_diff(&live, &new);
    assert!(diff[0].starts_with("ai_agent (via mcp) can now"));
    assert!(
        diff.iter().any(|line| line == "ai_agent (via mcp) can now make the move void on Invoice"),
        "{diff:?}"
    );
    assert!(diff.iter().any(|line| line == "ai_agent can no longer see Invoice.bank"), "{diff:?}");
    let db = database(&live);
    let report = changes::report(&db, &live, &new);
    assert_eq!(report["access_diff"][0], json!({"text": diff[0], "widens": true}));
    assert!(report["access_diff"].as_array().unwrap().iter().any(|line| line["widens"] == false));
}

#[test]
fn access_diff_skips_either_contract_over_the_check_budget() {
    let roles: serde_json::Map<String, Value> =
        (0..320).map(|i| (format!("role_{i}"), json!({}))).collect();
    let fields: serde_json::Map<String, Value> =
        (0..100).map(|i| (format!("field_{i}"), json!({"type": "text"}))).collect();
    let small = json!({"roles": {"staff": {}}, "entities": {"Invoice": {}}});
    let large = json!({
        "roles": roles,
        "entities": {
            "Invoice": {
                "fields": fields,
                "computed": {"total": {}},
                "lifecycle": {"transitions": [{"name": "finish"}, {"to": "DRAFT"}]}
            },
            "Audit": {}
        }
    });

    for (old, new) in [(&small, &large), (&large, &small)] {
        let changes = access_changes(old, new);
        assert_eq!(changes.len(), 1);
        assert!(changes[0].widens);
        assert_eq!(
            changes[0].text,
            "Access changes not listed: this contract is too large to compare role by role \
             (202560 checks; at most 200000). Use check_access to review roles."
        );
    }
}

#[test]
fn non_admin_merge_access_counts_as_update_and_delete() {
    let mut live = contract(json!({"who": ["ai_agent"], "do": ["delete"], "on": "Invoice"}));
    live["entities"]["Invoice"]["merge"] = json!({"roles": ["ai_agent"]});
    let Status::Broken(paths) = outcome(&live) else {
        panic!("a merge could delete the dropped invoice")
    };
    assert!(paths.iter().flatten().any(|step| step.contains("merge roles")));
}

#[test]
fn templates_validate_and_crm_guarantees_hold() {
    for template in crate::template_ids() {
        let c = changes::parse_and_check(&crate::template_text(&template).unwrap())
            .unwrap_or_else(|errors| panic!("{template}: {errors:?}"));
        if template == "crm" {
            assert_eq!(check(&c).len(), 1);
            assert_eq!(outcome(&c), Status::Holds);
        }
    }
}
