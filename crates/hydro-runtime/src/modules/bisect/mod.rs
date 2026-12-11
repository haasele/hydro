//! `bisect` / `_bisect`: binary search and insertion over lists.
//!
//! Semantics follow the Hydro compatibility contract: `lo`/`hi` are normalised
//! like list slice bounds (negative offsets count from the end, then clamp to
//! `0..=len`), and the `key` callable is applied to the list elements but not
//! to the searched value. Comparisons go through `ops::binop`, so ordering
//! errors propagate unchanged.

use super::ModuleDef;

use crate::exc::{self, TYPE_ERROR};
use crate::value::{self, NONE};
use crate::{builtins, ops};

/// Normalises one `lo`/`hi` bound the way CPython list slice bounds behave.
fn normalize_bound(raw: i64, len: usize) -> usize {
    // `Vec` lengths never exceed `isize::MAX`, so the conversion fits.
    let len = len as i64;
    if raw < 0 {
        return 0;
    }
    raw.clamp(0, len) as usize
}

/// `lo=None` defaults to 0; `hi=None` defaults to the list length.
fn bound(argument: i64, len: usize, default: usize, name: &str) -> Result<usize, i64> {
    if argument == NONE {
        return Ok(default);
    }
    let Some(raw) = value::as_integer(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{name} must be an integer, not {}",
                value::type_name(argument)
            ),
        ));
    };
    if raw < 0 {
        return Err(exc::raise_with_message(
            exc::VALUE_ERROR,
            &format!("{name} must be non-negative"),
        ));
    }
    Ok(normalize_bound(raw, len))
}

fn sequence_len(sequence: i64) -> Result<usize, i64> {
    let length = builtins::len(sequence);
    if exc::pending() {
        return Err(length);
    }
    value::as_integer(length)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| exc::raise_with_message(TYPE_ERROR, "sequence length is invalid"))
}

fn sequence_item(sequence: i64, index: usize) -> Result<i64, i64> {
    // Indices beyond the tagged-immediate range (e.g. searching a `range`
    // near `sys.maxsize`) must still be real integers, never `None`.
    let index = ops::int_result(index as i64);
    let item = crate::container::subscript(sequence, index);
    if exc::pending() {
        Err(item)
    } else {
        Ok(item)
    }
}

fn sequence_insert(sequence: i64, position: usize, value_arg: i64) -> i64 {
    let position = ops::int_result(position as i64);
    let result = crate::methods::call(
        sequence,
        b"insert".as_ptr(),
        6,
        2,
        [position, value_arg].as_ptr(),
    );
    if exc::pending() {
        result
    } else {
        NONE
    }
}

fn callable_key(argument: i64) -> Result<(), i64> {
    if argument == NONE
        || value::as_function(argument).is_some()
        || value::as_class(argument).is_some()
        || value::as_ext_function(argument).is_some()
        || crate::modules::extension::ext_object_is_callable(argument)
    {
        return Ok(());
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!("key must be callable, not {}", value::type_name(argument)),
    ))
}

/// `a < b` (or the requested relational operator) with pending exceptions
/// surfaced as `Err`.
fn compare(op: u32, a: i64, b: i64) -> Result<bool, i64> {
    let result = ops::binop(op, a, b);
    if exc::pending() {
        Err(result)
    } else {
        Ok(value::truthy(result))
    }
}

/// Applies `key` to a list element; `None` means the element itself.
fn keyed(key: i64, item: i64) -> Result<i64, i64> {
    if key == NONE {
        return Ok(item);
    }
    let arguments = [item];
    let result = builtins::call(key, 1, arguments.as_ptr());
    if exc::pending() {
        Err(result)
    } else {
        Ok(result)
    }
}

/// Computes the insertion position; `right` selects `bisect_right`
/// (elements equal to `x` stay to its left).
fn bisect_index(
    sequence: i64,
    x: i64,
    lo: usize,
    hi: usize,
    key: i64,
    right: bool,
) -> Result<usize, i64> {
    let length = sequence_len(sequence)?;
    let mut lo = lo.min(length);
    let mut hi = hi.min(length);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let middle = keyed(key, sequence_item(sequence, mid)?)?;
        if right {
            // `bisect_right`: x < middle -> search left, otherwise right.
            if compare(ops::OP_LT, x, middle)? {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        } else {
            // `bisect_left`: middle < x -> search right, otherwise left.
            if compare(ops::OP_LT, middle, x)? {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
    }
    Ok(lo)
}

/// `bisect_left(a, x, lo=0, hi=len(a), key=None)`.
fn bisect_left(args: &[i64]) -> i64 {
    search(args, false)
}

/// `bisect_right(a, x, lo=0, hi=len(a), key=None)` (also `bisect`).
fn bisect_right(args: &[i64]) -> i64 {
    search(args, true)
}

fn search(args: &[i64], right: bool) -> i64 {
    let Some(&list_value) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "bisect() missing required argument 'a'");
    };
    let Some(&x) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "bisect() missing required argument 'x'");
    };
    let length = match sequence_len(list_value) {
        Ok(length) => length,
        Err(error) => return error,
    };
    let lo = match bound(args.get(2).copied().unwrap_or(NONE), length, 0, "lo") {
        Ok(lo) => lo,
        Err(error) => return error,
    };
    let hi = match bound(args.get(3).copied().unwrap_or(NONE), length, length, "hi") {
        Ok(hi) => hi,
        Err(error) => return error,
    };
    let key = args.get(4).copied().unwrap_or(NONE);
    if let Err(error) = callable_key(key) {
        return error;
    }
    match bisect_index(list_value, x, lo, hi, key, right) {
        Ok(position) => ops::int_result(position as i64),
        Err(error) => error,
    }
}

/// `insort_left(a, x, lo=0, hi=len(a), key=None)` and `insort_right`
/// (`insort`).
fn insort(args: &[i64], right: bool) -> i64 {
    let Some(&list_value) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "insort() missing required argument 'a'");
    };
    let Some(&x) = args.get(1) else {
        return exc::raise_with_message(TYPE_ERROR, "insort() missing required argument 'x'");
    };
    let length = match sequence_len(list_value) {
        Ok(length) => length,
        Err(error) => return error,
    };
    let lo = match bound(args.get(2).copied().unwrap_or(NONE), length, 0, "lo") {
        Ok(lo) => lo,
        Err(error) => return error,
    };
    let hi = match bound(args.get(3).copied().unwrap_or(NONE), length, length, "hi") {
        Ok(hi) => hi,
        Err(error) => return error,
    };
    let key = args.get(4).copied().unwrap_or(NONE);
    if let Err(error) = callable_key(key) {
        return error;
    }
    // CPython's `insort*` applies the key to the inserted value before the
    // search (`bisect_right(a, key(x), ..., key=key)`); `bisect*` does not.
    let search_x = match keyed(key, x) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let position = match bisect_index(list_value, search_x, lo, hi, key, right) {
        Ok(position) => position,
        Err(error) => return error,
    };
    sequence_insert(list_value, position, x)
}

/// Canonical alias values: `bisect`/`insort` are the same objects as their
/// `_right` spellings in CPython.
pub(crate) fn function_value(name: &str) -> i64 {
    let canonical: &'static str = match name {
        "bisect" | "bisect_right" => "bisect",
        "insort" | "insort_right" => "insort",
        "bisect_left" => "bisect_left",
        "insort_left" => "insort_left",
        _ => return NONE,
    };
    let key = format!("bisect.fn.{canonical}");
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return cached;
    }
    let function = value::native_function_new("bisect", canonical, usize::MAX);
    crate::core::globals::registry_set(&key, function);
    function
}

/// Keyword-aware call. `call_native_kw` has already placed declared names in
/// their positional slots; any remaining name is an unknown keyword.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    call(function, args)
}

/// Dispatches `module.function(...)` calls for `bisect` and `_bisect`.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "bisect_left" => bisect_left(args),
        "bisect_right" | "bisect" => bisect_right(args),
        "insort_left" => insort(args, false),
        "insort_right" | "insort" => insort(args, true),
        _ => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("module 'bisect' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    getattr: Some(attribute),
    ..ModuleDef::EMPTY
};

/// Materialises the canonical native function values `bisect` exposes.
/// Returns `None` for names that are not function-valued members so the
/// shared dispatcher can fall through to the central spec.
fn attribute(name: &str) -> Option<i64> {
    match name {
        "bisect" | "bisect_left" | "bisect_right" | "insort" | "insort_left"
        | "insort_right" => Some(function_value(name)),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
