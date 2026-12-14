//! `_testcapi`: the CPython test-support surface Hydro can answer truthfully.
//!
//! Hydro compiles Python to its own IR and keeps no CPython bytecode, so the
//! only parts of `Modules/_testcapi` exposed here are the queries whose answer
//! is real state of this runtime:
//!
//! * `config_get` reports the interpreter configuration Hydro actually has.
//!   `code_debug_ranges` is `False`: Hydro code objects expose empty
//!   `co_positions`/`co_lines`, so callers must take the "no debug ranges"
//!   path (`test.support.requires_debug_ranges`). Any other name raises the
//!   same `ValueError("unknown config option name: …")` as
//!   `PyConfig_Get()` instead of inventing a value.
//! * `WITH_PYMALLOC`/`WITH_MIMALLOC` are `False`: objects live in the Rust
//!   allocator and the tracing collector, not in CPython's pymalloc/mimalloc
//!   arenas, so `test.support.with_pymalloc()`/`with_mimalloc()` skip the
//!   allocation tests that need them.
//! * `remove_mem_hooks` is a true no-op: no allocation hooks are ever
//!   installed.
//! * `set_nomemory` and `run_in_subinterp` raise `NotImplementedError`
//!   because Hydro cannot fail individual allocations on demand and runs a
//!   single interpreter; faking success would make memory-error and
//!   subinterpreter tests run against behaviour that does not exist.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

/// Function values whose vectorcall entry a test replaced with a stub that
/// returns the string `"overridden"` (`_testcapi.function_setvectorcall`).
///
/// Hydro has no C-level `vectorcallfunc` slot, so the override is recorded in
/// this side table and consulted by the call dispatcher. The counter keeps the
/// ordinary call path down to one relaxed load.
static VECTORCALL_OVERRIDES: LazyLock<Mutex<HashSet<i64>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static VECTORCALL_OVERRIDE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Marks `function` as vectorcall-overridden.
pub(crate) fn set_vectorcall_override(function: i64) {
    let mut overrides = match VECTORCALL_OVERRIDES.lock() {
        Ok(overrides) => overrides,
        Err(poisoned) => poisoned.into_inner(),
    };
    if overrides.insert(function) {
        VECTORCALL_OVERRIDE_COUNT.store(overrides.len(), Ordering::Release);
    }
}

/// Returns `"overridden"` when the callable's vectorcall entry was replaced.
pub(crate) fn vectorcall_override_result(function: i64) -> Option<i64> {
    if VECTORCALL_OVERRIDE_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    let overrides = match VECTORCALL_OVERRIDES.lock() {
        Ok(overrides) => overrides,
        Err(poisoned) => poisoned.into_inner(),
    };
    overrides
        .contains(&function)
        .then(|| value::str_alloc("overridden".to_string()))
}

use std::os::raw::{
    c_int, c_long, c_longlong, c_short, c_uchar, c_uint, c_ulong, c_ulonglong, c_ushort,
};

use num_bigint::BigInt;

use super::ModuleDef;
use super::*;

use crate::core::globals;
use crate::exc::{self, NOT_IMPLEMENTED_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::value::{self, NONE};

/// Reads a required string argument, reporting CPython's `TypeError` shape.
fn string_argument(args: &[i64], index: usize, function: &str) -> Option<String> {
    let raw = args.get(index).copied().unwrap_or(NONE);
    match value::as_str(raw) {
        Some(text) => Some(text.to_string()),
        None => {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{function}(): argument {} must be str, not {}",
                    index + 1,
                    value::type_name(raw)
                ),
            );
            None
        }
    }
}

/// `_testcapi.config_get(name)`: the requested `PyConfig` option.
///
/// Only options whose value is determined by this runtime are served;
/// everything else follows `PyConfig_Get` and raises `ValueError`.
fn config_get(args: &[i64]) -> i64 {
    let Some(name) = string_argument(args, 0, "config_get") else {
        return NONE;
    };
    match name.as_str() {
        // Hydro code objects keep empty `co_linetable`/`co_positions`, so no
        // instruction carries a source/debug range.
        "code_debug_ranges" => value::bool_value(false),
        _ => exc::raise_with_message(
            VALUE_ERROR,
            &format!("unknown config option name: {name}"),
        ),
    }
}

/// `_testcapi.pyobject_vectorcall(callable, args, kwargs)`: invokes
/// `callable` with a positional tuple/None and a keyword dict/None.
fn pyobject_vectorcall(args: &[i64]) -> i64 {
    let Some(&callable) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "pyobject_vectorcall() missing callable");
    };
    let positionals: Vec<i64> = match args.get(1).copied() {
        None | Some(NONE) => Vec::new(),
        Some(value) => {
            if let Some(items) = value::as_tuple(value).or_else(|| value::as_list(value)) {
                items.to_vec()
            } else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "pyobject_vectorcall() argument 2 must be a tuple or None",
                );
            }
        }
    };
    let mut keywords: Vec<i64> = Vec::new();
    match args.get(2).copied() {
        None | Some(NONE) => {}
        Some(value) => {
            let Some(pairs) = value::as_dict(value) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "pyobject_vectorcall() argument 3 must be a dict or None",
                );
            };
            for (key, value) in pairs {
                let Some(name) = value::as_str(*key) else {
                    return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
                };
                keywords.push(value::str_alloc(name.to_string()));
                keywords.push(*value);
            }
        }
    }
    let mut roots: Vec<i64> = Vec::with_capacity(positionals.len() + keywords.len() + 1);
    roots.push(callable);
    roots.extend_from_slice(&positionals);
    roots.extend_from_slice(&keywords);
    let roots = crate::heap::root_values(&roots);
    let result = crate::builtins::call_kw(
        callable,
        positionals.len(),
        positionals.as_ptr(),
        keywords.len() / 2,
        keywords.as_ptr(),
    );
    crate::heap::release_roots(roots);
    result
}

/// `_testcapi.err_formatunraisable(exc, format, *args)`: reports `exc`
/// through `sys.unraisablehook` with a formatted context line.
///
/// This is `PyErr_FormatUnraisable`: the format supports `%` conversions for
/// up to ten objects, the exception becomes the pending exception while the
/// hook runs, and an empty/`None` format means "no context line".
fn err_formatunraisable(args: &[i64]) -> i64 {
    let exception = args.first().copied().unwrap_or(NONE);
    let format = args.get(1).copied().unwrap_or(NONE);
    let format_args = args.get(2..).unwrap_or(&[]);
    let message = match unraisable_format(format, format_args) {
        Some(message) => message,
        None => return NONE,
    };
    if exception != NONE {
        exc::restore_pending_value(exception);
    }
    exc::report_unraisable(exception, NONE, &message);
    NONE
}

/// Renders the `format` operand of [`err_formatunraisable`].
///
/// `None` keeps CPython's "no message" spelling, a `str`/`bytes` template is
/// filled from the variadic objects, and anything else is the same `TypeError`
/// `PyArg_ParseTuple` raises.
fn unraisable_format(format: i64, extra: &[i64]) -> Option<String> {
    if format == NONE {
        return Some(String::new());
    }
    let rhs = if extra.is_empty() {
        NONE
    } else {
        value::tuple_new(extra.to_vec())
    };
    if let Some(template) = value::as_str(format) {
        return match crate::core::format::percent_format(template, rhs) {
            Ok(text) => Some(text),
            Err(error) => {
                exc::raise_with_message(error.tag, &error.message);
                None
            }
        };
    }
    if let Some(template) = value::as_bytes(format) {
        return match crate::core::format::bytes_percent_format(template, rhs) {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(error) => {
                exc::raise_with_message(error.tag, &error.message);
                None
            }
        };
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "err_formatunraisable(): argument 2 must be str, bytes or None, not {}",
            value::type_name(format)
        ),
    );
    None
}

/// `_testcapi.pyvectorcall_call(func, argstuple, kwargs=None)`:
/// `PyVectorcall_Call`, i.e. an ordinary call with positional and keyword
/// arguments.
fn pyvectorcall_call(args: &[i64]) -> i64 {
    let Some(&callable) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "pyvectorcall_call() missing callable");
    };
    let Some(positionals) = args.get(1).copied() else {
        return exc::raise_with_message(TYPE_ERROR, "pyvectorcall_call() missing args");
    };
    let Some(items) = value::as_tuple(positionals) else {
        return exc::raise_with_message(TYPE_ERROR, "args must be a tuple");
    };
    let items = items.to_vec();
    let mut roots: Vec<i64> = Vec::with_capacity(items.len() + 3);
    roots.push(callable);
    roots.extend_from_slice(&items);
    match args.get(2).copied() {
        None | Some(NONE) => {
            let roots = crate::heap::root_values(&roots);
            let result = crate::builtins::call(callable, items.len(), items.as_ptr());
            crate::heap::release_roots(roots);
            result
        }
        Some(keywords) => {
            let Some(pairs) = value::as_dict(keywords) else {
                return exc::raise_with_message(TYPE_ERROR, "kwargs must be a dict");
            };
            let mut words: Vec<i64> = Vec::with_capacity(pairs.len() * 2);
            for (key, item) in pairs {
                let Some(name) = value::as_str(*key) else {
                    return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
                };
                words.push(value::str_alloc(name.to_string()));
                words.push(*item);
                roots.push(*key);
                roots.push(*item);
            }
            let roots = crate::heap::root_values(&roots);
            let result = crate::builtins::call_kw(
                callable,
                items.len(),
                items.as_ptr(),
                words.len() / 2,
                words.as_ptr(),
            );
            crate::heap::release_roots(roots);
            result
        }
    }
}

/// `_testcapi.function_setvectorcall(func)`: installs the test stub that
/// returns `"overridden"` for every call.
fn function_setvectorcall(args: &[i64]) -> i64 {
    let Some(&function) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "function_setvectorcall() missing func");
    };
    if value::as_function(function).is_none() {
        return exc::raise_with_message(TYPE_ERROR, "'func' must be a function");
    }
    set_vectorcall_override(function);
    NONE
}

/// Dispatches a native `_testcapi` function.
fn testcapi_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "config_get" => config_get(args),
        "awaitType.__init__" => await_type_init(args),
        "awaitType.__await__" => await_type_await(args),
        "err_formatunraisable" => err_formatunraisable(args),
        "pyobject_vectorcall" => pyobject_vectorcall(args),
        "pyvectorcall_call" => pyvectorcall_call(args),
        "function_setvectorcall" => function_setvectorcall(args),
        "remove_mem_hooks" => NONE,
        "set_nomemory" => exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "Hydro cannot inject allocation failures: objects use the Rust \
             allocator and the tracing collector",
        ),
        "run_in_subinterp" => exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "Hydro runs a single interpreter: modules are linked statically \
             and no subinterpreter can be created or executed",
        ),
        _ => missing_attribute("_testcapi", function),
    }
}

/// Materialises an arbitrary-width integer constant.
fn integer<T: Into<BigInt>>(n: T) -> i64 {
    value::bigint_new(n.into())
}

/// Cached `_testcapi.awaitType` class.
const AWAIT_TYPE_CLASS_KEY: &str = "_testcapi.awaitType";
/// Hidden slot holding the object an `awaitType` instance wraps.
const AWAIT_TYPE_VALUE: &str = "\u{0}hydro_testcapi.await_type.value";

/// `_testcapi.awaitType`: a type whose instances store one object and expose
/// it through `__await__`.
///
/// CPython's `awaitType` is the smallest custom awaitable: `__await__`
/// returns the stored object unchanged, so awaiting it iterates exactly what
/// the caller passed. The class is cached so repeated module reads and
/// instances share one type identity.
fn await_type_class() -> i64 {
    if let Some(class) = globals::registry_get(AWAIT_TYPE_CLASS_KEY) {
        return class;
    }
    let methods = vec![
        (
            "__init__".to_string(),
            value::native_function_new("_testcapi", "awaitType.__init__", 2),
        ),
        (
            "__await__".to_string(),
            value::native_function_new("_testcapi", "awaitType.__await__", 1),
        ),
    ];
    let method_values: Vec<i64> = methods.iter().map(|(_, function)| *function).collect();
    let roots = crate::heap::root_values(&method_values);
    let class = value::class_new("awaitType".to_string(), NONE, methods);
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(AWAIT_TYPE_CLASS_KEY, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// `awaitType(obj)`: stores `obj` in the new instance.
fn await_type_init(args: &[i64]) -> i64 {
    let receiver = args.first().copied().unwrap_or(NONE);
    let stored = args.get(1).copied().unwrap_or(NONE);
    value::instance_setattr(receiver, AWAIT_TYPE_VALUE.to_string(), stored);
    NONE
}

/// `awaitType.__await__()`: returns the stored object unchanged.
fn await_type_await(args: &[i64]) -> i64 {
    let receiver = args.first().copied().unwrap_or(NONE);
    value::instance_attr(receiver, AWAIT_TYPE_VALUE).unwrap_or(NONE)
}

/// Constant values that describe how this runtime allocates objects and the
/// C integer limits of the platform it is built for.
fn constant(name: &str) -> Option<i64> {
    let value = match name {
        // Hydro objects live in the Rust allocator and the tracing collector,
        // not in CPython's pymalloc/mimalloc arenas.
        "WITH_PYMALLOC" | "WITH_MIMALLOC" => value::bool_value(false),
        // `Modules/_testcapimodule.c` exports the platform's C limits to
        // `test_clinic`; these are the same `std::os::raw` types the runtime
        // is compiled with.
        "UCHAR_MAX" => integer(c_uchar::MAX),
        "SHRT_MIN" => integer(c_short::MIN),
        "SHRT_MAX" => integer(c_short::MAX),
        "USHRT_MAX" => integer(c_ushort::MAX),
        "INT_MIN" => integer(c_int::MIN),
        "INT_MAX" => integer(c_int::MAX),
        "UINT_MAX" => integer(c_uint::MAX),
        "LONG_MIN" => integer(c_long::MIN),
        "LONG_MAX" => integer(c_long::MAX),
        "ULONG_MAX" => integer(c_ulong::MAX),
        "LLONG_MIN" => integer(c_longlong::MIN),
        "LLONG_MAX" => integer(c_longlong::MAX),
        "ULLONG_MAX" => integer(c_ulonglong::MAX),
        "PY_SSIZE_T_MIN" => integer(isize::MIN),
        "PY_SSIZE_T_MAX" => integer(isize::MAX),
        // The custom awaitable used by `test_coroutines`.
        "awaitType" => await_type_class(),
        _ => return None,
    };
    Some(value)
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(testcapi_call),
    constant: Some(constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
