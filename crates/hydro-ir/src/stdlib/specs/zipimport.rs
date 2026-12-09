//! `zipimport` stdlib module spec.

use super::super::prelude::*;

/// `zipimport`: the zip-file importer.
///
/// `zipimporter(path)` is the type CPython's `zipimport.py` exports (declared
/// as a callable module entry so construction lowers like any other
/// constructor), and `ZipImportError` the exception it raises. The module also
/// exposes the directory cache and path separators the pure-Python
/// implementation keeps at module scope.
pub static ZIPIMPORT: ModuleSpec = ModuleSpec {
    name: "zipimport",
    functions: &[f("zipimporter", 1, 1, Type::Any)],
    constants: &[
        c("ZipImportError", Type::Any),
        c("_zip_directory_cache", Type::Dict),
        c("path_sep", Type::Str),
        c("alt_path_sep", Type::Str),
        c("__all__", Type::List),
    ],
};

