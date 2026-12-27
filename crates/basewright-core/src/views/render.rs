use super::*;
use layout::Layout::*;
use std::cmp::Ordering;

type Groups = BTreeMap<String, Group>;

struct Limit<'a> {
    fields: &'a [&'a str],
    dropped: BTreeSet<String>,
}

pub(super) struct Render<'a> {
    pub(super) chart: &'a Chart,
    pub(super) view: &'a Value,
    pub(super) contract: &'a Value,
    pub(super) measures: &'a [Measure],
    pub(super) hidden: &'a BTreeSet<String>,
    pub(super) compare: bool,
    pub(super) date: &'a Value,
    pub(super) offset: i32,
}

fn project(row: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|&f| row.get(f).map(|x| (f.into(), x.clone())))
            .collect(),
    )
}

fn key(row: &Value, fields: &[&str]) -> String {
    serde_json::to_string(&fields.iter().map(|f| &row[*f]).collect::<Vec<_>>()).unwrap()
}

fn by_value(a: &Value, b: &Value, fields: &[&str]) -> Ordering {
    fields
        .iter()
        .map(|f| cmp(&a[*f], &b[*f], false))
        .find(|o| !o.is_eq())
        .unwrap_or(Ordering::Equal)
}

impl Render<'_> {
    fn add(&self, map: &mut Groups, row: Value, group: &Group) {
        map.entry(row.to_string())
            .or_insert_with(|| Group::new(row, self.measures.len()))
            .merge(group, self.measures);
    }

    fn finish(&self, g: Group) -> Value {
        let records = g.records;
        let mut row = g.finish(self.measures, self.hidden, self.compare);
        row["_records"] = json!(records);
        row
    }

    fn compare_field(&self, f: &str, a: &Value, b: &Value) -> Option<Ordering> {
        let values = layout::enum_values(self.contract, self.view, f);
        if let Some(order) = self.chart.order.get(f).or(values) {
            let pos = |v: &Value| order.iter().position(|x| x == v).unwrap_or(order.len());
            return Some(pos(a).cmp(&pos(b)).then_with(|| cmp(a, b, false)));
        }
        buckets::parse(f).map(|_| cmp(a, b, false))
    }

    fn sorter(&self) -> Option<(usize, bool)> {
        if let Some(s) = self.view["sort"].as_str() {
            let name = s.trim_start_matches('-');
            if let Some(i) = self.measures.iter().position(|m| m.name == name) {
                return Some((i, s.starts_with('-')));
            }
        }
        self.measures
            .iter()
            .position(|m| !self.hidden.contains(&m.name))
            .map(|i| (i, true))
    }

    // A measure ranks positions. Columns keep their named, date or choice
    // order, and a series keeps its named order, even at the eight-series cut.
    fn level_sort(&self, field: &str) -> Option<&str> {
        let sort = self.view["sort"].as_str()?;
        if sort.trim_start_matches('-') == field {
            return Some(sort);
        }
        let named = self.chart.order.contains_key(field);
        let keep = match self.chart.layout {
            Pivot if self.chart.columns.as_deref() == Some(field) => {
                named || buckets::parse(field).is_some()
                    || layout::enum_values(self.contract, self.view, field).is_some()
            }
            Bar | Line => named && self.chart.entries.get(1).is_some_and(|f| f == field),
            _ => false,
        };
        (!keep).then_some(sort)
    }

    fn compare_rows(
        &self,
        fields: &[&str],
        a: &Value,
        b: &Value,
        score: Ordering,
        sort: Option<&str>,
    ) -> Ordering {
        if let Some(s) = sort {
            let f = s.trim_start_matches('-');
            if fields.contains(&f) {
                return cmp(&a[f], &b[f], s.starts_with('-')).then_with(|| by_value(a, b, fields));
            }
            if self.measures.iter().any(|m| m.name == f) {
                return score.then_with(|| by_value(a, b, fields));
            }
        }
        for &f in fields {
            if let Some(o) = self.compare_field(f, &a[f], &b[f]) {
                if !o.is_eq() {
                    return o;
                }
            } else {
                return score.then_with(|| by_value(a, b, fields));
            }
        }
        by_value(a, b, fields)
    }

    pub(super) fn table_order(&self, a: &Value, b: &Value, fields: &[&str]) -> Ordering {
        let score = self.sorter().map_or(Ordering::Equal, |(i, desc)| {
            let name = &self.measures[i].name;
            cmp(&a[name], &b[name], desc)
        });
        self.compare_rows(fields, a, b, score, self.view["sort"].as_str())
    }

    fn choice_measure(&self, field: &str, sort: Option<&str>) -> Option<usize> {
        if self.chart.order.contains_key(field)
            || layout::enum_values(self.contract, self.view, field).is_none()
        {
            return None;
        }
        if let Some(sort) = sort {
            let name = sort.trim_start_matches('-');
            if name == field || self.measures.iter().any(|m| m.name == name) {
                return None;
            }
        }
        let shown = self.chart.shown(self.hidden);
        let first = *shown.first()?;
        self.measures.iter().position(|m| m.name == first)
    }

    fn rank(&self, groups: &[Group], fields: &[&str], max: usize) -> Vec<String> {
        // Each pivot level uses the totals of its own prefix, within its parent.
        let mut parents = BTreeMap::new();
        for depth in 1..fields.len() {
            parents = self
                .rank_level(groups, &fields[..depth], &parents, usize::MAX)
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k, i))
                .collect();
        }
        self.rank_level(groups, fields, &parents, max)
    }

    fn rank_level(
        &self,
        groups: &[Group],
        fields: &[&str],
        parents: &BTreeMap<String, usize>,
        max: usize,
    ) -> Vec<String> {
        let (field, prefix) = fields.split_last().unwrap();
        let chronological = self.chart.layout == Line && *field == self.chart.entries[0];
        let mut sums = Groups::new();
        for g in groups {
            self.add(&mut sums, project(&g.row, fields), g)
        }
        let level_sort = self.level_sort(field);
        let choice = if sums.len() > max && self.chart.layout != Pivot {
            self.choice_measure(field, level_sort)
        } else {
            None
        };
        let sort = choice.map(|i| (i, true)).or_else(|| self.sorter());
        let mut ranked: Vec<_> = sums
            .into_values()
            .map(|g| {
                let score = sort
                    .map(|(i, _)| g.figure(i, self.measures))
                    .unwrap_or_default();
                let parent = if prefix.is_empty() {
                    0
                } else {
                    parents[&key(&g.row, prefix)]
                };
                (parent, g.row, score)
            })
            .collect();
        ranked.sort_by(|(p, a, x), (q, b, y)| {
            p.cmp(q).then_with(|| {
                if chronological {
                    return cmp(&a[*field], &b[*field], false);
                }
                let score = cmp(x, y, sort.is_some_and(|(_, desc)| desc));
                let order = self.compare_rows(&[*field], a, b, score, level_sort);
                if choice.is_some() {
                    score.then(order)
                } else {
                    order
                }
            })
        });
        if choice.is_some() {
            // Only the kept values need to return to drawing order.
            ranked[..max].sort_by(|(_, a, _), (_, b, _)| {
                self.compare_rows(&[*field], a, b, Ordering::Equal, level_sort)
            });
        }
        ranked
            .into_iter()
            .map(|(_, row, _)| key(&row, fields))
            .collect()
    }

    fn fold(&self, groups: Vec<Group>, unmatched: &[Group], limits: &[Limit]) -> Vec<Group> {
        let mut cells = Groups::new();
        for (items, paired) in [(groups.as_slice(), true), (unmatched, false)] {
            for g in items {
                let mut row = g.row.clone();
                for limit in limits {
                    if limit.dropped.is_empty() {
                        continue;
                    }
                    let field = limit.fields[0];
                    let k = key(&row, limit.fields);
                    let beyond_end = !paired
                        && buckets::parse(field).is_some_and(|(_, f)| self.date["field"] == f);
                    if !beyond_end && !limit.dropped.contains(&k) {
                        continue;
                    }
                    row[field] = Value::Null;
                    row["_other"] = json!(true);
                    row["_other_by"][field] = json!(limit.dropped.len());
                    // Axis comes first when both dimensions are joined.
                    if row.get("_groups").is_none() {
                        row["_groups"] = json!(limit.dropped.len());
                    }
                }
                // An earlier day with no current position can contribute to an
                // existing combined cell, but cannot introduce a new position.
                if !paired && (row["_other"] != true || !cells.contains_key(&row.to_string())) {
                    continue;
                }
                self.add(&mut cells, row, g);
            }
        }
        cells.into_values().collect()
    }

    pub(super) fn build(
        &self,
        groups: Vec<Group>,
        unmatched: Vec<Group>,
    ) -> Result<(Vec<Value>, Value), ApiErr> {
        let currency: Vec<_> = self.chart.currencies.iter().map(String::as_str).collect();
        // Reserve existing cells even for currencies we have yet to draw.
        let mut count = groups.len();
        let mut parts = BTreeMap::<String, Part>::new();
        if currency.is_empty() {
            parts.insert("[]".into(), Part::default());
        }
        for (items, paired) in [(groups, true), (unmatched, false)] {
            for g in items {
                let part = parts.entry(key(&g.row, &currency)).or_default();
                part.currency = project(&g.row, &currency);
                part.records += g.records;
                if paired {
                    part.groups.push(g)
                } else {
                    part.unmatched.push(g)
                }
            }
        }
        let mut parts: Vec<_> = parts.into_values().collect();
        parts.sort_by(|a, b| {
            b.records
                .cmp(&a.records)
                .then_with(|| by_value(&a.currency, &b.currency, &currency))
        });
        let mut rows = Vec::new();
        let mut out = json!({"totals":[],"truncated":false});
        if self.chart.layout == Bar && self.chart.entries.len() == 2 {
            out["axis_totals"] = json!([])
        }
        if self.chart.layout == Pivot {
            out["row_totals"] = json!([]);
            out["column_totals"] = json!([]);
        }
        for part in parts {
            self.partition(part, &mut rows, &mut out, &mut count)?
        }
        Ok((rows, out))
    }

    fn margins<'a>(
        &self,
        currency: &Value,
        groups: impl Iterator<Item = &'a Group>,
        fields: &[&str],
        names: &[String],
    ) -> Vec<Value> {
        // Only a position in the displayed range can have a margin.
        let returned: BTreeSet<_> = names.iter().collect();
        let mut margins = Groups::new();
        for g in groups {
            let k = key(&g.row, fields);
            if !returned.contains(&k) {
                continue;
            }
            margins
                .entry(k)
                .or_insert_with(|| {
                    Group::new(with_fields(currency, &g.row, fields), self.measures.len())
                })
                .merge(g, self.measures);
        }
        names
            .iter()
            .filter_map(|k| margins.remove(k))
            .map(|g| self.finish(g))
            .collect()
    }

    fn partition(
        &self,
        part: Part,
        rows: &mut Vec<Value>,
        out: &mut Value,
        count: &mut usize,
    ) -> Result<(), ApiErr> {
        let Part {
            currency,
            mut groups,
            unmatched,
            ..
        } = part;
        let width = self.measures.len();
        let mut total = Group::new(currency.clone(), width);
        for g in groups.iter().chain(&unmatched) {
            total.merge(g, self.measures)
        }
        if self.chart.layout == Number && groups.is_empty() {
            groups.push(Group::new(currency.clone(), width))
        }
        let total = self.finish(total);
        push(out, "totals", total.clone());
        let col = self.chart.columns.as_deref();
        let entries: Vec<_> = self.chart.entries.iter().map(String::as_str).collect();
        let (axis, series) = if let Some(col) = col {
            (
                entries
                    .iter()
                    .copied()
                    .filter(|f| *f != col)
                    .collect::<Vec<_>>(),
                vec![col],
            )
        } else {
            let (a, b) = entries.split_at(entries.len().min(1));
            (a.to_vec(), b.to_vec())
        };
        let bucket = axis.first().and_then(|g| buckets::parse(g));
        let layout = self.chart.layout;
        let limit = self.view["limit"].as_u64().map(|n| n as usize);
        let max = match layout {
            Pivot => limit.unwrap_or(100),
            Bar if bucket.is_none() => limit.unwrap_or(12),
            Donut if bucket.is_none() => limit.unwrap_or(6),
            _ => usize::MAX,
        };
        let series_max = if layout == Pivot { 50 } else { 8 };
        // Rank each dimension across all its cells before applying either limit.
        let mut axes = if axis.is_empty() {
            vec!["[]".into()]
        } else {
            self.rank(&groups, &axis, max)
        };
        let series_keys = if series.is_empty() {
            vec!["[]".into()]
        } else {
            self.rank(&groups, &series, series_max)
        };
        if layout == Pivot && series_keys.len() > 50 {
            return Err((
                422,
                "too_many_columns",
                "this pivot has more than 50 columns: narrow the range or filters".into(),
                None,
            ));
        }
        let cut = axes.len() > max;
        let folded = series_keys.len() > series_max;
        if cut || folded {
            out["truncated"] = json!(true)
        }

        let mut sums = Groups::new();
        if layout == Bar && !series.is_empty() {
            let dropped: BTreeSet<_> = axes.iter().skip(max).cloned().collect();
            for g in groups.iter().chain(&unmatched) {
                let mut row = with_fields(&currency, &g.row, &axis);
                let mut k = key(&row, &axis);
                if dropped.contains(&k) {
                    k = "other".into();
                    row[axis[0]] = Value::Null;
                    row["_other"] = json!(true);
                    row["_groups"] = json!(dropped.len());
                    row["_other_by"][axis[0]] = json!(dropped.len());
                }
                sums.entry(k)
                    .or_insert_with(|| Group::new(row, width))
                    .merge(g, self.measures);
            }
        }
        if layout == Pivot {
            let kept: BTreeSet<_> = axes.iter().take(max).cloned().collect();
            let all = groups.iter().chain(&unmatched);
            let row_totals =
                self.margins(&currency, all.clone(), &axis, &axes[..max.min(axes.len())]);
            let column_totals = self.margins(&currency, all, &series, &series_keys);
            out["row_totals"].as_array_mut().unwrap().extend(row_totals);
            out["column_totals"]
                .as_array_mut()
                .unwrap()
                .extend(column_totals);
            groups.retain(|g| kept.contains(&key(&g.row, &axis)));
        } else if cut || folded {
            let limits = [
                Limit {
                    fields: &axis,
                    dropped: axes.iter().skip(max).cloned().collect(),
                },
                Limit {
                    fields: &series,
                    dropped: series_keys.iter().skip(series_max).cloned().collect(),
                },
            ];
            groups = self.fold(groups, &unmatched, &limits);
        }
        if matches!(layout, Line | Bar) {
            if let Some((kind, field)) = bucket {
                self.fill(&mut groups, axis[0], kind, field, &currency, count)?;
                axes = self.rank(&groups, &axis, max);
            }
        }
        let positions = |names: Vec<String>| {
            names
                .into_iter()
                .enumerate()
                .map(|(i, k)| (k, i))
                .collect::<BTreeMap<_, _>>()
        };
        let axes = positions(axes);
        let series_keys = positions(series_keys);
        let position = |row: &Value, fields: &[&str], map: &BTreeMap<String, usize>| {
            if fields
                .first()
                .is_some_and(|f| row["_other_by"].get(*f).is_some())
            {
                usize::MAX
            } else {
                map.get(&key(row, fields)).copied().unwrap_or(usize::MAX)
            }
        };
        groups.sort_by_cached_key(|g| {
            (
                position(&g.row, &axis, &axes),
                position(&g.row, &series, &series_keys),
            )
        });
        if layout == Bar && !series.is_empty() {
            // A filled position has a zero total even when all its cells are empty.
            for g in &groups {
                if g.row["_other_by"].get(axis[0]).is_none() {
                    sums.entry(key(&g.row, &axis)).or_insert_with(|| {
                        Group::new(with_fields(&currency, &g.row, &axis), width)
                    });
                }
            }
            sums.retain(|k, _| k == "other" || axes.contains_key(k));
            let mut sums: Vec<_> = sums.into_values().collect();
            sums.sort_by_cached_key(|g| {
                if g.row["_other"] == true {
                    usize::MAX
                } else {
                    position(&g.row, &axis, &axes)
                }
            });
            for sum in sums {
                push(out, "axis_totals", self.finish(sum))
            }
        }
        for g in groups {
            let mut row = self.finish(g);
            if layout == Donut {
                for name in self.chart.shown(self.hidden) {
                    row["_share"][name] = match (row[name].as_f64(), total[name].as_f64()) {
                        (Some(x), Some(y)) if y != 0.0 => json!((x / y * 10000.0).round() / 100.0),
                        _ => Value::Null,
                    }
                }
            }
            rows.push(row);
        }
        Ok(())
    }

    fn fill(
        &self,
        groups: &mut Vec<Group>,
        axis: &str,
        kind: buckets::Bucket,
        field: &str,
        currency: &Value,
        group_count: &mut usize,
    ) -> Result<(), ApiErr> {
        let fields = strings(self.view, "group_by");
        let mut series = BTreeMap::new();
        let mut present = BTreeSet::new();
        let mut dates = BTreeSet::new();
        for g in groups.iter() {
            let mut row = g.row.clone();
            if let Some(label) = row
                .as_object_mut()
                .unwrap()
                .remove(axis)
                .and_then(|v| v.as_str().map(str::to_owned))
            {
                dates.insert(label);
            }
            // The number of joined series is not part of the series identity.
            let identity = key(&row, &fields);
            let k = (identity, row["_other"] == true);
            series.entry(k).or_insert(row);
            present.insert((key(&g.row, &fields), g.row["_other"] == true));
        }
        if self.chart.entries.len() == 1 {
            series.insert((key(currency, &fields), false), currency.clone());
        }
        let bounds = |name: &str| {
            calendar_day(&self.date[name], self.offset)
                .and_then(|s| calendar_date(&json!(s), "date").ok())
        };
        let (mut day, end) = match (bounds("from"), bounds("to")) {
            (Some(a), Some(b)) if self.date["field"] == field => (a, b),
            _ => {
                let Some((first, last)) = dates.first().zip(dates.last()) else {
                    return Ok(());
                };
                let start = |s: &str| {
                    kind.bounds(s)
                        .and_then(|(a, _)| calendar_date(&json!(a), "date").ok())
                        .ok_or_else(|| bad("invalid date bucket"))
                };
                (start(first)?, start(last)?)
            }
        };
        let mut count = 0;
        while day <= end {
            count += 1;
            if count > 400 {
                return Err((
                    422,
                    "too_many_buckets",
                    "this chart has more than 400 buckets: narrow the date range".into(),
                    None,
                ));
            }
            let label = kind.value(day);
            for base in series.values() {
                let mut row = base.clone();
                row[axis] = json!(label);
                if !present.contains(&(key(&row, &fields), row["_other"] == true)) {
                    check_groups(*group_count + 1).map_err(|_| {
                        (
                            422,
                            "too_many_buckets",
                            "this chart has too many groups: narrow the date range or the filters"
                                .into(),
                            None,
                        )
                    })?;
                    *group_count += 1;
                    groups.push(Group::new(row, self.measures.len()))
                }
            }
            let (_, last) = kind
                .bounds(&label)
                .ok_or_else(|| bad("invalid date bucket"))?;
            day = calendar_date(&json!(last), "date")? + 1;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Part {
    currency: Value,
    records: usize,
    groups: Vec<Group>,
    unmatched: Vec<Group>,
}

fn with_fields(base: &Value, row: &Value, fields: &[&str]) -> Value {
    let mut out = base.clone();
    for &f in fields {
        out[f] = row[f].clone()
    }
    out
}

fn push(out: &mut Value, section: &str, row: Value) {
    out[section].as_array_mut().unwrap().push(row)
}
