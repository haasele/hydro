//! `gc` stdlib module spec.

use super::super::prelude::*;

/// `gc`: the collector's introspection surface. Names the current collector
/// cannot honour (`disable`, `set_threshold`, `freeze`, ...) are declared so
/// they raise a tagged `NotImplementedError` rather than a misleading
/// `AttributeError`.
pub static GC: ModuleSpec = ModuleSpec {
    name: "gc",
    functions: &[
        f("is_tracked", 1, 1, Type::Bool),
        kw("collect", 0, 1, Type::Int, &["generation"]),
        f("isenabled", 0, 0, Type::Bool),
        f("enable", 0, 0, Type::None),
        f("disable", 0, 0, Type::None),
        f("get_count", 0, 0, Type::Tuple),
        f("get_stats", 0, 0, Type::List),
        f("get_threshold", 0, 0, Type::Tuple),
        f("set_threshold", 1, 3, Type::None),
        f("freeze", 0, 0, Type::None),
        f("unfreeze", 0, 0, Type::None),
        kw("get_objects", 0, 1, Type::List, &["generation"]),
        // `get_referrers(*objs)`: objects referring to any argument. The
        // runtime has no heap enumeration, so it raises NotImplementedError;
        // the name is declared so imports and attribute reads resolve.
        f("get_referrers", 0, usize::MAX, Type::List),
        // `get_referents(*objs)`: objects directly referred to by the args.
        f("get_referents", 0, usize::MAX, Type::List),
        // `get_freeze_count()`: the number of frozen objects.
        f("get_freeze_count", 0, 0, Type::Int),
        // `get_debug()` / `set_debug(flags)`: the collector debug flags.
        f("get_debug", 0, 0, Type::Int),
        f("set_debug", 1, 1, Type::None),
        // `is_finalized(obj)`: whether finalizers already ran for the object.
        f("is_finalized", 1, 1, Type::Bool),
    ],
    constants: &[
        // `gc.garbage`: the list of uncollectable objects; `gc.callbacks`
        // the pre/post-collection callback list.
        c("garbage", Type::List),
        c("callbacks", Type::List),
        // The `gc.DEBUG_*` flag bits.
        c("DEBUG_STATS", Type::Int),
        c("DEBUG_COLLECTABLE", Type::Int),
        c("DEBUG_UNCOLLECTABLE", Type::Int),
        c("DEBUG_SAVEALL", Type::Int),
        c("DEBUG_LEAK", Type::Int),
    ],
};
