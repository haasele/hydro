//! Shared numeric argument views used by migrated module groups.

use super::super::*;

/// Whether `code` falls inside the inclusive interval `[low, high]`.
pub(crate) fn range(code: Option<i64>, low: i64, high: i64) -> bool {
    code.is_some_and(|code| code >= low && code <= high)
}

/// Numeric view of a `math` argument.
///
/// CPython converts through `float`: ints, bools and floats are accepted
/// directly, a `BigInt` becomes the nearest `double` (raising `OverflowError`
/// when it is out of range), and every other object may provide `__float__` or
/// `__index__` (`Decimal`, `Fraction`, `numbers.Real`).
pub(crate) fn number(v: i64) -> Result<f64, i64> {
    match value::num_of(v) {
        Some(Num::Int(i)) => return Ok(i as f64),
        Some(Num::Float(f)) => return Ok(f),
        None => {}
    }
    if let Some(n) = value::as_bigint(v) {
        return match value::bigint_to_f64(n) {
            Some(f) => Ok(f),
            None => Err(exc::raise_with_message(
                OVERFLOW_ERROR,
                "int too large to convert to float",
            )),
        };
    }
    for name in ["__float__", "__index__"] {
        let result = crate::methods::call(v, name.as_ptr(), name.len(), 0, std::ptr::null());
        if exc::pending() {
            if exc::pending_tag() == i64::from(exc::ATTRIBUTE_ERROR) {
                exc::clear();
                continue;
            }
            return Err(value::NONE);
        }
        if let Some(f) = value::as_float(result) {
            return Ok(f);
        }
        if let Some(i) = value::as_integer(result) {
            return Ok(i as f64);
        }
        if let Some(n) = value::as_bigint(result) {
            return match value::bigint_to_f64(n) {
                Some(f) => Ok(f),
                None => Err(exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "int too large to convert to float",
                )),
            };
        }
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{name} returned non-float (type {})",
                value::type_name(result)
            ),
        ));
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!("must be real number, not {}", value::type_name(v)),
    ))
}
