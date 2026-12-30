//! `uname_result` namedtuple construction shared by os and platform.

use super::super::*;

/// Builds the `os.uname()` value: a `uname_result`-shaped namedtuple instance
/// with CPython's five fields.
///
/// `typing.NamedTuple` instances expose their fields as attributes and iterate
/// in field order, so `os.uname().release` and
/// `system, node, release, version, machine = os.uname()` both work. The
/// `__len__`/`__getitem__` methods make the value index like the tuple
/// subclass CPython returns.
pub(crate) fn uname_result(fields: [(&str, String); 5]) -> i64 {
    namedtuple_result(
        &fields,
        uname_len as *const () as usize,
        uname_getitem as *const () as usize,
    )
}

/// Builds the `platform.uname()` value: CPython's six-field `uname_result`.
///
/// The first five fields share the `os.uname()` identity; `processor` reports
/// the same string as `platform.processor()`. Attribute access, iteration,
/// `len()` and indexing all follow the namedtuple protocol.
pub(crate) fn platform_uname_result(fields: [(&str, String); 6]) -> i64 {
    namedtuple_result(
        &fields,
        platform_uname_len as *const () as usize,
        platform_uname_getitem as *const () as usize,
    )
}

/// Builds a namedtuple-shaped `uname_result` instance from `fields` in order.
///
/// The marker base is what makes an ordinary class instance iterate in
/// attribute order (`value::namedtuple_values`); `len_fn` and `getitem_fn` are
/// the tuple-protocol method bodies for the concrete field list.
pub(crate) fn namedtuple_result(
    fields: &[(&str, String)],
    len_fn: usize,
    getitem_fn: usize,
) -> i64 {
    let marker = value::class_new("NamedTuple".to_string(), NONE, Vec::new());
    let roots = crate::heap::root_values(&[marker]);
    let methods = vec![
        (
            "__len__".to_string(),
            value::function_new(len_fn, 1, "__len__".to_string()),
        ),
        (
            "__getitem__".to_string(),
            value::function_new(getitem_fn, 2, "__getitem__".to_string()),
        ),
    ];
    let class = value::class_new("uname_result".to_string(), marker, methods);
    crate::heap::root_values(&[class]);
    let result = value::instance_new(class);
    crate::heap::root_values(&[result]);
    for (name, text) in fields {
        let field = value::str_alloc(text.clone());
        value::instance_setattr(result, name.to_string(), field);
    }
    crate::heap::release_roots(roots);
    result
}
/// Field order of `uname_result`, matching CPython's `posix.uname_result`.
const UNAME_FIELDS: [&str; 5] = ["sysname", "nodename", "release", "version", "machine"];

/// Field order of `platform.uname_result`.
const PLATFORM_UNAME_FIELDS: [&str; 6] = [
    "system",
    "node",
    "release",
    "version",
    "machine",
    "processor",
];
/// `uname_result.__len__`: always five fields.
pub(crate) extern "C" fn uname_len(_argv: *const i64) -> i64 {
    // 5 always fits the tagged-integer range.
    match value::encode_int(UNAME_FIELDS.len() as i64) {
        Some(len) => len,
        None => exc::raise_with_message(OVERFLOW_ERROR, "integer overflow"),
    }
}

/// `platform.uname_result.__len__`: always six fields.
pub(crate) extern "C" fn platform_uname_len(_argv: *const i64) -> i64 {
    // 6 always fits the tagged-integer range.
    match value::encode_int(PLATFORM_UNAME_FIELDS.len() as i64) {
        Some(len) => len,
        None => exc::raise_with_message(OVERFLOW_ERROR, "integer overflow"),
    }
}

/// `uname_result.__getitem__`: positional access and negative indices.
pub(crate) extern "C" fn uname_getitem(argv: *const i64) -> i64 {
    uname_field_at(argv, &UNAME_FIELDS)
}

/// `platform.uname_result.__getitem__`: positional access and negative indices.
pub(crate) extern "C" fn platform_uname_getitem(argv: *const i64) -> i64 {
    uname_field_at(argv, &PLATFORM_UNAME_FIELDS)
}
/// Shared `uname_result.__getitem__` body for one concrete field order.
pub(crate) fn uname_field_at(argv: *const i64, fields: &[&str]) -> i64 {
    // SAFETY: a method call passes `(self, index)` in that order.
    let object = unsafe { *argv };
    let index_value = unsafe { *argv.add(1) };
    let Some(index) = value::as_integer(index_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "uname_result indices must be integers, not slices",
        );
    };
    let index = if index < 0 {
        index + fields.len() as i64
    } else {
        index
    };
    let Some(name) = usize::try_from(index)
        .ok()
        .and_then(|position| fields.get(position).copied())
    else {
        return exc::raise_with_message(INDEX_ERROR, "uname_result index out of range");
    };
    value::instance_attr(object, name).unwrap_or(NONE)
}
