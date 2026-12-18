use super::Connector;
use crate::{params, ApiErr, App};
use basewright_expr::Expr;
use serde_json::{Map, Value};
use std::collections::HashSet;

pub const KNOWN_REQUIRED: &str = "The app contract must define known contacts before this mailbox can keep only their mail.";

pub fn known_label(known: Option<&Value>) -> &str {
    known.and_then(|v| v["label"].as_str()).map(str::trim)
        .filter(|label| !label.is_empty()).unwrap_or("known contacts")
}

struct List<'a> {
    entity: &'a str,
    definition: &'a Value,
    field: &'a str,
    condition: Option<Expr>,
}

impl<'a> List<'a> {
    fn parse(contract: &'a Value, value: &'a Value, key: &str) -> Result<Self, String> {
        let prefix = format!(".{key}");
        let map = value.as_object().ok_or_else(|| format!("{prefix}: use a map with `entity`, `field` and optional `where`"))?;
        if let Some(extra) = map.keys().find(|k| !["entity", "field", "where"].contains(&k.as_str())) {
            return Err(format!("{prefix}.{extra}: unknown option"));
        }
        let entity = value["entity"].as_str().ok_or_else(|| format!("{prefix}.entity: name the entity to read"))?;
        let definition = contract["entities"].get(entity).ok_or_else(|| format!("{prefix}.entity: unknown entity `{entity}`"))?;
        let field = value["field"].as_str().ok_or_else(|| format!("{prefix}.field: name the field to read"))?;
        let field_def = definition["fields"].get(field).ok_or_else(|| format!("{prefix}.field: unknown field `{entity}.{field}`"))?;
        if !matches!(field_def["type"].as_str(), Some("text" | "email")) {
            return Err(format!("{prefix}.field: `{entity}.{field}` must be a text or email field"));
        }
        let condition = map.get("where").map(|value| {
            let source = value.as_str().ok_or_else(|| format!("{prefix}.where: use an expression"))?;
            let expr = basewright_expr::parse(source).map_err(|e| format!("{prefix}.where: {e}"))?;
            if let Some(name) = basewright_expr::paths(&expr).into_iter().filter_map(|path| path.into_iter().next())
                .find(|name| !crate::META.contains(&name.as_str()) && definition["fields"].get(name).is_none()) {
                return Err(format!("{prefix}.where: unknown field `{entity}.{name}`"));
            }
            Ok(expr)
        }).transpose()?;
        Ok(Self { entity, definition, field, condition })
    }

    fn read(&self, app: &App, label: &str) -> Result<HashSet<String>, ApiErr> {
        let mut statement = app.db.prepare(&format!("SELECT id, version, created_at, updated_at, data FROM \"{}\"", self.entity))
            .map_err(crate::dberr)?;
        let rows = statement.query_map(params![], |r| {
            Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))
        }).map_err(crate::dberr)?;
        let mut values = HashSet::new();
        for row in rows {
            let row = row.map_err(crate::dberr)?;
            let Some(value) = row[self.field].as_str().map(normalize).filter(|s| !s.is_empty()) else { continue };
            if let Some(condition) = &self.condition {
                let keep = basewright_expr::eval(condition, &basewright_engine::bindings(self.definition, &row))
                    .map_err(|e| config_error(format!("The condition for {label} on {}.{} failed: {e}", self.entity, self.field)))?;
                if keep != Value::Bool(true) { continue; }
            }
            values.insert(value);
        }
        Ok(values)
    }
}

struct Lists<'a> {
    emails: List<'a>,
    ignore_domains: Option<List<'a>>,
    exact_only_domains: Option<List<'a>>,
}

impl<'a> Lists<'a> {
    fn parse(contract: &'a Value, value: &'a Value) -> Result<Self, String> {
        let map = value.as_object().ok_or(": use a map with `emails` and optional `label`, `ignore_domains` and `exact_only_domains`")?;
        if let Some(extra) = map.keys().find(|k| !["emails", "label", "ignore_domains", "exact_only_domains"].contains(&k.as_str())) {
            return Err(format!(".{extra}: unknown option"));
        }
        if map.get("label").is_some_and(|label| !label.as_str().is_some_and(|s| !s.trim().is_empty())) {
            return Err(".label: use a non-blank plural noun phrase".into());
        }
        Ok(Self {
            emails: List::parse(contract, map.get("emails").ok_or(".emails: name the entity and field holding known email addresses")?, "emails")?,
            ignore_domains: map.get("ignore_domains").map(|v| List::parse(contract, v, "ignore_domains")).transpose()?,
            exact_only_domains: map.get("exact_only_domains").map(|v| List::parse(contract, v, "exact_only_domains")).transpose()?,
        })
    }
}

pub(super) fn check(contract: &Value, connector: &dyn Connector, value: &Value) -> Result<(), String> {
    if connector.address_facts().is_empty() {
        return Err(format!(": `{}` does not give address facts", connector.name()));
    }
    Lists::parse(contract, value).map(|_| ())
}

fn config_error(message: String) -> ApiErr {
    (422, "invalid_known_addresses", message, None)
}

fn normalize(value: &str) -> String {
    value.trim().to_lowercase()
}

fn domain(address: &str) -> Option<&str> {
    let (local, domain) = address.split_once('@')?;
    (!local.is_empty() && !domain.is_empty() && !domain.contains('@') && !address.chars().any(char::is_whitespace)).then_some(domain)
}

pub(super) struct KnownAddresses {
    emails: HashSet<String>,
    domains: HashSet<String>,
    ignored: HashSet<String>,
}

impl KnownAddresses {
    pub(super) fn load(app: &App, definition: &Value) -> Result<Self, ApiErr> {
        let value = definition["source"].get("known").ok_or_else(|| config_error(KNOWN_REQUIRED.into()))?;
        let lists = Lists::parse(&app.contract, value).map_err(|e| config_error(format!("source.known{e}")))?;
        let label = known_label(Some(value));
        let (emails, ignored, exact) = app.db.read_snapshot(|| {
            let read = |list: Option<List>| list.map(|list| list.read(app, label)).transpose().map(Option::unwrap_or_default);
            Ok::<_, ApiErr>((lists.emails.read(app, label)?, read(lists.ignore_domains)?, read(lists.exact_only_domains)?))
        }).map_err(crate::dberr)??;
        let domains = emails.iter().filter_map(|email| domain(email))
            .filter(|d| !ignored.contains(*d) && !exact.contains(*d)).map(String::from).collect();
        Ok(Self { emails, domains, ignored })
    }

    pub(super) fn matches(&self, connector: &dyn Connector, facts: &Map<String, Value>) -> bool {
        connector.address_facts().iter().filter_map(|name| facts.get(*name).and_then(Value::as_str))
            .flat_map(|value| value.split([',', ';'])).map(normalize).any(|address| {
                domain(&address).is_some_and(|d| !self.ignored.contains(d) && (self.emails.contains(&address) || self.domains.contains(d)))
            })
    }
}
