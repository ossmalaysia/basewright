//! Static contract checks. Never called from the runtime contract parser.
use crate::access;
use basewright_expr::{Expr, Kind};
use serde_json::Value;
use std::collections::HashMap;
mod expressions;
mod settings;
pub use settings::nearest;
pub(crate) use settings::extension;

pub(crate) fn setting_names(level: &str) -> impl Iterator<Item = &'static str> {
    settings::allowed(level).1.split_whitespace()
}

pub(crate) fn setting_hint(level: &str, key: &str) -> String {
    settings::suggest(key, setting_names(level))
}

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub key: String,
    pub at: String,
    pub message: String,
}

/// CLI entry point. The runtime parser still owns syntax and name errors.
pub fn validate(yaml: &str) -> Result<Value, Vec<String>> {
    let result = crate::changes::parse_and_check(yaml);
    let mut errors = result.as_ref().err().cloned().unwrap_or_default();
    let raw;
    let contract = match &result {
        Ok(c) => c,
        Err(_) => {
            let Ok(value) = serde_yaml::from_str::<Value>(yaml) else {
                return result;
            };
            raw = value;
            &raw
        }
    };
    errors.extend(check(contract).into_iter().map(|f| f.message));
    if errors.is_empty() {
        result
    } else {
        Err(errors)
    }
}

/// Findings describe a parsed contract. The comparison key stays private to
/// review, since it can contain a complete expression.
pub fn check(contract: &Value) -> Vec<Finding> {
    access::with_shared_memo(contract, || scan(contract))
}

fn scan(contract: &Value) -> Vec<Finding> {
    let mut s = Scan {
        c: contract,
        out: vec![],
        vars: HashMap::new(),
        cache: HashMap::new(),
    };
    s.settings(contract, "", "contract");
    let external = &contract["external"];
    s.expr(strv(&external["subject_entity"]), &external["exclude_where"], "external.exclude_where", Bool);
    s.entity_names();
    for (name, d) in map(&contract["entities"]) {
        s.entity(name, d);
    }
    for (name, a) in map(&contract["automations"]) {
        s.vars.clear();
        let at = format!("automations.{name}");
        let source = a["when"]["entity"]
            .as_str()
            .or(a["for"]["entity"].as_str())
            .unwrap_or("");
        s.expr(source, &a["for"]["where"], &format!("{at}.for.where"), Bool);
        for (k, v) in map(&a["let"]) {
            let t = s.expr(source, v, &format!("{at}.let.{k}"), Unknown);
            s.vars.insert(k.clone(), t);
        }
        s.expr(source, &a["if"], &format!("{at}.if"), Bool);
        s.steps(
            source,
            &at,
            &a["do"],
            &crate::automations::actor(name, a),
            false,
        );
    }
    for (part, k) in [("views", "on"), ("exports", "entity")] {
        for (name, v) in map(&contract[part]) {
            s.vars.clear();
            if part == "views" {
                let at = format!("views.{name}");
                s.settings(
                    v,
                    &at,
                    if v["layout"] == "dashboard" {
                        "dashboard"
                    } else {
                        "view"
                    },
                );
                s.settings(&v["chart"], &format!("{at}.chart"), "chart");
                s.settings(&v["calendar"], &format!("{at}.calendar"), "calendar");
                for (i, tile) in list(&v["tiles"]).enumerate() {
                    s.settings(tile, &format!("{at}.tiles[{i}]"), "tile");
                }
                for (key, measure) in map(&v["measures"]) {
                    if let Some(condition) = measure.as_str().and_then(crate::views::condition) {
                        s.expr(
                            strv(&v[k]),
                            &Value::from(condition),
                            &format!("{at}.measures.{key}"),
                            Bool,
                        );
                    }
                }
            }
            s.expr(
                strv(&v[k]),
                &v["where"],
                &format!("{part}.{name}.where"),
                Bool,
            );
        }
    }
    s.out
}

pub(crate) fn compare(old: &Value, new: &Value) -> (Vec<String>, Vec<String>) {
    let proposed = check(new);
    if proposed.is_empty() {
        return Default::default();
    }
    // Duplicating an offending step introduces one new occurrence. Moving it
    // or inserting an unrelated action leaves the multiset unchanged.
    let mut keys = HashMap::new();
    for f in check(old) {
        *keys.entry(f.key).or_insert(0usize) += 1;
    }
    let (mut added, mut kept) = (vec![], vec![]);
    for f in proposed {
        if let Some(left) = keys.get_mut(&f.key).filter(|n| **n > 0) {
            *left -= 1;
            kept.push(f.message)
        } else {
            added.push(f.message)
        }
    }
    (added, kept)
}

fn map(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}
fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn strv(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

struct Scan<'a> {
    c: &'a Value,
    out: Vec<Finding>,
    vars: HashMap<String, Ty>,
    cache: HashMap<String, std::rc::Rc<Expr>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ty {
    Unknown,
    Null,
    Num,
    Bool,
    Text,
    Options(Vec<String>),
    Literal(String),
    Date,
    DateTime,
    List(Box<Ty>),
    Record(String),
    File,
}
use Ty::*;

fn literal(v: &Value) -> Ty {
    match v {
        Value::Null => Null,
        Value::Bool(_) => Bool,
        Value::Number(_) => Num,
        Value::String(x) => Literal(x.clone()),
        Value::Array(a) => List(Box::new(common(a.iter().map(literal)))),
        _ => Unknown,
    }
}
fn common(mut types: impl Iterator<Item = Ty>) -> Ty {
    types
        .next()
        .map(|first| {
            types.fold(first, |a, b| match (a, b) {
                (Null, x) | (x, Null) => x,
                (a, b) if a == b => a,
                (a, b) if a.text() && b.text() => match (a.choices(), b.choices()) {
                    (Some(mut x), Some(y)) => {
                        x.extend(y);
                        x.sort();
                        x.dedup();
                        Options(x)
                    }
                    _ => Text,
                },
                _ => Unknown,
            })
        })
        .unwrap_or(Unknown)
}
impl Ty {
    fn text(&self) -> bool {
        matches!(
            self,
            Text | Date | DateTime | Literal(_) | Options(_) | Record(_)
        )
    }
    fn choices(&self) -> Option<Vec<String>> {
        match self {
            Options(v) => Some(v.clone()),
            Literal(v) => Some(vec![v.clone()]),
            _ => None,
        }
    }
    fn label(&self) -> &str {
        match self {
            Num => "a number",
            Bool => "true or false",
            List(_) => "a list",
            Date => "a date",
            DateTime => "a date and time",
            File => "a file",
            Record(_) => "a link",
            Null => "null",
            Unknown => "unknown",
            _ => "text",
        }
    }
    fn accepts(&self, other: &Ty) -> bool {
        matches!(self, Unknown | Null)
            || matches!(other, Unknown | Null)
            || self == other
            || self.text() && other.text()
            || matches!((self, other), (List(_), List(_)))
    }
}
fn declared(f: &Value) -> Ty {
    match strv(&f["type"]) {
        "number" | "money" => Num,
        "text" | "email" | "user" | "url" | "phone" => Text,
        "date" => Date,
        "datetime" => DateTime,
        "bool" => Bool,
        "ref" => Record(strv(&f["entity"]).into()),
        "refs" => List(Box::new(Record(strv(&f["entity"]).into()))),
        "file" if f["multiple"] == true => List(Box::new(File)),
        "file" => File,
        "enum" if f["values"].is_array() && list(&f["values"]).all(Value::is_string) => {
            Options(list(&f["values"]).map(|v| strv(v).into()).collect())
        }
        _ => Unknown,
    }
}

impl Scan<'_> {
    fn add(&mut self, at: &str, kind: &str, bad: &str, why: String) {
        self.out.push(Finding {
            key: format!("{at}:{kind}:{bad}"),
            at: at.into(),
            message: format!("{at}: {why}"),
        })
    }
    /// Names that would share a table. SQLite ignores capitals in the name of
    /// a table, and `_` starts the names of Basewright's own.
    fn entity_names(&mut self) {
        let mut seen: HashMap<String, &String> = HashMap::new();
        for (name, _) in map(&self.c["entities"]) {
            let at = format!("entities.{name}");
            let lower = name.to_ascii_lowercase();
            if name.starts_with('_') {
                let message = format!("{at}: the name of an entity can't start with `_`; Basewright's own tables do");
                self.out.push(Finding { key: format!("own table {lower}"), at: at.clone(), message });
            }
            if let Some(other) = seen.get(&lower) {
                let message = format!("{at}: differs from `{other}` only in capitals, so both would keep their records in one table; choose another name");
                self.out.push(Finding { key: format!("same table {lower}"), at, message });
            }
            seen.insert(lower, name);
        }
    }

    fn entity(&mut self, name: &str, d: &Value) {
        let p = format!("entities.{name}");
        self.settings(d, &p, "entity");
        for (key, part) in [("invariants", "expr"), ("access", "where")] {
            if let Some(rules) = d[key].as_object() {
                for (id, rule) in rules {
                    let at = format!("{p}.{key}.{id}");
                    self.settings(
                        rule,
                        &at,
                        if key == "invariants" {
                            "invariant"
                        } else {
                            "access rule"
                        },
                    );
                    self.expr(name, &rule[part], &format!("{at}.{part}"), Bool);
                }
            }
        }
        for (id, rel) in map(&d["related"]) {
            self.expr(
                strv(&rel["entity"]),
                &rel["where"],
                &format!("{p}.related.{id}.where"),
                Bool,
            );
        }
        self.expr(
            name,
            &d["calendar_push"]["where"],
            &format!("{p}.calendar_push.where"),
            Bool,
        );
        self.expr(name, &d["skills"]["when"], &format!("{p}.skills.when"), Bool);
        for (id, create) in map(&d["create_from"]) {
            self.expr(
                name,
                &create["when"],
                &format!("{p}.create_from.{id}.when"),
                Bool,
            );
        }
        for (n, f) in map(&d["fields"]) {
            let at = format!("{p}.fields.{n}");
            self.settings(f, &at, "field");
            self.expr(name, &f["public"], &format!("{at}.public"), Bool);
            if f.get("was").is_some() {
                self.add(&at,"rename",&f["was"].to_string(),"`was` cannot carry over a rename yet. Keep the original field or its data will be lost.".into())
            }
            for k in ["min", "max", "pattern"] {
                if f.get(k).is_some()
                    && !(k == "max" && matches!(strv(&f["type"]), "refs" | "text"))
                {
                    self.add(
                        &at,
                        "ignored",
                        k,
                        format!(
                            "`{k}` is ignored on this field. Use an invariant to enforce the rule."
                        ),
                    )
                }
            }
            let v = &f["default"];
            if !v.is_null() && v != "current_user" && v != "" && crate::clock_default(f).is_none() {
                if let Some(text) = v.as_str() {
                    let valid = match declared(f) {
                        Date => crate::is_iso_date(text),
                        _ if f["type"] == "email" => crate::is_email(text.trim()),
                        _ if f["type"] == "url" => crate::is_url(text.trim()),
                        _ if f["type"] == "phone" => crate::is_phone(text.trim()),
                        DateTime => basewright_expr::normalize_datetime(text).is_some(),
                        _ => true,
                    };
                    if !valid {
                        let kind = strv(&f["type"]);
                        let example = match kind {
                            "date" => "YYYY-MM-DD",
                            "datetime" => "2027-01-01T12:00:00Z",
                            "email" => "person@example.test",
                            "phone" => "+1 555 123 4567",
                            _ => "https://example.test",
                        };
                        self.add(&format!("{at}.default"),"format default",text,format!("This default does not match `{kind}`. Use a value such as `{example}`."));
                    }
                }
                self.assign(
                    &format!("{at}.default"),
                    &declared(f),
                    &literal(v),
                    &v.to_string(),
                );
            }
        }
        for (n, f) in map(&d["computed"]) {
            let at = format!("{p}.computed.{n}");
            self.settings(f, &at, "computed field");
            // Computed text is formatted for display. Stored text still
            // goes through the write validator.
            let expected = if f["type"] == "text" {
                Unknown
            } else {
                declared(f)
            };
            self.expr(name, &f["expr"], &format!("{at}.expr"), expected.clone());
            let r = &f["rollup"];
            if r.is_object() {
                let at = format!("{at}.rollup");
                self.settings(r, &at, "rollup");
                let (child, field, op) = (strv(&r["entity"]), strv(&r["field"]), strv(&r["op"]));
                let t = self.field(child, field);
                let invalid_numeric =
                    matches!(op, "sum" | "avg" | "min" | "max") && !Num.accepts(&t);
                if invalid_numeric {
                    let fix = match (op, &t) {
                        ("min" | "max", Date | DateTime) => format!(
                            "Use `op: {}` with `by: {field}`.",
                            if op == "min" { "earliest" } else { "latest" }
                        ),
                        _ => "Choose a number or money field.".into(),
                    };
                    self.add(&at,"rollup",&format!("{op}:{child}.{field}"),format!("`{op}` works on numbers and `{child}.{field}` is {}, so the result would be empty. {fix}",t.label()));
                }
                let result = match op {
                    _ if invalid_numeric => Unknown,
                    "sum" | "avg" | "count" => Num,
                    "latest" | "earliest" | "min" | "max" => t,
                    _ => Unknown,
                };
                self.assign(&at, &expected, &result, &format!("{op}({child}.{field})"));
                self.expr(child, &r["where"], &format!("{at}.where"), Bool);
            }
        }
        for (part, key, level) in [
            ("invariants", "expr", "invariant"),
            ("access", "where", "access rule"),
        ] {
            for rule in list(&d[part]) {
                let at = match rule["id"].as_str() {
                    Some(id) => format!("{p}.{part}.{id}"),
                    None => format!("{p}.{part}"),
                };
                self.settings(rule, &at, level);
                self.expr(name, &rule[key], &format!("{at}.{key}"), Bool);
            }
        }
        for (doc, v) in map(&d["documents"]) {
            let at = format!("{p}.documents.{doc}");
            self.expr(name, &v["when"], &format!("{at}.when"), Bool);
            self.expr(
                strv(&v["layout_from"]["entity"]),
                &v["layout_from"]["where"],
                &format!("{at}.layout_from.where"),
                Bool,
            );
        }
        let l = &d["lifecycle"];
        self.settings(l, &format!("{p}.lifecycle"), "lifecycle");
        let stage = strv(&l["field"]);
        let opts = self.field(name, stage);
        let states: Vec<_> = list(&l["states"])
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        let expected = if states.is_empty() {
            opts.clone()
        } else {
            Options(states)
        };
        if let Some(f) = d["fields"].get(stage) {
            if f["default"].is_string()
                && f["default"] != l["initial"]
                && f["default"] != ""
                && l["initial"].is_string()
            {
                self.add(&format!("{p}.fields.{stage}.default"),"initial mismatch",&f["default"].to_string(),format!("This default starts a record outside its initial state. Use `default: {}` or remove the default.",strv(&l["initial"])));
            }
        }
        if l["initial"].is_array() {
            self.add(
                &format!("{p}.lifecycle.initial"),
                "initial",
                &l["initial"].to_string(),
                "A record can start in only one state. Give one state such as `initial: Draft`."
                    .into(),
            )
        }
        for k in ["initial", "terminal", "states"] {
            for v in list(&l[k]).chain(std::iter::once(&l[k]).filter(|v| v.is_string())) {
                self.option(&format!("{p}.lifecycle.{k}"), &opts, &literal(v), k);
            }
        }
        for t in list(&l["transitions"]) {
            let id = t["name"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| format!("{}->{}", t["from"], t["to"]));
            let at = format!("{p}.lifecycle.transitions.{id}");
            self.settings(t, &at, "transition");
            if t["guard"].as_str().is_some_and(|g| g.trim() == "false") {
                self.add(&format!("{at}.guard"),"false guard","false","This guard stops every attempt. Remove it or give a condition that can be true.".into());
            }
            for creation in list(&t["creates"]) {
                let dest = strv(&creation["entity"]);
                let child = creation["for_each"]["entity"].as_str().unwrap_or(name);
                self.expr(
                    child,
                    &creation["for_each"]["where"],
                    &format!("{at}.creates.{dest}.for_each.where"),
                    Bool,
                );
                for (k, v) in map(&creation["data"]) {
                    self.expr(
                        child,
                        v,
                        &format!("{at}.creates.{dest}.data.{k}"),
                        self.field(dest, k),
                    );
                }
            }
            self.expr(name, &t["guard"], &format!("{at}.guard"), Bool);
            for (k, v) in map(&t["set"]) {
                self.expr(name, v, &format!("{at}.set.{k}"), self.field(name, k));
            }
            if let Some(from) = t["from"].as_str() {
                self.add(
                    &format!("{at}.from"),
                    "scalar source",
                    from,
                    format!("A move reads a list of starting states. Use `from: [{from}]`."),
                );
            }
            for v in list(&t["from"]).chain([&t["to"]]) {
                let choices = match (&opts, &expected) {
                    (Options(values), _)
                        if !values.is_empty() && !values.iter().any(|x| x == v) =>
                    {
                        &opts
                    }
                    _ => &expected,
                };
                self.option(&at, choices, &literal(v), "state");
            }
            if t["roles"].is_array()
                && list(&t["roles"]).all(|r| {
                    r.is_string()
                        && r != "*"
                        && r != "connector"
                        && self.c["roles"].get(strv(r)).is_none()
                })
            {
                self.add(
                    &at,
                    "roles",
                    &t["roles"].to_string(),
                    "No defined role can make this move. Give a role from `roles`.".into(),
                )
            }
        }
    }
}

impl Scan<'_> {
    fn steps(
        &mut self,
        source: &str,
        path: &str,
        steps: &Value,
        actor: &crate::auth::Actor,
        inner: bool,
    ) {
        for step in list(steps) {
            let at = format!("{path}.do");
            self.expr(source, &step["if"], &format!("{at}.if"), Bool);
            if let Some(fe) = step.get("for_each") {
                let child = strv(&fe["entity"]);
                // Only the peer selector receives trigger. Each child starts
                // with its own aliases, which live to the end of its steps.
                let saved = std::mem::take(&mut self.vars);
                if fe["same"].is_array() {
                    self.vars.insert("trigger".into(), Record(source.into()));
                }
                let sub = format!("{at}.for_each.{child}");
                self.expr(child, &fe["where"], &format!("{sub}.where"), Bool);
                self.vars.clear();
                if !inner {
                    self.steps(child, &sub, &fe["do"], actor, true);
                }
                self.vars = saved;
                continue;
            }
            let (op, target, data, action) = if let Some(v) = step.get("create") {
                ("create", strv(&v["entity"]), &v["data"], "create")
            } else if step.get("update").is_some() || step.get("move").is_some() {
                let moving = step.get("move").is_some();
                let rec = if moving {
                    &step["record"]
                } else {
                    &step["update"]["record"]
                };
                let target = rec
                    .as_str()
                    .and_then(|f| crate::lookups::ref_target(&self.c["entities"][source], f))
                    .unwrap_or(source);
                (
                    if moving { "move" } else { "update" },
                    target,
                    &step["update"]["set"],
                    "update",
                )
            } else {
                continue;
            };
            let d = &self.c["entities"][target];
            let role = actor.roles.first().map(String::as_str).unwrap_or("");
            let at = format!("{at}.{op}");
            let identity = format!(
                "{target}:{}",
                step["record"]
                    .as_str()
                    .or(step["update"]["record"].as_str())
                    .unwrap_or("")
            );
            let start = self.out.len();

            let stage = strv(&d["lifecycle"]["field"]);
            let moving = op == "move"
                || action == "update" && !stage.is_empty() && data.get(stage).is_some();

            // The current record must pass update even for a move-only PATCH.
            let blocked = !access::may_ever(self.c, d, actor, action);
            let mut forbidden = vec![];
            let unwritable = access::unwritable(self.c, d, actor);
            if op == "move" && !stage.is_empty() && unwritable.contains(stage) {
                forbidden.push(stage);
            }
            if let Some(link) = step["create"]["link"].as_str() {
                if unwritable.contains(link)
                    || !access::may_write_field(self.c, d, actor, action, link)
                {
                    forbidden.push(link)
                }
            }
            for (k, v) in map(data) {
                let at = format!("{at}.{}.{k}", if op == "create" { "data" } else { "set" });
                let expected = self.field(target, k);
                self.expr(source, v, &at, expected);
                let field = &d["fields"][k];
                let exempt = moving
                    && (k == stage
                        || list(&d["lifecycle"]["transitions"])
                            .any(|t| list(&t["inputs"]).any(|i| i == k)));
                let automatic = op == "create"
                    && field["default"] == "current_user"
                    && (v.is_null()
                        || matches!(v.as_str().map(str::trim), Some("''" | "null" | "\"\"")));
                if !automatic
                    && (unwritable.contains(k)
                        || !exempt && !access::may_write_field(self.c, d, actor, action, k))
                {
                    forbidden.push(k.as_str())
                }
            }
            let mv = strv(&step["move"]);
            let roles = access::effective(self.c, &actor.roles);
            let denied = op == "move"
                && list(&d["lifecycle"]["transitions"]).any(|t| t["name"] == mv)
                && list(&d["lifecycle"]["transitions"])
                    .filter(|t| t["name"] == mv)
                    .all(|t| {
                        t["roles"].is_array() && !list(&t["roles"]).any(|r| roles.contains(strv(r)))
                    });
            if !role.is_empty() && d.is_object() {
                if blocked {
                    self.add(&at,"record access",&format!("{role}:{action}"),
                        format!("`{role}` cannot {action} `{target}`. Choose a run_as role with {action} access."));
                }
                if denied {
                    self.add(&at,"move access",&format!("{role}:{mv}"),format!("`{role}` cannot make move `{mv}` on `{target}`. Choose a run_as role allowed on this transition."));
                }
                forbidden.sort_unstable();
                forbidden.dedup();
                for field in forbidden {
                    self.add(&at,"field access",&format!("{role}:{action}:{field}"),format!("`{role}` cannot write `{target}.{field}`. Choose a run_as role allowed to write this field."));
                }
            }
            for f in &mut self.out[start..] {
                f.key.push_str(&format!(":{identity}"));
            }
            if let Some(alias) = step["create"]["as"].as_str() {
                self.vars.insert(alias.into(), Record(target.into()));
            }
        }
    }
}
