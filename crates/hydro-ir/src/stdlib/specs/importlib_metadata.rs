//! `importlib.metadata` stdlib module spec.

use super::super::prelude::*;

/// `importlib.metadata`: installed-distribution metadata from `.dist-info`
/// directories on `sys.path`.
///
/// `distributions` and `entry_points` accept the CPython keyword filters
/// (`name`, `path`, `group`, ...), so their dispatch takes the raw keyword
/// names.
pub static IMPORTLIB_METADATA: ModuleSpec = ModuleSpec {
    name: "importlib.metadata",
    functions: &[
        kw("version", 1, 1, Type::Str, &["distribution_name"]),
        kw("metadata", 1, 1, Type::Any, &["distribution_name"]),
        kw("requires", 1, 1, Type::Any, &["distribution_name"]),
        kw("distribution", 1, 1, Type::Any, &["distribution_name"]),
        // `files(distribution_name)`: the installed files, or `None`.
        kw("files", 1, 1, Type::Any, &["distribution_name"]),
        // `packages_distributions()`: top-level package -> distribution names.
        kw("packages_distributions", 0, 0, Type::Dict, &[]),
        kw_dynamic("distributions", 0, 0, Type::Any, &[]),
        kw_dynamic("entry_points", 0, 0, Type::Any, &[]),
        f("_distribution_read_text", 2, 2, Type::Any),
        f("_entry_point_load", 1, 1, Type::Any),
        f("_package_not_found_str", 1, 1, Type::Str),
    ],
    constants: &[
        c("PackageNotFoundError", Type::Any),
        c("Distribution", Type::Any),
        c("EntryPoint", Type::Any),
        // The `importlib.abc.MetaPathFinder` implementation that discovers
        // installed distributions; imported by `importlib.metadata` users and
        // by `importlib.util.find_spec` shims.
        c("MetadataPathFinder", Type::Any),
    ],
};
