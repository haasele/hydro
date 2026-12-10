//! `operator` / `_operator`: the C-level operator functions.

use super::ModuleDef;
use super::*;

/// The result of `operator.index` when `v` is already an exact integer:
/// tagged `int` and heap `BigInt` stay as they are, while `bool` becomes the
/// corresponding `int` (`True.__index__()` is `1`, not `True`), matching
/// CPython's `PyNumber_Index`, which copies bools to exact ints.
fn exact_index_value(v: i64) -> Option<i64> {
    if value::is_int(v) || value::is_bigint(v) {
        return Some(v);
    }
    match v {
        TRUE => Some(ops::int_result(1)),
        FALSE => Some(ops::int_result(0)),
        _ => {
            // An `int` subclass is still a `PyLong`: `PyNumber_Index` returns
            // its underlying exact integer without consulting an overridden
            // `__index__`.
            let payload = value::scalar_payload(v)?;
            if payload != v {
                exact_index_value(payload)
            } else {
                None
            }
        }
    }
}

/// `operator.index(a)`: CPython's `PyNumber_Index`.
///
/// Exact integers are returned unchanged (bools as `int`); user objects are
/// asked for `__index__`, whose result must itself be an integer. Everything
/// else raises the `TypeError` CPython reports.
fn operator_index(a: i64) -> i64 {
    if let Some(index) = exact_index_value(a) {
        return index;
    }
    if let Some(result) = ops::instance_method_call(a, "__index__", &[a]) {
        if exc::pending() {
            return NONE;
        }
        // CPython 3.14 deprecates a `__index__` that returns bool; the value
        // still converts to the corresponding int.
        if result == TRUE || result == FALSE {
            let message = value::str_alloc(
                "In Python 3.14, __index__ returned bool instead of int".to_string(),
            );
            let category = exc::exception_class(exc::DEPRECATION_WARNING);
            let roots = crate::heap::root_values(&[message, category]);
            let _ = crate::modules::warnings::call("warn", &[message, category]);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return NONE;
            }
        }
        if let Some(index) = exact_index_value(result) {
            return index;
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "__index__ returned non-int (type {})",
                value::type_name_of(result)
            ),
        );
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name_of(a)
        ),
    )
}

/// `operator._compare_digest(a, b)`: timing-safe equality for `str`, `bytes`
/// and `bytearray`.
///
/// A length mismatch is `False` without comparing contents; the byte loop
/// always reads every byte of the equal-length operands. `str` operands must
/// be ASCII, exactly like CPython. Unsupported type combinations raise the
/// same `TypeError` spellings `hmac.compare_digest` relies on.
fn operator_compare_digest(a: i64, b: i64) -> i64 {
    fn bytes_of(value_arg: i64) -> Option<&'static [u8]> {
        if let Some(bytes) = value::as_bytes(value_arg) {
            return Some(bytes);
        }
        value::as_bytearray(value_arg).map(Vec::as_slice)
    }
    fn ascii(text: &str) -> Option<&[u8]> {
        let bytes = text.as_bytes();
        bytes.iter().all(|byte| *byte < 0x80).then_some(bytes)
    }
    fn equal(left: &[u8], right: &[u8]) -> bool {
        if left.len() != right.len() {
            return false;
        }
        let mut difference = 0u8;
        for (x, y) in left.iter().zip(right.iter()) {
            difference |= x ^ y;
        }
        difference == 0
    }
    if let (Some(left), Some(right)) = (value::as_str(a), value::as_str(b)) {
        let (Some(left), Some(right)) = (ascii(left), ascii(right)) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                "comparing strings with non-ASCII characters is not supported",
            );
        };
        return value::bool_value(equal(left, right));
    }
    match (bytes_of(a), bytes_of(b)) {
        (Some(left), Some(right)) => value::bool_value(equal(left, right)),
        (Some(_), None) => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name_of(b)
            ),
        ),
        (None, Some(_)) => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name_of(a)
            ),
        ),
        (None, None) => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "unsupported operand types(s) or combination of types: '{}' and '{}'",
                value::type_name_of(a),
                value::type_name_of(b)
            ),
        ),
    }
}

fn operator_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "attrgetter" => {
            let mut names = Vec::with_capacity(args.len());
            for &arg in args {
                let Some(name) = value::as_str(arg) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "attribute name must be a string, not {}",
                            value::type_name(arg)
                        ),
                    );
                };
                names.push(name.to_string());
            }
            return value::attribute_getter_new(names);
        }
        "itemgetter" => return value::item_getter_new(args.to_vec()),
        "methodcaller" => {
            let Some(name) = value::as_str(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "method name must be a string, not {}",
                        value::type_name(args[0])
                    ),
                );
            };
            return value::method_caller_new(name.to_string());
        }
        "index" => return operator_index(args[0]),
        "_compare_digest" => return operator_compare_digest(args[0], args[1]),
        "length_hint" => return operator_length_hint(args),
        // `operator.contains(a, b)` is `b in a`; `operator.countOf(a, b)`
        // counts the items equal to `b`.
        "contains" => return operator_contains(args[0], args[1]),
        "countOf" => return operator_count_of(args[0], args[1]),
        // The subscript protocols, exactly as the `[]` syntax performs them.
        "getitem" => return container::subscript(args[0], args[1]),
        "setitem" => return container::subscript_set(args[0], args[1], args[2]),
        "delitem" => return container::delete_subscript(args[0], args[1]),
        _ => {}
    }
    let binary = match function {
        "add" => Some(ops::OP_ADD),
        "sub" => Some(ops::OP_SUB),
        "mul" => Some(ops::OP_MUL),
        "truediv" => Some(ops::OP_DIV),
        "floordiv" => Some(ops::OP_FLOOR_DIV),
        "mod" => Some(ops::OP_MOD),
        "pow" => Some(ops::OP_POW),
        "eq" => Some(ops::OP_EQ),
        "ne" => Some(ops::OP_NE),
        "lt" => Some(ops::OP_LT),
        "le" => Some(ops::OP_LE),
        "gt" => Some(ops::OP_GT),
        "ge" => Some(ops::OP_GE),
        "and_" => Some(ops::OP_BIT_AND),
        "or_" => Some(ops::OP_BIT_OR),
        "xor" => Some(ops::OP_BIT_XOR),
        _ => None,
    };
    if let Some(op) = binary {
        return ops::binop(op, args[0], args[1]);
    }
    match function {
        "neg" => ops::unop(ops::OP_NEG, args[0]),
        "pos" => ops::unop(ops::OP_POS, args[0]),
        "invert" | "inv" => ops::unop(ops::OP_INVERT, args[0]),
        "not_" => ops::unop(ops::OP_NOT, args[0]),
        "abs" => crate::builtins::abs(args[0]),
        "truth" => value::bool_value(value::truthy(args[0])),
        _ => missing_attribute("operator", function),
    }
}

/// `operator.length_hint(obj, default=0)`: `len(obj)` when available, then
/// `obj.__length_hint__()`, and finally the caller's default.
fn operator_length_hint(args: &[i64]) -> i64 {
    let object = args[0];
    let default = args
        .get(1)
        .copied()
        .filter(|value| *value != NONE)
        .unwrap_or_else(|| encode_int(0));
    let length = crate::core::builtins::len(object);
    if !exc::pending() {
        return length;
    }
    if exc::pending_tag() != i64::from(TYPE_ERROR) {
        return NONE;
    }
    exc::clear();
    let hint =
        crate::core::methods::getattr(object, b"__length_hint__".as_ptr(), "__length_hint__".len());
    if exc::pending() {
        exc::clear();
        return default;
    }
    let result = crate::core::builtins::call(hint, 0, std::ptr::null());
    if exc::pending() {
        exc::clear();
        return default;
    }
    match value::as_integer(result) {
        Some(hint) if hint >= 0 => result,
        Some(_) => exc::raise_with_message(VALUE_ERROR, "__length_hint__() should return >= 0"),
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "__length_hint__ must be an integer, not '{}'",
                value::type_name(result)
            ),
        ),
    }
}

/// Types whose containment the `in` operator implements natively (mapping
/// key lookup, set membership, substring search, range arithmetic, ...).
fn operator_native_containment(value_arg: i64) -> bool {
    value::as_list(value_arg).is_some()
        || value::as_tuple(value_arg).is_some()
        || value::as_dict(value_arg).is_some()
        || value::as_defaultdict(value_arg).is_some()
        || value::as_str(value_arg).is_some()
        || value::as_bytes(value_arg).is_some()
        || value::as_memoryview(value_arg).is_some()
        || value::as_dict_view(value_arg).is_some()
        || value::as_set(value_arg).is_some()
        || value::as_range(value_arg).is_some()
}

/// `operator.contains(a, b)`: `b in a`. Builtin containers and objects that
/// define `__contains__` use the `in` operator directly; anything else falls
/// back to CPython's `_PySequence_IterSearch`, which iterates and compares
/// with identity-or-equality.
fn operator_contains(haystack: i64, needle: i64) -> i64 {
    if operator_native_containment(haystack) {
        return ops::binop(ops::OP_IN, needle, haystack);
    }
    if value::as_instance(haystack).is_some() {
        let defines_contains = value::instance_class_value(haystack)
            .and_then(|class| value::class_lookup(class, "__contains__"))
            .is_some();
        if defines_contains {
            return ops::binop(ops::OP_IN, needle, haystack);
        }
    }
    let iterator = iter::iter_new(haystack);
    if exc::pending() {
        return NONE;
    }
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            return value::FALSE;
        }
        if container::equals(item, needle) {
            return value::TRUE;
        }
        if exc::pending() {
            return NONE;
        }
    }
}

/// `operator.countOf(a, b)`: counts the items in `a` that are `b` by identity
/// or equality, matching CPython's `PySequence_Count` (which is why repeated
/// NaN objects and equal-but-distinct dicts are counted).
fn operator_count_of(iterable: i64, needle: i64) -> i64 {
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        return NONE;
    }
    let mut count: i64 = 0;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            return ops::int_result(count);
        }
        if item == needle || container::equals(item, needle) {
            count = count.saturating_add(1);
        }
        if exc::pending() {
            return NONE;
        }
    }
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(operator_call),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
