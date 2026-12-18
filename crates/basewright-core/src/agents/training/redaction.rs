use super::*;
use crate::access::{self, Links, RecordSnapshot};

pub(super) const RECORDS_KEY: &str = "_practice_records";

/// Private access evidence. A practice id can also exist in the live app with
/// different data. Evaluate read rules against the corresponding practice
/// state, including any records the rules follow through refs.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct RunRecords {
    pub before: RecordSnapshot,
    pub after: RecordSnapshot,
    pub acted: Map<String, Value>,
}

pub(super) fn readable_record(
    links: &Links<'_>,
    def: &Value,
    actor: Option<&Actor>,
    mut record: Value,
) -> Option<Value> {
    let actor = actor?;
    if !access::can_with(links, def, actor, "read", &record) {
        return None;
    }
    access::strip(&mut record, &access::hidden(links.contract, def, actor));
    Some(record)
}

pub(super) fn data(mut record: Value) -> Value {
    if let Some(fields) = record.as_object_mut() {
        for key in crate::META {
            fields.remove(key);
        }
    }
    record
}

struct View<'a> {
    actor: Option<&'a Actor>,
    records: &'a RecordSnapshot,
    links: Links<'a>,
}

impl<'a> View<'a> {
    fn new(contract: &'a Value, actor: Option<&'a Actor>, records: &'a RecordSnapshot) -> Self {
        Self {
            actor,
            records,
            links: Links::from_snapshot(contract, records),
        }
    }

    fn record(&self, entity: &str, id: &str) -> Option<&Value> {
        self.records.get(entity)?.get(id)
    }

    fn def(&self, entity: &str) -> Option<&Value> {
        self.links.contract["entities"].get(entity)
    }

    fn can_read(&self, entity: &str, record: &Value) -> bool {
        self.actor
            .zip(self.def(entity))
            .is_some_and(|(actor, def)| access::can_with(&self.links, def, actor, "read", record))
    }

    fn fields(&self, entity: &str, record: &Value) -> Option<Value> {
        let def = self.def(entity)?;
        Some(data(crate::visible(
            def,
            readable_record(&self.links, def, self.actor, record.clone())?,
        )))
    }

    fn hide_fields(&self, entity: &str, fields: &mut Map<String, Value>) {
        if let Some((actor, def)) = self.actor.zip(self.def(entity)) {
            let hidden = access::hidden(self.links.contract, def, actor);
            fields.retain(|field, _| crate::declared(def, field) && !hidden.contains(field));
        } else {
            fields.clear();
        }
    }

    fn check_fields(&self, entity: &str, record: &Value, expected: &mut Value) -> bool {
        if !self.can_read(entity, record) {
            return false;
        }
        if let (Some(def), Some(fields)) = (self.def(entity), expected.as_object_mut()) {
            self.hide_fields(entity, fields);
            for (field, want) in fields.iter_mut().filter(|(_, v)| v.is_object()) {
                if let Some((target, id)) =
                    crate::lookups::ref_target(def, field).zip(record[field].as_str())
                {
                    if !self
                        .record(target, id)
                        .is_some_and(|row| self.check_fields(target, row, want))
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn can_show_count(&self, counts: &Value) -> bool {
        counts
            .as_object()
            .into_iter()
            .flatten()
            .all(|(entity, count)| {
                let rows = self.records.get(entity);
                let filter = count["where"].as_object();
                if filter.is_some_and(|original| {
                    let mut visible = original.clone();
                    self.hide_fields(entity, &mut visible);
                    &visible != original
                }) {
                    return false;
                }
                match rows.filter(|rows| !rows.is_empty()) {
                    Some(rows) => rows.values().all(|row| self.can_read(entity, row)),
                    None => self
                        .actor
                        .zip(self.def(entity))
                        .is_some_and(|(actor, def)| {
                            access::may_ever(self.links.contract, def, actor, "read")
                        }),
                }
            })
    }
}

fn plain_check(key: &str) -> bool {
    matches!(
        key,
        "called" | "not_called" | "asked_manager" | "sent" | "notified"
    )
}

fn check_key(check: &Value) -> Option<&str> {
    check
        .as_object()?
        .keys()
        .find(|key| *key != "must")
        .map(String::as_str)
}

fn hide_check(row: &mut Value, unreadable: bool) {
    let must = row["check"].get("must").cloned();
    row["check"] = json!({});
    if let Some(must) = must {
        row["check"]["must"] = must;
    }
    if unreadable {
        row["passed"] = json!(false);
        row["failures"] = json!(["not readable"]);
    } else if row["passed"] == false {
        row["failures"] = json!(["details hidden"]);
    }
}

impl RunRecords {
    pub fn redact(&self, contract: &Value, actor: Option<&Actor>, result: &mut Value) {
        let before = View::new(contract, actor, &self.before);
        let after = View::new(contract, actor, &self.after);
        if let Some(changes) = result["changed"].as_array_mut() {
            changes.retain_mut(|change| {
                let (Some(entity), Some(id)) = (
                    change["entity"].as_str().map(str::to_owned),
                    change["id"].as_str().map(str::to_owned),
                ) else {
                    return false;
                };
                for (key, view) in [("before", &before), ("after", &after)] {
                    if !change[key].is_null() {
                        let Some(fields) = view
                            .record(&entity, &id)
                            .and_then(|row| view.fields(&entity, row))
                        else {
                            return false;
                        };
                        if let Some(old_fields) = change[key].as_object_mut() {
                            old_fields.retain(|field, _| fields.get(field).is_some());
                        }
                    }
                }
                change["before"] != change["after"]
            });
        }
        if let Some(checks) = result["checks"].as_array_mut() {
            for row in checks {
                let mut check = row["check"].clone();
                let Some(key) = check_key(&check)
                    .map(str::to_owned)
                    .filter(|key| !plain_check(key))
                else {
                    continue;
                };
                if key == "count" {
                    if !after.can_show_count(&check["count"]) {
                        hide_check(row, false);
                    }
                    continue;
                }
                let target = if after.def(&key).is_some() {
                    self.acted
                        .get(&key)
                        .and_then(Value::as_str)
                        .map(|id| (key.as_str(), id))
                } else {
                    self.before
                        .iter()
                        .find(|(_, rows)| rows.contains_key(&key))
                        .map(|(entity, _)| (entity.as_str(), key.as_str()))
                };
                let readable = target.is_some_and(|(entity, id)| {
                    if let Some(record) = after.record(entity, id) {
                        after.check_fields(entity, record, &mut check[&key])
                    } else {
                        before.record(entity, id).is_some_and(|record| {
                            before.check_fields(entity, record, &mut check[&key])
                        })
                    }
                });
                if !readable {
                    hide_check(row, true);
                } else if row["check"] != check {
                    row["check"] = check;
                    if row["passed"] == false {
                        row["failures"] = json!(["details hidden"]);
                    }
                }
            }
        }
        if let Some(drafts) = result["drafts"].as_array_mut() {
            drafts.retain_mut(|draft| {
                let (Some(entity), Some(id)) = (draft["entity"].as_str(), draft["id"].as_str())
                else {
                    return false;
                };
                let Some(fields) = after
                    .record(entity, id)
                    .and_then(|row| after.fields(entity, row))
                else {
                    return false;
                };
                if let Some(draft_fields) = draft["fields"].as_object_mut() {
                    draft_fields.retain(|field, _| fields.get(field).is_some());
                }
                true
            });
        }
        if let Some(given) = result
            .get_mut("case")
            .and_then(|case| case.get_mut("given"))
            .and_then(Value::as_object_mut)
        {
            given.retain(|entity, rows| {
                let Some(rows) = rows.as_array_mut() else {
                    return false;
                };
                let mut index = 0;
                rows.retain_mut(|row| {
                    index += 1;
                    let id = row["id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{}-{index}", entity.to_lowercase()));
                    let Some(original) = before.record(entity, &id) else {
                        return false;
                    };
                    let mut record = original.clone();
                    let fields = row.as_object_mut().unwrap();
                    record.as_object_mut().unwrap().extend(fields.clone());
                    if !before.can_read(entity, &record) {
                        return false;
                    }
                    before.hide_fields(entity, fields);
                    true
                });
                !rows.is_empty()
            });
        }
    }
}

pub(super) fn redact_saved(
    contract: &Value,
    actor: &Actor,
    run: &mut Value,
    records: Option<Value>,
) {
    if let Some(records) = records.and_then(|v| serde_json::from_value::<RunRecords>(v).ok()) {
        records.redact(contract, Some(actor), run);
        // An email preview can quote or include values from other records.
        // It was rendered with the requester's permissions.
        let view = View::new(contract, Some(actor), &records.after);
        if let Some(drafts) = run["drafts"].as_array_mut() {
            let can_see_preview = records.after.iter().all(|(entity, rows)| {
                rows.values().all(|row| {
                    view.fields(entity, row)
                        .is_some_and(|fields| fields == data(row.clone()))
                })
            });
            if !can_see_preview {
                for draft in drafts {
                    draft["email"] = Value::Null;
                }
            }
        }
    } else if !actor.all_data {
        // Older results have no reliable record state for their access rules
        // and may already contain formatted values in check messages.
        for key in ["changed", "drafts"] {
            if run[key].is_array() {
                run[key] = json!([]);
            }
        }
        if let Some(checks) = run["checks"].as_array_mut() {
            for row in checks
                .iter_mut()
                .filter(|row| check_key(&row["check"]).is_some_and(|key| !plain_check(key)))
            {
                let unreadable = check_key(&row["check"]) != Some("count");
                hide_check(row, unreadable);
            }
        }
        run["case"]["given"] = json!({});
    }
    if let Some(checks) = run["checks"].as_array() {
        run["case"]["checks"] = json!(checks.iter().map(|row| &row["check"]).collect::<Vec<_>>());
    } else if !actor.all_data {
        if let Some(checks) = run["case"]["checks"].as_array_mut() {
            checks.retain(|check| check_key(check).is_some_and(plain_check));
        }
    }
}
