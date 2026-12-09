//! `faulthandler` stdlib module spec.

use super::super::prelude::*;

/// `faulthandler`: the fault-handler enable/disable surface.
///
/// Hydro installs no fatal-signal handlers of its own, so no handler runs on a
/// fault. The enabled flag itself is real: `enable`/`disable` set it and
/// `is_enabled` reports it, which is the sequence `test.support` saves and
/// restores around a subprocess check.
pub static FAULTHANDLER: ModuleSpec = ModuleSpec {
    name: "faulthandler",
    functions: &[
        // `enable(file=sys.stderr, all_threads=True)`: `file` is a file object
        // or an integer descriptor in CPython.
        kw("enable", 0, 2, Type::None, &["file", "all_threads"]),
        f("disable", 0, 0, Type::None),
        f("is_enabled", 0, 0, Type::Bool),
    ],
    constants: &[],
};
