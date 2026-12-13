//! Supplemental `FunctionSpec` entries owned by `os`.
//!
//! Runtime-only `os` members that the static spec table predates, plus the
//! native method sets of `DirEntry`, `ScandirIterator`, the shared struct
//! sequence methods and `os.popen`'s `_wrap_close`.

use hydro_ir::stdlib;

use crate::modules::{native_keyword_member, native_member};

pub(crate) static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    // `posixpath`/`genericpath` resolve these through `os`; the static `os`
    // table predates them, so the runtime owns their arity.
    ("readlink", native_member("readlink", 1, 2)),
    ("strerror", native_member("strerror", 1, 1)),
    // `os.chmod(path, mode, *, dir_fd=None, follow_symlinks=True)` and
    // `os.mknod(path, mode=0o600, device=0, *, dir_fd=None)`. Keyword
    // arguments are lowered into these positional slots by the compiler, so
    // the runtime spec they are checked against includes the keyword-only
    // names (a raw keyword call is still accepted through `os_call_kw`).
    (
        "chmod",
        native_keyword_member(
            "chmod",
            2,
            4,
            &["path", "mode", "dir_fd", "follow_symlinks"],
        ),
    ),
    (
        "mknod",
        native_keyword_member("mknod", 1, 4, &["path", "mode", "device", "dir_fd"]),
    ),
    // `os.path.splitroot` (CPython 3.14): the POSIX flavour for `os.path` /
    // `posixpath`, and the Windows path grammar for `ntpath`.
    ("splitroot", native_member("splitroot", 1, 1)),
    // `os.unlink(path, *, dir_fd=None)`: the removal is `os.remove`; a
    // non-`None` `dir_fd` is rejected because there is no descriptor-relative
    // lookup, exactly like `os.stat`/`os.lstat`.
    (
        "unlink",
        native_keyword_member("unlink", 1, 2, &["path", "dir_fd"]),
    ),
    // `os.scandir(path='.')`: the static `os` table predates it, so the
    // runtime owns its arity and the `path` keyword slot.
    ("scandir", native_keyword_member("scandir", 0, 1, &["path"])),
    // `os.set_inheritable(fd, inheritable)` / `os.get_inheritable(fd)`: the
    // real `fcntl(F_GETFD/F_SETFD)` descriptor flag, not a table value.
    ("set_inheritable", native_member("set_inheritable", 2, 2)),
    ("get_inheritable", native_member("get_inheritable", 1, 1)),
    // `os.path` helpers `glob`/`tarfile` read on their class bodies or call
    // through the module value. They are absent from the static table.
    ("lexists", native_member("lexists", 1, 1)),
    ("commonpath", native_member("commonpath", 1, 1)),
    ("commonprefix", native_member("commonprefix", 1, 1)),
    (
        "relpath",
        native_keyword_member("relpath", 1, 2, &["path", "start"]),
    ),
    // `os.DirEntry` methods. Keyword calls through `methods::call_kw` reach
    // `call_native_kw` only for a spec with `dynamic_keywords`, and the named
    // `follow_symlinks` slot then binds positionally before `os_call` sees the
    // call.
    (
        "DirEntry.is_dir",
        stdlib::FunctionSpec {
            name: "DirEntry.is_dir",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Bool,
            params: &["self", "follow_symlinks"],
            dynamic_keywords: true,
        },
    ),
    (
        "DirEntry.is_file",
        stdlib::FunctionSpec {
            name: "DirEntry.is_file",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Bool,
            params: &["self", "follow_symlinks"],
            dynamic_keywords: true,
        },
    ),
    (
        "DirEntry.is_symlink",
        stdlib::FunctionSpec {
            name: "DirEntry.is_symlink",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Bool,
            params: &["self"],
            dynamic_keywords: false,
        },
    ),
    (
        "DirEntry.inode",
        stdlib::FunctionSpec {
            name: "DirEntry.inode",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Int,
            params: &["self"],
            dynamic_keywords: false,
        },
    ),
    (
        "DirEntry.stat",
        stdlib::FunctionSpec {
            name: "DirEntry.stat",
            min_args: 1,
            max_args: 2,
            ret: hydro_ir::Type::Any,
            params: &["self", "follow_symlinks"],
            dynamic_keywords: true,
        },
    ),
    (
        "DirEntry.__fspath__",
        stdlib::FunctionSpec {
            name: "DirEntry.__fspath__",
            min_args: 1,
            max_args: 1,
            ret: hydro_ir::Type::Any,
            params: &["self"],
            dynamic_keywords: false,
        },
    ),
    // `os.scandir`'s iterator protocol. `next(it)` cannot reach an
    // `Instance`'s `__next__`, but `iter(it)`/`list(it)`/`for` do (see
    // `iter_new`), which is how `glob`, `shutil` and `pathlib` consume it.
    (
        "ScandirIterator.__enter__",
        native_member("ScandirIterator.__enter__", 1, 1),
    ),
    (
        "ScandirIterator.__exit__",
        native_member("ScandirIterator.__exit__", 4, 4),
    ),
    (
        "ScandirIterator.__iter__",
        native_member("ScandirIterator.__iter__", 1, 1),
    ),
    (
        "ScandirIterator.__next__",
        native_member("ScandirIterator.__next__", 1, 1),
    ),
    (
        "ScandirIterator.close",
        native_member("ScandirIterator.close", 1, 1),
    ),
    // OS members the static table does not list: `getpgid` and the four
    // extended-attribute calls are real libc operations the runtime owns.
    ("getpgid", native_member("getpgid", 1, 1)),
    ("getxattr", native_member("getxattr", 2, 3)),
    ("setxattr", native_member("setxattr", 3, 5)),
    ("listxattr", native_member("listxattr", 1, 2)),
    ("removexattr", native_member("removexattr", 2, 3)),
    // Struct-sequence methods (`os.stat_result`, `os.struct_rusage`,
    // `sys.int_info`). One shared method set; the receiver's class selects
    // the layout.
    (
        "structseq.__init__",
        native_member("structseq.__init__", 1, 3),
    ),
    (
        "structseq.__len__",
        native_member("structseq.__len__", 1, 1),
    ),
    (
        "structseq.__getitem__",
        native_member("structseq.__getitem__", 2, 2),
    ),
    (
        "structseq.__iter__",
        native_member("structseq.__iter__", 1, 1),
    ),
    (
        "structseq.__repr__",
        native_member("structseq.__repr__", 1, 1),
    ),
    (
        "structseq.__eq__",
        native_member("structseq.__eq__", 2, 2),
    ),
    // `os.popen`'s `_wrap_close` surface.
    ("popen.read", native_member("popen.read", 1, 2)),
    ("popen.readline", native_member("popen.readline", 1, 2)),
    ("popen.readlines", native_member("popen.readlines", 1, 2)),
    ("popen.write", native_member("popen.write", 2, 2)),
    ("popen.writelines", native_member("popen.writelines", 2, 2)),
    ("popen.close", native_member("popen.close", 1, 1)),
    ("popen.flush", native_member("popen.flush", 1, 1)),
    ("popen.__enter__", native_member("popen.__enter__", 1, 1)),
    ("popen.__exit__", native_member("popen.__exit__", 4, 4)),
    ("popen.__iter__", native_member("popen.__iter__", 1, 1)),
    ("popen.__next__", native_member("popen.__next__", 1, 1)),
    // `os.environ`'s `_Environ` mapping surface. The receiver is the first
    // argument, exactly like the other native class methods.
    (
        "environ.__getitem__",
        native_member("environ.__getitem__", 2, 2),
    ),
    (
        "environ.__setitem__",
        native_member("environ.__setitem__", 3, 3),
    ),
    (
        "environ.__delitem__",
        native_member("environ.__delitem__", 2, 2),
    ),
    (
        "environ.__contains__",
        native_member("environ.__contains__", 2, 2),
    ),
    ("environ.__iter__", native_member("environ.__iter__", 1, 1)),
    ("environ.__len__", native_member("environ.__len__", 1, 1)),
    ("environ.get", native_member("environ.get", 2, 3)),
    ("environ.keys", native_member("environ.keys", 1, 1)),
    ("environ.values", native_member("environ.values", 1, 1)),
    ("environ.items", native_member("environ.items", 1, 1)),
    ("environ.copy", native_member("environ.copy", 1, 1)),
    ("environ.__repr__", native_member("environ.__repr__", 1, 1)),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
