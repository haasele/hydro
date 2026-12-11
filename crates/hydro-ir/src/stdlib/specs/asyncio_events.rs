//! `asyncio.events` stdlib module spec.

use super::super::prelude::*;

/// `asyncio.events`: the event-loop policy submodule.
///
/// CPython's `asyncio` implementation lives in this module; Hydro implements
/// the event loop natively, so only the module-global policy handle is
/// exposed. `_event_loop_policy` is `None` until a policy is installed, and
/// this runtime has no pluggable policy API, so it always reads `None` —
/// exactly what `test.support.maybe_get_event_loop_policy()` expects on an
/// interpreter with no policy set. `_set_event_loop_policy(policy)` accepts
/// the assignment (tests clear the policy with `None`) but has no pluggable
/// policy to install.
pub static ASYNCIO_EVENTS: ModuleSpec = ModuleSpec {
    name: "asyncio.events",
    functions: &[f("_set_event_loop_policy", 1, 1, Type::None)],
    constants: &[c("_event_loop_policy", Type::Any)],
};
