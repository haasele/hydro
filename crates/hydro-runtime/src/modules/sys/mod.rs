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

/// Positional `module.function(...)` dispatch, routed to the central `sys`
/// implementation in the registry parent.
fn call_module(_module: &str, function: &str, args: &[i64]) -> i64 {
    crate::modules::sys_call(function, args)
}

/// Constants and runtime-computed attributes of `sys`.
///
/// Mirrors the `sys` arms of `runtime_extra_constant` and `constant_value`:
/// only these names resolve here, every other name falls through to the shared
/// dispatcher.
fn constant(name: &str) -> Option<i64> {
    match name {
        "float_repr_style" => Some(value::str_alloc("short".to_string())),
        "float_info" => Some(crate::modules::sys_float_info()),
        "thread_info" => Some(thread_info()),
        "stdlib_module_names" => Some(crate::modules::sys_stdlib_module_names()),
        // `sys.path_hooks`: the mutable list `pkgutil` iterates when it scans
        // `sys.path`. Hydro installs no path hooks, so the cached list is
        // permanently empty (and identity-stable, like `sys.path`).
        "path_hooks" => Some(crate::modules::sys_path_hooks()),
        "argv" => Some(crate::modules::argv_list()),
        // Runtime module registry (identity-stable for repeated reads).
        "path" => Some(crate::modules::sys_path()),
        "path_importer_cache" => Some(crate::modules::sys_path_importer_cache()),
        "modules" => Some(crate::modules::sys_modules()),
        "builtin_module_names" => Some(crate::modules::builtin_module_names()),
        // `prefix` follows the active virtual environment; `base_prefix` and
        // `exec_prefix` describe the installation itself (they coincide here,
        // as they do in an unmodified CPython installation).
        "prefix" => Some(value::str_alloc(crate::modules::installation_prefix())),
        "base_prefix" => Some(value::str_alloc(crate::modules::base_prefix())),
        "exec_prefix" => Some(value::str_alloc(crate::modules::base_prefix())),
        "executable" | "_base_executable" => Some(value::str_alloc(
            std::env::current_exe()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )),
        "__excepthook__" => Some(value::native_function_new("sys", "excepthook", 3)),
        // The original display hook, saved so a program can restore it after
        // replacing `sys.displayhook`. This runtime never rebinds the
        // attribute itself, so both spellings run the same implementation.
        "__displayhook__" => Some(value::native_function_new("sys", "displayhook", 1)),
        "ps1" => Some(value::str_from_bytes(b">>> ")),
        "ps2" => Some(value::str_from_bytes(b"... ")),
        "platform" => Some(value::str_from_bytes(crate::modules::platform().as_bytes())),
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
        "version_info" => Some(value::tuple_new(vec![
            crate::modules::encode_int(i64::from(PYTHON_VERSION.0)),
            crate::modules::encode_int(i64::from(PYTHON_VERSION.1)),
            crate::modules::encode_int(i64::from(PYTHON_VERSION.2)),
            value::str_from_bytes(b"final"),
            crate::modules::encode_int(0),
        ])),
        "hexversion" => Some(crate::modules::encode_int(crate::modules::python_hexversion())),
        "implementation" => Some(crate::modules::sys_implementation()),
        "hydro_version" => Some(value::str_from_bytes(env!("CARGO_PKG_VERSION").as_bytes())),
        "hydro_version_info" => Some(value::tuple_new(vec![
            crate::modules::encode_int(0),
            crate::modules::encode_int(1),
            crate::modules::encode_int(0),
            value::str_from_bytes(b"dev"),
            crate::modules::encode_int(0),
        ])),
        // `i64::MAX` does not fit into the 61-bit tagged integer; the
        // documented value is `2^60 - 1` (`value::MAX_INT`).
        "maxsize" => Some(crate::modules::encode_int(value::MAX_INT)),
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
        "stdin" | "__stdin__" => Some(crate::modules::std_stream_constant(0)),
        "stdout" | "__stdout__" => Some(crate::modules::std_stream_constant(1)),
        "stderr" | "__stderr__" => Some(crate::modules::std_stream_constant(2)),
        // `sys.flags` and `sys.monitoring` are cached objects (their identity
        // is observable); `sys.meta_path` is the cached finder list.
        "flags" => Some(crate::modules::sys_flags()),
        "_jit" => Some(crate::modules::sys_jit()),
        "monitoring" => Some(crate::modules::sys_monitoring()),
        "meta_path" => Some(crate::modules::sys_meta_path()),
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
        _ => None,
    }
}

/// Entry points consumed by the shared dispatchers through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(call_module),
    constant: Some(constant),
    getattr: Some(getattr),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
