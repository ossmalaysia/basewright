//! App records published through the MCP Skills extension.
use crate::{access, auth::Actor, params, App};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write;

pub(crate) const EXTENSION: &str = "io.modelcontextprotocol/skills";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const URI_PREFIX: &str = "skill://";
const URI_SUFFIX: &str = "/SKILL.md";
type RpcError = (i64, &'static str);
const NOT_FOUND: RpcError = (-32602, "No skill is served at this URI");
const DB_ERROR: RpcError = (-32603, "Could not read the skill catalog");

fn entities(contract: &Value) -> impl Iterator<Item = (&str, &Value)> {
    contract["entities"].as_object().into_iter().flatten()
        .filter(|(_, def)| def.get("skills").is_some())
        .map(|(name, def)| (name.as_str(), def))
}

pub(crate) fn entity(contract: &Value) -> Option<(&str, &Value)> {
    entities(contract).next()
}

pub(crate) fn check(contract: &Value) -> Vec<String> {
    let mut errs = vec![];
    if entities(contract).count() > 1 {
        errs.push("only one entity may declare `skills`".into());
    }
    for (name, def) in entities(contract) {
        let Some(config) = def["skills"].as_object() else {
            errs.push(format!("{name}.skills: must be a map"));
            continue;
        };
        for key in config.keys() {
            if !matches!(key.as_str(), "name" | "description" | "body" | "when") {
                errs.push(format!("{name}.skills: unknown option `{key}`"));
            }
        }
        for key in ["name", "description", "body"] {
            let field = config.get(key).and_then(Value::as_str).and_then(|f| def["fields"].get(f));
            match field {
                Some(f) if f["type"] == "text" => {
                    if key == "name" && f["unique"] != true {
                        errs.push(format!("{name}.skills.name: the field must have `unique: true`"));
                    }
                }
                _ => errs.push(format!("{name}.skills.{key}: must name a stored text field")),
            }
        }
        if let Some(when) = config.get("when") {
            access::check_condition(contract, name, def, &format!("{name}.skills.when"), when, &mut errs);
        }
    }
    errs
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.split('-').all(|part| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

#[derive(Serialize)]
struct Frontmatter<'a> {
    name: &'a str,
    description: &'a str,
}

fn yaml_scalar(value: &str) -> String {
    // JSON string quoting is valid YAML. Escape the extra characters that
    // YAML parsers can treat as line breaks or disallow in a quoted scalar.
    let quoted = serde_json::to_string(value).unwrap();
    let mut yaml = String::with_capacity(quoted.len());
    for ch in quoted.chars() {
        match ch {
            '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}' => {
                write!(yaml, "\\u{:04x}", ch as u32).unwrap();
            }
            _ => yaml.push(ch),
        }
    }
    yaml
}

fn markdown(frontmatter: &Frontmatter, body: &str) -> Option<String> {
    if body.len() > MAX_BYTES || frontmatter.description.is_empty() || frontmatter.description.chars().count() > 1024 {
        return None;
    }
    let header = format!("---\nname: {}\ndescription: {}\n---\n\n", yaml_scalar(frontmatter.name), yaml_scalar(frontmatter.description));
    (header.len() + body.len() <= MAX_BYTES).then(|| header + body)
}

fn entry(frontmatter: &Frontmatter, text: String) -> Value {
    let uri = format!("{URI_PREFIX}{}{URI_SUFFIX}", frontmatter.name);
    json!({
        "uri": uri,
        "frontmatter": frontmatter,
        "resources": [{"uri": uri, "digest": format!("sha256:{}", crate::auth::hex(&Sha256::digest(text.as_bytes()))), "size": text.len()}],
    })
}

/// Read the visible catalog or narrow it to a single exact name using its
/// index. Both paths evaluate publication and access on the stored record.
fn catalog(app: &App, actor: &Actor, name: Option<&str>, render: impl Fn(&Frontmatter, String) -> Value) -> Result<BTreeMap<String, Option<Value>>, RpcError> {
    let mut result = BTreeMap::new();
    let Some((entity, def)) = entity(&app.contract) else { return Ok(result) };
    let config = &def["skills"];
    let [Some(name_field), Some(description_field), Some(body_field)] = ["name", "description", "body"].map(|key| config[key].as_str()) else {
        return Ok(result);
    };
    let hide = access::hidden(&app.contract, def, actor);
    if !access::may_ever(&app.contract, def, actor, "read") || [name_field, description_field, body_field].iter().any(|f| hide.contains(*f)) {
        return Ok(result);
    }
    crate::set_clock(&app.contract);
    let db = &app.db;
    db.read_snapshot(|| {
        let mut sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{entity}\"");
        let binds = if let Some(name) = name {
            sql.push_str(&format!(" WHERE {} = ?1", db.data_field(name_field)));
            params![name]
        } else {
            params![]
        };
        let mut stmt = db.prepare(&sql).map_err(|_| DB_ERROR)?;
        let rows = stmt.query_map(binds, |r| Ok(crate::record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?))).map_err(|_| DB_ERROR)?;
        let links = access::Links::new(db, &app.contract);
        let grants = access::field_rules(&app.contract, def, actor, "read").filter(|_| actor.external.is_none());
        let when = config.get("when").map(|w| links.condition(def, actor, w.as_str().unwrap_or("")));
        for row in rows {
            let record = row.map_err(|_| DB_ERROR)?;
            let (Some(slug), Some(description), Some(body)) = (record[name_field].as_str(), record[description_field].as_str(), record[body_field].as_str()) else { continue };
            if grants.as_ref().and_then(|g| g.allowed(&links, def, actor, &record)).is_some_and(|fields|
                [name_field, description_field, body_field].iter().any(|f| !fields.contains(*f))) || name.is_some_and(|name| name != slug) || !valid_name(slug)
                || !access::can_with(&links, def, actor, "read", &record)
                || (actor.external.is_none() && config["when"].as_str().is_some_and(|src|
                    !access::expression_visible(&links, def, actor, &record, src)))
                || when.as_ref().is_some_and(|test| !test(&record))
            {
                continue;
            }
            let frontmatter = Frontmatter { name: slug, description };
            let Some(text) = markdown(&frontmatter, body) else { continue };
            // Existing records may predate the unique constraint. An ambiguous
            // URI is not served, regardless of row order.
            result.entry(slug.to_string()).and_modify(|entry| *entry = None)
                .or_insert_with(|| Some(render(&frontmatter, text)));
        }
        Ok(result)
    }).map_err(|_| DB_ERROR)?
}

pub(crate) fn complete(key: &str, payload: Value) -> Value {
    json!({"resultType": "complete", (key): payload, "ttlMs": 0, "cacheScope": "private"})
}

pub(crate) fn list(app: &App, actor: &Actor) -> Result<Value, RpcError> {
    let skills: Vec<_> = catalog(app, actor, None, entry)?.into_values().flatten().collect();
    Ok(complete("skills", json!(skills)))
}

pub(crate) fn is_resource_uri(uri: &str) -> bool {
    uri.split_once(':').is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("skill"))
}

pub(crate) fn get(app: &App, actor: &Actor, uri: &str, read: bool) -> Result<Value, RpcError> {
    let name = uri.strip_prefix(URI_PREFIX).and_then(|p| p.strip_suffix(URI_SUFFIX)).filter(|n| valid_name(n)).ok_or(NOT_FOUND)?;
    let mut skills = catalog(app, actor, Some(name), |frontmatter, text| {
        if read {
            json!([{"uri": uri, "mimeType": "text/markdown", "text": text}])
        } else {
            entry(frontmatter, text)
        }
    })?;
    let payload = skills.remove(name).flatten().ok_or(NOT_FOUND)?;
    Ok(complete(if read { "contents" } else { "skill" }, payload))
}

#[cfg(test)]
mod tests;
