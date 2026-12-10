use super::*;

fn string(text: &str) -> i64 {
    value::str_from_bytes(text.as_bytes())
}

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable")
}

fn import_function() -> i64 {
    value::builtin_function_new(Builtin::Import)
}

fn pending_message() -> String {
    value::to_string(exc::pending_value())
}

/// Calls `__import__` through the runtime keyword binder, which is the
/// path a first-class `__import__` value (or a keyword call the frontend
/// cannot bind statically) takes.
fn call_import(positional: &[i64], pairs: &[i64]) -> i64 {
    assert_eq!(pairs.len() % 2, 0, "keyword pairs are name/value tuples");
    let function = import_function();
    core_builtins::call_kw(
        function,
        positional.len(),
        positional.as_ptr(),
        pairs.len() / 2,
        pairs.as_ptr(),
    )
}

#[test]
fn fromlist_list_selects_the_dotted_module() {
    exc::init();
    let name = string("os.path");
    let star = string("*");
    let fromlist = value::list_new(vec![star]);
    let pairs = [string("fromlist"), fromlist];
    let module = call_import(std::slice::from_ref(&name), &pairs);
    assert!(
        !exc::pending(),
        "unexpected exception: {}",
        pending_message()
    );
    assert_eq!(
        module,
        modules::registry_lookup("os.path").expect("os.path is registered")
    );
}

#[test]
fn fromlist_string_selects_the_dotted_module() {
    exc::init();
    let name = string("os.path");
    let fromlist = string("*");
    let pairs = [string("fromlist"), fromlist];
    let module = call_import(std::slice::from_ref(&name), &pairs);
    assert!(
        !exc::pending(),
        "unexpected exception: {}",
        pending_message()
    );
    assert_eq!(
        module,
        modules::registry_lookup("os.path").expect("os.path is registered")
    );
}

#[test]
fn level_zero_binds_by_keyword_with_globals_and_locals() {
    exc::init();
    let name = string("os.path");
    let globals = value::dict_new(Vec::new());
    let locals = value::dict_new(Vec::new());
    let fromlist = value::tuple_new(vec![string("abspath")]);
    // The parameter order need not match the declaration: the binder maps
    // every name onto its slot.
    let pairs = [
        string("level"),
        int(0),
        string("fromlist"),
        fromlist,
        string("locals"),
        locals,
        string("globals"),
        globals,
    ];
    let module = call_import(std::slice::from_ref(&name), &pairs);
    assert!(
        !exc::pending(),
        "unexpected exception: {}",
        pending_message()
    );
    assert_eq!(
        module,
        modules::registry_lookup("os.path").expect("os.path is registered")
    );
}

#[test]
fn duplicate_keyword_reports_multiple_values() {
    exc::init();
    let name = string("os.path");
    let pairs = [string("level"), int(0), string("level"), int(0)];
    let _ = call_import(std::slice::from_ref(&name), &pairs);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "__import__() got multiple values for argument 'level'"
    );
    exc::clear();
}

#[test]
fn positional_and_keyword_conflict_reports_multiple_values() {
    exc::init();
    let args = [string("os.path")];
    let pairs = [string("name"), string("os.path")];
    let _ = call_import(&args, &pairs);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "__import__() got multiple values for argument 'name'"
    );
    exc::clear();
}

#[test]
fn unknown_keyword_is_rejected() {
    exc::init();
    let name = string("os.path");
    let pairs = [string("bogus"), int(1)];
    let _ = call_import(std::slice::from_ref(&name), &pairs);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "__import__() got an unexpected keyword argument 'bogus'"
    );
    exc::clear();
}

#[test]
fn missing_name_is_reported() {
    exc::init();
    let pairs = [string("level"), int(0)];
    let _ = call_import(&[], &pairs);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "__import__() missing required argument 'name' (pos 1)"
    );
    exc::clear();
}

#[test]
fn positional_five_slot_vector_selects_the_dotted_module() {
    exc::init();
    // The compiled direct `__import__` lowering passes the five slots
    // positionally: name, globals, locals, fromlist, level.
    let args = [
        string("os.path"),
        NONE,
        NONE,
        value::tuple_new(vec![string("*")]),
        int(0),
    ];
    let module = core_builtins::call_builtin(Builtin::Import, args.len(), args.as_ptr());
    assert!(
        !exc::pending(),
        "unexpected exception: {}",
        pending_message()
    );
    assert_eq!(
        module,
        modules::registry_lookup("os.path").expect("os.path is registered")
    );
}

#[test]
fn iter_callable_forwards_to_the_core_iterator() {
    exc::init();
    // `list()` with no arguments returns a fresh empty list per call.
    let source = value::builtin_function_new(Builtin::List);
    let sentinel = value::list_new(Vec::new());
    let iterator = call("iter", &[source, sentinel]);
    assert!(
        !exc::pending(),
        "unexpected exception: {}",
        pending_message()
    );
    assert_eq!(value::type_name(iterator), "iterator");

    // The first result already equals the sentinel, so iteration ends.
    assert_eq!(call("next", &[iterator]), NONE);
    assert_eq!(exc::pending_tag(), exc::STOP_ITERATION as i64);
    exc::clear();
}

#[test]
fn pow_supports_two_and_three_argument_forms() {
    exc::init();
    assert_eq!(
        value::as_integer(call("pow", &[int(2), int(10)])),
        Some(1024)
    );
    // An explicit `mod=None` selects the two-argument form.
    assert_eq!(
        value::as_integer(call("pow", &[int(2), int(10), NONE])),
        Some(1024)
    );
    assert_eq!(
        value::as_integer(call("pow", &[int(2), int(10), int(5)])),
        Some(4)
    );
    // The result's sign follows the modulus, like CPython.
    assert_eq!(
        value::as_integer(call("pow", &[int(2), int(3), int(-5)])),
        Some(-2)
    );
    // A negative exponent uses the modular inverse.
    assert_eq!(
        value::as_integer(call("pow", &[int(3), int(-1), int(7)])),
        Some(5)
    );
    // The arbitrary-precision constant `_pydecimal` computes at import.
    let modulus = BigInt::from(2_305_843_009_213_693_951i64); // 2^61 - 1
    let exponent = &modulus - BigInt::from(2);
    let hashed = call(
        "pow",
        &[
            int(10),
            value::bigint_new(exponent),
            value::bigint_new(modulus.clone()),
        ],
    );
    assert!(
        !exc::pending(),
        "unexpected exception: {}",
        pending_message()
    );
    let hashed = value::as_integer(hashed).expect("fits i64");
    assert!(BigInt::from(hashed) < modulus);

    // A base that is not invertible, and a zero modulus, are ValueErrors.
    assert_eq!(call("pow", &[int(2), int(-1), int(4)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    assert_eq!(call("pow", &[int(2), int(3), int(0)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    // A non-integer operand is rejected by the three-argument form.
    assert_eq!(call("pow", &[value::float_new(2.0), int(3), int(5)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}
