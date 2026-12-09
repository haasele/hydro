//! `_imp` stdlib module spec.

use super::super::prelude::*;

/// `_imp`: loader queries. All names are declared as functions; unsupported
/// operations raise tagged exceptions at runtime.
pub static _IMP: ModuleSpec = ModuleSpec {
    name: "_imp",
    functions: &[
        f("acquire_lock", 0, 0, Type::None),
        f("release_lock", 0, 0, Type::None),
        f("lock_held", 0, 0, Type::Bool),
        f("is_builtin", 1, 1, Type::Bool),
        f("is_frozen", 1, 1, Type::Bool),
        f("is_frozen_package", 1, 1, Type::Bool),
        f("init_frozen", 1, 1, Type::Any),
        f("_frozen_module_names", 0, 0, Type::List),
        f("extension_suffixes", 0, 0, Type::List),
        f("create_builtin", 1, 1, Type::Any),
        f("exec_builtin", 1, 1, Type::Any),
        f("find_frozen", 1, 1, Type::Any),
        f("get_frozen_object", 1, 2, Type::Any),
        f("create_dynamic", 1, 1, Type::Any),
        f("exec_dynamic", 1, 1, Type::Any),
        f("_fix_co_filename", 2, 3, Type::None),
        f("source_hash", 2, 2, Type::Int),
        f("_override_frozen_modules_for_tests", 1, 1, Type::Int),
        f("_override_multi_interp_extensions_check", 1, 1, Type::Int),
    ],
    constants: &[
        c("pyc_magic_number_token", Type::Int),
        c("check_hash_based_pycs", Type::Str),
    ],
};
