//! Shared numeric argument views used by migrated module groups.

use super::super::*;

/// Whether `code` falls inside the inclusive interval `[low, high]`.
pub(crate) fn range(code: Option<i64>, low: i64, high: i64) -> bool {
    code.is_some_and(|code| code >= low && code <= high)
}

/// Numeric view of a `math` argument: int, bool and float are accepted.
pub(crate) fn number(v: i64) -> Result<f64, i64> {
    match value::num_of(v) {
        Some(Num::Int(i)) => Ok(i as f64),
        Some(Num::Float(f)) => Ok(f),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("must be real number, not {}", value::type_name(v)),
        )),
    }
}
