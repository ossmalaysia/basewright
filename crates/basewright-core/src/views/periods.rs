use super::*;
use basewright_expr::time::{civil_from_days, days_from_civil, format_datetime, month_days};
use buckets::{date, monday};

type Range = (i64, i64);

#[derive(Clone, Copy)]
enum Period {
    All,
    Days(i64),
    Week(i64),
    This(i64),
    Last(i64),
    RollingMonths(i64),
}

use Period::*;

const PERIODS: &[(&str, Period)] = &[
    ("today", Days(1)),
    ("this_week", Week(0)),
    ("last_week", Week(1)),
    ("this_month", This(1)),
    ("last_month", Last(1)),
    ("this_quarter", This(3)),
    ("last_quarter", Last(3)),
    ("this_year", This(12)),
    ("last_year", Last(12)),
    ("last_7_days", Days(7)),
    ("last_30_days", Days(30)),
    ("last_90_days", Days(90)),
    ("last_12_months", RollingMonths(12)),
    ("all", All),
];

#[derive(Clone, Copy)]
pub(crate) struct Named {
    pub(super) name: &'static str,
    period: Period,
}

pub(super) fn named(name: &str) -> Result<Named, ApiErr> {
    PERIODS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|&(name, period)| Named { name, period })
        .ok_or_else(|| {
            let names = PERIODS
                .iter()
                .map(|(key, _)| *key)
                .collect::<Vec<_>>()
                .join(", ");
            bad(format!("period must be one of: {names}"))
        })
}

fn month_start(index: i64) -> i64 {
    days_from_civil(index.div_euclid(12), index.rem_euclid(12) + 1, 1)
}

fn period(name: Named, today: i64) -> Option<Range> {
    let (y, m, _) = civil_from_days(today);
    let month = y * 12 + m - 1;
    let months = |first, n| (month_start(first), month_start(first + n) - 1);
    Some(match name.period {
        All => return None,
        Days(n) => (today - n + 1, today),
        Week(back) => {
            let start = monday(today) - 7 * back;
            (start, start + 6)
        }
        This(n) => months(month / n * n, n),
        Last(n) => months(month / n * n - n, n),
        RollingMonths(n) => months(month - n + 1, n),
    })
}

pub(super) fn configured(v: &Value) -> bool {
    v.get("period").is_some() || v.get("compare").is_some()
}

pub(super) fn check(v: &Value, error: &mut impl FnMut(String)) {
    for key in ["period", "compare"] {
        let Some(value) = v.get(key) else { continue };
        if v["layout"] == "calendar" {
            error(format!("{key} is not allowed on a calendar"));
        } else if v["date"].as_str().is_none() {
            error(format!("{key} needs date"));
        } else if key == "period" {
            if let Err(err) = named(value.as_str().unwrap_or("")) {
                error(err.2);
            }
        } else if !matches!(value.as_str(), Some("previous_year" | "previous_period")) {
            error("compare must be previous_period or previous_year".into());
        }
    }
    if configured(v) && strings(v, "filters").contains(&"period") {
        error("filters cannot declare period with period or compare".into());
    }
}

pub(crate) fn requested(v: &Value, args: &Map<String, Value>) -> Result<Option<Named>, ApiErr> {
    if strings(v, "filters").contains(&"period") {
        return Ok(None);
    }
    let explicit = args.contains_key("from") || args.contains_key("to");
    if let Some(value) = args.get("period") {
        if v["layout"] == "calendar" {
            return Err(bad("period is not allowed for a calendar"));
        }
        if v["layout"] != "dashboard" && v["date"].as_str().is_none() {
            return Err(bad("period: this view has no date field"));
        }
        if explicit {
            return Err(bad("period cannot be used with from or to"));
        }
        return named(value.as_str().unwrap_or("")).map(Some);
    }
    if explicit {
        return Ok(None);
    }
    v["period"].as_str().map(named).transpose()
}

fn today() -> i64 {
    let clock = basewright_engine::clock().unwrap();
    (clock.now_ms.div_euclid(1000) + i64::from(clock.offset_min) * 60).div_euclid(86400)
}

impl Named {
    pub(super) fn resolve(self, args: &mut Map<String, Value>) {
        if let Some((first, last)) = period(self, today()) {
            args.insert("from".into(), json!(date(first)));
            args.insert("to".into(), json!(date(last)));
        }
    }

    fn shift_days(self) -> Option<i64> {
        match self.period {
            Days(n) => Some(n),
            Week(_) => Some(7),
            _ => None,
        }
    }
}

fn earlier(day: i64, months: i64, end: bool) -> i64 {
    let (y, m, d) = civil_from_days(day);
    let first = month_start(y * 12 + m - 1 - months);
    let last = month_start(y * 12 + m - months) - 1;
    if end && d == month_days(y, m) {
        last
    } else {
        (first + d - 1).min(last)
    }
}

fn previous_year((first, last): Range) -> Range {
    (earlier(first, 12, false), earlier(last, 12, true))
}

fn previous_period((first, last): Range, full_end: i64, named: Option<Named>) -> Range {
    if let Some(days) = named.and_then(Named::shift_days) {
        return (first - days, last - days);
    }
    let (y, m, d) = civil_from_days(first);
    if d != 1 {
        return (first - (last - first + 1), first - 1);
    }
    let (year, month, _) = civil_from_days(full_end);
    let n = (year - y) * 12 + month - m + 1;
    (earlier(first, n, false), earlier(last, n, true))
}

fn bound(value: &Value, offset: i32, time: &str) -> Option<i64> {
    let s = value.as_str()?;
    if s.len() == 10 {
        return calendar_date(value, "date").ok();
    }
    let local = format_datetime(s, offset, "YYYY-MM-DD HH:mm:ss")?;
    if !local.ends_with(time) {
        return None;
    }
    calendar_date(&json!(local.get(..10)?), "date").ok()
}

pub(super) fn metadata(
    v: &Value,
    args: &Map<String, Value>,
    period: Option<&str>,
    offset: i32,
) -> Value {
    let Some(field) = v["date"].as_str() else {
        return Value::Null;
    };
    let mut out = json!({"field":field,"from":args.get("from"),"to":args.get("to")});
    if let Some(name) = period {
        out["period"] = json!(name);
    } else if configured(v) {
        for (key, time) in [("from", "00:00:00"), ("to", "23:59:59")] {
            if let Some(day) = bound(&out[key], offset, time) {
                out[key] = json!(date(day));
            }
        }
    }
    out
}

pub(super) struct Comparison<'a> {
    field: &'a str,
    current: Range,
    previous: Range,
    cutoff: Option<String>,
}

impl<'a> Comparison<'a> {
    pub(super) fn new(
        v: &'a Value,
        args: &Map<String, Value>,
        offset: i32,
        named: Option<Named>,
    ) -> Option<Self> {
        let mode = v["compare"].as_str()?;
        let first = bound(args.get("from")?, offset, "00:00:00")?;
        let last = bound(args.get("to")?, offset, "23:59:59")?;
        if first > last {
            return None;
        }
        let today = today();
        let cutoff = (first <= today && today < last).then(|| date(today));
        let span = (first, if cutoff.is_some() { today } else { last });
        let previous = match mode {
            "previous_year" => previous_year(span),
            "previous_period" => previous_period(span, last, named),
            _ => return None,
        };
        if civil_from_days(previous.0).0 < 1 {
            return None;
        }
        Some(Self {
            field: v["date"].as_str()?,
            current: (first, last),
            previous,
            cutoff,
        })
    }

    pub(super) fn cutoff(&self) -> Option<(&str, &str)> {
        self.cutoff.as_deref().map(|end| (self.field, end))
    }

    pub(super) fn query(&self, base: String) -> String {
        url::form_urlencoded::Serializer::new(base)
            .append_pair(&format!("{}.from", self.field), &date(self.previous.0))
            .append_pair(&format!("{}.to", self.field), &date(self.previous.1))
            .finish()
    }

    pub(super) fn info(&self, mode: &Value) -> Value {
        json!({"to":mode,"from":date(self.previous.0),"to_date":date(self.previous.1)})
    }

    pub(super) fn merge(
        &self,
        groups: &[&str],
        current: &mut Totals,
        earlier: Totals,
        width: usize,
    ) {
        current.hidden.extend(earlier.hidden);
        for mut group in earlier.rows.into_values() {
            // Margins still include days beyond the end of a shorter month.
            if !self.align(groups, &mut group.row) {
                let mut unmatched = Group::new(group.row, width);
                unmatched.previous = Some(group.totals);
                current.unmatched.push(unmatched);
                continue;
            }
            let keys: Vec<_> = groups.iter().map(|g| &group.row[*g]).collect();
            let key = serde_json::to_string(&keys).unwrap();
            current
                .rows
                .entry(key)
                .or_insert_with(|| Group::new(group.row, width))
                .previous = Some(group.totals);
        }
    }

    fn align(&self, groups: &[&str], row: &mut Value) -> bool {
        let mut paired = true;
        for &g in groups {
            if let Some((kind, f)) = buckets::parse(g) {
                if f == self.field {
                    let Some(label) = row[g].as_str().and_then(|s| {
                        kind.align(s, self.previous.0, self.current.0, self.current.1)
                    }) else {
                        paired = false;
                        continue;
                    };
                    row[g] = json!(label);
                }
            }
        }
        paired
    }
}
