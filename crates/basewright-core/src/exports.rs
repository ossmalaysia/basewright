//! Named exports. A definition can narrow a list, never extend a caller's visibility.
mod xlsx;
use crate::*;
use serde::Deserialize;
use std::collections::BTreeMap;

const BYTE_LIMIT: usize = 16 * 1024 * 1024;
const MAX_COLUMNS: usize = 128;
const AUTO_THRESHOLD: usize = 500;
const BATCH_SIZE: usize = 500;

fn default_execution() -> String { "auto".into() }
fn default_placement() -> Vec<String> { vec!["entity_list".into(), "downloads".into()] }
fn default_retention() -> String { "7d".into() }
fn default_notify() -> bool { true }

fn retention_ms(text: &str) -> Option<i64> {
    let (digits, hours) = text.strip_suffix('h').map(|n| (n, 1))
        .or_else(|| text.strip_suffix('d').map(|n| (n, 24)))?;
    if !digits.bytes().all(|ch| ch.is_ascii_digit()) { return None; }
    let total = digits.parse::<i64>().ok()?.checked_mul(hours)?;
    (1..=720).contains(&total).then(|| total * 3_600_000)
}

/// Only the server chooses the execution mode and lifecycle of a generated file.
#[derive(Debug)]
pub struct Plan {
    pub title: String,
    pub execution: String,
    pub background: bool,
    pub retention_ms: i64,
    pub notify: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    title: Option<String>,
    entity: String,
    format: String,
    filename: Option<String>,
    roles: Option<Vec<String>>,
    #[serde(rename = "where")]
    condition: Option<String>,
    #[serde(default)]
    filters: Vec<String>,
    columns: Vec<Column>,
    header: Option<bool>,
    sort: Option<String>,
    #[serde(default = "default_execution")]
    execution: String,
    #[serde(default = "default_placement")]
    placement: Vec<String>,
    #[serde(default = "default_retention")]
    retention: String,
    #[serde(default = "default_notify")]
    notify: bool,
    // Schedule validation runs separately on the raw map, including explicit nulls.
    schedule: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Column {
    field: String,
    label: Option<String>,
    width: Option<usize>,
    align: Option<String>,
    pad: Option<String>,
    #[serde(default)]
    required: bool,
}

impl Column {
    fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.field)
    }
    fn path(&self) -> (&str, Option<&str>) {
        self.field.split_once('.').map_or((&self.field, None), |(base, target)| (base, Some(target)))
    }
}

fn scalar(entity: &Value, key: &str) -> bool {
    declared(entity, key) && entity["fields"][key]["type"] != "file"
}

fn validate(c: &Value, name: &str, v: &Value) -> Result<Definition, String> {
    if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase) || name.len() > 100 ||
        !name.bytes().all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == b'_') {
        return Err("use a name of at most 100 characters matching [a-z][a-z0-9_]*".into());
    }
    let d: Definition = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    let e = c["entities"].get(&d.entity).ok_or("entity must name an entity")?;
    if !matches!(d.execution.as_str(), "auto" | "immediate" | "background") {
        return Err("execution must be auto, immediate or background".into());
    }
    if d.placement.is_empty() || d.placement.iter().any(|p| !matches!(p.as_str(), "entity_list" | "downloads"))
        || d.placement.iter().collect::<BTreeSet<_>>().len() != d.placement.len() {
        return Err("placement must contain entity_list, downloads or both without duplicates".into());
    }
    if retention_ms(&d.retention).is_none() {
        return Err("retention must be whole hours or days from 1h through 30d".into());
    }
    let ext = match d.format.as_str() {
        "fixed" => "txt",
        "csv" | "tsv" | "json" | "xml" | "xlsx" => &d.format,
        _ => return Err("format must be csv, tsv, fixed, json, xml or xlsx".into()),
    };
    if let Some(file) = &d.filename {
        if file.len() > 128 || !file.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            || !file.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || !file.ends_with(&format!(".{ext}")) {
            return Err(format!("filename must be a simple filename ending in .{ext}"));
        }
    }
    if d.title.as_ref().is_some_and(|t| t.trim().is_empty()) {
        return Err("title must have visible text".into());
    }
    if d.header.is_some() && !matches!(d.format.as_str(), "csv" | "tsv" | "xlsx") {
        return Err("header applies only to csv, tsv and xlsx".into());
    }
    if v.get("roles").is_some() && d.roles.as_ref().is_none_or(|roles|
        roles.is_empty() || roles.iter().any(|r| c["roles"].get(r).is_none())) {
        return Err("roles must be a nonempty list of declared roles".into());
    }
    if let Some(src) = &d.condition {
        let expr = basewright_expr::parse(src).map_err(|err| format!("where: {err}"))?;
        for p in basewright_expr::paths(&expr) {
            if p.len() != 1 || !scalar(e, &p[0]) {
                return Err(format!("where: {} must be an own non-file field", p.join(".")));
            }
        }
    } else if v.get("where").is_some() {
        return Err("where must be a boolean expression".into());
    }
    if let Some(sort) = &d.sort {
        if !scalar(e, sort.strip_prefix('-').unwrap_or(sort)) {
            return Err("sort must be an own non-file field optionally prefixed with -".into());
        }
    }
    for f in &d.filters {
        if !scalar(e, f) || matches!(f.as_str(), "q" | "sort" | "fields" | "labels" | "quick_total" | "limit" | "offset") {
            return Err(format!("filters: {f} must name an own non-file field that isn't a query option"));
        }
    }
    if !(1..=MAX_COLUMNS).contains(&d.columns.len()) {
        return Err(format!("expected 1 to {MAX_COLUMNS} columns"));
    }
    let mut labels = BTreeSet::new();
    for col in &d.columns {
        let (source, field) = col.path();
        if !scalar(e, source) {
            return Err(format!("{} must name a non-file field", col.field));
        }
        if let Some(field) = field {
            let linked = lookups::ref_target(e, source).and_then(|ent| c["entities"].get(ent));
            if !linked.is_some_and(|t| t["fields"].get(field).is_some() && scalar(t, field)) {
                return Err(format!("{} must link once to a stored non-file field", col.field));
            }
        }
        if col.label().trim().is_empty() || col.label().chars().any(char::is_control) || !labels.insert(col.label()) {
            return Err("column labels must be unique, nonempty and free of control characters".into());
        }
        if d.format == "fixed" {
            if !matches!(col.width, Some(1..=4096)) || !matches!(col.align.as_deref(), None | Some("left" | "right"))
                || !matches!(col.pad.as_deref(), None | Some(" " | "0")) {
                return Err("fixed columns require width 1..4096, optional align left or right and pad ' ' or '0'".into());
            }
        } else if col.width.is_some() || col.align.is_some() || col.pad.is_some() {
            return Err("width, align and pad are for fixed columns only".into());
        }
    }
    Ok(d)
}

pub fn check(c: &Value) -> Vec<String> {
    let Some(values) = c.get("exports") else { return vec![] };
    let Some(values) = values.as_object() else { return vec!["exports must be a map".into()] };
    let mut errors = Vec::new();
    for (name, v) in values {
        if let Err(err) = validate(c, name, v) { errors.push(format!("exports.{name}: {err}")); }
        if v.get("schedule").is_some() { errors.extend(crate::export_schedule::check(name, v)); }
    }
    errors
}

fn permitted(c: &Value, actor: &Actor, name: &str) -> Option<Definition> {
    let d = validate(c, name, c["exports"].get(name)?).ok()?;
    let e = &c["entities"][&d.entity];
    let roles = access::actor_roles(c, actor);
    if (!actor.all_data && d.roles.as_ref().is_some_and(|rs| !rs.iter().any(|r| roles.contains(r))))
        || !access::may_ever(c, e, actor, "read") {
        return None;
    }
    let hidden = access::possible_hidden(c, e, actor);
    let query_hidden = access::discovery_hidden(c, e, actor);
    if d.filters.iter().any(|f| query_hidden.contains(f))
        || d.sort.as_deref().is_some_and(|s| query_hidden.contains(s.strip_prefix('-').unwrap_or(s)))
        || d.condition.as_deref().is_some_and(|s| access::expr_reveals(s, &query_hidden)) {
        return None;
    }
    for col in &d.columns {
        let (source, field) = col.path();
        if hidden.contains(source) { return None; }
        if let Some(field) = field {
            let target = &c["entities"][lookups::ref_target(e, source)?];
            if !access::may_ever(c, target, actor, "read") || access::hidden(c, target, actor).contains(field) {
                return None;
            }
        }
    }
    Some(d)
}

pub fn allowed(c: &Value, actor: &Actor, name: &str) -> bool {
    permitted(c, actor, name).is_some()
}

fn row_rules(entity: &Value) -> bool {
    entity["access"].as_array().is_some_and(|rules| rules.iter().any(|rule| rule.get("where").is_some()))
}

/// Stored exports that depend on row rules need an additional content check
/// on retrieval. A missing or inaccessible definition must never skip that check.
pub fn scoped(c: &Value, actor: &Actor, name: &str) -> bool {
    if actor.all_data { return false; }
    let Some(d) = permitted(c, actor, name) else { return true };
    let entity = &c["entities"][&d.entity];
    if row_rules(entity) { return true; }
    let mut fields: BTreeSet<_> = d.filters.iter().cloned().collect();
    for col in &d.columns {
        let (source, target) = col.path();
        fields.insert(source.to_owned());
        if target.is_some() && lookups::ref_target(entity, source).is_none_or(|t| row_rules(&c["entities"][t])) {
            return true;
        }
    }
    if let Some(s) = d.sort.as_deref() { fields.insert(s.trim_start_matches('-').to_owned()); }
    if let Some(src) = &d.condition {
        let Ok(expr) = basewright_expr::parse(src) else { return true };
        fields.extend(basewright_expr::paths(&expr).into_iter().map(|p| p[0].clone()));
    }
    let (computed, reads_links) = listing::computed_closure(entity, &fields);
    // A lookup or rollup may depend on further linked expressions. Conservatively
    // recheck these whenever the workspace has conditional record access.
    (reads_links || computed.iter().any(|key| entity["computed"][key].get("rollup").is_some()))
        && c["entities"].as_object().is_some_and(|entities| entities.values().any(row_rules))
}

pub fn list(c: &Value, actor: &Actor) -> Vec<Value> {
    c["exports"].as_object().into_iter().flatten().filter_map(|(name, _)| {
        let d = permitted(c, actor, name)?;
        let mut item = json!({"name":name, "title":d.title.as_deref().unwrap_or(name), "entity":d.entity,
            "format":d.format, "filters":d.filters, "execution":d.execution, "placement":d.placement,
            "retention":d.retention, "notify":d.notify});
        if actor.all_data && actor.scope == Scope::Owner {
            if let Some(schedule) = d.schedule { item["schedule"] = schedule; }
        }
        Some(item)
    }).collect()
}

pub fn filter_contract(c: &Value, actor: &Actor, out: &mut Value) {
    if out.get("exports").is_some() {
        out["exports"] = Value::Object(list(c, actor).into_iter().map(|mut item| {
            let name = item["name"].as_str().unwrap().to_owned();
            item.as_object_mut().unwrap().remove("name");
            (name, item)
        }).collect());
    }
}

fn invalid(message: impl Into<String>) -> ApiErr {
    (422, "invalid_export", message.into(), None)
}

fn request(c: &Value, actor: &Actor, name: &str, args: &Map<String, Value>) -> Result<(Definition, String), ApiErr> {
    let d = permitted(c, actor, name).ok_or((404, "not_found", "no such export".into(), None))?;
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (k, val) in args {
        if !d.filters.contains(k) || !(val.is_string() || val.is_boolean() || val.is_number()) {
            return Err((400, "bad_filter", "use declared filters with scalar values".into(), Some(k.clone())));
        }
        query.append_pair(k, &val.as_str().map(String::from).unwrap_or_else(|| val.to_string()));
    }
    Ok((d, query.finish()))
}

fn source_total(page: &Value) -> Result<usize, ApiErr> {
    let total = page["total"].as_u64().ok_or_else(|| invalid("missing record count"))? as usize;
    let cap = views::record_cap();
    if total > cap {
        return Err((422, "too_many_records", format!("more than {cap} records, narrow the export with filters"), None));
    }
    Ok(total)
}

/// Count only caller-visible source rows after exact filters. Evaluating the optional
/// condition and rendering columns belongs to generation, never to this estimate.
pub fn plan(db: &Connection, c: &Value, actor: &Actor, name: &str, args: &Map<String, Value>) -> Result<Plan, ApiErr> {
    let (d, filters) = request(c, actor, name, args)?;
    let background = match d.execution.as_str() {
        "background" => true,
        "immediate" => false,
        _ => {
            let query = format!("{filters}&fields=id&sort=id&limit=1");
            let page = listing::list(db, c, actor, &d.entity, &c["entities"][&d.entity], &query)?;
            source_total(&page)? > AUTO_THRESHOLD
        }
    };
    Ok(Plan {
        title: d.title.unwrap_or_else(|| name.to_owned()),
        execution: d.execution,
        background,
        retention_ms: retention_ms(&d.retention).ok_or_else(|| invalid("invalid retention"))?,
        notify: d.notify,
    })
}

/// An immediate download must have an audit entry before the bytes leave the server.
pub fn run(db: &Connection, c: &Value, actor: &Actor, name: &str, args: &Map<String, Value>) -> Result<Value, ApiErr> {
    let file = generate(db, c, actor, name, args)?;
    let format = c["exports"][name]["format"].as_str().unwrap_or_default();
    let digest = file["sha256"].as_str().unwrap_or_default();
    audit_checked(db, "_export", name, &format!("export {format} {} rows sha256 {digest}", file["rows"]))?;
    Ok(file)
}

/// Recheck the definition, filters and access at execution. The worker audits
/// its completed job separately, including when the file is retrieved.
pub fn generate(db: &Connection, c: &Value, actor: &Actor, name: &str, args: &Map<String, Value>) -> Result<Value, ApiErr> {
    let (d, filters) = request(c, actor, name, args)?;
    let e = &c["entities"][&d.entity];
    let mut query = url::form_urlencoded::Serializer::new(filters);
    query.append_pair("sort", d.sort.as_deref().unwrap_or("id"));
    let condition = d.condition.as_deref().map(basewright_expr::parse).transpose()
        .map_err(|_| invalid("invalid where expression"))?;
    let condition_fields: Vec<_> = condition.as_ref().map(basewright_expr::paths).unwrap_or_default()
        .into_iter().filter(|path| access::path_has_field_grants(c, e, actor, path)).collect();
    let mut fields = BTreeSet::from(["id".to_owned()]);
    fields.extend(d.columns.iter().map(|col| col.path().0.to_owned()));
    if let Some(expr) = &condition {
        fields.extend(basewright_expr::paths(expr).into_iter().map(|p| p[0].clone()));
    }
    query.append_pair("fields", &fields.into_iter().collect::<Vec<_>>().join(","));
    // For a custom sort, computed filter or row policy, listing may need a full
    // reference scan for every page. Read the projection once in those cases.
    let page_size = if matches!(d.sort.as_deref(), None | Some("id" | "-id"))
        && matches!(access::read_sql(db, c, e, actor), access::AccessSql::All)
        && args.iter().all(|(key, value)| e["computed"].get(key).is_none()
            && value.as_str().is_some_and(|s| listing::classify_filter(s) != listing::FilterClass::Rust)) {
        BATCH_SIZE
    } else {
        views::record_cap()
    };
    query.append_pair("limit", &page_size.to_string());
    let query = query.finish();
    let (content, count) = db.read_snapshot(|| {
        let mut offset = 0;
        let mut expected = None;
        let mut count = 0;
        let mut out = start_content(&d)?;
        loop {
            let mut page = listing::list(db, c, actor, &d.entity, e, &format!("{query}&offset={offset}"))?;
            let total = source_total(&page)?;
            let Value::Array(items) = page["items"].take() else { return Err(invalid("could not read the source")) };
            if expected.is_some_and(|n| n != total) || items.len() != page_size.min(total.saturating_sub(offset)) {
                return Err(invalid("incomplete source list"));
            }
            expected = Some(total);
            offset += items.len();
            // Limit the number of rows and linked records retained during rendering.
            let mut source = items.into_iter();
            while source.len() > 0 {
                let batch: Vec<_> = source.by_ref().take(BATCH_SIZE).collect();
                let access_links = access::Links::new(db, c);
                access_links.prefetch_projection(&d.entity, &batch, &condition_fields);
                let mut rows = Vec::new();
                for row in batch {
                    if let Some(expr) = &condition {
                        if condition_fields.iter().any(|path|
                            !access::projected_path_visible(&access_links, &d.entity, e, actor, &row, path)) {
                            continue;
                        }
                        match basewright_expr::eval(expr, &basewright_engine::bindings(e, &row)) {
                            Ok(Value::Bool(true)) => (),
                            Ok(Value::Bool(false)) => continue,
                            _ => return Err(invalid("where must evaluate to true or false")),
                        }
                    }
                    rows.push(row);
                }
                let links = resolve_links(db, c, actor, &d, &rows)?;
                append_rows(&mut out, &d, &rows, &links, count)?;
                count += rows.len();
            }
            if offset == total { break; }
        }
        Ok((finish_content(&d, out)?, count))
    }).map_err(dberr)??;
    let (mime, suffix) = match d.format.as_str() {
        "csv" => ("text/csv", "csv"),
        "tsv" => ("text/tab-separated-values", "tsv"),
        "json" => ("application/json", "json"),
        "xml" => ("application/xml", "xml"),
        "xlsx" => ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx"),
        _ => ("text/plain", "txt"),
    };
    let filename = d.filename.unwrap_or_else(|| format!("{name}.{suffix}"));
    let checksum = |data: &[u8]| auth::hex(&<sha2::Sha256 as sha2::Digest>::digest(data));
    let (content, encoding, digest) = if d.format == "xlsx" {
        let bytes = xlsx::workbook(&content);
        drop(content);
        if bytes.len() > BYTE_LIMIT { return Err(invalid("export exceeds 16 MiB")); }
        (assets::base64(&bytes), "base64", checksum(&bytes))
    } else {
        let digest = checksum(content.as_bytes());
        (content, "utf-8", digest)
    };
    let mut file = json!({"filename":filename, "mime":mime, "encoding":encoding, "rows":count, "sha256":digest});
    file["content"] = Value::String(content);
    Ok(file)
}

type LinkedRows<'a> = BTreeMap<&'a str, HashMap<String, Value>>;

fn resolve_links<'a>(db: &Connection, c: &Value, actor: &Actor, d: &'a Definition, rows: &[Value]) -> Result<LinkedRows<'a>, ApiErr> {
    let mut links = BTreeMap::new();
    let mut fields = BTreeMap::<_, BTreeSet<_>>::new();
    for col in &d.columns {
        if let (source, Some(field)) = col.path() {
            fields.entry(source).or_default().insert(field);
        }
    }
    let access_links = access::Links::new(db, c);
    for (source, wanted) in fields {
        let ent = lookups::ref_target(&c["entities"][&d.entity], source).ok_or_else(|| invalid("unknown link"))?;
        let ids: Vec<_> = rows.iter().filter_map(|r| r[source].as_str()).filter(|s| !s.is_empty())
            .map(String::from).collect::<BTreeSet<_>>().into_iter().collect();
        let def = &c["entities"][ent];
        let mut values = HashMap::new();
        for chunk in ids.chunks(100) {
            let found = access::read_ids(db, ent, chunk).map_err(dberr)?;
            for mut r in access::readable(&access_links, &c["entities"][ent], actor, found) {
                if actor.external.is_none() {
                    let hidden = access::record_hidden(&access_links, def, actor, &r);
                    access::strip(&mut r, &hidden);
                }
                if let Some(id) = r["id"].as_str().map(String::from) {
                    if let Some(obj) = r.as_object_mut() { obj.retain(|k, _| wanted.contains(k.as_str())); }
                    values.insert(id, r);
                }
            }
        }
        links.insert(source, values);
    }
    Ok(links)
}

// Quote all fields and force formula-like text into a literal spreadsheet cell.
// Actual JSON numbers remain numeric, including negative numbers.
fn delimited(out: &mut String, text: &str, is_text: bool) {
    out.push('"');
    let trimmed = text.trim_start_matches(|ch: char| ch.is_whitespace() || ch.is_control() || ch == '\u{feff}');
    if is_text && (text.starts_with(['\t','\r','\n']) || trimmed.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])) {
        out.push('\'');
    }
    for ch in text.chars() {
        if ch == '"' { out.push('"'); }
        out.push(ch);
    }
    out.push('"');
}

fn xml(out: &mut String, text: &str) -> Result<(), ApiErr> {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\t' | '\n' => out.push(ch),
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => return Err(invalid("invalid XML character")),
            _ => out.push(ch),
        }
    }
    Ok(())
}

fn fixed(out: &mut String, text: &str, col: &Column) -> Result<(), ApiErr> {
    // Width is measured in bytes. A partial UTF-8 sequence must never reach a recipient.
    let width = col.width.unwrap();
    if text.len() > width || text.chars().any(char::is_control) {
        return Err(invalid(format!("{} contains a control character or exceeds {width} bytes", col.field)));
    }
    let padding = width - text.len();
    let pad = if col.pad.as_deref() == Some("0") { '0' } else { ' ' };
    let right = col.align.as_deref() == Some("right");
    if right { out.extend(std::iter::repeat_n(pad, padding)); }
    out.push_str(text);
    if !right { out.extend(std::iter::repeat_n(pad, padding)); }
    Ok(())
}

fn start_content(d: &Definition) -> Result<String, ApiErr> {
    let mut out = String::new();
    let fmt = d.format.as_str();
    let sep = if fmt == "tsv" { '\t' } else { ',' };
    match fmt {
        "csv" | "tsv" if d.header.unwrap_or(true) => {
            for (idx, col) in d.columns.iter().enumerate() {
                if idx > 0 { out.push(sep); }
                delimited(&mut out, col.label(), true);
            }
            out.push_str("\r\n");
        }
        "xlsx" => {
            out.push_str(xlsx::START);
            if d.header.unwrap_or(true) {
                out.push_str("<row>");
                for col in &d.columns { xlsx::text(&mut out, col.label())?; }
                out.push_str("</row>");
            }
        }
        "json" => out.push('['),
        "xml" => out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<records>"),
        _ => (),
    }
    Ok(out)
}

fn append_rows(out: &mut String, d: &Definition, rows: &[Value], links: &LinkedRows<'_>, written: usize) -> Result<(), ApiErr> {
    let fmt = d.format.as_str();
    let sep = if fmt == "tsv" { '\t' } else { ',' };
    for (idx, row) in rows.iter().enumerate() {
        let i = written + idx;
        match fmt {
            "json" => { if i > 0 { out.push(','); } out.push('{'); }
            "xlsx" => out.push_str("<row>"),
            "xml" => out.push_str("<record>"),
            _ => (),
        }
        for (idx, col) in d.columns.iter().enumerate() {
            let (source, field) = col.path();
            let v = match field {
                Some(f) => row[source].as_str().and_then(|id| links[source].get(id))
                    .and_then(|r| r.get(f)).unwrap_or(&Value::Null),
                None => &row[source],
            };
            if col.required && (v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty())) {
                return Err(invalid(format!("row {} needs a readable value for {}", i + 1, col.field)));
            }
            let scalar;
            let text = match v {
                Value::String(s) => s.as_str(),
                Value::Null => "",
                Value::Bool(_) | Value::Number(_) => { scalar = v.to_string(); &scalar }
                _ => return Err(invalid("columns must produce scalar values")),
            };
            match fmt {
                "csv" | "tsv" => {
                    if idx > 0 { out.push(sep); }
                    delimited(out, text, v.is_string());
                }
                "json" => {
                    if idx > 0 { out.push(','); }
                    out.push_str(&json!(col.label()).to_string());
                    out.push(':');
                    out.push_str(&v.to_string());
                }
                "xml" => {
                    out.push_str("<field name=\"");
                    xml(out, col.label())?;
                    out.push_str("\">");
                    xml(out, text)?;
                    out.push_str("</field>");
                }
                "xlsx" => xlsx::cell(out, v, text)?,
                _ => fixed(out, text, col)?,
            }
            if out.len() > BYTE_LIMIT { return Err(invalid("export exceeds 16 MiB")); }
        }
        match fmt {
            "json" => out.push('}'),
            "xlsx" => out.push_str("</row>"),
            "xml" => out.push_str("</record>"),
            _ => out.push_str("\r\n"),
        }
    }
    Ok(())
}

fn finish_content(d: &Definition, mut out: String) -> Result<String, ApiErr> {
    match d.format.as_str() {
        "json" => out.push(']'),
        "xlsx" => out.push_str(xlsx::END),
        "xml" => out.push_str("</records>"),
        _ => (),
    }
    if out.len() > BYTE_LIMIT { return Err(invalid("export exceeds 16 MiB")); }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_sqlite::Sqlite;

    fn actor() -> Actor {
        Actor {
            mailbox: None,
            send_from: None,
            external: None,
            via: auth::Via::Api, owner: Some("alex".into()), client: None,
            name: "alex".into(), scope: Scope::Use, roles: vec!["writer".into()], all_data: false, key: false,
        }
    }

    fn sample() -> Value {
        json!({
            "roles":{"reader":{},"writer":{"inherits":["reader"]},"private":{}},
            "entities":{
                "Tag":{"fields":{"name":{"type":"text"},"secret":{"type":"text","read":["private"]},"owner":{"type":"user"}},
                    "access":[{"roles":["reader"],"allow":["read"],"where":"owner == user.name"}]},
                "Item":{"fields":{"owner":{"type":"user"},"tag":{"type":"ref","entity":"Tag"},"code":{"type":"text"},
                    "enabled":{"type":"bool"},"size":{"type":"number"},"hidden":{"type":"text","read":["private"]},"doc":{"type":"file"}},
                    "computed":{"twice":{"type":"number","expr":"size * 2"}},
                    "access":[{"roles":["reader"],"allow":["read"],"where":"owner == user.name"}]}
            },
            "exports":{"items":{"entity":"Item","format":"csv","roles":["reader"],"where":"enabled == true",
                "filters":["code"],"columns":[{"field":"code","label":"Code"},{"field":"tag.name"},{"field":"twice"}]}}
        })
    }

    fn db(c: &Value) -> Connection {
        let db = Connection::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
        ensure_tables(&db, c).unwrap();
        for (ent, id, data) in [
            ("Tag", "a", json!({"owner":"alex","name":"A,\"B\""})),
            ("Tag", "b", json!({"owner":"bea","name":"private"})),
            ("Item", "1", json!({"owner":"alex","tag":"a","code":"=1+1","size":3,"enabled":true})),
            ("Item", "2", json!({"owner":"bea","tag":"b","code":"forbidden","size":4,"enabled":true})),
            ("Item", "3", json!({"owner":"alex","tag":"b","code":"extra","size":5,"enabled":true})),
            ("Item", "4", json!({"owner":"alex","tag":"b","code":"disabled","size":6,"enabled":false})),
        ] {
            db.execute(&format!("INSERT INTO {ent} (id,version,created_at,updated_at,data) VALUES (?1,1,'a','a',?2)"),
                params![id,data.to_string()]).unwrap();
        }
        db
    }

    #[test]
    fn exact_filters_where_row_visibility_and_audit() {
        let c = sample();
        assert!(check(&c).is_empty());
        let db = db(&c);
        let actor = actor();
        let meta = access::contract_for(&c, &actor);
        assert_eq!(meta["exports"]["items"], json!({"entity":"Item","format":"csv","title":"items","filters":["code"],
            "execution":"auto","placement":["entity_list","downloads"],"retention":"7d","notify":true}));
        set_ctx("alex", "api");
        let post = |body| handle(&db, &c, &actor, "POST", "/api/v1/exports/items", body);
        let v = post("{}").unwrap().1;
        assert_eq!(v["filename"], "items.csv");
        assert_eq!(v["rows"], 2);
        assert_eq!(v["content"], "\"Code\",\"tag.name\",\"twice\"\r\n\"'=1+1\",\"A,\"\"B\"\"\",\"6\"\r\n\"extra\",\"\",\"10\"\r\n");
        let action: String = db.query_row("SELECT action FROM _audit WHERE actor='alex' AND entity='_export' AND record_id='items'", [], |row| row.get(0)).unwrap();
        assert_eq!(action, format!("export csv 2 rows sha256 {}", v["sha256"].as_str().unwrap()));
        assert_eq!(post(r#"{"code":"=1+1"}"#).unwrap().1["rows"], 1);
        assert_eq!(post(r#"{"code":"extra&limit=1"}"#).unwrap().1["rows"], 0);
        assert_eq!(post(r#"{"hidden":"test"}"#).unwrap_err().0, 400);
        assert_eq!(post(r#"{"code":[]}"#).unwrap_err().0, 400);
        db.execute_batch("DROP TABLE _audit").unwrap();
        assert!(post("{}").is_err(), "no file when the audit cannot be written");
    }

    #[test]
    fn inaccessible_fields_hide_the_whole_definition() {
        let mut c = sample();
        let actor = actor();
        let db = db(&c);
        for (key, value) in [
            ("roles",json!(["private"])), ("columns", json!([{"field":"hidden"}])),
            ("columns",json!([{"field":"tag.secret"}])), ("where",json!("hidden == ''")),
            ("filters",json!(["hidden"])), ("sort",json!("-hidden")),
        ] {
            let old = c["exports"]["items"][key].take();
            c["exports"]["items"][key] = value;
            assert!(check(&c).is_empty(), "{:?}", check(&c));
            assert!(list(&c,&actor).is_empty());
            assert_eq!(access::contract_for(&c,&actor)["exports"],json!({}));
            assert_eq!(run(&db,&c,&actor,"items",&Map::new()).unwrap_err().0,404);
            c["exports"]["items"][key] = old;
        }
    }

    #[test]
    fn malformed_definitions_are_rejected() {
        for (key, value) in [
            ("columns",json!([])), ("columns",json!([{"field":"tag.secret.x"}])),
            ("columns",json!([{"field":"doc"}])), ("columns",json!([{"field":"tag"},{"field":"tag"}])),
            ("filename",json!("../items.csv")), ("filename",json!("items.exe")), ("filters",json!(["limit"])),
            ("format",json!("fixed")), ("roles",json!(["unknown"])), ("roles",Value::Null),
            ("where",json!("tag.name == 'x'")), ("where",json!("unknown == 0")), ("rolse",json!(["reader"])),
        ] {
            let mut c = sample();
            c["exports"]["items"][key] = value;
            assert!(!check(&c).is_empty(), "{key}");
        }
        let duplicate = "entities: {Item: {fields: {code: {type: text}}}}\nexports:\n  data: {entity: Item, format: csv, columns: [{field: code}]}\n  data: {entity: Item, format: json, columns: [{field: code}]}";
        assert!(changes::parse_and_check(duplicate).is_err());
    }

    #[test]
    fn fixed_is_byte_counted_and_fails_on_overflow_or_missing_values() {
        let mut c = sample();
        let actor = actor();
        let db = db(&c);
        c["exports"]["items"]["format"] = json!("fixed");
        c["exports"]["items"]["columns"] = json!([{"field":"code","width":5},{"field":"twice","align":"right","pad":"0","width":3}]);
        let get = |c: &Value| run(&db,c,&actor,"items",&Map::new());
        assert_eq!(get(&c).unwrap()["content"],"=1+1 006\r\nextra010\r\n");
        let d = validate(&c,"items",&c["exports"]["items"]).unwrap();
        let mut text = start_content(&d).unwrap();
        append_rows(&mut text,&d,&[json!({"code":"é","twice":1})],&BTreeMap::new(),0).unwrap();
        assert_eq!(finish_content(&d,text).unwrap(),"é   001\r\n");
        assert!(append_rows(&mut String::new(),&d,&[json!({"code":"ab\nc"})],&BTreeMap::new(),0).is_err());
        c["exports"]["items"]["columns"][0]["width"] = json!(4);
        assert_eq!(get(&c).unwrap_err().0,422);
        c["exports"]["items"]["columns"] = json!([{"field":"tag.name","width":32,"required":true}]);
        assert_eq!(get(&c).unwrap_err().0,422);
    }

    #[test]
    fn json_preserves_types_xml_escapes_values_and_tsv_neutralizes_formulas() {
        let mut c = sample();
        let db = db(&c);
        let get = |c: &Value| run(&db,c,&actor(),"items",&Map::new()).unwrap();
        c["exports"]["items"]["format"] = json!("json");
        let v = get(&c);
        assert_eq!(serde_json::from_str::<Value>(v["content"].as_str().unwrap()).unwrap(),
            json!([{"Code":"=1+1","tag.name":"A,\"B\"","twice":6},{"Code":"extra","tag.name":null,"twice":10}]));
        c["exports"]["items"]["format"] = json!("xml");
        c["exports"]["items"]["columns"][1]["label"] = json!("Tag&<Name>");
        assert!(get(&c)["content"].as_str().unwrap().contains("<field name=\"Tag&amp;&lt;Name&gt;\">A,&quot;B&quot;</field>"));
        c["exports"]["items"]["format"] = json!("tsv");
        c["exports"]["items"]["header"] = json!(false);
        assert!(get(&c)["content"].as_str().unwrap().starts_with("\"'=1+1\"\t"));
        for text in ["=x","+1"," -2","@x","\tvalue","\nraw","\u{feff}=x"] {
            let mut out = String::new();
            delimited(&mut out,text,true);
            assert!(out.starts_with("\"'"));
        }
    }

    #[test]
    fn spreadsheet_content_keeps_text_literal_and_hashes_the_download() {
        let mut c = sample();
        c["exports"]["items"]["format"] = json!("xlsx");
        let db = db(&c);
        let v = run(&db,&c,&actor(),"items",&Map::new()).unwrap();
        let bytes = files::decode_base64(v["content"].as_str().unwrap()).unwrap();
        assert_eq!(v["encoding"],"base64");
        assert_eq!(v["filename"],"items.xlsx");
        assert_eq!(v["sha256"],auth::hex(&<sha2::Sha256 as sha2::Digest>::digest(&bytes)));
        let view = String::from_utf8_lossy(&bytes);
        assert!(view.contains(">=1+1</t></is></c>") && !view.contains("<f>"));
        assert!(view.contains("<v>6</v>") && !view.contains("forbidden"));
        assert!(xlsx::text(&mut String::new(),&"x".repeat(32768)).is_err());
    }

    #[test]
    fn delivery_contract_and_reexecution_permissions() {
        let mut c = sample();
        let db = db(&c);
        let actor = actor();
        let args = Map::new();
        let defaults = plan(&db, &c, &actor, "items", &args).unwrap();
        assert_eq!(defaults.title, "items");
        assert_eq!(defaults.execution, "auto");
        assert!(defaults.notify && !defaults.background);
        assert_eq!(defaults.retention_ms, 604_800_000);
        let settings = &mut c["exports"]["items"];
        settings["title"] = json!("Test");
        settings["execution"] = json!("background");
        settings["retention"] = json!("1h");
        settings["notify"] = json!(false);
        settings["placement"] = json!(["downloads"]);
        let queued = plan(&db, &c, &actor, "items", &args).unwrap();
        assert_eq!(queued.title, "Test");
        assert_eq!(queued.execution, "background");
        assert!(queued.background && !queued.notify);
        assert_eq!(queued.retention_ms, 3_600_000);
        assert_eq!(list(&c, &actor)[0]["placement"], json!(["downloads"]));
        let wrong = Map::from_iter([("hidden".to_owned(), json!("x"))]);
        assert_eq!(plan(&db, &c, &actor, "items", &wrong).unwrap_err().0, 400);
        assert_eq!(generate(&db, &c, &actor, "items", &wrong).unwrap_err().0, 400);
        assert_eq!(generate(&db, &c, &actor, "items", &args).unwrap()["rows"], 2);
        let audits: i64 = db.query_row("SELECT count(*) FROM _audit WHERE entity='_export'", [], |r| r.get(0)).unwrap();
        assert_eq!(audits, 0);
        c["exports"]["items"]["roles"] = json!(["private"]);
        assert!(!allowed(&c,&actor,"items"));
        assert_eq!(plan(&db, &c, &actor, "items", &args).unwrap_err().0, 404);
        assert_eq!(generate(&db, &c, &actor, "items", &args).unwrap_err().0, 404);
    }

    #[test]
    fn delivery_limits_and_hidden_schedule() {
        for (key, value) in [
            ("placement",json!([])), ("placement",json!(["entity_list","entity_list"])),
            ("placement",json!(["other"])), ("placement",json!("downloads")),
            ("execution",json!("other")), ("execution",Value::Null), ("schedule",Value::Null),
            ("notify",json!("false")), ("retention",json!("0h")), ("retention",json!("31d")),
            ("retention",json!("721h")), ("retention",json!("+2h")), ("retention",json!("1.5h")),
            ("retention",json!("9223372036854775807d")), ("retention",json!(720)),
        ] {
            let mut c = sample();
            c["exports"]["items"][key] = value;
            assert!(!check(&c).is_empty(), "{key}");
        }
        assert_eq!(retention_ms("30d"), Some(2_592_000_000));
        assert_eq!(retention_ms("720h"), Some(2_592_000_000));
        let mut c = sample();
        let mut actor = actor();
        assert!(scoped(&c,&actor,"items"));
        c["entities"]["Item"].as_object_mut().unwrap().remove("access");
        assert!(scoped(&c,&actor,"items"), "conditional access through the exported tag");
        c["entities"]["Tag"].as_object_mut().unwrap().remove("access");
        assert!(!scoped(&c,&actor,"items"));
        c["exports"]["items"]["schedule"] = json!({"every":"hourly","run_as":"alex","filters":{"code":"private"}});
        assert!(check(&c).is_empty());
        assert!(list(&c,&actor)[0].get("schedule").is_none());
        actor.all_data = true;
        actor.scope = Scope::Owner;
        assert_eq!(list(&c,&actor)[0]["schedule"]["filters"]["code"],"private");
        assert!(!scoped(&sample(),&actor,"items"));
    }

    #[test]
    fn auto_counts_visible_source_rows_and_renders_complete_batches() {
        let mut c = sample();
        let db = db(&c);
        let mut actor = actor();
        let args = Map::new();
        db.execute_batch(r#"WITH RECURSIVE seq(n) AS (
            SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < 497
        ) INSERT INTO Item(id,version,created_at,updated_at,data)
        SELECT printf('p%04d',n),1,'a','a','{"owner":"alex","code":"ok","tag":"a","size":1,"enabled":true}'
        FROM seq;"#).unwrap();
        // 500 readable of 501 stored, including one removed later by where.
        assert!(!plan(&db, &c, &actor, "items", &args).unwrap().background);
        db.execute_batch(r#"INSERT INTO Item(id,version,created_at,updated_at,data)
            VALUES ('z',1,'a','a','{"owner":"alex","code":"final","tag":"b","size":2,"enabled":true}');"#).unwrap();
        assert!(plan(&db, &c, &actor, "items", &args).unwrap().background);
        let narrowed = Map::from_iter([("code".to_owned(), json!("ok"))]);
        assert!(!plan(&db, &c, &actor, "items", &narrowed).unwrap().background);
        c["exports"]["items"]["execution"] = json!("immediate");
        assert!(!plan(&db, &c, &actor, "items", &args).unwrap().background);
        let v = generate(&db, &c, &actor, "items", &args).unwrap();
        let content = v["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), 501);
        assert_eq!(content.matches("\"Code\"").count(), 1);
        assert!(content.ends_with("\"final\",\"\",\"4\"\r\n"));
        actor.all_data = true;
        c["exports"]["items"]["format"] = json!("json");
        let v = generate(&db, &c, &actor, "items", &args).unwrap();
        let data = serde_json::from_str::<Value>(v["content"].as_str().unwrap()).unwrap();
        assert_eq!(data.as_array().unwrap().len(), 501);
        assert_eq!(data[500]["Code"], "final");
        assert_eq!(data[500]["tag.name"], "private");
    }
}
