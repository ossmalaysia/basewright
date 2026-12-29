//! Contract-defined roles and access rules (spec §8.3, simplified).
//!
//! ```yaml
//! roles:
//!   sales:   { title: Sales }
//!   manager: { title: Sales manager, inherits: [sales] }
//! entities:
//!   Deal:
//!     fields:
//!       owner: { type: user, default: current_user }
//!       cost:  { type: money, read: [manager], write: [manager] }
//!     access:
//!       - { roles: [sales],   allow: [read, create, update], where: "owner == user.name" }
//!       - { roles: [manager], allow: [all] }
//! ```
//!
//! - An entity with an `access` list is closed by default: a person may do
//!   something only if one of their roles has a rule that allows the action and
//!   whose `where` is true for the record. An entity without `access` is open to
//!   everyone who can sign in.
//! - Admins (and trusted local tools) see and do everything.
//! - Every check fails closed: a rule that cannot be evaluated denies.
//!
//! **Rules that read through a link.** A `where` may read a stored field of a
//! linked record, up to `lookups::MAX_HOPS` links away:
//!
//! ```yaml
//! Job:
//!   access:
//!     - { roles: [tech], allow: [read, update],
//!         where: "account.owner.login == user.name || account.backup.login == user.name" }
//! ```
//!
//! - The linked records are read as stored, with the server's rights: the
//!   person need not be able to read them, and none of their values is ever
//!   returned. The rule's yes or no only decides access.
//! - An empty link, or one pointing at no record, reads `null` at every field
//!   (so `account.owner.login == user.name` is false, and the other half of an
//!   `||` still decides).
//! - Only stored fields, never computed values or totals, of a linked record;
//!   never a field with a `read` list (the answer would tell something about
//!   it); never back through an entity already on the path (no loops). The
//!   contract check refuses anything else.
//! - Every check takes a `Links`, which reads each linked record once per
//!   operation; a list loads them a link at a time for all its rows (`IN`
//!   queries by id, `prefetch`), never one query per row.
//! - The walk that decides which values a person may see (`hidden`) treats a
//!   lookup or a rollup over an entity they cannot read in full as visible
//!   only when reading one record provably means they can read the other: the
//!   linked entity's rule is the same condition seen from the other side
//!   (`reaches`). Otherwise it stays hidden, as before.
use crate::auth::Actor;
use crate::db::Db;
use basewright_expr::{Expr, Kind, LINKS_KEY};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

pub const ACTIONS: [&str; 4] = ["read", "create", "update", "delete"];

fn role_defs(contract: &Value) -> Option<&Map<String, Value>> {
    contract.get("roles").and_then(|r| r.as_object())
}

/// The roles a person effectively has: their own plus everything those inherit.
pub fn effective(contract: &Value, roles: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(defs) = role_defs(contract) else { return out };
    let mut todo: Vec<String> = roles.iter().filter(|r| defs.contains_key(*r)).cloned().collect();
    while let Some(r) = todo.pop() {
        if !out.insert(r.clone()) {
            continue;
        }
        for i in defs.get(&r).and_then(|d| d.get("inherits")).and_then(|i| i.as_array()).into_iter().flatten() {
            if let Some(i) = i.as_str().filter(|i| defs.contains_key(*i)) {
                todo.push(i.to_string());
            }
        }
    }
    out
}

/// External roles only take effect for a channel actor holding exactly one.
pub fn external_role(contract: &Value, role: &str) -> bool {
    contract["roles"][role]["external"].as_bool() == Some(true)
}

pub fn actor_roles(contract: &Value, actor: &Actor) -> BTreeSet<String> {
    if actor.external.is_some() {
        return match actor.roles.as_slice() {
            [role] if external_role(contract, role) => [role.clone()].into(),
            _ => BTreeSet::new(),
        };
    }
    effective(contract, &actor.roles).into_iter().filter(|r| !external_role(contract, r)).collect()
}

fn unrestricted(actor: &Actor) -> bool {
    actor.all_data && actor.external.is_none()
}

fn names(v: Option<&Value>) -> Vec<&str> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

fn holds(mine: &BTreeSet<String>, wanted: &[&str]) -> bool {
    wanted.iter().any(|w| mine.contains(*w))
}

/// The access rules of an entity that give someone holding `mine` the right to
/// `action` (each may still have a `where`). `None` means the entity has no
/// access rules and is open to internal actors.
pub(crate) fn granting<'a>(edef: &'a Value, mine: &BTreeSet<String>, actor: &Actor, action: &str) -> Option<Vec<&'a Value>> {
    let Some(rules) = edef.get("access").and_then(Value::as_array) else {
        return actor.external.as_ref().map(|_| vec![]);
    };
    Some(
        rules
            .iter()
            .filter(|rule| {
                let allow = names(rule.get("allow"));
                actor.external.as_ref().is_none_or(|e| e.subject_id.is_some() || rule["public"].as_bool() == Some(true))
                    && holds(mine, &names(rule.get("roles"))) && (allow.contains(&action) || allow.contains(&"all"))
            })
            .collect(),
    )
}

/// Would showing this expression, or a value worked out from it, give away one
/// of the `hidden` fields? `hidden` holds field names and, for values read
/// through a link, whole paths (`customer.credit_limit`; see `hidden_paths`).
/// An expression that cannot be read is assumed to.
pub fn expr_reveals(src: &str, hidden: &BTreeSet<String>) -> bool {
    basewright_expr::parse(src)
        .map(|x| basewright_expr::paths(&x).iter().any(|p| (1..=p.len()).any(|k| hidden.contains(&p[..k].join(".")))))
        .unwrap_or(true)
}

/// The caller's identity for a move guard. The agent's name (`current_client`) is left out on
/// purpose: an OAuth client chooses its own name, so it is a label for people, never a permission.
pub fn user_binding(contract: &Value, actor: &Actor) -> Value {
    user_value(actor, &actor_roles(contract, actor))
}

fn user_value(actor: &Actor, mine: &BTreeSet<String>) -> Value {
    json!({
        "name": actor.name, "via": actor.via.as_str(), "roles": mine.iter().collect::<Vec<_>>(),
        "subject": actor.external.as_ref().and_then(|e| e.subject_id.as_deref()),
        "mailbox": actor.mailbox.as_ref().map(|m| m.first()),
        "mailboxes": actor.mailbox.iter().flat_map(|m| m.iter()).collect::<Vec<_>>(),
        "send_from": actor.send_from,
    })
}

fn mailbox_fields(edef: &Value) -> impl Iterator<Item = &str> {
    edef["fields"].as_object().into_iter().flatten()
        .filter(|(_, field)| field["from"] == "mailboxes")
        .map(|(name, _)| name.as_str())
}

fn mailbox_scoped(edef: &Value, actor: &Actor) -> bool {
    actor.mailbox.is_some() && crate::connectors::mail_source(edef) && mailbox_fields(edef).next().is_some()
}

fn mailbox_visible(edef: &Value, actor: &Actor, record: &Value) -> bool {
    if !mailbox_scoped(edef, actor) {
        return true;
    }
    let addresses = actor.mailbox.as_ref().unwrap();
    mailbox_fields(edef).filter_map(|field| record[field].as_str())
        .flat_map(|joined| joined.split(','))
        .any(|entry| addresses.contains(entry.trim()))
}

/// May this person perform `action` on this record? Reads the records a rule
/// follows a link to through a fresh `Links`; use `can_with` to share one.
pub fn can(db: &Db, contract: &Value, edef: &Value, actor: &Actor, action: &str, record: &Value) -> bool {
    can_with(&Links::new(db, contract), edef, actor, action, record)
}

/// `can`, reading linked records through `links` (kept for one operation).
pub fn can_with(links: &Links, edef: &Value, actor: &Actor, action: &str, record: &Value) -> bool {
    if !mailbox_visible(edef, actor, record) {
        return false;
    }
    if unrestricted(actor) {
        return true;
    }
    let mine = actor_roles(links.contract, actor);
    if action == "read" && links.saved_hidden(record).is_some() {
        return granting(edef, &mine, actor, action).is_none_or(|rules| rules.iter().any(|rule|
            links.rule_matches(edef, actor, &mine, record, rule)));
    }
    let plan = links.plan(edef, &mine, actor, action);
    allows(&plan, links, edef, actor, &mine, record)
}

fn allows(plan: &Plan, links: &Links, edef: &Value, actor: &Actor, mine: &BTreeSet<String>, record: &Value) -> bool {
    let Plan::Rules { conditions, needed } = plan else { return true };
    let mut bindings = basewright_engine::bindings(edef, record);
    if let Some(o) = bindings.as_object_mut() {
        // never linked records that a stored or posted record carries itself
        o.remove(LINKS_KEY);
        o.insert("user".into(), user_value(actor, mine));
    }
    let mut attached = false;
    for condition in conditions {
        if links.saved_hidden(record).is_some_and(|hidden| {
            basewright_expr::paths(&condition.expr).iter().any(|path| {
                let field = &path[0];
                field != "user" && (record.get(field).is_none() || hidden.contains(field))
            })
        }) {
            continue;
        }
        if condition.linked && !attached {
            // a linked record that could not be read: no condition that needs one grants
            let Some(found) = links.for_record(record, needed, actor) else { return false };
            if let Some(o) = bindings.as_object_mut() {
                o.insert(LINKS_KEY.into(), Value::Object(found));
            }
            attached = true;
        }
        // only an explicit `true` grants access
        let bound;
        let e = if condition.subject {
            bound = links.bind_subject(actor, &condition.expr);
            &bound
        } else {
            &condition.expr
        };
        if basewright_expr::eval(e, &bindings).ok() == Some(Value::Bool(true)) {
            return true;
        }
    }
    false
}

/// How one entity's rules decide one action for one set of roles, worked
/// out once per `Links`.
enum Plan {
    /// No access rules, or a rule with no condition: every record.
    All,
    /// The conditions that may grant (those reading only the record first,
    /// each with whether it reads through a link), and the linked records
    /// they read. A `where` that is not text or does not parse is left out:
    /// it never grants.
    Rules { conditions: Vec<Condition>, needed: Vec<(Vec<String>, String)> },
}

struct Condition {
    expr: Expr,
    linked: bool,
    subject: bool,
}

fn plan_for(contract: &Value, edef: &Value, mine: &BTreeSet<String>, actor: &Actor, action: &str) -> Plan {
    let Some(rules) = granting(edef, mine, actor, action) else { return Plan::All };
    if rules.iter().any(|r| r.get("where").is_none()) {
        return Plan::All;
    }
    let wheres: Vec<&str> = rules.iter().filter_map(|r| r.get("where").and_then(|w| w.as_str())).collect();
    conditional(contract, edef, &wheres)
}

fn conditional(contract: &Value, edef: &Value, wheres: &[&str]) -> Plan {
    let mut conditions: Vec<_> = wheres
        .iter()
        .filter_map(|w| basewright_expr::parse(w).ok())
        .map(|e| {
            let linked = !link_paths(&e).is_empty();
            let subject = basewright_expr::paths(&e).iter().any(|p| subject_path(p));
            Condition { expr: e, linked, subject }
        })
        .collect();
    conditions.sort_by_key(|condition| condition.linked);
    Plan::Rules { conditions, needed: needs(contract, edef, wheres.iter().copied()) }
}

/// The records of `items` this person may read, loading what their rules
/// read through links for all of them at once.
pub fn readable(links: &Links, edef: &Value, actor: &Actor, items: Vec<Value>) -> Vec<Value> {
    links.prefetch(edef, actor, "read", &items);
    items.into_iter().filter(|r| can_with(links, edef, actor, "read", r)).collect()
}

/// The paths of an expression that read through a link (`account.owner.login`);
/// `user.name` is the person, not a link.
fn link_paths(e: &Expr) -> Vec<Vec<String>> {
    basewright_expr::paths(e).into_iter().filter(|p| p.len() > 1 && p[0] != "user").collect()
}

fn subject_path(path: &[String]) -> bool {
    path.len() >= 2 && path[0] == "user" && path[1] == "subject"
}

/// Does this access condition read through a link?
pub fn reads_links(src: &str) -> bool {
    basewright_expr::parse(src).map(|e| !link_paths(&e).is_empty()).unwrap_or(false)
}

/// The linked records some access rules read: each as the path that leads to
/// it and its entity, shortest first. A path that cannot be followed is left
/// out, so the rule reading it fails and denies.
fn needs<'a>(contract: &Value, edef: &Value, wheres: impl Iterator<Item = &'a str>) -> Vec<(Vec<String>, String)> {
    let mut out: Vec<(Vec<String>, String)> = vec![];
    for w in wheres {
        let Ok(e) = basewright_expr::parse(w) else { continue };
        for p in link_paths(&e) {
            let mut def = edef;
            for k in 1..p.len().min(crate::lookups::MAX_HOPS + 1) {
                let Some(target) = crate::lookups::ref_target(def, &p[k - 1]) else { break };
                let Some(tdef) = contract.get("entities").and_then(|x| x.get(target)) else { break };
                let pre = p[..k].to_vec();
                if !out.iter().any(|(x, _)| *x == pre) {
                    out.push((pre, target.to_string()));
                }
                def = tdef;
            }
        }
    }
    out.sort_by_key(|(p, _)| p.len());
    out
}

type PlanKey = (usize, String, Vec<String>, Option<bool>);
pub(crate) type RecordSnapshot = BTreeMap<String, BTreeMap<String, Value>>;

/// Linked records that access rules read, for one operation: each read once,
/// as stored, with the server's rights. Never kept across a write.
pub struct Links<'a> {
    db: Option<&'a Db>,
    snapshot: Option<&'a RecordSnapshot>,
    loader: Option<&'a crate::lookups::Loader<'a>>,
    saved_read: Option<(&'a Value, &'a BTreeSet<String>)>,
    pub contract: &'a Value,
    /// `None`: no such record.
    cache: RefCell<HashMap<(String, String), Option<Value>>>,
    /// Plans by entity definition (its address: the contract is borrowed for
    /// as long as this lives), action, roles and external subject state.
    plans: RefCell<HashMap<PlanKey, Rc<Plan>>>,
    rules: RefCell<HashMap<usize, Rc<Plan>>>,
}

/// How many ids one `IN (...)` query asks for.
const CHUNK: usize = 100;

impl<'a> Links<'a> {
    pub fn new(db: &'a Db, contract: &'a Value) -> Links<'a> {
        Links { db: Some(db), ..Self::without_db(contract) }
    }

    fn without_db(contract: &'a Value) -> Self {
        Links { db: None, snapshot: None, loader: None, saved_read: None, contract, cache: RefCell::new(HashMap::new()), plans: RefCell::new(HashMap::new()), rules: RefCell::new(HashMap::new()) }
    }

    /// Resolve rule links against the records of a completed practice run.
    pub(crate) fn from_snapshot(contract: &'a Value, records: &'a RecordSnapshot) -> Self {
        Self { snapshot: Some(records), ..Self::without_db(contract) }
    }

    /// A record condition with the same bindings as an access `where`.
    /// Applies even to an administrator.
    pub(crate) fn condition<'b>(&'b self, edef: &'b Value, actor: &'b Actor, src: &str) -> impl Fn(&Value) -> bool + 'b {
        let plan = conditional(self.contract, edef, &[src]);
        let mine = actor_roles(self.contract, actor);
        move |record| allows(&plan, self, edef, actor, &mine, record)
    }

    pub(crate) fn with_loader(loader: &'a crate::lookups::Loader<'a>) -> Self {
        Self { loader: Some(loader), ..Self::new(loader.db, loader.contract) }
    }

    /// Read rules for a deleted record can only use inputs the copy kept.
    /// Records reached through its links still come from the database.
    pub(crate) fn with_saved_record(loader: &'a crate::lookups::Loader<'a>, record: &'a Value, hidden: &'a BTreeSet<String>) -> Self {
        Self { saved_read: Some((record, hidden)), ..Self::with_loader(loader) }
    }

    fn saved_hidden(&self, record: &Value) -> Option<&BTreeSet<String>> {
        self.saved_read.filter(|(saved, _)| std::ptr::eq(*saved, record)).map(|(_, hidden)| hidden)
    }

    /// Links that read no database: every linked record is missing unless
    /// `know` gave it. For tests only: a missing record reads null, which a
    /// `!=` rule takes as a yes.
    #[cfg(test)]
    pub fn none(contract: &'a Value) -> Links<'a> {
        Self::without_db(contract)
    }

    fn plan(&self, edef: &Value, mine: &BTreeSet<String>, actor: &Actor, action: &str) -> Rc<Plan> {
        let key = (edef as *const Value as usize, action.to_string(), mine.iter().cloned().collect(), actor.external.as_ref().map(|e| e.subject_id.is_some()));
        if let Some(p) = self.plans.borrow().get(&key) {
            return p.clone();
        }
        let p = Rc::new(plan_for(self.contract, edef, mine, actor, action));
        self.plans.borrow_mut().insert(key, p.clone());
        p
    }

    fn rule_plan(&self, edef: &Value, rule: &Value, src: &str) -> Rc<Plan> {
        let key = rule as *const Value as usize;
        if let Some(plan) = self.rules.borrow().get(&key) {
            return plan.clone();
        }
        let plan = Rc::new(conditional(self.contract, edef, &[src]));
        self.rules.borrow_mut().insert(key, plan.clone());
        plan
    }

    fn rule_matches(&self, edef: &Value, actor: &Actor, roles: &BTreeSet<String>, record: &Value, rule: &Value) -> bool {
        rule.get("where").is_none_or(|w| w.as_str().is_some_and(|src| {
            let plan = self.rule_plan(edef, rule, src);
            allows(&plan, self, edef, actor, roles, record)
        }))
    }

    /// Takes this record of `ent` as stored (tests only).
    #[cfg(test)]
    pub fn know(&self, ent: &str, rec: Value) {
        if let Some(id) = rec.get("id").and_then(|i| i.as_str()).map(String::from) {
            self.cache.borrow_mut().insert((ent.to_string(), id), Some(rec));
        }
    }

    /// Reads, a link at a time and many ids per query, every linked record
    /// that the rules giving `action` to this person read for `records`.
    pub fn prefetch(&self, edef: &Value, actor: &Actor, action: &str, records: &[Value]) {
        if unrestricted(actor) || self.db.is_none() {
            return;
        }
        let plan = self.plan(edef, &actor_roles(self.contract, actor), actor, action);
        // every record, or no condition that reads through a link: nothing to read
        let Plan::Rules { conditions, needed } = plan.as_ref() else { return };
        if conditions.iter().any(|c| c.linked) {
            self.prefetch_needed(needed, records);
        }
    }

    pub(crate) fn prefetch_field_rules(&self, edef: &Value, grants: &FieldRules, records: &[Value]) {
        for rule in &grants.rules {
            if let Some(src) = rule["where"].as_str() {
                if let Plan::Rules { needed, .. } = self.rule_plan(edef, rule, src).as_ref() {
                    self.prefetch_needed(needed, records);
                }
            }
        }
    }

    fn prefetch_needed(&self, needed: &[(Vec<String>, String)], records: &[Value]) {
        // the ids found at each path, a link at a time
        let mut at: HashMap<Vec<String>, BTreeSet<String>> = HashMap::new();
        for (pre, target) in needed {
            let seg = &pre[pre.len() - 1];
            let mut ids = BTreeSet::new();
            if pre.len() == 1 {
                for r in records {
                    if let Some(id) = r.get(seg).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        ids.insert(id.to_string());
                    }
                }
            } else {
                let parent = &pre[..pre.len() - 1];
                let Some((_, pent)) = needed.iter().find(|(p, _)| p.as_slice() == parent) else { continue };
                for pid in at.get(parent).into_iter().flatten() {
                    let rec = self.loader.and_then(|loader| loader.known_record(pent, pid))
                        .or_else(|| self.cache.borrow().get(&(pent.clone(), pid.clone())).cloned());
                    if let Some(Some(rec)) = rec {
                        if let Some(id) = rec.get(seg).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                            ids.insert(id.to_string());
                        }
                    }
                }
            }
            self.load(target, &ids);
            at.insert(pre.clone(), ids);
        }
    }

    /// Reads the records of `ent` with these ids that are not read yet. A
    /// read that fails leaves them unknown, so a check needing one denies
    /// (never "no such record", which a `!=` rule would take as a yes).
    pub(crate) fn load(&self, ent: &str, ids: &BTreeSet<String>) {
        let Some(db) = self.db else { return };
        let missing: Vec<String> = {
            let cache = self.cache.borrow();
            ids.iter().filter(|i| !cache.contains_key(&(ent.to_string(), (*i).clone()))
                && self.loader.is_none_or(|loader| loader.known_record(ent, i).is_none())).cloned().collect()
        };
        for chunk in missing.chunks(CHUNK) {
            let Ok(found) = read_ids(db, ent, chunk) else { continue };
            let mut cache = self.cache.borrow_mut();
            for id in chunk {
                cache.insert((ent.to_string(), id.clone()), None);
            }
            for r in found {
                if let Some(id) = r.get("id").and_then(|i| i.as_str()).map(String::from) {
                    cache.insert((ent.to_string(), id), Some(r));
                }
            }
        }
    }

    /// Record `id` of `ent` as stored (`None`: no such record), read once;
    /// `Err` when it could not be read.
    pub(crate) fn get(&self, ent: &str, id: &str) -> Result<Option<Value>, ()> {
        if let Some(record) = self.loader.and_then(|loader| loader.known_record(ent, id)) {
            return Ok(record);
        }
        if let Some(snapshot) = self.snapshot {
            return Ok(snapshot.get(ent).and_then(|rows| rows.get(id)).cloned());
        }
        let key = (ent.to_string(), id.to_string());
        let known = self.cache.borrow().contains_key(&key);
        if !known {
            self.load(ent, &[id.to_string()].into());
        }
        match self.cache.borrow().get(&key) {
            Some(v) => Ok(v.clone()),
            // without a database (tests), only what `know` gave exists
            None if self.db.is_none() => Ok(None),
            None => Err(()),
        }
    }

    /// A projected row can lack either an unwritten value or a hidden field.
    /// Fetch the raw rows in a batch only when we need to tell those apart.
    pub(crate) fn prefetch_projection(&self, ent: &str, rows: &[Value], paths: &[Vec<String>]) {
        let ids = rows.iter().filter(|row| paths.iter().any(|p| !projection_has(row, p)))
            .filter_map(|row| row["id"].as_str().map(str::to_owned)).collect();
        self.load(ent, &ids);
    }

    fn subject_value(&self, actor: &Actor, path: &[String]) -> Option<Value> {
        let id = actor.external.as_ref()?.subject_id.as_deref()?;
        if path.is_empty() {
            return Some(json!(id));
        }
        let mut entity = self.contract["external"]["subject_entity"].as_str()?;
        let mut record = self.get(entity, id).ok()??;
        for (index, field) in path.iter().enumerate() {
            let value = record.get(field)?;
            let target = crate::lookups::ref_target(self.contract["entities"].get(entity)?, field);
            if index + 1 == path.len() {
                return (!value.is_null() && (target.is_none() || value.as_str().is_some_and(|id| !id.is_empty()))).then(|| value.clone());
            }
            entity = target?;
            record = self.get(entity, value.as_str()?).ok()??;
        }
        None
    }

    /// Bind subject paths before evaluation or SQL translation. A comparison
    /// with a missing subject never matches, even against a missing record field.
    fn bind_subject(&self, actor: &Actor, expr: &Expr) -> Expr {
        fn bind(expr: &Expr, value: &impl Fn(&[String]) -> Option<Value>) -> Option<Expr> {
            let nested = |e: &Expr| bind(e, value).map(Box::new);
            let kind = match &expr.kind {
                Kind::Path(p) if subject_path(p) => Kind::Lit(value(&p[2..])?),
                Kind::Bin(op, left, right) => Kind::Bin(op.clone(), nested(left)?, nested(right)?),
                Kind::In(left, right) => Kind::In(nested(left)?, nested(right)?),
                Kind::Not(e) => Kind::Not(nested(e)?),
                Kind::Neg(e) => Kind::Neg(nested(e)?),
                Kind::List(items) => Kind::List(items.iter().map(|e| bind(e, value)).collect::<Option<_>>()?),
                Kind::Call(name, args) => Kind::Call(name.clone(), args.iter().map(|e| bind(e, value)).collect::<Option<_>>()?),
                kind => kind.clone(),
            };
            Some(Expr { kind, text: expr.text.clone() })
        }
        if let Kind::Bin(op, left, right) = &expr.kind {
            if op == "&&" || op == "||" {
                return Expr {
                    kind: Kind::Bin(op.clone(), Box::new(self.bind_subject(actor, left)), Box::new(self.bind_subject(actor, right))),
                    text: expr.text.clone(),
                };
            }
        }
        bind(expr, &|p| self.subject_value(actor, p))
            .unwrap_or_else(|| Expr { kind: Kind::Lit(Value::Bool(false)), text: expr.text.clone() })
    }

    /// The linked records `needed` for one record, keyed by the path to each
    /// (`basewright_expr::LINKS_KEY`). A missing one reads `null` at every field.
    /// `None` when one could not be read.
    fn for_record(&self, rec: &Value, needed: &[(Vec<String>, String)], actor: &Actor) -> Option<Map<String, Value>> {
        let mut out = Map::new();
        for (pre, target) in needed {
            let Some(tdef) = self.contract.get("entities").and_then(|e| e.get(target)) else { continue };
            let owner = if pre.len() == 1 { Some(rec) } else { out.get(&pre[..pre.len() - 1].join(".")) };
            let id = owner.and_then(|o| o.get(&pre[pre.len() - 1])).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from);
            let found = match id {
                Some(id) => self.get(target, &id).ok()?,
                None => None,
            };
            let v = match found.filter(|stored| mailbox_visible(tdef, actor, stored)) {
                Some(stored) => {
                    let mut b = basewright_engine::bindings(tdef, &stored);
                    if let Some(o) = b.as_object_mut() {
                        o.remove(LINKS_KEY);
                    }
                    b
                }
                None => nothing(tdef),
            };
            out.insert(pre.join("."), v);
        }
        Some(out)
    }
}

/// Records of `ent` by id, as stored; an error if the database could not
/// answer.
pub(crate) fn read_ids(db: &Db, ent: &str, ids: &[String]) -> Result<Vec<Value>, crate::db::DbErr> {
    let marks: Vec<String> = (1..=ids.len()).map(|i| format!("?{}", i)).collect();
    let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{}\" WHERE id IN ({})", ent, marks.join(", "));
    let mut st = db.prepare(&sql)?;
    let params: Vec<crate::db::Param> = ids.iter().map(crate::db::ToParam::to_param).collect();
    st.query_map(params, |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))?.collect()
}

/// A linked record that is not there: `null` at every field.
fn nothing(tdef: &Value) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), Value::Null);
    for part in ["fields", "computed"] {
        for name in tdef.get(part).and_then(|f| f.as_object()).into_iter().flat_map(|f| f.keys()) {
            o.insert(name.clone(), Value::Null);
        }
    }
    Value::Object(o)
}

/// Could this person ever perform `action` on this entity (ignoring `where`)?
pub fn may_ever(contract: &Value, edef: &Value, actor: &Actor, action: &str) -> bool {
    if unrestricted(actor) {
        return true;
    }
    granting(edef, &actor_roles(contract, actor), actor, action).map(|r| !r.is_empty()).unwrap_or(true)
}

pub(crate) fn field_blocked(contract: &Value, fdef: &Value, actor: &Actor, key: &str) -> bool {
    match fdef.get(key) {
        None => false,
        Some(list) => !unrestricted(actor) && !holds(&actor_roles(contract, actor), &names(Some(list))),
    }
}

/// Fields (and computed fields) this person must never see. A computed field
/// worked out from a hidden value is hidden too, or it would give the value away,
/// and so is one that reads a value through a link they could not read there.
pub fn hidden(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    hidden_at(contract, edef, actor, 0, &mut Memo::default())
}

fn field_is_listed(rule: &Value, field: &str) -> bool {
    names(rule.get("fields")).contains(&field)
}

pub(crate) fn rule_grants_field(rule: &Value, actor: &Actor, field: &str) -> bool {
    (actor.external.is_none() && (rule.get("fields").is_none() || crate::META.contains(&field)))
        || field_is_listed(rule, field)
}

/// The field grants that can apply to this actor and action. Keep one per
/// operation, and use the original record when testing its conditions.
pub(crate) struct FieldRules<'a> {
    rules: Vec<&'a Value>,
    roles: BTreeSet<String>,
}

pub(crate) fn field_rules<'a>(contract: &Value, edef: &'a Value, actor: &Actor, action: &str) -> Option<FieldRules<'a>> {
    if actor.external.is_none() && (unrestricted(actor)
        || !edef["access"].as_array().is_some_and(|rules| rules.iter().any(|r| r.get("fields").is_some())))
    {
        return None;
    }
    let roles = actor_roles(contract, actor);
    let rules = granting(edef, &roles, actor, action).unwrap_or_default();
    if actor.external.is_none() && !rules.iter().any(|r| r.get("fields").is_some()) {
        return None;
    }
    Some(FieldRules { rules, roles })
}

impl FieldRules<'_> {
    /// None means a matching rule grants every field.
    pub(crate) fn allowed(&self, links: &Links, edef: &Value, actor: &Actor, record: &Value) -> Option<BTreeSet<String>> {
        let mut fields = BTreeSet::new();
        for rule in &self.rules {
            if links.rule_matches(edef, actor, &self.roles, record, rule) {
                if actor.external.is_none() && rule.get("fields").is_none() {
                    return None;
                }
                fields.extend(names(rule.get("fields")).into_iter().map(String::from));
            }
        }
        if actor.external.is_none() {
            fields.extend(crate::META.into_iter().map(String::from));
        }
        Some(fields)
    }

    pub(crate) fn project(&self, links: &Links, edef: &Value, actor: &Actor, record: &mut Value) {
        if let Some(fields) = self.allowed(links, edef, actor, record) {
            retain_fields(record, &fields);
        }
    }
}

pub(crate) fn read_rule_fields<'a>(contract: &Value, edef: &'a Value, actor: &Actor) -> BTreeSet<&'a str> {
    granting(edef, &actor_roles(contract, actor), actor, "read").into_iter().flatten()
        .flat_map(|rule| names(rule.get("fields"))).collect()
}

pub(crate) fn may_write_field(contract: &Value, edef: &Value, actor: &Actor, action: &str, field: &str) -> bool {
    actor.external.is_some() || field_rules(contract, edef, actor, action)
        .is_none_or(|rules| rules.rules.iter().any(|rule| rule_grants_field(rule, actor, field)))
}

/// Fields that require a record-level test before they can be used.
pub(crate) fn conditional_fields(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    let Some(grants) = field_rules(contract, edef, actor, "read") else { return BTreeSet::new() };
    ["fields", "computed"].into_iter().flat_map(|part| edef[part].as_object().into_iter().flat_map(|defs| defs.keys()))
        .filter(|field| grants.rules.iter().any(|r| !rule_grants_field(r, actor, field))
            && !grants.rules.iter().any(|r| r.get("where").is_none() && rule_grants_field(r, actor, field)))
        .cloned().collect()
}

pub(crate) fn retain_fields(record: &mut Value, fields: &BTreeSet<String>) {
    if let Some(map) = record.as_object_mut() {
        map.retain(|field, _| field == "id" || fields.contains(field));
    }
}

/// Field visibility on a record whose read access has already been checked.
pub(crate) fn field_visible(links: &Links, edef: &Value, actor: &Actor, record: &Value, field: &str) -> bool {
    if actor.external.is_some() {
        return !hidden(links.contract, edef, actor).contains(field)
            && (field == "id" || field_rules(links.contract, edef, actor, "read")
                .and_then(|rules| rules.allowed(links, edef, actor, record))
                .is_none_or(|fields| fields.contains(field)));
    }
    let path = [field.to_string()];
    if !has_field_grants(links.contract, actor) {
        return !hidden(links.contract, edef, actor).contains(field);
    }
    record_path_visible(links, edef, actor, record, &path, 0, false)
}

/// Whether any record could supply this field. Computed dependencies are
/// checked separately against the concrete inputs that supply their values.
pub(crate) fn possible_hidden(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    if !has_field_grants(contract, actor) {
        return hidden(contract, edef, actor);
    }
    hidden_at(contract, edef, actor, 0, &mut Memo { possible: true, ..Memo::default() })
}

/// Whether evaluating this path can use a limited read rule, including the
/// inputs of computed fields and rollups.
pub(crate) fn path_has_field_grants(contract: &Value, edef: &Value, actor: &Actor, path: &[String]) -> bool {
    if actor.all_data || actor.external.is_some() { return false; }
    let mut pending = vec![(edef, path.to_vec())];
    let mut seen = HashSet::new();
    while let Some((def, path)) = pending.pop() {
        let Some((field, rest)) = path.split_first() else { continue };
        if matches!(field.as_str(), "user" | "null" | "true" | "false")
            || !seen.insert((def as *const Value, path.clone())) { continue; }
        if field_rules(contract, def, actor, "read").is_some() { return true; }
        if !rest.is_empty() {
            if let Some(target) = crate::lookups::ref_target(def, field) {
                pending.push((&contract["entities"][target], rest.to_vec()));
            }
            continue;
        }
        let computed = &def["computed"][field];
        if let Some(Ok(expr)) = computed["expr"].as_str().map(basewright_expr::parse) {
            pending.extend(basewright_expr::paths(&expr).into_iter().map(|path| (def, path)));
        }
        if let Some(child) = computed["rollup"]["entity"].as_str() {
            let child = &contract["entities"][child];
            // The link itself can be restricted even for a count with no inputs.
            if field_rules(contract, child, actor, "read").is_some() { return true; }
            for key in ["field", "by"] {
                if let Some(field) = computed["rollup"][key].as_str() {
                    pending.push((child, vec![field.to_owned()]));
                }
            }
            if let Some(Ok(expr)) = computed["rollup"]["where"].as_str().map(basewright_expr::parse) {
                pending.extend(basewright_expr::paths(&expr).into_iter().map(|path| (child, path)));
            }
        }
    }
    false
}

pub(crate) fn has_field_grants(contract: &Value, actor: &Actor) -> bool {
    if actor.external.is_some() || unrestricted(actor) { return false; }
    let roles = actor_roles(contract, actor);
    contract["entities"].as_object().into_iter().flat_map(|entities| entities.values())
        .flat_map(|def| def["access"].as_array().into_iter().flatten())
        .any(|rule| rule.get("fields").is_some() && holds(&roles, &names(rule.get("roles"))))
}

pub(crate) fn discovery_hidden(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    let mut hidden = hidden_paths(contract, edef, actor);
    if actor.external.is_none() {
        let mut memo = Memo { possible: true, ..Memo::default() };
        hidden.retain(|name| {
            let path: Vec<_> = name.split('.').map(str::to_owned).collect();
            !path_has_field_grants(contract, edef, actor, &path)
                || lookup_hidden_at(contract, edef, actor, &path, 0, &mut memo)
        });
    }
    hidden
}

pub(crate) fn discovery_lookup_hidden(contract: &Value, edef: &Value, actor: &Actor, path: &[String]) -> bool {
    let mut memo = Memo { possible: path_has_field_grants(contract, edef, actor, path), ..Memo::default() };
    lookup_hidden_at(contract, edef, actor, path, 0, &mut memo)
}

/// Authorize each hop on the record that supplies its value.
pub(crate) fn path_visible(links: &Links, edef: &Value, actor: &Actor, record: &Value, path: &[String]) -> bool {
    if actor.external.is_some() {
        return !lookup_hidden(links.contract, edef, actor, path);
    }
    if path.first().is_some_and(|field| matches!(field.as_str(), "user" | "null" | "true" | "false")) {
        return true;
    }
    if !has_field_grants(links.contract, actor) {
        return !lookup_hidden(links.contract, edef, actor, path);
    }
    record_path_visible(links, edef, actor, record, path, 0, false)
}

fn projection_has(row: &Value, path: &[String]) -> bool {
    matches!(path, [field] if row.get(field).is_some())
}

/// An approval can check the actual linked row even without field grants.
pub(crate) fn record_path_seen(links: &Links, edef: &Value, actor: &Actor, record: &Value, path: &[String]) -> bool {
    path_visible(links, edef, actor, record, path)
        || (!has_field_grants(links.contract, actor) && record_path_visible(links, edef, actor, record, path, 0, false))
}

pub(crate) fn projected_path_visible(links: &Links, ent: &str, edef: &Value, actor: &Actor, row: &Value, path: &[String]) -> bool {
    projection_has(row, path) || row["id"].as_str().and_then(|id| links.get(ent, id).ok().flatten())
        .is_some_and(|raw| path_visible(links, edef, actor, &raw, path))
}

pub(crate) fn expression_visible(links: &Links, edef: &Value, actor: &Actor, record: &Value, src: &str) -> bool {
    basewright_expr::parse(src).is_ok_and(|expr| basewright_expr::paths(&expr).iter().all(|path|
        path_visible(links, edef, actor, record, path)))
}

fn record_path_visible(links: &Links, edef: &Value, actor: &Actor, record: &Value, path: &[String], depth: usize, include_secrets: bool) -> bool {
    let Some((field, rest)) = path.split_first() else { return false };
    if (unrestricted(actor) && !include_secrets) || matches!(field.as_str(), "user" | "null" | "true" | "false") {
        return true;
    }
    if depth > 32 { return false; }
    let contract = links.contract;
    if edef["fields"].get(field).or_else(|| edef["computed"].get(field))
        .is_some_and(|def| (include_secrets && secret(def)) || field_blocked(contract, def, actor, "read"))
        || field_rules(contract, edef, actor, "read")
            .and_then(|rules| rules.allowed(links, edef, actor, record))
            .is_some_and(|fields| !fields.contains(field))
    {
        return false;
    }
    if !rest.is_empty() {
        let Some(target) = crate::lookups::ref_target(edef, field) else { return true };
        let target_def = &contract["entities"][target];
        let Some(id) = record[field].as_str().filter(|id| !id.is_empty()) else {
            // With an empty link there is no row that supplies a value.
            return empty_path_visible(contract, target_def, actor, rest, include_secrets);
        };
        let Ok(Some(linked)) = links.get(target, id) else { return false };
        return can_with(links, target_def, actor, "read", &linked)
            && record_path_visible(links, target_def, actor, &linked, rest, depth + 1, include_secrets);
    }
    let def = &edef["computed"][field];
    if let Some(src) = def["expr"].as_str() {
        return basewright_expr::parse(src).is_ok_and(|expr| basewright_expr::paths(&expr).iter().all(|path|
            record_path_visible(links, edef, actor, record, path, depth + 1, include_secrets)));
    }
    let Some(rollup) = def.get("rollup") else { return true };
    let fallback = || !hidden_at(contract, edef, actor, 0, &mut Memo { include_secrets, ..Memo::default() }).contains(field);
    let stored = crate::stored_rollups::is_stored(def);
    if stored && !path_has_field_grants(contract, edef, actor, path) {
        return fallback();
    }
    let (Some(id), Some(db)) = (record["id"].as_str(), links.db) else { return fallback() };
    let child = rollup["entity"].as_str().unwrap_or("");
    let via = rollup["via"].as_str().unwrap_or("");
    let child_def = &contract["entities"][child];
    let own_loader;
    let loader = if let Some(loader) = links.loader { loader } else {
        own_loader = crate::lookups::Loader::new(db, contract);
        &own_loader
    };
    let Some(children) = loader.children_checked(child, via, id, stored) else { return false };
    if children.is_empty() {
        return fallback();
    }
    let mut inputs: Vec<Vec<String>> = ["field", "by"].into_iter()
        .filter_map(|key| rollup[key].as_str().filter(|f| !f.is_empty()).map(|f| vec![f.into()])).collect();
    if field_rules(contract, child_def, actor, "read").is_some() {
        inputs.push(vec![via.into()]);
    }
    if let Some(src) = rollup["where"].as_str() {
        let Ok(expr) = basewright_expr::parse(src) else { return false };
        inputs.extend(basewright_expr::paths(&expr));
    }
    links.load(child, &children.iter().map(|(id, _)| id.clone()).collect());
    children.iter().all(|(id, _)| links.get(child, id).ok().flatten().is_some_and(|row|
        can_with(links, child_def, actor, "read", &row) && inputs.iter().all(|path|
            record_path_visible(links, child_def, actor, &row, path, depth + 1, include_secrets))))
}

fn empty_path_visible(contract: &Value, def: &Value, actor: &Actor, path: &[String], include_secrets: bool) -> bool {
    let Some((field, rest)) = path.split_first() else { return false };
    !hidden_at(contract, def, actor, 0, &mut Memo { possible: true, include_secrets, ..Memo::default() }).contains(field)
        && (rest.is_empty() || crate::lookups::ref_target(def, field).is_none_or(|target|
            empty_path_visible(contract, &contract["entities"][target], actor, rest, include_secrets)))
}

/// The fields to omit from this record's projection.
pub(crate) fn record_hidden(links: &Links, edef: &Value, actor: &Actor, record: &Value) -> BTreeSet<String> {
    let mut out = hidden(links.contract, edef, actor);
    if !has_field_grants(links.contract, actor) {
        return out;
    }
    if let Some(allowed) = field_rules(links.contract, edef, actor, "read")
        .and_then(|rules| rules.allowed(links, edef, actor, record)) {
        out.extend(edef["fields"].as_object().into_iter().flatten()
            .filter(|(field, _)| !allowed.contains(*field)).map(|(field, _)| field.clone()));
    }
    for field in edef["computed"].as_object().into_iter().flat_map(|fields| fields.keys()) {
        if field_visible(links, edef, actor, record, field) {
            out.remove(field);
        } else {
            out.insert(field.clone());
        }
    }
    out
}

/// Apply record-level field rules to a row that has already passed read access.
pub(crate) fn project_fields(links: &Links, edef: &Value, actor: &Actor, record: &mut Value) {
    if let Some(rules) = field_rules(links.contract, edef, actor, "read") {
        rules.project(links, edef, actor, record);
    }
}

pub(crate) fn fill_field_visible(links: &Links, edef: &Value, actor: &Actor, record: &Value, field: &str) -> bool {
    let path = [field.to_string()];
    if !path_has_field_grants(links.contract, edef, actor, &path) {
        return fill_readable(links.contract, edef, actor, field);
    }
    record_path_visible(links, edef, actor, record, &path, 0, true)
}

/// A copy into stored wording must never include `read: []`, even for an
/// all-data caller, including through a computed field or rollup.
pub(crate) fn fill_readable(contract: &Value, edef: &Value, actor: &Actor, field: &str) -> bool {
    if actor.external.is_some() {
        return !hidden_paths(contract, edef, actor).contains(field);
    }
    if let Some(def) = edef.get("fields").and_then(|f| f.get(field)) {
        return !secret(def) && !field_blocked(contract, def, actor, "read")
            && field_rules(contract, edef, actor, "read").is_none_or(|g| g.rules.iter().any(|r| rule_grants_field(r, actor, field)));
    }
    let mut memo = Memo { include_secrets: true, ..Memo::default() };
    !hidden_at(contract, edef, actor, 0, &mut memo).contains(field)
}

fn secret(def: &Value) -> bool {
    def.get("read").and_then(Value::as_array).is_some_and(Vec::is_empty)
}

/// What `hidden_with_paths` found for an entity at a depth, for one person
/// within one top-level question. Lines that look up their header while the
/// header rolls the lines up make the walk revisit the same entity at the same
/// depth along many routes; without this the work grows exponentially with
/// the depth limit (minutes for a contract of a few dozen entities). The answer
/// depends only on the entity, the depth and the person, so keeping it changes
/// no result. Keyed by the entity definition's address: every definition is
/// borrowed for the whole question, so an address names one definition.
#[derive(Default)]
struct Memo {
    found: HashMap<(usize, usize), (BTreeSet<String>, BTreeSet<String>)>,
    include_secrets: bool,
    possible: bool,
}

impl Memo {
    fn field_hidden(&self, contract: &Value, def: &Value, actor: &Actor) -> bool {
        (self.include_secrets && secret(def)) || field_blocked(contract, def, actor, "read")
    }
}

/// `hidden`, plus every lookup path the entity's rules read (`customer.credit_limit`)
/// whose value this person may not see. For `expr_reveals`: an invariant,
/// guard or explanation that reads one is not shown to them.
pub fn hidden_paths(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    let mut hidden = blocked_paths(contract, edef, actor);
    hidden.extend(conditional_fields(contract, edef, actor));
    hidden
}

/// Static exclusions for callers that project fields before examining values.
pub(crate) fn blocked_paths(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    hidden_with_paths(contract, edef, actor, 0, &mut Memo::default()).1
}

/// Would reading `path` from a record of `edef` show this person something they
/// may not see? It does unless they can read every link on the way, every
/// record of each entity it passes through (as with a rollup, a `where` that
/// limits which records they read is not enough), and the field it ends on.
pub fn lookup_hidden(contract: &Value, edef: &Value, actor: &Actor, path: &[String]) -> bool {
    lookup_hidden_at(contract, edef, actor, path, 0, &mut Memo::default())
}

fn lookup_hidden_at(contract: &Value, edef: &Value, actor: &Actor, path: &[String], depth: usize, memo: &mut Memo) -> bool {
    lookup_hidden_from(contract, edef, actor, path, depth, memo, LookupOrigin::Record)
}

enum LookupOrigin<'a> {
    Record,
    Shown(&'a str),
    Find,
    SharedFill(&'a str),
}

fn lookup_hidden_from(contract: &Value, edef: &Value, actor: &Actor, path: &[String], depth: usize, memo: &mut Memo, origin: LookupOrigin<'_>) -> bool {
    if unrestricted(actor) && !memo.include_secrets {
        return false;
    }
    let shown = match origin {
        LookupOrigin::Shown(field) | LookupOrigin::SharedFill(field) => Some(field),
        _ => None,
    };
    let mut def = edef;
    for (i, seg) in path.iter().enumerate() {
        if let Some(grants) = field_rules(contract, def, actor, "read")
            .filter(|_| seg != "id" && (memo.possible || i == 0 || actor.external.is_some())) {
            let want: Vec<_> = grants.rules.iter().copied().filter(|r| rule_grants_field(r, actor, seg)).collect();
            if want.is_empty() { return true; }
            let source_of_find = i == 0 && actor.external.is_none() && matches!(origin, LookupOrigin::Find);
            if !memo.possible && !source_of_find && want.len() != grants.rules.len() && !want.iter().any(|r| r.get("where").is_none()) {
                let same_record = shown.filter(|_| actor.external.is_none()).is_some_and(|field| {
                    let have: Vec<_> = grants.rules.iter().copied().filter(|r| rule_grants_field(r, actor, field)).collect();
                    implied(&have, None, &want, None, &[])
                });
                if !same_record { return true; }
            }
        }
        if i == path.len() - 1 {
            if let Some(f) = def.get("fields").and_then(|f| f.get(seg)) {
                return memo.field_hidden(contract, f, actor);
            }
            if def.get("computed").and_then(|f| f.get(seg)).is_some() {
                // past a sane depth (links that loop), assume the worst
                return depth > 8 || hidden_at(contract, def, actor, depth + 1, memo).contains(seg);
            }
            return !crate::META.contains(&seg.as_str());
        }
        let Some(link) = def.get("fields").and_then(|f| f.get(seg)) else { return true };
        if memo.field_hidden(contract, link, actor) {
            return true;
        }
        let Some(next) = crate::lookups::ref_target(def, seg).and_then(|t| contract.get("entities").and_then(|e| e.get(t))) else { return true };
        let next_field = path.get(i + 1).map(String::as_str);
        // Sharing the first linked record leaves any field-specific grant in force.
        let shared = i == 0 && matches!(origin, LookupOrigin::SharedFill(_))
            && field_rules(contract, next, actor, "read").is_none_or(|grants| {
                grants.rules.iter().all(|rule| next_field.is_none_or(|f| rule_grants_field(rule, actor, f)))
            });
        if !shared && !unrestricted(actor) && if memo.possible {
            !may_ever(contract, next, actor, "read")
        } else {
            !reaches_field(contract, def, seg, next, actor, next_field, if i == 0 { shown } else { Some(seg) })
        } {
            return true;
        }
        def = next;
    }
    true
}

/// Some combination of roles (none, one, or two; enough, since reading a field
/// needs at most two grants: the entity's and the field's) that can read
/// `field` of `edef` but not the value `path` reads through a link, described
/// for a message. `None` when everyone who can read the field can read it.
pub fn lookup_leak(contract: &Value, edef: &Value, field: &str, path: &[String]) -> Option<String> {
    leak_for(contract, edef, field, |actor|
        lookup_hidden_from(contract, edef, actor, path, 0, &mut Memo::default(), LookupOrigin::Shown(field)))
}

/// A wording source or unshared blank must also be readable by external readers.
pub(crate) fn fill_leak(contract: &Value, edef: &Value, field: &str, path: &[String]) -> Option<String> {
    lookup_leak(contract, edef, field, path).or_else(|| external_fill_leak(contract, edef, field, |actor| {
        let mut memo = Memo { include_secrets: true, ..Memo::default() };
        lookup_hidden_from(contract, edef, actor, path, 0, &mut memo, LookupOrigin::Shown(field))
    }))
}

/// A wording blank on a shared record may waive just that record's read rule.
pub(crate) fn shared_fill_leak(contract: &Value, edef: &Value, field: &str, path: &[String]) -> Option<String> {
    let [link, name] = path else { return fill_leak(contract, edef, field, path) };
    let target = crate::lookups::ref_target(edef, link).and_then(|entity| contract["entities"].get(entity));
    if let Some(target) = target {
        let mut pending = vec![name.clone()];
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) { continue; }
            let def = &target["computed"][&name];
            if def.get("rollup").is_some() {
                if let Some(who) = lookup_leak(contract, edef, field, &[link.clone(), name]) {
                    return Some(who);
                }
            } else if let Some(Ok(expr)) = def["expr"].as_str().map(basewright_expr::parse) {
                for mut dependency in basewright_expr::paths(&expr) {
                    if dependency.len() == 1 {
                        pending.append(&mut dependency);
                    } else {
                        dependency.insert(0, link.clone());
                        if let Some(who) = lookup_leak(contract, edef, field, &dependency) {
                            return Some(who);
                        }
                    }
                }
            }
        }
    }
    let blocked = |actor: &Actor| {
        let mut memo = Memo { include_secrets: true, ..Memo::default() };
        lookup_hidden_from(contract, edef, actor, path, 0, &mut memo, LookupOrigin::SharedFill(field))
    };
    leak_for(contract, edef, field, blocked).or_else(|| external_fill_leak(contract, edef, field, blocked))
}

fn external_fill_leak(contract: &Value, edef: &Value, field: &str, blocked: impl Fn(&Actor) -> bool) -> Option<String> {
    role_defs(contract)?.keys().filter(|role| external_role(contract, role)).find_map(|role| {
        let leaks = [Some(String::new()), None].into_iter().any(|subject_id| {
            let actor = Actor {
                mailbox: None, send_from: None, via: crate::auth::Via::Mcp, owner: None, client: None, name: String::new(),
                scope: crate::auth::Scope::Use, roles: vec![role.clone()], all_data: false, key: false,
                external: Some(crate::auth::ExternalActor {
                    channel: String::new(), subject: String::new(), subject_id,
                }),
            };
            let mine = actor_roles(contract, &actor);
            let shows_field = holding(edef, &mine, &actor).is_some_and(|rules| rules.iter().any(|r| rule_grants_field(r, &actor, field)));
            shows_field && !hidden(contract, edef, &actor).contains(field) && blocked(&actor)
        });
        leaks.then(|| format!("role `{role}`"))
    })
}

/// `lookup_leak` for a value copied from another record: `path` is read from
/// a record of `source` (its own field, or through its links) and stored in
/// `field` of `edef`. Someone who can read that field but not every record of
/// `source`, or not the value on the path, would learn it.
pub fn copy_leak(contract: &Value, edef: &Value, field: &str, source: &Value, path: &[String]) -> Option<String> {
    leak_for(contract, edef, field, |actor| !reads_all(contract, source, actor, path.first().map(String::as_str)) || lookup_hidden(contract, source, actor, path))
}

/// A move reads its own record in the destination state. A read rule for
/// exactly that state grants access to every source record of this copy.
pub(crate) fn move_copy_leak(contract: &Value, edef: &Value, field: &str, source: &Value, path: &[String], (stage, state): (&str, &Value), link: Option<&str>) -> Option<String> {
    let matches_state = |rule: &&Value| {
        let Some(Kind::Bin(eq, left, right)) = rule.get("where").and_then(Value::as_str)
            .and_then(|w| basewright_expr::parse(w).ok()).map(|e| e.kind) else { return false };
        let matches = |a: &Expr, b: &Expr| matches!((&a.kind, &b.kind),
            (Kind::Path(p), Kind::Lit(v)) if p.as_slice() == [stage] && v == state);
        eq == "==" && (matches(&left, &right) || matches(&right, &left))
    };
    leak_for(contract, edef, field, |actor| {
        let reads_state = granting(source, &actor_roles(contract, actor), actor, "read")
            .is_some_and(|rules| rules.iter().filter(|rule| path.first().is_none_or(|f| rule_grants_field(rule, actor, f))).any(matches_state));
        let reads_link = link.is_some_and(|l| reaches(contract, edef, l, source, actor));
        !(reads_all(contract, source, actor, path.first().map(String::as_str)) || reads_state || reads_link) || lookup_hidden(contract, source, actor, path)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_leak_message(at: &str, path: &str, source: &str, target: &str, field: &str, role: &str, action: &str) -> String {
    let advice = if field == "id" { format!("limit who can read {}", target) }
        else { format!("give `{}` a `read` list that only allows people who can read it", field) };
    format!("{}: `{}` of {} is not visible to everyone who can read {}.{} ({} cannot read it), so the {} would show it to them; {}",
        at, path, source, target, field, role, action, advice)
}

/// `copy_leak` for a value an automation found by a value (`find` in
/// automations): `path` is a field of a record of `source` found by matching a
/// value. Someone who can read `field` of `edef` but could never read
/// `source`, or that field of it, would learn it. A `where` that limits which
/// records of `source` they read is not held against them: the record found
/// is decided by a value the written record holds, not by a link they follow.
pub fn find_leak(contract: &Value, edef: &Value, field: &str, source: &Value, path: &[String]) -> Option<String> {
    let id = path.len() == 1 && path[0] == "id";
    leak_for(contract, edef, field, |actor| !may_ever(contract, source, actor, "read") || (!id
        && lookup_hidden_from(contract, source, actor, path, 0, &mut Memo::default(), LookupOrigin::Find)))
}

/// A copy along a known link, either on the source or on the destination.
pub fn linked_copy_leak(contract: &Value, edef: &Value, field: &str, source: &Value, path: &[String], link: &str, on_source: bool) -> Option<String> {
    leak_for(contract, edef, field, |actor| {
        let readable = if on_source { reaches_children(contract, edef, link, source, actor) }
            else { reaches(contract, edef, link, source, actor) };
        !readable || lookup_hidden(contract, source, actor, path)
    })
}

/// Some combination of roles that can read `field` of `edef` and for which
/// `blocked` is true, described for a message.
fn leak_for(contract: &Value, edef: &Value, field: &str, blocked: impl Fn(&Actor) -> bool) -> Option<String> {
    let roles: Vec<String> = role_defs(contract).map(|r| r.keys().cloned().collect()).unwrap_or_default();
    // Up to three roles: one to read the entity, one to read the field, and
    // one whose rule on an entity further along the path is not met through
    // the link (`reaches`). Dropping any other role keeps that rule failing
    // and leaves fewer rules that could meet it, so a larger set adds nothing.
    let mut sets: Vec<Vec<String>> = vec![vec![]];
    for (i, a) in roles.iter().enumerate() {
        sets.push(vec![a.clone()]);
        for (j, b) in roles.iter().enumerate().skip(i + 1) {
            sets.push(vec![a.clone(), b.clone()]);
            for c in &roles[j + 1..] {
                sets.push(vec![a.clone(), b.clone(), c.clone()]);
            }
        }
    }
    for set in sets {
        let actor = Actor { mailbox: None, send_from: None, external: None, via: crate::auth::Via::Screen, client: None, owner: None, key: false, name: String::new(), scope: crate::auth::Scope::Use, roles: set.clone(), all_data: false };
        // reading the record, or the reply to creating or changing it
        let mine = actor_roles(contract, &actor);
        let may_show = if let Some(grants) = field_rules(contract, edef, &actor, "read") {
            grants.rules.iter().any(|r| rule_grants_field(r, &actor, field))
        } else {
            ["read", "create", "update"].iter().any(|a| {
                granting(edef, &mine, &actor, a).is_none_or(|rules| rules.iter().any(|r| r.get("fields").is_none()))
            })
        };
        if !may_show || hidden(contract, edef, &actor).contains(field) {
            continue;
        }
        if blocked(&actor) {
            return Some(match set.as_slice() {
                [] => "someone with no role".to_string(),
                [r] => format!("role `{}`", r),
                _ => format!("someone with roles `{}`", set.join("` and `")),
            });
        }
    }
    None
}

/// Does every record grant read access, optionally to a specific field?
fn reads_all(contract: &Value, edef: &Value, actor: &Actor, field: Option<&str>) -> bool {
    granting(edef, &actor_roles(contract, actor), actor, "read").is_none_or(|rules|
        rules.iter().any(|rule| rule.get("where").is_none()
            && field.is_none_or(|field| rule_grants_field(rule, actor, field))))
}

/// The rules under which this person gets a record of the entity shown to
/// them: reading it, and the reply to creating or changing it. `None`: no
/// access rules.
fn holding<'a>(edef: &'a Value, mine: &BTreeSet<String>, actor: &Actor) -> Option<Vec<&'a Value>> {
    let mut out: Vec<&Value> = vec![];
    for action in ["read", "create", "update"] {
        for r in granting(edef, mine, actor, action)? {
            if !out.iter().any(|x| std::ptr::eq(*x, r)) {
                out.push(r);
            }
        }
    }
    Some(out)
}

/// Whenever this person can read a record of `from`, can they read the record
/// its link `seg` points at (of `to`)? Yes when they can read every record of
/// `to`, or when each condition that lets them read `from` is, seen through
/// the link, a condition that lets them read `to` (see `implied`).
fn reaches(contract: &Value, from: &Value, seg: &str, to: &Value, actor: &Actor) -> bool {
    reaches_field(contract, from, seg, to, actor, None, None)
}

fn reaches_field(contract: &Value, from: &Value, seg: &str, to: &Value, actor: &Actor, field: Option<&str>, shown: Option<&str>) -> bool {
    if mailbox_scoped(to, actor) {
        return false;
    }
    let mine = actor_roles(contract, actor);
    let Some(mut want) = granting(to, &mine, actor, "read") else { return true };
    if actor.external.is_none() {
        want.retain(|r| field.is_none_or(|f| rule_grants_field(r, actor, f)));
    }
    if want.iter().any(|r| r.get("where").is_none()) { return true; }
    let have = match (shown, field_rules(contract, from, actor, "read").filter(|_| actor.external.is_none())) {
        (Some(f), Some(grants)) => Some(grants.rules.into_iter().filter(|r| rule_grants_field(r, actor, f)).collect()),
        _ => holding(from, &mine, actor),
    };
    have.is_some_and(|have| implied(&have, None, &want, Some(seg), &agreements(contract, from)))
}

/// Whenever this person can read a record of `parent`, can they read every
/// record of `child` whose link `via` points at it (what a rollup totals)?
fn reaches_children(contract: &Value, parent: &Value, via: &str, child: &Value, actor: &Actor) -> bool {
    if mailbox_scoped(child, actor) {
        return false;
    }
    let needs_via = actor.external.is_none() && field_rules(contract, child, actor, "read").is_some();
    if reads_all(contract, child, actor, needs_via.then_some(via)) {
        return true;
    }
    let mine = actor_roles(contract, actor);
    match (holding(parent, &mine, actor), granting(child, &mine, actor, "read")) {
        (Some(a), Some(mut b)) => {
            if needs_via { b.retain(|r| rule_grants_field(r, actor, via)); }
            implied(&a, Some(via), &b, None, &agreements(contract, child))
        },
        _ => false,
    }
}

/// Does every rule of `have` (the rules that let someone read one record)
/// grant only when one of `want` (the rules for the record at the other end
/// of a link) grants too? Each `have` condition is split at its top-level
/// `||`; every part must be, exactly, the whole condition of a `want` rule,
/// after the link is put in front of the fields of one side (`rebase`). Then
/// whenever `have` is true, the first part that is true (evaluation stops
/// there) is that `want` rule, evaluated on the same values. Comparing whole
/// conditions, never parts of `want`, keeps a `want` condition that could not
/// be evaluated from counting. A rule with no condition in `have` is never
/// implied here (the caller checks `reads_all`).
fn implied(have: &[&Value], have_link: Option<&str>, want: &[&Value], want_link: Option<&str>, equal: &[(Vec<String>, Vec<String>)]) -> bool {
    let shapes: Vec<String> = want.iter().filter_map(|r| r.get("where").and_then(|w| w.as_str())).filter_map(|w| basewright_expr::parse(w).ok()).map(|e| shape(&e, want_link, equal)).collect();
    !have.is_empty()
        && have.iter().all(|r| {
            let Some(Ok(e)) = r.get("where").and_then(|w| w.as_str()).map(basewright_expr::parse) else { return false };
            shapes.contains(&shape(&e, have_link, equal)) || disjuncts(&e).iter().all(|d| shapes.contains(&shape(d, have_link, equal)))
        })
}

/// The parts of `a || b || c`, or the expression itself.
fn disjuncts(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        Kind::Bin(op, l, r) if op == "||" => {
            let mut out = disjuncts(l);
            out.extend(disjuncts(r));
            out
        }
        _ => vec![e],
    }
}

/// Whole ref equalities enforced by the entity's invariants on save.
fn agreements(contract: &Value, edef: &Value) -> Vec<(Vec<String>, Vec<String>)> {
    let target = |p: &[String]| -> Option<String> {
        if p.is_empty() || p.len() > 3 || p[0] == "user" { return None; }
        let mut def = edef;
        let mut name = "";
        for seg in p {
            name = crate::lookups::ref_target(def, seg)?;
            def = contract.get("entities")?.get(name)?;
        }
        Some(name.to_string())
    };
    let mut out = vec![];
    for inv in edef.get("invariants").and_then(Value::as_array).into_iter().flatten() {
        let Some(Ok(e)) = inv.get("expr").and_then(Value::as_str).map(basewright_expr::parse) else { continue };
        // `link == null || A == B`: an optional link agrees whenever it is set (empty, it reads null on both sides)
        let (unset, kind) = match e.kind {
            Kind::Bin(op, l, r) if op == "||" => match l.kind {
                Kind::Bin(eq, x, y) if eq == "==" => match (x.kind, y.kind) {
                    (Kind::Path(p), Kind::Lit(Value::Null)) | (Kind::Lit(Value::Null), Kind::Path(p)) if p.len() == 1 => (Some(p[0].clone()), r.kind),
                    _ => continue,
                },
                _ => continue,
            },
            k => (None, k),
        };
        let Kind::Bin(op, a, b) = kind else { continue };
        if op != "==" { continue; }
        let (Kind::Path(a), Kind::Path(b)) = (a.kind, b.kind) else { continue };
        if target(&a).is_none() || target(&a) != target(&b) || a == b { continue; }
        // the optional link must be where the longer way starts
        if let Some(l) = &unset {
            let longer = if (a.len(), &a) > (b.len(), &b) { &a } else { &b };
            if longer.len() < 2 || &longer[0] != l { continue; }
        }
        out.push(if (a.len(), &a) > (b.len(), &b) { (a, b) } else { (b, a) });
    }
    out.sort();
    out
}

/// An expression's structure as text, ignoring spacing, with `link.` put in
/// front of every field it reads (not `user`): `owner == user.name` through
/// `account` is the shape of `account.owner == user.name`.
fn shape(e: &Expr, link: Option<&str>, equal: &[(Vec<String>, Vec<String>)]) -> String {
    let s = |x: &Expr| shape(x, link, equal);
    match &e.kind {
        Kind::Lit(v) => v.to_string(),
        Kind::Path(p) => {
            if p[0] == "user" { return p.join("."); }
            let mut p = p.clone();
            if let Some(l) = link { p.insert(0, l.to_string()); }
            // Each rewrite shortens the path or makes it lexically smaller.
            while let Some((from, to)) = equal.iter().find(|(from, _)| p.starts_with(from)) {
                p.splice(..from.len(), to.iter().cloned());
            }
            p.join(".")
        },
        Kind::List(items) => format!("[{}]", items.iter().map(s).collect::<Vec<_>>().join(",")),
        Kind::Not(x) => format!("!({})", s(x)),
        Kind::Neg(x) => format!("-({})", s(x)),
        Kind::Bin(op, l, r) => format!("({} {} {})", s(l), op, s(r)),
        Kind::In(x, l) => format!("({} in {})", s(x), s(l)),
        Kind::Call(f, args) => format!("{}({})", f, args.iter().map(s).collect::<Vec<_>>().join(",")),
    }
}

/// A rollup totals child records the server reads in full. It gives values
/// away unless this person may read every child and the field it totals.
fn rollup_reveals(contract: &Value, parent: &Value, rollup: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> bool {
    let child = rollup.get("entity").and_then(|e| e.as_str()).unwrap_or("");
    let Some(cdef) = contract.get("entities").and_then(|e| e.get(child)) else { return false };
    let via = rollup.get("via").and_then(|v| v.as_str()).unwrap_or("");
    // rollups of rollups: past a sane depth, assume the worst
    if depth > 8 || (!unrestricted(actor) && if memo.possible {
        !may_ever(contract, cdef, actor, "read")
    } else { !reaches_children(contract, parent, via, cdef, actor) }) {
        return true;
    }
    let (hidden, blocked) = hidden_with_paths(contract, cdef, actor, depth + 1, memo);
    // a `where` on a hidden field (or a hidden value read through a link) tells,
    // through the total, what that field holds
    let filter_reveals = rollup
        .get("where")
        .and_then(|w| w.as_str())
        .map(|w| {
            expr_reveals(w, &blocked)
                || basewright_expr::parse(w).map(|e| basewright_expr::paths(&e).iter().any(|p| p.len() > 1 && lookup_hidden_at(contract, cdef, actor, p, depth + 1, memo))).unwrap_or(true)
        })
        .unwrap_or(false);
    // the field it totals or picks, and for `latest`/`earliest` the field that
    // orders the children (which one is picked tells how they compare)
    let conditional = if memo.possible { BTreeSet::new() } else { conditional_fields(contract, cdef, actor) };
    filter_reveals
        || (actor.external.is_none() && field_rules(contract, cdef, actor, "read").is_some()
            && (hidden.contains(via) || conditional.contains(via)))
        || rollup["where"].as_str().is_some_and(|w| expr_reveals(w, &conditional))
        || ["field", "by"].iter().any(|k| rollup.get(*k).and_then(|f| f.as_str()).filter(|f| !f.is_empty()).is_some_and(|f| hidden.contains(f) || conditional.contains(f)))
}

fn hidden_at(contract: &Value, edef: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> BTreeSet<String> {
    hidden_with_paths(contract, edef, actor, depth, memo).0
}

/// What `hidden_with_paths` found, shared by every question asked while one
/// contract is checked (`with_shared_memo`): the leak checks of approvals,
/// numbering and automations ask it again for each combination of roles and
/// each field, each with a fresh `Memo`, repeating the same walk. Checking a
/// large app's contract took 13.6 s. The answer depends only on
/// the entity, the depth and the person's effective roles (`field_blocked`,
/// `reaches` and `reads_all` read nothing else of them), so it is keyed by
/// those. Only on while the contract is borrowed unchanged, so an address
/// names one definition; keyed by the contract's address too.
type Shared = HashMap<(usize, usize, bool, Vec<String>), (BTreeSet<String>, BTreeSet<String>)>;

thread_local! {
    static SHARED: std::cell::RefCell<Option<(usize, Shared)>> = const { std::cell::RefCell::new(None) };
}

/// Run `f` (checks that only read `contract`) with `hidden_with_paths`
/// answers shared between its questions. Off again afterwards, panic or not.
pub fn with_shared_memo<T>(contract: &Value, f: impl FnOnce() -> T) -> T {
    struct Off;
    impl Drop for Off {
        fn drop(&mut self) {
            SHARED.with(|s| *s.borrow_mut() = None);
        }
    }
    SHARED.with(|s| *s.borrow_mut() = Some((contract as *const Value as usize, HashMap::new())));
    let _off = Off;
    f()
}

/// The hidden fields, and those plus the hidden lookup paths.
fn hidden_with_paths(contract: &Value, edef: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> (BTreeSet<String>, BTreeSet<String>) {
    let key = (edef as *const Value as usize, depth);
    if let Some(found) = memo.found.get(&key) {
        return found.clone();
    }
    let cptr = contract as *const Value as usize;
    let shared_key = || (key.0, depth, actor.all_data, actor_roles(contract, actor).into_iter().collect::<Vec<_>>());
    let on = actor.external.is_none() && actor.mailbox.is_none() && actor.send_from.is_none() && !memo.include_secrets && !memo.possible
        && SHARED.with(|s| s.borrow().as_ref().is_some_and(|(c, _)| *c == cptr));
    if on {
        if let Some(found) = SHARED.with(|s| s.borrow().as_ref().and_then(|(_, m)| m.get(&shared_key()).cloned())) {
            memo.found.insert(key, found.clone());
            return found;
        }
    }
    let found = hidden_with_paths_uncached(contract, edef, actor, depth, memo);
    memo.found.insert(key, found.clone());
    if on {
        SHARED.with(|s| {
            if let Some((c, m)) = s.borrow_mut().as_mut() {
                if *c == cptr {
                    m.insert(shared_key(), found.clone());
                }
            }
        });
    }
    found
}

fn hidden_with_paths_uncached(contract: &Value, edef: &Value, actor: &Actor, depth: usize, memo: &mut Memo) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut out = BTreeSet::new();
    if unrestricted(actor) && !memo.include_secrets {
        return (out.clone(), out);
    }
    let read_rules = field_rules(contract, edef, actor, "read");
    if actor.external.is_some() {
        out.extend(crate::META.into_iter().filter(|f| *f != "id").map(String::from));
    }
    for part in ["fields", "computed"] {
        for (name, fdef) in edef.get(part).and_then(|f| f.as_object()).into_iter().flatten() {
            if memo.field_hidden(contract, fdef, actor)
                || read_rules.as_ref().is_some_and(|grants| !grants.rules.iter().any(|r| rule_grants_field(r, actor, name)))
            {
                out.insert(name.clone());
            }
        }
    }
    for (name, cdef) in edef.get("computed").and_then(|f| f.as_object()).into_iter().flatten() {
        if let Some(r) = cdef.get("rollup") {
            if rollup_reveals(contract, edef, r, actor, depth, memo) {
                out.insert(name.clone());
            }
        }
    }
    // values read through a link that this person could not read where they are
    let mut blocked = out.clone();
    let conditional = if memo.possible { BTreeSet::new() } else { conditional_fields(contract, edef, actor) };
    for p in crate::lookups::access_paths(edef) {
        if lookup_hidden_at(contract, edef, actor, &p, depth, memo) {
            blocked.insert(p.join("."));
        }
    }
    loop {
        let mut grew = false;
        for (name, cdef) in edef.get("computed").and_then(|f| f.as_object()).into_iter().flatten() {
            if out.contains(name) {
                continue;
            }
            let depends = match cdef.get("expr").and_then(|e| e.as_str()) {
                // an expression that cannot be read is treated as revealing
                Some(src) => expr_reveals(src, &blocked) || (!conditional.is_empty() && expr_reveals(src, &conditional)),
                None => false,
            };
            if depends {
                out.insert(name.clone());
                blocked.insert(name.clone());
                grew = true;
            }
        }
        if !grew {
            return (out, blocked);
        }
    }
}

/// Fields this person may not set: the hidden ones, plus those with a `write`
/// list they are not on.
pub fn unwritable(contract: &Value, edef: &Value, actor: &Actor) -> BTreeSet<String> {
    let mut out = if actor.external.is_none() { hidden(contract, edef, actor) } else { BTreeSet::new() };
    if actor.external.is_none() && field_rules(contract, edef, actor, "read").is_some() {
        // Access rule fields restrict each write action separately.
        out.retain(|f| edef["computed"].get(f).is_some());
    }
    for (name, fdef) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if field_blocked(contract, fdef, actor, "write") || field_blocked(contract, fdef, actor, "read")
        {
            out.insert(name.clone());
        }
    }
    out
}

pub fn strip(rec: &mut Value, hidden: &BTreeSet<String>) {
    if let Some(o) = rec.as_object_mut() {
        o.retain(|k, _| !hidden.contains(k));
    }
}

/// The contract as this person may know it: hidden fields removed, fields they
/// cannot set marked read-only, entities they can never read removed.
pub fn contract_for(contract: &Value, actor: &Actor) -> Value {
    let mut c = contract_for_unmarked(contract, actor);
    crate::exports::filter_contract(contract, actor, &mut c);
    // a connector entity's records are made and removed by its connector, and
    // its `from:` fields written by it alone, whoever is asking (admins too)
    for (_, e) in c.get_mut("entities").and_then(|e| e.as_object_mut()).into_iter().flatten() {
        for (_, d) in e.get_mut("fields").and_then(|f| f.as_object_mut()).into_iter().flatten() {
            if d.get("from").is_some() {
                d["readonly"] = json!(true);
            }
        }
        if !crate::remote_access::is_admin(actor) || actor.scope < crate::auth::Scope::Build {
            if let Some(push) = e.get_mut("calendar_push").and_then(Value::as_object_mut) {
                push.retain(|key, _| key == "calendar");
            }
        }
        if e["send"]["for"].as_str().is_some_and(|field| e["fields"].get(field).is_none()) {
            if let Some(send) = e["send"].as_object_mut() {
                send.remove("for");
            }
        }
        if let Some(source) = e.get_mut("source").and_then(Value::as_object_mut) {
            if actor.scope < crate::auth::Scope::Build {
                source.remove("known");
            }
            let update = e.pointer("/can/update").cloned().unwrap_or(json!(true));
            let merge = e.pointer("/can/merge").cloned().unwrap_or(json!(false));
            e["can"] = json!({"create": false, "update": update, "delete": false, "merge": merge});
        }
    }
    c
}

fn contract_for_unmarked(contract: &Value, actor: &Actor) -> Value {
    if unrestricted(actor) {
        return contract.clone();
    }
    let mut c = contract.clone();
    crate::views::filter_contract(contract, actor, &mut c);
    let Some(ents) = c.get_mut("entities").and_then(|e| e.as_object_mut()) else { return c };
    let names: Vec<String> = ents.keys().cloned().collect();
    for name in names {
        let edef = ents[&name].clone();
        if !may_ever(contract, &edef, actor, "read") {
            ents.remove(&name);
            continue;
        }
        let (mut hide, mut no_write) = (hidden(contract, &edef, actor), unwritable(contract, &edef, actor));
        let discovery = discovery_hidden(contract, &edef, actor);
        hide.retain(|field| edef["computed"].get(field).is_none() || discovery.contains(field));
        if actor.external.is_none() && edef["access"].as_array().is_some_and(|rules| rules.iter().any(|r| r.get("fields").is_some())) {
            let mine = actor_roles(contract, actor);
            let writes: Vec<_> = ["create", "update"].into_iter()
                .flat_map(|action| granting(&edef, &mine, actor, action).unwrap_or_default()).collect();
            if !writes.is_empty() {
                no_write.extend(edef["fields"].as_object().into_iter().flat_map(|fs| fs.keys())
                    .filter(|f| !writes.iter().any(|r| rule_grants_field(r, actor, f))).cloned());
            }
        }
        let blocked = hidden_paths(contract, &edef, actor);
        let e = ents.get_mut(&name).unwrap();
        for part in ["fields", "computed"] {
            if let Some(f) = e.get_mut(part).and_then(|f| f.as_object_mut()) {
                f.retain(|k, _| !hide.contains(k));
                for (k, d) in f.iter_mut() {
                    if part == "fields" && no_write.contains(k) {
                        d["readonly"] = json!(true);
                    }
                }
            }
        }
        // related sections that would read a field or entity they may not see (related.rs)
        crate::related::filter_entity(contract, actor, e);
        // create_from buttons they may not use (create_from.rs)
        crate::create_from::filter_entity(contract, actor, &name, e);
        crate::overlaps::redact(e, &hide);
        // fields unique together, without any set that names a hidden field
        if e.get("unique").is_some() {
            let keys: Vec<Vec<String>> = crate::unique_keys(&edef).into_iter().filter(|k| !k.iter().any(|f| hide.contains(f))).collect();
            if let Some(o) = e.as_object_mut() {
                if keys.is_empty() {
                    o.remove("unique");
                } else {
                    o.insert("unique".into(), json!(keys));
                }
            }
        }
        // rules that mention a hidden field would reveal it
        let reveals =|src: Option<&Value>| src.and_then(|s| s.as_str()).map(|s| expr_reveals(s, &blocked)).unwrap_or(false);
        if let Some(c) = e.get_mut("computed").and_then(|f| f.as_object_mut()) {
            c.retain(|_, d| !d["expr"].as_str().is_some_and(|src| expr_reveals(src, &discovery)));
        }
        if let Some(i) = e.get_mut("invariants").and_then(|f| f.as_array_mut()) {
            i.retain(|d| !reveals(d.get("expr")));
        }
        // a transition stays (it is still a move the person can make), but not
        // the wording of a guard or an access condition that names a hidden field
        for t in e.pointer_mut("/lifecycle/transitions").and_then(|t| t.as_array_mut()).into_iter().flatten() {
            if reveals(t.get("guard")) {
                if let Some(o) = t.as_object_mut() {
                    o.remove("guard");
                }
            }
        }
        // nor one that names fields of an entity they can never read
        let names_unseen = |src: Option<&Value>| {
            src.and_then(|s| s.as_str()).and_then(|s| basewright_expr::parse(s).ok()).map(|x| link_paths(&x).iter().any(|p| passes_unreadable(contract, &edef, actor, p))).unwrap_or(false)
        };
        if let Some(skills) = e.get("skills") {
            let when = skills.get("when");
            if ["name", "description", "body"].iter().any(|k| skills[*k].as_str().is_some_and(|f| hide.contains(f)))
                || reveals(when) || names_unseen(when)
            {
                e.as_object_mut().unwrap().remove("skills");
            }
        }
        for rule in e.get_mut("access").and_then(|a| a.as_array_mut()).into_iter().flatten() {
            if actor.external.is_none() {
                if let Some(fields) = rule.get_mut("fields").and_then(Value::as_array_mut) {
                    fields.retain(|field| field.as_str().is_some_and(|field| !hide.contains(field)));
                }
            }
            if reveals(rule.get("where")) || names_unseen(rule.get("where")) {
                rule["where"] = json!("(a condition on a field you cannot see)");
            }
        }
        e["can"] = json!({
            "create": may_ever(contract, &edef, actor, "create"),
            "update": may_ever(contract, &edef, actor, "update"),
            "delete": may_ever(contract, &edef, actor, "delete"),
            "merge": crate::merge::may_merge(contract, &edef, actor),
        });
        // how a merge decides (its rules read both records in full) is for those who may merge
        if e["can"]["merge"] != json!(true) {
            if let Some(o) = e.as_object_mut() {
                o.remove("merge");
            }
        }
    }
    c
}

/// Does `path` pass through an entity this person may never read, or a field
/// of the way they may not read? (Its names are then not shown to them.)
fn passes_unreadable(contract: &Value, edef: &Value, actor: &Actor, path: &[String]) -> bool {
    let mut def = edef;
    for seg in path {
        let Some(f) = def.get("fields").and_then(|f| f.get(seg)) else { return true };
        if field_blocked(contract, f, actor, "read")
            || field_rules(contract, def, actor, "read").is_some_and(|g| !g.rules.iter().any(|r| rule_grants_field(r, actor, seg)))
        {
            return true;
        }
        let Some(t) = crate::lookups::ref_target(def, seg) else { return false };
        let Some(next) = contract.get("entities").and_then(|e| e.get(t)) else { return true };
        if !may_ever(contract, next, actor, "read") {
            return true;
        }
        def = next;
    }
    false
}

/// Contract checks for roles, access rules and field visibility.
pub fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    check_external(contract, &mut errs);
    let empty = Map::new();
    let defs = role_defs(contract).unwrap_or(&empty);
    for (name, def) in defs {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') || name.is_empty() {
            errs.push(format!("roles.{}: a role name must be letters, digits, '-' or '_'", name));
        }
        if def.get("external").is_some_and(|v| !v.is_boolean()) {
            errs.push(format!("roles.{name}.external: must be true or false"));
        }
        if external_role(contract, name) && contract.get("external").is_none() {
            errs.push(format!("roles.{name}: an external role requires the `external` section"));
        }
        for i in names(def.get("inherits")) {
            if !defs.contains_key(i) {
                errs.push(format!("roles.{}: inherits `{}`, which is not a role", name, i));
            } else if external_role(contract, name) || external_role(contract, i) {
                errs.push(format!("roles.{name}: external roles cannot inherit or be inherited"));
            }
        }
    }
    let known = |list: Option<&Value>, at: &str, errs: &mut Vec<String>| {
        match list {
            Some(Value::Array(a)) => {
                for r in a {
                    match r.as_str() {
                        Some(r) if defs.contains_key(r) => {}
                        _ => errs.push(format!("{}: `{}` is not a role defined under `roles`", at, r.as_str().unwrap_or("?"))),
                    }
                }
            }
            Some(_) => errs.push(format!("{}: must be a list of roles", at)),
            None => {}
        }
    };
    for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
        for part in ["fields", "computed"] {
            for (fname, fdef) in edef.get(part).and_then(|f| f.as_object()).into_iter().flatten() {
                known(fdef.get("read"), &format!("{}.{}.read", ename, fname), &mut errs);
                known(fdef.get("write"), &format!("{}.{}.write", ename, fname), &mut errs);
                if fdef.get("default").and_then(|d| d.as_str()) == Some("current_user") && fdef.get("type").and_then(|t| t.as_str()) != Some("user") && part == "fields" {
                    errs.push(format!("{}.{}: `default: current_user` needs `type: user`", ename, fname));
                }
                let ty = fdef.get("type").and_then(|t| t.as_str()).unwrap_or("text");
                match fdef.get("default").and_then(|d| d.as_str()) {
                    Some("now") if part == "fields" && ty != "datetime" => errs.push(format!("{}.{}: `default: now` needs `type: datetime` (a date field takes `default: today`)", ename, fname)),
                    Some("today") if part == "fields" && ty != "date" => errs.push(format!("{}.{}: `default: today` needs `type: date` (a date-time field takes `default: now`)", ename, fname)),
                    _ => {}
                }
            }
        }
        let Some(access) = edef.get("access") else { continue };
        let Some(rules) = access.as_array() else {
            errs.push(format!("{}.access: must be a list of rules", ename));
            continue;
        };
        if edef.get("fields").and_then(|f| f.get("user")).is_some() {
            errs.push(format!("{}: a field cannot be called `user` when the entity has access rules (`user` means the person signed in)", ename));
        }
        for (i, rule) in rules.iter().enumerate() {
            let at = format!("{}.access[{}]", ename, i);
            if names(rule.get("roles")).is_empty() {
                errs.push(format!("{}: needs `roles`", at));
            }
            known(rule.get("roles"), &format!("{}.roles", at), &mut errs);
            let allow = names(rule.get("allow"));
            let roles = names(rule.get("roles"));
            if roles.iter().any(|r| external_role(contract, r)) {
                check_external_rule(contract, ename, edef, rule, &at, &roles, &allow, &mut errs);
            } else if let Some(fields) = rule.get("fields") {
                match fields.as_array() {
                    None => errs.push(format!("{at}.fields: must be a list of fields")),
                    Some(fields) => for field in fields {
                        if !field.as_str().is_some_and(|f| crate::declared(edef, f)) {
                            errs.push(format!("{at}.fields: {field} is not a field of {ename}"));
                        }
                    },
                }
            }
            if allow.is_empty() {
                errs.push(format!("{}: needs `allow` (read, create, update, delete, or all)", at));
            }
            for a in allow {
                if a != "all" && !ACTIONS.contains(&a) {
                    errs.push(format!("{}: `{}` is not an action (use read, create, update, delete, or all)", at, a));
                }
            }
            if let Some(w) = rule.get("where") {
                check_condition(contract, ename, edef, &format!("{}.where", at), w, &mut errs);
            }
        }
    }
    errs
}

fn check_external(contract: &Value, errs: &mut Vec<String>) {
    let Some(external) = contract.get("external") else { return };
    if !external.is_object() {
        errs.push("external: must be a map".into());
        return;
    }
    let Some((entity, edef)) = external["subject_entity"].as_str()
        .and_then(|name| Some((name, contract["entities"].get(name)?))) else {
        errs.push("external.subject_entity: must name an existing entity".into());
        return;
    };
    match external["identities"].as_object() {
        Some(identities) => {
            for (kind, identity) in identities {
                if kind.is_empty() || kind.contains(':') {
                    errs.push(format!("external.identities.{kind}: kind must be nonempty and cannot contain ':'"));
                }
                if crate::auth::identity_field(identity).and_then(|f| edef["fields"].get(f)).is_none() {
                    errs.push(format!("external.identities.{kind}: must name a field of {entity}"));
                }
                if crate::auth::identity_rule(identity).is_none() {
                    errs.push(format!("external.identities.{kind}.match: must be exact, lower, phone or lid"));
                }
            }
        }
        _ => errs.push("external.identities: must map subject kinds to identity definitions".into()),
    }
    if external["access_flag"].as_str().and_then(|f| edef["fields"].get(f))
        .and_then(|f| f["type"].as_str()) != Some("bool")
    {
        errs.push(format!("external.access_flag: must name a bool field of {entity}"));
    }
    if let Some(src) = external.get("exclude_where") {
        match src.as_str().map(basewright_expr::parse) {
            Some(Ok(expr)) => {
                for path in basewright_expr::paths(&expr) {
                    let valid = if path.len() == 1 {
                        crate::META.contains(&path[0].as_str()) || edef["fields"].get(&path[0]).is_some()
                            || edef["computed"].get(&path[0]).is_some()
                    } else {
                        crate::lookups::resolve(contract, edef, &path).is_ok()
                    };
                    if !valid {
                        errs.push(format!("external.exclude_where: `{}` does not resolve from {entity}", path.join(".")));
                    }
                }
                for call in basewright_expr::references(&expr).1 {
                    if !basewright_expr::FUNCTIONS.contains(&call.as_str()) {
                        errs.push(format!("external.exclude_where: unknown function `{call}`"));
                    }
                }
            }
            Some(Err(e)) => errs.push(format!("external.exclude_where: does not parse: {e}")),
            None => errs.push("external.exclude_where: must be an expression in quotes".into()),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_external_rule(contract: &Value, entity: &str, edef: &Value, rule: &Value, at: &str, roles: &[&str], allow: &[&str], errs: &mut Vec<String>) {
    if roles.iter().any(|r| !external_role(contract, r)) {
        errs.push(format!("{at}: cannot mix external and internal roles"));
    }
    match rule["fields"].as_array() {
        None => errs.push(format!("{at}: an external role requires a `fields` list")),
        Some(fields) => {
            for field in fields {
                if !field.as_str().is_some_and(|f| f == "id" || edef["fields"].get(f).is_some() || edef["computed"].get(f).is_some()) {
                    errs.push(format!("{at}.fields: {field} is not a field of {entity}"));
                }
            }
        }
    }
    if rule.get("public").is_some_and(|v| !v.is_boolean()) {
        errs.push(format!("{at}.public: must be true or false"));
    }
    if rule["public"].as_bool() != Some(true)
        && !rule["where"].as_str().and_then(|w| basewright_expr::parse(w).ok())
            .is_some_and(|e| basewright_expr::paths(&e).iter().any(|p| subject_path(p)))
    {
        errs.push(format!("{at}: an external role requires a `where` referencing `user.subject` or `public: true`"));
    }
    if contract["external"]["subject_entity"].as_str() == Some(entity)
        && allow.iter().any(|a| matches!(*a, "all" | "create" | "update"))
        && contract["external"]["access_flag"].as_str().is_some_and(|flag| field_is_listed(rule, flag))
    {
        errs.push(format!("{at}.fields: an external role cannot write the `external.access_flag` field"));
    }
}

pub(crate) fn check_condition(contract: &Value, ename: &str, edef: &Value, at: &str, w: &Value, errs: &mut Vec<String>) {
    match w.as_str().map(basewright_expr::parse) {
        Some(Ok(ast)) => {
            let (fields, calls) = basewright_expr::references(&ast);
            for f in fields {
                let ok = f == "user" || f == "null" || f == "true" || f == "false" || (f == "id" && contract.get("external").is_some()) || edef.get("fields").and_then(|x| x.get(&f)).is_some() || edef.get("computed").and_then(|x| x.get(&f)).is_some();
                if !ok {
                    errs.push(format!("{}: `{}` is not a field of {}", at, f, ename));
                }
            }
            for c in calls.iter().filter(|c| !basewright_expr::FUNCTIONS.contains(&c.as_str())) {
                errs.push(format!("{}: unknown function `{}`", at, c));
            }
            for p in link_paths(&ast) {
                if let Some(e) = link_path_error(contract, ename, edef, &p) {
                    errs.push(format!("{}: {}", at, e));
                }
            }
            for path in basewright_expr::paths(&ast).iter().filter(|p| p.len() > 2 && subject_path(p)) {
                let subject = contract["external"]["subject_entity"].as_str().and_then(|e| contract["entities"].get(e));
                let valid = subject.is_some_and(|def| match &path[2..] {
                    [field] => def["fields"].get(field).is_some(),
                    rest => crate::lookups::resolve(contract, def, rest).is_ok_and(|target| !target.computed),
                });
                if !valid {
                    errs.push(format!("{at}: `{}` does not resolve to a stored field from the subject entity", path.join(".")));
                }
            }
            for f in basewright_expr::references(&ast).0.iter().filter(|f| computed_reads_link(edef, f, 0)) {
                errs.push(format!("{}: `{}` is worked out through a link; an access rule reads a linked record only directly (`link.field`), never through a computed field", at, f));
            }
        }
        Some(Err(e)) => errs.push(format!("{}: does not parse: {}", at, e.0)),
        None => errs.push(format!("{}: must be an expression in quotes", at)),
    }
}

/// What is wrong with a path an access rule reads through a link, if anything:
/// it must exist (at most `lookups::MAX_HOPS` links), end on a stored field
/// that is not a file, pass no field with a `read` list (who sees a record
/// would then tell something about a value some people may not see), and
/// never come back to an entity already on the path.
fn link_path_error(contract: &Value, ename: &str, edef: &Value, p: &[String]) -> Option<String> {
    let shown = p.join(".");
    // a first part that is not a field is reported with the other unknown names
    edef.get("fields").and_then(|f| f.get(&p[0]))?;
    let target = match crate::lookups::resolve(contract, edef, p) {
        Ok(t) => t,
        Err(e) => return Some(e),
    };
    if target.computed {
        return Some(format!("`{}`: `{}` of {} is worked out; an access rule can read only a stored field through a link", shown, p[p.len() - 1], target.entity));
    }
    if target.def.get("type").and_then(|t| t.as_str()) == Some("file") {
        return Some(format!("`{}`: `{}` of {} is a file; an access rule must compare a value", shown, p[p.len() - 1], target.entity));
    }
    let mut seen = vec![ename.to_string()];
    let mut def = edef;
    let mut name = ename.to_string();
    for (i, seg) in p.iter().enumerate() {
        let fdef = def.get("fields").and_then(|f| f.get(seg))?;
        if fdef.get("read").is_some() {
            return Some(format!("`{}`: `{}` of {} has a `read` list, so an access rule cannot depend on it (who sees a record would tell something about it)", shown, seg, name));
        }
        if i == p.len() - 1 {
            break;
        }
        let t = crate::lookups::ref_target(def, seg)?;
        if seen.iter().any(|s| s == t) {
            return Some(format!("`{}` comes back to {}; an access rule cannot follow links in a loop", shown, t));
        }
        seen.push(t.to_string());
        name = t.to_string();
        def = contract.get("entities").and_then(|e| e.get(t))?;
    }
    None
}

/// Does computed field `name` read a value through a link, directly or
/// through other computed fields it uses?
fn computed_reads_link(edef: &Value, name: &str, depth: usize) -> bool {
    let Some(src) = edef.pointer(&format!("/computed/{}/expr", name)).and_then(|e| e.as_str()) else { return false };
    let Ok(ast) = basewright_expr::parse(src) else { return true };
    if depth > 16 || basewright_expr::paths(&ast).iter().any(|p| p.len() > 1 && p[0] != "user") {
        return true;
    }
    basewright_expr::references(&ast).0.iter().any(|f| f != name && computed_reads_link(edef, f, depth + 1))
}

/// Who can do what, role by role, for a person to read before approving a
/// change ("can any sales user see cost?").
pub fn summary(contract: &Value) -> Value {
    let empty = Map::new();
    let defs = role_defs(contract).unwrap_or(&empty);
    let mut roles = Map::new();
    for (role, def) in defs {
        let external = external_role(contract, role).then(|| crate::auth::ExternalActor {
            channel: String::new(), subject: String::new(), subject_id: Some(String::new()),
        });
        let actor = Actor { mailbox: None, send_from: None, external, via: crate::auth::Via::Screen, client: None, owner: None, key: false, name: String::new(), scope: crate::auth::Scope::Use, roles: vec![role.clone()], all_data: false };
        let mine = actor_roles(contract, &actor);
        let mut ents = Map::new();
        for (ename, edef) in contract.get("entities").and_then(|e| e.as_object()).into_iter().flatten() {
            let mut actions = Map::new();
            for action in ACTIONS {
                let grant = match granting(edef, &mine, &actor, action) {
                    None => json!("yes (no access rules on this entity)"),
                    Some(matching) => {
                        if matching.is_empty() {
                            json!("no")
                        } else if action != "delete" && actor.external.is_none()
                            && matching.iter().any(|r| r.get("fields").is_some())
                            && !matching.iter().any(|r| r.get("fields").is_none() && r.get("where").is_none())
                        {
                            json!(matching.iter().map(|r| {
                                let grant = match r.get("fields") {
                                    None => "all fields".to_string(),
                                    Some(fields) if names(Some(fields)).is_empty() => "only record metadata".to_string(),
                                    Some(fields) => format!("only {}", names(Some(fields)).join(", ")),
                                };
                                match r["where"].as_str() {
                                    Some(condition) => format!("{grant} where {condition}"),
                                    None => grant,
                                }
                            }).collect::<Vec<_>>().join("; "))
                        } else if matching.iter().any(|r| r.get("where").is_none()) {
                            json!("yes")
                        } else {
                            json!(format!("only where {}", matching.iter().filter_map(|r| r.get("where").and_then(|w| w.as_str())).collect::<Vec<_>>().join("  OR  ")))
                        }
                    }
                };
                actions.insert(action.to_string(), grant);
            }
            // a connector entity: its records are made and removed by the connector alone
            if let Some(c) = crate::connectors::source_of(edef) {
                for action in ["create", "delete"] {
                    actions.insert(action.to_string(), json!(format!("no (records come from the connector `{}`)", c)));
                }
            }
            let mut e = Value::Object(actions);
            // the linked records its conditions read, as `path: Entity`
            let wheres: Vec<&str> = ACTIONS.iter().flat_map(|a| granting(edef, &mine, &actor, a).unwrap_or_default()).filter_map(|r| r.get("where").and_then(|w| w.as_str())).collect();
            let through = needs(contract, edef, wheres.into_iter());
            if !through.is_empty() {
                e["reads_through_links"] = json!(through.iter().map(|(p, t)| (p.join("."), json!(t))).collect::<Map<String, Value>>());
            }
            e["hidden_fields"] = json!(hidden(contract, edef, &actor));
            let mut read_only: BTreeSet<String> = unwritable(contract, edef, &actor).difference(&hidden(contract, edef, &actor)).cloned().collect();
            // fields a connector fills: written by it alone
            read_only.extend(crate::connectors::from_fields(edef).into_iter().map(|(f, _, _)| f.clone()).filter(|f| !hidden(contract, edef, &actor).contains(f)));
            e["read_only_fields"] = json!(read_only);
            ents.insert(ename.clone(), e);
        }
        roles.insert(role.clone(), json!({"title": def.get("title"), "includes": mine, "entities": ents}));
    }
    json!({"roles": roles, "restricted_moves": crate::approvals::restricted_moves(contract),
        "note": "Admins can see and do everything. An entity with no access rules is open to everyone who can sign in. A lifecycle move not listed under restricted_moves is open to anyone who may update the record. A condition that reads through a link (`account.owner.login == user.name`; the records it reads are under reads_through_links) is checked against the linked records as stored, whether or not the person may read them; their values are never shown, and an empty link reads as null. A value looked up or totalled across such a link is shown only when reading one record means the person can read the other (the linked entity's condition is the same one seen from its side); otherwise it is in hidden_fields."})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scope;

    #[test]
    fn mail_metadata_keeps_private_source_selectors_and_sending_fields_out_of_use_scope() {
        let contract = json!({"entities": {
            "Mail": {"source": {"connector": "microsoft365.mail", "known": {
                "label": "known members", "emails": {"entity": "Contact", "field": "private_email"}
            }}},
            "Contact": {"fields": {"private_email": {"type": "email", "read": ["system"]}}},
            "OutgoingMail": {
                "send": {"connector": "microsoft365.mail", "for": "private_owner"},
                "fields": {"private_owner": {"type": "user", "read": ["system"], "write": ["system"]}}
            }
        }});
        let person = Actor { mailbox: None, send_from: None, external: None, via: crate::auth::Via::Mcp, owner: Some("member".into()), client: None,
            name: "member".into(), scope: Scope::Use, roles: vec![], all_data: false, key: false };
        let source = "/entities/Mail/source";
        let send = "/entities/OutgoingMail/send";
        for actor in [person.clone(), Actor { key: true, via: crate::auth::Via::Api, ..person.clone() }] {
            let meta = contract_for(&contract, &actor);
            assert_eq!(meta.pointer(source), Some(&json!({"connector": "microsoft365.mail"})));
            assert_eq!(meta.pointer(send), Some(&json!({"connector": "microsoft365.mail"})));
            assert!(meta["entities"]["Contact"]["fields"].get("private_email").is_none());
        }
        let owner = Actor { scope: Scope::Owner, all_data: true, ..person };
        let meta = contract_for(&contract, &owner);
        assert_eq!(meta.pointer(source), contract.pointer(source));
        assert_eq!(meta.pointer(send), contract.pointer(send));
    }

    fn contract() -> Value {
        json!({
            "roles": {"sales": {"title": "Sales"}, "manager": {"title": "Manager", "inherits": ["sales"]}},
            "entities": {
                "Company": {"fields": {"name": {"type": "text"}},
                    "computed": {
                        "deal_cost": {"type": "money", "rollup": {"entity": "Deal", "via": "company", "op": "sum", "field": "cost"}},
                        "deal_amount": {"type": "money", "rollup": {"entity": "Deal", "via": "company", "op": "sum", "field": "amount"}},
                        "note_count": {"type": "number", "rollup": {"entity": "Note", "via": "company", "op": "count"}}
                    }},
                "Note": {"fields": {"company": {"type": "ref", "entity": "Company"}}},
                "Deal": {
                    "fields": {
                        "company": {"type": "ref", "entity": "Company"},
                        "owner": {"type": "user"},
                        "amount": {"type": "money"},
                        "cost": {"type": "money", "read": ["manager"], "write": ["manager"]},
                        "stage": {"type": "enum", "values": ["Open", "Won"]}
                    },
                    "computed": {
                        "margin": {"type": "money", "expr": "amount - cost"},
                        "margin_pct": {"type": "number", "expr": "margin / amount"},
                        "double": {"type": "money", "expr": "amount * 2"}
                    },
                    "invariants": [{"id": "cost_ok", "expr": "cost >= 0"}, {"id": "amount_ok", "expr": "amount >= 0"}],
                    "lifecycle": {"field": "stage", "initial": "Open", "transitions": [
                        {"name": "win", "from": ["Open"], "to": "Won", "guard": "cost > 0"},
                        {"name": "reopen", "from": ["Won"], "to": "Open", "guard": "amount > 0"}
                    ]},
                    "access": [
                        {"roles": ["sales"], "allow": ["read", "create", "update"], "where": "owner == user.name"},
                        {"roles": ["manager"], "allow": ["all"]},
                        {"roles": ["sales"], "allow": ["read"], "where": "cost > 1000000"}
                    ]
                }
            }
        })
    }

    fn who(name: &str, roles: &[&str]) -> Actor {
        Actor { mailbox: None, send_from: None, external: None, via: crate::auth::Via::Screen, client: None, owner: Some(name.into()), key: false, name: name.into(), scope: Scope::Use, roles: roles.iter().map(|r| r.to_string()).collect(), all_data: false }
    }

    fn deal(c: &Value) -> &Value {
        &c["entities"]["Deal"]
    }

    #[test]
    fn find_leak_counts_source_fields_granted_with_a_where_rule() {
        let contract = json!({
            "roles": {"reader": {}},
            "entities": {
                "Source": {
                    "fields": {"name": {}, "description": {}, "notes": {}, "secret": {"read": []}},
                    "access": [
                        {"roles": ["reader"], "allow": ["read"], "fields": ["name"]},
                        {"roles": ["reader"], "allow": ["read"], "where": "name == user.name", "fields": ["description", "secret"]}
                    ]
                },
                "Destination": {
                    "fields": {"result": {}},
                    "access": [{"roles": ["reader"], "allow": ["read"]}]
                }
            }
        });
        let source = &contract["entities"]["Source"];
        let destination = &contract["entities"]["Destination"];
        let description = ["description".to_string()];
        assert_eq!(find_leak(&contract, destination, "result", source, &description), None);
        assert!(copy_leak(&contract, destination, "result", source, &description).is_some());
        for field in ["notes", "secret"] {
            assert_eq!(find_leak(&contract, destination, "result", source, &[field.into()]).as_deref(), Some("role `reader`"));
        }
    }

    #[test]
    fn sending_addresses_keep_access_decisions_actor_specific() {
        let mut c = contract();
        c["entities"]["Deal"]["access"][0]["where"] = json!("owner == user.send_from");
        let edef = deal(&c);
        let a = Actor { send_from: Some("a@example.test".into()), ..who("agent", &["sales"]) };
        let b = Actor { send_from: Some("b@example.test".into()), ..a.clone() };
        let record = json!({"owner": "a@example.test"});
        let links = Links::none(&c);
        with_shared_memo(&c, || {
            for (actor, allowed) in [(&a, true), (&b, false), (&a, true)] {
                assert_eq!(can_with(&links, edef, actor, "read", &record), allowed);
                hidden(&c, edef, actor);
            }
            assert!(SHARED.with(|s| s.borrow().as_ref().unwrap().1.is_empty()));
            hidden(&c, edef, &Actor { send_from: None, ..a.clone() });
            assert!(SHARED.with(|s| !s.borrow().as_ref().unwrap().1.is_empty()));
        });
    }

    #[test]
    fn roles_include_what_they_inherit_and_ignore_unknown_ones() {
        let c = contract();
        assert_eq!(effective(&c, &["manager".into()]).into_iter().collect::<Vec<_>>(), ["manager", "sales"]);
        assert!(effective(&c, &["nonsense".into()]).is_empty());
    }

    #[test]
    fn a_where_rule_grants_only_when_it_is_true_for_the_record() {
        let c = contract();
        let (sam, mei, fin) = (who("sam", &["sales"]), who("mei", &["manager"]), who("fin", &[]));
        let own = json!({"owner": "sam", "amount": 5});
        let other = json!({"owner": "siti", "amount": 5});
        assert!(can_with(&Links::none(&c), deal(&c), &sam, "read", &own));
        assert!(!can_with(&Links::none(&c), deal(&c), &sam, "read", &other));
        assert!(!can_with(&Links::none(&c), deal(&c), &sam, "delete", &own), "sales has no delete rule");
        assert!(can_with(&Links::none(&c), deal(&c), &mei, "delete", &other), "`all` covers every action");
        assert!(!can_with(&Links::none(&c), deal(&c), &fin, "read", &own), "no role, no access");
        assert!(can_with(&Links::none(&c), &c["entities"]["Note"], &fin, "delete", &json!({})), "no access rules: open");
        let admin = Actor { all_data: true, ..who("root", &[]) };
        assert!(can_with(&Links::none(&c), deal(&c), &admin, "delete", &other));
    }

    #[test]
    fn a_where_that_cannot_be_evaluated_denies() {
        let mut c = contract();
        c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": "owner =="}]);
        assert!(!can_with(&Links::none(&c), deal(&c), &who("sam", &["sales"]), "read", &json!({"owner": "sam"})));
        c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": true}]);
        assert!(!can_with(&Links::none(&c), deal(&c), &who("sam", &["sales"]), "read", &json!({"owner": "sam"})), "a where that is not an expression denies");
        c["entities"]["Deal"]["access"] = json!([{"roles": ["sales"], "allow": ["read"], "where": "owner"}]);
        assert!(!can_with(&Links::none(&c), deal(&c), &who("sam", &["sales"]), "read", &json!({"owner": "sam"})), "only an explicit true grants");
    }

    #[test]
    fn may_ever_ignores_where() {
        let c = contract();
        let sam = who("sam", &["sales"]);
        assert!(may_ever(&c, deal(&c), &sam, "update"));
        assert!(!may_ever(&c, deal(&c), &sam, "delete"));
        assert!(!may_ever(&c, deal(&c), &who("fin", &[]), "read"));
        assert!(may_ever(&c, &c["entities"]["Note"], &who("fin", &[]), "delete"));
    }

    #[test]
    fn hidden_covers_fields_and_everything_worked_out_from_them() {
        let c = contract();
        let sam = who("sam", &["sales"]);
        let h = hidden(&c, deal(&c), &sam);
        assert_eq!(h.iter().map(String::as_str).collect::<Vec<_>>(), ["cost", "margin", "margin_pct"], "margin_pct depends on cost through margin");
        assert!(hidden(&c, deal(&c), &who("mei", &["manager"])).is_empty());
        assert!(unwritable(&c, deal(&c), &sam).contains("cost"));
    }

    #[test]
    fn a_rollup_is_hidden_unless_every_child_and_the_totalled_field_are_readable() {
        let c = contract();
        let company = &c["entities"]["Company"];
        let h = hidden(&c, company, &who("sam", &["sales"]));
        assert!(h.contains("deal_cost"), "totals a hidden field");
        assert!(h.contains("deal_amount"), "sales may read only some deals");
        assert!(!h.contains("note_count"), "Note is open to everyone");
        assert!(hidden(&c, company, &who("mei", &["manager"])).is_empty());
    }

    #[test]
    fn an_expression_reveals_a_hidden_field_it_names_or_one_it_cannot_be_read_for() {
        let h: BTreeSet<String> = ["cost".to_string()].into();
        assert!(expr_reveals("cost > 0", &h));
        assert!(!expr_reveals("amount > 0", &h));
        assert!(expr_reveals("amount >", &h), "unreadable: assume it does");
    }

    #[test]
    fn the_contract_a_person_sees_names_no_hidden_field_anywhere() {
        let c = contract();
        let seen = contract_for(&c, &who("sam", &["sales"]));
        let d = &seen["entities"]["Deal"];
        assert!(d["fields"].get("cost").is_none() && d["computed"].get("margin").is_none());
        assert!(d["computed"].get("double").is_some());
        assert_eq!(d["invariants"].as_array().unwrap().len(), 1);
        let ts = d["lifecycle"]["transitions"].as_array().unwrap();
        assert!(ts[0].get("guard").is_none() && ts[0]["name"] == "win", "the move stays, its guard text goes");
        assert_eq!(ts[1]["guard"], "amount > 0");
        assert!(!d["access"].to_string().contains("cost"), "{}", d["access"]);
        assert_eq!(d["access"][0]["where"], "owner == user.name");
        assert_eq!(d["can"], json!({"create": true, "update": true, "delete": false, "merge": false}));
        assert!(!seen.to_string().contains("deal_cost") && seen["entities"]["Company"]["computed"].get("note_count").is_some());
        assert!(contract_for(&c, &who("fin", &[]))["entities"].get("Deal").is_none(), "an entity you can never read is left out");
    }

    #[test]
    fn the_summary_answers_who_can_do_what() {
        let s = summary(&contract());
        let sales = &s["roles"]["sales"]["entities"]["Deal"];
        assert_eq!(sales["read"], "only where owner == user.name  OR  cost > 1000000");
        assert_eq!(sales["delete"], "no");
        assert_eq!(s["roles"]["manager"]["entities"]["Deal"]["delete"], "yes");
        assert_eq!(s["roles"]["sales"]["entities"]["Note"]["read"], "yes (no access rules on this entity)");
        assert_eq!(sales["hidden_fields"], json!(["cost", "margin", "margin_pct"]));
    }

    /// Three levels (quote, line, split), each looking up computed values of
    /// the levels above while those roll it up: the shape of a quotation whose
    /// lines read the header's tax rate while the header totals the lines.
    /// The access walk reaches the same entity at the same depth along many
    /// routes; before it kept what it found, checking this took minutes.
    const HEADER_AND_LINES: &str = r#"
basewright: 1
app: { name: walk, title: Walk, version: "1.0.0" }
roles:
  clerk: { title: Clerk }
  manager: { title: Manager }
  admin: { title: Admin, inherits: [manager] }
  system: { title: System }
entities:
  Company:
    fields:
      name: { type: text, required: true }
      country: { type: enum, values: [MY, SG], default: MY }
      rate: { type: number, default: 0 }
      secret_rate: { type: number, read: [admin] }
  Quote:
    fields:
      number: { type: text, numbering: { pattern: "{company.name}-Q{seq:4}", on: create } }
      company: { type: ref, entity: Company, required: true }
      currency: { type: enum, values: [MYR, SGD], default: MYR }
      status: { type: enum, values: [DRAFT, ISSUED], default: DRAFT }
      company_name: { type: text }
      discount: { type: money, read: [manager] }
    computed:
      company_rate: { type: number, expr: "if(company.country == 'MY' && currency == 'MYR', company.rate, 0)" }
      local: { type: bool, expr: "company.country == 'MY' && currency == 'MYR'" }
      hidden_rate: { type: number, expr: "company.secret_rate" }
      line_amount: { type: money, rollup: { entity: Line, via: quote, op: sum, field: amount } }
      line_tax: { type: money, rollup: { entity: Line, via: quote, op: sum, field: tax } }
      line_cost: { type: money, rollup: { entity: Line, via: quote, op: sum, field: cost } }
      costed: { type: money, rollup: { entity: Line, via: quote, op: sum, field: amount, where: "cost != null" } }
      split_total: { type: money, rollup: { entity: Line, via: quote, op: sum, field: split_amount } }
      total: { type: money, expr: "line_amount + line_tax - coalesce(discount, 0)" }
      margin: { type: number, expr: "if(costed > 0, (costed - line_cost) / costed * 100, null)" }
    lifecycle:
      field: status
      initial: DRAFT
      transitions:
        - { name: issue, from: [DRAFT], to: ISSUED, guard: "line_amount > 0", set: { company_name: company.name } }
    access:
      - { roles: [clerk, manager, system], allow: [read, create, update] }
      - { roles: [admin], allow: [all] }
  Line:
    fields:
      quote: { type: ref, entity: Quote, required: true, part_of: true }
      qty: { type: number, required: true }
      price: { type: money, required: true }
      unit_cost: { type: money, read: [manager] }
      own_rate: { type: number }
    computed:
      amount: { type: money, expr: "qty * price" }
      rate: { type: number, expr: "if(quote.local, coalesce(own_rate, quote.company_rate), 0)" }
      tax: { type: money, expr: "amount * rate / 100 + coalesce(quote.hidden_rate, 0) * 0" }
      cost: { type: money, expr: "qty * unit_cost" }
      share_of_header: { type: number, expr: "if(quote.total > 0, amount / quote.total, 0)" }
      header_margin: { type: number, expr: "quote.margin" }
      split_amount: { type: money, rollup: { entity: Split, via: line, op: sum, field: amount } }
      split_cost: { type: money, rollup: { entity: Split, via: line, op: sum, field: cost } }
    invariants:
      - { id: draft_only, expr: "quote.status == 'DRAFT'" }
    access:
      - { roles: [clerk, manager, system], allow: [read, create, update, delete] }
      - { roles: [admin], allow: [all] }
  Split:
    fields:
      line: { type: ref, entity: Line, required: true, part_of: true }
      share: { type: number, required: true }
    computed:
      amount: { type: money, expr: "share * line.amount" }
      tax: { type: money, expr: "amount * line.rate / 100" }
      cost: { type: money, expr: "share * line.cost" }
      header_rate: { type: number, expr: "line.quote.company_rate" }
      header_total: { type: money, expr: "line.quote.total" }
      header_margin: { type: number, expr: "line.quote.margin" }
      line_share: { type: number, expr: "line.share_of_header" }
    invariants:
      - { id: draft_only, expr: "line.quote.status == 'DRAFT'" }
"#;

    #[test]
    fn header_and_lines_that_read_each_other_check_quickly() {
        let started = std::time::Instant::now();
        let c = crate::changes::parse_and_check(HEADER_AND_LINES).unwrap();
        for roles in [vec![], vec!["clerk"], vec!["manager"], vec!["admin"], vec!["system"], vec!["clerk", "manager"]] {
            let _ = contract_for(&c, &who("x", &roles));
        }
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(1), "checking a contract whose lines and header read each other took {:?}", took);
    }

    #[test]
    fn header_and_lines_hide_what_each_role_may_not_see() {
        let c = crate::changes::parse_and_check(HEADER_AND_LINES).unwrap();
        let e = &c["entities"];
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<String>>();
        let (clerk, manager) = (who("c", &["clerk"]), who("m", &["manager"]));
        // the admin-only company rate reaches the line tax through a lookup, then
        // the header totals, then what the lines and splits read of those totals
        assert_eq!(hidden(&c, &e["Quote"], &clerk), set(&["costed", "discount", "hidden_rate", "line_cost", "line_tax", "margin", "total"]));
        assert_eq!(hidden(&c, &e["Line"], &clerk), set(&["cost", "header_margin", "share_of_header", "split_cost", "tax", "unit_cost"]));
        assert_eq!(hidden(&c, &e["Split"], &clerk), set(&["cost", "header_margin", "header_total", "line_share"]));
        assert_eq!(hidden(&c, &e["Quote"], &manager), set(&["hidden_rate", "line_tax", "total"]));
        assert_eq!(hidden(&c, &e["Line"], &manager), set(&["share_of_header", "tax"]));
        assert_eq!(hidden(&c, &e["Split"], &manager), set(&["header_total", "line_share"]));
        for ent in ["Quote", "Line", "Split"] {
            assert!(hidden(&c, &e[ent], &who("a", &["admin"])).is_empty());
        }
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(lookup_hidden(&c, &e["Split"], &clerk, &path(&["line", "quote", "total"])));
        assert!(!lookup_hidden(&c, &e["Split"], &clerk, &path(&["line", "quote", "company_rate"])));
    }

    /// People, accounts they own or back up, and jobs on those accounts.
    fn linked() -> Value {
        json!({
            "roles": {"manager": {"title": "Manager"}, "clerk": {"title": "Clerk"}},
            "entities": {
                "Team": {"fields": {"code": {"type": "text"}}},
                "Person": {"fields": {"name": {"type": "text"}, "login": {"type": "user"}, "salary": {"type": "money", "read": ["clerk"]}, "photo": {"type": "file"}, "boss": {"type": "ref", "entity": "Person"}, "team": {"type": "ref", "entity": "Team"}},
                    "access": [{"roles": ["manager"], "allow": ["read"]}]},
                "Account": {"fields": {"name": {"type": "text"}, "owner": {"type": "ref", "entity": "Person"}, "backup": {"type": "ref", "entity": "Person"}, "parent": {"type": "ref", "entity": "Account"}},
                    "computed": {"label": {"type": "text", "expr": "name"}, "jobs": {"type": "number", "rollup": {"entity": "Job", "via": "account", "op": "count"}}},
                    "access": [{"roles": ["manager"], "allow": ["read"], "where": "owner.login == user.name || backup.login == user.name"}]},
                "Job": {"fields": {"account": {"type": "ref", "entity": "Account"}, "other": {"type": "ref", "entity": "Account"}, "title": {"type": "text"}},
                    "computed": {"account_name": {"type": "text", "expr": "account.name"}, "other_name": {"type": "text", "expr": "other.name"}},
                    "access": [{"roles": ["manager"], "allow": ["read", "create"], "where": "account.owner.login == user.name || account.backup.login == user.name"}]}
            }
        })
    }

    fn rule_errors(c: &Value, ent: &str, w: &str) -> String {
        let mut c = c.clone();
        c["entities"][ent]["access"] = json!([{"roles": ["manager"], "allow": ["read"], "where": w}]);
        check(&c).join("\n")
    }

    #[test]
    fn a_rule_reads_through_links_only_to_plain_stored_values() {
        let c = linked();
        assert_eq!(check(&c), Vec::<String>::new());
        assert_eq!(rule_errors(&c, "Job", "account.owner.team.code == user.name"), "", "three links");
        assert!(rule_errors(&c, "Job", "account.owner.boss.boss.login == user.name").contains("at most 3 links"));
        assert!(rule_errors(&c, "Job", "account.nmae == ''").contains("`nmae` is not a field of Account"));
        assert!(rule_errors(&c, "Job", "title.x == ''").contains("`title` is not a link"));
        assert!(rule_errors(&c, "Job", "account.label == ''").contains("is worked out; an access rule can read only a stored field"));
        assert!(rule_errors(&c, "Job", "account.jobs > 1").contains("is worked out"));
        assert!(rule_errors(&c, "Job", "account.owner.photo != null").contains("is a file"));
        assert!(rule_errors(&c, "Job", "account.owner.salary > 10").contains("`salary` of Person has a `read` list"));
        assert!(rule_errors(&c, "Account", "parent.owner.login == user.name").contains("comes back to Account"));
        assert!(rule_errors(&c, "Job", "account.parent.name == ''").contains("comes back to Account"));
        assert!(rule_errors(&c, "Person", "boss.login == user.name").contains("comes back to Person"));
        assert!(rule_errors(&c, "Job", "nope.x == ''").contains("`nope` is not a field of Job"));
        // a computed field of the record itself that reads through a link stays refused
        assert!(rule_errors(&c, "Job", "account_name == ''").contains("`account_name` is worked out through a link"));
    }

    fn rec(v: Value) -> Value {
        v
    }

    #[test]
    fn a_rule_through_links_reads_the_linked_records_as_stored_and_denies_on_doubt() {
        let c = linked();
        let job = &c["entities"]["Job"];
        let links = Links::none(&c);
        links.know("Person", rec(json!({"id": "p1", "name": "Ana", "login": "ana"})));
        links.know("Person", rec(json!({"id": "p2", "name": "Ben", "login": "ben"})));
        links.know("Account", rec(json!({"id": "a1", "owner": "p1", "backup": "p2"})));
        links.know("Account", rec(json!({"id": "a2", "owner": "p2"})));
        let (ana, ben, cid) = (who("ana", &["manager"]), who("ben", &["manager"]), who("cid", &["manager"]));
        let on = |a: &str| json!({"id": "j", "account": a});
        assert!(can_with(&links, job, &ana, "read", &on("a1")));
        assert!(can_with(&links, job, &ben, "read", &on("a1")), "the backup");
        assert!(!can_with(&links, job, &ana, "read", &on("a2")));
        assert!(can_with(&links, job, &ben, "read", &on("a2")), "an empty backup does not stop the owner");
        assert!(!can_with(&links, job, &cid, "read", &on("a1")));
        assert!(!can_with(&links, job, &ana, "read", &on("")), "an empty link");
        assert!(!can_with(&links, job, &ana, "read", &on("gone")), "a link to no record");
        assert!(!can_with(&links, job, &ana, "read", &json!({"id": "j"})), "no link at all");
        // a record never brings its own linked records
        let forged = json!({"id": "j", "account": "a2", "$links": {"account": {"owner": "p1"}, "account.owner": {"login": "ana"}}});
        assert!(!can_with(&links, job, &ana, "read", &forged));
        // nobody without the role; an admin always
        assert!(!can_with(&links, job, &who("ana", &["clerk"]), "read", &on("a1")));
        assert!(can_with(&links, job, &Actor { all_data: true, ..who("root", &[]) }, "read", &on("a2")));
        // `!=` against an empty link is true: the rule says so, so it grants
        let mut c2 = c.clone();
        c2["entities"]["Job"]["access"] = json!([{"roles": ["manager"], "allow": ["read"], "where": "account.backup.login != user.name"}]);
        let l2 = Links::none(&c2);
        l2.know("Account", rec(json!({"id": "a2", "owner": "p2"})));
        assert!(can_with(&l2, &c2["entities"]["Job"], &ana, "read", &on("a2")));
    }

    #[test]
    fn a_lookup_or_total_across_a_rule_link_shows_only_when_the_rules_match() {
        let c = linked();
        let m = who("ana", &["manager"]);
        let p = |s: &str| s.split('.').map(String::from).collect::<Vec<_>>();
        let job = &c["entities"]["Job"];
        // reading a job means reading its account: the same condition seen from the job
        assert!(!lookup_hidden(&c, job, &m, &p("account.name")));
        assert!(!lookup_hidden(&c, job, &m, &p("account.owner.name")), "people are open to managers");
        assert!(lookup_hidden(&c, job, &m, &p("other.name")), "the rule does not follow `other`");
        assert!(lookup_hidden(&c, job, &m, &p("account.owner.salary")));
        assert_eq!(hidden(&c, job, &m).into_iter().collect::<Vec<_>>(), ["other_name"]);
        assert!(!hidden(&c, &c["entities"]["Account"], &m).contains("jobs"), "every job of a readable account is readable");
        // the halves of the job's rule as two rules of the account: still the same
        let mut c2 = c.clone();
        c2["entities"]["Account"]["access"] = json!([
            {"roles": ["manager"], "allow": ["read"], "where": "owner.login == user.name"},
            {"roles": ["manager"], "allow": ["read"], "where": "backup.login == user.name"}]);
        assert!(!lookup_hidden(&c2, &c2["entities"]["Job"], &m, &p("account.name")));
        // ... but not the other way round: one account rule split over two job conditions is not shown to match
        assert!(hidden(&c2, &c2["entities"]["Account"], &m).contains("jobs"));
        // a looser job rule, or a stricter account rule, hides the lookup and the total
        for (ent, w) in [("Job", "account.owner.login == user.name || title == 'x'"), ("Account", "owner.login == user.name")] {
            let mut c3 = c.clone();
            c3["entities"][ent]["access"] = json!([{"roles": ["manager"], "allow": ["read"], "where": w}]);
            assert!(lookup_hidden(&c3, &c3["entities"]["Job"], &m, &p("account.name")), "{}", w);
            assert!(hidden(&c3, &c3["entities"]["Account"], &m).contains("jobs"), "{}", w);
        }
        // a second role whose job rule is not met on the account hides it too
        let mut c4 = c.clone();
        c4["entities"]["Job"]["access"].as_array_mut().unwrap().push(json!({"roles": ["clerk"], "allow": ["read"], "where": "title == 'x'"}));
        assert!(lookup_hidden(&c4, &c4["entities"]["Job"], &who("x", &["manager", "clerk"]), &p("account.name")));
        assert!(!lookup_hidden(&c4, &c4["entities"]["Job"], &m, &p("account.name")));
        assert!(lookup_leak(&c4, &c4["entities"]["Job"], "title", &p("account.name")).is_some());
        assert!(lookup_leak(&c, job, "title", &p("account.name")).is_none());
    }

    fn agreeing_links(expr: &str) -> Value {
        let mut c = json!({
            "basewright": 1, "app": {"name": "links", "title": "Links"},
            "roles": {"sm": {"title": "Sales"}, "system": {"title": "System"}},
            "entities": {
                "Person": {"fields": {"login": {"type": "user"}}},
                "Customer": {"fields": {"manager": {"type": "ref", "entity": "Person"}}},
                "Deal": {"fields": {"customer": {"type": "ref", "entity": "Customer"}}},
                "Quotation": {"fields": {
                    "customer": {"type": "ref", "entity": "Customer"},
                    "deal": {"type": "ref", "entity": "Deal", "part_of": true},
                    "x": {"type": "number"}, "a": {"type": "text"}, "b": {"type": "text"}
                }, "invariants": [{"id": "same_customer", "expr": expr, "message": "Customers must agree"}]}
            }
        });
        for ent in ["Deal", "Quotation"] {
            let e = &mut c["entities"][ent];
            e["fields"]["status"] = json!({"type": "enum", "values": ["NEW", "QUOTING"], "default": "NEW"});
            e["fields"]["note"] = json!({"type": "text"});
            e["lifecycle"] = json!({"field": "status", "initial": "NEW", "transitions": [{"name": "start_quoting", "from": ["NEW"], "to": "QUOTING"}]});
            e["access"] = json!([
                {"roles": ["sm"], "allow": ["read"], "where": "customer.manager.login == user.name"},
                {"roles": ["system"], "allow": ["all"]}
            ]);
        }
        c
    }

    #[test]
    fn access_agreeing_links_allow_automations_in_both_directions() {
        for reverse in [false, true] {
            for expr in ["customer == deal.customer", "deal.customer == customer", "deal == null || customer == deal.customer", "null == deal || deal.customer == customer"] {
                let mut c = agreeing_links(expr);
                c["automations"] = if reverse { json!({"quote": {
                    "run_as": "system", "when": {"entity": "Deal", "created": true}, "if": "status == 'NEW'",
                    "do": [{"for_each": {"entity": "Quotation", "via": "deal", "do": [{"move": "start_quoting"}]}}]
                }}) } else { json!({"deal": {
                    "run_as": "system", "when": {"entity": "Quotation", "created": true}, "if": "deal.status == 'NEW'",
                    "do": [{"move": "start_quoting", "record": "deal"}]
                }}) };
                crate::changes::parse_and_check(&c.to_string()).unwrap();
                // the optional form names the link the longer way starts with; another field or a non-null test proves nothing
                for invalid in [None, Some("customer == deal.customer && x > 0"), Some("a == b"), Some("customer == null || customer == deal.customer"), Some("x == null || customer == deal.customer"), Some("deal != null || customer == deal.customer")] {
                    let mut bad = c.clone();
                    bad["entities"]["Quotation"]["invariants"] = invalid.map(|expr| json!([{"id": "same_customer", "expr": expr}])).unwrap_or(json!([]));
                    let errs = crate::changes::parse_and_check(&bad.to_string()).unwrap_err().join("\n");
                    assert!(errs.contains("so it would tell them"), "{reverse}: {errs}");
                }
            }
        }
    }

    #[test]
    fn access_agreements_normalize_only_short_ref_chains() {
        let p = |s: &str| s.split('.').map(String::from).collect::<Vec<_>>();
        let mut c = agreeing_links("customer == deal.customer");
        let q = &c["entities"]["Quotation"];
        assert!(lookup_leak(&c, q, "note", &p("deal.status")).is_none());
        assert!(linked_copy_leak(&c, &c["entities"]["Deal"], "note", q, &p("x"), "deal", true).is_none());
        assert!(copy_leak(&c, &c["entities"]["Deal"], "note", q, &p("x")).is_some(), "unrelated copies still fail");
        for expr in ["customer == deal", "a == b", "customer != deal.customer", "customer == deal.customer && x > 0", "customer == deal.next.next.customer"] {
            c["entities"]["Deal"]["fields"]["next"] = json!({"type": "ref", "entity": "Deal"});
            c["entities"]["Quotation"]["invariants"][0]["expr"] = json!(expr);
            let q = &c["entities"]["Quotation"];
            assert!(agreements(&c, q).is_empty(), "{expr}");
            assert!(lookup_leak(&c, q, "note", &p("deal.status")).is_some(), "{expr}");
            assert!(linked_copy_leak(&c, &c["entities"]["Deal"], "note", q, &p("x"), "deal", true).is_some(), "{expr}");
        }
        c["entities"]["Quotation"]["fields"]["alternate"] = json!({"type": "ref", "entity": "Customer"});
        for expr in ["customer == alternate", "alternate == customer"] {
            c["entities"]["Quotation"]["invariants"][0]["expr"] = json!(expr);
            let equal = agreements(&c, &c["entities"]["Quotation"]);
            assert_eq!(shape(&basewright_expr::parse("customer.manager.login").unwrap(), None, &equal), "alternate.manager.login");
        }
        c["entities"]["Quotation"]["invariants"][0]["expr"] = json!("customer == deal.next.customer");
        assert_eq!(agreements(&c, &c["entities"]["Quotation"]).len(), 1, "three links count");
        // Runtime access still evaluates the original paths.
        let links = Links::none(&c);
        links.know("Customer", json!({"id": "c", "manager": "p"}));
        links.know("Person", json!({"id": "p", "login": "ana"}));
        assert!(can_with(&links, &c["entities"]["Quotation"], &who("ana", &["sm"]), "read", &json!({"customer": "c"})));
    }

    #[test]
    fn the_contract_and_the_summary_explain_rules_through_links() {
        let c = linked();
        let seen = contract_for(&c, &who("ana", &["manager"]));
        assert_eq!(seen["entities"]["Job"]["access"][0]["where"], "account.owner.login == user.name || account.backup.login == user.name");
        // someone who may never read the people does not see their field names in a rule
        let mut c2 = c.clone();
        c2["entities"]["Person"]["access"] = json!([{"roles": ["clerk"], "allow": ["read"]}]);
        let seen = contract_for(&c2, &who("ana", &["manager"]));
        assert_eq!(seen["entities"]["Job"]["access"][0]["where"], "(a condition on a field you cannot see)");
        let s = summary(&c);
        assert_eq!(s["roles"]["manager"]["entities"]["Job"]["reads_through_links"], json!({"account": "Account", "account.owner": "Person", "account.backup": "Person"}));
        assert!(s["roles"]["clerk"]["entities"]["Job"].get("reads_through_links").is_none());
        assert!(s["note"].as_str().unwrap().contains("never shown"));
    }
}

/// Only proven-equivalent predicates are eligible for SQL paging.
#[derive(Debug)]
pub enum AccessSql { All, Pred(String, Vec<crate::db::Param>), Untranslatable }

/// The mailbox-only part also narrows candidate scans with a result limit,
/// even when a contract's own access rules must be evaluated in Rust.
pub(crate) fn mailbox_read_sql(db: &Db, edef: &Value, actor: &Actor) -> Option<(String, Vec<crate::db::Param>)> {
    let addresses = actor.mailbox.as_ref()?;
    if !mailbox_scoped(edef, actor) {
        return None;
    }
    // Same whitespace as str::trim. Both backends fold ASCII case only here.
    const WHITESPACE: &str = "\u{0009}\u{000a}\u{000b}\u{000c}\u{000d}\u{0020}\u{0085}\u{00a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";
    let clauses = mailbox_fields(edef).map(|field| {
        let value = db.data_field(field);
        let kind = db.data_kind(field);
        if db.is_postgres() {
            format!("({kind} = 'string' AND EXISTS (
                SELECT 1 FROM unnest(string_to_array({value}, ',')) AS mailbox_entry(value)
                WHERE lower(btrim(mailbox_entry.value, ?2) COLLATE \"C\") IN (SELECT value FROM jsonb_array_elements_text(CAST(?1 AS TEXT)::jsonb))))")
        } else {
            // JSON-escape the text before turning its commas into array delimiters.
            format!("({kind} = 'text' AND EXISTS (
                SELECT 1 FROM json_each(replace(json_array(CAST({value} AS TEXT)), ',', '\",\"')) AS mailbox_entry
                WHERE lower(trim(mailbox_entry.value, ?2)) IN (SELECT value FROM json_each(?1))))")
        }
    }).collect::<Vec<_>>();
    Some((format!("({})", clauses.join(" OR ")), crate::params![json!(addresses.iter().map(str::to_ascii_lowercase).collect::<Vec<_>>()).to_string(), WHITESPACE]))
}

pub fn read_sql(db: &Db, contract: &Value, edef: &Value, actor: &Actor) -> AccessSql {
    let mailbox = mailbox_read_sql(db, edef, actor);
    let only_mailbox = || mailbox.clone().map_or(AccessSql::All, |(sql, binds)| AccessSql::Pred(sql, binds));
    if unrestricted(actor) { return only_mailbox(); }
    let mine = actor_roles(contract, actor);
    let Plan::Rules { conditions, needed } = plan_for(contract, edef, &mine, actor, "read") else { return only_mailbox() };
    if needed.iter().any(|(_, target)| mailbox_scoped(&contract["entities"][target], actor)) {
        return AccessSql::Untranslatable;
    }
    let links = Links::new(db, contract);
    let (mailbox_sql, binds) = mailbox.unzip();
    let mut binds = binds.unwrap_or_default();
    let mut clauses = vec![];
    for condition in conditions {
        let e = if condition.subject { links.bind_subject(actor, &condition.expr) } else { condition.expr };
        let Some(sql) = translate_read(db, contract, edef, actor, &mine, &e, &mut binds) else { return AccessSql::Untranslatable };
        clauses.push(format!("({sql})"));
    }
    let rules = if clauses.is_empty() { "1 = 0".into() } else { clauses.join(" OR ") };
    let sql = match mailbox_sql {
        Some(mailbox) => format!("{mailbox} AND ({rules})"),
        None => rules,
    };
    AccessSql::Pred(sql, binds)
}

fn translate_read(db: &Db, contract: &Value, edef: &Value, actor: &Actor, mine: &BTreeSet<String>, e: &Expr, binds: &mut Vec<crate::db::Param>) -> Option<String> {
    if let Kind::Bin(op, l, r) = &e.kind {
        if op == "&&" || op == "||" {
            let l = translate_read(db, contract, edef, actor, mine, l, binds)?;
            let r = translate_read(db, contract, edef, actor, mine, r, binds)?;
            return Some(format!("({l} {} {r})", if op == "&&" { "AND" } else { "OR" }));
        }
    }
    if basewright_expr::paths(e).iter().all(|p| p.first().is_some_and(|p| p == "user")) {
        let mut b = basewright_engine::bindings(edef, &json!({}));
        if let Some(o) = b.as_object_mut() { o.remove(LINKS_KEY); o.insert("user".into(), user_value(actor, mine)); }
        return match basewright_expr::eval(e, &b) { Ok(Value::Bool(true)) => Some("1 = 1".into()), Ok(Value::Bool(false) | Value::Null) => Some("1 = 0".into()), _ => None };
    }
    if let Kind::In(left, right) = &e.kind {
        actor.external.as_ref()?;
        let Kind::List(values) = &right.kind else { return None };
        let mut clauses = Vec::with_capacity(values.len());
        for value in values {
            let equal = Expr { kind: Kind::Bin("==".into(), left.clone(), Box::new(value.clone())), text: e.text.clone() };
            clauses.push(translate_read(db, contract, edef, actor, mine, &equal, binds)?);
        }
        return Some(if clauses.is_empty() { "1 = 0".into() } else { format!("({})", clauses.join(" OR ")) });
    }
    let Kind::Bin(op, l, r) = &e.kind else { return None };
    if op != "==" { return None; }
    let text = |e: &Expr| match &e.kind {
        Kind::Lit(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Kind::Path(p) if p == &["user", "name"] && !actor.name.is_empty() => Some(actor.name.clone()),
        Kind::Path(p) if p == &["user", "mailbox"] => actor.mailbox.as_ref().map(|m| m.first().to_owned()),
        Kind::Path(p) if p == &["user", "send_from"] => actor.send_from.clone(),
        _ => None,
    };
    let (p, value) = match (&l.kind, text(r), &r.kind, text(l)) {
        (Kind::Path(p), Some(v), _, _) if p.first().is_some_and(|f| f != "user") => (p, v),
        (_, _, Kind::Path(p), Some(v)) if p.first().is_some_and(|f| f != "user") => (p, v),
        _ => return None,
    };
    if p.len() > crate::lookups::MAX_HOPS + 1 { return None; }
    fn path_sql(db: &Db, contract: &Value, edef: &Value, p: &[String], mark: &str) -> Option<String> {
        let f = p.first()?;
        if p.len() == 1 && matches!(f.as_str(), "id" | "created_at" | "updated_at") { return Some(format!("\"{f}\" = {mark}")); }
        edef.get("fields")?.get(f)?;
        let kind = if db.is_postgres() { "string" } else { "text" };
        let guard = format!("{} = '{kind}'", db.data_kind(f));
        let field = db.data_field(f);
        if p.len() == 1 { return Some(format!("({guard} AND {field} = {mark})")); }
        let target = crate::lookups::ref_target(edef, f)?;
        let tdef = contract.get("entities")?.get(target)?;
        let next = path_sql(db, contract, tdef, &p[1..], mark)?;
        Some(format!("({guard} AND {field} IN (SELECT id FROM \"{target}\" WHERE {next}))"))
    }
    let sql = path_sql(db, contract, edef, p, &format!("?{}", binds.len()+1))?;
    binds.push(crate::db::Param::Text(value));
    Some(sql)
}
