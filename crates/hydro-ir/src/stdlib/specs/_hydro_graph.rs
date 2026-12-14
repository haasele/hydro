//! `_hydro_graph` stdlib module spec (HS3).
//!
//! Internal module used by generated wrappers when a Hydro-native compilation
//! opts into the runtime execution graph. `enter` records the start of one
//! `run`; `exit` records its end (including failures during unwinding). The
//! functions are ordinary native module functions, so the interpreter, JIT and
//! AOT execute the same calls.

use super::super::prelude::*;

/// `_hydro_graph`: runtime execution-graph sink.
pub static HYDRO_GRAPH: ModuleSpec = ModuleSpec {
    name: "_hydro_graph",
    functions: &[
        // output, id, address, caller_file, caller_line, caller_col,
        // caller_end_line, caller_end_col, callee_file, callee_line,
        // callee_col, callee_end_line, callee_end_col
        f("enter", 13, 13, Type::None),
        // output, id, ok
        f("exit", 3, 3, Type::None),
    ],
    constants: &[],
};
