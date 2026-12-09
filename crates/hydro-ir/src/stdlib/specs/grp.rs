//! `grp` stdlib module spec.

use super::super::prelude::*;

/// `grp`: the Unix group database. Queries return a `struct_group` namespace
/// (`gr_name`, `gr_passwd`, `gr_gid`, `gr_mem`); `getgrall` returns a list of
/// them.
pub static GRP: ModuleSpec = ModuleSpec {
    name: "grp",
    functions: &[
        f("struct_group", 1, 1, Type::Any),
        f("getgrnam", 1, 1, Type::Any),
        f("getgrgid", 1, 1, Type::Any),
        f("getgrall", 0, 0, Type::List),
    ],
    constants: &[],
};
