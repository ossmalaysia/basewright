//! The guided start of an app that has nothing in it yet (docs/first-app.md): an owner connects
//! Claude or ChatGPT, sends it one message, answers its questions, then checks and approves the
//! first version. The screen's start page asks `GET /api/v1/first-app` how far that is, and the
//! assistant reads its short guide with the MCP tool `first_app_guide`.
use crate::auth::{Actor, Scope};
use crate::db::Db as Connection;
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
    let name = title(&app.contract);
    let name = name.as_deref().unwrap_or("the app");
    let mut text = GUIDE.replace("{app}", name).replace(" {where}", &if place.is_empty() { place } else { format!(" {place}") });
    // an app started empty can already have roles, colours or labels of its owner's
    if let Some(now) = changes::current_yaml(&app.db).filter(|_| !app.contract.is_null()) {
        text += &format!("\n## What the app already has\n\nPut all of this in your text too. What you leave out is taken away. Only `app.name` and `app.title` are yours to replace: call it {name} unless the person wants another name.\n\n```yaml\n{}\n```\n", now.trim_end());
    }
    text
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
        "version": waiting(&app.db, actor)?,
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

/// The newest version waiting for the owner, in plain facts. A change to an empty app's settings is
/// not a first version: it stays on the Changes page.
fn waiting(db: &Connection, actor: &Actor) -> Result<Value, ApiErr> {
    let sent: Vec<(String, String)> = db
        .prepare("SELECT id, yaml FROM _changes WHERE status = 'proposed' ORDER BY created_at DESC, id DESC")
        .and_then(|mut s| s.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .map_err(crate::dberr)?;
    let Some((id, contract)) = sent.into_iter().find_map(|(id, yaml)| Some((id, serde_yaml::from_str::<Value>(&yaml).ok().filter(|c| !empty(c))?))) else {
        return Ok(Value::Null);
    };
    let change = changes::get(db, &id)?;
    let contract = change["contract"].as_str().and_then(|y| changes::parse_and_check(y).ok()).unwrap_or(contract);
    // only an app started empty has something to lose
    let gone: Vec<&str> = change["report"]["changes"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).filter(|t| t.starts_with("Remove ")).collect();
    Ok(json!({
        "id": id,
        "summary": change["summary"],
        "created_at": change["created_at"],
        "created_by": change["created_by"],
        "mine": change["created_by"] == actor.name.as_str(),
        "base_version": change["base_version"],
        "contents": contents(&contract),
        "removes": gone,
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

/// The parts of a record this summary tells about. Any other part is named, not explained.
const TOLD: &[&str] = &[
    "title", "label", "description", "menu", "fields", "computed", "invariants", "unique", "no_overlap", "lifecycle", "access",
    "card", "history", "index", "list", "order", "page_size", "preview", "related", "search", "sections", "sort", "create_from",
];

/// What a contract holds, for someone who has never seen one: the records with their fields and
/// steps, what each kind of person may do, and the rules with the words they refuse in.
/// The owner decides on this, so what it can't tell in plain words it names (`other`).
fn contents(contract: &Value) -> Value {
    let mut named = json!({"entities": contract["entities"]});
    crate::display::annotate(contract, &mut named);
    let entities = named["entities"].as_object().cloned().unwrap_or_default();
    let title_of = |v: &Value, name: &str| v["title"].as_str().unwrap_or(name).to_string();
    let field_of = |e: &Value, f: &str| title_of(if e["fields"][f].is_object() { &e["fields"][f] } else { &e["computed"][f] }, f);
    let role_of = |role: &str| contract["roles"][role]["title"].as_str().map(String::from).unwrap_or_else(|| crate::display::humanise(role));
    let list = |v: &Value| -> Vec<Value> { v.as_array().cloned().unwrap_or_default() };
    let texts = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect() };
    // as the menu lists them, then those opened from another record
    let known: Vec<String> = entities.keys().cloned().collect();
    let mut order = crate::display::menu_sequence(contract, &known);
    order.extend(known.into_iter().filter(|k| !order.contains(k)).collect::<Vec<_>>());

    let told = ["basewright", "keelson", "app", "settings", "roles", "menu_groups", "entities"];
    let mut other: Vec<Value> = contract.as_object().into_iter().flatten().filter(|(k, _)| !told.contains(&k.as_str())).map(|(k, _)| json!({"part": k})).collect();
    let (mut records, mut rules, mut public) = (vec![], vec![], vec![]);
    for name in &order {
        let e = &entities[name];
        let record = title_of(e, name);
        let declared = |part: &str| e[part].as_object().into_iter().flatten().map(|(k, d)| (k.clone(), d.clone())).collect::<Vec<_>>();
        let step = e["lifecycle"]["field"].as_str();
        let fields: Vec<String> = ["fields", "computed"].iter().flat_map(|p| declared(p)).filter(|(k, _)| step != Some(k)).map(|(k, _)| field_of(e, &k)).collect();
        records.push(json!({"title": record, "fields": fields, "steps": list(&e["lifecycle"]["states"])}));

        rules.extend(list(&e["invariants"]).iter().filter_map(|r| r["message"].as_str().or(r["expr"].as_str())).map(|says| json!({"record": record, "says": says})));
        let alone = declared("fields").into_iter().filter(|(_, d)| d["unique"] == true).map(|(k, _)| vec![k]);
        rules.extend(alone.chain(crate::unique_keys(e)).map(|key| json!({"record": record, "once": key.iter().map(|f| field_of(e, f)).collect::<Vec<_>>()})));
        rules.extend(list(&contract["entities"][name]["no_overlap"]).iter().map(|r| match r["message"].as_str() {
            Some(says) => json!({"record": record, "says": says}),
            None => json!({"record": record, "apart": texts(&r["group_by"]).iter().map(|f| field_of(e, f)).collect::<Vec<_>>()}),
        }));
        for t in list(&e["lifecycle"]["transitions"]) {
            let step = t["title"].as_str().map(String::from).unwrap_or_else(|| crate::display::humanise(t["name"].as_str().or(t["to"].as_str()).unwrap_or_default()));
            if t["roles"].is_array() {
                rules.push(json!({"record": record, "step": step, "only": texts(&t["roles"]).iter().map(|r| role_of(r)).collect::<Vec<_>>()}));
            }
            if let Some(says) = t["message"].as_str().or(t["guard"].as_str()) {
                rules.push(json!({"record": record, "step": step, "says": says}));
            }
            other.extend(["approval", "creates", "suspend_user"].iter().filter(|k| !t[**k].is_null()).map(|k| json!({"record": record, "part": k})));
        }
        public.extend(declared("fields").iter().filter(|(_, d)| !d["public"].is_null() && d["public"] != false).map(|(k, _)| json!({"record": record, "field": field_of(e, k)})));
        other.extend(contract["entities"][name].as_object().into_iter().flatten().filter(|(k, _)| !TOLD.contains(&k.as_str())).map(|(k, _)| json!({"record": record, "part": k})));
    }

    // a record without access rules is open to everyone who signs in, whatever their role
    let open: Vec<&String> = order.iter().filter(|name| contract["entities"][name.as_str()]["access"].is_null()).collect();
    let access = crate::access::summary(contract);
    let people: Vec<Value> = access["roles"].as_object().into_iter().flatten().map(|(role, d)| {
        let may = |action: &str| -> Vec<Value> {
            order.iter().filter(|name| !open.contains(name)).filter_map(|name| {
                let mine = &d["entities"][name];
                let grant = mine[action].as_str().filter(|a| *a != "no" && !a.starts_with("no ("))?;
                let mut one = json!({"record": title_of(&entities[name], name), "some": !grant.starts_with("yes")});
                let fixed: Vec<String> = texts(&mine["read_only_fields"]).iter().map(|f| field_of(&entities[name], f)).collect();
                if ["create", "update"].contains(&action) && !fixed.is_empty() {
                    one["except"] = json!(fixed);
                }
                Some(one)
            }).collect()
        };
        let hidden: Vec<Value> = order.iter().filter_map(|name| {
            let mine = &d["entities"][name];
            let record = title_of(&entities[name], name);
            if mine["read"].as_str().is_none_or(|a| a == "no") {
                return Some(json!({"record": record}));
            }
            let fields: Vec<String> = texts(&mine["hidden_fields"]).iter().map(|f| field_of(&entities[name], f)).collect();
            (!fields.is_empty()).then(|| json!({"record": record, "fields": fields}))
        }).collect();
        json!({"title": role_of(role), "sees": may("read"), "adds": may("create"), "changes": may("update"), "deletes": may("delete"), "hidden": hidden})
    }).collect();
    let open: Vec<String> = open.iter().map(|name| title_of(&entities[name.as_str()], name)).collect();
    json!({"title": contract["app"]["title"], "records": records, "people": people, "open": open, "public": public, "rules": rules, "other": other})
}
