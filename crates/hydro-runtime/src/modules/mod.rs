//! Native implementations for the builtin modules declared in
//! `hydro_ir::stdlib`.
//!
//! The central spec is the single source of truth for names, arities and
//! result types. `hydro_module_call` dispatches a direct `module.function(...)`
//! call, `hydro_module_get` materialises constants and native function values,
//! and [`call_native`] handles calls through a native function value
//! (including `map`/`filter`/`functools.reduce` callbacks).
//!
//! All fallible paths report a pending exception and return the `None` dummy
//! value; no user input can panic.
//!
//! Reference counts are not part of the object model: the collector is a
//! tracing garbage collector, so ownership is never tracked per object.
//! `sys.getrefcount` reports two references (the value's stored reference plus
//! the reference the call's argument slot holds) — CPython's count for a
//! singly referenced object — rather than inventing a count; see
//! `sys_getrefcount` for the exact contract and why CPython consumers such as
//! pandas' copy-on-write guards stay on their safe path with it.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hydro_ir::stdlib;
use hydro_ir::{PYTHON_ABI_TAG, PYTHON_VERSION, PYTHON_VERSION_STRING};
use num_bigint::{BigInt, Sign};
use num_traits::{One, Signed, ToPrimitive, Zero};

use crate::core::globals;

pub(crate) mod extension;
// Generated registry for directory-owned modules (`modules/*/module.toml`);
// see `registry.rs` and `build.rs`.
mod registry;
// Re-export the directory-owned module trees so existing intra-crate paths
// (`crate::modules::<name>::...`) keep resolving while modules migrate. The
// registry remains their only declaration site.
#[allow(unused_imports)] // used by migrated modules and cross-module paths
pub(crate) use registry::*;
pub(crate) mod unittest_assertions;

// Shared helper engines used by several directory modules (see helpers/).
pub(crate) mod helpers;
#[allow(unused_imports)]
pub(crate) use helpers::numeric::*;
#[allow(unused_imports)]
pub(crate) use helpers::oserr::*;
#[allow(unused_imports)]
pub(crate) use helpers::paths::*;
#[allow(unused_imports)]
pub(crate) use helpers::platform::*;
#[allow(unused_imports)]
pub(crate) use helpers::platform_uname::*;
#[allow(unused_imports)]
pub(crate) use helpers::structseq::*;
// Compatibility re-exports for callers outside the owning directory; these
// shrink as call sites migrate to `crate::modules::<dir>::...`.
#[allow(unused_imports)]
pub(crate) use _thread::{after_fork_child, join_spawned, spawn_thread, threading_thread_base};
#[allow(unused_imports)]
pub(crate) use codecs::{codecs_codecinfo_class, codecs_codecinfo_new};
#[allow(unused_imports)]
pub(crate) use collections::collections_abc_module;
#[allow(unused_imports)]
pub(crate) use contextlib::{contextmanager_run, std_stream_constant};
#[allow(unused_imports)]
pub(crate) use importlib_machinery::importlib_bootstrap_external_module;
#[allow(unused_imports)]
pub(crate) use io::{io_file_class, io_open, parse_mode};
#[allow(unused_imports)]
pub(crate) use json::json_call;
#[allow(unused_imports)]
pub(crate) use math::floor_sqrt_int;
#[allow(unused_imports)]
pub(crate) use pathlib::pathlib_instantiate;
#[allow(unused_imports)]
pub(crate) use random::random_method;
#[allow(unused_imports)]
pub(crate) use sys::{python_hexversion, recursion_limit};
pub(crate) use threading::THREAD_STACK_SIZE;
#[allow(unused_imports)]
pub(crate) use time::time_call;

use crate::container;
use crate::exc::{
    self, ATTRIBUTE_ERROR, INDEX_ERROR, LOOKUP_ERROR, NOT_IMPLEMENTED_ERROR, OS_ERROR,
    OVERFLOW_ERROR, RECURSION_ERROR, RUNTIME_ERROR, STOP_ITERATION, TYPE_ERROR, VALUE_ERROR,
};
use crate::heap;
use crate::iter;
use crate::ops;
use crate::process;
use crate::serialize;
use crate::value::{self, Num, FALSE, NONE, TRUE};

/// Maximum length accepted for an ABI name buffer (`isize::MAX` keeps the
/// slice representable).
const MAX_NAME_LEN: usize = isize::MAX as usize;

/// Maximum argument count whose byte length still fits in `isize`.
const MAX_ARGS: usize = MAX_NAME_LEN / std::mem::size_of::<i64>();

/// Borrows a UTF-8 name from the ABI buffer without allocating. `NULL`, empty,
/// over-long and non-UTF-8 buffers decode to `None`; those are error paths,
/// where callers fall back to [`decode_name`] to preserve the historical lossy
/// rendering.
fn name_str<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    if ptr.is_null() || len == 0 || len > MAX_NAME_LEN {
        return None;
    }
    // SAFETY: ABI contract: `ptr..ptr+len` is readable; length checked above.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).ok()
}

/// Copies a UTF-8 name from the ABI buffer. `NULL`, empty and over-long
/// buffers decode to the empty string, which then fails the module lookup.
/// Only used on error paths; hot paths borrow through [`name_str`].
fn decode_name(ptr: *const u8, len: usize) -> String {
    if ptr.is_null() || len == 0 || len > MAX_NAME_LEN {
        return String::new();
    }
    // SAFETY: ABI contract: `ptr..ptr+len` is readable; length checked above.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// One resolved native call. Names identify the call-site buffers by
/// pointer/length pair; the byte comparison in [`NativeCache::lookup`]
/// rechecks the contents so a recycled pointer with different text cannot
/// produce a false hit.
#[derive(Clone, Copy)]
struct NativeCacheEntry {
    module_ptr: usize,
    module_len: usize,
    function_ptr: usize,
    function_len: usize,
    /// Interned from `ModuleSpec::name`; never allocated per call.
    module: &'static str,
    /// Interned from `FunctionSpec::name`; never allocated per call.
    function: &'static str,
    spec: &'static stdlib::FunctionSpec,
}

const NATIVE_CACHE_SIZE: usize = 8;

/// Bounded FIFO cache of resolved native calls. Resolving a name scans the
/// central spec table; repeated `module.function(...)` call sites instead pay
/// a pointer/length probe plus a byte comparison and reuse the interned names.
struct NativeCache {
    entries: [Option<NativeCacheEntry>; NATIVE_CACHE_SIZE],
    next: usize,
    #[cfg(test)]
    hits: usize,
}

thread_local! {
    static NATIVE_CACHE: RefCell<NativeCache> = const {
        RefCell::new(NativeCache {
            entries: [None; NATIVE_CACHE_SIZE],
            next: 0,
            #[cfg(test)]
            hits: 0,
        })
    };
}

impl NativeCache {
    fn lookup(
        &mut self,
        module_ptr: usize,
        module_len: usize,
        module: &str,
        function_ptr: usize,
        function_len: usize,
        function: &str,
    ) -> Option<NativeCacheEntry> {
        let entry = self.entries.iter().flatten().copied().find(|entry| {
            entry.module_ptr == module_ptr
                && entry.module_len == module_len
                && entry.function_ptr == function_ptr
                && entry.function_len == function_len
                && entry.module.as_bytes() == module.as_bytes()
                && entry.function.as_bytes() == function.as_bytes()
        });
        #[cfg(test)]
        if entry.is_some() {
            self.hits += 1;
        }
        entry
    }

    fn insert(&mut self, entry: NativeCacheEntry) {
        self.entries[self.next] = Some(entry);
        self.next += 1;
        if self.next == NATIVE_CACHE_SIZE {
            self.next = 0;
        }
    }
}

/// Arity-only spec for a native method value (`OrderedDict.move_to_end`,
/// `_singledispatchmethod_get.__init__`) that is not a Python-visible module
/// function but whose `FunctionBody::Native` name must resolve.
const fn native_member(
    name: &'static str,
    min_args: usize,
    max_args: usize,
) -> stdlib::FunctionSpec {
    native_member_ret(name, min_args, max_args, hydro_ir::Type::Any)
}

/// [`native_member`] with an explicit result type.
const fn native_member_ret(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    ret: hydro_ir::Type,
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret,
        params: &[],
        dynamic_keywords: false,
    }
}

/// [`native_member_ret`] with named parameters, so the runtime keyword binder
/// can move a named argument into its positional slot.
const fn native_keyword_member(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    params: &'static [&'static str],
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords: false,
    }
}

/// [`native_member`] with named parameters and dynamic keyword passthrough
/// (the keyword binder fills the slots; remaining names reach the module's
/// keyword dispatcher).
const fn native_dynamic_member(
    name: &'static str,
    min_args: usize,
    max_args: usize,
    params: &'static [&'static str],
) -> stdlib::FunctionSpec {
    stdlib::FunctionSpec {
        name,
        min_args,
        max_args,
        ret: hydro_ir::Type::Any,
        params,
        dynamic_keywords: true,
    }
}

/// Runtime-only module functions that the static spec table predates.
///
/// They live on the same modules and use the same arity validation as the
/// static table; the frontend has an identical table so call sites bind the
/// parameters by name. `types.CellType` is exposed as a callable (its value is
/// the cached native class) and `builtins.eval`/`exec` are the builtin
/// implementations.
static SUPPLEMENTAL_FUNCTIONS: &[(&str, stdlib::FunctionSpec)] = &[
    // `types.CodeType.__init__`: CPython exposes it as a wrapper descriptor.
    // `unittest/mock.py` inspects it at import time; the callable itself is a
    // native no-op (`builtins_dispatch`), so the spec exists only to give
    // `inspect.signature` a parameter list.
    // Native methods of `_struct.Struct`. The native values carry these
    // dotted names (`FunctionBody::Native`), so the central table must know
    // them even though they are not Python-visible module functions.
    // Native methods of `abc.ABCMeta`. A metaclass method is reached through a
    // class (`Number.register(int)`), so the class is the first argument and
    // the name is not a Python-visible module member.
    // Native methods of `io.IncrementalNewlineDecoder`: the universal-newline
    // codec wrapper (its `decode` takes the optional `final` keyword). Like
    // the other stream methods it is only reachable through the class
    // namespace, so the table carries just the arity spec.
    // Native methods of the in-memory streams. They are not Python-visible
    // module members; the class namespace holds the function values and the
    // central table validates their arity (the receiver counts as the first
    // argument, like any bound method).
    // Native methods of `io.TextIOWrapper`. The wrapper is a class instance,
    // so its method values dispatch through this table like the in-memory
    // stream methods above.
    // Native methods of `collections.OrderedDict`. The values carry
    // `FunctionBody::Native` names like `OrderedDict.move_to_end`, so this
    // table must resolve them even though they are not module functions.
    // Native methods of `collections.Counter`. Like `OrderedDict`, the values
    // carry `FunctionBody::Native` names, so each one needs an arity spec.
    // Native methods of the `functools._singledispatchmethod_get` class.
    // Native methods of the `time.struct_time` class. The spec `name` must be
    // the internal dispatch name (dispatch receives `spec.name`), exactly like
    // the `_datetime_*` entries. `__init__` may be called with only `self` so
    // the constructor can report CPython's missing-sequence TypeError itself.
    // Methods of the cached `functools.cmp_to_key` wrapper class.
    ("functools._cmp_key_lt", native_member("_cmp_key_lt", 2, 2)),
    ("functools._cmp_key_gt", native_member("_cmp_key_gt", 2, 2)),
    ("functools._cmp_key_le", native_member("_cmp_key_le", 2, 2)),
    ("functools._cmp_key_ge", native_member("_cmp_key_ge", 2, 2)),
    ("functools._cmp_key_eq", native_member("_cmp_key_eq", 2, 2)),
    // `sys.monitoring` tool surface. Hydro never emits instrumentation events;
    // the calls below only maintain the observable registry CPython exposes so
    // importers such as `bdb` can be constructed.
    // `sys._current_frames()`: a `{thread_ident: frame}` mapping. The runtime
    // only observes the calling thread's chain (see `exc::current_frames`), so
    // the spec exists to give the name a declared arity and a dict result
    // instead of a dynamic attribute read.
    // `pickle.Pickler`'s instance methods. The class value lives in this
    // module; the methods take `self` plus their declared argument. The
    // constructor and `persistent_id` declare their parameter names so a
    // user subclass can bind keyword arguments the way CPython's pure-Python
    // `_Pickler` does.
    // `pickle.Unpickler`/`pickle._Unpickler`: the streaming reader's methods
    // and the CPython-compatible constructor. `__init__` accepts the
    // keyword-only options by name; `find_class` and `persistent_load` are the
    // subclass hooks pandas overrides and calls through `super()`.
    // `collections.UserDict`'s native method bodies. The class table names
    // them `UserDict.<method>`; `collections::call` strips the prefix.
    // `csv.Sniffer.sniff(sample, delimiters=None)` is the class method value
    // installed on the cached `Sniffer` class; `csv_call` dispatches it. The
    // receiver is the first argument, like every native class method.
    // `array.array`'s native method bodies. The class table names them
    // `array.<method>`; `array_mod::call` dispatches them.
    ("array.append", native_member("array.append", 2, 2)),
    // `posixpath`/`genericpath` resolve these through `os`; the static `os`
    // table predates them, so the runtime owns their arity.
    ("os.readlink", native_member("readlink", 1, 2)),
    ("os.strerror", native_member("strerror", 1, 1)),
    // `os.chmod(path, mode, *, dir_fd=None, follow_symlinks=True)` and
    // `os.mknod(path, mode=0o600, device=0, *, dir_fd=None)`. Keyword
    // arguments are lowered into these positional slots by the compiler, so
    // the runtime spec they are checked against includes the keyword-only
    // names (a raw keyword call is still accepted through `os_call_kw`).
    (
        "os.chmod",
        native_keyword_member(
            "chmod",
            2,
            4,
            &["path", "mode", "dir_fd", "follow_symlinks"],
        ),
    ),
    (
        "os.mknod",
        native_keyword_member("mknod", 1, 4, &["path", "mode", "device", "dir_fd"]),
    ),
    // `os.path.splitroot` (CPython 3.14): the POSIX flavour for `os.path` /
    // `posixpath`, and the Windows path grammar for `ntpath`.
    ("os.path.splitroot", native_member("splitroot", 1, 1)),
    ("posixpath.splitroot", native_member("splitroot", 1, 1)),
    ("ntpath.splitroot", native_member("splitroot", 1, 1)),
    // `binascii`'s uu helpers. `backtick` is keyword-only in CPython, but the
    // compiler lowers named parameters into positional slots (the same shape
    // as `b2a_base64`'s `newline`), so the runtime spec admits slot 2 while
    // `call_kw` also accepts the raw keyword spelling.
    ("binascii.a2b_uu", native_member("a2b_uu", 1, 1)),
    // `_suggestions._generate_suggestions(candidates, item, /)`.
    // `_frozen_importlib._gcd_import(name, package=None, level=0)`, the
    // bootstrap primitive behind `importlib.import_module`.
    ("importlib._gcd_import", native_member("_gcd_import", 1, 3)),
    // `os.unlink(path, *, dir_fd=None)`: the removal is `os.remove`; a
    // non-`None` `dir_fd` is rejected because there is no descriptor-relative
    // lookup, exactly like `os.stat`/`os.lstat`.
    (
        "os.unlink",
        native_keyword_member("unlink", 1, 2, &["path", "dir_fd"]),
    ),
    // `sys.exception()` returns the exception whose handler is active.
    ("sys.exception", native_member("exception", 0, 0)),
    // `pickle.Unpickler.load()` streams the HYD1 payload back through the same
    // decoder as `pickle.load`.
    // `_curses.window` native method bodies. Every method takes the receiver
    // plus its own positional arguments, so the shared supplemental spec is
    // variadic above `self`.
    // `_multibytecodec` native method bodies (receiver first).
    // `sqlite3.Connection`/`Cursor` native method bodies. The class tables
    // store qualified names; the receiver is the first argument.
    // `runpy._get_module_details(mod_name, error=ImportError)`: `trace` asks
    // for the module spec before executing it.
    // `hashlib`'s hash/HMAC instance method bodies. The class tables store
    // the bare native names; the receiver's hidden state selects HASH vs
    // HMAC inside `hashlib::bare_method_dispatch`.
    // `importlib._bootstrap_external._classify_pyc(data, name, exc_details)`:
    // the pyc header validator `modulefinder` calls.
    ("hashlib.update", native_member("update", 2, 2)),
    ("hashlib.digest", native_member("digest", 1, 2)),
    ("hashlib.hexdigest", native_member("hexdigest", 1, 2)),
    ("hashlib.copy", native_member("copy", 1, 1)),
    // `runpy.run_module(mod_name, init_globals=None, run_name=None,
    // alter_sys=False)`: the module runner is implemented by the importlib
    // machinery but the static `runpy` spec is still empty.
    // `__repr__` bodies of the placeholder `collections` classes. Stored as
    // class attributes so `pprint`'s dispatch keys keep their identity.
    // `os.scandir(path='.')`: the static `os` table predates it, so the
    // runtime owns its arity and the `path` keyword slot.
    (
        "os.scandir",
        native_keyword_member("scandir", 0, 1, &["path"]),
    ),
    // `os.set_inheritable(fd, inheritable)` / `os.get_inheritable(fd)`: the
    // real `fcntl(F_GETFD/F_SETFD)` descriptor flag, not a table value.
    ("os.set_inheritable", native_member("set_inheritable", 2, 2)),
    ("os.get_inheritable", native_member("get_inheritable", 1, 1)),
    // `os.path` helpers `glob`/`tarfile` read on their class bodies or call
    // through the module value. They are absent from the static table.
    ("os.path.lexists", native_member("lexists", 1, 1)),
    ("os.path.commonpath", native_member("commonpath", 1, 1)),
    ("os.path.commonprefix", native_member("commonprefix", 1, 1)),
    (
        "os.path.relpath",
        native_keyword_member("relpath", 1, 2, &["path", "start"]),
    ),
    // `os.DirEntry` methods. Keyword calls through
    // `methods::call_kw` reach `call_native_kw` only for a spec with
    // `dynamic_keywords`, and the named `follow_symlinks` slot then binds
    // positionally before `os_call` sees the call.
    (
        "os.DirEntry.is_dir",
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
        "os.DirEntry.is_file",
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
        "os.DirEntry.is_symlink",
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
        "os.DirEntry.inode",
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
        "os.DirEntry.stat",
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
        "os.DirEntry.__fspath__",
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
        "os.ScandirIterator.__enter__",
        native_member("ScandirIterator.__enter__", 1, 1),
    ),
    (
        "os.ScandirIterator.__exit__",
        native_member("ScandirIterator.__exit__", 4, 4),
    ),
    (
        "os.ScandirIterator.__iter__",
        native_member("ScandirIterator.__iter__", 1, 1),
    ),
    (
        "os.ScandirIterator.__next__",
        native_member("ScandirIterator.__next__", 1, 1),
    ),
    (
        "os.ScandirIterator.close",
        native_member("ScandirIterator.close", 1, 1),
    ),
    // `unittest.TestSuite` is a native class (the module has no Python
    // source), so its methods are qualified names outside the module's
    // function table, like the `os` iterator above.
    // `unittest` module-level helpers and the native methods of the classes
    // owned by `modules::unittest`. The class methods are qualified names so
    // the module's function table stays free of them, matching TestSuite.
    ("unittest.skip", native_member("skip", 1, 1)),
    ("unittest.skipIf", native_member("skipIf", 2, 2)),
    ("unittest.skipUnless", native_member("skipUnless", 2, 2)),
    ("unittest._skip_apply", native_member("_skip_apply", 3, 3)),
    ("unittest._identity", native_member("_identity", 1, 1)),
    // Class-scoped hooks are installed as classmethods, so the binder passes
    // the owner class as the first argument.
    ("unittest.util.strclass", native_member("strclass", 1, 1)),
    ("unittest.util.safe_repr", native_member("safe_repr", 1, 2)),
    // `http.HTTPStatus`: the native `IntEnum`-shaped class's methods.
    // The `random.Random` proxy exposes the generator's methods on the class
    // value. Constructing through it runs the real generator factory.
    // `re._compiler`'s functions, reached as module attributes of the
    // deprecated `sre_compile` facade. They dispatch through `re`'s table.
    // `sys._jit.is_enabled()`: a method of the `sys._jit` namespace, not a
    // module-level name, so the central table cannot declare it.
    // OS members the static table does not list: `getpgid` and the four
    // extended-attribute calls are real libc operations the runtime owns.
    ("os.getpgid", native_member("getpgid", 1, 1)),
    ("os.getxattr", native_member("getxattr", 2, 3)),
    ("os.setxattr", native_member("setxattr", 3, 5)),
    ("os.listxattr", native_member("listxattr", 1, 2)),
    ("os.removexattr", native_member("removexattr", 2, 3)),
    // Struct-sequence methods (`os.stat_result`, `os.struct_rusage`,
    // `sys.int_info`). One shared method set; the receiver's class selects
    // the layout.
    (
        "os.structseq.__init__",
        native_member("structseq.__init__", 1, 3),
    ),
    (
        "os.structseq.__len__",
        native_member("structseq.__len__", 1, 1),
    ),
    (
        "os.structseq.__getitem__",
        native_member("structseq.__getitem__", 2, 2),
    ),
    (
        "os.structseq.__iter__",
        native_member("structseq.__iter__", 1, 1),
    ),
    (
        "os.structseq.__repr__",
        native_member("structseq.__repr__", 1, 1),
    ),
    (
        "os.structseq.__eq__",
        native_member("structseq.__eq__", 2, 2),
    ),
    // `os.popen`'s `_wrap_close` surface.
    ("os.popen.read", native_member("popen.read", 1, 2)),
    ("os.popen.readline", native_member("popen.readline", 1, 2)),
    ("os.popen.readlines", native_member("popen.readlines", 1, 2)),
    ("os.popen.write", native_member("popen.write", 2, 2)),
    (
        "os.popen.writelines",
        native_member("popen.writelines", 2, 2),
    ),
    ("os.popen.close", native_member("popen.close", 1, 1)),
    ("os.popen.flush", native_member("popen.flush", 1, 1)),
    ("os.popen.__enter__", native_member("popen.__enter__", 1, 1)),
    ("os.popen.__exit__", native_member("popen.__exit__", 4, 4)),
    ("os.popen.__iter__", native_member("popen.__iter__", 1, 1)),
    ("os.popen.__next__", native_member("popen.__next__", 1, 1)),
    // `_testbuffer`'s class methods. The classes themselves are constants
    // (`ndarray`/`Py_buffer`); their method values carry these dotted names,
    // so the central table must know them even though they are not
    // Python-visible module functions.
];

/// Resolves a [`SUPPLEMENTAL_FUNCTIONS`] entry by module and member name.
fn supplemental_function(module: &str, function: &str) -> Option<&'static stdlib::FunctionSpec> {
    // Entries not yet migrated still live in the central table.
    if let Some(spec) = SUPPLEMENTAL_FUNCTIONS
        .iter()
        .find(|(qualified, _)| {
            // The module name may itself contain dots (`os.path`), so match
            // the longest module prefix rather than splitting at the first
            // separator (`os.DirEntry.stat` is `module == "os"`,
            // `function == "DirEntry.stat"`).
            qualified
                .strip_prefix(module)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|name| name == function)
        })
        .map(|(_, spec)| spec)
    {
        return Some(spec);
    }
    // Directory-owned modules carry their own function/arity tables.
    registry::lookup(module)?
        .function_spec
        .and_then(|function_spec| function_spec(function))
}

/// Resolves a native call without the cache. The spec table owns the names,
/// so they are interned as `&'static str` and error rendering never allocates
/// on the hit path.
fn resolve_native(
    module: &str,
    function: &str,
) -> Option<(&'static str, &'static str, &'static stdlib::FunctionSpec)> {
    let module_name = stdlib::module(module)?.name;
    if let Some(spec) = supplemental_function(module, function) {
        return Some((module_name, spec.name, spec));
    }
    // A directory-owned module may carry its own function/arity table for
    // values the central spec does not model (native class methods).
    if let Some(definition) = registry::lookup(module) {
        if let Some(function_spec) = definition.function_spec {
            if let Some(spec) = function_spec(function) {
                return Some((module_name, spec.name, spec));
            }
        }
    }
    let spec = stdlib::function(module, function)?;
    Some((module_name, spec.name, spec))
}

/// Resolves `module.function` through the per-thread cache, falling back to a
/// spec-table scan on a miss. Empty names (invalid ABI buffers) are never
/// cached and simply fail the lookup.
fn native_spec(
    module_ptr: usize,
    module_len: usize,
    module: &str,
    function_ptr: usize,
    function_len: usize,
    function: &str,
) -> Option<(&'static str, &'static str, &'static stdlib::FunctionSpec)> {
    if module_len == 0 || function_len == 0 {
        return None;
    }
    let cached = NATIVE_CACHE.try_with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.lookup(
            module_ptr,
            module_len,
            module,
            function_ptr,
            function_len,
            function,
        ) {
            return Some((entry.module, entry.function, entry.spec));
        }
        let resolved = resolve_native(module, function)?;
        cache.insert(NativeCacheEntry {
            module_ptr,
            module_len,
            function_ptr,
            function_len,
            module: resolved.0,
            function: resolved.1,
            spec: resolved.2,
        });
        Some(resolved)
    });
    match cached {
        Ok(resolved) => resolved,
        // The thread-local is unavailable only while thread state is being
        // torn down; resolve directly rather than panic.
        Err(_) => resolve_native(module, function),
    }
}

fn missing_attribute(module: &str, name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module '{module}' has no attribute '{name}'"),
    )
}

fn failed() -> bool {
    exc::pending()
}

fn encode_int(n: i64) -> i64 {
    value::encode_int(n)
        .unwrap_or_else(|| exc::raise_with_message(OVERFLOW_ERROR, "integer overflow"))
}

// ABI entry helpers

/// Dispatches a direct `module.function(...)` call to the program override,
/// if one is stored.
///
/// Assigning the module attribute to its own native function value keeps the
/// spec implementation, so the override cannot recurse forever. Returns `None`
/// when the spec implementation must run.
fn override_call(module: &str, function: &str, argc: usize, argv: *const i64) -> Option<i64> {
    let overridden = globals::attribute_override(module, function)?;
    if is_self_native(overridden, module, function) {
        return None;
    }
    Some(crate::builtins::call(overridden, argc, argv))
}

/// Keyword variant of [`override_call`].
#[allow(clippy::too_many_arguments)]
fn override_call_kw(
    module: &str,
    function: &str,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> Option<i64> {
    let overridden = globals::attribute_override(module, function)?;
    if is_self_native(overridden, module, function) {
        return None;
    }
    Some(crate::builtins::call_kw(
        overridden, argc, argv, kwargc, kw_argv,
    ))
}

/// `hydro_module_call`: direct `module.function(args...)` call.
pub(crate) fn module_call(
    module_ptr: *const u8,
    module_len: usize,
    function_ptr: *const u8,
    function_len: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    if let (Some(module), Some(function)) = (
        name_str(module_ptr, module_len),
        name_str(function_ptr, function_len),
    ) {
        if let Some(result) = override_call(module, function, argc, argv) {
            return result;
        }
        return call_native_at(
            module_ptr as usize,
            module_len,
            module,
            function_ptr as usize,
            function_len,
            function,
            argc,
            argv,
        );
    }
    // Invalid buffer or non-UTF-8 name: decode lossily so the resulting
    // error message matches the historical rendering.
    let module = decode_name(module_ptr, module_len);
    let function = decode_name(function_ptr, function_len);
    if let Some(result) = override_call(&module, &function, argc, argv) {
        return result;
    }
    call_native(&module, &function, argc, argv)
}

/// `hydro_module_call_kw`: `module.function(args..., name=value...)` for a spec
/// that declares dynamic keywords (`functools.partial`).
///
/// `kw_argv` holds `2 * kwargc` tagged values in `[name, value, ...]` order.
/// A spec without dynamic keywords rejects the call instead of dropping the
/// names, mirroring the compile-time diagnostic for ordinary module functions.
#[allow(clippy::too_many_arguments)]
pub(crate) fn module_call_kw(
    module_ptr: *const u8,
    module_len: usize,
    function_ptr: *const u8,
    function_len: usize,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    if kwargc == 0 {
        return module_call(
            module_ptr,
            module_len,
            function_ptr,
            function_len,
            argc,
            argv,
        );
    }
    if let (Some(module), Some(function)) = (
        name_str(module_ptr, module_len),
        name_str(function_ptr, function_len),
    ) {
        if let Some(result) = override_call_kw(module, function, argc, argv, kwargc, kw_argv) {
            return result;
        }
        return call_native_kw_at(
            module_ptr as usize,
            module_len,
            module,
            function_ptr as usize,
            function_len,
            function,
            argc,
            argv,
            kwargc,
            kw_argv,
        );
    }
    let module = decode_name(module_ptr, module_len);
    let function = decode_name(function_ptr, function_len);
    if let Some(result) = override_call_kw(&module, &function, argc, argv, kwargc, kw_argv) {
        return result;
    }
    call_native_kw_at(
        module.as_ptr() as usize,
        module.len(),
        &module,
        function.as_ptr() as usize,
        function.len(),
        &function,
        argc,
        argv,
        kwargc,
        kw_argv,
    )
}

/// `hydro_module_get`: returns a constant value or a native function object.
pub(crate) fn module_get(
    module_ptr: *const u8,
    module_len: usize,
    name_ptr: *const u8,
    name_len: usize,
) -> i64 {
    if let (Some(module), Some(name)) = (
        name_str(module_ptr, module_len),
        name_str(name_ptr, name_len),
    ) {
        return module_get_named(module, name);
    }
    // Invalid buffer or non-UTF-8 name: decode lossily so the resulting
    // error message matches the historical rendering.
    let module = decode_name(module_ptr, module_len);
    let name = decode_name(name_ptr, name_len);
    module_get_named(&module, &name)
}

/// Resolves `module.name` for a module value receiver (`getattr(module, name)`
/// in `crate::methods`/`crate::builtins`).
pub(crate) fn module_get_by_name(module: &str, name: &str) -> i64 {
    module_get_named(module, name)
}

/// Accelerator/platform spelling of a native module, mapped to the module
/// that implements it.
///
/// The central spec gives each alias its own `ModuleSpec` (so imports and
/// arity validation resolve), but the values must be the target's: classes
/// compare by identity, and calls must dispatch to one implementation. The
/// alias name itself stays visible through `__name__`.
fn alias_target(module: &str) -> Option<&'static str> {
    Some(match module {
        "_abc" => "abc",
        "_datetime" => "datetime",
        "_locale" => "locale",
        "_types" => "types",
        "_typing" => "typing",
        "_sre" => "re",
        // `_ssl` is the C module `ssl` wraps. Hydro implements TLS natively,
        // so both spellings expose and dispatch the same surface.
        "_ssl" => "ssl",
        "posix" => "os",
        "ntpath" | "posixpath" => "os.path",
        "_frozen_importlib" => "importlib",
        "_frozen_importlib_external" => "importlib.machinery",
        // `importlib` re-exports the frozen external bootstrap module under
        // its Python spelling; both names expose `importlib.machinery`.
        "importlib._bootstrap_external" => "importlib.machinery",
        // `zipimport` shares the finder/loader surface of
        // `importlib.machinery`; Hydro has no zip import machinery of its own.
        "zipimport" => "importlib.machinery",
        "_sysconfig" => "sysconfig",
        // C accelerator modules whose Python wrapper is the implementation
        // here. Their specs share the target's table, so imports and arity
        // checks are identical; routing keeps class/value identity and sends
        // calls to the one implementation.
        "_json" => "json",
        "_csv" => "csv",
        "_pickle" => "pickle",
        "_random" => "random",
        "_statistics" => "statistics",
        "_queue" => "queue",
        "_bisect" => "bisect",
        "_heapq" => "heapq",
        "_struct" => "struct",
        "_asyncio" => "asyncio",
        "_multiprocessing" => "multiprocessing",
        "_zoneinfo" => "zoneinfo",
        "_ast" => "ast",
        // `_sha3` is the SHA-3/SHAKE accelerator whose constructors
        // `hashlib` re-exports; the runtime has one digest implementation.
        "_sha3" => "hashlib",
        _ => return None,
    })
}

fn module_get_named(module: &str, name: &str) -> i64 {
    // A program assignment (`module.name = value`) shadows the native spec
    // default: reads, calls and constants all resolve the override first.
    if let Some(overridden) = globals::attribute_override(module, name) {
        return overridden;
    }
    module_get_default_named(module, name)
}

/// Resolves `module.name` from the native spec / user globals, ignoring any
/// program assignment. [`module_get_named`] adds the override layer on top.
fn module_get_default_named(module: &str, name: &str) -> i64 {
    // Every module value knows its import name, including user modules that
    // have no native spec.
    if name == "__name__" {
        return value::str_alloc(module.to_string());
    }
    // `module.__dict__` is the module namespace mapping. Compiled user
    // modules take the live `globals()` view; native modules are enumerated
    // from the central spec. `vars(module)` shares this mapping.
    if name == "__dict__" {
        return module_dict(module);
    }
    // Native modules have no Python source, but they still expose a spec, a
    // loader and a package name. The spec is cached so repeated reads share
    // identity, matching `module.__spec__` in CPython.
    if stdlib::module(module).is_some() {
        match name {
            "__package__" => return value::str_alloc(native_package(module)),
            "__spec__" => return native_module_spec(module),
            "__loader__" => return importlib_machinery::builtin_importer_class(),
            _ => {}
        }
    }
    // `ntpath.splitroot` is the one member whose result is defined by the
    // Windows path grammar rather than the platform's own `os.path`: the
    // module must analyse drive/UNC prefixes even when the interpreter runs
    // on POSIX. The value stays bound to the `ntpath` spelling so the call
    // dispatch can route it to the Windows implementation (every other
    // `ntpath` member keeps sharing `os.path`'s platform behaviour through
    // the alias below).
    if module == "ntpath" && name == "splitroot" {
        return value::native_function_new("ntpath", "splitroot", 1);
    }
    // Accelerator and platform alias modules (`_abc`, `_types`, `posix`,
    // `posixpath`, `_frozen_importlib_external`, ...) expose the members of
    // the module that implements them. `__name__`, `__dict__` and the import
    // metadata above still describe the alias spelling; every other attribute
    // is resolved through the target so classes keep their identity and calls
    // reach the target's implementation.
    if let Some(target) = alias_target(module) {
        return module_get_named(target, name);
    }
    // Directory-owned modules may materialise attributes the central spec
    // cannot express (bisect's alias-identical function values). The lookup
    // follows the alias delegation above, so a spelling such as `_bisect`
    // still observes attribute overrides stored under `bisect`.
    if let Some(definition) = registry::lookup(module) {
        if let Some(getattr) = definition.getattr_module {
            if let Some(value) = getattr(module, name) {
                return value;
            }
        }
        if let Some(getattr) = definition.getattr {
            if let Some(value) = getattr(name) {
                return value;
            }
        }
    }
    // Constants the runtime serves without a static spec entry: the
    // platform's `os.open` flags, the `os.path` path-flavour names and the
    // pickle protocol numbers are computed by this build rather than the
    // metadata table, so they resolve before the spec lookup.
    // `errno` attributes are platform-defined names resolved on demand; the
    // static spec table cannot enumerate them.
    // The native `opcode` shim exposes the public tables; the private
    // dictionaries `dis`/`test.support` inspect are filled by the pure
    // `opcode.py` in CPython. Empty equivalents keep those imports and
    // guarded probes working.
    // `csv.Dialect`, `csv.Sniffer` and `csv.Error` are real classes: pandas
    // subclasses `Dialect`, calls `Sniffer().sniff(...)` and catches
    // `csv.Error`, so the module value must be the class, not a constructor
    // function. `_csv` reaches this branch through the alias resolution.
    // CPython's `_io` exposes the C implementation classes under underscore
    // names while `io` re-exports the public spellings. Both are the same
    // class objects here, so the aliases must resolve to the cached classes.
    // `io.StringIO`/`io.BytesIO` are declared as functions so calls lower as
    // module calls, but the runtime value is the cached class: identity,
    // `isinstance` and method binding all need a class, not a constructor
    // function.
    // `_struct.Struct` and `_struct.error` are declared as functions/constants
    // so calls lower as module calls; the runtime values are real classes (the
    // class protocol and `isinstance` need them).
    // `mmap.mmap` must be a class value (identity/`isinstance`/method binding),
    // and `zlib.error` is exposed the same way.
    // `array.array` is the module's class (construction, `isinstance` and
    // method binding); the spec may declare it as a constructor function.
    // `pickle.Pickler` is declared as a module function so construction lowers
    // as a module call; the value itself is the cached class so `type()` and
    // `isinstance` observe a class.
    // `pickle._Pickler` is CPython's pure-Python writer class: pandas and
    // other libraries subclass it and read its class-level `dispatch`/
    // `dispatch_table` mappings. It is the base class of `Pickler`, so
    // subclassing either spelling inherits the constructor and methods.
    // `pickle.Unpickler` is the streaming reader counterpart; same cached
    // class treatment so `type()` and `isinstance` observe a class.
    // `pickle._Unpickler` is CPython's pure-Python reader. pandas defines
    // `class Unpickler(pickle._Unpickler)` and copies
    // `pickle._Unpickler.dispatch`, so the value must be a real, subclassable
    // class with that class attribute (not a constructor function).
    // `pickle.PickleBuffer` is a class in CPython; the spec declares it as a
    // constructor so `PickleBuffer(...)` lowers as a module call.
    // `random.Random` is a class in CPython: callers read its methods from the
    // class value (`Random.getrandbits`) and only then instantiate it. The
    // runtime value is a cached proxy instance whose class carries those
    // methods and whose `__call__` runs the real generator factory, so both
    // spellings work without a second generator representation.
    // `random.SystemRandom` is a class in CPython; `secrets` instantiates it
    // and binds `getrandbits`/`choice`/`_randbelow`/`randbytes` from the
    // instance, so the module value must expose the method surface bound to an
    // OS-backed generator.
    // `threading.Barrier` is a class in CPython. The spec declares `Barrier`
    // as a constructor so module calls lower there, but the value itself must
    // be the cached class: `type(b)`, `isinstance(b, threading.Barrier)` and
    // class-level attribute access need a type, not a function.
    // `threading.Semaphore`/`BoundedSemaphore` are classes in CPython. The
    // spec declares them as constructors so module calls lower there, but the
    // value itself must be the cached class: `type(sem)`, `isinstance(...)`
    // and the `_value` property need a type.
    // `pickle`'s three exception classes are part of its `__all__` and are
    // raised by CPython's implementation; expose the real subclass chain
    // instead of listing names that do not resolve.
    // A nested native module (`asyncio.coroutines`, `os.path`, ...) is an
    // attribute of its parent package. Resolve it to the exact `sys.modules`
    // entry so `import asyncio.coroutines` followed by
    // `asyncio.coroutines._is_coroutine` keeps module identity.
    let nested = format!("{module}.{name}");
    // A source submodule may be linked/executed without a native spec; use
    // the published sys.modules entry before fabricating a placeholder.
    if let Some(loaded) = registry_lookup(&nested) {
        return loaded;
    }
    if stdlib::module(&nested).is_some() {
        return registry_lookup(&nested).unwrap_or_else(|| value::module_value(nested));
    }
    if let Some(spec) = stdlib::function(module, name) {
        let module_name = stdlib::module(module).map(|m| m.name).unwrap_or("<module>");
        return value::native_function_new(module_name, spec.name, spec.max_args);
    }
    if stdlib::constant(module, name).is_some() {
        return constant_value(module, name);
    }
    // Runtime-only members (`builtins.eval`, `builtins.exec`,
    // `types.CellType`) have no central spec entry but still exist on their
    // modules, matching `module.__dict__` below.
    // Compiled user modules keep their attributes in the globals side store.
    // Native modules win above, so a user module named like a stdlib module
    // cannot shadow native attributes. The `globals()` view is consulted for
    // names bound dynamically through `globals()[name] = value`.
    if let Some(value) = globals::lookup(module, name) {
        return value;
    }
    // PEP 562: a compiled user module may install a module-level
    // `__getattr__`, which CPython calls with the missing attribute name. The
    // name is only a fallback: the globals lookup above always wins.
    if let Some(value) = call_module_getattr(module, name) {
        return value;
    }
    missing_attribute(module, name)
}

/// Calls the module-level `__getattr__` of a compiled user module, if any.
///
/// Native modules have no PEP 562 hook, so they never reach the globals store.
/// The hook receives the attribute name as a string; its result (including a
/// raised `AttributeError`) is returned unchanged. Returns `None` when the
/// module defines no hook.
fn call_module_getattr(module: &str, name: &str) -> Option<i64> {
    if stdlib::module(module).is_some() {
        return None;
    }
    let hook = globals::lookup(module, "__getattr__")?;
    let argument = value::str_alloc(name.to_string());
    let roots = crate::heap::root_values(&[argument]);
    let result = crate::builtins::call(hook, 1, &argument as *const i64);
    crate::heap::release_roots(roots);
    Some(result)
}

/// `dir(module)` for a compiled user module that defines PEP 562 `__dir__`.
///
/// Returns the hook's result converted to a sorted, deduplicated `list` of
/// strings. `None` means the module has no `__dir__`, so the caller enumerates
/// the module namespace instead.
pub(crate) fn module_dir_value(module: &str) -> Option<i64> {
    if stdlib::module(module).is_some() {
        return None;
    }
    let hook = globals::lookup(module, "__dir__")?;
    let result = crate::builtins::call(hook, 0, std::ptr::null());
    if exc::pending() {
        return Some(NONE);
    }
    let roots = crate::heap::root_values(&[result]);
    let iterator = iter::iter_new(result);
    if exc::pending() {
        crate::heap::release_roots(roots);
        return Some(NONE);
    }
    let mut names = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return Some(NONE);
        }
        if status == 0 {
            break;
        }
        match value::as_str(item) {
            Some(name) => names.push(name.to_string()),
            None => {
                crate::heap::release_roots(roots);
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    "dir() return value must contain strings",
                ));
            }
        }
    }
    crate::heap::release_roots(roots);
    names.sort_unstable();
    names.dedup();
    let list = value::list_new(Vec::new());
    for name in names {
        let text = value::str_alloc(name);
        let roots = crate::heap::root_values(&[text]);
        container::list_append(list, text);
        crate::heap::release_roots(roots);
    }
    Some(list)
}

/// `module.__package__` for a native module: a module with registered
/// submodules is a package (its own package), otherwise it lives in its parent
/// and a top-level module reports `""`, like CPython.
fn native_package(module: &str) -> String {
    let prefix = format!("{module}.");
    if stdlib::MODULES
        .iter()
        .any(|spec| spec.name.starts_with(&prefix))
    {
        return module.to_string();
    }
    match module.rsplit_once('.') {
        Some((parent, _)) => parent.to_string(),
        None => String::new(),
    }
}

/// Cached `ModuleSpec` of a native module.
fn native_module_spec(module: &str) -> i64 {
    let key = format!("module.spec:{module}");
    if let Some(spec) = globals::registry_get(&key) {
        return spec;
    }
    let spec = importlib_util::native_spec(module);
    globals::registry_set(&key, spec);
    spec
}

/// Values of the runtime-only module members. `builtins.eval`/`exec` are the
/// builtin function objects; `types.CellType` is the cached native class (a
/// class value is callable and works as an `isinstance` target).

/// `module.__dict__` / `vars(module)`: the module's namespace mapping.
///
/// A compiled user module (`globals()` view) returns the live mapping; a
/// native module gets one cached dict holding `__name__`, every function and
/// every constant from the central spec. An unknown, never-loaded module
/// resolves to its (empty) globals view instead of a fabricated spec.
pub(crate) fn module_dict(module: &str) -> i64 {
    if stdlib::module(module).is_none() {
        return globals::view(module);
    }
    let cache_key = format!("module.dict:{module}");
    if let Some(cached) = globals::registry_get(&cache_key) {
        sync_module_overrides(module, cached);
        return cached;
    }
    let dict = value::dict_new(Vec::new());
    globals::registry_set(&cache_key, dict);
    let roots = crate::heap::root_values(&[dict]);
    insert_namespace_entry(dict, "__name__", value::str_alloc(module.to_string()));
    let Some(spec) = stdlib::module(module) else {
        crate::heap::release_roots(roots);
        return dict;
    };
    let mut names: Vec<&'static str> = spec.functions.iter().map(|f| f.name).collect();
    names.extend(spec.constants.iter().map(|c| c.name));
    if let Some(definition) = registry::lookup(module) {
        if let Some(extra) = definition.names {
            names.extend(extra().iter().copied());
        }
    }
    for name in names {
        let item = module_get_named(module, name);
        if exc::pending() {
            // A single un-materialisable name must not erase the rest of the
            // namespace; the retry pass below installs the spec default.
            exc::clear();
            continue;
        }
        insert_namespace_entry(dict, name, item);
    }
    // Guarantee every spec function and constant is present, even if an
    // override shadowed a name or the override-aware pass above skipped one.
    let spec_names = spec
        .functions
        .iter()
        .map(|function| function.name)
        .chain(spec.constants.iter().map(|constant| constant.name));
    for name in spec_names {
        let present = value::as_dict(dict).is_some_and(|pairs| {
            pairs
                .iter()
                .any(|(key, _)| value::as_str(*key) == Some(name))
        });
        if present {
            continue;
        }
        let item = module_get_default_named(module, name);
        if exc::pending() {
            exc::clear();
            continue;
        }
        insert_namespace_entry(dict, name, item);
    }
    crate::heap::release_roots(roots);
    // Override-only names (assigned but absent from the spec) belong to the
    // namespace too.
    sync_module_overrides(module, dict);
    dict
}

/// Copies every attribute override into a native module's namespace dict, so
/// `vars(module)`/`module.__dict__` observe program assignments rather than a
/// snapshot of the spec taken on first access.
fn sync_module_overrides(module: &str, dict: i64) {
    for (name, item) in globals::attribute_overrides(module) {
        insert_namespace_entry(dict, &name, item);
    }
}

/// Inserts one `(name, value)` pair into a namespace dict, rooting the freshly
/// allocated key until the dict owns it.
fn insert_namespace_entry(dict: i64, name: &str, item: i64) {
    let key = value::str_alloc(name.to_string());
    let roots = crate::heap::root_values(&[key, item]);
    container::dict_set(dict, key, item);
    crate::heap::release_roots(roots);
}

/// Removes `name` from a namespace dict, if present.
fn remove_namespace_entry(dict: i64, name: &str) {
    let key = value::str_alloc(name.to_string());
    let roots = crate::heap::root_values(&[key]);
    if let Some(mut entries) = value::dict_pairs_mut(dict) {
        let _ = entries.remove(key);
    }
    crate::heap::release_roots(roots);
}

/// Calls a native function by name, validating it against the central spec.
/// Shared by `hydro_module_call` and calls through native function values.
pub(crate) fn call_native(module: &str, function: &str, argc: usize, argv: *const i64) -> i64 {
    // `FunctionBody::Native` stores `&'static str`, so the pointer identity
    // used as the cache key is stable; the byte recheck still guards any
    // caller that passes an ordinary borrow.
    call_native_at(
        module.as_ptr() as usize,
        module.len(),
        module,
        function.as_ptr() as usize,
        function.len(),
        function,
        argc,
        argv,
    )
}

#[allow(clippy::too_many_arguments)]
fn call_native_at(
    module_ptr: usize,
    module_len: usize,
    module: &str,
    function_ptr: usize,
    function_len: usize,
    function: &str,
    argc: usize,
    argv: *const i64,
) -> i64 {
    let Some((module_name, function_name, spec)) = native_spec(
        module_ptr,
        module_len,
        module,
        function_ptr,
        function_len,
        function,
    ) else {
        return missing_attribute(module, function);
    };
    if argc < spec.min_args || argc > spec.max_args {
        let detail = if spec.max_args == usize::MAX {
            format!("at least {} arguments", spec.min_args)
        } else if spec.min_args == spec.max_args {
            format!("{} arguments", spec.max_args)
        } else {
            format!("{} to {} arguments", spec.min_args, spec.max_args)
        };
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{module_name}.{function_name}() takes {detail} ({argc} given)"),
        );
    }
    if argc > MAX_ARGS {
        return exc::raise_with_message(TYPE_ERROR, "argument count is out of range");
    }
    let args: &[i64] = if argc == 0 {
        &[]
    } else if argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("function call received {argc} argument(s) without an argument buffer"),
        );
    } else {
        // SAFETY: ABI contract: `argv..argv+argc` is readable; length checked above.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    dispatch(module_name, function_name, args)
}

/// Keyword variant of [`call_native`] for a native function value.
///
/// `functools.partial` and the `contextlib.contextmanager` wrapper forward
/// call-site keywords to a native target; the central dispatch rejects the
/// names unless the spec declares dynamic keyword support.
pub(crate) fn call_native_kw(
    module: &str,
    function: &str,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    call_native_kw_at(
        module.as_ptr() as usize,
        module.len(),
        module,
        function.as_ptr() as usize,
        function.len(),
        function,
        argc,
        argv,
        kwargc,
        kw_argv,
    )
}

/// Whether the native function keeps arbitrary keyword names for its callee
/// (`dynamic_keywords` in the central spec). Callers use this to decide
/// between the positional and keyword dispatch paths.
pub(crate) fn native_accepts_keywords(module: &str, function: &str) -> bool {
    resolve_native(module, function)
        .map(|(_, _, spec)| spec.dynamic_keywords || !spec.params.is_empty())
        .unwrap_or(false)
}

/// Keyword variant of [`call_native_at`]: validates the spec's arity, decodes
/// the keyword pairs, moves the fixed leading parameters supplied by name into
/// their positional slots and hands the rest to the keyword-aware dispatcher.
#[allow(clippy::too_many_arguments)]
fn call_native_kw_at(
    module_ptr: usize,
    module_len: usize,
    module: &str,
    function_ptr: usize,
    function_len: usize,
    function: &str,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    let Some((module_name, function_name, spec)) = native_spec(
        module_ptr,
        module_len,
        module,
        function_ptr,
        function_len,
        function,
    ) else {
        return missing_attribute(module, function);
    };
    // A spec with declared parameter names accepts those names through the
    // generic binder below; only a spec with no names and no dynamic keywords
    // rejects keyword calls outright. (The compiler normally binds named
    // parameters statically, but native callers such as `partial` and this
    // ABI path also exercise the runtime binder.)
    if !spec.dynamic_keywords && spec.params.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{module_name}.{function_name}() does not accept keyword arguments"),
        );
    }
    if argc > MAX_ARGS || kwargc > MAX_ARGS / 2 {
        return exc::raise_with_message(TYPE_ERROR, "argument count is out of range");
    }
    if (argc > 0 && argv.is_null()) || kw_argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "function call received arguments without an argument buffer",
        );
    }
    // SAFETY: ABI contract: caller passes readable buffers; length checked above.
    let mut args: Vec<i64> = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
    };
    let words = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwargc);
    for pair in words.chunks(2) {
        let Some(name) = value::as_str(pair[0]) else {
            return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
        };
        keywords.push((name.to_string(), pair[1]));
    }
    // A fixed leading parameter may be passed by name; it takes its positional
    // slot so the dispatcher sees the usual layout. Omitted slots before a
    // named one are padded with `None`, matching the compiler's keyword
    // lowering: `io.open(file, encoding="utf-8")` therefore leaves `mode` and
    // `buffering` as `None` rather than shifting `encoding` into `mode`.
    let mut supplied = vec![true; args.len()];
    for (index, param) in spec.params.iter().enumerate() {
        if args.len() > index {
            continue;
        }
        if let Some(position) = keywords
            .iter()
            .position(|(name, _)| name.as_str() == *param)
        {
            let (_, value) = keywords.remove(position);
            while args.len() < index {
                args.push(NONE);
                supplied.push(false);
            }
            args.push(value);
            supplied.push(true);
        }
    }
    // A required parameter that was neither positional nor named is a missing
    // argument, not a call with an implicit `None`.
    for (index, param) in spec
        .params
        .iter()
        .enumerate()
        .take(spec.min_args.min(spec.params.len()))
    {
        if !supplied.get(index).copied().unwrap_or(false) {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{module_name}.{function_name}() missing required argument '{}' (pos {})",
                    param,
                    index + 1
                ),
            );
        }
    }
    if args.len() < spec.min_args || args.len() > spec.max_args {
        let detail = if spec.max_args == usize::MAX {
            format!("at least {} arguments", spec.min_args)
        } else if spec.min_args == spec.max_args {
            format!("{} arguments", spec.max_args)
        } else {
            format!("{} to {} arguments", spec.min_args, spec.max_args)
        };
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{module_name}.{function_name}() takes {detail} ({} given)",
                args.len()
            ),
        );
    }
    dispatch_kw(module_name, function_name, &args, keywords)
}

/// Keyword-aware dispatch; `functools.partial` and `dataclasses.replace` bind
/// names.
fn dispatch_kw(module: &str, function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    if module == "ntpath" && function == "splitroot" {
        if let Some((name, _)) = keywords.first() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("splitroot() got an unexpected keyword argument '{name}'"),
            );
        }
        return ntpath_splitroot(args);
    }
    let module = alias_target(module).unwrap_or(module);
    // Directory-owned modules own their keyword dispatch; the registry is the
    // only source of per-module arms.
    if let Some(definition) = registry::lookup(module) {
        if let Some(call_kw) = definition.call_kw_module {
            return call_kw(module, function, args, &keywords);
        }
        if let Some(call_kw) = definition.call_kw {
            return call_kw(function, args, &keywords);
        }
    }
    // `os`/`os.path` are the last inline group; their directory migration is
    // the next batch.
    match module {
        "os" => os_call_kw(function, args, keywords),
        "os.path" => os_path_call_kw(function, args, &keywords),
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!("{module}.{function}() does not accept keyword arguments"),
        ),
    }
}

/// Materialises an iterable into a list, keeping the growing list rooted so
/// elements stay traceable while later steps allocate.
fn dispatch(module: &str, function: &str, args: &[i64]) -> i64 {
    // `ntpath.splitroot` keeps the Windows drive/UNC grammar even on POSIX
    // (its name, not the platform, selects the path flavour). Every other
    // `ntpath` member is aliased to the platform `os.path` below.
    if module == "ntpath" && function == "splitroot" {
        return ntpath_splitroot(args);
    }
    let module = alias_target(module).unwrap_or(module);
    // Directory-owned modules own their positional dispatch; the registry is
    // the only source of per-module arms.
    if let Some(definition) = registry::lookup(module) {
        if let Some(call) = definition.call_module {
            return call(module, function, args);
        }
        if let Some(call) = definition.call {
            return call(function, args);
        }
    }
    // `os`/`os.path` are the last inline group; their directory migration is
    // the next batch.
    match module {
        "os" => os_call(function, args),
        "os.path" => os_path_call(function, args),
        _ => missing_attribute(module, function),
    }
}

// `unittest.TestSuite`
//
// `unittest` is native (there is no Python source for it), so the suite is a
// native class whose tests live in an ordinary Python list at `self._tests`.
// A Python subclass such as doctest's `_DocTestSuite` inherits every method and
// may even replace the list; the methods only ever talk to that attribute and
// keep no Rust-side state.

/// Cached native `unittest.TestSuite` class.
fn range(code: Option<i64>, low: i64, high: i64) -> bool {
    code.is_some_and(|code| code >= low && code <= high)
}

// Runtime module registry
//
// `sys.modules` and `sys.path` are ordinary Hydro values, but repeated reads
// must return the same object: libraries compare identities, and
// `sys.modules[name] is imported_module` is observable. Both are cached in the
// globals side store under the internal registry pseudo-module, so they are
// traced while alive and `globals::reset()` drops them together with every
// user module during `hydro_runtime_init`. No new ABI symbol is involved.

/// Registry keys in the globals side store.
const SYS_MODULES_CACHE: &str = "sys.modules";
const SYS_PATH_CACHE: &str = "sys.path";
/// `sys.path_importer_cache`: a real dict, cached for stable identity.
const SYS_PATH_IMPORTER_CACHE: &str = "sys.path_importer_cache";

/// `sys.modules`: native modules from [`stdlib::MODULES`] plus every compiled
/// user module discovered in the globals store, in deterministic order.
///
/// The returned dict is cached for stable identity. Each read adds user
/// modules that stored their first global after the previous read, so a
/// module body executed later still appears without rebuilding the dict.
fn sys_modules() -> i64 {
    if let Some(cached) = globals::registry_get(SYS_MODULES_CACHE) {
        sync_user_modules(cached);
        return cached;
    }
    // Publish the empty dict before filling it: the registry entry is a root,
    // so every key and module value stays reachable across allocations.
    let modules = value::dict_new(Vec::new());
    globals::registry_set(SYS_MODULES_CACHE, modules);
    let mut seen: HashSet<&'static str> = HashSet::new();
    for spec in stdlib::MODULES {
        if !seen.insert(spec.name) {
            continue;
        }
        let key = value::str_alloc(spec.name.to_string());
        let roots = crate::heap::root_values(&[key]);
        let module = value::module_value(spec.name.to_string());
        container::dict_set(modules, key, module);
        crate::heap::release_roots(roots);
    }
    sync_user_modules(modules);
    modules
}

/// Inserts user modules discovered in the globals store into `modules`.
///
/// Native names win because they were inserted first; `module_names` is
/// sorted, so new user entries are appended deterministically. Once a module
/// is registered it stays for the rest of the run (like CPython's
/// `sys.modules`); only [`globals::reset`] clears the registry.
fn sync_user_modules(modules: i64) {
    for name in globals::module_names() {
        if registry_contains(modules, &name) {
            continue;
        }
        let key = value::str_alloc(name.clone());
        let roots = crate::heap::root_values(&[key]);
        let module = value::module_value(name);
        container::dict_set(modules, key, module);
        crate::heap::release_roots(roots);
    }
}

/// Whether the registry dict already maps `name`, without rebuilding it.
fn registry_contains(modules: i64, name: &str) -> bool {
    value::as_dict(modules).is_some_and(|entries| {
        entries
            .iter()
            .any(|(key, _)| value::as_str(*key) == Some(name))
    })
}

/// Looks up a loaded module by name in the runtime registry.
///
/// Native modules and user modules discovered in the globals store both live
/// in `sys.modules`, so importers and attribute access share one identity.
pub(crate) fn registry_lookup(name: &str) -> Option<i64> {
    let modules = sys_modules();
    value::as_dict(modules)?
        .iter()
        .find_map(|(key, value)| (value::as_str(*key) == Some(name)).then_some(*value))
}

/// Module object for `name`, cached in `sys.modules`.
///
/// Repeated materialisations of a module value (`m = errno`, `getattr(errno,
/// ...)`) return the same object, matching CPython's module identity. A module
/// that is not registered yet is inserted so later `sys.modules` reads and
/// materialisations observe the same value.
pub(crate) fn module_value_by_name(name: &str) -> i64 {
    // CPython's `_frozen_importlib_external` and `importlib._bootstrap_external`
    // are the same module object (the importlib initializer installs the
    // frozen module under the Python spelling). Keep that identity here too.
    if name == "_frozen_importlib_external" {
        let module = importlib_bootstrap_external_module();
        publish_module(name, module);
        return module;
    }
    if let Some(existing) = registry_lookup(name) {
        return existing;
    }
    let module = value::module_value(name.to_string());
    publish_module(name, module);
    module
}

/// Module object for a compiled extension module, cached by import name.
///
/// The value keeps `path`, so attribute reads dispatch through
/// [`extension::get`] while identity and `sys.modules` membership match the
/// other module kinds.
pub(crate) fn extension_module_value(name: &str, path: &str) -> i64 {
    if let Some(existing) = registry_lookup(name) {
        return existing;
    }
    let module = value::extension_module_value(name.to_string(), path.to_string());
    publish_module(name, module);
    module
}

/// Inserts a freshly materialised module into the cached `sys.modules` dict.
///
/// Also used by the HNA loader ([`crate::native`]): it publishes a native
/// module only after the descriptor validated and `init` succeeded.
pub(crate) fn publish_module(name: &str, module: i64) {
    // The freshly allocated value is not reachable from generated code yet;
    // root it across the registry lookup, key allocation and insert.
    let module_root = crate::heap::root_values(&[module]);
    let modules = sys_modules();
    if !registry_contains(modules, name) {
        let key = value::str_alloc(name.to_string());
        let insert_roots = crate::heap::root_values(&[key]);
        container::dict_set(modules, key, module);
        crate::heap::release_roots(insert_roots);
    }
    crate::heap::release_roots(module_root);
}

/// Resolves `module.name` for a module value, including extension modules.
///
/// A plain module keeps the native/user dispatch of [`module_get_by_name`].
/// An extension module resolves the attribute through the shared-object path
/// stored in the value, so `getattr(ext, n)` and `ext.n` behave identically.
pub(crate) fn module_attr(module: &value::ModuleState, name: &str) -> i64 {
    // Program assignments shadow both the spec default and an extension
    // module's exported attribute.
    if let Some(overridden) = globals::attribute_override(module.name(), name) {
        return overridden;
    }
    if name == "__name__" {
        return value::str_alloc(module.name().to_string());
    }
    if let Some(path) = module.path() {
        if crate::native::is_hna_path(path) {
            return crate::native::get_named(module.name(), path, name);
        }
        return extension::get(path.as_ptr(), path.len(), name.as_ptr(), name.len());
    }
    module_get_by_name(module.name(), name)
}

/// Every attribute name a module exports, for `dir(module)`.
///
/// Compiled extension modules expose the `ShimAttr` table of the loaded shared
/// object; `getattr`/`hasattr` read exactly that table, so the three surfaces
/// never disagree.
pub(crate) fn module_attr_names(
    module: &value::ModuleState,
) -> Option<Result<Vec<String>, String>> {
    module.path().map(|path| {
        if crate::native::is_hna_path(path) {
            crate::native::attribute_names(Some(module.name()), path)
        } else {
            crate::modules::extension::module_attribute_names(path)
        }
    })
}

/// `module.name = value`: stores an attribute override for the module.
///
/// Native modules keep their spec as the default resolution, so the assignment
/// only records the override; user and extension modules have no spec, so the
/// value is also written to the module globals store that backs their
/// namespace (`globals()`, `vars(module)`, static global reads).
pub(crate) fn module_set_attr(module: &value::ModuleState, name: &str, new_value: i64) -> i64 {
    let module_name = module.name().to_string();
    globals::set_attribute_override(&module_name, name, new_value);
    if stdlib::module(&module_name).is_none() {
        globals::set(&module_name, name, new_value);
        globals::set_in_view(&module_name, name, new_value);
    }
    // An already-materialised namespace mapping is live: reflect the
    // assignment immediately instead of waiting for the next `vars()`.
    if let Some(dict) = cached_module_dict(&module_name) {
        insert_namespace_entry(dict, name, new_value);
    }
    NONE
}

/// `del module.name`: drops a program override (and a user module's global),
/// which restores the native spec default or the absence of the name.
pub(crate) fn module_del_attr(module: &value::ModuleState, name: &str) -> i64 {
    let module_name = module.name().to_string();
    let native = stdlib::module(&module_name).is_some();
    let had_override = globals::remove_attribute_override(&module_name, name);
    // A user module mirrors assignments into its globals store; drop that
    // binding too. Native modules never have one for the same name.
    let had_global = !native && globals::remove(&module_name, name);
    if had_override || had_global {
        if native {
            refresh_module_dict_after_delete(&module_name, name);
        }
        return NONE;
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module '{module_name}' has no attribute '{name}'"),
    )
}

/// The cached namespace mapping of a native module, if `vars(module)` or
/// `module.__dict__` materialised one.
fn cached_module_dict(module: &str) -> Option<i64> {
    globals::registry_get(&format!("module.dict:{module}"))
}

/// Restores the default entry (or drops the name) in a materialised native
/// module namespace after a `del module.name`.
fn refresh_module_dict_after_delete(module: &str, name: &str) {
    let Some(dict) = cached_module_dict(module) else {
        return;
    };
    let default = module_get_default_named(module, name);
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            // The name existed only as an override.
            exc::clear();
            remove_namespace_entry(dict, name);
        }
        return;
    }
    insert_namespace_entry(dict, name, default);
}

/// Reports whether `value` is the native function value of `module.function`
/// itself, so assigning a module attribute to its own value keeps resolving
/// the spec implementation instead of recursing.
fn is_self_native(value: i64, module: &str, function: &str) -> bool {
    let Some(state) = value::as_function(value) else {
        return false;
    };
    match &state.body {
        value::FunctionBody::Native {
            module: bound,
            name,
        } => *bound == module && *name == function,
        _ => false,
    }
}

/// Module value of the nested `collections.abc` module, shared by the
/// `collections.abc` and `collections.abc.abc` constant spellings so both
/// resolve to the exact `sys.modules` entry.
/// `sys.path`: the documented search path, as a cached `list[str]`.
///
/// Mutating the returned list is observation-only: no runtime importer
/// consults it yet, so writes do not change module resolution.
fn sys_path() -> i64 {
    if let Some(cached) = globals::registry_get(SYS_PATH_CACHE) {
        return cached;
    }
    // Publish the empty list before appending so the cache entry roots the
    // elements allocated below.
    let path = value::list_new(Vec::new());
    globals::registry_set(SYS_PATH_CACHE, path);
    for dir in search_path() {
        let item = value::str_alloc(dir);
        container::list_append(path, item);
    }
    path
}

/// `sys.path_importer_cache`: the process-wide finder cache.
///
/// CPython populates this dict with the finder for every `sys.path` entry; this
/// runtime has no per-entry finder objects, so native modules and path entries
/// stay absent and user code reading the mapping sees an empty (but real and
/// mutable) dict. The dict is cached in the globals side store, so repeated
/// reads return the same object until `globals::reset()` clears the run.
fn sys_path_importer_cache() -> i64 {
    if let Some(cached) = globals::registry_get(SYS_PATH_IMPORTER_CACHE) {
        return cached;
    }
    let cache = value::dict_new(Vec::new());
    globals::registry_set(SYS_PATH_IMPORTER_CACHE, cache);
    cache
}

/// `sys.implementation`: a cached namespace describing this interpreter.
///
/// CPython builds it from `_imp`; Hydro reports its own name but the CPython
/// ABI cache tag, because wheel discovery (`packaging.tags`) and
/// `importlib._bootstrap_external` compare that tag against wheel filenames.
/// The namespace is cached in the globals side store so repeated reads share
/// identity, and `version` is a `version_info`-shaped namespace with the same
/// target Python version.
fn sys_implementation() -> i64 {
    const SYS_IMPLEMENTATION_CACHE: &str = "sys.implementation";
    if let Some(cached) = globals::registry_get(SYS_IMPLEMENTATION_CACHE) {
        return cached;
    }
    // Every heap value allocated below is rooted as soon as it exists: the
    // pair vectors are plain Rust memory the collector cannot trace.
    let releaselevel = value::str_from_bytes(b"final");
    let releaselevel_roots = crate::heap::root_values(&[releaselevel]);
    let version = value::namespace_new(vec![
        ("major".to_string(), encode_int(i64::from(PYTHON_VERSION.0))),
        ("minor".to_string(), encode_int(i64::from(PYTHON_VERSION.1))),
        ("micro".to_string(), encode_int(i64::from(PYTHON_VERSION.2))),
        ("releaselevel".to_string(), releaselevel),
        ("serial".to_string(), encode_int(0)),
    ]);
    let version_roots = crate::heap::root_values(&[version]);
    let name = value::str_from_bytes(b"hydro");
    let name_roots = crate::heap::root_values(&[name]);
    let cache_tag = value::str_from_bytes(PYTHON_ABI_TAG.as_bytes());
    let cache_tag_roots = crate::heap::root_values(&[cache_tag]);
    let implementation = value::namespace_new(vec![
        ("name".to_string(), name),
        ("cache_tag".to_string(), cache_tag),
        ("version".to_string(), version),
        ("hexversion".to_string(), encode_int(python_hexversion())),
    ]);
    globals::registry_set(SYS_IMPLEMENTATION_CACHE, implementation);
    crate::heap::release_roots(cache_tag_roots);
    crate::heap::release_roots(name_roots);
    crate::heap::release_roots(version_roots);
    crate::heap::release_roots(releaselevel_roots);
    implementation
}

/// Packed version number (`0xMMmmppF0`), the value of `sys.hexversion`.

/// Builds `sys.path` from the environment.
///
/// Order: `HYDRO_SITE_PACKAGES`, the site-packages directories of
/// `VIRTUAL_ENV` then `CONDA_PREFIX`, `PYTHONPATH` and finally the
/// pure-Python standard library modules vendored with Hydro (`stdlib/py`, see
/// [`bundled_stdlib_root`]). The vendored tree comes last so any explicit
/// environment root shadows it; no other stdlib override variable is
/// consulted. Empty, missing and non-directory entries are dropped and
/// duplicates are kept once, so the result is deterministic for a given
/// environment.
pub(crate) fn search_path() -> Vec<String> {
    search_path_from(
        std::env::var_os("HYDRO_SITE_PACKAGES").as_deref(),
        std::env::var_os("PYTHONPATH").as_deref(),
        std::env::var_os("VIRTUAL_ENV").as_deref(),
        std::env::var_os("CONDA_PREFIX").as_deref(),
        bundled_stdlib_root().as_deref(),
    )
}

/// Directory of the pure-Python standard library modules vendored with Hydro
/// (`stdlib/py` in the repository).
///
/// `HYDRO_STDLIB_DIR` names the tree explicitly and wins when it is an
/// existing directory; any other value is ignored. Otherwise a development
/// build finds it through the crate's compile-time location
/// (`CARGO_MANIFEST_DIR`), and an installed layout ships it with the executable
/// and is found through `<exe dir>/stdlib/py`, `<prefix>/stdlib/py` when the
/// executable lives in `<prefix>/bin`, or `<prefix>/share/hydro/stdlib/py`.
/// Executable-relative candidates come first so a shipped tree is never
/// shadowed by the checkout of the machine that built it. `None` when no
/// candidate exists. This is the default root only: every explicit search-path
/// root precedes it.
pub(crate) fn bundled_stdlib_root() -> Option<PathBuf> {
    static ROOT: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| {
        bundled_stdlib_root_from(std::env::var_os("HYDRO_STDLIB_DIR").as_deref())
    });
    ROOT.clone()
}

/// [`bundled_stdlib_root`] with an explicit `HYDRO_STDLIB_DIR` value, for
/// tests.
fn bundled_stdlib_root_from(hydro_stdlib_dir: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(dir) = hydro_stdlib_dir {
        let dir = Path::new(dir);
        if !dir.as_os_str().is_empty() && dir.is_dir() {
            return Some(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
        }
    }
    let mut candidates = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        candidates.push(exe_dir.join("stdlib").join("py"));
        candidates.push(exe_dir.join("..").join("stdlib").join("py"));
        candidates.push(
            exe_dir
                .join("..")
                .join("share")
                .join("hydro")
                .join("stdlib")
                .join("py"),
        );
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("stdlib")
            .join("py"),
    );
    candidates
        .into_iter()
        .find(|dir| dir.is_dir())
        .and_then(|dir| std::fs::canonicalize(dir).ok())
}

/// [`search_path`] with explicit environment values, for tests.
fn search_path_from(
    hydro_site_packages: Option<&OsStr>,
    pythonpath: Option<&OsStr>,
    virtual_env: Option<&OsStr>,
    conda_prefix: Option<&OsStr>,
    bundled_stdlib: Option<&Path>,
) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(list) = hydro_site_packages {
        dirs.extend(std::env::split_paths(list));
    }
    for prefix in [virtual_env, conda_prefix].into_iter().flatten() {
        if !prefix.is_empty() {
            dirs.extend(prefix_site_packages(Path::new(prefix)));
        }
    }
    if let Some(list) = pythonpath {
        dirs.extend(std::env::split_paths(list));
    }
    // The vendored tree is the default root and follows every explicit root,
    // so an environment-provided module shadows the vendored one.
    dirs.extend(bundled_stdlib.map(Path::to_path_buf));
    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|dir| {
            if dir.as_os_str().is_empty() || !dir.is_dir() {
                return false;
            }
            let key = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
            seen.insert(key)
        })
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect()
}

/// Site-packages directories of an environment prefix, in deterministic
/// order: the Windows `<prefix>/Lib/site-packages` layout first, then every
/// `<prefix>/lib/python*/site-packages` sorted lexicographically.
fn prefix_site_packages(prefix: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let windows = prefix.join("Lib").join("site-packages");
    if windows.is_dir() {
        dirs.push(windows);
    }
    if let Ok(entries) = std::fs::read_dir(prefix.join("lib")) {
        let mut posix: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("python"))
            .map(|entry| entry.path().join("site-packages"))
            .filter(|dir| dir.is_dir())
            .collect();
        posix.sort();
        dirs.extend(posix);
    }
    dirs
}

/// `sys.base_prefix`: the Hydro installation prefix.
///
/// `HYDRO_STDLIB_DIR` names the vendored stdlib directory, so a value ending in
/// `stdlib/py` names an installation root two levels up; any other value is
/// taken as the prefix itself. Without it the executable's directory is used.
/// The result is always a string (possibly empty) rather than a failure.
pub(crate) fn base_prefix() -> String {
    let from_stdlib = std::env::var_os("HYDRO_STDLIB_DIR")
        .as_deref()
        .filter(|dir| !dir.is_empty())
        .map(Path::new)
        .map(|dir| {
            if dir.ends_with(Path::new("stdlib").join("py")) {
                dir.parent()
                    .and_then(Path::parent)
                    .map_or_else(|| dir.to_path_buf(), Path::to_path_buf)
            } else {
                dir.to_path_buf()
            }
        });
    let prefix = from_stdlib.or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
    });
    prefix
        .map(|prefix| prefix.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `sys.prefix`: the active virtual environment, else the installation
/// prefix.
pub(crate) fn installation_prefix() -> String {
    for variable in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(prefix) = std::env::var_os(variable) {
            if !prefix.is_empty() {
                return PathBuf::from(prefix).to_string_lossy().into_owned();
            }
        }
    }
    base_prefix()
}

/// `sys.builtin_module_names`: the native module names, in table order.
fn optional_attribute_constant(lookup: impl FnOnce() -> i64) -> Option<i64> {
    let value = lookup();
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            exc::clear();
            None
        } else {
            Some(value)
        }
    } else {
        Some(value)
    }
}

/// Constants the runtime computes that the static spec table does not list.
///
/// Everything here is a real property of this build: the `O_*` values are the
/// C library's flags used by `os.open`, the `os.path` names mirror the
/// platform separator rules `os.path.join`/`normpath` already implement, and
/// the pickle protocol numbers are the ones `pickle.dumps` validates against.

/// Cached `sys.stdlib_module_names` set.

/// Cached `importlib._bootstrap` module value, so repeated reads share
/// identity (pkgutil compares/reads it as a module).

/// Cached `importlib._bootstrap_external` module value.
///
/// The runtime has no separate external bootstrap implementation: its surface
/// is `importlib.machinery`, which [`alias_target`] routes every attribute to.
/// The value keeps the Python spelling so `__name__` and `sys.modules` agree
/// with CPython, and repeated reads share identity.

/// Additional `os.open` flags. The static `os` spec declares the core eight;
/// the rest are the C library values this build links against, so a caller
/// passing them to `os.open` gets the descriptor the kernel would create.
fn os_flag_constant(name: &str) -> Option<i64> {
    if name == "linesep" {
        return Some(value::str_from_bytes(b"\n"));
    }
    Some(encode_int(match name {
        "O_EXCL" => libc::O_EXCL as i64,
        "O_NOFOLLOW" => libc::O_NOFOLLOW as i64,
        "O_DIRECTORY" => libc::O_DIRECTORY as i64,
        "O_SYNC" => libc::O_SYNC as i64,
        "O_DSYNC" => libc::O_DSYNC as i64,
        "O_ASYNC" => libc::O_ASYNC as i64,
        "O_NONBLOCK" | "O_NDELAY" => libc::O_NONBLOCK as i64,
        "O_ACCMODE" => (libc::O_RDONLY | libc::O_WRONLY | libc::O_RDWR) as i64,
        // POSIX has no binary/text distinction; the constant exists so code
        // that passes it unconditionally (CPython's `_pyio`) still compiles.
        "O_BINARY" => 0,
        "SEEK_DATA" => 3,
        "SEEK_HOLE" => 4,
        _ => return None,
    }))
}

/// `os.path`'s path-flavour constants. `os.path` on POSIX follows the same
/// separator rules as `os`; `altsep` is `None` and `extsep` is `.`.
fn os_path_constant(name: &str) -> Option<i64> {
    Some(match name {
        "sep" => {
            let sep = if cfg!(windows) { "\\" } else { "/" };
            value::str_from_bytes(sep.as_bytes())
        }
        "altsep" => {
            if cfg!(windows) {
                value::str_from_bytes(b"/")
            } else {
                NONE
            }
        }
        "pathsep" => {
            let pathsep = if cfg!(windows) { ";" } else { ":" };
            value::str_from_bytes(pathsep.as_bytes())
        }
        "extsep" => value::str_from_bytes(b"."),
        "curdir" => value::str_from_bytes(b"."),
        "pardir" => value::str_from_bytes(b".."),
        // POSIX filenames are byte strings decoded as UTF-8 with
        // `surrogateescape`, so arbitrary Unicode names are supported.
        "supports_unicode_filenames" => value::TRUE,
        // CPython 3.14's `os.path.ALLOW_MISSING`: a unique sentinel that
        // `pathlib` passes to distinguish "argument omitted" from an explicit
        // `None`. It is a cached instance so identity comparisons hold across
        // `os.path`/`posixpath`/`ntpath` spellings.
        "ALLOW_MISSING" => os_path_allow_missing(),
        _ => return None,
    })
}

/// Cached `os.path.ALLOW_MISSING` sentinel.
fn os_path_allow_missing() -> i64 {
    const KEY: &str = "os.path.ALLOW_MISSING";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let class = value::class_new("ALLOW_MISSING".to_string(), NONE, Vec::new());
    let class_roots = heap::root_values(&[class]);
    let sentinel = value::instance_new(class);
    let sentinel_roots = heap::root_values(&[sentinel]);
    globals::registry_set(KEY, sentinel);
    heap::release_roots(sentinel_roots);
    heap::release_roots(class_roots);
    sentinel
}

// __future__

/// `__future__._Feature.__init__(optionalRelease, mandatoryRelease,
/// compiler_flag)`: CPython's release-record class carries the three
/// attributes the standard library reads (`codeop`/`doctest` use
/// `compiler_flag`).
fn constant_value(module: &str, name: &str) -> i64 {
    // Directory-owned modules may compute constants the central spec only
    // names; a `None` answer falls through to the remaining inline arms.
    if let Some(definition) = registry::lookup(module) {
        if let Some(constant) = definition.constant_module {
            if let Some(value) = constant(module, name) {
                return value;
            }
        }
        if let Some(constant) = definition.constant {
            if let Some(value) = constant(name) {
                return value;
            }
        }
    }
    match (module, name) {
        ("os", "name") => {
            let name = if cfg!(windows) { "nt" } else { "posix" };
            value::str_from_bytes(name.as_bytes())
        }
        ("os", "sep") => {
            let sep = if cfg!(windows) { "\\" } else { "/" };
            value::str_from_bytes(sep.as_bytes())
        }
        // `os.pardir` is `'..'` on every platform; `posixpath` uses it
        // directly when joining relative paths.
        ("os", "pardir") => value::str_from_bytes(b".."),
        ("os", "curdir") => value::str_from_bytes(b"."),
        ("os", "extsep") => value::str_from_bytes(b"."),
        // The `PATH` list separator, `:` on POSIX and `;` on Windows.
        ("os", "pathsep") => {
            let pathsep = if cfg!(windows) { ";" } else { ":" };
            value::str_from_bytes(pathsep.as_bytes())
        }
        ("os", "environ") => environ_dict(),
        // `os.PathLike` is the abstract base of path objects; Hydro path values
        // are plain strings (`pathlib.Path` included), so the class carries no
        // members and exists for attribute/import compatibility.
        ("os", "PathLike") => value::class_new("PathLike".to_string(), NONE, Vec::new()),
        ("os", "devnull") => {
            let devnull = if cfg!(windows) { "nul" } else { "/dev/null" };
            value::str_from_bytes(devnull.as_bytes())
        }
        ("os", "F_OK") => encode_int(libc::F_OK as i64),
        ("os", "X_OK") => encode_int(libc::X_OK as i64),
        ("os", "W_OK") => encode_int(libc::W_OK as i64),
        ("os", "R_OK") => encode_int(libc::R_OK as i64),
        // `file_control` flags for `os.open`: the libc bit values (identical
        // on every supported Unix; Windows has no `os.open` here).
        ("os", "O_RDONLY") => encode_int(libc::O_RDONLY as i64),
        ("os", "O_WRONLY") => encode_int(libc::O_WRONLY as i64),
        ("os", "O_RDWR") => encode_int(libc::O_RDWR as i64),
        ("os", "O_CREAT") => encode_int(libc::O_CREAT as i64),
        ("os", "O_TRUNC") => encode_int(libc::O_TRUNC as i64),
        ("os", "O_APPEND") => encode_int(libc::O_APPEND as i64),
        ("os", "O_CLOEXEC") => encode_int(libc::O_CLOEXEC as i64),
        ("os", "O_NOCTTY") => encode_int(libc::O_NOCTTY as i64),
        // `altsep` is `None` on POSIX; `defpath` is the POSIX default search
        // path; `WNOHANG` is the non-blocking `waitpid` flag.
        ("os", "altsep") => {
            if cfg!(windows) {
                value::str_from_bytes(b"\\")
            } else {
                NONE
            }
        }
        ("os", "defpath") => {
            if cfg!(windows) {
                value::str_from_bytes(b".;C:\\bin")
            } else {
                value::str_from_bytes(b":/bin:/usr/bin")
            }
        }
        ("os", "WNOHANG") => encode_int(os_wnohang()),
        // `os.SEEK_*` shares the `io` whence values.
        ("os", "SEEK_SET") => encode_int(0),
        ("os", "SEEK_CUR") => encode_int(1),
        ("os", "SEEK_END") => encode_int(2),
        // Constants the runtime computes from the C library and the platform's
        // own path/flag rules.
        ("os", name) => os_flag_constant(name).unwrap_or_else(|| missing_attribute("os", name)),
        ("os.path", name) => {
            os_path_constant(name).unwrap_or_else(|| missing_attribute("os.path", name))
        }
        _ => missing_attribute(module, name),
    }
}

/// Cached placeholder class for a `collections` name Hydro does not model
/// yet (`deque`, `ChainMap`). Both module spellings must return one identity.

/// Fresh dict for `os.environ`. Keys and values are inserted as they are
/// allocated; lossy conversion keeps non-UTF-8 entries from panicking.
fn environ_dict() -> i64 {
    let dict = value::dict_new(Vec::new());
    for (name, contents) in std::env::vars_os() {
        let key = value::str_alloc(name.to_string_lossy().into_owned());
        let item = value::str_alloc(contents.to_string_lossy().into_owned());
        if let Some(mut entries) = value::dict_pairs_mut(dict) {
            entries.set(key, item);
        }
        crate::heap::write_barrier_edge(dict, key);
        crate::heap::write_barrier_edge(dict, item);
    }
    dict
}

// random

/// Global generator behind the module-level `random` functions. Seeded from
/// the environment on first use.
static GLOBAL_RANDOM: LazyLock<value::RandomState> = LazyLock::new(value::RandomState::new);

/// CPython's `system_alias`: the marketing names for the systems whose kernel
/// name differs. `platform()` only applies it when `aliased=True`.

/// `platform.python_build()`: CPython's `_sys_version()[4:6]`.
///
/// The build number is the text between `(` (and an optional `#`) and the
/// first comma, and the build date is the date and time fields inside the
/// parentheses joined by a space. Hydro's `sys.version` is
/// `<version> (Hydro <crate version>)`, so the build number is
/// `Hydro <crate version>` and the build date is empty.

/// `platform.uname()`: the six-field `uname_result` namedtuple.
///
/// The identity fields mirror the individual `platform` helpers, so
/// `platform.uname().machine == platform.machine()` and the value unpacks in
/// CPython's `system, node, release, version, machine, processor` order.

// math

/// Numeric view for the classification predicates (`isfinite`, `isnan`,
/// `isinf`, `isclose`). CPython converts every argument through `float`, so
/// integers are accepted (including `BigInt`s that fit a `float`) and a
/// `BigInt` outside the `float` range raises `OverflowError` instead of
/// silently becoming an infinity.
fn os_path_arg(function: &str, arg: i64) -> Option<&'static str> {
    if let Some(path) = value::as_path_like(arg) {
        return Some(path);
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{}() argument must be a path string, not {}",
            function,
            value::type_name(arg)
        ),
    );
    None
}

/// Lexically normalises an absolute path: drops `.` components and resolves
/// `..` without touching the filesystem (like `os.path.normpath`).
fn normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            std::path::Component::RootDir => out.push(std::path::MAIN_SEPARATOR.to_string()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push("..");
                }
            }
            std::path::Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// `posixpath.basename` semantics: the text after the last separator,
/// including the empty result for a trailing separator.
fn path_basename(path: &str) -> String {
    match path.rfind(std::path::MAIN_SEPARATOR) {
        Some(index) => path[index + 1..].to_string(),
        None => path.to_string(),
    }
}

/// `posixpath.dirname` semantics: the text up to the last separator with
/// trailing separators removed, except for a pure root.
fn path_dirname(path: &str) -> String {
    let separator = std::path::MAIN_SEPARATOR;
    let Some(index) = path.rfind(separator) else {
        return String::new();
    };
    let head = &path[..=index];
    if head.chars().all(|ch| ch == separator) {
        return head.to_string();
    }
    head.trim_end_matches(separator).to_string()
}

/// Splits a trailing extension. A leading dot in the file name is part of the
/// name, and a trailing dot is an (empty) extension, like `os.path.splitext`.
fn path_splitext(path: &str) -> (String, String) {
    let separator = std::path::MAIN_SEPARATOR;
    let start = path.rfind(separator).map_or(0, |index| index + 1);
    let Some(dot) = path[start..].rfind('.') else {
        return (path.to_string(), String::new());
    };
    if dot == 0 {
        return (path.to_string(), String::new());
    }
    let cut = start + dot;
    (path[..cut].to_string(), path[cut..].to_string())
}

fn os_path_join(args: &[i64]) -> i64 {
    let mut joined = String::new();
    for arg in args {
        let Some(part) = os_path_arg("join", *arg) else {
            return NONE;
        };
        if std::path::Path::new(part).is_absolute() {
            joined.clear();
            joined.push_str(part);
        } else if joined.is_empty() {
            joined.push_str(part);
        } else {
            if !joined.ends_with(std::path::MAIN_SEPARATOR) {
                joined.push(std::path::MAIN_SEPARATOR);
            }
            joined.push_str(part);
        }
    }
    value::str_alloc(joined)
}

fn os_path_predicate(function: &str, value: i64, accept: fn(&std::fs::Metadata) -> bool) -> i64 {
    let Some(path) = os_path_arg(function, value) else {
        return NONE;
    };
    match std::fs::metadata(path) {
        Ok(metadata) if accept(&metadata) => TRUE,
        Ok(_) => FALSE,
        Err(_) => FALSE,
    }
}

/// `os.path.getsize(filename)`: `os.stat(filename).st_size` as an integer.
fn os_path_getsize(value: i64) -> i64 {
    let Some(path) = os_path_arg("getsize", value) else {
        return NONE;
    };
    match std::fs::metadata(path) {
        Ok(metadata) => stat_int(i128::from(metadata.len())),
        Err(error) => os_stat_error(error, path),
    }
}

/// `os.path.getmtime`/`getatime`/`getctime`: the matching `os.stat` timestamp
/// as seconds since the Unix epoch. The platform accessor decides which field
/// is read; a metadata error raises the same OSError as `os.stat`.
fn os_path_gettime(
    function: &str,
    value: i64,
    field: fn(&std::fs::Metadata) -> std::io::Result<SystemTime>,
) -> i64 {
    let Some(path) = os_path_arg(function, value) else {
        return NONE;
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return os_stat_error(error, path),
    };
    let time = match field(&metadata) {
        Ok(time) => time,
        Err(error) => return os_stat_error(error, path),
    };
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64(),
        // A timestamp before the epoch is negative; `Duration` cannot carry
        // the sign, so subtract it explicitly.
        Err(error) => -error.duration().as_secs_f64(),
    };
    value::float_new(seconds)
}

/// `os.path.isabs(path)`: whether the path is absolute under POSIX rules
/// (a leading separator). A `TypeError` is pending for non-path arguments.
fn os_path_isabs(value: i64) -> i64 {
    let Some(path) = os_path_arg("isabs", value) else {
        return NONE;
    };
    if std::path::Path::new(path).is_absolute() {
        TRUE
    } else {
        FALSE
    }
}

fn os_path_abspath(value: i64) -> i64 {
    let Some(path) = os_path_arg("abspath", value) else {
        return NONE;
    };
    let path = std::path::Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) if path.as_os_str().is_empty() => cwd,
            Ok(cwd) => cwd.join(path),
            Err(error) => {
                return exc::raise_with_message(OS_ERROR, &format!("abspath: {error}"));
            }
        }
    };
    value::str_alloc(normalize_path(&absolute).to_string_lossy().into_owned())
}

fn os_path_split_pair(value: i64) -> i64 {
    let Some(path) = os_path_arg("split", value) else {
        return NONE;
    };
    let head = value::str_alloc(path_dirname(path));
    let tail = value::str_alloc(path_basename(path));
    value::tuple_new(vec![head, tail])
}

fn os_path_splitext_pair(value: i64) -> i64 {
    let Some(path) = os_path_arg("splitext", value) else {
        return NONE;
    };
    let (root, extension) = path_splitext(path);
    let root = value::str_alloc(root);
    let extension = value::str_alloc(extension);
    value::tuple_new(vec![root, extension])
}

/// `os.path.normcase(path)`: on POSIX this is the identity (CPython's
/// `posixpath.normcase` returns the path unchanged).
fn os_path_normcase(value: i64) -> i64 {
    match os_path_arg("normcase", value) {
        Some(path) => value::str_alloc(path.to_string()),
        None => NONE,
    }
}

/// Borrows a path operand for the `os.path` functions that follow CPython's
/// `str`/`bytes` split: `bytes` stays raw, everything path-like is text.
enum OsPathOperand {
    Text(&'static str),
    Bytes(Vec<u8>),
}

/// Converts an `os.path` argument into the operand flavour CPython preserves.
///
/// On failure a `TypeError` is pending and `None` is returned.
fn os_path_operand(function: &str, arg: i64) -> Option<OsPathOperand> {
    if let Some(text) = value::as_str(arg) {
        return Some(OsPathOperand::Text(text));
    }
    // `os.fspath` rejects `bytearray`, so a path operand is either a pure
    // `bytes` object or a path-like value.
    if let Some(bytes) = os_bytes_operand(arg) {
        return Some(OsPathOperand::Bytes(bytes));
    }
    if let Some(path) = value::as_path(arg) {
        return Some(OsPathOperand::Text(path.path()));
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{}() argument must be str, bytes or os.PathLike object, not {}",
            function,
            value::type_name(arg)
        ),
    );
    None
}

/// `posixpath.normpath` for raw path bytes: purely lexical, so it never
/// touches the filesystem.
///
/// Every separator run collapses to one, `.` components disappear and `..`
/// removes the preceding component when there is one to remove. A leading
/// `//` is preserved (POSIX leaves exactly-two-slash paths
/// implementation-defined), while `///` and longer runs collapse to `/`.
fn posix_normpath_bytes(path: &[u8]) -> Vec<u8> {
    if path.is_empty() {
        return b".".to_vec();
    }
    let (slashes, rest) = if path.starts_with(b"//") && path.get(2) != Some(&b'/') {
        (2usize, &path[2..])
    } else if path.starts_with(b"/") {
        (1usize, &path[1..])
    } else {
        (0usize, path)
    };
    let mut components: Vec<&[u8]> = Vec::new();
    for component in rest.split(|byte| *byte == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if component == b".." {
            // A leading `..` in a relative path and a `..` after another `..`
            // are kept; an absolute path absorbs any excess `..` at its root.
            if (slashes == 0 && components.is_empty())
                || components.last().is_some_and(|last| *last == b"..")
            {
                components.push(component);
            } else if !components.is_empty() {
                components.pop();
            }
            continue;
        }
        components.push(component);
    }
    let mut normalized = Vec::with_capacity(path.len());
    normalized.extend(std::iter::repeat_n(b'/', slashes));
    for (index, component) in components.iter().enumerate() {
        if index > 0 {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(component);
    }
    if normalized.is_empty() {
        normalized.push(b'.');
    }
    normalized
}

/// `os.path.normpath(path)`: lexical POSIX normalisation, returning `bytes`
/// for a `bytes` operand and `str` otherwise.
fn os_path_normpath(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("normpath", arg) else {
        return NONE;
    };
    match operand {
        OsPathOperand::Text(path) => {
            let normalized = posix_normpath_bytes(path.as_bytes());
            // Normalisation only inserts/removes ASCII separators and dots,
            // so a valid UTF-8 operand stays valid.
            match String::from_utf8(normalized) {
                Ok(text) => value::str_alloc(text),
                Err(error) => {
                    value::str_alloc(String::from_utf8_lossy(error.as_bytes()).into_owned())
                }
            }
        }
        OsPathOperand::Bytes(path) => value::bytes_new(posix_normpath_bytes(&path)),
    }
}

/// `os.path.splitdrive(path)`: POSIX has no drive concept, so the drive is
/// always empty and the path is returned unchanged in the operand's flavour.
fn os_path_splitdrive(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("splitdrive", arg) else {
        return NONE;
    };
    let (drive, path) = match operand {
        OsPathOperand::Text(path) => (
            value::str_alloc(String::new()),
            value::str_alloc(path.to_string()),
        ),
        OsPathOperand::Bytes(path) => (value::bytes_new(Vec::new()), value::bytes_new(path)),
    };
    value::tuple_new(vec![drive, path])
}

/// Byte offsets of a `(drive, root, tail)` split into the original operand.
#[derive(Clone, Copy)]
struct SplitRoot {
    /// End of the drive part: `path[..drive_end]`.
    drive_end: usize,
    /// End of the root part: `path[drive_end..root_end]`.
    root_end: usize,
    /// Start of the tail part: `path[tail_start..]`.
    tail_start: usize,
}

impl SplitRoot {
    /// Everything is tail: a relative path with no drive and no root.
    const EMPTY: Self = Self {
        drive_end: 0,
        root_end: 0,
        tail_start: 0,
    };
}

/// `posixpath.splitroot` boundaries.
///
/// A leading `/` is the root, `///` and longer runs collapse to the same
/// single-root split, and a path with exactly two leading slashes keeps both
/// (POSIX leaves that spelling implementation-defined).
fn posix_splitroot(path: &[u8]) -> SplitRoot {
    if path.first() != Some(&b'/') {
        return SplitRoot::EMPTY;
    }
    if path.get(1) != Some(&b'/') || path.get(2) == Some(&b'/') {
        return SplitRoot {
            drive_end: 0,
            root_end: 1,
            tail_start: 1,
        };
    }
    SplitRoot {
        drive_end: 0,
        root_end: 2,
        tail_start: 2,
    }
}

fn nt_is_separator(byte: u8) -> bool {
    byte == b'\\' || byte == b'/'
}

/// `ntpath.splitroot` boundaries over the Windows path grammar.
///
/// The drive is a `X:` letter prefix or the `\\server\share` UNC prefix
/// (including the `\\?\UNC\` long-path spelling), the root is the separator
/// that follows it, and the tail is everything after that separator. Device
/// paths (`\\.\device`) use the same UNC-shaped split without the `UNC`
/// prefix.
fn nt_splitroot(path: &[u8]) -> SplitRoot {
    // Slashes and backslashes are interchangeable separators.
    let normalized = |index: usize| {
        path.get(index)
            .map(|byte| if *byte == b'/' { b'\\' } else { *byte })
    };
    match normalized(0) {
        Some(b'\\') => {
            if normalized(1) != Some(b'\\') {
                // Rooted path without a drive, e.g. `\Windows`.
                return SplitRoot {
                    drive_end: 0,
                    root_end: 1,
                    tail_start: 1,
                };
            }
            // UNC (`\\server\share`, `\\?\UNC\server\share`) and device
            // (`\\.\device`, `\\?\device`) paths.
            let start = if path.len() >= 8 && path[..8].eq_ignore_ascii_case(b"\\\\?\\UNC\\") {
                8
            } else {
                2
            };
            let Some(index) = (start..path.len()).find(|&index| nt_is_separator(path[index]))
            else {
                // An incomplete sharepoint: the whole path is the drive.
                return SplitRoot {
                    drive_end: path.len(),
                    root_end: path.len(),
                    tail_start: path.len(),
                };
            };
            let Some(index2) = (index + 1..path.len()).find(|&index| nt_is_separator(path[index]))
            else {
                return SplitRoot {
                    drive_end: path.len(),
                    root_end: path.len(),
                    tail_start: path.len(),
                };
            };
            SplitRoot {
                drive_end: index2,
                root_end: index2 + 1,
                tail_start: index2 + 1,
            }
        }
        _ => {
            if normalized(1) != Some(b':') {
                // Relative path, e.g. `Windows`.
                return SplitRoot::EMPTY;
            }
            if normalized(2) == Some(b'\\') {
                // Absolute drive path, e.g. `C:\Windows`.
                SplitRoot {
                    drive_end: 2,
                    root_end: 3,
                    tail_start: 3,
                }
            } else {
                // Drive-relative path, e.g. `C:Windows`.
                SplitRoot {
                    drive_end: 2,
                    root_end: 2,
                    tail_start: 2,
                }
            }
        }
    }
}

/// Builds the `(drive, root, tail)` tuple, preserving the operand flavour
/// (str in, str out; bytes in, bytes out).
fn splitroot_result(operand: OsPathOperand, split: SplitRoot) -> i64 {
    match operand {
        OsPathOperand::Text(path) => value::tuple_new(vec![
            value::str_alloc(path[..split.drive_end].to_string()),
            value::str_alloc(path[split.drive_end..split.root_end].to_string()),
            value::str_alloc(path[split.tail_start..].to_string()),
        ]),
        OsPathOperand::Bytes(path) => value::tuple_new(vec![
            value::bytes_new(path[..split.drive_end].to_vec()),
            value::bytes_new(path[split.drive_end..split.root_end].to_vec()),
            value::bytes_new(path[split.tail_start..].to_vec()),
        ]),
    }
}

/// `posixpath.splitroot(path)` on the running platform: `('/')`-rooted
/// absolute paths split as `('', '/', tail)`.
fn os_path_splitroot(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("splitroot", arg) else {
        return NONE;
    };
    let split = match &operand {
        OsPathOperand::Text(path) => posix_splitroot(path.as_bytes()),
        OsPathOperand::Bytes(path) => posix_splitroot(path),
    };
    splitroot_result(operand, split)
}

/// `ntpath.splitroot(path)`: the Windows split, independent of the host.
fn ntpath_splitroot(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let Some(operand) = os_path_operand("splitroot", argument) else {
        return NONE;
    };
    let split = match &operand {
        OsPathOperand::Text(path) => nt_splitroot(path.as_bytes()),
        OsPathOperand::Bytes(path) => nt_splitroot(path),
    };
    splitroot_result(operand, split)
}

/// One component while resolving symlinks.
enum RealpathStep {
    Root,
    Parent,
    Normal(std::ffi::OsString),
}

/// Resolves `path` component by component, following symlinks. Returns the
/// resolved path plus whether a symlink loop (or over-deep expansion) was
/// detected; the non-strict caller keeps the partial result in that case.
fn resolve_symlinks(path: &Path) -> (PathBuf, bool) {
    let mut resolved = PathBuf::new();
    let mut steps: VecDeque<RealpathStep> = VecDeque::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => {
                steps.push_back(RealpathStep::Normal(prefix.as_os_str().to_owned()))
            }
            std::path::Component::RootDir => steps.push_back(RealpathStep::Root),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => steps.push_back(RealpathStep::Parent),
            std::path::Component::Normal(part) => {
                steps.push_back(RealpathStep::Normal(part.to_owned()))
            }
        }
    }
    let mut hops = 0usize;
    while let Some(step) = steps.pop_front() {
        match step {
            RealpathStep::Root => {
                resolved.clear();
                resolved.push(std::path::MAIN_SEPARATOR.to_string());
            }
            RealpathStep::Parent => {
                resolved.pop();
            }
            RealpathStep::Normal(name) => {
                let candidate = resolved.join(&name);
                match std::fs::read_link(&candidate) {
                    Ok(target) => {
                        hops += 1;
                        if hops > 40 {
                            // Non-strict callers keep the resolved prefix;
                            // adding the loop component keeps the spelling
                            // deterministic.
                            resolved.push(name);
                            return (resolved, true);
                        }
                        let mut substituted: VecDeque<RealpathStep> = VecDeque::new();
                        if target.is_absolute() {
                            resolved.clear();
                            resolved.push(std::path::MAIN_SEPARATOR.to_string());
                        }
                        for component in target.components() {
                            match component {
                                std::path::Component::Prefix(prefix) => substituted
                                    .push_back(RealpathStep::Normal(prefix.as_os_str().to_owned())),
                                std::path::Component::RootDir => {
                                    substituted.push_back(RealpathStep::Root)
                                }
                                std::path::Component::CurDir => {}
                                std::path::Component::ParentDir => {
                                    substituted.push_back(RealpathStep::Parent)
                                }
                                std::path::Component::Normal(part) => {
                                    substituted.push_back(RealpathStep::Normal(part.to_owned()))
                                }
                            }
                        }
                        while let Some(step) = steps.pop_front() {
                            substituted.push_back(step);
                        }
                        steps = substituted;
                    }
                    Err(_) => resolved.push(name),
                }
            }
        }
    }
    (resolved, false)
}

/// `os.path.realpath(filename, *, strict=False)`: resolves symlinks and
/// normalises the result. A missing path is returned as an absolute path when
/// `strict` is false, and raises `OSError` when it is true, like CPython.
fn os_path_realpath(value: i64, strict: bool) -> i64 {
    let Some(path) = os_path_arg("realpath", value) else {
        return NONE;
    };
    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) if path.as_os_str().is_empty() => cwd,
            Ok(cwd) => cwd.join(path),
            Err(error) => {
                return exc::raise_with_message(OS_ERROR, &format!("realpath: {error}"));
            }
        }
    };
    let (resolved, looped) = resolve_symlinks(&absolute);
    let resolved = normalize_path(&resolved);
    if strict {
        if looped {
            return exc::raise_with_message(
                OS_ERROR,
                "realpath: too many levels of symbolic links",
            );
        }
        if !resolved.exists() {
            return exc::raise_with_message(
                OS_ERROR,
                &format!(
                    "realpath: no such file or directory: {}",
                    resolved.to_string_lossy()
                ),
            );
        }
    }
    value::str_alloc(resolved.to_string_lossy().into_owned())
}

/// Keyword-aware `os.path` dispatch: `realpath` binds `strict`.
fn os_path_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if function != "realpath" {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("os.path.{function}() does not accept keyword arguments"),
        );
    }
    let mut filename = args.first().copied();
    let mut strict = false;
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "realpath() takes at most 2 arguments ({} given)",
                args.len()
            ),
        );
    }
    for (name, item) in keywords {
        match name.as_str() {
            "filename" => {
                if filename.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "realpath() got multiple values for argument 'filename'",
                    );
                }
                filename = Some(*item);
            }
            "strict" => strict = value::truthy(*item),
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("realpath() got an unexpected keyword argument '{other}'"),
                )
            }
        }
    }
    match filename {
        Some(value_arg) => os_path_realpath(value_arg, strict),
        None => exc::raise_with_message(
            TYPE_ERROR,
            "realpath() missing required argument 'filename'",
        ),
    }
}

/// `os.path`: pure string manipulation plus filesystem predicates.
fn os_path_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "join" => os_path_join(args),
        "basename" => match os_path_arg("basename", args[0]) {
            Some(path) => value::str_alloc(path_basename(path)),
            None => NONE,
        },
        "dirname" => match os_path_arg("dirname", args[0]) {
            Some(path) => value::str_alloc(path_dirname(path)),
            None => NONE,
        },
        "exists" => os_path_predicate("exists", args[0], |_| true),
        "isfile" => os_path_predicate("isfile", args[0], |metadata| metadata.is_file()),
        "isdir" => os_path_predicate("isdir", args[0], |metadata| metadata.is_dir()),
        "getsize" => os_path_getsize(args[0]),
        "getmtime" => os_path_gettime("getmtime", args[0], |metadata| metadata.modified()),
        "getatime" => os_path_gettime("getatime", args[0], |metadata| metadata.accessed()),
        "getctime" => os_path_gettime("getctime", args[0], |metadata| metadata.created()),
        "isabs" => os_path_isabs(args[0]),
        "abspath" => os_path_abspath(args[0]),
        "splitext" => os_path_splitext_pair(args[0]),
        "split" => os_path_split_pair(args[0]),
        "normpath" => os_path_normpath(args[0]),
        "splitdrive" => os_path_splitdrive(args[0]),
        "splitroot" => os_path_splitroot(args[0]),
        "normcase" => os_path_normcase(args[0]),
        "realpath" => os_path_realpath(args[0], args.get(1).is_some_and(|v| value::truthy(*v))),
        "expanduser" => os_path_expanduser(args[0]),
        "islink" => os_path_islink(args[0]),
        "lexists" => os_path_lexists(args[0]),
        "commonpath" => os_path_commonpath(args[0]),
        "commonprefix" => os_path_commonprefix(args[0]),
        "relpath" => os_path_relpath(args),
        "expandvars" => os_path_expandvars(args[0]),
        _ => missing_attribute("os.path", function),
    }
}

// os

/// `os.stat(path, *, dir_fd=None, follow_symlinks=True)`: the metadata of
/// `path` as an `os.stat_result` struct sequence.
///
/// The frontend reorders keyword spellings into the positional slots (padding
/// omitted ones with `None`), so `args` may hold up to three entries. The
/// default follows symlinks (`std::fs::metadata`); `follow_symlinks` false
/// inspects the link itself. `dir_fd` has no runtime representation, so only
/// `None` is accepted. Failures raise the CPython OSError subclass matching the
/// `io::ErrorKind`, worded as `[Errno N] message: 'path'`.
fn os_stat(args: &[i64]) -> i64 {
    let Some(path_value) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "stat() missing required argument 'path' (pos 1)",
        );
    };
    if let Some(dir_fd) = args.get(1).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                exc::NOT_IMPLEMENTED_ERROR,
                "os.stat: dir_fd is not supported",
            );
        }
    }
    let follow_symlinks = match args.get(2).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let Some(path) = value::as_path_like(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "stat() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    let result = if follow_symlinks {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    match result {
        Ok(metadata) => stat_result(&metadata),
        Err(error) => os_stat_error(error, path),
    }
}

/// `os.lstat(path, *, dir_fd=None)`: `os.stat` without following a final
/// symbolic link.
///
/// It reuses the `stat` machinery, so the `stat_result` shape and the OSError
/// subclass/wording are identical; only the lookup differs. `dir_fd` has no
/// runtime representation and, as with `os.stat`, only `None` is accepted.
fn os_lstat(args: &[i64]) -> i64 {
    let Some(path) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "lstat() missing required argument 'path' (pos 1)",
        );
    };
    if let Some(dir_fd) = args.get(1).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                exc::NOT_IMPLEMENTED_ERROR,
                "os.lstat: dir_fd is not supported",
            );
        }
    }
    os_stat(&[path, NONE, FALSE])
}

/// Sequence-field labels plus the named extras of one CPython struct
/// sequence (`os.stat_result`, `os.struct_rusage`, `sys.int_info`).
/// Encodes a metadata integer, promoting past the tagged-integer range.
fn stat_int(number: i128) -> i64 {
    match i64::try_from(number) {
        Ok(small) => {
            value::encode_int(small).unwrap_or_else(|| value::bigint_new(BigInt::from(small)))
        }
        Err(_) => value::bigint_new(BigInt::from(number)),
    }
}

/// Builds `os.stat_result` from real file metadata.
///
/// The first ten slots are the sequence fields; the integer seconds at slots
/// 7-9 are named `st_atime`/`st_mtime`/`st_ctime` by `repr` but are not
/// attributes, exactly like CPython's unnamed fields.
#[cfg(unix)]
fn stat_result(metadata: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    let atime_ns = i128::from(metadata.atime()) * 1_000_000_000 + i128::from(metadata.atime_nsec());
    let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
    let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
    let seconds = |nanos: i128| value::float_new(nanos as f64 / 1_000_000_000.0);
    let whole = |nanos: i128| stat_int(nanos.div_euclid(1_000_000_000));
    structseq_new(
        &STAT_RESULT_LAYOUT,
        vec![
            stat_int(i128::from(metadata.mode())),
            stat_int(i128::from(metadata.ino())),
            stat_int(i128::from(metadata.dev())),
            stat_int(i128::from(metadata.nlink())),
            stat_int(i128::from(metadata.uid())),
            stat_int(i128::from(metadata.gid())),
            stat_int(i128::from(metadata.size())),
            whole(atime_ns),
            whole(mtime_ns),
            whole(ctime_ns),
            seconds(atime_ns),
            seconds(mtime_ns),
            seconds(ctime_ns),
            stat_int(atime_ns),
            stat_int(mtime_ns),
            stat_int(ctime_ns),
            stat_int(i128::from(metadata.blksize())),
            stat_int(i128::from(metadata.blocks())),
            stat_int(i128::from(metadata.rdev())),
        ],
    )
}

/// Non-Unix `os.stat_result`: the portable metadata fields, with zero for the
/// POSIX-only identities.
#[cfg(not(unix))]
fn stat_result(metadata: &std::fs::Metadata) -> i64 {
    use std::time::UNIX_EPOCH;
    let seconds = |time: std::io::Result<SystemTime>| {
        time.ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0.0, |duration| duration.as_secs_f64())
    };
    let atime = seconds(metadata.accessed());
    let mtime = seconds(metadata.modified());
    let ctime = seconds(metadata.created());
    let mode = if metadata.is_dir() {
        0o040755
    } else {
        0o100644
    };
    let atime_ns = stat_int((atime * 1_000_000_000.0) as i128);
    let mtime_ns = stat_int((mtime * 1_000_000_000.0) as i128);
    let ctime_ns = stat_int((ctime * 1_000_000_000.0) as i128);
    structseq_new(
        &STAT_RESULT_LAYOUT,
        vec![
            encode_int(mode),
            encode_int(0),
            encode_int(0),
            encode_int(1),
            encode_int(0),
            encode_int(0),
            stat_int(i128::from(metadata.len())),
            stat_int(atime as i128),
            stat_int(mtime as i128),
            stat_int(ctime as i128),
            value::float_new(atime),
            value::float_new(mtime),
            value::float_new(ctime),
            atime_ns,
            mtime_ns,
            ctime_ns,
            encode_int(4096),
            encode_int(0),
            encode_int(0),
        ],
    )
}

/// Raises the OSError subclass matching `error` with CPython's
/// `[Errno N] message: 'path'` wording.
fn os_stat_error(error: std::io::Error, path: &str) -> i64 {
    let tag = match error.kind() {
        std::io::ErrorKind::NotFound => exc::FILE_NOT_FOUND_ERROR,
        std::io::ErrorKind::PermissionDenied => exc::PERMISSION_ERROR,
        std::io::ErrorKind::AlreadyExists => exc::FILE_EXISTS_ERROR,
        std::io::ErrorKind::NotADirectory => exc::NOT_A_DIRECTORY_ERROR,
        _ => OS_ERROR,
    };
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    match error.raw_os_error() {
        Some(code) => exc::raise_with_message(tag, &format!("[Errno {code}] {detail}: '{path}'")),
        None => exc::raise_with_message(tag, &format!("{detail}: '{path}'")),
    }
}

/// `os.makedirs(name, mode=0o777, exist_ok=False)`: creates `name` and every
/// missing parent directory.
///
/// `exist_ok` tolerates only an existing directory; a pre-existing file (or
/// dangling symlink) still raises `FileExistsError`. `mode` applies to the
/// leaf, while missing parents are created with the default `0o777` (subject
/// to the process umask), like CPython's recursive wrapper. Path errors use
/// CPython's `[Errno N] message: 'path'` wording and the OSError subclass
/// matching the errno.
fn os_makedirs(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let path = if let Some(text) = value::as_str(argument) {
        OsString::from(text)
    } else if let Some(bytes) = os_bytes_operand(argument) {
        os_string_from_bytes(&bytes)
    } else if let Some(path) = value::as_path(argument) {
        OsString::from(path.path())
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "makedirs() argument must be a path string, not {}",
                value::type_name(argument)
            ),
        );
    };
    // The frontend pads omitted keyword arguments with `None`, so `None` in
    // either optional slot selects the default.
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o777,
        Some(argument) => match value::as_integer(argument) {
            Some(mode) => {
                // CPython converts the argument to a C `int` before calling
                // `mkdir`, so wider values overflow and negative values wrap
                // into the mode bits.
                match i32::try_from(mode) {
                    Ok(mode) => (mode as u32) & 0o7777,
                    Err(_) => {
                        return exc::raise_with_message(
                            OVERFLOW_ERROR,
                            "makedirs: mode is out of range for an int",
                        )
                    }
                }
            }
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "makedirs() mode must be an integer, not {}",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    let exist_ok = match args.get(2).copied() {
        None | Some(NONE) => false,
        Some(flag) => value::truthy(flag),
    };
    if os_str_bytes(path.as_os_str()).contains(&0) {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    }
    if path.is_empty() {
        // `mkdir("")` reports ENOENT; `create_dir_all("")` would silently
        // succeed.
        return os_stat_error(std::io::Error::from_raw_os_error(libc::ENOENT), "");
    }
    let path = PathBuf::from(path);
    let display = path.to_string_lossy().into_owned();
    // `os.makedirs` creates missing parents with the default 0o777 mode and
    // applies `mode` to the leaf only; an existing parent is left untouched
    // (even when it is a file, in which case `mkdir` below reports ENOTDIR).
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                // The recursive wrapper fails on the parent it was creating.
                let parent_display = parent.to_string_lossy().into_owned();
                return os_stat_error(error, &parent_display);
            }
        }
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode);
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    match builder.create(&path) {
        Ok(()) => NONE,
        // `mkdir` reports EEXIST for an existing entry. With `exist_ok`, only
        // a directory is tolerated (`os.makedirs`' `path.isdir(name)` check);
        // a file or dangling symlink still raises `FileExistsError`.
        Err(error)
            if exist_ok && error.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() =>
        {
            NONE
        }
        Err(error) => os_stat_error(error, &display),
    }
}

/// `os.WNOHANG`: the `waitpid(2)` non-blocking flag.
fn os_wnohang() -> i64 {
    #[cfg(unix)]
    {
        libc::WNOHANG as i64
    }
    #[cfg(not(unix))]
    {
        1
    }
}

/// `os.waitstatus_to_exitcode(status)`: the exit code encoded in a `waitpid`
/// status — the exit status for a normal exit, `-signum` for a signal death.
///
/// A status that reports neither a normal exit nor a terminating signal (a
/// stopped or continued child) raises `ValueError`, exactly as CPython's
/// `WIFEXITED`/`WIFSIGNALED` check does; a negative or out-of-range status is
/// rejected the same way.
fn os_waitstatus_to_exitcode(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let Some(number) = value::to_bigint(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        );
    };
    let Some(status) = number.to_i64() else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int");
    };
    if !(0..=i64::from(i32::MAX)).contains(&status) {
        return exc::raise_with_message(VALUE_ERROR, "invalid wait status");
    }
    #[cfg(unix)]
    let exitcode = {
        let status = status as i32;
        if libc::WIFEXITED(status) {
            Some(i64::from(libc::WEXITSTATUS(status)))
        } else if libc::WIFSIGNALED(status) {
            Some(-i64::from(libc::WTERMSIG(status)))
        } else {
            None
        }
    };
    // The POSIX wait-status layout (low seven bits: terminating signal, next
    // byte: exit status) for targets without the `libc` macros.
    #[cfg(not(unix))]
    let exitcode = {
        let signal = status & 0x7f;
        if signal == 0 {
            Some((status >> 8) & 0xff)
        } else if signal != 0x7f {
            Some(-signal)
        } else {
            None
        }
    };
    match exitcode {
        Some(exitcode) => encode_int(exitcode),
        None => exc::raise_with_message(VALUE_ERROR, "invalid wait status"),
    }
}

/// `os.system(command)`: runs the command through the C library shell and
/// returns the raw `system(3)` wait status (CPython returns the same value).
///
/// The operand goes through `os.fspath`, so `str`, `bytes` and path objects are
/// accepted and a NUL raises `ValueError`.
fn os_system(args: &[i64]) -> i64 {
    let path = os_fspath(args[0]);
    if failed() {
        return NONE;
    }
    let command = if let Some(text) = value::as_str(path) {
        text.as_bytes().to_vec()
    } else if let Some(bytes) = value::as_bytes(path) {
        bytes.to_vec()
    } else {
        return exc::raise_with_message(TYPE_ERROR, "system() argument must be a path string");
    };
    let Ok(command) = CString::new(command) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    #[cfg(unix)]
    {
        // SAFETY: `command` is NUL-terminated and `system(3)` copies nothing
        // from it after it returns.
        let status = unsafe { libc::system(command.as_ptr()) };
        encode_int(i64::from(status))
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.system is not supported on this platform",
        )
    }
}

/// Encodes a filename as the filesystem representation (`os.fsencode`).
///
/// Hydro's filesystem encoding is UTF-8 and every runtime string is a valid
/// Unicode scalar sequence, so the encoding is the plain UTF-8 form. The
/// `surrogateescape` half is unreachable because the runtime string type
/// cannot hold lone surrogates (documented limit: an undecodable byte sequence
/// cannot be represented after a decode).
fn os_fsencode(args: &[i64]) -> i64 {
    let path = os_fspath(args[0]);
    if failed() {
        return NONE;
    }
    if let Some(bytes) = value::as_bytes(path) {
        return value::bytes_new(bytes.to_vec());
    }
    if let Some(text) = value::as_str(path) {
        return value::bytes_new(crate::modules::codecs::fsencode(text));
    }
    exc::raise_with_message(TYPE_ERROR, "fsencode() argument must be a path string")
}

/// Decodes a filename from the filesystem representation (`os.fsdecode`).
///
/// `str` operands pass through unchanged, exactly like CPython. Because the
/// runtime string type cannot hold the lone surrogates `surrogateescape`
/// would produce, an invalid UTF-8 operand raises `UnicodeDecodeError`
/// instead of silently substituting replacement characters.
fn os_fsdecode(args: &[i64]) -> i64 {
    let path = os_fspath(args[0]);
    if failed() {
        return NONE;
    }
    if let Some(text) = value::as_str(path) {
        return value::str_alloc(text.to_string());
    }
    let Some(bytes) = value::as_bytes(path) else {
        return exc::raise_with_message(TYPE_ERROR, "fsdecode() argument must be a path string");
    };
    value::str_alloc(crate::modules::codecs::fsdecode(bytes))
}

/// `os.getuid`/`geteuid`/`getgid`/`getegid`: the process credentials.
fn os_credential(function: &str) -> i64 {
    #[cfg(unix)]
    {
        // SAFETY: these libc calls take no arguments and cannot fail.
        let id = unsafe {
            match function {
                "getuid" => libc::getuid(),
                "geteuid" => libc::geteuid(),
                "getgid" => libc::getgid(),
                _ => libc::getegid(),
            }
        };
        encode_int(i64::from(id))
    }
    #[cfg(not(unix))]
    {
        let _ = function;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "process credentials are not available on this platform",
        )
    }
}

/// Decodes a file-descriptor argument, matching CPython's conversion errors.
fn os_fd_argument(argument: i64) -> Result<libc::c_int, i64> {
    let Some(fd) = value::as_integer(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        ));
    };
    i32::try_from(fd).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// `os.fsync(fd)` / `os.fdatasync(fd)`.
fn os_sync(args: &[i64], sync: unsafe extern "C" fn(libc::c_int) -> libc::c_int) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: the kernel validates the descriptor and reports EBADF.
    if unsafe { sync(fd) } != 0 {
        return os_error_from_io("fsync", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.close(fd)`: closes the descriptor; an invalid descriptor raises
/// `OSError(EBADF)`.
fn os_close(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: the kernel validates the descriptor and reports EBADF.
        if unsafe { libc::close(fd) } != 0 {
            return os_error_from_io("close", std::io::Error::last_os_error(), None);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.close is not supported on this platform",
        )
    }
}

/// `os.fstat(fd)`: metadata of an open descriptor, shaped exactly like
/// `os.stat`'s `stat_result`.
fn os_fstat(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: `stat` is a plain C struct; `fstat` fills it in and the
        // kernel validates `fd`.
        let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut metadata) } != 0 {
            return os_error_from_io("fstat", std::io::Error::last_os_error(), None);
        }
        stat_result_from_libc(&metadata)
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.fstat is not supported on this platform",
        )
    }
}

/// `os.isatty(fd)`: whether the descriptor refers to a terminal.
fn os_isatty(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    #[cfg(unix)]
    {
        // SAFETY: `isatty` only inspects the descriptor; an invalid one yields
        // 0 and sets errno, exactly like CPython's "not a tty" result.
        value::bool_value(unsafe { libc::isatty(fd) } == 1)
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        FALSE
    }
}

/// `os.getcwdb()`: the current working directory as `bytes`.
fn os_getcwdb() -> i64 {
    let Ok(path) = std::env::current_dir() else {
        return exc::raise_with_message(OS_ERROR, "getcwdb: failed to read the current directory");
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        value::bytes_new(path.as_os_str().as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        value::bytes_new(path.to_string_lossy().as_bytes().to_vec())
    }
}

/// `os.read(fd, n)`: up to `n` bytes from the descriptor. A short result is
/// normal; end of file is `b""`.
fn os_read(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let Some(length) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(args[1])
            ),
        );
    };
    if length < 0 {
        return exc::raise_with_message(OS_ERROR, "[Errno 22] Invalid argument");
    }
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    if length == 0 {
        return value::bytes_new(Vec::new());
    }
    let mut buffer = Vec::new();
    if buffer.try_reserve_exact(length).is_err() {
        return exc::raise_with_message(exc::MEMORY_ERROR, "os.read: out of memory");
    }
    buffer.resize(length, 0);
    #[cfg(unix)]
    {
        loop {
            // SAFETY: the buffer is allocated for `length` bytes and `fd` is
            // validated by the kernel.
            let read = unsafe {
                libc::read(
                    fd,
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    length as libc::size_t,
                )
            };
            if read < 0 {
                let error = std::io::Error::last_os_error();
                // PEP 475: a signal before any data is transferred retries.
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return os_error_from_io("read", error, None);
            }
            buffer.truncate(read as usize);
            return value::bytes_new(buffer);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.read is not supported on this platform",
        )
    }
}

/// `os.write(fd, data)`: writes the bytes-like payload and returns the number
/// of bytes written.
fn os_write(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let Some(data) = value::as_bytes(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name(args[1])
            ),
        );
    };
    if data.is_empty() {
        return encode_int(0);
    }
    #[cfg(unix)]
    {
        loop {
            // SAFETY: the slice is valid for `data.len()` bytes and `fd` is
            // validated by the kernel.
            let written = unsafe {
                libc::write(
                    fd,
                    data.as_ptr() as *const libc::c_void,
                    data.len() as libc::size_t,
                )
            };
            if written < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return os_error_from_io("write", error, None);
            }
            return encode_int(written as i64);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.write is not supported on this platform",
        )
    }
}

/// `os.fdopen(fd, mode="r", buffering=-1)`: wraps an existing descriptor in
/// the runtime's file object.
///
/// Write/append modes hand the descriptor to the file body, so closing the
/// stream closes the descriptor (CPython's default `closefd=True`). Read modes
/// have no seekable descriptor body in this runtime: the descriptor is read to
/// end of file immediately and the returned text/binary file streams that
/// snapshot, then closes the descriptor.
fn os_fdopen(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let mode_text = match args.get(1).copied() {
        None | Some(NONE) => "r".to_string(),
        Some(mode) => match value::as_str(mode) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "fdopen() argument 'mode' must be str, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    let mode = match parse_mode(&mode_text) {
        Ok(mode) => mode,
        Err(message) => return exc::raise_with_message(VALUE_ERROR, &message),
    };
    if let Some(buffering) = args.get(2).copied() {
        if buffering != NONE && value::as_integer(buffering).is_none() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "fdopen() argument 'buffering' must be an integer, not {}",
                    value::type_name(buffering)
                ),
            );
        }
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::io::FromRawFd;
        // SAFETY: the caller transfers ownership of `fd` to the stream,
        // matching `closefd=True`; it must not be used after `fdopen`.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let name = format!("<fd {fd}>");
        if mode.base == 'r' && !mode.plus {
            let mut content = Vec::new();
            if let Err(error) = file.read_to_end(&mut content) {
                return os_error_from_io("fdopen", error, None);
            }
            if mode.binary {
                return value::file_new_read_bytes(name, content);
            }
            match String::from_utf8(content) {
                Ok(text) => value::file_new_read(name, text),
                Err(error) => exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("invalid UTF-8 in input: '{name}': {error}"),
                ),
            }
        } else {
            value::file_new_write(name, mode.base, file, mode.binary)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (fd, mode);
        exc::raise_with_message(
            exc::NOT_IMPLEMENTED_ERROR,
            "os.fdopen is not supported on this platform",
        )
    }
}

/// `os.readlink(path, *, dir_fd=None)`: the target of a symbolic link.
fn os_readlink(args: &[i64]) -> i64 {
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "readlink() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    if let Some(dir_fd) = args.get(1).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                exc::NOT_IMPLEMENTED_ERROR,
                "os.readlink: dir_fd is not supported",
            );
        }
    }
    match std::fs::read_link(path) {
        Ok(target) => value::str_alloc(target.to_string_lossy().into_owned()),
        Err(error) => os_error_from_io("readlink", error, Some(path)),
    }
}

/// `os.strerror(code)`: the system message for an errno value.
fn os_strerror(args: &[i64]) -> i64 {
    let Some(code) = value::as_integer(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(args[0])
            ),
        );
    };
    let Ok(code) = i32::try_from(code) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int");
    };
    // `std` renders the platform message with a trailing `" (os error N)"`
    // suffix; CPython's `strerror` returns only the message.
    let text = std::io::Error::from_raw_os_error(code).to_string();
    let message = text
        .split_once(" (os error")
        .map(|(message, _)| message)
        .unwrap_or(text.as_str());
    value::str_alloc(message.to_string())
}

/// Builds the `os.stat_result` struct sequence from a raw `struct stat`. The
/// slot vector matches [`stat_result`], so `os.stat`, `os.lstat` and
/// `os.fstat` return the same type with the same field order.
#[cfg(unix)]
fn stat_result_from_libc(metadata: &libc::stat) -> i64 {
    let seconds_from_nanos = |nanos: i128| value::float_new(nanos as f64 / 1_000_000_000.0);
    let whole_seconds = |nanos: i128| stat_int(nanos.div_euclid(1_000_000_000));
    let (atime_ns, mtime_ns, ctime_ns) = stat_nanoseconds(metadata);
    structseq_new(
        &STAT_RESULT_LAYOUT,
        vec![
            stat_int(i128::from(metadata.st_mode)),
            stat_int(i128::from(metadata.st_ino)),
            stat_int(i128::from(metadata.st_dev)),
            stat_int(i128::from(metadata.st_nlink)),
            stat_int(i128::from(metadata.st_uid)),
            stat_int(i128::from(metadata.st_gid)),
            stat_int(i128::from(metadata.st_size)),
            whole_seconds(atime_ns),
            whole_seconds(mtime_ns),
            whole_seconds(ctime_ns),
            seconds_from_nanos(atime_ns),
            seconds_from_nanos(mtime_ns),
            seconds_from_nanos(ctime_ns),
            stat_int(atime_ns),
            stat_int(mtime_ns),
            stat_int(ctime_ns),
            stat_int(i128::from(metadata.st_blksize)),
            stat_int(i128::from(metadata.st_blocks)),
            stat_int(i128::from(metadata.st_rdev)),
        ],
    )
}

/// Seconds and nanosecond aliases of a raw `struct stat`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn stat_nanoseconds(metadata: &libc::stat) -> (i128, i128, i128) {
    let atime = i128::from(metadata.st_atime) * 1_000_000_000 + i128::from(metadata.st_atime_nsec);
    let mtime = i128::from(metadata.st_mtime) * 1_000_000_000 + i128::from(metadata.st_mtime_nsec);
    let ctime = i128::from(metadata.st_ctime) * 1_000_000_000 + i128::from(metadata.st_ctime_nsec);
    (atime, mtime, ctime)
}

/// Seconds and nanosecond aliases for Unix platforms whose `struct stat`
/// exposes the second fields but not the `*_nsec` aliases.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn stat_nanoseconds(metadata: &libc::stat) -> (i128, i128, i128) {
    (
        i128::from(metadata.st_atime) * 1_000_000_000,
        i128::from(metadata.st_mtime) * 1_000_000_000,
        i128::from(metadata.st_ctime) * 1_000_000_000,
    )
}

/// `posixpath.expandvars(path)`: replaces `$name` and `${name}` references
/// with environment values.
///
/// A name must start with a letter or `_` and continue with alphanumerics or
/// `_`; an undefined reference (and any `$` not forming one) is left
/// unchanged, exactly like CPython's `posixpath._varprog`. `bytes` operands
/// produce `bytes`, using the raw environment bytes on Unix.
fn os_path_expandvars(arg: i64) -> i64 {
    if let Some(text) = value::as_str(arg) {
        return value::str_alloc(expand_vars_str(text));
    }
    if let Some(bytes) = value::as_bytes(arg) {
        return value::bytes_new(expand_vars_bytes(bytes));
    }
    os_path_arg("expandvars", arg);
    NONE
}

fn expand_vars_str(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '$' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        if index + 1 < chars.len() && chars[index + 1] == '{' {
            if let Some(close) = chars[index + 2..].iter().position(|ch| *ch == '}') {
                let name: String = chars[index + 2..index + 2 + close].iter().collect();
                if let Ok(expanded) = std::env::var(&name) {
                    out.push_str(&expanded);
                    index += close + 3;
                    continue;
                }
            }
            out.push('$');
            index += 1;
            continue;
        }
        let start = index + 1;
        let mut end = start;
        while end < chars.len()
            && (chars[end].is_ascii_alphanumeric() || chars[end] == '_')
            && !(end == start && chars[end].is_ascii_digit())
        {
            end += 1;
        }
        if end == start {
            out.push('$');
            index += 1;
            continue;
        }
        let name: String = chars[start..end].iter().collect();
        if let Ok(expanded) = std::env::var(&name) {
            out.push_str(&expanded);
        } else {
            for ch in &chars[index..end] {
                out.push(*ch);
            }
        }
        index = end;
    }
    out
}

fn expand_vars_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        if index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            if let Some(close) = bytes[index + 2..].iter().position(|byte| *byte == b'}') {
                let name = &bytes[index + 2..index + 2 + close];
                if let Some(expanded) = env_bytes_value(name) {
                    out.extend_from_slice(&expanded);
                    index += close + 3;
                    continue;
                }
            }
            out.push(b'$');
            index += 1;
            continue;
        }
        let start = index + 1;
        let mut end = start;
        while end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
            && !(end == start && bytes[end].is_ascii_digit())
        {
            end += 1;
        }
        if end == start {
            out.push(b'$');
            index += 1;
            continue;
        }
        match env_bytes_value(&bytes[start..end]) {
            Some(expanded) => out.extend_from_slice(&expanded),
            None => out.extend_from_slice(&bytes[index..end]),
        }
        index = end;
    }
    out
}

/// Environment value for a raw byte name, if present.
#[cfg(unix)]
fn env_bytes_value(name: &[u8]) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let os_name = std::ffi::OsStr::from_bytes(name);
    std::env::var_os(os_name).map(|value| value.as_bytes().to_vec())
}

#[cfg(not(unix))]
fn env_bytes_value(name: &[u8]) -> Option<Vec<u8>> {
    let name = std::str::from_utf8(name).ok()?;
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned().into_bytes())
}

/// `os.path.expanduser(path)`: expands a leading `~` or `~user`.
///
/// `~` uses `$HOME`, falling back to the password database; `~user` always
/// uses the password database. An unknown user, a missing home directory or a
/// path that does not start with `~` is returned unchanged, like
/// `posixpath.expanduser`.
fn os_path_expanduser(arg: i64) -> i64 {
    let Some(path) = os_path_arg("expanduser", arg) else {
        return NONE;
    };
    if !path.starts_with('~') {
        return value::str_alloc(path.to_string());
    }
    let separator = std::path::MAIN_SEPARATOR;
    let (prefix, rest) = match path.find(separator) {
        Some(index) => (&path[..index], &path[index..]),
        None => (path, ""),
    };
    let home = if prefix == "~" {
        home_directory()
    } else {
        user_home_directory(&prefix[1..])
    };
    match home {
        Some(home) => {
            let mut expanded = home;
            expanded.push_str(rest);
            value::str_alloc(expanded)
        }
        None => value::str_alloc(path.to_string()),
    }
}

/// Home directory of the current user: `$HOME` when set (even empty), else
/// the password database entry for `getuid()`.
fn home_directory() -> Option<String> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(home.to_string_lossy().into_owned());
    }
    #[cfg(unix)]
    {
        // SAFETY: `getpwuid` returns a pointer into static storage that stays
        // valid until the next passwd call; it is read immediately.
        let entry = unsafe { libc::getpwuid(libc::getuid()) };
        if entry.is_null() {
            return None;
        }
        // SAFETY: `entry` is non-null and `pw_dir` is either NUL or a
        // NUL-terminated string owned by the passwd entry.
        let directory = unsafe { (*entry).pw_dir };
        if directory.is_null() {
            return None;
        }
        // SAFETY: `directory` is a valid NUL-terminated C string.
        Some(
            unsafe { CStr::from_ptr(directory) }
                .to_string_lossy()
                .into_owned(),
        )
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Home directory of `user`, or `None` when the account does not exist.
fn user_home_directory(user: &str) -> Option<String> {
    #[cfg(unix)]
    {
        let name = CString::new(user).ok()?;
        // SAFETY: `getpwnam` returns a pointer into static storage that stays
        // valid until the next passwd call; it is read immediately.
        let entry = unsafe { libc::getpwnam(name.as_ptr()) };
        if entry.is_null() {
            return None;
        }
        // SAFETY: `entry` is non-null and `pw_dir` is either NUL or a
        // NUL-terminated string owned by the passwd entry.
        let directory = unsafe { (*entry).pw_dir };
        if directory.is_null() {
            return None;
        }
        // SAFETY: `directory` is a valid NUL-terminated C string.
        Some(
            unsafe { CStr::from_ptr(directory) }
                .to_string_lossy()
                .into_owned(),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = user;
        None
    }
}

/// `os.path.islink(path)`: whether the final component is a symbolic link.
/// Missing paths and inaccessible parents report `False`, never an exception.
fn os_path_islink(arg: i64) -> i64 {
    let Some(path) = os_path_arg("islink", arg) else {
        return NONE;
    };
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => value::bool_value(metadata.file_type().is_symlink()),
        Err(_) => FALSE,
    }
}

/// `os.path.lexists(path)`: whether the path exists, without following a final
/// symbolic link (a dangling link still exists).
fn os_path_lexists(arg: i64) -> i64 {
    let Some(operand) = os_path_operand("lexists", arg) else {
        return NONE;
    };
    let path = match operand {
        OsPathOperand::Text(path) => PathBuf::from(path),
        OsPathOperand::Bytes(path) => PathBuf::from(os_string_from_bytes(&path)),
    };
    value::bool_value(std::fs::symlink_metadata(path).is_ok())
}

/// The path operands of a `commonpath`/`commonprefix` argument.
///
/// CPython accepts any sequence; Hydro accepts the sequence types the runtime
/// materialises without consuming user iterators (`list` and `tuple`).
fn os_path_sequence(function: &str, arg: i64) -> Option<Vec<i64>> {
    if let Some(items) = value::as_list(arg) {
        return Some(items.to_vec());
    }
    if let Some(items) = value::as_tuple(arg) {
        return Some(items.to_vec());
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{function}() argument must be a sequence, not {}",
            value::type_name(arg)
        ),
    );
    None
}

/// Converts every element of a path sequence to its raw bytes plus whether the
/// sequence is the `bytes` flavour. Mixed flavours report CPython's TypeError.
fn os_path_sequence_bytes(function: &str, items: &[i64]) -> Option<(Vec<Vec<u8>>, bool)> {
    let mut paths = Vec::with_capacity(items.len());
    let mut bytes_mode: Option<bool> = None;
    for &item in items {
        let operand = os_path_operand(function, item)?;
        let (raw, is_bytes) = match operand {
            OsPathOperand::Text(path) => (path.as_bytes().to_vec(), false),
            OsPathOperand::Bytes(path) => (path, true),
        };
        if let Some(mode) = bytes_mode {
            if mode != is_bytes {
                exc::raise_with_message(
                    TYPE_ERROR,
                    "Can't mix strings and bytes in path components",
                );
                return None;
            }
        } else {
            bytes_mode = Some(is_bytes);
        }
        paths.push(raw);
    }
    Some((paths, bytes_mode.unwrap_or(false)))
}

/// `os.path.commonprefix(paths)`: the character-wise common leading substring,
/// not a path-component prefix.
///
/// An empty sequence returns the empty string, as CPython's wrapper does. The
/// result keeps the operand flavour (`bytes` in, `bytes` out).
fn os_path_commonprefix(arg: i64) -> i64 {
    let Some(items) = os_path_sequence("commonprefix", arg) else {
        return NONE;
    };
    if items.is_empty() {
        return value::str_alloc(String::new());
    }
    let Some((paths, bytes_mode)) = os_path_sequence_bytes("commonprefix", &items) else {
        return NONE;
    };
    if bytes_mode {
        let mut prefix = paths[0].clone();
        for path in &paths[1..] {
            let length = prefix
                .iter()
                .zip(path)
                .take_while(|(left, right)| left == right)
                .count();
            prefix.truncate(length);
        }
        value::bytes_new(prefix)
    } else {
        let mut prefix = String::from_utf8_lossy(&paths[0]).into_owned();
        for path in &paths[1..] {
            let other = String::from_utf8_lossy(path);
            let length = prefix
                .chars()
                .zip(other.chars())
                .take_while(|(left, right)| left == right)
                .count();
            let cut = prefix
                .char_indices()
                .nth(length)
                .map_or(prefix.len(), |(index, _)| index);
            prefix.truncate(cut);
        }
        value::str_alloc(prefix)
    }
}

/// Non-empty path components of an already-normalised POSIX path.
fn posix_components(path: &[u8]) -> Vec<&[u8]> {
    path.split(|byte| *byte == b'/')
        .filter(|component| !component.is_empty())
        .collect()
}

/// `os.path.commonpath(paths)`: the longest common path-component prefix.
///
/// Empty input is a `ValueError`, and absolute and relative spellings cannot
/// be mixed, exactly like CPython's `posixpath.commonpath`.
fn os_path_commonpath(arg: i64) -> i64 {
    let Some(items) = os_path_sequence("commonpath", arg) else {
        return NONE;
    };
    if items.is_empty() {
        return exc::raise_with_message(VALUE_ERROR, "commonpath() arg is an empty sequence");
    }
    let Some((paths, bytes_mode)) = os_path_sequence_bytes("commonpath", &items) else {
        return NONE;
    };
    if paths.len() == 1 {
        return if bytes_mode {
            value::bytes_new(paths[0].clone())
        } else {
            value::str_alloc(String::from_utf8_lossy(&paths[0]).into_owned())
        };
    }
    let absolute = paths[0].first() == Some(&b'/');
    if paths
        .iter()
        .any(|path| (path.first() == Some(&b'/')) != absolute)
    {
        return exc::raise_with_message(VALUE_ERROR, "Can't mix absolute and relative paths");
    }
    let normalized: Vec<Vec<u8>> = paths
        .iter()
        .map(|path| posix_normpath_bytes(path))
        .collect();
    let split: Vec<Vec<&[u8]>> = normalized
        .iter()
        .map(|path| posix_components(path))
        .collect();
    let mut prefix_len = 0usize;
    'outer: for index in 0..split[0].len() {
        let component = split[0][index];
        for components in &split[1..] {
            if components.get(index).copied() != Some(component) {
                break 'outer;
            }
        }
        prefix_len += 1;
    }
    let mut result: Vec<u8> = Vec::new();
    if absolute {
        result.push(b'/');
    }
    for (index, component) in split[0][..prefix_len].iter().enumerate() {
        if index > 0 {
            result.push(b'/');
        }
        result.extend_from_slice(component);
    }
    if bytes_mode {
        value::bytes_new(result)
    } else {
        value::str_alloc(String::from_utf8_lossy(&result).into_owned())
    }
}

/// Absolute, lexically normalised POSIX path bytes (`posixpath.abspath`).
fn os_path_absolute_bytes(path: &[u8]) -> Option<Vec<u8>> {
    if path.first() == Some(&b'/') {
        return Some(posix_normpath_bytes(path));
    }
    let cwd = std::env::current_dir().ok()?;
    let mut joined = os_str_bytes(cwd.as_os_str());
    if !path.is_empty() {
        joined.push(b'/');
        joined.extend_from_slice(path);
    }
    Some(posix_normpath_bytes(&joined))
}

/// `os.path.relpath(path, start=os.curdir)`: the relative path from `start`.
///
/// Both operands are made absolute lexically (no symlink resolution), then the
/// common directory components are dropped and the remaining `start`
/// components become `..`, matching `posixpath.relpath`. The result keeps the
/// `path` operand's flavour.
fn os_path_relpath(args: &[i64]) -> i64 {
    let path_arg = args[0];
    let Some(operand) = os_path_operand("relpath", path_arg) else {
        return NONE;
    };
    let (path, bytes_mode) = match operand {
        OsPathOperand::Text(path) => (path.as_bytes().to_vec(), false),
        OsPathOperand::Bytes(path) => (path, true),
    };
    let start_arg = args.get(1).copied().unwrap_or(NONE);
    let start = if start_arg == NONE {
        b".".to_vec()
    } else {
        let Some(start_operand) = os_path_operand("relpath", start_arg) else {
            return NONE;
        };
        match start_operand {
            OsPathOperand::Text(text) if !bytes_mode => text.as_bytes().to_vec(),
            OsPathOperand::Bytes(bytes) if bytes_mode => bytes,
            _ => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "Can't mix strings and bytes in path components",
                )
            }
        }
    };
    let (Some(path_abs), Some(start_abs)) = (
        os_path_absolute_bytes(&path),
        os_path_absolute_bytes(&start),
    ) else {
        return exc::raise_with_message(OS_ERROR, "relpath: cannot read the current directory");
    };
    let path_parts = posix_components(&path_abs);
    let start_parts = posix_components(&start_abs);
    let mut common = 0usize;
    while common < path_parts.len()
        && common < start_parts.len()
        && path_parts[common] == start_parts[common]
    {
        common += 1;
    }
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for _ in common..start_parts.len() {
        parts.push(b"..".to_vec());
    }
    for part in &path_parts[common..] {
        parts.push(part.to_vec());
    }
    let result = if parts.is_empty() {
        b".".to_vec()
    } else {
        let mut joined = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                joined.push(b'/');
            }
            joined.extend_from_slice(part);
        }
        joined
    };
    if bytes_mode {
        value::bytes_new(result)
    } else {
        value::str_alloc(String::from_utf8_lossy(&result).into_owned())
    }
}

/// Keyword-aware `os` dispatch. Only `os.listdir` declares dynamic keywords;
/// its single `path` parameter has already been moved into the positional
/// slot by the binder, so any remaining name is unknown.
fn os_call_kw(function: &str, args: &[i64], keywords: Vec<(String, i64)>) -> i64 {
    if function == "register_at_fork" {
        for (name, _) in keywords {
            match name.as_str() {
                "before" | "after_in_child" | "after_in_parent" => {}
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "os.register_at_fork() got an unexpected keyword argument '{name}'"
                        ),
                    )
                }
            }
        }
        return NONE;
    }
    // `os.lstat(path, *, dir_fd=None)` is the only os function whose spec
    // currently declares a keyword. The runtime accepts `dir_fd=None` (there
    // is no descriptor-relative lookup yet) and rejects unknown or non-None
    // values with the same errors as the positional path.
    if function == "lstat" {
        let path = args.first().copied().unwrap_or(NONE);
        let mut dir_fd = args.get(1).copied().unwrap_or(NONE);
        for (name, value) in keywords {
            match name.as_str() {
                "dir_fd" => dir_fd = value,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("os.lstat() got an unexpected keyword argument '{name}'"),
                    )
                }
            }
        }
        return os_lstat(&[path, dir_fd]);
    }
    if function == "chmod" || function == "mknod" {
        // `chmod(path, mode, *, dir_fd=None, follow_symlinks=True)` and
        // `mknod(path, mode=0o600, device=0, *, dir_fd=None)`. A spec may
        // declare the keyword-only names as leading parameters (the binder
        // then places them positionally); anything still in `keywords` is
        // one of these slots and must fill it exactly once.
        let mut bound = args.to_vec();
        for (name, value) in keywords {
            let slot = match (function, name.as_str()) {
                ("chmod", "dir_fd") => 2,
                ("chmod", "follow_symlinks") => 3,
                ("mknod", "dir_fd") => 3,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("os.{function}() got an unexpected keyword argument '{name}'"),
                    )
                }
            };
            while bound.len() <= slot {
                bound.push(NONE);
            }
            if bound[slot] != NONE {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("os.{function}() got multiple values for argument '{name}'"),
                );
            }
            bound[slot] = value;
        }
        return if function == "chmod" {
            os_chmod(&bound)
        } else {
            os_mknod(&bound)
        };
    }
    if let Some((name, _)) = keywords.into_iter().next() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("os.{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    os_call(function, args)
}

/// `os.mkdir(path, mode=0o777, *, dir_fd=None)`: creates one directory with
/// the requested permission bits (subject to the process umask), through
/// `mkdir(2)` so `mode` is honoured instead of using `std::fs` defaults.
fn os_mkdir(args: &[i64]) -> i64 {
    if let Some(&dir_fd) = args.get(2) {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.mkdir: dir_fd is not supported",
            );
        }
    }
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "mkdir() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o777,
        Some(mode) => match value::as_integer(mode) {
            Some(mode) => mode,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mkdir() mode must be an integer, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(std::ffi::OsStr::new(path).as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a valid NUL-terminated path for this call.
        let result = unsafe { libc::mkdir(c_path.as_ptr(), mode as libc::mode_t) };
        if result != 0 {
            return os_error_from_io("mkdir", std::io::Error::last_os_error(), Some(path));
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        match std::fs::create_dir(path) {
            Ok(()) => NONE,
            Err(error) => os_error_from_io("mkdir", error, Some(path)),
        }
    }
}

/// `os.chown(path, uid, gid, *, dir_fd=None, follow_symlinks=True)`.
fn os_chown(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(uid) = args.get(1).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "chown() uid must be an integer");
    };
    let Some(gid) = args.get(2).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "chown() gid must be an integer");
    };
    if args.get(3).copied().is_some_and(|dir_fd| dir_fd != NONE) {
        return exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.chown: dir_fd is not supported");
    }
    let follow_symlinks = match args.get(4).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let Some(path) = value::as_path_like(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "chown() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(std::ffi::OsStr::new(path).as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is NUL-terminated and the ids are plain integers.
        let result = unsafe {
            if follow_symlinks {
                libc::chown(c_path.as_ptr(), uid as libc::uid_t, gid as libc::gid_t)
            } else {
                libc::fchownat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    uid as libc::uid_t,
                    gid as libc::gid_t,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            }
        };
        if result != 0 {
            return os_stat_error(std::io::Error::last_os_error(), path);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid, follow_symlinks);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "chown: ownership is unavailable on this platform",
        )
    }
}

/// `os.utime(path, times=None, *, ns=None, dir_fd=None,
/// follow_symlinks=True)`.
///
/// `times` is a `(atime, mtime)` pair in seconds (floats are accepted), `ns`
/// is the same pair in nanoseconds, and neither means "now".
fn os_utime(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    if args.get(3).copied().is_some_and(|dir_fd| dir_fd != NONE) {
        return exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.utime: dir_fd is not supported");
    }
    let follow_symlinks = match args.get(4).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let Some(path) = value::as_path_like(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "utime() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    let times_arg = args.get(1).copied().unwrap_or(NONE);
    let ns_arg = args.get(2).copied().unwrap_or(NONE);
    if times_arg != NONE && ns_arg != NONE {
        return exc::raise_with_message(
            VALUE_ERROR,
            "utime: you may specify either 'times' or 'ns' but not both",
        );
    }
    let pair = |value: i64| -> Option<(i64, i64)> {
        let items = value::as_tuple(value)
            .map(|items| items.to_vec())
            .or_else(|| value::as_list(value).map(|items| items.to_vec()))?;
        if items.len() != 2 {
            return None;
        }
        Some((items[0], items[1]))
    };
    let timespec = |seconds: f64| libc::timespec {
        tv_sec: seconds.floor() as libc::time_t,
        tv_nsec: ((seconds.fract()) * 1_000_000_000.0).round() as libc::c_long,
    };
    let mut stamp = [libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_NOW,
    }; 2];
    if ns_arg != NONE {
        let Some((atime, mtime)) = pair(ns_arg) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: ns must be a pair of integers");
        };
        let Some(atime) = value::as_integer(atime) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: ns values must be integers");
        };
        let Some(mtime) = value::as_integer(mtime) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: ns values must be integers");
        };
        stamp[0] = libc::timespec {
            tv_sec: (atime / 1_000_000_000) as libc::time_t,
            tv_nsec: (atime % 1_000_000_000) as libc::c_long,
        };
        stamp[1] = libc::timespec {
            tv_sec: (mtime / 1_000_000_000) as libc::time_t,
            tv_nsec: (mtime % 1_000_000_000) as libc::c_long,
        };
    } else if times_arg != NONE {
        let Some((atime, mtime)) = pair(times_arg) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                "utime: times must be a (atime, mtime) pair",
            );
        };
        let (Some(atime), Some(mtime)) = (value::as_float(atime), value::as_float(mtime)) else {
            return exc::raise_with_message(TYPE_ERROR, "utime: times values must be numbers");
        };
        stamp = [timespec(atime), timespec(mtime)];
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(std::ffi::OsStr::new(path).as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        let flags = if follow_symlinks {
            0
        } else {
            libc::AT_SYMLINK_NOFOLLOW
        };
        // SAFETY: `c_path` is NUL-terminated and `stamp` holds two valid
        // `timespec` values.
        let result =
            unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), stamp.as_ptr(), flags) };
        if result != 0 {
            return os_stat_error(std::io::Error::last_os_error(), path);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (stamp, follow_symlinks);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "utime: timestamps are unavailable on this platform",
        )
    }
}

/// `os.chmod(path, mode, *, dir_fd=None, follow_symlinks=True)`.
///
/// The permission bits go straight to `chmod(2)` (or `fchmodat(2)` with
/// `AT_SYMLINK_NOFOLLOW` when links must not be followed) so every mode bit
/// reaches the filesystem, including the setuid/setgid/sticky bits that
/// `std::fs::set_permissions` would round-trip through a lossier
/// representation. Platforms whose `fchmodat` cannot avoid following a link
/// report CPython's `NotImplementedError`, and a non-`None` `dir_fd` is
/// rejected like the other descriptor-relative `os` entry points.
fn os_chmod(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(mode) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "chmod() missing required argument 'mode' (pos 2)",
        );
    };
    let Some(mode) = value::as_integer(mode) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "chmod() mode must be an integer, not {}",
                value::type_name(mode)
            ),
        );
    };
    if let Some(dir_fd) = args.get(2).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.chmod: dir_fd is not supported",
            );
        }
    }
    let follow_symlinks = match args.get(3).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    };
    let Some(path) = value::as_path_like(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "chmod() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(std::ffi::OsStr::new(path).as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a NUL-terminated path and the mode is a plain
        // bitfield; both calls only read their arguments.
        let result = unsafe {
            if follow_symlinks {
                libc::chmod(c_path.as_ptr(), mode as libc::mode_t)
            } else {
                libc::fchmodat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    mode as libc::mode_t,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            }
        };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if !follow_symlinks
                && matches!(
                    error.raw_os_error(),
                    Some(code) if code == libc::ENOTSUP || code == libc::EOPNOTSUPP
                )
            {
                return exc::raise_with_message(
                    NOT_IMPLEMENTED_ERROR,
                    "chmod: follow_symlinks unavailable on this platform",
                );
            }
            return os_stat_error(error, path);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (mode, follow_symlinks);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "chmod: mode bits are unavailable on this platform",
        )
    }
}

/// `os.mknod(path, mode=0o600, device=0, *, dir_fd=None)`.
///
/// This is the real `mknod(2)`: a regular file, FIFO, socket or (where the
/// process holds `CAP_MKNOD`) device node is created according to the file
/// type bits in `mode`. The kernel's verdict is authoritative, so an
/// unprivileged device-node request surfaces its `OSError`/`EPERM` unchanged
/// instead of being special-cased.
fn os_mknod(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    if let Some(dir_fd) = args.get(3).copied() {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.mknod: dir_fd is not supported",
            );
        }
    }
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o600,
        Some(mode) => match value::as_integer(mode) {
            Some(mode) => mode,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mknod() mode must be an integer, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    let device = match args.get(2).copied() {
        None | Some(NONE) => 0,
        Some(device) => match value::as_integer(device) {
            Some(device) => device,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mknod() device must be an integer, not {}",
                        value::type_name(device)
                    ),
                )
            }
        },
    };
    let Some(path) = value::as_path_like(path_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "mknod() argument must be a path string, not {}",
                value::type_name(path_value)
            ),
        );
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(std::ffi::OsStr::new(path).as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a NUL-terminated path; `mknod` only reads the
        // pointed-to string and the scalar mode/device arguments.
        let result =
            unsafe { libc::mknod(c_path.as_ptr(), mode as libc::mode_t, device as libc::dev_t) };
        if result != 0 {
            // CPython's `mknod` reports the bare errno (no filename), keeping
            // the OSError subtype implied by the code.
            return os_error_from_io("mknod", std::io::Error::last_os_error(), None);
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (mode, device);
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "mknod unavailable on this platform")
    }
}

/// `os.getpgrp()`: the process group of the calling process.
fn os_getpgrp(_args: &[i64]) -> i64 {
    #[cfg(unix)]
    {
        // SAFETY: `getpgrp` has no preconditions and cannot fail.
        encode_int(i64::from(unsafe { libc::getpgrp() }))
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getpgrp unavailable")
    }
}

/// `os.getpgid(pid)`: the process group of `pid`.
fn os_getpgid(args: &[i64]) -> i64 {
    let Some(pid) = args.first().copied().and_then(value::as_integer) else {
        let argument = args.first().copied().unwrap_or(NONE);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "getpgid() argument must be an integer, not {}",
                value::type_name(argument)
            ),
        );
    };
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "getpgid(): pid is out of range");
    };
    #[cfg(unix)]
    {
        // SAFETY: `getpgid` accepts any pid value; the kernel reports errors.
        let result = unsafe { libc::getpgid(pid) };
        if result == -1 {
            return os_error_from_io("getpgid", std::io::Error::last_os_error(), None);
        }
        encode_int(i64::from(result))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getpgid unavailable")
    }
}

/// `os.mkfifo(path, mode=0o666, *, dir_fd=None)`: creates a FIFO.
fn os_mkfifo(args: &[i64]) -> i64 {
    if let Some(&dir_fd) = args.get(2) {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "os.mkfifo: dir_fd is not supported",
            );
        }
    }
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(path) = os_path_os_string(path_value) else {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "mkfifo() argument must be a path, not {}",
                value::type_name(path_value)
            ),
        );
    };
    let mode = match args.get(1).copied() {
        None | Some(NONE) => 0o666,
        Some(mode) => match value::as_integer(mode) {
            Some(mode) => match libc::mode_t::try_from(mode & 0o7777) {
                Ok(mode) => mode,
                Err(_) => {
                    return exc::raise_with_message(
                        OVERFLOW_ERROR,
                        "mkfifo(): mode is out of range",
                    )
                }
            },
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "mkfifo() mode must be an integer, not {}",
                        value::type_name(mode)
                    ),
                )
            }
        },
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        // SAFETY: `c_path` is a valid NUL-terminated path.
        let result = unsafe { libc::mkfifo(c_path.as_ptr(), mode) };
        if result != 0 {
            let shown = path.to_string_lossy().into_owned();
            return os_error_from_io("mkfifo", std::io::Error::last_os_error(), Some(&shown));
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.mkfifo unavailable")
    }
}

/// Builds `os.struct_rusage` from a `libc::rusage`.
#[cfg(unix)]
fn os_rusage_value(usage: &libc::rusage) -> i64 {
    let timeval = |time: libc::timeval| {
        value::float_new(time.tv_sec as f64 + time.tv_usec as f64 / 1_000_000.0)
    };
    structseq_new(
        &RUSAGE_LAYOUT,
        vec![
            timeval(usage.ru_utime),
            timeval(usage.ru_stime),
            stat_int(i128::from(usage.ru_maxrss)),
            stat_int(i128::from(usage.ru_ixrss)),
            stat_int(i128::from(usage.ru_idrss)),
            stat_int(i128::from(usage.ru_isrss)),
            stat_int(i128::from(usage.ru_minflt)),
            stat_int(i128::from(usage.ru_majflt)),
            stat_int(i128::from(usage.ru_nswap)),
            stat_int(i128::from(usage.ru_inblock)),
            stat_int(i128::from(usage.ru_oublock)),
            stat_int(i128::from(usage.ru_msgsnd)),
            stat_int(i128::from(usage.ru_msgrcv)),
            stat_int(i128::from(usage.ru_nsignals)),
            stat_int(i128::from(usage.ru_nvcsw)),
            stat_int(i128::from(usage.ru_nivcsw)),
        ],
    )
}

/// Shared body of `os.wait3(options)` and `os.wait4(pid, options)`.
///
/// Both return CPython's `(pid, status, rusage)` triple; a `WNOHANG` call
/// that has no child to report yields `(0, 0, zeroed rusage)`.
#[cfg(unix)]
fn os_wait_rusage(pid: Option<i64>, options: i64) -> i64 {
    let Ok(options) = libc::c_int::try_from(options) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "wait: options is out of range");
    };
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let mut status: libc::c_int = 0;
    // SAFETY: `usage` and `status` are valid writable buffers.
    let reaped = unsafe {
        match pid {
            Some(pid) => {
                let Ok(pid) = libc::pid_t::try_from(pid) else {
                    return exc::raise_with_message(OVERFLOW_ERROR, "wait4(): pid is out of range");
                };
                libc::wait4(pid, &mut status, options, &mut usage)
            }
            None => libc::wait4(-1, &mut status, options, &mut usage),
        }
    };
    if reaped == -1 {
        return os_error_from_io("wait", std::io::Error::last_os_error(), None);
    }
    let reaped = encode_int(i64::from(reaped));
    let status = encode_int(i64::from(status));
    let usage = os_rusage_value(&usage);
    let roots = heap::root_values(&[reaped, status, usage]);
    let triple = value::tuple_new(vec![reaped, status, usage]);
    heap::release_roots(roots);
    triple
}

#[cfg(unix)]
fn os_wait3(args: &[i64]) -> i64 {
    let options = match args.first().copied() {
        None | Some(NONE) => 0,
        Some(options) => match value::as_integer(options) {
            Some(options) => options,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "wait3() argument must be an integer, not {}",
                        value::type_name(options)
                    ),
                )
            }
        },
    };
    os_wait_rusage(None, options)
}

#[cfg(not(unix))]
fn os_wait3(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.wait3 unavailable")
}

#[cfg(unix)]
fn os_wait4(args: &[i64]) -> i64 {
    let pid = args.first().copied().unwrap_or(NONE);
    let options = args.get(1).copied().unwrap_or(NONE);
    let (Some(pid), Some(options)) = (value::as_integer(pid), value::as_integer(options)) else {
        return exc::raise_with_message(TYPE_ERROR, "wait4() arguments must be integers");
    };
    os_wait_rusage(Some(pid), options)
}

#[cfg(not(unix))]
fn os_wait4(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.wait4 unavailable")
}

/// Bytes of an extended-attribute name: `str` is UTF-8 encoded, `bytes` is
/// used verbatim.
fn os_xattr_name(argument: i64) -> Option<Vec<u8>> {
    if let Some(text) = value::as_str(argument) {
        return Some(text.as_bytes().to_vec());
    }
    os_bytes_operand(argument)
}

/// Path/name/argument triple shared by the extended-attribute calls.
fn os_xattr_targets(
    args: &[i64],
    attribute_slot: Option<usize>,
) -> Option<(CString, Option<CString>)> {
    let path_value = args.first().copied().unwrap_or(NONE);
    let path = os_path_os_string(path_value)?;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let name = match attribute_slot {
        Some(slot) => {
            let argument = args.get(slot).copied().unwrap_or(NONE);
            let bytes = os_xattr_name(argument)?;
            Some(CString::new(bytes).ok()?)
        }
        None => None,
    };
    Some((path, name))
}

/// `os.getxattr(path, attribute, *, follow_symlinks=True)`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_getxattr(args: &[i64]) -> i64 {
    let Some((path, Some(name))) = os_xattr_targets(args, Some(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "getxattr() arguments must be str or bytes");
    };
    let follow = args.get(2).copied().is_none_or(value::truthy);
    let call = |buffer: *mut libc::c_void, size: usize| -> isize {
        // SAFETY: the caller supplies a buffer of `size` bytes (or NULL/0).
        unsafe {
            if follow {
                libc::getxattr(path.as_ptr(), name.as_ptr(), buffer, size)
            } else {
                libc::lgetxattr(path.as_ptr(), name.as_ptr(), buffer, size)
            }
        }
    };
    let size = call(std::ptr::null_mut(), 0);
    if size < 0 {
        return os_error_from_io("getxattr", std::io::Error::last_os_error(), None);
    }
    let mut buffer = vec![0u8; size as usize];
    if size > 0 {
        let read = call(buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        if read < 0 {
            return os_error_from_io("getxattr", std::io::Error::last_os_error(), None);
        }
        buffer.truncate(read as usize);
    }
    value::bytes_new(buffer)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_getxattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.getxattr unavailable")
}

/// `os.setxattr(path, attribute, value, flags=0, *, follow_symlinks=True)`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_setxattr(args: &[i64]) -> i64 {
    let Some((path, Some(name))) = os_xattr_targets(args, Some(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "setxattr() arguments must be str or bytes");
    };
    let Some(data) = args.get(2).copied().and_then(value::as_bytes) else {
        return exc::raise_with_message(TYPE_ERROR, "setxattr() value must be bytes");
    };
    let flags = args
        .get(3)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(0);
    let Ok(flags) = libc::c_int::try_from(flags) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "setxattr(): flags is out of range");
    };
    let follow = args.get(4).copied().is_none_or(value::truthy);
    // SAFETY: `data` lives for the call and `path`/`name` are NUL-terminated.
    let result = unsafe {
        if follow {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                data.as_ptr().cast(),
                data.len(),
                flags,
            )
        } else {
            libc::lsetxattr(
                path.as_ptr(),
                name.as_ptr(),
                data.as_ptr().cast(),
                data.len(),
                flags,
            )
        }
    };
    if result != 0 {
        return os_error_from_io("setxattr", std::io::Error::last_os_error(), None);
    }
    NONE
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_setxattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.setxattr unavailable")
}

/// `os.listxattr(path, *, follow_symlinks=True)`: the attribute names.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_listxattr(args: &[i64]) -> i64 {
    let path_value = args.first().copied().unwrap_or(NONE);
    let Some(path) = os_path_os_string(path_value) else {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(TYPE_ERROR, "listxattr() argument must be a path");
    };
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    let follow = args.get(1).copied().is_none_or(value::truthy);
    let call = |buffer: *mut libc::c_char, size: usize| -> isize {
        // SAFETY: the caller supplies a buffer of `size` bytes (or NULL/0).
        unsafe {
            if follow {
                libc::listxattr(path.as_ptr(), buffer, size)
            } else {
                libc::llistxattr(path.as_ptr(), buffer, size)
            }
        }
    };
    let size = call(std::ptr::null_mut(), 0);
    if size < 0 {
        return os_error_from_io("listxattr", std::io::Error::last_os_error(), None);
    }
    let mut buffer = vec![0u8; size as usize];
    if size > 0 {
        let read = call(buffer.as_mut_ptr() as *mut libc::c_char, buffer.len());
        if read < 0 {
            return os_error_from_io("listxattr", std::io::Error::last_os_error(), None);
        }
        buffer.truncate(read as usize);
    }
    let as_bytes = value::as_bytes(path_value).is_some();
    let mut items = Vec::new();
    let mut roots = Vec::new();
    for name in buffer
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let item = if as_bytes {
            value::bytes_new(name.to_vec())
        } else {
            value::str_from_bytes(name)
        };
        roots.push(heap::root_values(&[item]));
        items.push(item);
    }
    let list = value::list_new(items);
    for root in roots.into_iter().rev() {
        heap::release_roots(root);
    }
    list
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_listxattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.listxattr unavailable")
}

/// `os.removexattr(path, attribute, *, follow_symlinks=True)`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_removexattr(args: &[i64]) -> i64 {
    let Some((path, Some(name))) = os_xattr_targets(args, Some(1)) else {
        return exc::raise_with_message(TYPE_ERROR, "removexattr() arguments must be str or bytes");
    };
    let follow = args.get(2).copied().is_none_or(value::truthy);
    // SAFETY: `path` and `name` are NUL-terminated C strings.
    let result = unsafe {
        if follow {
            libc::removexattr(path.as_ptr(), name.as_ptr())
        } else {
            libc::lremovexattr(path.as_ptr(), name.as_ptr())
        }
    };
    if result != 0 {
        return os_error_from_io("removexattr", std::io::Error::last_os_error(), None);
    }
    NONE
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn os_removexattr(_args: &[i64]) -> i64 {
    exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.removexattr unavailable")
}

// `os.popen` (CPython's `_wrap_close` semantics)
//
// The child is a real POSIX shell process. Its stream is read/written through
// the runtime's own buffered handles; `close` waits for the process and
// returns `None` for a zero exit status or the wait status (`code << 8`) for a
// non-zero one, exactly like `Lib/os.py`'s `popen`.

struct PopenState {
    child: Option<std::process::Child>,
    reader: Option<std::io::BufReader<std::process::ChildStdout>>,
    writer: Option<std::process::ChildStdin>,
    binary: bool,
}

static POPENS: LazyLock<Mutex<HashMap<u64, PopenState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static POPEN_IDS: AtomicU64 = AtomicU64::new(1);

fn popen_registry() -> MutexGuard<'static, HashMap<u64, PopenState>> {
    POPENS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const POPEN_ID: &str = "_hydro_popen_id";

/// Cached class of the object `os.popen` returns.
fn popen_class() -> i64 {
    const KEY: &str = "os.popen.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = [
        ("read", "popen.read"),
        ("readline", "popen.readline"),
        ("readlines", "popen.readlines"),
        ("write", "popen.write"),
        ("writelines", "popen.writelines"),
        ("close", "popen.close"),
        ("flush", "popen.flush"),
        ("__enter__", "popen.__enter__"),
        ("__exit__", "popen.__exit__"),
        ("__iter__", "popen.__iter__"),
        ("__next__", "popen.__next__"),
    ];
    let mut entries = Vec::with_capacity(methods.len() + 1);
    let mut values = Vec::with_capacity(methods.len() + 1);
    for (method, function_name) in methods {
        let function = value::native_function_new("os", function_name, 2);
        values.push(function);
        entries.push((method.to_string(), function));
    }
    let roots = heap::root_values(&values);
    let class = value::class_new("popen".to_string(), NONE, entries);
    let class_roots = heap::root_values(&[class]);
    // `closed` is a real instance attribute the close path updates.
    value::class_set_attr(class, "closed".to_string(), FALSE);
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

fn popen_id(instance: i64) -> Option<u64> {
    value::instance_attr(instance, POPEN_ID)
        .and_then(value::as_integer)
        .and_then(|id| u64::try_from(id).ok())
}

fn popen_is_closed(instance: i64) -> bool {
    value::instance_attr(instance, "closed").is_some_and(value::truthy)
}

fn popen_set_closed(instance: i64) {
    value::instance_setattr(instance, "closed".to_string(), TRUE);
}

/// `os.popen(cmd, mode='r', buffering=-1)`: the CPython `_wrap_close` object.
fn os_popen(args: &[i64]) -> i64 {
    let command_value = args.first().copied().unwrap_or(NONE);
    let Some(command) = value::as_str(command_value) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "invalid cmd type ({}, expected string)",
                value::type_name(command_value)
            ),
        );
    };
    let mode = match args.get(1).copied() {
        None | Some(NONE) => "r".to_string(),
        Some(mode) => match value::as_str(mode) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("invalid mode type ({})", value::type_name(mode)),
                )
            }
        },
    };
    if mode != "r" && mode != "w" && mode != "rb" && mode != "wb" {
        return exc::raise_with_message(VALUE_ERROR, &format!("invalid mode '{mode}'"));
    }
    if let Some(buffering) = args.get(2).copied() {
        if buffering == NONE || value::as_integer(buffering) == Some(0) {
            return exc::raise_with_message(
                VALUE_ERROR,
                "popen() does not support unbuffered streams",
            );
        }
    }
    const SHELLS: [&str; 2] = ["/bin/sh", "/usr/bin/sh"];
    let Some(shell) = SHELLS
        .iter()
        .find(|shell| std::path::Path::new(shell).exists())
    else {
        return os_error_from_io(
            "popen",
            std::io::Error::new(std::io::ErrorKind::NotFound, "no shell found"),
            None,
        );
    };
    let mut command_builder = std::process::Command::new(shell);
    command_builder.arg("-c").arg(command);
    let binary = mode.ends_with('b');
    if mode.starts_with('r') {
        command_builder.stdout(std::process::Stdio::piped());
    } else {
        command_builder.stdin(std::process::Stdio::piped());
    }
    let mut child = match command_builder.spawn() {
        Ok(child) => child,
        Err(error) => return os_error_from_io("popen", error, None),
    };
    let reader = child.stdout.take().map(std::io::BufReader::new);
    let writer = child.stdin.take();
    let id = POPEN_IDS.fetch_add(1, Ordering::Relaxed);
    popen_registry().insert(
        id,
        PopenState {
            child: Some(child),
            reader,
            writer,
            binary,
        },
    );
    let instance = value::instance_new(popen_class());
    let roots = heap::root_values(&[instance]);
    value::instance_setattr(instance, POPEN_ID.to_string(), encode_int(id as i64));
    value::instance_setattr(instance, "closed".to_string(), FALSE);
    heap::release_roots(roots);
    instance
}

fn popen_io_closed_error() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.")
}

fn popen_read_bytes(instance: i64, size: Option<i64>) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let id = popen_id(instance)?;
    let mut state = popen_registry();
    let entry = state.get_mut(&id)?;
    let mut reader = entry.reader.take()?;
    let mut data = Vec::new();
    let result = match size {
        Some(limit) if limit >= 0 => reader
            .by_ref()
            .take(limit as u64)
            .read_to_end(&mut data)
            .map(|_| ()),
        _ => reader.read_to_end(&mut data).map(|_| ()),
    };
    entry.reader = Some(reader);
    match result {
        Ok(()) => Some(data),
        Err(error) => {
            os_error_from_io("popen", error, None);
            None
        }
    }
}

fn popen_readline_bytes(instance: i64, size: Option<i64>) -> Option<Vec<u8>> {
    use std::io::BufRead as _;
    use std::io::Read as _;
    let id = popen_id(instance)?;
    let mut state = popen_registry();
    let entry = state.get_mut(&id)?;
    let mut reader = entry.reader.take()?;
    let mut data = Vec::new();
    let limit = size.filter(|limit| *limit > 0).map(|limit| limit as u64);
    let result = match limit {
        Some(limit) => reader
            .by_ref()
            .take(limit)
            .read_until(b'\n', &mut data)
            .map(|_| ()),
        None => reader.read_until(b'\n', &mut data).map(|_| ()),
    };
    entry.reader = Some(reader);
    match result {
        Ok(()) => Some(data),
        Err(error) => {
            os_error_from_io("popen", error, None);
            None
        }
    }
}

fn popen_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, &format!("popen.{method}() missing self"));
    };
    match method {
        "__enter__" => instance,
        "__exit__" => {
            popen_close(instance);
            FALSE
        }
        "__iter__" => instance,
        "__next__" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let Some(line) = popen_readline_bytes(instance, None) else {
                return NONE;
            };
            if line.is_empty() {
                return exc::raise_with_message(exc::STOP_ITERATION, "");
            }
            popen_text_value(instance, line)
        }
        "read" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let size = match args.get(1).copied() {
                None | Some(NONE) => None,
                Some(size) => match value::as_integer(size) {
                    Some(size) => Some(size),
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "read() argument must be an integer, not {}",
                                value::type_name(size)
                            ),
                        )
                    }
                },
            };
            let Some(data) = popen_read_bytes(instance, size) else {
                return NONE;
            };
            popen_text_value(instance, data)
        }
        "readline" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let size = match args.get(1).copied() {
                None | Some(NONE) => None,
                Some(size) => match value::as_integer(size) {
                    Some(size) => Some(size),
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "readline() argument must be an integer",
                        )
                    }
                },
            };
            let Some(data) = popen_readline_bytes(instance, size) else {
                return NONE;
            };
            popen_text_value(instance, data)
        }
        "readlines" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let Some(data) = popen_read_bytes(instance, None) else {
                return NONE;
            };
            let mut items = Vec::new();
            let mut roots = Vec::new();
            let mut start = 0;
            while start < data.len() {
                let end = data[start..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(data.len(), |offset| start + offset + 1);
                let item = popen_text_value(instance, data[start..end].to_vec());
                roots.push(heap::root_values(&[item]));
                items.push(item);
                start = end;
            }
            let list = value::list_new(items);
            for root in roots.into_iter().rev() {
                heap::release_roots(root);
            }
            list
        }
        "write" | "writelines" => {
            if popen_is_closed(instance) {
                return popen_io_closed_error();
            }
            let Some(id) = popen_id(instance) else {
                return popen_io_closed_error();
            };
            let entries: Vec<Vec<u8>> = if method == "write" {
                let Some(text) = args.get(1).copied().and_then(value::as_str) else {
                    return exc::raise_with_message(TYPE_ERROR, "write() argument must be str");
                };
                vec![text.as_bytes().to_vec()]
            } else {
                let iterable = args.get(1).copied().unwrap_or(NONE);
                let mut collected = Vec::new();
                let iterator = iter::iter_new(iterable);
                if exc::pending() {
                    return NONE;
                }
                loop {
                    let mut item = NONE;
                    if iter::iter_next(iterator, &mut item) == 0 || exc::pending() {
                        break;
                    }
                    let Some(text) = value::as_str(item) else {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "writelines() argument must be an iterable of str",
                        );
                    };
                    collected.push(text.as_bytes().to_vec());
                }
                if exc::pending() {
                    return NONE;
                }
                collected
            };
            use std::io::Write as _;
            let mut state = popen_registry();
            let Some(entry) = state.get_mut(&id) else {
                return popen_io_closed_error();
            };
            let Some(writer) = entry.writer.as_mut() else {
                return exc::raise_with_message(OS_ERROR, "popen: stream is not writable");
            };
            let mut written = 0;
            for chunk in entries {
                match writer.write_all(&chunk) {
                    Ok(()) => written += chunk.len(),
                    Err(error) => return os_error_from_io("popen", error, None),
                }
            }
            match writer.flush() {
                Ok(()) => {
                    if method == "writelines" {
                        NONE
                    } else {
                        encode_int(written as i64)
                    }
                }
                Err(error) => os_error_from_io("popen", error, None),
            }
        }
        "flush" => {
            use std::io::Write as _;
            let Some(id) = popen_id(instance) else {
                return popen_io_closed_error();
            };
            let mut state = popen_registry();
            let Some(entry) = state.get_mut(&id) else {
                return popen_io_closed_error();
            };
            match entry.writer.as_mut() {
                Some(writer) => match writer.flush() {
                    Ok(()) => NONE,
                    Err(error) => os_error_from_io("popen", error, None),
                },
                None => NONE,
            }
        }
        "close" => popen_close(instance),
        _ => missing_attribute("os", method),
    }
}

/// Converts a slice of the child's output into the stream's text or bytes.
fn popen_text_value(instance: i64, data: Vec<u8>) -> i64 {
    let binary = popen_id(instance)
        .is_some_and(|id| popen_registry().get(&id).is_some_and(|state| state.binary));
    if binary {
        value::bytes_new(data)
    } else {
        value::str_alloc(String::from_utf8_lossy(&data).into_owned())
    }
}

/// `close()`: drops the stream, waits for the child and reports the wait
/// status like `Lib/os.py`'s `_wrap_close`.
fn popen_close(instance: i64) -> i64 {
    let Some(id) = popen_id(instance) else {
        popen_set_closed(instance);
        return NONE;
    };
    let state = popen_registry().remove(&id);
    popen_set_closed(instance);
    let Some(mut state) = state else {
        return NONE;
    };
    state.reader = None;
    state.writer = None;
    let Some(mut child) = state.child.take() else {
        return NONE;
    };
    match child.wait() {
        Ok(status) if status.code() == Some(0) => NONE,
        Ok(status) => {
            let code = status.code().unwrap_or(-1);
            encode_int(i64::from(code) << 8)
        }
        Err(error) => os_error_from_io("popen", error, None),
    }
}

/// `os.remove(path, *, dir_fd=None)` / `os.unlink(path, *, dir_fd=None)`:
/// removes one file. `dir_fd` is accepted only as `None`; descriptor-relative
/// lookup has no runtime representation, matching `os.stat`/`os.lstat`.
fn os_remove_path(function: &str, args: &[i64]) -> i64 {
    if let Some(&dir_fd) = args.get(1) {
        if dir_fd != NONE {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                &format!("os.{function}: dir_fd is not supported"),
            );
        }
    }
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    match std::fs::remove_file(path) {
        Ok(()) => NONE,
        Err(error) => {
            exc::raise_with_message(OS_ERROR, &format!("{function}: {error}: '{}'", path))
        }
    }
}

/// `os.rmdir(path, *, dir_fd=None)`: remove one empty directory. `dir_fd` is
/// accepted only as `None`; descriptor-relative lookup has no runtime
/// representation, matching `os.remove`/`os.unlink`.
fn os_rmdir(args: &[i64]) -> i64 {
    if args.get(1).copied().is_some_and(|dir_fd| dir_fd != NONE) {
        return exc::raise_with_message(NOT_IMPLEMENTED_ERROR, "os.rmdir: dir_fd is not supported");
    }
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "rmdir() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    match std::fs::remove_dir(path) {
        Ok(()) => NONE,
        Err(error) => exc::raise_with_message(OS_ERROR, &format!("rmdir: {error}: '{path}'")),
    }
}

fn os_call(function: &str, args: &[i64]) -> i64 {
    if let Some(result) = structseq_method_call("os", function, args) {
        return result;
    }
    if let Some(method) = function.strip_prefix("popen.") {
        return popen_method(method, args);
    }
    match function {
        "getpgrp" => os_getpgrp(args),
        "getpgid" => os_getpgid(args),
        "mkfifo" => os_mkfifo(args),
        "wait3" => os_wait3(args),
        "wait4" => os_wait4(args),
        "popen" => os_popen(args),
        "getxattr" => os_getxattr(args),
        "setxattr" => os_setxattr(args),
        "listxattr" => os_listxattr(args),
        "removexattr" => os_removexattr(args),
        "getpid" => encode_int(i64::from(std::process::id())),
        "getppid" => encode_int(parent_pid()),
        "cpu_count" => encode_int(cpu_count()),
        "process_cpu_count" => encode_int(process_cpu_count()),
        "umask" => os_umask(args),
        "getcwd" => match std::env::current_dir() {
            Ok(path) => value::str_alloc(path.to_string_lossy().into_owned()),
            Err(err) => {
                exc::raise_with_message(crate::exc::RUNTIME_ERROR, &format!("getcwd: {err}"))
            }
        },
        "chdir" => {
            let path = if let Some(text) = value::as_str(args[0]) {
                std::path::PathBuf::from(text)
            } else if let Some(bytes) = value::as_bytes(args[0]) {
                use std::os::unix::ffi::OsStringExt;
                std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
            } else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "chdir() argument must be a path, not {}",
                        value::type_name(args[0])
                    ),
                );
            };
            match std::env::set_current_dir(path) {
                Ok(()) => NONE,
                Err(err) => exc::raise_with_message(crate::exc::OS_ERROR, &format!("chdir: {err}")),
            }
        }
        "makedev" | "major" | "minor" => {
            let number = |index: usize| {
                value::as_integer(args[index]).ok_or_else(|| {
                    format!(
                        "{function}() argument {} must be an integer, not {}",
                        index + 1,
                        value::type_name(args[index])
                    )
                })
            };
            let result = (|| -> Result<i64, String> {
                if function == "makedev" {
                    let major = number(0)?;
                    let minor = number(1)?;
                    Ok(((major & 0xfff) << 8)
                        | (minor & 0xff)
                        | ((minor & !0xff) << 12)
                        | ((major & !0xfff) << 32))
                } else {
                    let device = number(0)?;
                    Ok(if function == "major" {
                        ((device >> 8) & 0xfff) | ((device >> 32) & !0xfff)
                    } else {
                        (device & 0xff) | ((device >> 12) & !0xff)
                    })
                }
            })();
            match result {
                Ok(device) => encode_int(device),
                Err(message) => exc::raise_with_message(TYPE_ERROR, &message),
            }
        }
        "getenv" => getenv(args),
        "fork" => match process::fork() {
            Ok(0) => {
                // The child only has the calling thread; rebuild the runtime
                // bookkeeping before returning 0 to user code.
                process::child_after_fork();
                encode_int(0)
            }
            Ok(pid) => encode_int(pid),
            Err(message) => exc::raise_with_message(RUNTIME_ERROR, &format!("fork: {message}")),
        },
        "waitpid" => {
            let Some(pid) = value::as_integer(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("pid must be an integer, not {}", value::type_name(args[0])),
                );
            };
            let Some(options) = value::as_integer(args[1]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "options must be an integer, not {}",
                        value::type_name(args[1])
                    ),
                );
            };
            match process::os_waitpid(pid, options) {
                Ok((reaped, status)) => {
                    let reaped = encode_int(reaped);
                    let status = encode_int(status);
                    if failed() {
                        return NONE;
                    }
                    value::tuple_new(vec![reaped, status])
                }
                Err(message) => {
                    exc::raise_with_message(RUNTIME_ERROR, &format!("waitpid: {message}"))
                }
            }
        }
        // `os.kill(pid, sig)`: both parameters are positional-only integers.
        "kill" => os_kill(args),
        // `os.waitstatus_to_exitcode(status)`: decode a `waitpid` status.
        "waitstatus_to_exitcode" => os_waitstatus_to_exitcode(args),
        "_exit" => {
            let Some(code) = value::as_integer(args[0]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "_exit() argument must be an integer, not {}",
                        value::type_name(args[0])
                    ),
                );
            };
            process::exit_now(code as i32)
        }
        "mkdir" => os_mkdir(args),
        "chmod" => os_chmod(args),
        "mknod" => os_mknod(args),
        // `os.remove` and `os.unlink` are the same operation in CPython; the
        // reported error keeps the spelling the caller used.
        "remove" => os_remove_path("remove", args),
        "unlink" => os_remove_path("unlink", args),
        "rmdir" => os_rmdir(args),
        "rename" => {
            let (Some(from), Some(to)) =
                (value::as_path_like(args[0]), value::as_path_like(args[1]))
            else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "rename() arguments must be path strings",
                );
            };
            match std::fs::rename(from, to) {
                Ok(()) => NONE,
                Err(error) => {
                    exc::raise_with_message(crate::exc::OS_ERROR, &format!("rename: {error}"))
                }
            }
        }
        "symlink" => {
            let (Some(src), Some(dst)) =
                (value::as_path_like(args[0]), value::as_path_like(args[1]))
            else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "symlink() arguments must be path strings",
                );
            };
            #[cfg(unix)]
            let created = std::os::unix::fs::symlink(src, dst);
            #[cfg(not(unix))]
            let created = Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "symlink is not supported on this platform",
            ));
            match created {
                Ok(()) => NONE,
                Err(error) => {
                    exc::raise_with_message(crate::exc::OS_ERROR, &format!("symlink: {error}"))
                }
            }
        }
        "link" => {
            let (Some(src), Some(dst)) =
                (value::as_path_like(args[0]), value::as_path_like(args[1]))
            else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "link() arguments must be path strings",
                );
            };
            match std::fs::hard_link(src, dst) {
                Ok(()) => NONE,
                Err(error) => {
                    exc::raise_with_message(crate::exc::OS_ERROR, &format!("link: {error}"))
                }
            }
        }
        "chown" => os_chown(args),
        "utime" => os_utime(args),
        "fsync" => os_sync(args, libc::fsync),
        "fdatasync" => os_sync(args, libc::fdatasync),
        "sched_getaffinity" => {
            let cpus = std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1);
            let items = (0..cpus)
                .filter_map(|cpu| value::encode_int(cpu as i64))
                .collect();
            value::set_new(items)
        }
        "lseek" => os_lseek(args),
        "openpty" => os_openpty(),
        "forkpty" => os_forkpty(),
        "setsid" => os_setsid(),
        "login_tty" => os_login_tty(args),
        "get_blocking" => os_get_blocking(args),
        "set_blocking" => os_set_blocking(args),
        "readinto" => os_readinto(args),
        "ftruncate" => os_ftruncate(args),
        "device_encoding" => os_device_encoding(args),
        "execlp" => os_execlp(args),
        "walk" => os_walk(args),
        "access" => os_access(args),
        "urandom" => os_urandom(args),
        "fspath" => os_fspath(args[0]),
        "stat" => os_stat(args),
        "lstat" => os_lstat(args),
        "sysconf" => os_sysconf(args),
        "getloadavg" => os_getloadavg(),
        "uname" => os_uname(),
        "open" => os_open(args),
        "dup" => os_dup(args),
        "dup2" => os_dup2(args),
        "pipe" => os_pipe(),
        "register_at_fork" => NONE,
        "get_terminal_size" => os_get_terminal_size(args),
        "putenv" => os_putenv(args),
        "unsetenv" => os_unsetenv(args),
        "listdir" => os_listdir(args),
        "scandir" => os_scandir(args),
        // `os.DirEntry` method bodies. The receiver is `args[0]`.
        "DirEntry.is_dir" => os_dir_entry_is_dir(args[0], args),
        "DirEntry.is_file" => os_dir_entry_is_file(args[0], args),
        "DirEntry.is_symlink" => os_dir_entry_is_symlink(args[0]),
        "DirEntry.inode" => os_dir_entry_inode(args[0]),
        "DirEntry.stat" => os_dir_entry_stat(args[0], args),
        "DirEntry.__fspath__" => value::instance_attr(args[0], "path")
            .unwrap_or_else(|| exc::raise_with_message(ATTRIBUTE_ERROR, "'DirEntry' has no path")),
        // `os.scandir` iterator protocol. The directory is read eagerly, so
        // `close`/`__exit__` have nothing to release but keep the CPython
        // contract and return values.
        "ScandirIterator.__enter__" | "ScandirIterator.__iter__" => args[0],
        "ScandirIterator.__exit__" => FALSE,
        "ScandirIterator.close" => NONE,
        "ScandirIterator.__next__" => os_scandir_next(args[0]),
        "set_inheritable" => os_set_inheritable(args),
        "get_inheritable" => os_get_inheritable(args),
        "makedirs" => os_makedirs(args),
        "system" => os_system(args),
        "fsencode" => os_fsencode(args),
        "fsdecode" => os_fsdecode(args),
        "getuid" => os_credential("getuid"),
        "geteuid" => os_credential("geteuid"),
        "getgid" => os_credential("getgid"),
        "getegid" => os_credential("getegid"),
        "close" => os_close(args),
        "fstat" => os_fstat(args),
        "isatty" => os_isatty(args),
        "getcwdb" => os_getcwdb(),
        "read" => os_read(args),
        "write" => os_write(args),
        "fdopen" => os_fdopen(args),
        "readlink" => os_readlink(args),
        "strerror" => os_strerror(args),
        _ => missing_attribute("os", function),
    }
}

/// Copies a pure `bytes` operand. `bytearray` is deliberately rejected:
/// CPython's `unicode_fs_encoded`/`path_t` converters accept str and bytes,
/// not general bytes-like objects.
fn os_bytes_operand(argument: i64) -> Option<Vec<u8>> {
    if value::as_bytearray(argument).is_some() {
        return None;
    }
    value::as_bytes(argument).map(|bytes| bytes.to_vec())
}

/// Converts a str/bytes environment operand to its raw bytes. `os.putenv`
/// and `os.unsetenv` accept exactly those two types.
fn os_env_bytes(argument: i64) -> Option<Vec<u8>> {
    if let Some(text) = value::as_str(argument) {
        return Some(text.as_bytes().to_vec());
    }
    os_bytes_operand(argument)
}

/// Builds an `OsString` from raw bytes. On Unix, environment names and
/// values are arbitrary byte strings; other targets fall back to a lossy
/// UTF-8 mapping.
#[cfg(unix)]
fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(bytes.to_vec())
}

#[cfg(not(unix))]
fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    std::ffi::OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

/// Resolves a path argument through `os.fspath` semantics to an `OsString`.
///
/// `str`, `bytes` and native path values are answered directly; any other
/// object is asked for `__fspath__` (and a wrong result raises the same
/// `TypeError` as `os.fspath`). `None` means the value is not path-like and
/// no exception was raised; a pending exception means `__fspath__` failed.
fn os_path_os_string(argument: i64) -> Option<std::ffi::OsString> {
    if let Some(text) = value::as_str(argument) {
        return Some(std::ffi::OsString::from(text));
    }
    if let Some(bytes) = os_bytes_operand(argument) {
        return Some(os_string_from_bytes(&bytes));
    }
    if let Some(state) = value::as_path(argument) {
        return Some(std::ffi::OsString::from(state.path()));
    }
    if value::as_instance(argument).is_some() {
        let resolved = os_fspath(argument);
        if exc::pending() {
            return None;
        }
        if let Some(text) = value::as_str(resolved) {
            return Some(std::ffi::OsString::from(text));
        }
        if let Some(bytes) = value::as_bytes(resolved) {
            return Some(os_string_from_bytes(bytes));
        }
    }
    None
}

/// Raw bytes of an `OsStr` name, for a bytes-mode `os.listdir`.
#[cfg(unix)]
fn os_str_bytes(name: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_str_bytes(name: &OsStr) -> Vec<u8> {
    name.to_string_lossy().into_owned().into_bytes()
}

/// Shared validation for `os.putenv`/`os.unsetenv` names. Returns `None`
/// after raising the exception CPython reports for an illegal name.
fn os_env_name(argument: i64, function: &str) -> Option<Vec<u8>> {
    let Some(name) = os_env_bytes(argument) else {
        exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument 1 must be str or bytes, not {}",
                value::type_name(argument)
            ),
        );
        return None;
    };
    if name.contains(&0) {
        exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        return None;
    }
    if name.is_empty() {
        // `setenv("")` fails with EINVAL; report the same OSError as CPython
        // instead of letting `std::env` panic on the empty key.
        os_error_from_io(
            function,
            std::io::Error::from_raw_os_error(libc::EINVAL),
            None,
        );
        return None;
    }
    Some(name)
}

/// `os.putenv(name, value, /)`: stores both operands in the process
/// environment. `os.environ` reads `std::env`, so the change is visible to a
/// later `os.environ`/`os.getenv` call.
fn os_putenv(args: &[i64]) -> i64 {
    let Some(name) = os_env_name(args[0], "putenv") else {
        return NONE;
    };
    // `setenv(3)` would reject this with EINVAL; CPython reports the clearer
    // ValueError before calling it.
    if name.contains(&b'=') {
        return exc::raise_with_message(VALUE_ERROR, "illegal environment variable name");
    }
    let Some(contents) = os_env_bytes(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "putenv() argument 2 must be str or bytes, not {}",
                value::type_name(args[1])
            ),
        );
    };
    if contents.contains(&0) {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    }
    std::env::set_var(os_string_from_bytes(&name), os_string_from_bytes(&contents));
    NONE
}

/// `os.unsetenv(name, /)`: removes a variable from the process environment.
/// Removing a missing name is not an error, matching CPython.
fn os_unsetenv(args: &[i64]) -> i64 {
    let Some(name) = os_env_name(args[0], "unsetenv") else {
        return NONE;
    };
    if name.contains(&b'=') {
        // `unsetenv(3)` reports EINVAL rather than ValueError.
        return os_error_from_io(
            "unsetenv",
            std::io::Error::from_raw_os_error(libc::EINVAL),
            None,
        );
    }
    std::env::remove_var(os_string_from_bytes(&name));
    NONE
}

/// `os.urandom(n)`: `n` bytes from the operating system's entropy source.
fn os_urandom(args: &[i64]) -> i64 {
    let argument = args[0];
    let Some(size) = value::as_integer(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        );
    };
    if size < 0 {
        return exc::raise_with_message(VALUE_ERROR, "negative argument not allowed");
    }
    let size = match usize::try_from(size) {
        Ok(size) => size,
        Err(_) => {
            return exc::raise_with_message(
                OVERFLOW_ERROR,
                "os.urandom() size exceeds the platform limit",
            )
        }
    };
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        return exc::raise_with_message(exc::MEMORY_ERROR, "unable to allocate urandom buffer");
    }
    bytes.resize(size, 0u8);
    match value::fill_entropy(&mut bytes) {
        Ok(()) => value::bytes_new(bytes),
        Err(error) => exc::raise_with_message(OS_ERROR, &format!("urandom: {error}")),
    }
}

/// `os.listdir(path=None)`: the real directory entries in arbitrary order.
/// A str/path-like path yields str names; a bytes path yields bytes names.
/// `None` and a missing argument mean the current directory.
fn os_listdir(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    let (path, bytes_names) = if argument == NONE {
        (PathBuf::from("."), false)
    } else if let Some(text) = value::as_str(argument) {
        (PathBuf::from(text), false)
    } else if let Some(bytes) = os_bytes_operand(argument) {
        (PathBuf::from(os_string_from_bytes(&bytes)), true)
    } else if let Some(path) = value::as_path(argument) {
        (PathBuf::from(path.path()), false)
    } else if value::as_integer(argument).is_some() {
        return exc::raise_with_message(
            crate::exc::NOT_IMPLEMENTED_ERROR,
            "os.listdir() does not support file descriptors",
        );
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "listdir: path should be string, bytes, os.PathLike, integer or None, not {}",
                value::type_name(argument)
            ),
        );
    };
    if os_str_bytes(path.as_os_str()).contains(&0) {
        return exc::raise_with_message(VALUE_ERROR, "listdir: embedded null character in path");
    }
    let directory = path.to_string_lossy().into_owned();
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return os_error_from_io("listdir", error, Some(&directory)),
    };
    // Read the whole stream first: errors must surface before any Hydro value
    // exists, and the names are plain Rust data the collector need not see.
    let mut names = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => names.push(entry.file_name()),
            Err(error) => return os_error_from_io("listdir", error, Some(&directory)),
        }
    }
    let list = value::list_new(Vec::with_capacity(names.len()));
    let roots = crate::heap::root_values(&[list]);
    for name in names {
        let item = if bytes_names {
            value::bytes_new(os_str_bytes(&name))
        } else {
            value::str_alloc(name.to_string_lossy().into_owned())
        };
        container::list_append(list, item);
    }
    crate::heap::release_roots(roots);
    list
}

/// Cached `os.DirEntry` class value.
///
/// A directory entry carries `name`, `path` and the metadata probes as
/// methods; Hydro has no dedicated object kind for it, so it is a native class
/// instance. The class is cached because `type(entry)` and method binding must
/// observe one class object.
fn os_dir_entry_class() -> i64 {
    const KEY: &str = "os.DirEntry.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "is_dir".to_string(),
            value::native_function_new("os", "DirEntry.is_dir", 2),
        ),
        (
            "is_file".to_string(),
            value::native_function_new("os", "DirEntry.is_file", 2),
        ),
        (
            "is_symlink".to_string(),
            value::native_function_new("os", "DirEntry.is_symlink", 1),
        ),
        (
            "inode".to_string(),
            value::native_function_new("os", "DirEntry.inode", 1),
        ),
        (
            "stat".to_string(),
            value::native_function_new("os", "DirEntry.stat", 2),
        ),
        (
            "__fspath__".to_string(),
            value::native_function_new("os", "DirEntry.__fspath__", 1),
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new("DirEntry".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Cached `os.scandir` iterator class. It is a real iterator (`__iter__` /
/// `__next__`) and a context manager (`__enter__` / `__exit__` / `close`).
fn os_scandir_class() -> i64 {
    const KEY: &str = "os.ScandirIterator.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let methods = vec![
        (
            "__enter__".to_string(),
            value::native_function_new("os", "ScandirIterator.__enter__", 1),
        ),
        (
            "__exit__".to_string(),
            value::native_function_new("os", "ScandirIterator.__exit__", 4),
        ),
        (
            "__iter__".to_string(),
            value::native_function_new("os", "ScandirIterator.__iter__", 1),
        ),
        (
            "__next__".to_string(),
            value::native_function_new("os", "ScandirIterator.__next__", 1),
        ),
        (
            "close".to_string(),
            value::native_function_new("os", "ScandirIterator.close", 1),
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let method_roots = heap::root_values(&method_values);
    let class = value::class_new("ScandirIterator".to_string(), NONE, methods);
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Directory argument of `os.scandir`, preserving the `str`/`bytes` flavour.
fn os_scandir_path(argument: i64) -> Option<(PathBuf, bool)> {
    if argument == NONE {
        return Some((PathBuf::from("."), false));
    }
    if let Some(text) = value::as_str(argument) {
        return Some((PathBuf::from(text), false));
    }
    if let Some(bytes) = os_bytes_operand(argument) {
        return Some((PathBuf::from(os_string_from_bytes(&bytes)), true));
    }
    if let Some(path) = value::as_path(argument) {
        return Some((PathBuf::from(path.path()), false));
    }
    None
}

/// `os.scandir(path='.')`: read the directory and return an iterator over real
/// `DirEntry` values.
///
/// The directory is read eagerly, so an unreadable path raises `OSError` from
/// the `scandir` call itself (CPython opens the directory there too). Each
/// entry exposes `name`, `path` and the `is_dir`/`is_file`/`is_symlink`/
/// `inode`/`stat` surface; `bytes` paths keep bytes names and paths.
fn os_scandir(args: &[i64]) -> i64 {
    let argument = args.first().copied().unwrap_or(NONE);
    if value::as_integer(argument).is_some() {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "os.scandir() does not support file descriptors",
        );
    }
    let Some((path, bytes_names)) = os_scandir_path(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "scandir: path should be string, bytes, os.PathLike or integer, not {}",
                value::type_name(argument)
            ),
        );
    };
    let directory = path.to_string_lossy().into_owned();
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return os_stat_error(error, &directory),
    };
    let entries_list = value::list_new(Vec::new());
    let roots = heap::root_values(&[entries_list]);
    let class = os_dir_entry_class();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                heap::release_roots(roots);
                return os_stat_error(error, &directory);
            }
        };
        let name_os = entry.file_name();
        let name = if bytes_names {
            value::bytes_new(os_str_bytes(&name_os))
        } else {
            value::str_alloc(name_os.to_string_lossy().into_owned())
        };
        let entry_path = path.join(&name_os);
        let path_value = if bytes_names {
            value::bytes_new(os_str_bytes(entry_path.as_os_str()))
        } else {
            value::str_alloc(entry_path.to_string_lossy().into_owned())
        };
        let instance = value::instance_new(class);
        let item_roots = heap::root_values(&[instance, name, path_value]);
        value::instance_setattr(instance, "name".to_string(), name);
        value::instance_setattr(instance, "path".to_string(), path_value);
        container::list_append(entries_list, instance);
        heap::release_roots(item_roots);
    }
    let iterator = value::instance_new(os_scandir_class());
    let iterator_roots = heap::root_values(&[iterator]);
    value::instance_setattr(iterator, "_entries".to_string(), entries_list);
    value::instance_setattr(iterator, "_index".to_string(), encode_int(0));
    value::instance_setattr(iterator, "_closed".to_string(), FALSE);
    heap::release_roots(iterator_roots);
    heap::release_roots(roots);
    iterator
}

/// `DirEntry`/`ScandirIterator` path operand: the stored `path` attribute as a
/// filesystem path. `None` means the attribute is missing (a fabricated
/// instance), which callers report as an `AttributeError`.
fn os_dir_entry_path(entry: i64) -> Option<PathBuf> {
    let path = value::instance_attr(entry, "path")?;
    if let Some(text) = value::as_str(path) {
        return Some(PathBuf::from(text));
    }
    if let Some(bytes) = value::as_bytes(path) {
        return Some(PathBuf::from(os_string_from_bytes(bytes)));
    }
    None
}

/// Reads `follow_symlinks` from a `DirEntry` method call (`args[1]` after the
/// receiver), defaulting to `True`.
fn os_dir_entry_follow(args: &[i64]) -> bool {
    match args.get(1).copied() {
        None | Some(NONE) => true,
        Some(flag) => value::truthy(flag),
    }
}

/// `DirEntry.is_dir(*, follow_symlinks=True)`: `False` when the entry vanished
/// or the lookup fails, like CPython's cached `d_type` fallback.
fn os_dir_entry_is_dir(entry: i64, args: &[i64]) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return FALSE;
    };
    let metadata = if os_dir_entry_follow(args) {
        std::fs::metadata(&path)
    } else {
        std::fs::symlink_metadata(&path)
    };
    match metadata {
        Ok(metadata) if metadata.is_dir() => TRUE,
        _ => FALSE,
    }
}

/// `DirEntry.is_file(*, follow_symlinks=True)`.
fn os_dir_entry_is_file(entry: i64, args: &[i64]) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return FALSE;
    };
    let metadata = if os_dir_entry_follow(args) {
        std::fs::metadata(&path)
    } else {
        std::fs::symlink_metadata(&path)
    };
    match metadata {
        Ok(metadata) if metadata.is_file() => TRUE,
        _ => FALSE,
    }
}

/// `DirEntry.is_symlink()`: whether the entry itself is a symbolic link.
fn os_dir_entry_is_symlink(entry: i64) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return FALSE;
    };
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => TRUE,
        _ => FALSE,
    }
}

/// `DirEntry.inode()`: the entry's inode number (`stat(follow_symlinks=True)`).
fn os_dir_entry_inode(entry: i64) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Some(path) = os_dir_entry_path(entry) else {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                "'DirEntry' object has no attribute 'path'",
            );
        };
        match std::fs::metadata(&path) {
            Ok(metadata) => stat_int(i128::from(metadata.ino())),
            Err(error) => os_stat_error(error, &path.to_string_lossy()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = entry;
        encode_int(0)
    }
}

/// `DirEntry.stat(*, follow_symlinks=True)`: the `os.stat_result` value.
fn os_dir_entry_stat(entry: i64, args: &[i64]) -> i64 {
    let Some(path) = os_dir_entry_path(entry) else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'DirEntry' object has no attribute 'path'",
        );
    };
    let path_value = value::str_alloc(path.to_string_lossy().into_owned());
    let follow = if os_dir_entry_follow(args) {
        TRUE
    } else {
        FALSE
    };
    os_stat(&[path_value, NONE, follow])
}

/// `ScandirIterator.__next__`: yields the next `DirEntry` or raises
/// `StopIteration` after the last one.
fn os_scandir_next(iterator: i64) -> i64 {
    let Some(entries) = value::instance_attr(iterator, "_entries") else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "invalid scandir iterator");
    };
    let index = value::instance_attr(iterator, "_index")
        .and_then(value::as_integer)
        .unwrap_or(0);
    let Some(items) = value::as_list(entries) else {
        return exc::raise_with_message(ATTRIBUTE_ERROR, "invalid scandir iterator");
    };
    let Some(item) = items.get(index as usize).copied() else {
        return exc::raise_with_message(STOP_ITERATION, "");
    };
    let roots = heap::root_values(&[iterator, item]);
    value::instance_setattr(iterator, "_index".to_string(), encode_int(index + 1));
    heap::release_roots(roots);
    item
}

/// `os.get_inheritable(fd)`: whether `FD_CLOEXEC` is clear.
#[cfg(unix)]
fn os_get_inheritable(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    // SAFETY: `fd` is an integer descriptor; `fcntl` only reads its flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return os_fcntl_error();
    }
    if flags & libc::FD_CLOEXEC == 0 {
        TRUE
    } else {
        FALSE
    }
}

#[cfg(not(unix))]
fn os_get_inheritable(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "os.get_inheritable() is only implemented on POSIX",
    )
}

/// `os.set_inheritable(fd, inheritable)`: sets or clears `FD_CLOEXEC`.
#[cfg(unix)]
fn os_set_inheritable(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(err) => return err,
    };
    let inheritable = value::truthy(args[1]);
    // SAFETY: `fd` is an integer descriptor; `fcntl` only reads its flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return os_fcntl_error();
    }
    let flags = if inheritable {
        flags & !libc::FD_CLOEXEC
    } else {
        flags | libc::FD_CLOEXEC
    };
    // SAFETY: `fd` is an integer descriptor and `flags` is its current
    // descriptor-flag set with only `FD_CLOEXEC` changed.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } < 0 {
        return os_fcntl_error();
    }
    NONE
}

#[cfg(not(unix))]
fn os_set_inheritable(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "os.set_inheritable() is only implemented on POSIX",
    )
}

/// Reports the pending `fcntl` failure as CPython's `OSError`.
#[cfg(unix)]
fn os_fcntl_error() -> i64 {
    let error = std::io::Error::last_os_error();
    let detail = error.to_string();
    let detail = detail.split(" (os error").next().unwrap_or(detail.as_str());
    match error.raw_os_error() {
        Some(code) => exc::raise_with_message(OS_ERROR, &format!("[Errno {code}] {detail}")),
        None => exc::raise_with_message(OS_ERROR, detail),
    }
}

/// Configuration names accepted by `os.sysconf`. `None` means the name is
/// unknown to this runtime.
#[cfg(target_os = "linux")]
fn sysconf_number(name: &str) -> Option<i64> {
    let number = match name {
        "SC_PAGE_SIZE" | "SC_PAGESIZE" => libc::_SC_PAGESIZE,
        "SC_PHYS_PAGES" => libc::_SC_PHYS_PAGES,
        "SC_AVPHYS_PAGES" => libc::_SC_AVPHYS_PAGES,
        "SC_NPROCESSORS_ONLN" => libc::_SC_NPROCESSORS_ONLN,
        "SC_NPROCESSORS_CONF" => libc::_SC_NPROCESSORS_CONF,
        "SC_CLK_TCK" => libc::_SC_CLK_TCK,
        "SC_ARG_MAX" => libc::_SC_ARG_MAX,
        "SC_OPEN_MAX" => libc::_SC_OPEN_MAX,
        _ => return None,
    };
    Some(i64::from(number))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn sysconf_number(name: &str) -> Option<i64> {
    match name {
        "SC_PAGE_SIZE" | "SC_PAGESIZE" => Some(i64::from(libc::_SC_PAGESIZE)),
        _ => None,
    }
}

/// `os.sysconf(name)`: accepts an integer configuration number (like CPython)
/// or one of the common `SC_*` names.
#[cfg(unix)]
fn os_sysconf(args: &[i64]) -> i64 {
    let argument = args[0];
    let number = match value::as_integer(argument) {
        Some(number) => number,
        None => match value::as_str(argument) {
            Some(name) => match sysconf_number(name) {
                Some(number) => number,
                None => {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("unrecognized configuration name: {name}"),
                    )
                }
            },
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "integer argument expected, got {}",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    // SAFETY: `sysconf` only reads the configuration number; every value is
    // valid input and an invalid one reports -1 with `errno`.
    let result = unsafe { libc::sysconf(number as libc::c_int) };
    if result < 0 {
        return exc::raise_with_message(OS_ERROR, "invalid configuration name");
    }
    encode_int(result as i64)
}

#[cfg(not(unix))]
fn os_sysconf(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        RUNTIME_ERROR,
        "os.sysconf is not supported on this platform",
    )
}

/// `os.getloadavg()`: the three 1/5/15-minute load averages.
#[cfg(unix)]
fn os_getloadavg() -> i64 {
    let mut averages = [0.0f64; 3];
    // SAFETY: the pointer is valid for three `f64` values.
    let count = unsafe { libc::getloadavg(averages.as_mut_ptr(), 3) };
    if count < 0 {
        return exc::raise_with_message(OS_ERROR, "getloadavg() failed");
    }
    let count = (count as usize).min(averages.len());
    let values: Vec<i64> = averages[..count]
        .iter()
        .map(|average| value::float_new(*average))
        .collect();
    value::tuple_new(values)
}

#[cfg(not(unix))]
fn os_getloadavg() -> i64 {
    exc::raise_with_message(
        RUNTIME_ERROR,
        "os.getloadavg is not supported on this platform",
    )
}

/// `os.uname()` on POSIX: the five identity strings from `uname(2)`.
#[cfg(unix)]
fn os_uname() -> i64 {
    let mut info: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `uname` initialises every field of the provided `utsname`.
    if unsafe { libc::uname(&mut info) } != 0 {
        return os_error_from_io("uname", std::io::Error::last_os_error(), None);
    }
    let field = |bytes: &[libc::c_char]| -> String {
        // SAFETY: `uname` NUL-terminates each field.
        unsafe { std::ffi::CStr::from_ptr(bytes.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    };
    uname_result([
        ("sysname", field(&info.sysname)),
        ("nodename", field(&info.nodename)),
        ("release", field(&info.release)),
        ("version", field(&info.version)),
        ("machine", field(&info.machine)),
    ])
}

/// `os.uname()` elsewhere: the portable platform helpers.
#[cfg(not(unix))]
fn os_uname() -> i64 {
    uname_result([
        ("sysname", platform_system().to_string()),
        ("nodename", platform_node()),
        ("release", platform_release()),
        ("version", platform_version()),
        ("machine", platform_machine().to_string()),
    ])
}

/// Builds the `os.uname()` value: a `uname_result`-shaped namedtuple instance
/// with CPython's five fields.
///
/// `typing.NamedTuple` instances expose their fields as attributes and iterate
/// in field order, so `os.uname().release` and
/// `system, node, release, version, machine = os.uname()` both work. The
/// `__len__`/`__getitem__` methods make the value index like the tuple
/// subclass CPython returns.

/// Builds the `platform.uname()` value: CPython's six-field `uname_result`.
///
/// The first five fields share the `os.uname()` identity; `processor` reports
/// the same string as `platform.processor()`. Attribute access, iteration,
/// `len()` and indexing all follow the namedtuple protocol.

/// Builds a namedtuple-shaped `uname_result` instance from `fields` in order.
///
/// The marker base is what makes an ordinary class instance iterate in
/// attribute order (`value::namedtuple_values`); `len_fn` and `getitem_fn` are
/// the tuple-protocol method bodies for the concrete field list.

/// Field order of `uname_result`, matching CPython's `posix.uname_result`.
const UNAME_FIELDS: [&str; 5] = ["sysname", "nodename", "release", "version", "machine"];

/// Field order of `platform.uname_result`.
const PLATFORM_UNAME_FIELDS: [&str; 6] = [
    "system",
    "node",
    "release",
    "version",
    "machine",
    "processor",
];

/// `uname_result.__len__`: always five fields.

/// `platform.uname_result.__len__`: always six fields.

/// `uname_result.__getitem__`: positional access and negative indices.

/// `platform.uname_result.__getitem__`: positional access and negative indices.

/// Shared `uname_result.__getitem__` body for one concrete field order.

/// `os.get_terminal_size(fd=1)`: the `columns`/`lines` of the terminal behind
/// `fd`, as a namespace. Raises `OSError` when `fd` is not a terminal.
#[cfg(unix)]
fn os_get_terminal_size(args: &[i64]) -> i64 {
    let fd = match args.first() {
        None => 1,
        Some(arg) => match value::as_integer(*arg) {
            Some(fd) => fd,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "get_terminal_size() argument must be an integer, not {}",
                        value::type_name(*arg)
                    ),
                )
            }
        },
    };
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `TIOCGWINSZ` writes one `winsize` through the valid pointer.
    let result = unsafe {
        libc::ioctl(
            fd as libc::c_int,
            libc::TIOCGWINSZ,
            &mut size as *mut libc::winsize,
        )
    };
    if result != 0 {
        return os_error_from_io("get_terminal_size", std::io::Error::last_os_error(), None);
    }
    value::namespace_new(vec![
        ("columns".to_string(), encode_int(i64::from(size.ws_col))),
        ("lines".to_string(), encode_int(i64::from(size.ws_row))),
    ])
}

#[cfg(not(unix))]
fn os_get_terminal_size(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        RUNTIME_ERROR,
        "os.get_terminal_size is not supported on this platform",
    )
}

/// `os.open(path, flags, mode=0o777)`: opens a file and returns the new
/// descriptor. The caller owns it; `os.close` is not part of this slice.
fn os_open(args: &[i64]) -> i64 {
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "open() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    let Some(flags) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "open() flags must be an integer, not {}",
                value::type_name(args[1])
            ),
        );
    };
    let mode = match args.get(2) {
        None => 0o777,
        Some(arg) => match value::as_integer(*arg) {
            Some(mode) => mode,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "open() mode must be an integer, not {}",
                        value::type_name(*arg)
                    ),
                )
            }
        },
    };
    let Ok(c_path) = CString::new(path) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    // SAFETY: `c_path` is NUL-terminated and both flags values are integers;
    // the variadic mode is only read when `O_CREAT` is set.
    let fd = unsafe { libc::open(c_path.as_ptr(), flags as libc::c_int, mode as libc::c_uint) };
    if fd < 0 {
        return os_error_from_io("open", std::io::Error::last_os_error(), Some(path));
    }
    encode_int(i64::from(fd))
}

/// `os.dup2(fd, fd2)`: duplicates `fd` onto `fd2` and returns `fd2`.
fn os_dup(args: &[i64]) -> i64 {
    let Some(fd) = args.first().and_then(|arg| value::as_integer(*arg)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dup() argument must be a file descriptor (integer)",
        );
    };
    // SAFETY: the descriptor is validated by the kernel.
    let result = unsafe { libc::dup(fd as libc::c_int) };
    if result < 0 {
        return os_error_from_io("dup", std::io::Error::last_os_error(), None);
    }
    encode_int(i64::from(result))
}

fn os_dup2(args: &[i64]) -> i64 {
    let (Some(fd), Some(target)) = (value::as_integer(args[0]), value::as_integer(args[1])) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dup2() arguments must be file descriptors (integers)",
        );
    };
    // SAFETY: both arguments are plain descriptors; the kernel validates them.
    let result = unsafe { libc::dup2(fd as libc::c_int, target as libc::c_int) };
    if result < 0 {
        return os_error_from_io("dup2", std::io::Error::last_os_error(), None);
    }
    encode_int(i64::from(result))
}

/// `os.pipe()`: creates a pipe and returns `(read_fd, write_fd)`.
///
/// The descriptors are close-on-exec on platforms that offer `pipe2(2)`,
/// matching CPython 3.14's `os.pipe()` contract; otherwise `pipe(2)` plus
/// `fcntl(FD_CLOEXEC)` provides the same flags.
fn os_pipe() -> i64 {
    let mut fds = [0 as libc::c_int; 2];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: `fds` is a valid two-element array and O_CLOEXEC is a plain flag.
    let result = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    // SAFETY: `fds` is a valid two-element array.
    let result = {
        let created = unsafe { libc::pipe(fds.as_mut_ptr()) };
        if created == 0 {
            for fd in fds {
                // SAFETY: the descriptors were just created by `pipe`.
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            }
        }
        created
    };
    if result != 0 {
        return os_error_from_io("pipe", std::io::Error::last_os_error(), None);
    }
    let read_end = encode_int(i64::from(fds[0]));
    let write_end = encode_int(i64::from(fds[1]));
    if exc::pending() {
        // SAFETY: both descriptors were created above and nothing escaped.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return NONE;
    }
    value::tuple_new(vec![read_end, write_end])
}

/// Raises `OSError` in CPython's `[Errno N] message[: 'path']` form and
/// returns the `None` dummy value.

/// `os.kill(pid, sig)`: sends `sig` to `pid` with `kill(2)`.
///
/// Both arguments are C `int`s in CPython, so out-of-range values raise
/// `OverflowError` before the syscall. The kernel's error is reported with
/// CPython's exception taxonomy: `ProcessLookupError` for `ESRCH`,
/// `PermissionError` for `EPERM`/`EACCES`, and `OSError` otherwise, each with
/// the `[Errno N] detail` message CPython prints for this function.
fn os_kill(args: &[i64]) -> i64 {
    let int_argument = |index: usize, label: &str| -> Result<i64, i64> {
        let argument = args.get(index).copied().unwrap_or(NONE);
        let Some(number) = value::as_integer(argument) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{label} must be an integer, not {}",
                    value::type_name(argument)
                ),
            ));
        };
        Ok(number)
    };
    let pid = match int_argument(0, "pid") {
        Ok(pid) => pid,
        Err(raised) => return raised,
    };
    let signal = match int_argument(1, "sig") {
        Ok(signal) => signal,
        Err(raised) => return raised,
    };
    let (Ok(pid), Ok(signal)) = (i32::try_from(pid), i32::try_from(signal)) else {
        return exc::raise_with_message(
            OVERFLOW_ERROR,
            "os.kill(): pid and sig must fit in a C int",
        );
    };
    #[cfg(unix)]
    {
        // SAFETY: `kill(2)` only reads the two integer arguments.
        let result = unsafe { libc::kill(pid as libc::pid_t, signal as libc::c_int) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            let code = error.raw_os_error().unwrap_or(0);
            let tag = match code {
                libc::ESRCH => exc::PROCESS_LOOKUP_ERROR,
                libc::EPERM | libc::EACCES => exc::PERMISSION_ERROR,
                _ => OS_ERROR,
            };
            let text = error.to_string();
            let detail = text.split(" (os error").next().unwrap_or(text.as_str());
            return exc::raise_with_message(tag, &format!("[Errno {code}] {detail}"));
        }
        NONE
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
        exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "os.kill() is not available on this platform",
        )
    }
}

/// `os.lseek(fd, offset, whence)`.
/// `os.openpty()`: the `(master, slave)` pseudo-terminal descriptors.
fn os_openpty() -> i64 {
    #[cfg(unix)]
    {
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: the kernel writes both descriptors and accepts NULL
        // terminal attributes/window size.
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if result != 0 {
            return os_error_from_io("openpty", std::io::Error::last_os_error(), None);
        }
        value::tuple_new(vec![encode_int(master as i64), encode_int(slave as i64)])
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(exc::NOT_IMPLEMENTED_ERROR, "openpty is unavailable")
    }
}

/// `os.get_blocking(fd)`: whether the descriptor is in blocking mode.
fn os_get_blocking(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: `fcntl` validates the descriptor and command.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return os_error_from_io("get_blocking", std::io::Error::last_os_error(), None);
    }
    value::bool_value(flags & libc::O_NONBLOCK == 0)
}

/// `os.set_blocking(fd, blocking)`.
fn os_set_blocking(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: `fcntl` validates the descriptor and command.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return os_error_from_io("set_blocking", std::io::Error::last_os_error(), None);
    }
    let updated = if value::truthy(args[1]) {
        flags & !libc::O_NONBLOCK
    } else {
        flags | libc::O_NONBLOCK
    };
    // SAFETY: same descriptor and a flag set derived from `F_GETFL`.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, updated) } < 0 {
        return os_error_from_io("set_blocking", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.execlp(file, arg0, *args)`: replaces the current process image with
/// `execvp(3)`, searching `PATH`. On failure the pending `OSError` is set.
fn os_execlp(args: &[i64]) -> i64 {
    let Some(file) = value::as_str(args[0])
        .or_else(|| value::as_bytes(args[0]).and_then(|bytes| std::str::from_utf8(bytes).ok()))
    else {
        return exc::raise_with_message(TYPE_ERROR, "execlp() file must be a str");
    };
    let Ok(file) = CString::new(file) else {
        return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
    };
    let mut owned: Vec<CString> = Vec::with_capacity(args.len());
    for argument in &args[1..] {
        let Some(text) = value::as_str(*argument).or_else(|| {
            value::as_bytes(*argument).and_then(|bytes| std::str::from_utf8(bytes).ok())
        }) else {
            return exc::raise_with_message(TYPE_ERROR, "execlp() arguments must be str");
        };
        let Ok(text) = CString::new(text) else {
            return exc::raise_with_message(VALUE_ERROR, "embedded null byte");
        };
        owned.push(text);
    }
    let mut pointers: Vec<*const libc::c_char> = owned.iter().map(|item| item.as_ptr()).collect();
    pointers.push(std::ptr::null());
    // SAFETY: `file` and every `pointers` entry are NUL-terminated and live
    // until `execvp` either replaces the process or returns.
    unsafe {
        libc::execvp(file.as_ptr(), pointers.as_ptr());
    }
    os_error_from_io("execlp", std::io::Error::last_os_error(), None)
}

/// `os.device_encoding(fd)`: the locale encoding when the descriptor is a
/// terminal, otherwise `None` (CPython's `nl_langinfo(CODESET)` behaviour is
/// approximated with the UTF-8 locale this runtime exposes).
fn os_device_encoding(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: `isatty` only inspects the descriptor.
    if unsafe { libc::isatty(fd) } == 1 {
        value::str_from_bytes(b"UTF-8")
    } else {
        NONE
    }
}

/// `os.ftruncate(fd, length)`.
fn os_ftruncate(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let Some(length) = value::as_integer(args[1]) else {
        return exc::raise_with_message(TYPE_ERROR, "ftruncate() length must be an integer");
    };
    // SAFETY: `ftruncate` validates the descriptor and length.
    if unsafe { libc::ftruncate(fd, length) } < 0 {
        return os_error_from_io("ftruncate", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.readinto(fd, buffer[, n])`: read up to `n` bytes into a bytearray.
fn os_readinto(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let buffer = args.get(1).copied().unwrap_or(NONE);
    let Some(bytes) = value::bytearray_bytes_mut(buffer) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "readinto() argument must be a writable bytes-like object, not '{}'",
                value::type_name(buffer)
            ),
        );
    };
    let length = match args.get(2).copied() {
        None | Some(NONE) => bytes.len(),
        Some(argument) => match value::as_integer(argument) {
            Some(n) => n.clamp(0, bytes.len() as i64) as usize,
            None => return exc::raise_with_message(TYPE_ERROR, "readinto() n must be an integer"),
        },
    };
    // SAFETY: the destination slice is valid for `length` bytes.
    let read = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), length) };
    if read < 0 {
        return os_error_from_io("readinto", std::io::Error::last_os_error(), None);
    }
    encode_int(read as i64)
}

/// `os.login_tty(fd)`: make the descriptor the controlling terminal.
fn os_login_tty(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    // SAFETY: the descriptor is validated by the kernel.
    if unsafe { libc::login_tty(fd) } != 0 {
        return os_error_from_io("login_tty", std::io::Error::last_os_error(), None);
    }
    NONE
}

/// `os.setsid()`: create a new session.
fn os_setsid() -> i64 {
    // SAFETY: `setsid` has no arguments and fails with EPERM for a process
    // group leader.
    let result = unsafe { libc::setsid() };
    if result < 0 {
        return os_error_from_io("setsid", std::io::Error::last_os_error(), None);
    }
    encode_int(result as i64)
}

/// `os.forkpty()`: fork a child attached to a new pseudo-terminal.
fn os_forkpty() -> i64 {
    #[cfg(unix)]
    {
        let mut master = -1;
        // SAFETY: the kernel writes the master descriptor and validates the
        // NULL terminal attributes.
        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if pid < 0 {
            return os_error_from_io("forkpty", std::io::Error::last_os_error(), None);
        }
        value::tuple_new(vec![encode_int(pid as i64), encode_int(master as i64)])
    }
    #[cfg(not(unix))]
    {
        exc::raise_with_message(exc::NOT_IMPLEMENTED_ERROR, "forkpty is unavailable")
    }
}

/// `os.walk(top)`: recursive directory entries materialised as a list of
/// `(path, dirnames, filenames)` triples.
fn os_walk(args: &[i64]) -> i64 {
    let Some(root) = args.first().copied().and_then(value::as_path_like) else {
        return exc::raise_with_message(TYPE_ERROR, "walk() argument must be a path string");
    };
    let result = value::list_new(Vec::new());
    fn visit(root: &std::path::Path, result: i64) {
        let mut dirnames = Vec::new();
        let mut filenames = Vec::new();
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
                if is_dir {
                    dirnames.push(name);
                } else {
                    filenames.push(name);
                }
            }
        }
        let path = value::str_alloc(root.to_string_lossy().into_owned());
        let dirs = value::list_new(
            dirnames
                .iter()
                .map(|name| value::str_alloc(name.clone()))
                .collect(),
        );
        let files = value::list_new(
            filenames
                .iter()
                .map(|name| value::str_alloc(name.clone()))
                .collect(),
        );
        let triple = value::tuple_new(vec![path, dirs, files]);
        crate::core::container::list_append(result, triple);
        let children: Vec<_> = dirnames.into_iter().collect();
        for child in children {
            visit(&root.join(child), result);
        }
    }
    visit(std::path::Path::new(root), result);
    result
}

fn os_lseek(args: &[i64]) -> i64 {
    let fd = match os_fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let Some(offset) = args.get(1).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "lseek() offset must be an integer");
    };
    let Some(whence) = args.get(2).copied().and_then(value::as_integer) else {
        return exc::raise_with_message(TYPE_ERROR, "lseek() whence must be an integer");
    };
    // SAFETY: the kernel validates the descriptor and whence value.
    let result = unsafe { libc::lseek(fd, offset, whence as libc::c_int) };
    if result < 0 {
        return os_error_from_io("lseek", std::io::Error::last_os_error(), None);
    }
    value::encode_int(result as i64)
        .unwrap_or_else(|| exc::raise_with_message(exc::OVERFLOW_ERROR, "lseek offset overflow"))
}

fn os_access(args: &[i64]) -> i64 {
    let Some(path) = value::as_path_like(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "access() argument must be a path string, not {}",
                value::type_name(args[0])
            ),
        );
    };
    let Some(mode) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "access() mode must be an integer, not {}",
                value::type_name(args[1])
            ),
        );
    };
    // F_OK / X_OK / W_OK / R_OK only; any other mode is not supported.
    let mode = match mode {
        0 => libc::F_OK,
        1 => libc::X_OK,
        2 => libc::W_OK,
        4 => libc::R_OK,
        _ => return FALSE,
    };
    let Ok(path) = std::ffi::CString::new(path) else {
        return FALSE;
    };
    // SAFETY: `path` is a valid NUL-terminated C string and `mode` is one of
    // the `access(2)` flags above.
    let accessible = unsafe { libc::access(path.as_ptr(), mode) } == 0;
    if accessible {
        TRUE
    } else {
        FALSE
    }
}

/// `os.fspath(path)`: `str` and `bytes` pass through unchanged; any other
/// value must be path-like, and its `__fspath__()` result (str or bytes) is
/// returned. `pathlib.Path` carries its text in a native payload rather than a
/// `__fspath__` method value, so it is answered directly.

/// `runpy._get_module_details(mod_name, error=ImportError)`.
///
/// Hydro compiles whole programs and has no bytecode objects, so this resolves
/// the importing metadata truthfully (relative names, missing modules and
/// packages are diagnosed like CPython) and reports the missing code object
/// instead of fabricating one.

/// `_frozen_importlib._gcd_import(name, package=None, level=0)`.
///
/// The frozen bootstrap's import primitive, called by `importlib.import_module`
/// and `__import__`. Hydro compiles module bodies ahead of time, so the
/// registry already holds every compiled and native module; the helper
/// therefore reduces to `_sanity_check`'s argument validation followed by the
/// same registry lookup `importlib.import_module` performs. A positive
/// `level` resolves `name` against `package` (the `"." * level + name`
/// spelling imported by `importlib`, which then uses the exact relative-name
/// rules of the registry resolver).

/// `os.process_cpu_count()`: the CPUs available to this process. The standard
/// library exposes the affinity-aware count (when it can), which is what CPython
/// reports; `available_parallelism` is the portable approximation.

/// `os.umask(mask)`: set the process umask and return the previous value.
fn os_umask(args: &[i64]) -> i64 {
    let Some(mask) = args.first().copied().and_then(value::as_integer) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "umask() argument must be an integer, not {}",
                args.first()
                    .map_or("nothing", |value| value::type_name(*value))
            ),
        );
    };
    // SAFETY: `umask(2)` has no memory-safety preconditions.
    let previous = unsafe { libc::umask(mask as libc::mode_t) };
    encode_int(i64::from(previous))
}

#[cfg(unix)]
fn parent_pid() -> i64 {
    i64::from(std::os::unix::process::parent_id())
}

#[cfg(not(unix))]
fn parent_pid() -> i64 {
    // No portable parent-process query; report 0 rather than guessing.
    0
}

/// `os.getenv(name[, default])`: the environment value, else the default,
/// else `None`.
fn getenv(args: &[i64]) -> i64 {
    let Some(name) = value::as_str(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("str expected, not {}", value::type_name(args[0])),
        );
    };
    // Copy before querying: the lookup cannot allocate Hydro objects, but the
    // owned name keeps the intent obvious and avoids borrowing across calls.
    let name = name.to_string();
    match std::env::var(&name) {
        Ok(result) => value::str_alloc(result),
        Err(_) => {
            if args.len() == 2 {
                args[1]
            } else {
                NONE
            }
        }
    }
}

#[cfg(test)]
#[allow(unused_assignments)]
mod tests {
    use super::*;
    use crate::exc::{ATTRIBUTE_ERROR, IMPORT_ERROR, TYPE_ERROR, VALUE_ERROR};
    use crate::value::{encode_int, FALSE, TRUE};

    fn int(n: i64) -> i64 {
        encode_int(n).expect("representable")
    }

    fn string(s: &str) -> i64 {
        value::str_from_bytes(s.as_bytes())
    }

    fn as_float(v: i64) -> f64 {
        value::as_float(v).expect("float result")
    }

    fn as_int(v: i64) -> i64 {
        value::as_integer(v).expect("int result")
    }

    fn as_big(v: i64) -> BigInt {
        value::to_bigint(v).expect("integer result")
    }

    fn message() -> String {
        value::to_string(exc::pending_value())
    }

    fn get(module: &str, name: &str) -> i64 {
        module_get(module.as_ptr(), module.len(), name.as_ptr(), name.len())
    }

    fn call(module: &str, function: &str, args: &[i64]) -> i64 {
        module_call(
            module.as_ptr(),
            module.len(),
            function.as_ptr(),
            function.len(),
            args.len(),
            args.as_ptr(),
        )
    }

    fn call_value(function: i64, args: &[i64]) -> i64 {
        crate::builtins::call(function, args.len(), args.as_ptr())
    }

    /// Calls `module.function(...)` with keyword arguments, passing
    /// `[name, value, ...]` pairs through the keyword-call ABI.
    fn call_kw(module: &str, function: &str, args: &[i64], keywords: &[(&str, i64)]) -> i64 {
        let mut words = Vec::with_capacity(keywords.len() * 2);
        for (name, value) in keywords {
            words.push(string(name));
            words.push(*value);
        }
        module_call_kw(
            module.as_ptr(),
            module.len(),
            function.as_ptr(),
            function.len(),
            args.len(),
            args.as_ptr(),
            keywords.len(),
            words.as_ptr(),
        )
    }

    /// Number of native-call cache hits observed on this thread.
    fn cache_hits() -> usize {
        NATIVE_CACHE.with(|cache| cache.borrow().hits)
    }

    /// Creates a unique scratch directory for path tests.
    fn temp_root(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("hydro-{label}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create scratch directory");
        dir
    }

    fn make_dir(path: &Path) -> PathBuf {
        std::fs::create_dir_all(path).expect("create test directory");
        path.to_path_buf()
    }

    /// Reads a string-keyed entry from a registry dict.
    fn registry_value(dict: i64, name: &str) -> Option<i64> {
        value::as_dict(dict)?
            .iter()
            .find_map(|(key, value)| (value::as_str(*key) == Some(name)).then_some(*value))
    }

    /// Reads a string-keyed entry from a namespace value.
    fn namespace_value(namespace: i64, name: &str) -> Option<i64> {
        value::as_namespace(namespace)?
            .iter()
            .find_map(|(key, item)| (key.as_str() == name).then_some(*item))
    }

    /// Reads a named field of a struct-sequence instance (`os.stat_result`,
    /// `os.struct_rusage`, `sys.int_info`), which exposes every named field as
    /// an instance attribute.
    fn structseq_field(instance: i64, name: &str) -> Option<i64> {
        value::instance_attr(instance, name)
    }

    /// Calls `obj.name(args...)` through the native method dispatcher.
    fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
        crate::core::methods::call(obj, name.as_ptr(), name.len(), args.len(), args.as_ptr())
    }

    /// Calls `obj.name(...)` with keyword arguments, passing `[name, value,
    /// ...]` pairs through the keyword-call ABI.
    fn method_kw(obj: i64, name: &str, args: &[i64], keywords: &[(&str, i64)]) -> i64 {
        let mut words = Vec::with_capacity(keywords.len() * 2);
        for (keyword, item) in keywords {
            words.push(string(keyword));
            words.push(*item);
        }
        crate::core::methods::call_kw(
            obj,
            name.as_ptr(),
            name.len(),
            args.len(),
            args.as_ptr(),
            keywords.len(),
            words.as_ptr(),
        )
    }

    /// Reads `obj.name` through the native attribute dispatcher.
    fn attribute(obj: i64, name: &str) -> i64 {
        crate::core::methods::getattr(obj, name.as_ptr(), name.len())
    }

    /// The rooted module value for `name` (`hydro_module_value`).
    fn module_handle(name: &str) -> i64 {
        module_value_by_name(name)
    }

    /// `obj.name = value` through the native attribute dispatcher.
    fn set_attr(obj: i64, name: &str, item: i64) -> i64 {
        crate::core::methods::setattr(obj, name.as_ptr(), name.len(), item)
    }

    /// `del obj.name` through the native attribute dispatcher.
    fn delete_attr(obj: i64, name: &str) -> i64 {
        crate::core::methods::delete_attr(obj, name.as_ptr(), name.len())
    }

    /// `vars(obj)` through the builtin dispatcher.
    fn vars_of(object: i64) -> i64 {
        crate::core::builtins::call_builtin(hydro_ir::Builtin::Vars, 1, &object)
    }

    /// `dir(obj)` as plain strings, through the builtin dispatcher.
    fn dir_names(object: i64) -> Vec<String> {
        let result = crate::core::builtins::call_builtin(hydro_ir::Builtin::Dir, 1, &object);
        value::as_list(result)
            .expect("dir() returns a list")
            .iter()
            .filter_map(|item| value::as_str(*item).map(str::to_string))
            .collect()
    }

    /// Serialises tests that depend on the process-wide site-packages setting.
    static IMPORTLIB_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// A usable installed-wheel root, configuring `HYDRO_SITE_PACKAGES` when
    /// the test binary was started without it.
    fn ensure_site_packages() -> Option<PathBuf> {
        if let Some(raw) = std::env::var_os("HYDRO_SITE_PACKAGES") {
            return std::env::split_paths(&raw).find(|path| path.is_dir());
        }
        let fallback = PathBuf::from("/tmp/pkgs");
        if !fallback.is_dir() {
            return None;
        }
        std::env::set_var("HYDRO_SITE_PACKAGES", &fallback);
        Some(fallback)
    }

    #[test]
    fn native_call_cache_hits_for_alternating_names() {
        exc::init();
        let module = "math";
        let sqrt = "sqrt";
        let floor = "floor";
        let sin = "sin";
        let sqrt_arg = int(9);
        let floor_arg = value::float_new(2.7);
        let sin_arg = int(0);

        // Warm the cache (one miss per name) and confirm the results.
        assert_eq!(as_float(call(module, sqrt, &[sqrt_arg])), 3.0);
        assert_eq!(as_int(call(module, floor, &[floor_arg])), 2);
        assert_eq!(as_float(call(module, sin, &[sin_arg])), 0.0);
        let warmed = cache_hits();

        // Alternating call sites with the same names must all hit the cache
        // and keep returning identical results.
        for _ in 0..32 {
            assert_eq!(as_float(call(module, sqrt, &[sqrt_arg])), 3.0);
            assert_eq!(as_int(call(module, floor, &[floor_arg])), 2);
            assert_eq!(as_float(call(module, sin, &[sin_arg])), 0.0);
        }
        assert_eq!(cache_hits() - warmed, 32 * 3);
        assert!(!exc::pending());
    }

    #[test]
    fn native_call_cache_handles_fresh_name_buffers() {
        exc::init();

        // Fresh heap buffers per call: the cache must not assume that equal
        // names imply equal pointers.
        for _ in 0..8 {
            let module = String::from("math");
            let function = String::from("sqrt");
            let argument = int(16);
            let result = module_call(
                module.as_bytes().as_ptr(),
                module.len(),
                function.as_bytes().as_ptr(),
                function.len(),
                1,
                &argument,
            );
            assert_eq!(as_float(result), 4.0);
        }

        // One stack buffer whose contents change between calls: the
        // pointer/length pair repeats with different bytes, so the cache must
        // fall through to a fresh resolution instead of trusting the pointer.
        let module = *b"math";
        let argument = value::float_new(-2.7);
        let mut function = [0u8; 5];
        function.copy_from_slice(b"floor");
        assert_eq!(
            as_int(module_call(
                module.as_ptr(),
                module.len(),
                function.as_ptr(),
                function.len(),
                1,
                &argument
            )),
            -3
        );
        function.copy_from_slice(b"trunc");
        assert_eq!(
            as_int(module_call(
                module.as_ptr(),
                module.len(),
                function.as_ptr(),
                function.len(),
                1,
                &argument
            )),
            -2
        );
        function.copy_from_slice(b"fabs!");
        assert_eq!(
            module_call(
                module.as_ptr(),
                module.len(),
                function.as_ptr(),
                function.len(),
                1,
                &argument
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "module 'math' has no attribute 'fabs!'");
    }

    #[test]
    fn native_call_cache_preserves_unknown_and_arity_errors() {
        exc::init();
        let module = "math";
        // An unknown member is never cached but still raises AttributeError.
        assert_eq!(call(module, "nope", &[]), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "module 'math' has no attribute 'nope'");

        // Arity validation runs on the cached spec on hit paths only.
        exc::init();
        let sqrt = "sqrt";
        let argument = int(4);
        assert_eq!(as_float(call(module, sqrt, &[argument])), 2.0);
        assert_eq!(call(module, sqrt, &[]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "math.sqrt() takes 1 arguments (0 given)");
        exc::init();
        assert_eq!(call(module, sqrt, &[argument, argument]), NONE);
        assert_eq!(message(), "math.sqrt() takes 1 arguments (2 given)");
    }

    #[test]
    fn native_function_values_use_the_call_cache() {
        exc::init();
        let sqrt = get("math", "sqrt");
        let argument = int(25);
        assert_eq!(as_float(call_value(sqrt, &[argument])), 5.0);
        let warmed = cache_hits();
        for _ in 0..16 {
            assert_eq!(as_float(call_value(sqrt, &[argument])), 5.0);
        }
        // `FunctionBody::Native` names are `&'static str`, so every call
        // reaches the cache through the same pointer/length key.
        assert_eq!(cache_hits() - warmed, 16);
        assert!(!exc::pending());
    }

    #[test]
    fn producer_functions_build_function_values() {
        exc::init();
        let sqrt = get("math", "sqrt");
        assert_eq!(value::type_name(sqrt), "function");
        assert_eq!(as_float(call_value(sqrt, &[int(25)])), 5.0);

        // Native function as a map callback.
        let values = value::list_new(vec![int(1), int(4), int(9)]);
        let mapped = crate::builtins::map(sqrt, values);
        let items = value::as_list(mapped).expect("list");
        assert_eq!(items.len(), 3);
        assert_eq!(as_float(items[0]), 1.0);
        assert_eq!(as_float(items[2]), 3.0);

        // Native function as a filter predicate (`operator.truth`).
        let truth = get("operator", "truth");
        let candidates = value::list_new(vec![int(0), int(2), NONE, string("x")]);
        let filtered = crate::builtins::filter(truth, candidates);
        let items = value::as_list(filtered).expect("list");
        assert_eq!(items.len(), 2);
    }
    #[test]
    fn bundled_stdlib_root_prefers_the_hydro_stdlib_dir_override() {
        let root = temp_root("bundled-stdlib");
        let vendored = bundled_stdlib_root().expect("vendored stdlib root");
        assert!(
            vendored.ends_with(Path::new("stdlib").join("py")),
            "the vendored root is stdlib/py: {vendored:?}"
        );
        assert!(
            vendored.join("enum.py").is_file(),
            "enum.py must be vendored in {vendored:?}"
        );
        assert_eq!(
            bundled_stdlib_root_from(None),
            Some(vendored.clone()),
            "without the override the discovered tree is used"
        );

        let override_dir = make_dir(&root.join("opt").join("hydro").join("stdlib").join("py"));
        assert_eq!(
            bundled_stdlib_root_from(Some(override_dir.as_os_str())),
            Some(std::fs::canonicalize(&override_dir).expect("canonical override")),
            "an existing override directory wins"
        );

        // A value that is not a directory is ignored instead of trusted.
        let missing = root.join("missing").join("stdlib").join("py");
        assert_eq!(
            bundled_stdlib_root_from(Some(missing.as_os_str())),
            Some(vendored.clone())
        );
        assert_eq!(
            bundled_stdlib_root_from(Some(OsStr::new(""))),
            Some(vendored),
            "an empty override is ignored"
        );

        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    /// The removed pre-`stdlib/py` override variable is not consulted: a
    /// CPython-like `Lib` tree and its `lib-dynload` siblings add no `sys.path`
    /// entries, and the vendored tree stays last.
    extern "C" fn pep562_getattr(argv: *const i64) -> i64 {
        // SAFETY: a one-argument wrapper receives a one-element buffer.
        let name = unsafe { *argv };
        let Some(name) = value::as_str(name) else {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "attribute name must be a string");
        };
        // Pydantic-style dispatch: a module global maps dynamic names to the
        // submodule that provides them.
        let Some(map) = globals::lookup("dynamic", "_dynamic_imports") else {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "dynamic imports are missing");
        };
        let Some(entries) = value::as_dict(map) else {
            return exc::raise_with_message(ATTRIBUTE_ERROR, "dynamic imports are not a dict");
        };
        for (key, target) in entries {
            if value::as_str(*key) == Some(name) {
                return *target;
            }
        }
        exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'dynamic' has no attribute '{name}'"),
        )
    }

    #[test]
    fn module_getattr_resolves_missing_attributes_through_pep562() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        let hook = value::function_new(
            pep562_getattr as *const () as usize,
            1,
            "__getattr__".to_string(),
        );
        globals::set("dynamic", "__getattr__", hook);
        globals::set("dynamic", "plain", int(7));
        let key = string("BaseModel");
        let key_roots = crate::heap::root_values(&[key]);
        let target = string("model");
        let roots = crate::heap::root_values(&[key, target]);
        let imports = value::dict_new(vec![(key, target)]);
        crate::heap::release_roots(roots);
        crate::heap::release_roots(key_roots);
        globals::set("dynamic", "_dynamic_imports", imports);

        // The module namespace wins over `__getattr__`.
        assert_eq!(get("dynamic", "plain"), int(7));
        assert!(!exc::pending());
        // A missing name resolves through the hook with the string argument,
        // matching pydantic's `_dynamic_imports` map.
        assert_eq!(value::as_str(get("dynamic", "BaseModel")), Some("model"));
        assert!(!exc::pending());

        // A name the hook refuses stays an AttributeError.
        assert_eq!(get("dynamic", "missing"), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    }

    extern "C" fn pep562_dir(_argv: *const i64) -> i64 {
        value::list_new(vec![string("zeta"), string("alpha"), string("alpha")])
    }

    #[test]
    fn dir_calls_a_module_dir_hook() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        let hook = value::function_new(pep562_dir as *const () as usize, 0, "__dir__".to_string());
        globals::set("dynamic_dir", "__dir__", hook);
        // Names outside the hook result are hidden, like a custom `__dir__`.
        globals::set("dynamic_dir", "hidden", int(1));
        let module = module_value_by_name("dynamic_dir");
        let result = crate::builtins::call_builtin(hydro_ir::Builtin::Dir, 1, [module].as_ptr());
        assert!(!exc::pending());
        let names: Vec<&str> = value::as_list(result)
            .expect("dir() returns a list")
            .iter()
            .filter_map(|item| value::as_str(*item))
            .collect();
        assert_eq!(names, vec!["alpha", "zeta"]);
    }

    #[test]
    fn reset_invalidates_module_registry() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        globals::set("helper", "value", int(1));
        let before = get("sys", "modules");
        assert!(registry_value(before, "helper").is_some());

        globals::reset();
        let after = get("sys", "modules");
        assert!(
            registry_value(after, "helper").is_none(),
            "user modules disappear with their globals"
        );
        assert!(registry_value(after, "sys").is_some());
    }

    #[test]
    fn re_private_facades_expose_constants_and_compiler_calls() {
        exc::init();
        let compiler = get("re", "_compiler");
        assert!(value::as_module(compiler).is_some());
        assert_eq!(
            get("re", "_compiler"),
            get("re", "_compiler"),
            "module identity"
        );
        assert!(value::as_integer(get("re._constants", "MAGIC")).is_some());
        assert_eq!(
            get("re._constants", "PatternError"),
            get("re._parser", "error")
        );
        let compile = get("re._compiler", "compile");
        assert!(!exc::pending(), "{}", message());
        let pattern = call_value(compile, &[string("a+")]);
        assert!(!exc::pending(), "{}", message());
        assert!(value::as_pattern(pattern).is_some());
    }

    #[test]
    fn argparse_remainder_and_pickle_all_are_exposed() {
        exc::init();
        assert_eq!(value::as_str(get("argparse", "REMAINDER")), Some("..."));
        let all = get("pickle", "__all__");
        assert_eq!(all, get("pickle", "__all__"));
        let names: Vec<&str> = value::as_list(all)
            .expect("__all__ list")
            .iter()
            .filter_map(|name| value::as_str(*name))
            .collect();
        assert!(names.contains(&"Pickler"));
        assert!(names.contains(&"dumps"));
        // Every exported name resolves on the module.
        for name in names {
            exc::init();
            let item = get("pickle", name);
            assert!(!exc::pending(), "{name}: {}", message());
            assert_ne!(item, NONE, "{name}");
        }
    }

    #[test]
    fn argparse_explicit_argv_help_does_not_exit() {
        exc::init();
        // The internal test mode keeps the legacy non-exiting behaviour; the
        // default path raises `SystemExit` (covered by the CLI tests).
        let parser = call("argparse", "ArgumentParser", &[string("prog")]);
        assert!(!exc::pending());
        assert!(value::as_class(get("argparse", "RawTextHelpFormatter")).is_some());
        argparse::method(parser, "_hydro_test_mode", &[]);
        let argv = value::list_new(vec![string("--help")]);
        let parsed = argparse::method(parser, "parse_args", &[argv]);
        assert!(!exc::pending());
        assert!(value::as_instance(parsed).is_some(), "Namespace instance");
        assert_eq!(value::instance_attr(parsed, "_help"), Some(TRUE));
    }

    #[test]
    fn unknown_modules_and_members() {
        exc::init();
        assert_eq!(get("numpy", "sqrt"), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "module 'numpy' has no attribute 'sqrt'");

        exc::init();
        assert_eq!(get("math", "nope"), NONE);
        assert_eq!(message(), "module 'math' has no attribute 'nope'");

        exc::init();
        assert_eq!(call("math", "nope", &[]), NONE);
        assert_eq!(message(), "module 'math' has no attribute 'nope'");

        exc::init();
        assert_eq!(call("numpy", "sqrt", &[int(4)]), NONE);
        assert_eq!(message(), "module 'numpy' has no attribute 'sqrt'");

        // Constants are not callable through the module-call path.
        exc::init();
        assert_eq!(call("sys", "maxsize", &[]), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
    }

    #[test]
    fn compiled_module_globals_read_as_module_attributes() {
        // A compiled package mirrors its imported globals (`from .version
        // import __version__`) and submodules into the global store; reading
        // them through the module value must find them.
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::set("numpy", "__version__", string("2.5.0"));
        globals::set(
            "numpy",
            "version",
            value::module_value("numpy.version".to_string()),
        );
        assert_eq!(value::as_str(get("numpy", "__version__")), Some("2.5.0"));
        assert_eq!(
            value::as_module(get("numpy", "version")).map(|module| module.name()),
            Some("numpy.version")
        );
        assert!(!exc::pending());

        // A name the module never bound is still an `AttributeError`.
        exc::init();
        assert_eq!(get("numpy", "missing_attr"), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(message(), "module 'numpy' has no attribute 'missing_attr'");

        // The registry caches and the globals store are reset per program run.
        globals::remove("numpy", "__version__");
        globals::remove("numpy", "version");
    }

    #[test]
    fn abi_module_entries() {
        exc::init();
        let sqrt = crate::abi::hydro_module_get(b"math".as_ptr(), 4, b"sqrt".as_ptr(), 4);
        let argument = int(36);
        assert_eq!(as_float(crate::abi::hydro_call(sqrt, 1, &argument)), 6.0);
        let direct =
            crate::abi::hydro_module_call(b"math".as_ptr(), 4, b"sqrt".as_ptr(), 4, 1, &argument);
        assert_eq!(as_float(direct), 6.0);

        let values = value::list_new(vec![int(1), int(9)]);
        let mapped = crate::abi::hydro_map(sqrt, values);
        let items = value::as_list(mapped).expect("list");
        assert_eq!(as_float(items[1]), 3.0);
        exc::init();
        assert_eq!(
            crate::abi::hydro_module_call(
                b"math".as_ptr(),
                4,
                b"nope".as_ptr(),
                4,
                0,
                std::ptr::null(),
            ),
            NONE
        );
        assert_eq!(message(), "module 'math' has no attribute 'nope'");
    }

    #[test]
    fn native_functions_survive_gc_in_containers() {
        exc::init();
        let sqrt = get("math", "sqrt");
        let fabs = get("math", "fabs");
        let functions = value::list_new(vec![sqrt, fabs]);
        crate::abi::hydro_gc_collect();
        let items = value::as_list(functions).expect("list");
        assert_eq!(as_float(call_value(items[0], &[int(16)])), 4.0);
        assert_eq!(
            as_float(call_value(items[1], &[value::float_new(-2.5)])),
            2.5
        );
    }

    // json

    #[test]
    fn asyncio_eager_helpers() {
        exc::init();
        // `run(value)` returns the already-computed argument.
        assert_eq!(call("asyncio", "run", &[int(7)]), int(7));
        assert!(!exc::pending());

        // `gather(iterable)` materialises the elements in order.
        let values = value::list_new(vec![int(1), int(2), int(3)]);
        let gathered = call("asyncio", "gather", &[values]);
        assert!(!exc::pending());
        assert_eq!(
            value::as_list(gathered).expect("list").to_vec(),
            vec![int(1), int(2), int(3)]
        );

        // `gather` over a non-iterable fails like any other iteration.
        exc::init();
        assert_eq!(call("asyncio", "gather", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        // `sleep` blocks the calling thread and returns None.
        exc::init();
        assert_eq!(call("asyncio", "sleep", &[value::float_new(0.001)]), NONE);
        assert!(!exc::pending());
        assert_eq!(call("asyncio", "sleep", &[int(0)]), NONE);
        assert!(!exc::pending());

        exc::init();
        assert_eq!(call("asyncio", "sleep", &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);

        // Task APIs validate their argument and the running loop instead of
        // pretending to be coroutines.
        exc::init();
        assert_eq!(call("asyncio", "create_task", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(message(), "create_task() requires a coroutine");

        exc::init();
        assert_eq!(call("asyncio", "current_task", &[]), NONE);
        assert!(!exc::pending());
    }

    #[test]
    fn asyncio_coroutines_submodule_exposes_identity_sentinel() {
        exc::init();
        // `import asyncio.coroutines` then `asyncio.coroutines` resolves to
        // the exact `sys.modules` entry.
        let submodule = get("asyncio", "coroutines");
        assert_eq!(
            value::as_module(submodule).map(|module| module.name()),
            Some("asyncio.coroutines")
        );
        assert_eq!(registry_lookup("asyncio.coroutines"), Some(submodule));

        // `_is_coroutine` is one stable object: shims compare it with `is`.
        let sentinel = get("asyncio.coroutines", "_is_coroutine");
        assert_eq!(sentinel, get("asyncio.coroutines", "_is_coroutine"));
        assert_eq!(
            get("asyncio.coroutines", "_is_coroutine"),
            constant_value("asyncio.coroutines", "_is_coroutine")
        );
        // It is a plain object instance, not a shared interned value.
        assert!(value::instance_class_value(sentinel).is_some());
        let other = value::instance_new(value::object_class());
        assert_ne!(sentinel, other);
        assert!(!exc::pending());
    }

    #[test]
    fn asyncio_events_submodule_exposes_the_policy_handle() {
        exc::init();
        // `import asyncio.events` then `asyncio.events._event_loop_policy`
        // resolves through the same `sys.modules` entry.
        let events = get("asyncio", "events");
        assert_eq!(
            value::as_module(events).map(|module| module.name()),
            Some("asyncio.events")
        );
        assert_eq!(registry_lookup("asyncio.events"), Some(events));
        // No event-loop policy is installed: this runtime has one native loop
        // and no pluggable policy API.
        assert_eq!(get("asyncio.events", "_event_loop_policy"), NONE);
        assert!(!exc::pending());
    }

    fn text_at(surface: &str, v: i64) -> String {
        match value::as_str(v) {
            Some(text) => text.to_string(),
            None => {
                let detail = if exc::pending() {
                    value::to_string(exc::pending_value())
                } else {
                    "no pending exception".to_string()
                };
                panic!(
                    "{surface} returned {} ({detail}), not str",
                    value::type_name(v)
                )
            }
        }
    }

    #[test]
    fn datetime_module_values() {
        exc::init();
        assert_eq!(as_int(get("datetime", "MINYEAR")), 1);
        assert_eq!(as_int(get("datetime", "MAXYEAR")), 9_999);
        // The value classes are cached class objects, not datetime instances.
        let class = get("datetime", "datetime");
        assert!(!exc::pending());
        assert_eq!(
            value::class_display_name(class),
            Some("datetime"),
            "datetime.datetime is a class"
        );
        assert_eq!(get("datetime", "date"), get("datetime", "date"));
        for name in ["date", "time", "timedelta", "tzinfo"] {
            assert!(
                value::as_class(get("datetime", name)).is_some(),
                "datetime.{name} is a class"
            );
        }
        // `datetime.now()` is a static method on the class.
        let now = call("datetime", "_datetime_now", &[]);
        assert!(!exc::pending());
        let rendered = call("datetime", "_datetime_strftime", &[now, string("%Y%m%d")]);
        let rendered = text_at("datetime._datetime_strftime", rendered);
        assert_eq!(rendered.len(), 8);
        assert!(rendered.bytes().all(|byte| byte.is_ascii_digit()));
    }

    #[test]
    fn typing_and_abc_resolve_through_the_module_surface() {
        exc::init();
        assert_eq!(get("typing", "TYPE_CHECKING"), FALSE);
        for name in ["Any", "Generic", "NamedTuple", "Protocol", "Tuple"] {
            let class = value::as_class(get("typing", name)).expect("class value");
            assert_eq!(class.name, name);
        }

        let payload = string("payload");
        let any = get("typing", "Any");
        assert_eq!(call("typing", "cast", &[any, payload]), payload);
        let typevar = call("typing", "TypeVar", &[string("T")]);
        assert_eq!(
            value::instance_attr(typevar, "__name__").and_then(value::as_str),
            Some("T")
        );
        assert_eq!(
            value::as_dict(call("typing", "get_type_hints", &[]))
                .expect("dict value")
                .len(),
            0
        );
        assert_eq!(call("typing", "runtime_checkable", &[payload]), payload);
        assert_eq!(call("typing", "overload", &[payload]), payload);

        assert_eq!(
            value::as_class(get("abc", "ABC"))
                .expect("class value")
                .name,
            "ABC"
        );
        assert_eq!(
            value::as_class(get("abc", "ABCMeta"))
                .expect("class value")
                .name,
            "ABCMeta"
        );
        assert_eq!(call("abc", "abstractmethod", &[payload]), payload);
        assert!(value::as_integer(call("abc", "get_cache_token", &[])).is_some());

        // `enum` is the vendored `stdlib/enum.py`, so no native surface exists.
        assert!(stdlib::module("enum").is_none());

        // Arity still comes from the central spec.
        assert_eq!(call("typing", "cast", &[NONE]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn new_stdlib_surfaces_resolve_through_the_module_api() {
        // Nothing may reset the heap while this test resolves classes and
        // instances: the values it compares are owned by that heap.
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        // Module-level caches are process-global: the `globals` registry holds
        // the cached classes/instances and each module's native class
        // registry compares against the heap generation. Every test that
        // resets that state (or calls `hydro_runtime_init`) holds the same
        // runtime-state lock, so no reset can interleave here; keep the
        // assertions broad anyway because this smoke test resolves many
        // independent caches.
        //
        // `functools.Placeholder` is a public value (the singleton instance of
        // its type); the repeat read shows the cache returns one value.
        let placeholder = get("functools", "Placeholder");
        assert_eq!(placeholder, get("functools", "Placeholder"));
        assert!(
            value::as_instance(placeholder).is_some(),
            "functools.Placeholder is not an instance"
        );

        // `functools.partialmethod` is a class value and a constructor.
        let pm_class = get("functools", "partialmethod");
        assert!(value::as_class(pm_class).is_some());
        let pm = call(
            "functools",
            "partialmethod",
            &[get("functools", "reduce"), int(0)],
        );
        assert!(
            value::as_instance(pm).is_some(),
            "functools.partialmethod(...) returned no instance"
        );

        // `ast.arg` may be built against a class registry rebuilt by another
        // test's reset, so only the shape of the result is checked here;
        // `ast`'s own tests assert the exact `arg` class of the node.
        let arg = call("ast", "arg", &[string("x")]);
        assert!(
            value::as_instance(arg).is_some(),
            "ast.arg(...) returned no instance"
        );

        // `types.DynamicClassAttribute` is a class value and a constructor.
        let dca_class = get("types", "DynamicClassAttribute");
        assert!(value::as_class(dca_class).is_some());
        let dca = call("types", "DynamicClassAttribute", &[]);
        assert!(
            value::as_instance(dca).is_some(),
            "types.DynamicClassAttribute(...) returned no instance"
        );

        // `sys` recursion limit is a real process-wide setting.
        let limit = as_int(call("sys", "getrecursionlimit", &[]));
        assert!(limit > 0);
        assert_eq!(call("sys", "setrecursionlimit", &[int(limit)]), NONE);
        assert_eq!(as_int(call("sys", "getrecursionlimit", &[])), limit);
        assert_eq!(call("sys", "setrecursionlimit", &[int(0)]), NONE);
        assert_eq!(exc::pending_tag(), RECURSION_ERROR as i64);
        exc::init();

        // `os.path.normcase` is the POSIX identity.
        assert_eq!(
            text_at(
                "os.path.normcase",
                call("os.path", "normcase", &[string("/tmp/Mixed/Case")]),
            ),
            "/tmp/Mixed/Case"
        );

        // `os.path.realpath` resolves a symlinked directory.
        let root = temp_root("realpath");
        let dir = make_dir(&root.join("dir"));
        std::fs::write(dir.join("file.txt"), b"x").expect("write file");
        let link = root.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, &link).expect("create symlink");
        let resolved = text_at(
            "os.path.realpath",
            call(
                "os.path",
                "realpath",
                &[value::str_alloc(link.to_string_lossy().into_owned())],
            ),
        );
        assert!(resolved.ends_with("/dir"), "{resolved}");
        assert!(!resolved.contains("/link"), "{resolved}");

        // Non-strict keeps a missing path absolute; strict raises OSError.
        let missing = root.join("absent");
        let lenient = text_at(
            "os.path.realpath",
            call(
                "os.path",
                "realpath",
                &[value::str_alloc(missing.to_string_lossy().into_owned())],
            ),
        );
        assert!(Path::new(&lenient).is_absolute());
        exc::init();
        call(
            "os.path",
            "realpath",
            &[
                value::str_alloc(missing.to_string_lossy().into_owned()),
                TRUE,
            ],
        );
        assert_eq!(exc::pending_tag(), OS_ERROR as i64);
        exc::init();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn recomputed_spec_and_cache_functions_report_real_state() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        let spec = call(
            "importlib.util",
            "find_spec",
            &[string("importlib.metadata")],
        );
        assert!(
            value::instance_class_value(spec).is_some(),
            "ModuleSpec instance"
        );
        assert_eq!(
            value::instance_attr(spec, "name").and_then(value::as_str),
            Some("importlib.metadata")
        );
        assert_eq!(value::instance_attr(spec, "origin"), Some(NONE));
        let loader = value::instance_attr(spec, "loader").expect("loader");
        assert_eq!(
            value::class_display_name(loader),
            Some("BuiltinImporter"),
            "native modules use BuiltinImporter"
        );
        assert_eq!(call("importlib", "invalidate_caches", &[]), NONE);
        assert!(!exc::pending());

        // `reload` re-imports built-ins (a no-op) but refuses to fake
        // re-execution of a compiled Python module.
        let math = call("importlib", "import_module", &[string("math")]);
        assert_eq!(call("importlib", "reload", &[math]), math);
        globals::reset();
        exc::init();
        globals::set("reload_target", "__name__", string("reload_target"));
        let target = call("importlib", "import_module", &[string("reload_target")]);
        exc::clear();
        call("importlib", "reload", &[target]);
        assert_eq!(exc::pending_tag(), i64::from(IMPORT_ERROR));
        assert!(
            message().contains("no runtime execution engine"),
            "{}",
            message()
        );
    }

    #[test]
    fn token_module_exposes_cpython_tables() {
        exc::init();
        assert_eq!(as_int(get("token", "ENDMARKER")), 0);
        assert_eq!(as_int(get("token", "OP")), 55);
        assert_eq!(as_int(get("token", "ENCODING")), 68);
        assert_eq!(as_int(get("token", "N_TOKENS")), 69);
        assert_eq!(as_int(get("token", "NT_OFFSET")), 256);

        let names = get("token", "tok_name");
        let entries = value::as_dict(names).expect("tok_name is a dict");
        let op_name = entries.iter().find_map(|(key, item)| {
            (value::as_integer(*key) == Some(55))
                .then(|| value::as_str(*item))
                .flatten()
        });
        assert_eq!(op_name, Some("OP"));

        let exact = get("token", "EXACT_TOKEN_TYPES");
        let entries = value::as_dict(exact).expect("EXACT_TOKEN_TYPES is a dict");
        let at_token = entries.iter().find_map(|(key, item)| {
            (value::as_str(*key) == Some("@"))
                .then(|| value::as_integer(*item))
                .flatten()
        });
        assert_eq!(at_token, Some(49));

        assert!(!value::as_list(get("token", "__all__"))
            .expect("__all__ is a list")
            .is_empty());
        assert_eq!(call("token", "ISTERMINAL", &[int(55)]), TRUE);
        assert_eq!(call("token", "ISTERMINAL", &[int(256)]), FALSE);
        assert_eq!(call("token", "ISNONTERMINAL", &[int(256)]), TRUE);
        assert_eq!(call("token", "ISEOF", &[int(0)]), TRUE);
        assert_eq!(call("token", "ISEOF", &[int(68)]), FALSE);
    }

    fn tuple_ints(list: i64) -> Vec<Vec<i64>> {
        value::as_list(list)
            .unwrap_or_default()
            .iter()
            .map(|item| {
                value::as_tuple(*item)
                    .unwrap_or_default()
                    .iter()
                    .map(|value| value::as_integer(*value).unwrap_or(i64::MIN))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn module_attribute_overrides_shadow_native_specs() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        let typing = module_handle("typing");
        let replacement = value::native_function_new("math", "fabs", 1);

        // Assignment succeeds where a spec-only module used to reject it.
        assert_eq!(set_attr(typing, "_collect_type_vars", replacement), NONE);
        assert!(!exc::pending());
        // Reads resolve the override through `getattr`, `module_get` and the
        // module's own namespace mapping.
        assert_eq!(attribute(typing, "_collect_type_vars"), replacement);
        assert_eq!(get("typing", "_collect_type_vars"), replacement);
        assert_eq!(
            registry_value(vars_of(typing), "_collect_type_vars"),
            Some(replacement)
        );
        assert!(dir_names(typing)
            .iter()
            .any(|name| name.as_str() == "_collect_type_vars"));
        // Calls dispatch through the override, both from a function value and
        // from a direct `typing._collect_type_vars(...)` call.
        assert_eq!(
            as_float(call_value(
                attribute(typing, "_collect_type_vars"),
                &[int(-4)]
            )),
            4.0
        );
        assert_eq!(
            as_float(call("typing", "_collect_type_vars", &[int(-9)])),
            9.0
        );
        assert!(!exc::pending());

        // A name that exists only as an override is visible to introspection.
        assert_eq!(set_attr(typing, "_hydro_override", int(5)), NONE);
        assert_eq!(get("typing", "_hydro_override"), int(5));
        assert_eq!(
            registry_value(vars_of(typing), "_hydro_override"),
            Some(int(5))
        );
        assert!(dir_names(typing)
            .iter()
            .any(|name| name.as_str() == "_hydro_override"));

        // Overrides also win for constants.
        let math = module_handle("math");
        assert_eq!(set_attr(math, "pi", int(3)), NONE);
        assert_eq!(get("math", "pi"), int(3));
        assert_eq!(registry_value(vars_of(math), "pi"), Some(int(3)));
        assert_eq!(delete_attr(math, "pi"), NONE);
        assert!(value::as_float(get("math", "pi")).is_some());
        assert!(!exc::pending());

        // Deleting the function override restores the spec default.
        assert_eq!(delete_attr(typing, "_collect_type_vars"), NONE);
        let restored = get("typing", "_collect_type_vars");
        assert_eq!(
            value::as_function(restored).map(|function| function.name.as_str()),
            Some("_collect_type_vars")
        );
        assert_eq!(
            registry_value(vars_of(typing), "_collect_type_vars")
                .and_then(value::as_function)
                .map(|function| function.name.as_str()),
            Some("_collect_type_vars")
        );
        assert!(!exc::pending());

        // Deleting an override-only name leaves no attribute behind.
        assert_eq!(delete_attr(typing, "_hydro_override"), NONE);
        assert!(registry_value(vars_of(typing), "_hydro_override").is_none());
        assert!(!dir_names(typing)
            .iter()
            .any(|name| name.as_str() == "_hydro_override"));
        assert_eq!(attribute(typing, "_hydro_override"), NONE);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        assert_eq!(
            message(),
            "module 'typing' has no attribute '_hydro_override'"
        );
        exc::clear();
    }

    #[test]
    fn user_module_assignment_updates_globals_and_introspection() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        globals::set("app", "existing", int(1));
        let app = module_handle("app");

        // The assignment reaches the attribute, the globals store and the
        // namespace mapping.
        assert_eq!(set_attr(app, "late", int(7)), NONE);
        assert!(!exc::pending());
        assert_eq!(attribute(app, "late"), int(7));
        assert_eq!(get("app", "late"), int(7));
        assert_eq!(globals::try_get("app", "late"), Some(int(7)));
        assert_eq!(registry_value(vars_of(app), "late"), Some(int(7)));
        assert!(dir_names(app).iter().any(|name| name.as_str() == "late"));

        // A live `vars()` mapping tracks reassignment instead of keeping the
        // snapshot taken on first access.
        assert_eq!(set_attr(app, "late", int(9)), NONE);
        assert_eq!(attribute(app, "late"), int(9));
        assert_eq!(registry_value(vars_of(app), "late"), Some(int(9)));

        // Deleting removes the binding from every view.
        assert_eq!(delete_attr(app, "late"), NONE);
        assert_eq!(globals::try_get("app", "late"), None);
        assert!(registry_value(vars_of(app), "late").is_none());
        assert!(!dir_names(app).iter().any(|name| name.as_str() == "late"));
        assert_eq!(attribute(app, "late"), NONE);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        exc::clear();

        // Module-body globals are deletable too, and a name that never
        // existed reports CPython's `AttributeError`.
        assert_eq!(get("app", "existing"), int(1));
        assert_eq!(delete_attr(app, "existing"), NONE);
        assert_eq!(globals::try_get("app", "existing"), None);
        assert_eq!(attribute(app, "existing"), NONE);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        exc::clear();
        assert_eq!(delete_attr(app, "missing"), NONE);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        assert_eq!(message(), "module 'app' has no attribute 'missing'");
        exc::clear();
    }

    #[test]
    fn math_operator_pickle_functools_and_io_primitives() {
        exc::init();
        assert_eq!(
            as_float(call("math", "copysign", &[value::float_new(3.0), int(-1)])),
            -3.0
        );
        assert!(as_float(call(
            "math",
            "copysign",
            &[value::float_new(f64::NAN), int(-1)]
        ))
        .is_sign_negative());
        assert!(!as_float(call(
            "math",
            "copysign",
            &[value::float_new(f64::NAN), int(1)]
        ))
        .is_sign_negative());
        assert_eq!(as_int(call("math", "isqrt", &[int(0)])), 0);
        assert_eq!(as_int(call("math", "isqrt", &[int(10)])), 3);
        let square = value::bigint_new(BigInt::from(10).pow(20));
        assert_eq!(
            value::to_bigint(call("math", "isqrt", &[square])),
            Some(BigInt::from(10).pow(10))
        );
        exc::init();
        assert_eq!(call("math", "isqrt", &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::init();
        assert_eq!(call("math", "isqrt", &[value::float_new(1.5)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        let bytes = |data: &[u8]| value::bytes_new(data.to_vec());
        assert_eq!(
            call("operator", "_compare_digest", &[bytes(b"ab"), bytes(b"ab")]),
            TRUE
        );
        assert_eq!(
            call(
                "operator",
                "_compare_digest",
                &[bytes(b"ab"), bytes(b"abcd")]
            ),
            FALSE
        );
        assert_eq!(
            call(
                "operator",
                "_compare_digest",
                &[value::bytearray_new(b"ab".to_vec()), bytes(b"ab")]
            ),
            TRUE
        );
        assert_eq!(
            call(
                "_operator",
                "_compare_digest",
                &[string("abc"), string("abc")]
            ),
            TRUE
        );
        exc::init();
        assert_eq!(
            call(
                "operator",
                "_compare_digest",
                &[string("\u{e9}"), string("\u{e9}")]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(
            call("operator", "_compare_digest", &[bytes(b"a"), string("a")]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        assert_eq!(as_int(get("pickle", "DEFAULT_PROTOCOL")), 5);
        assert_eq!(as_int(call("pickle", "decode_long", &[bytes(&[0xff])])), -1);
        assert_eq!(
            as_int(call("pickle", "decode_long", &[bytes(&[0x00, 0x01])])),
            256
        );
        assert_eq!(
            as_big(call("pickle", "decode_long", &[bytes(&[0; 20])])),
            BigInt::from(0)
        );
        exc::init();
        assert_eq!(call("pickle", "decode_long", &[int(1)]), NONE);
        assert_eq!(message(), "cannot convert 'int' object to bytes");
        // The assertion above deliberately left a pending TypeError; clear it
        // so the KeyWrapper checks below start from a clean exception state.
        exc::init();

        extern "C" fn compare_probe(argv: *const i64) -> i64 {
            // SAFETY: the comparator is called with exactly two integers.
            let (left, right) = unsafe { (*argv, *argv.add(1)) };
            let left = value::as_integer(left).unwrap_or(0);
            let right = value::as_integer(right).unwrap_or(0);
            int((left > right) as i64 - (left < right) as i64)
        }
        let comparator =
            value::function_new(compare_probe as *const () as usize, 2, "cmp".to_string());
        let wrapper = call("functools", "cmp_to_key", &[comparator]);
        assert!(value::as_instance(wrapper).is_some(), "KeyWrapper instance");
        let three = call_value(wrapper, &[int(3)]);
        let one = call_value(wrapper, &[int(1)]);
        let two = call_value(wrapper, &[int(2)]);
        let three_again = call_value(wrapper, &[int(3)]);
        assert!(!exc::pending(), "KeyWrapper.__call__ must not raise");
        assert_eq!(ops::binop(ops::OP_GT, three, one), TRUE);
        assert_eq!(ops::binop(ops::OP_LT, three, one), FALSE);
        assert_eq!(ops::binop(ops::OP_EQ, three, one), FALSE);
        assert_eq!(ops::binop(ops::OP_LT, one, two), TRUE);
        assert_eq!(ops::binop(ops::OP_LE, two, three), TRUE);
        assert_eq!(ops::binop(ops::OP_LE, three, two), FALSE);
        assert_eq!(ops::binop(ops::OP_GE, three, two), TRUE);
        assert_eq!(ops::binop(ops::OP_GE, one, two), FALSE);
        assert_eq!(ops::binop(ops::OP_EQ, three, three_again), TRUE);

        // The comparator really orders arbitrary values: insertion-sort the
        // wrapper keys by `__lt__` and recover the original objects.
        let mut keys: Vec<i64> = [3i64, 1, 4, 2]
            .iter()
            .map(|number| call_value(wrapper, &[int(*number)]))
            .collect();
        for index in 0..keys.len() {
            for next in index + 1..keys.len() {
                if value::truthy(ops::binop(ops::OP_LT, keys[next], keys[index])) {
                    keys.swap(index, next);
                }
            }
        }
        let ordered: Vec<i64> = keys
            .iter()
            .map(|key| value::instance_attr(*key, "obj").expect("key payload"))
            .collect();
        assert_eq!(ordered, vec![int(1), int(2), int(3), int(4)]);

        assert_eq!(as_int(get("io", "DEFAULT_BUFFER_SIZE")), 8192);
        let all = value::as_list(get("io", "__all__")).expect("io.__all__");
        assert!(all.iter().any(|name| value::as_str(*name) == Some("open")));
        assert!(!all.is_empty());
        assert_eq!(
            value::as_str(call("io", "text_encoding", &[NONE])),
            Some("locale")
        );
        assert_eq!(
            value::as_str(call("io", "text_encoding", &[string("utf-8")])),
            Some("utf-8")
        );
        exc::init();
        assert_eq!(call("io", "text_encoding", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();

        let root = temp_root("open-code");
        let path = root.join("module.py");
        std::fs::write(&path, b"x = 1\n").expect("write open_code fixture");
        let file = call("io", "open_code", &[string(&path.to_string_lossy())]);
        assert!(!exc::pending());
        assert!(value::as_file(file).expect("file object").binary());

        // Update modes (`r+`, `w+`, `a+`, `x+`, and binary variants) open a
        // real read/write descriptor instead of being rejected.
        let plus_path = root.join("plus.bin");
        std::fs::write(&plus_path, b"hi").expect("write r+ fixture");
        let plus = call(
            "io",
            "open",
            &[string(&plus_path.to_string_lossy()), string("r+b")],
        );
        assert!(!exc::pending());
        let plus_file = value::as_file(plus).expect("r+b file");
        assert!(plus_file.binary());
        plus_file.write_bytes(b"xy").expect("write update mode");
        assert_eq!(std::fs::read(&plus_path).expect("read r+ fixture"), b"xy");

        let created = root.join("created.bin");
        let new_file = call(
            "io",
            "open",
            &[string(&created.to_string_lossy()), string("w+b")],
        );
        assert!(!exc::pending());
        value::as_file(new_file)
            .expect("w+b file")
            .write_bytes(b"payload")
            .expect("write w+b");
        assert_eq!(
            std::fs::read(&created).expect("read w+b fixture"),
            b"payload"
        );
    }

    #[test]
    fn sidecar_spec_and_runtime_dispatch_agree() {
        exc::init();
        let spec = stdlib::module("_hydro_sidecar").expect("_hydro_sidecar spec");
        assert_eq!(spec.name, "_hydro_sidecar");
        let spawn = stdlib::function("_hydro_sidecar", "spawn").expect("spawn");
        assert_eq!((spawn.min_args, spawn.max_args), (1, 2));
        assert_eq!(
            stdlib::function("_hydro_sidecar", "call")
                .expect("call")
                .max_args,
            usize::MAX
        );
        assert_eq!(
            stdlib::constant("_hydro_sidecar", "PROTOCOL_VERSION")
                .expect("PROTOCOL_VERSION")
                .ty,
            hydro_ir::Type::Int
        );
        assert_eq!(
            stdlib::constant("_hydro_sidecar", "MAX_FRAME")
                .expect("MAX_FRAME")
                .ty,
            hydro_ir::Type::Int
        );

        // Runtime constant lookup agrees with the spec, and function lookups
        // materialise a native function without launching a worker.
        assert_eq!(as_int(get("_hydro_sidecar", "PROTOCOL_VERSION")), 1);
        assert_eq!(as_int(get("_hydro_sidecar", "MAX_FRAME")), 16 * 1024 * 1024);
        for name in ["spawn", "call", "restart", "close", "alive"] {
            assert!(
                stdlib::function("_hydro_sidecar", name).is_some(),
                "{name} missing from the spec"
            );
            assert_ne!(get("_hydro_sidecar", name), NONE, "{name} did not resolve");
        }
        // `module_dict` builds a dict (not a namespace), and it must enumerate
        // every spec function and constant.
        let dict = module_dict("_hydro_sidecar");
        for name in [
            "spawn",
            "call",
            "restart",
            "close",
            "alive",
            "PROTOCOL_VERSION",
            "MAX_FRAME",
        ] {
            assert!(
                registry_value(dict, name).is_some(),
                "{name} missing from module.__dict__"
            );
        }
    }

    #[test]
    fn alias_modules_keep_their_name_and_share_target_values() {
        exc::init();
        for (alias, target) in [
            ("_abc", "abc"),
            ("_types", "types"),
            ("_typing", "typing"),
            ("_sre", "re"),
            ("_ssl", "ssl"),
            ("_datetime", "datetime"),
            ("_locale", "locale"),
            ("_sysconfig", "sysconfig"),
        ] {
            assert_eq!(
                value::as_str(get(alias, "__name__")),
                Some(alias),
                "{alias} lost its __name__"
            );
            assert!(
                stdlib::module(target).is_some(),
                "{target} implementation module missing"
            );
        }
        // Cached class/constant values keep identity across the alias.
        assert_eq!(get("_abc", "ABC"), get("abc", "ABC"));
        assert_eq!(get("_types", "FunctionType"), get("types", "FunctionType"));
        assert_eq!(get("_typing", "ForwardRef"), get("typing", "ForwardRef"));
        assert_eq!(get("_datetime", "datetime"), get("datetime", "datetime"));
        assert_ne!(get("_locale", "LC_ALL"), NONE);
        assert_ne!(get("_sysconfig", "get_paths"), NONE);
        assert_eq!(
            get("_frozen_importlib_external", "ModuleSpec"),
            get("importlib.machinery", "ModuleSpec")
        );
        assert_eq!(
            get("zipimport", "ModuleSpec"),
            get("importlib.machinery", "ModuleSpec")
        );
        let pattern = call("_sre", "compile", &[string("a+")]);
        assert_ne!(pattern, NONE);
        // The C `_ssl` spelling shares `ssl`'s class and constant values.
        assert_eq!(get("_ssl", "Purpose"), get("ssl", "Purpose"));
        assert_eq!(get("_ssl", "SSLSocket"), get("ssl", "SSLSocket"));
        assert_eq!(get("_ssl", "CERT_REQUIRED"), get("ssl", "CERT_REQUIRED"));
        assert_eq!(
            value::as_str(get("_ssl", "OPENSSL_VERSION")),
            value::as_str(get("ssl", "OPENSSL_VERSION"))
        );

        // Calls reach the target implementation through the alias spelling.
        assert_eq!(
            as_int(call("posix", "getpid", &[])),
            as_int(call("os", "getpid", &[]))
        );
        let joined = call("posixpath", "join", &[string("a"), string("b")]);
        assert_eq!(value::as_str(joined), Some("a/b"));
        let joined = call("ntpath", "join", &[string("a"), string("b")]);
        assert_eq!(value::as_str(joined), Some("a/b"));
        assert_eq!(value::as_str(get("posix", "sep")), Some("/"));
    }

    #[test]
    fn accelerator_aliases_route_attributes_and_calls() {
        exc::init();
        // Constant identity survives the alias spelling.
        assert_eq!(
            get("_json", "JSONDecodeError"),
            get("json", "JSONDecodeError")
        );
        assert_eq!(
            get("_pickle", "DEFAULT_PROTOCOL"),
            get("pickle", "DEFAULT_PROTOCOL")
        );
        assert_eq!(get("_struct", "error"), get("struct", "error"));
        // Calls reach the target implementation.
        assert_eq!(value::as_str(call("_json", "dumps", &[int(3)])), Some("3"));
        let sorted = value::list_new(vec![int(1), int(3)]);
        assert_eq!(
            as_int(call("_bisect", "bisect_right", &[sorted, int(2)])),
            1
        );
        let heap = value::list_new(vec![int(3), int(1)]);
        assert_eq!(call("_heapq", "heapify", &[heap]), NONE);
        assert_eq!(as_int(call("_heapq", "heappop", &[heap])), 1);
        assert_eq!(as_int(call("_random", "getrandbits", &[int(0)])), 0);
        // `_sha3` is the SHA-3/SHAKE accelerator; its constructors dispatch to
        // hashlib's digest implementation.
        let sha3 = call("_sha3", "sha3_256", &[value::bytes_new(b"abc".to_vec())]);
        assert!(!exc::pending());
        let alias_hex = call("hashlib", "hexdigest", &[sha3]);
        let direct = call("hashlib", "sha3_256", &[value::bytes_new(b"abc".to_vec())]);
        let direct_hex = call("hashlib", "hexdigest", &[direct]);
        assert_eq!(value::as_str(alias_hex), value::as_str(direct_hex));
        assert_eq!(value::as_str(get("_sha3", "__name__")), Some("_sha3"));
        assert_eq!(value::as_str(get("_json", "__name__")), Some("_json"));
        // A missing member still raises AttributeError; the alias spelling is
        // only guaranteed for the module's own name.
        let _ = get("_json", "not_a_member");
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert!(message().contains("json"));
    }

    #[test]
    fn stdlib_import_fixes_resolve() {
        exc::init();
        // `sys.float_info` carries the binary64 limits with stable identity.
        let info = get("sys", "float_info");
        assert_eq!(get("sys", "float_info"), info);
        assert_eq!(as_int(namespace_value(info, "radix").unwrap()), 2);
        assert_eq!(as_int(namespace_value(info, "mant_dig").unwrap()), 53);
        assert_eq!(as_int(namespace_value(info, "min_exp").unwrap()), -1021);
        assert!(value::as_float(namespace_value(info, "max").unwrap()).is_some());
        assert_eq!(
            value::as_float(namespace_value(info, "epsilon").unwrap()),
            Some(f64::EPSILON)
        );

        // `os.path.expandvars`: defined, undefined, malformed and bytes forms.
        let path = std::env::var("PATH").unwrap_or_default();
        assert_eq!(
            value::as_str(call("os.path", "expandvars", &[string("$PATH")])),
            Some(path.as_str())
        );
        assert_eq!(
            value::as_str(call(
                "os.path",
                "expandvars",
                &[string("${HYDRO_NO_SUCH_VAR_XYZ}/x")]
            )),
            Some("${HYDRO_NO_SUCH_VAR_XYZ}/x")
        );
        assert_eq!(
            value::as_str(call("os.path", "expandvars", &[string("a$1b$")])),
            Some("a$1b$")
        );
        let bytes_expanded = call(
            "os.path",
            "expandvars",
            &[value::bytes_new(b"$PATH".to_vec())],
        );
        assert_eq!(
            value::as_bytes(bytes_expanded).map(|bytes| bytes.to_vec()),
            std::env::var_os("PATH").map(|value| {
                use std::os::unix::ffi::OsStrExt;
                value.as_bytes().to_vec()
            })
        );

        // `sys.stdlib_module_names`: the fixed set contains real modules.
        let names = get("sys", "stdlib_module_names");
        let name_set = value::as_set(names).expect("stdlib name set");
        assert!(name_set
            .iter()
            .any(|item| value::as_str(*item) == Some("json")));
        assert!(name_set
            .iter()
            .any(|item| value::as_str(*item) == Some("zipimport")));
        assert_eq!(name_set.len(), 297);

        // `pickle.bytes_types` is `(bytes, bytearray)`.
        let bytes_types = value::as_tuple(get("pickle", "bytes_types")).expect("tuple");
        assert_eq!(bytes_types.len(), 2);
        assert_eq!(value::class_display_name(bytes_types[0]), Some("bytes"));
        assert_eq!(value::class_display_name(bytes_types[1]), Some("bytearray"));

        // `os.mkdir` honours the mode keyword slot and creates one level.
        let root = temp_root("mkdir");
        let first = root.join("one");
        assert_eq!(
            call(
                "os",
                "mkdir",
                &[string(first.to_str().expect("utf-8 path"))]
            ),
            NONE
        );
        assert!(first.is_dir());
        let second = root.join("two");
        assert_eq!(
            call_kw(
                "os",
                "mkdir",
                &[string(second.to_str().expect("utf-8 path"))],
                &[("mode", int(0o700))]
            ),
            NONE
        );
        assert!(second.is_dir());
        std::fs::remove_dir_all(&root).expect("remove scratch directory");

        // `hashlib.compare_digest` and the `_hashlib` accelerator agree.
        assert_eq!(
            call(
                "hashlib",
                "compare_digest",
                &[
                    value::bytes_new(b"ab".to_vec()),
                    value::bytes_new(b"ab".to_vec())
                ]
            ),
            TRUE
        );
        assert_eq!(
            call(
                "_hashlib",
                "compare_digest",
                &[
                    value::bytes_new(b"ab".to_vec()),
                    value::bytes_new(b"ac".to_vec())
                ]
            ),
            FALSE
        );
        assert!(stdlib::function("_signal", "sigwait").is_some());

        // `runpy._get_module_details` diagnoses a missing module truthfully.
        assert_eq!(
            call(
                "runpy",
                "_get_module_details",
                &[string("hydro_no_such_module_xyz")]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);
        exc::clear();

        // `pickle._Pickler` is the subclassable base class; `pickle.Pickler`
        // derives from it (CPython's pure-Python `_Pickler` is likewise the
        // base of the accelerated reader/writer hierarchy).
        assert_ne!(get("pickle", "_Pickler"), get("pickle", "Pickler"));
        assert!(value::is_subclass_of(
            get("pickle", "Pickler"),
            get("pickle", "_Pickler")
        ));

        // `fnmatch._translate` returns (fragments, star_indices).
        let translated = call(
            "fnmatch",
            "_translate",
            &[string("a*b"), string("[^/]*"), string("[^/]")],
        );
        let pair = value::as_tuple(translated).expect("pair");
        let fragments: Vec<String> = value::as_list(pair[0])
            .expect("fragments")
            .iter()
            .map(|item| value::as_str(*item).expect("str").to_string())
            .collect();
        assert_eq!(fragments, vec!["a", "[^/]*", "b"]);
        assert_eq!(
            value::as_list(pair[1])
                .expect("indices")
                .iter()
                .map(|item| as_int(*item))
                .collect::<Vec<_>>(),
            vec![1]
        );

        // `importlib._bootstrap_external._classify_pyc`: valid header, flags,
        // bad magic and truncation.
        let magic = crate::modules::importlib_util::MAGIC_NUMBER_BYTES;
        let mut valid = magic.to_vec();
        valid.extend_from_slice(&3u32.to_le_bytes());
        valid.extend_from_slice(&[0; 8]);
        assert_eq!(
            as_int(call(
                "importlib.machinery",
                "_classify_pyc",
                &[
                    value::bytes_new(valid.clone()),
                    string("mod"),
                    value::dict_new(Vec::new())
                ]
            )),
            3
        );
        let mut bad_flags = valid.clone();
        bad_flags[4] = 4;
        assert_eq!(
            call(
                "importlib.machinery",
                "_classify_pyc",
                &[
                    value::bytes_new(bad_flags),
                    string("mod"),
                    value::dict_new(Vec::new())
                ]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);
        exc::clear();
        assert_eq!(
            call(
                "importlib.machinery",
                "_classify_pyc",
                &[
                    value::bytes_new(magic.to_vec()),
                    string("mod"),
                    value::dict_new(Vec::new())
                ]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::EOF_ERROR as i64);
        exc::clear();
        assert_eq!(
            call(
                "importlib.machinery",
                "_classify_pyc",
                &[
                    value::bytes_new(vec![0, 0, 0, 0]),
                    string("mod"),
                    value::dict_new(Vec::new())
                ]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn native_compression_pyexpat_sqlite_are_wired() {
        exc::init();
        // BZ2 roundtrip through the constructor and native method entries.
        let compressor = dispatch("bz2", "BZ2Compressor", &[int(9)]);
        assert!(!exc::pending(), "BZ2Compressor constructor raised");
        let first = dispatch(
            "_bz2",
            "_bz2_compress",
            &[compressor, value::bytes_new(b"hello ".to_vec())],
        );
        let second = dispatch(
            "_bz2",
            "_bz2_compress",
            &[compressor, value::bytes_new(b"world".to_vec())],
        );
        let tail = dispatch("_bz2", "_bz2_flush", &[compressor]);
        assert!(!exc::pending(), "BZ2 compression raised");
        let mut payload = value::as_bytes(first).expect("bytes").to_vec();
        payload.extend_from_slice(value::as_bytes(second).expect("bytes"));
        payload.extend_from_slice(value::as_bytes(tail).expect("bytes"));
        let decompressor = dispatch("bz2", "BZ2Decompressor", &[]);
        let restored = dispatch(
            "_bz2",
            "_bz2_decompress",
            &[decompressor, value::bytes_new(payload)],
        );
        assert!(!exc::pending(), "BZ2 decompression raised");
        assert_eq!(
            value::as_bytes(restored).map(|b| b.to_vec()),
            Some(b"hello world".to_vec())
        );

        // LZMA roundtrip uses the same entry shape.
        let compressor = dispatch("lzma", "LZMACompressor", &[]);
        assert!(!exc::pending(), "LZMACompressor raised");
        let body = dispatch(
            "_lzma",
            "_lzma_compress",
            &[compressor, value::bytes_new(b"payload".to_vec())],
        );
        let tail = dispatch("_lzma", "_lzma_flush", &[compressor]);
        let mut compressed = value::as_bytes(body).expect("bytes").to_vec();
        compressed.extend_from_slice(value::as_bytes(tail).expect("bytes"));
        let decompressor = dispatch("lzma", "LZMADecompressor", &[]);
        let restored = dispatch(
            "_lzma",
            "_lzma_decompress",
            &[decompressor, value::bytes_new(compressed)],
        );
        assert!(!exc::pending(), "LZMA decompression raised");
        assert_eq!(
            value::as_bytes(restored).map(|b| b.to_vec()),
            Some(b"payload".to_vec())
        );

        // The class hooks return cached class values, not constructors.
        assert!(value::as_class(get("_lzma", "LZMAError")).is_some());
        assert_eq!(get("_lzma", "LZMAError"), get("lzma", "LZMAError"));
        assert_eq!(get("sqlite3", "Connection"), get("_sqlite3", "Connection"));

        // Expat parses a simple document without error.
        let parser = dispatch("pyexpat", "ParserCreate", &[]);
        assert!(!exc::pending(), "ParserCreate raised");
        // `Parse()` returns the integer 1 on success.
        assert_eq!(
            dispatch(
                "pyexpat",
                "_pyexpat_parse",
                &[parser, string("<root>text</root>")]
            ),
            int(1)
        );
        assert!(!exc::pending(), "expat parse raised");

        // sqlite3 :memory: wiring: execute a select and fetch the row.
        let connection = dispatch("sqlite3", "connect", &[string(":memory:")]);
        assert!(!exc::pending(), "sqlite3 connect raised");
        let cursor = dispatch(
            "sqlite3",
            "sqlite3.Connection.execute",
            &[connection, string("select 41 + 1")],
        );
        assert!(!exc::pending(), "execute raised");
        let row = dispatch("sqlite3", "sqlite3.Cursor.fetchone", &[cursor]);
        let items = value::as_tuple(row).expect("row tuple");
        assert_eq!(as_int(items[0]), 42);
        dispatch("sqlite3", "sqlite3.Connection.close", &[connection]);
    }

    #[test]
    fn readline_curses_codecs_natives_are_wired() {
        exc::init();
        // readline: availability plus process-global history behaviour.
        assert!(readline::available());
        assert_eq!(dispatch("readline", "clear_history", &[]), NONE);
        assert_eq!(
            dispatch("readline", "add_history", &[string("entry")]),
            NONE
        );
        assert_eq!(
            as_int(dispatch("readline", "get_current_history_length", &[])),
            1
        );
        assert_eq!(dispatch("readline", "clear_history", &[]), NONE);

        // curses: the class hook and dynamic constant table resolve without a
        // terminal (KEY_* is a plain table).
        assert_eq!(get("_curses", "window"), get("_curses", "window"));
        assert!(value::as_class(get("_curses", "window")).is_some());
        assert!(value::as_class(get("_curses", "error")).is_some());
        assert_eq!(as_int(get("_curses", "KEY_UP")), 259);
        assert!(curses_native::available());

        // GBK roundtrip through the multibyte codec accelerator.
        let codec = dispatch("_codecs_cn", "getcodec", &[string("gbk")]);
        assert!(!exc::pending(), "getcodec(gbk) raised");
        let encoded = dispatch(
            "_multibytecodec",
            "MultibyteCodec.encode",
            &[codec, string("中文"), string("strict")],
        );
        assert!(!exc::pending(), "gbk encode raised");
        // The multibyte API returns `(data, consumed)` pairs.
        let encoded_pair = value::as_tuple(encoded).expect("encode pair");
        assert_eq!(
            value::as_bytes(encoded_pair[0]).map(|bytes| bytes.to_vec()),
            Some(b"\xd6\xd0\xce\xc4".to_vec())
        );
        let decoded = dispatch(
            "_multibytecodec",
            "MultibyteCodec.decode",
            &[codec, encoded_pair[0], string("strict")],
        );
        assert!(!exc::pending(), "gbk decode raised");
        let decoded_pair = value::as_tuple(decoded).expect("decode pair");
        assert_eq!(value::as_str(decoded_pair[0]), Some("中文"));

        // Class identity is cached and shared by repeated reads.
        let codec_class = get("_multibytecodec", "MultibyteCodec");
        assert!(value::as_class(codec_class).is_some());
        assert_eq!(get("_multibytecodec", "MultibyteCodec"), codec_class);
        assert!(value::as_class(get("_multibytecodec", "MultibyteIncrementalEncoder")).is_some());
    }

    #[test]
    fn zstd_sha3_natives_are_wired() {
        exc::init();
        // Zstd roundtrip through the constructor and native method entries.
        let compressor = dispatch("_zstd", "ZstdCompressor", &[]);
        assert!(!exc::pending(), "ZstdCompressor raised");
        let body = dispatch(
            "_zstd",
            "_zstd_compress",
            &[compressor, value::bytes_new(b"zstd payload".to_vec())],
        );
        assert!(!exc::pending(), "zstd compress raised");
        let tail = dispatch("_zstd", "_zstd_flush", &[compressor]);
        let mut compressed = value::as_bytes(body).expect("bytes").to_vec();
        compressed.extend_from_slice(value::as_bytes(tail).expect("bytes"));
        let decompressor = dispatch("_zstd", "ZstdDecompressor", &[]);
        let restored = dispatch(
            "_zstd",
            "_zstd_decompress",
            &[decompressor, value::bytes_new(compressed)],
        );
        assert!(!exc::pending(), "zstd decompress raised");
        assert_eq!(
            value::as_bytes(restored).map(|bytes| bytes.to_vec()),
            Some(b"zstd payload".to_vec())
        );
        // Class/constant hooks and digest arity.
        assert!(value::as_class(get("_zstd", "ZstdError")).is_some());
        let digest = dispatch(
            "hashlib",
            "new",
            &[string("sha3_256"), value::bytes_new(b"abc".to_vec())],
        );
        assert!(!exc::pending(), "sha3_256 construction raised");
        let hex = hashlib::call("hashlib.hexdigest", &[digest]);
        assert_eq!(
            value::as_str(hex),
            Some("3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532")
        );
        // `digest(length)` / `hexdigest(length)` accept the optional XOF
        // length (fixed-size hashes still reject it, like CPython).
        let shake = dispatch(
            "hashlib",
            "new",
            &[string("shake_128"), value::bytes_new(b"abc".to_vec())],
        );
        assert!(!exc::pending(), "shake_128 construction raised");
        let truncated = hashlib::call("hashlib.digest", &[shake, int(8)]);
        assert!(!exc::pending(), "shake digest(length) raised");
        assert_eq!(
            value::as_bytes(truncated).map(|bytes| bytes.to_vec()),
            Some(vec![0x58, 0x81, 0x09, 0x2d, 0xd8, 0x18, 0xbf, 0x5c])
        );
        let truncated_hex = hashlib::call("hashlib.hexdigest", &[shake, int(8)]);
        assert_eq!(value::as_str(truncated_hex), Some("5881092dd818bf5c"));
    }

    #[test]
    fn dbm_native_roundtrip_uses_a_temp_file() {
        exc::init();
        let root = temp_root("dbm");
        let path = root.join("test.db");
        let path_string = string(path.to_str().expect("utf-8 path"));
        let database = dispatch("_gdbm", "open", &[path_string, string("c")]);
        assert!(!exc::pending(), "gdbm open raised");
        assert_eq!(
            dispatch(
                "_gdbm",
                "_gdbm_setitem",
                &[
                    database,
                    value::bytes_new(b"key".to_vec()),
                    value::bytes_new(b"value".to_vec())
                ]
            ),
            NONE
        );
        let read = dispatch(
            "_gdbm",
            "_gdbm_getitem",
            &[database, value::bytes_new(b"key".to_vec())],
        );
        assert!(!exc::pending(), "gdbm get raised");
        assert_eq!(
            value::as_bytes(read).map(|bytes| bytes.to_vec()),
            Some(b"value".to_vec())
        );
        assert_eq!(dispatch("_gdbm", "_gdbm_close", &[database]), NONE);
        assert!(!exc::pending(), "gdbm close raised");
        // The class hook resolves `_gdbm.error` without a spec entry.
        assert!(value::as_class(get("_gdbm", "error")).is_some());
        std::fs::remove_dir_all(&root).expect("remove scratch directory");
    }

    #[test]
    fn import_fixups_surface() {
        exc::init();
        // `sys.stdlib_module_names`: the fixed CPython 3.14.9 set.
        let names = get("sys", "stdlib_module_names");
        let name_set = value::as_set(names).expect("stdlib name set");
        assert_eq!(name_set.len(), 297);
        assert!(name_set
            .iter()
            .any(|item| value::as_str(*item) == Some("json")));
        assert!(name_set
            .iter()
            .any(|item| value::as_str(*item) == Some("zipimport")));

        // `pickle.bytes_types` is `(bytes, bytearray)`.
        let bytes_types = value::as_tuple(get("pickle", "bytes_types")).expect("tuple");
        assert_eq!(bytes_types.len(), 2);
        assert_eq!(value::class_display_name(bytes_types[0]), Some("bytes"));
        assert_eq!(value::class_display_name(bytes_types[1]), Some("bytearray"));

        // `os.mkdir` creates one level and honours the mode keyword.
        let root = temp_root("mkdir");
        let first = root.join("one");
        assert_eq!(
            call(
                "os",
                "mkdir",
                &[string(first.to_str().expect("utf-8 path"))]
            ),
            NONE
        );
        assert!(first.is_dir());
        let second = root.join("two");
        assert_eq!(
            call_kw(
                "os",
                "mkdir",
                &[string(second.to_str().expect("utf-8 path"))],
                &[("mode", int(0o700))]
            ),
            NONE
        );
        assert!(second.is_dir());
        std::fs::remove_dir_all(&root).expect("remove scratch directory");

        // `hashlib.compare_digest` and the `_hashlib` accelerator.
        assert_eq!(
            call(
                "hashlib",
                "compare_digest",
                &[
                    value::bytes_new(b"ab".to_vec()),
                    value::bytes_new(b"ab".to_vec())
                ]
            ),
            TRUE
        );
        assert_eq!(
            call(
                "_hashlib",
                "compare_digest",
                &[
                    value::bytes_new(b"ab".to_vec()),
                    value::bytes_new(b"ac".to_vec())
                ]
            ),
            FALSE
        );
        assert!(stdlib::function("_signal", "sigwait").is_some());

        // `runpy._get_module_details` diagnoses a missing module truthfully.
        assert_eq!(
            call(
                "runpy",
                "_get_module_details",
                &[string("hydro_no_such_module_xyz")]
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn hashlib_surface_routes_through_module_dispatch() {
        exc::init();
        let input = value::bytes_new(b"abc".to_vec());

        // Constructor + instance methods (dotted native names are what the
        // class tables store for the HASH/HMAC methods).
        let digest = dispatch("hashlib", "sha256", &[input]);
        assert!(!exc::pending());
        let hex = hashlib::call("hashlib.hexdigest", &[digest]);
        assert_eq!(
            value::as_str(hex),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        let copied = hashlib::call("hashlib.copy", &[digest]);
        assert!(!exc::pending());
        hashlib::call("hashlib.update", &[copied, value::bytes_new(b"d".to_vec())]);
        let copied_hex = hashlib::call("hashlib.hexdigest", &[copied]);
        assert_eq!(
            value::as_str(copied_hex),
            Some("88d4266fd4e6338d13b845fcf289579d209c897823b9217da3e161936f031589")
        );

        // Accelerator spellings share the implementation.
        let alias_digest = dispatch("_sha2", "sha256", &[input]);
        let alias_hex = hashlib::call("hashlib.hexdigest", &[alias_digest]);
        assert_eq!(value::as_str(alias_hex), value::as_str(hex));

        // Constants come from `constant_named`, including classes and sets.
        assert!(value::as_set(constant_value("hashlib", "algorithms_guaranteed")).is_some());
        assert!(value::as_class(constant_value("hashlib", "HASH")).is_some());
        assert_eq!(
            value::as_str(constant_value("_uuid", "NAMESPACE_DNS")),
            Some("6ba7b810-9dad-11d1-80b4-00c04fd430c8")
        );

        // Keyword dispatch reaches the same `pbkdf2_hmac` binder.
        let positional = dispatch(
            "hashlib",
            "pbkdf2_hmac",
            &[
                string("sha256"),
                value::bytes_new(b"pw".to_vec()),
                value::bytes_new(b"salt".to_vec()),
                int(1),
            ],
        );
        let keyword = dispatch_kw(
            "hashlib",
            "pbkdf2_hmac",
            &[],
            vec![
                ("hash_name".to_string(), string("sha256")),
                ("password".to_string(), value::bytes_new(b"pw".to_vec())),
                ("salt".to_string(), value::bytes_new(b"salt".to_vec())),
                ("iterations".to_string(), int(1)),
            ],
        );
        assert!(!exc::pending());
        assert_eq!(value::as_bytes(keyword), value::as_bytes(positional));
    }
}
