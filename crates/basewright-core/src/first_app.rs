//! The guided start of an app that has nothing in it yet (docs/first-app.md): an owner connects
//! Claude or ChatGPT, sends it one message, answers its questions, then checks and approves the
//! first version. The screen's start page asks `GET /api/v1/first-app` how far that is, and the
//! assistant reads its short guide with the MCP tool `first_app_guide`.
use crate::auth::{Actor, Scope};
use crate::db::{Db as Connection, OptionalExtension};
use crate::{changes, params, ApiErr, App};
use serde_json::{json, Value};

const GUIDE: &str = include_str!("first_app.md");
/// The title `templates/empty` gives an app. It says nothing about the business.
const EMPTY_TITLE: &str = "New workspace";
/// The audit's `entity` for an assistant that read the guide.
const STARTED: &str = "_first_app";

thread_local! {
    /// The name the host gave this app (`BASEWRIGHT_APP_TITLE`), for the request being answered.
    static HOST_TITLE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The host's name for the app, from its settings: one line of at most 80 characters.
pub fn host_title(raw: Option<&str>) -> Option<String> {
    let text: String = raw?.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let text: String = text.trim().chars().take(80).collect();
    (!text.is_empty()).then_some(text)
}

pub fn set_host_title(title: Option<&str>) {
    HOST_TITLE.with(|t| *t.borrow_mut() = title.map(String::from));
}

/// Whether nothing is built yet: no contract, or one without entities.
pub fn empty(contract: &Value) -> bool {
    contract.get("entities").and_then(Value::as_object).is_none_or(|e| e.is_empty())
}

/// What the app is called: its contract's title, or before it has one of its own the host's name for it.
pub fn title(contract: &Value) -> Option<String> {
    let own = contract["app"]["title"].as_str().filter(|t| !t.trim().is_empty() && !(empty(contract) && *t == EMPTY_TITLE));
    own.map(String::from).or_else(|| HOST_TITLE.with(|t| t.borrow().clone()))
}

/// The guide for an assistant building this app's first version (MCP `first_app_guide`).
pub fn guide(app: &App, actor: &Actor) -> String {
    if !empty(&app.contract) {
        return "This app is live already. Call describe_app to see what it holds. To change it, read the part you need with get_contract and send propose_change with `edits`.".into();
    }
    if actor.scope < Scope::Build {
        return next_step(actor).into();
    }
    if let Some(client) = actor.client.as_deref() {
        // The start page shows that the message arrived. One line per assistant is enough.
        if !started(&app.db, &actor.name).iter().any(|c| c == client) {
            crate::audit(&app.db, STARTED, client, "read the guide");
        }
    }
    let base = crate::uploadlink::base();
    let place = if base.is_empty() { String::new() } else { format!("Give them the address: {base}") };
    GUIDE.replace("{app}", title(&app.contract).as_deref().unwrap_or("the app")).replace(" {where}", &if place.is_empty() { place } else { format!(" {place}") })
}

/// Said to an assistant that asks about an app with nothing in it.
pub fn next_step(actor: &Actor) -> &'static str {
    if actor.scope >= Scope::Build {
        "This app is empty: nothing is built yet. Call first_app_guide and follow it. It says how to interview the person and send the first version."
    } else {
        "This app is empty, and this connection may only work with records. Ask the person to disconnect it, connect again and choose \"Build the app with me\"."
    }
}

/// Added to the answer when a first version was sent.
pub fn sent() -> String {
    let base = crate::uploadlink::base();
    let place = if base.is_empty() { "the app".into() } else { base };
    format!("The first version is waiting in the app and is not live. Tell the person to open {place} to check it and turn it on.")
}

fn started(db: &Connection, person: &str) -> Vec<String> {
    db.prepare("SELECT DISTINCT record_id FROM _audit WHERE entity = ?1 AND actor = ?2")
        .and_then(|mut s| s.query_map(params![STARTED, person], |r| r.get(0))?.collect())
        .unwrap_or_default()
}

/// `GET /api/v1/first-app`: how far the first version is, for the owner who is building it.
pub fn state(app: &App, actor: &Actor) -> Result<Value, ApiErr> {
    if !empty(&app.contract) {
        return Ok(json!({"empty": false}));
    }
    let begun = started(&app.db, &actor.name);
    let connections: Vec<Value> = crate::oauth::connections(&app.db, &actor.name)
        .map_err(crate::dberr)?
        .into_iter()
        .map(|(name, scope)| json!({"started": begun.contains(&name), "can_build": scope >= Scope::Build, "name": name}))
        .collect();
    let base = crate::uploadlink::base();
    Ok(json!({
        "empty": true,
        "title": title(&app.contract),
        "address": format!("{base}/mcp"),
        "public": public(&base),
        "connections": connections,
        "version": waiting(&app.db)?,
    }))
}

/// Whether claude.ai and chatgpt.com can reach this address: https, and a name or number the
/// internet knows. (Claude Code runs on the person's computer and needs neither.)
fn public(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else { return false };
    url.scheme() == "https" && match url.host() {
        Some(url::Host::Domain(d)) => d.contains('.') && !["local", "localhost", "internal", "lan", "test"].iter().any(|end| d.ends_with(&format!(".{end}"))),
        Some(url::Host::Ipv4(ip)) => !(ip.is_loopback() || ip.is_private() || ip.is_link_local()),
        Some(url::Host::Ipv6(ip)) => !(ip.is_loopback() || ip.is_unique_local()),
        None => false,
    }
}

/// The newest version waiting for the owner, in plain facts.
fn waiting(db: &Connection) -> Result<Value, ApiErr> {
    let id: Option<String> = db
        .query_row("SELECT id FROM _changes WHERE status = 'proposed' ORDER BY created_at DESC, id DESC LIMIT 1", [], |r| r.get(0))
        .optional()
        .map_err(crate::dberr)?;
    let Some(id) = id else { return Ok(Value::Null) };
    let change = changes::get(db, &id)?;
    let contract = change["contract"].as_str().and_then(|y| changes::parse_and_check(y).ok()).unwrap_or_default();
    Ok(json!({
        "id": id,
        "summary": change["summary"],
        "created_at": change["created_at"],
        "base_version": change["base_version"],
        "contents": contents(&contract),
    }))
}

/// The first version is chosen, or a ready-made app: what else was waiting to be the first version
/// is closed, so nobody is asked about it again. Changes to an empty app's settings stay.
pub(crate) fn close_others(db: &Connection, chosen: Option<&str>) -> Result<(), ApiErr> {
    let ids: Vec<String> = db
        .prepare("SELECT id FROM _changes WHERE status = 'proposed' AND id <> ?1")
        .and_then(|mut s| s.query_map(params![chosen.unwrap_or("")], |r| r.get(0))?.collect())
        .map_err(crate::dberr)?;
    for id in ids {
        let change = changes::get(db, &id)?;
        let first = change["contract"].as_str().and_then(|y| serde_yaml::from_str::<Value>(y).ok()).is_some_and(|c| !empty(&c));
        if first {
            changes::reject(db, &id, &crate::ctx().0, "The app was started from another first version.")?;
        }
    }
    Ok(())
}

/// What a contract holds, for someone who has never seen one: the records with their fields and
/// steps, what each kind of person may do, and the rules with the words they refuse in.
fn contents(contract: &Value) -> Value {
    let mut named = json!({"entities": contract["entities"]});
    crate::display::annotate(contract, &mut named);
    let entities = named["entities"].as_object().cloned().unwrap_or_default();
    let title_of = |v: &Value, name: &str| v["title"].as_str().unwrap_or(name).to_string();
    // as the menu lists them, then those opened from another record
    let known: Vec<String> = entities.keys().cloned().collect();
    let mut order = crate::display::menu_sequence(contract, &known);
    order.extend(known.into_iter().filter(|k| !order.contains(k)).collect::<Vec<_>>());

    let (mut records, mut rules) = (vec![], vec![]);
    for name in &order {
        let e = &entities[name];
        let record = title_of(e, name);
        let field = |f: &str| title_of(if e["fields"][f].is_object() { &e["fields"][f] } else { &e["computed"][f] }, f);
        let declared = |part: &str| e[part].as_object().into_iter().flatten().map(|(k, d)| (k.clone(), d.clone())).collect::<Vec<_>>();
        let step = e["lifecycle"]["field"].as_str();
        let fields: Vec<String> = ["fields", "computed"].iter().flat_map(|p| declared(p)).filter(|(k, _)| step != Some(k)).map(|(k, _)| field(&k)).collect();
        records.push(json!({"title": record, "fields": fields, "steps": e["lifecycle"]["states"].as_array().cloned().unwrap_or_default()}));
        rules.extend(e["invariants"].as_array().into_iter().flatten().filter_map(|r| r["message"].as_str()).map(|says| json!({"record": record, "says": says})));
        let alone = declared("fields").into_iter().filter(|(_, d)| d["unique"] == true).map(|(k, _)| vec![k]);
        rules.extend(alone.chain(crate::unique_keys(e)).map(|key| json!({"record": record, "once": key.iter().map(|f| field(f)).collect::<Vec<_>>()})));
    }

    let access = crate::access::summary(contract);
    let people: Vec<Value> = access["roles"].as_object().into_iter().flatten().map(|(role, d)| {
        let (mut changes, mut sees, mut hidden) = (vec![], vec![], vec![]);
        for name in &order {
            let mine = &d["entities"][name];
            let grant = |action: &str| mine[action].as_str().filter(|a| *a != "no" && !a.starts_with("no ("));
            let record = title_of(&entities[name], name);
            match (grant("create").or(grant("update")), grant("read")) {
                (None, None) => hidden.push(json!({"record": record})),
                (Some(g), _) => changes.push(json!({"record": record, "some": g.starts_with("only")})),
                (None, Some(g)) => sees.push(json!({"record": record, "some": g.starts_with("only")})),
            }
            let fields: Vec<String> = mine["hidden_fields"].as_array().into_iter().flatten().filter_map(Value::as_str)
                .map(|f| title_of(if entities[name]["fields"][f].is_object() { &entities[name]["fields"][f] } else { &entities[name]["computed"][f] }, f)).collect();
            if grant("read").is_some() && !fields.is_empty() {
                hidden.push(json!({"record": record, "fields": fields}));
            }
        }
        json!({"title": d["title"].as_str().map(String::from).unwrap_or_else(|| crate::display::humanise(role)), "changes": changes, "sees": sees, "hidden": hidden})
    }).collect();
    // the rest is named, so nobody turns on an automation or a sending address without knowing it is there
    let told = ["basewright", "app", "settings", "roles", "menu_groups", "entities"];
    let other: Vec<&String> = contract.as_object().into_iter().flatten().map(|(k, _)| k).filter(|k| !told.contains(&k.as_str())).collect();
    json!({"title": contract["app"]["title"], "records": records, "people": people, "rules": rules, "other": other})
}
