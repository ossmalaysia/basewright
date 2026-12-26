use super::*;
use basewright_expr::time::{civil_from_days, days_from_civil, month_days};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Bucket {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

use Bucket::*;
const BUCKETS: [(&str, Bucket); 5] = [
    ("day", Day),
    ("week", Week),
    ("month", Month),
    ("quarter", Quarter),
    ("year", Year),
];

pub(super) fn parse(entry: &str) -> Option<(Bucket, &str)> {
    let (name, field) = function_parts(entry)?;
    BUCKETS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, kind)| (*kind, field))
}

pub(super) fn monday(day: i64) -> i64 {
    day - (day + 3).rem_euclid(7)
}

fn week_one(year: i64) -> i64 {
    monday(days_from_civil(year, 1, 4))
}

pub(super) fn date(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

impl Bucket {
    pub(super) fn new_setting(self) -> bool {
        !matches!(self, Day | Month)
    }

    // Align the buckets containing the two starts, including partial weeks.
    pub(super) fn align(self, value: &str, start: i64, target: i64, end: i64) -> Option<String> {
        let (first, _) = self.bounds(value)?;
        let day = calendar_date(&json!(first), "date").ok()?;
        let aligned = match self {
            Day => target + day - start,
            Week => monday(target) + day - monday(start),
            Month | Quarter | Year => {
                let width = match self {
                    Month => 1,
                    Quarter => 3,
                    _ => 12,
                };
                let index = |day| {
                    let (y, m, _) = civil_from_days(day);
                    (12 * y + m - 1) / width
                };
                let month = (index(target) + index(day) - index(start)) * width;
                days_from_civil(month / 12, month % 12 + 1, 1)
            }
        };
        (aligned <= end).then(|| self.value(aligned))
    }

    pub(super) fn value(self, day: i64) -> String {
        let (y, m, _) = civil_from_days(day);
        match self {
            Day => date(day),
            Week => {
                // Thursday belongs to the ISO week-year.
                let year = civil_from_days(monday(day) + 3).0;
                let week = (day - week_one(year)) / 7 + 1;
                format!("{year:04}-W{week:02}")
            }
            Month => format!("{y:04}-{m:02}"),
            Quarter => format!("{y:04}-Q{}", (m - 1) / 3 + 1),
            Year => format!("{y:04}"),
        }
    }

    pub(super) fn local(self, value: &Value, offset: i32) -> Value {
        let Some(s) = calendar_day(value, offset) else {
            return Value::Null;
        };
        let Ok(day) = calendar_date(&json!(s), "date") else {
            return Value::Null;
        };
        json!(self.value(day))
    }

    pub(super) fn bounds(self, value: &str) -> Option<(String, String)> {
        let year = value.get(..4)?;
        if year == "0000" || !year.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let y: i64 = year.parse().ok()?;
        let part = |start| value.get(start..)?.parse::<u8>().ok().map(i64::from);
        let (first, last) = match self {
            Day => {
                let day = calendar_date(&json!(value), "date").ok()?;
                (day, day)
            }
            Week => {
                let w = part(6)?;
                if !(1..=53).contains(&w) {
                    return None;
                }
                let start = week_one(y) + (w - 1) * 7;
                (start, start + 6)
            }
            Month => {
                let m = part(5)?;
                if !(1..=12).contains(&m) {
                    return None;
                }
                (
                    days_from_civil(y, m, 1),
                    days_from_civil(y, m, month_days(y, m)),
                )
            }
            Quarter => {
                let q = part(6)?;
                if !(1..=4).contains(&q) {
                    return None;
                }
                (
                    days_from_civil(y, 3 * q - 2, 1),
                    days_from_civil(y, 3 * q, month_days(y, 3 * q)),
                )
            }
            Year => (days_from_civil(y, 1, 1), days_from_civil(y, 12, 31)),
        };
        (self.value(first) == value).then(|| (date(first), date(last)))
    }
}
