//! `sysconfig` stdlib module spec.

use super::super::prelude::*;

/// `sysconfig`: build-time variables and installation paths.
pub(crate) static SYSCONFIG_FUNCTIONS: [FunctionSpec; 14] = [
        f("get_config_var", 1, 1, Type::Any),
        f("_get_config_var", 1, 1, Type::Any),
        f("get_config_vars", 0, usize::MAX, Type::Dict),
        f("_get_config_vars", 0, usize::MAX, Type::Dict),
        f("get_paths", 0, 3, Type::Dict),
        f("_get_paths", 0, 3, Type::Dict),
        f("get_path", 1, 4, Type::Str),
        f("_get_path", 1, 4, Type::Str),
        f("get_python_version", 0, 0, Type::Str),
        f("get_platform", 0, 0, Type::Str),
        f("get_scheme_names", 0, 0, Type::Tuple),
        f("get_default_scheme", 0, 0, Type::Str),
        f("get_preferred_scheme", 1, 1, Type::Str),
        f("is_python_build", 0, 0, Type::Bool),
];

pub(crate) static SYSCONFIG_CONSTANTS: [ConstantSpec; 14] = [
        c("PREFIX", Type::Str),
        c("EXEC_PREFIX", Type::Str),
        c("BASE_PREFIX", Type::Str),
        c("BASE_EXEC_PREFIX", Type::Str),
        c("installed_base", Type::Str),
        c("installed_platbase", Type::Str),
        c("platbase", Type::Str),
        c("prefix", Type::Str),
        c("exec_prefix", Type::Str),
        c("py_version", Type::Str),
        c("py_version_short", Type::Str),
        c("py_version_nodot", Type::Str),
        c("abiflags", Type::Str),
        c("platform", Type::Str),
];

pub static SYSCONFIG: ModuleSpec = ModuleSpec {
    name: "sysconfig",
    functions: &SYSCONFIG_FUNCTIONS,
    constants: &SYSCONFIG_CONSTANTS,
};
