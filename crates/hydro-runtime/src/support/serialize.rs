//! Hydro-owned binary serialization used by `pickle` and `multiprocessing.Queue`.
//!
//! This is *not* CPython's pickle format. It is a small, bounds-checked
//! encoding of the runtime's values with a magic header and a version byte:
//!
//! ```text
//! "HYD1" <version: u8> <value>
//! ```
//!
//! Supported values: `None`, `True`/`False`, tagged integers and
//! arbitrary-precision heap integers (`BigInt`), floats, strings, bytes,
//! lists, tuples, dicts, sets, ranges, slices, generated function values and
//! user instances reconstructed through `__reduce__`.
//! Function values are restored from their wrapper address, so they are only
//! meaningful in the same process (or an address-space copy created by
//! `fork`).
//!
//! The `spawn` mode of [`encode`]/[`decode`] targets a fresh process instead:
//! functions carry their name and arity and are resolved through the runtime
//! registry ([`crate::spawn`]), and `multiprocessing.Queue` objects carry
//! their inherited descriptors. Native functions and other native objects
//! stay unsupported in both modes.
//!
//! Encoding tracks repeated heap objects (lists, dicts, sets and instances
//! rebuilt from `__reduce__`) in a memo, so an object reachable twice is
//! written once and restored with the same identity. This is what makes
//! `pickle.dumps((iter(seq), seq))` share `seq` between the iterator's target
//! and the tuple element, and it also makes cyclic containers encodable.
//! Nesting is still depth-limited for acyclic new objects. Decoding never
//! panics on malformed input and reports [`PickleError::Corrupt`] instead.
//! Containers are built incrementally (and their memo slots registered before
//! their contents) so partially decoded values stay reachable for the
//! conservative collector and back-references resolve. The memo adds tags
//! ([`TAG_MEMO`], [`TAG_MEMO_REF`]) without changing any existing object
//! encoding, so streams written before the memo existed still decode.

use std::collections::HashMap;

use num_bigint::Sign;

use crate::value::{self, FunctionBody, NONE};

/// Magic bytes at the start of every encoded payload.
const MAGIC: &[u8; 4] = b"HYD1";
/// Current format version.
const VERSION: u8 = 1;
/// Maximum container nesting accepted by both directions.
const MAX_DEPTH: usize = 128;
/// Upper bound for a single string/function-name length.
const MAX_NAME: usize = u32::MAX as usize;

// Value tags.
const TAG_NONE: u8 = 0;
const TAG_FALSE: u8 = 1;
const TAG_TRUE: u8 = 2;
const TAG_INT: u8 = 3;
const TAG_FLOAT: u8 = 4;
const TAG_STR: u8 = 5;
const TAG_LIST: u8 = 6;
const TAG_TUPLE: u8 = 7;
const TAG_DICT: u8 = 8;
const TAG_SET: u8 = 9;
const TAG_RANGE: u8 = 10;
const TAG_FUNCTION: u8 = 11;
/// Function by name (spawn mode only).
const TAG_FUNCTION_NAME: u8 = 12;
/// `multiprocessing.Queue` descriptors (spawn mode only).
const TAG_MP_QUEUE: u8 = 13;
/// Immutable bytes payload (`u32` length + raw bytes).
const TAG_BYTES: u8 = 14;
/// Arbitrary-precision `int` (heap `BigInt`): sign byte (`0` non-negative,
/// `1` negative), `u32` magnitude byte count, big-endian magnitude bytes.
const TAG_BIGINT: u8 = 15;
/// A non-primitive instance rebuilt from `__reduce__`: defining module and
/// qualified class name, constructor arguments, and optional state.
const TAG_REDUCED: u8 = 16;
/// A `slice` value: start, stop and step, each encoded recursively so `None`
/// and arbitrary bound objects round-trip.
const TAG_SLICE: u8 = 17;
/// A runtime iterator: flags (`from_callable`, `exhausted`), the mutation
/// kind, the position, the tracked length and the target, encoded
/// recursively. Capturing the runtime state instead of CPython's
/// `__reduce__` shape keeps every iterator kind (container, legacy sequence,
/// callable and the lazy combinators) round-trippable through one tag.
const TAG_ITER: u8 = 18;
/// Largest iterator mutation kind this format restores.
///
/// Must cover every lazy native iterator kind, including
/// `core::iter::TRACK_REVERSED_SEQUENCE` (21); decoding reuses the recorded
/// kind, position and target, so a `reversed(range(...))` or
/// `reversed(sequence)` iterator resumes lazily after a pickle round-trip
/// without materialising its members.
const MAX_ITER_KIND: u32 = 21;
/// A `super(type, obj)` proxy: the starting class and the receiver, each
/// encoded recursively. CPython pickles supers through
/// `super.__reduce__`/`__getstate__`; the runtime stores exactly those two
/// values, so the native tag is equivalent and independent of the hooks.
const TAG_SUPER: u8 = 19;
/// Memo definition: `u32` slot followed by the ordinary tag and payload of a
/// memoized heap object. Slots are assigned in first-visit order, so the
/// decoder can register a container shell before decoding its contents.
const TAG_MEMO: u8 = 20;
/// Back-reference to a previously defined memo slot (`u32` index).
/// Streams without this tag (and without [`TAG_MEMO`]) still decode.
const TAG_MEMO_REF: u8 = 21;
/// A `TAG_REDUCED` instance whose reduction used CPython's new-object form
/// (`__reconstructor__`/`__newobj__`): the decoder allocates the instance
/// without running `__init__`, then applies the state.
const TAG_REDUCED_NEW: u8 = 22;
/// A plain user instance encoded by class reference (`__module__` /
/// `__qualname__`) and state (the `__getstate__` result, or the instance
/// dictionary). The decoder allocates through the class without running
/// `__init__` and applies the state, the same shape the default
/// `object.__reduce__` produces but without consulting the reduction hooks.
const TAG_INSTANCE: u8 = 23;
/// A `range` whose bounds do not fit `i64`: the three bounds follow as
/// ordinary values (`TAG_INT` or `TAG_BIGINT`). Old streams keep using
/// [`TAG_RANGE`] for representable ranges, so adding this tag does not change
/// the decoding of previously written payloads.
const TAG_BIGRANGE: u8 = 24;
/// A class object by reference: defining module and qualified name as two
/// length-prefixed strings, CPython's `save_global` form. Classes have no
/// value encoding of their own; resolving the reference through the module
/// registry preserves identity and keeps the payload importable across
/// processes. Old streams never contain this tag, so decoding them is
/// unchanged.
const TAG_CLASS: u8 = 25;
const ITER_FROM_CALLABLE: u8 = 1;
const ITER_EXHAUSTED: u8 = 2;

/// Reason a value could not be serialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickleError {
    /// The value contains a type the format cannot represent.
    Unsupported(&'static str),
    /// Container nesting exceeded [`MAX_DEPTH`]. Repeated objects and cycles
    /// are carried by the memo, so only genuinely new nesting counts.
    TooDeep,
    /// The input is malformed or truncated.
    Corrupt,
}

impl PickleError {
    /// Message used by `pickle.dumps`.
    pub(crate) fn dumps_message(self) -> String {
        match self {
            PickleError::Unsupported(ty) => format!("cannot pickle '{ty}' object"),
            PickleError::TooDeep => "maximum pickle recursion depth exceeded".to_string(),
            PickleError::Corrupt => "invalid pickle data".to_string(),
        }
    }

    /// Message used by `pickle.loads` and queue decoding.
    pub(crate) fn loads_message(self) -> String {
        match self {
            PickleError::Unsupported(ty) => format!("cannot unpickle '{ty}' object"),
            PickleError::TooDeep => "maximum pickle recursion depth exceeded".to_string(),
            PickleError::Corrupt => "invalid pickle data".to_string(),
        }
    }
}

// Encoding

/// Encodes `value` (the body only, with magic and version prefix).
///
/// `spawn` selects the transport used by the `spawn` start method: functions
/// are written by name and `multiprocessing.Queue` descriptors are included.
/// The default pickle/queue mode rejects both native forms.
pub(crate) fn encode(value: i64, spawn: bool) -> Result<Vec<u8>, PickleError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    let mut memo = HashMap::new();
    encode_value(value, 0, spawn, &mut memo, &mut out)?;
    Ok(out)
}

/// Starts a memo definition for `value` at the next slot.
///
/// The slot precedes the object's ordinary payload (the existing tags are
/// unchanged), so a back-reference inside that payload resolves to the shell
/// the decoder has already registered. Objects that are not memoized (tuples,
/// slices, iterators, supers, functions and primitives) keep their old
/// encoding and their old size.
fn memo_define(
    value: i64,
    memo: &mut HashMap<i64, u32>,
    out: &mut Vec<u8>,
) -> Result<(), PickleError> {
    let Ok(slot) = u32::try_from(memo.len()) else {
        return Err(PickleError::Unsupported("container"));
    };
    memo.insert(value, slot);
    out.push(TAG_MEMO);
    out.extend_from_slice(&slot.to_le_bytes());
    Ok(())
}

fn write_len(out: &mut Vec<u8>, len: usize) -> Result<(), PickleError> {
    let Ok(len) = u32::try_from(len) else {
        return Err(PickleError::Unsupported("container"));
    };
    out.extend_from_slice(&len.to_le_bytes());
    Ok(())
}

fn encode_value(
    value: i64,
    depth: usize,
    spawn: bool,
    memo: &mut HashMap<i64, u32>,
    out: &mut Vec<u8>,
) -> Result<(), PickleError> {
    if value == NONE {
        out.push(TAG_NONE);
        return Ok(());
    }
    if value == value::FALSE {
        out.push(TAG_FALSE);
        return Ok(());
    }
    if value == value::TRUE {
        out.push(TAG_TRUE);
        return Ok(());
    }
    if let Some(number) = value::as_integer(value) {
        out.push(TAG_INT);
        out.extend_from_slice(&number.to_le_bytes());
        return Ok(());
    }
    if let Some(number) = value::as_bigint(value) {
        let (sign, magnitude) = number.to_bytes_be();
        if sign == Sign::NoSign {
            // Zero is always a tagged int; `as_integer` above normally wins.
            out.push(TAG_INT);
            out.extend_from_slice(&0i64.to_le_bytes());
            return Ok(());
        }
        out.push(TAG_BIGINT);
        out.push(u8::from(sign == Sign::Minus));
        let Ok(len) = u32::try_from(magnitude.len()) else {
            return Err(PickleError::Unsupported("int"));
        };
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&magnitude);
        return Ok(());
    }
    if let Some(number) = value::as_float(value) {
        out.push(TAG_FLOAT);
        out.extend_from_slice(&number.to_bits().to_le_bytes());
        return Ok(());
    }
    if let Some(text) = value::as_str(value) {
        if text.len() > MAX_NAME {
            return Err(PickleError::Unsupported("str"));
        }
        out.push(TAG_STR);
        write_len(out, text.len())?;
        out.extend_from_slice(text.as_bytes());
        return Ok(());
    }
    if let Some(bytes) = value::as_bytes(value) {
        out.push(TAG_BYTES);
        write_len(out, bytes.len())?;
        out.extend_from_slice(bytes);
        return Ok(());
    }
    // Only genuinely memoized heap objects are in the table, so a hit is a
    // shared reference (including a cycle back to an enclosing container).
    if let Some(&slot) = memo.get(&value) {
        out.push(TAG_MEMO_REF);
        out.extend_from_slice(&slot.to_le_bytes());
        return Ok(());
    }
    if depth >= MAX_DEPTH {
        return Err(PickleError::TooDeep);
    }
    if let Some(items) = value::as_list(value) {
        memo_define(value, memo, out)?;
        out.push(TAG_LIST);
        write_len(out, items.len())?;
        for &item in items {
            encode_value(item, depth + 1, spawn, memo, out)?;
        }
        return Ok(());
    }
    if let Some(items) = value::as_tuple(value) {
        out.push(TAG_TUPLE);
        write_len(out, items.len())?;
        for &item in items {
            encode_value(item, depth + 1, spawn, memo, out)?;
        }
        return Ok(());
    }
    if let Some(items) = value::as_set(value) {
        memo_define(value, memo, out)?;
        out.push(TAG_SET);
        write_len(out, items.len())?;
        for &item in items {
            encode_value(item, depth + 1, spawn, memo, out)?;
        }
        return Ok(());
    }
    if let Some(pairs) = value::as_dict(value) {
        memo_define(value, memo, out)?;
        out.push(TAG_DICT);
        write_len(out, pairs.len())?;
        for &(key, item) in pairs {
            encode_value(key, depth + 1, spawn, memo, out)?;
            encode_value(item, depth + 1, spawn, memo, out)?;
        }
        return Ok(());
    }
    if let Some((start, stop, step)) = value::as_range(value) {
        out.push(TAG_RANGE);
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&stop.to_le_bytes());
        out.extend_from_slice(&step.to_le_bytes());
        return Ok(());
    }
    // A range whose bounds exceed `i64` (`range(2**65, 2**65 + 2)`) keeps its
    // exact bounds as ordinary integer values.
    if let Some(bounds) = value::range_bounds(value) {
        out.push(TAG_BIGRANGE);
        let start = value::bigint_new(bounds.start());
        let stop = value::bigint_new(bounds.stop());
        let step = value::bigint_new(bounds.step());
        let roots = crate::heap::root_values(&[start, stop, step]);
        let result = (|| -> Result<(), PickleError> {
            encode_value(start, depth + 1, spawn, memo, out)?;
            encode_value(stop, depth + 1, spawn, memo, out)?;
            encode_value(step, depth + 1, spawn, memo, out)?;
            Ok(())
        })();
        crate::heap::release_roots(roots);
        return result;
    }
    // Iterators keep the position they reached, so an unpickled iterator
    // resumes where the original stopped (`pickle.dumps(iter(range(10)))` and
    // the legacy sequence iterator both round-trip).
    if let Some(state) = value::as_iter(value) {
        let Ok(mutation_kind) = u32::try_from(state.mutation_kind) else {
            return Err(PickleError::Unsupported("iterator"));
        };
        let Ok(index) = u64::try_from(state.index) else {
            return Err(PickleError::Unsupported("iterator"));
        };
        let Ok(expected_len) = u64::try_from(state.expected_len) else {
            return Err(PickleError::Unsupported("iterator"));
        };
        let mut flags = 0u8;
        if state.from_callable {
            flags |= ITER_FROM_CALLABLE;
        }
        if state.exhausted {
            flags |= ITER_EXHAUSTED;
        }
        out.push(TAG_ITER);
        out.push(flags);
        out.extend_from_slice(&mutation_kind.to_le_bytes());
        out.extend_from_slice(&index.to_le_bytes());
        out.extend_from_slice(&expected_len.to_le_bytes());
        return encode_value(state.target, depth + 1, spawn, memo, out);
    }
    // `super(type, obj)` reconstructs from its two slots. The class is a
    // reference (module + qualified name), exactly how CPython pickles
    // classes, because a class object has no value encoding of its own.
    if let Some(state) = value::as_super(value) {
        let class = state.class;
        let module =
            qualified_class_part(class, "__module__", 10).unwrap_or_else(|| "builtins".to_string());
        let Some(qualname) = qualified_class_part(class, "__qualname__", 12)
            .or_else(|| value::class_display_name(class).map(str::to_owned))
        else {
            return Err(PickleError::Unsupported("super"));
        };
        if module.len() > MAX_NAME || qualname.len() > MAX_NAME {
            return Err(PickleError::Unsupported("super"));
        }
        out.push(TAG_SUPER);
        write_len(out, module.len())?;
        out.extend_from_slice(module.as_bytes());
        write_len(out, qualname.len())?;
        out.extend_from_slice(qualname.as_bytes());
        return encode_value(state.object, depth + 1, spawn, memo, out);
    }
    // A `slice` is an ordinary instance of the cached native class, but a
    // primitive value in CPython's data model. Encoding its three bound
    // objects keeps the payload independent of `__reduce__` (which a native
    // class need not define) and of the mutable attribute table.
    if let Some(instance) = value::as_instance(value) {
        if crate::core::globals::registry_get("builtins.slice") == Some(instance.class) {
            let start = value::instance_attr(value, "start").unwrap_or(NONE);
            let stop = value::instance_attr(value, "stop").unwrap_or(NONE);
            let step = value::instance_attr(value, "step").unwrap_or(NONE);
            out.push(TAG_SLICE);
            let roots = crate::heap::root_values(&[start, stop, step]);
            let result = (|| -> Result<(), PickleError> {
                encode_value(start, depth + 1, spawn, memo, out)?;
                encode_value(stop, depth + 1, spawn, memo, out)?;
                encode_value(step, depth + 1, spawn, memo, out)?;
                Ok(())
            })();
            crate::heap::release_roots(roots);
            return result;
        }
    }
    // Classes are written by reference (CPython's `save_global`): the
    // defining module and qualified name resolve back to the same class.
    // Builtin type spellings (`int`, `str`, ...) are function values in the
    // runtime, so `builtin_type_class` maps them to the class they name and
    // the helper writes the `builtins.<name>` reference. Validation happens
    // while dumping, matching CPython's `PicklingError` for local classes,
    // unimportable modules and names bound to another object.
    if value::as_class(value).is_some() || value::builtin_type_class(value).is_some() {
        let (module, qualname) = match crate::modules::pickle::class_reference(value) {
            Ok(reference) => reference,
            // The helper raised CPython's exact `PicklingError`; propagate the
            // failure while leaving that exception pending for `pickle_error`.
            Err(_raised) => return Err(PickleError::Unsupported("class")),
        };
        if module.len() > MAX_NAME || qualname.len() > MAX_NAME {
            return Err(PickleError::Unsupported("class"));
        }
        out.push(TAG_CLASS);
        write_len(out, module.len())?;
        out.extend_from_slice(module.as_bytes());
        write_len(out, qualname.len())?;
        out.extend_from_slice(qualname.as_bytes());
        return Ok(());
    }
    if let Some(function) = value::as_function(value) {
        let wrapper = match &function.body {
            FunctionBody::Wrapper { entry, captures } => {
                if !captures.is_empty() {
                    return Err(PickleError::Unsupported("function"));
                }
                *entry
            }
            // Native module functions and builtins have no name entry in the
            // registry and no address that is stable across serialization
            // boundaries.
            FunctionBody::Native { .. } | FunctionBody::Builtin(_) => {
                return Err(PickleError::Unsupported("function"));
            }
            // Derived callables (getters, partials, identity decorators) have
            // no registry entry to reconstruct them from.
            FunctionBody::AttributeGetter { .. }
            | FunctionBody::ItemGetter { .. }
            | FunctionBody::MethodCaller { .. }
            | FunctionBody::Partial { .. }
            | FunctionBody::BoundMethod { .. }
            | FunctionBody::ContextFunction { .. }
            | FunctionBody::Host { .. }
            | FunctionBody::Hna { .. }
            | FunctionBody::Identity
            | FunctionBody::Exec { .. } => {
                return Err(PickleError::Unsupported("function"));
            }
        };
        let Ok(arity) = u32::try_from(function.arity) else {
            return Err(PickleError::Unsupported("function"));
        };
        let name = function.name.as_str();
        if name.len() > MAX_NAME {
            return Err(PickleError::Unsupported("function"));
        }
        if spawn {
            out.push(TAG_FUNCTION_NAME);
            write_len(out, name.len())?;
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&arity.to_le_bytes());
            return Ok(());
        }
        out.push(TAG_FUNCTION);
        out.extend_from_slice(&(wrapper as u64).to_le_bytes());
        out.extend_from_slice(&arity.to_le_bytes());
        write_len(out, name.len())?;
        out.extend_from_slice(name.as_bytes());
        return Ok(());
    }
    if spawn {
        if let Some(queue) = value::as_mp_queue(value) {
            out.push(TAG_MP_QUEUE);
            out.extend_from_slice(&queue.read_fd.to_le_bytes());
            out.extend_from_slice(&queue.write_fd.to_le_bytes());
            return Ok(());
        }
    }
    // User instances participate through `__reduce__`, the same protocol
    // CPython's pickler consults. Multiprocessing's spawn transport keeps its
    // narrower value set; only `pickle.dumps` takes this route.
    if !spawn && value::as_instance(value).is_some() {
        if let Some(reduced) = reduced_instance_parts(value) {
            let roots = crate::heap::root_values(&[reduced.args, reduced.state]);
            let result = (|| -> Result<(), PickleError> {
                memo_define(value, memo, out)?;
                out.push(if reduced.new_object {
                    TAG_REDUCED_NEW
                } else {
                    TAG_REDUCED
                });
                write_len(out, reduced.module.len())?;
                out.extend_from_slice(reduced.module.as_bytes());
                write_len(out, reduced.qualname.len())?;
                out.extend_from_slice(reduced.qualname.as_bytes());
                encode_value(reduced.args, depth + 1, spawn, memo, out)?;
                encode_value(reduced.state, depth + 1, spawn, memo, out)?;
                Ok(())
            })();
            crate::heap::release_roots(roots);
            return result;
        }
        // Fallback for a class whose `__reduce__` is missing or returns a
        // shape this transport does not understand: a plain instance is fully
        // described by its class reference plus its pickled state.
        if let Some(parts) = direct_instance_parts(value) {
            let roots = crate::heap::root_values(std::slice::from_ref(&parts.state));
            let result = (|| -> Result<(), PickleError> {
                memo_define(value, memo, out)?;
                out.push(TAG_INSTANCE);
                write_len(out, parts.module.len())?;
                out.extend_from_slice(parts.module.as_bytes());
                write_len(out, parts.qualname.len())?;
                out.extend_from_slice(parts.qualname.as_bytes());
                encode_value(parts.state, depth + 1, spawn, memo, out)
            })();
            crate::heap::release_roots(roots);
            return result;
        }
    }
    Err(PickleError::Unsupported(value::type_name(value)))
}

/// The parts of an instance reconstructed through `__reduce__`.
struct ReducedInstanceParts {
    module: String,
    qualname: String,
    args: i64,
    state: i64,
    /// True for CPython's `__reconstructor__`/`__newobj__` form, where the
    /// instance is allocated without calling `__init__`.
    new_object: bool,
}

/// Calls `value.__reduce__()` and normalizes the two/three-item form this
/// transport understands.
///
/// The first element may be the class itself (reconstruct with
/// `class(*args)`, the form a user `__reduce__` returns) or the runtime's
/// `__reconstructor__`/`__newobj__` helper (the form the default
/// `object.__reduce__` returns, whose argument tuple starts with the class).
/// The latter maps to [`TAG_REDUCED_NEW`] so the decoder allocates the
/// instance without running `__init__`, exactly like CPython.
fn reduced_instance_parts(value: i64) -> Option<ReducedInstanceParts> {
    let reduce = crate::core::methods::getattr(value, b"__reduce__".as_ptr(), 10);
    if crate::exc::pending() {
        crate::exc::clear();
        return None;
    }
    if reduce == NONE || value::as_function(reduce).is_none() {
        return None;
    }
    let reduced = crate::core::builtins::call(reduce, 0, std::ptr::null());
    if crate::exc::pending() {
        crate::exc::clear();
        return None;
    }
    let roots = crate::heap::root_values(std::slice::from_ref(&reduced));
    let parts = (|| {
        let items = value::as_tuple(reduced)?;
        if items.len() < 2 {
            return None;
        }
        let raw_args = items[1];
        let arguments = value::as_tuple(raw_args)?;
        let (class, args, new_object) = if value::as_class(items[0]).is_some() {
            (items[0], raw_args, false)
        } else {
            let callable = value::as_function(items[0])?;
            let (class, new_args) = match callable.name.as_str() {
                // `__reconstructor__(cls, base, state)` only carries the class
                // for reconstruction; the other slots are protocol-0 details.
                "__reconstructor__" => (*arguments.first()?, Vec::new()),
                // `__newobj__(cls, *newargs)` carries the arguments intended
                // for `cls.__new__`, not for `cls.__init__`.
                "__newobj__" => {
                    let (&class, rest) = arguments.split_first()?;
                    (class, rest.to_vec())
                }
                _ => return None,
            };
            value::as_class(class)?;
            (class, value::tuple_new(new_args), true)
        };
        let state = items.get(2).copied().unwrap_or(NONE);
        let module =
            qualified_class_part(class, "__module__", 10).unwrap_or_else(|| "builtins".to_string());
        let qualname = qualified_class_part(class, "__qualname__", 12)
            .or_else(|| value::class_display_name(class).map(str::to_owned))?;
        Some(ReducedInstanceParts {
            module,
            qualname,
            args,
            state,
            new_object,
        })
    })();
    crate::heap::release_roots(roots);
    parts
}

/// The parts of a plain instance encoded without its reduction hooks.
struct DirectInstanceParts {
    module: String,
    qualname: String,
    state: i64,
}

/// Resolves the class reference and state of a plain instance.
///
/// The class is named by `__module__`/`__qualname__` exactly like the
/// `TAG_SUPER` class reference, so the decoder resolves it through the
/// module's namespace. The state is `__getstate__()` (the default object hook
/// reports the non-empty instance dictionary) or the live instance dictionary
/// when the class has no such hook.
fn direct_instance_parts(value: i64) -> Option<DirectInstanceParts> {
    let class = value::instance_class_value(value)?;
    let module =
        qualified_class_part(class, "__module__", 10).unwrap_or_else(|| "builtins".to_string());
    let qualname = qualified_class_part(class, "__qualname__", 12)
        .or_else(|| value::class_display_name(class).map(str::to_owned))?;
    if module.len() > MAX_NAME || qualname.len() > MAX_NAME {
        return None;
    }
    let state = direct_instance_state(value)?;
    Some(DirectInstanceParts {
        module,
        qualname,
        state,
    })
}

/// The state CPython's default pickling stores for `value`.
fn direct_instance_state(value: i64) -> Option<i64> {
    let state = crate::core::methods::getattr(value, b"__getstate__".as_ptr(), 12);
    if crate::exc::pending() {
        let missing = crate::exc::pending_tag() == crate::exc::ATTRIBUTE_ERROR as i64;
        crate::exc::clear();
        if !missing {
            return None;
        }
        // A class whose linearization lacks `object` has no default hook;
        // its instance dictionary is the state.
        return value::instance_dict(value).or(Some(NONE));
    }
    if state == NONE {
        // An explicit `__getstate__ = None` disables the state.
        return Some(NONE);
    }
    value::as_function(state)?;
    let function = state;
    let state = crate::core::builtins::call(function, 0, std::ptr::null());
    if crate::exc::pending() {
        crate::exc::clear();
        return None;
    }
    Some(state)
}

/// Reads a string-valued class attribute (`__module__`, `__qualname__`).
fn qualified_class_part(class: i64, name: &str, len: usize) -> Option<String> {
    let part = crate::core::methods::getattr(class, name.as_ptr(), len);
    if crate::exc::pending() {
        crate::exc::clear();
        return None;
    }
    value::as_str(part).map(str::to_owned)
}

// Decoding

/// Bounds-checked little-endian reader.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], PickleError> {
        let end = self.pos.checked_add(len).ok_or(PickleError::Corrupt)?;
        if end > self.data.len() {
            return Err(PickleError::Corrupt);
        }
        let bytes = &self.data[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, PickleError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, PickleError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, PickleError> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn i64(&mut self) -> Result<i64, PickleError> {
        Ok(self.u64()? as i64)
    }

    fn f64(&mut self) -> Result<f64, PickleError> {
        Ok(f64::from_bits(self.u64()?))
    }

    fn string(&mut self) -> Result<String, PickleError> {
        let len = self.u32()? as usize;
        if len > self.remaining() {
            return Err(PickleError::Corrupt);
        }
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| PickleError::Corrupt)
    }
}

/// Decodes a payload produced by [`encode`].
pub(crate) fn decode(data: &[u8], spawn: bool) -> Result<i64, PickleError> {
    let mut reader = Reader::new(data);
    let magic = reader.take(MAGIC.len())?;
    if magic != MAGIC.as_slice() {
        return Err(PickleError::Corrupt);
    }
    if reader.u8()? != VERSION {
        return Err(PickleError::Corrupt);
    }
    // Memo entries and the value being assembled live only in Rust locals,
    // which the conservative collector cannot see; root the whole decode
    // region so a collection triggered by a constructor (`__reduce__` call)
    // cannot reclaim an object already referenced by a back-reference.
    let roots = crate::heap::root_values(&[]);
    let mut memo = Vec::new();
    let result = (|| -> Result<i64, PickleError> {
        let value = decode_value(&mut reader, 0, spawn, &mut memo)?;
        if reader.remaining() != 0 {
            return Err(PickleError::Corrupt);
        }
        Ok(value)
    })();
    crate::heap::release_roots(roots);
    result
}

fn decode_value(
    reader: &mut Reader<'_>,
    depth: usize,
    spawn: bool,
    memo: &mut Vec<i64>,
) -> Result<i64, PickleError> {
    match reader.u8()? {
        TAG_NONE => Ok(NONE),
        TAG_FALSE => Ok(value::FALSE),
        TAG_TRUE => Ok(value::TRUE),
        TAG_INT => {
            let number = reader.i64()?;
            value::encode_int(number).ok_or(PickleError::Corrupt)
        }
        TAG_BIGINT => {
            let sign = match reader.u8()? {
                0 => Sign::Plus,
                1 => Sign::Minus,
                _ => return Err(PickleError::Corrupt),
            };
            let len = reader.u32()? as usize;
            if len == 0 || len > reader.remaining() {
                return Err(PickleError::Corrupt);
            }
            let magnitude = reader.take(len)?;
            // Reject non-canonical magnitudes (leading zero), including zero,
            // which is always transported as a tagged int.
            if magnitude[0] == 0 {
                return Err(PickleError::Corrupt);
            }
            let number = num_bigint::BigInt::from_bytes_be(sign, magnitude);
            Ok(value::bigint_new(number))
        }
        TAG_FLOAT => Ok(value::float_new(reader.f64()?)),
        TAG_STR => {
            let text = reader.string()?;
            Ok(value::str_alloc(text))
        }
        TAG_BYTES => {
            let len = reader.u32()? as usize;
            if len > reader.remaining() {
                return Err(PickleError::Corrupt);
            }
            Ok(value::bytes_from_slice(reader.take(len)?))
        }
        TAG_LIST => {
            if depth >= MAX_DEPTH {
                return Err(PickleError::TooDeep);
            }
            let count = reader.u32()?;
            let list = value::list_new(Vec::new());
            for _ in 0..count {
                let item = decode_value(reader, depth + 1, spawn, memo)?;
                if let Some(mut items) = value::list_items_mut(list) {
                    items.push(item);
                    crate::heap::write_barrier_edge(list, item);
                }
            }
            Ok(list)
        }
        TAG_TUPLE => {
            let temp = read_into_list(reader, depth, spawn, memo)?;
            let items = value::as_list(temp)
                .map(|items| items.to_vec())
                .unwrap_or_default();
            Ok(value::tuple_new(items))
        }
        TAG_SET => {
            if depth >= MAX_DEPTH {
                return Err(PickleError::TooDeep);
            }
            let count = reader.u32()?;
            let set = value::set_new(Vec::new());
            for _ in 0..count {
                let item = decode_value(reader, depth + 1, spawn, memo)?;
                if let Some(mut items) = value::set_items_mut(set) {
                    items.push(item);
                    crate::heap::write_barrier_edge(set, item);
                }
            }
            Ok(set)
        }
        TAG_DICT => {
            if depth >= MAX_DEPTH {
                return Err(PickleError::TooDeep);
            }
            let count = reader.u32()?;
            let dict = value::dict_new(Vec::new());
            for _ in 0..count {
                let key = decode_value(reader, depth + 1, spawn, memo)?;
                let item = decode_value(reader, depth + 1, spawn, memo)?;
                if let Some(mut pairs) = value::dict_pairs_mut(dict) {
                    crate::container::dict_insert_barrier(dict, &mut pairs, key, item);
                }
            }
            Ok(dict)
        }
        TAG_RANGE => {
            let start = reader.i64()?;
            let stop = reader.i64()?;
            let step = reader.i64()?;
            Ok(value::range_new(start, stop, step))
        }
        TAG_BIGRANGE => {
            let start = decode_value(reader, depth + 1, spawn, memo)?;
            let stop = decode_value(reader, depth + 1, spawn, memo)?;
            let step = decode_value(reader, depth + 1, spawn, memo)?;
            // `range_new` validates the arguments and picks the exact payload;
            // the bounds were written as integers, so only a corrupt stream can
            // make it raise (that error then becomes an invalid pickle).
            let range = crate::core::builtins::range_new(start, stop, step);
            if crate::exc::pending() {
                crate::exc::clear();
                return Err(PickleError::Corrupt);
            }
            Ok(range)
        }
        TAG_SLICE => {
            let start = decode_value(reader, depth + 1, spawn, memo)?;
            let stop = decode_value(reader, depth + 1, spawn, memo)?;
            let step = decode_value(reader, depth + 1, spawn, memo)?;
            // `slice_new` allocates the instance and its attribute table, so
            // the decoded bounds must stay reachable until it returns.
            let roots = crate::heap::root_values(&[start, stop, step]);
            let slice = crate::core::builtins::slice_new(&[start, stop, step]);
            crate::heap::release_roots(roots);
            Ok(slice)
        }
        TAG_ITER => {
            let flags = reader.u8()?;
            let mutation_kind = reader.u32()?;
            let index = reader.u64()?;
            let expected_len = reader.u64()?;
            if mutation_kind > MAX_ITER_KIND {
                return Err(PickleError::Corrupt);
            }
            let Ok(index) = usize::try_from(index) else {
                return Err(PickleError::Corrupt);
            };
            let Ok(expected_len) = usize::try_from(expected_len) else {
                return Err(PickleError::Corrupt);
            };
            let target = decode_value(reader, depth + 1, spawn, memo)?;
            Ok(crate::iter::restore(
                target,
                index,
                flags & ITER_FROM_CALLABLE != 0,
                flags & ITER_EXHAUSTED != 0,
                mutation_kind as usize,
                expected_len,
            ))
        }
        TAG_SUPER => {
            let module_name = reader.string()?;
            let qualname = reader.string()?;
            let object = decode_value(reader, depth + 1, spawn, memo)?;
            let module_value = value::str_alloc(module_name);
            let roots = crate::heap::root_values(&[module_value, object]);
            let module = crate::modules::builtins::import_from_core(&[module_value]);
            if crate::exc::pending() {
                crate::heap::release_roots(roots);
                return Err(PickleError::Unsupported("class"));
            }
            let Some(class) = resolve_qualified(module, &qualname) else {
                crate::heap::release_roots(roots);
                return Err(PickleError::Corrupt);
            };
            // `super_new` allocates the proxy; keep both slots reachable.
            let proxy = value::super_new(class, object);
            crate::heap::release_roots(roots);
            Ok(proxy)
        }
        TAG_CLASS => {
            let module_name = reader.string()?;
            let qualname = reader.string()?;
            // The resolver imports the module and walks the qualified name
            // through the live registry, so the reference resolves to the
            // registered class object (identity preserved). On failure it
            // leaves CPython's `ModuleNotFoundError`/`AttributeError` pending;
            // `pickle_error` keeps that specific exception and its wording.
            match crate::modules::pickle::resolve_class_reference(&module_name, &qualname) {
                Ok(class) => Ok(class),
                Err(_raised) => Err(PickleError::Unsupported("class")),
            }
        }
        TAG_FUNCTION => {
            if spawn {
                // Wrapper addresses from another process are meaningless.
                return Err(PickleError::Corrupt);
            }
            let wrapper = reader.u64()? as usize;
            let arity = reader.u32()? as usize;
            let name = reader.string()?;
            if wrapper == 0 {
                return Err(PickleError::Corrupt);
            }
            Ok(value::function_new(wrapper, arity, name))
        }
        TAG_FUNCTION_NAME => {
            if !spawn {
                return Err(PickleError::Corrupt);
            }
            let name = reader.string()?;
            let arity = reader.u32()? as usize;
            let Some((wrapper, registered)) = crate::spawn::lookup(&name) else {
                return Err(PickleError::Unsupported("function"));
            };
            if wrapper == 0 || registered != arity {
                return Err(PickleError::Corrupt);
            }
            Ok(value::function_new(wrapper, arity, name))
        }
        TAG_REDUCED => decode_reduced(reader, depth, spawn, memo, None, false),
        TAG_REDUCED_NEW => decode_reduced(reader, depth, spawn, memo, None, true),
        TAG_INSTANCE => decode_instance(reader, depth, spawn, memo, None),
        TAG_MEMO => decode_memo(reader, depth, spawn, memo),
        TAG_MEMO_REF => {
            let slot = reader.u32()? as usize;
            memo.get(slot).copied().ok_or(PickleError::Corrupt)
        }
        TAG_MP_QUEUE => {
            if !spawn {
                return Err(PickleError::Corrupt);
            }
            let read_fd = i32::try_from(reader.u32()?).map_err(|_| PickleError::Corrupt)?;
            let write_fd = i32::try_from(reader.u32()?).map_err(|_| PickleError::Corrupt)?;
            if read_fd < 0 || write_fd < 0 {
                return Err(PickleError::Corrupt);
            }
            Ok(value::mp_queue_from_fds(read_fd, write_fd))
        }
        _ => Err(PickleError::Corrupt),
    }
}

/// Decodes a memo definition: register the object's shell before its
/// contents, so self-references (cycles) and later duplicates resolve to the
/// same heap value.
fn decode_memo(
    reader: &mut Reader<'_>,
    depth: usize,
    spawn: bool,
    memo: &mut Vec<i64>,
) -> Result<i64, PickleError> {
    let slot = reader.u32()? as usize;
    if slot != memo.len() {
        return Err(PickleError::Corrupt);
    }
    match reader.u8()? {
        TAG_LIST => {
            if depth >= MAX_DEPTH {
                return Err(PickleError::TooDeep);
            }
            let count = reader.u32()?;
            let list = value::list_new(Vec::new());
            memo.push(list);
            crate::heap::push_scoped_root(list);
            for _ in 0..count {
                let item = decode_value(reader, depth + 1, spawn, memo)?;
                if let Some(mut items) = value::list_items_mut(list) {
                    items.push(item);
                    crate::heap::write_barrier_edge(list, item);
                }
            }
            Ok(list)
        }
        TAG_SET => {
            if depth >= MAX_DEPTH {
                return Err(PickleError::TooDeep);
            }
            let count = reader.u32()?;
            let set = value::set_new(Vec::new());
            memo.push(set);
            crate::heap::push_scoped_root(set);
            for _ in 0..count {
                let item = decode_value(reader, depth + 1, spawn, memo)?;
                if let Some(mut items) = value::set_items_mut(set) {
                    items.push(item);
                    crate::heap::write_barrier_edge(set, item);
                }
            }
            Ok(set)
        }
        TAG_DICT => {
            if depth >= MAX_DEPTH {
                return Err(PickleError::TooDeep);
            }
            let count = reader.u32()?;
            let dict = value::dict_new(Vec::new());
            memo.push(dict);
            crate::heap::push_scoped_root(dict);
            for _ in 0..count {
                let key = decode_value(reader, depth + 1, spawn, memo)?;
                let item = decode_value(reader, depth + 1, spawn, memo)?;
                if let Some(mut pairs) = value::dict_pairs_mut(dict) {
                    crate::container::dict_insert_barrier(dict, &mut pairs, key, item);
                }
            }
            Ok(dict)
        }
        TAG_REDUCED => decode_reduced(reader, depth, spawn, memo, Some(slot), false),
        TAG_REDUCED_NEW => decode_reduced(reader, depth, spawn, memo, Some(slot), true),
        TAG_INSTANCE => decode_instance(reader, depth, spawn, memo, Some(slot)),
        _ => Err(PickleError::Corrupt),
    }
}

/// Decodes a `TAG_REDUCED`/`TAG_REDUCED_NEW` instance. With `slot`, the
/// instance was announced by a memo definition; its slot is reserved before
/// the constructor arguments and filled before the state, so state
/// back-references to the instance resolve.
fn decode_reduced(
    reader: &mut Reader<'_>,
    depth: usize,
    spawn: bool,
    memo: &mut Vec<i64>,
    slot: Option<usize>,
    new_object: bool,
) -> Result<i64, PickleError> {
    if spawn {
        return Err(PickleError::Corrupt);
    }
    let module_name = reader.string()?;
    let qualname = reader.string()?;
    if let Some(slot) = slot {
        if slot != memo.len() {
            return Err(PickleError::Corrupt);
        }
        // Reserved in first-visit order, mirroring the encoder; arguments may
        // allocate further slots before the instance itself exists.
        memo.push(NONE);
    }
    let args = decode_value(reader, depth + 1, spawn, memo)?;
    let module_value = value::str_alloc(module_name);
    let module_roots = crate::heap::root_values(&[module_value, args]);
    let module = crate::modules::builtins::import_from_core(&[module_value]);
    if crate::exc::pending() {
        crate::heap::release_roots(module_roots);
        return Err(PickleError::Unsupported("class"));
    }
    let Some(class) = resolve_qualified(module, &qualname) else {
        crate::heap::release_roots(module_roots);
        return Err(PickleError::Corrupt);
    };
    let Some(items) = value::as_tuple(args) else {
        crate::heap::release_roots(module_roots);
        return Err(PickleError::Corrupt);
    };
    // `__reconstructor__`/`__newobj__` allocate through `__new__` (no
    // `__init__`); a user `__reduce__` tuple calls the class itself.
    let new_function = if new_object && !items.is_empty() {
        let function = crate::core::methods::getattr(class, b"__new__".as_ptr(), 7);
        if crate::exc::pending() {
            crate::heap::release_roots(module_roots);
            return Err(PickleError::Unsupported("class"));
        }
        function
    } else {
        NONE
    };
    let call_roots = crate::heap::root_values(&[args, class, new_function]);
    let instance = if new_object {
        if items.is_empty() {
            value::instance_new(class)
        } else {
            let mut call_args = Vec::with_capacity(items.len() + 1);
            call_args.push(class);
            call_args.extend_from_slice(items);
            crate::core::builtins::call(new_function, call_args.len(), call_args.as_ptr())
        }
    } else {
        crate::core::builtins::call(class, items.len(), items.as_ptr())
    };
    if crate::exc::pending() {
        crate::heap::release_roots(call_roots);
        crate::heap::release_roots(module_roots);
        return Err(PickleError::Unsupported("class"));
    }
    if let Some(slot) = slot {
        memo[slot] = instance;
    }
    // Drop the class/argument roots before rooting the instance: markers are
    // LIFO, so a later release must not truncate the instance's own root. It
    // stays reachable through the memo (and this scoped root) while the state
    // decodes, including a state back-reference to itself.
    crate::heap::release_roots(call_roots);
    crate::heap::release_roots(module_roots);
    crate::heap::push_scoped_root(instance);
    let state = decode_value(reader, depth + 1, spawn, memo)?;
    if state != NONE {
        if let Some(pairs) = value::as_dict(state) {
            for &(key, item) in pairs {
                if let Some(name) = value::as_str(key) {
                    value::instance_setattr(instance, name.to_string(), item);
                }
            }
        }
    }
    Ok(instance)
}

/// Decodes a `TAG_INSTANCE` plain instance: resolve the class reference,
/// allocate without running `__init__`, reserve the memo slot (state may
/// back-reference the instance), then apply the decoded state.
fn decode_instance(
    reader: &mut Reader<'_>,
    depth: usize,
    spawn: bool,
    memo: &mut Vec<i64>,
    slot: Option<usize>,
) -> Result<i64, PickleError> {
    if spawn {
        return Err(PickleError::Corrupt);
    }
    let module_name = reader.string()?;
    let qualname = reader.string()?;
    let module_value = value::str_alloc(module_name);
    let module_roots = crate::heap::root_values(&[module_value]);
    let module = crate::modules::builtins::import_from_core(&[module_value]);
    if crate::exc::pending() {
        crate::heap::release_roots(module_roots);
        return Err(PickleError::Unsupported("class"));
    }
    let Some(class) = resolve_qualified(module, &qualname) else {
        crate::heap::release_roots(module_roots);
        return Err(PickleError::Corrupt);
    };
    let instance = value::instance_new(class);
    if let Some(slot) = slot {
        if slot != memo.len() {
            crate::heap::release_roots(module_roots);
            return Err(PickleError::Corrupt);
        }
        memo.push(instance);
    }
    // Drop the module reference before rooting the instance: markers are LIFO,
    // so a later release must not truncate the instance's own root.
    crate::heap::release_roots(module_roots);
    crate::heap::push_scoped_root(instance);
    let state = decode_value(reader, depth + 1, spawn, memo)?;
    apply_instance_state(instance, state)?;
    Ok(instance)
}

/// Applies a decoded plain-instance state: a user `__setstate__` wins, then
/// CPython's default dictionary update (and the `(dict, slots)` tuple shape).
fn apply_instance_state(instance: i64, state: i64) -> Result<(), PickleError> {
    if state == NONE {
        return Ok(());
    }
    let setstate = crate::core::methods::getattr(instance, b"__setstate__".as_ptr(), 12);
    if crate::exc::pending() {
        crate::exc::clear();
    } else if setstate != NONE {
        let roots = crate::heap::root_values(std::slice::from_ref(&state));
        let args = [state];
        let _ = crate::core::builtins::call(setstate, 1, args.as_ptr());
        crate::heap::release_roots(roots);
        if crate::exc::pending() {
            crate::exc::clear();
            return Err(PickleError::Unsupported("instance state"));
        }
        return Ok(());
    }
    if apply_state_mapping(instance, state) {
        return Ok(());
    }
    // The default reduction stores `(instance_dict, slot_dict)` when the class
    // declares `__slots__`; both halves restore through attribute assignment.
    if let Some(items) = value::as_tuple(state) {
        if items.len() == 2 {
            apply_state_mapping(instance, items[0]);
            apply_state_mapping(instance, items[1]);
        }
    }
    Ok(())
}

/// Writes every string-keyed pair of a state dictionary onto `instance`.
fn apply_state_mapping(instance: i64, state: i64) -> bool {
    let Some(pairs) = value::as_dict(state) else {
        return false;
    };
    for &(key, item) in pairs {
        if let Some(name) = value::as_str(key) {
            value::instance_setattr(instance, name.to_string(), item);
        }
    }
    true
}

/// Resolves a dotted `__qualname__` below an already imported module/class.
fn resolve_qualified(mut value: i64, qualname: &str) -> Option<i64> {
    for part in qualname.split('.') {
        value = crate::core::methods::getattr(value, part.as_ptr(), part.len());
        if crate::exc::pending() {
            crate::exc::clear();
            return None;
        }
    }
    Some(value)
}

fn read_into_list(
    reader: &mut Reader<'_>,
    depth: usize,
    spawn: bool,
    memo: &mut Vec<i64>,
) -> Result<i64, PickleError> {
    if depth >= MAX_DEPTH {
        return Err(PickleError::TooDeep);
    }
    let count = reader.u32()?;
    let list = value::list_new(Vec::new());
    for _ in 0..count {
        let item = decode_value(reader, depth + 1, spawn, memo)?;
        if let Some(mut items) = value::list_items_mut(list) {
            items.push(item);
            crate::heap::write_barrier_edge(list, item);
        }
    }
    Ok(list)
}

// Hex transport (`pickle.dumps` returns the hex text as bytes)

/// Lowercase hex encoding.
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes a hex string; `None` for an odd length or a non-hex character.
pub(crate) fn from_hex(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        out.push((high << 4) | low);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(value: i64) {
        let bytes = encode(value, false).expect("encodable");
        let decoded = decode(&bytes, false).expect("valid payload");
        assert_eq!(crate::value::repr(decoded), crate::value::repr(value));
    }

    #[test]
    fn scalars_and_containers_roundtrip() {
        crate::exc::init();
        roundtrip(NONE);
        roundtrip(value::TRUE);
        roundtrip(value::encode_int(-42).unwrap());
        roundtrip(value::float_new(1.5));
        roundtrip(value::str_alloc("héllo".to_string()));
        roundtrip(value::range_new(1, 9, 2));
        let nested = value::dict_new(vec![
            (
                value::str_alloc("k".into()),
                value::list_new(vec![value::TRUE, value::encode_int(7).unwrap()]),
            ),
            (value::encode_int(1).unwrap(), value::tuple_new(Vec::new())),
        ]);
        roundtrip(nested);
    }

    #[test]
    fn slices_roundtrip_by_bounds() {
        crate::exc::init();
        let slice = crate::core::builtins::slice_new(&[
            value::encode_int(1).unwrap(),
            value::encode_int(9).unwrap(),
            value::encode_int(2).unwrap(),
        ]);
        let bytes = encode(slice, false).expect("encodable");
        assert_eq!(bytes[5], TAG_SLICE);
        let decoded = decode(&bytes, false).expect("valid payload");
        assert_ne!(decoded, slice, "decoding must build a fresh slice");
        for name in ["start", "stop", "step"] {
            assert_eq!(
                value::instance_attr(decoded, name),
                value::instance_attr(slice, name),
                "slice.{name}"
            );
        }
        // An omitted bound encodes as `None` and stays omitted.
        let open = crate::core::builtins::slice_new(&[value::encode_int(3).unwrap()]);
        roundtrip(open);
    }

    fn bigint(text: &str) -> i64 {
        value::bigint_new(value::parse_decimal_int(text).expect("valid integer literal"))
    }

    #[test]
    fn bigints_roundtrip_exactly() {
        crate::exc::init();
        // 2**100 and its negation exercise values far beyond `i64`.
        let positive = bigint("1267650600228229401496703205376");
        let negative = bigint("-1267650600228229401496703205376");
        for original in [positive, negative] {
            let bytes = encode(original, false).expect("encodable");
            let decoded = decode(&bytes, false).expect("valid payload");
            assert_eq!(value::repr(decoded), value::repr(original));
            assert!(value::as_bigint(decoded).is_some());
        }
        assert_eq!(value::repr(positive), "1267650600228229401496703205376");
        assert_eq!(value::repr(negative), "-1267650600228229401496703205376");
    }

    #[test]
    fn bigints_roundtrip_inside_containers() {
        crate::exc::init();
        let big = bigint("1267650600228229401496703205376");
        let negative = bigint("-18446744073709551617"); // -(2**64 + 1)
        let inner = value::tuple_new(vec![value::encode_int(3).unwrap(), big, negative]);
        let mapping = value::dict_new(vec![
            (value::str_alloc("big".into()), big),
            (negative, inner),
        ]);
        let list = value::list_new(vec![mapping, value::set_new(vec![big, negative])]);
        for spawn in [false, true] {
            let bytes = encode(list, spawn).expect("encodable");
            let decoded = decode(&bytes, spawn).expect("valid payload");
            assert_eq!(value::repr(decoded), value::repr(list));
        }
    }

    #[test]
    fn bigints_that_fit_stay_tagged_ints() {
        crate::exc::init();
        let tagged = value::encode_int(7).unwrap();
        let bytes = encode(tagged, false).expect("encodable");
        assert_eq!(bytes[5], TAG_INT);
        let decoded = decode(&bytes, false).expect("valid payload");
        assert_eq!(decoded, tagged);
        assert!(value::as_bigint(decoded).is_none());

        // A canonical small BigInt payload normalizes back to the tagged form.
        let payload = b"HYD1\x01\x0f\x01\x01\x00\x00\x00\x2a";
        let decoded = decode(payload, false).expect("valid payload");
        assert_eq!(decoded, value::encode_int(-42).unwrap());
        assert!(value::as_bigint(decoded).is_none());
    }

    #[test]
    fn malformed_bigints_are_rejected() {
        crate::exc::init();
        for payload in [
            // Declared magnitude larger than the remaining bytes.
            b"HYD1\x01\x0f\x00\x02\x00\x00\x00\x01".as_slice(),
            // Empty magnitude.
            b"HYD1\x01\x0f\x00\x00\x00\x00\x00".as_slice(),
            // Oversized magnitude length.
            b"HYD1\x01\x0f\x00\xff\xff\xff\xff".as_slice(),
            // Unknown sign byte.
            b"HYD1\x01\x0f\x02\x01\x00\x00\x00\x01".as_slice(),
            // Leading zero (non-canonical magnitude).
            b"HYD1\x01\x0f\x00\x02\x00\x00\x00\x00\x05".as_slice(),
            // Zero magnitude is always transported as a tagged int.
            b"HYD1\x01\x0f\x00\x01\x00\x00\x00\x00".as_slice(),
            // Trailing bytes after a valid value.
            b"HYD1\x01\x0f\x00\x01\x00\x00\x00\x01\x00".as_slice(),
        ] {
            assert_eq!(decode(payload, false), Err(PickleError::Corrupt));
        }
    }

    #[test]
    fn malformed_payloads_are_rejected() {
        assert_eq!(decode(b"nope", false), Err(PickleError::Corrupt));
        assert_eq!(decode(b"HYD1\x01", false), Err(PickleError::Corrupt));
        assert_eq!(
            decode(b"HYD1\x01\x05\xff\xff\xff\xff", false),
            Err(PickleError::Corrupt)
        );
        assert_eq!(
            decode(b"HYD1\x01\x03\x01", false),
            Err(PickleError::Corrupt)
        );
    }

    #[test]
    fn spawn_function_is_encoded_by_name() {
        let _guard = crate::spawn::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::spawn::reset();
        let function = value::function_new(0x1234, 2, "worker".to_string());
        let bytes = encode(function, true).expect("encodable");
        // Address-based decoders must not accept a name-only function.
        assert_eq!(decode(&bytes, false), Err(PickleError::Corrupt));

        crate::spawn::register("worker", 0x5678, 2);
        let decoded = decode(&bytes, true).expect("registered function");
        let decoded = value::as_function(decoded).expect("function value");
        match &decoded.body {
            crate::value::FunctionBody::Wrapper { entry, .. } => assert_eq!(*entry, 0x5678),
            crate::value::FunctionBody::Native { .. } | crate::value::FunctionBody::Builtin(_) => {
                panic!("expected a wrapper")
            }
            crate::value::FunctionBody::AttributeGetter { .. }
            | crate::value::FunctionBody::ItemGetter { .. }
            | crate::value::FunctionBody::MethodCaller { .. }
            | crate::value::FunctionBody::Partial { .. }
            | crate::value::FunctionBody::BoundMethod { .. }
            | crate::value::FunctionBody::ContextFunction { .. }
            | crate::value::FunctionBody::Host { .. }
            | crate::value::FunctionBody::Hna { .. }
            | crate::value::FunctionBody::Identity
            | crate::value::FunctionBody::Exec { .. } => panic!("expected a wrapper"),
        }
        assert_eq!(decoded.arity, 2);
        assert_eq!(decoded.name, "worker");
        crate::spawn::reset();
    }

    #[test]
    fn spawn_unregistered_function_is_rejected() {
        let _guard = crate::spawn::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::spawn::reset();
        let function = value::function_new(0x1234, 0, "missing".to_string());
        let bytes = encode(function, true).expect("encodable");
        assert_eq!(
            decode(&bytes, true),
            Err(PickleError::Unsupported("function"))
        );
    }

    #[test]
    fn spawn_mode_carries_queue_descriptors() {
        let queue = crate::process::new_queue(5).expect("socketpair");
        let original = value::as_mp_queue(queue).expect("queue value");
        let bytes = encode(queue, true).expect("encodable");
        let decoded = decode(&bytes, true).expect("valid payload");
        let decoded = value::as_mp_queue(decoded).expect("queue value");
        assert_eq!(decoded.read_fd, original.read_fd);
        assert_eq!(decoded.write_fd, original.write_fd);
        assert_eq!(decoded.maxsize, 0);
        // Normal pickle mode still rejects native queue objects.
        assert_eq!(encode(queue, false), Err(PickleError::Unsupported("Queue")));
    }

    #[test]
    fn iterators_roundtrip_with_their_position() {
        crate::exc::init();
        let items = value::list_new(vec![
            value::encode_int(10).unwrap(),
            value::encode_int(20).unwrap(),
            value::encode_int(30).unwrap(),
        ]);
        let iterator = crate::iter::iter_of(items);
        let mut out = value::NONE;
        assert_eq!(crate::iter::iter_next(iterator, &mut out), 1);
        assert_eq!(value::as_integer(out), Some(10));

        let bytes = encode(iterator, false).expect("iterator is encodable");
        assert!(bytes.contains(&TAG_ITER));
        let decoded = decode(&bytes, false).expect("valid payload");
        let mut remaining = Vec::new();
        loop {
            let mut item = value::NONE;
            if crate::iter::iter_next(decoded, &mut item) == 0 {
                break;
            }
            remaining.push(value::as_integer(item));
        }
        assert_eq!(remaining, vec![Some(20), Some(30)]);
        assert!(!crate::exc::pending());
    }

    #[test]
    fn exhausted_and_legacy_iterators_roundtrip() {
        crate::exc::init();
        // An exhausted iterator stays exhausted after unpickling.
        let items = value::list_new(vec![value::encode_int(1).unwrap()]);
        let iterator = crate::iter::iter_of(items);
        let mut out = value::NONE;
        assert_eq!(crate::iter::iter_next(iterator, &mut out), 1);
        assert_eq!(crate::iter::iter_next(iterator, &mut out), 0);
        let bytes = encode(iterator, false).expect("encodable");
        let decoded = decode(&bytes, false).expect("valid payload");
        let mut out = value::NONE;
        assert_eq!(crate::iter::iter_next(decoded, &mut out), 0);

        // A legacy sequence iterator keeps its mutation kind and position.
        let restored = crate::iter::restore(items, 1, false, false, 6, 0);
        let bytes = encode(restored, false).expect("encodable");
        let decoded = decode(&bytes, false).expect("valid payload");
        let state = value::as_iter(decoded).expect("iterator");
        assert_eq!(state.mutation_kind, 6);
        assert_eq!(state.index, 1);
        assert!(!state.exhausted);
    }

    #[test]
    fn memoized_containers_keep_shared_identity() {
        crate::exc::init();
        let shared_list = value::list_new(vec![value::encode_int(1).unwrap()]);
        let shared_dict = value::dict_new(vec![(
            value::str_alloc("k".into()),
            value::encode_int(2).unwrap(),
        )]);
        let shared_set = value::set_new(vec![value::encode_int(3).unwrap()]);
        let outer = value::list_new(vec![
            shared_list,
            shared_dict,
            shared_set,
            shared_list,
            shared_dict,
            shared_set,
        ]);

        let bytes = encode(outer, false).expect("encodable");
        assert_eq!(bytes[5], TAG_MEMO, "first container starts a memo slot");
        let decoded = decode(&bytes, false).expect("valid payload");
        let items = value::as_list(decoded).expect("list");
        assert_eq!(items.len(), 6);
        assert_eq!(items[0], items[3], "shared list identity");
        assert_eq!(items[1], items[4], "shared dict identity");
        assert_eq!(items[2], items[5], "shared set identity");
        assert_ne!(items[0], shared_list, "decoding builds fresh objects");
        assert_eq!(value::repr(decoded), value::repr(outer));
    }

    #[test]
    fn cyclic_containers_roundtrip_without_recursing_forever() {
        crate::exc::init();
        let list = value::list_new(Vec::new());
        if let Some(mut items) = value::list_items_mut(list) {
            items.push(list);
        }
        crate::heap::write_barrier_edge(list, list);

        let dict = value::dict_new(Vec::new());
        if let Some(mut pairs) = value::dict_pairs_mut(dict) {
            crate::container::dict_insert_barrier(
                dict,
                &mut pairs,
                value::str_alloc("self".into()),
                dict,
            );
        }

        let bytes = encode(value::list_new(vec![list, dict]), false).expect("cycles encode");
        let decoded = decode(&bytes, false).expect("valid payload");
        let outer = value::as_list(decoded).expect("outer list");
        let inner_list = outer[0];
        assert_eq!(
            value::as_list(inner_list).map(|items| items.to_vec()),
            Some(vec![inner_list])
        );
        let inner_dict = outer[1];
        let pairs = value::as_dict(inner_dict).expect("inner dict");
        assert_eq!(pairs.len(), 1);
        assert_eq!(value::as_str(pairs[0].0), Some("self"));
        assert_eq!(pairs[0].1, inner_dict);
    }

    #[test]
    fn iterator_target_and_tuple_element_share_identity() {
        crate::exc::init();
        let target = value::list_new(vec![
            value::encode_int(10).unwrap(),
            value::encode_int(20).unwrap(),
        ]);
        let iterator = crate::iter::iter_of(target);
        let pair = value::tuple_new(vec![iterator, target]);
        let bytes = encode(pair, false).expect("encodable");
        let decoded = decode(&bytes, false).expect("valid payload");
        let items = value::as_tuple(decoded).expect("tuple");
        let state = value::as_iter(items[0]).expect("iterator");
        assert_eq!(state.target, items[1], "shared target after decoding");
    }

    #[test]
    fn memo_references_are_bounds_checked() {
        crate::exc::init();
        // TAG_MEMO_REF naming a slot no definition created.
        assert_eq!(
            decode(b"HYD1\x01\x15\x00\x00\x00\x00", false),
            Err(PickleError::Corrupt)
        );
        // TAG_MEMO definitions must be first-visit ordered and memoizable.
        assert_eq!(
            decode(b"HYD1\x01\x14\x01\x00\x00\x00", false),
            Err(PickleError::Corrupt)
        );
        assert_eq!(
            decode(b"HYD1\x01\x14\x00\x00\x00\x00\x03", false),
            Err(PickleError::Corrupt)
        );
    }

    #[test]
    fn legacy_streams_without_memo_still_decode() {
        crate::exc::init();
        // A pre-memo encoder wrote `TAG_LIST` (and every other container)
        // directly; the decoder must keep accepting those streams.
        let mut payload = Vec::from(*b"HYD1\x01");
        payload.push(TAG_LIST);
        payload.extend_from_slice(&2u32.to_le_bytes());
        for number in [3i64, 4] {
            payload.push(TAG_INT);
            payload.extend_from_slice(&number.to_le_bytes());
        }
        let decoded = decode(&payload, false).expect("legacy list");
        assert_eq!(
            value::as_list(decoded).map(|items| items
                .iter()
                .map(|item| value::as_integer(*item))
                .collect::<Vec<_>>()),
            Some(vec![Some(3), Some(4)])
        );
    }

    #[test]
    fn super_proxies_roundtrip() {
        crate::exc::init();
        // Resolve a class the decoder can find again by module/qualified
        // name (`collections.deque` is a native heap class).
        let module_name = value::str_alloc("collections".to_string());
        let roots = crate::heap::root_values(&[module_name]);
        let module = crate::modules::builtins::import_from_core(&[module_name]);
        crate::heap::release_roots(roots);
        assert!(!crate::exc::pending());
        let class = crate::core::methods::getattr(module, b"deque".as_ptr(), 5);
        assert!(!crate::exc::pending(), "collections.deque resolves");

        let proxy = value::super_new(class, value::NONE);
        let bytes = encode(proxy, false).expect("super is encodable");
        let decoded = decode(&bytes, false).expect("valid payload");
        let state = value::as_super(decoded).expect("super proxy");
        assert_eq!(state.class, class);
        assert_eq!(state.object, value::NONE);
    }

    #[test]
    fn plain_instances_roundtrip_by_class_and_state() {
        crate::exc::init();
        let name = "SerializedPlainInstance";
        let class = value::class_new(name.to_string(), value::NONE, Vec::new());
        let module = value::str_alloc("__main__".to_string());
        let qualname = value::str_alloc(name.to_string());
        let roots = crate::heap::root_values(&[module, qualname]);
        crate::core::methods::setattr(class, b"__module__".as_ptr(), 10, module);
        assert!(!crate::exc::pending());
        crate::core::methods::setattr(class, b"__qualname__".as_ptr(), 12, qualname);
        assert!(!crate::exc::pending());
        crate::core::globals::set("__main__", name, class);
        crate::heap::release_roots(roots);

        let instance = value::instance_new(class);
        value::instance_setattr(instance, "__reduce__".to_string(), NONE);
        value::instance_setattr(
            instance,
            "number".to_string(),
            value::encode_int(7).unwrap(),
        );
        value::instance_setattr(
            instance,
            "name".to_string(),
            value::str_alloc("hydro".to_string()),
        );

        let bytes = encode(instance, false).expect("plain instance is encodable");
        // The instance starts a memo slot, then names its class by reference.
        assert_eq!(bytes[5], TAG_MEMO);
        assert_eq!(bytes[10], TAG_INSTANCE);
        let decoded = decode(&bytes, false).expect("valid payload");
        assert_ne!(decoded, instance, "decoding builds a fresh instance");
        assert_eq!(value::instance_class_value(decoded), Some(class));
        assert_eq!(
            value::instance_attr(decoded, "number").and_then(value::as_integer),
            Some(7)
        );
        assert_eq!(
            value::instance_attr(decoded, "name").and_then(value::as_str),
            Some("hydro")
        );
    }

    #[test]
    fn hex_transport() {
        let bytes = b"\x00\x0f\xa5\xff";
        let hex = to_hex(bytes);
        assert_eq!(hex, "000fa5ff");
        assert_eq!(from_hex(&hex).as_deref(), Some(bytes.as_slice()));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex("zz"), None);
    }
}
