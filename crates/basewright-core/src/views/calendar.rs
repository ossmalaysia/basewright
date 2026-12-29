use super::*;

pub(super) fn check_calendar(c: &Value, e: &Value, v: &Value, error: &mut impl FnMut(String)) {
    if strings(v, "filters").contains(&"offset") {
        error("filters: offset is reserved for calendar paging".into());
    }
    for k in ["group_by", "measures", "sort"] {
        if v.get(k).is_some() {
            error(format!("{k} is not allowed for a calendar"));
        }
    }
    let cal = &v["calendar"];
    let Some(obj) = cal.as_object() else {
        error("layout: calendar requires a calendar map".into());
        return;
    };
    for k in obj.keys() {
        if !crate::strict::setting_names("calendar").any(|name| name == k) {
            error(format!(
                "calendar: unknown key `{k}`. {}",
                crate::strict::setting_hint("calendar", k)
            ));
        }
    }
    for k in ["date", "end"] {
        if (k == "date" || cal.get(k).is_some())
            && !cal[k]
                .as_str()
                .is_some_and(|f| own(e, f) && matches!(typ(e, f), Some("date" | "datetime")))
        {
            error(format!(
                "calendar.{k} must name an own date or datetime field"
            ));
        }
    }
    if v.get("date").is_some_and(|f| f != &cal["date"]) {
        error("date must equal calendar.date".into());
    }
    if cal.get("lane").is_some_and(|f| {
        !f.as_str()
            .and_then(|f| e["fields"].get(f))
            .is_some_and(|d| {
                matches!(
                    d["type"].as_str(),
                    Some("ref" | "enum" | "text" | "user" | "email" | "bool")
                )
            })
    }) {
        error("calendar.lane must name a stored ref, enum, text, user, email or bool field".into());
    }
    for k in ["colour_by", "label"] {
        let Some(value) = cal.get(k) else { continue };
        let Some(paths) = paths(value) else {
            error(format!(
                "calendar.{k} must be a path or a list of 1 to 3 paths"
            ));
            continue;
        };
        for path in paths {
            let linked = path.contains('.');
            let valid = if linked {
                stored_path_field(c, e, path)
                    .is_some_and(|f| !matches!(f["type"].as_str(), Some("file" | "ref")))
            } else {
                own(e, path)
                    && match typ(e, path) {
                        Some("file") => false,
                        Some("ref") => k == "label" && lookups::ref_target(e, path).is_some(),
                        _ => true,
                    }
            };
            if !valid {
                error(format!("calendar.{k}: `{path}` must name an own non-file field or one link to a stored non-file, non-ref field{}", if k == "colour_by" { "; an own ref cannot supply a colour" } else { "" }));
            }
        }
    }
}

pub(super) fn calendar_fields(c: &Value, actor: &Actor, v: &Value, records: bool) -> Value {
    let e = &c["entities"][v["on"].as_str().unwrap()];
    let hidden = if records {
        access::possible_hidden(c, e, actor)
    } else {
        access::hidden(c, e, actor)
    };
    let readable = |path: &str| {
        let (own, linked) = path
            .split_once('.')
            .map_or((path, None), |(r, f)| (r, Some(f)));
        if hidden.contains(own) {
            return false;
        }
        let Some(target) = lookups::ref_target(e, own) else {
            return true;
        };
        let target = &c["entities"][target];
        access::may_ever(c, target, actor, "read")
            && match linked {
                Some(f) => !access::hidden(c, target, actor).contains(f),
                None => {
                    labels::template(target).is_none()
                        || if records && actor.external.is_none() {
                            labels::item_template(c, target, actor).is_some()
                        } else {
                            labels::template_for(c, target, actor).is_some()
                        }
                }
            }
    };
    let mut cal = v["calendar"].as_object().unwrap().clone();
    for k in ["colour_by", "label"] {
        match cal.get_mut(k) {
            Some(Value::Array(a)) => {
                a.retain(|p| p.as_str().is_some_and(readable));
                if a.is_empty() {
                    cal.remove(k);
                }
            }
            Some(p) if !p.as_str().is_some_and(readable) => {
                cal.remove(k);
            }
            _ => {}
        }
    }
    Value::Object(cal)
}

pub(super) fn calendar_meta(c: &Value, actor: &Actor, v: &Value, records: bool) -> Value {
    let mut cal = calendar_fields(c, actor, v, records);
    for k in ["colour_by", "label"] {
        if let Some(path) = cal[k].as_str() {
            cal[k] = json!([path]);
        }
    }
    cal
}

fn check_cap(total: usize) -> Result<(), ApiErr> {
    let cap = record_cap();
    if total > cap {
        let max = if cap == RECORD_CAP {
            "20,000".into()
        } else {
            cap.to_string()
        };
        return Err((
            422,
            "too_many_records",
            format!("this view reads {total} records, more than {max}: narrow it with from/to"),
            None,
        ));
    }
    Ok(())
}

pub(crate) fn calendar_date(value: &Value, key: &str) -> Result<i64, ApiErr> {
    use basewright_expr::time::days_from_civil;
    let date = value
        .as_str()
        .filter(|s| is_iso_date(s) && !s.starts_with("0000"))
        .ok_or_else(|| bad(format!("{key} must be a date (YYYY-MM-DD)")))?;
    Ok(days_from_civil(
        date[..4].parse().unwrap(),
        date[5..7].parse().unwrap(),
        date[8..].parse().unwrap(),
    ))
}

// REST query arguments arrive as text. MCP and contract cases use integers.
pub(crate) fn calendar_offset(value: &Value) -> Result<usize, ApiErr> {
    let n = match value {
        Value::String(s) if s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u64>().ok(),
        _ => value.as_u64(),
    };
    n.filter(|&n| n <= RECORD_CAP as u64)
        .map(|n| n as usize)
        .ok_or_else(|| bad(format!("offset must be an integer from 0 to {RECORD_CAP}")))
}

pub(crate) fn calendar_bounds(args: &Map<String, Value>) -> Result<Option<(i64, i64)>, ApiErr> {
    match (args.get("from"), args.get("to")) {
        (Some(from), Some(to)) => {
            let from = calendar_date(from, "from")?;
            let to = calendar_date(to, "to")?;
            if from > to {
                return Err(bad("from must be on or before to"));
            }
            Ok(Some((from, to)))
        }
        (None, None) => Ok(None),
        _ => Err(bad("a calendar needs both from and to, or neither")),
    }
}

fn calendar_range(
    args: &Map<String, Value>,
    millis: u64,
    offset: i32,
) -> Result<(i64, i64), ApiErr> {
    use basewright_expr::time::{civil_from_days, days_from_civil};
    if let Some(bounds) = calendar_bounds(args)? {
        return Ok(bounds);
    }
    let local_day = ((millis / 1000) as i64 + i64::from(offset) * 60).div_euclid(86_400);
    let (y, m, _) = civil_from_days(local_day);
    let next = if m == 12 {
        days_from_civil(y + 1, 1, 1)
    } else {
        days_from_civil(y, m + 1, 1)
    };
    Ok((days_from_civil(y, m, 1), next - 1))
}

pub(super) fn run_calendar(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    v: &Value,
    args: &Map<String, Value>,
) -> Result<Value, ApiErr> {
    use basewright_expr::time::civil_from_days;
    let ent = v["on"].as_str().unwrap();
    let e = &c["entities"][ent];
    let cal = calendar_meta(c, actor, v, true);
    let date = cal["date"].as_str().unwrap();
    let end = cal["end"].as_str();
    let lane = cal["lane"].as_str();
    let lane_target = lane.and_then(|f| lookups::ref_target(e, f));
    let colours_by = strings(&cal, "colour_by");
    let labels_by = strings(&cal, "label");
    let paths = || colours_by.iter().chain(&labels_by).copied();
    let expr = v["where"]
        .as_str()
        .and_then(|s| basewright_expr::parse(s).ok());
    let checked: Vec<_> = expr
        .as_ref()
        .map(basewright_expr::paths)
        .unwrap_or_default()
        .into_iter()
        .chain(
            end.into_iter()
                .chain(lane)
                .map(|field| vec![field.to_owned()]),
        )
        .filter(|path| access::path_has_field_grants(c, e, actor, path))
        .collect();
    let mut fields = BTreeSet::from(["id".to_string(), date.to_string()]);
    fields.extend(end.into_iter().chain(lane).map(String::from));
    fields.extend(paths().map(|p| p.split_once('.').map_or(p, |(r, _)| r).to_string()));
    if let Some(x) = &expr {
        fields.extend(basewright_expr::paths(x).into_iter().map(|p| p[0].clone()));
    }
    let mut base = url::form_urlencoded::Serializer::new(String::new());
    base.append_pair("fields", &fields.into_iter().collect::<Vec<_>>().join(","));
    base.append_pair("sort", "id");
    let filters = strings(v, "filters");
    let mut applied = Map::new();
    let mut page_offset = 0;
    for (k, val) in args {
        match k.as_str() {
            "from" | "to" => {}
            "offset" => page_offset = calendar_offset(val)?,
            "group" => return Err(bad("group is not allowed for a calendar")),
            _ if filters.contains(&k.as_str()) => {
                base.append_pair(k, &scalar(val)?);
                applied.insert(k.clone(), val.clone());
            }
            _ => return Err(bad(format!("unknown argument `{k}`"))),
        }
    }
    set_clock(c);
    let clock = basewright_engine::clock().unwrap();
    let millis = clock.now_ms as u64;
    let offset = clock.offset_min;
    let (first, last) = calendar_range(args, millis, offset)?;
    let day_string = |days| {
        let (y, m, d) = civil_from_days(days);
        format!("{y:04}-{m:02}-{d:02}")
    };
    let (from, to) = (day_string(first), day_string(last));
    let base = base.finish();
    let range_query = |a, from: &str, b, to: &str| {
        url::form_urlencoded::Serializer::new(base.clone())
            .append_pair(&format!("{a}.from"), from)
            .append_pair(&format!("{b}.to"), to)
            .finish()
    };
    let mut queries = vec![range_query(date, &from, date, &to)];
    if let Some(end) = end.filter(|_| civil_from_days(first - 1).0 >= 1) {
        queries.push(range_query(end, &from, date, &day_string(first - 1)));
    }
    let mut colours = vec![];
    for path in &colours_by {
        if let Some(f) = stored_path_field(c, e, path).filter(|f| f["type"] == "enum") {
            for value in f["values"].as_array().into_iter().flatten() {
                colours.push(json!({"field": path, "value": value, "index": colours.len()}));
            }
        }
    }
    let limit = v["limit"].as_u64().unwrap_or(500) as usize;
    db.read_snapshot(|| {
        let mut total = 0;
        for query in &queries {
            let count = listing::list(db, c, actor, ent, e, &format!("{query}&limit=1"))?;
            total += count["total"].as_u64().unwrap_or(0) as usize;
        }
        check_cap(total)?;
        let mut items = vec![];
        let access_links = access::Links::new(db, c);
        for query in &queries {
            let mut data = listing::list(db, c, actor, ent, e, &format!("{query}&limit={RECORD_CAP}"))?;
            if let Value::Array(page) = data["items"].take() {
                access_links.prefetch_projection(ent, &page, &checked);
                items.extend(page.into_iter().filter(|r| {
                    checked.iter().all(|path| access::projected_path_visible(&access_links, ent, e, actor, r, path))
                        && matches_where(expr.as_ref(), e, r)
                }));
            }
        }
        // Lane labels break sort ties, so resolve these before choosing the page.
        let mut lane_labels = BTreeMap::new();
        if let Some((lane, target)) = lane.zip(lane_target) {
            if let Some(t) = labels::item_template(c, &c["entities"][target], actor) {
                let ids = items.iter().filter_map(|r| r[lane].as_str());
                let linked = link_rows(db, c, actor, target, BTreeSet::new(), Some(&t), ids)?;
                lane_labels.extend(linked.into_iter().filter_map(|(id, r)| Some((id, r.label?))));
            }
        }
        let mut rows: Vec<_> = items.into_iter().filter_map(|r| {
            let day = calendar_day(&r[date], offset)?;
            let end_value = end.map_or(&Value::Null, |f| &r[f]);
            let end_day = calendar_day(end_value, offset).filter(|d| {
                let (start, end) = (r[date].as_str().unwrap(), end_value.as_str().unwrap());
                // Whole days are inclusive. Within a day, compare the instants when both have times.
                d >= &day && (d != &day || start.len() == 10 || end.len() == 10
                    || start.trim_end_matches('Z') <= end.trim_end_matches('Z'))
            });
            let end_value = if end_day.is_some() { end_value } else { &Value::Null };
            let lane_value = lane.and_then(|f| r.get(f)).filter(|val| nonempty(val)).unwrap_or(&Value::Null);
            let lane_label = if lane_target.is_some() {
                json!(lane_value.as_str().and_then(|id| lane_labels.get(id)))
            } else {
                lane_value.clone()
            };
            let out = json!({"id": r["id"], "date": r[date], "end": end_value, "day": day,
                "end_day": end_day.as_ref().unwrap_or(&day), "lane": lane_value, "lane_label": lane_label});
            Some((r, out))
        }).collect();
        rows.sort_by(|(_, a), (_, b)| ["date", "end", "lane_label", "id"].iter()
            .map(|k| cmp(&a[*k], &b[*k], false)).find(|o| !o.is_eq()).unwrap_or(std::cmp::Ordering::Equal));
        // Page the combined, visible result, never the individual start/overlap queries.
        let records = rows.len();
        let rows: Vec<_> = rows.into_iter().skip(page_offset).take(limit).collect();
        let next = page_offset + rows.len();

        let links: BTreeSet<_> = paths().filter_map(|p| {
            p.split_once('.').map(|(r, _)| r).or_else(|| lookups::ref_target(e, p).map(|_| p))
        }).collect();
        let mut linked = BTreeMap::new();
        for link in links {
            let target = lookups::ref_target(e, link).unwrap();
            let template = if Some(link) != lane && labels_by.contains(&link) {
                labels::item_template(c, &c["entities"][target], actor)
            } else { None };
            let fields = paths().filter_map(|p| {
                let (r, f) = p.split_once('.')?;
                (r == link).then(|| f.to_string())
            }).collect();
            let ids = rows.iter().filter_map(|(r, _)| r[link].as_str());
            let values = link_rows(db, c, actor, target, fields, template.as_deref(), ids)?;
            linked.insert(link, (template, values));
        }
        let rows: Vec<_> = rows.into_iter().map(|(r, mut out)| {
            let value = |path: &str| {
                if let Some((link, f)) = path.split_once('.') {
                    r[link].as_str().and_then(|id| linked[link].1.get(id)).map_or(Value::Null, |r| r.row[f].clone())
                } else if let Some((_, rows)) = linked.get(path) {
                    if Some(path) == lane {
                        return out["lane_label"].clone();
                    }
                    json!(r[path].as_str().and_then(|id| rows.get(id)?.label.as_deref()))
                } else {
                    r[path].clone()
                }
            };
            let choose = |paths: &[&str]| paths.iter().find_map(|p| {
                let v = value(p);
                nonempty(&v).then(|| (v, json!(p)))
            }).unwrap_or_default();
            let (colour, colour_field) = choose(&colours_by);
            let (label, label_field) = choose(&labels_by);
            out["colour"] = colour;
            out["colour_field"] = colour_field;
            out["label"] = label;
            out["label_field"] = label_field;
            out
        }).collect();
        let static_calendar = calendar_meta(c, actor, v, false);
        let mut calendar = cal.clone();
        for (setting, used) in [("label", "label_field"), ("colour_by", "colour_field")] {
            if let Some(paths) = calendar.get_mut(setting).and_then(Value::as_array_mut) {
                paths.retain(|path| static_calendar[setting].as_array().is_some_and(|known| known.contains(path))
                    || rows.iter().any(|row| row[used] == *path));
                if paths.is_empty() { calendar.as_object_mut().unwrap().remove(setting); }
            }
        }
        let mut page = json!({"name": name, "label": v.get("label").unwrap_or(&json!(name)), "description": v["description"],
            "on": ent, "where": v["where"], "layout": "calendar", "date": {"field": date, "from": from, "to": to},
            "calendar": calendar, "filters_applied": applied, "timezone": c["app"]["timezone"].as_str().unwrap_or("+00:00"),
            "as_of": iso(millis), "rows": rows, "colours": colours, "records": records, "limit": limit,
            "offset": page_offset, "truncated": next < records});
        if next < records {
            page["next_offset"] = json!(next);
        }
        Ok(page)
    }).map_err(|_| (500, "db_error", "the view could not be read".to_string(), None))?
}
