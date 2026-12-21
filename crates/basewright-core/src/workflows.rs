//! Read-only lifecycle and automation structure from a contract.
use crate::{automations, lookups};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

fn object(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text],
        _ => array(value).filter_map(Value::as_str).collect(),
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn title(definition: &Value, name: &str) -> String {
    if let Some(title) = text(&definition["title"]) {
        return title.to_owned();
    }
    let words = name.split(['_', '-']).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    let words = if words.chars().any(char::is_lowercase) { words } else { words.to_lowercase() };
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => words,
    }
}

fn normalise_move(transition: &Value, automations: &[&Value]) -> Option<Value> {
    let to = text(&transition["to"])?;
    let name = text(&transition["name"]).unwrap_or(to);
    let approval = match &transition["approval"] {
        Value::Bool(true) => json!({}),
        object @ Value::Object(_) => object.clone(),
        _ => Value::Null,
    };
    let fires = automations.iter().filter(|automation| {
        let trigger = &automation["trigger"];
        trigger["kind"] == "move" && (trigger["name"] == name || trigger["to"] == to)
    }).collect::<Vec<_>>();
    Some(json!({
        "name": name, "title": title(transition, name), "from": strings(&transition["from"]), "to": to,
        "roles": strings(&transition["roles"]), "guard": transition["guard"], "message": transition["message"],
        "approval": approval, "inputs": strings(&transition["inputs"]),
        "set": object(&transition["set"]).map(|(field, _)| field).collect::<Vec<_>>(),
        "creates": array(&transition["creates"]).filter_map(|create| text(&create["entity"])).collect::<Vec<_>>(),
        "description": transition["description"], "automations": fires,
    }))
}

fn step_effect(step: &Value, entity: &str, entities: &Value) -> Option<Value> {
    let target = |record: Option<&str>| match record {
        Some(path) => path.split('.').try_fold(entity, |source, field| lookups::ref_target(&entities[source], field)),
        None => Some(entity),
    };
    let mut effect = if let Some(loop_step) = step.get("for_each") {
        let child = text(&loop_step["entity"])?;
        json!({"kind": "for_each", "entity": child, "via": loop_step["via"], "from": loop_step["from"],
            "same": loop_step["same"], "where": loop_step["where"], "steps": step_effects(&loop_step["do"], child, entities)})
    } else if step["notify"].is_object() {
        json!({"kind": "notify"})
    } else if let Some(w) = step.get("webhook") {
        json!({"kind": "webhook", "to": w.get("to").unwrap_or(w)})
    } else if let Some(create) = step.get("create") {
        json!({"kind": "create", "entity": text(&create["entity"])?})
    } else if let Some(name) = text(&step["move"]) {
        let record = text(&step["record"]);
        json!({"kind": "move", "name": name, "record": record, "entity": target(record)?})
    } else if let Some(update) = step.get("update").filter(|update| update.is_object()) {
        let record = text(&update["record"]);
        json!({"kind": "update", "record": record, "entity": target(record)?})
    } else {
        return None;
    };
    if let Some(condition) = step.get("if") {
        effect["if"] = condition.clone();
    }
    Some(effect)
}

fn step_effects(steps: &Value, entity: &str, entities: &Value) -> Vec<Value> {
    array(steps).filter_map(|step| step_effect(step, entity, entities)).collect()
}

fn normalise_automation(name: &str, definition: &Value, entities: &Value) -> Option<Value> {
    use automations::Trigger;
    let (entity, trigger) = if let Some(every) = text(&definition["every"]) {
        let selection = &definition["for"];
        (text(&selection["entity"])?, json!({"kind": "schedule", "every": every, "where": selection["where"]}))
    } else {
        let when = &definition["when"];
        let trigger = if let Some(date) = automations::clock::date_trigger(definition) {
            let mut trigger = json!({"kind": "date", "field": date.field});
            for key in ["before", "after"] {
                if let Some(value) = text(&when[key]) {
                    trigger[key] = json!(value);
                }
            }
            trigger
        } else if let Some(field) = text(&when["changed"]) {
            json!({"kind": "change", "fields": [field]})
        } else {
            match automations::trigger(definition)? {
                Trigger::Created => json!({"kind": "create"}),
                Trigger::Changed(Some(fields)) => json!({"kind": "change", "fields": fields}),
                Trigger::Changed(None) => json!({"kind": "change", "fields": true}),
                Trigger::Move(name) => json!({"kind": "move", "name": name}),
                Trigger::Reach(to) => json!({"kind": "move", "to": text(to)?}),
            }
        };
        (text(&when["entity"])?, trigger)
    };
    entities.get(entity)?.as_object()?;
    Some(json!({"name": name, "title": title(definition, name), "entity": entity, "trigger": trigger,
        "if": definition["if"], "steps": step_effects(&definition["do"], entity, entities)}))
}

fn by_trigger<'a>(automations: impl IntoIterator<Item = &'a Value>) -> Map<String, Value> {
    let mut groups = Map::new();
    for automation in automations {
        if let Some(kind) = automation["trigger"]["kind"].as_str() {
            if let Value::Array(items) = groups.entry(kind).or_insert_with(|| json!([])) {
                items.push(automation.clone());
            }
        }
    }
    groups
}

fn move_effects<'a>(steps: &'a Value, moves: &mut Vec<&'a Value>) {
    for step in array(steps) {
        match step["kind"].as_str() {
            Some("move") => moves.push(step),
            Some("for_each") => move_effects(&step["steps"], moves),
            _ => {}
        }
    }
}

/// Describe the states, moves and automation effects declared in a contract.
pub fn workflow_graph(contract: &Value) -> Value {
    let entities = &contract["entities"];
    let automations: Vec<_> = automations::all(contract).into_iter()
        .filter_map(|(name, definition)| normalise_automation(name, definition, entities)).collect();
    let mut by_entity: HashMap<&str, Vec<&Value>> = HashMap::new();
    let mut incoming: HashMap<&str, Vec<Value>> = HashMap::new();
    let mut outgoing: HashMap<&str, Vec<Value>> = HashMap::new();
    for automation in &automations {
        let Some(source) = automation["entity"].as_str() else { continue };
        by_entity.entry(source).or_default().push(automation);
        let mut moves = Vec::new();
        move_effects(&automation["steps"], &mut moves);
        let mut seen = HashSet::new();
        for step in moves {
            let Some(target) = step["entity"].as_str() else { continue };
            if source == target || !seen.insert((target, step["name"].as_str(), step["record"].as_str())) {
                continue;
            }
            let link = json!({"source": source, "target": target, "move": step["name"], "record": step["record"],
                "automation": automation["name"], "title": automation["title"], "trigger": automation["trigger"]});
            incoming.entry(target).or_default().push(link.clone());
            outgoing.entry(source).or_default().push(link);
        }
    }

    let mut children: HashMap<&str, Vec<Value>> = HashMap::new();
    for (name, entity) in object(entities) {
        let Some(automations) = by_entity.get(name.as_str()) else { continue };
        let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
        for (field, definition) in object(&entity["fields"]) {
            if definition["part_of"] == true {
                if let Some(parent) = lookups::ref_target(entity, field) {
                    parents.entry(parent).or_default().push(field);
                }
            }
        }
        for (parent, references) in parents {
            children.entry(parent).or_default().push(json!({"entity": name, "references": references,
                "automations": by_trigger(automations.iter().copied())}));
        }
    }

    let mut workflows = Vec::new();
    let mut entity_titles = Map::new();
    for (name, entity) in object(entities).filter(|(_, entity)| entity.is_object()) {
        entity_titles.insert(name.clone(), json!(text(&entity["title"]).unwrap_or(name)));
        let lifecycle = &entity["lifecycle"];
        let Some(field) = text(&lifecycle["field"]) else { continue };
        let states = lifecycle.get("states").filter(|states| !states.is_null()).unwrap_or(&entity["fields"][field]["values"]);
        let automations = by_entity.get(name.as_str()).map(Vec::as_slice).unwrap_or_default();
        let moves: Vec<_> = array(&lifecycle["transitions"]).filter_map(|transition| normalise_move(transition, automations)).collect();
        workflows.push(json!({
            "name": name, "title": entity["title"], "label": entity["label"], "field": field,
            "states": strings(states), "initial": text(&lifecycle["initial"]), "terminal": strings(&lifecycle["terminal"]),
            "lock_terminal": lifecycle["lock_terminal"] == true, "lock_states": strings(&lifecycle["lock_states"]), "moves": moves,
            "other_automations": by_trigger(automations.iter().copied().filter(|a| a["trigger"]["kind"] != "move")),
            "child_automations": children.remove(name.as_str()).unwrap_or_default(),
            "linked_workflows": {"incoming": incoming.remove(name.as_str()).unwrap_or_default(),
                "outgoing": outgoing.remove(name.as_str()).unwrap_or_default()},
        }));
    }
    let roles: Map<_, _> = object(&contract["roles"]).filter(|(_, role)| role.is_object()).map(|(name, role)| {
        (name.clone(), json!({"title": title(role, name), "inherits": strings(&role["inherits"])}))
    }).collect();
    let app = &contract["app"];
    json!({"app_title": text(&app["title"]).or_else(|| text(&app["name"])), "roles": roles,
        "entity_titles": entity_titles, "workflows": workflows})
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTRACT: &str = r#"
app: {title: Service desk}
roles:
  agent: {title: Support agent}
  reviewer: {inherits: [agent]}
entities:
  ServiceTicket:
    title: Ticket
    label: subject
    fields:
      subject: {type: text}
      state: {type: enum, values: [OPEN, HELD, CLOSED]}
      reason: {type: text}
    lifecycle:
      field: state
      initial: OPEN
      terminal: [CLOSED]
      lock_terminal: true
      lock_states: [HELD]
      transitions:
        - {from: OPEN, to: HELD}
        - {name: close_now, from: [OPEN, HELD], to: CLOSED, approval: true}
        - name: close_with_reason
          from: [OPEN, HELD]
          to: CLOSED
          roles: [reviewer]
          approval: {from: [HELD]}
          guard: 'record.reason != null'
          message: Write a reason
          inputs: [reason]
          set: {reason: 'record.reason'}
          creates: [{entity: TicketNote}]
  TicketNote:
    fields:
      ticket: {type: ref, entity: ServiceTicket, part_of: true}
      note: {type: text}
  Queue:
    fields:
      stage: {type: enum, values: [NEW, DONE]}
    lifecycle: {field: stage, states: [NEW, DONE], initial: NEW}
automations:
  when_held:
    when: {entity: ServiceTicket, moves: HELD}
    do: [{notify: {title: Held}}]
  after_close:
    title: Log closure
    when: {entity: ServiceTicket, moves: {to: CLOSED}}
    do: [{create: {entity: TicketNote}}]
  when_noted:
    when: {entity: TicketNote, created: true}
    do:
      - {record: ticket, move: HELD}
  watch_reason:
    when: {entity: ServiceTicket, changed: [reason]}
    if: 'record.reason != null'
    do: [{update: {set: {}}}]
  remind:
    when: {entity: ServiceTicket, date: due, before: 1d}
    do: [{notify: {title: Due}}]
  daily_check:
    every: '09:00 UTC'
    for: {entity: Queue, where: 'record.stage == "NEW"'}
    do:
      - for_each:
          entity: TicketNote
          via: ticket
          do: [{record: ticket, move: HELD}, {record: ticket, move: HELD}]
"#;

    fn contract() -> Value {
        serde_yaml::from_str(CONTRACT).unwrap()
    }

    #[test]
    fn normalises_lifecycles_and_move_triggers() {
        let graph = workflow_graph(&contract());
        assert_eq!(graph["app_title"], "Service desk");
        assert_eq!(graph["roles"]["reviewer"], json!({"title": "Reviewer", "inherits": ["agent"]}));
        assert_eq!(graph["roles"]["agent"]["title"], "Support agent");
        assert_eq!(graph["entity_titles"]["ServiceTicket"], "Ticket");
        assert_eq!(graph["workflows"].as_array().unwrap().len(), 2);
        let workflow = &graph["workflows"][0];
        assert_eq!(workflow["label"], "subject");
        assert_eq!(workflow["states"], json!(["OPEN", "HELD", "CLOSED"]));
        assert_eq!(workflow["initial"], "OPEN");
        assert_eq!(workflow["terminal"], json!(["CLOSED"]));
        assert_eq!(workflow["lock_terminal"], true);
        assert_eq!(workflow["lock_states"], json!(["HELD"]));
        let moves = &workflow["moves"];
        assert_eq!(moves[0]["name"], "HELD");
        assert_eq!(moves[0]["title"], "Held");
        assert_eq!(moves[0]["from"], json!(["OPEN"]));
        assert_eq!(moves[0]["roles"], json!([]));
        assert_eq!(moves[0]["automations"][0]["name"], "when_held");
        assert_eq!(moves[0]["automations"][0]["steps"], json!([{"kind": "notify"}]));
        assert_eq!(moves[1]["from"], json!(["OPEN", "HELD"]));
        assert_eq!(moves[1]["approval"], json!({}));
        assert_eq!(moves[2]["approval"], json!({"from": ["HELD"]}));
        assert_eq!(moves[2]["roles"], json!(["reviewer"]));
        assert_eq!(moves[2]["guard"], "record.reason != null");
        assert_eq!(moves[2]["message"], "Write a reason");
        assert_eq!(moves[2]["inputs"], json!(["reason"]));
        assert_eq!(moves[2]["set"], json!(["reason"]));
        assert_eq!(moves[2]["creates"], json!(["TicketNote"]));
        assert_eq!(moves[1]["automations"], moves[2]["automations"]);
        let close = &moves[2]["automations"][0];
        assert_eq!(close["name"], "after_close");
        assert_eq!(close["title"], "Log closure");
        assert_eq!(close["steps"], json!([{"kind": "create", "entity": "TicketNote"}]));
    }

    #[test]
    fn groups_other_and_child_automations_and_links_cross_entity_moves() {
        let graph = workflow_graph(&contract());
        let ticket = &graph["workflows"][0];
        let queue = &graph["workflows"][1];
        let change = &ticket["other_automations"]["change"][0];
        assert_eq!(change["trigger"]["fields"], json!(["reason"]));
        assert_eq!(change["if"], "record.reason != null");
        assert_eq!(change["steps"][0]["kind"], "update");
        assert_eq!(ticket["other_automations"]["date"][0]["trigger"], json!({"kind": "date", "field": "due", "before": "1d"}));
        assert!(ticket["other_automations"].get("move").is_none());
        let child = &ticket["child_automations"][0];
        assert_eq!(child["entity"], "TicketNote");
        assert_eq!(child["references"], json!(["ticket"]));
        let note = &child["automations"]["create"][0];
        assert_eq!(note["name"], "when_noted");
        assert_eq!(note["steps"], json!([{"kind": "move", "name": "HELD", "record": "ticket", "entity": "ServiceTicket"}]));
        let schedule = &queue["other_automations"]["schedule"][0];
        assert_eq!(schedule["trigger"]["every"], "09:00 UTC");
        assert_eq!(schedule["steps"][0]["kind"], "for_each");
        assert_eq!(schedule["steps"][0]["steps"][0], note["steps"][0]);
        let incoming = &ticket["linked_workflows"]["incoming"];
        let outgoing = &queue["linked_workflows"]["outgoing"];
        assert_eq!(incoming.as_array().unwrap().len(), 2);
        assert_eq!(incoming[0]["source"], "TicketNote");
        assert_eq!(outgoing.as_array().unwrap().len(), 1);
        assert_eq!(outgoing[0], incoming[1]);
        assert_eq!(outgoing[0]["target"], "ServiceTicket");
        assert_eq!(outgoing[0]["move"], "HELD");
    }

    #[test]
    fn skips_malformed_parts() {
        let graph = workflow_graph(&json!({"roles": {"bad": 2}, "entities": {
            "Bad": {"lifecycle": true}, "Ticket": {"lifecycle": {"field": "state", "states": ["NEW", null],
                "transitions": [null, {"to": []}, {"to": "NEW", "creates": [null]}]}}
        }, "automations": {"bad": {"when": {"entity": "Ticket", "moves": {}}}}}));
        let list = graph["workflows"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["states"], json!(["NEW"]));
        assert_eq!(list[0]["moves"].as_array().unwrap().len(), 1);
        assert_eq!(list[0]["moves"][0]["creates"], json!([]));
        assert_eq!(list[0]["moves"][0]["automations"], json!([]));
    }
}
