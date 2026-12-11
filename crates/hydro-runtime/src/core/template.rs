//! PEP 750 template-string values (`Template` / `Interpolation`).
//!
//! A template is a first-class runtime value, never a `str`: it keeps the
//! literal parts and its interpolations separately, exactly like CPython's
//! `string.templatelib.Template`. Generated code builds one through
//! [`hydro_template_new`](crate::abi::hydro_template_new) after constructing
//! each interpolation through
//! [`hydro_interpolation_new`](crate::abi::hydro_interpolation_new).
//!
//! The value model exposes the same surface as CPython 3.14 without a fake
//! Python module:
//!
//! | value          | attributes                                                   |
//! |----------------|--------------------------------------------------------------|
//! | `Template`     | `strings`, `interpolations`, `values`                        |
//! | `Interpolation`| `value`, `expression`, `conversion`, `format_spec`, `self_documenting`, `convert()` |
//!
//! `str(template)` concatenates the literal parts with each interpolation's
//! formatted value; `repr()` matches CPython's constructor-style rendering.
//!
//! The ABI entry points never panic: malformed buffers and invariant
//! violations raise a Python exception and return `None`.

use std::os::raw::c_uchar;

use crate::value;
use crate::{exc, format};

/// Payload of a `Template` value ([`value::KIND_TEMPLATE`]).
pub(crate) struct TemplateState {
    /// Constant parts as tagged `str` values, always one more than
    /// `interpolations`.
    pub(crate) strings: Vec<i64>,
    /// Tagged `Interpolation` values in source order.
    pub(crate) interpolations: Vec<i64>,
}

/// Payload of an `Interpolation` value ([`value::KIND_INTERPOLATION`]).
pub(crate) struct InterpolationState {
    /// The evaluated expression value.
    pub(crate) value: i64,
    /// Source text of the expression exactly as written.
    pub(crate) expression: String,
    /// `0` none, `1` `!s`, `2` `!r`, `3` `!a`.
    pub(crate) conversion: u8,
    /// Tagged `str` with the evaluated format spec. Absent specs are stored
    /// as the empty string, like CPython's `Interpolation.format_spec`.
    pub(crate) format_spec: i64,
    /// Whether the source used the `=` debug specifier.
    pub(crate) self_documenting: bool,
}

/// `str(interpolation)`: apply the conversion and format spec to the value.
pub(crate) fn interpolation_to_string(state: &InterpolationState) -> String {
    let spec = value::as_str(state.format_spec).unwrap_or("");
    match format::format_value(state.value, spec, state.conversion) {
        Ok(text) => text,
        // `str(interpolation)` applies the format spec, so an invalid spec
        // must raise instead of silently rendering the unformatted value.
        // The pending exception is observed by the caller's exception check.
        Err(error) => {
            exc::raise_with_message(error.tag, &error.message);
            String::new()
        }
    }
}

/// `str(template)`: concatenate literal parts and formatted interpolations.
pub(crate) fn template_to_string(state: &TemplateState) -> String {
    let mut out = String::new();
    for (index, interpolation) in state.interpolations.iter().enumerate() {
        if let Some(text) = state
            .strings
            .get(index)
            .and_then(|value| value::as_str(*value))
        {
            out.push_str(text);
        }
        match value::as_interpolation(*interpolation) {
            Some(interpolation) => out.push_str(&interpolation_to_string(interpolation)),
            // The constructor rejects non-interpolation entries; keep the
            // rendering total instead of panicking on a corrupt payload.
            None => out.push_str(&value::to_string(*interpolation)),
        }
    }
    if let Some(text) = state
        .strings
        .get(state.interpolations.len())
        .and_then(|value| value::as_str(*value))
    {
        out.push_str(text);
    }
    out
}

/// `repr(interpolation)`: `Interpolation('x', 1, None, '')`.
///
/// The argument order is CPython's: value, expression, conversion,
/// format_spec. The format spec is always a `str` (empty when absent).
pub(crate) fn interpolation_repr(state: &InterpolationState) -> String {
    let conversion = match state.conversion {
        1 => "'s'".to_string(),
        2 => "'r'".to_string(),
        3 => "'a'".to_string(),
        _ => "None".to_string(),
    };
    let spec = value::quote_str(value::as_str(state.format_spec).unwrap_or(""));
    format!(
        "Interpolation({}, {}, {}, {})",
        value::repr(state.value),
        value::quote_str(&state.expression),
        conversion,
        spec
    )
}

/// One element of `iter(template)`: the literal parts and interpolations
/// interleaved in source order, with empty literal parts skipped.
///
/// CPython's template iterator yields a string only when it is non-empty, so
/// `list(t"a{b}{c}d")` is `['a', interpolation, interpolation, 'd']` while
/// `list(t"")` is empty.
pub(crate) fn template_item(state: &TemplateState, index: usize) -> Option<i64> {
    let mut position = 0usize;
    for (slot, interpolation) in state.interpolations.iter().enumerate() {
        if let Some(string) = state.strings.get(slot) {
            if value::as_str(*string).is_none_or(|text| !text.is_empty()) {
                if position == index {
                    return Some(*string);
                }
                position += 1;
            }
        }
        if position == index {
            return Some(*interpolation);
        }
        position += 1;
    }
    let last = *state.strings.get(state.interpolations.len())?;
    if value::as_str(last).is_none_or(|text| !text.is_empty()) && position == index {
        return Some(last);
    }
    None
}

/// `left + right` for two templates: the touching literal parts are merged
/// and the interpolations concatenated, like CPython's `template_concat`.
pub(crate) fn concat(left: &TemplateState, right: &TemplateState) -> i64 {
    let Some(keep) = left.strings.len().checked_sub(1) else {
        return exc::raise_with_message(exc::TYPE_ERROR, "invalid template payload");
    };
    let mut strings = Vec::with_capacity(left.strings.len() + right.strings.len());
    strings.extend_from_slice(&left.strings[..keep]);
    let mut joined = value::as_str(left.strings[keep]).unwrap_or("").to_string();
    joined.push_str(
        value::as_str(right.strings.first().copied().unwrap_or(value::NONE)).unwrap_or(""),
    );
    strings.push(value::str_alloc(joined));
    strings.extend_from_slice(right.strings.get(1..).unwrap_or_default());
    let mut interpolations =
        Vec::with_capacity(left.interpolations.len() + right.interpolations.len());
    interpolations.extend_from_slice(&left.interpolations);
    interpolations.extend_from_slice(&right.interpolations);
    value::template_alloc(strings, interpolations)
}

/// The `TypeError` for `left + right` when exactly one side is a template.
///
/// Returns `None` when neither side is a template so the caller keeps its
/// ordinary "unsupported operand type(s)" error.
pub(crate) fn concat_mismatch(left: i64, right: i64) -> Option<i64> {
    if value::as_template(left).is_some() {
        return Some(exc::raise_with_message(
            exc::TYPE_ERROR,
            &format!(
                "can only concatenate string.templatelib.Template (not \"{}\") to string.templatelib.Template",
                value::type_name(right)
            ),
        ));
    }
    if value::as_template(right).is_some() {
        let name = value::type_name(left);
        if matches!(name, "str" | "bytes" | "bytearray" | "list") {
            return Some(exc::raise_with_message(
                exc::TYPE_ERROR,
                &format!(
                    "can only concatenate {name} (not \"string.templatelib.Template\") to {name}"
                ),
            ));
        }
    }
    None
}

/// `repr(template)`: `Template(strings=(...), interpolations=(...))`.
pub(crate) fn template_repr(state: &TemplateState) -> String {
    let mut strings = String::new();
    for (index, text) in state.strings.iter().enumerate() {
        if index > 0 {
            strings.push_str(", ");
        }
        strings.push_str(&value::repr(*text));
    }
    if state.strings.len() == 1 {
        strings.push(',');
    }
    let mut interpolations = String::new();
    for (index, interpolation) in state.interpolations.iter().enumerate() {
        if index > 0 {
            interpolations.push_str(", ");
        }
        match value::as_interpolation(*interpolation) {
            Some(interpolation) => interpolations.push_str(&interpolation_repr(interpolation)),
            None => interpolations.push_str(&value::repr(*interpolation)),
        }
    }
    if state.interpolations.len() == 1 {
        interpolations.push(',');
    }
    format!("Template(strings=({strings}), interpolations=({interpolations}))")
}

/// Attribute lookup for `Template` and `Interpolation` values.
///
/// Returns `None` for any other value (or an unknown attribute) so the caller
/// can fall through to its normal `AttributeError` path.
pub(crate) fn getattr(obj: i64, attr: &str) -> Option<i64> {
    if let Some(state) = value::as_template(obj) {
        return match attr {
            "strings" => Some(value::tuple_new(state.strings.clone())),
            "interpolations" => Some(value::tuple_new(state.interpolations.clone())),
            "values" => Some(value::tuple_new(
                state
                    .interpolations
                    .iter()
                    .map(|interpolation| {
                        value::as_interpolation(*interpolation)
                            .map_or(value::NONE, |interpolation| interpolation.value)
                    })
                    .collect(),
            )),
            _ => None,
        };
    }
    let state = value::as_interpolation(obj)?;
    match attr {
        "value" => Some(state.value),
        "expression" => Some(value::str_alloc(state.expression.clone())),
        "conversion" => Some(match state.conversion {
            1 => value::str_alloc("s".to_string()),
            2 => value::str_alloc("r".to_string()),
            3 => value::str_alloc("a".to_string()),
            _ => value::NONE,
        }),
        "format_spec" => Some(state.format_spec),
        "self_documenting" => Some(value::bool_value(state.self_documenting)),
        "convert" => Some(value::bound_method_new(obj, attr.to_string())),
        _ => None,
    }
}

/// Method call on a template value. Only `Interpolation.convert()` exists.
///
/// Returns `None` when `obj` is not a template value so the caller can use
/// its normal method tables.
pub(crate) fn call_method(obj: i64, method: &str, argc: usize, _argv: *const i64) -> Option<i64> {
    if method != "convert" {
        return None;
    }
    let state = value::as_interpolation(obj)?;
    if argc != 0 {
        return Some(exc::raise_with_message(
            exc::TYPE_ERROR,
            "convert() takes no arguments",
        ));
    }
    Some(value::str_alloc(interpolation_to_string(state)))
}

/// Copies `len` bytes at `ptr` into a UTF-8 string.
///
/// Returns `None` for a null buffer with a nonzero length or an impossible
/// length; the ABI reports that as `TypeError`.
fn decode_text(ptr: *const c_uchar, len: usize) -> Option<String> {
    if len == 0 {
        return Some(String::new());
    }
    if ptr.is_null() || len > isize::MAX as usize {
        return None;
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` to be readable.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// Copies `len` tagged values at `ptr`.
fn copy_values(ptr: *const i64, len: usize) -> Option<Vec<i64>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if ptr.is_null() || len > isize::MAX as usize / std::mem::size_of::<i64>() {
        return None;
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` to be readable tagged
    // values; they are rooted by the caller while this helper runs.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
}

/// `hydro_interpolation_new`: builds one interpolation object.
pub(crate) fn interpolation_new(
    value: i64,
    expression: *const c_uchar,
    expression_len: usize,
    conversion: u8,
    format_spec: i64,
    self_documenting: u8,
) -> i64 {
    if conversion > 3 {
        return exc::raise_with_message(exc::VALUE_ERROR, "invalid conversion specifier");
    }
    if format_spec != value::NONE && value::as_str(format_spec).is_none() {
        return exc::raise_with_message(exc::TYPE_ERROR, "format_spec must be a str or None");
    }
    let Some(expression) = decode_text(expression, expression_len) else {
        return exc::raise_with_message(exc::TYPE_ERROR, "invalid interpolation expression buffer");
    };
    // CPython stores the format spec as a string and defaults it to `""`;
    // `None` only exists in the ABI because generated code omits the operand
    // when the source had no `:` spec.
    let format_spec = if format_spec == value::NONE {
        value::str_alloc(String::new())
    } else {
        format_spec
    };
    value::interpolation_alloc(
        value,
        expression,
        conversion,
        format_spec,
        self_documenting != 0,
    )
}

/// `hydro_template_new`: builds a template from its literal parts and
/// interpolations.
pub(crate) fn template_new(
    strings_len: usize,
    strings: *const i64,
    interpolations_len: usize,
    interpolations: *const i64,
) -> i64 {
    let Some(string_values) = copy_values(strings, strings_len) else {
        return exc::raise_with_message(exc::TYPE_ERROR, "invalid template strings buffer");
    };
    let Some(interpolation_values) = copy_values(interpolations, interpolations_len) else {
        return exc::raise_with_message(exc::TYPE_ERROR, "invalid template interpolations buffer");
    };
    if string_values.len() != interpolation_values.len().saturating_add(1) {
        return exc::raise_with_message(
            exc::VALUE_ERROR,
            "template strings must be one longer than interpolations",
        );
    }
    if string_values
        .iter()
        .any(|string| value::as_str(*string).is_none())
    {
        return exc::raise_with_message(exc::TYPE_ERROR, "template strings must be str values");
    }
    if interpolation_values
        .iter()
        .any(|interpolation| value::as_interpolation(*interpolation).is_none())
    {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "template interpolations must be Interpolation values",
        );
    }
    value::template_alloc(string_values, interpolation_values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interpolation(value: i64, expression: &str, conversion: u8, spec: i64) -> i64 {
        interpolation_new(
            value,
            expression.as_ptr(),
            expression.len(),
            conversion,
            spec,
            0,
        )
    }

    fn template(parts: &[&str], interpolations: &[i64]) -> i64 {
        let strings: Vec<i64> = parts
            .iter()
            .map(|part| value::str_alloc((*part).to_string()))
            .collect();
        let result = template_new(
            strings.len(),
            strings.as_ptr(),
            interpolations.len(),
            interpolations.as_ptr(),
        );
        assert!(!exc::pending(), "template construction failed");
        result
    }

    #[test]
    fn str_and_repr_follow_cpython() {
        let spec = value::str_alloc("04d".to_string());
        let interp = interpolation(value::normalize_int(42), "x", 0, spec);
        let rendered = template(&["value: ", ""], &[interp]);
        assert_eq!(value::to_string(rendered), "value: 0042");
        assert_eq!(
            value::repr(rendered),
            "Template(strings=('value: ', ''), interpolations=(Interpolation(42, 'x', None, '04d'),))"
        );
        assert_eq!(value::repr(interp), "Interpolation(42, 'x', None, '04d')");
        // An absent format spec is the empty string, never `None`.
        let plain = interpolation(
            value::str_alloc("Python".to_string()),
            "name",
            0,
            value::NONE,
        );
        assert_eq!(
            value::repr(plain),
            "Interpolation('Python', 'name', None, '')"
        );
        assert_eq!(
            value::repr(template(&["Hello, ", ""], &[plain])),
            "Template(strings=('Hello, ', ''), interpolations=(Interpolation('Python', 'name', None, ''),))"
        );
    }

    #[test]
    fn iteration_interleaves_strings_and_interpolations() {
        let first = interpolation(value::normalize_int(1), "a", 0, value::NONE);
        let second = interpolation(value::normalize_int(2), "b", 0, value::NONE);
        // `t"a{x}{y}b"`: no empty parts between adjacent interpolations.
        let rendered = template(&["a", "", "b"], &[first, second]);
        let state = value::as_template(rendered).expect("template");
        let items: Vec<i64> = (0..)
            .map_while(|index| template_item(state, index))
            .collect();
        assert_eq!(items.len(), 4);
        assert_eq!(value::as_str(items[0]), Some("a"));
        assert_eq!(items[1], first);
        assert_eq!(items[2], second);
        assert_eq!(value::as_str(items[3]), Some("b"));

        // A template with only empty literals and no interpolations is empty.
        let empty = template(&[""], &[]);
        let state = value::as_template(empty).expect("template");
        assert_eq!(template_item(state, 0), None);
    }

    #[test]
    fn concatenation_merges_touching_literals() {
        let name = interpolation(
            value::str_alloc("Python".to_string()),
            "name",
            0,
            value::NONE,
        );
        let left = template(&["Hello, ", ""], &[name]);
        let right = template(&["world"], &[]);
        let left_state = value::as_template(left).expect("template");
        let right_state = value::as_template(right).expect("template");
        let combined = concat(left_state, right_state);
        assert!(!exc::pending());
        assert_eq!(value::to_string(combined), "Hello, Pythonworld");
        let state = value::as_template(combined).expect("template");
        assert_eq!(state.strings.len(), 2);
        assert_eq!(value::as_str(state.strings[0]), Some("Hello, "));
        assert_eq!(value::as_str(state.strings[1]), Some("world"));
        assert_eq!(state.interpolations.len(), 1);

        // `t"Hello, " + t"{name}"` keeps the left literal and both edges.
        let named = template(&["", ""], &[name]);
        let plain_left = template(&["Hello, "], &[]);
        let combined = concat(
            value::as_template(plain_left).expect("template"),
            value::as_template(named).expect("template"),
        );
        let state = value::as_template(combined).expect("template");
        assert_eq!(state.strings.len(), 2);
        assert_eq!(value::as_str(state.strings[0]), Some("Hello, "));
        assert_eq!(value::as_str(state.strings[1]), Some(""));
        assert_eq!(state.interpolations, vec![name]);
    }

    #[test]
    fn concatenation_mismatch_reports_cpython_message() {
        let template = template(&["a"], &[]);
        let text = value::str_alloc("x".to_string());
        // `Template + str` is a TypeError (message checked end-to-end in the
        // ABI tests); `str + Template` takes str's own concat error path.
        assert_eq!(concat_mismatch(template, text), Some(value::NONE));
        assert!(exc::pending());
        exc::clear();
        assert_eq!(concat_mismatch(text, template), Some(value::NONE));
        assert!(exc::pending());
        exc::clear();
        assert!(concat_mismatch(text, value::normalize_int(1)).is_none());
    }

    #[test]
    fn attributes_expose_strings_and_values() {
        let interp = interpolation(value::normalize_int(7), "n", 2, value::NONE);
        let template = template(&["a", "b"], &[interp]);
        let strings = getattr(template, "strings").expect("strings");
        let strings = value::as_tuple(strings).expect("tuple");
        assert_eq!(strings.len(), 2);
        assert_eq!(value::as_str(strings[0]), Some("a"));
        assert_eq!(value::as_str(strings[1]), Some("b"));
        let values = getattr(template, "values").expect("values");
        assert_eq!(
            value::as_tuple(values).expect("tuple").to_vec(),
            vec![value::normalize_int(7)]
        );
        let conversion = getattr(interp, "conversion").expect("conversion");
        assert_eq!(value::as_str(conversion), Some("r"));
        let expression = getattr(interp, "expression").expect("expression");
        assert_eq!(value::as_str(expression), Some("n"));
        let format_spec = getattr(interp, "format_spec").expect("format_spec");
        assert_eq!(value::as_str(format_spec), Some(""));
    }

    #[test]
    fn convert_applies_conversion() {
        let interp = interpolation(value::str_alloc("hi".to_string()), "x", 2, value::NONE);
        let converted = call_method(interp, "convert", 0, std::ptr::null()).expect("method");
        assert_eq!(value::as_str(converted), Some("'hi'"));
    }

    #[test]
    fn invalid_buffers_raise_without_panicking() {
        let result = template_new(0, std::ptr::null(), 0, std::ptr::null());
        assert_eq!(result, value::NONE);
        assert!(exc::pending());
        exc::clear();
        let result = interpolation_new(value::NONE, std::ptr::null(), 4, 0, value::NONE, 0);
        assert_eq!(result, value::NONE);
        assert!(exc::pending());
        exc::clear();
    }
}
