#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{as_class, class_new, class_new_multi, str_alloc};

/// The edge counter and the module-global store are process-wide;
/// serialise the tests that reset or read them.
fn guard() -> std::sync::MutexGuard<'static, ()> {
    crate::heap::heap_reset_test_guard()
}

fn reset() {
    exc::init();
    globals::reset();
    VIRTUAL_EDGES.store(0, Ordering::Relaxed);
}

fn abc_metaclass() -> i64 {
    let metaclass = constant("ABCMeta");
    assert!(!exc::pending());
    metaclass
}

fn number_abc() -> i64 {
    let metaclass = abc_metaclass();
    class_new_multi(
        "Number".to_string(),
        Vec::new(),
        metaclass,
        Vec::new(),
        Vec::new(),
    )
}

/// Builds a synthetic heap extension type, optionally derived from `base`.
///
/// The caller owns the returned reference. `BASETYPE` is set so the type
/// can serve as a base for the derived probe.
fn extension_type(
    name: &std::ffi::CStr,
    base: Option<*mut crate::capi::ShimObject>,
) -> *mut crate::capi::ShimObject {
    let mut slots = [crate::capi::PyTypeSlotMirror {
        slot: 0,
        pfunc: std::ptr::null_mut(),
    }];
    let mut spec = crate::capi::PyTypeSpecMirror {
        name: name.as_ptr(),
        basicsize: 32,
        itemsize: 0,
        flags: crate::capi::PY_TPFLAGS_BASETYPE as u32,
        slots: slots.as_mut_ptr(),
    };
    let bases = match base {
        Some(base) => {
            let tuple = crate::capi::PyTuple_New(1);
            assert!(!tuple.is_null());
            crate::capi::Py_IncRef(base);
            assert_eq!(crate::capi::PyTuple_SetItem(tuple, 0, base), 0);
            tuple
        }
        None => std::ptr::null_mut(),
    };
    let type_object = crate::capi::PyType_FromSpecWithBases(&mut spec, bases);
    if !bases.is_null() {
        crate::capi::Py_DecRef(bases);
    }
    assert!(
        !type_object.is_null(),
        "extension type creation failed: {:?}",
        crate::capi::take_error()
    );
    type_object
}

/// Wraps an extension reference as a Hydro value (which owns the reference).
fn extension_value(object: *mut crate::capi::ShimObject, type_name: &str) -> i64 {
    value::ext_object_new(object, type_name.to_string())
}

#[test]
fn abc_meta_is_a_class_derived_from_type() {
    let _guard = guard();
    reset();
    let metaclass = abc_metaclass();
    let class = as_class(metaclass).expect("class value");
    assert_eq!(class.name, "ABCMeta");
    assert_eq!(class.methods.len(), 4);
    assert!(value::is_subclass_of(
        metaclass,
        value::type_class(metaclass)
    ));
    // `ABC` is a class whose metaclass is `ABCMeta`.
    let abc = as_class(constant("ABC")).expect("class value");
    assert_eq!(abc.name, "ABC");
    assert_eq!(abc.metaclass, metaclass);
    assert!(!exc::pending());
}

#[test]
fn register_changes_subclass_and_instance_checks() {
    let _guard = guard();
    reset();
    let number = number_abc();
    let subclass = class_new("Real".to_string(), NONE, Vec::new());
    assert!(!exc::pending());
    assert!(!is_virtual_subclass(subclass, number));

    let registered = call("ABCMeta.register", &[number, subclass]);
    assert_eq!(registered, subclass);
    assert!(!exc::pending());
    assert!(is_virtual_subclass(subclass, number));

    // Instances of the registered class (and of its subclasses) match.
    let instance = value::instance_new(subclass);
    assert!(is_virtual_instance(instance, number));
    let derived = class_new("Derived".to_string(), subclass, Vec::new());
    let derived_instance = value::instance_new(derived);
    assert!(is_virtual_instance(derived_instance, number));

    // The token moves so `functools.singledispatch` dispatchers refresh.
    let token = call("get_cache_token", &[]);
    assert_eq!(token, ops::int_result(1));
    // Registering again is idempotent and does not bump the token.
    assert_eq!(call("ABCMeta.register", &[number, subclass]), subclass);
    assert_eq!(call("get_cache_token", &[]), ops::int_result(1));
}

#[test]
fn register_of_a_native_type_spelling_matches_its_instances() {
    let _guard = guard();
    reset();
    let number = number_abc();
    let int_builtin = value::builtin_function_new(Builtin::Int);
    assert_eq!(
        call("ABCMeta.register", &[number, int_builtin]),
        int_builtin
    );
    // `1` and `True` (bool is a subclass of int) match, `"x"` does not.
    assert!(is_virtual_instance(ops::int_result(1), number));
    assert!(is_virtual_instance(value::TRUE, number));
    assert!(!is_virtual_instance(str_alloc("x".to_string()), number));
}

#[test]
fn register_accepts_extension_classes_and_matches_their_instances() {
    let _guard = guard();
    reset();
    let number = number_abc();

    // A synthetic heap extension type stands in for a NumPy scalar type
    // (`numpy.integer`): a real `PyTypeObject` behind an opaque handle.
    let base_type = extension_type(c"abcprobe.Base", None);
    let base = extension_value(base_type, "type");
    assert!(crate::capi::object_is_type(base_type));

    // Registering the C class records the virtual edge and returns the
    // argument unchanged, like the Hydro-class and builtin-spelling paths.
    assert_eq!(call("ABCMeta.register", &[number, base]), base);
    assert!(!exc::pending());
    assert!(is_virtual_subclass(base, number));
    // The C API spelling consults the same registry, so extension code
    // calling `PyObject_IsSubclass(numpy.integer, numbers.Integral)` sees
    // the registration.
    assert!(is_virtual_extension_subclass(base_type, number));
    let abc_handle = crate::capi::value_object(crate::capi::hydro_shim(number));
    assert_eq!(crate::capi::PyObject_IsSubclass(base_type, abc_handle), 1);
    crate::capi::Py_DecRef(abc_handle);
    assert_eq!(call("get_cache_token", &[]), ops::int_result(1));

    // Instances of the registered C class match through
    // `PyObject_IsInstance`.
    let instance_like = extension_value(
        crate::capi::_PyObject_New(base_type),
        "abcprobe.Base instance",
    );
    assert!(is_virtual_instance(instance_like, number));
    // The C API `isinstance` spelling routes through Hydro's registry too.
    let instance_handle = crate::capi::value_object(crate::capi::hydro_shim(number));
    assert_eq!(
        crate::capi::PyObject_IsInstance(
            value::ext_object_pointer(instance_like).expect("extension handle"),
            instance_handle,
        ),
        1
    );
    crate::capi::Py_DecRef(instance_handle);

    // The extension's own subclasses match too.
    let derived_type = extension_type(c"abcprobe.Derived", Some(base_type));
    let derived = extension_value(derived_type, "type");
    assert!(is_virtual_subclass(derived, number));
    let derived_instance = extension_value(
        crate::capi::_PyObject_New(derived_type),
        "abcprobe.Derived instance",
    );
    assert!(is_virtual_instance(derived_instance, number));

    // An unrelated extension type does not match.
    let other_type = extension_type(c"abcprobe.Other", None);
    let other_instance = extension_value(
        crate::capi::_PyObject_New(other_type),
        "abcprobe.Other instance",
    );
    assert!(!is_virtual_instance(other_instance, number));
    let other_class = extension_value(other_type, "type");
    assert!(!is_virtual_subclass(other_class, number));

    // A second handle to the same type is the same registration: it is
    // idempotent and does not bump the cache token.
    crate::capi::Py_IncRef(base_type);
    let duplicate = extension_value(base_type, "type");
    assert_eq!(call("ABCMeta.register", &[number, duplicate]), duplicate);
    assert_eq!(call("get_cache_token", &[]), ops::int_result(1));
}

#[test]
fn register_rejects_extension_instances() {
    let _guard = guard();
    reset();
    let number = number_abc();
    let type_object = extension_type(c"abcprobe.Instance", None);
    // A C *instance* is an opaque handle whose type is not a metaclass;
    // `register` must reject it instead of recording an edge with no
    // effect.
    let instance =
        extension_value(crate::capi::_PyObject_New(type_object), "abcprobe.Instance");
    assert!(!crate::capi::object_is_type(
        value::ext_object_pointer(instance).expect("extension handle")
    ));
    call("ABCMeta.register", &[number, instance]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    assert!(!is_virtual_instance(instance, number));
}

#[test]
fn register_returns_the_argument_through_class_dispatch() {
    let _guard = guard();
    reset();
    let metaclass = abc_metaclass();
    let number = class_new_multi(
        "Number".to_string(),
        Vec::new(),
        metaclass,
        Vec::new(),
        Vec::new(),
    );
    // `Number.register(int)` goes through the metaclass fallback; the
    // native `register` must hand back the argument object unchanged, not
    // the class it was called on and not `None`.
    let int_builtin = value::builtin_function_new(Builtin::Int);
    let name = b"register";
    let argv = [int_builtin];
    let result = crate::methods::call(number, name.as_ptr(), name.len(), 1, argv.as_ptr());
    assert_eq!(result, int_builtin);
    assert!(!exc::pending());
    assert!(is_virtual_instance(crate::ops::int_result(1), number));
    assert!(is_virtual_instance(value::TRUE, number));
}

#[test]
fn register_rejects_non_classes_and_non_abcs() {
    let _guard = guard();
    reset();
    let number = number_abc();
    let payload = str_alloc("payload".to_string());
    call("ABCMeta.register", &[number, payload]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();

    let plain = class_new("Plain".to_string(), NONE, Vec::new());
    call("ABCMeta.register", &[plain, payload]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn abstractmethod_records_and_abstract_attributes_are_reported() {
    let _guard = guard();
    reset();
    let metaclass = abc_metaclass();
    let function = value::native_function_new("abc", "abstractmethod", 1);
    assert_eq!(call("abstractmethod", &[function]), function);

    // A class declaring the abstract function reports its name; a subclass
    // that overrides it with a concrete function clears it again.
    let base = class_new_multi(
        "Base".to_string(),
        Vec::new(),
        metaclass,
        vec![("render".to_string(), function, MethodKind::Normal)],
        Vec::new(),
    );
    let concrete = value::native_function_new("abc", "render", 1);
    let derived = class_new_multi(
        "Derived".to_string(),
        vec![base],
        NONE,
        vec![("render".to_string(), concrete, MethodKind::Normal)],
        Vec::new(),
    );
    let methods = |class| {
        value::as_set(abstract_methods_getter(&[class]))
            .expect("set value")
            .len()
    };
    assert_eq!(methods(base), 1);
    assert_eq!(methods(derived), 0);

    // `update_abstractmethods` returns the class unchanged.
    assert_eq!(call("update_abstractmethods", &[base]), base);
}

#[test]
fn instantiation_requires_every_abstract_method() {
    let _guard = guard();
    reset();
    let metaclass = abc_metaclass();
    let abstract_render = value::native_function_new("abc", "abstractmethod", 1);
    let abstract_save = value::native_function_new("abc", "abstractmethod", 2);
    assert_eq!(call("abstractmethod", &[abstract_render]), abstract_render);
    assert_eq!(call("abstractmethod", &[abstract_save]), abstract_save);
    let base = class_new_multi(
        "Base".to_string(),
        Vec::new(),
        metaclass,
        vec![
            ("render".to_string(), abstract_render, MethodKind::Normal),
            ("save".to_string(), abstract_save, MethodKind::Normal),
        ],
        Vec::new(),
    );

    let pending_message = || {
        let value = exc::pending_value();
        value::exception_data(value)
            .map(|data| data.msg.clone())
            .unwrap_or_default()
    };

    // Both names remain: CPython's diagnostic sorts and quotes them. The
    // ordinary class-call hook must reject the instance, not just the
    // standalone checker.
    assert_eq!(crate::builtins::call(base, 0, std::ptr::null()), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "Can't instantiate abstract class Base without an implementation for \
         abstract methods 'render', 'save'"
    );
    exc::clear();
    assert_eq!(check_instantiable(base), Some(NONE));
    exc::clear();

    // Overriding every abstract name makes the class constructible.
    let render = value::native_function_new("abc", "render", 1);
    let save = value::native_function_new("abc", "save", 2);
    let concrete = class_new_multi(
        "Concrete".to_string(),
        vec![base],
        NONE,
        vec![
            ("render".to_string(), render, MethodKind::Normal),
            ("save".to_string(), save, MethodKind::Normal),
        ],
        Vec::new(),
    );
    assert_eq!(check_instantiable(concrete), None);
    assert!(!exc::pending());
    let instance = crate::builtins::call(concrete, 0, std::ptr::null());
    assert!(!exc::pending());
    assert_eq!(value::instance_class_value(instance), Some(concrete));

    // A partial override keeps the remaining name abstract.
    let partial = class_new_multi(
        "Partial".to_string(),
        vec![base],
        NONE,
        vec![("render".to_string(), render, MethodKind::Normal)],
        Vec::new(),
    );
    assert_eq!(check_instantiable(partial), Some(NONE));
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "Can't instantiate abstract class Partial without an implementation for \
         abstract method 'save'"
    );
    exc::clear();
}

#[test]
fn unknown_names_raise_attribute_error() {
    let _guard = guard();
    reset();
    call("missing", &[]);
    assert!(exc::pending());
    exc::clear();
    constant("missing");
    assert!(exc::pending());
    exc::clear();
}

/// `__subclasshook__(cls, candidate)` answering `'probe' in candidate.__dict__`.
extern "C" fn probe_subclasshook(argv: *const i64) -> i64 {
    // SAFETY: the classmethod call passes the ABC and the candidate.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    let candidate = args[1];
    let found = value::class_own_lookup(candidate, "probe").is_some();
    value::bool_value(found)
}

fn abc_class_named(name: &str) -> i64 {
    let metaclass = abc_metaclass();
    class_new_multi(
        name.to_string(),
        Vec::new(),
        metaclass,
        Vec::new(),
        Vec::new(),
    )
}

#[test]
fn subclasshook_is_exposed_and_decides_before_registration() {
    let _guard = guard();
    reset();
    let abc = abc_class_named("HookABC");
    // The default hook every class inherits answers `NotImplemented`.
    let default_hook = crate::core::methods::getattr(
        abc,
        b"__subclasshook__".as_ptr(),
        "__subclasshook__".len(),
    );
    assert!(!exc::pending());
    let arg = [abc];
    assert_eq!(
        builtins::call(default_hook, 1, arg.as_ptr()),
        value::NOT_IMPLEMENTED
    );

    let hook = value::function_new(
        probe_subclasshook as *const () as usize,
        2,
        "__subclasshook__".to_string(),
    );
    let hooked = class_new_multi(
        "Hooked".to_string(),
        Vec::new(),
        abc_metaclass(),
        vec![(
            "__subclasshook__".to_string(),
            hook,
            MethodKind::Classmethod,
        )],
        Vec::new(),
    );
    // The hook decides for the class itself, without a real or virtual edge.
    assert!(!is_virtual_subclass(hooked, hooked));
    assert_eq!(builtins::issubclass(hooked, hooked), value::FALSE);
    // A candidate carrying the marker attribute matches structurally.
    let marked = class_new_multi(
        "Marked".to_string(),
        Vec::new(),
        NONE,
        Vec::new(),
        vec![("probe".to_string(), value::TRUE)],
    );
    assert!(is_virtual_subclass(marked, hooked));
    assert_eq!(builtins::issubclass(marked, hooked), value::TRUE);
    // A definite `False` from the hook overrides an explicit registration.
    let plain = class_new("Plain".to_string(), NONE, Vec::new());
    assert_eq!(call("ABCMeta.register", &[hooked, plain]), plain);
    assert!(!is_virtual_subclass(plain, hooked));
    assert_eq!(builtins::issubclass(plain, hooked), value::FALSE);
}

#[test]
fn registration_is_transitive_through_virtual_edges() {
    let _guard = guard();
    reset();
    let a = abc_class_named("A");
    let b = abc_class_named("B");
    let c = abc_class_named("C");
    assert_eq!(call("ABCMeta.register", &[a, b]), b);

    let b1 = class_new("B1".to_string(), b, Vec::new());
    let c1 = class_new("C1".to_string(), c, Vec::new());
    assert_eq!(call("ABCMeta.register", &[b1, c1]), c1);

    // B1 is a real subclass of the registered B, so C1 (registered under B1)
    // is a virtual subclass of A as well.
    assert!(is_virtual_subclass(c1, a));
    assert!(!is_virtual_subclass(c, b1));
    let instance = value::instance_new(c1);
    assert!(is_virtual_instance(instance, a));
    assert!(!is_virtual_instance(value::instance_new(c), a));
}

fn abstract_count(class: i64) -> usize {
    value::as_set(abstract_methods_getter(&[class]))
        .map(|names| names.len())
        .unwrap_or(usize::MAX)
}

#[test]
fn update_abstractmethods_recomputes_and_stores_the_set() {
    let _guard = guard();
    reset();
    let foo = value::native_function_new("abc", "abstractmethod", 1);
    assert_eq!(call("abstractmethod", &[foo]), foo);
    let base = class_new_multi(
        "Base".to_string(),
        Vec::new(),
        abc_metaclass(),
        vec![("foo".to_string(), foo, MethodKind::Normal)],
        Vec::new(),
    );
    let derived = class_new_multi(
        "Derived".to_string(),
        vec![base],
        NONE,
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(abstract_count(derived), 1);
    assert_eq!(check_instantiable(derived), Some(NONE));
    exc::clear();

    // A concrete override assigned at runtime is picked up only when
    // `update_abstractmethods` recomputes the set.
    let concrete = value::native_function_new("abc", "render", 1);
    assert!(value::class_set_attr(
        derived,
        "foo".to_string(),
        concrete
    ));
    assert_eq!(call("update_abstractmethods", &[derived]), derived);
    assert_eq!(abstract_count(derived), 0);
    assert_eq!(check_instantiable(derived), None);
    assert!(matches!(
        value::class_own_lookup(derived, "__abstractmethods__"),
        Some(value::ClassEntry::Attr(_))
    ));

    // Deleting the override exposes the base's abstract method again.
    assert!(value::class_delete_attr(derived, "foo"));
    assert_eq!(call("update_abstractmethods", &[derived]), derived);
    assert_eq!(abstract_count(derived), 1);
    assert_eq!(check_instantiable(derived), Some(NONE));
    exc::clear();

    // A subclass computes its own set; the base's stored one is not inherited.
    let concrete_again = value::native_function_new("abc", "render", 1);
    let child = class_new_multi(
        "Child".to_string(),
        vec![derived],
        NONE,
        vec![("foo".to_string(), concrete_again, MethodKind::Normal)],
        Vec::new(),
    );
    assert_eq!(abstract_count(child), 0);
    assert_eq!(check_instantiable(child), None);

    // A non-ABC class without a stored set is left untouched.
    let plain = class_new("Plain".to_string(), NONE, Vec::new());
    assert_eq!(call("update_abstractmethods", &[plain]), plain);
    assert!(value::class_own_lookup(plain, "__abstractmethods__").is_none());
    assert!(!exc::pending());
}

#[test]
fn subclasses_reports_live_direct_subclasses() {
    let _guard = guard();
    reset();
    let parent = abc_class_named("Parent");
    let child = class_new("Child".to_string(), parent, Vec::new());
    let other = class_new("Other".to_string(), NONE, Vec::new());
    // The enumeration walks the live heap, so pin both classes.
    let roots = heap::root_values(&[parent, child, other]);
    let list = call("ABCMeta.__subclasses__", &[parent]);
    heap::release_roots(roots);
    assert!(!exc::pending());
    let items = value::as_list(list).expect("list value");
    assert!(items.contains(&child));
    assert!(!items.contains(&other));
    assert!(!items.contains(&parent));
}

/// The `test_registration_builtins` shape, through the native metaclass: a
/// base ABC registers `int`, then a real ABC subclass registers the native
/// `str` spelling, and both instance and subclass checks see the edge from the
/// ancestor (including a real subclass of `str`).
#[test]
fn registration_of_builtin_types_through_a_subclass_is_visible() {
    let _guard = guard();
    reset();
    let a = abc_class_named("A");
    let int_builtin = value::builtin_function_new(Builtin::Int);
    assert_eq!(call("ABCMeta.register", &[a, int_builtin]), int_builtin);
    assert!(is_virtual_instance(ops::int_result(42), a));

    let b = class_new("B".to_string(), a, Vec::new());
    let str_builtin = value::builtin_function_new(Builtin::Str);
    assert_eq!(call("ABCMeta.register", &[b, str_builtin]), str_builtin);
    let empty = str_alloc(String::new());
    assert!(is_virtual_instance(empty, a));
    assert!(is_virtual_subclass(value::native_class("str"), a));
    assert_eq!(
        builtins::issubclass(value::native_class("str"), a),
        value::TRUE
    );

    // `class C(str)` is covered by the `str` registration recorded under B,
    // which is itself a real subclass of A.
    let c = class_new("C".to_string(), value::native_class("str"), Vec::new());
    assert!(is_virtual_subclass(c, a));
    assert_eq!(builtins::issubclass(c, a), value::TRUE);
}
