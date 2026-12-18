use super::{connector_of, result_fact, text, to_fields, STATES};
use crate::{access, automations, connectors, documents, parts};
use serde_json::{Map, Value};

pub(super) fn moves(edef: &Value) -> impl Iterator<Item = &Value> {
    edef.pointer("/lifecycle/transitions").and_then(Value::as_array).into_iter().flatten()
}

pub(super) fn from(mv: &Value, state: &str) -> bool {
    mv.get("from").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v.as_str() == Some(state)))
}

pub(super) fn allows_connector(mv: &Value) -> bool {
    mv.get("roles").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v == "connector"))
}

pub(super) fn on_move(edef: &Value) -> Option<&Value> {
    let on = edef.pointer("/send/on")?.as_str()?;
    moves(edef).find(|m| m["name"] == on)
}

pub(super) fn parent_refs<'a>(edef: &Value, parent: &'a str) -> impl Iterator<Item = String> + 'a {
    parts::part_refs(edef).into_iter().filter(move |(_, e)| e == parent).map(|(f, _)| f)
}

fn system_only(roles: &Value) -> bool {
    matches!(roles.as_array().map(Vec::as_slice), Some([role]) if role == "system")
}

fn moves_write_field(entities: &Map<String, Value>, entity: &str, field: &str) -> bool {
    // Automation move steps use these same lifecycle transitions.
    entities.iter().any(|(source, edef)| {
        moves(edef).any(|mv| {
            (source == entity && mv["set"].get(field).is_some())
                || mv["creates"].as_array().into_iter().flatten().any(|create| {
                    create["entity"] == entity && create["data"].get(field).is_some()
                })
        })
    })
}

fn steps_set_field(
    entities: &Map<String, Value>,
    steps: &Value,
    source: &str,
    entity: &str,
    field: &str,
) -> bool {
    steps.as_array().into_iter().flatten().any(|step| {
        let update = &step["update"];
        if update["set"].get(field).is_some() {
            let targets_entity = match update.get("record") {
                None => source == entity,
                Some(record) => entities.get(source).is_some_and(|def| {
                    parent_refs(def, entity).any(|link| record == link.as_str())
                }),
            };
            if targets_entity {
                return true;
            }
        }
        let create = &step["create"];
        let each = &step["for_each"];
        (create["entity"] == entity && create["data"].get(field).is_some())
            || each["entity"].as_str().is_some_and(|source| {
                steps_set_field(entities, &each["do"], source, entity, field)
            })
    })
}

pub(crate) fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    let Some(entities) = contract["entities"].as_object() else { return errs };
    let other_roles: Vec<String> = contract["roles"].as_object().into_iter()
        .flat_map(|roles| roles.keys()).filter(|role| role.as_str() != "system").cloned().collect();
    let system_inherited = access::effective(contract, &other_roles).contains("system");
    for (ent, edef) in entities {
        let Some(send) = edef.get("send") else {
            for (field, _) in to_fields(edef) {
                errs.push(format!("{}.{}.to: {} has no `send`", ent, field, ent));
            }
            continue;
        };
        let spot = format!("{}.send", ent);
        let Some(name) = connector_of(edef) else {
            errs.push(format!("{}: must be a map naming its connector", spot));
            continue;
        };
        let Some(connector) = connectors::find(name) else {
            errs.push(format!("{}.connector: `{}` is not a connector this build has", spot, name));
            continue;
        };
        if !connector.can_send() {
            errs.push(format!("{}.connector: `{}` cannot send", spot, name));
            continue;
        }
        match send.get("for") {
            Some(Value::String(field)) => {
                let system_only_user = !system_inherited && edef["fields"].get(field).is_some_and(|def| {
                    def["type"] == "user" && system_only(&def["write"])
                        && def.get("default").is_none()
                        && def.get("fill_from").is_none()
                        && def.get("from").is_none()
                }) && edef["lifecycle"]["field"] != field.as_str()
                && ["keep", "drop"].iter().all(|side| edef["merge"][side]["set"].get(field).is_none())
                && !moves_write_field(entities, ent, field)
                && !automations::all(contract).into_iter().any(|(_, automation)| {
                    steps_set_field(entities, &automation["do"], automations::entity_of(automation), ent, field)
                });
                if !system_only_user {
                    errs.push(format!("{spot}.for: {field} must be a user field only the system can write"));
                }
            }
            Some(_) => errs.push(format!("{spot}.for: must name a user field only the system can write")),
            None => {}
        }
        let on = on_move(edef);
        if on.is_none() {
            errs.push(format!("{}.on: `{}` is not a move of {}", spot, text(send, "on"), ent));
        }
        let field = text(&edef["lifecycle"], "field");
        let states = edef["lifecycle"]["states"].as_array().or_else(|| edef["fields"][field]["values"].as_array());
        let results = &send["results"];
        let mut used = Vec::new();
        for key in STATES {
            let target = text(results, key);
            if !states.is_some_and(|a| a.iter().any(|v| v == target)) {
                errs.push(format!("{}.results.{}: `{}` is not a state of {}", spot, key, target, ent));
                continue;
            }
            if used.contains(&target) {
                errs.push(format!("{}.results.{}: each result needs a different state", spot, key));
            }
            used.push(target);
            if let Some(on) = on {
                let sending = text(on, "to");
                if sending == target {
                    errs.push(format!("{}.results.{}: the result must leave {}", spot, key, sending));
                    continue;
                }
                let result = moves(edef).find(|m| from(m, sending) && m["to"] == target);
                match result {
                    None => errs.push(format!("{}.results.{}: {} has no move from {} to {}", spot, key, ent, sending, target)),
                    Some(m) if !allows_connector(m) => errs.push(format!("{}.results.{}: the move from {} to {} must allow the `connector` role", spot, key, sending, target)),
                    _ => {}
                }
            }
        }
        let unknown = text(results, "unknown");
        for (key, reason) in [
            ("sent", "a send found in Sent Items can be recorded"),
            ("failed", "a send that did not leave can be recorded"),
        ] {
            let target = text(results, key);
            if unknown != target && used.contains(&unknown) && used.contains(&target)
                && !moves(edef).find(|m| from(m, unknown) && m["to"] == target).is_some_and(allows_connector)
            {
                errs.push(format!("{}.results: {} needs a move to {} that allows the `connector` role, so {}", spot, unknown, target, reason));
            }
        }
        let recipients = &send["recipients"];
        let lines = text(recipients, "entity");
        if let Some(ldef) = entities.get(lines).filter(|d| parent_refs(d, ent).next().is_some()) {
            let address = text(recipients, "address");
            let kind = text(recipients, "kind");
            if ldef["fields"][address]["type"] != "email" {
                errs.push(format!("{}.recipients.address: {} needs an email field named `{}`", spot, lines, address));
            }
            let field = &ldef["fields"][kind];
            if field["type"] != "enum" || !field["values"].as_array().is_some_and(|a| a.contains(&Value::from("TO")) && a.contains(&Value::from("CC"))) {
                errs.push(format!("{}.recipients.kind: {} needs an enum field named `{}` with TO and CC values", spot, lines, kind));
            }
        } else {
            errs.push(format!("{}.recipients.entity: `{}` must be a part of {} (`part_of`)", spot, lines, ent));
        }
        for option in ["to_fields", "cc_fields"] {
            let Some(list) = send.get(option) else { continue };
            if let Some(fields) = list.as_array() {
                for field in fields {
                    let name = field.as_str().unwrap_or("");
                    let def = edef["fields"].get(name).or_else(|| edef["computed"].get(name));
                    if !def.is_some_and(|d| d["type"] == "email") {
                        errs.push(format!("{}.{}: `{}` is not an email field of {}", spot, option, name, ent));
                    }
                }
            } else {
                errs.push(format!("{}.{}: must be a list of email fields", spot, option));
            }
        }
        let inputs = to_fields(edef);
        for required in ["from", "subject", "text"] {
            if !inputs.iter().any(|(_, d)| d["to"] == required) {
                errs.push(format!("{}: needs a field with `to: {}`", spot, required));
            }
        }
        for (name, field) in inputs {
            let at = format!("{}.{}.to", ent, name);
            let to = text(field, "to");
            let Some(fact) = connector.send_facts().iter().find(|f| f.name == to) else {
                errs.push(format!("{}: `{}` is not a send fact of `{}`", at, to, connector.name()));
                continue;
            };
            let expected = fact.kind.field_types()[0];
            if field["type"] != expected {
                let article = if expected == "email" { "an" } else { "a" };
                errs.push(format!("{}: fact `{}` needs {} `{}` field", at, to, article, expected));
            } else if to == "attachments" && field["multiple"] != true {
                errs.push(format!("{}: fact `attachments` needs `multiple: true`", at));
            } else if to == "reply_to" && !connectors::source_of(entities.get(text(field, "entity")).unwrap_or(&Value::Null)).and_then(connectors::find).is_some_and(|c| c.is_mail()) {
                errs.push(format!("{}: `reply_to` must refer to an entity filled by a mail connector", at));
            } else if to == "attach_document" && documents::defs(entities.get(text(field, "entity")).unwrap_or(&Value::Null)).is_empty() {
                errs.push(format!("{}: `attach_document` must refer to an entity with a document", at));
            }
        }
        for (name, _) in edef["computed"].as_object().into_iter().flatten().filter(|(_, d)| d.get("from").is_some()) {
            errs.push(format!("{}.{}.from: a send result needs a stored field", ent, name));
        }
        for (name, field) in edef["fields"].as_object().into_iter().flatten().filter(|(_, d)| d.get("from").is_some()) {
            let from = text(field, "from");
            let at = format!("{}.{}.from", ent, name);
            match result_fact(edef, from) {
                Some(fact) if field["type"] != fact.kind.field_types()[0] => errs.push(format!("{}: fact `{}` needs a `{}` field", at, from, fact.kind.field_types()[0])),
                Some(_) if field["required"] == true && edef.get("source").is_none() => errs.push(format!("{}: a send result field must be optional", at)),
                None if edef.get("source").is_none() => errs.push(format!("{}: `{}` is not a send result fact of `{}`", at, from, connector.name())),
                _ => {}
            }
        }
    }
    errs
}

#[cfg(test)]
mod tests {
    use crate::changes::parse_and_check;

    const CONTRACT: &str = r#"
app: { title: Email sends }
roles:
  system: { title: System }
  staff: { title: Staff }
entities:
  OutgoingMail:
    send:
      connector: microsoft365.mail
      for: owner
      on: send
      results: { sent: Sent, failed: Failed, unknown: Unknown }
      recipients: { entity: Recipient, address: email, kind: kind }
    fields:
      stage: { type: enum, values: [Draft, Sending, Sent, Failed, Unknown] }
      owner: { type: user, write: [system] }
      mailbox: { type: email, to: from }
      subject: { type: text, to: subject }
      body: { type: text, to: text }
    lifecycle:
      field: stage
      initial: Draft
      transitions:
        - { name: send, from: [Draft], to: Sending }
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
      owner: { type: text }
"#;
    const FOR_ERROR: &str = "OutgoingMail.send.for: owner must be a user field only the system can write";

    fn with_transition_set(roles: &str, value: &str) -> String {
        CONTRACT.replace("to: Sending }", &format!("to: Sending, roles: [{roles}], set: {{ owner: {value} }} }}"))
    }

    #[test]
    fn send_for_refuses_transitive_system_inheritance() {
        let yaml = CONTRACT.replace(
            "staff: { title: Staff }",
            "staff: { title: Staff, inherits: [middle] }\n  middle: { title: Middle, inherits: [system] }",
        );
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_creation_defaults() {
        for value in ["current_user", "test-user", "null"] {
            let yaml = CONTRACT.replace("write: [system]", &format!("write: [system], default: {value}"));
            assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR], "{value}");
        }
    }

    #[test]
    fn send_for_refuses_a_connector_source_mapping() {
        let yaml = CONTRACT.replace("    send:", "    source: { connector: microsoft365.mail }\n    send:")
            .replace("write: [system]", "write: [system], from: from_name");
        let errors = parse_and_check(&yaml).unwrap_err();
        assert!(errors.iter().any(|error| error == FOR_ERROR), "{errors:?}");
    }

    #[test]
    fn send_for_refuses_a_connector_result_mapping() {
        let yaml = CONTRACT.replace("write: [system]", "write: [system], from: internet_message_id");
        let errors = parse_and_check(&yaml).unwrap_err();
        assert!(errors.iter().any(|error| error == FOR_ERROR), "{errors:?}");
    }

    #[test]
    fn send_for_refuses_the_lifecycle_field() {
        let yaml = CONTRACT.replace("field: stage", "field: owner\n      states: [Draft, Sending, Sent, Failed, Unknown]");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_merge_keep_sets() {
        let yaml = CONTRACT.replace("    send:", r#"    merge: { roles: [system], keep: { set: { owner: "drop.owner" } }, drop: delete }
    send:"#);
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_merge_drop_sets() {
        let yaml = CONTRACT.replace("    send:", r#"    merge: { roles: [system], drop: { set: { owner: "keep.owner" } } }
    send:"#);
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_accepts_merges_that_set_other_fields() {
        let yaml = CONTRACT.replace("    send:", r#"    merge: { roles: [staff], keep: { set: { subject: "drop.subject" } }, drop: delete }
    send:"#);
        parse_and_check(&yaml).unwrap();
    }

    #[test]
    fn send_for_refuses_a_transition_set_by_staff() {
        let yaml = with_transition_set("staff", "current_owner");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_a_system_only_transition_set() {
        let yaml = with_transition_set("system", "current_owner");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_a_system_only_transition_copy() {
        let yaml = with_transition_set("system", "requested_owner").replace(
            "      owner: { type: user, write: [system] }",
            "      owner: { type: user, write: [system] }\n      requested_owner: { type: user, write: [staff] }",
        );
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_current_user_even_on_a_system_only_transition() {
        let yaml = with_transition_set("system", "current_user");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_transition_sets_triggered_by_a_connector_source() {
        let yaml = with_transition_set("system", "null")
            .replace("    send:", "    source: { connector: microsoft365.mail }\n    send:")
            .replace("stage: { type: enum, values:", "stage: { type: text, from: subject, values:");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_transition_sets_triggered_by_a_connector_result() {
        let yaml = CONTRACT.replace("stage: { type: enum, values:", "stage: { type: text, from: internet_message_id, values:")
            .replace("        - { name: sent,", "        - { name: assign, from: [Sending], to: Assigned, roles: [system], set: { owner: null } }\n        - { name: sent,");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    fn with_transition_create(roles: &str) -> String {
        format!(r#"{CONTRACT}
  Dispatch:
    fields:
      stage: {{ type: enum, values: [Draft, Done] }}
    lifecycle:
      field: stage
      initial: Draft
      transitions:
        - name: dispatch
          from: [Draft]
          to: Done
          roles: [{roles}]
          creates:
            - entity: OutgoingMail
              data: {{ owner: "'test-user'" }}
"#)
    }

    #[test]
    fn send_for_refuses_a_transition_create_by_staff() {
        assert_eq!(parse_and_check(&with_transition_create("staff")).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_a_system_only_transition_create() {
        assert_eq!(parse_and_check(&with_transition_create("system")).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_transition_creates_triggered_by_a_connector_source() {
        let yaml = with_transition_create("system")
            .replace("  Dispatch:\n", "  Dispatch:\n    source: { connector: microsoft365.mail }\n")
            .replace("stage: { type: enum, values: [Draft, Done] }", "stage: { type: text, from: subject }");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_fill_from() {
        let yaml = CONTRACT.replace("write: [system]", "write: [system], fill_from: wording.owner");
        let errors = parse_and_check(&yaml).unwrap_err();
        assert!(errors.iter().any(|error| error == FOR_ERROR), "{errors:?}");
    }

    fn with_automation(contract: &str, source: &str, action: &str) -> String {
        format!(
            "{contract}\nautomations:\n  assign:\n    run_as: system\n    when: {{ entity: {source}, created: true }}\n    do:\n      - {action}\n"
        )
    }

    #[test]
    fn send_for_refuses_an_automation_move_that_writes_the_field() {
        parse_and_check(&with_automation(CONTRACT, "OutgoingMail", "move: send")).unwrap();

        let contract = with_transition_set("system", "null");
        let yaml = with_automation(&contract, "OutgoingMail", "move: send");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);

        let contract = with_transition_create("system");
        let yaml = with_automation(&contract, "Dispatch", "move: dispatch");
        assert_eq!(parse_and_check(&yaml).unwrap_err(), [FOR_ERROR]);
    }

    #[test]
    fn send_for_refuses_automation_writes_to_the_field() {
        for (source, action) in [
            ("OutgoingMail", r#"update: { set: { owner: "null" } }"#),
            ("Recipient", r#"update: { record: mail, set: { owner: "null" } }"#),
            ("Recipient", r#"create: { entity: OutgoingMail, data: { owner: "null" } }"#),
            ("OutgoingMail", r#"for_each: { entity: OutgoingMail, same: [stage], do: [{ update: { set: { owner: "null" } } }] }"#),
        ] {
            let errors = parse_and_check(&with_automation(CONTRACT, source, action)).unwrap_err();
            assert!(errors.iter().any(|error| error == FOR_ERROR), "{action}: {errors:?}");
        }
    }

    #[test]
    fn send_for_accepts_automation_writes_to_a_same_named_field_on_another_entity() {
        let yaml = with_automation(CONTRACT, "Recipient", r#"update: { set: { owner: "null" } }"#);
        parse_and_check(&yaml).unwrap();
    }
}
