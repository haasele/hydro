//! `asyncio.coroutines` stdlib module spec.

use super::super::prelude::*;

/// `asyncio.coroutines`: the coroutine-function marker submodule.
///
/// The only member the compatibility corpus reaches is `_is_coroutine`, the
/// identity sentinel assigned to a callable's `_is_coroutine` attribute so
/// `asyncio.iscoroutinefunction` recognises decorated coroutine functions.
/// The runtime materialises one stable object for it.
pub static ASYNCIO_COROUTINES: ModuleSpec = ModuleSpec {
    name: "asyncio.coroutines",
    functions: &[
        f("iscoroutinefunction", 1, 1, Type::Bool),
        f("iscoroutine", 1, 1, Type::Bool),
    ],
    constants: &[c("_is_coroutine", Type::Any)],
};
