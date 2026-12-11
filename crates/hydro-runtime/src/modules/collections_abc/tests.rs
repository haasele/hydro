use super::*;
use crate::builtins;
use crate::value::class_new;

/// The class cache, the abstract markers and the virtual-edge list all
/// live in the process-wide globals side store; serialise the tests that
/// reset or read them.
fn guard() -> std::sync::MutexGuard<'static, ()> {
    crate::heap::heap_reset_test_guard()
}

fn reset() {
    exc::init();
    globals::reset();
}

/// Calls `abc_class.register(subclass)` exactly as the frontend emits a
/// method call on a class value.
fn register(abc_class: i64, subclass: i64) -> i64 {
    let name = b"register";
    let argv = [subclass];
    crate::methods::call(abc_class, name.as_ptr(), name.len(), 1, argv.as_ptr())
}

#[test]
fn every_abc_is_an_abcmeta_class() {
    let _guard = guard();
    reset();
    for name in [
        "Hashable",
        "Iterable",
        "Mapping",
        "MutableSet",
        "Sequence",
        "Buffer",
    ] {
        let class = constant(name);
        assert!(!exc::pending(), "{name}");
        let metaclass = value::class_metaclass(class);
        assert_ne!(metaclass, NONE, "{name} has no explicit metaclass");
        assert_eq!(
            value::class_display_name(metaclass),
            Some("ABCMeta"),
            "{name}'s metaclass is not ABCMeta"
        );
        // `register` lives on the metaclass, as in CPython, and is
        // reachable through ordinary class lookup.
        assert!(
            value::class_lookup(metaclass, "register").is_some(),
            "{name} cannot reach ABCMeta.register"
        );
        // The ABC's own namespace does not shadow it.
        assert!(
            !value::class_namespace(class)
                .iter()
                .any(|(entry, _)| entry.as_str() == "register"),
            "{name} stores its own register"
        );
    }
}

#[test]
fn mutable_set_registration_makes_weakset_an_instance() {
    let _guard = guard();
    reset();
    let mutable_set = constant("MutableSet");
    // `weakref.WeakSet` is a plain class registered from Python.
    let weak_set = class_new("WeakSet".to_string(), NONE, Vec::new());
    assert!(!exc::pending());
    assert_eq!(
        builtins::issubclass(weak_set, mutable_set),
        value::FALSE,
        "an unregistered class must not be a virtual subclass"
    );

    assert_eq!(register(mutable_set, weak_set), weak_set);
    assert!(!exc::pending());

    assert_eq!(builtins::issubclass(weak_set, mutable_set), value::TRUE);
    assert_eq!(
        builtins::isinstance(value::instance_new(weak_set), mutable_set),
        value::TRUE
    );
    // Subclasses of the registered class inherit the virtual edge.
    let derived = class_new("DerivedWeakSet".to_string(), weak_set, Vec::new());
    assert_eq!(builtins::issubclass(derived, mutable_set), value::TRUE);
    assert_eq!(
        builtins::isinstance(value::instance_new(derived), mutable_set),
        value::TRUE
    );
    // The edge was recorded on `MutableSet`, so its real ancestor `Set`
    // answers too (CPython walks the registries of every subclass).
    assert_eq!(builtins::issubclass(weak_set, constant("Set")), value::TRUE);

    // Registration bumps `get_cache_token()` once; repeating it is
    // idempotent and leaves the token alone. The native container edges
    // recorded while materialising the ABCs are the baseline.
    let token = value::as_integer(abc::call("get_cache_token", &[])).unwrap_or(-1);
    assert!(token >= 1);
    assert_eq!(register(mutable_set, weak_set), weak_set);
    assert_eq!(
        value::as_integer(abc::call("get_cache_token", &[])),
        Some(token)
    );
    assert!(!exc::pending());
}

#[test]
fn mapping_registration_covers_the_dict_and_copy_scenarios() {
    let _guard = guard();
    reset();
    let mapping = constant("Mapping");
    let empty = value::dict_new(Vec::new());
    assert!(!exc::pending());
    // `_collections_abc` registers `dict` with `MutableMapping`; materialising
    // `Mapping` records that native edge, so the instance matches immediately.
    assert_eq!(builtins::isinstance(empty, mapping), value::TRUE);

    let dict_builtin = value::builtin_function_new(hydro_ir::Builtin::Dict);
    assert_eq!(register(mapping, dict_builtin), dict_builtin);
    assert!(!exc::pending());
    assert_eq!(builtins::isinstance(empty, mapping), value::TRUE);

    // `MutableMapping` is a real subclass of `Mapping`, so it keeps its
    // own registry: registering there answers for `Mapping` too but not
    // the other way round.
    let mutable_mapping = constant("MutableMapping");
    let custom = class_new("CustomDict".to_string(), NONE, Vec::new());
    assert_eq!(register(mutable_mapping, custom), custom);
    assert_eq!(builtins::issubclass(custom, mapping), value::TRUE);
    assert_eq!(builtins::issubclass(custom, mutable_mapping), value::TRUE);
    assert_eq!(
        builtins::isinstance(value::instance_new(custom), mapping),
        value::TRUE
    );
    // `dict` is a virtual subclass of `MutableMapping` (and therefore of
    // `Mapping`), exactly like CPython.
    assert_eq!(builtins::isinstance(empty, mutable_mapping), value::TRUE);
    assert!(!exc::pending());
}

#[test]
fn sequence_registration_of_native_types_matches_instances() {
    let _guard = guard();
    reset();
    let sequence = constant("Sequence");
    // `Sequence.register(tuple)`/`(str)`/`(bytes)`/`(range)`/`(memoryview)`
    // run when the ABC is materialised.
    let empty = value::tuple_new(Vec::new());
    assert_eq!(builtins::isinstance(empty, sequence), value::TRUE);
    assert_eq!(
        builtins::isinstance(value::str_alloc("x".to_string()), sequence),
        value::TRUE
    );
    let tuple_builtin = value::builtin_function_new(hydro_ir::Builtin::Tuple);
    assert_eq!(register(sequence, tuple_builtin), tuple_builtin);
    assert!(!exc::pending());
}

#[test]
fn register_returns_its_argument_and_handles_self_and_duplicates() {
    let _guard = guard();
    reset();
    let mapping = constant("Mapping");
    // Self registration is a real-subclass case: no edge, same result.
    assert_eq!(register(mapping, mapping), mapping);
    assert!(!exc::pending());
    let token = value::as_integer(abc::call("get_cache_token", &[])).unwrap_or(-1);

    // The registered object is returned unchanged (CPython's
    // `ABCMeta.register` contract), never `None` and never the ABC.
    let subclass = class_new("Bag".to_string(), NONE, Vec::new());
    assert_eq!(register(mapping, subclass), subclass);
    assert_eq!(
        value::as_integer(abc::call("get_cache_token", &[])),
        Some(token + 1)
    );
    assert_eq!(register(mapping, subclass), subclass);
    assert_eq!(
        value::as_integer(abc::call("get_cache_token", &[])),
        Some(token + 1)
    );
}

#[test]
fn register_rejects_non_classes_with_type_error() {
    let _guard = guard();
    reset();
    let mapping = constant("Mapping");
    let payload = value::str_alloc("payload".to_string());
    register(mapping, payload);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    // Registering against a non-ABC class keeps `ABCMeta.register`'s
    // error, not a silent success.
    let plain = class_new("Plain".to_string(), NONE, Vec::new());
    let subclass = class_new("Target".to_string(), NONE, Vec::new());
    abc::call("ABCMeta.register", &[plain, subclass]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn buffer_registration_and_structural_hook_still_work() {
    let _guard = guard();
    reset();
    let buffer = constant("Buffer");
    // Structural match without a registration (`__subclasshook__`).
    let bytes_builtin = value::builtin_function_new(hydro_ir::Builtin::Bytes);
    assert_eq!(builtins::issubclass(bytes_builtin, buffer), value::TRUE);
    assert_eq!(
        builtins::isinstance(value::bytes_new(Vec::new()), buffer),
        value::TRUE
    );
    // A plain class only matches once registered.
    let plain = class_new("Plain".to_string(), NONE, Vec::new());
    assert_eq!(builtins::issubclass(plain, buffer), value::FALSE);
    assert_eq!(register(buffer, plain), plain);
    assert_eq!(builtins::issubclass(plain, buffer), value::TRUE);
    assert!(!exc::pending());
}

#[test]
fn native_containers_match_the_registered_abcs() {
    let _guard = guard();
    reset();
    let sequence = constant("Sequence");
    let mutable_sequence = constant("MutableSequence");
    let reversible = constant("Reversible");
    assert_eq!(
        builtins::isinstance(value::tuple_new(Vec::new()), sequence),
        value::TRUE
    );
    assert_eq!(
        builtins::isinstance(value::list_new(Vec::new()), mutable_sequence),
        value::TRUE
    );
    // `Sequence` really derives from `Reversible`, so a mutable sequence is
    // reversible without a second registration.
    assert_eq!(
        builtins::isinstance(value::list_new(Vec::new()), reversible),
        value::TRUE
    );
    assert_eq!(
        builtins::isinstance(value::str_alloc("x".to_string()), sequence),
        value::TRUE
    );
    // `array.array` is a native class registered by `_collections_abc`'s
    // module-level `MutableSequence.register(array)`, like CPython's
    // `test_array_is_sequence`.
    let array = crate::modules::array_mod::constant("array").expect("array class");
    let array_instance = value::instance_new(array);
    assert_eq!(
        builtins::isinstance(array_instance, mutable_sequence),
        value::TRUE
    );
    assert_eq!(builtins::isinstance(array_instance, reversible), value::TRUE);
    assert!(!exc::pending());
}

#[test]
fn unknown_constants_raise_attribute_error() {
    let _guard = guard();
    reset();
    constant("Missing");
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
}
