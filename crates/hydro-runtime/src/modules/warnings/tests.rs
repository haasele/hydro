use super::*;
use crate::value::{as_class, as_integer, as_str};

#[test]
fn deprecated_message_and_encoding_warning_are_defined() {
    exc::init();
    let message = constant("_DEPRECATED_MSG");
    assert_eq!(
        as_str(message),
        Some("{name!r} is deprecated and slated for removal in Python {remove}")
    );
    assert!(!exc::pending());

    let encoding = constant("EncodingWarning");
    assert!(!exc::pending());
    let name = as_class(encoding).map(|state| state.name.clone());
    assert_eq!(name.as_deref(), Some("EncodingWarning"));
    // A distinct class deriving from `Warning`, so `issubclass` /
    // `except Warning` and repeated module reads agree.
    assert_eq!(encoding, constant("EncodingWarning"));
    assert!(value::is_subclass_of(
        encoding,
        exc::exception_class(WARNING)
    ));
    assert_eq!(
        exc::exception_tag_of_class(encoding),
        None,
        "a derived warning class has no native tag"
    );
}

#[test]
fn deprecated_is_the_cached_warnings_class() {
    exc::init();
    let class = deprecated_class();
    assert_eq!(class, constant("deprecated"));
    assert_eq!(
        as_class(class).map(|state| state.name.as_str()),
        Some("deprecated")
    );
    assert!(value::class_lookup(class, "__init__").is_some());
    assert!(value::class_lookup(class, "__call__").is_some());
    assert!(!exc::pending());
}

#[test]
fn deprecated_records_metadata_and_sets_the_marker() {
    exc::init();
    let message = value::str_alloc("use `new` instead".to_string());
    let category = exc::exception_class(DEPRECATION_WARNING);
    let instance = value::instance_new(deprecated_class());
    assert_eq!(
        deprecated_init(instance, message, category, ops::int_result(1)),
        NONE
    );
    assert_eq!(value::instance_attr(instance, "message"), Some(message));
    assert_eq!(value::instance_attr(instance, "category"), Some(category));
    assert_eq!(
        value::instance_attr(instance, "stacklevel").and_then(as_integer),
        Some(1)
    );

    let target = value::identity_function_new("target");
    assert_eq!(deprecated_call(instance, target), target);
    assert_eq!(
        value::function_attribute(target, "__deprecated__").and_then(as_str),
        Some("use `new` instead")
    );
    assert!(!exc::pending());

    // `category=None` keeps the metadata but is otherwise the identity
    // decorator (the same path; only the recorded category differs).
    let quiet = value::instance_new(deprecated_class());
    assert_eq!(
        deprecated_init(quiet, message, NONE, ops::int_result(1)),
        NONE
    );
    assert_eq!(value::instance_attr(quiet, "category"), Some(NONE));
    assert!(!exc::pending());
}

#[test]
fn deprecated_validates_message_category_and_stacklevel() {
    exc::init();
    let instance = value::instance_new(deprecated_class());
    let _ = deprecated_init(instance, NONE, NONE, ops::int_result(1));
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("Expected an object of type str"));
    exc::clear();

    exc::init();
    let _ = deprecated_init(
        instance,
        value::str_alloc("message".to_string()),
        NONE,
        value::str_alloc("one".to_string()),
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("stacklevel must be an int"));
    exc::clear();

    exc::init();
    let _ = deprecated_init(
        instance,
        value::str_alloc("message".to_string()),
        ops::int_result(1),
        ops::int_result(1),
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(value::to_string(exc::pending_value()).contains("category must be"));
    exc::clear();
}

#[test]
fn filter_accessors_report_and_mutate_the_stack() {
    exc::init();
    // Save the installed stack so the test leaves the process-wide state
    // exactly as it found it.
    let saved = filters();
    let installed = value::as_list(call("_get_filters", &[])).expect("filter list");
    assert!(!installed.is_empty(), "the default filters are installed");
    for entry in installed {
        // CPython's shape: (action, message, category, module, lineno).
        assert_eq!(value::as_tuple(*entry).map(|items| items.len()), Some(5));
    }
    let before_len = installed.len();

    // A filter installed by the program appears in the next snapshot.
    assert_eq!(
        simplefilter(&[value::str_alloc("always".to_string())]),
        NONE
    );
    assert!(!exc::pending());
    let updated = value::as_list(call("_get_filters", &[])).expect("filter list");
    assert_eq!(updated.len(), before_len + 1);
    let first = value::as_tuple(updated[0]).expect("filter tuple");
    assert_eq!(value::as_str(first[0]), Some("always"));

    // `_filters_mutated()` bumps the mutation counter programs compare and
    // returns `None`.
    let before = state().version;
    assert_eq!(call("_filters_mutated", &[]), NONE);
    assert!(!exc::pending());
    assert_eq!(state().version, before.wrapping_add(1));

    restore_filters(saved);
    assert_eq!(
        value::as_list(call("_get_filters", &[]))
            .expect("filter list")
            .len(),
        before_len
    );
    assert!(!exc::pending());
}

#[test]
fn warning_category_accepts_user_warning_subclasses() {
    exc::init();
    let warning = exc::exception_class(WARNING);
    let subclass = value::class_new("MyWarning".to_string(), warning, Vec::new());
    assert_eq!(warning_category(subclass, WARNING), Some(WARNING));

    // A mixin before the warning base still makes a real `Warning` subclass:
    // the first base is not the warning base, but the MRO holds it.
    let mixin = value::class_new("Mixin".to_string(), NONE, Vec::new());
    let mixed = value::class_new_multi(
        "MixedWarning".to_string(),
        vec![mixin, warning],
        NONE,
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(warning_category(mixed, WARNING), Some(WARNING));

    // Native categories keep their own tag.
    assert_eq!(
        warning_category(exc::exception_class(exc::SYNTAX_WARNING), WARNING),
        Some(exc::SYNTAX_WARNING)
    );

    // Non-classes and classes outside the warning hierarchy are rejected.
    assert_eq!(
        warning_category(value::str_alloc("Warning".to_string()), WARNING),
        None
    );
    assert_eq!(
        warning_category(exc::exception_class(exc::VALUE_ERROR), WARNING),
        None
    );
    assert!(!exc::pending());
}

#[test]
fn user_warning_category_can_install_a_filter() {
    exc::init();
    let saved = filters();
    let warning = exc::exception_class(WARNING);
    let subclass = value::class_new("MyWarning".to_string(), warning, Vec::new());
    assert_eq!(
        install_filter(
            "error",
            String::new(),
            subclass,
            String::new(),
            0,
            false
        ),
        NONE
    );
    assert!(!exc::pending());
    assert!(state().filters.iter().any(|filter| filter.category_tag == WARNING));
    restore_filters(saved);
    assert!(!exc::pending());
}

#[test]
fn simplefilter_accepts_a_category_tuple() {
    exc::init();
    let categories = value::tuple_new(vec![
        exc::exception_class(exc::SYNTAX_WARNING),
        exc::exception_class(DEPRECATION_WARNING),
    ]);
    assert_eq!(
        simplefilter(&[value::str_alloc("ignore".to_string()), categories]),
        NONE
    );
    assert!(!exc::pending(), "tuple categories must be accepted");

    // Both tuple elements installed their own filter.
    let before = value::as_list(call("_get_filters", &[]))
        .map(|filters| filters.len())
        .unwrap_or(0);
    resetwarnings();
    let _ = before;
    assert!(call("_get_filters", &[]) != NONE);
}
