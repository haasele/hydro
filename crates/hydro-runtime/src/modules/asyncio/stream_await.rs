//! Native awaitables and `_asyncio` helpers for the stock `asyncio.streams`
//! fast path.
//!
//! `StreamReader._wait_for_data`, `StreamReader.readexactly` and
//! `StreamWriter.drain` return lightweight native awaitables instead of
//! allocating a Python coroutine fiber per operation. The native await helpers
//! drive those awaitables directly from [`crate::fiber::await_value`]; any
//! unexpected reader/writer shape falls back to the original Python coroutine
//! bodies, which keep the exact CPython semantics.

use std::cell::Cell;

use crate::core::globals;
use crate::core::methods;
use crate::exc::{self, ASSERTION_ERROR, RUNTIME_ERROR, VALUE_ERROR};
use crate::fiber;
use crate::heap;
use crate::value::{self, FALSE, NONE, TRUE};

use super::future;

const STREAM_WAIT_DATA_FN_KEY: &str = "asyncio._asyncio.fn._hydro_stream_wait_data";
const STREAM_READEXACTLY_FN_KEY: &str = "asyncio._asyncio.fn._hydro_stream_readexactly";
const STREAM_DRAIN_READY_FN_KEY: &str = "asyncio._asyncio.fn._hydro_stream_drain_ready";
const STREAM_WRITER_WRITE_FN_KEY: &str = "asyncio._asyncio.fn._hydro_stream_writer_write";

#[derive(Clone, Copy)]
struct StreamFastCache {
    generation: u64,
    class_epoch: u64,
    reader_class: i64,
    writer_class: i64,
    protocol_class: i64,
    transport_class: i64,
    wait_class: i64,
    readexactly_class: i64,
    immediate_class: i64,
    incomplete_read_class: i64,
    base_loop_class: i64,
}

const STREAM_FAST_EMPTY: StreamFastCache = StreamFastCache {
    generation: u64::MAX,
    class_epoch: u64::MAX,
    reader_class: NONE,
    writer_class: NONE,
    protocol_class: NONE,
    transport_class: NONE,
    wait_class: NONE,
    readexactly_class: NONE,
    immediate_class: NONE,
    incomplete_read_class: NONE,
    base_loop_class: NONE,
};

thread_local! {
    static STREAM_FAST: Cell<StreamFastCache> = const { Cell::new(STREAM_FAST_EMPTY) };
}

fn lookup_class(module: &str, name: &str) -> i64 {
    match globals::lookup(module, name) {
        Some(class) if class != NONE && value::as_class(class).is_some() => {
            heap::add_thread_root(class);
            class
        }
        _ => NONE,
    }
}

fn stream_cache() -> StreamFastCache {
    let generation = heap::generation();
    let class_epoch = value::class_epoch();
    let mut cache = STREAM_FAST.with(Cell::get);
    let refreshed = cache.generation != generation || cache.class_epoch != class_epoch;
    if refreshed {
        cache = StreamFastCache {
            generation,
            class_epoch,
            ..STREAM_FAST_EMPTY
        };
    }
    let mut changed = refreshed;
    if cache.reader_class == NONE {
        cache.reader_class = lookup_class("asyncio.streams", "StreamReader");
        changed = true;
    }
    if cache.writer_class == NONE {
        cache.writer_class = lookup_class("asyncio.streams", "StreamWriter");
        changed = true;
    }
    if cache.protocol_class == NONE {
        cache.protocol_class = lookup_class("asyncio.streams", "StreamReaderProtocol");
        changed = true;
    }
    if cache.transport_class == NONE {
        cache.transport_class =
            lookup_class("asyncio.selector_events", "_SelectorSocketTransport");
        changed = true;
    }
    if cache.wait_class == NONE {
        cache.wait_class = lookup_class("asyncio.streams", "_HydroStreamWaitAwaitable");
        changed = true;
    }
    if cache.readexactly_class == NONE {
        cache.readexactly_class =
            lookup_class("asyncio.streams", "_HydroReadExactlyAwaitable");
        changed = true;
    }
    if cache.immediate_class == NONE {
        cache.immediate_class = lookup_class("asyncio.streams", "_HydroImmediateAwaitable");
        changed = true;
    }
    if cache.incomplete_read_class == NONE {
        cache.incomplete_read_class =
            lookup_class("asyncio.exceptions", "IncompleteReadError");
        changed = true;
    }
    if cache.base_loop_class == NONE {
        cache.base_loop_class = lookup_class("asyncio.base_events", "BaseEventLoop");
        changed = true;
    }
    if changed {
        STREAM_FAST.with(|cell| cell.set(cache));
    }
    cache
}

fn is_exact_instance_of(obj: i64, class: i64) -> bool {
    class != NONE && value::instance_class_value(obj) == Some(class)
}

/// Whether `obj` is an exact `_HydroStreamWaitAwaitable` instance.
pub(crate) fn is_stream_wait_awaitable(obj: i64) -> bool {
    let cache = stream_cache();
    is_exact_instance_of(obj, cache.wait_class)
}

/// Whether `obj` is an exact `_HydroReadExactlyAwaitable` instance.
pub(crate) fn is_read_exactly_awaitable(obj: i64) -> bool {
    let cache = stream_cache();
    is_exact_instance_of(obj, cache.readexactly_class)
}

/// Whether `obj` is an exact `_HydroImmediateAwaitable` instance.
pub(crate) fn is_immediate_awaitable(obj: i64) -> bool {
    let cache = stream_cache();
    is_exact_instance_of(obj, cache.immediate_class)
}

/// Whether `obj` is any native stream awaitable instance or subclass
/// instance. Used by `Task`/`iscoroutine` checks that accept the awaitables
/// returned by the replaced stream methods.
pub(crate) fn is_stream_awaitable_subclass(obj: i64) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    let cache = stream_cache();
    let matches = |base: i64| base != NONE && value::is_subclass_of(class, base);
    matches(cache.wait_class)
        || matches(cache.readexactly_class)
        || matches(cache.immediate_class)
}

fn simple_truth(item: i64) -> Option<bool> {
    if value::as_instance(item).is_some() {
        return None;
    }
    if item == TRUE {
        return Some(true);
    }
    if item == FALSE || item == NONE {
        return Some(false);
    }
    value::as_integer(item).map(|number| number != 0)
}

fn call_named(obj: i64, name: &[u8], args: &[i64]) -> i64 {
    let argv = if args.is_empty() {
        std::ptr::null()
    } else {
        args.as_ptr()
    };
    methods::call(obj, name.as_ptr(), name.len(), args.len(), argv)
}

fn exact_int_value(n: i64) -> Option<i64> {
    if !(value::is_int(n) || value::is_bigint(n)) {
        return None;
    }
    value::as_integer(n)
}

fn awaitable_state(obj: i64) -> i64 {
    value::instance_attr(obj, "_state")
        .and_then(value::as_integer)
        .unwrap_or(0)
}

fn set_awaitable_state(obj: i64, state: i64) {
    value::instance_setattr_str(obj, "_state", crate::ops::int_result(state));
}

fn raise_reuse_error() -> i64 {
    exc::raise_with_message(RUNTIME_ERROR, "cannot reuse already awaited coroutine")
}

const READER_ATTR_NAMES: [&str; 12] = [
    "_waiter",
    "_eof",
    "_paused",
    "_transport",
    "_loop",
    "_buffer",
    "_exception",
    "_limit",
    "_wait_for_data",
    "_wait_for_data_slow",
    "_maybe_resume_transport",
    "exception",
];

struct ReaderAttrs {
    waiter: i64,
    eof: bool,
    paused: bool,
    transport: i64,
    loop_value: i64,
    buffer: i64,
    exception: i64,
    limit: i64,
}

fn fetch_reader_attrs(
    reader: i64,
    cache: &StreamFastCache,
    require_exception: bool,
    require_limit: bool,
) -> Option<ReaderAttrs> {
    if cache.reader_class == NONE || value::instance_class_value(reader) != Some(cache.reader_class)
    {
        return None;
    }
    let mut out = [None; 12];
    value::instance_get_attrs(reader, &READER_ATTR_NAMES, &mut out);
    // An instance attribute shadowing any stream hook or the public
    // `exception()` method means the generic Python path must run.
    if out[8].is_some() || out[9].is_some() || out[10].is_some() || out[11].is_some() {
        return None;
    }
    let (Some(waiter), Some(eof_value), Some(paused_value), Some(transport), Some(loop_value), Some(buffer)) =
        (out[0], out[1], out[2], out[3], out[4], out[5])
    else {
        return None;
    };
    if value::as_instance(buffer).is_some() || value::as_bytearray(buffer).is_none() {
        return None;
    }
    let eof = simple_truth(eof_value)?;
    let paused = simple_truth(paused_value)?;
    let exception = if require_exception {
        out[6]?
    } else {
        out[6].unwrap_or(NONE)
    };
    let limit = if require_limit {
        let limit_value = out[7]?;
        value::as_integer(limit_value)?
    } else {
        value::as_integer(out[7].unwrap_or(NONE)).unwrap_or(0)
    };
    Some(ReaderAttrs {
        waiter,
        eof,
        paused,
        transport,
        loop_value,
        buffer,
        exception,
        limit,
    })
}

/// Whether `loop.create_future()` resolves to the stock `BaseEventLoop`
/// implementation (`futures.Future(loop=self)`, the native Future class).
fn stock_loop_create_future(loop_value: i64, cache: &StreamFastCache) -> bool {
    if cache.base_loop_class == NONE {
        return false;
    }
    let Some(loop_class) = value::instance_class_value(loop_value) else {
        return false;
    };
    if value::instance_attr(loop_value, "create_future").is_some() {
        return false;
    }
    value::class_lookup_owner(loop_class, "create_future") == Some(cache.base_loop_class)
}

fn wait_creation_ok(reader: i64, cache: &StreamFastCache, func_name: i64) -> bool {
    if value::plain_str_data(func_name).is_none() {
        return false;
    }
    let Some(attrs) = fetch_reader_attrs(reader, cache, false, false) else {
        return false;
    };
    stock_loop_create_future(attrs.loop_value, cache)
}

fn readexactly_creation_ok(reader: i64, cache: &StreamFastCache, n: i64) -> bool {
    if exact_int_value(n).is_none() || cache.incomplete_read_class == NONE {
        return false;
    }
    fetch_reader_attrs(reader, cache, true, true).is_some()
}

/// Performs the body of `StreamReader._wait_for_data` natively: validates the
/// wait state, resumes a paused transport, creates and awaits the waiter
/// future, and always clears `reader._waiter` on exit. Returns the awaited
/// future's result, or `NONE` with a pending exception.
fn perform_wait_for_data(
    roots: &future::StackRootGuard,
    reader: i64,
    func_name: &str,
    attrs: &ReaderAttrs,
) -> i64 {
    if attrs.waiter != NONE {
        let message = format!(
            "{func_name}() called while another coroutine is already waiting for incoming data"
        );
        return exc::raise_with_message(RUNTIME_ERROR, &message);
    }
    if attrs.eof {
        return exc::raise_with_message(ASSERTION_ERROR, "_wait_for_data after EOF");
    }
    roots.put(4, attrs.transport);
    if attrs.paused {
        value::instance_setattr_str(reader, "_paused", FALSE);
        let _ = call_named(attrs.transport, b"resume_reading", &[]);
        if exc::pending() {
            return NONE;
        }
    }
    roots.put(5, attrs.loop_value);
    let class = future::future_class();
    if class == NONE || exc::pending() {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(RUNTIME_ERROR, "could not create Future");
    }
    roots.put(7, class);
    let fut = value::instance_new(class);
    if fut == NONE || exc::pending() {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(RUNTIME_ERROR, "could not create Future");
    }
    roots.put(6, fut);
    let _ = future::future_init_internal(fut, attrs.loop_value);
    if exc::pending() {
        return NONE;
    }
    value::instance_setattr_str(reader, "_waiter", fut);
    let _ = future::future_blocking_set(fut, TRUE);
    if exc::pending() {
        value::instance_setattr_str(reader, "_waiter", NONE);
        return NONE;
    }
    let _ = fiber::await_yield(fut);
    // Python's `finally: self._waiter = None` runs for both normal completion
    // and an injected cancellation/exception.
    value::instance_setattr_str(reader, "_waiter", NONE);
    if exc::pending() {
        return NONE;
    }
    let outcome = future::future_get_result_internal(fut);
    if exc::pending() {
        return NONE;
    }
    roots.put(8, outcome);
    outcome
}

fn stream_wait_fallback(
    obj: i64,
    reader: i64,
    func_name: i64,
    roots: &future::StackRootGuard,
) -> i64 {
    let coro = call_named(reader, b"_wait_for_data_slow", &[func_name]);
    if exc::pending() {
        set_awaitable_state(obj, 2);
        return NONE;
    }
    roots.put(9, coro);
    let outcome = fiber::await_value(coro);
    if exc::pending() {
        set_awaitable_state(obj, 2);
        return NONE;
    }
    roots.put(8, outcome);
    set_awaitable_state(obj, 2);
    outcome
}

pub(crate) fn await_stream_wait(obj: i64) -> i64 {
    let mut slots = [NONE; 12];
    slots[0] = obj;
    let roots = future::StackRootGuard::push(&slots);
    let state = awaitable_state(obj);
    if state != 0 {
        return raise_reuse_error();
    }
    set_awaitable_state(obj, 1);
    let mut out = [None, None];
    value::instance_get_attrs(obj, &["reader", "func_name"], &mut out);
    let reader = out[0].unwrap_or(NONE);
    let func_name = out[1].unwrap_or(NONE);
    roots.put(1, reader);
    roots.put(2, func_name);
    let func_text = if value::plain_str_data(func_name).is_some() {
        value::as_str(func_name)
    } else {
        None
    };
    let Some(func_text) = func_text else {
        return stream_wait_fallback(obj, reader, func_name, &roots);
    };
    let cache = stream_cache();
    let Some(attrs) = fetch_reader_attrs(reader, &cache, false, false) else {
        return stream_wait_fallback(obj, reader, func_name, &roots);
    };
    if !stock_loop_create_future(attrs.loop_value, &cache) {
        return stream_wait_fallback(obj, reader, func_name, &roots);
    }
    roots.put(3, attrs.buffer);
    let outcome = perform_wait_for_data(&roots, reader, func_text, &attrs);
    if exc::pending() {
        set_awaitable_state(obj, 2);
        return NONE;
    }
    roots.put(8, outcome);
    set_awaitable_state(obj, 2);
    outcome
}

fn read_exactly_fallback(
    obj: i64,
    reader: i64,
    n_value: i64,
    roots: &future::StackRootGuard,
) -> i64 {
    let coro = call_named(reader, b"_readexactly_slow", &[n_value]);
    if exc::pending() {
        set_awaitable_state(obj, 2);
        return NONE;
    }
    roots.put(9, coro);
    let outcome = fiber::await_value(coro);
    if exc::pending() {
        set_awaitable_state(obj, 2);
        return NONE;
    }
    roots.put(8, outcome);
    set_awaitable_state(obj, 2);
    outcome
}

pub(crate) fn await_read_exactly(obj: i64) -> i64 {
    let mut slots = [NONE; 12];
    slots[0] = obj;
    let roots = future::StackRootGuard::push(&slots);
    let state = awaitable_state(obj);
    if state != 0 {
        return raise_reuse_error();
    }
    set_awaitable_state(obj, 1);
    let mut out = [None, None];
    value::instance_get_attrs(obj, &["reader", "n"], &mut out);
    let reader = out[0].unwrap_or(NONE);
    let n_value = out[1].unwrap_or(NONE);
    roots.put(1, reader);
    roots.put(2, n_value);
    let Some(n_int) = exact_int_value(n_value) else {
        return read_exactly_fallback(obj, reader, n_value, &roots);
    };
    let cache = stream_cache();
    let Some(mut attrs) = fetch_reader_attrs(reader, &cache, true, true) else {
        return read_exactly_fallback(obj, reader, n_value, &roots);
    };
    roots.put(3, attrs.buffer);
    roots.put(4, attrs.transport);
    roots.put(5, attrs.loop_value);
    roots.put(6, attrs.waiter);
    roots.put(7, cache.incomplete_read_class);
    if n_int < 0 {
        set_awaitable_state(obj, 2);
        return exc::raise_with_message(
            VALUE_ERROR,
            "readexactly size can not be less than zero",
        );
    }
    if attrs.exception != NONE {
        roots.put(10, attrs.exception);
        set_awaitable_state(obj, 2);
        let _ = exc::raise_value(attrs.exception);
        return NONE;
    }
    if n_int == 0 {
        let empty = value::bytes_new(Vec::new());
        roots.put(8, empty);
        set_awaitable_state(obj, 2);
        return empty;
    }
    let n_usize = match usize::try_from(n_int) {
        Ok(value) => value,
        Err(_) => return read_exactly_fallback(obj, reader, n_value, &roots),
    };
    let n_wide = i128::from(n_int);
    loop {
        roots.put(3, attrs.buffer);
        roots.put(4, attrs.transport);
        roots.put(5, attrs.loop_value);
        roots.put(6, attrs.waiter);
        let buffer_len = match value::as_bytearray(attrs.buffer) {
            Some(bytes) if value::as_instance(attrs.buffer).is_none() => bytes.len(),
            _ => return read_exactly_fallback(obj, reader, n_value, &roots),
        };
        if (buffer_len as i128) >= n_wide {
            let equal = buffer_len == n_usize;
            let payload = {
                let Some(bytes) = value::as_bytearray(attrs.buffer) else {
                    return read_exactly_fallback(obj, reader, n_value, &roots);
                };
                if equal {
                    bytes.clone()
                } else {
                    bytes[..n_usize].to_vec()
                }
            };
            let data = value::bytes_new(payload);
            roots.put(8, data);
            let Some(bytes) = value::bytearray_bytes_mut(attrs.buffer) else {
                return read_exactly_fallback(obj, reader, n_value, &roots);
            };
            if equal {
                bytes.clear();
            } else {
                bytes.drain(..n_usize);
            }
            let remaining = buffer_len - n_usize;
            if attrs.paused && (remaining as i128) <= i128::from(attrs.limit) {
                value::instance_setattr_str(reader, "_paused", FALSE);
                roots.put(4, attrs.transport);
                let _ = call_named(attrs.transport, b"resume_reading", &[]);
                if exc::pending() {
                    set_awaitable_state(obj, 2);
                    return NONE;
                }
            }
            set_awaitable_state(obj, 2);
            return data;
        }
        if attrs.eof {
            if cache.incomplete_read_class == NONE {
                return read_exactly_fallback(obj, reader, n_value, &roots);
            }
            let partial_bytes = {
                let Some(bytes) = value::as_bytearray(attrs.buffer) else {
                    return read_exactly_fallback(obj, reader, n_value, &roots);
                };
                bytes.clone()
            };
            let partial = value::bytes_new(partial_bytes);
            roots.put(10, partial);
            if let Some(bytes) = value::bytearray_bytes_mut(attrs.buffer) {
                bytes.clear();
            }
            roots.put(7, cache.incomplete_read_class);
            let args = [partial, n_value];
            let error = crate::builtins::call(cache.incomplete_read_class, 2, args.as_ptr());
            if exc::pending() {
                set_awaitable_state(obj, 2);
                return NONE;
            }
            roots.put(8, error);
            set_awaitable_state(obj, 2);
            let _ = exc::raise_value(error);
            return NONE;
        }
        if !stock_loop_create_future(attrs.loop_value, &cache) {
            return read_exactly_fallback(obj, reader, n_value, &roots);
        }
        let _ = perform_wait_for_data(&roots, reader, "readexactly", &attrs);
        if exc::pending() {
            set_awaitable_state(obj, 2);
            return NONE;
        }
        let Some(next) = fetch_reader_attrs(reader, &cache, false, true) else {
            return read_exactly_fallback(obj, reader, n_value, &roots);
        };
        attrs = next;
    }
}

/// Natively completes an immediate awaitable (the stateless `drain()` fast
/// path). No state is stored on the singleton.
pub(crate) fn await_immediate(_obj: i64) -> i64 {
    NONE
}

fn positional_parameter(name: &str) -> value::ParamMeta {
    value::ParamMeta {
        name: name.to_string(),
        kind: hydro_ir::ParamKind::Positional,
        default: None,
    }
}

pub(crate) fn stream_wait_data_function() -> i64 {
    if let Some(cached) = globals::registry_get(STREAM_WAIT_DATA_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_stream_wait_data", 2);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("reader"),
            positional_parameter("func_name"),
        ],
    );
    value::function_set_full_entry(function, stream_wait_data_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(STREAM_WAIT_DATA_FN_KEY, function);
    function
}

extern "C" fn stream_wait_data_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has two positional slots.
    let reader = unsafe { *argv };
    let func_name = unsafe { *argv.add(1) };
    let cache = stream_cache();
    if cache.wait_class == NONE || !wait_creation_ok(reader, &cache, func_name) {
        return NONE;
    }
    let mut slots = [NONE; 4];
    slots[0] = reader;
    slots[1] = func_name;
    let roots = future::StackRootGuard::push(&slots);
    let obj = value::instance_new(cache.wait_class);
    if obj == NONE || exc::pending() {
        return NONE;
    }
    roots.put(2, obj);
    value::instance_set_attrs_str(
        obj,
        &[
            ("reader", reader),
            ("func_name", func_name),
            ("_state", crate::ops::int_result(0)),
            ("_inner", NONE),
        ],
    );
    if exc::pending() {
        return NONE;
    }
    obj
}

pub(crate) fn stream_readexactly_function() -> i64 {
    if let Some(cached) = globals::registry_get(STREAM_READEXACTLY_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_stream_readexactly", 2);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("reader"),
            positional_parameter("n"),
        ],
    );
    value::function_set_full_entry(function, stream_readexactly_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(STREAM_READEXACTLY_FN_KEY, function);
    function
}

extern "C" fn stream_readexactly_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has two positional slots.
    let reader = unsafe { *argv };
    let n = unsafe { *argv.add(1) };
    let cache = stream_cache();
    if cache.readexactly_class == NONE || !readexactly_creation_ok(reader, &cache, n) {
        return NONE;
    }
    let mut slots = [NONE; 4];
    slots[0] = reader;
    slots[1] = n;
    let roots = future::StackRootGuard::push(&slots);
    let obj = value::instance_new(cache.readexactly_class);
    if obj == NONE || exc::pending() {
        return NONE;
    }
    roots.put(2, obj);
    value::instance_set_attrs_str(
        obj,
        &[
            ("reader", reader),
            ("n", n),
            ("_state", crate::ops::int_result(0)),
            ("_inner", NONE),
        ],
    );
    if exc::pending() {
        return NONE;
    }
    obj
}

pub(crate) fn stream_drain_ready_function() -> i64 {
    if let Some(cached) = globals::registry_get(STREAM_DRAIN_READY_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_stream_drain_ready", 1);
    value::function_set_signature(function, vec![positional_parameter("writer")]);
    value::function_set_full_entry(function, stream_drain_ready_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(STREAM_DRAIN_READY_FN_KEY, function);
    function
}

extern "C" fn stream_drain_ready_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has one positional slot.
    let writer = unsafe { *argv };
    let cache = stream_cache();
    if cache.writer_class == NONE || value::instance_class_value(writer) != Some(cache.writer_class)
    {
        return FALSE;
    }
    let mut out = [None; 3];
    value::instance_get_attrs(writer, &["_reader", "_transport", "_protocol"], &mut out);
    let (Some(reader), Some(transport), Some(protocol)) = (out[0], out[1], out[2]) else {
        return FALSE;
    };
    if reader != NONE {
        if cache.reader_class == NONE
            || value::instance_class_value(reader) != Some(cache.reader_class)
        {
            return FALSE;
        }
        if value::instance_attr(reader, "exception").is_some() {
            return FALSE;
        }
        let Some(exception_value) = value::instance_attr(reader, "_exception") else {
            return FALSE;
        };
        if exception_value != NONE {
            return FALSE;
        }
    }
    if cache.protocol_class == NONE
        || value::instance_class_value(protocol) != Some(cache.protocol_class)
    {
        return FALSE;
    }
    if value::instance_attr(protocol, "_drain_helper").is_some() {
        return FALSE;
    }
    let Some(connection_lost) = value::instance_attr(protocol, "_connection_lost") else {
        return FALSE;
    };
    if simple_truth(connection_lost) != Some(false) {
        return FALSE;
    }
    let Some(paused) = value::instance_attr(protocol, "_paused") else {
        return FALSE;
    };
    if simple_truth(paused) != Some(false) {
        return FALSE;
    }
    if cache.transport_class == NONE
        || value::instance_class_value(transport) != Some(cache.transport_class)
    {
        return FALSE;
    }
    if value::instance_attr(transport, "is_closing").is_some() {
        return FALSE;
    }
    let Some(closing) = value::instance_attr(transport, "_closing") else {
        return FALSE;
    };
    if simple_truth(closing) != Some(false) {
        return FALSE;
    }
    TRUE
}

pub(crate) fn stream_writer_write_function() -> i64 {
    if let Some(cached) = globals::registry_get(STREAM_WRITER_WRITE_FN_KEY) {
        return cached;
    }
    let function = value::native_function_new("_asyncio", "_hydro_stream_writer_write", 2);
    value::function_set_signature(
        function,
        vec![
            positional_parameter("writer"),
            positional_parameter("data"),
        ],
    );
    value::function_set_full_entry(function, stream_writer_write_entry as *const () as usize);
    heap::add_thread_root(function);
    globals::registry_set(STREAM_WRITER_WRITE_FN_KEY, function);
    function
}

extern "C" fn stream_writer_write_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature has two positional slots.
    let writer = unsafe { *argv };
    let data = unsafe { *argv.add(1) };
    let cache = stream_cache();
    if cache.writer_class == NONE || value::instance_class_value(writer) != Some(cache.writer_class)
    {
        return FALSE;
    }
    let Some(transport) = value::instance_attr(writer, "_transport") else {
        return FALSE;
    };
    let mut slots = [NONE; 3];
    slots[0] = writer;
    slots[1] = data;
    slots[2] = transport;
    let _roots = future::StackRootGuard::push(&slots);
    let args = [transport, data];
    let handled = super::transport_write_entry(args.as_ptr());
    if handled == TRUE || exc::pending() {
        TRUE
    } else {
        FALSE
    }
}
