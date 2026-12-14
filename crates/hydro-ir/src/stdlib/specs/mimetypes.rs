//! `mimetypes` stdlib module spec.

use super::super::prelude::*;

/// `mimetypes`: mapping between filenames and MIME types.
pub static MIMETYPES: ModuleSpec = ModuleSpec {
    name: "mimetypes",
    functions: &[
        kw("guess_type", 1, 2, Type::Tuple, &["url", "strict"]),
        kw(
            "guess_all_extensions",
            1,
            2,
            Type::List,
            &["type", "strict"],
        ),
        kw("guess_extension", 1, 2, Type::Str, &["type", "strict"]),
        kw("add_type", 2, 3, Type::None, &["type", "ext", "strict"]),
        kw("init", 0, 1, Type::None, &["files"]),
        // `guess_file_type(path, *, strict=True)`: MIME type from a path.
        kw("guess_file_type", 1, 2, Type::Tuple, &["path", "strict"]),
        // `read_mime_types(file)`: parse one mime.types file.
        f("read_mime_types", 1, 1, Type::Any),
        // Internal defaults builder and the command-line entry points.
        f("_default_mime_types", 0, 0, Type::None),
        f("_parse_args", 1, 1, Type::Any),
        kw("_main", 0, 1, Type::List, &["args"]),
        // `MimeTypes` instance methods. The class stores a single native
        // function per method name, so the central spec must declare the
        // dotted spelling the class dispatch receives.
        kw(
            "MimeTypes.__init__",
            1,
            3,
            Type::None,
            &["self", "filenames", "strict"],
        ),
        kw(
            "MimeTypes.add_type",
            2,
            4,
            Type::None,
            &["self", "type", "ext", "strict"],
        ),
        kw(
            "MimeTypes.guess_type",
            2,
            3,
            Type::Tuple,
            &["self", "url", "strict"],
        ),
        kw(
            "MimeTypes.guess_file_type",
            2,
            3,
            Type::Tuple,
            &["self", "path", "strict"],
        ),
        kw(
            "MimeTypes.guess_all_extensions",
            2,
            3,
            Type::List,
            &["self", "type", "strict"],
        ),
        kw(
            "MimeTypes.guess_extension",
            2,
            3,
            Type::Str,
            &["self", "type", "strict"],
        ),
        kw(
            "MimeTypes.read",
            2,
            3,
            Type::None,
            &["self", "filename", "strict"],
        ),
        kw(
            "MimeTypes.readfp",
            2,
            3,
            Type::None,
            &["self", "fp", "strict"],
        ),
        kw(
            "MimeTypes.read_windows_registry",
            1,
            2,
            Type::None,
            &["self", "strict"],
        ),
    ],
    constants: &[
        c("types_map", Type::Dict),
        c("common_types", Type::Dict),
        c("encodings_map", Type::Dict),
        c("suffix_map", Type::Dict),
        // `mimetypes.knownfiles`: the standard MIME configuration paths.
        c("knownfiles", Type::List),
        // `inited`: whether `init()` has run; `_db` the parsed database;
        // `MimeTypes` the datastore class; `__all__` the export list.
        c("inited", Type::Bool),
        c("_db", Type::Any),
        c("MimeTypes", Type::Any),
        c("__all__", Type::List),
    ],
};
