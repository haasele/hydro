#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{as_class, encode_int};

fn text(s: &str) -> i64 {
    value::str_alloc(s.to_string())
}

#[test]
fn placeholder_names_are_native_classes() {
    exc::init();
    for name in CLASSES {
        if matches!(*name, "NoneType" | "EllipsisType" | "NotImplementedType") {
            continue;
        }
        let class = as_class(constant(name)).expect("class value");
        assert_eq!(class.name, *name);
        assert_eq!(class.base, NONE);
        assert!(class.methods.is_empty());
    }
    assert!(!exc::pending());
}

/// Regression for the GC-rooting bug: a scoped `root_values` marker taken
/// before the shared function class is created must not be able to release
/// it, and the registry cache must validate/re-root on every hit.
///
/// This mirrors the pydantic_core sequence (`import pydantic_core; import
/// gc; gc.collect(); type(lambda: 0)`), where a container builder's release
/// marker used to truncate the class root and let the collector recycle the
/// cell, so `types.FunctionType` became a string or a function.
#[test]
fn function_type_class_survives_release_and_collection() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    crate::heap::reset();
    let probe = value::native_function_new("types", "_function_type_probe", 0);
    // The marker exists before the class is rooted.
    let outer = crate::heap::root_values(&[probe]);
    let class = function_type_class();
    assert_eq!(value::type_class(probe), class);
    crate::heap::release_roots(outer);
    let _ = crate::heap::collect();
    assert!(crate::heap::is_registered_class_value(class));
    assert_eq!(function_type_class(), class);
    assert_eq!(
        as_class(class).map(|state| state.name.as_str()),
        Some("function")
    );
    // A function created after the collection still reports the class.
    let function = value::native_function_new("types", "_function_after_gc", 0);
    let function_root = crate::heap::root_values(&[function]);
    assert_eq!(value::type_class(function), class);
    crate::heap::release_roots(function_root);
    assert_eq!(constant("FunctionType"), class);
    // Repeated hits re-root idempotently: no permanent-root growth.
    let count = crate::heap::permanent_root_count();
    assert_eq!(function_type_class(), class);
    assert_eq!(crate::heap::permanent_root_count(), count);
}

/// The `types.function` registry entry belongs to the heap generation that
/// created it; a new generation (reset) must rebuild it instead of handing
/// back a tagged value whose cell the freed heap reused.
#[test]
fn function_type_class_rebuilds_for_a_new_generation() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    crate::heap::reset();
    let first = function_type_class();
    assert!(crate::heap::is_registered_class_value(first));
    // Skip `exc::init` so the registry entry survives into the new heap.
    crate::heap::reset();
    let second = function_type_class();
    assert!(crate::heap::is_registered_class_value(second));
    assert_eq!(
        as_class(second).map(|state| state.name.as_str()),
        Some("function")
    );
    assert_eq!(function_type_class(), second);
}

extern "C" fn body_writes_attributes(argv: *const i64) -> i64 {
    // SAFETY: the wrapper calling convention passes the namespace dict as
    // the single argument.
    let namespace = unsafe { *argv };
    for (name, number) in [("x", 0i64), ("y", 1)] {
        let key = value::str_alloc(name.to_string());
        let item = value::encode_int(number).expect("tagged int");
        let roots = crate::heap::root_values(&[key, item]);
        crate::container::dict_set(namespace, key, item);
        crate::heap::release_roots(roots);
    }
    NONE
}

extern "C" fn body_writes_method(argv: *const i64) -> i64 {
    // SAFETY: see [`body_writes_attributes`].
    let namespace = unsafe { *argv };
    let key = value::str_alloc("f".to_string());
    let method = value::native_function_new("types", "_new_class_test_method", 0);
    let roots = crate::heap::root_values(&[key, method]);
    crate::container::dict_set(namespace, key, method);
    crate::heap::release_roots(roots);
    NONE
}

extern "C" fn returns_seven(_argv: *const i64) -> i64 {
    value::encode_int(7).expect("tagged int")
}

extern "C" fn returns_first_argument(argv: *const i64) -> i64 {
    // SAFETY: the wrapper calling convention passes at least one argument.
    unsafe { *argv }
}

/// `types.MethodType(function, instance)` produces a callable bound method
/// whose `__func__`/`__self__` are the inputs and whose call prepends the
/// instance, on both construction paths (the class call the compiler emits and
/// the module-call arm).
#[test]
fn method_type_constructs_bound_methods() {
    exc::init();
    let function = value::function_new(
        returns_first_argument as *const () as usize,
        1,
        "probe".to_string(),
    );
    let receiver_class = value::class_new("Receiver".to_string(), NONE, Vec::new());
    let receiver = value::instance_new(receiver_class);
    let roots = crate::heap::root_values(&[function, receiver]);
    let class = method_type_class();
    assert_eq!(constant("MethodType"), class);

    // The `types.MethodType(...)` call the compiler emits is a class call.
    let method = crate::builtins::call(class, 2, [function, receiver].as_ptr());
    assert!(!exc::pending(), "MethodType class call raised");
    assert_eq!(value::type_class(method), class);
    assert_eq!(value::instance_attr(method, "__func__"), Some(function));
    assert_eq!(value::instance_attr(method, "__self__"), Some(receiver));
    assert_eq!(
        crate::builtins::call(method, 0, std::ptr::null()),
        receiver
    );
    assert!(!exc::pending());

    // The module-call arm builds the same value.
    let direct = call("MethodType", &[function, receiver]);
    let method_roots = crate::heap::root_values(&[method, direct]);
    assert!(!exc::pending(), "MethodType module call raised");
    assert_eq!(value::type_class(direct), class);
    assert_eq!(value::instance_attr(direct, "__func__"), Some(function));
    assert_eq!(value::instance_attr(direct, "__self__"), Some(receiver));

    // `__get__` returns the method itself in both descriptor slots.
    let get_args = [receiver, value::object_class()];
    let got = methods::call(method, b"__get__".as_ptr(), 7, 2, get_args.as_ptr());
    assert_eq!(got, method);
    assert!(!exc::pending());

    // Equal functions and the identical receiver compare equal and hash
    // equally.
    let equal = crate::core::ops::binop(crate::core::ops::OP_EQ, method, direct);
    assert_eq!(equal, value::TRUE);
    let method_hash = crate::builtins::hash(method);
    let direct_hash = crate::builtins::hash(direct);
    assert!(!exc::pending(), "hash raised");
    assert_eq!(method_hash, direct_hash);
    // A different bound receiver is not equal.
    let other = value::instance_new(receiver_class);
    let other_roots = crate::heap::root_values(&[other]);
    let other_method = call("MethodType", &[function, other]);
    assert!(!exc::pending());
    let unequal = crate::core::ops::binop(crate::core::ops::OP_EQ, method, other_method);
    assert_eq!(unequal, value::FALSE);
    heap::release_roots(other_roots);
    heap::release_roots(method_roots);

    heap::release_roots(roots);
}

#[test]
fn method_type_attributes_are_read_only() {
    exc::init();
    let function = value::native_function_new("builtins", "id", 1);
    let receiver = value::instance_new(value::class_new("Receiver".to_string(), NONE, Vec::new()));
    let roots = crate::heap::root_values(&[function, receiver]);
    let method = call("MethodType", &[function, receiver]);
    assert!(!exc::pending());

    // Unknown reads forward to the underlying function and report its
    // AttributeError.
    let missing = methods::getattr(method, b"unknown_attr".as_ptr(), 12);
    assert_eq!(missing, NONE);
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
    // `__name__` forwards too.
    let name = methods::getattr(method, b"__name__".as_ptr(), 8);
    assert!(!exc::pending());
    assert_eq!(value::as_str(name), Some("id"));

    // Assignment and deletion of any attribute raise AttributeError, as do
    // attempts to rebind the metadata slots.
    for attribute in ["unknown_attr", "__func__", "__self__"] {
        let result = methods::setattr(
            method,
            attribute.as_ptr(),
            attribute.len(),
            value::encode_int(2).unwrap_or(NONE),
        );
        assert_eq!(result, NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        exc::clear();
        let result = methods::delete_attr(method, attribute.as_ptr(), attribute.len());
        assert_eq!(result, NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        exc::clear();
    }

    heap::release_roots(roots);
}

#[test]
fn method_type_rejects_non_callables_and_none_receivers() {
    exc::init();
    let receiver = value::instance_new(value::class_new("Receiver".to_string(), NONE, Vec::new()));
    let not_callable = value::encode_int(3).unwrap_or(NONE);
    let roots = crate::heap::root_values(&[receiver, not_callable]);
    assert_eq!(call("MethodType", &[not_callable, receiver]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("first argument must be callable"));
    exc::clear();

    let function = value::native_function_new("builtins", "id", 1);
    let roots2 = crate::heap::root_values(&[function]);
    assert_eq!(call("MethodType", &[function, NONE]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("instance must not be None"));
    exc::clear();

    heap::release_roots(roots2);
    heap::release_roots(roots);
}

#[test]
fn new_class_defaults_create_an_empty_class() {
    exc::init();
    let class = new_class(&[text("C")], &[]);
    assert!(!exc::pending(), "new_class raised");
    assert_eq!(as_class(class).map(|state| state.name.as_str()), Some("C"));
    assert!(!exc::pending());
}

#[test]
fn new_class_runs_exec_body_before_creation() {
    exc::init();
    let bases = value::tuple_new(Vec::new());
    let kwds = value::dict_new(Vec::new());
    let body = value::function_new(
        body_writes_attributes as *const () as usize,
        1,
        "body".to_string(),
    );
    let class = new_class(&[text("C"), bases, kwds, body], &[]);
    assert!(!exc::pending(), "new_class raised");
    let state = as_class(class).expect("class value");
    assert_eq!(state.name, "C");
    // Both namespace entries were installed before the class existed.
    match value::class_own_lookup(class, "x") {
        Some(value::ClassEntry::Attr(item)) => {
            assert_eq!(value::as_integer(item), Some(0))
        }
        _ => panic!("exec_body attribute x is missing"),
    }
    match value::class_own_lookup(class, "y") {
        Some(value::ClassEntry::Attr(item)) => {
            assert_eq!(value::as_integer(item), Some(1))
        }
        _ => panic!("exec_body attribute y is missing"),
    }

    // A function placed in the namespace becomes a bound method.
    let kwds = value::dict_new(Vec::new());
    let body = value::function_new(
        body_writes_method as *const () as usize,
        1,
        "body".to_string(),
    );
    let class = new_class(&[text("D"), value::tuple_new(Vec::new()), kwds, body], &[]);
    assert!(!exc::pending(), "new_class raised");
    assert!(matches!(
        value::class_own_lookup(class, "f"),
        Some(value::ClassEntry::Method(MethodKind::Normal, _))
    ));
}

#[test]
fn new_class_honors_metaclass_from_kwds_without_mutating_it() {
    exc::init();
    let meta = value::class_new("Meta".to_string(), value::native_type_class(), Vec::new());
    let kwds = value::dict_new(vec![(text("metaclass"), meta)]);
    let class = new_class(&[text("C"), value::tuple_new(Vec::new()), kwds], &[]);
    assert!(!exc::pending(), "new_class raised");
    assert_eq!(as_class(class).map(|state| state.name.as_str()), Some("C"));
    assert_eq!(value::class_metaclass(class), meta);
    // `kwds` is copied, never mutated (CPython's `dict(kwds)`).
    assert_eq!(value::as_dict(kwds).map(|pairs| pairs.len()), Some(1));

    // A non-class callable metaclass is called directly.
    let factory = value::function_new(
        returns_seven as *const () as usize,
        3,
        "factory".to_string(),
    );
    let kwds = value::dict_new(vec![(text("metaclass"), factory)]);
    let result = new_class(&[text("C"), value::tuple_new(Vec::new()), kwds], &[]);
    assert!(!exc::pending(), "callable metaclass raised");
    assert_eq!(value::as_integer(result), Some(7));
}

#[test]
fn new_class_rejects_invalid_bases_and_kwds() {
    exc::init();
    new_class(&[text("C"), text("not bases")], &[]);
    assert!(exc::pending());
    exc::clear();

    new_class(
        &[text("C"), value::tuple_new(Vec::new()), text("not kwds")],
        &[],
    );
    assert!(exc::pending());
    exc::clear();

    new_class(&[value::encode_int(1).unwrap()], &[]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn new_class_function_value_is_cached() {
    exc::init();
    let function = new_class_function();
    assert_eq!(function, new_class_function());
    assert!(value::as_function(function).is_some());
}

#[test]
fn simple_namespace_without_attributes_is_empty() {
    exc::init();
    let namespace = call("SimpleNamespace", &[]);
    assert_eq!(
        value::instance_class_value(namespace),
        Some(simple_namespace_class())
    );
    let pairs = value::instance_attributes(namespace)
        .expect("instance attributes")
        .snapshot();
    assert!(pairs.iter().all(|(name, _)| name.starts_with('\u{0}')));
    assert!(!exc::pending());
}

#[test]
fn simple_namespace_copies_mapping_attributes() {
    exc::init();
    let mapping = value::dict_new(vec![
        (text("name"), text("rich")),
        (text("width"), encode_int(80).unwrap()),
    ]);
    let namespace = call("SimpleNamespace", &[mapping]);
    assert!(!exc::pending());
    let pairs = value::instance_attributes(namespace)
        .expect("instance attributes")
        .snapshot();
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].0, "name");
    assert_eq!(value::as_str(pairs[0].1), Some("rich"));
    assert_eq!(pairs[1].0, "width");
    assert_eq!(value::as_integer(pairs[1].1), Some(80));
}

#[test]
fn simple_namespace_exposes_its_live_instance_dict() {
    exc::init();
    let namespace = call("SimpleNamespace", &[]);
    assert!(!exc::pending());
    let dict = value::instance_dict(namespace).expect("live dict");
    let key = text("x");
    let roots = crate::heap::root_values(&[dict, key, encode_int(1).unwrap()]);
    crate::container::dict_set(dict, key, encode_int(1).unwrap());
    crate::heap::release_roots(roots);
    // Mutating `__dict__` is visible through attribute access, like CPython.
    let stored = methods::getattr(namespace, b"x".as_ptr(), 1);
    assert_eq!(value::as_integer(stored), Some(1));
    assert_eq!(value::instance_dict(namespace), Some(dict));
}

#[test]
fn simple_namespace_repr_and_equality_follow_cpython() {
    exc::init();
    let left = call("SimpleNamespace", &[]);
    let right = call("SimpleNamespace", &[]);
    assert_eq!(value::repr(left), "namespace()");
    let pair = [left, right];
    assert_eq!(simple_namespace_eq(pair.as_ptr()), value::TRUE);
    let mixed = [left, text("other")];
    assert_eq!(
        simple_namespace_eq(mixed.as_ptr()),
        value::NOT_IMPLEMENTED
    );
    value::instance_setattr(left, "x".to_string(), encode_int(1).unwrap());
    assert_eq!(value::repr(left), "namespace(x=1)");
    assert_eq!(simple_namespace_eq(pair.as_ptr()), value::FALSE);
    assert_eq!(simple_namespace_ne(pair.as_ptr()), value::TRUE);
}

#[test]
fn simple_namespace_is_a_class_with_a_pprint_repr_dispatch_key() {
    exc::init();
    let class = simple_namespace_class();
    assert_eq!(class, constant("SimpleNamespace"));
    assert_eq!(
        class,
        class_value("types", "SimpleNamespace").expect("class value")
    );
    // `pprint` reads the name off its `_types` alias; both spellings must
    // hand out the identical class.
    assert_eq!(
        class,
        crate::modules::module_get_by_name("_types", "SimpleNamespace")
    );
    assert!(!exc::pending(), "_types.SimpleNamespace raised");
    assert!(as_class(class).is_some(), "module value must be a class");
    // `pprint` needs `SimpleNamespace.__repr__` to exist and be callable
    // while the module body runs; the dispatch table also requires a
    // stable key, so repeated class reads must be one function object.
    // `repr` dispatches through the method slot, so the entry is a method.
    assert!(
        matches!(
            value::class_lookup(class, "__repr__"),
            Some(value::ClassEntry::Method(MethodKind::Normal, _))
        ),
        "SimpleNamespace.__repr__ must be a method"
    );
    let attr_name = "__repr__";
    let key = methods::getattr(class, attr_name.as_ptr(), attr_name.len());
    assert!(!exc::pending(), "SimpleNamespace.__repr__ raised");
    assert!(
        value::as_function(key).is_some(),
        "SimpleNamespace.__repr__ must be callable"
    );
    assert_eq!(
        key,
        methods::getattr(class, attr_name.as_ptr(), attr_name.len()),
        "repeated __repr__ reads must share identity"
    );
    let dispatch = value::dict_new(Vec::new());
    let handler = value::native_function_new("pprint", "_pprint_simplenamespace", 0);
    crate::container::dict_set(dispatch, key, handler);
    assert!(!exc::pending(), "dispatch insert raised");
    assert!(
        crate::container::dict_find(value::as_dict(dispatch).expect("dispatch dict"), key)
            .is_some(),
        "dispatch lost the class repr key"
    );
    // Construction returns a real instance of the cached class.
    let namespace = call("SimpleNamespace", &[]);
    assert!(!exc::pending());
    assert_eq!(value::instance_class_value(namespace), Some(class));
}

#[test]
fn simple_namespace_rejects_non_mappings() {
    exc::init();
    call("SimpleNamespace", &[text("not a mapping")]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn descriptor_type_names_classify_bound_builtin_methods() {
    exc::init();
    let method_descriptor = constant("MethodDescriptorType");
    assert!(value::as_function(method_descriptor).is_some());
    assert_eq!(method_descriptor, constant("MethodDescriptorType"));
    // `str.join` is an unbound method of the builtin type; `''.join` is a
    // method bound to an instance.
    let str_type = crate::modules::builtins::constant("str");
    let unbound = value::bound_method_new(str_type, "join".to_string());
    let bound = value::bound_method_new(text(""), "join".to_string());
    assert_eq!(
        type_check_target(unbound, "MethodDescriptorType"),
        Some(true)
    );
    assert_eq!(
        type_check_target(bound, "MethodDescriptorType"),
        Some(false)
    );
    assert_eq!(
        type_check_target(bound, "BuiltinMethodType"),
        Some(true)
    );
    // `int.from_bytes` is a classmethod reached through its type.
    let int_type = crate::modules::builtins::constant("int");
    let from_bytes = value::bound_method_new(int_type, "from_bytes".to_string());
    assert_eq!(
        type_check_target(from_bytes, "BuiltinMethodType"),
        Some(true)
    );
    assert_eq!(
        type_check_target(from_bytes, "MethodDescriptorType"),
        Some(false)
    );
    assert!(!exc::pending());
}

#[test]
fn unknown_names_raise_attribute_error() {
    exc::init();
    constant("Missing");
    assert!(exc::pending());
    exc::clear();
    call("missing", &[]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn cell_type_is_a_cached_class_with_contents() {
    exc::init();
    let class = cell_type_class();
    assert_eq!(class, constant("CellType"));
    assert_eq!(
        as_class(class).map(|class| class.name.as_str()),
        Some("CellType")
    );

    let value = encode_int(42).unwrap();
    let cell = call("CellType", &[value]);
    assert!(!exc::pending());
    assert_eq!(value::instance_class_value(cell), Some(class));
    let read = methods::getattr(cell, b"cell_contents".as_ptr(), "cell_contents".len());
    assert_eq!(value::as_integer(read), Some(42));
}

extern "C" fn get_value(argv: *const i64) -> i64 {
    // SAFETY: `__get__` passes the instance first.
    let instance = unsafe { *argv };
    value::instance_attr(instance, "value").unwrap_or(NONE)
}

extern "C" fn set_value(argv: *const i64) -> i64 {
    // SAFETY: `__set__` passes `(instance, value)`.
    let instance = unsafe { *argv };
    let new_value = unsafe { *argv.add(1) };
    value::instance_setattr(instance, "value".to_string(), new_value);
    NONE
}

extern "C" fn delete_value(_argv: *const i64) -> i64 {
    encode_int(777).unwrap()
}

fn wrapper(entry: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    value::function_new(entry as *const () as usize, arity, name.to_string())
}

fn plain_instance() -> i64 {
    let class = value::class_new("Holder".to_string(), NONE, Vec::new());
    value::instance_new(class)
}

#[test]
fn dynamic_class_attribute_is_cached_and_validates() {
    exc::init();
    let class = dynamic_class_attribute_class();
    assert_eq!(class, constant("DynamicClassAttribute"));
    assert_eq!(
        class,
        class_value("types", "DynamicClassAttribute").expect("class")
    );
    assert!(class_value("other", "DynamicClassAttribute").is_none());

    let fget = wrapper(get_value, 1, "get_value");
    let descriptor = call("DynamicClassAttribute", &[fget]);
    assert!(!exc::pending());
    assert_eq!(value::instance_attr(descriptor, "fget"), Some(fget));
    assert_eq!(value::instance_attr(descriptor, "fset"), Some(NONE));
    assert_eq!(
        value::instance_attr(descriptor, "overwrite_doc"),
        Some(value::TRUE)
    );

    // Keyword construction through the keyword-aware entry point.
    exc::init();
    let from_kw = call_kw("DynamicClassAttribute", &[], &[("fget".to_string(), fget)]);
    assert_eq!(value::instance_attr(from_kw, "fget"), Some(fget));
    assert!(!exc::pending());
    call_kw("DynamicClassAttribute", &[], &[("bogus".to_string(), NONE)]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn dynamic_class_attribute_dispatches_accessors() {
    exc::init();
    let fget = wrapper(get_value, 1, "get_value");
    let fset = wrapper(set_value, 2, "set_value");
    let fdel = wrapper(delete_value, 1, "delete_value");
    let descriptor = call("DynamicClassAttribute", &[fget, fset, fdel]);
    let instance = plain_instance();
    value::instance_setattr(instance, "value".to_string(), encode_int(5).unwrap());

    let read = call("_dca_get", &[descriptor, instance, NONE]);
    assert_eq!(value::as_integer(read), Some(5));

    // `__set__` forwards to fset.
    call("_dca_set", &[descriptor, instance, encode_int(9).unwrap()]);
    assert_eq!(
        value::instance_attr(instance, "value").and_then(value::as_integer),
        Some(9)
    );

    // `__delete__` forwards to fdel and returns its result.
    let deleted = call("_dca_delete", &[descriptor, instance]);
    assert_eq!(value::as_integer(deleted), Some(777));

    // Class access raises AttributeError, like CPython.
    exc::init();
    call("_dca_get", &[descriptor, NONE, NONE]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
    exc::clear();

    // An abstract getter makes class access return the descriptor.
    let is_abstract = call("DynamicClassAttribute", &[fget]);
    value::instance_setattr(is_abstract, "__isabstractmethod__".to_string(), value::TRUE);
    assert_eq!(call("_dca_get", &[is_abstract, NONE, NONE]), is_abstract);
    assert!(!exc::pending());
}

#[test]
fn dynamic_class_attribute_missing_accessors_raise() {
    exc::init();
    let descriptor = call("DynamicClassAttribute", &[]);
    let instance = plain_instance();
    exc::init();
    call("_dca_get", &[descriptor, instance, NONE]);
    assert!(exc::pending());
    assert_eq!(
        value::to_string(exc::pending_value()),
        "unreadable attribute"
    );
    exc::init();
    call("_dca_set", &[descriptor, instance, NONE]);
    assert!(exc::pending());
    assert_eq!(
        value::to_string(exc::pending_value()),
        "can't set attribute"
    );
    exc::init();
    call("_dca_delete", &[descriptor, instance]);
    assert!(exc::pending());
    assert_eq!(
        value::to_string(exc::pending_value()),
        "can't delete attribute"
    );
    exc::clear();
}

#[test]
fn dynamic_class_attribute_copies_keep_the_class_and_accessors() {
    exc::init();
    let fget = wrapper(get_value, 1, "get_value");
    let fset = wrapper(set_value, 2, "set_value");
    let descriptor = call("DynamicClassAttribute", &[fget, fset]);
    let new_getter = wrapper(get_value, 1, "new_getter");
    let copy = call("_dca_getter", &[descriptor, new_getter]);
    assert_eq!(
        value::instance_class_value(copy),
        Some(dynamic_class_attribute_class())
    );
    assert_eq!(value::instance_attr(copy, "fget"), Some(new_getter));
    assert_eq!(value::instance_attr(copy, "fset"), Some(fset));

    let new_setter = wrapper(set_value, 2, "new_setter");
    let copy = call("_dca_setter", &[descriptor, new_setter]);
    assert_eq!(value::instance_attr(copy, "fget"), Some(fget));
    assert_eq!(value::instance_attr(copy, "fset"), Some(new_setter));

    let new_deleter = wrapper(delete_value, 1, "new_deleter");
    let copy = call("_dca_deleter", &[descriptor, new_deleter]);
    assert_eq!(value::instance_attr(copy, "fdel"), Some(new_deleter));
    assert!(!exc::pending());
}

#[test]
fn get_original_bases_reports_declared_and_recorded_bases() {
    exc::init();
    let bare = value::class_new("Bare".to_string(), NONE, Vec::new());
    assert_eq!(
        value::as_tuple(call("get_original_bases", &[bare])).map(|items| items.to_vec()),
        Some(vec![value::object_class()])
    );

    let base = value::class_new("Base".to_string(), NONE, Vec::new());
    let derived = value::class_new("Derived".to_string(), base, Vec::new());
    assert_eq!(
        value::as_tuple(call("get_original_bases", &[derived])).map(|items| items.to_vec()),
        Some(vec![base])
    );

    // `__orig_bases__` in the class namespace is authoritative.
    let original = value::tuple_new(vec![base]);
    let recorded = value::class_new_full(
        "Recorded".to_string(),
        NONE,
        Vec::new(),
        vec![("__orig_bases__".to_string(), original)],
    );
    assert_eq!(call("get_original_bases", &[recorded]), original);
    assert!(!exc::pending());

    exc::init();
    let _ = call("get_original_bases", &[NONE]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value())
        .contains("Expected an instance of type, not 'NoneType'"));
    exc::clear();
}

#[test]
fn coroutine_keeps_generator_functions_and_rejects_non_callables() {
    exc::init();
    // A generator function keeps its identity, like CPython (which only
    // rewrites its code flags).
    let function = value::function_new_with_flags(
        1,
        0,
        "gen".to_string(),
        value::FUNCTION_FLAG_GENERATOR,
    );
    let roots = crate::heap::root_values(&[function]);
    assert_eq!(call("coroutine", &[function]), function);
    assert!(!exc::pending());
    crate::heap::release_roots(roots);

    // A non-callable is rejected with CPython's message.
    exc::init();
    assert_eq!(call("coroutine", &[encode_int(3).unwrap_or(NONE)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("expects a callable"));
    exc::clear();
}

/// `types.CapsuleType` is CPython's C-only `PyCapsule_Type`: a real class and
/// the exact object `type(capsule)` reports.
///
/// The class is the cached `PyCapsule` class rather than a dedicated predicate
/// function, so identity checks hold and the module member has a type
/// (`isinstance(types.CapsuleType, type)`) like in CPython.
#[test]
fn capsule_type_is_the_cached_pycapsule_class() {
    exc::init();
    let capsule = value::capsule_new(0x1234, Some("probe.capsule".to_string()));
    let class = capsule_type_class();
    assert_eq!(value::type_class(capsule), class);
    assert_eq!(
        as_class(class).map(|state| state.name.as_str()),
        Some("PyCapsule")
    );
    assert_eq!(attribute("CapsuleType"), Some(class));
    assert_eq!(attribute("CapsuleType"), Some(value::type_class(capsule)));
    // Generated by `attribute` rather than the central spec table, but still
    // advertised by `types.__all__`.
    assert!(names().contains(&"CapsuleType"));
    assert!(!exc::pending());
}

/// Declares a native method with a full parameter signature, the shape the
/// shared method binder dispatches.
fn native_method(
    name: &'static str,
    parameters: &[&str],
    entry: extern "C" fn(*const i64) -> i64,
) -> i64 {
    let function = value::native_function_new("types", name, usize::MAX);
    let signature = parameters
        .iter()
        .map(|parameter| value::ParamMeta {
            name: (*parameter).to_string(),
            kind: ParamKind::Positional,
            default: None,
        })
        .collect();
    value::function_set_signature(function, signature);
    value::function_set_full_entry(function, entry as *const () as usize);
    function
}

/// `_TestMeta.__prepare__`: returns the namespace registered by the test.
extern "C" fn prepare_namespace_entry(_argv: *const i64) -> i64 {
    crate::core::globals::registry_get("types.test.prepare_namespace").unwrap_or(NONE)
}

/// `__mro_entries__(bases)`: returns the tuple registered by the test.
extern "C" fn mro_entries_entry(_argv: *const i64) -> i64 {
    crate::core::globals::registry_get("types.test.mro_entries").unwrap_or(NONE)
}

#[test]
fn prepare_class_derives_the_metaclass_and_calls_prepare() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let expected = value::dict_new(vec![(text("marker"), value::TRUE)]);
    let prepare = native_method(
        "_TestMeta.__prepare__",
        &["cls", "name", "bases"],
        prepare_namespace_entry,
    );
    let roots = crate::heap::root_values(&[expected, prepare]);
    crate::core::globals::registry_set("types.test.prepare_namespace", expected);
    let meta = value::class_new_multi(
        "A".to_string(),
        vec![value::native_type_class()],
        NONE,
        vec![(
            "__prepare__".to_string(),
            prepare,
            MethodKind::Classmethod,
        )],
        Vec::new(),
    );
    crate::heap::release_roots(roots);
    assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    let meta_roots = crate::heap::root_values(&[meta]);
    let plain = value::class_new("B".to_string(), NONE, Vec::new());
    let with_meta = value::class_new_multi(
        "C".to_string(),
        Vec::new(),
        meta,
        Vec::new(),
        Vec::new(),
    );
    assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    assert_eq!(value::class_metaclass(with_meta), meta);

    let bases = value::tuple_new(vec![plain, with_meta]);
    let kwds = value::dict_new(vec![(text("metaclass"), value::native_type_class())]);
    let call_roots = crate::heap::root_values(&[plain, with_meta, bases, kwds]);
    let result = prepare_class(&[text("D"), bases, kwds]);
    assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    let parts = value::as_tuple(result)
        .map(|items| items.to_vec())
        .expect("prepare_class returns a tuple");
    assert_eq!(parts.len(), 3);
    // The most derived metaclass of `(B, C)` is `A`, not the explicit `type`.
    assert_eq!(parts[0], meta);
    // `__prepare__` supplied the namespace, and the caller's kwds lost only
    // the `metaclass` entry.
    assert_eq!(parts[1], expected);
    assert_eq!(value::as_dict(parts[2]).map(|pairs| pairs.len()), Some(0));
    crate::heap::release_roots(call_roots);
    crate::heap::release_roots(meta_roots);
}

#[test]
fn resolve_bases_runs_mro_entries_and_keeps_unchanged_tuples() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let first = value::class_new("First".to_string(), NONE, Vec::new());
    let second = value::class_new("Second".to_string(), NONE, Vec::new());
    let roots = crate::heap::root_values(&[first, second]);

    // Already classes (or no hook): the original tuple object is returned.
    let empty = value::tuple_new(Vec::new());
    assert_eq!(resolve_bases(empty), empty);
    let unchanged = value::tuple_new(vec![first, second]);
    assert_eq!(resolve_bases(unchanged), unchanged);
    assert!(!exc::pending());

    // A non-class base with `__mro_entries__` is expanded.
    let produced = value::tuple_new(vec![first]);
    crate::core::globals::registry_set("types.test.mro_entries", produced);
    let hook = native_method(
        "_TestBase.__mro_entries__",
        &["self", "bases"],
        mro_entries_entry,
    );
    let holder = value::class_new_full(
        "C".to_string(),
        NONE,
        vec![(
            "__mro_entries__".to_string(),
            hook,
            MethodKind::Normal,
        )],
        Vec::new(),
    );
    let instance = value::instance_new(holder);
    let bases = value::tuple_new(vec![instance]);
    let resolved = resolve_bases(bases);
    assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    assert_eq!(
        value::as_tuple(resolved).map(|items| items.to_vec()),
        Some(vec![first])
    );

    // A typing spelling adds `Generic` after its origin; a builtin-shaped
    // alias keeps the origin alone.
    let int_field = value::class_new("int".to_string(), NONE, Vec::new());
    let int_roots = crate::heap::root_values(&[int_field]);
    let list_alias = crate::core::container::subscript(
        crate::modules::typing::constant("List"),
        int_field,
    );
    assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    let alias_roots = crate::heap::root_values(&[list_alias]);
    let bases = value::tuple_new(vec![list_alias]);
    let bases_roots = crate::heap::root_values(&[bases]);
    let resolved = resolve_bases(bases);
    assert!(!exc::pending(), "{}", value::to_string(exc::pending_value()));
    let items = value::as_tuple(resolved)
        .map(|items| items.to_vec())
        .expect("alias resolution returns a tuple");
    assert_eq!(items.len(), 2);
    assert_eq!(value::class_display_name(items[0]), Some("list"));
    assert_eq!(value::class_display_name(items[1]), Some("Generic"));

    crate::heap::release_roots(bases_roots);
    crate::heap::release_roots(alias_roots);
    crate::heap::release_roots(int_roots);
    crate::heap::release_roots(roots);
}
