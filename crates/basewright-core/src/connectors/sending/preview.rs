use super::{message::{reply_subject, Draft}, quote, text, to_fields, Settings};
use crate::agents::email;
use crate::auth::{Actor, Scope};
use crate::db::OptionalExtension;
use crate::{access, dberr, get_one, params, ApiErr, App, Connection};
use serde_json::{json, Value};

pub(crate) fn get(app: &App, actor: &Actor, entity: &str, id: &str) -> Result<Value, ApiErr> {
    crate::need(actor, Scope::Use)?;
    let missing = || (404, "not_found", "Email not found".into(), None);
    let edef = &app.contract["entities"][entity];
    let connector = super::connector_of(edef).ok_or_else(missing)?;
    app.db.read_snapshot(|| {
        let record = get_one(&app.db, entity, id).map_err(|e| if e.0 == 404 { missing() } else { e })?;
        if !access::can(&app.db, &app.contract, edef, actor, "read", &record) {
            return Err(missing());
        }
        let (stage, error, sent_at) = status(app, actor, entity, edef, &record)?;
        let owner = send_owner(app, actor, entity, edef, &record)?;
        let failed = |_| (500, "server_error", "The email preview could not be built".into(), None);
        let mut draft = Draft::load(app, entity, edef, id, "", record, Some(actor)).map_err(failed)?;
        draft.message.authority.owner = owner;
        let mut problems = vec![];
        if let Some(author) = email::authored(&app.db, entity, id)? {
            if let Some(account) = email::account(&app.db, &author.employee, false)? {
                match email::bound_settings(edef, &author, &account) {
                    Ok((send_from, settings)) => {
                        let checked = app.db.query_row(
                            "SELECT 1 FROM _sends WHERE id = (SELECT id FROM _sends WHERE entity = ?1 AND record = ?2
                                ORDER BY record_version DESC, attempt DESC LIMIT 1)
                                AND employee_auto = 0 AND personal_approver IS NOT NULL
                                AND state IN ('queued','sending','sent','unknown')",
                            params![entity, id], |_| Ok(()),
                        ).optional().map_err(dberr)?.is_some();
                        draft.employee_account(send_from, settings, checked);
                        if let Err(error) = super::employee_send_as(entity, edef, send_from) {
                            problems.push(error);
                        }
                    }
                    Err(problem) => problems.push(problem),
                }
            } else {
                problems.push("The digital employee was removed".into());
            }
        } else {
            let settings = Settings { send_from: crate::connectors::service::send_from(entity), ..Settings::default() };
            match crate::connectors::service::personal_from(app, connector, &draft.message.from, &draft.message.authority) {
                Err(error) => problems.push(error),
                Ok(false) if !settings.allows(&draft.message.from) => problems.push(super::MAILBOX_NOT_ALLOWED.into()),
                Ok(_) => {}
            }
        }
        let msg = draft.preview(app, actor, &mut problems).map_err(failed)?;
        let attachments: Vec<_> = msg.attachments.iter().map(|a| json!({"name": a.name, "mime": a.mime, "size": a.bytes.len(), "url": a.url, "from": a.from})).collect();
        Ok(json!({"from": msg.from, "from_name": msg.from_name, "to": msg.recipients.to, "cc": msg.recipients.cc,
            "subject": msg.subject, "text": msg.text, "html": msg.html, "attachments": attachments, "reply": msg.reply_to.is_some(),
            "problems": problems, "stage": stage, "error": error, "sent_at": sent_at}))
    }).map_err(dberr)?
}

fn send_owner(app: &App, actor: &Actor, entity: &str, edef: &Value, record: &Value) -> Result<Option<String>, ApiErr> {
    let stage_field = text(&edef["lifecycle"], "field");
    let links = access::Links::new(&app.db, &app.contract);
    if (actor.external.is_some() || access::field_visible(&links, edef, actor, record, stage_field))
        && super::contract::on_move(edef).is_some_and(|on| record[stage_field] == on["to"])
    {
        let queued = app.db.query_row(
            "SELECT personal_approver FROM _sends WHERE entity = ?1 AND record = ?2 ORDER BY record_version DESC, attempt DESC LIMIT 1",
            params![entity, text(record, "id")], |row| row.get::<_, Option<String>>(0),
        ).optional().map_err(dberr)?;
        if let Some(owner) = queued { return Ok(owner); }
    }
    Ok(super::queue::personal_approver(actor).map(str::to_owned))
}

fn status(app: &App, actor: &Actor, entity: &str, edef: &Value, record: &Value) -> Result<(Value, Value, Value), ApiErr> {
    let hidden = access::hidden(&app.contract, edef, actor);
    let grants = access::field_rules(&app.contract, edef, actor, "read").filter(|_| actor.external.is_none());
    let allowed = grants.as_ref().and_then(|g| g.allowed(&access::Links::new(&app.db, &app.contract), edef, actor, record));
    let visible = |field: &str| !hidden.contains(field) && allowed.as_ref().is_none_or(|fields| fields.contains(field));
    let stage_field = text(&edef["lifecycle"], "field");
    if !visible(stage_field) {
        return Ok((Value::Null, Value::Null, Value::Null));
    }
    let stage = record[stage_field].clone();
    let result = |fact| edef["fields"].as_object().into_iter().flatten()
        .find(|(_, d)| d["from"] == fact)
        .map(|(field, _)| if !visible(field) { Value::Null } else { record[field].clone() });
    let (mut error, mut sent_at) = (result("error"), result("sent_at"));
    if (error.is_none() || sent_at.is_none()) && allowed.is_none() {
        let attempt = app.db.query_row(
            "SELECT state, error, sent_at FROM _sends WHERE entity = ?1 AND record = ?2 ORDER BY record_version DESC, attempt DESC LIMIT 1",
            params![entity, text(record, "id")],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
        ).optional().map_err(dberr)?;
        if let Some((state, why, at)) = attempt.filter(|(state, ..)| super::STATES.contains(&state.as_str())) {
            if edef["send"]["results"][state] == stage {
                error.get_or_insert(json!(why));
                sent_at.get_or_insert(json!(at));
            }
        }
    }
    Ok((stage, error.unwrap_or(Value::Null), sent_at.unwrap_or(Value::Null)))
}

// The inbox has the worked-out, visible fields already. It only needs the subject.
pub(crate) fn subject(db: &Connection, contract: &Value, actor: &Actor, edef: &Value, record: &Value) -> Option<String> {
    let inputs = to_fields(edef);
    inputs.iter().filter(|(_, d)| d["to"] == "reply_to").filter_map(|(f, d)| {
        let id = text(record, f);
        if id.is_empty() { return None; }
        let entity = text(d, "entity");
        let answered = quote::readable_answer(db, contract, actor, entity, id).ok()?;
        Some(quote::subject(&contract["entities"][entity], &answered))
    }).last().flatten().map(|original| reply_subject(&original)).or_else(|| {
        inputs.iter().find_map(|(f, d)| {
            let subject = text(record, f);
            (d["to"] == "subject" && !subject.trim().is_empty()).then(|| subject.to_string())
        })
    })
}


/// The address and subject shown before a decision, without rendering the
/// message, reading its attachments, or resolving the sending connection.
pub(crate) fn summary(app: &App, actor: &Actor, entity: &str, edef: &Value, id: &str, record: Value) -> (Option<String>, Vec<String>) {
    let Ok(draft) = Draft::load(app, entity, edef, id, "", record, Some(actor)) else { return (None, vec![]) };
    let subject = subject(&app.db, &app.contract, actor, edef, &draft.values);
    let mut to = draft.message.recipients.to;
    if to.is_empty() {
        for (field, def) in to_fields(edef).into_iter().filter(|(_, d)| d["to"] == "reply_to") {
            let (target, id) = (text(def, "entity"), text(&draft.values, field));
            if id.is_empty() { continue; }
            if let Ok(row) = quote::readable_answer(&app.db, &app.contract, actor, target, id) {
                let fields = crate::connectors::from_fields(&app.contract["entities"][target]);
                if let Some(address) = fields.iter().find(|(_, _, fact)| *fact == "from").and_then(|(f, _, _)| row[*f].as_str()).filter(|s| super::message::address_ok(s)) {
                    to.push(address.to_string());
                }
            }
        }
    }
    (subject, to)
}
