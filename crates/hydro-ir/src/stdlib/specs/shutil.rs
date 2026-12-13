//! `shutil` stdlib module spec.

use super::super::prelude::*;

/// `shutil`: high-level file operations.
pub static SHUTIL: ModuleSpec = ModuleSpec {
    name: "shutil",
    functions: &[
        // Returns the resolved executable path, or `None` when not found.
        kw("which", 1, 3, Type::Any, &["cmd", "mode", "path"]),
        kw("get_terminal_size", 0, 1, Type::Any, &["fallback"]),
        // `disk_usage(path)`: the `(total, used, free)` usage namedtuple.
        f("disk_usage", 1, 1, Type::Any),
        kw("copyfile", 2, 2, Type::Str, &["src", "dst"]),
        // Streams between file-like objects; the buffer size defaults to
        // shutil's 256 KiB (`length=0`).
        kw("copyfileobj", 2, 3, Type::None, &["fsrc", "fdst", "length"]),
        kw("copy", 2, 2, Type::Str, &["src", "dst"]),
        kw("copy2", 2, 2, Type::Str, &["src", "dst"]),
        // `copytree(src, dst, symlinks=False, ignore=None, copy_function=copy2,
        // ignore_dangling_symlinks=False, dirs_exist_ok=False)`.
        kw(
            "copytree",
            2,
            7,
            Type::Str,
            &[
                "src",
                "dst",
                "symlinks",
                "ignore",
                "copy_function",
                "ignore_dangling_symlinks",
                "dirs_exist_ok",
            ],
        ),
        // `ignore_patterns(*patterns)` returns a callable `(dir, names) -> set`.
        kw("ignore_patterns", 0, 128, Type::Any, &[]),
        kw("ignore_patterns_filter", 3, 3, Type::Any, &[]),
        kw("rmtree", 1, 2, Type::None, &["path", "ignore_errors"]),
        kw("move", 2, 2, Type::Str, &["src", "dst"]),
        f("copymode", 2, 2, Type::None),
        kw(
            "copystat",
            2,
            3,
            Type::None,
            &["src", "dst", "follow_symlinks"],
        ),
        // `make_archive(base_name, format, root_dir=None, base_dir=None,
        // verbose=0, dry_run=0, owner=None, group=None, logger=None)`: writes
        // a zip/tar archive and returns its filename. CPython implements it in
        // Python on top of `tarfile`/`zipfile`; the runtime writes the archive
        // itself, so every parameter has a positional slot the frontend can
        // bind a keyword call into.
        kw(
            "make_archive",
            2,
            9,
            Type::Str,
            &[
                "base_name",
                "format",
                "root_dir",
                "base_dir",
                "verbose",
                "dry_run",
                "owner",
                "group",
                "logger",
            ],
        ),
        // The process-global archive-format registry CPython keeps in
        // `_ARCHIVE_FORMATS`. `register_archive_format` stores the archiver
        // callable with its `(name, value)` extra keyword arguments and the
        // description `get_archive_formats` reports; `make_archive` dispatches
        // to a registered format exactly like to a built-in one.
        kw(
            "register_archive_format",
            2,
            4,
            Type::None,
            &["name", "function", "extra_args", "description"],
        ),
        f("unregister_archive_format", 1, 1, Type::None),
        // A list of `(name, description)` tuples, sorted by name.
        f("get_archive_formats", 0, 0, Type::List),
        // CPython's `unpack_archive(filename, extract_dir=None, format=None)`:
        // the destination defaults to the current directory and the format to
        // the one whose registered extensions claim the filename.
        kw(
            "unpack_archive",
            1,
            3,
            Type::None,
            &["filename", "extract_dir", "format"],
        ),
        // The process-global unpack-format registry CPython keeps in
        // `_UNPACK_FORMATS`; each entry is
        // `(extensions, function, extra_args, description)` and an extension
        // may belong to one format only.
        kw(
            "register_unpack_format",
            2,
            5,
            Type::None,
            &["name", "extensions", "function", "extra_args", "description"],
        ),
        f("unregister_unpack_format", 1, 1, Type::None),
        // A list of `(name, extensions, description)` tuples, sorted by name.
        f("get_unpack_formats", 0, 0, Type::List),
    ],
    // The exception classes CPython defines at module level. `Error` is an
    // `OSError` subclass, `SameFileError` derives from it and `ReadError` is
    // the base of the archive-decoding failures; `ExecError` is a deprecated
    // alias resolved through the module's `__getattr__` in 3.14 and
    // `_GiveupOnFastCopy` is the private signal the copy helpers catch.
    constants: &[
        c("Error", Type::Any),
        c("SameFileError", Type::Any),
        c("RegistryError", Type::Any),
        c("ReadError", Type::Any),
        c("ExecError", Type::Any),
        c("_GiveupOnFastCopy", Type::Any),
        // `shutil.os`: the imported module, observable as `shutil.os is os`.
        c("os", Type::Any),
    ],
};
