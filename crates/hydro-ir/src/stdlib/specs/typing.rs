//! `typing` stdlib module spec.

use super::super::prelude::*;

/// `typing`: annotation placeholders. The runtime values are inert (`None`,
/// `False`, or empty classes) except for the real `TypeVar`/`ParamSpec`/
/// `TypeVarTuple`/`TypeAliasType`/`ForwardRef` classes; the frontend consumes
/// annotations itself. Class bases (`Generic`, `NamedTuple`, `Protocol`) are
/// exposed as constants so a class definition can subclass them.
///
/// `_type_alias_new` is Hydro's lowering target for a PEP 695
/// `type X = expr` statement: the frontend evaluates the value and the
/// runtime builds a real `typing.TypeAliasType` instance from
/// `(name, value, type_params, module)`.
pub(crate) static TYPING_FUNCTIONS: [FunctionSpec; 44] = [
        kw("cast", 2, 2, Type::Any, &["typ", "val"]),
        // `assert_never(arg, /)`: marks a statically unreachable branch and
        // always raises `AssertionError`, so the call never produces a value.
        f("assert_never", 1, 1, Type::Never),
        f("runtime_checkable", 1, 1, Type::Any),
        f("overload", 1, 1, Type::Any),
        // `no_type_check(arg)`: the identity decorator that stamps
        // `__no_type_check__` on a function (recursively on a class's own
        // members) and returns it unchanged. pydantic applies it to helper
        // functions. `no_type_check_decorator(decorator)` gives another
        // decorator the same effect and emits a DeprecationWarning (removed
        // in CPython 3.15).
        kw("no_type_check", 1, 1, Type::Any, &["arg"]),
        kw("no_type_check_decorator", 1, 1, Type::Any, &["decorator"]),
        // `TypeVar(name, *constraints, *, bound=None, covariant=False,
        // contravariant=False, infer_variance=False, default=NoDefault,
        // module=None)`: only the name is a named positional parameter; the
        // constraint run and the keyword flags are parsed by the runtime.
        kw_dynamic("TypeVar", 1, usize::MAX, Type::Any, &["name"]),
        f("NewType", 2, 2, Type::Any),
        // `ForwardRef(arg, *, module=None, owner=None, is_argument=True,
        // is_class=False)`: the runtime returns the native class for the
        // attribute value and constructs instances through this call.
        kw_dynamic("ForwardRef", 0, 6, Type::Any, &[]),
        // `get_type_hints(obj, globalns=None, localns=None,
        // include_extras=False, *, format=None)`: all keywords are parsed by
        // the runtime so omitted leading scopes do not shift later ones.
        kw_dynamic("get_type_hints", 0, 5, Type::Dict, &[]),
        kw("_get_defaults", 1, 1, Type::Dict, &["func"]),
        f("get_args", 1, 1, Type::Tuple),
        // Import-time dependencies of `typing_extensions` on Python 3.14:
        // `get_origin` and `final` are assigned unconditionally, and
        // `dataclass_transform` is taken from `typing` since 3.12.
        f("get_origin", 1, 1, Type::Any),
        f("final", 1, 1, Type::Any),
        kw_dynamic("dataclass_transform", 0, 0, Type::Any, &[]),
        // `annotationlib` helpers: keyword names are parsed by the runtime
        // module so `globals=...`/`locals=...` do not have to fill leading
        // positional slots.
        kw_dynamic(
            "_deprecation_warning_for_no_type_params_passed",
            0,
            2,
            Type::None,
            &[],
        ),
        kw_dynamic("evaluate_forward_ref", 0, 7, Type::Any, &[]),
        // PEP 612/646 type-parameter classes. They are real classes at runtime
        // (the module lookup returns the cached class), so construction goes
        // through the class-call path or this module entry with keywords.
        kw_dynamic("ParamSpec", 1, 2, Type::Any, &["name"]),
        kw_dynamic("TypeVarTuple", 1, 2, Type::Any, &["name"]),
        // CPython `typing` internals that `typing_extensions` reaches at
        // import time. `_tp_cache` decorates special-form methods,
        // `_overload_dummy` is the `@overload` result, and `_type_check` is
        // introspected with `inspect.signature` to detect the `module`
        // parameter (which Hydro exposes).
        kw_dynamic("_tp_cache", 0, 1, Type::Any, &["func", "typed"]),
        kw_dynamic("_type_check", 2, 8, Type::Any, &[]),
        kw_dynamic("_type_convert", 1, 3, Type::Any, &[]),
        f("_type_repr", 1, 1, Type::Str),
        kw_dynamic("_eval_type", 1, 9, Type::Any, &[]),
        f("_is_param_expr", 1, 1, Type::Bool),
        kw_dynamic("_deduplicate", 1, 1, Type::Any, &[]),
        f("_generic_class_getitem", 2, 2, Type::Any),
        // Native generic-alias comparison hooks reachable through the module
        // dispatcher while `Union` deduplicates aliases.
        f("_generic_alias_eq", 2, 2, Type::Any),
        f("_generic_alias_ne", 2, 2, Type::Any),
        // PEP 695 lowering target: `type X = expr` becomes
        // `_type_alias_new(name, value, type_params, module)`.
        f("_type_alias_new", 4, 4, Type::Any),
        f("_collect_type_vars", 1, 1, Type::Tuple),
        f("_collect_parameters", 1, 1, Type::Tuple),
        f("_check_generic", 2, 3, Type::None),
        f("_overload_dummy", 0, usize::MAX, Type::Any),
        // `typing_extensions` takes `get_overloads`/`clear_overloads` from
        // `typing` when they exist (Python 3.11+). They read and reset the
        // registry filled by `@overload`.
        f("get_overloads", 1, 1, Type::List),
        f("clear_overloads", 0, 0, Type::None),
        // `disjoint_base(cls)` marks a class for the 3.15 inheritance check.
        // Hydro keeps no compiler flag, so the decorator returns the class.
        f("disjoint_base", 1, 1, Type::Any),
        // PEP 695 helpers and runtime type assertions. `assert_type` and
        // `reveal_type` are runtime no-ops that return their argument;
        // `override` is an identity marker. `is_typeddict`/`is_protocol`
        // inspect the runtime class shape, and `get_protocol_members`
        // answers from the protocol class's own method/attribute names.
        f("assert_type", 2, 2, Type::Any),
        f("reveal_type", 1, 1, Type::Any),
        f("override", 1, 1, Type::Any),
        f("is_typeddict", 1, 1, Type::Bool),
        f("is_protocol", 1, 1, Type::Bool),
        f("get_protocol_members", 1, 1, Type::Set),
        // CPython's private `_ConcatenateGenericAlias(origin, args, *,
        // _typevar_types, _paramspec_tvars)`. The attribute value is the real
        // alias class (see `typing::class_value`); declaring the call form
        // lets `typing_extensions`' fallback path construct it with the
        // keyword-only metadata instead of failing on an unknown keyword.
        kw_dynamic(
            "_ConcatenateGenericAlias",
            2,
            2,
            Type::Any,
            &["origin", "args"],
        ),
];

pub(crate) static TYPING_CONSTANTS: [ConstantSpec; 107] = [
        c("TYPE_CHECKING", Type::Bool),
        // `typing._cleanups`: the list of zero-argument cache-clearing
        // callables `typing` registers at import time.
        c("_cleanups", Type::List),
        // The module-level type variables CPython defines (`T`, `KT`, `VT`).
        c("T", Type::Any),
        c("KT", Type::Any),
        c("VT", Type::Any),
        // `typing.__all__`: the module's public export list (built by the
        // runtime from this spec so `from typing import *` and
        // `typing_extensions`' name probing agree with it).
        c("__all__", Type::List),
        // CPython 3.13+ sentinels imported by `typing_extensions` and
        // pydantic. They are identity-stable singleton instances; no
        // `builtins.sentinel` (3.15-only) is added.
        c("NoDefault", Type::Any),
        c("NoExtraItems", Type::Any),
        c("Any", Type::Any),
        c("AnyStr", Type::Any),
        c("BinaryIO", Type::Any),
        c("Callable", Type::Any),
        c("ClassVar", Type::Any),
        c("Collection", Type::Any),
        c("ContextManager", Type::Any),
        c("DefaultDict", Type::Any),
        c("Deque", Type::Any),
        c("Dict", Type::Any),
        c("Final", Type::Any),
        c("ForwardRef", Type::Any),
        c("Generator", Type::Any),
        c("Generic", Type::Any),
        c("IO", Type::Any),
        c("Iterable", Type::Any),
        c("Iterator", Type::Any),
        c("Hashable", Type::Any),
        c("Reversible", Type::Any),
        c("Sized", Type::Any),
        c("Container", Type::Any),
        c("AbstractSet", Type::Any),
        c("MutableSet", Type::Any),
        c("MutableMapping", Type::Any),
        c("MutableSequence", Type::Any),
        c("MappingView", Type::Any),
        c("KeysView", Type::Any),
        c("ItemsView", Type::Any),
        c("ValuesView", Type::Any),
        c("List", Type::Any),
        c("Literal", Type::Any),
        c("Mapping", Type::Any),
        c("Match", Type::Any),
        c("NamedTuple", Type::Any),
        c("NoReturn", Type::Any),
        c("Optional", Type::Any),
        c("Pattern", Type::Any),
        c("Protocol", Type::Any),
        c("Sequence", Type::Any),
        c("Set", Type::Any),
        c("TextIO", Type::Any),
        c("Tuple", Type::Any),
        c("Type", Type::Any),
        c("Union", Type::Any),
        // CPython 3.14 typing surface exercised by `typing_extensions` and
        // `pydantic`. Simple names are inert classes (subclassable and
        // subscriptable, like the placeholders above); `_`-prefixed internals
        // are cached classes so `isinstance`/subclass checks see stable
        // identity.
        c("AsyncContextManager", Type::Any),
        c("AsyncGenerator", Type::Any),
        c("Awaitable", Type::Any),
        c("Coroutine", Type::Any),
        c("AsyncIterable", Type::Any),
        c("AsyncIterator", Type::Any),
        c("OrderedDict", Type::Any),
        c("Counter", Type::Any),
        c("ChainMap", Type::Any),
        c("Text", Type::Any),
        c("Annotated", Type::Any),
        c("Concatenate", Type::Any),
        c("FrozenSet", Type::Any),
        c("Self", Type::Any),
        c("Required", Type::Any),
        c("ReadOnly", Type::Any),
        c("NotRequired", Type::Any),
        c("Never", Type::Any),
        c("LiteralString", Type::Any),
        c("Unpack", Type::Any),
        c("TypeIs", Type::Any),
        c("TypeGuard", Type::Any),
        c("TypeForm", Type::Any),
        c("TypeAlias", Type::Any),
        c("TypeAliasType", Type::Any),
        c("TypedDict", Type::Any),
        c("Doc", Type::Any),
        c("SupportsAbs", Type::Any),
        c("SupportsBytes", Type::Any),
        c("SupportsComplex", Type::Any),
        c("SupportsFloat", Type::Any),
        c("SupportsIndex", Type::Any),
        c("SupportsInt", Type::Any),
        c("SupportsRound", Type::Any),
        c("ParamSpec", Type::Any),
        c("ParamSpecArgs", Type::Any),
        c("ParamSpecKwargs", Type::Any),
        c("TypeVarTuple", Type::Any),
        c("_Final", Type::Any),
        c("_NotIterable", Type::Any),
        c("_SpecialForm", Type::Any),
        c("_SpecialFrom", Type::Any),
        c("_BaseGenericAlias", Type::Any),
        c("_GenericAlias", Type::Any),
        c("_SpecialGenericAlias", Type::Any),
        c("_UnionGenericAlias", Type::Any),
        c("_UnionGenericAliasMeta", Type::Any),
        c("_AnnotatedAlias", Type::Any),
        c("_ConcatenateGenericAlias", Type::Any),
        c("_ProtocolMeta", Type::Any),
        c("_TypedDictMeta", Type::Any),
        c("_TypeVarLikeMeta", Type::Any),
        // `typing.EXCLUDED_ATTRIBUTES` (frozenset) and `_prohibited`
        // (frozenset) are read by `typing_extensions`' protocol/NamedTuple
        // helpers; `_ASSERT_NEVER_REPR_MAX_LENGTH` is an int.
        c("EXCLUDED_ATTRIBUTES", Type::Any),
        c("_prohibited", Type::Any),
        c("_ASSERT_NEVER_REPR_MAX_LENGTH", Type::Int),
];

pub static TYPING: ModuleSpec = ModuleSpec {
    name: "typing",
    functions: &TYPING_FUNCTIONS,
    constants: &TYPING_CONSTANTS,
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn typing_surface_is_registered() {
        assert_eq!(
            function("typing", "cast").unwrap().params,
            &["typ", "val"][..]
        );
        assert_eq!(function("typing", "cast").unwrap().min_args, 2);
        let assert_never = function("typing", "assert_never").expect("assert_never");
        assert_eq!(
            (assert_never.min_args, assert_never.max_args),
            (1, 1),
            "assert_never(arg, /) takes exactly one argument"
        );
        assert_eq!(assert_never.ret, Type::Never, "assert_never never returns");
        assert_eq!(function("typing", "runtime_checkable").unwrap().max_args, 1);
        for name in ["no_type_check", "no_type_check_decorator"] {
            let decorator = function("typing", name).expect(name);
            assert_eq!((decorator.min_args, decorator.max_args), (1, 1));
            assert_eq!(decorator.ret, Type::Any);
        }
        assert_eq!(constant("typing", "__all__").unwrap().ty, Type::List);
        assert_eq!(function("typing", "overload").unwrap().min_args, 1);
        let typevar = function("typing", "TypeVar").unwrap();
        assert_eq!(typevar.min_args, 1);
        assert_eq!(typevar.max_args, usize::MAX, "constraints are variadic");
        assert!(typevar.dynamic_keywords, "bound/covariant/... are keywords");
        assert_eq!(typevar.params, &["name"][..]);
        assert_eq!(function("typing", "NewType").unwrap().min_args, 2);
        let hints = function("typing", "get_type_hints").unwrap();
        assert_eq!(hints.ret, Type::Dict);
        assert!(hints.dynamic_keywords);
        assert_eq!(hints.max_args, 5);
        let defaults = function("typing", "_get_defaults").expect("_get_defaults");
        assert_eq!((defaults.min_args, defaults.max_args), (1, 1));
        assert_eq!(defaults.ret, Type::Dict);
        assert_eq!(constant("typing", "TYPE_CHECKING").unwrap().ty, Type::Bool);
        // CPython 3.13+ sentinels used by typing_extensions/pydantic.
        for name in ["NoDefault", "NoExtraItems"] {
            assert_eq!(constant("typing", name).unwrap().ty, Type::Any, "{name}");
        }
        // Runtime type-assertion/introspection helpers added for pydantic.
        assert_eq!(
            (
                function("typing", "assert_type").unwrap().min_args,
                function("typing", "assert_type").unwrap().max_args
            ),
            (2, 2)
        );
        for name in ["reveal_type", "override", "is_typeddict", "is_protocol"] {
            let spec = function("typing", name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!((spec.min_args, spec.max_args), (1, 1), "{name}");
        }
        let members = function("typing", "get_protocol_members").expect("get_protocol_members");
        assert_eq!((members.min_args, members.max_args), (1, 1));
        assert_eq!(members.ret, Type::Set);
        for name in [
            "Any",
            "Callable",
            "Optional",
            "Union",
            "Dict",
            "Iterable",
            "List",
            "Literal",
            "Mapping",
            "TextIO",
            "Tuple",
            "Type",
            "IO",
            "Sequence",
            "ClassVar",
            "Final",
            "NoReturn",
            "Generic",
            "NamedTuple",
            "Protocol",
            "AsyncContextManager",
            "AsyncGenerator",
            "Awaitable",
            "Coroutine",
            "AsyncIterable",
            "AsyncIterator",
            "ParamSpec",
            "TypeVarTuple",
            "_Final",
            "_SpecialForm",
            "_GenericAlias",
            "_BaseGenericAlias",
            "_SpecialGenericAlias",
            "_UnionGenericAlias",
            "_AnnotatedAlias",
            "_ConcatenateGenericAlias",
            "_ProtocolMeta",
            "_TypedDictMeta",
            "EXCLUDED_ATTRIBUTES",
            "_prohibited",
        ] {
            assert_eq!(constant("typing", name).unwrap().ty, Type::Any, "{name}");
        }
        assert_eq!(
            constant("typing", "_ASSERT_NEVER_REPR_MAX_LENGTH")
                .unwrap()
                .ty,
            Type::Int
        );
        // `typing_extensions` introspects `_type_check` and decorates with
        // `_tp_cache`; both must be real function specs. The names are parsed
        // by the runtime (dynamic keywords) because CPython's optional
        // parameters are not a fixed leading run.
        let type_check = function("typing", "_type_check").expect("_type_check");
        assert!(type_check.dynamic_keywords);
        assert_eq!(type_check.min_args, 2);
        assert_eq!(function("typing", "_tp_cache").unwrap().max_args, 1);
        assert!(function("typing", "_tp_cache").unwrap().dynamic_keywords);
        assert_eq!(
            function("typing", "_overload_dummy").unwrap().max_args,
            usize::MAX
        );
        for name in [
            "_type_convert",
            "_type_repr",
            "_eval_type",
            "_is_param_expr",
            "_deduplicate",
            "_generic_class_getitem",
            "_collect_type_vars",
            "_collect_parameters",
            "_check_generic",
        ] {
            assert!(function("typing", name).is_some(), "{name}");
        }
        assert_eq!(function("typing", "ParamSpec").unwrap().min_args, 1);
        assert_eq!(function("typing", "TypeVarTuple").unwrap().min_args, 1);
        // `typing_extensions` takes the 3.11 overload introspection helpers
        // when they exist, and uses `disjoint_base` when the runtime has it.
        let get_overloads = function("typing", "get_overloads").expect("get_overloads");
        assert_eq!(
            (
                get_overloads.min_args,
                get_overloads.max_args,
                get_overloads.ret
            ),
            (1, 1, Type::List)
        );
        let clear_overloads = function("typing", "clear_overloads").expect("clear_overloads");
        assert_eq!((clear_overloads.min_args, clear_overloads.max_args), (0, 0));
        assert_eq!(
            function("typing", "disjoint_base")
                .expect("disjoint_base")
                .max_args,
            1
        );
        // The private alias constructor is declared as a callable with the
        // keyword-only metadata names, while its attribute value stays the
        // real class.
        let alias = function("typing", "_ConcatenateGenericAlias").expect("alias ctor");
        assert_eq!((alias.min_args, alias.max_args), (2, 2));
        assert!(alias.dynamic_keywords);
        assert_eq!(alias.params, &["origin", "args"][..]);
    }
}
