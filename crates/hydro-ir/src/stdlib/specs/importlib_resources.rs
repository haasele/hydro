//! `importlib.resources` stdlib module spec.

use super::super::prelude::*;

/// `importlib.resources`: filesystem-backed `Traversable` access.
///
/// The `_traversable_*` entries implement the `Traversable` methods of the
/// object returned by `files()`; the receiver is the first argument.
pub static IMPORTLIB_RESOURCES: ModuleSpec = ModuleSpec {
    name: "importlib.resources",
    functions: &[
        kw("files", 1, 1, Type::Any, &["package"]),
        // `as_file(path)`: a context manager yielding a filesystem path. For
        // Hydro's filesystem-backed Traversable the Traversable itself is the
        // context manager (`__enter__` yields its path).
        kw("as_file", 1, 1, Type::Any, &["path"]),
        f("_traversable_init", 2, 2, Type::None),
        f("_traversable_joinpath", 1, usize::MAX, Type::Any),
        f("_traversable_read_text", 1, 3, Type::Str),
        f("_traversable_read_bytes", 1, 1, Type::Bytes),
        f("_traversable_iterdir", 1, 1, Type::List),
        f("_traversable_is_file", 1, 1, Type::Bool),
        f("_traversable_is_dir", 1, 1, Type::Bool),
        f("_traversable_name", 1, 1, Type::Str),
        f("_traversable_fspath", 1, 1, Type::Str),
        f("_traversable_open", 1, 5, Type::Any),
    ],
    constants: &[
        c("Traversable", Type::Any),
        c("ResourceReader", Type::Any),
        c("TraversableResources", Type::Any),
    ],
};
