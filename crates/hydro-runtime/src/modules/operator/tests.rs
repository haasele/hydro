use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn operator_functions_cover_all_specs() {
    exc::init();
    assert_eq!(as_int(call("operator", "add", &[int(2), int(3)])), 5);
    assert_eq!(as_int(call("operator", "sub", &[int(2), int(3)])), -1);
    assert_eq!(as_int(call("operator", "mul", &[int(4), int(5)])), 20);
    assert_eq!(
        as_float(call("operator", "truediv", &[int(1), int(2)])),
        0.5
    );
    assert_eq!(as_int(call("operator", "floordiv", &[int(7), int(2)])), 3);
    assert_eq!(as_int(call("operator", "mod", &[int(7), int(2)])), 1);
    assert_eq!(as_int(call("operator", "pow", &[int(2), int(5)])), 32);
    assert_eq!(call("operator", "eq", &[int(1), int(1)]), TRUE);
    assert_eq!(call("operator", "ne", &[int(1), int(2)]), TRUE);
    assert_eq!(call("operator", "lt", &[int(1), int(2)]), TRUE);
    assert_eq!(call("operator", "le", &[int(2), int(2)]), TRUE);
    assert_eq!(call("operator", "gt", &[int(3), int(2)]), TRUE);
    assert_eq!(call("operator", "ge", &[int(2), int(3)]), FALSE);
    // `and_`/`or_`/`xor` are the bitwise operators (and set operations).
    assert_eq!(as_int(call("operator", "and_", &[int(6), int(3)])), 2);
    assert_eq!(as_int(call("operator", "xor", &[int(6), int(3)])), 5);
    assert_eq!(call("operator", "and_", &[TRUE, FALSE]), FALSE);
    assert_eq!(call("operator", "xor", &[TRUE, TRUE]), FALSE);
    assert_eq!(as_int(call("operator", "or_", &[int(6), int(3)])), 7);
    assert_eq!(as_int(call("operator", "or_", &[int(0), int(5)])), 5);
    let left = value::set_new(vec![int(1), int(2)]);
    let right = value::set_new(vec![int(2), int(3)]);
    let union = call("operator", "or_", &[left, right]);
    let members = value::as_set(union).expect("set");
    assert_eq!(members.len(), 3);
    assert_eq!(as_int(call("operator", "neg", &[int(5)])), -5);
    assert_eq!(call("operator", "not_", &[int(0)]), TRUE);
    assert_eq!(call("operator", "truth", &[int(0)]), FALSE);
    assert_eq!(call("operator", "truth", &[string("x")]), TRUE);
    assert!(!exc::pending());
}

#[test]
fn operator_index_returns_exact_integers() {
    exc::init();
    // Tagged ints and BigInts come back unchanged.
    let tagged = int(42);
    assert_eq!(call("operator", "index", &[tagged]), tagged);
    let big = value::bigint_new(BigInt::from(1u64) << 100);
    assert_eq!(call("operator", "index", &[big]), big);
    // `bool.__index__()` produces an exact int, not the bool itself.
    let one = call("operator", "index", &[TRUE]);
    assert!(value::is_int(one));
    assert_eq!(as_int(one), 1);
    let zero = call("operator", "index", &[FALSE]);
    assert!(value::is_int(zero));
    assert_eq!(as_int(zero), 0);
    assert!(!exc::pending());
    // `_operator` is the same module table.
    assert_eq!(call("_operator", "index", &[tagged]), tagged);
    assert!(!exc::pending());
}

#[test]
fn operator_index_calls_the_dunder_and_validates_its_result() {
    exc::init();
    extern "C" fn index_probe(_argv: *const i64) -> i64 {
        value::encode_int(7).expect("representable")
    }
    let method = value::function_new(
        index_probe as *const () as usize,
        1,
        "__index__".to_string(),
    );
    let methods = vec![("__index__".to_string(), method)];
    let class = value::class_new("Indexable".to_string(), NONE, methods);
    let instance = value::instance_new(class);
    assert_eq!(as_int(call("operator", "index", &[instance])), 7);
    assert!(!exc::pending());

    // A non-int `__index__` result is rejected with CPython's wording.
    exc::init();
    extern "C" fn bad_index_probe(_argv: *const i64) -> i64 {
        value::str_from_bytes(b"seven")
    }
    let bad_method = value::function_new(
        bad_index_probe as *const () as usize,
        1,
        "__index__".to_string(),
    );
    let bad_class = value::class_new(
        "BadIndexable".to_string(),
        NONE,
        vec![("__index__".to_string(), bad_method)],
    );
    let bad = value::instance_new(bad_class);
    assert_eq!(call("operator", "index", &[bad]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "__index__ returned non-int (type str)");

    // Objects without `__index__` report their type, ordinary values too.
    exc::init();
    let plain = value::instance_new(value::class_new("Plain".to_string(), NONE, Vec::new()));
    assert_eq!(call("operator", "index", &[plain]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "'Plain' object cannot be interpreted as an integer"
    );

    exc::init();
    assert_eq!(call("operator", "index", &[string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "'str' object cannot be interpreted as an integer"
    );

    exc::init();
    assert_eq!(call("operator", "index", &[value::float_new(1.5)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "'float' object cannot be interpreted as an integer"
    );
}

#[test]
fn operator_getitem_setitem_delitem_drive_the_subscript_protocol() {
    exc::init();
    // Reads go through the same paths as `a[b]`: sequences, strings and
    // mappings, including negative indices and missing keys' `KeyError`.
    let list = value::list_new(vec![int(1), int(2), int(3)]);
    assert_eq!(as_int(call("operator", "getitem", &[list, int(1)])), 2);
    assert_eq!(as_int(call("operator", "getitem", &[list, int(-1)])), 3);
    assert_eq!(
        value::as_str(call("operator", "getitem", &[string("abc"), int(1)])),
        Some("b")
    );
    let dict = value::dict_new(vec![(string("a"), int(4))]);
    assert_eq!(as_int(call("operator", "getitem", &[dict, string("a")])), 4);

    // Writes mutate the receiver in place and return `None`, exactly like
    // the statement form.
    assert_eq!(call("operator", "setitem", &[list, int(0), int(9)]), NONE);
    assert_eq!(as_int(call("operator", "getitem", &[list, int(0)])), 9);
    assert_eq!(
        call("operator", "setitem", &[dict, string("b"), int(5)]),
        NONE
    );
    assert_eq!(as_int(call("operator", "getitem", &[dict, string("b")])), 5);

    // Deletions shrink the receiver and also return `None`.
    assert_eq!(call("operator", "delitem", &[list, int(0)]), NONE);
    assert_eq!(as_int(call("operator", "getitem", &[list, int(0)])), 2);
    assert_eq!(call("operator", "delitem", &[dict, string("a")]), NONE);
    assert!(!exc::pending());
    let missing = call("operator", "getitem", &[dict, string("a")]);
    assert_eq!(missing, NONE);
    assert_eq!(exc::pending_tag(), crate::exc::KEY_ERROR as i64);
    assert_eq!(message(), "'a'");
    exc::init();

    // `_operator` is the same module table.
    assert_eq!(as_int(call("_operator", "getitem", &[list, int(0)])), 2);
    assert_eq!(call("_operator", "delitem", &[list, int(0)]), NONE);
    assert_eq!(as_int(call("_operator", "getitem", &[list, int(0)])), 3);
    assert!(!exc::pending());
}

#[test]
fn operator_subscript_errors_match_the_syntax() {
    // A non-subscriptable receiver and an out-of-range index report the
    // same messages as `a[b]`.
    exc::init();
    assert_eq!(call("operator", "getitem", &[int(1), int(0)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "'int' object is not subscriptable");

    exc::init();
    let list = value::list_new(vec![int(1)]);
    assert_eq!(call("operator", "getitem", &[list, int(3)]), NONE);
    assert_eq!(exc::pending_tag(), crate::exc::INDEX_ERROR as i64);
    assert_eq!(message(), "list index out of range");

    // Assignment and deletion on an immutable sequence fail like the
    // statement form.
    exc::init();
    let tuple = value::tuple_new(vec![int(1)]);
    assert_eq!(call("operator", "setitem", &[tuple, int(0), int(2)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "'tuple' object does not support item assignment");

    exc::init();
    assert_eq!(call("operator", "delitem", &[tuple, int(0)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "'tuple' object does not support item deletion");
}

#[test]
fn operator_getters_and_functools_helpers() {
    exc::init();
    let namespace = value::namespace_new(vec![("value".to_string(), int(4))]);
    let getter = call("operator", "attrgetter", &[string("value")]);
    assert_eq!(call_value(getter, &[namespace]), int(4));

    let list = value::list_new(vec![int(5)]);
    let item = call("operator", "itemgetter", &[int(0)]);
    assert_eq!(call_value(item, &[list]), int(5));

    let target = value::builtin_function_new(hydro_ir::Builtin::Str);
    let partial = call("functools", "partial", &[target, int(9)]);
    assert_eq!(value::as_str(call_value(partial, &[])), Some("9"));

    // `cache` wraps the decorated function in a real memoising
    // `_lru_cache_wrapper`; the wrapper is not the function itself.
    let cached_source = value::identity_function_new("cached_source");
    let cached = call("functools", "cache", &[cached_source]);
    assert!(!exc::pending(), "{}", message());
    assert_ne!(cached, cached_source);
    assert_eq!(call_value(cached, &[int(7)]), int(7));
    assert_eq!(call_value(cached, &[int(7)]), int(7));
    let info = method(cached, "cache_info", &[]);
    assert_eq!(value::instance_attr(info, "misses"), Some(int(1)));
    assert_eq!(value::instance_attr(info, "hits"), Some(int(1)));

    // `wraps` copies the wrapped function's metadata and records the
    // `__wrapped__` back-reference.
    let wrapped = value::identity_function_new("wrapped");
    let wrapper = value::identity_function_new("wrapper");
    let decorator = call("functools", "wraps", &[wrapped]);
    assert!(!exc::pending());
    assert_eq!(call_value(decorator, &[wrapper]), wrapper);
    assert_eq!(value::function_qualname(wrapper), "wrapped");
    assert_eq!(
        value::function_attribute(wrapper, "__wrapped__"),
        Some(wrapped)
    );

    // `lru_cache(maxsize, typed)` returns the decorator that installs the
    // same caching wrapper; a repeated call is served from the cache.
    let limited_source = value::identity_function_new("limited_source");
    let lru_decorator = call("functools", "lru_cache", &[int(16), FALSE]);
    assert!(!exc::pending(), "{}", message());
    let limited = call_value(lru_decorator, &[limited_source]);
    assert!(!exc::pending(), "{}", message());
    assert_ne!(limited, limited_source);
    assert_eq!(call_value(limited, &[int(3)]), int(3));
    assert_eq!(call_value(limited, &[int(3)]), int(3));
    let info = method(limited, "cache_info", &[]);
    assert_eq!(value::instance_attr(info, "hits"), Some(int(1)));
    assert_eq!(value::instance_attr(info, "misses"), Some(int(1)));
    assert!(!exc::pending());
}
