#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::value::{as_class, as_dict, as_tuple, TRUE};

fn text(s: &str) -> i64 {
    value::str_alloc(s.to_string())
}

fn pending_message() -> String {
    value::to_string(exc::pending_value())
}

#[test]
fn type_checking_is_false() {
    exc::init();
    assert_eq!(constant("TYPE_CHECKING"), FALSE);
    assert_ne!(constant("TYPE_CHECKING"), TRUE);
    assert!(!exc::pending());
}

#[test]
fn generic_aliases_are_subscriptable_classes() {
    exc::init();
    for name in CLASSES {
        if matches!(*name, "ForwardRef" | "TypedDict") {
            continue;
        }
        let class =
            as_class(constant(name)).unwrap_or_else(|| panic!("{name} must be a class value"));
        assert_eq!(class.name, *name);
        assert!(!exc::pending());
    }
}

#[test]
fn class_placeholders_are_native_classes() {
    exc::init();
    for name in CLASSES {
        if matches!(*name, "ForwardRef" | "TypedDict") {
            continue;
        }
        let class =
            as_class(constant(name)).unwrap_or_else(|| panic!("{name} must be a class value"));
        assert_eq!(class.name, *name);
        assert_eq!(class.base, NONE);
        assert!(class.methods.is_empty());
    }
    assert!(!exc::pending());
}

#[test]
fn subscripted_aliases_report_a_typing_name() {
    exc::init();
    // CPython synthesizes `__name__`/`__qualname__` from the typing spelling
    // (`_name`); `typing.Tuple[int].__name__` is `Tuple`, not `tuple`.
    let index = value::class_new("int".to_string(), NONE, Vec::new());
    let built = crate::core::container::subscript(constant("Tuple"), index);
    assert!(!exc::pending(), "{:?}", pending_message());
    let name = crate::core::methods::getattr(built, b"__name__".as_ptr(), 8);
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::as_str(name), Some("Tuple"));
    let qualname = crate::core::methods::getattr(built, b"__qualname__".as_ptr(), 12);
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::as_str(qualname), Some("Tuple"));
    // A builtin subscription has no typing spelling, so the origin's name is
    // the fallback (`list[int].__name__` is `list`).
    let list_origin = value::builtin_function_new(hydro_ir::Builtin::List);
    let builtin_alias = crate::core::container::subscript(list_origin, index);
    assert!(!exc::pending(), "{:?}", pending_message());
    let origin_name = crate::core::methods::getattr(builtin_alias, b"__name__".as_ptr(), 8);
    assert_eq!(value::as_str(origin_name), Some("list"));
    exc::init();
}

#[test]
fn generic_aliases_and_classes_are_subscriptable() {
    exc::init();
    // A real type argument: `typing.Tuple["int"]` type-checks the string
    // into a `ForwardRef`, so the spelling assertion needs a class value
    // named `int`.
    let index = value::class_new("int".to_string(), NONE, Vec::new());
    let alias = constant("Tuple");
    // `typing.Tuple[int]` is a named generic alias; a plain class stays
    // the tolerant fallback it always was.
    let built = crate::core::container::subscript(alias, index);
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::repr(built), "typing.Tuple[int]");
    // `get_origin(typing.Tuple[int]) is tuple`. A builtin spelling is a
    // fresh function value per reference, so compare the builtin body
    // rather than the handle.
    let origin = call("get_origin", &[built]);
    assert!(
        value::as_function(origin).is_some_and(|function| matches!(
            &function.body,
            value::FunctionBody::Builtin(Builtin::Tuple)
        )),
        "get_origin(typing.Tuple[int]) must be tuple, got {}",
        value::repr(origin)
    );
    assert_eq!(
        as_tuple(call("get_args", &[built])).map(|items| items.to_vec()),
        Some(vec![index])
    );
    // A plain class with no `__class_getitem__` and no type parameters is not
    // subscriptable, exactly like CPython's `type.__getitem__`.
    let class = value::class_new("Plain".to_string(), NONE, Vec::new());
    crate::core::container::subscript(class, index);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    assert_eq!(pending_message(), "type 'Plain' is not subscriptable");
    exc::clear();
}

#[test]
fn literal_aliases_carry_their_values() {
    exc::init();
    let literal = constant("Literal");
    assert_eq!(
        constant("Literal"),
        literal,
        "placeholder identity is stable (`typing.Literal is typing.Literal`)"
    );
    let alias = crate::core::container::subscript(
        literal,
        value::tuple_new(vec![text("a"), text("b")]),
    );
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::repr(alias), "typing.Literal['a', 'b']");
    assert_eq!(call("get_origin", &[alias]), literal);
    let args = as_tuple(call("get_args", &[alias])).expect("args").to_vec();
    let rendered: Vec<&str> = args
        .iter()
        .filter_map(|item| value::as_str(*item))
        .collect();
    assert_eq!(rendered, vec!["a", "b"]);

    // Exact `(value, type)` duplicates collapse; a different runtime type
    // is a different literal (`Literal[1, True]` keeps both).
    let one = value::encode_int(1).expect("representable int");
    let duplicated = crate::core::container::subscript(
        literal,
        value::tuple_new(vec![text("a"), text("a"), one, TRUE]),
    );
    let args = as_tuple(call("get_args", &[duplicated]))
        .expect("args")
        .to_vec();
    assert_eq!(args.len(), 3, "one `a`, the int 1 and True");
    assert_eq!(value::as_str(args[0]), Some("a"));
    assert_eq!(args[1], one);
    assert_eq!(args[2], TRUE);
    assert_eq!(value::repr(duplicated), "typing.Literal['a', 1, True]");

    // Nested `Literal` arguments are spliced into the outer alias.
    let nested = crate::core::container::subscript(literal, alias);
    let args = as_tuple(call("get_args", &[nested]))
        .expect("args")
        .to_vec();
    assert_eq!(args.len(), 2);
    assert_eq!(value::repr(nested), "typing.Literal['a', 'b']");
    assert!(!exc::pending());
}

#[test]
fn union_aliases_flatten_and_report_cpython_metadata() {
    exc::init();
    let union = constant("Union");
    let int_class = value::class_new("int".to_string(), NONE, Vec::new());
    let str_class = value::class_new("str".to_string(), NONE, Vec::new());
    let combined =
        crate::core::container::subscript(union, value::tuple_new(vec![int_class, str_class]));
    assert!(!exc::pending(), "{:?}", pending_message());
    // CPython 3.14 unifies `typing.Union` with `types.UnionType`, so the
    // result is a native `int | str` union.
    assert_eq!(value::repr(combined), "int | str");
    assert_eq!(call("get_origin", &[combined]), union);
    let args = as_tuple(call("get_args", &[combined]))
        .expect("args")
        .to_vec();
    assert_eq!(args, vec![int_class, str_class]);

    // Nested unions flatten, duplicates collapse, and a one-member union
    // decays to that member.
    let nested =
        crate::core::container::subscript(union, value::tuple_new(vec![combined, str_class]));
    assert_eq!(
        as_tuple(call("get_args", &[nested])).map(|items| items.len()),
        Some(2)
    );
    // A one-member union decays to that member.
    let single = crate::core::container::subscript(union, int_class);
    assert_eq!(single, int_class);

    // `Optional[T]` is `Union[T, None]`; `get_args` reports `NoneType`
    // while the repr keeps CPython's `None` spelling.
    let optional = crate::core::container::subscript(constant("Optional"), int_class);
    assert_eq!(value::repr(optional), "int | None");
    assert_eq!(call("get_origin", &[optional]), union);
    let optional_args = as_tuple(call("get_args", &[optional]))
        .expect("args")
        .to_vec();
    assert_eq!(optional_args, vec![int_class, value::type_class(NONE)]);

    // A PEP 604 union reports the same origin and `NoneType` argument.
    let native = crate::modules::types::union_binary_or(int_class, NONE).expect("union");
    assert_eq!(call("get_origin", &[native]), union);
    let native_args = as_tuple(call("get_args", &[native]))
        .expect("args")
        .to_vec();
    assert_eq!(native_args, vec![int_class, value::type_class(NONE)]);

    // `Union[T, int]` keeps the type parameter visible through
    // `get_args` and `__parameters__`, which pydantic's generic handling
    // substitutes against.
    let typevar = call("TypeVar", &[text("T")]);
    let parameterized =
        crate::core::container::subscript(union, value::tuple_new(vec![typevar, int_class]));
    assert_eq!(
        as_tuple(call("get_args", &[parameterized])).map(|items| items.to_vec()),
        Some(vec![typevar, int_class])
    );
    assert_eq!(
        as_tuple(
            value::instance_attr(parameterized, "__parameters__").expect("__parameters__")
        )
        .map(|items| items.to_vec()),
        Some(vec![typevar])
    );

    // An empty subscription is rejected, and a user class named like the
    // placeholder is not treated as the special form: it is an ordinary
    // class, so subscripting it reports CPython's TypeError.
    crate::core::container::subscript(union, value::tuple_new(Vec::new()));
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    let user_union = value::class_new("Union".to_string(), NONE, Vec::new());
    assert_eq!(
        crate::core::container::subscript(user_union, int_class),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
    assert!(!exc::pending());
}

#[test]
fn annotated_aliases_expose_origin_metadata_and_args() {
    exc::init();
    let annotated_class = constant("Annotated");
    let int_class = value::class_new("int".to_string(), NONE, Vec::new());
    let alias = crate::core::container::subscript(
        annotated_class,
        value::tuple_new(vec![int_class, text("meta")]),
    );
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::repr(alias), "typing.Annotated[int, 'meta']");
    assert_eq!(call("get_origin", &[alias]), annotated_class);
    assert_eq!(value::instance_attr(alias, "__origin__"), Some(int_class));
    assert_eq!(
        as_tuple(value::instance_attr(alias, "__args__").expect("__args__"))
            .map(|items| items.to_vec()),
        Some(vec![int_class])
    );
    let metadata = as_tuple(value::instance_attr(alias, "__metadata__").expect("__metadata__"))
        .expect("metadata");
    assert_eq!(metadata.len(), 1);
    assert_eq!(value::as_str(metadata[0]), Some("meta"));
    // `get_args` prepends the annotated type, like CPython.
    let args = as_tuple(call("get_args", &[alias])).expect("args").to_vec();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0], int_class);
    assert_eq!(value::as_str(args[1]), Some("meta"));

    // Nested annotations flatten their metadata.
    let nested = crate::core::container::subscript(
        annotated_class,
        value::tuple_new(vec![alias, text("outer")]),
    );
    assert_eq!(call("get_origin", &[nested]), annotated_class);
    assert_eq!(value::instance_attr(nested, "__origin__"), Some(int_class));
    let metadata =
        as_tuple(value::instance_attr(nested, "__metadata__").expect("__metadata__"))
            .expect("metadata");
    assert_eq!(metadata.len(), 2);
    assert_eq!(value::as_str(metadata[0]), Some("meta"));
    assert_eq!(value::as_str(metadata[1]), Some("outer"));

    // A single argument is rejected.
    crate::core::container::subscript(annotated_class, int_class);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(pending_message().contains("at least two arguments"));
    exc::clear();
    assert!(!exc::pending());
}

#[test]
fn typevars_have_no_args_like_cpython() {
    exc::init();
    let typevar = call("TypeVar", &[text("T")]);
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(
        as_tuple(call("get_args", &[typevar])).map(|items| items.len()),
        Some(0)
    );
    assert_eq!(value::instance_attr(typevar, "__args__"), None);
    assert_eq!(call("get_origin", &[typevar]), NONE);
}

#[test]
fn builtin_classes_subscribe_into_generic_aliases() {
    exc::init();
    let tuple_type = value::builtin_function_new(Builtin::Tuple);
    let list_type = value::builtin_function_new(Builtin::List);
    let dict_type = value::builtin_function_new(Builtin::Dict);
    let type_type = value::builtin_function_new(Builtin::Type);
    let int_type = value::builtin_function_new(Builtin::Int);
    let str_type = value::builtin_function_new(Builtin::Str);

    // `tuple[int, ...]`: the multi-operand index arrives as a tuple, and
    // Hydro's `...` literal is `None`.
    let variadic =
        crate::core::container::subscript(tuple_type, value::tuple_new(vec![int_type, NONE]));
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::repr(variadic), "tuple[int, ...]");
    // `print(alias)` and interpolation go through `str`.
    assert_eq!(value::to_string(variadic), "tuple[int, ...]");
    assert_eq!(
        value::instance_attr(variadic, "__origin__"),
        Some(tuple_type)
    );
    let expected_args = value::instance_attr(variadic, "__args__").expect("__args__");
    assert_eq!(
        as_tuple(expected_args).map(|items| items.to_vec()),
        Some(vec![int_type, NONE])
    );
    // `typing.get_origin`/`get_args` read the same attributes back.
    assert_eq!(call("get_origin", &[variadic]), tuple_type);
    assert_eq!(call("get_args", &[variadic]), expected_args);

    // `list[str]`: a single operand becomes a one-element argument tuple.
    let listed = crate::core::container::subscript(list_type, str_type);
    assert_eq!(value::repr(listed), "list[str]");
    assert_eq!(
        value::instance_attr(listed, "__args__")
            .and_then(as_tuple)
            .map(|items| items.to_vec()),
        Some(vec![str_type])
    );

    // `dict[str, int]`.
    let mapped = crate::core::container::subscript(
        dict_type,
        value::tuple_new(vec![str_type, int_type]),
    );
    assert_eq!(value::repr(mapped), "dict[str, int]");

    // `type[int]`.
    let typed = crate::core::container::subscript(type_type, int_type);
    assert_eq!(value::repr(typed), "type[int]");
    assert_eq!(call("get_origin", &[typed]), type_type);

    // An alias nests as an argument of another alias.
    let nested = crate::core::container::subscript(list_type, variadic);
    assert_eq!(value::repr(nested), "list[tuple[int, ...]]");
    let deep =
        crate::core::container::subscript(dict_type, value::tuple_new(vec![str_type, nested]));
    assert_eq!(value::repr(deep), "dict[str, list[tuple[int, ...]]]");
    assert!(!exc::pending());
}

#[test]
fn generic_class_subscript_builds_an_alias_over_the_class() {
    exc::init();
    // `class Box[T]: ...` publishes the runtime parameter tuple as
    // `__type_params__`; the frontend's static and dynamic class paths both
    // store it as a class attribute.
    let parameter = call("TypeVar", &[text("T")]);
    assert!(!exc::pending());
    let class = value::class_new_full(
        "Box".to_string(),
        NONE,
        Vec::new(),
        vec![(
            "__type_params__".to_string(),
            value::tuple_new(vec![parameter]),
        )],
    );
    let int_class = value::class_new("int".to_string(), NONE, Vec::new());

    // `Box[int]` is a `_GenericAlias` carrying origin, arguments and the
    // parameters derived from those arguments.
    let alias = crate::core::container::subscript(class, int_class);
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(
        value::instance_class_value(alias),
        Some(cached_class("_GenericAlias"))
    );
    assert_eq!(value::instance_attr(alias, "__origin__"), Some(class));
    assert_eq!(
        value::instance_attr(alias, "__args__")
            .and_then(as_tuple)
            .map(|items| items.to_vec()),
        Some(vec![int_class])
    );
    assert_eq!(
        value::instance_attr(alias, "__parameters__")
            .and_then(as_tuple)
            .map(|items| items.len()),
        Some(0),
        "`Box[int]` binds its parameter"
    );
    assert_eq!(value::repr(alias), "Box[int]");
    assert_eq!(call("get_origin", &[alias]), class);
    let stored_args = value::instance_attr(alias, "__args__").expect("__args__");
    assert_eq!(call("get_args", &[alias]), stored_args);

    // Specializing with a type parameter keeps it as a parameter.
    let specialized = crate::core::container::subscript(class, parameter);
    assert_eq!(
        value::instance_attr(specialized, "__parameters__")
            .and_then(as_tuple)
            .map(|items| items.to_vec()),
        Some(vec![parameter])
    );
    assert_eq!(value::repr(specialized), "Box[~T]");

    // A subclass inherits the parameters, like CPython's inherited
    // `__class_getitem__`.
    let subclass = value::class_new("Derived".to_string(), class, Vec::new());
    let inherited = crate::core::container::subscript(subclass, int_class);
    assert_eq!(
        value::instance_attr(inherited, "__origin__"),
        Some(subclass)
    );

    // `class Child(Box[int])`: class creation specializes the base to its
    // origin instead of rejecting the alias.
    let child = value::class_new("Child".to_string(), alias, Vec::new());
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::class_display_name(child), Some("Child"));
    let base = as_class(child).map(|state| state.base).unwrap_or(NONE);
    assert_eq!(value::class_display_name(base), Some("Box"));

    // A class without `__type_params__` and without a subscript hook is not
    // subscriptable: the CPython `type.__getitem__` error.
    let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
    crate::core::container::subscript(plain, int_class);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    assert_eq!(pending_message(), "type 'Plain' is not subscriptable");
    exc::clear();
}

#[test]
fn non_generic_builtins_stay_unsubscriptable() {
    exc::init();
    // `print` is a function value at runtime and takes no type parameters.
    let print_type = value::builtin_function_new(Builtin::Print);
    assert_eq!(
        crate::core::container::subscript(print_type, text("int")),
        NONE
    );
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    assert_eq!(pending_message(), "'function' object is not subscriptable");
    exc::clear();
}

#[test]
fn cast_returns_the_value_argument() {
    exc::init();
    let typ = constant("Any");
    let value = text("payload");
    assert_eq!(call("cast", &[typ, value]), value);
    // The type argument is ignored even when it is a nested alias.
    assert_eq!(call("cast", &[NONE, NONE]), NONE);
    assert!(!exc::pending());
}

#[test]
fn assert_never_always_raises_assertion_error() {
    exc::init();
    call("assert_never", &[text("boom")]);
    assert_eq!(exc::pending_tag(), crate::exc::ASSERTION_ERROR as i64);
    assert_eq!(
        pending_message(),
        "Expected code to be unreachable, but got: 'boom'"
    );
    exc::clear();
    assert!(!exc::pending());
}

#[test]
fn assert_never_truncates_the_rendered_argument() {
    exc::init();
    // `repr` adds the surrounding quotes, so a 101-character string is one
    // over the limit and keeps only its first 100 rendered characters.
    let long = text(&"x".repeat(101));
    let rendered = format!("'{long_repr}'", long_repr = "x".repeat(101));
    let limit = ASSERT_NEVER_REPR_MAX_LENGTH as usize;
    let expected = format!(
        "Expected code to be unreachable, but got: {}...",
        &rendered[..limit]
    );
    call("assert_never", &[long]);
    assert_eq!(exc::pending_tag(), crate::exc::ASSERTION_ERROR as i64);
    assert_eq!(pending_message(), expected);

    // Exactly at the limit nothing is truncated.
    exc::clear();
    let short = text(&"y".repeat(limit - 2));
    let short_repr = format!("'{}'", "y".repeat(limit - 2));
    assert_eq!(short_repr.chars().count(), limit);
    call("assert_never", &[short]);
    assert_eq!(
        pending_message(),
        format!("Expected code to be unreachable, but got: {short_repr}")
    );
    exc::clear();
}

#[test]
fn decorators_are_identity_and_typevar_attributes_are_stored() {
    exc::init();
    let function = text("f");
    assert_eq!(call("runtime_checkable", &[function]), function);
    assert_eq!(call("overload", &[function]), function);
    // `NewType` is a real class on 3.10+ (see
    // `newtype_is_a_class_with_cpython_attributes`).
    let newtype = call("NewType", &[text("TaskID"), function]);
    assert_eq!(value::instance_class_value(newtype), Some(newtype_class()));

    let plain = call("TypeVar", &[text("T")]);
    assert!(!exc::pending());
    assert_eq!(value::instance_class_value(plain), Some(typevar_class()));
    assert_eq!(
        value::instance_attr(plain, "__name__").and_then(value::as_str),
        Some("T")
    );
    assert_eq!(
        as_tuple(value::instance_attr(plain, "__constraints__").expect("__constraints__"))
            .expect("tuple")
            .len(),
        0
    );
    assert_eq!(value::instance_attr(plain, "__bound__"), Some(NONE));
    assert_eq!(value::instance_attr(plain, "__covariant__"), Some(FALSE));
    assert_eq!(
        value::instance_attr(plain, "__contravariant__"),
        Some(FALSE)
    );
    assert_eq!(
        value::instance_attr(plain, "__infer_variance__"),
        Some(FALSE)
    );
    assert_eq!(value::instance_attr(plain, "__default__"), Some(NONE));
    assert_eq!(
        value::instance_attr(plain, "__module__").and_then(value::as_str),
        Some("typing")
    );
    assert_eq!(value::as_str(typevar_repr(plain)), Some("~T"));

    // CPython allocates a fresh type variable per call.
    let again = call("TypeVar", &[text("T")]);
    assert_ne!(again, plain);
    assert!(!exc::pending());

    // Positional arguments after the name are constraints.
    let constrained = call("TypeVar", &[text("K"), text("int"), text("str")]);
    assert!(!exc::pending());
    let constraints = as_tuple(
        value::instance_attr(constrained, "__constraints__").expect("__constraints__"),
    )
    .expect("tuple");
    assert_eq!(constraints.len(), 2);
    assert_eq!(value::as_str(constraints[0]), Some("int"));
    assert_eq!(value::as_str(constraints[1]), Some("str"));

    // Keyword-only flags are stored as given.
    let parameter = call_kw(
        "TypeVar",
        &[text("V")],
        &[
            ("bound".to_string(), text("int")),
            ("covariant".to_string(), TRUE),
            ("infer_variance".to_string(), TRUE),
            ("default".to_string(), text("str")),
            ("module".to_string(), text("app")),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(parameter, "__bound__").and_then(value::as_str),
        Some("int")
    );
    assert_eq!(value::instance_attr(parameter, "__covariant__"), Some(TRUE));
    assert_eq!(
        value::instance_attr(parameter, "__contravariant__"),
        Some(FALSE)
    );
    assert_eq!(
        value::instance_attr(parameter, "__infer_variance__"),
        Some(TRUE)
    );
    assert_eq!(
        value::instance_attr(parameter, "__default__").and_then(value::as_str),
        Some("str")
    );
    assert_eq!(
        value::instance_attr(parameter, "__module__").and_then(value::as_str),
        Some("app")
    );

    // `name` may be keyword-passed by the module binder.
    let named = call_kw("TypeVar", &[], &[("name".to_string(), text("N"))]);
    assert!(!exc::pending());
    assert_eq!(
        value::instance_attr(named, "__name__").and_then(value::as_str),
        Some("N")
    );
}

#[test]
fn no_type_check_stamps_functions_and_classes() {
    exc::init();
    // `@typing.no_type_check` on a function: identity result, stamped.
    let function = value::identity_function_new("f");
    let function_roots = heap::root_values(&[function]);
    assert_eq!(call("no_type_check", &[function]), function);
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(
        value::function_attribute(function, "__no_type_check__"),
        Some(TRUE)
    );
    // Keyword form (CPython's parameter is named `arg`).
    let other = value::identity_function_new("g");
    let other_roots = heap::root_values(&[other]);
    assert_eq!(
        call_kw("no_type_check", &[], &[("arg".to_string(), other)]),
        other
    );
    assert_eq!(
        value::function_attribute(other, "__no_type_check__"),
        Some(TRUE)
    );

    // The module attribute and the `_typing` alias expose the decorator,
    // and the spec backs its call dispatch (a native function value).
    for module in ["typing", "_typing"] {
        let exported = crate::modules::module_get_by_name(module, "no_type_check");
        assert!(!exc::pending(), "{}", pending_message());
        assert!(value::as_function(exported).is_some());
        assert_eq!(value::function_name(exported), "no_type_check");
    }
    let exported = crate::modules::module_get_by_name("typing", "no_type_check");
    let target = value::identity_function_new("h");
    let roots = heap::root_values(&[exported, target]);
    let decorated = crate::builtins::call(exported, 1, [target].as_ptr());
    heap::release_roots(roots);
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(decorated, target);
    assert_eq!(
        value::function_attribute(target, "__no_type_check__"),
        Some(TRUE)
    );

    // Native callables reject the attribute assignment, like CPython
    // (its `except TypeError` does not cover `AttributeError`).
    let native = value::native_function_new("typing", "get_type_hints", 0);
    call("no_type_check", &[native]);
    assert_eq!(exc::pending_tag(), crate::exc::ATTRIBUTE_ERROR as i64);
    exc::clear();
    heap::release_roots(other_roots);
    heap::release_roots(function_roots);
}

#[test]
fn no_type_check_stamps_a_class_namespace() {
    exc::init();
    let method = value::identity_function_new("method");
    let nested = value::class_new("Nested".to_string(), NONE, Vec::new());
    let class = value::class_new_full(
        "Model".to_string(),
        NONE,
        vec![("method".to_string(), method, hydro_ir::MethodKind::Normal)],
        vec![("nested".to_string(), nested)],
    );
    let roots = heap::root_values(&[class]);
    assert_eq!(call("no_type_check", &[class]), class);
    assert!(!exc::pending(), "{}", pending_message());
    assert!(matches!(
        value::class_lookup(class, "__no_type_check__"),
        Some(value::ClassEntry::Attr(flag)) if flag == TRUE
    ));
    assert_eq!(
        value::function_attribute(method, "__no_type_check__"),
        Some(TRUE),
        "directly defined methods are stamped"
    );
    assert!(matches!(
        value::class_lookup(nested, "__no_type_check__"),
        Some(value::ClassEntry::Attr(flag)) if flag == TRUE
    ));
    heap::release_roots(roots);
}

#[test]
fn no_type_check_decorator_wraps_and_marks_results() {
    exc::init();
    let identity = value::identity_function_new("decorator");
    let identity_roots = heap::root_values(&[identity]);
    let wrapped = call("no_type_check_decorator", &[identity]);
    assert!(!exc::pending(), "{}", pending_message());
    assert!(value::as_function(wrapped).is_some());
    assert_eq!(value::function_name(wrapped), "wrapped_decorator");

    // The wrapper calls the wrapped decorator, then stamps its result.
    let target = value::identity_function_new("decorated");
    let roots = heap::root_values(&[wrapped, target]);
    let decorated = crate::builtins::call(wrapped, 1, [target].as_ptr());
    heap::release_roots(roots);
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(decorated, target);
    assert_eq!(
        value::function_attribute(target, "__no_type_check__"),
        Some(TRUE)
    );

    // Keyword form, and a missing argument raises (CPython does not
    // validate the callable until the wrapper runs).
    let keyword = call_kw(
        "no_type_check_decorator",
        &[],
        &[("decorator".to_string(), identity)],
    );
    assert!(!exc::pending(), "{}", pending_message());
    assert!(value::as_function(keyword).is_some());
    call("no_type_check_decorator", &[]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    heap::release_roots(identity_roots);
}

#[test]
fn typing_all_lists_the_public_module_surface() {
    exc::init();
    let all = constant("__all__");
    assert!(!exc::pending(), "{}", pending_message());
    let names = value::as_list(all).expect("__all__ must be a list");
    let public: Vec<&str> = names
        .iter()
        .filter_map(|item| value::as_str(*item))
        .collect();
    for expected in ["Any", "NewType", "Union", "no_type_check", "overload"] {
        assert!(public.contains(&expected), "__all__ is missing {expected}");
    }
    assert!(
        public.iter().all(|name| !name.starts_with('_')),
        "__all__ must not list private names"
    );
    // The spec constant makes the module attribute readable, and the
    // `_typing` alias shares it.
    for module in ["typing", "_typing"] {
        let exported = crate::modules::module_get_by_name(module, "__all__");
        assert!(!exc::pending(), "{}", pending_message());
        assert!(value::as_list(exported).is_some());
    }
}

#[test]
fn newtype_is_a_class_with_cpython_attributes() {
    exc::init();
    let class = crate::modules::module_get_by_name("typing", "NewType");
    assert!(!exc::pending(), "{}", pending_message());
    assert!(
        value::as_class(class).is_some(),
        "typing.NewType must be a class value"
    );
    assert_eq!(value::class_display_name(class), Some("NewType"));
    // Module reads share one identity (`typing_extensions.NewType is
    // typing.NewType` on 3.10+).
    assert_eq!(
        crate::modules::module_get_by_name("typing", "NewType"),
        class
    );

    let supertype = value::class_new("int".to_string(), NONE, Vec::new());
    let value_roots = heap::root_values(&[class, supertype]);
    let arguments = [text("UserId"), supertype];
    let argument_roots = heap::root_values(&arguments);
    let newtype = crate::builtins::call(class, 2, arguments.as_ptr());
    heap::release_roots(argument_roots);
    assert!(!exc::pending(), "{}", pending_message());
    let newtype_roots = heap::root_values(&[newtype]);
    assert_eq!(value::instance_class_value(newtype), Some(class));
    assert_eq!(
        value::instance_attr(newtype, "__name__").and_then(value::as_str),
        Some("UserId")
    );
    assert_eq!(
        value::instance_attr(newtype, "__qualname__").and_then(value::as_str),
        Some("UserId")
    );
    assert_eq!(
        value::instance_attr(newtype, "__supertype__"),
        Some(supertype)
    );
    // A unit test has no generated activation, so `__module__` falls back
    // to `__main__` (CPython's `_caller()` default for a missing frame).
    assert_eq!(
        value::instance_attr(newtype, "__module__").and_then(value::as_str),
        Some("__main__")
    );
    assert_eq!(value::repr(newtype), "__main__.UserId");

    // `isinstance(nt, typing.NewType)` — pydantic's `is_newtype`.
    let isinstance_args = [newtype, class];
    let isinstance_roots = heap::root_values(&isinstance_args);
    assert_eq!(
        crate::builtins::call_builtin(Builtin::Isinstance, 2, isinstance_args.as_ptr()),
        TRUE
    );
    heap::release_roots(isinstance_roots);
    assert!(!exc::pending(), "{}", pending_message());

    // The value is callable as CPython's `_idfunc`: the identity, not a
    // `supertype` conversion.
    let argument = value::encode_int(7).expect("representable int");
    let call_args = [argument];
    let call_roots = heap::root_values(&call_args);
    assert_eq!(
        crate::builtins::call(newtype, 1, call_args.as_ptr()),
        argument
    );
    heap::release_roots(call_roots);
    assert!(!exc::pending(), "{}", pending_message());

    // Class construction and the module-call spelling agree, including
    // the dotted-name rule (`__qualname__` keeps the full name).
    let module_call = call("NewType", &[text("pkg.UserId"), supertype]);
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(value::instance_class_value(module_call), Some(class));
    assert_eq!(
        value::instance_attr(module_call, "__name__").and_then(value::as_str),
        Some("UserId")
    );
    assert_eq!(
        value::instance_attr(module_call, "__qualname__").and_then(value::as_str),
        Some("pkg.UserId")
    );
    assert_eq!(
        value::instance_attr(module_call, "__supertype__"),
        Some(supertype)
    );

    // Keyword construction through the module binder.
    let keyword = call_kw(
        "NewType",
        &[],
        &[
            ("name".to_string(), text("Key")),
            ("tp".to_string(), supertype),
        ],
    );
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(
        value::instance_attr(keyword, "__name__").and_then(value::as_str),
        Some("Key")
    );

    // Both arguments are required, and the name must be a string.
    exc::clear();
    call("NewType", &[text("Only")]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    call("NewType", &[value::encode_int(1).expect("int"), supertype]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    heap::release_roots(newtype_roots);
    heap::release_roots(value_roots);
    assert!(!exc::pending());
}

#[test]
fn typevar_validates_name_and_variance() {
    exc::init();
    call("TypeVar", &[value::encode_int(1).unwrap()]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    call("TypeVar", &[]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    // Both variance flags are rejected together.
    call_kw(
        "TypeVar",
        &[text("T")],
        &[
            ("covariant".to_string(), TRUE),
            ("contravariant".to_string(), TRUE),
        ],
    );
    assert_eq!(exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
    exc::clear();
    call_kw("TypeVar", &[text("T")], &[("bogus".to_string(), NONE)]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
    call_kw("TypeVar", &[text("T")], &[("name".to_string(), text("S"))]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn type_alias_type_stores_attributes_and_reprs_as_its_name() {
    exc::init();
    let class = constant("TypeAliasType");
    assert_eq!(
        as_class(class).map(|state| state.name.clone()).as_deref(),
        Some("TypeAliasType")
    );
    // Cached: `isinstance` targets and construction share one identity.
    assert_eq!(constant("TypeAliasType"), class);
    assert!(!exc::pending());

    let value = constant("Tuple");
    let empty = value::tuple_new(Vec::new());
    let alias = call(
        "_type_alias_new",
        &[text("Shape"), value, empty, text("__main__")],
    );
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::instance_class_value(alias), Some(class));
    assert_eq!(
        value::instance_attr(alias, "__name__").and_then(value::as_str),
        Some("Shape")
    );
    assert_eq!(value::instance_attr(alias, "__value__"), Some(value));
    assert_eq!(
        value::instance_attr(alias, "__type_params__")
            .and_then(as_tuple)
            .map(|items| items.len()),
        Some(0)
    );
    assert_eq!(
        value::instance_attr(alias, "__parameters__")
            .and_then(as_tuple)
            .map(|items| items.len()),
        Some(0)
    );
    assert_eq!(
        value::instance_attr(alias, "__module__").and_then(value::as_str),
        Some("__main__")
    );
    assert_eq!(value::repr(alias), "Shape");

    // A non-generic alias rejects subscription like CPython. The lowering
    // tags its aliases for eager-evaluation recovery, so exercise the
    // constructor path here.
    let strict = value::instance_new(class);
    populate_type_alias(strict, text("Shape"), value, empty, text("__main__"));
    assert!(!exc::pending(), "{:?}", pending_message());
    let class_int = value::class_new("int".to_string(), NONE, Vec::new());
    let rejected = crate::core::container::subscript(strict, class_int);
    assert_eq!(rejected, NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "Only generic type aliases are subscriptable"
    );
    exc::clear();
}

#[test]
fn generic_type_alias_is_subscriptable_and_composes_into_unions() {
    exc::init();
    let param = call("TypeVar", &[text("T")]);
    assert!(!exc::pending());
    let params = value::tuple_new(vec![param]);
    let tuple_class = constant("Tuple");
    let alias = call(
        "_type_alias_new",
        &[text("Vector"), tuple_class, params, text("pkg")],
    );
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(
        value::instance_attr(alias, "__type_params__")
            .and_then(as_tuple)
            .map(|items| items.to_vec()),
        Some(vec![param])
    );
    assert_eq!(
        value::instance_attr(alias, "__module__").and_then(value::as_str),
        Some("pkg")
    );

    // `Vector[int]` is a `_GenericAlias` over the alias value.
    let class_int = value::class_new("int".to_string(), NONE, Vec::new());
    let specialized = crate::core::container::subscript(alias, class_int);
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::instance_attr(specialized, "__origin__"), Some(alias));
    assert_eq!(
        value::instance_attr(specialized, "__args__")
            .and_then(as_tuple)
            .map(|items| items.to_vec()),
        Some(vec![class_int])
    );

    // A PEP 695 alias is a union member on either operand side.
    let union = crate::modules::types::union_binary_or(alias, class_int).expect("union");
    assert_eq!(value::repr(union), "Vector | int");
    let union = crate::modules::types::union_binary_or(class_int, alias).expect("union");
    assert_eq!(value::repr(union), "int | Vector");
    assert!(!exc::pending());
}

#[test]
fn type_alias_constructor_validates_name_type_params_and_module() {
    exc::init();
    let class = constant("TypeAliasType");
    let instance = value::instance_new(class);
    let empty = value::tuple_new(Vec::new());
    let bad_name = populate_type_alias(
        instance,
        value::encode_int(1).expect("int"),
        NONE,
        empty,
        NONE,
    );
    assert_eq!(bad_name, NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        pending_message(),
        "typealias() argument 'name' must be str, not int"
    );
    exc::clear();

    let bad_params = populate_type_alias(instance, text("X"), NONE, NONE, NONE);
    assert_eq!(bad_params, NONE);
    assert_eq!(pending_message(), "type_params must be a tuple");
    exc::clear();

    // `_type_alias_new` defaults `__module__` to the entry module.
    let alias = call("_type_alias_new", &[text("X"), NONE, empty, NONE]);
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(
        value::instance_attr(alias, "__module__").and_then(value::as_str),
        Some("__main__")
    );
}

#[test]
fn type_var_tuple_is_iterable_and_yields_unpack() {
    exc::init();
    let tuple_var = call("TypeVarTuple", &[text("Ts")]);
    assert!(!exc::pending());
    let iter = crate::core::iter::iter_of(tuple_var);
    let first = crate::core::iter::next_value(iter, NONE, false);
    assert!(!exc::pending(), "{:?}", pending_message());
    // Iteration yields `Unpack[Ts]`: a `typing._GenericAlias` over the
    // `Unpack` special form. CPython spells the concrete class
    // `_UnpackAlias`; this runtime models every typing alias with
    // `_GenericAlias`, so the origin and arguments are the stable
    // observable facts.
    assert_eq!(
        value::instance_class_value(first),
        Some(cached_class("_GenericAlias"))
    );
    assert_eq!(call("get_origin", &[first]), constant("Unpack"));
    assert_eq!(
        as_tuple(call("get_args", &[first])).map(|items| items.to_vec()),
        Some(vec![tuple_var])
    );
    let end = crate::core::iter::next_value(iter, NONE, true);
    assert!(!exc::pending());
    assert_eq!(end, NONE);
    // `tuple[*Ts]` lowers to `tuple(Ts)`, so the conversion consumes the
    // same iteration protocol and produces the one-element member tuple.
    let converted = crate::core::builtins::tuple_from(tuple_var);
    assert!(!exc::pending(), "{:?}", pending_message());
    let converted_items = as_tuple(converted).expect("tuple");
    assert_eq!(converted_items.len(), 1);
    assert_eq!(
        value::instance_class_value(converted_items[0]),
        Some(cached_class("_GenericAlias"))
    );
    assert_eq!(
        call("get_origin", &[converted_items[0]]),
        constant("Unpack")
    );
    // `ParamSpec` is not iterable, like CPython's.
    let param = call("ParamSpec", &[text("P")]);
    crate::core::iter::iter_of(param);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn introspection_helpers_return_empty_containers() {
    exc::init();
    // A function with no assigned `__annotations__` reports no hints.
    let function = value::identity_function_new("f");
    let hints = call("get_type_hints", &[function]);
    assert_eq!(as_dict(hints).expect("dict").len(), 0);
    let empty = call("get_type_hints", &[]);
    assert_eq!(as_dict(empty).expect("dict").len(), 0);
    let args = call("get_args", &[NONE]);
    assert_eq!(as_tuple(args).expect("tuple").len(), 0);
    assert!(!exc::pending());
}

#[test]
fn unknown_function_raises_attribute_error() {
    exc::init();
    call("missing", &[]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn new_typing_names_are_classes_and_cached_internals_are_stable() {
    exc::init();
    for name in [
        "AsyncContextManager",
        "AsyncGenerator",
        "Awaitable",
        "Coroutine",
        "AsyncIterable",
        "AsyncIterator",
        "OrderedDict",
        "Counter",
        "ChainMap",
        "Text",
        "Annotated",
        "Concatenate",
        "FrozenSet",
        "Self",
        "Required",
        "ReadOnly",
        "NotRequired",
        "Never",
        "LiteralString",
        "Unpack",
        "TypeIs",
        "TypeGuard",
        "TypeForm",
        "TypeAlias",
        "TypeAliasType",
        "Doc",
        "SupportsAbs",
        "SupportsBytes",
        "SupportsComplex",
        "SupportsFloat",
        "SupportsIndex",
        "SupportsInt",
        "SupportsRound",
        "ParamSpecArgs",
        "ParamSpecKwargs",
    ] {
        let class =
            as_class(constant(name)).unwrap_or_else(|| panic!("{name} must be a class value"));
        assert_eq!(class.name, name);
    }
    // `TypedDict` is the functional factory, like CPython; its classes are
    // produced by `_TypedDictMeta` (covered by the TypedDict tests below).
    assert!(value::as_function(constant("TypedDict")).is_some());
    assert!(value::as_class(constant("TypedDict")).is_none());
    for name in [
        "_Final",
        "_NotIterable",
        "_SpecialForm",
        "_SpecialFrom",
        "_BaseGenericAlias",
        "_GenericAlias",
        "_SpecialGenericAlias",
        "_UnionGenericAlias",
        "_UnionGenericAliasMeta",
        "_AnnotatedAlias",
        "_ConcatenateGenericAlias",
        "_ProtocolMeta",
        "_TypedDictMeta",
        "_TypeVarLikeMeta",
    ] {
        let first = constant(name);
        let second = constant(name);
        assert_eq!(first, second, "{name} identity");
        assert_eq!(
            as_class(first)
                .unwrap_or_else(|| panic!("{name} must be a class value"))
                .name,
            name
        );
    }
    assert_eq!(
        value::as_integer(constant("_ASSERT_NEVER_REPR_MAX_LENGTH")),
        Some(100)
    );
    let excluded = constant("EXCLUDED_ATTRIBUTES");
    assert!(value::as_set(excluded)
        .expect("set")
        .iter()
        .any(|item| value::as_str(*item) == Some("__type_params__")));
    assert!(!exc::pending());
}

#[test]
fn paramspec_and_typevartuple_store_their_attributes() {
    exc::init();
    let param = call("ParamSpec", &[text("P")]);
    assert!(!exc::pending());
    assert_eq!(
        value::instance_class_value(param),
        Some(typevar_like_class("ParamSpec"))
    );
    assert_eq!(
        value::instance_attr(param, "__name__").and_then(value::as_str),
        Some("P")
    );
    assert_eq!(
        value::as_str(call("_typevar_like_repr", &[param])),
        Some("~P")
    );

    let tuple_var = call_kw(
        "TypeVarTuple",
        &[text("Ts")],
        &[("default".to_string(), text("unset"))],
    );
    assert_eq!(
        value::instance_attr(tuple_var, "__default__").and_then(value::as_str),
        Some("unset")
    );
    assert_eq!(
        value::instance_attr(tuple_var, "__covariant__"),
        Some(FALSE)
    );

    exc::init();
    call("ParamSpec", &[]);
    assert!(exc::pending());
    exc::clear();
    call_kw("ParamSpec", &[text("P")], &[("bogus".to_string(), NONE)]);
    assert!(exc::pending());
    exc::clear();
}

#[test]
fn typing_internals_helpers_behave() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    // `_tp_cache` is an identity decorator.
    let function = text("f");
    assert_eq!(call("_tp_cache", &[function]), function);
    assert!(value::as_function(call("_tp_cache", &[])).is_some());

    // `_type_check`/`_type_convert` map None and strings like CPython.
    let none_type = call("_type_check", &[NONE, text("msg")]);
    assert_eq!(value::class_display_name(none_type), Some("NoneType"));
    let forward = call_kw(
        "_type_convert",
        &[text("int")],
        &[("module".to_string(), text("mod"))],
    );
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(
        value::instance_class_value(forward).and_then(value::class_display_name),
        Some("ForwardRef")
    );
    assert_eq!(
        value::instance_attr(forward, "__forward_module__").and_then(value::as_str),
        Some("mod")
    );

    // `_type_repr` shortens classes and functions.
    let class = constant("Any");
    assert_eq!(value::as_str(call("_type_repr", &[class])), Some("Any"));

    // `_overload_dummy` refuses to run.
    call("_overload_dummy", &[function]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), crate::exc::NOT_IMPLEMENTED_ERROR as i64);
    exc::clear();
}

#[test]
fn typing_parameter_helpers() {
    exc::init();
    // `get_origin`/`get_args` read alias metadata.
    let class = constant("Any");
    let parameters = value::tuple_new(vec![class]);
    let alias = call("_generic_class_getitem", &[class, parameters]);
    assert_eq!(call("get_origin", &[alias]), class);
    let args = as_tuple(call("get_args", &[alias])).expect("tuple");
    assert_eq!(args.to_vec(), vec![class]);

    // `_is_param_expr` accepts sequences and parameter expressions.
    assert_eq!(
        call("_is_param_expr", &[value::tuple_new(Vec::new())]),
        TRUE
    );
    assert_eq!(call("_is_param_expr", &[NONE]), FALSE);

    // `_deduplicate` keeps the first occurrence of each value.
    let ints = value::tuple_new(vec![
        value::encode_int(1).unwrap(),
        value::encode_int(1).unwrap(),
        value::encode_int(2).unwrap(),
    ]);
    let unique = as_dict(call("_deduplicate", &[ints])).expect("dict");
    assert_eq!(unique.len(), 2);
    assert_eq!(value::as_integer(unique[0].0), Some(1));
    assert_eq!(value::as_integer(unique[1].0), Some(2));

    // `_collect_type_vars` finds ParamSpec/TypeVarTuple members.
    let param = call("ParamSpec", &[text("P")]);
    let collected = as_tuple(call("_collect_type_vars", &[param])).expect("tuple");
    assert_eq!(collected.to_vec(), vec![param]);
    assert_eq!(call("_check_generic", &[class, parameters]), NONE);
    assert!(!exc::pending());
}

/// Looks up a string-keyed entry in a runtime dict.
fn dict_entry(dict: i64, name: &str) -> Option<i64> {
    as_dict(dict)?
        .iter()
        .find_map(|(key, item)| (value::as_str(*key) == Some(name)).then_some(*item))
}

#[test]
fn get_type_hints_reads_stored_annotations_and_supplied_scopes() {
    exc::init();
    let class = constant("Any");
    let function = value::identity_function_new("f");
    let annotated = value::dict_new(vec![(text("x"), class), (text("y"), text("int"))]);
    assert!(value::function_setattr(
        function,
        "__annotations__",
        annotated
    ));

    // Without scope metadata, concrete annotations are reported unchanged
    // and a string annotation stays a string instead of being guessed.
    let hints = call("get_type_hints", &[function]);
    assert!(!exc::pending());
    assert_eq!(dict_entry(hints, "x"), Some(class));
    assert_eq!(dict_entry(hints, "y").and_then(value::as_str), Some("int"));

    // One scope dict is used for both globals and locals, resolving names.
    let scope = value::dict_new(vec![(text("int"), class)]);
    let resolved = call_kw(
        "get_type_hints",
        &[function],
        &[("globalns".to_string(), scope)],
    );
    assert!(!exc::pending());
    assert_eq!(dict_entry(resolved, "y"), Some(class));

    // `include_extras` and `format` are accepted for signature parity.
    let extras = call_kw(
        "get_type_hints",
        &[function],
        &[
            ("globalns".to_string(), scope),
            ("include_extras".to_string(), TRUE),
            ("format".to_string(), NONE),
        ],
    );
    assert!(!exc::pending());
    assert_eq!(dict_entry(extras, "y"), Some(class));

    // A function with no annotations reports an empty mapping.
    let plain = value::identity_function_new("plain");
    let empty = call("get_type_hints", &[plain]);
    assert!(!exc::pending());
    assert_eq!(as_dict(empty).expect("dict").len(), 0);

    // Class annotations are read from the class namespace.
    let class_annotations = value::dict_new(vec![(text("field"), class)]);
    let annotated_class = value::class_new_full(
        "C".to_string(),
        NONE,
        Vec::new(),
        vec![("__annotations__".to_string(), class_annotations)],
    );
    let class_hints = call("get_type_hints", &[annotated_class]);
    assert!(!exc::pending());
    assert_eq!(dict_entry(class_hints, "field"), Some(class));

    // Unsupported objects fail like CPython instead of pretending to have
    // annotations.
    exc::init();
    call("get_type_hints", &[value::encode_int(3).unwrap()]);
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn get_defaults_maps_recorded_parameter_defaults() {
    exc::init();
    let two = value::encode_int(2).unwrap();
    let five = value::encode_int(5).unwrap();
    let function = value::identity_function_new("f");
    value::function_set_signature(
        function,
        vec![
            value::ParamMeta {
                name: "a".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "b".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: Some(two),
            },
            value::ParamMeta {
                name: "c".to_string(),
                kind: hydro_ir::ParamKind::KwOnly,
                default: Some(five),
            },
            value::ParamMeta {
                name: "kw".to_string(),
                kind: hydro_ir::ParamKind::KwArg,
                default: Some(NONE),
            },
        ],
    );
    let defaults = call("_get_defaults", &[function]);
    assert!(!exc::pending());
    let entries = as_dict(defaults).expect("dict");
    assert_eq!(entries.len(), 2);
    assert_eq!(dict_entry(defaults, "b"), Some(two));
    assert_eq!(dict_entry(defaults, "c"), Some(five));
    assert_eq!(dict_entry(defaults, "a"), None);
    // Callables without parameter metadata report an empty mapping.
    let empty = call("_get_defaults", &[text("not a function")]);
    assert!(!exc::pending());
    assert_eq!(as_dict(empty).expect("dict").len(), 0);
}

#[test]
fn concatenate_generic_alias_stores_origin_args_and_keyword_flags() {
    exc::init();
    let class = cached_class("_ConcatenateGenericAlias");
    let origin = constant("Callable");
    let parameter = call("ParamSpec", &[text("P")]);
    let arguments = value::tuple_new(vec![constant("Any"), parameter]);
    let typevar_types = value::tuple_new(vec![constant("Any")]);
    let alias = crate::builtins::call_kw(
        class,
        2,
        [origin, arguments].as_ptr(),
        2,
        [
            text("_typevar_types"),
            typevar_types,
            text("_paramspec_tvars"),
            TRUE,
        ]
        .as_ptr(),
    );
    assert!(!exc::pending());
    assert_eq!(
        value::instance_class_value(alias),
        Some(class),
        "construction uses the cached alias class"
    );
    assert_eq!(value::instance_attr(alias, "__origin__"), Some(origin));
    let stored = as_tuple(value::instance_attr(alias, "__args__").expect("__args__"))
        .expect("args tuple");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1], parameter);
    assert_eq!(
        value::instance_attr(alias, "_typevar_types"),
        Some(typevar_types)
    );
    assert_eq!(value::instance_attr(alias, "_paramspec_tvars"), Some(TRUE));
    // The parameters are the ParamSpec members of the arguments.
    let parameters =
        as_tuple(value::instance_attr(alias, "__parameters__").expect("__parameters__"))
            .expect("parameters tuple");
    assert_eq!(parameters.to_vec(), vec![parameter]);
    // Both `_is_param_expr` spellings recognize the constructed alias.
    assert_eq!(call("_is_param_expr", &[alias]), TRUE);
    assert_eq!(
        call("get_origin", &[alias]),
        origin,
        "get_origin reads the stored origin"
    );

    // Unknown keyword-only metadata is rejected, not ignored.
    exc::init();
    crate::builtins::call_kw(
        class,
        2,
        [origin, arguments].as_ptr(),
        1,
        [text("bogus"), NONE].as_ptr(),
    );
    assert!(exc::pending());
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn module_call_form_builds_the_concatenate_alias() {
    exc::init();
    let origin = constant("Callable");
    let parameter = call("ParamSpec", &[text("P")]);
    let arguments = value::tuple_new(vec![constant("Any"), parameter]);
    let typevar_types = value::tuple_new(vec![constant("Any")]);
    let alias = call_kw(
        "_ConcatenateGenericAlias",
        &[origin, arguments],
        &[
            ("_typevar_types".to_string(), typevar_types),
            ("_paramspec_tvars".to_string(), TRUE),
        ],
    );
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(
        value::instance_class_value(alias),
        Some(cached_class("_ConcatenateGenericAlias"))
    );
    assert_eq!(value::instance_attr(alias, "__origin__"), Some(origin));
    assert_eq!(
        value::instance_attr(alias, "_typevar_types"),
        Some(typevar_types)
    );
    assert_eq!(value::instance_attr(alias, "_paramspec_tvars"), Some(TRUE));

    // The module entry defers to the same class constructor, which rejects
    // an unknown keyword instead of dropping it.
    exc::init();
    let _ = call_kw(
        "_ConcatenateGenericAlias",
        &[origin, arguments],
        &[("bogus".to_string(), NONE)],
    );
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    assert!(pending_message().contains("unexpected keyword argument 'bogus'"));
    exc::clear();
}

#[test]
fn overload_registry_reports_and_clears() {
    exc::init();
    let first = value::native_function_new("pydantic", "validate", 1);
    let second = value::native_function_new("pydantic", "validate", 1);
    // `@overload` returns the callable it registered.
    assert_eq!(call("overload", &[first]), first);
    assert_eq!(call("overload", &[second]), second);
    let listed = call("get_overloads", &[first]);
    assert!(!exc::pending(), "{}", pending_message());
    assert_eq!(
        value::as_list(listed).map(|items| items.to_vec()),
        Some(vec![first, second])
    );

    assert_eq!(call("clear_overloads", &[]), NONE);
    let cleared = call("get_overloads", &[first]);
    assert_eq!(value::as_list(cleared).map(|items| items.len()), Some(0));

    // A non-function argument is a `TypeError`, like `func.__code__`
    // access failing in CPython.
    exc::init();
    let _ = call("get_overloads", &[NONE]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn disjoint_base_is_a_class_marker() {
    exc::init();
    let class = value::class_new("Node".to_string(), NONE, Vec::new());
    assert_eq!(call("disjoint_base", &[class]), class);
    assert!(!exc::pending());
    exc::init();
    let _ = call("disjoint_base", &[NONE]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    exc::clear();
}

#[test]
fn no_default_and_no_extra_items_are_identity_stable_sentinels() {
    exc::init();
    let no_default = constant("NoDefault");
    assert_eq!(no_default, constant("NoDefault"));
    assert_eq!(value::repr(no_default), "typing.NoDefault");
    assert_eq!(
        value::as_class(value::type_class(no_default)).map(|class| class.name.as_str()),
        Some("NoDefaultType")
    );

    let no_extra = constant("NoExtraItems");
    assert_eq!(no_extra, constant("NoExtraItems"));
    assert_ne!(no_extra, no_default);
    assert_eq!(value::repr(no_extra), "typing.NoExtraItems");
    assert_eq!(
        value::as_class(value::type_class(no_extra)).map(|class| class.name.as_str()),
        Some("NoExtraItemsType")
    );
    assert!(!exc::pending());
}

#[test]
fn pydantic_type_helpers_use_runtime_class_shape() {
    exc::init();
    let plain = value::class_new("Node".to_string(), NONE, Vec::new());
    let payload = text("payload");
    assert_eq!(call("assert_type", &[payload, plain]), payload);
    assert_eq!(call("reveal_type", &[payload]), payload);
    assert_eq!(call("override", &[plain]), plain);
    assert!(matches!(
        value::class_lookup(plain, "__override__"),
        Some(value::ClassEntry::Attr(TRUE))
    ));
    assert_eq!(call("is_typeddict", &[plain]), FALSE);

    assert_eq!(call("is_typeddict", &[constant("TypedDict")]), FALSE);
    let typed_dict = value::class_new("Film".to_string(), constant("TypedDict"), Vec::new());
    assert_eq!(call("is_typeddict", &[typed_dict]), TRUE);

    let method = value::native_function_new("test", "read", 1);
    let marker = text("marker");
    let protocol = value::class_new_full(
        "Readable".to_string(),
        constant("Protocol"),
        vec![("read".to_string(), method, hydro_ir::MethodKind::Normal)],
        vec![("name".to_string(), marker)],
    );
    assert_eq!(call("is_protocol", &[protocol]), TRUE);
    let members = call("get_protocol_members", &[protocol]);
    let names: Vec<&str> = value::as_set(members)
        .expect("set")
        .iter()
        .filter_map(|item| value::as_str(*item))
        .collect();
    assert_eq!(names, vec!["name", "read"]);
    assert_eq!(call("is_protocol", &[plain]), FALSE);
    assert!(!exc::pending());

    // `Protocol` itself and non-class arguments are not protocols.
    assert_eq!(call("is_protocol", &[constant("Protocol")]), FALSE);
    exc::init();
    let _ = call("get_protocol_members", &[plain]);
    assert_eq!(exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
    assert!(pending_message().contains("is not a Protocol"));
    exc::clear();
}

#[test]
fn typed_dict_metadata_and_rename_match_the_typing_extensions_shape() {
    exc::init();
    let typed_dict_base = constant("TypedDict");
    // `_TypedDictMeta.__new__` allocates under the placeholder name
    // `Protocol` and immediately renames the class. The writable name slot
    // must win over the frozen definition name everywhere it is observed.
    let class = value::class_new("Protocol".to_string(), typed_dict_base, Vec::new());
    assert!(value::class_set_attr(
        class,
        "__name__".to_string(),
        text("ConfigDict")
    ));
    assert_eq!(value::class_display_name(class), Some("ConfigDict"));
    assert_eq!(value::class_qualname(class), Some("ConfigDict"));
    assert_eq!(value::repr(class), "<class 'ConfigDict'>");

    // The metaclass publishes the field mapping and key sets afterwards.
    let int_field = value::class_new("int".to_string(), NONE, Vec::new());
    let annotations = value::dict_new(vec![(text("x"), int_field)]);
    value::class_set_attr(class, "__annotations__".to_string(), annotations);
    value::class_set_attr(
        class,
        "__required_keys__".to_string(),
        value::set_new(vec![text("x")]),
    );
    value::class_set_attr(
        class,
        "__optional_keys__".to_string(),
        value::set_new(vec![text("y")]),
    );
    assert_eq!(value::class_annotations(class), Some(annotations));

    // `is_typeddict` follows the TypedDict ancestry, never the placeholder
    // name that was overwritten by the rename.
    assert_eq!(call("is_typeddict", &[class]), TRUE);
    assert_eq!(call("is_typeddict", &[typed_dict_base]), FALSE);
    let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
    assert_eq!(call("is_typeddict", &[plain]), FALSE);
    assert!(!exc::pending());

    // `ConfigDict(x=1)` builds a dict through the TypedDict fallback: a
    // real dict, not an instance of the class.
    let keywords = [text("x"), value::encode_int(1).expect("representable int")];
    let keyword_roots = crate::heap::root_values(&keywords);
    let built =
        crate::core::builtins::call_kw(class, 0, std::ptr::null(), 1, keywords.as_ptr());
    assert!(!exc::pending(), "{:?}", pending_message());
    assert_eq!(value::repr(built), "{'x': 1}");
    assert_ne!(value::instance_class_value(built), Some(class));
    crate::heap::release_roots(keyword_roots);
}

/// The functional `TypedDict(...)` factory builds a real class: its bases are
/// `(dict,)`, `total=False` makes every field optional, and the metadata is
/// observable through `__annotations__`/`__required_keys__`/`__optional_keys__`.
#[test]
fn typed_dict_factory_honors_total_and_field_mapping() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let int_field = value::class_new("int".to_string(), NONE, Vec::new());
    let fields = value::dict_new(vec![(text("a"), int_field)]);
    let name = text("VeryAnnotated");
    let total = text("total");
    let roots = crate::heap::root_values(&[int_field, fields, name, total]);
    let arguments = [name, fields];
    let keywords = [total, FALSE];
    let class = crate::builtins::call_kw(
        constant("TypedDict"),
        arguments.len(),
        arguments.as_ptr(),
        keywords.len() / 2,
        keywords.as_ptr(),
    );
    assert!(!exc::pending(), "{}", pending_message());
    crate::heap::release_roots(roots);
    let state = as_class(class).expect("TypedDict builds a class");
    assert_eq!(state.bases, vec![value::dict_class()]);
    assert!(matches!(
        value::class_lookup(class, "__total__"),
        Some(value::ClassEntry::Attr(FALSE))
    ));
    let optional = match value::class_lookup(class, "__optional_keys__") {
        Some(value::ClassEntry::Attr(keys)) => value::as_set(keys)
            .or_else(|| value::as_frozenset(keys))
            .map(|keys| {
                keys.iter()
                    .filter_map(|key| value::as_str(*key))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        _ => panic!("__optional_keys__ is missing"),
    };
    assert_eq!(optional, vec!["a"]);
    let required = match value::class_lookup(class, "__required_keys__") {
        Some(value::ClassEntry::Attr(keys)) => value::as_set(keys)
            .or_else(|| value::as_frozenset(keys))
            .map(|keys| keys.len())
            .unwrap_or_default(),
        _ => panic!("__required_keys__ is missing"),
    };
    assert_eq!(required, 0);
    let annotations = match value::class_lookup(class, "__annotations__") {
        Some(value::ClassEntry::Attr(annotations)) => annotations,
        _ => panic!("__annotations__ is missing"),
    };
    assert_eq!(
        value::as_dict(annotations)
            .and_then(|pairs| pairs.first().map(|(key, item)| (value::as_str(*key), *item))),
        Some((Some("a"), int_field))
    );
    assert_eq!(call("is_typeddict", &[class]), TRUE);
    assert_eq!(call("is_typeddict", &[constant("TypedDict")]), FALSE);
}

/// A compiled class statement carries `total=False` as a hidden
/// `\0class_kw:` namespace entry; the metaclass `__new__` must receive it
/// instead of `object.__init_subclass__` rejecting the keyword.
#[test]
fn typed_dict_class_statement_keywords_reach_the_metaclass() {
    let _guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let int_field = value::class_new("int".to_string(), NONE, Vec::new());
    let annotations = value::dict_new(vec![(text("a"), int_field)]);
    let roots = crate::heap::root_values(&[int_field, annotations]);
    let attrs = vec![
        ("__annotations__".to_string(), annotations),
        ("\0class_kw:total".to_string(), FALSE),
    ];
    let class = value::class_new_multi(
        "VeryAnnotated".to_string(),
        vec![constant("TypedDict")],
        NONE,
        Vec::new(),
        attrs,
    );
    assert!(!exc::pending(), "{}", pending_message());
    crate::heap::release_roots(roots);
    let state = as_class(class).expect("class statement builds a TypedDict");
    assert_eq!(state.bases, vec![value::dict_class()]);
    assert!(matches!(
        value::class_lookup(class, "__total__"),
        Some(value::ClassEntry::Attr(FALSE))
    ));
    let optional = match value::class_lookup(class, "__optional_keys__") {
        Some(value::ClassEntry::Attr(keys)) => value::as_set(keys)
            .or_else(|| value::as_frozenset(keys))
            .map(|keys| keys.len())
            .unwrap_or_default(),
        _ => panic!("__optional_keys__ is missing"),
    };
    assert_eq!(optional, 1);
}
