//! Frame introspection and runtime metadata for the `sys` module.
//!
//! `sys._getframe(depth)` returns a real frame object backed by the call
//! records the runtime pushes around every generated (and interpreted)
//! activation. `f_locals` reads the activation's registered GC slots while it
//! runs, so it reflects generated-code locals at safepoints; after the frame
//! returns, the object keeps the snapshot taken when the activation ended.
//!
//! No frame is invented: a depth beyond the live stack raises CPython's
//! `ValueError: call stack is not deep enough`, and a depth argument that is
//! not an integer raises its `TypeError`/`OverflowError`.
//!
//! `sys.thread_info` is computed from the C library this binary links
//! against; see [`thread_info`].
//!
//! `sys.intern(string)` keeps a per-run canonical object per distinct text, so
//! repeated interning of equal `str` values returns one object. The table
//! lives in the runtime globals store (a reserved pseudo-module), which roots
//! its entries and clears them with the rest of a program run's state.

use std::sync::{LazyLock, Mutex};

use super::ModuleDef;
use super::*;
use hydro_ir::{PYTHON_VERSION, PYTHON_VERSION_STRING};
use num_bigint::BigInt;

use crate::core::exc;
use crate::core::globals;
use crate::core::value;
use crate::exc::{OVERFLOW_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::value::NONE;

/// `sys._getframe(depth=0)`.
pub(crate) fn getframe(args: &[i64]) -> i64 {
    let depth = match args.first().copied() {
        Some(value) => match frame_depth(value) {
            Ok(depth) => depth,
            Err(raised) => return raised,
        },
        None => 0,
    };
    if depth < 0 {
        return exc::raise_with_message(VALUE_ERROR, "call stack is not deep enough");
    }
    exc::getframe(depth as usize)
}

/// `sys._getframemodulename(depth=0)`.
///
/// Returns the module key of the requested frame (the same key a frame's
/// `f_globals` maps), or `None` when the stack is shallower than `depth`,
/// exactly like CPython's C implementation.
pub(crate) fn getframemodulename(args: &[i64]) -> i64 {
    let depth = match args.first().copied() {
        Some(value) => match frame_depth(value) {
            Ok(depth) => depth,
            Err(raised) => return raised,
        },
        None => 0,
    };
    if depth < 0 {
        return exc::raise_with_message(VALUE_ERROR, "call stack is not deep enough");
    }
    match exc::frame_module_at(depth as usize) {
        Some(module) => value::str_alloc(module),
        None => value::NONE,
    }
}

/// Reserved pseudo-module that owns the intern table.
///
/// The leading NUL keeps its entries out of [`globals::module_names`], so no
/// Python module can see or collide with them. Storing the table in the
/// globals store roots every interned object and drops the table with the rest
/// of a program run's state.
const INTERN_MODULE: &str = "\0hydro.intern";

/// Serialises the lookup-or-create sequence. The globals store has no atomic
/// get-or-insert, and two threads interning the same text must observe one
/// canonical object, so the whole sequence takes this lock.
static INTERN_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// `sys.intern(string)`: the canonical object for `string`'s text.
///
/// CPython interns the argument in place and returns it; equal `str` values
/// interned later resolve to that same object. A `str` subclass instance is
/// rejected like CPython's `PyUnicode_CheckExact` check
/// (`can't intern <type>`), while any other type reports the Argument Clinic
/// message naming the actual type.
pub(crate) fn intern(args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "sys.intern() takes exactly one argument ({} given)",
                args.len()
            ),
        );
    }
    let argument = args[0];
    let Some(text) = value::as_str(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "intern() argument must be str, not {}",
                value::type_name_of(argument)
            ),
        );
    };
    if value::as_instance(argument).is_some() {
        // `as_str` unwraps scalar subclass payloads; CPython's exact-type
        // check rejects the subclass before interning the payload.
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("can't intern {}", value::type_name_of(argument)),
        );
    }
    // Copy before allocating: the borrow points into another heap object.
    let text = text.to_string();
    let _guard = INTERN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(interned) = globals::try_get(INTERN_MODULE, &text) {
        return interned;
    }
    // A string interned for the first time is its own canonical object, as in
    // CPython's `PyUnicode_InternInPlace`: `sys.intern(s) is s` holds for a
    // fresh value. The globals store roots the argument for later lookups.
    globals::set(INTERN_MODULE, &text, argument);
    argument
}

/// `sys.thread_info`: the native thread implementation, its lock strategy and
/// the thread library's own version string.
///
/// CPython builds this three-field struct sequence from the C library it was
/// compiled against (`Python/thread.c: PyThread_GetInfo`): the implementation
/// name (`"pthread"` on POSIX, `"nt"` on Windows), the lock primitive
/// (`"mutex+cond"` for pthreads, `None` elsewhere) and, on glibc, the
/// `confstr(_CS_GNU_LIBPTHREAD_VERSION)` text (`"NPTL 2.39"`). Hydro reports
/// the same values for the C library it links against instead of inventing a
/// build-time constant; when the platform has no `confstr` name, `version` is
/// `None` exactly as in CPython.
///
/// The object is cached so repeated reads share identity, like CPython's
/// once-per-interpreter `sys.thread_info`.
pub(crate) fn thread_info() -> i64 {
    const KEY: &str = "sys.thread_info";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let (name, lock) = thread_implementation();
    let info = value::namespace_new(vec![
        ("name".to_string(), value::str_alloc(name.to_string())),
        (
            "lock".to_string(),
            match lock {
                Some(lock) => value::str_alloc(lock.to_string()),
                None => NONE,
            },
        ),
        ("version".to_string(), thread_library_version()),
    ]);
    globals::registry_set(KEY, info);
    info
}

/// The thread implementation and lock primitive, as `PyThread_GetInfo`
/// selects them at compile time.
#[cfg(windows)]
fn thread_implementation() -> (&'static str, Option<&'static str>) {
    ("nt", None)
}

#[cfg(all(unix, not(target_os = "emscripten")))]
fn thread_implementation() -> (&'static str, Option<&'static str>) {
    // CPython's `HAVE_PTHREAD_STUBS` path only exists for Emscripten/WASI
    // builds; every other POSIX target uses real pthreads with a
    // mutex + condition-variable lock.
    ("pthread", Some("mutex+cond"))
}

#[cfg(target_os = "emscripten")]
fn thread_implementation() -> (&'static str, Option<&'static str>) {
    // The wasm build has no pthread runtime, so CPython reports the stub
    // implementation and no lock primitive.
    ("pthread-stubs", None)
}

#[cfg(not(any(unix, windows, target_os = "emscripten")))]
fn thread_implementation() -> (&'static str, Option<&'static str>) {
    ("", None)
}

/// `confstr(_CS_GNU_LIBPTHREAD_VERSION)`: the C thread library's version.
///
/// Only glibc provides the name; every other target reports `None` rather
/// than a fabricated version.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn thread_library_version() -> i64 {
    let mut buffer = [0u8; 256];
    // SAFETY: `confstr` writes at most `buffer.len()` bytes and returns the
    // length including the NUL terminator when it fits.
    let len = unsafe {
        libc::confstr(
            libc::_CS_GNU_LIBPTHREAD_VERSION,
            buffer.as_mut_ptr().cast::<libc::c_char>(),
            buffer.len(),
        )
    };
    if len > 1 && len < buffer.len() {
        value::str_from_bytes(&buffer[..len - 1])
    } else {
        NONE
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn thread_library_version() -> i64 {
    NONE
}

/// `inspect.currentframe()`: the innermost running Hydro activation.
pub(crate) fn current_frame() -> i64 {
    exc::current_frame()
}

/// Validates the optional `depth` argument of the frame APIs.
///
/// CPython converts the value to a C `int`: an integer that does not fit is an
/// `OverflowError`, any other type a `TypeError` naming its type. Negative
/// depths are accepted here and rejected by the callers as CPython does.
fn frame_depth(depth: i64) -> Result<i64, i64> {
    if let Some(depth) = value::as_integer(depth) {
        return Ok(depth);
    }
    if value::to_bigint(depth).is_some() {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C int",
        ));
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(depth)
        ),
    ))
}

/// Positional `module.function(...)` dispatch for the `sys` surface.
fn call_module(_module: &str, function: &str, args: &[i64]) -> i64 {
    sys_call(function, args)
}

/// The interpreter path `sys.executable`/`sys._base_executable` report.
///
/// A harness that drives Hydro as a drop-in CPython may need both attributes to
/// name a wrapper that accepts CPython's command-line flags instead of the
/// current process image. `HYDRO_PYTHON_EXECUTABLE` supplies that path; when it
/// is unset or empty the real executable is reported exactly as before.
fn executable_path() -> String {
    match std::env::var_os("HYDRO_PYTHON_EXECUTABLE") {
        Some(path) if !path.is_empty() => path.to_string_lossy().into_owned(),
        _ => std::env::current_exe()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

/// Constants and runtime-computed attributes of `sys`.
///
/// Mirrors the `sys` arms of `runtime_extra_constant` and `constant_value`:
/// only these names resolve here, every other name falls through to the shared
/// dispatcher.
fn constant(name: &str) -> Option<i64> {
    match name {
        "float_repr_style" => Some(value::str_alloc("short".to_string())),
        "float_info" => Some(sys_float_info()),
        "thread_info" => Some(thread_info()),
        "stdlib_module_names" => Some(sys_stdlib_module_names()),
        // `sys.path_hooks`: the mutable list `pkgutil` iterates when it scans
        // `sys.path`. Hydro installs no path hooks, so the cached list is
        // permanently empty (and identity-stable, like `sys.path`).
        "path_hooks" => Some(sys_path_hooks()),
        "argv" => Some(argv_list()),
        // `sys.warnoptions`: warning filters from `PYTHONWARNINGS`, as a
        // stable list so callers that inspect or restore it share identity.
        "warnoptions" => Some(sys_warnoptions()),
        // Runtime module registry (identity-stable for repeated reads).
        "path" => Some(crate::modules::sys_path()),
        "path_importer_cache" => Some(crate::modules::sys_path_importer_cache()),
        "modules" => Some(crate::modules::sys_modules()),
        "builtin_module_names" => Some(builtin_module_names()),
        // `prefix` follows the active virtual environment; `base_prefix` and
        // `exec_prefix` describe the installation itself (they coincide here,
        // as they do in an unmodified CPython installation).
        "prefix" => Some(value::str_alloc(crate::modules::installation_prefix())),
        "base_prefix" => Some(value::str_alloc(crate::modules::base_prefix())),
        "base_exec_prefix" => Some(value::str_alloc(crate::modules::base_prefix())),
        "exec_prefix" => Some(value::str_alloc(crate::modules::base_prefix())),
        // Linux installs platform libraries in `lib`; this is the value the
        // pinned CPython build reports on the verified target.
        "platlibdir" => Some(value::str_alloc("lib".to_string())),
        "executable" | "_base_executable" => Some(value::str_alloc(executable_path())),
        "__excepthook__" => Some(value::native_function_new("sys", "excepthook", 3)),
        // The original display hook, saved so a program can restore it after
        // replacing `sys.displayhook`. This runtime never rebinds the
        // attribute itself, so both spellings run the same implementation.
        "__displayhook__" => Some(value::native_function_new("sys", "displayhook", 1)),
        "ps1" => Some(value::str_from_bytes(b">>> ")),
        "ps2" => Some(value::str_from_bytes(b"... ")),
        "platform" => Some(value::str_from_bytes(platform().as_bytes())),
        // Target endianness, as CPython reports it (the compiler and runtime
        // always share one target).
        "byteorder" => Some(value::str_from_bytes(if cfg!(target_endian = "little") {
            b"little"
        } else {
            b"big"
        })),
        "version" => Some(value::str_alloc(format!(
            "{PYTHON_VERSION_STRING} (Hydro {})",
            env!("CARGO_PKG_VERSION")
        ))),
        "version_info" => Some(structseq_new(
            &VERSION_INFO_LAYOUT,
            vec![
                crate::modules::encode_int(i64::from(PYTHON_VERSION.0)),
                crate::modules::encode_int(i64::from(PYTHON_VERSION.1)),
                crate::modules::encode_int(i64::from(PYTHON_VERSION.2)),
                value::str_from_bytes(b"final"),
                crate::modules::encode_int(0),
            ],
        )),
        "hexversion" => Some(crate::modules::encode_int(python_hexversion())),
        // CPython 3.14's `PYTHON_API_VERSION`.
        "api_version" => Some(crate::modules::encode_int(1013)),
        // The directory that holds the standard library Hydro resolves; the
        // development checkout and an installed tree both report their
        // `stdlib/py` root so tooling can locate `os.py`/`json/`.
        "_stdlib_dir" => Some(match crate::modules::bundled_stdlib_root() {
            Some(root) => value::str_alloc(root.to_string_lossy().into_owned()),
            None => NONE,
        }),
        "implementation" => Some(crate::modules::sys_implementation()),
        "hydro_version" => Some(value::str_from_bytes(env!("CARGO_PKG_VERSION").as_bytes())),
        "hydro_version_info" => Some(structseq_new(
            &HYDRO_VERSION_INFO_LAYOUT,
            vec![
                crate::modules::encode_int(0),
                crate::modules::encode_int(1),
                crate::modules::encode_int(0),
                value::str_from_bytes(b"dev"),
                crate::modules::encode_int(0),
            ],
        )),
        // `sys._git`: the build's source-control tag tuple
        // `(implementation, branch, revision)` that `platform` reads.
        "_git" => Some(value::tuple_new(vec![
            value::str_from_bytes(b"Hydro"),
            value::str_from_bytes(b""),
            value::str_from_bytes(b""),
        ])),
        // CPython on a 64-bit build: `PY_SSIZE_T_MAX`, i.e. `2^63 - 1`. It
        // does not fit the tagged integer, so it is promoted to a `BigInt`.
        "maxsize" => Some(crate::core::ops::int_result(i64::MAX)),
        // `sys.maxunicode`: the maximum Unicode code point in a strict UTF-8
        // build, `0x10FFFF`.
        "maxunicode" => Some(crate::modules::encode_int(0x10FFFF)),
        // Last uncaught exception (`sys.last_exc`/`last_type`/`last_value`/
        // `last_traceback`). CPython sets these only while an interactive
        // interpreter reports an exception; Hydro compiles and runs whole
        // programs, so no value outlives an uncaught exception and the names
        // are `None` instead of a fabricated exception. `dis` reads
        // `last_exc` behind `hasattr` and follows the same "no last
        // traceback" path it takes in CPython script mode.
        "last_exc" | "last_type" | "last_value" | "last_traceback" => Some(NONE),
        // Stable native streams over the standard descriptors; `__std*__` are
        // the original streams, which this runtime never rebinds, so both
        // spellings resolve alike. The values are cached because CPython's
        // `sys.stdout`/`sys.stderr` are stable objects (`contextlib` compares
        // the restored stream with the original).
        "stdin" | "__stdin__" => Some(std_stream_constant(0)),
        "stdout" | "__stdout__" => Some(std_stream_constant(1)),
        "stderr" | "__stderr__" => Some(std_stream_constant(2)),
        // `sys.flags` and `sys.monitoring` are cached objects (their identity
        // is observable); `sys.meta_path` is the cached finder list.
        "flags" => Some(sys_flags()),
        "_jit" => Some(sys_jit()),
        "monitoring" => Some(sys_monitoring()),
        "meta_path" => Some(sys_meta_path()),
        // `sys.hash_info`: CPython's stable hash parameters.
        "hash_info" => Some(value::namespace_new(vec![
            ("width".to_string(), crate::modules::encode_int(64)),
            (
                "modulus".to_string(),
                value::bigint_new(BigInt::from(2_305_843_009_213_693_951u64)),
            ),
            ("inf".to_string(), crate::modules::encode_int(314_159)),
            ("nan".to_string(), crate::modules::encode_int(0)),
            ("imag".to_string(), crate::modules::encode_int(1_000_003)),
            (
                "algorithm".to_string(),
                value::str_alloc("siphash13".to_string()),
            ),
            ("hash_bits".to_string(), crate::modules::encode_int(64)),
            ("seed_bits".to_string(), crate::modules::encode_int(128)),
            ("cutoff".to_string(), crate::modules::encode_int(0)),
            ("digest_size".to_string(), crate::modules::encode_int(8)),
        ])),
        _ => None,
    }
}

/// Runtime-only attributes `sys` exposes without a static spec entry.
fn getattr(name: &str) -> Option<i64> {
    match name {
        "dont_write_bytecode" => Some(value::FALSE),
        "pycache_prefix" => Some(NONE),
        // `sys._current_frames` is declared in `SUPPLEMENTAL_FUNCTIONS` (it
        // postdates the static table); reading the attribute must produce the
        // same builtin function the call path resolves.
        "_current_frames" => Some(value::native_function_new("sys", "_current_frames", 0)),
        "exception" => Some(value::native_function_new("sys", "exception", 0)),
        "thread_info" => Some(thread_info()),
        // `sys.int_info`: the bigint implementation parameters of this build.
        "int_info" => Some(value::namespace_new(vec![
            (
                "bits_per_digit".to_string(),
                crate::modules::encode_int(30),
            ),
            ("sizeof_digit".to_string(), crate::modules::encode_int(4)),
            (
                "default_max_str_digits".to_string(),
                crate::modules::encode_int(4300),
            ),
            (
                "str_digits_check_threshold".to_string(),
                crate::modules::encode_int(640),
            ),
        ])),
        _ => None,
    }
}

/// `sys.get_asyncgen_hooks()`: the installed async-generator lifecycle hooks.
fn sys_get_asyncgen_hooks() -> i64 {
    let firstiter = globals::registry_get("sys.asyncgen_hooks.firstiter").unwrap_or(NONE);
    let finalizer = globals::registry_get("sys.asyncgen_hooks.finalizer").unwrap_or(NONE);
    structseq_new(&ASYNCGEN_HOOKS_LAYOUT, vec![firstiter, finalizer])
}

/// `sys.set_asyncgen_hooks(firstiter=None, finalizer=None)`: installs the
/// async-generator lifecycle hooks. Omitted hooks keep their prior value;
/// an explicit `None` clears a hook. Both arguments are validated before
/// either hook changes, matching CPython's all-or-nothing update.
fn sys_set_asyncgen_hooks(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut firstiter: Option<i64> = args.first().copied();
    let mut finalizer: Option<i64> = args.get(1).copied();
    for (name, item) in keywords {
        match name.as_str() {
            "firstiter" => {
                if firstiter.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "set_asyncgen_hooks() got multiple values for argument 'firstiter'",
                    );
                }
                firstiter = Some(*item);
            }
            "finalizer" => {
                if finalizer.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "set_asyncgen_hooks() got multiple values for argument 'finalizer'",
                    );
                }
                finalizer = Some(*item);
            }
            other => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "set_asyncgen_hooks() got an unexpected keyword argument '{other}'"
                    ),
                );
            }
        }
    }
    for (name, item) in [("firstiter", firstiter), ("finalizer", finalizer)] {
        if let Some(item) = item {
            if item != NONE && crate::builtins::callable(item) != TRUE {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "{name} must be callable or None, not '{}'",
                        value::type_name(item)
                    ),
                );
            }
        }
    }
    if let Some(item) = firstiter {
        globals::registry_set("sys.asyncgen_hooks.firstiter", item);
    }
    if let Some(item) = finalizer {
        globals::registry_set("sys.asyncgen_hooks.finalizer", item);
    }
    NONE
}

/// Keyword-aware `sys` dispatch; only `set_asyncgen_hooks` currently carries
/// dynamic keyword arguments.
fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "set_asyncgen_hooks" => sys_set_asyncgen_hooks(args, keywords),
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!("sys.{function}() does not accept keyword arguments"),
        ),
    }
}

/// Struct-sequence layout for `sys.get_asyncgen_hooks()`.
static ASYNCGEN_HOOKS_LAYOUT: StructSeqLayout = StructSeqLayout {
    name: "sys.asyncgen_hooks",
    module: "sys",
    type_name: "asyncgen_hooks",
    sequence: &["firstiter", "finalizer"],
    unnamed: 0,
    extras: &[],
};

/// Entry points consumed by the shared dispatchers through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    call_kw: Some(call_kw),
    constant: Some(constant),
    getattr: Some(getattr),
    function_spec: Some(function_spec),
    ..ModuleDef::EMPTY
};

mod specs;
use specs::function_spec;

#[cfg(test)]
mod tests;

// ---- Sys runtime surface (moved from modules/mod.rs) ----
/// Packed version number (`0xMMmmppF0`), the value of `sys.hexversion`.
pub(crate) const fn python_hexversion() -> i64 {
    ((PYTHON_VERSION.0 << 24) | (PYTHON_VERSION.1 << 16) | (PYTHON_VERSION.2 << 8) | 0xF0) as i64
}

/// `sys.builtin_module_names`: the native module names, in table order.
fn builtin_module_names() -> i64 {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    // Root each name until the tuple owns it: allocating the next name may
    // trigger a collection.
    let mut roots = Vec::new();
    for spec in stdlib::MODULES {
        if !seen.insert(spec.name) {
            continue;
        }
        let name = value::str_alloc(spec.name.to_string());
        roots.push(crate::heap::root_values(&[name]));
        names.push(name);
    }
    let names = value::tuple_new(names);
    for start in roots.into_iter().rev() {
        crate::heap::release_roots(start);
    }
    names
}

// Constants

/// `sys.stdlib_module_names`: every module name CPython 3.14.9 reports.
///
/// Generated from the oracle interpreter's `sys.stdlib_module_names`; the
/// set is a fixed property of the target version, so it is embedded rather
/// than discovered at runtime.
const STDLIB_MODULE_NAMES: &[&str] = &[
    "__future__",
    "_abc",
    "_aix_support",
    "_android_support",
    "_apple_support",
    "_ast",
    "_ast_unparse",
    "_asyncio",
    "_bisect",
    "_blake2",
    "_bz2",
    "_codecs",
    "_codecs_cn",
    "_codecs_hk",
    "_codecs_iso2022",
    "_codecs_jp",
    "_codecs_kr",
    "_codecs_tw",
    "_collections",
    "_collections_abc",
    "_colorize",
    "_compat_pickle",
    "_contextvars",
    "_csv",
    "_ctypes",
    "_curses",
    "_curses_panel",
    "_datetime",
    "_dbm",
    "_decimal",
    "_elementtree",
    "_frozen_importlib",
    "_frozen_importlib_external",
    "_functools",
    "_gdbm",
    "_hashlib",
    "_heapq",
    "_hmac",
    "_imp",
    "_interpchannels",
    "_interpqueues",
    "_interpreters",
    "_io",
    "_ios_support",
    "_json",
    "_locale",
    "_lsprof",
    "_lzma",
    "_markupbase",
    "_md5",
    "_multibytecodec",
    "_multiprocessing",
    "_opcode",
    "_opcode_metadata",
    "_operator",
    "_osx_support",
    "_overlapped",
    "_pickle",
    "_posixshmem",
    "_posixsubprocess",
    "_py_abc",
    "_py_warnings",
    "_pydatetime",
    "_pydecimal",
    "_pyio",
    "_pylong",
    "_pyrepl",
    "_queue",
    "_random",
    "_remote_debugging",
    "_scproxy",
    "_sha1",
    "_sha2",
    "_sha3",
    "_signal",
    "_sitebuiltins",
    "_socket",
    "_sqlite3",
    "_sre",
    "_ssl",
    "_stat",
    "_statistics",
    "_string",
    "_strptime",
    "_struct",
    "_suggestions",
    "_symtable",
    "_sysconfig",
    "_thread",
    "_threading_local",
    "_tkinter",
    "_tokenize",
    "_tracemalloc",
    "_types",
    "_typing",
    "_uuid",
    "_warnings",
    "_weakref",
    "_weakrefset",
    "_winapi",
    "_wmi",
    "_zoneinfo",
    "_zstd",
    "abc",
    "annotationlib",
    "antigravity",
    "argparse",
    "array",
    "ast",
    "asyncio",
    "atexit",
    "base64",
    "bdb",
    "binascii",
    "bisect",
    "builtins",
    "bz2",
    "cProfile",
    "calendar",
    "cmath",
    "cmd",
    "code",
    "codecs",
    "codeop",
    "collections",
    "colorsys",
    "compileall",
    "compression",
    "concurrent",
    "configparser",
    "contextlib",
    "contextvars",
    "copy",
    "copyreg",
    "csv",
    "ctypes",
    "curses",
    "dataclasses",
    "datetime",
    "dbm",
    "decimal",
    "difflib",
    "dis",
    "doctest",
    "email",
    "encodings",
    "ensurepip",
    "enum",
    "errno",
    "faulthandler",
    "fcntl",
    "filecmp",
    "fileinput",
    "fnmatch",
    "fractions",
    "ftplib",
    "functools",
    "gc",
    "genericpath",
    "getopt",
    "getpass",
    "gettext",
    "glob",
    "graphlib",
    "grp",
    "gzip",
    "hashlib",
    "heapq",
    "hmac",
    "html",
    "http",
    "idlelib",
    "imaplib",
    "importlib",
    "inspect",
    "io",
    "ipaddress",
    "itertools",
    "json",
    "keyword",
    "linecache",
    "locale",
    "logging",
    "lzma",
    "mailbox",
    "marshal",
    "math",
    "mimetypes",
    "mmap",
    "modulefinder",
    "msvcrt",
    "multiprocessing",
    "netrc",
    "nt",
    "ntpath",
    "nturl2path",
    "numbers",
    "opcode",
    "operator",
    "optparse",
    "os",
    "pathlib",
    "pdb",
    "pickle",
    "pickletools",
    "pkgutil",
    "platform",
    "plistlib",
    "poplib",
    "posix",
    "posixpath",
    "pprint",
    "profile",
    "pstats",
    "pty",
    "pwd",
    "py_compile",
    "pyclbr",
    "pydoc",
    "pydoc_data",
    "pyexpat",
    "queue",
    "quopri",
    "random",
    "re",
    "readline",
    "reprlib",
    "resource",
    "rlcompleter",
    "runpy",
    "sched",
    "secrets",
    "select",
    "selectors",
    "shelve",
    "shlex",
    "shutil",
    "signal",
    "site",
    "smtplib",
    "socket",
    "socketserver",
    "sqlite3",
    "sre_compile",
    "sre_constants",
    "sre_parse",
    "ssl",
    "stat",
    "statistics",
    "string",
    "stringprep",
    "struct",
    "subprocess",
    "symtable",
    "sys",
    "sysconfig",
    "syslog",
    "tabnanny",
    "tarfile",
    "tempfile",
    "termios",
    "textwrap",
    "this",
    "threading",
    "time",
    "timeit",
    "tkinter",
    "token",
    "tokenize",
    "tomllib",
    "trace",
    "traceback",
    "tracemalloc",
    "tty",
    "turtle",
    "turtledemo",
    "types",
    "typing",
    "unicodedata",
    "unittest",
    "urllib",
    "uuid",
    "venv",
    "warnings",
    "wave",
    "weakref",
    "webbrowser",
    "winreg",
    "winsound",
    "wsgiref",
    "xml",
    "xmlrpc",
    "zipapp",
    "zipfile",
    "zipimport",
    "zlib",
    "zoneinfo",
];

/// Cached `sys.stdlib_module_names` set.
fn sys_stdlib_module_names() -> i64 {
    const KEY: &str = "sys.stdlib_module_names";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let mark = heap::root_values(&[]);
    let mut items: Vec<i64> = Vec::with_capacity(STDLIB_MODULE_NAMES.len());
    for name in STDLIB_MODULE_NAMES {
        let item = value::str_alloc((*name).to_string());
        // The vector lives in Rust memory the collector does not scan.
        heap::push_scoped_root(item);
        items.push(item);
    }
    let set = value::set_new(items);
    let set_roots = heap::root_values(&[set]);
    globals::registry_set(KEY, set);
    heap::release_roots(set_roots);
    heap::release_roots(mark);
    set
}

/// Cached `sys.float_info` namespace.
///
/// The values are the C `<float.h>` limits of an IEEE-754 binary64 `double`,
/// which is what CPython reports on every platform Hydro targets.
fn sys_float_info() -> i64 {
    const KEY: &str = "sys.float_info";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let info = value::namespace_new(vec![
        ("max".to_string(), value::float_new(f64::MAX)),
        ("max_exp".to_string(), encode_int(1024)),
        ("max_10_exp".to_string(), encode_int(308)),
        ("min".to_string(), value::float_new(f64::MIN_POSITIVE)),
        ("min_exp".to_string(), encode_int(-1021)),
        ("min_10_exp".to_string(), encode_int(-307)),
        ("dig".to_string(), encode_int(15)),
        ("mant_dig".to_string(), encode_int(53)),
        ("epsilon".to_string(), value::float_new(f64::EPSILON)),
        ("radix".to_string(), encode_int(2)),
        ("rounds".to_string(), encode_int(1)),
    ]);
    globals::registry_set(KEY, info);
    info
}

/// Cached `sys.path_hooks` list. Hydro has no filesystem path-hook entries,
/// so the list stays empty; callers that append observe a real list.
fn sys_path_hooks() -> i64 {
    const KEY: &str = "sys.path_hooks";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let hooks = value::list_new(Vec::new());
    globals::registry_set(KEY, hooks);
    hooks
}

/// `sys.warnoptions`: the warning filter strings requested through
/// `PYTHONWARNINGS`, split on commas. The cached list keeps CPython's stable
/// identity and is an ordinary, mutable `list`.
fn sys_warnoptions() -> i64 {
    const KEY: &str = "sys.warnoptions";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let options = value::list_new(Vec::new());
    if let Ok(configured) = std::env::var("PYTHONWARNINGS") {
        for option in configured.split(',') {
            if option.is_empty() {
                continue;
            }
            let item = value::str_alloc(option.to_string());
            container::list_append(options, item);
        }
    }
    globals::registry_set(KEY, options);
    options
}

/// Shared `sys.stdin`/`stdout`/`stderr` value.
///
/// CPython's standard streams are stable objects: repeated reads return the
/// same stream, which `contextlib.redirect_stdout` relies on when it compares
/// the restored target with the original one.
fn std_stream_constant(fd: i64) -> i64 {
    let key = match fd {
        0 => "sys.stdin.stream",
        1 => "sys.stdout.stream",
        _ => "sys.stderr.stream",
    };
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let stream = value::std_stream_new(fd as i32);
    globals::registry_set(key, stream);
    stream
}

/// Cached, identity-stable `sys.argv`; each string is appended through the
/// list so a collection during a later allocation cannot free an earlier
/// entry. Like CPython's `sys.argv`, assignments to elements are observable.
fn argv_list() -> i64 {
    if let Some(cached) = globals::registry_get("sys.argv") {
        return cached;
    }
    let values = crate::argv();
    let list = value::list_new(Vec::with_capacity(values.len()));
    globals::registry_set("sys.argv", list);
    for argument in values {
        let item = value::str_alloc(argument);
        container::list_append(list, item);
    }
    list
}

fn platform() -> &'static str {
    if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "unknown"
    }
}

// sys

/// `sys.getsizeof(obj[, default])`: a shallow size estimate in bytes for the
/// runtime representation. The exact numbers are Hydro's, not CPython's.
fn sys_getsizeof(args: &[i64]) -> i64 {
    let Some(object) = args.first().copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "getsizeof() missing required argument: 'object'",
        );
    };
    let size = match value::type_name(object) {
        "str" => value::as_str(object).map_or(49, |text| 49 + text.len() as i64),
        "bytes" => value::as_bytes(object).map_or(33, |bytes| 33 + bytes.len() as i64),
        "bytearray" => value::as_bytearray(object).map_or(56, |bytes| 56 + bytes.len() as i64),
        "list" => value::as_list(object).map_or(56, |items| 56 + 8 * items.len() as i64),
        "tuple" => value::as_tuple(object).map_or(40, |items| 40 + 8 * items.len() as i64),
        "dict" => value::as_dict(object).map_or(64, |items| 64 + 16 * items.len() as i64),
        "set" => value::as_set(object).map_or(216, |items| 216 + 8 * items.len() as i64),
        "NoneType" => 16,
        "bool" => 28,
        "int" | "BigInt" => 32,
        "float" => 24,
        "complex" => 32,
        "function" | "builtin_function_or_method" => 128,
        "module" => 48,
        _ => args.get(1).copied().unwrap_or_else(|| {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "cannot determine size of object of type '{}'",
                    value::type_name(object)
                ),
            )
        }),
    };
    value::encode_int(size).unwrap_or_else(|| {
        exc::raise_with_message(TYPE_ERROR, "object size does not fit in an integer")
    })
}

/// `sys.getrefcount(obj)`: the number of references to `obj`.
///
/// Hydro does not reference-count objects. The collector is a tracing
/// mark-and-sweep GC, so no per-object ownership count exists and none can be
/// observed from the runtime's Rust frames; inventing one would be a lie about
/// memory management this runtime does not perform.
///
/// The emulation reports `2`: the value's stored reference plus the reference
/// held by the call's argument slot. That is CPython's value for a singly
/// referenced object (a local or attribute read), which is the case every
/// documented consumer compares against. A trace-GC runtime cannot tell a
/// stored reference from a temporary expression (CPython reports 1) or count
/// the other references a program holds, so the answer is deliberately the
/// single-stored-reference count rather than a fabricated ownership total.
///
/// CPython's consumers only compare the result against small thresholds:
/// pandas' chained-assignment guards test `sys.getrefcount(self) <=
/// REF_COUNT` / `REF_COUNT_IDX` / `REF_COUNT_METHOD` (2 / 2 / 1 on Python
/// 3.14). Reporting 2 keeps the two-reference checks true and the
/// one-reference method check false, exactly the decisions a plain CPython
/// 3.14 local/method receiver produces.
///
/// Singletons and interned scalars report an immortality-marker count in
/// CPython; this emulation stays at the single-reference value instead of
/// fabricating reference ownership.
fn sys_getrefcount(args: &[i64]) -> i64 {
    if args.len() != 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "sys.getrefcount() takes exactly one argument ({} given)",
                args.len()
            ),
        );
    }
    encode_int(2)
}

fn sys_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "exit" => sys_exit(args),
        "exc_info" => exc::exc_info(),
        // `sys.exception()` (3.11+): the exception instance whose handler is
        // active, or `None` outside `except`. CPython derives it from the same
        // per-thread exception state that backs `exc_info`, so reuse that
        // triple instead of duplicating the handler stack.
        "exception" => match value::as_tuple(exc::exc_info()).and_then(|triple| triple.get(1)) {
            Some(&handled) => handled,
            None => NONE,
        },
        "excepthook" => sys_excepthook(args),
        // `sys.settrace`/`sys.setprofile` install per-thread callbacks. The
        // runtime dispatches the call/line/return events its activation and
        // line boundaries can observe, and the getters below report exactly
        // the installed callback (`None` after a clear).
        "settrace" => crate::core::trace::settrace(args.first().copied().unwrap_or(NONE)),
        "setprofile" => crate::core::trace::setprofile(args.first().copied().unwrap_or(NONE)),
        // `gettrace`/`getprofile` return the callback the installers put in
        // place for this thread; `doctest` saves and restores this value
        // around each example.
        "gettrace" => crate::core::trace::gettrace(),
        "getprofile" => crate::core::trace::getprofile(),
        // Per-thread coroutine origin tracking (`cr_origin`).
        "get_coroutine_origin_tracking_depth" => crate::core::trace::coroutine_origin_depth(),
        "set_coroutine_origin_tracking_depth" => {
            crate::core::trace::set_coroutine_origin_depth(args.first().copied().unwrap_or(NONE))
        }
        "get_asyncgen_hooks" => sys_get_asyncgen_hooks(),
        "set_asyncgen_hooks" => sys_set_asyncgen_hooks(args, &[]),
        "is_finalizing" => encode_int(0),
        "getrecursionlimit" => sys_getrecursionlimit(),
        "getsizeof" => sys_getsizeof(args),
        "getrefcount" => sys_getrefcount(args),
        "setrecursionlimit" => sys_setrecursionlimit(args),
        "_getframemodulename" => getframemodulename(args),
        "_getframe" => getframe(args),
        "intern" => intern(args),
        // `sys._current_frames()`: the frame chain this thread can observe.
        "_current_frames" => exc::current_frames(),
        "getdefaultencoding" | "getfilesystemencoding" => value::str_from_bytes(b"utf-8"),
        "getfilesystemencodeerrors" => value::str_from_bytes(b"surrogateescape"),
        // Hydro's int↔str conversions are unbounded, which CPython spells as
        // `0`; a program that installs a limit reads back the value it set.
        "get_int_max_str_digits" => encode_int(INT_MAX_STR_DIGITS.load(Ordering::Acquire)),
        "set_int_max_str_digits" => sys_set_int_max_str_digits(args),
        // No remote-debug protocol is compiled into this runtime, so no
        // `-X remote_debug` configuration can be active.
        "is_remote_debug_enabled" => FALSE,
        // Hydro's runtime is single-threaded with no free-threading build, so
        // the GIL is always present.
        "_is_gil_enabled" => TRUE,
        "unraisablehook" => sys_unraisablehook(args),
        // `sys._jit.is_enabled()`/`.is_available()`/`.is_active()`: this build
        // has no runtime bytecode JIT to toggle, so every probe reports
        // `False` (the Cranelift backend compiles the whole program ahead of
        // time and cannot be switched at run time).
        "_jit.is_enabled" | "_jit.is_available" | "_jit.is_active" => FALSE,
        // `sys._clear_internal_caches()`: CPython clears its lookup caches.
        // Hydro keeps no such per-interpreter caches, so the call is a
        // documented no-op.
        "_clear_internal_caches" => NONE,
        "audit" => sys_audit(args),
        "addaudithook" => sys_addaudithook(args),
        "_monitoring_register_callback" => sys_monitoring_register_callback(args),
        "_monitoring_use_tool_id" => sys_monitoring_use_tool_id(args),
        "_monitoring_free_tool_id" => sys_monitoring_tool_id_clear(args, true),
        "_monitoring_clear_tool_id" => sys_monitoring_tool_id_clear(args, false),
        "_monitoring_get_tool" => sys_monitoring_get_tool(args),
        "_monitoring_set_events" => sys_monitoring_set_events(args),
        "_monitoring_get_events" => sys_monitoring_get_events(args),
        "_monitoring_set_local_events" => sys_monitoring_set_local_events(args),
        "_monitoring_get_local_events" => sys_monitoring_get_local_events(args),
        "_monitoring_restart_events" => {
            // No instrumentation exists to restart; the call is a documented
            // no-op rather than a fabricated event stream.
            NONE
        }
        "getswitchinterval" => value::float_new(0.005),
        "setswitchinterval" => NONE,
        "displayhook" => sys_displayhook(args),
        "call_tracing" => sys_call_tracing(args),
        "remote_exec" => sys_remote_exec(args),
        _ => missing_attribute("sys", function),
    }
}

/// `sys.displayhook(value)`: CPython's interactive display hook.
///
/// `None` prints nothing. Any other value clears `builtins._`, writes
/// `repr(value)` plus a newline to the current `sys.stdout` and then binds
/// `builtins._ = value`, so a failing `__repr__` cannot leave a recursive
/// value behind. The write goes through the `write` method of the `sys.stdout`
/// value, which therefore honours a program's rebinding of `sys.stdout`.
fn sys_displayhook(args: &[i64]) -> i64 {
    let Some(&item) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "displayhook() missing required argument: 'value'",
        );
    };
    if item == NONE {
        return NONE;
    }
    globals::set_attribute_override("builtins", "_", NONE);
    let text = crate::builtins::to_repr(item);
    if exc::pending() {
        return text;
    }
    let stdout = module_get_by_name("sys", "stdout");
    let roots = heap::root_values(&[stdout, text]);
    let mut argv = [text];
    let result = crate::core::methods::call(
        stdout,
        b"write".as_ptr(),
        "write".len(),
        1,
        argv.as_mut_ptr(),
    );
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    let newline = value::str_alloc("\n".to_string());
    let stdout = module_get_by_name("sys", "stdout");
    let roots = heap::root_values(&[stdout, newline]);
    let mut argv = [newline];
    let result = crate::core::methods::call(
        stdout,
        b"write".as_ptr(),
        "write".len(),
        1,
        argv.as_mut_ptr(),
    );
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    globals::set_attribute_override("builtins", "_", item);
    NONE
}

/// `sys.call_tracing(func, args)`: calls `func(*args)`.
///
/// CPython temporarily re-enables tracing around the call. Hydro's tracing
/// callbacks stay installed while the call runs, so the callee's activation
/// reports the same call/line/return events a directly nested call does; no
/// extra toggle is observable from the callee. `func` must be callable and
/// `args` a tuple.
fn sys_call_tracing(args: &[i64]) -> i64 {
    let function = args.first().copied().unwrap_or(NONE);
    let function_args = args.get(1).copied().unwrap_or(NONE);
    if crate::builtins::callable(function) != TRUE {
        return exc::raise_with_message(TYPE_ERROR, "call_tracing() argument 1 must be callable");
    }
    let Some(items) = value::as_tuple(function_args) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "call_tracing() argument 2 must be a tuple, not '{}'",
                value::type_name(function_args)
            ),
        );
    };
    // Copy the arguments out of the tuple and root both the callable and the
    // copy: the call may trigger a collection.
    let items: Vec<i64> = items.to_vec();
    let mut roots = Vec::with_capacity(items.len() + 1);
    roots.push(function);
    roots.extend_from_slice(&items);
    let roots = heap::root_values(&roots);
    let result = crate::builtins::call(function, items.len(), items.as_ptr());
    heap::release_roots(roots);
    result
}

/// `sys.remote_exec(pid, script)`: PEP 768 remote debugging.
///
/// CPython's implementation injects `script` into another process through the
/// remote debugging protocol that the target interpreter's `_PyRemoteDebuggerSupport`
/// entry point exposes. Hydro has no attach/injection protocol and no runtime
/// Python compiler, so no real operation can run the script in `pid`; the call
/// reports that exact limitation instead of pretending to succeed.
fn sys_remote_exec(args: &[i64]) -> i64 {
    let Some(pid) = args
        .first()
        .and_then(|argument| value::as_integer(*argument))
    else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "remote_exec() argument 1 must be an integer, not '{}'",
                value::type_name(args.first().copied().unwrap_or(NONE))
            ),
        );
    };
    let Some(script) = args.get(1).and_then(|argument| value::as_str(*argument)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "remote_exec() argument 2 must be str, not '{}'",
                value::type_name(args.get(1).copied().unwrap_or(NONE))
            ),
        );
    };
    let _ = script;
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        &format!(
            "sys.remote_exec() is not implemented: Hydro has no remote debugging \
             attach protocol (CPython's PEP 768 _PyRemoteDebuggerSupport) and no \
             runtime compiler, so the script cannot be injected into pid {pid}"
        ),
    )
}

/// Registry key holding the process-wide audit hook tuple.
const AUDIT_HOOKS_KEY: &str = "sys.audit.hooks";

/// Serialises `sys.addaudithook` publication. The stored hook tuple is
/// immutable, so readers only need the registry lock; this mutex keeps two
/// concurrent registrations from losing one hook.
static AUDIT_LOCK: Mutex<()> = Mutex::new(());

/// Snapshot of the registered audit hooks, in registration order.
fn audit_hooks() -> Vec<i64> {
    globals::registry_get(AUDIT_HOOKS_KEY)
        .and_then(value::as_tuple)
        .map(|hooks| hooks.to_vec())
        .unwrap_or_default()
}

/// `sys.addaudithook(hook)`: appends a callable to the process-wide hook list.
fn sys_addaudithook(args: &[i64]) -> i64 {
    let hook = args.first().copied().unwrap_or(NONE);
    let _guard = AUDIT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut hooks = audit_hooks();
    hooks.push(hook);
    let roots = crate::heap::root_values(&hooks);
    let stored = value::tuple_new(hooks);
    globals::registry_set(AUDIT_HOOKS_KEY, stored);
    crate::heap::release_roots(roots);
    NONE
}

/// `sys.audit(event, *args)`: calls every hook with `(event, args_tuple)`.
/// A hook exception propagates to the caller, like CPython.
fn sys_audit(args: &[i64]) -> i64 {
    let event = args.first().copied().unwrap_or(NONE);
    if value::as_str(event).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "audit() argument 1 must be str, not {}",
                value::type_name(event)
            ),
        );
    }
    let hooks = audit_hooks();
    if hooks.is_empty() {
        return NONE;
    }
    let arguments = value::tuple_new(args[1..].to_vec());
    let roots = crate::heap::root_values(&[event, arguments]);
    for hook in hooks {
        let call_args = [event, arguments];
        let _ = crate::builtins::call(hook, 2, call_args.as_ptr());
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
    }
    crate::heap::release_roots(roots);
    NONE
}

/// Runs the process-wide audit hooks for a native runtime event.
///
/// The runtime raises audit events CPython emits from C (for example
/// ``sys.unraisablehook``) without going through a Python ``sys.audit``
/// attribute lookup. Keeping the event dispatch here means the hook list and
/// its error behaviour stay identical to [`sys_audit`].
pub(crate) fn audit_event(event: &str, args: &[i64]) -> i64 {
    let event_value = value::str_alloc(event.to_string());
    let mut arguments = Vec::with_capacity(args.len() + 1);
    arguments.push(event_value);
    arguments.extend_from_slice(args);
    let roots = crate::heap::root_values(&arguments);
    let result = sys_audit(&arguments);
    crate::heap::release_roots(roots);
    result
}

/// `sys.flags`: a cached namespace carrying every CPython 3.14 flag field.
///
/// Hydro has no interpreter command line, so every flag keeps its default;
/// `hash_randomization` and `gil` are `0` because string hashing is
/// deterministic and there is no GIL. `int_max_str_digits` is `0` because the
/// runtime's int conversions are unbounded.
fn sys_flags() -> i64 {
    if let Some(cached) = globals::registry_get("sys.flags") {
        return cached;
    }
    let pairs = vec![
        ("debug".to_string(), encode_int(0)),
        ("inspect".to_string(), encode_int(0)),
        ("interactive".to_string(), encode_int(0)),
        ("optimize".to_string(), encode_int(0)),
        ("dont_write_bytecode".to_string(), encode_int(0)),
        ("no_user_site".to_string(), encode_int(0)),
        ("no_site".to_string(), encode_int(0)),
        ("ignore_environment".to_string(), encode_int(0)),
        ("verbose".to_string(), encode_int(0)),
        ("bytes_warning".to_string(), encode_int(0)),
        ("quiet".to_string(), encode_int(0)),
        ("hash_randomization".to_string(), encode_int(0)),
        ("isolated".to_string(), encode_int(0)),
        ("dev_mode".to_string(), FALSE),
        ("utf8_mode".to_string(), encode_int(0)),
        ("warn_default_encoding".to_string(), encode_int(0)),
        ("safe_path".to_string(), FALSE),
        ("int_max_str_digits".to_string(), encode_int(0)),
        ("gil".to_string(), encode_int(0)),
        ("thread_inherit_context".to_string(), encode_int(0)),
        ("context_aware_warnings".to_string(), encode_int(0)),
        ("n_fields".to_string(), encode_int(21)),
        ("n_sequence_fields".to_string(), encode_int(18)),
        ("n_unnamed_fields".to_string(), encode_int(0)),
    ];
    let flags = value::namespace_new(pairs);
    globals::registry_set("sys.flags", flags);
    flags
}

/// `sys.monitoring`: the cached tool registry.
///
/// Hydro does not instrument bytecode, so no monitoring event is ever
/// delivered. The namespace still exposes the real constants (`events`,
/// `DISABLE`, `MISSING`, the tool ids) and a working callback/tool registry so
/// importers such as `bdb` can be constructed; this limitation is deliberate
/// and documented rather than simulated with fake events.
fn sys_monitoring() -> i64 {
    if let Some(cached) = globals::registry_get("sys.monitoring") {
        return cached;
    }
    let events = sys_monitoring_events();
    let disable = monitoring_sentinel("sys.monitoring.DISABLE");
    let missing = monitoring_sentinel("sys.monitoring.MISSING");
    let functions = [
        "_monitoring_register_callback",
        "_monitoring_use_tool_id",
        "_monitoring_free_tool_id",
        "_monitoring_clear_tool_id",
        "_monitoring_get_tool",
        "_monitoring_set_events",
        "_monitoring_get_events",
        "_monitoring_set_local_events",
        "_monitoring_get_local_events",
        "_monitoring_restart_events",
    ];
    let names = [
        "register_callback",
        "use_tool_id",
        "free_tool_id",
        "clear_tool_id",
        "get_tool",
        "set_events",
        "get_events",
        "set_local_events",
        "get_local_events",
        "restart_events",
    ];
    let arities = [3, 2, 1, 1, 1, 2, 1, 3, 2, 0];
    let mut function_values = Vec::with_capacity(functions.len());
    for (index, native) in functions.iter().enumerate() {
        function_values.push(value::native_function_new("sys", native, arities[index]));
    }
    let roots = crate::heap::root_values(&[events, disable, missing]);
    let function_roots = crate::heap::root_values(&function_values);
    let mut pairs = vec![
        ("events".to_string(), events),
        ("DISABLE".to_string(), disable),
        ("MISSING".to_string(), missing),
        ("DEBUGGER_ID".to_string(), encode_int(0)),
        ("COVERAGE_ID".to_string(), encode_int(1)),
        ("PROFILER_ID".to_string(), encode_int(2)),
        ("OPTIMIZER_ID".to_string(), encode_int(5)),
    ];
    for (name, function) in names.iter().zip(function_values.iter()) {
        pairs.push(((*name).to_string(), *function));
    }
    let monitoring = value::namespace_new(pairs);
    globals::registry_set("sys.monitoring", monitoring);
    crate::heap::release_roots(function_roots);
    crate::heap::release_roots(roots);
    monitoring
}

/// `sys.monitoring.events`: the event-bit namespace.
fn sys_monitoring_events() -> i64 {
    if let Some(cached) = globals::registry_get("sys.monitoring.events") {
        return cached;
    }
    let events = value::namespace_new(vec![
        ("NO_EVENTS".to_string(), encode_int(0)),
        ("PY_START".to_string(), encode_int(1)),
        ("PY_RESUME".to_string(), encode_int(2)),
        ("PY_RETURN".to_string(), encode_int(4)),
        ("PY_YIELD".to_string(), encode_int(8)),
        ("CALL".to_string(), encode_int(16)),
        ("LINE".to_string(), encode_int(32)),
        ("INSTRUCTION".to_string(), encode_int(64)),
        ("JUMP".to_string(), encode_int(128)),
        ("BRANCH_LEFT".to_string(), encode_int(256)),
        ("BRANCH_RIGHT".to_string(), encode_int(512)),
        ("STOP_ITERATION".to_string(), encode_int(1024)),
        ("RAISE".to_string(), encode_int(2048)),
        ("EXCEPTION_HANDLED".to_string(), encode_int(4096)),
        ("PY_UNWIND".to_string(), encode_int(8192)),
        ("PY_THROW".to_string(), encode_int(16384)),
        ("RERAISE".to_string(), encode_int(32768)),
        ("C_RETURN".to_string(), encode_int(65536)),
        ("C_RAISE".to_string(), encode_int(131072)),
        ("BRANCH".to_string(), encode_int(262144)),
    ]);
    globals::registry_set("sys.monitoring.events", events);
    events
}

/// A cached unique sentinel object for `sys.monitoring.DISABLE`/`MISSING`.
fn monitoring_sentinel(key: &str) -> i64 {
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let class = if let Some(class) = globals::registry_get("sys.monitoring.sentinel_class") {
        class
    } else {
        let class = value::class_new("_monitoring_sentinel".to_string(), NONE, Vec::new());
        globals::registry_set("sys.monitoring.sentinel_class", class);
        class
    };
    let sentinel = value::instance_new(class);
    globals::registry_set(key, sentinel);
    sentinel
}

/// Validates a `sys.monitoring` tool id (CPython's range is 0..=5).
fn monitoring_tool_id(argument: i64) -> Result<i64, i64> {
    let Some(id) = value::as_integer(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(argument)
            ),
        ));
    };
    if !(0..=5).contains(&id) {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            &format!("invalid tool {id} (must be between 0 and 5)"),
        ));
    }
    Ok(id)
}

fn monitoring_tool_key(id: i64) -> String {
    format!("sys.monitoring.tool.{id}")
}

/// `sys.monitoring.use_tool_id(tool_id, name)`.
fn sys_monitoring_use_tool_id(args: &[i64]) -> i64 {
    let id = match monitoring_tool_id(args[0]) {
        Ok(id) => id,
        Err(err) => return err,
    };
    if value::as_str(args[1]).is_none() {
        return exc::raise_with_message(VALUE_ERROR, "tool name must be a str");
    }
    let key = monitoring_tool_key(id);
    if let Some(name) = globals::registry_get(&key) {
        if name != NONE {
            return exc::raise_with_message(VALUE_ERROR, &format!("tool {id} is already in use"));
        }
    }
    globals::registry_set(&key, args[1]);
    NONE
}

/// `sys.monitoring.clear_tool_id(tool_id)` (keeps the name) and
/// `free_tool_id(tool_id)` (also releases the name).
///
/// The callback slots are reset to `None`; because the per-event keys are
/// process-wide registry entries they are overwritten rather than removed.
fn sys_monitoring_tool_id_clear(args: &[i64], free: bool) -> i64 {
    let id = match monitoring_tool_id(args[0]) {
        Ok(id) => id,
        Err(err) => return err,
    };
    for event in MONITORING_EVENTS {
        globals::registry_set(&format!("sys.monitoring.callback.{id}.{event}"), NONE);
    }
    if free {
        globals::registry_set(&monitoring_tool_key(id), NONE);
    }
    NONE
}

/// The single-event bits accepted by `register_callback`.
const MONITORING_EVENTS: [i64; 19] = [
    1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536, 131072,
    262144,
];

/// `sys.monitoring.get_tool(tool_id)`: the registered tool name or `None`.
fn sys_monitoring_get_tool(args: &[i64]) -> i64 {
    let id = match monitoring_tool_id(args[0]) {
        Ok(id) => id,
        Err(err) => return err,
    };
    globals::registry_get(&monitoring_tool_key(id)).unwrap_or(NONE)
}

/// `sys.monitoring.register_callback(tool_id, event, callback)`.
///
/// Returns the previous callback (or `None`) and stores `callback`; `None`
/// clears the slot. No event is ever delivered (see [`sys_monitoring`]).
fn sys_monitoring_register_callback(args: &[i64]) -> i64 {
    let id = match monitoring_tool_id(args[0]) {
        Ok(id) => id,
        Err(err) => return err,
    };
    let Some(event) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(args[1])
            ),
        );
    };
    if event.count_ones() != 1 || !MONITORING_EVENTS.contains(&event) {
        return exc::raise_with_message(
            VALUE_ERROR,
            "The callback can only be set for one event at a time",
        );
    }
    let key = format!("sys.monitoring.callback.{id}.{event}");
    let previous = globals::registry_get(&key).unwrap_or(NONE);
    globals::registry_set(&key, args[2]);
    previous
}

/// `sys.monitoring.set_events(tool_id, event_set)`: records the mask for
/// observation; no instrumentation is installed.
fn sys_monitoring_set_events(args: &[i64]) -> i64 {
    let id = match monitoring_tool_id(args[0]) {
        Ok(id) => id,
        Err(err) => return err,
    };
    let Some(mask) = value::as_integer(args[1]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(args[1])
            ),
        );
    };
    globals::registry_set(&format!("sys.monitoring.events.{id}"), encode_int(mask));
    NONE
}

/// `sys.monitoring.get_events(tool_id)`: the last stored mask, defaulting to 0.
fn sys_monitoring_get_events(args: &[i64]) -> i64 {
    let id = match monitoring_tool_id(args[0]) {
        Ok(id) => id,
        Err(err) => return err,
    };
    globals::registry_get(&format!("sys.monitoring.events.{id}")).unwrap_or_else(|| encode_int(0))
}

/// `sys.monitoring.set_local_events(tool_id, code, event_set)`: accepted and
/// stored by identity only; no instrumentation is installed.
fn sys_monitoring_set_local_events(args: &[i64]) -> i64 {
    if let Err(err) = monitoring_tool_id(args[0]) {
        return err;
    }
    let Some(mask) = value::as_integer(args[2]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(args[2])
            ),
        );
    };
    globals::registry_set(
        &format!("sys.monitoring.local_events.{}", args[1]),
        encode_int(mask),
    );
    NONE
}

/// `sys.monitoring.get_local_events(tool_id, code)`: 0, because local masks do
/// not drive any instrumentation here.
fn sys_monitoring_get_local_events(args: &[i64]) -> i64 {
    if let Err(err) = monitoring_tool_id(args[0]) {
        return err;
    }
    encode_int(0)
}

/// `sys.meta_path`: a cached list of the real finder classes Hydro implements.
///
/// The list is mutable (as in CPython) but the native importer never consults
/// it, so appending a finder does not change imports. Hydro's runtime importer
/// is native and exposes no `PathFinder` class, so the initial list holds the
/// two real finders it does implement.
fn sys_meta_path() -> i64 {
    if let Some(cached) = globals::registry_get("sys.meta_path") {
        return cached;
    }
    let builtin = importlib_machinery::constant("BuiltinImporter");
    let frozen = importlib_machinery::constant("FrozenImporter");
    // Do not consult a possibly pre-existing pending exception here: the two
    // class lookups succeed or leave their own failure pending. Only a real
    // missing finder class aborts construction.
    if value::as_class(builtin).is_none() || value::as_class(frozen).is_none() {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "sys.meta_path: importer classes are unavailable",
        );
    }
    let roots = crate::heap::root_values(&[builtin, frozen]);
    let meta_path = value::list_new(vec![builtin, frozen]);
    globals::registry_set("sys.meta_path", meta_path);
    crate::heap::release_roots(roots);
    meta_path
}

/// CPython's default recursion limit.
const DEFAULT_RECURSION_LIMIT: usize = 1000;

/// Process-wide recursion limit, read by `sys.getrecursionlimit` and written
/// by `sys.setrecursionlimit`. It is a real process-global setting (repeated
/// calls observe the stored value), matching CPython's model where every
/// thread shares one limit.
static RECURSION_LIMIT: AtomicUsize = AtomicUsize::new(DEFAULT_RECURSION_LIMIT);

/// The current process-wide recursion limit.
pub(crate) fn recursion_limit() -> usize {
    RECURSION_LIMIT.load(Ordering::Relaxed)
}

/// Encodes a `usize` limit as a Python integer (tagged when it fits, a bigint
/// otherwise).
fn recursion_limit_value(limit: usize) -> i64 {
    match i64::try_from(limit).ok().map(encode_int) {
        Some(value) => value,
        None => value::bigint_new(BigInt::from(limit)),
    }
}

fn sys_getrecursionlimit() -> i64 {
    recursion_limit_value(recursion_limit())
}

/// `sys.setrecursionlimit(limit)`: validates the new limit like CPython and
/// stores it for the process. The limit must be an integer greater than zero;
/// rejection messages report the Python call depth currently on this thread.
fn sys_setrecursionlimit(args: &[i64]) -> i64 {
    let limit = args.first().copied().unwrap_or(NONE);
    let depth = crate::fiber::recursion_depth();
    let Some(limit_value) = value::to_bigint(limit) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(limit)
            ),
        );
    };
    let Some(limit) = limit_value.to_usize() else {
        return exc::raise_with_message(
            RECURSION_ERROR,
            &format!(
                "cannot set the recursion limit to {limit_value} at the recursion depth {depth}: \
                 the limit is too low"
            ),
        );
    };
    // CPython rejects a limit at or below the depth of the frames that are
    // already live (`depth >= new_limit`); reporting the real depth is the
    // point of the message. `0` is always below any depth, including zero.
    if limit == 0 || depth >= limit {
        return exc::raise_with_message(
            RECURSION_ERROR,
            &format!(
                "cannot set the recursion limit to {limit} at the recursion depth {depth}: \
                 the limit is too low"
            ),
        );
    }
    RECURSION_LIMIT.store(limit, Ordering::Relaxed);
    NONE
}

/// Process-wide `sys.set_int_max_str_digits` value.
///
/// `0` means "no limit", which is CPython's spelling for a disabled limit and
/// the truthful default here: Hydro's int↔str conversions are unbounded.
static INT_MAX_STR_DIGITS: AtomicI64 = AtomicI64::new(0);

/// `sys.set_int_max_str_digits(maxdigits)`: validates and records the limit.
///
/// The accepted range is CPython's: `0` (no limit) or at least 640 decimal
/// digits. The limit is forwarded to the parser crate, which enforces it when
/// a decimal integer literal is tokenized; `get_int_max_str_digits` reports
/// the same value back, which keeps the save/restore sequences programs such
/// as `test.support` use consistent.
fn sys_set_int_max_str_digits(args: &[i64]) -> i64 {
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
    let Some(maxdigits) = number.to_i64() else {
        return exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int");
    };
    if maxdigits < 0 || (maxdigits != 0 && maxdigits < 640) {
        return exc::raise_with_message(VALUE_ERROR, "maxdigits must be 0 or larger than 640");
    }
    INT_MAX_STR_DIGITS.store(maxdigits, Ordering::Release);
    rustpython_parser::set_int_max_str_digits(maxdigits as usize);
    NONE
}

/// `sys._jit`: the JIT-control namespace.
///
/// CPython 3.14's `sys._jit` toggles the experimental bytecode JIT at runtime.
/// Hydro compiles the whole program ahead of time and has no runtime JIT to
/// toggle, so `is_enabled()` reports `False`. The namespace is cached, so
/// repeated reads share identity like CPython's singleton.
fn sys_jit() -> i64 {
    const KEY: &str = "sys._jit";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let is_enabled = value::native_function_new("sys", "_jit.is_enabled", 0);
    let is_available = value::native_function_new("sys", "_jit.is_available", 0);
    let is_active = value::native_function_new("sys", "_jit.is_active", 0);
    let roots = crate::heap::root_values(&[is_enabled, is_available, is_active]);
    let jit = value::namespace_new(vec![
        ("is_enabled".to_string(), is_enabled),
        ("is_available".to_string(), is_available),
        ("is_active".to_string(), is_active),
    ]);
    globals::registry_set(KEY, jit);
    crate::heap::release_roots(roots);
    jit
}

/// `sys.unraisablehook(unraisable)`: CPython's default unraisable-exception
/// report.
///
/// The argument is an `UnraisableHookArgs`-shaped value: a namespace or dict
/// carrying `exc_value`, `err_msg` and `object`. The report is written to
/// stderr as `Exception ignored in: <context>`, followed by the exception text
/// when one is attached — the shape CPython's hook produces.
fn sys_unraisablehook(args: &[i64]) -> i64 {
    let Some(&unraisable) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "unraisablehook() missing required argument: 'unraisable'",
        );
    };
    let field = |name: &str| unraisable_field(unraisable, name);
    let context = match value::as_str(field("err_msg")) {
        Some(message) if !message.is_empty() => message.to_string(),
        _ => value::repr(field("object")),
    };
    use std::io::Write as _;
    let stderr = std::io::stderr();
    let mut stderr = stderr.lock();
    let exception = field("exc_value");
    if field("object") == NONE && field("err_msg") != NONE {
        // A context line without a victim object is printed as it is, followed
        // by the traceback.
        let _ = writeln!(stderr, "{context}:");
        let text = exc::render_exception(exception)
            .unwrap_or_else(|| format!("{}\n", value::to_string(exception)));
        let _ = stderr.write_all(text.as_bytes());
        let _ = stderr.flush();
        return NONE;
    }
    let _ = writeln!(stderr, "Exception ignored in: {context}");
    if exception != NONE {
        let _ = writeln!(stderr, "{}", value::to_string(exception));
    }
    let _ = stderr.flush();
    NONE
}

/// Reads `name` from an `UnraisableHookArgs`-shaped namespace or dict.
fn unraisable_field(unraisable: i64, name: &str) -> i64 {
    if let Some(pairs) = value::as_namespace(unraisable) {
        return pairs
            .iter()
            .find(|(key, _)| key.as_str() == name)
            .map(|(_, item)| *item)
            .unwrap_or(NONE);
    }
    if let Some(pairs) = value::as_dict(unraisable) {
        if let Some((_, item)) = pairs
            .iter()
            .find(|(key, _)| value::as_str(*key) == Some(name))
        {
            return *item;
        }
    }
    NONE
}

/// `sys.excepthook(type, value, traceback)`: prints the exception's traceback
/// to stderr and returns `None`; `type=None` prints nothing.
fn sys_excepthook(args: &[i64]) -> i64 {
    let exc_type = args.first().copied().unwrap_or(NONE);
    let value = args.get(1).copied().unwrap_or(NONE);
    let traceback = args.get(2).copied().unwrap_or(NONE);
    exc::excepthook(exc_type, value, traceback)
}

/// `sys.exit(code=None)`: raises `SystemExit`, which `try/except
/// SystemExit` can catch. Uncaught, `None` exits 0, an integer exits with
/// that status and a string is reported on stderr with status 1.
fn sys_exit(args: &[i64]) -> i64 {
    let code = args.first().copied().unwrap_or(NONE);
    exc::raise_exit(code)
}
