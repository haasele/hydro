//! `pwd` stdlib module spec.

use super::super::prelude::*;

/// `pwd`: the Unix password database. Every query returns a `struct_passwd`
/// namespace (`pw_name`, `pw_passwd`, `pw_uid`, `pw_gid`, `pw_gecos`,
/// `pw_dir`, `pw_shell`), which is why the result type is dynamic.
pub static PWD: ModuleSpec = ModuleSpec {
    name: "pwd",
    functions: &[
        // `struct_passwd(sequence)`: builds the namespace from the seven
        // documented fields, which the runtime requires as one sequence.
        f("struct_passwd", 1, 1, Type::Any),
        f("getpwnam", 1, 1, Type::Any),
        f("getpwuid", 1, 1, Type::Any),
        f("getpwall", 0, 0, Type::List),
    ],
    constants: &[],
};
