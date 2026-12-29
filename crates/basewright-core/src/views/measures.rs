use super::*;

enum Op {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Divide {
        left: usize,
        right: usize,
        percent: bool,
    },
}

pub(super) struct Measure {
    pub(super) name: String,
    op: Op,
    field: Option<String>,
    condition: Option<Expr>,
    pub(super) paths: Vec<Vec<String>>,
    currency: Option<(&'static str, String)>,
    money: bool,
}

pub(crate) fn condition(of: &str) -> Option<&str> {
    match function_parts(of)? {
        ("count", args) if !args.is_empty() => Some(args),
        ("sum", args) => args.split_once(',').map(|(_, expr)| expr.trim()),
        _ => None,
    }
}

impl Measure {
    fn parse(
        c: &Value,
        e: &Value,
        name: &str,
        s: &str,
        ad_hoc: bool,
        names: &BTreeMap<&str, usize>,
    ) -> Result<Self, String> {
        const FORMS: &str =
            "expected count(), sum(f), avg(f), min(f), max(f), ratio(a, b) or percent(a, b)";
        let (fun, args) = function_parts(s).ok_or(FORMS)?;
        let (op, field, condition) = match fun {
            "count" => (Op::Count, None, condition(s)),
            "sum" => {
                let expr = condition(s);
                let f = args.split_once(',').map_or(args, |(field, _)| field.trim());
                (Op::Sum, Some(f), expr)
            }
            "avg" => (Op::Avg, Some(args), None),
            "min" => (Op::Min, Some(args), None),
            "max" => (Op::Max, Some(args), None),
            "ratio" | "percent" => {
                let (a, b) = args.split_once(',').ok_or("needs two measure names")?;
                let (a, b) = (a.trim(), b.trim());
                if !valid_name(a) || !valid_name(b) {
                    return Err("needs two measure names".into());
                }
                let index = |key: &str| {
                    if key == name {
                        return Err("cannot divide by or refer to itself".to_owned());
                    }
                    names
                        .get(key)
                        .copied()
                        .ok_or_else(|| format!("unknown measure `{key}`"))
                };
                (
                    Op::Divide {
                        left: index(a)?,
                        right: index(b)?,
                        percent: fun == "percent",
                    },
                    None,
                    None,
                )
            }
            _ => return Err(FORMS.into()),
        };
        if ad_hoc && condition.is_some() {
            return Err("expressions are only for views in the contract".into());
        }
        let condition = condition
            .map(basewright_expr::parse)
            .transpose()
            .map_err(|err| format!("expression: {err}"))?;
        let mut paths = condition
            .as_ref()
            .map(basewright_expr::paths)
            .unwrap_or_default();
        for path in &paths {
            if !matches!(path.as_slice(), [key] if own(e,key)) {
                return Err(format!(
                    "expression: `{}` is not an own field",
                    path.join(".")
                ));
            }
        }
        let money = field.is_some_and(|f| typ(e, f) == Some("money"));
        let mut currency = None;
        if let Some(f) = field {
            paths.push(vec![f.into()]);
            if money {
                currency = match super::field(e, f).and_then(|d| d["currency"].as_str()) {
                    Some(key) if own(e, key) => {
                        paths.push(vec![key.into()]);
                        Some(("currency_field", key.into()))
                    }
                    Some(code) => Some(("currency", code.into())),
                    None => c["app"]["currency"]
                        .as_str()
                        .map(|code| ("currency", code.into())),
                };
            }
        }
        Ok(Self {
            name: name.into(),
            op,
            field: field.map(String::from),
            condition,
            paths,
            currency,
            money,
        })
    }

    pub(super) fn legacy(&self) -> bool {
        self.condition.is_none() && matches!(self.op, Op::Count | Op::Sum)
    }

    pub(super) fn check(
        &self,
        e: &Value,
        groups: &[&str],
        pins: &BTreeSet<String>,
        expr: Option<&Expr>,
        ad_hoc: bool,
    ) -> Result<(), String> {
        let Some(f) = self.field.as_deref() else {
            return Ok(());
        };
        if !own(e, f) || !matches!(typ(e, f), Some("money" | "number")) {
            return Err(
                "count() counts records. sum, avg, min and max need an own field of type number or money"
                    .into(),
            );
        }
        if let Some(("currency_field", currency)) = &self.currency {
            if !groups.contains(&currency.as_str())
                && !pins.contains(currency)
                && expr.and_then(|x| pinned(x, currency)).is_none()
            {
                if ad_hoc {
                    return Err("different currencies: group by the currency field or use an equality filter on it".into());
                }
                if matches!(self.op, Op::Sum) {
                    return Err(format!(
                        "adds up {f} in different currencies: add {currency} to group_by"
                    ));
                }
                return Err(format!(
                    "compares {f} in different currencies: add {currency} to group_by"
                ));
            }
        }
        Ok(())
    }

    fn parts(&self) -> Option<(usize, usize)> {
        match &self.op {
            Op::Divide { left, right, .. } => Some((*left, *right)),
            _ => None,
        }
    }

    pub(super) fn stackable(&self) -> bool {
        matches!(self.op, Op::Count | Op::Sum)
    }

    pub(super) fn currency_field(&self) -> Option<&str> {
        self.currency
            .as_ref()
            .and_then(|(k, f)| (*k == "currency_field").then_some(f.as_str()))
    }

    pub(super) fn kind(&self) -> &'static str {
        match self.op {
            Op::Count => "count",
            Op::Divide { percent: true, .. } => "percent",
            _ if self.money => "money",
            _ => "number",
        }
    }
}

pub(super) fn parse(
    c: &Value,
    v: &Value,
    hidden: Option<&BTreeSet<String>>,
) -> Result<Vec<Measure>, ApiErr> {
    let e = &c["entities"][v["on"].as_str().unwrap_or("")];
    let Some(entries) = v["measures"].as_object() else {
        return Ok(vec![]);
    };
    let names = entries
        .keys()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();
    let mut measures = Vec::new();
    for (name, of) in entries {
        let m = Measure::parse(
            c,
            e,
            name,
            of.as_str().unwrap_or(""),
            hidden.is_some(),
            &names,
        )
        .map_err(|err| bad(format!("{name}: {err}")))?;
        if let (Some(hidden), Some(f)) = (hidden, m.field.as_deref()) {
            if !own(e, f) || m.paths.iter().any(|path| hidden.contains(&path[0])) {
                return Err(unknown(f));
            }
        }
        measures.push(m);
    }
    resolve(&mut measures).map_err(bad)?;
    Ok(measures)
}

fn resolve(measures: &mut [Measure]) -> Result<(), String> {
    for i in 0..measures.len() {
        let m = &measures[i];
        let Some((a, b)) = m.parts() else { continue };
        let (left, right) = (&measures[a], &measures[b]);
        if left.parts().is_some() || right.parts().is_some() {
            return Err(format!(
                "{} cannot use a ratio or percent as a part",
                m.name
            ));
        }
        if left.money && right.money && left.currency != right.currency {
            return Err(format!(
                "{}: money measures must use the same fixed currency or the same currency field",
                m.name
            ));
        }
        let currency = left.currency.clone();
        let money = left.money && !right.money;
        measures[i].money = money;
        measures[i].currency = currency;
    }
    Ok(())
}

pub(super) fn hide_parts(measures: &[Measure], hidden: &mut BTreeSet<String>) {
    for m in measures {
        if m.parts().is_some_and(|(a, b)| {
            hidden.contains(&measures[a].name) || hidden.contains(&measures[b].name)
        }) {
            hidden.insert(m.name.clone());
        }
    }
}

pub(super) fn meta(v: &Value, measures: &[Measure], hidden: &BTreeSet<String>, actor: &Actor) -> Vec<Value> {
    let visible = measures.iter().filter(|m| actor.external.is_none() || !hidden.contains(&m.name));
    let typed = new_settings(v, visible.clone());
    let condition = v["layout"]
        .as_str()
        .and_then(|_| v["where"].as_str())
        .and_then(|s| basewright_expr::parse(s).ok());
    visible
        .map(|m| {
            let mut item = json!({"name":m.name});
            if hidden.contains(&m.name) {
                item["hidden"] = json!(true);
                return item;
            }
            item["of"] = v["measures"][&m.name].clone();
            if v.get("compare").is_some() && m.kind() == "percent" {
                item["change"] = json!("points");
            }
            if typed {
                item["type"] = json!(m.kind());
                if m.kind() == "money" {
                    if let Some((key, value)) = &m.currency {
                        item[*key] = json!(value);
                        if *key == "currency_field" {
                            if let Some(code) = condition.as_ref().and_then(|expr| pinned(expr, value)) {
                                item["currency"] = json!(code);
                            }
                        }
                    }
                }
            }
            item
        })
        .collect()
}

#[derive(Default, Clone)]
pub(super) struct Total {
    count: usize,
    empty: usize,
    cents: i64,
    // Division and averages use the original values, even when sum displays cents.
    sum: f64,
    extreme: Value,
}

impl Total {
    fn add(&mut self, m: &Measure, e: &Value, row: &Value) {
        if m.parts().is_some() || !matches_where(m.condition.as_ref(), e, row) {
            return;
        }
        if let Some(f) = &m.field {
            let Some(n) = row[f].as_f64() else {
                self.empty += 1;
                return;
            };
            self.sum += n;
            match m.op {
                Op::Sum => self.cents = self.cents.saturating_add((n * 100.0).round() as i64),
                Op::Min | Op::Max
                    if self.extreme.is_null()
                        || cmp(&row[f], &self.extreme, matches!(m.op, Op::Max)).is_lt() =>
                {
                    self.extreme = row[f].clone()
                }
                _ => {}
            }
        }
        self.count += 1;
    }

    fn merge(&mut self, other: &Self, m: &Measure) {
        self.count += other.count;
        self.empty += other.empty;
        self.cents = self.cents.saturating_add(other.cents);
        self.sum += other.sum;
        if cmp(&other.extreme, &self.extreme, matches!(m.op, Op::Max)).is_lt() {
            self.extreme = other.extreme.clone();
        }
    }

    fn raw(&self, m: &Measure) -> Option<f64> {
        match m.op {
            Op::Count => Some(self.count as f64),
            Op::Sum => Some(self.sum),
            _ if self.count == 0 => None,
            Op::Avg => Some(self.sum / self.count as f64),
            Op::Min | Op::Max => self.extreme.as_f64(),
            Op::Divide { .. } => None,
        }
    }
}

fn rounded(n: f64, scale: f64) -> Value {
    let value = (n * scale).round() / scale;
    json!(if value == 0.0 { 0.0 } else { value })
}

impl Group {
    pub(super) fn new(row: Value, width: usize) -> Self {
        Self {
            row,
            totals: vec![Total::default(); width],
            records: 0,
            through_today: None,
            previous: None,
        }
    }

    pub(super) fn add(
        &mut self,
        e: &Value,
        row: &Value,
        measures: &[Measure],
        hidden: &BTreeSet<String>,
        through_today: Option<bool>,
    ) {
        let add = |values: &mut [Total]| {
            for (m, total) in measures.iter().zip(values) {
                if !hidden.contains(&m.name) {
                    total.add(m, e, row);
                }
            }
        };
        self.records += 1;
        add(&mut self.totals);
        // A future-only group compares as empty through today.
        if let Some(included) = through_today {
            let partial = self
                .through_today
                .get_or_insert_with(|| vec![Total::default(); measures.len()]);
            if included {
                add(partial)
            }
        }
    }

    pub(super) fn merge(&mut self, other: &Self, measures: &[Measure]) {
        let merge = |dest: &mut [Total], src: &[Total]| {
            for ((a, b), m) in dest.iter_mut().zip(src).zip(measures) {
                a.merge(b, m);
            }
        };
        self.records += other.records;
        merge(&mut self.totals, &other.totals);
        for (dest, src) in [
            (&mut self.previous, &other.previous),
            (&mut self.through_today, &other.through_today),
        ] {
            if let Some(values) = src {
                merge(
                    dest.get_or_insert_with(|| vec![Total::default(); measures.len()]),
                    values,
                );
            }
        }
    }

    pub(super) fn figure(&self, i: usize, measures: &[Measure]) -> Value {
        measures[i].value(i, &self.totals, measures)
    }

    pub(super) fn finish(
        mut self,
        measures: &[Measure],
        hidden: &BTreeSet<String>,
        compare: bool,
    ) -> Value {
        let mut values = Map::new();
        let mut changes = Map::new();
        let mut compared = Map::new();
        if compare {
            self.previous
                .get_or_insert_with(|| vec![Total::default(); measures.len()]);
        }
        for (i, m) in measures.iter().enumerate() {
            if hidden.contains(&m.name) {
                continue;
            }
            let current = m.value(i, &self.totals, measures);
            if let Some(previous) = &self.previous {
                let earlier = m.value(i, previous, measures);
                let partial = self
                    .through_today
                    .as_ref()
                    .map(|totals| m.value(i, totals, measures));
                if let Some(value) = partial.as_ref().filter(|x| **x != current) {
                    compared.insert(m.name.clone(), value.clone());
                }
                changes.insert(
                    m.name.clone(),
                    m.change(partial.as_ref().unwrap_or(&current), &earlier),
                );
                values.insert(m.name.clone(), earlier);
            }
            self.row[&m.name] = current;
            self.row[format!("{}_empty", m.name)] = json!(self.totals[i].empty);
        }
        if !compared.is_empty() {
            self.row["_compared"] = Value::Object(compared);
        }
        if compare {
            self.row["_previous"] = Value::Object(values);
            self.row["_change"] = Value::Object(changes);
        }
        self.row
    }
}

impl Measure {
    fn change(&self, current: &Value, previous: &Value) -> Value {
        let (Some(a), Some(b)) = (current.as_f64(), previous.as_f64()) else {
            return Value::Null;
        };
        let delta = if matches!(self.op, Op::Divide { percent: true, .. }) {
            a - b
        } else if b == 0.0 {
            return Value::Null;
        } else {
            (a - b) / b.abs() * 100.0
        };
        rounded(delta, 100.0)
    }

    fn value(&self, index: usize, totals: &[Total], measures: &[Measure]) -> Value {
        let t = &totals[index];
        let part = |i: usize| totals[i].raw(&measures[i]);
        match &self.op {
            Op::Count => json!(t.count),
            Op::Sum => json!(t.cents as f64 / 100.0),
            Op::Avg => t
                .raw(self)
                .map(|x| rounded(x, if self.money { 100.0 } else { 10000.0 }))
                .unwrap_or_default(),
            Op::Min | Op::Max => t.extreme.clone(),
            Op::Divide {
                left,
                right,
                percent,
            } => match (part(*left), part(*right)) {
                (Some(a), Some(b)) if b != 0.0 => {
                    if *percent {
                        rounded(a / b * 100.0, 100.0)
                    } else {
                        rounded(a / b, 10000.0)
                    }
                }
                _ => Value::Null,
            },
        }
    }
}
