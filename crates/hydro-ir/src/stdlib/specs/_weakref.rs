//! `_weakref` stdlib module spec.

use super::super::prelude::*;

/// `_weakref`: non-owning references. The pure-Python `weakref` module is not
/// registered natively; it imports these names.
pub static _WEAKREF: ModuleSpec = ModuleSpec {
    name: "_weakref",
    functions: &[
        f("proxy", 1, 2, Type::Any),
        f("getweakrefcount", 1, 1, Type::Int),
        f("getweakrefs", 1, 1, Type::List),
        f("_remove_dead_weakref", 2, 2, Type::None),
        // Native method bodies installed on ReferenceType.
        f("_weakref_ref_new", 2, 3, Type::Any),
        f("_weakref_ref_init", 2, 3, Type::None),
        f("_weakref_ref_call", 1, 1, Type::Any),
        f("_weakref_ref_eq", 2, 2, Type::Bool),
        f("_weakref_ref_ne", 2, 2, Type::Bool),
        f("_weakref_ref_hash", 1, 1, Type::Int),
        f("_weakref_ref_repr", 1, 1, Type::Str),
        // Native method bodies installed on ProxyType/CallableProxyType.
        f("_weakref_proxy_init", 2, 3, Type::None),
        f("_weakref_proxy_eq", 2, 2, Type::Bool),
        f("_weakref_proxy_ne", 2, 2, Type::Bool),
        f("_weakref_proxy_repr", 1, 1, Type::Str),
        f("_weakref_proxy_iter", 1, 1, Type::Any),
        f("_weakref_proxy_call", 1, usize::MAX, Type::Any),
    ],
    constants: &[
        // `ref` is the ReferenceType class value, not a function.
        c("ref", Type::Any),
        c("ReferenceType", Type::Any),
        c("ProxyType", Type::Any),
        c("CallableProxyType", Type::Any),
        c("ProxyTypes", Type::Tuple),
    ],
};
