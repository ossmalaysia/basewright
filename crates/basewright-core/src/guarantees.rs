//! Contract-only checks of what a non-admin actor could do.
use crate::auth::{Actor, Scope, Via};
use crate::{access, approvals, connectors, lookups, merge, numbering, ApiErr};
use basewright_expr::{eval, parse, paths, references, Expr, Kind};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const VIAS: [Via; 3] = [Via::Mcp, Via::Screen, Via::Api];
const DISPLAYED_PATHS: usize = 3;
const EXACT_ROLES: usize = 8;
const MAX_WITNESS: usize = 6;
const MAX_RELEVANT_ROLES: usize = 24;
const MAX_GUARANTEES: usize = 64;
const MAX_INSPECTIONS: usize = 200_000;

pub type Path = Vec<String>;

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Holds,
    Conditional(Vec<Path>),
    Broken(Vec<Path>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub id: String,
    pub says: String,
    pub status: Status,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Action<'a> {
    Do(&'a str, &'a str),
    Move(&'a str, &'a str),
    Write(&'a str, &'a str),
    See(&'a str, &'a str),
}

impl Action<'_> {
    fn text(self) -> String {
        match self {
            Self::Do(entity, verb) => format!("{verb} {entity} records"),
            Self::Move(entity, name) => format!("make the move {name} on {entity}"),
            Self::Write(entity, field) => format!("edit {entity}.{field}"),
            Self::See(entity, field) => format!("see {entity}.{field}"),
        }
    }
}

fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn names(value: &Value) -> String {
    list(value).iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
}

fn transitions(def: &Value) -> &[Value] {
    list(&def["lifecycle"]["transitions"])
}

fn move_name(mv: &Value) -> Option<&str> {
    mv["name"].as_str().filter(|s| !s.is_empty()).or_else(|| mv["to"].as_str())
}

fn move_writes(def: &Value, mv: &Value, field: &str, f: &Value, direct: bool) -> bool {
    def["lifecycle"]["field"] == field
        || mv["set"].get(field).is_some()
        || (numbering::is_numbered(f)
            && mv["name"].as_str().is_some_and(|name| f["numbering"]["on"] == name))
        || (direct && list(&mv["inputs"]).iter().any(|v| v == field))
}

struct Guarantee<'a> {
    id: &'a str,
    says: &'a str,
    only: bool,
    who: &'a Value,
    via: Option<&'a Value>,
    actions: Vec<Action<'a>>,
    definition: &'a Value,
}

impl Guarantee<'_> {
    fn includes_via(&self, via: Via) -> bool {
        self.via.is_none_or(|v| list(v).iter().any(|v| v == via.as_str()))
    }

    fn includes_roles(&self, effective: &BTreeSet<String>) -> bool {
        let matches = |roles: &Value| {
            list(roles)
                .iter()
                .any(|role| role.as_str().is_some_and(|r| r == "any" || effective.contains(r)))
        };
        let selected = if self.who == "any" {
            true
        } else if let Some(role) = self.who.as_str() {
            effective.contains(role)
        } else if let Some(exceptions) = self.who.get("any_but") {
            !matches(exceptions)
        } else {
            matches(self.who)
        };
        selected != self.only
    }
}

fn strings(value: &Value) -> Option<Vec<&str>> {
    value.as_array()?.iter().map(Value::as_str).collect()
}

fn declared<'a>(contract: &'a Value, definition: &'a Value) -> Result<Guarantee<'a>, String> {
    let id = definition["id"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        })
        .ok_or("id must contain only lowercase letters, digits and underscores")?;
    let says = definition["says"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("says must be non-empty text")?;
    let (only, rule) = match (definition.get("never"), definition.get("only")) {
        (Some(rule), None) => (false, rule),
        (None, Some(rule)) => (true, rule),
        _ => return Err("give exactly one of never or only".into()),
    };
    let who = &rule["who"];
    let (roles, any_but) = if let Some(role) = who.as_str() {
        (vec![role], false)
    } else if who.as_object().is_some_and(|who| who.len() == 1) && who.get("any_but").is_some() {
        (strings(&who["any_but"]).ok_or("any_but must be a list of roles")?, true)
    } else {
        (strings(who).ok_or("who must be a role list, any, or { any_but: [roles] }")?, false)
    };
    for role in roles {
        if contract["roles"].get(role).is_none() && (role != "any" || any_but) {
            return Err(format!("unknown role `{role}` in who"));
        }
    }
    let via = rule.get("via");
    if via.is_some_and(|v| {
        !strings(v).is_some_and(|vs| vs.iter().all(|v| matches!(*v, "screen" | "api" | "mcp")))
    }) {
        return Err("via must be a list of screen, api, or mcp".into());
    }
    let keys = ["do", "move", "write", "see"];
    let actions: Vec<_> = keys.into_iter().filter(|key| rule.get(key).is_some()).collect();
    let [key] = actions.as_slice() else {
        return Err("give exactly one of do, move, write or see".into());
    };
    let on = rule.get("on");
    if let Some(extra) = rule
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k.as_str())
        .find(|k| !["who", "via", "on", key].contains(k))
    {
        return Err(format!("unknown guarantee key `{extra}`"));
    }
    let actions = match *key {
        "do" | "move" => {
            let entity = on.and_then(Value::as_str).ok_or("do and move need on: Entity")?;
            let def = contract["entities"]
                .get(entity)
                .ok_or_else(|| format!("unknown entity `{entity}`"))?;
            if *key == "do" {
                strings(&rule["do"])
                    .filter(|v| !v.is_empty())
                    .ok_or("do must be a non-empty list of actions")?
                    .into_iter()
                    .map(|verb| {
                        if access::ACTIONS.contains(&verb) {
                            Ok(Action::Do(entity, verb))
                        } else {
                            Err(format!("unknown action `{verb}` in do"))
                        }
                    })
                    .collect::<Result<_, _>>()?
            } else {
                let mv = rule["move"].as_str().ok_or("move must name a lifecycle transition")?;
                if !transitions(def).iter().any(|t| move_name(t) == Some(mv)) {
                    return Err(format!("unknown move `{mv}` on {entity}"));
                }
                vec![Action::Move(entity, mv)]
            }
        }
        kind => {
            if on.is_some() {
                return Err("write and see take Entity.field without on".into());
            }
            let values = &rule[kind];
            let fields = if kind == "see" && values.is_string() {
                vec![values.as_str().unwrap_or_default()]
            } else {
                strings(values).filter(|v| !v.is_empty()).ok_or("write and see need a list of Entity.field names (see also takes a single name)")?
            };
            fields
                .into_iter()
                .map(|path| {
                    let (entity, field) = path
                        .split_once('.')
                        .ok_or_else(|| format!("`{path}` must be Entity.field"))?;
                    let def = contract["entities"]
                        .get(entity)
                        .ok_or_else(|| format!("unknown entity `{entity}` in `{path}`"))?;
                    if def["fields"].get(field).is_none() && def["computed"].get(field).is_none() {
                        return Err(format!("unknown field `{path}`"));
                    }
                    Ok(if kind == "write" {
                        Action::Write(entity, field)
                    } else {
                        Action::See(entity, field)
                    })
                })
                .collect::<Result<_, String>>()?
        }
    };
    Ok(Guarantee { id, says, only, who, via, actions, definition })
}

/// Syntax and references are checked even for contracts already live.
pub(crate) fn validate(contract: &Value) -> Vec<String> {
    let Some(value) = contract.get("guarantees") else {
        return vec![];
    };
    let Some(guarantees) = value.as_array() else {
        return vec!["guarantees must be a list".into()];
    };
    if guarantees.len() > MAX_GUARANTEES {
        return vec![format!(
            "guarantees: too many guarantees ({}; at most {MAX_GUARANTEES})",
            guarantees.len()
        )];
    }
    let mut ids = BTreeSet::new();
    let mut errors = Vec::new();
    let mut definitions = Vec::new();
    for (index, definition) in guarantees.iter().enumerate() {
        if let Some(id) = definition["id"].as_str() {
            if !ids.insert(id) {
                errors.push(format!("guarantees: duplicate id `{id}`"));
            }
        }
        match declared(contract, definition) {
            Ok(guarantee) => definitions.push(guarantee),
            Err(error) => {
                let label = definition["id"]
                    .as_str()
                    .map(|id| format!("`{id}`"))
                    .unwrap_or_else(|| format!("#{}", index + 1));
                errors.push(format!("guarantee {label}: {error}"));
            }
        }
    }
    if errors.is_empty() && !definitions.is_empty() {
        if let Err(error) = role_searches(contract, &definitions, &dependencies(contract)) {
            errors.push(error);
        }
    }
    errors
}

#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Proof {
    conditions: BTreeSet<String>,
    steps: Path,
    read: Option<ReadPrerequisite>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ReadPrerequisite {
    step: usize,
    conditions: BTreeSet<String>,
}

impl Proof {
    fn step(step: String) -> Self {
        Self { steps: vec![step], ..Self::default() }
    }

    fn condition(&mut self, text: String) {
        self.conditions.insert(text);
    }
}

type Proofs = Vec<Proof>;

fn with_read(permits: Proofs, grants: Proofs) -> Proofs {
    permits.into_iter()
        .flat_map(|permit| {
            grants.iter().map(move |read| {
                let mut proof = permit.clone();
                proof.conditions.extend(read.conditions.iter().cloned());
                // Each grant supplies one step. Mark the read step for display grouping.
                let step = &read.steps[0];
                if !proof.steps.contains(step) {
                    proof.read = Some(ReadPrerequisite {
                        step: proof.steps.len(),
                        conditions: read.conditions.clone(),
                    });
                    proof.steps.push(step.clone());
                }
                proof
            })
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn after(mut proofs: Proofs, step: &str) -> Proofs {
    for proof in &mut proofs {
        proof.steps.push(step.into());
    }
    proofs
}

fn conditional(mut proofs: Proofs, condition: &str) -> Proofs {
    for proof in &mut proofs {
        proof.condition(condition.into());
    }
    proofs
}

fn actor(roles: &[String], via: Via) -> Actor {
    Actor {
        mailbox: None,
        send_from: None,
        external: None,
        via,
        owner: None,
        name: String::new(),
        client: None,
        scope: Scope::Use,
        roles: roles.to_vec(),
        all_data: false,
        key: false,
    }
}

fn channel_actor(roles: &[String]) -> Actor {
    let mut actor = actor(roles, Via::Mcp);
    actor.external = Some(crate::auth::ExternalActor {
        channel: String::new(),
        subject: String::new(),
        subject_id: Some(String::new()),
    });
    actor
}

struct Permissions<'a> {
    contract: &'a Value,
    actor: &'a Actor,
    roles: BTreeSet<String>,
    // A conservative check of larger combinations. Their role-dependent guards
    // do not have a known truth value and no path is declared unconditional.
    combined: bool,
}

impl<'a> Permissions<'a> {
    fn new(contract: &'a Value, actor: &'a Actor, combined: bool) -> Self {
        Self { contract, actor, roles: access::actor_roles(contract, actor), combined }
    }

    fn actor_condition(&self, source: &str) -> Option<bool> {
        let expr = parse(source).ok()?;
        let user_only = paths(&expr).iter().all(|p| {
            p.len() == 2 && p[0] == "user" && (p[1] == "via" || (!self.combined && p[1] == "roles"))
        });
        let calls = references(&expr).1;
        if !user_only
            || calls.iter().any(|f| {
                matches!(f.as_str(), "today" | "now" | "working_days" | "hours_between")
                    || basewright_expr::LOOKUPS.contains(&f.as_str())
            })
        {
            return None;
        }
        let bindings = json!({"user": access::user_binding(self.contract, self.actor)});
        Some(eval(&expr, &bindings) == Ok(Value::Bool(true)))
    }

    fn grants(&self, entity: &str, def: &Value, action: &str, field: Option<&str>) -> Proofs {
        if self.actor.all_data {
            return vec![Proof::step(format!(
                "{} has connector access to {entity}",
                self.actor.name
            ))];
        }
        let Some(rules) = access::granting(def, &self.roles, self.actor, action) else {
            return vec![Proof::step(format!("{entity} has no access list and allows {action}"))];
        };
        rules
            .into_iter()
            .filter(|rule| field.is_none_or(|f| access::rule_grants_field(rule, self.actor, f)))
            .filter_map(|rule| {
                let rule_id = rule["id"].as_str().map(|id| format!(" `{id}`")).unwrap_or_default();
                let mut proof = Proof::step(format!(
                    "{entity} access rule{rule_id} for {} allows {action}",
                    names(&rule["roles"])
                ));
                if let Some(where_) = rule["where"].as_str() {
                    if self.actor_condition(where_) == Some(false) {
                        return None;
                    }
                    proof.condition(format!("{entity} {action} where {where_}"));
                }
                Some(proof)
            })
            .collect()
    }

    fn direct(&self, entity: &str, def: &Value, action: &str) -> Proofs {
        self.direct_field(entity, def, action, None)
    }

    fn direct_field(&self, entity: &str, def: &Value, action: &str, field: Option<&str>) -> Proofs {
        if self.actor.external.is_some() && action == "delete" {
            return vec![];
        }
        // Connector privileges are used by its own sync/fold, or by its
        // sending worker. The connector does not expose a general record API.
        if connectors::is_connector(self.actor) && self.actor.all_data {
            let own = connectors::is_own(self.actor, def);
            let sends = connectors::sending::connector_of(def)
                .is_some_and(|c| self.actor.name == format!("connector:{c}"));
            if !own && !(sends && matches!(action, "read" | "update")) {
                return vec![];
            }
            return conditional(
                self.grants(entity, def, action, field),
                "the connector acts on this record",
            );
        }
        if (action == "create" && connectors::check_create(entity, def, self.actor).is_err())
            || (action == "delete" && connectors::check_delete(entity, def, self.actor).is_err())
        {
            return vec![];
        }
        let permit = self.grants(entity, def, action, field);
        if matches!(action, "update" | "delete") {
            with_read(permit, self.grants(entity, def, "read", None))
        } else {
            permit
        }
    }

    fn can_move(&self, entity: &str, def: &Value, mv: &Value) -> Proofs {
        let Some(stage) = def["lifecycle"]["field"].as_str() else {
            return vec![];
        };
        let Some(name) = move_name(mv) else {
            return vec![];
        };
        let reachable = list(&mv["from"]).iter().any(|state| {
            state != &mv["to"]
                && !list(&def["lifecycle"]["terminal"]).contains(state)
                && transitions(def)
                    .iter()
                    .find(|t| t["to"] == mv["to"] && list(&t["from"]).contains(state))
                    == Some(mv)
        });
        if !reachable || !approvals::may_move_for(self.contract, def, self.actor, mv) {
            return vec![];
        }
        // Updating the lifecycle field directly goes through the same move
        // checks as the move button, including the field's write list.
        if self.unwritable(&def["fields"][stage]) {
            return vec![];
        }
        let update = after(
            self.direct_field(entity, def, "update", self.actor.external.as_ref().map(|_| stage)),
            &format!("Set {entity}.{stage} to make the move {name}"),
        );
        let Some(guard) = mv["guard"].as_str() else {
            return update;
        };
        match self.actor_condition(guard) {
            Some(true) => update,
            Some(false) => vec![],
            None => conditional(update, &format!("guard for {entity}.{name} is true: {guard}")),
        }
    }

    fn unwritable(&self, field: &Value) -> bool {
        ["read", "write"].iter().any(|k| access::field_blocked(self.contract, field, self.actor, k))
    }

    fn write(&self, entity: &str, def: &Value, field: &str) -> BTreeMap<String, Proofs> {
        let mut out = BTreeMap::new();
        let Some(f) = def["fields"].get(field) else {
            return out;
        };
        let stage = def["lifecycle"]["field"] == field;
        let protected = transitions(def).iter().any(|mv| mv["set"].get(field).is_some());
        let from_connector = f["from"].as_str();
        let direct = !protected
            && !numbering::is_numbered(f)
            && !self.unwritable(f)
            && from_connector.is_none_or(|fact| {
                connectors::from_connector(def, fact).is_some_and(|c| {
                    connectors::is_connector(self.actor)
                        && self.actor.name == format!("connector:{c}")
                })
            });
        if direct {
            out.insert(
                "create".into(),
                after(
                    self.direct_field(entity, def, "create", Some(field)),
                    &format!("Set {entity}.{field} on creation"),
                ),
            );
            if !stage {
                let update = after(
                    self.direct_field(entity, def, "update", Some(field)),
                    &format!("Set {entity}.{field} on update"),
                );
                let locked = |state: &Value| {
                    list(&def["lifecycle"]["lock_states"]).contains(state)
                        || (def["lifecycle"]["lock_terminal"] == true
                            && list(&def["lifecycle"]["terminal"]).contains(state))
                };
                let states = list(&def["lifecycle"]["states"]);
                let update = if !states.is_empty() && states.iter().all(locked) {
                    conditional(update, "the record is in an editable state")
                } else {
                    update
                };
                out.insert("update".into(), update);
            }
        }
        // A move can write its stage, a supplied input, or a field it fills itself.
        for mv in transitions(def) {
            if move_writes(def, mv, field, f, direct) {
                let step = format!("The move writes {entity}.{field}");
                out.entry(format!("move {}", move_name(mv).unwrap_or("?")))
                    .or_default()
                    .extend(after(self.can_move(entity, def, mv), &step));
            }
        }
        out
    }

    fn read(&self, entity: &str, def: &Value, field: &str) -> Proofs {
        let field_def = def["fields"].get(field).unwrap_or(&def["computed"][field]);
        // Explicit field lists are still decisive for the union of roles.
        // Visibility through a linked rule can vary with smaller role sets.
        if access::field_blocked(self.contract, field_def, self.actor, "read")
            || (!self.combined && access::hidden(self.contract, def, self.actor).contains(field))
        {
            return vec![];
        }
        let mut proofs = self.direct_field(entity, def, "read", Some(field));
        if self.actor.external.is_none() && !(connectors::is_connector(self.actor) && self.actor.all_data)
            && access::field_rules(self.contract, def, self.actor, "read").is_none()
            && access::field_rules(self.contract, def, self.actor, "create").is_none()
        {
            // The response to a create includes visible fields even for a create-only role.
            proofs.extend(after(
                self.direct(entity, def, "create"),
                "Read the returned record after creating it",
            ));
        }
        proofs
    }

    fn merge(&self, entity: &str, def: &Value) -> Proofs {
        if self.actor.external.is_some() || !merge::may_merge(self.contract, def, self.actor) {
            return vec![];
        }
        let proofs = after(
            self.direct(entity, def, "update"),
            &format!("{entity} merge roles allow the merge"),
        );
        list(&def["merge"]["refuse"])
            .iter()
            .filter_map(|rule| rule["when"].as_str())
            .fold(proofs, |proofs, rule| {
                conditional(proofs, &format!("merge refusal does not apply: {rule}"))
            })
    }
}

type Field<'a> = (&'a str, &'a str);
type Dependencies<'a> = BTreeMap<Field<'a>, BTreeSet<Field<'a>>>;

fn computed_sources<'a>(
    contract: &'a Value,
    entity: &'a str,
    computed: &'a Value,
    mut add_field: impl FnMut(Field<'a>),
    mut add_linked: impl FnMut(&'a str),
) {
    fn referenced<'a>(
        contract: &'a Value,
        entity: &'a str,
        expr: &str,
        add_field: &mut impl FnMut(Field<'a>),
        add_linked: &mut impl FnMut(&'a str),
    ) {
        let Ok(expr) = parse(expr) else { return };
        for path in paths(&expr) {
            let mut entity = entity;
            let mut names = path.iter().peekable();
            while let Some(name) = names.next() {
                let def = &contract["entities"][entity];
                // Borrow the actual field name, not the temporary expression path.
                let key = ["fields", "computed"].into_iter().find_map(|section| {
                    def[section].as_object()?.get_key_value(name).map(|(key, _)| key.as_str())
                });
                let Some(key) = key else { break };
                add_field((entity, key));
                let Some(next) = lookups::ref_target(def, key) else {
                    break;
                };
                entity = next;
                if names.peek().is_some() {
                    add_linked(entity);
                }
            }
        }
    }
    if let Some(expr) = computed["expr"].as_str() {
        referenced(contract, entity, expr, &mut add_field, &mut add_linked);
    }
    let rollup = &computed["rollup"];
    if let Some(child) = rollup["entity"].as_str() {
        add_linked(child);
        for key in ["field", "by", "via"] {
            if let Some(field) = rollup[key].as_str() {
                add_field((child, field));
            }
        }
        if let Some(expr) = rollup["where"].as_str() {
            referenced(contract, child, expr, &mut add_field, &mut add_linked);
        }
    }
}

fn dependencies(contract: &Value) -> Dependencies<'_> {
    let mut graph = Dependencies::new();
    for (entity, def) in entries(&contract["entities"]) {
        for (field, computed) in entries(&def["computed"]) {
            computed_sources(
                contract,
                entity,
                computed,
                |from| {
                    graph.entry(from).or_default().insert((entity.as_str(), field.as_str()));
                },
                |_| {},
            );
        }
    }
    graph
}

/// Each visible field that can reveal the target, with one chain explaining how.
fn exposures<'a>(graph: &Dependencies<'a>, target: Field<'a>) -> BTreeMap<Field<'a>, Path> {
    let mut found = BTreeMap::from([(target, vec![])]);
    let mut todo = vec![target];
    while let Some(from) = todo.pop() {
        for &to in graph.get(&from).into_iter().flatten() {
            if !found.contains_key(&to) {
                let mut chain = found[&from].clone();
                chain.push(format!(
                    "{}.{} shows a value worked out from {}.{}",
                    to.0, to.1, from.0, from.1
                ));
                found.insert(to, chain);
                todo.push(to);
            }
        }
    }
    found
}

type Routes = BTreeMap<String, Proofs>;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Audience {
    Roles(BTreeSet<String>),
    Combination,
    System(String, Vec<String>),
}

impl Audience {
    fn new(actor: &Actor, combined: bool) -> Self {
        if combined {
            Self::Combination
        } else if actor.via == Via::System {
            Self::System(actor.name.clone(), actor.roles.clone())
        } else {
            Self::Roles(actor.roles.iter().cloned().collect())
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Roles(roles) if roles.is_empty() => "A user with no roles".into(),
            Self::Roles(roles) => roles.iter().map(String::as_str).collect::<Vec<_>>().join(" + "),
            Self::Combination => "A combination of roles".into(),
            Self::System(name, roles) => format!("{name} ({})", roles.join(" + ")),
        }
    }

    fn has_smaller_witness(&self, via: &str, audiences: &BTreeMap<&Self, BTreeSet<&str>>) -> bool {
        let Self::Roles(roles) = self else {
            return false;
        };
        if audiences.len() <= 1 || roles.is_empty() {
            return false;
        }
        // Exact audiences have at most eight grant roles and one selector.
        // Looking up subsets avoids scanning every audience for every witness.
        let roles: Vec<_> = roles.iter().collect();
        (0..((1 << roles.len()) - 1)).any(|mask| {
            let subset = Self::Roles(
                roles
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .map(|(_, &r)| r.clone())
                    .collect(),
            );
            audiences.get(&subset).is_some_and(|vias| vias.contains(via))
        })
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Route {
    audience: Audience,
    via: &'static str,
    action: String,
    mechanism: String,
}

type Findings = BTreeMap<Route, Proofs>;

fn related_merges(contract: &Value, parent: &str, target: &str, field: Option<&str>) -> bool {
    let mut seen = BTreeSet::new();
    let mut todo = vec![parent];
    let target_def = &contract["entities"][target];
    while let Some(entity) = todo.pop() {
        if !seen.insert(entity) {
            continue;
        }
        if entity != parent && entity == target {
            return true;
        }
        if entries(&target_def["fields"]).any(|(name, def)| {
            (field.is_none() || field == Some(name))
                && def["type"] == "ref"
                && def["entity"] == entity
        }) {
            return true;
        }
        let config = &contract["entities"][entity]["merge"]["collapse"];
        for child in list(config).iter().filter_map(|c| c["entity"].as_str()) {
            todo.push(child);
        }
    }
    false
}

fn merge_parents<'a>(
    contract: &'a Value,
    action: Action<'a>,
) -> impl Iterator<Item = (&'a String, &'a Value, bool)> {
    let target = match action {
        Action::Do(entity, "update" | "delete") => Some((entity, None)),
        Action::Move(entity, _) => {
            Some((entity, contract["entities"][entity]["lifecycle"]["field"].as_str()))
        }
        Action::Write(entity, field) => Some((entity, Some(field))),
        _ => None,
    };
    target.into_iter().flat_map(move |(entity, field)| {
        entries(&contract["entities"]).filter_map(move |(parent, def)| {
            let config = &def["merge"];
            if !config.is_object() {
                return None;
            }
            let primary = parent == entity;
            let sets = field.is_some_and(|f| {
                config["keep"]["set"].get(f).is_some() || config["drop"]["set"].get(f).is_some()
            });
            let fillable =
                field.and_then(|f| def["fields"].get(f).map(|d| (f, d))).is_some_and(|(f, d)| {
                    def["lifecycle"]["field"] != f
                        && d["unique"] != true
                        && !numbering::is_numbered(d)
                        && d.get("from").is_none()
                        && d["type"] != "user"
                });
            let primary_effect = primary
                && (field.is_none() || sets || (fillable && matches!(action, Action::Write(..))));
            let indirect = !primary || field.is_some();
            (primary_effect || (indirect && related_merges(contract, parent, entity, field)))
                .then_some((parent, def, indirect))
        })
    })
}

fn actions_for(
    p: &Permissions<'_>,
    action: Action<'_>,
    graph: &Dependencies<'_>,
    include_indirect_reads: bool,
) -> Routes {
    let entities = &p.contract["entities"];
    let mut out = Routes::new();
    match action {
        Action::Do(entity, verb) => {
            if let Some(def) = entities.get(entity) {
                out.insert("record".into(), p.direct(entity, def, verb));
            }
        }
        Action::Move(entity, name) => {
            let def = &entities[entity];
            let proofs = transitions(def)
                .iter()
                .filter(|t| move_name(t) == Some(name))
                .flat_map(|t| p.can_move(entity, def, t))
                .collect();
            out.insert("transition".into(), proofs);
        }
        Action::Write(entity, field) => {
            out = p.write(entity, &entities[entity], field);
        }
        Action::See(entity, field) => {
            let sources = if include_indirect_reads {
                exposures(graph, (entity, field))
            } else {
                BTreeMap::from([((entity, field), vec![])])
            };
            for ((entity, field), chain) in sources {
                if entities[entity]["fields"].get(field).is_none()
                    && entities[entity]["computed"].get(field).is_none()
                {
                    continue;
                }
                let proofs = p
                    .read(entity, &entities[entity], field)
                    .into_iter()
                    .map(|mut proof| {
                        proof.steps.push(format!("Read {entity}.{field}"));
                        proof.steps.extend(chain.iter().rev().cloned());
                        proof
                    })
                    .collect();
                out.insert(format!("read {entity}.{field}"), proofs);
            }
        }
    };
    for (parent, def, indirect) in merge_parents(p.contract, action) {
        let mut proofs = p.merge(parent, def);
        if indirect {
            proofs =
                conditional(proofs, &format!("merging {parent} records affects {}", action.text()));
        }
        out.insert(format!("merge {parent}"), proofs);
    }
    out.retain(|_, proofs| !proofs.is_empty());
    out
}

fn connector_actors(contract: &Value) -> Vec<Actor> {
    let mut actors = BTreeMap::new();
    for name in entries(&contract["entities"]).flat_map(|(_, d)| {
        [connectors::source_of(d), connectors::sending::connector_of(d)].into_iter().flatten()
    }) {
        actors.entry(name).or_insert_with(|| connectors::actor(name));
    }
    // Native connectors currently have their own system identity. A connector
    // using a declared run_as role follows the same scope rules as an automation.
    for (name, definition) in entries(&contract["connectors"]) {
        if let Some(role) = definition["run_as"].as_str() {
            let mut actor = actor(&[role.into()], Via::System);
            actor.name = format!("connector:{name}");
            actors.insert(name, actor);
        }
    }
    actors.into_values().collect()
}

#[derive(Default)]
struct RoleSources {
    names: BTreeSet<String>,
    all: bool,
}

impl RoleSources {
    fn add(&mut self, roles: &Value) {
        self.names.extend(list(roles).iter().filter_map(Value::as_str).map(str::to_owned));
    }

    fn condition(&mut self, source: &Value) {
        if let Some(source) = source.as_str().filter(|_| !self.all) {
            match parse(source) {
                Ok(expr) => self.condition_roles(&expr),
                Err(_) => self.all = true,
            }
        }
    }

    fn condition_roles(&mut self, expr: &Expr) {
        match &expr.kind {
            Kind::In(needle, list) if matches!(&list.kind, Kind::Path(p) if p == &["user", "roles"]) => {
                if let Kind::Lit(Value::String(role)) = &needle.kind {
                    self.names.insert(role.clone());
                } else {
                    self.all = true;
                }
            }
            Kind::Path(p)
                if p.first().is_some_and(|part| part == "user")
                    && p.get(1).is_none_or(|part| part == "roles") =>
            {
                // Other uses can test the entire list, including its length or
                // equality, so even roles absent from the expression can matter.
                self.all = true;
            }
            Kind::List(items) | Kind::Call(_, items) => {
                for item in items {
                    self.condition_roles(item);
                }
            }
            Kind::Bin(_, a, b) | Kind::In(a, b) => {
                self.condition_roles(a);
                self.condition_roles(b);
            }
            Kind::Not(x) | Kind::Neg(x) => self.condition_roles(x),
            Kind::Path(_) | Kind::Lit(_) => {}
        }
    }

    fn access(&mut self, def: &Value) {
        for r in list(&def["access"]) {
            self.add(&r["roles"]);
            self.condition(&r["where"]);
        }
    }

    fn transition(&mut self, def: &Value, mv: &Value) {
        if let Some(stage) = def["lifecycle"]["field"].as_str() {
            self.add(&def["fields"][stage]["read"]);
            self.add(&def["fields"][stage]["write"]);
        }
        self.add(&mv["roles"]);
        self.condition(&mv["guard"]);
    }

    fn read<'a>(&mut self, contract: &'a Value, mut todo: Vec<Field<'a>>) {
        let mut seen = BTreeSet::new();
        while let Some((entity, field)) = todo.pop() {
            if !seen.insert((entity, field)) {
                continue;
            }
            let def = &contract["entities"][entity];
            self.access(def);
            self.add(&def["fields"][field]["read"]);
            let computed = &def["computed"][field];
            self.add(&computed["read"]);
            self.condition(&computed["rollup"]["where"]);
            computed_sources(
                contract,
                entity,
                computed,
                |source| todo.push(source),
                |linked| self.access(&contract["entities"][linked]),
            );
        }
    }
}

fn role_sources<'a>(
    contract: &'a Value,
    guarantee: &Guarantee<'a>,
    graph: &Dependencies<'a>,
) -> RoleSources {
    let entities = &contract["entities"];
    let mut sources = RoleSources::default();
    for &action in &guarantee.actions {
        match action {
            Action::Do(entity, _) => sources.access(&entities[entity]),
            Action::Move(entity, name) => {
                let def = &entities[entity];
                sources.access(def);
                for mv in transitions(def).iter().filter(|mv| move_name(mv) == Some(name)) {
                    sources.transition(def, mv);
                }
            }
            Action::Write(entity, field) => {
                let def = &entities[entity];
                sources.access(def);
                if let Some(f) = def["fields"].get(field) {
                    sources.add(&f["read"]);
                    sources.add(&f["write"]);
                    for mv in
                        transitions(def).iter().filter(|mv| move_writes(def, mv, field, f, true))
                    {
                        sources.transition(def, mv);
                    }
                }
            }
            Action::See(entity, field) => {
                sources.read(contract, exposures(graph, (entity, field)).into_keys().collect());
            }
        }
        for (_, def, _) in merge_parents(contract, action) {
            sources.access(def);
            sources.add(&def["merge"]["roles"]);
            for rule in list(&def["merge"]["refuse"]) {
                sources.condition(&rule["when"]);
            }
        }
    }
    sources
}

struct RoleSearch {
    roles: Vec<String>,
    scope_only: Vec<String>,
    union: Option<Vec<String>>,
}

fn witness_size(roles: usize) -> usize {
    if roles <= EXACT_ROLES {
        roles
    } else {
        MAX_WITNESS
    }
}

fn role_set_count(roles: usize, size: usize) -> usize {
    let mut total = 1;
    let mut sets = 1;
    for k in 1..=size {
        sets = sets * (roles - k + 1) / k;
        total += sets;
    }
    total
}

fn role_searches(
    contract: &Value,
    guarantees: &[Guarantee<'_>],
    graph: &Dependencies<'_>,
) -> Result<Vec<RoleSearch>, String> {
    if guarantees.len() > MAX_GUARANTEES {
        return Err(format!(
            "guarantees: too many guarantees ({}; at most {MAX_GUARANTEES})",
            guarantees.len()
        ));
    }
    if guarantees.is_empty() {
        return Ok(vec![]);
    }
    let inherited: Vec<_> = entries(&contract["roles"])
        .filter(|(role, _)| !access::external_role(contract, role))
        .map(|(role, _)| (role, access::effective(contract, std::slice::from_ref(role))))
        .collect();
    let channel_roles = entries(&contract["roles"]).filter(|(role, _)| access::external_role(contract, role)).count();
    let system_actors =
        connector_actors(contract).len() + entries(&contract["automations"]).count();
    let mut inspections = 0usize;
    guarantees.iter().map(|guarantee| {
        let sources = role_sources(contract, guarantee, graph);
        let includes_empty = guarantee.includes_roles(&BTreeSet::new());
        let mut roles = Vec::new();
        let mut scope_only = Vec::new();
        let mut union = Vec::new();
        for (role, effective) in &inherited {
            let selected = guarantee.includes_roles(effective);
            if sources.all || effective.iter().any(|name| sources.names.contains(name.as_str())) {
                roles.push((*role).clone());
                // For an exclusion, adding even one excluded role would put the
                // entire union outside the scope of the guarantee.
                if !includes_empty || selected {
                    union.push((*role).clone());
                }
            } else if !includes_empty && selected {
                scope_only.push((*role).clone());
            }
        }
        let n = roles.len();
        if n > MAX_RELEVANT_ROLES {
            return Err(format!(
                "guarantees: too many roles to check ({n} relevant roles; at most {MAX_RELEVANT_ROLES}) in `{}`",
                guarantee.id
            ));
        }
        let union = (n > EXACT_ROLES).then_some(union);
        let size = witness_size(n);
        let sets = role_set_count(n, size) + usize::from(union.is_some());
        let scope_sets = if scope_only.is_empty() {
            0
        } else {
            let size = if n <= EXACT_ROLES { size } else { size - 1 };
            role_set_count(n, size).saturating_mul(scope_only.len())
        };
        let vias = VIAS.into_iter().filter(|&via| guarantee.includes_via(via)).count();
        inspections = inspections.saturating_add(sets.saturating_add(scope_sets).saturating_mul(vias));
        if guarantee.includes_via(Via::Mcp) {
            inspections = inspections.saturating_add(channel_roles);
        }
        if guarantee.includes_via(Via::System) {
            inspections = inspections.saturating_add(system_actors);
        }
        if inspections > MAX_INSPECTIONS {
            return Err(format!(
                "guarantees: too many role inspections (at most {MAX_INSPECTIONS} per contract)"
            ));
        }
        Ok(RoleSearch { roles, scope_only, union })
    }).collect()
}

fn role_sets(
    roles: &[String],
    size: usize,
    assigned: &mut Vec<String>,
    inspect: &mut impl FnMut(&[String]),
) {
    inspect(assigned);
    if size > 0 {
        for (i, role) in roles.iter().enumerate() {
            assigned.push(role.clone());
            role_sets(&roles[i + 1..], size - 1, assigned, inspect);
            assigned.pop();
        }
    }
}

fn inspect_actor(
    guarantee: &Guarantee<'_>,
    graph: &Dependencies<'_>,
    p: &Permissions<'_>,
    out: &mut Findings,
) -> bool {
    let actor = p.actor;
    if !guarantee.includes_via(actor.via) || !guarantee.includes_roles(&p.roles) {
        return false;
    }
    let audience = Audience::new(actor, p.combined);
    for &action in &guarantee.actions {
        for (mechanism, mut proofs) in actions_for(p, action, graph, true) {
            if p.combined {
                proofs = conditional(proofs, "those permissions can be combined in one account");
            }
            out.entry(Route {
                audience: audience.clone(),
                via: actor.via.as_str(),
                action: action.text(),
                mechanism,
            })
            .or_default()
            .extend(proofs);
        }
    }
    true
}

fn evaluate(
    contract: &Value,
    guarantee: &Guarantee<'_>,
    graph: &Dependencies<'_>,
    search: &RoleSearch,
) -> Findings {
    let mut out = Findings::new();
    for via in VIAS.into_iter().filter(|&via| guarantee.includes_via(via)) {
        let mut inspect = |roles: &[String], combined| {
            let shape = actor(roles, via);
            let p = Permissions::new(contract, &shape, combined);
            if !inspect_actor(guarantee, graph, &p, &mut out)
                && (combined || search.roles.len() <= EXACT_ROLES || roles.len() < MAX_WITNESS)
            {
                // A positive selector can need one role that contributes no grants.
                // Exclusions are checked on the actor's entire effective role set.
                for role in &search.scope_only {
                    let mut shape = shape.clone();
                    shape.roles.push(role.clone());
                    let p = Permissions::new(contract, &shape, combined);
                    inspect_actor(guarantee, graph, &p, &mut out);
                    if combined {
                        break;
                    }
                }
            }
        };
        // The ordinary grants are monotone and each check needs only one role.
        // A move has at most five such checks (transition, stage read and write,
        // update, and read), leaving a sixth role for a positive audience selector.
        // Guards testing several roles at once can need a larger witness. The
        // union check leaves those guards and complex linked visibility conditional.
        let size = witness_size(search.roles.len());
        role_sets(&search.roles, size, &mut Vec::new(), &mut |roles| inspect(roles, false));
        if let Some(roles) = search.union.as_ref().filter(|roles| roles.len() > size) {
            inspect(roles, true);
        }
    }
    if guarantee.includes_via(Via::Mcp) {
        for (role, _) in entries(&contract["roles"]).filter(|(role, _)| access::external_role(contract, role)) {
            let channel = channel_actor(std::slice::from_ref(role));
            let p = Permissions::new(contract, &channel, false);
            inspect_actor(guarantee, graph, &p, &mut out);
        }
    }
    for internal in connector_actors(contract).into_iter().chain(
        entries(&contract["automations"]).map(|(name, d)| crate::automations::actor(name, d)),
    ) {
        let p = Permissions::new(contract, &internal, false);
        inspect_actor(guarantee, graph, &p, &mut out);
    }

    // phase 2: follow automation triggers and see through exports, documents,
    // email templates, views and copies made by creates.
    out
}

fn human_path(proof: &Proof) -> Path {
    let mut path = proof.steps.clone();
    path.extend(proof.conditions.iter().map(|c| format!("Only when {c}")));
    path
}

fn display_paths<'a>(findings: impl IntoIterator<Item = (&'a Route, &'a Proof)>) -> Vec<Path> {
    // Read grants that merely enable an update or delete are interchangeable
    // for display. Keep the action's own conditions and choose a read witness.
    let mut witnesses = BTreeMap::new();
    for (route, proof) in findings {
        let read = proof.read.as_ref();
        let steps: Vec<_> = proof
            .steps
            .iter()
            .enumerate()
            .filter_map(|(i, step)| (!read.is_some_and(|r| r.step == i)).then_some(step))
            .collect();
        let conditions: Vec<_> = proof
            .conditions
            .iter()
            .filter(|c| !read.is_some_and(|r| r.conditions.contains(*c)))
            .collect();
        let read_conditions = read.map_or(0, |r| r.conditions.len());
        let witness = (read_conditions, proof);
        let best = witnesses.entry((route, steps, conditions)).or_insert(witness);
        *best = (*best).min(witness);
    }

    let mut groups = BTreeMap::<_, BTreeMap<&Audience, BTreeSet<&str>>>::new();
    for ((route, _, _), (_, proof)) in witnesses {
        groups
            .entry((!proof.conditions.is_empty(), &route.action, human_path(proof)))
            .or_default()
            .entry(&route.audience)
            .or_default()
            .insert(route.via);
    }

    let mut paths = BTreeSet::new();
    for ((conditional, action, steps), audiences) in groups {
        for (audience, vias) in &audiences {
            let mut audience_text = audience.text();
            if !matches!(audience, Audience::System(..)) {
                let vias: Vec<_> = [Via::Screen, Via::Api, Via::Mcp]
                    .into_iter()
                    .map(Via::as_str)
                    .filter(|via| {
                        vias.contains(via) && !audience.has_smaller_witness(via, &audiences)
                    })
                    .collect();
                match vias.len() {
                    0 => continue,
                    n if n == VIAS.len() => {}
                    _ => audience_text.push_str(&format!(" (via {})", vias.join(", "))),
                }
            }
            let mut path = vec![format!("{audience_text} can {action}")];
            path.extend(steps.iter().cloned());
            paths.insert((conditional, path));
        }
    }
    paths.into_iter().map(|(_, path)| path).collect()
}

fn status(findings: &Findings) -> Status {
    if findings.is_empty() {
        return Status::Holds;
    }
    let broken = findings.values().flatten().any(|proof| proof.conditions.is_empty());
    let paths = display_paths(
        findings.iter().flat_map(|(route, proofs)| proofs.iter().map(move |proof| (route, proof))),
    );
    if broken {
        Status::Broken(paths)
    } else {
        Status::Conditional(paths)
    }
}

fn path_preview(paths: &[Path]) -> (&[Path], usize) {
    let shown = paths.len().min(DISPLAYED_PATHS);
    (&paths[..shown], paths.len() - shown)
}

fn path_message(paths: &[Path]) -> String {
    let (shown, more) = path_preview(paths);
    let mut lines: Vec<_> = shown.iter().map(|path| path.join(" → ")).collect();
    if more > 0 {
        lines.push(format!("and {more} more ways"));
    }
    lines.join("; ")
}

fn definitions(contract: &Value) -> impl Iterator<Item = Guarantee<'_>> {
    list(&contract["guarantees"]).iter().filter_map(|d| declared(contract, d).ok())
}

/// Check a validated contract without consulting any stored records or users.
pub fn check(contract: &Value) -> Vec<Outcome> {
    if list(&contract["guarantees"]).is_empty() {
        return vec![];
    }
    let graph = dependencies(contract);
    let definitions: Vec<_> = definitions(contract).collect();
    let Ok(searches) = role_searches(contract, &definitions, &graph) else {
        return vec![];
    };
    access::with_shared_memo(contract, || {
        definitions
            .into_iter()
            .zip(searches)
            .map(|(g, search)| Outcome {
                id: g.id.into(),
                says: g.says.into(),
                status: status(&evaluate(contract, &g, &graph, &search)),
            })
            .collect()
    })
}

#[derive(Default)]
pub(crate) struct Review {
    pub outcomes: Vec<Outcome>,
    pub edits: Vec<String>,
    pub already_true: Vec<String>,
    broken: Vec<String>,
    invalid: Option<String>,
}

impl Review {
    pub fn enforce(&self) -> Result<(), ApiErr> {
        if let Some(error) = &self.invalid {
            Err((422, "invalid_contract", error.clone(), Some("contract".into())))
        } else if self.broken.is_empty() {
            Ok(())
        } else {
            Err((422, "guarantee_broken", self.broken.join("\n"), Some("guarantees".into())))
        }
    }

    pub fn report(&self) -> (Vec<Value>, String) {
        let (mut holds, mut conditional, mut broken) = (0, 0, 0);
        let items = self
            .outcomes
            .iter()
            .map(|outcome| {
                let (status, paths) = match &outcome.status {
                    Status::Holds => {
                        holds += 1;
                        ("holds", &[][..])
                    }
                    Status::Conditional(paths) => {
                        conditional += 1;
                        ("conditional", paths.as_slice())
                    }
                    Status::Broken(paths) => {
                        broken += 1;
                        ("broken", paths.as_slice())
                    }
                };
                let (paths, more) = path_preview(paths);
                json!({"id": outcome.id, "says": outcome.says, "status": status, "paths": paths, "more": more})
            })
            .collect();
        (items, format!("{holds} hold · {conditional} holds only when · {broken} broken"))
    }
}

pub(crate) fn review(old: &Value, new: &Value) -> Review {
    let mut review = Review::default();
    if list(&old["guarantees"]).is_empty() && list(&new["guarantees"]).is_empty() {
        return review;
    }
    let old_defs: Vec<_> = definitions(old).collect();
    let new_defs: Vec<_> = definitions(new).collect();
    let new_by_id: BTreeMap<_, _> = new_defs.iter().map(|g| (g.id, g)).collect();
    let old_by_id: BTreeMap<_, _> = old_defs.iter().enumerate().map(|(i, g)| (g.id, i)).collect();
    for (id, &index) in &old_by_id {
        let before = &old_defs[index];
        match new_by_id.get(id) {
            None => review.edits.push(format!("Removes guarantee: {}", before.says)),
            Some(after) if before.definition != after.definition => {
                review.edits.push(format!("Changes guarantee: {} → {}", before.says, after.says))
            }
            _ => {}
        }
    }
    let old_graph = dependencies(old);
    let new_graph = dependencies(new);
    let new_searches = match role_searches(new, &new_defs, &new_graph) {
        Ok(searches) => searches,
        Err(error) => {
            review.invalid = Some(error);
            return review;
        }
    };
    let old_searches = role_searches(old, &old_defs, &old_graph).unwrap_or_default();
    for (g, search) in new_defs.into_iter().zip(new_searches) {
        let findings = access::with_shared_memo(new, || evaluate(new, &g, &new_graph, &search));
        let status = status(&findings);
        if matches!(status, Status::Broken(_)) {
            let old_index = old_by_id.get(g.id).copied();
            let previous = old_index
                .and_then(|i| old_searches.get(i).map(|s| (i, s)))
                .map(|(i, search)| {
                    access::with_shared_memo(old, || {
                        evaluate(old, &old_defs[i], &old_graph, search)
                    })
                })
                .unwrap_or_default();
            let was_broken = previous.values().flatten().any(|p| p.conditions.is_empty());
            let mut already = Vec::new();
            let mut worse = Vec::new();
            let mut rechecked = BTreeMap::new();
            for (route, proofs) in &findings {
                if route.audience == Audience::Combination {
                    continue;
                }
                let mut previous_proofs = previous.get(route);
                // Roles irrelevant to the old guarantee may become relevant to
                // the new one. Replay that actor on the old contract so a new
                // witness shape alone cannot turn a standing break into a refusal.
                if previous_proofs.is_none() {
                    if let (Some(index), Audience::Roles(roles)) = (old_index, &route.audience) {
                        let checked = rechecked.entry((roles, route.via)).or_insert_with(|| {
                            let via = VIAS.into_iter().find(|v| v.as_str() == route.via).unwrap();
                            let roles: Vec<_> = roles.iter().cloned().collect();
                            let mut checked = Findings::new();
                            let shape = if roles.iter().any(|r| access::external_role(old, r)) {
                                if roles.len() != 1 || via != Via::Mcp {
                                    return checked;
                                }
                                channel_actor(&roles)
                            } else {
                                actor(&roles, via)
                            };
                            let p = Permissions::new(old, &shape, false);
                            inspect_actor(&old_defs[index], &old_graph, &p, &mut checked);
                            checked
                        });
                        previous_proofs = checked.get(route);
                    }
                }
                for proof in proofs {
                    let existing = previous_proofs.is_some_and(|old| {
                        old.iter().any(|before| before.conditions.is_subset(&proof.conditions))
                    });
                    if existing {
                        if proof.conditions.is_empty() {
                            already.push((route, proof));
                        }
                    } else if was_broken || proof.conditions.is_empty() {
                        worse.push((route, proof));
                    }
                }
            }
            if !already.is_empty() {
                review.already_true.push(format!(
                    "Broken guarantee: {} — {}",
                    g.says,
                    path_message(&display_paths(already))
                ));
            }
            if !worse.is_empty() {
                review.broken.push(format!(
                    "{} — {}",
                    g.says,
                    path_message(&display_paths(worse))
                ));
            }
        }
        review.outcomes.push(Outcome { id: g.id.into(), says: g.says.into(), status });
    }
    review
}

mod diff;
pub(crate) use diff::access_changes;
pub use diff::access_diff;

#[cfg(test)]
mod tests;
