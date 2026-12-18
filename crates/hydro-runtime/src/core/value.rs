//! Tagged value representation and heap object layout (ARCHITECTURE §3.1).
//!
//! All runtime values are `i64`. The low three bits select the representation:
//!
//! | bits  | meaning                                                |
//! |-------|--------------------------------------------------------|
//! | `000` | immediate `int`, value is `v >> 3` (arithmetic shift)   |
//! | `001` | immediate special: `None = 1`, `False = 9`, `True = 17` |
//! | `010` | heap pointer: `ptr = v & !7`, points at [`HydroObj`]      |
//!
//! Heap objects carry a `kind: u32` header and live in a slab cell owned by
//! the collector ([`crate::heap::allocate`], ARCHITECTURE §7); a reference
//! stays valid while the object is reachable from runtime roots. Scalars and
//! tuples are immutable; lists and dicts are mutated in place by item
//! assignment and iterators advance in place.
//! After `_thread.start_new_thread` the heap is process-wide and values are
//! visible to every thread; there is no GIL, so concurrent mutation of the
//! same list/dict requires a user lock.

use std::alloc::Layout;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hasher as _;
use std::ops::{Deref, DerefMut, Index, IndexMut};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU64, AtomicU8, AtomicUsize};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use num_bigint::{BigInt, Sign};
use num_traits::{FromPrimitive, ToPrimitive};

use hydro_ir::{MethodKind, ParamKind};

use crate::container::{DictData, SetData};
use crate::exc::ExcData;

/// Mask selecting the representation bits of a tagged value.
pub(crate) const TAG_MASK: i64 = 0b111;
pub(crate) const TAG_INT: i64 = 0b000;
pub(crate) const TAG_SPECIAL: i64 = 0b001;
pub(crate) const TAG_HEAP: i64 = 0b010;

/// Immediate singletons (payload `0/1/2`).
pub(crate) const NONE: i64 = 1;
pub(crate) const FALSE: i64 = 9;
pub(crate) const TRUE: i64 = 17;
/// Python's `NotImplemented` singleton (reserved special payload 3). Codegen
/// materialises it for the `NotImplemented` constant; it is deliberately not a
/// distinct type (`type_name` reports `NotImplementedType`) and the equality
/// protocol does not treat it specially.
pub(crate) const NOT_IMPLEMENTED: i64 = 25;
/// Python's `...` singleton (reserved special payload 4). Codegen materialises
/// it for the `Ellipsis` constant and `Const::Ellipsis`; `type(...).__name__`
/// is `ellipsis` and `repr(...)` is `Ellipsis`.
pub(crate) const ELLIPSIS: i64 = 33;

/// Heap object kinds.
pub(crate) const KIND_STR: u32 = 0;
pub(crate) const KIND_FLOAT: u32 = 1;
pub(crate) const KIND_EXCEPTION: u32 = 2;
pub(crate) const KIND_LIST: u32 = 3;
pub(crate) const KIND_DICT: u32 = 4;
pub(crate) const KIND_ITER: u32 = 5;
pub(crate) const KIND_TUPLE: u32 = 6;
pub(crate) const KIND_SET: u32 = 7;
pub(crate) const KIND_RANGE: u32 = 8;
pub(crate) const KIND_FUNCTION: u32 = 9;
/// `_thread.allocate_lock()` / `threading.Lock` / `threading.RLock` object.
/// Holds no Hydro values.
pub(crate) const KIND_LOCK: u32 = 10;
/// `threading.Thread` object. Traces its `target` and `args`.
pub(crate) const KIND_THREAD: u32 = 11;
/// `threading.Event` object. Holds no Hydro values.
pub(crate) const KIND_EVENT: u32 = 12;
/// `queue.Queue` object. Traces every queued item.
pub(crate) const KIND_QUEUE: u32 = 13;
/// `multiprocessing.Process` object. Traces its `target` and `args`.
pub(crate) const KIND_PROCESS: u32 = 14;
/// `multiprocessing.Queue` object. Items travel as pickled bytes, so the
/// native object holds no Hydro children.
pub(crate) const KIND_MPQUEUE: u32 = 15;
/// `multiprocessing.Pool` object. Traces its per-worker task and result
/// queues; the worker pids and flags are plain native state.
pub(crate) const KIND_POOL: u32 = 16;
/// Text file object returned by `io.open`. Holds no Hydro values; the native
/// file handle is closed when the object is dropped.
pub(crate) const KIND_FILE: u32 = 17;
/// Parsed-snapshot `csv.reader`/`csv.DictReader`. Holds Python strings, not
/// tagged values.
pub(crate) const KIND_CSVREADER: u32 = 18;
/// `csv.writer`/`csv.DictWriter`; holds the tagged target file as a GC edge.
pub(crate) const KIND_CSVWRITER: u32 = 19;
/// Immutable `bytes` object. Holds no Hydro values.
pub(crate) const KIND_BYTES: u32 = 20;
/// `random.Random` generator object. Holds no Hydro values; its PRNG state is
/// native and mutex-protected.
pub(crate) const KIND_RANDOM: u32 = 21;
/// `pathlib.Path` object. Holds a single native path string, no Hydro values.
pub(crate) const KIND_PATH: u32 = 22;
/// `argparse.ArgumentParser`. Traces its option conversion functions,
/// defaults and choices.
pub(crate) const KIND_ARG_PARSER: u32 = 23;
/// `argparse.Namespace`. Traces every attribute value.
pub(crate) const KIND_NAMESPACE: u32 = 24;
/// `collections.defaultdict`. Traces its factory and every pair.
pub(crate) const KIND_DEFAULTDICT: u32 = 25;
/// Compiled `re.Pattern`; holds native regex state, no Hydro values.
pub(crate) const KIND_PATTERN: u32 = 26;
/// `re.Match`; holds the searched text and capture positions, no Hydro values.
pub(crate) const KIND_MATCH: u32 = 27;
/// Blocking TCP `socket` object. Holds native state only, no Hydro values; the
/// descriptor is closed when the object is dropped.
pub(crate) const KIND_SOCKET: u32 = 28;
/// Class object created by `hydro_class_new`/`hydro_class_new_multi`. Traces
/// its bases, its C3 linearization, its metaclass, every method value, every
/// frozen class attribute and the post-creation overlay. The class body
/// namespace is frozen; runtime assignment writes the traced overlay.
pub(crate) const KIND_CLASS: u32 = 29;
/// Instance of a class. Traces its class and every instance attribute.
pub(crate) const KIND_INSTANCE: u32 = 30;
/// Stackful generator/coroutine fiber. Traces its arguments and result; the
/// suspended stack is registered as a separate GC root.
pub(crate) const KIND_FIBER: u32 = 31;
/// Function obtained from a CPython limited-API extension module. Stores the
/// shim's module handle and method id plus the Python attribute name; it has
/// no Hydro children.
pub(crate) const KIND_EXT_FUNCTION: u32 = 32;
/// Opaque pointer capsule obtained through the CPython C API. Holds a native
/// pointer and an optional name; it has no Hydro children, and its destructor
/// is never called in this slice.
pub(crate) const KIND_CAPSULE: u32 = 33;
/// Module value materialised by `hydro_module_value`; stores only its name and
/// has no Hydro children.
pub(crate) const KIND_MODULE: u32 = 34;
/// Native text stream over a process file descriptor (`sys.stdout`,
/// `sys.stderr`). Holds only the descriptor number, so it has no Hydro children.
pub(crate) const KIND_STD_STREAM: u32 = 35;
/// Arbitrary-precision Python `int` outside the tagged-immediate range. The
/// payload is immutable and holds no Hydro values.
pub(crate) const KIND_BIGINT: u32 = 36;
/// Mutable binding shared between a function and its nested closures
/// (`nonlocal`). Traces the single value it currently holds.
pub(crate) const KIND_CELL: u32 = 37;
/// Mutable string accumulator created by the frontend's string-accumulator
/// pass (`hydro_str_builder_new`). Internal to generated code: it never escapes
/// to user code, and `hydro_str_builder_finish` turns it into a normal `str`.
/// Holds native text only, plus the value of a defensive non-string
/// concatenation as a traced edge.
pub(crate) const KIND_STR_BUILDER: u32 = 38;
/// PEP 750 template string value (`Template`). Holds the ordered constant
/// strings and interpolation objects; both are GC edges.
pub(crate) const KIND_TEMPLATE: u32 = 39;
/// One PEP 750 `{...}` interpolation (`Interpolation`). Traces its value and
/// its format-spec string.
pub(crate) const KIND_INTERPOLATION: u32 = 40;
/// Mutable byte sequence (`bytearray`). Holds native bytes only.
pub(crate) const KIND_BYTEARRAY: u32 = 41;
/// Buffer view (`memoryview`) over a `bytes`/`bytearray` exporter. The exporter
/// is a traced GC edge; reads and writes go through it, so a view is live.
pub(crate) const KIND_MEMORYVIEW: u32 = 42;
/// A live `dict.keys()`/`dict.values()`/`dict.items()` view. The dict is a
/// traced GC edge and every operation observes its current contents.
pub(crate) const KIND_DICT_VIEW: u32 = 43;
/// `super(C, obj)` proxy. Both the starting class and the receiver are traced.
pub(crate) const KIND_SUPER: u32 = 44;
/// Instance of a user class that derives from a native exception class. Holds
/// the class value (identity for `type`/`isinstance`) and the native
/// `ExcData` payload the exception machinery operates on.
pub(crate) const KIND_EXC_INSTANCE: u32 = 45;
/// `classmethod`/`staticmethod`/`property` descriptor value, or the
/// `type.__annotations__` getset descriptor. Wraps any callable or class
/// value; the wrapped value and the optional property setter/deleter are
/// traced GC edges.
pub(crate) const KIND_DESCRIPTOR: u32 = 46;
/// Opaque handle to an extension-owned object or type object. The payload owns
/// one CPython reference, released when the collector drops the heap object;
/// it has no Hydro children.
pub(crate) const KIND_EXT_OBJECT: u32 = 47;
/// Reified Python call frame (`sys._getframe`, `inspect.currentframe`). The
/// payload owns the shared activation record; its locals binding reads the
/// activation's registered GC slot array while the activation is running and
/// a snapshot afterwards.
pub(crate) const KIND_FRAME: u32 = 48;
/// Code object attached to a frame (`frame.f_code`). Holds the immutable
/// name/file/line/varname metadata of one generated function.
pub(crate) const KIND_CODE: u32 = 49;
/// POSIX semaphore/lock (`_multiprocessing.SemLock`). Holds native atomics and
/// an OS semaphore handle; no Hydro GC edges.
pub(crate) const KIND_SEMLOCK: u32 = 50;
/// `collections.deque`; holds the live items in a mutable native state. The
/// state object is a graph-locked mutable container and traces its live items.
pub(crate) const KIND_DEQUE: u32 = 51;
/// `functools._lru_cache_wrapper`; holds the cache dict, intrusive LRU nodes
/// and counters. The state is a graph-locked mutable object and traces its
/// cached keys, values and wrapped callable.
pub(crate) const KIND_LRU_CACHE: u32 = 52;
/// `io.BytesIO`/`io.StringIO` native buffer state; holds only native bytes or
/// text and the cursor, with no Hydro GC edges.
pub(crate) const KIND_MEMIO: u32 = 53;
/// Native `complex` value; holds two `f64` components and no Hydro children.
pub(crate) const KIND_COMPLEX: u32 = 54;

/// Payload of a native `complex` value ([`KIND_COMPLEX`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ComplexData {
    pub(crate) real: f64,
    pub(crate) imag: f64,
}

/// Function flag: created by `async def`, a call produces a coroutine.
pub(crate) const FUNCTION_FLAG_ASYNC: u32 = 1;
/// Function flag: contains `yield`, a call produces a generator.
pub(crate) const FUNCTION_FLAG_GENERATOR: u32 = 2;
/// Function flag: the wrapper has a dynamic signature (`*args`, `**kwargs` or
/// keyword-only parameters). Its argument buffer starts with the tagged total
/// count, followed by the captured values and the caller's positional
/// arguments; the wrapper binds defaults, the `*args` list and the `**kwargs`
/// dict before calling the concrete function.
pub(crate) const FUNCTION_FLAG_VARARGS: u32 = 4;
/// Function flag: at least one parameter default is only known when the
/// function value is created (`def f(x=expr)` where `expr` is not a literal).
/// The generated wrapper can only embed literal `Const` defaults, so a plain
/// call must route through the runtime binder, which applies the defaults
/// stored in the attached signature (the evaluated `default_expr` results).
pub(crate) const FUNCTION_FLAG_DYNAMIC_DEFAULTS: u32 = 8;
/// Function flag: [`FunctionObj::signature`] carries the complete parameter
/// metadata, including an empty parameter list. A generated zero-argument
/// wrapper has an empty signature vector that is still authoritative, so
/// callers such as `inspect.signature` must not treat it as "no metadata".
pub(crate) const FUNCTION_FLAG_HAS_SIGNATURE: u32 = 16;
/// Function flag: the signature has at least one user-visible keyword-only
/// parameter (hidden closure-capture slots do not count).
pub(crate) const FUNCTION_FLAG_HAS_VISIBLE_KWONLY: u32 = 32;
/// Function flag: at least one user-visible keyword-only parameter has no
/// effective default under the current `__kwdefaults__` state.
pub(crate) const FUNCTION_FLAG_REQUIRED_KWONLY: u32 = 64;
/// Function flag: the signature consists entirely of positional parameters
/// (an authoritative empty signature also qualifies). Captures and keyword-only
/// slots disqualify it.
pub(crate) const FUNCTION_FLAG_PLAIN_POSITIONAL: u32 = 128;
/// Function flag: the signature fits the stack slot binder (at most 16
/// parameters, all positional/positional-only or hidden capture slots).
pub(crate) const FUNCTION_FLAG_SLOT_BINDABLE: u32 = 256;
/// Function flag: the body carries captured values.
pub(crate) const FUNCTION_FLAG_HAS_CAPTURES: u32 = 512;
/// Function flag: the signature has a `*args` parameter.
pub(crate) const FUNCTION_FLAG_HAS_VARARG: u32 = 1024;
/// Function flag: the signature has a `**kwargs` parameter.
pub(crate) const FUNCTION_FLAG_HAS_KWARG: u32 = 2048;
/// Bit offset of the visible parameter count packed into `FunctionObj::flags`.
/// Only meaningful together with [`FUNCTION_FLAG_SLOT_BINDABLE`] (counts fit
/// in 8 bits) or as an upper bound for longer signatures.
pub(crate) const FUNCTION_FLAG_VISIBLE_COUNT_SHIFT: u32 = 16;
/// Mask of the packed visible parameter count in `FunctionObj::flags`.
pub(crate) const FUNCTION_FLAG_VISIBLE_COUNT_MASK: u32 = 0xff << FUNCTION_FLAG_VISIBLE_COUNT_SHIFT;

/// Largest integer representable in a tagged immediate (`2^60 - 1`).
pub(crate) const MAX_INT: i64 = i64::MAX >> 3;
/// Smallest integer representable in a tagged immediate (`-2^60`).
pub(crate) const MIN_INT: i64 = i64::MIN >> 3;

/// Fixed-size heap object header.
///
/// The collector tracks only this header: `kind` selects the payload type,
/// `marked` is the collector colour and `class` is the payload allocator's
/// size class (`0` means a large system allocation, `1..=N` index
/// [`crate::heap`]'s size-class table). The payload itself lives in a
/// separate block owned by the same pool and is reached through
/// [`HydroObj::data_ref`] / [`HydroObj::data_mut`], which dispatch on `kind`.
///
/// `#[repr(C)]` keeps `kind` at offset 0; the header is exactly 16 bytes and
/// the header slabs are 16-byte aligned, so tagged heap pointers are always
/// 8-byte aligned and the low three tag bits stay free. Payload alignment is
/// at least 8 and satisfies `align_of::<T>()` for the concrete payload type.
#[repr(C)]
pub(crate) struct HydroObj {
    pub(crate) kind: u32,
    /// Collector colour, owned by [`crate::heap`]: `WHITE` (0, not yet
    /// reached), `GREY` (1, queued for tracing) or `BLACK` (2, traced).
    pub(crate) marked: AtomicU8,
    /// Payload size class selected at allocation (`0` = large fallback).
    pub(crate) class: u8,
    /// Fast-view flags: bit 0 is set for an ASCII `str` (see the cached
    /// fields below). Kept beside `class` in the header's existing padding so
    /// the field offsets stay stable for codegen.
    pub(crate) fast_flags: u8,
    pub(crate) _pad: u8,
    /// Payload block; the concrete type is determined by `kind`.
    pub(crate) data: *mut u8,
    /// Codegen fast-view cache: for `KIND_LIST`, the element buffer pointer
    /// (`Vec::as_ptr`); for `KIND_STR`, the UTF-8 byte pointer. Codegen loads
    /// these fields directly with guarded fast paths; the runtime refreshes
    /// them whenever a list's vector can move (all mutations go through
    /// [`list_items_mut`]), and strings are immutable after allocation.
    pub(crate) fast_ptr: *mut u8,
    /// For `KIND_LIST`, the element count; for `KIND_STR`, the UTF-8 byte
    /// length. Kept in sync with the payload by the same rules as `fast_ptr`.
    pub(crate) fast_len: usize,
    /// For `KIND_STR`, the Unicode code-point count; for `KIND_LIST`, the
    /// vector capacity (diagnostic only for codegen).
    pub(crate) fast_aux: usize,
}

const _: () = assert!(std::mem::size_of::<HydroObj>() == 40);
const _: () = assert!(std::mem::offset_of!(HydroObj, data) == 8);
const _: () = assert!(std::mem::offset_of!(HydroObj, fast_ptr) == 16);
const _: () = assert!(std::mem::offset_of!(HydroObj, fast_len) == 24);
const _: () = assert!(std::mem::offset_of!(HydroObj, fast_aux) == 32);
const _: () = assert!(std::mem::offset_of!(HydroObj, kind) == 0);
const _: () = assert!(std::mem::offset_of!(HydroObj, fast_flags) == 6);

/// Mutable state of a runtime iterator.
///
/// For an ordinary iterator `target` is the tagged iterable and `index` is the
/// next position to yield; it belongs to one `for` loop. A callable iterator
/// (`iter(callable, sentinel)`) instead stores the `(callable, sentinel)`
/// tuple in `target`, so the collector reaches both values through the normal
/// iterator edge, and sets `from_callable`. A lazy `filter(predicate,
/// iterable)` iterator stores `(predicate, source)` in `target` and sets
/// `from_filter`; the source is itself an iterator.
pub(crate) struct IterState {
    pub(crate) target: i64,
    /// Next position to yield. `u128` so a range iterator can be moved past
    /// `2^64` members through `__setstate__` (`iter(range(-2**65, 20, 2))`
    /// positioned at `2**64 + 7`), matching CPython's arbitrary-precision
    /// `longrangeiter` positions; ordinary containers cannot get this far.
    pub(crate) index: u128,
    /// True for `iter(callable, sentinel)`.
    pub(crate) from_callable: bool,
    /// True for the lazy iterator returned by `filter`.
    pub(crate) from_filter: bool,
    /// Set once a callable iterator produced the sentinel; later `next` calls
    /// report exhaustion without invoking the callable again.
    pub(crate) exhausted: bool,
    /// Which temporarily-immutable container the iterator walks: `0` for an
    /// ordinary iterator, otherwise the tracked kind selected by
    /// `core::iter` (`1` dict, `2` set, `3` deque, `4` reversed deque).
    pub(crate) mutation_kind: usize,
    /// Container length when a tracked iterator was created; a later size
    /// change makes the next step raise `RuntimeError` like CPython.
    pub(crate) expected_len: usize,
    /// Length of the target when it is dict-like, `usize::MAX` otherwise.
    /// Snapshot taken at iterator creation for fail-fast mutation checks.
    pub(crate) dict_len: usize,
    /// Mutation epoch of the target when it is dict-like, `0` when untracked.
    pub(crate) dict_epoch: u64,
}

/// Return expression of a tiny function compiled by the runtime `exec`
/// subset.
///
/// The supported expressions are the ones `typing_inspection` generates:
/// an identity check, either of two identity checks, an `isinstance` check
/// against a cached type (or tuple of types), and the literal `False`.
#[derive(Clone)]
pub(crate) enum ExecCheck {
    /// `PARAM is NAME`
    Identity { name: String },
    /// `PARAM is FIRST or PARAM is SECOND`
    IdentityEither { first: String, second: String },
    /// `isinstance(PARAM, NAME)`
    IsInstance { name: String },
    /// `raise VALUE from CAUSE` (the bounded `six.raise_from` factory).
    RaiseFrom,
    /// `False`
    AlwaysFalse,
}

/// What a function value refers to.
#[derive(Clone)]
pub(crate) enum FunctionBody {
    /// Address of a generated `extern "C"` entry point plus the values
    /// captured when a nested function was defined. The wrapper receives
    /// `captures + arguments`, in that order.
    Wrapper { entry: usize, captures: Vec<i64> },
    /// Native implementation from one of the `hydro_ir::stdlib` modules.
    Native {
        module: &'static str,
        name: &'static str,
    },
    /// A Python builtin referenced as a value (`f = int`).
    Builtin(hydro_ir::Builtin),
    /// `operator.attrgetter`: reads one attribute per stored name and returns
    /// the value, or a tuple when several names were given. Names are plain
    /// Rust strings, so the body owns no Hydro values.
    AttributeGetter { names: Vec<String> },
    /// `operator.itemgetter`: subscripts its argument with every stored key and
    /// returns the value, or a tuple when several keys were given. The keys
    /// are Hydro values and are traced as GC edges.
    ItemGetter { keys: Vec<i64> },
    /// `operator.methodcaller`: invokes the named method on its first
    /// argument, forwarding the stored and call-site arguments. The stored
    /// values are traced as GC edges.
    MethodCaller { name: String, args: Vec<i64> },
    /// `functools.partial`: calls `function` with `args` prepended to the
    /// arguments of each call and binds `keywords` by parameter name. The
    /// values of `args` and `keywords` are traced as GC edges.
    Partial {
        function: i64,
        args: Vec<i64>,
        keywords: Vec<(String, i64)>,
    },
    /// Native bound method (`obj.method` without a call). The receiver is a
    /// traced GC edge; keyword arguments are not supported by this value form.
    ///
    /// `function` snapshots the class function the attribute read resolved, so
    /// a later instance attribute of the same name does not change what an
    /// already-bound method calls (`m = obj.f; obj.f = other; m()` still calls
    /// the class `f`). [`NONE`] means the method is resolved by name when
    /// called, which is how native spellings and `classmethod`/`staticmethod`
    /// entries keep their dispatch.
    BoundMethod {
        receiver: i64,
        method: String,
        function: i64,
    },
    /// `_GeneratorContextManager.__call__(func)`: a decorator wrapper that
    /// enters the context manager, calls `function`, and exits it. Both the
    /// manager and the decorated function are traced GC edges.
    ContextFunction { manager: i64, function: i64 },
    /// Identity callable used by `functools.cache` and by the decorator value
    /// returned from `lru_cache`: returns its single argument. Holds no Hydro
    /// values.
    Identity,
    /// Interpreter-owned function body. `token` identifies the IR function in
    /// the interpreter's program registry and `captures` are the closure
    /// values (traced as GC edges). The runtime calls back into the
    /// interpreter through the dispatcher installed by `hydro-interp`.
    Host { token: u64, captures: Vec<i64> },
    /// Function exported by an HNA (`*.hna.so`) module. `module` is the
    /// process-wide registry id of [`crate::native`] and `index` the position
    /// in the descriptor's function array. The body owns no Hydro values: the
    /// registry keeps the module value and its constants rooted, and the call
    /// path roots the arguments for the duration of the foreign call.
    Hna { module: u64, index: u32 },
    /// Function compiled by the runtime `exec` subset: a single positional
    /// parameter and one of the [`ExecCheck`] expressions. Names in the
    /// expression resolve against `globals` and then `locals`; both mappings
    /// are traced as GC edges because the call needs them for the lifetime of
    /// the function.
    Exec {
        check: ExecCheck,
        globals: i64,
        locals: i64,
    },
}

/// A function value. For [`FunctionBody::Wrapper`] values `arity` is the exact
/// number of user-visible positional parameters (captured values are not
/// counted), or the minimum count when the wrapper has
/// [`FUNCTION_FLAG_VARARGS`] (the wrapper binds defaults, `*args` and
/// `**kwargs`). Native functions validate their arguments against the central
/// spec (`min_args..=max_args`) and store the upper bound here. Builtin values
/// store `usize::MAX` because they validate their own arity. Getters and
/// identity callables take exactly one argument; a partial stores the caller's
/// remaining count when its target is a generated wrapper. `name` is the
/// Python-visible name (`<lambda>` for anonymous functions). Wrapper functions
/// own their captured values, item getters own their keys and partials own the
/// target callable plus the bound arguments; exec-compiled functions own the
/// globals and locals mappings they resolve names against. The collector
/// traces those edges (see `gc::heap`). `metadata` holds the writable
/// attribute slots and the function's own `__dict__`, whose values are traced
/// as well.
#[derive(Clone)]
pub(crate) struct ParamMeta {
    pub(crate) name: String,
    pub(crate) kind: ParamKind,
    /// Default value for a positional/keyword-only slot, when the source
    /// default was a literal (or materialisable tuple literal).
    pub(crate) default: Option<i64>,
}

/// Metadata a function value exposes through attribute access.
///
/// CPython's function objects have writable `__name__`/`__qualname__`/
/// `__doc__`/`__module__`/`__annotations__` slots plus a `__dict__` holding
/// every other attribute; `functools.wraps` copies those. Hydro only retains
/// the definition name, so the remaining slots stay absent (`None`) until a
/// program assigns them: reading an absent slot is an `AttributeError`, never
/// a fabricated value.
///
/// The mutable state sits behind a mutex: `update_wrapper` can assign slots
/// while the collector marks the object, so the trace takes its snapshot under
/// the same lock the assignment path uses (the [`Attributes`] pattern).
pub(crate) struct FunctionMetadata {
    state: Mutex<FunctionMetadataState>,
    /// Mirrors `state.kwdefaults.is_some()` so callers can detect the common
    /// "never assigned" case without locking the metadata mutex.
    kwdefaults_present: AtomicBool,
}

/// Memoised answer for the class whose namespace owns a function under a given
/// method name. Only valid while the class epoch recorded with it is current.
struct DefiningClassCache {
    epoch: u64,
    owner: i64,
    method: String,
    class: Option<i64>,
}

pub(crate) struct FunctionMetadataState {
    /// Assigned `__name__`; `None` reports the definition name.
    pub(crate) name: Option<String>,
    /// Assigned `__qualname__`; `None` reports the definition name.
    pub(crate) qualname: Option<String>,
    /// Lexical `__qualname__` captured when the value was created. Unlike
    /// [`Self::qualname`] this is not a program assignment; it records the
    /// defining frame's scope so nested functions and local classes report
    /// CPython's `outer.<locals>.inner` form.
    pub(crate) definition_qualname: Option<String>,
    /// Cached `__name__` string object, so repeated reads are identical.
    pub(crate) name_value: Option<i64>,
    /// Cached `__qualname__` string object, so repeated reads are identical.
    pub(crate) qualname_value: Option<i64>,
    /// Assigned `__doc__`; `None` reports `None` like an undocumented
    /// function.
    pub(crate) doc: Option<i64>,
    /// Assigned `__module__`; absent because Hydro keeps no module
    /// provenance on function values.
    pub(crate) module: Option<i64>,
    /// Assigned `__annotations__`; absent because Hydro keeps no annotation
    /// payload on function values.
    pub(crate) annotations: Option<i64>,
    /// Assigned `__kwdefaults__`; `None` means the slot was never written and
    /// the signature's literal keyword-only defaults apply. `Some(NONE)` is a
    /// written `None` (every keyword-only parameter is required), otherwise
    /// the dictionary supplies defaults by parameter name.
    pub(crate) kwdefaults: Option<i64>,
    /// The function's `__dict__`, [`NONE`] until the first attribute is
    /// stored. The dictionary is a live object, so `f.__dict__[...] = value`
    /// and `f.__dict__.update(...)` behave like CPython's function dictionary.
    pub(crate) dict: i64,
    /// An assigned `__code__`. Code objects are immutable native metadata
    /// with no Hydro children; the value is also rooted when cached so the
    /// metadata slot (which the collector does not trace through this tuple)
    /// cannot be collected.
    pub(crate) code: Option<i64>,
    /// An assigned `__type_params__` tuple. Like [`Self::code`], the tuple is
    /// rooted when stored.
    pub(crate) type_params: Option<i64>,
    /// Memoised defining class for a bound method call. Boxed so the
    /// function value stays in the smaller size class when the cache is empty.
    defining_class: Option<Box<DefiningClassCache>>,
}

impl FunctionMetadata {
    /// Metadata for a function created while `name` is being defined: the
    /// defining scope (when there is one) is captured as the default
    /// `__qualname__`.
    fn with_definition(name: &str) -> FunctionMetadata {
        let metadata = FunctionMetadata::new();
        let qualified = definition_qualname(name);
        let mut state = metadata
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.definition_qualname = qualified;
        drop(state);
        metadata
    }

    pub(crate) fn new() -> FunctionMetadata {
        FunctionMetadata {
            state: Mutex::new(FunctionMetadataState {
                name: None,
                qualname: None,
                definition_qualname: None,
                name_value: None,
                qualname_value: None,
                doc: None,
                module: None,
                annotations: None,
                kwdefaults: None,
                dict: NONE,
                code: None,
                type_params: None,
                defining_class: None,
            }),
            kwdefaults_present: AtomicBool::new(false),
        }
    }

    /// Stores the assigned `__kwdefaults__` slot (or clears it), keeping the
    /// lock-free presence flag in sync. The caller holds the graph lock when
    /// the signature is updated alongside the slot.
    fn set_kwdefaults(&self, value: Option<i64>) {
        let mut state = self.lock();
        state.kwdefaults = value;
        self.kwdefaults_present
            .store(value.is_some(), std::sync::atomic::Ordering::Release);
    }

    /// The assigned `__kwdefaults__` slot without locking when it was never
    /// written (the common call-path case).
    fn kwdefaults_fast(&self) -> Option<i64> {
        if !self
            .kwdefaults_present
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        self.lock().kwdefaults
    }

    /// Locks the metadata, ignoring poisoning: a panic in user code must not
    /// make the function unusable.
    fn lock(&self) -> MutexGuard<'_, FunctionMetadataState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Copies the collector's GC edges: the values are read under the metadata
    /// lock, so a concurrent assignment cannot tear them.
    #[allow(clippy::type_complexity)]
    pub(crate) fn trace_edges(
        &self,
    ) -> (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    ) {
        let state = self.lock();
        (
            state.doc,
            state.module,
            state.annotations,
            state.kwdefaults,
            state.dict,
            state.name_value,
            state.qualname_value,
            state.defining_class.as_ref().and_then(|cache| cache.class),
        )
    }
}

impl Default for FunctionMetadata {
    fn default() -> FunctionMetadata {
        FunctionMetadata::new()
    }
}

/// Qualnames of class scopes created by the current program.
///
/// `__qualname__` needs to distinguish a class/method chain (`C.m`) from a
/// function chain (`outer.inner`, which CPython writes as
/// `outer.<locals>.inner`). The compiler keeps no such marker on a frame name,
/// so every class creation records its effective qualname here and function
/// creation consults the set when formatting its defining scope.
static CLASS_SCOPES: std::sync::LazyLock<Mutex<(u64, HashSet<String>)>> =
    std::sync::LazyLock::new(|| Mutex::new((0, HashSet::new())));

/// Runs `f` over the live class-scope set, dropping entries owned by a
/// previous heap generation (a fresh program run).
fn with_class_scopes<R>(f: impl FnOnce(&mut HashSet<String>) -> R) -> R {
    let mut guard = CLASS_SCOPES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let generation = crate::heap::generation();
    if guard.0 != generation {
        guard.0 = generation;
        guard.1.clear();
    }
    f(&mut guard.1)
}

/// Records the effective `__qualname__` of a newly created class.
pub(crate) fn record_class_scope(qualname: &str) {
    if qualname.is_empty() {
        return;
    }
    with_class_scopes(|scopes| {
        scopes.insert(qualname.to_string());
    });
}

/// Whether `scope` names a class or a class member path (`C`, `C.m`,
/// `Outer.Inner.method`).
fn scope_is_class_path(scope: &str) -> bool {
    with_class_scopes(|scopes| {
        scopes.iter().any(|class| {
            scope == class.as_str()
                || scope
                    .strip_prefix(class.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    })
}

/// Formats a defining frame scope as a CPython qualname prefix.
///
/// A class/method path is already fully qualified (`C.m`); a function chain
/// gains `<locals>` between its segments (`outer.<locals>.inner`).
fn qualify_scope(scope: &str) -> String {
    if scope.contains("<locals>") || scope_is_class_path(scope) {
        return scope.to_string();
    }
    let segments: Vec<&str> = scope
        .split('.')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() <= 1 {
        return scope.to_string();
    }
    segments.join(".<locals>.")
}

/// RAII scope for one executing Python function body.
///
/// The executing function value is both the innermost lexical scope (read by
/// nested `def`/`class` qualification) and a scoped GC root while its body
/// runs. Both live in the heap's thread-local scoped-root state, so entering
/// and leaving a call costs one TLS borrow instead of two separate
/// thread-locals.
pub(crate) struct CallScopeGuard {
    mark: usize,
    previous: i64,
}

impl Drop for CallScopeGuard {
    #[inline]
    fn drop(&mut self) {
        crate::heap::release_call_scope(self.mark, self.previous);
    }
}

/// Marks `function` as executing for the duration of its body, when it is a
/// Python-level body (a generated wrapper, interpreter function or the
/// runtime `exec` subset). Native callables need no lexical scope.
pub(crate) fn enter_call_scope(function: i64) -> Option<CallScopeGuard> {
    let executable = as_function(function).is_some_and(|function| {
        matches!(
            &function.body,
            FunctionBody::Wrapper { .. } | FunctionBody::Host { .. } | FunctionBody::Exec { .. }
        )
    });
    if !executable {
        return None;
    }
    Some(enter_call_scope_executable(function))
}

/// Pushes the call scope for a function value whose body is already known to
/// be Python-level (wrapper, interpreter function or exec subset). Avoids the
/// receiver/body re-check of [`enter_call_scope`] on hot call paths.
#[inline]
pub(crate) fn enter_call_scope_executable(function: i64) -> CallScopeGuard {
    let (mark, previous) = crate::heap::push_call_scope(function);
    CallScopeGuard { mark, previous }
}

/// The innermost executing Python function value on this thread.
#[inline]
fn current_call_scope() -> Option<i64> {
    crate::heap::current_call_scope()
}

/// The effective qualname of the Python function whose body is executing,
/// when that body is a real function scope.
///
/// The module body itself executes as a generated wrapper (or an interpreter
/// function) named `<module>`; that is not a lexically enclosing Python
/// function, so a module-level `def`/`class` must not be qualified against it
/// (`global_function.__qualname__ == "global_function"`). Exec-compiled bodies
/// likewise are not function scopes.
fn executing_definition_scope() -> Option<String> {
    // The live frame activation is the innermost truth: a direct IR
    // `Callee::Function` call runs a function body without installing a
    // `CallScopeGuard`, so the value-based call scope may still name an outer
    // function while the frame stack already holds the function whose nested
    // `def`/`class` is being created. Prefer it, and only fall back to the
    // value-based call scope when the frame has no usable (non-module,
    // non-exec) name.
    if let Some(frame_name) = crate::exc::current_definition_scope() {
        if let Some(current) = current_call_scope() {
            if as_function(current).is_some() {
                let name = function_name(current);
                if !name.is_empty()
                    && (frame_name == name
                        || frame_name.ends_with(&format!(".{name}"))
                        || frame_name.ends_with(&format!(".<locals>.{name}")))
                {
                    let qualified = function_qualname(current);
                    if !qualified.is_empty() {
                        return Some(qualified);
                    }
                }
            }
        }
        return Some(frame_name);
    }
    let current = current_call_scope()?;
    let function = as_function(current)?;
    if !matches!(
        &function.body,
        FunctionBody::Wrapper { .. } | FunctionBody::Host { .. }
    ) {
        return None;
    }
    let name = &function.name;
    if name == "<module>" || name.ends_with(".<module>") {
        return None;
    }
    let qualified = function_qualname(current);
    (!qualified.is_empty()).then_some(qualified)
}

/// Defining scope of a value being created: the innermost executing function's
/// effective qualname, else the running frame's code qualname.
fn definition_scope() -> Option<String> {
    if let Some(qualified) = executing_definition_scope() {
        return Some(qualified);
    }
    crate::exc::current_definition_scope()
}

/// Captures the definition-time qualname of `name`, when defined inside
/// another scope.
fn definition_qualname(name: &str) -> Option<String> {
    let scope = definition_scope()?;
    Some(format!("{}.<locals>.{}", qualify_scope(&scope), name))
}

/// Defining scope of a class statement.
///
/// Only the executing Python function is consulted: the runtime `exec`
/// evaluator executes module-level code without an activation of its own, so a
/// fallback to the caller's frame would wrongly qualify `exec("class C: ...")`
/// as a nested class.
fn class_definition_scope() -> Option<String> {
    executing_definition_scope()
}

/// Whether `function` is bound directly to module global `name`.
///
/// CPython gives a `def` whose binding the enclosing scope declares `global` a
/// bare `__qualname__` (`def f(): global g; def g(): ...` reports `g`). The
/// runtime only sees the binding, so this is the observable signal for that
/// compiler rule.
fn function_is_module_global(function: i64, name: &str) -> bool {
    crate::core::globals::module_names()
        .iter()
        .any(|module| crate::core::globals::lookup(module, name) == Some(function))
}

/// Sets the Python-visible definition name of a runtime-created native
/// function without changing its internal `FunctionBody::Native` dispatch
/// spelling.
pub(crate) fn function_set_metadata_name(function: i64, name: &str) {
    if let Some(func) = as_function(function) {
        func.metadata.lock().name = Some(name.to_string());
    }
}

/// Installs a class-qualified `__qualname__` on a method function unless the
/// program already assigned one, and propagates it through any stored
/// `__wrapped__` chain.
///
/// `functools.wraps` copies the bare method name a class body captured before
/// the class existed onto both the wrapper and its original function. CPython
/// gives the original the class-qualified name at definition time; matching
/// that means a slot is replaced only when it is unset or still equals the
/// bare method name, never when the program assigned a distinct name.
pub(crate) fn function_set_class_qualname(function: i64, qualname: String) {
    function_set_class_qualname_inner(function, qualname, 0);
}

/// Depth bound on the `__wrapped__` walk: `functools.wraps` chains are short,
/// and a program can create a cycle with `wrapper.__wrapped__ = wrapper`.
const MAX_WRAPPED_QUALNAME_DEPTH: u32 = 32;

fn function_set_class_qualname_inner(function: i64, qualname: String, depth: u32) {
    let Some(func) = as_function(function) else {
        return;
    };
    // Only a Python-defined body gets a class-qualified name. A class body
    // may also store a builtin/native callable (`type2test = bytes`), and
    // rewriting that singleton's `__qualname__` would corrupt it globally.
    if !matches!(
        func.body,
        FunctionBody::Wrapper { .. } | FunctionBody::Host { .. } | FunctionBody::Exec { .. }
    ) {
        return;
    }
    let bare = qualname.rsplit('.').next().unwrap_or("").to_string();
    {
        let mut state = func.metadata.lock();
        let replace = state
            .qualname
            .as_deref()
            .is_none_or(|existing| existing == bare);
        if replace {
            state.qualname = Some(qualname.clone());
            state.qualname_value = None;
        }
    }
    if depth >= MAX_WRAPPED_QUALNAME_DEPTH {
        return;
    }
    // The metadata lock is released before reading the attribute dictionary,
    // which locks the same metadata state again.
    match function_attribute(function, "__wrapped__") {
        Some(wrapped) if as_function(wrapped).is_some() => {
            function_set_class_qualname_inner(wrapped, qualname, depth + 1);
        }
        _ => {}
    }
}

pub(crate) struct FunctionObj {
    pub(crate) body: FunctionBody,
    pub(crate) arity: usize,
    pub(crate) name: String,
    pub(crate) metadata: FunctionMetadata,
    /// Uniform `(argv) -> i64` trampoline that forwards every declared
    /// parameter slot, used by runtime keyword binding.
    pub(crate) full_entry: usize,
    /// Full parameter metadata (including `self`/`cls`); empty for native and
    /// derived callables.
    pub(crate) signature: Vec<ParamMeta>,
    /// [`FUNCTION_FLAG_ASYNC`] / [`FUNCTION_FLAG_GENERATOR`] /
    /// [`FUNCTION_FLAG_VARARGS`] / [`FUNCTION_FLAG_DYNAMIC_DEFAULTS`] bits for
    /// a generated wrapper. Native and builtin bodies keep `0`.
    pub(crate) flags: u32,
    /// Source line of the statement that created this value: the `def` line
    /// for a generated wrapper, captured when its `def` statement ran. That is
    /// CPython's `co_firstlineno` for [`Self::code`]. Native and derived
    /// callables have no source position and keep `0`.
    pub(crate) def_line: u32,
    /// User-visible positional parameter names of a generated wrapper.
    /// `functools.partial` uses them to bind keyword arguments by name; derived
    /// callables (native functions, getters, partials) have none.
    pub(crate) params: Vec<String>,
}

/// Recomputes the derived call-shape flags and packed visible parameter count
/// of `func` from its attached signature and current `__kwdefaults__` state.
/// `assigned_kwdefaults` must be the function's current slot value (`None`
/// when unassigned).
pub(crate) fn refresh_call_shape_flags(func: &mut FunctionObj, assigned_kwdefaults: Option<i64>) {
    const DERIVED: u32 = FUNCTION_FLAG_HAS_VISIBLE_KWONLY
        | FUNCTION_FLAG_REQUIRED_KWONLY
        | FUNCTION_FLAG_PLAIN_POSITIONAL
        | FUNCTION_FLAG_SLOT_BINDABLE
        | FUNCTION_FLAG_HAS_VARARG
        | FUNCTION_FLAG_HAS_KWARG
        | FUNCTION_FLAG_VISIBLE_COUNT_MASK;
    let mut flags = func.flags & !DERIVED;
    if func.flags & FUNCTION_FLAG_HAS_SIGNATURE != 0 || !func.signature.is_empty() {
        let signature = &func.signature;
        let mut visible_kwonly = false;
        let mut required_kwonly = false;
        let mut plain = true;
        let mut slot_bindable = !signature.is_empty() && signature.len() <= 16;
        let mut visible_count = 0usize;
        for param in signature {
            let hidden_capture = param.kind == ParamKind::KwOnly && param.name.starts_with('\0');
            match param.kind {
                ParamKind::Positional | ParamKind::PosOnly => {
                    visible_count += 1;
                }
                ParamKind::KwOnly if hidden_capture => {
                    plain = false;
                }
                ParamKind::KwOnly => {
                    plain = false;
                    slot_bindable = false;
                    visible_count += 1;
                    visible_kwonly = true;
                    if default_for_param(assigned_kwdefaults, param).is_none() {
                        required_kwonly = true;
                    }
                }
                ParamKind::VarArg => {
                    plain = false;
                    slot_bindable = false;
                    flags |= FUNCTION_FLAG_HAS_VARARG;
                }
                ParamKind::KwArg => {
                    plain = false;
                    slot_bindable = false;
                    flags |= FUNCTION_FLAG_HAS_KWARG;
                }
            }
        }
        if plain {
            flags |= FUNCTION_FLAG_PLAIN_POSITIONAL;
        }
        if slot_bindable {
            flags |= FUNCTION_FLAG_SLOT_BINDABLE;
        }
        if visible_kwonly {
            flags |= FUNCTION_FLAG_HAS_VISIBLE_KWONLY;
        }
        if required_kwonly {
            flags |= FUNCTION_FLAG_REQUIRED_KWONLY;
        }
        flags |= ((visible_count.min(0xff) as u32) << FUNCTION_FLAG_VISIBLE_COUNT_SHIFT)
            & FUNCTION_FLAG_VISIBLE_COUNT_MASK;
    }
    func.flags = flags;
}

/// Number of non-hidden parameters recorded in `FunctionObj::flags` (exact for
/// stack-bindable signatures, saturated at 255 otherwise).
pub(crate) fn function_visible_parameter_count(func: &FunctionObj) -> usize {
    ((func.flags & FUNCTION_FLAG_VISIBLE_COUNT_MASK) >> FUNCTION_FLAG_VISIBLE_COUNT_SHIFT) as usize
}

/// Ownership state of a runtime lock, guarded by one mutex.
///
/// `held` records whether the lock is taken; `owner`/`depth` implement
/// reentrancy for `threading.RLock`. Plain locks keep `depth == 1` and only
/// use `held`, so their behaviour is unchanged (release by any thread).
struct LockInner {
    held: bool,
    owner: i64,
    depth: usize,
}

impl LockInner {
    fn unlocked() -> LockInner {
        LockInner {
            held: false,
            owner: 0,
            depth: 0,
        }
    }
}

/// Mutable state of a runtime lock (`_thread` locks, `threading.Lock` and
/// `threading.RLock`).
///
/// `released` wakes one waiter per release. All fields are `Sync`, so a lock
/// object can be shared by every thread. A blocking acquisition parks the
/// calling thread for the stop-the-world collector before it waits, so a lock
/// holder stopped by a collection can never keep the collector waiting on an
/// unaccounted thread.
///
/// `RLock.acquire` by the owning thread increments `depth`; `release` is only
/// accepted from the owner (the runtime raises `RuntimeError` otherwise).
/// Plain locks stay binary and non-reentrant.
pub(crate) struct LockState {
    inner: Mutex<LockInner>,
    released: Condvar,
    reentrant: bool,
}

impl LockState {
    fn new_inner(reentrant: bool) -> LockState {
        LockState {
            inner: Mutex::new(LockInner::unlocked()),
            released: Condvar::new(),
            reentrant,
        }
    }

    fn new() -> LockState {
        LockState::new_inner(false)
    }

    fn new_reentrant() -> LockState {
        LockState::new_inner(true)
    }

    /// Locks the ownership state, ignoring poisoning: a panic in user code
    /// must not make the lock unusable.
    fn inner(&self) -> std::sync::MutexGuard<'_, LockInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Acquires the lock. With `blocking == false` a single attempt is made.
    /// Returns whether the lock is now held (always `true` when blocking).
    pub(crate) fn acquire(&self, blocking: bool) -> bool {
        self.acquire_timed(blocking, None)
    }

    /// Acquires the lock with an optional timeout, mirroring
    /// `lock.acquire(blocking=True, timeout=-1)`.
    ///
    /// A negative or absent timeout blocks indefinitely. A zero timeout is a
    /// single non-blocking attempt. Otherwise the caller waits at most
    /// `timeout` seconds and returns `false` when it expires.
    pub(crate) fn acquire_timed(&self, blocking: bool, timeout: Option<f64>) -> bool {
        let deadline = match (blocking, timeout) {
            (false, _) => return self.acquire_once(false),
            (true, Some(seconds)) if seconds >= 0.0 => {
                if seconds == 0.0 {
                    return self.acquire_once(false);
                }
                Some(Instant::now() + Duration::from_secs_f64(seconds))
            }
            _ => None,
        };
        let me = crate::heap::current_thread_id();
        // Fast path: an uncontended acquisition takes no park round-trip.
        {
            let mut inner = self.inner();
            if !inner.held {
                inner.held = true;
                inner.owner = me;
                inner.depth = 1;
                return true;
            }
            if self.reentrant && inner.owner == me {
                inner.depth += 1;
                return true;
            }
        }
        // Park for the stop-the-world collector while waiting: a lock holder
        // that is itself stopped by the collector must never be waited on
        // unaccounted. `blocking_enter`/`blocking_leave` take no heap,
        // registry or lock-internal mutex across the block.
        crate::heap::blocking_enter();
        let mut inner = self.inner();
        while inner.held {
            if self.reentrant && inner.owner == me {
                // Defensive: ownership could only change through this thread.
                inner.depth += 1;
                drop(inner);
                crate::heap::blocking_leave();
                return true;
            }
            inner = match deadline {
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        drop(inner);
                        crate::heap::blocking_leave();
                        return false;
                    }
                    self.released
                        .wait_timeout(inner, deadline - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .0
                }
                None => self
                    .released
                    .wait(inner)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            };
        }
        inner.held = true;
        inner.owner = me;
        inner.depth = 1;
        drop(inner);
        crate::heap::blocking_leave();
        true
    }

    /// One non-blocking acquisition attempt, used by [`acquire_timed`].
    fn acquire_once(&self, blocking: bool) -> bool {
        debug_assert!(!blocking);
        let me = crate::heap::current_thread_id();
        let mut inner = self.inner();
        if !inner.held {
            inner.held = true;
            inner.owner = me;
            inner.depth = 1;
            return true;
        }
        if self.reentrant && inner.owner == me {
            inner.depth += 1;
            return true;
        }
        false
    }

    /// Releases the lock; `false` means it was not held (or, for an `RLock`,
    /// that the caller is not the owner).
    pub(crate) fn release(&self) -> bool {
        let mut inner = self.inner();
        if !inner.held {
            return false;
        }
        if self.reentrant && inner.owner != crate::heap::current_thread_id() {
            return false;
        }
        inner.depth = inner.depth.saturating_sub(1);
        if inner.depth > 0 {
            return true;
        }
        inner.held = false;
        inner.owner = 0;
        inner.depth = 0;
        drop(inner);
        self.released.notify_one();
        true
    }

    pub(crate) fn locked(&self) -> bool {
        self.inner().held
    }

    /// `(locked, owner, depth)` snapshot for `repr()`.
    pub(crate) fn repr_state(&self) -> (bool, i64, usize) {
        let inner = self.inner();
        (inner.held, inner.owner, inner.depth)
    }

    /// `RLock._recursion_count()`: how many times the calling thread holds
    /// this lock, or 0 when another thread owns it (or it is unlocked).
    pub(crate) fn recursion_count(&self) -> usize {
        let inner = self.inner();
        if inner.held && inner.owner == crate::heap::current_thread_id() {
            inner.depth
        } else {
            0
        }
    }

    /// `lock._at_fork_reinit()`: CPython's post-fork reset. Replaces the
    /// ownership state with a fresh unlocked one (the fork may have happened
    /// while the lock was held on another thread) and wakes any waiters.
    /// Valid for both plain locks and reentrant locks.
    pub(crate) fn at_fork_reinit(&self) {
        let mut inner = self.inner();
        *inner = LockInner::unlocked();
        drop(inner);
        self.released.notify_all();
    }

    /// Whether this is a `threading.RLock` (release is owner-checked).
    pub(crate) fn is_reentrant(&self) -> bool {
        self.reentrant
    }
}

/// SplitMix64 step; the same constant as the reference implementation.
const SPLITMIX_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

/// Mixes one 64-bit word (SplitMix64's finaliser).
fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Entropy source for unseeded generators: wall clock, process id and a
/// per-process counter. Only used when no seed is supplied.
fn entropy_seed() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    mix64(nanos ^ pid.rotate_left(32) ^ count.wrapping_mul(SPLITMIX_GAMMA))
}

/// Fills `buffer` from the operating system's entropy source.
///
/// Linux/Android use `getrandom(2)`, other Unixes read `/dev/urandom`, and
/// Windows uses `SystemFunction036` (`RtlGenRandom`). Errors are returned so
/// callers can report them; only `SystemRandom`'s draw path, which cannot
/// propagate an exception, treats failure as unrecoverable.
pub(crate) fn fill_entropy(buffer: &mut [u8]) -> std::io::Result<()> {
    #[cfg(any(
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
        target_os = "android"
    ))]
    {
        let mut filled = 0;
        while filled < buffer.len() {
            let slice = &mut buffer[filled..];
            // SAFETY: `slice` is writable for `slice.len()` bytes.
            let result = unsafe { libc::getrandom(slice.as_mut_ptr().cast(), slice.len(), 0) };
            if result > 0 {
                filled += result as usize;
                continue;
            }
            if result == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "getrandom returned no data",
                ));
            }
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        Ok(())
    }
    #[cfg(all(
        unix,
        not(any(
            all(target_os = "linux", any(target_env = "gnu", target_env = "musl")),
            target_os = "android"
        ))
    ))]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(buffer)
    }
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            fn SystemFunction036(buffer: *mut u8, length: u32) -> u8;
        }
        let mut filled = 0;
        while filled < buffer.len() {
            let slice = &mut buffer[filled..];
            let take = slice.len().min(u32::MAX as usize);
            // SAFETY: `slice` is writable for `take` bytes.
            let ok = unsafe { SystemFunction036(slice.as_mut_ptr(), take as u32) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            filled += take;
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = buffer;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "no operating system entropy source",
        ))
    }
}

/// Native payload of a `pathlib.Path` object.
///
/// The path is stored exactly as the constructor received it (no
/// normalisation); derived values such as `name`/`parent` are computed from
/// it on demand. A path holds no Hydro values.
pub(crate) struct PathState {
    path: String,
}

impl PathState {
    pub(crate) fn path(&self) -> &str {
        &self.path
    }
}

/// Mutable PRNG state of a `random.Random` object (or of the module's global
/// generator).
///
/// The core is CPython's Mersenne Twister (`modules::random::RandomCore`), so
/// seeded sequences, `getstate`/`setstate` tuples and `gauss_next` match the
/// reference implementation. The state lives behind a mutex because a `Random`
/// object may be shared between Hydro threads.
pub(crate) struct RandomState {
    core: Mutex<crate::modules::random::RandomCore>,
    os_backed: bool,
}

impl RandomState {
    /// Creates a generator seeded from [`entropy_seed`].
    pub(crate) fn new() -> RandomState {
        RandomState {
            core: Mutex::new(crate::modules::random::RandomCore::from_entropy()),
            os_backed: false,
        }
    }

    /// Creates a generator for an explicit 64-bit seed.
    pub(crate) fn seeded(seed: u64) -> RandomState {
        RandomState {
            core: Mutex::new(crate::modules::random::RandomCore::seeded(seed)),
            os_backed: false,
        }
    }

    /// Creates a generator seeded from the process environment.
    pub(crate) fn from_entropy() -> RandomState {
        RandomState {
            core: Mutex::new(crate::modules::random::RandomCore::from_entropy()),
            os_backed: false,
        }
    }

    /// Creates the unconditionally entropy-backed generator behind
    /// `random.SystemRandom`.
    pub(crate) fn os_backed() -> RandomState {
        RandomState {
            core: Mutex::new(crate::modules::random::RandomCore::os_backed()),
            os_backed: true,
        }
    }

    /// Whether draws bypass the in-process state (`SystemRandom`).
    pub(crate) fn is_os_backed(&self) -> bool {
        self.os_backed
    }

    /// Locks the underlying Mersenne Twister state.
    pub(crate) fn core(&self) -> MutexGuard<'_, crate::modules::random::RandomCore> {
        self.core
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Reseeds the generator in place (`random.seed` / `Random.seed`).
    /// Entropy-backed generators ignore seeds, like `SystemRandom`.
    pub(crate) fn reset(&self, seed: u64) {
        if self.os_backed {
            return;
        }
        self.core().reset(seed);
    }

    /// Reseeds from the environment (`seed()` / `seed(None)`).
    pub(crate) fn reset_entropy(&self) {
        if self.os_backed {
            return;
        }
        self.core().reset_entropy();
    }

    /// Next 64 bits: the Mersenne Twister normally, fresh OS entropy for
    /// `SystemRandom`.
    pub(crate) fn next_u64(&self) -> u64 {
        self.core().next_u64()
    }

    /// Uniform float in `[0, 1)` with 53 random bits.
    pub(crate) fn next_f64(&self) -> f64 {
        self.core().next_f64()
    }

    /// Uniform integer in `0..width` (`width > 0`), rejection-sampled to
    /// avoid modulo bias.
    pub(crate) fn below(&self, width: u64) -> u64 {
        self.core().below(width)
    }
}

/// Shared state of a `threading.Thread` object.
///
/// `target` and `args` are immutable after construction, so the collector may
/// trace them without synchronisation. `started`, `id`, `joined` and the
/// shared `finished` flag are atomics: the spawning, joining and child threads
/// all observe them. `daemon` is the CPython `Thread.daemon` state: settable
/// until the thread starts, readable from any thread afterwards.
pub(crate) struct ThreadState {
    pub(crate) target: i64,
    pub(crate) args: Vec<i64>,
    pub(crate) name: String,
    pub(crate) started: AtomicBool,
    /// Python-visible id assigned when the OS thread is spawned (`0` before).
    pub(crate) id: AtomicI64,
    pub(crate) joined: AtomicBool,
    /// `Thread.daemon`: whether the interpreter may abandon the thread.
    pub(crate) daemon: AtomicBool,
    /// Set by the child just before it leaves the runtime.
    pub(crate) finished: Arc<AtomicBool>,
    /// Arbitrary attributes assigned to the thread object (`t._children = ...`),
    /// like CPython's `Thread.__dict__`. `multiprocessing.dummy` installs its
    /// child registry on `current_thread()`.
    pub(crate) attrs: Mutex<Vec<(String, i64)>>,
}

impl ThreadState {
    fn new(target: i64, args: Vec<i64>, name: String, daemon: bool) -> ThreadState {
        ThreadState {
            target,
            args,
            name,
            started: AtomicBool::new(false),
            id: AtomicI64::new(0),
            joined: AtomicBool::new(false),
            daemon: AtomicBool::new(daemon),
            finished: Arc::new(AtomicBool::new(false)),
            attrs: Mutex::new(Vec::new()),
        }
    }

    /// A stored dynamic attribute, newest assignment first.
    pub(crate) fn attr(&self, name: &str) -> Option<i64> {
        self.attrs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .rev()
            .find(|(existing, _)| existing == name)
            .map(|(_, value)| *value)
    }

    /// Stores a dynamic attribute, replacing an earlier binding of the name.
    pub(crate) fn set_attr(&self, name: String, value: i64) {
        let mut attrs = self
            .attrs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = attrs.iter_mut().find(|(existing, _)| existing == &name) {
            slot.1 = value;
        } else {
            attrs.push((name, value));
        }
    }

    /// Removes a dynamic attribute; returns whether it was present.
    pub(crate) fn del_attr(&self, name: &str) -> bool {
        let mut attrs = self
            .attrs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = attrs.len();
        attrs.retain(|(existing, _)| existing != name);
        attrs.len() != before
    }

    /// Snapshot of the dynamic attribute values, for the collector to trace.
    pub(crate) fn attr_values(&self) -> Vec<i64> {
        self.attrs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(_, value)| *value)
            .collect()
    }
}

/// Shared state of a `threading.Event`.
///
/// The flag and condition variable are independent of the heap, so a waiting
/// thread parks for the collector while it sleeps on the condition variable.
pub(crate) struct EventState {
    flag: Mutex<bool>,
    changed: Condvar,
}

impl EventState {
    fn new() -> EventState {
        EventState {
            flag: Mutex::new(false),
            changed: Condvar::new(),
        }
    }

    fn flag(&self) -> std::sync::MutexGuard<'_, bool> {
        self.flag
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn set(&self) {
        let mut flag = self.flag();
        *flag = true;
        drop(flag);
        self.changed.notify_all();
    }

    pub(crate) fn clear(&self) {
        *self.flag() = false;
    }

    pub(crate) fn is_set(&self) -> bool {
        *self.flag()
    }

    /// Waits until the event is set or `timeout` expires. Returns the flag.
    pub(crate) fn wait(&self, timeout: Option<Duration>) -> bool {
        if self.is_set() {
            return true;
        }
        // Park before the first wait; the flag mutex is only taken after the
        // park, so no runtime mutex is held while blocking.
        crate::heap::blocking_enter();
        let result = {
            let mut flag = self.flag();
            match timeout {
                None => {
                    while !*flag {
                        flag = self
                            .changed
                            .wait(flag)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    true
                }
                Some(limit) => {
                    let deadline = Instant::now() + limit;
                    loop {
                        if *flag {
                            break true;
                        }
                        let now = Instant::now();
                        if now >= deadline {
                            break false;
                        }
                        let (next, _) = self
                            .changed
                            .wait_timeout(flag, deadline - now)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        flag = next;
                    }
                }
            }
        };
        crate::heap::blocking_leave();
        result
    }
}

/// Failure modes of a `queue.Queue` operation; the module layer maps them to
/// `RuntimeError` with the CPython message (`queue.Full` / `queue.Empty`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueError {
    Full,
    Empty,
}

/// Shared state of a `queue.Queue`: FIFO storage plus the two condition
/// variables used by blocking producers and consumers.
///
/// The mutex is held only for short bookkeeping; a waiting operation releases
/// it inside `Condvar::wait` and parks for the collector beforehand.
/// Dequeue order of a `queue.Queue` variant.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueKind {
    /// `queue.Queue`: remove from the front.
    Fifo,
    /// `queue.LifoQueue`: remove from the back.
    Lifo,
    /// `queue.PriorityQueue`: remove the smallest item.
    Priority,
}

pub(crate) struct QueueState {
    kind: QueueKind,
    maxsize: usize,
    items: Mutex<VecDeque<i64>>,
    not_empty: Condvar,
    not_full: Condvar,
    /// Items put but not yet marked done (`Queue.task_done`/`Queue.join`).
    unfinished: Mutex<usize>,
    all_tasks_done: Condvar,
    /// Tagged value of the owning queue object, installed right after the
    /// allocation. A queue push publishes an insertion barrier for the new
    /// item so a black queue's item is marked without re-tracing the queue.
    owner: AtomicI64,
}

impl QueueState {
    fn new(maxsize: usize) -> QueueState {
        QueueState::new_kind(QueueKind::Fifo, maxsize)
    }

    fn new_kind(kind: QueueKind, maxsize: usize) -> QueueState {
        QueueState {
            kind,
            maxsize,
            items: Mutex::new(VecDeque::new()),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            unfinished: Mutex::new(0),
            all_tasks_done: Condvar::new(),
            owner: AtomicI64::new(0),
        }
    }

    /// Installs the tagged value of the owning heap object (the `owner` tag
    /// used by the insertion barrier).
    pub(crate) fn set_owner(&self, owner: i64) {
        self.owner
            .store(owner, std::sync::atomic::Ordering::Release);
    }

    /// Publishes the pushed item as a new edge of the owning queue.
    ///
    /// Must run *after* the item was pushed and *while the item mutex is
    /// still held*: the marker also takes that mutex across the queue's black
    /// transition, so the barrier cannot observe a stale colour after the
    /// marker already traced the queue.
    fn barrier(&self, item: i64) {
        let owner = self.owner.load(std::sync::atomic::Ordering::Acquire);
        if owner != 0 {
            crate::heap::write_barrier_edge(owner, item);
        }
    }

    fn items(&self) -> std::sync::MutexGuard<'_, VecDeque<i64>> {
        self.items
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Locks the queue for tracing. The concurrent marker takes this per
    /// queue while mutators run; a blocking queue operation only ever holds
    /// it inside short bookkeeping and never while it sleeps.
    pub(crate) fn trace_items(&self) -> std::sync::MutexGuard<'_, VecDeque<i64>> {
        self.items()
    }

    /// True when the configured capacity is reached (`maxsize == 0` means
    /// unbounded).
    fn is_full(&self, items: &VecDeque<i64>) -> bool {
        self.maxsize != 0 && items.len() >= self.maxsize
    }

    /// Enqueues `item`. A blocking call parks for the collector **only while
    /// it waits for capacity**, never around the insertion itself: a thread
    /// counted as parked must not modify the heap graph next to a root
    /// snapshot.
    pub(crate) fn put(
        &self,
        item: i64,
        block: bool,
        timeout: Option<Duration>,
    ) -> Result<(), QueueError> {
        if !block {
            return self.try_put(item);
        }
        let deadline = timeout.map(|limit| Instant::now() + limit);
        loop {
            if self.try_put(item).is_ok() {
                return Ok(());
            }
            if !self.wait_for_space(deadline) {
                return Err(QueueError::Full);
            }
        }
    }

    /// Inserts without waiting. Returns [`QueueError::Full`] when the queue is
    /// at capacity.
    fn try_put(&self, item: i64) -> Result<(), QueueError> {
        let mut items = self.items();
        if self.is_full(&items) {
            return Err(QueueError::Full);
        }
        items.push_back(item);
        // Barrier under the item mutex: it is then ordered with the marker's
        // black transition (which also runs under that mutex), so a push can
        // never slip past a completed trace.
        self.barrier(item);
        drop(items);
        {
            let mut unfinished = self
                .unfinished
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *unfinished += 1;
        }
        self.not_empty.notify_one();
        Ok(())
    }

    /// `Queue.task_done()`: mark one enqueued item done. Returns `false` when
    /// the queue has no outstanding items (CPython raises `ValueError`).
    pub(crate) fn task_done(&self) -> bool {
        let mut unfinished = self
            .unfinished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *unfinished == 0 {
            return false;
        }
        *unfinished -= 1;
        if *unfinished == 0 {
            drop(unfinished);
            self.all_tasks_done.notify_all();
        }
        true
    }

    /// `Queue.join()`: wait until every enqueued item was marked done.
    pub(crate) fn join(&self) {
        crate::heap::blocking_enter();
        {
            let mut unfinished = self
                .unfinished
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while *unfinished > 0 {
                unfinished = self
                    .all_tasks_done
                    .wait(unfinished)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }
        crate::heap::blocking_leave();
    }

    /// `Queue.unfinished_tasks`: the items put but not yet marked done.
    pub(crate) fn unfinished_tasks(&self) -> usize {
        *self
            .unfinished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Waits for room while parked for the collector. The item mutex is only
    /// taken inside the park and released by every condvar wait, and nothing
    /// is mutated before the caller unparks and retries [`Self::try_put`].
    /// Returns `false` when a deadline expires.
    fn wait_for_space(&self, deadline: Option<Instant>) -> bool {
        crate::heap::blocking_enter();
        let room = {
            let mut items = self.items();
            match deadline {
                None => {
                    while self.is_full(&items) {
                        items = self
                            .not_full
                            .wait(items)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    true
                }
                Some(deadline) => loop {
                    if !self.is_full(&items) {
                        break true;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break false;
                    }
                    let (next, _) = self
                        .not_full
                        .wait_timeout(items, deadline - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    items = next;
                },
            }
        };
        crate::heap::blocking_leave();
        room
    }

    /// Dequeues one item. A blocking call parks for the collector **only
    /// while it waits for an item**, never around the pop: a parked thread
    /// must not move a value out of the heap graph unscanned.
    pub(crate) fn get(&self, block: bool, timeout: Option<Duration>) -> Result<i64, QueueError> {
        if !block {
            return self.try_get();
        }
        let deadline = timeout.map(|limit| Instant::now() + limit);
        loop {
            if let Ok(item) = self.try_get() {
                return Ok(item);
            }
            if !self.wait_for_item(deadline) {
                return Err(QueueError::Empty);
            }
        }
    }

    /// Removes and returns one item without waiting.
    fn try_get(&self) -> Result<i64, QueueError> {
        let mut items = self.items();
        if items.is_empty() {
            return Err(QueueError::Empty);
        }
        let item = match self.kind {
            QueueKind::Fifo => items.pop_front(),
            QueueKind::Lifo => items.pop_back(),
            QueueKind::Priority => {
                // `heapq` pops the smallest element: find it with the Python
                // `<` protocol, which also covers tuples and user types.
                let mut best = 0usize;
                for index in 1..items.len() {
                    let candidate = items[index];
                    let current = items[best];
                    if !crate::ops::rich_less(candidate, current) {
                        if crate::exc::pending() {
                            crate::exc::clear();
                        }
                        continue;
                    }
                    best = index;
                }
                items.remove(best)
            }
        };
        let Some(item) = item else {
            return Err(QueueError::Empty);
        };
        drop(items);
        self.not_full.notify_one();
        Ok(item)
    }

    /// Waits for an item while parked for the collector (see
    /// [`Self::wait_for_space`]). Returns `false` when a deadline expires.
    fn wait_for_item(&self, deadline: Option<Instant>) -> bool {
        crate::heap::blocking_enter();
        let available = {
            let mut items = self.items();
            match deadline {
                None => {
                    while items.is_empty() {
                        items = self
                            .not_empty
                            .wait(items)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    true
                }
                Some(deadline) => loop {
                    if !items.is_empty() {
                        break true;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break false;
                    }
                    let (next, _) = self
                        .not_empty
                        .wait_timeout(items, deadline - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    items = next;
                },
            }
        };
        crate::heap::blocking_leave();
        available
    }

    pub(crate) fn qsize(&self) -> usize {
        self.items().len()
    }

    pub(crate) fn empty(&self) -> bool {
        self.items().is_empty()
    }

    pub(crate) fn full(&self) -> bool {
        let items = self.items();
        self.is_full(&items)
    }
}

/// Sentinel stored in [`ProcessState::exitcode`] while the child has not been
/// reaped (`None` in Python).
pub(crate) const NO_EXIT_CODE: i64 = i64::MIN;

/// Shared state of a `multiprocessing.Process` object.
pub(crate) struct ProcessState {
    pub(crate) target: i64,
    pub(crate) args: Vec<i64>,
    pub(crate) name: String,
    pub(crate) started: AtomicBool,
    pub(crate) pid: AtomicI64,
    pub(crate) joined: AtomicBool,
    /// Set once `waitpid` reaped the child.
    pub(crate) reaped: AtomicBool,
    pub(crate) exitcode: AtomicI64,
}

impl ProcessState {
    fn new(target: i64, args: Vec<i64>, name: String) -> ProcessState {
        ProcessState {
            target,
            args,
            name,
            started: AtomicBool::new(false),
            pid: AtomicI64::new(0),
            joined: AtomicBool::new(false),
            reaped: AtomicBool::new(false),
            exitcode: AtomicI64::new(NO_EXIT_CODE),
        }
    }
}

impl Drop for ProcessState {
    /// Reaps a started process that became unreachable before `join`.
    ///
    /// Without this hook an unjoined `Process` leaves the child running (or as
    /// a zombie) for the lifetime of the parent. The cleanup is best effort and
    /// bounded, keeps `joined`/`exitcode` semantics, never waits for a child
    /// that was already reaped, and never parks for the collector: payload
    /// drops run inside the sweep, where parking is forbidden.
    fn drop(&mut self) {
        crate::process::reap_orphan_process(self);
    }
}

/// Partially received bytes of a `multiprocessing.Queue` frame.
pub(crate) struct MpReadState {
    /// Bytes received but not yet consumed as a complete frame.
    pub(crate) buffer: Vec<u8>,
}

/// Shared state of a `multiprocessing.Queue`: a `socketpair` whose file
/// descriptors survive `fork`, so parent and child can exchange framed
/// pickled values.
///
/// `maxsize` is accepted as metadata only: a cross-process item count is not
/// available, so the queue does not enforce it (documented deviation).
pub(crate) struct MpQueueState {
    pub(crate) read_fd: i32,
    pub(crate) write_fd: i32,
    pub(crate) maxsize: usize,
    pub(crate) read: Mutex<MpReadState>,
    pub(crate) write: Mutex<()>,
    /// Shared counters (`items`, `unfinished`) inherited across `fork`.
    shared: usize,
    pub(crate) joinable: bool,
    /// Set once [`Drop`] released the descriptors, so the endpoints are closed
    /// exactly once even if a teardown path runs twice.
    closed: AtomicBool,
}

/// Cross-process counters for the native `multiprocessing.Queue` surface.
struct MpQueueShared {
    items: AtomicUsize,
    unfinished: AtomicUsize,
    /// Process-shared robust mutexes serialising whole-frame reads and writes
    /// across every process that holds the queue's descriptors. A stream
    /// socket has no message boundaries, so two readers (or writers) in
    /// different processes would otherwise split or interleave frames.
    read_lock: libc::pthread_mutex_t,
    write_lock: libc::pthread_mutex_t,
}

/// Guard of a process-shared queue mutex; unlocks on drop.
pub(crate) struct SharedQueueGuard(*mut libc::pthread_mutex_t);

impl Drop for SharedQueueGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds the lock it unlocks.
        unsafe { libc::pthread_mutex_unlock(self.0) };
    }
}

/// Initialises a process-shared, robust mutex in place.
///
/// # Safety
/// `mutex` must point to writable storage that stays mapped for the queue.
unsafe fn init_shared_mutex(mutex: *mut libc::pthread_mutex_t) {
    let mut attr: libc::pthread_mutexattr_t = std::mem::zeroed();
    libc::pthread_mutexattr_init(&mut attr);
    libc::pthread_mutexattr_setpshared(&mut attr, libc::PTHREAD_PROCESS_SHARED);
    libc::pthread_mutexattr_setrobust(&mut attr, libc::PTHREAD_MUTEX_ROBUST);
    libc::pthread_mutex_init(mutex, &attr);
    libc::pthread_mutexattr_destroy(&mut attr);
}

fn lock_shared_mutex(mutex: *mut libc::pthread_mutex_t) -> SharedQueueGuard {
    // SAFETY: `mutex` was initialised by `init_shared_mutex`.
    unsafe {
        if libc::pthread_mutex_lock(mutex) == libc::EOWNERDEAD {
            // The previous holder died mid-frame; the stream may be torn but
            // the lock itself is usable again.
            libc::pthread_mutex_consistent(mutex);
        }
    }
    SharedQueueGuard(mutex)
}

impl MpQueueShared {
    fn new() -> MpQueueShared {
        MpQueueShared {
            items: AtomicUsize::new(0),
            unfinished: AtomicUsize::new(0),
            // SAFETY: an all-zero `pthread_mutex_t` is replaced by
            // `init_shared_mutex` once the cell sits in its mapping.
            read_lock: unsafe { std::mem::zeroed() },
            write_lock: unsafe { std::mem::zeroed() },
        }
    }
}

fn allocate_queue_shared() -> usize {
    #[cfg(unix)]
    {
        let size = std::mem::size_of::<MpQueueShared>();
        // SAFETY: an anonymous shared mapping of one `MpQueueShared` cell.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return 0;
        }
        // SAFETY: the fresh mapping is writable for `size` bytes.
        unsafe {
            let cell = ptr as *mut MpQueueShared;
            std::ptr::write(cell, MpQueueShared::new());
            init_shared_mutex(std::ptr::addr_of_mut!((*cell).read_lock));
            init_shared_mutex(std::ptr::addr_of_mut!((*cell).write_lock));
        }
        ptr as usize
    }
    #[cfg(not(unix))]
    {
        0
    }
}

impl MpQueueState {
    pub(crate) fn new(read_fd: i32, write_fd: i32, maxsize: usize) -> MpQueueState {
        MpQueueState::new_with_joinable(read_fd, write_fd, maxsize, false)
    }

    pub(crate) fn new_with_joinable(
        read_fd: i32,
        write_fd: i32,
        maxsize: usize,
        joinable: bool,
    ) -> MpQueueState {
        MpQueueState {
            read_fd,
            write_fd,
            maxsize,
            read: Mutex::new(MpReadState { buffer: Vec::new() }),
            write: Mutex::new(()),
            shared: allocate_queue_shared(),
            joinable,
            closed: AtomicBool::new(false),
        }
    }

    fn shared(&self) -> Option<&MpQueueShared> {
        if self.shared == 0 {
            return None;
        }
        // SAFETY: the mapping is process-shared for the lifetime of this
        // queue state (and its forked children).
        Some(unsafe { &*(self.shared as *const MpQueueShared) })
    }

    /// Serialises whole-frame reads across processes (`None` without a
    /// shared mapping, where the process-local mutex is all there is).
    pub(crate) fn lock_shared_read(&self) -> Option<SharedQueueGuard> {
        let shared = self.shared()?;
        Some(lock_shared_mutex(
            std::ptr::addr_of!(shared.read_lock).cast_mut(),
        ))
    }

    /// Serialises whole-frame writes across processes.
    pub(crate) fn lock_shared_write(&self) -> Option<SharedQueueGuard> {
        let shared = self.shared()?;
        Some(lock_shared_mutex(
            std::ptr::addr_of!(shared.write_lock).cast_mut(),
        ))
    }

    pub(crate) fn record_put(&self) {
        use std::sync::atomic::Ordering;
        if let Some(shared) = self.shared() {
            shared.items.fetch_add(1, Ordering::AcqRel);
            if self.joinable {
                shared.unfinished.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    pub(crate) fn record_get(&self) {
        use std::sync::atomic::Ordering;
        if let Some(shared) = self.shared() {
            let _ = shared
                .items
                .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    Some(value.saturating_sub(1))
                });
        }
    }

    pub(crate) fn item_count(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.shared()
            .map_or(0, |shared| shared.items.load(Ordering::Acquire))
    }

    pub(crate) fn unfinished(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.shared()
            .map_or(0, |shared| shared.unfinished.load(Ordering::Acquire))
    }

    pub(crate) fn task_done(&self) -> bool {
        use std::sync::atomic::Ordering;
        let Some(shared) = self.shared() else {
            return true;
        };
        shared
            .unfinished
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_sub(1)
            })
            .is_ok()
    }
}

impl Drop for MpQueueState {
    /// Releases both queue endpoints when the last reference dies.
    ///
    /// A queue that is only reachable from Rust-side vectors (a pool that
    /// became unreachable) would otherwise leak its descriptors, keeping the
    /// socket pairs open for the rest of the process. Each descriptor is
    /// closed at most once per state; a descriptor number that is already
    /// closed (a decoded pickle wrapping released endpoints, or an inherited
    /// copy after `fork`) only yields `EBADF`, which is deliberately ignored.
    /// Closing the parent's copy never affects a forked child: the child owns
    /// an independent file-descriptor table.
    fn drop(&mut self) {
        if self.closed.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        // `read_fd == write_fd` cannot happen for a socketpair, but a state
        // that wrapped a single descriptor still closes it only once.
        if self.read_fd >= 0 {
            // SAFETY: the descriptor belongs to this queue state and this is
            // its single close.
            unsafe { libc::close(self.read_fd) };
        }
        if self.write_fd >= 0 && self.write_fd != self.read_fd {
            // SAFETY: as above.
            unsafe { libc::close(self.write_fd) };
        }
        #[cfg(unix)]
        if self.shared != 0 {
            // SAFETY: this process mapped exactly one counter cell here.
            unsafe {
                libc::munmap(
                    self.shared as *mut libc::c_void,
                    std::mem::size_of::<MpQueueShared>(),
                );
            }
        }
    }
}

/// Shared state of a `multiprocessing.Pool` object.
///
/// Every worker owns one task queue and one result queue (never shared), so
/// frames from different writers cannot interleave. The queue vectors are
/// immutable after construction; the pids, round-robin cursor and lifecycle
/// flags are mutable native state.
pub(crate) struct PoolState {
    pub(crate) task_queues: Vec<i64>,
    pub(crate) result_queues: Vec<i64>,
    pub(crate) pids: Mutex<Vec<i32>>,
    pub(crate) next: AtomicUsize,
    pub(crate) closed: AtomicBool,
    pub(crate) joined: AtomicBool,
}

impl PoolState {
    pub(crate) fn new(task_queues: Vec<i64>, result_queues: Vec<i64>) -> PoolState {
        PoolState {
            task_queues,
            result_queues,
            pids: Mutex::new(Vec::new()),
            next: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            joined: AtomicBool::new(false),
        }
    }

    /// Number of workers (always the length of both queue vectors).
    pub(crate) fn size(&self) -> usize {
        self.task_queues.len()
    }
}

impl Drop for PoolState {
    /// Terminates and reaps every worker of a pool that became unreachable
    /// without `close`/`join`/`terminate`.
    ///
    /// `joined` is claimed first, so a pool that was already torn down (or a
    /// re-entrant path) never signals or waits twice. The pid vector is taken
    /// through `get_mut` (no lock is acquired), so no graph, heap, queue or
    /// pid lock is held across a signal or a wait. The signal/reap loop is the
    /// same bounded best-effort cleanup used by [`ProcessState`]; a worker that
    /// is not a child of this process (a forked child's inherited copy) is
    /// skipped.
    fn drop(&mut self) {
        if self.joined.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        self.joined
            .store(true, std::sync::atomic::Ordering::Release);
        let pids = match self.pids.get_mut() {
            Ok(pids) => std::mem::take(pids),
            Err(poisoned) => std::mem::take(poisoned.into_inner()),
        };
        for pid in pids {
            crate::process::reap_orphan_child(i64::from(pid));
        }
    }
}

/// Failure modes of a file operation.
///
/// The module/method layer maps these to the Python exceptions: a closed file
/// and invalid arguments are `ValueError`, everything else is `OSError`.
#[derive(Debug)]
pub(crate) enum FileError {
    /// The file has been closed (`ValueError`, CPython's message).
    Closed,
    /// Invalid argument such as an unknown `seek` whence (`ValueError`).
    Value(String),
    /// I/O failure, including mode mismatches such as reading a
    /// write-only file (`OSError`).
    Os(String),
    /// The stream bytes are not valid in the file's encoding
    /// (`UnicodeDecodeError`).
    UnicodeDecode(String),
    /// The text being written is not representable in the file's encoding
    /// (`UnicodeEncodeError`).
    UnicodeEncode(String),
    /// Unknown codec error handler (`LookupError`).
    Lookup(String),
    /// Invalid argument raised as `TypeError`.
    Type(String),
}

impl FileError {
    pub(crate) fn message(&self) -> &str {
        match self {
            FileError::Closed => "I/O operation on closed file",
            FileError::Value(message)
            | FileError::Os(message)
            | FileError::UnicodeDecode(message)
            | FileError::UnicodeEncode(message)
            | FileError::Lookup(message)
            | FileError::Type(message) => message,
        }
    }
}

/// Raises the Python exception matching a file failure and returns the dummy
/// `None` value.
pub(crate) fn raise_file_error(err: FileError) -> i64 {
    // A signal handler run while a blocking read was interrupted may already
    // have raised; keep that exception instead of replacing it with a
    // secondary `OSError` from the aborted syscall.
    if crate::exc::pending() {
        return NONE;
    }
    match &err {
        FileError::Closed | FileError::Value(_) => {
            crate::exc::raise_with_message(crate::exc::VALUE_ERROR, err.message())
        }
        FileError::Type(_) => crate::exc::raise_with_message(crate::exc::TYPE_ERROR, err.message()),
        FileError::Lookup(_) => {
            crate::exc::raise_with_message(crate::exc::LOOKUP_ERROR, err.message())
        }
        FileError::Os(_) => crate::exc::raise_with_message(crate::exc::OS_ERROR, err.message()),
        FileError::UnicodeDecode(_) => {
            crate::exc::raise_with_message(crate::exc::UNICODE_DECODE_ERROR, err.message())
        }
        FileError::UnicodeEncode(_) => {
            crate::exc::raise_with_message(crate::exc::UNICODE_ENCODE_ERROR, err.message())
        }
    }
}

/// Text codec used by a native file object.
///
/// The file layer implements the encodings `io.open` needs for round-tripping
/// text; unknown names are rejected by the caller with `LookupError`.
/// `Utf16`/`Utf32` are the byte-order-mark forms: decoding inspects the
/// stream's first bytes to choose an endianness (native when no BOM is
/// present), and writing emits the BOM once, at the start of an empty stream.
/// The `_le`/`_be` variants are the explicit BOM-less codecs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileEncoding {
    Utf8,
    Utf8Sig,
    Utf16,
    Utf16Le,
    Utf16Be,
    Utf32,
    Utf32Le,
    Utf32Be,
    Latin1,
    // ISO-8859-15 (Latin-9): Latin-1 with eight code points replaced by
    // Euro/short-s/Ž/Œ/Ÿ forms. `io.TextIOWrapper(..., encoding=...)` needs it
    // for `xml.dom.minidom.toprettyxml(..., encoding='iso-8859-15')`.
    Iso8859_15,
    Ascii,
}

/// CPython's encoding-name normalization: ASCII alphanumerics are lowercased,
/// `.` is kept, and every other run of characters becomes a single `_`
/// (non-ASCII characters contribute nothing).
fn normalize_file_encoding(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut punct = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '.' {
            if punct && !out.is_empty() {
                out.push('_');
            }
            if character.is_ascii() {
                out.push(character.to_ascii_lowercase());
            }
            punct = false;
        } else {
            punct = true;
        }
    }
    out
}

fn native_utf16() -> FileEncoding {
    if cfg!(target_endian = "little") {
        FileEncoding::Utf16Le
    } else {
        FileEncoding::Utf16Be
    }
}

fn native_utf32() -> FileEncoding {
    if cfg!(target_endian = "little") {
        FileEncoding::Utf32Le
    } else {
        FileEncoding::Utf32Be
    }
}

impl FileEncoding {
    /// Resolves an encoding name, including the CPython aliases, to a codec
    /// this file layer implements. `None` means the name is unknown and the
    /// caller raises `LookupError`.
    pub(crate) fn from_name(name: &str) -> Option<FileEncoding> {
        if name.contains('\0') {
            return None;
        }
        let normalized = normalize_file_encoding(name);
        Some(match normalized.as_str() {
            // `io.text_encoding(None)` returns "locale"; the runtime's text
            // streams are UTF-8 (`PYTHONUTF8`), which is also the locale
            // encoding of every verified target.
            "locale" => FileEncoding::Utf8,
            "utf_8" | "utf8" | "u8" | "cp65001" => FileEncoding::Utf8,
            "utf_8_sig" | "utf8_sig" => FileEncoding::Utf8Sig,
            "ascii" | "us_ascii" | "us" | "646" | "ansi_x3.4_1968" => FileEncoding::Ascii,
            "latin_1" | "latin1" | "latin" | "iso8859_1" | "iso_8859_1" | "iso_latin_1" | "l1"
            | "cp819" | "8859" | "819" | "iso8859" | "cp28591" => FileEncoding::Latin1,
            "iso8859_15" | "iso_8859_15" | "latin9" | "l9" | "iso_latin_9" => {
                FileEncoding::Iso8859_15
            }
            "utf_16" | "utf16" | "u16" | "unicodelittleunmarked" => FileEncoding::Utf16,
            "utf_16_le" | "utf16_le" | "utf_16le" | "utf16le" | "unicodelittle" => {
                FileEncoding::Utf16Le
            }
            "utf_16_be" | "utf16_be" | "utf_16be" | "utf16be" | "unicodebig"
            | "unicodebigunmarked" => FileEncoding::Utf16Be,
            "utf_32" | "utf32" | "u32" => FileEncoding::Utf32,
            "utf_32_le" | "utf32_le" | "utf_32le" | "utf32le" => FileEncoding::Utf32Le,
            "utf_32_be" | "utf32_be" | "utf_32be" | "utf32be" => FileEncoding::Utf32Be,
            _ => return None,
        })
    }

    /// Stable small integer identifying the codec, for native objects that
    /// must remember a resolved encoding without re-parsing its name.
    pub(crate) fn code(self) -> i64 {
        match self {
            FileEncoding::Utf8 => 0,
            FileEncoding::Utf8Sig => 1,
            FileEncoding::Utf16 => 2,
            FileEncoding::Utf16Le => 3,
            FileEncoding::Utf16Be => 4,
            FileEncoding::Utf32 => 5,
            FileEncoding::Utf32Le => 6,
            FileEncoding::Utf32Be => 7,
            FileEncoding::Latin1 => 8,
            FileEncoding::Ascii => 9,
            FileEncoding::Iso8859_15 => 10,
        }
    }

    /// Recovers a codec stored by [`FileEncoding::code`].
    pub(crate) fn from_code(code: i64) -> Option<FileEncoding> {
        Some(match code {
            0 => FileEncoding::Utf8,
            1 => FileEncoding::Utf8Sig,
            2 => FileEncoding::Utf16,
            3 => FileEncoding::Utf16Le,
            4 => FileEncoding::Utf16Be,
            5 => FileEncoding::Utf32,
            6 => FileEncoding::Utf32Le,
            7 => FileEncoding::Utf32Be,
            8 => FileEncoding::Latin1,
            9 => FileEncoding::Ascii,
            10 => FileEncoding::Iso8859_15,
            _ => return None,
        })
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            FileEncoding::Utf8 => "utf-8",
            FileEncoding::Utf8Sig => "utf-8-sig",
            FileEncoding::Utf16 => "utf-16",
            FileEncoding::Utf16Le => "utf-16-le",
            FileEncoding::Utf16Be => "utf-16-be",
            FileEncoding::Utf32 => "utf-32",
            FileEncoding::Utf32Le => "utf-32-le",
            FileEncoding::Utf32Be => "utf-32-be",
            FileEncoding::Latin1 => "latin-1",
            FileEncoding::Iso8859_15 => "iso8859-15",
            FileEncoding::Ascii => "ascii",
        }
    }

    fn native(self) -> FileEncoding {
        match self {
            FileEncoding::Utf16 => native_utf16(),
            FileEncoding::Utf32 => native_utf32(),
            other => other,
        }
    }

    /// Whether writing this codec at the start of an empty stream emits a
    /// byte-order mark. Only the BOM forms do; the explicit `_le`/`_be`
    /// codecs leave the stream untouched.
    fn writes_bom(self) -> bool {
        matches!(
            self,
            FileEncoding::Utf16 | FileEncoding::Utf32 | FileEncoding::Utf8Sig
        )
    }

    /// Resolves a BOM form against the first bytes of the stream, returning
    /// the concrete codec and the number of BOM bytes to skip.
    fn detect(self, head: &[u8]) -> (FileEncoding, usize) {
        match self {
            FileEncoding::Utf16 => {
                if head.starts_with(&[0xFF, 0xFE]) {
                    (FileEncoding::Utf16Le, 2)
                } else if head.starts_with(&[0xFE, 0xFF]) {
                    (FileEncoding::Utf16Be, 2)
                } else {
                    (native_utf16(), 0)
                }
            }
            FileEncoding::Utf32 => {
                if head.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
                    (FileEncoding::Utf32Le, 4)
                } else if head.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) {
                    (FileEncoding::Utf32Be, 4)
                } else {
                    (native_utf32(), 0)
                }
            }
            FileEncoding::Utf8Sig => {
                if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
                    (FileEncoding::Utf8, 3)
                } else {
                    (FileEncoding::Utf8, 0)
                }
            }
            other => (other, 0),
        }
    }

    /// BOM bytes this codec writes for a concrete resolved encoding.
    fn bom_bytes(self, resolved: FileEncoding) -> &'static [u8] {
        match self {
            FileEncoding::Utf16 => match resolved {
                FileEncoding::Utf16Be => &[0xFE, 0xFF],
                _ => &[0xFF, 0xFE],
            },
            FileEncoding::Utf32 => match resolved {
                FileEncoding::Utf32Be => &[0x00, 0x00, 0xFE, 0xFF],
                _ => &[0xFF, 0xFE, 0x00, 0x00],
            },
            FileEncoding::Utf8Sig => &[0xEF, 0xBB, 0xBF],
            _ => &[],
        }
    }

    /// Byte length of `text` in this codec, excluding any BOM.
    fn byte_len(self, text: &str) -> usize {
        match self.native() {
            FileEncoding::Utf8 | FileEncoding::Utf8Sig => text.len(),
            FileEncoding::Ascii | FileEncoding::Latin1 | FileEncoding::Iso8859_15 => {
                text.chars().count()
            }
            FileEncoding::Utf16Le | FileEncoding::Utf16Be => str_codes(text)
                .map(|code| if code <= 0xFFFF { 2 } else { 4 })
                .sum(),
            FileEncoding::Utf32Le | FileEncoding::Utf32Be => str_codes(text).count() * 4,
            FileEncoding::Utf16 | FileEncoding::Utf32 => unreachable!("resolved above"),
        }
    }
}

/// Builds the `UnicodeDecodeError` message for a malformed byte sequence.
fn decode_failure(
    encoding: FileEncoding,
    position: usize,
    byte: Option<u8>,
    reason: &str,
) -> FileError {
    let detail = match byte {
        Some(byte) => format!("byte 0x{byte:02x} in position {position}: {reason}"),
        None => format!("bytes in position {position}: {reason}"),
    };
    FileError::UnicodeDecode(format!("'{}' codec can't decode {detail}", encoding.name()))
}

/// Builds the `UnicodeEncodeError` message for an unrepresentable code point.
fn encode_failure(encoding: FileEncoding, code: u32, position: usize) -> FileError {
    // A lone surrogate and any other unrepresentable code point share the
    // message shape; CPython names the surrogate case explicitly. The escape
    // uses `\xNN`/`\uNNNN`/`\UNNNNNNNN` by magnitude.
    let reason = if is_surrogate_code(code) {
        "surrogates not allowed"
    } else {
        "character is not representable in the codec"
    };
    let escaped = if code <= 0xff {
        format!("\\x{code:02x}")
    } else if code <= 0xffff {
        format!("\\u{code:04x}")
    } else {
        format!("\\U{code:08x}")
    };
    FileError::UnicodeEncode(format!(
        "'{}' codec can't encode character '{escaped}' in position {position}: {reason}",
        encoding.name()
    ))
}

/// ISO-8859-15 byte for a code point, including the eight differences from
/// Latin-1 (Euro, Š, š, Ž, ž, Œ, œ, Ÿ). Latin-1's own characters at those byte
/// values (¤, ¦, ¨, ´, ¸, ¼, ½, ¾) are not representable in Latin-9.
fn iso8859_15_byte(code: u32) -> Option<u8> {
    Some(match code {
        0x20AC => 0xA4,
        0x0160 => 0xA6,
        0x0161 => 0xA8,
        0x017D => 0xB4,
        0x017E => 0xB8,
        0x0152 => 0xBC,
        0x0153 => 0xBD,
        0x0178 => 0xBE,
        0x00A4 | 0x00A6 | 0x00A8 | 0x00B4 | 0x00B8 | 0x00BC | 0x00BD | 0x00BE => return None,
        code if code <= 0xFF => code as u8,
        _ => return None,
    })
}

/// ISO-8859-15 code point for a byte.
fn iso8859_15_char(byte: u8) -> char {
    match byte {
        0xA4 => '\u{20AC}',
        0xA6 => '\u{0160}',
        0xA8 => '\u{0161}',
        0xB4 => '\u{017D}',
        0xB8 => '\u{017E}',
        0xBC => '\u{0152}',
        0xBD => '\u{0153}',
        0xBE => '\u{0178}',
        other => other as char,
    }
}

/// Buffering policy of a file stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferMode {
    Default,
    Unbuffered,
    LineBuffered,
    Size(usize),
}

/// Newline translation/splitting policy of a text stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewlineMode {
    Universal,
    Untranslated,
    Lf,
    Cr,
    CrLf,
}

/// Configuration supplied by `io.open`/`TextIOWrapper` to the native file
/// layer.
#[derive(Clone, Debug)]
pub(crate) struct FileConfig {
    pub buffer: BufferMode,
    pub newline: NewlineMode,
    pub errors: String,
}

impl FileConfig {
    pub(crate) fn buffered() -> Self {
        Self {
            buffer: BufferMode::Default,
            newline: NewlineMode::Universal,
            errors: "strict".to_string(),
        }
    }

    pub(crate) fn unbuffered() -> Self {
        Self {
            buffer: BufferMode::Unbuffered,
            newline: NewlineMode::Universal,
            errors: "strict".to_string(),
        }
    }
}

const FILE_DEFAULT_BUFFER_SIZE: usize = 131_072;

fn buffer_capacity(mode: BufferMode) -> Option<usize> {
    match mode {
        BufferMode::Unbuffered => None,
        BufferMode::Default | BufferMode::LineBuffered => Some(FILE_DEFAULT_BUFFER_SIZE),
        BufferMode::Size(size) => Some(size.max(1)),
    }
}

fn decode_error_name(encoding: FileEncoding) -> &'static str {
    match encoding.native() {
        FileEncoding::Utf8 | FileEncoding::Utf8Sig => "utf-8",
        other => other.name(),
    }
}

fn decode_error_message(
    encoding: FileEncoding,
    bytes: &[u8],
    start: usize,
    end: usize,
    reason: &str,
    base: usize,
) -> String {
    let name = decode_error_name(encoding);
    let start_rel = start;
    let start = base + start;
    let end = base + end.saturating_sub(1);
    if end <= start {
        let byte = bytes.get(start_rel).copied().unwrap_or(0);
        format!("'{name}' codec can't decode byte 0x{byte:02x} in position {start}: {reason}")
    } else {
        format!("'{name}' codec can't decode bytes in position {start}-{end}: {reason}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorAction {
    Strict,
    Ignore,
    Replace,
    BackslashReplace,
    SurrogateEscape,
    XmlCharrefReplace,
    NameReplace,
}

fn error_action(errors: &str) -> Result<ErrorAction, FileError> {
    Ok(match errors {
        "" | "strict" => ErrorAction::Strict,
        "ignore" => ErrorAction::Ignore,
        "replace" => ErrorAction::Replace,
        "backslashreplace" => ErrorAction::BackslashReplace,
        "surrogateescape" => ErrorAction::SurrogateEscape,
        "xmlcharrefreplace" => ErrorAction::XmlCharrefReplace,
        "namereplace" => ErrorAction::NameReplace,
        other => {
            return Err(FileError::Lookup(format!(
                "unknown error handler name '{other}'"
            )))
        }
    })
}

fn encode_error_message(encoding: FileEncoding, code: u32, position: usize) -> String {
    let resolved = encoding.native();
    let (name, reason) = match resolved {
        FileEncoding::Utf8 | FileEncoding::Utf8Sig => (
            "utf-8",
            if is_surrogate_code(code) {
                "surrogates not allowed".to_string()
            } else {
                "character is not representable in the codec".to_string()
            },
        ),
        FileEncoding::Ascii => ("ascii", "ordinal not in range(128)".to_string()),
        FileEncoding::Latin1 => ("latin-1", "ordinal not in range(256)".to_string()),
        FileEncoding::Iso8859_15 => ("charmap", "character maps to <undefined>".to_string()),
        FileEncoding::Utf16Le | FileEncoding::Utf16Be => (
            if encoding == FileEncoding::Utf16 {
                "utf-16"
            } else {
                encoding.name()
            },
            if is_surrogate_code(code) {
                "surrogates not allowed".to_string()
            } else {
                "character is not representable in the codec".to_string()
            },
        ),
        FileEncoding::Utf32Le | FileEncoding::Utf32Be => (
            if encoding == FileEncoding::Utf32 {
                "utf-32"
            } else {
                encoding.name()
            },
            if is_surrogate_code(code) {
                "surrogates not allowed".to_string()
            } else {
                "character is not representable in the codec".to_string()
            },
        ),
        FileEncoding::Utf16 | FileEncoding::Utf32 => unreachable!(),
    };
    let escaped = encode_escaped_code(code);
    format!("'{name}' codec can't encode character '{escaped}' in position {position}: {reason}")
}

fn encode_escaped_code(code: u32) -> String {
    if code <= 0xff {
        format!("\\x{code:02x}")
    } else if code <= 0xffff {
        format!("\\u{code:04x}")
    } else {
        format!("\\U{code:08x}")
    }
}

fn push_code(out: &mut String, code: u32) {
    str_push_code(out, code);
}

fn push_ascii_encoded(out: &mut Vec<u8>, resolved: FileEncoding, text: &str) {
    for b in text.bytes() {
        match resolved {
            FileEncoding::Utf16Le => out.extend_from_slice(&u16::from(b).to_le_bytes()),
            FileEncoding::Utf16Be => out.extend_from_slice(&u16::from(b).to_be_bytes()),
            FileEncoding::Utf32Le => out.extend_from_slice(&u32::from(b).to_le_bytes()),
            FileEncoding::Utf32Be => out.extend_from_slice(&u32::from(b).to_be_bytes()),
            _ => out.push(b),
        }
    }
}

/// Encodes `text` with the requested error handler.
pub(crate) fn encode_file_text_errored(
    text: &str,
    encoding: FileEncoding,
    errors: &str,
) -> Result<Vec<u8>, FileError> {
    let resolved = encoding.native();
    let mut out = Vec::with_capacity(text.len());
    for (position, code) in str_codes(text).enumerate() {
        match resolved {
            FileEncoding::Utf8 | FileEncoding::Utf8Sig => {
                if let Some(character) = if is_surrogate_code(code) {
                    None
                } else {
                    char::from_u32(code)
                } {
                    let mut buffer = [0u8; 4];
                    out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                    continue;
                }
            }
            FileEncoding::Ascii => {
                if code <= 0x7f {
                    out.push(code as u8);
                    continue;
                }
            }
            FileEncoding::Latin1 => {
                if code <= 0xff {
                    out.push(code as u8);
                    continue;
                }
            }
            FileEncoding::Iso8859_15 => {
                if let Some(byte) = iso8859_15_byte(code) {
                    out.push(byte);
                    continue;
                }
            }
            FileEncoding::Utf16Le | FileEncoding::Utf16Be => {
                if code <= 0x10FFFF && !is_surrogate_code(code) {
                    let little = resolved == FileEncoding::Utf16Le;
                    if code < 0x10000 {
                        let unit = code as u16;
                        let pair = if little {
                            unit.to_le_bytes()
                        } else {
                            unit.to_be_bytes()
                        };
                        out.extend_from_slice(&pair);
                    } else {
                        let value = code - 0x10000;
                        let high = 0xD800 + (value >> 10) as u16;
                        let low = 0xDC00 + (value & 0x3FF) as u16;
                        for unit in [high, low] {
                            let pair = if little {
                                unit.to_le_bytes()
                            } else {
                                unit.to_be_bytes()
                            };
                            out.extend_from_slice(&pair);
                        }
                    }
                    continue;
                }
            }
            FileEncoding::Utf32Le | FileEncoding::Utf32Be => {
                if code <= 0x10FFFF && !is_surrogate_code(code) {
                    let bytes = if resolved == FileEncoding::Utf32Le {
                        code.to_le_bytes()
                    } else {
                        code.to_be_bytes()
                    };
                    out.extend_from_slice(&bytes);
                    continue;
                }
            }
            FileEncoding::Utf16 | FileEncoding::Utf32 => unreachable!(),
        }
        let action = error_action(errors)?;
        match action {
            ErrorAction::Strict => {
                return Err(FileError::UnicodeEncode(encode_error_message(
                    encoding, code, position,
                )))
            }
            ErrorAction::Ignore => {}
            ErrorAction::Replace => push_ascii_encoded(&mut out, resolved, "?"),
            ErrorAction::BackslashReplace => {
                push_ascii_encoded(&mut out, resolved, &encode_escaped_code(code))
            }
            ErrorAction::NameReplace => {
                let escape = match crate::modules::unicodedata::char_name(code) {
                    Some(name) => format!("\\N{{{name}}}"),
                    None => encode_escaped_code(code),
                };
                push_ascii_encoded(&mut out, resolved, &escape);
            }
            ErrorAction::XmlCharrefReplace => {
                push_ascii_encoded(&mut out, resolved, &format!("&#{code};"))
            }
            ErrorAction::SurrogateEscape => {
                if matches!(
                    resolved,
                    FileEncoding::Utf8
                        | FileEncoding::Utf8Sig
                        | FileEncoding::Ascii
                        | FileEncoding::Latin1
                        | FileEncoding::Iso8859_15
                ) && (0xDC80..=0xDCFF).contains(&code)
                {
                    out.push((code - 0xDC00) as u8);
                } else {
                    return Err(FileError::UnicodeEncode(encode_error_message(
                        encoding, code, position,
                    )));
                }
            }
        }
    }
    Ok(out)
}

/// Encodes `text` with a concrete codec (the BOM is written separately).
pub(crate) fn encode_file_text(text: &str, encoding: FileEncoding) -> Result<Vec<u8>, FileError> {
    encode_file_text_errored(text, encoding, "strict")
}

/// Encodes text written to a standard stream.
///
/// stdout (descriptor 1) uses the strict UTF-8 encoder, so a lone surrogate
/// raises `UnicodeEncodeError` exactly like CPython's `sys.stdout`. stderr
/// (descriptor 2) uses CPython's `backslashreplace` handler: a lone surrogate
/// is rendered as its `\uNNNN` escape instead of raising.
pub(crate) fn encode_std_stream_text(fd: i32, text: &str) -> Result<Vec<u8>, FileError> {
    if fd == 2 {
        let mut out = Vec::with_capacity(text.len());
        for code in str_codes(text) {
            match char::from_u32(code) {
                Some(character) => {
                    let mut buffer = [0u8; 4];
                    out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                }
                None => out.extend_from_slice(format!("\\u{code:04x}").as_bytes()),
            }
        }
        Ok(out)
    } else {
        encode_file_text(text, FileEncoding::Utf8)
    }
}

enum DecodeToken {
    Char {
        code: u32,
        start: usize,
        end: usize,
    },
    Error {
        start: usize,
        end: usize,
        reason: &'static str,
    },
    Incomplete,
    End,
}

fn decode_next(bytes: &[u8], pos: usize, encoding: FileEncoding, eof: bool) -> DecodeToken {
    if pos >= bytes.len() {
        return DecodeToken::End;
    }
    let resolved = encoding.native();
    match resolved {
        FileEncoding::Utf8 | FileEncoding::Utf8Sig => {
            let b0 = bytes[pos];
            if b0 < 0x80 {
                return DecodeToken::Char {
                    code: u32::from(b0),
                    start: pos,
                    end: pos + 1,
                };
            }
            if (0x80..=0xBF).contains(&b0) || !(0xC2..=0xF4).contains(&b0) {
                return DecodeToken::Error {
                    start: pos,
                    end: pos + 1,
                    reason: "invalid start byte",
                };
            }
            let (need, second_lo, second_hi) = match b0 {
                0xC2..=0xDF => (2usize, 0x80u8, 0xBFu8),
                0xE0 => (3, 0xA0, 0xBF),
                0xE1..=0xEC => (3, 0x80, 0xBF),
                0xED => (3, 0x80, 0x9F),
                0xEE..=0xEF => (3, 0x80, 0xBF),
                0xF0 => (4, 0x90, 0xBF),
                0xF1..=0xF3 => (4, 0x80, 0xBF),
                0xF4 => (4, 0x80, 0x8F),
                _ => unreachable!(),
            };
            for i in 1..need {
                if pos + i >= bytes.len() {
                    if eof {
                        return DecodeToken::Error {
                            start: pos,
                            end: pos + i,
                            reason: "unexpected end of data",
                        };
                    }
                    return DecodeToken::Incomplete;
                }
                let b = bytes[pos + i];
                let ok = if i == 1 {
                    b >= second_lo && b <= second_hi
                } else {
                    (0x80..=0xBF).contains(&b)
                };
                if !ok {
                    return DecodeToken::Error {
                        start: pos,
                        end: pos + i,
                        reason: "invalid continuation byte",
                    };
                }
            }
            let code = match need {
                2 => ((u32::from(b0) & 0x1F) << 6) | u32::from(bytes[pos + 1] & 0x3F),
                3 => {
                    ((u32::from(b0) & 0x0F) << 12)
                        | (u32::from(bytes[pos + 1] & 0x3F) << 6)
                        | u32::from(bytes[pos + 2] & 0x3F)
                }
                _ => {
                    ((u32::from(b0) & 0x07) << 18)
                        | (u32::from(bytes[pos + 1] & 0x3F) << 12)
                        | (u32::from(bytes[pos + 2] & 0x3F) << 6)
                        | u32::from(bytes[pos + 3] & 0x3F)
                }
            };
            DecodeToken::Char {
                code,
                start: pos,
                end: pos + need,
            }
        }
        FileEncoding::Ascii => {
            let b = bytes[pos];
            if b <= 0x7F {
                DecodeToken::Char {
                    code: u32::from(b),
                    start: pos,
                    end: pos + 1,
                }
            } else {
                DecodeToken::Error {
                    start: pos,
                    end: pos + 1,
                    reason: "ordinal not in range(128)",
                }
            }
        }
        FileEncoding::Latin1 => DecodeToken::Char {
            code: u32::from(bytes[pos]),
            start: pos,
            end: pos + 1,
        },
        FileEncoding::Iso8859_15 => {
            let ch = iso8859_15_char(bytes[pos]);
            DecodeToken::Char {
                code: u32::from(ch),
                start: pos,
                end: pos + 1,
            }
        }
        FileEncoding::Utf16Le | FileEncoding::Utf16Be => {
            let little = resolved == FileEncoding::Utf16Le;
            if pos + 2 > bytes.len() {
                if eof {
                    return DecodeToken::Error {
                        start: pos,
                        end: bytes.len(),
                        reason: "truncated data",
                    };
                }
                return DecodeToken::Incomplete;
            }
            let read_unit = |at: usize| -> u16 {
                let pair = [bytes[at], bytes[at + 1]];
                if little {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            };
            let unit = read_unit(pos);
            if (0xD800..=0xDBFF).contains(&unit) {
                if pos + 4 > bytes.len() {
                    if eof {
                        return DecodeToken::Error {
                            start: pos,
                            end: bytes.len(),
                            reason: "unexpected end of data",
                        };
                    }
                    return DecodeToken::Incomplete;
                }
                let low = read_unit(pos + 2);
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return DecodeToken::Error {
                        start: pos,
                        end: pos + 4,
                        reason: "illegal UTF-16 surrogate",
                    };
                }
                let code = 0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                DecodeToken::Char {
                    code,
                    start: pos,
                    end: pos + 4,
                }
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                DecodeToken::Error {
                    start: pos,
                    end: pos + 2,
                    reason: "illegal UTF-16 surrogate",
                }
            } else {
                DecodeToken::Char {
                    code: u32::from(unit),
                    start: pos,
                    end: pos + 2,
                }
            }
        }
        FileEncoding::Utf32Le | FileEncoding::Utf32Be => {
            let little = resolved == FileEncoding::Utf32Le;
            if pos + 4 > bytes.len() {
                if eof {
                    return DecodeToken::Error {
                        start: pos,
                        end: bytes.len(),
                        reason: "truncated data",
                    };
                }
                return DecodeToken::Incomplete;
            }
            let chunk = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
            let code = if little {
                u32::from_le_bytes(chunk)
            } else {
                u32::from_be_bytes(chunk)
            };
            if code > 0x10FFFF || (0xD800..=0xDFFF).contains(&code) {
                DecodeToken::Error {
                    start: pos,
                    end: pos + 4,
                    reason: "code point not in range(0x110000)",
                }
            } else {
                DecodeToken::Char {
                    code,
                    start: pos,
                    end: pos + 4,
                }
            }
        }
        FileEncoding::Utf16 | FileEncoding::Utf32 => unreachable!(),
    }
}

fn decode_error_token_action(
    bytes: &[u8],
    encoding: FileEncoding,
    errors: &str,
    start: usize,
    end: usize,
    reason: &str,
    base: usize,
) -> Result<String, FileError> {
    let action = error_action(errors)?;
    let mut out = String::new();
    match action {
        ErrorAction::Strict => {
            return Err(FileError::UnicodeDecode(decode_error_message(
                encoding, bytes, start, end, reason, base,
            )))
        }
        ErrorAction::Ignore => {}
        ErrorAction::Replace => push_code(&mut out, 0xFFFD),
        ErrorAction::BackslashReplace => {
            for &byte in &bytes[start..end] {
                out.push_str(&format!("\\x{byte:02x}"));
            }
        }
        ErrorAction::SurrogateEscape => {
            for &byte in &bytes[start..end] {
                push_code(&mut out, 0xDC00 + u32::from(byte));
            }
        }
        ErrorAction::XmlCharrefReplace | ErrorAction::NameReplace => {
            return Err(FileError::Type(
                "don't know how to handle UnicodeDecodeError in error callback".to_string(),
            ))
        }
    }
    Ok(out)
}

/// Decodes `bytes` with a concrete codec applying the requested error handler.
pub(crate) fn decode_file_text_errored(
    bytes: &[u8],
    encoding: FileEncoding,
    errors: &str,
) -> Result<String, FileError> {
    let mut out = String::new();
    let mut pos = 0usize;
    loop {
        match decode_next(bytes, pos, encoding, true) {
            DecodeToken::End | DecodeToken::Incomplete => break,
            DecodeToken::Char { code, end, .. } => {
                push_code(&mut out, code);
                pos = end;
            }
            DecodeToken::Error { start, end, reason } => {
                let replacement =
                    decode_error_token_action(bytes, encoding, errors, start, end, reason, 0)?;
                out.push_str(&replacement);
                pos = end.max(start + 1);
            }
        }
    }
    Ok(out)
}

/// Decodes `bytes` with a concrete codec. Any BOM has already been stripped
/// by the caller.
pub(crate) fn decode_file_text(bytes: &[u8], encoding: FileEncoding) -> Result<String, FileError> {
    decode_file_text_errored(bytes, encoding, "strict")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileClass {
    FileIO,
    BufferedReader,
    BufferedWriter,
    BufferedRandom,
    TextIOWrapper,
}

impl FileClass {
    fn tag(self) -> u8 {
        match self {
            FileClass::FileIO => 0,
            FileClass::BufferedReader => 1,
            FileClass::BufferedWriter => 2,
            FileClass::TextIOWrapper => 3,
            FileClass::BufferedRandom => 4,
        }
    }

    fn from_tag(tag: u8) -> FileClass {
        match tag {
            1 => FileClass::BufferedReader,
            2 => FileClass::BufferedWriter,
            3 => FileClass::TextIOWrapper,
            4 => FileClass::BufferedRandom,
            _ => FileClass::FileIO,
        }
    }
}

struct InterruptibleReader(std::process::ChildStdout);

impl std::io::Read for InterruptibleReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(buffer) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                crate::modules::signal_mod::dispatch_pending();
                if crate::exc::pending() {
                    return Err(std::io::Error::other("interrupted by a signal handler"));
                }
                Err(error)
            }
            other => other,
        }
    }
}

#[cfg(unix)]
impl std::os::unix::io::AsRawFd for InterruptibleReader {
    fn as_raw_fd(&self) -> std::os::unix::io::RawFd {
        self.0.as_raw_fd()
    }
}

/// Native payload of a file object: either the fully read content (read-only
/// mode), an OS handle open for writing, or an OS handle open for reading and
/// writing (`+` modes).
///
/// Text files hold read-only content as `char`s and count the cursor in
/// characters; binary files hold raw bytes and count in bytes. Read-write
/// files keep the cursor in the same unit as their read-only counterpart and
/// perform both directions on one OS handle. A file holds no Hydro values;
/// the `std::fs::File` is closed when the object is dropped, and `close()`
/// drops it explicitly (idempotent).
enum FileBody {
    Read(ReadText),
    ReadBytes(Vec<u8>),
    ReadLazy(LazyReadText),
    Write(std::fs::File),
    ReadWrite(std::fs::File),
    Pipe(std::io::BufReader<InterruptibleReader>),
    Raw(InterruptibleReader),
}

/// A fully decoded text snapshot. `text` holds the newline-translated content
/// once; `char_len` and `ascii` avoid rescanning it for every cursor update.
struct ReadText {
    text: String,
    char_len: usize,
    ascii: bool,
}

impl ReadText {
    fn new_mapped(text: String, ascii_hint: Option<bool>) -> ReadText {
        let ascii = ascii_hint.unwrap_or_else(|| text.is_ascii());
        let char_len = if ascii {
            text.len()
        } else {
            text.chars().count()
        };
        ReadText {
            text,
            char_len,
            ascii,
        }
    }

    fn byte_at_char(&self, character: usize) -> usize {
        if self.ascii {
            character.min(self.text.len())
        } else if character >= self.char_len {
            self.text.len()
        } else {
            self.text
                .char_indices()
                .nth(character)
                .map_or(self.text.len(), |(byte, _)| byte)
        }
    }
}

struct LazyReadText {
    bytes: Vec<u8>,
    encoding: FileEncoding,
    newline: NewlineMode,
    errors: String,
    bom: usize,
}

impl Drop for FileInner {
    fn drop(&mut self) {
        if !self.write_buf.is_empty() {
            let _ = flush_write_buffer(self);
        }
    }
}

struct FileInner {
    body: Option<FileBody>,
    cursor: usize,
    resolved: FileEncoding,
    bom: usize,
    descriptor: Option<std::fs::File>,
    seekable: bool,
    buffer_mode: BufferMode,
    write_buf: Vec<u8>,
    read_buf: Vec<u8>,
    read_pos: usize,
    read_eof: bool,
    raw_pos: u64,
    file_len: u64,
    bom_skip: usize,
    append: bool,
    append_end: usize,
    /// Byte offset in a [`ReadText`] snapshot corresponding to `cursor`.
    text_byte: usize,
    /// Decoded read-ahead for seekable text `ReadWrite` streams.
    decoded: String,
    decoded_pos: usize,
    decoded_eof: bool,
    decoded_ascii: bool,
    /// Packed `(byte_end << 3) | mask_bits` newline-mask events for `decoded`.
    decoded_events: Vec<u64>,
    decoded_event_idx: usize,
    /// Whether text read-ahead has moved the descriptor past `cursor`.
    text_read_dirty: bool,
    /// Cached write-buffer threshold for the plain ASCII text fast path, or 0
    /// when the stream does not satisfy its invariants.
    write_fast_cap: usize,
}

impl FileInner {
    fn new(
        body: Option<FileBody>,
        cursor: usize,
        resolved: FileEncoding,
        bom: usize,
        descriptor: Option<std::fs::File>,
    ) -> Self {
        Self {
            body,
            cursor,
            resolved,
            bom,
            descriptor,
            seekable: false,
            buffer_mode: BufferMode::Unbuffered,
            write_buf: Vec::new(),
            read_buf: Vec::new(),
            read_pos: 0,
            read_eof: false,
            raw_pos: 0,
            file_len: 0,
            bom_skip: 0,
            append: false,
            append_end: cursor,
            text_byte: 0,
            decoded: String::new(),
            decoded_pos: 0,
            decoded_eof: false,
            decoded_ascii: true,
            decoded_events: Vec::new(),
            decoded_event_idx: 0,
            text_read_dirty: false,
            write_fast_cap: 0,
        }
    }
}

/// Threshold for the single-lock plain ASCII text write path, or 0 when the
/// stream needs the full newline/encoding/read-state machinery.
fn write_fast_cap(
    binary: bool,
    writable: bool,
    encoding: FileEncoding,
    newline: NewlineMode,
    inner: &FileInner,
) -> usize {
    if binary
        || !writable
        || !inner.seekable
        || inner.append
        || !matches!(
            newline,
            NewlineMode::Universal | NewlineMode::Untranslated | NewlineMode::Lf
        )
        || encoding.writes_bom()
        || !matches!(inner.resolved, FileEncoding::Utf8 | FileEncoding::Ascii)
        || !matches!(inner.body.as_ref(), Some(FileBody::Write(_)))
        || inner.text_read_dirty
        || !inner.read_buf.is_empty()
        || !inner.decoded.is_empty()
        || inner.decoded_eof
        || inner.buffer_mode == BufferMode::LineBuffered
    {
        return 0;
    }
    buffer_capacity(inner.buffer_mode).unwrap_or(0)
}

/// How `file.name` should present a file's origin: bytes paths stay bytes,
/// descriptor-opened files report their integer fd.
#[derive(Clone)]
pub(crate) enum PathDisplay {
    Bytes(Vec<u8>),
    Fd(i32),
}

pub(crate) struct FileState {
    inner: Arc<Mutex<FileInner>>,
    path: String,
    path_display: Mutex<Option<PathDisplay>>,
    writable: bool,
    mode: char,
    binary: bool,
    encoding: FileEncoding,
    newline: NewlineMode,
    errors: String,
    class: AtomicU8,
    newline_mask: AtomicU8,
    encoding_display: Mutex<Option<String>>,
    plus: bool,
}

/// Universal-newline translation (`newline=None`) plus the kinds seen.
fn translate_universal_newlines(text: &str) -> (String, u8) {
    let mut out = String::with_capacity(text.len());
    let mut mask = 0u8;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
                mask |= 4;
            } else {
                mask |= 2;
            }
            out.push('\n');
        } else {
            if ch == '\n' {
                mask |= 1;
            }
            out.push(ch);
        }
    }
    (out, mask)
}

fn untranslated_newline_mask(text: &str) -> u8 {
    let mut mask = 0u8;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
                mask |= 4;
            } else {
                mask |= 2;
            }
        } else if ch == '\n' {
            mask |= 1;
        }
    }
    mask
}

fn translate_read_newlines(text: &str, mode: NewlineMode) -> (String, u8) {
    match mode {
        NewlineMode::Universal => translate_universal_newlines(text),
        NewlineMode::Untranslated => (text.to_string(), untranslated_newline_mask(text)),
        _ => (text.to_string(), 0),
    }
}

/// Owned newline translation that preserves the mask when no CRLF folding
/// rewrite is needed.
fn translate_read_newlines_owned(text: String, mode: NewlineMode) -> (String, u8) {
    match mode {
        NewlineMode::Universal => {
            if !text.contains('\r') {
                let mask = if text.contains('\n') { 1 } else { 0 };
                return (text, mask);
            }
            translate_universal_newlines(&text)
        }
        NewlineMode::Untranslated => {
            let mask = untranslated_newline_mask(&text);
            (text, mask)
        }
        _ => (text, 0),
    }
}

fn translate_write_newlines<'a>(text: &'a str, mode: NewlineMode) -> Cow<'a, str> {
    match mode {
        NewlineMode::Cr if text.contains('\n') => Cow::Owned(text.replace('\n', "\r")),
        NewlineMode::CrLf if text.contains('\n') => Cow::Owned(text.replace('\n', "\r\n")),
        _ => Cow::Borrowed(text),
    }
}

/// Live file streams registered for process-exit flushing.
static LIVE_FILE_STREAMS: std::sync::OnceLock<Mutex<Vec<std::sync::Weak<Mutex<FileInner>>>>> =
    std::sync::OnceLock::new();

#[cfg(unix)]
extern "C" fn flush_files_at_exit() {
    if let Some(registry) = LIVE_FILE_STREAMS.get() {
        let mut live = registry.lock().unwrap_or_else(|p| p.into_inner());
        live.retain(|weak| weak.strong_count() > 0);
        for weak in live.iter() {
            if let Some(inner) = weak.upgrade() {
                let mut guard = inner.lock().unwrap_or_else(|p| p.into_inner());
                let _ = flush_write_buffer(&mut guard);
            }
        }
    }
}

fn live_inner(inner: FileInner) -> Arc<Mutex<FileInner>> {
    let arc = Arc::new(Mutex::new(inner));
    let registry = LIVE_FILE_STREAMS.get_or_init(|| {
        #[cfg(unix)]
        {
            // SAFETY: `atexit` only records the callback address.
            unsafe {
                libc::atexit(flush_files_at_exit);
            }
        }
        Mutex::new(Vec::new())
    });
    let mut live = registry.lock().unwrap_or_else(|p| p.into_inner());
    if live.len() >= 64 {
        live.retain(|weak| weak.strong_count() > 0);
    }
    live.push(Arc::downgrade(&arc));
    arc
}

/// Decodes `bytes` with newline translation and line splitting, stopping at
/// `max_chars` output characters or the first line ending when `line` is set.
enum DStatus {
    Done,
    NeedMore,
}

struct DOut {
    text: String,
    consumed: usize,
    mask: u8,
    status: DStatus,
}

#[allow(clippy::too_many_arguments)]
fn decode_text_pipeline(
    bytes: &[u8],
    encoding: FileEncoding,
    errors: &str,
    newline: NewlineMode,
    line: bool,
    max_chars: Option<usize>,
    eof: bool,
    base: usize,
    mut event_log: Option<&mut Vec<u64>>,
) -> Result<DOut, FileError> {
    macro_rules! record_event {
        ($pos:expr, $bits:expr) => {
            if let Some(log) = event_log.as_mut() {
                (**log).push((($pos as u64) << 3) | ($bits as u64));
            }
        };
    }
    let mut out = String::new();
    let mut out_count = 0usize;
    let mut committed = 0usize;
    let mut pos = 0usize;
    let mut mask = 0u8;
    let mut peeked: Option<DecodeToken> = None;
    let mut crlf_prev_cr = false;
    loop {
        if max_chars.is_some_and(|m| out_count >= m) {
            return Ok(DOut {
                text: out,
                consumed: committed,
                mask,
                status: DStatus::Done,
            });
        }
        let tok = match peeked.take() {
            Some(t) => t,
            None => decode_next(bytes, pos, encoding, eof),
        };
        match tok {
            DecodeToken::End => {
                return Ok(DOut {
                    text: out,
                    consumed: committed,
                    mask,
                    status: if eof {
                        DStatus::Done
                    } else {
                        DStatus::NeedMore
                    },
                });
            }
            DecodeToken::Incomplete => {
                return Ok(DOut {
                    text: out,
                    consumed: committed,
                    mask,
                    status: DStatus::NeedMore,
                });
            }
            DecodeToken::Error { start, end, reason } => {
                let replacement =
                    decode_error_token_action(bytes, encoding, errors, start, end, reason, base)?;
                out.push_str(&replacement);
                out_count += replacement.chars().count();
                committed = end;
                pos = end;
                crlf_prev_cr = false;
                continue;
            }
            DecodeToken::Char { code, start, end } => {
                let _ = start;
                match newline {
                    NewlineMode::Universal => {
                        if code == 0x0D {
                            let next = decode_next(bytes, end, encoding, eof);
                            match &next {
                                DecodeToken::End | DecodeToken::Incomplete if !eof => {
                                    return Ok(DOut {
                                        text: out,
                                        consumed: committed,
                                        mask,
                                        status: DStatus::NeedMore,
                                    });
                                }
                                DecodeToken::Char {
                                    code: 0x0A,
                                    end: e2,
                                    ..
                                } => {
                                    push_code(&mut out, 0x0A);
                                    out_count += 1;
                                    mask |= 4;
                                    record_event!(out.len(), 4);
                                    committed = *e2;
                                    pos = *e2;
                                    if line {
                                        return Ok(DOut {
                                            text: out,
                                            consumed: committed,
                                            mask,
                                            status: DStatus::Done,
                                        });
                                    }
                                    crlf_prev_cr = false;
                                    continue;
                                }
                                _ => {
                                    push_code(&mut out, 0x0A);
                                    out_count += 1;
                                    mask |= 2;
                                    record_event!(out.len(), 2);
                                    committed = end;
                                    pos = end;
                                    if matches!(
                                        &next,
                                        DecodeToken::Char { .. } | DecodeToken::Error { .. }
                                    ) {
                                        peeked = Some(next);
                                    }
                                    if line {
                                        return Ok(DOut {
                                            text: out,
                                            consumed: committed,
                                            mask,
                                            status: DStatus::Done,
                                        });
                                    }
                                    crlf_prev_cr = false;
                                    continue;
                                }
                            }
                        }
                        if line {
                            if code == 0x0A {
                                push_code(&mut out, 0x0A);
                                mask |= 1;
                                record_event!(out.len(), 1);
                                committed = end;
                                return Ok(DOut {
                                    text: out,
                                    consumed: committed,
                                    mask,
                                    status: DStatus::Done,
                                });
                            }
                            push_code(&mut out, code);
                            out_count += 1;
                            committed = end;
                            pos = end;
                            if max_chars.is_some_and(|m| out_count >= m) {
                                return Ok(DOut {
                                    text: out,
                                    consumed: committed,
                                    mask,
                                    status: DStatus::Done,
                                });
                            }
                            continue;
                        }
                        push_code(&mut out, code);
                        out_count += 1;
                        if code == 0x0A {
                            mask |= 1;
                            record_event!(out.len(), 1);
                        }
                        committed = end;
                        pos = end;
                        if max_chars.is_some_and(|m| out_count >= m) {
                            return Ok(DOut {
                                text: out,
                                consumed: committed,
                                mask,
                                status: DStatus::Done,
                            });
                        }
                    }
                    NewlineMode::Untranslated => {
                        if code == 0x0D {
                            if max_chars.is_some_and(|m| out_count + 1 >= m) {
                                push_code(&mut out, 0x0D);
                                mask |= 2;
                                record_event!(out.len(), 2);
                                committed = end;
                                return Ok(DOut {
                                    text: out,
                                    consumed: committed,
                                    mask,
                                    status: DStatus::Done,
                                });
                            }
                            let next = decode_next(bytes, end, encoding, eof);
                            match &next {
                                DecodeToken::End | DecodeToken::Incomplete if !eof => {
                                    return Ok(DOut {
                                        text: out,
                                        consumed: committed,
                                        mask,
                                        status: DStatus::NeedMore,
                                    });
                                }
                                DecodeToken::Char {
                                    code: 0x0A,
                                    end: e2,
                                    ..
                                } => {
                                    push_code(&mut out, 0x0D);
                                    push_code(&mut out, 0x0A);
                                    out_count += 2;
                                    mask |= 4;
                                    record_event!(out.len(), 4);
                                    committed = *e2;
                                    pos = *e2;
                                    crlf_prev_cr = false;
                                    if line {
                                        return Ok(DOut {
                                            text: out,
                                            consumed: committed,
                                            mask,
                                            status: DStatus::Done,
                                        });
                                    }
                                    if max_chars.is_some_and(|m| out_count >= m) {
                                        return Ok(DOut {
                                            text: out,
                                            consumed: committed,
                                            mask,
                                            status: DStatus::Done,
                                        });
                                    }
                                    continue;
                                }
                                _ => {
                                    push_code(&mut out, 0x0D);
                                    out_count += 1;
                                    mask |= 2;
                                    record_event!(out.len(), 2);
                                    committed = end;
                                    pos = end;
                                    crlf_prev_cr = false;
                                    if matches!(
                                        &next,
                                        DecodeToken::Char { .. } | DecodeToken::Error { .. }
                                    ) {
                                        peeked = Some(next);
                                    }
                                    if line {
                                        return Ok(DOut {
                                            text: out,
                                            consumed: committed,
                                            mask,
                                            status: DStatus::Done,
                                        });
                                    }
                                    if max_chars.is_some_and(|m| out_count >= m) {
                                        return Ok(DOut {
                                            text: out,
                                            consumed: committed,
                                            mask,
                                            status: DStatus::Done,
                                        });
                                    }
                                    continue;
                                }
                            }
                        }
                        if code == 0x0A {
                            push_code(&mut out, 0x0A);
                            out_count += 1;
                            mask |= 1;
                            record_event!(out.len(), 1);
                            committed = end;
                            pos = end;
                            crlf_prev_cr = false;
                            if line {
                                return Ok(DOut {
                                    text: out,
                                    consumed: committed,
                                    mask,
                                    status: DStatus::Done,
                                });
                            }
                            if max_chars.is_some_and(|m| out_count >= m) {
                                return Ok(DOut {
                                    text: out,
                                    consumed: committed,
                                    mask,
                                    status: DStatus::Done,
                                });
                            }
                            continue;
                        }
                        crlf_prev_cr = false;
                        push_code(&mut out, code);
                        out_count += 1;
                        committed = end;
                        pos = end;
                        if max_chars.is_some_and(|m| out_count >= m) {
                            return Ok(DOut {
                                text: out,
                                consumed: committed,
                                mask,
                                status: DStatus::Done,
                            });
                        }
                    }
                    NewlineMode::Lf => {
                        push_code(&mut out, code);
                        out_count += 1;
                        committed = end;
                        pos = end;
                        if (line && code == 0x0A) || max_chars.is_some_and(|m| out_count >= m) {
                            return Ok(DOut {
                                text: out,
                                consumed: committed,
                                mask,
                                status: DStatus::Done,
                            });
                        }
                    }
                    NewlineMode::Cr => {
                        push_code(&mut out, code);
                        out_count += 1;
                        committed = end;
                        pos = end;
                        if (line && code == 0x0D) || max_chars.is_some_and(|m| out_count >= m) {
                            return Ok(DOut {
                                text: out,
                                consumed: committed,
                                mask,
                                status: DStatus::Done,
                            });
                        }
                    }
                    NewlineMode::CrLf => {
                        let is_cr = code == 0x0D;
                        let is_lf = code == 0x0A;
                        if is_cr && !eof && !max_chars.is_some_and(|m| out_count + 1 >= m) {
                            let next = decode_next(bytes, end, encoding, eof);
                            match &next {
                                DecodeToken::End | DecodeToken::Incomplete => {
                                    return Ok(DOut {
                                        text: out,
                                        consumed: committed,
                                        mask,
                                        status: DStatus::NeedMore,
                                    });
                                }
                                _ => {
                                    if matches!(
                                        &next,
                                        DecodeToken::Char { .. } | DecodeToken::Error { .. }
                                    ) {
                                        peeked = Some(next);
                                    }
                                }
                            }
                        }
                        push_code(&mut out, code);
                        out_count += 1;
                        committed = end;
                        pos = end;
                        let ends = line && is_lf && crlf_prev_cr;
                        crlf_prev_cr = is_cr && !ends;
                        if ends || max_chars.is_some_and(|m| out_count >= m) {
                            return Ok(DOut {
                                text: out,
                                consumed: committed,
                                mask,
                                status: DStatus::Done,
                            });
                        }
                    }
                }
            }
        }
    }
}

/// Length of the LF-terminated line at the head of `bytes` (including the
/// newline), or `bytes.len()` when none is present.
///
/// Word-at-a-time zero-byte scan for the common LF/universal snapshot path;
/// returns the same value as `find_line_end_bytes(bytes, Lf).0`.
#[inline(always)]
fn find_lf_end(bytes: &[u8]) -> usize {
    const LF_WORD: u64 = u64::from_le_bytes([b'\n'; 8]);
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut index = 0usize;
    while index + 8 <= len {
        // SAFETY: `index + 8 <= len`, and `read_unaligned` accepts any
        // alignment.
        let word = u64::from_le(unsafe { (ptr.add(index) as *const u64).read_unaligned() });
        let x = word ^ LF_WORD;
        let mask = x.wrapping_sub(ONES) & !x & HIGHS;
        if mask != 0 {
            return index + ((mask.trailing_zeros() >> 3) as usize) + 1;
        }
        index += 8;
    }
    while index < len {
        // SAFETY: `index < len`.
        if unsafe { *bytes.get_unchecked(index) } == b'\n' {
            return index + 1;
        }
        index += 1;
    }
    len
}

fn find_line_end_bytes(bytes: &[u8], newline: NewlineMode) -> (usize, bool) {
    match newline {
        NewlineMode::Universal | NewlineMode::Lf => match bytes.iter().position(|&b| b == b'\n') {
            Some(index) => (index + 1, true),
            None => (bytes.len(), false),
        },
        NewlineMode::Cr => match bytes.iter().position(|&b| b == b'\r') {
            Some(index) => (index + 1, true),
            None => (bytes.len(), false),
        },
        NewlineMode::Untranslated => {
            for (index, &byte) in bytes.iter().enumerate() {
                if byte == b'\n' {
                    return (index + 1, true);
                }
                if byte == b'\r' {
                    if index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
                        return (index + 2, true);
                    }
                    return (index + 1, true);
                }
            }
            (bytes.len(), false)
        }
        NewlineMode::CrLf => {
            for index in 0..bytes.len() {
                if bytes[index] == b'\n' && index > 0 && bytes[index - 1] == b'\r' {
                    return (index + 1, true);
                }
            }
            (bytes.len(), false)
        }
    }
}
impl FileState {
    #[allow(clippy::too_many_arguments)]
    fn make(
        mut inner: FileInner,
        path: String,
        mode: char,
        binary: bool,
        encoding: FileEncoding,
        config: &FileConfig,
        writable: bool,
        class: FileClass,
    ) -> FileState {
        inner.write_fast_cap = write_fast_cap(binary, writable, encoding, config.newline, &inner);
        let plus = writable && matches!(inner.body.as_ref(), Some(FileBody::ReadWrite(_)));
        FileState {
            inner: live_inner(inner),
            path,
            mode,
            binary,
            encoding,
            newline: config.newline,
            errors: config.errors.clone(),
            class: AtomicU8::new(class.tag()),
            newline_mask: AtomicU8::new(0),
            path_display: Mutex::new(None),
            writable,
            encoding_display: Mutex::new(None),
            plus,
        }
    }

    fn new_read(path: String, content: String) -> FileState {
        FileState::new_read_with_encoding(path, content, FileEncoding::Utf8)
    }

    fn new_read_with_encoding(path: String, content: String, encoding: FileEncoding) -> FileState {
        let (content, newline_mask) =
            translate_read_newlines_owned(content, NewlineMode::Universal);
        let config = FileConfig::unbuffered();
        let mut inner = FileInner::new(
            Some(FileBody::Read(ReadText::new_mapped(content, None))),
            0,
            encoding,
            0,
            std::fs::File::open(&path).ok(),
        );
        inner.seekable = true;
        let state = FileState::make(
            inner,
            path,
            'r',
            false,
            encoding,
            &config,
            false,
            FileClass::TextIOWrapper,
        );
        state
            .newline_mask
            .store(newline_mask, std::sync::atomic::Ordering::Release);
        state
    }

    fn new_read_bytes(path: String, content: Vec<u8>) -> FileState {
        let config = FileConfig::unbuffered();
        let mut inner = FileInner::new(
            Some(FileBody::ReadBytes(content)),
            0,
            FileEncoding::Utf8,
            0,
            std::fs::File::open(&path).ok(),
        );
        inner.seekable = true;
        FileState::make(
            inner,
            path,
            'r',
            true,
            FileEncoding::Utf8,
            &config,
            false,
            FileClass::BufferedReader,
        )
    }

    fn new_read_lazy(
        path: String,
        content: Vec<u8>,
        encoding: FileEncoding,
        resolved: FileEncoding,
        bom: usize,
        config: &FileConfig,
    ) -> FileState {
        let mut inner = FileInner::new(
            Some(FileBody::ReadLazy(LazyReadText {
                bytes: content,
                encoding: resolved,
                newline: config.newline,
                errors: config.errors.clone(),
                bom,
            })),
            0,
            resolved,
            bom,
            std::fs::File::open(&path).ok(),
        );
        inner.seekable = true;
        FileState::make(
            inner,
            path,
            'r',
            false,
            encoding,
            config,
            false,
            FileClass::TextIOWrapper,
        )
    }

    fn new_pipe(reader: std::process::ChildStdout, binary: bool) -> FileState {
        let config = FileConfig::unbuffered();
        let inner = FileInner::new(
            Some(FileBody::Pipe(std::io::BufReader::new(
                InterruptibleReader(reader),
            ))),
            0,
            FileEncoding::Utf8,
            0,
            None,
        );
        FileState::make(
            inner,
            "<pipe>".to_string(),
            'r',
            binary,
            FileEncoding::Utf8,
            &config,
            false,
            if binary {
                FileClass::BufferedReader
            } else {
                FileClass::TextIOWrapper
            },
        )
    }

    #[cfg(unix)]
    fn new_fd_read(
        path: String,
        mode: char,
        fd: std::os::unix::io::RawFd,
        binary: bool,
        encoding: FileEncoding,
        config: &FileConfig,
    ) -> FileState {
        use std::io::Seek as _;
        use std::os::fd::{FromRawFd as _, IntoRawFd as _, OwnedFd};
        // SAFETY: the caller transfers ownership of a valid open descriptor.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let (seekable, len, pos) = probe_file(&mut file);
        if seekable {
            if binary {
                let mut inner = FileInner::new(
                    Some(FileBody::ReadWrite(file)),
                    usize::try_from(pos).unwrap_or(usize::MAX),
                    encoding.native(),
                    0,
                    None,
                );
                inner.seekable = true;
                inner.buffer_mode = config.buffer;
                inner.raw_pos = pos;
                inner.file_len = len;
                inner.append = mode == 'a';
                inner.append_end = inner.cursor;
                let class = if config.buffer == BufferMode::Unbuffered {
                    FileClass::FileIO
                } else {
                    FileClass::BufferedReader
                };
                return FileState::make(inner, path, mode, binary, encoding, config, false, class);
            }
            let (resolved, bom) = if pos == 0 {
                detect_bom_in_file(&mut file, encoding).unwrap_or((encoding.native(), 0))
            } else {
                (encoding.native(), 0)
            };
            let _ = file.seek(std::io::SeekFrom::Start(pos));
            let cursor = if pos == 0 {
                0
            } else if let Some(chars) = count_text_prefix(&mut file, resolved, pos) {
                chars
            } else {
                usize::try_from(pos).unwrap_or(usize::MAX)
            };
            let mut inner =
                FileInner::new(Some(FileBody::ReadWrite(file)), cursor, resolved, bom, None);
            inner.seekable = true;
            inner.buffer_mode = config.buffer;
            inner.raw_pos = pos;
            inner.file_len = len;
            inner.bom_skip = if pos == 0 { bom } else { 0 };
            inner.append = mode == 'a';
            inner.append_end = cursor;
            return FileState::make(
                inner,
                path,
                mode,
                binary,
                encoding,
                config,
                false,
                FileClass::TextIOWrapper,
            );
        }
        let owned = unsafe { OwnedFd::from_raw_fd(file.into_raw_fd()) };
        let reader = InterruptibleReader(std::process::ChildStdout::from(owned));
        let buffered = config.buffer != BufferMode::Unbuffered;
        let body = if buffered {
            FileBody::Pipe(std::io::BufReader::new(reader))
        } else {
            FileBody::Raw(reader)
        };
        let class = if !buffered {
            FileClass::FileIO
        } else if binary {
            FileClass::BufferedReader
        } else {
            FileClass::TextIOWrapper
        };
        let inner = FileInner::new(Some(body), 0, encoding.native(), 0, None);
        FileState::make(inner, path, mode, binary, encoding, config, false, class)
    }

    fn new_write(
        path: String,
        mode: char,
        file: std::fs::File,
        binary: bool,
        encoding: FileEncoding,
        config: &FileConfig,
    ) -> FileState {
        use std::io::Seek as _;
        let mut file = file;
        let (seekable, mut len, mut pos) = probe_file(&mut file);
        if seekable && mode == 'a' {
            if let Ok(end) = file.seek(std::io::SeekFrom::End(0)) {
                pos = end;
                if end > len {
                    len = end;
                }
            }
        }
        let (resolved, bom) = if binary {
            (FileEncoding::Utf8, 0)
        } else {
            (encoding.native(), 0)
        };
        let mut cursor = if binary {
            usize::try_from(pos).unwrap_or(usize::MAX)
        } else if mode == 'a' && seekable {
            if let Some(chars) = count_text_file_chars(&path, &file, encoding, config) {
                chars
            } else {
                usize::try_from(len).unwrap_or(usize::MAX)
            }
        } else {
            0
        };
        if !binary && seekable && mode != 'a' {
            cursor = 0;
        }
        let mut inner = FileInner::new(Some(FileBody::Write(file)), cursor, resolved, bom, None);
        inner.seekable = seekable;
        inner.buffer_mode = config.buffer;
        inner.raw_pos = pos;
        inner.file_len = len;
        inner.append = mode == 'a';
        inner.append_end = cursor;
        let class = if binary {
            FileClass::BufferedWriter
        } else {
            FileClass::TextIOWrapper
        };
        FileState::make(inner, path, mode, binary, encoding, config, true, class)
    }

    fn new_read_write(
        path: String,
        mode: char,
        mut file: std::fs::File,
        binary: bool,
        encoding: FileEncoding,
        config: &FileConfig,
    ) -> FileState {
        use std::io::{Read as _, Seek as _};
        let (seekable, mut len, pos) = probe_file(&mut file);
        let (resolved, bom) = if binary {
            (FileEncoding::Utf8, 0)
        } else if !seekable {
            (encoding.native(), 0)
        } else {
            detect_bom_in_file(&mut file, encoding).unwrap_or((encoding.native(), 0))
        };
        let mut cursor = 0usize;
        let mut append_end = 0usize;
        let mut raw_pos = pos;
        let mut bom_skip = 0usize;
        if seekable {
            if mode == 'a' {
                if let Ok(end) = file.seek(std::io::SeekFrom::End(0)) {
                    raw_pos = end;
                    if end > len {
                        len = end;
                    }
                }
                if binary {
                    cursor = usize::try_from(raw_pos).unwrap_or(usize::MAX);
                } else {
                    let mut bytes = Vec::new();
                    if file.seek(std::io::SeekFrom::Start(0)).is_ok()
                        && file.read_to_end(&mut bytes).is_ok()
                    {
                        let skip = bom.min(bytes.len());
                        if let Ok(text) =
                            decode_file_text_errored(&bytes[skip..], resolved, &config.errors)
                        {
                            let (translated, _) = translate_read_newlines(&text, config.newline);
                            cursor = translated.chars().count();
                        } else {
                            cursor = usize::try_from(raw_pos).unwrap_or(usize::MAX);
                        }
                    }
                    let _ = file.seek(std::io::SeekFrom::End(0));
                }
                append_end = cursor;
                bom_skip = 0;
            } else {
                let _ = file.seek(std::io::SeekFrom::Start(pos));
                if binary {
                    cursor = usize::try_from(pos).unwrap_or(usize::MAX);
                } else if pos == 0 {
                    cursor = 0;
                    bom_skip = bom;
                } else {
                    cursor = count_text_prefix(&mut file, resolved, pos).unwrap_or(0);
                }
                let _ = file.seek(std::io::SeekFrom::Start(pos));
            }
        }
        let mut inner =
            FileInner::new(Some(FileBody::ReadWrite(file)), cursor, resolved, bom, None);
        inner.seekable = seekable;
        inner.buffer_mode = config.buffer;
        inner.raw_pos = raw_pos;
        inner.file_len = len;
        inner.bom_skip = bom_skip;
        inner.append = mode == 'a';
        inner.append_end = append_end;
        let class = if binary {
            if config.buffer == BufferMode::Unbuffered {
                FileClass::FileIO
            } else {
                FileClass::BufferedWriter
            }
        } else {
            FileClass::TextIOWrapper
        };
        FileState::make(inner, path, mode, binary, encoding, config, true, class)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FileInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn path_display_value(&self) -> Option<PathDisplay> {
        self.path_display
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn set_path_display(&self, display: PathDisplay) {
        *self
            .path_display
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(display);
    }

    pub(crate) fn mode(&self) -> char {
        self.mode
    }

    pub(crate) fn binary(&self) -> bool {
        self.binary
    }

    /// Whether this stream was opened with `+` (both reading and writing).
    pub(crate) fn plus_mode(&self) -> bool {
        self.plus
    }

    pub(crate) fn encoding_display(&self) -> Option<String> {
        self.encoding_display
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn set_encoding_display(&self, display: Option<String>) {
        *self
            .encoding_display
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = display;
    }

    pub(crate) fn newlines_report(&self) -> i64 {
        let cursor = self.lock().cursor;
        if cursor == 0 {
            return NONE;
        }
        let mask = self.newline_mask.load(std::sync::atomic::Ordering::Acquire);
        if mask == 0 {
            return NONE;
        }
        let mut kinds = Vec::new();
        if mask & 2 != 0 {
            kinds.push(str_from_bytes(b"\r"));
        }
        if mask & 1 != 0 {
            kinds.push(str_from_bytes(b"\n"));
        }
        if mask & 4 != 0 {
            kinds.push(str_from_bytes(b"\r\n"));
        }
        let roots = crate::heap::root_values(&kinds);
        let result = if kinds.len() == 1 {
            kinds[0]
        } else {
            tuple_new(kinds)
        };
        crate::heap::release_roots(roots);
        result
    }

    pub(crate) fn is_read_write(&self) -> bool {
        let inner = self.lock();
        match inner.body.as_ref() {
            Some(FileBody::ReadWrite(file)) => {
                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd as _;
                    // SAFETY: `fcntl(F_GETFL)` only reads descriptor flags.
                    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
                    flags >= 0 && (flags & libc::O_ACCMODE) != libc::O_RDONLY
                }
                #[cfg(not(unix))]
                {
                    true
                }
            }
            _ => false,
        }
    }

    pub(crate) fn is_pipe(&self) -> bool {
        let inner = self.lock();
        match inner.body.as_ref() {
            Some(FileBody::Pipe(_)) | Some(FileBody::Raw(_)) => true,
            Some(FileBody::ReadWrite(_)) | Some(FileBody::Write(_)) => !inner.seekable,
            _ => false,
        }
    }

    pub(crate) fn is_seekable(&self) -> bool {
        let inner = self.lock();
        match inner.body.as_ref() {
            Some(FileBody::Read(_))
            | Some(FileBody::ReadBytes(_))
            | Some(FileBody::ReadLazy(_)) => true,
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_)) => inner.seekable,
            Some(FileBody::Pipe(_)) | Some(FileBody::Raw(_)) | None => false,
        }
    }

    pub(crate) fn is_readable(&self) -> bool {
        let inner = self.lock();
        matches!(
            inner.body.as_ref(),
            Some(FileBody::Read(_))
                | Some(FileBody::ReadBytes(_))
                | Some(FileBody::ReadLazy(_))
                | Some(FileBody::ReadWrite(_))
                | Some(FileBody::Pipe(_))
                | Some(FileBody::Raw(_))
        )
    }

    pub(crate) fn is_writable(&self) -> bool {
        if !self.writable {
            return false;
        }
        let inner = self.lock();
        matches!(
            inner.body.as_ref(),
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_))
        )
    }

    pub(crate) fn class(&self) -> FileClass {
        FileClass::from_tag(self.class.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub(crate) fn set_class(&self, class: FileClass) {
        self.class
            .store(class.tag(), std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn closed(&self) -> bool {
        self.lock().body.is_none()
    }

    pub(crate) fn close(&self) {
        let mut inner = self.lock();
        if inner.body.is_none() {
            return;
        }
        let _ = flush_write_buffer(&mut inner);
        if let Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file)) = inner.body.as_mut() {
            use std::io::Write as _;
            let _ = file.flush();
        }
        inner.write_buf.clear();
        inner.read_buf.clear();
        inner.read_pos = 0;
        reset_decoded(&mut inner);
        inner.text_read_dirty = false;
        inner.body = None;
        inner.descriptor = None;
    }

    pub(crate) fn flush(&self) -> Result<(), FileError> {
        let mut inner = self.lock();
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        let is_live = matches!(
            inner.body.as_ref(),
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_))
        );
        if !is_live {
            return Ok(());
        }
        if inner.seekable {
            flush_write_buffer(&mut inner)?;
        }
        let (Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file))) = inner.body.as_mut()
        else {
            return Ok(());
        };
        use std::io::Write as _;
        file.flush()
            .map_err(|error| FileError::Os(error.to_string()))
    }

    pub(crate) fn fileno(&self) -> Result<i32, FileError> {
        let mut inner = self.lock();
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        if matches!(
            inner.body.as_ref(),
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_))
        ) && !inner.write_buf.is_empty()
            && inner.seekable
        {
            flush_write_buffer(&mut inner)?;
        }
        match &inner.body {
            Some(FileBody::Pipe(reader)) => {
                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd as _;
                    Ok(reader.get_ref().as_raw_fd())
                }
                #[cfg(not(unix))]
                {
                    Err(FileError::Os("fileno is unsupported".to_string()))
                }
            }
            Some(FileBody::Raw(reader)) => {
                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd as _;
                    Ok(reader.as_raw_fd())
                }
                #[cfg(not(unix))]
                {
                    Err(FileError::Os("fileno is unsupported".to_string()))
                }
            }
            Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file)) => {
                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd as _;
                    Ok(file.as_raw_fd())
                }
                #[cfg(not(unix))]
                {
                    Err(FileError::Os("fileno is unsupported".to_string()))
                }
            }
            Some(FileBody::Read(_))
            | Some(FileBody::ReadBytes(_))
            | Some(FileBody::ReadLazy(_)) => {
                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd as _;
                    match inner.descriptor.as_ref() {
                        Some(file) => Ok(file.as_raw_fd()),
                        None => Err(FileError::Os("Bad file descriptor".to_string())),
                    }
                }
                #[cfg(not(unix))]
                {
                    Err(FileError::Os("fileno is unsupported".to_string()))
                }
            }
            None => Err(FileError::Closed),
        }
    }

    pub(crate) fn isatty(&self) -> Result<bool, FileError> {
        let inner = self.lock();
        match &inner.body {
            #[cfg(unix)]
            Some(FileBody::Pipe(reader)) => {
                use std::os::unix::io::AsRawFd as _;
                // SAFETY: `isatty` only inspects the descriptor.
                Ok(unsafe { libc::isatty(reader.get_ref().as_raw_fd()) } == 1)
            }
            #[cfg(unix)]
            Some(FileBody::Raw(reader)) => {
                use std::os::unix::io::AsRawFd as _;
                // SAFETY: `isatty` only inspects the descriptor.
                Ok(unsafe { libc::isatty(reader.as_raw_fd()) } == 1)
            }
            #[cfg(unix)]
            Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file)) => {
                use std::os::unix::io::AsRawFd as _;
                // SAFETY: `isatty` only inspects the descriptor.
                Ok(unsafe { libc::isatty(file.as_raw_fd()) } == 1)
            }
            Some(FileBody::Read(_))
            | Some(FileBody::ReadBytes(_))
            | Some(FileBody::ReadLazy(_)) => Ok(false),
            #[cfg(not(unix))]
            Some(_) => Ok(false),
            None => Err(FileError::Closed),
        }
    }

    pub(crate) fn tell(&self) -> Result<usize, FileError> {
        let mut inner = self.lock();
        match &inner.body {
            None => Err(FileError::Closed),
            Some(FileBody::Pipe(_)) | Some(FileBody::Raw(_)) => {
                Err(FileError::Os("Illegal seek (os error 29)".to_string()))
            }
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_)) => {
                if !inner.seekable {
                    return Err(FileError::Os("Illegal seek (os error 29)".to_string()));
                }
                if !inner.write_buf.is_empty() {
                    flush_write_buffer(&mut inner)?;
                }
                Ok(inner.cursor)
            }
            Some(_) => Ok(inner.cursor),
        }
    }

    fn apply_mask(&self, mask: u8) {
        if mask != 0 {
            self.newline_mask
                .fetch_or(mask, std::sync::atomic::Ordering::AcqRel);
        }
    }

    pub(crate) fn read(&self, limit: Option<i64>) -> Result<String, FileError> {
        let mut inner = self.lock();
        let binary = self.binary;
        let newline = self.newline;
        let resolved = inner.resolved;
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        if matches!(inner.body.as_ref(), Some(FileBody::Read(_))) {
            let FileInner {
                body,
                cursor,
                text_byte,
                ..
            } = &mut *inner;
            let Some(FileBody::Read(body)) = body.as_mut() else {
                unreachable!()
            };
            let start = *cursor;
            if start >= body.char_len {
                return Ok(String::new());
            }
            let max = limit_to_usize(limit);
            let end_char = match max {
                Some(limit) => start.saturating_add(limit).min(body.char_len),
                None => body.char_len,
            };
            let start_byte = *text_byte;
            if body.ascii {
                let end_byte = end_char;
                let text = body.text[start_byte..end_byte].to_string();
                *cursor = end_char;
                *text_byte = end_byte;
                return Ok(text);
            }
            let (end_byte, taken) = scan_chars_to(&body.text, start_byte, Some(end_char - start));
            let text = body.text[start_byte..end_byte].to_string();
            *cursor = start.saturating_add(taken);
            *text_byte = end_byte;
            return Ok(text);
        }
        if matches!(inner.body.as_ref(), Some(FileBody::ReadWrite(_))) {
            if binary {
                return Err(FileError::Value(
                    "cannot read binary file as text".to_string(),
                ));
            }
            let max = limit_to_usize(limit);
            if !inner.seekable {
                if max == Some(0) {
                    return Ok(String::new());
                }
                let bytes = {
                    let Some(FileBody::ReadWrite(file)) = inner.body.as_mut() else {
                        unreachable!()
                    };
                    raw_read(file, limit)?
                };
                let text = decode_file_text_errored(&bytes, resolved, &self.errors)?;
                let (text, mask) = translate_read_newlines(&text, newline);
                let taken: String = match max {
                    Some(max) => text.chars().take(max).collect(),
                    None => text,
                };
                inner.cursor = inner.cursor.saturating_add(taken.chars().count());
                self.apply_mask(mask);
                return Ok(taken);
            }
            if !inner.write_buf.is_empty() {
                flush_write_buffer(&mut inner)?;
            }
            if max == Some(0) {
                return Ok(String::new());
            }
            inner.text_read_dirty = true;
            let (text, mask) = read_decoded_text(&mut inner, resolved, newline, &self.errors, max)?;
            self.apply_mask(mask);
            return Ok(text);
        }
        if matches!(inner.body.as_ref(), Some(FileBody::ReadBytes(_))) {
            return Err(FileError::Value(
                "cannot read binary file as text".to_string(),
            ));
        }
        if matches!(inner.body.as_ref(), Some(FileBody::ReadLazy(_))) {
            let max = limit_to_usize(limit);
            if max == Some(0) {
                return Ok(String::new());
            }
            let start = inner.cursor;
            let (text, mask) = {
                let Some(FileBody::ReadLazy(lazy)) = inner.body.as_ref() else {
                    unreachable!()
                };
                let skip = lazy.bom.min(lazy.bytes.len());
                let (text, _consumed, mask, _) = decode_from_char_cursor(
                    &lazy.bytes[skip..],
                    lazy.encoding,
                    &lazy.errors,
                    lazy.newline,
                    start,
                    max,
                    false,
                    "",
                )?;
                (text, mask)
            };
            inner.cursor = start.saturating_add(text.chars().count());
            self.apply_mask(mask);
            return Ok(text);
        }
        if matches!(inner.body.as_ref(), Some(FileBody::Write(_))) {
            return Err(FileError::Os("file not open for reading".to_string()));
        }
        // The remaining ReadWrite/Pipe/Raw bodies are handled above; this is
        // only reachable if the body is closed between checks (impossible
        // under the lock).
        match inner.body.as_mut() {
            Some(FileBody::Pipe(reader)) => {
                let bytes = pipe_read(reader, limit, false)?;
                pipe_text(&bytes, resolved)
            }
            Some(FileBody::Raw(reader)) => {
                let bytes = raw_read(reader, limit)?;
                pipe_text(&bytes, resolved)
            }
            _ => Err(FileError::Closed),
        }
    }

    pub(crate) fn read_bytes(&self, limit: Option<i64>) -> Result<Vec<u8>, FileError> {
        let mut inner = self.lock();
        let binary = self.binary;
        let FileInner { body, cursor, .. } = &mut *inner;
        match body.as_mut() {
            None => return Err(FileError::Closed),
            Some(FileBody::Pipe(reader)) => return pipe_read(reader, limit, false),
            Some(FileBody::Raw(reader)) => return raw_read(reader, limit),
            Some(FileBody::ReadWrite(_)) => {
                if !binary {
                    return Err(FileError::Value(
                        "cannot read text file as bytes".to_string(),
                    ));
                }
            }
            Some(FileBody::Read(_)) | Some(FileBody::ReadLazy(_)) => {
                return Err(FileError::Value(
                    "cannot read text file as bytes".to_string(),
                ))
            }
            Some(FileBody::ReadBytes(bytes)) => {
                let start = *cursor;
                if start >= bytes.len() {
                    return Ok(Vec::new());
                }
                let end = match limit {
                    Some(n) if n >= 0 => start
                        .saturating_add(usize::try_from(n).unwrap_or(usize::MAX))
                        .min(bytes.len()),
                    _ => bytes.len(),
                };
                let data = bytes[start..end].to_vec();
                *cursor = end;
                return Ok(data);
            }
            Some(FileBody::Write(_)) => {
                return Err(FileError::Os("file not open for reading".to_string()))
            }
        }
        let is_read_write = matches!(inner.body.as_ref(), Some(FileBody::ReadWrite(_)));
        if !is_read_write {
            return Err(FileError::Closed);
        }
        if inner.seekable && !inner.write_buf.is_empty() {
            flush_write_buffer(&mut inner)?;
        }
        if limit_to_usize(limit) == Some(0) {
            return Ok(Vec::new());
        }
        if !inner.seekable {
            let data = {
                let Some(FileBody::ReadWrite(file)) = inner.body.as_mut() else {
                    unreachable!()
                };
                raw_read(file, limit)?
            };
            inner.cursor = inner.cursor.saturating_add(data.len());
            return Ok(data);
        }
        let buffered = buffer_capacity(inner.buffer_mode).is_some();
        if buffered {
            binary_read_buffered(&mut inner, limit, false)
        } else {
            binary_read_unbuffered(&mut inner, limit)
        }
    }

    pub(crate) fn read1_bytes(&self, limit: Option<i64>) -> Result<Vec<u8>, FileError> {
        let mut inner = self.lock();
        let binary = self.binary;
        let FileInner { body, cursor, .. } = &mut *inner;
        match body.as_mut() {
            Some(FileBody::Pipe(reader)) => {
                use std::io::BufRead as _;
                let max = limit_to_usize(limit);
                if max == Some(0) {
                    return Ok(Vec::new());
                }
                let action = loop {
                    match reader.fill_buf() {
                        Ok(available) => {
                            if available.is_empty() {
                                break None;
                            }
                            let take = max.map_or(available.len(), |max| available.len().min(max));
                            break Some((available[..take].to_vec(), take));
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(FileError::Os(error.to_string())),
                    }
                };
                let Some((data, consumed)) = action else {
                    return Ok(Vec::new());
                };
                reader.consume(consumed);
                *cursor = cursor.saturating_add(data.len());
                return Ok(data);
            }
            Some(FileBody::Raw(reader)) => {
                let effective = match limit {
                    Some(n) if n >= 0 => Some(n),
                    _ => Some(RAW_READ_CHUNK as i64),
                };
                let data = raw_read(reader, effective)?;
                *cursor = cursor.saturating_add(data.len());
                return Ok(data);
            }
            Some(FileBody::ReadWrite(_)) => {
                if !binary {
                    return Err(FileError::Value(
                        "cannot read text file as bytes".to_string(),
                    ));
                }
            }
            Some(FileBody::ReadBytes(bytes)) => {
                let start = *cursor;
                if start >= bytes.len() {
                    return Ok(Vec::new());
                }
                let end = match limit {
                    Some(n) if n >= 0 => start
                        .saturating_add(usize::try_from(n).unwrap_or(usize::MAX))
                        .min(bytes.len()),
                    _ => bytes.len(),
                };
                let data = bytes[start..end].to_vec();
                *cursor = end;
                return Ok(data);
            }
            Some(FileBody::Read(_)) | Some(FileBody::ReadLazy(_)) => {
                return Err(FileError::Value(
                    "cannot read text file as bytes".to_string(),
                ))
            }
            Some(FileBody::Write(_)) => {
                return Err(FileError::Os("file not open for reading".to_string()))
            }
            None => return Err(FileError::Closed),
        }
        if !inner.seekable {
            if limit_to_usize(limit) == Some(0) {
                return Ok(Vec::new());
            }
            let effective = match limit {
                Some(n) if n >= 0 => Some(n),
                _ => Some(RAW_READ_CHUNK as i64),
            };
            let data = {
                let Some(FileBody::ReadWrite(file)) = inner.body.as_mut() else {
                    unreachable!()
                };
                raw_read(file, effective)?
            };
            inner.cursor = inner.cursor.saturating_add(data.len());
            return Ok(data);
        }
        if !inner.write_buf.is_empty() {
            flush_write_buffer(&mut inner)?;
        }
        if limit_to_usize(limit) == Some(0) {
            return Ok(Vec::new());
        }
        if buffer_capacity(inner.buffer_mode).is_some() {
            binary_read_buffered(&mut inner, limit, true)
        } else {
            let effective = match limit {
                Some(n) if n >= 0 => Some(n),
                _ => Some(RAW_READ_CHUNK as i64),
            };
            binary_read_unbuffered(&mut inner, effective)
        }
    }

    pub(crate) fn readline(&self, limit: Option<i64>) -> Result<Option<String>, FileError> {
        let mut inner = self.lock();
        self.readline_locked(&mut inner, limit)
    }

    /// Reads one line like [`Self::readline`], returning a tagged Hydro string
    /// (or bytes for a binary stream) directly.
    ///
    /// Snapshot text files copy the line straight into a fresh string object
    /// with its already-known metadata, avoiding an intermediate `String`.
    pub(crate) fn readline_value(&self, limit: Option<i64>) -> Result<Option<i64>, FileError> {
        let mut inner = self.lock();
        if self.binary {
            return match self.readline_bytes_locked(&mut inner, limit)? {
                Some(bytes) => Ok(Some(bytes_new(bytes))),
                None => Ok(None),
            };
        }
        let newline = self.newline;
        if matches!(inner.body.as_ref(), Some(FileBody::Read(_))) {
            let FileInner {
                body,
                cursor,
                text_byte,
                ..
            } = &mut *inner;
            let Some(FileBody::Read(body)) = body.as_mut() else {
                unreachable!()
            };
            let start = *cursor;
            if start >= body.char_len {
                return Ok(None);
            }
            let max = limit_to_usize(limit);
            if max == Some(0) {
                return Ok(Some(str_alloc_slice_meta("", true, 0)));
            }
            let start_byte = *text_byte;
            let bytes = body.text.as_bytes();
            let rest = &bytes[start_byte..];
            let line_rel = match newline {
                NewlineMode::Universal | NewlineMode::Lf => find_lf_end(rest),
                _ => find_line_end_bytes(rest, newline).0,
            };
            if body.ascii {
                let mut end_byte = start_byte + line_rel;
                let mut chars = line_rel;
                if let Some(max) = max {
                    if max < chars {
                        chars = max;
                        end_byte = start_byte + chars;
                    }
                }
                let value = str_alloc_ascii_bytes(&bytes[start_byte..end_byte]);
                *cursor = start.saturating_add(chars);
                *text_byte = end_byte;
                return Ok(Some(value));
            }
            let line_chars = count_chars_bytes(&bytes[start_byte..start_byte + line_rel]);
            let (end_byte, chars) = match max {
                Some(max) if max < line_chars => scan_chars_to(&body.text, start_byte, Some(max)),
                _ => (start_byte + line_rel, line_chars),
            };
            let value = str_alloc_slice_meta(&body.text[start_byte..end_byte], false, chars);
            *cursor = start.saturating_add(chars);
            *text_byte = end_byte;
            return Ok(Some(value));
        }
        match self.readline_locked(&mut inner, limit)? {
            Some(line) => Ok(Some(str_alloc(line))),
            None => Ok(None),
        }
    }

    fn readline_locked(
        &self,
        inner: &mut FileInner,
        limit: Option<i64>,
    ) -> Result<Option<String>, FileError> {
        let binary = self.binary;
        let newline = self.newline;
        let resolved = inner.resolved;
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        if matches!(inner.body.as_ref(), Some(FileBody::Read(_))) {
            let FileInner {
                body,
                cursor,
                text_byte,
                ..
            } = &mut *inner;
            let Some(FileBody::Read(body)) = body.as_mut() else {
                unreachable!()
            };
            let start = *cursor;
            if start >= body.char_len {
                return Ok(None);
            }
            let max = limit_to_usize(limit);
            if max == Some(0) {
                return Ok(Some(String::new()));
            }
            let start_byte = *text_byte;
            let bytes = body.text.as_bytes();
            let (line_rel, _) = find_line_end_bytes(&bytes[start_byte..], newline);
            if body.ascii {
                let mut end_byte = start_byte + line_rel;
                let mut chars = line_rel;
                if let Some(max) = max {
                    if max < chars {
                        chars = max;
                        end_byte = start_byte + chars;
                    }
                }
                let text = body.text[start_byte..end_byte].to_string();
                *cursor = start.saturating_add(chars);
                *text_byte = end_byte;
                return Ok(Some(text));
            }
            let line_chars = count_chars_bytes(&bytes[start_byte..start_byte + line_rel]);
            let (end_byte, chars) = match max {
                Some(max) if max < line_chars => scan_chars_to(&body.text, start_byte, Some(max)),
                _ => (start_byte + line_rel, line_chars),
            };
            let text = body.text[start_byte..end_byte].to_string();
            *cursor = start.saturating_add(chars);
            *text_byte = end_byte;
            return Ok(Some(text));
        }
        if matches!(inner.body.as_ref(), Some(FileBody::ReadWrite(_))) {
            if binary {
                return Err(FileError::Value(
                    "cannot read binary file as text".to_string(),
                ));
            }
            let max = limit_to_usize(limit);
            if inner.seekable && !inner.write_buf.is_empty() {
                flush_write_buffer(inner)?;
            }
            if max == Some(0) {
                return Ok(Some(String::new()));
            }
            if !inner.seekable {
                let bytes = {
                    let Some(FileBody::ReadWrite(file)) = inner.body.as_mut() else {
                        unreachable!()
                    };
                    raw_read_line(file, limit)?
                };
                if bytes.is_empty() {
                    return Ok(None);
                }
                let text = decode_file_text_errored(&bytes, resolved, &self.errors)?;
                let (text, mask) = translate_read_newlines(&text, newline);
                let taken: String = match max {
                    Some(max) => text.chars().take(max).collect(),
                    None => text,
                };
                inner.cursor = inner.cursor.saturating_add(taken.chars().count());
                self.apply_mask(mask);
                return Ok(Some(taken));
            }
            inner.text_read_dirty = true;
            let (line, mask) = read_decoded_line(inner, resolved, newline, &self.errors, max)?;
            self.apply_mask(mask);
            return Ok(line);
        }
        if matches!(inner.body.as_ref(), Some(FileBody::ReadBytes(_))) {
            return Err(FileError::Value(
                "cannot read binary file as text".to_string(),
            ));
        }
        if matches!(inner.body.as_ref(), Some(FileBody::ReadLazy(_))) {
            let max = limit_to_usize(limit);
            if max == Some(0) {
                return Ok(Some(String::new()));
            }
            let start = inner.cursor;
            let (text, mask) = {
                let Some(FileBody::ReadLazy(lazy)) = inner.body.as_ref() else {
                    unreachable!()
                };
                let skip = lazy.bom.min(lazy.bytes.len());
                let (text, _consumed, mask, _) = decode_from_char_cursor(
                    &lazy.bytes[skip..],
                    lazy.encoding,
                    &lazy.errors,
                    lazy.newline,
                    start,
                    max,
                    true,
                    "",
                )?;
                (text, mask)
            };
            if text.is_empty() && max != Some(0) {
                return Ok(None);
            }
            inner.cursor = start.saturating_add(text.chars().count());
            self.apply_mask(mask);
            return Ok(Some(text));
        }
        if matches!(inner.body.as_ref(), Some(FileBody::Write(_))) {
            return Err(FileError::Os("file not open for reading".to_string()));
        }
        match inner.body.as_mut() {
            Some(FileBody::Pipe(reader)) => {
                let bytes = pipe_read(reader, limit, true)?;
                if bytes.is_empty() {
                    return Ok(None);
                }
                Ok(Some(pipe_text(&bytes, resolved)?))
            }
            Some(FileBody::Raw(reader)) => {
                let bytes = raw_read_line(reader, limit)?;
                if bytes.is_empty() {
                    return Ok(None);
                }
                Ok(Some(pipe_text(&bytes, resolved)?))
            }
            _ => Err(FileError::Closed),
        }
    }

    pub(crate) fn readline_bytes(&self, limit: Option<i64>) -> Result<Option<Vec<u8>>, FileError> {
        let mut inner = self.lock();
        self.readline_bytes_locked(&mut inner, limit)
    }

    fn readline_bytes_locked(
        &self,
        inner: &mut FileInner,
        limit: Option<i64>,
    ) -> Result<Option<Vec<u8>>, FileError> {
        let binary = self.binary;
        let FileInner { body, cursor, .. } = &mut *inner;
        match body.as_mut() {
            None => return Err(FileError::Closed),
            Some(FileBody::Pipe(reader)) => {
                let bytes = pipe_read(reader, limit, true)?;
                return Ok(if bytes.is_empty() { None } else { Some(bytes) });
            }
            Some(FileBody::Raw(reader)) => {
                let bytes = raw_read_line(reader, limit)?;
                return Ok(if bytes.is_empty() { None } else { Some(bytes) });
            }
            Some(FileBody::ReadWrite(_)) => {
                if !binary {
                    return Err(FileError::Value(
                        "cannot read text file as bytes".to_string(),
                    ));
                }
            }
            Some(FileBody::ReadBytes(bytes)) => {
                let start = *cursor;
                if start >= bytes.len() {
                    return Ok(None);
                }
                let max = limit_to_usize(limit);
                if max == Some(0) {
                    return Ok(Some(Vec::new()));
                }
                let mut end_len = bytes[start..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(bytes.len() - start, |i| i + 1);
                if let Some(max) = max {
                    end_len = end_len.min(max);
                }
                let end = start + end_len;
                let data = bytes[start..end].to_vec();
                *cursor = end;
                return Ok(Some(data));
            }
            Some(FileBody::Read(_)) | Some(FileBody::ReadLazy(_)) => {
                return Err(FileError::Value(
                    "cannot read text file as bytes".to_string(),
                ))
            }
            Some(FileBody::Write(_)) => {
                return Err(FileError::Os("file not open for reading".to_string()))
            }
        }
        if inner.seekable && !inner.write_buf.is_empty() {
            flush_write_buffer(inner)?;
        }
        let max = limit_to_usize(limit);
        if max == Some(0) {
            return Ok(Some(Vec::new()));
        }
        if !inner.seekable {
            let data = {
                let Some(FileBody::ReadWrite(file)) = inner.body.as_mut() else {
                    unreachable!()
                };
                raw_read_line(file, limit)?
            };
            if data.is_empty() {
                return Ok(None);
            }
            inner.cursor = inner.cursor.saturating_add(data.len());
            return Ok(Some(data));
        }
        if buffer_capacity(inner.buffer_mode).is_some() {
            binary_readline_buffered(inner, limit)
        } else {
            let data = {
                let Some(FileBody::ReadWrite(file)) = inner.body.as_mut() else {
                    unreachable!()
                };
                raw_read_line(file, limit)?
            };
            if data.is_empty() {
                return Ok(None);
            }
            inner.cursor = inner.cursor.saturating_add(data.len());
            inner.raw_pos = inner.raw_pos.saturating_add(data.len() as u64);
            Ok(Some(data))
        }
    }

    pub(crate) fn readlines(&self) -> Result<Vec<String>, FileError> {
        let mut inner = self.lock();
        if matches!(inner.body.as_ref(), Some(FileBody::Read(_))) {
            let newline = self.newline;
            let FileInner {
                body,
                cursor,
                text_byte,
                ..
            } = &mut *inner;
            let Some(FileBody::Read(body)) = body.as_mut() else {
                unreachable!()
            };
            let mut lines = Vec::new();
            loop {
                let start = *cursor;
                if start >= body.char_len {
                    return Ok(lines);
                }
                let start_byte = *text_byte;
                let bytes = body.text.as_bytes();
                let (line_rel, _) = find_line_end_bytes(&bytes[start_byte..], newline);
                let end_byte = start_byte + line_rel;
                let chars = if body.ascii {
                    line_rel
                } else {
                    count_chars_bytes(&bytes[start_byte..end_byte])
                };
                lines.push(body.text[start_byte..end_byte].to_string());
                *cursor = start.saturating_add(chars);
                *text_byte = end_byte;
            }
        }
        let mut lines = Vec::new();
        loop {
            match self.readline_locked(&mut inner, None) {
                Ok(Some(line)) => lines.push(line),
                Ok(None) => return Ok(lines),
                Err(error) => return Err(error),
            }
        }
    }

    /// Reads all remaining lines like [`Self::readlines`], returning a fresh
    /// Hydro list of string (or bytes) objects.
    ///
    /// Snapshot text files allocate each line directly into the list without
    /// building an intermediate `Vec<String>`.
    pub(crate) fn readlines_value(&self) -> Result<i64, FileError> {
        let mut inner = self.lock();
        let marker = crate::heap::root_values(&[]);
        let mut items = Vec::new();
        // All lines of the snapshot live in the returned list, so an inline
        // allocation batch can defer collection checks until the next ordinary
        // allocation instead of repeatedly scanning a growing live list.
        let defer = matches!(
            inner.body.as_ref(),
            Some(FileBody::Read(body))
                if body.ascii && matches!(self.newline, NewlineMode::Universal | NewlineMode::Lf)
        ) && crate::heap::can_defer_collection();
        let result = self.collect_readlines_value(&mut inner, &mut items, defer);
        match result {
            Ok(()) => {
                let list = if defer {
                    crate::heap::allocate_typed_deferred(KIND_LIST, items)
                } else {
                    list_new(items)
                };
                crate::heap::release_roots(marker);
                Ok(list)
            }
            Err(error) => {
                crate::heap::release_roots(marker);
                Err(error)
            }
        }
    }

    fn collect_readlines_value(
        &self,
        inner: &mut FileInner,
        items: &mut Vec<i64>,
        defer: bool,
    ) -> Result<(), FileError> {
        if self.binary {
            loop {
                match self.readline_bytes_locked(inner, None) {
                    Ok(Some(bytes)) => {
                        let item = bytes_new(bytes);
                        crate::heap::push_scoped_root(item);
                        items.push(item);
                    }
                    Ok(None) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        }
        if matches!(inner.body.as_ref(), Some(FileBody::Read(_))) {
            let newline = self.newline;
            let FileInner {
                body,
                cursor,
                text_byte,
                ..
            } = &mut *inner;
            let Some(FileBody::Read(body)) = body.as_mut() else {
                unreachable!()
            };
            let ascii = body.ascii;
            let char_len = body.char_len;
            let text = body.text.as_str();
            let bytes = text.as_bytes();
            let fast_lf = matches!(newline, NewlineMode::Universal | NewlineMode::Lf);
            // Capacity hint only: reserve proportional to the remaining text
            // size (average line ~26 bytes) to avoid repeated RawVec growth;
            // very short lines grow past the hint and are harmless.
            let remaining = &bytes[*text_byte..];
            let estimated_lines = if remaining.is_empty() {
                0
            } else {
                (remaining.len() / 24).clamp(1, 1 << 20)
            };
            items.reserve(estimated_lines);
            let mut rooted_items = 0usize;
            if ascii && fast_lf {
                // Common ASCII text with LF line endings: slice each line
                // straight out of the snapshot bytes into an inline string.
                let mut start_byte = *text_byte;
                let mut next_cursor = *cursor;
                let len = bytes.len();
                while start_byte < len {
                    let line_rel = find_lf_end(&bytes[start_byte..]);
                    let end_byte = start_byte + line_rel;
                    let line = &bytes[start_byte..end_byte];
                    let item = if defer && line.len() <= INLINE_STR_CAP {
                        crate::heap::allocate_str_inline_deferred(line, true, line.len())
                    } else {
                        str_alloc_ascii_bytes(line)
                    };
                    items.push(item);
                    if items.len() - rooted_items >= crate::heap::SCOPED_ROOT_BATCH {
                        crate::heap::push_scoped_roots(&items[rooted_items..]);
                        rooted_items = items.len();
                    }
                    next_cursor = next_cursor.saturating_add(line_rel);
                    start_byte = end_byte;
                }
                *cursor = next_cursor;
                *text_byte = start_byte;
                if rooted_items < items.len() {
                    crate::heap::push_scoped_roots(&items[rooted_items..]);
                }
                return Ok(());
            }
            loop {
                let start = *cursor;
                if start >= char_len {
                    if rooted_items < items.len() {
                        crate::heap::push_scoped_roots(&items[rooted_items..]);
                    }
                    return Ok(());
                }
                let start_byte = *text_byte;
                let rest = &bytes[start_byte..];
                let line_rel = if fast_lf {
                    find_lf_end(rest)
                } else {
                    find_line_end_bytes(rest, newline).0
                };
                let end_byte = start_byte + line_rel;
                let chars = if ascii {
                    line_rel
                } else {
                    count_chars_bytes(&bytes[start_byte..end_byte])
                };
                let item = if ascii {
                    str_alloc_ascii_bytes(&bytes[start_byte..end_byte])
                } else {
                    str_alloc_slice_meta(&text[start_byte..end_byte], false, chars)
                };
                items.push(item);
                // Each fresh string is covered by the recent-object ring until
                // this batch is parked in the scoped roots (the batch size is
                // at most RECENT_ROOTS, so nothing can fall out of the ring).
                if items.len() - rooted_items >= crate::heap::SCOPED_ROOT_BATCH {
                    crate::heap::push_scoped_roots(&items[rooted_items..]);
                    rooted_items = items.len();
                }
                *cursor = start.saturating_add(chars);
                *text_byte = end_byte;
            }
        }
        loop {
            match self.readline_locked(inner, None) {
                Ok(Some(line)) => {
                    let item = str_alloc(line);
                    crate::heap::push_scoped_root(item);
                    items.push(item);
                }
                Ok(None) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) fn readlines_bytes(&self) -> Result<Vec<Vec<u8>>, FileError> {
        let mut lines = Vec::new();
        while let Some(line) = self.readline_bytes(None)? {
            lines.push(line);
        }
        Ok(lines)
    }

    pub(crate) fn write(&self, text: &str) -> Result<usize, FileError> {
        let ascii = text.is_ascii();
        let char_len = if ascii {
            text.len()
        } else {
            text.chars().count()
        };
        self.write_plain(text, ascii, char_len)
    }

    /// Writes `text` using caller-computed `ASCII`/code-point metadata.
    ///
    /// Semantics match [`Self::write`] exactly; the metadata lets the hot
    /// UTF-8/ASCII path skip rescanning the text.
    pub(crate) fn write_plain(
        &self,
        text: &str,
        ascii: bool,
        char_len: usize,
    ) -> Result<usize, FileError> {
        if !self.writable {
            if self.lock().body.is_none() {
                return Err(FileError::Closed);
            }
            return Err(FileError::Os("file not open for writing".to_string()));
        }
        let mut inner = self.lock();
        if ascii && inner.write_fast_cap != 0 {
            match inner.body.as_ref() {
                Some(FileBody::Write(_)) => {
                    let count = text.len();
                    inner.cursor = inner.cursor.saturating_add(count);
                    inner.write_buf.extend_from_slice(text.as_bytes());
                    if inner.write_buf.len() >= inner.write_fast_cap {
                        flush_write_buffer(&mut inner)?;
                    }
                    return Ok(count);
                }
                None => return Err(FileError::Closed),
                _ => {}
            }
        }
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        if !matches!(
            inner.body.as_ref(),
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_))
        ) {
            return Err(FileError::Os("file not open for writing".to_string()));
        }
        if self.binary {
            return Err(FileError::Value(
                "cannot write text to binary file".to_string(),
            ));
        }
        let plain_newlines = matches!(
            self.newline,
            NewlineMode::Universal | NewlineMode::Untranslated | NewlineMode::Lf
        );
        // Common buffered, seekable, non-append ASCII write: the read-ahead
        // state is already empty so `prepare_write_state` is a no-op, no BOM
        // is involved and no newline translation or encoding is needed.
        let fast_cap = if ascii
            && plain_newlines
            && matches!(inner.resolved, FileEncoding::Utf8 | FileEncoding::Ascii)
            && !self.encoding.writes_bom()
            && inner.seekable
            && !inner.append
            && !inner.text_read_dirty
            && inner.read_buf.is_empty()
            && inner.decoded.is_empty()
            && !inner.decoded_eof
        {
            buffer_capacity(inner.buffer_mode)
        } else {
            None
        };
        if let Some(cap) = fast_cap {
            let count = text.len();
            let line_flush = inner.buffer_mode == BufferMode::LineBuffered && text.contains('\n');
            inner.cursor = inner.cursor.saturating_add(count);
            inner.write_buf.extend_from_slice(text.as_bytes());
            if line_flush || inner.write_buf.len() >= cap {
                flush_write_buffer(&mut inner)?;
            }
            return Ok(count);
        }
        self.prepare_write_state(&mut inner)?;
        let resolved = inner.resolved;
        let mut fast_bytes = false;
        let mut fast_count = 0usize;
        if plain_newlines {
            if matches!(resolved, FileEncoding::Utf8 | FileEncoding::Utf8Sig) {
                if ascii {
                    fast_bytes = true;
                    fast_count = text.len();
                } else {
                    let surrogate = text.chars().any(|character| {
                        (SURROGATE_STORAGE_BASE..SURROGATE_STORAGE_BASE + SURROGATE_STORAGE_LEN)
                            .contains(&(character as u32))
                    });
                    if !surrogate {
                        fast_bytes = true;
                        fast_count = char_len;
                    }
                }
            } else if resolved == FileEncoding::Ascii && ascii {
                fast_bytes = true;
                fast_count = text.len();
            }
        }
        if fast_bytes {
            let include_bom = self.encoding.writes_bom()
                && inner.bom == 0
                && inner.cursor == 0
                && inner.file_len == 0
                && inner.write_buf.is_empty();
            let bom: &[u8] = if include_bom {
                self.encoding.bom_bytes(resolved)
            } else {
                &[]
            };
            if include_bom {
                inner.bom = bom.len();
            }
            if inner.append {
                inner.append_end = inner.append_end.saturating_add(fast_count);
                inner.cursor = inner.append_end;
            } else {
                inner.cursor = inner.cursor.saturating_add(fast_count);
            }
            let line_flush = inner.buffer_mode == BufferMode::LineBuffered && text.contains('\n');
            write_text_payload(&mut inner, bom, text.as_bytes(), line_flush)?;
            return Ok(fast_count);
        }
        let translated = translate_write_newlines(text, self.newline);
        let encoded = encode_file_text_errored(&translated, resolved, &self.errors)?;
        let include_bom = self.encoding.writes_bom()
            && inner.bom == 0
            && inner.cursor == 0
            && inner.file_len == 0
            && inner.write_buf.is_empty();
        let bom: &[u8] = if include_bom {
            self.encoding.bom_bytes(resolved)
        } else {
            &[]
        };
        if include_bom {
            inner.bom = bom.len();
        }
        let count = text.chars().count();
        if inner.append {
            inner.append_end = inner.append_end.saturating_add(count);
            inner.cursor = inner.append_end;
        } else {
            inner.cursor = inner.cursor.saturating_add(count);
        }
        let line_flush = inner.buffer_mode == BufferMode::LineBuffered && translated.contains('\n');
        write_text_payload(&mut inner, bom, &encoded, line_flush)?;
        Ok(count)
    }

    pub(crate) fn write_bytes(&self, data: &[u8]) -> Result<usize, FileError> {
        if !self.writable {
            if self.lock().body.is_none() {
                return Err(FileError::Closed);
            }
            return Err(FileError::Os("file not open for writing".to_string()));
        }
        let mut inner = self.lock();
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        if !matches!(
            inner.body.as_ref(),
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_))
        ) {
            return Err(FileError::Os("file not open for writing".to_string()));
        }
        if !self.binary {
            return Err(FileError::Value(
                "cannot write bytes to text file".to_string(),
            ));
        }
        self.prepare_write_state(&mut inner)?;
        let count = data.len();
        if inner.append {
            inner.append_end = inner.append_end.saturating_add(count);
            inner.cursor = inner.append_end;
        } else {
            inner.cursor = inner.cursor.saturating_add(count);
        }
        write_file_payload(&mut inner, data, false)?;
        Ok(count)
    }

    pub(crate) fn truncate(&self, size: Option<i64>) -> Result<usize, FileError> {
        let mut inner = self.lock();
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        let size_arg = match size {
            Some(limit) if limit >= 0 => usize::try_from(limit).unwrap_or(usize::MAX),
            Some(_) => {
                return Err(FileError::Value(
                    "negative size value in truncate".to_string(),
                ))
            }
            None => inner.cursor,
        };
        if !matches!(
            inner.body.as_ref(),
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_))
        ) {
            return Err(FileError::Value(
                "truncate() on a read-only file".to_string(),
            ));
        }
        if !inner.seekable {
            let (Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file))) =
                inner.body.as_mut()
            else {
                unreachable!()
            };
            file.set_len(u64::try_from(size_arg).unwrap_or(u64::MAX))
                .map_err(|error| FileError::Os(error.to_string()))?;
            inner.file_len = size_arg as u64;
            return Ok(size_arg);
        }
        if !inner.write_buf.is_empty() {
            flush_write_buffer(&mut inner)?;
        }
        // Drop any read-ahead and put the descriptor back at the logical
        // cursor before resizing.
        let dirty_text = !self.binary && inner.text_read_dirty && !inner.append;
        let unread = inner.read_buf.len().saturating_sub(inner.read_pos);
        let mut back_pos = inner.raw_pos.saturating_sub(unread as u64);
        if inner.read_buf.is_empty() {
            back_pos = inner.raw_pos;
        }
        let mut must_seek = unread > 0 || !inner.write_buf.is_empty();
        if dirty_text {
            back_pos = text_cursor_byte_offset(&mut inner, self.newline, &self.errors)?;
            must_seek = true;
        }
        inner.read_buf.clear();
        inner.read_pos = 0;
        inner.read_eof = false;
        reset_decoded(&mut inner);
        inner.text_read_dirty = false;
        if must_seek {
            if let Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file)) =
                inner.body.as_mut()
            {
                use std::io::Seek as _;
                let _ = file.seek(std::io::SeekFrom::Start(back_pos));
                inner.raw_pos = back_pos;
            }
        }
        let (Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file))) = inner.body.as_mut()
        else {
            unreachable!()
        };
        file.set_len(u64::try_from(size_arg).unwrap_or(u64::MAX))
            .map_err(|error| FileError::Os(error.to_string()))?;
        inner.file_len = size_arg as u64;
        if inner.append {
            inner.append_end = size_arg;
        }
        Ok(size_arg)
    }

    pub(crate) fn seek(&self, offset: i64, whence: i64) -> Result<(), FileError> {
        let mut inner = self.lock();
        if inner.body.is_none() {
            return Err(FileError::Closed);
        }
        if matches!(
            inner.body.as_ref(),
            Some(FileBody::Pipe(_)) | Some(FileBody::Raw(_))
        ) {
            return Err(FileError::Os("Illegal seek (os error 29)".to_string()));
        }
        let is_live = matches!(
            inner.body.as_ref(),
            Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_))
        );
        if is_live && !inner.seekable {
            return Err(FileError::Os("Illegal seek (os error 29)".to_string()));
        }
        if is_live && !inner.write_buf.is_empty() {
            flush_write_buffer(&mut inner)?;
        }
        if !matches!(whence, 0..=2) {
            return Err(FileError::Value(
                "seek() whence must be 0, 1 or 2".to_string(),
            ));
        }
        if self.binary {
            let len = match inner.body.as_ref() {
                Some(FileBody::Read(text)) => text.char_len,
                Some(FileBody::ReadBytes(bytes)) => bytes.len(),
                Some(FileBody::ReadLazy(lazy)) => {
                    let skip = lazy.bom.min(lazy.bytes.len());
                    let text =
                        decode_file_text_errored(&lazy.bytes[skip..], lazy.encoding, &lazy.errors)?;
                    let (text, _) = translate_read_newlines(&text, lazy.newline);
                    text.chars().count()
                }
                Some(FileBody::Write(_)) | Some(FileBody::ReadWrite(_)) => inner.file_len as usize,
                _ => return Err(FileError::Closed),
            };
            let base = match whence {
                0 => 0,
                1 => i64::try_from(inner.cursor).unwrap_or(i64::MAX),
                _ => i64::try_from(len).unwrap_or(i64::MAX),
            };
            let target = base
                .checked_add(offset)
                .ok_or_else(|| FileError::Value("seek() offset is out of range".to_string()))?;
            if target < 0 {
                return Err(FileError::Os("invalid argument".to_string()));
            }
            let target = usize::try_from(target).unwrap_or(usize::MAX);
            inner.read_buf.clear();
            inner.read_pos = 0;
            inner.read_eof = false;
            reset_decoded(&mut inner);
            inner.text_read_dirty = false;
            if matches!(inner.body.as_ref(), Some(FileBody::ReadWrite(_))) {
                let byte_target = u64::try_from(target).unwrap_or(u64::MAX);
                let Some(FileBody::ReadWrite(file)) = inner.body.as_mut() else {
                    unreachable!()
                };
                use std::io::Seek as _;
                file.seek(std::io::SeekFrom::Start(byte_target))
                    .map_err(|error| FileError::Os(error.to_string()))?;
                inner.raw_pos = byte_target;
                inner.bom_skip = 0;
            } else if matches!(inner.body.as_ref(), Some(FileBody::Write(_))) {
                let byte_target = u64::try_from(target).unwrap_or(u64::MAX);
                let Some(FileBody::Write(file)) = inner.body.as_mut() else {
                    unreachable!()
                };
                use std::io::Seek as _;
                file.seek(std::io::SeekFrom::Start(byte_target))
                    .map_err(|error| FileError::Os(error.to_string()))?;
                inner.raw_pos = byte_target;
            }
            inner.cursor = target;
            let text_byte = match inner.body.as_ref() {
                Some(FileBody::Read(text)) => Some(text.byte_at_char(target)),
                _ => None,
            };
            if let Some(byte) = text_byte {
                inner.text_byte = byte;
            }
            return Ok(());
        }
        let resolved = inner.resolved;
        let newline = self.newline;
        let bom = inner.bom;
        let Some(mut body) = inner.body.take() else {
            return Err(FileError::Closed);
        };
        let result = (|| -> Result<(), FileError> {
            match &mut body {
                FileBody::Read(text) => {
                    let base = match whence {
                        0 => 0,
                        1 => i64::try_from(inner.cursor).unwrap_or(i64::MAX),
                        _ => i64::try_from(text.char_len).unwrap_or(i64::MAX),
                    };
                    let target = base.checked_add(offset).ok_or_else(|| {
                        FileError::Value("seek() offset is out of range".to_string())
                    })?;
                    if target < 0 {
                        return Err(FileError::Os("invalid argument".to_string()));
                    }
                    let target = usize::try_from(target).unwrap_or(usize::MAX);
                    inner.cursor = target;
                    inner.text_byte = text.byte_at_char(target);
                    Ok(())
                }
                FileBody::ReadBytes(bytes) => {
                    let len = bytes.len();
                    let base = match whence {
                        0 => 0,
                        1 => i64::try_from(inner.cursor).unwrap_or(i64::MAX),
                        _ => i64::try_from(len).unwrap_or(i64::MAX),
                    };
                    let target = base.checked_add(offset).ok_or_else(|| {
                        FileError::Value("seek() offset is out of range".to_string())
                    })?;
                    if target < 0 {
                        return Err(FileError::Os("invalid argument".to_string()));
                    }
                    inner.cursor = usize::try_from(target).unwrap_or(usize::MAX);
                    Ok(())
                }
                FileBody::ReadLazy(lazy) => {
                    let skip = lazy.bom.min(lazy.bytes.len());
                    let text =
                        decode_file_text_errored(&lazy.bytes[skip..], lazy.encoding, &lazy.errors)?;
                    let (text, _) = translate_read_newlines(&text, lazy.newline);
                    let char_len = text.chars().count();
                    let base = match whence {
                        0 => 0,
                        1 => i64::try_from(inner.cursor).unwrap_or(i64::MAX),
                        _ => i64::try_from(char_len).unwrap_or(i64::MAX),
                    };
                    let target = base.checked_add(offset).ok_or_else(|| {
                        FileError::Value("seek() offset is out of range".to_string())
                    })?;
                    if target < 0 {
                        return Err(FileError::Os("invalid argument".to_string()));
                    }
                    let target = usize::try_from(target).unwrap_or(usize::MAX);
                    inner.read_buf.clear();
                    inner.read_pos = 0;
                    inner.read_eof = false;
                    reset_decoded(&mut inner);
                    inner.text_read_dirty = false;
                    inner.cursor = target;
                    Ok(())
                }
                FileBody::Write(file) => {
                    let (target, byte_target) = plan_write_text_seek(
                        &self.path,
                        whence,
                        offset,
                        inner.cursor,
                        inner.file_len,
                        bom,
                        resolved,
                        newline,
                        &self.errors,
                    )?;
                    use std::io::Seek as _;
                    file.seek(std::io::SeekFrom::Start(byte_target))
                        .map_err(|error| FileError::Os(error.to_string()))?;
                    inner.raw_pos = byte_target;
                    inner.cursor = target;
                    Ok(())
                }
                FileBody::ReadWrite(file) => {
                    let original = inner.raw_pos;
                    let plan = plan_read_write_text_seek(
                        file,
                        whence,
                        offset,
                        inner.cursor,
                        bom,
                        resolved,
                        newline,
                        &self.errors,
                    );
                    let (target, byte_target) = match plan {
                        Ok(plan) => plan,
                        Err(error) => {
                            use std::io::Seek as _;
                            let _ = file.seek(std::io::SeekFrom::Start(original));
                            return Err(error);
                        }
                    };
                    use std::io::Seek as _;
                    file.seek(std::io::SeekFrom::Start(byte_target))
                        .map_err(|error| FileError::Os(error.to_string()))?;
                    inner.read_buf.clear();
                    inner.read_pos = 0;
                    inner.read_eof = false;
                    reset_decoded(&mut inner);
                    inner.text_read_dirty = false;
                    inner.raw_pos = byte_target;
                    inner.bom_skip = 0;
                    inner.cursor = target;
                    Ok(())
                }
                FileBody::Pipe(_) | FileBody::Raw(_) => {
                    Err(FileError::Os("Illegal seek (os error 29)".to_string()))
                }
            }
        })();
        inner.body = Some(body);
        result
    }

    fn prepare_write_state(&self, inner: &mut FileInner) -> Result<(), FileError> {
        if !self.binary && inner.seekable && inner.text_read_dirty {
            if !inner.write_buf.is_empty() {
                flush_write_buffer(inner)?;
            }
            if !inner.append {
                let byte_target = text_cursor_byte_offset(inner, self.newline, &self.errors)?;
                inner.read_buf.clear();
                inner.read_pos = 0;
                inner.read_eof = false;
                reset_decoded(inner);
                inner.text_read_dirty = false;
                let FileInner {
                    body,
                    raw_pos,
                    bom_skip,
                    ..
                } = inner;
                if let Some(FileBody::ReadWrite(file)) = body.as_mut() {
                    use std::io::Seek as _;
                    file.seek(std::io::SeekFrom::Start(byte_target))
                        .map_err(|error| FileError::Os(error.to_string()))?;
                    *raw_pos = byte_target;
                }
                *bom_skip = 0;
                return Ok(());
            }
            inner.read_buf.clear();
            inner.read_pos = 0;
            inner.read_eof = false;
            reset_decoded(inner);
            inner.text_read_dirty = false;
            return Ok(());
        }
        if inner.read_buf.is_empty() {
            if inner.decoded_eof || !inner.decoded.is_empty() {
                reset_decoded(inner);
            }
            return Ok(());
        }
        let unread = inner.read_buf.len().saturating_sub(inner.read_pos);
        if inner.seekable && unread > 0 && !inner.append {
            let target = inner.raw_pos.saturating_sub(unread as u64);
            let FileInner { body, raw_pos, .. } = inner;
            if let Some(FileBody::ReadWrite(file)) = body.as_mut() {
                use std::io::Seek as _;
                file.seek(std::io::SeekFrom::Start(target))
                    .map_err(|error| FileError::Os(error.to_string()))?;
                *raw_pos = target;
            }
        }
        inner.read_buf.clear();
        inner.read_pos = 0;
        inner.read_eof = false;
        reset_decoded(inner);
        Ok(())
    }
}

fn limit_to_usize(limit: Option<i64>) -> Option<usize> {
    match limit {
        Some(n) if n >= 0 => Some(usize::try_from(n).unwrap_or(usize::MAX)),
        _ => None,
    }
}

fn probe_file(file: &mut std::fs::File) -> (bool, u64, u64) {
    use std::io::Seek as _;
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(_) => return (false, 0, 0),
    };
    if !metadata.file_type().is_file() {
        return (false, 0, 0);
    }
    let len = metadata.len();
    let pos = file.stream_position().unwrap_or_else(|_| {
        let _ = file.seek(std::io::SeekFrom::Start(0));
        0
    });
    (true, len, pos)
}

fn detect_bom_in_file(
    file: &mut std::fs::File,
    encoding: FileEncoding,
) -> Option<(FileEncoding, usize)> {
    use std::io::{Read as _, Seek as _};
    let mut head = [0u8; 4];
    let mut filled = 0usize;
    if file.seek(std::io::SeekFrom::Start(0)).is_err() {
        return None;
    }
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let result = encoding.detect(&head[..filled]);
    let _ = file.seek(std::io::SeekFrom::Start(0));
    Some(result)
}

fn count_text_prefix(file: &mut std::fs::File, resolved: FileEncoding, pos: u64) -> Option<usize> {
    use std::io::{Read as _, Seek as _};
    let mut bytes = Vec::new();
    if file.seek(std::io::SeekFrom::Start(0)).is_err() {
        return None;
    }
    if file.by_ref().take(pos).read_to_end(&mut bytes).is_err() {
        return None;
    }
    let text = decode_file_text_errored(&bytes, resolved, "strict").ok()?;
    Some(text.chars().count())
}

fn count_text_file_chars(
    path: &str,
    file: &std::fs::File,
    encoding: FileEncoding,
    config: &FileConfig,
) -> Option<usize> {
    let _ = file;
    let mut reader = std::fs::File::open(path).ok()?;
    use std::io::Read as _;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).ok()?;
    let head = &bytes[..bytes.len().min(4)];
    let (resolved, bom) = encoding.detect(head);
    let text =
        decode_file_text_errored(&bytes[bom.min(bytes.len())..], resolved, &config.errors).ok()?;
    let (text, _) = translate_read_newlines(&text, config.newline);
    Some(text.chars().count())
}

fn flush_write_buffer(inner: &mut FileInner) -> Result<(), FileError> {
    if inner.write_buf.is_empty() {
        return Ok(());
    }
    let seekable = inner.seekable;
    let append = inner.append;
    let FileInner {
        body,
        write_buf,
        raw_pos,
        file_len,
        ..
    } = inner;
    let file = match body.as_mut() {
        Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file)) => file,
        _ => {
            write_buf.clear();
            return Ok(());
        }
    };
    use std::io::{Seek as _, Write as _};
    if seekable && append {
        let end = file
            .seek(std::io::SeekFrom::End(0))
            .map_err(|error| FileError::Os(error.to_string()))?;
        *raw_pos = end;
    }
    file.write_all(&write_buf[..])
        .map_err(|error| FileError::Os(error.to_string()))?;
    *raw_pos = raw_pos.saturating_add(write_buf.len() as u64);
    if *raw_pos > *file_len {
        *file_len = *raw_pos;
    }
    write_buf.clear();
    Ok(())
}

fn write_direct(inner: &mut FileInner, data: &[u8]) -> Result<(), FileError> {
    let seekable = inner.seekable;
    let append = inner.append;
    let FileInner {
        body,
        raw_pos,
        file_len,
        ..
    } = inner;
    let file = match body.as_mut() {
        Some(FileBody::Write(file)) | Some(FileBody::ReadWrite(file)) => file,
        Some(_) => return Err(FileError::Os("file not open for writing".to_string())),
        None => return Err(FileError::Closed),
    };
    use std::io::{Seek as _, Write as _};
    if seekable && append {
        let end = file
            .seek(std::io::SeekFrom::End(0))
            .map_err(|error| FileError::Os(error.to_string()))?;
        *raw_pos = end;
    }
    file.write_all(data)
        .map_err(|error| FileError::Os(error.to_string()))?;
    *raw_pos = raw_pos.saturating_add(data.len() as u64);
    if *raw_pos > *file_len {
        *file_len = *raw_pos;
    }
    Ok(())
}

fn clear_decoded_buffer(inner: &mut FileInner) {
    inner.decoded.clear();
    inner.decoded_pos = 0;
    inner.decoded_ascii = true;
    inner.decoded_events.clear();
    inner.decoded_event_idx = 0;
}

fn reset_decoded(inner: &mut FileInner) {
    clear_decoded_buffer(inner);
    inner.decoded_eof = false;
}

fn scan_chars_to(text: &str, start_byte: usize, max_chars: Option<usize>) -> (usize, usize) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let limit = max_chars.unwrap_or(usize::MAX);
    let mut index = start_byte;
    let mut chars = 0usize;
    while index < len && chars < limit {
        let byte = bytes[index];
        let step = if byte < 0x80 {
            1
        } else if byte < 0xE0 {
            2
        } else if byte < 0xF0 {
            3
        } else {
            4
        };
        index += step;
        chars += 1;
    }
    (index, chars)
}

fn count_chars_bytes(bytes: &[u8]) -> usize {
    bytes.iter().filter(|byte| (**byte & 0xC0) != 0x80).count()
}

fn text_cursor_byte_offset(
    inner: &mut FileInner,
    newline: NewlineMode,
    errors: &str,
) -> Result<u64, FileError> {
    let cursor = inner.cursor;
    if cursor == 0 {
        return Ok(inner.bom as u64);
    }
    let bom = inner.bom;
    let resolved = inner.resolved;
    let FileInner { body, .. } = inner;
    let Some(FileBody::ReadWrite(file)) = body.as_mut() else {
        return Ok(u64::try_from(cursor).unwrap_or(u64::MAX));
    };
    let bytes = read_whole_file_for_seek(file)?;
    let skip = bom.min(bytes.len());
    let offset = text_prefix_bytes(&bytes[skip..], resolved, newline, errors, cursor)?;
    Ok((skip + offset) as u64)
}

fn write_text_payload(
    inner: &mut FileInner,
    bom: &[u8],
    data: &[u8],
    line_flush: bool,
) -> Result<(), FileError> {
    if inner.seekable {
        if let Some(cap) = buffer_capacity(inner.buffer_mode) {
            if !bom.is_empty() {
                inner.write_buf.extend_from_slice(bom);
            }
            inner.write_buf.extend_from_slice(data);
            if line_flush || inner.write_buf.len() >= cap {
                flush_write_buffer(inner)?;
            }
            return Ok(());
        }
    }
    if !bom.is_empty() {
        write_direct(inner, bom)?;
    }
    write_direct(inner, data)
}

fn write_file_payload(
    inner: &mut FileInner,
    payload: &[u8],
    line_flush: bool,
) -> Result<(), FileError> {
    if inner.seekable {
        if let Some(cap) = buffer_capacity(inner.buffer_mode) {
            inner.write_buf.extend_from_slice(payload);
            if line_flush || inner.write_buf.len() >= cap {
                flush_write_buffer(inner)?;
            }
            return Ok(());
        }
    }
    write_direct(inner, payload)
}

fn fill_read_buffer(inner: &mut FileInner, cap: usize) -> Result<(), FileError> {
    if inner.read_eof || !inner.seekable {
        return Ok(());
    }
    if inner.read_pos >= inner.read_buf.len() {
        inner.read_buf.clear();
        inner.read_pos = 0;
    }
    let FileInner {
        body,
        read_buf,
        raw_pos,
        read_eof,
        bom_skip,
        ..
    } = inner;
    let Some(FileBody::ReadWrite(file)) = body.as_mut() else {
        return Ok(());
    };
    use std::io::Read as _;
    let old = read_buf.len();
    read_buf.resize(old + cap, 0);
    let n;
    loop {
        match file.read(&mut read_buf[old..]) {
            Ok(0) => {
                n = 0;
                break;
            }
            Ok(read) => {
                n = read;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                read_buf.truncate(old);
                return Err(FileError::Os(error.to_string()));
            }
        }
    }
    read_buf.truncate(old + n);
    if n == 0 {
        *read_eof = true;
        return Ok(());
    }
    *raw_pos = raw_pos.saturating_add(n as u64);
    if *bom_skip > 0 {
        let discard = (*bom_skip).min(n);
        read_buf.drain(old..old + discard);
        *bom_skip -= discard;
    }
    Ok(())
}

fn binary_read_buffered(
    inner: &mut FileInner,
    limit: Option<i64>,
    read1: bool,
) -> Result<Vec<u8>, FileError> {
    let cap = buffer_capacity(inner.buffer_mode).unwrap_or(FILE_DEFAULT_BUFFER_SIZE);
    let max = limit_to_usize(limit);
    if max == Some(0) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    loop {
        if max.is_some_and(|m| out.len() >= m) {
            break;
        }
        if inner.read_pos >= inner.read_buf.len() {
            inner.read_buf.clear();
            inner.read_pos = 0;
            if inner.read_eof {
                break;
            }
            fill_read_buffer(inner, cap)?;
            if inner.read_buf.is_empty() {
                if inner.read_eof {
                    break;
                }
                continue;
            }
            continue;
        }
        let avail = inner.read_buf.len() - inner.read_pos;
        let remaining = max.map_or(avail, |m| m.saturating_sub(out.len()));
        let take = avail.min(remaining);
        if take == 0 {
            break;
        }
        out.extend_from_slice(&inner.read_buf[inner.read_pos..inner.read_pos + take]);
        inner.read_pos += take;
        inner.cursor = inner.cursor.saturating_add(take);
        if read1 {
            break;
        }
    }
    Ok(out)
}

fn binary_read_unbuffered(inner: &mut FileInner, limit: Option<i64>) -> Result<Vec<u8>, FileError> {
    if limit_to_usize(limit) == Some(0) {
        return Ok(Vec::new());
    }
    let FileInner {
        body,
        cursor,
        raw_pos,
        ..
    } = inner;
    let Some(FileBody::ReadWrite(file)) = body.as_mut() else {
        return Err(FileError::Closed);
    };
    let data = raw_read(file, limit)?;
    *cursor = cursor.saturating_add(data.len());
    *raw_pos = raw_pos.saturating_add(data.len() as u64);
    Ok(data)
}

fn binary_readline_buffered(
    inner: &mut FileInner,
    limit: Option<i64>,
) -> Result<Option<Vec<u8>>, FileError> {
    let cap = buffer_capacity(inner.buffer_mode).unwrap_or(FILE_DEFAULT_BUFFER_SIZE);
    let max = limit_to_usize(limit);
    if max == Some(0) {
        return Ok(Some(Vec::new()));
    }
    let mut data = Vec::new();
    loop {
        if max.is_some_and(|m| data.len() >= m) {
            return Ok(Some(data));
        }
        if inner.read_pos >= inner.read_buf.len() {
            inner.read_buf.clear();
            inner.read_pos = 0;
            if inner.read_eof {
                break;
            }
            fill_read_buffer(inner, cap)?;
            if inner.read_buf.is_empty() {
                if inner.read_eof {
                    break;
                }
                continue;
            }
            continue;
        }
        let avail = inner.read_buf.len() - inner.read_pos;
        let scan_len = max.map_or(avail, |m| avail.min(m.saturating_sub(data.len())));
        if scan_len == 0 {
            return Ok(Some(data));
        }
        let segment = &inner.read_buf[inner.read_pos..inner.read_pos + scan_len];
        let newline = segment.iter().position(|&b| b == b'\n');
        let take = newline.map_or(scan_len, |i| i + 1);
        data.extend_from_slice(&segment[..take]);
        inner.read_pos += take;
        inner.cursor = inner.cursor.saturating_add(take);
        if newline.is_some() {
            return Ok(Some(data));
        }
    }
    Ok(if data.is_empty() { None } else { Some(data) })
}

fn ensure_decoded(
    inner: &mut FileInner,
    resolved: FileEncoding,
    newline: NewlineMode,
    errors: &str,
) -> Result<(), FileError> {
    let cap = buffer_capacity(inner.buffer_mode).unwrap_or(FILE_DEFAULT_BUFFER_SIZE);
    loop {
        if inner.decoded_pos < inner.decoded.len() {
            return Ok(());
        }
        if !inner.decoded.is_empty() {
            clear_decoded_buffer(inner);
        }
        if inner.decoded_eof {
            return Ok(());
        }
        if inner.read_pos >= inner.read_buf.len() {
            inner.read_buf.clear();
            inner.read_pos = 0;
            if inner.read_eof {
                inner.decoded_eof = true;
                return Ok(());
            }
            fill_read_buffer(inner, cap)?;
            if inner.read_buf.is_empty() {
                if inner.read_eof {
                    inner.decoded_eof = true;
                    return Ok(());
                }
                continue;
            }
        }
        let eof = inner.read_eof;
        let base = inner.read_pos;
        let mut events: Vec<u64> = Vec::new();
        let (text, consumed, _status) = {
            let d = decode_text_pipeline(
                &inner.read_buf[inner.read_pos..],
                resolved,
                errors,
                newline,
                false,
                None,
                eof,
                base,
                Some(&mut events),
            )?;
            (d.text, d.consumed, d.status)
        };
        if !text.is_empty() {
            let offset = inner.decoded.len();
            inner.decoded_ascii = text.is_ascii();
            inner.decoded.push_str(&text);
            if !events.is_empty() {
                let shift = (offset as u64) << 3;
                inner
                    .decoded_events
                    .extend(events.into_iter().map(|event| event + shift));
            }
        }
        inner.read_pos += consumed;
        if inner.read_pos >= inner.read_buf.len() {
            inner.read_buf.clear();
            inner.read_pos = 0;
            if inner.read_eof {
                inner.decoded_eof = true;
            }
        }
        if !inner.decoded.is_empty() {
            return Ok(());
        }
        if inner.decoded_eof {
            return Ok(());
        }
        if inner.read_pos > 0 {
            let remaining = inner.read_buf.len() - inner.read_pos;
            if remaining == 0 {
                inner.read_buf.clear();
                inner.read_pos = 0;
            } else {
                inner.read_buf.copy_within(inner.read_pos.., 0);
                inner.read_buf.truncate(remaining);
                inner.read_pos = 0;
            }
        }
        if inner.read_eof {
            if consumed == 0 {
                inner.decoded_eof = true;
                return Ok(());
            }
            continue;
        }
        fill_read_buffer(inner, cap)?;
    }
}

/// Consumes newline events up to `end_byte`, returning the newline kind mask.
fn consume_decoded_events(inner: &mut FileInner, end_byte: usize) -> u8 {
    let mut mask = 0u8;
    while inner.decoded_event_idx < inner.decoded_events.len() {
        let event = inner.decoded_events[inner.decoded_event_idx];
        let position = (event >> 3) as usize;
        if position > end_byte {
            break;
        }
        mask |= (event & 7) as u8;
        inner.decoded_event_idx += 1;
    }
    mask
}

fn read_decoded_text(
    inner: &mut FileInner,
    resolved: FileEncoding,
    newline: NewlineMode,
    errors: &str,
    max: Option<usize>,
) -> Result<(String, u8), FileError> {
    if max == Some(0) {
        return Ok((String::new(), 0));
    }
    let mut out = String::new();
    let mut mask = 0u8;
    let mut remaining = max;
    loop {
        ensure_decoded(inner, resolved, newline, errors)?;
        if inner.decoded_pos >= inner.decoded.len() {
            break;
        }
        let start = inner.decoded_pos;
        let len = inner.decoded.len();
        let (end, chars) = if inner.decoded_ascii {
            match remaining {
                Some(limit) => {
                    let end = start.saturating_add(limit).min(len);
                    (end, end - start)
                }
                None => (len, len - start),
            }
        } else {
            match remaining {
                Some(limit) => scan_chars_to(&inner.decoded, start, Some(limit)),
                None => {
                    let chars = count_chars_bytes(&inner.decoded.as_bytes()[start..]);
                    (len, chars)
                }
            }
        };
        if end > start {
            out.push_str(&inner.decoded[start..end]);
        }
        inner.decoded_pos = end;
        inner.cursor = inner.cursor.saturating_add(chars);
        if let Some(rem) = remaining.as_mut() {
            *rem = rem.saturating_sub(chars);
        }
        mask |= consume_decoded_events(inner, end);
        if remaining == Some(0) || end == start {
            break;
        }
    }
    Ok((out, mask))
}

fn read_decoded_line(
    inner: &mut FileInner,
    resolved: FileEncoding,
    newline: NewlineMode,
    errors: &str,
    max: Option<usize>,
) -> Result<(Option<String>, u8), FileError> {
    if max == Some(0) {
        return Ok((Some(String::new()), 0));
    }
    let mut out = String::new();
    let mut out_chars = 0usize;
    let mut mask = 0u8;
    loop {
        ensure_decoded(inner, resolved, newline, errors)?;
        if inner.decoded_pos >= inner.decoded.len() {
            if inner.decoded_eof {
                return Ok((if out.is_empty() { None } else { Some(out) }, mask));
            }
            continue;
        }
        let start = inner.decoded_pos;
        let len = inner.decoded.len();
        let allowed = max.map(|limit| limit.saturating_sub(out_chars));
        if allowed == Some(0) {
            return Ok((Some(out), mask));
        }
        let ascii = inner.decoded_ascii;
        let (line_rel, terminated) =
            find_line_end_bytes(&inner.decoded.as_bytes()[start..], newline);
        let line_end = start + line_rel;
        let (end_byte, chars_taken) = if ascii {
            match allowed {
                Some(allowed) if allowed < line_rel => (start + allowed, allowed),
                _ => (line_end, line_rel),
            }
        } else {
            let line_chars = count_chars_bytes(&inner.decoded.as_bytes()[start..line_end]);
            match allowed {
                Some(allowed) if allowed < line_chars => {
                    scan_chars_to(&inner.decoded, start, Some(allowed))
                }
                _ => (line_end, line_chars),
            }
        };
        let line_consumed = terminated && end_byte == line_end;
        let reached_limit = allowed.is_some_and(|allowed| chars_taken >= allowed);
        if end_byte > start {
            out.push_str(&inner.decoded[start..end_byte]);
        }
        out_chars += chars_taken;
        inner.decoded_pos = end_byte;
        inner.cursor = inner.cursor.saturating_add(chars_taken);
        mask |= consume_decoded_events(inner, end_byte);
        if line_consumed || reached_limit {
            return Ok((Some(out), mask));
        }
        if inner.decoded_pos >= len && inner.decoded_eof {
            return Ok((Some(out), mask));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_from_char_cursor(
    raw: &[u8],
    encoding: FileEncoding,
    errors: &str,
    newline: NewlineMode,
    cursor: usize,
    max: Option<usize>,
    line: bool,
    _unused: &str,
) -> Result<(String, usize, u8, bool), FileError> {
    let mut consumed_prefix = 0usize;
    let mut prefix_mask = 0u8;
    if cursor > 0 {
        let prefix = decode_text_pipeline(
            raw,
            encoding,
            errors,
            newline,
            false,
            Some(cursor),
            true,
            0,
            None,
        )?;
        consumed_prefix = prefix.consumed;
        prefix_mask = prefix.mask;
        if prefix.text.chars().count() < cursor {
            return Ok((String::new(), consumed_prefix, prefix_mask, true));
        }
    }
    let rest = decode_text_pipeline(
        &raw[consumed_prefix..],
        encoding,
        errors,
        newline,
        line,
        max,
        true,
        consumed_prefix,
        None,
    )?;
    let at_end = consumed_prefix + rest.consumed >= raw.len();
    Ok((
        rest.text,
        consumed_prefix + rest.consumed,
        prefix_mask | rest.mask,
        at_end,
    ))
}

fn text_prefix_bytes(
    raw: &[u8],
    encoding: FileEncoding,
    newline: NewlineMode,
    errors: &str,
    needed_chars: usize,
) -> Result<usize, FileError> {
    if needed_chars == 0 {
        return Ok(0);
    }
    let out = decode_text_pipeline(
        raw,
        encoding,
        errors,
        newline,
        false,
        Some(needed_chars),
        true,
        0,
        None,
    )?;
    Ok(out.consumed)
}

fn text_byte_target(
    raw: &[u8],
    skip: usize,
    resolved: FileEncoding,
    newline: NewlineMode,
    errors: &str,
    target: usize,
    char_len: usize,
) -> Result<u64, FileError> {
    let needed = target.min(char_len);
    let offset = text_prefix_bytes(&raw[skip..], resolved, newline, errors, needed)?;
    let mut byte = skip.saturating_add(offset);
    if target > char_len {
        byte = byte.saturating_add(target - char_len);
    }
    Ok(u64::try_from(byte).unwrap_or(u64::MAX))
}

fn text_snapshot_from_disk(
    path: &str,
    resolved: FileEncoding,
    newline: NewlineMode,
    errors: &str,
    bom: usize,
) -> Result<Option<(Vec<u8>, usize, usize)>, FileError> {
    if path.starts_with('<') {
        return Ok(None);
    }
    use std::io::Read as _;
    let Ok(mut probe) = std::fs::File::open(path) else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    probe
        .read_to_end(&mut bytes)
        .map_err(|error| FileError::Os(error.to_string()))?;
    let skip = bom.min(bytes.len());
    let text = decode_file_text_errored(&bytes[skip..], resolved, errors)?;
    let (translated, _) = translate_read_newlines(&text, newline);
    Ok(Some((bytes, skip, translated.chars().count())))
}

#[allow(clippy::too_many_arguments)]
fn plan_write_text_seek(
    path: &str,
    whence: i64,
    offset: i64,
    cursor: usize,
    file_len: u64,
    bom: usize,
    resolved: FileEncoding,
    newline: NewlineMode,
    errors: &str,
) -> Result<(usize, u64), FileError> {
    let snapshot = text_snapshot_from_disk(path, resolved, newline, errors, bom)?;
    let char_len = match &snapshot {
        Some((_, _, chars)) => *chars,
        None => usize::try_from(file_len).unwrap_or(usize::MAX),
    };
    let base = match whence {
        0 => 0,
        1 => i64::try_from(cursor).unwrap_or(i64::MAX),
        _ => i64::try_from(char_len).unwrap_or(i64::MAX),
    };
    let target = base
        .checked_add(offset)
        .ok_or_else(|| FileError::Value("seek() offset is out of range".to_string()))?;
    if target < 0 {
        return Err(FileError::Os("invalid argument".to_string()));
    }
    let target = usize::try_from(target).unwrap_or(usize::MAX);
    let byte_target = if target == 0 {
        bom as u64
    } else if let Some((bytes, skip, chars)) = snapshot {
        text_byte_target(&bytes, skip, resolved, newline, errors, target, chars)?
    } else {
        u64::try_from(target).unwrap_or(u64::MAX)
    };
    Ok((target, byte_target))
}

#[allow(clippy::too_many_arguments)]
fn plan_read_write_text_seek(
    file: &mut std::fs::File,
    whence: i64,
    offset: i64,
    cursor: usize,
    bom: usize,
    resolved: FileEncoding,
    newline: NewlineMode,
    errors: &str,
) -> Result<(usize, u64), FileError> {
    let (char_len, content) = if whence == 0 && offset == 0 {
        (0usize, None)
    } else {
        let bytes = read_whole_file_for_seek(file)?;
        let skip = bom.min(bytes.len());
        let text = decode_file_text_errored(&bytes[skip..], resolved, errors)?;
        let (translated, _) = translate_read_newlines(&text, newline);
        (translated.chars().count(), Some((bytes, skip)))
    };
    let base = match whence {
        0 => 0,
        1 => i64::try_from(cursor).unwrap_or(i64::MAX),
        _ => i64::try_from(char_len).unwrap_or(i64::MAX),
    };
    let target = base
        .checked_add(offset)
        .ok_or_else(|| FileError::Value("seek() offset is out of range".to_string()))?;
    if target < 0 {
        return Err(FileError::Os("invalid argument".to_string()));
    }
    let target = usize::try_from(target).unwrap_or(usize::MAX);
    let byte_target = if target == 0 {
        bom as u64
    } else if let Some((bytes, skip)) = &content {
        text_byte_target(bytes, *skip, resolved, newline, errors, target, char_len)?
    } else {
        u64::try_from(target).unwrap_or(u64::MAX)
    };
    Ok((target, byte_target))
}

fn read_whole_file_for_seek(file: &mut std::fs::File) -> Result<Vec<u8>, FileError> {
    use std::io::{Read as _, Seek as _};
    file.seek(std::io::SeekFrom::Start(0))
        .map_err(|error| FileError::Os(error.to_string()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| FileError::Os(error.to_string()))?;
    Ok(bytes)
}

/// Reads from a live pipe; `line` stops after the next newline.
fn pipe_read(
    reader: &mut std::io::BufReader<InterruptibleReader>,
    limit: Option<i64>,
    line: bool,
) -> Result<Vec<u8>, FileError> {
    use std::io::Read as _;
    if line {
        return pipe_read_line(reader, limit);
    }
    let mut data = Vec::new();
    match limit {
        Some(n) if n >= 0 => reader.take(n as u64).read_to_end(&mut data),
        _ => reader.read_to_end(&mut data),
    }
    .map_err(|error| FileError::Os(error.to_string()))?;
    Ok(data)
}

/// Reads one line from a live pipe, consuming at most `limit` bytes.
///
/// `BufRead::read_until` would consume the whole line and then truncate it,
/// losing the tail. `fill_buf`/`consume` stops exactly at the limit so a later
/// read sees the rest.
fn pipe_read_line(
    reader: &mut std::io::BufReader<InterruptibleReader>,
    limit: Option<i64>,
) -> Result<Vec<u8>, FileError> {
    use std::io::BufRead as _;
    let max = limit.and_then(|limit| {
        if limit < 0 {
            None
        } else {
            Some(usize::try_from(limit).unwrap_or(usize::MAX))
        }
    });
    let mut data = Vec::new();
    loop {
        if max.is_some_and(|max| data.len() >= max) {
            break;
        }
        let (end, newline) = {
            let available = match reader.fill_buf() {
                Ok(available) => available,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(FileError::Os(error.to_string())),
            };
            if available.is_empty() {
                break;
            }
            let remaining = max.map_or(usize::MAX, |max| max - data.len());
            let take = available.len().min(remaining);
            let mut end = take;
            let mut newline = false;
            if let Some(position) = available[..take].iter().position(|byte| *byte == b'\n') {
                end = position + 1;
                newline = true;
            }
            data.extend_from_slice(&available[..end]);
            (end, newline)
        };
        reader.consume(end);
        if newline {
            break;
        }
    }
    Ok(data)
}

/// Largest buffer a single raw `read(2)` fills before returning; also the
/// chunk size used when a raw read runs to end of file.
const RAW_READ_CHUNK: usize = 8192;

/// Reads from a raw (unbuffered) descriptor.
///
/// A sized read issues exactly one `read(2)` for at most `limit` bytes and
/// never consumes more, so bytes past the requested count stay in the kernel
/// (`select()` keeps reporting the descriptor readable). A negative or absent
/// limit reads to end of file.
fn raw_read<R: std::io::Read>(reader: &mut R, limit: Option<i64>) -> Result<Vec<u8>, FileError> {
    let max = match limit {
        Some(n) if n >= 0 => Some(usize::try_from(n).unwrap_or(usize::MAX)),
        _ => None,
    };
    match max {
        Some(0) => Ok(Vec::new()),
        Some(max) => {
            // A short read is legal for a raw stream, so allocate exactly the
            // requested size and report whatever the single syscall filled.
            let mut data: Vec<u8> = Vec::new();
            if data.try_reserve_exact(max).is_err() {
                return Err(FileError::Os("out of memory".to_string()));
            }
            data.resize(max, 0);
            loop {
                match reader.read(&mut data) {
                    Ok(0) => {
                        data.clear();
                        return Ok(data);
                    }
                    Ok(read) => {
                        data.truncate(read);
                        return Ok(data);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(FileError::Os(error.to_string())),
                }
            }
        }
        None => {
            let mut data = Vec::new();
            let mut buffer = [0u8; RAW_READ_CHUNK];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => return Ok(data),
                    Ok(read) => data.extend_from_slice(&buffer[..read]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(FileError::Os(error.to_string())),
                }
            }
        }
    }
}

/// Reads one line from a raw descriptor without consuming past the newline.
///
/// The bytes are fetched one at a time, like CPython's raw `FileIO.readline`,
/// so a later read of the same descriptor sees everything after the line.
fn raw_read_line<R: std::io::Read>(
    reader: &mut R,
    limit: Option<i64>,
) -> Result<Vec<u8>, FileError> {
    let max = limit.and_then(|limit| {
        if limit < 0 {
            None
        } else {
            Some(usize::try_from(limit).unwrap_or(usize::MAX))
        }
    });
    let mut data = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if max.is_some_and(|max| data.len() >= max) {
            break;
        }
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                data.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(FileError::Os(error.to_string())),
        }
    }
    Ok(data)
}

/// Decodes text read from a live descriptor stream ([`FileBody::Pipe`] or
/// [`FileBody::Raw`]).
///
/// Native subprocess pipes keep their historical lossy UTF-8 decoding; an
/// fd-backed stream created with another `encoding` uses the strict file
/// decoder so the requested codec is honoured.
fn pipe_text(bytes: &[u8], encoding: FileEncoding) -> Result<String, FileError> {
    match encoding {
        FileEncoding::Utf8 | FileEncoding::Utf8Sig => {
            Ok(String::from_utf8_lossy(bytes).into_owned())
        }
        _ => decode_file_text(bytes, encoding),
    }
}

/// State of a `csv.reader`/`csv.DictReader` object.
///
/// The whole remaining file content is parsed at construction time. Rows and
/// the optional header are native strings, so the object has no Hydro children;
/// yielding a row builds a fresh list (or dict) whose string children the
/// collector then owns.
pub(crate) struct CsvReaderState {
    pub(crate) rows: Vec<Vec<String>>,
    /// `Some` for a `DictReader`: the field names (the first record unless
    /// `fieldnames=` supplied them).
    pub(crate) header: Option<Vec<String>>,
    /// `DictReader(restkey=...)`: where surplus columns are collected.
    pub(crate) restkey: Option<String>,
    /// `DictReader(restval=...)`: the value of an absent trailing column.
    pub(crate) restval: Option<String>,
    /// Next row to yield. Shared by every iterator over this reader, like a
    /// file cursor; atomic so concurrent iterations stay memory-safe.
    pub(crate) index: AtomicUsize,
}

/// State of a `csv.writer`/`csv.DictWriter` object.
pub(crate) struct CsvWriterState {
    /// Tagged target file; traced as a GC edge so the writer keeps it alive.
    pub(crate) file: i64,
    /// `Some` for a `DictWriter`: the column order and allowed keys.
    pub(crate) fieldnames: Option<Vec<String>>,
}

/// State of an `argparse.Namespace`: attribute names and their values, in
/// declaration order. The parser stores `String` keys, so there are no
/// key edges to trace; every value is a GC edge.
pub(crate) struct NamespaceState {
    pub(crate) pairs: Vec<(String, i64)>,
}

/// Attribute table of a class instance.
///
/// Names are shared through a bounded thread-local interner ([`AttrName`]), so
/// only the values are GC edges and setting a common attribute name on many
/// instances does not allocate a fresh string for each one. The table has its
/// own mutex: [`Attributes::set`] and the collector's trace both hold it,
/// which serialises an insertion with the marker's black transition without
/// blocking user code (no user call runs under the lock).
///
/// Visible attributes normally live in `entries`. Once Python asks for
/// `obj.__dict__`, [`Attributes::ensure_live_dict`] moves them into a real
/// dict and records it under [`LIVE_DICT_KEY`]; attribute reads and writes then
/// go through that mapping, so `obj.__dict__` is the instance dictionary
/// CPython exposes instead of a snapshot. Reserved `\0`-prefixed names (native
/// payloads) never enter the mapping.
pub(crate) struct Attributes {
    table: Mutex<AttrTable>,
    /// Set once any entry has ever been inserted. Only ever flips false→true,
    /// so `get` can skip both table locks when the table is still empty. A
    /// stale `true` merely takes the ordinary locked path.
    has_entries: AtomicBool,
    /// Set once any reserved (NUL-prefixed) entry was stored. Payload probes
    /// (`as_list`, `as_str`, `scalar_payload`, ...) read reserved names on every
    /// attribute access; a table that never held one answers them with a single
    /// atomic load instead of locking and hashing.
    has_reserved: AtomicBool,
    /// One bit per hash bucket of the reserved names ever stored here. A probe
    /// for a payload that cannot be present (`as_list` on a `deque`, `as_str`
    /// on a `BytesIO`, ...) answers from this word alone instead of locking
    /// the table and scanning it; a set bit only means "maybe". Bits are never
    /// cleared, so a removed name just costs the ordinary locked lookup.
    reserved_mask: AtomicU64,
    /// Live instance mapping (`0` when `__dict__` was never materialised).
    live: AtomicI64,
    /// Per-instance mutation version; bumped whenever this table's visible
    /// attribute state changes. Memoised attribute lookups key on this instead
    /// of a process-global epoch, so unrelated instances' writes keep their
    /// cache entries valid.
    version: AtomicU64,
}

/// Attribute tables up to this size are searched linearly, avoiding the name
/// index and its hashing for the common small-instance case.
const SMALL_ATTR_SCAN: usize = 16;

/// Reserved attribute-table key holding the live instance mapping as a GC
/// edge. Python never observes it as an attribute: visible lookup reads the
/// mapping itself, and `dir` deduplicates the `__dict__` name it already adds.
const LIVE_DICT_KEY: &str = "__dict__";

/// Fast non-cryptographic hasher for short identifier keys (attribute, method
/// and class-member names). `std`'s SipHash dominated attribute lookups.
#[derive(Default)]
pub(crate) struct NameHasher(u64);

impl std::hash::Hasher for NameHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut hash = self.0;
        let mut rest = bytes;
        while let Some((head, remainder)) = rest.split_first_chunk::<8>() {
            hash = (hash.rotate_left(5) ^ u64::from_le_bytes(*head)).wrapping_mul(K);
            rest = remainder;
        }
        let mut tail = 0u64;
        for (shift, &byte) in rest.iter().enumerate() {
            tail |= u64::from(byte) << (shift * 8);
        }
        self.0 = (hash.rotate_left(5) ^ tail).wrapping_mul(K);
    }
}

/// `String`-keyed map using [`NameHasher`].
pub(crate) type NameMap<V> = HashMap<String, V, std::hash::BuildHasherDefault<NameHasher>>;

/// The [`Attributes::reserved_mask`] bit of a reserved name (FNV-1a folded to
/// six bits).
#[inline]
fn reserved_name_bit(name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in name.as_bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    1u64 << ((hash >> 32) & 63)
}

/// Attribute name stored in an attribute table entry.
///
/// The string itself is shared through a bounded thread-local interner, so
/// inserting a common attribute name on many instances allocates the name once
/// per thread rather than once per instance. The inherent `clone` returning an
/// owned `String` exists for cold collector-facing call sites (`lock_attrs`
/// copies names for `dir()`/test snapshots) that predate the shared entries.
pub(crate) struct AttrName(Arc<str>);

impl AttrName {
    #[inline]
    fn new(name: &str) -> AttrName {
        AttrName(intern_attr_name(name))
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    #[inline]
    fn shared(&self) -> Arc<str> {
        Arc::clone(&self.0)
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub(crate) fn clone(&self) -> String {
        self.0.to_string()
    }
}

impl Deref for AttrName {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

/// Upper bound on the per-thread attribute-name interner. When the cache fills
/// it drops its references (names still held by attribute tables stay alive)
/// so arbitrary user attribute names never leak without bound.
const ATTR_NAME_CACHE_LIMIT: usize = 2048;

/// Number of direct-mapped hot slots in front of the bounded interner set.
/// A direct hit answers the common "same attribute name on many instances"
/// insertion with one byte compare and no hash-set probe.
const ATTR_NAME_DIRECT_SLOTS: usize = 64;

type AttrNameSet = HashSet<Arc<str>, std::hash::BuildHasherDefault<NameHasher>>;

/// Per-thread bounded attribute-name interner: a small direct-mapped hot cache
/// in front of the full set. Both halves are bounded, so arbitrary user
/// attribute names never leak without bound even on a long-lived thread.
struct AttrNameCache {
    direct: [Option<Arc<str>>; ATTR_NAME_DIRECT_SLOTS],
    set: AttrNameSet,
}

impl AttrNameCache {
    fn new() -> AttrNameCache {
        AttrNameCache {
            direct: std::array::from_fn(|_| None),
            set: AttrNameSet::default(),
        }
    }
}

thread_local! {
    static ATTR_NAMES: RefCell<AttrNameCache> = RefCell::new(AttrNameCache::new());
}

/// Hash used for the direct-mapped interner slot.
///
/// Short identifier bytes (the overwhelmingly common case for attribute
/// names) use a cheap folded hash instead of the general byte-chunk hasher;
/// the full set still performs collision-free equality checks, so this only
/// affects cache displacement.
#[inline]
fn attr_name_slot(name: &str) -> usize {
    let mask = ATTR_NAME_DIRECT_SLOTS - 1;
    match name.as_bytes() {
        [first] => usize::from(*first) & mask,
        [first, second] => ((usize::from(*first) * 31) ^ usize::from(*second)) & mask,
        [first, second, third] => {
            ((usize::from(*first) * 31) ^ (usize::from(*second) * 17) ^ usize::from(*third)) & mask
        }
        _ => attr_name_slot_hashed(name) & mask,
    }
}

#[inline]
fn attr_name_slot_hashed(name: &str) -> usize {
    let mut hasher = NameHasher::default();
    hasher.write(name.as_bytes());
    (hasher.finish() >> 32) as usize
}

/// Interns `name`, taking the cold allocation/set path only when the
/// direct-mapped slot misses.
#[inline]
fn intern_attr_name_in(cache: &mut AttrNameCache, name: &str) -> Arc<str> {
    let slot = attr_name_slot(name);
    match &cache.direct[slot] {
        Some(existing) if existing.as_ref() == name => return Arc::clone(existing),
        _ => {}
    }
    intern_attr_name_slow(cache, name, slot)
}

#[inline(never)]
fn intern_attr_name_slow(cache: &mut AttrNameCache, name: &str, slot: usize) -> Arc<str> {
    if let Some(existing) = cache.set.get(name) {
        let interned = Arc::clone(existing);
        cache.direct[slot] = Some(Arc::clone(&interned));
        return interned;
    }
    let interned: Arc<str> = Arc::from(name);
    if cache.set.len() >= ATTR_NAME_CACHE_LIMIT {
        cache.set.clear();
        cache.direct = std::array::from_fn(|_| None);
    }
    cache.set.insert(Arc::clone(&interned));
    cache.direct[slot] = Some(Arc::clone(&interned));
    interned
}

/// Interns an attribute name in the calling thread's bounded cache.
#[inline]
fn intern_attr_name(name: &str) -> Arc<str> {
    ATTR_NAMES.with(|cache| intern_attr_name_in(&mut cache.borrow_mut(), name))
}

/// Attribute entries up to this count live inline in the table; the first
/// spill moves them into the growable `Large` representation (which also owns
/// the name index used above [`SMALL_ATTR_SCAN`]).
const INLINE_ATTRS: usize = 2;

/// Iterator over an attribute table's entries, hiding whether the small
/// inline slots or the spilled vector is in use.
enum AttrEntriesIter<'a> {
    Inline(std::iter::Flatten<std::slice::Iter<'a, Option<(AttrName, i64)>>>),
    Large(std::slice::Iter<'a, (AttrName, i64)>),
}

impl<'a> Iterator for AttrEntriesIter<'a> {
    type Item = &'a (AttrName, i64);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            AttrEntriesIter::Inline(iter) => iter.next(),
            AttrEntriesIter::Large(iter) => iter.next(),
        }
    }
}

/// Insertion-ordered attribute entries of one table.
///
/// The first [`INLINE_ATTRS`] entries live inline (no per-instance heap
/// allocation); a larger table spills to a `Vec` and lazily owns the name
/// index, so a small instance pays none of the vector/index storage while a
/// large one behaves exactly like the old linear-scan-plus-index table.
enum AttrEntriesStorage {
    Inline {
        items: [Option<(AttrName, i64)>; INLINE_ATTRS],
        len: u8,
    },
    Large {
        items: Vec<(AttrName, i64)>,
        index: HashMap<Arc<str>, usize, std::hash::BuildHasherDefault<NameHasher>>,
        index_valid: bool,
    },
}

impl AttrEntriesStorage {
    #[inline]
    fn empty_inline() -> AttrEntriesStorage {
        AttrEntriesStorage::Inline {
            items: [None, None],
            len: 0,
        }
    }
}

struct AttrEntries {
    storage: AttrEntriesStorage,
}

impl AttrEntries {
    #[inline]
    fn new() -> AttrEntries {
        AttrEntries {
            storage: AttrEntriesStorage::empty_inline(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match &self.storage {
            AttrEntriesStorage::Inline { len, .. } => usize::from(*len),
            AttrEntriesStorage::Large { items, .. } => items.len(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        match &self.storage {
            AttrEntriesStorage::Inline { len, .. } => *len == 0,
            AttrEntriesStorage::Large { items, .. } => items.is_empty(),
        }
    }

    #[inline]
    fn get(&self, index: usize) -> Option<&(AttrName, i64)> {
        match &self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                if index < usize::from(*len) {
                    items.get(index).and_then(Option::as_ref)
                } else {
                    None
                }
            }
            AttrEntriesStorage::Large { items, .. } => items.get(index),
        }
    }

    #[inline]
    fn get_mut(&mut self, index: usize) -> Option<&mut (AttrName, i64)> {
        match &mut self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                if index < usize::from(*len) {
                    items.get_mut(index).and_then(Option::as_mut)
                } else {
                    None
                }
            }
            AttrEntriesStorage::Large { items, .. } => items.get_mut(index),
        }
    }

    #[inline]
    fn iter(&self) -> AttrEntriesIter<'_> {
        match &self.storage {
            AttrEntriesStorage::Inline { items, .. } => {
                AttrEntriesIter::Inline(items.iter().flatten())
            }
            AttrEntriesStorage::Large { items, .. } => AttrEntriesIter::Large(items.iter()),
        }
    }

    /// Moves an inline table into the spilled representation with room for
    /// `capacity` entries. The caller holds the table lock.
    fn spill_inline(storage: &mut AttrEntriesStorage, capacity: usize) {
        match std::mem::replace(storage, AttrEntriesStorage::empty_inline()) {
            AttrEntriesStorage::Inline { items, len } => {
                let mut spilled = Vec::with_capacity(capacity.max(usize::from(len)));
                for entry in items.into_iter().take(usize::from(len)).flatten() {
                    spilled.push(entry);
                }
                *storage = AttrEntriesStorage::Large {
                    items: spilled,
                    index: HashMap::with_hasher(
                        std::hash::BuildHasherDefault::<NameHasher>::default(),
                    ),
                    // Entries moved from the inline slots are not in the index;
                    // the first insertion above SMALL_ATTR_SCAN rebuilds it.
                    index_valid: false,
                };
            }
            other => *storage = other,
        }
    }

    /// Appends one entry, keeping the name index in step for a large table.
    #[inline]
    fn push(&mut self, entry: (AttrName, i64)) {
        match &mut self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                let position = usize::from(*len);
                if position < INLINE_ATTRS {
                    items[position] = Some(entry);
                    *len += 1;
                    return;
                }
            }
            AttrEntriesStorage::Large {
                items,
                index,
                index_valid,
            } => {
                let position = items.len();
                if *index_valid {
                    let key = entry.0.shared();
                    items.push(entry);
                    index.insert(key, position);
                } else {
                    items.push(entry);
                }
                return;
            }
        }
        Self::spill_inline(&mut self.storage, 4);
        if let AttrEntriesStorage::Large { items, .. } = &mut self.storage {
            items.push(entry);
        }
    }

    /// Reserves room for `additional` entries before a batched insert.
    fn reserve(&mut self, additional: usize) {
        let spill_capacity = match &mut self.storage {
            AttrEntriesStorage::Inline { len, .. } => {
                let total = usize::from(*len) + additional;
                (total > INLINE_ATTRS).then_some(total.max(4))
            }
            AttrEntriesStorage::Large { items, .. } => {
                items.reserve(additional);
                return;
            }
        };
        if let Some(capacity) = spill_capacity {
            Self::spill_inline(&mut self.storage, capacity);
        }
    }

    /// Removes and returns the entry at `index`, preserving insertion order.
    fn remove(&mut self, index: usize) -> (AttrName, i64) {
        match &mut self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                let count = usize::from(*len);
                assert!(index < count, "attribute index out of bounds");
                let removed = items[index].take().expect("inline attribute slot filled");
                for slot in index..count - 1 {
                    items[slot] = items[slot + 1].take();
                }
                *len -= 1;
                removed
            }
            AttrEntriesStorage::Large {
                items, index_valid, ..
            } => {
                let removed = items.remove(index);
                *index_valid = false;
                removed
            }
        }
    }

    /// Retains only entries matching `predicate`, preserving order.
    fn retain(&mut self, mut predicate: impl FnMut(&(AttrName, i64)) -> bool) {
        match &mut self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                let count = usize::from(*len);
                let mut written = 0usize;
                for read in 0..count {
                    match items[read].take() {
                        Some(entry) if predicate(&entry) => {
                            items[written] = Some(entry);
                            written += 1;
                        }
                        _ => {}
                    }
                }
                *len = written as u8;
            }
            AttrEntriesStorage::Large {
                items, index_valid, ..
            } => {
                items.retain(|entry| predicate(entry));
                *index_valid = false;
            }
        }
    }

    /// Appends every entry of `iter`, in order.
    fn extend<I: IntoIterator<Item = (AttrName, i64)>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.reserve(lower);
        }
        for entry in iter {
            self.push(entry);
        }
    }

    /// Finds `name` without allocating. Large tables with a stale index fall
    /// back to a linear scan rather than rebuilding under a read.
    #[inline]
    fn lookup_shared(&self, name: &str) -> Option<usize> {
        match &self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                let count = usize::from(*len);
                if count == 0 {
                    return None;
                }
                if let Some((key, _)) = items[0].as_ref() {
                    if key.as_str() == name {
                        return Some(0);
                    }
                }
                if count > 1 {
                    if let Some((key, _)) = items[1].as_ref() {
                        if key.as_str() == name {
                            return Some(1);
                        }
                    }
                }
                None
            }
            AttrEntriesStorage::Large {
                items,
                index,
                index_valid,
            } => {
                if items.len() <= SMALL_ATTR_SCAN || !*index_valid {
                    return items.iter().position(|(key, _)| key.as_str() == name);
                }
                index
                    .get(name)
                    .copied()
                    .filter(|&position| position < items.len())
            }
        }
    }

    /// Finds the value stored under `name` without allocating.
    #[inline]
    fn lookup_value_shared(&self, name: &str) -> Option<i64> {
        match &self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                let count = usize::from(*len);
                if count > 0 {
                    if let Some((key, value)) = items[0].as_ref() {
                        if key.as_str() == name {
                            return Some(*value);
                        }
                    }
                    if count > 1 {
                        if let Some((key, value)) = items[1].as_ref() {
                            if key.as_str() == name {
                                return Some(*value);
                            }
                        }
                    }
                }
                None
            }
            AttrEntriesStorage::Large {
                items,
                index,
                index_valid,
            } => {
                if items.len() <= SMALL_ATTR_SCAN || !*index_valid {
                    return items
                        .iter()
                        .find_map(|(key, value)| (key.as_str() == name).then_some(*value));
                }
                index
                    .get(name)
                    .copied()
                    .and_then(|position| items.get(position))
                    .map(|(_, value)| *value)
            }
        }
    }

    /// Marks a large table's name index stale after a removal or retain.
    #[inline]
    fn invalidate_index(&mut self) {
        if let AttrEntriesStorage::Large { index_valid, .. } = &mut self.storage {
            *index_valid = false;
        }
    }

    /// Sets `name` to `value`, appending when the name is new while keeping
    /// its first insertion position. The caller holds the table lock and has
    /// already published the table flags; `intern` runs only for a new name.
    #[inline]
    fn set_value_locked<I: FnMut() -> AttrName>(&mut self, name: &str, value: i64, mut intern: I) {
        match &mut self.storage {
            AttrEntriesStorage::Inline { items, len } => {
                let count = usize::from(*len);
                if count > 0 {
                    if let Some((key, stored)) = items[0].as_mut() {
                        if key.as_str() == name {
                            *stored = value;
                            return;
                        }
                    }
                    if count > 1 {
                        if let Some((key, stored)) = items[1].as_mut() {
                            if key.as_str() == name {
                                *stored = value;
                                return;
                            }
                        }
                    }
                }
                if count < INLINE_ATTRS {
                    items[count] = Some((intern(), value));
                    *len = (count + 1) as u8;
                    return;
                }
            }
            AttrEntriesStorage::Large {
                items,
                index,
                index_valid,
            } => {
                if items.len() <= SMALL_ATTR_SCAN {
                    if let Some(position) = items.iter().position(|(key, _)| key.as_str() == name) {
                        items[position].1 = value;
                        return;
                    }
                    let attr_name = intern();
                    let position = items.len();
                    if *index_valid {
                        index.insert(attr_name.shared(), position);
                    }
                    items.push((attr_name, value));
                    return;
                }
                if !*index_valid {
                    index.clear();
                    index.reserve(items.len());
                    for (position, (key, _)) in items.iter().enumerate() {
                        index.entry(key.shared()).or_insert(position);
                    }
                    *index_valid = true;
                }
                if let Some(position) = index
                    .get(name)
                    .copied()
                    .filter(|&position| position < items.len())
                {
                    items[position].1 = value;
                } else {
                    let attr_name = intern();
                    let position = items.len();
                    index.insert(attr_name.shared(), position);
                    items.push((attr_name, value));
                }
                return;
            }
        }
        // `count == INLINE_ATTRS`: the inline slots are full, so move them to
        // the spilled vector and append the new entry.
        let attr_name = intern();
        Self::spill_inline(&mut self.storage, 4);
        if let AttrEntriesStorage::Large { items, .. } = &mut self.storage {
            items.push((attr_name, value));
        }
    }
}

impl Index<usize> for AttrEntries {
    type Output = (AttrName, i64);

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("attribute index out of bounds")
    }
}

impl IndexMut<usize> for AttrEntries {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        self.get_mut(index).expect("attribute index out of bounds")
    }
}

/// Attribute entries protected by one lock: the insertion-ordered `(name,
/// value)` list and its optional name index.
///
/// Keeping the index under the entries mutex removes the second lock from
/// every attribute read and write, and keeps the collector's lock order
/// single-lock. The index is only used above [`SMALL_ATTR_SCAN`] entries.
struct AttrTable {
    entries: AttrEntries,
}

impl AttrTable {
    #[inline]
    fn new() -> AttrTable {
        AttrTable {
            entries: AttrEntries::new(),
        }
    }

    /// Finds `name` without allocating. Large tables with a stale index fall
    /// back to a linear scan rather than rebuilding under a read.
    #[inline]
    fn lookup_shared(&self, name: &str) -> Option<usize> {
        self.entries.lookup_shared(name)
    }

    /// Finds the value stored under `name` without allocating.
    #[inline]
    fn lookup_value_shared(&self, name: &str) -> Option<i64> {
        self.entries.lookup_value_shared(name)
    }
}

/// Guard returned by the instance/overlay attribute-table locks.
///
/// The collector and cold reflection paths iterate the entries; `clone` keeps
/// the pre-sharing `Vec<(String, i64)>` snapshot shape for callers that want
/// owned names.
pub(crate) struct AttributesGuard<'a> {
    guard: MutexGuard<'a, AttrTable>,
}

impl AttributesGuard<'_> {
    #[inline]
    pub(crate) fn iter(&self) -> impl Iterator<Item = &(AttrName, i64)> + '_ {
        self.guard.entries.iter()
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub(crate) fn clone(&self) -> Vec<(String, i64)> {
        self.iter()
            .map(|(name, value)| (name.as_str().to_string(), *value))
            .collect()
    }
}

impl Attributes {
    #[inline]
    fn new() -> Attributes {
        Attributes {
            table: Mutex::new(AttrTable::new()),
            has_entries: AtomicBool::new(false),
            has_reserved: AtomicBool::new(false),
            reserved_mask: AtomicU64::new(0),
            live: AtomicI64::new(0),
            version: AtomicU64::new(1),
        }
    }

    /// Current version of the visible attribute state.
    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.version.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Invalidates memoised attribute lookups for this instance.
    ///
    /// Every caller holds the table mutex, so no two writers race on the
    /// counter; a relaxed load plus release store replaces the lock-prefixed
    /// read-modify-write on the hot insertion path.
    #[inline]
    fn bump_generation(&self) {
        let next = self
            .version
            .load(std::sync::atomic::Ordering::Relaxed)
            .wrapping_add(1);
        self.version
            .store(next, std::sync::atomic::Ordering::Release);
    }

    /// Locks the table, ignoring poisoning: a panic in user code must not make
    /// the instance unusable.
    #[inline]
    fn lock(&self) -> MutexGuard<'_, AttrTable> {
        self.table
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The live mapping backing `obj.__dict__`, if one was materialised.
    #[inline]
    pub(crate) fn live_dict(&self) -> Option<i64> {
        let mapping = self.live.load(std::sync::atomic::Ordering::Acquire);
        (mapping != 0).then_some(mapping)
    }

    /// Copies the non-reserved entries of a locked table.
    fn visible_pairs(entries: &AttrEntries) -> Vec<(String, i64)> {
        entries
            .iter()
            .filter(|(name, _)| !name.as_str().starts_with('\u{0}'))
            .map(|(name, value)| (name.as_str().to_string(), *value))
            .collect()
    }

    /// Whether this table has ever stored a reserved (NUL-prefixed) entry.
    #[inline]
    pub(crate) fn may_have_reserved_attrs(&self) -> bool {
        self.has_reserved.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The value stored under `name` in a live mapping, if any.
    fn live_lookup(mapping: i64, name: &str) -> Option<i64> {
        dict_data(mapping).and_then(|dict| {
            dict.live_entries()
                .find_map(|(key, value)| (as_str(key) == Some(name)).then_some(value))
        })
    }

    /// Returns the value of `name`, in insertion order.
    ///
    /// A visible name reads the live mapping when one exists; the entries
    /// mirror is only a reflection cache and may lag behind direct
    /// `__dict__` mutations.
    pub(crate) fn get(&self, name: &str) -> Option<i64> {
        // Fast path: a table that has never stored an entry (and never
        // materialised `__dict__`) has nothing to find. `has_entries` is
        // published before any entry or live mapping, so one load answers the
        // common class-overlay/empty-instance miss.
        if !self.has_entries.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let reserved = name.starts_with('\u{0}');
        if reserved
            && (!self.has_reserved.load(std::sync::atomic::Ordering::Acquire)
                || self
                    .reserved_mask
                    .load(std::sync::atomic::Ordering::Acquire)
                    & reserved_name_bit(name)
                    == 0)
        {
            return None;
        }
        if !reserved {
            if let Some(mapping) = self.live_dict() {
                return Attributes::live_lookup(mapping, name);
            }
        }
        let table = self.lock();
        // `__dict__` may have been materialised while we waited for the lock;
        // the visible entries then live in the mapping, not the table. All
        // `live` writers hold the table lock, so the load under the lock only
        // needs relaxed ordering.
        if !reserved {
            let mapping = self.live.load(std::sync::atomic::Ordering::Relaxed);
            if mapping != 0 {
                drop(table);
                return Attributes::live_lookup(mapping, name);
            }
        }
        table.lookup_value_shared(name)
    }

    /// Batch counterpart of [`Self::get`] taking the table lock once.
    ///
    /// Scans without allocating so it is safe for the collector-facing
    /// insertion-barrier ordering: no lock is held across GC allocation.
    fn get_attrs(&self, names: &[&str], out: &mut [Option<i64>]) {
        // Every slot of `out` is written (including misses) so callers do not
        // need a separate initialising pass. `has_entries` is published before
        // any reserved entry or live mapping, so an empty table has no matches
        // of either kind.
        if !self.has_entries.load(std::sync::atomic::Ordering::Acquire) {
            out.fill(None);
            return;
        }
        let all_reserved = names.iter().copied().all(|name| name.starts_with('\u{0}'));
        if all_reserved {
            if !self.has_reserved.load(std::sync::atomic::Ordering::Acquire) {
                out.fill(None);
                return;
            }
            let mask = self
                .reserved_mask
                .load(std::sync::atomic::Ordering::Acquire);
            if names
                .iter()
                .copied()
                .all(|name| mask & reserved_name_bit(name) == 0)
            {
                out.fill(None);
                return;
            }
        }
        let table = self.lock();
        // All `live` writers hold the table lock; relaxed is sufficient here.
        let live = self.live.load(std::sync::atomic::Ordering::Relaxed);
        let mut flags_loaded = false;
        let mut has_reserved = false;
        let mut mask = 0u64;
        for (slot, &name) in out.iter_mut().zip(names.iter()) {
            if name.starts_with('\u{0}') {
                if !flags_loaded {
                    flags_loaded = true;
                    has_reserved = self.has_reserved.load(std::sync::atomic::Ordering::Acquire);
                    if has_reserved {
                        mask = self
                            .reserved_mask
                            .load(std::sync::atomic::Ordering::Acquire);
                    }
                }
                *slot = if has_reserved && mask & reserved_name_bit(name) != 0 {
                    table.lookup_value_shared(name)
                } else {
                    None
                };
            } else if live != 0 {
                *slot = Attributes::live_lookup(live, name);
            } else {
                *slot = table.lookup_value_shared(name);
            }
        }
    }

    /// Inserts one pair into a locked table without publishing the atomic
    /// flags; the caller already owns those publications.
    #[inline]
    fn insert_pair_locked(table: &mut AttrTable, owner: i64, name: &str, value: i64) {
        table
            .entries
            .set_value_locked(name, value, || AttrName::new(name));
        crate::heap::write_barrier_edge(owner, value);
    }

    /// Stores one visible pair in a locked table: publishes `has_entries`,
    /// performs the insertion (with its barrier) and bumps the generation.
    #[inline]
    fn set_plain_entry(&self, table: &mut AttrTable, owner: i64, name: &str, value: i64) {
        self.has_entries
            .store(true, std::sync::atomic::Ordering::Release);
        Attributes::insert_pair_locked(table, owner, name, value);
        self.bump_generation();
    }

    /// Reserved (`\0`-prefixed) counterpart of [`Self::set_plain_entry`].
    fn set_reserved_entry(&self, table: &mut AttrTable, owner: i64, name: &str, value: i64) {
        // The mask is published before `has_reserved`, so a reader that sees
        // the flag also sees the bit.
        self.reserved_mask
            .fetch_or(reserved_name_bit(name), std::sync::atomic::Ordering::AcqRel);
        self.has_reserved
            .store(true, std::sync::atomic::Ordering::Release);
        self.set_plain_entry(table, owner, name, value);
    }

    /// Inserts a batch into a locked table. The reserved flags and
    /// `has_entries` were published by the caller once, before any entry
    /// became visible; names are interned only for new entries.
    fn insert_batch_locked(table: &mut AttrTable, owner: i64, pairs: &[(&str, i64)]) {
        ATTR_NAMES.with(|cache| {
            let mut cache = cache.borrow_mut();
            for &(name, value) in pairs {
                table.entries.set_value_locked(name, value, || {
                    AttrName(intern_attr_name_in(&mut cache, name))
                });
                crate::heap::write_barrier_edge(owner, value);
            }
        });
    }

    /// Sets `name` to `value`, keeping the first insertion position. The
    /// insertion barrier is published while the table is still locked, so a
    /// concurrent marker cannot miss the new edge.
    pub(crate) fn set(&self, owner: i64, name: String, value: i64) {
        self.set_str(owner, &name, value);
    }

    /// [`Self::set`] taking a borrowed name, allocating the key only when an
    /// entry must actually be inserted.
    #[inline]
    pub(crate) fn set_str(&self, owner: i64, name: &str, value: i64) {
        if name.starts_with('\u{0}') {
            self.set_reserved_str(owner, name, value);
            return;
        }
        // Common case: no live `__dict__` mapping. Take the table lock and
        // check `live` once under it; every `live` writer holds this lock, so
        // the relaxed load observes the committed mapping without a second
        // atomic load on the plain-instance insertion path.
        let mut table = self.lock();
        if self.live.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            self.set_plain_entry(&mut table, owner, name, value);
            return;
        }
        drop(table);
        self.set_live_str(owner, name, value);
    }

    /// Reserved attribute insertion, kept out of line so the plain-instance
    /// fast path stays small.
    #[inline(never)]
    fn set_reserved_str(&self, owner: i64, name: &str, value: i64) {
        let mut table = self.lock();
        self.set_reserved_entry(&mut table, owner, name, value);
    }

    /// Inserts into a live `__dict__` mapping, allocating the Python key
    /// outside the table lock (allocation can collect, and the collector takes
    /// this lock while tracing the instance).
    #[inline(never)]
    fn set_live_str(&self, owner: i64, name: &str, value: i64) {
        loop {
            let mapping = self.live.load(std::sync::atomic::Ordering::Acquire);
            if mapping == 0 {
                let mut table = self.lock();
                if self.live.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                    self.set_plain_entry(&mut table, owner, name, value);
                    return;
                }
                continue;
            }
            let roots = crate::heap::root_values(&[owner, mapping, value]);
            let key = str_alloc(name.to_string());
            let _ = crate::heap::root_values(&[key]);
            let table = self.lock();
            if self.live.load(std::sync::atomic::Ordering::Relaxed) != mapping {
                // `__dict__` was replaced while the key was allocated.
                drop(table);
                crate::heap::release_roots(roots);
                continue;
            }
            crate::container::dict_set(mapping, key, value);
            self.bump_generation();
            drop(table);
            crate::heap::release_roots(roots);
            return;
        }
    }

    /// Sets every `(name, value)` pair with one table lock when no live
    /// `__dict__` mapping exists, falling back to per-pair [`Self::set_str`]
    /// otherwise. Preserves first-insertion order and overwrite semantics.
    pub(crate) fn set_attrs_str(&self, owner: i64, pairs: &[(&str, i64)]) {
        if pairs.is_empty() {
            return;
        }
        loop {
            let mut table = self.lock();
            if self.live.load(std::sync::atomic::Ordering::Relaxed) != 0 {
                drop(table);
                if self.live.load(std::sync::atomic::Ordering::Acquire) != 0 {
                    for &(name, value) in pairs {
                        self.set_str(owner, name, value);
                    }
                    return;
                }
                // A live mapping was installed and then deleted while waiting
                // for the lock; retry the batch path.
                continue;
            }
            let mut any_reserved = false;
            let mut reserved_bits = 0u64;
            for &(name, _) in pairs {
                if name.starts_with('\u{0}') {
                    any_reserved = true;
                    reserved_bits |= reserved_name_bit(name);
                }
            }
            if any_reserved {
                // The mask is published before `has_reserved`, so a reader
                // that sees the flag also sees the bit.
                self.reserved_mask
                    .fetch_or(reserved_bits, std::sync::atomic::Ordering::AcqRel);
                self.has_reserved
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            self.has_entries
                .store(true, std::sync::atomic::Ordering::Release);
            if table.entries.is_empty() {
                // Fresh instance batch: one allocation sized for every pair.
                table.entries.reserve(pairs.len());
            }
            Attributes::insert_batch_locked(&mut table, owner, pairs);
            self.bump_generation();
            return;
        }
    }

    /// Copies the `(name, value)` pairs in insertion order.
    ///
    /// The snapshot takes the table lock only for the clone and owns its names,
    /// so the caller may allocate (which can collect) afterwards without
    /// holding the guard. When a live mapping exists it is authoritative for
    /// the visible names and reserved entries are appended before them.
    pub(crate) fn snapshot(&self) -> Vec<(String, i64)> {
        loop {
            let Some(mapping) = self.live_dict() else {
                let table = self.lock();
                // A concurrent `__dict__` access may have just migrated the
                // visible entries into a mapping; retry instead of returning
                // the now-hidden part of the table.
                if self.live_dict().is_none() {
                    return table
                        .entries
                        .iter()
                        .map(|(name, value)| (name.as_str().to_string(), *value))
                        .collect();
                }
                continue;
            };
            let visible: Vec<(String, i64)> = match dict_data(mapping) {
                Some(dict) => dict
                    .live_entries()
                    .filter_map(|(key, value)| as_str(key).map(|name| (name.to_string(), value)))
                    .collect(),
                None => Vec::new(),
            };
            let hidden: Vec<(String, i64)> = self
                .lock()
                .entries
                .iter()
                .filter(|(name, _)| name.as_str().starts_with('\u{0}'))
                .map(|(name, value)| (name.as_str().to_string(), *value))
                .collect();
            return hidden.into_iter().chain(visible).collect();
        }
    }

    /// Removes `name` and returns its value, or `None` when the attribute does
    /// not exist. The dropped edge is safe for an in-progress marking cycle:
    /// the value was already marked when the edge was published.
    pub(crate) fn remove(&self, name: &str) -> Option<i64> {
        if name.starts_with('\u{0}') {
            let mut table = self.lock();
            let position = table.lookup_shared(name)?;
            let removed = table.entries.remove(position).1;
            table.entries.invalidate_index();
            self.bump_generation();
            return Some(removed);
        }
        loop {
            let mapping = self.live.load(std::sync::atomic::Ordering::Acquire);
            if mapping == 0 {
                let mut table = self.lock();
                if self.live.load(std::sync::atomic::Ordering::Acquire) == 0 {
                    let position = table.lookup_shared(name)?;
                    let removed = table.entries.remove(position).1;
                    table.entries.invalidate_index();
                    self.bump_generation();
                    return Some(removed);
                }
                continue;
            }
            let removed = {
                let mut dict = dict_pairs_mut(mapping)?;
                // The guard's backing slice may contain tombstones; only live
                // entries are candidates for removal.
                let key = dict
                    .live_entries()
                    .find_map(|(key, _)| (as_str(key) == Some(name)).then_some(key))?;
                dict.remove(key).map(|(_, value)| value)
            };
            // Keep the reflection cache from resurrecting the removed name.
            let mut table = self.lock();
            if self.live.load(std::sync::atomic::Ordering::Acquire) == mapping {
                if let Some(position) = table.lookup_shared(name) {
                    table.entries.remove(position);
                    table.entries.invalidate_index();
                }
            }
            if removed.is_some() {
                self.bump_generation();
            }
            drop(table);
            return removed;
        }
    }

    /// Installs the live mapping for `owner`, migrating the visible entries.
    ///
    /// The mapping is built outside the table lock (allocation may collect).
    /// At commit the table is locked, a concurrent mapping installed by another
    /// thread wins, and a visible attribute written while the mapping was
    /// built aborts the attempt so the retry migrates it too.
    pub(crate) fn ensure_live_dict(&self, owner: i64) -> Option<i64> {
        if let Some(mapping) = self.live_dict() {
            return Some(mapping);
        }
        loop {
            let snapshot = {
                let table = self.lock();
                Attributes::visible_pairs(&table.entries)
            };
            let owner_root = crate::heap::root_values(&[owner]);
            let mapping = dict_new(Vec::new());
            let mapping_root = crate::heap::root_values(&[mapping]);
            for (name, value) in &snapshot {
                let pair_root = crate::heap::root_values(&[*value]);
                let key = str_alloc(name.clone());
                let _key_root = crate::heap::root_values(&[key]);
                crate::container::dict_set(mapping, key, *value);
                crate::heap::release_roots(pair_root);
            }
            let mut table = self.lock();
            if let Some(existing) = self.live_dict() {
                drop(table);
                crate::heap::release_roots(mapping_root);
                crate::heap::release_roots(owner_root);
                return Some(existing);
            }
            let current = Attributes::visible_pairs(&table.entries);
            if current != snapshot {
                drop(table);
                crate::heap::release_roots(mapping_root);
                crate::heap::release_roots(owner_root);
                continue;
            }
            table
                .entries
                .retain(|(name, _)| name.as_str().starts_with('\u{0}'));
            table.entries.push((AttrName::new(LIVE_DICT_KEY), mapping));
            table.entries.invalidate_index();
            crate::heap::write_barrier_edge(owner, mapping);
            self.has_entries
                .store(true, std::sync::atomic::Ordering::Release);
            self.live
                .store(mapping, std::sync::atomic::Ordering::Release);
            self.bump_generation();
            drop(table);
            crate::heap::release_roots(mapping_root);
            crate::heap::release_roots(owner_root);
            return Some(mapping);
        }
    }

    /// Adopts `mapping` as `owner`'s instance dictionary (`obj.__dict__ = d`).
    ///
    /// The mapping object itself becomes the live dictionary, matching
    /// CPython identity, and the reserved entries survive the replacement.
    pub(crate) fn adopt_live_dict(&self, owner: i64, mapping: i64) {
        let roots = crate::heap::root_values(&[owner, mapping]);
        {
            let mut table = self.lock();
            if self.live.load(std::sync::atomic::Ordering::Acquire) == mapping {
                drop(table);
                crate::heap::release_roots(roots);
                return;
            }
            table
                .entries
                .retain(|(name, _)| name.as_str().starts_with('\u{0}'));
            table.entries.push((AttrName::new(LIVE_DICT_KEY), mapping));
            table.entries.invalidate_index();
            crate::heap::write_barrier_edge(owner, mapping);
            self.has_entries
                .store(true, std::sync::atomic::Ordering::Release);
            self.live
                .store(mapping, std::sync::atomic::Ordering::Release);
            self.bump_generation();
        }
        crate::heap::release_roots(roots);
    }

    /// Detaches `obj.__dict__` (`del obj.__dict__`).
    ///
    /// The live mapping and every visible entry are dropped; reserved
    /// (`\0`-prefixed) runtime entries and their GC edges stay. The next
    /// `instance_dict` call materialises a fresh empty mapping, like CPython's
    /// managed dict being re-created on demand after the deletion.
    fn delete_live_dict(&self) {
        let mut table = self.lock();
        table
            .entries
            .retain(|(name, _)| name.as_str().starts_with('\u{0}'));
        table.entries.invalidate_index();
        self.live.store(0, std::sync::atomic::Ordering::Release);
        self.bump_generation();
    }

    /// Refreshes the entries mirror from the live mapping so reflection
    /// (`dir`, `gc.get_objects`) sees direct `obj.__dict__` mutations.
    ///
    /// The mirror is redundant for reachability: the mapping itself is a
    /// traced edge of the instance, so a stale mirror cannot lose a child.
    fn sync_live_mirror(&self) {
        let Some(mapping) = self.live_dict() else {
            return;
        };
        let visible: Vec<(AttrName, i64)> = match dict_data(mapping) {
            Some(dict) => dict
                .live_entries()
                .filter_map(|(key, value)| as_str(key).map(|name| (AttrName::new(name), value)))
                .collect(),
            None => return,
        };
        let live_name = AttrName::new(LIVE_DICT_KEY);
        let mut table = self.lock();
        if self.live.load(std::sync::atomic::Ordering::Acquire) != mapping {
            return;
        }
        table
            .entries
            .retain(|(name, _)| name.as_str().starts_with('\u{0}'));
        table.entries.push((live_name, mapping));
        table.entries.extend(visible);
        table.entries.invalidate_index();
        self.bump_generation();
    }
}

/// State of a class object: its Python-visible name, its bases, its C3
/// linearization, its methods, the attributes frozen when the class statement
/// ran and the attributes assigned after creation.
///
/// A method is an ordinary function value plus its binding kind. `base` is the
/// first entry of `bases` and stays available to the native modules that walk
/// the primary inheritance chain; `mro` is the authoritative lookup order for
/// [`class_lookup`], `isinstance`, `issubclass` and `super`.
///
/// The frozen namespace (`methods`/`attrs`) is immutable after construction, so
/// lookups need no lock and the collector can read it directly. Runtime class
/// assignment writes to `overlay` (a locked table with insertion barriers) and
/// runtime deletion records the name in `deleted`; both shadow the frozen
/// namespace without touching it.
pub(crate) struct ClassState {
    pub(crate) name: String,
    pub(crate) base: i64,
    /// All declared bases in order (`bases[0] == base`, or empty).
    pub(crate) bases: Vec<i64>,
    /// C3 linearization of the ancestors in lookup order. Excludes `self`.
    pub(crate) mro: Vec<i64>,
    /// Explicit metaclass, or `NONE` when the default `type` behaviour applies.
    pub(crate) metaclass: i64,
    pub(crate) methods: Vec<(String, i64, MethodKind)>,
    /// Method name → position in `methods`; filled once at construction.
    pub(crate) method_positions: NameMap<usize>,
    pub(crate) attrs: Vec<(String, i64)>,
    /// The frozen body namespace in publication order (attribute names in
    /// the order the class statement evaluated them, followed by method names
    /// the namespace did not already carry). Both the metaclass namespace and
    /// `Cls.__dict__` iterate this one list, so their orders never diverge.
    pub(crate) definition_order: Vec<String>,
    /// Attribute name → position in `attrs`; filled once at construction.
    pub(crate) attr_positions: NameMap<usize>,
    /// Attributes assigned through `Cls.name = value` after creation.
    pub(crate) overlay: Attributes,
    /// Names removed through `del Cls.name` after creation.
    pub(crate) deleted: Mutex<Vec<String>>,
    /// Set once any name has ever been deleted. Only flips false→true, so a
    /// lookup can skip the `deleted` lock while the tombstone list is empty.
    has_deleted: AtomicBool,
    /// `__slots__` names; empty when the class has an instance `__dict__`.
    pub(crate) slots: Vec<String>,
    /// Whether instances of the class have a `__dict__`. False for a
    /// slots-only class (a `__slots__` declaration without `"__dict__"`),
    /// which rejects attributes outside `slots`.
    pub(crate) has_dict: bool,
    /// Marker bits of this class's own frozen attributes.
    pub(crate) own_markers: u32,
    /// Marker bits of this class and every ancestor in `mro` (matching the
    /// frozen own-attribute probes `class_carries_marker` used to perform).
    pub(crate) marker_bits: u32,
}

impl ClassState {
    fn method(&self, name: &str) -> Option<(MethodKind, i64)> {
        let position = *self.method_positions.get(name)?;
        let (_, function, kind) = &self.methods[position];
        Some((*kind, *function))
    }

    fn attr(&self, name: &str) -> Option<i64> {
        let position = *self.attr_positions.get(name)?;
        Some(self.attrs[position].1)
    }

    /// Locks the post-creation overlay for the collector; the guard must stay
    /// alive until the marker turns the class black.
    pub(crate) fn lock_overlay(&self) -> AttributesGuard<'_> {
        AttributesGuard {
            guard: self.overlay.lock(),
        }
    }

    /// Locks the deleted-name list, ignoring poisoning.
    fn lock_deleted(&self) -> MutexGuard<'_, Vec<String>> {
        self.deleted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether `name` was deleted from this class after creation.
    fn is_deleted(&self, name: &str) -> bool {
        if !self.has_deleted.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        self.lock_deleted()
            .iter()
            .any(|existing| existing.as_str() == name)
    }
}

/// State of a class instance: the class it was created from and its mutable
/// attribute table.
pub(crate) struct InstanceState {
    pub(crate) class: i64,
    pub(crate) attrs: Attributes,
}

impl InstanceState {
    /// Locks the attribute table for the collector: the guard must stay alive
    /// until the marker turns the instance black.
    ///
    /// The visible mirror is refreshed first so reflection sees direct
    /// `obj.__dict__` mutations; the mapping itself is already a traced edge,
    /// so GC correctness does not depend on the mirror.
    pub(crate) fn lock_attrs(&self) -> AttributesGuard<'_> {
        self.attrs.sync_live_mirror();
        AttributesGuard {
            guard: self.attrs.lock(),
        }
    }
}

/// Payload of a `memoryview` value.
///
/// The view never copies the exporter: `buffer` is the `bytes`/`bytearray`
/// object (or an `array.array`, whose packed payload is a `bytearray`) and is
/// traced, so a live view keeps it alive. `offset` and `stride` address the
/// view through the exporter's current payload, which is what makes writes
/// through a view observable on the buffer (and vice versa). Only
/// one-dimensional, single-byte-element views are constructed by the runtime,
/// except that `cast(..., shape)` records the requested dimensionality in
/// `ndim`; `shape`/`strides` are still reported (and traced as native state)
/// so the Python-visible attributes behave.
pub(crate) struct MemoryViewState {
    /// Exporter object (`bytes`, `bytearray` or `array.array`); `NONE` after
    /// `release()`.
    pub(crate) buffer: i64,
    /// Byte offset of the first element inside the exporter.
    pub(crate) offset: usize,
    /// Number of elements.
    pub(crate) length: usize,
    /// Byte stride between elements (negative for a reversed slice).
    pub(crate) stride: isize,
    /// Struct format character; `'B'` (unsigned bytes) by default.
    pub(crate) format: char,
    /// Bytes per element (`1` for every supported format).
    pub(crate) itemsize: usize,
    /// Whether the exporter is immutable (`bytes`).
    pub(crate) readonly: bool,
    /// `true` once `release()` ran; every other operation then raises.
    pub(crate) released: bool,
    /// `true` for a view created over the whole exporter. Such a view follows
    /// the exporter's current length (a `bytearray`/`array.array` that grows or
    /// shrinks is observed live); slices and casts are fixed windows.
    pub(crate) whole: bool,
    /// Number of dimensions reported by `ndim`. Views are byte-addressed and
    /// always expose a flat sequence of elements; the count is recorded so a
    /// `cast(..., shape)` view can still be rejected by single-byte buffer
    /// consumers and report its dimensionality.
    pub(crate) ndim: usize,
    /// Explicit multi-dimensional shape from `cast(format, shape)`. Empty for
    /// ordinary one-dimensional views, whose shape is `(len,)`.
    pub(crate) shape: Vec<usize>,
    /// Cached hash for a read-only view (`weakref`-like: releasing keeps it).
    pub(crate) cached_hash: Option<i64>,
    /// Python object whose `__buffer__` produced this view, if any.
    pub(crate) owner: i64,
    /// The `memoryview` returned by the owner's `__buffer__`, passed back to
    /// `__release_buffer__`.
    pub(crate) owned_view: i64,
    /// Exporter key registered in `BUFFER_EXPORTS`, or `0` for a view over
    /// immutable storage. A live bytearray export forbids resizing.
    pub(crate) export_key: i64,
}

thread_local! {
    /// Live writable buffer exports keyed by exporter object.
    static BUFFER_EXPORTS: std::cell::RefCell<HashMap<i64, usize>> =
        std::cell::RefCell::new(HashMap::new());
    /// Native operations (`hash`/`hex`) currently pinning the exporter while
    /// they read user code; `memoryview.release` rejects releasing a view
    /// whose exporter is pinned by an in-flight native operation.
    static BUFFER_PINS: std::cell::RefCell<HashMap<i64, usize>> =
        std::cell::RefCell::new(HashMap::new());
}

/// Object identity that owns a bytearray's storage (the instance itself or
/// the container payload of a subclass).
fn bytearray_storage_key(v: i64) -> i64 {
    if crate::modules::io::memio_bytes_instance(v) {
        return v;
    }
    container_payload_of(v, KIND_BYTEARRAY).unwrap_or(v)
}

/// Forgets every export/pin recorded for the address `v`. A freshly created
/// `BytesIO` calls this: the address may have belonged to a dead object whose
/// exporting `memoryview` the collector has not finalised yet (for example the
/// view `ForkingPickler.dumps` returns from `getbuffer()`), and the new object
/// must not inherit that count.
pub(crate) fn forget_buffer_exports(v: i64) {
    BUFFER_EXPORTS.with(|exports| {
        exports.borrow_mut().remove(&v);
    });
    BUFFER_PINS.with(|pins| {
        pins.borrow_mut().remove(&v);
    });
}

/// Whether a native operation currently pins `v`'s buffer.
pub(crate) fn buffer_has_pin(v: i64) -> bool {
    let key = bytearray_storage_key(v);
    BUFFER_PINS.with(|pins| pins.borrow().get(&key).copied().unwrap_or(0) > 0)
}

/// Whether any live writable `memoryview` (or native pin) exports `v`'s buffer.
pub(crate) fn buffer_has_exports(v: i64) -> bool {
    let key = bytearray_storage_key(v);
    if BUFFER_EXPORTS.with(|exports| exports.borrow().get(&key).copied().unwrap_or(0) > 0) {
        return true;
    }
    BUFFER_PINS.with(|pins| pins.borrow().get(&key).copied().unwrap_or(0) > 0)
}

fn register_buffer_export(exporter: i64) -> i64 {
    if as_bytearray(exporter).is_none()
        && !crate::modules::array_mod::is_array(exporter)
        && !crate::modules::io::memio_bytes_instance(exporter)
    {
        return 0;
    }
    let key = bytearray_storage_key(exporter);
    BUFFER_EXPORTS.with(|exports| *exports.borrow_mut().entry(key).or_insert(0) += 1);
    key
}

/// Temporarily pins a writable buffer against resizing while a native view
/// operation reads user code (re-entrant `__len__`/`__hash__` hooks).
pub(crate) fn hold_buffer_export(exporter: i64) -> i64 {
    if as_bytearray(exporter).is_none()
        && !crate::modules::array_mod::is_array(exporter)
        && !crate::modules::io::memio_bytes_instance(exporter)
    {
        return 0;
    }
    let key = bytearray_storage_key(exporter);
    BUFFER_PINS.with(|pins| *pins.borrow_mut().entry(key).or_insert(0) += 1);
    key
}

/// Releases a pin acquired with [`hold_buffer_export`].
pub(crate) fn release_buffer_export(key: i64) {
    if key == 0 {
        return;
    }
    BUFFER_PINS.with(|pins| {
        let mut pins = pins.borrow_mut();
        if let Some(count) = pins.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                pins.remove(&key);
            }
        }
    });
}

fn unregister_buffer_export(key: i64) {
    if key == 0 {
        return;
    }
    BUFFER_EXPORTS.with(|exports| {
        let mut exports = exports.borrow_mut();
        if let Some(count) = exports.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                exports.remove(&key);
            }
        }
    });
}

impl MemoryViewState {
    /// Releases this view's buffer export, if it registered one.
    pub(crate) fn release_export(&mut self) {
        if self.export_key != 0 {
            unregister_buffer_export(self.export_key);
            self.export_key = 0;
        }
    }

    /// Number of visible elements.
    ///
    /// A whole-exporter view reports the exporter's current length, so a
    /// `memoryview(ba)` observes `ba.append(...)`/`del ba[:]`; a sliced view
    /// keeps the window it was created with. A released view has no elements.
    pub(crate) fn len(&self) -> usize {
        if self.released {
            return 0;
        }
        if self.whole {
            return memoryview_exporter_len(self.buffer).unwrap_or(0) / self.itemsize.max(1);
        }
        self.length
    }

    /// Python-visible shape tuple dimensions.
    pub(crate) fn shape_dims(&self) -> Vec<usize> {
        if self.shape.is_empty() {
            vec![self.len()]
        } else {
            self.shape.clone()
        }
    }

    /// Whether the view has no visible elements.
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of visible bytes.
    ///
    /// Derived from [`Self::len`], so a whole-exporter view reports the
    /// exporter's current byte count (including an `array.array`).
    pub(crate) fn nbytes(&self) -> usize {
        self.len().saturating_mul(self.itemsize)
    }

    /// Byte offset of element `index`, or `None` when out of range.
    pub(crate) fn element_offset(&self, index: usize) -> Option<usize> {
        if index >= self.len() {
            return None;
        }
        let delta = self.stride.checked_mul(index as isize)?;
        self.offset.checked_add_signed(delta)
    }
}

/// Which `dict` view a [`DictViewState`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DictViewKind {
    Keys,
    Values,
    Items,
}

impl DictViewKind {
    /// Python-visible type name (`dict_keys`, ...).
    pub(crate) fn type_name(self) -> &'static str {
        match self {
            DictViewKind::Keys => "dict_keys",
            DictViewKind::Values => "dict_values",
            DictViewKind::Items => "dict_items",
        }
    }
}

/// Payload of a live `dict` view. The dict is a traced GC edge; every
/// operation re-reads its current contents, so a view never copies.
pub(crate) struct DictViewState {
    pub(crate) dict: i64,
    pub(crate) kind: DictViewKind,
}

/// Payload of a `super(C, obj)` proxy: the class whose position in the MRO the
/// lookup starts after, plus the receiver the attributes bind to.
pub(crate) struct SuperState {
    pub(crate) class: i64,
    pub(crate) object: i64,
}

/// Payload of a user-defined exception instance: the Python class value (which
/// preserves identity for `type`, `isinstance` and `except`) and the native
/// `ExcData` the exception machinery raises, matches and prints.
pub(crate) struct ExcInstanceState {
    pub(crate) class: i64,
    pub(crate) data: ExcData,
    /// Instance attributes (`e.extra = 7`), shared with ordinary instances so
    /// user exception classes keep their class methods and data attributes.
    pub(crate) attrs: Attributes,
}

impl ExcInstanceState {
    /// Locks the attribute table for the collector: the guard must stay alive
    /// until the marker turns the instance black.
    pub(crate) fn lock_attrs(&self) -> AttributesGuard<'_> {
        AttributesGuard {
            guard: self.attrs.lock(),
        }
    }
}

/// Binding kind of a [`DescriptorState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DescriptorKind {
    /// `classmethod(target)`: binds the owner class as the first argument.
    Classmethod,
    /// `staticmethod(target)`: returns the target unchanged.
    Staticmethod,
    /// `property([getter[, setter[, deleter]]])`: calls the getter on access.
    /// The zero-argument form is a blank descriptor whose slots are `NONE` and
    /// whose attribute table is writable afterwards.
    Property,
    /// The `type.__dict__["__annotations__"]` getset descriptor: `__get__`
    /// reports a class's own annotations and `__set__` replaces them.
    TypeAnnotations,
}

impl DescriptorKind {
    /// Python-visible type name.
    pub(crate) fn type_name(self) -> &'static str {
        match self {
            DescriptorKind::Classmethod => "classmethod",
            DescriptorKind::Staticmethod => "staticmethod",
            DescriptorKind::Property => "property",
            DescriptorKind::TypeAnnotations => "getset_descriptor",
        }
    }
}

/// Payload of a built-in descriptor value created by the `classmethod`,
/// `staticmethod` or `property` builtins, or the `type.__annotations__`
/// getset descriptor.
///
/// The target may be any callable or class value. `setter`/`deleter` are only
/// meaningful for `property` and are `NONE` when absent.
///
/// A `property` also has a writable attribute table, like CPython's blank
/// `property()` object: `enum` builds a redirect descriptor with
/// `p = property(); p.member = ...; p.fget = ...; p._get = ...`. Assignments
/// to `fget`/`fset`/`fdel` shadow the constructor slots (they live in `attrs`
/// under those names), and every other name is stored verbatim.
pub(crate) struct DescriptorState {
    pub(crate) kind: DescriptorKind,
    pub(crate) target: i64,
    pub(crate) setter: i64,
    pub(crate) deleter: i64,
    /// CPython's `propertyobject.getter_doc`: the effective docstring came
    /// from the getter rather than from an explicit `doc=` argument (or a
    /// later `__doc__` assignment). `property_copy` consults it so that a
    /// `.getter(new)` copy prefers the *new* getter's docstring.
    pub(crate) getter_doc: bool,
    attrs: Attributes,
}

impl DescriptorState {
    /// Whether the docstring was derived from the getter (CPython's
    /// `getter_doc`).
    pub(crate) fn has_getter_doc(&self) -> bool {
        self.getter_doc
    }

    /// Reads a property component (`fget`/`fset`/`fdel`), preferring a value
    /// assigned after construction over the constructor slot.
    fn property_component(&self, name: &str, fallback: i64) -> i64 {
        if self.kind != DescriptorKind::Property {
            return fallback;
        }
        self.attrs.get(name).unwrap_or(fallback)
    }

    /// Effective `fget` of a `property` (the getter function or `NONE`).
    pub(crate) fn fget(&self) -> i64 {
        self.property_component("fget", self.target)
    }

    /// Effective `fset` of a `property` (the setter function or `NONE`).
    pub(crate) fn fset(&self) -> i64 {
        self.property_component("fset", self.setter)
    }

    /// Effective `fdel` of a `property` (the deleter function or `NONE`).
    pub(crate) fn fdel(&self) -> i64 {
        self.property_component("fdel", self.deleter)
    }

    /// Reads an arbitrary attribute assigned to the descriptor.
    pub(crate) fn attr(&self, name: &str) -> Option<i64> {
        self.attrs.get(name)
    }

    /// Assigns an arbitrary attribute to the descriptor. The insertion barrier
    /// reaches the collector through [`Attributes::set`].
    pub(crate) fn set_attr(&self, owner: i64, name: String, value: i64) {
        self.attrs.set(owner, name, value);
    }

    /// Locks the attribute table for the collector, which must keep the guard
    /// until the marker turns the descriptor black.
    pub(crate) fn lock_attrs(&self) -> AttributesGuard<'_> {
        AttributesGuard {
            guard: self.attrs.lock(),
        }
    }
}

/// State of a module value: its import name and, for a compiled extension
/// module, the shared-object path attribute reads dispatch through. The value
/// holds no Hydro children; attribute access goes through `crate::modules`.
pub(crate) struct ModuleState {
    pub(crate) name: String,
    /// Canonical shared-object path for an extension module.
    pub(crate) path: Option<String>,
}

impl ModuleState {
    /// The module's import name, e.g. `"errno"`.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The shared-object path when this value is a compiled extension module.
    pub(crate) fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }
}

/// Native text stream behind `sys.stdin` / `sys.stdout` / `sys.stderr`.
///
/// The stream stores only its standard descriptor (0, 1 or 2); reading goes
/// through `std::io::stdin` and writing through `std::io::stdout`/`stderr`,
/// one unbuffered-and-flushed call per `write`. It holds no Hydro values, so the
/// collector never traces children.
pub(crate) struct StdStreamState {
    fd: i32,
    /// `errors` handler recorded by `TextIOWrapper.reconfigure`. Hydro's
    /// standard streams encode UTF-8 losslessly, so the policy is reported by
    /// the `errors` attribute but does not change the emitted bytes.
    errors: std::sync::Mutex<String>,
}

impl StdStreamState {
    /// The descriptor (`0` stdin, `1` stdout, `2` stderr).
    pub(crate) fn fd(&self) -> i32 {
        self.fd
    }

    /// Python-visible name used in error messages.
    pub(crate) fn name(&self) -> &'static str {
        match self.fd {
            0 => "stdin",
            2 => "stderr",
            _ => "stdout",
        }
    }

    /// The current `errors` handler name (CPython's default is `strict`).
    pub(crate) fn errors(&self) -> String {
        self.errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Records a new `errors` handler from `reconfigure(errors=...)`.
    pub(crate) fn set_errors(&self, errors: String) {
        *self
            .errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = errors;
    }
}

/// Callable member of a loaded extension module.
///
/// `module` is the shim's process-wide module handle and `method` its cache
/// index; both are opaque outside `crate::capi`. `name` is the Python-visible
/// attribute, used for `repr` and error messages.
pub(crate) struct ExtFunctionState {
    pub(crate) module: u64,
    pub(crate) method: u32,
    pub(crate) name: String,
    /// Writable `__name__`/`__qualname__`/`__module__`/`__doc__` slots.
    pub(crate) metadata: Mutex<ExtFunctionMetadata>,
}

/// Python-visible function metadata overrides.
///
/// Extension modules such as NumPy rewrite `__module__`/`__qualname__` on the
/// functions they re-export. The function value itself owns no CPython handle
/// (it is a `(module, method)` pair), so the overrides live in this shim slot
/// and every subsequent read observes them.
#[derive(Default)]
pub(crate) struct ExtFunctionMetadata {
    pub(crate) name: Option<String>,
    pub(crate) qualname: Option<String>,
    pub(crate) module: Option<String>,
    /// `Some(None)` means the attribute was explicitly set to `None`.
    pub(crate) doc: Option<Option<String>>,
}

/// Payload of a string accumulator ([`KIND_STR_BUILDER`]).
pub(crate) enum StrBuilderState {
    /// Text accumulated so far; `append` extends it in place, so the loop
    /// stays linear instead of copying the whole prefix per iteration.
    Building(String),
    /// A non-string right operand forced the generic `+` path. The result of
    /// that concatenation is stored here (and traced) until the next append
    /// or [`str_builder_finish`]; a later string append still works, because
    /// the generic path materialises the accumulated value first.
    Materialized(i64),
}

const INLINE_STR_CAP: usize = 28;
const HEAP_STR_TAG: u8 = u8::MAX;

/// Inline bytes or an owned buffer for a string payload.
///
/// The inline variant only initialises its written prefix; the remaining
/// bytes stay uninitialised (`MaybeUninit`), so constructing an inline string
/// copies exactly its length instead of zeroing the full inline storage.
#[repr(C)]
union StrStorage {
    inline: std::mem::MaybeUninit<[u8; INLINE_STR_CAP]>,
    heap: std::mem::ManuallyDrop<String>,
}

/// Stored payload of a Python `str`.
///
/// Hydro keeps exactly one `char` per code point (lone surrogates are mirrored
/// into the Private Use Area, see the representation note below), so a char
/// index is a char-index lookup. ASCII strings — the overwhelmingly common
/// case — have `byte index == char index`, so `len`, `s[i]`, slicing step 1
/// and iteration are constant time without any extra table. Strings up to
/// [`INLINE_STR_CAP`] UTF-8 bytes live inline in this payload, avoiding a
/// separate heap buffer; longer strings keep an owned `String`. Non-ASCII
/// strings cache their character count eagerly and build a char→byte offset
/// table on the first random access, so repeated indexing and slicing are
/// amortised O(1) instead of rescanning the text per access.
#[repr(C)]
pub(crate) struct StrData {
    storage: StrStorage,
    char_len: usize,
    /// Lazily built char→byte offsets (null until the first random access).
    /// A thin pointer plus `offsets_len` keeps the payload in the 64-byte
    /// size class; the slice length comes from the actual table.
    offsets: AtomicPtr<u32>,
    offsets_len: AtomicU64,
    ascii: bool,
    /// Inline byte length (`0..=INLINE_STR_CAP`), or [`HEAP_STR_TAG`] for the
    /// owned `String` variant.
    len_tag: u8,
}

/// Fast-view fields installed into a fresh string object's header.
pub(crate) struct StrFastFields {
    pub(crate) ptr: *mut u8,
    pub(crate) len: usize,
    pub(crate) aux: usize,
    pub(crate) flags: u8,
}

const _: () = assert!(std::mem::size_of::<StrData>() <= 64);

/// Initialises a `StrData` payload block in place from a single byte slice.
///
/// # Safety
///
/// `dst` must be uninitialised, aligned storage for a `StrData` of at least
/// `size_of::<StrData>()` bytes; `bytes.len()` must be at most
/// [`INLINE_STR_CAP`]. Only the written prefix of the inline storage is ever
/// read, and the caller must eventually drop the payload through
/// [`drop_payload`](crate::value::drop_payload).
#[inline(always)]
pub(crate) unsafe fn str_init_inline(
    dst: *mut u8,
    bytes: &[u8],
    ascii: bool,
    char_len: usize,
) -> StrFastFields {
    debug_assert!(bytes.len() <= INLINE_STR_CAP);
    let data = dst as *mut StrData;
    // SAFETY: `dst` is an uninitialised payload block; every field is written
    // exactly once and the union's inline bytes start at the payload base.
    unsafe {
        let inline = ptr::addr_of_mut!((*data).storage) as *mut u8;
        ptr::copy_nonoverlapping(bytes.as_ptr(), inline, bytes.len());
        init_str_meta(
            data,
            inline,
            bytes.len(),
            ascii,
            char_len,
            bytes.len() as u8,
        )
    }
}

/// Initialises a `StrData` payload block in place from two byte slices.
///
/// # Safety
///
/// As [`str_init_inline`], with `first.len() + second.len() <=
/// INLINE_STR_CAP`.
#[inline(always)]
pub(crate) unsafe fn str_init_inline_parts(
    dst: *mut u8,
    first: &[u8],
    second: &[u8],
    ascii: bool,
    char_len: usize,
) -> StrFastFields {
    let total = first.len() + second.len();
    debug_assert!(total <= INLINE_STR_CAP);
    let data = dst as *mut StrData;
    // SAFETY: as `str_init_inline`; both slices are copied into the inline
    // prefix without initialising the tail.
    unsafe {
        let inline = ptr::addr_of_mut!((*data).storage) as *mut u8;
        ptr::copy_nonoverlapping(first.as_ptr(), inline, first.len());
        ptr::copy_nonoverlapping(second.as_ptr(), inline.add(first.len()), second.len());
        init_str_meta(data, inline, total, ascii, char_len, total as u8)
    }
}

/// Initialises a `StrData` payload block in place with an owned `String`.
///
/// # Safety
///
/// `dst` must be uninitialised, aligned storage for a `StrData`. The caller
/// must eventually drop the payload through
/// [`drop_payload`](crate::value::drop_payload).
#[inline(always)]
pub(crate) unsafe fn str_init_heap(
    dst: *mut u8,
    text: String,
    ascii: bool,
    char_len: usize,
) -> StrFastFields {
    let fast_ptr = text.as_ptr() as *mut u8;
    let fast_len = text.len();
    let data = dst as *mut StrData;
    // SAFETY: `dst` is uninitialised storage; the `String` field is moved
    // directly into the heap variant and every remaining field is written.
    unsafe {
        ptr::write(
            ptr::addr_of_mut!((*data).storage.heap),
            std::mem::ManuallyDrop::new(text),
        );
        init_str_meta(data, fast_ptr, fast_len, ascii, char_len, HEAP_STR_TAG)
    }
}

/// Writes the metadata fields of an in-place `StrData` initialisation.
///
/// # Safety
///
/// `data` must point to uninitialised (or partially initialised) storage for
/// a `StrData`; the storage variant and inline prefix must already be written.
#[inline(always)]
unsafe fn init_str_meta(
    data: *mut StrData,
    fast_ptr: *mut u8,
    fast_len: usize,
    ascii: bool,
    char_len: usize,
    len_tag: u8,
) -> StrFastFields {
    // SAFETY: every metadata field is written exactly once into uninitialised
    // storage; no field is read here.
    unsafe {
        ptr::write(ptr::addr_of_mut!((*data).char_len), char_len);
        ptr::write(
            ptr::addr_of_mut!((*data).offsets),
            AtomicPtr::new(ptr::null_mut()),
        );
        ptr::write(ptr::addr_of_mut!((*data).offsets_len), AtomicU64::new(0));
        ptr::write(ptr::addr_of_mut!((*data).ascii), ascii);
        ptr::write(ptr::addr_of_mut!((*data).len_tag), len_tag);
    }
    StrFastFields {
        ptr: fast_ptr,
        len: fast_len,
        aux: char_len,
        flags: u8::from(ascii),
    }
}

impl Drop for StrData {
    fn drop(&mut self) {
        if self.len_tag == HEAP_STR_TAG {
            // SAFETY: only heap-tagged payloads initialise the owned variant.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.storage.heap) };
        }
        let offsets = *self.offsets.get_mut();
        if !offsets.is_null() {
            let len = *self.offsets_len.get_mut() as usize;
            // SAFETY: the pointer came from `Box::into_raw` of a `[u32]` slice
            // whose length was recorded in `offsets_len`.
            unsafe {
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    offsets, len,
                )));
            }
        }
    }
}

fn inline_storage(bytes: &[u8]) -> StrStorage {
    debug_assert!(bytes.len() <= INLINE_STR_CAP);
    let mut inline = std::mem::MaybeUninit::<[u8; INLINE_STR_CAP]>::uninit();
    // SAFETY: `bytes.len() <= INLINE_STR_CAP`; only the copied prefix is ever
    // exposed by `StrData::as_str`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), inline.as_mut_ptr() as *mut u8, bytes.len());
    }
    StrStorage { inline }
}

impl StrData {
    pub(crate) fn new(text: String) -> StrData {
        let ascii = text.is_ascii();
        let char_len = if ascii {
            text.len()
        } else {
            text.chars().count()
        };
        StrData::from_string_meta(text, ascii, char_len)
    }

    fn from_string_meta(text: String, ascii: bool, char_len: usize) -> StrData {
        if text.len() <= INLINE_STR_CAP {
            let len_tag = text.len() as u8;
            let storage = inline_storage(text.as_bytes());
            drop(text);
            StrData {
                storage,
                char_len,
                offsets: AtomicPtr::new(ptr::null_mut()),
                offsets_len: AtomicU64::new(0),
                ascii,
                len_tag,
            }
        } else {
            StrData {
                storage: StrStorage {
                    heap: std::mem::ManuallyDrop::new(text),
                },
                char_len,
                offsets: AtomicPtr::new(ptr::null_mut()),
                offsets_len: AtomicU64::new(0),
                ascii,
                len_tag: HEAP_STR_TAG,
            }
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        if self.len_tag == HEAP_STR_TAG {
            // SAFETY: the tag says the owned `String` variant is active;
            // `ManuallyDrop<String>` has the layout and validity of `String`.
            unsafe {
                let heap = ptr::addr_of!(self.storage.heap) as *const String;
                return (&*heap).as_str();
            }
        }
        let len = self.len_tag as usize;
        // SAFETY: inline bytes `0..len` were copied from validated UTF-8 (or
        // ASCII bytes) and only that prefix is exposed.
        unsafe {
            let inline = &self.storage.inline;
            let ptr = inline.as_ptr() as *const u8;
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len))
        }
    }

    pub(crate) fn char_len(&self) -> usize {
        self.char_len
    }

    pub(crate) fn is_ascii(&self) -> bool {
        self.ascii
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }

    /// Byte offset of every character plus a trailing `text.len()` sentinel.
    ///
    /// `None` only for text whose byte length does not fit `u32`; such a
    /// string falls back to a scanning path instead of caching a truncated
    /// table. Built once per string.
    fn byte_offsets(&self) -> Option<&[u32]> {
        let text = self.as_str();
        if text.len() > u32::MAX as usize {
            return None;
        }
        let existing = self.offsets.load(std::sync::atomic::Ordering::Acquire);
        if !existing.is_null() {
            let len = self.offsets_len.load(std::sync::atomic::Ordering::Relaxed) as usize;
            // SAFETY: `existing` came from `Box::into_raw` of a `[u32]` slice
            // with this exact length and lives until `StrData::drop`.
            return Some(unsafe { std::slice::from_raw_parts(existing, len) });
        }
        let mut offsets = Vec::with_capacity(self.char_len + 1);
        for (offset, _) in text.char_indices() {
            offsets.push(offset as u32);
        }
        offsets.push(text.len() as u32);
        let boxed = offsets.into_boxed_slice();
        let len = boxed.len();
        if len > u32::MAX as usize {
            return None;
        }
        self.offsets_len
            .store(len as u64, std::sync::atomic::Ordering::Relaxed);
        let raw = Box::into_raw(boxed) as *mut u32;
        match self.offsets.compare_exchange(
            ptr::null_mut(),
            raw,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            // SAFETY: the table we built won the race and stays owned by this
            // `StrData`; its boxed slice has length `len`.
            Ok(_) => Some(unsafe { std::slice::from_raw_parts(raw, len) }),
            Err(existing) => {
                // SAFETY: the table we built lost the race; release our copy.
                unsafe {
                    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(raw, len)));
                }
                // SAFETY: `existing` is the winner's boxed slice with the same
                // length, owned by this `StrData` until drop.
                Some(unsafe { std::slice::from_raw_parts(existing, len) })
            }
        }
    }

    /// The character at char index `index`, or `None` past the end.
    pub(crate) fn char_at(&self, index: usize) -> Option<char> {
        if index >= self.char_len {
            return None;
        }
        let text = self.as_str();
        if self.ascii {
            let byte = *text.as_bytes().get(index)?;
            return Some(byte as char);
        }
        let offsets = self.byte_offsets()?;
        let start = *offsets.get(index)? as usize;
        text[start..].chars().next()
    }

    /// Byte range of char slice `start..stop` (step 1), or `None` when the
    /// offset table is unavailable.
    pub(crate) fn char_range(&self, start: usize, stop: usize) -> Option<std::ops::Range<usize>> {
        if self.ascii {
            return Some(start..stop);
        }
        let offsets = self.byte_offsets()?;
        let start = *offsets.get(start)? as usize;
        let stop = *offsets.get(stop)? as usize;
        Some(start..stop)
    }
}

impl From<String> for StrData {
    fn from(text: String) -> StrData {
        StrData::new(text)
    }
}

/// Constructor descriptor for a heap payload.
///
/// The runtime passes one of these to [`crate::heap::allocate`], which writes
/// only the variant's inner value into a separately allocated, size-classed
/// payload block. The enum itself is never stored on the heap; readers use
/// [`ObjDataRef`] and writers [`ObjDataMut`].
#[repr(C)]
#[allow(clippy::large_enum_variant)] // Construction descriptor only; the stored payload is split by size class.
pub(crate) enum ObjData {
    Str(StrData),
    Float(f64),
    /// Native complex number ([`KIND_COMPLEX`]); no Hydro children.
    Complex(ComplexData),
    Exception(ExcData),
    /// Text accumulator for a proved `s += ...` loop ([`KIND_STR_BUILDER`]).
    StrBuilder(StrBuilderState),
    /// PEP 750 template string ([`KIND_TEMPLATE`]).
    Template(crate::core::template::TemplateState),
    /// One template interpolation ([`KIND_INTERPOLATION`]).
    Interpolation(crate::core::template::InterpolationState),
    /// Mutable byte sequence ([`KIND_BYTEARRAY`]).
    ByteArray(Vec<u8>),
    /// Live buffer view ([`KIND_MEMORYVIEW`]).
    MemoryView(MemoryViewState),
    /// Live `dict` view ([`KIND_DICT_VIEW`]).
    DictView(DictViewState),
    /// `super` proxy ([`KIND_SUPER`]).
    Super(SuperState),
    /// User-defined exception instance ([`KIND_EXC_INSTANCE`]).
    ExcInstance(ExcInstanceState),
    /// Built-in descriptor value ([`KIND_DESCRIPTOR`]).
    Descriptor(DescriptorState),
    /// Insertion-ordered list elements.
    List(Vec<i64>),
    /// Insertion-ordered `(key, value)` pairs with a hash index over the
    /// keys; duplicate keys are collapsed by the constructor (last value,
    /// first position).
    Dict(DictData),
    /// Active iterator over `target`.
    Iter(Box<IterState>),
    /// Immutable sequence of tagged elements.
    Tuple(Vec<i64>),
    /// Insertion-ordered unique elements (Python equality, all hashable).
    Set(SetData),
    /// Lazy integer range whose bounds all fit `i64`; holds no Hydro values.
    Range {
        start: i64,
        stop: i64,
        step: i64,
    },
    /// Lazy integer range with arbitrary-precision bounds; holds no Hydro
    /// values. Constructed only from `BigInt` arguments (the ABI entry point
    /// still receives tagged values, so no signature changes).
    BigRange(Box<BigRangeData>),
    /// Callable function value; wrapper closures trace their captured values.
    Function(FunctionObj),
    /// Binary/reentrant thread lock; holds no Hydro values.
    Lock(LockState),
    /// `threading.Thread`; traces target and arguments.
    Thread(ThreadState),
    /// `threading.Event`; holds no Hydro values.
    Event(EventState),
    /// `queue.Queue`; traces every queued item.
    Queue(QueueState),
    /// `multiprocessing.Process`; traces target and arguments.
    Process(ProcessState),
    /// `multiprocessing.Queue`; items are pickled bytes, no Hydro children.
    MpQueue(MpQueueState),
    /// `multiprocessing.Pool`; traces the per-worker queues.
    Pool(PoolState),
    /// File from `io.open` (text or binary); holds no Hydro values.
    File(FileState),
    /// Parsed `csv.reader`/`csv.DictReader`; holds no Hydro values.
    CsvReader(CsvReaderState),
    /// `csv.writer`/`csv.DictWriter`; traces its target file.
    CsvWriter(CsvWriterState),
    /// Immutable byte string; holds no Hydro values.
    Bytes(Vec<u8>),
    /// `random.Random` generator; holds no Hydro values.
    /// Boxed so the mt19937 state (2.5 KB) does not inflate every `ObjData`
    /// that is moved through allocation.
    Random(Box<RandomState>),
    /// `pathlib.Path`; a plain path string, so no Hydro children.
    Path(PathState),
    /// `argparse.ArgumentParser`; traces its option definitions.
    ArgParser(crate::modules::argparse::ArgParserState),
    /// `argparse.Namespace`; traces every attribute value.
    Namespace(NamespaceState),
    /// `collections.defaultdict`; traces the factory and every pair.
    DefaultDict(crate::modules::collections::DefaultDictState),
    /// `collections.deque`; traces its live items.
    Deque(crate::modules::collections::DequeState),
    /// `functools._lru_cache_wrapper`; traces its cache and linked nodes.
    LruCache(crate::modules::functools::LruCacheState),
    /// `io.BytesIO`/`io.StringIO` native buffer state; no Hydro children.
    MemIo(crate::modules::io::MemIoState),
    /// Compiled `re.Pattern`; no Hydro children.
    Pattern(crate::modules::re::PatternState),
    /// `re.Match`; no Hydro children.
    Match(crate::modules::re::MatchState),
    /// Blocking TCP socket; no Hydro children. Dropping it closes the socket.
    Socket(crate::modules::socket::SocketState),
    /// Class object; traces its base class and every method value.
    Class(ClassState),
    /// Class instance; traces its class and every attribute value.
    Instance(InstanceState),
    /// Stackful generator/coroutine. Traces its arguments and result; the
    /// suspended stack is registered as a separate conservative root.
    Fiber(Box<crate::fiber::FiberState>),
    /// Callable member of a loaded extension module; holds no Hydro values.
    ExtFunction(ExtFunctionState),
    /// Opaque pointer capsule from an extension module. The pointer belongs
    /// to the extension; Hydro never dereferences or frees it, and the
    /// destructor is not stored here, matching the documented slice
    /// limitation (see [`crate::capi`]).
    Capsule {
        ptr: usize,
        name: Option<String>,
    },
    /// Opaque extension object/type handle. Owns one CPython reference.
    ExtObject(ExtObjectData),
    /// Module value (`<module 'name'>`); holds no Hydro values.
    Module(ModuleState),
    /// Native text stream over fd 1/2; holds no Hydro values.
    StdStream(StdStreamState),
    /// Arbitrary-precision Python `int` (immutable, no Hydro children).
    BigInt(BigInt),
    /// Mutable closure cell. Internal to generated code; holds one traced
    /// value that reads and writes go through.
    Cell(i64),
    /// Reified call frame ([`KIND_FRAME`]); shares the activation record.
    Frame(FrameState),
    /// Frame code object ([`KIND_CODE`]); immutable native metadata.
    Code(CodeState),
    /// POSIX semaphore/lock ([`KIND_SEMLOCK`]); no Hydro children.
    SemLock(crate::modules::multiprocessing::semlock::SemLockState),
}

/// Payload of a `range` object ([`KIND_RANGE`]).
///
/// The constructor descriptor keeps the fields inline ([`ObjData::Range`]);
/// this is the concrete type written into the sized payload block. The `i64`
/// fields are the fast path used by every ordinary range; `exact` is set only
/// for a range whose bounds exceed the `i64` domain, in which case the inline
/// fields are placeholders and every reader must go through
/// [`RangeData::bounds`].
pub(crate) struct RangeData {
    start: i64,
    stop: i64,
    step: i64,
    exact: Option<Box<BigRangeData>>,
}

/// Arbitrary-precision bounds of a range ([`ObjData::BigRange`]).
///
/// The step is never zero: [`crate::builtins::range_new`] validates it before
/// allocating.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BigRangeData {
    pub(crate) start: BigInt,
    pub(crate) stop: BigInt,
    pub(crate) step: BigInt,
}

impl RangeData {
    /// The exact bounds of this range.
    fn bounds(&self) -> RangeBounds {
        match &self.exact {
            None => RangeBounds::Small {
                start: self.start,
                stop: self.stop,
                step: self.step,
            },
            Some(exact) => RangeBounds::Big {
                start: exact.start.clone(),
                stop: exact.stop.clone(),
                step: exact.step.clone(),
            },
        }
    }
}

/// Exact bounds of a Python `range`, either the inline `i64` fast path or the
/// arbitrary-precision form.
///
/// CPython stores `start`/`stop`/`step` as `PyLong`s; the length, indexing,
/// slicing, membership and iteration rules are arbitrary-precision integer
/// arithmetic. The small variant keeps the common case allocation-free.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RangeBounds {
    Small {
        start: i64,
        stop: i64,
        step: i64,
    },
    Big {
        start: BigInt,
        stop: BigInt,
        step: BigInt,
    },
}

impl RangeBounds {
    /// Normalizes arbitrary-precision bounds to the `i64` fast path when they
    /// fit.
    pub(crate) fn new(start: BigInt, stop: BigInt, step: BigInt) -> RangeBounds {
        match (
            i64::try_from(&start),
            i64::try_from(&stop),
            i64::try_from(&step),
        ) {
            (Ok(start), Ok(stop), Ok(step)) => RangeBounds::Small { start, stop, step },
            _ => RangeBounds::Big { start, stop, step },
        }
    }

    /// The inline bounds when this range uses the `i64` fast path.
    pub(crate) fn small(&self) -> Option<(i64, i64, i64)> {
        match self {
            RangeBounds::Small { start, stop, step } => Some((*start, *stop, *step)),
            RangeBounds::Big { .. } => None,
        }
    }

    /// Exact number of members.
    ///
    /// This is CPython's `compute_range_length`: a zero step is treated as an
    /// empty range (the constructor never stores one), a positive step counts
    /// from `start` up to `stop`, a negative step from `start` down to `stop`.
    pub(crate) fn length(&self) -> BigInt {
        match self {
            RangeBounds::Small { start, stop, step } => {
                BigInt::from(range_length_u128(*start, *stop, *step))
            }
            RangeBounds::Big { start, stop, step } => {
                let order = step.sign();
                if order == Sign::NoSign {
                    return BigInt::from(0);
                }
                let (lo, hi) = if order == Sign::Plus {
                    (start, stop)
                } else {
                    (stop, start)
                };
                if lo >= hi {
                    return BigInt::from(0);
                }
                let stride = if order == Sign::Plus {
                    step.clone()
                } else {
                    -step
                };
                (hi - lo - BigInt::from(1)) / stride + BigInt::from(1)
            }
        }
    }

    /// Whether the range has no members (`bool(range)` is its negation).
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            RangeBounds::Small { start, stop, step } => {
                range_length_u128(*start, *stop, *step) == 0
            }
            RangeBounds::Big { .. } => self.length().sign() == Sign::NoSign,
        }
    }

    /// `<start>` as an exact integer.
    pub(crate) fn start(&self) -> BigInt {
        match self {
            RangeBounds::Small { start, .. } => BigInt::from(*start),
            RangeBounds::Big { start, .. } => start.clone(),
        }
    }

    /// `<stop>` as an exact integer.
    pub(crate) fn stop(&self) -> BigInt {
        match self {
            RangeBounds::Small { stop, .. } => BigInt::from(*stop),
            RangeBounds::Big { stop, .. } => stop.clone(),
        }
    }

    /// `<step>` as an exact integer.
    pub(crate) fn step(&self) -> BigInt {
        match self {
            RangeBounds::Small { step, .. } => BigInt::from(*step),
            RangeBounds::Big { step, .. } => step.clone(),
        }
    }

    /// Whether the step is negative (`range` walks downwards).
    pub(crate) fn step_is_negative(&self) -> bool {
        match self {
            RangeBounds::Small { step, .. } => *step < 0,
            RangeBounds::Big { step, .. } => step.sign() == Sign::Minus,
        }
    }

    /// Member at `position` (`start + position * step`), exact.
    ///
    /// Callers validate `0 <= position < length` first, so no bound check is
    /// repeated here; the `small` path falls back to `BigInt` arithmetic when
    /// the product leaves `i64` even though the bounds did not.
    pub(crate) fn item(&self, position: &BigInt) -> BigInt {
        match self {
            RangeBounds::Small { start, step, .. } => {
                if let Ok(position) = i64::try_from(position) {
                    if let Some(product) = position.checked_mul(*step) {
                        if let Some(item) = start.checked_add(product) {
                            return BigInt::from(item);
                        }
                    }
                }
                BigInt::from(*start) + position * BigInt::from(*step)
            }
            RangeBounds::Big { start, step, .. } => start + position * step,
        }
    }

    /// `needle in range` for an exact integer (`range_contains_long`).
    pub(crate) fn contains(&self, needle: &BigInt) -> bool {
        let start = self.start();
        let stop = self.stop();
        let step = self.step();
        let in_bounds = if self.step_is_negative() {
            needle >= &stop && needle <= &start
        } else {
            needle >= &start && needle < &stop
        };
        in_bounds && (needle - &start) % &step == BigInt::from(0)
    }

    /// The 0-based position of an exact-integer member, computed after
    /// [`Self::contains`] accepted it (`(needle - start) // step`).
    pub(crate) fn position_of(&self, needle: &BigInt) -> BigInt {
        (needle - self.start()) / self.step()
    }

    /// `repr(range)`; the step is omitted when it is `1` (CPython keeps the
    /// exact step object, so `range(0, 5, 1.0)` is impossible).
    pub(crate) fn repr(&self) -> String {
        match self.small() {
            Some((start, stop, step)) => range_repr(start, stop, step),
            None => {
                let (start, stop, step) = (self.start(), self.stop(), self.step());
                if step == BigInt::from(1) {
                    format!("range({start}, {stop})")
                } else {
                    format!("range({start}, {stop}, {step})")
                }
            }
        }
    }
}

/// Payload of a capsule object ([`KIND_CAPSULE`]).
pub(crate) struct CapsuleData {
    pub(crate) ptr: usize,
    pub(crate) name: Option<String>,
}

/// Payload of an opaque extension handle ([`KIND_EXT_OBJECT`]).
///
/// The payload owns exactly one reference to the extension handle. Dropping it
/// (when the Hydro collector reclaims the heap object) releases that reference,
/// so the extension's finaliser runs at the same point CPython would run it.
pub(crate) struct ExtObjectData {
    /// Extension-owned handle (`PyObject *`).
    pub(crate) object: *mut crate::capi::ShimObject,
    /// Python-visible type name, used by diagnostics and `type()`.
    pub(crate) type_name: String,
}

impl Drop for ExtObjectData {
    fn drop(&mut self) {
        crate::capi::dec_ref(self.object);
    }
}

/// Payload of a reified frame ([`KIND_FRAME`]).
///
/// The introspection record is shared (`Arc`) with the activation that owns it
/// and with every other frame object materialised for the same activation, so
/// `f_back` chains stay valid after a frame returns while its locals finish as
/// a snapshot. The record owns no Hydro values directly: `f_locals` reads the
/// activation's precise GC slots, and an ended activation stores a rooted dict
/// snapshot. `FrameState` therefore has no GC edges.
pub(crate) struct FrameState {
    pub(crate) data: std::sync::Arc<crate::exc::FrameData>,
}

/// Payload of a code object ([`KIND_CODE`]).
///
/// Materialised on demand for `function.__code__` from the function's attached
/// signature, and for `frame.f_code` from the activation record. Immutable
/// native metadata: it holds only native strings, so it has no Hydro children.
/// The generator `__name__`/`__qualname__` setters derive an updated copy and
/// attach it to the fiber, which is why the payload is cloneable.
#[derive(Clone)]
pub(crate) struct CodeState {
    pub(crate) name: String,
    pub(crate) qualname: String,
    pub(crate) filename: String,
    pub(crate) first_line: u32,
    /// CPython `co_argcount`: positional-or-keyword parameters plus the
    /// positional-only ones, excluding `*args`/`**kwargs`.
    pub(crate) argcount: usize,
    /// CPython `co_posonlyargcount`: the leading positional-only parameters
    /// (the `def f(x, /)` form), also counted in [`Self::argcount`].
    pub(crate) posonlyargcount: usize,
    /// CPython `co_kwonlyargcount`: parameters after `*args` (or a bare `*`)
    /// that can only be passed by keyword, excluding `**kwargs`.
    pub(crate) kwonlyargcount: usize,
    /// CPython `co_flags` bits (optimized/newlocals/varargs/varkw/generator/
    /// coroutine), encoded by codegen for frames and derived from the
    /// signature and function flags for `function.__code__`.
    pub(crate) flags: u32,
    pub(crate) nlocals: usize,
    pub(crate) varnames: Vec<String>,
    /// Source text retained for runtime-compiled module code objects so
    /// `marshal` can round-trip `.pyc` files.
    pub(crate) source: Option<String>,
}

/// Borrowed payload of a heap object, selected by [`HydroObj::kind`].
///
/// The variant shapes mirror [`ObjData`] so payload readers can pattern-match
/// with the same arm names they used when the payload was stored inline. The
/// references are valid for the lifetime of the borrow of the header; the
/// collector never frees a reachable object.
#[allow(clippy::borrowed_box)] // View mirrors the concrete boxed payload allocated by kind.
pub(crate) enum ObjDataRef<'a> {
    Str(&'a StrData),
    Float(f64),
    Complex(&'a ComplexData),
    Exception(&'a ExcData),
    StrBuilder(&'a StrBuilderState),
    Template(&'a crate::core::template::TemplateState),
    Interpolation(&'a crate::core::template::InterpolationState),
    ByteArray(&'a Vec<u8>),
    MemoryView(&'a MemoryViewState),
    DictView(&'a DictViewState),
    Super(&'a SuperState),
    ExcInstance(&'a ExcInstanceState),
    Descriptor(&'a DescriptorState),
    List(&'a Vec<i64>),
    Dict(&'a DictData),
    Iter(&'a Box<IterState>),
    Tuple(&'a Vec<i64>),
    Set(&'a SetData),
    /// Borrowed range payload; [`RangeData`] exposes the exact bounds through
    /// the module accessors instead of inline `i64` fields so a big range
    /// cannot be read as its placeholder bounds.
    Range {
        data: &'a RangeData,
    },
    Function(&'a FunctionObj),
    Lock(&'a LockState),
    Thread(&'a ThreadState),
    Event(&'a EventState),
    Queue(&'a QueueState),
    Process(&'a ProcessState),
    MpQueue(&'a MpQueueState),
    Pool(&'a PoolState),
    File(&'a FileState),
    CsvReader(&'a CsvReaderState),
    CsvWriter(&'a CsvWriterState),
    Bytes(&'a Vec<u8>),
    Random(&'a RandomState),
    Path(&'a PathState),
    ArgParser(&'a crate::modules::argparse::ArgParserState),
    Namespace(&'a NamespaceState),
    DefaultDict(&'a crate::modules::collections::DefaultDictState),
    Deque(&'a crate::modules::collections::DequeState),
    LruCache(&'a crate::modules::functools::LruCacheState),
    MemIo(&'a crate::modules::io::MemIoState),
    Pattern(&'a crate::modules::re::PatternState),
    Match(&'a crate::modules::re::MatchState),
    Socket(&'a crate::modules::socket::SocketState),
    Class(&'a ClassState),
    Instance(&'a InstanceState),
    Fiber(&'a Box<crate::fiber::FiberState>),
    ExtFunction(&'a ExtFunctionState),
    Capsule {
        ptr: usize,
        name: Option<&'a String>,
    },
    ExtObject(&'a ExtObjectData),
    Module(&'a ModuleState),
    StdStream(&'a StdStreamState),
    BigInt(&'a BigInt),
    Cell(i64),
    Frame(&'a FrameState),
    Code(&'a CodeState),
    SemLock(&'a crate::modules::multiprocessing::semlock::SemLockState),
}

/// Exclusive payload view of a heap object, selected by [`HydroObj::kind`].
///
/// Every variant is an exclusive reference to the concrete payload type, so a
/// mutation site cannot accidentally write a differently sized value.
#[allow(dead_code)] // Complete typed view; most variants are used by mutation sites.
pub(crate) enum ObjDataMut<'a> {
    Str(&'a mut StrData),
    Float(&'a mut f64),
    Complex(&'a mut ComplexData),
    Exception(&'a mut ExcData),
    StrBuilder(&'a mut StrBuilderState),
    Template(&'a mut crate::core::template::TemplateState),
    Interpolation(&'a mut crate::core::template::InterpolationState),
    ByteArray(&'a mut Vec<u8>),
    MemoryView(&'a mut MemoryViewState),
    DictView(&'a mut DictViewState),
    Super(&'a mut SuperState),
    ExcInstance(&'a mut ExcInstanceState),
    Descriptor(&'a mut DescriptorState),
    List(&'a mut Vec<i64>),
    Dict(&'a mut DictData),
    Iter(&'a mut Box<IterState>),
    Tuple(&'a mut Vec<i64>),
    Set(&'a mut SetData),
    Range(&'a mut RangeData),
    Function(&'a mut FunctionObj),
    Lock(&'a mut LockState),
    Thread(&'a mut ThreadState),
    Event(&'a mut EventState),
    Queue(&'a mut QueueState),
    Process(&'a mut ProcessState),
    MpQueue(&'a mut MpQueueState),
    Pool(&'a mut PoolState),
    File(&'a mut FileState),
    CsvReader(&'a mut CsvReaderState),
    CsvWriter(&'a mut CsvWriterState),
    Bytes(&'a mut Vec<u8>),
    Random(&'a mut RandomState),
    Path(&'a mut PathState),
    ArgParser(&'a mut crate::modules::argparse::ArgParserState),
    Namespace(&'a mut NamespaceState),
    DefaultDict(&'a mut crate::modules::collections::DefaultDictState),
    Deque(&'a mut crate::modules::collections::DequeState),
    LruCache(&'a mut crate::modules::functools::LruCacheState),
    MemIo(&'a mut crate::modules::io::MemIoState),
    Pattern(&'a mut crate::modules::re::PatternState),
    Match(&'a mut crate::modules::re::MatchState),
    Socket(&'a mut crate::modules::socket::SocketState),
    Class(&'a mut ClassState),
    Instance(&'a mut InstanceState),
    Fiber(&'a mut Box<crate::fiber::FiberState>),
    ExtFunction(&'a mut ExtFunctionState),
    Capsule(&'a mut CapsuleData),
    ExtObject(&'a mut ExtObjectData),
    Module(&'a mut ModuleState),
    StdStream(&'a mut StdStreamState),
    BigInt(&'a mut BigInt),
    Cell(&'a mut i64),
    Frame(&'a mut FrameState),
    Code(&'a mut CodeState),
    SemLock(&'a mut crate::modules::multiprocessing::semlock::SemLockState),
}

impl HydroObj {
    /// Refreshes the codegen fast-view fields for a freshly allocated payload.
    ///
    /// Only lists and plain strings advertise a fast view; every other kind
    /// leaves the fields zeroed so generated guards fall back to the runtime.
    pub(crate) fn refresh_fast_fields(&mut self) {
        match self.kind {
            KIND_STR => {
                // SAFETY: the allocator wrote a `StrData` payload for this kind.
                let text = unsafe { &*(self.data as *const StrData) };
                let text_str = text.as_str();
                self.fast_ptr = text_str.as_ptr() as *mut u8;
                self.fast_len = text_str.len();
                self.fast_aux = text.char_len;
                self.fast_flags = u8::from(text.ascii);
            }
            KIND_LIST => {
                // SAFETY: the allocator wrote a `Vec<i64>` payload for this kind.
                let items = unsafe { &*(self.data as *const Vec<i64>) };
                self.fast_ptr = items.as_ptr() as *mut u8;
                self.fast_len = items.len();
                self.fast_aux = items.capacity();
                self.fast_flags = 0;
            }
            _ => {
                self.fast_ptr = ptr::null_mut();
                self.fast_len = 0;
                self.fast_aux = 0;
                self.fast_flags = 0;
            }
        }
    }

    /// Borrows the payload as its concrete type.
    ///
    /// # Panics
    ///
    /// Panics on an unknown `kind`; every value produced by the runtime
    /// allocator has a kind covered by the payload table.
    pub(crate) fn data_ref(&self) -> ObjDataRef<'_> {
        debug_assert!(!self.data.is_null(), "heap object without a payload");
        // SAFETY: the allocator writes exactly the payload type selected by
        // `kind` into `data`; the borrow is tied to the header, which the
        // collector keeps alive while the object is reachable.
        unsafe {
            let payload = self.data;
            match self.kind {
                KIND_STR => ObjDataRef::Str(&*(payload as *const StrData)),
                KIND_FLOAT => ObjDataRef::Float(*(payload as *const f64)),
                KIND_EXCEPTION => ObjDataRef::Exception(&*(payload as *const ExcData)),
                KIND_STR_BUILDER => ObjDataRef::StrBuilder(&*(payload as *const StrBuilderState)),
                KIND_TEMPLATE => {
                    ObjDataRef::Template(&*(payload as *const crate::core::template::TemplateState))
                }
                KIND_INTERPOLATION => ObjDataRef::Interpolation(
                    &*(payload as *const crate::core::template::InterpolationState),
                ),
                KIND_BYTEARRAY => ObjDataRef::ByteArray(&*(payload as *const Vec<u8>)),
                KIND_MEMORYVIEW => ObjDataRef::MemoryView(&*(payload as *const MemoryViewState)),
                KIND_DICT_VIEW => ObjDataRef::DictView(&*(payload as *const DictViewState)),
                KIND_SUPER => ObjDataRef::Super(&*(payload as *const SuperState)),
                KIND_EXC_INSTANCE => {
                    ObjDataRef::ExcInstance(&*(payload as *const ExcInstanceState))
                }
                KIND_DESCRIPTOR => ObjDataRef::Descriptor(&*(payload as *const DescriptorState)),
                KIND_LIST => ObjDataRef::List(&*(payload as *const Vec<i64>)),
                KIND_DICT => ObjDataRef::Dict(&*(payload as *const DictData)),
                KIND_ITER => ObjDataRef::Iter(&*(payload as *const Box<IterState>)),
                KIND_TUPLE => ObjDataRef::Tuple(&*(payload as *const Vec<i64>)),
                KIND_SET => ObjDataRef::Set(&*(payload as *const SetData)),
                KIND_RANGE => ObjDataRef::Range {
                    data: &*(payload as *const RangeData),
                },
                KIND_FUNCTION => ObjDataRef::Function(&*(payload as *const FunctionObj)),
                KIND_LOCK => ObjDataRef::Lock(&*(payload as *const LockState)),
                KIND_THREAD => ObjDataRef::Thread(&*(payload as *const ThreadState)),
                KIND_EVENT => ObjDataRef::Event(&*(payload as *const EventState)),
                KIND_QUEUE => ObjDataRef::Queue(&*(payload as *const QueueState)),
                KIND_PROCESS => ObjDataRef::Process(&*(payload as *const ProcessState)),
                KIND_MPQUEUE => ObjDataRef::MpQueue(&*(payload as *const MpQueueState)),
                KIND_POOL => ObjDataRef::Pool(&*(payload as *const PoolState)),
                KIND_FILE => ObjDataRef::File(&*(payload as *const FileState)),
                KIND_CSVREADER => ObjDataRef::CsvReader(&*(payload as *const CsvReaderState)),
                KIND_CSVWRITER => ObjDataRef::CsvWriter(&*(payload as *const CsvWriterState)),
                KIND_BYTES => ObjDataRef::Bytes(&*(payload as *const Vec<u8>)),
                KIND_RANDOM => ObjDataRef::Random(&*(payload as *const RandomState)),
                KIND_PATH => ObjDataRef::Path(&*(payload as *const PathState)),
                KIND_ARG_PARSER => ObjDataRef::ArgParser(
                    &*(payload as *const crate::modules::argparse::ArgParserState),
                ),
                KIND_NAMESPACE => ObjDataRef::Namespace(&*(payload as *const NamespaceState)),
                KIND_DEFAULTDICT => ObjDataRef::DefaultDict(
                    &*(payload as *const crate::modules::collections::DefaultDictState),
                ),
                KIND_DEQUE => {
                    ObjDataRef::Deque(&*(payload as *const crate::modules::collections::DequeState))
                }
                KIND_LRU_CACHE => ObjDataRef::LruCache(
                    &*(payload as *const crate::modules::functools::LruCacheState),
                ),
                KIND_MEMIO => {
                    ObjDataRef::MemIo(&*(payload as *const crate::modules::io::MemIoState))
                }
                KIND_COMPLEX => ObjDataRef::Complex(&*(payload as *const ComplexData)),
                KIND_PATTERN => {
                    ObjDataRef::Pattern(&*(payload as *const crate::modules::re::PatternState))
                }
                KIND_MATCH => {
                    ObjDataRef::Match(&*(payload as *const crate::modules::re::MatchState))
                }
                KIND_SOCKET => {
                    ObjDataRef::Socket(&*(payload as *const crate::modules::socket::SocketState))
                }
                KIND_CLASS => ObjDataRef::Class(&*(payload as *const ClassState)),
                KIND_INSTANCE => ObjDataRef::Instance(&*(payload as *const InstanceState)),
                KIND_FIBER => {
                    ObjDataRef::Fiber(&*(payload as *const Box<crate::fiber::FiberState>))
                }
                KIND_EXT_FUNCTION => {
                    ObjDataRef::ExtFunction(&*(payload as *const ExtFunctionState))
                }
                KIND_CAPSULE => {
                    let capsule = &*(payload as *const CapsuleData);
                    ObjDataRef::Capsule {
                        ptr: capsule.ptr,
                        name: capsule.name.as_ref(),
                    }
                }
                KIND_EXT_OBJECT => ObjDataRef::ExtObject(&*(payload as *const ExtObjectData)),
                KIND_MODULE => ObjDataRef::Module(&*(payload as *const ModuleState)),
                KIND_STD_STREAM => ObjDataRef::StdStream(&*(payload as *const StdStreamState)),
                KIND_BIGINT => ObjDataRef::BigInt(&*(payload as *const BigInt)),
                KIND_CELL => ObjDataRef::Cell(*(payload as *const i64)),
                KIND_FRAME => ObjDataRef::Frame(&*(payload as *const FrameState)),
                KIND_CODE => ObjDataRef::Code(&*(payload as *const CodeState)),
                KIND_SEMLOCK => ObjDataRef::SemLock(
                    &*(payload as *const crate::modules::multiprocessing::semlock::SemLockState),
                ),
                other => panic!("unknown object kind {other}"),
            }
        }
    }

    /// Exclusively borrows the payload as its concrete type.
    ///
    /// # Panics
    ///
    /// Panics on an unknown `kind`, like [`HydroObj::data_ref`].
    pub(crate) fn data_mut(&mut self) -> ObjDataMut<'_> {
        debug_assert!(!self.data.is_null(), "heap object without a payload");
        // SAFETY: as `data_ref`; callers only mutate reachable objects from
        // the runtime thread (containers enter through a graph lock).
        unsafe {
            let payload = self.data;
            match self.kind {
                KIND_STR => ObjDataMut::Str(&mut *(payload as *mut StrData)),
                KIND_FLOAT => ObjDataMut::Float(&mut *(payload as *mut f64)),
                KIND_EXCEPTION => ObjDataMut::Exception(&mut *(payload as *mut ExcData)),
                KIND_STR_BUILDER => ObjDataMut::StrBuilder(&mut *(payload as *mut StrBuilderState)),
                KIND_TEMPLATE => ObjDataMut::Template(
                    &mut *(payload as *mut crate::core::template::TemplateState),
                ),
                KIND_INTERPOLATION => ObjDataMut::Interpolation(
                    &mut *(payload as *mut crate::core::template::InterpolationState),
                ),
                KIND_BYTEARRAY => ObjDataMut::ByteArray(&mut *(payload as *mut Vec<u8>)),
                KIND_MEMORYVIEW => ObjDataMut::MemoryView(&mut *(payload as *mut MemoryViewState)),
                KIND_DICT_VIEW => ObjDataMut::DictView(&mut *(payload as *mut DictViewState)),
                KIND_SUPER => ObjDataMut::Super(&mut *(payload as *mut SuperState)),
                KIND_EXC_INSTANCE => {
                    ObjDataMut::ExcInstance(&mut *(payload as *mut ExcInstanceState))
                }
                KIND_DESCRIPTOR => ObjDataMut::Descriptor(&mut *(payload as *mut DescriptorState)),
                KIND_LIST => ObjDataMut::List(&mut *(payload as *mut Vec<i64>)),
                KIND_DICT => ObjDataMut::Dict(&mut *(payload as *mut DictData)),
                KIND_ITER => ObjDataMut::Iter(&mut *(payload as *mut Box<IterState>)),
                KIND_TUPLE => ObjDataMut::Tuple(&mut *(payload as *mut Vec<i64>)),
                KIND_SET => ObjDataMut::Set(&mut *(payload as *mut SetData)),
                KIND_RANGE => ObjDataMut::Range(&mut *(payload as *mut RangeData)),
                KIND_FUNCTION => ObjDataMut::Function(&mut *(payload as *mut FunctionObj)),
                KIND_LOCK => ObjDataMut::Lock(&mut *(payload as *mut LockState)),
                KIND_THREAD => ObjDataMut::Thread(&mut *(payload as *mut ThreadState)),
                KIND_EVENT => ObjDataMut::Event(&mut *(payload as *mut EventState)),
                KIND_QUEUE => ObjDataMut::Queue(&mut *(payload as *mut QueueState)),
                KIND_PROCESS => ObjDataMut::Process(&mut *(payload as *mut ProcessState)),
                KIND_MPQUEUE => ObjDataMut::MpQueue(&mut *(payload as *mut MpQueueState)),
                KIND_POOL => ObjDataMut::Pool(&mut *(payload as *mut PoolState)),
                KIND_FILE => ObjDataMut::File(&mut *(payload as *mut FileState)),
                KIND_CSVREADER => ObjDataMut::CsvReader(&mut *(payload as *mut CsvReaderState)),
                KIND_CSVWRITER => ObjDataMut::CsvWriter(&mut *(payload as *mut CsvWriterState)),
                KIND_BYTES => ObjDataMut::Bytes(&mut *(payload as *mut Vec<u8>)),
                KIND_RANDOM => ObjDataMut::Random(&mut *(payload as *mut RandomState)),
                KIND_PATH => ObjDataMut::Path(&mut *(payload as *mut PathState)),
                KIND_ARG_PARSER => ObjDataMut::ArgParser(
                    &mut *(payload as *mut crate::modules::argparse::ArgParserState),
                ),
                KIND_NAMESPACE => ObjDataMut::Namespace(&mut *(payload as *mut NamespaceState)),
                KIND_DEFAULTDICT => ObjDataMut::DefaultDict(
                    &mut *(payload as *mut crate::modules::collections::DefaultDictState),
                ),
                KIND_DEQUE => ObjDataMut::Deque(
                    &mut *(payload as *mut crate::modules::collections::DequeState),
                ),
                KIND_LRU_CACHE => ObjDataMut::LruCache(
                    &mut *(payload as *mut crate::modules::functools::LruCacheState),
                ),
                KIND_MEMIO => {
                    ObjDataMut::MemIo(&mut *(payload as *mut crate::modules::io::MemIoState))
                }
                KIND_COMPLEX => ObjDataMut::Complex(&mut *(payload as *mut ComplexData)),
                KIND_PATTERN => {
                    ObjDataMut::Pattern(&mut *(payload as *mut crate::modules::re::PatternState))
                }
                KIND_MATCH => {
                    ObjDataMut::Match(&mut *(payload as *mut crate::modules::re::MatchState))
                }
                KIND_SOCKET => {
                    ObjDataMut::Socket(&mut *(payload as *mut crate::modules::socket::SocketState))
                }
                KIND_CLASS => ObjDataMut::Class(&mut *(payload as *mut ClassState)),
                KIND_INSTANCE => ObjDataMut::Instance(&mut *(payload as *mut InstanceState)),
                KIND_FIBER => {
                    ObjDataMut::Fiber(&mut *(payload as *mut Box<crate::fiber::FiberState>))
                }
                KIND_EXT_FUNCTION => {
                    ObjDataMut::ExtFunction(&mut *(payload as *mut ExtFunctionState))
                }
                KIND_CAPSULE => ObjDataMut::Capsule(&mut *(payload as *mut CapsuleData)),
                KIND_EXT_OBJECT => ObjDataMut::ExtObject(&mut *(payload as *mut ExtObjectData)),
                KIND_MODULE => ObjDataMut::Module(&mut *(payload as *mut ModuleState)),
                KIND_STD_STREAM => ObjDataMut::StdStream(&mut *(payload as *mut StdStreamState)),
                KIND_BIGINT => ObjDataMut::BigInt(&mut *(payload as *mut BigInt)),
                KIND_CELL => ObjDataMut::Cell(&mut *(payload as *mut i64)),
                KIND_FRAME => ObjDataMut::Frame(&mut *(payload as *mut FrameState)),
                KIND_CODE => ObjDataMut::Code(&mut *(payload as *mut CodeState)),
                KIND_SEMLOCK => ObjDataMut::SemLock(
                    &mut *(payload as *mut crate::modules::multiprocessing::semlock::SemLockState),
                ),
                other => panic!("unknown object kind {other}"),
            }
        }
    }
}

/// Expands `$m!(KIND_*, VariantName, PayloadType)` for every object kind.
///
/// The table is the single source of truth shared by the payload layout, the
/// dropper and the allocator: every [`ObjData`] variant maps to exactly one
/// payload type and exactly one kind.
macro_rules! for_each_payload_type {
    ($m:ident) => {
        $m!(KIND_STR, Str, StrData);
        $m!(KIND_FLOAT, Float, f64);
        $m!(KIND_EXCEPTION, Exception, ExcData);
        $m!(KIND_STR_BUILDER, StrBuilder, StrBuilderState);
        $m!(
            KIND_TEMPLATE,
            Template,
            crate::core::template::TemplateState
        );
        $m!(
            KIND_INTERPOLATION,
            Interpolation,
            crate::core::template::InterpolationState
        );
        $m!(KIND_BYTEARRAY, ByteArray, Vec<u8>);
        $m!(KIND_MEMORYVIEW, MemoryView, MemoryViewState);
        $m!(KIND_DICT_VIEW, DictView, DictViewState);
        $m!(KIND_SUPER, Super, SuperState);
        $m!(KIND_EXC_INSTANCE, ExcInstance, ExcInstanceState);
        $m!(KIND_DESCRIPTOR, Descriptor, DescriptorState);
        $m!(KIND_LIST, List, Vec<i64>);
        $m!(KIND_DICT, Dict, DictData);
        $m!(KIND_ITER, Iter, Box<IterState>);
        $m!(KIND_TUPLE, Tuple, Vec<i64>);
        $m!(KIND_SET, Set, SetData);
        $m!(KIND_RANGE, Range, RangeData);
        $m!(KIND_FUNCTION, Function, FunctionObj);
        $m!(KIND_LOCK, Lock, LockState);
        $m!(KIND_THREAD, Thread, ThreadState);
        $m!(KIND_EVENT, Event, EventState);
        $m!(KIND_QUEUE, Queue, QueueState);
        $m!(KIND_PROCESS, Process, ProcessState);
        $m!(KIND_MPQUEUE, MpQueue, MpQueueState);
        $m!(KIND_POOL, Pool, PoolState);
        $m!(KIND_FILE, File, FileState);
        $m!(KIND_CSVREADER, CsvReader, CsvReaderState);
        $m!(KIND_CSVWRITER, CsvWriter, CsvWriterState);
        $m!(KIND_BYTES, Bytes, Vec<u8>);
        $m!(KIND_RANDOM, Random, RandomState);
        $m!(KIND_PATH, Path, PathState);
        $m!(
            KIND_ARG_PARSER,
            ArgParser,
            crate::modules::argparse::ArgParserState
        );
        $m!(KIND_NAMESPACE, Namespace, NamespaceState);
        $m!(
            KIND_DEFAULTDICT,
            DefaultDict,
            crate::modules::collections::DefaultDictState
        );
        $m!(KIND_DEQUE, Deque, crate::modules::collections::DequeState);
        $m!(
            KIND_LRU_CACHE,
            LruCache,
            crate::modules::functools::LruCacheState
        );
        $m!(KIND_MEMIO, MemIo, crate::modules::io::MemIoState);
        $m!(KIND_PATTERN, Pattern, crate::modules::re::PatternState);
        $m!(KIND_MATCH, Match, crate::modules::re::MatchState);
        $m!(KIND_SOCKET, Socket, crate::modules::socket::SocketState);
        $m!(KIND_CLASS, Class, ClassState);
        $m!(KIND_INSTANCE, Instance, InstanceState);
        $m!(KIND_FIBER, Fiber, Box<crate::fiber::FiberState>);
        $m!(KIND_EXT_FUNCTION, ExtFunction, ExtFunctionState);
        $m!(KIND_CAPSULE, Capsule, CapsuleData);
        $m!(KIND_EXT_OBJECT, ExtObject, ExtObjectData);
        $m!(KIND_MODULE, Module, ModuleState);
        $m!(KIND_STD_STREAM, StdStream, StdStreamState);
        $m!(KIND_BIGINT, BigInt, BigInt);
        $m!(KIND_CELL, Cell, i64);
        $m!(KIND_FRAME, Frame, FrameState);
        $m!(KIND_CODE, Code, CodeState);
        $m!(
            KIND_SEMLOCK,
            SemLock,
            crate::modules::multiprocessing::semlock::SemLockState
        );
        $m!(KIND_COMPLEX, Complex, ComplexData);
    };
}

/// Layout required by the payload type of `kind`.
///
/// The allocator rounds this up to a size class; the alignment is always at
/// least 8.
pub(crate) fn payload_layout(kind: u32) -> Layout {
    macro_rules! arm {
        ($kind:expr, $variant:ident, $ty:ty) => {
            if kind == $kind {
                return Layout::new::<$ty>();
            }
        };
    }
    for_each_payload_type!(arm);
    panic!("unknown object kind {kind}")
}

/// Writes `data` into the payload block `dst`.
///
/// # Safety
///
/// `dst` must point to at least [`payload_layout`] of the type selected by
/// `kind`, and uninitialised storage for that type.
pub(crate) unsafe fn write_payload(kind: u32, data: ObjData, dst: *mut u8) {
    // The macro must expand to the whole `match`: a macro invoked in match-arm
    // position may only expand to a pattern, never to `pattern => body`.
    macro_rules! payload_match {
        ($data:expr, $dst:expr; $( $kind_const:expr, $variant:ident, $ty:ty ),* $(,)?) => {
            match $data {
                $(
                    ObjData::$variant(value) => {
                        assert_eq!(
                            kind, $kind_const,
                            "object kind {kind} does not match its payload variant"
                        );
                        unsafe { ptr::write($dst as *mut $ty, value) };
                    }
                )*
                ObjData::Random(state) => {
                    assert_eq!(kind, KIND_RANDOM, "object kind {kind} is not a random generator");
                    unsafe { ptr::write($dst as *mut RandomState, *state) };
                }
                ObjData::Range { start, stop, step } => {
                    assert_eq!(kind, KIND_RANGE, "object kind {kind} is not a range");
                    unsafe {
                        ptr::write(
                            $dst as *mut RangeData,
                            RangeData {
                                start,
                                stop,
                                step,
                                exact: None,
                            },
                        )
                    };
                }
                ObjData::BigRange(exact) => {
                    assert_eq!(kind, KIND_RANGE, "object kind {kind} is not a range");
                    unsafe {
                        ptr::write(
                            $dst as *mut RangeData,
                            RangeData {
                                start: 0,
                                stop: 0,
                                step: 0,
                                exact: Some(exact),
                            },
                        )
                    };
                }
                ObjData::Capsule { ptr: capsule_ptr, name } => {
                    assert_eq!(kind, KIND_CAPSULE, "object kind {kind} is not a capsule");
                    unsafe {
                        ptr::write($dst as *mut CapsuleData, CapsuleData { ptr: capsule_ptr, name })
                    };
                }
            }
        };
    }

    payload_match! { data, dst;
        KIND_STR, Str, StrData,
        KIND_FLOAT, Float, f64,
        KIND_EXCEPTION, Exception, ExcData,
        KIND_STR_BUILDER, StrBuilder, StrBuilderState,
        KIND_TEMPLATE, Template, crate::core::template::TemplateState,
        KIND_INTERPOLATION, Interpolation, crate::core::template::InterpolationState,
        KIND_BYTEARRAY, ByteArray, Vec<u8>,
        KIND_MEMORYVIEW, MemoryView, MemoryViewState,
        KIND_DICT_VIEW, DictView, DictViewState,
        KIND_SUPER, Super, SuperState,
        KIND_EXC_INSTANCE, ExcInstance, ExcInstanceState,
        KIND_DESCRIPTOR, Descriptor, DescriptorState,
        KIND_LIST, List, Vec<i64>,
        KIND_DICT, Dict, DictData,
        KIND_ITER, Iter, Box<IterState>,
        KIND_TUPLE, Tuple, Vec<i64>,
        KIND_SET, Set, SetData,
        KIND_FUNCTION, Function, FunctionObj,
        KIND_LOCK, Lock, LockState,
        KIND_THREAD, Thread, ThreadState,
        KIND_EVENT, Event, EventState,
        KIND_QUEUE, Queue, QueueState,
        KIND_PROCESS, Process, ProcessState,
        KIND_MPQUEUE, MpQueue, MpQueueState,
        KIND_POOL, Pool, PoolState,
        KIND_FILE, File, FileState,
        KIND_CSVREADER, CsvReader, CsvReaderState,
        KIND_CSVWRITER, CsvWriter, CsvWriterState,
        KIND_BYTES, Bytes, Vec<u8>,
        KIND_PATH, Path, PathState,
        KIND_ARG_PARSER, ArgParser, crate::modules::argparse::ArgParserState,
        KIND_NAMESPACE, Namespace, NamespaceState,
        KIND_DEFAULTDICT, DefaultDict, crate::modules::collections::DefaultDictState,
        KIND_DEQUE, Deque, crate::modules::collections::DequeState,
        KIND_LRU_CACHE, LruCache, crate::modules::functools::LruCacheState,
        KIND_MEMIO, MemIo, crate::modules::io::MemIoState,
        KIND_PATTERN, Pattern, crate::modules::re::PatternState,
        KIND_MATCH, Match, crate::modules::re::MatchState,
        KIND_SOCKET, Socket, crate::modules::socket::SocketState,
        KIND_CLASS, Class, ClassState,
        KIND_INSTANCE, Instance, InstanceState,
        KIND_FIBER, Fiber, Box<crate::fiber::FiberState>,
        KIND_EXT_FUNCTION, ExtFunction, ExtFunctionState,
        KIND_EXT_OBJECT, ExtObject, ExtObjectData,
        KIND_MODULE, Module, ModuleState,
        KIND_STD_STREAM, StdStream, StdStreamState,
        KIND_BIGINT, BigInt, BigInt,
        KIND_CELL, Cell, i64,
        KIND_FRAME, Frame, FrameState,
        KIND_CODE, Code, CodeState,
        KIND_SEMLOCK, SemLock, crate::modules::multiprocessing::semlock::SemLockState,
        KIND_COMPLEX, Complex, ComplexData,
    }
}

/// Drops the payload selected by `kind` in place.
///
/// # Safety
///
/// `dst` must point to an initialised payload of the type selected by `kind`;
/// the storage is logically uninitialised afterwards.
pub(crate) unsafe fn drop_payload(kind: u32, dst: *mut u8) {
    /// Drops the initialized `T` behind `ptr`.
    ///
    /// `for_each_payload_type!` also lists payloads that are `Copy`
    /// (`f64`, `i64`), for which `drop_in_place` is a no-op. Going through a
    /// generic parameter keeps the initialized live type intact while avoiding
    /// a `dropping_copy_types` lint at those call sites.
    unsafe fn drop_value<T>(ptr: *mut T) {
        unsafe { ptr::drop_in_place(ptr) };
    }
    macro_rules! arm {
        ($kind:expr, $variant:ident, $ty:ty) => {
            if kind == $kind {
                unsafe { drop_value(dst as *mut $ty) };
                return;
            }
        };
    }
    for_each_payload_type!(arm);
    panic!("unknown object kind {kind}")
}

// Tag helpers

#[inline]
pub(crate) fn is_int(v: i64) -> bool {
    v & TAG_MASK == TAG_INT
}

#[inline]
pub(crate) fn is_special(v: i64) -> bool {
    v & TAG_MASK == TAG_SPECIAL
}

#[inline]
pub(crate) fn is_heap(v: i64) -> bool {
    v & TAG_MASK == TAG_HEAP
}

/// Decodes an immediate integer, treating `True`/`False` as `1`/`0`
/// (Python's `bool` is numerically an `int`). A heap `BigInt` payload that
/// fits `i64` is decoded as well; larger BigInts yield `None` (use
/// [`as_bigint`] for the full value). `None` and other heap values yield
/// `None`.
pub(crate) fn as_integer(v: i64) -> Option<i64> {
    if is_int(v) {
        return Some(v >> 3);
    }
    if is_special(v) {
        return match v >> 3 {
            1 => Some(0), // False
            2 => Some(1), // True
            _ => None,
        };
    }
    if let Some(payload) = scalar_payload(v) {
        return as_integer(payload);
    }
    as_bigint(v).and_then(|n| i64::try_from(n).ok())
}

/// Native scalar payload of an `int`/`str`/`bytes`/`float`/`bool` subclass
/// instance, if `v` is one.
///
/// The payload lives in a reserved NUL-prefixed instance attribute so it is
/// invisible in `__dict__` and traced by the collector like any other
/// attribute. Every scalar view ([`as_integer`], [`as_float`], [`as_str`],
/// [`as_bytes`]) unwraps it, which is what makes a subclass instance behave
/// like the builtin value it wraps.
pub(crate) fn scalar_payload(v: i64) -> Option<i64> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_INSTANCE {
        return None;
    }
    instance_attr(v, SCALAR_PAYLOAD_ATTR)
}

/// True when `v` is a heap [`ObjData::BigInt`] payload.
pub(crate) fn is_bigint(v: i64) -> bool {
    if !is_heap(v) {
        return false;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    matches!(unsafe { as_obj(v) }, Some(obj) if obj.kind == KIND_BIGINT)
}

/// Borrows the payload of a heap `BigInt`. Tagged ints are *not* converted;
/// use [`to_bigint`] for a numeric operand that may be tagged.
pub(crate) fn as_bigint(v: i64) -> Option<&'static BigInt> {
    if !is_heap(v) {
        return None;
    }
    if let Some(payload) = scalar_payload(v) {
        return as_bigint(payload);
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_BIGINT {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::BigInt(n) => Some(n),
        _ => None,
    }
}

/// Exact integer operand as a `BigInt`: tagged ints, booleans and heap
/// BigInts. Every other value (including floats) yields `None`.
pub(crate) fn to_bigint(v: i64) -> Option<BigInt> {
    if let Some(n) = as_integer(v) {
        return Some(BigInt::from(n));
    }
    as_bigint(v).cloned()
}

/// Exact three-way comparison of an integer with a float. `None` means
/// unordered (NaN). The float's integral part is converted exactly, so the
/// comparison never loses precision, no matter how large the integer is.
pub(crate) fn bigint_cmp_f64(n: &BigInt, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f == f64::INFINITY {
        return Some(Ordering::Less);
    }
    if f == f64::NEG_INFINITY {
        return Some(Ordering::Greater);
    }
    let truncated = BigInt::from_f64(f.trunc())?;
    match n.cmp(&truncated) {
        Ordering::Equal => {
            if f.fract() > 0.0 {
                Some(Ordering::Less)
            } else if f.fract() < 0.0 {
                Some(Ordering::Greater)
            } else {
                Some(Ordering::Equal)
            }
        }
        other => Some(other),
    }
}

/// `n` as an `f64`; `None` when its magnitude exceeds the `f64` range (the
/// caller decides between `f64::INFINITY` and an `OverflowError`).
pub(crate) fn bigint_to_f64(n: &BigInt) -> Option<f64> {
    match n.to_f64() {
        Some(f) if f.is_finite() => Some(f),
        _ => None,
    }
}

/// `n` as an `i128`, saturating at the `i128` bounds.
///
/// Sequence indexing only needs to compare an arbitrary-precision index with
/// a length of at most `2^64 - 1`, so saturation past `i128::MAX` (or below
/// `i128::MIN`) preserves the only observable fact: the index is outside any
/// reachable position.
pub(crate) fn bigint_to_i128_saturating(n: &BigInt) -> i128 {
    i128::try_from(n.clone()).unwrap_or(if n.sign() == Sign::Minus {
        i128::MIN
    } else {
        i128::MAX
    })
}

/// Truncates a finite float toward zero into an exact integer.
pub(crate) fn bigint_from_f64_trunc(f: f64) -> Option<BigInt> {
    BigInt::from_f64(f.trunc())
}

/// Parses a base-10 integer literal (`int(text)` grammar): an optional
/// leading sign followed by decimal digits.
pub(crate) fn parse_decimal_int(text: &str) -> Option<BigInt> {
    text.parse::<BigInt>().ok()
}

/// Parses `digits` (already validated against `radix`) with an optional sign.
pub(crate) fn bigint_from_radix(digits: &str, radix: u32, negative: bool) -> Option<BigInt> {
    let magnitude = BigInt::parse_bytes(digits.as_bytes(), radix)?;
    Some(if negative { -magnitude } else { magnitude })
}

/// Encodes a boolean as the `True`/`False` immediates.
#[inline]
pub(crate) fn bool_value(b: bool) -> i64 {
    if b {
        TRUE
    } else {
        FALSE
    }
}

/// Encodes a Python integer as an immediate, or `None` if it does not fit in
/// the 61 bits available to the tag.
pub(crate) fn encode_int(n: i64) -> Option<i64> {
    if (MIN_INT..=MAX_INT).contains(&n) {
        Some(n << 3)
    } else {
        None
    }
}

/// `hydro_int` helper: identity for already-tagged values, otherwise encodes a
/// raw integer literal. Callers following ARCHITECTURE §3.1 always pass a
/// tagged immediate, for which this is exactly the identity.
pub(crate) fn normalize_int(v: i64) -> i64 {
    if is_int(v) {
        v
    } else {
        encode_int(v).unwrap_or(v)
    }
}

/// Numeric view of a value: booleans are `0/1`, heap floats are `Float`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Num {
    Int(i64),
    Float(f64),
}

pub(crate) fn num_of(v: i64) -> Option<Num> {
    if let Some(i) = as_integer(v) {
        return Some(Num::Int(i));
    }
    as_float(v).map(Num::Float)
}

// Heap access

/// Reinterprets a tagged heap value as an object.
///
/// # Safety
///
/// The caller must pass a value whose low bits are [`TAG_HEAP`] and that was
/// produced by this runtime's allocator. The reference is valid while the
/// object is reachable from a runtime root: the conservative collector
/// (ARCHITECTURE §7) never frees reachable objects. The runtime only mutates
/// containers/iterators through the dedicated `*_mut` helpers below, never
/// while an `as_obj` reference is in use.
pub(crate) unsafe fn as_obj(v: i64) -> Option<&'static HydroObj> {
    if v & TAG_MASK != TAG_HEAP {
        return None;
    }
    let addr = (v & !TAG_MASK) as usize;
    if addr == 0 {
        // Malformed value: tag without a pointer.
        return None;
    }
    Some(&*(addr as *const HydroObj))
}

/// Borrows the payload of a native `complex` value ([`KIND_COMPLEX`]).
///
/// Only the plain native payload matches; a complex subclass instance carries
/// the native value as its scalar payload and is unwrapped by its callers.
#[inline]
pub(crate) fn as_complex(v: i64) -> Option<&'static ComplexData> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_COMPLEX {
        return None;
    }
    // SAFETY: the allocator always writes a `ComplexData` payload for `KIND_COMPLEX`.
    Some(unsafe { &*(obj.data as *const ComplexData) })
}

#[inline]
pub(crate) fn as_float(v: i64) -> Option<f64> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind == KIND_FLOAT {
        // SAFETY: the allocator always writes an `f64` payload for `KIND_FLOAT`.
        return Some(unsafe { *(obj.data as *const f64) });
    }
    if obj.kind == KIND_INSTANCE {
        if let Some(payload) = scalar_payload(v) {
            return as_float(payload);
        }
    }
    None
}

/// The `f64` payload of an exact heap `KIND_FLOAT` value, excluding scalar
/// subclass instances (which must dispatch their overridden dunders).
#[inline]
pub(crate) fn as_plain_float(v: i64) -> Option<f64> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_FLOAT {
        return None;
    }
    // SAFETY: the allocator always writes an `f64` payload for `KIND_FLOAT`.
    Some(unsafe { *(obj.data as *const f64) })
}

pub(crate) fn as_str(v: i64) -> Option<&'static str> {
    as_str_data(v).map(StrData::as_str)
}

/// Borrows the whole string payload, including its cached length/`ASCII`
/// metadata. This is the accessor used by constant-time indexing, slicing and
/// iteration; [`as_str`] remains the plain-text view.
#[inline]
pub(crate) fn as_str_data(v: i64) -> Option<&'static StrData> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind == KIND_STR {
        // SAFETY: the allocator installed a `StrData` payload for this kind.
        return Some(unsafe { &*(obj.data as *const StrData) });
    }
    if let Some(payload) = scalar_payload(v) {
        return as_str_data(payload);
    }
    None
}

/// Borrows the payload of a *plain* `str` (kind [`KIND_STR`]), excluding
/// subclass instances that wrap a string.
///
/// Equality and ordering may be overridden by a `str` subclass, so the hot
/// native string comparison uses this check to stay authoritative only for
/// plain strings; an instance keeps the `__eq__`/`__lt__` dispatch.
pub(crate) fn plain_str_data(v: i64) -> Option<&'static StrData> {
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_STR {
        return None;
    }
    // SAFETY: the allocator installed a `StrData` payload for this kind.
    Some(unsafe { &*(obj.data as *const StrData) })
}

/// Borrowed plain-string bytes and cached metadata read from the object's
/// fast-view header fields, avoiding payload indirection on hot paths.
#[derive(Clone, Copy)]
pub(crate) struct PlainStrView {
    pub(crate) bytes: &'static [u8],
    pub(crate) ascii: bool,
    pub(crate) char_len: usize,
}

/// Fast literal view of a plain `str`; excludes subclass instances.
#[inline]
pub(crate) fn plain_str_view(v: i64) -> Option<PlainStrView> {
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_STR {
        return None;
    }
    // SAFETY: `fast_ptr`/`fast_len` describe the immutable UTF-8 bytes of
    // this `KIND_STR` object for its whole lifetime.
    let bytes = unsafe { std::slice::from_raw_parts(obj.fast_ptr, obj.fast_len) };
    Some(PlainStrView {
        bytes,
        ascii: obj.fast_flags & 1 != 0,
        char_len: obj.fast_aux,
    })
}

/// Number of Python code points in a string value, in constant time.
pub(crate) fn str_len(v: i64) -> Option<usize> {
    as_str_data(v).map(StrData::char_len)
}

/// The one-character string at code-point index `index`, or `None` past the
/// end. Amortised O(1) for both ASCII and non-ASCII payloads.
///
/// Code points `0..=255` (every ASCII/Latin-1 character, the overwhelmingly
/// common case in text algorithms) are served from a per-thread intern table:
/// the object is immutable, CPython interns the same characters, and returning
/// the cached value removes one heap allocation per indexed read. The cache is
/// invalidated when the heap generation changes (`hydro_runtime_init`), so a
/// pointer from a previous program run is never reused.
pub(crate) fn str_char_at(v: i64, index: usize) -> Option<i64> {
    let data = as_str_data(v)?;
    data.char_at(index).map(str_char_value)
}

/// Generation token for the cached Latin-1 one-character strings. `u64::MAX`
/// means "no valid generation" (every slot is uninitialised).
static CHAR_CACHE_GENERATION: AtomicU64 = AtomicU64::new(u64::MAX);
/// Shared one-character strings for `U+0000..=U+00FF`, mirroring CPython's
/// cached latin-1 singletons. A heap pointer is never `0`, so `0` marks an
/// uninitialised slot.
///
/// Exported so generated code can inline the Latin-1 character lookup: it
/// loads the slot directly and falls back to `hydro_str_index` when the slot
/// is still zero (first use of that character).
#[no_mangle]
pub static HYDRO_CHAR_CACHE: [AtomicI64; 256] = [const { AtomicI64::new(0) }; 256];

/// Invalidates the one-character cache after the heap's process-wide roots are
/// dropped. Called by the runtime reset after `heap::clear_global_roots`, so a
/// slot from the previous program run is never reused against the freed heap.
pub(crate) fn clear_char_cache() {
    for slot in HYDRO_CHAR_CACHE.iter() {
        slot.store(0, std::sync::atomic::Ordering::Relaxed);
    }
    CHAR_CACHE_GENERATION.store(u64::MAX, std::sync::atomic::Ordering::Release);
}

/// Zeroes the cache when the heap generation advanced since the slots were
/// created (a fresh program run reuses the same static storage).
fn char_cache_refresh_generation() {
    let generation = crate::heap::generation();
    if CHAR_CACHE_GENERATION.load(std::sync::atomic::Ordering::Acquire) != generation {
        for slot in HYDRO_CHAR_CACHE.iter() {
            slot.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        CHAR_CACHE_GENERATION.store(generation, std::sync::atomic::Ordering::Release);
    }
}

/// The shared one-character `str` for `ch`.
///
/// Code points below `U+0100` come from `CHAR_CACHE`, so string indexing and
/// iteration return the same immutable object for the same character instead
/// of allocating a fresh `str` per access (CPython's latin-1 singletons).
pub(crate) fn str_char_value(ch: char) -> i64 {
    let code = ch as u32;
    if code >= HYDRO_CHAR_CACHE.len() as u32 {
        return str_alloc(ch.to_string());
    }
    char_cache_refresh_generation();
    let slot = &HYDRO_CHAR_CACHE[code as usize];
    let cached = slot.load(std::sync::atomic::Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    let value = str_alloc(ch.to_string());
    // Root before publishing: a collector on another thread must never see an
    // unrooted slot value. If a concurrent first access wins the race, this
    // value stays rooted (a bounded, one-time leak) and the winner is returned.
    crate::heap::add_global_root(value);
    match slot.compare_exchange(
        0,
        value,
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Acquire,
    ) {
        Ok(_) => value,
        Err(existing) => existing,
    }
}

// Lone surrogates in the string payload
//
// A Python `str` is a sequence of code points in `0..=0x10FFFF`, including the
// surrogate range `U+D800..=U+DFFF`. A Rust `String` is a sequence of
// `char`s, which excludes exactly that range: storing a lone surrogate
// directly is impossible without invalid UTF-8. Hydro therefore stores
// `U+D800 + n` (0 <= n < 0x800) as the scalar value `U+F0000 + n`, the first
// 2048 code points of the Plane 15 Private Use Area. Every other code point is
// stored unchanged, so [`as_str`] keeps returning the exact text for the
// overwhelmingly common case of a string without lone surrogates, and the
// char-based operations (`len`, indexing, slicing, concatenation, repetition,
// formatting) keep counting one code point per stored `char`.
//
// The representation is inverted by [`storage_char_to_code`]; `as_str` is the
// fast path and the `*_code(s)` helpers are the surrogate-aware accessors that
// encode/decode/repr/ord style paths must use. Because a valid Python string
// may itself contain `U+F0000..=U+F07FF`, those 2048 code points are reserved
// by this representation: they decode as surrogates. No representation in a
// valid UTF-8 `String` can be injective over all 0x110000 code points with one
// `char` per code point (Rust has only 0x10F800 of them), and keeping the
// one-char-per-code-point property is what makes indexing/slicing/length work
// without a second storage kind.

/// First stored code point of the surrogate mirror block.
///
/// `U+D800 + n` is stored as `SURROGATE_STORAGE_BASE + n`; see the module's
/// representation note above.
pub(crate) const SURROGATE_STORAGE_BASE: u32 = 0xF0000;

/// Number of code points reserved by [`SURROGATE_STORAGE_BASE`].
pub(crate) const SURROGATE_STORAGE_LEN: u32 = 0x800;

/// Whether `code` is a surrogate code point (`U+D800..=U+DFFF`).
pub(crate) fn is_surrogate_code(code: u32) -> bool {
    (0xD800..=0xDFFF).contains(&code)
}

/// Encodes one Python code point as the `char` kept in a string payload.
///
/// Surrogates become their mirror in the reserved Private Use Area block;
/// every other code point is returned unchanged. `None` means `code` is not a
/// Unicode code point (`> 0x10FFFF`).
pub(crate) fn code_to_storage_char(code: u32) -> Option<char> {
    if is_surrogate_code(code) {
        char::from_u32(SURROGATE_STORAGE_BASE + (code - 0xD800))
    } else {
        char::from_u32(code)
    }
}

/// Decodes one stored `char` back to its Python code point.
///
/// Characters in the reserved mirror block become the lone surrogate they
/// stand for; every other character is returned unchanged.
pub(crate) fn storage_char_to_code(character: char) -> u32 {
    let code = character as u32;
    if (SURROGATE_STORAGE_BASE..SURROGATE_STORAGE_BASE + SURROGATE_STORAGE_LEN).contains(&code) {
        code - SURROGATE_STORAGE_BASE + 0xD800
    } else {
        code
    }
}

/// Appends one Python code point to a string payload.
///
/// An out-of-range code point is replaced with `U+FFFD`, which is only reachable
/// from defensive internal callers: every public creation path validates the
/// range first.
pub(crate) fn str_push_code(out: &mut String, code: u32) {
    out.push(code_to_storage_char(code).unwrap_or(char::REPLACEMENT_CHARACTER));
}

/// Builds a string payload from Python code points.
///
/// Shared with the codec and `chr` slices: it is the creation-side counterpart
/// of [`str_codes`].
#[allow(dead_code)] // Used by the codec/`chr` paths outside this module.
pub(crate) fn str_from_codes<I: IntoIterator<Item = u32>>(codes: I) -> String {
    let codes = codes.into_iter();
    let mut out = String::with_capacity(codes.size_hint().0);
    for code in codes {
        str_push_code(&mut out, code);
    }
    out
}

/// Iterates the Python code points of a string payload.
pub(crate) fn str_codes(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.chars().map(storage_char_to_code)
}

/// Copies the Python code points of a string value, if it is a string.
///
/// This is the explicit surrogate-aware accessor used by paths that must see
/// `U+D800..=U+DFFF` rather than the internal mirror: encoding, repr, `ord`
/// and the C API's UCS views. `len`, indexing and slicing need no accessor:
/// the payload keeps exactly one `char` per code point.
#[allow(dead_code)] // Used by the codec/`ord` paths outside this module.
pub(crate) fn as_str_codes(v: i64) -> Option<Vec<u32>> {
    as_str(v).map(|text| text.chars().map(storage_char_to_code).collect())
}

/// Borrows the contents of a bytes-like value (`bytes` or `bytearray`).
/// `None` for any other value.
///
/// The borrow aliases a `bytearray` payload: callers must copy what they need
/// before running user code or mutating the receiver, exactly like the
/// existing string/bytes rule. Read-only protocols (comparison, hashing of
/// `bytes`, JSON, iteration) use this on purpose.
pub(crate) fn as_bytes(v: i64) -> Option<&'static [u8]> {
    if !is_heap(v) {
        return None;
    }
    if let Some(payload) = scalar_payload(v) {
        return as_bytes(payload);
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    match obj.kind {
        KIND_BYTES => match obj.data_ref() {
            ObjDataRef::Bytes(bytes) => Some(bytes.as_slice()),
            _ => None,
        },
        KIND_BYTEARRAY => match obj.data_ref() {
            ObjDataRef::ByteArray(bytes) => Some(bytes.as_slice()),
            _ => None,
        },
        _ => {
            // A `bytearray` subclass instance owns a real bytearray payload.
            container_payload_of(v, KIND_BYTEARRAY).and_then(as_bytes)
        }
    }
}

/// Borrows the payload of a `bytearray` object. `None` for any other value,
/// including `bytes`.
pub(crate) fn as_bytearray(v: i64) -> Option<&'static Vec<u8>> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_BYTEARRAY {
        // A `bytearray` subclass instance owns a real bytearray as its
        // container payload.
        return container_payload_of(v, KIND_BYTEARRAY).and_then(as_bytearray);
    }
    match obj.data_ref() {
        ObjDataRef::ByteArray(bytes) => Some(bytes),
        _ => None,
    }
}

/// Exclusively borrows a `bytearray` payload for an in-place mutation.
///
/// Callers copy anything they need from the bytes before allocating: the
/// returned reference must not be held across a call that can collect or run
/// user code.
pub(crate) fn bytearray_bytes_mut(v: i64) -> Option<&'static mut Vec<u8>> {
    if !is_heap(v) || (v & !TAG_MASK) == 0 {
        return None;
    }
    // SAFETY: caller contract: `v` is a runtime-owned bytearray reachable from
    // the executing program, so the collector keeps the cell alive.
    let obj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_BYTEARRAY {
        let payload = container_payload_of(v, KIND_BYTEARRAY)?;
        return bytearray_bytes_mut(payload);
    }
    match obj.data_mut() {
        ObjDataMut::ByteArray(bytes) => Some(bytes),
        _ => None,
    }
}

/// Borrows the payload of a `memoryview` object.
pub(crate) fn as_memoryview(v: i64) -> Option<&'static MemoryViewState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_MEMORYVIEW {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::MemoryView(state) => Some(state),
        _ => None,
    }
}

/// Exclusively borrows a `memoryview` payload (`release()` flips state).
pub(crate) fn memoryview_mut(v: i64) -> Option<&'static mut MemoryViewState> {
    if !is_heap(v) || (v & !TAG_MASK) == 0 {
        return None;
    }
    // SAFETY: caller contract: `v` is a runtime-owned live memoryview.
    let obj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_MEMORYVIEW {
        return None;
    }
    match obj.data_mut() {
        ObjDataMut::MemoryView(state) => Some(state),
        _ => None,
    }
}

/// Borrows the payload of a live `dict` view.
pub(crate) fn as_dict_view(v: i64) -> Option<&'static DictViewState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_DICT_VIEW {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::DictView(state) => Some(state),
        _ => None,
    }
}

/// Borrows the payload of a `super` proxy.
///
/// A user class may derive from the native `super` class (`class mysuper(
/// super)`), in which case its instances keep the created proxy in a reserved
/// attribute; they behave like the proxy they wrap, while `type(x)` and
/// `isinstance(x, mysuper)` keep the subclass identity.
#[inline]
pub(crate) fn as_super(v: i64) -> Option<&'static SuperState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind == KIND_INSTANCE {
        let class = match obj.data_ref() {
            ObjDataRef::Instance(state) => state.class,
            _ => return None,
        };
        if !class_has_marker(class, CLASS_MARKER_SUPER) {
            return None;
        }
        let payload = instance_attr(v, SUPER_PAYLOAD_ATTR)?;
        return as_super(payload);
    }
    if obj.kind != KIND_SUPER {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Super(state) => Some(state),
        _ => None,
    }
}

/// Borrows the payload of a user-defined exception instance.
#[inline]
pub(crate) fn as_exc_instance(v: i64) -> Option<&'static ExcInstanceState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_EXC_INSTANCE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::ExcInstance(state) => Some(state),
        _ => None,
    }
}

/// Borrows the PRNG state of a `random.Random` object.
pub(crate) fn as_random(v: i64) -> Option<&'static RandomState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_RANDOM {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Random(state) => Some(state),
        _ => None,
    }
}

/// Reserved instance attribute holding the path payload of a `pathlib`
/// pure-path subclass instance (`class PackagePath(PurePosixPath)`).
pub(crate) const PATH_PAYLOAD_ATTR: &str = "\u{0}hydro_path_payload";

/// Borrows the payload of a `pathlib.Path` object.
pub(crate) fn as_path(v: i64) -> Option<&'static PathState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_PATH {
        // A user subclass of a pure-path class is an attribute-bag instance
        // whose native payload is a `Path` value: the class supplies extra
        // attributes and methods, the payload supplies the path semantics.
        if obj.kind == KIND_INSTANCE {
            let payload = instance_attr(v, PATH_PAYLOAD_ATTR)?;
            if payload != NONE {
                return as_path(payload);
            }
        }
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Path(state) => Some(state),
        _ => None,
    }
}

/// Borrows a path-like operand: a `str` or a `Path` payload.
pub(crate) fn as_path_like(v: i64) -> Option<&'static str> {
    if let Some(text) = as_str(v) {
        return Some(text);
    }
    as_path(v).map(PathState::path)
}

/// Borrows the state of an `argparse.ArgumentParser`.
pub(crate) fn as_arg_parser(v: i64) -> Option<&'static crate::modules::argparse::ArgParserState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_ARG_PARSER {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::ArgParser(state) => Some(state),
        _ => None,
    }
}

/// Borrows the attribute list of an `argparse.Namespace`.
pub(crate) fn as_namespace(v: i64) -> Option<&'static [(String, i64)]> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_NAMESPACE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Namespace(state) => Some(state.pairs.as_slice()),
        _ => None,
    }
}

/// Borrows a `collections.defaultdict` as its pairs plus the factory value.
pub(crate) fn as_defaultdict(v: i64) -> Option<(&'static [(i64, i64)], i64)> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_DEFAULTDICT {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::DefaultDict(state) => Some((state.pairs.as_slice(), state.factory)),
        _ => None,
    }
}

/// Borrows the state of a compiled `re.Pattern`.
pub(crate) fn as_pattern(v: i64) -> Option<&'static crate::modules::re::PatternState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_PATTERN {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Pattern(state) => Some(state),
        _ => None,
    }
}

/// Borrows the state of an `re.Match`.
pub(crate) fn as_match(v: i64) -> Option<&'static crate::modules::re::MatchState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_MATCH {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Match(state) => Some(state),
        _ => None,
    }
}

/// Borrows the native state of a `_multiprocessing.SemLock` object.
pub(crate) fn as_semlock(
    v: i64,
) -> Option<&'static crate::modules::multiprocessing::semlock::SemLockState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_SEMLOCK {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::SemLock(state) => Some(state),
        _ => None,
    }
}

/// Borrows the native state of a `socket` object.
pub(crate) fn as_socket(v: i64) -> Option<&'static crate::modules::socket::SocketState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_SOCKET {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Socket(state) => Some(state),
        _ => None,
    }
}

pub(crate) fn exception_data(v: i64) -> Option<&'static ExcData> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    match obj.kind {
        KIND_EXCEPTION => match obj.data_ref() {
            ObjDataRef::Exception(e) => Some(e),
            _ => None,
        },
        // A user-defined exception instance carries the native payload the
        // exception machinery raises, matches and prints, so every existing
        // `ExcData` consumer keeps working while `type`/`isinstance` observe
        // the Python class value.
        KIND_EXC_INSTANCE => match obj.data_ref() {
            ObjDataRef::ExcInstance(state) => Some(&state.data),
            _ => None,
        },
        _ => None,
    }
}

/// Tagged extension object preserved on an exception raised across the C-API
/// boundary, if any.
pub(crate) fn exception_ext_object(v: i64) -> Option<i64> {
    exception_data(v).and_then(|data| data.object)
}

/// Borrows the state of a class object.
pub(crate) fn as_class(v: i64) -> Option<&'static ClassState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_CLASS {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Class(state) => Some(state),
        _ => None,
    }
}

/// Borrows the state of a module value.
pub(crate) fn as_module(v: i64) -> Option<&'static ModuleState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_MODULE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Module(state) => Some(state),
        _ => None,
    }
}

/// Borrows the state of a native standard stream (`sys.stdin`/`sys.stdout`/
/// `sys.stderr`).
pub(crate) fn as_std_stream(v: i64) -> Option<&'static StdStreamState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_STD_STREAM {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::StdStream(state) => Some(state),
        _ => None,
    }
}

/// Allocates a fresh standard stream over `fd` (0, 1 or 2).
///
/// A fresh object per resolution keeps the value GC-safe without a rooted
/// singleton; identity (`sys.stdout is sys.stdout`) is therefore not stable,
/// which no supported program observes.
pub(crate) fn std_stream_new(fd: i32) -> i64 {
    alloc(
        KIND_STD_STREAM,
        ObjData::StdStream(StdStreamState {
            fd,
            errors: std::sync::Mutex::new(default_stdio_errors(fd)),
        }),
    )
}

/// CPython's default `errors` handler for a standard stream (`create_stdio`).
///
/// stderr is always `backslashreplace`. stdin/stdout use the configured
/// `stdio_errors`: `surrogateescape` in UTF-8 mode and the legacy C/POSIX
/// locales (including CPython's `C.UTF-8` coercion targets), `strict`
/// otherwise. `PYTHONIOENCODING` overrides both, using `strict` when it names
/// an encoding without an explicit handler.
fn default_stdio_errors(fd: i32) -> String {
    if fd == 2 {
        return "backslashreplace".to_string();
    }
    if let Some(errors) = pythonioencoding_errors() {
        return errors;
    }
    if cfg!(windows) || utf8_mode_enabled() || is_legacy_locale(&effective_locale()) {
        return "surrogateescape".to_string();
    }
    "strict".to_string()
}

/// The `errors` part of `PYTHONIOENCODING`, or `strict` when only an encoding
/// is named. `None` means the variable is absent or empty.
fn pythonioencoding_errors() -> Option<String> {
    let raw = std::env::var_os("PYTHONIOENCODING")?;
    let raw = raw.to_string_lossy();
    let (encoding, errors) = match raw.split_once(':') {
        Some((encoding, errors)) => (encoding, Some(errors)),
        None => (raw.as_ref(), None),
    };
    if let Some(errors) = errors {
        if !errors.is_empty() {
            return Some(errors.to_string());
        }
    }
    if encoding.is_empty() {
        None
    } else {
        Some("strict".to_string())
    }
}

fn utf8_mode_enabled() -> bool {
    match std::env::var("PYTHONUTF8") {
        Ok(value) => !value.is_empty() && value != "0",
        Err(_) => false,
    }
}

/// The locale `setlocale(LC_CTYPE, NULL)` would report, honouring
/// `LC_ALL` > `LC_CTYPE` > `LANG` and defaulting to `C`.
fn effective_locale() -> String {
    for key in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                return value;
            }
        }
    }
    "C".to_string()
}

/// Whether CPython's `config_get_stdio_errors` selects `surrogateescape` for
/// this locale: the legacy C/POSIX locales and the C-with-UTF-8 coercion
/// targets.
fn is_legacy_locale(locale: &str) -> bool {
    matches!(
        locale,
        "C" | "POSIX" | "C.UTF-8" | "C.utf8" | "C.UTF8" | "UTF-8"
    )
}

/// Materialises a frame object for an activation record.
///
/// Every call returns a fresh heap object sharing the same `Arc`: the record's
/// locals observation stays live, and the frame object is collected normally
/// once Python drops it.
pub(crate) fn frame_new(data: std::sync::Arc<crate::exc::FrameData>) -> i64 {
    alloc(KIND_FRAME, ObjData::Frame(FrameState { data }))
}

/// Allocates the code object attached to a frame.
pub(crate) fn code_new(state: CodeState) -> i64 {
    alloc(KIND_CODE, ObjData::Code(state))
}

/// Allocates a `_multiprocessing.SemLock` object around native semaphore state.
pub(crate) fn semlock_new(state: crate::modules::multiprocessing::semlock::SemLockState) -> i64 {
    alloc(KIND_SEMLOCK, ObjData::SemLock(state))
}

/// Allocates a `collections.deque` state object.
pub(crate) fn deque_state_new(state: crate::modules::collections::DequeState) -> i64 {
    alloc(KIND_DEQUE, ObjData::Deque(state))
}

/// Allocates a `functools._lru_cache_wrapper` state object.
pub(crate) fn lru_cache_state_new(state: crate::modules::functools::LruCacheState) -> i64 {
    alloc(KIND_LRU_CACHE, ObjData::LruCache(state))
}

/// Allocates an `io.BytesIO`/`io.StringIO` native state object.
pub(crate) fn memio_state_new(state: crate::modules::io::MemIoState) -> i64 {
    alloc(KIND_MEMIO, ObjData::MemIo(state))
}

/// CPython `code.co_flags` bits (`Include/cpython/code.h`). Codegen already
/// emits these for frame records; the same encoding describes a function's
/// materialised `__code__`.
const CO_OPTIMIZED: u32 = 0x0001;
const CO_NEWLOCALS: u32 = 0x0002;
const CO_VARARGS: u32 = 0x0004;
const CO_VARKEYWORDS: u32 = 0x0008;
const CO_GENERATOR: u32 = 0x0020;
const CO_COROUTINE: u32 = 0x0080;
const CO_ASYNC_GENERATOR: u32 = 0x0200;

/// Builds the metadata of `function.__code__` from the signature attached to a
/// function value.
///
/// Generated functions have no first-class code value, so the immutable
/// CPython surface is derived on demand from [`function_signature`]. The
/// signature's leading closure captures are recorded with a NUL-prefixed
/// sentinel name (see codegen's parameter metadata); they are free variables,
/// not parameters, so they are excluded here. The remaining counts follow
/// CPython exactly: `co_argcount` covers the positional-only and
/// positional-or-keyword slots, `co_posonlyargcount` and
/// `co_kwonlyargcount` count the `def f(x, /)` and `def f(*, x)` forms, and
/// `co_varnames` lists parameter slots in CPython order (positionals,
/// keyword-only parameters, `*args`, `**kwargs`). `co_nlocals` reports the
/// number of parameter slots because the function value keeps no separate
/// record of body locals. `co_firstlineno` is the definition line recorded
/// when the value was created.
pub(crate) fn function_code_state(function: i64) -> CodeState {
    let signature = function_signature(function);
    let params: Vec<&ParamMeta> = signature
        .iter()
        .filter(|param| !param.name.starts_with('\0'))
        .collect();
    let mut varnames = Vec::with_capacity(params.len());
    let mut argcount = 0;
    let mut posonlyargcount = 0;
    let mut kwonlyargcount = 0;
    let mut flags = CO_OPTIMIZED | CO_NEWLOCALS;
    for param in &params {
        if param.kind.is_positional() {
            varnames.push(param.name.clone());
            argcount += 1;
            if param.kind == ParamKind::PosOnly {
                posonlyargcount += 1;
            }
        }
    }
    for param in params
        .iter()
        .filter(|param| param.kind == ParamKind::KwOnly)
    {
        varnames.push(param.name.clone());
        kwonlyargcount += 1;
    }
    for param in params
        .iter()
        .filter(|param| param.kind == ParamKind::VarArg)
    {
        varnames.push(param.name.clone());
        flags |= CO_VARARGS;
    }
    for param in params.iter().filter(|param| param.kind == ParamKind::KwArg) {
        varnames.push(param.name.clone());
        flags |= CO_VARKEYWORDS;
    }
    let function_flags = as_function(function).map_or(0, |func| func.flags);
    let generator = function_flags & FUNCTION_FLAG_GENERATOR != 0;
    let asynchronous = function_flags & FUNCTION_FLAG_ASYNC != 0;
    flags |= match (generator, asynchronous) {
        (true, true) => CO_ASYNC_GENERATOR,
        (true, false) => CO_GENERATOR,
        (false, true) => CO_COROUTINE,
        (false, false) => 0,
    };
    let nlocals = varnames.len();
    // The value records the line of the statement that created it, which is
    // the `def` line for a generated wrapper; native and derived callables
    // carry none, so their code objects report CPython's "unknown" 0 instead
    // of an invented position.
    let first_line = as_function(function).map_or(0, |func| func.def_line);
    CodeState {
        name: function_name(function),
        qualname: function_qualname(function),
        filename: "<hydro>".to_string(),
        first_line,
        argcount,
        posonlyargcount,
        kwonlyargcount,
        flags,
        nlocals,
        varnames,
        source: None,
    }
}

/// The cached native `frame` class used by `type(frame)` and
/// `types.FrameType`. Kept in the same cache as every primitive type class, so
/// `type(sys._getframe(0)) is types.FrameType` holds on a thread.
pub(crate) fn frame_class() -> i64 {
    native_class("frame")
}

/// The cached native `code` class used by `type(frame.f_code)` and
/// `types.CodeType`.
pub(crate) fn code_class() -> i64 {
    native_class("code")
}

/// Field values of a `typing.NamedTuple` instance in attribute insertion
/// order. NamedTuple classes are empty native classes whose base is the
/// `NamedTuple` placeholder; only that class form is recognised.
pub(crate) fn namedtuple_values(instance: i64) -> Option<Vec<i64>> {
    let state = as_instance(instance)?;
    let class = as_class(state.class)?;
    let base = as_class(class.base)?;
    if base.name != "NamedTuple" {
        return None;
    }
    Some(
        state
            .attrs
            .snapshot()
            .into_iter()
            .map(|(_, value)| value)
            .collect(),
    )
}

#[inline]
pub(crate) fn as_instance(v: i64) -> Option<&'static InstanceState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_INSTANCE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Instance(state) => Some(state),
        _ => None,
    }
}

/// The class of an instance-like value (a class instance or a user-defined
/// exception instance).
pub(crate) fn instance_class_value(v: i64) -> Option<i64> {
    if let Some(state) = as_instance(v) {
        return Some(state.class);
    }
    as_exc_instance(v).map(|state| state.class)
}

/// The mutable attribute table of an instance-like value.
#[inline]
pub(crate) fn instance_attributes(v: i64) -> Option<&'static Attributes> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only
    // unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    match obj.kind {
        KIND_INSTANCE => {
            debug_assert!(!obj.data.is_null(), "heap object without a payload");
            // SAFETY: the allocator writes an `InstanceState` payload for
            // `KIND_INSTANCE`; the reference is tied to the header, which the
            // collector keeps alive while the object is reachable.
            let state = unsafe { &*(obj.data as *const InstanceState) };
            Some(&state.attrs)
        }
        KIND_EXC_INSTANCE => {
            debug_assert!(!obj.data.is_null(), "heap object without a payload");
            // SAFETY: the allocator writes an `ExcInstanceState` payload for
            // `KIND_EXC_INSTANCE`; see above.
            let state = unsafe { &*(obj.data as *const ExcInstanceState) };
            Some(&state.attrs)
        }
        _ => None,
    }
}

/// Whether the instance attribute table may hold a NUL-prefixed
/// ("reserved") hidden entry. False for every non-instance value.
#[inline]
pub(crate) fn instance_has_reserved_attrs(obj: i64) -> bool {
    instance_attributes(obj).is_some_and(|attrs| attrs.may_have_reserved_attrs())
}

/// Reads several instance attributes under one table lock.
///
/// `out[i]` receives `instance_attr(obj, names[i])` for every slot present in
/// both slices; remaining `out` slots are `None`. Non-instances read as all
/// `None`. The lookup never allocates while the table lock is held.
#[inline]
pub(crate) fn instance_get_attrs(obj: i64, names: &[&str], out: &mut [Option<i64>]) {
    let count = names.len().min(out.len());
    let Some(attrs) = instance_attributes(obj) else {
        out.fill(None);
        return;
    };
    if count == 0 {
        out.fill(None);
        return;
    }
    if count < out.len() {
        out[count..].fill(None);
    }
    attrs.get_attrs(&names[..count], &mut out[..count]);
}

/// Sets several instance attributes with one table lock when the instance has
/// no live `__dict__` mapping, preserving `set_str` insertion order and
/// overwrite semantics. A live mapping falls back to per-pair `set_str`.
#[inline]
pub(crate) fn instance_set_attrs_str(obj: i64, pairs: &[(&str, i64)]) {
    if let Some(attrs) = instance_attributes(obj) {
        attrs.set_attrs_str(obj, pairs);
    }
}

/// Visible attribute pairs (`obj.__dict__` view) of an instance-like value.
///
/// Reserved keys are omitted, exactly like the mapping the `__dict__`
/// descriptor exposes; callers use this to copy an instance's attributes
/// without re-entering the Python-level descriptor machinery.
pub(crate) fn instance_visible_pairs(v: i64) -> Option<Vec<(String, i64)>> {
    let attrs = instance_attributes(v)?;
    let table = attrs.lock();
    Some(Attributes::visible_pairs(&table.entries))
}

/// Borrows the payload of a PEP 750 `Template` value.
pub(crate) fn as_template(v: i64) -> Option<&'static crate::core::template::TemplateState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_TEMPLATE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Template(state) => Some(state),
        _ => None,
    }
}

/// Borrows the payload of a PEP 750 `Interpolation` value.
pub(crate) fn as_interpolation(
    v: i64,
) -> Option<&'static crate::core::template::InterpolationState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_INTERPOLATION {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Interpolation(state) => Some(state),
        _ => None,
    }
}

/// The Python-visible name of a class object.
///
/// `ClassState.name` is frozen at creation, but `Cls.__name__ = name` is a
/// writable slot in CPython (metaclasses such as `typing_extensions`'s
/// `_TypedDictMeta` allocate a class under a placeholder name and rename it
/// immediately). The runtime assignment lands in the overlay as a `str`
/// value, so the display name reports it first and falls back to the frozen
/// definition name. Strings are immutable, so the borrowed `'static` payload
/// stays valid as long as the class keeps the overlay entry alive.
pub(crate) fn class_display_name(v: i64) -> Option<&'static str> {
    if let Some(state) = as_class(v) {
        // Only the runtime assignment slot renames the class: a `__name__`
        // entry in the class body is ordinary class data, shadowed by the
        // metatype's `__name__` descriptor in CPython.
        if let Some(name) = state.overlay.get("__name__") {
            if let Some(text) = as_str(name) {
                return Some(text);
            }
        }
        return Some(state.name.as_str());
    }
    // A builtin type spelling is a function value in the runtime but names
    // the same class in Python; callers that accept either spelling
    // (`type(x)`, `bytes`, `int`) read the display name through here.
    let function = as_function(v)?;
    match &function.body {
        FunctionBody::Builtin(builtin) if is_builtin_type(builtin) => Some(builtin.name()),
        FunctionBody::Native {
            module: "builtins",
            name,
        } => {
            let builtin = hydro_ir::Builtin::from_name(name)?;
            is_builtin_type(&builtin).then(|| builtin.name())
        }
        _ => None,
    }
}

/// The dotted spelling CPython's `type.__repr__` shows inside `<class '...'>`.
///
/// `type_repr` renders `__module__` + `.` + `__qualname__`, except that a class
/// whose `__module__` is `builtins` (or absent, which is how Hydro's native
/// classes are built) prints the qualname alone. Only a class-namespace
/// `__module__` participates: the metatype's own value is irrelevant here.
pub(crate) fn class_repr_name(v: i64) -> String {
    let state = match as_class(v) {
        Some(state) => state,
        None => return String::new(),
    };
    let qualname = class_qualname(v).unwrap_or(state.name.as_str());
    match class_own_lookup(v, "__module__") {
        Some(ClassEntry::Attr(module)) => match as_str(module) {
            Some("builtins") | None => qualname.to_string(),
            Some(module) => format!("{module}.{qualname}"),
        },
        _ => qualname.to_string(),
    }
}

/// CPython's traceback spelling of an exception instance's class.
///
/// `traceback.TracebackException.exc_type_str` qualifies the qualname with
/// `__module__` unless the module is `__main__` or `builtins`, so
/// `re.PatternError` renders as `re.PatternError` while a user class defined
/// in `__main__` renders as its bare name. Native exception payloads have no
/// class object here and answer `None`.
pub(crate) fn exception_instance_class_name(v: i64) -> Option<String> {
    let class = as_exc_instance(v).map(|instance| instance.class)?;
    let qualname = class_qualname(class)?;
    match class_own_lookup(class, "__module__") {
        Some(ClassEntry::Attr(module)) => match as_str(module) {
            Some("builtins") | Some("__main__") | None => Some(qualname.to_string()),
            Some(module) => Some(format!("{module}.{qualname}")),
        },
        _ => Some(qualname.to_string()),
    }
}

/// CPython renders `typing.NoReturn`/`typing.Never` as `_SpecialForm`
/// singletons (`typing.NoReturn`), not as classes. Hydro models them as cached
/// classes, so the textual surface is supplied here.
fn class_special_repr(v: i64) -> Option<&'static str> {
    as_class(v)?;
    let text = match class_display_name(v)? {
        "NoReturn" => "typing.NoReturn",
        "Never" => "typing.Never",
        _ => return None,
    };
    match class_own_lookup(v, "__module__") {
        Some(ClassEntry::Attr(module)) if as_str(module) == Some("typing") => Some(text),
        _ => None,
    }
}

/// `Cls.__qualname__`: the assigned qualname, else the display name.
pub(crate) fn class_qualname(v: i64) -> Option<&'static str> {
    as_class(v)?;
    if let Some(ClassEntry::Attr(name)) = class_own_lookup(v, "__qualname__") {
        if let Some(text) = as_str(name) {
            return Some(text);
        }
    }
    class_display_name(v)
}

/// `Cls.__annotate__`: the class's own PEP 649 annotation callable, or `NONE`
/// when it declares none.
///
/// Like CPython's `type.__annotate__` getset, the lookup never walks the base
/// chain: a subclass's annotations come from its own callable only.
pub(crate) fn class_annotate(class: i64) -> i64 {
    match class_own_lookup(class, "__annotate__") {
        Some(ClassEntry::Attr(annotate)) | Some(ClassEntry::Method(_, annotate)) => annotate,
        None => NONE,
    }
}

/// True when `v` is an opaque handle naming an extension type object.
pub(crate) fn is_extension_type(v: i64) -> bool {
    as_ext_object(v)
        .map(|state| crate::capi::object_is_type(state.object))
        .unwrap_or(false)
}

/// The first extension type in a Hydro class's base chain, if any.
///
/// Hydro cannot allocate C-layout instances for extension types, so a class
/// deriving from one defers instance construction to that extension type.
pub(crate) fn extension_class_base(class: i64) -> Option<i64> {
    let state = as_class(class)?;
    state
        .bases
        .iter()
        .chain(state.mro.iter())
        .copied()
        .find(|&candidate| is_extension_type(candidate))
}

/// The name of the class an instance-like value belongs to.
pub(crate) fn instance_class_name(v: i64) -> Option<&'static str> {
    class_display_name(instance_class_value(v)?)
}

/// One entry of a class namespace, as resolved through the base chain.
///
/// A class body cannot define the same name twice (the frontend diagnoses
/// it), but a subclass attribute may shadow a base-class method, so attribute
/// and method lookups share one namespace walk.
#[derive(Clone, Copy)]
pub(crate) enum ClassEntry {
    /// Frozen class attribute value (including a runtime class assignment).
    Attr(i64),
    /// Method with its binding kind.
    Method(MethodKind, i64),
}

/// Looks up `name` in the namespace of `class` only, honoring the
/// post-creation overlay and deletion tombstones.
pub(crate) fn class_own_lookup(class: i64, name: &str) -> Option<ClassEntry> {
    let state = as_class(class)?;
    if state.is_deleted(name) {
        return None;
    }
    if let Some(value) = state.overlay.get(name) {
        return Some(ClassEntry::Attr(value));
    }
    // Attributes and methods live in separate vectors for tracing, but they
    // model one class dictionary; attributes are checked first because
    // duplicate names are rejected when the class is created.
    if let Some(value) = state.attr(name) {
        return Some(ClassEntry::Attr(value));
    }
    state
        .method(name)
        .map(|(kind, function)| ClassEntry::Method(kind, function))
}

/// The `object` attribute-protocol slots every class inherits.
///
/// A class declared without a base (`class Sentinel:`) records no ancestors,
/// so its linearization never reaches the cached `object` class — yet CPython
/// still inherits the whole `object` surface from it: the
/// `__setattr__`/`__getattribute__`/`__delattr__` protocol *and* the default
/// slots (`__reduce_ex__`, `__getstate__`, `__hash__`, `__eq__`, ...) that
/// `copy`, `copyreg` and `pickle` probe through `getattr`.
///
/// Every other name falls back to `object`'s own namespace, including the
/// constructor slots `__init__`/`__new__`: CPython exposes them as ordinary
/// class attributes (`object.__init__`, `C.__init__` introspection), and the
/// construction path recognises those cached entries as the *default* ones
/// (see `is_object_init`/`is_object_new`) instead of relying on their absence
/// from the lookup.
fn object_protocol_slot(name: &str) -> Option<ClassEntry> {
    // Only the names `object` actually defines reach the cached class. This
    // guard matters during a collection: `class_lookup` probes arbitrary
    // names (notably `__del__` from the finalizer classifier), and
    // materialising `object` then re-enters the heap bookkeeping that the
    // collector already holds.
    if !matches!(
        name,
        "__new__"
            | "__init__"
            | "__init_subclass__"
            | "__str__"
            | "__repr__"
            | "__format__"
            | "__eq__"
            | "__ne__"
            | "__lt__"
            | "__le__"
            | "__gt__"
            | "__ge__"
            | "__hash__"
            | "__dir__"
            | "__sizeof__"
            | "__reduce_ex__"
            | "__reduce__"
            | "__getstate__"
            | "__subclasshook__"
            | "__getattribute__"
            | "__setattr__"
            | "__delattr__"
    ) {
        return None;
    }
    class_own_lookup(object_class(), name)
}

/// Looks up `name` on `class` and its ancestors in C3 linearization order.
///
/// The linearization is computed at class creation; the iteration cap below is
/// defensive against a malformed heap object.
/// Version of every class namespace. Bumped whenever a class namespace can
/// change after creation (runtime attribute assignment/deletion, metaclass
/// reassignment, dataclass method installation, class construction) and after
/// each collection, because a freed class may be reallocated at the same
/// address. A cached lookup is only valid for the epoch it was filled in.
static CLASS_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Current class-lookup epoch: a memoised answer about a class is valid only
/// while this value is unchanged.
pub(crate) fn class_epoch() -> u64 {
    CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

/// Invalidates every cached class-attribute lookup.
pub(crate) fn bump_class_epoch() {
    CLASS_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

const HASH_IDENTITY_CACHE_SLOTS: usize = 64;

#[derive(Clone, Copy)]
struct HashIdentitySlot {
    epoch: u64,
    class: i64,
    identity: bool,
}

const EMPTY_HASH_IDENTITY_SLOT: HashIdentitySlot = HashIdentitySlot {
    epoch: 0,
    class: 0,
    identity: false,
};

thread_local! {
    static HASH_IDENTITY_CACHE: RefCell<[HashIdentitySlot; HASH_IDENTITY_CACHE_SLOTS]> =
        const { RefCell::new([EMPTY_HASH_IDENTITY_SLOT; HASH_IDENTITY_CACHE_SLOTS]) };
}

#[inline]
fn hash_identity_slot(class: i64) -> usize {
    let mixed = (class as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((mixed >> 58) as usize) & (HASH_IDENTITY_CACHE_SLOTS - 1)
}

fn compute_class_hash_is_identity(class: i64) -> bool {
    matches!(
        class_lookup(class, "__hash__"),
        Some(ClassEntry::Method(_, function))
            if function_native_name(function) == Some("__object_hash__")
    )
}

/// Whether `class` resolves `__hash__` to the default `object.__hash__`
/// identity slot rather than a user override or `__hash__ = None`.
///
/// Memoised per thread on `(class, class_epoch)`: runtime class changes and
/// every collection bump the epoch, so stale answers (including a reused class
/// address) are never observed.
pub(crate) fn class_hash_is_identity(class: i64) -> bool {
    let epoch = CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let index = hash_identity_slot(class);
    let cached = HASH_IDENTITY_CACHE.with(|cache| {
        let cache = cache.borrow();
        let slot = &cache[index];
        (slot.epoch == epoch && slot.class == class).then_some(slot.identity)
    });
    if let Some(identity) = cached {
        return identity;
    }
    let identity = compute_class_hash_is_identity(class);
    if CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == epoch {
        HASH_IDENTITY_CACHE.with(|cache| {
            cache.borrow_mut()[index] = HashIdentitySlot {
                epoch,
                class,
                identity,
            };
        });
    }
    identity
}

const LOOKUP_CACHE_SLOTS: usize = 4096;

struct LookupSlot {
    epoch: u64,
    class: i64,
    name: Box<str>,
    entry: Option<ClassEntry>,
}

thread_local! {
    static LOOKUP_CACHE: RefCell<Vec<LookupSlot>> = const { RefCell::new(Vec::new()) };
}

/// Looks up `name` through the MRO of `class` (see [`class_lookup_uncached`]),
/// memoising hits and misses per thread. Dunder probes (`__getattr__`,
/// `__set_name__`, ...) mostly miss, and every miss otherwise walks the whole
/// linearization taking one table lock per ancestor.
pub(crate) fn class_lookup(class: i64, name: &str) -> Option<ClassEntry> {
    use std::hash::Hasher as _;
    let epoch = CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let mut hasher = NameHasher(class as u64);
    hasher.write(name.as_bytes());
    let index = (hasher.finish() >> 20) as usize & (LOOKUP_CACHE_SLOTS - 1);
    let hit = LOOKUP_CACHE.with(|cache| {
        let cache = cache.borrow();
        let slot = cache.get(index)?;
        (slot.epoch == epoch && slot.class == class && &*slot.name == name).then_some(slot.entry)
    });
    if let Some(entry) = hit {
        return entry;
    }
    let entry = class_lookup_uncached(class, name);
    // The lookup itself may have bumped the epoch (lazy class setup); only
    // memoise results computed under the epoch that is still current.
    if CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == epoch {
        LOOKUP_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.is_empty() {
                cache.extend((0..LOOKUP_CACHE_SLOTS).map(|_| LookupSlot {
                    epoch: 0,
                    class: 0,
                    name: Box::from(""),
                    entry: None,
                }));
            }
            let slot = &mut cache[index];
            slot.epoch = epoch;
            slot.class = class;
            if &*slot.name != name {
                slot.name = Box::from(name);
            }
            slot.entry = entry;
        });
    }
    entry
}

fn class_lookup_uncached(class: i64, name: &str) -> Option<ClassEntry> {
    let state = as_class(class)?;
    if let Some(entry) = class_own_lookup(class, name) {
        return Some(entry);
    }
    if !state.mro.is_empty() {
        for &ancestor in &state.mro {
            if let Some(entry) = class_own_lookup(ancestor, name) {
                return Some(entry);
            }
        }
        return object_protocol_slot(name);
    }
    // Defensive fallback for a class built before `mro` was populated (only
    // possible through a malformed heap object): walk the primary base chain.
    let mut current = state.base;
    for _ in 0..1024 {
        if current == NONE {
            return object_protocol_slot(name);
        }
        if let Some(entry) = class_own_lookup(current, name) {
            return Some(entry);
        }
        current = as_class(current)?.base;
    }
    object_protocol_slot(name)
}

/// Class value in `class`'s linearization that owns `name`, if any.
///
/// Unlike [`class_lookup`], the caller learns which ancestor supplied the
/// entry; used to distinguish a metaclass's own `__new__` from the native
/// `type` default it inherits.
pub(crate) fn class_lookup_owner(class: i64, name: &str) -> Option<i64> {
    let state = as_class(class)?;
    // A name no ancestor defines (the common dunder probe) is answered from
    // the memoised lookup without walking the linearization again.
    class_lookup(class, name)?;
    if class_own_lookup(class, name).is_some() {
        return Some(class);
    }
    if let Some(owner) = state
        .mro
        .iter()
        .copied()
        .find(|&ancestor| class_own_lookup(ancestor, name).is_some())
    {
        return Some(owner);
    }
    // The protocol slots reported by [`class_lookup`] are owned by `object`.
    object_protocol_slot(name).map(|_| object_class())
}

/// Looks up `name` in the MRO of `class` after the position of `start`.
///
/// This is `super(start, instance).name` resolution: `None` when `start` is not
/// part of `class`'s linearization or no ancestor defines the name.
pub(crate) fn class_lookup_after(class: i64, start: i64, name: &str) -> Option<ClassEntry> {
    class_lookup_after_owner(class, start, name).map(|(_, entry)| entry)
}

/// [`class_lookup_after`] plus the class whose namespace supplied the entry.
///
/// The owner is the class whose body contains the method, which is what a
/// zero-argument `super()` inside that method must start after.
pub(crate) fn class_lookup_after_owner(
    class: i64,
    start: i64,
    name: &str,
) -> Option<(i64, ClassEntry)> {
    let state = as_class(class)?;
    let position = if class == start {
        0
    } else {
        state.mro.iter().position(|&ancestor| ancestor == start)? + 1
    };
    for &ancestor in &state.mro[position.min(state.mro.len())..] {
        if let Some(entry) = class_own_lookup(ancestor, name) {
            return Some((ancestor, entry));
        }
    }
    // `object` is the implicit ancestor of every class, including one declared
    // with no bases (`super().__setattr__` in `typing_extensions.sentinel`,
    // `super().__new__(cls)` in `numpy._globals._NoValueType`). A base-less
    // class records no ancestors, so its `super()` lookup must still reach the
    // `object` surface. Do not repeat `object` when it already sits in the
    // linearization (or is the receiver): CPython's `super()` starts after the
    // named class, and `object` has nothing after it.
    if class != object_class() && !state.mro.contains(&object_class()) {
        return object_protocol_slot(name).map(|entry| (object_class(), entry));
    }
    object_protocol_slot(name).map(|entry| (object_class(), entry))
}

/// Full C3 linearization of `class`, starting with the class itself.
///
/// A builtin type spelling (`int`, `list`, ...) names the same class as its
/// cached native class, so both spellings report the identical hierarchy.
/// Whether `test` holds for `class` or any ancestor on its MRO, without
/// materialising the MRO (the attribute-store hot path asks this per store).
pub(crate) fn class_mro_iter(class: i64, mut test: impl FnMut(i64) -> bool) -> bool {
    let class = builtin_type_class(class).unwrap_or(class);
    let Some(state) = as_class(class) else {
        return false;
    };
    test(class) || state.mro.iter().any(|&ancestor| test(ancestor))
}

pub(crate) fn class_mro(class: i64) -> Vec<i64> {
    let class = builtin_type_class(class).unwrap_or(class);
    let Some(state) = as_class(class) else {
        return Vec::new();
    };
    let mut mro = Vec::with_capacity(state.mro.len() + 1);
    mro.push(class);
    mro.extend_from_slice(&state.mro);
    mro
}

/// Reserved overlay key holding a metatype rebound by `Cls.__class__ = M`.
///
/// A class's metatype is fixed at creation for native classes, but CPython
/// lets a heap class be rebound (`Sentinel.__new__` does `v.__class__ = v` so
/// `type(sentinel) is sentinel`). The overlay stores the new metatype without
/// a mutable field on the frozen [`ClassState`]; the NUL prefix keeps the slot
/// out of every Python-visible attribute.
const ASSIGNED_METACLASS_ATTR: &str = "\u{0}hydro_assigned_metaclass";

/// `Cls.__class__ = metaclass`: rebinds the metatype of a heap class.
pub(crate) fn class_set_metaclass(class: i64, metaclass: i64) -> bool {
    let Some(state) = as_class(class) else {
        return false;
    };
    state
        .overlay
        .set_str(class, ASSIGNED_METACLASS_ATTR, metaclass);
    bump_class_epoch();
    true
}

/// Explicit metaclass of `class`, or `NONE` for the default `type` behaviour.
pub(crate) fn class_metaclass(class: i64) -> i64 {
    as_class(class)
        .map(|state| {
            state
                .overlay
                .get(ASSIGNED_METACLASS_ATTR)
                .unwrap_or(state.metaclass)
        })
        .unwrap_or(NONE)
}

/// Whether `subclass` is `ancestor` or derives from it through the C3 MRO.
///
/// Both operands accept the builtin type spelling (`int`) as well as the
/// cached native class it names.
pub(crate) fn is_subclass_of(subclass: i64, ancestor: i64) -> bool {
    let subclass = builtin_type_class(subclass).unwrap_or(subclass);
    let ancestor = builtin_type_class(ancestor).unwrap_or(ancestor);
    if as_class(subclass).is_none() {
        return false;
    }
    if subclass == ancestor {
        return true;
    }
    as_class(subclass)
        .map(|state| state.mro.contains(&ancestor))
        .unwrap_or(false)
}

/// Tag of the nearest native exception class in `class`'s ancestry.
///
/// A user class derived from `ValueError` reports `VALUE_ERROR`; a native
/// exception class reports its own tag. `None` for a plain class.
pub(crate) fn exception_tag_of_derived_class(class: i64) -> Option<u32> {
    if let Some(tag) = crate::exc::exception_tag_of_class(class) {
        return Some(tag);
    }
    let class = builtin_type_class(class).unwrap_or(class);
    as_class(class)?
        .mro
        .iter()
        .find_map(|&ancestor| crate::exc::exception_tag_of_class(ancestor))
}

/// Rebuilds an exception value with `data`, preserving the Python class
/// identity of a user-defined exception instance.
///
/// `raise` copies an exception payload when it records an implicit context;
/// this helper keeps the wrapper kind so `type`/`isinstance` do not degrade to
/// the native ancestor class.
pub(crate) fn exception_with_data(v: i64, data: ExcData) -> i64 {
    let Some(state) = as_exc_instance(v) else {
        return exception_new(data);
    };
    let class = state.class;
    // Re-raising copies the payload; the instance attribute table (including
    // attributes set by a user `__init__`) is carried over so the copied
    // exception is observationally the same object.
    let attributes = state.attrs.snapshot();
    let result = exc_instance_new(class, data);
    if let Some(attrs) = instance_attributes(result) {
        for (name, value) in attributes {
            attrs.set(result, name, value);
        }
    }
    result
}

/// Whether instances of `class` have a `__dict__` (true unless the class or an
/// ancestor declares `__slots__` without `"__dict__"`).
pub(crate) fn class_has_dict(class: i64) -> bool {
    let class = builtin_type_class(class).unwrap_or(class);
    let Some(state) = as_class(class) else {
        return false;
    };
    state.has_dict
        || state.mro.iter().any(|&ancestor| {
            as_class(ancestor)
                .map(|state| state.has_dict)
                .unwrap_or(true)
        })
}

/// Whether `class` (or an ancestor) allows attribute `name` on an instance.
///
/// A class without a `__slots__` declaration accepts any name. A slots-only
/// class accepts its own names, inherited slot names and any name the class
/// namespace defines (a class attribute, method or runtime assignment).
pub(crate) fn class_allows_attr(class: i64, name: &str) -> bool {
    let Some(state) = as_class(class) else {
        return true;
    };
    if state.has_dict {
        return true;
    }
    for ancestor in std::iter::once(class).chain(state.mro.iter().copied()) {
        let Some(current) = as_class(ancestor) else {
            continue;
        };
        if current.has_dict {
            return true;
        }
        if current.slots.iter().any(|slot| slot == name) {
            return true;
        }
        if current.attr(name).is_some()
            || current.method(name).is_some()
            || current.overlay.get(name).is_some()
        {
            return true;
        }
    }
    false
}

/// Stores a runtime class attribute (`Cls.name = value`).
///
/// Returns `false` when `class` is not a class object. The value is published
/// through the overlay's insertion barrier, so the collector sees the new edge.
pub(crate) fn class_set_attr(class: i64, name: String, value: i64) -> bool {
    let Some(state) = as_class(class) else {
        return false;
    };
    // A name that was deleted may be assigned again.
    {
        let mut deleted = state.lock_deleted();
        if let Some(position) = deleted
            .iter()
            .position(|existing| existing.as_str() == name)
        {
            deleted.remove(position);
        }
    }
    state.overlay.set(class, name, value);
    bump_class_epoch();
    true
}

/// Removes a runtime class attribute (`del Cls.name`).
///
/// A name from the frozen class body is tombstoned; an overlay name is removed
/// from the overlay. Returns `false` when the class has no such attribute.
pub(crate) fn class_delete_attr(class: i64, name: &str) -> bool {
    let Some(state) = as_class(class) else {
        return false;
    };
    bump_class_epoch();
    if state.overlay.remove(name).is_some() {
        return true;
    }
    if state.attr(name).is_some() || state.method(name).is_some() {
        state
            .has_deleted
            .store(true, std::sync::atomic::Ordering::Release);
        let mut deleted = state.lock_deleted();
        if !deleted.iter().any(|existing| existing.as_str() == name) {
            deleted.push(name.to_string());
        }
        return true;
    }
    false
}

/// One ordered name list for a class body's frozen namespace.
///
/// The compiler hands the runtime the frozen attribute table and the method
/// table separately; each keeps its own source order. This merges them into
/// the single order both consumers use, resolving a name that appears in both
/// tables in favour of the attribute the class statement inserted last.
fn class_definition_order(
    methods: &[(String, i64, MethodKind)],
    attrs: &[(String, i64)],
) -> Vec<String> {
    let mut order: Vec<String> = Vec::with_capacity(methods.len() + attrs.len());
    // Large generated classes (e.g. a 150k-field `namedtuple`) make the naive
    // linear membership test quadratic; a set keeps creation linear.
    let mut seen: HashSet<&str> = HashSet::with_capacity(methods.len() + attrs.len());
    for (name, _) in attrs {
        if seen.insert(name.as_str()) {
            order.push(name.clone());
        }
    }
    for (name, _, _) in methods {
        if seen.insert(name.as_str()) {
            order.push(name.clone());
        }
    }
    order
}

/// Value the frozen namespace publishes for `name`: the attribute table wins
/// over the method table because the class statement inserts it last.
fn class_body_value(
    name: &str,
    methods: &[(String, i64, MethodKind)],
    attrs: &[(String, i64)],
) -> Option<i64> {
    if let Some((_, value)) = attrs.iter().find(|(existing, _)| existing == name) {
        return Some(*value);
    }
    methods
        .iter()
        .find(|(existing, _, _)| existing == name)
        .map(|(_, function, _)| *function)
}

/// Snapshot of a class namespace for `Cls.__dict__`/`vars(Cls)`.
///
/// Returns `(name, value)` pairs in definition order: the frozen body
/// namespace first, then runtime assignments, with deleted names removed. The
/// snapshot owns its names, so the caller may allocate afterwards. The frozen
/// part iterates [`ClassState::definition_order`], the same list the metaclass
/// namespace is built from, so the two views agree.
pub(crate) fn class_namespace(class: i64) -> Vec<(String, i64)> {
    let Some(state) = as_class(class) else {
        return Vec::new();
    };
    let deleted = state.lock_deleted().clone();
    let mut pairs: Vec<(String, i64)> = Vec::with_capacity(state.definition_order.len());
    let mut push = |name: &str, value: i64| {
        if deleted.iter().any(|existing| existing.as_str() == name) {
            return;
        }
        if let Some(position) = pairs.iter().position(|(existing, _)| existing == name) {
            pairs[position].1 = value;
        } else {
            pairs.push((name.to_string(), value));
        }
    };
    for name in &state.definition_order {
        // `__classcell__` is dropped from the frozen namespace `type.__new__`
        // stores, so a name in the publication order may no longer resolve.
        if let Some(value) = state.attr(name) {
            push(name, value);
        } else if let Some((_, function)) = state.method(name) {
            push(name, function);
        }
    }
    for (name, value) in state.overlay.snapshot() {
        push(&name, value);
    }
    pairs
}

/// Class-namespace entries of `class` in publication order.
///
/// Like [`class_namespace`], but preserves each entry's binding kind so a
/// caller can materialize a `property` descriptor where `class.__dict__` would
/// expose the raw getter function.
pub(crate) fn class_namespace_entries(class: i64) -> Vec<(String, ClassEntry)> {
    let Some(state) = as_class(class) else {
        return Vec::new();
    };
    let deleted = state.lock_deleted().clone();
    let mut pairs: Vec<(String, ClassEntry)> = Vec::with_capacity(state.definition_order.len());
    let mut push = |name: &str, entry: ClassEntry| {
        if deleted.iter().any(|existing| existing.as_str() == name) {
            return;
        }
        if let Some(position) = pairs.iter().position(|(existing, _)| existing == name) {
            pairs[position].1 = entry;
        } else {
            pairs.push((name.to_string(), entry));
        }
    };
    for name in &state.definition_order {
        if let Some(value) = state.attr(name) {
            push(name, ClassEntry::Attr(value));
        } else if let Some((kind, function)) = state.method(name) {
            push(name, ClassEntry::Method(kind, function));
        }
    }
    for (name, value) in state.overlay.snapshot() {
        push(&name, ClassEntry::Attr(value));
    }
    pairs
}

/// Looks up `name` on `class` and its bases, returning its binding kind and
/// method value. Attributes of the same name are ignored.
pub(crate) fn class_member(class: i64, name: &str) -> Option<(MethodKind, i64)> {
    match class_lookup(class, name)? {
        ClassEntry::Method(kind, function) => Some((kind, function)),
        ClassEntry::Attr(_) => None,
    }
}

/// Looks up `name` on `class` and its bases, returning the method value
/// regardless of its binding kind.
pub(crate) fn class_method(class: i64, name: &str) -> Option<i64> {
    class_member(class, name).map(|(_, function)| function)
}

/// The callable a class-namespace value stands for when it is a
/// `classmethod`/`staticmethod` descriptor.
///
/// `object.__new__` and `object.__init__` are compared by identity against the
/// entries a namespace declares, so a class that stores the slot as
/// `__new__ = staticmethod(object.__new__)` must resolve to the same function.
fn descriptor_target(item: i64) -> i64 {
    match as_descriptor(item) {
        Some(state)
            if matches!(
                state.kind,
                DescriptorKind::Classmethod | DescriptorKind::Staticmethod
            ) =>
        {
            state.target
        }
        _ => item,
    }
}

/// Whether `class` resolves `__new__` to anything but `object.__new__`.
///
/// This is CPython's `tp_new != object_new` slot test: the slot is inherited,
/// so a base class's `__new__` counts, and every native allocator that is *not*
/// `object.__new__` (`dict.__new__`, `int.__new__`, ...) counts as custom. The
/// answer decides whether `object.__init__` tolerates extra arguments.
/// Whether a user class derives from a native builtin type.
///
/// CPython's builtin types provide real `tp_new`/`tp_init` slots, so a user
/// subclass inherits a non-`object` allocator and initializer.
pub(crate) fn class_has_native_base(class: i64) -> bool {
    if is_cached_type_class(class) {
        return false;
    }
    let Some(state) = as_class(class) else {
        return false;
    };
    state.mro.iter().any(|&ancestor| {
        matches!(
            class_display_name(ancestor),
            Some(
                "list"
                    | "tuple"
                    | "set"
                    | "frozenset"
                    | "dict"
                    | "bytearray"
                    | "bytes"
                    | "str"
                    | "int"
                    | "float"
                    | "complex"
                    | "bool"
            )
        )
    })
}

pub(crate) fn class_has_custom_new(class: i64) -> bool {
    let Some(entry) = class_lookup(class, "__new__") else {
        // No `__new__` anywhere in the MRO: a bare class body still allocates
        // through the default path.
        return false;
    };
    let function = match entry {
        ClassEntry::Method(_, function) => function,
        ClassEntry::Attr(item) => descriptor_target(item),
    };
    !is_object_new(function)
}

/// The function value `class` resolves `__new__`/`__init__` to, following the
/// base chain (and the implicit `object` fallback of a base-less class).
fn class_slot_function(class: i64, name: &str) -> Option<i64> {
    match class_lookup(class, name)? {
        ClassEntry::Method(_, function) => Some(function),
        ClassEntry::Attr(item) => Some(descriptor_target(item)),
    }
}

thread_local! {
    /// `(heap generation, class epoch, object, __new__, __init__)`: every class
    /// instantiation and attribute store compares against these, and resolving
    /// `object` through the native-class cache each time cost a hash, a
    /// registry check and a root registration per call.
    static OBJECT_SLOTS: std::cell::Cell<ObjectSlots> =
        const { std::cell::Cell::new(ObjectSlots { generation: 0, epoch: 0, class: 0, new: None, init: None }) };
}

#[derive(Clone, Copy)]
struct ObjectSlots {
    generation: u64,
    epoch: u64,
    class: i64,
    new: Option<i64>,
    init: Option<i64>,
}

fn object_slots() -> ObjectSlots {
    let generation = crate::heap::generation();
    let epoch = CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let cached = OBJECT_SLOTS.with(|slots| slots.get());
    if cached.generation == generation && cached.epoch == epoch && cached.class != 0 {
        return cached;
    }
    let class = object_class();
    let fresh = ObjectSlots {
        generation,
        epoch,
        class,
        new: class_slot_function(class, "__new__"),
        init: class_slot_function(class, "__init__"),
    };
    // Resolving can allocate and bump the epoch; only a stable read is cached.
    if CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == epoch && !crate::heap::is_shared()
    {
        OBJECT_SLOTS.with(|slots| slots.set(fresh));
    }
    fresh
}

/// Whether `function` is `object.__new__` (CPython's `tp_new == object_new`).
pub(crate) fn is_object_new(function: i64) -> bool {
    object_slots().new == Some(function)
}

/// Whether `function` is `object.__init__` (CPython's
/// `tp_init == object_init`).
pub(crate) fn is_object_init(function: i64) -> bool {
    object_slots().init == Some(function)
}

/// Whether `class` resolves `__init__` to anything but `object.__init__`
/// (CPython's `tp_init != object_init`).
pub(crate) fn class_has_custom_init(class: i64) -> bool {
    let Some(entry) = class_lookup(class, "__init__") else {
        return false;
    };
    let function = match entry {
        ClassEntry::Method(_, function) => function,
        ClassEntry::Attr(item) => descriptor_target(item),
    };
    !is_object_init(function)
}

/// The callable this class's *own* namespace defines for `name`, with
/// `classmethod`/`staticmethod` wrappers removed.
///
/// Used to confirm that a name resolved along the MRO came from the class that
/// owns it, so method dispatch can record the correct defining class.
pub(crate) fn class_own_function(class: i64, name: &str) -> Option<i64> {
    match class_own_lookup(class, name)? {
        ClassEntry::Method(_, function) => Some(function),
        ClassEntry::Attr(item) => Some(descriptor_target(item)),
    }
}

/// The class in `owner`'s MRO whose own namespace defines `method` as
/// `function`, memoised on the function metadata and invalidated by
/// [`class_epoch`]. Returns `None` for non-function values.
pub(crate) fn function_defining_class(function: i64, owner: i64, method: &str) -> Option<i64> {
    let func = as_function(function)?;
    let epoch = class_epoch();
    {
        let state = func.metadata.lock();
        if let Some(cache) = state.defining_class.as_ref() {
            if cache.epoch == epoch && cache.owner == owner && cache.method == method {
                return cache.class;
            }
        }
    }
    let computed = class_lookup_owner(owner, method)
        .filter(|&candidate| class_own_function(candidate, method) == Some(function));
    let mut state = func.metadata.lock();
    if class_epoch() == epoch {
        state.defining_class = Some(Box::new(DefiningClassCache {
            epoch,
            owner,
            method: method.to_string(),
            class: computed,
        }));
    }
    computed
}

/// The live `instance.__dict__` mapping, materialised on first use.
///
/// Attribute reads and writes go through the same mapping afterwards, so
/// `obj.__dict__` is the instance dictionary instead of a snapshot. Reserved
/// runtime attributes stay in the table and never enter the mapping.
pub(crate) fn instance_dict(instance: i64) -> Option<i64> {
    let attrs = instance_attributes(instance)?;
    attrs.ensure_live_dict(instance)
}

/// Replaces `instance.__dict__` with `mapping` (`obj.__dict__ = mapping`).
///
/// The mapping itself becomes the live dictionary, matching CPython identity;
/// reserved runtime attributes are preserved.
pub(crate) fn instance_set_dict(instance: i64, mapping: i64) -> bool {
    let Some(attrs) = instance_attributes(instance) else {
        return false;
    };
    if dict_data(mapping).is_none() {
        return false;
    }
    attrs.adopt_live_dict(instance, mapping);
    true
}

/// `del obj.__dict__`: detaches the instance's live mapping (and its visible
/// entries) while keeping reserved runtime attributes. A later
/// [`instance_dict`] call lazily materialises a fresh empty mapping.
///
/// Returns `false` when `instance` has no instance attribute table.
pub(crate) fn instance_delete_dict(instance: i64) -> bool {
    let Some(attrs) = instance_attributes(instance) else {
        return false;
    };
    attrs.delete_live_dict();
    true
}

#[inline]
pub(crate) fn instance_attr(instance: i64, name: &str) -> Option<i64> {
    instance_attributes(instance)?.get(name)
}

/// Stores an instance data attribute, preserving its first insertion position.
pub(crate) fn instance_setattr(instance: i64, name: String, value: i64) {
    instance_setattr_str(instance, &name, value);
}

/// [`instance_setattr`] taking a borrowed attribute name.
#[inline]
pub(crate) fn instance_setattr_str(instance: i64, name: &str, value: i64) {
    if let Some(attrs) = instance_attributes(instance) {
        attrs.set_str(instance, name, value);
    }
}

/// Removes an instance data attribute, returning its previous value.
pub(crate) fn instance_remove_attr(instance: i64, name: &str) -> Option<i64> {
    instance_attributes(instance)?.remove(name)
}

/// Installs the native scalar payload of a builtin-subclass instance.
pub(crate) fn instance_set_scalar_payload(instance: i64, payload: i64) {
    instance_setattr_str(instance, SCALAR_PAYLOAD_ATTR, payload);
}

/// Installs the native container payload of a builtin-container subclass
/// instance (`class T(tuple)`, `class L(list)`, ...).
///
/// The payload is the real builtin value the instance owns, so
/// `tuple.__new__(T, (1, 2))` produces a `T` that `len`, indexing, iteration,
/// comparison and `tuple.__new__` see as that tuple while `type(x)`,
/// `isinstance` and attribute lookup stay `T`.
pub(crate) fn instance_set_container_payload(instance: i64, payload: i64) {
    instance_setattr_str(instance, CONTAINER_PAYLOAD_ATTR, payload);
}

/// Native container payload of a builtin-container subclass instance.
///
/// The payload lives in a reserved NUL-prefixed instance attribute, invisible
/// to `__dict__` and traced by the collector like any other instance edge.
/// `None` for every value that does not carry one.
pub(crate) fn container_payload(v: i64) -> Option<i64> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only
    // unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_INSTANCE {
        return None;
    }
    instance_attr(v, CONTAINER_PAYLOAD_ATTR)
}

/// Container payload of `v` when it is a builtin-container subclass instance
/// whose payload is a heap object of `kind`.
///
/// Validating the payload kind keeps the `as_*` views total: a malformed or
/// reassigned reserved attribute can never make one container view hand out
/// another container's memory.
fn container_payload_of(v: i64, kind: u32) -> Option<i64> {
    let payload = container_payload(v)?;
    if !is_heap(payload) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only
    // unreachable objects).
    let obj = unsafe { as_obj(payload) }?;
    (obj.kind == kind).then_some(payload)
}

/// The native scalar builtin `class` derives from, if any.
///
/// The nearest marked native scalar ancestor decides, so `class B(bool)` is a
/// `bool` even though `bool` itself derives from the native `int` class. The
/// result names the constructor that supplies a subclass instance's payload.
pub(crate) fn native_scalar_base(class: i64) -> Option<(&'static str, i64)> {
    let state = as_class(class)?;
    for ancestor in std::iter::once(class).chain(state.mro.iter().copied()) {
        let Some(state) = as_class(ancestor) else {
            continue;
        };
        if state.own_markers & CLASS_MARKER_SCALAR == 0 {
            continue;
        }
        return match state.name.as_str() {
            name @ ("bool" | "int" | "float" | "str" | "bytes" | "complex") => {
                Some((name, ancestor))
            }
            _ => None,
        };
    }
    None
}

/// Name of a native function body (`None` for every other callable).
pub(crate) fn function_native_name(function: i64) -> Option<&'static str> {
    match &as_function(function)?.body {
        FunctionBody::Native { name, .. } => Some(*name),
        _ => None,
    }
}

/// `dataclasses.replace(obj, **changes)`: shallow copy of `instance`'s
/// attribute table into a fresh instance of the same class.
///
/// Attributes keep their insertion order; each `(name, value)` in `changes`
/// overwrites the copied slot or is appended when the name is new. Names are
/// not validated against the class's declared dataclass fields: the frontend
/// expands `@dataclass` and the runtime keeps no field metadata, so an
/// unknown name is added as an ordinary attribute (CPython would raise
/// `TypeError`).
///
/// Every copied and replaced value is installed through
/// [`instance_setattr`], which publishes the insertion barrier for the new
/// instance, so a concurrent marker cannot miss a copied child.
///
/// Returns `None` when `instance` is not a class instance.
pub(crate) fn instance_replace(instance: i64, changes: Vec<(String, i64)>) -> Option<i64> {
    let state = as_instance(instance)?;
    let class = state.class;
    // Snapshot before allocating: `instance_new` can collect, and the pairs
    // are owned Rust data afterwards.
    let pairs = state.attrs.snapshot();
    let copy = instance_new(class);
    for (name, value) in pairs {
        instance_setattr(copy, name, value);
    }
    for (name, value) in changes {
        instance_setattr(copy, name, value);
    }
    Some(copy)
}

/// Guarded kind checks: `None` for every non-heap value and for heap objects
/// of a different kind, so a malformed or mistyped value is never
/// dereferenced as a container.
#[inline]
pub(crate) fn as_list(v: i64) -> Option<&'static [i64]> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind == KIND_LIST {
        // SAFETY: the allocator installed a `Vec<i64>` payload for this kind.
        return Some(unsafe { (*(obj.data as *const Vec<i64>)).as_slice() });
    }
    // A builtin-container subclass instance (`class L(list)`) owns a real
    // list as its payload; its contents are that list's.
    container_payload_of(v, KIND_LIST).and_then(as_list)
}

/// The raw indexed payload of a dict (or of a mapping instance).
///
/// Never compacts tombstones; callers that need a dense slice go through
/// [`as_dict_data`] or [`as_dict`].
#[inline]
pub(crate) fn dict_data(v: i64) -> Option<&'static DictData> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind == KIND_DICT {
        // SAFETY: the allocator installed a `DictData` payload for this kind.
        return match obj.data_ref() {
            ObjDataRef::Dict(data) => Some(data),
            _ => None,
        };
    }
    if obj.kind == KIND_INSTANCE {
        // A mapping instance such as `os.environ` (`os._Environ`) carries its
        // backing dict as a hidden attribute; the mapping protocol and the
        // environment helpers read the live entries through it.
        let storage = instance_attr(v, MAPPING_STORAGE_ATTR)?;
        return dict_data(storage);
    }
    None
}

/// Borrows a dict's payload (entries plus key index), compacting tombstones
/// so the returned backing entries are dense.
#[inline]
pub(crate) fn as_dict_data(v: i64) -> Option<&'static DictData> {
    let data = dict_data(v)?;
    if data.has_tombstones() {
        // Readers need a dense backing slice; tombstones are compacted under
        // the graph lock so a concurrent mutator cannot race the rewrite.
        let _graph = crate::heap::graph_lock();
        // SAFETY: rooted object; payload is a `DictData`; graph lock held.
        unsafe { (*(data as *const DictData as *mut DictData)).compact() };
    }
    Some(data)
}

/// Hidden instance attribute that stores a mapping instance's backing dict.
pub(crate) const MAPPING_STORAGE_ATTR: &str = "\u{0}mapping";

pub(crate) fn as_dict(v: i64) -> Option<&'static [(i64, i64)]> {
    as_dict_data(v).map(|dict| dict.entries())
}

#[inline]
pub(crate) fn as_tuple(v: i64) -> Option<&'static [i64]> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind == KIND_TUPLE {
        // SAFETY: the allocator installed a `Vec<i64>` payload for this kind.
        return Some(unsafe { (*(obj.data as *const Vec<i64>)).as_slice() });
    }
    // `class T(tuple)` (unittest.mock's `_Call`): the instance behaves as
    // the tuple it carries, exactly like CPython's `tuple` subtype.
    container_payload_of(v, KIND_TUPLE).and_then(as_tuple)
}

pub(crate) fn as_set(v: i64) -> Option<&'static [i64]> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_SET {
        // A `set`/`frozenset` subclass instance behaves as the set it carries.
        return container_payload_of(v, KIND_SET).and_then(as_set);
    }
    // SAFETY: the allocator installed a `SetData` payload for this kind.
    // Readers need a dense backing slice; tombstones are compacted under the
    // graph lock so a concurrent mutator cannot race the rewrite.
    let data = obj.data as *mut SetData;
    if unsafe { (*data).has_tombstones() } {
        let _graph = crate::heap::graph_lock();
        // SAFETY: rooted object; payload is a `SetData`; graph lock held.
        unsafe { (*data).compact() };
    }
    Some(unsafe { (*data).items() })
}

/// The indexed payload of a set (or of a `set`/`frozenset` subclass instance).
pub(crate) fn set_data(v: i64) -> Option<&'static SetData> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_SET {
        return container_payload_of(v, KIND_SET).and_then(set_data);
    }
    match obj.data_ref() {
        ObjDataRef::Set(data) => Some(data),
        _ => None,
    }
}

/// Whether `class` is the native `frozenset` class or derives from it.
fn class_is_frozen_set(class: i64) -> bool {
    if let Some(state) = as_class(class) {
        return state.marker_bits & CLASS_MARKER_FROZENSET != 0;
    }
    let class = builtin_type_class(class).unwrap_or(class);
    class_has_marker(class, CLASS_MARKER_FROZENSET)
}

/// Whether `v` is a frozen set: the native `frozenset` itself or a subclass
/// instance.
///
/// Hydro stores a frozenset as a `frozenset`-class instance whose reserved
/// container payload is the ordinary set holding the elements. The class
/// distinguishes it from `set`, so both share one traced payload shape while
/// only the frozen form is hashable and immutable.
#[inline]
pub(crate) fn is_frozen_set(v: i64) -> bool {
    as_instance(v).is_some_and(|state| class_is_frozen_set(state.class))
}

/// Whether `v` is the native `frozenset` itself, excluding subclasses.
#[inline]
pub(crate) fn is_exact_frozenset(v: i64) -> bool {
    as_instance(v).is_some_and(|state| {
        as_class(state.class).is_some_and(|class| class.own_markers & CLASS_MARKER_FROZENSET != 0)
    })
}

/// Whether `v` is a mutable `set` (including a `set` subclass instance).
pub(crate) fn is_plain_set(v: i64) -> bool {
    set_data(v).is_some() && !is_frozen_set(v)
}

/// The set payload a frozenset instance owns, for callers that need the
/// underlying storage object (a builtin-container subclass keeps this value
/// rather than nesting the frozenset).
pub(crate) fn frozen_set_storage(v: i64) -> Option<i64> {
    if !is_frozen_set(v) {
        return None;
    }
    container_payload_of(v, KIND_SET)
}

/// Elements of a frozen set under the normal set view.
pub(crate) fn as_frozenset(v: i64) -> Option<&'static [i64]> {
    if !is_frozen_set(v) {
        return None;
    }
    container_payload_of(v, KIND_SET).and_then(as_set)
}

/// Returns `(start, stop, step)` for a range whose bounds fit `i64`.
///
/// This is the allocation-free fast path. A big range returns `None`; use
/// [`range_bounds`] for the exact view of every range.
#[inline]
pub(crate) fn as_range(v: i64) -> Option<(i64, i64, i64)> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_RANGE {
        return None;
    }
    // SAFETY: the allocator installed a `RangeData` payload for this kind.
    let data = unsafe { &*(obj.data as *const RangeData) };
    match &data.exact {
        None => Some((data.start, data.stop, data.step)),
        Some(_) => None,
    }
}

/// The exact bounds of a range object, or `None` for any other value.
///
/// A big range clones its three `BigInt`s, so callers that can use the `i64`
/// fast path check [`as_range`] first; everything whose result is observable
/// (length, indexing, slicing, membership, equality, repr, iteration) must use
/// this view.
pub(crate) fn range_bounds(v: i64) -> Option<RangeBounds> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_RANGE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Range { data } => Some(data.bounds()),
        _ => None,
    }
}

pub(crate) fn as_function(v: i64) -> Option<&'static FunctionObj> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_FUNCTION {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Function(function) => Some(function),
        _ => None,
    }
}

/// Whether `v` is a function value that binds like a Python-level function
/// when stored in a class namespace.
///
/// Builtin type spellings (`tuple`, `int`, ...) are function values in the
/// runtime but denote CPython `type` objects: storing one in a class namespace
/// must leave it unbound (`class C: to_tuple = tuple` gives `C().to_tuple` the
/// type itself, not a bound method). Every other function value — including
/// plain builtins such as `len` — keeps the ordinary method binding.
pub(crate) fn is_python_function(v: i64) -> bool {
    as_function(v).is_some() && builtin_type_token(v).is_none()
}

/// Returns the shim handle of an extension-module function value.
pub(crate) fn as_ext_function(v: i64) -> Option<&'static ExtFunctionState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_EXT_FUNCTION {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::ExtFunction(state) => Some(state),
        _ => None,
    }
}

/// Allocates an opaque extension object/type handle.
///
/// `object` must be a reference owned by the caller: this function takes
/// ownership of it and releases it when the collector drops the heap object.
pub(crate) fn ext_object_new(object: *mut crate::capi::ShimObject, type_name: String) -> i64 {
    alloc(
        KIND_EXT_OBJECT,
        ObjData::ExtObject(ExtObjectData { object, type_name }),
    )
}

/// Borrows the payload of an opaque extension handle.
pub(crate) fn as_ext_object(v: i64) -> Option<&'static ExtObjectData> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted/immutable (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_EXT_OBJECT {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::ExtObject(state) => Some(state),
        _ => None,
    }
}

/// True when `v` is an opaque extension handle.
pub(crate) fn is_ext_object(v: i64) -> bool {
    as_ext_object(v).is_some()
}

/// Extension pointer behind an opaque handle.
pub(crate) fn ext_object_pointer(v: i64) -> Option<*mut crate::capi::ShimObject> {
    as_ext_object(v).map(|state| state.object)
}

/// Python type name of an opaque extension handle, e.g.
/// `"pydantic_core._pydantic_core.ValidationError"`.
pub(crate) fn ext_object_type_name(v: i64) -> Option<&'static str> {
    as_ext_object(v).map(|state| state.type_name.as_str())
}

/// `str()` delegated to an opaque extension handle.
pub(crate) fn ext_object_str(v: i64) -> String {
    match as_ext_object(v) {
        Some(state) => crate::capi::object_str(state.object),
        None => String::new(),
    }
}

/// True when `v` is an opaque extension handle whose type is an exception.
pub(crate) fn is_ext_exception(v: i64) -> bool {
    match as_ext_object(v) {
        Some(state) => crate::capi::object_is_exception(state.object),
        None => false,
    }
}

/// Compares two values where at least one is an opaque extension handle.
///
/// Two handles use the extension's rich comparison (pointer identity when the
/// type declares none or returns `NotImplemented`). A handle compared with a
/// Hydro value converts the other operand and asks the extension; a conversion
/// failure is simply "not equal". A raised extension error is surfaced as a
/// Hydro exception.
pub(crate) fn ext_object_equals(a: i64, b: i64) -> bool {
    let left = ext_object_pointer(a);
    let right = ext_object_pointer(b);
    match (left, right) {
        (Some(left), Some(right)) => match crate::capi::objects_equal(left, right) {
            Ok(equal) => equal,
            Err(message) => {
                crate::modules::extension::raised_error(&message);
                false
            }
        },
        (Some(object), None) => ext_object_equals_value(object, b),
        (None, Some(object)) => ext_object_equals_value(object, a),
        (None, None) => false,
    }
}

/// `handle == value` for a non-handle operand.
fn ext_object_equals_value(object: *mut crate::capi::ShimObject, other: i64) -> bool {
    let Ok(shim) = crate::modules::extension::value_to_shim(other) else {
        return false;
    };
    let value = crate::capi::value_object(shim);
    let result = crate::capi::objects_equal(object, value);
    crate::capi::dec_ref(value);
    match result {
        Ok(equal) => equal,
        Err(message) => {
            crate::modules::extension::raised_error(&message);
            false
        }
    }
}

/// `is` for opaque extension handles: identity of the underlying pointer.
pub(crate) fn ext_objects_identical(a: i64, b: i64) -> Option<bool> {
    let left = ext_object_pointer(a)?;
    let right = ext_object_pointer(b)?;
    Some(left == right)
}

/// Allocates an opaque pointer capsule.
///
/// `ptr` is owned by the extension and is never dereferenced or freed by Hydro;
/// capsules carry no Hydro children and have no destructor.
pub(crate) fn capsule_new(ptr: usize, name: Option<String>) -> i64 {
    alloc(KIND_CAPSULE, ObjData::Capsule { ptr, name })
}

/// Returns a capsule's pointer and name, or `None` for other values.
pub(crate) fn as_capsule(v: i64) -> Option<(usize, Option<&'static str>)> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_CAPSULE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Capsule { ptr, name } => Some((ptr, name.map(String::as_str))),
        _ => None,
    }
}

/// Returns the shared state of a `_thread` lock object. The returned handle is
/// usable from any thread; its internal `Mutex`/`Condvar` do the
/// synchronisation, so no heap lock is involved.
pub(crate) fn as_lock(v: i64) -> Option<&'static LockState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted, payload shared through a `Mutex`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_LOCK {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Lock(lock) => Some(lock),
        _ => None,
    }
}

/// Returns the state of a `threading.Thread` object.
pub(crate) fn as_thread(v: i64) -> Option<&'static ThreadState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted and shared through atomics/mutexes.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_THREAD {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Thread(thread) => Some(thread),
        _ => None,
    }
}

/// Returns the state of a `threading.Event` object.
pub(crate) fn as_event(v: i64) -> Option<&'static EventState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_EVENT {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Event(event) => Some(event),
        _ => None,
    }
}

/// Returns the state of a `queue.Queue` object.
pub(crate) fn as_queue(v: i64) -> Option<&'static QueueState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_QUEUE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Queue(queue) => Some(queue),
        _ => None,
    }
}

/// Returns the state of a `multiprocessing.Process` object.
pub(crate) fn as_process(v: i64) -> Option<&'static ProcessState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_PROCESS {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Process(process) => Some(process),
        _ => None,
    }
}

/// Returns the state of a `multiprocessing.Queue` object.
pub(crate) fn as_mp_queue(v: i64) -> Option<&'static MpQueueState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_MPQUEUE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::MpQueue(queue) => Some(queue),
        _ => None,
    }
}

/// Returns the state of a `multiprocessing.Pool` object.
pub(crate) fn as_pool(v: i64) -> Option<&'static PoolState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_POOL {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Pool(pool) => Some(pool),
        _ => None,
    }
}

/// Returns the state of a text file object (`io.open`).
pub(crate) fn as_file(v: i64) -> Option<&'static FileState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_FILE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::File(file) => Some(file),
        _ => None,
    }
}

/// Returns the state of a `csv.reader`/`csv.DictReader` object.
pub(crate) fn as_csv_reader(v: i64) -> Option<&'static CsvReaderState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_CSVREADER {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::CsvReader(reader) => Some(reader),
        _ => None,
    }
}

/// Returns the state of a `csv.writer`/`csv.DictWriter` object.
pub(crate) fn as_csv_writer(v: i64) -> Option<&'static CsvWriterState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: see `as_thread`.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_CSVWRITER {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::CsvWriter(writer) => Some(writer),
        _ => None,
    }
}

pub(crate) fn as_iter(v: i64) -> Option<&'static IterState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_ITER {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Iter(state) => Some(state.as_ref()),
        _ => None,
    }
}

/// Borrows the fiber state behind a generator/coroutine object.
pub(crate) fn as_fiber(v: i64) -> Option<&'static crate::fiber::FiberState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_FIBER {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Fiber(state) => Some(state.as_ref()),
        _ => None,
    }
}

/// Borrows the frame activation record behind a frame object.
pub(crate) fn as_frame(v: i64) -> Option<&'static FrameState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_FRAME {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Frame(state) => Some(state),
        _ => None,
    }
}

/// Borrows the immutable metadata behind a code object.
pub(crate) fn as_code(v: i64) -> Option<&'static CodeState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_CODE {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Code(state) => Some(state),
        _ => None,
    }
}

/// Exclusive access to a fiber's state. Used by the driver and the iterator
/// integration; the fiber is owned by the executing program.
pub(crate) fn fiber_state_mut(v: i64) -> Option<&'static mut crate::fiber::FiberState> {
    if !is_heap(v) || (v & !TAG_MASK) == 0 {
        return None;
    }
    // SAFETY: heap tag checked above; the fiber is rooted by its caller.
    let obj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_FIBER {
        return None;
    }
    match obj.data_mut() {
        ObjDataMut::Fiber(state) => Some(state.as_mut()),
        _ => None,
    }
}

/// Raw address of a fiber payload, or `None` for non-fiber values.
pub(crate) fn fiber_raw(v: i64) -> Option<*mut crate::fiber::FiberState> {
    fiber_state_mut(v).map(|state| state as *mut crate::fiber::FiberState)
}

/// Exclusive, graph-locked access to a container payload.
///
/// The guard holds the collector's graph lock for the whole borrow: container
/// mutators and the concurrent marker are serialised by it, so the marker
/// never observes a half-updated payload. Callers that insert a new child
/// value publish an insertion barrier ([`crate::heap::write_barrier_edge`])
/// while the guard is still held, so the edge cannot race with the marker's
/// black transition; the guard itself only releases the graph lock on drop.
///
/// Rules for callers: no Hydro heap allocation, no safepoint and no user code
/// while the guard is alive. A collection started by this thread would
/// otherwise wait for a graph lock this thread still holds.
pub(crate) struct ContainerGuard<T: 'static> {
    /// Raw pointer to the payload. Stored untagged so the guard can also
    /// retain the owning header for the list-fast-view refresh in `Drop`
    /// without holding two aliasing `&mut` references to the same object.
    data: *mut T,
    /// Insertion barriers are published by the mutation site while this guard
    /// is alive. Once the shared heap can be marked concurrently the graph
    /// lock serialises the payload; in local (single-threaded) mode it is
    /// skipped because the only collector runs on this same thread.
    _graph: GraphGuard,
    /// Header whose cached list fast-view must be refreshed when this guard
    /// releases a `Vec<i64>` payload. Null for every other payload kind.
    list_owner: *mut HydroObj,
}

/// Graph-lock variant held by a container guard.
pub(crate) enum GraphGuard {
    /// Local heap: the only collector runs on this thread.
    Local,
    /// Shared heap: a concurrent marker may inspect the payload.
    Shared {
        /// Reentrant graph lock; see [`crate::heap::graph_lock`].
        _lock: crate::heap::GraphLockGuard,
    },
}

impl<T> ContainerGuard<T> {
    fn new(data: &'static mut T, graph: GraphGuard) -> ContainerGuard<T> {
        ContainerGuard {
            data: data as *mut T,
            _graph: graph,
            list_owner: ptr::null_mut(),
        }
    }

    fn new_list(data: *mut T, graph: GraphGuard, owner: *mut HydroObj) -> ContainerGuard<T> {
        ContainerGuard {
            data,
            _graph: graph,
            list_owner: owner,
        }
    }
}

impl<T: 'static> Drop for ContainerGuard<T> {
    fn drop(&mut self) {
        if !self.list_owner.is_null() {
            // SAFETY: only `list_items_mut` sets `list_owner`, and it always
            // creates `ContainerGuard<Vec<i64>>`.
            if unsafe { (*self.list_owner).kind } != KIND_LIST {
                return;
            }
            let items = self.data as *const Vec<i64>;
            let (data_ptr, len, capacity) =
                unsafe { ((*items).as_ptr(), (*items).len(), (*items).capacity()) };
            // SAFETY: the owner header belongs to the live list object whose
            // payload this guard borrowed while it was alive.
            unsafe {
                (*self.list_owner).fast_ptr = data_ptr as *mut u8;
                (*self.list_owner).fast_len = len;
                (*self.list_owner).fast_aux = capacity;
            }
        }
    }
}

impl<T> Deref for ContainerGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard owns exclusive access to the live payload for its
        // lifetime; the raw pointer stays valid while `_graph` is held.
        unsafe { &*self.data }
    }
}

impl<T> DerefMut for ContainerGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as in `deref`; `&mut self` guarantees unique access to the
        // guard's payload pointer.
        unsafe { &mut *self.data }
    }
}

/// Takes the graph lock and validates that `v` is a heap object of `kind`.
fn lock_container(v: i64, kind: u32) -> Option<GraphGuard> {
    if !is_heap(v) || (v & !TAG_MASK) == 0 {
        return None;
    }
    let graph = if crate::heap::shared_mode() {
        GraphGuard::Shared {
            _lock: crate::heap::graph_lock(),
        }
    } else {
        GraphGuard::Local
    };
    // SAFETY: heap tag checked; object rooted for the borrow (collector frees only unreachable).
    let obj = unsafe { &*((v & !TAG_MASK) as *const HydroObj) };
    if obj.kind != kind {
        return None;
    }
    Some(graph)
}

/// Returns exclusive access to a list's elements.
///
/// # Safety
///
/// Only the runtime calls this, and only for values that were just created or
/// are owned by the executing program. The object is kept alive by the
/// executing program's roots, so the reference is valid for the duration of
/// the ABI call that obtained it.
///
/// With `_thread`, two user threads can call this for the same list. The
/// runtime does not add a lock around container payloads (no GIL): the
/// programmer must serialise shared mutation with a `_thread` lock, exactly as
/// documented for the `_thread` module. The guard does hold the collector's
/// graph lock, so a concurrent marking pass never reads a payload mid-update.
pub(crate) fn list_items_mut(v: i64) -> Option<ContainerGuard<Vec<i64>>> {
    // A `list` subclass instance mutates the list it owns.
    let v = container_payload_of(v, KIND_LIST).unwrap_or(v);
    let graph = lock_container(v, KIND_LIST)?;
    // SAFETY: heap tag/kind checked; value owned by the executing program (see contract).
    let owner = (v & !TAG_MASK) as *mut HydroObj;
    // SAFETY: `lock_container` verified the heap tag and `KIND_LIST`; the
    // allocator installed a `Vec<i64>` payload. The guard exposes it
    // exclusively while alive and refreshes the header's fast-view fields in
    // `Drop`.
    let items = unsafe { (*owner).data as *mut Vec<i64> };
    Some(ContainerGuard::new_list(items, graph, owner))
}

/// Returns exclusive access to a dict's payload. See [`list_items_mut`].
///
/// Guard acquisition deliberately does not compact: removal loops mutate the
/// payload in place with tombstones, so compaction is left to readers and
/// bulk operations. Callers iterating the guard must use [`DictData::live_entries`].
pub(crate) fn dict_pairs_mut(v: i64) -> Option<ContainerGuard<DictData>> {
    let graph = lock_container(v, KIND_DICT)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::Dict(dict) => Some(ContainerGuard::new(dict, graph)),
        _ => None,
    }
}

/// Returns exclusive access to a set's elements. See [`list_items_mut`].
///
/// A frozenset refuses mutation: its elements are immutable by definition, so
/// the attempt raises `TypeError` and no guard is handed out.
pub(crate) fn set_items_mut(v: i64) -> Option<ContainerGuard<Vec<i64>>> {
    if is_frozen_set(v) {
        crate::exc::raise_with_message(crate::exc::TYPE_ERROR, "'frozenset' object is immutable");
        return None;
    }
    // A `set`/`frozenset` subclass instance mutates the set it owns.
    let v = container_payload_of(v, KIND_SET).unwrap_or(v);
    let graph = lock_container(v, KIND_SET)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::Set(data) => {
            // The caller may mutate the raw vector arbitrarily; drop the index
            // so a later lookup cannot trust it. `invalidate` compacts first,
            // so the handed-out vector is dense and tombstone-free.
            data.invalidate();
            Some(ContainerGuard::new(&mut data.items, graph))
        }
        _ => None,
    }
}

/// Returns exclusive access to a set's indexed payload. Unlike
/// [`set_items_mut`], this keeps the hash index current for insertions made
/// through [`SetData`].
pub(crate) fn set_data_mut(v: i64) -> Option<ContainerGuard<SetData>> {
    if is_frozen_set(v) {
        crate::exc::raise_with_message(crate::exc::TYPE_ERROR, "'frozenset' object is immutable");
        return None;
    }
    let v = container_payload_of(v, KIND_SET).unwrap_or(v);
    let graph = lock_container(v, KIND_SET)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::Set(data) => Some(ContainerGuard::new(data, graph)),
        _ => None,
    }
}

/// Rebuilds the hash index of the set `v` after a caller edited the raw
/// element vector obtained from [`set_items_mut`].
pub(crate) fn set_reindex(v: i64) {
    if let Some(mut data) = set_data_mut(v) {
        data.reindex();
    }
}

/// Returns exclusive access to an `argparse.ArgumentParser`'s definitions.
pub(crate) fn arg_parser_mut(
    v: i64,
) -> Option<ContainerGuard<crate::modules::argparse::ArgParserState>> {
    let graph = lock_container(v, KIND_ARG_PARSER)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::ArgParser(state) => Some(ContainerGuard::new(state, graph)),
        _ => None,
    }
}

/// Returns exclusive access to an `argparse.Namespace`'s attribute pairs.
pub(crate) fn namespace_pairs_mut(v: i64) -> Option<ContainerGuard<NamespaceState>> {
    let graph = lock_container(v, KIND_NAMESPACE)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::Namespace(state) => Some(ContainerGuard::new(state, graph)),
        _ => None,
    }
}

/// Returns exclusive access to a `collections.defaultdict`'s pairs/factory.
pub(crate) fn defaultdict_state_mut(
    v: i64,
) -> Option<ContainerGuard<crate::modules::collections::DefaultDictState>> {
    let graph = lock_container(v, KIND_DEFAULTDICT)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::DefaultDict(state) => Some(ContainerGuard::new(state, graph)),
        _ => None,
    }
}

/// Returns exclusive access to a `collections.deque`'s native state.
pub(crate) fn deque_state_mut(
    v: i64,
) -> Option<ContainerGuard<crate::modules::collections::DequeState>> {
    let graph = lock_container(v, KIND_DEQUE)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::Deque(state) => Some(ContainerGuard::new(state, graph)),
        _ => None,
    }
}

/// Returns exclusive access to a `functools._lru_cache_wrapper`'s native state.
pub(crate) fn lru_cache_state_mut(
    v: i64,
) -> Option<ContainerGuard<crate::modules::functools::LruCacheState>> {
    let graph = lock_container(v, KIND_LRU_CACHE)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::LruCache(state) => Some(ContainerGuard::new(state, graph)),
        _ => None,
    }
}

/// Returns exclusive access to an `io.BytesIO`/`io.StringIO` native state.
pub(crate) fn memio_state_mut(v: i64) -> Option<ContainerGuard<crate::modules::io::MemIoState>> {
    let graph = lock_container(v, KIND_MEMIO)?;
    // SAFETY: see `list_items_mut`.
    let obj: &'static mut HydroObj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::MemIo(state) => Some(ContainerGuard::new(state, graph)),
        _ => None,
    }
}

/// Returns exclusive access to iterator state. See [`list_items_mut`].
pub(crate) fn iter_state_mut(v: i64) -> Option<&'static mut IterState> {
    if !is_heap(v) || (v & !TAG_MASK) == 0 {
        return None;
    }
    // SAFETY: see `list_items_mut`; iterators are per loop and advanced only by the runtime.
    let obj = unsafe { &mut *((v & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_ITER {
        return None;
    }
    match obj.data_mut() {
        ObjDataMut::Iter(state) => Some(state.as_mut()),
        _ => None,
    }
}

/// Clones the exception payload behind a tagged value (used by tracebacks so
/// that the thread-local state can be cleared afterwards).
pub(crate) fn exception_clone(v: i64) -> Option<ExcData> {
    exception_data(v).cloned()
}

// Heap allocation (collector contract, ARCHITECTURE §7)

/// Allocates a heap object owned by the collector.
///
/// The allocation, registration and any policy-driven collection happen in
/// [`crate::heap::allocate`] (under the global-heap lock once `_thread` has
/// switched to the shared heap).
///
/// Audit note: an `&str`/payload borrow/`&mut` reference into *another* heap
/// object is a plain pointer, not a tagged root, so it must not be read
/// after a collection that may free its owner. Generic allocations finish
/// reading their inputs before calling an allocator and retain only owned
/// Rust data (e.g. the `String`/`Vec` handed to this function) afterwards.
/// The in-place string fast path copies borrowed input bytes into the fresh
/// payload after the shared heap's policy-driven collection, so callers pass
/// bytes backed either by owned Rust memory or by a value that stays rooted
/// for the duration of the call (the receiver/arguments of the native call).
fn alloc(kind: u32, data: ObjData) -> i64 {
    crate::heap::allocate(kind, data)
}

/// Allocates an object whose payload type is `T` without building the
/// 472-byte [`ObjData`] enum; `T` must be the payload type of `kind`.
#[inline]
fn alloc_typed<T>(kind: u32, value: T) -> i64 {
    crate::heap::allocate_typed(kind, value)
}

pub(crate) fn str_alloc(s: String) -> i64 {
    let ascii = s.is_ascii();
    let char_len = if ascii { s.len() } else { s.chars().count() };
    if s.len() <= INLINE_STR_CAP {
        // `s` is Rust-owned, so its bytes stay valid even if the allocator
        // triggers a collection before writing the payload.
        crate::heap::allocate_str_inline(s.as_bytes(), ascii, char_len)
    } else {
        crate::heap::allocate_str_heap(s, ascii, char_len)
    }
}

/// Allocates a string from bytes already known to be ASCII.
///
/// The caller guarantees every byte is `< 0x80`; inline storage copies the
/// bytes into the GC payload and long strings allocate one buffer.
#[inline]
pub(crate) fn str_alloc_ascii_bytes(bytes: &[u8]) -> i64 {
    if bytes.len() <= INLINE_STR_CAP {
        crate::heap::allocate_str_inline(bytes, true, bytes.len())
    } else {
        // SAFETY: the caller contract guarantees ASCII, which is valid UTF-8.
        let text = unsafe { std::str::from_utf8_unchecked(bytes) }.to_owned();
        crate::heap::allocate_str_heap(text, true, bytes.len())
    }
}

/// Allocates a string with caller-supplied `ASCII` and code-point metadata.
#[inline]
pub(crate) fn str_alloc_slice_meta(text: &str, ascii: bool, char_len: usize) -> i64 {
    if text.len() <= INLINE_STR_CAP {
        crate::heap::allocate_str_inline(text.as_bytes(), ascii, char_len)
    } else {
        crate::heap::allocate_str_heap(text.to_owned(), ascii, char_len)
    }
}

/// Copies `text` into a fresh string object, computing metadata once.
#[inline]
pub(crate) fn str_alloc_slice(text: &str) -> i64 {
    let ascii = text.is_ascii();
    let char_len = if ascii {
        text.len()
    } else {
        text.chars().count()
    };
    str_alloc_slice_meta(text, ascii, char_len)
}

/// Concatenates `left` and `right` into a fresh string object using supplied
/// metadata; the caller has already checked the length against `isize::MAX`.
#[inline]
pub(crate) fn str_alloc_concat(left: &str, right: &str, ascii: bool, char_len: usize) -> i64 {
    str_alloc_concat_bytes(left.as_bytes(), right.as_bytes(), ascii, char_len)
}

/// Concatenates two valid UTF-8 byte slices into a fresh string object.
#[inline]
pub(crate) fn str_alloc_concat_bytes(
    left: &[u8],
    right: &[u8],
    ascii: bool,
    char_len: usize,
) -> i64 {
    let total = left.len() + right.len();
    if total <= INLINE_STR_CAP {
        crate::heap::allocate_str_inline_parts(left, right, ascii, char_len)
    } else {
        let mut bytes = Vec::with_capacity(total);
        bytes.extend_from_slice(left);
        bytes.extend_from_slice(right);
        // SAFETY: both operands are Hydro `str` payloads and therefore valid
        // UTF-8; concatenation preserves UTF-8 validity.
        let text = unsafe { String::from_utf8_unchecked(bytes) };
        crate::heap::allocate_str_heap(text, ascii, char_len)
    }
}

/// Allocates a PEP 750 `Template` value. Both vectors hold tagged values:
/// constant `str` objects and `Interpolation` objects.
pub(crate) fn template_alloc(strings: Vec<i64>, interpolations: Vec<i64>) -> i64 {
    alloc(
        KIND_TEMPLATE,
        ObjData::Template(crate::core::template::TemplateState {
            strings,
            interpolations,
        }),
    )
}

/// Allocates one PEP 750 `Interpolation` value. `format_spec` is a tagged
/// `str` or `None`.
pub(crate) fn interpolation_alloc(
    value: i64,
    expression: String,
    conversion: u8,
    format_spec: i64,
    self_documenting: bool,
) -> i64 {
    alloc(
        KIND_INTERPOLATION,
        ObjData::Interpolation(crate::core::template::InterpolationState {
            value,
            expression,
            conversion,
            format_spec,
            self_documenting,
        }),
    )
}

/// Copies `bytes` into a fresh string object.
///
/// UTF-8 and WTF-8 (the `surrogatepass` encoding of lone surrogates) are kept
/// losslessly; genuinely malformed bytes are replaced defensively, since the
/// ABI contract is UTF-8.
pub(crate) fn str_from_bytes(bytes: &[u8]) -> i64 {
    // Valid UTF-8 never contains the surrogate sequences WTF-8 adds, so it is
    // copied unchanged (the common case, and far cheaper than the char loop).
    if let Ok(text) = std::str::from_utf8(bytes) {
        return str_alloc(text.to_owned());
    }
    match wtf8_text(bytes) {
        Some(text) => str_alloc(text),
        // Defensive fallback for genuinely malformed bytes (the ABI contract
        // is UTF-8): keep the historical lossy replacement.
        None => str_alloc(String::from_utf8_lossy(bytes).into_owned()),
    }
}

/// Decodes UTF-8, keeping WTF-8 encoded lone surrogates losslessly.
///
/// `surrogatepass` produces the UTF-8 encoding of a surrogate (`ED A0 80` for
/// `U+D800`), which is not valid UTF-8 but is a common wire form for Python
/// strings. Those three-byte sequences become the runtime's mirror code
/// points; every other valid sequence is copied unchanged. `None` means the
/// input is not UTF-8/WTF-8 at all, leaving the caller's lossy fallback in
/// charge.
fn wtf8_text(bytes: &[u8]) -> Option<String> {
    let mut out = String::with_capacity(bytes.len());
    let mut position = 0;
    while position < bytes.len() {
        let first = bytes[position];
        if first < 0x80 {
            out.push(first as char);
            position += 1;
            continue;
        }
        let width = match first {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return None,
        };
        let sequence = bytes.get(position..position + width)?;
        if let Ok(text) = std::str::from_utf8(sequence) {
            out.push_str(text);
            position += width;
            continue;
        }
        if width != 3 || first != 0xED {
            return None;
        }
        let code = ((first as u32 & 0x0F) << 12)
            | ((sequence[1] as u32 & 0x3F) << 6)
            | (sequence[2] as u32 & 0x3F);
        if !is_surrogate_code(code) || sequence[1] & 0xC0 != 0x80 || sequence[2] & 0xC0 != 0x80 {
            return None;
        }
        str_push_code(&mut out, code);
        position += width;
    }
    Some(out)
}

/// Copies `len` bytes at `ptr` into a string object. `NULL` yields `""`.
pub(crate) fn str_from_ptr(ptr: *const u8, len: usize) -> i64 {
    if ptr.is_null() || len == 0 {
        return str_alloc(String::new());
    }
    if len > isize::MAX as usize {
        // Defensive: not a valid Rust slice length.
        return str_alloc(String::new());
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` to be readable.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    str_from_bytes(bytes)
}

#[inline(always)]
pub(crate) fn float_new(f: f64) -> i64 {
    alloc_typed(KIND_FLOAT, f)
}

/// Allocates a native `complex` value from its two components.
#[inline(always)]
pub(crate) fn complex_value_new(real: f64, imag: f64) -> i64 {
    alloc_typed(KIND_COMPLEX, ComplexData { real, imag })
}

/// Interned literal objects, shared by every evaluation of an equal literal.
///
/// A literal in a loop body used to allocate a fresh `float`/`str` on every
/// pass (`x * 1.0000001 + 0.5` allocated four objects per iteration). Literals
/// are immutable, so one object per distinct value is enough, as in CPython's
/// code-object constants. Every interned object is rooted for the rest of the
/// run through [`crate::heap::add_global_root`]; the table is emptied with the
/// global roots by [`clear_const_cache`].
#[derive(Default)]
struct ConstTable {
    generation: u64,
    floats: HashMap<u64, i64>,
    strs: HashMap<Box<[u8]>, i64>,
}

static CONST_TABLE: std::sync::LazyLock<Mutex<ConstTable>> =
    std::sync::LazyLock::new(|| Mutex::new(ConstTable::default()));

fn lock_const_table() -> MutexGuard<'static, ConstTable> {
    let mut table = CONST_TABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // A new program run in the same process must not see objects of the freed
    // heap.
    let generation = crate::heap::generation();
    if table.generation != generation {
        table.floats.clear();
        table.strs.clear();
        table.generation = generation;
    }
    table
}

const CONST_SITES: usize = 256;

#[derive(Clone, Copy, Default)]
struct ConstSite {
    key: u64,
    len: usize,
    value: i64,
    generation: u64,
}

thread_local! {
    /// Per-thread front cache of the literal table: a literal evaluated in a
    /// loop resolves with one array probe instead of a lock and a hash.
    static FLOAT_SITES: Cell<[ConstSite; CONST_SITES]> =
        const { Cell::new([ConstSite { key: 0, len: 0, value: 0, generation: u64::MAX }; CONST_SITES]) };
    static STR_SITES: Cell<[ConstSite; CONST_SITES]> =
        const { Cell::new([ConstSite { key: 0, len: 0, value: 0, generation: u64::MAX }; CONST_SITES]) };
}

/// The interned `float` for the literal `f` (compared by bit pattern, so
/// `0.0` and `-0.0` stay distinct).
pub(crate) fn const_float(f: f64) -> i64 {
    let bits = f.to_bits();
    let generation = crate::heap::generation();
    let index = (bits.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize;
    let hit = FLOAT_SITES.with(|sites| {
        // SAFETY-free: `Cell<[T; N]>` is read by copying one entry out.
        let ptr = sites.as_ptr();
        // SAFETY: `ptr` points at this thread's array; the entry is `Copy`.
        let site = unsafe { (*ptr)[index] };
        (site.generation == generation && site.key == bits).then_some(site.value)
    });
    if let Some(value) = hit {
        return value;
    }
    let value = const_float_slow(bits, f);
    FLOAT_SITES.with(|sites| {
        let ptr = sites.as_ptr();
        // SAFETY: as above; no other reference to the array exists.
        unsafe {
            (*ptr)[index] = ConstSite {
                key: bits,
                len: 0,
                value,
                generation,
            };
        }
    });
    value
}

fn const_float_slow(bits: u64, f: f64) -> i64 {
    if let Some(&interned) = lock_const_table().floats.get(&bits) {
        return interned;
    }
    // Allocate outside the table lock: the allocation may collect, and a user
    // thread must not block on the table meanwhile.
    let fresh = float_new(f);
    crate::heap::add_global_root(fresh);
    *lock_const_table().floats.entry(bits).or_insert(fresh)
}

/// The interned `str` for the UTF-8 literal at `ptr..ptr+len`.
pub(crate) fn const_str_from_ptr(ptr: *const u8, len: usize) -> i64 {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return str_from_ptr(ptr, len);
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` to be readable.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let generation = crate::heap::generation();
    let index = ((ptr as usize >> 3) ^ (len << 4)) & (CONST_SITES - 1);
    let hit = STR_SITES.with(|sites| {
        let table = sites.as_ptr();
        // SAFETY: `table` points at this thread's array; the entry is `Copy`.
        let site = unsafe { (*table)[index] };
        // The text is compared so a recycled buffer cannot alias a literal.
        (site.generation == generation
            && site.key == ptr as u64
            && site.len == len
            && as_str(site.value).is_some_and(|text| text.as_bytes() == bytes))
        .then_some(site.value)
    });
    if let Some(value) = hit {
        return value;
    }
    let value = const_str_slow(bytes);
    STR_SITES.with(|sites| {
        let table = sites.as_ptr();
        // SAFETY: as above; no other reference to the array exists.
        unsafe {
            (*table)[index] = ConstSite {
                key: ptr as u64,
                len,
                value,
                generation,
            };
        }
    });
    value
}

fn const_str_slow(bytes: &[u8]) -> i64 {
    if let Some(&interned) = lock_const_table().strs.get(bytes) {
        return interned;
    }
    let fresh = str_from_bytes(bytes);
    crate::heap::add_global_root(fresh);
    *lock_const_table()
        .strs
        .entry(Box::from(bytes))
        .or_insert(fresh)
}

/// Forgets every interned literal (the global roots that kept them alive are
/// dropped by the same runtime reset).
pub(crate) fn clear_const_cache() {
    let mut table = CONST_TABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    table.floats.clear();
    table.strs.clear();
}

/// Builds a Python `int` from an arbitrary-precision value: a tagged
/// immediate when it fits the 61-bit tag range, otherwise a `BigInt` heap
/// object. Callers that already hold an `i64` use
/// [`crate::ops::int_result`], which preserves the tagged fast path without
/// constructing a `BigInt` first.
pub(crate) fn bigint_new(n: BigInt) -> i64 {
    if let Ok(small) = i64::try_from(&n) {
        if let Some(tagged) = encode_int(small) {
            return tagged;
        }
    }
    alloc(KIND_BIGINT, ObjData::BigInt(n))
}

/// Parses a decimal integer literal from an ABI `(ptr, len)` buffer, the
/// `hydro_bigint_from_str` entry point. The result is a tagged `int` when it
/// fits and a heap `BigInt` otherwise; malformed text raises `ValueError`
/// and returns `None`.
pub(crate) fn bigint_from_ptr(ptr: *const u8, len: usize) -> i64 {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return invalid_int_literal("");
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` to be readable.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    match std::str::from_utf8(bytes) {
        Ok(text) => match parse_decimal_int(text) {
            Some(n) => bigint_new(n),
            None => invalid_int_literal(text),
        },
        Err(_) => invalid_int_literal(&String::from_utf8_lossy(bytes)),
    }
}

/// Raises `ValueError` for a malformed integer literal and returns `None`.
fn invalid_int_literal(text: &str) -> i64 {
    crate::exc::raise_with_message(
        crate::exc::VALUE_ERROR,
        &format!("invalid literal for int() with base 10: '{text}'"),
    )
}

/// Allocates a `bytes` object from an owned buffer.
pub(crate) fn bytes_new(bytes: Vec<u8>) -> i64 {
    alloc_typed(KIND_BYTES, bytes)
}

/// Allocates a `bytearray` from an owned buffer.
pub(crate) fn bytearray_new(bytes: Vec<u8>) -> i64 {
    alloc(KIND_BYTEARRAY, ObjData::ByteArray(bytes))
}

/// Allocates a `bytearray` copying `len` bytes from `ptr`.
///
/// ABI contract: `ptr..ptr+len` is readable when `len > 0`. A NULL or
/// over-long buffer yields an empty `bytearray` instead of panicking, so a
/// malformed call cannot abort the runtime.
pub(crate) fn bytearray_from_bytes(ptr: *const u8, len: usize) -> i64 {
    if ptr.is_null() || len == 0 {
        return bytearray_new(Vec::new());
    }
    if len > isize::MAX as usize {
        return bytearray_new(Vec::new());
    }
    // SAFETY: ABI contract: the caller passes a readable buffer of `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    bytearray_new(bytes.to_vec())
}

/// Native struct format item size for `memoryview` formats.
pub(crate) fn memoryview_format_itemsize(code: char) -> Option<usize> {
    Some(match code {
        'b' | 'B' | 'c' | '?' => 1,
        'h' | 'H' | 'e' => 2,
        'i' | 'I' | 'f' => 4,
        'l' | 'L' => std::mem::size_of::<std::os::raw::c_long>(),
        'q' | 'Q' | 'd' => 8,
        'n' | 'N' => std::mem::size_of::<usize>(),
        'P' => std::mem::size_of::<*const u8>(),
        _ => return None,
    })
}

/// Exporter kind of a `memoryview` buffer (`true` when writable).
///
/// `bytes` is read-only, `bytearray` and `array.array` are writable. The array
/// payload is its packed byte representation, so a view over an array exposes
/// exactly the bytes `struct`/`binascii` read from it.
fn memoryview_exporter(buffer: i64) -> Option<bool> {
    if as_bytearray(buffer).is_some() {
        Some(true)
    } else if as_bytes(buffer).is_some() {
        Some(false)
    } else if crate::modules::io::memio_bytes_instance(buffer)
        || crate::modules::array_mod::is_array(buffer)
    {
        Some(true)
    } else {
        None
    }
}

/// Format and item size an exporter uses for `memoryview(exporter)`.
fn memoryview_exporter_format(buffer: i64) -> (char, usize) {
    if crate::modules::array_mod::is_array(buffer) {
        crate::modules::array_mod::buffer_format(buffer).unwrap_or(('B', 1))
    } else {
        ('B', 1)
    }
}

/// Byte length of a `memoryview` exporter, if `buffer` exports a buffer.
fn memoryview_exporter_len(buffer: i64) -> Option<usize> {
    if crate::modules::io::memio_bytes_instance(buffer) {
        crate::modules::io::memio_export_len(buffer)
    } else if let Some(bytes) = as_bytes(buffer) {
        Some(bytes.len())
    } else {
        crate::modules::array_mod::buffer_length(buffer)
    }
}

/// Creates a `memoryview` over `buffer`, which may be `bytes`, `bytearray`,
/// `array.array`, another `memoryview`, or a Python object implementing
/// `__buffer__`.
///
/// Any other value raises `TypeError` and returns `NONE`, matching CPython's
/// "memoryview: a bytes-like object is required" contract.
pub(crate) fn memoryview_abi(buffer: i64) -> i64 {
    if let Some(other) = as_memoryview(buffer) {
        if other.released {
            return crate::exc::raise_with_message(crate::exc::VALUE_ERROR, MEMORYVIEW_RELEASED);
        }
        let export_key =
            if other.buffer != NONE && memoryview_exporter(other.buffer).unwrap_or(false) {
                register_buffer_export(other.buffer)
            } else {
                0
            };
        return alloc(
            KIND_MEMORYVIEW,
            ObjData::MemoryView(MemoryViewState {
                buffer: other.buffer,
                offset: other.offset,
                length: other.length,
                stride: other.stride,
                format: other.format,
                itemsize: other.itemsize,
                readonly: other.readonly,
                released: false,
                whole: other.whole,
                ndim: other.ndim,
                shape: other.shape.clone(),
                cached_hash: None,
                owner: NONE,
                owned_view: NONE,
                export_key,
            }),
        );
    }
    if crate::modules::io::memio_bytes_instance(buffer) {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "memoryview: a bytes-like object is required, not '{}'",
                type_name(buffer)
            ),
        );
    }
    let Some(writable) = memoryview_exporter(buffer) else {
        return memoryview_from_python_buffer(buffer);
    };
    let (format, itemsize) = memoryview_exporter_format(buffer);
    let byte_len = memoryview_exporter_len(buffer).unwrap_or(0);
    let export_key = if writable {
        register_buffer_export(buffer)
    } else {
        0
    };
    alloc(
        KIND_MEMORYVIEW,
        ObjData::MemoryView(MemoryViewState {
            buffer,
            offset: 0,
            length: byte_len / itemsize.max(1),
            stride: itemsize as isize,
            format,
            itemsize,
            readonly: !writable,
            released: false,
            whole: true,
            ndim: 1,
            shape: Vec::new(),
            cached_hash: None,
            owner: NONE,
            owned_view: NONE,
            export_key,
        }),
    )
}

/// Allocates a writable whole-buffer `memoryview` over an `io.BytesIO`
/// instance's native buffer.
pub(crate) fn memio_memoryview_new(instance: i64) -> i64 {
    let length = crate::modules::io::memio_export_len(instance).unwrap_or(0);
    let export_key = register_buffer_export(instance);
    alloc(
        KIND_MEMORYVIEW,
        ObjData::MemoryView(MemoryViewState {
            buffer: instance,
            offset: 0,
            length,
            stride: 1,
            format: 'B',
            itemsize: 1,
            readonly: false,
            released: false,
            whole: true,
            ndim: 1,
            shape: Vec::new(),
            cached_hash: None,
            owner: NONE,
            owned_view: NONE,
            export_key,
        }),
    )
}

/// Builds a `memoryview` for a Python object exposing PEP 688 `__buffer__`.
fn memoryview_from_python_buffer(buffer: i64) -> i64 {
    if as_instance(buffer).is_none() && as_class(buffer).is_none() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "memoryview: a bytes-like object is required, not '{}'",
                type_name(buffer)
            ),
        );
    }
    let getter = crate::core::methods::getattr(buffer, b"__buffer__".as_ptr(), 10);
    if crate::exc::pending() {
        if crate::exc::pending_tag() == i64::from(crate::exc::ATTRIBUTE_ERROR) {
            crate::exc::clear();
            return crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!(
                    "memoryview: a bytes-like object is required, not '{}'",
                    type_name(buffer)
                ),
            );
        }
        return NONE;
    }
    let flags = crate::ops::int_result(284); // PyBUF_FULL_RO
    let roots = crate::heap::root_values(&[buffer, getter, flags]);
    let result = crate::core::builtins::call(getter, 1, &flags as *const i64);
    crate::heap::release_roots(roots);
    if crate::exc::pending() {
        return NONE;
    }
    let Some(other) = as_memoryview(result) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "memoryview: __buffer__ returned non-memoryview object (type {})",
                type_name(result)
            ),
        );
    };
    if other.released {
        return crate::exc::raise_with_message(crate::exc::VALUE_ERROR, MEMORYVIEW_RELEASED);
    }
    alloc(
        KIND_MEMORYVIEW,
        ObjData::MemoryView(MemoryViewState {
            buffer: other.buffer,
            offset: other.offset,
            length: other.length,
            stride: other.stride,
            format: other.format,
            itemsize: other.itemsize,
            readonly: other.readonly,
            released: false,
            whole: other.whole,
            ndim: other.ndim,
            shape: other.shape.clone(),
            cached_hash: None,
            owner: buffer,
            owned_view: result,
            export_key: 0,
        }),
    )
}

/// Allocates a view with an explicit window and element format.
pub(crate) fn memoryview_with_window(
    buffer: i64,
    offset: usize,
    length: usize,
    stride: isize,
    format: char,
    _ndim: usize,
) -> i64 {
    memoryview_view(buffer, offset, length, stride, format, Vec::new(), None)
}

/// Allocates a view with explicit shape and optional readonly override.
pub(crate) fn memoryview_view(
    buffer: i64,
    offset: usize,
    length: usize,
    stride: isize,
    format: char,
    shape: Vec<usize>,
    readonly_override: Option<bool>,
) -> i64 {
    let itemsize = memoryview_format_itemsize(format).unwrap_or(1);
    let ndim = if shape.is_empty() { 1 } else { shape.len() };
    let exporter_writable = memoryview_exporter(buffer).unwrap_or(false);
    let readonly = readonly_override.unwrap_or(!exporter_writable);
    let export_key = if exporter_writable {
        register_buffer_export(buffer)
    } else {
        0
    };
    alloc(
        KIND_MEMORYVIEW,
        ObjData::MemoryView(MemoryViewState {
            buffer,
            offset,
            length,
            stride,
            format,
            itemsize,
            readonly,
            released: false,
            whole: false,
            ndim,
            shape,
            cached_hash: None,
            owner: NONE,
            owned_view: NONE,
            export_key,
        }),
    )
}

/// Copies `view` as a read-only view over the same buffer window.
pub(crate) fn memoryview_readonly_copy(view: &MemoryViewState) -> i64 {
    memoryview_view(
        view.buffer,
        view.offset,
        view.len(),
        view.stride,
        view.format,
        view.shape.clone(),
        Some(true),
    )
}

/// Element decode/encode helpers shared by `re`, `tolist` and item access.
pub(crate) fn memoryview_decode_element(code: char, bytes: &[u8]) -> Option<i64> {
    fn unsigned(n: u64) -> i64 {
        match i64::try_from(n) {
            Ok(n) => crate::ops::int_result(n),
            Err(_) => bigint_new(BigInt::from(n)),
        }
    }
    Some(match code {
        'B' => crate::ops::int_result(*bytes.first()? as i64),
        'b' => crate::ops::int_result(*bytes.first()? as i8 as i64),
        'c' => bytes_new(vec![*bytes.first()?]),
        '?' => bool_value(bytes.first().is_some_and(|byte| *byte != 0)),
        'h' => crate::ops::int_result(i16::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'H' => crate::ops::int_result(u16::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'i' => crate::ops::int_result(i32::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'I' => crate::ops::int_result(u32::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'l' => {
            let value =
                i128::from(std::os::raw::c_long::from_ne_bytes(bytes.try_into().ok()?)) as i64;
            crate::ops::int_result(value)
        }
        'L' => {
            let value =
                u128::from(std::os::raw::c_ulong::from_ne_bytes(bytes.try_into().ok()?)) as u64;
            unsigned(value)
        }
        'q' => crate::ops::int_result(i64::from_ne_bytes(bytes.try_into().ok()?)),
        'Q' => unsigned(u64::from_ne_bytes(bytes.try_into().ok()?)),
        'n' => crate::ops::int_result(isize::from_ne_bytes(bytes.try_into().ok()?) as i64),
        'N' => unsigned(usize::from_ne_bytes(bytes.try_into().ok()?) as u64),
        'P' => unsigned(usize::from_ne_bytes(bytes.try_into().ok()?) as u64),
        'e' => float_new(memoryview_half_to_f64(u16::from_ne_bytes(
            bytes.try_into().ok()?,
        ))),
        'f' => float_new(f32::from_ne_bytes(bytes.try_into().ok()?) as f64),
        'd' => float_new(f64::from_ne_bytes(bytes.try_into().ok()?)),
        _ => return None,
    })
}

/// IEEE-754 binary16 to `f64` for the `'e'` memoryview format.
fn memoryview_half_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = ((bits >> 10) & 0x1f) as i32;
    let mantissa = (bits & 0x03ff) as f64;
    let magnitude = if exponent == 0 {
        mantissa * 2f64.powi(-24)
    } else if exponent == 0x1f {
        if mantissa == 0.0 {
            f64::INFINITY
        } else {
            f64::NAN
        }
    } else {
        (1.0 + mantissa / 1024.0) * 2f64.powi(exponent - 15)
    };
    sign * magnitude
}

/// Encodes one Python value for a native format into its raw bytes.
pub(crate) fn memoryview_encode_element(code: char, value: i64) -> Result<Vec<u8>, &'static str> {
    let integer = || -> Option<i128> {
        if let Some(n) = as_integer(value) {
            return Some(n as i128);
        }
        as_bigint(value).and_then(|n| i128::try_from(n).ok())
    };
    let float = || -> Option<f64> {
        if let Some(f) = as_float(value) {
            Some(f)
        } else {
            as_integer(value).map(|n| n as f64)
        }
    };
    let bad = "memoryview: invalid value for format";
    match code {
        'B' => {
            let v = integer().ok_or(bad)?;
            u8::try_from(v)
                .map(|n| vec![n])
                .map_err(|_| "memoryview: value out of range")
        }
        'b' => {
            let v = integer().ok_or(bad)?;
            i8::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'c' => {
            let Some(bytes) = as_bytes(value) else {
                return Err("memoryview: invalid type for format 'c'");
            };
            match bytes {
                [single] => Ok(vec![*single]),
                _ => Err("memoryview: invalid value for format 'c'"),
            }
        }
        '?' => Ok(vec![u8::from(truthy(value))]),
        'h' => {
            let v = integer().ok_or(bad)?;
            i16::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'H' => {
            let v = integer().ok_or(bad)?;
            u16::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'i' => {
            let v = integer().ok_or(bad)?;
            i32::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'I' => {
            let v = integer().ok_or(bad)?;
            u32::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'l' => {
            let v = integer().ok_or(bad)?;
            std::os::raw::c_long::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'L' => {
            let v = integer().ok_or(bad)?;
            std::os::raw::c_ulong::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'q' => {
            let v = integer().ok_or(bad)?;
            i64::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'Q' => {
            let v = integer().ok_or(bad)?;
            u64::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'n' => {
            let v = integer().ok_or(bad)?;
            isize::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'N' | 'P' => {
            let v = integer().ok_or(bad)?;
            usize::try_from(v)
                .map(|n| n.to_ne_bytes().to_vec())
                .map_err(|_| "memoryview: value out of range")
        }
        'e' => {
            let f = float().ok_or(bad)?;
            Ok(half_float_to_bits(f).to_ne_bytes().to_vec())
        }
        'f' => {
            let f = float().ok_or(bad)?;
            Ok((f as f32).to_ne_bytes().to_vec())
        }
        'd' => {
            let f = float().ok_or(bad)?;
            Ok(f.to_ne_bytes().to_vec())
        }
        _ => Err(bad),
    }
}

/// Rounds an `f64` to IEEE-754 binary16 bits.
fn half_float_to_bits(value: f64) -> u16 {
    let f = value as f32;
    let bits = f.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mantissa = bits & 0x7fffff;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let shifted = (mantissa | 0x800000) >> (14 - exp);
        return sign | ((shifted + 1) >> 1) as u16;
    }
    if exp >= 0x1f {
        return sign | 0x7c00 | if mantissa != 0 { 0x200 } else { 0 };
    }
    sign | ((exp as u16) << 10) | ((mantissa + 0x1000) >> 13) as u16
}

impl Drop for MemoryViewState {
    fn drop(&mut self) {
        self.release_export();
    }
}

/// Error text for an operation on a released view.
pub(crate) const MEMORYVIEW_RELEASED: &str = "operation forbidden on released memoryview object";
/// Error text for a write through a read-only view.
pub(crate) const MEMORYVIEW_READONLY: &str = "cannot modify read-only memory";
/// Error text for an out-of-range view index.
pub(crate) const MEMORYVIEW_OUT_OF_RANGE: &str = "index out of bounds on memoryview";

/// Visible bytes of a view, in view order.
pub(crate) fn memoryview_bytes(state: &MemoryViewState) -> Result<Vec<u8>, &'static str> {
    if state.released {
        return Err(MEMORYVIEW_RELEASED);
    }
    let snapshot;
    let source: &[u8] = if crate::modules::io::memio_bytes_instance(state.buffer) {
        snapshot =
            crate::modules::io::memio_export_snapshot(state.buffer).ok_or(MEMORYVIEW_RELEASED)?;
        &snapshot
    } else if let Some(bytes) = as_bytes(state.buffer) {
        bytes
    } else if let Some(bytes) = crate::modules::array_mod::buffer_snapshot(state.buffer) {
        snapshot = bytes;
        &snapshot
    } else {
        return Err(MEMORYVIEW_RELEASED);
    };
    let itemsize = state.itemsize.max(1);
    let mut out = Vec::with_capacity(state.len() * itemsize);
    for index in 0..state.len() {
        let Some(offset) = state.element_offset(index) else {
            return Err(MEMORYVIEW_OUT_OF_RANGE);
        };
        let Some(end) = offset.checked_add(itemsize) else {
            return Err(MEMORYVIEW_OUT_OF_RANGE);
        };
        let Some(chunk) = source.get(offset..end) else {
            return Err(MEMORYVIEW_OUT_OF_RANGE);
        };
        out.extend_from_slice(chunk);
    }
    Ok(out)
}

/// Reads one element as a Python value for the view's format.
pub(crate) fn memoryview_get(state: &MemoryViewState, index: usize) -> Result<i64, &'static str> {
    if state.released {
        return Err(MEMORYVIEW_RELEASED);
    }
    let snapshot;
    let source: &[u8] = if crate::modules::io::memio_bytes_instance(state.buffer) {
        snapshot =
            crate::modules::io::memio_export_snapshot(state.buffer).ok_or(MEMORYVIEW_RELEASED)?;
        &snapshot
    } else if let Some(bytes) = as_bytes(state.buffer) {
        bytes
    } else if let Some(bytes) = crate::modules::array_mod::buffer_snapshot(state.buffer) {
        snapshot = bytes;
        &snapshot
    } else {
        return Err(MEMORYVIEW_RELEASED);
    };
    let Some(offset) = state.element_offset(index) else {
        return Err(MEMORYVIEW_OUT_OF_RANGE);
    };
    let itemsize = state.itemsize.max(1);
    let Some(end) = offset.checked_add(itemsize) else {
        return Err(MEMORYVIEW_OUT_OF_RANGE);
    };
    let Some(chunk) = source.get(offset..end) else {
        return Err(MEMORYVIEW_OUT_OF_RANGE);
    };
    memoryview_decode_element(state.format, chunk).ok_or("memoryview: format is not supported")
}

/// Writes one raw byte into a view (used by slice assignment and the
/// `int`/`bytes` element paths).
pub(crate) fn memoryview_set_byte(
    state: &MemoryViewState,
    index: usize,
    byte: u8,
) -> Result<(), &'static str> {
    memoryview_write_bytes(state, index, &[byte])
}

/// Writes raw element bytes into a view.
pub(crate) fn memoryview_write_bytes(
    state: &MemoryViewState,
    index: usize,
    bytes: &[u8],
) -> Result<(), &'static str> {
    if state.released {
        return Err(MEMORYVIEW_RELEASED);
    }
    if state.readonly {
        return Err(MEMORYVIEW_READONLY);
    }
    let Some(offset) = state.element_offset(index) else {
        return Err(MEMORYVIEW_OUT_OF_RANGE);
    };
    if let Some(target) = bytearray_bytes_mut(state.buffer) {
        let Some(end) = offset.checked_add(bytes.len()) else {
            return Err(MEMORYVIEW_OUT_OF_RANGE);
        };
        let Some(slice) = target.get_mut(offset..end) else {
            return Err(MEMORYVIEW_OUT_OF_RANGE);
        };
        slice.copy_from_slice(bytes);
        return Ok(());
    }
    if crate::modules::array_mod::is_array(state.buffer) {
        return if crate::modules::array_mod::buffer_write(state.buffer, offset, bytes) {
            Ok(())
        } else {
            Err(MEMORYVIEW_OUT_OF_RANGE)
        };
    }
    if crate::modules::io::memio_bytes_instance(state.buffer) {
        return if crate::modules::io::memio_export_write(state.buffer, offset, bytes) {
            Ok(())
        } else {
            Err(MEMORYVIEW_OUT_OF_RANGE)
        };
    }
    Err(MEMORYVIEW_READONLY)
}

/// Writes one element from a Python value.
pub(crate) fn memoryview_set(
    state: &MemoryViewState,
    index: usize,
    value: i64,
) -> Result<(), &'static str> {
    if state.released {
        return Err(MEMORYVIEW_RELEASED);
    }
    if state.readonly {
        return Err(MEMORYVIEW_READONLY);
    }
    let bytes = memoryview_encode_element(state.format, value)?;
    memoryview_write_bytes(state, index, &bytes)
}

/// Hash a memoryview, caching the value for released read-only views.
pub(crate) fn memoryview_hash(v: i64) -> Result<i64, &'static str> {
    let Some(view) = as_memoryview(v) else {
        return Err("not a memoryview");
    };
    if let Some(hash) = view.cached_hash {
        return Ok(hash);
    }
    if !view.readonly {
        return Err("cannot hash writable memoryview object");
    }
    if view.released {
        return Err("cannot hash released memoryview object");
    }
    let bytes = memoryview_bytes(view)?;
    let hash = crate::container::py_hash_bytes(&bytes);
    if let Some(state) = memoryview_mut(v) {
        state.cached_hash = Some(hash);
    }
    Ok(hash)
}

/// Allocates a live `dict` view over `dict`.
pub(crate) fn dict_view_new(dict: i64, kind: DictViewKind) -> i64 {
    alloc(
        KIND_DICT_VIEW,
        ObjData::DictView(DictViewState { dict, kind }),
    )
}

/// Allocates a `super` proxy starting after `class` for `object`.
pub(crate) fn super_new(class: i64, object: i64) -> i64 {
    alloc(KIND_SUPER, ObjData::Super(SuperState { class, object }))
}

/// Allocates a user-defined exception instance carrying its class identity and
/// native `ExcData` payload.
pub(crate) fn exc_instance_new(class: i64, data: ExcData) -> i64 {
    alloc(
        KIND_EXC_INSTANCE,
        ObjData::ExcInstance(ExcInstanceState {
            class,
            data,
            attrs: Attributes::new(),
        }),
    )
}

/// Allocates a built-in descriptor value.
pub(crate) fn descriptor_new(kind: DescriptorKind, target: i64, setter: i64, deleter: i64) -> i64 {
    alloc(
        KIND_DESCRIPTOR,
        ObjData::Descriptor(DescriptorState {
            kind,
            target,
            setter,
            deleter,
            getter_doc: false,
            attrs: Attributes::new(),
        }),
    )
}

/// `classmethod(target)`.
pub(crate) fn classmethod_new(target: i64) -> i64 {
    descriptor_new(DescriptorKind::Classmethod, target, NONE, NONE)
}

/// `staticmethod(target)`.
pub(crate) fn staticmethod_new(target: i64) -> i64 {
    descriptor_new(DescriptorKind::Staticmethod, target, NONE, NONE)
}

/// `property(getter[, setter[, deleter]])`.
pub(crate) fn property_new(getter: i64, setter: i64, deleter: i64) -> i64 {
    property_new_with_doc(getter, setter, deleter, NONE)
}

/// `property(fget, fset, fdel, doc)` with CPython's docstring rules.
///
/// `doc` is the explicit argument (`NONE` when omitted or passed as `None`).
/// When it is absent and the getter has a `__doc__`, that docstring becomes
/// the property's own; CPython records this with the `getter_doc` flag so a
/// later `.getter(new)` copy prefers the *new* getter's docstring. A failing
/// `__doc__` lookup propagates every exception except `AttributeError`, which
/// means "the getter is undocumented".
pub(crate) fn property_new_with_doc(getter: i64, setter: i64, deleter: i64, doc: i64) -> i64 {
    let roots = crate::heap::root_values(&[getter, setter, deleter, doc]);
    let mut effective_doc = doc;
    let mut getter_doc = false;
    if doc == NONE && getter != NONE {
        let found = crate::core::methods::getattr(getter, b"__doc__".as_ptr(), 8);
        if crate::exc::pending() {
            if crate::exc::pending_tag() == i64::from(crate::exc::ATTRIBUTE_ERROR) {
                crate::exc::clear();
            } else {
                crate::heap::release_roots(roots);
                return NONE;
            }
        } else if found != NONE {
            effective_doc = found;
            getter_doc = true;
        }
    }
    let descriptor = property_descriptor_raw(getter, setter, deleter, effective_doc, getter_doc);
    crate::heap::release_roots(roots);
    descriptor
}

/// Allocates a `property` payload with an already-decided docstring.
///
/// `doc` is stored as the descriptor's `__doc__` (including `NONE`, so a
/// subclass instance shadows its class docstring exactly like CPython's
/// instance-dictionary assignment). `getter_doc` records CPython's flag.
fn property_descriptor_raw(
    getter: i64,
    setter: i64,
    deleter: i64,
    doc: i64,
    getter_doc: bool,
) -> i64 {
    let roots = crate::heap::root_values(&[getter, setter, deleter, doc]);
    let descriptor = alloc(
        KIND_DESCRIPTOR,
        ObjData::Descriptor(DescriptorState {
            kind: DescriptorKind::Property,
            target: getter,
            setter,
            deleter,
            getter_doc,
            attrs: Attributes::new(),
        }),
    );
    // The descriptor is not reachable from any root yet; the following
    // attribute store may allocate the name table entry.
    crate::heap::push_scoped_root(descriptor);
    if let Some(state) = as_descriptor(descriptor) {
        state.set_attr(descriptor, "__doc__".to_string(), doc);
    }
    crate::heap::release_roots(roots);
    descriptor
}

/// Whether a subclass instance of `class` can store `__doc__`.
///
/// A `property` subclass that declares `__slots__` without `__doc__` (and
/// without `__dict__`) shadows the base member descriptor with its own class
/// docstring, so CPython's `PyObject_SetAttr` fails; `property_init` then
/// silently drops an explicit docstring and reports an `AttributeError` for a
/// docstring copied from the getter.
fn class_can_assign_doc(class: i64) -> bool {
    as_class(class)
        .is_none_or(|state| state.has_dict || state.slots.iter().any(|slot| slot == "__doc__"))
}

/// `property_copy(old, new_get, new_set, new_del)` for a native `property`
/// descriptor (a `property` subclass instance is constructed by its class
/// instead, see [`crate::core::methods::property_copy`]).
///
/// A `None`/absent replacement keeps the old accessor. The docstring follows
/// CPython: when it came from the old getter, the copy lets the new getter
/// supply it; otherwise the old docstring is passed explicitly. The property
/// name (`__set_name__`'s record) is copied when present.
pub(crate) fn property_copy_native(
    old: &DescriptorState,
    get: Option<i64>,
    set: Option<i64>,
    del: Option<i64>,
) -> i64 {
    let new_get = get.filter(|value| *value != NONE).unwrap_or(old.fget());
    let new_set = set.filter(|value| *value != NONE).unwrap_or(old.fset());
    let new_del = del.filter(|value| *value != NONE).unwrap_or(old.fdel());
    let doc = if old.getter_doc && new_get != NONE {
        NONE
    } else {
        old.attr("__doc__").unwrap_or(NONE)
    };
    let roots = crate::heap::root_values(&[doc, new_get, new_set, new_del]);
    let copy = property_new_with_doc(new_get, new_set, new_del, doc);
    if !crate::exc::pending() {
        if let Some(name) = old.attr("__name__") {
            if let Some(state) = as_descriptor(copy) {
                state.set_attr(copy, "__name__".to_string(), name);
            }
        }
    }
    crate::heap::release_roots(roots);
    copy
}

/// The `type.__dict__["__annotations__"]` getset descriptor.
pub(crate) fn annotations_descriptor_new() -> i64 {
    descriptor_new(DescriptorKind::TypeAnnotations, NONE, NONE, NONE)
}

/// Borrows a built-in descriptor payload.
///
/// A user class may derive from the native `property` class (`class P(
/// property)`); such an instance stores the property descriptor it represents
/// in a reserved attribute and answers the descriptor protocol through it, so
/// `p.fget`, `p.getter(...)`, `__set_name__`, `__doc__` and class-body use all
/// keep working while `type(p)` is the subclass.
#[inline]
pub(crate) fn as_descriptor(v: i64) -> Option<&'static DescriptorState> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let obj = unsafe { as_obj(v) }?;
    if obj.kind == KIND_INSTANCE {
        let class = match obj.data_ref() {
            ObjDataRef::Instance(state) => state.class,
            _ => return None,
        };
        if !class_has_marker(class, CLASS_MARKER_PROPERTY) {
            return None;
        }
        let payload = instance_attr(v, PROPERTY_PAYLOAD_ATTR)?;
        return as_descriptor(payload);
    }
    if obj.kind != KIND_DESCRIPTOR {
        return None;
    }
    match obj.data_ref() {
        ObjDataRef::Descriptor(state) => Some(state),
        _ => None,
    }
}

/// Allocates a `random.Random` object. `seed == None` draws entropy.
pub(crate) fn random_new(seed: Option<u64>) -> i64 {
    let state = match seed {
        Some(seed) => RandomState::seeded(seed),
        None => RandomState::from_entropy(),
    };
    alloc(KIND_RANDOM, ObjData::Random(Box::new(state)))
}

/// Allocates a `random.SystemRandom` object (OS entropy, seed ignored).
pub(crate) fn random_new_os() -> i64 {
    alloc(
        KIND_RANDOM,
        ObjData::Random(Box::new(RandomState::os_backed())),
    )
}

/// Allocates a `pathlib.Path` from an owned path string.
pub(crate) fn path_new(path: String) -> i64 {
    alloc(KIND_PATH, ObjData::Path(PathState { path }))
}

/// Allocates an `argparse.ArgumentParser` with a fully built state.
pub(crate) fn arg_parser_new(state: crate::modules::argparse::ArgParserState) -> i64 {
    alloc(KIND_ARG_PARSER, ObjData::ArgParser(state))
}

pub(crate) fn namespace_new(pairs: Vec<(String, i64)>) -> i64 {
    alloc(KIND_NAMESPACE, ObjData::Namespace(NamespaceState { pairs }))
}

/// Allocates a class object. `base` is `NONE` or an existing class; methods
/// are function values in declaration order (duplicates already collapsed by
/// the ABI entry point).
pub(crate) fn class_new(name: String, base: i64, methods: Vec<(String, i64)>) -> i64 {
    let methods = methods
        .into_iter()
        .map(|(name, function)| (name, function, MethodKind::Normal))
        .collect();
    class_new_full(name, base, methods, Vec::new())
}

/// Allocates a class object with method binding kinds and frozen class
/// attributes. See [`class_new`].
pub(crate) fn class_new_full(
    name: String,
    base: i64,
    methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
) -> i64 {
    let bases = if base == NONE { Vec::new() } else { vec![base] };
    class_new_multi(name, bases, NONE, methods, attrs)
}

/// C3 merge of the ancestor linearizations plus the direct bases list.
///
/// `None` means the bases have no consistent linearization (CPython's
/// "Cannot create a consistent method resolution order" case).
fn c3_merge(sequences: &[Vec<i64>]) -> Option<Vec<i64>> {
    let mut seqs: Vec<Vec<i64>> = sequences.to_vec();
    let mut merged = Vec::new();
    loop {
        seqs.retain(|sequence| !sequence.is_empty());
        if seqs.is_empty() {
            return Some(merged);
        }
        let mut candidate = None;
        for sequence in &seqs {
            let head = sequence[0];
            let in_tail = seqs
                .iter()
                .any(|other| other.len() > 1 && other[1..].contains(&head));
            if !in_tail {
                candidate = Some(head);
                break;
            }
        }
        let head = candidate?;
        merged.push(head);
        for sequence in &mut seqs {
            if sequence.first() == Some(&head) {
                sequence.remove(0);
            }
        }
    }
}

/// The cached native `object` class without creating it.
///
/// [`compute_mro`] needs `object` as the implicit last ancestor of every
/// class, but the class that *is* `object` is itself built through
/// [`compute_mro`]; creating it recursively from here would loop. When the
/// cache has no live entry yet (bootstrap), callers simply omit it.
fn cached_object_class() -> Option<i64> {
    let generation = crate::heap::generation();
    cached_type_class_entry("object")
        .and_then(|cached| (cached.generation == generation).then_some(cached.class))
}

/// Computes the ancestor linearization of a class with `bases`.
///
/// `object` is the implicit ancestor of every class. A native class created
/// with no explicit bases (for example `unittest.TestCase`) records an empty
/// `mro`, so the C3 merge would otherwise order `object` *before* later bases
/// and let `object.__init__` shadow a real base's method:
///
/// ```text
/// class CompressTestCase(BaseCompressTestCase, unittest.TestCase)
/// ```
///
/// Without `object` in `TestCase`'s sequence the merge yields
/// `[Base, object, TestCase]`; appending the implicit `object` to every base
/// sequence yields the CPython order `[Base, TestCase, object]`.
fn compute_mro(bases: &[i64]) -> Option<Vec<i64>> {
    let implicit_object = cached_object_class();
    let mut sequences: Vec<Vec<i64>> = Vec::with_capacity(bases.len() + 1);
    for &base in bases {
        if is_extension_type(base) {
            // An extension type is a terminal ancestor for Hydro's C3 merge;
            // its own C-level MRO stays inside the extension.
            sequences.push(vec![base]);
            continue;
        }
        let state = as_class(base)?;
        let mut sequence = Vec::with_capacity(state.mro.len() + 2);
        sequence.push(base);
        sequence.extend_from_slice(&state.mro);
        if let Some(object) = implicit_object {
            if base != object && !sequence.contains(&object) {
                sequence.push(object);
            }
        }
        sequences.push(sequence);
    }
    sequences.push(bases.to_vec());
    c3_merge(&sequences)
}

/// The cached native class a builtin type spelling denotes.
///
/// Python's builtin type names are both callables and class objects; the
/// runtime represents the bare name (`int`, `list`, `type`, ...) as a builtin
/// function value because it must stay callable, while `type(x)` and class
/// bodies use the cached native class of the same name. Type checks accept
/// either spelling as the class it names.
pub(crate) fn builtin_type_class(v: i64) -> Option<i64> {
    let function = as_function(v)?;
    match &function.body {
        FunctionBody::Builtin(builtin) if is_builtin_type(builtin) => {
            Some(native_class(builtin.name()))
        }
        // `builtins.str` reads as a native module function value rather than a
        // compiler builtin reference; it names the same type.
        FunctionBody::Native {
            module: "builtins",
            name,
        } => {
            // `object` and `complex` have no `Builtin` variant (they are
            // served by the `builtins` module dispatcher), but they still name
            // real cached classes: `object.__new__`, `issubclass(int, object)`
            // and `isinstance(1, complex)` need the spelling to resolve.
            if *name == "object" {
                return Some(object_class());
            }
            if *name == "complex" {
                return Some(native_class("complex"));
            }
            let builtin = hydro_ir::Builtin::from_name(name)?;
            is_builtin_type(&builtin).then(|| native_class(builtin.name()))
        }
        _ => None,
    }
}

/// The type name a builtin type spelling denotes (`str`, `int`, ...).
pub(crate) fn builtin_type_name(v: i64) -> Option<&'static str> {
    builtin_type_class(v).and_then(class_display_name)
}

/// Whether `builtin` spells one of Python's builtin types.
///
/// The set matches [`normalize_class_base`]'s base spellings plus `bool`
/// (a type, but final: it cannot be subclassed) and `memoryview`. `property`,
/// `enumerate` and `super` are real types in CPython and are subclassable, so
/// their spellings resolve to cached native classes too (see the native class
/// builders in this module).
pub(crate) fn is_builtin_type(builtin: &hydro_ir::Builtin) -> bool {
    matches!(
        builtin,
        hydro_ir::Builtin::Int
            | hydro_ir::Builtin::Float
            | hydro_ir::Builtin::Bool
            | hydro_ir::Builtin::Str
            | hydro_ir::Builtin::Bytes
            | hydro_ir::Builtin::ByteArray
            | hydro_ir::Builtin::List
            | hydro_ir::Builtin::Tuple
            | hydro_ir::Builtin::Dict
            | hydro_ir::Builtin::Set
            | hydro_ir::Builtin::Frozenset
            | hydro_ir::Builtin::Range
            | hydro_ir::Builtin::MemoryView
            | hydro_ir::Builtin::Type
            | hydro_ir::Builtin::Enumerate
            | hydro_ir::Builtin::Property
            | hydro_ir::Builtin::Super
    )
}

/// Canonical name of a builtin type spelling.
///
/// `type(x)` returns a cached native class while source code spells the same
/// type as the builtin function value. Both denote one Python type, so
/// container membership (`type(1) in (int, float)`), dict lookups and
/// `copy`'s type dispatch compare them by this name.
pub(crate) fn builtin_type_token(v: i64) -> Option<&'static str> {
    if let Some(function) = as_function(v) {
        return match &function.body {
            FunctionBody::Builtin(builtin) if is_builtin_type(builtin) => Some(builtin.name()),
            // `property` and `super` are builtin type values too. Their type
            // identity participates in `copy`'s atomic-type sets and the
            // dispatch table, which store the source spelling and receive the
            // cached native class from `type(x)`.
            FunctionBody::Builtin(hydro_ir::Builtin::Property) => Some("property"),
            FunctionBody::Builtin(hydro_ir::Builtin::Super) => Some("super"),
            FunctionBody::Native {
                module: "builtins",
                name,
            } => {
                if matches!(*name, "property" | "super") {
                    return Some(*name);
                }
                let builtin = hydro_ir::Builtin::from_name(name)?;
                is_builtin_type(&builtin).then(|| builtin.name())
            }
            _ => None,
        };
    }
    if as_class(v).is_some() && is_cached_type_class(v) {
        return class_display_name(v);
    }
    None
}

/// Maps a class-base operand to the class value it denotes.
///
/// Python's builtin type names are both callables and class objects; the
/// runtime represents the bare name as a builtin function value. As a base
/// (`class C(dict)`, `class Meta(type)`, or the `bases` argument of
/// `type.__new__`) each denotes the cached native class of that name, so the
/// C3 merge sees real classes. Every other value is returned unchanged.
pub(crate) fn normalize_class_base(v: i64) -> i64 {
    if let Some(class) = builtin_type_class(v) {
        return class;
    }
    // `class D(C[int])`: a PEP 695 specialization is a
    // `typing._GenericAlias`. CPython subclasses the origin (`C`), so the
    // alias itself never reaches the C3 merge.
    if let Some(origin) = crate::modules::typing::generic_alias_origin(v) {
        return origin;
    }
    v
}

/// Resolves non-class bases through PEP 560 `__mro_entries__`.
///
/// A base that is already a class (or `None`, which the caller validates
/// afterwards) is kept. Every other value is probed for `__mro_entries__`;
/// when present it is called with the whole original bases tuple — CPython's
/// class creation passes the tuple, not the single element — and the returned
/// iterable is flattened in place, preserving order. A hook may expand one
/// base into several classes, as the `typing.TypedDict`, `Protocol` and
/// `NamedTuple` special forms do; every produced item must be a class.
///
/// Returns the flattened bases plus the original list when at least one hook
/// ran (so the caller records `__orig_bases__`), or `None` with a pending
/// exception. A base without the hook is left untouched, so the normal
/// validation reports the precise `TypeError`.
fn resolve_mro_entries(class_name: &str, bases: Vec<i64>) -> Option<(Vec<i64>, Option<Vec<i64>>)> {
    let original = bases.clone();
    let mut resolved: Vec<i64> = Vec::with_capacity(bases.len());
    let mut changed = false;
    for base in bases {
        if base == NONE || as_class(base).is_some() {
            resolved.push(base);
            continue;
        }
        let exists = crate::core::methods::hasattr(
            base,
            "__mro_entries__".as_ptr(),
            "__mro_entries__".len(),
        );
        if crate::exc::pending() {
            return None;
        }
        if exists != TRUE {
            resolved.push(base);
            continue;
        }
        let hook = crate::core::methods::getattr(
            base,
            "__mro_entries__".as_ptr(),
            "__mro_entries__".len(),
        );
        if crate::exc::pending() {
            return None;
        }
        let argument = tuple_new(original.clone());
        let roots = crate::heap::root_values(&[hook, argument]);
        let produced = crate::core::builtins::call(hook, 1, &argument as *const i64);
        crate::heap::release_roots(roots);
        if crate::exc::pending() {
            return None;
        }
        let iterator = crate::core::iter::iter_new(produced);
        if crate::exc::pending() {
            return None;
        }
        let roots = crate::heap::root_values(&[produced, iterator]);
        loop {
            let mut item = NONE;
            let produced_item = crate::core::iter::iter_next(iterator, &mut item);
            if crate::exc::pending() {
                crate::heap::release_roots(roots);
                return None;
            }
            if produced_item != 1 {
                break;
            }
            // A hook may return builtin type spellings (`(dict,)`), which the
            // base tuple would have normalised before resolution; apply the
            // same mapping to produced items before validating them.
            let item = normalize_class_base(item);
            if as_class(item).is_none() {
                crate::heap::release_roots(roots);
                crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!(
                        "__mro_entries__ on a base of '{class_name}' returned a non-class \
                         object '{}'",
                        type_name(item)
                    ),
                );
                return None;
            }
            resolved.push(item);
        }
        crate::heap::release_roots(roots);
        changed = true;
    }
    Some((resolved, changed.then_some(original)))
}

/// [`resolve_mro_entries`] over a bases tuple, for the runtime-compiled class
/// statement.
///
/// Returns the resolved bases tuple and, when a hook ran, the declared bases
/// tuple (the caller records it as `__orig_bases__`). `None` means a pending
/// exception.
pub(crate) fn resolve_mro_entries_tuple(
    class_name: &str,
    bases: i64,
) -> Option<(i64, Option<i64>)> {
    let Some(values) = as_tuple(bases) else {
        return Some((bases, None));
    };
    let (resolved, original) = resolve_mro_entries(class_name, values.to_vec())?;
    Some((tuple_new(resolved), original.map(tuple_new)))
}

/// Resolves the metaclass of a new class from its bases and an explicit value.
///
/// `NONE` (both for the bases and for `explicit`) means the default `type`
/// behaviour. A metaclass conflict reports CPython's message.
fn resolve_metaclass(bases: &[i64], explicit: i64) -> Result<i64, String> {
    if explicit != NONE && as_class(explicit).is_none() {
        // CPython's `__build_class__` uses a non-class metaclass object as it
        // is: there is no most-derived computation, and the object itself is
        // called with `(name, bases, namespace, **kwds)`.
        return Ok(explicit);
    }
    let mut chosen = NONE;
    for &base in bases {
        let meta = class_metaclass(base);
        if meta == NONE {
            continue;
        }
        if chosen == NONE || is_subclass_of(meta, chosen) {
            chosen = meta;
        } else if !is_subclass_of(chosen, meta) {
            return Err(
                "metaclass conflict: the metaclass of a derived class must be a \
                 (non-strict) subclass of the metaclasses of all its bases"
                    .to_string(),
            );
        }
    }
    if explicit == NONE {
        return Ok(chosen);
    }
    if as_class(explicit).is_none() {
        return Err(format!(
            "metaclass must be a class, not '{}'",
            type_name(explicit)
        ));
    }
    if chosen != NONE && !is_subclass_of(explicit, chosen) {
        return Err(
            "metaclass conflict: the metaclass of a derived class must be a \
             (non-strict) subclass of the metaclasses of all its bases"
                .to_string(),
        );
    }
    Ok(explicit)
}

/// Parses a `__slots__` declaration from the frozen class attributes.
///
/// Returns `(slots, has_dict)`; `None` when the class has no `__slots__` (and
/// therefore a normal instance `__dict__`). A non-string item raises
/// `TypeError` like CPython.
fn parse_slots(attrs: &[(String, i64)]) -> Result<Option<(Vec<String>, bool)>, String> {
    let Some(&(_, declared)) = attrs.iter().find(|(name, _)| name.as_str() == "__slots__") else {
        return Ok(None);
    };
    let mut slots: Vec<String> = Vec::new();
    let push = |slot: String, slots: &mut Vec<String>| {
        if !slots.iter().any(|existing| existing == &slot) {
            slots.push(slot);
        }
    };
    if let Some(name) = as_str(declared) {
        push(name.to_string(), &mut slots);
    } else {
        let items: Vec<i64> = if let Some(items) = as_list(declared) {
            items.to_vec()
        } else if let Some(items) = as_tuple(declared) {
            items.to_vec()
        } else if let Some(items) = as_set(declared) {
            items.to_vec()
        } else if let Some(pairs) = as_dict(declared) {
            // `__slots__ = dict(name=doc, ...)` stores the slot names as keys.
            pairs.iter().map(|(key, _)| *key).collect()
        } else {
            return Err("__slots__ must be a string or an iterable of strings".to_string());
        };
        for item in items {
            let Some(name) = as_str(item) else {
                return Err("__slots__ items must be strings".to_string());
            };
            push(name.to_string(), &mut slots);
        }
    }
    let has_dict = slots.iter().any(|slot| slot == "__dict__");
    Ok(Some((slots, has_dict)))
}

/// Allocates a class object from explicit bases, an optional metaclass and a
/// frozen namespace.
///
/// Validates every base, resolves the metaclass, computes the C3 linearization
/// and records `__slots__`. Invalid input reports a pending `TypeError` and
/// returns `NONE`; this function never panics on user data.
///
/// The metaclass hooks (`__new__`/`__init__`) are invoked by the `type(name,
/// bases, namespace)` builtin path, which decides whether a metaclass value
/// needs to run user code; class-statement creation (which cannot name a
/// metaclass) allocates directly here.
pub(crate) fn class_new_multi(
    name: String,
    bases: Vec<i64>,
    metaclass: i64,
    methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
) -> i64 {
    // Class-header keywords travel through the attribute buffer under a NUL
    // prefix, which no Python identifier can contain. The frontend evaluates
    // them before the body; splitting here keeps the C ABI unchanged.
    let (attrs, keywords) = split_class_keywords(attrs);
    let roots: Vec<i64> = keywords.iter().map(|(_, value)| *value).collect();
    let root = crate::heap::root_values(&roots);
    // A class statement runs the metaclass `__prepare__` protocol before its
    // body; `type(name, bases, ns)` uses `class_new_multi_kw` instead.
    let created = class_new_multi_impl(
        name, bases, metaclass, methods, attrs, true, true, &keywords,
    );
    crate::heap::release_roots(root);
    created
}

const CLASS_KEYWORD_PREFIX: &str = "\0class_kw:";

#[allow(clippy::type_complexity)]
fn split_class_keywords(attrs: Vec<(String, i64)>) -> (Vec<(String, i64)>, Vec<(String, i64)>) {
    let mut plain = Vec::with_capacity(attrs.len());
    let mut keywords = Vec::new();
    for (name, value) in attrs {
        match name.strip_prefix(CLASS_KEYWORD_PREFIX) {
            Some(keyword) => keywords.push((keyword.to_string(), value)),
            None => plain.push((name, value)),
        }
    }
    (plain, keywords)
}

/// [`class_new_multi`] with the class-header keywords CPython forwards to the
/// metaclass `__new__`/`__init__` hooks.
///
/// `type(name, bases, namespace, **kwds)` uses this so
/// `EnumType.__new__(..., boundary=..., _simple=...)` receives `boundary` and
/// `_simple`; a class statement encodes the same keywords in its namespace
/// channel instead (see [`class_new_multi`]).
pub(crate) fn class_new_multi_kw(
    name: String,
    bases: Vec<i64>,
    metaclass: i64,
    methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
    keywords: &[(String, i64)],
) -> i64 {
    // The keyword values live on the Rust stack, which the collector does not
    // scan; root them while class creation may allocate.
    let roots: Vec<i64> = keywords.iter().map(|(_, value)| *value).collect();
    let root = crate::heap::root_values(&roots);
    let created = class_new_multi_impl(
        name, bases, metaclass, methods, attrs, true, false, keywords,
    );
    crate::heap::release_roots(root);
    created
}

/// [`class_new_multi`] without invoking the metaclass `__new__`/`__init__`
/// hooks.
///
/// `type.__new__(mcls, name, bases, namespace)` is the underlying allocator:
/// it constructs the class for `mcls` but must not call `mcls.__new__` again
/// (that is the call the metaclass is currently executing), which would
/// recurse. It *does* run `__set_name__` and the nearest `__init_subclass__`,
/// like CPython's `type.__new__`; the class-header keywords reach it through
/// the hidden namespace channel ([`type_new_with_keywords`]) and are split
/// back out here so they bind the hook instead of becoming attributes.
pub(crate) fn class_new_multi_without_hooks(
    name: String,
    bases: Vec<i64>,
    metaclass: i64,
    methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
) -> i64 {
    let (attrs, keywords) = split_class_keywords(attrs);
    let roots: Vec<i64> = keywords.iter().map(|(_, value)| *value).collect();
    let root = crate::heap::root_values(&roots);
    let created = class_new_multi_impl(
        name, bases, metaclass, methods, attrs, false, false, &keywords,
    );
    crate::heap::release_roots(root);
    created
}

/// `type.__new__` with class-header keywords.
///
/// CPython forwards the keywords of a class header to the new class's
/// `__init_subclass__`; the statically compiled class statement carries them
/// as NUL-prefixed namespace entries that [`split_class_keywords`] removes.
/// A metaclass written in Python (`abc.ABCMeta.__new__`) forwards the header
/// through `super().__new__(mcls, name, bases, ns, **kwds)`, so the keywords
/// must survive `type.__new__` too. They are re-encoded into a copy of the
/// namespace — the caller's mapping is never mutated — and the ordinary
/// allocator path splits them back out.
///
/// A namespace that is not a mapping is passed through unchanged so
/// `type.__new__` reports its usual "argument 3 must be dict" error.
pub(crate) fn type_new_with_keywords(
    metaclass: i64,
    name: i64,
    bases: i64,
    namespace: i64,
    keywords: &[(String, i64)],
) -> i64 {
    if keywords.is_empty() {
        return crate::core::builtins::type_new(metaclass, name, bases, namespace);
    }
    let Some(entries) = as_dict(namespace) else {
        return crate::core::builtins::type_new(metaclass, name, bases, namespace);
    };
    let namespace_copy = dict_new(entries.to_vec());
    let root = crate::heap::root_values(&[namespace_copy]);
    for (keyword, item) in keywords {
        let key = str_alloc(format!("{CLASS_KEYWORD_PREFIX}{keyword}"));
        // The key only lives in this stack slot until `dict_set` stores it in
        // the rooted mapping; root it across that allocation window.
        crate::heap::push_scoped_root(key);
        crate::container::dict_set(namespace_copy, key, *item);
    }
    let result = crate::core::builtins::type_new(metaclass, name, bases, namespace_copy);
    crate::heap::release_roots(root);
    result
}

#[allow(clippy::too_many_arguments)]
fn class_new_multi_impl(
    name: String,
    bases: Vec<i64>,
    metaclass: i64,
    methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
    run_hooks: bool,
    run_prepare: bool,
    keywords: &[(String, i64)],
) -> i64 {
    // PEP 560: special forms (`TypedDict`, `Protocol`, `NamedTuple`,
    // `typing_extensions` fixtures) are ordinary values whose
    // `__mro_entries__` expands them into real classes. Run it before
    // [`normalize_class_base`] collapses a typing alias to its origin: a
    // `typing.Mapping[str, T]` base must expand to `(Mapping, Generic)` so the
    // subclass inherits `Generic.__class_getitem__`, exactly like CPython.
    let (mut bases, original_bases) = match resolve_mro_entries(&name, bases) {
        Some(resolved) => resolved,
        None => return NONE,
    };
    // CPython's `__build_class__` defaults an empty resolved bases tuple to
    // `(object,)`: a `__mro_entries__` hook that returns no bases (`return ()`)
    // still leaves the class with the implicit object ancestor recorded in
    // `__bases__`/`__mro__`. A class declared without any base keeps its
    // existing empty record here; only the hook path is adjusted.
    if bases.is_empty() && original_bases.is_some() {
        bases.push(object_class());
    }
    if let Some(original) = original_bases {
        // CPython's `__build_class__` sets `__orig_bases__` in the namespace
        // after the class body runs, so the declared bases supersede any
        // assignment the body made.
        let original = tuple_new(original);
        // Keep the recorded tuple and every resolved base (a hook may have
        // created fresh classes only this list references) rooted while
        // creation may allocate; `attrs`/`bases` live on the Rust heap, which
        // the collector does not scan.
        let mut keep = Vec::with_capacity(bases.len() + 1);
        keep.push(original);
        keep.extend_from_slice(&bases);
        let root = crate::heap::root_values(&keep);
        let mut attrs = attrs;
        if let Some(entry) = attrs
            .iter_mut()
            .find(|(name, _)| name.as_str() == "__orig_bases__")
        {
            entry.1 = original;
        } else {
            attrs.push(("__orig_bases__".to_string(), original));
        }
        let created = create_class(
            name,
            bases,
            metaclass,
            methods,
            attrs,
            run_hooks,
            run_prepare,
            keywords,
        );
        crate::heap::release_roots(root);
        return created;
    }
    create_class(
        name,
        bases,
        metaclass,
        methods,
        attrs,
        run_hooks,
        run_prepare,
        keywords,
    )
}

/// Installs the record helpers on a class whose body published `_fields`.
///
/// CPython's `NamedTuple` class form and `collections.namedtuple` both expose
/// `_make`, `_replace`/`__replace__` and `_asdict`. The frontend synthesizes
/// the class form with `_fields` as a plain attribute, so the generic native
/// implementations are added here for any class that has the marker and does
/// not already define the methods.
fn install_namedtuple_helpers(
    methods: &mut Vec<(String, i64, MethodKind)>,
    attrs: &[(String, i64)],
) {
    let has_fields = attrs.iter().any(|(name, _)| name == "_fields");
    if !has_fields || methods.iter().any(|(name, _, _)| name == "_make") {
        return;
    }
    let make = native_function_new("collections", "_namedtuple_make", usize::MAX);
    function_set_signature(
        make,
        vec![
            ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "iterable".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
        ],
    );
    function_set_full_entry(
        make,
        crate::modules::collections::namedtuple_make as *const () as usize,
    );
    methods.push(("_make".to_string(), make, MethodKind::Classmethod));

    let replace = native_function_new("collections", "_namedtuple_replace", usize::MAX);
    function_set_signature(
        replace,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "kwargs".to_string(),
                kind: ParamKind::KwArg,
                default: Some(NONE),
            },
        ],
    );
    function_set_full_entry(
        replace,
        crate::modules::collections::namedtuple_replace as *const () as usize,
    );
    methods.push(("_replace".to_string(), replace, MethodKind::Normal));
    methods.push(("__replace__".to_string(), replace, MethodKind::Normal));

    let asdict = native_function_new("collections", "_namedtuple_asdict", usize::MAX);
    function_set_signature(
        asdict,
        vec![ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        }],
    );
    function_set_full_entry(
        asdict,
        crate::modules::collections::namedtuple_asdict as *const () as usize,
    );
    methods.push(("_asdict".to_string(), asdict, MethodKind::Normal));
}

/// Builds the class after base resolution, validation and metaclass selection.
#[allow(clippy::too_many_arguments)]
fn create_class(
    name: String,
    bases: Vec<i64>,
    metaclass: i64,
    mut methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
    run_hooks: bool,
    run_prepare: bool,
    keywords: &[(String, i64)],
) -> i64 {
    install_namedtuple_helpers(&mut methods, &attrs);
    let metaclass = normalize_class_base(metaclass);
    // Normalize every base here too: the class statement's namespace path and
    // `type.__new__` reach this point with the source spelling of a builtin
    // type (`class mysuper(super)`), which must resolve to the cached native
    // class before validation and the C3 merge. Re-normalizing an already
    // resolved class is a no-op.
    let bases: Vec<i64> = bases.into_iter().map(normalize_class_base).collect();
    let definition_order = class_definition_order(&methods, &attrs);
    let resolved = match resolve_metaclass(&bases, metaclass) {
        Ok(meta) => meta,
        Err(message) => return crate::exc::raise_with_message(crate::exc::TYPE_ERROR, &message),
    };
    // CPython's `__build_class__` distinguishes an explicit metaclass *object*
    // from a class: only a class participates in the most-derived computation
    // and allocates through `type.__new__`; any other object — and a class
    // that does not derive from `type` — is simply called with the
    // class-creation arguments. The flag also selects the `<metaclass>`
    // spelling in the `__prepare__` mapping diagnostic.
    let metaclass_is_class = metaclass == NONE || as_class(metaclass).is_some();
    if resolved != NONE && !is_type_metaclass(resolved) {
        // A metaclass that is not `type` owns the base contract: CPython
        // never validates the bases or linearizes them, it just calls the
        // metaclass (`class A(**d)` with `Meta.__new__` returning a tuple is
        // valid even when the bases are plain integers).
        return create_class_via_object_metaclass(
            name,
            bases,
            resolved,
            methods,
            attrs,
            keywords,
            metaclass_is_class,
        );
    }
    for &base in &bases {
        if as_class(base).is_some() {
            if is_cached_type_class(base) && class_display_name(base) == Some("bool") {
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    "type 'bool' is not an acceptable base type",
                );
            }
            continue;
        }
        if is_extension_type(base) {
            let Some(state) = as_ext_object(base) else {
                continue;
            };
            match crate::capi::extension_type_layout(state.object as usize) {
                Ok((_basicsize, _itemsize, constructible)) if constructible => continue,
                Ok(_) => {
                    return crate::exc::raise_with_message(
                        crate::exc::TYPE_ERROR,
                        &format!(
                            "extension type '{}' cannot be used as a Hydro base: it defines \
                             neither tp_new nor a callable constructor",
                            state.type_name
                        ),
                    )
                }
                Err(message) => {
                    return crate::exc::raise_with_message(crate::exc::TYPE_ERROR, &message)
                }
            }
        }
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "class base of '{name}' must be a class object or None, got '{}'",
                type_name_of(base)
            ),
        );
    }
    // CPython rejects a repeated base before linearizing (`class C(A, A)`).
    // The check runs after `__mro_entries__` expansion, so an alias that
    // expands to an already-present base reports the same error.
    for (index, &base) in bases.iter().enumerate() {
        if base == NONE || !bases[..index].contains(&base) {
            continue;
        }
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "duplicate base class {}",
                match class_display_name(base) {
                    Some(display) => display.to_string(),
                    None => type_name_of(base),
                }
            ),
        );
    }
    // CPython calls the metaclass `mro()` override (instead of its C3
    // implementation) when the created class's type is not exactly `type`.
    // The default linearization is still computed first: it is the value the
    // new class sees while the override runs (`super().mro()`), and native
    // metaclasses such as `abc.ABCMeta` inherit type's `mro()` unchanged.
    let custom_mro = resolved != NONE && !is_native_type_class_exact(resolved);
    let default_mro = match compute_mro(&bases) {
        Some(mro) => mro,
        None => {
            let names: Vec<String> = bases.iter().map(|&base| type_name_of(base)).collect();
            return crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!(
                    "Cannot create a consistent method resolution order (MRO) for bases {}",
                    names.join(", ")
                ),
            );
        }
    };
    let (slots, has_dict) = match parse_slots(&attrs) {
        Ok(Some((slots, has_dict))) => (slots, has_dict),
        Ok(None) => (Vec::new(), true),
        Err(message) => return crate::exc::raise_with_message(crate::exc::TYPE_ERROR, &message),
    };
    // A class statement publishes a bare `__qualname__` in its namespace when
    // the compiler cannot know the runtime scope. Qualify it against the
    // defining function here (`outer.<locals>.LocalClass`) and use the same
    // name for every method's `__qualname__`. `type(name, bases, ns)` carries
    // no `__qualname__` and keeps CPython's bare name.
    let declared_qualname = attrs
        .iter()
        .find_map(|(attr_name, item)| (attr_name.as_str() == "__qualname__").then_some(*item))
        .and_then(as_str)
        .map(str::to_string);
    let effective_qualname = match declared_qualname.as_deref() {
        Some(declared) if declared == name.as_str() => Some(match class_definition_scope() {
            Some(scope) => format!("{}.<locals>.{}", qualify_scope(&scope), name),
            None => name.clone(),
        }),
        Some(declared) => Some(declared.to_string()),
        None => None,
    };
    let base = bases.first().copied().unwrap_or(NONE);
    // `__classcell__` is the class body's implicit `__class__` cell. CPython
    // consumes it in `type.__new__` (it never shows up in the class `__dict__`)
    // and fills it once the class object exists, which is what lets a
    // zero-argument `super()` name the class whose body contains it.
    let class_cell = attrs
        .iter()
        .find(|(attr_name, _)| attr_name.as_str() == "__classcell__")
        .map(|(_, cell)| *cell);
    if let Some(cell) = class_cell {
        if !is_cell(cell) {
            return crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!(
                    "__classcell__ must be a nonlocal cell, not <class '{}'>",
                    type_name_of(cell)
                ),
            );
        }
    }
    // A metaclass subclass may implement `__new__`/`__init__`; both receive
    // `(name, bases, namespace)`. The namespace mirrors the frozen class body.
    // The native `type.__new__` entry every metaclass inherits is the default
    // allocator, not a hook the generated-function trampoline can run.
    let has_new = run_hooks
        && resolved != NONE
        && class_member(resolved, "__new__").is_some_and(|(_, function)| {
            !function_signature(function).is_empty() && function_full_entry(function) != 0
        });
    // `object.__init__` is inherited by every metaclass now that the protocol
    // slots are visible; it is the no-op default, not a hook the metaclass
    // declares, so do not allocate the class-creation arguments for it.
    let init_hook = if run_hooks && resolved != NONE {
        class_member(resolved, "__init__").filter(|(_, function)| !is_object_init(*function))
    } else {
        None
    };
    // The hook a subclass inherits is resolved against the final MRO, which
    // the custom-metaclass `mro()` result may change; see below.
    // A class statement runs the metaclass's `__prepare__` before the body
    // and passes its returned mapping to `__new__`/`__init__`. The compiled
    // body has already evaluated its values, so populate that mapping here
    // (EnumDict records members through `__setitem__`). `type(name, bases,
    // namespace, **kwds)` does not call `__prepare__`; `run_prepare` keeps
    // the two paths distinct and prevents EnumType's internal `type(...)`
    // call from recursing through its own prepare hook.
    let namespace = if run_prepare && resolved != NONE {
        prepare_class_namespace(resolved, &name, &bases, keywords, metaclass_is_class)
    } else {
        dict_new(Vec::new())
    };
    let namespace_root = crate::heap::root_values(&[namespace]);
    // Publish the frozen body in the single definition order shared with
    // `Cls.__dict__`; an attribute wins over a same-named method because the
    // class statement inserted it last. Resolve each name through one map
    // instead of rescanning both tables per name (quadratic for generated
    // classes with tens of thousands of members).
    let mut body_values: HashMap<&str, i64> = HashMap::with_capacity(definition_order.len());
    for (body_name, value) in &attrs {
        body_values.entry(body_name.as_str()).or_insert(*value);
    }
    for (body_name, function, _) in &methods {
        body_values.entry(body_name.as_str()).or_insert(*function);
    }
    for body_name in &definition_order {
        let Some(&value) = body_values.get(body_name.as_str()) else {
            continue;
        };
        let key = str_alloc(body_name.clone());
        crate::container::subscript_set(namespace, key, value);
        if crate::exc::pending() {
            crate::heap::release_roots(namespace_root);
            return NONE;
        }
    }
    let hook_arguments = if has_new || init_hook.is_some() {
        Some(metaclass_hook_arguments(&name, &bases, namespace))
    } else {
        None
    };
    let mut created = NONE;
    if let Some(arguments) = hook_arguments.as_ref().filter(|_| has_new) {
        let result = invoke_metaclass_hook(resolved, "__new__", resolved, arguments, keywords);
        if crate::exc::pending() {
            crate::heap::release_roots(namespace_root);
            return NONE;
        }
        if as_class(result).is_some() {
            created = result;
            // The metaclass rebuilt the class from the namespace mapping,
            // which cannot carry a method's binding kind. Put the class plan's
            // `@property`/`@classmethod`/`@staticmethod` bindings back.
            restore_method_kinds(created, &methods);
        } else {
            // CPython honors the metaclass's result as-is. A `__new__` that
            // returns `None` (or any non-class) makes the class statement bind
            // that value; no class is allocated and no subclass hooks run.
            crate::heap::release_roots(namespace_root);
            return result;
        }
    }
    let set_name_methods = methods.clone();
    let set_name_attrs = attrs.clone();
    // Whether this call is the one allocating the class (Hydro's
    // `type.__new__`). A class a metaclass `__new__` returned was built by its
    // own `type.__new__`, which already ran `__set_name__` and
    // `__init_subclass__`; running them here would call the user hooks twice.
    let allocated_here = created == NONE;
    if allocated_here {
        // `__classcell__` is the class body's closure cell, not a class
        // attribute: CPython drops it from the namespace it builds.
        let mut class_attrs = attrs;
        if class_cell.is_some() {
            class_attrs.retain(|(attr_name, _)| attr_name.as_str() != "__classcell__");
        }
        created = allocate_class(
            name,
            base,
            bases,
            default_mro,
            resolved,
            methods,
            class_attrs,
            slots,
            has_dict,
            definition_order,
        );
        // `__classcell__` is filled before the MRO is computed, so a custom
        // metaclass `mro()` can already read `__class__` from the class body
        // (CPython's `type_new_set_attrs` runs before `PyType_Ready`).
        if let Some(cell) = class_cell {
            cell_set(cell, created);
        }
        if custom_mro {
            match call_custom_mro(created) {
                CustomMro::Ancestors(mro) => set_class_mro(created, mro),
                CustomMro::Raised => {
                    crate::heap::release_roots(namespace_root);
                    return NONE;
                }
                CustomMro::Invalid(message) => {
                    crate::heap::release_roots(namespace_root);
                    return crate::exc::raise_with_message(crate::exc::TYPE_ERROR, &message);
                }
            }
        }
        register_framework_class(created);
        // CPython's `type.__new__` makes a class that defines `__eq__` but no
        // `__hash__` unhashable: class creation implicitly stores
        // `__hash__ = None`. The check looks at the class's *own* namespace,
        // so an explicit hash (including `__hash__ = None`) and dataclass
        // overrides win, and inherited `__eq__` does not trigger it.
        if class_own_lookup(created, "__eq__").is_some()
            && class_own_lookup(created, "__hash__").is_none()
        {
            class_set_attr(created, "__hash__".to_string(), NONE);
        }
    }
    // The new class is not reachable from any root yet, and the hooks below run
    // user code that may allocate and collect.
    let created_root = crate::heap::root_values(std::slice::from_ref(&created));
    if let Some(qualname) = &effective_qualname {
        record_class_scope(qualname);
        if as_class(created).is_some() {
            let current = class_qualname(created).map(str::to_string);
            if current.as_deref() != Some(qualname.as_str()) {
                let text = str_alloc(qualname.clone());
                let roots = crate::heap::root_values(std::slice::from_ref(&text));
                class_set_attr(created, "__qualname__".to_string(), text);
                crate::heap::release_roots(roots);
                if crate::exc::pending() {
                    crate::heap::release_roots(created_root);
                    crate::heap::release_roots(namespace_root);
                    return NONE;
                }
            }
            for (method_name, function, _) in &set_name_methods {
                function_set_class_qualname(*function, format!("{qualname}.{method_name}"));
            }
            for (attr_name, item) in &set_name_attrs {
                let target = if as_function(*item).is_some() {
                    Some(*item)
                } else if let Some(state) = as_descriptor(*item) {
                    matches!(
                        state.kind,
                        DescriptorKind::Classmethod | DescriptorKind::Staticmethod
                    )
                    .then_some(state.target)
                } else {
                    None
                };
                if let Some(function) = target {
                    function_set_class_qualname(function, format!("{qualname}.{attr_name}"));
                }
            }
        }
    }
    // CPython's `type.__new__` calls `__set_name__` on every descriptor in
    // the class namespace before `__init_subclass__` and before the metaclass
    // `__init__` runs. This is the hook EnumType uses to turn `_proto_member`
    // placeholders into members.
    if allocated_here {
        for (method_name, function, _) in &set_name_methods {
            call_set_name(created, *function, method_name);
            if crate::exc::pending() {
                crate::heap::release_roots(created_root);
                crate::heap::release_roots(namespace_root);
                return NONE;
            }
        }
        for (attr_name, value) in &set_name_attrs {
            call_set_name(created, *value, attr_name);
            if crate::exc::pending() {
                crate::heap::release_roots(created_root);
                crate::heap::release_roots(namespace_root);
                return NONE;
            }
        }
        // CPython's `ABCMeta.__new__` computes `__abstractmethods__` as soon as
        // `type.__new__` (which ran `__set_name__` above) returns, so a
        // descriptor whose `__isabstractmethod__` truth test raises aborts the
        // class statement. Materializing here keeps that observable ordering
        // for native ABCs; the call is a no-op for non-ABC classes.
        crate::modules::abc::materialize_abstract_methods(created);
        if crate::exc::pending() {
            crate::heap::release_roots(created_root);
            crate::heap::release_roots(namespace_root);
            return NONE;
        }
        // `__init_subclass__` is called with the new class as `cls` and the
        // class-header keywords, after `__set_name__`. CPython evaluates
        // `super(new_class, new_class).__init_subclass__(**kwds)`, so the
        // search starts after the new class in its final linearization.
        let mut init_subclass = class_mro(created).into_iter().skip(1).find_map(|ancestor| {
            class_own_lookup(ancestor, "__init_subclass__").map(|entry| (ancestor, entry))
        });
        if init_subclass.is_none() {
            // A class written without bases has an empty linearization here,
            // but CPython still inherits `object.__init_subclass__` (which
            // rejects class-header keywords); consult the implicit `object`
            // ancestor directly, as `class_lookup` does.
            if let Some(object) = cached_object_class() {
                init_subclass = class_own_lookup(object, "__init_subclass__")
                    .or_else(|| object_protocol_slot("__init_subclass__"))
                    .map(|entry| (object, entry));
            }
        }
        if let Some((owner, entry)) = init_subclass {
            let _ = call_init_subclass(created, owner, entry, keywords);
            if crate::exc::pending() {
                crate::heap::release_roots(created_root);
                crate::heap::release_roots(namespace_root);
                return NONE;
            }
        }
    }
    // `__init__` runs after creation and may mutate the new class namespace
    // (the overlay accepts runtime assignment). It receives the class-header
    // keywords too, like CPython.
    if let (Some((kind, function)), Some(arguments)) = (init_hook, &hook_arguments) {
        let _ = invoke_metaclass_hook_with(
            resolved, "__init__", kind, function, created, arguments, keywords,
        );
        if crate::exc::pending() {
            crate::heap::release_roots(created_root);
            crate::heap::release_roots(namespace_root);
            return NONE;
        }
    }
    crate::heap::release_roots(created_root);
    crate::heap::release_roots(namespace_root);
    created
}

/// Calls the nearest ancestor's `__init_subclass__` for a freshly created
/// class.
///
/// CPython evaluates `super(new_class, new_class).__init_subclass__(**kwds)`,
/// so a plain function binds the *new* class as its first argument (the hook is
/// an implicit classmethod), a `staticmethod` binds nothing, and the method
/// receives the class-header keywords by name. `owner` is the ancestor that
/// declares the hook: a `super()` inside its body continues after that class.
fn call_init_subclass(
    new_class: i64,
    owner: i64,
    entry: ClassEntry,
    keywords: &[(String, i64)],
) -> i64 {
    let _defining_guard = crate::core::methods::DefiningClassGuard::enter(owner);
    let (kind, function) = match entry {
        ClassEntry::Method(kind, function) => (kind, function),
        ClassEntry::Attr(item) => match as_descriptor(item) {
            Some(state) if state.kind == DescriptorKind::Staticmethod => {
                (MethodKind::Staticmethod, state.target)
            }
            Some(state) if state.kind == DescriptorKind::Classmethod => {
                (MethodKind::Classmethod, state.target)
            }
            _ if as_function(item).is_some() => (MethodKind::Normal, item),
            // A property or non-callable entry cannot be run as the hook; the
            // class protocol keeps CPython's "no keywords" default.
            _ => {
                if keywords.is_empty() {
                    return NONE;
                }
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!(
                        "{}.__init_subclass__() takes no keyword arguments",
                        class_display_name(new_class).unwrap_or("object")
                    ),
                );
            }
        },
    };
    if !function_signature(function).is_empty() && function_full_entry(function) != 0 {
        return crate::core::methods::call_user_method(
            new_class,
            new_class,
            kind,
            function,
            "__init_subclass__",
            &[],
            keywords,
        );
    }
    // Native hooks (including `object.__init_subclass__`, which Hydro installs
    // as a classmethod on its native `object` class) accept the class
    // positionally and refuse the class-header keywords. CPython's typing
    // internals use the private `_root` keyword for their special-form
    // mixins; the native typing shim has no `_Final.__init_subclass__`.
    if !keywords.is_empty() {
        if keywords.iter().all(|(name, _)| name == "_root") {
            return NONE;
        }
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "{}.__init_subclass__() takes no keyword arguments",
                class_display_name(new_class).unwrap_or("object")
            ),
        );
    }
    if kind == MethodKind::Staticmethod {
        return NONE;
    }
    let arguments = [new_class];
    crate::core::builtins::call(function, arguments.len(), arguments.as_ptr())
}

/// Restores a class plan's method binding kinds on a class a metaclass built.
///
/// CPython hands a metaclass `__new__` the class-body namespace, whose entries
/// for decorated methods are the descriptors the decorators produced. Hydro
/// records the binding kind on the class plan instead, so that namespace holds
/// the bare function; a metaclass that rebuilds the class with
/// `type.__new__(mcls, name, bases, namespace)` therefore gets an ordinary
/// method back. Re-apply the plan's kind for every name the metaclass kept as
/// the same function value: `enum.EnumType.__new__` does exactly that, and
/// without this `enum.Enum`'s `name`/`value`/`_missing_` and every user enum's
/// own accessors lose their binding.
///
/// A name the metaclass replaced, renamed or removed is left untouched.
fn restore_method_kinds(class: i64, methods: &[(String, i64, MethodKind)]) {
    if methods
        .iter()
        .all(|(_, _, kind)| *kind == MethodKind::Normal)
    {
        return;
    }
    if !is_heap(class) || (class & !TAG_MASK) == 0 {
        return;
    }
    // SAFETY: `class` is a live runtime class reachable from the executing
    // program, and the runtime thread is the only mutator of a class payload.
    let obj = unsafe { &mut *((class & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_CLASS {
        return;
    }
    let ObjDataMut::Class(state) = obj.data_mut() else {
        return;
    };
    for (name, function, kind) in methods {
        if *kind == MethodKind::Normal {
            continue;
        }
        if let Some(entry) = state
            .methods
            .iter_mut()
            .find(|entry| entry.0.as_str() == name.as_str())
        {
            // Only entries the metaclass kept unchanged: a function it
            // installed itself decides its own binding.
            if entry.1 == *function {
                entry.2 = *kind;
            }
        }
    }
}

/// Calls `value.__set_name__(owner, name)` when the value defines it.
///
/// CPython uses `_PyObject_LookupSpecial`, so a value whose type does not
/// provide the hook is skipped without calling anything. Any exception the hook
/// raises propagates to the caller (and aborts class creation) — including an
/// `AttributeError` raised *inside* the hook, which is not mistaken for a
/// missing hook.
fn call_set_name(owner: i64, value: i64, name: &str) {
    // CPython resolves the hook with `_PyObject_LookupSpecial`: the search runs
    // over the value's type (its MRO) and never through the instance
    // dictionary or an instance `__getattr__`. A descriptor class that only
    // defines `__getattr__` therefore has no `__set_name__`, exactly like
    // CPython. Deciding the type first also keeps an ordinary value from
    // generating (and tracing) a transient `AttributeError`. A class value is
    // probed through its metaclass; opaque extension objects, whose type is
    // only known to the extension, keep the raising probe.
    let hook_possible = if let Some(class) = instance_class_value(value) {
        Some(class_lookup(class, "__set_name__").is_some())
    } else if as_class(value).is_some() {
        let metaclass = class_metaclass(value);
        Some(metaclass != NONE && class_lookup(metaclass, "__set_name__").is_some())
    } else if as_ext_object(value).is_some() {
        None
    } else {
        Some(false)
    };
    if hook_possible == Some(false) {
        return;
    }
    let has_hook = match hook_possible {
        Some(found) => found,
        None => {
            let probed = crate::core::methods::hasattr(value, b"__set_name__".as_ptr(), 12);
            if crate::exc::pending() {
                // A non-`AttributeError` failure during the lookup propagates
                // and aborts class creation.
                return;
            }
            probed == TRUE
        }
    };
    if !has_hook {
        return;
    }
    let name_value = str_alloc(name.to_string());
    let root = crate::heap::root_values(&[owner, name_value]);
    let arguments = [owner, name_value];
    let _ = crate::core::methods::call(
        value,
        b"__set_name__".as_ptr(),
        12,
        arguments.len(),
        arguments.as_ptr(),
    );
    if crate::exc::pending() {
        // PEP 678: the hook's exception keeps propagating, annotated with the
        // class, the attribute and the descriptor that failed. This mirrors
        // CPython's `_PyErr_FormatNote` in `type_new_set_names`.
        let note = format!(
            "Error calling __set_name__ on '{}' instance '{}' in '{}'",
            type_name_of(value),
            name,
            class_display_name(owner).unwrap_or("object"),
        );
        crate::exc::add_pending_note(&note);
    }
    crate::heap::release_roots(root);
}

/// Builds the `(name, bases, namespace)` argument list for a metaclass hook.
fn metaclass_hook_arguments(name: &str, bases: &[i64], namespace: i64) -> Vec<i64> {
    let name_value = str_alloc(name.to_string());
    let bases_value = tuple_new(bases.to_vec());
    let root = crate::heap::root_values(&[name_value, bases_value]);
    let arguments = vec![name_value, bases_value, namespace];
    crate::heap::release_roots(root);
    arguments
}

/// Runs `metaclass.__prepare__(name, bases, **kwds)` and returns the mapping
/// the class body must populate. A metaclass without a Python `__prepare__`
/// (including native `type`) gets a fresh dict; an invalid return value is a
/// `TypeError`, matching CPython's class creation protocol.
fn prepare_class_namespace(
    metaclass: i64,
    name: &str,
    bases: &[i64],
    keywords: &[(String, i64)],
    metaclass_is_class: bool,
) -> i64 {
    if let Some((kind, function)) = class_member(metaclass, "__prepare__") {
        if !function_signature(function).is_empty() && function_full_entry(function) != 0 {
            let name_value = str_alloc(name.to_string());
            let bases_value = tuple_new(bases.to_vec());
            let root = crate::heap::root_values(&[name_value, bases_value]);
            let namespace = invoke_metaclass_hook_with(
                metaclass,
                "__prepare__",
                kind,
                function,
                metaclass,
                &[name_value, bases_value],
                keywords,
            );
            crate::heap::release_roots(root);
            if crate::exc::pending() {
                return NONE;
            }
            return validate_class_namespace(metaclass, namespace, metaclass_is_class);
        }
    }
    dict_new(Vec::new())
}

/// Whether `class` is a metaclass that derives from the native `type`.
///
/// A normal class never has `type` in its base chain (it is the class's
/// *metaclass*), so finding the cached native `type` ancestor identifies the
/// classes CPython routes through `type.__new__`. Any other resolved
/// metaclass — a plain class (`class Meta(int)`), or a non-class object
/// (`metaclass=BadMeta()`) — is called directly instead.
fn is_type_metaclass(class: i64) -> bool {
    is_native_type_class_exact(class) || class_mro_iter(class, is_native_type_class_exact)
}

/// Whether `class` is exactly the cached native `type` class (CPython's
/// `Py_IS_TYPE(t, &PyType_Type)`), the case that uses the C3 implementation
/// instead of a metaclass `mro()` override.
fn is_native_type_class_exact(class: i64) -> bool {
    is_cached_type_class(class) && class_display_name(class) == Some("type")
}

/// Result of invoking a metaclass `mro()` override.
enum CustomMro {
    /// The linearization with the leading class itself removed, matching
    /// [`ClassState::mro`]'s ancestor-only representation.
    Ancestors(Vec<i64>),
    /// `mro()` raised; the exception stays pending.
    Raised,
    /// `mro()` returned something that is not a sequence of classes (or an
    /// empty one); the message is CPython's `TypeError` text.
    Invalid(String),
}

/// Calls the new class's `mro()` override and validates the result.
fn call_custom_mro(created: i64) -> CustomMro {
    let result = crate::core::methods::call(created, b"mro".as_ptr(), 3, 0, std::ptr::null());
    if crate::exc::pending() {
        return CustomMro::Raised;
    }
    let items = as_list(result)
        .map(|items| items.to_vec())
        .or_else(|| as_tuple(result).map(|items| items.to_vec()));
    let Some(items) = items else {
        return CustomMro::Invalid(format!(
            "mro() returned a non-class ('{}')",
            type_name_of(result)
        ));
    };
    if items.is_empty() {
        return CustomMro::Invalid("type MRO must not be empty".to_string());
    }
    let mut ancestors = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        if as_class(item).is_none() {
            return CustomMro::Invalid(format!(
                "mro() returned a non-class ('{}')",
                type_name_of(item)
            ));
        }
        // The stored linearization excludes the class itself.
        if index == 0 && item == created {
            continue;
        }
        ancestors.push(item);
    }
    CustomMro::Ancestors(ancestors)
}

/// Replaces a class's ancestor linearization with a metaclass `mro()` result.
fn set_class_mro(class: i64, mro: Vec<i64>) {
    if !is_heap(class) || (class & !TAG_MASK) == 0 {
        return;
    }
    // SAFETY: `class` is a live runtime class reachable from the executing
    // program, and the runtime thread is the only mutator of its payload.
    let obj = unsafe { &mut *((class & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_CLASS {
        return;
    }
    if let ObjDataMut::Class(state) = obj.data_mut() {
        state.mro = mro;
        // The cached marker bits cover the linearization's ancestors; a
        // metaclass-supplied MRO may replace those ancestors entirely.
        state.marker_bits = state.own_markers
            | state.mro.iter().copied().fold(0u32, |bits, ancestor| {
                if ancestor == class {
                    return bits;
                }
                bits | as_class(ancestor).map_or(0, |ancestor| class_attr_markers(&ancestor.attrs))
            });
        bump_class_epoch();
    }
}

/// Registers a fully built class with the framework subclass registries.
///
/// This runs after the linearization is final, because a metaclass `mro()`
/// override may change which bases the class inherits from.
fn register_framework_class(class: i64) {
    let linearized = builtin_type_class(class).unwrap_or(class);
    if as_class(linearized).is_some_and(|state| {
        state
            .mro
            .iter()
            .any(|&base| class_method(base, "__unittest_case__").is_some())
    }) {
        crate::modules::unittest::register(class);
    }
    if as_class(class).is_some() {
        crate::modules::pytest::register_class(class);
    }
}

/// Calls a non-`type` metaclass with CPython's class-creation protocol.
///
/// The `__prepare__` hook (looked up on the object itself, so a non-class
/// metaclass instance works) produces the namespace, the frozen class body is
/// published into it in definition order, and the metaclass is called with
/// `(name, bases, namespace, **kwds)`. Its return value is used as the class
/// statement's binding even when it is not a class, exactly like CPython.
#[allow(clippy::too_many_arguments)]
fn create_class_via_object_metaclass(
    name: String,
    bases: Vec<i64>,
    metaclass: i64,
    methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
    keywords: &[(String, i64)],
    metaclass_is_class: bool,
) -> i64 {
    let definition_order = class_definition_order(&methods, &attrs);
    let namespace =
        prepare_object_namespace(metaclass, &name, &bases, keywords, metaclass_is_class);
    if crate::exc::pending() {
        return NONE;
    }
    let namespace_root = crate::heap::root_values(&[namespace]);
    for body_name in &definition_order {
        let Some(value) = class_body_value(body_name, &methods, &attrs) else {
            continue;
        };
        let key = str_alloc(body_name.clone());
        crate::container::subscript_set(namespace, key, value);
        if crate::exc::pending() {
            crate::heap::release_roots(namespace_root);
            return NONE;
        }
    }
    let name_value = str_alloc(name);
    let bases_value = tuple_new(bases);
    let root = crate::heap::root_values(&[name_value, bases_value]);
    let arguments = [name_value, bases_value, namespace];
    let mut pair_args: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (keyword, item) in keywords {
        pair_args.push(str_alloc(keyword.clone()));
        pair_args.push(*item);
    }
    let pair_root = crate::heap::root_values(&pair_args);
    let result = crate::core::builtins::call_kw(
        metaclass,
        arguments.len(),
        arguments.as_ptr(),
        keywords.len(),
        pair_args.as_ptr(),
    );
    crate::heap::release_roots(pair_root);
    crate::heap::release_roots(root);
    crate::heap::release_roots(namespace_root);
    result
}

/// Runs `metaclass.__prepare__(name, bases, **kwds)` for a non-`type`
/// metaclass, whose hook is resolved through ordinary attribute lookup (the
/// metaclass may be a class not deriving from `type`, or an instance).
fn prepare_object_namespace(
    metaclass: i64,
    name: &str,
    bases: &[i64],
    keywords: &[(String, i64)],
    metaclass_is_class: bool,
) -> i64 {
    let prepare = crate::core::methods::getattr(metaclass, b"__prepare__".as_ptr(), 11);
    if crate::exc::pending() {
        if crate::exc::pending_tag() == i64::from(crate::exc::ATTRIBUTE_ERROR) {
            crate::exc::clear();
            return dict_new(Vec::new());
        }
        return NONE;
    }
    if prepare == NONE {
        return dict_new(Vec::new());
    }
    let name_value = str_alloc(name.to_string());
    let bases_value = tuple_new(bases.to_vec());
    let root = crate::heap::root_values(&[name_value, bases_value]);
    let arguments = [name_value, bases_value];
    let mut pair_args: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (keyword, item) in keywords {
        pair_args.push(str_alloc(keyword.clone()));
        pair_args.push(*item);
    }
    let pair_root = crate::heap::root_values(&pair_args);
    let namespace = crate::core::builtins::call_kw(
        prepare,
        arguments.len(),
        arguments.as_ptr(),
        keywords.len(),
        pair_args.as_ptr(),
    );
    crate::heap::release_roots(pair_root);
    crate::heap::release_roots(root);
    if crate::exc::pending() {
        return NONE;
    }
    validate_class_namespace(metaclass, namespace, metaclass_is_class)
}

/// Rejects a `__prepare__` result that is not a mapping, with CPython's
/// message (`BadMeta.__prepare__() must return a mapping, not NoneType`).
fn validate_class_namespace(metaclass: i64, namespace: i64, metaclass_is_class: bool) -> i64 {
    if is_mapping_namespace(namespace) {
        return namespace;
    }
    let who = if metaclass_is_class {
        class_display_name(metaclass)
            .map(str::to_string)
            .unwrap_or_else(|| "<metaclass>".to_string())
    } else {
        "<metaclass>".to_string()
    };
    crate::exc::raise_with_message(
        crate::exc::TYPE_ERROR,
        &format!(
            "{who}.__prepare__() must return a mapping, not {}",
            type_name_of(namespace)
        ),
    )
}

/// Whether `value` can serve as a class-body namespace (`PyMapping_Check`:
/// a mapping-like object accepts item access).
fn is_mapping_namespace(value: i64) -> bool {
    if dict_data(value).is_some() {
        return true;
    }
    let class = type_class(value);
    is_native_dict_subclass(class)
        || class_lookup(class, "__getitem__").is_some()
        || class_lookup(class, "__setitem__").is_some()
}

/// Calls a metaclass hook method (`__new__`/`__init__`) with `receiver` bound
/// as the first positional argument unless the hook is a staticmethod.
///
/// Only generated user methods run this way; a native/property entry is
/// ignored so class creation never invokes runtime internals by accident.
fn invoke_metaclass_hook(
    metaclass: i64,
    name: &str,
    receiver: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    let Some((kind, function)) = class_member(metaclass, name) else {
        return NONE;
    };
    invoke_metaclass_hook_with(metaclass, name, kind, function, receiver, args, keywords)
}

#[allow(clippy::too_many_arguments)]
fn invoke_metaclass_hook_with(
    metaclass: i64,
    name: &str,
    kind: MethodKind,
    function: i64,
    receiver: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    if function_signature(function).is_empty() || function_full_entry(function) == 0 {
        return NONE;
    }
    let kind = match kind {
        // `type.__call__` passes the metaclass as the first argument to a
        // Python `__new__` even though the class body treats `__new__` as a
        // static method. Keep that binding for metaclass construction.
        MethodKind::Staticmethod if name != "__new__" => MethodKind::Staticmethod,
        _ => MethodKind::Normal,
    };
    // The hook is a method of `metaclass`; zero-argument `super()` inside it
    // must start after that class in the MRO.
    let _defining_guard = crate::core::methods::DefiningClassGuard::enter(metaclass);
    crate::core::methods::call_user_method(
        receiver, metaclass, kind, function, name, args, keywords,
    )
}

/// Allocates the class object and registers framework subclasses.
#[allow(clippy::too_many_arguments)]
fn allocate_class(
    name: String,
    base: i64,
    bases: Vec<i64>,
    mro: Vec<i64>,
    metaclass: i64,
    methods: Vec<(String, i64, MethodKind)>,
    attrs: Vec<(String, i64)>,
    slots: Vec<String>,
    has_dict: bool,
    definition_order: Vec<String>,
) -> i64 {
    let own_markers = class_attr_markers(&attrs);
    let marker_bits = mro.iter().copied().fold(own_markers, |bits, ancestor| {
        bits | as_class(ancestor).map_or(0, |state| class_attr_markers(&state.attrs))
    });
    let mut method_positions = NameMap::with_capacity_and_hasher(methods.len(), Default::default());
    for (position, (name, _, _)) in methods.iter().enumerate() {
        method_positions.entry(name.clone()).or_insert(position);
    }
    let mut attr_positions = NameMap::with_capacity_and_hasher(attrs.len(), Default::default());
    for (position, (name, _)) in attrs.iter().enumerate() {
        attr_positions.entry(name.clone()).or_insert(position);
    }
    let class = alloc(
        KIND_CLASS,
        ObjData::Class(ClassState {
            name,
            base,
            bases,
            mro,
            metaclass,
            methods,
            method_positions,
            attrs,
            definition_order,
            attr_positions,
            overlay: Attributes::new(),
            deleted: Mutex::new(Vec::new()),
            has_deleted: AtomicBool::new(false),
            slots,
            has_dict,
            own_markers,
            marker_bits,
        }),
    );
    // Native class builders keep the fresh class in Rust locals while they
    // allocate its members; see `heap::note_recent`.
    crate::heap::note_recent(class);
    class
}

/// ABI body of `hydro_class_new_multi`.
///
/// Decodes the same method/attribute buffers as `hydro_class_new`, resolves
/// the bases and optional metaclass, and creates the class. Malformed buffers
/// report a tagged `TypeError` and return `NONE`; nothing here panics.
#[allow(clippy::not_unsafe_ptr_arg_deref, clippy::too_many_arguments)]
pub(crate) fn class_new_multi_abi(
    name_ptr: *const u8,
    name_len: usize,
    bases_ptr: *const i64,
    base_count: usize,
    metaclass: i64,
    names_ptr: *const i64,
    funcs_ptr: *const i64,
    kinds_ptr: *const i64,
    method_count: usize,
    attr_names_ptr: *const i64,
    attr_values_ptr: *const i64,
    attr_count: usize,
) -> i64 {
    if name_ptr.is_null() || name_len == 0 || name_len > isize::MAX as usize {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "class name must be a non-empty string",
        );
    }
    // SAFETY: ABI contract: `name_ptr..name_ptr+name_len` is readable.
    let name = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name_ptr, name_len) })
        .into_owned();
    if name.is_empty() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "class name must be a non-empty string",
        );
    }
    let mut bases: Vec<i64> = Vec::with_capacity(base_count.min(64));
    if base_count > 0 {
        if bases_ptr.is_null() || base_count > isize::MAX as usize / std::mem::size_of::<i64>() {
            return crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!("class definition received {base_count} base(s) without a base buffer"),
            );
        }
        // SAFETY: ABI contract: `bases_ptr` holds `base_count` readable values.
        bases.extend_from_slice(unsafe { std::slice::from_raw_parts(bases_ptr, base_count) });
    }
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(method_count.min(256));
    if method_count > 0 {
        if names_ptr.is_null()
            || funcs_ptr.is_null()
            || kinds_ptr.is_null()
            || method_count > isize::MAX as usize / std::mem::size_of::<(String, i64, MethodKind)>()
        {
            return crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!(
                    "class definition received {method_count} method(s) without a method buffer"
                ),
            );
        }
        // SAFETY: ABI contract: three buffers hold `method_count` readable entries.
        let names = unsafe { std::slice::from_raw_parts(names_ptr, method_count) };
        let funcs = unsafe { std::slice::from_raw_parts(funcs_ptr, method_count) };
        let kinds = unsafe { std::slice::from_raw_parts(kinds_ptr, method_count) };
        for ((name_value, function), kind_tag) in names.iter().zip(funcs).zip(kinds) {
            let Some(method_name) = as_str(*name_value) else {
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    "class method name must be a string",
                );
            };
            if method_name.is_empty() {
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    "class method name must not be empty",
                );
            }
            if as_function(*function).is_none() {
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!("class method '{method_name}' is not a function"),
                );
            }
            let Some(kind) = MethodKind::from_abi_tag(*kind_tag) else {
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!("class method '{method_name}' has an unknown method kind"),
                );
            };
            match methods
                .iter()
                .position(|(existing, _, _)| existing.as_str() == method_name)
            {
                Some(index) => {
                    methods[index].1 = *function;
                    methods[index].2 = kind;
                }
                None => methods.push((method_name.to_string(), *function, kind)),
            }
        }
    }
    let mut attrs: Vec<(String, i64)> = Vec::with_capacity(attr_count.min(256));
    if attr_count > 0 {
        if attr_names_ptr.is_null()
            || attr_values_ptr.is_null()
            || attr_count > isize::MAX as usize / std::mem::size_of::<(String, i64)>()
        {
            return crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!(
                    "class definition received {attr_count} attribute(s) without an attribute buffer"
                ),
            );
        }
        // SAFETY: ABI contract: both buffers hold `attr_count` readable values.
        let attr_names = unsafe { std::slice::from_raw_parts(attr_names_ptr, attr_count) };
        let attr_values = unsafe { std::slice::from_raw_parts(attr_values_ptr, attr_count) };
        for (name_value, attr_value) in attr_names.iter().zip(attr_values) {
            let Some(attr_name) = as_str(*name_value) else {
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    "class attribute name must be a string",
                );
            };
            if attr_name.is_empty() {
                return crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    "class attribute name must not be empty",
                );
            }
            match attrs
                .iter()
                .position(|(existing, _)| existing.as_str() == attr_name)
            {
                Some(index) => attrs[index].1 = *attr_value,
                None => attrs.push((attr_name.to_string(), *attr_value)),
            }
        }
    }
    class_new_multi(name, bases, metaclass, methods, attrs)
}

/// Allocates a module value rendering as `<module 'name'>`.
pub(crate) fn module_value(name: String) -> i64 {
    alloc(
        KIND_MODULE,
        ObjData::Module(ModuleState { name, path: None }),
    )
}

/// Allocates a module value for a compiled extension module.
///
/// `name` is the import name reported by `__name__`; `path` is the canonical
/// shared object the runtime loads on attribute access.
pub(crate) fn extension_module_value(name: String, path: String) -> i64 {
    alloc(
        KIND_MODULE,
        ObjData::Module(ModuleState {
            name,
            path: Some(path),
        }),
    )
}

/// Allocates an instance of `class` with an empty attribute table.
#[inline]
pub(crate) fn instance_new(class: i64) -> i64 {
    alloc_typed(
        KIND_INSTANCE,
        InstanceState {
            class,
            attrs: Attributes::new(),
        },
    )
}

pub(crate) fn defaultdict_new(factory: i64, pairs: Vec<(i64, i64)>) -> i64 {
    let mut values = Vec::with_capacity(pairs.len() * 2 + 1);
    values.push(factory);
    for (key, value) in &pairs {
        values.push(*key);
        values.push(*value);
    }
    let roots = crate::gc::heap::root_values(&values);
    let result = alloc(
        KIND_DEFAULTDICT,
        ObjData::DefaultDict(crate::modules::collections::DefaultDictState { factory, pairs }),
    );
    crate::gc::heap::release_roots(roots);
    result
}

pub(crate) fn pattern_new(source: String, flags: i64) -> i64 {
    alloc(
        KIND_PATTERN,
        ObjData::Pattern(crate::modules::re::PatternState { source, flags }),
    )
}

pub(crate) fn match_new(
    pattern: Arc<str>,
    text: Arc<str>,
    groups: Vec<Option<(usize, usize)>>,
    names: Arc<[Option<String>]>,
) -> i64 {
    alloc(
        KIND_MATCH,
        ObjData::Match(crate::modules::re::MatchState {
            pattern,
            text,
            groups,
            names,
        }),
    )
}

/// Joins a path-like `part` onto `base` with pathlib semantics: an absolute
/// part replaces the base, `"."` (or an empty base) is transparent, and an
/// empty part leaves the base unchanged.
pub(crate) fn join_paths(base: &str, part: &str) -> String {
    if part.starts_with('/') {
        return part.to_string();
    }
    if part.is_empty() {
        return base.to_string();
    }
    if base.is_empty() || base == "." {
        return part.to_string();
    }
    if base.ends_with('/') {
        format!("{base}{part}")
    } else {
        format!("{base}/{part}")
    }
}

/// Copies `bytes` into a fresh `bytes` object.
pub(crate) fn bytes_from_slice(bytes: &[u8]) -> i64 {
    bytes_new(bytes.to_vec())
}

/// Copies `len` bytes at `ptr` into a bytes object. `NULL` or a zero length
/// yields `b""`; an unrepresentable length is treated defensively as empty.
pub(crate) fn bytes_from_ptr(ptr: *const u8, len: usize) -> i64 {
    if ptr.is_null() || len == 0 {
        return bytes_new(Vec::new());
    }
    if len > isize::MAX as usize {
        return bytes_new(Vec::new());
    }
    // SAFETY: the ABI contract requires `ptr..ptr+len` to be readable.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    bytes_from_slice(bytes)
}

pub(crate) fn list_new(items: Vec<i64>) -> i64 {
    let roots = crate::gc::heap::root_values(&items);
    let result = alloc_typed(KIND_LIST, items);
    crate::gc::heap::release_roots(roots);
    result
}

pub(crate) fn dict_new(pairs: Vec<(i64, i64)>) -> i64 {
    let mut values = Vec::with_capacity(pairs.len() * 2);
    for (key, value) in &pairs {
        values.push(*key);
        values.push(*value);
    }
    let roots = crate::gc::heap::root_values(&values);
    let result = dict_new_data(DictData::new(pairs));
    crate::gc::heap::release_roots(roots);
    result
}

/// Allocates a dict from an already indexed payload (the constructor path,
/// which deduplicates while building the index).
pub(crate) fn dict_new_data(data: DictData) -> i64 {
    alloc_typed(KIND_DICT, data)
}

pub(crate) fn tuple_new(items: Vec<i64>) -> i64 {
    let roots = crate::gc::heap::root_values(&items);
    let result = alloc_typed(KIND_TUPLE, items);
    crate::gc::heap::release_roots(roots);
    result
}

pub(crate) fn set_new(items: Vec<i64>) -> i64 {
    let roots = crate::gc::heap::root_values(&items);
    let result = alloc_typed(KIND_SET, SetData::new(items));
    crate::gc::heap::release_roots(roots);
    result
}

/// Allocates an immutable set from `items`, which must already be
/// deduplicated and hashable.
///
/// The elements live in an ordinary set payload owned by an instance of the
/// native `frozenset` class (traced through the instance attribute table), so
/// the collector sees them without a dedicated payload kind. The class is what
/// makes the value a frozenset for `type`, `isinstance`, repr and hashing.
pub(crate) fn frozenset_new(items: Vec<i64>) -> i64 {
    let storage = set_new(items);
    let roots = crate::gc::heap::root_values(std::slice::from_ref(&storage));
    let instance = instance_new(frozenset_class());
    instance_set_container_payload(instance, storage);
    crate::gc::heap::release_roots(roots);
    instance
}

/// Copies `set`'s elements into a fresh frozenset.
pub(crate) fn frozenset_from_set(set: i64) -> i64 {
    let items = as_set(set).map(|items| items.to_vec()).unwrap_or_default();
    frozenset_new(items)
}

/// Allocates a range whose bounds fit `i64`.
///
/// Callers constructing a range from arbitrary-precision integers use
/// [`range_new_bounds`], which picks this fast path or the big payload.
pub(crate) fn range_new(start: i64, stop: i64, step: i64) -> i64 {
    alloc(KIND_RANGE, ObjData::Range { start, stop, step })
}

/// Allocates a range from exact bounds, choosing the `i64` payload when they
/// fit and the arbitrary-precision payload otherwise.
pub(crate) fn range_new_bounds(bounds: RangeBounds) -> i64 {
    match bounds {
        RangeBounds::Small { start, stop, step } => range_new(start, stop, step),
        RangeBounds::Big { start, stop, step } => alloc(
            KIND_RANGE,
            ObjData::BigRange(Box::new(BigRangeData { start, stop, step })),
        ),
    }
}

pub(crate) fn iter_new(target: i64) -> i64 {
    alloc(
        KIND_ITER,
        ObjData::Iter(Box::new(IterState {
            target,
            index: 0,
            from_callable: false,
            from_filter: false,
            exhausted: false,
            mutation_kind: 0,
            expected_len: 0,
            dict_len: crate::core::container::dict_like_len(target).unwrap_or(usize::MAX),
            dict_epoch: crate::core::container::dict_like_epoch(target).unwrap_or(0),
        })),
    )
}

/// Creates the callable iterator returned by `iter(callable, sentinel)`.
///
/// The pair is stored as the iterator's target so both values are traced by
/// the collector; nothing is called until the first `next`.
pub(crate) fn iter_callable_new(callable: i64, sentinel: i64) -> i64 {
    let pair = tuple_new(vec![callable, sentinel]);
    let roots = crate::gc::heap::root_values(&[pair]);
    let result = alloc(
        KIND_ITER,
        ObjData::Iter(Box::new(IterState {
            target: pair,
            index: 0,
            from_callable: true,
            from_filter: false,
            exhausted: false,
            mutation_kind: 0,
            expected_len: 0,
            dict_len: usize::MAX,
            dict_epoch: 0,
        })),
    );
    crate::gc::heap::release_roots(roots);
    result
}

/// Allocates a closure cell holding `value`.
///
/// Generated code keeps the cell in the local slot of a variable that a nested
/// function captures and mutates; the closure captures the cell value itself,
/// so every reader observes the current binding.
pub(crate) fn cell_new(value: i64) -> i64 {
    alloc_typed(KIND_CELL, value)
}

/// Whether `v` is a module's unbound-local sentinel object.
pub(crate) fn is_unbound_sentinel(v: i64) -> bool {
    if !is_heap(v) {
        return false;
    }
    crate::core::globals::is_unbound_sentinel_value(v)
}

/// The value standing for an empty closure cell, or `0` before the first
/// `del cell.cell_contents` created it (valid user values are never `0`).
static CELL_EMPTY_MARKER: AtomicI64 = AtomicI64::new(0);

/// Forgets the cached empty-cell marker (a fresh program run).
pub(crate) fn forget_cell_empty_marker() {
    CELL_EMPTY_MARKER.store(0, std::sync::atomic::Ordering::Release);
}

fn cell_empty_marker() -> i64 {
    const KEY: &str = "hydro.cell.empty";
    if let Some(marker) = crate::core::globals::registry_get(KEY) {
        CELL_EMPTY_MARKER.store(marker, std::sync::atomic::Ordering::Release);
        return marker;
    }
    let marker = instance_new(object_class());
    crate::core::globals::registry_set(KEY, marker);
    CELL_EMPTY_MARKER.store(marker, std::sync::atomic::Ordering::Release);
    marker
}

fn is_cell_empty_marker(v: i64) -> bool {
    v != 0 && v == CELL_EMPTY_MARKER.load(std::sync::atomic::Ordering::Acquire)
}

/// Whether a closure cell is empty (never assigned or its contents deleted).
pub(crate) fn cell_is_empty(cell: i64) -> bool {
    if !is_cell(cell) {
        return false;
    }
    let raw = {
        let Some(_graph) = lock_container(cell, KIND_CELL) else {
            return false;
        };
        let obj = unsafe { &*((cell & !TAG_MASK) as *const HydroObj) };
        match obj.data_ref() {
            ObjDataRef::Cell(value) => value,
            _ => return false,
        }
    };
    is_unbound_sentinel(raw) || is_cell_empty_marker(raw)
}

/// Empties a closure cell (`del cell.cell_contents`).
pub(crate) fn cell_clear(cell: i64) {
    let marker = cell_empty_marker();
    cell_set(cell, marker);
}

/// Whether `v` is a closure cell (`KIND_CELL`).
///
/// Class creation validates a `__classcell__` namespace entry with this: CPython
/// requires a cell there so the class body's implicit `__class__` closure can be
/// filled with the new class.
pub(crate) fn is_cell(v: i64) -> bool {
    if !is_heap(v) {
        return false;
    }
    // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
    let Some(obj) = (unsafe { as_obj(v) }) else {
        return false;
    };
    obj.kind == KIND_CELL
}

/// Reads the value held by `cell`. Non-cell values yield [`NONE`]; generated
/// code only calls this for locals the frontend typed as cells.
pub(crate) fn cell_get(cell: i64) -> i64 {
    let raw = {
        let Some(_graph) = lock_container(cell, KIND_CELL) else {
            return NONE;
        };
        // SAFETY: heap tag/kind checked under the graph lock.
        let obj = unsafe { &*((cell & !TAG_MASK) as *const HydroObj) };
        match obj.data_ref() {
            ObjDataRef::Cell(value) => value,
            _ => return NONE,
        }
    };
    if is_unbound_sentinel(raw) || is_cell_empty_marker(raw) {
        return crate::exc::raise_with_message(
            crate::exc::UNBOUND_LOCAL_ERROR,
            "cannot access local variable where it is not associated with a value",
        );
    }
    raw
}

/// Stores `value` into `cell` and publishes the new GC edge.
pub(crate) fn cell_set(cell: i64, value: i64) {
    let Some(_graph) = lock_container(cell, KIND_CELL) else {
        return;
    };
    {
        // SAFETY: heap tag/kind checked under the graph lock; the collector
        // only frees unreachable objects.
        let obj = unsafe { &mut *((cell & !TAG_MASK) as *mut HydroObj) };
        let ObjDataMut::Cell(slot) = obj.data_mut() else {
            return;
        };
        *slot = value;
    }
    // Publish the new edge while the mutation is still serialised against the
    // marker.
    crate::heap::write_barrier_edge(cell, value);
}

// String accumulators (frontend string-accumulator pass)

/// Seeding of a builder. The static proof guarantees a `str`; a non-string
/// value is kept verbatim so the defensive path still ends with it.
pub(crate) fn str_builder_new(init: i64) -> i64 {
    let state = match as_str(init) {
        Some(text) => StrBuilderState::Building(text.to_string()),
        None => StrBuilderState::Materialized(init),
    };
    alloc(KIND_STR_BUILDER, ObjData::StrBuilder(state))
}

/// Runs `f` with exclusive access to a builder payload.
///
/// The caller keeps `builder` reachable (generated code holds it in a
/// GC-scanned local) and performs no allocation, user call or safepoint
/// inside `f` (container-guard contract).
fn with_str_builder<R>(builder: i64, f: impl FnOnce(&mut StrBuilderState) -> R) -> Option<R> {
    let _graph = lock_container(builder, KIND_STR_BUILDER)?;
    // SAFETY: heap tag and kind checked under the graph lock; the calling
    // ABI entry keeps the value rooted for the borrow.
    let obj = unsafe { &mut *((builder & !TAG_MASK) as *mut HydroObj) };
    match obj.data_mut() {
        ObjDataMut::StrBuilder(state) => Some(f(state)),
        _ => None,
    }
}

/// The accumulated value extracted for one append/finish step.
enum BuilderCurrent {
    /// Text moved out of a [`StrBuilderState::Building`] payload.
    Text(String),
    /// A materialised tagged value; the builder still traces it until the
    /// caller replaces the payload.
    Value(i64),
}

/// Moves the accumulated value out of the builder, leaving an empty buffer.
fn take_builder_value(builder: i64) -> Option<BuilderCurrent> {
    with_str_builder(builder, |state| match state {
        StrBuilderState::Building(buffer) => BuilderCurrent::Text(std::mem::take(buffer)),
        StrBuilderState::Materialized(value) => BuilderCurrent::Value(*value),
    })
}

/// Stores a generic concatenation result and publishes its GC edge.
fn store_builder_value(builder: i64, value: i64) {
    // A generic `+` that still produced a string keeps the fast append path
    // (one copy) instead of degrading to one copy per iteration.
    let state = match as_str(value) {
        Some(text) => StrBuilderState::Building(text.to_string()),
        None => StrBuilderState::Materialized(value),
    };
    let edge = match &state {
        StrBuilderState::Materialized(value) => Some(*value),
        StrBuilderState::Building(_) => None,
    };
    let Some(_graph) = lock_container(builder, KIND_STR_BUILDER) else {
        return;
    };
    {
        // SAFETY: heap tag/kind checked under the graph lock.
        let obj = unsafe { &mut *((builder & !TAG_MASK) as *mut HydroObj) };
        let ObjDataMut::StrBuilder(slot) = obj.data_mut() else {
            return;
        };
        *slot = state;
    }
    // Publish the new edge while the payload stays serialised against the
    // marker, exactly like [`cell_set`].
    if let Some(edge) = edge {
        crate::heap::write_barrier_edge(builder, edge);
    }
}

/// `accumulator += value` for a proved accumulator: appends strings in place
/// and keeps the exact `+` semantics (including the raised `TypeError`, the
/// overflow check and `__radd__`) for anything else. Always returns the
/// builder, which the generated code writes back to its slot.
pub(crate) fn str_builder_append(builder: i64, value: i64) -> i64 {
    // Fast path: no Hydro allocation (and therefore no collection) happens
    // while the buffer grows, matching `str + str` without the copy.
    if let Some(text) = as_str(value) {
        let appended = with_str_builder(builder, |state| match state {
            StrBuilderState::Building(buffer) => {
                buffer.push_str(text);
                true
            }
            StrBuilderState::Materialized(_) => false,
        });
        if matches!(appended, Some(true)) {
            return builder;
        }
    }
    // Generic path: `ops::add` may collect, raise or call user code, so both
    // operands and the materialised prefix are rooted for its duration.
    let start = crate::heap::root_values(&[builder, value]);
    let Some(current) = take_builder_value(builder) else {
        crate::heap::release_roots(start);
        return builder;
    };
    let current = match current {
        BuilderCurrent::Text(text) => str_alloc(text),
        BuilderCurrent::Value(value) => value,
    };
    let inner = crate::heap::root_values(&[current]);
    let sum = crate::ops::add(current, value);
    store_builder_value(builder, sum);
    crate::heap::release_roots(inner);
    crate::heap::release_roots(start);
    builder
}

/// Ends a builder and returns the accumulated text as a normal `str`.
pub(crate) fn str_builder_finish(builder: i64) -> i64 {
    let start = crate::heap::root_values(&[builder]);
    let Some(current) = take_builder_value(builder) else {
        crate::heap::release_roots(start);
        return NONE;
    };
    let result = match current {
        BuilderCurrent::Text(text) => str_alloc(text),
        BuilderCurrent::Value(value) => value,
    };
    crate::heap::release_roots(start);
    result
}

/// Allocates a function value. `wrapper` is the generated entry point and
/// must be non-zero; `name` is the Python-visible name.
pub(crate) fn function_new(wrapper: usize, arity: usize, name: String) -> i64 {
    function_new_with_flags(wrapper, arity, name, 0)
}

/// Allocates a function value carrying the given generator/coroutine flags.
///
/// Generated code evaluates the value at the `def` statement, so the current
/// source line is that definition's line; it is recorded as the code object's
/// `co_firstlineno`. Separate evaluations allocate separate objects; their
/// attribute and annotation storage is shared by generated wrapper entry (see
/// [`shared_function_attr_dict`]), so `mock.patch.object`-style writes stay
/// visible through every reference.
pub(crate) fn function_new_with_flags(
    wrapper: usize,
    arity: usize,
    name: String,
    flags: u32,
) -> i64 {
    // A module-level definition lowered lazily inside a function (for example
    // a `def` first used inside `if __name__ == '__main__':`) must keep its
    // bare qualname. The spawn registry records every compiled module-level
    // wrapper by its source name, so matching entry identifies that case.
    let module_level = crate::spawn::lookup(&name).is_some_and(|(entry, _)| entry == wrapper);
    let metadata = if module_level {
        FunctionMetadata::new()
    } else {
        FunctionMetadata::with_definition(&name)
    };
    let def_line = crate::exc::source_line();
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::Wrapper {
                entry: wrapper,
                captures: Vec::new(),
            },
            arity,
            name,
            flags,
            def_line,
            full_entry: 0,
            signature: Vec::new(),
            metadata,
            params: Vec::new(),
        }),
    )
}

/// Allocates a closure value carrying the given generator/coroutine flags.
///
/// Like [`function_new_with_flags`], the `def` statement that created the
/// closure is the current source line, which becomes `co_firstlineno`.
pub(crate) fn closure_new_with_flags(
    wrapper: usize,
    arity: usize,
    name: String,
    captures: Vec<i64>,
    flags: u32,
) -> i64 {
    let def_line = crate::exc::source_line();
    let module_level = crate::spawn::lookup(&name).is_some_and(|(entry, _)| entry == wrapper);
    let metadata = if module_level {
        FunctionMetadata::new()
    } else {
        FunctionMetadata::with_definition(&name)
    };
    let flags = if captures.is_empty() {
        flags
    } else {
        flags | FUNCTION_FLAG_HAS_CAPTURES
    };
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::Wrapper {
                entry: wrapper,
                captures,
            },
            arity,
            name,
            flags,
            def_line,
            full_entry: 0,
            signature: Vec::new(),
            metadata,
            params: Vec::new(),
        }),
    )
}

/// Allocates a native module function value. `arity` is the upper bound from
/// `hydro_ir::stdlib`; the actual call arity is validated by the module
/// dispatcher against the central spec.
///
/// The value is **not** canonicalised: callers that customise it afterwards
/// (signature, full entry, parameter metadata) own a private callable. Module
/// attribute resolution uses [`native_function_cached`] instead so repeated
/// reads observe CPython's singleton module functions.
pub(crate) fn native_function_new(module: &'static str, name: &'static str, arity: usize) -> i64 {
    let function = native_function_alloc(module, name, arity);
    crate::heap::note_recent(function);
    function
}

fn native_function_alloc(module: &'static str, name: &'static str, arity: usize) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::Native { module, name },
            arity,
            name: name.to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Canonical native module function value for attribute reads.
///
/// CPython's module functions are singleton objects: `operator.abs is
/// operator.abs`, and reading an attribute must keep returning the same
/// value. Module attribute resolution materialises a value per access, so the
/// value is canonicalised in the global registry, exactly like
/// [`builtin_function_new`]. The cache key includes the heap generation (a
/// reset frees the value) and the arity (a module may publish distinct
/// callables under one name, such as a getset descriptor's getter and
/// setter). Internal class-method builders must use [`native_function_new`]:
/// the singleton they would otherwise receive is shared with every attribute
/// read, so a per-class signature or trampoline must never be stored on it.
pub(crate) fn native_function_cached(
    module: &'static str,
    name: &'static str,
    arity: usize,
) -> i64 {
    let key = format!(
        "native.function:{}:{}:{}:{}",
        crate::heap::generation(),
        module,
        name,
        arity
    );
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return cached;
    }
    let value = native_function_new(module, name, arity);
    // Root before publishing: a collection running on another thread must
    // never observe the registry entry before the value is reachable.
    crate::heap::add_global_root(value);
    crate::core::globals::registry_set(&key, value);
    value
}

/// Allocates a function value backed by an HNA module export.
///
/// `module` is the native registry id and `index` the descriptor function
/// position. `params` are the keyword-bindable positional names; they become
/// [`ParamMeta`] entries with [`ParamKind::Positional`] and the function's
/// user-visible parameter list, and `arity` is the descriptor's `min_args`.
/// `full_entry` stays `0`: HNA functions have no generated machine-code
/// trampoline, so keyword calls are bound by
/// [`crate::native::call_function_kw`] before the generic binder can see them.
pub(crate) fn hna_function_new(
    module: u64,
    index: u32,
    name: String,
    params: Vec<String>,
    min_args: usize,
) -> i64 {
    let signature: Vec<ParamMeta> = params
        .iter()
        .map(|param| ParamMeta {
            name: param.clone(),
            kind: ParamKind::Positional,
            default: None,
        })
        .collect();
    let mut func = FunctionObj {
        body: FunctionBody::Hna { module, index },
        arity: min_args,
        name,
        flags: 0,
        full_entry: 0,
        signature,
        def_line: 0,
        metadata: FunctionMetadata::default(),
        params,
    };
    refresh_call_shape_flags(&mut func, None);
    alloc(KIND_FUNCTION, ObjData::Function(func))
}

/// A fresh builtin-function value that is *not* canonicalised in the registry.
///
/// Used for per-type wrapper objects (`str.__repr__`, `dict.__repr__`) that
/// must share one identity per type but stay distinct between types, while
/// keeping the builtin body's arity and error wording.
pub(crate) fn builtin_function_fresh(builtin: hydro_ir::Builtin) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::Builtin(builtin),
            arity: usize::MAX,
            name: builtin.name().to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// The canonical builtin-function value for `builtin`.
pub(crate) fn builtin_function_new(builtin: hydro_ir::Builtin) -> i64 {
    // CPython's builtin type spellings and functions are singleton objects.
    // Hydro reads `int` through the ABI on every reference, so canonicalise
    // the value in the global registry to make `type(1) is int` hold.
    let key = format!("builtin.function:{}", builtin.name());
    if let Some(cached) = crate::core::globals::registry_get(&key) {
        return cached;
    }
    let value = alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::Builtin(builtin),
            arity: usize::MAX,
            name: builtin.name().to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    );
    crate::heap::add_global_root(value);
    crate::core::globals::registry_set(&key, value);
    value
}

/// Allocates an interpreter-backed function value.
///
/// `token` identifies the IR function inside the interpreter's program
/// registry; `captures` are stored as traced GC edges. The parameter metadata
/// drives the runtime keyword binder and the generic call path; `full_entry`
/// carries the non-zero sentinel that enables keyword binding for host
/// functions even though no machine-code trampoline exists.
pub(crate) fn host_function_new(
    token: u64,
    captures: Vec<i64>,
    arity: usize,
    name: String,
    flags: u32,
    params: Vec<(String, ParamKind, Option<i64>)>,
) -> i64 {
    let signature: Vec<ParamMeta> = params
        .iter()
        .map(|(name, kind, default)| ParamMeta {
            name: name.clone(),
            kind: *kind,
            default: *default,
        })
        .collect();
    let positional = signature
        .iter()
        .filter(|param| param.kind == ParamKind::Positional)
        .map(|param| param.name.clone())
        .collect();
    // The interpreter publishes the statement's line before evaluating it, so
    // a `def` reached here records the same definition line a compiled `def`
    // does.
    let def_line = crate::exc::source_line();
    let metadata = FunctionMetadata::with_definition(&name);
    let flags = if captures.is_empty() {
        flags
    } else {
        flags | FUNCTION_FLAG_HAS_CAPTURES
    };
    let mut func = FunctionObj {
        body: FunctionBody::Host { token, captures },
        arity,
        name,
        flags,
        // Non-zero sentinel: keyword/omitted-default binding must route
        // through the runtime binder for interpreter functions too.
        full_entry: 1,
        signature,
        def_line,
        metadata,
        params: positional,
    };
    refresh_call_shape_flags(&mut func, None);
    alloc(KIND_FUNCTION, ObjData::Function(func))
}

/// Allocates a function value compiled by the runtime `exec` subset.
///
/// The function takes exactly one positional-only parameter (`param`). Its
/// `globals` and `locals` mappings are stored as traced GC edges: the check
/// expression resolves its names against them at call time, so the function
/// keeps whichever mapping supplied the referenced objects alive.
pub(crate) fn exec_function_new(
    name: String,
    param: String,
    second_param: Option<String>,
    check: ExecCheck,
    globals: i64,
    locals: i64,
) -> i64 {
    let mut params = vec![param];
    if let Some(second) = second_param {
        params.push(second);
    }
    let signature = params
        .iter()
        .map(|param| ParamMeta {
            name: param.clone(),
            kind: ParamKind::PosOnly,
            default: None,
        })
        .collect();
    let arity = params.len();
    let metadata = FunctionMetadata::with_definition(&name);
    let mut func = FunctionObj {
        body: FunctionBody::Exec {
            check,
            globals,
            locals,
        },
        arity,
        name,
        flags: 0,
        // No machine-code trampoline: keyword calls are rejected by the
        // runtime binder before it consults the signature.
        full_entry: 0,
        signature,
        def_line: 0,
        metadata,
        params,
    };
    refresh_call_shape_flags(&mut func, None);
    alloc(KIND_FUNCTION, ObjData::Function(func))
}

/// Allocates an `operator.attrgetter` key function. `arity` is `1`: the
/// getter takes the object it reads from.
pub(crate) fn attribute_getter_new(names: Vec<String>) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::AttributeGetter { names },
            arity: 1,
            name: "attrgetter".to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Allocates an `operator.itemgetter` key function. Keys are moved into the
/// body, which traces them as GC edges.
pub(crate) fn item_getter_new(keys: Vec<i64>) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::ItemGetter { keys },
            arity: 1,
            name: "itemgetter".to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Allocates an `operator.methodcaller` callable for `name` with `args` bound
/// ahead of the receiver's call-site arguments.
pub(crate) fn method_caller_new(name: String, args: Vec<i64>) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::MethodCaller { name, args },
            arity: 1,
            name: "methodcaller".to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Allocates a `functools.partial` value binding `args` as leading positional
/// arguments of `function`.
///
/// `function` may be any callable value, including a class: `classmethod`
/// binding prepends the owner class to a class target (the
/// `__class_getitem__ = classmethod(GenericAlias)` shape), and the result
/// stays a partial function value so ordinary call/keyword dispatch applies.
pub(crate) fn partial_new(function: i64, args: Vec<i64>) -> i64 {
    partial_new_with_keywords(function, args, Vec::new())
}

/// Allocates a `functools.partial` value binding `args` as leading positional
/// arguments and `keywords` by parameter name.
///
/// The keywords are applied when the partial is called: the target's parameter
/// names (attached by codegen) place each value in its slot, and every named
/// value is either consumed or reported with a `TypeError`. Nothing is
/// silently dropped.
///
/// `arity` mirrors the remaining parameter count of a generated wrapper so the
/// error paths that inspect it (`Thread`, `Process`, `Pool` targets) stay
/// meaningful; other callables validate their own arity and store
/// `usize::MAX`.
pub(crate) fn partial_new_with_keywords(
    function: i64,
    args: Vec<i64>,
    keywords: Vec<(String, i64)>,
) -> i64 {
    let bound = args.len().saturating_add(keywords.len());
    let remaining = match as_function(function) {
        Some(func) => match &func.body {
            FunctionBody::Native { .. }
            | FunctionBody::Builtin(_)
            | FunctionBody::BoundMethod { .. } => usize::MAX,
            // Generated wrappers count user-visible parameters; the derived
            // callables here take exactly one argument.
            FunctionBody::Wrapper { .. }
            | FunctionBody::Host { .. }
            | FunctionBody::Hna { .. }
            | FunctionBody::Partial { .. }
            | FunctionBody::ContextFunction { .. }
            | FunctionBody::Identity
            | FunctionBody::Exec { .. }
            | FunctionBody::AttributeGetter { .. }
            | FunctionBody::ItemGetter { .. }
            | FunctionBody::MethodCaller { .. } => func.arity.saturating_sub(bound),
        },
        None => usize::MAX,
    };
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::Partial {
                function,
                args,
                keywords,
            },
            arity: remaining,
            name: "partial".to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Attaches the user-visible positional parameter names to a function value.
///
/// Codegen calls this right after creating a generated wrapper. Values that
/// are not function objects are ignored, matching the ABI's tolerance for
/// best-effort metadata.
pub(crate) fn function_set_params(function: i64, params: Vec<String>) {
    if !is_heap(function) || (function & !TAG_MASK) == 0 {
        return;
    }
    // SAFETY: heap tag checked; function live for the call, parameter names own no Hydro values.
    let obj = unsafe { &mut *((function & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_FUNCTION {
        return;
    }
    if let ObjDataMut::Function(func) = obj.data_mut() {
        func.params = params;
    }
}

/// Sets the uniform full-argv trampoline address for a function value.
pub(crate) fn function_set_full_entry(function: i64, entry: usize) {
    if !is_heap(function) || (function & !TAG_MASK) == 0 {
        return;
    }
    let obj = unsafe { &mut *((function & !TAG_MASK) as *mut HydroObj) };
    if obj.kind == KIND_FUNCTION {
        if let ObjDataMut::Function(func) = obj.data_mut() {
            func.full_entry = entry;
        }
    }
}

/// Stores full parameter metadata on a function value.
pub(crate) fn function_set_signature(function: i64, signature: Vec<ParamMeta>) {
    if !is_heap(function) || (function & !TAG_MASK) == 0 {
        return;
    }
    let obj = unsafe { &mut *((function & !TAG_MASK) as *mut HydroObj) };
    if obj.kind == KIND_FUNCTION {
        // The marker iterates `signature` under the graph lock while mutators
        // run; a closure is created (and its signature installed) after the
        // collector may already hold its address as a grey root.
        let _graph = crate::heap::graph_lock();
        if let ObjDataMut::Function(func) = obj.data_mut() {
            // Positional-only parameters count for arity and are reported by
            // name in "missing required argument" messages; keyword binding
            // skips them through [`function_posonly_count`].
            func.params = signature
                .iter()
                .filter(|param| param.kind.is_positional())
                .map(|param| param.name.clone())
                .collect();
            func.signature = signature;
            func.flags |= FUNCTION_FLAG_HAS_SIGNATURE;
            let assigned = func.metadata.kwdefaults_fast();
            refresh_call_shape_flags(func, assigned);
        }
    }
}

/// Whether [`FunctionObj::signature`] carries authoritative parameter metadata.
///
/// Unlike [`Self::function_signature`] this is true for a zero-argument
/// function, whose signature vector is empty but complete.
pub(crate) fn function_has_signature(function: i64) -> bool {
    match as_function(function) {
        Some(func) => func.flags & FUNCTION_FLAG_HAS_SIGNATURE != 0,
        None => false,
    }
}

/// Stores the source docstring of a generated function value.
///
/// Codegen calls this right after creating a wrapper, before the function can
/// be observed by Python code, so `func.__doc__` reports the leading string
/// statement of the definition. Native functions have no writable metadata
/// surface and keep their builtin `__doc__` behaviour.
pub(crate) fn function_set_doc(function: i64, doc: &str) {
    if !function_has_attributes(function) {
        return;
    }
    let text = str_alloc(doc.to_string());
    let roots = crate::heap::root_values(&[text]);
    function_setattr(function, "__doc__", text);
    crate::heap::release_roots(roots);
}

/// Number of leading positional-only parameters of a function value.
///
/// `PosOnly` parameters always form the leading positional run, so callers can
/// exclude the first `n` entries of [`function_params`] from keyword matching.
pub(crate) fn function_posonly_count(function: i64) -> usize {
    function_signature(function)
        .iter()
        .filter(|param| param.kind == ParamKind::PosOnly)
        .count()
}

/// Full parameter metadata of a function value.
pub(crate) fn function_signature(function: i64) -> &'static [ParamMeta] {
    match as_function(function) {
        Some(func) => &func.signature,
        None => &[],
    }
}

/// The globals mapping a runtime-compiled `exec` function carries in its
/// hidden preamble (`\0hydro-globals`), if any.
pub(crate) fn function_hidden_globals(function: i64) -> Option<i64> {
    function_signature(function)
        .iter()
        .find(|param| param.name == "\u{0}hydro-globals")
        .and_then(|param| param.default)
}

/// Uniform full-argv trampoline address, or `0` when unavailable.
pub(crate) fn function_full_entry(function: i64) -> usize {
    match as_function(function) {
        Some(func) => func.full_entry,
        None => 0,
    }
}

/// The user-visible positional parameter names of a function value, or an
/// empty slice for callables without them.
pub(crate) fn function_params(function: i64) -> &'static [String] {
    match as_function(function) {
        Some(func) => &func.params,
        None => &[],
    }
}

/// Whether a function value carries CPython's writable attribute surface.
///
/// Generated wrappers, interpreter functions, exec-compiled functions and
/// `functools.partial` objects are Python-level callables with a `__dict__`;
/// native module functions, builtins and native bound methods are C-level
/// callables that reject attribute assignment.
pub(crate) fn function_has_attributes(function: i64) -> bool {
    match as_function(function) {
        Some(func) => matches!(
            &func.body,
            FunctionBody::Wrapper { .. }
                | FunctionBody::Host { .. }
                | FunctionBody::Partial { .. }
                | FunctionBody::ContextFunction { .. }
                | FunctionBody::Identity
                | FunctionBody::Exec { .. }
        ),
        None => false,
    }
}

/// The Python-visible name of a function value: the definition name unless the
/// program assigned `__name__`.
pub(crate) fn function_name(function: i64) -> String {
    match as_function(function) {
        Some(func) => func
            .metadata
            .lock()
            .name
            .clone()
            .unwrap_or_else(|| func.name.clone()),
        None => String::new(),
    }
}

/// Owner spelling for a partial's first bound operand: the class itself, or
/// the class of an instance receiver.
fn bound_receiver_owner(value: i64) -> Option<String> {
    if as_class(value).is_some() {
        return class_qualname(value)
            .map(str::to_string)
            .or_else(|| builtin_type_name(value).map(str::to_string));
    }
    if as_instance(value).is_some() {
        return instance_class_value(value)
            .and_then(class_qualname)
            .map(str::to_string);
    }
    None
}

/// The Python-visible qualified name of a function value.
///
/// An assigned `__qualname__` wins. Otherwise the lexical name captured at
/// definition time reports CPython's `outer.<locals>.inner` form, except for a
/// `def` whose enclosing scope declares the name `global` (CPython reports the
/// bare name there). A bound method forwards its underlying function.
pub(crate) fn function_qualname(function: i64) -> String {
    let Some(func) = as_function(function) else {
        return String::new();
    };
    if let FunctionBody::BoundMethod {
        receiver, method, ..
    } = &func.body
    {
        if let Some(inner) = crate::core::methods::bound_method_function(*receiver, method) {
            // Native dictionary methods resolve to another bound-method
            // record (the private method-receiver class) instead of a plain
            // function; forwarding through it would cycle.
            let nested_bound = inner != function
                && as_function(inner)
                    .is_some_and(|inner| matches!(&inner.body, FunctionBody::BoundMethod { .. }));
            if inner != function && !nested_bound {
                return function_qualname(inner);
            }
        }
        // A native bound method has no function value to carry
        // `Cls.method`; synthesize CPython's qualified spelling
        // (`list.append`, `dict.fromkeys`, `float.__getformat__`).
        let mut qualified = func.name.clone();
        if !qualified.contains('.') {
            let owner = builtin_type_name(*receiver)
                .map(str::to_string)
                .or_else(|| {
                    if as_class(*receiver).is_some() {
                        class_qualname(*receiver).map(str::to_string)
                    } else {
                        instance_class_value(*receiver)
                            .and_then(class_qualname)
                            .map(str::to_string)
                    }
                })
                .unwrap_or_else(|| type_name_of(*receiver));
            if !owner.is_empty() && owner != "function" {
                qualified = format!("{owner}.{qualified}");
            }
        }
        return qualified;
    }
    if let FunctionBody::Partial {
        function: target,
        args,
        ..
    } = &func.body
    {
        if let Some(assigned) = func.metadata.lock().qualname.clone() {
            return assigned;
        }
        let forwarded = function_qualname(*target);
        // A Python-defined target already carries the class-qualified name the
        // enclosing `class` statement installed; a native/bound-method target
        // does not, so fill in the owner the partial binds.
        let target_is_native = as_function(*target).is_some_and(|target| {
            matches!(
                &target.body,
                FunctionBody::BoundMethod { .. }
                    | FunctionBody::Native { .. }
                    | FunctionBody::Builtin(_)
            )
        });
        if forwarded.is_empty() {
            return func.name.clone();
        }
        let Some(owner) = args.first().and_then(|bound| bound_receiver_owner(*bound)) else {
            return forwarded;
        };
        if forwarded.starts_with(&format!("{owner}.")) {
            return forwarded;
        }
        // A Python-defined target keeps its own (possibly bare) qualname: the
        // enclosing class statement is the authority for its spelling.
        if !target_is_native && !forwarded.contains('.') {
            return forwarded;
        }
        // A target that is a native method may be recorded against a private
        // receiver class (`dict.fromkeys` lives on the unbound dict-method
        // class); keep only its leaf name.
        let leaf = if target_is_native || forwarded.contains('.') {
            forwarded.rsplit('.').next().unwrap_or(forwarded.as_str())
        } else {
            forwarded.as_str()
        };
        let leaf = if leaf.is_empty() { &func.name } else { leaf };
        format!("{owner}.{leaf}")
    } else {
        let (assigned, definition) = {
            let state = func.metadata.lock();
            (state.qualname.clone(), state.definition_qualname.clone())
        };
        if let Some(qualified) = assigned {
            return qualified;
        }
        if let Some(qualified) = definition {
            if qualified.contains("<locals>") && function_is_module_global(function, &func.name) {
                return func.name.clone();
            }
            return qualified;
        }
        func.name.clone()
    }
}

/// The `__doc__` slot: `None` when the program has not assigned a docstring.
pub(crate) fn function_doc(function: i64) -> i64 {
    let Some(func) = as_function(function) else {
        return NONE;
    };
    func.metadata.lock().doc.unwrap_or(NONE)
}

/// The assigned `__module__`, or `None` when the slot is absent.
pub(crate) fn function_module(function: i64) -> Option<i64> {
    let func = as_function(function)?;
    if let Some(module) = func.metadata.lock().module {
        return Some(module);
    }
    // Native/builtin functions carry their defining module in the body; expose
    // it as `__module__` so `test.support.check__all__` can tell imported
    // helpers (for example `plistlib.ParserCreate`) from module APIs.
    match &func.body {
        FunctionBody::Native { module, .. } => Some(str_alloc((*module).to_string())),
        // Compiler builtins (`enumerate`, `zip`, `map`, `property`, ...) are
        // functions to Hydro but types to CPython; either way they are defined
        // by the `builtins` module and report it as `__module__`.
        FunctionBody::Builtin(_) => Some(str_alloc("builtins".to_string())),
        _ => None,
    }
}

/// The assigned `__annotations__`, or `None` when the slot is absent.
pub(crate) fn function_annotations(function: i64) -> Option<i64> {
    as_function(function).and_then(|func| func.metadata.lock().annotations)
}

/// `__annotations__` for attribute access: the assigned mapping, or the empty
/// dictionary CPython creates lazily on the first read of a Python-level
/// function's annotations.
///
/// The lazily created mapping is stored on the function, so repeated reads
/// share one object (CPython 3.10+). Native functions, builtins and derived
/// callables (`functools.partial`, operator helpers) have no annotation slot in
/// CPython, so they report `None` and the caller keeps raising
/// `AttributeError`.
pub(crate) fn function_annotations_or_empty(function: i64) -> Option<i64> {
    let func = as_function(function)?;
    if let Some(annotations) = func.metadata.lock().annotations {
        return Some(annotations);
    }
    if !matches!(
        &func.body,
        FunctionBody::Wrapper { .. } | FunctionBody::Host { .. } | FunctionBody::Exec { .. }
    ) {
        return None;
    }
    let annotations = dict_new(Vec::new());
    let roots = crate::heap::root_values(std::slice::from_ref(&annotations));
    func.metadata.lock().annotations = Some(annotations);
    crate::heap::write_barrier_edge(function, annotations);
    crate::heap::release_roots(roots);
    Some(annotations)
}

/// `__closure__` of a function value: a tuple of the captured cells, or
/// [`NONE`] when the callable captures nothing.
///
/// Generated wrappers and interpreter functions record their captured values
/// on the body. A capture that is already a closure cell is reported as is; a
/// plain captured value is wrapped in a fresh cell so the tuple keeps
/// CPython's element shape (`func.__closure__[i].cell_contents`). Native
/// functions, builtins and derived callables have no free variables and
/// report `None`.
pub(crate) fn function_closure(function: i64) -> i64 {
    let Some(func) = as_function(function) else {
        return NONE;
    };
    let captures = match &func.body {
        FunctionBody::Wrapper { captures, .. } | FunctionBody::Host { captures, .. } => captures,
        _ => return NONE,
    };
    if captures.is_empty() {
        return NONE;
    }
    let mut cells = Vec::with_capacity(captures.len());
    let mut roots = Vec::with_capacity(captures.len() + 1);
    for &capture in captures {
        let cell = if is_cell(capture) {
            capture
        } else {
            cell_new(capture)
        };
        roots.push(crate::heap::root_values(std::slice::from_ref(&cell)));
        cells.push(cell);
    }
    let tuple = tuple_new(cells);
    roots.push(crate::heap::root_values(std::slice::from_ref(&tuple)));
    for start in roots.into_iter().rev() {
        crate::heap::release_roots(start);
    }
    tuple
}

/// The explicitly written `__kwdefaults__` slot, or `None` when the program
/// never assigned it (the signature's literal defaults still apply).
///
/// A written `None` reports `Some(NONE)` and makes every keyword-only
/// parameter required, exactly like CPython's function object.
pub(crate) fn function_kwdefaults_slot(function: i64) -> Option<i64> {
    as_function(function).and_then(|func| func.metadata.kwdefaults_fast())
}

/// The default a call must use for `param`, honoring an assigned
/// `__kwdefaults__` snapshot from [`function_kwdefaults_slot`].
///
/// A keyword-only parameter takes its value from the dictionary when the name
/// is present, becomes required when the name is absent (or the slot is
/// `None`), and keeps the signature's literal default otherwise. Hidden
/// parameters (whose names start with NUL) always keep their literal default,
/// because no Python code can name them.
pub(crate) fn default_for_param(
    assigned_kwdefaults: Option<i64>,
    param: &ParamMeta,
) -> Option<i64> {
    if param.kind != ParamKind::KwOnly || param.name.starts_with('\0') {
        return param.default;
    }
    match assigned_kwdefaults {
        None => param.default,
        Some(NONE) => None,
        Some(dictionary) => dict_data(dictionary).and_then(|data| {
            data.live_entries()
                .find_map(|(key, item)| (as_str(key) == Some(param.name.as_str())).then_some(item))
        }),
    }
}

/// `f.__annotations__`: create (and cache) the empty dictionary CPython
/// materializes on first access, so repeated reads are the same object.
pub(crate) fn function_annotations_value(function: i64) -> i64 {
    if let Some(annotations) = function_annotations(function) {
        return annotations;
    }
    let created = dict_new(Vec::new());
    let Some(func) = as_function(function) else {
        return created;
    };
    let mut state = func.metadata.lock();
    if let Some(existing) = state.annotations {
        return existing;
    }
    state.annotations = Some(created);
    drop(state);
    crate::heap::write_barrier_edge(function, created);
    created
}

/// `f.__name__`: the definition name (or assignment), cached as one string
/// object so `wrapper.__name__ is func.__name__` holds.
pub(crate) fn function_name_value(function: i64) -> i64 {
    let Some(func) = as_function(function) else {
        return NONE;
    };
    if let Some(cached) = func.metadata.lock().name_value {
        return cached;
    }
    let created = str_alloc(function_name(function));
    let mut state = func.metadata.lock();
    if let Some(existing) = state.name_value {
        return existing;
    }
    state.name_value = Some(created);
    drop(state);
    crate::heap::write_barrier_edge(function, created);
    created
}

/// `f.__qualname__`: the definition name (or assignment), cached as one string
/// object like [`function_name_value`].
pub(crate) fn function_qualname_value(function: i64) -> i64 {
    let Some(func) = as_function(function) else {
        return NONE;
    };
    if let Some(cached) = func.metadata.lock().qualname_value {
        return cached;
    }
    let created = str_alloc(function_qualname(function));
    let mut state = func.metadata.lock();
    if let Some(existing) = state.qualname_value {
        return existing;
    }
    state.qualname_value = Some(created);
    drop(state);
    crate::heap::write_barrier_edge(function, created);
    created
}

/// Stores a resolved `__module__` string on a function value without going
/// through the writable-attribute gate (the runtime derives it lazily).
pub(crate) fn function_set_module(function: i64, module: i64) -> bool {
    let Some(func) = as_function(function) else {
        return false;
    };
    func.metadata.lock().module = Some(module);
    crate::heap::write_barrier_edge(function, module);
    true
}

/// Attribute dictionaries shared by every evaluation of the same generated
/// function value.
///
/// A `FunctionRef` expression materialises a fresh `FunctionObj` each time it
/// is evaluated, so an attribute assigned through one reference
/// (`patch.object = ...`) would otherwise be invisible to the next one.
/// CPython has one function object per definition whose `__dict__` persists;
/// keying the dictionary by the generated wrapper reproduces that without
/// sharing the function's parameter metadata. Closures are excluded: every
/// closure instance is a distinct function object.
static SHARED_FUNCTION_ATTRS: LazyLock<Mutex<HashMap<usize, i64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn shared_function_entry(function: i64) -> Option<usize> {
    let func = as_function(function)?;
    let FunctionBody::Wrapper { entry, captures } = &func.body else {
        return None;
    };
    if captures.is_empty()
        && !func
            .metadata
            .lock()
            .definition_qualname
            .as_deref()
            .is_some_and(|qualname| qualname.contains("<locals>"))
    {
        Some(*entry)
    } else {
        None
    }
}

/// Reads the existing shared attribute dictionary without creating one.
fn shared_function_attr_dict_existing(function: i64) -> Option<i64> {
    let entry = shared_function_entry(function)?;
    SHARED_FUNCTION_ATTRS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&entry)
        .copied()
}

/// The shared attribute dictionary for a non-closure generated function,
/// created on first use and rooted for the life of the program run.
fn shared_function_attr_dict(function: i64) -> Option<i64> {
    let entry = shared_function_entry(function)?;
    {
        let shared = SHARED_FUNCTION_ATTRS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(dictionary) = shared.get(&entry) {
            return Some(*dictionary);
        }
    }
    let dictionary = dict_new(Vec::new());
    // Root before publishing: a collection may run before the map insert.
    crate::heap::add_global_root(dictionary);
    let mut shared = SHARED_FUNCTION_ATTRS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = shared.get(&entry) {
        return Some(*existing);
    }
    shared.insert(entry, dictionary);
    Some(dictionary)
}

/// Drops the shared function attribute dictionaries at program reset.
pub(crate) fn clear_shared_function_attributes() {
    SHARED_FUNCTION_ATTRS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

/// Reads `name` from a function's attribute dictionary.
///
/// Builtin type spellings (`int`, `tuple`, `dict`, `object`, ...) additionally
/// answer the class protocol CPython's type objects provide: `__new__` is the
/// native constructor slot and `mro`/`__mro__`/`__bases__`/`__base__` describe
/// the type the spelling names.
pub(crate) fn function_attribute(function: i64, name: &str) -> Option<i64> {
    if let Some(attribute) = builtin_type_spelling_attribute(function, name) {
        return Some(attribute);
    }
    let func = as_function(function)?;
    // A bound method forwards attributes to its underlying function, like
    // CPython's method objects (`m.attr` is `m.__func__.attr`).
    if let FunctionBody::BoundMethod {
        receiver, method, ..
    } = &func.body
    {
        if let Some(attribute) = crate::core::methods::bound_method_function(*receiver, method)
            .and_then(|inner| function_attribute(inner, name))
        {
            return Some(attribute);
        }
    }
    // A `classmethod` value binds the owner through `functools.partial`; the
    // descriptor protocol reads `__isabstractmethod__` off the wrapped
    // callable (`_py_abc` computes `__abstractmethods__` this way). Limit the
    // proxy to that descriptor flag: a partial's other slots keep CPython's
    // `functools.partial` surface.
    if name == "__isabstractmethod__" {
        if let FunctionBody::Partial {
            function: target,
            args,
            keywords,
        } = &func.body
        {
            if let Some(attribute) = function_attribute(*target, name) {
                return Some(attribute);
            }
            // `abc.abstractmethod` (and the deprecated `abstractclassmethod`)
            // records the flag in abc's side registry instead of the wrapped
            // function's `__dict__`, so a classmethod-bound `Partial` reads it
            // through the target's registry entry. Only that binding shape
            // (one bound class, no keywords) forwards; a plain
            // `functools.partial` keeps CPython's attribute surface.
            if keywords.is_empty() && args.len() == 1 && as_class(args[0]).is_some() {
                let marked = crate::core::globals::registry_get("abc.abstract")
                    .and_then(as_list)
                    .is_some_and(|items| items.contains(target));
                return marked.then_some(TRUE);
            }
        }
    }
    // CPython publishes `shutil.rmtree.avoids_symlink_attacks` as a function
    // attribute. Hydro's native rmtree is path-walk based rather than fd-walk
    // based, so report the conservative `False`.
    if name == "avoids_symlink_attacks"
        && matches!(
            &func.body,
            FunctionBody::Native {
                module: "shutil",
                name: "rmtree"
            }
        )
    {
        return Some(FALSE);
    }
    if let Some(dictionary) = shared_function_attr_dict_existing(function) {
        if let Some(value) = dict_data(dictionary)?
            .live_entries()
            .find_map(|(key, item)| (as_str(key) == Some(name)).then_some(item))
        {
            return Some(value);
        }
    }
    let dictionary = func.metadata.lock().dict;
    if dictionary == NONE {
        return None;
    }
    dict_data(dictionary)?
        .live_entries()
        .find_map(|(key, item)| (as_str(key) == Some(name)).then_some(item))
}

/// Class-protocol attributes of a builtin type spelling.
///
/// A builtin type name is a callable function value, while `type(x)` and class
/// statements use the cached native class of the same name. CPython has one
/// type object doing both jobs, so the spelling has to answer the class
/// protocol too: `int.mro()`, `int.__mro__`, `int.__bases__`, `int.__base__`
/// and `int.__new__` (`tuple.__new__(cls, iterable)` in `unittest.mock`).
fn builtin_type_spelling_attribute(v: i64, name: &str) -> Option<i64> {
    let native = builtin_type_class(v)?;
    match name {
        // The native class's own `__new__` slot: the constructor that
        // allocates either the plain builtin value or a subclass instance.
        "__new__" => match class_own_lookup(native, "__new__")? {
            ClassEntry::Method(_, function) => Some(function),
            ClassEntry::Attr(item) if as_function(item).is_some() => Some(item),
            ClassEntry::Attr(_) => None,
        },
        // `mro()` binds the native class, so the metaclass slot runs over the
        // type the spelling names (`int.mro()` is `[int, object]`).
        "mro" => Some(bound_method_new(native, name.to_string())),
        // `dict.fromkeys(...)` is a classmethod on the type spelling.
        "fromkeys" if class_display_name(native) == Some("dict") => {
            Some(bound_method_new(native, name.to_string()))
        }
        "__mro__" => Some(tuple_new(class_mro(native))),
        "__bases__" => Some(tuple_new(as_class(native)?.bases.clone())),
        "__base__" => Some(as_class(native)?.bases.first().copied().unwrap_or(NONE)),
        _ => None,
    }
}

/// Snapshot of the attribute names stored in a function's `__dict__`.
pub(crate) fn function_attribute_names(function: i64) -> Vec<String> {
    let Some(func) = as_function(function) else {
        return Vec::new();
    };
    if let FunctionBody::BoundMethod {
        receiver, method, ..
    } = &func.body
    {
        if let Some(inner) = crate::core::methods::bound_method_function(*receiver, method) {
            return function_attribute_names(inner);
        }
    }
    let mut names = Vec::new();
    let shared = shared_function_attr_dict_existing(function);
    let dictionary = shared.unwrap_or_else(|| func.metadata.lock().dict);
    if dictionary == NONE {
        return names;
    }
    if let Some(pairs) = as_dict(dictionary) {
        for (key, _) in pairs {
            if let Some(name) = as_str(*key) {
                if !names.iter().any(|existing| existing == name) {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

/// The live function attribute dictionary (`__dict__`), created on first
/// access so `f.__dict__[...] = value` and `f.__dict__.update(...)` persist.
pub(crate) fn function_dict(function: i64) -> Option<i64> {
    if let Some(dictionary) = shared_function_attr_dict(function) {
        return Some(dictionary);
    }
    let func = as_function(function)?;
    let existing = func.metadata.lock().dict;
    if existing != NONE {
        return Some(existing);
    }
    let dictionary = dict_new(Vec::new());
    let roots = crate::heap::root_values(&[dictionary]);
    func.metadata.lock().dict = dictionary;
    crate::heap::write_barrier_edge(function, dictionary);
    crate::heap::release_roots(roots);
    Some(dictionary)
}

/// Overrides a function value's `__name__` for internal runtime modules.
///
/// Used where CPython's module attribute is a type whose `__name__` differs
/// from Hydro's dispatch spelling (`threading.Lock.__name__` is `lock`). The
/// callable dispatch still uses the stored `FunctionBody`, so only the
/// user-visible name changes.
pub(crate) fn function_override_name(function: i64, name: &str) {
    let Some(func) = as_function(function) else {
        return;
    };
    let mut state = func.metadata.lock();
    state.name = Some(name.to_string());
    state.name_value = None;
}

/// Stores `name = value` on a function value.
///
/// Returns `false` when the value has no writable attribute surface (a native
/// function, a builtin or a bound method) or when a string slot received a
/// non-string value; the caller raises the matching error.
pub(crate) fn function_setattr(function: i64, name: &str, new_value: i64) -> bool {
    if !function_has_attributes(function) {
        return false;
    }
    let Some(func) = as_function(function) else {
        return false;
    };
    match name {
        "__name__" | "__qualname__" => {
            let Some(text) = as_str(new_value).map(str::to_string) else {
                return false;
            };
            let mut state = func.metadata.lock();
            if name == "__name__" {
                state.name = Some(text);
                state.name_value = None;
            } else {
                state.qualname = Some(text);
                state.qualname_value = None;
            }
            true
        }
        "__doc__" => {
            func.metadata.lock().doc = Some(new_value);
            crate::heap::write_barrier_edge(function, new_value);
            true
        }
        "__module__" => {
            func.metadata.lock().module = Some(new_value);
            crate::heap::write_barrier_edge(function, new_value);
            true
        }
        "__annotations__" => {
            func.metadata.lock().annotations = Some(new_value);
            crate::heap::write_barrier_edge(function, new_value);
            true
        }
        "__dict__" => {
            if dict_data(new_value).is_none() {
                return false;
            }
            if let Some(entry) = shared_function_entry(function) {
                crate::heap::add_global_root(new_value);
                SHARED_FUNCTION_ATTRS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(entry, new_value);
            } else {
                func.metadata.lock().dict = new_value;
                crate::heap::write_barrier_edge(function, new_value);
            }
            true
        }
        _ => {
            let Some(dictionary) = function_dict(function) else {
                return false;
            };
            let key = str_alloc(name.to_string());
            let roots = crate::heap::root_values(&[key, new_value]);
            crate::container::dict_set(dictionary, key, new_value);
            crate::heap::release_roots(roots);
            !crate::exc::pending()
        }
    }
}

/// Mutable access to a function value's record.
fn function_object_mut(function: i64) -> Option<&'static mut FunctionObj> {
    if !is_heap(function) || (function & !TAG_MASK) == 0 {
        return None;
    }
    // SAFETY: heap tag checked; the function stays live for the call.
    let obj = unsafe { &mut *((function & !TAG_MASK) as *mut HydroObj) };
    if obj.kind != KIND_FUNCTION {
        return None;
    }
    match obj.data_mut() {
        ObjDataMut::Function(func) => Some(func),
        _ => None,
    }
}

/// Positions of the positional parameters (`/` and normal slots) in a
/// function's attached signature.
fn function_positional_indices(function: i64) -> Vec<usize> {
    function_signature(function)
        .iter()
        .enumerate()
        .filter(|(_, param)| matches!(param.kind, ParamKind::Positional | ParamKind::PosOnly))
        .map(|(index, _)| index)
        .collect()
}

/// `function.__defaults__`: the tuple of positional defaults, or [`NONE`]
/// when no positional parameter has one.
pub(crate) fn function_defaults(function: i64) -> i64 {
    let mut defaults = Vec::new();
    for index in function_positional_indices(function) {
        if let Some(default) = function_signature(function)[index].default {
            defaults.push(default);
        }
    }
    if defaults.is_empty() {
        return NONE;
    }
    tuple_new(defaults)
}

/// Replaces `function.__defaults__` (a tuple, or [`NONE`] to clear).
///
/// CPython maps the tuple onto the trailing positional parameters; this
/// updates the attached signature so later calls through the runtime binder
/// observe the new defaults.
pub(crate) fn function_set_defaults(function: i64, defaults: i64) -> bool {
    let _graph = crate::heap::graph_lock();
    let positional = function_positional_indices(function);
    if defaults == NONE {
        let Some(func) = function_object_mut(function) else {
            return false;
        };
        for index in positional {
            func.signature[index].default = None;
        }
        return true;
    }
    let Some(items) = as_tuple(defaults).map(|items| items.to_vec()) else {
        return false;
    };
    if items.len() > positional.len() {
        return false;
    }
    let Some(func) = function_object_mut(function) else {
        return false;
    };
    for &index in &positional {
        func.signature[index].default = None;
    }
    let start = positional.len() - items.len();
    for (offset, item) in items.into_iter().enumerate() {
        let index = positional[start + offset];
        func.signature[index].default = Some(item);
        crate::heap::write_barrier_edge(function, item);
    }
    true
}

/// Clears every positional default (`del f.__defaults__`).
pub(crate) fn function_clear_defaults(function: i64) {
    let _graph = crate::heap::graph_lock();
    if let Some(func) = function_object_mut(function) {
        for param in &mut func.signature {
            if matches!(param.kind, ParamKind::Positional | ParamKind::PosOnly) {
                param.default = None;
            }
        }
    }
}

/// `function.__kwdefaults__`: the keyword-only defaults as a fresh mapping,
/// or [`NONE`] when no keyword-only parameter has one.
pub(crate) fn function_kwdefaults(function: i64) -> i64 {
    let mut pairs = Vec::new();
    for param in function_signature(function) {
        if param.kind == ParamKind::KwOnly && !param.name.starts_with('\0') {
            if let Some(default) = param.default {
                pairs.push((str_alloc(param.name.clone()), default));
            }
        }
    }
    if pairs.is_empty() {
        return NONE;
    }
    let roots =
        crate::heap::root_values(&pairs.iter().flat_map(|(k, v)| [*k, *v]).collect::<Vec<_>>());
    let dict = dict_new(pairs);
    crate::heap::release_roots(roots);
    dict
}

/// Replaces `function.__kwdefaults__` (a mapping, or [`NONE`] to clear).
pub(crate) fn function_set_kwdefaults(function: i64, defaults: i64) -> bool {
    let _graph = crate::heap::graph_lock();
    if defaults == NONE {
        function_clear_kwdefaults(function);
        if let Some(func) = function_object_mut(function) {
            func.metadata.set_kwdefaults(Some(NONE));
        }
        return true;
    }
    let Some(pairs) = as_dict(defaults).map(|pairs| pairs.to_vec()) else {
        return false;
    };
    let Some(func) = function_object_mut(function) else {
        return false;
    };
    // The call binder reads the assigned mapping through the slot
    // ([`function_kwdefaults_slot`]), so an explicitly written dictionary takes
    // precedence over the signature's literal defaults.
    func.metadata.set_kwdefaults(Some(defaults));
    for param in &mut func.signature {
        // Hidden closure-capture slots are not Python keyword-only parameters;
        // writing `__kwdefaults__` must never make them required.
        if param.kind != ParamKind::KwOnly || param.name.starts_with('\0') {
            continue;
        }
        param.default = pairs
            .iter()
            .find_map(|(key, value)| (as_str(*key) == Some(param.name.as_str())).then_some(*value));
        if let Some(default) = param.default {
            crate::heap::write_barrier_edge(function, default);
        }
    }
    refresh_call_shape_flags(func, Some(defaults));
    true
}

/// Clears every keyword-only default (`del f.__kwdefaults__`).
pub(crate) fn function_clear_kwdefaults(function: i64) {
    let _graph = crate::heap::graph_lock();
    if let Some(func) = function_object_mut(function) {
        func.metadata.set_kwdefaults(None);
        for param in &mut func.signature {
            if param.kind == ParamKind::KwOnly && !param.name.starts_with('\0') {
                param.default = None;
            }
        }
        refresh_call_shape_flags(func, None);
    }
}

/// Number of free variables a function value carries (CPython's
/// `len(co_freevars)`).
pub(crate) fn function_freevar_count(function: i64) -> usize {
    match as_function(function).map(|func| &func.body) {
        Some(FunctionBody::Wrapper { captures, .. } | FunctionBody::Host { captures, .. }) => {
            captures.len()
        }
        _ => 0,
    }
}

/// Names of the free variables a function value closes over, in capture order
/// (CPython's `co_freevars`).
///
/// Captures are encoded as leading hidden NUL-prefixed signature parameters
/// (`\0capture:<name>`, or legacy `\0capture<index>` whose original name is
/// unavailable). The returned vector always has one entry per capture so its
/// length matches `function_freevar_count`, padding unknown names with empty
/// strings.
pub(crate) fn function_freevar_names(function: i64) -> Vec<String> {
    let count = function_freevar_count(function);
    if count == 0 {
        return Vec::new();
    }
    let mut names = Vec::with_capacity(count);
    for param in function_signature(function) {
        if !param.name.starts_with("\u{0}capture") {
            continue;
        }
        names.push(
            param
                .name
                .strip_prefix("\u{0}capture:")
                .unwrap_or_default()
                .to_string(),
        );
        if names.len() == count {
            break;
        }
    }
    while names.len() < count {
        names.push(String::new());
    }
    names
}

thread_local! {
    /// Free-variable names of materialised function code objects, keyed by the
    /// code object's address and tagged with the heap generation that owns it.
    static CODE_FREEVARS: RefCell<HashMap<usize, (u64, Vec<String>)>> =
        RefCell::new(HashMap::new());
}

/// Records the free-variable names of a materialised function code object.
pub(crate) fn code_note_freevars(code: i64, names: Vec<String>) {
    let key = (code & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    CODE_FREEVARS.with(|map| {
        map.borrow_mut().insert(key, (generation, names));
    });
}

/// The recorded free-variable count of a code object.
pub(crate) fn code_freevars(code: i64) -> Option<usize> {
    let key = (code & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    CODE_FREEVARS.with(|map| {
        map.borrow()
            .get(&key)
            .filter(|(owner, _)| *owner == generation)
            .map(|(_, names)| names.len())
    })
}

/// The recorded free-variable names of a code object (empty when unrecorded or
/// stale for the current heap generation).
pub(crate) fn code_freevar_names(code: i64) -> Vec<String> {
    let key = (code & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    CODE_FREEVARS.with(|map| {
        map.borrow()
            .get(&key)
            .filter(|(owner, _)| *owner == generation)
            .map(|(_, names)| names.clone())
            .unwrap_or_default()
    })
}

/// Executable state a code object was materialised from.
///
/// Assigning `dst.__code__ = src.__code__` must make calls to `dst` run the
/// code of `src`, but Hydro's code objects carry metadata only. The snapshot
/// recorded when the source code object is created lets the assignment swap in
/// the executable body (entry/token, captures, signature and flags) while the
/// destination keeps its own `__name__`/`__doc__`/`__dict__`.
#[derive(Clone)]
struct CodeBodySnapshot {
    body: FunctionBody,
    arity: usize,
    full_entry: usize,
    flags: u32,
    signature: Vec<ParamMeta>,
    params: Vec<String>,
    /// `__builtins__` mapping the source function resolved against; a
    /// `FunctionType(code, globals)` construction inherits it when `globals`
    /// carries no explicit binding (CPython's bpo-42990 rule).
    builtins: Option<i64>,
}

thread_local! {
    /// Executable-body snapshots of materialised code objects, keyed by the
    /// code object's address and tagged with the owning heap generation.
    static CODE_BODIES: RefCell<HashMap<usize, (u64, CodeBodySnapshot)>> =
        RefCell::new(HashMap::new());
}

/// Hydro values owned by a function body (traced GC edges).
fn code_body_values(body: &FunctionBody) -> Vec<i64> {
    match body {
        FunctionBody::Wrapper { captures, .. } | FunctionBody::Host { captures, .. } => {
            captures.clone()
        }
        FunctionBody::ItemGetter { keys } => keys.clone(),
        FunctionBody::Partial {
            function,
            args,
            keywords,
        } => {
            let mut values = Vec::with_capacity(1 + args.len() + keywords.len());
            values.push(*function);
            values.extend_from_slice(args);
            values.extend(keywords.iter().map(|(_, value)| *value));
            values
        }
        FunctionBody::BoundMethod {
            receiver, function, ..
        } => {
            let mut values = Vec::with_capacity(2);
            values.push(*receiver);
            if *function != NONE {
                values.push(*function);
            }
            values
        }
        FunctionBody::ContextFunction { manager, function } => vec![*manager, *function],
        FunctionBody::Exec {
            globals, locals, ..
        } => vec![*globals, *locals],
        FunctionBody::Native { .. }
        | FunctionBody::Builtin(_)
        | FunctionBody::AttributeGetter { .. }
        | FunctionBody::MethodCaller { .. }
        | FunctionBody::Identity
        | FunctionBody::Hna { .. } => Vec::new(),
    }
}

/// Records the executable body of a freshly materialised code object.
fn note_code_body(code: i64, function: i64, func: &FunctionObj) {
    if !matches!(
        &func.body,
        FunctionBody::Wrapper { .. } | FunctionBody::Host { .. } | FunctionBody::Exec { .. }
    ) {
        return;
    }
    // The snapshot lives outside the collector's graph, so every Hydro value
    // it clones must be rooted for as long as it can be installed on another
    // function.
    for value in code_body_values(&func.body) {
        crate::heap::add_global_root(value);
    }
    for param in &func.signature {
        if let Some(default) = param.default {
            crate::heap::add_global_root(default);
        }
    }
    let builtins = crate::core::methods::function_builtins_of(function);
    crate::heap::add_global_root(builtins);
    let snapshot = CodeBodySnapshot {
        body: func.body.clone(),
        arity: func.arity,
        full_entry: func.full_entry,
        flags: func.flags,
        signature: func.signature.clone(),
        params: func.params.clone(),
        builtins: Some(builtins),
    };
    let key = (code & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    CODE_BODIES.with(|map| {
        map.borrow_mut().insert(key, (generation, snapshot));
    });
}

/// The executable body a code object was materialised from, if still owned by
/// the current heap generation.
fn code_body_snapshot(code: i64) -> Option<CodeBodySnapshot> {
    let key = (code & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    CODE_BODIES.with(|map| {
        map.borrow()
            .get(&key)
            .filter(|(owner, _)| *owner == generation)
            .map(|(_, snapshot)| snapshot.clone())
    })
}

thread_local! {
    /// Namespace a runtime-constructed function resolves against
    /// (`types.FunctionType(code, globals)` / `type(f)(code, globals)`), keyed
    /// by the function object's address and tagged with the owning heap
    /// generation. The mappings are installed as process roots, so the side
    /// table (outside the collector's graph) cannot leave a dangling value.
    static RUNTIME_GLOBALS: RefCell<HashMap<usize, (u64, i64)>> =
        RefCell::new(HashMap::new());
    /// `__builtins__` mapping recorded for a runtime-constructed function.
    static RUNTIME_BUILTINS: RefCell<HashMap<usize, (u64, i64)>> =
        RefCell::new(HashMap::new());
}

/// The namespace recorded for a runtime-constructed function.
pub(crate) fn function_runtime_globals(function: i64) -> Option<i64> {
    let key = (function & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    RUNTIME_GLOBALS.with(|map| {
        map.borrow()
            .get(&key)
            .filter(|(owner, _)| *owner == generation)
            .map(|(_, globals)| *globals)
    })
}

/// The `__builtins__` mapping recorded for a runtime-constructed function.
pub(crate) fn function_runtime_builtins(function: i64) -> Option<i64> {
    let key = (function & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    RUNTIME_BUILTINS.with(|map| {
        map.borrow()
            .get(&key)
            .filter(|(owner, _)| *owner == generation)
            .map(|(_, builtins)| *builtins)
    })
}

/// Builds a function from a materialised code object and a live globals
/// mapping, backing `types.FunctionType(code, globals[, name])` and the
/// `type(function)(code, globals)` spelling.
///
/// The executable body comes from the code object's recorded source snapshot;
/// compiled bodies resolve module globals against their defining module, so the
/// supplied mapping is observable through `__globals__` but does not rebind the
/// compiled name lookups.
pub(crate) fn function_from_code(code: i64, globals: i64, name: Option<String>) -> Option<i64> {
    let snapshot = code_body_snapshot(code)?;
    let state = as_code(code)?;
    let CodeBodySnapshot {
        body,
        arity,
        full_entry,
        flags,
        signature,
        params,
        builtins,
    } = snapshot;
    // bpo-42990: an explicit `__builtins__` in the supplied globals wins; a
    // namespace without one inherits the builtins of the code's source scope.
    let explicit_builtins = dict_data(globals).and_then(|data| {
        data.live_entries().find_map(|(key, item)| {
            (as_str(key) == Some("__builtins__"))
                .then_some(item)
                .and_then(|bound| {
                    if dict_data(bound).is_some() {
                        Some(bound)
                    } else {
                        as_module(bound).map(|module| crate::modules::module_dict(module.name()))
                    }
                })
        })
    });
    let inherited_builtins = explicit_builtins.or(builtins);
    let function_name = name.unwrap_or_else(|| state.name.clone());
    let mut func = FunctionObj {
        body,
        arity,
        name: function_name,
        flags,
        full_entry,
        signature,
        def_line: 0,
        metadata: FunctionMetadata::new(),
        params,
    };
    refresh_call_shape_flags(&mut func, None);
    let function = alloc(KIND_FUNCTION, ObjData::Function(func));
    crate::heap::add_global_root(globals);
    let key = (function & !TAG_MASK) as usize;
    let generation = crate::heap::generation();
    RUNTIME_GLOBALS.with(|map| {
        map.borrow_mut().insert(key, (generation, globals));
    });
    if let Some(builtins) = inherited_builtins {
        crate::heap::add_global_root(builtins);
        RUNTIME_BUILTINS.with(|map| {
            map.borrow_mut().insert(key, (generation, builtins));
        });
    }
    Some(function)
}

/// `function.__code__`: the assigned code object, or the metadata
/// materialised from the attached signature (created once and rooted, so
/// repeated reads are identical and the untouched metadata slot stays safe).
pub(crate) fn function_code_value(function: i64) -> i64 {
    let Some(func) = as_function(function) else {
        return NONE;
    };
    if let Some(code) = func.metadata.lock().code {
        return code;
    }
    let code = code_new(function_code_state(function));
    code_note_freevars(code, function_freevar_names(function));
    crate::heap::add_thread_root(code);
    note_code_body(code, function, func);
    func.metadata.lock().code = Some(code);
    code
}

/// `co_flags` of the function's already-materialised `__code__`, or `None` when
/// no code object has been installed yet.
///
/// Unlike [`function_code_value`] this never allocates, so callers on the call
/// path (fiber creation asking whether `types.coroutine` marked the function)
/// can consult the flags without materialising a code object per call.
pub(crate) fn function_materialised_code_flags(function: i64) -> Option<u32> {
    let func = as_function(function)?;
    let code = func.metadata.lock().code?;
    as_code(code).map(|state| state.flags)
}

/// Installs an assigned `function.__code__` value.
///
/// The code object's recorded source body (see [`CodeBodySnapshot`]) becomes
/// the function's executable state, so the copied body runs. Code objects the
/// runtime did not materialise from a Hydro function keep their metadata-only
/// meaning.
pub(crate) fn function_set_code(function: i64, code: i64) -> bool {
    let Some(target) = function_object_mut(function) else {
        return false;
    };
    if let Some(snapshot) = code_body_snapshot(code) {
        let _graph = crate::heap::graph_lock();
        target.body = snapshot.body;
        target.arity = snapshot.arity;
        target.full_entry = snapshot.full_entry;
        target.flags = snapshot.flags;
        target.signature = snapshot.signature;
        target.params = snapshot.params;
        let assigned = target.metadata.kwdefaults_fast();
        refresh_call_shape_flags(target, assigned);
    }
    crate::heap::add_thread_root(code);
    target.metadata.lock().code = Some(code);
    true
}

/// `function.__type_params__`: the assigned tuple, or the empty tuple.
pub(crate) fn function_type_params(function: i64) -> i64 {
    let Some(func) = as_function(function) else {
        return tuple_new(Vec::new());
    };
    // Release the metadata lock before allocating the empty tuple: the
    // collector traces function metadata through this same non-reentrant
    // mutex, so an allocation under the guard deadlocks under GC stress.
    let params = func.metadata.lock().type_params;
    match params {
        Some(params) => params,
        None => tuple_new(Vec::new()),
    }
}

/// Replaces `function.__type_params__` with a tuple.
pub(crate) fn function_set_type_params(function: i64, params: i64) -> bool {
    if as_tuple(params).is_none() {
        return false;
    }
    let Some(func) = as_function(function) else {
        return false;
    };
    crate::heap::add_thread_root(params);
    func.metadata.lock().type_params = Some(params);
    true
}

/// Removes one entry from a function's `__dict__` (`del f.name`).
pub(crate) fn function_delattr(function: i64, name: &str) -> bool {
    if !function_has_attributes(function) {
        return false;
    }
    let Some(func) = as_function(function) else {
        return false;
    };
    // A generated non-closure function stores its attributes in the shared
    // per-entry dictionary (so they survive re-evaluating the function
    // reference), exactly where `function_setattr` writes them. Prefer that
    // dictionary, then fall back to the per-object metadata dictionary.
    let dictionary = shared_function_attr_dict_existing(function).or_else(|| {
        let dictionary = func.metadata.lock().dict;
        (dictionary != NONE).then_some(dictionary)
    });
    let Some(dictionary) = dictionary else {
        return false;
    };
    let key = str_alloc(name.to_string());
    let roots = crate::heap::root_values(&[key]);
    let removed = dict_pairs_mut(dictionary)
        .and_then(|mut pairs| pairs.remove(key))
        .is_some();
    crate::heap::release_roots(roots);
    removed
}

/// Clears a function's `__doc__` (`del f.__doc__`).
pub(crate) fn function_clear_doc(function: i64) {
    if let Some(func) = as_function(function) {
        func.metadata.lock().doc = None;
    }
}

/// Clears a function's `__module__` (`del f.__module__`).
pub(crate) fn function_clear_module(function: i64) {
    if let Some(func) = as_function(function) {
        func.metadata.lock().module = None;
    }
}

/// Clears a function's `__annotations__` (`del f.__annotations__`).
pub(crate) fn function_clear_annotations(function: i64) {
    if let Some(func) = as_function(function) {
        func.metadata.lock().annotations = None;
    }
}

/// Allocates a native bound method value (`receiver.method`).
pub(crate) fn bound_method_new(receiver: i64, method: String) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::BoundMethod {
                receiver,
                method: method.clone(),
                function: NONE,
            },
            arity: usize::MAX,
            name: method,
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Allocates a bound method that snapshots the class function it resolved.
///
/// CPython's bound method stores its `__func__`; reassigning the class or
/// instance attribute afterwards does not retarget it. Native spellings keep
/// [`bound_method_new`] so their name dispatch (and `classmethod`/`staticmethod`
/// binding) is unchanged.
pub(crate) fn bound_method_snapshot(receiver: i64, method: String, function: i64) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::BoundMethod {
                receiver,
                method: method.clone(),
                function,
            },
            arity: usize::MAX,
            name: method,
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Allocates the callable returned by `_GeneratorContextManager.__call__`.
pub(crate) fn context_function_new(manager: i64, function: i64) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::ContextFunction { manager, function },
            arity: usize::MAX,
            name: "contextmanager".to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Allocates the identity callable returned by `functools.lru_cache` (the
/// decorator) and used by `functools.cache`.
pub(crate) fn identity_function_new(name: &str) -> i64 {
    alloc(
        KIND_FUNCTION,
        ObjData::Function(FunctionObj {
            body: FunctionBody::Identity,
            arity: 1,
            name: name.to_string(),
            flags: 0,
            full_entry: 0,
            signature: Vec::new(),
            def_line: 0,
            metadata: FunctionMetadata::default(),
            params: Vec::new(),
        }),
    )
}

/// Allocates a callable member of a loaded extension module.
pub(crate) fn ext_function_new(module: u64, method: u32, name: String) -> i64 {
    alloc(
        KIND_EXT_FUNCTION,
        ObjData::ExtFunction(ExtFunctionState {
            module,
            method,
            name,
            metadata: Mutex::new(ExtFunctionMetadata::default()),
        }),
    )
}

/// Creates a lazy generator object. No body code runs until the first
/// `hydro_iter_next`.
pub(crate) fn fiber_generator_new(entry: usize, name: String, args: Vec<i64>) -> Option<i64> {
    fiber_alloc(crate::fiber::FiberKind::Generator, entry, name, args)
}

/// Creates a coroutine object. No body code runs until the first `await`.
pub(crate) fn fiber_coroutine_new(entry: usize, name: String, args: Vec<i64>) -> Option<i64> {
    fiber_alloc(crate::fiber::FiberKind::Coroutine, entry, name, args)
}

/// Creates a lazy async generator object. No body code runs until the first
/// `__anext__`/`asend`.
pub(crate) fn fiber_async_generator_new(entry: usize, name: String, args: Vec<i64>) -> Option<i64> {
    fiber_alloc(crate::fiber::FiberKind::AsyncGenerator, entry, name, args)
}

fn fiber_alloc(
    kind: crate::fiber::FiberKind,
    entry: usize,
    name: String,
    args: Vec<i64>,
) -> Option<i64> {
    let mut state = crate::fiber::FiberState::new(kind, entry, name, args)?;
    // Coroutine origin metadata is captured at creation time, before the body
    // runs, exactly when CPython snapshots the creating frame chain.
    if kind == crate::fiber::FiberKind::Coroutine {
        state.origin = crate::core::trace::capture_coroutine_origin();
    }
    Some(alloc(KIND_FIBER, ObjData::Fiber(state)))
}

#[inline]
pub(crate) fn exception_new(data: ExcData) -> i64 {
    alloc_typed(KIND_EXCEPTION, data)
}

/// Allocates a `_thread` lock object (`locked() == False`).
pub(crate) fn lock_new() -> i64 {
    alloc(KIND_LOCK, ObjData::Lock(LockState::new()))
}

/// Allocates a reentrant lock (`threading.RLock`).
pub(crate) fn lock_new_reentrant() -> i64 {
    alloc(KIND_LOCK, ObjData::Lock(LockState::new_reentrant()))
}

/// Allocates a `threading.Thread` object with an explicit `daemon` flag.
/// `args` is immutable afterwards; callers that want CPython's default pass
/// `daemon = false`.
pub(crate) fn thread_new_with_daemon(
    target: i64,
    args: Vec<i64>,
    name: String,
    daemon: bool,
) -> i64 {
    alloc(
        KIND_THREAD,
        ObjData::Thread(ThreadState::new(target, args, name, daemon)),
    )
}

/// Allocates a `threading.Event` object.
pub(crate) fn event_new() -> i64 {
    alloc(KIND_EVENT, ObjData::Event(EventState::new()))
}

/// Allocates a `queue.Queue` object. `maxsize <= 0` means unbounded.
///
/// The tagged value is installed on the queue state right after the
/// allocation so that a later push can publish an insertion barrier for its
/// item. No allocation and no safepoint happen between the two statements, so
/// the queue is never traced with a missing owner tag.
pub(crate) fn queue_new(maxsize: usize) -> i64 {
    queue_new_kind(QueueKind::Fifo, maxsize)
}

/// Allocates a queue with an explicit dequeue order (`LifoQueue`,
/// `PriorityQueue`).
pub(crate) fn queue_new_kind(kind: QueueKind, maxsize: usize) -> i64 {
    let value = alloc(
        KIND_QUEUE,
        ObjData::Queue(QueueState::new_kind(kind, maxsize)),
    );
    if let Some(queue) = as_queue(value) {
        queue.set_owner(value);
    }
    value
}

/// Allocates a `multiprocessing.Process` object. `args` is immutable.
pub(crate) fn process_new(target: i64, args: Vec<i64>, name: String) -> i64 {
    alloc(
        KIND_PROCESS,
        ObjData::Process(ProcessState::new(target, args, name)),
    )
}

/// Allocates a `multiprocessing.Queue` object around an inherited socketpair.
pub(crate) fn mp_queue_new(read_fd: i32, write_fd: i32, maxsize: usize) -> i64 {
    alloc(
        KIND_MPQUEUE,
        ObjData::MpQueue(MpQueueState::new(read_fd, write_fd, maxsize)),
    )
}

/// Allocates a joinable `multiprocessing.Queue` with shared task counters.
pub(crate) fn mp_queue_new_joinable(read_fd: i32, write_fd: i32, maxsize: usize) -> i64 {
    alloc(
        KIND_MPQUEUE,
        ObjData::MpQueue(MpQueueState::new_with_joinable(
            read_fd, write_fd, maxsize, true,
        )),
    )
}

/// Rebuilds a `multiprocessing.Queue` from descriptors inherited across the
/// `exec` performed by the spawn start method; no new socketpair is created.
pub(crate) fn mp_queue_from_fds(read_fd: i32, write_fd: i32) -> i64 {
    mp_queue_new(read_fd, write_fd, 0)
}

/// Allocates a `multiprocessing.Pool` object. Both queue vectors are immutable
/// afterwards and are traced as GC edges.
pub(crate) fn pool_new(task_queues: Vec<i64>, result_queues: Vec<i64>) -> i64 {
    alloc(
        KIND_POOL,
        ObjData::Pool(PoolState::new(task_queues, result_queues)),
    )
}

/// Allocates a `socket` object around native socket state.
pub(crate) fn socket_new(state: crate::modules::socket::SocketState) -> i64 {
    alloc(KIND_SOCKET, ObjData::Socket(state))
}

/// Allocates a text read-mode file object with the content already decoded.
pub(crate) fn file_new_read(path: String, content: String) -> i64 {
    alloc(KIND_FILE, ObjData::File(FileState::new_read(path, content)))
}

/// Allocates a text read-mode file object from raw bytes, decoding them with
/// `encoding` (including a leading BOM of the BOM forms). A malformed stream
/// raises `UnicodeDecodeError` and yields `None`.
pub(crate) fn file_new_read_encoded(path: String, content: Vec<u8>, encoding: FileEncoding) -> i64 {
    let head = &content[..content.len().min(4)];
    let (resolved, bom) = encoding.detect(head);
    let text =
        match decode_file_text_errored(&content[bom.min(content.len())..], resolved, "strict") {
            Ok(text) => text,
            Err(error) => return raise_file_error(error),
        };
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_read_with_encoding(path, text, encoding)),
    )
}

pub(crate) fn file_new_read_encoded_configured(
    path: String,
    content: Vec<u8>,
    encoding: FileEncoding,
    config: FileConfig,
) -> i64 {
    let head = &content[..content.len().min(4)];
    let (resolved, bom) = encoding.detect(head);
    let source_ascii = content.is_ascii() && bom == 0;
    let decoded: Result<String, Vec<u8>> = match resolved {
        FileEncoding::Utf8 | FileEncoding::Utf8Sig => {
            let utf8 = if source_ascii {
                // ASCII bytes are valid UTF-8, so adopt the buffer without a
                // second validation pass.
                Ok(unsafe { String::from_utf8_unchecked(content) })
            } else {
                String::from_utf8(content)
            };
            match utf8 {
                Ok(mut text) => {
                    if bom > 0 && bom <= text.len() {
                        text.drain(..bom);
                    }
                    Ok(text)
                }
                Err(error) => {
                    let bytes = error.into_bytes();
                    let skip = bom.min(bytes.len());
                    match decode_file_text_errored(&bytes[skip..], resolved, &config.errors) {
                        Ok(text) => Ok(text),
                        Err(_) => Err(bytes),
                    }
                }
            }
        }
        FileEncoding::Ascii => {
            let skip = bom.min(content.len());
            if content[skip..].is_ascii() {
                Ok(String::from_utf8(content).unwrap())
            } else {
                match decode_file_text_errored(&content[skip..], resolved, &config.errors) {
                    Ok(text) => Ok(text),
                    Err(_) => Err(content),
                }
            }
        }
        _ => {
            let skip = bom.min(content.len());
            match decode_file_text_errored(&content[skip..], resolved, &config.errors) {
                Ok(text) => Ok(text),
                Err(_) => Err(content),
            }
        }
    };
    match decoded {
        Ok(text) => {
            let (translated, mask) = translate_read_newlines_owned(text, config.newline);
            let mut inner = FileInner::new(
                Some(FileBody::Read(ReadText::new_mapped(
                    translated,
                    source_ascii.then_some(true),
                ))),
                0,
                resolved,
                bom,
                std::fs::File::open(&path).ok(),
            );
            inner.seekable = true;
            inner.buffer_mode = config.buffer;
            let state = FileState::make(
                inner,
                path,
                'r',
                false,
                encoding,
                &config,
                false,
                FileClass::TextIOWrapper,
            );
            state
                .newline_mask
                .store(mask, std::sync::atomic::Ordering::Release);
            alloc(KIND_FILE, ObjData::File(state))
        }
        Err(content) => alloc(
            KIND_FILE,
            ObjData::File(FileState::new_read_lazy(
                path, content, encoding, resolved, bom, &config,
            )),
        ),
    }
}

/// Allocates a binary read-mode file object holding the raw file content.
pub(crate) fn file_new_read_bytes(path: String, content: Vec<u8>) -> i64 {
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_read_bytes(path, content)),
    )
}

fn file_new_read_binary_live_config(
    path: String,
    mut file: std::fs::File,
    config: &FileConfig,
) -> i64 {
    let (seekable, len, pos) = probe_file(&mut file);
    let mut inner = FileInner::new(
        Some(FileBody::ReadWrite(file)),
        usize::try_from(pos).unwrap_or(usize::MAX),
        FileEncoding::Utf8,
        0,
        None,
    );
    inner.seekable = seekable;
    inner.buffer_mode = config.buffer;
    inner.raw_pos = pos;
    inner.file_len = len;
    inner.append = false;
    let class = if config.buffer == BufferMode::Unbuffered {
        FileClass::FileIO
    } else {
        FileClass::BufferedReader
    };
    let state = FileState::make(
        inner,
        path,
        'r',
        true,
        FileEncoding::Utf8,
        config,
        false,
        class,
    );
    alloc(KIND_FILE, ObjData::File(state))
}

/// Allocates a binary read-mode file object backed by a live descriptor.
pub(crate) fn file_new_read_binary_live(path: String, file: std::fs::File) -> i64 {
    file_new_read_binary_live_config(path, file, &FileConfig::buffered())
}

pub(crate) fn file_new_read_binary_live_configured(
    path: String,
    file: std::fs::File,
    config: FileConfig,
) -> i64 {
    file_new_read_binary_live_config(path, file, &config)
}

/// Allocates a read-only file object backed by a child process pipe.
pub(crate) fn file_new_pipe(reader: std::process::ChildStdout, binary: bool) -> i64 {
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_pipe(reader, binary)),
    )
}

#[cfg(unix)]
pub(crate) fn file_new_fd_read(
    path: String,
    fd: std::os::unix::io::RawFd,
    mode: char,
    binary: bool,
    encoding: FileEncoding,
    buffered: bool,
) -> i64 {
    let config = if buffered {
        FileConfig::buffered()
    } else {
        FileConfig::unbuffered()
    };
    file_new_fd_read_configured(path, fd, mode, binary, encoding, config)
}

#[cfg(unix)]
pub(crate) fn file_new_fd_read_configured(
    path: String,
    fd: std::os::unix::io::RawFd,
    mode: char,
    binary: bool,
    encoding: FileEncoding,
    config: FileConfig,
) -> i64 {
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_fd_read(
            path, mode, fd, binary, encoding, &config,
        )),
    )
}

#[cfg(unix)]
pub(crate) fn file_new_fd_write(
    path: String,
    fd: std::os::unix::io::RawFd,
    mode: char,
    binary: bool,
    encoding: FileEncoding,
) -> i64 {
    file_new_fd_write_configured(path, fd, mode, binary, encoding, FileConfig::unbuffered())
}

#[cfg(unix)]
pub(crate) fn file_new_fd_write_configured(
    path: String,
    fd: std::os::unix::io::RawFd,
    mode: char,
    binary: bool,
    encoding: FileEncoding,
    config: FileConfig,
) -> i64 {
    use std::os::unix::io::FromRawFd as _;
    // SAFETY: the caller transfers ownership of a valid open descriptor.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_write(
            path, mode, file, binary, encoding, &config,
        )),
    )
}

#[cfg(unix)]
pub(crate) fn file_new_fd_read_write(
    path: String,
    fd: std::os::unix::io::RawFd,
    mode: char,
    binary: bool,
    encoding: FileEncoding,
) -> i64 {
    file_new_fd_read_write_configured(path, fd, mode, binary, encoding, FileConfig::unbuffered())
}

#[cfg(unix)]
pub(crate) fn file_new_fd_read_write_configured(
    path: String,
    fd: std::os::unix::io::RawFd,
    mode: char,
    binary: bool,
    encoding: FileEncoding,
    config: FileConfig,
) -> i64 {
    use std::os::unix::io::FromRawFd as _;
    // SAFETY: the caller transfers ownership of a valid open descriptor.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_read_write(
            path, mode, file, binary, encoding, &config,
        )),
    )
}

/// Allocates a write/append-mode file object around an open OS handle.
pub(crate) fn file_new_write(path: String, mode: char, file: std::fs::File, binary: bool) -> i64 {
    file_new_write_encoded(path, mode, file, binary, FileEncoding::Utf8)
}

pub(crate) fn file_new_write_encoded(
    path: String,
    mode: char,
    file: std::fs::File,
    binary: bool,
    encoding: FileEncoding,
) -> i64 {
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_write(
            path,
            mode,
            file,
            binary,
            encoding,
            &FileConfig::unbuffered(),
        )),
    )
}

pub(crate) fn file_new_write_encoded_configured(
    path: String,
    mode: char,
    file: std::fs::File,
    binary: bool,
    encoding: FileEncoding,
    config: FileConfig,
) -> i64 {
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_write(
            path, mode, file, binary, encoding, &config,
        )),
    )
}

/// Allocates a read/write (`+` mode) file object around an open OS handle.
pub(crate) fn file_new_read_write(
    path: String,
    mode: char,
    file: std::fs::File,
    binary: bool,
) -> i64 {
    file_new_read_write_encoded(path, mode, file, binary, FileEncoding::Utf8)
}

pub(crate) fn file_new_read_write_encoded(
    path: String,
    mode: char,
    file: std::fs::File,
    binary: bool,
    encoding: FileEncoding,
) -> i64 {
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_read_write(
            path,
            mode,
            file,
            binary,
            encoding,
            &FileConfig::unbuffered(),
        )),
    )
}

pub(crate) fn file_new_read_write_encoded_configured(
    path: String,
    mode: char,
    file: std::fs::File,
    binary: bool,
    encoding: FileEncoding,
    config: FileConfig,
) -> i64 {
    alloc(
        KIND_FILE,
        ObjData::File(FileState::new_read_write(
            path, mode, file, binary, encoding, &config,
        )),
    )
}

/// Updates the shared buffering mode of an existing file stream.
pub(crate) fn file_configure_buffer(file: i64, mode: BufferMode) {
    if let Some(state) = as_file(file) {
        let binary = state.binary;
        let writable = state.writable;
        let encoding = state.encoding;
        let newline = state.newline;
        let mut inner = state.lock();
        inner.buffer_mode = mode;
        inner.write_fast_cap = write_fast_cap(binary, writable, encoding, newline, &inner);
    }
}

/// Allocates a second view of `source` that reports `class` but shares the
/// same cursor and body.
pub(crate) fn file_set_path_display(file: i64, display: PathDisplay) {
    if let Some(state) = as_file(file) {
        state.set_path_display(display);
    }
}

/// Sets the explicitly supplied encoding name reported by `file.encoding`.
pub(crate) fn file_set_encoding_display(file: i64, display: Option<String>) {
    if let Some(state) = as_file(file) {
        state.set_encoding_display(display);
    }
}

pub(crate) fn file_binary_view(source: i64) -> Option<i64> {
    let file = as_file(source)?;
    let class = if file.mode() == 'r' {
        FileClass::BufferedReader
    } else {
        FileClass::BufferedWriter
    };
    let wrapped = FileState {
        inner: Arc::clone(&file.inner),
        path: file.path.clone(),
        mode: file.mode,
        binary: true,
        encoding: file.encoding,
        newline: file.newline,
        errors: file.errors.clone(),
        class: AtomicU8::new(class.tag()),
        newline_mask: AtomicU8::new(file.newline_mask.load(std::sync::atomic::Ordering::Acquire)),
        path_display: Mutex::new(file.path_display_value()),
        writable: file.writable,
        encoding_display: Mutex::new(file.encoding_display()),
        plus: file.plus_mode(),
    };
    Some(alloc(KIND_FILE, ObjData::File(wrapped)))
}

pub(crate) fn file_wrap(source: i64, class: FileClass) -> Option<i64> {
    let file = as_file(source)?;
    let wrapped = FileState {
        inner: Arc::clone(&file.inner),
        path: file.path.clone(),
        mode: file.mode,
        binary: file.binary,
        encoding: file.encoding,
        newline: file.newline,
        errors: file.errors.clone(),
        class: AtomicU8::new(class.tag()),
        newline_mask: AtomicU8::new(file.newline_mask.load(std::sync::atomic::Ordering::Acquire)),
        path_display: Mutex::new(file.path_display_value()),
        writable: file.writable,
        encoding_display: Mutex::new(file.encoding_display()),
        plus: file.plus_mode(),
    };
    Some(alloc(KIND_FILE, ObjData::File(wrapped)))
}

/// Allocates a `csv.reader` from already parsed rows. `header` is `Some` for
/// a `DictReader`.
pub(crate) fn csv_reader_new(rows: Vec<Vec<String>>, header: Option<Vec<String>>) -> i64 {
    csv_reader_new_full(rows, header, None, None)
}

/// Allocates a `csv.DictReader` with its `restkey`/`restval` options.
pub(crate) fn csv_reader_new_full(
    rows: Vec<Vec<String>>,
    header: Option<Vec<String>>,
    restkey: Option<String>,
    restval: Option<String>,
) -> i64 {
    alloc(
        KIND_CSVREADER,
        ObjData::CsvReader(CsvReaderState {
            rows,
            header,
            restkey,
            restval,
            index: AtomicUsize::new(0),
        }),
    )
}

/// Allocates a `csv.writer` around a file object. `fieldnames` is `Some` for
/// a `DictWriter`.
pub(crate) fn csv_writer_new(file: i64, fieldnames: Option<Vec<String>>) -> i64 {
    alloc(
        KIND_CSVWRITER,
        ObjData::CsvWriter(CsvWriterState { file, fieldnames }),
    )
}

// Python-visible semantics

/// Exact number of values in `range(start, stop, step)`.
///
/// `i64` bounds allow a length up to `2^64 - 1` (`range(i64::MIN,
/// i64::MAX)`), which `i64` cannot represent. The computation is done in
/// `i128` so no intermediate can overflow; a degenerate `step == 0` is
/// treated as an empty range. Use this when the exact count is observable —
/// `len()` overflow, indexing/slicing, reversed iteration and range equality
/// — and [`range_len`] when a clamped hint is enough.
pub(crate) fn range_length_u128(start: i64, stop: i64, step: i64) -> u128 {
    if step == 0 {
        return 0;
    }
    let (start, stop, step) = (start as i128, stop as i128, step as i128);
    let length = if step > 0 {
        if start >= stop {
            0
        } else {
            (stop - start + step - 1) / step
        }
    } else if start <= stop {
        0
    } else {
        (start - stop + (-step) - 1) / (-step)
    };
    // A length is non-negative, so the `i128 -> u128` cast cannot wrap.
    length as u128
}

/// Number of values in `range(start, stop, step)` as `Py_ssize_t`.
///
/// `len(range(...))` converts the exact length with `PyLong_AsSsize_t`, so a
/// range longer than `sys.maxsize` raises even though its members, slices and
/// iteration stay usable: `None` is that overflow. `i64` bounds alone can
/// produce a length of up to `2^64 - 1` (`range(i64::MIN, i64::MAX)`).
pub(crate) fn range_length_i64(bounds: &RangeBounds) -> Option<i64> {
    match bounds {
        RangeBounds::Small { start, stop, step } => {
            i64::try_from(range_length_u128(*start, *stop, *step)).ok()
        }
        RangeBounds::Big { .. } => i64::try_from(bounds.length()).ok(),
    }
}

/// Number of values in `range(start, stop, step)`, saturating at `i64::MAX`.
///
/// This is the clamped length hint: a degenerate `step == 0` is treated as an
/// empty range and an overflow saturates instead of reporting `None`.
pub(crate) fn range_len(start: i64, stop: i64, step: i64) -> i64 {
    if step == 0 {
        return 0;
    }
    let (start, stop, step) = (start as i128, stop as i128, step as i128);
    let length = if step > 0 {
        if start >= stop {
            0
        } else {
            (stop - start + step - 1) / step
        }
    } else if start <= stop {
        0
    } else {
        (start - stop + (-step) - 1) / (-step)
    };
    i64::try_from(length).unwrap_or(i64::MAX)
}

/// Whether `v` is an exact `int`, including `bool`.
///
/// CPython's `range.__contains__`/`count`/`index` take the arithmetic
/// membership path only for exact `PyLong`s; every other object (a float, an
/// `int` subclass instance, `test.support.ALWAYS_EQ`) is compared
/// element-wise so its own `__eq__` decides.
pub(crate) fn is_exact_integer(v: i64) -> bool {
    // A `BigInt` is still an exact `PyLong`; only floats, `int` subclass
    // instances and arbitrary objects take the element-wise search path.
    is_int(v) || as_bigint(v).is_some() || v == TRUE || v == FALSE
}

/// The `index`-th value of `range(start, stop, step)`, or `None` when the
/// index is past the end. Arithmetic is done in `i128`; out-of-range
/// intermediates are reported as the end of the range.
#[inline]
pub(crate) fn range_item(start: i64, stop: i64, step: i64, index: usize) -> Option<i64> {
    // The overwhelmingly common `range(n)` / `range(a, b)` step walks by one:
    // keep it in tagged-integer arithmetic without the 128-bit multiply.
    if step == 1 {
        // `index` can exceed `i64::MAX` for a range whose length approaches
        // `usize::MAX` (`range(i64::MIN, i64::MAX)`); evaluate in `i128` so
        // the in-range check still lands on an exact `i64`.
        let value = i128::from(start) + index as i128;
        return (value < i128::from(stop)).then_some(value as i64);
    }
    if step == -1 {
        let value = i128::from(start) - index as i128;
        return (value > i128::from(stop)).then_some(value as i64);
    }
    if step == 0 {
        return None;
    }
    let value = (start as i128).checked_add((index as i128).checked_mul(step as i128)?)?;
    let in_bounds = if step > 0 {
        value < stop as i128
    } else {
        value > stop as i128
    };
    if in_bounds {
        i64::try_from(value).ok()
    } else {
        None
    }
}

/// Upper bound for a lazy walk over a range, as a `u128` position counter.
///
/// A range can be longer than `u128::MAX` (`range(2**1000)`), so the count
/// saturates: a walk that reaches `u128::MAX` has long passed any reachable
/// position. Element-wise searches (`count`/`index`/`__contains__` for
/// non-integers) use this together with [`range_member_at`].
pub(crate) fn range_walk_len(bounds: &RangeBounds) -> u128 {
    if let Some((start, stop, step)) = bounds.small() {
        return range_length_u128(start, stop, step);
    }
    u128::try_from(bounds.length()).unwrap_or(u128::MAX)
}

/// The member at `position` as a tagged value, or `None` past the end.
///
/// Lazily computed so a huge range never materialises: the `i64` fast path
/// keeps [`range_item`], the big payload evaluates `start + position * step`
/// exactly and promotes the result.
pub(crate) fn range_member_at(bounds: &RangeBounds, position: u128) -> Option<i64> {
    if let Some((start, stop, step)) = bounds.small() {
        let index = usize::try_from(position).ok()?;
        return range_item(start, stop, step, index).map(crate::ops::int_result);
    }
    let position = BigInt::from(position);
    if position >= bounds.length() {
        return None;
    }
    Some(bigint_new(bounds.item(&position)))
}

/// `repr()` of a range, matching Python (`range(0, 5)` for step 1).
pub(crate) fn range_repr(start: i64, stop: i64, step: i64) -> String {
    if step == 1 {
        format!("range({start}, {stop})")
    } else {
        format!("range({start}, {stop}, {step})")
    }
}

/// Whether `v` is an immediate scalar or a plain native builtin object (not
/// a user instance, subclass wrapper, module, class, extension object, ...).
///
/// Such a receiver's attribute lookup is a pure builtin table lookup with no
/// `__getattr__`/property/descriptor user code, so a dynamic method call may
/// skip materialising a bound method when the lookup succeeds.
#[inline]
pub(crate) fn is_plain_builtin(v: i64) -> bool {
    if is_int(v) || is_special(v) {
        return matches!(v, NONE | FALSE | TRUE);
    }
    if !is_heap(v) {
        return false;
    }
    // SAFETY: heap tag checked; object rooted for the call (the caller keeps
    // the receiver alive across the lookup).
    let Some(obj) = (unsafe { as_obj(v) }) else {
        return false;
    };
    matches!(
        obj.kind,
        KIND_STR
            | KIND_FLOAT
            | KIND_LIST
            | KIND_DICT
            | KIND_TUPLE
            | KIND_SET
            | KIND_RANGE
            | KIND_BYTES
            | KIND_BYTEARRAY
            | KIND_BIGINT
            | KIND_MEMORYVIEW
    )
}

/// Borrows a plain immutable `bytes` payload, excluding `bytearray` and
/// user subclass instances (which may run user code or be mutated).
#[inline]
pub(crate) fn plain_bytes(v: i64) -> Option<&'static [u8]> {
    if !is_heap(v) {
        return None;
    }
    // SAFETY: heap tag checked; object rooted for the call.
    let obj = unsafe { as_obj(v) }?;
    if obj.kind != KIND_BYTES {
        return None;
    }
    // SAFETY: the allocator installed a bytes payload for this kind.
    Some(unsafe { (*(obj.data as *const Vec<u8>)).as_slice() })
}

/// Python type name, used in error messages.
pub(crate) fn type_name(v: i64) -> &'static str {
    if is_int(v) {
        return "int";
    }
    if is_special(v) {
        return match v >> 3 {
            0 => "NoneType",
            1 | 2 => "bool",
            3 => "NotImplementedType",
            4 => "ellipsis",
            _ => "object",
        };
    }
    if is_heap(v) {
        if is_frozen_set(v) {
            return instance_class_name(v).unwrap_or("frozenset");
        }
        // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
        return match unsafe { as_obj(v) }.map(|o| o.data_ref()) {
            Some(ObjDataRef::Str(_)) => "str",
            Some(ObjDataRef::Float(_)) => "float",
            Some(ObjDataRef::Complex(_)) => "complex",
            Some(ObjDataRef::BigInt(_)) => "int",
            Some(ObjDataRef::Exception(e)) => e.name,
            Some(ObjDataRef::List(_)) => "list",
            Some(ObjDataRef::Dict(_)) => "dict",
            Some(ObjDataRef::Iter(_)) => "iterator",
            // Internal accumulator: unreachable from user code, but reported
            // as the value it will finish as.
            Some(ObjDataRef::StrBuilder(_)) => "str",
            Some(ObjDataRef::Tuple(_)) => "tuple",
            Some(ObjDataRef::Set(_)) => "set",
            Some(ObjDataRef::Range { .. }) => "range",
            Some(ObjDataRef::Function(function)) => match &function.body {
                FunctionBody::Partial { .. } => "partial",
                _ => "function",
            },
            Some(ObjDataRef::Lock(_)) => "lock",
            Some(ObjDataRef::Thread(_)) => "Thread",
            Some(ObjDataRef::Event(_)) => "Event",
            Some(ObjDataRef::Queue(_)) => "Queue",
            Some(ObjDataRef::Process(_)) => "Process",
            Some(ObjDataRef::MpQueue(_)) => "Queue",
            Some(ObjDataRef::Pool(_)) => "Pool",
            Some(ObjDataRef::File(_)) => "file",
            Some(ObjDataRef::CsvReader(_)) => "csv.reader",
            Some(ObjDataRef::CsvWriter(_)) => "csv.writer",
            Some(ObjDataRef::Bytes(_)) => "bytes",
            Some(ObjDataRef::Random(_)) => "Random",
            Some(ObjDataRef::Path(_)) => "Path",
            Some(ObjDataRef::ArgParser(_)) => "ArgumentParser",
            Some(ObjDataRef::Namespace(_)) => "Namespace",
            Some(ObjDataRef::DefaultDict(_)) => "defaultdict",
            // Internal deque state is never user-exposed; report a sane name.
            Some(ObjDataRef::Deque(_)) => "deque",
            // Internal lru_cache state is never user-exposed either.
            Some(ObjDataRef::LruCache(_)) => "object",
            // Internal memio stream state is never user-exposed either.
            Some(ObjDataRef::MemIo(_)) => "object",
            Some(ObjDataRef::Pattern(_)) => "Pattern",
            Some(ObjDataRef::Match(_)) => "Match",
            Some(ObjDataRef::Socket(_)) => "socket",
            Some(ObjDataRef::Class(_)) => "type",
            Some(ObjDataRef::Instance(_)) => "instance",
            Some(ObjDataRef::ExtFunction(_)) => "builtin_function_or_method",
            Some(ObjDataRef::Capsule { .. }) => "PyCapsule",
            // The specific extension type name is only available through
            // `type_name_of`, which can return owned text.
            Some(ObjDataRef::ExtObject(_)) => "object",
            Some(ObjDataRef::Module(_)) => "module",
            Some(ObjDataRef::StdStream(_)) => "TextIOWrapper",
            Some(ObjDataRef::Cell(_)) => "cell",
            Some(ObjDataRef::Frame(_)) => "frame",
            Some(ObjDataRef::Code(_)) => "code",
            Some(ObjDataRef::SemLock(_)) => "SemLock",
            Some(ObjDataRef::Template(_)) => "Template",
            Some(ObjDataRef::Interpolation(_)) => "Interpolation",
            Some(ObjDataRef::ByteArray(_)) => "bytearray",
            Some(ObjDataRef::MemoryView(_)) => "memoryview",
            Some(ObjDataRef::DictView(state)) => state.kind.type_name(),
            Some(ObjDataRef::Super(_)) => "super",
            // A user-defined exception reports its nearest native ancestor
            // here; [`type_name_of`] resolves the Python class name.
            Some(ObjDataRef::ExcInstance(state)) => state.data.name,
            Some(ObjDataRef::Descriptor(state)) => state.kind.type_name(),
            Some(ObjDataRef::Fiber(state)) => match state.kind {
                crate::fiber::FiberKind::Generator => "generator",
                crate::fiber::FiberKind::Coroutine => "coroutine",
                crate::fiber::FiberKind::AsyncGenerator => "async_generator",
            },
            None => "object",
        };
    }
    "object"
}

/// One entry of the native-class cache.
///
/// `generation` is the heap generation the class belongs to. A reset bumps the
/// generation before freeing the heap, so a stale entry is rejected instead of
/// handing user code a tagged value whose cell may already be reused.
#[derive(Clone, Copy)]
struct CachedClass {
    generation: u64,
    class: i64,
}

thread_local! {
    /// Cached native classes returned by `type()` for primitive values while
    /// the heap is still thread-local. The classes are heap objects and are
    /// registered as *permanent* thread roots (`heap::add_thread_root`); the
    /// cache is cleared by the runtime reset before the heap is freed.
    static TYPE_CLASS_CACHE: RefCell<NameMap<CachedClass>> = RefCell::new(NameMap::default());
    /// Cached `type` metadata built on first use: the `__dict__` mapping, the
    /// `__annotations__` descriptor it holds and the `type.__annotations__`
    /// mapping. Registered as GC roots and cleared with the class cache, so a
    /// reset never leaves a dangling entry behind.
    static TYPE_METADATA: RefCell<[Option<i64>; 3]> = const { RefCell::new([None; 3]) };
}

/// Process-wide native class cache used after the heap becomes shared.
///
/// CPython's type objects are unique: `type(x) is int` and class lookup by
/// slot owner must agree in every thread. Building a fresh native class per
/// thread breaks identity across worker threads (for example comparing an
/// `int` against an `IntEnum` member created on the main thread).
static SHARED_TYPE_CLASS_CACHE: LazyLock<Mutex<NameMap<CachedClass>>> =
    LazyLock::new(|| Mutex::new(NameMap::default()));

/// Process-wide `type` metadata matching [`SHARED_TYPE_CLASS_CACHE`].
static SHARED_TYPE_METADATA: LazyLock<Mutex<[Option<i64>; 3]>> =
    LazyLock::new(|| Mutex::new([None; 3]));

fn lock_shared_type_classes() -> MutexGuard<'static, NameMap<CachedClass>> {
    SHARED_TYPE_CLASS_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_shared_type_metadata() -> MutexGuard<'static, [Option<i64>; 3]> {
    SHARED_TYPE_METADATA
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reads one cached native-class entry from the active heap's cache.
fn cached_type_class_entry(name: &str) -> Option<CachedClass> {
    if crate::heap::is_shared() {
        lock_shared_type_classes().get(name).copied()
    } else {
        TYPE_CLASS_CACHE.with(|cache| cache.borrow().get(name).copied())
    }
}

/// Removes one cached native-class entry from the active heap's cache.
fn remove_type_class_entry(name: &str) {
    if crate::heap::is_shared() {
        lock_shared_type_classes().remove(name);
    } else {
        TYPE_CLASS_CACHE.with(|cache| cache.borrow_mut().remove(name));
    }
}

/// Publishes the main thread's cached classes into the process-wide cache when
/// the heap switches to shared mode.
pub(crate) fn on_heap_shared() {
    let generation = crate::heap::generation();
    let entries: Vec<(String, CachedClass)> =
        TYPE_CLASS_CACHE.with(|cache| cache.borrow_mut().drain().collect());
    if !entries.is_empty() {
        let valid: Vec<(String, CachedClass)> = entries
            .into_iter()
            .filter(|(name, cached)| {
                cached.generation == generation
                    && crate::heap::is_registered_class_named(cached.class, name)
            })
            .collect();
        let mut shared = lock_shared_type_classes();
        for (name, cached) in valid {
            shared.entry(name).or_insert_with(|| {
                crate::heap::add_global_root(cached.class);
                cached
            });
        }
    }
    let slots = TYPE_METADATA.with(|metadata| {
        let mut metadata = metadata.borrow_mut();
        let slots = *metadata;
        *metadata = [None; 3];
        slots
    });
    let mut shared_metadata = lock_shared_type_metadata();
    for (slot, value) in slots.into_iter().enumerate() {
        if let Some(value) = value {
            if shared_metadata[slot].is_none() {
                crate::heap::add_global_root(value);
                shared_metadata[slot] = Some(value);
            }
        }
    }
}

/// Cache slot of `type.__dict__`.
const TYPE_NAMESPACE_SLOT: usize = 0;
/// Cache slot of `type.__dict__["__annotations__"]`.
const TYPE_ANNOTATIONS_DESCRIPTOR_SLOT: usize = 1;
/// Cache slot of `type.__annotations__`.
const TYPE_ANNOTATIONS_SLOT: usize = 2;

/// Reads one [`TYPE_METADATA`] slot.
fn type_metadata(slot: usize) -> Option<i64> {
    if crate::heap::is_shared() {
        lock_shared_type_metadata()[slot]
    } else {
        TYPE_METADATA.with(|cache| cache.borrow()[slot])
    }
}

/// Publishes one [`TYPE_METADATA`] slot and keeps the value alive for as long
/// as the cache entry exists.
fn set_type_metadata(slot: usize, value: i64) {
    if crate::heap::is_shared() {
        crate::heap::add_global_root(value);
        lock_shared_type_metadata()[slot] = Some(value);
    } else {
        crate::heap::add_thread_root(value);
        TYPE_METADATA.with(|cache| cache.borrow_mut()[slot] = Some(value));
    }
}

/// Drops the `type` caches: the native classes `type()` hands out and the
/// `type.__dict__`/`type.__annotations__` metadata built on demand. Called
/// before the heap is freed, so no cached value outlives its objects.
pub(crate) fn clear_type_class_cache() {
    TYPE_CLASS_CACHE.with(|cache| cache.borrow_mut().clear());
    TYPE_METADATA.with(|cache| *cache.borrow_mut() = [None; 3]);
    lock_shared_type_classes().clear();
    *lock_shared_type_metadata() = [None; 3];
}

/// Cached native class named `name`, created (and registered as a permanent
/// collector root) on first use.
///
/// A hit is validated before it is handed out: the entry must belong to the
/// current heap generation and still name a live class object, otherwise it is
/// dropped and the class is rebuilt. The hit is re-rooted (idempotently) so a
/// cache entry can never rely on a root that a scoped `release_roots` marker
/// has already removed.
pub(crate) fn native_class(name: &str) -> i64 {
    let generation = crate::heap::generation();
    let cached = cached_type_class_entry(name);
    if let Some(CachedClass {
        generation: cached_generation,
        class,
    }) = cached
    {
        if cached_generation == generation && crate::heap::is_registered_class_named(class, name) {
            if !crate::heap::is_shared() {
                crate::heap::add_thread_root(class);
            }
            return class;
        }
        remove_type_class_entry(name);
    }
    let class = if name == "type" {
        // `type` is a real class in CPython, and its C-level operations are
        // inherited by every metaclass. Build it with those entries so
        // `class Meta(type)`, `super().__new__(...)` in a metaclass and
        // `cls.mro()` resolve them instead of reporting `AttributeError`.
        type_native_class()
    } else if name == "object" {
        object_native_class()
    } else if name == "dict" {
        // `dict` is the one native class user code subclasses directly
        // (`class EnumDict(dict)` in `enum.py`), so it carries CPython's
        // mapping surface instead of an empty namespace.
        dict_native_class()
    } else if name == "defaultdict" {
        // `collections.defaultdict` is a `dict` subclass in CPython, and user
        // code derives from it (`class FreezableDefaultDict(defaultdict)`).
        // The class therefore carries the native mapping surface plus the
        // factory-aware `__init__`/`__missing__` slots.
        crate::modules::collections::defaultdict_native_class()
    } else if name == DICT_METHODS_CLASS_NAME {
        dict_methods_native_class()
    } else if matches!(name, "int" | "str" | "float" | "bytes" | "complex") {
        scalar_native_class(name)
    } else if name == "bool" {
        // `bool` is its own class; `int`'s ancestry is modelled by the
        // `isinstance`/`issubclass` type checks, but `class B(bool)` and
        // `type(True)` still need a real class object.
        class_new_multi(
            "bool".to_string(),
            vec![native_class("int")],
            NONE,
            Vec::new(),
            vec![(SCALAR_CLASS_MARKER.to_string(), TRUE)],
        )
    } else if matches!(
        name,
        "list" | "set" | "frozenset" | "tuple" | "bytearray" | "range" | "memoryview"
    ) {
        container_native_class(name)
    } else if name == "code" {
        // `types.CodeType` is a real class in CPython, and `unittest.mock`
        // reads `CodeType.__init__` (through `inspect.signature`) and
        // `dir(CodeType)` to build fake code objects.
        code_native_class()
    } else if name == "SemLock" {
        crate::modules::multiprocessing::semlock::semlock_class()
    } else if name == "partial" {
        class_new_multi(
            "partial".to_string(),
            vec![object_class()],
            NONE,
            Vec::new(),
            Vec::new(),
        )
    } else if matches!(name, "generator" | "coroutine" | "async_generator") {
        // `type(gen)`/`type(agen)` report real classes whose protocol methods
        // are reachable both unbound (`type(it).__anext__(it)`) and through
        // `types.GeneratorType`/`CoroutineType`/`AsyncGeneratorType`.
        crate::core::methods::fiber_type_class(name)
    } else if name == "Interpolation" {
        // `type(t"...".interpolations[0])` is the class user code matches
        // against. Positional class patterns need `__match_args__`, exactly
        // like CPython's `_PyInterpolation_InitTypes`.
        let class = class_new("Interpolation".to_string(), NONE, Vec::new());
        let roots = crate::heap::root_values(&[class]);
        let fields = ["value", "expression", "conversion", "format_spec"]
            .into_iter()
            .map(|field| str_alloc(field.to_string()))
            .collect();
        class_set_attr(class, "__match_args__".to_string(), tuple_new(fields));
        crate::heap::release_roots(roots);
        class
    } else if name == "property" {
        // `type(property(...))`, the base of `class P(property)` and the
        // `builtins.property` spelling share this class.
        property_native_class()
    } else if name == "enumerate" {
        // The base of `class MyEnum(enumerate)`; its subclass instances carry
        // the enumerate state and iterate/next through native slots.
        enumerate_native_class()
    } else if name == "super" {
        // The base of `class mysuper(super)`.
        super_native_class()
    } else {
        class_new(name.to_string(), NONE, Vec::new())
    };
    if crate::heap::is_shared() {
        crate::heap::add_global_root(class);
        let mut cache = lock_shared_type_classes();
        if let Some(CachedClass {
            generation: existing_generation,
            class: existing,
        }) = cache.get(name).copied()
        {
            if existing_generation == generation {
                return existing;
            }
        }
        cache.insert(name.to_string(), CachedClass { generation, class });
    } else {
        crate::heap::add_thread_root(class);
        TYPE_CLASS_CACHE.with(|cache| {
            cache
                .borrow_mut()
                .insert(name.to_string(), CachedClass { generation, class })
        });
    }
    class
}

// -------------------------------------------------------------------------
// Native `dict` subclasses
// -------------------------------------------------------------------------
//
// A class statement may derive from the native `dict` class (`class
// EnumDict(dict)` in `enum.py`). In CPython such an instance *is* a dict: it
// owns C-level mapping storage, `d[key] = value` needs no `__setitem__`
// override, and `super().__setitem__` reaches the native slot. Hydro instances
// are attribute bags, so the mapping lives in a real `dict` value held in a
// reserved instance attribute (which the collector already traces with the
// instance) and the native `dict` class supplies the mapping methods. The
// reserved names start with NUL, which no Python attribute or class member can
// spell, so the storage never collides with user data.

/// Reserved instance attribute holding a native `dict` subclass's mapping.
const NATIVE_DICT_DATA_ATTR: &str = "\u{0}hydro_dict_data";
/// Marker attribute every native `dict` class carries.
const NATIVE_DICT_MARKER: &str = "\u{0}hydro_native_dict";
/// Name of the private class that receives the unbound `dict` methods.
const DICT_METHODS_CLASS_NAME: &str = "__hydro_dict_methods__";
/// Marker attribute of the private class, so a user class that happens to use
/// the same name is never mistaken for it.
const DICT_METHODS_MARKER: &str = "\u{0}hydro_dict_methods";
/// Reserved instance attribute holding the native container payload of a
/// `tuple`/`list`/`set`/`frozenset` subclass instance.
const CONTAINER_PAYLOAD_ATTR: &str = "\u{0}hydro_container_payload";
/// Reserved instance attribute holding the native scalar payload of an
/// `int`/`str`/`bytes`/`float`/`bool` subclass instance.
const SCALAR_PAYLOAD_ATTR: &str = "\u{0}hydro_scalar_payload";
/// Marker attribute carried by every native scalar class.
const SCALAR_CLASS_MARKER: &str = "\u{0}hydro_native_scalar";
/// Marker attribute carried by the native `frozenset` class (but not by a
/// user subclass, which inherits no own attributes), so a frozen set is
/// recognized from the class payload alone rather than a thread-local cache.
const FROZENSET_CLASS_MARKER: &str = "\u{0}hydro_native_frozenset";
/// Reserved instance attribute holding the property descriptor payload of a
/// `property` subclass instance (`class P(property)`). Invisible to Python
/// attribute access and traced by the collector like any other instance edge.
const PROPERTY_PAYLOAD_ATTR: &str = "\u{0}hydro_property_payload";
/// Reserved instance attribute holding the super-proxy payload of a `super`
/// subclass instance (`class mysuper(super)`).
const SUPER_PAYLOAD_ATTR: &str = "\u{0}hydro_super_payload";
/// Reserved instance attributes of an `enumerate` (subclass) instance: the
/// secondary iterator and the next index to report.
const ENUMERATE_SOURCE_ATTR: &str = "\u{0}hydro_enumerate_source";
const ENUMERATE_INDEX_ATTR: &str = "\u{0}hydro_enumerate_index";
/// Marker attribute carried by the native `property`/`super` classes (and
/// inherited by their subclasses), so the descriptor/super unwrapping in
/// [`as_descriptor`]/[`as_super`] only locks the attribute table for the rare
/// instance subclasses instead of every ordinary object.
const PROPERTY_CLASS_MARKER: &str = "\u{0}hydro_native_property";
const SUPER_CLASS_MARKER: &str = "\u{0}hydro_native_super";

// Frozen-class-attribute marker bits cached on [`ClassState`]. Probes that
// previously hashed into `state.attr_positions` on every method call now test
// these bits with one field load.
const CLASS_MARKER_SCALAR: u32 = 1 << 0;
const CLASS_MARKER_FROZENSET: u32 = 1 << 1;
const CLASS_MARKER_PROPERTY: u32 = 1 << 2;
const CLASS_MARKER_SUPER: u32 = 1 << 3;
const CLASS_MARKER_NATIVE_DICT: u32 = 1 << 4;
const CLASS_MARKER_DICT_METHODS: u32 = 1 << 5;

/// Marker bits carried by a class's own frozen attribute names.
fn class_attr_markers(attrs: &[(String, i64)]) -> u32 {
    let mut bits = 0u32;
    for (name, _) in attrs {
        bits |= match name.as_str() {
            SCALAR_CLASS_MARKER => CLASS_MARKER_SCALAR,
            FROZENSET_CLASS_MARKER => CLASS_MARKER_FROZENSET,
            PROPERTY_CLASS_MARKER => CLASS_MARKER_PROPERTY,
            SUPER_CLASS_MARKER => CLASS_MARKER_SUPER,
            NATIVE_DICT_MARKER => CLASS_MARKER_NATIVE_DICT,
            DICT_METHODS_MARKER => CLASS_MARKER_DICT_METHODS,
            _ => 0,
        };
    }
    bits
}

/// Whether `class` or an ancestor in its linearization carries `markers`.
#[inline]
fn class_has_marker(class: i64, markers: u32) -> bool {
    as_class(class).is_some_and(|state| state.marker_bits & markers != 0)
}

/// The native `dict` class, as `type({})` reports it.
pub(crate) fn dict_class() -> i64 {
    native_class("dict")
}

/// Whether `v` is the native `dict` class.
pub(crate) fn is_native_dict_class(v: i64) -> bool {
    as_class(v).is_some_and(|state| state.own_markers & CLASS_MARKER_NATIVE_DICT != 0)
}

/// Whether `class` is the native `dict` class or derives from it.
#[inline]
pub(crate) fn is_native_dict_subclass(class: i64) -> bool {
    class_has_marker(class, CLASS_MARKER_NATIVE_DICT)
}

/// The private class whose values stand in for the unbound native `dict`
/// methods (`dict.__setitem__`, `super().__len__`).
///
/// A bound-method value holds one receiver, while a class namespace is shared
/// by every instance, so the receiver cannot be the operand. It is this marker
/// class instead; [`crate::core::methods::call`] recognises it by name and
/// marker — not by identity, so the class may be the calling thread's cached
/// copy — and runs the operation on the mapping passed as the first argument.
fn dict_methods_class() -> i64 {
    native_class(DICT_METHODS_CLASS_NAME)
}

/// Builds the private method-receiver class: an empty class carrying only the
/// marker attribute.
fn dict_methods_native_class() -> i64 {
    class_new_full(
        DICT_METHODS_CLASS_NAME.to_string(),
        NONE,
        Vec::new(),
        vec![(DICT_METHODS_MARKER.to_string(), TRUE)],
    )
}

/// Whether `v` is the receiver the unbound native `dict` methods bind to.
pub(crate) fn is_dict_method_receiver(v: i64) -> bool {
    as_class(v).is_some_and(|state| {
        state.name == DICT_METHODS_CLASS_NAME && state.own_markers & CLASS_MARKER_DICT_METHODS != 0
    })
}

/// Whether `function` is one of the unbound native `dict` mapping methods.
pub(crate) fn is_native_dict_method(function: i64) -> bool {
    match as_function(function).map(|function| &function.body) {
        Some(FunctionBody::BoundMethod { receiver, .. }) => is_dict_method_receiver(*receiver),
        _ => false,
    }
}

/// The native `dict` mapping method value `name`, if the class declares one.
pub(crate) fn native_dict_method(name: &str) -> Option<i64> {
    match class_own_lookup(dict_class(), name)? {
        ClassEntry::Method(_, function) if is_native_dict_method(function) => Some(function),
        _ => None,
    }
}

/// Mapping storage of a native `dict` subclass instance.
///
/// `None` when `v` is not an instance of such a class. The storage dict is
/// created on demand (CPython gives every dict subclass instance one) and held
/// in a reserved attribute, so the collector traces it as an instance edge.
pub(crate) fn native_dict_data(instance: i64, create: bool) -> Option<i64> {
    let class = instance_class_value(instance)?;
    if !is_native_dict_subclass(class) {
        return None;
    }
    if let Some(data) = instance_attr(instance, NATIVE_DICT_DATA_ATTR) {
        return Some(data);
    }
    if !create {
        return None;
    }
    let data = dict_new(Vec::new());
    let roots = crate::heap::root_values(std::slice::from_ref(&data));
    instance_setattr_str(instance, NATIVE_DICT_DATA_ATTR, data);
    crate::heap::release_roots(roots);
    Some(data)
}

/// `(key, value)` pairs of any mapping operand: `dict`, `defaultdict` or a
/// native `dict` subclass instance. Never creates storage.
pub(crate) fn mapping_pairs(v: i64) -> Option<&'static [(i64, i64)]> {
    if let Some(dict) = as_dict_data(v) {
        return Some(dict.entries());
    }
    if let Some(pairs) = crate::modules::collections::ordereddict_mapping_pairs(v) {
        return Some(pairs);
    }
    if let Some((pairs, _)) = as_defaultdict(v) {
        return Some(pairs);
    }
    native_dict_data(v, false).and_then(as_dict)
}

/// Whether a native `dict` subclass instance is unhashable, following
/// CPython's `dict` slot: a class that assigns its own `__hash__` decides for
/// itself, and `__hash__ = None` makes it unhashable.
pub(crate) fn dict_subclass_unhashable(v: i64) -> bool {
    let Some(class) = instance_class_value(v) else {
        return false;
    };
    if !is_native_dict_subclass(class) {
        return false;
    }
    match class_lookup(class, "__hash__") {
        None => true,
        Some(ClassEntry::Attr(item)) => item == NONE,
        Some(ClassEntry::Method(_, _)) => false,
    }
}

/// Truthiness of a native `dict` subclass instance: CPython uses the mapping
/// length, so an empty subclass instance is falsy.
///
/// A class that overrides `__bool__`/`__len__` keeps the runtime's generic
/// instance rule, because those method calls cannot run from here.
fn dict_instance_truthy(v: i64, class: i64) -> bool {
    if class_lookup(class, "__bool__").is_some() {
        return true;
    }
    if let Some(entry) = class_lookup(class, "__len__") {
        match entry {
            ClassEntry::Method(_, function) if is_native_dict_method(function) => {}
            _ => return true,
        }
    }
    native_dict_data(v, false)
        .and_then(dict_data)
        .is_some_and(|data| !data.is_empty())
}

/// Native `dict` class carrying CPython's mapping surface.
///
/// Every entry is a bound-method value whose receiver is the private
/// [`dict_methods_class`]; the method dispatcher recognises it and runs the
/// operation on the mapping operand (the first argument). That is what makes
/// `super().__setitem__(key, value)` inside a `dict` subclass a real mapping
/// write instead of an `AttributeError`, and what gives `len(d)`, `iter(d)` and
/// `d[key]` the native behaviour.
///
/// `__init__` and `update` declare `(self, *args, **kwargs)` and a full-argv
/// trampoline, so the shared keyword binder can hand them class-call and
/// `super()` keyword arguments.
fn dict_native_class() -> i64 {
    const MEMBERS: &[&str] = &[
        "__init__",
        "__setitem__",
        "__getitem__",
        "__delitem__",
        "__contains__",
        "__iter__",
        "__len__",
        "__eq__",
        "__ne__",
        "__repr__",
        "__str__",
        "__reversed__",
        "__or__",
        "__ror__",
        "__ior__",
        "get",
        "keys",
        "values",
        "items",
        "update",
        "setdefault",
        "pop",
        "popitem",
        "clear",
        "copy",
        "fromkeys",
    ];
    let receiver = dict_methods_class();
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(MEMBERS.len());
    // The values live in Rust memory the collector cannot scan until the class
    // owns them, so every one is rooted as soon as it is allocated.
    let mut roots_start: Option<usize> = None;
    for name in MEMBERS {
        let function = bound_method_new(receiver, (*name).to_string());
        if matches!(*name, "__init__" | "update") {
            function_set_signature(
                function,
                vec![
                    ParamMeta {
                        name: "self".to_string(),
                        kind: ParamKind::Positional,
                        default: None,
                    },
                    ParamMeta {
                        name: "args".to_string(),
                        kind: ParamKind::VarArg,
                        default: None,
                    },
                    ParamMeta {
                        name: "kwargs".to_string(),
                        kind: ParamKind::KwArg,
                        default: None,
                    },
                ],
            );
            function_set_full_entry(
                function,
                if *name == "__init__" {
                    crate::core::methods::dict_init_entry as *const () as usize
                } else {
                    crate::core::methods::dict_update_entry as *const () as usize
                },
            );
        }
        methods.push(((*name).to_string(), function, MethodKind::Normal));
        let start = crate::heap::root_values(std::slice::from_ref(&function));
        roots_start.get_or_insert(start);
    }
    // `dict.__new__(cls, *args, **kwargs)`: the native allocation slot. A
    // native `dict` subclass instance is allocated together with the mapping
    // storage it owns; the plain `dict` class returns the mapping itself.
    if let Some(new) = crate::core::builtins::builtin_new_function("dict") {
        methods.push(("__new__".to_string(), new, MethodKind::Staticmethod));
        let start = crate::heap::root_values(std::slice::from_ref(&new));
        roots_start.get_or_insert(start);
    }
    let class = class_new_full(
        "dict".to_string(),
        NONE,
        methods,
        vec![(NATIVE_DICT_MARKER.to_string(), TRUE)],
    );
    if let Some(start) = roots_start {
        crate::heap::release_roots(start);
    }
    class
}

/// Native scalar class carrying the introspection entries `enum.py` reads
/// from a data-type base (`__format__`, `__new__`, `__repr__`). The methods
/// dispatch through the existing scalar builtins, so the values they return
/// keep normal Hydro scalar semantics.
fn scalar_native_class(name: &str) -> i64 {
    // `complex` has no two-argument `__scalar_new__` spec, so it carries the
    // full-signature constructor slot instead (`complex.__new__(cls, real,
    // imag)`); every other scalar keeps the shared `__scalar_new__` entry.
    let new_slot = if name == "complex" {
        crate::core::builtins::builtin_new_function("complex")
            .unwrap_or_else(|| native_function_new("builtins", "__scalar_new__", usize::MAX))
    } else {
        native_function_new("builtins", "__scalar_new__", usize::MAX)
    };
    let mut methods = vec![
        (
            "__format__".to_string(),
            native_function_new("builtins", "__scalar_format__", usize::MAX),
            MethodKind::Normal,
        ),
        ("__new__".to_string(), new_slot, MethodKind::Staticmethod),
        (
            "__repr__".to_string(),
            native_function_new("builtins", "__scalar_repr__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__str__".to_string(),
            native_function_new("builtins", "__scalar_str__", usize::MAX),
            MethodKind::Normal,
        ),
        // The builtin hash of the wrapped value; without this slot a mixed-in
        // base (enum.py's `Enum.__hash__`) would win the MRO for an `IntEnum`.
        (
            "__hash__".to_string(),
            native_function_new("builtins", "__object_hash__", usize::MAX),
            MethodKind::Normal,
        ),
    ];
    if name == "complex" {
        // The native `complex` class carries its own protocol surface; a
        // same-named generic slot (`__hash__`) is replaced so mixed-in bases
        // see the complex hash.
        for (method_name, function, kind) in crate::core::builtins::complex_class_methods() {
            if let Some(slot) = methods
                .iter_mut()
                .find(|(existing, _, _)| existing.as_str() == method_name.as_str())
            {
                *slot = (method_name, function, kind);
            } else {
                methods.push((method_name, function, kind));
            }
        }
    }
    class_new_multi(
        name.to_string(),
        vec![object_class()],
        NONE,
        methods,
        vec![(SCALAR_CLASS_MARKER.to_string(), TRUE)],
    )
}

/// The `__init__(self, iterable=(), /)` slot shared by the mutable native
/// containers. The empty-tuple default is how an omitted operand is told
/// apart from an explicit `None` (which `list.__init__` rejects, like
/// CPython).
fn container_init_function(name: &str) -> i64 {
    let entry = match name {
        "list" => crate::core::methods::list_init_entry as *const () as usize,
        _ => crate::core::methods::set_init_entry as *const () as usize,
    };
    let empty = tuple_new(Vec::new());
    let root = crate::heap::root_values(std::slice::from_ref(&empty));
    let function = function_new(entry, 2, format!("{name}.__init__"));
    function_set_signature(
        function,
        vec![
            ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            ParamMeta {
                name: "iterable".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(empty),
            },
        ],
    );
    function_set_full_entry(function, entry);
    crate::heap::release_roots(root);
    function
}

/// Native class of a builtin container type (`type([])`, `type(())`, ...).
///
/// Instances keep their dedicated runtime representation (a list is a list,
/// not an attribute bag), so the class is a type record. It carries the
/// unbound `copy` slot because `copy.copy` reaches builtin containers through
/// `type(x).copy(x)`; the slot receives the container as its only argument.
fn container_native_class(name: &str) -> i64 {
    let copy = function_new(
        crate::core::methods::container_copy_entry as *const () as usize,
        1,
        "copy".to_string(),
    );
    // `tuple.__new__(cls, iterable)`, `list.__new__(...)`: the native
    // allocation slot that also builds subclass instances carrying the
    // builtin contents (`unittest.mock`'s `_Call(tuple)`).
    let mut methods = vec![("copy".to_string(), copy, MethodKind::Normal)];
    let mut roots_source = vec![copy];
    // CPython gives the mutable containers a real `__init__` (the immutable
    // ones inherit `object.__init__`). Without the class entry a subclass's
    // `super().__init__(*args)` would skip `list`/`set` in the MRO and reach
    // `object.__init__`, which rejects the arguments.
    if matches!(name, "list" | "set") {
        let init = container_init_function(name);
        roots_source.push(init);
        methods.push(("__init__".to_string(), init, MethodKind::Normal));
    }
    if let Some(new) = crate::core::builtins::builtin_new_function(name) {
        roots_source.push(new);
        methods.push(("__new__".to_string(), new, MethodKind::Staticmethod));
    }
    // A frozenset hashes by its contents, not by identity: CPython defines
    // `frozenset.__hash__` and subclasses inherit it. The `key_hash` fold is
    // order-independent and matches the bucket used by dict/set membership.
    if name == "frozenset" {
        let hash = native_function_new("builtins", "__frozenset_hash__", usize::MAX);
        roots_source.push(hash);
        methods.push(("__hash__".to_string(), hash, MethodKind::Normal));
    }
    let root = crate::heap::root_values(&roots_source);
    // The marker is an own class attribute, so subclasses inherit the frozen
    // behavior while `is_exact_frozenset` still distinguishes the native type.
    let attrs = if name == "frozenset" {
        vec![(FROZENSET_CLASS_MARKER.to_string(), TRUE)]
    } else {
        Vec::new()
    };
    let class = class_new_multi(name.to_string(), vec![object_class()], NONE, methods, attrs);
    crate::heap::release_roots(root);
    class
}

// -------------------------------------------------------------------------
// Native `property` / `enumerate` / `super` classes
// -------------------------------------------------------------------------
//
// CPython's `property`, `enumerate` and `super` are real types: they can be
// subclassed (`class MyEnum(enumerate)`, `class P(property)`,
// `class mysuper(super)`) and their subclass instances still behave like the
// builtin objects. Hydro has no dedicated object kinds for them, so a
// subclass instance carries the builtin payload of its base in a reserved
// attribute: a `property` descriptor, a `super` proxy, or the enumerate state
// (secondary iterator plus next index). [`as_descriptor`] and [`as_super`]
// unwrap it, so the whole descriptor/super protocol keeps working while
// `type(x)` reports the user class.
//
// The classes are built here (not in `builtins`) because they are cached
// native classes: `type(property(...))`, class-statement bases and the
// `builtins` spellings must all resolve to one class object per heap
// generation.

/// Whether instances of `class` are native `super`/`property`/`TaskGroup`
/// receivers (class-level markers); such instances stay off the plain fast
/// paths. Callers cache the answer per class epoch. The frozen-attribute
/// markers are cached on [`ClassState`]; the `TaskGroup` marker keeps its
/// runtime `class_lookup` so dynamically assigned/deleted class attributes
/// stay exact.
#[inline]
pub(crate) fn class_marks_native_receiver(class: i64) -> bool {
    class_has_marker(class, CLASS_MARKER_SUPER | CLASS_MARKER_PROPERTY)
        || matches!(
            class_lookup(class, crate::modules::asyncio::TASK_GROUP_MARKER),
            Some(ClassEntry::Attr(marker)) if marker == TRUE
        )
}

/// Python-visible class operand of a native constructor slot: a class value or
/// the builtin function value that names the same type.
fn class_operand(v: i64) -> Option<i64> {
    if as_class(v).is_some() {
        Some(v)
    } else {
        builtin_type_class(v)
    }
}

/// One native method value for a cached class: a wrapper entry with the full
/// parameter metadata so the shared binder fills defaults and keywords and
/// `call_user_method` (used by class instantiation and `iter`/`next`) reaches
/// [`function_set_full_entry`].
fn native_signature_method(
    name: &str,
    entry: extern "C" fn(*const i64) -> i64,
    signature: Vec<ParamMeta>,
) -> i64 {
    let arity = signature.len();
    let function = function_new(entry as *const () as usize, arity, name.to_string());
    function_set_signature(function, signature);
    function_set_full_entry(function, entry as *const () as usize);
    function
}

fn param(name: &str) -> ParamMeta {
    ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn default_param(name: &str, default: i64) -> ParamMeta {
    ParamMeta {
        name: name.to_string(),
        kind: ParamKind::Positional,
        default: Some(default),
    }
}

/// `property` subclass instance payload and its installation helper.
fn set_property_payload(instance: i64, payload: i64) {
    let roots = crate::heap::root_values(&[instance, payload]);
    instance_setattr_str(instance, PROPERTY_PAYLOAD_ATTR, payload);
    crate::heap::release_roots(roots);
}

/// `enumerate` subclass instance state (secondary iterator, next index).
fn enumerate_state(instance: i64) -> Option<(i64, i64)> {
    let source = instance_attr(instance, ENUMERATE_SOURCE_ATTR)?;
    let index = instance_attr(instance, ENUMERATE_INDEX_ATTR)?;
    Some((source, index))
}

fn set_enumerate_state(instance: i64, source: i64, index: i64) {
    let roots = crate::heap::root_values(&[instance, source, index]);
    instance_set_attrs_str(
        instance,
        &[
            (ENUMERATE_SOURCE_ATTR, source),
            (ENUMERATE_INDEX_ATTR, index),
        ],
    );
    crate::heap::release_roots(roots);
}

/// `PyNumber_Index`-style conversion of the `start` argument.
fn enumerate_start_value(v: i64) -> Option<i64> {
    if let Some(i) = as_integer(v) {
        return Some(crate::ops::int_result(i));
    }
    if as_bigint(v).is_some() {
        return Some(v);
    }
    match crate::container::index_or_none(v) {
        Some(i) => Some(crate::ops::int_result(i)),
        None => {
            if crate::exc::pending() {
                return None;
            }
            crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!(
                    "'{}' object cannot be interpreted as an integer",
                    type_name_of(v)
                ),
            );
            None
        }
    }
}

/// `property.__new__(cls)`: an instance of `cls` representing a blank
/// property descriptor. The constructor body (`__init__`) fills the payload
/// when the class call runs; a direct `__new__` call leaves it blank, exactly
/// like CPython's `property.__new__(pro)`.
extern "C" fn property_new_entry(argv: *const i64) -> i64 {
    let cls = unsafe { *argv };
    let native = native_class("property");
    let Some(class) = class_operand(cls) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "property.__new__() argument 1 must be a type, not '{}'",
                type_name_of(cls)
            ),
        );
    };
    if class != native && !class_mro_iter(class, |ancestor| ancestor == native) {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "property.__new__({}): {} is not a subtype of property",
                class_display_name(class).unwrap_or("type"),
                class_display_name(class).unwrap_or("type")
            ),
        );
    }
    let payload = property_new(NONE, NONE, NONE);
    let roots = crate::heap::root_values(std::slice::from_ref(&payload));
    let instance = instance_new(class);
    set_property_payload(instance, payload);
    crate::heap::release_roots(roots);
    instance
}

/// `property.__init__(self, fget=None, fset=None, fdel=None, doc=None)` of a
/// `property` subclass instance: stores the descriptor payload (with
/// CPython's docstring rules) on the existing instance.
///
/// A `__slots__`-only subclass that does not declare `__doc__` cannot store
/// the docstring: an explicit one is silently dropped (CPython's `SetAttr`
/// fails and the non-`getter_doc` error is cleared), while a docstring copied
/// from the getter raises the `AttributeError` the tests rely on.
extern "C" fn property_init_entry(argv: *const i64) -> i64 {
    let slots = unsafe { std::slice::from_raw_parts(argv, 5) };
    let (this, fget, fset, fdel, doc) = (slots[0], slots[1], slots[2], slots[3], slots[4]);
    let class = instance_class_value(this).unwrap_or(NONE);
    let payload = if class_can_assign_doc(class) {
        property_new_with_doc(fget, fset, fdel, doc)
    } else {
        // Probe the getter's docstring the same way `property_init` does
        // before the failing attribute store.
        let probe = property_new_with_doc(fget, fset, fdel, NONE);
        if let Some(state) = as_descriptor(probe) {
            if state.has_getter_doc() {
                return crate::exc::raise_with_message(
                    crate::exc::ATTRIBUTE_ERROR,
                    &format!(
                        "'{}' object attribute '__doc__' is read-only",
                        class_display_name(class).unwrap_or("property")
                    ),
                );
            }
        }
        // Explicit docstrings are dropped; the effective doc stays `None`.
        property_descriptor_raw(fget, fset, fdel, NONE, false)
    };
    if crate::exc::pending() {
        return NONE;
    }
    let roots = crate::heap::root_values(&[payload, this]);
    set_property_payload(this, payload);
    crate::heap::release_roots(roots);
    NONE
}

/// `property.__set_name__(owner, name)` of a `property` subclass instance.
///
/// The class allocator probes the *subclass* namespace for a `__set_name__`
/// method (`_PyObject_LookupSpecial` on the type), so the native property
/// class declares the slot; the actual call is intercepted by the descriptor
/// dispatch ([`as_descriptor`] unwraps the payload) exactly like a plain
/// `property` value.
extern "C" fn property_set_name_entry(argv: *const i64) -> i64 {
    let slots = unsafe { std::slice::from_raw_parts(argv, 3) };
    let (this, owner, name) = (slots[0], slots[1], slots[2]);
    if as_str(name).is_none() {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "attribute name must be string",
        );
    }
    if let Some(state) = as_descriptor(this) {
        state.set_attr(this, "__name__".to_string(), name);
    }
    crate::modules::abc::materialize_abstract_methods(owner);
    NONE
}

/// `super.__init__(self, type, object=...)` of a `super` subclass instance:
/// validates the operands like the two-argument builtin and stores the proxy.
///
/// The `type` operand accepts the builtin spellings (`int`, `list`, ...) the
/// same way `builtins::super_two_arg` does, and the `object`
/// operand accepts any value whose type is a subtype of `type` (CPython's
/// `supercheck` uses `Py_TYPE(object)`, so `super.__init__(sp, int, 0)` is
/// valid even though the payload is a scalar, not a class instance).
extern "C" fn super_init_entry(argv: *const i64) -> i64 {
    let slots = unsafe { std::slice::from_raw_parts(argv, 3) };
    let (this, cls, object) = (slots[0], slots[1], slots[2]);
    let Some(class) = class_operand(normalize_class_base(cls)) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "super() argument 1 must be a type, not '{}'",
                type_name(cls)
            ),
        );
    };
    let proxy = if object == NONE {
        super_new(class, NONE)
    } else {
        // A class operand starts the search at itself; a builtin type spelling
        // denotes the same class; every other value reports `Py_TYPE(object)`.
        let start = match instance_class_value(object) {
            Some(start) => start,
            None if as_class(object).is_some() => object,
            None => {
                // A builtin type spelling names its cached native class; the
                // `type()` value of a scalar is the spelling function, which
                // maps to the same class.
                builtin_type_class(object)
                    .or_else(|| builtin_type_class(type_class(object)))
                    .unwrap_or_else(|| type_class(object))
            }
        };
        if as_class(start).is_none() || !class_mro_iter(start, |ancestor| ancestor == class) {
            return crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                "super(type, obj): obj must be an instance or subtype of type",
            );
        }
        super_new(class, object)
    };
    let roots = crate::heap::root_values(&[this, proxy]);
    instance_setattr_str(this, SUPER_PAYLOAD_ATTR, proxy);
    crate::heap::release_roots(roots);
    NONE
}

/// Allocates the lazy builtin `enumerate` iterator for `(iterable, start)`.
pub(crate) fn enumerate_new(iterable: i64, start: i64) -> i64 {
    let class = native_class("enumerate");
    let arguments = [class, iterable, start];
    enumerate_new_entry(arguments.as_ptr())
}

/// `enumerate.__new__(cls, iterable, start=0)`: allocates a subclass instance
/// carrying the secondary iterator and the next index.
extern "C" fn enumerate_new_entry(argv: *const i64) -> i64 {
    let slots = unsafe { std::slice::from_raw_parts(argv, 3) };
    let (cls, iterable, start) = (slots[0], slots[1], slots[2]);
    let Some(class) = class_operand(cls) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "enumerate.__new__() argument 1 must be a type, not '{}'",
                type_name_of(cls)
            ),
        );
    };
    let source = crate::iter::iter_new(iterable);
    if crate::exc::pending() {
        return NONE;
    }
    let source_root = crate::heap::root_values(std::slice::from_ref(&source));
    let Some(index) = enumerate_start_value(start) else {
        crate::heap::release_roots(source_root);
        return NONE;
    };
    let roots = crate::heap::root_values(&[source, index]);
    let instance = instance_new(class);
    set_enumerate_state(instance, source, index);
    crate::heap::release_roots(roots);
    crate::heap::release_roots(source_root);
    instance
}

/// `enumerate.__init__(self, iterable, start=0)` for subclass construction.
extern "C" fn enumerate_init_entry(argv: *const i64) -> i64 {
    let slots = unsafe { std::slice::from_raw_parts(argv, 3) };
    let (this, iterable, start) = (slots[0], slots[1], slots[2]);
    let source = crate::iter::iter_new(iterable);
    if crate::exc::pending() {
        return NONE;
    }
    let source_root = crate::heap::root_values(std::slice::from_ref(&source));
    let Some(index) = enumerate_start_value(start) else {
        crate::heap::release_roots(source_root);
        return NONE;
    };
    set_enumerate_state(this, source, index);
    crate::heap::release_roots(source_root);
    NONE
}

/// `enumerate.__iter__`: the object is its own iterator.
extern "C" fn enumerate_iter_entry(argv: *const i64) -> i64 {
    unsafe { *argv }
}

/// `enumerate.__next__`: `(index, next(source))`, then advance the index.
extern "C" fn enumerate_next_entry(argv: *const i64) -> i64 {
    let this = unsafe { *argv };
    let Some((source, index)) = enumerate_state(this) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "'enumerate' object is not initialized",
        );
    };
    let roots = crate::heap::root_values(&[this, source, index]);
    let mut item = NONE;
    let produced = crate::iter::iter_next(source, &mut item);
    if crate::exc::pending() {
        crate::heap::release_roots(roots);
        return NONE;
    }
    if produced == 0 {
        crate::heap::release_roots(roots);
        return crate::exc::raise_stop_iteration(NONE);
    }
    let item_root = crate::heap::root_values(&[item]);
    let pair = tuple_new(vec![index, item]);
    crate::heap::push_scoped_root(pair);
    crate::heap::release_roots(item_root);
    let next = crate::ops::binop(crate::ops::OP_ADD, index, crate::ops::int_result(1));
    if crate::exc::pending() {
        crate::heap::release_roots(roots);
        return NONE;
    }
    set_enumerate_state(this, source, next);
    crate::heap::release_roots(roots);
    pair
}

/// `enumerate.__length_hint__`: the remaining count of the secondary iterator
/// (CPython's enumerate has no slot, but the count is well-defined and lets
/// `operator.length_hint` avoid over-allocating).
extern "C" fn enumerate_length_hint_entry(argv: *const i64) -> i64 {
    let this = unsafe { *argv };
    let Some((source, _)) = enumerate_state(this) else {
        return crate::ops::int_result(0);
    };
    match crate::iter::length_hint(source) {
        Some(hint) => match i64::try_from(hint) {
            Ok(hint) => crate::ops::int_result(hint),
            Err(_) => bigint_new(BigInt::from(hint)),
        },
        None => crate::ops::int_result(0),
    }
}

/// `enumerate.__reduce__`: `(type(self), (secondary_iterator, next_index))`.
extern "C" fn enumerate_reduce_entry(argv: *const i64) -> i64 {
    let this = unsafe { *argv };
    let Some(class) = instance_class_value(this) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "'enumerate' object is not initialized",
        );
    };
    let Some((source, index)) = enumerate_state(this) else {
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            "'enumerate' object is not initialized",
        );
    };
    let roots = crate::heap::root_values(&[this, source, index]);
    let state = tuple_new(vec![source, index]);
    crate::heap::push_scoped_root(state);
    let result = tuple_new(vec![class, state]);
    crate::heap::release_roots(roots);
    result
}

/// Native `property` class: the base for `class P(property)`.
fn property_native_class() -> i64 {
    let new = native_signature_method("property.__new__", property_new_entry, vec![param("cls")]);
    let init = native_signature_method(
        "property.__init__",
        property_init_entry,
        vec![
            param("self"),
            default_param("fget", NONE),
            default_param("fset", NONE),
            default_param("fdel", NONE),
            default_param("doc", NONE),
        ],
    );
    let set_name = native_signature_method(
        "property.__set_name__",
        property_set_name_entry,
        vec![param("self"), param("owner"), param("name")],
    );
    let methods = vec![
        ("__new__".to_string(), new, MethodKind::Staticmethod),
        ("__init__".to_string(), init, MethodKind::Normal),
        ("__set_name__".to_string(), set_name, MethodKind::Normal),
    ];
    let root = crate::heap::root_values(&[new, init, set_name]);
    let class = class_new_multi(
        "property".to_string(),
        vec![object_class()],
        NONE,
        methods,
        vec![(PROPERTY_CLASS_MARKER.to_string(), TRUE)],
    );
    crate::heap::release_roots(root);
    class
}

/// Native `enumerate` class: the base for `class MyEnum(enumerate)`.
fn enumerate_native_class() -> i64 {
    let new = native_signature_method(
        "enumerate.__new__",
        enumerate_new_entry,
        vec![
            param("cls"),
            param("iterable"),
            default_param("start", crate::ops::int_result(0)),
        ],
    );
    let init = native_signature_method(
        "enumerate.__init__",
        enumerate_init_entry,
        vec![
            param("self"),
            param("iterable"),
            default_param("start", crate::ops::int_result(0)),
        ],
    );
    let iter = native_signature_method(
        "enumerate.__iter__",
        enumerate_iter_entry,
        vec![param("self")],
    );
    let next = native_signature_method(
        "enumerate.__next__",
        enumerate_next_entry,
        vec![param("self")],
    );
    let length_hint = native_signature_method(
        "enumerate.__length_hint__",
        enumerate_length_hint_entry,
        vec![param("self")],
    );
    let reduce = native_signature_method(
        "enumerate.__reduce__",
        enumerate_reduce_entry,
        vec![param("self")],
    );
    let values = [new, init, iter, next, length_hint, reduce];
    let methods = vec![
        ("__new__".to_string(), new, MethodKind::Staticmethod),
        ("__init__".to_string(), init, MethodKind::Normal),
        ("__iter__".to_string(), iter, MethodKind::Normal),
        ("__next__".to_string(), next, MethodKind::Normal),
        (
            "__length_hint__".to_string(),
            length_hint,
            MethodKind::Normal,
        ),
        ("__reduce__".to_string(), reduce, MethodKind::Normal),
    ];
    let root = crate::heap::root_values(&values);
    let class = class_new_multi(
        "enumerate".to_string(),
        vec![object_class()],
        NONE,
        methods,
        Vec::new(),
    );
    crate::heap::release_roots(root);
    class
}

/// Native `super` class: the base for `class mysuper(super)`.
fn super_native_class() -> i64 {
    let init = native_signature_method(
        "super.__init__",
        super_init_entry,
        vec![param("self"), param("type"), default_param("object", NONE)],
    );
    let methods = vec![("__init__".to_string(), init, MethodKind::Normal)];
    let root = crate::heap::root_values(&[init]);
    let class = class_new_multi(
        "super".to_string(),
        vec![object_class()],
        NONE,
        methods,
        vec![(SUPER_CLASS_MARKER.to_string(), TRUE)],
    );
    crate::heap::release_roots(root);
    class
}

/// Field names CPython's code objects expose, in `dir()` order.
///
/// `unittest.mock`'s `AsyncMockMixin` derives its fake `__code__` from
/// `dir(CodeType)` and then assigns these fields, so the class namespace has
/// to list them: a `spec_set` mock rejects every name it cannot find.
const CODE_ATTRIBUTES: &[&str] = &[
    "co_argcount",
    "co_cellvars",
    "co_code",
    "co_consts",
    "co_exceptiontable",
    "co_filename",
    "co_firstlineno",
    "co_flags",
    "co_freevars",
    "co_kwonlyargcount",
    "co_lines",
    "co_linetable",
    "co_name",
    "co_names",
    "co_nlocals",
    "co_positions",
    "co_posonlyargcount",
    "co_qualname",
    "co_stacksize",
    "co_varnames",
];

/// Native `code` class (`types.CodeType`).
///
/// Code objects are their own runtime kind, so the class is a type record: it
/// carries the field names for `dir()`/`spec_set` and the `__init__` slot whose
/// signature `inspect.signature(partial(CodeType.__init__, None))` reports.
fn code_native_class() -> i64 {
    let init = crate::core::builtins::code_init_function();
    let root = crate::heap::root_values(std::slice::from_ref(&init));
    let methods = vec![("__init__".to_string(), init, MethodKind::Normal)];
    let attrs = CODE_ATTRIBUTES
        .iter()
        .map(|name| ((*name).to_string(), NONE))
        .collect();
    let class = class_new_full("code".to_string(), NONE, methods, attrs);
    crate::heap::release_roots(root);
    class
}

/// `object.__lt__`/`__le__`/`__gt__`/`__ge__`: CPython's `object_richcompare`
/// leaves every ordering operator to the reflected operand by returning
/// `NotImplemented`. The runtime's rich-comparison dispatch models that default
/// itself (an `object`-owned slot counts as absent), but the slot wrappers
/// still have to exist and be callable: `object.__lt__`, `obj.__lt__` and a
/// subclass's inherited lookup (`test_class`'s predefined-attribute check).
extern "C" fn object_ordering_not_implemented_entry(_argv: *const i64) -> i64 {
    NOT_IMPLEMENTED
}

/// Native `object` class with the universal dunder surface CPython's
/// `object` provides. The functions are cached on the class, so identity
/// comparisons such as `object.__str__ is getattr(object, "__str__")` hold.
fn object_native_class() -> i64 {
    let methods = vec![
        (
            // `object.__new__(cls)`: an uninitialized instance of `cls`, with
            // CPython's excess-argument rules. It is a wrapper (not a native
            // module function) so `object.__new__` answers the class protocol
            // through `function_attribute` just like the other object slots.
            "__new__".to_string(),
            function_new_with_flags(
                crate::core::methods::object_new_entry as *const () as usize,
                1,
                "object.__new__".to_string(),
                FUNCTION_FLAG_VARARGS,
            ),
            MethodKind::Staticmethod,
        ),
        (
            // `object.__init__`: the varargs wrapper applies CPython's
            // excess-argument rule (`type->tp_new`/`type->tp_init`) instead of
            // the central spec's fixed arity.
            "__init__".to_string(),
            function_new_with_flags(
                crate::core::methods::object_init_entry as *const () as usize,
                1,
                "object.__init__".to_string(),
                FUNCTION_FLAG_VARARGS,
            ),
            MethodKind::Normal,
        ),
        (
            // `object.__init_subclass__`: the default hook every class
            // inherits. It is an implicit classmethod that accepts the new
            // subclass and no keyword arguments, and returns `None`; a base
            // class overrides it to observe (or reject) subclassing.
            "__init_subclass__".to_string(),
            native_function_new("builtins", "__object_init__", usize::MAX),
            MethodKind::Classmethod,
        ),
        (
            "__str__".to_string(),
            native_function_new("builtins", "__object_str__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__repr__".to_string(),
            native_function_new("builtins", "__object_repr__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__format__".to_string(),
            native_function_new("builtins", "__object_format__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__eq__".to_string(),
            native_function_new("builtins", "__object_eq__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__ne__".to_string(),
            native_function_new("builtins", "__object_ne__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__lt__".to_string(),
            function_new(
                object_ordering_not_implemented_entry as *const () as usize,
                2,
                "__lt__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            "__le__".to_string(),
            function_new(
                object_ordering_not_implemented_entry as *const () as usize,
                2,
                "__le__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            "__gt__".to_string(),
            function_new(
                object_ordering_not_implemented_entry as *const () as usize,
                2,
                "__gt__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            "__ge__".to_string(),
            function_new(
                object_ordering_not_implemented_entry as *const () as usize,
                2,
                "__ge__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            "__hash__".to_string(),
            native_function_new("builtins", "__object_hash__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__dir__".to_string(),
            native_function_new("builtins", "__object_dir__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__sizeof__".to_string(),
            native_function_new("builtins", "__object_sizeof__", usize::MAX),
            MethodKind::Normal,
        ),
        (
            "__reduce_ex__".to_string(),
            function_new_with_flags(
                crate::core::methods::object_reduce_ex_entry as *const () as usize,
                1,
                "__reduce_ex__".to_string(),
                FUNCTION_FLAG_VARARGS,
            ),
            MethodKind::Normal,
        ),
        (
            "__reduce__".to_string(),
            function_new(
                crate::core::methods::object_reduce_entry as *const () as usize,
                1,
                "__reduce__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            "__getstate__".to_string(),
            function_new(
                crate::core::methods::object_getstate_entry as *const () as usize,
                1,
                "__getstate__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            // The default structural subclass hook every ABC consults; it
            // reports `NotImplemented` so the registry check continues.
            "__subclasshook__".to_string(),
            function_new(
                crate::core::methods::object_subclasshook_entry as *const () as usize,
                2,
                "__subclasshook__".to_string(),
            ),
            MethodKind::Classmethod,
        ),
        // The attribute protocol. These slots run the default lookup,
        // assignment and deletion, so a class that overrides
        // `__getattribute__`/`__setattr__`/`__delattr__` can still reach the
        // base implementation through `object.__getattribute__(self, ...)`
        // (CPython's own idiom).
        (
            "__getattribute__".to_string(),
            function_new(
                crate::core::methods::object_getattribute_entry as *const () as usize,
                2,
                "__getattribute__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            "__setattr__".to_string(),
            function_new(
                crate::core::methods::object_setattr_entry as *const () as usize,
                3,
                "__setattr__".to_string(),
            ),
            MethodKind::Normal,
        ),
        (
            "__delattr__".to_string(),
            function_new(
                crate::core::methods::object_delattr_entry as *const () as usize,
                2,
                "__delattr__".to_string(),
            ),
            MethodKind::Normal,
        ),
    ];
    class_new_multi("object".to_string(), Vec::new(), NONE, methods, Vec::new())
}

/// Native `type` class carrying Hydro's implementation of the class-level
/// type operations.
///
/// Every entry dispatches through the `type` builtin value's method table, so
/// the arity and operand checks live in one place. The binding kinds match
/// CPython: `__new__` is a static method, `__prepare__` is a classmethod, and
/// `mro`/`__call__`/`__subclasscheck__`/`__instancecheck__` are unbound in a
/// class namespace but bind the class when reached through a metaclass.
fn type_native_class() -> i64 {
    let type_builtin = builtin_function_new(hydro_ir::Builtin::Type);
    let method = |name: &str| bound_method_new(type_builtin, name.to_string());
    let methods = vec![
        (
            "__new__".to_string(),
            method("__new__"),
            MethodKind::Staticmethod,
        ),
        // `type.__init__`: the no-op tail of a metaclass `__init__` chain.
        // It must exist on the native `type` class, otherwise
        // `super(Meta, cls).__init__(...)` falls through to
        // `object.__init__`, which rejects the three class arguments.
        (
            "__init__".to_string(),
            method("__init__"),
            MethodKind::Normal,
        ),
        (
            "__call__".to_string(),
            method("__call__"),
            MethodKind::Normal,
        ),
        (
            "__subclasscheck__".to_string(),
            method("__subclasscheck__"),
            MethodKind::Normal,
        ),
        (
            "__instancecheck__".to_string(),
            method("__instancecheck__"),
            MethodKind::Normal,
        ),
        ("mro".to_string(), method("mro"), MethodKind::Normal),
        (
            "__repr__".to_string(),
            method("__repr__"),
            MethodKind::Normal,
        ),
        (
            "__hash__".to_string(),
            method("__hash__"),
            MethodKind::Normal,
        ),
        (
            "__getattribute__".to_string(),
            method("__getattribute__"),
            MethodKind::Normal,
        ),
        (
            "__prepare__".to_string(),
            method("__prepare__"),
            MethodKind::Classmethod,
        ),
    ];
    // The bound methods are heap values referenced only by this vector until
    // the class is allocated; root them (each traces its `type` receiver) so
    // an allocation inside class creation cannot collect them.
    let mut roots_source: Vec<i64> = Vec::with_capacity(methods.len() + 1);
    roots_source.push(type_builtin);
    roots_source.extend(methods.iter().map(|(_, function, _)| *function));
    let roots = crate::heap::root_values(&roots_source);
    let class = class_new_full("type".to_string(), NONE, methods, Vec::new());
    crate::heap::release_roots(roots);
    class
}

/// Cached native `type` class, creating it on first use.
pub(crate) fn native_type_class() -> i64 {
    native_class("type")
}

/// `type.__annotations__`: the `type` builtin's own annotation mapping,
/// created (and cached) on first access so repeated reads share one object.
pub(crate) fn type_annotations() -> i64 {
    if let Some(annotations) = type_metadata(TYPE_ANNOTATIONS_SLOT) {
        return annotations;
    }
    let annotations = dict_new(Vec::new());
    set_type_metadata(TYPE_ANNOTATIONS_SLOT, annotations);
    annotations
}

/// Replaces `type.__annotations__`.
pub(crate) fn set_type_annotations(annotations: i64) {
    set_type_metadata(TYPE_ANNOTATIONS_SLOT, annotations);
}

/// The singleton `type.__dict__["__annotations__"]` getset descriptor.
pub(crate) fn annotations_descriptor() -> i64 {
    if let Some(descriptor) = type_metadata(TYPE_ANNOTATIONS_DESCRIPTOR_SLOT) {
        return descriptor;
    }
    let descriptor = annotations_descriptor_new();
    set_type_metadata(TYPE_ANNOTATIONS_DESCRIPTOR_SLOT, descriptor);
    descriptor
}

/// Annotations declared in `class`'s own namespace, as reported by
/// `type.__dict__["__annotations__"].__get__(class)`.
///
/// Like CPython 3.10+, the empty mapping for a class without annotations is
/// created lazily on first access and stored on the class, so repeated reads
/// return the same dictionary. Returns `None` when `class` is not a class.
pub(crate) fn class_annotations(class: i64) -> Option<i64> {
    as_class(class)?;
    match class_own_lookup(class, "__annotations__") {
        Some(ClassEntry::Attr(value)) => return Some(value),
        // A method-style entry is not an annotation mapping; never shadow it.
        Some(ClassEntry::Method(_, _)) => return None,
        None => {}
    }
    // PEP 649: a class body with annotations publishes an `__annotate__`
    // callable instead of the mapping itself. Evaluate it on first access and
    // cache the resulting dictionary just like CPython's getset.
    if let Some(annotations) = crate::modules::annotationlib::evaluate_class_annotate(class) {
        let roots = crate::heap::root_values(&[annotations]);
        class_set_attr(class, "__annotations__".to_string(), annotations);
        crate::heap::release_roots(roots);
        return Some(annotations);
    }
    let annotations = dict_new(Vec::new());
    let roots = crate::heap::root_values(&[annotations]);
    class_set_attr(class, "__annotations__".to_string(), annotations);
    crate::heap::release_roots(roots);
    Some(annotations)
}

/// `type.__dict__`: the mapping holding the metaclass operations and the
/// `__annotations__` descriptor.
///
/// The mapping is built once per run, so `type.__dict__ is type.__dict__`
/// holds like CPython's read-only mapping proxy.
pub(crate) fn type_namespace(type_value: i64) -> i64 {
    if let Some(namespace) = type_metadata(TYPE_NAMESPACE_SLOT) {
        return namespace;
    }
    // The mapping is rooted for the whole build, so a collection triggered by
    // one entry's allocation cannot drop an entry stored earlier.
    let namespace = dict_new(Vec::new());
    let namespace_roots = crate::heap::root_values(&[namespace]);
    for name in [
        "__new__",
        "__call__",
        "__subclasscheck__",
        "__instancecheck__",
        "__hash__",
        "__repr__",
        "__prepare__",
        "__getattribute__",
        "mro",
        "__annotations__",
        "__name__",
        "__mro__",
    ] {
        let key = str_alloc(name.to_string());
        let key_roots = crate::heap::root_values(&[key]);
        let value = match name {
            "__annotations__" => annotations_descriptor(),
            "__name__" => str_alloc("type".to_string()),
            "__mro__" => tuple_new(vec![native_type_class(), object_class()]),
            _ => bound_method_new(type_value, name.to_string()),
        };
        let pair_roots = crate::heap::root_values(&[key, value]);
        crate::container::dict_set(namespace, key, value);
        crate::heap::release_roots(pair_roots);
        crate::heap::release_roots(key_roots);
    }
    set_type_metadata(TYPE_NAMESPACE_SLOT, namespace);
    crate::heap::release_roots(namespace_roots);
    namespace
}

/// The cached class a compiled `re.Pattern` reports from `type()`, i.e. the
/// value `re.Pattern` must resolve to.
pub(crate) fn pattern_class() -> i64 {
    native_class("Pattern")
}

/// The cached class a `re.Match` reports from `type()`, i.e. the value
/// `re.Match` must resolve to.
pub(crate) fn match_class() -> i64 {
    native_class("Match")
}

/// The cached class a socket object reports from `type()`, i.e. the value
/// `socket.SocketType`/`_socket.SocketType` must resolve to.
pub(crate) fn socket_class() -> i64 {
    native_class("socket")
}

/// Cached native `object` class: the root of Hydro's value hierarchy.
///
/// `isinstance(x, object_class())` is true for every Hydro value, and every
/// class (including every built-in exception class) is a subclass of it.
pub(crate) fn object_class() -> i64 {
    native_class("object")
}

/// Whether `v` is the cached native `object` class.
///
/// Unlike [`object_class`] this never creates the class, so a side-effect-free
/// check is available on hot paths.
pub(crate) fn is_object_class(v: i64) -> bool {
    let cached = OBJECT_SLOTS.with(|slots| slots.get());
    if cached.class != 0
        && cached.generation == crate::heap::generation()
        && cached.epoch == CLASS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
    {
        return cached.class == v;
    }
    cached_class_name_is("object", v)
}

/// Whether `v` is the cached native `type` class, i.e. the metaclass of every
/// class value.
pub(crate) fn is_type_class(v: i64) -> bool {
    cached_class_name_is("type", v)
}

/// Whether `class` is one of the cached native classes created by `type()` for
/// primitives (or the cached `object`/`type` classes).
pub(crate) fn is_cached_type_class(class: i64) -> bool {
    if crate::heap::is_shared() {
        lock_shared_type_classes()
            .values()
            .any(|cached| cached.class == class)
    } else {
        TYPE_CLASS_CACHE.with(|cache| cache.borrow().values().any(|cached| cached.class == class))
    }
}

/// Whether `v` is the cached `functools.partial` class, i.e. what `type()`
/// reports for a partial value.
pub(crate) fn is_partial_class(v: i64) -> bool {
    cached_class_name_is("partial", v)
}

/// Whether `class` is the `_multiprocessing.SemLock` class.
pub(crate) fn is_semlock_class(class: i64) -> bool {
    if class_display_name(class) != Some("SemLock") {
        return false;
    }
    class == crate::modules::multiprocessing::semlock::semlock_class()
}

/// Cached native `frozenset` class.
pub(crate) fn frozenset_class() -> i64 {
    native_class("frozenset")
}

/// Whether the cache entry for `name` is `value`.
fn cached_class_name_is(name: &str, value: i64) -> bool {
    cached_type_class_entry(name).is_some_and(|cached| cached.class == value)
}

/// The cached `functools.partial` class.
///
/// A partial's state (the wrapped callable and its bound arguments) lives in
/// the function value, so the class only carries type identity: `type(p)`,
/// `isinstance(p, functools.partial)` and union membership
/// (`Callable | functools.partial`) name it.
pub(crate) fn partial_class() -> i64 {
    native_class("partial")
}

/// `type(value)`: the class object for instances, otherwise a cached native
/// class named after the value's runtime type. `type` itself maps to a cached
/// class object named `type`.
///
/// CPython's `type(x)` is always a real class: `type([])` is the `list` class,
/// not the builtin function that source code names. The runtime has both
/// spellings, so this returns the cached native class; `is` and `==` coalesce
/// the two spellings by type name ([`builtin_type_token`]), keeping
/// `type([]) is list` and dict dispatch tables keyed by the source spelling
/// working.
pub(crate) fn type_reference(v: i64) -> i64 {
    // Instances (including scalar/container subclass instances and frozen
    // sets) already report their real class; a user class named after a
    // builtin must not resolve to the native type.
    let named = (as_instance(v).is_none()
        && as_class(v).is_none()
        && as_exc_instance(v).is_none()
        && as_file(v).is_none())
    .then(|| hydro_ir::Builtin::from_name(&type_name_of(v)))
    .flatten();
    if let Some(builtin) = named {
        if is_builtin_type(&builtin) && !matches!(builtin, hydro_ir::Builtin::Type) {
            return native_class(builtin.name());
        }
    }
    type_class(v)
}

/// The builtin type a native scalar value reports from `type()`.
///
/// Hydro's scalar spellings (`int`, `float`, `str`, `bytes`, `bool`) are
/// cached builtin function values. `__class__` of a scalar must name the very
/// same value `type(x)` returns, so [`type_class`] resolves every native
/// scalar through this helper and the constructor cache. Instances (including
/// subclasses of a scalar and the native `complex` value) are not scalars
/// here: their `type()` is their real class.
fn native_scalar_builtin(v: i64) -> Option<hydro_ir::Builtin> {
    if is_int(v) || is_bigint(v) {
        return Some(hydro_ir::Builtin::Int);
    }
    if is_special(v) {
        return matches!(v, TRUE | FALSE).then_some(hydro_ir::Builtin::Bool);
    }
    if !is_heap(v) || as_instance(v).is_some() {
        return None;
    }
    if as_float(v).is_some() {
        return Some(hydro_ir::Builtin::Float);
    }
    if as_str(v).is_some() {
        return Some(hydro_ir::Builtin::Str);
    }
    // `as_bytes` also accepts `bytearray`; only an exact `bytes` payload is a
    // scalar here.
    if as_bytearray(v).is_none() && as_bytes(v).is_some() {
        return Some(hydro_ir::Builtin::Bytes);
    }
    None
}

pub(crate) fn type_class(v: i64) -> i64 {
    if as_semlock(v).is_some() {
        return crate::modules::multiprocessing::semlock::semlock_class();
    }
    if let Some(instance) = as_instance(v) {
        return instance.class;
    }
    // A user-defined exception instance keeps the Python class it was created
    // from, so `type(MyError('x')) is MyError` holds.
    if let Some(exception) = as_exc_instance(v) {
        return exception.class;
    }
    // A built-in exception's type is the same cached class object the name
    // `ValueError` resolves to, so `type(e) is ValueError` holds.
    if let Some(tag) = exception_data(v).map(|data| data.tag) {
        return crate::exc::exception_class(tag);
    }
    if as_class(v).is_some() {
        // A class is an instance of its metaclass (the cached `type` class
        // when no explicit metaclass was given).
        let metaclass = class_metaclass(v);
        if metaclass != NONE {
            return metaclass;
        }
        return native_class("type");
    }
    // File objects report the real `io` class the stream currently has, so
    // `type(f) is io.BufferedReader` and `isinstance(f, ...)` agree.
    if let Some(file) = as_file(v) {
        return crate::modules::io_file_class(file.class());
    }
    // The standard streams are text streams over descriptor 0/1/2: report the
    // same cached class object as `io.TextIOWrapper` so `type(sys.stdin)` is
    // that class and `isinstance(sys.stdin, io.TextIOBase)` holds.
    if as_std_stream(v).is_some() {
        return crate::modules::io_file_class(FileClass::TextIOWrapper);
    }
    // A `functools.partial` value is stored as a function value, but it is an
    // instance of `functools.partial`, not of `function`.
    if let Some(function) = as_function(v) {
        match &function.body {
            FunctionBody::Partial { .. } => return partial_class(),
            // A bound method is CPython's `method` object, not a function:
            // `type(obj.method) is types.MethodType`. `copy.deepcopy` keys its
            // method handler on that class, so the identity must hold.
            FunctionBody::BoundMethod { .. } => {
                return crate::modules::types::method_type_class();
            }
            _ => {}
        }
    }
    // Native scalars present the same cached builtin value as their source
    // spelling, so `(1).__class__ is int`, `type(1) is int` and
    // `int is int` all hold. User subclasses of a scalar were handled by the
    // instance branch above.
    if let Some(builtin) = native_scalar_builtin(v) {
        return builtin_function_new(builtin);
    }
    let name = type_name_of(v);
    // Opaque runtime kinds report `object`; use the cached root class rather
    // than creating a second class with the same name.
    if name == "object" {
        object_class()
    } else if name == "module" {
        // `types.ModuleType` is the same class object as `type(sys)`, as in
        // CPython, so `isinstance(sys, types.ModuleType)` and identity checks
        // in `test.support.check__all__` hold.
        crate::modules::types::module_type_class()
    } else {
        native_class(&name)
    }
}

/// Python-style type name that resolves class objects and instances to their
/// Python-visible class name. Used in user-facing error messages; most callers
/// only need the static [`type_name`].
pub(crate) fn type_name_of(v: i64) -> String {
    if let Some(state) = as_ext_object(v) {
        return state.type_name.clone();
    }
    if let Some(name) = instance_class_name(v) {
        return name.to_string();
    }
    if let Some(exception) = as_exc_instance(v) {
        if let Some(name) = class_display_name(exception.class) {
            return name.to_string();
        }
    }
    if as_instance(v).is_some() {
        return "instance".to_string();
    }
    // Function values are never classes, even when their body names a builtin
    // type; their runtime type is `function` (or `partial`), which
    // `class_display_name` must not rewrite.
    if let Some(function) = as_function(v) {
        return match &function.body {
            FunctionBody::Partial { .. } => "partial".to_string(),
            _ => "function".to_string(),
        };
    }
    if let Some(name) = class_display_name(v) {
        return name.to_string();
    }
    if let Some(file) = as_file(v) {
        if let Some(name) = class_display_name(crate::modules::io_file_class(file.class())) {
            return name.to_string();
        }
    }
    type_name(v).to_string()
}

/// Fast, non-raising truthiness used for internal dispatch decisions.
///
/// Instances are classified from their payload without consulting `__bool__`
/// or `__len__`; callers that need Python's protocol (and the pending
/// exception it can raise) must use [`truthy_value`].
pub(crate) fn truthy(v: i64) -> bool {
    if is_int(v) {
        return (v >> 3) != 0;
    }
    if is_special(v) {
        // `True`, Python's `NotImplemented` singleton and `Ellipsis` are
        // truthy; `None` and `False` are falsy.
        return v == TRUE || v == NOT_IMPLEMENTED || v == ELLIPSIS;
    }
    if is_heap(v) {
        // A class instance answers truthiness through user code (`__bool__`,
        // then `__len__`), so resolve it before the immutable borrow of the
        // heap object below is taken.
        if let Some(class) = as_instance(v).map(|state| state.class) {
            return instance_truthy(v, class);
        }
        // A user exception subclass carries an instance-like payload but is
        // not a `KIND_INSTANCE`; its class may define `__bool__`/`__len__`
        // (`class FalsyEG(ExceptionGroup)`), so resolve it before the borrow
        // below for the same re-entrancy reason.
        if let Some(state) = as_exc_instance(v) {
            return instance_truthy(v, state.class);
        }
        // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
        return match unsafe { as_obj(v) }.map(|o| o.data_ref()) {
            Some(ObjDataRef::Str(s)) => !s.is_empty(),
            // Complex numbers are truthy, including `0+0j`.
            Some(ObjDataRef::Complex(_)) => true,
            // Internal accumulator: truthy exactly when its text is.
            Some(ObjDataRef::StrBuilder(state)) => match state {
                StrBuilderState::Building(text) => !text.is_empty(),
                StrBuilderState::Materialized(value) => truthy(*value),
            },
            Some(ObjDataRef::Float(f)) => f != 0.0,
            Some(ObjDataRef::BigInt(n)) => n.sign() != Sign::NoSign,
            Some(ObjDataRef::Exception(_)) => true,
            Some(ObjDataRef::List(items)) => !items.is_empty(),
            Some(ObjDataRef::Dict(pairs)) => !pairs.is_empty(),
            Some(ObjDataRef::Iter(_)) => true,
            Some(ObjDataRef::Tuple(items)) => !items.is_empty(),
            Some(ObjDataRef::Set(items)) => !items.is_empty(),
            Some(ObjDataRef::Bytes(bytes)) => !bytes.is_empty(),
            Some(ObjDataRef::Range { data }) => !data.bounds().is_empty(),
            Some(ObjDataRef::Function(_)) => true,
            // Templates and interpolations are always truthy objects.
            Some(ObjDataRef::Template(_)) | Some(ObjDataRef::Interpolation(_)) => true,
            Some(ObjDataRef::ByteArray(bytes)) => !bytes.is_empty(),
            // A view is truthy when it has visible elements, like a sequence.
            Some(ObjDataRef::MemoryView(state)) => !state.is_empty(),
            // Dict views have the truthiness of the dict they observe.
            Some(ObjDataRef::DictView(state)) => {
                dict_data(state.dict).is_some_and(|data| !data.is_empty())
            }
            // `super` proxies and descriptor values are always truthy.
            Some(ObjDataRef::Super(_)) | Some(ObjDataRef::Descriptor(_)) => true,
            // User exception subclass instances were resolved before the
            // borrow (their class slots may run arbitrary Python code).
            Some(ObjDataRef::ExcInstance(_)) => true,
            // Like CPython, a lock object is always truthy.
            Some(ObjDataRef::Lock(_)) => true,
            // Synchronisation objects are always truthy.
            Some(ObjDataRef::Thread(_))
            | Some(ObjDataRef::Event(_))
            | Some(ObjDataRef::Queue(_))
            | Some(ObjDataRef::Process(_))
            | Some(ObjDataRef::MpQueue(_))
            | Some(ObjDataRef::Pool(_))
            | Some(ObjDataRef::File(_))
            | Some(ObjDataRef::CsvReader(_))
            | Some(ObjDataRef::CsvWriter(_)) => true,
            // A generator object is always truthy.
            Some(ObjDataRef::Random(_)) => true,
            // Like CPython, a path is always truthy.
            Some(ObjDataRef::Path(_)) => true,
            // Parser objects and namespaces are always truthy.
            Some(ObjDataRef::ArgParser(_)) | Some(ObjDataRef::Namespace(_)) => true,
            // A defaultdict is truthy exactly when it has entries, like dict.
            Some(ObjDataRef::DefaultDict(state)) => !state.pairs.is_empty(),
            // Internal deque state holds only live items; empty is falsy.
            Some(ObjDataRef::Deque(state)) => state.live_len() != 0,
            // Internal lru_cache state is always truthy.
            Some(ObjDataRef::LruCache(_)) => true,
            // Internal memio stream state is empty exactly when its buffer is.
            Some(ObjDataRef::MemIo(state)) => !state.is_empty(),
            Some(ObjDataRef::Pattern(_)) | Some(ObjDataRef::Match(_)) => true,
            // A socket object is always truthy.
            Some(ObjDataRef::Socket(_)) => true,
            // Classes are always truthy (there is no `__bool__`); a native
            // `dict` subclass instance is truthy exactly when its mapping has
            // entries, like CPython.
            Some(ObjDataRef::Class(_)) => true,
            // Class instances were resolved before the borrow (their slots
            // may run arbitrary Python code); this arm is unreachable.
            Some(ObjDataRef::Instance(_)) => true,
            // Generator and coroutine objects are always truthy.
            Some(ObjDataRef::Fiber(_)) => true,
            // Function objects are always truthy.
            Some(ObjDataRef::ExtFunction(_)) => true,
            // Capsules and module values are always truthy, like CPython.
            Some(ObjDataRef::Capsule { .. }) | Some(ObjDataRef::Module(_)) => true,
            // Opaque extension handles defer to `__bool__`/`__len__` in the
            // extension; an unsupported type is truthy, like CPython.
            Some(ObjDataRef::ExtObject(state)) => match crate::capi::object_truthy(state.object) {
                Ok(value) => value,
                Err(message) => {
                    crate::modules::extension::raised_error(&message);
                    false
                }
            },
            // A standard stream is always truthy.
            Some(ObjDataRef::StdStream(_)) => true,
            // Cells are internal; they are always truthy.
            Some(ObjDataRef::Cell(_)) => true,
            // Frames, code objects and semaphores are always truthy.
            Some(ObjDataRef::Frame(_)) | Some(ObjDataRef::Code(_)) => true,
            Some(ObjDataRef::SemLock(_)) => true,
            None => true,
        };
    }
    // Reserved tags are treated defensively as falsy.
    false
}

/// Truthiness of a class instance.
///
/// Native payloads keep their established rules first: a scalar subclass
/// compares as the wrapped value, a set subclass by its element count, and a
/// native `dict` subclass by its mapping length. Every other instance follows
/// CPython's slot lookup: `type(obj).__bool__` decides when present, otherwise
/// `type(obj).__len__ > 0`, otherwise the instance is truthy.
fn instance_truthy(v: i64, class: i64) -> bool {
    if let Some(payload) = scalar_payload(v) {
        return truthy(payload);
    }
    if let Some(data) = container_payload(v).and_then(set_data) {
        return !data.is_empty();
    }
    if is_native_dict_subclass(class) && !dict_subclass_overrides_truthiness(class) {
        return dict_instance_truthy(v, class);
    }
    if let Some(entry) = class_lookup(class, "__bool__") {
        if let Some(result) = call_instance_slot(v, entry) {
            if crate::exc::pending() {
                return false;
            }
            if result == TRUE {
                return true;
            }
            if result == FALSE {
                return false;
            }
            // `__bool__` is one of the slots CPython insists on a real bool from.
            crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!(
                    "__bool__ should return bool, returned {}",
                    type_name(result)
                ),
            );
            return false;
        }
    }
    if let Some(entry) = class_lookup(class, "__len__") {
        if let Some(result) = call_instance_slot(v, entry) {
            if crate::exc::pending() {
                return false;
            }
            let Some(length) = as_integer(result) else {
                if let Some(big) = as_bigint(result) {
                    if big.sign() == Sign::NoSign {
                        return false;
                    }
                    if big.sign() == Sign::Minus {
                        crate::exc::raise_with_message(
                            crate::exc::VALUE_ERROR,
                            "__len__() should return >= 0",
                        );
                        return false;
                    }
                    return true;
                }
                crate::exc::raise_with_message(
                    crate::exc::TYPE_ERROR,
                    &format!(
                        "'__len__' should return an integer, not {}",
                        type_name(result)
                    ),
                );
                return false;
            };
            if length < 0 {
                crate::exc::raise_with_message(
                    crate::exc::VALUE_ERROR,
                    "__len__() should return >= 0",
                );
                return false;
            }
            return length > 0;
        }
    }
    // A builtin-container subclass with no user `__bool__`/`__len__` answers
    // through the base container's length (`class S(list); bool(S())` is
    // False). The list base has no materialised `__len__` method, so the
    // payload decides here.
    if let Some(items) = container_payload_of(v, KIND_LIST).and_then(as_list) {
        return !items.is_empty();
    }
    if let Some(items) = container_payload_of(v, KIND_TUPLE).and_then(as_tuple) {
        return !items.is_empty();
    }
    true
}

/// Whether a native `dict` subclass replaces the mapping truthiness with its
/// own `__bool__`/`__len__` slot.
///
/// The native `dict` methods keep the mapping rule; anything else is a user
/// override and runs through the generic instance slot path.
fn dict_subclass_overrides_truthiness(class: i64) -> bool {
    if class_lookup(class, "__bool__").is_some() {
        return true;
    }
    match class_lookup(class, "__len__") {
        Some(ClassEntry::Method(_, function)) => !is_native_dict_method(function),
        Some(_) => true,
        None => false,
    }
}

/// Runs a class-level `__bool__`/`__len__` entry with `instance` bound to the
/// receiver, rooting the instance across the user call.
///
/// Only ordinary methods and plain function attributes are callable slots
/// here; anything else keeps the "no slot" default rather than misbinding.
fn call_instance_slot(instance: i64, entry: ClassEntry) -> Option<i64> {
    let function = match entry {
        ClassEntry::Method(MethodKind::Normal, function) => function,
        // A non-callable attribute is still the slot's value in CPython, so
        // report it and let the caller's return-type check raise.
        ClassEntry::Attr(item) => item,
        // staticmethod/classmethod/property slots bind differently; keep the
        // slot "absent" instead of misbinding the receiver.
        _ => return None,
    };
    let roots = crate::heap::root_values(std::slice::from_ref(&instance));
    let result = call_instance_dunder(instance, function);
    crate::heap::release_roots(roots);
    Some(result)
}

/// Python truthiness for a value, consulting the instance protocol.
///
/// Returns [`TRUE`] or [`FALSE`]. A user `__bool__` must return a real bool;
/// a non-bool result, a raising `__bool__`/`__len__`, or a non-integer
/// `__len__` result leaves an exception pending and returns [`NONE`]. Callers
/// that dispatch on the result must poll the pending exception (in generated
/// code, `hydro_exc_pending`) instead of treating `NONE` as falsy.
pub(crate) fn truthy_value(v: i64) -> i64 {
    if is_heap(v) {
        // SAFETY: heap tag checked; object rooted (collector frees only
        // unreachable objects).
        if let Some(ObjDataRef::Instance(state)) = unsafe { as_obj(v) }.map(|obj| obj.data_ref()) {
            return instance_truthy_value(v, state.class);
        }
    }
    bool_value(truthy(v))
}

/// Calls the class-supplied protocol method `name` with `v` as receiver.
///
/// `None` when the class does not supply the method or the entry cannot be
/// called as an instance method.
fn instance_protocol_call(v: i64, class: i64, name: &str) -> Option<i64> {
    let entry = class_lookup(class, name)?;
    call_instance_slot(v, entry)
}

/// Protocol-aware truthiness of a class instance: `__bool__`, then `__len__`,
/// then the native payload rules of [`truthy`].
fn instance_truthy_value(v: i64, class: i64) -> i64 {
    if let Some(result) = instance_protocol_call(v, class, "__bool__") {
        if crate::exc::pending() {
            return NONE;
        }
        return match result {
            TRUE => TRUE,
            FALSE => FALSE,
            other => crate::exc::raise_with_message(
                crate::exc::TYPE_ERROR,
                &format!("__bool__ should return bool, returned {}", type_name(other)),
            ),
        };
    }
    if let Some(result) = instance_protocol_call(v, class, "__len__") {
        if crate::exc::pending() {
            return NONE;
        }
        if let Some(length) = as_integer(result) {
            if length < 0 {
                return crate::exc::raise_with_message(
                    crate::exc::VALUE_ERROR,
                    "__len__() should return >= 0",
                );
            }
            return bool_value(length != 0);
        }
        if let Some(length) = as_bigint(result) {
            if length.sign() == Sign::Minus {
                return crate::exc::raise_with_message(
                    crate::exc::VALUE_ERROR,
                    "__len__() should return >= 0",
                );
            }
            return bool_value(length.sign() != Sign::NoSign);
        }
        return crate::exc::raise_with_message(
            crate::exc::TYPE_ERROR,
            &format!(
                "'__len__' should return an integer, not {}",
                type_name(result)
            ),
        );
    }
    // Scalar payload subclasses and native set/dict subclass instances keep
    // their builtin truthiness, like CPython's inherited slots.
    bool_value(truthy(v))
}

/// Calls a class-level dunder found by [`class_lookup`] with `instance` bound
/// to the method's first parameter.
///
/// The shared binder is required for every method that carries parameter
/// metadata: native methods created with `function_set_signature` +
/// `function_set_full_entry` (for example `functools._PlaceholderType.__repr__`)
/// have no module spec, so calling them as plain functions would route through
/// `modules::call_native` and raise `AttributeError`. The binder fills the
/// receiver slot, applies declared defaults and runs the full-entry trampoline.
/// Entries created from a raw pointer (`function_new`) have no metadata and
/// keep the direct positional call.
fn call_instance_dunder(instance: i64, function: i64) -> i64 {
    if function_signature(function).is_empty() || function_full_entry(function) == 0 {
        return crate::core::builtins::call(function, 1, [instance].as_ptr());
    }
    crate::core::builtins::call_kw(function, 1, [instance].as_ptr(), 0, std::ptr::null())
}

/// CPython's default object rendering: `<module.Class object at 0x...>` for
/// classes with an explicit `__module__` (compiled Python classes), and the
/// deterministic `<ClassName object>` fallback for native classes built
/// without module metadata.
fn instance_default_repr(instance: i64, state: &InstanceState) -> String {
    let name = class_display_name(state.class).unwrap_or("instance");
    if let Some(ClassEntry::Attr(module)) = class_own_lookup(state.class, "__module__") {
        if let Some(module) = as_str(module) {
            if !module.is_empty() && module != "builtins" {
                let qualname = class_qualname(state.class).unwrap_or(name);
                return format!("<{module}.{qualname} object at 0x{:x}>", instance as usize);
            }
        }
    }
    format!("<{name} object>")
}

/// Native base-type repr for a builtin-container subclass, bypassing a
/// subclass's own `__repr__` override (`list.__repr__(subclass_instance)`).
pub(crate) fn base_container_repr(v: i64) -> Option<String> {
    for kind in [KIND_LIST, KIND_TUPLE, KIND_DICT, KIND_SET, KIND_BYTEARRAY] {
        if let Some(payload) = container_payload_of(v, kind) {
            return Some(repr_depth(payload));
        }
    }
    if let Some(storage) = native_dict_data(v, false) {
        return Some(repr_depth(storage));
    }
    None
}

/// `object.__repr__(v)`: the universal default rendering.
///
/// Instances render as `<ClassName object>`; every other value keeps its normal
/// repr, so an explicit `object.__repr__(1)` still yields `1`.
///
/// The `__object_repr__` dispatch guard uses this instead of `repr()`: on an
/// instance with `object` in its MRO, `repr()` would resolve the same
/// `__object_repr__` slot again and recurse.
pub(crate) fn object_default_repr(v: i64) -> String {
    match as_instance(v) {
        Some(state) => instance_default_repr(v, state),
        None => repr(v),
    }
}

/// `repr(frozenset)`: `frozenset()` when empty, `frozenset({...})` otherwise.
/// A subclass instance keeps its own class name (`F({...})`), like CPython.
fn frozenset_repr(value: i64, items: &[i64]) -> String {
    let name = instance_class_name(value).unwrap_or("frozenset");
    if items.is_empty() {
        return format!("{name}()");
    }
    let mut out = String::with_capacity(name.len() + 3);
    out.push_str(name);
    out.push_str("({");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&repr_depth(*item));
    }
    out.push_str("})");
    out
}

/// `repr(bytearray)`: the bytes literal wrapped in `bytearray(...)`.
///
/// CPython's bytearray repr escapes `'` even when it selects `"` as the
/// delimiter, unlike a plain bytes literal.
pub(crate) fn bytearray_repr(bytes: &[u8]) -> String {
    format!("bytearray({})", quote_bytearray_bytes(bytes))
}

/// `repr(bytearray subclass)`: CPython names the actual class.
fn bytearray_subclass_repr(bytes: &[u8], name: &str) -> String {
    format!("{name}({})", quote_bytearray_bytes(bytes))
}

/// `repr(code)`: CPython prints the file path and first line; Hydro omits the
/// address so output stays reproducible.
fn code_repr(state: &CodeState) -> String {
    format!(
        "<code object {} at 0x0, file {}, line {}>",
        state.name,
        quote_str(&state.filename),
        state.first_line
    )
}

/// `repr(memoryview)`. CPython prints the exporter address; Hydro prints a
/// stable placeholder so output stays reproducible.
pub(crate) fn memoryview_repr(state: &MemoryViewState) -> String {
    if state.released {
        return "<released memory at 0x0>".to_string();
    }
    "<memory at 0x0>".to_string()
}

/// `repr(dict_keys/values/items)` over the view's current contents.
pub(crate) fn dict_view_repr(state: &DictViewState, view: i64) -> String {
    // A view can contain itself through its dict (`d[42] = d.values()`);
    // mark the view active before recursing so the self-reference prints
    // `...` instead of exhausting the native stack.
    let (repr_guard, fresh) = ReprGuard::enter(view);
    if !fresh {
        return "...".to_string();
    }
    let _repr_guard = repr_guard;
    let pairs: Vec<(i64, i64)> = as_dict(state.dict)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default();
    let name = state.kind.type_name();
    let mut out = String::with_capacity(name.len() + 4);
    out.push_str(name);
    out.push_str("([");
    for (index, (key, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        match state.kind {
            DictViewKind::Keys => out.push_str(&repr(*key)),
            DictViewKind::Values => out.push_str(&repr(*value)),
            DictViewKind::Items => {
                out.push('(');
                out.push_str(&repr(*key));
                out.push_str(", ");
                out.push_str(&repr(*value));
                out.push(')');
            }
        }
    }
    out.push_str("])");
    out
}

/// `repr(super(C, obj))`.
pub(crate) fn super_repr(state: &SuperState) -> String {
    let class = class_display_name(state.class).unwrap_or("object");
    let receiver = if let Some(instance) = as_instance(state.object) {
        instance_default_repr(state.object, instance)
    } else if let Some(name) = class_display_name(state.object) {
        format!("<class '{name}'>")
    } else {
        repr(state.object)
    };
    format!("<super: <class '{class}'>, {receiver}>")
}

/// `repr(MyError('boom'))` for a user-defined exception instance.
pub(crate) fn exc_instance_repr(state: &ExcInstanceState) -> String {
    let name = class_display_name(state.class)
        .map(str::to_string)
        .unwrap_or_else(|| state.data.name.to_string());
    crate::exc::exception_repr_named(&name, &state.data)
}

/// `repr` of a built-in descriptor value.
///
/// CPython renders `classmethod`/`staticmethod` through their wrapped
/// callable's own `repr` (`<classmethod(<function f at 0x…>)>`), so reuse the
/// shared renderer instead of synthesizing a bare-name form.
pub(crate) fn descriptor_repr(state: &DescriptorState) -> String {
    if state.kind == DescriptorKind::Property {
        return "<property object>".to_string();
    }
    if state.kind == DescriptorKind::TypeAnnotations {
        return "<attribute '__annotations__' of 'type' objects>".to_string();
    }
    let inner = if let Some(function) = as_function(state.target) {
        function_value_text(function)
    } else if let Some(name) = class_display_name(state.target) {
        format!("<class '{name}'>")
    } else {
        repr_depth(state.target)
    };
    format!("<{}({})>", state.kind.type_name(), inner)
}

/// CPython-style identity rendering of a generator/coroutine object.
fn fiber_repr(state: &crate::fiber::FiberState) -> String {
    let (kind, fallback) = match state.kind {
        crate::fiber::FiberKind::Generator => ("generator", "<generator object>"),
        crate::fiber::FiberKind::Coroutine => ("coroutine", "<coroutine object>"),
        crate::fiber::FiberKind::AsyncGenerator => ("async_generator", "<async_generator object>"),
    };
    // The address is fixed at `0x0` (like code/frame reprs in this runtime) so
    // output stays deterministic; doctests match it after an ellipsis.
    if state.name.is_empty() {
        format!("{fallback} at 0x0")
    } else {
        format!("<{} object {} at 0x0>", kind, state.name)
    }
}

/// Python `repr`/`str` rendering of a function value.
///
/// A builtin type spelling (`int`, `list`, ...) is represented internally as a
/// function value but is a class in Python, so it renders like one:
/// `repr(int)` is `<class 'int'>` and `print(type(1))` prints the same.
fn function_value_text(function: &FunctionObj) -> String {
    let builtin_type = match &function.body {
        FunctionBody::Builtin(builtin) => is_builtin_type(builtin).then(|| builtin.name()),
        // `complex` and `object` are served by the `builtins` module
        // dispatcher instead of a `Builtin` variant, but they name real
        // classes and render like one.
        FunctionBody::Native {
            module: "builtins",
            name,
        } => match *name {
            "complex" | "object" => Some(*name),
            other => hydro_ir::Builtin::from_name(other)
                .filter(is_builtin_type)
                .map(|builtin| builtin.name()),
        },
        _ => None,
    };
    match builtin_type {
        Some(name) => format!("<class '{name}'>"),
        None => {
            if let FunctionBody::BoundMethod {
                receiver,
                method,
                function: target,
            } = &function.body
            {
                let owner_function = if *target != NONE {
                    *target
                } else {
                    crate::core::methods::bound_method_function(*receiver, method).unwrap_or(NONE)
                };
                let name = if owner_function != NONE {
                    function_qualname(owner_function)
                } else {
                    function.name.clone()
                };
                let receiver_text = repr_depth(*receiver);
                return format!("<bound method {name} of {receiver_text}>");
            }
            format!("<function {}>", function.name)
        }
    }
}

/// `str()` of any runtime value (used by `print` and `hydro_to_str`).
///
/// Containers use Python's `repr` (which equals `str` for lists/dicts/tuples):
/// `[1, 'a']`, `{'k': 1}`, `(1, 'a')`.
pub(crate) fn to_string(v: i64) -> String {
    let Some(_budget) = ReprDepthGuard::enter() else {
        return "...".to_string();
    };
    if is_int(v) {
        return (v >> 3).to_string();
    }
    if is_special(v) {
        return match v >> 3 {
            0 => "None".to_string(),
            1 => "False".to_string(),
            2 => "True".to_string(),
            3 => "NotImplemented".to_string(),
            4 => "Ellipsis".to_string(),
            // Malformed special payload: fall back to a stable rendering.
            _ => "None".to_string(),
        };
    }
    if is_heap(v) {
        if is_frozen_set(v) {
            return repr_depth(v);
        }
        // SAFETY: heap tag checked; object rooted (collector frees only unreachable objects).
        if let Some(obj) = unsafe { as_obj(v) } {
            return match obj.data_ref() {
                ObjDataRef::Str(s) => s.as_str().to_string(),
                ObjDataRef::Complex(data) => {
                    crate::core::builtins::complex_repr_text(data.real, data.imag)
                }
                // Internal accumulator: renders the text it will finish as.
                ObjDataRef::StrBuilder(state) => match state {
                    StrBuilderState::Building(text) => text.clone(),
                    StrBuilderState::Materialized(value) => to_string(*value),
                },
                // `str(template)` concatenates the literal parts and the
                // formatted interpolations; `str(interpolation)` applies its
                // conversion and format spec to the value.
                ObjDataRef::Template(state) => crate::core::template::template_to_string(state),
                ObjDataRef::Interpolation(state) => {
                    crate::core::template::interpolation_to_string(state)
                }
                // `str(bytearray)` is its `repr`, like CPython.
                ObjDataRef::ByteArray(bytes) => bytearray_repr(bytes),
                ObjDataRef::MemoryView(state) => memoryview_repr(state),
                ObjDataRef::DictView(state) => dict_view_repr(state, v),
                ObjDataRef::Super(state) => super_repr(state),
                // `str(exception instance)` is a user subclass's `__str__`
                // when it defines one (subprocess.TimeoutExpired formats its
                // timeout that way); otherwise it is the exception message or
                // the original extension object's `str()`.
                ObjDataRef::ExcInstance(state) => {
                    if !crate::exc::pending() {
                        if let Some(ClassEntry::Method(hydro_ir::MethodKind::Normal, function)) =
                            class_lookup(state.class, "__str__")
                        {
                            // `object.__str__` is the universal fallback, not
                            // an exception message; using it would recurse or
                            // dispatch a builtin slot that does not exist for
                            // exception payloads. Only a real override wins.
                            if function_native_name(function) != Some("__object_str__") {
                                let result = call_instance_dunder(v, function);
                                if !crate::exc::pending() {
                                    if let Some(text) = as_str(result) {
                                        return text.to_string();
                                    }
                                }
                            }
                        }
                    }
                    match state.data.object {
                        Some(object) => crate::capi::object_str(
                            ext_object_pointer(object).unwrap_or(std::ptr::null_mut()),
                        ),
                        None => crate::exc::exception_message(&state.data),
                    }
                }
                ObjDataRef::Descriptor(state) => descriptor_repr(state),
                ObjDataRef::Float(f) => format_float(f),
                ObjDataRef::BigInt(n) => n.to_string(),
                // `str(exception)` is its message (Python behaviour).
                ObjDataRef::Exception(e) => match e.object {
                    Some(object) => crate::capi::object_str(
                        ext_object_pointer(object).unwrap_or(std::ptr::null_mut()),
                    ),
                    None => crate::exc::exception_message(e),
                },
                ObjDataRef::List(_)
                | ObjDataRef::Dict(_)
                | ObjDataRef::Tuple(_)
                | ObjDataRef::Set(_) => repr_depth(v),
                ObjDataRef::Range { .. } => repr_depth(v),
                ObjDataRef::Function(function) => function_value_text(function),
                ObjDataRef::Lock(lock) => {
                    let (held, owner, depth) = lock.repr_state();
                    let state = if held { "locked" } else { "unlocked" };
                    if lock.is_reentrant() {
                        format!(
                            "<{state} _thread.RLock object owner={owner} count={depth} at 0x{:x}>",
                            v as usize
                        )
                    } else {
                        format!("<{state} _thread.lock object at 0x{:x}>", v as usize)
                    }
                }
                ObjDataRef::Iter(_) => "<iterator>".to_string(),
                ObjDataRef::Thread(thread) => {
                    let state = if thread.started.load(std::sync::atomic::Ordering::Acquire) {
                        "started"
                    } else {
                        "initial"
                    };
                    format!("<Thread({}, {state})>", thread.name)
                }
                ObjDataRef::Event(event) => {
                    if event.is_set() {
                        "<Event set>".to_string()
                    } else {
                        "<Event unset>".to_string()
                    }
                }
                ObjDataRef::Queue(queue) => format!("<Queue size={}>", queue.qsize()),
                // Listing the peer's items would require reading the socket;
                // render the metadata only. `maxsize` is informational for a
                // cross-process queue (see `process`).
                ObjDataRef::MpQueue(queue) => format!("<Queue maxsize={}>", queue.maxsize),
                ObjDataRef::Pool(pool) => {
                    format!("<Pool({} processes)>", pool.size())
                }
                ObjDataRef::Process(process) => {
                    let state = if process.started.load(std::sync::atomic::Ordering::Acquire) {
                        "started"
                    } else {
                        "initial"
                    };
                    format!("<Process({}, {state})>", process.name)
                }
                ObjDataRef::File(file) => {
                    if file.binary() {
                        format!("<file name='{}' mode='{}b'>", file.path(), file.mode())
                    } else {
                        format!(
                            "<file name='{}' mode='{}' encoding='UTF-8'>",
                            file.path(),
                            file.mode()
                        )
                    }
                }
                ObjDataRef::CsvReader(_) => "<csv.reader>".to_string(),
                ObjDataRef::CsvWriter(_) => "<csv.writer>".to_string(),
                // `str(bytes)` is its `repr`, like CPython.
                ObjDataRef::Bytes(bytes) => quote_bytes(bytes),
                ObjDataRef::Random(_) => "<random.Random>".to_string(),
                // `str(Path)` is the path itself.
                ObjDataRef::Path(state) => state.path.clone(),
                ObjDataRef::ArgParser(state) => match &state.prog {
                    Some(prog) => format!("ArgumentParser(prog='{prog}')"),
                    None => "ArgumentParser(prog='program')".to_string(),
                },
                ObjDataRef::Namespace(_) => repr_depth(v),
                ObjDataRef::DefaultDict(_) => repr_depth(v),
                ObjDataRef::Pattern(state) => format!("re.compile({})", quote_str(&state.source)),
                // `str(match)` falls back to `__repr__`, which reports the
                // span and the matched text (CPython has no `__str__` here).
                ObjDataRef::Match(_) => repr_depth(v),
                ObjDataRef::Socket(state) => state.render(),
                ObjDataRef::Class(_) => class_special_repr(v)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("<class '{}'>", class_repr_name(v))),
                ObjDataRef::Instance(state) => {
                    let class = state.class;
                    if let Some(payload) = scalar_payload(v) {
                        if let Some(ClassEntry::Method(hydro_ir::MethodKind::Normal, function)) =
                            class_lookup(class, "__str__")
                        {
                            if function_native_name(function) == Some("__scalar_str__") {
                                return to_string(payload);
                            }
                        }
                    }
                    if let Some(ClassEntry::Method(hydro_ir::MethodKind::Normal, function)) =
                        class_lookup(class, "__str__")
                    {
                        // `object.__str__` is `type(self).__repr__(self)`, but
                        // its native body calls `str(self)` and would re-enter
                        // this renderer. A class that inherits `object` (a
                        // namedtuple does, through `tuple`) and defines only
                        // `__repr__` used to recurse until the stack overflowed
                        // here. Apply CPython's slot behaviour instead.
                        if function_native_name(function) == Some("__object_str__") {
                            return repr_depth(v);
                        }
                        let result = call_instance_dunder(v, function);
                        if !crate::exc::pending() {
                            if let Some(text) = as_str(result) {
                                return text.to_string();
                            }
                            // CPython's `slot_tp_str`: a `__str__` that
                            // returns a non-string is a TypeError, never the
                            // default `<Name object>` rendering.
                            let fallback = instance_default_repr(v, state);
                            crate::exc::raise_with_message(
                                crate::exc::TYPE_ERROR,
                                &format!(
                                    "__str__ returned non-string (type {})",
                                    type_name_of(result)
                                ),
                            );
                            return fallback;
                        }
                    } else if let Some(ClassEntry::Attr(item)) = class_lookup(class, "__str__") {
                        // A dunder assigned after class creation (`C.__str__ =
                        // f`, how `enum.py` installs the mixed-in type's slot).
                        if as_function(item).is_some() {
                            if function_native_name(item) == Some("__object_str__") {
                                return repr_depth(v);
                            }
                            let result = crate::core::methods::call(
                                v,
                                b"__str__".as_ptr(),
                                7,
                                0,
                                std::ptr::null(),
                            );
                            if !crate::exc::pending() {
                                if let Some(text) = as_str(result) {
                                    return text.to_string();
                                }
                                let fallback = instance_default_repr(v, state);
                                crate::exc::raise_with_message(
                                    crate::exc::TYPE_ERROR,
                                    &format!(
                                        "__str__ returned non-string (type {})",
                                        type_name_of(result)
                                    ),
                                );
                                return fallback;
                            }
                        }
                    }
                    instance_default_repr(v, state)
                }
                ObjDataRef::Fiber(state) => fiber_repr(state),
                ObjDataRef::ExtFunction(state) => {
                    format!("<built-in function {}>", state.name)
                }
                ObjDataRef::Capsule { name, .. } => match name {
                    Some(name) => format!("<capsule object \"{name}\">"),
                    None => "<capsule object NULL>".to_string(),
                },
                // `str()` of an extension object is its own `tp_str`/`repr`.
                ObjDataRef::ExtObject(state) => crate::capi::object_repr(state.object),
                ObjDataRef::Module(state) => format!("<module '{}'>", state.name),
                ObjDataRef::StdStream(stream) => format!("<tea.{}>", stream.name()),
                ObjDataRef::Cell(value) => to_string(value),
                ObjDataRef::Frame(_) => repr_depth(v),
                ObjDataRef::Code(_) => repr_depth(v),
                ObjDataRef::SemLock(_) => {
                    format!("<_multiprocessing.SemLock object at 0x{:x}>", v as usize)
                }
                ObjDataRef::Deque(_) => {
                    format!("<collections.deque object at 0x{:x}>", v as usize)
                }
                ObjDataRef::LruCache(_) => "<lru_cache state>".to_string(),
                ObjDataRef::MemIo(_) => "<memio state>".to_string(),
            };
        }
    }
    "None".to_string()
}

/// Python `repr()` of a value. Used for container elements and `KeyError`
/// messages; top-level strings are quoted here.
pub(crate) fn repr(v: i64) -> String {
    repr_depth(v)
}

// Nesting of `repr` rendering in flight on this thread.
//
// CPython bounds a `repr` by `sys.getrecursionlimit()` and reports
// `RecursionError` past it, so the native renderer charges one unit per level
// against the same limit. The counter has to be thread-local and outlive one
// call: a `repr` that crosses a user `__repr__`/`__str__` (a `UserList` holding
// another `UserList`) re-enters the renderer from Python, and only the outer
// frames still on the stack bound that recursion.
thread_local! {
    static REPR_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One level of the per-thread `repr` recursion budget.
///
/// Dropping the guard releases the level, so every normal return — including
/// the placeholder rendered after a `RecursionError` — restores the budget.
struct ReprDepthGuard;

impl ReprDepthGuard {
    /// Charges one level. `None` means the recursion limit is reached: a
    /// `RecursionError` is left pending and the caller renders `...`.
    fn enter() -> Option<ReprDepthGuard> {
        let depth = REPR_DEPTH.with(|cell| {
            let next = cell.get() + 1;
            cell.set(next);
            next
        });
        // Rust renderer frames are much larger than CPython's; cap the native
        // recursion well below the Python limit so a deep graph raises
        // RecursionError instead of overflowing the host stack.
        if depth <= crate::modules::recursion_limit().min(128) {
            return Some(ReprDepthGuard);
        }
        REPR_DEPTH.with(|cell| cell.set(depth - 1));
        if !crate::exc::pending() {
            crate::exc::raise_with_message(
                crate::exc::RECURSION_ERROR,
                "maximum recursion depth exceeded while getting the repr of an object",
            );
        }
        None
    }
}

impl Drop for ReprDepthGuard {
    fn drop(&mut self) {
        REPR_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
    }
}

// Heap objects currently being rendered by `repr_depth` on this thread.
//
// The recursion budget alone is insufficient for the cyclic graphs Python
// permits through item assignment: a 24-node graph rendered to depth 1000 can
// expand exponentially, and a cycle would run into the limit and raise
// `RecursionError` instead of printing the conventional `...` marker. The
// active set turns a back-edge into `...` immediately.
thread_local! {
    static REPR_ACTIVE: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Marks a heap object active for the duration of its repr. Returns `false`
/// when the object is already active (a cycle).
struct ReprGuard {
    address: usize,
    entered: bool,
}

impl ReprGuard {
    fn enter(value: i64) -> (ReprGuard, bool) {
        let address = if is_heap(value) {
            (value & !TAG_MASK) as usize
        } else {
            0
        };
        if address == 0 {
            return (
                ReprGuard {
                    address: 0,
                    entered: false,
                },
                true,
            );
        }
        let fresh = REPR_ACTIVE.with(|active| {
            let mut active = active.borrow_mut();
            if active.contains(&address) {
                false
            } else {
                active.push(address);
                true
            }
        });
        (
            ReprGuard {
                address,
                entered: fresh,
            },
            fresh,
        )
    }
}

impl Drop for ReprGuard {
    fn drop(&mut self) {
        if self.entered {
            REPR_ACTIVE.with(|active| {
                let mut active = active.borrow_mut();
                if let Some(index) = active.iter().rposition(|&value| value == self.address) {
                    active.remove(index);
                }
            });
        }
    }
}

/// Python-style rendering of a `defaultdict` factory.
fn factory_repr(factory: i64) -> String {
    if factory == NONE {
        return "None".to_string();
    }
    if let Some(function) = as_function(factory) {
        return function_value_text(function);
    }
    repr_depth(factory)
}

fn repr_depth(v: i64) -> String {
    let Some(_budget) = ReprDepthGuard::enter() else {
        return "...".to_string();
    };
    if let Some(state) = as_ext_object(v) {
        // The extension owns `__repr__`; a raising implementation leaves its
        // exception pending and yields the conventional address rendering.
        return crate::capi::object_repr(state.object);
    }
    // An exception raised by an extension keeps the original instance, whose
    // `__repr__` is authoritative.
    if let Some(object) = exception_data(v).and_then(|data| data.object) {
        let object = ext_object_pointer(object).unwrap_or(std::ptr::null_mut());
        return crate::capi::object_repr(object);
    }
    if let Some(data) = exception_data(v) {
        if data.object.is_none() && as_exc_instance(v).is_none() {
            return crate::exc::exception_repr(data);
        }
    }
    if let Some(data) = as_complex(v) {
        return crate::core::builtins::complex_repr_text(data.real, data.imag);
    }
    if let Some(s) = as_str(v) {
        return quote_str(s);
    }
    // Checked before `as_bytes`, which also accepts a `bytearray` for the
    // read-only protocols: its repr keeps the `bytearray(...)` wrapper.
    if let Some(bytes) = as_bytearray(v) {
        if let Some(name) = instance_class_name(v) {
            if name != "bytearray" {
                return bytearray_subclass_repr(bytes, name);
            }
        }
        return bytearray_repr(bytes);
    }
    if let Some(bytes) = as_bytes(v) {
        return quote_bytes(bytes);
    }
    if let Some(state) = as_memoryview(v) {
        return memoryview_repr(state);
    }
    if let Some(state) = as_dict_view(v) {
        return dict_view_repr(state, v);
    }
    if let Some(state) = as_super(v) {
        return super_repr(state);
    }
    if let Some(state) = as_exc_instance(v) {
        // A user exception subclass that defines `__repr__` owns the
        // rendering; the default `BaseException.__repr__` is not stored in the
        // class namespace, so `class_lookup` only finds an override here.
        if !crate::exc::pending() {
            if let Some(ClassEntry::Method(hydro_ir::MethodKind::Normal, function)) =
                class_lookup(state.class, "__repr__")
            {
                // The inherited `object.__repr__` is not an exception repr.
                if function_native_name(function) != Some("__object_repr__") {
                    let result = call_instance_dunder(v, function);
                    if !crate::exc::pending() {
                        if let Some(text) = as_str(result) {
                            return text.to_string();
                        }
                    }
                }
            }
        }
        return exc_instance_repr(state);
    }
    if let Some(state) = as_descriptor(v) {
        return descriptor_repr(state);
    }
    if let Some(bounds) = range_bounds(v) {
        return bounds.repr();
    }
    if let Some(state) = as_path(v) {
        // Like CPython: `repr(Path("a"))` is `PosixPath('a')` (the concrete
        // class name follows the platform).
        let class = if cfg!(windows) {
            "WindowsPath"
        } else {
            "PosixPath"
        };
        return format!("{class}({})", quote_str(state.path()));
    }
    if let Some(_state) = as_class(v) {
        if let Some(text) = class_special_repr(v) {
            return text.to_string();
        }
        return format!("<class '{}'>", class_repr_name(v));
    }
    if let Some(state) = as_module(v) {
        return format!("<module '{}'>", state.name);
    }
    if let Some(state) = as_frame(v) {
        return crate::exc::frame_repr(&state.data);
    }
    if let Some(state) = as_code(v) {
        return code_repr(state);
    }
    if let Some(items) = as_frozenset(v) {
        return frozenset_repr(v, items);
    }
    if let Some(state) = as_instance(v) {
        let class = state.class;
        // A Python class deriving from `BaseException` keeps its own class
        // name in `repr`, even though the exception core's native `__repr__`
        // is inherited.
        if crate::exc::is_exception_class(class) {
            let args = instance_attr(v, "args").or_else(|| crate::exc::exception_attr(v, "args"));
            let items = args.and_then(|args| {
                as_tuple(args)
                    .map(|items| items.to_vec())
                    .or_else(|| as_list(args).map(|items| items.to_vec()))
            });
            if let Some(items) = items {
                let name = class_display_name(class).unwrap_or("Exception");
                let mut out = String::with_capacity(name.len() + 2);
                out.push_str(name);
                out.push('(');
                for (index, argument) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&repr_depth(*argument));
                }
                out.push(')');
                return out;
            }
        }
        if let Some(payload) = scalar_payload(v) {
            if let Some(ClassEntry::Method(hydro_ir::MethodKind::Normal, function)) =
                class_lookup(class, "__repr__")
            {
                if function_native_name(function) == Some("__scalar_repr__") {
                    return repr_depth(payload);
                }
            }
        }
        // `object.__repr__`'s native body calls `repr(self)` and would
        // re-enter this renderer, so it must not be invoked. A
        // builtin-container subclass that inherits it (through `list`,
        // `dict`, ...) renders like its native base via the payload fallback
        // below, and a plain instance gets the default `<Name object>`.
        // A nested class body stores `@staticmethod __repr__` as a descriptor
        // attribute rather than a method entry; normalise it so the
        // receiver-less call below applies.
        let repr_entry = class_lookup(class, "__repr__").map(|entry| match entry {
            ClassEntry::Attr(item)
                if as_descriptor(item)
                    .is_some_and(|state| state.kind == DescriptorKind::Staticmethod) =>
            {
                let target = as_descriptor(item)
                    .map(|state| state.target)
                    .unwrap_or(item);
                ClassEntry::Method(hydro_ir::MethodKind::Staticmethod, target)
            }
            other => other,
        });
        match repr_entry {
            Some(ClassEntry::Method(kind, function))
                if function_native_name(function) != Some("__object_repr__") =>
            {
                let result = match kind {
                    hydro_ir::MethodKind::Normal | hydro_ir::MethodKind::Property => {
                        // A `@staticmethod __repr__` on a class defined inside
                        // a function loses its binding kind in the dynamic
                        // class namespace; its zero-parameter signature still
                        // identifies it as receiver-less.
                        if function_signature(function).is_empty()
                            && function_full_entry(function) != 0
                        {
                            crate::core::builtins::call(function, 0, std::ptr::null())
                        } else {
                            call_instance_dunder(v, function)
                        }
                    }
                    // A `@staticmethod __repr__` takes no receiver;
                    // `test_list.test_repr_mutate` defines one that mutates
                    // the list while it is being rendered.
                    hydro_ir::MethodKind::Staticmethod => {
                        crate::core::builtins::call(function, 0, std::ptr::null())
                    }
                    hydro_ir::MethodKind::Classmethod => {
                        crate::core::builtins::call(function, 1, [class].as_ptr())
                    }
                };
                if !crate::exc::pending() {
                    if let Some(text) = as_str(result) {
                        return text.to_string();
                    }
                    // CPython's `slot_tp_repr`: a non-string `__repr__` result
                    // is a TypeError. The default rendering below is only a
                    // fallback for this `String`-returning renderer; the caller
                    // surfaces the pending exception at its next check.
                    let fallback = instance_default_repr(v, state);
                    crate::exc::raise_with_message(
                        crate::exc::TYPE_ERROR,
                        &format!(
                            "__repr__ returned non-string (type {})",
                            type_name_of(result)
                        ),
                    );
                    return fallback;
                }
                // A raising (or non-str) `__repr__` keeps its exception
                // pending: this renderer returns a `String`, so the caller
                // surfaces the exception at its next check. The payload
                // fallback below is only a fallback.
            }
            // A dunder assigned after class creation (`C.__repr__ = f`, how
            // `enum.py` installs the mixed-in type's slot on `IntEnum`).
            Some(ClassEntry::Attr(item))
                if as_function(item).is_some()
                    && function_native_name(item) != Some("__object_repr__") =>
            {
                let result =
                    crate::core::methods::call(v, b"__repr__".as_ptr(), 8, 0, std::ptr::null());
                if !crate::exc::pending() {
                    if let Some(text) = as_str(result) {
                        return text.to_string();
                    }
                    let fallback = instance_default_repr(v, state);
                    crate::exc::raise_with_message(
                        crate::exc::TYPE_ERROR,
                        &format!(
                            "__repr__ returned non-string (type {})",
                            type_name_of(result)
                        ),
                    );
                    return fallback;
                }
            }
            _ => {}
        }
        // A builtin-container subclass (`class L(list)`) with no own
        // `__repr__` inherits the payload type's rendering, exactly like
        // CPython's `list.__repr__` slot.
        for kind in [KIND_LIST, KIND_TUPLE, KIND_DICT, KIND_SET, KIND_BYTEARRAY] {
            if let Some(payload) = container_payload_of(v, kind) {
                return repr_depth(payload);
            }
        }
        return instance_default_repr(v, state);
    }
    if let Some(state) = as_fiber(v) {
        return fiber_repr(state);
    }
    let (repr_guard, fresh) = ReprGuard::enter(v);
    if !fresh {
        return if as_list(v).is_some() {
            "[...]".to_string()
        } else if as_tuple(v).is_some() {
            "(...)".to_string()
        } else if dict_data(v).is_some() || set_data(v).is_some() {
            "{...}".to_string()
        } else {
            "...".to_string()
        };
    }
    let _repr_guard = repr_guard;
    if as_list(v).is_some() {
        // CPython's `list_repr` re-reads the live size after every element
        // repr: an element whose `__repr__` mutates the list truncates the
        // rendering (`test_list.test_repr_mutate`).
        let mut out = String::from("[");
        let mut index = 0usize;
        while let Some(item) = as_list(v).and_then(|items| items.get(index)).copied() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&repr_depth(item));
            index += 1;
        }
        out.push(']');
        return out;
    }
    if let Some(items) = as_tuple(v) {
        let mut out = String::from("(");
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&repr_depth(*item));
        }
        if items.len() == 1 {
            out.push(',');
        }
        out.push(')');
        return out;
    }
    if let Some(items) = as_set(v) {
        if items.is_empty() {
            return "set()".to_string();
        }
        let mut out = String::from("{");
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&repr_depth(*item));
        }
        out.push('}');
        return out;
    }
    if let Some(pairs) = as_namespace(v) {
        if let Some((_, mode)) = pairs
            .iter()
            .find(|(name, _)| name.as_str() == "__argparse_file_type__")
        {
            let mut args = vec![repr_depth(*mode)];
            if let Some((_, bufsize)) = pairs
                .iter()
                .find(|(name, _)| name.as_str() == "__argparse_file_bufsize__")
            {
                if as_integer(*bufsize) != Some(-1) {
                    args.push(as_integer(*bufsize).unwrap_or(-1).to_string());
                }
            }
            for (key, label) in [
                ("__argparse_file_encoding__", "encoding"),
                ("__argparse_file_errors__", "errors"),
            ] {
                if let Some((_, item)) = pairs.iter().find(|(name, _)| name.as_str() == key) {
                    if *item != NONE {
                        args.push(format!("{label}={}", repr_depth(*item)));
                    }
                }
            }
            return format!("FileType({})", args.join(", "));
        }
        let mut out = String::from("Namespace(");
        for (index, (name, item)) in pairs.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(name);
            out.push('=');
            out.push_str(&repr_depth(*item));
        }
        out.push(')');
        return out;
    }
    if let Some((pairs, factory)) = as_defaultdict(v) {
        let mut out = format!("defaultdict({}, {{", factory_repr(factory));
        for (index, (key, item)) in pairs.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&repr_depth(*key));
            out.push_str(": ");
            out.push_str(&repr_depth(*item));
        }
        out.push_str("})");
        return out;
    }
    if let Some(state) = as_pattern(v) {
        return format!("re.compile({})", quote_str(&state.source));
    }
    if let Some(state) = as_match(v) {
        let span = state.groups.first().copied().flatten();
        return match span {
            Some((start, end)) => {
                let start_byte = crate::modules::re::byte_offset(&state.text, start);
                let end_byte = crate::modules::re::byte_offset(&state.text, end);
                format!(
                    "<re.Match object; span=({start}, {end}), match={}>",
                    quote_str(&state.text[start_byte..end_byte])
                )
            }
            None => "<re.Match object>".to_string(),
        };
    }
    if let Some(pairs) = as_dict(v) {
        let mut out = String::from("{");
        for (index, (key, value)) in pairs.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&repr_depth(*key));
            out.push_str(": ");
            out.push_str(&repr_depth(*value));
        }
        out.push('}');
        return out;
    }
    if let Some(state) = as_template(v) {
        return crate::core::template::template_repr(state);
    }
    if let Some(state) = as_interpolation(v) {
        return crate::core::template::interpolation_repr(state);
    }
    to_string(v)
}

/// CPython's `Py_UNICODE_ISPRINTABLE` rule: a character is printable unless
/// its Unicode category is a control/format/surrogate/private-use/unassigned
/// class or a separator other than the ASCII space. `repr` escapes the rest.
///
/// The category table is CPython 3.14's Unicode 16.0.0 database (shared with
/// the `unicodedata` module), so `repr('\U0001DCBA')` escapes the unassigned
/// code point exactly like CPython.
fn is_python_printable(ch: char) -> bool {
    if ch.is_ascii() {
        return (' '..='~').contains(&ch);
    }
    !matches!(
        crate::modules::unicodedata::category_of(ch),
        "Cc" | "Cf" | "Cs" | "Co" | "Cn" | "Zl" | "Zp" | "Zs"
    )
}

/// Quotes a string like Python's `repr`: single quotes by default, double
/// quotes when the string contains a single quote but no double quote; `\\`,
/// the active quote, `\n`, `\r`, `\t` escaped and every other non-printable
/// code point rendered as `\xNN`, `\uNNNN` or `\UNNNNNNNN` (lowercase hex),
/// exactly like CPython. Lone surrogates live in the internal mirror block
/// (see [`SURROGATE_STORAGE_BASE`]) and render as `\uNNNN`, as CPython does.
pub(crate) fn quote_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for stored in s.chars() {
        let code = storage_char_to_code(stored);
        if is_surrogate_code(code) {
            out.push_str(&format!("\\u{code:04x}"));
            continue;
        }
        match stored {
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if !is_python_printable(c) => {
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Quotes a bytes value like CPython's `repr`: `b'...'` by default, `b"..."`
/// when the payload contains a single quote but no double quote. Backslash,
/// the active quote, `\n`, `\r`, `\t` use short escapes; every byte outside
/// printable ASCII is rendered as `\xNN`.
fn quote_bytes(bytes: &[u8]) -> String {
    quote_bytes_delimited(bytes, false)
}

/// Bytearray repr: the single quote is always escaped, even under a `"`
/// delimiter, matching CPython's `bytearray_repr`.
fn quote_bytearray_bytes(bytes: &[u8]) -> String {
    quote_bytes_delimited(bytes, true)
}

fn quote_bytes_delimited(bytes: &[u8], escape_single_always: bool) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = String::with_capacity(bytes.len() + 3);
    out.push('b');
    out.push(quote as char);
    for &byte in bytes {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\'' if escape_single_always => out.push_str("\\'"),
            c if c == quote => {
                out.push('\\');
                out.push(c as char);
            }
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{:02x}", byte)),
        }
    }
    out.push(quote as char);
    out
}

/// Formats a float like Python's `repr`/`str`: shortest round-tripping decimal
/// digits, `.0` for integral values, scientific notation outside `[-4, 16)`.
pub(crate) fn format_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_string();
    }
    if f.is_infinite() {
        let text = if f.is_sign_negative() { "-inf" } else { "inf" };
        return text.to_string();
    }
    if f == 0.0 {
        let text = if f.is_sign_negative() { "-0.0" } else { "0.0" };
        return text.to_string();
    }

    let negative = f < 0.0;
    // Rust's `{:e}` emits the shortest representation that round-trips,
    // e.g. `1e20`, `5e-1`, `1.23456e2`.
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp_str) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let digits = if digits.is_empty() {
        "0".to_string()
    } else {
        digits
    };

    let mut out = String::with_capacity(digits.len() + 8);
    if negative {
        out.push('-');
    }
    if (-4..16).contains(&exp) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                out.push_str(&digits);
                for _ in digits.len()..int_len {
                    out.push('0');
                }
                out.push_str(".0");
            } else {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            }
        } else {
            out.push_str("0.");
            for _ in 0..(-exp - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exp < 0 {
            out.push('-');
        } else {
            out.push('+');
        }
        let abs_exp = exp.unsigned_abs();
        if abs_exp < 10 {
            out.push('0');
        }
        out.push_str(&abs_exp.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagging_roundtrip() {
        for n in [0i64, 1, -1, 42, -42, MAX_INT, MIN_INT] {
            let v = encode_int(n).expect("in range");
            assert!(is_int(v));
            assert_eq!(v >> 3, n);
        }
        assert!(is_special(NONE));
        assert!(is_special(TRUE));
        assert!(is_special(FALSE));
        assert_eq!(type_name(TRUE), "bool");
        assert_eq!(type_name(NONE), "NoneType");
        assert_eq!(encode_int(MAX_INT + 1), None);
        assert_eq!(encode_int(MIN_INT - 1), None);
    }

    #[test]
    fn special_truthiness() {
        assert!(!truthy(NONE));
        assert!(!truthy(FALSE));
        assert!(truthy(TRUE));
        assert!(!truthy(encode_int(0).unwrap()));
        assert!(truthy(encode_int(-3).unwrap()));
    }

    extern "C" fn bool_false_entry(_argv: *const i64) -> i64 {
        FALSE
    }

    extern "C" fn bool_true_entry(_argv: *const i64) -> i64 {
        TRUE
    }

    extern "C" fn bool_nonbool_entry(_argv: *const i64) -> i64 {
        encode_int(1).expect("representable")
    }

    extern "C" fn bool_raise_entry(_argv: *const i64) -> i64 {
        crate::exc::raise_with_message(crate::exc::RUNTIME_ERROR, "boom")
    }

    extern "C" fn len_zero_entry(_argv: *const i64) -> i64 {
        encode_int(0).expect("representable")
    }

    extern "C" fn len_three_entry(_argv: *const i64) -> i64 {
        encode_int(3).expect("representable")
    }

    /// A class carrying one native protocol method.
    fn protocol_class(name: &str, method: &str, entry: extern "C" fn(*const i64) -> i64) -> i64 {
        let entry = entry as *const () as usize;
        let function = function_new(entry, 1, format!("{name}.{method}"));
        class_new(name.to_string(), NONE, vec![(method.to_string(), function)])
    }

    #[test]
    fn instance_truthiness_uses_bool_and_len_protocols() {
        crate::exc::init();

        let false_class = protocol_class("Falsy", "__bool__", bool_false_entry);
        assert_eq!(truthy_value(instance_new(false_class)), FALSE);
        assert!(!crate::exc::pending());

        let true_class = protocol_class("Truthy", "__bool__", bool_true_entry);
        assert_eq!(truthy_value(instance_new(true_class)), TRUE);
        assert!(!crate::exc::pending());

        // A class that only defines `__len__` follows its result.
        let empty_class = protocol_class("EmptyLen", "__len__", len_zero_entry);
        assert_eq!(truthy_value(instance_new(empty_class)), FALSE);
        let full_class = protocol_class("FullLen", "__len__", len_three_entry);
        assert_eq!(truthy_value(instance_new(full_class)), TRUE);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn instance_bool_protocol_reports_invalid_results_and_exceptions() {
        crate::exc::init();

        let invalid_class = protocol_class("BadBool", "__bool__", bool_nonbool_entry);
        assert_eq!(truthy_value(instance_new(invalid_class)), NONE);
        assert_eq!(crate::exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            to_string(crate::exc::pending_value()),
            "__bool__ should return bool, returned int"
        );
        crate::exc::clear();

        let raising_class = protocol_class("RaisingBool", "__bool__", bool_raise_entry);
        assert_eq!(truthy_value(instance_new(raising_class)), NONE);
        assert_eq!(crate::exc::pending_tag(), crate::exc::RUNTIME_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn builtin_collection_classes_follow_length_truthiness() {
        crate::exc::init();

        // `collections.deque`: empty is falsy, one element is truthy.
        let deque_class = crate::modules::collections::deque_class();
        let empty = crate::core::builtins::call(deque_class, 0, std::ptr::null());
        assert_eq!(truthy_value(empty), FALSE);
        assert!(!crate::exc::pending());
        let one = encode_int(1).expect("representable");
        let items = list_new(vec![one]);
        let full = crate::core::builtins::call(deque_class, 1, [items].as_ptr());
        assert_eq!(truthy_value(full), TRUE);
        assert!(!crate::exc::pending());

        let mapping = dict_new(vec![(str_from_bytes(b"k"), one)]);
        // `collections.UserDict` exposes its size through `__len__`.
        let userdict_class = crate::modules::collections::userdict_class();
        let empty = crate::core::builtins::call(userdict_class, 0, std::ptr::null());
        assert_eq!(truthy_value(empty), FALSE);
        assert!(!crate::exc::pending());
        let full = crate::core::builtins::call(userdict_class, 1, [mapping].as_ptr());
        assert_eq!(truthy_value(full), TRUE);
        assert!(!crate::exc::pending());

        // `collections.OrderedDict` likewise.
        let empty = crate::modules::collections::call("OrderedDict", &[]);
        assert_eq!(truthy_value(empty), FALSE);
        assert!(!crate::exc::pending());
        let full = crate::modules::collections::call("OrderedDict", &[mapping]);
        assert_eq!(truthy_value(full), TRUE);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn strings_are_utf8_and_truthy() {
        let s = str_from_bytes("héllo".as_bytes());
        assert_eq!(as_str(s), Some("héllo"));
        assert!(truthy(s));
        assert!(!truthy(str_from_bytes(b"")));
        assert_eq!(type_name(s), "str");
    }

    #[test]
    fn float_formatting_matches_python() {
        assert_eq!(format_float(1.0), "1.0");
        assert_eq!(format_float(0.5), "0.5");
        assert_eq!(format_float(-0.5), "-0.5");
        assert_eq!(format_float(-0.0), "-0.0");
        assert_eq!(format_float(1e20), "1e+20");
        assert_eq!(format_float(1e15), "1000000000000000.0");
        assert_eq!(format_float(1e16), "1e+16");
        assert_eq!(format_float(0.0001), "0.0001");
        assert_eq!(format_float(0.00001), "1e-05");
        assert_eq!(format_float(123.456), "123.456");
        assert_eq!(format_float(f64::NAN), "nan");
        assert_eq!(format_float(f64::INFINITY), "inf");
        assert_eq!(format_float(f64::NEG_INFINITY), "-inf");
    }

    #[test]
    fn str_of_values() {
        assert_eq!(to_string(encode_int(-7).unwrap()), "-7");
        assert_eq!(to_string(TRUE), "True");
        assert_eq!(to_string(FALSE), "False");
        assert_eq!(to_string(NONE), "None");
        assert_eq!(to_string(float_new(2.0)), "2.0");
        assert_eq!(to_string(str_from_bytes(b"hi")), "hi");
    }

    #[test]
    fn container_repr_is_python_style() {
        let one = encode_int(1).unwrap();
        let a = str_from_bytes(b"a");
        let list = list_new(vec![one, a]);
        assert_eq!(to_string(list), "[1, 'a']");
        assert_eq!(repr(list), "[1, 'a']");

        let dict = dict_new(vec![(str_from_bytes(b"k"), one)]);
        assert_eq!(to_string(dict), "{'k': 1}");

        let nested = list_new(vec![list_new(vec![one, encode_int(2).unwrap()]), dict]);
        assert_eq!(to_string(nested), "[[1, 2], {'k': 1}]");
    }

    #[test]
    fn container_subclass_instances_expose_their_own_attributes() {
        crate::exc::init();
        // `class L(list): pass`, allocated with the list payload the class
        // call installs.
        let class = class_new("L".to_string(), native_class("list"), Vec::new());
        let payload = list_new(vec![encode_int(1).unwrap()]);
        let instance = instance_new(class);
        instance_set_container_payload(instance, payload);
        assert_eq!(container_payload(instance), Some(payload));
        assert_eq!(as_list(instance).map(|items| items.len()), Some(1));
        assert_eq!(type_class(instance), class);

        // Setting and reading an ordinary attribute leaves the payload alone,
        // and `__dict__` exposes the attribute without the reserved entry.
        assert_eq!(instance_attr(instance, "x"), None);
        let five = encode_int(5).unwrap();
        instance_setattr(instance, "x".to_string(), five);
        assert_eq!(instance_attr(instance, "x"), Some(five));
        assert_eq!(as_list(instance).map(|items| items.len()), Some(1));
        let mapping = instance_dict(instance).expect("container subclass instance dict");
        let mapping_pairs = as_dict(mapping)
            .map(|pairs| pairs.to_vec())
            .expect("instance dict");
        assert_eq!(mapping_pairs.len(), 1);
        assert_eq!(as_str(mapping_pairs[0].0), Some("x"));
        assert_eq!(mapping_pairs[0].1, five);
    }

    #[test]
    fn deeply_nested_repr_raises_recursion_error() {
        crate::exc::init();
        let marker = crate::heap::root_values(&[]);
        let mut nested = list_new(Vec::new());
        // Far past the default limit, like CPython's `test_repr_deep`.
        for _ in 0..1500 {
            nested = list_new(vec![nested]);
            crate::heap::push_scoped_root(nested);
        }
        let rendered = repr(nested);
        crate::heap::release_roots(marker);
        assert!(rendered.starts_with('['));
        assert!(crate::exc::pending());
        assert_eq!(
            crate::exc::pending_tag(),
            crate::exc::RECURSION_ERROR as i64
        );
    }

    #[test]
    fn shallow_repr_stays_below_the_recursion_limit() {
        crate::exc::init();
        let one = encode_int(1).unwrap();
        let nested = list_new(vec![list_new(vec![one])]);
        assert_eq!(repr(nested), "[[1]]");
        assert_eq!(to_string(nested), "[[1]]");
        assert!(!crate::exc::pending());
    }

    #[test]
    fn cyclic_repr_elides_instead_of_raising() {
        crate::exc::init();
        let marker = crate::heap::root_values(&[]);
        let cyclic = list_new(Vec::new());
        crate::heap::push_scoped_root(cyclic);
        if let Some(mut items) = list_items_mut(cyclic) {
            items.push(cyclic);
            crate::heap::write_barrier_edge(cyclic, cyclic);
        }
        assert_eq!(repr(cyclic), "[[...]]");
        assert!(!crate::exc::pending());
        crate::heap::release_roots(marker);
    }

    #[test]
    fn string_repr_escapes() {
        assert_eq!(repr(str_from_bytes(b"a'b")), "\"a'b\"");
        assert_eq!(repr(str_from_bytes(b"a\\b")), "'a\\\\b'");
        assert_eq!(repr(str_from_bytes(b"a\nb\r\t")), "'a\\nb\\r\\t'");
        assert_eq!(repr(str_from_bytes(&[0x01])), "'\\x01'");
        // CPython escapes every non-printable code point, not just bytes:
        // unassigned (`Cn`), format (`Cf`), separator (`Zs`) and private-use
        // (`Co`) characters use `\xNN`/`\uNNNN`/`\UNNNNNNNN` with lowercase
        // hex digits, while printable non-ASCII text stays literal.
        assert_eq!(quote_str("\u{1DCBA}"), "'\\U0001dcba'");
        assert_eq!(quote_str("\u{00A0}"), "'\\xa0'");
        assert_eq!(quote_str("\u{200B}"), "'\\u200b'");
        assert_eq!(quote_str("\u{2028}"), "'\\u2028'");
        assert_eq!(quote_str("\u{E000}"), "'\\ue000'");
        assert_eq!(quote_str("\u{FFFD}"), "'\u{FFFD}'");
        assert_eq!(quote_str("\u{1F600}"), "'\u{1F600}'");
    }

    #[test]
    fn native_function_values_are_singletons() {
        crate::exc::init();
        let first = native_function_cached("cache_tests", "_singleton", 1);
        let second = native_function_cached("cache_tests", "_singleton", 1);
        assert_eq!(first, second);
        assert!(crate::heap::global_root_contains(first));
        // A different arity is a different callable (a getset descriptor's
        // getter and setter share their attribute name), so the cache must
        // never hand one spelling the other's arity.
        let setter = native_function_cached("cache_tests", "_singleton", 2);
        assert_ne!(first, setter);
        // Internal class-method builders own customisable values; they must
        // not receive the attribute-read singleton.
        let fresh = native_function_new("cache_tests", "_singleton", 1);
        assert_ne!(fresh, first);
        assert_ne!(fresh, native_function_new("cache_tests", "_singleton", 1));
        assert!(!crate::exc::pending());
    }

    #[test]
    fn builtin_type_values_present_class_semantics() {
        crate::exc::init();
        let int_value = builtin_function_new(hydro_ir::Builtin::Int);
        assert_eq!(repr(int_value), "<class 'int'>");
        assert_eq!(to_string(int_value), "<class 'int'>");
        assert_eq!(builtin_function_new(hydro_ir::Builtin::Int), int_value);

        // `type(x)`, `x.__class__` and the source spelling are one value.
        let one = encode_int(1).expect("tagged int");
        // `type(x)` is the cached native class while the spelling is the
        // callable builtin function value; both denote the same type, which
        // the runtime unifies through `builtin_type_token`.
        assert_eq!(
            builtin_type_token(type_reference(one)),
            builtin_type_token(int_value)
        );
        assert_eq!(type_class(one), int_value);
        assert_eq!(
            crate::core::methods::getattr(one, b"__class__".as_ptr(), "__class__".len()),
            int_value
        );

        assert_eq!(
            type_class(TRUE),
            builtin_function_new(hydro_ir::Builtin::Bool)
        );
        assert_eq!(
            type_class(float_new(1.5)),
            builtin_function_new(hydro_ir::Builtin::Float)
        );
        assert_eq!(
            type_class(str_alloc("x".to_string())),
            builtin_function_new(hydro_ir::Builtin::Str)
        );
        assert_eq!(
            type_class(bytes_new(b"x".to_vec())),
            builtin_function_new(hydro_ir::Builtin::Bytes)
        );
        // `pickle.bytes_types` and other class-valued attributes report the
        // name of the cached `type(x)` value.
        assert_eq!(
            class_display_name(type_class(bytes_new(Vec::new()))),
            Some("bytes")
        );

        // Containers keep their real class in `type_class`: their method
        // surface (unbound `list.copy`, subclass bases) needs a class object.
        assert!(as_class(type_class(list_new(Vec::new()))).is_some());
        assert!(!crate::exc::pending());
    }

    #[test]
    fn lone_surrogates_survive_the_string_payload() {
        // Creation from code points maps each surrogate into the mirror block.
        let text = str_from_codes([0xD800, 0x61, 0xDC80]);
        assert_eq!(
            str_codes(&text).collect::<Vec<_>>(),
            vec![0xD800, 0x61, 0xDC80]
        );
        // One stored `char` per Python code point keeps length/index/slice
        // arithmetic correct.
        assert_eq!(text.chars().count(), 3);
        assert_eq!(quote_str(&text), "'\\ud800a\\udc80'");
        // The tagged accessor sees the same code points.
        let tagged = str_alloc(text.clone());
        assert_eq!(as_str_codes(tagged), Some(vec![0xD800, 0x61, 0xDC80]));

        // Valid text, including the noncharacters and astral code points the
        // codec tests use, stays byte-identical (the `as_str` fast path).
        let plain = str_from_codes([0x61, 0xE9, 0xFFFF, 0x10000]);
        assert_eq!(plain, "aé\u{FFFF}\u{10000}");

        // The ABI constructor accepts WTF-8, the `surrogatepass` wire form.
        let from_wtf8 = str_from_bytes(&[0x61, 0xED, 0xA0, 0x80]);
        assert_eq!(as_str_codes(from_wtf8), Some(vec![0x61, 0xD800]));
        assert_eq!(repr(from_wtf8), "'a\\ud800'");
        // Genuinely malformed escape is not a surrogate.
        assert_eq!(repr(str_from_bytes(&[0xED, 0x9F])), "'\u{FFFD}'");

        // Writing the text out must reject the lone surrogate with CPython's
        // `UnicodeEncodeError` wording instead of emitting the internal
        // mirror block's UTF-8 bytes.
        let error = encode_file_text(&text, FileEncoding::Utf8)
            .expect_err("a lone surrogate is not encodable");
        assert_eq!(
            error.message(),
            "'utf-8' codec can't encode character '\\ud800' in position 0: \
             surrogates not allowed"
        );
    }

    #[test]
    fn std_stream_encoding_rejects_or_escapes_lone_surrogates() {
        let surrogate = str_from_codes([0xD800]);
        // `sys.stdout` is strict, so writing a lone surrogate raises.
        let error = encode_std_stream_text(1, &surrogate).expect_err("stdout is strict");
        assert_eq!(
            error.message(),
            "'utf-8' codec can't encode character '\\ud800' in position 0: \
             surrogates not allowed"
        );
        // `sys.stderr` uses `backslashreplace`, so the surrogate is escaped.
        assert_eq!(
            encode_std_stream_text(2, &surrogate).expect("stderr escapes"),
            b"\\ud800"
        );
        // Ordinary text, including astral code points, is plain UTF-8 on both.
        let text = str_from_codes([0x61, 0x1F600]);
        assert_eq!(
            encode_std_stream_text(1, &text).unwrap(),
            "a\u{1F600}".as_bytes()
        );
        assert_eq!(
            encode_std_stream_text(2, &text).unwrap(),
            "a\u{1F600}".as_bytes()
        );
    }

    #[test]
    fn tuple_repr_and_semantics() {
        let one = encode_int(1).unwrap();
        let a = str_from_bytes(b"a");
        assert_eq!(repr(tuple_new(Vec::new())), "()");
        assert_eq!(repr(tuple_new(vec![one])), "(1,)");
        assert_eq!(repr(tuple_new(vec![one, a])), "(1, 'a')");
        assert_eq!(
            repr(tuple_new(vec![tuple_new(vec![one]), tuple_new(Vec::new())])),
            "((1,), ())"
        );
        assert_eq!(to_string(tuple_new(vec![one, a])), "(1, 'a')");
        assert_eq!(type_name(tuple_new(Vec::new())), "tuple");
        assert!(!truthy(tuple_new(Vec::new())));
        assert!(truthy(tuple_new(vec![NONE])));
    }

    #[test]
    fn container_truthiness() {
        assert!(!truthy(list_new(Vec::new())));
        assert!(truthy(list_new(vec![NONE])));
        assert!(!truthy(dict_new(Vec::new())));
        assert!(truthy(dict_new(vec![(NONE, NONE)])));
        assert!(truthy(iter_new(NONE)));
        assert_eq!(type_name(list_new(Vec::new())), "list");
        assert_eq!(type_name(dict_new(Vec::new())), "dict");
        assert_eq!(type_name(iter_new(NONE)), "iterator");
    }

    #[test]
    fn capsule_semantics() {
        let named = capsule_new(0x1234, Some("tea.demo".to_string()));
        assert_eq!(type_name(named), "PyCapsule");
        assert!(truthy(named));
        assert_eq!(to_string(named), "<capsule object \"tea.demo\">");
        assert_eq!(repr(named), "<capsule object \"tea.demo\">");
        assert_eq!(as_capsule(named), Some((0x1234, Some("tea.demo"))));

        let unnamed = capsule_new(0x5678, None);
        assert_eq!(repr(unnamed), "<capsule object NULL>");
        assert_eq!(as_capsule(unnamed), Some((0x5678, None)));
        assert!(as_capsule(NONE).is_none());
        assert!(as_capsule(str_from_bytes(b"x")).is_none());
    }

    #[test]
    fn module_semantics() {
        let module = module_value("errno".to_string());
        assert_eq!(type_name(module), "module");
        assert!(truthy(module));
        assert_eq!(to_string(module), "<module 'errno'>");
        assert_eq!(repr(module), "<module 'errno'>");
        assert_eq!(as_module(module).map(|state| state.name()), Some("errno"));

        // A module is not a class, instance, string or capsule.
        assert!(as_module(NONE).is_none());
        assert!(as_module(str_from_bytes(b"errno")).is_none());
        assert!(as_module(module_value("unittest".to_string())).is_some());
    }

    #[test]
    fn set_semantics() {
        let one = encode_int(1).unwrap();
        let two = encode_int(2).unwrap();
        let a = str_from_bytes(b"a");

        let empty = set_new(Vec::new());
        assert_eq!(type_name(empty), "set");
        assert!(!truthy(empty));
        assert_eq!(to_string(empty), "set()");
        assert_eq!(repr(empty), "set()");

        let s = set_new(vec![two, one, a]);
        assert!(truthy(s));
        assert_eq!(as_set(s), Some(&[two, one, a][..]));
        assert_eq!(to_string(s), "{2, 1, 'a'}");
        assert_eq!(repr(s), "{2, 1, 'a'}");
    }

    /// Allocates a BigInt payload directly, bypassing the tagged
    /// normalization that [`bigint_new`] performs for in-range values.
    fn heap_big(text: &str) -> i64 {
        let n: BigInt = text.parse().expect("big literal");
        alloc(KIND_BIGINT, ObjData::BigInt(n))
    }

    #[test]
    fn bigint_promotion_and_accessors() {
        // Values inside the tagged range keep the immediate representation.
        assert_eq!(bigint_new(BigInt::from(5)), encode_int(5).unwrap());
        assert_eq!(
            bigint_new(BigInt::from(MAX_INT)),
            encode_int(MAX_INT).unwrap()
        );

        // One past the tagged range becomes a heap payload.
        let promoted = bigint_new(BigInt::from(MAX_INT) + BigInt::from(1));
        assert!(is_bigint(promoted));
        assert!(!is_int(promoted));
        assert_eq!(as_integer(promoted), Some(MAX_INT + 1));
        assert_eq!(
            as_bigint(promoted),
            Some(&(BigInt::from(MAX_INT) + BigInt::from(1)))
        );
        assert_eq!(type_name(promoted), "int");
        assert_eq!(type_name_of(promoted), "int");
        assert_eq!(to_string(promoted), "1152921504606846976");
        assert_eq!(repr(promoted), "1152921504606846976");
        assert!(truthy(promoted));

        // BigInts beyond `i64` only expose the arbitrary-precision accessor.
        let huge = heap_big("123456789012345678901234567890");
        assert_eq!(as_integer(huge), None);
        assert!(as_bigint(huge).is_some());
        assert_eq!(as_bigint(encode_int(1).unwrap()), None);
        assert_eq!(
            to_bigint(huge),
            Some(
                "123456789012345678901234567890"
                    .parse::<BigInt>()
                    .expect("literal")
            )
        );
        assert_eq!(to_bigint(encode_int(7).unwrap()), Some(BigInt::from(7)));
        assert_eq!(to_bigint(float_new(1.5)), None);
    }

    #[test]
    fn bigint_parsing_repr_and_truthiness() {
        let huge = heap_big("123456789012345678901234567890");
        assert_eq!(to_string(huge), "123456789012345678901234567890");
        assert_eq!(repr(huge), "123456789012345678901234567890");

        let negative = heap_big("-123456789012345678901234567890");
        assert_eq!(to_string(negative), "-123456789012345678901234567890");
        assert_eq!(repr(negative), "-123456789012345678901234567890");
        assert!(truthy(negative));

        // Zero is falsy even as a heap payload; small payloads still decode.
        assert!(!truthy(heap_big("0")));
        assert_eq!(as_integer(heap_big("0")), Some(0));
        assert_eq!(as_integer(heap_big("-42")), Some(-42));

        // Printing a BigInt through the generic renderer stays decimal.
        assert_eq!(
            to_string(list_new(vec![huge])),
            "[123456789012345678901234567890]"
        );
    }

    #[test]
    fn bigint_hashing_matches_equal_tagged_ints() {
        // Equal values hash equally whether the payload is tagged or heap.
        for text in ["0", "7", "-42", "1152921504606846976"] {
            let heap = heap_big(text);
            let normalized = bigint_new(text.parse::<BigInt>().expect("literal"));
            assert_eq!(
                crate::container::key_hash(heap),
                crate::container::key_hash(normalized),
                "hash mismatch for {text}"
            );
        }
        // Independently allocated equal big values share one hash.
        let a = heap_big("123456789012345678901234567890");
        let b = heap_big("123456789012345678901234567890");
        assert_eq!(crate::container::key_hash(a), crate::container::key_hash(b));
    }

    #[test]
    fn bigint_exact_float_comparison() {
        let huge = heap_big("1267650600228229401496703205376"); // 2^100
        let n = as_bigint(huge).expect("bigint payload");
        assert_eq!(bigint_cmp_f64(n, 2f64.powi(100)), Some(Ordering::Equal));
        assert_eq!(bigint_cmp_f64(n, 2f64.powi(99)), Some(Ordering::Greater));
        assert_eq!(bigint_cmp_f64(n, 2f64.powi(101)), Some(Ordering::Less));
        assert_eq!(bigint_cmp_f64(n, f64::NAN), None);
        assert_eq!(bigint_cmp_f64(n, f64::INFINITY), Some(Ordering::Less));
        assert_eq!(
            bigint_cmp_f64(n, f64::NEG_INFINITY),
            Some(Ordering::Greater)
        );
    }

    #[test]
    fn bigint_literal_parsing_from_abi_buffer() {
        let text = b"987654321098765432109876543210";
        let parsed = bigint_from_ptr(text.as_ptr(), text.len());
        assert!(is_bigint(parsed));
        assert_eq!(to_string(parsed), "987654321098765432109876543210");

        // Tagged-range literals normalize to immediates.
        assert_eq!(bigint_from_ptr(b"42".as_ptr(), 2), encode_int(42).unwrap());
        let min = b"-1152921504606846976";
        assert_eq!(bigint_from_ptr(min.as_ptr(), min.len()), MIN_INT << 3);

        // Malformed text raises ValueError through the pending exception.
        crate::exc::init();
        let bad = b"12x";
        assert_eq!(bigint_from_ptr(bad.as_ptr(), bad.len()), NONE);
        assert_eq!(crate::exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
        assert_eq!(
            to_string(crate::exc::pending_value()),
            "invalid literal for int() with base 10: '12x'"
        );
        crate::exc::clear();
        assert_eq!(bigint_from_ptr(std::ptr::null(), 0), NONE);
        assert_eq!(crate::exc::pending_tag(), crate::exc::VALUE_ERROR as i64);
    }

    extern "C" fn tagged_repr_entry(_argv: *const i64) -> i64 {
        str_alloc("Tagged()".to_string())
    }

    extern "C" fn tagged_str_entry(_argv: *const i64) -> i64 {
        str_alloc("tagged".to_string())
    }

    extern "C" fn non_string_dunder_entry(_argv: *const i64) -> i64 {
        encode_int(42).unwrap_or(NONE)
    }

    /// CPython's `slot_tp_str`/`slot_tp_repr` reject a dunder result that is
    /// not a string with `TypeError("__str__ returned non-string (type X)")`
    /// instead of silently falling back to the default rendering.
    #[test]
    fn instance_dunders_reject_non_string_results() {
        crate::exc::init();
        let self_parameter = || ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        };
        let build = |name: &'static str| {
            let method = native_function_new("value_tests", name, usize::MAX);
            function_set_signature(method, vec![self_parameter()]);
            function_set_full_entry(method, non_string_dunder_entry as *const () as usize);
            method
        };
        let str_class = class_new(
            "BadStr".to_string(),
            NONE,
            vec![("__str__".to_string(), build("bad_str"))],
        );
        let instance = instance_new(str_class);
        assert_eq!(to_string(instance), "<BadStr object>");
        assert!(crate::exc::pending());
        assert_eq!(crate::exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            to_string(crate::exc::pending_value()),
            "__str__ returned non-string (type int)"
        );
        crate::exc::clear();

        let repr_class = class_new(
            "BadRepr".to_string(),
            NONE,
            vec![("__repr__".to_string(), build("bad_repr"))],
        );
        let instance = instance_new(repr_class);
        assert_eq!(repr(instance), "<BadRepr object>");
        assert!(crate::exc::pending());
        assert_eq!(crate::exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        assert_eq!(
            to_string(crate::exc::pending_value()),
            "__repr__ returned non-string (type int)"
        );
        crate::exc::clear();
    }

    /// A `classmethod` binds its owner through a `Partial`; the descriptor
    /// flag `abc.abstractclassmethod` sets on the wrapped function must be
    /// visible through that `Partial`, since `_py_abc` reads it from
    /// `getattr(Cls.method, "__isabstractmethod__")`.
    #[test]
    fn partial_forwards_the_abstract_flag_to_its_target() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let target = native_function_new("value_tests", "_abstract_target", usize::MAX);
        crate::modules::abc::mark_abstract(target);
        let owner = class_new("Owner".to_string(), NONE, Vec::new());
        let bound = partial_new(target, vec![owner]);
        assert_eq!(
            function_attribute(bound, "__isabstractmethod__"),
            Some(TRUE)
        );
        crate::exc::clear();
    }

    #[test]
    fn lock_at_fork_reinit_resets_the_ownership_state() {
        crate::exc::init();
        let lock = lock_new();
        let state = as_lock(lock).expect("lock object");
        assert!(state.acquire(true));
        assert!(state.locked());
        state.at_fork_reinit();
        assert!(!state.locked());
        assert!(state.acquire(false));
        assert!(state.release());
        assert!(!crate::exc::pending());
    }

    /// A native class method declared with a signature and a full-entry
    /// trampoline (the shape used by `functools._PlaceholderType.__repr__`) is
    /// only reachable through the shared binder: its qualified name has no
    /// module spec, so a plain positional call would raise `AttributeError`
    /// and render the default instance repr instead.
    #[test]
    fn instance_dunders_dispatch_through_declared_signatures() {
        crate::exc::init();
        let self_parameter = || ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        };
        let repr_method = native_function_new("value_tests", "_tagged_repr", usize::MAX);
        function_set_signature(repr_method, vec![self_parameter()]);
        function_set_full_entry(repr_method, tagged_repr_entry as *const () as usize);
        let str_method = native_function_new("value_tests", "_tagged_str", usize::MAX);
        function_set_signature(str_method, vec![self_parameter()]);
        function_set_full_entry(str_method, tagged_str_entry as *const () as usize);
        let class = class_new(
            "Tagged".to_string(),
            NONE,
            vec![
                ("__repr__".to_string(), repr_method),
                ("__str__".to_string(), str_method),
            ],
        );
        let instance = instance_new(class);

        assert_eq!(repr(instance), "Tagged()");
        assert_eq!(to_string(instance), "tagged");
        assert!(!crate::exc::pending(), "dunder dispatch raised");

        // Without class metadata the default instance rendering is unchanged.
        let bare = instance_new(class_new("Bare".to_string(), NONE, Vec::new()));
        assert_eq!(repr(bare), "<Bare object>");
        assert_eq!(to_string(bare), "<Bare object>");
        assert!(!crate::exc::pending());
    }

    /// Regression for the `namedtuple` stack overflow: a class with `object`
    /// in its MRO inherits `object.__str__`/`object.__repr__`, whose native
    /// bodies call `str(self)`/`repr(self)`. Dispatching them from the
    /// renderers re-entered the same class lookup forever. The renderers now
    /// apply CPython's slot behaviour (str delegates to repr; repr is the
    /// default `<Name object>`), while a user-defined dunder still wins.
    #[test]
    fn object_default_dunders_render_without_recursing() {
        crate::exc::init();
        let self_parameter = || ParamMeta {
            name: "self".to_string(),
            kind: ParamKind::Positional,
            default: None,
        };

        // An object whose `__str__` returns a str keeps that rendering.
        let str_method = native_function_new("value_tests", "_tagged_str", usize::MAX);
        function_set_signature(str_method, vec![self_parameter()]);
        function_set_full_entry(str_method, tagged_str_entry as *const () as usize);
        let str_class = class_new(
            "StrOnly".to_string(),
            object_class(),
            vec![("__str__".to_string(), str_method)],
        );
        let str_instance = instance_new(str_class);
        assert_eq!(to_string(str_instance), "tagged");
        assert_eq!(repr(str_instance), "<StrOnly object>");
        assert!(!crate::exc::pending(), "custom __str__ dispatch raised");

        // A class that only overrides `__repr__` gets it from `str()`: the
        // inherited `object.__str__` delegates to `type(self).__repr__`.
        // This is exactly the namedtuple slot arrangement.
        let repr_method = native_function_new("value_tests", "_tagged_repr", usize::MAX);
        function_set_signature(repr_method, vec![self_parameter()]);
        function_set_full_entry(repr_method, tagged_repr_entry as *const () as usize);
        let repr_class = class_new(
            "ReprOnly".to_string(),
            object_class(),
            vec![("__repr__".to_string(), repr_method)],
        );
        let repr_instance = instance_new(repr_class);
        assert_eq!(to_string(repr_instance), "Tagged()");
        assert_eq!(repr(repr_instance), "Tagged()");
        assert!(!crate::exc::pending(), "repr delegation raised");

        // A direct `object.__str__(x)` / `object.__repr__(x)` goes through the
        // native dispatch and must terminate with the same slot behaviour.
        let object_str = match class_lookup(object_class(), "__str__") {
            Some(ClassEntry::Method(_, function)) => function,
            _ => panic!("object.__str__ is not a class method"),
        };
        let direct = crate::core::builtins::call(object_str, 1, [repr_instance].as_ptr());
        assert_eq!(as_str(direct), Some("Tagged()"));
        assert!(!crate::exc::pending(), "object.__str__ raised");

        let object_repr = match class_lookup(object_class(), "__repr__") {
            Some(ClassEntry::Method(_, function)) => function,
            _ => panic!("object.__repr__ is not a class method"),
        };
        let direct = crate::core::builtins::call(object_repr, 1, [repr_instance].as_ptr());
        assert_eq!(as_str(direct), Some("<ReprOnly object>"));
        assert!(!crate::exc::pending(), "object.__repr__ raised");

        // Neither dunder: the universal default, not a recursion.
        let plain = instance_new(class_new("Plain".to_string(), object_class(), Vec::new()));
        assert_eq!(to_string(plain), "<Plain object>");
        assert_eq!(repr(plain), "<Plain object>");
        assert!(!crate::exc::pending(), "default rendering raised");
    }

    /// Regression: C3 must keep a later base before the implicit `object`
    /// ancestor even when an earlier base was recorded with an empty
    /// linearization (a native class built with no explicit bases, such as
    /// `unittest.TestCase`). Without `object` in that base's sequence the
    /// merge ordered `object` before the second base, so `object.__init__`
    /// shadowed the real initializer and `super().__init__` stopped there.
    #[test]
    fn c3_orders_later_bases_before_implicit_object() {
        crate::exc::init();
        let object = object_class();
        let init = native_function_new("value_tests", "_c3_native_init", usize::MAX);
        // `class Plain(object)` — explicit object base.
        let plain = class_new("PlainForC3".to_string(), object, Vec::new());
        // A native class with no explicit bases, like `unittest.TestCase`.
        let native = class_new(
            "NativeForC3".to_string(),
            NONE,
            vec![("__init__".to_string(), init)],
        );
        assert!(as_class(native)
            .map(|state| state.mro.is_empty())
            .unwrap_or(false));

        let combined = class_new_multi(
            "CombinedForC3".to_string(),
            vec![plain, native],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(
            class_mro(combined)[1..].to_vec(),
            vec![plain, native, object],
            "later base must precede the implicit object ancestor"
        );
        // Normal lookup reaches the second base's initializer, not object's.
        match class_lookup(combined, "__init__") {
            Some(ClassEntry::Method(_, function)) => assert_eq!(function, init),
            _ => panic!("__init__ did not resolve to the later base"),
        }
        // `super().__init__` from the first base continues into the second.
        match class_lookup_after(combined, plain, "__init__") {
            Some(ClassEntry::Method(_, function)) => assert_eq!(function, init),
            _ => panic!("super() did not continue to the next base"),
        }
    }

    extern "C" fn raising_repr_entry(_argv: *const i64) -> i64 {
        crate::exc::raise_with_message(crate::exc::TYPE_ERROR, "boom")
    }

    /// A raising `__repr__` is not silently cleared: the renderer returns its
    /// fallback text but leaves the exception pending so the caller reports it.
    #[test]
    fn instance_repr_keeps_a_raising_dunder_pending() {
        crate::exc::init();
        let repr_method = native_function_new("value_tests", "_raising_repr", usize::MAX);
        function_set_signature(
            repr_method,
            vec![ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::Positional,
                default: None,
            }],
        );
        function_set_full_entry(repr_method, raising_repr_entry as *const () as usize);
        let class = class_new(
            "Raising".to_string(),
            NONE,
            vec![("__repr__".to_string(), repr_method)],
        );
        let instance = instance_new(class);

        assert_eq!(repr(instance), "<Raising object>");
        assert_eq!(crate::exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        crate::exc::clear();
        assert!(!crate::exc::pending());
    }

    /// Regression for the GC-rooting bug: a scoped `root_values` marker taken
    /// before a native class is created must never release that class from the
    /// thread's permanent roots. The cache hit after the release and a forced
    /// collection must return the very same, still-live class object.
    #[test]
    fn native_class_cache_survives_scoped_release_and_collection() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        // Registers the calling thread so the permanent-root set is real.
        crate::heap::reset();
        let marker = crate::heap::root_values(&[]);
        let int_class = native_class("int");
        let str_class = native_class("str");
        assert!(crate::heap::is_registered_class_value(int_class));
        assert!(crate::heap::permanent_root_contains(int_class));
        crate::heap::release_roots(marker);
        assert!(crate::heap::permanent_root_contains(int_class));
        let _ = crate::heap::collect();
        assert_eq!(native_class("int"), int_class);
        assert_eq!(native_class("str"), str_class);
        assert_eq!(
            as_class(int_class).map(|state| state.name.as_str()),
            Some("int")
        );
        // Repeated hits re-root idempotently: the permanent set does not grow.
        let count = crate::heap::permanent_root_count();
        assert_eq!(native_class("int"), int_class);
        assert_eq!(crate::heap::permanent_root_count(), count);
    }

    /// A cache entry that no longer names a class object (the exact aliasing a
    /// stale root produced: `types.FunctionType` resolving to a string or a
    /// function) is rejected and rebuilt rather than returned.
    #[test]
    fn native_class_cache_rejects_aliased_entries() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        crate::heap::reset();
        let class = native_class("int");
        assert!(crate::heap::is_registered_class_value(class));
        let impostor = str_alloc("recycled".to_string());
        let impostor_root = crate::heap::root_values(&[impostor]);
        if crate::heap::is_shared() {
            lock_shared_type_classes().insert(
                "int".to_string(),
                CachedClass {
                    generation: crate::heap::generation(),
                    class: impostor,
                },
            );
        } else {
            TYPE_CLASS_CACHE.with(|cache| {
                cache.borrow_mut().insert(
                    "int".to_string(),
                    CachedClass {
                        generation: crate::heap::generation(),
                        class: impostor,
                    },
                )
            });
        }
        let rebuilt = native_class("int");
        assert_ne!(rebuilt, impostor);
        assert!(crate::heap::is_registered_class_value(rebuilt));
        assert_eq!(
            as_class(rebuilt).map(|state| state.name.as_str()),
            Some("int")
        );
        crate::heap::release_roots(impostor_root);
    }

    /// A new heap generation invalidates the cache even when the TLS entry
    /// survives (a reset that was not paired with `exc::init`): the old tagged
    /// value is never handed out against the new heap.
    #[test]
    fn native_class_cache_rejects_stale_generations() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        crate::heap::reset();
        let stale = native_class("int");
        assert!(crate::heap::is_registered_class_value(stale));
        crate::heap::reset();
        let fresh = native_class("int");
        assert!(crate::heap::is_registered_class_value(fresh));
        let entry = cached_type_class_entry("int").expect("rebuilt entry");
        assert_eq!(entry.generation, crate::heap::generation());
        assert_eq!(
            as_class(fresh).map(|state| state.name.as_str()),
            Some("int")
        );
    }

    /// A base-less class (`class C:`) has an empty linearization, but CPython
    /// still inherits the whole `object` surface, which `copy`/`copyreg`/
    /// `pickle` probe through `getattr`, including the constructor slots that
    /// the class-call default path recognises as `object.__init__`/`__new__`.
    #[test]
    fn base_less_classes_inherit_object_slots() {
        crate::exc::init();
        let class = class_new("BaseLess".to_string(), NONE, Vec::new());
        assert!(as_class(class)
            .map(|state| state.mro.is_empty())
            .unwrap_or(false));
        for name in [
            "__reduce_ex__",
            "__reduce__",
            "__getstate__",
            "__setattr__",
            "__getattribute__",
            "__delattr__",
            "__eq__",
            "__hash__",
        ] {
            assert!(class_lookup(class, name).is_some(), "missing {name}");
            assert_eq!(
                class_lookup_owner(class, name),
                Some(object_class()),
                "wrong owner for {name}"
            );
        }
        // The constructor slots are ordinary inherited attributes. They keep
        // pointing at the cached `object` wrappers so the class-call default
        // path recognises them as `object.__init__`/`object.__new__`.
        assert!(class_lookup(class, "__init__").is_some());
        assert!(class_lookup(class, "__new__").is_some());
        assert_eq!(class_lookup_owner(class, "__init__"), Some(object_class()));
        assert_eq!(class_lookup_owner(class, "__new__"), Some(object_class()));
        assert!(is_object_init(
            class_slot_function(class, "__init__").expect("inherited __init__")
        ));
        assert!(is_object_new(
            class_slot_function(class, "__new__").expect("inherited __new__")
        ));
        // `super()` after the base-less class still reaches `object`'s slots,
        // including the constructors.
        assert!(class_lookup_after(class, class, "__init__").is_some());
    }

    /// `property`, `enumerate` and `super` are real, subclassable types: their
    /// builtin spellings resolve to the cached native class.
    #[test]
    fn builtin_type_spellings_resolve_to_native_classes() {
        crate::exc::init();
        for builtin in [
            hydro_ir::Builtin::Property,
            hydro_ir::Builtin::Enumerate,
            hydro_ir::Builtin::Super,
        ] {
            let spelling = builtin_function_new(builtin);
            let class = native_class(builtin.name());
            assert_eq!(builtin_type_class(spelling), Some(class));
            assert_eq!(builtin_type_token(spelling), Some(builtin.name()));
            assert!(is_cached_type_class(class));
            assert_eq!(class_display_name(class), Some(builtin.name()));
        }
    }

    /// `type(x)` returns a real class for builtin values (`type([])` is the
    /// `list` class, not the builtin function spelling).
    #[test]
    fn type_reference_returns_cached_native_classes() {
        crate::exc::init();
        assert_eq!(type_reference(list_new(Vec::new())), native_class("list"));
        assert_eq!(
            type_reference(encode_int(1).expect("representable")),
            native_class("int")
        );
        assert_eq!(type_reference(str_from_bytes(b"x")), native_class("str"));
        assert_eq!(type_reference(dict_new(Vec::new())), native_class("dict"));
        let frozen = frozenset_from_set(set_new(vec![encode_int(1).unwrap()]));
        assert_eq!(type_reference(frozen), frozenset_class());
    }

    extern "C" fn test_getter_entry(_argv: *const i64) -> i64 {
        encode_int(1).expect("representable")
    }

    /// `class P(property)` constructs instances that hold the descriptor
    /// payload and still answer the descriptor surface.
    #[test]
    fn property_subclass_instances_hold_the_descriptor_payload() {
        crate::exc::init();
        let native = native_class("property");
        let subclass = class_new_multi(
            "PropertySub".to_string(),
            vec![native],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let getter = function_new(
            test_getter_entry as *const () as usize,
            1,
            "getter".to_string(),
        );
        let doc = str_from_bytes(b"getter doc");
        let args = [getter, NONE, NONE, doc];
        let instance = crate::core::builtins::call(subclass, args.len(), args.as_ptr());
        assert!(!crate::exc::pending());
        assert_eq!(instance_class_value(instance), Some(subclass));
        let state = as_descriptor(instance).expect("descriptor payload");
        assert_eq!(state.fget(), getter);
        assert_eq!(state.attr("__doc__"), Some(doc));
        assert_eq!(type_reference(instance), subclass);
    }

    /// `class MyEnum(enumerate)` constructs an iterator that yields
    /// `(index, item)` pairs and reduces to its state.
    #[test]
    fn enumerate_subclass_constructs_and_iterates() {
        crate::exc::init();
        let native = native_class("enumerate");
        let subclass = class_new_multi(
            "MyEnum".to_string(),
            vec![native],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let a = str_from_bytes(b"a");
        let b = str_from_bytes(b"b");
        let source = list_new(vec![a, b]);
        let args = [source];
        let instance = crate::core::builtins::call(subclass, 1, args.as_ptr());
        assert!(!crate::exc::pending(), "MyEnum(seq) raised");
        assert_eq!(instance_class_value(instance), Some(subclass));
        assert_eq!(crate::iter::iter_of(instance), instance);

        let pair = crate::iter::next_value(instance, NONE, false);
        assert!(!crate::exc::pending());
        let items = as_tuple(pair).expect("pair");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], encode_int(0).expect("representable"));
        assert!(crate::container::equals(items[1], a), "first item");
        let pair = crate::iter::next_value(instance, NONE, false);
        assert!(!crate::exc::pending());
        let items = as_tuple(pair).expect("pair");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], encode_int(1).expect("representable"));
        assert!(crate::container::equals(items[1], b), "second item");
        let value = crate::iter::next_value(instance, NONE, false);
        assert_eq!(value, NONE);
        assert_eq!(
            crate::exc::pending_tag(),
            i64::from(crate::exc::STOP_ITERATION)
        );
        crate::exc::clear();

        // The reduce tuple rebuilds the same subclass with the state.
        let reduce = class_method(subclass, "__reduce__").expect("__reduce__");
        let reduced = crate::core::builtins::call(reduce, 1, [instance].as_ptr());
        let Some(items) = as_tuple(reduced) else {
            panic!("reduce did not return a tuple");
        };
        assert_eq!(items[0], subclass);
        assert!(as_tuple(items[1]).is_some());
        assert!(!crate::exc::pending());
    }

    /// `class mysuper(super)` constructs an instance that behaves as the super
    /// proxy it wraps while `type(x)` stays the subclass.
    #[test]
    fn super_subclass_constructs_a_proxy() {
        crate::exc::init();
        let base = class_new("SuperBase".to_string(), NONE, Vec::new());
        let child = class_new_multi(
            "SuperChild".to_string(),
            vec![base],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let receiver = instance_new(child);
        let native = native_class("super");
        let subclass = class_new_multi(
            "mysuper".to_string(),
            vec![native],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let args = [child, receiver];
        let proxy = crate::core::builtins::call(subclass, args.len(), args.as_ptr());
        assert!(!crate::exc::pending(), "mysuper(C, obj) raised");
        assert_eq!(instance_class_value(proxy), Some(subclass));
        let state = as_super(proxy).expect("super payload");
        assert_eq!(state.class, child);
        assert_eq!(state.object, receiver);
        assert_eq!(type_reference(proxy), subclass);
    }

    /// `super.__init__(sp, int, 0)` accepts the builtin type spelling and a
    /// scalar second operand, because CPython's `supercheck` uses
    /// `Py_TYPE(obj)` (`test_super`'s `test_super_init_leaks`).
    #[test]
    fn super_init_accepts_builtin_type_spelling_and_scalar_objects() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let native = native_class("super");
        let subclass = class_new_multi(
            "mysuper".to_string(),
            vec![native],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let receiver = instance_new(subclass);
        let spelling = builtin_function_new(hydro_ir::Builtin::Int);
        let zero = encode_int(0).expect("representable");
        let slots = [receiver, spelling, zero];
        let root = crate::heap::root_values(&slots);
        let result = super_init_entry(slots.as_ptr());
        crate::heap::release_roots(root);
        assert_eq!(result, NONE);
        assert!(!crate::exc::pending());
        let state = as_super(receiver).expect("super payload");
        assert_eq!(state.class, native_class("int"));
        assert_eq!(state.object, zero);

        // The wrong type operand keeps CPython's argument-1 wording.
        crate::exc::init();
        let bad = [receiver, encode_int(42).expect("representable"), zero];
        let root = crate::heap::root_values(&bad);
        assert_eq!(super_init_entry(bad.as_ptr()), NONE);
        crate::heap::release_roots(root);
        assert_eq!(crate::exc::pending_tag(), i64::from(crate::exc::TYPE_ERROR));
        let message = exception_data(crate::exc::pending_value())
            .map(crate::exc::exception_message)
            .unwrap_or_default();
        assert!(
            message.contains("super() argument 1 must be a type"),
            "{message}"
        );
        crate::exc::clear();
    }

    /// `del obj.__dict__` detaches the managed mapping while keeping reserved
    /// runtime entries; the next access materialises a fresh empty mapping.
    #[test]
    fn instance_delete_dict_detaches_and_rematerialises_empty() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let class = class_new("DictOwner".to_string(), NONE, Vec::new());
        let instance = instance_new(class);
        let one = encode_int(1).expect("representable");
        let two = encode_int(2).expect("representable");
        instance_setattr(instance, "x".to_string(), one);
        instance_setattr(instance, "\u{0}reserved".to_string(), two);
        let mapping = instance_dict(instance).expect("live dict");
        let _mapping_root = crate::heap::root_values(&[mapping]);
        assert_eq!(instance_attr(instance, "x"), Some(one));

        assert!(instance_delete_dict(instance));
        assert_eq!(instance_attr(instance, "x"), None);
        assert_eq!(instance_attr(instance, "\u{0}reserved"), Some(two));

        let fresh = instance_dict(instance).expect("fresh dict");
        assert_ne!(fresh, mapping);
        assert!(as_dict(fresh).is_some_and(<[(i64, i64)]>::is_empty));
        assert!(!instance_delete_dict(NONE));
    }

    /// A class statement publishes its frozen body in one order that both the
    /// metaclass namespace and `Cls.__dict__` share: the attributes the body
    /// evaluated, then the method names it did not already carry.
    #[test]
    fn class_definition_order_is_shared_by_namespace_and_dict() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let method = native_function_new("value_tests", "_ordered_method", 1);
        let b = encode_int(2).expect("representable");
        let a = encode_int(1).expect("representable");
        let class = class_new_multi(
            "Ordered".to_string(),
            Vec::new(),
            NONE,
            vec![("m".to_string(), method, MethodKind::Normal)],
            vec![("b".to_string(), b), ("a".to_string(), a)],
        );
        assert!(!crate::exc::pending());
        let names: Vec<String> = class_namespace(class)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["b", "a", "m"]);
        let state = as_class(class).expect("class value");
        assert_eq!(state.definition_order, ["b", "a", "m"]);
    }

    /// `class mysuper(super)` passes the builtin spelling of `super` to class
    /// creation; the allocator resolves it to the cached native class before
    /// validating the bases.
    #[test]
    fn create_class_normalizes_a_builtin_base_spelling() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let spelling = builtin_function_new(hydro_ir::Builtin::Super);
        let class = create_class(
            "mysuper".to_string(),
            vec![spelling],
            NONE,
            Vec::new(),
            Vec::new(),
            false,
            false,
            &[],
        );
        assert!(!crate::exc::pending());
        let state = as_class(class).expect("class value");
        assert_eq!(state.bases.first().copied(), Some(native_class("super")));
    }

    /// CPython's `object` ordering slots exist and answer `NotImplemented`,
    /// leaving the decision to the reflected operand.
    #[test]
    fn object_ordering_slots_return_not_implemented() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let object = object_class();
        for name in ["__lt__", "__le__", "__gt__", "__ge__"] {
            let function = match class_lookup(object, name) {
                Some(ClassEntry::Method(_, function)) => function,
                _ => panic!("object.{name} is not a method"),
            };
            let args = [instance_new(object), instance_new(object)];
            let result = crate::core::builtins::call(function, args.len(), args.as_ptr());
            assert_eq!(result, NOT_IMPLEMENTED, "object.{name}");
            assert!(!crate::exc::pending(), "object.{name} raised");
        }
    }

    /// The module body's generated wrapper is not a lexically enclosing Python
    /// function, so a module-level `def`/`class` reports its bare name while a
    /// definition inside a real function keeps the `<locals>` chain.
    #[test]
    fn module_scope_does_not_qualify_definitions() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let module = function_new(
            object_ordering_not_implemented_entry as *const () as usize,
            0,
            "<module>".to_string(),
        );
        {
            let _scope = enter_call_scope(module).expect("module wrapper executes");
            assert_eq!(definition_qualname("global_function"), None);
            assert_eq!(class_definition_scope(), None);
        }
        let outer = function_new(
            object_ordering_not_implemented_entry as *const () as usize,
            0,
            "outer".to_string(),
        );
        {
            let _scope = enter_call_scope(outer).expect("function wrapper executes");
            assert_eq!(
                definition_qualname("inner"),
                Some("outer.<locals>.inner".to_string())
            );
        }
    }

    /// A classmethod binding is a partial over the method target; a native
    /// target gets the bound class spelling while a Python function keeps the
    /// class-qualified name the class statement installed.
    #[test]
    fn partial_qualname_uses_the_bound_receiver() {
        let _guard = crate::heap::heap_reset_test_guard();
        crate::exc::init();
        let class = class_new("dict".to_string(), NONE, Vec::new());
        let native = native_function_new("value_tests", "fromkeys", 1);
        let bound = partial_new(native, vec![class]);
        assert_eq!(function_qualname(bound), "dict.fromkeys");
        let python = function_new(
            object_ordering_not_implemented_entry as *const () as usize,
            1,
            "make".to_string(),
        );
        let bound = partial_new(python, vec![class]);
        assert_eq!(function_qualname(bound), "make");
    }
}
