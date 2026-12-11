//! `os.path` stdlib module spec.

use super::super::prelude::*;

pub(crate) static OS_PATH_FUNCTIONS: [FunctionSpec; 31] = [
        f("join", 0, usize::MAX, Type::Str),
        f("basename", 1, 1, Type::Str),
        f("dirname", 1, 1, Type::Str),
        f("exists", 1, 1, Type::Bool),
        f("isfile", 1, 1, Type::Bool),
        f("isdir", 1, 1, Type::Bool),
        f("isabs", 1, 1, Type::Bool),
        // `getsize(filename)`/`getmtime(filename)`/`getatime(filename)`/
        // `getctime(filename)`: the `os.stat` fields of the path.
        f("getsize", 1, 1, Type::Int),
        f("getmtime", 1, 1, Type::Float),
        f("getatime", 1, 1, Type::Float),
        f("getctime", 1, 1, Type::Float),
        // `islink(path)`: whether the final path component is a symlink.
        f("islink", 1, 1, Type::Bool),
        // `isjunction(path)`: always false on POSIX (junction points are a
        // Windows reparse-point concept).
        f("isjunction", 1, 1, Type::Bool),
        // `samefile(path1, path2)` / `sameopenfile(fd1, fd2)`: device and
        // inode comparison through `stat`/`fstat`, matching `genericpath`'s
        // `samefile`/`sameopenfile` wrappers (`ntpath` shares this table).
        f("samefile", 2, 2, Type::Bool),
        f("sameopenfile", 2, 2, Type::Bool),
        // `samestat(stat1, stat2)`: whether two `stat_result` values describe
        // the same file (shutil's fast-copy decisions use it).
        f("samestat", 2, 2, Type::Bool),
        // `expanduser(path)`: `~`/`~user` expanded against the home directory.
        f("expanduser", 1, 1, Type::Str),
        f("abspath", 1, 1, Type::Str),
        f("splitext", 1, 1, Type::Tuple),
        f("split", 1, 1, Type::Tuple),
        // `normpath` is purely lexical and returns `bytes` for a `bytes`
        // operand, so the result type is dynamic. `splitdrive` always reports
        // an empty drive on POSIX, preserving a `bytes` operand's flavour.
        f("normpath", 1, 1, Type::Any),
        f("splitdrive", 1, 1, Type::Tuple),
        // `splitroot(path)`: the `(drive, root, tail)` triple (3.12+). Bytes
        // operands keep their flavour, so the type is dynamic.
        f("splitroot", 1, 1, Type::Any),
        // `normcase` is the identity on POSIX; `realpath(filename, *,
        // strict=False)` resolves symlinks component by component (the
        // keyword is parsed by the runtime).
        f("normcase", 1, 1, Type::Str),
        kw_dynamic("realpath", 1, 2, Type::Str, &["filename", "strict"]),
        // `expandvars(path)`: `$name`/`${name}` expansion against the
        // environment; str in, str out (bytes in, bytes out).
        f("expandvars", 1, 1, Type::Any),
        // `lexists(path)`: whether the path exists, without following a
        // broken final symlink.
        f("lexists", 1, 1, Type::Bool),
        // `commonpath(paths)`/`commonprefix(paths)`: the result follows the
        // operand flavour (`str` or `bytes`), so the type is dynamic.
        f("commonpath", 1, 1, Type::Any),
        f("commonprefix", 1, 1, Type::Any),
        // `relpath(path, start=os.curdir)`: a relative path; bytes operands
        // return bytes, hence the dynamic result type. `start` binds by name.
        kw("relpath", 1, 2, Type::Any, &["path", "start"]),
        // `ismount(path)`: whether `path` is a mount point.
        f("ismount", 1, 1, Type::Bool),
];

pub(crate) static OS_PATH_CONSTANTS: [ConstantSpec; 8] = [
        // The path-flavour constants, shared with `os` on POSIX.
        c("sep", Type::Str),
        // `altsep` is `None` on POSIX and `/` on Windows.
        c("altsep", Type::Any),
        c("pathsep", Type::Str),
        c("extsep", Type::Str),
        c("curdir", Type::Str),
        c("pardir", Type::Str),
        // `os.path.supports_unicode_filenames`: this POSIX runtime passes
        // filenames through as UTF-8, so the predicate holds.
        c("supports_unicode_filenames", Type::Bool),
        // CPython 3.14's `os.path.ALLOW_MISSING` sentinel: a unique instance
        // used to distinguish "argument omitted" from an explicit `None`.
        c("ALLOW_MISSING", Type::Any),
];

pub static OS_PATH: ModuleSpec = ModuleSpec {
    name: "os.path",
    functions: &OS_PATH_FUNCTIONS,
    constants: &OS_PATH_CONSTANTS,
};
