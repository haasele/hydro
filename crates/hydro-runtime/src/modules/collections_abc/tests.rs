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
<<<<<<< HEAD
    // idempotent and leaves the token alone. The baseline includes the
    // builtin edges `_collections_abc` installs on import.
    let token = abc::call("get_cache_token", &[]);
=======
    // idempotent and leaves the token alone. The native container edges
    // recorded while materialising the ABCs are the baseline.
    let token = value::as_integer(abc::call("get_cache_token", &[])).unwrap_or(-1);
    assert!(token >= 1);
>>>>>>> main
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
<<<<<<< HEAD
    // `_collections_abc` registers the builtin containers on import, so
    // `{}` already matches `Mapping`; re-registering is idempotent.
=======
    // `_collections_abc` registers `dict` with `MutableMapping`; materialising
    // `Mapping` records that native edge, so the instance matches immediately.
>>>>>>> main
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
<<<<<<< HEAD
    // `dict` is registered under both `Mapping` and `MutableMapping`, as in
    // CPython.
=======
    // `dict` is a virtual subclass of `MutableMapping` (and therefore of
    // `Mapping`), exactly like CPython.
>>>>>>> main
    assert_eq!(builtins::isinstance(empty, mutable_mapping), value::TRUE);
    assert!(!exc::pending());
}

#[test]
fn sequence_registration_of_native_types_matches_instances() {
    let _guard = guard();
    reset();
    let sequence = constant("Sequence");
<<<<<<< HEAD
    let tuple_builtin = value::builtin_function_new(hydro_ir::Builtin::Tuple);
    assert_eq!(register(sequence, tuple_builtin), tuple_builtin);
    assert!(!exc::pending());
    let empty = value::tuple_new(Vec::new());
    assert_eq!(builtins::isinstance(empty, sequence), value::TRUE);
    // `str` is one of the native sequence spellings registered on import.
    assert_eq!(
        builtins::isinstance(value::str_alloc("x".to_string()), sequence),
        value::TRUE
=======
    // `_collections_abc` registers these native constructors with
    // `Sequence`; the registration happens with the ABC class.
    for (item, label) in [
        (value::tuple_new(Vec::new()), "tuple"),
        (value::str_alloc("x".to_string()), "str"),
        (value::bytes_new(Vec::new()), "bytes"),
        (value::range_new(0, 1, 1), "range"),
    ] {
        assert_eq!(
            builtins::isinstance(item, sequence),
            value::TRUE,
            "{label} is a Sequence"
        );
    }
    // An unrelated value is not inferred structurally from arbitrary methods.
    assert_eq!(
        builtins::isinstance(value::set_new(Vec::new()), sequence),
        value::FALSE
>>>>>>> main
    );
    // Re-registering a native type is idempotent and returns its argument.
    let tuple_builtin = value::builtin_function_new(hydro_ir::Builtin::Tuple);
    assert_eq!(register(sequence, tuple_builtin), tuple_builtin);
    assert!(!exc::pending());
}

#[test]
fn register_returns_its_argument_and_handles_self_and_duplicates() {
    let _guard = guard();
    reset();
    let mapping = constant("Mapping");
    let base = abc::call("get_cache_token", &[]);
    // Self registration is a real-subclass case: no edge, same result.
    assert_eq!(register(mapping, mapping), mapping);
    assert!(!exc::pending());
<<<<<<< HEAD
    assert_eq!(abc::call("get_cache_token", &[]), base);
=======
    let token = value::as_integer(abc::call("get_cache_token", &[])).unwrap_or(-1);
>>>>>>> main

    // The registered object is returned unchanged (CPython's
    // `ABCMeta.register` contract), never `None` and never the ABC.
    let subclass = class_new("Bag".to_string(), NONE, Vec::new());
    assert_eq!(register(mapping, subclass), subclass);
<<<<<<< HEAD
    let bumped = crate::ops::int_result(value::as_integer(base).unwrap() + 1);
    assert_eq!(abc::call("get_cache_token", &[]), bumped);
    assert_eq!(register(mapping, subclass), subclass);
    assert_eq!(abc::call("get_cache_token", &[]), bumped);
=======
    assert_eq!(
        value::as_integer(abc::call("get_cache_token", &[])),
        Some(token + 1)
    );
    assert_eq!(register(mapping, subclass), subclass);
    assert_eq!(
        value::as_integer(abc::call("get_cache_token", &[])),
        Some(token + 1)
    );
>>>>>>> main
}

#[test]
fn register_rejects_non_classes_with_type_error() {
    let _guard = guard();
    reset();
    let mapping = constant("Mapping");
    let base = abc::call("get_cache_token", &[]);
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
<<<<<<< HEAD
    assert_eq!(abc::call("get_cache_token", &[]), base);
=======
>>>>>>> main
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
fn structural_hooks_match_cpython_check_methods() {
    let _guard = guard();
    reset();
    let iterator = constant("Iterator");
    let iterable = constant("Iterable");
    let collection = constant("Collection");
    let sized = constant("Sized");
    let container = constant("Container");

    // Native iterator values satisfy the Iterator/Iterable hooks; the hook
    // checks the native type's C slots, not only its namespace.
    let items = value::list_new(vec![int(1)]);
    let native = crate::iter::iter_of(items);
    assert_eq!(builtins::isinstance(native, iterator), value::TRUE);
    assert_eq!(builtins::isinstance(native, iterable), value::TRUE);
    assert_eq!(builtins::isinstance(native, sized), value::FALSE);
    assert_eq!(builtins::isinstance(native, container), value::FALSE);

    // A user class with `__iter__` and `__next__` is an Iterator structurally.
    let user_iter = value::native_function_new("_collections_abc", "_test_probe_iter", 1);
    let user_next = value::native_function_new("_collections_abc", "_test_probe_iter", 1);
    let user_len = value::native_function_new("_collections_abc", "_test_probe_len", 1);
    let user_contains =
        value::native_function_new("_collections_abc", "_test_probe_contains", 2);
    let roots = heap::root_values(&[user_iter, user_next, user_len, user_contains]);
    let iterator_class = class_new(
        "UserIterator".to_string(),
        NONE,
        vec![
            ("__iter__".to_string(), user_iter),
            ("__next__".to_string(), user_next),
        ],
    );
    let iterable_only = class_new(
        "UserIterable".to_string(),
        NONE,
        vec![("__iter__".to_string(), user_iter)],
    );
    let collection_class = class_new(
        "UserCollection".to_string(),
        NONE,
        vec![
            ("__iter__".to_string(), user_iter),
            ("__len__".to_string(), user_len),
            ("__contains__".to_string(), user_contains),
        ],
    );
    heap::release_roots(roots);

    assert_eq!(
        builtins::isinstance(value::instance_new(iterator_class), iterator),
        value::TRUE
    );
    assert_eq!(
        builtins::isinstance(value::instance_new(iterable_only), iterable),
        value::TRUE
    );
    assert_eq!(
        builtins::isinstance(value::instance_new(iterable_only), iterator),
        value::FALSE
    );
    assert_eq!(
        builtins::isinstance(value::instance_new(collection_class), collection),
        value::TRUE
    );
    // A class whose `__next__` is `None` leaves the iterator slot empty.
    let disabled = class_new(
        "DisabledIterator".to_string(),
        NONE,
        vec![
            ("__iter__".to_string(), user_iter),
            ("__next__".to_string(), NONE),
        ],
    );
    assert_eq!(
        builtins::isinstance(value::instance_new(disabled), iterator),
        value::FALSE
    );
    assert!(!exc::pending());
}

#[test]
fn native_types_are_registered_with_their_cpython_abcs() {
    let _guard = guard();
    reset();
    let mapping = constant("Mapping");
    let mutable_mapping = constant("MutableMapping");
    let set = constant("Set");
    let mutable_set = constant("MutableSet");
    let keys_view = constant("KeysView");

    let dict = value::dict_new(Vec::new());
    assert_eq!(builtins::isinstance(dict, mapping), value::TRUE);
    assert_eq!(builtins::isinstance(dict, mutable_mapping), value::TRUE);

    let empty_set = value::set_new(Vec::new());
    assert_eq!(builtins::isinstance(empty_set, set), value::TRUE);
    assert_eq!(builtins::isinstance(empty_set, mutable_set), value::TRUE);

    let keys = value::dict_view_new(value::dict_new(Vec::new()), value::DictViewKind::Keys);
    assert_eq!(builtins::isinstance(keys, keys_view), value::TRUE);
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

// -------------------------------------------------------------------------
// Concrete mixins on user subclasses
// -------------------------------------------------------------------------

/// Builds `class <name>(<base>)` whose own methods are the native probe
/// bodies, so a Rust-side class exercises the same dispatch a compiled
/// subclass does.
fn subclass(name: &str, base: &str, entries: &[(&'static str, &'static str, usize)]) -> i64 {
    let base = constant(base);
    assert!(!exc::pending());
    let mut markers = Vec::new();
    let mut methods = Vec::new();
    for &(method, native, arity) in entries {
        let function = value::native_function_new("_collections_abc", native, arity);
        markers.push(heap::root_values(std::slice::from_ref(&function)));
        methods.push((method.to_string(), function, MethodKind::Normal));
    }
    let base_root = heap::root_values(std::slice::from_ref(&base));
    let class = value::class_new_multi(name.to_string(), vec![base], NONE, methods, Vec::new());
    heap::release_roots(base_root);
    for marker in markers.into_iter().rev() {
        heap::release_roots(marker);
    }
    assert!(!exc::pending());
    class
}

fn int(value_in: i64) -> i64 {
    ops::int_result(value_in)
}

fn key(text: &str) -> i64 {
    value::str_alloc(text.to_string())
}

fn attach_data(instance: i64, data: i64) {
    let roots = heap::root_values(&[instance, data]);
    value::instance_setattr(instance, "_data".to_string(), data);
    heap::release_roots(roots);
}

fn mapping_class(name: &str) -> i64 {
    subclass(
        name,
        "MutableMapping",
        &[
            ("__getitem__", "_test_probe_getitem", 2),
            ("__setitem__", "_test_probe_setitem", 3),
            ("__delitem__", "_test_probe_delitem", 2),
            ("__iter__", "_test_probe_iter", 1),
            ("__len__", "_test_probe_len", 1),
        ],
    )
}

fn mapping_with(entries: &[(&str, i64)]) -> i64 {
    let class = mapping_class("ProbeMapping");
    let instance = value::instance_new(class);
    for &(text, value_in) in entries {
        container::subscript_set(instance, key(text), value_in);
        assert!(!exc::pending());
    }
    instance
}

fn list_values(list: i64) -> Vec<i64> {
    value::as_list(list).map(|items| items.to_vec()).unwrap_or_default()
}

#[test]
fn mapping_mixins_dispatch_through_the_subclass() {
    let _guard = guard();
    reset();
    let map = mapping_with(&[("a", int(1)), ("b", int(2))]);

    assert_eq!(super::call_method(map, b"get", &[key("a")]), int(1));
    assert_eq!(super::call_method(map, b"get", &[key("z")]), NONE);
    assert_eq!(
        super::call_method(map, b"get", &[key("z"), int(9)]),
        int(9)
    );
    // Keyword spelling: `D.get(k, default=...)` binds through the declared
    // parameter names.
    let default_name = key("default");
    let missing = key("z");
    let keyword_args = [default_name, int(9)];
    let roots = heap::root_values(&[default_name, missing]);
    let keyword_result = methods::call_kw(
        map,
        b"get".as_ptr(),
        3,
        1,
        [missing].as_ptr(),
        1,
        keyword_args.as_ptr(),
    );
    heap::release_roots(roots);
    assert_eq!(keyword_result, int(9));
    assert!(!exc::pending());
    assert_eq!(
        super::call_method(map, b"__contains__", &[key("a")]),
        value::TRUE
    );
    assert_eq!(
        super::call_method(map, b"__contains__", &[key("z")]),
        value::FALSE
    );
    assert_eq!(builtins::len(map), int(2));
    assert!(!exc::pending());

    // Views: live mapping views with the `Set` base for keys/items.
    let keys = super::call_method(map, b"keys", &[]);
    assert!(value::as_instance(keys).is_some(), "keys() is not a view");
    assert_eq!(builtins::len(keys), int(2));
    assert_eq!(builtins::isinstance(keys, constant("Set")), value::TRUE);
    assert_eq!(
        ops::binop(ops::OP_IN, key("a"), keys),
        value::TRUE
    );
    assert_eq!(list_values(builtins::list_from(keys)).len(), 2);
    assert!(!exc::pending());

    let items = super::call_method(map, b"items", &[]);
    let item_list = builtins::list_from(items);
    let pairs = list_values(item_list);
    assert_eq!(pairs.len(), 2);
    for pair in pairs {
        let pair = value::as_tuple(pair).expect("item is a tuple");
        assert_eq!(pair.len(), 2);
    }
    let values = super::call_method(map, b"values", &[]);
    assert_eq!(builtins::len(values), int(2));
    assert_eq!(list_values(builtins::list_from(values)).len(), 2);
    assert!(!exc::pending());

    // `__eq__`/`__ne__` build dicts through `items()` on both operands.
    let other = mapping_with(&[("a", int(1)), ("b", int(2))]);
    assert_eq!(
        super::call_method(map, b"__eq__", &[other]),
        value::TRUE
    );
    assert_eq!(
        super::call_method(map, b"__ne__", &[other]),
        value::FALSE
    );
    container::subscript_set(other, key("b"), int(3));
    assert!(!exc::pending());
    assert_eq!(
        super::call_method(map, b"__eq__", &[other]),
        value::FALSE
    );
    assert_eq!(
        super::call_method(map, b"__ne__", &[other]),
        value::TRUE
    );
    assert!(!exc::pending());

    // `_collections_abc` registers `dict` with `Mapping`, so a plain dict is a
    // mapping operand for the mixin even though the runtime's global
    // `isinstance` only answers after an explicit registration.
    let plain = value::dict_new(vec![(key("a"), int(1)), (key("b"), int(2))]);
    let plain_roots = heap::root_values(std::slice::from_ref(&plain));
    assert_eq!(
        super::call_method(map, b"__eq__", &[plain]),
        value::TRUE
    );
    heap::release_roots(plain_roots);
    assert!(!exc::pending());
}

#[test]
fn mutable_mapping_mixins_use_the_subclass_item_protocol() {
    let _guard = guard();
    reset();
    let map = mapping_with(&[]);

    // setdefault inserts on a miss and returns the existing value otherwise.
    assert_eq!(
        super::call_method(map, b"setdefault", &[key("a"), int(1)]),
        int(1)
    );
    assert_eq!(
        super::call_method(map, b"setdefault", &[key("a"), int(2)]),
        int(1)
    );
    assert!(!exc::pending());

    // update from a native dict (a registered Mapping) and from an iterable
    // of pairs.
    let source = value::dict_new(vec![(key("b"), int(2))]);
    super::call_method(map, b"update", &[source]);
    assert!(!exc::pending());
    let pairs = value::list_new(vec![value::tuple_new(vec![key("c"), int(3)])]);
    super::call_method(map, b"update", &[pairs]);
    assert!(!exc::pending());
    // `D.update(**kwds)` inserts the keyword tail after the positional source.
    let kw_name = key("d");
    let kw_value = int(4);
    let keyword_pair = [kw_name, kw_value];
    let roots = heap::root_values(std::slice::from_ref(&kw_name));
    methods::call_kw(
        map,
        b"update".as_ptr(),
        6,
        0,
        std::ptr::null(),
        1,
        keyword_pair.as_ptr(),
    );
    heap::release_roots(roots);
    assert!(!exc::pending());
    assert_eq!(builtins::len(map), int(4));
    assert_eq!(super::call_method(map, b"get", &[key("d")]), int(4));

    // pop with and without a default.
    assert_eq!(super::call_method(map, b"pop", &[key("b")]), int(2));
    assert_eq!(
        super::call_method(map, b"pop", &[key("missing"), int(7)]),
        int(7)
    );
    super::call_method(map, b"pop", &[key("missing")]);
    assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
    exc::clear();

    // popitem returns a (key, value) pair and removes it.
    let before = builtins::len(map);
    let item = super::call_method(map, b"popitem", &[]);
    assert!(!exc::pending());
    let pair = value::as_tuple(item).expect("popitem returns a tuple");
    assert_eq!(pair.len(), 2);
    assert_eq!(builtins::len(map), crate::ops::binop(ops::OP_SUB, before, int(1)));

    // clear drains the mapping through popitem.
    super::call_method(map, b"clear", &[]);
    assert!(!exc::pending());
    assert_eq!(builtins::len(map), int(0));
    super::call_method(map, b"popitem", &[]);
    assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
    exc::clear();
}

fn sequence_with(elements: Vec<i64>) -> i64 {
    let class = subclass(
        "ProbeSequence",
        "Sequence",
        &[
            ("__getitem__", "_test_probe_getitem", 2),
            ("__len__", "_test_probe_len", 1),
        ],
    );
    let instance = value::instance_new(class);
    attach_data(instance, value::list_new(elements));
    instance
}

#[test]
fn sequence_mixins_run_over_the_index_protocol() {
    let _guard = guard();
    reset();
    let sequence = sequence_with(vec![int(1), int(2), int(2), int(3)]);

    let items = list_values(builtins::list_from(sequence));
    assert_eq!(items, vec![int(1), int(2), int(2), int(3)]);
    assert_eq!(
        super::call_method(sequence, b"__contains__", &[int(2)]),
        value::TRUE
    );
    assert_eq!(
        super::call_method(sequence, b"__contains__", &[int(9)]),
        value::FALSE
    );
    assert_eq!(super::call_method(sequence, b"count", &[int(2)]), int(2));
    assert_eq!(super::call_method(sequence, b"index", &[int(2)]), int(1));
    assert_eq!(
        super::call_method(sequence, b"index", &[int(2), int(2)]),
        int(2)
    );
    assert_eq!(
        super::call_method(sequence, b"index", &[int(2), int(-3)]),
        int(1)
    );
    super::call_method(sequence, b"index", &[int(2), int(0), int(1)]);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    exc::clear();
    assert!(!exc::pending());

    let reversed = super::call_method(sequence, b"__reversed__", &[]);
    let reversed = list_values(builtins::list_from(reversed));
    assert_eq!(reversed, vec![int(3), int(2), int(2), int(1)]);
}

fn set_class(name: &str) -> i64 {
    subclass(
        name,
        "MutableSet",
        &[
            ("__contains__", "_test_probe_contains", 2),
            ("__iter__", "_test_probe_iter", 1),
            ("__len__", "_test_probe_len", 1),
            ("add", "_test_probe_add", 2),
            ("discard", "_test_probe_discard", 2),
            ("__init__", "_test_probe_init_set", 2),
        ],
    )
}

fn set_with(elements: Vec<i64>) -> i64 {
    let instance = value::instance_new(set_class("ProbeSet"));
    attach_data(instance, value::set_new(elements));
    instance
}

fn set_members(instance: i64) -> Vec<i64> {
    let mut members = list_values(builtins::list_from(instance));
    members.sort_by_key(|&member| value::as_integer(member).unwrap_or(0));
    members
}

#[test]
fn set_mixins_compare_combine_and_mutate() {
    let _guard = guard();
    reset();
    let left = set_with(vec![int(1), int(2), int(3)]);
    let right = set_with(vec![int(2), int(3), int(4)]);

    // Comparisons
    assert_eq!(
        super::call_method(left, b"__le__", &[set_with(vec![int(1), int(2), int(3), int(4)])]),
        value::TRUE
    );
    assert_eq!(
        super::call_method(left, b"__le__", &[right]),
        value::FALSE
    );
    assert_eq!(
        super::call_method(left, b"__lt__", &[set_with(vec![int(1), int(2), int(3), int(4)])]),
        value::TRUE
    );
    assert_eq!(
        super::call_method(left, b"__eq__", &[set_with(vec![int(1), int(2), int(3)])]),
        value::TRUE
    );
    assert_eq!(
        super::call_method(left, b"__ne__", &[right]),
        value::TRUE
    );
    assert!(!exc::pending());

    // Set operations construct their result through `cls(iterable)`.
    let intersection = super::call_method(left, b"__and__", &[right]);
    assert!(value::as_instance(intersection).is_some());
    assert_eq!(set_members(intersection), vec![int(2), int(3)]);

    let union = super::call_method(left, b"__or__", &[right]);
    assert_eq!(set_members(union), vec![int(1), int(2), int(3), int(4)]);

    let difference = super::call_method(left, b"__sub__", &[right]);
    assert_eq!(set_members(difference), vec![int(1)]);

    let symmetric = super::call_method(left, b"__xor__", &[right]);
    assert_eq!(set_members(symmetric), vec![int(1), int(4)]);

    let native = value::set_new(vec![int(9), int(10)]);
    assert_eq!(
        super::call_method(left, b"isdisjoint", &[native]),
        value::TRUE
    );
    let overlapping = value::set_new(vec![int(3)]);
    assert_eq!(
        super::call_method(left, b"isdisjoint", &[overlapping]),
        value::FALSE
    );
    assert!(!exc::pending());

    // MutableSet mutators
    super::call_method(left, b"remove", &[int(1)]);
    assert!(!exc::pending());
    assert_eq!(set_members(left), vec![int(2), int(3)]);
    super::call_method(left, b"remove", &[int(1)]);
    assert_eq!(exc::pending_tag(), KEY_ERROR as i64);
    exc::clear();

    super::call_method(left, b"add", &[int(7)]);
    assert!(set_members(left).contains(&int(7)));
    let popped = super::call_method(left, b"pop", &[]);
    assert!(!exc::pending());
    assert!(!set_members(left).contains(&popped));
    super::call_method(left, b"clear", &[]);
    assert!(!exc::pending());
    assert_eq!(builtins::len(left), int(0));

    let target = set_with(vec![int(1), int(2)]);
    super::call_method(target, b"__ior__", &[right]);
    assert_eq!(set_members(target), vec![int(1), int(2), int(3), int(4)]);
    super::call_method(target, b"__iand__", &[set_with(vec![int(2), int(3)])]);
    assert_eq!(set_members(target), vec![int(2), int(3)]);
    super::call_method(target, b"__ixor__", &[set_with(vec![int(3), int(4)])]);
    assert_eq!(set_members(target), vec![int(2), int(4)]);
    super::call_method(target, b"__isub__", &[set_with(vec![int(4)])]);
    assert_eq!(set_members(target), vec![int(2)]);
    assert!(!exc::pending());
}
