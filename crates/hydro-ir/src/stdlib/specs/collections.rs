//! `collections` stdlib module spec.

use super::super::prelude::*;

pub static COLLECTIONS: ModuleSpec = ModuleSpec {
    name: "collections",
    functions: &[
        // `defaultdict(default_factory=None, /, initial=(), **kwargs)`: the
        // factory is positional-only and the trailing keywords are data keys,
        // so every keyword name is dynamic. A second positional argument
        // initialises the mapping; CPython rejects a third with "dict expected
        // at most 1 argument".
        kw_dynamic("defaultdict", 0, 2, Type::Any, &[]),
        // `_count_elements(mapping, iterable)`: the C helper `Counter`
        // update() uses to tally an iterable in one pass.
        f("_count_elements", 2, 2, Type::Any),
        // `OrderedDict(iterable_or_mapping=(), /, **kwargs)`: the parameter is
        // positional-only in CPython, so the keywords are data keys and the
        // dynamic-keyword flag preserves them.
        kw_dynamic("OrderedDict", 0, 1, Type::Any, &[]),
        // `Counter(iterable_or_mapping=None, /, **kwds)`: like `OrderedDict`,
        // `iterable` is positional-only and every keyword becomes a counted
        // element.
        kw_dynamic("Counter", 0, 1, Type::Any, &[]),
        // `namedtuple(typename, field_names, *, rename=False, defaults=None,
        // module=None)` returns a tuple-like class. The declared keywords let
        // the frontend fold them into the constructor's positional slots.
        kw(
            "namedtuple",
            2,
            5,
            Type::Any,
            &["typename", "field_names", "rename", "defaults", "module"],
        ),
        // Internal: installs the generated record methods on a class-form
        // `typing.NamedTuple` synthesized by the frontend.
        f("_install_namedtuple", 1, 1, Type::Any),
    ],
    // `collections.abc` is a nested module; the constant lets the frontend
    // resolve `collections.abc.Mapping` through the runtime module value
    // (the general nested-module chain is still a frontend follow-up).
    constants: &[
        c("abc", Type::Any),
        c("deque", Type::Any),
        c("ChainMap", Type::Any),
        // `collections.UserDict`: the pure-Python dict wrapper used as a base
        // class by libraries that need dict behaviour with extra state.
        c("UserDict", Type::Any),
        // The list/str wrappers from the same `collections` surface; the
        // runtime serves them as class values with native methods.
        c("UserList", Type::Any),
        c("UserString", Type::Any),
    ],
};
