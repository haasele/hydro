//! `pickle` / `_pickle`: Hydro's HYD1 serializer surface.
//!
//! HYD1 is a hexadecimal text format owned by [`crate::serialize`]. This module
//! exposes CPython's `pickle` API on top of it: the module-level
//! `dump`/`dumps`/`load`/`loads` functions, the streaming `Pickler`/
//! `Unpickler` classes (with their pure-Python `_Pickler`/`_Unpickler` bases),
//! `PickleBuffer`, the exception hierarchy, the protocol numbers and the
//! published opcode constants. `_pickle` is the C accelerator spelling and
//! resolves through the same implementation.

use super::ModuleDef;
use super::*;

mod specs;

/// Attribute name `io.StringIO`/`io.BytesIO` store their content under.
const IO_DATA: &str = "_hydro_io_data";

fn pickle_error(error: serialize::PickleError, loading: bool) -> i64 {
    // Class references resolve through the module registry. A class that
    // cannot be written raises CPython's exact `PicklingError`, and one that
    // cannot be resolved back raises the importer's `ModuleNotFoundError` or
    // the lookup's `AttributeError`; keep that specific exception instead of
    // replacing its message with the format's generic wording.
    if exc::pending() {
        let pending = exc::pending_value();
        let tag = exc::pending_tag();
        let pickle_specific = value::as_exc_instance(pending)
            .map(|state| state.class)
            .is_some_and(|class| {
                class == pickle_exception_class("PicklingError")
                    || class == pickle_exception_class("UnpicklingError")
            });
        if pickle_specific
            || tag == crate::exc::ATTRIBUTE_ERROR as i64
            || tag == crate::exc::MODULE_NOT_FOUND_ERROR as i64
            || tag == crate::exc::IMPORT_ERROR as i64
        {
            // Leave the specific exception pending; raising callers return the
            // `None` dummy and the ABI checks the pending flag.
            return NONE;
        }
        exc::clear();
    }
    let message = if loading {
        error.loads_message()
    } else {
        error.dumps_message()
    };
    // A stream the HYD1 decoder cannot read is CPython's `UnpicklingError`,
    // not a `ValueError`; pandas and the stdlib's own tests catch that class.
    if loading && matches!(&error, serialize::PickleError::Corrupt) {
        return pickle_unpickling_error(&message);
    }
    let tag = match error {
        serialize::PickleError::Unsupported(_) => TYPE_ERROR,
        serialize::PickleError::TooDeep | serialize::PickleError::Corrupt => VALUE_ERROR,
    };
    exc::raise_with_message(tag, &message)
}

/// Raises `pickle.<class_name>(message)` and returns the `None` dummy.
///
/// The exception is a real instance of the module's cached class, so
/// `except pickle.UnpicklingError:` and `type(e) is pickle.UnpicklingError`
/// observe the class CPython raises (a plain `ValueError` would not be
/// catchable through the pickle hierarchy).
fn pickle_raise_error(class_name: &str, message: &str) -> i64 {
    let class = pickle_exception_class(class_name);
    let text = value::str_alloc(message.to_string());
    let roots = heap::root_values(&[text, class]);
    // Raising replaces the pending exception, so an exception left pending by
    // an earlier operation must not suppress this raise. Only a failure of the
    // construction itself aborts (and propagates its own error).
    exc::clear();
    let instance = crate::builtins::call(class, 1, &text as *const i64);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    // A class whose native `Exception` ancestor was discarded by an
    // `exc::init()` epoch change instantiates as a plain object rather than a
    // tagged exception. Wrap the payload explicitly so the raised value is
    // always a `pickle.UnpicklingError` instance (and therefore visible to
    // `as_exc_instance` and to class-based `except` clauses).
    let instance = if value::as_exc_instance(instance).is_some() {
        instance
    } else {
        let data = match value::exception_data(instance) {
            Some(data) => data.clone(),
            None => {
                let plain =
                    exc::exception_value(crate::exc::EXCEPTION, message, vec![message.to_string()]);
                match value::exception_clone(plain) {
                    Some(data) => data,
                    None => {
                        heap::release_roots(roots);
                        return NONE;
                    }
                }
            }
        };
        value::exc_instance_new(class, data)
    };
    // The wrapper lives only in Rust memory until `raise_value`, so root it.
    let instance_roots = heap::root_values(&[instance]);
    let result = exc::raise_value(instance);
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    result
}

/// Raises `pickle.UnpicklingError(message)` (the reader's failure class).
fn pickle_unpickling_error(message: &str) -> i64 {
    pickle_raise_error("UnpicklingError", message)
}

/// Raises `pickle.PicklingError(message)` (the writer's failure class).
fn pickle_pickling_error(message: &str) -> i64 {
    pickle_raise_error("PicklingError", message)
}

/// Reads a string-valued attribute of a class (`__module__`, `__qualname__`).
///
/// A missing or non-string value reports `None`; the lookup's `AttributeError`
/// is consumed so a class without the attribute can fall back to its display
/// name (native classes carry no class-statement namespace).
fn pickle_class_attribute(class: i64, name: &str) -> Option<String> {
    // The caller may still be holding an earlier exception (a test probing
    // several classes in a row, or an enclosing handler). Only an exception
    // this `getattr` raised means the attribute is missing; never clear the
    // caller's pending state.
    let was_pending = exc::pending();
    let attribute = crate::core::methods::getattr(class, name.as_ptr(), name.len());
    if exc::pending() && !was_pending {
        exc::clear();
        return None;
    }
    value::as_str(attribute).map(str::to_owned)
}

/// `module.qualname` for a class reference, spelled the way CPython's
/// `type.__repr__` does (the `builtins` prefix is omitted).
fn pickle_class_qualified_name(module: &str, qualname: &str) -> String {
    if module.is_empty() || module == "builtins" {
        qualname.to_string()
    } else {
        format!("{module}.{qualname}")
    }
}

/// `<class 'module.qualname'>`, CPython's `type.__repr__` spelling.
fn pickle_class_repr(module: &str, qualname: &str) -> String {
    format!(
        "<class '{}'>",
        pickle_class_qualified_name(module, qualname)
    )
}

/// Encodes a class object by reference, exactly like CPython's `save_global`:
/// the defining module and qualified name, validated against the live module
/// registry so the payload resolves back to the same class.
///
/// A builtin type spelling (`int`, `str`, ...) is a function value in the
/// runtime, so it is mapped through [`value::builtin_type_class`] and written
/// as `builtins.<name>`. Failures raise `pickle.PicklingError` with CPython's
/// wording (local classes, unimportable modules, names bound to another
/// object) and return that raised value as `Err`.
pub(crate) fn class_reference(value: i64) -> Result<(String, String), i64> {
    let class = if value::as_class(value).is_some() {
        value
    } else if let Some(mapped) = value::builtin_type_class(value) {
        mapped
    } else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("cannot pickle '{}' object", value::type_name(value)),
        ));
    };
    let module = pickle_class_attribute(class, "__module__")
        .unwrap_or_else(|| "builtins".to_string());
    let Some(qualname) = pickle_class_attribute(class, "__qualname__")
        .filter(|name| !name.is_empty())
        .or_else(|| value::class_display_name(class).map(str::to_owned))
    else {
        return Err(pickle_pickling_error(&format!(
            "Can't pickle {}: it has no qualified name",
            value::repr(class)
        )));
    };
    let repr = pickle_class_repr(&module, &qualname);
    // CPython reports a class defined inside a function before attempting the
    // module lookup: such a qualname can never be found on the module.
    if qualname.contains("<locals>") {
        return Err(pickle_pickling_error(&format!(
            "Can't pickle local object {repr}"
        )));
    }
    match resolve_class_reference(&module, &qualname) {
        Ok(resolved)
            if resolved == class || value::builtin_type_class(resolved) == Some(class) =>
        {
            Ok((module, qualname))
        }
        Ok(_) => Err(pickle_pickling_error(&format!(
            "Can't pickle {repr}: it's not the same object as {}",
            pickle_class_qualified_name(&module, &qualname)
        ))),
        Err(raised) => {
            // The resolver's exception already carries CPython's reason
            // (`No module named '...'` / `module '...' has no attribute ...`).
            let reason = value::to_string(raised);
            exc::clear();
            Err(pickle_pickling_error(&format!(
                "Can't pickle {repr}: {reason}"
            )))
        }
    }
}

/// Resolves `module.qualname` to a live value through the module registry,
/// importing `module` on demand and walking dotted qualified names.
///
/// Mirrors CPython's `Unpickler.find_class`/`save_global` resolution. A failed
/// import leaves its `ModuleNotFoundError`/`ImportError` pending, and a
/// missing name raises `AttributeError("module '<module>' has no attribute
/// '<qualname>'")`; both are returned as the `Err` value so the caller keeps
/// the specific exception instead of a generic pickle error.
pub(crate) fn resolve_class_reference(module: &str, qualname: &str) -> Result<i64, i64> {
    // This resolver reports the exception raised by its own import/lookup.
    // A caller's earlier pending exception must not short-circuit the import
    // and masquerade as the reason `module.qualname` failed.
    if exc::pending() {
        exc::clear();
    }
    let module_value = value::str_alloc(module.to_string());
    let roots = heap::root_values(std::slice::from_ref(&module_value));
    let imported = crate::modules::builtins::import_from_core(&[module_value]);
    heap::release_roots(roots);
    if exc::pending() {
        return Err(exc::pending_value());
    }
    let roots = heap::root_values(std::slice::from_ref(&imported));
    let mut current = imported;
    for part in qualname.split('.') {
        current = crate::core::methods::getattr(current, part.as_ptr(), part.len());
        if exc::pending() {
            heap::release_roots(roots);
            exc::clear();
            exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("module '{module}' has no attribute '{qualname}'"),
            );
            return Err(exc::pending_value());
        }
    }
    heap::release_roots(roots);
    Ok(current)
}

/// Maps a Python-2 global spelling to the Python-3 definition that replaced
/// it.
///
/// CPython's `pickle` applies this table (`_compat_pickle`) while restoring
/// protocol < 3 streams with `fix_imports=True`, and the compatibility tests
/// embed both spellings of the same objects. The runtime has no
/// `__builtin__` module, so resolving the old name without this mapping would
/// raise `ModuleNotFoundError`.
fn pickle_legacy_global_name(module: &str, name: &str) -> (String, String) {
    match (module, name) {
        ("__builtin__", "xrange") => ("builtins".to_string(), "range".to_string()),
        ("builtins", "xrange") => ("builtins".to_string(), "range".to_string()),
        ("__builtin__", _) => ("builtins".to_string(), name.to_string()),
        _ => (module.to_string(), name.to_string()),
    }
}

/// Resolves a global from a legacy CPython pickle stream.
///
/// The lookup goes through the same module registry as
/// [`resolve_class_reference`], after the Python-2 name mapping. A failed
/// resolution leaves its specific exception pending and returns the raised
/// dummy, like the other native entry points.
fn pickle_legacy_resolve(module: &str, name: &str) -> i64 {
    let (module, name) = pickle_legacy_global_name(module, name);
    match resolve_class_reference(&module, &name) {
        Ok(resolved) => resolved,
        Err(raised) => raised,
    }
}

/// Whether undecodable bytes look like a CPython binary pickle rather than
/// malformed HYD1 text.
///
/// CPython's protocol 2+ streams start with the `PROTO` opcode (`0x80`) and
/// otherwise mix opcode bytes with raw binary payloads; HYD1 is hexadecimal
/// ASCII. This only chooses the error message for a stream
/// [`pickle_decode_legacy`] does not accept — both cases raise
/// `UnpicklingError`, so a payload outside the supported legacy subset is
/// never mistaken for a successful decode.
fn pickle_looks_like_cpython_binary(data: &[u8]) -> bool {
    data.iter().any(|byte| {
        !(byte.is_ascii_graphic()
            || matches!(*byte, b' ' | b'\n' | b'\r' | b'\t' | b'\x0b' | b'\x0c'))
    })
}

/// Decodes a payload held in `data`.
///
/// HYD1 is the module's own hexadecimal text format, and the first branch
/// accepts it exactly as before. Anything else is offered to the legacy
/// CPython reader ([`pickle_decode_legacy`]), which understands the small
/// opcode subset the stdlib's compatibility tests embed. A payload neither
/// format accepts raises `UnpicklingError` naming the mismatch: HYD1 streams
/// stay unchanged and foreign binary pickles are never silently accepted as
/// HYD1.
fn pickle_decode_bytes(data: &[u8]) -> i64 {
    if let Ok(text) = std::str::from_utf8(data) {
        if let Some(bytes) = serialize::from_hex(text) {
            return match serialize::decode(&bytes, false) {
                Ok(decoded) => decoded,
                Err(error) => pickle_error(error, true),
            };
        }
    }
    if let Some(decoded) = pickle_decode_legacy(data) {
        return decoded;
    }
    pickle_undecodable(data)
}

fn pickle_undecodable(data: &[u8]) -> i64 {
    if pickle_looks_like_cpython_binary(data) {
        pickle_unpickling_error(
            "cannot unpickle CPython binary pickle data: Hydro's pickle module uses the \
             HYD1 format; re-save the object in HYD1 or decode it with CPython",
        )
    } else {
        pickle_unpickling_error("invalid pickle data")
    }
}

/// One step of the legacy CPython pickle reader.
enum PickleLegacyStep {
    /// The opcode completed and parsing continues.
    Continue,
    /// `STOP` popped the result.
    Stop(i64),
    /// An opcode (global resolution, `REDUCE`, `BUILD`) raised; the exception
    /// is already pending and must propagate unchanged.
    Raised,
}

/// Reads a protocol-0 line: the bytes up to (and past) the next newline.
fn pickle_legacy_readline<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let rest = data.get(*pos..)?;
    let end = rest.iter().position(|&byte| byte == b'\n')?;
    *pos += end + 1;
    Some(&rest[..end])
}

/// Decodes a little-endian two's-complement integer (`LONG1`/`LONG4`).
fn pickle_legacy_bigint(bytes: &[u8]) -> BigInt {
    if bytes.is_empty() {
        return BigInt::from(0);
    }
    let unsigned = BigInt::from_bytes_le(Sign::Plus, bytes);
    if bytes.last().is_some_and(|byte| byte & 0x80 != 0) {
        unsigned - (BigInt::one() << (bytes.len() * 8))
    } else {
        unsigned
    }
}

/// Advances the legacy reader by one opcode.
///
/// `None` means the stream is not one of the supported legacy shapes (unknown
/// opcode, truncated operand, or a stack underflow), never a raised Python
/// exception.
fn pickle_legacy_step(
    data: &[u8],
    pos: &mut usize,
    stack: &mut Vec<i64>,
    marks: &mut Vec<usize>,
) -> Option<PickleLegacyStep> {
    let opcode = *data.get(*pos)?;
    *pos += 1;
    match opcode {
        // STOP
        b'.' => {
            if !marks.is_empty() || stack.len() != 1 {
                return None;
            }
            Some(PickleLegacyStep::Stop(stack.pop()?))
        }
        // MARK
        b'(' => {
            marks.push(stack.len());
            Some(PickleLegacyStep::Continue)
        }
        // NONE: protocol-0 `None`.
        b'N' => {
            stack.push(NONE);
            Some(PickleLegacyStep::Continue)
        }
        // UNICODE: protocol-0 raw-unicode-escape string, newline-terminated.
        b'V' => {
            let line = pickle_legacy_readline(data, pos)?;
            let text = std::str::from_utf8(line).ok()?.to_string();
            stack.push(value::str_alloc(text));
            Some(PickleLegacyStep::Continue)
        }
        // PUT/GET: memo indices. This reader has no cycles to resolve for the
        // shapes it accepts, so the index is read and ignored.
        b'p' | b'g' => {
            pickle_legacy_readline(data, pos)?;
            Some(PickleLegacyStep::Continue)
        }
        // LIST: everything above the last mark becomes a list.
        b'l' => {
            let mark = marks.pop()?;
            if mark > stack.len() {
                return None;
            }
            let items = stack.split_off(mark);
            stack.push(value::list_new(items));
            Some(PickleLegacyStep::Continue)
        }
        // APPEND: the top of the stack is appended to the list below it.
        b'a' => {
            let item = stack.pop()?;
            let list = *stack.last()?;
            container::list_append(list, item);
            Some(PickleLegacyStep::Continue)
        }
        // TUPLE: everything above the last mark becomes a tuple.
        b't' => {
            let mark = marks.pop()?;
            if mark > stack.len() {
                return None;
            }
            let items = stack.split_off(mark);
            stack.push(value::tuple_new(items));
            Some(PickleLegacyStep::Continue)
        }
        // TUPLE1/TUPLE2/TUPLE3.
        b'\x85' | b'\x86' | b'\x87' => {
            let count = usize::from(opcode - b'\x85') + 1;
            if stack.len() < count {
                return None;
            }
            let items = stack.split_off(stack.len() - count);
            stack.push(value::tuple_new(items));
            Some(PickleLegacyStep::Continue)
        }
        // REDUCE: call the callable below its argument tuple.
        b'R' => {
            let arguments = stack.pop()?;
            let function = stack.pop()?;
            let arguments = value::as_tuple(arguments)?;
            let result = crate::builtins::call(function, arguments.len(), arguments.as_ptr());
            if exc::pending() {
                return Some(PickleLegacyStep::Raised);
            }
            stack.push(result);
            Some(PickleLegacyStep::Continue)
        }
        // BUILD: apply the iterator's position (`rangeiter.__setstate__`).
        b'b' => {
            let state = stack.pop()?;
            let instance = *stack.last()?;
            // A `None` state marks a freshly reconstructed object; the legacy
            // `iter(range(...), None)` spelling has nothing to restore.
            if state == NONE {
                return Some(PickleLegacyStep::Continue);
            }
            crate::core::methods::call(
                instance,
                b"__setstate__".as_ptr(),
                b"__setstate__".len(),
                1,
                &state as *const i64,
            );
            if exc::pending() {
                if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
                    exc::clear();
                    return Some(PickleLegacyStep::Continue);
                }
                return Some(PickleLegacyStep::Raised);
            }
            Some(PickleLegacyStep::Continue)
        }
        // GLOBAL: two newline-terminated names (`__builtin__` is legacy).
        b'c' => {
            let module = std::str::from_utf8(pickle_legacy_readline(data, pos)?).ok()?;
            let name = std::str::from_utf8(pickle_legacy_readline(data, pos)?).ok()?;
            let resolved = pickle_legacy_resolve(module, name);
            if exc::pending() {
                return Some(PickleLegacyStep::Raised);
            }
            stack.push(resolved);
            Some(PickleLegacyStep::Continue)
        }
        // STACK_GLOBAL: the module and name were pushed as strings.
        b'\x93' => {
            let name = stack.pop()?;
            let module = stack.pop()?;
            let module = value::as_str(module)?;
            let name = value::as_str(name)?;
            let resolved = pickle_legacy_resolve(module, name);
            if exc::pending() {
                return Some(PickleLegacyStep::Raised);
            }
            stack.push(resolved);
            Some(PickleLegacyStep::Continue)
        }
        // PROTO: one version byte.
        b'\x80' => {
            let version = *data.get(*pos)?;
            *pos += 1;
            if version > PICKLE_HIGHEST_PROTOCOL as u8 {
                return None;
            }
            Some(PickleLegacyStep::Continue)
        }
        // FRAME: an eight-byte little-endian frame length follows. The frame
        // boundary is informational for this reader, so only skip the prefix.
        b'\x95' => {
            let end = pos.checked_add(8)?;
            data.get(*pos..end)?;
            *pos = end;
            Some(PickleLegacyStep::Continue)
        }
        // INT: protocol-0 decimal integer, newline-terminated.
        b'I' => {
            let text = std::str::from_utf8(pickle_legacy_readline(data, pos)?).ok()?;
            stack.push(value::bigint_new(text.parse::<BigInt>().ok()?));
            Some(PickleLegacyStep::Continue)
        }
        // LONG: protocol-0 decimal integer with an optional trailing `L`.
        b'L' => {
            let text = pickle_legacy_readline(data, pos)?;
            let text = text.strip_suffix(b"L").unwrap_or(text);
            let text = std::str::from_utf8(text).ok()?;
            stack.push(value::bigint_new(text.parse::<BigInt>().ok()?));
            Some(PickleLegacyStep::Continue)
        }
        // BININT/BININT1/BININT2: little-endian fixed-width integers.
        b'J' => {
            let end = pos.checked_add(4)?;
            let bytes: [u8; 4] = data.get(*pos..end)?.try_into().ok()?;
            *pos = end;
            stack.push(value::bigint_new(BigInt::from(i32::from_le_bytes(bytes))));
            Some(PickleLegacyStep::Continue)
        }
        b'K' => {
            let byte = *data.get(*pos)?;
            *pos += 1;
            stack.push(value::bigint_new(BigInt::from(byte)));
            Some(PickleLegacyStep::Continue)
        }
        b'M' => {
            let end = pos.checked_add(2)?;
            let bytes: [u8; 2] = data.get(*pos..end)?.try_into().ok()?;
            *pos = end;
            stack.push(value::bigint_new(BigInt::from(u16::from_le_bytes(bytes))));
            Some(PickleLegacyStep::Continue)
        }
        // LONG1/LONG4: byte count then a little-endian two's-complement int.
        b'\x8a' => {
            let length = usize::from(*data.get(*pos)?);
            *pos += 1;
            let end = pos.checked_add(length)?;
            let bytes = data.get(*pos..end)?;
            *pos = end;
            stack.push(value::bigint_new(pickle_legacy_bigint(bytes)));
            Some(PickleLegacyStep::Continue)
        }
        b'\x8b' => {
            let end = pos.checked_add(4)?;
            let length = u32::from_le_bytes(data.get(*pos..end)?.try_into().ok()?);
            *pos = end;
            let end = pos.checked_add(usize::try_from(length).ok()?)?;
            let bytes = data.get(*pos..end)?;
            *pos = end;
            stack.push(value::bigint_new(pickle_legacy_bigint(bytes)));
            Some(PickleLegacyStep::Continue)
        }
        // SHORT_BINUNICODE/BINUNICODE: UTF-8 text with a fixed-width length.
        b'\x8c' => {
            let length = usize::from(*data.get(*pos)?);
            *pos += 1;
            let end = pos.checked_add(length)?;
            let text = std::str::from_utf8(data.get(*pos..end)?).ok()?;
            *pos = end;
            stack.push(value::str_alloc(text.to_string()));
            Some(PickleLegacyStep::Continue)
        }
        b'X' => {
            let end = pos.checked_add(4)?;
            let length = u32::from_le_bytes(data.get(*pos..end)?.try_into().ok()?);
            *pos = end;
            let end = pos.checked_add(usize::try_from(length).ok()?)?;
            let text = std::str::from_utf8(data.get(*pos..end)?).ok()?;
            *pos = end;
            stack.push(value::str_alloc(text.to_string()));
            Some(PickleLegacyStep::Continue)
        }
        _ => None,
    }
}

/// Reads a CPython pickle stream containing the legacy iterator shapes the
/// stdlib compatibility tests restore.
///
/// The supported subset is the one those streams use: protocol 0/2/3/4
/// headers, integers (including the protocol-0 `LONG` text form and
/// binary `LONG1`/`LONG4`), strings, tuples, `GLOBAL`/`STACK_GLOBAL`,
/// `REDUCE` and `BUILD`. `STOP` yields the object. Everything outside the
/// subset reports `None` so the caller keeps the format-mismatch error.
///
/// Values on the operand stack live in Rust memory, so each opcode runs with
/// the stack registered as scoped GC roots; opcodes may import modules, call
/// constructors and allocate tuples.
fn pickle_decode_legacy(data: &[u8]) -> Option<i64> {
    let mut stack: Vec<i64> = Vec::new();
    let mut marks: Vec<usize> = Vec::new();
    let mut pos = 0usize;
    loop {
        data.get(pos)?;
        let roots = heap::root_values(&stack);
        let step = pickle_legacy_step(data, &mut pos, &mut stack, &mut marks);
        heap::release_roots(roots);
        match step? {
            PickleLegacyStep::Continue => {}
            PickleLegacyStep::Stop(value) => return Some(value),
            PickleLegacyStep::Raised => return Some(NONE),
        }
    }
}

/// Highest protocol version CPython defines. HYD1 output is the same for
/// every version, but an out-of-range request is rejected instead of being
/// silently accepted.
const PICKLE_HIGHEST_PROTOCOL: i64 = 5;

/// Validates `pickle`'s `protocol` argument. `None` selects the default and
/// negative integers select the highest protocol, like CPython; anything above
/// [`PICKLE_HIGHEST_PROTOCOL`] is a `ValueError` and non-integers are a
/// `TypeError`.
fn pickle_check_protocol(argument: i64) -> Result<(), i64> {
    if argument == NONE {
        return Ok(());
    }
    let Some(protocol) = value::to_bigint(argument) else {
        let ty = value::type_name_of(argument);
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("protocol must be an integer or None, not {ty}"),
        ));
    };
    if protocol > BigInt::from(PICKLE_HIGHEST_PROTOCOL) {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            &format!("pickle protocol must be <= {}", PICKLE_HIGHEST_PROTOCOL),
        ));
    }
    Ok(())
}

/// Reads the remaining content of a pickle source as bytes. Native files,
/// text wrappers around them and the in-memory streams all expose their
/// content differently, so each kind is read through the same primitives its
/// methods use.
fn pickle_read_source(source: i64) -> Result<Vec<u8>, i64> {
    let file = value::as_file(source).or_else(|| crate::modules::io::tw_file(source));
    if let Some(file) = file {
        return if file.binary() {
            match file.read_bytes(None) {
                Ok(bytes) => Ok(bytes),
                Err(error) => Err(value::raise_file_error(error)),
            }
        } else {
            match file.read(None) {
                Ok(text) => Ok(text.into_bytes()),
                Err(error) => Err(value::raise_file_error(error)),
            }
        };
    }
    // `io.StringIO`/`io.BytesIO` store their content in the same instance
    // attributes their `read` methods use.
    if value::instance_attr(source, IO_DATA).is_some() {
        if let Some(error) = crate::modules::io::io_open_check(source) {
            return Err(error);
        }
        let data = crate::modules::io::io_data(source);
        let pos = crate::modules::io::io_pos(source);
        if let Some(bytes) = value::as_bytes(data) {
            let slice = bytes
                .get(pos..)
                .map(|slice| slice.to_vec())
                .unwrap_or_default();
            crate::modules::io::io_set_pos(source, bytes.len());
            return Ok(slice);
        }
        if let Some(text) = value::as_str(data) {
            let chars: Vec<char> = text.chars().collect();
            let slice: String = chars.iter().copied().skip(pos).collect();
            crate::modules::io::io_set_pos(source, chars.len());
            return Ok(slice.into_bytes());
        }
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "file must be a readable file object, not {}",
            value::type_name_of(source)
        ),
    ))
}

/// `pickle.load(file, *, fix_imports=True, encoding="ASCII", errors="strict",
/// buffers=None)`.
///
/// Reads the HYD1 text from an open file object (binary files yield its UTF-8
/// bytes, text files the `str` itself) and decodes it. The keyword-only
/// options are validated and then ignored: HYD1 stores its own encoding and
/// has no import table or out-of-band buffers.
fn pickle_load(args: &[i64]) -> i64 {
    for (slot, name) in [(2usize, "encoding"), (3usize, "errors")] {
        if let Some(&argument) = args.get(slot) {
            if argument != NONE && value::as_str(argument).is_none() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "{name} must be str or None, not {}",
                        value::type_name_of(argument)
                    ),
                );
            }
        }
    }
    let data = match pickle_read_source(args[0]) {
        Ok(data) => data,
        Err(raised) => return raised,
    };
    pickle_decode_bytes(&data)
}

/// `pickle.dumps(obj, protocol=None)` / `pickle.dump(obj, file, protocol=None,
/// *, fix_imports=True, buffer_callback=None)`.
///
/// `dumps` returns the HYD1 payload as `bytes` (the hexadecimal text, matching
/// CPython's bytes return) and `dump` writes that same text to a file object:
/// UTF-8 bytes into binary files, the `str` into text files. `fix_imports` and
/// `buffer_callback` are accepted and ignored because HYD1 stores class
/// references inline and has no out-of-band buffers.
fn pickle_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "dumps" | "_dumps" => {
            if let Err(raised) = pickle_check_protocol(args.get(1).copied().unwrap_or(NONE)) {
                return raised;
            }
            match serialize::encode(args[0], false) {
                Ok(bytes) => value::bytes_new(serialize::to_hex(&bytes).into_bytes()),
                Err(error) => pickle_error(error, false),
            }
        }
        "dump" | "_dump" => {
            if let Err(raised) = pickle_check_protocol(args.get(2).copied().unwrap_or(NONE)) {
                return raised;
            }
            let file_value = args[1];
            let bytes = match serialize::encode(args[0], false) {
                Ok(bytes) => bytes,
                Err(error) => return pickle_error(error, false),
            };
            // HYD1 is one hexadecimal string: binary files receive its UTF-8
            // bytes, text files receive the `str` itself.
            let payload = serialize::to_hex(&bytes);
            if let Some(file) = value::as_file(file_value) {
                let written = if file.binary() {
                    file.write_bytes(payload.as_bytes())
                } else {
                    file.write(&payload)
                };
                return match written {
                    Ok(_) => NONE,
                    Err(error) => value::raise_file_error(error),
                };
            }
            // An in-memory stream (`io.BytesIO`/`io.StringIO`) or any other
            // object with a `write` method is a valid sink, exactly like
            // CPython's duck-typed `pickle.dump`.
            if value::instance_attr(file_value, IO_DATA).is_none() && !pickle_writable_sink(file_value)
            {
                let ty = value::type_name_of(file_value);
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("file must be a writable file object, not {ty}"),
                );
            }
            let method = crate::methods::getattr(file_value, b"write".as_ptr(), 5);
            if exc::pending() {
                return NONE;
            }
            let binary = value::as_bytes(crate::modules::io::io_data(file_value)).is_some()
                || value::instance_attr(file_value, IO_DATA).is_none();
            let argument = if binary {
                value::bytes_new(payload.into_bytes())
            } else {
                value::str_alloc(payload)
            };
            let roots = heap::root_values(&[method, argument]);
            crate::builtins::call(method, 1, &argument as *const i64);
            crate::heap::release_roots(roots);
            NONE
        }
        // `loads(data)`: CPython accepts any bytes-like object. HYD1 payloads
        // are hexadecimal text, so both `str` (the `dumps` result) and its
        // UTF-8 `bytes` form decode; a CPython binary stream raises
        // `UnpicklingError` with the format mismatch instead of a silent
        // success or a bare `TypeError`.
        "loads" | "_loads" => {
            let data: Vec<u8> = if let Some(text) = value::as_str(args[0]) {
                text.as_bytes().to_vec()
            } else if let Some(bytes) = value::as_bytes(args[0]) {
                bytes.to_vec()
            } else if let Some(bytes) = value::as_bytearray(args[0]) {
                bytes.clone()
            } else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "loads() argument must be a bytes-like object, not {}",
                        value::type_name(args[0])
                    ),
                );
            };
            pickle_decode_bytes(&data)
        }
        "load" | "_load" => pickle_load(args),
        "decode_long" => pickle_decode_long(args),
        "Pickler" => pickle_pickler_new(args),
        "_Pickler" => pickle_pickler_new_for(pickle_pickler_base_class(), args),
        "Pickler.__init__" => pickle_pickler_init(args),
        "Pickler.dump" => pickle_pickler_dump(args),
        "Pickler.clear_memo" => pickle_pickler_clear_memo(args),
        "Pickler.persistent_id" => NONE,
        "Unpickler" => pickle_unpickler_new(args),
        "_Unpickler" => pickle_unpickler_new_for(pickle_unpickler_base_class(), args),
        "Unpickler.__init__" => pickle_unpickler_init(args),
        "Unpickler.load" => pickle_unpickler_load(args),
        "Unpickler.find_class" => pickle_unpickler_find_class(args),
        "Unpickler.persistent_load" => pickle_unpickler_persistent_load(args),
        // `PickleBuffer(buffer)` and its buffer-export surface. CPython
        // reports the missing argument at call time, so the spec allows the
        // empty call and this arm raises the same `TypeError`.
        "PickleBuffer" => {
            let Some(&source) = args.first() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "PickleBuffer() takes exactly 1 positional argument (0 given)",
                );
            };
            pickle_buffer_new(source)
        }
        "PickleBuffer.__new__" => {
            let Some(&source) = args.get(1) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "PickleBuffer() takes exactly 1 positional argument (0 given)",
                );
            };
            pickle_buffer_new(source)
        }
        "PickleBuffer.raw" => pickle_buffer_raw(args[0]),
        "PickleBuffer.release" => pickle_buffer_release(args[0]),
        "PickleBuffer.__bytes__" => pickle_buffer_bytes(args[0]),
        _ => missing_attribute("pickle", function),
    }
}

/// Cached `pickle.PickleBuffer` class.
///
/// CPython's `PickleBuffer` wraps a bytes-like object for out-of-band
/// buffers. This runtime has no PEP 688 `__buffer__` export from arbitrary
/// objects, so the wrapper keeps its source object, hands out a real
/// `memoryview` from `raw()` and forbids further exports after `release()`.
fn pickle_buffer_class() -> i64 {
    const KEY: &str = "pickle.PickleBuffer.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let new = value::native_function_new("pickle", "PickleBuffer.__new__", 2);
    let raw = value::native_function_new("pickle", "PickleBuffer.raw", 1);
    let release = value::native_function_new("pickle", "PickleBuffer.release", 1);
    let to_bytes = value::native_function_new("pickle", "PickleBuffer.__bytes__", 1);
    let methods = vec![
        (
            "__new__".to_string(),
            new,
            hydro_ir::MethodKind::Staticmethod,
        ),
        ("raw".to_string(), raw, hydro_ir::MethodKind::Normal),
        ("release".to_string(), release, hydro_ir::MethodKind::Normal),
        (
            "__bytes__".to_string(),
            to_bytes,
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let method_roots = heap::root_values(&[new, raw, release, to_bytes]);
    let class = value::class_new_full("PickleBuffer".to_string(), NONE, methods, Vec::new());
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `pickle.PickleBuffer(buffer)`: `buffer` must be an object this runtime can
/// read as bytes-like (`bytes`, `bytearray` or a `memoryview`), matching the
/// constructor's `TypeError` for anything else.
fn pickle_buffer_new(source: i64) -> i64 {
    let supported = value::as_memoryview(source).is_some()
        || value::as_bytearray(source).is_some()
        || value::as_bytes(source).is_some();
    if !supported {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name(source)
            ),
        );
    }
    let class = pickle_buffer_class();
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, source]);
    value::instance_setattr(instance, "_buffer".to_string(), source);
    value::instance_setattr(instance, "_released".to_string(), FALSE);
    heap::release_roots(roots);
    instance
}

/// Whether `release()` already ran on the wrapper.
fn pickle_buffer_released(wrapper: i64) -> bool {
    value::instance_attr(wrapper, "_released").is_some_and(value::truthy)
}

/// `PickleBuffer.raw()`: a live `memoryview` over the wrapped object.
fn pickle_buffer_raw(wrapper: i64) -> i64 {
    if pickle_buffer_released(wrapper) {
        return exc::raise_with_message(
            VALUE_ERROR,
            "operation forbidden on released PickleBuffer object",
        );
    }
    let Some(source) = value::instance_attr(wrapper, "_buffer") else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            "'PickleBuffer' object has no attribute 'raw'",
        );
    };
    if let Some(view) = value::as_memoryview(source) {
        if view.released {
            return exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        return value::memoryview_abi(view.buffer);
    }
    value::memoryview_abi(source)
}

/// `PickleBuffer.release()`: idempotent; later `raw()` calls raise
/// `ValueError("operation forbidden on released PickleBuffer object")`.
fn pickle_buffer_release(wrapper: i64) -> i64 {
    value::instance_setattr(wrapper, "_released".to_string(), TRUE);
    NONE
}

/// `PickleBuffer.__bytes__()`: the wrapped bytes.
fn pickle_buffer_bytes(wrapper: i64) -> i64 {
    if pickle_buffer_released(wrapper) {
        return exc::raise_with_message(
            VALUE_ERROR,
            "operation forbidden on released PickleBuffer object",
        );
    }
    let Some(source) = value::instance_attr(wrapper, "_buffer") else {
        return NONE;
    };
    if let Some(view) = value::as_memoryview(source) {
        return match value::memoryview_bytes(view) {
            Ok(bytes) => value::bytes_new(bytes),
            Err(message) => exc::raise_with_message(VALUE_ERROR, message),
        };
    }
    match value::as_bytes(source) {
        Some(bytes) => value::bytes_new(bytes.to_vec()),
        None => exc::raise_with_message(
            VALUE_ERROR,
            "operation forbidden on released PickleBuffer object",
        ),
    }
}

/// An empty `dict` for the class-level `dispatch`/`dispatch_table` mappings.
fn pickle_empty_mapping() -> i64 {
    value::dict_new(Vec::new())
}

/// Cached `pickle._Pickler` class: CPython's pure-Python writer.
///
/// HYD1 has a single writer implementation, so this class is the base of
/// `pickle.Pickler` and the subclass hook surface (`__init__`, `dump`,
/// `clear_memo`, `persistent_id`, `dispatch`, `dispatch_table`) lives here.
/// `dispatch` is keyed by type like CPython's table but starts empty because
/// HYD1 has no opcode stream; it exists so subclasses such as pandas can copy
/// and extend it without a second class hierarchy.
fn pickle_pickler_base_class() -> i64 {
    const KEY: &str = "pickle._Pickler";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let dispatch = pickle_empty_mapping();
    let dispatch_table = pickle_empty_mapping();
    let mapping_roots = heap::root_values(&[dispatch, dispatch_table]);
    let init = value::native_function_new("pickle", "Pickler.__init__", 3);
    let dump = value::native_function_new("pickle", "Pickler.dump", 2);
    let clear_memo = value::native_function_new("pickle", "Pickler.clear_memo", 1);
    let persistent_id = value::native_function_new("pickle", "Pickler.persistent_id", 2);
    let method_roots = heap::root_values(&[init, dump, clear_memo, persistent_id]);
    let class = value::class_new_full(
        "_Pickler".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
            ("dump".to_string(), dump, hydro_ir::MethodKind::Normal),
            (
                "clear_memo".to_string(),
                clear_memo,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "persistent_id".to_string(),
                persistent_id,
                hydro_ir::MethodKind::Normal,
            ),
        ],
        vec![
            ("dispatch".to_string(), dispatch),
            ("dispatch_table".to_string(), dispatch_table),
        ],
    );
    let class_roots = heap::root_values(&[class]);
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    heap::release_roots(mapping_roots);
    class
}

/// Cached `pickle.Pickler` class: the public writer, derived from `_Pickler`.
///
/// The streaming writer stores its operands on the instance and `dump`
/// delegates to the module-level `dump` implementation, so the payload bytes
/// match `pickle.dump` exactly. Deriving from `_Pickler` means a subclass of
/// either spelling inherits the same constructor and method set.
fn pickle_pickler_class() -> i64 {
    const KEY: &str = "pickle.Pickler";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let base = pickle_pickler_base_class();
    let roots = heap::root_values(&[base]);
    let class = value::class_new("Pickler".to_string(), base, Vec::new());
    let class_roots = heap::root_values(&[class]);
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// Allocates `class`, runs its `__init__` and returns the instance (or `None`
/// when the initializer raised).
fn pickle_new_instance(class: i64, args: &[i64], init: fn(&[i64]) -> i64) -> i64 {
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance]);
    let mut full = Vec::with_capacity(args.len() + 1);
    full.push(instance);
    full.extend_from_slice(args);
    let _ = init(&full);
    heap::release_roots(roots);
    if exc::pending() {
        NONE
    } else {
        instance
    }
}

/// `pickle.Pickler(file, protocol=None)` / `pickle._Pickler(...)`.
fn pickle_pickler_new_for(class: i64, args: &[i64]) -> i64 {
    pickle_new_instance(class, args, pickle_pickler_init)
}

/// Convenience wrapper matching the previous internal API (`pickle.Pickler`).
fn pickle_pickler_new(args: &[i64]) -> i64 {
    pickle_pickler_new_for(pickle_pickler_class(), args)
}

/// `Pickler.__init__(self, file, protocol=None)`: initialises the writer.
///
/// This is a real method (not only the module-level constructor) so a user
/// subclass of `pickle._Pickler`/`pickle.Pickler` inherits a working
/// constructor through the normal class-call path.
fn pickle_pickler_init(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "Pickler.__init__() missing self");
    };
    if value::as_instance(instance).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "descriptor '__init__' requires a 'Pickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    }
    let Some(file) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "Pickler.__init__() missing required argument 'file' (pos 1)",
        );
    };
    if !pickle_writable_sink(file) {
        let ty = value::type_name(file);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("file must be a writable file object, not {ty}"),
        );
    }
    let protocol = args.get(2).copied().unwrap_or(NONE);
    if let Err(raised) = pickle_check_protocol(protocol) {
        return raised;
    }
    let protocol = if protocol == NONE {
        pickle_default_protocol()
    } else {
        protocol
    };
    let memo = value::dict_new(Vec::new());
    let roots = heap::root_values(&[instance, file, protocol, memo]);
    value::instance_setattr(instance, "file".to_string(), file);
    value::instance_setattr(instance, "protocol".to_string(), protocol);
    value::instance_setattr(instance, "memo".to_string(), memo);
    value::instance_setattr(instance, "fast".to_string(), FALSE);
    heap::release_roots(roots);
    NONE
}

/// `Pickler.dump(obj)`: writes the HYD1 payload through the module `dump`.
fn pickle_pickler_dump(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "Pickler.dump() missing self");
    };
    let Some(obj) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dump() missing required argument 'obj' (pos 1)",
        );
    };
    let file = value::instance_attr(instance, "file").unwrap_or(NONE);
    let protocol = value::instance_attr(instance, "protocol").unwrap_or(NONE);
    pickle_call("dump", &[obj, file, protocol])
}

/// `Pickler.clear_memo()`: drops the memo mapping.
fn pickle_pickler_clear_memo(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "Pickler.clear_memo() missing self");
    };
    let memo = value::dict_new(Vec::new());
    let roots = heap::root_values(&[memo]);
    value::instance_setattr(instance, "memo".to_string(), memo);
    heap::release_roots(roots);
    NONE
}

/// Whether `source` is one of the readable streams [`pickle_read_source`]
/// understands: a native file, an `io.TextIOWrapper` around one, or an
/// in-memory `StringIO`/`BytesIO`.
fn pickle_source_readable(source: i64) -> bool {
    value::as_file(source).is_some()
        || crate::modules::io::tw_file(source).is_some()
        || value::instance_attr(source, IO_DATA).is_some()
}

/// Whether `target` can receive `pickle.dump` output: a native file, an
/// in-memory stream, or any object exposing a `write` method (CPython's
/// duck-typed sink protocol).
fn pickle_writable_sink(target: i64) -> bool {
    if value::as_file(target).is_some() || value::instance_attr(target, IO_DATA).is_some() {
        return true;
    }
    crate::methods::getattr(target, b"write".as_ptr(), 5);
    if exc::pending() {
        exc::clear();
        return false;
    }
    true
}

/// Cached `pickle._Unpickler` class: CPython's pure-Python reader.
///
/// This carries the subclass hook surface pandas relies on:
/// `__init__(file, *, fix_imports, encoding, errors, buffers)`, `load()`,
/// `find_class(module, name)` (callable through `super()`), the
/// `persistent_load(pid)` hook, the `dispatch` mapping
/// (`pickle._Unpickler.dispatch.copy()`), and a static `loads(data)` helper.
/// `dispatch` starts empty: HYD1 is a hexadecimal text format with no opcode
/// stream, so there are no per-opcode hooks to install. The mapping exists so
/// subclasses can copy and extend it exactly as they do in CPython; `load`
/// never consults it.
fn pickle_unpickler_base_class() -> i64 {
    const KEY: &str = "pickle._Unpickler";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let dispatch = pickle_empty_mapping();
    let dispatch_table = pickle_empty_mapping();
    let mapping_roots = heap::root_values(&[dispatch, dispatch_table]);
    let init = value::native_function_new("pickle", "Unpickler.__init__", 6);
    let load = value::native_function_new("pickle", "Unpickler.load", 1);
    let find_class = value::native_function_new("pickle", "Unpickler.find_class", 3);
    let persistent_load = value::native_function_new("pickle", "Unpickler.persistent_load", 2);
    // `loads` is the module-level decoder; as a static method it takes only
    // the payload, so `_Unpickler.loads(data)` mirrors `pickle.loads(data)`.
    let loads = value::native_function_new("pickle", "loads", 1);
    let method_roots = heap::root_values(&[init, load, find_class, persistent_load, loads]);
    let class = value::class_new_full(
        "_Unpickler".to_string(),
        NONE,
        vec![
            ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
            ("load".to_string(), load, hydro_ir::MethodKind::Normal),
            (
                "find_class".to_string(),
                find_class,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "persistent_load".to_string(),
                persistent_load,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "loads".to_string(),
                loads,
                hydro_ir::MethodKind::Staticmethod,
            ),
        ],
        vec![
            ("dispatch".to_string(), dispatch),
            ("dispatch_table".to_string(), dispatch_table),
        ],
    );
    let class_roots = heap::root_values(&[class]);
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    heap::release_roots(mapping_roots);
    class
}

/// Cached `pickle.Unpickler` class: the public reader, derived from
/// `_Unpickler` so both spellings share one method surface.
///
/// The streaming reader stores its source file and `load` delegates to the
/// module-level `pickle.load`, so the accepted payload and the errors are
/// exactly those of the function form.
fn pickle_unpickler_class() -> i64 {
    const KEY: &str = "pickle.Unpickler";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let base = pickle_unpickler_base_class();
    let roots = heap::root_values(&[base]);
    let class = value::class_new("Unpickler".to_string(), base, Vec::new());
    let class_roots = heap::root_values(&[class]);
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// `pickle.Unpickler(file, ...)` / `pickle._Unpickler(...)`.
fn pickle_unpickler_new_for(class: i64, args: &[i64]) -> i64 {
    pickle_new_instance(class, args, pickle_unpickler_init)
}

/// Convenience wrapper matching the previous internal API.
fn pickle_unpickler_new(args: &[i64]) -> i64 {
    pickle_unpickler_new_for(pickle_unpickler_class(), args)
}

/// `Unpickler.__init__(self, file, *, fix_imports=True, encoding='ASCII',
/// errors='strict', buffers=None)`: initialises the reader.
///
/// The keyword-only options are stored for attribute parity; HYD1 carries its
/// own encoding and has no import table or out-of-band buffers, so `load`
/// ignores them, exactly like the module-level `pickle.load`. `stack` and
/// `metastack` are initialised empty so a subclass hook that inspects them
/// observes the CPython attribute shape.
fn pickle_unpickler_init(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "Unpickler.__init__() missing self");
    };
    if value::as_instance(instance).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "descriptor '__init__' requires an 'Unpickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    }
    let Some(file) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "Unpickler.__init__() missing required argument 'file' (pos 1)",
        );
    };
    if !pickle_source_readable(file) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "file must have 'read' and 'readline' attributes",
        );
    }
    let fix_imports = args.get(2).copied().unwrap_or(TRUE);
    let encoding = args
        .get(3)
        .copied()
        .unwrap_or_else(|| value::str_from_bytes(b"ASCII"));
    let errors = args
        .get(4)
        .copied()
        .unwrap_or_else(|| value::str_from_bytes(b"strict"));
    let buffers = args
        .get(5)
        .copied()
        .unwrap_or_else(|| value::tuple_new(Vec::new()));
    let memo = value::dict_new(Vec::new());
    let stack = value::list_new(Vec::new());
    let metastack = value::list_new(Vec::new());
    let proto = encode_int(0);
    let roots = heap::root_values(&[
        instance,
        file,
        fix_imports,
        encoding,
        errors,
        buffers,
        memo,
        stack,
        metastack,
        proto,
    ]);
    value::instance_setattr(instance, "file".to_string(), file);
    value::instance_setattr(instance, "fix_imports".to_string(), fix_imports);
    value::instance_setattr(instance, "encoding".to_string(), encoding);
    value::instance_setattr(instance, "errors".to_string(), errors);
    value::instance_setattr(instance, "buffers".to_string(), buffers);
    value::instance_setattr(instance, "memo".to_string(), memo);
    value::instance_setattr(instance, "stack".to_string(), stack);
    value::instance_setattr(instance, "metastack".to_string(), metastack);
    value::instance_setattr(instance, "proto".to_string(), proto);
    heap::release_roots(roots);
    NONE
}

/// `Unpickler.load()`: decodes the next HYD1 payload from the stored file.
///
/// A subclass that forgot to call `__init__` raises `UnpicklingError` (as in
/// CPython), not an `AttributeError` on a missing instance slot.
fn pickle_unpickler_load(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "Unpickler.load() missing self");
    };
    let Some(state) = value::as_instance(instance) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "descriptor 'load' requires an 'Unpickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    };
    let class_name = value::class_display_name(state.class).unwrap_or("Unpickler");
    let Some(file) = value::instance_attr(instance, "file") else {
        return pickle_unpickling_error(&format!(
            "Unpickler.__init__() was not called by {class_name}.__init__()"
        ));
    };
    pickle_load(&[file])
}

/// `Unpickler.persistent_load(pid)`: the default hook.
///
/// CPython's pure-Python reader raises `UnpicklingError` here; a subclass
/// overrides it to resolve persistent IDs. HYD1 payloads never contain
/// persistent IDs, so reaching this method always means the caller decoded a
/// foreign stream.
fn pickle_unpickler_persistent_load(_args: &[i64]) -> i64 {
    pickle_unpickling_error("unsupported persistent id encountered")
}

/// `Unpickler.find_class(module, name)`: imports `module` and resolves `name`
/// (walking dotted paths for protocol-4 globals).
///
/// pandas subclasses `pickle._Unpickler` and routes every legacy global
/// through `super().find_class(module, name)`, so this must resolve the
/// runtime module registry rather than a static table. Unknown modules raise
/// `ModuleNotFoundError` and missing attributes raise `AttributeError`, the
/// same classes CPython's implementation produces.
fn pickle_unpickler_find_class(args: &[i64]) -> i64 {
    let Some(instance) = args.first().copied() else {
        return exc::raise_with_message(TYPE_ERROR, "Unpickler.find_class() missing self");
    };
    if value::as_instance(instance).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "descriptor 'find_class' requires an 'Unpickler' object but received a '{}'",
                value::type_name(instance)
            ),
        );
    }
    let Some(module_arg) = args.get(1).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "find_class() missing required argument 'module' (pos 1)",
        );
    };
    let Some(name_arg) = args.get(2).copied() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "find_class() missing required argument 'name' (pos 2)",
        );
    };
    let Some(module_name) = value::as_str(module_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "find_class() argument 'module' must be str, not {}",
                value::type_name(module_arg)
            ),
        );
    };
    let Some(name) = value::as_str(name_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "find_class() argument 'name' must be str, not {}",
                value::type_name(name_arg)
            ),
        );
    };
    // Python-2 global names (`__builtin__`, `xrange`) resolve to their
    // Python-3 definitions, like CPython's `_compat_pickle` table.
    let (mapped_module, mapped_name) = pickle_legacy_global_name(module_name, name);
    let module_name = mapped_module.as_str();
    let name = mapped_name.as_str();
    let module_value = match registry_lookup(module_name) {
        Some(module) => module,
        // A native module that has not been inserted into `sys.modules` yet
        // still has a spec; materialise it so `find_class` works without an
        // explicit `import` in the caller.
        None if stdlib::module(module_name).is_some() => module_value_by_name(module_name),
        // Everything else goes through the runtime import machinery, which
        // resolves already-loaded compiled modules and raises the same
        // `ModuleNotFoundError` CPython does.
        None => {
            // The mapped module may differ from the original argument, so the
            // importer receives a fresh string value; root it across the call.
            let mapped_module_arg = value::str_alloc(module_name.to_string());
            let roots = heap::root_values(std::slice::from_ref(&mapped_module_arg));
            let imported =
                crate::modules::builtins::import_from_core(std::slice::from_ref(&mapped_module_arg));
            heap::release_roots(roots);
            if exc::pending() {
                return NONE;
            }
            imported
        }
    };
    let mut current = module_value;
    for part in name.split('.') {
        if part.is_empty() {
            return exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("can't resolve {name:?} on module {module_name:?}"),
            );
        }
        current = crate::core::methods::getattr(current, part.as_ptr(), part.len());
        if exc::pending() {
            return NONE;
        }
    }
    current
}

thread_local! {
    /// `pickle`'s exception classes, cached per heap generation and native
    /// `Exception` base.
    ///
    /// `exc::init()` clears the native exception-class cache between program
    /// runs (and a heap reset frees the classes themselves). A class built on
    /// the previous `Exception` value no longer resolves its exception tag, so
    /// derived-class instantiation would silently stop producing exception
    /// objects. The tuple records `(generation, native_exception_base, class)`
    /// and is rebuilt whenever either epoch marker changes; the recorded
    /// pointers are only compared, never dereferenced, so a stale entry from a
    /// freed heap is safe to discard.
    static PICKLE_EXCEPTION_CLASSES: RefCell<HashMap<String, (u64, i64, i64)>> =
        RefCell::new(HashMap::new());
}

/// Cached `pickle` exception class (`PickleError` and its two subclasses).
fn pickle_exception_class(name: &str) -> i64 {
    let base = if name == "PickleError" {
        exc::exception_class(crate::exc::EXCEPTION)
    } else {
        pickle_exception_class("PickleError")
    };
    let generation = heap::generation();
    let cached = PICKLE_EXCEPTION_CLASSES.with(|cache| {
        cache
            .borrow()
            .get(name)
            .copied()
            .filter(|(cached_generation, cached_base, _)| {
                *cached_generation == generation && *cached_base == base
            })
    });
    if let Some((_, _, class)) = cached {
        return class;
    }
    let class = value::class_new(name.to_string(), base, Vec::new());
    // The thread-local map is Rust state the collector cannot scan.
    heap::add_thread_root(class);
    PICKLE_EXCEPTION_CLASSES.with(|cache| {
        cache
            .borrow_mut()
            .insert(name.to_string(), (generation, base, class));
    });
    class
}

/// The `pickle` opcode constants `Lib/pickle.py` exports.
///
/// CPython publishes one `bytes` value per opcode (`INT = b'I'`, ...) and
/// extends `__all__` with every uppercase name, so `pickletools`'s
/// `assure_pickle_consistency()` cross-checks its own opcode table against this
/// surface while the module body runs. HYD1 is not the binary pickle format,
/// but the constants are part of the published `pickle` API and `INT` must
/// agree with the documented code. `FALSE`/`TRUE` are not opcodes; they are
/// the legacy `INT` aliases `pickle` also exports (multi-byte values, which
/// `pickletools` skips when it validates one-byte codes).
const PICKLE_OPCODE_CONSTANTS: &[(&str, &[u8])] = &[
    ("ADDITEMS", b"\x90"),
    ("APPEND", b"a"),
    ("APPENDS", b"e"),
    ("BINBYTES", b"B"),
    ("BINBYTES8", b"\x8e"),
    ("BINFLOAT", b"G"),
    ("BINGET", b"h"),
    ("BININT", b"J"),
    ("BININT1", b"K"),
    ("BININT2", b"M"),
    ("BINPERSID", b"Q"),
    ("BINPUT", b"q"),
    ("BINSTRING", b"T"),
    ("BINUNICODE", b"X"),
    ("BINUNICODE8", b"\x8d"),
    ("BUILD", b"b"),
    ("BYTEARRAY8", b"\x96"),
    ("DICT", b"d"),
    ("DUP", b"2"),
    ("EMPTY_DICT", b"}"),
    ("EMPTY_LIST", b"]"),
    ("EMPTY_SET", b"\x8f"),
    ("EMPTY_TUPLE", b")"),
    ("EXT1", b"\x82"),
    ("EXT2", b"\x83"),
    ("EXT4", b"\x84"),
    ("FALSE", b"I00\n"),
    ("FLOAT", b"F"),
    ("FRAME", b"\x95"),
    ("FROZENSET", b"\x91"),
    ("GET", b"g"),
    ("GLOBAL", b"c"),
    ("INST", b"i"),
    ("INT", b"I"),
    ("LIST", b"l"),
    ("LONG", b"L"),
    ("LONG1", b"\x8a"),
    ("LONG4", b"\x8b"),
    ("LONG_BINGET", b"j"),
    ("LONG_BINPUT", b"r"),
    ("MARK", b"("),
    ("MEMOIZE", b"\x94"),
    ("NEWFALSE", b"\x89"),
    ("NEWOBJ", b"\x81"),
    ("NEWOBJ_EX", b"\x92"),
    ("NEWTRUE", b"\x88"),
    ("NEXT_BUFFER", b"\x97"),
    ("NONE", b"N"),
    ("OBJ", b"o"),
    ("PERSID", b"P"),
    ("POP", b"0"),
    ("POP_MARK", b"1"),
    ("PROTO", b"\x80"),
    ("PUT", b"p"),
    ("READONLY_BUFFER", b"\x98"),
    ("REDUCE", b"R"),
    ("SETITEM", b"s"),
    ("SETITEMS", b"u"),
    ("SHORT_BINBYTES", b"C"),
    ("SHORT_BINSTRING", b"U"),
    ("SHORT_BINUNICODE", b"\x8c"),
    ("STACK_GLOBAL", b"\x93"),
    ("STOP", b"."),
    ("STRING", b"S"),
    ("TRUE", b"I01\n"),
    ("TUPLE", b"t"),
    ("TUPLE1", b"\x85"),
    ("TUPLE2", b"\x86"),
    ("TUPLE3", b"\x87"),
    ("UNICODE", b"V"),
];

/// Value of a `pickle` opcode/alias constant (`INT` -> `b'I'`).
fn pickle_opcode_constant(name: &str) -> Option<i64> {
    let (_, code) = PICKLE_OPCODE_CONSTANTS
        .iter()
        .find(|(candidate, _)| *candidate == name)?;
    Some(value::bytes_new(code.to_vec()))
}

/// `pickle.__all__`: CPython's exported names, cached for identity.
///
/// `Lib/pickle.py` extends `__all__` with every uppercase name in the module,
/// which is how the opcode constants above become part of the export list.
fn pickle_all_list() -> i64 {
    const KEY: &str = "pickle.__all__";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let mut names = vec![
        "PickleError",
        "PicklingError",
        "UnpicklingError",
        "Pickler",
        "Unpickler",
        "dump",
        "dumps",
        "load",
        "loads",
        "HIGHEST_PROTOCOL",
        "DEFAULT_PROTOCOL",
    ];
    names.extend(PICKLE_OPCODE_CONSTANTS.iter().map(|(name, _)| *name));
    let values: Vec<i64> = names
        .iter()
        .map(|name| value::str_alloc((*name).to_string()))
        .collect();
    let roots = heap::root_values(&values);
    let list = value::list_new(values);
    let list_roots = heap::root_values(&[list]);
    globals::registry_set(KEY, list);
    heap::release_roots(list_roots);
    heap::release_roots(roots);
    list
}

/// `pickle.bytes_types`: `(bytes, bytearray)`, cached for identity.
fn pickle_bytes_types() -> i64 {
    const KEY: &str = "pickle.bytes_types";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let bytes_class = value::type_class(value::bytes_new(Vec::new()));
    let bytearray_class = value::type_class(value::bytearray_new(Vec::new()));
    let roots = heap::root_values(&[bytes_class, bytearray_class]);
    let tuple = value::tuple_new(vec![bytes_class, bytearray_class]);
    globals::registry_set(KEY, tuple);
    heap::release_roots(roots);
    tuple
}

/// `pickle.DEFAULT_PROTOCOL` for Hydro's HYD1 payloads, already encoded as a
/// tagged integer so every call site can return it directly.
fn pickle_default_protocol() -> i64 {
    encode_int(PICKLE_HIGHEST_PROTOCOL)
}

/// `pickle.decode_long(data)`: little-endian two's-complement integer.
fn pickle_decode_long(args: &[i64]) -> i64 {
    let operand = args.first().copied().unwrap_or(NONE);
    let bytes: Vec<u8> = if let Some(bytes) = value::as_bytes(operand) {
        bytes.to_vec()
    } else if let Some(bytes) = value::as_bytearray(operand) {
        bytes.clone()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "cannot convert '{}' object to bytes",
                value::type_name(operand)
            ),
        );
    };
    if bytes.is_empty() {
        return encode_int(0);
    }
    let unsigned = BigInt::from_bytes_le(Sign::Plus, &bytes);
    let value = if bytes.last().is_some_and(|byte| byte & 0x80 != 0) {
        unsigned - (BigInt::one() << (bytes.len() * 8))
    } else {
        unsigned
    };
    value::bigint_new(value)
}

/// Keyword adapter for the legacy `dispatch_kw` pickle arm: declared parameter
/// names were already bound by the generic binder, so any name left over
/// belongs to no pickle signature.
fn pickle_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    pickle_call(function, args)
}

/// Constants served outside the central spec: the protocol numbers, the
/// exported-name list and the opcode `bytes` values.
fn pickle_constant(module: &str, name: &str) -> Option<i64> {
    if module != "pickle" {
        return None;
    }
    match name {
        "HIGHEST_PROTOCOL" => Some(encode_int(PICKLE_HIGHEST_PROTOCOL)),
        "DEFAULT_PROTOCOL" => Some(pickle_default_protocol()),
        "bytes_types" => Some(pickle_bytes_types()),
        "__all__" => Some(pickle_all_list()),
        "PickleError" | "PicklingError" | "UnpicklingError" => Some(pickle_exception_class(name)),
        _ => pickle_opcode_constant(name),
    }
}

/// Class values that must be real cached classes rather than the
/// constructor-function placeholders the central spec declares.
fn pickle_getattr(name: &str) -> Option<i64> {
    match name {
        "Pickler" => Some(pickle_pickler_class()),
        "_Pickler" => Some(pickle_pickler_base_class()),
        "Unpickler" => Some(pickle_unpickler_class()),
        "_Unpickler" => Some(pickle_unpickler_base_class()),
        "PickleBuffer" => Some(pickle_buffer_class()),
        "PickleError" | "PicklingError" | "UnpicklingError" => Some(pickle_exception_class(name)),
        _ => None,
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(pickle_call),
    call_kw: Some(pickle_call_kw),
    constant_module: Some(pickle_constant),
    getattr: Some(pickle_getattr),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

