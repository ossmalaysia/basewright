//! Contract checks for the record picker's exact-match filters.
use serde_json::Value;

pub(crate) fn check(contract: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(entities) = contract.get("entities").and_then(Value::as_object) else { return errors };
    for (entity, def) in entities {
        for section in ["fields", "computed"] {
            for (field, f) in def.get(section).and_then(Value::as_object).into_iter().flatten() {
                let Some(option) = f.get("filter_by") else { continue };
                let at = format!("{entity}.{field}.filter_by");
                if section != "fields" || f["type"] != "ref" {
                    errors.push(format!("{at}: only allowed on stored ref fields"));
                    continue;
                }
                let Some(pairs) = option.as_object().filter(|m| !m.is_empty()) else {
                    errors.push(format!("{at}: use a nonempty map of target fields to source fields or constants"));
                    continue;
                };
                let Some(target_entity) = f["entity"].as_str() else { continue };
                let Some(target_def) = entities.get(target_entity) else { continue };
                for (target, pair) in pairs {
                    let target_field = target_def["fields"].get(target).filter(|f| {
                        f["type"] != "file" && !matches!(target.as_str(), "q" | "sort" | "limit" | "offset" | "fields" | "labels" | "quick_total")
                    });
                    if target_field.is_none() {
                        errors.push(format!("{at}: target `{target_entity}.{target}` must be a stored field that supports exact-match filters"));
                    }
                    let Some(source) = pair.as_str() else {
                        if let Some(target_field) = target_field {
                            if let Err(message) = check_constant(pair, target_field) {
                                errors.push(format!("{at}: constant for `{target_entity}.{target}` {message}"));
                            }
                        }
                        continue;
                    };
                    let Some(source_field) = def["fields"].get(source).or_else(|| def["computed"].get(source)) else {
                        errors.push(format!("{at}: source `{source}` is not a field of {entity}"));
                        continue;
                    };
                    if let Some(target_field) = target_field {
                        let kind = &target_field["type"];
                        if kind != &source_field["type"] || (kind == "ref" && target_field["entity"] != source_field["entity"]) {
                            errors.push(format!("{at}: `{target_entity}.{target}` and `{entity}.{source}` must have the same field type, and refs must point to the same entity"));
                        }
                    }
                }
            }
        }
    }
    errors
}

fn check_constant(pair: &Value, field: &Value) -> Result<(), &'static str> {
    let value = match pair {
        Value::Object(object) => object.get("value").filter(|_| object.len() == 1)
            .ok_or("must use an object with exactly one `value` key")?,
        _ => pair,
    };
    if value.is_null() {
        return Err("cannot be null");
    }
    if !(value.is_boolean() || value.is_number() || value.is_string()) {
        return Err("must be a boolean, number, or `{ value: ... }` holding a string, boolean, or number");
    }
    let kind = field["type"].as_str().unwrap_or("");
    let (matches_kind, expected) = match kind {
        "bool" => (value.is_boolean(), "must be a boolean for a bool field"),
        "number" | "money" => (value.is_number(), "must be a number for a number or money field"),
        "text" | "enum" | "email" | "phone" | "url" | "date" | "datetime" => {
            (value.is_string(), "must be a string for this field type")
        }
        "ref" => return Err("is not allowed on a ref field"),
        _ => return Err("is not allowed on this field type"),
    };
    if !matches_kind {
        return Err(expected);
    }
    if kind == "enum" && !field["values"].as_array().is_some_and(|values| values.contains(value)) {
        return Err("must be one of the target enum's values");
    }
    Ok(())
}
