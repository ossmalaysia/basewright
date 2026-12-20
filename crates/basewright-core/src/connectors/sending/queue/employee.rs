//! The sending worker is the sole consumer of submitted employee drafts.
use super::super::{message::Draft, Delivery, Message, SendOutcome};
use super::{attempt_from, contract, sender, text, Attempt, ATTEMPT_COLS};
use crate::agents::email;
use crate::auth::Actor;
use crate::db::OptionalExtension;
use crate::{access, connectors, dberr, get_one, params, ApiErr, App, Connection};
use regex_lite::Regex;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::LazyLock;

type Submission = (String, String, String, i64);

pub(super) fn pending_employee_drafts(db: &Connection) -> Result<Vec<Submission>, ApiErr> {
    let mut stmt = db
        .prepare(
            "SELECT entity, record, employee, pending_version FROM _employee_mail_drafts
        WHERE pending_version IS NOT NULL ORDER BY entity, record LIMIT 50",
        )
        .map_err(dberr)?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(dberr)?
        .collect::<Result<_, _>>()
        .map_err(dberr)
}

/// The only entry to automatic approval. The worker handles committed submissions
/// here, with no request arguments and no current employee tool context.
pub(super) fn send_submitted_employee_draft(
    app: &App,
    entity: &str,
    id: &str,
    name: &str,
    version: i64,
    delivery: &Delivery,
    now: i64,
) -> Result<Option<Attempt>, ApiErr> {
    let db = &app.db;
    let def = &app.contract["entities"][entity];
    db.transaction(|| {
        let on = contract::on_move(def);
        // Match the record write pipeline's lock order before taking the
        // employee and submission locks on PostgreSQL.
        if db.is_postgres() && on.is_some() {
            let found = db.query_row(&format!("SELECT id FROM \"{entity}\" WHERE id = ?1 FOR UPDATE"),
                params![id], |_| Ok(())).optional().map_err(dberr)?;
            if found.is_none() {
                db.execute("DELETE FROM _employee_mail_drafts WHERE entity = ?1 AND record = ?2",
                    params![entity, id]).map_err(dberr)?;
                return Ok(None);
            }
        }
        let account = email::account(db, name, true)?;
        let claimed = db.execute("UPDATE _employee_mail_drafts SET pending_version = NULL
            WHERE entity = ?1 AND record = ?2 AND employee = ?3 AND pending_version = ?4",
            params![entity, id, name, version]).map_err(dberr)?;
        if claimed == 0 { return Ok(None); }
        let Some(account) = account else { return Ok(None); };
        let wait = |reason: &str| {
            email::notify_manager(app, name, entity, id, &version.to_string(), reason)?;
            Ok(None)
        };
        let Some(on) = on else { return wait("The contract’s send move is unavailable."); };
        let Some(draft) = email::authored(db, entity, id)? else { return Ok(None); };
        let stage = text(&def["lifecycle"], "field");
        let Ok(rec) = get_one(db, entity, id) else { return Ok(None); };
        if !crate::inbox::mail_waiting(def, text(&rec, stage)) { return Ok(None); }
        if rec["version"].as_i64() != Some(version) {
            return wait("The submitted draft changed and needs your approval.");
        }
        let (mailbox, policy) = match email::live_settings(app, entity, def, &draft, &account) {
            Ok(settings) => settings,
            Err(reason) => return wait(&reason),
        };
        if policy.approval == email::Approval::Manager {
            return wait("A digital employee submitted an email for your approval.");
        }
        if let Some(reason) = email::inbound_review_reason(db, &draft, None)? {
            return wait(reason);
        }
        match delivery.target() {
            Ok(Some(_)) if policy.approval == email::Approval::KnownThreads => return wait(REDIRECT_REVIEW),
            Ok(_) => {}
            Err(reason) => return wait(&reason),
        }
        let Some(actor) = crate::agents::bot_actor(db, name) else { return Ok(None); };
        let mut preview = match Draft::load(app, entity, def, id, "", rec.clone(), None) {
            Ok(draft) => draft,
            Err(reason) => return wait(&reason),
        };
        preview.employee_account(mailbox, policy, false);
        if super::super::check_refs(db, &app.contract, def, &actor, &preview.values).is_err() {
            return wait("The digital employee cannot read the linked email or document.");
        }
        let msg = match preview.clone().finish(app, &policy.connector, None, Some(name)) {
            Ok((message, _)) => message,
            Err(reason) => return wait(&reason),
        };
        if let Some(reason) = automatic_hold(app, &actor, policy, &preview, &msg, now, None)? {
            return wait(reason);
        }
        // Submission already went through the employee's write permissions.
        // The engine can approve a submitted draft that the author can still read.
        if !access::can(db, &app.contract, def, &actor, "read", &rec) {
            return wait("The digital employee can no longer read the draft.");
        }
        // Only this move gets the configured automatic approval. Preserve all
        // business guards (including combined guards) and never act as a human.
        let mut automatic_def = def.clone();
        if let Some(moves) = automatic_def.pointer_mut("/lifecycle/transitions").and_then(Value::as_array_mut) {
            for mv in moves.iter_mut().filter(|mv| **mv == *on) {
                let mv = mv.as_object_mut().expect("a lifecycle move is an object");
                mv.remove("roles");
                if mv.get("guard").and_then(Value::as_str).is_some_and(|g| {
                    matches!(g.trim(), "user.via == 'screen'" | "user.via == \"screen\"")
                }) {
                    mv.remove("guard");
                }
            }
        }
        let mut target = rec.clone();
        target[stage] = on["to"].clone();
        if basewright_engine::find_move(def, Some(&rec), &target) != Some(on) {
            return wait("The contract has no available send move for this draft.");
        }
        db.execute_batch("SAVEPOINT employee_mail_move").map_err(dberr)?;
        let (actor_before, surface) = crate::ctx();
        let store = crate::documents::current_store();
        crate::set_ctx(name, "agent");
        crate::set_clock(&app.contract);
        crate::documents::set_store(app.files.clone());
        let saved = crate::write_record(db, &app.contract, entity, &automatic_def, &actor,
            Map::from_iter([(stage.to_owned(), on["to"].clone())]), Some((id, &rec)), true);
        crate::documents::set_store(store);
        crate::set_ctx(&actor_before, &surface);
        let saved = match saved {
            Ok(saved) => {
                db.execute_batch("RELEASE SAVEPOINT employee_mail_move").map_err(dberr)?;
                saved
            }
            Err(error) => {
                db.execute_batch("ROLLBACK TO SAVEPOINT employee_mail_move; RELEASE SAVEPOINT employee_mail_move").map_err(dberr)?;
                if error.1 == "db_error" { return Err(error); }
                return wait("The email could not make the contract’s send move and needs your review.");
            }
        };
        db.query_row(&format!("SELECT {ATTEMPT_COLS} FROM _sends WHERE entity = ?1 AND record = ?2 AND record_version = ?3 AND attempt = 1"),
            params![entity, id, saved["version"].as_i64()], attempt_from).optional().map_err(dberr)
    }).map_err(dberr)?
}

fn automatic_hold(
    app: &App,
    actor: &Actor,
    policy: &email::Settings,
    draft: &Draft<'_>,
    message: &Message,
    now: i64,
    own: Option<&str>,
) -> Result<Option<&'static str>, ApiErr> {
    match policy.approval {
        email::Approval::Manager => Ok(Some("A digital employee submitted an email for your approval.")),
        email::Approval::KnownThreads if !permitted(app, actor, policy, draft, message)? => {
            Ok(Some("The reply, recipients, wording or attachments need your approval."))
        }
        email::Approval::Auto if !email::below_cap(app, &actor.name, policy.daily_cap, now, own)? => {
            Ok(Some("The digital employee reached its daily send limit."))
        }
        _ => Ok(None),
    }
}

pub(super) fn send_attempt(
    app: &App,
    row: &Attempt,
    def: &Value,
    delivery: &Delivery,
    lease: i64,
    now: i64,
    account: Option<&email::Account>,
) -> Result<SendOutcome, ApiErr> {
    let fail = |error: String| {
        Ok(SendOutcome::Failed {
            error,
            code: None,
            retry_after: None,
        })
    };
    if email::practice_active(&app.db) {
        return fail("Practice runs cannot send email".into());
    }
    let Some(employee) = row.employee.as_deref() else {
        return fail("The email author is missing".into());
    };
    let Some(account) = account else {
        return fail("The digital employee was removed".into());
    };
    let Some(authored) = email::authored(&app.db, &row.entity, &row.record)? else {
        return fail("The email author is missing".into());
    };
    if authored.employee != employee
        || authored.mailbox != row.employee_mailbox
        || authored.connector.as_deref() != Some(&row.connector)
    {
        return fail("The digital employee’s sending account changed".into());
    }
    let (mailbox, policy) = match email::live_settings(app, &row.entity, def, &authored, account) {
        Ok(settings) => settings,
        Err(error) => return fail(error),
    };
    let Some(on) = contract::on_move(def) else {
        return fail("The send move no longer exists".into());
    };
    let stage = text(&def["lifecycle"], "field");
    let rec = match get_one(&app.db, &row.entity, &row.record) {
        Ok(rec)
            if rec[stage] == on["to"]
                && rec["version"].as_i64() == Some(row.record_version)
                && row.is_latest(&app.db)? =>
        {
            rec
        }
        _ => return fail("The record is no longer waiting for this send".into()),
    };
    let reader = row.owner.as_deref().and_then(|name| crate::users::actor_for(&app.db, name));
    let Some(reader) = reader else {
        return fail("The email has no approver or author".into());
    };
    let checked = !row.employee_auto
        && row.personal_approver.as_deref() == Some(reader.name.as_str())
        && !crate::agents::is_bot(&app.db, &reader.name);
    if !row.employee_auto && !checked {
        return fail("A person must approve this email on the screen".into());
    }
    let mut draft = match Draft::load(app, &row.entity, def, &row.record, &row.id, rec, None) {
        Ok(draft) => draft,
        Err(error) => return fail(error),
    };
    draft.employee_account(mailbox, policy, checked);
    if super::super::check_refs(&app.db, &app.contract, def, &reader, &draft.values).is_err() {
        return fail("The approver or author cannot read the linked email or document".into());
    }
    let (mut message, intended) = match draft.clone().finish(app, &row.connector, None, row.owner.as_deref()) {
        Ok(message) => message,
        Err(error) => return fail(error),
    };
    if row.employee_auto {
        if let Some(reason) = email::inbound_review_reason(&app.db, &authored, Some(&row.id))? {
            return fail(reason.into());
        }
        if let Some(error) = automatic_hold(app, &reader, policy, &draft, &message, now, Some(&row.id))? {
            return fail(error.into());
        }
    } else if policy.approval == email::Approval::Auto && !email::below_cap(app, employee, policy.daily_cap, now, Some(&row.id))? {
        return fail("The digital employee reached its daily send limit.".into());
    }
    let redirect = match delivery.target() {
        Ok(Some(_)) if row.employee_auto && policy.approval == email::Approval::KnownThreads => {
            return fail(REDIRECT_REVIEW.into());
        }
        Ok(redirect) => redirect,
        Err(error) => return fail(error),
    };
    if let Some(address) = redirect {
        Draft::redirect_employee(&mut message, address);
    }
    let logged = app.db.execute("UPDATE _sends SET mailbox = ?2, recipients = ?3, content = ?4 WHERE id = ?1 AND state = 'sending' AND due_at = ?5",
        params![row.id, mailbox, intended.log().to_string(), draft.content_hash(), lease]).map_err(dberr)?;
    if logged == 0 {
        return fail("The send claim expired".into());
    }
    let (Some(sender), Some(options)) = (sender(&row.connector), def["send"].as_object()) else {
        return fail("This server has no sender for the connector".into());
    };
    message.automatic_reply = row.employee_auto;
    let require_thread = row.employee_auto && policy.approval == email::Approval::KnownThreads && redirect.is_none();
    Ok(sender.send_employee(&row.entity, options, &message, require_thread))
}

const REDIRECT_REVIEW: &str = "This server redirects outgoing mail, so this reply cannot be sent automatically in the original thread.";

static MONEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)[%％‰‱٪$＄¢￠€£￡¥￥¤₠-₿֏؋৲৳૱௹฿៛﷼]",
        r"|[0-9][.,٫，．][0-9]|[.,٫，．][0-9]",
        r"|折|优惠|優惠|价格|價格|报价|報價|百分[之比]|人民币|人民幣|美元|欧元|歐元|日元|费用|費用|收费|收費|付款|退款|免费|免費",
        r"|(?:^|[^a-z])(?:",
        // ISO currency codes and common aliases. Check ambiguous English words
        // as codes when capitalized. Amounts and surrounding wording are checked separately.
        r"rm|rmb|aed|afn|amd|aoa|ars|aud|awg|azn|bam|bbd|bdt|bgn|bhd|bif|bmd|bnd|bov|brl|bsd|btn|bwp|byn|bzd",
        r"|cad|cdf|che|chf|chw|clf|clp|cny|cou|crc|cuc|cve|czk|djf|dkk|dop|dzd|egp|ern|etb|eur|fjd|fkp",
        r"|gbp|ghs|gip|gmd|gnf|gtq|gyd|hkd|hnl|htg|huf|idr|ils|inr|iqd|irr|isk|jmd|jod|jpy",
        r"|kes|kgs|khr|kmf|kpw|krw|kwd|kyd|kzt|lak|lbp|lkr|lrd|lsl|lyd|mdl|mga|mkd|mmk|mnt|mop|mru|mur|mvr|mwk|mxn|mxv|myr|mzn",
        r"|nad|ngn|nio|nok|npr|nzd|omr|pab|pgk|php|pkr|pln|pyg|qar|ron|rsd|rub|rwf|sar|sbd|scr|sdg|sek|sgd|shp|sle|sll|sos|srd|ssp|stn|svc|syp|szl",
        r"|thb|tjs|tmt|tnd|ttd|twd|tzs|uah|ugx|usd|usn|uyi|uyu|uyw|uzs|ved|ves|vnd|vuv|wst|xaf|xag|xau|xba|xbb|xbc|xbd|xcd|xcg|xdr|xof|xpd|xpf|xpt|xsu|xts|xua|xxx|yer|zar|zmw|zwg",
        r"|(?-i:ALL|ANG|BOB|COP|CUP|GEL|MAD|PEN|TOP|TRY)",
        r"|discounts?|discounted|discounting|rebates?|prices?|priced|pricing|quotes?|quoted|quoting|quotations?|off|offers?|percent(?:age)?s?|per\s+cent|money|costs?|rates?|fees?|charges?|payments?|invoices?|refunds?|deposits?|free|waiv(?:e|ed|er)|savings?|coupons?|dollars?|ringgit|sen|pounds?|euros?|yen|yuan|diskaun|harga|potongan|sebut\s+harga|peratus|baucar|bayaran|percuma)(?:$|[^a-z])",
    )).unwrap()
});

fn financial(text: &str, draft: bool) -> bool {
    let normalized: String = text
        .chars()
        .map(|ch| match ch {
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(ch as u32 - 0xfee0).unwrap_or(ch),
            _ => ch,
        })
        .collect();
    // A bare number in new text may be a price. The quote renderer adds its
    // own numeric timestamps to the history, so check that history for money
    // wording and amounts with a decimal separator.
    MONEY.is_match(&normalized) || normalized.chars().any(|ch| {
        (draft && ch.is_numeric()) || super::super::message::invisible_mail_char(ch)
    })
}

fn permitted(
    app: &App,
    reader: &Actor,
    settings: &email::Settings,
    draft: &Draft<'_>,
    message: &Message,
) -> Result<bool, ApiErr> {
    if !message.attachments.is_empty()
        || message.from_name.as_deref().is_some_and(|name| financial(name, true))
        || financial(&draft.message.subject, true)
        || financial(&draft.message.text, true)
        || financial(&settings.signature, true)
        || financial(&message.subject, true)
        || financial(&message.text, false)
    {
        return Ok(false);
    }
    let Some(reply) = message
        .reply_to
        .as_ref()
        .filter(|r| r.connector == settings.connector && r.internet_message_id.is_some())
    else {
        return Ok(false);
    };
    let def = &app.contract["entities"][&reply.entity];
    let mailbox = &message.from;
    let db = &app.db;
    let matching = |facts: &Map<String, Value>| {
        facts.get("direction").and_then(Value::as_str) == Some("IN")
            && email::addressed_to(facts, mailbox)
            && facts
                .get("from")
                .and_then(Value::as_str)
                .is_some_and(|a| connectors::mailbox_address(a) && !a.eq_ignore_ascii_case(mailbox))
    };
    let mut stmt = db
        .prepare(
            "SELECT mail_thread, mail_context FROM _connector_items
        WHERE entity = ?1 AND record_id = ?2 AND removed = 0 AND error IS NULL AND mail_thread IS NOT NULL
        ORDER BY alias, provider_id",
        )
        .map_err(crate::dberr)?;
    let rows = stmt
        .query_map(params![reply.entity, reply.record], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(crate::dberr)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(crate::dberr)?;
    let envelope = |raw: &str| serde_json::from_str::<Map<String, Value>>(raw).unwrap_or_default();
    let mut original = rows
        .iter()
        .map(|(thread, raw)| (thread.clone(), envelope(raw)))
        .filter(|(_, f)| matching(f))
        .collect::<Vec<_>>();

    // Older filed items can prove a thread from connector-owned fields if the
    // contract mapped the complete envelope.
    let fields = connectors::from_fields(def);
    let old_field = |source: &str| fields.iter().find(|(_, _, fact)| *fact == source).map(|(f, _, _)| f.as_str());
    let old_envelope = |rec: &Value| {
        ["direction", "from", "to", "cc", "at"]
            .into_iter()
            .filter_map(|fact| {
                old_field(fact)
                    .and_then(|field| rec.get(field))
                    .map(|v| (fact.to_owned(), v.clone()))
            })
            .collect::<Map<String, Value>>()
    };
    if rows.is_empty() {
        if let (Some(thread), Ok(rec)) = (old_field("thread"), get_one(db, &reply.entity, &reply.record)) {
            let filed = db.query_row("SELECT 1 FROM _connector_items WHERE entity = ?1 AND record_id = ?2 AND removed = 0 AND error IS NULL LIMIT 1",
                params![reply.entity, reply.record], |_| Ok(())).optional().map_err(crate::dberr)?.is_some();
            if let Some(thread) = rec[thread].as_str().filter(|_| filed) {
                let facts = old_envelope(&rec);
                if matching(&facts) {
                    original.push((thread.to_owned(), facts));
                }
            }
        }
    }
    let Some((thread, facts)) = original.first() else {
        return Ok(false);
    };
    let stamp = |v: &Value| v.as_str().and_then(super::super::quote::time_key);
    let Some(through) = facts.get("at").and_then(stamp) else {
        return Ok(false);
    };
    if thread.is_empty() || original.iter().any(|(other, _)| other != thread) {
        return Ok(false);
    }

    let mut known = HashSet::new();
    let mut include = |id: &str, facts: Map<String, Value>| {
        let sent_from_mailbox = facts.get("direction").and_then(Value::as_str) == Some("OUT")
            && facts.get("from").and_then(Value::as_str).is_some_and(|a| a.eq_ignore_ascii_case(mailbox));
        let fields: &[&str] = if sent_from_mailbox {
            &["to", "cc"]
        } else if matching(&facts) {
            &["from"]
        } else {
            return;
        };
        if facts.get("at").and_then(stamp).is_some_and(|at| at <= through)
            && get_one(db, &reply.entity, id).is_ok_and(|rec| access::can(db, &app.contract, def, reader, "read", &rec))
        {
            for &field in fields {
                known.extend(facts.get(field).and_then(Value::as_str).unwrap_or_default().split(',')
                    .map(str::trim).filter(|address| connectors::mailbox_address(address)).map(str::to_ascii_lowercase));
            }
        }
    };
    let mut stmt = db
        .prepare(
            "SELECT record_id, mail_context FROM _connector_items
        WHERE entity = ?1 AND mail_thread = ?2 AND record_id IS NOT NULL AND removed = 0 AND error IS NULL",
        )
        .map_err(crate::dberr)?;
    for row in stmt
        .query_map(params![reply.entity, thread], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(crate::dberr)?
    {
        let (id, context) = row.map_err(crate::dberr)?;
        include(&id, envelope(&context));
    }
    if let Some(field) = old_field("thread") {
        let sql = format!(
            "SELECT DISTINCT i.record_id FROM _connector_items i JOIN \"{}\" r ON i.record_id = r.id
            WHERE i.entity = ?1 AND i.mail_context IS NULL AND i.removed = 0 AND i.error IS NULL AND {} = ?2",
            reply.entity,
            db.data_field(field)
        );
        let mut stmt = db.prepare(&sql).map_err(crate::dberr)?;
        for row in stmt
            .query_map(params![reply.entity, thread], |r| r.get::<_, String>(0))
            .map_err(crate::dberr)?
        {
            let id = row.map_err(crate::dberr)?;
            if let Ok(rec) = get_one(db, &reply.entity, &id) {
                include(&id, old_envelope(&rec));
            }
        }
    }
    Ok(!message.recipients.to.is_empty()
        && message.recipients.to.iter().chain(&message.recipients.cc).all(|a| {
            known.contains(&a.to_ascii_lowercase()) || settings.always_cc.iter().any(|cc| cc.eq_ignore_ascii_case(a))
        }))
}
