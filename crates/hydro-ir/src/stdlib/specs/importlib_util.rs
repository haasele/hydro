//! `importlib.util` stdlib module spec.

use super::super::prelude::*;

/// `importlib.util`: spec discovery plus the spec/file helpers.
///
/// `spec_from_file_location` follows CPython's parameter order
/// (`name`, `location`, `loader`, `submodule_search_locations`). The optional
/// slots are declared here so keyword calls bind at compile time; the
/// runtime distinguishes an omitted `submodule_search_locations` (a `None`
/// placeholder) from an explicitly supplied list.
pub static IMPORTLIB_UTIL: ModuleSpec = ModuleSpec {
    name: "importlib.util",
    functions: &[
        f("source_from_cache", 1, 1, Type::Str),
        kw("find_spec", 1, 2, Type::Any, &["name", "package"]),
        kw(
            "spec_from_file_location",
            1,
            4,
            Type::Any,
            &["name", "location", "loader", "submodule_search_locations"],
        ),
        kw(
            "spec_from_loader",
            2,
            4,
            Type::Any,
            &["name", "loader", "origin", "is_package"],
        ),
        kw("module_from_spec", 1, 1, Type::Any, &["spec"]),
        kw("resolve_name", 2, 2, Type::Str, &["name", "package"]),
        // `decode_source(source_bytes)`: coding-cookie aware source decoding.
        f("decode_source", 1, 1, Type::Str),
        // `LazyLoader` methods. The loader is a native class instance; every
        // method takes the receiver explicitly, matching the class table ABI.
        f("_lazy_init", 2, 2, Type::None),
        f("_lazy_create_module", 2, 2, Type::Any),
        f("_lazy_exec_module", 2, 2, Type::None),
        // `_find_spec_from_path(name, path=None)`: the internal helper
        // `pyclbr` calls with the two positional arguments.
        f("_find_spec_from_path", 2, 2, Type::Any),
        // `cache_from_source(path, debug_override=None, *,
        // optimization=None)`: the `__pycache__` `.pyc` path.
        kw(
            "cache_from_source",
            1,
            3,
            Type::Str,
            &["path", "debug_override", "optimization"],
        ),
        // `source_hash(source_bytes)`: the SipHash-1-3 digest a `.pyc` header
        // records.
        f("source_hash", 1, 1, Type::Bytes),
    ],
    constants: &[
        c("LazyLoader", Type::Any),
        // `MAGIC_NUMBER`: the four-byte pyc magic of the running interpreter.
        c("MAGIC_NUMBER", Type::Bytes),
    ],
};
