//! `multiprocessing` stdlib module spec.

use super::super::prelude::*;

pub(crate) static MULTIPROCESSING_FUNCTIONS: [FunctionSpec; 7] = [
        kw("Process", 1, 3, Type::Any, &["target", "args", "name"]),
        kw("Queue", 0, 1, Type::Any, &["maxsize"]),
        kw("Pool", 0, 1, Type::Any, &["processes"]),
        f("cpu_count", 0, 0, Type::Int),
        f("get_start_method", 0, 0, Type::Str),
        // `get_context(method=None)`: the process-start context. Hydro's
        // single-process runtime exposes the module's own factories.
        kw("get_context", 0, 1, Type::Any, &["method"]),
        f("set_start_method", 1, 1, Type::None),
];

pub(crate) static MULTIPROCESSING_CONSTANTS: [ConstantSpec; 0] = [];

pub static MULTIPROCESSING: ModuleSpec = ModuleSpec {
    name: "multiprocessing",
    functions: &MULTIPROCESSING_FUNCTIONS,
    constants: &MULTIPROCESSING_CONSTANTS,
};
