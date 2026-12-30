//! Integration coverage for the attribute and method fast paths.
//!
//! Every test drives the runtime exclusively through the public ABI and holds
//! the suite-wide lock so the shared runtime state stays isolated.
// Test helpers call the runtime C ABI directly.
#![allow(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use hydro_runtime::abi::*;

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

const NONE: i64 = 1;

// Exception tags (ARCHITECTURE §3.2).
const ATTRIBUTE_ERROR: i64 = 9;

// `hydro_binop` op codes.
const OP_EQ: u32 = 7;
const OP_IN: u32 = 13;

fn text(value: &str) -> i64 {
    hydro_str_new(value.as_ptr(), value.len())
}

/// Tagged integer for a raw compile-time literal. `hydro_int` treats values
/// whose low tag bits already look valid as tagged, so the tests tag directly.
fn int(value: i64) -> i64 {
    value << 3
}

fn function(wrapper: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    hydro_function_new(wrapper as *const u8, arity, name.as_ptr(), name.len(), 0)
}

fn call(function: i64, args: &[i64]) -> i64 {
    hydro_call(
        function,
        args.len(),
        if args.is_empty() {
            std::ptr::null()
        } else {
            args.as_ptr()
        },
    )
}

fn call_builtin(name: &str, args: &[i64]) -> i64 {
    let builtin = hydro_builtin_function(name.as_ptr(), name.len());
    call(builtin, args)
}

fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
    hydro_method(
        obj,
        name.as_ptr(),
        name.len(),
        args.len(),
        if args.is_empty() {
            std::ptr::null()
        } else {
            args.as_ptr()
        },
    )
}

fn getattr(obj: i64, name: &str) -> i64 {
    hydro_getattr(obj, name.as_ptr(), name.len())
}

fn setattr(obj: i64, name: &str, value: i64) -> i64 {
    hydro_setattr(obj, name.as_ptr(), name.len(), value)
}

fn delete_attr(obj: i64, name: &str) -> i64 {
    hydro_delete_attr(obj, name.as_ptr(), name.len())
}

fn subscript(obj: i64, index: i64) -> i64 {
    hydro_subscript(obj, index)
}

fn binop(op: u32, a: i64, b: i64) -> i64 {
    hydro_binop(op, a, b)
}

fn same(a: i64, b: i64) -> bool {
    binop(OP_EQ, a, b) == hydro_true()
}

fn assert_no_error() {
    assert_eq!(hydro_exc_pending(), 0, "unexpected pending exception");
}

fn assert_int(actual: i64, expected: i64) {
    assert_no_error();
    assert!(
        same(actual, int(expected)),
        "expected {expected}, rendering is {:?}",
        hydro_to_str(actual)
    );
}

fn assert_str(actual: i64, expected: &str) {
    assert_no_error();
    assert!(
        same(actual, text(expected)),
        "expected {expected:?}, rendering is {:?}",
        hydro_to_str(actual)
    );
}

fn assert_pending_tag(expected: i64) {
    assert_eq!(
        hydro_exc_pending(),
        1,
        "expected a pending exception with tag {expected}"
    );
    assert_eq!(hydro_exc_tag(), expected);
    hydro_exc_clear();
}

/// Builds a function value whose generated fast path is enabled by real
/// signature metadata and a full-argv entry point.
fn generated_function(
    wrapper: extern "C" fn(*const i64) -> i64,
    name: &str,
    params: &[&str],
) -> i64 {
    let arity = params.len();
    let value = function(wrapper, arity, name);
    let mut names = Vec::with_capacity(arity * 2);
    for param in params {
        names.push(param.as_ptr() as i64);
        names.push(param.len() as i64);
    }
    let kinds = vec![0i64; arity];
    let defaults = vec![NONE; arity];
    let flags = vec![0i64; arity];
    hydro_function_meta(
        value,
        wrapper as *const () as usize as i64,
        arity,
        names.as_ptr(),
        kinds.as_ptr(),
        defaults.as_ptr(),
        flags.as_ptr(),
    );
    assert_no_error();
    value
}

fn class(name: &str, base: i64, methods: &[(&str, i64)]) -> i64 {
    let tagged: Vec<(&str, i64, i64)> = methods.iter().map(|(n, f)| (*n, *f, 0)).collect();
    class_with_kinds(name, base, &tagged)
}

fn class_with_kinds(name: &str, base: i64, methods: &[(&str, i64, i64)]) -> i64 {
    let names: Vec<i64> = methods.iter().map(|(name, _, _)| text(name)).collect();
    let funcs: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let kinds: Vec<i64> = methods.iter().map(|(_, _, kind)| *kind).collect();
    let (names_ptr, funcs_ptr, kinds_ptr) = if methods.is_empty() {
        (std::ptr::null(), std::ptr::null(), std::ptr::null())
    } else {
        (names.as_ptr(), funcs.as_ptr(), kinds.as_ptr())
    };
    hydro_class_new(
        name.as_ptr(),
        name.len(),
        base,
        methods.len(),
        names_ptr,
        funcs_ptr,
        kinds_ptr,
        0,
        std::ptr::null(),
        std::ptr::null(),
    )
}

fn class_multi(
    name: &str,
    bases: &[i64],
    methods: &[(&str, i64, i64)],
    attrs: &[(&str, i64)],
) -> i64 {
    let names: Vec<i64> = methods.iter().map(|(name, _, _)| text(name)).collect();
    let funcs: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let kinds: Vec<i64> = methods.iter().map(|(_, _, kind)| *kind).collect();
    let attr_names: Vec<i64> = attrs.iter().map(|(name, _)| text(name)).collect();
    let attr_values: Vec<i64> = attrs.iter().map(|(_, value)| *value).collect();
    hydro_class_new_multi(
        name.as_ptr(),
        name.len(),
        bases.as_ptr(),
        bases.len(),
        NONE,
        if methods.is_empty() {
            std::ptr::null()
        } else {
            names.as_ptr()
        },
        if methods.is_empty() {
            std::ptr::null()
        } else {
            funcs.as_ptr()
        },
        if methods.is_empty() {
            std::ptr::null()
        } else {
            kinds.as_ptr()
        },
        methods.len(),
        if attrs.is_empty() {
            std::ptr::null()
        } else {
            attr_names.as_ptr()
        },
        if attrs.is_empty() {
            std::ptr::null()
        } else {
            attr_values.as_ptr()
        },
        attrs.len(),
    )
}

fn list_of(items: &[i64]) -> i64 {
    hydro_list_new(items.len(), items.as_ptr())
}

// Wrapper bodies used as method implementations.

extern "C" fn returns_none(_args: *const i64) -> i64 {
    NONE
}

extern "C" fn returns_one(_args: *const i64) -> i64 {
    int(1)
}

extern "C" fn returns_two(_args: *const i64) -> i64 {
    int(2)
}

extern "C" fn returns_three(_args: *const i64) -> i64 {
    int(3)
}

extern "C" fn returns_seven(_args: *const i64) -> i64 {
    int(7)
}

extern "C" fn returns_forty_two(_args: *const i64) -> i64 {
    int(42)
}

extern "C" fn returns_seventy_seven(_args: *const i64) -> i64 {
    int(77)
}

/// `id(self)`: returns the first argument, proving receiver binding.
extern "C" fn first_argument(args: *const i64) -> i64 {
    if args.is_null() {
        return NONE;
    }
    // SAFETY: the binder passes one argument for this wrapper.
    let values = unsafe { std::slice::from_raw_parts(args, 1) };
    values[0]
}

/// `echo(self, value)`: returns the second full-slot argument.
extern "C" fn second_argument(args: *const i64) -> i64 {
    if args.is_null() {
        return NONE;
    }
    // SAFETY: the binder passes two arguments for this wrapper.
    let values = unsafe { std::slice::from_raw_parts(args, 2) };
    values[1]
}

/// `__get__(self, obj, owner)`: returns the receiver (`obj`).
extern "C" fn descriptor_get(args: *const i64) -> i64 {
    if args.is_null() {
        return NONE;
    }
    // SAFETY: the binder passes three arguments for `__get__`.
    let values = unsafe { std::slice::from_raw_parts(args, 3) };
    values[1]
}

/// `__set__(self, obj, value)`: records the assigned value on the instance.
extern "C" fn descriptor_set(args: *const i64) -> i64 {
    if args.is_null() {
        return NONE;
    }
    // SAFETY: the binder passes three arguments for `__set__`.
    let values = unsafe { std::slice::from_raw_parts(args, 3) };
    hydro_setattr(values[1], b"stored".as_ptr(), 6, values[2]);
    NONE
}

/// `describe(self)`: returns the receiver, proving `self` binding.
extern "C" fn describe(args: *const i64) -> i64 {
    if args.is_null() {
        return NONE;
    }
    // SAFETY: one receiver argument.
    let values = unsafe { std::slice::from_raw_parts(args, 1) };
    values[0]
}

/// `method(self)`: reaches `super().method()` through `$super_new`.
extern "C" fn super_method_body(args: *const i64) -> i64 {
    if args.is_null() {
        return NONE;
    }
    // SAFETY: one receiver argument.
    let values = unsafe { std::slice::from_raw_parts(args, 1) };
    let receiver = values[0];
    let proxy_name = b"$super_new";
    let proxy = hydro_method(
        receiver,
        proxy_name.as_ptr(),
        proxy_name.len(),
        0,
        std::ptr::null(),
    );
    if hydro_exc_pending() != 0 {
        return NONE;
    }
    let method_name = b"method";
    hydro_method(
        proxy,
        method_name.as_ptr(),
        method_name.len(),
        0,
        std::ptr::null(),
    )
}

// 1. plain instance getattr/setattr fast paths, special attributes, slots

#[test]
fn plain_instance_attributes_fast_paths_and_special_attributes() {
    let _guard = test_guard();
    hydro_runtime_init();

    let plain = class_multi(
        "Plain",
        &[],
        &[],
        &[("value", int(1)), ("__doc__", text("documented"))],
    );
    let instance = hydro_instance_new(plain);
    assert_no_error();

    // Class attributes remain readable on the class itself.
    assert_int(getattr(plain, "value"), 1);
    assert_int(getattr(instance, "value"), 1);

    // Repeated instance assignment/read goes through the plain fast path and
    // shadows the class attribute.
    for index in 0..64 {
        let current = index % 13;
        assert_eq!(setattr(instance, "value", int(current)), NONE);
        assert_int(getattr(instance, "value"), current);
    }
    assert_int(getattr(plain, "value"), 1);

    // The live instance dictionary observes later assignments.
    let mapping = getattr(instance, "__dict__");
    assert_no_error();
    assert_eq!(setattr(instance, "other", int(7)), NONE);
    assert_int(subscript(mapping, text("other")), 7);
    assert_eq!(binop(OP_IN, text("other"), mapping), hydro_true());
    assert_no_error();

    // Special attributes keep their established behavior.
    assert_eq!(getattr(instance, "__class__"), plain);
    assert_str(getattr(instance, "__doc__"), "documented");
    assert_str(getattr(plain, "__doc__"), "documented");
    assert_eq!(setattr(instance, "__doc__", text("own")), NONE);
    assert_str(getattr(instance, "__doc__"), "own");
    let instance_flags = getattr(instance, "__flags__");
    let class_flags = getattr(plain, "__flags__");
    assert_no_error();
    assert!(
        same(instance_flags, class_flags),
        "instance/class flags differ"
    );
    assert!(
        !same(instance_flags, int(0)),
        "expected nonzero class flags"
    );

    // A missing attribute raises AttributeError; a runtime class assignment
    // invalidates the cached miss for existing instances.
    getattr(instance, "later");
    assert_pending_tag(ATTRIBUTE_ERROR);
    assert_eq!(setattr(plain, "later", int(88)), NONE);
    assert_int(getattr(instance, "later"), 88);
    assert_int(getattr(plain, "later"), 88);

    // Slots-only classes accept their declared slot and reject everything else.
    let slots = list_of(&[text("a")]);
    let slotted = class_multi("SlotsOnly", &[], &[], &[("__slots__", slots)]);
    let slotted_instance = hydro_instance_new(slotted);
    assert_no_error();
    assert_eq!(setattr(slotted_instance, "a", int(3)), NONE);
    assert_int(getattr(slotted_instance, "a"), 3);
    setattr(slotted_instance, "b", int(4));
    assert_pending_tag(ATTRIBUTE_ERROR);
    getattr(slotted_instance, "b");
    assert_pending_tag(ATTRIBUTE_ERROR);
    getattr(slotted_instance, "__dict__");
    assert_pending_tag(ATTRIBUTE_ERROR);
}

// 2. descriptor precedence, properties and non-data function attributes

#[test]
fn descriptor_precedence_and_non_data_function_binding() {
    let _guard = test_guard();
    hydro_runtime_init();

    let descriptor_class = class(
        "Descriptor",
        NONE,
        &[
            ("__get__", function(descriptor_get, 3, "__get__")),
            ("__set__", function(descriptor_set, 3, "__set__")),
        ],
    );
    let descriptor = hydro_instance_new(descriptor_class);
    let holder = class_multi("Holder", &[], &[], &[("x", descriptor)]);
    let instance = hydro_instance_new(holder);

    // Populate the instance dictionary behind the data descriptor's back.
    let mapping = getattr(instance, "__dict__");
    assert_no_error();
    hydro_subscript_set(mapping, text("x"), int(99));
    assert_no_error();
    assert_int(subscript(mapping, text("x")), 99);

    // A data descriptor still wins over the instance dictionary on read.
    assert_eq!(getattr(instance, "x"), instance);
    assert_no_error();

    // Assignment runs `__set__` instead of replacing the dictionary entry.
    assert_eq!(setattr(instance, "x", int(5)), NONE);
    assert_int(getattr(instance, "stored"), 5);
    assert_eq!(getattr(instance, "x"), instance);
    assert_int(subscript(mapping, text("x")), 99);
    assert_no_error();

    // A property is a data descriptor too: the getter runs on read even when
    // the instance dictionary holds a same-named value, and assignment raises.
    let property_class = class_with_kinds(
        "WithProperty",
        NONE,
        &[("p", function(returns_seven, 1, "p"), 1)],
    );
    let property_instance = hydro_instance_new(property_class);
    let property_mapping = getattr(property_instance, "__dict__");
    assert_no_error();
    hydro_subscript_set(property_mapping, text("p"), int(99));
    assert_no_error();
    assert_int(getattr(property_instance, "p"), 7);
    setattr(property_instance, "p", int(8));
    assert_pending_tag(ATTRIBUTE_ERROR);

    // A plain function stored as a class attribute binds its receiver on read
    // and, being non-data, does not override the instance dictionary.
    let with_function = class_multi(
        "WithFunction",
        &[],
        &[],
        &[("fn", function(describe, 1, "fn"))],
    );
    let function_instance = hydro_instance_new(with_function);
    let bound = getattr(function_instance, "fn");
    assert_no_error();
    assert_eq!(call(bound, &[]), function_instance);
    assert_no_error();
    assert_eq!(setattr(function_instance, "fn", int(42)), NONE);
    assert_int(getattr(function_instance, "fn"), 42);
    assert_eq!(delete_attr(function_instance, "fn"), NONE);
    assert_no_error();
    let rebound = getattr(function_instance, "fn");
    assert_no_error();
    assert_eq!(call(rebound, &[]), function_instance);
    assert_no_error();
}

// 3. custom attribute hooks and native list subclasses

#[test]
fn custom_attribute_hooks_and_native_list_subclasses() {
    let _guard = test_guard();
    hydro_runtime_init();

    // Custom hooks stay on the attribute protocol instead of being bypassed.
    let getattribute_hook =
        generated_function(second_argument, "__getattribute__", &["self", "name"]);
    let hooked_class = class(
        "HookGetAttribute",
        NONE,
        &[("__getattribute__", getattribute_hook)],
    );
    let hooked = hydro_instance_new(hooked_class);
    assert_no_error();
    assert_eq!(setattr(hooked, "stored", int(5)), NONE);
    assert_no_error();
    assert_str(getattr(hooked, "stored"), "stored");
    assert_str(getattr(hooked, "anything"), "anything");

    let getattr_hook = generated_function(second_argument, "__getattr__", &["self", "name"]);
    let fallback_class = class("HookGetAttr", NONE, &[("__getattr__", getattr_hook)]);
    let fallback = hydro_instance_new(fallback_class);
    assert_no_error();
    assert_str(getattr(fallback, "missing"), "missing");
    assert_eq!(setattr(fallback, "present", int(9)), NONE);
    assert_int(getattr(fallback, "present"), 9);

    let setattr_hook = generated_function(returns_none, "__setattr__", &["self", "name", "value"]);
    let setter_class = class("HookSetAttr", NONE, &[("__setattr__", setattr_hook)]);
    let setter = hydro_instance_new(setter_class);
    assert_no_error();
    assert_eq!(setattr(setter, "blocked", int(5)), NONE);
    assert_no_error();
    getattr(setter, "blocked");
    assert_pending_tag(ATTRIBUTE_ERROR);

    // A subclass of the cached native list class inherits the native methods,
    // while class attributes and overrides still win over the native surface.
    let list_class = call_builtin("type", &[list_of(&[])]);
    assert_no_error();
    let subclass = class_multi(
        "ListSubclass",
        &[list_class],
        &[(
            "count",
            generated_function(returns_seventy_seven, "count", &["self", "value"]),
            0,
        )],
        &[("tag", int(9)), ("remove", int(42))],
    );
    let list_instance = call(subclass, &[list_of(&[int(1), int(2), int(1)])]);
    assert_no_error();
    assert_int(hydro_len(list_instance), 3);
    method(list_instance, "append", &[int(3)]);
    assert_int(hydro_len(list_instance), 4);
    assert_eq!(method(list_instance, "count", &[int(1)]), int(77));
    assert_no_error();
    assert_int(getattr(list_instance, "tag"), 9);
    assert_int(getattr(list_instance, "remove"), 42);
    assert_no_error();
    let _ = hydro_gc_collect();
    assert_int(getattr(list_instance, "tag"), 9);
}

// 4. runtime class mutation, subclass overrides and deletion epochs

#[test]
fn class_monkeypatch_and_deletion_invalidates_attribute_caches() {
    let _guard = test_guard();
    hydro_runtime_init();

    let base_work = generated_function(returns_one, "work", &["self"]);
    let derived_work = generated_function(returns_two, "work", &["self"]);
    let patched_work = generated_function(returns_seven, "work", &["self"]);
    let base = class("PatchBase", NONE, &[("work", base_work)]);
    let derived = class_multi("PatchDerived", &[base], &[("work", derived_work, 0)], &[]);
    let base_instance = hydro_instance_new(base);
    let derived_instance = hydro_instance_new(derived);
    assert_no_error();

    // Inheritance picks the derived override while the base keeps its own.
    assert_int(method(derived_instance, "work", &[]), 2);
    assert_int(method(base_instance, "work", &[]), 1);
    assert_int(method(derived_instance, "work", &[]), 2);
    assert_no_error();

    // Replacing the base method is observed by existing base instances while
    // the derived override still wins for derived instances.
    assert_eq!(setattr(base, "work", patched_work), NONE);
    assert_int(method(base_instance, "work", &[]), 7);
    assert_int(method(derived_instance, "work", &[]), 2);
    let _ = hydro_gc_collect();
    assert_int(method(base_instance, "work", &[]), 7);
    assert_int(method(derived_instance, "work", &[]), 2);

    // Deleting the runtime assignment restores the frozen base method.
    assert_eq!(delete_attr(base, "work"), NONE);
    assert_int(method(base_instance, "work", &[]), 1);
    assert_no_error();

    // Replacing the derived method wins even over its frozen override, and
    // deleting the assignment restores the frozen override again.
    assert_eq!(setattr(derived, "work", patched_work), NONE);
    assert_int(method(derived_instance, "work", &[]), 7);
    let _ = hydro_gc_collect();
    assert_int(method(derived_instance, "work", &[]), 7);
    assert_eq!(delete_attr(derived, "work"), NONE);
    assert_int(method(derived_instance, "work", &[]), 2);
    assert_no_error();

    // Deleting the frozen derived method exposes the inherited base method.
    assert_eq!(delete_attr(derived, "work"), NONE);
    assert_int(method(derived_instance, "work", &[]), 1);
    let _ = hydro_gc_collect();
    assert_int(method(derived_instance, "work", &[]), 1);

    // Deleting the frozen base method too leaves no resolution and raises.
    assert_eq!(delete_attr(base, "work"), NONE);
    method(derived_instance, "work", &[]);
    assert_pending_tag(ATTRIBUTE_ERROR);

    // Class data attributes follow the same epoch invalidation and deletion
    // restoration rules.
    let data_base = class_multi("DataBase", &[], &[], &[("kind", int(1))]);
    let data_derived = class_multi("DataDerived", &[data_base], &[], &[]);
    let data_instance = hydro_instance_new(data_derived);
    assert_no_error();
    assert_int(getattr(data_instance, "kind"), 1);

    assert_eq!(setattr(data_derived, "kind", int(2)), NONE);
    assert_int(getattr(data_instance, "kind"), 2);
    let _ = hydro_gc_collect();
    assert_int(getattr(data_instance, "kind"), 2);
    assert_eq!(delete_attr(data_derived, "kind"), NONE);
    assert_int(getattr(data_instance, "kind"), 1);

    assert_eq!(delete_attr(data_base, "kind"), NONE);
    getattr(data_instance, "kind");
    assert_pending_tag(ATTRIBUTE_ERROR);

    assert_eq!(setattr(data_base, "kind", int(3)), NONE);
    assert_int(getattr(data_instance, "kind"), 3);
    let _ = hydro_gc_collect();
    assert_int(getattr(data_instance, "kind"), 3);
    assert_eq!(delete_attr(data_base, "kind"), NONE);
    assert_int(getattr(data_instance, "kind"), 1);
}

// 5. method call fast paths: binding kinds, shadowing, overrides and misses

#[test]
fn method_call_fast_paths_cover_binding_and_overrides() {
    let _guard = test_guard();
    hydro_runtime_init();

    let identity = generated_function(first_argument, "identity", &["self"]);
    let echo = generated_function(second_argument, "echo", &["self", "value"]);
    let classmethod_fn = generated_function(first_argument, "which", &["cls"]);
    let staticmethod_fn = generated_function(first_argument, "plus", &["value"]);
    let shadow = generated_function(returns_seven, "shadow", &["self"]);
    let methods = class_multi(
        "MethodClass",
        &[],
        &[
            ("identity", identity, 0),
            ("echo", echo, 0),
            ("which", classmethod_fn, 2),
            ("plus", staticmethod_fn, 3),
            ("shadow", shadow, 0),
        ],
        &[],
    );
    let instance = hydro_instance_new(methods);
    assert_no_error();

    // Normal methods bind `self` into the first full-argv slot.
    assert_eq!(method(instance, "identity", &[]), instance);
    assert_no_error();
    assert_int(method(instance, "echo", &[int(5)]), 5);
    assert_no_error();

    // Classmethods bind the class and staticmethods bind no receiver, in both
    // the instance-call and class-call forms.
    assert_eq!(method(instance, "which", &[]), methods);
    assert_eq!(method(methods, "which", &[]), methods);
    assert_no_error();
    assert_int(method(instance, "plus", &[int(5)]), 5);
    assert_int(method(methods, "plus", &[int(6)]), 6);
    assert_no_error();

    // An instance attribute shadows a class method and its callable runs with
    // no implicit receiver.
    assert_eq!(
        setattr(
            instance,
            "shadow",
            function(returns_forty_two, 0, "shadow_value")
        ),
        NONE
    );
    assert_int(method(instance, "shadow", &[]), 42);
    assert_no_error();

    // Subclass overrides win for the derived instance, and monkeypatching the
    // derived class is observed immediately and survives a collection.
    let base_method = generated_function(returns_one, "m", &["self"]);
    let derived_method = generated_function(returns_two, "m", &["self"]);
    let patched_method = generated_function(returns_three, "m", &["self"]);
    let base = class("MethodBase", NONE, &[("m", base_method)]);
    let derived = class_multi("MethodDerived", &[base], &[("m", derived_method, 0)], &[]);
    let base_instance = hydro_instance_new(base);
    let derived_instance = hydro_instance_new(derived);
    assert_no_error();
    assert_int(method(base_instance, "m", &[]), 1);
    assert_int(method(derived_instance, "m", &[]), 2);

    assert_eq!(setattr(derived, "m", patched_method), NONE);
    assert_int(method(derived_instance, "m", &[]), 3);
    assert_int(method(base_instance, "m", &[]), 1);
    let _ = hydro_gc_collect();
    assert_int(method(derived_instance, "m", &[]), 3);
    assert_int(method(base_instance, "m", &[]), 1);
    assert_eq!(delete_attr(derived, "m"), NONE);

    // Missing methods raise AttributeError.
    method(instance, "missing", &[]);
    assert_pending_tag(ATTRIBUTE_ERROR);
}

// 6. zero-argument super() defining-class cache and invalidation

#[test]
fn zero_argument_super_uses_cached_defining_class_and_invalidates() {
    let _guard = test_guard();
    hydro_runtime_init();

    let a_method = generated_function(returns_one, "method", &["self"]);
    let b_method = generated_function(super_method_body, "method", &["self"]);
    let a_class = class("SuperA", NONE, &[("method", a_method)]);
    let b_class = class_multi("SuperB", &[a_class], &[("method", b_method, 0)], &[]);
    let c_class = class_multi("SuperC", &[b_class], &[], &[]);
    let d_class = class_multi("SuperD", &[b_class], &[], &[]);
    let c_instance = hydro_instance_new(c_class);
    let d_instance = hydro_instance_new(d_class);
    assert_no_error();

    // `B.method` calls `super().method()` with no explicit start class; the
    // cached defining class must skip B and reach A every time.
    for _ in 0..8 {
        assert_int(method(c_instance, "method", &[]), 1);
        assert_int(method(d_instance, "method", &[]), 1);
    }
    let _ = hydro_gc_collect();
    assert_int(method(c_instance, "method", &[]), 1);
    assert_int(method(d_instance, "method", &[]), 1);

    // Mutating the resolved super method invalidates the class-epoch cache;
    // collection also clears caches but must keep the new resolution visible.
    let patched_a = generated_function(returns_three, "method", &["self"]);
    assert_eq!(setattr(a_class, "method", patched_a), NONE);
    assert_int(method(c_instance, "method", &[]), 3);
    assert_int(method(d_instance, "method", &[]), 3);
    let _ = hydro_gc_collect();
    assert_int(method(c_instance, "method", &[]), 3);
    assert_int(method(d_instance, "method", &[]), 3);

    // Deleting the runtime assignment restores the frozen A implementation.
    assert_eq!(delete_attr(a_class, "method"), NONE);
    assert_int(method(c_instance, "method", &[]), 1);
    let _ = hydro_gc_collect();
    assert_int(method(c_instance, "method", &[]), 1);

    // Deleting the frozen method too leaves the proxy with no target.
    assert_eq!(delete_attr(a_class, "method"), NONE);
    method(c_instance, "method", &[]);
    assert_pending_tag(ATTRIBUTE_ERROR);

    // Reinstalling the method after deletion is visible through the cached
    // defining class on the subclass instances.
    assert_eq!(setattr(a_class, "method", a_method), NONE);
    assert_int(method(c_instance, "method", &[]), 1);
    let _ = hydro_gc_collect();
    assert_int(method(d_instance, "method", &[]), 1);
    assert_no_error();
}
