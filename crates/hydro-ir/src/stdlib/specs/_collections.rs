//! `_collections` stdlib module spec.

use super::super::prelude::*;

/// `_collections`: accelerator alias table for `collections`. `defaultdict`,
/// `OrderedDict` and `Counter` are implemented; `deque` is deliberately absent
/// instead of being faked.
pub static _COLLECTIONS: ModuleSpec = ModuleSpec {
    name: "_collections",
    functions: &[
        kw_dynamic("defaultdict", 0, 2, Type::Any, &[]),
        kw_dynamic("OrderedDict", 0, 1, Type::Any, &[]),
        kw_dynamic("Counter", 0, 1, Type::Any, &[]),
        f("_count_elements", 2, 2, Type::Any),
    ],
    constants: &[],
};
