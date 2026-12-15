//! Integer-unit arithmetic and threshold tables. Keep the intermediate
//! product out of the floating point path, even when it exceeds 2^53.
use super::{err, json, ExprError, Value};

const MAX: i128 = (1 << 53) - 1;

fn integer(value: &Value) -> Result<i128, ExprError> {
    // JSON fields can contain 1.0 as well as 1. Every integer in this
    // range is exactly representable on both the server and the client.
    let n = value.as_f64().filter(|v| v.fract() == 0.0 && v.abs() <= MAX as f64)
        .ok_or_else(|| ExprError("round_ratio() requires safe integer units".into()))?;
    Ok(n as i128)
}

pub(super) fn round_ratio(a: &[Value]) -> Result<Value, ExprError> {
    let [value, multiplier, divisor, mode] = a else {
        return err("round_ratio() takes 4 arguments");
    };
    if value.is_null() || multiplier.is_null() || divisor.is_null() {
        return Ok(Value::Null);
    }
    let d = integer(divisor)?;
    if d <= 0 {
        return err("round_ratio() requires a positive divisor");
    }
    let n = integer(value)? * integer(multiplier)?;
    let q = n / d;
    let remainder = (n % d).abs();
    let increment = match mode.as_str() {
        Some("half_even") => 2 * remainder > d || (2 * remainder == d && q % 2 != 0),
        Some("half_away") => 2 * remainder >= d,
        Some("floor") => n < 0 && remainder != 0,
        Some("ceil") => n > 0 && remainder != 0,
        Some("truncate") => false,
        _ => return err("round_ratio() expects half_even, half_away, floor, ceil or truncate"),
    };
    let result = if increment { q + n.signum() } else { q };
    if result.abs() > MAX {
        return err("round_ratio() result exceeds the safe integer range");
    }
    Ok(json!(result as i64))
}

/// Match the greatest inclusive lower bound at or below the input.
/// Validate the entire table so an invalid tail cannot silently change
/// the result when the key passes a threshold.
pub(super) fn step_value(a: &[Value]) -> Result<Value, ExprError> {
    let [key, Value::Array(rows)] = a else {
        return err("step_value() needs a key and a list of [threshold, value] pairs");
    };
    if key.is_null() { return Ok(Value::Null) }
    if rows.is_empty() { return err("step_value() needs at least one threshold") }
    let bound = |v: &Value| {
        if key.is_number() {
            v.as_f64()
        } else {
            v.as_str().and_then(super::time::plain_day).map(|d| d as f64)
        }.ok_or_else(|| ExprError("step_value() keys must all be numbers or all be YYYY-MM-DD dates".into()))
    };
    let target = bound(key)?;
    let mut previous = None;
    let mut found = None;
    for row in rows {
        let Some([threshold, value]) = row.as_array().map(Vec::as_slice) else {
            return err("step_value() expects [threshold, value] pairs");
        };
        let current = bound(threshold)?;
        if previous.is_some_and(|p| current <= p) {
            return err("step_value() thresholds must increase strictly");
        }
        if current <= target { found = Some(value) }
        previous = Some(current);
    }
    Ok(found.cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{eval, parse};

    fn run(src: &str) -> Result<Value, ExprError> {
        eval(&parse(src)?, &json!({}))
    }

    #[test]
    fn ratio_uses_a_wide_product_and_explicit_rounding() {
        assert_eq!(run("round_ratio(8100000000000001, 8000000000000000, 8000000000000000, 'half_even')").unwrap(), json!(8100000000000001_i64));
        for (n, mode, expected) in [(5,"half_even",2), (7,"half_even",4), (-5,"half_even",-2),
            (-7,"half_even",-4), (-5,"half_away",-3), (5,"half_away",3), (-5,"floor",-3),
            (-5,"ceil",-2), (-5,"truncate",-2), (5,"ceil",3), (4,"ceil",2)] {
            assert_eq!(run(&format!("round_ratio({n}, 1, 2, '{mode}')")).unwrap(), json!(expected));
        }
        for args in ["1,2,0,'floor'", "1,1,2,'other'", "1.25,2,4,'ceil'", "9007199254740991,2,1,'ceil'"] {
            assert!(run(&format!("round_ratio({args})")).is_err());
        }
        assert_eq!(run("round_ratio(null,2,1,'ceil')").unwrap(), Value::Null);
        assert!(parse("round_ratio(1,2,3)").is_err());
    }

    #[test]
    fn tables_are_inclusive_and_check_order_types_and_dates() {
        assert_eq!(run("step_value(10, [[0,'low'],[10,'higher']])").unwrap(), json!("higher"));
        assert_eq!(run("step_value(3, [[5,10]])").unwrap(), Value::Null);
        assert_eq!(run("step_value('2028-02-29', [['2028-01-01',2],['2028-03-01',4]])").unwrap(), json!(2));
        assert_eq!(run("round_ratio(100,step_value(4,[[0,5],[3,7]]),100,'ceil')").unwrap(), json!(7));
        for src in ["step_value(1, [[0,1],[2,2],[2,3]])", "step_value(1, [[0,1],[-1,2]])",
            "step_value(1, [['2026-01-01',1]])","step_value('2026-02-29', [['2026-01-01',1]])",
            "step_value(1, [2])", "step_value(1, [])", "step_value(1)"] {
            assert!(run(src).is_err(), "{src}");
        }
    }
}
