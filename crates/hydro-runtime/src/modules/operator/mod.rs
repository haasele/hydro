//! `operator` / `_operator`: the C-level operator functions.

use super::ModuleDef;
use super::*;

/// CPython assigns every double-underscore module attribute to the *same*
/// function object as its canonical spelling (`operator.__abs__ is
/// operator.abs`). Attribute resolution would otherwise mint a value for the
/// alias name, so the module hook resolves aliases to their canonical value.
const DUNDER_ALIASES: [(&str, &str); 46] = [
    ("__abs__", "abs"),
    ("__add__", "add"),
    ("__and__", "and_"),
    ("__call__", "call"),
    ("__concat__", "concat"),
    ("__contains__", "contains"),
    ("__delitem__", "delitem"),
    ("__eq__", "eq"),
    ("__floordiv__", "floordiv"),
    ("__ge__", "ge"),
    ("__getitem__", "getitem"),
    ("__gt__", "gt"),
    ("__iadd__", "iadd"),
    ("__iand__", "iand"),
    ("__iconcat__", "iconcat"),
    ("__ifloordiv__", "ifloordiv"),
    ("__ilshift__", "ilshift"),
    ("__imatmul__", "imatmul"),
    ("__imod__", "imod"),
    ("__imul__", "imul"),
    ("__index__", "index"),
    ("__inv__", "inv"),
    ("__invert__", "invert"),
    ("__ior__", "ior"),
    ("__ipow__", "ipow"),
    ("__irshift__", "irshift"),
    ("__isub__", "isub"),
    ("__itruediv__", "itruediv"),
    ("__ixor__", "ixor"),
    ("__le__", "le"),
    ("__lshift__", "lshift"),
    ("__lt__", "lt"),
    ("__matmul__", "matmul"),
    ("__mod__", "mod"),
    ("__mul__", "mul"),
    ("__ne__", "ne"),
    ("__neg__", "neg"),
    ("__not__", "not_"),
    ("__or__", "or_"),
    ("__pos__", "pos"),
    ("__pow__", "pow"),
    ("__rshift__", "rshift"),
    ("__setitem__", "setitem"),
    ("__sub__", "sub"),
    ("__truediv__", "truediv"),
    ("__xor__", "xor"),
];

/// Canonical spelling of an `operator` double-underscore alias.
fn canonical_name(name: &str) -> Option<&'static str> {
    DUNDER_ALIASES
        .iter()
        .find_map(|&(alias, canonical)| (alias == name).then_some(canonical))
}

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

/// The `__text_signature__` value CPython exposes for an `operator` callable.
///
/// `inspect` parses this Argument Clinic text before falling back to the
/// synthesized `__code__` shape, so the module-level factories and the
/// callable values they produce report the same signatures CPython does.
/// Every produced getter/caller takes just the receiver.
pub(crate) fn text_signature(function: &str) -> Option<&'static str> {
    match function {
        "attrgetter" => Some("(attr, /, *attrs)"),
        "itemgetter" => Some("(item, /, *items)"),
        "methodcaller" => Some("(name, /, *args, **kwargs)"),
        _ => None,
    }
}

fn operator_call(function: &str, args: &[i64]) -> i64 {
    // A direct `operator.__abs__(x)` module call reaches the dispatcher with
    // the alias spelling; it runs the canonical body like CPython's shared
    // function object.
    let function = canonical_name(function).unwrap_or(function);
    match function {
        "call" => return operator_forward_call(args[0], &args[1..], &[]),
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
            return value::method_caller_new(name.to_string(), args[1..].to_vec());
        }
        "index" => return operator_index(args[0]),
        "_compare_digest" => return operator_compare_digest(args[0], args[1]),
        "length_hint" => return operator_length_hint(args),
        // `operator.contains(a, b)` is `b in a`; `operator.indexOf(a, b)` and
        // `operator.countOf(a, b)` are `_PySequence_IterSearch`'s index and
        // count operations.
        "contains" => return operator_contains(args[0], args[1]),
        "indexOf" => return operator_index_of(args[0], args[1]),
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
        // CPython exposes the rich comparison functions under both the
        // operator spelling and the dunder alias (`operator.__lt__ is
        // operator.lt` is not identity-true there, but both call it).
        "__eq__" => Some(ops::OP_EQ),
        "__ne__" => Some(ops::OP_NE),
        "__lt__" => Some(ops::OP_LT),
        "__le__" => Some(ops::OP_LE),
        "__gt__" => Some(ops::OP_GT),
        "__ge__" => Some(ops::OP_GE),
        "and_" => Some(ops::OP_BIT_AND),
        "or_" => Some(ops::OP_BIT_OR),
        "xor" => Some(ops::OP_BIT_XOR),
        "lshift" => Some(ops::OP_SHL),
        "rshift" => Some(ops::OP_SHR),
        // `concat(a, b)` is `a + b`; `iconcat` is the in-place spelling.
        "concat" => Some(ops::OP_ADD),
        "matmul" => Some(ops::OP_MATMUL),
        _ => None,
    };
    if let Some(op) = binary {
        // `None` counts as a PEP 604 union member only when the other operand
        // is a real type; two bare `None` operands are just the `|` protocol
        // on `NoneType`, which has no `__or__` (CPython reports the usual
        // unsupported-operand `TypeError`).
        if op == ops::OP_BIT_OR && args[0] == NONE && args[1] == NONE {
            return exc::raise_with_message(
                TYPE_ERROR,
                "unsupported operand type(s) for |: 'NoneType' and 'NoneType'",
            );
        }
        return ops::binop(op, args[0], args[1]);
    }
    // The in-place spellings dispatch `__i<op>__` first, then fall back to the
    // binary protocol, exactly like the `a <op>= b` statement.
    let inplace = match function {
        "iadd" => Some(ops::OP_ADD),
        "iand" => Some(ops::OP_BIT_AND),
        "ifloordiv" => Some(ops::OP_FLOOR_DIV),
        "ilshift" => Some(ops::OP_SHL),
        "imatmul" => Some(ops::OP_MATMUL_INPLACE),
        "imod" => Some(ops::OP_MOD),
        "imul" => Some(ops::OP_MUL),
        "ior" => Some(ops::OP_BIT_OR),
        "ipow" => Some(ops::OP_POW),
        "irshift" => Some(ops::OP_SHR),
        "isub" => Some(ops::OP_SUB),
        "itruediv" => Some(ops::OP_DIV),
        "ixor" => Some(ops::OP_BIT_XOR),
        "iconcat" => Some(ops::OP_ADD),
        _ => None,
    };
    if let Some(op) = inplace {
        return ops::inplace_binop(op, args[0], args[1]);
    }
    match function {
        "neg" => ops::unop(ops::OP_NEG, args[0]),
        "pos" => ops::unop(ops::OP_POS, args[0]),
        "invert" | "inv" => ops::unop(ops::OP_INVERT, args[0]),
        // `not_` shares the `not` operator's protocol path, so a raising
        // `__bool__` propagates its exception.
        "not_" => ops::unop(ops::OP_NOT, args[0]),
        "abs" => crate::builtins::abs(args[0]),
        "truth" => value::truthy_value(args[0]),
        // Identity comparisons. The operands are tagged values, so identity
        // is the raw handle comparison.
        "is_" => value::bool_value(args[0] == args[1]),
        "is_not" => value::bool_value(args[0] != args[1]),
        "is_none" => value::bool_value(args[0] == value::NONE),
        "is_not_none" => value::bool_value(args[0] != value::NONE),
        _ => missing_attribute("operator", function),
    }
}

/// `operator.call(obj, /, *args, **kwargs)`: exactly `obj(*args, **kwargs)`.
///
/// The module binder moves a keyword spelling of `obj` into the first
/// positional slot only when the call has no positional target. Any other
/// keyword (including `obj` when the target was positional) belongs to the
/// callee, so only `args[0]` names the target and every trailing keyword is
/// forwarded unchanged.
fn operator_forward_call(target: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    // The positional and keyword values live in native memory the collector
    // cannot scan; root them before the keyword-name allocations below.
    let mut roots_source = Vec::with_capacity(1 + args.len() + keywords.len());
    roots_source.push(target);
    roots_source.extend_from_slice(args);
    roots_source.extend(keywords.iter().map(|(_, item)| *item));
    let roots = crate::heap::root_values(&roots_source);
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, item) in keywords {
        let name_value = value::str_alloc(name.clone());
        // Root the freshly allocated name before the next allocation.
        crate::heap::push_scoped_root(name_value);
        pairs.push(name_value);
        pairs.push(*item);
    }
    // `call_kw` also binds a callable's declared positional/default slots when
    // no keywords are supplied, so it is the exact `obj(*args, **kwargs)`
    // path for every call shape.
    let result = crate::builtins::call_kw(
        target,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        if keywords.is_empty() {
            std::ptr::null()
        } else {
            pairs.as_ptr()
        },
    );
    crate::heap::release_roots(roots);
    result
}

/// Keyword-aware dispatch for `operator.call`. Every other `operator`
/// function declares only positional parameters, so the shared binder rejects
/// a keyword before this hook is reached.
fn operator_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let function = canonical_name(function).unwrap_or(function);
    match function {
        "call" => operator_forward_call(args[0], &args[1..], keywords),
        _ if keywords.is_empty() => operator_call(function, args),
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!("operator.{function}() does not accept keyword arguments"),
        ),
    }
}

/// `operator.length_hint(obj, default=0)`: `len(obj)` when available, then
/// `obj.__length_hint__()`, and finally the caller's default.
fn operator_length_hint(args: &[i64]) -> i64 {
    let object = args[0];
    // CPython's argument parser converts `default` through `PyNumber_Index`
    // before the length protocol runs, so an invalid default is reported even
    // when the object itself has a usable length.
    let default = match args.get(1) {
        Some(&default) => operator_index(default),
        None => ops::int_result(0),
    };
    if exc::pending() {
        return NONE;
    }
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
        // A missing hint is not an error; a lookup that failed for any other
        // reason propagates (`__getattr__` may raise, for example).
        if exc::pending_tag() == i64::from(exc::ATTRIBUTE_ERROR) {
            exc::clear();
            return default;
        }
        return NONE;
    }
    let result = crate::core::builtins::call(hint, 0, std::ptr::null());
    if exc::pending() {
        // `__length_hint__` raising `TypeError` means "no usable hint"; every
        // other exception (LookupError, ValueError, ...) propagates.
        if exc::pending_tag() == i64::from(TYPE_ERROR) {
            exc::clear();
            return default;
        }
        return NONE;
    }
    if result == value::NOT_IMPLEMENTED {
        return default;
    }
    match value::as_integer(result) {
        Some(hint) if hint >= 0 => ops::int_result(hint),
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

/// `operator.contains(a, b)`: `b in a`.
///
/// The `in` operator already implements CPython's complete containment
/// protocol: builtin containers, a class `__contains__`, and the
/// `_PySequence_IterSearch` fallback that iterates objects (including the
/// legacy `__getitem__` protocol and plain iterators).
fn operator_contains(haystack: i64, needle: i64) -> i64 {
    ops::binop(ops::OP_IN, needle, haystack)
}

/// Starts `_PySequence_IterSearch` over `iterable`.
///
/// `operation` names the CPython spellings: `"index"` reports `argument of
/// type 'X' is not iterable` and `"contains"` reports `argument of type 'X'
/// is not a container or iterable`; both come from a `TypeError` raised by
/// `iter()`. Returns `None` when an exception is pending.
fn sequence_search_start(iterable: i64, operation: &str) -> Option<i64> {
    let iterator = iter::iter_new(iterable);
    if !exc::pending() {
        return Some(iterator);
    }
    if exc::pending_tag() == i64::from(TYPE_ERROR) {
        exc::clear();
        let message = if operation == "contains" {
            format!(
                "argument of type '{}' is not a container or iterable",
                value::type_name_of(iterable)
            )
        } else {
            format!(
                "argument of type '{}' is not iterable",
                value::type_name_of(iterable)
            )
        };
        exc::raise_with_message(TYPE_ERROR, &message);
    }
    None
}

/// `operator.indexOf(a, b)`: first position of `b` in `a`, or `ValueError`.
///
/// This is CPython's `PySequence_Index`: iterate with identity-or-equality and
/// fail with `sequence.index(x): x not in sequence` when no item matches.
fn operator_index_of(iterable: i64, needle: i64) -> i64 {
    let Some(iterator) = sequence_search_start(iterable, "index") else {
        return NONE;
    };
    let mut index: i64 = 0;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            return exc::raise_with_message(
                VALUE_ERROR,
                "sequence.index(x): x not in sequence",
            );
        }
        if item == needle || container::equals(item, needle) {
            return ops::int_result(index);
        }
        if exc::pending() {
            return NONE;
        }
        index = index.saturating_add(1);
    }
}

/// `operator.countOf(a, b)`: counts the items in `a` that are `b` by identity
/// or equality, matching CPython's `PySequence_Count` (which is why repeated
/// NaN objects and equal-but-distinct dicts are counted).
fn operator_count_of(iterable: i64, needle: i64) -> i64 {
    let Some(iterator) = sequence_search_start(iterable, "count") else {
        return NONE;
    };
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

/// The `operator` module attributes `module_get_default_named` resolves
/// itself: a double-underscore alias returns the canonical function value, so
/// `operator.__abs__ is operator.abs` holds. The value is the registry-cached
/// native function of the canonical name (see
/// [`value::native_function_cached`]), which is exactly what a read of the
/// canonical spelling returns.
fn getattr_module(module: &str, name: &str) -> Option<i64> {
    let canonical = canonical_name(name)?;
    let spec = stdlib::function(module, canonical)?;
    // Use the same module spelling a canonical read of this import name uses,
    // so `_operator.__abs__ is _operator.abs` holds as well.
    let module_name = stdlib::module(module).map(|spec| spec.name).unwrap_or("operator");
    Some(value::native_function_cached(
        module_name,
        spec.name,
        spec.max_args,
    ))
}

/// Names exported by `operator.__all__`: every public (non-`__dunder__`)
/// function the module namespace serves.
///
/// `Lib/test/test_operator.py` derives the expected set from `vars(operator)`
/// and `value.__module__`, so the list follows this module's own function
/// table, including `_operator`-only helpers such as `_compare_digest`,
/// `aiter` and `next`.
fn operator_all_names() -> Vec<&'static str> {
    stdlib::module("operator")
        .map(|spec| {
            spec.functions
                .iter()
                .map(|function| function.name)
                .filter(|name| !name.starts_with("__"))
                .collect()
        })
        .unwrap_or_default()
}

/// `operator.__all__` as a fresh string list.
fn operator_all() -> i64 {
    let list = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[list]);
    for name in operator_all_names() {
        let text = value::str_alloc(name.to_string());
        crate::heap::push_scoped_root(text);
        container::list_append(list, text);
    }
    crate::heap::release_roots(roots);
    list
}

/// Constants served outside the function table; only `__all__` is runtime
/// materialised.
fn operator_constant(name: &str) -> Option<i64> {
    match name {
        "__all__" => Some(operator_all()),
        _ => None,
    }
}

/// The direct numeric/comparison operator implemented by a native
/// `operator` function value, when one of the side-effect-free binary
/// spellings. Used by hot callers such as `functools.reduce` to avoid the
/// generic module dispatcher when no hooks observe the call.
pub(crate) fn function_binary_op(function: i64) -> Option<u32> {
    let func = value::as_function(function)?;
    let value::FunctionBody::Native { module, name } = &func.body else {
        return None;
    };
    if *module != "operator" {
        return None;
    }
    Some(match *name {
        "add" | "concat" => ops::OP_ADD,
        "sub" => ops::OP_SUB,
        "mul" => ops::OP_MUL,
        "truediv" => ops::OP_DIV,
        "floordiv" => ops::OP_FLOOR_DIV,
        "mod" => ops::OP_MOD,
        "pow" => ops::OP_POW,
        "eq" => ops::OP_EQ,
        "ne" => ops::OP_NE,
        "lt" => ops::OP_LT,
        "le" => ops::OP_LE,
        "gt" => ops::OP_GT,
        "ge" => ops::OP_GE,
        "lshift" => ops::OP_SHL,
        "rshift" => ops::OP_SHR,
        "matmul" => ops::OP_MATMUL,
        _ => return None,
    })
}

pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(operator_call),
    call_kw: Some(operator_call_kw),
    constant: Some(operator_constant),
    getattr_module: Some(getattr_module),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod identity_tests {
    use super::*;

    /// Every double-underscore attribute resolves to the canonical value,
    /// including its user-visible name (`operator.__abs__.__name__ == 'abs'`).
    #[test]
    fn dunder_aliases_match_their_canonical_function_value() {
        crate::exc::init();
        for (alias, canonical) in DUNDER_ALIASES {
            let spec = stdlib::function("operator", canonical).expect("canonical operator spec");
            assert_eq!(spec.name, canonical, "{alias}: canonical name mismatch");
            let alias_value = getattr_module("operator", alias).expect("alias served");
            let canonical_value =
                value::native_function_cached("operator", spec.name, spec.max_args);
            assert_eq!(alias_value, canonical_value, "{alias} != {canonical}");
            assert_eq!(value::function_name(alias_value), canonical);
        }
        // The accelerator spelling resolves to its own canonical value, the
        // one a read of `_operator.abs` returns.
        let alias_value = getattr_module("_operator", "__abs__").expect("_operator alias served");
        let canonical_value = value::native_function_cached("_operator", "abs", 1);
        assert_eq!(alias_value, canonical_value);
    }

    /// A direct module call with the alias spelling runs the canonical body.
    #[test]
    fn alias_calls_dispatch_to_the_canonical_body() {
        crate::exc::init();
        let argument = crate::ops::int_result(-7);
        assert_eq!(
            operator_call("__abs__", &[argument]),
            operator_call("abs", &[argument])
        );
        let pair = value::tuple_new(vec![argument]);
        let index = crate::ops::int_result(0);
        assert_eq!(
            operator_call("__getitem__", &[pair, index]),
            operator_call("getitem", &[pair, index])
        );
    }
}
