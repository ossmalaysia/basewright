//! Search across the app: `GET /api/v1/search?q=text` (MCP `search_records`)
//! finds records of every entity the person may read by their name (`label`)
//! and their `searchable` fields, for a go-to box or an AI agent that has a
//! name and not an entity.
//!
//! ```yaml
//! entities:
//!   Customer:
//!     fields:
//!       name: { type: text, required: true, searchable: true }
//!   ExchangeRate:
//!     search: false          # never in the search (default: in it when shown in the menu)
//!   QuotationLine:
//!     menu: false
//!     search: true           # in it although not in the menu
//! ```
//!
//! - Searched: an entity with `search: true`, or, without `search`, one shown
//!   in the menu; in either case only if it has a label or a `searchable`
//!   field. Its fields searched are those of its label and its `searchable`
//!   fields (excluding `ref`, `file` and `bool`). Search excludes hidden fields
//!   and, for external actors, fields with rule-dependent visibility.
//! - A match is a value containing the text, ignoring case. Records the
//!   person may not read are left out. Entities come in menu order; within
//!   one, records whose name starts with the text first, then the most
//!   recently changed.
//! - The cost is bounded: each entity is one query that reads at most `SCAN`
//!   rows, at most `per_entity` (default 5, at most 20)
//!   come back from each, `limit` (default 20, at most 50) in all, and once
//!   `BUDGET_MS` have passed no further entity is read. Any of these cutting
//!   the answer short sets `truncated: true`. For an external actor, searching
//!   an entity without a SQL read predicate also sets `truncated: true`.
//! - Each item is `{ entity, id, label, match: { field, value } }`: `label` is
//!   the record's name (`null` when it has none, or the person may not read
//!   a field it is made from) and `match` the field that matched and its value.
//! - `match=words` (for a site or wiki search box): the text is split into
//!   words (at most `MAX_WORDS`), and a record matches when every word is in
//!   one of its searched fields, in any order. Its Markdown text fields
//!   (`format: markdown`, the body of a page) are searched too. Records are ranked by `score`
//!   (a word in the name counts most, then how often the words appear), and
//!   `match.value` is a `SNIPPET`-character excerpt around the first word
//!   found in the body fields (the name when only it matched), with Markdown
//!   marks taken out. Each entity reads up to `WORDS_SCAN` rows.
use crate::auth::Actor;
use crate::wanted::Wanted;
use crate::{access, db, display, labels, pct, record, ApiErr, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Rows one entity's query reads at most (records the person may not read
/// are dropped after it, so it reads more than it returns).
pub const SCAN: usize = 100;
/// After this long no further entity is searched.
pub const BUDGET_MS: u64 = 400;
/// `match=words`: words used at most, rows read per entity, excerpt length.
pub const MAX_WORDS: usize = 8;
pub const WORDS_SCAN: usize = 300;
pub const SNIPPET: usize = 160;

/// The text with Markdown marks and runs of space taken out, for an excerpt.
fn plain(s: &str) -> String {
    let no_marks: String = s.chars().map(|c| if "#*_`>|[]".contains(c) { ' ' } else { c }).collect();
    no_marks.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// About `SNIPPET` characters of `text` around `word` (already lower case).
fn snippet(text: &str, word: &str) -> String {
    let p = plain(text);
    let lower = p.to_lowercase();
    let chars: Vec<char> = p.chars().collect();
    if chars.len() <= SNIPPET {
        return p;
    }
    // the hit as a character index (lower-casing can change byte lengths)
    let at = lower.find(word).map(|b| lower[..b].chars().count()).unwrap_or(0);
    let start = at.saturating_sub(SNIPPET / 3).min(chars.len() - SNIPPET);
    let mut start = start;
    // begin at a word
    if start > 0 {
        if let Some(sp) = chars[start..(start + 20).min(chars.len())].iter().position(|c| *c == ' ') {
            start += sp + 1;
        }
    }
    let end = (start + SNIPPET).min(chars.len());
    let mut out: String = chars[start..end].iter().collect();
    if end < chars.len() {
        if let Some(sp) = out.rfind(' ') {
            out.truncate(sp);
        }
        out.push('…');
    }
    if start > 0 {
        out.insert(0, '…');
    }
    out
}

/// A record's score for `match=words`, and its excerpt: (score, field, value),
/// or `None` when some word is in none of the fields.
fn rank(r: &Value, fields: &[String], label_fields: &[String], words: &[String]) -> Option<(u64, String, String)> {
    let texts: Vec<(String, String)> = fields.iter().filter_map(|f| r.get(f).and_then(text_of).map(|t| (f.clone(), t))).collect();
    let lowered: Vec<String> = texts.iter().map(|(_, t)| t.to_lowercase()).collect();
    let mut score = 0u64;
    for w in words {
        let mut found = false;
        for ((f, _), l) in texts.iter().zip(&lowered) {
            let n = l.matches(w.as_str()).count() as u64;
            if n == 0 {
                continue;
            }
            found = true;
            score += if label_fields.contains(f) { 20 + if l.starts_with(w.as_str()) { 10 } else { 0 } } else { 2 + n.min(8) };
        }
        if !found {
            return None;
        }
    }
    let body = texts.iter().zip(&lowered).find(|((f, _), l)| !label_fields.contains(f) && words.iter().any(|w| l.contains(w.as_str())));
    let ((field, text), lower) = body.or_else(|| texts.iter().zip(&lowered).find(|(_, l)| words.iter().any(|w| l.contains(w.as_str()))))?;
    let first = words.iter().find(|w| lower.contains(w.as_str())).cloned().unwrap_or_default();
    Some((score, field.clone(), snippet(text, &first)))
}

fn ftype<'a>(edef: &'a Value, f: &str) -> Option<&'a str> {
    edef.get("fields")?.get(f)?.get("type")?.as_str()
}

/// Is this entity in the search at all (before anyone's access)?
pub fn searched(edef: &Value) -> bool {
    match edef.get("search").and_then(|s| s.as_bool()) {
        Some(on) => on,
        None => display::menu_path(edef).is_some(),
    }
}

/// The fields searched for this person: the label's and the `searchable`
/// ones, minus what they may not read. Label fields first.
pub fn fields_for(contract: &Value, edef: &Value, actor: &Actor) -> Vec<String> {
    let hide = access::hidden(contract, edef, actor);
    let mut out: Vec<String> = vec![];
    let mut add = |f: &str| {
        let ok = matches!(ftype(edef, f), Some(t) if !matches!(t, "ref" | "file" | "bool"));
        if ok && !hide.contains(f) && !out.iter().any(|x| x == f) {
            out.push(f.to_string());
        }
    };
    if let Some(t) = labels::template(edef) {
        for f in labels::fields_of(&t) {
            add(&f);
        }
    }
    for (f, d) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
        if d.get("searchable").and_then(|s| s.as_bool()) == Some(true) {
            add(f);
        }
    }
    external_fields(contract, edef, actor, &mut out);
    out
}

fn external_fields(contract: &Value, edef: &Value, actor: &Actor, fields: &mut Vec<String>) {
    if actor.external.is_some() {
        let allowed = access::read_rule_fields(contract, edef, actor);
        // Matches count toward the scan cap before per-record field projection.
        let conditional = access::conditional_fields(contract, edef, actor);
        fields.retain(|f| allowed.contains(f.as_str()) && !conditional.contains(f));
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `GET /api/v1/search?q=&limit=&per_entity=&entity=` (entity repeatable: only those).
pub fn run(db: &Connection, contract: &Value, actor: &Actor, query: &str) -> Result<Value, ApiErr> {
    crate::audit_external(db, actor, "", None, "search")?;
    let mut q = String::new();
    let mut limit = 20usize;
    let mut per = 5usize;
    let mut only: BTreeSet<String> = BTreeSet::new();
    let mut words_mode = false;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = pct(v);
        let num = |name: &str| v.parse::<usize>().map_err(|_| (400, "bad_request", format!("{} must be a number", name), Some(name.to_string())));
        match pct(k).as_str() {
            "q" => q = v.trim().to_string(),
            "limit" => limit = num("limit")?.clamp(1, 50),
            "per_entity" => per = num("per_entity")?.clamp(1, 20),
            "entity" => {
                only.insert(v);
            }
            "match" => match v.as_str() {
                "words" => words_mode = true,
                "text" | "" => words_mode = false,
                _ => return Err((400, "bad_request", "match is `text` (the whole text, the default) or `words` (every word, any order, ranked)".to_string(), Some("match".to_string()))),
            },
            other => return Err((400, "unknown_filter", format!("search takes q, limit, per_entity, entity and match, not `{}`", other), Some(other.to_string()))),
        }
    }
    let needle = q.to_lowercase();
    let mut words: Vec<String> = vec![];
    // what the database looks for, from the text as it was typed
    let mut wanted: Vec<Wanted> = vec![];
    if words_mode {
        for w in q.split_whitespace() {
            let small = w.to_lowercase();
            if !words.contains(&small) && words.len() < MAX_WORDS {
                words.push(small);
                wanted.push(Wanted::new(w));
            }
        }
    } else {
        wanted.push(Wanted::new(&q));
    }
    if needle.is_empty() {
        return Ok(json!({"items": [], "truncated": false}));
    }
    let Some(ents) = contract.get("entities").and_then(|e| e.as_object()) else { return Ok(json!({"items": [], "truncated": false})) };
    for e in &only {
        if !ents.contains_key(e) {
            return Err((404, "unknown_entity", format!("unknown entity `{}`", e), Some("entity".to_string())));
        }
    }
    // menu order first, then any searched entity that is not in the menu
    let all: Vec<String> = ents.keys().cloned().collect();
    let mut order = display::menu_sequence(contract, &all);
    for n in &all {
        if !order.contains(n) {
            order.push(n.clone());
        }
    }
    let started = crate::unix_millis();
    let mut items: Vec<Value> = vec![];
    let mut truncated = false;
    for ent in order {
        let edef = &ents[&ent];
        if !(only.is_empty() && searched(edef) || only.contains(&ent)) || !access::may_ever(contract, edef, actor, "read") {
            continue;
        }
        let mut fields = fields_for(contract, edef, actor);
        if words_mode {
            // the body of a page or article: Markdown text fields too, without an index of their own
            let hide = access::hidden(contract, edef, actor);
            for (f, d) in edef.get("fields").and_then(|f| f.as_object()).into_iter().flatten() {
                if d.get("format").and_then(|v| v.as_str()) == Some("markdown") && !hide.contains(f) && !fields.contains(f) {
                    fields.push(f.clone());
                }
            }
            external_fields(contract, edef, actor, &mut fields);
        }
        if fields.is_empty() {
            continue;
        }
        if items.len() >= limit || crate::unix_millis().saturating_sub(started) > BUDGET_MS {
            truncated = true;
            break;
        }
        let grants = access::field_rules(contract, edef, actor, "read");
        let conditional = access::conditional_fields(contract, edef, actor);
        // A match on a hidden value must not consume the SQL scan budget.
        let scan_visible = actor.external.is_none() && fields.iter().any(|f| conditional.contains(f));
        let (access_predicate, mut binds) = match (actor.external.is_some() || scan_visible)
            .then(|| access::read_sql(db, contract, edef, actor))
        {
            Some(access::AccessSql::Pred(sql, params)) => (format!(" AND ({sql})"), params),
            Some(_) if actor.external.is_some() => {
                // A capped scan without a SQL read predicate can include unreadable rows.
                truncated = true;
                (String::new(), vec![])
            }
            _ => access::mailbox_read_sql(db, edef, actor)
                .map_or_else(|| (String::new(), vec![]), |(sql, binds)| (format!(" AND ({sql})"), binds)),
        };
        let mut ands: Vec<String> = vec![];
        for text in wanted.iter().filter(|_| !scan_visible) {
            let mark = binds.len() + 1;
            binds.push(db::ToParam::to_param(&text.term));
            let ors: Vec<String> = fields.iter().map(|f| text.sql(db, &db.data_field(f), mark)).collect();
            ands.push(format!("({})", ors.join(" OR ")));
        }
        let predicate = format!("({}){access_predicate}", if ands.is_empty() { "1 = 1".into() } else { ands.join(" AND ") });
        let scan = if words_mode { WORDS_SCAN } else { SCAN };
        let sql = format!("SELECT id, version, created_at, updated_at, data FROM \"{ent}\" WHERE {predicate} ORDER BY updated_at DESC LIMIT {scan}");
        let read = db.prepare(&sql).and_then(|mut st| {
            let rows = st.query_map(binds, |r| Ok(record(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))?;
            Ok(rows.flatten().collect::<Vec<Value>>())
        });
        let Ok(rows) = read else {
            // Without the database's own words: they can hold stored data.
            crate::log_diagnostic(&format!("the search could not read {ent}"));
            truncated = true;
            continue;
        };
        if rows.len() >= scan {
            truncated = true;
        }
        let label = labels::item_template(contract, edef, actor);
        let links = access::Links::new(db, contract);
        let rows = access::readable(&links, edef, actor, rows);
        if let Some(grants) = &grants { links.prefetch_field_rules(edef, grants, &rows); }
        let names = label.as_deref().map(|template| labels::item_names(db, contract, edef, actor, template, &rows));
        let rows = rows.into_iter().enumerate().map(|(i, mut row)| {
            if let Some(grants) = &grants { grants.project(&links, edef, actor, &mut row); }
            let name = names.as_ref().and_then(|names| names[i].clone());
            (row, name)
        });
        if words_mode {
            let label_fields: Vec<String> = labels::template(edef).map(|t| labels::fields_of(&t).into_iter().collect()).unwrap_or_default();
            let mut ranked: Vec<(u64, Value)> = vec![];
            for (r, name) in rows {
                let Some((score, field, value)) = rank(&r, &fields, &label_fields, &words) else { continue };
                ranked.push((score, json!({"entity": ent, "id": r["id"], "label": name, "score": score, "match": {"field": field, "value": value}})));
            }
            // best first; the query's order (most recently changed) between equals
            ranked.sort_by(|a, b| b.0.cmp(&a.0));
            if ranked.len() > per {
                truncated = true;
            }
            for (_, it) in ranked.into_iter().take(per) {
                if items.len() >= limit {
                    truncated = true;
                    break;
                }
                items.push(it);
            }
            continue;
        }
        let mut found: Vec<(bool, Value)> = vec![];
        for (r, name) in rows {
            let Some((field, value)) = fields.iter().find_map(|f| r.get(f).and_then(text_of).filter(|s| s.to_lowercase().contains(&needle)).map(|s| (f.clone(), s))) else { continue };
            let starts = name.as_deref().unwrap_or(&value).to_lowercase().starts_with(&needle);
            let value: String = if value.chars().count() > 120 { value.chars().take(120).collect::<String>() + "…" } else { value };
            found.push((starts, json!({"entity": ent, "id": r["id"], "label": name, "match": {"field": field, "value": value}})));
        }
        // names that start with the text first; the query's order (most recently changed) otherwise
        found.sort_by_key(|(starts, _)| !*starts);
        if found.len() > per {
            truncated = true;
        }
        for (_, it) in found.into_iter().take(per) {
            if items.len() >= limit {
                truncated = true;
                break;
            }
            items.push(it);
        }
    }
    Ok(json!({"items": items, "truncated": truncated}))
}
