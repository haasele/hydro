//! `_testlimitedcapi`: the limited-API test helpers Hydro can answer.
//!
//! The official suite reaches `Modules/_testlimitedcapi/abstract.c` for the
//! raw sequence slots: `sequence_getitem`/`sequence_setitem`/`sequence_delitem`
//! call `PySequence_GetItem`/`PySequence_SetItem`/`PySequence_DelItem`, which
//! dispatch through `sq_item`/`sq_ass_item` *without* the negative-index
//! normalisation of the mapping protocol (`sq_item(-2)` raises `IndexError`
//! for a two-element list). This module therefore reproduces CPython's raw
//! index semantics over Hydro's native sequences instead of routing through
//! `container::subscript`, which implements the mapping path.

use super::ModuleDef;
use super::*;

use crate::exc::{INDEX_ERROR, TYPE_ERROR};

/// Converts the `n` argument of `PyArg_ParseTuple`: an integer index.
fn raw_index(value: i64, function: &str) -> Result<i64, i64> {
    match crate::container::index_or_none(value) {
        Some(index) => Ok(index),
        None if exc::pending() => Err(NONE),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument 2 must be int, not {}",
                value::type_name(value)
            ),
        )),
    }
}

/// Checks a raw `sq_item` index: negative indices raise like CPython's
/// `*_item` slot functions instead of being normalised.
fn checked_position(index: i64, len: usize, message: &str) -> Result<usize, i64> {
    if index < 0 || index as u64 >= len as u64 {
        return Err(exc::raise_with_message(INDEX_ERROR, message));
    }
    Ok(index as usize)
}

/// `_testlimitedcapi.sequence_getitem(seq, i)`: `PySequence_GetItem`.
fn sequence_getitem(args: &[i64]) -> i64 {
    let sequence = args[0];
    let index = match raw_index(args[1], "sequence_getitem") {
        Ok(index) => index,
        Err(error) => return error,
    };
    if let Some(items) = value::as_list(sequence) {
        let items = items.to_vec();
        return match checked_position(index, items.len(), "list index out of range") {
            Ok(position) => items[position],
            Err(error) => error,
        };
    }
    if let Some(items) = value::as_tuple(sequence) {
        let items = items.to_vec();
        return match checked_position(index, items.len(), "tuple index out of range") {
            Ok(position) => items[position],
            Err(error) => error,
        };
    }
    if let Some(bytes) = value::as_bytearray(sequence) {
        let byte = match checked_position(index, bytes.len(), "bytearray index out of range") {
            Ok(position) => bytes[position],
            Err(error) => return error,
        };
        return crate::ops::int_result(byte as i64);
    }
    if let Some(bytes) = value::as_bytes(sequence) {
        let byte = match checked_position(index, bytes.len(), "index out of range") {
            Ok(position) => bytes[position],
            Err(error) => return error,
        };
        return crate::ops::int_result(byte as i64);
    }
    if value::as_str(sequence).is_some() {
        let len = value::str_len(sequence).unwrap_or(0);
        let position = match checked_position(index, len, "string index out of range") {
            Ok(position) => position,
            Err(error) => return error,
        };
        return match value::str_char_at(sequence, position) {
            Some(character) => character,
            None => exc::raise_with_message(INDEX_ERROR, "string index out of range"),
        };
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' object does not support indexing",
            value::type_name(sequence)
        ),
    )
}

/// `_testlimitedcapi.sequence_setitem(seq, i, value)`: `PySequence_SetItem`.
fn sequence_setitem(args: &[i64]) -> i64 {
    let sequence = args[0];
    let index = match raw_index(args[1], "sequence_setitem") {
        Ok(index) => index,
        Err(error) => return error,
    };
    let length = if let Some(items) = value::as_list(sequence) {
        items.len()
    } else if let Some(bytes) = value::as_bytearray(sequence) {
        bytes.len()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object does not support item assignment",
                value::type_name(sequence)
            ),
        );
    };
    let message = if value::as_list(sequence).is_some() {
        "list assignment index out of range"
    } else {
        "bytearray index out of range"
    };
    let index = if index < 0 {
        index.saturating_add(length as i64)
    } else {
        index
    };
    if let Err(error) = checked_position(index, length, message) {
        return error;
    }
    let index = crate::ops::int_result(index);
    let roots = crate::heap::root_values(&[sequence, index, args[2]]);
    let result = crate::container::subscript_set(sequence, index, args[2]);
    crate::heap::release_roots(roots);
    result
}

/// `_testlimitedcapi.sequence_delitem(seq, i)`: `PySequence_DelItem`.
fn sequence_delitem(args: &[i64]) -> i64 {
    let sequence = args[0];
    let index = match raw_index(args[1], "sequence_delitem") {
        Ok(index) => index,
        Err(error) => return error,
    };
    let (length, message) = if let Some(items) = value::as_list(sequence) {
        (items.len(), "list assignment index out of range")
    } else if let Some(bytes) = value::as_bytearray(sequence) {
        (bytes.len(), "bytearray index out of range")
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object does not support item deletion",
                value::type_name(sequence)
            ),
        );
    };
    let index = if index < 0 {
        index.saturating_add(length as i64)
    } else {
        index
    };
    if let Err(error) = checked_position(index, length, message) {
        return error;
    }
    let index = crate::ops::int_result(index);
    let roots = crate::heap::root_values(&[sequence, index]);
    let result = crate::container::delete_subscript(sequence, index);
    crate::heap::release_roots(roots);
    result
}

/// Dispatches a native `_testlimitedcapi` function.
fn dispatch(function: &str, args: &[i64]) -> i64 {
    match function {
        "sequence_getitem" => sequence_getitem(args),
        "sequence_setitem" => sequence_setitem(args),
        "sequence_delitem" => sequence_delitem(args),
        // A release Hydro build carries no C `assert()` instrumentation.
        "_py_getbuiltwithassert" => crate::ops::int_result(0),
        _ => missing_attribute("_testlimitedcapi", function),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(dispatch),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
