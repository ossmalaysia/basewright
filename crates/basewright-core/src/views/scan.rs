use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn execute(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    name: &str,
    v: &Value,
    hidden: &BTreeSet<String>,
    parsed: &[Measure],
    chart: &Chart,
    args: &Map<String, Value>,
    period: Option<periods::Named>,
    applied: Value,
    base_query: String,
    drill: Option<&Map<String, Value>>,
    list_filters: bool,
) -> Result<Value, ApiErr> {
    let ent = v["on"].as_str().unwrap();
    let e = &c["entities"][ent];
    let groups = strings(v, "group_by");
    let mut query = url::form_urlencoded::Serializer::new(base_query.clone());
    let expr = v["where"]
        .as_str()
        .map(basewright_expr::parse)
        .transpose()
        .map_err(|_| bad("invalid view condition"))?;
    let buckets: Vec<_> = groups.iter().map(|g| buckets::parse(g)).collect();
    let mut fields: BTreeSet<String> = groups.iter().map(|g| group_field(g).to_string()).collect();
    fields.insert("id".into());
    if let Some(x) = &expr {
        fields.extend(basewright_expr::paths(x).into_iter().map(|p| p[0].clone()));
    }
    if let Some(f) = v["date"].as_str() {
        fields.insert(f.into());
    }
    let active = parsed.iter().filter(|m| !hidden.contains(&m.name));
    for m in active.clone() {
        fields.extend(m.paths.iter().map(|path| path[0].clone()));
    }
    query.append_pair("fields", &fields.into_iter().collect::<Vec<_>>().join(","));
    let query = query.finish();
    let offset = basewright_engine::clock().unwrap().offset_min;
    let comparison = if drill.is_none() {
        periods::Comparison::new(v, args, offset, period)
    } else {
        None
    };
    let date = periods::metadata(v, args, period.map(|p| p.name), offset);
    let current_query =
        if let Some(field) = v["date"].as_str().filter(|_| v.get("compare").is_some()) {
            let mut q = url::form_urlencoded::Serializer::new(query.clone());
            for k in ["from", "to"] {
                if let Some(value) = args.get(k).and_then(Value::as_str) {
                    q.append_pair(&format!("{field}.{k}"), value);
                }
            }
            q.finish()
        } else {
            query.clone()
        };
    db.read_snapshot(|| {
        let mut candidates = 0;
        let dynamic = |path: &Vec<String>| access::path_has_field_grants(c, e, actor, path);
        let where_paths: Vec<_> = expr.as_ref().map(basewright_expr::paths).unwrap_or_default()
            .into_iter().filter(dynamic).collect();
        let group_paths: Vec<_> = groups.iter()
            .map(|&entry| (entry, vec![group_field(entry).to_owned()]))
            .filter(|(_, path)| dynamic(path)).collect();
        let measure_paths: Vec<_> = active
            .flat_map(|m| m.paths.iter().map(|path| (m.name.as_str(), path)))
            .filter(|(_, path)| dynamic(path))
            .collect();
        let checked: Vec<_> = where_paths.iter()
            .chain(group_paths.iter().map(|(_, path)| path))
            .chain(measure_paths.iter().map(|(_, path)| *path))
            .cloned().collect();
        let visit = |prior: usize,
                     cutoff: Option<(&str, &str)>,
                     totals: &mut Totals,
                     items: Vec<Value>,
                     sort: Option<&(String, bool)>| {
            let links = access::Links::new(db, c);
            let mut selected = Vec::new();
            links.prefetch_projection(ent, &items, &checked);
            let linked = linked_rows(db, c, actor, e, &groups, &items)?;
            for item in items {
                let row = &item;
                let visible = |path: &[String]| access::projected_path_visible(&links, ent, e, actor, row, path);
                if where_paths.iter().any(|path| !visible(path)) || !matches_where(expr.as_ref(), e, row) {
                    continue;
                }
                if let Some((entry, _)) = group_paths.iter().find(|(_, path)| !visible(path)) {
                    if list_filters {
                        return Err(unknown_group(entry));
                    }
                    continue;
                }
                for (measure, path) in &measure_paths {
                    if !visible(path) {
                        totals.hidden.insert((*measure).into());
                    }
                }
                let keys: Vec<Value> = groups.iter().zip(&buckets)
                    .map(|(g, bucket)| match bucket {
                        Some((kind, field)) => kind.local(&row[*field], offset),
                        None => group_value(g, row, &linked),
                    })
                    .collect();
                if let Some(g) = drill {
                    if groups.iter().zip(&keys).all(|(k, val)| &g[*k] == val) {
                        selected.push(item);
                    }
                    continue;
                }
                totals.records += 1;
                let key = serde_json::to_string(&keys).unwrap();
                let next = totals.rows.len() + 1;
                let group = match totals.rows.entry(key) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        check_groups(prior + next)?;
                        let mut out = json!({});
                        for (g, val) in groups.iter().zip(keys) {
                            out[*g] = val;
                        }
                        entry.insert(Group::new(out, parsed.len()))
                    }
                };
                let through_today = cutoff.map(|(field, end)| {
                    calendar_day(&row[field], offset).is_some_and(|day| day.as_str() <= end)
                });
                group.add(e, row, parsed, &totals.hidden, through_today);
            }
            if let Some((field, desc)) = sort {
                if selected.is_empty() {
                    return Ok(());
                }
                let names = (typ(e, field) == Some("ref"))
                    .then(|| listing::sort_names(db, c, actor, ent, &selected, field));
                totals.keep_matches(db, ent, &selected, field, names.as_ref(), *desc)?;
            }
            Ok(())
        };
        let cutoff = comparison.as_ref().and_then(periods::Comparison::cutoff);
        let mut totals = listing::scan(db, c, actor, ent, &current_query, drill.is_some(), &mut candidates,
            |totals, items, sort| visit(0, cutoff, totals, items, sort))?;
        if let Some(span) = &comparison {
            let prior = totals.rows.len();
            let earlier = listing::scan(db, c, actor, ent, &span.query(query), false, &mut candidates,
                |totals, items, sort| visit(prior, None, totals, items, sort))?;
            span.merge(&groups, &mut totals, earlier, parsed.len());
        }
        totals.hidden.extend(hidden.iter().cloned());
        let mut hidden = totals.hidden;
        measures::hide_parts(parsed, &mut hidden);
        if v["sort"].as_str().is_some_and(|s| hidden.contains(s.strip_prefix('-').unwrap_or(s))) {
            return Err(missing_view());
        }
        if !chart.readable(&hidden) {
            return Err(missing_view());
        }
        if drill.is_some() {
            let ids: Vec<_> = totals.best.into_iter().map(|hit| hit.id).collect();
            return Ok(json!({"records": ids, "truncated": totals.matches > 500}));
        }
        let records = totals.records;
        let mut rows = totals.rows;
        if groups.is_empty() && rows.is_empty() {
            rows.insert("[]".into(), Group::new(json!({}), parsed.len()));
        }
        let render = render::Render {
            chart,
            view: v,
            contract: c,
            measures: parsed,
            hidden: &hidden,
            compare: comparison.is_some(),
            date: &date,
            offset,
        };
        let groups_total = rows.len();
        let limit = v["limit"].as_u64().unwrap_or(100) as usize;
        let (mut rows, mut extra) = if chart.layout == Layout::Table {
            let mut rows: Vec<Value> = rows.into_values()
                .map(|group| group.finish(parsed, &hidden, comparison.is_some()))
                .collect();
            if v.get("chart").is_some() {
                rows.sort_by(|a, b| render.table_order(a, b, &groups));
            } else {
                rows.sort_by(|a, b| {
                    if let Some(s) = v["sort"].as_str() {
                        let k = s.strip_prefix('-').unwrap_or(s);
                        let order = cmp(&a[k], &b[k], s.starts_with('-'));
                        if !order.is_eq() {
                            return order;
                        }
                    }
                    groups.iter().map(|g| cmp(&a[*g], &b[*g], false))
                        .find(|o| !o.is_eq())
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
            rows.truncate(limit);
            (rows, json!({"truncated": groups_total > limit}))
        } else {
            render.build(rows.into_values().collect(), totals.unmatched)?
        };
        if list_filters {
            let linked = groups.iter().any(|g| g.contains('.'));
            for row in &mut rows {
                row["list_filter"] = if linked {
                    Value::Null
                } else {
                    json!(row_filter(&base_query, &groups, row)?)
                };
            }
        }
        group_labels(db, c, actor, e, &groups, &mut rows)?;
        for section in ["row_totals", "column_totals", "axis_totals"] {
            if let Some(values) = extra.get_mut(section).and_then(Value::as_array_mut) {
                group_labels(db, c, actor, e, &groups, values)?;
            }
        }
        let mut result = json!({
            "name": name, "label": v.get("label").unwrap_or(&json!(name)),
            "description": v["description"], "on": ent, "where": v["where"],
            "date": date, "filters_applied": applied,
            "timezone": c["app"].get("timezone").unwrap_or(&json!("+00:00")),
            "as_of": now(), "group_by": groups, "measures": measures::meta(v, parsed, &hidden),
            "rows": rows, "records": records, "groups_total": groups_total, "truncated": extra["truncated"]
        });
        result.as_object_mut().unwrap().append(extra.as_object_mut().unwrap());
        chart.metadata(&mut result, &hidden);
        if let Some((_, day)) = cutoff {
            result["date"]["compared_to"] = json!(day);
        }
        if v.get("compare").is_some() {
            result["compare"] = comparison.as_ref().map(|span| span.info(&v["compare"])).unwrap_or_default();
        }
        Ok(result)
    }).map_err(|_| (500, "db_error", "the view could not be read".to_string(), None))?
    // no database text: it can contain stored data
}

fn group_labels(
    db: &Connection,
    c: &Value,
    actor: &Actor,
    e: &Value,
    groups: &[&str],
    rows: &mut [Value],
) -> Result<(), ApiErr> {
    let mut refs = BTreeMap::<&str, Vec<&str>>::new();
    for &g in groups {
        if let Some(target) = stored_path_field(c, e, g)
            .filter(|d| d["type"] == "ref")
            .and_then(|d| d["entity"].as_str())
        {
            refs.entry(target).or_default().push(g);
        }
    }
    for (target, fields) in refs {
        let Some(template) = labels::item_template(c, &c["entities"][target], actor) else {
            continue;
        };
        let ids = rows
            .iter()
            .flat_map(|row| fields.iter().filter_map(move |f| row[*f].as_str()));
        let names = link_rows(
            db,
            c,
            actor,
            target,
            BTreeSet::from(["id".into()]),
            Some(&template),
            ids,
        )?;
        for row in &mut *rows {
            for f in &fields {
                let key = format!("{f}_label");
                if row.get(&key).is_none() {
                    if let Some(label) = row[*f]
                        .as_str()
                        .and_then(|id| names.get(id)?.label.as_ref())
                    {
                        row[key] = json!(label);
                    }
                }
            }
        }
    }
    Ok(())
}
