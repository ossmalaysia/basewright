use super::*;
use crate::access::{self, Links, RecordSnapshot};

pub(super) const RECORDS_KEY: &str = "_practice_records";

pub(super) type LiveRecords = BTreeMap<String, BTreeSet<String>>;

/// Private access evidence. Copied records keep their live identity in both
/// snapshots even if practice updates or replaces them.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct RunRecords {
    pub before: RecordSnapshot,
    pub after: RecordSnapshot,
    pub acted: Map<String, Value>,
    pub live: LiveRecords,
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
    let hidden = access::record_hidden(links, def, actor, &record);
    access::project_fields(links, def, actor, &mut record);
    access::strip(&mut record, &hidden);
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
    db: &'a Connection,
    live: &'a LiveRecords,
    live_links: &'a Links<'a>,
}

impl<'a> View<'a> {
    fn new(
        db: &'a Connection,
        live_links: &'a Links<'a>,
        actor: Option<&'a Actor>,
        records: &'a RecordSnapshot,
        live: &'a LiveRecords,
    ) -> Self {
        Self {
            actor,
            records,
            links: Links::from_snapshot(live_links.contract, records),
            db,
            live,
            live_links,
        }
    }

    fn record(&self, entity: &str, id: &str) -> Option<&Value> {
        self.records.get(entity)?.get(id)
    }

    fn def(&self, entity: &str) -> Option<&Value> {
        self.links.contract["entities"].get(entity)
    }

    fn field_filter(
        &self,
        entity: &str,
        row: Option<(&str, &Value)>,
    ) -> Option<impl Fn(&str) -> bool + '_> {
        let actor = self.actor?;
        let def = self.def(entity)?;
        let grants = access::field_rules(self.links.contract, def, actor, "read");
        let mut allowed = grants.as_ref().map(|_| BTreeSet::new());
        let hidden = if let Some((id, record)) = row {
            let live_record;
            let (links, record) = if self.live.get(entity).is_some_and(|ids| ids.contains(id)) {
                live_record = crate::get_one(self.db, entity, id).ok()?;
                (self.live_links, &live_record)
            } else {
                (&self.links, record)
            };
            if !access::can_with(links, def, actor, "read", record) {
                return None;
            }
            allowed = grants.as_ref().and_then(|rules| rules.allowed(links, def, actor, record));
            access::record_hidden(links, def, actor, record)
        } else {
            if !access::may_ever(self.links.contract, def, actor, "read") { return None; }
            access::hidden(self.links.contract, def, actor)
        };
        Some(move |field: &str| {
            crate::declared(def, field)
                && !hidden.contains(field)
                && (field == "id" || allowed.as_ref().is_none_or(|fields| fields.contains(field)))
        })
    }

    fn fields(&self, entity: &str, id: &str, record: &Value) -> Option<Value> {
        let visible = self.field_filter(entity, Some((id, record)))?;
        let mut fields = record.as_object()?.clone();
        fields.retain(|field, _| !crate::META.contains(&field.as_str()) && visible(field));
        Some(Value::Object(fields))
    }

    fn check_fields(&self, entity: &str, id: &str, record: &Value, expected: &mut Value) -> bool {
        let Some(visible) = self.field_filter(entity, Some((id, record))) else {
            return false;
        };
        if let (Some(def), Some(fields)) = (self.def(entity), expected.as_object_mut()) {
            fields.retain(|field, _| visible(field));
            for (field, want) in fields.iter_mut().filter(|(_, v)| v.is_object()) {
                if let Some((target, id)) =
                    crate::lookups::ref_target(def, field).zip(record[field].as_str())
                {
                    if !self
                        .record(target, id)
                        .is_some_and(|row| self.check_fields(target, id, row, want))
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Leaves the starting records and fields that the actor may read. Where
    /// something was left out, each row says its id, so that a save can find
    /// the rest again (`keep_hidden`).
    fn redact_given(&self, given: &mut Map<String, Value>) {
        given.retain(|entity, rows| {
            let Some(rows) = rows.as_array_mut() else {
                return false;
            };
            let mut index = 0;
            let mut hidden = false;
            let mut ids = vec![];
            rows.retain_mut(|row| {
                let id = given_id(entity, index, row);
                index += 1;
                let visible = self.record(entity, &id).and_then(|original| {
                    let mut record = original.clone();
                    record.as_object_mut()?.extend(row.as_object()?.clone());
                    self.field_filter(entity, Some((&id, &record)))
                });
                let (Some(visible), Some(fields)) = (visible, row.as_object_mut()) else {
                    hidden = true;
                    return false;
                };
                let all = fields.len();
                fields.retain(|field, _| visible(field));
                hidden |= fields.len() < all;
                ids.push(id);
                true
            });
            if hidden {
                for (row, id) in rows.iter_mut().zip(ids) {
                    row["id"] = json!(id);
                }
            }
            !rows.is_empty()
        });
    }

    fn can_show_count(&self, counts: &Value) -> bool {
        counts
            .as_object()
            .into_iter()
            .flatten()
            .all(|(entity, count)| {
                let filter = count["where"].as_object();
                let readable = |row| {
                    self.field_filter(entity, row)
                        .is_some_and(|visible| filter.is_none_or(|f| f.keys().all(|k| visible(k))))
                };
                match self.records.get(entity).filter(|rows| !rows.is_empty()) {
                    Some(rows) => rows.iter().all(|(id, row)| readable(Some((id, row)))),
                    None => readable(None),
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
    if let Some(row) = row.as_object_mut() {
        row.remove("record_label");
    }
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
    pub(super) fn created<'a>(
        &'a self,
        entity: &str,
    ) -> impl Iterator<Item = (&'a String, &'a Value)> {
        let before = self.before.get(entity);
        self.after
            .get(entity)
            .into_iter()
            .flatten()
            .filter(move |(id, _)| !before.is_some_and(|rows| rows.contains_key(*id)))
    }

    pub fn redact(
        &self,
        db: &Connection,
        contract: &Value,
        actor: Option<&Actor>,
        result: &mut Value,
    ) {
        let live_links = Links::new(db, contract);
        let before = View::new(db, &live_links, actor, &self.before, &self.live);
        let after = View::new(db, &live_links, actor, &self.after, &self.live);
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
                            .and_then(|row| view.fields(&entity, &id, row))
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
                let readable = target.and_then(|(entity, id)| {
                    let view = if after.record(entity, id).is_some() {
                        &after
                    } else {
                        &before
                    };
                    let record = view.record(entity, id)?;
                    view.check_fields(entity, id, record, &mut check[&key])
                        .then_some((view, entity, id, record))
                });
                let Some((view, entity, id, record)) = readable else {
                    hide_check(row, true);
                    continue;
                };
                let label = actor.and_then(|actor| {
                    let def = view.def(entity)?;
                    let template = crate::labels::template_for(contract, def, actor)?;
                    let fields = view.fields(entity, id, record)?;
                    crate::labels::of(&template, &fields)
                });
                if let Some(row) = row.as_object_mut() {
                    row.remove("record_label");
                    if let Some(label) = label {
                        row.insert("record_label".into(), json!(label));
                    }
                }
                if row["check"] != check {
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
                    .and_then(|row| after.fields(entity, id, row))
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
            before.redact_given(given);
        }
    }
}

pub(super) fn redact_saved(
    db: &Connection,
    contract: &Value,
    actor: &Actor,
    run: &mut Value,
    records: Option<Value>,
) {
    if let Some(records) = records.and_then(|v| serde_json::from_value::<RunRecords>(v).ok()) {
        records.redact(db, contract, Some(actor), run);
        // An email preview can quote or include values from other records.
        // It was rendered with the requester's permissions.
        let live_links = Links::new(db, contract);
        let view = View::new(db, &live_links, Some(actor), &records.after, &records.live);
        if let Some(drafts) = run["drafts"].as_array_mut() {
            let can_see_preview = records.after.iter().all(|(entity, rows)| {
                rows.iter().all(|(id, row)| {
                    view.fields(entity, id, row)
                        .is_some_and(|fields| fields == data(row.clone()))
                })
            });
            if !can_see_preview {
                for draft in drafts {
                    draft["email"] = Value::Null;
                }
            }
        }
    } else if !actor.all_data || actor.external.is_some() || actor.mailbox.is_some() || actor.send_from.is_some() {
        // Older results have no reliable record provenance for their access rules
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
    } else if !actor.all_data || actor.external.is_some() || actor.mailbox.is_some() || actor.send_from.is_some() {
        if let Some(checks) = run["case"]["checks"].as_array_mut() {
            checks.retain(|check| check_key(check).is_some_and(plain_check));
        }
    }
}

/// A case's starting records as `actor` may see them: a record that exists by
/// its own access rules, one that was typed in by the rules for its kind.
pub(super) fn redact_case(db: &Connection, live_links: &Links<'_>, actor: &Actor, case: &mut Value) {
    let Some(given) = case["given"].as_object_mut() else {
        return;
    };
    let (mut records, mut live) = (RecordSnapshot::new(), LiveRecords::new());
    for (entity, rows) in given.iter() {
        for (index, row) in rows.as_array().into_iter().flatten().enumerate() {
            let id = given_id(entity, index, row);
            let mut record = row.clone();
            record["id"] = json!(id);
            if live_links.contract["entities"].get(entity).is_some() && crate::get_one(db, entity, &id).is_ok() {
                live.entry(entity.clone()).or_default().insert(id.clone());
            }
            records.entry(entity.clone()).or_default().insert(id, record);
        }
    }
    View::new(db, live_links, Some(actor), &records, &live).redact_given(given);
}

/// Puts back what the editor of a case could not see. `seen` is the case as it
/// was shown to them; a record they saw and left out stays out.
pub(super) fn keep_hidden(old: &Value, seen: &Value, given: &mut Value) {
    for (entity, rows) in old.as_object().into_iter().flatten() {
        let shown: BTreeMap<String, &Value> = seen[entity]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, row)| (given_id(entity, index, row), row))
            .collect();
        for (index, row) in rows.as_array().into_iter().flatten().enumerate() {
            let id = given_id(entity, index, row);
            let Some(shown) = shown.get(&id) else {
                let mut row = row.clone();
                row["id"] = json!(id);
                if let Some(given) = given.as_object_mut() {
                    if let Some(rows) = given.entry(entity.clone()).or_insert_with(|| json!([])).as_array_mut() {
                        rows.push(row);
                    }
                }
                continue;
            };
            let edited = given
                .get_mut(entity)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
                .enumerate()
                .find_map(|(index, row)| (given_id(entity, index, row) == id).then_some(row));
            let Some(edited) = edited.and_then(Value::as_object_mut) else {
                continue;
            };
            for (field, value) in row.as_object().into_iter().flatten() {
                if shown.get(field).is_none() && !edited.contains_key(field) {
                    edited.insert(field.clone(), value.clone());
                }
            }
        }
    }
}
