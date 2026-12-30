#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::cell::Cell;

use super::*;

use crate::modules::helpers::test_support::{
    as_int, call as test_call, call_kw, call_value, get, message, string,
};

fn int(n: i64) -> i64 {
    value::encode_int(n).expect("representable")
}

fn target() -> i64 {
    value::native_function_new("functools", "reduce", 3)
}

fn standin_partialmethod_class() -> i64 {
    value::class_new("partialmethod".to_string(), NONE, Vec::new())
}

fn descriptor(function: i64) -> i64 {
    let instance = value::instance_new(standin_partialmethod_class());
    value::instance_setattr(instance, "func".to_string(), function);
    instance
}

#[test]
fn unwrap_partial_follows_the_whole_chain() {
    exc::init();
    let target = target();
    let once = value::partial_new(target, vec![int(1)]);
    let twice = value::partial_new(once, vec![int(2)]);
    assert_eq!(unwrap_partial(twice), target);
    assert_eq!(unwrap_partial(once), target);
    // A non-partial callable is returned unchanged.
    assert_eq!(unwrap_partial(target), target);
    assert!(!exc::pending());
}

#[test]
fn unwrap_partialmethod_unwraps_representable_descriptors() {
    exc::init();
    let target = target();
    assert_eq!(unwrap_partialmethod(target), target);

    let partialmethod = descriptor(target);
    assert_eq!(unwrap_partialmethod(partialmethod), target);

    // The descriptor's `func` may itself be a partial chain.
    let nested = descriptor(value::partial_new(target, vec![int(9)]));
    assert_eq!(unwrap_partialmethod(nested), target);

    // A `__partialmethod__` back-reference is followed, like CPython.
    let marker = descriptor(target);
    let method = value::instance_new(partialmethod_class());
    value::instance_setattr(method, "func".to_string(), marker);
    value::instance_setattr(method, "__partialmethod__".to_string(), marker);
    assert_eq!(unwrap_partialmethod(method), target);
    assert!(!exc::pending());
}

#[test]
fn singledispatchmethod_get_resolves_function_and_class() {
    exc::init();
    let target = target();
    let descriptor = descriptor(target);

    // One-argument form resolves the underlying function.
    assert_eq!(
        call("_singledispatchmethod_get", &[descriptor]).expect("helper"),
        target
    );

    // Three-argument form builds the descriptor wrapper instance.
    let instance =
        call("_singledispatchmethod_get", &[descriptor, NONE, NONE]).expect("helper");
    assert!(value::as_instance(instance).is_some());
    assert_eq!(
        value::instance_class_value(instance),
        Some(singledispatchmethod_get_class())
    );
    assert_eq!(value::instance_attr(instance, "_func"), Some(target));
    let rendered = call("_singledispatchmethod_get.__repr__", &[instance]).expect("repr");
    assert!(value::as_str(rendered)
        .expect("str")
        .contains("single dispatch method"));

    // A missing `func` attribute is an AttributeError, not a fake value.
    assert!(call("_singledispatchmethod_get", &[int(3)]).is_some());
    assert!(exc::pending());
    exc::init();
}

/// A wrapper callable reading `count` positional values into a tuple.
fn capture_function(count: usize) -> i64 {
    extern "C" fn capture1(argv: *const i64) -> i64 {
        value::tuple_new(vec![unsafe { *argv }])
    }
    extern "C" fn capture2(argv: *const i64) -> i64 {
        value::tuple_new(vec![unsafe { *argv }, unsafe { *argv.add(1) }])
    }
    extern "C" fn capture3(argv: *const i64) -> i64 {
        value::tuple_new(vec![unsafe { *argv }, unsafe { *argv.add(1) }, unsafe {
            *argv.add(2)
        }])
    }
    extern "C" fn capture4(argv: *const i64) -> i64 {
        value::tuple_new(vec![
            unsafe { *argv },
            unsafe { *argv.add(1) },
            unsafe { *argv.add(2) },
            unsafe { *argv.add(3) },
        ])
    }
    let (entry, arity): (usize, usize) = match count {
        1 => (capture1 as *const () as usize, 1),
        2 => (capture2 as *const () as usize, 2),
        3 => (capture3 as *const () as usize, 3),
        4 => (capture4 as *const () as usize, 4),
        _ => panic!("unsupported capture arity"),
    };
    value::function_new(entry, arity, "f".to_string())
}

fn tuple_items(v: i64) -> Vec<i64> {
    value::as_tuple(v).expect("tuple").to_vec()
}

#[test]
fn placeholder_is_a_singleton_of_its_type() {
    exc::init();
    let first = placeholder();
    assert_eq!(first, placeholder(), "singleton identity");
    assert_eq!(
        value::instance_class_value(first),
        Some(placeholder_type_class())
    );
    assert_eq!(
        value::as_str(call("_placeholder_repr", &[first]).expect("repr")),
        Some("Placeholder")
    );
    // `repr(Placeholder)` goes through `_PlaceholderType.__repr__`, which
    // declares a `self` parameter and a full-entry trampoline but has no
    // module spec: the class-method binder must run it directly.
    assert_eq!(value::repr(first), "Placeholder");
    assert!(!exc::pending(), "repr(Placeholder) raised");
    assert_eq!(constant("Placeholder"), first);
    assert_eq!(constant("_PlaceholderType"), placeholder_type_class());
    assert!(!exc::pending());
}

#[test]
fn partialmethod_records_arguments_and_renders() {
    exc::init();
    let target = target();
    let pm = new_partialmethod(&[target, int(1), int(2)], &[]);
    assert_eq!(value::instance_class_value(pm), Some(partialmethod_class()));
    assert_eq!(value::instance_attr(pm, "func"), Some(target));
    assert_eq!(
        tuple_items(value::instance_attr(pm, "args").expect("args")),
        vec![int(1), int(2)]
    );
    assert_eq!(value::instance_attr(pm, "_phcount"), Some(int(0)));
    let rendered =
        value::as_str(call("_partialmethod_repr", &[pm]).expect("repr")).expect("str");
    assert!(
        rendered.starts_with("functools.partialmethod("),
        "{rendered}"
    );
    assert!(
        rendered.contains('1') && rendered.contains('2'),
        "{rendered}"
    );

    // Trailing placeholders and Placeholder keywords are rejected.
    exc::init();
    new_partialmethod(&[target, placeholder()], &[]);
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("trailing Placeholders"));
    exc::init();
    new_partialmethod(&[target], &[("x".to_string(), placeholder())]);
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("Placeholder cannot be passed"));
    exc::clear();
}

#[test]
fn partialmethod_get_binds_and_merges_placeholders() {
    exc::init();
    let target = capture_function(3);
    let pm = new_partialmethod(&[target, int(10)], &[]);
    let instance = value::instance_new(standin_partialmethod_class());
    let bound = call("_partialmethod_get", &[pm, instance, NONE]).expect("__get__");
    assert!(!exc::pending());
    let result = crate::core::builtins::call(bound, 1, [int(20)].as_ptr());
    assert!(!exc::pending());
    let items = tuple_items(result);
    assert_eq!(items, vec![instance, int(10), int(20)]);

    // Placeholder holes consume the call's leading arguments.
    exc::init();
    let target = capture_function(4);
    let pm = new_partialmethod(&[target, placeholder(), int(2)], &[]);
    let bound = call("_partialmethod_get", &[pm, instance, NONE]).expect("__get__");
    let args = [int(7), int(9)];
    let result = crate::core::builtins::call(bound, args.len(), args.as_ptr());
    assert!(!exc::pending());
    assert_eq!(tuple_items(result), vec![instance, int(7), int(2), int(9)]);

    // Too few call arguments for the placeholders is a TypeError.
    exc::init();
    let bound = call("_partialmethod_get", &[pm, instance, NONE]).expect("__get__");
    crate::core::builtins::call(bound, 0, std::ptr::null());
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("missing positional arguments"));
    exc::clear();
}

#[test]
fn partialmethod_class_access_requires_a_receiver() {
    exc::init();
    let target = capture_function(3);
    let pm = new_partialmethod(&[target, int(1), int(2)], &[]);
    // Class access returns the unbound callable: the first call argument
    // becomes the receiver.
    let unbound = call("_partialmethod_get", &[pm, NONE, NONE]).expect("__get__");
    let receiver = value::instance_new(standin_partialmethod_class());
    let result = crate::core::builtins::call(unbound, 1, [receiver].as_ptr());
    assert!(!exc::pending());
    assert_eq!(tuple_items(result), vec![receiver, int(1), int(2)]);

    exc::init();
    crate::core::builtins::call(unbound, 0, std::ptr::null());
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("cls_or_self"));
    exc::clear();
}

#[test]
fn nested_partialmethods_flatten_like_cpython() {
    exc::init();
    let target = target();
    let inner = new_partialmethod(&[target, int(1)], &[("a".to_string(), int(5))]);
    let outer = new_partialmethod(&[inner, int(2)], &[("b".to_string(), int(6))]);
    assert_eq!(value::instance_attr(outer, "func"), Some(target));
    assert_eq!(
        tuple_items(value::instance_attr(outer, "args").expect("args")),
        vec![int(1), int(2)]
    );
    let keywords = value::instance_attr(outer, "keywords").expect("keywords");
    let pairs = value::as_dict(keywords).expect("dict");
    assert_eq!(pairs.len(), 2);
    assert!(pairs
        .iter()
        .any(|(key, item)| value::as_str(*key) == Some("a") && *item == int(5)));
    assert!(pairs
        .iter()
        .any(|(key, item)| value::as_str(*key) == Some("b") && *item == int(6)));
    assert!(!exc::pending());
}

#[test]
fn partialmethods_reject_non_callables() {
    exc::init();
    new_partialmethod(&[int(3)], &[]);
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("callable or a descriptor"));
    exc::clear();
}

fn text(content: &str) -> i64 {
    value::str_alloc(content.to_string())
}

fn attribute(obj: i64, name: &str) -> i64 {
    let result = crate::core::methods::getattr(obj, name.as_ptr(), name.len());
    assert!(!exc::pending(), "reading {name} raised");
    result
}

fn set_attribute(obj: i64, name: &str, item: i64) {
    crate::core::methods::setattr(obj, name.as_ptr(), name.len(), item);
    assert!(!exc::pending(), "setting {name} raised");
}

fn name_tuple(names: &[&str]) -> i64 {
    let items: Vec<i64> = names.iter().map(|name| text(name)).collect();
    let roots = heap::root_values(&items);
    let tuple = value::tuple_new(items);
    heap::release_roots(roots);
    tuple
}

#[test]
fn update_wrapper_copies_metadata_and_records_wrapped() {
    exc::init();
    let wrapped = value::identity_function_new("wrapped");
    let wrapper = value::identity_function_new("wrapper");
    set_attribute(wrapped, "__doc__", text("wrapped docs"));
    set_attribute(wrapped, "__module__", text("pkg.mod"));
    set_attribute(wrapped, "__annotations__", value::dict_new(Vec::new()));
    set_attribute(wrapped, "custom", int(7));

    assert_eq!(call("update_wrapper", &[wrapper, wrapped]), Some(wrapper));
    assert!(!exc::pending());

    assert_eq!(
        value::as_str(attribute(wrapper, "__name__")),
        Some("wrapped")
    );
    assert_eq!(
        value::as_str(attribute(wrapper, "__qualname__")),
        Some("wrapped")
    );
    assert_eq!(
        value::as_str(attribute(wrapper, "__doc__")),
        Some("wrapped docs")
    );
    assert_eq!(
        value::as_str(attribute(wrapper, "__module__")),
        Some("pkg.mod")
    );
    assert!(value::as_dict(attribute(wrapper, "__annotations__")).is_some());
    // The wrapped function's `__dict__` entries move to the wrapper; the
    // `__wrapped__` back-reference lives there too.
    assert_eq!(attribute(wrapper, "custom"), int(7));
    let dictionary = value::as_dict(attribute(wrapper, "__dict__"))
        .expect("wrapper __dict__")
        .to_vec();
    assert_eq!(dictionary.len(), 2);
    assert!(dictionary
        .iter()
        .any(|(key, _)| value::as_str(*key) == Some("custom")));
    assert!(dictionary
        .iter()
        .any(|(key, _)| value::as_str(*key) == Some("__wrapped__")));
    // `__wrapped__` is the back-reference `inspect.unwrap` follows.
    assert_eq!(attribute(wrapper, "__wrapped__"), wrapped);
    // The wrapped function itself is untouched.
    assert_eq!(
        value::as_str(attribute(wrapped, "__name__")),
        Some("wrapped")
    );
}

#[test]
fn update_wrapper_skips_metadata_the_wrapped_callable_lacks() {
    exc::init();
    let wrapped = value::identity_function_new("bare");
    let wrapper = value::identity_function_new("wrapper");
    // Hydro retains no module or annotation payload on function values, so
    // those slots are absent and `update_wrapper` must skip them instead of
    // fabricating a value; the wrapper keeps its own assignment.
    set_attribute(wrapper, "__module__", text("own.module"));

    call("update_wrapper", &[wrapper, wrapped]).expect("update_wrapper");
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(attribute(wrapper, "__module__")),
        Some("own.module")
    );

    // A slot the wrapped function never exposes stays absent.
    crate::core::methods::getattr(
        wrapper,
        b"__annotations__".as_ptr(),
        "__annotations__".len(),
    );
    assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    exc::clear();
    // `__doc__` exists on every function and is `None` for the bare one.
    assert_eq!(attribute(wrapper, "__doc__"), NONE);
    assert_eq!(attribute(wrapper, "__wrapped__"), wrapped);
}

#[test]
fn wraps_decorator_applies_update_wrapper_and_wraps_partials() {
    exc::init();
    let wrapped = value::identity_function_new("wrapped");
    set_attribute(wrapped, "__doc__", text("docs"));

    let decorator = wraps_decorator(wrapped, None, None);
    // The decorator is a partial of the internal apply helper, so the
    // wrapped callable is a traced edge of the decorator value.
    let apply = unwrap_partial(decorator);
    assert_eq!(
        value::as_function(apply).map(|function| function.name.as_str()),
        Some("_wraps_apply")
    );

    let wrapper = value::identity_function_new("wrapper");
    let argv = [wrapper];
    let applied = crate::core::builtins::call(decorator, 1, argv.as_ptr());
    assert!(!exc::pending());
    assert_eq!(applied, wrapper);
    assert_eq!(
        value::as_str(attribute(wrapper, "__name__")),
        Some("wrapped")
    );
    assert_eq!(value::as_str(attribute(wrapper, "__doc__")), Some("docs"));
    assert_eq!(attribute(wrapper, "__wrapped__"), wrapped);

    // A `functools.partial` is a valid wrapper: its own attributes stay
    // readable and the metadata is attached to it.
    let function = target();
    let partial = value::partial_new(function, vec![int(1)]);
    let argv = [partial];
    assert_eq!(
        crate::core::builtins::call(decorator, 1, argv.as_ptr()),
        partial
    );
    assert!(!exc::pending());
    assert_eq!(attribute(partial, "__wrapped__"), wrapped);
    assert_eq!(attribute(partial, "func"), function);
    assert_eq!(
        value::as_tuple(attribute(partial, "args")).map(|items| items.to_vec()),
        Some(vec![int(1)])
    );
}

#[test]
fn update_wrapper_honours_custom_assigned_and_updated() {
    exc::init();
    let wrapped = value::identity_function_new("wrapped");
    let wrapper = value::identity_function_new("wrapper");
    set_attribute(wrapped, "__doc__", text("wrapped docs"));
    set_attribute(wrapper, "__doc__", text("wrapper docs"));
    let wrapped_extra = value::dict_new(vec![(text("a"), int(1))]);
    let wrapper_extra = value::dict_new(vec![(text("b"), int(2))]);
    set_attribute(wrapped, "extra", wrapped_extra);
    set_attribute(wrapper, "extra", wrapper_extra);

    let assigned = name_tuple(&["__name__"]);
    let updated = name_tuple(&["extra"]);
    call("update_wrapper", &[wrapper, wrapped, assigned, updated]).expect("update_wrapper");
    assert!(!exc::pending());

    // Only the listed assigned slot is copied.
    assert_eq!(
        value::as_str(attribute(wrapper, "__name__")),
        Some("wrapped")
    );
    assert_eq!(
        value::as_str(attribute(wrapper, "__doc__")),
        Some("wrapper docs")
    );
    // The listed updated mapping merges the wrapped entries into the
    // wrapper's own mapping.
    let extra = attribute(wrapper, "extra");
    assert_eq!(extra, wrapper_extra);
    let pairs = value::as_dict(extra).expect("dict");
    assert_eq!(pairs.len(), 2);
    assert_eq!(
        pairs
            .iter()
            .find_map(|(key, item)| (value::as_str(*key) == Some("a")).then_some(*item)),
        Some(int(1))
    );
    assert_eq!(attribute(wrapper, "__wrapped__"), wrapped);
    // The `__dict__` update is skipped when it is not requested.
    assert!(value::function_attribute(wrapper, "__wrapped__").is_some());
    assert_eq!(value::function_attribute(wrapper, "unrelated"), None);

    // An empty `updated` skips the dictionary update entirely.
    let second = value::identity_function_new("second");
    let source = value::identity_function_new("source");
    set_attribute(source, "custom", int(3));
    call(
        "update_wrapper",
        &[second, source, name_tuple(&["__name__"]), name_tuple(&[])],
    )
    .expect("update_wrapper");
    assert!(!exc::pending());
    assert_eq!(value::as_str(attribute(second, "__name__")), Some("source"));
    assert_eq!(value::function_attribute(second, "custom"), None);

    // `wraps` forwards the same custom lists through its decorator.
    let via_wraps = value::identity_function_new("via wraps");
    let own_extra = value::dict_new(vec![(text("own"), int(4))]);
    set_attribute(via_wraps, "extra", own_extra);
    let argv = [wrapped, name_tuple(&["__name__"]), name_tuple(&[])];
    let decorator =
        crate::modules::call_native("functools", "wraps", argv.len(), argv.as_ptr());
    assert!(!exc::pending());
    // The decorator binds `wrapped`/`assigned`/`updated` on a partial of
    // the apply helper, so applying it only supplies the wrapper.
    assert_eq!(
        value::as_function(unwrap_partial(decorator)).map(|function| function.name.as_str()),
        Some("_wraps_apply")
    );
    let argv = [via_wraps];
    assert_eq!(
        crate::core::builtins::call(decorator, 1, argv.as_ptr()),
        via_wraps
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(attribute(via_wraps, "__name__")),
        Some("wrapped")
    );
    assert_eq!(value::as_str(attribute(via_wraps, "__doc__")), None);
    // The empty `updated` list leaves the wrapper's own mapping alone.
    assert_eq!(attribute(via_wraps, "extra"), own_extra);
    assert_eq!(
        value::as_dict(attribute(via_wraps, "extra")).map(|pairs| pairs.len()),
        Some(1)
    );
    assert_eq!(attribute(via_wraps, "__wrapped__"), wrapped);

    // Codegen pads an omitted keyword slot with `None`, the compiled form
    // of `wraps(f, updated=("extra",))`; the default `assigned` list still
    // applies while the custom update list is forwarded.
    let merged = value::identity_function_new("merged");
    let merged_extra = value::dict_new(vec![(text("own"), int(5))]);
    set_attribute(merged, "extra", merged_extra);
    let argv = [wrapped, NONE, name_tuple(&["extra"])];
    let decorator =
        crate::modules::call_native("functools", "wraps", argv.len(), argv.as_ptr());
    assert!(!exc::pending());
    let argv = [merged];
    assert_eq!(
        crate::core::builtins::call(decorator, 1, argv.as_ptr()),
        merged
    );
    assert!(!exc::pending());
    assert_eq!(
        value::as_str(attribute(merged, "__doc__")),
        Some("wrapped docs")
    );
    assert_eq!(
        value::as_str(attribute(merged, "__name__")),
        Some("wrapped")
    );
    // The custom update runs in place on the wrapper's own mapping.
    assert_eq!(attribute(merged, "extra"), merged_extra);
    assert_eq!(
        value::as_dict(merged_extra).map(|pairs| pairs.len()),
        Some(2)
    );
    assert_eq!(attribute(merged, "__wrapped__"), wrapped);
    assert!(!exc::pending());
}

thread_local! {
    /// Counts how many times the `cached_property` getter ran on this
    /// thread. The tests share the process, so a process-wide counter
    /// would let concurrent tests overwrite each other's tally; per-thread
    /// state keeps every test's count its own.
    static CACHED_PROPERTY_CALLS: Cell<usize> = const { Cell::new(0) };
}

/// The calls observed by the current test thread.
fn cached_property_calls() -> usize {
    CACHED_PROPERTY_CALLS.with(Cell::get)
}

extern "C" fn cached_property_getter_entry(_argv: *const i64) -> i64 {
    let calls = CACHED_PROPERTY_CALLS.with(|counter| {
        let calls = counter.get();
        counter.set(calls + 1);
        calls
    });
    int(calls as i64)
}

/// A getter reporting how many times it has been called. Resets the
/// counter, so a test observes only its own calls.
fn counting_getter() -> i64 {
    CACHED_PROPERTY_CALLS.with(|counter| counter.set(0));
    value::function_new(
        cached_property_getter_entry as *const () as usize,
        1,
        "value".to_string(),
    )
}

/// `class Holder: value = <descriptor>`.
fn holder_class(descriptor: i64) -> i64 {
    value::class_new_full(
        "Holder".to_string(),
        NONE,
        Vec::new(),
        vec![("value".to_string(), descriptor)],
    )
}

#[test]
fn cached_property_caches_per_instance_in_the_instance_namespace() {
    exc::init();
    let descriptor = build_cached_property(counting_getter());
    assert_eq!(
        value::instance_class_name(descriptor),
        Some("cached_property")
    );
    assert_eq!(value::instance_attr(descriptor, "attrname"), Some(NONE));

    let class = holder_class(descriptor);
    // Class access returns the descriptor itself and never runs the
    // getter.
    assert_eq!(attribute(class, "value"), descriptor);
    assert_eq!(cached_property_calls(), 0);

    let instance = value::instance_new(class);
    let first = attribute(instance, "value");
    assert_eq!(value::as_integer(first), Some(0));
    assert_eq!(cached_property_calls(), 1);
    // The cache is an ordinary instance attribute under the attribute
    // name, so a later read never reaches `__get__`.
    assert_eq!(value::instance_attr(instance, "value"), Some(first));
    assert_eq!(attribute(instance, "value"), first);
    assert_eq!(cached_property_calls(), 1);
    // The descriptor records the recovered name, like `__set_name__`.
    assert_eq!(
        value::instance_attr(descriptor, "attrname").and_then(value::as_str),
        Some("value")
    );
    // A second instance computes its own value.
    let other = value::instance_new(class);
    assert_eq!(value::as_integer(attribute(other, "value")), Some(1));
    assert_eq!(cached_property_calls(), 2);
    assert!(!exc::pending());
}

#[test]
fn cached_property_set_name_records_and_rejects_a_second_name() {
    exc::init();
    let descriptor = build_cached_property(counting_getter());
    assert_eq!(
        call(
            "_cached_property_set_name",
            &[descriptor, NONE, text("value")]
        ),
        Some(NONE)
    );
    assert_eq!(
        value::instance_attr(descriptor, "attrname").and_then(value::as_str),
        Some("value")
    );
    // Repeating the same name is idempotent.
    assert_eq!(
        call(
            "_cached_property_set_name",
            &[descriptor, NONE, text("value")]
        ),
        Some(NONE)
    );
    assert!(!exc::pending());
    // A second, different name is CPython's TypeError.
    call(
        "_cached_property_set_name",
        &[descriptor, NONE, text("other")],
    );
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value()).contains("two different names"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();
    // A non-string name cannot be recorded.
    call("_cached_property_set_name", &[descriptor, NONE, int(3)]);
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("must be a string"));
    exc::clear();
}

#[test]
fn cached_property_reports_the_cpython_errors() {
    // A descriptor unreachable from the owner namespace has no name.
    exc::init();
    let descriptor = build_cached_property(counting_getter());
    let class = value::class_new("Holder".to_string(), NONE, Vec::new());
    let instance = value::instance_new(class);
    cached_property_get(descriptor, instance, class);
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value()).contains("without calling __set_name__"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();

    // Two attribute names for the same descriptor are rejected, like
    // CPython's second `__set_name__` call.
    let descriptor = build_cached_property(counting_getter());
    let _class = value::class_new_full(
        "Holder".to_string(),
        NONE,
        Vec::new(),
        vec![("first".to_string(), descriptor)],
    );
    cached_property_set_name(descriptor, text("second"));
    assert!(exc::pending());
    let message = value::to_string(exc::pending_value());
    assert!(message.contains("two different names"), "{message}");
    exc::clear();

    // A slots-only class has no instance `__dict__` to cache into.
    let descriptor = build_cached_property(counting_getter());
    let class = value::class_new_full(
        "Slotted".to_string(),
        NONE,
        Vec::new(),
        vec![
            ("__slots__".to_string(), text("value")),
            ("value".to_string(), descriptor),
        ],
    );
    let instance = value::instance_new(class);
    crate::core::methods::getattr(instance, b"value".as_ptr(), 5);
    assert!(exc::pending());
    assert_eq!(
        value::to_string(exc::pending_value()),
        "No '__dict__' attribute on 'Slotted' instance to cache 'value' property."
    );
    exc::clear();
    assert_eq!(cached_property_calls(), 0);
    assert!(!exc::pending());
}

#[test]
fn cached_property_constructor_matches_cpython_metadata() {
    exc::init();
    let getter = value::identity_function_new("value");
    set_attribute(getter, "__doc__", text("doc"));
    set_attribute(getter, "__module__", text("pkg.mod"));
    let descriptor = call("cached_property", &[getter]).expect("cached_property");
    assert_eq!(
        value::instance_class_name(descriptor),
        Some("cached_property")
    );
    assert_eq!(value::instance_attr(descriptor, "func"), Some(getter));
    assert_eq!(value::as_str(attribute(descriptor, "__doc__")), Some("doc"));
    assert_eq!(
        value::as_str(attribute(descriptor, "__module__")),
        Some("pkg.mod")
    );
    assert_eq!(
        value::as_str(attribute(descriptor, "__name__")),
        Some("value")
    );
    assert_eq!(value::instance_attr(descriptor, "attrname"), Some(NONE));
    assert!(!exc::pending());

    // The keyword form binds the same slot.
    let keyword = new_cached_property(&[], &[("func".to_string(), getter)]);
    assert_eq!(value::instance_attr(keyword, "func"), Some(getter));
    assert!(!exc::pending());

    // A missing getter and unexpected/duplicate keywords are TypeErrors
    // with CPython's `__init__` messages.
    call("cached_property", &[]);
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value())
            .contains("missing 1 required positional argument: 'func'"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();
    new_cached_property(&[getter], &[("func".to_string(), getter)]);
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("multiple values"));
    exc::clear();
    new_cached_property(&[getter], &[("other".to_string(), getter)]);
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("unexpected keyword argument"));
    exc::clear();
}

#[test]
fn wrapper_constants_match_cpython_defaults() {
    exc::init();
    let assigned: Vec<String> = tuple_items(constant("WRAPPER_ASSIGNMENTS"))
        .into_iter()
        .map(|item| value::as_str(item).expect("string").to_string())
        .collect();
    assert_eq!(
        assigned,
        vec![
            "__module__",
            "__name__",
            "__qualname__",
            "__doc__",
            "__annotations__"
        ]
    );
    assert_eq!(
        tuple_items(constant("WRAPPER_UPDATES"))
            .into_iter()
            .map(|item| value::as_str(item).expect("string").to_string())
            .collect::<Vec<String>>(),
        vec!["__dict__"]
    );
    assert!(!exc::pending());
}

/// An implementation whose second parameter can be bound by keyword, used
/// to observe the forwarding done by a dispatcher.
fn keyword_capture() -> i64 {
    extern "C" fn capture(argv: *const i64) -> i64 {
        value::tuple_new(vec![unsafe { *argv }, unsafe { *argv.add(1) }])
    }
    let function = value::native_function_new("functools", "keyword_capture", usize::MAX);
    value::function_set_signature(
        function,
        vec![positional_parameter("value"), positional_parameter("flag")],
    );
    value::function_set_full_entry(function, capture as *const () as usize);
    function
}

#[test]
fn singledispatch_registers_and_dispatches() {
    exc::init();
    let default = capture_function(1);
    let dispatcher = new_singledispatch(default);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(value::instance_attr(dispatcher, "func"), Some(default));
    assert_eq!(
        value::instance_attr(dispatcher, "__wrapped__"),
        Some(default)
    );
    assert_eq!(
        value::instance_class_value(dispatcher),
        Some(singledispatch_class())
    );
    let registry = value::instance_attr(dispatcher, "registry").expect("registry");
    assert_eq!(value::as_dict(registry).map(|pairs| pairs.len()), Some(1));
    // The default implementation is registered for `object`.
    assert_eq!(dispatch_method(dispatcher, value::object_class()), default);

    // An unmatched argument falls back to the default implementation.
    let text_value = value::str_alloc("text".to_string());
    let result = crate::core::builtins::call(dispatcher, 1, [text_value].as_ptr());
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(tuple_items(result), vec![text_value]);

    // Registering a class routes instances of it to the implementation.
    let int_class = value::type_class(int(7));
    let implementation = capture_function(1);
    assert_eq!(
        register(dispatcher, int_class, implementation),
        implementation
    );
    assert!(!exc::pending());
    assert_eq!(dispatch_method(dispatcher, int_class), implementation);
    let result = crate::core::builtins::call(dispatcher, 1, [int(7)].as_ptr());
    assert_eq!(tuple_items(result), vec![int(7)]);

    // `register(cls)` returns a decorator that registers its argument and
    // hands it back unchanged.
    let str_class = value::type_class(value::str_alloc(String::new()));
    let decorator = register(dispatcher, str_class, NONE);
    assert!(!exc::pending());
    let decorated = capture_function(1);
    assert_eq!(
        crate::core::builtins::call(decorator, 1, [decorated].as_ptr()),
        decorated
    );
    assert_eq!(dispatch_method(dispatcher, str_class), decorated);

    // An empty call is CPython's "requires at least 1 positional argument".
    exc::init();
    let empty_args = value::list_new(Vec::new());
    let empty_kwargs = value::dict_new(Vec::new());
    dispatch_call(dispatcher, empty_args, empty_kwargs);
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value())
            .contains("requires at least 1 positional argument"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();
    // `dispatch()` needs a class.
    dispatch_method(dispatcher, int(3));
    assert!(exc::pending());
    assert!(value::to_string(exc::pending_value()).contains("must be a class"));
    exc::clear();
}

#[test]
fn singledispatch_registers_annotated_functions() {
    exc::init();
    let dispatcher = new_singledispatch(capture_function(1));
    let int_class = value::type_class(int(0));

    // Distinct function values: `capture_function(1)` would return the same
    // canonical object for every call, sharing its annotation slot.
    let annotated = value::identity_function_new("annotated");
    let annotations = value::dict_new(vec![(value::str_alloc("arg".to_string()), int_class)]);
    assert!(write_attribute(annotated, "__annotations__", annotations));
    assert_eq!(register(dispatcher, annotated, NONE), annotated);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(dispatch_method(dispatcher, int_class), annotated);

    // A string annotation is resolved through the builtin type names.
    let text_implementation = value::identity_function_new("text_implementation");
    let annotations = value::dict_new(vec![(
        value::str_alloc("value".to_string()),
        value::str_alloc("str".to_string()),
    )]);
    assert!(write_attribute(
        text_implementation,
        "__annotations__",
        annotations
    ));
    assert_eq!(
        register(dispatcher, text_implementation, NONE),
        text_implementation
    );
    let str_class = value::type_class(value::str_alloc(String::new()));
    assert_eq!(dispatch_method(dispatcher, str_class), text_implementation);

    // `register(non_class, func)` is a TypeError.
    exc::init();
    register(dispatcher, int(3), capture_function(1));
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value()).contains("is not a class or union type"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();

    // A bare `@register` on a function without annotations is a TypeError.
    let plain = value::identity_function_new("plain");
    register(dispatcher, plain, NONE);
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value()).contains("Use either"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();

    // An annotation that is not a class is reported with its parameter.
    let invalid = value::identity_function_new("invalid");
    let annotations = value::dict_new(vec![(value::str_alloc("arg".to_string()), int(3))]);
    write_attribute(invalid, "__annotations__", annotations);
    register(dispatcher, invalid, NONE);
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value()).contains("Invalid annotation for 'arg'"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();
}

#[test]
fn singledispatch_forwards_keyword_arguments() {
    exc::init();
    let dispatcher = new_singledispatch(capture_function(1));
    let int_class = value::type_class(int(1));
    register(dispatcher, int_class, keyword_capture());
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    let args = value::list_new(vec![int(3)]);
    let keywords = value::dict_new(vec![(value::str_alloc("flag".to_string()), int(9))]);
    let result = dispatch_call(dispatcher, args, keywords);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(tuple_items(result), vec![int(3), int(9)]);
    // The dispatcher is callable through the generic instance path too.
    let pairs = [value::str_alloc("flag".to_string()), int(4)];
    let result =
        crate::core::builtins::call_kw(dispatcher, 1, [int(2)].as_ptr(), 1, pairs.as_ptr());
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(tuple_items(result), vec![int(2), int(4)]);
}

#[test]
fn singledispatchmethod_dispatches_and_binds() {
    exc::init();
    // The default implementation receives `(self, value)`.
    let default = capture_function(2);
    let descriptor = new_singledispatchmethod(default);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(
        value::instance_class_value(descriptor),
        Some(singledispatchmethod_class())
    );
    assert_eq!(value::instance_attr(descriptor, "func"), Some(default));
    let dispatcher = value::instance_attr(descriptor, "dispatcher").expect("dispatcher");

    let class = value::class_new("Holder".to_string(), NONE, Vec::new());
    let instance = value::instance_new(class);
    let wrapper = call(
        "_singledispatchmethod_descriptor_get",
        &[descriptor, instance, class],
    )
    .expect("__get__");
    assert_eq!(
        value::instance_class_value(wrapper),
        Some(singledispatchmethod_get_class())
    );
    // The wrapper dispatches on the first call argument and binds the
    // receiver the descriptor was read from.
    let argument = int(5);
    let result = crate::core::builtins::call(wrapper, 1, [argument].as_ptr());
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(tuple_items(result), vec![instance, argument]);

    // A registered implementation for `int` takes over.
    let int_class = value::type_class(int(0));
    let specialised = capture_function(2);
    assert_eq!(
        singledispatchmethod_register(descriptor, int_class, specialised),
        specialised
    );
    assert!(!exc::pending());
    assert_eq!(dispatch_method(dispatcher, int_class), specialised);
    let result = crate::core::builtins::call(wrapper, 1, [argument].as_ptr());
    assert_eq!(tuple_items(result), vec![instance, argument]);

    // Class access leaves the receiver to the caller.
    let unbound = call(
        "_singledispatchmethod_descriptor_get",
        &[descriptor, NONE, class],
    )
    .expect("__get__");
    let args = [instance, argument];
    let result = crate::core::builtins::call(unbound, args.len(), args.as_ptr());
    assert_eq!(tuple_items(result), vec![instance, argument]);

    // The descriptor renders like CPython's and rejects non-callables.
    let rendered = call("_singledispatchmethod_repr", &[descriptor]).expect("repr");
    assert!(
        value::as_str(rendered)
            .expect("str")
            .starts_with("<single dispatch method descriptor "),
        "{}",
        value::as_str(rendered).unwrap_or("?")
    );
    new_singledispatchmethod(int(3));
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value()).contains("is not callable or a descriptor"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();
}

fn key_of(instance: i64) -> i64 {
    value::instance_attr(instance, "key")
        .and_then(value::as_integer)
        .unwrap_or(0)
}

extern "C" fn less_by_key(argv: *const i64) -> i64 {
    // SAFETY: the comparison binder passes `(self, other)`.
    let this = unsafe { *argv };
    let other = unsafe { *argv.add(1) };
    value::bool_value(key_of(this) < key_of(other))
}

fn ordering_operation(name: &str) -> i64 {
    // A generated-style wrapper: the class-level method is called with
    // `(self, other)` and dispatches through its body, exactly like a
    // compiled Python method.
    value::function_new(less_by_key as *const () as usize, 2, name.to_string())
}

fn ordering_class() -> i64 {
    value::class_new_full(
        "Ordered".to_string(),
        NONE,
        vec![(
            "__lt__".to_string(),
            ordering_operation("test_less"),
            MethodKind::Normal,
        )],
        Vec::new(),
    )
}

fn ordered_instance(class: i64, key: i64) -> i64 {
    let instance = value::instance_new(class);
    value::instance_setattr(instance, "key".to_string(), int(key));
    instance
}

#[test]
fn total_ordering_installs_the_derived_comparisons() {
    exc::init();
    let class = ordering_class();
    assert_eq!(total_ordering(class), class);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    for name in ["__lt__", "__le__", "__gt__", "__ge__"] {
        assert!(value::class_lookup(class, name).is_some(), "{name}");
    }
    let a = ordered_instance(class, 1);
    let b = ordered_instance(class, 2);
    let test = |op| value::truthy(crate::core::ops::binop(op, a, b));
    assert!(test(crate::core::ops::OP_LT));
    assert!(test(crate::core::ops::OP_LE));
    assert!(!test(crate::core::ops::OP_GT));
    assert!(!test(crate::core::ops::OP_GE));
    assert!(value::truthy(crate::core::ops::binop(
        crate::core::ops::OP_GT,
        b,
        a
    )));
    assert!(value::truthy(crate::core::ops::binop(
        crate::core::ops::OP_GE,
        b,
        a
    )));
    // Equal keys: `a > a` is false, `a >= a` and `a <= a` are true.
    assert!(!value::truthy(crate::core::ops::binop(
        crate::core::ops::OP_GT,
        a,
        a
    )));
    assert!(value::truthy(crate::core::ops::binop(
        crate::core::ops::OP_GE,
        a,
        a
    )));
    assert!(value::truthy(crate::core::ops::binop(
        crate::core::ops::OP_LE,
        a,
        a
    )));
    assert!(!value::truthy(crate::core::ops::binop(
        crate::core::ops::OP_LT,
        b,
        a
    )));
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
}

#[test]
fn total_ordering_keeps_defined_operations_and_validates() {
    exc::init();
    let less = ordering_operation("test_less");
    let greater = ordering_operation("test_greater");
    let class = value::class_new_full(
        "Both".to_string(),
        NONE,
        vec![
            ("__lt__".to_string(), less, MethodKind::Normal),
            ("__gt__".to_string(), greater, MethodKind::Normal),
        ],
        Vec::new(),
    );
    assert_eq!(total_ordering(class), class);
    // The user's `__gt__` wins over the conversion from `__lt__`.
    match value::class_lookup(class, "__gt__") {
        Some(ClassEntry::Method(_, function)) => assert_eq!(function, greater),
        _ => panic!("__gt__ was replaced"),
    }
    for name in ["__le__", "__ge__"] {
        assert!(value::class_lookup(class, name).is_some(), "{name}");
    }
    assert!(!exc::pending());

    // No ordering operation at all is CPython's ValueError.
    exc::init();
    let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
    total_ordering(plain);
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value())
            .contains("must define at least one ordering operation"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();

    // A non-class argument is reported instead of half-patching it.
    total_ordering(int(1));
    assert!(exc::pending());
    assert!(
        value::to_string(exc::pending_value()).contains("must be a class"),
        "{}",
        value::to_string(exc::pending_value())
    );
    exc::clear();
}

#[test]
fn reduce_cases_and_errors() {
    exc::init();
    let add = get("operator", "add");
    let values = value::list_new(vec![int(1), int(2), int(3), int(4)]);
    assert_eq!(as_int(call_value(reduce_fn(), &[add, values])), 10);

    let empty = value::list_new(Vec::new());
    assert_eq!(call_value(reduce_fn(), &[add, empty]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "reduce() of empty iterable with no initial value"
    );

    exc::init();
    assert_eq!(as_int(call_value(reduce_fn(), &[add, empty, int(10)])), 10);
    exc::init();
    let values = value::list_new(vec![int(1), int(2)]);
    assert_eq!(as_int(call_value(reduce_fn(), &[add, values, int(10)])), 13);

    exc::init();
    assert_eq!(
        call_value(reduce_fn(), &[int(1), value::list_new(Vec::new())]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "reduce() arg 1 must be a function");
}

fn reduce_fn() -> i64 {
    get("functools", "reduce")
}

#[test]
fn functools_cached_property_is_a_descriptor_class() {
    // The registry caches one class value for the whole process, so pin
    // the heap generation while the identity assertions run.
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let class = get("functools", "cached_property");
    assert_eq!(
        value::as_class(class).map(|state| state.name.as_str()),
        Some("cached_property")
    );

    // The module-call entry and the class value build the same descriptor.
    let getter = value::identity_function_new("computed");
    let descriptor = test_call("functools", "cached_property", &[getter]);
    assert_eq!(value::instance_class_value(descriptor), Some(class));
    assert_eq!(value::instance_attr(descriptor, "func"), Some(getter));
    assert_eq!(
        value::instance_attr(descriptor, "attrname").and_then(value::as_str),
        None,
        "the attribute name is learned on first access"
    );
    let via_class = call_value(class, &[getter]);
    assert_eq!(value::instance_class_value(via_class), Some(class));
    let via_keyword = call_kw("functools", "cached_property", &[], &[("func", getter)]);
    assert_eq!(value::instance_attr(via_keyword, "func"), Some(getter));
    assert!(!exc::pending());

    // The descriptor caches in the instance namespace: the getter returns
    // the instance itself, so the cached value is recognisable.
    let holder = value::class_new_full(
        "Holder".to_string(),
        NONE,
        Vec::new(),
        vec![("computed".to_string(), descriptor)],
    );
    let instance = value::instance_new(holder);
    assert_eq!(attribute(holder, "computed"), descriptor);
    assert_eq!(attribute(instance, "computed"), instance);
    assert_eq!(value::instance_attr(instance, "computed"), Some(instance));
    assert_eq!(
        value::instance_attr(descriptor, "attrname").and_then(value::as_str),
        Some("computed")
    );
    assert!(!exc::pending());
}

/// Stand-in for a generated wrapper taking two positional parameters.
extern "C" fn pair_probe(argv: *const i64) -> i64 {
    // SAFETY: the runtime only enters a wrapper after checking its arity.
    let (left, right) = unsafe { (*argv, *argv.add(1)) };
    value::tuple_new(vec![left, right])
}

#[test]
fn functools_partial_accepts_keywords_through_the_kw_abi() {
    exc::init();
    let target = value::function_new(pair_probe as *const () as usize, 2, "pair".to_string());
    value::function_set_params(target, vec!["left".to_string(), "right".to_string()]);
    let name = string("right");
    let bound = int(9);
    let keywords = [name, bound];
    let partial = module_call_kw(
        b"functools".as_ptr(),
        9,
        b"partial".as_ptr(),
        7,
        1,
        &target,
        1,
        keywords.as_ptr(),
    );
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    let left = int(1);
    let result = crate::builtins::call(partial, 1, &left);
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    assert_eq!(value::to_string(result), "(1, 9)");

    // `func` may be passed by name: the keyword takes the positional slot,
    // while `right` stays a forwarded keyword.
    let func_name = string("func");
    let right_name = string("right");
    let bound = int(4);
    let named = [func_name, target, right_name, bound];
    let partial = module_call_kw(
        b"functools".as_ptr(),
        9,
        b"partial".as_ptr(),
        7,
        0,
        std::ptr::null(),
        2,
        named.as_ptr(),
    );
    assert!(
        !exc::pending(),
        "{}",
        value::to_string(exc::pending_value())
    );
    let result = crate::builtins::call(partial, 1, &left);
    assert_eq!(value::to_string(result), "(1, 4)");

    // A spec without dynamic keywords rejects the call outright.
    let value_name = string("x");
    let rejected = [value_name, int(1)];
    let result = module_call_kw(
        b"math".as_ptr(),
        4,
        b"sqrt".as_ptr(),
        4,
        0,
        std::ptr::null(),
        1,
        rejected.as_ptr(),
    );
    assert_eq!(result, NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        value::to_string(exc::pending_value()),
        "math.sqrt() does not accept keyword arguments"
    );
    exc::init();
}
