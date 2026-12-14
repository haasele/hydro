//! `os` stdlib module spec.

use super::super::prelude::*;

pub(crate) static OS_FUNCTIONS: [FunctionSpec; 115] = [
        f("getpid", 0, 0, Type::Int),
        f("getppid", 0, 0, Type::Int),
        f("cpu_count", 0, 0, Type::Int),
        // `process_cpu_count()`: CPUs available to this process (affinity).
        f("process_cpu_count", 0, 0, Type::Int),
        // `umask(mask)`: set the process umask and return the previous one.
        f("umask", 1, 1, Type::Int),
        f("getcwd", 0, 0, Type::Str),
        // `getcwdb()`: the current directory as bytes.
        f("getcwdb", 0, 0, Type::Bytes),
        f("chdir", 1, 1, Type::None),
        // Linux glibc device-number helpers used by pandas' terminal checks.
        f("makedev", 2, 2, Type::Int),
        f("major", 1, 1, Type::Int),
        f("minor", 1, 1, Type::Int),
        f("getenv", 1, 2, Type::Any),
        // `os.fspath(path)`: str/bytes pass through, other objects are asked
        // for `__fspath__`. The result is str or bytes, which the runtime
        // reports as the dynamic type.
        kw("fspath", 1, 1, Type::Any, &["path"]),
        f("fork", 0, 0, Type::Int),
        // `getpgrp()`: the process group of the current process.
        f("getpgrp", 0, 0, Type::Int),
        // `wait3(options)` / `wait4(pid, options)`: wait for any child / one
        // child and report `(pid, status, rusage)`.
        f("wait3", 1, 1, Type::Tuple),
        f("wait4", 2, 2, Type::Tuple),
        f("waitpid", 2, 2, Type::Tuple),
        // `waitstatus_to_exitcode(status)`: decodes a `waitpid` status into an
        // exit code (negative for a signal). An invalid status raises
        // `ValueError`, like CPython.
        f("waitstatus_to_exitcode", 1, 1, Type::Int),
        // `os.kill(pid, sig)`: sends `sig` to `pid` (signal 0 only checks
        // whether the process exists). Both parameters are positional-only.
        f("kill", 2, 2, Type::None),
        f("_exit", 1, 1, Type::None),
        f("remove", 1, 1, Type::None),
        // `unlink(path)`: the file-removal spelling. The runtime additionally
        // accepts `dir_fd` through its supplemental member spec, but only the
        // portable single-argument form is declared here.
        f("unlink", 1, 1, Type::None),
        // `rename(src, dst)` and `replace(src, dst)`: both are `rename(2)`, so
        // an existing destination is replaced atomically. Every parameter is
        // positional-only in CPython's C implementation.
        f("rename", 2, 2, Type::None),
        f("replace", 2, 2, Type::None),
        // `symlink(src, dst, target_is_directory=False, *, dir_fd=None)` and
        // `link(src, dst, *, src_dir_fd=None, dst_dir_fd=None,
        // follow_symlinks=True)`: POSIX link creation. The Windows-only
        // `target_is_directory` slot is accepted and ignored on POSIX.
        kw(
            "symlink",
            2,
            3,
            Type::None,
            &["src", "dst", "target_is_directory"],
        ),
        kw("link", 2, 2, Type::None, &["src", "dst"]),
        f("access", 2, 2, Type::Bool),
        // `os.urandom(n)`: `n` bytes from the OS entropy source.
        f("urandom", 1, 1, Type::Bytes),
        // `os.stat(path, *, dir_fd=None, follow_symlinks=True)`: an
        // `os.stat_result`-shaped namespace with the documented attributes.
        kw(
            "stat",
            1,
            3,
            Type::Any,
            &["path", "dir_fd", "follow_symlinks"],
        ),
        // `os.lstat(path, *, dir_fd=None)`: `stat` without following the final
        // symbolic link. `dir_fd` is declared so keyword calls bind, but the
        // runtime rejects anything except `None` (there is no descriptor-
        // relative lookup).
        kw("lstat", 1, 2, Type::Any, &["path", "dir_fd"]),
        // `os.statvfs(path)`: filesystem statistics as an
        // `os.statvfs_result`-shaped namespace.
        f("statvfs", 1, 1, Type::Any),
        f("sysconf", 1, 1, Type::Int),
        f("getloadavg", 0, 0, Type::Tuple),
        // `os.uname()`: the POSIX identity as a `uname_result`-shaped value
        // with `sysname`/`nodename`/`release`/`version`/`machine`.
        f("uname", 0, 0, Type::Any),
        // `os.get_terminal_size(fd=1)`: a `(columns, lines)`-style namespace.
        kw("get_terminal_size", 0, 1, Type::Any, &["fd"]),
        // `os.open(path, flags, mode=0o777)` returns the new descriptor.
        f("open", 2, 3, Type::Int),
        f("dup", 1, 1, Type::Int),
        // `dup2(fd, fd2, inheritable=True)`: the optional `inheritable`
        // argument is accepted positionally and by name, as in CPython.
        kw("dup2", 2, 3, Type::Int, &["fd", "fd2", "inheritable"]),
        // `os.pipe()`: the `(read_fd, write_fd)` pair.
        f("pipe", 0, 0, Type::Tuple),
        kw_dynamic("register_at_fork", 0, usize::MAX, Type::None, &[]),
        // `os.putenv(name, value, /)` and `os.unsetenv(name, /)`: both are
        // C-level functions in CPython, so their arguments are positional-only
        // and may be str or bytes.
        f("putenv", 2, 2, Type::None),
        f("unsetenv", 1, 1, Type::None),
        // `os.listdir(path=None)`: `path` may be passed by name (CPython's
        // `os.listdir` is a Python wrapper) and `None` means the current
        // directory. Keyword-dynamic so the runtime can bind `path=` instead
        // of rejecting the call when it is not first.
        kw_dynamic("listdir", 0, 1, Type::List, &["path"]),
        // `os.makedirs(name, mode=0o777, exist_ok=False)`: recursive directory
        // creation. `exist_ok` tolerates only an existing directory.
        kw("makedirs", 1, 3, Type::None, &["name", "mode", "exist_ok"]),
        // `os.mkdir(path, mode=0o777, *, dir_fd=None)`: a single directory
        // level, created through `mkdir(2)` so `mode` is honoured.
        kw("mkdir", 1, 3, Type::None, &["path", "mode", "dir_fd"]),
        // `mkfifo(path, mode=0o666, *, dir_fd=None)`: create a FIFO.
        kw("mkfifo", 1, 3, Type::None, &["path", "mode", "dir_fd"]),
        // `popen(cmd, mode='r', buffering=-1)`: a file object connected to a
        // child shell command.
        kw("popen", 1, 3, Type::Any, &["cmd", "mode", "buffering"]),
        // `os.rmdir(path, *, dir_fd=None)`: remove one empty directory.
        // `dir_fd` binds into the second positional slot; only `None` is
        // accepted (Hydro has no descriptor-relative path lookup).
        kw("rmdir", 1, 2, Type::None, &["path", "dir_fd"]),
        // `chmod(path, mode, *, dir_fd=None, follow_symlinks=True)` and
        // `mknod(path, mode=0o600, device=0, *, dir_fd=None)`: the keyword-only
        // options keep positional slots for the frontend binder; the runtime
        // accepts them at those slots (`dir_fd` must be `None`).
        kw(
            "chmod",
            1,
            4,
            Type::None,
            &["path", "mode", "dir_fd", "follow_symlinks"],
        ),
        kw(
            "mknod",
            1,
            4,
            Type::None,
            &["path", "mode", "device", "dir_fd"],
        ),
        // `chown(path, uid, gid, *, dir_fd=None, follow_symlinks=True)`.
        kw(
            "chown",
            3,
            5,
            Type::None,
            &["path", "uid", "gid", "dir_fd", "follow_symlinks"],
        ),
        // `utime(path, times=None, *, ns=None, dir_fd=None,
        // follow_symlinks=True)`.
        kw(
            "utime",
            1,
            5,
            Type::None,
            &["path", "times", "ns", "dir_fd", "follow_symlinks"],
        ),
        // `fsync(fd)`: flush a descriptor to stable storage; `fdatasync(fd)`.
        f("fsync", 1, 1, Type::None),
        f("fdatasync", 1, 1, Type::None),
        // `sched_getaffinity(pid)`: the CPU set as a `set[int]`.
        f("sched_getaffinity", 1, 1, Type::Set),
        // `os.system(command)`: runs a shell command and returns its wait
        // status.
        f("system", 1, 1, Type::Any),
        // `fsencode`/`fsdecode`: UTF-8 encoding under the surrogateescape
        // error handler; the result is `bytes` and `str` respectively.
        f("fsencode", 1, 1, Type::Any),
        f("fsdecode", 1, 1, Type::Any),
        // Process credentials; every one is positional-only in CPython.
        f("getuid", 0, 0, Type::Int),
        f("geteuid", 0, 0, Type::Int),
        f("getgid", 0, 0, Type::Int),
        f("getegid", 0, 0, Type::Int),
        // `os.times()`: the process, children and elapsed times as a
        // `times_result` struct sequence.
        f("times", 0, 0, Type::Any),
        // The shared struct-sequence replacement hook (`copy.replace`). It
        // receives the instance positionally and the field names as keywords.
        kw_dynamic("structseq.__replace__", 1, 1, Type::Any, &[]),
        // `times_result(sequence)` / `times_result(user, system,
        // children_user, children_system, elapsed)`: the receiver plus either
        // one sequence or the five values.
        f("times_result.__init__", 1, 6, Type::Any),
        // `abort()`: terminate the process immediately.
        f("abort", 0, 0, Type::None),
        // `getenvb(name, default=None)`: a raw-bytes environment lookup.
        kw("getenvb", 1, 2, Type::Any, &["name", "default"]),
        // `os.close(fd)` and `os.fstat(fd)`: the latter returns an
        // `os.stat_result`-shaped namespace.
        f("close", 1, 1, Type::None),
        // `closerange(fd_low, fd_high, /)`: close every descriptor in
        // `[fd_low, fd_high)`, ignoring `EBADF`. C-level in CPython, so both
        // parameters are positional-only.
        f("closerange", 2, 2, Type::None),
        f("fstat", 1, 1, Type::Any),
        // `isatty(fd)`/`read(fd, n)`/`write(fd, data)`: descriptor-level
        // queries and I/O. Every parameter of these C-level functions is
        // positional-only, so no keyword names are declared.
        f("isatty", 1, 1, Type::Bool),
        f("read", 2, 2, Type::Bytes),
        f("write", 2, 2, Type::Int),
        // `fdopen(fd, mode='r', buffering=-1, encoding=None, errors=None,
        // newline=None, closefd=True, opener=None)`: CPython's Python-level
        // wrapper exposes all eight names. The runtime consumes the first
        // three and ignores the rest, which stay declared so call sites bind.
        kw(
            "fdopen",
            1,
            8,
            Type::Any,
            &[
                "fd",
                "mode",
                "buffering",
                "encoding",
                "errors",
                "newline",
                "closefd",
                "opener",
            ],
        ),
        // `readlink(path, *, dir_fd=None)`: the link target. `dir_fd` has a
        // positional slot for the frontend binder; the runtime accepts it at
        // that slot but only supports `None` (no descriptor-relative lookup).
        kw("readlink", 1, 2, Type::Any, &["path", "dir_fd"]),
        // `strerror(code)`: the system message for an errno value.
        f("strerror", 1, 1, Type::Str),
        // `scandir(path='.')`: an iterator of `os.DirEntry` values. The
        // argument may be passed by name (CPython's wrapper is Python code).
        kw("scandir", 0, 1, Type::Any, &["path"]),
        // Descriptor inheritance flags.
        // `lseek(fd, offset, whence)`: the descriptor's new absolute offset.
        f("lseek", 3, 3, Type::Int),
        // `openpty()`: the `(master, slave)` pseudo-terminal pair.
        f("openpty", 0, 0, Type::Tuple),
        // `setsid()`: create a session and return its id.
        f("setsid", 0, 0, Type::Int),
        f("login_tty", 1, 1, Type::None),
        // `get_blocking(fd)` / `readinto(fd, buffer[, n])`.
        f("get_blocking", 1, 1, Type::Bool),
        f("set_blocking", 2, 2, Type::None),
        f("readinto", 2, 3, Type::Int),
        f("ftruncate", 2, 2, Type::None),
        // `device_encoding(fd)`: the locale encoding for a terminal, else None.
        f("device_encoding", 1, 1, Type::Any),
        // `execlp(file, arg0, *args)`: replaces the process image.
        f("execlp", 2, usize::MAX, Type::Any),
        // `os.spawnl(mode, path, arg0, *args)`: the spawn(3) spelling used by
        // `tempfile`'s isolation tests. `P_WAIT`/`P_NOWAIT` select blocking
        // or asynchronous execution.
        f("spawnl", 2, usize::MAX, Type::Int),
        // `os.lchmod(path, mode)`: Linux has no `lchmod(2)`; the runtime
        // reports `NotImplementedError` like CPython when the platform lacks
        // it, but the name exists for `hasattr` checks.
        f("lchmod", 2, 2, Type::None),
        // `os.sendfile(out, in, offset, count)`: zero-copy file transfer.
        f("sendfile", 3, 4, Type::Int),
        // `os.pathconf(path, name)`: a POSIX path configuration value.
        f("pathconf", 2, 2, Type::Int),
        // CPython's 3.14 C fast paths are also exposed on `posix`; `os.path`
        // calls them through the alias and `test_posixpath` asserts identity.
        f("_path_splitroot_ex", 1, 1, Type::Any),
        f("_path_normpath", 1, 1, Type::Any),
        f("forkpty", 0, 0, Type::Tuple),
        // `walk(top, topdown=True, onerror=None, followlinks=False)`: directory
        // entries as a materialised list of `(path, dirnames, filenames)`
        // triples.
        kw(
            "walk",
            1,
            4,
            Type::List,
            &["top", "topdown", "onerror", "followlinks"],
        ),
        f("set_inheritable", 2, 2, Type::None),
        f("get_inheritable", 1, 1, Type::Bool),
        // `getpgid(pid)`: the process group of another process. CPython
        // accepts `pid` by name.
        kw("getpgid", 1, 1, Type::Int, &["pid"]),
        // `getsid(pid)`: the session id of another process (`0` is the
        // caller), and `getgroups()`: the supplementary group ids.
        f("getsid", 1, 1, Type::Int),
        f("getgroups", 0, 0, Type::List),
        // `listdrives()`: the drives known to the platform (empty on POSIX).
        f("listdrives", 0, 0, Type::List),
        // Extended attributes. `follow_symlinks` is keyword-only in CPython,
        // but the binder keeps one positional slot per declared name;
        // `setxattr`'s `flags` slot precedes it, exactly as CPython's
        // generated clinic signature lays the arguments out.
        kw(
            "getxattr",
            2,
            3,
            Type::Bytes,
            &["path", "attribute", "follow_symlinks"],
        ),
        kw(
            "setxattr",
            3,
            5,
            Type::None,
            &["path", "attribute", "value", "flags", "follow_symlinks"],
        ),
        kw("listxattr", 0, 2, Type::List, &["path", "follow_symlinks"]),
        kw(
            "removexattr",
            2,
            3,
            Type::None,
            &["path", "attribute", "follow_symlinks"],
        ),
        // `get_exec_path(env=None)`: the executable search directories.
        kw("get_exec_path", 0, 1, Type::List, &["env"]),
        // `confstr(name)`: a C library configuration string.
        f("confstr", 1, 1, Type::Str),
        // Wait-status classification helpers.
        f("WIFSTOPPED", 1, 1, Type::Bool),
        f("WSTOPSIG", 1, 1, Type::Int),
        f("WIFEXITED", 1, 1, Type::Bool),
        f("WEXITSTATUS", 1, 1, Type::Int),
        f("WIFSIGNALED", 1, 1, Type::Bool),
        f("WTERMSIG", 1, 1, Type::Int),
        // `posix_spawn(path, argv, env, *, ...)`: the pid of the new process.
        kw(
            "posix_spawn",
            3,
            10,
            Type::Int,
            &[
                "path",
                "argv",
                "env",
                "file_actions",
                "setpgroup",
                "resetids",
                "setsid",
                "setsigmask",
                "setsigdef",
                "scheduler",
            ],
        ),
];

pub(crate) static OS_CONSTANTS: [ConstantSpec; 78] = [
        c("name", Type::Str),
        c("sep", Type::Str),
        c("pathsep", Type::Str),
        c("curdir", Type::Str),
        c("pardir", Type::Str),
        c("environ", Type::Dict),
        // `environb`: the same mapping with raw `bytes` keys and values.
        c("environb", Type::Dict),
        // `os._Environ`: the class of `os.environ` (rich's pretty printer keys
        // its brace table by it).
        c("_Environ", Type::Any),
        c("PathLike", Type::Any),
        // `os.scandir` result types: `DirEntry` (imported by test_genericalias)
        // and the iterator class returned by `scandir()`.
        c("DirEntry", Type::Any),
        c("ScandirIterator", Type::Any),
        c("devnull", Type::Str),
        c("linesep", Type::Str),
        c("O_BINARY", Type::Int),
        // `altsep` is `None` on POSIX; `defpath` is the default executable
        // search path.
        c("altsep", Type::Any),
        c("defpath", Type::Str),
        // `os.extsep`: the extension separator (`.`), and the seek whence
        // values shared with `io`.
        c("extsep", Type::Str),
        c("SEEK_SET", Type::Int),
        c("SEEK_CUR", Type::Int),
        c("SEEK_END", Type::Int),
        c("SEEK_DATA", Type::Int),
        c("SEEK_HOLE", Type::Int),
        // `os.WNOHANG`: the non-blocking flag for the `waitpid` family.
        c("WNOHANG", Type::Int),
        // `posix_spawn` file-action tags.
        c("POSIX_SPAWN_OPEN", Type::Int),
        c("POSIX_SPAWN_CLOSE", Type::Int),
        c("POSIX_SPAWN_DUP2", Type::Int),
        c("POSIX_SPAWN_CLOSEFROM", Type::Int),
        c("F_OK", Type::Int),
        c("X_OK", Type::Int),
        c("W_OK", Type::Int),
        c("R_OK", Type::Int),
        // `<sysexits.h>` exit codes.
        c("EX_OK", Type::Int),
        c("EX_USAGE", Type::Int),
        c("EX_DATAERR", Type::Int),
        c("EX_NOINPUT", Type::Int),
        c("EX_NOUSER", Type::Int),
        c("EX_NOHOST", Type::Int),
        c("EX_UNAVAILABLE", Type::Int),
        c("EX_SOFTWARE", Type::Int),
        c("EX_OSERR", Type::Int),
        c("EX_OSFILE", Type::Int),
        c("EX_CANTCREAT", Type::Int),
        c("EX_IOERR", Type::Int),
        c("EX_TEMPFAIL", Type::Int),
        c("EX_PROTOCOL", Type::Int),
        c("EX_NOPERM", Type::Int),
        c("EX_CONFIG", Type::Int),
        // `os.open` flags.
        c("O_RDONLY", Type::Int),
        c("O_WRONLY", Type::Int),
        c("O_RDWR", Type::Int),
        c("O_CREAT", Type::Int),
        c("O_TRUNC", Type::Int),
        c("O_APPEND", Type::Int),
        c("O_CLOEXEC", Type::Int),
        c("O_NOCTTY", Type::Int),
        // The remaining `os.open` flags.
        c("O_EXCL", Type::Int),
        c("O_NOFOLLOW", Type::Int),
        c("O_DIRECTORY", Type::Int),
        c("O_SYNC", Type::Int),
        c("O_DSYNC", Type::Int),
        c("O_ASYNC", Type::Int),
        c("O_NONBLOCK", Type::Int),
        c("O_NDELAY", Type::Int),
        c("O_ACCMODE", Type::Int),
        // Large-file offsets (always enabled on 64-bit Linux).
        c("O_LARGEFILE", Type::Int),
        // The `os.stat` result type and the `dir_fd`/fd/`follow_symlinks`
        // support sets CPython derives from `os.supports_*`.
        c("stat_result", Type::Any),
        // `os.DirEntry`: the scandir entry type.
        // `os.times()` returns the five-field `times_result` struct sequence.
        c("times_result", Type::Any),
        c("statvfs_result", Type::Any),
        // `os.pathconf_names`: name -> number mapping for `pathconf`.
        c("pathconf_names", Type::Any),
        // `posix._COPYFILE_DATA`: the `sendfile`-backed fastcopy flag.
        c("_COPYFILE_DATA", Type::Int),
        // `spawn(3)` wait/overlay modes.
        c("P_WAIT", Type::Int),
        c("P_NOWAIT", Type::Int),
        c("P_NOWAITO", Type::Int),
        c("supports_dir_fd", Type::Set),
        c("supports_fd", Type::Set),
        c("supports_follow_symlinks", Type::Set),
        c("supports_effective_ids", Type::Set),
        // `supports_bytes_environ`: whether `os.environb` exists. True on
        // POSIX, False on Windows.
        c("supports_bytes_environ", Type::Bool),
];

pub static OS: ModuleSpec = ModuleSpec {
    name: "os",
    functions: &OS_FUNCTIONS,
    constants: &OS_CONSTANTS,
};

#[cfg(test)]
mod tests {
    use crate::stdlib::*;

#[test]
    fn os_environment_and_listdir_specs_are_registered() {
        for (name, arity) in [("putenv", 2), ("unsetenv", 1)] {
            let spec = function("os", name).expect(name);
            assert_eq!((spec.min_args, spec.max_args), (arity, arity), "{name}");
            assert_eq!(spec.ret, Type::None, "{name}");
            assert!(spec.params.is_empty(), "{name} is positional-only");
        }
        let listdir = function("os", "listdir").expect("os.listdir");
        assert_eq!(
            (listdir.min_args, listdir.max_args, listdir.ret),
            (0, 1, Type::List)
        );
        assert_eq!(listdir.params, &["path"][..]);
        assert!(
            listdir.dynamic_keywords,
            "listdir(path=...) is accepted by CPython's Python wrapper"
        );
    }

    #[test]
    fn os_closerange_spec_is_positional_only() {
        let closerange = function("os", "closerange").expect("os.closerange");
        assert_eq!(
            (closerange.min_args, closerange.max_args, closerange.ret),
            (2, 2, Type::None)
        );
        assert!(
            closerange.params.is_empty(),
            "os.closerange is a C-level function with positional-only parameters"
        );
    }

    #[test]
    fn os_replace_shares_the_rename_signature() {
        let rename = function("os", "rename").expect("os.rename");
        let replace = function("os", "replace").expect("os.replace");
        assert_eq!(
            (replace.min_args, replace.max_args, replace.ret),
            (rename.min_args, rename.max_args, rename.ret)
        );
        assert!(replace.params.is_empty(), "os.replace is positional-only");
    }

    #[test]
    fn os_times_and_times_result_specs_are_registered() {
        let times = function("os", "times").expect("os.times");
        assert_eq!((times.min_args, times.max_args), (0, 0));
        assert_eq!(times.ret, Type::Any);
        assert!(times.params.is_empty(), "times() is positional-only");
        assert_eq!(
            constant("os", "times_result").expect("os.times_result").ty,
            Type::Any
        );
    }
}
