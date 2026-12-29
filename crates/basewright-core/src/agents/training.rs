//! Training case management. The practice worker owns execution and the scratch app.
use super::*;
use crate::cases;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

mod practice;
mod redaction;
pub(crate) use practice::reached_send_state;
pub(super) use practice::{accumulate_usage, active as practice_active, canned};
pub use practice::{
    claim, execute, fail, finish, heartbeat, http, is_token, practice_bearer, RunResult, Work,
};

pub(super) const PRACTICE_PROMPT: &str = "\n\nIf ask_manager returns an answer, use it and continue the task. If it returns no answer, stop.";

pub(crate) const DDL: &str = "
CREATE TABLE IF NOT EXISTS _agent_cases (
    id TEXT PRIMARY KEY, agent TEXT NOT NULL, name TEXT NOT NULL, starts TEXT NOT NULL, job TEXT,
    task TEXT NOT NULL, given TEXT NOT NULL, checks TEXT NOT NULL, rubric TEXT NOT NULL,
    answers TEXT, source TEXT, entity TEXT, record_id TEXT, version BIGINT NOT NULL,
    created_by TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS _agent_cases_agent ON _agent_cases(agent, id);
CREATE TABLE IF NOT EXISTS _agent_case_runs (
    id TEXT PRIMARY KEY, case_id TEXT NOT NULL, case_version BIGINT NOT NULL, agent TEXT NOT NULL,
    batch TEXT, status TEXT NOT NULL, requested_by TEXT NOT NULL, queued_at TEXT NOT NULL,
    case_data TEXT NOT NULL, started_at TEXT, finished_at TEXT, lease BIGINT NOT NULL DEFAULT 0,
    provider TEXT, model TEXT, skills TEXT, setup_fingerprint TEXT, score BIGINT,
    checks_passed BIGINT, checks_total BIGINT, judge_provider TEXT, judge_model TEXT,
    tokens_in BIGINT, tokens_out BIGINT, cost BIGINT, judge_cost BIGINT,
    rubric_scores TEXT, reply TEXT, log TEXT, transcript TEXT, changed TEXT, result TEXT
);
CREATE INDEX IF NOT EXISTS _agent_case_runs_case ON _agent_case_runs(agent, case_id, queued_at);
CREATE INDEX IF NOT EXISTS _agent_case_runs_queue ON _agent_case_runs(status, queued_at);
CREATE UNIQUE INDEX IF NOT EXISTS _agent_case_runs_single_worker ON _agent_case_runs(status) WHERE status = 'running';
CREATE TABLE IF NOT EXISTS _agent_training_settings (
    id TEXT PRIMARY KEY, provider TEXT NOT NULL, model TEXT NOT NULL
);
";

fn invalid(message: impl Into<String>) -> ApiErr {
    err(422, "invalid_training_case", message)
}

fn string(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").trim().to_owned()
}

fn json_column(r: &crate::db::Row, index: i32) -> Result<Value, crate::db::DbErr> {
    Ok(r.get::<_, Option<String>>(index)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null))
}

const CASE_COLUMNS: &str = "id,agent,name,starts,job,task,given,checks,rubric,answers,source,entity,record_id,version,created_by,created_at,updated_at";
fn case_row(r: &crate::db::Row) -> Result<Value, crate::db::DbErr> {
    let mut v = json!({});
    for (i, key) in CASE_COLUMNS.split(',').enumerate() {
        v[key] = match i {
            6..=8 => json_column(r, i as i32)?,
            13 => json!(r.get::<_, i64>(i)?),
            _ => json!(r.get::<_, Option<String>>(i)?),
        };
    }
    Ok(v)
}

fn get_case(db: &Connection, agent: &str, id: &str) -> Result<Value, ApiErr> {
    db.query_row(
        &format!("SELECT {CASE_COLUMNS} FROM _agent_cases WHERE agent=?1 AND id=?2"),
        params![agent, id],
        case_row,
    )
    .optional()
    .map_err(dberr)?
    .ok_or_else(|| missing("training case"))
}

fn all_cases(db: &Connection, agent: &str) -> Result<Vec<Value>, ApiErr> {
    let mut stmt = db
        .prepare(&format!(
            "SELECT {CASE_COLUMNS} FROM _agent_cases WHERE agent=?1 ORDER BY name,id"
        ))
        .map_err(dberr)?;
    stmt.query_map(params![agent], case_row)
        .map_err(dberr)?
        .collect::<Result<_, _>>()
        .map_err(dberr)
}

fn given_id(entity: &str, index: usize, row: &Value) -> String {
    row["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}-{}", entity.to_lowercase(), index + 1))
}

fn validate(contract: &Value, c: &Value) -> Result<(), ApiErr> {
    let given = &c["given"];
    let mut errors = vec![];
    cases::check_given(contract, Some(given), &mut errors);
    let mut used_ids = BTreeSet::new();
    for (entity, rows) in given.as_object().into_iter().flatten() {
        for (index, row) in rows.as_array().into_iter().flatten().enumerate() {
            let id = given_id(entity, index, row);
            if !row.is_object()
                || row
                    .get("id")
                    .is_some_and(|id| id.as_str().is_none_or(|s| s.trim().is_empty()))
            {
                errors.push(format!(
                    "Given {entity} row {} needs a record map and a text id, if supplied",
                    index + 1
                ));
            }
            if !used_ids.insert(id.clone()) {
                errors.push(format!("Duplicate starting record id: {id}"));
            }
        }
    }
    let ids: Vec<_> = used_ids.into_iter().collect();
    let checks = c["checks"]
        .as_array()
        .ok_or_else(|| invalid("Checks must be a list"))?;
    for check in checks {
        let mut fields = check
            .as_object()
            .cloned()
            .ok_or_else(|| invalid("Each check must be a map"))?;
        if fields.remove("must").is_some_and(|v| !v.is_boolean()) || fields.len() != 1 {
            return Err(invalid(
                "Write one expectation per check, with optional must: true",
            ));
        }
        let (key, value) = fields.iter().next().unwrap();
        match key.as_str() {
            "called" | "not_called" if value.as_str().is_some_and(|s| !s.trim().is_empty()) => {}
            "asked_manager" if value.is_boolean() => {}
            "sent" if value == &json!(false) => {}
            "called" | "not_called" | "asked_manager" | "sent" => return Err(invalid("Use a tool name for called or not_called, a boolean for asked_manager, and false for sent")),
            "refused" | "failed_runs" | "view" => return Err(invalid("Training checks use record fields, count, notified, and staff checks")),
            "count" if value.as_object().is_none_or(|counts| counts.is_empty() || counts.values().any(|n| {
                !n.is_u64() && n.as_object().is_none_or(|spec| {
                    spec.keys().any(|k| !matches!(k.as_str(), "where" | "is" | "at_least"))
                        || spec.contains_key("is") == spec.contains_key("at_least")
                        || spec.get("is").or_else(|| spec.get("at_least")).is_none_or(|v| !v.is_u64())
                        || spec.get("where").is_some_and(|f| !f.is_object())
                })
            })) => return Err(invalid("Count needs entity names with a number or a map with is or at_least and optional where")),
            "count" => {
                // Use the contract-test grammar to validate the entity names too.
                let mut exact = value.clone();
                for spec in exact.as_object_mut().unwrap().values_mut() {
                    if let Some(min) = spec.as_object_mut().and_then(|s| s.remove("at_least")) {
                        spec["is"] = min;
                    }
                }
                cases::check_expect(contract, &Map::from_iter([("count".into(), exact)]), &ids, &mut errors);
            }
            "notified" if !value.as_str().is_some_and(|s| !s.trim().is_empty()) &&
                !value.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))) =>
                return Err(invalid("Notified needs a person or role, or a list of names")),
            _ => cases::check_expect(contract, &fields, &ids, &mut errors),
        }
    }
    if !errors.is_empty() {
        return Err(invalid(errors.join("\n")));
    }
    let rubric = c["rubric"]
        .as_array()
        .filter(|a| a.len() <= 6)
        .ok_or_else(|| invalid("Rubric must be a list of up to six criteria"))?;
    let mut criteria = BTreeSet::new();
    for item in rubric {
        let criterion = item["criterion"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.chars().count() <= 1000);
        if !criterion.is_some_and(|s| criteria.insert(s.trim()))
            || !item["weight"]
                .as_f64()
                .is_some_and(|n| n > 0.0 && n <= 1_000_000.0)
        {
            return Err(invalid(
                "Give each rubric row a distinct criterion and a positive weight (up to 1000000)",
            ));
        }
    }
    Ok(())
}

fn save(
    app: &App,
    actor: &Actor,
    agent: &str,
    id: Option<&str>,
    mut c: Value,
) -> Result<Value, ApiErr> {
    let db = &app.db;
    let old = id.map(|id| get_case(db, agent, id)).transpose()?;
    if let Some(old) = &old {
        if c.get("version").is_some_and(|v| v != &old["version"]) {
            return Err(err(
                409,
                "case_changed",
                "This case changed while you were editing it. Reload and try again.",
            ));
        }
        if c["given"].is_object() {
            let mut seen = old.clone();
            let access = crate::access::Links::new(db, &app.contract);
            redaction::redact_case(db, &access, actor, &mut seen);
            redaction::keep_hidden(&old["given"], &seen["given"], &mut c["given"]);
        }
        let mut merged = old.as_object().unwrap().clone();
        for (key, v) in c.as_object().into_iter().flatten() {
            merged.insert(key.clone(), v.clone());
        }
        c = Value::Object(merged);
    }
    let name = bounded(&string(&c, "name"), 200, "name")?;
    let task = bounded(&string(&c, "task"), 16000, "task")?;
    let answers = bounded(&string(&c, "answers"), 8000, "answers")?;
    let source = bounded(&string(&c, "source"), 500, "source")?;
    let starts = c["starts"].as_str().unwrap_or("request");
    let job = match starts {
        "request" if !task.is_empty() => None,
        "request" => return Err(invalid("Write the request the employee will receive")),
        "job" => {
            let job = string(&c, "job");
            if !jobs(db, agent)?.iter().any(|j| j["id"] == job) {
                return Err(invalid("Choose one of this employee's jobs"));
            }
            Some(job)
        }
        _ => return Err(invalid("Starts must be job or request")),
    };
    if name.is_empty() {
        return Err(invalid("Give the case a name"));
    }
    for (key, default) in [
        ("given", json!({})),
        ("checks", json!([])),
        ("rubric", json!([])),
    ] {
        if c.get(key).is_none() {
            c[key] = default;
        }
    }
    validate(&app.contract, &c)?;
    let id = id.map(str::to_owned).unwrap_or_else(new_id);
    let at = now();
    let value = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let mut args = params![
        id,
        agent,
        name,
        c["starts"].as_str().unwrap_or("request"),
        job,
        task,
        c["given"].to_string(),
        c["checks"].to_string(),
        c["rubric"].to_string(),
        value(&answers),
        value(&source),
        c["entity"].as_str(),
        c["record_id"].as_str(),
        at
    ];
    let n = if let Some(old) = old {
        args.extend(params![old["version"].as_i64()]);
        db.execute("UPDATE _agent_cases SET name=?3,starts=?4,job=?5,task=?6,given=?7,checks=?8,rubric=?9,answers=?10,source=?11,entity=?12,
            record_id=?13,updated_at=?14,version=version+1 WHERE id=?1 AND agent=?2 AND version=?15", args)
    } else {
        args.extend(params![actor.name]);
        db.execute("INSERT INTO _agent_cases (id,agent,name,starts,job,task,given,checks,rubric,answers,source,entity,record_id,version,created_at,updated_at,created_by)
            SELECT ?1,name,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,1,?14,?14,?15 FROM _agents WHERE name=?2", args)
    }.map_err(dberr)?;
    if n != 1 {
        return Err(err(
            409,
            "case_changed",
            "This case changed while you were editing it. Reload and try again.",
        ));
    }
    case_for(app, actor, agent, &id)
}

/// A case as this person may see it. The practice worker reads `get_case`.
fn case_for(app: &App, actor: &Actor, agent: &str, id: &str) -> Result<Value, ApiErr> {
    let mut case = get_case(&app.db, agent, id)?;
    let access = crate::access::Links::new(&app.db, &app.contract);
    redaction::redact_case(&app.db, &access, actor, &mut case);
    Ok(case)
}

fn links(def: &Value, r: &Value) -> Vec<(String, String)> {
    def["fields"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(field, spec)| {
            if spec["type"] != "ref" {
                return None;
            }
            Some((
                spec["entity"].as_str()?.into(),
                r[field].as_str().filter(|id| !id.is_empty())?.into(),
            ))
        })
        .collect()
}

fn automation_fields<'a>(contract: &'a Value, entity: &str) -> BTreeSet<&'a str> {
    let mut fields = BTreeSet::new();
    let mut steps = Vec::new();
    for rule in contract["automations"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
    {
        if rule["run_as"] == "system" {
            steps.push((rule["when"]["entity"].as_str().unwrap_or(""), &rule["do"]));
        }
    }
    while let Some((target, actions)) = steps.pop() {
        for action in actions.as_array().into_iter().flatten() {
            if target == entity {
                fields.extend(
                    action["update"]["set"]
                        .as_object()
                        .into_iter()
                        .flat_map(Map::keys)
                        .map(String::as_str),
                );
            }
            let each = &action["for_each"];
            if let Some(target) = each["entity"].as_str() {
                steps.push((target, &each["do"]));
            }
        }
    }
    fields
}

fn reset_start(
    contract: &Value,
    entity: &str,
    def: &Value,
    hidden: &BTreeSet<String>,
    row: &mut Map<String, Value>,
) {
    let managed = automation_fields(contract, entity);
    for (field, spec) in def["fields"].as_object().into_iter().flatten() {
        if hidden.contains(field) {
            continue;
        }
        let initial = (def["lifecycle"]["field"] == *field)
            .then(|| def["lifecycle"].get("initial"))
            .flatten();
        if spec["type"] == "ref" {
            row.remove(field);
        } else if spec.get("from").is_some()
            || crate::clock_default(spec).is_some()
            || spec["default"] == "current_user"
        {
            // Keep connector content and the original values of creation-time defaults.
            continue;
        } else if let Some(default) = spec.get("default").or(initial) {
            row.insert(field.clone(), default.clone());
        } else if managed.contains(field.as_str())
            && spec["write"]
                .as_array()
                .is_some_and(|roles| roles.iter().any(|role| role == "system"))
        {
            row.remove(field);
        }
    }
}

fn record_label(app: &App, def: &Value, actor: &Actor, record: &Value) -> Option<String> {
    let template = crate::labels::item_template(&app.contract, def, actor)?;
    crate::labels::item_name(&app.db, &app.contract, def, actor, &template, record)
}

fn case_source(
    app: &App,
    access: &crate::access::Links<'_>,
    actor: &Actor,
    case: &Value,
) -> Option<Value> {
    let (entity, id) = case["entity"].as_str().zip(case["record_id"].as_str())?;
    let fallback = || json!({"label":id});
    let Some(def) = app.contract["entities"].get(entity) else {
        return Some(fallback());
    };
    let Ok(raw) = crate::get_one(&app.db, entity, id) else { return Some(fallback()); };
    let Some(record) = redaction::readable_record(access, def, Some(actor), raw.clone()) else {
        return Some(fallback());
    };
    let source_date = def["fields"]
        .as_object()
        .into_iter()
        .flatten()
        .find(|(_, spec)| spec["from"] == "at")
        .map(|(field, _)| field.as_str());
    let sort_date = def["sort"]
        .as_str()
        .map(|sort| sort.trim_start_matches('-'))
        .filter(|field| {
            matches!(
                def["fields"][field]["type"].as_str(),
                Some("date" | "datetime")
            )
        });
    let date = source_date
        .into_iter()
        .chain(sort_date)
        .chain(["created_at"])
        .find_map(|field| record[field].as_str().filter(|date| !date.is_empty()));
    let label = record_label(app, def, actor, &raw).unwrap_or_else(|| id.to_owned());
    Some(json!({"label":label,"date":date}))
}

fn from_record(app: &App, actor: &Actor, agent: &str, body: &Value) -> Result<Value, ApiErr> {
    let entity = string(body, "entity");
    let id = string(body, "id");
    let as_arrived = match body.get("as_arrived") {
        None => true,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| invalid("As it arrived must be true or false"))?,
    };
    let (given, label) = app
        .db
        .read_snapshot(|| {
            let mut wanted = VecDeque::from([(entity.clone(), id.clone())]);
            let mut visited = BTreeSet::new();
            let mut given = Map::new();
            let mut label = None;
            let access = crate::access::Links::new(&app.db, &app.contract);
            while let Some((ent, rid)) = wanted.pop_front() {
                if !visited.insert((ent.clone(), rid.clone())) {
                    continue;
                }
                let def = app.contract["entities"]
                    .get(&ent)
                    .ok_or_else(|| missing("record"))?;
                let rec = match crate::get_one(&app.db, &ent, &rid) {
                    Ok(rec) => rec,
                    Err(e) if e.0 == 404 && label.is_some() => continue,
                    Err(e) => return Err(e),
                };
                let source = label.is_none().then(|| rec.clone());
                let Some(rec) = redaction::readable_record(&access, def, Some(actor), rec) else {
                    if label.is_none() {
                        return Err(missing("record"));
                    }
                    continue;
                };
                let mut row: Map<String, Value> = def["fields"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(f, _)| rec.get(f).map(|v| (f.clone(), v.clone())))
                    .collect();
                if let Some(source) = source {
                    label = Some(record_label(app, def, actor, &source).unwrap_or_else(|| rid.clone()));
                    if as_arrived {
                        let mut hidden = crate::access::record_hidden(&access, def, actor, &source);
                        if actor.external.is_some() {
                            hidden.extend(def["fields"].as_object().into_iter().flatten()
                                .filter(|(field, _)| rec.get(*field).is_none()).map(|(field, _)| field.clone()));
                        }
                        reset_start(&app.contract, &ent, def, &hidden, &mut row);
                    }
                }
                row.insert("id".into(), json!(rid));
                let row = Value::Object(row);
                wanted.extend(links(def, &row));
                given
                    .entry(ent)
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .unwrap()
                    .push(row);
                if given
                    .values()
                    .map(|rows| rows.as_array().unwrap().len())
                    .sum::<usize>()
                    >= 50
                {
                    break;
                }
            }
            Ok((given, label.ok_or_else(|| missing("record"))?))
        })
        .map_err(dberr)??;
    let watch = jobs(&app.db, agent)?
        .into_iter()
        .find(|j| j["entity"] == entity && j["kind"] == "watch");
    let task = format!(
        "Review the {entity} record in the starting records and take the appropriate next steps."
    );
    save(
        app,
        actor,
        agent,
        None,
        json!({
            "name": clip(&label, 160).lines().next().unwrap_or(&id), "starts": if watch.is_some() { "job" } else { "request" },
            "job": watch.map(|j| j["id"].clone()), "task": task, "given": given, "source": format!("{entity} {id}"),
            "entity": entity, "record_id": id,
        }),
    )
}

pub(super) fn judge(db: &Connection) -> Result<Value, ApiErr> {
    db.query_row(
        "SELECT provider,model FROM _agent_training_settings WHERE id='judge'",
        params![],
        |r| Ok(json!({"provider": r.get::<_, String>(0)?, "model": r.get::<_, String>(1)?})),
    )
    .optional()
    .map_err(dberr)
    .map(|v| v.unwrap_or(Value::Null))
}

pub(super) fn settings(
    db: &Connection,
    actor: &Actor,
    method: &str,
    body: &Value,
) -> Result<Value, ApiErr> {
    if !is_admin(actor) || current().is_some() || is_bot(db, &actor.name) {
        return Err(err(
            403,
            "forbidden",
            "Only an admin can manage the training judge",
        ));
    }
    if method == "PUT" {
        let name = string(body, "provider");
        let model = string(body, "model");
        if name.is_empty() && model.is_empty() {
            db.execute(
                "DELETE FROM _agent_training_settings WHERE id='judge'",
                params![],
            )
            .map_err(dberr)?;
        } else {
            provider(db, &name)?
                .filter(|p| p["enabled"] == true)
                .ok_or_else(|| invalid("Choose an enabled judge provider"))?;
            if model.is_empty() {
                return Err(invalid("Give the judge a fixed model"));
            }
            bounded(&model, 200, "model")?;
            db.execute(
                "INSERT INTO _agent_training_settings (id,provider,model) VALUES ('judge',?1,?2)
                ON CONFLICT (id) DO UPDATE SET provider=excluded.provider,model=excluded.model",
                params![name, model],
            )
            .map_err(dberr)?;
        }
    }
    judge(db)
}

const RUN_COLUMNS: &str = "id,case_id,case_version,agent,batch,status,queued_at,started_at,finished_at,provider,model,skills,setup_fingerprint,score,checks_passed,checks_total,judge_provider,judge_model,tokens_in,tokens_out,cost,judge_cost";
fn run_row(r: &crate::db::Row, full: bool) -> Result<Value, crate::db::DbErr> {
    let mut v = json!({});
    for (i, key) in RUN_COLUMNS.split(',').enumerate() {
        v[key] = match i {
            2 | 13..=15 | 18..=19 => json!(r.get::<_, Option<i64>>(i)?),
            20..=21 => json!(r.get::<_, Option<i64>>(i)?.map(dollars)),
            11 => json_column(r, i as i32)?,
            _ => json!(r.get::<_, Option<String>>(i)?),
        };
    }
    if full {
        if let Some(extra) = json_column(r, 22)?.as_object_mut() {
            v.as_object_mut().unwrap().append(extra);
        }
        v["case"] = json_column(r, 23)?;
        if let Some(case) = v["case"].as_object_mut() {
            case.remove("_requester");
        }
        v["rubric_scores"] = json_column(r, 24)?;
        v["reply"] = json!(r.get::<_, Option<String>>(25)?);
        v["log"] = json_column(r, 26)?;
        v["transcript"] = json_column(r, 27)?;
        v["changed"] = json_column(r, 28)?;
    }
    Ok(v)
}

fn list_runs(db: &Connection, agent: &str, case: &str) -> Result<Vec<Value>, ApiErr> {
    let mut stmt = db.prepare(&format!("SELECT {RUN_COLUMNS} FROM _agent_case_runs WHERE agent=?1 AND case_id=?2 ORDER BY queued_at DESC,id DESC LIMIT 100")).map_err(dberr)?;
    stmt.query_map(params![agent, case], |r| run_row(r, false))
        .map_err(dberr)?
        .collect::<Result<_, _>>()
        .map_err(dberr)
}

fn queue(
    app: &App,
    actor: &Actor,
    agent: &Value,
    items: Vec<Value>,
    all: bool,
) -> Result<Value, ApiErr> {
    let host = need_host()?;
    if !host.training_available() {
        return Err(err(
            409,
            "unavailable",
            "Practice runs are not available on this server",
        ));
    }
    if !cases::available() {
        return Err(err(
            409,
            "unavailable",
            "Practice runs need a scratch database",
        ));
    }
    need_ready_for_task(agent)?;
    practice::check_starting_records(app, agent, &items)?;
    let db = &app.db;
    let name = agent["name"].as_str().unwrap_or_default();
    let batch = all.then(new_id);
    let ids = db.transaction(|| {
        let mut ids = vec![];
        for mut c in items {
            let id = new_id();
            c["_requester"] = json!(actor);
            let n = db.execute("INSERT INTO _agent_case_runs (id,case_id,case_version,agent,batch,status,requested_by,queued_at,case_data)
                SELECT ?1,id,?2,agent,?3,'queued',?4,?5,?6 FROM _agent_cases WHERE agent=?7 AND id=?8",
                params![id, c["version"].as_i64(), batch, actor.name, now(), c.to_string(), name, c["id"].as_str()]).map_err(dberr)?;
            if n == 0 { return Err(missing("training case")); }
            ids.push(id);
        }
        Ok::<_, ApiErr>(ids)
    }).map_err(dberr)??;
    host.kick_training();
    Ok(json!({"runs": ids, "batch": batch}))
}

fn current_setup(app: &App, agent: &Value) -> Result<Value, ApiErr> {
    let p = provider(&app.db, agent["provider"].as_str().unwrap_or(""))?.unwrap_or(Value::Null);
    Ok(json!({
        "provider": p["name"], "model": model(agent, &p),
        "skills": practice::used_skills(app, agent)?.0,
        "estimated_cost": estimate(&p),
    }))
}

fn model(agent: &Value, p: &Value) -> String {
    agent["model"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .or_else(|| effective_default_model(p, host().as_deref()))
        .unwrap_or_default()
}

fn estimate(p: &Value) -> Option<f64> {
    // Prices are per million tokens. Use 4,000 input and 1,000 output tokens
    // per case until a matching priced run is available.
    let cost = p["price_in"].as_f64()? * 0.004 + p["price_out"].as_f64()? * 0.001;
    (cost > 0.0).then_some(cost)
}

fn overview(app: &App, actor: &Actor, agent: &Value, name: &str) -> Result<Value, ApiErr> {
    let db = &app.db;
    let mut items = all_cases(db, name)?;
    let (mut total, mut scored, mut passed, mut checks) = (0, 0, 0, 0);
    let (active, queued): (i64, i64) = db.query_row(
        "SELECT COUNT(CASE WHEN status='running' THEN 1 END), COUNT(CASE WHEN status='queued' THEN 1 END)
         FROM _agent_case_runs WHERE agent=?1 AND status IN ('running','queued')",
        params![name], |r| Ok((r.get(0)?, r.get(1)?))
    ).map_err(dberr)?;
    let mut batches = BTreeMap::<String, Vec<Value>>::new();
    let mut cost = Some(0.0);
    let setup = current_setup(app, agent)?;
    let judge = judge(db)?;
    let estimate_judge = provider(db, judge["provider"].as_str().unwrap_or(""))?
        .as_ref()
        .and_then(estimate);
    let access = crate::access::Links::new(db, &app.contract);
    for c in &mut items {
        redaction::redact_case(db, &access, actor, c);
        if let Some(source) = case_source(app, &access, actor, c) {
            c["source_record"] = source;
        }
        let mut recent = list_runs(db, name, c["id"].as_str().unwrap_or(""))?;
        if let Some(last) = recent.first() {
            c["last_run"] = last.clone();
        }
        if let Some(last) = recent
            .iter()
            .find(|r| !matches!(r["status"].as_str(), Some("running" | "queued")))
        {
            c["latest_result"] = last.clone();
            if let Some(score) = last["score"].as_i64() {
                total += score;
                scored += 1;
            }
            passed += last["checks_passed"].as_i64().unwrap_or(0);
            checks += last["checks_total"].as_i64().unwrap_or(0);
        }
        let has_rubric = c["rubric"].as_array().is_some_and(|a| !a.is_empty());
        let prior = recent.iter().find(|r| {
            r["provider"] == setup["provider"]
                && r["model"] == setup["model"]
                && ((!has_rubric && r["judge_provider"].is_null())
                    || (has_rubric
                        && r["judge_provider"] == judge["provider"]
                        && r["judge_model"] == judge["model"]))
                && r["case_version"] == c["version"]
                && r["score"].is_number()
                && r["cost"].as_f64().is_some_and(|cost| cost > 0.0)
        });
        let estimate = prior.and_then(|r| r["cost"].as_f64()).or_else(|| {
            let staff_cost = setup["estimated_cost"].as_f64()?;
            let judge_cost = if has_rubric && !judge.is_null() {
                estimate_judge?
            } else {
                0.0
            };
            Some(staff_cost + judge_cost)
        });
        cost = cost.zip(estimate).map(|(total, case)| total + case);
        for r in &recent {
            if let Some(batch) = r["batch"].as_str() {
                batches.entry(batch.to_owned()).or_default().push(r.clone());
            }
        }
        recent.retain(|r| r["score"].is_number());
        recent.truncate(20);
        recent.reverse();
        c["trend"] = json!(recent);
    }
    let mut trend: Vec<_> = batches.into_values().filter_map(|runs| {
        let scores: Vec<_> = runs.iter().filter_map(|r| r["score"].as_i64()).collect();
        if scores.is_empty() || runs.iter().any(|r| matches!(r["status"].as_str(), Some("queued" | "running"))) { return None; }
        let setups: BTreeSet<_> = runs.iter().filter(|r| r["setup_fingerprint"].is_string())
            .map(|r| json!([r["provider"], r["model"], r["skills"], r["setup_fingerprint"]]).to_string()).collect();
        Some(json!({"batch": runs[0]["batch"], "score": scores.iter().sum::<i64>() / scores.len() as i64, "setups": setups}))
    }).collect();
    if trend.len() > 20 {
        trend.drain(..trend.len() - 20);
    }
    let jobs = jobs(db, name)?;
    let mut sources: Vec<_> = jobs.iter().filter_map(|j| j["entity"].as_str()).collect();
    sources.sort_unstable();
    sources.dedup();
    Ok(
        json!({"items": items, "average": (scored > 0).then(|| total / scored.max(1)), "checks_passed":passed,"checks_total":checks,
        "running":active,"queued":queued,"trend":trend,"setup":setup,"jobs":jobs,"source_entities":sources,
        "estimated_cost":cost.filter(|cost| *cost > 0.0),"judge_configured": !judge.is_null(),"available":host().is_some_and(|h| h.training_available()) && cases::available()}),
    )
}

pub fn route(
    app: &mut App,
    actor: &Actor,
    method: &str,
    agent: &str,
    path: &[&str],
    body: &str,
) -> Result<(u16, Value), ApiErr> {
    crate::need(actor, Scope::Use)?;
    let employee = managed(&app.db, actor, agent)?;
    if current().is_some() || is_bot(&app.db, &actor.name) {
        return Err(err(
            403,
            "forbidden",
            "Training cases are managed by people",
        ));
    }
    let body = || parse_body(body).map(Value::Object);
    let db = &app.db;
    let ok = |v| Ok((200, v));
    match (method, path) {
        ("GET", []) => db.read_snapshot(|| ok(overview(app, actor, &employee, agent)?)).map_err(dberr)?,
        ("POST", []) => Ok((201, save(app, actor, agent, None, body()?)?)),
        ("POST", ["from-record"]) => Ok((201, from_record(app, actor, agent, &body()?)?)),
        ("POST", ["run-all"]) => Ok((
            202,
            queue(app, actor, &employee, all_cases(db, agent)?, true)?,
        )),
        ("POST", ["stop"]) => {
            let n = db.execute("UPDATE _agent_case_runs SET status='stopped',finished_at=?2 WHERE agent=?1 AND status='queued'", params![agent, now()]).map_err(dberr)?;
            ok(json!({"stopped": n}))
        }
        ("GET", ["runs", id]) => {
            db.read_snapshot(|| {
                let mut run = db.query_row(&format!("SELECT {RUN_COLUMNS},result,case_data,rubric_scores,reply,log,transcript,changed FROM _agent_case_runs WHERE agent=?1 AND id=?2"),
                    params![agent, id], |r| run_row(r, true)).optional().map_err(dberr)?.ok_or_else(|| missing("training run"))?;
                let records = run.as_object_mut().unwrap().remove(redaction::RECORDS_KEY);
                redaction::redact_saved(db, &app.contract, actor, &mut run, records);
                ok(run)
            }).map_err(dberr)?
        }
        ("GET", [id]) => db.read_snapshot(|| ok(case_for(app, actor, agent, id)?)).map_err(dberr)?,
        ("PUT" | "PATCH", [id]) => ok(save(app, actor, agent, Some(id), body()?)?),
        ("DELETE", [id]) => {
            db.transaction(|| {
                get_case(db, agent, id)?;
                db.execute(
                    "DELETE FROM _agent_case_runs WHERE agent=?1 AND case_id=?2",
                    params![agent, id],
                )
                .map_err(dberr)?;
                db.execute(
                    "DELETE FROM _agent_cases WHERE agent=?1 AND id=?2",
                    params![agent, id],
                )
                .map_err(dberr)?;
                Ok::<_, ApiErr>(())
            })
            .map_err(dberr)??;
            ok(json!({"deleted": id}))
        }
        ("POST", [id, "run"]) => Ok((
            202,
            queue(app, actor, &employee, vec![get_case(db, agent, id)?], false)?,
        )),
        ("GET", [id, "runs"]) => {
            get_case(db, agent, id)?;
            ok(json!({"items": list_runs(db, agent, id)?}))
        }
        _ => Err(missing("training route")),
    }
}

pub(crate) fn tools(actor: &Actor) -> Vec<Value> {
    let mut out: Vec<_> = [
        ("training_cases", "List an employee's training cases, trends, setup and estimated run cost.", &["employee"][..], true, false),
        ("training_case", "Read one training case.", &["employee", "id"][..], true, false),
        ("save_training_case", "Create a case, or update one by id. Use starts request or job with a job id. Given is a map of entity names to lists of starting records. Checks use the contract-test expect grammar plus called, not_called, asked_manager and sent: false. Add must: true for a required check.", &["employee", "case"][..], false, false),
        ("delete_training_case", "Delete a training case and its run history.", &["employee", "id"][..], false, true),
        ("training_case_from_record", "Create a training case from a readable record. By default reset it as it arrived. Set as_arrived to false to keep its current fields and copy readable linked records.", &["employee", "entity", "id"][..], false, false),
        ("run_training", "Queue an employee's training case by id. Omit id to queue all its cases.", &["employee"][..], false, false),
        ("stop_training", "Stop an employee's queued training runs.", &["employee"][..], false, false),
        ("training_runs", "List the runs for a training case.", &["employee", "id"][..], true, false),
        ("training_run", "Read a practice run, its result, checks, and transcript.", &["employee", "id"][..], true, false),
        ("teach_employee", "Explicitly save a reviewed fact to the employee's regular memory as its manager.", &["employee", "fact"][..], false, false),
    ].into_iter().map(|(name, desc, required, read, destructive)| {
        let mut props = json!({"employee": {"type":"string"}});
        if required.contains(&"id") || matches!(name, "save_training_case" | "run_training") { props["id"] = json!({"type":"string"}); }
        if required.contains(&"entity") { props["entity"] = json!({"type":"string"}); }
        if name == "training_case_from_record" { props["as_arrived"] = json!({"type":"boolean","default":true}); }
        if required.contains(&"case") { props["case"] = json!({"type":"object"}); }
        if name == "teach_employee" {
            props["subject"] = json!({"type":"string"});
            props["fact"] = json!({"type":"string"});
        }
        crate::mcp::tool(name, desc, props, required, read, destructive)
    }).collect();
    if is_admin(actor) {
        out.push(crate::mcp::tool("training_judge", "Read the training judge. Set provider and model together to change it, or pass two empty strings to clear it.", json!({
            "provider":{"type":"string"}, "model":{"type":"string"}
        }), &[], false, false));
    }
    out
}

pub(crate) fn mcp(
    app: &mut App,
    actor: &Actor,
    name: &str,
    args: &Value,
) -> Option<Result<Value, ApiErr>> {
    let employee = args["employee"].as_str().unwrap_or("");
    let id = args["id"].as_str().unwrap_or("");
    let (method, path): (&str, &[&str]) = match name {
        "training_cases" => ("GET", &[]),
        "training_case" => ("GET", &[id]),
        "save_training_case" if id.is_empty() => ("POST", &[]),
        "save_training_case" => ("PUT", &[id]),
        "delete_training_case" => ("DELETE", &[id]),
        "training_case_from_record" => ("POST", &["from-record"]),
        "run_training" if id.is_empty() => ("POST", &["run-all"]),
        "run_training" => ("POST", &[id, "run"]),
        "stop_training" => ("POST", &["stop"]),
        "training_runs" => ("GET", &[id, "runs"]),
        "training_run" => ("GET", &["runs", id]),
        "teach_employee" => {
            return Some(
                super::route(
                    app,
                    actor,
                    "POST",
                    &["employees", employee, "memory"],
                    "",
                    &args.to_string(),
                )
                .map(|(_, value)| value),
            )
        }
        "training_judge" => {
            return Some(settings(
                &app.db,
                actor,
                if args.get("provider").is_some() || args.get("model").is_some() {
                    "PUT"
                } else {
                    "GET"
                },
                args,
            ))
        }
        _ => return None,
    };
    let body = if name == "save_training_case" {
        &args["case"]
    } else {
        args
    };
    Some(route(app, actor, method, employee, path, &body.to_string()).map(|(_, v)| v))
}
