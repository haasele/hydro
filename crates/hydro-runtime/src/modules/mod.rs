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
use std::collections::{HashSet, VecDeque};
use std::ffi::{CStr, CString, OsStr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hydro_ir::stdlib;
use hydro_ir::{PYTHON_ABI_TAG, PYTHON_VERSION, PYTHON_VERSION_STRING};
use num_bigint::{BigInt, Sign};
use num_traits::{One, Signed, ToPrimitive, Zero};

use crate::core::globals;
use crate::core::trace;

pub(crate) mod extension;
// Generated registry for directory-owned modules (`modules/*/module.toml`);
// see `registry.rs` and `build.rs`.
mod registry;
// Re-export the directory-owned module trees so intra-crate paths
// (`crate::modules::<name>::...`) resolve. The registry remains their only
// declaration site.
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
pub(crate) use io::{io_file_class, io_instantiate, io_open, parse_mode};
#[allow(unused_imports)]
pub(crate) use json::json_call;
#[allow(unused_imports)]
pub(crate) use math::floor_sqrt_int;
#[allow(unused_imports)]
pub(crate) use pathlib::pathlib_instantiate;
#[allow(unused_imports)]
pub(crate) use random::{random_method, random_method_kw};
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
    /// The module's entry points, resolved with the spec.
    definition: Option<&'static ModuleDef>,
}

/// Set-associativity of the resolved-native cache. Sixteen sets of four
/// entries keep hot module functions (asyncio's event loop helpers, operator
/// callbacks, ...) from evicting one another the way the old 8-entry FIFO
/// did, while a lookup only probes the four entries of one hashed set.
const NATIVE_CACHE_SETS: usize = 16;
const NATIVE_CACHE_WAYS: usize = 4;

/// Bounded set-associative cache of resolved native calls. Resolving a name
/// scans the central spec table; repeated `module.function(...)` call sites
/// instead pay a pointer/length probe plus a byte comparison and reuse the
/// interned names.
struct NativeCache {
    entries: [[Option<NativeCacheEntry>; NATIVE_CACHE_WAYS]; NATIVE_CACHE_SETS],
    next: [usize; NATIVE_CACHE_SETS],
    #[cfg(test)]
    hits: usize,
}

thread_local! {
    static NATIVE_CACHE: RefCell<NativeCache> = const {
        RefCell::new(NativeCache {
            entries: [[None; NATIVE_CACHE_WAYS]; NATIVE_CACHE_SETS],
            next: [0; NATIVE_CACHE_SETS],
            #[cfg(test)]
            hits: 0,
        })
    };
}

impl NativeCache {
    fn set_for(
        module_ptr: usize,
        module_len: usize,
        function_ptr: usize,
        function_len: usize,
    ) -> usize {
        let mut hash = (module_ptr as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        hash ^= (function_ptr as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        hash ^= ((module_len as u64) << 32) ^ function_len as u64;
        hash ^= hash >> 32;
        (hash as usize) & (NATIVE_CACHE_SETS - 1)
    }

    fn lookup(
        &mut self,
        module_ptr: usize,
        module_len: usize,
        module: &[u8],
        function_ptr: usize,
        function_len: usize,
        function: &[u8],
    ) -> Option<NativeCacheEntry> {
        let set = Self::set_for(module_ptr, module_len, function_ptr, function_len);
        let entry = self.entries[set].iter().flatten().copied().find(|entry| {
            entry.module_ptr == module_ptr
                && entry.module_len == module_len
                && entry.function_ptr == function_ptr
                && entry.function_len == function_len
                && entry.module.as_bytes() == module
                && entry.function.as_bytes() == function
        });
        #[cfg(test)]
        if entry.is_some() {
            self.hits += 1;
        }
        entry
    }

    fn insert(&mut self, entry: NativeCacheEntry) {
        let set = Self::set_for(
            entry.module_ptr,
            entry.module_len,
            entry.function_ptr,
            entry.function_len,
        );
        let slot = match self.entries[set].iter().position(Option::is_none) {
            Some(slot) => slot,
            None => {
                let slot = self.next[set];
                self.next[set] = (slot + 1) % NATIVE_CACHE_WAYS;
                slot
            }
        };
        self.entries[set][slot] = Some(entry);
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

/// Supplemental function/arity entries shared across module spellings.
///
/// A directory-owned module that needs entries beyond the central spec
/// carries its own table (`DEF.function_spec`). This table only keeps the
/// spelling that cannot reach a directory: `ntpath.splitroot` is materialised
/// as a native function bound to the `ntpath` spelling so call dispatch keeps
/// the Windows path grammar.
static SUPPLEMENTAL_FUNCTIONS: &[(&str, stdlib::FunctionSpec)] = &[
    ("ntpath.splitroot", native_member("splitroot", 1, 1)),
    // `_asyncio` is the C accelerator imported by `asyncio.futures`,
    // `asyncio.tasks` and `asyncio.events`; its signatures differ from the
    // pure-Python package's (e.g. `current_task(loop=None)`, `all_tasks(loop=None)`,
    // and bookkeeping hooks absent from `asyncio`'s own spec table).
    (
        "_asyncio.get_running_loop",
        native_member("get_running_loop", 0, 0),
    ),
    (
        "_asyncio.get_event_loop",
        native_member("get_event_loop", 0, 0),
    ),
    (
        "_asyncio._get_running_loop",
        native_member("_get_running_loop", 0, 0),
    ),
    (
        "_asyncio._set_running_loop",
        native_member("_set_running_loop", 1, 1),
    ),
    (
        "_asyncio.current_task",
        native_keyword_member("current_task", 0, 1, &["loop"]),
    ),
    (
        "_asyncio.all_tasks",
        native_keyword_member("all_tasks", 0, 1, &["loop"]),
    ),
    (
        "_asyncio._register_task",
        native_member("_register_task", 1, 1),
    ),
    (
        "_asyncio._register_eager_task",
        native_member("_register_eager_task", 1, 1),
    ),
    (
        "_asyncio._unregister_task",
        native_member("_unregister_task", 1, 1),
    ),
    (
        "_asyncio._unregister_eager_task",
        native_member("_unregister_eager_task", 1, 1),
    ),
    ("_asyncio._enter_task", native_member("_enter_task", 2, 2)),
    ("_asyncio._leave_task", native_member("_leave_task", 2, 2)),
    (
        "_asyncio._swap_current_task",
        native_member("_swap_current_task", 2, 2),
    ),
    (
        "_asyncio.future_add_to_awaited_by",
        native_member("future_add_to_awaited_by", 2, 2),
    ),
    (
        "_asyncio.future_discard_from_awaited_by",
        native_member("future_discard_from_awaited_by", 2, 2),
    ),
    (
        "_asyncio._hydro_create_task",
        native_dynamic_member("_hydro_create_task", 1, 1, &["coro"]),
    ),
    (
        "_asyncio._hydro_loop_create_task",
        native_dynamic_member("_hydro_loop_create_task", 2, 2, &["loop", "coro"]),
    ),
];

/// Resolves a [`SUPPLEMENTAL_FUNCTIONS`] entry by module and member name.
fn supplemental_function(module: &str, function: &str) -> Option<&'static stdlib::FunctionSpec> {
    // The spelling-specific entry lives here; directory-owned modules carry
    // their own table through `DEF.function_spec`.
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
    let Some(central) = stdlib::module(module) else {
        // A fallback-only directory module (`subprocess`) has no central
        // spec: the vendored Python source is the provider, and the native
        // dispatcher only serves internal callers. Its directory-local table
        // supplies both the arity and the interned module name.
        let definition = registry::lookup(module)?;
        let spec = definition.function_spec?(function)?;
        let module_name = registry::canonical_name(module)?;
        return Some((module_name, spec.name, spec));
    };
    let module_name = central.name;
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
            module.as_bytes(),
            function_ptr,
            function_len,
            function.as_bytes(),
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
            definition: definition_of(resolved.0),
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

/// The cached resolution of a call site's names, checked by content because a
/// recycled buffer may hold another name.
fn cached_native(
    module_ptr: *const u8,
    module_len: usize,
    function_ptr: *const u8,
    function_len: usize,
) -> Option<NativeCacheEntry> {
    if module_ptr.is_null() || function_ptr.is_null() {
        return None;
    }
    // SAFETY: ABI contract: both name buffers are readable for their length.
    let (module, function) = unsafe {
        (
            std::slice::from_raw_parts(module_ptr, module_len),
            std::slice::from_raw_parts(function_ptr, function_len),
        )
    };
    NATIVE_CACHE
        .try_with(|cache| {
            cache.borrow_mut().lookup(
                module_ptr as usize,
                module_len,
                module,
                function_ptr as usize,
                function_len,
                function,
            )
        })
        .ok()
        .flatten()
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
    if let Some(entry) = cached_native(module_ptr, module_len, function_ptr, function_len) {
        if let Some(result) = override_call(entry.module, entry.function, argc, argv) {
            return result;
        }
        return call_resolved(&entry, argc, argv);
    }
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
        "posixpath" => "os.path",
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
        "_random" => "random",
        "_statistics" => "statistics",
        "_queue" => "queue",
        "_bisect" => "bisect",
        // `_heapq` is deliberately absent: `_heapq.heapify.__module__` must be
        // `_heapq` (test_heapq checks the accelerator's own spelling), and the
        // `_heapq` spec already dispatches into the shared heapq
        // implementation.
        "_struct" => "struct",
        // `_multiprocessing` is deliberately absent: it exports `SemLock`,
        // which the Python-level `multiprocessing` package does not. Delegating
        // the spelling to `multiprocessing` would hide `_multiprocessing.
        // SemLock` behind the parent's surface. The two modules already share
        // the exception classes through [`multiprocessing_exception`].
        "_zoneinfo" => "zoneinfo",
        "_ast" => "ast",
        // `_sha3` is the SHA-3/SHAKE accelerator whose constructors
        // `hashlib` re-exports; the runtime has one digest implementation.
        "_sha3" => "hashlib",
        _ => return None,
    })
}

fn module_get_named(module: &str, name: &str) -> i64 {
    if attribute_is_deleted(module, name) {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '{module}' has no attribute '{name}'"),
        );
    }
    // A program assignment (`module.name = value`) shadows the native spec
    // default: reads, calls and constants all resolve the override first.
    if let Some(overridden) = globals::attribute_override(module, name) {
        return overridden;
    }
    // `builtins.__dict__` is the same mapping `globals()[...]` consults, so a
    // direct item assignment (`gettext.install` writes `builtins._`) must be
    // visible to attribute and name lookup. Other native modules keep their
    // spec table as the source of truth.
    if module == "builtins" {
        if let Some(dict) = globals::registry_get("module.dict:builtins") {
            if let Some(pairs) = value::as_dict(dict) {
                if let Some((_, item)) = pairs
                    .iter()
                    .find(|(key, _)| value::as_str(*key) == Some(name))
                {
                    return *item;
                }
            }
        }
    }
    // A source module loaded under a name that also has a native spec (the
    // official tests import a fresh pure `operator` next to the native one)
    // must expose its own namespace, not the spec's members. Native modules
    // have no body bindings in the user globals store, so an entry there is
    // always the authoritative Python binding.
    if let Some(bound) = globals::lookup(module, name) {
        return bound;
    }
    module_get_default_named(module, name)
}

/// Materialises a native module constant, consulting the registry hook the
/// owning directory provides; unknown names raise `AttributeError`.
fn constant_value(module: &str, name: &str) -> i64 {
    // `importlib.abc` has a native spec but no registry directory of its own:
    // its abstract classes are shared with `importlib.machinery`.
    if module == "importlib.abc" {
        return importlib_machinery::abc_constant(name);
    }
    // Directory-owned modules may compute constants the central spec only
    // names; a `None` answer falls through to the generic missing attribute.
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
    missing_attribute(module, name)
}

/// The vendored source path of a pure module with a native implementation.
///
/// `stdlib/py` (or `HYDRO_STDLIB_DIR`) is the source of truth for the module's
/// `__file__` even when the runtime dispatches to Rust: packages use their
/// `__init__.py`, everything else the matching `.py`. Extension-only modules
/// have no source and return `None`, leaving the attribute absent.
fn native_module_file(module: &str) -> Option<i64> {
    let root = bundled_stdlib_root()?;
    let relative = module.replace('.', "/");
    let source = root.join(format!("{relative}.py"));
    let package = root.join(&relative).join("__init__.py");
    let path = if source.is_file() {
        source
    } else if package.is_file() {
        package
    } else {
        return None;
    };
    Some(value::str_alloc(path.to_string_lossy().into_owned()))
}

/// Whether a parent package exposes the nested submodule `module.name` as an
/// attribute before it is imported.
///
/// Native submodules are all preloaded into `sys.modules`, but CPython binds
/// only the ones the package explicitly imports. The spec's constants record
/// those bindings; `os.path` is the one runtime binding (`os.py` does
/// `import posixpath as path`) the spec does not spell as a constant.
fn parent_binds_nested_module(module: &str, name: &str) -> bool {
    stdlib::constant(module, name).is_some() || (module == "os" && name == "path")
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
            // A pure module with a native implementation still has its
            // vendored 3.14.9 source: `__file__`, introspection and the
            // translation tests read that path, exactly like the native
            // `argparse` module already does.
            "__file__" => {
                if let Some(file) = native_module_file(module) {
                    return file;
                }
            }
            _ => {}
        }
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
    // A source-backed compiled module may define PEP 562 `__getattr__`
    // (`unittest`'s lazy `IsolatedAsyncioTestCase`, `asyncio`'s deprecated
    // policy aliases). Module metadata and dunders were handled above; the
    // hook is the module's own fallback before the native spec table.
    if let Some(value) = call_module_getattr(module, name) {
        return value;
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
    // A nested native module (`asyncio.coroutines`, `os.path`, ...) is an
    // attribute of its parent package. Resolve it to the exact `sys.modules`
    // entry so `import asyncio.coroutines` followed by
    // `asyncio.coroutines._is_coroutine` keeps module identity.
    let nested = format!("{module}.{name}");
    // A source submodule may be linked/executed without a native spec; use
    // the published sys.modules entry before fabricating a placeholder.
    let parent_binds = parent_binds_nested_module(module, name);
    if let Some(loaded) = registry_lookup(&nested) {
        // Native submodules are all preloaded into sys.modules; expose one as
        // a parent attribute only when the parent package binds it, so
        // `hasattr(http, "server")` stays false until `import http.server`
        // (CPython's package namespace).
        if stdlib::module(&nested).is_none() || parent_binds {
            return loaded;
        }
    }
    if stdlib::module(&nested).is_some() && parent_binds {
        return value::module_value(nested);
    }
    // A native spec may name a member that Hydro also vendors as executable
    // source (`html.entities` values). When the linked unit bound the name,
    // the compiled global wins over the spec placeholder; genuine native
    // modules have no such binding and fall through unchanged.
    if let Some(value) = globals::lookup(module, name) {
        return value;
    }
    if let Some(spec) = stdlib::function(module, name) {
        let module_name = stdlib::module(module).map(|m| m.name).unwrap_or("<module>");
        return value::native_function_cached(module_name, spec.name, spec.max_args);
    }
    if stdlib::constant(module, name).is_some() {
        return constant_value(module, name);
    }
    // Compiled user modules keep their attributes in the globals side store.
    // Native modules win above, so a user module named like a stdlib module
    // cannot shadow native attributes. The `globals()` view is consulted for
    // names bound dynamically through `globals()[name] = value`.
    if let Some(value) = globals::lookup(module, name) {
        return value;
    }
    // A linked module attribute read can reach a module whose initializer the
    // cyclic import order has not run yet (`import click` followed by
    // `@click.command()`). CPython imports the module before the attribute
    // exists; run its one-time body now and retry. Outside module
    // initialisation every linked body has already run.
    if crate::module_init::is_initializing() {
        crate::module_init::initialize(module);
        if crate::exc::pending() {
            return NONE;
        }
        if let Some(value) = globals::lookup(module, name) {
            return value;
        }
    }
    // PEP 562: a compiled user module may install a module-level
    // `__getattr__`, which CPython calls with the missing attribute name. The
    // name is only a fallback: the globals lookup above always wins.
    if let Some(value) = call_module_getattr(module, name) {
        return value;
    }
    // Module-level bindings of a currently executing module body may not have
    // been mirrored into the globals store yet (notably `__main__` functions
    // read during pickling). Consult the live `<module>` frame's locals.
    if stdlib::module(module).is_none() {
        if let Some(value) = crate::modules::pickle::resolve_live_frame_name(module, name) {
            return value;
        }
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
    if module == "builtins" {
        crate::modules::testinternalcapi::note_builtins_namespace(dict);
    }
    let roots = crate::heap::root_values(&[dict]);
    insert_namespace_entry(dict, "__name__", value::str_alloc(module.to_string()));
    let Some(spec) = stdlib::module(module) else {
        crate::heap::release_roots(roots);
        return dict;
    };
    // Dotted spec names are internal dispatch spellings (`Class.method`,
    // `handle.add_argument`), never Python attributes of the module.
    let mut names: Vec<&'static str> = spec
        .functions
        .iter()
        .map(|f| f.name)
        .filter(|name| !name.contains('.'))
        .collect();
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
        .filter(|name| !name.contains('.'))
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
    call_resolved(
        &NativeCacheEntry {
            module_ptr,
            module_len,
            function_ptr,
            function_len,
            module: module_name,
            function: function_name,
            spec,
            definition: definition_of(module_name),
        },
        argc,
        argv,
    )
}

/// Checks the arity of a resolved native call and runs it.
fn call_resolved(entry: &NativeCacheEntry, argc: usize, argv: *const i64) -> i64 {
    let NativeCacheEntry {
        module: module_name,
        function: function_name,
        spec,
        definition,
        ..
    } = *entry;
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
    // CPython profiles a call of a C function object but not construction
    // through the `tp_call` slot of a type, so the builtin type spellings
    // dispatched here (`builtins.list`, `builtins.object`, ...) stay silent.
    if native_name_is_type(module_name, function_name) {
        return dispatch_to(definition, module_name, function_name, args);
    }
    trace::c_call_event(NONE);
    let result = dispatch_to(definition, module_name, function_name, args);
    if exc::pending() {
        trace::c_exception_event(NONE);
    } else {
        trace::c_return_event(NONE);
    }
    result
}

/// Whether a native function name denotes a callable type rather than a C
/// function.
///
/// Every `builtins` member that spells a type answers through the module
/// dispatcher, but CPython profiles only `builtin_function_or_method` calls;
/// `list()` or `object()` raise no `c_call`. The set is the type spellings in
/// `builtins` that have no [`hydro_ir::Builtin`] variant of their own plus the
/// callable types that do.
fn native_name_is_type(module: &str, function: &str) -> bool {
    if module != "builtins" {
        return false;
    }
    match function {
        "object" | "super" | "reversed" | "enumerate" | "zip" | "map" | "filter"
        | "classmethod" | "staticmethod" | "property" | "slice" | "complex" => true,
        _ => hydro_ir::Builtin::from_name(function)
            .is_some_and(|builtin| value::is_builtin_type(&builtin)),
    }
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
    native_spec(
        module.as_ptr() as usize,
        module.len(),
        module,
        function.as_ptr() as usize,
        function.len(),
        function,
    )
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
    if (argc > 0 && argv.is_null()) || (kwargc > 0 && kw_argv.is_null()) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "function call received arguments without an argument buffer",
        );
    }
    // `complex(real=..., imag=...)` needs the three-way distinction between an
    // omitted component, an explicit `None`, and a positional argument, which
    // the generic `None`-padding binder used below cannot express.
    if module_name == "builtins" && function_name == "complex" {
        return crate::core::builtins::complex_new_keyword(argc, argv, kwargc, kw_argv);
    }
    // SAFETY: ABI contract: caller passes readable buffers; length checked above.
    let mut args: Vec<i64> = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
    };
    let words: &[i64] = if kwargc == 0 {
        &[]
    } else {
        // SAFETY: kwargc > 0 was checked non-null above and the length was
        // bounded against the argument limit.
        unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
    };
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
    // The module has no keyword dispatcher, but every declared keyword was
    // bound into its positional slot by the caller (for example
    // `mmap.mmap(-1, n, access=...)`): hand the complete positional call to
    // the ordinary dispatcher.
    if keywords.is_empty() {
        return dispatch(module, function, args);
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!("{module}.{function}() does not accept keyword arguments"),
    )
}

/// Positional dispatch of a native function by its module's name.
fn dispatch(module: &str, function: &str, args: &[i64]) -> i64 {
    dispatch_to(definition_of(module), module, function, args)
}

/// The entry points of the module that implements `module`.
fn definition_of(module: &str) -> Option<&'static ModuleDef> {
    registry::lookup(alias_target(module).unwrap_or(module))
}

/// Directory-owned modules own their positional dispatch; the registry is the
/// only source of per-module arms.
fn dispatch_to(
    definition: Option<&'static ModuleDef>,
    module: &str,
    function: &str,
    args: &[i64],
) -> i64 {
    let module = alias_target(module).unwrap_or(module);
    if let Some(definition) = definition {
        if let Some(call) = definition.call_module {
            return call(module, function, args);
        }
        if let Some(call) = definition.call {
            return call(function, args);
        }
    }
    missing_attribute(module, function)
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

/// Cursor into the append-only user-module name list already merged into the
/// cached `sys.modules` dict.
///
/// `globals::module_names_since` returns the names appended after this index,
/// so each sync only visits newly discovered modules instead of rescanning the
/// whole globals store. `globals::reset` rewinds the list; a cursor larger
/// than the current count is clamped back to the start.
static LAST_USER_MODULE_SYNC: AtomicUsize = AtomicUsize::new(0);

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
/// The globals store records user module names in append-only discovery
/// order, and [`LAST_USER_MODULE_SYNC`] tracks how many have already been
/// merged, so each sync only visits modules appended since the previous one
/// instead of rescanning every global on each lookup. The batch is sorted, so
/// new user entries are appended deterministically while the cached dict's
/// identity stays stable (no rebuild). Native names win because they were
/// inserted first. Once a module is registered it stays for the rest of the
/// run (like CPython's `sys.modules`); only [`globals::reset`] clears the
/// registry, and a cursor past the rewound count is clamped back to zero.
fn sync_user_modules(modules: i64) {
    let end = globals::user_module_count();
    let start = LAST_USER_MODULE_SYNC.load(Ordering::Acquire);
    if start == end {
        return;
    }
    // A reset rewound the append-only list; merge from the beginning again.
    let start = if start > end { 0 } else { start };
    for name in globals::module_names_since(start) {
        if registry_contains(modules, &name) {
            continue;
        }
        let key = value::str_alloc(name.clone());
        let roots = crate::heap::root_values(&[key]);
        let module = value::module_value(name);
        container::dict_set(modules, key, module);
        crate::heap::release_roots(roots);
    }
    LAST_USER_MODULE_SYNC.store(end, Ordering::Release);
}

/// Whether the registry dict already maps `name`, without rebuilding it.
fn registry_contains(modules: i64, name: &str) -> bool {
    value::as_dict_data(modules).is_some_and(|entries| entries.get_str(name).is_some())
}

/// Looks up a loaded module by name in the runtime registry.
///
/// Native modules and user modules discovered in the globals store both live
/// in `sys.modules`, so importers and attribute access share one identity.
pub(crate) fn registry_lookup(name: &str) -> Option<i64> {
    let modules = sys_modules();
    value::as_dict_data(modules)?.get_str(name)
}

/// Whether `sys.modules[name]` is the blocking `None` sentinel installed by
/// `test.support.import_helper.import_fresh_module(..., blocked=[...])`.
pub(crate) fn module_is_blocked(name: &str) -> bool {
    let modules = sys_modules();
    value::as_dict_data(modules).and_then(|entries| entries.get_str(name)) == Some(NONE)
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
        if existing == NONE {
            // A `sys.modules[name] = None` entry blocks the import, exactly as
            // `importlib` and `__import__` report it. Static `import name`
            // bindings materialise through this path, so it must refuse too.
            return importlib_util::raise_module_not_found(
                &format!("import of {name} halted; None in sys.modules"),
                name,
            );
        }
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

/// Removes `name` from the cached `sys.modules` dict.
///
/// Used when a module body raises: CPython's `_load` deletes the partial
/// module so a retry starts clean.
pub(crate) fn remove_module(name: &str) {
    remove_namespace_entry(sys_modules(), name);
}

/// Replaces the cached `sys.modules[name]` entry with `module`.
///
/// A runtime-materialised source module is first published as its execution
/// namespace (which body execution needs); once that namespace has run it is
/// promoted to a real module value and inserted over the placeholder.
pub(crate) fn replace_module(name: &str, module: i64) {
    let module_root = crate::heap::root_values(&[module]);
    let modules = sys_modules();
    let key = value::str_alloc(name.to_string());
    let insert_roots = crate::heap::root_values(&[key]);
    container::dict_set(modules, key, module);
    crate::heap::release_roots(insert_roots);
    crate::heap::release_roots(module_root);
}

/// Resolves `module.name` for a module value, including extension modules.
///
/// A plain module keeps the native/user dispatch of [`module_get_by_name`].
/// An extension module resolves the attribute through the shared-object path
/// stored in the value, so `getattr(ext, n)` and `ext.n` behave identically.
pub(crate) fn module_attr(module: &value::ModuleState, name: &str) -> i64 {
    // A `del module.name` tombstone hides the spec default until the program
    // assigns the name again.
    if attribute_is_deleted(module.name(), name) {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '{}' has no attribute '{name}'", module.name()),
        );
    }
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
    // Re-creating a deleted native attribute makes it visible again.
    clear_deleted_attribute(&module_name, name);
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
    // A direct namespace write (`builtins.__dict__["x"] = value`, as
    // `gettext.install` does) exists only in the cached mapping.
    let had_dict = native
        && cached_module_dict(&module_name).is_some_and(|dict| {
            value::as_dict(dict).is_some_and(|pairs| {
                pairs
                    .iter()
                    .any(|(key, _)| value::as_str(*key) == Some(name))
            })
        });
    if had_override || had_global || had_dict {
        if native {
            if had_dict && !had_override {
                if let Some(dict) = cached_module_dict(&module_name) {
                    remove_namespace_entry(dict, name);
                }
            } else {
                refresh_module_dict_after_delete(&module_name, name);
            }
        }
        return NONE;
    }
    // A native spec attribute is part of the module's initial namespace, so
    // CPython allows `del` on it. Record a tombstone: later reads must raise
    // `AttributeError` instead of falling back to the spec default
    // (`test_locale` deletes `_locale._getdefaultlocale` before exercising
    // the fallback path).
    if native {
        let existed = module_get_default_named(&module_name, name);
        if !exc::pending() {
            let _ = existed;
            mark_deleted_attribute(&module_name, name);
            refresh_module_dict_after_delete(&module_name, name);
            return NONE;
        }
        // Not a native name: restore the pending AttributeError below after
        // clearing the probe's state.
        exc::clear();
    }
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module '{module_name}' has no attribute '{name}'"),
    )
}

/// Registry key of the tombstone for a deleted native module attribute.
fn deleted_attribute_key(module: &str, name: &str) -> String {
    format!("module.deleted:{module}:{name}")
}

fn mark_deleted_attribute(module: &str, name: &str) {
    globals::registry_set(&deleted_attribute_key(module, name), value::TRUE);
}

fn clear_deleted_attribute(module: &str, name: &str) {
    let key = deleted_attribute_key(module, name);
    if globals::registry_get(&key).is_some() {
        globals::registry_set(&key, value::NONE);
    }
}

fn attribute_is_deleted(module: &str, name: &str) -> bool {
    globals::registry_get(&deleted_attribute_key(module, name)).is_some_and(|v| v == value::TRUE)
}

/// Name of a source module whose value is a plain namespace object.
///
/// A module materialised by `module_from_spec` (a pure-Python source module
/// discovered at runtime, a namespace package placeholder, ...) is represented
/// by a namespace value carrying the loader metadata as pairs; the body then
/// runs against the live `globals()` view. Attribute reads and writes resolve
/// the module by the `__name__` pair. When a program deletes that pair the
/// object is still the `sys.modules` entry, so recover the name by identity;
/// the other module metadata gates that scan, keeping ordinary namespaces
/// (`argparse.Namespace`, `shutil.disk_usage`, ...) out of the module path.
pub(crate) fn namespace_module_name(namespace: i64) -> Option<String> {
    let pairs = value::as_namespace(namespace)?;
    let mut module_like = false;
    for (name, item) in pairs {
        match name.as_str() {
            "__name__" => {
                if let Some(module) = value::as_str(*item) {
                    return Some(module.to_string());
                }
            }
            "__spec__" | "__loader__" | "__file__" | "__package__" => module_like = true,
            _ => {}
        }
    }
    if !module_like {
        return None;
    }
    // The identity scan may materialise `sys.modules`; root the namespace so a
    // collection triggered by that allocation cannot free it mid-scan.
    let roots = crate::heap::root_values(&[namespace]);
    let modules = sys_modules();
    let found = value::as_dict(modules).and_then(|entries| {
        entries.iter().find_map(|(key, module)| {
            (*module == namespace)
                .then(|| value::as_str(*key).map(str::to_string))
                .flatten()
        })
    });
    crate::heap::release_roots(roots);
    found
}

/// `module.name = value` for a namespace-backed source module.
///
/// The module body executes against the live `globals()` view, so the binding
/// is written there (and into the runtime global store, where static reads and
/// `getattr` resolve it), and the namespace pairs are kept in step for
/// introspection. Creating a name is allowed, exactly like assigning to a
/// module's `__dict__` (`mock.patch(..., create=True)`).
///
/// Returns `false` when `namespace` is not a module namespace, in which case
/// the caller keeps its normal attribute protocol.
pub(crate) fn namespace_module_set_attr(namespace: i64, name: &str, new_value: i64) -> bool {
    let Some(module) = namespace_module_name(namespace) else {
        return false;
    };
    // The key allocations below may collect; the receiver and the new value
    // are not otherwise reachable from runtime roots yet.
    let roots = crate::heap::root_values(&[namespace, new_value]);
    globals::set(&module, name, new_value);
    globals::set_in_view(&module, name, new_value);
    // The `__name__` pair is this representation's identity key, not just
    // another attribute: keeping it stable means patching a module's
    // `__name__` only changes the visible attribute, never which module's
    // globals the object resolves through.
    if name != "__name__" {
        if let Some(mut pairs) = value::namespace_pairs_mut(namespace) {
            if let Some((_, slot)) = pairs
                .pairs
                .iter_mut()
                .find(|(existing, _)| existing.as_str() == name)
            {
                *slot = new_value;
            } else {
                pairs.pairs.push((name.to_string(), new_value));
            }
        }
    }
    crate::heap::write_barrier_edge(namespace, new_value);
    crate::heap::release_roots(roots);
    true
}

/// Raises CPython's `AttributeError` for a name a namespace-backed source
/// module no longer (or never did) bind, using the module identity rather than
/// the `Namespace` value's own type name.
pub(crate) fn namespace_module_missing_attr(module: &str, name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("module '{module}' has no attribute '{name}'"),
    )
}

/// `del module.name` for a namespace-backed source module.
///
/// Drops the binding from the runtime global store, the live `globals()` view
/// and the namespace pairs; a missing name reports CPython's module
/// `AttributeError`. `None` means `namespace` is not a module namespace.
pub(crate) fn namespace_module_del_attr(namespace: i64, name: &str) -> Option<i64> {
    let module = namespace_module_name(namespace)?;
    // The namespace key allocation inside `globals::remove` may collect; keep
    // the receiver rooted until the pair list is updated too.
    let roots = crate::heap::root_values(&[namespace]);
    let mut removed = globals::remove(&module, name);
    if let Some(mut pairs) = value::namespace_pairs_mut(namespace) {
        if let Some(index) = pairs
            .pairs
            .iter()
            .position(|(existing, _)| existing.as_str() == name)
        {
            pairs.pairs.remove(index);
            removed = true;
        }
    }
    crate::heap::release_roots(roots);
    if removed {
        return Some(NONE);
    }
    Some(namespace_module_missing_attr(&module, name))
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

/// Builds `sys.path` from the environment and the running program.
///
/// The main script's directory comes first, like CPython's `sys.path[0]`.
/// Official-test helpers such as `test.support.findfile` resolve relative
/// data files (`subprocessdata/fd_status.py`) against the script directory;
/// without it they return a relative path that cannot be executed from the
/// test runner's working directory.
///
/// The rest is ordered as before: `HYDRO_SITE_PACKAGES`, the site-packages
/// directories of `VIRTUAL_ENV` then `CONDA_PREFIX`, `PYTHONPATH` and finally
/// the pure-Python standard library modules vendored with Hydro (`stdlib/py`,
/// see [`bundled_stdlib_root`]). The vendored tree comes last so any explicit
/// environment root shadows it; no other stdlib override variable is
/// consulted. Empty, missing and non-directory entries are dropped and
/// duplicates are kept once, so the result is deterministic for a given
/// environment.
pub(crate) fn search_path() -> Vec<String> {
    let mut path = Vec::new();
    // Only a JIT program has a source file; an AOT binary's argv[0] is the
    // executable, not a script to resolve imports against.
    if let Some(source) = crate::concurrency::process::jit_source() {
        if let Some(directory) = source.parent() {
            let directory = directory.to_string_lossy().into_owned();
            if !directory.is_empty() {
                path.push(directory);
            }
        }
    }
    path.extend(search_path_from(
        std::env::var_os("HYDRO_SITE_PACKAGES").as_deref(),
        std::env::var_os("PYTHONPATH").as_deref(),
        std::env::var_os("VIRTUAL_ENV").as_deref(),
        std::env::var_os("CONDA_PREFIX").as_deref(),
        bundled_stdlib_root().as_deref(),
    ));
    path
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

#[cfg(test)]
#[allow(unused_assignments)]
mod tests {
    use super::*;
    use crate::exc::{ATTRIBUTE_ERROR, IMPORT_ERROR, RUNTIME_ERROR, TYPE_ERROR, VALUE_ERROR};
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
        let items = value::as_list(crate::core::builtins::list_from(mapped)).expect("list");
        assert_eq!(items.len(), 3);
        assert_eq!(as_float(items[0]), 1.0);
        assert_eq!(as_float(items[2]), 3.0);

        // Native function as a filter predicate (`operator.truth`). `filter`
        // is lazy, so drain its iterator.
        let truth = get("operator", "truth");
        let candidates = value::list_new(vec![int(0), int(2), NONE, string("x")]);
        let filtered = crate::builtins::filter(truth, candidates);
        let mut items = Vec::new();
        let mut item = NONE;
        loop {
            let status = crate::core::iter::iter_next(filtered, &mut item);
            assert!(!crate::exc::pending());
            if status == 0 {
                break;
            }
            items.push(item);
        }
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
        let items = value::as_list(crate::abi::hydro_list_from(mapped)).expect("list");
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
    fn native_calls_emit_c_profile_events() {
        thread_local! {
            static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        }
        extern "C" fn recorder(argv: *const i64) -> i64 {
            if argv.is_null() {
                return NONE;
            }
            // SAFETY: the profile ABI passes `(frame, event, arg)`.
            let args = unsafe { std::slice::from_raw_parts(argv, 3) };
            let event = value::as_str(args[1]).unwrap_or("?").to_string();
            EVENTS.with(|events| events.borrow_mut().push(event));
            NONE
        }
        let events = || EVENTS.with(|events| events.borrow().clone());

        exc::init();
        EVENTS.with(|events| events.borrow_mut().clear());
        let hook = value::function_new(recorder as *const () as usize, 3, "hook".to_string());
        assert_eq!(crate::core::trace::setprofile(hook), NONE);
        exc::frame_enter_ptr(b"profiled".as_ptr(), 8);
        exc::frame_bind(
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            0,
            0,
            0,
            std::ptr::null(),
            0,
            1,
        );

        // A C function reports the pair around its dispatch.
        assert_eq!(as_float(call("math", "sqrt", &[int(36)])), 6.0);
        // A native call that raises reports `c_exception` instead of
        // `c_return`.
        assert_eq!(call("math", "sqrt", &[int(-1)]), NONE);
        exc::clear();
        // Constructing through a type stays silent, exactly like CPython.
        assert!(value::as_list(call("builtins", "list", &[])).is_some());
        // First-class builtin functions take the same wrapper.
        let repr = value::builtin_function_new(hydro_ir::Builtin::Repr);
        assert_eq!(value::to_string(call_value(repr, &[int(5)])), "5");

        exc::frame_leave();
        assert_eq!(crate::core::trace::setprofile(NONE), NONE);
        assert_eq!(
            events(),
            [
                "call",
                "c_call",
                "c_return",
                "c_call",
                "c_exception",
                "c_call",
                "c_return",
                "return",
            ]
        );
        exc::init();
    }

    #[test]
    fn first_class_globals_recovers_the_frame_module() {
        // The global store is process-wide; serialise with the tests that
        // reset it (they take the same guard).
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        // A frame registered by generated code or the tree-walk interpreter
        // carries its module key; `globals` used as a value has no hidden
        // module argument, so it reads the innermost frame's key.
        let module = b"hydro_frame_module_test";
        globals::set(
            std::str::from_utf8(module).expect("utf-8"),
            "answer",
            int(42),
        );
        exc::frame_enter_ptr(b"globals_probe".as_ptr(), 13);
        exc::frame_bind(
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            0,
            0,
            0,
            module.as_ptr(),
            module.len(),
            1,
        );
        let globals_fn = value::builtin_function_new(hydro_ir::Builtin::Globals);
        let view = call_value(globals_fn, &[]);
        let answer = value::as_dict(view).and_then(|pairs| {
            pairs
                .iter()
                .find_map(|(key, item)| (value::as_str(*key) == Some("answer")).then_some(*item))
        });
        assert_eq!(answer, Some(int(42)));
        exc::frame_leave();
        exc::init();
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

        // `gather(iterable)` materialises the elements in order. It returns
        // CPython's awaitable future, so the result is unwrapped by awaiting.
        let values = value::list_new(vec![int(1), int(2), int(3)]);
        let gathered = call("asyncio", "gather", &[values]);
        assert!(!exc::pending());
        let gathered = crate::fiber::await_value(gathered);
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
        // Clearing the policy is accepted and has no observable effect.
        assert_eq!(
            call("asyncio.events", "_set_event_loop_policy", &[NONE]),
            NONE
        );
        assert!(!exc::pending());
    }

    #[test]
    fn asyncio_event_loop_handles_install_and_close_the_loop() {
        exc::init();
        // Isolate the process-wide current-handle slot from other tests.
        assert_eq!(call("asyncio", "set_event_loop", &[NONE]), NONE);
        let loop_handle = call("asyncio", "new_event_loop", &[]);
        assert!(!exc::pending());
        assert!(value::instance_class_value(loop_handle).is_some());

        // A fresh loop is not installed as the current loop.
        exc::init();
        assert_eq!(call("asyncio", "get_event_loop", &[]), NONE);
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);

        // `get_running_loop()` still raises outside a running loop.
        exc::init();
        assert_eq!(call("asyncio", "get_running_loop", &[]), NONE);
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);

        exc::init();
        assert_eq!(call("asyncio", "set_event_loop", &[loop_handle]), NONE);
        assert!(!exc::pending());
        assert_eq!(call("asyncio", "get_event_loop", &[]), loop_handle);

        // `run_until_complete` over an already-complete value returns it: the
        // eager await model leaves nothing to drive.
        let completed = int(7);
        let result = crate::core::methods::call(
            loop_handle,
            b"run_until_complete".as_ptr(),
            "run_until_complete".len(),
            1,
            &completed as *const i64,
        );
        assert_eq!(result, int(7));
        assert!(!exc::pending());
        assert_eq!(
            crate::core::methods::call(
                loop_handle,
                b"is_closed".as_ptr(),
                "is_closed".len(),
                0,
                std::ptr::null(),
            ),
            FALSE
        );

        // Closing the handle drops the loop state; further work fails.
        exc::init();
        assert_eq!(
            crate::core::methods::call(
                loop_handle,
                b"close".as_ptr(),
                "close".len(),
                0,
                std::ptr::null(),
            ),
            NONE
        );
        assert!(!exc::pending());
        assert_eq!(
            crate::core::methods::call(
                loop_handle,
                b"is_closed".as_ptr(),
                "is_closed".len(),
                0,
                std::ptr::null(),
            ),
            TRUE
        );
        exc::init();
        assert_eq!(
            crate::core::methods::call(
                loop_handle,
                b"run_until_complete".as_ptr(),
                "run_until_complete".len(),
                1,
                &completed as *const i64,
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);

        // `set_event_loop(None)` clears the current handle, and non-loop
        // values are rejected like CPython's policy type check.
        exc::init();
        assert_eq!(call("asyncio", "set_event_loop", &[NONE]), NONE);
        assert!(!exc::pending());
        exc::init();
        assert_eq!(call("asyncio", "get_event_loop", &[]), NONE);
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
        exc::init();
        assert_eq!(call("asyncio", "set_event_loop", &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    /// Entry of an async generator that is never resumed by these tests.
    extern "C" fn unstarted_asyncgen_entry(_argv: *const i64) -> i64 {
        NONE
    }

    #[test]
    fn async_generator_aclose_before_start_is_an_awaitable_coroutine() {
        exc::init();
        let agen = value::fiber_async_generator_new(
            unstarted_asyncgen_entry as *const () as usize,
            "gen".to_string(),
            Vec::new(),
        )
        .expect("async generator fiber");
        let coroutine = crate::core::methods::call(
            agen,
            b"aclose".as_ptr(),
            "aclose".len(),
            0,
            std::ptr::null(),
        );
        assert!(!exc::pending());
        let class = value::instance_class_value(coroutine).expect("method coroutine");
        assert_eq!(
            value::class_display_name(class),
            Some("async_generator_athrow")
        );

        // Awaiting consumes the coroutine and completes with `None`.
        assert_eq!(crate::fiber::await_value(coroutine), NONE);
        assert!(!exc::pending());

        // A not-yet-awaited coroutine reports completion through
        // `send(None)` and refuses a second resume.
        let other = value::fiber_async_generator_new(
            unstarted_asyncgen_entry as *const () as usize,
            "gen".to_string(),
            Vec::new(),
        )
        .expect("async generator fiber");
        let pending = crate::core::methods::call(
            other,
            b"aclose".as_ptr(),
            "aclose".len(),
            0,
            std::ptr::null(),
        );
        assert!(!exc::pending());
        let none_argument = NONE;
        exc::init();
        assert_eq!(
            crate::core::methods::call(
                pending,
                b"send".as_ptr(),
                "send".len(),
                1,
                &none_argument as *const i64,
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), crate::exc::STOP_ITERATION as i64);
        exc::init();
        assert_eq!(
            crate::core::methods::call(
                pending,
                b"send".as_ptr(),
                "send".len(),
                1,
                &none_argument as *const i64,
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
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
        // `abstractmethod` sets `__isabstractmethod__` on its argument; a
        // string has no attribute namespace, so CPython reports AttributeError.
        assert_eq!(call("abc", "abstractmethod", &[payload]), NONE);
        assert_eq!(exc::pending_tag(), i64::from(crate::exc::ATTRIBUTE_ERROR));
        exc::clear();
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
    fn namespace_module_attributes_create_patch_and_delete() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        // The shape `module_from_spec` produces for a pure-Python source
        // module discovered at runtime: loader metadata pairs plus a live
        // `globals()` view the body executes against.
        let namespace = value::namespace_new(vec![
            (
                "__name__".to_string(),
                value::str_alloc("patched_mod".to_string()),
            ),
            ("__spec__".to_string(), NONE),
            ("__package__".to_string(), value::str_alloc(String::new())),
            ("__doc__".to_string(), NONE),
        ]);
        publish_module("patched_mod", namespace);
        globals::set("patched_mod", "existing", int(1));
        assert_eq!(attribute(namespace, "existing"), int(1));

        // `mock.patch(..., create=True)` assigns a name the module never had.
        // The binding is visible to attribute reads, the runtime global store
        // and `module.__dict__`.
        let replacement = value::native_function_new("math", "fabs", 1);
        assert_eq!(set_attr(namespace, "input", replacement), NONE);
        assert!(!exc::pending());
        assert_eq!(attribute(namespace, "input"), replacement);
        assert_eq!(
            crate::core::methods::hasattr(namespace, b"input".as_ptr(), b"input".len()),
            TRUE
        );
        assert_eq!(globals::try_get("patched_mod", "input"), Some(replacement));
        let dict = attribute(namespace, "__dict__");
        assert_eq!(registry_value(dict, "input"), Some(replacement));

        // Reassigning an existing module global patches it in place.
        assert_eq!(set_attr(namespace, "existing", int(5)), NONE);
        assert_eq!(attribute(namespace, "existing"), int(5));
        assert_eq!(
            registry_value(attribute(namespace, "__dict__"), "existing"),
            Some(int(5))
        );

        // Deleting a created name removes it from every view; a second
        // deletion is CPython's module `AttributeError`.
        assert_eq!(delete_attr(namespace, "input"), NONE);
        assert_eq!(attribute(namespace, "input"), NONE);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        assert_eq!(message(), "module 'patched_mod' has no attribute 'input'");
        exc::clear();
        assert_eq!(globals::try_get("patched_mod", "input"), None);
        assert_eq!(
            registry_value(attribute(namespace, "__dict__"), "input"),
            None
        );
        assert_eq!(
            crate::core::methods::hasattr(namespace, b"input".as_ptr(), b"input".len()),
            FALSE
        );
        assert_eq!(delete_attr(namespace, "missing"), NONE);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        assert_eq!(message(), "module 'patched_mod' has no attribute 'missing'");
        exc::clear();

        // Patching `__name__` changes only the visible attribute: the module
        // keeps resolving its globals through its stable identity.
        assert_eq!(
            set_attr(
                namespace,
                "__name__",
                value::str_alloc("renamed".to_string())
            ),
            NONE
        );
        assert_eq!(
            value::as_str(attribute(namespace, "__name__")),
            Some("renamed")
        );
        assert_eq!(attribute(namespace, "existing"), int(5));

        // Metadata pairs are ordinary module attributes too.
        assert_eq!(delete_attr(namespace, "__package__"), NONE);
        assert!(!exc::pending());

        // Deleting `__name__` leaves the object as its `sys.modules` entry, so
        // the remaining module globals still resolve by identity.
        assert_eq!(delete_attr(namespace, "__name__"), NONE);
        assert!(!exc::pending());
        assert_eq!(attribute(namespace, "existing"), int(5));
        assert_eq!(set_attr(namespace, "late", int(9)), NONE);
        assert_eq!(attribute(namespace, "late"), int(9));

        // A namespace that names no module keeps its own (read-only)
        // attribute protocol instead of writing to a module store.
        let plain = value::namespace_new(vec![("field".to_string(), int(3))]);
        assert_eq!(set_attr(plain, "field", int(4)), NONE);
        assert_eq!(exc::pending_tag(), i64::from(ATTRIBUTE_ERROR));
        assert_eq!(message(), "'Namespace' object has no attribute 'field'");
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
        plus_file.flush().expect("flush r+ file");
        assert_eq!(std::fs::read(&plus_path).expect("read r+ fixture"), b"xy");

        let created = root.join("created.bin");
        let new_file = call(
            "io",
            "open",
            &[string(&created.to_string_lossy()), string("w+b")],
        );
        assert!(!exc::pending());
        let new_file = value::as_file(new_file).expect("w+b file");
        new_file.write_bytes(b"payload").expect("write w+b");
        new_file.flush().expect("flush w+b file");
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

        // `pickle` re-exports the native `_pickle` classes instead of the
        // pure-Python fallback hierarchy.
        assert_eq!(get("pickle", "Pickler"), get("_pickle", "Pickler"));
        assert_eq!(get("pickle", "Unpickler"), get("_pickle", "Unpickler"));
        assert_eq!(
            get("pickle", "PickleBuffer"),
            get("_pickle", "PickleBuffer")
        );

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
