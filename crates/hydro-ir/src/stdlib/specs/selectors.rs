//! `selectors` stdlib module spec.

use super::super::prelude::*;

/// `selectors`: the native `DefaultSelector` object and its event bits.
pub static SELECTORS: ModuleSpec = ModuleSpec {
    name: "selectors",
    functions: &[
        f("DefaultSelector", 0, 0, Type::Any),
        f("SelectSelector", 0, 0, Type::Any),
        f("PollSelector", 0, 0, Type::Any),
        f("_selector_register", 2, 4, Type::Any),
        f("_selector_unregister", 2, 2, Type::Any),
        f("_selector_modify", 2, 4, Type::Any),
        f("_selector_select", 1, 2, Type::List),
        f("_selector_get_key", 2, 2, Type::Any),
        f("_selector_get_map", 1, 1, Type::Dict),
        f("_selector_close", 1, 1, Type::Any),
        f("_selector_enter", 1, 1, Type::Any),
        f("_selector_exit", 1, 4, Type::Any),
    ],
    constants: &[
        c("EVENT_READ", Type::Int),
        c("EVENT_WRITE", Type::Int),
        // `SelectorKey`: the namedtuple `select()` returns for a file object.
        c("SelectorKey", Type::Any),
    ],
};
