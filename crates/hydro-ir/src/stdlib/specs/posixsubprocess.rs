//! `_posixsubprocess` stdlib module spec.

use super::super::prelude::*;

/// `_posixsubprocess`: CPython's single native entry point behind
/// `subprocess`.
///
/// `fork_exec` takes exactly 22 positional arguments, but CPython performs
/// that check in the C wrapper at call time (raising
/// `TypeError: fork_exec expected 22 arguments, got N`). The arity is
/// therefore deliberately left open in the spec: the compiler must accept a
/// wrong-count call so the runtime can raise the CPython-compatible error
/// (the official `test_subprocess.test_fork_exec` calls it with 23).
pub static POSIXSUBPROCESS: ModuleSpec = ModuleSpec {
    name: "_posixsubprocess",
    functions: &[f("fork_exec", 0, usize::MAX, Type::Int)],
    constants: &[],
};
