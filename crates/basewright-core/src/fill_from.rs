//! Fill stored wording from another record during creation.
use crate::{access, auth::Actor, blocks, lookups, ApiErr, Connection};
use serde_json::{Map, Value};
use std::{borrow::Cow, collections::HashSet};

pub(crate) struct Spec<'a> {
    pub(crate) link: &'a str,
    pub(crate) source: &'a str,
    pub(crate) when: Option<&'a str>,
    share: Vec<&'a str>,
}

pub(crate) fn spec(value: &Value) -> Result<Spec<'_>, String> {
    let mut share = Vec::new();
    let (from, when) = if let Some(object) = value.as_object() {
        if let Some(key) = object.keys().find(|key| !matches!(key.as_str(), "from" | "when" | "share")) {
            return Err(format!("unknown key `{key}`; use `from` and optional `when` and `share`"));
        }
        if let Some(list) = object.get("share") {
            let names = list.as_array().filter(|a| !a.is_empty()).ok_or("`share` must be a non-empty list of ref field names")?;
            for name in names {
                let name = name.as_str().ok_or("`share` must contain ref field names")?;
                if share.contains(&name) {
                    return Err(format!("`share` names `{name}` more than once"));
                }
                share.push(name);
            }
        }
        let when = object.get("when").map(|v| v.as_str().ok_or("`when` must be an expression string")).transpose()?;
        (object.get("from").and_then(Value::as_str), when)
    } else {
        (value.as_str(), None)
    };
    let (link, source) = from.and_then(|s| s.split_once('.'))
        .filter(|(link, field)| !link.is_empty() && !field.is_empty() && !field.contains('.'))
        .ok_or("use a ref field and its linked text field, such as `wording.message`, or put that path in `from`")?;
    Ok(Spec { link, source, when, share })
}

pub(crate) fn check(contract: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    for (entity, edef) in contract.get("entities").and_then(Value::as_object).into_iter().flatten() {
        for section in ["fields", "computed"] {
            for (field, def) in edef.get(section).and_then(Value::as_object).into_iter().flatten() {
                let Some(from) = def.get("fill_from") else { continue };
                let at = format!("{entity}.{field}.fill_from");
                if section != "fields" || def["type"] != "text" || def.get("compute").is_some()
                    || edef["computed"].get(field).is_some() || def.get("numbering").is_some()
                    || def.get("write").and_then(Value::as_array).is_some_and(Vec::is_empty) {
                    errors.push(format!("{at}: needs a writable stored text field without compute or numbering"));
                    continue;
                }
                let Spec { link, source, when, share } = match spec(from) {
                    Ok(parts) => parts,
                    Err(e) => {
                        errors.push(format!("{at}: {e}"));
                        continue;
                    }
                };
                for shared in share {
                    if lookups::ref_target(edef, shared).is_none() {
                        errors.push(format!("{at}.share: `{shared}` must be a ref field of {entity}"));
                    }
                }
                let parts = [link.to_owned(), source.to_owned()];
                match lookups::resolve(contract, edef, &parts) {
                    Err(e) => errors.push(format!("{at}: {e}")),
                    Ok(target) if target.computed || target.def["type"] != "text" || target.def.get("compute").is_some() => {
                        errors.push(format!("{at}: `{link}.{source}` must be a stored text field"));
                    }
                    Ok(_) => {
                        if let Some(who) = access::lookup_leak(contract, edef, field, &parts) {
                            errors.push(format!("{at}: {who} can read the filled field but cannot always read `{link}.{source}`"));
                        }
                    }
                }
                if let Some(when) = when {
                    let at = format!("{at}.when");
                    let invalid = crate::changes::expr_errors(contract, &at, entity, edef, when, &[]);
                    if invalid.is_empty() {
                        let expr = basewright_expr::parse(when).expect("checked expression");
                        for path in basewright_expr::paths(&expr) {
                            if let Some(e) = (path.len() > 1).then(|| lookups::resolve(contract, edef, &path).err()).flatten() {
                                errors.push(format!("{at}: {e}"));
                            } else if let Some(who) = access::lookup_leak(contract, edef, field, &path) {
                                errors.push(format!("{at}: {who} can read the filled field but cannot always read `{}`", path.join(".")));
                            }
                        }
                    }
                    errors.extend(invalid);
                }
            }
        }
    }
    errors
}

pub(crate) fn share_change(entity: &str, field: &str, before: Option<&Value>, after: &Value) -> Option<(String, bool)> {
    let before = before.and_then(|def| spec(&def["fill_from"]).ok()).map(|spec| spec.share).unwrap_or_default();
    let after = spec(&after["fill_from"]).ok().map(|spec| spec.share).unwrap_or_default();
    let widens = after.iter().any(|name| !before.contains(name));
    if !widens && before.iter().all(|name| after.contains(name)) {
        return None;
    }
    let text = if after.is_empty() {
        format!("{entity}.{field} no longer shares values from links beyond who may read them")
    } else {
        let links: Vec<_> = after.iter().map(|name| format!("`{name}`")).collect();
        format!("{entity}.{field} now shares values from {} with everyone who can read it", crate::changes::and_list(&links))
    };
    Some((text, widens))
}

fn candidates<'a>(edef: &'a Value, input: &'a Map<String, Value>) -> impl Iterator<Item = (&'a String, Spec<'a>)> {
    edef.get("fields").and_then(Value::as_object).into_iter().flatten().filter_map(|(field, def)| {
        let spec = spec(def.get("fill_from")?).ok()?;
        let blank = input.get(field).is_none_or(|v| v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()));
        let linked = input.get(spec.link).is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(|s| s.trim().is_empty()));
        (blank && linked).then_some((field, spec))
    })
}

pub(crate) fn applies(edef: &Value, input: &Map<String, Value>) -> bool {
    candidates(edef, input).next().is_some()
}

fn unreadable(field: &str) -> ApiErr {
    (403, "not_allowed", "The wording cannot be filled because a record or field it needs is unavailable".into(), Some(field.into()))
}

struct Reader<'a> {
    loader: lookups::Loader<'a>,
    access: access::Links<'a>,
    actor: &'a Actor,
}

impl<'a> Reader<'a> {
    fn readable(&self, def: &Value, record: &Value, field: &str) -> bool {
        access::fill_field_visible(&self.access, def, self.actor, record, field)
    }

    fn linked(&self, def: &Value, record: &Value, link: &str, field: &str) -> Result<Option<(&'a str, &'a Value, Value)>, ApiErr> {
        let contract = self.loader.contract;
        // Use the name from the contract, so it can be returned with the record.
        let Some(name) = lookups::ref_target(def, link) else { return Ok(None) };
        if !self.readable(def, record, link) {
            return Err(unreadable(field));
        }
        let id = match record.get(link) {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::String(s)) if s.trim().is_empty() => return Ok(None),
            Some(Value::String(s)) => s,
            _ => return Err(unreadable(field)),
        };
        let Some((entity, edef)) = contract["entities"].as_object().and_then(|e| e.get_key_value(name)) else { return Ok(None) };
        let Some(row) = self.loader.stored(entity, id) else { return Err(unreadable(field)) };
        if !access::can_with(&self.access, edef, self.actor, "read", &row) {
            return Err(unreadable(field));
        }
        Ok(Some((entity, edef, row)))
    }

    fn follow<'r, 'v>(&'r self, mut entity: &'r str, mut def: &'r Value, input: &'v Value, links: &[&str], field: &str) -> Result<Option<(&'r str, &'r Value, Cow<'v, Value>)>, ApiErr> {
        let mut record = Cow::Borrowed(input);
        for link in links {
            let Some((next, next_def, row)) = self.linked(def, &record, link, field)? else {
                return Ok(None);
            };
            entity = next;
            def = next_def;
            record = Cow::Owned(row);
        }
        Ok(Some((entity, def, record)))
    }

    fn value(&self, entity: &str, def: &Value, input: &Value, blank: &str, field: &str, share: &[&str]) -> Result<Value, ApiErr> {
        let parts: Vec<_> = blank.split('.').collect();
        let Some((&name, links)) = parts.split_last() else { return Ok(Value::Null) };
        if links.len() > lookups::MAX_HOPS {
            return Ok(Value::Null);
        }
        let contract = self.loader.contract;
        let target = links.iter().try_fold(def, |def, link| {
            let entity = lookups::ref_target(def, link)?;
            contract["entities"].get(entity)
        });
        if !target.is_some_and(|target| crate::declared(target, name)) {
            return Ok(Value::Null);
        }
        let path: Vec<_> = parts.iter().map(|part| (*part).to_owned()).collect();
        let shared = links.len() == 1 && share.contains(&links[0]);
        let leak = if shared { access::shared_fill_leak } else { access::lookup_leak };
        if leak(contract, def, field, &path).is_some() {
            return Err(unreadable(field));
        }
        let Some((entity, def, record)) = self.follow(entity, def, input, links, field)? else { return Ok(Value::Null) };
        let computed = def["computed"].get(name).is_some();
        if !self.readable(def, &record, name) {
            return Err(unreadable(field));
        }
        if computed {
            if shared {
                self.check_reads(entity, def, &record, field, vec![vec![name.to_owned()]])?;
            }
            return Ok(crate::fresh_with(&self.loader, entity, def, record.into_owned()).get(name).cloned().unwrap_or(Value::Null));
        }
        Ok(record.get(name).cloned().unwrap_or(Value::Null))
    }

    fn check_reads(&self, entity: &str, def: &Value, original: &Value, field: &str, paths: Vec<Vec<String>>) -> Result<(), ApiErr> {
        let mut pending = vec![(entity, def, Cow::Borrowed(original), paths, 0)];
        let mut seen = HashSet::new();
        // Static access can rely on a rule on the finished record. Check the
        // actual links in computed expressions too, before those rules run.
        while let Some((entity, def, record, paths, depth)) = pending.pop() {
            for path in paths {
                let (name, links) = path.split_last().expect("expression path");
                if depth == lookups::MAX_DEPTH && !links.is_empty() {
                    continue;
                }
                let links: Vec<_> = links.iter().map(String::as_str).collect();
                let Some((entity, def, record)) = self.follow(entity, def, &record, &links, field)? else { continue };
                if !self.readable(def, &record, name) {
                    return Err(unreadable(field));
                }
                if let Some(src) = def["computed"][name]["expr"].as_str() {
                    let depth = depth + usize::from(!links.is_empty());
                    let id = record["id"].as_str().unwrap_or_default();
                    if seen.insert((entity, id.to_owned(), name.to_owned(), depth)) {
                        let dependencies = basewright_expr::parse(src).map_err(|_| condition_error(field))?;
                        pending.push((entity, def, Cow::Owned(record.into_owned()), basewright_expr::paths(&dependencies), depth));
                    }
                }
            }
        }
        Ok(())
    }

    fn condition(&self, entity: &str, def: &Value, original: &Value, field: &str, when: &str) -> Result<bool, ApiErr> {
        let expr = basewright_expr::parse(when).map_err(|_| condition_error(field))?;
        let paths = basewright_expr::paths(&expr);
        let local_computed = paths.iter().any(|p| p.len() == 1 && def["computed"].get(&p[0]).is_some());
        self.check_reads(entity, def, original, field, paths)?;
        let mut record = original.clone();
        if local_computed {
            crate::work_out(&self.loader, entity, def, None, &mut record);
        }
        self.loader.attach_for(entity, def, &mut record, 0, Some(when));
        let value = basewright_expr::eval(&expr, &basewright_engine::bindings(def, &record)).map_err(|_| condition_error(field))?;
        Ok(value == Value::Bool(true))
    }
}

fn condition_error(field: &str) -> ApiErr {
    (422, "rule_error", "Cannot evaluate the wording condition".into(), Some(field.into()))
}

pub(crate) fn apply(db: &Connection, contract: &Value, entity: &str, edef: &Value, actor: &Actor, input: &mut Map<String, Value>) -> Result<(), ApiErr> {
    let reader = Reader { loader: lookups::Loader::new(db, contract), access: access::Links::new(db, contract), actor };
    let original = Value::Object(input.clone());
    let mut first = None;
    let mut unresolved = Vec::new();
    let mut filled = Vec::new();
    for (field, Spec { link, source, when, share }) in candidates(edef, input) {
        if let Some(when) = when {
            if !reader.condition(entity, edef, &original, field, when)? {
                continue;
            }
        }
        let Some((_, source_def, row)) = reader.linked(edef, &original, link, field)? else { continue };
        if !reader.readable(source_def, &row, source) {
            return Err(unreadable(field));
        }
        let text = row.get(source).and_then(Value::as_str).unwrap_or("");
        match blocks::fill_text(text, |blank| reader.value(entity, edef, &original, blank, field, &share))? {
            Ok(value) => filled.push((field.clone(), Value::String(value))),
            Err(missing) => {
                first.get_or_insert_with(|| field.clone());
                unresolved.push(format!("{} ({})", crate::label(field, &edef["fields"][field]), missing.join(", ")));
            }
        }
    }
    if first.is_some() {
        return Err((422, "rule_error", format!("Cannot fill these blanks in {}", unresolved.join(", ")), first));
    }
    let unwritable = access::unwritable(contract, edef, actor);
    for (field, value) in filled {
        if unwritable.contains(&field) || !access::fill_readable(contract, edef, actor, &field) {
            return Err((403, "field_not_allowed", format!("your role does not allow you to set `{field}`"), Some(field)));
        }
        input.insert(field, value);
    }
    Ok(())
}
