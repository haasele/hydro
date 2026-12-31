//! Builtin functions: `print`, `len`, `str`, `int`, `float`, `abs`, `range`,
//! `list`, `dict`, `sum`, `enumerate`, `zip`, `ord`, `chr`, `hex`, `bin`,
//! `oct`, `divmod`, `callable` (ARCHITECTURE §3.2).

use std::cell::Cell;
use std::io::Write as _;

use hydro_ir::{stdlib, BinOp, Builtin, MethodKind, ParamKind, UnOp};
use num_bigint::{BigInt, Sign};

use super::compile_runtime;
use crate::container;
use crate::core::{globals, trace};
use crate::exc::{
    self, ATTRIBUTE_ERROR, IMPORT_ERROR, NAME_ERROR, NOT_IMPLEMENTED_ERROR, OS_ERROR,
    OVERFLOW_ERROR, RUNTIME_ERROR, TYPE_ERROR, VALUE_ERROR, ZERO_DIVISION_ERROR,
};
use crate::format;
use crate::iter;
use crate::methods;
use crate::modules;
use crate::ops;
use crate::value::{self, FunctionBody, NONE};

/// `2^63` as `f64`, the first float outside the `i64` range.
const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;

/// Renders `argv` like Python's `print`: `str()` per argument, single spaces.
fn render_args(argv: &[i64]) -> String {
    let mut out = String::new();
    for (index, value) in argv.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        out.push_str(&value::to_string(*value));
    }
    out
}

/// Writes `text` to the process' standard output and flushes it.
fn write_native_stdout(text: &str) -> i64 {
    // Encode through the validated UTF-8 path: a lone surrogate is not
    // representable and must raise CPython's `UnicodeEncodeError` instead of
    // exposing the internal mirror code point's UTF-8 bytes.
    let bytes = match value::encode_file_text(text, value::FileEncoding::Utf8) {
        Ok(bytes) => bytes,
        Err(error) => return value::raise_file_error(error),
    };
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    let _ = stdout.write_all(&bytes);
    let _ = stdout.flush();
    NONE
}

/// Writes `text` to the current `sys.stdout`.
///
/// The native descriptor is used only while `sys.stdout` still resolves to the
/// original standard stream (the common case). A rebinding such as
/// `contextlib.redirect_stdout` or `test.support.captured_stdout` installs a
/// different object, which receives the text through its `write` method — and
/// its `flush` when the caller asked for one.
fn write_default_stdout(text: String, flush: bool) -> i64 {
    // A program rebinding (`contextlib.redirect_stdout`, `test.support
    // .captured_stdout`) is stored as the `sys.stdout` attribute override;
    // without one, `sys.stdout` is still the original native stream.
    let file = match globals::attribute_override("sys", "stdout") {
        Some(file) => file,
        None => return write_native_stdout(&text),
    };
    if let Some(stream) = value::as_std_stream(file) {
        if stream.fd() == 1 {
            return write_native_stdout(&text);
        }
    }
    let written = value::str_alloc(text);
    let roots = crate::heap::root_values(&[file, written]);
    let arguments = [written];
    let _ = methods::call(
        file,
        b"write".as_ptr(),
        "write".len(),
        arguments.len(),
        arguments.as_ptr(),
    );
    if !exc::pending() && flush {
        let _ = methods::call(file, b"flush".as_ptr(), "flush".len(), 0, std::ptr::null());
    }
    crate::heap::release_roots(roots);
    NONE
}

/// `print(*argv)`: space-separated `str()` output plus a newline, written to
/// the current `sys.stdout`. Returns `None`.
pub(crate) fn print(argc: usize, argv: *const i64) -> i64 {
    if let Some(overridden) = crate::core::globals::attribute_override("builtins", "print") {
        let same_builtin = value::as_function(overridden).is_some_and(|function| {
            matches!(&function.body, value::FunctionBody::Builtin(Builtin::Print))
        });
        if !same_builtin {
            return call(overridden, argc, argv);
        }
    }
    let args: &[i64] = if argc == 0 || argv.is_null() {
        &[]
    } else {
        // SAFETY: ABI contract: `argv` points at `argc` readable tagged values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let mut text = render_args(args);
    text.push('\n');
    write_default_stdout(text, false)
}

/// `print(*args, sep=..., end=..., file=..., flush=...)`.
///
/// `sep`/`end` must be `str` or `None` (the defaults); `file` defaults to
/// stdout and may be any file-like object reachable through its `write`
/// method; `flush` calls `flush()` on the target after writing. Unknown
/// keywords and invalid values report a tagged `TypeError` before any output
/// is produced.
pub(crate) fn print_with_keywords(
    argc: usize,
    argv: *const i64,
    keywords: &[(String, i64)],
) -> i64 {
    let mut sep = String::from(" ");
    let mut end = String::from("\n");
    let mut file = NONE;
    let mut flush = false;
    for (name, argument) in keywords {
        match name.as_str() {
            "sep" | "end" => {
                let slot = if name == "sep" { &mut sep } else { &mut end };
                if *argument == NONE {
                    *slot = if name == "sep" {
                        String::from(" ")
                    } else {
                        String::from("\n")
                    };
                    continue;
                }
                let Some(text) = value::as_str(*argument) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "{name} must be None or a string, not {}",
                            value::type_name(*argument)
                        ),
                    );
                };
                *slot = text.to_string();
            }
            "file" => file = *argument,
            "flush" => flush = value::truthy(*argument),
            _ => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("print() got an unexpected keyword argument '{name}'"),
                )
            }
        }
    }
    let args: &[i64] = if argc == 0 || argv.is_null() {
        &[]
    } else {
        // SAFETY: ABI contract: `argv` points at `argc` readable tagged values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let mut text = String::new();
    for (index, argument) in args.iter().enumerate() {
        if index > 0 {
            text.push_str(&sep);
        }
        text.push_str(&value::to_string(*argument));
    }
    text.push_str(&end);
    if file == NONE {
        // `file` not supplied: write to the current `sys.stdout`, which a
        // program may have rebound (`contextlib.redirect_stdout`). The native
        // descriptor stays the fast path only while it is still the original
        // stream; an explicit `flush=True` reaches a rebound object too.
        return write_default_stdout(text, flush);
    }
    let written = value::str_alloc(text);
    let arguments = [written];
    let _ = crate::methods::call(
        file,
        b"write".as_ptr(),
        5,
        arguments.len(),
        arguments.as_ptr(),
    );
    if exc::pending() {
        return NONE;
    }
    if flush {
        let _ = crate::methods::call(file, b"flush".as_ptr(), 5, 0, std::ptr::null());
        if exc::pending() {
            return NONE;
        }
    }
    NONE
}

/// `str(v)` as a fresh string object.
pub(crate) fn to_str(v: i64) -> i64 {
    // A class renders through its metaclass's overridden `__repr__`
    // (`type(cls).__str__` falls back to `repr(cls)` in CPython), so
    // `str(EnumClass)` is `<enum 'Name'>`.
    let already_pending = exc::pending();
    if value::as_class(v).is_some() {
        if let Some(rendered) = methods::metaclass_class_repr(v) {
            if !already_pending && exc::pending() {
                return NONE;
            }
            return class_repr_string(rendered);
        }
    }
    // A pending exception may already be set when its own value is being
    // rendered (tracebacks, tests); only a failure introduced by rendering
    // this value suppresses the result.
    let already_pending = exc::pending();
    let rendered = value::to_string(v);
    if !already_pending && exc::pending() {
        return NONE;
    }
    value::str_alloc(rendered)
}

/// Checks that a metaclass `__repr__` returned a string, like CPython.
fn class_repr_string(rendered: i64) -> i64 {
    match value::as_str(rendered) {
        Some(text) => value::str_alloc(text.to_string()),
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "__repr__ returned non-string (type {})",
                value::type_name_of(rendered)
            ),
        ),
    }
}

/// `str(bytes_like, encoding[, errors])`: decodes through `_codecs.decode`.
///
/// The object is checked before the codec arguments, matching CPython:
/// a `str` object reports `decoding str is not supported` and any other
/// non-bytes value reports `decoding to str: need a bytes-like object`.
/// `bytes`/`bytearray` are passed through to the codec, a `memoryview` is
/// materialized as `bytes` first. Encoding lookup and decode failures come
/// from the codec, so unknown names stay `LookupError` and malformed input
/// raises `UnicodeDecodeError` from the chosen error handler.
fn str_decode(args: &[i64]) -> i64 {
    if value::as_str(args[0]).is_some() {
        return exc::raise_with_message(TYPE_ERROR, "decoding str is not supported");
    }
    let mut source = args[0];
    // A `bytearray` payload must not be aliased across the decode: a custom
    // error handler runs Python code that can resize it. Copy to `bytes`.
    if let Some(data) = value::as_bytearray(source) {
        source = value::bytes_new(data.clone());
    } else if value::as_bytes(source).is_none() {
        let Some(view) = value::as_memoryview(source) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "decoding to str: need a bytes-like object, {} found",
                    value::type_name(source)
                ),
            );
        };
        match value::memoryview_bytes(view) {
            Ok(bytes) => source = value::bytes_new(bytes),
            Err(message) => return exc::raise_with_message(VALUE_ERROR, message),
        }
    }
    let mut call_args = vec![source];
    for (name, argument) in [
        ("encoding", args.get(1).copied()),
        ("errors", args.get(2).copied()),
    ] {
        let Some(argument) = argument else {
            continue;
        };
        if value::as_str(argument).is_none() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "str() argument '{name}' must be str, not {}",
                    value::type_name(argument)
                ),
            );
        }
        call_args.push(argument);
    }
    // The decoded object (and the codec arguments) must survive a custom
    // error handler that runs Python code and may trigger a collection.
    let roots = crate::heap::root_values(&call_args);
    let result = modules::codecs::call("decode", &call_args);
    crate::heap::release_roots(roots);
    result
}

/// `repr(v)` as a fresh string object.
pub(crate) fn to_repr(v: i64) -> i64 {
    let already_pending = exc::pending();
    if value::as_class(v).is_some() {
        if let Some(rendered) = methods::metaclass_class_repr(v) {
            if !already_pending && exc::pending() {
                return NONE;
            }
            return class_repr_string(rendered);
        }
    }
    let rendered = value::repr(v);
    if !already_pending && exc::pending() {
        return NONE;
    }
    value::str_alloc(rendered)
}

/// `ascii(v)`: `repr(v)` with every non-ASCII character escaped.
///
/// The escapes match CPython's `ascii()`: `\xNN` for code points up to
/// `0xff`, `\uNNNN` up to `0xffff` and `\U000NNNNN` above.
pub(crate) fn to_ascii(v: i64) -> i64 {
    value::str_alloc(ascii_escape(&value::repr(v)))
}

/// Escapes the non-ASCII characters of an already rendered `repr` string.
fn ascii_escape(repr: &str) -> String {
    let mut out = String::with_capacity(repr.len() + 8);
    for character in repr.chars() {
        let code = character as u32;
        if code < 0x80 {
            out.push(character);
        } else if code <= 0xff {
            out.push_str(&format!("\\x{code:02x}"));
        } else if code <= 0xffff {
            out.push_str(&format!("\\u{code:04x}"));
        } else {
            out.push_str(&format!("\\U{code:08x}"));
        }
    }
    out
}

/// `hash(v)`: the runtime's dict-key hash mapped into a non-negative tagged
/// integer.
///
/// Equal values hash equally (`1`, `1.0` and `True` share a hash) and
/// unhashable values raise `TypeError`, matching their use as dict keys. The
/// value is deterministic per process but implementation-defined and not
/// reproducible against CPython.
pub(crate) fn hash(v: i64) -> i64 {
    // Ordinary objects and weak references to them are most of what sets and
    // dicts of instances hold. An instance that wraps a builtin value keeps it
    // in a reserved attribute and takes the long way below.
    if let Some(instance) = value::as_instance(v) {
        if !value::instance_has_reserved_attrs(v) {
            if value::class_hash_is_identity(instance.class) {
                return ops::int_result((container::identity_hash(v) >> 4) as i64);
            }
            if let Some(result) = modules::weakref::exact_reference_hash(instance.class, v) {
                return result;
            }
        }
    }
    // Native complex values hash by their components, so `complex(2, 0)` lands
    // in the same bucket as `2` and `2.0`.
    if let Some(data) = value::as_complex(v) {
        let (real, imag) = (data.real, data.imag);
        return ops::int_result(container::py_hash_complex(
            real,
            imag,
            container::identity_hash(v),
        ));
    }
    // Numbers use CPython's documented hash algorithm so equal int/float/
    // Decimal/Fraction values share a hash.
    if let Some(result) = container::py_numeric_hash(v) {
        return ops::int_result(result);
    }
    if let Some(tuple) = modules::extension::ext_tuple(v) {
        let roots = crate::heap::root_values(&[tuple]);
        let result = hash(tuple);
        crate::heap::release_roots(roots);
        return result;
    }
    // An int/float subclass instance carries the builtin value as its scalar
    // payload and hashes exactly like it unless the class overrides
    // `__hash__`.
    if let Some(payload) = value::scalar_payload(v) {
        if payload != v {
            if let Some(result) = container::py_numeric_hash(payload) {
                return ops::int_result(result);
            }
        }
    }
    if is_complex_instance(v) {
        let (real, imag) = complex_components(v).unwrap_or((0.0, 0.0));
        return ops::int_result(container::py_hash_complex(
            real,
            imag,
            container::identity_hash(v),
        ));
    }
    if let Some(view) = value::as_memoryview(v) {
        let hold = if view.readonly && !view.released && view.cached_hash.is_none() {
            value::hold_buffer_export(view.buffer)
        } else {
            0
        };
        if hold != 0 {
            // CPython validates the exporter's own hash protocol before the
            // view bytes; a re-entrant exporter hook may release/resize it.
            let _ = hash(view.buffer);
            if exc::pending() {
                value::release_buffer_export(hold);
                return NONE;
            }
        }
        let result = match value::memoryview_hash(v) {
            Ok(hash) => ops::int_result(if hash == -1 { -2 } else { hash }),
            Err(message) => exc::raise_with_message(VALUE_ERROR, message),
        };
        if hold != 0 {
            value::release_buffer_export(hold);
        }
        return result;
    }
    if let Some(name) = container::unhashable_name(v) {
        return exc::raise_with_message(TYPE_ERROR, &container::unhashable_message(name));
    }
    // A user class (including the native `Decimal`/`Fraction` types) defines
    // its hash through the `__hash__` slot; the normalized result is the
    // value `hash()` returns.
    if let Some(instance) = value::as_instance(v) {
        // A `str`/`bytes` subclass that only inherits the builtin `__hash__`
        // must hash like the wrapped value (SipHash), not through the copied
        // slot wrapper; fall through to the payload branches below. An
        // override in the subclass or a user base still wins.
        let inherits_builtin_scalar_hash = matches!(
            value::class_lookup_owner(instance.class, "__hash__"),
            Some(owner)
                if owner == value::native_class("str") || owner == value::native_class("bytes")
        );
        if !inherits_builtin_scalar_hash {
            if value::class_hash_is_identity(instance.class) {
                return ops::int_result((container::identity_hash(v) >> 4) as i64);
            }
            if value::class_lookup(instance.class, "__hash__").is_some() {
                let result = methods::call(
                    v,
                    b"__hash__".as_ptr(),
                    "__hash__".len(),
                    0,
                    std::ptr::null(),
                );
                if exc::pending() {
                    return NONE;
                }
                if let Some(n) = value::as_integer(result) {
                    return ops::int_result(if n == -1 { -2 } else { n });
                }
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'__hash__' method should return an integer, not {}",
                        value::type_name_of(result)
                    ),
                );
            }
        }
    }
    // CPython's `hash(str)`/`hash(bytes)` is SipHash-1-3 with the fixed
    // disabled-randomization secret. Programs can print a hash (attrs' `__hash__`
    // hashes a generated name into its tuple), so the value must match the
    // oracle, and dict/set buckets use this same value so a user `__hash__`
    // returning `hash(text)` lands in the text's bucket.
    if let Some(text) = value::as_str(v) {
        return ops::int_result(container::py_hash_bytes(text.as_bytes()));
    }
    if let Some(bytes) = value::as_bytes(v) {
        return ops::int_result(container::py_hash_bytes(bytes));
    }
    // CPython's `tuplehash`: combine each element's hash with the XXH3-derived
    // primes, rotate, and fold in the length. Element hashes go through the full
    // `hash()` protocol (so a string element matches the oracle).
    if let Some(items) = value::as_tuple(v) {
        const XXPRIME_1: u64 = 11_400_714_785_074_694_791;
        const XXPRIME_2: u64 = 14_029_467_366_897_019_727;
        const XXPRIME_5: u64 = 2_870_177_450_012_600_261;
        let mut acc: u64 = XXPRIME_5;
        for &item in items {
            let element = hash(item);
            if exc::pending() {
                return NONE;
            }
            let Some(lane) = value::as_integer(element) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "an integer is required for the tuple hash",
                );
            };
            acc = acc.wrapping_add((lane as u64).wrapping_mul(XXPRIME_2));
            acc = acc.rotate_left(31);
            acc = acc.wrapping_mul(XXPRIME_1);
        }
        acc = acc.wrapping_add((items.len() as u64) ^ (XXPRIME_5 ^ 3_527_539));
        let result = if acc == u64::MAX {
            1_546_275_796
        } else {
            acc as i64
        };
        return ops::int_result(result);
    }
    // Exception instances inherit `object.__hash__` by default: match the
    // environment's shifted identity hash directly (the key_hash fallback
    // below is already shifted, so do not shift it a second time).
    if let Some(exception) = value::as_exc_instance(v) {
        if value::class_hash_is_identity(exception.class) {
            return ops::int_result((container::identity_hash(v) >> 4) as i64);
        }
    }
    // Everything else keeps the runtime's deterministic key hash, which is
    // consistent with dict/set membership; drop the low 4 bits so it fits the
    // tagged integer.
    ops::int_result((container::key_hash(v) >> 4) as i64)
}

/// `id(v)`: the value's identity as an integer.
///
/// Heap values report their runtime address with the tag bits masked off;
/// tagged immediates (`int`, `bool`, `None`, ...) are mapped injectively away
/// from the heap tag. This is the same encoding `builtins.id` uses, so both
/// spellings return the same number for a value and the number never collides
/// between an immediate and a heap object.
pub(crate) fn id_value(v: i64) -> i64 {
    if value::is_heap(v) {
        return ops::int_result(v & !value::TAG_MASK);
    }
    ops::int_result((v as u64 ^ 0x9e37_79b9_7f4a_7c17u64) as i64)
}

/// Calls an instance's own `__len__` when its class supplies one.
///
/// A subclass that inherits the builtin slot (`class L(list)`) keeps the native
/// payload path; a class that defines `__len__` itself (or installs it at
/// runtime, as pytz's `LazyList` does) decides the length.
fn instance_len(v: i64) -> Option<i64> {
    let instance = value::as_instance(v)?;
    let owner = value::class_lookup_owner(instance.class, "__len__")?;
    if value::is_cached_type_class(owner) {
        return None;
    }
    Some(match value::class_lookup(instance.class, "__len__")? {
        value::ClassEntry::Method(MethodKind::Normal, function) => {
            if !value::function_signature(function).is_empty()
                && value::function_full_entry(function) != 0
            {
                methods::call_user_method(
                    v,
                    instance.class,
                    MethodKind::Normal,
                    function,
                    "__len__",
                    &[],
                    &[],
                )
            } else {
                let arguments = [v];
                call(function, 1, arguments.as_ptr())
            }
        }
        value::ClassEntry::Attr(entry) => {
            if let Some(bound) = methods::descriptor_get(entry, v, instance.class) {
                if exc::pending() {
                    return Some(NONE);
                }
                call(bound, 0, std::ptr::null())
            } else if !value::function_signature(entry).is_empty()
                && value::function_full_entry(entry) != 0
            {
                methods::call_user_method(
                    v,
                    instance.class,
                    MethodKind::Normal,
                    entry,
                    "__len__",
                    &[],
                    &[],
                )
            } else {
                let arguments = [v];
                call(entry, 1, arguments.as_ptr())
            }
        }
        _ => return None,
    })
}

/// Validates a user `__len__` result: a non-negative `Py_ssize_t`-sized
/// integer, reporting CPython's error for a negative or non-integer value.
fn checked_len_result(result: i64) -> Option<i64> {
    if let Some(length) = value::as_integer(result) {
        if length < 0 {
            exc::raise_with_message(VALUE_ERROR, "__len__() should return >= 0");
            return None;
        }
        return Some(length);
    }
    if let Some(big) = value::as_bigint(result) {
        if big.sign() == Sign::Minus {
            exc::raise_with_message(VALUE_ERROR, "__len__() should return >= 0");
        } else {
            exc::raise_with_message(
                OVERFLOW_ERROR,
                "cannot fit 'int' into an index-sized integer",
            );
        }
        return None;
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(result)
        ),
    );
    None
}

/// `len(v)`: strings count Unicode scalar values, lists/tuples their elements
/// and dicts their keys.
pub(crate) fn len(v: i64) -> i64 {
    if let Some(result) = crate::modules::collections::deque_exact_len(v) {
        return result;
    }
    if let Some(result) = instance_len(v) {
        if exc::pending() {
            return NONE;
        }
        return match checked_len_result(result) {
            Some(length) => ops::int_result(length),
            None => NONE,
        };
    }
    if let Some(len) = value::str_len(v) {
        return ops::int_result(len as i64);
    }
    if let Some(items) = value::as_list(v) {
        return ops::int_result(items.len() as i64);
    }
    if let Some(bytes) = value::as_bytes(v) {
        return ops::int_result(bytes.len() as i64);
    }
    if let Some(view) = value::as_memoryview(v) {
        if view.released {
            return exc::raise_with_message(exc::VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        return ops::int_result(view.len() as i64);
    }
    if let Some(view) = value::as_dict_view(v) {
        return ops::int_result(container::dict_view_len(view) as i64);
    }
    if let Some(dict) = value::dict_data(v) {
        return ops::int_result(dict.len() as i64);
    }
    if let Some((pairs, _)) = value::as_defaultdict(v) {
        return ops::int_result(pairs.len() as i64);
    }
    if let Some(items) = value::as_tuple(v) {
        return ops::int_result(items.len() as i64);
    }
    if let Some(data) = value::set_data(v) {
        return ops::int_result(data.len() as i64);
    }
    // `argparse.Namespace` is a native attribute bag whose namespace size is
    // its number of attributes.
    if let Some(pairs) = value::as_namespace(v) {
        return ops::int_result(pairs.len() as i64);
    }
    if let Some(bounds) = value::range_bounds(v) {
        // CPython's `sq_length` converts the arbitrary-precision length with
        // `PyLong_AsSsize_t`: a range longer than `sys.maxsize` raises even
        // though its members and slices stay usable.
        let Some(len) = value::range_length_i64(&bounds) else {
            return exc::raise_with_message(
                exc::OVERFLOW_ERROR,
                "Python int too large to convert to C ssize_t",
            );
        };
        return ops::int_result(len);
    }
    if let Some(instance) = value::as_instance(v) {
        if let Some(value::ClassEntry::Method(MethodKind::Normal, function)) =
            value::class_lookup(instance.class, "__len__")
        {
            let arguments = [v];
            let result = call(function, 1, arguments.as_ptr());
            if exc::pending() {
                return NONE;
            }
            return match checked_len_result(result) {
                Some(length) => ops::int_result(length),
                None => NONE,
            };
        }
    }
    // A class object is an instance of its metaclass: `len(SomeEnum)` resolves
    // `EnumMeta.__len__`, not a class-body `__len__` (which describes instances).
    if value::as_class(v).is_some() {
        let metaclass = value::class_metaclass(v);
        if metaclass != NONE {
            if let Some(value::ClassEntry::Method(MethodKind::Normal, function)) =
                value::class_lookup(metaclass, "__len__")
            {
                let arguments = [v];
                let result = call(function, 1, arguments.as_ptr());
                if exc::pending() {
                    return NONE;
                }
                return match checked_len_result(result) {
                    Some(length) => ops::int_result(length),
                    None => NONE,
                };
            }
        }
    }
    if let Some(tuple) = modules::extension::ext_tuple(v) {
        return len(tuple);
    }
    let type_name = value::instance_class_name(v).unwrap_or_else(|| value::type_name(v));
    exc::raise_with_message(
        TYPE_ERROR,
        &format!("object of type '{}' has no len()", type_name),
    )
}

/// `ord(c)`: the scalar value of a one-character string or bytes-like value.
///
/// CPython accepts a one-character `str` (its Unicode code point), or a
/// one-byte `bytes`/`bytearray` (its byte value). Any other length raises the
/// "expected a character" `TypeError`, as does a value of another type.
pub(crate) fn ord_value(v: i64) -> i64 {
    // `bytes`/`bytearray` first, like CPython's `builtin_ord`: the payload is
    // a single byte whose unsigned value is the result.
    if let Some(bytes) = value::as_bytes(v) {
        return match bytes {
            [byte] => ops::int_result(i64::from(*byte)),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "ord() expected a character, but string of length {} found",
                    bytes.len()
                ),
            ),
        };
    }
    // Code-point view: lone surrogates are stored as mirror scalars, so the
    // raw UTF-8 view would report the wrong length/value for them.
    let Some(codes) = value::as_str_codes(v) else {
        // CPython 3.14 accepts a bytes-like of length 1 as well
        // (`ord(b'1') == 49`); the length error uses the "string of length N"
        // wording, while every other type keeps the generic message.
        if let Some(bytes) = value::as_bytes(v) {
            return match bytes {
                [byte] => ops::int_result(*byte as i64),
                _ => exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "ord() expected a character, but string of length {} found",
                        bytes.len()
                    ),
                ),
            };
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "ord() expected string of length 1, but {} found",
                value::type_name(v)
            ),
        );
    };
    match codes.as_slice() {
        [code] => ops::int_result(*code as i64),
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "ord() expected a character, but string of length {} found",
                codes.len()
            ),
        ),
    }
}

/// `chr(i)`: the one-character string for a Unicode code point.
///
/// `i` must be an integer in `0..=0x10FFFF`. Surrogate code points are valid
/// arguments, exactly as in CPython; the payload stores them through the
/// surrogate-preserving encoding. A non-integer argument raises `TypeError`, an
/// out-of-range code point `ValueError`.
pub(crate) fn chr_value(v: i64) -> i64 {
    let Some(code) = value::as_integer(v) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "chr() argument must be an int, not '{}'",
                value::type_name(v)
            ),
        );
    };
    if !(0..=0x10FFFF).contains(&code) {
        return exc::raise_with_message(VALUE_ERROR, "chr() arg not in range(0x110000)");
    }
    // Surrogate code points are valid `chr()` arguments; the string stores
    // them through the surrogate-preserving encoding.
    value::str_alloc(value::str_from_codes([code as u32]))
}

/// Shared implementation of `hex`, `bin` and `oct`: the `radix` spelling of
/// `v` with `prefix` and a leading `-` for negative values.
///
/// Exact integers (tagged `int`, `bool` and heap `BigInt`) produce their full
/// digit sequence; every other type raises the same `TypeError` CPython
/// reports for a missing `__index__`.
fn radix_literal(v: i64, radix: u32, prefix: &str) -> i64 {
    // `bin`/`oct`/`hex` take `PyNumber_Index`, so a user class participates
    // through `__index__` (never `__int__`): `oct(AllTests())` records the
    // `__index__` call in `test_class.py`'s `testUnaryOps`.
    let number = match container::index_bigint(v) {
        Ok(Some(number)) => number,
        Ok(None) => {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name_of(v)
                ),
            )
        }
        // The `__index__` call raised (including its own TypeError for a
        // non-integer result); keep that exception.
        Err(()) => return NONE,
    };
    let sign = if number.sign() == num_bigint::Sign::Minus {
        "-"
    } else {
        ""
    };
    let digits = number.magnitude().to_str_radix(radix);
    value::str_alloc(format!("{sign}{prefix}{digits}"))
}

/// `hex(v)`: `0x`-prefixed lowercase hexadecimal.
pub(crate) fn hex_value(v: i64) -> i64 {
    radix_literal(v, 16, "0x")
}

/// `bin(v)`: `0b`-prefixed binary.
pub(crate) fn bin_value(v: i64) -> i64 {
    radix_literal(v, 2, "0b")
}

/// `oct(v)`: `0o`-prefixed octal.
pub(crate) fn oct_value(v: i64) -> i64 {
    radix_literal(v, 8, "0o")
}

/// Tries `v.__int__()` / `v.__index__()` for the `int()` conversion protocol.
///
/// The special method is looked up the way CPython looks it up: through the
/// receiver's class for instances, through the metaclass for class objects,
/// and through the extension's attribute surface for opaque extension values.
/// A missing method clears the `AttributeError` and returns `None`; any other
/// exception propagates. A result that is not an exact integer reports the
/// protocol's `TypeError` (CPython still *accepts* `bool` there, deprecating
/// it, so that case converts silently).
fn int_special_method(v: i64, name: &str) -> Option<i64> {
    let result = methods::call(v, name.as_ptr(), name.len(), 0, std::ptr::null());
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            exc::clear();
            return None;
        }
        return Some(NONE);
    }
    if let Some(n) = value::as_integer(result) {
        return Some(ops::int_result(n));
    }
    if let Some(n) = value::as_bigint(result) {
        return Some(value::bigint_new(n.clone()));
    }
    Some(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{name} returned non-int (type {})",
            value::type_name_of(result)
        ),
    ))
}

/// `int(v)`.
pub(crate) fn to_int(v: i64) -> i64 {
    if let Some(n) = value::as_integer(v) {
        return ops::int_result(n);
    }
    // Integers outside `i64` keep their exact value.
    if let Some(n) = value::as_bigint(v) {
        return value::bigint_new(n.clone());
    }
    if let Some(f) = value::as_float(v) {
        if f.is_nan() {
            return exc::raise_with_message(VALUE_ERROR, "cannot convert float NaN to integer");
        }
        if f.is_infinite() {
            return exc::raise_with_message(
                OVERFLOW_ERROR,
                "cannot convert float infinity to integer",
            );
        }
        if !(-TWO_POW_63..TWO_POW_63).contains(&f) {
            // Large finite floats convert exactly instead of overflowing.
            return match value::bigint_from_f64_trunc(f) {
                Some(n) => value::bigint_new(n),
                None => exc::raise_with_message(OVERFLOW_ERROR, "integer overflow"),
            };
        }
        // `int()` truncates toward zero.
        return ops::int_result(f.trunc() as i64);
    }
    if let Some((text, display)) = int_literal_text(v) {
        return match parse_decimal_literal(&text) {
            Some(n) => value::bigint_new(n),
            None => exc::raise_with_message(
                VALUE_ERROR,
                &format!("invalid literal for int() with base 10: {display}"),
            ),
        };
    }
    // CPython's conversion protocol: `__int__` first, then `__index__`, on
    // instances, class objects (via the metaclass) and extension values.
    if let Some(result) = int_special_method(v, "__int__") {
        return result;
    }
    if let Some(result) = int_special_method(v, "__index__") {
        return result;
    }
    // CPython names the class of an instance but reports `type` for a class
    // object that defines no conversion protocol.
    let type_name = if value::as_class(v).is_some() {
        "type".to_string()
    } else {
        value::type_name_of(v)
    };
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            type_name
        ),
    )
}

/// The text operand of `int(string_or_bytes, base)` and the repr CPython
/// embeds in `invalid literal` messages.
///
/// Bytes-like input must decode as UTF-8 to form digits; invalid UTF-8 is
/// returned as empty text so the caller reports the `b'...'` repr as an
/// invalid literal, exactly like CPython. A `bytearray` operand is formatted
/// as `b'...'` too (CPython never prints `bytearray(...)` here). `memoryview`
/// and `array.array` participate through their buffer contents for the
/// implicit-base constructor (`int(memoryview(b'23'))`).
fn int_literal_text(v: i64) -> Option<(String, String)> {
    if let Some(text) = value::as_str(v) {
        return Some((text.to_string(), value::repr(v)));
    }
    let bytes = if let Some(bytes) = value::as_bytes(v) {
        bytes.to_vec()
    } else if let Some(view) = value::as_memoryview(v) {
        // A released (or otherwise unreadable) view is not bytes-like input;
        // fall through so `int()` reports the ordinary type error.
        match value::memoryview_bytes(view) {
            Ok(bytes) => bytes,
            Err(_) => return None,
        }
    } else {
        crate::modules::array_mod::buffer_snapshot(v)?
    };
    let display = value::repr(value::bytes_new(bytes.clone()));
    match std::str::from_utf8(&bytes) {
        Ok(text) => Some((text.to_string(), display)),
        Err(_) => Some((String::new(), display)),
    }
}

/// Whether `v` is one of the string operands CPython accepts with an explicit
/// base. Buffers (`memoryview`, `array.array`) are accepted only by the
/// implicit-base constructor; `int(buffer, base)` raises `TypeError`.
fn int_string_operand(v: i64) -> bool {
    value::as_str(v).is_some() || value::as_bytes(v).is_some()
}

/// Validates PEP 515 digit separators and returns the digits without
/// underscores, or `None` when the placement is invalid.
///
/// An underscore is accepted only between two digits. `prefix_before` marks
/// the case where a base prefix (`0x`, `0o`, `0b`) immediately precedes the
/// run, which CPython treats as an adjacent digit for this purpose
/// (`0x_f` is valid, `0x_` and `0x__f` are not).
fn strip_digit_separators(digits: &str, radix: u32, prefix_before: bool) -> Option<String> {
    if digits.is_empty() {
        return None;
    }
    let digit_value = |ch: char| {
        if radix == 10 {
            decimal_digit_value(ch)
        } else {
            ch.to_digit(radix)
        }
    };
    let chars: Vec<char> = digits.chars().collect();
    let mut out = String::with_capacity(digits.len());
    let mut previous_is_digit = prefix_before;
    for (index, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !previous_is_digit {
                return None;
            }
            chars.get(index + 1).and_then(|next| digit_value(*next))?;
            previous_is_digit = false;
        } else {
            let value = digit_value(ch)?;
            out.push(char::from_digit(value, radix)?);
            previous_is_digit = true;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Decimal value of a Unicode `Nd` (decimal digit) character.
///
/// CPython's `int()` accepts any Unicode decimal digit for base 10 (and for
/// base 0 when no radix prefix selects a different base), e.g.
/// `int('१२३') == 123`. Rust's `char::to_digit` is ASCII-only, so the
/// contiguous `Nd` blocks are listed by their zero code point.
fn decimal_digit_value(ch: char) -> Option<u32> {
    let code = ch as u32;
    if ('0' as u32..='9' as u32).contains(&code) {
        return Some(code - '0' as u32);
    }
    const STARTS: &[u32] = &[
        0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
        0x0D66, 0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0,
        0x1A80, 0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0,
        0xAA50, 0xABF0, 0xFF10, 0x104A0, 0x10D30, 0x11066, 0x110F0, 0x11136, 0x111D0, 0x112F0,
        0x11450, 0x114D0, 0x11650, 0x116C0, 0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0,
        0x11F50, 0x16A60, 0x16AC0, 0x16B50, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140,
        0x1E2F0, 0x1E4F0, 0x1E950, 0x1FBF0,
    ];
    STARTS
        .iter()
        .find_map(|&start| (start..start + 10).contains(&code).then(|| code - start))
}

/// Parses the base-10 literal grammar of `int(text)` (no base prefix, but
/// PEP 515 underscores between digits, including `int('0_100')`).
fn parse_decimal_literal(text: &str) -> Option<BigInt> {
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let digits = strip_digit_separators(digits, 10, false)?;
    value::bigint_from_radix(&digits, 10, negative)
}

/// `int(string, base)` for an explicit base (2..36, or 0 with prefixes).
fn to_int_base(value_arg: i64, base_arg: i64) -> i64 {
    if base_arg == NONE {
        return to_int(value_arg);
    }
    let base = match value::as_integer(base_arg) {
        Some(base) => base,
        // An arbitrarily large integer base is still an integer: CPython
        // reports the out-of-range `ValueError`, not the type error.
        None if value::as_bigint(base_arg).is_some() => {
            return exc::raise_with_message(VALUE_ERROR, "int() base must be >= 2 and <= 36, or 0");
        }
        // `__index__` objects (and int subclasses) are valid bases.
        None => match int_special_method(base_arg, "__index__") {
            Some(converted) if exc::pending() => return converted,
            Some(converted) => match value::as_integer(converted) {
                Some(base) => base,
                None => {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        "int() base must be >= 2 and <= 36, or 0",
                    );
                }
            },
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "int() base must be an integer, not '{}'",
                        value::type_name(base_arg)
                    ),
                );
            }
        },
    };
    if base == 10 {
        // An explicit base only accepts strings and bytes (CPython:
        // "int() can't convert non-string with explicit base"); in particular
        // it never runs the `__int__`/`__index__` protocol, and it rejects
        // buffer objects such as `memoryview`/`array.array`.
        if int_string_operand(value_arg) {
            return to_int(value_arg);
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            "int() can't convert non-string with explicit base",
        );
    }
    if !(base == 0 || (2..=36).contains(&base)) {
        return exc::raise_with_message(VALUE_ERROR, "int() base must be >= 2 and <= 36, or 0");
    }
    if !int_string_operand(value_arg) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "int() can't convert non-string with explicit base",
        );
    }
    let Some((text, display)) = int_literal_text(value_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "int() can't convert non-string with explicit base",
        );
    };
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    // Resolve the radix and the digit run, remembering whether an explicit
    // base prefix precedes it (PEP 515 allows one underscore immediately after
    // the prefix: `0x_f`, `0b_0`).
    let (radix, digits, after_prefix) = if base == 0 {
        if let Some(rest) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            (16, rest, true)
        } else if let Some(rest) = digits
            .strip_prefix("0o")
            .or_else(|| digits.strip_prefix("0O"))
        {
            (8, rest, true)
        } else if let Some(rest) = digits
            .strip_prefix("0b")
            .or_else(|| digits.strip_prefix("0B"))
        {
            (2, rest, true)
        } else if digits.len() > 1 && digits.starts_with('0') {
            // Old-style octal literals are invalid in Python 3. A leading zero
            // is accepted only when the entire literal is zero (`000`,
            // `0_0_0`); the separator pass below still validates placement.
            if !digits.chars().all(|ch| ch == '0' || ch == '_') {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("invalid literal for int() with base {base}: {display}"),
                );
            }
            (10, digits, false)
        } else {
            (10, digits, false)
        }
    } else {
        // An explicit base still accepts the matching radix prefix:
        // `int("0xa", 16)`, `int("0o10", 8)` and `int("0b10", 2)` are valid.
        // A non-matching prefix is left in place (`0b10` is a hex literal
        // when the base is 16).
        let radix = base as u32;
        match radix {
            16 if digits.starts_with("0x") || digits.starts_with("0X") => (16, &digits[2..], true),
            8 if digits.starts_with("0o") || digits.starts_with("0O") => (8, &digits[2..], true),
            2 if digits.starts_with("0b") || digits.starts_with("0B") => (2, &digits[2..], true),
            _ => (radix, digits, false),
        }
    };
    let Some(digits) = strip_digit_separators(digits, radix, after_prefix) else {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("invalid literal for int() with base {base}: {display}"),
        );
    };
    // Accumulate with arbitrary precision: an explicit base no longer turns a
    // large literal into `OverflowError`.
    match value::bigint_from_radix(&digits, radix, negative) {
        Some(n) => value::bigint_new(n),
        None => exc::raise_with_message(
            VALUE_ERROR,
            &format!("invalid literal for int() with base {base}: {display}"),
        ),
    }
}

/// Tries `v.__float__()` / `v.__index__()` for the `float()` conversion
/// protocol, mirroring [`int_special_method`]. The first method that answers
/// decides; a non-float result raises the protocol `TypeError`.
fn float_special_method(v: i64, name: &str) -> Option<i64> {
    let result = methods::call(v, name.as_ptr(), name.len(), 0, std::ptr::null());
    if exc::pending() {
        if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
            exc::clear();
            return None;
        }
        return Some(NONE);
    }
    if let Some(f) = value::as_float(result) {
        return Some(value::float_new(f));
    }
    if let Some(n) = value::as_integer(result) {
        return Some(value::float_new(n as f64));
    }
    if let Some(n) = value::as_bigint(result) {
        return Some(match value::bigint_to_f64(n) {
            Some(f) => value::float_new(f),
            None => exc::raise_with_message(OVERFLOW_ERROR, "int too large to convert to float"),
        });
    }
    Some(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{name} returned non-float (type {})",
            value::type_name_of(result)
        ),
    ))
}

/// `float(v)`.
pub(crate) fn to_float(v: i64) -> i64 {
    if let Some(n) = value::as_integer(v) {
        return value::float_new(n as f64);
    }
    if let Some(n) = value::as_bigint(v) {
        return match value::bigint_to_f64(n) {
            Some(f) => value::float_new(f),
            None => exc::raise_with_message(OVERFLOW_ERROR, "int too large to convert to float"),
        };
    }
    if let Some(f) = value::as_float(v) {
        return value::float_new(f);
    }
    if let Some(s) = value::as_str(v) {
        return match s.trim().parse::<f64>() {
            Ok(f) => value::float_new(f),
            Err(_) => exc::raise_with_message(
                VALUE_ERROR,
                &format!("could not convert string to float: '{}'", s),
            ),
        };
    }
    // `float(b"1.5")`: CPython accepts an ASCII bytes/bytearray operand, which
    // the pure-Python `pickle` float opcode relies on.
    if let Some(bytes) = value::as_bytes(v) {
        let parsed = std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| text.trim().parse::<f64>().ok());
        return match parsed {
            Some(f) => value::float_new(f),
            None => exc::raise_with_message(
                VALUE_ERROR,
                &format!("could not convert string to float: {}", value::repr(v)),
            ),
        };
    }
    // CPython's conversion protocol: `__float__` first, then `__index__`
    // (which also covers `Fraction`, `Decimal` and `numbers.Real`).
    if let Some(result) = float_special_method(v, "__float__") {
        return result;
    }
    if let Some(result) = float_special_method(v, "__index__") {
        return result;
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "float() argument must be a string or a real number, not '{}'",
            value::type_name_of(v)
        ),
    )
}

/// `abs(v)`.
pub(crate) fn abs(v: i64) -> i64 {
    if let Some(data) = value::as_complex(v) {
        let (real, imag) = (data.real, data.imag);
        return complex_modulus(real, imag);
    }
    if let Some(n) = value::as_integer(v) {
        return match n.checked_abs() {
            Some(a) => ops::int_result(a),
            None => value::bigint_new(n.unsigned_abs().into()),
        };
    }
    if let Some(n) = value::as_bigint(v) {
        // The magnitude of a BigInt is already the absolute value.
        return value::bigint_new(n.magnitude().clone().into());
    }
    if let Some(f) = value::as_float(v) {
        return value::float_new(f.abs());
    }
    if let Some((real, imag)) = complex_components(v) {
        return complex_modulus(real, imag);
    }
    // CPython's `PyNumber_Absolute` gives `__abs__` first refusal for every
    // non-numeric value. `NotImplemented` falls through to the operand error.
    if let Some(result) = ops::instance_method_call(v, "__abs__", &[v]) {
        if exc::pending() {
            return NONE;
        }
        if result != value::NOT_IMPLEMENTED {
            return result;
        }
    }
    // CPython reports the operand's class for an instance (`'Undecided'`),
    // not the runtime's generic "instance" spelling.
    let name = value::instance_class_name(v).unwrap_or_else(|| value::type_name(v));
    exc::raise_with_message(TYPE_ERROR, &format!("bad operand type for abs(): '{name}'"))
}

/// `divmod(a, b)`: Python's floored quotient and remainder as a 2-tuple.
///
/// Integers use floor division (the remainder takes the divisor's sign and
/// division towards negative infinity). Floats follow CPython's `fmod`
/// adjustment, so `divmod(-7.5, 2.0) == (-4.0, 0.5)`. A zero divisor raises
/// `ZeroDivisionError` and a non-numeric operand raises `TypeError`.
pub(crate) fn divmod(a: i64, b: i64) -> i64 {
    // A user class (or `numbers.Real` default) defines `__divmod__` /
    // `__rdivmod__`; the operator protocol gets first refusal.
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = ops::instance_dunder_binop(a, b, "__divmod__", "__rdivmod__") {
            if result != value::NOT_IMPLEMENTED || exc::pending() {
                return result;
            }
        }
    }
    if value::is_bigint(a) || value::is_bigint(b) {
        return bigint_divmod(a, b);
    }
    match (value::num_of(a), value::num_of(b)) {
        (Some(value::Num::Int(p)), Some(value::Num::Int(q))) => {
            if q == 0 {
                return exc::raise_with_message(ZERO_DIVISION_ERROR, "division by zero");
            }
            let (Some(mut quotient), Some(mut remainder)) = (p.checked_div(q), p.checked_rem(q))
            else {
                return exc::raise_with_message(OVERFLOW_ERROR, "integer overflow");
            };
            if remainder != 0 && ((remainder < 0) != (q < 0)) {
                remainder += q;
                quotient -= 1;
            }
            value::tuple_new(vec![ops::int_result(quotient), ops::int_result(remainder)])
        }
        (Some(x), Some(y)) => {
            let dividend = match x {
                value::Num::Int(n) => n as f64,
                value::Num::Float(f) => f,
            };
            let divisor = match y {
                value::Num::Int(n) => n as f64,
                value::Num::Float(f) => f,
            };
            float_divmod(dividend, divisor)
        }
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "unsupported operand type(s) for divmod(): '{}' and '{}'",
                value::type_name(a),
                value::type_name(b)
            ),
        ),
    }
}

/// `divmod` when at least one operand is a heap BigInt: exact integer
/// division when both operands are integers, float semantics when either is a
/// float.
fn bigint_divmod(a: i64, b: i64) -> i64 {
    if let (Some(left), Some(right)) = (value::to_bigint(a), value::to_bigint(b)) {
        if right.sign() == num_bigint::Sign::NoSign {
            return exc::raise_with_message(ZERO_DIVISION_ERROR, "division by zero");
        }
        let (quotient, remainder) = ops::integer_floor_divmod(&left, &right);
        return value::tuple_new(vec![
            value::bigint_new(quotient),
            value::bigint_new(remainder),
        ]);
    }
    let convert = |operand: i64| -> Option<f64> {
        match value::to_bigint(operand) {
            Some(n) => value::bigint_to_f64(&n),
            None => value::as_float(operand),
        }
    };
    let (Some(dividend), Some(divisor)) = (convert(a), convert(b)) else {
        return exc::raise_with_message(OVERFLOW_ERROR, "int too large to convert to float");
    };
    float_divmod(dividend, divisor)
}

/// Floating-point `divmod`: the remainder takes the divisor's sign and the
/// floored quotient keeps the dividend's.
fn float_divmod(dividend: f64, divisor: f64) -> i64 {
    if divisor == 0.0 {
        return exc::raise_with_message(ZERO_DIVISION_ERROR, "division by zero");
    }
    let mut modulo = dividend % divisor;
    if modulo != 0.0 {
        // The remainder takes the divisor's sign.
        if (divisor < 0.0) != (modulo < 0.0) {
            modulo += divisor;
        }
    } else {
        // Preserve the divisor's sign on an exact zero, as CPython does
        // (`divmod(4.0, 2.0) == (2.0, 0.0)`).
        modulo = 0.0_f64.copysign(divisor);
    }
    // Derive the floored quotient from the adjusted remainder so the identity
    // `dividend == quotient * divisor + modulo` holds.
    let mut quotient = if modulo != 0.0 {
        (dividend - modulo) / divisor
    } else {
        dividend / divisor
    };
    if quotient != 0.0 {
        quotient = quotient.copysign(dividend / divisor);
    }
    value::tuple_new(vec![value::float_new(quotient), value::float_new(modulo)])
}

/// `callable(v)`: whether `v` can be called like a function.
///
/// This mirrors the values [`call`] accepts: functions (including builtins,
/// native module functions, getters and partials), classes, extension
/// functions, and class instances whose class defines `__call__` (special
/// methods are resolved on the type, never on the instance dictionary).
pub(crate) fn callable(v: i64) -> i64 {
    // Instances are callable exactly when their class resolves `__call__` on
    // the MRO (inherited included; instance dictionaries never matter). The
    // lookup is memoised per (class, class epoch) by `class_has_call`.
    if let Some(instance) = value::as_instance(v) {
        return value::bool_value(class_has_call(instance.class));
    }
    value::bool_value(
        value::as_function(v).is_some()
            || value::as_class(v).is_some()
            || value::as_ext_function(v).is_some()
            || modules::extension::ext_object_is_callable(v),
    )
}

/// Decodes a `range()` argument, raising the Python `TypeError` for
/// non-integers (`range_arg_type.py`).
fn integer_argument(v: i64) -> Option<i64> {
    if let Some(n) = value::as_integer(v) {
        return Some(n);
    }
    match container::index_or_none(v) {
        Some(n) => Some(n),
        None => {
            if !exc::pending() {
                exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name_of(v)
                    ),
                );
            }
            None
        }
    }
}

/// Decodes one `range()` argument exactly, raising the Python `TypeError` for
/// non-integers (`range_arg_type.py`).
///
/// `PyNumber_Index`-like: exact `int`s (including `bool`, `int` subclasses and
/// heap `BigInt`s) are used directly, anything else must provide `__index__`
/// and return an exact integer. The result stays arbitrary precision, so
/// `range(10**20)` keeps its exact bounds.
fn range_argument(v: i64) -> Option<num_bigint::BigInt> {
    if let Some(n) = value::to_bigint(v) {
        return Some(n);
    }
    match container::index_bigint(v) {
        Ok(Some(n)) => Some(n),
        // `__index__` raised (including its own OverflowError); propagate.
        Ok(None) | Err(()) => {
            if !exc::pending() {
                exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name_of(v)
                    ),
                );
            }
            None
        }
    }
}

/// `range(start, stop, step)`: builds a lazy range object from tagged integer
/// values. Arguments are arbitrary-precision Python integers, so the result is
/// the `i64` fast path when they fit and the big payload otherwise; a zero
/// step is a `ValueError`.
pub(crate) fn range_new(start: i64, stop: i64, step: i64) -> i64 {
    // Common case: every argument is an `int` that fits the tagged integer
    // range, so no arbitrary-precision arithmetic (or allocation) is needed.
    if let (Some(start), Some(stop), Some(step)) = (
        value::as_integer(start),
        value::as_integer(stop),
        value::as_integer(step),
    ) {
        if step == 0 {
            return exc::raise_with_message(VALUE_ERROR, "range() arg 3 must not be zero");
        }
        return value::range_new(start, stop, step);
    }
    let Some(start) = range_argument(start) else {
        return NONE;
    };
    let Some(stop) = range_argument(stop) else {
        return NONE;
    };
    let Some(step) = range_argument(step) else {
        return NONE;
    };
    if step == num_bigint::BigInt::from(0) {
        return exc::raise_with_message(VALUE_ERROR, "range() arg 3 must not be zero");
    }
    value::range_new_bounds(value::RangeBounds::new(start, stop, step))
}

/// Upper bound for a `bytes` allocation requested by user input (zero-fill
/// and sequence conversion). Keeps `bytes(n)` from aborting the process on an
/// impossible allocation.
pub(crate) const MAX_BYTES_ALLOC: usize = 64 * 1024 * 1024;

/// `bytes(...)`: the constructor behind [`crate::abi::hydro_bytes_build`].
///
/// Signatures handled here:
/// - `bytes()` -> `b""`
/// - `bytes(bytes)` -> copy
/// - `bytes(int)` -> that many zero bytes
/// - `bytes(list|tuple|set)` -> one integer per element (`0..=255`)
/// - `bytes(str, encoding[, errors])` -> encoded bytes through `_codecs`
///
/// Every other form reports a pending exception and returns `None`.
pub(crate) fn bytes_build(argc: usize, argv: *const i64) -> i64 {
    if argc > 3 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("bytes() takes at most 3 arguments ({argc} given)"),
        );
    }
    if argc == 0 {
        return value::bytes_new(Vec::new());
    }
    if argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "bytes() received arguments without an argument buffer",
        );
    }
    // SAFETY: ABI contract: `argv` points at `argc` readable values; length checked above.
    let args = unsafe { std::slice::from_raw_parts(argv, argc) };
    // Exact immediate integers cannot override `__bytes__`; skip the attribute
    // lookup and its raised/cleared AttributeError for the `bytes(n)` loop idiom.
    if argc == 1 && value::is_int(args[0]) {
        let count = args[0] >> 3;
        if count < 0 {
            return exc::raise_with_message(VALUE_ERROR, "negative count");
        }
        let Ok(count) = usize::try_from(count) else {
            return exc::raise_with_message(
                VALUE_ERROR,
                "bytes length exceeds the runtime allocation limit",
            );
        };
        if count > MAX_BYTES_ALLOC {
            return exc::raise_with_message(
                VALUE_ERROR,
                "bytes length exceeds the runtime allocation limit",
            );
        }
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(count).is_err() {
            return exc::raise_with_message(exc::MEMORY_ERROR, "");
        }
        // SAFETY: `try_reserve_exact(count)` reserved `count` writable bytes,
        // and the fill initialises exactly those bytes before exposing the Vec.
        unsafe {
            bytes.set_len(count);
            std::ptr::write_bytes(bytes.as_mut_ptr(), 0, count);
        }
        return value::bytes_new(bytes);
    }
    if argc >= 2 {
        if value::as_str(args[0]).is_none() {
            return exc::raise_with_message(TYPE_ERROR, "encoding without a string argument");
        }
        if value::as_str(args[1]).is_none() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("encoding must be str, not {}", value::type_name(args[1])),
            );
        }
        if argc == 3 && value::as_str(args[2]).is_none() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("errors must be str, not {}", value::type_name(args[2])),
            );
        }
        // The codec module owns encoding names, aliases and error handlers.
        let roots = crate::heap::root_values(args);
        let result = modules::codecs::call("encode", args);
        crate::heap::release_roots(roots);
        return result;
    }
    // CPython's `PyObject_Bytes` consults `__bytes__` before the buffer,
    // integer, sequence and iterable constructor forms (`h11.ReceiveBuffer`
    // exposes its buffered data this way). A subclass that overrides
    // `__bytes__` must win over its inherited buffer, and an attribute that
    // exists but is `None` must fail instead of falling through.
    let getter = methods::getattr(args[0], b"__bytes__".as_ptr(), "__bytes__".len());
    if exc::pending() {
        if exc::pending_tag() != i64::from(exc::ATTRIBUTE_ERROR) {
            return getter;
        }
        exc::clear();
    } else {
        let result = call(getter, 0, std::ptr::null());
        if exc::pending() {
            return result;
        }
        if value::as_bytes(result).is_none() || value::as_bytearray(result).is_some() {
            return exc::raise_with_message(TYPE_ERROR, "__bytes__ returned non-bytes");
        }
        return result;
    }
    if let Some(buffer) = crate::modules::array_mod::buffer_snapshot(args[0]) {
        return value::bytes_new(buffer);
    }
    if let Some(bytes) = value::as_bytes(args[0]) {
        return value::bytes_from_slice(bytes);
    }
    // `bytes(memoryview)` copies the visible bytes (contiguous by
    // construction in this runtime).
    if let Some(view) = value::as_memoryview(args[0]) {
        return match value::memoryview_bytes(view) {
            Ok(bytes) => value::bytes_new(bytes),
            Err(message) => exc::raise_with_message(exc::VALUE_ERROR, message),
        };
    }
    // PEP 688: a Python object exposing `__buffer__` is a bytes-like source.
    match methods::bytes_like_bytes(args[0]) {
        Ok(Some(bytes)) => return value::bytes_new(bytes),
        Err(error) => return error,
        Ok(None) => {}
    }
    // `bytes(path)` is `PurePath.__bytes__`, which returns
    // `os.fsencode(self)`; Hydro stores POSIX path text as UTF-8.
    if let Some(path) = value::as_path(args[0]) {
        return value::bytes_new(path.path().as_bytes().to_vec());
    }
    // The integer form goes through `__index__` (so an object with both
    // `__bytes__` and `__index__` uses the former, as above).
    if let Some(count) = crate::core::container::index_or_none(args[0]) {
        if count < 0 {
            return exc::raise_with_message(VALUE_ERROR, "negative count");
        }
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        if count > MAX_BYTES_ALLOC {
            return exc::raise_with_message(
                VALUE_ERROR,
                "bytes length exceeds the runtime allocation limit",
            );
        }
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(count).is_err() {
            return exc::raise_with_message(exc::MEMORY_ERROR, "");
        }
        // SAFETY: `try_reserve_exact(count)` reserved `count` writable bytes,
        // and the fill initialises exactly those bytes before exposing the Vec.
        unsafe {
            bytes.set_len(count);
            std::ptr::write_bytes(bytes.as_mut_ptr(), 0, count);
        }
        return value::bytes_new(bytes);
    }
    if exc::pending() {
        return NONE;
    }
    if let Some(big) = value::as_bigint(args[0]) {
        return if big.sign() == Sign::Minus {
            exc::raise_with_message(VALUE_ERROR, "negative count")
        } else {
            exc::raise_with_message(
                exc::OVERFLOW_ERROR,
                "cannot fit 'int' into an index-sized integer",
            )
        };
    }
    // `bytes(range(...))` is the common iterable form; materialise it
    // directly so the builtin never depends on the generic iterator for this
    // shape (and so huge ranges are rejected before any allocation).
    if let Some(bounds) = value::range_bounds(args[0]) {
        return bytes_from_range(&bounds);
    }
    // A list is walked with a live length check: an element `__index__` may
    // shrink or grow the list while the constructor is running, and CPython's
    // fast path observes those changes.
    if value::as_list(args[0]).is_some() {
        let mut out = Vec::new();
        let mut index = 0usize;
        loop {
            let (length, item) = match value::as_list(args[0]) {
                Some(items) if index < items.len() => (items.len(), items[index]),
                _ => break,
            };
            let _ = length;
            if value::as_bigint(item).is_some() {
                return exc::raise_with_message(VALUE_ERROR, "bytes must be in range(0, 256)");
            }
            let Some(byte) = crate::core::container::index_or_none(item) else {
                if exc::pending() {
                    return NONE;
                }
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name_of(item)
                    ),
                );
            };
            if !(0..=255).contains(&byte) {
                return exc::raise_with_message(VALUE_ERROR, "bytes must be in range(0, 256)");
            }
            if out.len() >= MAX_BYTES_ALLOC {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "bytes length exceeds the runtime allocation limit",
                );
            }
            out.push(byte as u8);
            index += 1;
        }
        return value::bytes_new(out);
    }
    let sequence = value::as_tuple(args[0]).or_else(|| value::as_set(args[0]));
    if let Some(items) = sequence {
        if items.len() > MAX_BYTES_ALLOC {
            return exc::raise_with_message(
                VALUE_ERROR,
                "bytes length exceeds the runtime allocation limit",
            );
        }
        let items = items.to_vec();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            if value::as_bigint(item).is_some() {
                return exc::raise_with_message(VALUE_ERROR, "bytes must be in range(0, 256)");
            }
            let Some(byte) = crate::core::container::index_or_none(item) else {
                if exc::pending() {
                    return NONE;
                }
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name_of(item)
                    ),
                );
            };
            if !(0..=255).contains(&byte) {
                return exc::raise_with_message(VALUE_ERROR, "bytes must be in range(0, 256)");
            }
            out.push(byte as u8);
        }
        return value::bytes_new(out);
    }
    if value::as_str(args[0]).is_some() {
        return exc::raise_with_message(TYPE_ERROR, "string argument without an encoding");
    }
    bytes_from_iterable(args[0])
}

/// `bytes(range(start, stop, step))`: one byte per element.
///
/// The element count is computed in `i128` so an extreme range is rejected by
/// the allocation limit instead of overflowing; every value must be in
/// `0..=255`, like CPython.
fn bytes_from_range(bounds: &value::RangeBounds) -> i64 {
    // The length is arbitrary precision, so a huge range is rejected before
    // any allocation or iteration.
    let count = bounds.length();
    if count > num_bigint::BigInt::from(MAX_BYTES_ALLOC) {
        return exc::raise_with_message(
            VALUE_ERROR,
            "bytes length exceeds the runtime allocation limit",
        );
    }
    let count = usize::try_from(&count).unwrap_or(0);
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let Some(item) = value::range_member_at(bounds, index as u128) else {
            break;
        };
        let Some(byte) = value::as_integer(item).and_then(|n| u8::try_from(n).ok()) else {
            return exc::raise_with_message(VALUE_ERROR, "bytes must be in range(0, 256)");
        };
        out.push(byte);
    }
    value::bytes_new(out)
}

/// `bytes(iterable)`: consumes any other iterable (generators, ranges, dict
/// key views, ...) one integer at a time.
///
/// Each element must support the integer conversion; a `0..=255` range check
/// reports CPython's `ValueError`. A value that is not iterable reports the
/// constructor's `TypeError` rather than the iterator protocol's diagnostic,
/// so `bytes(object())` matches CPython's wording.
fn bytes_from_iterable(iterable: i64) -> i64 {
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        // Not iterable: replace `'X' object is not iterable` with the
        // constructor's message. Any exception raised inside `__iter__`
        // propagates unchanged.
        let message = value::to_string(exc::pending_value());
        if !message.contains("is not iterable") {
            return NONE;
        }
        exc::clear();
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "cannot convert '{}' object to bytes",
                value::type_name_of(iterable)
            ),
        );
    }
    let mut out = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        if value::as_bigint(item).is_some() {
            return exc::raise_with_message(VALUE_ERROR, "bytes must be in range(0, 256)");
        }
        let Some(byte) = crate::core::container::index_or_none(item) else {
            if exc::pending() {
                return NONE;
            }
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name_of(item)
                ),
            );
        };
        if !(0..=255).contains(&byte) {
            return exc::raise_with_message(VALUE_ERROR, "bytes must be in range(0, 256)");
        }
        if out.len() >= MAX_BYTES_ALLOC {
            return exc::raise_with_message(
                VALUE_ERROR,
                "bytes length exceeds the runtime allocation limit",
            );
        }
        out.push(byte as u8);
    }
    value::bytes_new(out)
}

/// `bytes.fromhex(string)`: decodes pairs of hexadecimal digits.
///
/// CPython accepts `str` and any bytes-like operand (ASCII only in either
/// case), skips ASCII whitespace anywhere, and only allows whitespace between
/// pairs: a whitespace character standing between the two digits of a pair is
/// reported as a non-hexadecimal character at its own position. The error
/// wording and positions match CPython's `bytes.fromhex`/`bytearray.fromhex`.
pub(crate) fn bytes_fromhex(argument: i64) -> i64 {
    // The operand is a sequence of code units: Unicode scalar values for a
    // `str`, bytes for a bytes-like value. Positions in error messages count
    // those units, not bytes of the UTF-8 encoding.
    let units: Vec<u32> = if let Some(text) = value::as_str(argument) {
        text.chars().map(|ch| ch as u32).collect()
    } else if let Some(bytes) = value::as_bytes(argument) {
        bytes.iter().map(|byte| u32::from(*byte)).collect()
    } else if let Some(bytes) = value::as_bytearray(argument) {
        bytes.iter().map(|byte| u32::from(*byte)).collect()
    } else if let Some(view) = value::as_memoryview(argument) {
        match value::memoryview_bytes(view) {
            Ok(bytes) => bytes.into_iter().map(u32::from).collect(),
            Err(message) => return exc::raise_with_message(VALUE_ERROR, message),
        }
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "fromhex() argument must be str or bytes-like, not {}",
                value::type_name(argument)
            ),
        );
    };
    let mut out = Vec::with_capacity(units.len() / 2);
    let mut high: Option<u8> = None;
    for (position, unit) in units.into_iter().enumerate() {
        if matches!(unit, 0x20 | 0x09 | 0x0a | 0x0b | 0x0c | 0x0d) {
            if high.is_some() {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    &format!(
                        "non-hexadecimal number found in fromhex() arg at position {position}"
                    ),
                );
            }
            continue;
        }
        let Some(digit) = hex_digit(unit) else {
            return exc::raise_with_message(
                VALUE_ERROR,
                &format!("non-hexadecimal number found in fromhex() arg at position {position}"),
            );
        };
        match high.take() {
            Some(first) => out.push((first << 4) | digit),
            None => high = Some(digit),
        }
    }
    if high.is_some() {
        return exc::raise_with_message(
            VALUE_ERROR,
            "fromhex() arg must contain an even number of hexadecimal digits",
        );
    }
    value::bytes_new(out)
}

/// Value of one hexadecimal digit code unit, lower- or upper-case.
fn hex_digit(unit: u32) -> Option<u8> {
    match unit {
        0x30..=0x39 => Some((unit - 0x30) as u8),
        0x41..=0x46 => Some((unit - 0x41 + 10) as u8),
        0x61..=0x66 => Some((unit - 0x61 + 10) as u8),
        _ => None,
    }
}

/// `float.fromhex(string)`: parses CPython's hexadecimal floating-point
/// spelling.
///
/// The operand must be a `str`; the grammar is `[sign] [0x] hexdigits
/// [. hexdigits] [p [sign] decimal-digits]` with at least one hexadecimal
/// digit, plus the case-insensitive `inf`/`infinity`/`nan` spellings.
/// Underscores are not accepted (unlike integer hex literals). The sign of a
/// NaN is ignored, matching CPython.
pub(crate) fn float_fromhex(argument: i64) -> i64 {
    let Some(text) = value::as_str(argument) else {
        return exc::raise_with_message(TYPE_ERROR, "bad argument type for built-in operation");
    };
    match parse_hex_float(text) {
        Some(number) => value::float_new(number),
        None => exc::raise_with_message(VALUE_ERROR, "invalid hexadecimal floating-point string"),
    }
}

/// Parses one hexadecimal floating-point string; `None` when it is malformed.
fn parse_hex_float(text: &str) -> Option<f64> {
    let text = text.trim();
    let (negative, body) = match text.as_bytes().first() {
        Some(&b'-') => (true, &text[1..]),
        Some(&b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let lower = body.to_ascii_lowercase();
    if lower == "inf" || lower == "infinity" {
        return Some(if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if lower == "nan" {
        return Some(f64::NAN);
    }
    let body = body
        .strip_prefix("0x")
        .or_else(|| body.strip_prefix("0X"))
        .unwrap_or(body);
    let mut pieces = body.splitn(2, ['p', 'P']);
    let mantissa = pieces.next().unwrap_or("");
    let exponent = match pieces.next() {
        Some(digits) => parse_hex_exponent(digits)?,
        None => 0,
    };
    let mut value = 0f64;
    let mut exact: u128 = 0;
    let mut exact_overflow = false;
    let mut fraction_digits = 0i32;
    let mut digits = 0usize;
    let mut seen_dot = false;
    for ch in mantissa.chars() {
        if ch == '.' {
            if seen_dot {
                return None;
            }
            seen_dot = true;
            continue;
        }
        let digit = ch.to_digit(16)?;
        digits += 1;
        value = value * 16.0 + f64::from(digit);
        if !exact_overflow {
            match exact
                .checked_mul(16)
                .and_then(|n| n.checked_add(u128::from(digit)))
            {
                Some(next) => exact = next,
                None => exact_overflow = true,
            }
        }
        if seen_dot {
            fraction_digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    // The accumulated digits already include the fractional ones; shift the
    // binary point back by four bits per fractional hexadecimal digit.
    let value = if exact_overflow { value } else { exact as f64 };
    let scale = i64::from(exponent) - 4 * i64::from(fraction_digits);
    let result = if scale > i64::from(i32::MAX) {
        f64::INFINITY
    } else if scale < i64::from(i32::MIN) {
        0.0
    } else {
        value * 2f64.powi(scale as i32)
    };
    Some(if negative { -result } else { result })
}

/// Parses the decimal exponent of a hexadecimal float (`p3`, `P-2`).
fn parse_hex_exponent(digits: &str) -> Option<i32> {
    let (negative, digits) = match digits.as_bytes().first() {
        Some(&b'-') => (true, &digits[1..]),
        Some(&b'+') => (false, &digits[1..]),
        _ => (false, digits),
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    for ch in digits.chars() {
        let digit = ch.to_digit(10)?;
        value = value.saturating_mul(10).saturating_add(i64::from(digit));
    }
    let value = if negative { -value } else { value };
    Some(value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
}

/// `bytearray(...)`: the mutable byte-sequence constructor.
///
/// The 0/1/2/3-argument forms share [`bytes_build`] and wrap its result in a
/// fresh `bytearray`, so `bytearray(str, encoding[, errors])` uses the same
/// codecs and error handlers as `bytes`. A failing conversion keeps the
/// pending exception and returns `None`.
pub(crate) fn bytearray_build(argc: usize, argv: *const i64) -> i64 {
    if argc > 3 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("bytearray() takes at most 3 arguments ({argc} given)"),
        );
    }
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "bytearray() received arguments without an argument buffer",
        );
    }
    let converted = bytes_build(argc, argv);
    if exc::pending() {
        return converted;
    }
    // `bytes_build` yields a fresh `bytes` object for every accepted form; the
    // bytes are copied into the mutable payload before it can be collected.
    match value::as_bytes(converted) {
        Some(bytes) => value::bytearray_new(bytes.to_vec()),
        None => converted,
    }
}

/// `memoryview(value)`: a live buffer view over `bytes`/`bytearray`.
pub(crate) fn memoryview_build(argc: usize, argv: *const i64) -> i64 {
    if argc != 1 {
        return builtin_arity_error("memoryview", "exactly one", argc);
    }
    if argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "memoryview() received 1 argument without an argument buffer",
        );
    }
    // SAFETY: ABI contract: one readable tagged value.
    let argument = unsafe { *argv };
    value::memoryview_abi(argument)
}

/// `PyObject_LengthHint`-style probe used by constructors before iteration.
///
/// An exact `len()` wins; a `TypeError` (no usable `__len__`) falls back to
/// `__length_hint__`. A raising `__len__`/`__length_hint__` propagates: the
/// official suite requires `list(BadLen())` and `[].extend(BadLen())` to
/// surface the `RuntimeError` instead of swallowing it. A missing attribute or
/// an invalid hint (`NotImplemented`, non-integer, negative) is reported as
/// zero so the caller simply iterates.
pub(crate) fn length_hint_probe(iterable: i64) -> Result<usize, i64> {
    // Native iterators answer directly, without synthesising a `TypeError`
    // from `len()` on the hot `list(iterator)` path.
    if let Some(hint) = iter::length_hint(iterable) {
        return Ok(hint);
    }
    let length = len(iterable);
    if !exc::pending() {
        return Ok(value::as_integer(length)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0));
    }
    if exc::pending_tag() != i64::from(TYPE_ERROR) {
        return Err(NONE);
    }
    exc::clear();
    let hint = methods::getattr(
        iterable,
        b"__length_hint__".as_ptr(),
        "__length_hint__".len(),
    );
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
            return Ok(0);
        }
        return Err(NONE);
    }
    let result = call(hint, 0, std::ptr::null());
    if exc::pending() {
        return Err(NONE);
    }
    Ok(value::as_integer(result)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0))
}

/// `list(iterable)`: materialises the runtime iteration order. The result is
/// allocated first and filled incrementally, so the collector traces every
/// element that has already been appended.
pub(crate) fn list_from(iterable: i64) -> i64 {
    // CPython probes the length hint before it takes an iterator; the probe's
    // exceptions must win over an iteration failure.
    let hint = match length_hint_probe(iterable) {
        Ok(hint) => hint.min(4096),
        Err(error) => return error,
    };
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        return NONE;
    }
    let result = value::list_new(Vec::with_capacity(hint));
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(item);
            crate::heap::write_barrier_edge(result, item);
        }
    }
    result
}

/// `tuple(iterable)`: materialises the elements in iteration order.
///
/// A list is copied into a fresh tuple; other iterables are consumed through
/// the iterator protocol, so generators work. The intermediate list roots the
/// consumed values while the tuple is allocated.
pub(crate) fn tuple_from(iterable: i64) -> i64 {
    let list = list_from(iterable);
    if exc::pending() {
        return NONE;
    }
    let items = match value::as_list(list) {
        Some(items) => items.to_vec(),
        None => Vec::new(),
    };
    value::tuple_new(items)
}

/// Returns the elements of a list/tuple pair candidate.
fn pair_items(v: i64) -> Option<&'static [i64]> {
    value::as_list(v).or_else(|| value::as_tuple(v))
}

/// `dict([source], **kwargs)`: builds the mapping from an optional dict or
/// iterable of pairs and then layers the keyword arguments on top. Keyword
/// names are inserted as `str` keys, so a name that already came from the
/// source overwrites its value (the key keeps its original position), like
/// CPython's `dict({'a': 1}, a=2)`.
pub(crate) fn dict_build(source: Option<i64>, keywords: &[(String, i64)]) -> i64 {
    let result = match source {
        Some(source) => dict_from(source),
        None => value::dict_new(Vec::new()),
    };
    if exc::pending() || keywords.is_empty() {
        return result;
    }
    // The key strings are allocated before the graph lock is taken, and the
    // source values live in Rust memory the collector cannot trace, so root
    // the result and every value across those allocations.
    let mut roots_source = Vec::with_capacity(keywords.len() + 1);
    roots_source.push(result);
    roots_source.extend(keywords.iter().map(|(_, item)| *item));
    let roots = crate::heap::root_values(&roots_source);
    let keys: Vec<i64> = keywords
        .iter()
        .map(|(name, _)| value::str_alloc(name.clone()))
        .collect();
    if let Some(mut pairs) = value::dict_pairs_mut(result) {
        for (key, (_, item)) in keys.iter().zip(keywords.iter()) {
            container::dict_insert_barrier(result, &mut pairs, *key, *item);
        }
    }
    crate::heap::release_roots(roots);
    result
}

/// `dict(iterable)`: copies a dict or consumes an iterable of two-element
/// lists/tuples. Keys must be hashable; duplicate keys keep their first
/// position and the last value. The result itself roots every pair inserted
/// so far.
pub(crate) fn dict_from(iterable: i64) -> i64 {
    // Any mapping source (`dict`, `defaultdict`, a native `dict` subclass
    // instance) copies its pairs directly; everything else is an iterable of
    // two-item sequences.
    if let Some(pairs) = value::mapping_pairs(iterable) {
        let result = value::dict_new(Vec::new());
        if let Some(mut dst) = value::dict_pairs_mut(result) {
            dst.extend_from_slice(pairs);
            for &(key, val) in pairs {
                crate::heap::write_barrier_edge(result, key);
                crate::heap::write_barrier_edge(result, val);
            }
        }
        return result;
    }
    // A general mapping (`collections.abc.Mapping` subclass such as
    // `WeakKeyDictionary`) exposes `keys()` but not the native pair payload;
    // CPython's dict constructor copies it through that protocol.
    if crate::core::methods::hasattr(iterable, b"keys".as_ptr(), 4) == value::TRUE {
        let keys_method = crate::core::methods::getattr(iterable, b"keys".as_ptr(), 4);
        if exc::pending() {
            return NONE;
        }
        let roots = crate::heap::root_values(&[iterable, keys_method]);
        let keys = call(keys_method, 0, std::ptr::null());
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        let iterator = iter::iter_new(keys);
        if exc::pending() {
            crate::heap::release_roots(roots);
            return NONE;
        }
        let iterator_roots = crate::heap::root_values(&[iterator]);
        let result = value::dict_new(Vec::new());
        let result_roots = crate::heap::root_values(std::slice::from_ref(&result));
        loop {
            let mut key = NONE;
            let status = iter::iter_next(iterator, &mut key);
            if exc::pending() {
                crate::heap::release_roots(result_roots);
                crate::heap::release_roots(iterator_roots);
                crate::heap::release_roots(roots);
                return NONE;
            }
            if status == 0 {
                break;
            }
            let item = crate::core::container::subscript(iterable, key);
            if exc::pending() {
                crate::heap::release_roots(result_roots);
                crate::heap::release_roots(iterator_roots);
                crate::heap::release_roots(roots);
                return NONE;
            }
            if let Some(mut pairs) = value::dict_pairs_mut(result) {
                container::dict_insert_barrier(result, &mut pairs, key, item);
            }
        }
        crate::heap::release_roots(result_roots);
        crate::heap::release_roots(iterator_roots);
        crate::heap::release_roots(roots);
        return result;
    }
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        return NONE;
    }
    let result = value::dict_new(Vec::new());
    let mut index = 0usize;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        let Some(items) = pair_items(item) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "cannot convert dictionary update sequence element #{} to a sequence",
                    index
                ),
            );
        };
        if items.len() != 2 {
            return exc::raise_with_message(
                VALUE_ERROR,
                &format!(
                    "dictionary update sequence element #{} has length {}; 2 is required",
                    index,
                    items.len()
                ),
            );
        }
        let (key, new_value) = (items[0], items[1]);
        if let Some(name) = container::unhashable_name(key) {
            return exc::raise_with_message(TYPE_ERROR, &container::unhashable_message(name));
        }
        if let Some(mut pairs) = value::dict_pairs_mut(result) {
            container::dict_insert_barrier(result, &mut pairs, key, new_value);
        }
        index += 1;
    }
    result
}

/// `sum(iterable, start)`: uses the runtime iterator protocol and `+`
/// semantics, so pending arithmetic errors propagate unchanged.
/// `aiter(obj)`: `obj.__aiter__()`. A missing method reports `TypeError`
/// (`'X' object is not an async iterable`), matching CPython's builtin.
pub(crate) fn aiter(obj: i64) -> i64 {
    let result = methods::call(
        obj,
        b"__aiter__".as_ptr(),
        "__aiter__".len(),
        0,
        std::ptr::null(),
    );
    if exc::pending() {
        if exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
            exc::clear();
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'{}' object is not an async iterable",
                    value::type_name_of(obj)
                ),
            );
        }
        return NONE;
    }
    result
}

/// `anext(aiterator[, default])`: calls `__anext__` and returns its awaitable.
/// With a default, the awaitable answers `StopAsyncIteration` with it.
pub(crate) fn anext(obj: i64, default: i64, has_default: bool) -> i64 {
    let result = methods::call(
        obj,
        b"__anext__".as_ptr(),
        "__anext__".len(),
        0,
        std::ptr::null(),
    );
    if exc::pending() {
        if exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
            exc::clear();
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'{}' object is not an async iterator",
                    value::type_name_of(obj)
                ),
            );
        }
        return NONE;
    }
    if !has_default {
        return result;
    }
    let roots = crate::heap::root_values(&[result, default]);
    let wrapper = value::fiber_coroutine_new(
        anext_default_entry as *const () as usize,
        "anext".to_string(),
        vec![result, default],
    );
    crate::heap::release_roots(roots);
    wrapper.unwrap_or_else(|| {
        exc::raise_with_message(exc::RUNTIME_ERROR, "could not allocate coroutine")
    })
}

/// Body of `anext(iterator, default)`: awaits the item and answers an
/// exhausted iterator with the default.
extern "C" fn anext_default_entry(argv: *const i64) -> i64 {
    // SAFETY: the fiber argument buffer holds `[awaitable, default]`.
    let (awaitable, default) = unsafe { (*argv, *argv.add(1)) };
    let item = crate::fiber::await_value(awaitable);
    if exc::pending() {
        if exc::pending_tag() == exc::STOP_ASYNC_ITERATION as i64 {
            exc::clear();
            return default;
        }
        return NONE;
    }
    item
}

pub(crate) fn sum(iterable: i64, start: i64) -> i64 {
    // CPython rejects a string/bytes start before consuming the iterable;
    // `int + str` would otherwise surface as a generic operand TypeError.
    if value::as_str(start).is_some() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "sum() can't sum strings [use ''.join(seq) instead]",
        );
    }
    if value::as_bytes(start).is_some() && value::as_bytearray(start).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "sum() can't sum bytes [use b''.join(seq) instead]",
        );
    }
    if value::as_bytearray(start).is_some() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "sum() can't sum bytearray [use b''.join(seq) instead]",
        );
    }
    // A range with `i64` bounds is the hottest `sum` input (`sum(range(n))`):
    // walk its members directly, avoiding the generic iterator dispatch and
    // its per-step mutation/type checks.
    if let Some((range_start, range_stop, range_step)) = value::as_range(iterable) {
        let mut accumulator = start;
        let mut index = 0usize;
        while let Some(raw) = value::range_item(range_start, range_stop, range_step, index) {
            accumulator = ops::add(accumulator, ops::int_result(raw));
            if exc::pending() {
                return NONE;
            }
            index += 1;
        }
        return accumulator;
    }
    // A generator fiber is driven directly; wrapping it in an iterator object
    // would re-check the fiber kind and output pointer on every yield.
    if value::as_fiber(iterable)
        .map(|fiber| fiber.kind == crate::fiber::FiberKind::Generator)
        .unwrap_or(false)
    {
        return sum_generator(iterable, start);
    }
    // Exact byte sequences and lists/tuples of immediate integers are the
    // hottest `sum` inputs (`sum(bytearray(...))`, `sum([1, 2, 3])`): walk
    // them directly without allocating an iterator or boxing each element.
    // Subclass instances may override `__iter__`, so they take the generic
    // path; a non-int element or an `i64` overflow also falls through to the
    // generic loop from the original start.
    if value::is_int(start) && value::as_instance(iterable).is_none() {
        if let Some(bytes) = value::as_bytes(iterable) {
            let mut total = i128::from(start >> 3);
            #[cfg(target_arch = "x86_64")]
            {
                use std::arch::x86_64::{
                    __m128i, _mm_add_epi64, _mm_loadu_si128, _mm_sad_epu8, _mm_setzero_si128,
                };
                let zero = unsafe { _mm_setzero_si128() };
                let mut acc = zero;
                let (chunks, remainder) = bytes.as_chunks::<16>();
                // SAFETY: every chunk is 16 readable bytes and `zero` is a
                // register-only zero vector.
                for chunk in chunks {
                    let v = unsafe { _mm_loadu_si128(chunk.as_ptr() as *const __m128i) };
                    let sad = unsafe { _mm_sad_epu8(v, zero) };
                    acc = unsafe { _mm_add_epi64(acc, sad) };
                }
                // SAFETY: reading a register vector as two u64 lanes is a
                // plain bit reinterpretation.
                let lanes: [u64; 2] = unsafe { std::mem::transmute(acc) };
                total += i128::from(lanes[0]) + i128::from(lanes[1]);
                for &byte in remainder {
                    total += i128::from(byte);
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                for &byte in bytes {
                    total += i128::from(byte);
                }
            }
            if let Ok(total) = i64::try_from(total) {
                return ops::int_result(total);
            }
        } else if let Some(items) = value::as_list(iterable).or_else(|| value::as_tuple(iterable)) {
            let mut total = i128::from(start >> 3);
            let mut all_ints = true;
            for &item in items {
                if !value::is_int(item) {
                    all_ints = false;
                    break;
                }
                total += i128::from(item >> 3);
            }
            let converted = if all_ints {
                i64::try_from(total).ok()
            } else {
                None
            };
            if let Some(total) = converted {
                return ops::int_result(total);
            }
        }
    }
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        return NONE;
    }
    let mut accumulator = start;
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            break;
        }
        accumulator = ops::binop(ops::OP_ADD, accumulator, item);
        if exc::pending() {
            return NONE;
        }
    }
    accumulator
}

/// `sum` over a generator fiber, without the iterator wrapper.
///
/// Mirrors [`iter::iter_next`]'s generator path: a finished fiber ends the
/// loop (re-raising its captured exception first), a yield supplies the item.
/// The fiber is resumed with `None`, matching iteration `send` semantics.
fn sum_generator(generator: i64, start: i64) -> i64 {
    // Resolve the fiber payload once. Re-looking-up the tagged object for
    // `done`, `error` and the yielded value costs three kind checks per item
    // on the hottest generator loop.
    let Some(ptr) = value::fiber_raw(generator) else {
        return NONE;
    };
    let mut accumulator = start;
    loop {
        // SAFETY: `generator` stays rooted for this call, so the fiber payload
        // cannot be collected or moved.
        unsafe {
            if (*ptr).done {
                if (*ptr).error != NONE {
                    crate::fiber::raise_error(generator);
                    return NONE;
                }
                return accumulator;
            }
            crate::fiber::resume_raw(ptr, NONE);
            if (*ptr).error != NONE {
                crate::fiber::raise_error(generator);
                return NONE;
            }
            if (*ptr).done {
                return accumulator;
            }
            accumulator = ops::binop(ops::OP_ADD, accumulator, (*ptr).yielded);
        }
        if exc::pending() {
            return NONE;
        }
    }
}

/// `enumerate(iterable, start)`: a lazy `enumerate` iterator producing
/// `(index, value)` pairs one step at a time.
pub(crate) fn enumerate(iterable: i64, start: i64) -> i64 {
    value::enumerate_new(iterable, start)
}

/// `zip(*iterables)`: a lazy row iterator up to the shortest source.
///
/// The row tuples are produced one step at a time by
/// [`crate::iter::iter_new_zip`], so `zip('abc', count())` stops at the
/// shortest source without materialising the infinite one.
pub(crate) fn zip(argc: usize, argv: *const i64) -> i64 {
    zip_strict(argc, argv, false)
}

/// `zip(*iterables, strict=...)`: [`zip`] plus Python's length check.
///
/// Every source's iterator is obtained eagerly, like CPython's `zip_new`, so a
/// non-iterable argument raises at the call. With `strict`, the first source
/// that runs out must be the only one with elements left; the mismatch
/// diagnostics are `crate::iter::iter_new_zip`'s (CPython's `zip_next`
/// wording and `ValueError` tags).
pub(crate) fn zip_strict(argc: usize, argv: *const i64, strict: bool) -> i64 {
    let empty: [i64; 0] = [];
    let sources: &[i64] =
        if argc == 0 || argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
            &empty
        } else {
            // SAFETY: ABI contract: `argv` points at `argc` readable values;
            // the length was checked above.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
    iter::iter_new_zip(sources, strict)
}

// First-class functions

/// `super(type, object)`: the explicit two-argument super proxy.
///
/// `object` may be an instance (ordinary method) or a class (`classmethod`
/// calling `super(cls, cls)`); the proxy starts the MRO lookup after `type`,
/// exactly like the receiver form the frontend lowers for `super()`. `None`
/// is not accepted: Hydro has no unbound-super protocol surface, so a bad
/// second argument reports CPython's message.
fn super_two_arg(class: i64, object: i64) -> i64 {
    // The first argument is a type; a builtin type spelling (`int`, `list`)
    // names the cached class in this runtime.
    let class = if value::as_class(class).is_some() {
        class
    } else {
        match value::builtin_type_class(class) {
            Some(mapped) => mapped,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "super() argument 1 must be a type, not '{}'",
                        value::type_name(class)
                    ),
                )
            }
        }
    };
    // CPython's `supercheck`: a class receiver must be a subtype of `class`;
    // an instance receiver qualifies through its real type, or through a
    // `__class__` different from the real one (a proxy).
    // A builtin type spelling (`list`, `int`, ...) is a function value in this
    // runtime but a type object in CPython, so `super(cls, list)` treats it as
    // one.
    let object_class = if value::as_class(object).is_some() {
        Some(object)
    } else {
        value::builtin_type_class(object)
    };
    let mut start = None;
    if let Some(object_class) = object_class {
        if value::class_mro(object_class).contains(&class) {
            start = Some(object_class);
        }
    }
    if start.is_none() {
        // `Py_TYPE(obj)`: a type operand reports its metaclass.
        let real = match object_class {
            Some(object_class) => value::type_class(object_class),
            None => value::type_class(object),
        };
        if value::as_class(real).is_some() && value::class_mro(real).contains(&class) {
            start = Some(real);
        } else {
            match python_class_of(object) {
                Ok(Some(declared)) => {
                    let declared = value::builtin_type_class(declared).unwrap_or(declared);
                    if declared != real
                        && value::as_class(declared).is_some()
                        && value::class_mro(declared).contains(&class)
                    {
                        start = Some(declared);
                    }
                }
                Ok(None) => {}
                // A raising `__class__` lookup keeps its exception.
                Err(()) => return NONE,
            }
        }
    }
    if start.is_none() {
        let (type_or_instance, object_name) = match object_class {
            Some(object_class) => (
                "type",
                value::class_display_name(object_class)
                    .map(str::to_string)
                    .unwrap_or_else(|| value::type_name_of(object)),
            ),
            None => ("instance of", value::type_name_of(object)),
        };
        let class_name = value::class_display_name(class)
            .map(str::to_string)
            .unwrap_or_else(|| value::type_name_of(class));
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "super(type, obj): obj ({type_or_instance} {object_name}) is not an instance or subtype of type ({class_name})."
            ),
        );
    }
    value::super_new(class, object)
}

/// `super(type)`: the unbound super object.
///
/// Attribute access on an unbound proxy has no receiver, so it raises
/// `AttributeError`; the value itself only exists for signature parity.
fn super_unbound(class: i64) -> i64 {
    let class = if value::as_class(class).is_some() {
        class
    } else {
        match value::builtin_type_class(class) {
            Some(mapped) => mapped,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "super() argument 1 must be a type, not '{}'",
                        value::type_name(class)
                    ),
                )
            }
        }
    };
    value::super_new(class, NONE)
}

/// Whether a `Builtin` value names a callable type rather than a C function.
///
/// CPython profiles the call of a C function object (`len`, `repr`, ...) but
/// not construction through a type object's `tp_call` slot, so the builtin
/// type spellings (`list`, `range`, `super`, ...) stay silent.
fn builtin_names_type(builtin: Builtin) -> bool {
    value::is_builtin_type(&builtin)
        || matches!(
            builtin,
            Builtin::Object
                | Builtin::Super
                | Builtin::Reversed
                | Builtin::Enumerate
                | Builtin::Zip
                | Builtin::Map
                | Builtin::Filter
                | Builtin::Classmethod
                | Builtin::Staticmethod
                | Builtin::Property
        )
}

/// Runs a native target with CPython's `c_*` profile events.
///
/// The callable argument is the value the caller invoked, exactly like
/// CPython's profiler. `c_exception` replaces `c_return` when the target left
/// an exception pending. [`trace::without_c_events`] suppresses both, so a
/// starred call that already ran inside that guard does not double-report.
fn call_with_c_events(callable: i64, dispatch: impl FnOnce() -> i64) -> i64 {
    trace::c_call_event(callable);
    let result = dispatch();
    if exc::pending() {
        trace::c_exception_event(callable);
    } else {
        trace::c_return_event(callable);
    }
    result
}

/// Calls one builtin value, reporting `c_*` profile events for the builtin
/// functions while leaving the builtin types' construction silent.
fn call_builtin_traced(builtin: Builtin, callable: i64, argc: usize, argv: *const i64) -> i64 {
    if builtin_names_type(builtin) {
        call_builtin(builtin, argc, argv)
    } else {
        call_with_c_events(callable, || call_builtin(builtin, argc, argv))
    }
}

/// Records the creating function's code object on a fresh generator or
/// coroutine fiber, so `gen.gi_code` reports that function's code object
/// (including flags such as `CO_ITERABLE_COROUTINE` that `types.coroutine`
/// installs with `__code__` assignment), and captures the source file and
/// definition line for the pre-start frame.
///
/// The fiber is rooted across the allocation of the code object; the stored
/// edge is traced by the collector from then on.
pub(crate) fn attach_generator_code(function: i64, fiber: i64) {
    let definition_line = value::function_definition_line(function);
    let roots = crate::heap::root_values(&[fiber]);
    let code = value::function_code_value(function);
    if code != NONE {
        crate::fiber::set_code(fiber, code);
    }
    let (file, current_line) = crate::exc::current_source_location();
    let first_line = if definition_line != 0 {
        definition_line
    } else {
        current_line
    };
    crate::fiber::set_unstarted_location(fiber, file, first_line);
    crate::heap::release_roots(roots);
}

/// Cached answer for whether a class resolves `__call__`.
#[derive(Clone, Copy)]
struct CallableClassSlot {
    epoch: u64,
    class: i64,
    has_call: bool,
}

const EMPTY_CALLABLE_CLASS: CallableClassSlot = CallableClassSlot {
    epoch: 0,
    class: 0,
    has_call: false,
};

const CALLABLE_CLASS_SLOTS: usize = 64;

thread_local! {
    static CALLABLE_CLASSES: [Cell<CallableClassSlot>; CALLABLE_CLASS_SLOTS] =
        const { [const { Cell::new(EMPTY_CALLABLE_CLASS) }; CALLABLE_CLASS_SLOTS] };
}

#[inline]
fn callable_class_index(class: i64) -> usize {
    let mut hash = (class as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^= hash >> 32;
    (hash as usize) & (CALLABLE_CLASS_SLOTS - 1)
}

/// Whether instances of `class` are callable, memoised on `(class, epoch)`.
fn class_has_call(class: i64) -> bool {
    let epoch = value::class_epoch();
    let index = callable_class_index(class);
    let cached = CALLABLE_CLASSES.with(|cache| cache[index].get());
    if cached.epoch == epoch && cached.class == class {
        return cached.has_call;
    }
    let has_call = value::class_lookup(class, "__call__").is_some();
    if value::class_epoch() == epoch {
        CALLABLE_CLASSES.with(|cache| {
            cache[index].set(CallableClassSlot {
                epoch,
                class,
                has_call,
            });
        });
    }
    has_call
}

/// `fn(args...)`: calls a function value.
///
/// Wrapper functions have the C signature `extern "C" fn(*const i64) -> i64`
/// and receive a pointer to `argc` tagged arguments (NULL for zero arguments).
/// Generated code reports errors through the thread-local pending exception
/// itself; its return value is passed through unchanged. Builtin values are
/// dispatched by [`call_builtin`], native module functions by
/// [`crate::modules`] with the same arity and argument-buffer checks.
pub(crate) fn call(function: i64, argc: usize, argv: *const i64) -> i64 {
    if let Some(func) = value::as_function(function) {
        return call_function_value(function, func, argc, argv);
    }

    // Opaque extension values are extension callables (types construct through
    // their own `tp_new`, instances through `__call__`).
    if value::as_ext_object(function).is_some() {
        return modules::extension::ext_object_call(function, argc, argv);
    }
    if value::as_class(function).is_some() {
        if let Some(error) = validate_class_call_args(argc, argv) {
            return error;
        }
        // Plain user-class construction is the common class call; resolve its
        // cached plan before the special-class ladder (those classes are all
        // excluded from `compute_init_plan`, exceptions included).
        if methods::type_call_class() != function {
            if let Some(plan) = init_plan(function) {
                if let Some(result) = fast_plain_instantiation(function, &plan, argc, argv) {
                    return result;
                }
            }
        }
        if let Some(tag) = exc::exception_tag_of_class(function) {
            return instantiate_exception(tag, argc, argv);
        }
        // Mapping views are not constructible from Python:
        // `type({}.keys())()` raises TypeError in CPython. Only the native
        // view classes carry the marker; a user class with the same name is
        // an ordinary constructible class.
        if value::is_native_dict_view_class(function) {
            let name = value::class_display_name(function).unwrap_or("dict_keys");
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!("cannot create '{name}' instances"),
            );
        }
        // `type(f)(code, globals[, name])` is `types.FunctionType`: the cached
        // `function` class is callable as a constructor, not only through the
        // `types` module dispatcher.
        if value::is_cached_type_class(function)
            && value::class_display_name(function) == Some("function")
            && argc >= 2
            && !argv.is_null()
        {
            // SAFETY: ABI contract; `argc` is the caller's argument count.
            let args = unsafe { std::slice::from_raw_parts(argv, argc) };
            if value::as_code(args[0]).is_some() {
                if value::dict_data(args[1]).is_none() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "function() globals must be a dict",
                    );
                }
                let name = match args.get(2).copied().filter(|argument| *argument != NONE) {
                    Some(argument) => match value::as_str(argument) {
                        Some(name) => Some(name.to_string()),
                        None => {
                            return exc::raise_with_message(
                                TYPE_ERROR,
                                "function() name must be a str",
                            );
                        }
                    },
                    None => None,
                };
                return match value::function_from_code(args[0], args[1], name) {
                    Some(created) => created,
                    None => exc::raise_with_message(
                        TYPE_ERROR,
                        "function() requires a code object materialised from a Hydro function",
                    ),
                };
            }
        }
        // A Hydro class deriving from an extension type has no C-layout
        // instance of its own; construction defers to the extension base's
        // `tp_new`/vectorcall.
        if let Some(base) = value::extension_class_base(function) {
            return modules::extension::ext_object_call(base, argc, argv);
        }
        // `types.GenericAlias(origin, args)` and the
        // `classmethod(types.GenericAlias)` hooks (`_collections_abc`, Cython
        // types) build a parameterized alias instead of a blank instance.
        if crate::modules::typing::is_generic_alias_class(function) {
            // SAFETY: caller contract; NULL with argc > 0 is rejected by
            // every other branch that reads the buffer.
            let args: &[i64] = if argc == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(argv, argc) }
            };
            return crate::modules::typing::generic_alias_call(args, &[]);
        }
        // The functional `typing.NamedTuple(typename, fields)` builds a tuple
        // record class; it is a special-form class value, not a normal type.
        if crate::modules::typing::is_namedtuple_class(function) {
            // SAFETY: caller contract; non-NULL buffer for argc > 0.
            let args: &[i64] = if argc == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(argv, argc) }
            };
            return crate::modules::typing::namedtuple_functional(args, &[]);
        }
        return instantiate(function, argc, argv);
    }
    if let Some(state) = value::as_ext_function(function) {
        return call_with_c_events(function, || {
            modules::extension::call_value(state, argc, argv)
        });
    }
    // `staticmethod` objects are callable themselves since Python 3.10
    // (`@staticmethod` at module scope, then calling the result); they call
    // their wrapped target. `classmethod` and `property` stay non-callable.
    if let Some(state) = value::as_descriptor(function) {
        if state.kind == value::DescriptorKind::Staticmethod {
            return call(state.target, argc, argv);
        }
    }
    if let Some(instance) = value::as_instance(function) {
        if let Some(result) = crate::modules::functools::lru_try_call(function, argc, argv) {
            return result;
        }
        if class_has_call(instance.class) {
            return methods::call(function, b"__call__".as_ptr(), "__call__".len(), argc, argv);
        }
    }
    if let Some(result) = crate::modules::argparse::call_file_type_marker(function, argc, argv) {
        return result;
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!("'{}' object is not callable", value::type_name_of(function)),
    )
}

/// Entry point of a generated wrapper that can be invoked without binding,
/// or `None` when the call shape requires [`call`]'s general dispatch.
#[inline]
fn generated_plain_entry(func: &value::FunctionObj, argc: usize) -> Option<usize> {
    let FunctionBody::Wrapper { entry, captures } = &func.body else {
        return None;
    };
    const BINDING_FLAGS: u32 = value::FUNCTION_FLAG_ASYNC
        | value::FUNCTION_FLAG_GENERATOR
        | value::FUNCTION_FLAG_VARARGS
        | value::FUNCTION_FLAG_DYNAMIC_DEFAULTS
        | value::FUNCTION_FLAG_REQUIRED_KWONLY
        | value::FUNCTION_FLAG_PLAIN_POSITIONAL;
    let flags = func.flags;
    if !captures.is_empty()
        || *entry == 0
        || flags & BINDING_FLAGS != value::FUNCTION_FLAG_PLAIN_POSITIONAL
        || argc != func.arity
    {
        return None;
    }
    Some(*entry)
}

/// RAII call scope for one executing Python function body. Pushes and
/// releases the heap's scoped-root call scope directly so the hot generated
/// wrapper path inlines the guard around the wrapper call.
struct PythonCallScope {
    mark: usize,
    previous: i64,
}

impl PythonCallScope {
    #[inline(always)]
    fn enter(function: i64) -> Self {
        let (mark, previous) = crate::heap::push_call_scope(function);
        Self { mark, previous }
    }
}

impl Drop for PythonCallScope {
    #[inline(always)]
    fn drop(&mut self) {
        crate::heap::release_call_scope(self.mark, self.previous);
    }
}

/// Fast path for the `_testcapi` vectorcall override registry. The common
/// case has no override installed, so the relaxed counter load avoids calling
/// the override lookup and taking its mutex.
#[inline(always)]
fn vectorcall_override_result_fast(function: i64) -> Option<i64> {
    if !crate::modules::testcapi::vectorcall_overrides_active() {
        return None;
    }
    crate::modules::testcapi::vectorcall_override_result(function)
}

/// Invokes a prepared plain generated wrapper entry after its function value
/// and call shape were validated by the caller.
#[inline(always)]
fn invoke_generated_plain_entry(function: i64, entry: usize, argc: usize, argv: *const i64) -> i64 {
    if let Some(result) = vectorcall_override_result_fast(function) {
        return result;
    }
    let _call_scope = PythonCallScope::enter(function);
    let Some(_recursion) = crate::fiber::enter_python_call() else {
        return crate::fiber::recursion_error();
    };
    // SAFETY: `entry` is a generated wrapper entry point with the uniform
    // `(argv) -> i64` calling convention.
    let wrapper: unsafe extern "C" fn(*const i64) -> i64 = unsafe { std::mem::transmute(entry) };
    let args = if argc == 0 { std::ptr::null() } else { argv };
    // SAFETY: argc == arity and a non-null buffer for non-zero argc were
    // checked above; the wrapper reads exactly that many arguments.
    unsafe { wrapper(args) }
}

/// Same as [`invoke_generated_plain_entry_unguarded`] with the argument
/// buffer chosen by the caller.
#[inline(always)]
fn invoke_generated_plain_entry_unguarded_argv(
    function: i64,
    entry: usize,
    args: *const i64,
) -> i64 {
    if let Some(result) = vectorcall_override_result_fast(function) {
        return result;
    }
    let _call_scope = PythonCallScope::enter(function);
    // SAFETY: `entry` is a generated wrapper entry point with the uniform
    // `(argv) -> i64` calling convention.
    let wrapper: unsafe extern "C" fn(*const i64) -> i64 = unsafe { std::mem::transmute(entry) };
    // SAFETY: the caller validated the argument buffer for the wrapper's
    // fixed arity; the wrapper reads exactly that many arguments.
    unsafe { wrapper(args) }
}

/// Same as [`invoke_generated_plain_entry`] without charging the recursion
/// budget; the caller already holds a [`crate::fiber::enter_python_call`]
/// guard.
#[inline(always)]
fn invoke_generated_plain_entry_unguarded(
    function: i64,
    entry: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    let args = if argc == 0 { std::ptr::null() } else { argv };
    invoke_generated_plain_entry_unguarded_argv(function, entry, args)
}

/// Calls the wrapper of a function that never asks how it was called. The
/// callee links its own activation, which checks the recursion limit and the
/// native stack.
#[inline(always)]
pub(crate) fn call_wrapper(wrapper: usize, args: &[i64]) -> i64 {
    debug_assert_ne!(wrapper, 0);
    // SAFETY: inline caches store the address of a generated
    // `extern "C" fn(argv) -> i64` whose fixed arity they checked; the module
    // that contains it stays loaded for the life of the process.
    let wrapper: extern "C" fn(*const i64) -> i64 = unsafe { std::mem::transmute(wrapper) };
    wrapper(args.as_ptr())
}

/// Calls a generated wrapper using a prepared entry point, skipping the
/// function/body/signature validation of [`call_generated_plain`]. The caller
/// must have validated that `entry` is the plain fixed-arity wrapper entry for
/// `function` and `argc`; the testcapi vectorcall override, Python call scope,
/// recursion guard and wrapper ABI are preserved.
#[inline(always)]
pub(crate) fn call_generated_plain_entry(
    function: i64,
    entry: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    if argc > 0 && argv.is_null() {
        return call_generated_plain(function, argc, argv);
    }
    invoke_generated_plain_entry(function, entry, argc, argv)
}

/// Same as [`call_generated_plain_entry`] without charging the recursion
/// budget; the caller already holds a [`crate::fiber::enter_python_call`]
/// guard (for example `methods::call`'s method entry).
#[inline(always)]
pub(crate) fn call_generated_plain_entry_unguarded(
    function: i64,
    entry: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    if argc > 0 && argv.is_null() {
        return call_generated_plain(function, argc, argv);
    }
    invoke_generated_plain_entry_unguarded(function, entry, argc, argv)
}

/// Same as [`call_generated_plain_entry_unguarded`] for callers that already
/// validated a non-null argument buffer for the wrapper's fixed arity.
#[inline(always)]
pub(crate) fn call_generated_plain_entry_unguarded_argv(
    function: i64,
    entry: usize,
    argv: *const i64,
) -> i64 {
    invoke_generated_plain_entry_unguarded_argv(function, entry, argv)
}

/// Calls a generated wrapper function value with plain fixed positional
/// arguments, falling back to [`call`] for any other shape.
///
/// The caller must guarantee that `argv` is rooted or is a stack buffer whose
/// values the wrapper prologue roots before allocating; this helper performs
/// no Hydro allocation before entering the wrapper.
pub(crate) fn call_generated_plain(function: i64, argc: usize, argv: *const i64) -> i64 {
    if argc > 0 && argv.is_null() {
        return call(function, argc, argv);
    }
    let Some(func) = value::as_function(function) else {
        return call(function, argc, argv);
    };
    let Some(entry) = generated_plain_entry(func, argc) else {
        return call(function, argc, argv);
    };
    invoke_generated_plain_entry(function, entry, argc, argv)
}

/// Same as [`call_generated_plain`] without charging the recursion budget for
/// the wrapper invocation.
///
/// The caller must already hold a [`crate::fiber::enter_python_call`] guard
/// (for example `methods::call`'s method entry). Any call shape that cannot
/// take the plain wrapper path falls back to [`call`], which supplies its own
/// recursion guard.
#[inline]
pub(crate) fn call_generated_plain_unguarded(function: i64, argc: usize, argv: *const i64) -> i64 {
    if argc > 0 && argv.is_null() {
        return call(function, argc, argv);
    }
    let Some(func) = value::as_function(function) else {
        return call(function, argc, argv);
    };
    let Some(entry) = generated_plain_entry(func, argc) else {
        return call(function, argc, argv);
    };
    invoke_generated_plain_entry_unguarded(function, entry, argc, argv)
}

/// Dispatches a call on a function value (wrapper, native, builtin, bound
/// method, ...). Split out so the common function case skips the class /
/// extension / instance / descriptor receiver probes.
fn call_function_value(
    function: i64,
    func: &'static value::FunctionObj,
    argc: usize,
    argv: *const i64,
) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("function call received {argc} argument(s) without an argument buffer"),
        );
    }
    // Python bodies expose their effective `__qualname__` to nested
    // `def`/`class` statements created while they run.
    if let Some(result) = vectorcall_override_result_fast(function) {
        return result;
    }
    match &func.body {
        FunctionBody::Wrapper { entry, captures } => {
            let _call_scope = PythonCallScope::enter(function);
            // Every Python-body invocation charges the recursion budget. The
            // JIT method-call helper has its own guard, but plain calls
            // (`hydro_call`, descriptor getters, `builtins::call` from native
            // helpers) reach the generated wrapper directly; without this
            // guard a property or `super()` chain overflows the native stack
            // instead of raising CPython's `RecursionError`.
            let Some(_recursion) = crate::fiber::enter_python_call() else {
                return crate::fiber::recursion_error();
            };
            let arity = func.arity;
            let flags = func.flags;
            // A dynamic signature stores the minimum positional arity and
            // lets the generated wrapper bind defaults, `*args` and
            // `**kwargs`; an ordinary wrapper takes exactly `arity`
            // arguments.
            let varargs = flags & value::FUNCTION_FLAG_VARARGS != 0;
            // A required keyword-only parameter can never be supplied by a
            // positional call. Bind through the signature so the call raises
            // CPython's precise "missing N required keyword-only argument(s)"
            // instead of reaching the wrapper with a `None` slot.
            let has_required_kwonly =
                flags & value::FUNCTION_FLAG_REQUIRED_KWONLY != 0 && func.full_entry != 0;
            if has_required_kwonly {
                return call_kw(function, argc, argv, 0, std::ptr::null());
            }
            if varargs {
                // A default that only exists when the function value was
                // created (`def f(x=expr)`) cannot be embedded in the wrapper:
                // the attached signature carries the evaluated value. Route
                // through the shared binder so that value is applied instead
                // of the wrapper's compile-time `None` fallback.
                if flags & value::FUNCTION_FLAG_DYNAMIC_DEFAULTS != 0
                    && func.full_entry != 0
                    && !func.signature.is_empty()
                {
                    return call_kw(function, argc, argv, 0, std::ptr::null());
                }
                // An assigned `__kwdefaults__` replaces the wrapper's embedded
                // literal defaults, so calls that omit keyword-only arguments
                // must bind through the signature metadata too.
                if func.full_entry != 0
                    && flags & value::FUNCTION_FLAG_HAS_VISIBLE_KWONLY != 0
                    && value::function_kwdefaults_slot(function).is_some()
                {
                    return call_kw(function, argc, argv, 0, std::ptr::null());
                }
                if argc < arity {
                    if func.full_entry != 0 && !func.signature.is_empty() {
                        return call_kw(function, argc, argv, 0, std::ptr::null());
                    }
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("function takes at least {arity} arguments ({argc} given)"),
                    );
                }
            } else if arity != argc {
                // Indirect calls (imported aliases, values) bypass the
                // frontend's static default filling. A plain positional
                // signature that only omits trailing defaults can bind those
                // defaults straight from the attached signature slots; this
                // is the hot path for callbacks like `gather`'s
                // `_done_callback(fut, cur_task=cur_task)`.
                if func.full_entry != 0 && !func.signature.is_empty() {
                    if flags & (value::FUNCTION_FLAG_ASYNC | value::FUNCTION_FLAG_GENERATOR) == 0
                        && argc < arity
                        && flags & value::FUNCTION_FLAG_SLOT_BINDABLE != 0
                        && value::function_visible_parameter_count(func) >= argc
                    {
                        const FAST_SLOTS: usize = 16;
                        let capture = |param: &value::ParamMeta| {
                            param.kind == ParamKind::KwOnly
                                && param.name.starts_with("\u{0}capture")
                        };
                        let args: &[i64] = if argc == 0 {
                            &[]
                        } else {
                            // SAFETY: argc > 0 was checked against a non-null
                            // buffer at entry.
                            unsafe { std::slice::from_raw_parts(argv, argc) }
                        };
                        let mut slots = [value::NONE; FAST_SLOTS];
                        let mut next = 0usize;
                        let mut complete = true;
                        for (index, param) in func.signature.iter().enumerate() {
                            if capture(param) {
                                match param.default {
                                    Some(default) => slots[index] = default,
                                    None => {
                                        complete = false;
                                        break;
                                    }
                                }
                            } else if next < argc {
                                slots[index] = args[next];
                                next += 1;
                            } else {
                                match param.default {
                                    Some(default) => slots[index] = default,
                                    None => {
                                        complete = false;
                                        break;
                                    }
                                }
                            }
                        }
                        if complete && next == argc {
                            return if *entry == 0 {
                                call_full_entry(func.full_entry, &slots[..func.signature.len()])
                            } else {
                                call_generated_full_entry(
                                    func.full_entry,
                                    &slots[..func.signature.len()],
                                )
                            };
                        }
                    }
                    return call_kw(function, argc, argv, 0, std::ptr::null());
                }
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("function takes {arity} arguments ({argc} given)"),
                );
            }
            if *entry == 0 {
                return exc::raise_with_message(RUNTIME_ERROR, "function has no code");
            }
            // Common path: a fixed-arity plain wrapper with no captures.
            // Invoke it directly without materialising a count word or
            // copying the caller's argument buffer.
            if !varargs
                && captures.is_empty()
                && flags & (value::FUNCTION_FLAG_ASYNC | value::FUNCTION_FLAG_GENERATOR) == 0
            {
                // SAFETY: `entry` is a generated entry point with this exact
                // signature (ARCHITECTURE §3/§5); the callee only reads the
                // buffer up to the checked arity.
                let entry: unsafe extern "C" fn(*const i64) -> i64 =
                    unsafe { std::mem::transmute(*entry) };
                let argv_ptr = if argc == 0 { std::ptr::null() } else { argv };
                // SAFETY: the generated wrapper is called in-process with its
                // emitted calling convention; the caller's arguments are
                // already rooted or stack-owned.
                return unsafe { entry(argv_ptr) };
            }
            // The wrapper's argument buffer for a dynamic signature starts
            // with the tagged total count (captures + user arguments), so the
            // wrapper can tell how many positional arguments the caller
            // supplied.
            let total = captures.len() + argc;
            let count_value = if varargs {
                match value::encode_int(total as i64) {
                    Some(count) => Some(count),
                    None => {
                        return exc::raise_with_message(
                            RUNTIME_ERROR,
                            "too many arguments for the call frame",
                        )
                    }
                }
            } else {
                None
            };
            // A generator/coroutine call does not run the body: it creates a
            // lazy fiber object. The wrapper receives captures followed by
            // the user arguments on its first resume.
            if func.flags & (value::FUNCTION_FLAG_ASYNC | value::FUNCTION_FLAG_GENERATOR) != 0 {
                let mut args: Vec<i64> = Vec::with_capacity(usize::from(varargs) + total);
                if let Some(count) = count_value {
                    args.push(count);
                }
                args.extend_from_slice(captures);
                if argc > 0 {
                    // SAFETY: checked above for NULL; caller contract.
                    let rest = unsafe { std::slice::from_raw_parts(argv, argc) };
                    args.extend_from_slice(rest);
                }
                if crate::fiber::hand_over_inline_call(*entry, &args) {
                    return NONE;
                }
                let name = func.name.clone();
                let entry = *entry;
                let roots = crate::heap::root_values(&args);
                let created = if func.flags & value::FUNCTION_FLAG_ASYNC != 0 {
                    if func.flags & value::FUNCTION_FLAG_GENERATOR != 0 {
                        value::fiber_async_generator_new(entry, name, args)
                    } else {
                        value::fiber_coroutine_new(entry, name, args)
                    }
                } else {
                    value::fiber_generator_new(entry, name, args)
                };
                crate::heap::release_roots(roots);
                return match created {
                    Some(fiber) => {
                        if func.flags & value::FUNCTION_FLAG_GENERATOR != 0
                            && func.flags & value::FUNCTION_FLAG_ASYNC == 0
                            && crate::fiber::function_is_coroutine_marked(function)
                        {
                            // `@types.coroutine` marks the function; the
                            // fiber must carry CPython's
                            // `CO_ITERABLE_COROUTINE` so `await` accepts it.
                            crate::fiber::mark_iterable_coroutine(fiber);
                        }
                        attach_generator_code(function, fiber);
                        fiber
                    }
                    None => exc::raise_with_message(
                        RUNTIME_ERROR,
                        "cannot allocate a generator/coroutine stack",
                    ),
                };
            }
            // SAFETY: `entry` is a generated entry point with this exact signature
            // (ARCHITECTURE §3/§5); the callee only reads the buffer up to the checked arity.
            let entry: unsafe extern "C" fn(*const i64) -> i64 =
                unsafe { std::mem::transmute(*entry) };
            // The generated wrapper takes captures followed by user
            // arguments. Avoid a copy for ordinary functions and keep small
            // closures/varargs buffers on the stack instead of allocating a
            // `Vec` per call.
            if !varargs && captures.is_empty() {
                let argv_ptr = if argc == 0 { std::ptr::null() } else { argv };
                // SAFETY: the generated wrapper is called in-process with its
                // emitted calling convention; the caller's arguments are
                // already rooted or stack-owned.
                return unsafe { entry(argv_ptr) };
            }
            const STACK_ARGS: usize = 32;
            let prefix = usize::from(varargs);
            let total_len = prefix + total;
            if total_len <= STACK_ARGS {
                let mut stack_buffer = [value::NONE; STACK_ARGS];
                let mut index = 0usize;
                if let Some(count) = count_value {
                    stack_buffer[index] = count;
                    index += 1;
                }
                stack_buffer[index..index + captures.len()].copy_from_slice(captures);
                index += captures.len();
                if argc > 0 {
                    // SAFETY: caller passed a valid buffer of `argc` values; NULL checked above.
                    let args = unsafe { std::slice::from_raw_parts(argv, argc) };
                    stack_buffer[index..index + argc].copy_from_slice(args);
                }
                let ptr = stack_buffer.as_ptr();
                // A dynamic wrapper binds defaults/`*args`/`**kwargs` before
                // rooting its parameters, so its stack buffer must stay
                // visible to a collection during that binding. A plain
                // fixed-arity closure wrapper roots its parameters before
                // allocating.
                let scope = if varargs {
                    Some(crate::gc::roots::scope_push(ptr, total_len))
                } else {
                    None
                };
                // SAFETY: the generated wrapper is called in-process with its
                // emitted calling convention; the buffer is rooted while the
                // callee may allocate.
                let result = unsafe { entry(ptr) };
                if let Some(scope) = scope {
                    crate::gc::roots::scope_pop(scope);
                }
                return result;
            }
            let mut heap_buffer: Vec<i64> = Vec::with_capacity(total_len);
            if let Some(count) = count_value {
                heap_buffer.push(count);
            }
            heap_buffer.extend_from_slice(captures);
            if argc > 0 {
                // SAFETY: caller passed a valid buffer of `argc` values; NULL checked above.
                let args = unsafe { std::slice::from_raw_parts(argv, argc) };
                heap_buffer.extend_from_slice(args);
            }
            let ptr = heap_buffer.as_ptr();
            let scope = Some(crate::gc::roots::scope_push(ptr, heap_buffer.len()));
            // SAFETY: the generated wrapper is called in-process with its emitted
            // calling convention; the copied buffer is rooted while the callee may allocate.
            let result = unsafe { entry(ptr) };
            if let Some(scope) = scope {
                crate::gc::roots::scope_pop(scope);
            }
            result
        }
        FunctionBody::Host { token, captures } => {
            let _call_scope = PythonCallScope::enter(function);
            // Interpreter functions run on the caller's native stack too, so
            // they charge the same recursion budget as generated wrappers.
            let Some(_recursion) = crate::fiber::enter_python_call() else {
                return crate::fiber::recursion_error();
            };
            // Interpreter functions carry full parameter metadata. Positional
            // calls with a complete, plain signature dispatch directly; any
            // omitted default, keyword-only/vararg slot or dynamic signature
            // goes through the shared runtime binder first.
            let expected = func.signature.len();
            let varargs = func.flags & value::FUNCTION_FLAG_VARARGS != 0;
            if expected != 0 && (varargs || argc != expected) {
                return call_kw(function, argc, argv, 0, std::ptr::null());
            }
            if expected == 0 && argc != 0 {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{}() takes no arguments ({argc} given)", func.name),
                );
            }
            let args: &[i64] = if argc == 0 {
                &[]
            } else {
                // SAFETY: NULL with argc > 0 was rejected above; the caller
                // guarantees a readable buffer of `argc` tagged values.
                unsafe { std::slice::from_raw_parts(argv, argc) }
            };
            crate::host::call_slots(*token, captures, args, func.flags, &func.name)
        }
        FunctionBody::Native { module, name } => {
            // A native class method synthesized with signature metadata and a
            // full-entry trampoline (`collections.deque.__len__`, argparse
            // parser methods) is called directly here when the incoming
            // positional layout already matches its declared slots. The
            // trampoline ABI receives exactly `signature.len()` values.
            if !func.signature.is_empty() && func.full_entry != 0 {
                if argc == func.signature.len() {
                    let trampoline: extern "C" fn(*const i64) -> i64 =
                        unsafe { std::mem::transmute(func.full_entry) };
                    return trampoline(argv);
                }
                // Omitted trailing parameters with defaults (`function.__get__`'s
                // optional `owner`) bind through the shared signature binder,
                // which fills the defaults and then calls the same trampoline
                // with the complete slot vector. Otherwise a partial call like
                // `f.__get__(obj)` would fall through to the module dispatcher.
                if argc < func.signature.len()
                    && func.signature[argc..]
                        .iter()
                        .all(|param| param.default.is_some())
                {
                    return call_kw(function, argc, argv, 0, std::ptr::null());
                }
            }
            // `object.__str__` and `object.__repr__` are universal defaults
            // whose native bodies call the generic renderers. Invoked on an
            // instance (directly, or through `x.__str__()`), dispatching them
            // would re-enter the same class lookup forever. CPython's slots
            // delegate `__str__` to `type(self).__repr__` and render
            // `__repr__` as `<Name object>`, so apply those semantics here.
            if *module == "builtins" && argc == 1 && !argv.is_null() {
                // SAFETY: argc > 0 and a non-NULL buffer mean the first slot
                // is readable (caller contract).
                let receiver = unsafe { *argv };
                if value::as_instance(receiver).is_some() {
                    match *name {
                        "__object_str__" => return value::str_alloc(value::repr(receiver)),
                        "__object_repr__" => {
                            return value::str_alloc(value::object_default_repr(receiver))
                        }
                        _ => {}
                    }
                }
            }
            // Hot binary operators from the `operator` module (`reduce(add,
            // ...)`) are plain `ops::binop` calls. Resolve them directly from
            // the static native name instead of paying the module-spec cache
            // and registry hash on every callback; profiling hooks keep the
            // full dispatch path so their `c_*` events still fire.
            if *module == "operator" && argc == 2 && !argv.is_null() {
                let op = match *name {
                    "add" | "concat" => Some(crate::ops::OP_ADD),
                    "sub" => Some(crate::ops::OP_SUB),
                    "mul" => Some(crate::ops::OP_MUL),
                    "truediv" => Some(crate::ops::OP_DIV),
                    "floordiv" => Some(crate::ops::OP_FLOOR_DIV),
                    "mod" => Some(crate::ops::OP_MOD),
                    "pow" => Some(crate::ops::OP_POW),
                    "eq" => Some(crate::ops::OP_EQ),
                    "ne" => Some(crate::ops::OP_NE),
                    "lt" => Some(crate::ops::OP_LT),
                    "le" => Some(crate::ops::OP_LE),
                    "gt" => Some(crate::ops::OP_GT),
                    "ge" => Some(crate::ops::OP_GE),
                    "lshift" => Some(crate::ops::OP_SHL),
                    "rshift" => Some(crate::ops::OP_SHR),
                    "matmul" => Some(crate::ops::OP_MATMUL),
                    _ => None,
                };
                if let Some(op) = op {
                    if !crate::core::trace::hooks_active() {
                        // SAFETY: argc == 2 and a non-NULL caller buffer.
                        let args = unsafe { std::slice::from_raw_parts(argv, 2) };
                        return crate::ops::binop(op, args[0], args[1]);
                    }
                }
            }
            modules::call_native(module, name, argc, argv)
        }
        FunctionBody::Hna { module, index } => call_with_c_events(function, || {
            crate::native::call_function(*module, *index, argc, argv)
        }),
        FunctionBody::BoundMethod {
            receiver,
            method,
            function: target,
        } => {
            if *target != value::NONE {
                // The attribute read snapshotted the class function; call it
                // directly instead of resolving the (possibly reassigned)
                // attribute again by name.
                crate::core::methods::call_bound_snapshot(*receiver, *target, method, argc, argv)
            } else {
                crate::core::methods::call(*receiver, method.as_ptr(), method.len(), argc, argv)
            }
        }
        FunctionBody::ContextFunction { manager, function } => {
            crate::modules::contextmanager_run(*manager, *function, argc, argv)
        }
        FunctionBody::Builtin(builtin) => call_builtin_traced(*builtin, function, argc, argv),
        FunctionBody::AttributeGetter { names } => attribute_getter_call(names, argc, argv),
        FunctionBody::ItemGetter { keys } => item_getter_call(keys, argc, argv),
        FunctionBody::MethodCaller { name, args: bound } => {
            if argc == 0 || argv.is_null() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "methodcaller() takes at least one argument (0 given)",
                );
            }
            // The stored arguments run after the receiver and before the
            // call-site arguments, exactly like CPython's tuple splice.
            let mut call_args = Vec::with_capacity(bound.len() + argc - 1);
            call_args.extend_from_slice(bound);
            // SAFETY: NULL checked above; the ABI contract makes
            // `argv..argv+argc` readable.
            call_args
                .extend_from_slice(unsafe { std::slice::from_raw_parts(argv.add(1), argc - 1) });
            let scope = if call_args.is_empty() {
                None
            } else {
                Some(crate::gc::roots::scope_push(
                    call_args.as_ptr(),
                    call_args.len(),
                ))
            };
            let result = methods::call(
                unsafe { *argv },
                name.as_ptr(),
                name.len(),
                call_args.len(),
                call_args.as_ptr(),
            );
            if let Some(scope) = scope {
                crate::gc::roots::scope_pop(scope);
            }
            result
        }
        FunctionBody::Partial {
            function: inner,
            args: bound,
            keywords,
        } => {
            if argc > 0 && argv.is_null() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "partial call received arguments without an argument buffer",
                );
            }
            const STACK_ARGS: usize = 32;
            let total = bound.len() + argc;
            let mut stack_buffer = [value::NONE; STACK_ARGS];
            let mut heap_buffer: Vec<i64> = Vec::new();
            let call_args: &[i64] = if total <= STACK_ARGS {
                stack_buffer[..bound.len()].copy_from_slice(bound);
                if argc > 0 {
                    // SAFETY: NULL checked above; the ABI contract makes `argv..argv+argc` readable.
                    let supplied = unsafe { std::slice::from_raw_parts(argv, argc) };
                    stack_buffer[bound.len()..total].copy_from_slice(supplied);
                }
                &stack_buffer[..total]
            } else {
                heap_buffer.reserve(total);
                heap_buffer.extend_from_slice(bound);
                if argc > 0 {
                    // SAFETY: NULL checked above; the ABI contract makes `argv..argv+argc` readable.
                    let supplied = unsafe { std::slice::from_raw_parts(argv, argc) };
                    heap_buffer.extend_from_slice(supplied);
                }
                &heap_buffer
            };
            // The target's call path may allocate before rooting bound values;
            // register the combined buffer as one precise root range.
            let scope = if call_args.is_empty() {
                None
            } else {
                Some(crate::gc::roots::scope_push(
                    call_args.as_ptr(),
                    call_args.len(),
                ))
            };
            let result = if keywords.is_empty() {
                call(*inner, call_args.len(), call_args.as_ptr())
            } else {
                // The bound keyword values move into the target's positional
                // slots in parameter order.
                call_with_keywords(*inner, call_args, keywords)
            };
            if let Some(scope) = scope {
                crate::gc::roots::scope_pop(scope);
            }
            result
        }
        FunctionBody::Identity => {
            if argc != 1 || argv.is_null() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{}() takes exactly one argument", func.name),
                );
            }
            // SAFETY: exactly one argument was checked above.
            unsafe { *argv }
        }
        FunctionBody::Exec {
            check,
            globals,
            locals,
            ..
        } => {
            let _call_scope = PythonCallScope::enter(function);
            exec_check_call(&func.name, check, *globals, *locals, argc, argv)
        }
    }
}

/// Runs one function compiled by the [`exec_builtin`] subset.
///
/// Exactly one positional argument is accepted; the call has no keyword or
/// default slots. Names in the check expression resolve in `globals` first and
/// then `locals` (the bounded exec semantics), and a missing name raises the
/// same `NameError` an ordinary function would.
fn exec_check_call(
    function_name: &str,
    check: &value::ExecCheck,
    globals_ns: i64,
    locals_ns: i64,
    argc: usize,
    argv: *const i64,
) -> i64 {
    let expected = if matches!(check, value::ExecCheck::RaiseFrom) {
        2
    } else {
        1
    };
    if argc != expected || argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function_name}() takes exactly {expected} positional argument(s) ({argc} given)"
            ),
        );
    }
    // SAFETY: exactly `expected` arguments were checked above.
    let argument = unsafe { *argv };
    match check {
        value::ExecCheck::RaiseFrom => {
            // SAFETY: two positional parameters were checked above.
            let cause = unsafe { *argv.add(1) };
            exc::raise_value_from(argument, cause)
        }
        value::ExecCheck::AlwaysFalse => value::FALSE,
        value::ExecCheck::Identity { name } => {
            let Some(target) = exec_lookup(globals_ns, locals_ns, name) else {
                return exec_name_error(name);
            };
            ops::binop(BinOp::Is.code(), argument, target)
        }
        value::ExecCheck::IdentityEither { first, second } => {
            let Some(target) = exec_lookup(globals_ns, locals_ns, first) else {
                return exec_name_error(first);
            };
            if ops::binop(BinOp::Is.code(), argument, target) == value::TRUE {
                return value::TRUE;
            }
            let Some(target) = exec_lookup(globals_ns, locals_ns, second) else {
                return exec_name_error(second);
            };
            ops::binop(BinOp::Is.code(), argument, target)
        }
        value::ExecCheck::IsInstance { name } => {
            let Some(target) = exec_lookup(globals_ns, locals_ns, name) else {
                return exec_name_error(name);
            };
            let roots = crate::heap::root_values(&[argument, target]);
            let result = isinstance(argument, target);
            crate::heap::release_roots(roots);
            result
        }
    }
}

/// Looks a name up in the mappings an exec-compiled function captured.
fn exec_lookup(globals_ns: i64, locals_ns: i64, name: &str) -> Option<i64> {
    namespace_get(globals_ns, name).or_else(|| {
        if locals_ns == globals_ns {
            None
        } else {
            namespace_get(locals_ns, name)
        }
    })
}

fn exec_name_error(name: &str) -> i64 {
    exc::raise_with_message(NAME_ERROR, &format!("name '{name}' is not defined"))
}

/// Recovers the parameter metadata of a function value that lost it.
///
/// A registry-reconstructed value (unpickled function, spawn import) keeps only
/// its wrapper address and name. A live prototype with the same generated
/// wrapper entry runs the same code, so its signature is authoritative; the
/// search goes through the globals store because the name is the only binding
/// a serialized value carries.
fn recover_function_signature(function: i64) -> Option<Vec<value::ParamMeta>> {
    let func = value::as_function(function)?;
    let FunctionBody::Wrapper { entry, captures } = &func.body else {
        return None;
    };
    if *entry == 0 || !captures.is_empty() {
        return None;
    }
    let name = value::function_name(function);
    if name.is_empty() {
        return None;
    }
    for module in globals::module_names() {
        let Some(candidate) = globals::lookup(&module, &name) else {
            continue;
        };
        let Some(candidate_func) = value::as_function(candidate) else {
            continue;
        };
        let FunctionBody::Wrapper {
            entry: candidate_entry,
            captures: candidate_captures,
        } = &candidate_func.body
        else {
            continue;
        };
        if candidate_entry != entry
            || !candidate_captures.is_empty()
            || candidate_func.arity != func.arity
        {
            continue;
        }
        let signature = value::function_signature(candidate);
        if !signature.is_empty() {
            return Some(
                signature
                    .iter()
                    .map(|param| value::ParamMeta {
                        name: param.name.clone(),
                        kind: param.kind,
                        default: param.default,
                    })
                    .collect(),
            );
        }
    }
    None
}

/// The keyword-bindable signature of a native module function, taken from its
/// `ModuleSpec`.
///
/// Native function values carry no attached metadata, so a call that reaches
/// the generic binder (a class-attribute method such as
/// `datetime.fromtimestamp(t, tz=...)`) would otherwise reject keywords. The
/// spec's declared parameter names restore CPython's positional-or-keyword
/// binding; parameters past `min_args` default to `None`, which every native
/// dispatcher already treats as "use the default".
fn native_spec_signature(function: i64) -> Option<Vec<value::ParamMeta>> {
    let func = value::as_function(function)?;
    let FunctionBody::Native { module, name } = &func.body else {
        return None;
    };
    let spec = hydro_ir::stdlib::function(module, name)?;
    if spec.params.is_empty() {
        return None;
    }
    Some(
        spec.params
            .iter()
            .enumerate()
            .map(|(index, param)| value::ParamMeta {
                name: (*param).to_string(),
                kind: ParamKind::Positional,
                default: (index >= spec.min_args).then_some(NONE),
            })
            .collect(),
    )
}

/// The name CPython reports when argument binding fails: the function's
/// `__qualname__` (`C.meth`, `outer.<locals>.inner`). A reassigned
/// `__qualname__` wins over the definition name.
fn call_binder_name(function: i64) -> String {
    let qualified = value::function_qualname(function);
    if qualified.is_empty() {
        value::function_name(function)
    } else {
        qualified
    }
}

/// Materializes keyword name/value pairs for a Hydro call, keeping small
/// keyword lists on the stack.
fn with_keyword_pairs<R>(keywords: &[(String, i64)], dispatch: impl FnOnce(&[i64]) -> R) -> R {
    const STACK_PAIRS: usize = 16;
    let pair_count = keywords.len() * 2;
    if pair_count <= STACK_PAIRS {
        let mut stack = [NONE; STACK_PAIRS];
        for (index, (name, value)) in keywords.iter().enumerate() {
            stack[index * 2] = value::str_alloc(name.clone());
            stack[index * 2 + 1] = *value;
        }
        dispatch(&stack[..pair_count])
    } else {
        let mut pairs: Vec<i64> = Vec::with_capacity(pair_count);
        for (name, value) in keywords {
            pairs.push(value::str_alloc(name.clone()));
            pairs.push(*value);
        }
        dispatch(&pairs)
    }
}

/// Calls `target` with `args` plus keyword pairs bound by parameter name.
///
/// Used by `functools.partial`: a generated wrapper binds by the parameter
/// names codegen attaches through `hydro_function_params`, and a function
/// with full signature metadata binds through the shared [`call_kw`] binder.
/// Every keyword must name a parameter that is not already filled by a
/// positional argument. A callable without parameter names (native function,
/// builtin, getter or a dynamic signature) raises `TypeError` instead of
/// dropping the keywords.
fn call_with_keywords(target: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some(func) = value::as_function(target) {
        if let FunctionBody::BoundMethod {
            receiver, method, ..
        } = &func.body
        {
            return with_keyword_pairs(keywords, |pairs| {
                methods::call_kw(
                    *receiver,
                    method.as_ptr(),
                    method.len(),
                    args.len(),
                    args.as_ptr(),
                    keywords.len(),
                    pairs.as_ptr(),
                )
            });
        }
        if matches!(&func.body, FunctionBody::Builtin(_)) {
            // Builtin bodies have runtime keyword parameters (`print(file=...)`,
            // `__import__(fromlist=...)`, ...); the shared binder knows which
            // names they accept. Previously this path rejected every keyword,
            // so `print(..., sep=...)` failed inside `exec`/doctest code.
            return with_keyword_pairs(keywords, |pairs| {
                call_kw(
                    target,
                    args.len(),
                    args.as_ptr(),
                    keywords.len(),
                    pairs.as_ptr(),
                )
            });
        }
        if let FunctionBody::Native { module, name } = &func.body {
            if crate::modules::native_accepts_keywords(module, name) {
                return with_keyword_pairs(keywords, |pairs| {
                    crate::modules::call_native_kw(
                        module,
                        name,
                        args.len(),
                        args.as_ptr(),
                        keywords.len(),
                        pairs.as_ptr(),
                    )
                });
            }
        }
        // A value with declared parameter metadata binds every keyword by
        // name. The signature may be missing on a closure or a
        // registry-reconstructed function while its user-visible positional
        // names remain attached; [`call_kw`] synthesizes parameter metadata
        // from those names instead of rejecting the call.
        let has_signature = !value::function_signature(target).is_empty();
        let has_params = !value::function_params(target).is_empty()
            && func.flags & value::FUNCTION_FLAG_VARARGS == 0
            && matches!(&func.body, FunctionBody::Wrapper { .. });
        if has_signature || has_params {
            return with_keyword_pairs(keywords, |pairs| {
                call_kw(
                    target,
                    args.len(),
                    args.as_ptr(),
                    keywords.len(),
                    pairs.as_ptr(),
                )
            });
        }
    }
    if value::as_function(target).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not callable", value::type_name_of(target)),
        );
    }
    // Varargs wrappers bind `*args`/`**kwargs` through their dynamic prologue,
    // and a callable without parameter metadata (native getter, identity
    // callable) has no names to bind.
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "{}() does not accept keyword arguments",
            call_binder_name(target)
        ),
    )
}

/// Materialises the operand of a starred call into positional values.
///
/// Lists and tuples are copied directly. Every other iterable is consumed
/// through the iterator ABI: the collected values live in a temporary Hydro list
/// so a collection during generator resume or `next` cannot lose them.
pub(crate) fn star_sequence(star: i64) -> Result<Vec<i64>, i64> {
    if let Some(items) = value::as_list(star).or_else(|| value::as_tuple(star)) {
        return Ok(items.to_vec());
    }
    let iterator = iter::iter_new(star);
    if exc::pending() {
        return Err(NONE);
    }
    let collected = value::list_new(Vec::new());
    loop {
        let mut item = NONE;
        let more = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if more == 0 {
            break;
        }
        container::list_append(collected, item);
        if exc::pending() {
            return Err(NONE);
        }
    }
    Ok(value::as_list(collected)
        .map(|items| items.to_vec())
        .unwrap_or_default())
}

/// `fn(args..., *star)`: calls a function value with one starred positional
/// operand.
///
/// The elements of `star`, any iterable, are appended to the `argc` positional
/// operands in `argv` before dispatching through [`call`]. Non-iterables raise
/// the iterator `TypeError`; a NULL `argv` with a non-zero
/// `argc` is rejected like [`call`] does.
pub(crate) fn call_star(function: i64, argc: usize, argv: *const i64, star: i64) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("function call received {argc} argument(s) without an argument buffer"),
        );
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return exc::raise_with_message(TYPE_ERROR, "function call has too many arguments");
    }
    // Copy the flattened elements before allocating the combined buffer: the
    // source list/tuple stays a live argument (and therefore a GC root) while
    // the call runs.
    let items = match star_sequence(star) {
        Ok(items) => items,
        Err(err) => return err,
    };
    let Some(total) = argc.checked_add(items.len()) else {
        return exc::raise_with_message(TYPE_ERROR, "function call has too many arguments");
    };
    // SAFETY: ABI contract: `argv` points at `argc` readable values; length checked above.
    let mut args: Vec<i64> = Vec::with_capacity(total);
    if argc > 0 {
        unsafe {
            args.extend_from_slice(std::slice::from_raw_parts(argv, argc));
        }
    }
    args.extend_from_slice(&items);
    let scope = if args.is_empty() {
        None
    } else {
        Some(crate::gc::roots::scope_push(args.as_ptr(), args.len()))
    };
    let result = call(function, args.len(), args.as_ptr());
    if let Some(scope) = scope {
        crate::gc::roots::scope_pop(scope);
    }
    result
}

/// `fn(args..., *star, name=value..., **star_map)`: the general indirect call.
///
/// `star`/`star_map` are `NONE` when the caller used no `*`/`**` operand.
/// Positional operands are flattened first (the `argv` prefix, then `star`),
/// named keywords are merged with the `star_map` entries in mapping order, and
/// the result dispatches through [`call_kw`] exactly like a literal keyword
/// call. Duplicate keyword names and non-string mapping keys report CPython's
/// `TypeError`; the flattened values stay rooted while user code runs.
pub(crate) fn call_star_kw(
    function: i64,
    argc: usize,
    argv: *const i64,
    star: i64,
    kwargc: usize,
    kw_argv: *const i64,
    star_map: i64,
) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("function call received {argc} argument(s) without an argument buffer"),
        );
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>()
        || kwargc > isize::MAX as usize / (2 * std::mem::size_of::<i64>())
    {
        return exc::raise_with_message(TYPE_ERROR, "function call has too many arguments");
    }
    let name = value::as_function(function)
        .map(|func| func.name.clone())
        .unwrap_or_else(|| "function".to_string());
    // SAFETY: ABI contract: `argv`/`kw_argv` point at readable buffers whose
    // lengths were validated above.
    let mut args: Vec<i64> = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
    };
    if star != NONE {
        match star_sequence(star) {
            Ok(items) => args.extend_from_slice(&items),
            Err(err) => return err,
        }
    }
    let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwargc);
    if kwargc > 0 {
        if kw_argv.is_null() {
            return exc::raise_with_message(
                TYPE_ERROR,
                "keyword arguments were passed without an argument buffer",
            );
        }
        // SAFETY: ABI contract: `kw_argv` holds `2 * kwargc` readable values.
        let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
        for pair in pairs.as_chunks::<2>().0 {
            let Some(keyword) = value::as_str(pair[0]) else {
                return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
            };
            keywords.push((keyword.to_string(), pair[1]));
        }
    }
    if star_map != NONE {
        // `**` accepts any mapping, not just an exact `dict`: native
        // `OrderedDict`, `defaultdict` and dict-subclass instances implement
        // the mapping protocol too (CPython calls `keys()`/`__getitem__`).
        let Some(mapping) = value::mapping_pairs(star_map) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "argument after ** must be a mapping, not '{}'",
                    value::type_name(star_map)
                ),
            );
        };
        // Copy before allocating: the slice borrows the mapping.
        let entries: Vec<(i64, i64)> = mapping.to_vec();
        for (key, item) in entries {
            let Some(keyword) = value::as_str(key) else {
                return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
            };
            if keywords
                .iter()
                .any(|(existing, _)| existing.as_str() == keyword)
            {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{name}() got multiple values for keyword argument '{keyword}'"),
                );
            }
            keywords.push((keyword.to_string(), item));
        }
    }
    // Publish every flattened positional and keyword value as a root: the
    // vectors are native memory the collector cannot scan, and the keyword
    // name allocations below can collect. The positional vector keeps its own
    // allocation alive for the call, so register it as a root range instead of
    // copying its values into the scoped-root vector.
    let args_scope = if args.is_empty() {
        None
    } else {
        Some(crate::gc::roots::scope_push(args.as_ptr(), args.len()))
    };
    let roots = crate::heap::root_values(&[]);
    for (_, item) in &keywords {
        crate::heap::push_scoped_root(*item);
    }
    let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (keyword, item) in &keywords {
        let name_value = value::str_alloc(keyword.clone());
        // Root the freshly allocated name immediately: `pairs` is native
        // memory the collector cannot scan, and the next name allocation may
        // collect this one before the dispatcher sees the pair. The single
        // release below covers these roots because they start after `roots`.
        crate::heap::push_scoped_root(name_value);
        pairs.push(name_value);
        pairs.push(*item);
    }
    let result = call_kw(
        function,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        pairs.as_ptr(),
    );
    crate::heap::release_roots(roots);
    if let Some(args_scope) = args_scope {
        crate::gc::roots::scope_pop(args_scope);
    }
    result
}

/// Formats parameter names the way CPython's `format_missing` does:
/// `'a'`, `'a' and 'b'`, or `'a', 'b', and 'c'`.
fn quoted_parameter_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [only] => format!("'{only}'"),
        [first, second] => format!("'{first}' and '{second}'"),
        _ => {
            let mut out = String::new();
            for candidate in &names[..names.len() - 1] {
                out.push('\'');
                out.push_str(candidate);
                out.push_str("', ");
            }
            out.push_str("and '");
            out.push_str(names[names.len() - 1]);
            out.push('\'');
            out
        }
    }
}

/// CPython's `missing_arguments` message (`positional` or `keyword-only`),
/// listing every missing name in signature order. The caller only invokes it
/// for a non-empty `names` list, so successful binds never render a name.
fn missing_arguments_message(function: &str, kind: &str, names: &[&str]) -> String {
    format!(
        "{function}() missing {} required {kind} argument{}: {}",
        names.len(),
        if names.len() == 1 { "" } else { "s" },
        quoted_parameter_names(names)
    )
}

/// CPython's `too_many_positional` message.
///
/// `positional` is the declared positional parameter count (`co_argcount`),
/// `defaults` the number of trailing positional defaults, `given` the number
/// of positional arguments supplied, and `kwonly_given` the keyword-only
/// parameters already bound by keyword.
pub(crate) fn too_many_positional_message(
    function: &str,
    positional: usize,
    defaults: usize,
    given: usize,
    kwonly_given: usize,
) -> String {
    let (range, plural) = if defaults > 0 {
        (
            format!("from {} to {positional}", positional - defaults),
            true,
        )
    } else {
        (positional.to_string(), positional != 1)
    };
    let mut message = format!(
        "{function}() takes {range} positional argument{} but {given}",
        if plural { "s" } else { "" }
    );
    if kwonly_given > 0 {
        message.push_str(&format!(
            " positional argument{} (and {kwonly_given} keyword-only argument{})",
            if given == 1 { "" } else { "s" },
            if kwonly_given == 1 { "" } else { "s" }
        ));
    }
    message.push_str(if given == 1 && kwonly_given == 0 {
        " was given"
    } else {
        " were given"
    });
    message
}

/// Decodes the raw keyword name/value buffer into owned keyword pairs,
/// validating that every name is a `str`.
fn keyword_pairs(kwargc: usize, kw_argv: *const i64) -> Result<Vec<(String, i64)>, i64> {
    // SAFETY: the caller validated the buffer for nonzero `kwargc`; empty
    // keyword lists do not dereference `kw_argv` (which may be NULL).
    let pairs: &[i64] = if kwargc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
    };
    let mut keywords = Vec::with_capacity(kwargc);
    for pair in pairs.as_chunks::<2>().0 {
        let Some(keyword) = value::as_str(pair[0]) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "keyword name must be str",
            ));
        };
        keywords.push((keyword.to_string(), pair[1]));
    }
    Ok(keywords)
}

/// `fn(args..., name=value...)`: runtime keyword binding for a function value.
///
/// Generated functions carry their full parameter metadata and a uniform
/// full-argv trampoline. Builtins with named parameters (`print`, `zip`,
/// `max`/`min`, `eval`/`exec` and `__import__`) bind their keywords here;
/// every other native/builtin value validates its own positional arity and
/// rejects keywords.
pub(crate) fn call_kw(
    function: i64,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("function call received {argc} argument(s) without an argument buffer"),
        );
    }
    if kwargc == 0 {
        // A generated function may still use its metadata for omitted
        // defaults; only native/builtin values fall back to the positional
        // call here.
        let Some(func) = value::as_function(function) else {
            return call(function, argc, argv);
        };
        let signature = &func.signature;
        let entry = func.full_entry;
        if signature.is_empty() || entry == 0 {
            return call(function, argc, argv);
        }
        // An exact positional call binds nothing by name: build the slot vector
        // on the stack (positional arguments plus the hidden closure-capture
        // slots, which carry their value as the parameter default) and hand it
        // to the uniform full entry directly instead of running the generic
        // binder, which copies the signature, the name and every slot per call.
        const FAST_SLOTS: usize = 16;
        let is_capture = |param: &value::ParamMeta| {
            param.kind == ParamKind::KwOnly && param.name.starts_with("\u{0}capture")
        };
        if func.flags & value::FUNCTION_FLAG_SLOT_BINDABLE != 0
            && value::function_visible_parameter_count(func) >= argc
            && matches!(&func.body, FunctionBody::Wrapper { .. })
            && func.flags & (value::FUNCTION_FLAG_ASYNC | value::FUNCTION_FLAG_GENERATOR) == 0
        {
            // SAFETY: caller contract; `argc` values are readable (checked
            // non-null above when `argc > 0`).
            let args: &[i64] = if argc == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(argv, argc) }
            };
            let mut slots = [NONE; FAST_SLOTS];
            let mut next = 0usize;
            let mut complete = true;
            for (index, param) in signature.iter().enumerate() {
                if is_capture(param) {
                    // Hidden parameters always keep their literal default
                    // (`default_for_param` ignores `__kwdefaults__` for them).
                    match param.default {
                        Some(captured) => slots[index] = captured,
                        None => {
                            complete = false;
                            break;
                        }
                    }
                } else if next < args.len() {
                    slots[index] = args[next];
                    next += 1;
                } else {
                    // Omitted trailing positional parameter: bind its literal
                    // default directly, or fall through to the shared binder
                    // for the precise missing-argument error.
                    match param.default {
                        Some(default) => slots[index] = default,
                        None => {
                            complete = false;
                            break;
                        }
                    }
                }
                // Native functions with a full signature and trampoline
                // (`asyncio.sleep(delay, result=None)`, native methods with
                // optional trailing parameters) bind omitted trailing
                // positional defaults directly from the signature slots. A
                // missing required parameter or any non-positional kind falls
                // through to the generic binder so its error wording and
                // keyword-only/`**kwargs` semantics stay exact.
                if matches!(&func.body, FunctionBody::Native { .. })
                    && signature.iter().all(|param| {
                        !param.name.starts_with('\0')
                            && matches!(param.kind, ParamKind::Positional | ParamKind::PosOnly)
                    })
                    && argc <= signature.len()
                    && signature
                        .iter()
                        .filter(|param| param.default.is_none())
                        .count()
                        <= argc
                {
                    // SAFETY: caller contract; `argc` values are readable (checked
                    // non-null above when `argc > 0`).
                    let args: &[i64] = if argc == 0 {
                        &[]
                    } else {
                        unsafe { std::slice::from_raw_parts(argv, argc) }
                    };
                    let mut slots = [NONE; FAST_SLOTS];
                    let mut complete = true;
                    for (index, param) in signature.iter().enumerate() {
                        if index < argc {
                            slots[index] = args[index];
                        } else {
                            match param.default {
                                Some(default) => slots[index] = default,
                                None => {
                                    complete = false;
                                    break;
                                }
                            }
                        }
                    }
                    if complete {
                        return call_full_entry(entry, &slots[..signature.len()]);
                    }
                }
            }
            if complete {
                let wrapper_entry = match &func.body {
                    FunctionBody::Wrapper { entry: wrapper, .. } => *wrapper,
                    _ => 0,
                };
                return if wrapper_entry == 0 {
                    call_full_entry(entry, &slots[..signature.len()])
                } else {
                    call_generated_full_entry(entry, &slots[..signature.len()])
                };
            }
        }
    }
    if kwargc > 0
        && (kw_argv.is_null() || kwargc > isize::MAX as usize / (2 * std::mem::size_of::<i64>()))
    {
        return exc::raise_with_message(
            TYPE_ERROR,
            "keyword arguments were passed without an argument buffer",
        );
    }
    if let Some(result) = vectorcall_override_result_fast(function) {
        return result;
    }
    if value::as_ext_object(function).is_some() {
        return modules::extension::ext_object_call_kw(function, argc, argv, kwargc, kw_argv);
    }
    // A `staticmethod` object is callable and forwards both arguments and
    // keywords to its wrapped target (Python 3.10+).
    if let Some(state) = value::as_descriptor(function) {
        if state.kind == value::DescriptorKind::Staticmethod {
            return call_kw(state.target, argc, argv, kwargc, kw_argv);
        }
    }
    if value::as_class(function).is_some() {
        let class = function;
        // SAFETY: checked above; caller contract.
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        // Cached native exception classes construct straight from their
        // arguments; skip the metaclass and registry checks below.
        if let Some(tag) = exc::exception_tag_of_class(class) {
            if kwargc == 0 {
                return instantiate_exception_kw(tag, args, &[]);
            }
            let keywords = match keyword_pairs(kwargc, kw_argv) {
                Ok(keywords) => keywords,
                Err(error) => return error,
            };
            return instantiate_exception_kw(tag, args, &keywords);
        }
        if let Some(base) = value::extension_class_base(class) {
            return modules::extension::ext_object_call_kw(base, argc, argv, kwargc, kw_argv);
        }
        let keywords = match keyword_pairs(kwargc, kw_argv) {
            Ok(keywords) => keywords,
            Err(error) => return error,
        };
        // `complex` is the canonical cached native scalar class B. Keyword
        // construction must build the `KIND_COMPLEX` payload instead of a
        // blank `KIND_INSTANCE` with no scalar payload (whose repr recurses).
        // A subclass inheriting `complex.__new__` shares the same payload and
        // then runs its own `__init__` when it defines one.
        if value::is_native_complex_class(class) {
            return complex_new_keyword(argc, argv, kwargc, kw_argv);
        }
        if let Some(("complex", native)) = value::native_scalar_base(class) {
            if class != native && value::class_lookup_owner(class, "__new__") == Some(native) {
                let payload = complex_new_keyword(argc, argv, kwargc, kw_argv);
                if exc::pending() {
                    return NONE;
                }
                let roots = crate::heap::root_values(std::slice::from_ref(&payload));
                let instance = value::instance_new(class);
                crate::heap::push_scoped_root(instance);
                value::instance_set_scalar_payload(instance, payload);
                let mut roots_source = Vec::with_capacity(1 + args.len() + keywords.len());
                roots_source.push(instance);
                roots_source.extend_from_slice(args);
                roots_source.extend(keywords.iter().map(|(_, item)| *item));
                crate::heap::root_values(&roots_source);
                let init_slot = constructor_slot(class, "__init__", instance);
                if exc::pending() {
                    crate::heap::release_roots(roots);
                    return NONE;
                }
                if let Some((kind, init)) = init_slot {
                    let owner = value::class_lookup_owner(class, "__init__");
                    if !value::is_object_init(init)
                        && !owner.is_some_and(value::is_cached_type_class)
                        && !value::function_signature(init).is_empty()
                        && value::function_full_entry(init) != 0
                    {
                        let _defining_guard = owner.map(methods::DefiningClassGuard::enter);
                        let _ = methods::call_user_method(
                            instance, class, kind, init, "__init__", args, &keywords,
                        );
                        if exc::pending() {
                            crate::heap::release_roots(roots);
                            return NONE;
                        }
                    }
                }
                crate::heap::release_roots(roots);
                return instance;
            }
        }
        // A TypedDict is a runtime dict factory (`ConfigDict(title=None, ...)`
        // builds a dict; `typing_extensions` assigns `__call__ = dict` on
        // `_TypedDictMeta`), so it keeps its construction path ahead of the
        // metaclass hook.
        if crate::modules::typing::is_typeddict_class(class) {
            return typed_dict_construct(args, &keywords);
        }
        // Functional `typing.NamedTuple(...)`; the keyword map is the
        // deprecated `name=type` field form.
        if crate::modules::typing::is_namedtuple_placeholder_class(class) {
            return crate::modules::typing::named_tuple_construct(args, &keywords);
        }
        // CPython's call protocol dispatches `Class(...)` through
        // `type(Class).__call__` before any construction machinery, so a
        // metaclass that defines `__call__` (enum's `EnumType`, whose
        // functional API is `Enum('Name', 'A B', module=...)`) intercepts the
        // call. The native `type.__call__` slot is the default constructor
        // path, so it leaves the fast path below in place.
        if let Some(result) = methods::metaclass_call(class, args, &keywords) {
            return result;
        }
        // A user class derived from a native exception class packages its
        // keywords through the same subclass-aware exception payload as the
        // positional constructor, so `MyError(msg, name=...)` keeps the
        // class identity and the group/OSError parsers see the real class.
        if let Some(tag) = value::exception_tag_of_derived_class(class) {
            // `type.__call__` runs a compiled `__new__` before the native
            // payload exists exactly as it does for a positional call, so a
            // subclass whose `__new__` accepts keyword-only extras builds
            // itself here instead of inheriting the built-in exception
            // constructor's "takes no keyword arguments" contract.
            if let Some(result) = call_user_new(class, args, &keywords) {
                return result;
            }
            let payload = exc::exception_value_from_call(tag, args, &[]);
            if exc::pending() {
                return NONE;
            }
            let Some(data) = value::exception_clone(payload) else {
                return payload;
            };
            let instance = value::exc_instance_new(class, data);
            let mut roots_source = Vec::with_capacity(1 + args.len() + keywords.len());
            roots_source.push(instance);
            roots_source.extend_from_slice(args);
            roots_source.extend(keywords.iter().map(|(_, item)| *item));
            let roots = crate::heap::root_values(&roots_source);
            let result = match value::class_member(class, "__init__") {
                Some((kind, init))
                    if !value::function_signature(init).is_empty()
                        && value::function_full_entry(init) != 0 =>
                {
                    let _ = methods::call_user_method(
                        instance, class, kind, init, "__init__", args, &keywords,
                    );
                    if exc::pending() {
                        NONE
                    } else {
                        instance
                    }
                }
                // `BaseException.__init__` accepts no keywords; a user class
                // without its own `__init__` inherits that contract, so name
                // the class exactly like CPython instead of silently dropping
                // the keyword arguments.
                _ if !keywords.is_empty() => {
                    let name = value::class_display_name(class)
                        .unwrap_or("exception")
                        .to_string();
                    exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("{name}() takes no keyword arguments"),
                    )
                }
                _ => instance,
            };
            crate::heap::release_roots(roots);
            return result;
        }
        // `types.GenericAlias(origin, args)` and the
        // `classmethod(types.GenericAlias)` hooks (`_collections_abc`, Cython
        // types) build a parameterized alias instead of a blank instance.
        if crate::modules::typing::is_generic_alias_class(class) {
            return crate::modules::typing::generic_alias_call(args, &keywords);
        }
        // The functional `typing.NamedTuple(typename, fields, **kwds)` builds a
        // tuple record class; it is a special-form class value, not a normal
        // type, so it never reaches the instance constructor below.
        if crate::modules::typing::is_namedtuple_class(class) {
            return crate::modules::typing::namedtuple_functional(args, &keywords);
        }
        // `functools.partial` is a real class value (its type checks and PEP
        // 604 union membership need one), so calling the value must still
        // build the partial function object rather than a blank instance.
        if value::is_partial_class(class) {
            let Some((&target, bound)) = args.split_first() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "type 'functools.partial' takes at least one argument",
                );
            };
            return value::partial_new_with_keywords(target, bound.to_vec(), keywords);
        }
        // `datetime.date(...)`, `datetime.timedelta(days=...)`, ... bind their
        // declared parameters by name. The marker identifies the native value
        // classes without consulting a display name or the registry for an
        // ordinary user class.
        if value::is_native_date_class(class) {
            if let Some(result) = crate::modules::datetime::instantiate_kw(class, args, &keywords) {
                return result;
            }
        }
        // `io` stream classes are cached class values (they carry `isinstance`
        // and `type()` identity), so calling a stored `io.FileIO` runs the
        // matching module-level factory. A user subclass is not the cached
        // class and keeps the ordinary class path.
        if value::is_native_io_class(class) {
            if let Some(result) = crate::modules::io_instantiate(class, args, &keywords) {
                return result;
            }
        }
        // `socket.SocketType`/`socket.socket` is the cached class `type()`
        // reports for sockets; its constructor is the socket factory, with
        // `family`/`type`/`proto` bound by name. The class carries a marker
        // so any native sibling class minted by another thread's cache is
        // recognized while a user class named `socket` is not.
        if crate::modules::socket::is_socket_class(class) {
            return crate::modules::socket::call_kw("socket", "socket", args, keywords);
        }
        if value::is_semlock_class(class) {
            return crate::modules::multiprocessing::semlock::semlock_construct(
                class, args, &keywords,
            );
        }
        // The cached `builtins.frozendict` class builds an immutable mapping
        // instance (its keywords are data entries) instead of a blank native
        // instance.
        if value::is_native_frozendict_class(class) {
            return crate::modules::builtins::frozendict_instantiate(args, &keywords);
        }
        // `collections.defaultdict`'s module value is a class (it carries the
        // `__repr__` that `pprint` keys its dispatch table by), so calling the
        // value must still run the real constructor.
        if value::is_native_defaultdict_class(class) {
            return crate::modules::collections::call_kw("defaultdict", args, &keywords);
        }
        // `codecs.CodecInfo(...)` builds the native codec-registry entry.
        if value::is_native_codecinfo_class(class) {
            return crate::modules::codecs_codecinfo_new(args, &keywords);
        }
        // The `pathlib` pure-path classes construct the same native `Path`
        // value as `pathlib.Path`; the helper validates the identity and the
        // platform-specific `PosixPath`/`WindowsPath` rules.
        if value::is_native_pathlib_class(class) {
            if let Some(result) = modules::pathlib_instantiate(class, args, &keywords) {
                return result;
            }
        }
        // `type.__call__` runs a compiled `__new__` before the default
        // allocation and `__init__` (pure-Python `_pydatetime` classes build
        // themselves there).
        if let Some(result) = call_user_new(class, args, &keywords) {
            return result;
        }
        let instance = value::instance_new(class);
        // A user descriptor (`partialmethod`) binds the receiver itself, so
        // call its result without prepending the instance.
        if let Some(init) = user_init_descriptor(class, instance) {
            if exc::pending() {
                return NONE;
            }
            let roots = crate::heap::root_values(std::slice::from_ref(&instance));
            let _ = call_with_keywords(init, args, &keywords);
            crate::heap::release_roots(roots);
            return if exc::pending() { NONE } else { instance };
        }
        let init_slot = constructor_slot(class, "__init__", instance);
        if exc::pending() {
            return NONE;
        }
        let Some((kind, init)) = init_slot else {
            if !args.is_empty() || !keywords.is_empty() {
                let name = value::class_display_name(class)
                    .unwrap_or("class")
                    .to_string();
                if let Some((keyword, _)) = keywords.first() {
                    // A built-in exception class keeps its constructor contract
                    // even when it reaches the generic class path (for example
                    // after its tag cache entry was dropped): name the class
                    // and the offending keyword instead of the generic
                    // "class takes no arguments". User exception classes with
                    // no `__init__` inherit `BaseException`'s keyword refusal.
                    let is_exception = value::exception_tag_of_derived_class(class).is_some()
                        || hydro_ir::ExcKind::from_class_name(&name).is_some()
                        || hydro_ir::ExcKind::from_name(&name).is_some();
                    let message = if is_exception {
                        format!("{name}() got an unexpected keyword argument '{keyword}'")
                    } else {
                        format!("{name}() takes no keyword arguments")
                    };
                    return exc::raise_with_message(TYPE_ERROR, &message);
                }
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{name}() takes no arguments"),
                );
            }
            return instance;
        };
        // CPython's `object.__init__`: it accepts no arguments unless the
        // allocator already consumed them (a custom `__new__`), exactly like
        // the positional class-call path.
        if value::is_object_init(init) {
            if args.is_empty() && keywords.is_empty() {
                return instance;
            }
            if methods::class_has_custom_new(class) {
                return instance;
            }
            let name = value::class_display_name(class).unwrap_or("class");
            return exc::raise_with_message(TYPE_ERROR, &format!("{name}() takes no arguments"));
        }
        if value::function_signature(init).is_empty() || value::function_full_entry(init) == 0 {
            // A native class constructor (for example `pickle.Unpickler`,
            // whose class is a native value and whose inherited `__init__` is
            // a native method value). The generated-method binder cannot see
            // it, but the method spec may declare keyword parameters: bind
            // them through the module keyword dispatcher with the receiver in
            // the leading slot, exactly like an instance call.
            if let Some(function) = value::as_function(init) {
                if let FunctionBody::Native { module, name } = &function.body {
                    if crate::modules::native_accepts_keywords(module, name) {
                        let mut call_args = Vec::with_capacity(args.len() + 1);
                        match kind {
                            MethodKind::Staticmethod => {}
                            MethodKind::Classmethod => call_args.push(class),
                            _ => call_args.push(instance),
                        }
                        call_args.extend_from_slice(args);
                        // The instance, the positional values and the keyword
                        // values are native memory the collector does not scan;
                        // root them before the keyword-name allocations below.
                        let mut roots_source = Vec::with_capacity(1 + args.len() + keywords.len());
                        roots_source.push(instance);
                        roots_source.extend_from_slice(args);
                        roots_source.extend(keywords.iter().map(|(_, item)| *item));
                        let roots = crate::heap::root_values(&roots_source);
                        let mut pairs: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
                        for (keyword, item) in &keywords {
                            let name_value = value::str_alloc(keyword.clone());
                            // Root the freshly allocated name immediately: the
                            // next allocation must not collect it before the
                            // dispatcher sees the pair. The single release below
                            // covers these roots because they start after
                            // `roots`.
                            crate::heap::root_values(std::slice::from_ref(&name_value));
                            pairs.push(name_value);
                            pairs.push(*item);
                        }
                        let _ = crate::modules::call_native_kw(
                            module,
                            name,
                            call_args.len(),
                            call_args.as_ptr(),
                            keywords.len(),
                            pairs.as_ptr(),
                        );
                        crate::heap::release_roots(roots);
                        return if exc::pending() { NONE } else { instance };
                    }
                }
            }
            return exc::raise_with_message(
                TYPE_ERROR,
                "class constructor does not support keyword arguments",
            );
        }
        // Record the class whose body owns this initializer so a zero-argument
        // `super()` inside it starts after that class, exactly like the
        // positional class-call path above.
        let _defining_guard =
            value::class_lookup_owner(class, "__init__").map(methods::DefiningClassGuard::enter);
        let _ = methods::call_user_method(instance, class, kind, init, "__init__", args, &keywords);
        return if exc::pending() { NONE } else { instance };
    }
    // An instance with a `__call__` accepts keywords through the method
    // binder, exactly like its positional call path. This is how a
    // `functools.singledispatch` dispatcher forwards `**kwargs` to the
    // selected implementation.
    if let Some(instance) = value::as_instance(function) {
        if let Some(result) =
            crate::modules::functools::lru_try_call_kw(function, argc, argv, kwargc, kw_argv)
        {
            return result;
        }
        if value::class_lookup(instance.class, "__call__").is_some() {
            return methods::call_kw(
                function,
                b"__call__".as_ptr(),
                "__call__".len(),
                argc,
                argv,
                kwargc,
                kw_argv,
            );
        }
    }
    if let Some(func) = value::as_function(function) {
        if let FunctionBody::Hna { module, index } = &func.body {
            return crate::native::call_function_kw(*module, *index, argc, argv, kwargc, kw_argv);
        }
        if let FunctionBody::BoundMethod {
            receiver, method, ..
        } = &func.body
        {
            return methods::call_kw(
                *receiver,
                method.as_ptr(),
                method.len(),
                argc,
                argv,
                kwargc,
                kw_argv,
            );
        }
        // Native functions whose spec declares dynamic keywords
        // (`contextlib`'s `contextmanager` wrapper) forward the names to the
        // callee through the module dispatcher instead of rejecting them.
        if let FunctionBody::Native { module, name } = &func.body {
            if crate::modules::native_accepts_keywords(module, name) {
                return crate::modules::call_native_kw(module, name, argc, argv, kwargc, kw_argv);
            }
        }
        // `zip(*iterables, strict=...)`: the only keyword `zip` accepts. The
        // flag is evaluated like CPython's `PyObject_IsTrue`, so any object
        // works; a duplicate or unknown keyword reports `TypeError` without
        // dropping it.
        if matches!(
            &func.body,
            FunctionBody::Native {
                module: "builtins",
                name: "sorted",
            }
        ) {
            return sorted_keywords(argc, argv, kwargc, kw_argv);
        }
        if matches!(&func.body, FunctionBody::Builtin(Builtin::Zip))
            || matches!(
                &func.body,
                FunctionBody::Native {
                    module: "builtins",
                    name: "zip",
                }
            )
        {
            let mut strict = false;
            let mut seen = false;
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    if keyword != "strict" {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("zip() got an unexpected keyword argument '{keyword}'"),
                        );
                    }
                    if seen {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "zip() got multiple values for keyword argument 'strict'",
                        );
                    }
                    strict = value::truthy(pair[1]);
                    seen = true;
                }
            }
            return zip_strict(argc, argv, strict);
        }
        // `map(function, iterable, *iterables, strict=...)`: `strict` is the
        // only keyword CPython 3.14's `map` accepts. The flag is evaluated
        // like a normal truth test, so any object works.
        if matches!(&func.body, FunctionBody::Builtin(Builtin::Map)) {
            let mut strict = false;
            let mut seen = false;
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    if keyword != "strict" {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("map() got an unexpected keyword argument '{keyword}'"),
                        );
                    }
                    if seen {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            "map() got multiple values for keyword argument 'strict'",
                        );
                    }
                    strict = value::truthy(pair[1]);
                    seen = true;
                }
            }
            if argc < 2 || argv.is_null() {
                return builtin_arity_error("map", "at least 2", argc);
            }
            // SAFETY: `argv` points at `argc` readable values (checked above).
            let arguments = unsafe { std::slice::from_raw_parts(argv, argc) };
            return map_many_strict(arguments[0], &arguments[1..], strict);
        }
        // `print(*args, sep=..., end=..., file=..., flush=...)` is one of the
        // builtins with runtime keyword parameters. The name may arrive as the
        // canonical builtin value or as the `builtins.print` module wrapper
        // (a name lookup inside `exec`/doctest namespaces does the latter).
        if matches!(&func.body, FunctionBody::Builtin(Builtin::Print))
            || matches!(
                &func.body,
                FunctionBody::Native {
                    module: "builtins",
                    name: "print",
                }
            )
        {
            let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwargc);
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    keywords.push((keyword.to_string(), pair[1]));
                }
            }
            return print_with_keywords(argc, argv, &keywords);
        }
        // `__import__(name, globals=None, locals=None, fromlist=(), level=0)`:
        // CPython 3.14 accepts every parameter by name. Merge the positional
        // prefix with the keyword pairs into the five-slot positional vector
        // the module entry point reads, padding omitted slots with `None`.
        // Unknown and duplicate names are rejected instead of being dropped.
        if matches!(&func.body, FunctionBody::Builtin(Builtin::Import)) {
            const PARAMS: [&str; 5] = ["name", "globals", "locals", "fromlist", "level"];
            if argc > PARAMS.len() {
                return builtin_arity_error("__import__", "1 to 5", argc);
            }
            let mut slots: Vec<Option<i64>> = vec![None; PARAMS.len()];
            if argc > 0 {
                // SAFETY: NULL with argc > 0 was rejected at entry.
                let positional = unsafe { std::slice::from_raw_parts(argv, argc) };
                for (index, argument) in positional.iter().enumerate() {
                    slots[index] = Some(*argument);
                }
            }
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    let Some(index) = PARAMS.iter().position(|param| *param == keyword) else {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("__import__() got an unexpected keyword argument '{keyword}'"),
                        );
                    };
                    if slots[index].is_some() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("__import__() got multiple values for argument '{keyword}'"),
                        );
                    }
                    slots[index] = Some(pair[1]);
                }
            }
            if slots[0].is_none() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "__import__() missing required argument 'name' (pos 1)",
                );
            }
            let bound: Vec<i64> = slots.into_iter().map(|slot| slot.unwrap_or(NONE)).collect();
            let roots = crate::heap::root_values(&bound);
            let result = crate::modules::builtins::import_from_core(&bound);
            crate::heap::release_roots(roots);
            return result;
        }
        // Partial application forwards keywords to the wrapped callable:
        // `classmethod(f)` binds the class positionally and must still accept
        // `C.f(k=1)`; the same path serves `functools.partial`.
        if let FunctionBody::Partial {
            function: inner,
            args: bound_args,
            keywords: bound_keywords,
        } = &func.body
        {
            let inner = *inner;
            let mut merged_args: Vec<i64> = bound_args.clone();
            if argc > 0 {
                // SAFETY: NULL checked at entry; `argv..argv+argc` is readable.
                let supplied = unsafe { std::slice::from_raw_parts(argv, argc) };
                merged_args.extend_from_slice(supplied);
            }
            let mut merged_keywords: Vec<(String, i64)> = bound_keywords.clone();
            if kwargc > 0 {
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    if let Some(existing) = merged_keywords
                        .iter_mut()
                        .find(|(existing, _)| existing.as_str() == keyword)
                    {
                        // `functools.partial`: call-site keywords override the
                        // keywords bound at construction time.
                        existing.1 = pair[1];
                        continue;
                    }
                    merged_keywords.push((keyword.to_string(), pair[1]));
                }
            }
            let mut roots_source = merged_args.clone();
            roots_source.extend(merged_keywords.iter().map(|(_, item)| *item));
            let roots = crate::heap::root_values(&roots_source);
            let mut pairs: Vec<i64> = Vec::with_capacity(merged_keywords.len() * 2);
            for (keyword, item) in &merged_keywords {
                pairs.push(value::str_alloc(keyword.clone()));
                pairs.push(*item);
            }
            let result = call_kw(
                inner,
                merged_args.len(),
                merged_args.as_ptr(),
                merged_keywords.len(),
                pairs.as_ptr(),
            );
            crate::heap::release_roots(roots);
            return result;
        }
    }
    let Some(func) = value::as_function(function) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not callable", value::type_name_of(function)),
        );
    };
    // `eval`/`exec` are builtins with named parameters. Bind `source`,
    // `globals` and `locals` keywords into the positional slots their runtime
    // entry points expect; every other builtin rejects keywords (matching its
    // direct call lowering).
    if let FunctionBody::Builtin(builtin) = &func.body {
        // `enumerate(iterable, start=0)`: both parameters are positional or
        // keyword. Merge positional and keyword slots, rejecting unknown or
        // duplicate names with CPython's messages.
        if matches!(builtin, Builtin::Enumerate) {
            const PARAMS: [&str; 2] = ["iterable", "start"];
            if argc > PARAMS.len() {
                return builtin_arity_error("enumerate", "1 or 2", argc);
            }
            let mut slots: Vec<Option<i64>> = vec![None; PARAMS.len()];
            if argc > 0 {
                // SAFETY: NULL with argc > 0 was rejected at entry.
                let positional = unsafe { std::slice::from_raw_parts(argv, argc) };
                for (index, argument) in positional.iter().enumerate() {
                    slots[index] = Some(*argument);
                }
            }
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    let Some(index) = PARAMS.iter().position(|param| *param == keyword) else {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("enumerate() got an unexpected keyword argument '{keyword}'"),
                        );
                    };
                    if slots[index].is_some() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("enumerate() got multiple values for argument '{keyword}'"),
                        );
                    }
                    slots[index] = Some(pair[1]);
                }
            }
            let Some(iterable) = slots[0] else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "enumerate() missing required argument 'iterable' (pos 1)",
                );
            };
            let start = slots[1].unwrap_or_else(|| ops::int_result(0));
            return enumerate(iterable, start);
        }
        // `type(name, bases, namespace, **kwds)`: CPython forwards the
        // class-header keywords to the metaclass resolved from the bases
        // (`EnumType.__new__(..., boundary=..., _simple=...)`). `type(x, **kw)`
        // has no keyword parameters and is rejected.
        if matches!(builtin, Builtin::Type) {
            let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwargc);
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    if keywords
                        .iter()
                        .any(|(existing, _)| existing.as_str() == keyword)
                    {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("type() got multiple values for keyword argument '{keyword}'"),
                        );
                    }
                    keywords.push((keyword.to_string(), pair[1]));
                }
            }
            let roots_source: Vec<i64> = keywords.iter().map(|(_, item)| *item).collect();
            let roots = crate::heap::root_values(&roots_source);
            let result = type_build_kw(argc, argv, &keywords);
            crate::heap::release_roots(roots);
            return result;
        }
        // `dict([source], **kwargs)`: CPython builds the mapping from the
        // optional positional source and then layers the keyword arguments on
        // top, with later keys winning. The keyword names are not declared
        // parameters, so the binder collects them all.
        if matches!(builtin, Builtin::Dict) {
            if argc > 1 {
                return builtin_arity_error("dict", "at most 1", argc);
            }
            let source = if argc == 0 {
                None
            } else {
                // SAFETY: nil with argc > 0 was rejected by the caller.
                Some(unsafe { *argv })
            };
            let mut keywords: Vec<(String, i64)> = Vec::with_capacity(kwargc);
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
                    };
                    keywords.push((keyword.to_string(), pair[1]));
                }
            }
            return dict_build(source, &keywords);
        }
        if matches!(builtin, Builtin::Eval | Builtin::Exec) {
            // SAFETY: nil with argc > 0 was rejected by the caller.
            let args: &[i64] = if argc == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(argv, argc) }
            };
            // `exec` takes the keyword-only `closure` as a fourth argument;
            // `eval` keeps the three-argument limit.
            let max_args = if *builtin == Builtin::Exec { 4 } else { 3 };
            if args.len() > max_args {
                return builtin_arity_error(
                    builtin.name(),
                    if max_args == 4 { "1 to 4" } else { "1 to 3" },
                    args.len(),
                );
            }
            let mut slots: [Option<i64>; 4] = [None; 4];
            for (index, argument) in args.iter().copied().enumerate() {
                slots[index] = Some(argument);
            }
            let pairs = if kwargc == 0 {
                &[][..]
            } else {
                // SAFETY: the caller validated the buffer and its length.
                unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
            };
            let mut provided = slots
                .iter()
                .rposition(Option::is_some)
                .map_or(0, |index| index + 1);
            for pair in pairs.as_chunks::<2>().0 {
                let Some(keyword) = value::as_str(pair[0]) else {
                    return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                };
                let index = match keyword {
                    "source" => 0,
                    "globals" => 1,
                    "locals" => 2,
                    // `exec`'s keyword-only `closure`; `eval` rejects it.
                    "closure" if builtin == &Builtin::Exec => 3,
                    _ => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "{}() got an unexpected keyword argument '{keyword}'",
                                builtin.name()
                            ),
                        )
                    }
                };
                if slots[index].is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "{}() got multiple values for argument '{keyword}'",
                            builtin.name()
                        ),
                    );
                }
                slots[index] = Some(pair[1]);
                provided = provided.max(index + 1);
            }
            let mut bound = [NONE; 4];
            for (index, slot) in slots.into_iter().take(provided).enumerate() {
                bound[index] = slot.unwrap_or(NONE);
            }
            return call_builtin_traced(*builtin, function, provided, bound.as_ptr());
        }
        // `compile(source, filename, mode, flags=0, dont_inherit=False,
        // optimize=-1, *, _feature_version=-1)`: CPython accepts the first
        // six parameters by name; `_feature_version` is a keyword-only
        // compatibility knob with no effect here (the parser already targets
        // 3.14). The AST/bytecode path still runs through the positional
        // `builtin_compile` below.
        if matches!(builtin, Builtin::Compile) {
            // SAFETY: nil with argc > 0 was rejected by the caller.
            let args: &[i64] = if argc == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(argv, argc) }
            };
            const COMPILE_PARAMS: [&str; 6] = [
                "source",
                "filename",
                "mode",
                "flags",
                "dont_inherit",
                "optimize",
            ];
            if args.len() > COMPILE_PARAMS.len() {
                return builtin_arity_error("compile", "3 to 6", args.len());
            }
            let mut slots: [Option<i64>; 6] = [None; 6];
            for (index, argument) in args.iter().copied().enumerate() {
                slots[index] = Some(argument);
            }
            let pairs = if kwargc == 0 {
                &[][..]
            } else {
                // SAFETY: the caller validated the buffer and its length.
                unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
            };
            let mut provided = slots
                .iter()
                .rposition(Option::is_some)
                .map_or(0, |index| index + 1);
            for pair in pairs.as_chunks::<2>().0 {
                let Some(keyword) = value::as_str(pair[0]) else {
                    return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                };
                if keyword == "_feature_version" {
                    continue;
                }
                let Some(index) = COMPILE_PARAMS.iter().position(|param| *param == keyword) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("compile() got an unexpected keyword argument '{keyword}'"),
                    );
                };
                if slots[index].is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("compile() got multiple values for argument '{keyword}'"),
                    );
                }
                slots[index] = Some(pair[1]);
                provided = provided.max(index + 1);
            }
            let mut bound = [NONE; 6];
            for (index, slot) in slots.into_iter().take(provided).enumerate() {
                bound[index] = slot.unwrap_or(NONE);
            }
            return call_builtin_traced(*builtin, function, provided, bound.as_ptr());
        }
        // `property(fget=None, fset=None, fdel=None, doc=None)`: all four
        // parameters are accepted by name (CPython 3.14 makes them
        // keyword-or-positional). Missing leading slots are padded with
        // `NONE`, so `property(fset=f)` builds a write-only property.
        if matches!(builtin, Builtin::Property) {
            if argc > 4 {
                return builtin_arity_error("property", "0 to 4", argc);
            }
            let mut slots: [Option<i64>; 4] = [None; 4];
            if argc > 0 {
                // SAFETY: nil with argc > 0 was rejected at the caller.
                let positional = unsafe { std::slice::from_raw_parts(argv, argc) };
                for (index, argument) in positional.iter().enumerate() {
                    slots[index] = Some(*argument);
                }
            }
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    let index = match keyword {
                        "fget" => 0usize,
                        "fset" => 1,
                        "fdel" => 2,
                        "doc" => 3,
                        _ => {
                            return exc::raise_with_message(
                                TYPE_ERROR,
                                &format!(
                                    "property() got an unexpected keyword argument '{keyword}'"
                                ),
                            )
                        }
                    };
                    if slots[index].is_some() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("property() got multiple values for argument '{keyword}'"),
                        );
                    }
                    slots[index] = Some(pair[1]);
                }
            }
            let provided = slots
                .iter()
                .rposition(Option::is_some)
                .map_or(0, |index| index + 1);
            let bound: Vec<i64> = slots
                .into_iter()
                .take(provided)
                .map(|slot| slot.unwrap_or(NONE))
                .collect();
            return call_builtin_traced(*builtin, function, bound.len(), bound.as_ptr());
        }
        // `int(x, base=10)`: `base` is the only keyword CPython accepts.
        if matches!(builtin, Builtin::Int) {
            let pairs = if kwargc == 0 {
                &[][..]
            } else {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: the caller validated the buffer and its length.
                unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
            };
            let mut base: Option<i64> = None;
            for pair in pairs.as_chunks::<2>().0 {
                let Some(keyword) = value::as_str(pair[0]) else {
                    return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                };
                if keyword != "base" {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("int() got an unexpected keyword argument '{keyword}'"),
                    );
                }
                if base.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "int() got multiple values for argument 'base'",
                    );
                }
                base = Some(pair[1]);
            }
            if argc == 0 {
                return exc::raise_with_message(TYPE_ERROR, "int() missing string argument");
            }
            if argc > 2 {
                return builtin_arity_error("int", "at most 2", argc);
            }
            if argc == 2 && base.is_some() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "int() got multiple values for argument 'base'",
                );
            }
            let mut bound = Vec::with_capacity(2);
            // SAFETY: nil with argc > 0 was rejected by the caller.
            bound.push(unsafe { *argv });
            if let Some(base) = base {
                bound.push(base);
            }
            return call_builtin_traced(*builtin, function, bound.len(), bound.as_ptr());
        }
        // `sum(iterable, /, start=0)`: `start` is the only named parameter
        // (CPython 3.14 makes it keyword-or-positional).
        if matches!(builtin, Builtin::Sum) {
            let pairs = if kwargc == 0 {
                &[][..]
            } else {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: the caller validated the buffer and its length.
                unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
            };
            let mut start: Option<i64> = None;
            for pair in pairs.as_chunks::<2>().0 {
                let Some(keyword) = value::as_str(pair[0]) else {
                    return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                };
                if keyword != "start" {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("sum() got an unexpected keyword argument '{keyword}'"),
                    );
                }
                if start.is_some() || argc >= 2 {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "sum() got multiple values for argument 'start'",
                    );
                }
                start = Some(pair[1]);
            }
            if argc == 0 {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "sum() takes at least 1 positional argument (0 given)",
                );
            }
            if argc > 2 {
                return builtin_arity_error("sum", "1 or 2", argc);
            }
            let mut bound = Vec::with_capacity(2);
            // SAFETY: nil with argc > 0 was rejected by the caller.
            bound.push(unsafe { *argv });
            if let Some(start) = start {
                bound.push(start);
            } else if argc == 2 {
                bound.push(unsafe { *argv.add(1) });
            }
            return call_builtin_traced(Builtin::Sum, function, bound.len(), bound.as_ptr());
        }
        // `round(number, ndigits=None)`: both parameters may be passed by
        // name (the keyword-only form is used by `decimal` and test suites).
        if matches!(builtin, Builtin::Round) {
            let pairs = if kwargc == 0 {
                &[][..]
            } else {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: the caller validated the buffer and its length.
                unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
            };
            let mut slots: [Option<i64>; 2] = [None; 2];
            if argc > 2 {
                return builtin_arity_error("round", "1 or 2", argc);
            }
            if argc > 0 {
                // SAFETY: a NULL buffer with argc > 0 was rejected at entry.
                let positional = unsafe { std::slice::from_raw_parts(argv, argc) };
                for (index, argument) in positional.iter().enumerate() {
                    slots[index] = Some(*argument);
                }
            }
            for pair in pairs.as_chunks::<2>().0 {
                let Some(keyword) = value::as_str(pair[0]) else {
                    return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                };
                let index = match keyword {
                    "number" => 0usize,
                    "ndigits" => 1,
                    _ => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("round() got an unexpected keyword argument '{keyword}'"),
                        )
                    }
                };
                if slots[index].is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("round() got multiple values for argument '{keyword}'"),
                    );
                }
                slots[index] = Some(pair[1]);
            }
            let Some(number) = slots[0] else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "round() missing required argument 'number' (pos 1)",
                );
            };
            let ndigits = slots[1].unwrap_or(NONE);
            return round_value(number, ndigits);
        }
        // `memoryview(object)`: the single parameter is named `object`, so it
        // may be passed by keyword. Any other name is rejected instead of
        // silently dropped (the compiler forwards unknown builtin keywords to
        // this binder).
        if matches!(builtin, Builtin::MemoryView) {
            if argc > 1 {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("memoryview() takes at most 1 argument ({argc} given)"),
                );
            }
            let pairs = if kwargc == 0 {
                &[][..]
            } else {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: the caller validated the buffer and its length.
                unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
            };
            let mut object: Option<i64> = None;
            for pair in pairs.as_chunks::<2>().0 {
                let Some(keyword) = value::as_str(pair[0]) else {
                    return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                };
                if keyword != "object" {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("memoryview() got an unexpected keyword argument '{keyword}'"),
                    );
                }
                if object.is_some() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "memoryview() got multiple values for argument 'object'",
                    );
                }
                if argc >= 1 {
                    // A positional operand plus the named one is the same
                    // over-supplied call CPython reports as an arity error.
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("memoryview() takes at most 1 argument ({} given)", argc + 1),
                    );
                }
                object = Some(pair[1]);
            }
            let Some(object) = object else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "memoryview() missing required argument 'object' (pos 1)",
                );
            };
            return call_builtin(*builtin, 1, &object);
        }
        // `max`/`min` bind `key=` and the keyword-only `default=` here; the
        // direct lowering path appends the key slot instead.
        if matches!(builtin, Builtin::Max | Builtin::Min) {
            return call_with_c_events(function, || {
                extremum_keywords(*builtin, argc, argv, kwargc, kw_argv)
            });
        }
        if *builtin == Builtin::Sorted {
            return sorted_keywords(argc, argv, kwargc, kw_argv);
        }
        // `str(object='', encoding=..., errors=...)`: every parameter is
        // accepted by name. An omitted object yields `""` even when
        // `encoding`/`errors` are given (matching CPython), but those
        // arguments are still parsed as `str`.
        if matches!(builtin, Builtin::Str) {
            const PARAMS: [&str; 3] = ["object", "encoding", "errors"];
            if argc > PARAMS.len() {
                return builtin_arity_error("str", "at most 3", argc);
            }
            let mut slots: [Option<i64>; 3] = [None; 3];
            if argc > 0 {
                // SAFETY: a NULL buffer with argc > 0 was rejected at entry.
                let positional = unsafe { std::slice::from_raw_parts(argv, argc) };
                for (index, argument) in positional.iter().enumerate() {
                    slots[index] = Some(*argument);
                }
            }
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    let Some(index) = PARAMS.iter().position(|param| *param == keyword) else {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("str() got an unexpected keyword argument '{keyword}'"),
                        );
                    };
                    if slots[index].is_some() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("str() got multiple values for argument '{keyword}'"),
                        );
                    }
                    slots[index] = Some(pair[1]);
                }
            }
            let Some(object) = slots[0] else {
                for (index, name) in [(1usize, "encoding"), (2, "errors")] {
                    let Some(argument) = slots[index] else {
                        continue;
                    };
                    if value::as_str(argument).is_none() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "str() argument '{name}' must be str, not {}",
                                value::type_name(argument)
                            ),
                        );
                    }
                }
                return value::str_alloc(String::new());
            };
            if slots[1].is_none() && slots[2].is_none() {
                return call_builtin_traced(Builtin::Str, function, 1, &object);
            }
            if slots[1].is_none() {
                // `errors=` without `encoding=` decodes as UTF-8.
                slots[1] = Some(value::str_alloc("utf-8".to_string()));
            }
            let bound: Vec<i64> = slots.into_iter().flatten().collect();
            let roots = crate::heap::root_values(&bound);
            let result = call_builtin_traced(Builtin::Str, function, bound.len(), bound.as_ptr());
            crate::heap::release_roots(roots);
            return result;
        }
        // `bytes(source=b'', encoding=..., errors=...)` and the bytearray
        // spelling accept all three parameters by name. The slot vector keeps
        // `source` first, so the positional constructor validates an omitted
        // source exactly like the direct call (`bytes(encoding='utf-8')`
        // reports "encoding without a string argument").
        if matches!(builtin, Builtin::Bytes | Builtin::ByteArray) {
            const PARAMS: [&str; 3] = ["source", "encoding", "errors"];
            if argc > PARAMS.len() {
                return builtin_arity_error(builtin.name(), "at most 3", argc);
            }
            let mut slots: [Option<i64>; 3] = [None; 3];
            if argc > 0 {
                // SAFETY: a NULL buffer with argc > 0 was rejected at entry.
                let positional = unsafe { std::slice::from_raw_parts(argv, argc) };
                for (index, argument) in positional.iter().enumerate() {
                    slots[index] = Some(*argument);
                }
            }
            if kwargc > 0 {
                if kw_argv.is_null() {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        "keyword arguments were passed without an argument buffer",
                    );
                }
                // SAFETY: `kw_argv` holds `2 * kwargc` readable values.
                let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(keyword) = value::as_str(pair[0]) else {
                        return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
                    };
                    let Some(index) = PARAMS.iter().position(|param| *param == keyword) else {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "{}() got an unexpected keyword argument '{keyword}'",
                                builtin.name()
                            ),
                        );
                    };
                    if slots[index].is_some() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "{}() got multiple values for argument '{keyword}'",
                                builtin.name()
                            ),
                        );
                    }
                    slots[index] = Some(pair[1]);
                }
            }
            let mut bound: Vec<i64> = Vec::new();
            if slots.iter().any(Option::is_some) {
                bound.push(slots[0].unwrap_or(NONE));
                if slots[1].is_some() || slots[2].is_some() {
                    bound.push(slots[1].unwrap_or(NONE));
                    if let Some(errors) = slots[2] {
                        bound.push(errors);
                    }
                }
            }
            let roots = crate::heap::root_values(&bound);
            let result = call_builtin_traced(*builtin, function, bound.len(), bound.as_ptr());
            crate::heap::release_roots(roots);
            return result;
        }
    }
    let attached = value::function_signature(function);
    let assigned_kwdefaults = value::function_kwdefaults_slot(function);
    let entry = value::function_full_entry(function);
    // The display name is only observable in binding errors; build it lazily
    // so a successful bind does not allocate.
    let display = || call_binder_name(function);
    // Full signature metadata carries the declared parameter kinds. A value
    // without it — a closure created before metadata attachment, or a
    // registry-reconstructed/unpickled function — may still carry its
    // user-visible positional names; synthesize positional metadata from them
    // so keyword binding keeps working. Only a callable with neither form of
    // metadata rejects keywords outright.
    let owned: Vec<value::ParamMeta>;
    let signature = if attached.is_empty() {
        let names = value::function_params(function);
        if names.is_empty() {
            // A serialized function keeps no attached names; recover the
            // declaration from a live prototype with the same wrapper entry.
            // A native module function has no attached metadata either, so it
            // falls back to the parameter names its module spec declares
            // (`datetime.fromtimestamp(t, tz=...)` is a native method called
            // through the class attribute).
            let Some(recovered) =
                recover_function_signature(function).or_else(|| native_spec_signature(function))
            else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{}() does not accept keyword arguments", display()),
                );
            };
            owned = recovered;
        } else {
            owned = names
                .iter()
                .enumerate()
                .map(|(index, param)| value::ParamMeta {
                    name: param.clone(),
                    // The declared positional-only prefix, when the value
                    // exposes one, never accepts a keyword; the remaining
                    // names are positional-or-keyword parameters.
                    kind: if index < value::function_posonly_count(function) {
                        ParamKind::PosOnly
                    } else {
                        ParamKind::Positional
                    },
                    default: None,
                })
                .collect();
        }
        owned.as_slice()
    } else {
        attached
    };
    // SAFETY: argc > 0 implies a readable caller buffer (checked at entry).
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let pairs = if kwargc == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
    };
    // Keyword names borrow the tagged string payloads (immortal heap
    // objects); clone only when an error message or **kwargs dict needs an
    // owned name. Small keyword lists stay on the stack.
    const STACK_KEYWORDS: usize = 8;
    let mut stack_keywords = [("", NONE); STACK_KEYWORDS];
    let mut heap_keywords: Vec<(&'static str, i64)> = Vec::new();
    let mut keyword_count = 0usize;
    for pair in pairs.as_chunks::<2>().0 {
        let Some(keyword) = value::as_str(pair[0]) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "keyword argument name must be str, not '{}'",
                    value::type_name(pair[0])
                ),
            );
        };
        if keyword_count < STACK_KEYWORDS {
            stack_keywords[keyword_count] = (keyword, pair[1]);
        } else {
            if heap_keywords.is_empty() {
                heap_keywords.extend_from_slice(&stack_keywords);
            }
            heap_keywords.push((keyword, pair[1]));
        }
        keyword_count += 1;
    }
    let keywords: &[(&'static str, i64)] = if keyword_count <= STACK_KEYWORDS {
        &stack_keywords[..keyword_count]
    } else {
        &heap_keywords
    };

    const STACK_SLOTS: usize = 16;
    let mut stack_slots = [None; STACK_SLOTS];
    let mut heap_slots: Vec<Option<i64>> = Vec::new();
    let slots: &mut [Option<i64>] = if signature.len() <= STACK_SLOTS {
        &mut stack_slots[..signature.len()]
    } else {
        heap_slots.resize(signature.len(), None);
        heap_slots.as_mut_slice()
    };
    let mut next_positional = 0usize;
    let mut vararg_items: Vec<i64> = Vec::new();
    for (index, param) in signature.iter().enumerate() {
        match param.kind {
            // Positional-only parameters fill from the positional stream
            // exactly like ordinary positional parameters.
            ParamKind::Positional | ParamKind::PosOnly => {
                if next_positional < args.len() {
                    slots[index] = Some(args[next_positional]);
                    next_positional += 1;
                }
            }
            ParamKind::VarArg => {
                vararg_items.extend_from_slice(&args[next_positional..]);
                next_positional = args.len();
            }
            ParamKind::KwOnly | ParamKind::KwArg => {}
        }
    }
    // CPython processes keyword arguments before the positional arity and
    // missing-argument checks (`initialize_locals` in Python/ceval.c).
    let has_kwargs = func.flags & value::FUNCTION_FLAG_HAS_KWARG != 0;
    let mut extra_keywords: Vec<(&'static str, i64)> = Vec::new();
    let mut positional_only_keywords: Vec<&'static str> = Vec::new();
    let mut unexpected: Option<&'static str> = None;
    for &(keyword, argument) in keywords {
        let mut matched = false;
        for (index, param) in signature.iter().enumerate() {
            if param.name != keyword {
                continue;
            }
            match param.kind {
                // A keyword that names a positional-only parameter never binds
                // it: CPython collects every such keyword and reports them
                // together, in signature order. With `**kwargs` the name goes
                // into the dict instead, exactly like any other unmatched
                // keyword.
                ParamKind::PosOnly => {
                    if !has_kwargs {
                        positional_only_keywords.push(keyword);
                    }
                    matched = !has_kwargs;
                    break;
                }
                ParamKind::Positional | ParamKind::KwOnly => {
                    if slots[index].is_some() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "{}() got multiple values for argument '{keyword}'",
                                display()
                            ),
                        );
                    }
                    slots[index] = Some(argument);
                    matched = true;
                    break;
                }
                ParamKind::VarArg | ParamKind::KwArg => {}
            }
        }
        if matched {
            continue;
        }
        if has_kwargs {
            extra_keywords.push((keyword, argument));
            continue;
        }
        if unexpected.is_none() {
            unexpected = Some(keyword);
        }
    }
    // A positional-only name passed by keyword wins over an unrelated
    // unexpected keyword, whatever the call-site order.
    if !positional_only_keywords.is_empty() {
        let conflicts: Vec<&str> = signature
            .iter()
            .filter(|param| param.kind == ParamKind::PosOnly)
            .filter(|param| positional_only_keywords.contains(&param.name.as_str()))
            .map(|param| param.name.as_str())
            .collect();
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{}() got some positional-only arguments passed as keyword arguments: '{}'",
                display(),
                conflicts.join(", ")
            ),
        );
    }
    if let Some(keyword) = unexpected {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{}() got an unexpected keyword argument '{keyword}'",
                display()
            ),
        );
    }

    let positional_count = signature
        .iter()
        .filter(|param| param.kind.is_positional())
        .count();
    let has_varargs = func.flags & value::FUNCTION_FLAG_HAS_VARARG != 0;
    if !has_varargs && args.len() > positional_count {
        let kwonly_given = signature
            .iter()
            .enumerate()
            .filter(|(index, param)| param.kind == ParamKind::KwOnly && slots[*index].is_some())
            .count();
        // Native `__new__` slots (`tuple.__new__`, ...) are C-level
        // constructors: CPython reports them with the type-qualified name and
        // the `at most N positional argument(s)` wording, unlike a Python
        // function (which names only the function and uses `takes N ...`).
        let native_slot = value::as_function(function).is_some_and(|func| {
            matches!(&func.body, FunctionBody::Wrapper { entry: 0, .. })
                && value::function_full_entry(function) != 0
        });
        if native_slot {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{}() takes at most {positional_count} positional argument(s) ({} given)",
                    value::function_name(function),
                    args.len()
                ),
            );
        }
        let defaults = signature
            .iter()
            .filter(|param| param.kind.is_positional() && param.default.is_some())
            .count();
        return exc::raise_with_message(
            TYPE_ERROR,
            &too_many_positional_message(
                &display(),
                positional_count,
                defaults,
                args.len(),
                kwonly_given,
            ),
        );
    }

    let missing_positional: Vec<&str> = signature
        .iter()
        .enumerate()
        .filter(|(_, param)| param.kind.is_positional() && param.default.is_none())
        .filter(|(index, _)| slots[*index].is_none())
        .map(|(_, param)| param.name.as_str())
        .collect();
    if !missing_positional.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &missing_arguments_message(&display(), "positional", &missing_positional),
        );
    }
    let missing_keyword_only: Vec<&str> = signature
        .iter()
        .enumerate()
        .filter(|(_, param)| {
            param.kind == ParamKind::KwOnly
                && value::default_for_param(assigned_kwdefaults, param).is_none()
        })
        .filter(|(index, _)| slots[*index].is_none())
        .map(|(_, param)| param.name.as_str())
        .collect();
    if !missing_keyword_only.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &missing_arguments_message(&display(), "keyword-only", &missing_keyword_only),
        );
    }

    // Every value bound into `slots` (and the native keyword keyword/value
    // vectors above) lives only in Rust memory while the varargs tuple, the
    // kwargs dict and any defaults allocate. Root them until the callee has
    // copied its arguments into its own precise frame.
    let bind_mark = crate::heap::root_values(&[]);
    for slot in slots.iter() {
        if let Some(argument) = *slot {
            crate::heap::push_scoped_root(argument);
        }
    }
    for &argument in &vararg_items {
        crate::heap::push_scoped_root(argument);
    }
    for &(_, argument) in &extra_keywords {
        crate::heap::push_scoped_root(argument);
    }
    let bound = (|| -> i64 {
        if let Some(index) = signature
            .iter()
            .position(|param| param.kind == ParamKind::VarArg)
        {
            // Python's `*args` is a tuple. Native full-entry methods with a
            // `(self, *args, **kwargs)` signature historically read the slot as a
            // list, so keep that representation for `FunctionBody::Native`; it
            // never escapes to Python code as `args`.
            let native = value::as_function(function)
                .is_some_and(|func| matches!(&func.body, FunctionBody::Native { .. }));
            let vararg_value = if native {
                value::list_new(vararg_items)
            } else {
                value::tuple_new(vararg_items)
            };
            crate::heap::push_scoped_root(vararg_value);
            slots[index] = Some(vararg_value);
        }
        if let Some(index) = signature
            .iter()
            .position(|param| param.kind == ParamKind::KwArg)
        {
            let mut pairs = Vec::with_capacity(extra_keywords.len());
            for &(keyword, item) in &extra_keywords {
                let name_value = value::str_alloc(keyword.to_string());
                crate::heap::push_scoped_root(name_value);
                pairs.push((name_value, item));
            }
            let kwargs_value = value::dict_new(pairs);
            crate::heap::push_scoped_root(kwargs_value);
            slots[index] = Some(kwargs_value);
        }
        for (index, param) in signature.iter().enumerate() {
            if slots[index].is_some() {
                continue;
            }
            match value::default_for_param(assigned_kwdefaults, param) {
                Some(default) => {
                    crate::heap::push_scoped_root(default);
                    slots[index] = Some(default);
                }
                None => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("{}() missing required argument '{}'", display(), param.name),
                    );
                }
            }
        }
        // Small signatures keep the bound vector on the stack; only the
        // generator fiber constructors need an owned Vec copy.
        let mut stack_full = [NONE; STACK_SLOTS];
        let mut heap_full: Vec<i64> = Vec::new();
        let full: &[i64] = if slots.len() <= STACK_SLOTS {
            for (index, slot) in slots.iter().enumerate() {
                stack_full[index] = slot.unwrap_or(NONE);
            }
            &stack_full[..slots.len()]
        } else {
            heap_full.resize(slots.len(), NONE);
            for (index, slot) in slots.iter().enumerate() {
                heap_full[index] = slot.unwrap_or(NONE);
            }
            heap_full.as_slice()
        };
        if let FunctionBody::Host { token, captures } = &func.body {
            // The shared binder produced one value per user-visible parameter;
            // the interpreter copies captures and these slots into its frame.
            return crate::host::call_slots(*token, captures, full, func.flags, &func.name);
        }
        if func.flags & (value::FUNCTION_FLAG_ASYNC | value::FUNCTION_FLAG_GENERATOR) != 0 {
            // Generator/coroutine calls must create a suspended fiber instead of
            // running the concrete entry. A plain positional signature goes
            // through the regular wrapper with the fully bound slot vector; a
            // keyword-bearing signature cannot, because the generated prologue
            // re-binds user positional arguments and rejects the keyword slots
            // (`function takes at most N positional arguments`). Such calls resume
            // through the uniform full-entry trampoline with the complete vector.
            if !signature.iter().all(|param| param.kind.is_positional()) && entry != 0 {
                // Every value in `full` is already rooted by `bind_mark` (or a
                // per-value scoped root pushed above); only the fiber's owned
                // copy needs a fresh allocation.
                if crate::fiber::hand_over_inline_call(entry, full) {
                    return NONE;
                }
                let full_vec = full.to_vec();
                let created = if func.flags & value::FUNCTION_FLAG_ASYNC != 0 {
                    if func.flags & value::FUNCTION_FLAG_GENERATOR != 0 {
                        value::fiber_async_generator_new(entry, func.name.clone(), full_vec)
                    } else {
                        value::fiber_coroutine_new(entry, func.name.clone(), full_vec)
                    }
                } else {
                    value::fiber_generator_new(entry, func.name.clone(), full_vec)
                };
                return match created {
                    Some(fiber) => {
                        if func.flags & value::FUNCTION_FLAG_GENERATOR != 0
                            && func.flags & value::FUNCTION_FLAG_ASYNC == 0
                            && crate::fiber::function_is_coroutine_marked(function)
                        {
                            // Copy `@types.coroutine`'s marker onto the fiber:
                            // `await` accepts only generator-based coroutines.
                            crate::fiber::mark_iterable_coroutine(fiber);
                        }
                        attach_generator_code(function, fiber);
                        fiber
                    }
                    None => exc::raise_with_message(
                        RUNTIME_ERROR,
                        "cannot allocate a generator/coroutine stack",
                    ),
                };
            }
            return call(function, full.len(), full.as_ptr());
        }
        if entry == 0 {
            // A registry-reconstructed function has no full-argv trampoline; the
            // bound positional vector goes through its regular wrapper.
            return call(function, full.len(), full.as_ptr());
        }
        // Generated wrappers root their argument slots before any allocation;
        // native entries and runtime-compiled trampolines may allocate before
        // rooting, so they keep the caller-owned scope range (when the scoped
        // roots above were inactive).
        if matches!(&func.body, FunctionBody::Wrapper { entry: wrapper, .. } if *wrapper != 0) {
            call_generated_full_entry(entry, full)
        } else {
            call_full_entry(entry, full)
        }
    })();
    crate::heap::release_roots(bind_mark);
    bound
}

/// Invokes a generated full-argv trampoline whose callee (or caller) already
/// roots every argument value before any Hydro allocation.
///
/// Generated full wrappers (`define_full_wrapper` in hydro-codegen) register
/// their precise shadow frame first, then immediately load and store every
/// `argv` slot into it before calling the concrete body; no Hydro allocation
/// occurs between entry and those roots. Dropping the per-call `scope_push`
/// here removes two thread-local root-vector operations from every bound call.
/// The caller must guarantee the arguments are either rooted by the callee's
/// frame prologue or already rooted by the caller's precise frame/scoped roots.
#[inline]
pub(crate) fn call_generated_full_entry(entry: usize, args: &[i64]) -> i64 {
    // Full-entry trampolines are generated Python bodies reached through the
    // bound-method binder; charge the recursion budget here too, otherwise a
    // constructor/method chain (`def __init__(self): self.c = C()`) overflows
    // the native stack instead of raising RecursionError.
    let Some(_recursion) = crate::fiber::enter_python_call() else {
        return crate::fiber::recursion_error();
    };
    // SAFETY: `entry` is the generated trampoline for this exact argument count.
    let trampoline: extern "C" fn(*const i64) -> i64 =
        unsafe { std::mem::transmute::<usize, extern "C" fn(*const i64) -> i64>(entry) };
    if args.is_empty() {
        let empty = [NONE];
        return trampoline(empty.as_ptr());
    }
    trampoline(args.as_ptr())
}

/// Calls an arbitrary full-argv trampoline while keeping every argument value
/// visible to the collector. Some full entries are native Rust functions or
/// runtime-compiled trampolines that allocate before rooting their argument
/// slots, so the caller-owned range must stay registered for the call.
pub(crate) fn call_full_entry(entry: usize, args: &[i64]) -> i64 {
    // Full-entry trampolines are generated Python bodies reached through the
    // bound-method binder; charge the recursion budget here too, otherwise a
    // constructor/method chain (`def __init__(self): self.c = C()`) overflows
    // the native stack instead of raising RecursionError.
    let Some(_recursion) = crate::fiber::enter_python_call() else {
        return crate::fiber::recursion_error();
    };
    // SAFETY: `entry` is the generated trampoline for this exact argument count.
    let trampoline: extern "C" fn(*const i64) -> i64 =
        unsafe { std::mem::transmute::<usize, extern "C" fn(*const i64) -> i64>(entry) };
    if args.is_empty() {
        // Preserve the old non-null, initialised argument buffer for a
        // zero-argument call without copying the non-empty case.
        let empty = [NONE];
        return trampoline(empty.as_ptr());
    }
    let scope = crate::gc::roots::scope_push(args.as_ptr(), args.len());
    let result = trampoline(args.as_ptr());
    crate::gc::roots::scope_pop(scope);
    result
}

/// Resolves a name bound by an import that was deferred at compile time.
///
/// The loader links every module that is part of the program, so a deferred
/// import is served from the runtime module registry (`sys.modules`). A name
/// that is not registered but names a source module on `sys.path` is handed to
/// the import machinery, which materialises and executes it:
///
/// - a module alias returns the module value;
/// - `from pkg import sub` returns the registered submodule when it was
///   preloaded, otherwise an attribute of `pkg` (a function, class or
///   constant), and finally the module registry again for dotted attribute
///   chains (`from pkg import sub.value`);
/// - a compiled extension named by `path` materialises its module value, and
///   `from ext import member` reads the extension attribute lazily;
/// - a module that neither the registry nor the search roots provide raises
///   `ModuleNotFoundError` carrying the exact name, while a member an existing
///   module does not provide raises
///   `ImportError` (`cannot import name '<member>' from '<module>'`), so
///   `except ImportError` handlers run with CPython's error taxonomy. A
///   parent that never published `__name__` is still initializing, so the
///   missing name is reported as the dotted submodule it names (NumPy probes
///   `numpy._core` this way).
///
/// The returned `None` is only the pending-exception placeholder for
/// generated code.
pub(crate) fn deferred_import(module: &str, member: Option<&str>, path: Option<&str>) -> i64 {
    if let Some(path) = path {
        // A compiled extension: the module value is materialised lazily (and
        // cached under its import name), so an attribute read loads the shared
        // object through the extension ABI exactly like `ext.member`.
        return match member {
            Some(member) => modules::extension::import_member(module, path, member),
            None => {
                if crate::native::is_hna_path(path) {
                    crate::native::extension_module_value(module, path)
                } else {
                    modules::extension_module_value(module, path)
                }
            }
        };
    }
    // CPython refuses to import over an explicit `None` entry: a module removed
    // through `sys.modules[name] = None` (as `import_fresh_module` does to force
    // a fresh load) makes `import` *and* `from ... import` raise `ImportError`
    // rather than bind `None`.
    if modules::registry_lookup(module) == Some(NONE) {
        return modules::importlib_util::raise_module_not_found(
            &format!("import of {module} halted; None in sys.modules"),
            module,
        );
    }
    if member == Some("*") {
        // Runtime `from <module> import *` for an ImportError-guarded optional
        // import: materialize the module (honouring a blocked `sys.modules`
        // entry) and copy its public bindings into the calling module, or
        // raise so the handler runs.
        let module_value = if let Some(value) = modules::registry_lookup(module) {
            value
        } else {
            let name_value = value::str_alloc(module.to_string());
            let roots = crate::heap::root_values(&[name_value]);
            let imported = modules::importlib::call("import_module", &[name_value]);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return NONE;
            }
            modules::registry_lookup(module).unwrap_or(imported)
        };
        let dict = methods::getattr(module_value, b"__dict__".as_ptr(), b"__dict__".len());
        if exc::pending() {
            return NONE;
        }
        let Some(pairs) = value::as_dict(dict) else {
            return NONE;
        };
        let exports: Vec<(String, i64)> = pairs
            .iter()
            .filter_map(|(key, item)| {
                let name = value::as_str(*key)?;
                (!name.starts_with('_')).then(|| (name.to_string(), *item))
            })
            .collect();
        let Some(caller) = exc::frame_module_at(0) else {
            return NONE;
        };
        for (name, item) in exports {
            globals::set(&caller, &name, item);
            globals::set_in_view(&caller, &name, item);
        }
        return NONE;
    }
    let Some(member) = member else {
        if let Some(value) = modules::registry_lookup(module) {
            return value;
        }
        // A module that is not part of the linked program may still be a
        // source file on `sys.path` (the Tools/cases_generator helpers are
        // imported this way). Let the import machinery find, materialise and
        // execute it; a name nobody can satisfy still raises
        // `ModuleNotFoundError` with the exact requested name.
        let name_value = value::str_alloc(module.to_string());
        let roots = crate::heap::root_values(&[name_value]);
        let imported = modules::importlib::call("import_module", &[name_value]);
        crate::heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
        return modules::registry_lookup(module).unwrap_or(imported);
    };
    // `from <module> import <member>`: a base module the program did not link
    // may still be a source file on `sys.path` (the Tools helpers imported
    // below `test_tools.imports_under_tool`). Import it first so its members
    // are real bindings; a name the machinery cannot find reports the usual
    // `ModuleNotFoundError`.
    if modules::registry_lookup(module).is_none() && stdlib::module(module).is_none() {
        let name_value = value::str_alloc(module.to_string());
        let roots = crate::heap::root_values(&[name_value]);
        let _ = modules::importlib::call("import_module", &[name_value]);
        crate::heap::release_roots(roots);
        if exc::pending() {
            return NONE;
        }
    }
    // Walk the member chain one component at a time: each leading component
    // that names a registered module becomes the new receiver, so
    // `from pkg import sub` and `from pkg import sub.value` share one path.
    let mut current = module.to_string();
    let mut remaining = member;
    loop {
        let (head, tail) = match remaining.split_once('.') {
            Some((head, tail)) => (head, Some(tail)),
            None => (remaining, None),
        };
        let full = format!("{current}.{head}");
        if let Some(value) = modules::registry_lookup(&full) {
            match tail {
                Some(tail) => {
                    current = full;
                    remaining = tail;
                    continue;
                }
                None => return value,
            }
        }
        if let Some(value) = globals::try_get(&current, head) {
            return match tail {
                Some(tail) => attribute_chain(value, tail),
                None => value,
            };
        }
        // The base module exists: a name it does not provide is a failed
        // `from ... import`, not a missing module. Native modules resolve
        // their members on demand from the central spec, exactly like
        // `getattr(module, name)`.
        if modules::registry_lookup(&current).is_some() || stdlib::module(&current).is_some() {
            let value = modules::module_get_by_name(&current, head);
            if exc::pending() {
                // `module_get_by_name` reports the missing attribute as
                // `AttributeError`; a failed from-import is an `ImportError`.
                if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
                    exc::clear();
                    // A runtime-created module object (six's `_MovedItems`)
                    // keeps its members on the value itself, not in the
                    // compiled-globals store `module_get_by_name` reads. Fall
                    // back to a real attribute read, which runs the object's
                    // descriptors exactly like `pkg.member`.
                    if let Some(module_value) = modules::registry_lookup(&current) {
                        let resolved = methods::getattr(module_value, head.as_ptr(), head.len());
                        if !exc::pending() {
                            return match tail {
                                Some(tail) => attribute_chain(resolved, tail),
                                None => resolved,
                            };
                        }
                        if exc::pending_tag() != i64::from(ATTRIBUTE_ERROR) {
                            return NONE;
                        }
                        exc::clear();
                    }
                    // A module that never published `__name__` is not fully
                    // initialized: the name was really a submodule import
                    // (NumPy probes `numpy._core` before its package is
                    // loaded), so report the dotted module that is missing.
                    if !is_initialized_module(&current) {
                        return module_not_found(&full);
                    }
                    return cannot_import_name(head, &current);
                }
                return NONE;
            }
            return match tail {
                Some(tail) => attribute_chain(value, tail),
                None => value,
            };
        }
        return module_not_found(&current);
    }
}

/// Whether `module` is an initialized module.
///
/// A native module has a central spec. A compiled unit publishes its
/// `__name__` into the runtime global table when it initializes, so a module
/// that only has incidental globals is still initializing (or never loaded)
/// and its namespace is not authoritative for import resolution.
fn is_initialized_module(module: &str) -> bool {
    stdlib::module(module).is_some() || globals::try_get(module, "__name__").is_some()
}

/// Raises `ImportError: cannot import name '<member>' from '<module>'`.
///
/// This is the error CPython reports for `from <module> import <member>` when
/// the module exists but does not provide the name, so a `try`/`except
/// ImportError` fallback runs. The `name` keyword stores the module name, like
/// the interpreter's own from-import failure.
pub(crate) fn cannot_import_name(member: &str, module: &str) -> i64 {
    let message = format!("cannot import name '{member}' from '{module}'");
    let missing = value::str_alloc(module.to_string());
    let roots = crate::heap::root_values(&[missing]);
    let exception = exc::exception_value_with_keywords(
        IMPORT_ERROR,
        &message,
        vec![message.clone()],
        vec![("name".to_string(), missing)],
    );
    crate::heap::release_roots(roots);
    exc::raise_value(exception)
}

/// Follows a dotted attribute path from `value`, propagating the pending
/// `AttributeError` of a missing member.
fn attribute_chain(value: i64, path: &str) -> i64 {
    let mut value = value;
    for name in path.split('.') {
        value = methods::getattr(value, name.as_ptr(), name.len());
        if exc::pending() {
            return NONE;
        }
    }
    value
}

/// Raises `ModuleNotFoundError` naming `name` exactly, like CPython's importer.
///
/// The `name` keyword is stored on the exception object so runtime consumers
/// can inspect the missing module; the message keeps the standard
/// `No module named '<name>'` spelling.
pub(crate) fn module_not_found(name: &str) -> i64 {
    let message = format!("No module named '{name}'");
    let missing = value::str_alloc(name.to_string());
    let roots = crate::heap::root_values(&[missing]);
    let exception = exc::exception_value_with_keywords(
        exc::MODULE_NOT_FOUND_ERROR,
        &message,
        vec![message.clone()],
        vec![("name".to_string(), missing)],
    );
    crate::heap::release_roots(roots);
    exc::raise_value(exception)
}

/// Applies an `operator.attrgetter` value to its single argument.
///
/// One stored name yields the attribute value; several yield a tuple in
/// declaration order. A missing attribute leaves the `AttributeError` raised by
/// [`methods::getattr`] pending.
fn attribute_getter_call(names: &[String], argc: usize, argv: *const i64) -> i64 {
    if argc != 1 || argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("attrgetter() takes exactly one argument ({argc} given)"),
        );
    }
    // SAFETY: exactly one argument was checked above.
    let object = unsafe { *argv };
    // A dot in a stored name is a nested attribute path
    // (`attrgetter("__class__.__name__")`), exactly like CPython.
    let resolve = |object: i64, name: &str| -> i64 {
        let mut current = object;
        for part in name.split('.') {
            current = methods::getattr(current, part.as_ptr(), part.len());
            if exc::pending() {
                return NONE;
            }
        }
        current
    };
    if names.len() == 1 {
        return resolve(object, &names[0]);
    }
    // Root the results in a list while later attribute reads allocate, then
    // copy the snapshot into the tuple CPython returns.
    let collected = value::list_new(Vec::new());
    for name in names {
        let item = resolve(object, name);
        if exc::pending() {
            return NONE;
        }
        push_item(collected, item);
    }
    let items = value::as_list(collected)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    value::tuple_new(items)
}

/// Applies an `operator.itemgetter` value to its single argument.
///
/// One stored key yields the subscripted value; several yield a tuple. Keys are
/// traced by the function body, so they stay alive across the call.
fn item_getter_call(keys: &[i64], argc: usize, argv: *const i64) -> i64 {
    if argc != 1 || argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("itemgetter() takes exactly one argument ({argc} given)"),
        );
    }
    // SAFETY: exactly one argument was checked above.
    let object = unsafe { *argv };
    if keys.len() == 1 {
        return container::subscript(object, keys[0]);
    }
    let collected = value::list_new(Vec::new());
    for &key in keys {
        let item = container::subscript(object, key);
        if exc::pending() {
            return NONE;
        }
        push_item(collected, item);
    }
    let items = value::as_list(collected)
        .map(|items| items.to_vec())
        .unwrap_or_default();
    value::tuple_new(items)
}

/// Appends `item` to the list rooted at `list`, recording the GC edge.
fn push_item(list: i64, item: i64) {
    if let Some(mut items) = value::list_items_mut(list) {
        items.push(item);
        crate::heap::write_barrier_edge(list, item);
    }
}

/// Instantiates a class: allocates the instance and runs `__init__` from the
/// class chain with the instance bound as `self`.
///
/// `__init__`'s return value is ignored (Python requires `None`). Without
/// `__init__` any positional argument is a `TypeError`; otherwise a raised
/// exception propagates and no instance is returned.
/// Instantiates a built-in exception class: `ValueError('x')` creates a
/// plain exception object with the tag's class name, message and `args`
/// tuple. `OSError` and its subclasses keep CPython's
/// `(errno, strerror[, filename...])` parsing; every class accepts any number
/// of positional arguments (`Exception(1, 2, 3)` stores all of them).
fn instantiate_exception(tag: u32, argc: usize, argv: *const i64) -> i64 {
    let args: &[i64] = if argc > 0 && !argv.is_null() {
        // SAFETY: ABI contract: `argv` points at `argc` readable tagged values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    } else {
        &[]
    };
    instantiate_exception_kw(tag, args, &[])
}

/// Instantiates a built-in exception class with keyword arguments:
/// `AttributeError(msg, name=None)`, `NameError(msg, name=...)`, and the
/// `SyntaxError` family's source-position keywords.
///
/// The keyword set accepted by each class comes from
/// [`exc::exception_keyword_names`]. An unsupported name raises `TypeError`
/// naming the class and keyword instead of being silently dropped, matching
/// CPython's constructor.
fn instantiate_exception_kw(tag: u32, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if exc::is_os_error_tag(tag) {
        // CPython's `OSError_new`: parse 2..=5 arguments into the member
        // descriptors (and map the errno to a subclass when the constructed
        // class is exactly `OSError`); fewer or more arguments keep the plain
        // `BaseException` payload.
        return exc::os_error_from_call(tag, args, keywords);
    }
    // The general constructor stores every positional argument and validates
    // the class-specific keyword set (`AttributeError(name=...)`,
    // `SyntaxError(filename=...)`, ...), exactly like `BaseException_new`.
    exc::exception_value_from_call(tag, args, keywords)
}

/// Constructs a TypedDict class call. TypedDict classes are annotation-only
/// classes, but CPython's runtime constructor is `dict`: positional mappings
/// are copied and keyword arguments become entries.
fn typed_dict_construct(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "TypedDict() takes at most 1 positional argument ({} given)",
                args.len()
            ),
        );
    }
    let result = if let Some(&mapping) = args.first() {
        if mapping == NONE {
            value::dict_new(Vec::new())
        } else {
            dict_from(mapping)
        }
    } else {
        value::dict_new(Vec::new())
    };
    if exc::pending() {
        return NONE;
    }
    let roots = crate::heap::root_values(&[result]);
    for (name, value) in keywords {
        let key = value::str_alloc(name.clone());
        crate::container::dict_set(result, key, *value);
    }
    crate::heap::release_roots(roots);
    result
}

/// Native constructor that supplies a scalar subclass instance's payload.
fn scalar_constructor(kind: &str) -> Option<Builtin> {
    Some(match kind {
        "bool" => Builtin::Bool,
        "int" => Builtin::Int,
        "float" => Builtin::Float,
        "str" => Builtin::Str,
        "bytes" => Builtin::Bytes,
        _ => return None,
    })
}

/// Allocates `class(args...)` when `class` derives from a native scalar type.
///
/// Returns `None` when `class` is not a scalar subclass. The exact native
/// class (`type(1)(3)`, `type('')(b'x')`) returns the plain scalar value;
/// a user subclass gets an instance carrying the scalar payload in a reserved
/// attribute, which [`crate::value::scalar_payload`] and every scalar view
/// unwrap.
pub(crate) fn scalar_instance_new(class: i64, argc: usize, argv: *const i64) -> Option<i64> {
    let (kind, native) = value::native_scalar_base(class)?;
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        if argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
            return Some(exc::raise_with_message(
                TYPE_ERROR,
                "scalar constructor received arguments without an argument buffer",
            ));
        }
        // SAFETY: ABI contract: `argv` points at `argc` readable values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    // `complex` has no `Builtin` variant (it allocates an instance of the
    // registered `builtins.complex` class); the same `__new__` contract
    // applies, so a subclass instance carries the complex value as payload.
    let payload = if kind == "complex" {
        complex_new(args)
    } else {
        // `float()` accepts no argument (`float.__new__(cls)` is `0.0`), while
        // `Builtin::Float` itself takes exactly one.
        if kind == "float" && argc == 0 {
            value::float_new(0.0)
        } else {
            {
                let builtin = scalar_constructor(kind)?;
                call_builtin(builtin, argc, argv)
            }
        }
    };
    if exc::pending() {
        return Some(NONE);
    }
    if class == native {
        return Some(payload);
    }
    let roots = crate::heap::root_values(std::slice::from_ref(&payload));
    let instance = value::instance_new(class);
    value::instance_set_scalar_payload(instance, payload);
    crate::heap::release_roots(roots);
    Some(instance)
}

/// `int.__new__(cls, ...)` and the native `__scalar_new__` slot.
///
/// `argv[0]` is the class; the remaining arguments are the constructor's.
/// The bound form (`int.__new__`) reaches this through [`crate::methods::call`].
pub(crate) fn scalar_new_from_args(argc: usize, argv: *const i64) -> i64 {
    if argc == 0 || argv.is_null() {
        return exc::raise_with_message(TYPE_ERROR, "scalar __new__() missing the class argument");
    }
    // SAFETY: checked above for NULL; caller contract.
    let args = unsafe { std::slice::from_raw_parts(argv, argc) };
    // `cls` may be the class value or the builtin function value that names
    // the same type (`int.__new__(int, 3)`), exactly like every other type
    // operand in the runtime.
    let Some(class) = new_class_operand(args[0]) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "scalar __new__() argument 1 must be a type, not '{}'",
                value::type_name(args[0])
            ),
        );
    };
    match scalar_instance_new(class, argc - 1, args[1..].as_ptr()) {
        Some(result) => result,
        None => value::instance_new(class),
    }
}

// ---------------------------------------------------------------------------
// Native `__new__` slots of the builtin constructor types
// ---------------------------------------------------------------------------
//
// CPython's builtin types are real type objects, so `tuple.__new__(cls, ...)`
// is the allocation half of `type.__call__`: `cls` is the type to instantiate.
// When it names the builtin itself the plain value is built; when it derives
// from it, the instance carries that value as its contents and stays an
// instance of the subclass (`unittest.mock`'s `_Call(tuple)` depends on it).
//
// The slots are function values with a full signature and a full-argv
// trampoline, so the shared binder in [`call_kw`] fills defaults and keywords
// before the constructor runs. `object.__new__` is the exception: it carries
// no signature so `call_user_new` keeps treating it as the default allocation
// path rather than a user-defined `__new__` hook.

/// Builtin container whose `__new__` slot is being implemented.
#[derive(Clone, Copy)]
enum ContainerNew {
    Tuple,
    List,
    Set,
    Frozenset,
    ByteArray,
}

impl ContainerNew {
    fn name(self) -> &'static str {
        match self {
            ContainerNew::Tuple => "tuple",
            ContainerNew::List => "list",
            ContainerNew::Set => "set",
            ContainerNew::Frozenset => "frozenset",
            ContainerNew::ByteArray => "bytearray",
        }
    }

    fn builtin(self) -> Builtin {
        match self {
            ContainerNew::Tuple => Builtin::Tuple,
            ContainerNew::List => Builtin::List,
            ContainerNew::Set => Builtin::Set,
            ContainerNew::Frozenset => Builtin::Frozenset,
            ContainerNew::ByteArray => Builtin::ByteArray,
        }
    }

    /// The full-argv entry of this kind's native `__new__` slot.
    fn new_entry(self) -> usize {
        match self {
            ContainerNew::Tuple => tuple_new_entry as *const () as usize,
            ContainerNew::List => list_new_entry as *const () as usize,
            ContainerNew::Set => set_new_entry as *const () as usize,
            ContainerNew::Frozenset => frozenset_new_entry as *const () as usize,
            ContainerNew::ByteArray => bytearray_new_entry as *const () as usize,
        }
    }
}

/// Whether `class` is a native container class of `kind`.
///
/// `value::native_class` mints one class per thread and heap generation, but
/// the class cache can be dropped while a program runs (a native module
/// namespace materialisation clears a swallowed exception through
/// `exc::init`). A second class object for the same type then exists, and a
/// subclass created before that point keeps the first one in its MRO. Both
/// are the same Python type: they carry the identical native `__new__` slot
/// and the native builtin marker, which a user class sharing the type's name
/// does not.
fn is_native_container_class(class: i64, kind: ContainerNew) -> bool {
    if value::native_builtin_class_name(class) != Some(kind.name()) {
        return false;
    }
    // `bytearray` carries no `__new__` slot in `builtin_new_function`; its
    // own builtin marker plus the native class's frozen name is its identity.
    if matches!(kind, ContainerNew::ByteArray) {
        return true;
    }
    value::class_own_lookup(class, "__new__").is_some_and(|entry| {
        let function = match entry {
            value::ClassEntry::Method(_, function) => function,
            value::ClassEntry::Attr(item) => item,
        };
        value::function_full_entry(function) == kind.new_entry()
    })
}

/// Resolves the `cls` operand of a builtin `__new__` slot.
///
/// Both spellings of a type are accepted: the class value (`Sub`, `type(x)`)
/// and the builtin function value source code names (`tuple`, `int`), exactly
/// like every other type operand in the runtime.
fn new_class_operand(cls: i64) -> Option<i64> {
    if value::as_class(cls).is_some() {
        Some(cls)
    } else {
        value::builtin_type_class(cls)
    }
}

/// Allocates a subclass instance carrying `payload` as its builtin contents.
fn payload_instance(class: i64, payload: i64) -> i64 {
    let roots = crate::heap::root_values(std::slice::from_ref(&payload));
    let instance = value::instance_new(class);
    value::instance_set_container_payload(instance, payload);
    crate::heap::release_roots(roots);
    instance
}

/// Diagnostic for `X.__new__(cls, ...)` with a `cls` outside `X`'s hierarchy.
fn new_class_error(name: &str, cls: i64) -> i64 {
    match value::class_display_name(cls) {
        Some(cls_name) => exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}.__new__({cls_name}): {cls_name} is not a subtype of {name}"),
        ),
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{name}.__new__() argument 1 must be a type, not '{}'",
                value::type_name(cls)
            ),
        ),
    }
}

/// `tuple.__new__(cls, iterable=())` and the same slot on `list`, `set` and
/// `frozenset`.
fn container_new_value(kind: ContainerNew, cls: i64, iterable: i64) -> i64 {
    let Some(class) = new_class_operand(cls) else {
        return new_class_error(kind.name(), cls);
    };
    // The class operand may be the current cache entry, an equal native class
    // minted before the class cache was dropped, or a class deriving from
    // either. Duplicates denote one Python type (see
    // [`is_native_container_class`]); only a class outside the hierarchy is
    // rejected.
    let exact_native = is_native_container_class(class, kind);
    if !exact_native
        && !value::class_mro(class)
            .iter()
            .any(|&ancestor| is_native_container_class(ancestor, kind))
    {
        return new_class_error(kind.name(), cls);
    }
    let arguments = [iterable];
    let payload = call_builtin(kind.builtin(), 1, arguments.as_ptr());
    if exc::pending() {
        return NONE;
    }
    if exact_native {
        return payload;
    }
    // A frozenset subclass owns the same plain set storage as its base; the
    // subclass class itself supplies the frozen identity, so the nested
    // frozenset value is unwrapped rather than stored as the payload.
    let payload = if matches!(kind, ContainerNew::Frozenset) {
        value::frozen_set_storage(payload).unwrap_or(payload)
    } else {
        payload
    };
    payload_instance(class, payload)
}

extern "C" fn tuple_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the slot's signature declares exactly `(cls, iterable)`; the
    // binder in `call_kw` supplies both slots.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    container_new_value(ContainerNew::Tuple, args[0], args[1])
}

extern "C" fn list_new_entry(argv: *const i64) -> i64 {
    // SAFETY: see `tuple_new_entry`.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    container_new_value(ContainerNew::List, args[0], args[1])
}

extern "C" fn set_new_entry(argv: *const i64) -> i64 {
    // SAFETY: see `tuple_new_entry`.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    container_new_value(ContainerNew::Set, args[0], args[1])
}

extern "C" fn frozenset_new_entry(argv: *const i64) -> i64 {
    // SAFETY: see `tuple_new_entry`.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    container_new_value(ContainerNew::Frozenset, args[0], args[1])
}

extern "C" fn bytearray_new_entry(argv: *const i64) -> i64 {
    // SAFETY: see `tuple_new_entry`.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    container_new_value(ContainerNew::ByteArray, args[0], args[1])
}

/// `bytearray.__new__(cls, source=b'')` reached through the unbound slot.
pub(crate) fn bytearray_new_from_args(argc: usize, argv: *const i64) -> i64 {
    if argc == 0 || argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "bytearray.__new__() missing the class argument",
        );
    }
    // SAFETY: argc > 0 and the caller guarantees a readable buffer.
    let args = unsafe { std::slice::from_raw_parts(argv, argc) };
    let source = args
        .get(1)
        .copied()
        .unwrap_or_else(|| value::bytes_new(Vec::new()));
    container_new_value(ContainerNew::ByteArray, args[0], source)
}

/// `dict.__new__(cls, *args, **kwargs)`: the plain mapping, or a native `dict`
/// subclass instance seeded into the mapping storage it owns.
extern "C" fn dict_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the slot's signature is `(cls, *args, **kwargs)`, so the binder
    // supplies exactly three slots (the bound varargs and the keyword dict).
    let args = unsafe { std::slice::from_raw_parts(argv, 3) };
    let cls = args[0];
    let Some(class) = new_class_operand(cls) else {
        return new_class_error("dict", cls);
    };
    let native = value::dict_class();
    if class != native && !value::is_native_dict_subclass(class) {
        return new_class_error("dict", cls);
    }
    // The generated `__new__` slot is a wrapper, so the shared binder hands
    // `*args` over as a tuple; a native method body receives a list. Accept
    // either representation.
    let positionals: Vec<i64> = match star_sequence(args[1]) {
        Ok(items) => items,
        Err(err) => return err,
    };
    if positionals.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "dict expected at most 1 argument, got {}",
                positionals.len()
            ),
        );
    }
    let mut keyword_pairs: Vec<(String, i64)> = Vec::new();
    if let Some(pairs) = value::as_dict(args[2]) {
        for (key, item) in pairs {
            if let Some(name) = value::as_str(*key) {
                keyword_pairs.push((name.to_string(), *item));
            }
        }
    }
    let built = dict_build(positionals.first().copied(), &keyword_pairs);
    if exc::pending() {
        return NONE;
    }
    if class == native {
        return built;
    }
    // A native `dict` subclass keeps its mapping in the reserved instance
    // storage `native_dict_data` owns; copy the built mapping into it.
    let roots = crate::heap::root_values(std::slice::from_ref(&built));
    let instance = value::instance_new(class);
    let storage = value::native_dict_data(instance, true);
    crate::heap::release_roots(roots);
    let Some(storage) = storage else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "dict.__new__() could not allocate mapping storage",
        );
    };
    let pairs = value::as_dict(built)
        .map(|pairs| pairs.to_vec())
        .unwrap_or_default();
    let pairs_source: Vec<i64> = pairs.iter().flat_map(|(key, item)| [*key, *item]).collect();
    let roots = crate::heap::root_values(&pairs_source);
    for (key, item) in pairs {
        container::dict_set(storage, key, item);
        if exc::pending() {
            break;
        }
    }
    crate::heap::release_roots(roots);
    instance
}

/// `object.__new__(cls)`: an uninitialized instance of `cls`.
///
/// CPython accepts exactly one argument, the type to instantiate.
extern "C" fn object_new_entry(argv: *const i64) -> i64 {
    // SAFETY: a varargs wrapper always receives the tagged argument count in
    // its first slot.
    let count = value::as_integer(unsafe { *argv }).unwrap_or(0);
    if count != 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            "object.__new__() takes exactly one argument (the type to instantiate)",
        );
    }
    // SAFETY: `count == 1`, so one argument follows the count slot.
    let cls = unsafe { *argv.add(1) };
    let Some(class) = new_class_operand(cls) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "object.__new__() argument must be a type, not '{}'",
                value::type_name(cls)
            ),
        );
    };
    value::instance_new(class)
}

/// `complex.__new__(cls, real=0, imag=0)`.
extern "C" fn complex_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the slot's signature is `(cls, real, imag)`; the binder supplies
    // three slots, with `None` where an argument was omitted.
    let args = unsafe { std::slice::from_raw_parts(argv, 3) };
    let cls = args[0];
    let Some(class) = new_class_operand(cls) else {
        return new_class_error("complex", cls);
    };
    let native = value::native_class("complex");
    if class != native && !value::class_mro(class).contains(&native) {
        return new_class_error("complex", cls);
    }
    // Omitted defaults are `None` slots: `complex()`, `complex(real)` and
    // `complex(real, imag)` are three distinct builtin calls.
    let mut operands = 2;
    while operands > 0 && args[operands] == NONE {
        operands -= 1;
    }
    let slots = [args[1], args[2]];
    let payload = complex_new(&slots[..operands]);
    if exc::pending() {
        return NONE;
    }
    if class == native {
        return payload;
    }
    let roots = crate::heap::root_values(std::slice::from_ref(&payload));
    let instance = value::instance_new(class);
    value::instance_set_scalar_payload(instance, payload);
    crate::heap::release_roots(roots);
    instance
}

/// The `__new__` slot function value of a builtin constructor type.
///
/// `kind` is the builtin's Python name (`tuple`, `list`, `set`, `frozenset`,
/// `dict`, `object`, `complex`). `None` for every other name, so the native
/// classes can install the slot selectively.
pub(crate) fn builtin_new_function(kind: &str) -> Option<i64> {
    if kind == "object" {
        // No signature: `call_user_new` skips native allocators that carry no
        // parameter metadata, which keeps ordinary class construction on its
        // default path.
        return Some(value::function_new_with_flags(
            object_new_entry as *const () as usize,
            1,
            "object.__new__".to_string(),
            value::FUNCTION_FLAG_VARARGS,
        ));
    }
    // `tuple.__new__(cls, iterable=())`: the empty-tuple default is a real
    // value, so an omitted argument is distinguishable from `None`.
    let empty = value::tuple_new(Vec::new());
    let roots = crate::heap::root_values(std::slice::from_ref(&empty));
    let zero = value::encode_int(0).unwrap_or(NONE);
    let positional = |name: &str| value::ParamMeta {
        name: name.to_string(),
        kind: ParamKind::PosOnly,
        default: None,
    };
    let params: Vec<value::ParamMeta> = match kind {
        "tuple" | "list" | "set" | "frozenset" => vec![
            positional("cls"),
            value::ParamMeta {
                name: "iterable".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(empty),
            },
        ],
        "dict" => vec![
            positional("cls"),
            value::ParamMeta {
                name: "args".to_string(),
                kind: ParamKind::VarArg,
                default: None,
            },
            value::ParamMeta {
                name: "kwargs".to_string(),
                kind: ParamKind::KwArg,
                default: None,
            },
        ],
        "complex" => vec![
            positional("cls"),
            value::ParamMeta {
                name: "real".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(zero),
            },
            value::ParamMeta {
                name: "imag".to_string(),
                kind: ParamKind::PosOnly,
                default: Some(zero),
            },
        ],
        _ => {
            crate::heap::release_roots(roots);
            return None;
        }
    };
    let entry = match kind {
        "tuple" => tuple_new_entry as *const () as usize,
        "list" => list_new_entry as *const () as usize,
        "set" => set_new_entry as *const () as usize,
        "frozenset" => frozenset_new_entry as *const () as usize,
        "dict" => dict_new_entry as *const () as usize,
        _ => complex_new_entry as *const () as usize,
    };
    let function = value::function_new_with_flags(0, usize::MAX, format!("{kind}.__new__"), 0);
    value::function_set_signature(function, params);
    value::function_set_full_entry(function, entry);
    crate::heap::release_roots(roots);
    Some(function)
}

/// `types.CodeType.__init__(self, /, *args, **kwargs)`: code objects are
/// immutable, so the slot accepts the field arguments and stores nothing.
///
/// The parameter metadata is what `inspect.signature(partial(CodeType.__init__,
/// None))` in `unittest.mock` reads (`_CODE_SIG`); `partial` binds `self`, so
/// the reported signature is `(*args, **kwargs)`.
pub(crate) fn code_init_function() -> i64 {
    let function = value::function_new_with_flags(0, usize::MAX, "code.__init__".to_string(), 0);
    value::function_set_signature(
        function,
        vec![
            value::ParamMeta {
                name: "self".to_string(),
                kind: ParamKind::PosOnly,
                default: None,
            },
            value::ParamMeta {
                name: "args".to_string(),
                kind: ParamKind::VarArg,
                default: None,
            },
            value::ParamMeta {
                name: "kwargs".to_string(),
                kind: ParamKind::KwArg,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(function, code_init_entry as *const () as usize);
    function
}

extern "C" fn code_init_entry(_argv: *const i64) -> i64 {
    // Code objects are immutable: the field arguments are validated by the
    // signature binder and deliberately not stored anywhere. Returning `None`
    // is CPython's `__init__` return value.
    NONE
}

/// The callable produced by the descriptor protocol for a user-defined
/// `__init__` (`functools.partialmethod`, `singledispatchmethod`).
///
/// `tqdm` decorates `__init__` with `@envwrap(...)`, which stores a
/// `partialmethod`. CPython binds it through `__get__` before calling, so the
/// receiver is supplied by the descriptor and must not be prepended again.
fn user_init_descriptor(class: i64, instance: i64) -> Option<i64> {
    let value::ClassEntry::Attr(item) = value::class_lookup(class, "__init__")? else {
        return None;
    };
    // The built-in descriptors (property/classmethod/staticmethod) keep their
    // established binding in `constructor_slot`.
    if value::as_descriptor(item).is_some() {
        return None;
    }
    methods::descriptor_get(item, instance, class)
}

/// Resolves a class-call constructor slot (`__init__`/`__new__`) through the
/// class namespace.
///
/// [`value::class_member`] drops `ClassEntry::Attr` entries, so a class body
/// that assigns a descriptor (`__init__ = property(getter)`) would look like a
/// class without an initializer. CPython's `type.__call__` reads the slot
/// through the type and runs the descriptor; `instance` is the receiver it
/// binds to (`NONE` for `__new__`, which is read before allocation). A
/// descriptor that raises leaves the pending exception set, and callers check
/// [`exc::pending`] before treating the `None` as a missing slot.
fn constructor_slot(class: i64, name: &str, instance: i64) -> Option<(MethodKind, i64)> {
    match value::class_lookup(class, name)? {
        value::ClassEntry::Method(kind, function) => Some((kind, function)),
        value::ClassEntry::Attr(item) => match value::as_descriptor(item) {
            Some(descriptor) => match descriptor.kind {
                value::DescriptorKind::Classmethod => {
                    Some((MethodKind::Classmethod, descriptor.target))
                }
                value::DescriptorKind::Staticmethod => {
                    Some((MethodKind::Staticmethod, descriptor.target))
                }
                value::DescriptorKind::Property | value::DescriptorKind::TypeAnnotations => {
                    let entry = value::ClassEntry::Attr(item);
                    let result = methods::data_descriptor_get(instance, class, &entry)?;
                    if exc::pending() {
                        return None;
                    }
                    Some((MethodKind::Normal, result))
                }
            },
            // A plain function assigned after class creation binds like a
            // normal method; a non-callable value reaches the call and reports
            // the usual "not callable" TypeError.
            None => Some((MethodKind::Normal, item)),
        },
    }
}

/// Runs a compiled `__new__` override for a class call.
///
/// CPython's `type.__call__` invokes `cls.__new__(cls, *args, **kwargs)`
/// before `__init__`. A class that overrides `__new__` (the pure-Python
/// `_pydatetime` classes, for example) allocates and initialises its own
/// instance, so a missing `__init__` is not an arity error. Native hooks
/// (`object.__new__`, the scalar `__scalar_new__`) carry no compiled signature
/// and return `None` so the default allocation path runs. When `__new__`
/// returns an instance of `class`, its `__init__` runs with the same
/// arguments; any other result is returned unchanged, as in CPython.
fn call_user_new(class: i64, args: &[i64], keywords: &[(String, i64)]) -> Option<i64> {
    let slot = constructor_slot(class, "__new__", NONE);
    if exc::pending() {
        return Some(NONE);
    }
    let (_kind, new) = slot?;
    if value::function_signature(new).is_empty() || value::function_full_entry(new) == 0 {
        return None;
    }
    // The native constructor slots installed on the cached builtin classes
    // (`tuple.__new__`, `dict.__new__`, ...) are the default allocators, not
    // user hooks: a plain `Sub(args)` class call keeps its ordinary allocation
    // path (scalar payloads, native dict storage, plain instances).
    if value::class_lookup_owner(class, "__new__").is_some_and(value::is_cached_type_class) {
        return None;
    }
    // `__new__` is implicitly a static method: the class is the first
    // argument even when the body does not decorate it. The allocator's body
    // runs with its defining class as the `super()` start position.
    let new_owner = value::class_lookup_owner(class, "__new__");
    let result = {
        let _defining_guard = new_owner.map(methods::DefiningClassGuard::enter);
        methods::call_user_method(
            class,
            class,
            MethodKind::Normal,
            new,
            "__new__",
            args,
            keywords,
        )
    };
    if exc::pending() {
        return Some(NONE);
    }
    if instance_of(result, class) {
        // A descriptor-based `__init__` (tqdm's `@envwrap` stores a
        // `partialmethod`) binds the receiver itself and has no function
        // signature, so it must run before the signature-based slot below.
        if let Some(init) = user_init_descriptor(class, result) {
            if exc::pending() {
                return Some(NONE);
            }
            let roots = crate::heap::root_values(std::slice::from_ref(&result));
            let _ = call_with_keywords(init, args, keywords);
            crate::heap::release_roots(roots);
            return Some(if exc::pending() { NONE } else { result });
        }
        let init_slot = constructor_slot(class, "__init__", result);
        if exc::pending() {
            return Some(NONE);
        }
        if let Some((kind, init)) = init_slot {
            if !value::function_signature(init).is_empty() && value::function_full_entry(init) != 0
            {
                let _defining_guard = value::class_lookup_owner(class, "__init__")
                    .map(methods::DefiningClassGuard::enter);
                let _ = methods::call_user_method(
                    result, class, kind, init, "__init__", args, keywords,
                );
                if exc::pending() {
                    return Some(NONE);
                }
            }
        }
    }
    Some(result)
}

/// Builtin container payload for a subclass call, or `None` when `class` is
/// not a `list`/`tuple`/`set`/`frozenset` subclass.
pub(crate) fn container_instance_new(class: i64, argc: usize, argv: *const i64) -> Option<i64> {
    let state = value::as_class(class)?;
    let base = state.mro.iter().find_map(|&ancestor| {
        [
            ContainerNew::Tuple,
            ContainerNew::List,
            ContainerNew::Set,
            ContainerNew::Frozenset,
            ContainerNew::ByteArray,
        ]
        .into_iter()
        .find(|&kind| is_native_container_class(ancestor, kind))
    })?;
    // Subclasses without their own `__new__` share the native storage.
    // namedtuple and friends define `__new__`, so the guard below keeps their
    // generated construction path while a plain `class A(tuple)` allocates
    // tuple storage like CPython.
    // The exact native class takes the normal builtin constructor path.
    if is_native_container_class(class, base) {
        return None;
    }
    // A subclass with its own compiled `__new__` (namedtuple, dataclass-like
    // wrappers) builds its own instance; only classes inheriting the native
    // allocator take the payload shortcut.
    if value::class_lookup_owner(class, "__new__")
        .is_some_and(|owner| !value::is_cached_type_class(owner))
    {
        return None;
    }
    if argc > 0 && argv.is_null() {
        return Some(exc::raise_with_message(
            TYPE_ERROR,
            "class instantiation received arguments without an argument buffer",
        ));
    }
    // Only the immutable containers consume the operand in `__new__`
    // (`tuple.__new__(cls, iterable)`, `frozenset.__new__(cls, iterable)`).
    // The mutable ones allocate empty storage and seed it from their inherited
    // `list.__init__`/`set.__init__`, which is why a subclass overriding
    // `__init__` transparently ignores constructor operands
    // (`class X(list): def __init__(self, n): pass; X(5)` is an empty list).
    let iterable = match base {
        ContainerNew::Tuple | ContainerNew::Frozenset => {
            if argc > 1 {
                return Some(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("{} expected at most 1 argument, got {}", base.name(), argc),
                ));
            }
            if argc == 0 {
                value::tuple_new(Vec::new())
            } else {
                // SAFETY: argc == 1 and the buffer was checked above.
                unsafe { *argv }
            }
        }
        ContainerNew::ByteArray => {
            // A subclass with its own `__init__` allocates empty storage and
            // lets that initializer seed it; an inherited initializer consumes
            // the operands here.
            let custom_init = value::class_lookup_owner(class, "__init__")
                .is_some_and(|owner| !value::is_cached_type_class(owner));
            if custom_init {
                value::tuple_new(Vec::new())
            } else {
                if argc > 1 {
                    return Some(exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("bytearray expected at most 1 argument, got {argc}"),
                    ));
                }
                if argc == 0 {
                    value::tuple_new(Vec::new())
                } else {
                    // SAFETY: argc == 1 and the buffer was checked above.
                    unsafe { *argv }
                }
            }
        }
        ContainerNew::List | ContainerNew::Set => value::tuple_new(Vec::new()),
    };
    Some(container_new_value(base, class, iterable))
}

/// Cached answer for whether a class is a plain user class whose instance
/// allocation needs no native container/scalar payload.
#[derive(Clone, Copy)]
struct PlainAllocClassSlot {
    epoch: u64,
    class: i64,
    plain: bool,
}

const EMPTY_PLAIN_ALLOC_CLASS: PlainAllocClassSlot = PlainAllocClassSlot {
    epoch: 0,
    class: 0,
    plain: false,
};

const PLAIN_ALLOC_CLASS_SLOTS: usize = 64;

thread_local! {
    static PLAIN_ALLOC_CLASSES: [Cell<PlainAllocClassSlot>; PLAIN_ALLOC_CLASS_SLOTS] =
        const { [const { Cell::new(EMPTY_PLAIN_ALLOC_CLASS) }; PLAIN_ALLOC_CLASS_SLOTS] };
}

#[inline]
fn plain_alloc_class_index(class: i64) -> usize {
    let mut hash = (class as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    hash ^= hash >> 32;
    (hash as usize) & (PLAIN_ALLOC_CLASS_SLOTS - 1)
}

/// Looks up a cached plain-allocation answer for `class` under `epoch`.
///
/// Entries are only stored after [`value::as_class`] validated the class
/// under the same epoch, so a hit is also evidence that `class` is a class
/// value at the current epoch.
#[inline]
fn cached_plain_alloc_class(class: i64, epoch: u64) -> Option<bool> {
    let index = plain_alloc_class_index(class);
    let cached = PLAIN_ALLOC_CLASSES.with(|cache| cache[index].get());
    (cached.epoch == epoch && cached.class == class).then_some(cached.plain)
}

/// Records the plain-allocation answer for `class` under `epoch`, provided
/// the class epoch did not change while it was computed and no exception is
/// pending.
fn remember_plain_alloc_class(class: i64, epoch: u64, plain: bool) {
    if value::class_epoch() == epoch && !exc::pending() {
        let index = plain_alloc_class_index(class);
        PLAIN_ALLOC_CLASSES.with(|cache| {
            cache[index].set(PlainAllocClassSlot {
                epoch,
                class,
                plain,
            });
        });
    }
}

/// Computes whether `class` allocates a plain instance (see
/// [`methods::plain_class`]) and memoises the answer for `epoch` on a stable
/// class epoch.
fn plain_alloc_class_for_epoch(class: i64, epoch: u64) -> bool {
    let plain = methods::plain_class(class);
    remember_plain_alloc_class(class, epoch, plain);
    plain
}

/// Allocates the payload of a class that is known not to be a plain class.
///
/// A subclass of a native container/scalar gets the payload its builtin base
/// allocates from the constructor operands; any other class gets a plain
/// instance. This is the allocation half of [`instantiate`] without the
/// `__init__` call, for the generated class-constructor fast path that binds
/// and invokes the concrete initializer itself.
fn instance_alloc_payload(class: i64, argc: usize, argv: *const i64) -> i64 {
    if let Some(result) = container_instance_new(class, argc, argv) {
        return if exc::pending() { NONE } else { result };
    }
    if let Some(result) = scalar_instance_new(class, argc, argv) {
        return if exc::pending() { NONE } else { result };
    }
    value::instance_new(class)
}

/// Allocates a class-call instance from bound `__init__` parameter slots.
///
/// `argv` holds the slots the frontend bound, one per `__init__` parameter
/// after `self` (positional, `*args`, keyword-only, `**kwargs`). The operand
/// tuple of a `*args` parameter is expanded, so the builtin base's allocator
/// sees the same positional arguments CPython's `__new__` receives.
#[inline]
pub(crate) fn instance_alloc_from_slots(
    class: i64,
    argc: usize,
    argv: *const i64,
    fixed_count: usize,
    vararg_index: i64,
) -> i64 {
    let epoch = value::class_epoch();
    let cached_plain = cached_plain_alloc_class(class, epoch);
    // A cache hit was filled for a class validated under this same epoch, so
    // only a miss needs the tag/kind walk. Non-class arguments always miss.
    if cached_plain.is_none() && value::as_class(class).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("class expected, got '{}'", value::type_name(class)),
        );
    }
    if argc > 0 && (argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>()) {
        return exc::raise_with_message(
            TYPE_ERROR,
            "class constructor received arguments without an argument buffer",
        );
    }
    let plain = match cached_plain {
        Some(plain) => plain,
        None => plain_alloc_class_for_epoch(class, epoch),
    };
    if plain {
        // Plain instances ignore constructor operands, so this path needs
        // neither the argument slice nor the expanded `*args` tuple.
        return value::instance_new(class);
    }
    let slots: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: ABI contract: `argv` points at `argc` readable values,
        // checked non-null and in range above.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let fixed = fixed_count.min(slots.len());
    if vararg_index < 0 {
        // The effective operands are the leading `fixed` slots; the caller's
        // buffer stays live across the call, so no copy or extra root is
        // needed.
        return instance_alloc_payload(class, fixed, slots.as_ptr());
    }
    let extra: &[i64] = slots
        .get(vararg_index as usize)
        .copied()
        .and_then(|items| value::as_tuple(items).or_else(|| value::as_list(items)))
        .unwrap_or(&[]);
    let total = fixed + extra.len();
    const STACK_ARGS: usize = 32;
    let mut stack_buffer = [NONE; STACK_ARGS];
    let mut heap_buffer: Vec<i64> = Vec::new();
    let effective: &[i64] = if total <= STACK_ARGS {
        stack_buffer[..fixed].copy_from_slice(&slots[..fixed]);
        stack_buffer[fixed..total].copy_from_slice(extra);
        &stack_buffer[..total]
    } else {
        heap_buffer.extend_from_slice(&slots[..fixed]);
        heap_buffer.extend_from_slice(extra);
        &heap_buffer
    };
    let scope = if total == 0 {
        None
    } else {
        Some(crate::gc::roots::scope_push(
            effective.as_ptr(),
            effective.len(),
        ))
    };
    let result = instance_alloc_payload(class, total, effective.as_ptr());
    if let Some(scope) = scope {
        crate::gc::roots::scope_pop(scope);
    }
    result
}

/// Cached construction plan of an ordinary user class: the compiled
/// `__init__` to run on a fresh plain instance.
///
/// [`instantiate`] checks dozens of special cases (TypedDict, namedtuple
/// placeholders, native factories by name, exception and scalar/container
/// bases, a metaclass `__call__`, a custom `__new__`, ...) before it reaches
/// the generic "allocate an instance, run `__init__`" tail. None of those
/// depend on the arguments, so the answer for one class is valid until the
/// class epoch changes (any class creation or mutation bumps it).
#[derive(Clone, Copy)]
struct InitPlan {
    class: i64,
    epoch: u64,
    /// Whether `class` constructs through the plain tail.
    plain: bool,
    /// Whether the class has no user initializer (plain `object.__init__`).
    no_init: bool,
    kind: MethodKind,
    init: i64,
    /// Class owning `__init__` (the `super()` start position), or `NONE`.
    owner: i64,
    /// Generated full-entry trampoline for an exact plain positional
    /// `__init__` call (receiver plus positional arguments), or `0`.
    fast_entry: usize,
    /// Total bound slot count accepted by `fast_entry`.
    fast_arity: usize,
    /// Class-owned inline attribute shape (`&ClassState::shape`), bound when
    /// the plan is computed so allocation skips the class lookup.
    shape: *mut value::AttrShape,
}

/// Largest plain constructor signature that takes the direct full-entry path;
/// covers `[receiver, args...]` on the stack without allocating.
const INIT_FAST_SLOTS: usize = 16;

const NO_PLAN: InitPlan = InitPlan {
    class: 0,
    epoch: 0,
    plain: false,
    no_init: false,
    kind: MethodKind::Normal,
    init: 0,
    owner: 0,
    fast_entry: 0,
    fast_arity: 0,
    shape: std::ptr::null_mut(),
};

const INIT_PLAN_SLOTS: usize = 128;

thread_local! {
    static INIT_PLANS: [std::cell::Cell<InitPlan>; INIT_PLAN_SLOTS] =
        const { [const { std::cell::Cell::new(NO_PLAN) }; INIT_PLAN_SLOTS] };
}

/// Computed plain-construction plan before it is keyed by class/epoch.
#[derive(Clone, Copy)]
struct ComputedInitPlan {
    no_init: bool,
    kind: MethodKind,
    init: i64,
    owner: i64,
    fast_entry: usize,
    fast_arity: usize,
    shape: *mut value::AttrShape,
}

/// Whether a class's `__init__` can be invoked directly through its generated
/// full-entry trampoline for an exact positional call. Generated plain
/// positional wrappers place the receiver first in the attached signature and
/// forward every slot unchanged; the generated full wrapper roots all of its
/// `argv` slots into a precise frame before any allocation.
fn fast_init_shape(init: i64) -> (usize, usize) {
    let Some(func) = value::as_function(init) else {
        return (0, 0);
    };
    let FunctionBody::Wrapper { entry, captures } = &func.body else {
        return (0, 0);
    };
    if *entry == 0 || !captures.is_empty() || func.full_entry == 0 {
        return (0, 0);
    }
    if func.flags
        & (value::FUNCTION_FLAG_ASYNC
            | value::FUNCTION_FLAG_GENERATOR
            | value::FUNCTION_FLAG_HAS_CAPTURES)
        != 0
    {
        return (0, 0);
    }
    let signature = &func.signature;
    if signature.is_empty() || signature.len() > INIT_FAST_SLOTS {
        return (0, 0);
    }
    if !signature
        .iter()
        .all(|param| param.kind.is_positional() && !param.name.starts_with('\0'))
    {
        return (0, 0);
    }
    (*entry, signature.len())
}

/// Cheap stale-plan check for [`InitPlan::fast_entry`]: the initializer's
/// attached code must still be the same plain positional wrapper (a
/// `function.__code__` reassignment changes `full_entry`/flags without bumping
/// the class epoch, so compare the cached entry and call-shape flags).
#[inline]
fn fast_init_shape_valid(plan: &InitPlan) -> bool {
    value::as_function(plan.init).is_some_and(|func| {
        let FunctionBody::Wrapper { entry, captures } = &func.body else {
            return false;
        };
        *entry == plan.fast_entry
            && captures.is_empty()
            && func.arity == plan.fast_arity
            && func.signature.len() == plan.fast_arity
    })
}

/// Decides whether `class` takes the plain construction tail of
/// [`instantiate`]; every predicate mirrors a check the generic path makes
/// before that tail, so a class that qualifies behaves identically.
fn compute_init_plan(class: i64) -> Option<ComputedInitPlan> {
    let state = value::as_class(class)?;
    let shape = &state.shape as *const value::AttrShape as *mut value::AttrShape;
    if value::is_object_class(class) || value::is_cached_type_class(class) {
        return None;
    }
    if value::class_metaclass(class) != NONE {
        return None;
    }
    if value::extension_class_base(class).is_some()
        || crate::modules::typing::is_generic_alias_class(class)
        || crate::modules::typing::is_namedtuple_class(class)
    {
        return None;
    }
    // Every ancestor must be `object` or another user class (no native base,
    // no inherited metaclass, no native special-class marker).
    for &ancestor in state.mro.iter() {
        if value::is_object_class(ancestor) {
            continue;
        }
        if value::is_cached_type_class(ancestor)
            || value::class_metaclass(ancestor) != NONE
            || value::is_semlock_class(ancestor)
        {
            return None;
        }
    }
    if value::is_special_native_class(class) {
        return None;
    }
    if crate::modules::typing::is_typeddict_class(class)
        || crate::modules::typing::is_namedtuple_placeholder_class(class)
        || value::is_partial_class(class)
        || value::is_semlock_class(class)
        || value::class_has_native_base(class)
        || value::is_subclass_of(class, value::native_type_class())
        || exc::exception_tag_of_class(class).is_some()
        || value::exception_tag_of_derived_class(class).is_some()
        || value::class_has_custom_new(class)
        || globals::registry_get("types.CellType") == Some(class)
    {
        return None;
    }
    // A plain `Method` `__init__` with a compiled body: descriptors and native
    // initializers keep the generic path. An inherited `object.__init__` (or
    // no initializer at all) allocates directly for the zero-argument call;
    // extra arguments still fall through to the generic path for the exact
    // "Class() takes no arguments" diagnostic.
    let (kind, init) = match value::class_lookup(class, "__init__") {
        Some(value::ClassEntry::Method(kind, init)) => (kind, init),
        None => {
            return Some(ComputedInitPlan {
                no_init: true,
                kind: MethodKind::Normal,
                init: NONE,
                owner: NONE,
                fast_entry: 0,
                fast_arity: 0,
                shape,
            });
        }
        Some(_) => return None,
    };
    if kind == MethodKind::Normal && value::is_object_init(init) {
        return Some(ComputedInitPlan {
            no_init: true,
            kind,
            init,
            owner: value::class_lookup_owner(class, "__init__").unwrap_or(NONE),
            fast_entry: 0,
            fast_arity: 0,
            shape,
        });
    }
    if kind != MethodKind::Normal
        || value::function_signature(init).is_empty()
        || value::function_full_entry(init) == 0
    {
        return None;
    }
    let owner = value::class_lookup_owner(class, "__init__").unwrap_or(NONE);
    let (fast_entry, fast_arity) = fast_init_shape(init);
    Some(ComputedInitPlan {
        no_init: false,
        kind,
        init,
        owner,
        fast_entry,
        fast_arity,
        shape,
    })
}

/// Fast allocation and initializer invocation for an [`InitPlan`] whose call
/// shape matches the cached plain wrapper. Returns `None` for shapes that must
/// take the generic constructor/binding path so exact diagnostics are kept.
#[inline]
fn fast_plain_instantiation(
    class: i64,
    plan: &InitPlan,
    argc: usize,
    argv: *const i64,
) -> Option<i64> {
    if argc > 0 && (argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>()) {
        return None;
    }
    if plan.no_init {
        return (argc == 0).then(|| value::instance_new_with_shape(class, plan.shape));
    }
    if plan.fast_entry == 0
        || argc.checked_add(1) != Some(plan.fast_arity)
        || !fast_init_shape_valid(plan)
    {
        return None;
    }
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: above checked a non-null buffer of `argc` readable values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let instance = value::instance_new_with_shape(class, plan.shape);
    let _defining_guard = if plan.owner == NONE {
        None
    } else {
        Some(methods::DefiningClassGuard::enter(plan.owner))
    };
    let mut buffer = [NONE; INIT_FAST_SLOTS];
    buffer[0] = instance;
    if argc > 0 {
        buffer[1..=argc].copy_from_slice(args);
    }
    let _ = call_generated_full_entry(plan.fast_entry, &buffer[..plan.fast_arity]);
    Some(if exc::pending() { NONE } else { instance })
}

/// The cached [`InitPlan`] for `class` when it constructs through the plain
/// tail, computing and caching it on first use per class epoch.
#[inline]
fn init_plan(class: i64) -> Option<InitPlan> {
    let epoch = value::class_epoch();
    let index = (class as usize >> 4) & (INIT_PLAN_SLOTS - 1);
    let cached = INIT_PLANS.with(|plans| plans[index].get());
    if cached.class == class && cached.epoch == epoch {
        return cached.plain.then_some(cached);
    }
    init_plan_miss(class, epoch, index)
}

#[cold]
fn init_plan_miss(class: i64, epoch: u64, index: usize) -> Option<InitPlan> {
    let plan = compute_init_plan(class);
    // Class setup inside the lookups may have bumped the epoch: only cache an
    // answer computed under the epoch that is still current.
    if value::class_epoch() == epoch && !exc::pending() {
        let entry = match plan {
            Some(data) => InitPlan {
                class,
                epoch,
                plain: true,
                no_init: data.no_init,
                kind: data.kind,
                init: data.init,
                owner: data.owner,
                fast_entry: data.fast_entry,
                fast_arity: data.fast_arity,
                shape: data.shape,
            },
            None => InitPlan {
                class,
                epoch,
                plain: false,
                ..NO_PLAN
            },
        };
        INIT_PLANS.with(|plans| plans[index].set(entry));
        return entry.plain.then_some(entry);
    }
    plan.map(|data| InitPlan {
        class,
        epoch,
        plain: true,
        no_init: data.no_init,
        kind: data.kind,
        init: data.init,
        owner: data.owner,
        fast_entry: data.fast_entry,
        fast_arity: data.fast_arity,
        shape: data.shape,
    })
}

/// Validates the argument buffer of a class call, reporting the pending
/// `TypeError` result when the ABI contract is broken.
fn validate_class_call_args(argc: usize, argv: *const i64) -> Option<i64> {
    if argc > 0 && argv.is_null() {
        return Some(exc::raise_with_message(
            TYPE_ERROR,
            &format!("class instantiation received {argc} argument(s) without an argument buffer"),
        ));
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return Some(exc::raise_with_message(
            TYPE_ERROR,
            "class instantiation has too many arguments",
        ));
    }
    None
}

fn instantiate(class: i64, argc: usize, argv: *const i64) -> i64 {
    if let Some(error) = validate_class_call_args(argc, argv) {
        return error;
    }
    if let Some(tag) = exc::exception_tag_of_class(class) {
        return instantiate_exception(tag, argc, argv);
    }
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: checked above for NULL; caller contract.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    // Ordinary user class with a compiled `__init__` (or no initializer):
    // skip the special-case ladder below (see `InitPlan`).
    if methods::type_call_class() != class {
        if let Some(plan) = init_plan(class) {
            if let Some(result) = fast_plain_instantiation(class, &plan, argc, argv) {
                return result;
            }
            if !plan.no_init {
                let instance = value::instance_new_with_shape(class, plan.shape);
                let _defining_guard = if plan.owner == NONE {
                    None
                } else {
                    Some(methods::DefiningClassGuard::enter(plan.owner))
                };
                let _ = methods::call_user_method(
                    instance,
                    class,
                    plan.kind,
                    plan.init,
                    "__init__",
                    args,
                    &[],
                );
                return if exc::pending() { NONE } else { instance };
            }
            // A no-init class with arguments falls through to the generic
            // path for CPython's exact "takes no arguments" diagnostic.
        }
    }
    // A TypedDict is a runtime dict factory (`ConfigDict(title=None, ...)`
    // builds a dict; `typing_extensions` assigns `__call__ = dict` on
    // `_TypedDictMeta`), so it keeps its construction path ahead of the
    // metaclass hook.
    if crate::modules::typing::is_typeddict_class(class) {
        return typed_dict_construct(args, &[]);
    }
    // `typing.NamedTuple("Url", [...])` is the functional form of the
    // placeholder class used by `class Url(NamedTuple):`; calling it builds a
    // `collections.namedtuple` class as CPython does.
    if crate::modules::typing::is_namedtuple_placeholder_class(class) {
        return crate::modules::typing::named_tuple_construct(args, &[]);
    }
    // CPython's call protocol dispatches `Class(...)` through
    // `type(Class).__call__` before any construction machinery, so a metaclass
    // that defines `__call__` (enum's `EnumType`, whose functional API is
    // `Enum('Name', 'A B', module=...)`) intercepts the call. The native
    // `type.__call__` slot is the default constructor path, so it leaves the
    // fast path below in place.
    if let Some(result) = methods::metaclass_call(class, args, &[]) {
        return result;
    }
    // The universal base class has CPython's zero-argument constructor.
    if value::is_object_class(class) {
        if argc == 0 {
            return value::instance_new(class);
        }
        return exc::raise_with_message(TYPE_ERROR, "object() takes no arguments");
    }
    // `types.CellType` is a plain native class with one optional initial
    // value. Its cached class value is callable through the normal class
    // path, so route it to the cell constructor before generic instantiation
    // rejects the argument.
    if globals::registry_get("types.CellType") == Some(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer; the check
            // above validated the count.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return modules::types::call("CellType", args);
    }
    // `functools.partial`'s module value is a class so type checks and unions
    // work; calling it constructs the real partial function object.
    if value::is_partial_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        let Some((&target, bound)) = args.split_first() else {
            return exc::raise_with_message(
                TYPE_ERROR,
                "type 'functools.partial' takes at least one argument",
            );
        };
        return value::partial_new(target, bound.to_vec());
    }
    // `complex` and `slice` are native instances of cached classes; calling
    // the class value must run their constructors instead of allocating a
    // blank instance. The marker identifies the native class without a
    // display-name match or a registry lookup on ordinary user classes.
    if value::is_native_complex_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return complex_new(args);
    }
    if value::is_native_slice_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return slice_new(args);
    }
    // `ssl.SSLContext(...)` is a class value (so its classattributes resolve),
    // but calling it must build a context instance, exactly like CPython's
    // `_ssl._SSLContext`.
    if value::is_native_sslcontext_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return crate::modules::socket::ssl_call("SSLContext", args);
    }
    // `builtins.frozendict` is a cached native class whose constructor builds
    // an immutable mapping instance instead of allocating a blank instance.
    if value::is_native_frozendict_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return modules::builtins::frozendict_instantiate(args, &[]);
    }
    // The `collections.defaultdict` module value is a class for `pprint`'s
    // dispatch keys; calling it runs the real constructor.
    if value::is_native_defaultdict_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return modules::collections::call("defaultdict", args);
    }
    // `codecs.CodecInfo(...)` builds the native codec-registry entry.
    if value::is_native_codecinfo_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return modules::codecs_codecinfo_new(args, &[]);
    }
    // The `pathlib` pure-path classes construct the same native `Path` value
    // as `pathlib.Path`; the helper validates the identity and the
    // platform-specific `PosixPath`/`WindowsPath` rules.
    if value::is_native_pathlib_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        if let Some(result) = modules::pathlib_instantiate(class, args, &[]) {
            return result;
        }
    }
    // `socket.SocketType`/`socket.socket` is the cached class `type()` reports
    // for sockets; calling it runs the socket factory instead of allocating a
    // blank instance. The class carries a marker so any native sibling class
    // minted by another thread's cache is recognized while a user class named
    // `socket` is not.
    if crate::modules::socket::is_socket_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return crate::modules::socket::call("socket", "socket", args);
    }
    if value::is_semlock_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        return crate::modules::multiprocessing::semlock::semlock_construct(class, args, &[]);
    }
    // The `datetime` value classes are cached native classes whose instances
    // carry the date/time fields as attributes. Calling the class value runs
    // the CPython constructor (range validation included) instead of
    // allocating a blank instance.
    if value::is_native_date_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        if let Some(result) = crate::modules::datetime::instantiate(class, args) {
            return result;
        }
    }
    // `io` stream classes are cached class values whose call runs the
    // module-level factory (see the keyword path above).
    if value::is_native_io_class(class) {
        let args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: argc > 0 implies a non-null, readable buffer.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        if let Some(result) = modules::io_instantiate(class, args, &[]) {
            return result;
        }
    }
    // CPython's `re.Pattern`/`re.Match` are abstract: they exist for
    // `isinstance` and class identity, and cannot be instantiated.
    if value::is_native_pattern_class(class) {
        let name = value::class_display_name(class).unwrap_or("Pattern");
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("cannot create 're.{name}' instances"),
        );
    }
    // A user class derived from a native exception class instantiates as a
    // real exception payload that still remembers its Python class, so
    // `raise MyError('x')`, `type(e) is MyError`, `isinstance(e, MyError)` and
    // the native `except ValueError:` ancestry all hold.
    if let Some(tag) = value::exception_tag_of_derived_class(class) {
        let call_args: &[i64] = if argc == 0 {
            &[]
        } else {
            // SAFETY: checked above for NULL; caller contract.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        // `type.__call__` runs a compiled `__new__` before the native payload
        // exists: a subclass may build itself (for example through
        // `super().__new__(cls, *args)`), and `__init__` then runs on the
        // returned instance inside `call_user_new`.
        if let Some(result) = call_user_new(class, call_args, &[]) {
            return result;
        }
        // User exception classes accept any number of constructor arguments;
        // the subclass-aware payload keeps the group/OSError parsing and the
        // class identity, while a user `__init__` (below) sees the values.
        let plain = exc::exception_value_from_subclass_call(class, tag, call_args, &[]);
        if exc::pending() {
            return NONE;
        }
        let Some(data) = value::exception_clone(plain) else {
            return plain;
        };
        let instance = value::exc_instance_new(class, data);
        // A user `__init__` runs on the exception instance with `self` bound,
        // so `class E(Exception): def __init__(self, extra): self.extra = extra`
        // keeps working alongside the exception payload.
        let init_slot = constructor_slot(class, "__init__", instance);
        if exc::pending() {
            return NONE;
        }
        if let Some((kind, init)) = init_slot {
            // A native `__init__` the class defines itself (getopt's
            // `GetoptError.init`) has no Python signature to bind, so dispatch
            // it through the module call protocol with the receiver in front.
            if !value::is_object_init(init)
                && value::class_lookup_owner(class, "__init__") == Some(class)
                && value::function_signature(init).is_empty()
                && value::function_full_entry(init) == 0
            {
                let mut full = Vec::with_capacity(call_args.len() + 1);
                match kind {
                    MethodKind::Staticmethod => {}
                    MethodKind::Classmethod => full.push(class),
                    _ => full.push(instance),
                }
                full.extend_from_slice(call_args);
                let _ = call(init, full.len(), full.as_ptr());
                return if exc::pending() { NONE } else { instance };
            }
            if !value::function_signature(init).is_empty() && value::function_full_entry(init) != 0
            {
                let args = call_args.to_vec();
                // Record the class whose body owns this initializer so a
                // zero-argument `super()` inside it starts after that class.
                // Without it, a subclass's `super().__init__(...)` skips the
                // user base initializer and lands on `BaseException.__init__`.
                let _defining_guard = value::class_lookup_owner(class, "__init__")
                    .map(methods::DefiningClassGuard::enter);
                let _ =
                    methods::call_user_method(instance, class, kind, init, "__init__", &args, &[]);
                return if exc::pending() { NONE } else { instance };
            }
        }
        return instance;
    }
    // Copy the class name before allocating: a reference into a heap object
    // must not be read after an allocation that may collect.
    let name = value::class_display_name(class)
        .unwrap_or("type")
        .to_string();
    // `type.__call__` runs a compiled `__new__` before the default allocation
    // and `__init__`; `_pydatetime`'s classes build themselves there.
    let call_args: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: checked above for NULL; caller contract.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    if let Some(result) = call_user_new(class, call_args, &[]) {
        return result;
    }
    // Calling a class whose MRO derives from native `type` is CPython's
    // `type.__call__`: `M('C', bases, ns)` allocates a class through
    // `type.__new__`, it does not build an instance of `M`. `type_new` is the
    // C-level allocator and deliberately skips the metaclass hooks (this call
    // *is* the hook path); the metaclass's own `__init__` then runs on the
    // created class, exactly like `type.__call__`.
    if argc == 3 && value::is_subclass_of(class, value::native_type_class()) {
        let created = type_new(class, call_args[0], call_args[1], call_args[2]);
        if exc::pending() {
            return NONE;
        }
        let init_slot = constructor_slot(class, "__init__", created);
        if exc::pending() {
            return NONE;
        }
        let Some((kind, init)) = init_slot else {
            return created;
        };
        // The inherited default initializer (`object.__init__`, the slot the
        // native type hierarchy falls back to) must not run: CPython's
        // `type.__init__` accepts the class-creation arguments and does
        // nothing with them.
        if value::is_object_init(init) {
            return created;
        }
        if !value::function_signature(init).is_empty() && value::function_full_entry(init) != 0 {
            let _ =
                methods::call_user_method(created, class, kind, init, "__init__", call_args, &[]);
            return if exc::pending() { NONE } else { created };
        }
        let mut init_args = Vec::with_capacity(argc + 1);
        match kind {
            MethodKind::Normal | MethodKind::Property => init_args.push(created),
            MethodKind::Classmethod => init_args.push(class),
            MethodKind::Staticmethod => {}
        }
        init_args.extend_from_slice(call_args);
        let _ = call(init, init_args.len(), init_args.as_ptr());
        return if exc::pending() { NONE } else { created };
    }
    // A subclass of a native scalar/container allocates the wrapped builtin
    // value as its payload; the exact native class returns the plain builtin
    // value.
    let instance = if let Some(result) = container_instance_new(class, argc, argv) {
        if exc::pending() {
            return NONE;
        }
        result
    } else {
        match scalar_instance_new(class, argc, argv) {
            Some(result) => {
                if exc::pending() {
                    return NONE;
                }
                if value::as_instance(result).is_none() {
                    return result;
                }
                result
            }
            None => value::instance_new(class),
        }
    };
    // A user descriptor (`partialmethod`) binds the receiver itself, so call
    // its result without prepending the instance.
    if let Some(init) = user_init_descriptor(class, instance) {
        if exc::pending() {
            return NONE;
        }
        let roots = crate::heap::root_values(std::slice::from_ref(&instance));
        let _ = call(init, argc, argv);
        crate::heap::release_roots(roots);
        return if exc::pending() { NONE } else { instance };
    }
    let init_slot = constructor_slot(class, "__init__", instance);
    if exc::pending() {
        return NONE;
    }
    let Some((kind, init)) = init_slot else {
        if argc > 0 {
            return exc::raise_with_message(TYPE_ERROR, &format!("{name}() takes no arguments"));
        }
        return instance;
    };
    // CPython's `object.__init__`: extra arguments are tolerated only when the
    // class overrides `object.__new__` (the allocator consumed them), matching
    // builtin subclasses (`class N(int): pass; N(3)`) and `__new__`-only
    // classes; a bare class reports CPython's "takes no arguments".
    if value::is_object_init(init) {
        if argc == 0
            || value::scalar_payload(instance).is_some()
            || value::container_payload(instance).is_some()
            || crate::core::methods::class_has_custom_new(class)
        {
            return instance;
        }
        return exc::raise_with_message(TYPE_ERROR, &format!("{name}() takes no arguments"));
    }
    if !value::function_signature(init).is_empty() && value::function_full_entry(init) != 0 {
        let call_args = if argc == 0 {
            Vec::new()
        } else {
            // SAFETY: checked above; caller contract.
            unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
        };
        // Record the class whose body owns this initializer so a
        // zero-argument `super()` inside it starts after that class.
        let _defining_guard =
            value::class_lookup_owner(class, "__init__").map(methods::DefiningClassGuard::enter);
        let _ = methods::call_user_method(instance, class, kind, init, "__init__", &call_args, &[]);
        return if exc::pending() { NONE } else { instance };
    }
    let mut args = Vec::with_capacity(argc + 1);
    match kind {
        MethodKind::Normal | MethodKind::Property => args.push(instance),
        MethodKind::Classmethod => args.push(class),
        MethodKind::Staticmethod => {}
    }
    if argc > 0 {
        // SAFETY: ABI contract: `argv` points at `argc` readable values; non-NULL since `argc > 0`.
        let rest = unsafe { std::slice::from_raw_parts(argv, argc) };
        args.extend_from_slice(rest);
    }
    let _ = call(init, args.len(), args.as_ptr());
    if exc::pending() {
        // The failing `__init__` already reported the exception; hide the
        // half-initialised instance from the caller.
        return NONE;
    }
    instance
}

/// `type(name, bases, namespace)`: dynamic class creation.
///
/// The bases are validated and linearized with C3, `__slots__` is honored, and
/// the metaclass resolved from the bases runs its `__new__`/`__init__` hooks
/// (see [`value::class_new_multi`]). Functions in the namespace become normal
/// methods; every other value is a class attribute.
///
/// CPython's three-argument `type()` never runs the metaclass `__prepare__`:
/// the caller built `namespace` itself, so the class-body protocol belongs to
/// a class statement ([`type_build_class_keywords`]) instead.
fn type_three_arg(name: i64, bases: i64, namespace: i64) -> i64 {
    type_new_impl(NONE, name, bases, namespace, true, false, &[])
}

/// CPython's `type_call` arity diagnostic. Unlike the generic builtin arity
/// helper it carries no "N given" suffix.
fn type_arity_error() -> i64 {
    exc::raise_with_message(TYPE_ERROR, "type() takes 1 or 3 arguments")
}

/// `type(name, bases, namespace, **kwds)`: CPython forwards the class-header
/// keywords to the metaclass selected from `bases`, so
/// `EnumType.__new__(..., boundary=..., _simple=...)` sees them. Like the
/// positional form, it does not call `__prepare__`.
fn type_three_arg_kw(name: i64, bases: i64, namespace: i64, keywords: &[(String, i64)]) -> i64 {
    type_new_impl(NONE, name, bases, namespace, true, false, keywords)
}

/// Keyword form of the three-argument `type(...)` call (`hydro_call_kw` on the
/// builtin value). CPython's `type(x, **kwds)` has no keyword parameters.
fn type_build_kw(argc: usize, argv: *const i64, keywords: &[(String, i64)]) -> i64 {
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: ABI contract: `argv` points at `argc` readable values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    type_build_keywords(args, keywords)
}

/// Keyword form of `type(...)` over a decoded argument slice, shared by the
/// builtin value path and the `builtins` module dispatcher.
pub(crate) fn type_build_keywords(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    // `type(x, **kwds)` cannot use the one-argument form, and CPython reports
    // the ordinary arity error rather than a keyword-specific one. A
    // three-argument call forwards the keywords to the metaclass.
    if args.len() != 3 {
        return type_arity_error();
    }
    type_three_arg_kw(args[0], args[1], args[2], keywords)
}

/// `__build_class__` step of a class statement compiled at run time.
///
/// The header's `metaclass=` operand is `__build_class__`'s parameter, not a
/// class keyword: the caller consumes it and passes it separately here. The
/// remaining `keywords` go first to the selected metaclass's `__prepare__`,
/// then to its `__new__`/`__init__` and to `__init_subclass__`, which is what
/// makes `class C(Base, flag=True)` receive `flag` by name.
///
/// `__prepare__` runs before the class body in CPython, and the mapping it
/// returns collects the body's entries; because the runtime compiler evaluates
/// the body first, the collected entries are replayed into that mapping through
/// its `__setitem__` and the same mapping is then handed to the metaclass
/// hooks — the behaviour of the statically compiled class statement
/// (`value::class_new_multi`). `enum`'s `_EnumDict` records members in that
/// `__setitem__`, and `EnumType.__new__` reads `classdict._member_names`.
///
/// The three-argument `type(...)` path above keeps CPython's different
/// semantics: it is a direct constructor call, so `__prepare__` never runs and
/// every keyword (including `metaclass`) is an ordinary class keyword.
pub(crate) fn type_build_class_keywords(
    metaclass: i64,
    name: i64,
    bases: i64,
    namespace: i64,
    keywords: &[(String, i64)],
) -> i64 {
    type_new_impl(metaclass, name, bases, namespace, true, true, keywords)
}

/// `type.__new__(metaclass, name, bases, namespace)`: the underlying class
/// allocator with an explicit metaclass, the C-level operation metaclasses
/// call from their `__new__`.
///
/// Unlike `type(name, bases, namespace)`, this does not run the metaclass
/// `__new__`/`__init__` hooks: the caller is that hook, so re-entering it
/// would recurse, and it must not run `__prepare__` either (the caller already
/// built the namespace). The metaclass must be a class (or the `type` builtin,
/// which denotes the native `type` class).
pub(crate) fn type_new(metaclass: i64, name: i64, bases: i64, namespace: i64) -> i64 {
    type_new_impl(metaclass, name, bases, namespace, false, false, &[])
}

/// The hidden class-header keyword channel of the class-statement path.
///
/// `value::class_new_multi` accepts the header keywords (`class C(Base,
/// flag=True)`'s `flag`) as namespace entries under this prefix because the
/// same function serves the statically compiled statement, whose keyword
/// operands arrive through the attribute buffer; `value::split_class_keywords`
/// strips them again before class creation. The NUL prefix cannot collide with
/// a Python identifier.
const CLASS_KEYWORD_PREFIX: &str = "\0class_kw:";

fn type_new_impl(
    metaclass: i64,
    name: i64,
    bases: i64,
    namespace: i64,
    run_hooks: bool,
    run_prepare: bool,
    keywords: &[(String, i64)],
) -> i64 {
    // `type.__new__` names itself in argument diagnostics; the builtin
    // three-argument constructor keeps `type()`.
    let context = if run_hooks {
        "type()"
    } else {
        "type.__new__()"
    };
    let Some(name_text) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{context} argument 1 must be str, not {}",
                value::type_name(name)
            ),
        );
    };
    let name_text = name_text.to_string();
    let metaclass = value::normalize_class_base(metaclass);
    if metaclass != NONE {
        if value::as_class(metaclass).is_none() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "type.__new__(X): X is not a type object ({})",
                    value::type_name(metaclass)
                ),
            );
        }
        // `type.__new__` requires the metatype to derive from `type`;
        // `str`, `dict` and other builtin classes are types, but not
        // metaclasses.
        if !value::is_subclass_of(metaclass, value::native_type_class()) {
            let metaclass_name = value::class_display_name(metaclass).unwrap_or("type");
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "type.__new__({metaclass_name}): {metaclass_name} is not a subtype of type"
                ),
            );
        }
    }
    // A class statement's `__build_class__` resolves PEP 560 bases before
    // validating them; only the direct `type(...)`/`type.__new__` forms leave
    // an unresolved base to report CPython's dedicated error below.
    let mut bases = bases;
    let mut original_bases = None;
    if run_prepare {
        match value::resolve_mro_entries_tuple(&name_text, bases) {
            Some((resolved, original)) => {
                bases = resolved;
                original_bases = original;
            }
            None => return NONE,
        }
    }
    let Some(base_values) = value::as_tuple(bases) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{context} argument 2 must be tuple, not {}",
                value::type_name(bases)
            ),
        );
    };
    let base_values: Vec<i64> = base_values
        .iter()
        .copied()
        .map(value::normalize_class_base)
        .collect();
    for &base in &base_values {
        if value::as_class(base).is_none() && base != NONE {
            // `type(name, bases, ns)` does not implement PEP 560: a base that
            // would resolve through `__mro_entries__` reports CPython's
            // dedicated error instead of the generic metaclass conflict.
            let has_mro_entries =
                methods::hasattr(base, b"__mro_entries__".as_ptr(), b"__mro_entries__".len());
            if exc::pending() {
                return NONE;
            }
            if has_mro_entries == value::TRUE {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "MRO entry resolution; use types.new_class()",
                );
            }
            // CPython folds a non-class base into the metaclass resolution:
            // no metaclass can be derived from it.
            return exc::raise_with_message(
                TYPE_ERROR,
                "metaclass conflict: the metaclass of a derived class must be a \
                 (non-strict) subclass of the metaclasses of all its bases",
            );
        }
    }
    // `None` in the bases list is a no-op, as in class bodies.
    let base_values: Vec<i64> = base_values
        .into_iter()
        .filter(|&base| base != NONE)
        .collect();
    let Some(entries) = value::as_dict(namespace) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{context} argument 3 must be dict, not {}",
                value::type_name(namespace)
            ),
        );
    };
    let entries = entries.to_vec();
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::with_capacity(entries.len());
    let mut attrs: Vec<(String, i64)> = Vec::with_capacity(entries.len());
    for (key, item) in entries {
        let Some(attr) = value::as_str(key) else {
            return exc::raise_with_message(TYPE_ERROR, "type() namespace keys must be strings");
        };
        // A runtime-compiled class body has already applied its decorators, so
        // `@classmethod`/`@staticmethod` reach the namespace as descriptor
        // objects; the statically compiled statement records the bare function
        // with its binding kind instead. Restore that plan for a class
        // statement: the class-creation protocol finds the metaclass hooks
        // through the plan (`class_member`), and `enum`'s
        // `EnumType.__prepare__` is a classmethod. A `property` keeps its
        // descriptor object, which carries the setter/deleter a binding kind
        // cannot, and the direct `type(...)`/`type.__new__` paths keep
        // CPython's namespace-of-descriptors semantics.
        let descriptor = if run_prepare {
            value::as_descriptor(item)
        } else {
            None
        };
        let binding = descriptor.and_then(|state| match state.kind {
            value::DescriptorKind::Classmethod => Some(MethodKind::Classmethod),
            value::DescriptorKind::Staticmethod => Some(MethodKind::Staticmethod),
            _ => None,
        });
        if let Some(kind) = binding {
            let target = descriptor.map_or(item, |state| state.target);
            methods.push((attr.to_string(), target, kind));
        } else if value::as_function(item).is_some_and(|function| {
            // A *bound* method is not a descriptor: a class attribute holding
            // one stays the bound object, it is not rebound to the instance.
            // `ThreadPoolExecutor._counter = itertools.count().__next__` must
            // keep its own counter receiver when read through `self`.
            !matches!(function.body, value::FunctionBody::BoundMethod { .. })
        }) {
            methods.push((attr.to_string(), item, MethodKind::Normal));
        } else {
            attrs.push((attr.to_string(), item));
        }
    }
    // `__build_class__` records the declared bases after the body ran, so the
    // hook-expanded bases in `__bases__` still keep the source spelling here.
    if let Some(original) = original_bases {
        attrs.retain(|(name, _)| name != "__orig_bases__");
        attrs.push(("__orig_bases__".to_string(), original));
    }
    if !run_hooks {
        value::class_new_multi_without_hooks(name_text, base_values, metaclass, methods, attrs)
    } else if !run_prepare {
        value::class_new_multi_kw(name_text, base_values, metaclass, methods, attrs, keywords)
    } else {
        // A class statement is `__build_class__`: the metaclass `__prepare__`
        // builds the namespace the body's entries are collected into (through
        // the mapping's `__setitem__`, which is how `enum._EnumDict` records
        // members), and that same mapping is what `__new__`/`__init__`
        // receive. The header keywords ride the hidden attribute channel
        // because `class_new_multi` is the class-creation entry point that
        // starts from `__prepare__`.
        let mut attrs = attrs;
        for (keyword, value) in keywords {
            attrs.push((format!("{CLASS_KEYWORD_PREFIX}{keyword}"), *value));
        }
        value::class_new_multi(name_text, base_values, metaclass, methods, attrs)
    }
}

/// `globals()`: the live namespace mapping of the module codegen named.
///
/// The frontend appends the owning module's dotted name as a hidden trailing
/// argument, so a direct `globals()` never guesses a frame. A first-class
/// `globals` value carries no module argument; it falls back to the innermost
/// active frame, exactly like CPython's caller-relative builtin.
fn globals_builtin(module_arg: i64) -> i64 {
    let Some(module) = value::as_str(module_arg) else {
        return match caller_globals() {
            Some(view) => view,
            None => exc::raise_with_message(
                TYPE_ERROR,
                "globals() requires the owning module name supplied by codegen",
            ),
        };
    };
    globals::view(module)
}

/// The live module namespace of the innermost active frame, if any.
fn caller_globals() -> Option<i64> {
    let module = exc::frame_module_at(0)?;
    Some(globals::view(&module))
}

/// `vars(object)`: the object's namespace mapping.
fn vars_value(object: i64) -> i64 {
    if let Some(module) = value::as_module(object) {
        let name = module.name().to_string();
        return modules::module_dict(&name);
    }
    if value::as_instance(object).is_some() {
        // `vars(obj)` is `obj.__dict__`, so a class-level `__dict__` data
        // descriptor (a property) participates exactly like a read does.
        let mapping = crate::core::methods::getattr(object, b"__dict__".as_ptr(), 8);
        if exc::pending() {
            if exc::pending_tag() == ATTRIBUTE_ERROR as i64 {
                exc::clear();
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "vars() argument must have __dict__ attribute",
                );
            }
            return NONE;
        }
        return mapping;
    }
    if value::as_class(object).is_some() {
        // Hydro class namespaces are immutable after creation, so `vars` is a
        // snapshot, exactly like `Cls.__dict__`.
        let pairs = value::class_namespace(object);
        let namespace = value::dict_new(Vec::new());
        let roots = crate::heap::root_values(&[namespace]);
        for (name, item) in pairs {
            insert_namespace_pair(namespace, &name, item);
        }
        crate::heap::release_roots(roots);
        return namespace;
    }
    if value::exception_data(object).is_some() {
        return crate::core::methods::getattr(object, b"__dict__".as_ptr(), 8);
    }
    if value::function_has_attributes(object) {
        // `vars(f)` is the function's live `__dict__`, like CPython.
        return value::function_dict(object).unwrap_or_else(|| value::dict_new(Vec::new()));
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "vars() argument must have __dict__ attribute, not '{}'",
            value::type_name(object)
        ),
    )
}

/// Inserts one string-keyed pair into `namespace`, rooting the fresh key until
/// the dict owns it.
fn insert_namespace_pair(namespace: i64, name: &str, item: i64) {
    let key = value::str_alloc(name.to_string());
    let roots = crate::heap::root_values(&[key, item]);
    container::dict_set(namespace, key, item);
    crate::heap::release_roots(roots);
}

/// CPython's attribute surface of `object`, which every builtin type inherits.
///
/// Used for builtin receivers whose type has no method table in Hydro yet
/// (`NoneType`, `NotImplementedType`). Kept in one place so the core builtin
/// and the `builtins` module dispatcher agree.
pub(crate) const OBJECT_PROTOCOL_NAMES: &[&str] = &[
    "__class__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__le__",
    "__lt__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
];

/// Whether a builtin receiver's type inherits the object protocol but adds no
/// method table of its own.
///
/// `NoneType` (and the other truth-tested singleton types) also defines
/// `__bool__`, which `dir()` reports alongside the inherited names.
fn builtin_scalar_dir_names(type_name: &str, names: &mut Vec<String>) -> bool {
    match type_name {
        "NoneType" | "NotImplementedType" => {
            names.extend(OBJECT_PROTOCOL_NAMES.iter().map(|name| (*name).to_string()));
            names.push("__bool__".to_string());
            true
        }
        "generator" => {
            names.extend(OBJECT_PROTOCOL_NAMES.iter().map(|name| (*name).to_string()));
            names.extend(
                [
                    "__iter__",
                    "__next__",
                    "close",
                    "send",
                    "throw",
                    "gi_code",
                    "gi_frame",
                    "gi_running",
                    "gi_yieldfrom",
                ]
                .map(str::to_string),
            );
            true
        }
        "async_generator" => {
            names.extend(OBJECT_PROTOCOL_NAMES.iter().map(|name| (*name).to_string()));
            names.extend(
                [
                    "__aiter__",
                    "__anext__",
                    "aclose",
                    "asend",
                    "athrow",
                    "ag_await",
                    "ag_code",
                    "ag_frame",
                    "ag_running",
                ]
                .map(str::to_string),
            );
            true
        }
        _ => false,
    }
}

/// Locals of the innermost running Hydro activation, or `None` outside any
/// generated frame.
///
/// `globals()`/`locals()`/`vars()`/`dir()` are normally materialised by
/// codegen from the static module and slot lists. A first-class function
/// value reaches the runtime entries instead, so those recover the calling
/// frame's binding directly, as CPython does through its frame chain.
fn innermost_frame_locals() -> Option<i64> {
    let frame = exc::frame_at(0)?;
    Some(exc::frame_locals(&frame))
}

/// `dir()` without arguments: the sorted names of the calling frame's locals.
fn dir_from_locals(locals: i64) -> i64 {
    let mut names: Vec<&str> = value::as_dict(locals)
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|(name, _)| value::as_str(*name))
                .collect()
        })
        .unwrap_or_default();
    names.sort_unstable();
    value::list_new(
        names
            .into_iter()
            .map(|name| value::str_alloc(name.to_string()))
            .collect(),
    )
}

/// CPython's owned-namespace method surface of a builtin native type.
///
/// Hydro stores builtin methods in dispatch tables rather than class entries,
/// so a native class's own namespace only carries its metadata. `dir()` must
/// still publish the CPython type dictionary (`test_descrtut.py`'s tut3 prints
/// `dir(list)` verbatim). The lists below are CPython 3.14.9's `dir()` of each
/// type, including the names inherited from `object`.
fn native_class_dir(class: i64) -> Option<&'static [&'static str]> {
    if !value::is_cached_type_class(class) {
        return None;
    }
    Some(match value::class_display_name(class)? {
        "list" => LIST_DIR,
        "dict" => DICT_DIR,
        "str" => STR_DIR,
        "tuple" => TUPLE_DIR,
        "set" => SET_DIR,
        "frozenset" => FROZENSET_DIR,
        "int" => INT_DIR,
        "float" => FLOAT_DIR,
        "bool" => BOOL_DIR,
        "bytes" => BYTES_DIR,
        "bytearray" => BYTEARRAY_DIR,
        "range" => RANGE_DIR,
        "memoryview" => MEMORYVIEW_DIR,
        "object" => OBJECT_DIR,
        "type" => TYPE_DIR,
        _ => return None,
    })
}

const LIST_DIR: &[&str] = &[
    "__add__",
    "__class__",
    "__class_getitem__",
    "__contains__",
    "__delattr__",
    "__delitem__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__iadd__",
    "__imul__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__mul__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__reversed__",
    "__rmul__",
    "__setattr__",
    "__setitem__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "append",
    "clear",
    "copy",
    "count",
    "extend",
    "index",
    "insert",
    "pop",
    "remove",
    "reverse",
    "sort",
];

const DICT_DIR: &[&str] = &[
    "__class__",
    "__class_getitem__",
    "__contains__",
    "__delattr__",
    "__delitem__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__ior__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__ne__",
    "__new__",
    "__or__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__reversed__",
    "__ror__",
    "__setattr__",
    "__setitem__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "clear",
    "copy",
    "fromkeys",
    "get",
    "items",
    "keys",
    "pop",
    "popitem",
    "setdefault",
    "update",
    "values",
];

const STR_DIR: &[&str] = &[
    "__add__",
    "__class__",
    "__contains__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getnewargs__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__mod__",
    "__mul__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__rmod__",
    "__rmul__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "capitalize",
    "casefold",
    "center",
    "count",
    "encode",
    "endswith",
    "expandtabs",
    "find",
    "format",
    "format_map",
    "index",
    "isalnum",
    "isalpha",
    "isascii",
    "isdecimal",
    "isdigit",
    "isidentifier",
    "islower",
    "isnumeric",
    "isprintable",
    "isspace",
    "istitle",
    "isupper",
    "join",
    "ljust",
    "lower",
    "lstrip",
    "maketrans",
    "partition",
    "removeprefix",
    "removesuffix",
    "replace",
    "rfind",
    "rindex",
    "rjust",
    "rpartition",
    "rsplit",
    "rstrip",
    "split",
    "splitlines",
    "startswith",
    "strip",
    "swapcase",
    "title",
    "translate",
    "upper",
    "zfill",
];

const TUPLE_DIR: &[&str] = &[
    "__add__",
    "__class__",
    "__class_getitem__",
    "__contains__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getnewargs__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__mul__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__rmul__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "count",
    "index",
];

const SET_DIR: &[&str] = &[
    "__and__",
    "__class__",
    "__class_getitem__",
    "__contains__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__iand__",
    "__init__",
    "__init_subclass__",
    "__ior__",
    "__isub__",
    "__iter__",
    "__ixor__",
    "__le__",
    "__len__",
    "__lt__",
    "__ne__",
    "__new__",
    "__or__",
    "__rand__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__ror__",
    "__rsub__",
    "__rxor__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__sub__",
    "__subclasshook__",
    "__xor__",
    "add",
    "clear",
    "copy",
    "difference",
    "difference_update",
    "discard",
    "intersection",
    "intersection_update",
    "isdisjoint",
    "issubset",
    "issuperset",
    "pop",
    "remove",
    "symmetric_difference",
    "symmetric_difference_update",
    "union",
    "update",
];

const FROZENSET_DIR: &[&str] = &[
    "__and__",
    "__class__",
    "__class_getitem__",
    "__contains__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__ne__",
    "__new__",
    "__or__",
    "__rand__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__ror__",
    "__rsub__",
    "__rxor__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__sub__",
    "__subclasshook__",
    "__xor__",
    "copy",
    "difference",
    "intersection",
    "isdisjoint",
    "issubset",
    "issuperset",
    "symmetric_difference",
    "union",
];

const INT_DIR: &[&str] = &[
    "__abs__",
    "__add__",
    "__and__",
    "__bool__",
    "__ceil__",
    "__class__",
    "__delattr__",
    "__dir__",
    "__divmod__",
    "__doc__",
    "__eq__",
    "__float__",
    "__floor__",
    "__floordiv__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getnewargs__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__index__",
    "__init__",
    "__init_subclass__",
    "__int__",
    "__invert__",
    "__le__",
    "__lshift__",
    "__lt__",
    "__mod__",
    "__mul__",
    "__ne__",
    "__neg__",
    "__new__",
    "__or__",
    "__pos__",
    "__pow__",
    "__radd__",
    "__rand__",
    "__rdivmod__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__rfloordiv__",
    "__rlshift__",
    "__rmod__",
    "__rmul__",
    "__ror__",
    "__round__",
    "__rpow__",
    "__rrshift__",
    "__rshift__",
    "__rsub__",
    "__rtruediv__",
    "__rxor__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__sub__",
    "__subclasshook__",
    "__truediv__",
    "__trunc__",
    "__xor__",
    "as_integer_ratio",
    "bit_count",
    "bit_length",
    "conjugate",
    "denominator",
    "from_bytes",
    "imag",
    "is_integer",
    "numerator",
    "real",
    "to_bytes",
];

const FLOAT_DIR: &[&str] = &[
    "__abs__",
    "__add__",
    "__bool__",
    "__ceil__",
    "__class__",
    "__delattr__",
    "__dir__",
    "__divmod__",
    "__doc__",
    "__eq__",
    "__float__",
    "__floor__",
    "__floordiv__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getformat__",
    "__getnewargs__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__int__",
    "__le__",
    "__lt__",
    "__mod__",
    "__mul__",
    "__ne__",
    "__neg__",
    "__new__",
    "__pos__",
    "__pow__",
    "__radd__",
    "__rdivmod__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__rfloordiv__",
    "__rmod__",
    "__rmul__",
    "__round__",
    "__rpow__",
    "__rsub__",
    "__rtruediv__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__sub__",
    "__subclasshook__",
    "__truediv__",
    "__trunc__",
    "as_integer_ratio",
    "conjugate",
    "from_number",
    "fromhex",
    "hex",
    "imag",
    "is_integer",
    "real",
];

const BOOL_DIR: &[&str] = &[
    "__abs__",
    "__add__",
    "__and__",
    "__bool__",
    "__ceil__",
    "__class__",
    "__delattr__",
    "__dir__",
    "__divmod__",
    "__doc__",
    "__eq__",
    "__float__",
    "__floor__",
    "__floordiv__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getnewargs__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__index__",
    "__init__",
    "__init_subclass__",
    "__int__",
    "__invert__",
    "__le__",
    "__lshift__",
    "__lt__",
    "__mod__",
    "__mul__",
    "__ne__",
    "__neg__",
    "__new__",
    "__or__",
    "__pos__",
    "__pow__",
    "__radd__",
    "__rand__",
    "__rdivmod__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__rfloordiv__",
    "__rlshift__",
    "__rmod__",
    "__rmul__",
    "__ror__",
    "__round__",
    "__rpow__",
    "__rrshift__",
    "__rshift__",
    "__rsub__",
    "__rtruediv__",
    "__rxor__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__sub__",
    "__subclasshook__",
    "__truediv__",
    "__trunc__",
    "__xor__",
    "as_integer_ratio",
    "bit_count",
    "bit_length",
    "conjugate",
    "denominator",
    "from_bytes",
    "imag",
    "is_integer",
    "numerator",
    "real",
    "to_bytes",
];

const BYTES_DIR: &[&str] = &[
    "__add__",
    "__buffer__",
    "__bytes__",
    "__class__",
    "__contains__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getnewargs__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__mod__",
    "__mul__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__rmod__",
    "__rmul__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "capitalize",
    "center",
    "count",
    "decode",
    "endswith",
    "expandtabs",
    "find",
    "fromhex",
    "hex",
    "index",
    "isalnum",
    "isalpha",
    "isascii",
    "isdigit",
    "islower",
    "isspace",
    "istitle",
    "isupper",
    "join",
    "ljust",
    "lower",
    "lstrip",
    "maketrans",
    "partition",
    "removeprefix",
    "removesuffix",
    "replace",
    "rfind",
    "rindex",
    "rjust",
    "rpartition",
    "rsplit",
    "rstrip",
    "split",
    "splitlines",
    "startswith",
    "strip",
    "swapcase",
    "title",
    "translate",
    "upper",
    "zfill",
];

const BYTEARRAY_DIR: &[&str] = &[
    "__add__",
    "__alloc__",
    "__buffer__",
    "__class__",
    "__contains__",
    "__delattr__",
    "__delitem__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__iadd__",
    "__imul__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__mod__",
    "__mul__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__release_buffer__",
    "__repr__",
    "__rmod__",
    "__rmul__",
    "__setattr__",
    "__setitem__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "append",
    "capitalize",
    "center",
    "clear",
    "copy",
    "count",
    "decode",
    "endswith",
    "expandtabs",
    "extend",
    "find",
    "fromhex",
    "hex",
    "index",
    "insert",
    "isalnum",
    "isalpha",
    "isascii",
    "isdigit",
    "islower",
    "isspace",
    "istitle",
    "isupper",
    "join",
    "ljust",
    "lower",
    "lstrip",
    "maketrans",
    "partition",
    "pop",
    "remove",
    "removeprefix",
    "removesuffix",
    "replace",
    "resize",
    "reverse",
    "rfind",
    "rindex",
    "rjust",
    "rpartition",
    "rsplit",
    "rstrip",
    "split",
    "splitlines",
    "startswith",
    "strip",
    "swapcase",
    "title",
    "translate",
    "upper",
    "zfill",
];

const RANGE_DIR: &[&str] = &[
    "__bool__",
    "__class__",
    "__contains__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__reversed__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "count",
    "index",
    "start",
    "step",
    "stop",
];

const MEMORYVIEW_DIR: &[&str] = &[
    "__buffer__",
    "__class__",
    "__class_getitem__",
    "__delattr__",
    "__delitem__",
    "__dir__",
    "__doc__",
    "__enter__",
    "__eq__",
    "__exit__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getitem__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__release_buffer__",
    "__repr__",
    "__setattr__",
    "__setitem__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
    "_from_flags",
    "c_contiguous",
    "cast",
    "contiguous",
    "count",
    "f_contiguous",
    "format",
    "hex",
    "index",
    "itemsize",
    "nbytes",
    "ndim",
    "obj",
    "readonly",
    "release",
    "shape",
    "strides",
    "suboffsets",
    "tobytes",
    "tolist",
    "toreadonly",
];

const OBJECT_DIR: &[&str] = &[
    "__class__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__le__",
    "__lt__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
];

const TYPE_DIR: &[&str] = &[
    "__abstractmethods__",
    "__annotate__",
    "__annotations__",
    "__base__",
    "__bases__",
    "__basicsize__",
    "__call__",
    "__class__",
    "__delattr__",
    "__dict__",
    "__dictoffset__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__flags__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__instancecheck__",
    "__itemsize__",
    "__le__",
    "__lt__",
    "__module__",
    "__mro__",
    "__name__",
    "__ne__",
    "__new__",
    "__or__",
    "__prepare__",
    "__qualname__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__ror__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasscheck__",
    "__subclasses__",
    "__subclasshook__",
    "__text_signature__",
    "__type_params__",
    "__weakrefoffset__",
    "mro",
];

/// `dir(object)`: sorted attribute names of a module, class or instance.
///
/// Builtin values (lists, strings, integers, ...) are not class instances, so
/// their names come from the documented method table plus the universal
/// `object` protocol; `[].__dir__()` dispatches here too.
pub(crate) fn dir_value(object: i64) -> i64 {
    let mut names: Vec<String> = Vec::new();
    if let Some(state) = value::as_instance(object) {
        names.push("__class__".to_string());
        if value::class_has_instance_dict(state.class) {
            names.push("__dict__".to_string());
        }
        names.extend(
            state
                .attrs
                .snapshot()
                .into_iter()
                .filter(|(name, _)| !name.starts_with('\0'))
                .map(|(name, _)| name),
        );
        collect_class_names_dir(state.class, &mut names);
        for ancestor in value::class_mro(state.class) {
            if let Some(class_state) = value::as_class(ancestor) {
                names.extend(
                    class_state
                        .slots
                        .iter()
                        .filter(|slot| {
                            slot.as_str() != "__dict__" && slot.as_str() != "__weakref__"
                        })
                        .cloned(),
                );
            }
        }
    } else if value::as_class(object).is_some() {
        if let Some(surface) = native_class_dir(object) {
            // A builtin type publishes CPython's type dictionary; its runtime
            // namespace only carries the class metadata (see
            // [`native_class_dir`]).
            names.extend(surface.iter().map(|name| (*name).to_string()));
        } else {
            names.push("__class__".to_string());
            names.push("__dict__".to_string());
            names.extend(
                value::class_namespace(object)
                    .into_iter()
                    .map(|(name, _)| name),
            );
            collect_class_names_dir(object, &mut names);
            // These live on the metaclass, which `dir` leaves out.
            names.retain(|name| name != "__name__" && name != "__qualname__");
        }
    } else if let Some(module) = value::as_module(object) {
        let module_name = module.name().to_string();
        if module_name == "errno" {
            return exc::raise_with_message(
                NOT_IMPLEMENTED_ERROR,
                "dir() cannot enumerate 'errno': its names are resolved on demand",
            );
        }
        names.push("__name__".to_string());
        names.push("__dict__".to_string());
        if let Some(exported) = modules::module_attr_names(module) {
            // Compiled extension module: `dir` enumerates the exact table
            // `getattr`/`hasattr` read.
            match exported {
                Ok(exported) => names.extend(exported),
                Err(message) => return modules::extension::raised_error(&message),
            }
        } else {
            if module_name == "_asyncio" {
                names.extend(
                    crate::modules::asyncio::accelerator_names()
                        .iter()
                        .map(|name| (*name).to_string()),
                );
            } else {
                match stdlib::module(&module_name) {
                    Some(spec) => {
                        names.extend(spec.functions.iter().map(|f| f.name.to_string()));
                        names.extend(spec.constants.iter().map(|c| c.name.to_string()));
                        if module_name == "builtins" {
                            names.push("eval".to_string());
                            names.push("exec".to_string());
                        }
                    }
                    None => {
                        // Compiled user module: a PEP 562 `__dir__` wins over the
                        // namespace enumeration, exactly like CPython's `dir()`.
                        if let Some(result) = modules::module_dir_value(&module_name) {
                            return result;
                        }
                        // Otherwise the globals side store plus any names bound
                        // dynamically through its `globals()` view.
                        names.extend(globals::names(&module_name));
                        names.extend(globals::view_names(&module_name));
                    }
                }
            }
        }
        // Program assignments are attributes too, even when the name is not in
        // the native spec or the globals store (deletion removes them again).
        names.extend(
            globals::attribute_overrides(&module_name)
                .into_iter()
                .map(|(name, _)| name),
        );
    } else if let Some(pairs) = value::as_namespace(object) {
        // A compiled module's namespace (or an `argparse.Namespace`) is a
        // native attribute bag; `dir()` lists its bound names.
        names.push("__class__".to_string());
        names.push("__dict__".to_string());
        names.extend(pairs.iter().map(|(name, _)| name.clone()));
    } else if let Some(function) = value::as_function(object) {
        // A bound method proxies the underlying function's metadata and
        // attribute dictionary, like CPython's method objects.
        let source = match &function.body {
            FunctionBody::BoundMethod {
                receiver, method, ..
            } => {
                names.extend(["__func__", "__self__"].map(str::to_string));
                methods::bound_method_function(*receiver, method).unwrap_or(object)
            }
            _ => object,
        };
        names.extend(["__name__", "__qualname__", "__doc__"].map(str::to_string));
        if value::function_has_attributes(source) {
            names.push("__dict__".to_string());
            names.extend(value::function_attribute_names(source));
        }
        if value::function_module(source).is_some() {
            names.push("__module__".to_string());
        }
        if value::function_annotations(source).is_some() {
            names.push("__annotations__".to_string());
        }
        if value::function_kwdefaults_slot(object).is_some() {
            names.push("__kwdefaults__".to_string());
        }
        if matches!(&function.body, FunctionBody::Partial { .. }) {
            names.extend(["func", "args", "keywords"].map(str::to_string));
        }
    } else if value::exception_data(object).is_some() {
        collect_class_names_dir(value::type_reference(object), &mut names);
        let dictionary = crate::core::methods::getattr(object, b"__dict__".as_ptr(), 8);
        if exc::pending() {
            return NONE;
        }
        if let Some(data) = value::dict_data(dictionary) {
            names.extend(
                data.live_entries()
                    .filter_map(|(key, _)| value::as_str(key).map(str::to_string)),
            );
        }
    } else if let Some(surface) = native_class_dir(value::type_reference(object)) {
        // `dir([])`, `dir("")`, ... enumerate the builtin type dictionary,
        // exactly like CPython's instance `__dir__` (`dir(x) == dir(type(x))`).
        names.extend(surface.iter().map(|name| (*name).to_string()));
    } else if !builtin_scalar_dir_names(value::type_name(object), &mut names) {
        return exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            &format!(
                "dir() is not supported for '{}' objects in Hydro",
                value::type_name(object)
            ),
        );
    }
    names.sort_unstable();
    names.dedup();
    let result = value::list_new(Vec::new());
    for name in names {
        let text = value::str_alloc(name);
        let roots = crate::heap::root_values(&[text]);
        container::list_append(result, text);
        crate::heap::release_roots(roots);
    }
    result
}

/// Appends the own-namespace names of `class` and its base chain.
fn collect_class_names_dir(class: i64, names: &mut Vec<String>) {
    let mut current = class;
    for _ in 0..1024 {
        let Some(state) = value::as_class(current) else {
            return;
        };
        if let Some(surface) = native_class_dir(current) {
            names.extend(surface.iter().map(|name| (*name).to_string()));
        } else if let Some(tag) = exc::exception_tag_of_class(current) {
            // The native class object only carries metadata.
            names.extend(
                OBJECT_PROTOCOL_NAMES
                    .iter()
                    .chain(crate::exc::EXCEPTION_PROTOCOL_NAMES)
                    .chain(crate::exc::exception_keyword_names(tag))
                    .map(|name| (*name).to_string()),
            );
        } else {
            names.extend(
                value::class_namespace(current)
                    .into_iter()
                    .map(|(name, _)| name),
            );
        }
        if state.base == NONE {
            return;
        }
        current = state.base;
    }
}

/// Shortens a source string for an error message (char-boundary safe).
fn source_snippet(source: &str) -> String {
    const LIMIT: usize = 60;
    if source.chars().count() <= LIMIT {
        return source.to_string();
    }
    let mut snippet: String = source.chars().take(LIMIT).collect();
    snippet.push('…');
    snippet
}

/// Reads `name` from a namespace dict, without raising for a miss.
fn namespace_get(namespace: i64, name: &str) -> Option<i64> {
    value::dict_data(namespace)?.get_str(name)
}

/// `eval(source[, globals[, locals]])`.
///
/// Hydro has no runtime Python compiler. A recursive-descent evaluator covers
/// the forms annotation libraries actually evaluate: literals, names,
/// attribute reads, subscripts, unary/binary arithmetic, shifts, bitwise
/// operators, comparisons and boolean operators. Names resolve in `locals`,
/// then `globals`, then `builtins`; a miss is a real `NameError`. Call,
/// comprehension and lambda forms raise a tagged `NotImplementedError`
/// instead of guessing.
fn eval_builtin(args: &[i64]) -> i64 {
    compile_runtime::builtin_eval(args)
}

/// Failure of the runtime expression evaluator.
enum EvalError {
    /// A runtime operation raised; the pending exception is already set.
    Pending,
    Name(String),
    Syntax,
    Unsupported,
}

type EvalResult = Result<i64, EvalError>;

/// Recursive-descent evaluator for the expression subset `eval` supports.
///
/// The grammar covers the forms annotation libraries actually evaluate:
/// literals, names, attribute reads, subscripts, unary/binary arithmetic,
/// shifts, bitwise operators, comparisons and short-circuiting boolean
/// operators. A call, comprehension or lambda is reported as unsupported
/// (`NotImplementedError`) instead of being guessed.
struct EvalParser {
    chars: Vec<char>,
    position: usize,
    global_ns: i64,
    local_ns: i64,
}

impl EvalParser {
    fn new(source: &str, global_ns: i64, local_ns: i64) -> EvalParser {
        EvalParser {
            chars: source.chars().collect(),
            position: 0,
            global_ns,
            local_ns,
        }
    }

    fn parse_document(&mut self) -> EvalResult {
        let value = self.parse_or()?;
        self.skip_whitespace();
        if self.position != self.chars.len() {
            return Err(EvalError::Syntax);
        }
        Ok(value)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.position + offset).copied()
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.position += 1;
        }
    }

    /// Consumes `symbol` after optional whitespace, rewinding on failure.
    fn match_symbol(&mut self, symbol: &str) -> bool {
        self.skip_whitespace();
        let start = self.position;
        for expected in symbol.chars() {
            if self.peek() != Some(expected) {
                self.position = start;
                return false;
            }
            self.position += 1;
        }
        true
    }

    /// Consumes a keyword only when it ends at an identifier boundary.
    fn eat_keyword(&mut self, keyword: &str) -> bool {
        self.skip_whitespace();
        let start = self.position;
        for expected in keyword.chars() {
            if self.peek() != Some(expected) {
                self.position = start;
                return false;
            }
            self.position += 1;
        }
        if self
            .peek()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
        {
            self.position = start;
            return false;
        }
        true
    }

    fn match_phrase(&mut self, phrase: &[&str]) -> bool {
        self.skip_whitespace();
        let start = self.position;
        for word in phrase {
            if !self.eat_keyword(word) {
                self.position = start;
                return false;
            }
        }
        true
    }

    /// True when the next two non-space characters are `**` (so the
    /// multiplication level must not consume a single `*`).
    fn peek_double_star(&mut self) -> bool {
        self.skip_whitespace();
        self.peek() == Some('*') && self.peek_at(1) == Some('*')
    }

    fn parse_or(&mut self) -> EvalResult {
        let mut left = self.parse_and()?;
        while self.eat_keyword("or") {
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_and() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let selected = if value::truthy(left) { left } else { right };
            crate::heap::release_roots(roots);
            left = selected;
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> EvalResult {
        let mut left = self.parse_not()?;
        while self.eat_keyword("and") {
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_not() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let selected = if value::truthy(left) { right } else { left };
            crate::heap::release_roots(roots);
            left = selected;
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> EvalResult {
        if self.eat_keyword("not") {
            let operand = self.parse_not()?;
            return self.apply_unary(UnOp::Not, operand);
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> EvalResult {
        let mut left = self.parse_bitor()?;
        let mut compared = false;
        loop {
            let op = if self.match_phrase(&["is", "not"]) {
                Some(BinOp::IsNot)
            } else if self.eat_keyword("is") {
                Some(BinOp::Is)
            } else if self.match_phrase(&["not", "in"]) {
                Some(BinOp::NotIn)
            } else if self.eat_keyword("in") {
                Some(BinOp::In)
            } else if self.match_symbol("==") {
                Some(BinOp::Eq)
            } else if self.match_symbol("!=") {
                Some(BinOp::Ne)
            } else if self.match_symbol("<=") {
                Some(BinOp::Le)
            } else if self.match_symbol(">=") {
                Some(BinOp::Ge)
            } else if self.match_symbol("<") {
                Some(BinOp::Lt)
            } else if self.match_symbol(">") {
                Some(BinOp::Gt)
            } else {
                None
            };
            let Some(op) = op else { break };
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_bitor() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(op.code(), left, right);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            compared = true;
            // Chained comparisons compare the previous right operand next.
            // Python evaluates until the first false result.
            left = right;
            if !value::truthy(result) {
                return Ok(value::FALSE);
            }
        }
        if compared {
            Ok(value::TRUE)
        } else {
            Ok(left)
        }
    }

    fn parse_bitor(&mut self) -> EvalResult {
        let mut left = self.parse_bitxor()?;
        while self.match_symbol("|") {
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_bitxor() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(BinOp::BitOr.code(), left, right);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            left = result;
        }
        Ok(left)
    }

    fn parse_bitxor(&mut self) -> EvalResult {
        let mut left = self.parse_bitand()?;
        while self.match_symbol("^") {
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_bitand() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(BinOp::BitXor.code(), left, right);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            left = result;
        }
        Ok(left)
    }

    fn parse_bitand(&mut self) -> EvalResult {
        let mut left = self.parse_shift()?;
        while self.match_symbol("&") {
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_shift() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(BinOp::BitAnd.code(), left, right);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            left = result;
        }
        Ok(left)
    }

    fn parse_shift(&mut self) -> EvalResult {
        let mut left = self.parse_additive()?;
        loop {
            let op = if self.match_symbol("<<") {
                Some(BinOp::Shl)
            } else if self.match_symbol(">>") {
                Some(BinOp::Shr)
            } else {
                None
            };
            let Some(op) = op else { break };
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_additive() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(op.code(), left, right);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            left = result;
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> EvalResult {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = if self.match_symbol("+") {
                Some(BinOp::Add)
            } else if self.match_symbol("-") {
                Some(BinOp::Sub)
            } else {
                None
            };
            let Some(op) = op else { break };
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_multiplicative() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(op.code(), left, right);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            left = result;
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> EvalResult {
        let mut left = self.parse_factor()?;
        loop {
            if self.peek_double_star() {
                break;
            }
            let op = if self.match_symbol("//") {
                Some(BinOp::FloorDiv)
            } else if self.match_symbol("*") {
                Some(BinOp::Mul)
            } else if self.match_symbol("/") {
                Some(BinOp::Div)
            } else if self.match_symbol("%") {
                Some(BinOp::Mod)
            } else {
                None
            };
            let Some(op) = op else { break };
            let roots = crate::heap::root_values(&[left]);
            let right = match self.parse_factor() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(op.code(), left, right);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            left = result;
        }
        Ok(left)
    }

    fn parse_factor(&mut self) -> EvalResult {
        if self.match_symbol("+") {
            let operand = self.parse_factor()?;
            return self.apply_unary(UnOp::Pos, operand);
        }
        if self.match_symbol("-") {
            let operand = self.parse_factor()?;
            return self.apply_unary(UnOp::Neg, operand);
        }
        if self.match_symbol("~") {
            let operand = self.parse_factor()?;
            return self.apply_unary(UnOp::Invert, operand);
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> EvalResult {
        let base = self.parse_postfix()?;
        if self.match_symbol("**") {
            let roots = crate::heap::root_values(&[base]);
            let exponent = match self.parse_factor() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            let result = ops::binop(BinOp::Pow.code(), base, exponent);
            crate::heap::release_roots(roots);
            if exc::pending() {
                return Err(EvalError::Pending);
            }
            return Ok(result);
        }
        Ok(base)
    }

    fn parse_postfix(&mut self) -> EvalResult {
        let mut value = self.parse_atom()?;
        loop {
            if self.match_symbol(".") {
                let Some(name) = self.parse_identifier() else {
                    return Err(EvalError::Syntax);
                };
                let roots = crate::heap::root_values(&[value]);
                let attribute = methods::getattr(value, name.as_ptr(), name.len());
                crate::heap::release_roots(roots);
                if exc::pending() {
                    return Err(EvalError::Pending);
                }
                value = attribute;
                continue;
            }
            if self.match_symbol("[") {
                let roots = crate::heap::root_values(&[value]);
                let index = match self.parse_or() {
                    Ok(index) => index,
                    Err(error) => {
                        crate::heap::release_roots(roots);
                        return Err(error);
                    }
                };
                if !self.match_symbol("]") {
                    crate::heap::release_roots(roots);
                    return Err(EvalError::Syntax);
                }
                let roots = crate::heap::root_values(&[index]);
                let item = container::subscript(value, index);
                crate::heap::release_roots(roots);
                if exc::pending() {
                    return Err(EvalError::Pending);
                }
                value = item;
                continue;
            }
            if self.match_symbol("(") {
                // A runtime call would need the full call protocol; annotation
                // evaluation does not rely on it, so report it as unsupported
                // instead of executing only part of the expression.
                return Err(EvalError::Unsupported);
            }
            break;
        }
        Ok(value)
    }

    fn parse_atom(&mut self) -> EvalResult {
        self.skip_whitespace();
        match self.peek() {
            None => Err(EvalError::Syntax),
            Some('(') => self.parse_parenthesized(),
            Some('[') => self.parse_list(),
            Some('{') => self.parse_braces(),
            Some('"' | '\'') => self.parse_string(),
            Some(ch) if ch.is_ascii_digit() || ch == '.' => self.parse_number(),
            Some(ch) if ch == '_' || ch.is_alphabetic() => self.parse_name_atom(),
            Some(_) => Err(EvalError::Syntax),
        }
    }

    fn parse_parenthesized(&mut self) -> EvalResult {
        self.match_symbol("(");
        if self.match_symbol(")") {
            return Ok(value::tuple_new(Vec::new()));
        }
        let first = self.parse_or()?;
        if !self.match_symbol(",") {
            if !self.match_symbol(")") {
                return Err(EvalError::Syntax);
            }
            return Ok(first);
        }
        let roots = crate::heap::root_values(&[first]);
        let mut items = vec![first];
        loop {
            if self.match_symbol(")") {
                break;
            }
            let item = match self.parse_or() {
                Ok(item) => item,
                Err(error) => {
                    crate::heap::release_roots(roots);
                    return Err(error);
                }
            };
            crate::heap::root_values(&[item]);
            items.push(item);
            if self.match_symbol(",") {
                continue;
            }
            if !self.match_symbol(")") {
                crate::heap::release_roots(roots);
                return Err(EvalError::Syntax);
            }
            break;
        }
        let tuple = value::tuple_new(items);
        crate::heap::release_roots(roots);
        Ok(tuple)
    }

    fn parse_list(&mut self) -> EvalResult {
        self.match_symbol("[");
        let mark = crate::heap::root_values(&[]);
        let mut items = Vec::new();
        loop {
            if self.match_symbol("]") {
                break;
            }
            let item = match self.parse_or() {
                Ok(item) => item,
                Err(error) => {
                    crate::heap::release_roots(mark);
                    return Err(error);
                }
            };
            crate::heap::root_values(&[item]);
            items.push(item);
            if self.match_symbol(",") {
                continue;
            }
            if !self.match_symbol("]") {
                crate::heap::release_roots(mark);
                return Err(EvalError::Syntax);
            }
            break;
        }
        let list = value::list_new(items);
        crate::heap::release_roots(mark);
        Ok(list)
    }

    fn parse_braces(&mut self) -> EvalResult {
        self.match_symbol("{");
        if self.match_symbol("}") {
            return Ok(value::dict_new(Vec::new()));
        }
        let mark = crate::heap::root_values(&[]);
        let first = match self.parse_or() {
            Ok(value) => value,
            Err(error) => {
                crate::heap::release_roots(mark);
                return Err(error);
            }
        };
        // Park the first element while the rest of the literal is parsed.
        crate::heap::root_values(&[first]);
        if self.match_symbol(":") {
            let mut pairs = Vec::new();
            let value = match self.parse_or() {
                Ok(value) => value,
                Err(error) => {
                    crate::heap::release_roots(mark);
                    return Err(error);
                }
            };
            crate::heap::root_values(&[value]);
            pairs.push((first, value));
            loop {
                if self.match_symbol("}") {
                    break;
                }
                if !self.match_symbol(",") {
                    crate::heap::release_roots(mark);
                    return Err(EvalError::Syntax);
                }
                if self.match_symbol("}") {
                    break;
                }
                let key = match self.parse_or() {
                    Ok(key) => key,
                    Err(error) => {
                        crate::heap::release_roots(mark);
                        return Err(error);
                    }
                };
                if !self.match_symbol(":") {
                    crate::heap::release_roots(mark);
                    return Err(EvalError::Syntax);
                }
                let value = match self.parse_or() {
                    Ok(value) => value,
                    Err(error) => {
                        crate::heap::release_roots(mark);
                        return Err(error);
                    }
                };
                crate::heap::root_values(&[key, value]);
                pairs.push((key, value));
            }
            let dict = value::dict_new(pairs);
            crate::heap::release_roots(mark);
            return Ok(dict);
        }
        let mut items = vec![first];
        loop {
            if self.match_symbol("}") {
                break;
            }
            if !self.match_symbol(",") {
                crate::heap::release_roots(mark);
                return Err(EvalError::Syntax);
            }
            if self.match_symbol("}") {
                break;
            }
            let item = match self.parse_or() {
                Ok(item) => item,
                Err(error) => {
                    crate::heap::release_roots(mark);
                    return Err(error);
                }
            };
            crate::heap::root_values(&[item]);
            items.push(item);
        }
        let set = value::set_new(items);
        crate::heap::release_roots(mark);
        Ok(set)
    }

    fn parse_string(&mut self) -> EvalResult {
        self.skip_whitespace();
        let start = self.position;
        let Some(quote) = self.peek() else {
            return Err(EvalError::Syntax);
        };
        self.position += 1;
        loop {
            match self.peek() {
                None => return Err(EvalError::Syntax),
                Some('\\') => {
                    self.position += 1;
                    if self.peek().is_none() {
                        return Err(EvalError::Syntax);
                    }
                    self.position += 1;
                }
                Some(ch) if ch == quote => {
                    self.position += 1;
                    break;
                }
                Some(_) => self.position += 1,
            }
        }
        let literal: String = self.chars[start..self.position].iter().collect();
        let source = value::str_alloc(literal);
        let roots = crate::heap::root_values(&[source]);
        let parsed = modules::ast::call("literal_eval", &[source]);
        let failed = exc::pending();
        if failed {
            exc::clear();
        }
        crate::heap::release_roots(roots);
        if failed {
            return Err(EvalError::Syntax);
        }
        Ok(parsed)
    }

    fn parse_number(&mut self) -> EvalResult {
        self.skip_whitespace();
        let start = self.position;
        let hexadecimal = self.peek() == Some('0') && matches!(self.peek_at(1), Some('x' | 'X'))
            || self.peek() == Some('0') && matches!(self.peek_at(1), Some('o' | 'O'))
            || self.peek() == Some('0') && matches!(self.peek_at(1), Some('b' | 'B'));
        if hexadecimal {
            self.position += 2;
            while self
                .peek()
                .is_some_and(|ch| ch.is_ascii_hexdigit() || ch == '_')
            {
                self.position += 1;
            }
        } else {
            let mut previous = '\0';
            while let Some(ch) = self.peek() {
                let digit = ch.is_ascii_digit() || ch == '_' || ch == '.';
                let exponent = matches!(ch, 'e' | 'E');
                let exponent_sign = matches!(ch, '+' | '-') && matches!(previous, 'e' | 'E');
                let radix_marker =
                    matches!(ch, 'x' | 'X' | 'o' | 'O' | 'b' | 'B') && previous == '0';
                if !(digit || exponent || exponent_sign || radix_marker) {
                    break;
                }
                previous = ch;
                self.position += 1;
            }
        }
        let text: String = self.chars[start..self.position]
            .iter()
            .filter(|ch| **ch != '_')
            .collect();
        if text.is_empty() {
            return Err(EvalError::Syntax);
        }
        let lower = text.to_ascii_lowercase();
        if let Some(digits) = lower.strip_prefix("0x") {
            return parse_integer(digits, 16);
        }
        if let Some(digits) = lower.strip_prefix("0o") {
            return parse_integer(digits, 8);
        }
        if let Some(digits) = lower.strip_prefix("0b") {
            return parse_integer(digits, 2);
        }
        if text.contains('.') || text.contains('e') || text.contains('E') {
            return text
                .parse::<f64>()
                .map(value::float_new)
                .map_err(|_| EvalError::Syntax);
        }
        if let Ok(integer) = text.parse::<i64>() {
            return Ok(ops::int_result(integer));
        }
        match BigInt::parse_bytes(text.as_bytes(), 10) {
            Some(integer) => Ok(value::bigint_new(integer)),
            None => Err(EvalError::Syntax),
        }
    }

    fn parse_name_atom(&mut self) -> EvalResult {
        let Some(name) = self.parse_identifier() else {
            return Err(EvalError::Syntax);
        };
        match name.as_str() {
            "True" => Ok(value::TRUE),
            "False" => Ok(value::FALSE),
            "None" => Ok(NONE),
            "and" | "or" | "not" | "in" | "is" => Err(EvalError::Syntax),
            _ => self.lookup_name(&name),
        }
    }

    fn parse_identifier(&mut self) -> Option<String> {
        self.skip_whitespace();
        let start = self.position;
        let first = self.peek()?;
        if first != '_' && !first.is_alphabetic() {
            return None;
        }
        self.position += 1;
        while self
            .peek()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
        {
            self.position += 1;
        }
        Some(self.chars[start..self.position].iter().collect())
    }

    fn lookup_name(&mut self, name: &str) -> EvalResult {
        for namespace in [self.local_ns, self.global_ns] {
            if namespace == NONE {
                continue;
            }
            if let Some(value) = namespace_get(namespace, name) {
                return Ok(value);
            }
        }
        let value = modules::module_get_by_name("builtins", name);
        if exc::pending() {
            if exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
                exc::clear();
                return Err(EvalError::Name(name.to_string()));
            }
            return Err(EvalError::Pending);
        }
        Ok(value)
    }

    fn apply_unary(&mut self, op: UnOp, operand: i64) -> EvalResult {
        let roots = crate::heap::root_values(&[operand]);
        let result = ops::unop(op.code(), operand);
        crate::heap::release_roots(roots);
        if exc::pending() {
            return Err(EvalError::Pending);
        }
        Ok(result)
    }
}

/// Parses a non-decimal integer literal, promoting out-of-range values to the
/// runtime `BigInt` kind instead of failing.
fn parse_integer(digits: &str, radix: u32) -> EvalResult {
    if let Ok(integer) = i64::from_str_radix(digits, radix) {
        return Ok(ops::int_result(integer));
    }
    match BigInt::parse_bytes(digits.as_bytes(), radix) {
        Some(integer) => Ok(value::bigint_new(integer)),
        None => Err(EvalError::Syntax),
    }
}

/// Parsed form of the single generated function definition `exec` accepts.
struct ExecSource {
    name: String,
    param: String,
    /// Second positional-only parameter for the `raise_from` shape.
    second: Option<String>,
    check: value::ExecCheck,
}

/// `exec(source[, globals[, locals]][, *, closure])`.
///
/// Hydro has no runtime statement compiler. The one generated source shape the
/// standard library builds at runtime is the pair of factories in
/// `typing_inspection`: a single function definition whose body returns an
/// identity or `isinstance` check against a cached typing object. That shape is
/// compiled into a [`FunctionBody::Exec`] value and installed in the locals
/// mapping (or in globals when locals is omitted). Every other statement
/// raises a `NotImplementedError` naming the rejected construct instead of
/// silently doing nothing.
fn exec_builtin(args: &[i64]) -> i64 {
    compile_runtime::builtin_exec(args)
}

/// Parses the bounded `exec` grammar.
///
/// Accepted shape, ignoring surrounding whitespace:
///
/// ```text
/// def NAME(PARAM: ANNOTATION, /) -> ANNOTATION:
///     return EXPR
/// ```
///
/// where `EXPR` is one of `PARAM is NAME`, `PARAM is NAME or PARAM is NAME`,
/// `isinstance(PARAM, NAME)` or `False`. Annotations may name anything; they
/// are validated only enough to find the end of the header. Every rejection
/// returns a description of the unsupported construct.
fn parse_exec_source(source: &str) -> Result<ExecSource, String> {
    let text = source.trim();
    if text.is_empty() {
        return Err("an empty source string".to_string());
    }
    let rest = text
        .strip_prefix("def")
        .ok_or_else(|| "a source that is not a single 'def' statement".to_string())?;
    if !rest.starts_with(char::is_whitespace) {
        return Err("a source that is not a single 'def' statement".to_string());
    }
    let rest = rest.trim_start();
    let name_len = rest
        .find(|ch: char| !(ch == '_' || ch.is_alphanumeric()))
        .unwrap_or(rest.len());
    let name = &rest[..name_len];
    if !is_exec_identifier(name) {
        return Err("a function definition without a valid name".to_string());
    }
    let after_name = rest[name_len..].trim_start();
    let Some(after_open) = after_name.strip_prefix('(') else {
        return Err("a function header without a parameter list".to_string());
    };
    let Some(close) = exec_closing_paren(after_open) else {
        return Err("a function header without a closing ')'".to_string());
    };
    let after_params = after_open[close + 1..].trim_start();
    let colon = exec_header_colon(after_params)?;
    let body = after_params[colon + 1..].trim();
    if body.is_empty() {
        return Err("a function definition without a body".to_string());
    }
    // `six.raise_from` (installed through `exec` on Python 3) is the one
    // multi-statement shape the standard library generates. Recognise the
    // exact `raise value from from_value` statement and keep the rest of the
    // bounded grammar unchanged.
    let normalized_body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized_body.contains("raise value from from_value") {
        let parameters = after_open[..close].trim();
        let mut parts = parameters.split(',').map(str::trim);
        let (Some(value), Some(cause), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err("a function body with a raise statement".to_string());
        };
        if !is_exec_identifier(value) || !is_exec_identifier(cause) {
            return Err("a function body with a raise statement".to_string());
        }
        return Ok(ExecSource {
            name: name.to_string(),
            param: value.to_string(),
            second: Some(cause.to_string()),
            check: value::ExecCheck::RaiseFrom,
        });
    }
    let param = parse_exec_parameter(&after_open[..close])?;
    if body.chars().any(|ch| matches!(ch, '\n' | '\r')) {
        return Err("a function body with more than one statement".to_string());
    }
    let Some(expression) = body.strip_prefix("return") else {
        return Err("a function body that is not a single 'return' statement".to_string());
    };
    if !expression.starts_with(' ') && !expression.starts_with('\t') {
        return Err("a function body that is not a single 'return' statement".to_string());
    }
    let expression = expression.trim();
    if expression.is_empty() {
        return Err("a 'return' statement without an expression".to_string());
    }
    if expression.contains(';') {
        return Err("a function body with more than one statement".to_string());
    }
    let check = parse_exec_check(expression, &param)?;
    Ok(ExecSource {
        name: name.to_string(),
        param,
        second: None,
        check,
    })
}

/// Parses `PARAM: ANNOTATION, /` (the comma and `/` are mandatory).
fn parse_exec_parameter(text: &str) -> Result<String, String> {
    let text = text.trim();
    let Some(before_slash) = text.strip_suffix('/') else {
        return Err("a parameter list without the positional-only '/' marker".to_string());
    };
    let before_slash = before_slash.trim_end();
    let Some(parameter) = before_slash.strip_suffix(',') else {
        return Err("a positional-only parameter without the separating comma".to_string());
    };
    let parameter = parameter.trim_end();
    if parameter.is_empty() {
        return Err("a function definition without a parameter".to_string());
    }
    if exec_find_top_level(parameter, ',').is_some() {
        return Err("a function definition with more than one parameter".to_string());
    }
    let (name, annotation) = match parameter.split_once(':') {
        Some((name, annotation)) => (name.trim(), Some(annotation.trim())),
        None => (parameter, None),
    };
    if !is_exec_identifier(name) {
        return Err("a parameter that is not a single positional-only name".to_string());
    }
    if annotation.is_some_and(str::is_empty) {
        return Err("a parameter with an empty annotation".to_string());
    }
    Ok(name.to_string())
}

/// Parses the return expression forms `typing_inspection` generates.
fn parse_exec_check(expression: &str, param: &str) -> Result<value::ExecCheck, String> {
    let normalized = expression.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized == "False" {
        return Ok(value::ExecCheck::AlwaysFalse);
    }
    if let Some(arguments) = normalized
        .strip_prefix("isinstance(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let Some((value_text, target_text)) = arguments.split_once(',') else {
            return Err(format!("the return expression '{normalized}'"));
        };
        let value_text = value_text.trim();
        let target_text = target_text.trim();
        if value_text != param
            || !is_exec_identifier(target_text)
            || exec_find_top_level(target_text, ',').is_some()
        {
            return Err(format!("the return expression '{normalized}'"));
        }
        return Ok(value::ExecCheck::IsInstance {
            name: target_text.to_string(),
        });
    }
    let parts: Vec<&str> = normalized.split(" or ").collect();
    match parts.as_slice() {
        [single] => Ok(value::ExecCheck::Identity {
            name: parse_exec_identity(single, param, &normalized)?,
        }),
        [first, second] => Ok(value::ExecCheck::IdentityEither {
            first: parse_exec_identity(first, param, &normalized)?,
            second: parse_exec_identity(second, param, &normalized)?,
        }),
        _ => Err(format!("the return expression '{normalized}'")),
    }
}

/// Parses `PARAM is NAME` and returns `NAME`.
fn parse_exec_identity(text: &str, param: &str, expression: &str) -> Result<String, String> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    match parts.as_slice() {
        [left, "is", right] if *left == param && is_exec_identifier(right) => {
            Ok((*right).to_string())
        }
        _ => Err(format!("the return expression '{expression}'")),
    }
}

/// Whether `text` is a Python identifier: a letter or `_` followed by
/// letters, digits or `_`.
fn is_exec_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first != '_' && !first.is_alphabetic() {
        return false;
    }
    chars.all(|ch| ch == '_' || ch.is_alphanumeric())
}

/// Index of the `)` that closes the parameter list, ignoring parentheses and
/// brackets inside annotations (including those inside string literals).
fn exec_closing_paren(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' if depth == 0 => return Some(index),
            ')' => depth -= 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

/// Finds the first `target` at bracket depth zero, outside string literals.
fn exec_find_top_level(text: &str, target: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if ch == target && depth == 0 => return Some(index),
            _ => {}
        }
    }
    None
}

/// Index of the `:` that ends the function header.
fn exec_header_colon(text: &str) -> Result<usize, String> {
    let has_newline = |text: &str| text.chars().any(|ch| matches!(ch, '\n' | '\r'));
    match exec_find_top_level(text, ':') {
        Some(index) => {
            if has_newline(&text[..index]) {
                Err("a function header spanning more than one line".to_string())
            } else {
                Ok(index)
            }
        }
        None => {
            if has_newline(text) {
                Err("a function header spanning more than one line".to_string())
            } else {
                Err("a function header without a trailing ':'".to_string())
            }
        }
    }
}

/// `compile(...)`: no bytecode compiler exists, so fail loudly.
fn compile_builtin(args: &[i64]) -> i64 {
    compile_runtime::builtin_compile(args)
}

/// Internal: build a class from a runtime namespace dict (see
/// [`Builtin::ClassFromNamespace`]).
///
/// Function values become normal methods (so `Cls.method` is unbound and
/// `instance.method()` binds `self`); every other namespace entry — including
/// `classmethod`/`staticmethod`/`property` descriptor objects — becomes a class
/// attribute, which the attribute protocols already bind correctly.
fn class_from_namespace(name: i64, bases: i64, metaclass: i64, namespace: i64) -> i64 {
    let Some(name_text) = value::as_str(name) else {
        return exc::raise_with_message(TYPE_ERROR, "class name must be a str");
    };
    let name_text = name_text.to_string();
    let Some(base_values) = value::as_tuple(bases) else {
        return exc::raise_with_message(TYPE_ERROR, "class bases must be a tuple");
    };
    let base_values: Vec<i64> = base_values
        .iter()
        .copied()
        .filter(|base| *base != NONE)
        .collect();
    let Some(entries) = value::as_dict(namespace) else {
        return exc::raise_with_message(TYPE_ERROR, "class namespace must be a dict");
    };
    let entries = entries.to_vec();
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::new();
    let mut attrs: Vec<(String, i64)> = Vec::new();
    for (key, item) in entries {
        let Some(attr) = value::as_str(key) else {
            return exc::raise_with_message(TYPE_ERROR, "class namespace keys must be strings");
        };
        // Class-header keywords arrive as `\0class_kw:`-prefixed namespace
        // entries. They are never methods even when their value is callable;
        // `class_new_multi` splits them back out of the attrs table.
        // A bound method is not a descriptor: it keeps its own receiver when
        // read through an instance (`ThreadPoolExecutor._counter =
        // itertools.count().__next__`).
        let plain_function = value::is_python_function(item)
            && !matches!(
                value::as_function(item).map(|function| &function.body),
                Some(value::FunctionBody::BoundMethod { .. })
            );
        if !attr.starts_with('\0') && plain_function {
            methods.push((attr.to_string(), item, MethodKind::Normal));
        } else {
            attrs.push((attr.to_string(), item));
        }
    }
    value::class_new_multi(name_text, base_values, metaclass, methods, attrs)
}

/// Internal: `globals()[name] = value` writes the binding into the module's
/// runtime global store (see [`Builtin::GlobalSetDynamic`]).
fn dynamic_global_set(module: i64, name: i64, item: i64) -> i64 {
    let (Some(module), Some(name)) = (value::as_str(module), value::as_str(name)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "globals() item assignment requires a string key",
        );
    };
    globals::set(module, name, item);
    NONE
}

/// Shared `getattr(obj, name)` lookup used by the 2- and 3-argument forms.
fn getattr_builtin(object: i64, name: i64) -> i64 {
    let Some(name) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "attribute name must be string, not '{}'",
                value::type_name(name)
            ),
        );
    };
    // Fiber protocol methods (`gen.close`, `coro.throw`, `agen.asend`, ...)
    // are native method descriptors in CPython, so they must be visible to
    // `getattr`/`hasattr` even though the direct `receiver.method()` form is
    // dispatched by the call path. Data attributes (`gi_frame`, ...) are
    // resolved by the regular lookup below.
    if let Some(attribute) = crate::fiber::protocol_attr(object, name) {
        return attribute;
    }
    // `methods::getattr` dispatches module values (including compiled
    // extensions), the exception attribute surface (`args`, `__cause__`, ...)
    // and every other receiver through a single lookup path.
    methods::getattr(object, name.as_ptr(), name.len())
}

/// Whether `overridden` is the native function value of `builtin` itself.
#[inline]
fn builtin_override_is_same(overridden: i64, builtin: Builtin) -> bool {
    value::as_function(overridden).is_some_and(|function| {
        matches!(&function.body, FunctionBody::Builtin(inner) if *inner == builtin)
            || matches!(
                &function.body,
                FunctionBody::Native { module: "builtins", name }
                    if *name == builtin.name()
            )
    })
}

/// Dispatches a `builtins.<builtin>` override stored through module attribute
/// assignment, matching [`call_builtin`]'s precedence. `None` means the native
/// implementation must run (no override, or the override is its own value).
#[inline]
fn builtin_override_call(builtin: Builtin, args: &[i64]) -> Option<i64> {
    let overridden = globals::attribute_override("builtins", builtin.name())?;
    if builtin_override_is_same(overridden, builtin) {
        return None;
    }
    let argv = if args.is_empty() {
        std::ptr::null()
    } else {
        args.as_ptr()
    };
    let roots = crate::heap::root_values(args);
    let result = call(overridden, args.len(), argv);
    crate::heap::release_roots(roots);
    Some(result)
}

/// Returns the overriding value of an attribute-only `builtins` name, or
/// `None` when the native implementation must run (no override, or the value
/// is the name's own native function).
#[inline]
fn builtin_override_target(name: &str, builtin: Option<Builtin>) -> Option<i64> {
    let overridden = globals::attribute_override("builtins", name)?;
    let same = match builtin {
        Some(builtin) => builtin_override_is_same(overridden, builtin),
        None => value::as_function(overridden).is_some_and(|function| {
            matches!(
                &function.body,
                FunctionBody::Native { module: "builtins", name: bound } if *bound == name
            )
        }),
    };
    (!same).then_some(overridden)
}

/// Builds the `str` argument value for an attribute name handed to the runtime
/// as raw bytes (constant folded names and direct `hasattr`/`getattr` lowers).
fn name_value_from_bytes(name: *const u8, name_len: usize) -> i64 {
    let bytes = if name.is_null() || name_len == 0 || name_len > isize::MAX as usize {
        &[][..]
    } else {
        // SAFETY: ABI contract: `name..name+name_len` is readable; length
        // checked above.
        unsafe { std::slice::from_raw_parts(name, name_len) }
    };
    value::str_from_bytes(bytes)
}

/// `getattr(object, name[, default])` after the name was validated as `str`.
#[inline]
fn getattr_by_name(object: i64, name: &str, default: i64, has_default: bool) -> i64 {
    // `methods::getattr` resolves fiber protocol attributes and every other
    // receiver shape through the same lookup (`getattr_named`).
    if has_default {
        methods::getattr_with_default(object, name.as_ptr(), name.len(), default)
    } else {
        methods::getattr(object, name.as_ptr(), name.len())
    }
}

/// Direct guarded entry for `getattr(object, name_bytes, default?)`.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn direct_getattr_bytes(
    object: i64,
    name: *const u8,
    name_len: usize,
    default: i64,
    has_default: bool,
) -> i64 {
    if let Some(overridden) = builtin_override_target("getattr", Some(Builtin::Getattr)) {
        let name_value = name_value_from_bytes(name, name_len);
        let roots = crate::heap::root_values(&[object, name_value, default]);
        let result = if has_default {
            let args = [object, name_value, default];
            call(overridden, 3, args.as_ptr())
        } else {
            let args = [object, name_value];
            call(overridden, 2, args.as_ptr())
        };
        crate::heap::release_roots(roots);
        return result;
    }
    if has_default {
        methods::getattr_with_default(object, name, name_len, default)
    } else {
        methods::getattr(object, name, name_len)
    }
}

/// Direct guarded entry for `getattr(object, name_value, default?)`.
pub(crate) fn direct_getattr(object: i64, name: i64, default: i64, has_default: bool) -> i64 {
    if let Some(overridden) = builtin_override_target("getattr", Some(Builtin::Getattr)) {
        return if has_default {
            builtin_override_call_value(overridden, &[object, name, default])
        } else {
            builtin_override_call_value(overridden, &[object, name])
        };
    }
    let Some(attr) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "attribute name must be string, not '{}'",
                value::type_name(name)
            ),
        );
    };
    getattr_by_name(object, attr, default, has_default)
}

/// Invokes an override, rooting its operands across the callback.
#[inline]
fn builtin_override_call_value(overridden: i64, args: &[i64]) -> i64 {
    let argv = if args.is_empty() {
        std::ptr::null()
    } else {
        args.as_ptr()
    };
    let roots = crate::heap::root_values(args);
    let result = call(overridden, args.len(), argv);
    crate::heap::release_roots(roots);
    result
}

/// Direct guarded entry for `hasattr(object, name_bytes)`.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn direct_hasattr_bytes(object: i64, name: *const u8, name_len: usize) -> i64 {
    if let Some(overridden) = builtin_override_target("hasattr", Some(Builtin::Hasattr)) {
        let name_value = name_value_from_bytes(name, name_len);
        let roots = crate::heap::root_values(&[object, name_value]);
        let args = [object, name_value];
        let result = call(overridden, 2, args.as_ptr());
        crate::heap::release_roots(roots);
        return result;
    }
    methods::hasattr(object, name, name_len)
}

/// Direct guarded entry for `hasattr(object, name_value)`.
pub(crate) fn direct_hasattr(object: i64, name: i64) -> i64 {
    if let Some(overridden) = builtin_override_target("hasattr", Some(Builtin::Hasattr)) {
        return builtin_override_call_value(overridden, &[object, name]);
    }
    let Some(attr) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "attribute name must be string, not '{}'",
                value::type_name(name)
            ),
        );
    };
    methods::hasattr(object, attr.as_ptr(), attr.len())
}

/// Direct guarded entry for `setattr(object, name_bytes, value)`.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn direct_setattr_bytes(
    object: i64,
    name: *const u8,
    name_len: usize,
    new_value: i64,
) -> i64 {
    if let Some(overridden) = builtin_override_target("setattr", None) {
        let name_value = name_value_from_bytes(name, name_len);
        let roots = crate::heap::root_values(&[object, name_value, new_value]);
        let args = [object, name_value, new_value];
        let result = call(overridden, 3, args.as_ptr());
        crate::heap::release_roots(roots);
        return result;
    }
    methods::setattr(object, name, name_len, new_value)
}

/// Direct guarded entry for `setattr(object, name_value, value)`.
pub(crate) fn direct_setattr(object: i64, name: i64, new_value: i64) -> i64 {
    if let Some(overridden) = builtin_override_target("setattr", None) {
        return builtin_override_call_value(overridden, &[object, name, new_value]);
    }
    let Some(attr) = value::as_str(name) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "attribute name must be string, not '{}'",
                value::type_name(name)
            ),
        );
    };
    methods::setattr(object, attr.as_ptr(), attr.len(), new_value)
}

/// Direct guarded entry for `len(value)`.
#[inline]
pub(crate) fn direct_len(value: i64) -> i64 {
    if let Some(result) = builtin_override_call(Builtin::Len, &[value]) {
        return result;
    }
    len(value)
}

/// Direct guarded entry for `isinstance(value, target)`.
#[inline]
pub(crate) fn direct_isinstance(value: i64, target: i64) -> i64 {
    if let Some(result) = builtin_override_call(Builtin::Isinstance, &[value, target]) {
        return result;
    }
    isinstance(value, target)
}

/// Direct guarded entry for `issubclass(subclass, class)`.
#[inline]
pub(crate) fn direct_issubclass(subclass: i64, class: i64) -> i64 {
    if let Some(result) = builtin_override_call(Builtin::Issubclass, &[subclass, class]) {
        return result;
    }
    issubclass(subclass, class)
}

/// Direct guarded entry for `callable(value)`.
#[inline]
pub(crate) fn direct_callable(value: i64) -> i64 {
    if let Some(result) = builtin_override_call(Builtin::Callable, &[value]) {
        return result;
    }
    callable(value)
}

fn builtin_arity_error(name: &str, expected: &str, argc: usize) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!("{name}() takes {expected} argument(s) ({argc} given)"),
    )
}

/// Calls a builtin referenced as a first-class value (`f = int; f("42")`).
///
/// Arity and semantics match the direct builtin calls lowered by codegen:
/// `print` is variadic, `str` takes zero to three
/// (the `str(bytes, encoding[, errors])` decoding form), `repr`/`int`/`float`/`abs`/`len` take one
/// `set`/`list`/`dict` accept zero or one, `sum`/`enumerate` one or two,
/// `range` one to three, `bytes` zero to two, `map`/`filter` exactly two,
/// `iter` one or two, `next` one or two, `max`/`min` at least one (their
/// final argument is the key slot), `sorted` one to three
/// `(iterable, key, reverse)`, `round` one or two, `format` two (or
/// three for the internal conversion flag), `isinstance` and `issubclass`
/// exactly two, `all` exactly one, `ord`/`chr`/`hex`/`bin`/`oct` exactly one,
/// `divmod` exactly two, `callable` exactly one, `id` exactly one, the
/// internal dict merge exactly two and `__import__` one to five (the five-slot
/// vector `name, globals, locals, fromlist, level`).
pub(crate) fn call_builtin(builtin: Builtin, argc: usize, argv: *const i64) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{}() received {argc} argument(s) without an argument buffer",
                builtin.name()
            ),
        );
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return builtin_arity_error(builtin.name(), "a supported number of", argc);
    }
    // SAFETY: ABI contract: `argv` points at `argc` readable values; length checked above.
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    // A program may rebind a builtin through the module namespace
    // (`unittest.mock.patch("builtins.print")`); direct compiled builtin calls
    // must observe the override.
    if let Some(result) = builtin_override_call(builtin, args) {
        return result;
    }
    match builtin {
        Builtin::Print => print(argc, argv),
        Builtin::Bytes => bytes_build(argc, argv),
        Builtin::ByteArray => bytearray_build(argc, argv),
        Builtin::MemoryView => memoryview_build(argc, argv),
        Builtin::Object => match args {
            [] => value::instance_new(value::object_class()),
            _ => builtin_arity_error("object", "no", argc),
        },
        Builtin::Classmethod => match args {
            [target] => value::classmethod_new(*target),
            _ => builtin_arity_error("classmethod", "exactly one", argc),
        },
        Builtin::Staticmethod => match args {
            [target] => value::staticmethod_new(*target),
            _ => builtin_arity_error("staticmethod", "exactly one", argc),
        },
        // `property([fget[, fset[, fdel[, doc]]]])`. A blank `property()` is a
        // real descriptor whose slots are `None` and which accepts attribute
        // assignment afterwards (`enum` builds redirect descriptors that way).
        // An explicit docstring is stored verbatim; when it is omitted the
        // getter's `__doc__` becomes the property doc (see
        // `value::property_new_with_doc`).
        Builtin::Property => match args {
            [] => value::property_new(NONE, NONE, NONE),
            [getter] => value::property_new(*getter, NONE, NONE),
            [getter, setter] => value::property_new(*getter, *setter, NONE),
            [getter, setter, deleter] => value::property_new(*getter, *setter, *deleter),
            [getter, setter, deleter, doc] => {
                value::property_new_with_doc(*getter, *setter, *deleter, *doc)
            }
            _ => builtin_arity_error("property", "0 to 4", argc),
        },
        Builtin::Zip => zip(argc, argv),
        Builtin::Set => match args {
            [] => container::set_new(0, std::ptr::null()),
            [iterable] => container::set_from(*iterable),
            _ => builtin_arity_error("set", "0 or 1", argc),
        },
        // A frozenset is its own immutable, hashable value: the mutable set's
        // deduplicated contents owned by the native `frozenset` class.
        Builtin::Frozenset => match args {
            [] => container::frozenset_new(0, std::ptr::null()),
            [iterable] => container::frozenset_from(*iterable),
            _ => builtin_arity_error("frozenset", "0 or 1", argc),
        },
        Builtin::Getattr => match args {
            [object, name] => getattr_builtin(*object, *name),
            [object, name, default] => {
                let Some(attr) = value::as_str(*name) else {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "attribute name must be string, not '{}'",
                            value::type_name(*name)
                        ),
                    );
                };
                getattr_by_name(*object, attr, *default, true)
            }
            _ => builtin_arity_error("getattr", "2 or 3", argc),
        },
        Builtin::Range => match args {
            [stop] => range_new(ops::int_result(0), *stop, ops::int_result(1)),
            [start, stop] => range_new(*start, *stop, ops::int_result(1)),
            [start, stop, step] => range_new(*start, *stop, *step),
            [] => exc::raise_with_message(TYPE_ERROR, "range expected at least 1 argument, got 0"),
            _ => exc::raise_with_message(
                TYPE_ERROR,
                &format!("range expected at most 3 arguments, got {argc}"),
            ),
        },
        Builtin::List => match args {
            [] => container::list_new(0, std::ptr::null()),
            [iterable] => list_from(*iterable),
            _ => builtin_arity_error("list", "0 or 1", argc),
        },
        Builtin::Tuple => match args {
            [] => container::tuple_new(0, std::ptr::null()),
            [iterable] => tuple_from(*iterable),
            _ => builtin_arity_error("tuple", "0 or 1", argc),
        },
        Builtin::Hasattr => match args {
            [object, name] => match value::as_str(*name) {
                Some(name) => {
                    if crate::fiber::has_protocol_attr(*object, name) {
                        value::TRUE
                    } else {
                        methods::hasattr(*object, name.as_ptr(), name.len())
                    }
                }
                None => exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "attribute name must be string, not '{}'",
                        value::type_name(*name)
                    ),
                ),
            },
            _ => builtin_arity_error("hasattr", "exactly 2", argc),
        },
        Builtin::Dict => match args {
            [] => value::dict_new(Vec::new()),
            [iterable] => dict_from(*iterable),
            _ => builtin_arity_error("dict", "0 or 1", argc),
        },
        Builtin::Sum => match args {
            [iterable] => sum(*iterable, ops::int_result(0)),
            [iterable, start] => sum(*iterable, *start),
            _ => builtin_arity_error("sum", "1 or 2", argc),
        },
        Builtin::Enumerate => match args {
            [iterable] => enumerate(*iterable, ops::int_result(0)),
            [iterable, start] => enumerate(*iterable, *start),
            _ => builtin_arity_error("enumerate", "1 or 2", argc),
        },
        Builtin::Map => match args {
            [function, iterables @ ..] if !iterables.is_empty() => map_many(*function, iterables),
            _ => builtin_arity_error("map", "at least 2", argc),
        },
        Builtin::Filter => match args {
            [function, iterable] => filter(*function, *iterable),
            _ => builtin_arity_error("filter", "exactly 2", argc),
        },
        Builtin::Iter => match args {
            [obj] => iter::iter_of(*obj),
            [callable, sentinel] => iter::iter_callable(*callable, *sentinel),
            _ => builtin_arity_error("iter", "1 or 2", argc),
        },
        Builtin::Next => match args {
            [obj] => iter::next_value(*obj, NONE, false),
            [obj, default] => iter::next_value(*obj, *default, true),
            _ => builtin_arity_error("next", "1 or 2", argc),
        },
        Builtin::Len => match args {
            [value] => len(*value),
            _ => builtin_arity_error("len", "exactly 1", argc),
        },
        Builtin::Str => match args {
            [] => value::str_alloc(String::new()),
            [value] => to_str(*value),
            [value, encoding] => str_decode(&[*value, *encoding]),
            [value, encoding, errors] => str_decode(&[*value, *encoding, *errors]),
            _ => builtin_arity_error("str", "at most 3", argc),
        },
        Builtin::Repr => match args {
            [value] => to_repr(*value),
            _ => builtin_arity_error("repr", "exactly 1", argc),
        },
        Builtin::Ascii => match args {
            [value] => to_ascii(*value),
            _ => builtin_arity_error("ascii", "exactly 1", argc),
        },
        Builtin::Hash => match args {
            [value] => hash(*value),
            _ => builtin_arity_error("hash", "exactly 1", argc),
        },
        Builtin::Id => match args {
            [value] => id_value(*value),
            _ => builtin_arity_error("id", "exactly 1", argc),
        },
        Builtin::Int => match args {
            [] => ops::int_result(0),
            [value] => to_int(*value),
            [value, base] => to_int_base(*value, *base),
            _ => builtin_arity_error("int", "at most 2", argc),
        },
        Builtin::Float => match args {
            [] => value::float_new(0.0),
            [value] => to_float(*value),
            _ => builtin_arity_error("float", "at most 1", argc),
        },
        Builtin::Abs => match args {
            [value] => abs(*value),
            _ => builtin_arity_error("abs", "exactly 1", argc),
        },
        Builtin::Bool => match args {
            [] => value::FALSE,
            [value] => value::truthy_value(*value),
            _ => builtin_arity_error("bool", "at most 1", argc),
        },
        Builtin::Type => match args {
            [value] => value::type_reference(*value),
            [name, bases, namespace] => type_three_arg(*name, *bases, *namespace),
            _ => type_arity_error(),
        },
        Builtin::Super => match args {
            [class, object] => super_two_arg(*class, *object),
            [class] => super_unbound(*class),
            [] => exc::raise_with_message(RUNTIME_ERROR, "super(): no arguments"),
            // CPython's `super_init` wording (`test_super_argcount` matches
            // "expected at most").
            _ => exc::raise_with_message(
                TYPE_ERROR,
                &format!("super() expected at most 2 arguments, got {argc}"),
            ),
        },
        Builtin::Reversed => match args {
            [value] => reversed(*value),
            _ => builtin_arity_error("reversed", "exactly 1", argc),
        },
        Builtin::Import => {
            if args.len() > 5 {
                return builtin_arity_error("__import__", "1 to 5", argc);
            }
            crate::modules::builtins::import_from_core(args)
        }
        Builtin::Input => match args {
            [] => input_value(None),
            [prompt] => input_value(Some(*prompt)),
            _ => builtin_arity_error("input", "at most 1", argc),
        },
        Builtin::GetIpython => match args {
            [] => get_ipython_value(),
            _ => builtin_arity_error("get_ipython", "exactly 0", argc),
        },
        Builtin::Max => max(argc, argv),
        Builtin::Min => min(argc, argv),
        Builtin::Sorted => sorted(argc, argv),
        Builtin::Round => match args {
            [value] => round_value(*value, NONE),
            [value, ndigits] => round_value(*value, *ndigits),
            _ => builtin_arity_error("round", "1 or 2", argc),
        },
        Builtin::Format => match args {
            // `format(value)` uses the empty format specification; CPython's
            // signature is `format(value, format_spec='')`.
            [value] => format_builtin(*value, crate::value::str_from_bytes(b""), 0),
            [value, spec] => format_builtin(*value, *spec, 0),
            [value, spec, conversion] => match value::as_integer(*conversion) {
                Some(flag @ 0..=3) => format_builtin(*value, *spec, flag as u8),
                _ => exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "format() conversion must be an integer flag, not '{}'",
                        value::type_name(*conversion)
                    ),
                ),
            },
            _ => builtin_arity_error("format", "2 or 3", argc),
        },
        Builtin::Isinstance => match args {
            [object, target] => isinstance(*object, *target),
            _ => builtin_arity_error("isinstance", "exactly 2", argc),
        },
        Builtin::Issubclass => match args {
            [subclass, class] => issubclass(*subclass, *class),
            _ => builtin_arity_error("issubclass", "exactly 2", argc),
        },
        Builtin::All => match args {
            [iterable] => all(*iterable),
            _ => builtin_arity_error("all", "exactly 1", argc),
        },
        Builtin::AnyValue => match args {
            [iterable] => any(*iterable),
            _ => builtin_arity_error("any", "exactly 1", argc),
        },
        Builtin::Ord => match args {
            [value] => ord_value(*value),
            _ => builtin_arity_error("ord", "exactly 1", argc),
        },
        Builtin::Chr => match args {
            [value] => chr_value(*value),
            _ => builtin_arity_error("chr", "exactly 1", argc),
        },
        Builtin::Hex => match args {
            [value] => hex_value(*value),
            _ => builtin_arity_error("hex", "exactly 1", argc),
        },
        Builtin::Bin => match args {
            [value] => bin_value(*value),
            _ => builtin_arity_error("bin", "exactly 1", argc),
        },
        Builtin::Oct => match args {
            [value] => oct_value(*value),
            _ => builtin_arity_error("oct", "exactly 1", argc),
        },
        Builtin::Divmod => match args {
            [a, b] => divmod(*a, *b),
            _ => builtin_arity_error("divmod", "exactly 2", argc),
        },
        Builtin::Callable => match args {
            [value] => callable(*value),
            _ => builtin_arity_error("callable", "exactly 1", argc),
        },
        Builtin::DictMerge => match args {
            [left, right] => dict_merge(*left, *right),
            _ => builtin_arity_error("dict merge", "exactly 2", argc),
        },
        // `globals()` carries the module name as its hidden trailing argument
        // (see the frontend call lowering). A first-class `globals` value has
        // no compiled-in module, so recover the owning module from the
        // innermost running frame, exactly like CPython's frame-based lookup.
        Builtin::Globals => match args {
            [module] => globals_builtin(*module),
            [] => {
                // The innermost activation with a module key is the frame
                // CPython would read `f_globals` from; an ABI-only frame
                // carries none, so skip past it.
                match (0..exc::frame_depth()).find_map(exc::frame_module_at) {
                    Some(module) => globals::view(&module),
                    None => exc::raise_with_message(
                        RUNTIME_ERROR,
                        "globals() has no module context when called through a first-class value; \
                         call globals() directly",
                    ),
                }
            }
            _ => builtin_arity_error("globals", "no", argc),
        },
        // Direct `locals()` is materialised by codegen from the live local
        // slots. A first-class value has no compiled-in slot list, so fall
        // back to the innermost running Hydro activation, exactly like
        // CPython's frame-based lookup (generator/coroutine frames are on the
        // same activation stack while they run).
        Builtin::Locals => match args {
            [] => match innermost_frame_locals() {
                Some(locals) => locals,
                None => exc::raise_with_message(
                    RUNTIME_ERROR,
                    "locals() has no frame context when called through a first-class value; \
                     call locals() directly",
                ),
            },
            _ => builtin_arity_error("locals", "no", argc),
        },
        Builtin::Dir => match args {
            [object] => dir_value(*object),
            [] => match innermost_frame_locals() {
                Some(locals) => dir_from_locals(locals),
                None => exc::raise_with_message(
                    RUNTIME_ERROR,
                    "dir() without arguments has no frame context when called through a \
                     first-class value; call dir() directly",
                ),
            },
            _ => builtin_arity_error("dir", "at most 1", argc),
        },
        // `vars()` without an argument is `locals()`; codegen handles that
        // shape directly.
        Builtin::Vars => match args {
            [object] => vars_value(*object),
            [] => match innermost_frame_locals() {
                Some(locals) => locals,
                None => exc::raise_with_message(
                    RUNTIME_ERROR,
                    "vars() without arguments has no frame context when called through a \
                     first-class value; call vars() directly",
                ),
            },
            _ => builtin_arity_error("vars", "at most 1", argc),
        },
        Builtin::Eval => eval_builtin(args),
        Builtin::Exec => exec_builtin(args),
        Builtin::Compile => compile_builtin(args),
        Builtin::ClassFromNamespace => match args {
            [name, bases, metaclass, namespace] => {
                class_from_namespace(*name, *bases, *metaclass, *namespace)
            }
            _ => builtin_arity_error("internal class construction", "exactly 4", argc),
        },
        Builtin::GlobalSetDynamic => match args {
            [module, name, item] => dynamic_global_set(*module, *name, *item),
            _ => builtin_arity_error("internal global store", "exactly 3", argc),
        },
    }
}

/// `input([prompt])`: writes the prompt to stdout without a newline, flushes,
/// reads one line from stdin and returns it as a `str` without the trailing
/// line terminator.
///
/// A non-`str` prompt raises `TypeError`; end of file raises `RuntimeError`
/// (CPython's `EOFError`); an I/O failure raises `OSError`.
fn input_value(prompt: Option<i64>) -> i64 {
    if let Some(prompt) = prompt {
        let Some(text) = value::as_str(prompt) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "input(): argument must be str, not '{}'",
                    value::type_name(prompt)
                ),
            );
        };
        let bytes = match value::encode_std_stream_text(1, text) {
            Ok(bytes) => bytes,
            Err(error) => return value::raise_file_error(error),
        };
        let stdout = std::io::stdout();
        let mut stdout = stdout.lock();
        let _ = stdout.write_all(&bytes);
        let _ = stdout.flush();
    }
    let mut line = String::new();
    match crate::heap::blocking(|| std::io::stdin().read_line(&mut line)) {
        Ok(0) => exc::raise_with_message(RUNTIME_ERROR, "EOF when reading a line"),
        Ok(_) => value::str_alloc(strip_input_newline(line)),
        Err(error) => exc::raise_with_message(OS_ERROR, &format!("input() failed: {error}")),
    }
}

/// Removes one trailing `\n` and the `\r` of a `\r\n` terminator from an
/// input line.
fn strip_input_newline(mut line: String) -> String {
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    line
}

/// `get_ipython()`: the probe libraries such as rich use to detect a Jupyter
/// kernel.
///
/// Hydro has no IPython, so the call returns a fresh instance whose class is
/// named `TerminalInteractiveShell`. `get_ipython().__class__.__name__` is
/// therefore `"TerminalInteractiveShell"` (neither `"ZMQInteractiveShell"` nor
/// a Colab shell), and every string rendering is a plain Hydro repr without
/// `google.colab` or `ZMQInteractiveShell`.
fn get_ipython_value() -> i64 {
    // The class stays reachable from the instance; the conservative stack scan
    // keeps it alive while the instance is allocated.
    let class = value::class_new("TerminalInteractiveShell".to_string(), NONE, Vec::new());
    value::instance_new(class)
}

/// `map(function, iterable, *iterables)`: a lazy iterator with one call per
/// tuple of source elements.
///
/// With several iterables the mapping stops at the shortest one, matching
/// CPython. The callable and every source iterator are validated eagerly and
/// each item is produced only when the caller steps the result, so an
/// infinite source stays usable.
pub(crate) fn map(function: i64, iterable: i64) -> i64 {
    map_many(function, &[iterable])
}

/// Multi-iterable body of [`map`]; see [`crate::iter::iter_new_map`].
pub(crate) fn map_many(function: i64, iterables: &[i64]) -> i64 {
    iter::iter_new_map(function, iterables)
}

/// `map(function, iterable, *iterables, strict=...)`: the lazy [`map_many`]
/// iterator plus CPython 3.14's length check.
pub(crate) fn map_many_strict(function: i64, iterables: &[i64], strict: bool) -> i64 {
    iter::iter_new_map_strict(function, iterables, strict)
}

/// `filter(function_or_none, iterable)`: a lazy iterator yielding the elements
/// for which the predicate is truthy (or the element itself when `None` is
/// passed). Like CPython, nothing is consumed and the predicate is not called
/// until the iterator is advanced.
pub(crate) fn filter(function: i64, iterable: i64) -> i64 {
    iter::iter_new_filter(function, iterable, false)
}

// `all` and dict unpacking

/// `any(iterable)`: `True` when at least one element is truthy.
/// An empty iterable is `False`; iteration errors propagate.
pub(crate) fn any(iterable: i64) -> i64 {
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        return NONE;
    }
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            return value::bool_value(false);
        }
        if value::truthy(item) {
            return value::bool_value(true);
        }
    }
}

/// `all(iterable)`: `True` when every element is truthy, `False` otherwise.
/// An empty iterable is `True`, like CPython.
pub(crate) fn all(iterable: i64) -> i64 {
    let iterator = iter::iter_new(iterable);
    if exc::pending() {
        return NONE;
    }
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return NONE;
        }
        if status == 0 {
            return value::bool_value(true);
        }
        if !value::truthy(item) {
            return value::bool_value(false);
        }
    }
}

/// `{**left, **right}`: a fresh dict with `left`'s entries first, then
/// `right`'s. Duplicate keys keep their first position and take the right
/// value (Python's display and `dict.update` semantics).
///
/// Non-dict operands raise `TypeError`. The result is allocated empty and
/// filled through [`container::dict_insert_barrier`], so every inserted key
/// and value gets its GC edge.
pub(crate) fn dict_merge(left: i64, right: i64) -> i64 {
    let Some(left_pairs) = value::mapping_pairs(left) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "dict unpacking requires a mapping, not '{}'",
                value::type_name(left)
            ),
        );
    };
    let Some(right_pairs) = value::mapping_pairs(right) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "dict unpacking requires a mapping, not '{}'",
                value::type_name(right)
            ),
        );
    };
    // Copy both payloads before allocating: a reference into a heap object
    // must not be read after an allocation that may collect.
    let left_pairs = left_pairs.to_vec();
    let right_pairs = right_pairs.to_vec();
    let result = value::dict_new(Vec::new());
    if let Some(mut pairs) = value::dict_pairs_mut(result) {
        for (key, item) in left_pairs {
            container::dict_insert_barrier(result, &mut pairs, key, item);
        }
        for (key, item) in right_pairs {
            container::dict_insert_barrier(result, &mut pairs, key, item);
        }
    }
    result
}

// `max` / `min` / `round` / `format` / `isinstance`

/// `max(*args)`: the largest candidate, or the largest element of a single
/// iterable. The final argument is always the key slot: `None` or a callable.
///
/// Direct lowering always appends the key slot; calls through a first-class
/// `max` value pass the user arguments unchanged. A trailing argument that is
/// `None` or callable is therefore treated as the key, which covers both
/// shapes.
pub(crate) fn max(argc: usize, argv: *const i64) -> i64 {
    extremum("max", argc, argv, true)
}

/// `min(*args)`: the counterpart of [`max`].
pub(crate) fn min(argc: usize, argv: *const i64) -> i64 {
    extremum("min", argc, argv, false)
}

/// Shared `max`/`min` implementation. Ties keep the first element seen, like
/// CPython.
fn extremum(name: &str, argc: usize, argv: *const i64, want_max: bool) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}() received {argc} argument(s) without an argument buffer"),
        );
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return builtin_arity_error(name, "a supported number of", argc);
    }
    // SAFETY: ABI contract: `argv` points at `argc` readable values; length checked above.
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };

    let keyed =
        argc >= 2 && (args[argc - 1] == NONE || value::as_function(args[argc - 1]).is_some());
    let (candidates, key) = if keyed {
        (&args[..argc - 1], args[argc - 1])
    } else {
        (args, NONE)
    };
    if key != NONE && value::as_function(key).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("'{}' object is not callable", value::type_name(key)),
        );
    }
    if candidates.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name} expected at least 1 argument, got 0"),
        );
    }
    // Two or more immediate integers compare directly: no key, no iterator and
    // no `ops::binop`/truthiness round trip per candidate. Tagged payloads are
    // monotonic, so the tagged `i64`s order exactly like the integers they
    // encode. Ties keep the first candidate, like CPython.
    if key == NONE && candidates.len() >= 2 {
        if let Some(result) = extremum_immediates(candidates, want_max) {
            return result;
        }
    }
    extremum_values(name, candidates, key, None, want_max)
}

/// The `max`/`min` of `candidates` when every one is a tagged immediate
/// integer. Returns `None` for any other candidate (bool, heap int, float,
/// string, ...), leaving the generic lenient comparison to decide.
fn extremum_immediates(candidates: &[i64], want_max: bool) -> Option<i64> {
    let mut best = *candidates.first()?;
    if !value::is_int(best) {
        return None;
    }
    for &item in &candidates[1..] {
        if !value::is_int(item) {
            return None;
        }
        let take = if want_max { item > best } else { item < best };
        if take {
            best = item;
        }
    }
    Some(best)
}

/// Shared `max`/`min` evaluation over already-split candidates.
///
/// `default` is the `default=` keyword (keyword-only, single iterable form);
/// it is returned when the iterable is empty instead of raising `ValueError`.
fn extremum_values(
    name: &str,
    candidates: &[i64],
    key: i64,
    default: Option<i64>,
    want_max: bool,
) -> i64 {
    let mut best = NONE;
    let mut best_key = NONE;
    let mut found = false;

    // One candidate is an iterable; two or more are compared directly.
    let iterable = candidates.len() == 1;
    let mut iterator = NONE;
    if iterable {
        iterator = iter::iter_new(candidates[0]);
        if exc::pending() {
            return NONE;
        }
    }

    let mut index = 0usize;
    loop {
        let mut item = NONE;
        if iterable {
            let status = iter::iter_next(iterator, &mut item);
            if exc::pending() {
                return NONE;
            }
            if status == 0 {
                break;
            }
        } else {
            item = candidates[index];
            index += 1;
        }

        let item_key = if key == NONE {
            item
        } else {
            let produced = call(key, 1, &item);
            if exc::pending() {
                return NONE;
            }
            produced
        };

        if !found {
            best = item;
            best_key = item_key;
            found = true;
        } else {
            let op = if want_max { ops::OP_GT } else { ops::OP_LT };
            let verdict = ops::binop(op, item_key, best_key);
            if exc::pending() {
                return NONE;
            }
            if value::truthy(verdict) {
                best = item;
                best_key = item_key;
            }
        }

        if !iterable && index == candidates.len() {
            break;
        }
    }

    if !found {
        if let Some(default) = default {
            return default;
        }
        return exc::raise_with_message(VALUE_ERROR, &format!("{name}() arg is an empty sequence"));
    }
    best
}

/// Binds `sorted(iterable, *, key=None, reverse=False)` for a call through a
/// first-class builtin. The positional slots stay available for the direct
/// codegen path, which passes key/reverse positionally.
fn sorted_keywords(argc: usize, argv: *const i64, kwargc: usize, kw_argv: *const i64) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("sorted() received {argc} argument(s) without an argument buffer"),
        );
    }
    if argc > 3 {
        return builtin_arity_error("sorted", "1 to 3", argc);
    }
    let mut slots: [Option<i64>; 3] = [None; 3];
    if argc > 0 {
        // SAFETY: checked above; caller contract.
        for (index, item) in unsafe { std::slice::from_raw_parts(argv, argc) }
            .iter()
            .enumerate()
        {
            slots[index] = Some(*item);
        }
    }
    if kwargc > 0 {
        if kw_argv.is_null() || kwargc > isize::MAX as usize / (2 * std::mem::size_of::<i64>()) {
            return exc::raise_with_message(
                TYPE_ERROR,
                "keyword arguments were passed without an argument buffer",
            );
        }
        // SAFETY: ABI contract: `kw_argv` holds `2 * kwargc` readable values.
        let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
        for pair in pairs.as_chunks::<2>().0 {
            let Some(keyword) = value::as_str(pair[0]) else {
                return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
            };
            let index = match keyword {
                "key" => 1,
                "reverse" => 2,
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("sorted() got an unexpected keyword argument '{keyword}'"),
                    )
                }
            };
            if slots[index].is_some() {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("sorted() got multiple values for argument '{keyword}'"),
                );
            }
            slots[index] = Some(pair[1]);
        }
    }
    let Some(iterable) = slots[0] else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "sorted() missing required argument 'iterable' (pos 1)",
        );
    };
    let values = [iterable, slots[1].unwrap_or(NONE), slots[2].unwrap_or(NONE)];
    sorted(3, values.as_ptr())
}

/// Binds `max`/`min` keyword arguments (`key=`, `default=`) for a call
/// through a first-class builtin value (or the frontend's keyword lowering of
/// the single-iterable `default=` form).
///
/// CPython restricts `default` to the single-positional iterable form; the
/// positional arguments are otherwise treated like [`extremum`].
fn extremum_keywords(
    builtin: Builtin,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    let name = builtin.name();
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name}() received {argc} argument(s) without an argument buffer"),
        );
    }
    let args: Vec<i64> = if argc == 0 {
        Vec::new()
    } else {
        // SAFETY: ABI contract: `argv..argv+argc` is readable; checked above.
        unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec()
    };
    let mut key = NONE;
    let mut key_seen = false;
    let mut default: Option<i64> = None;
    if kwargc > 0 {
        if kw_argv.is_null() || kwargc > isize::MAX as usize / (2 * std::mem::size_of::<i64>()) {
            return exc::raise_with_message(
                TYPE_ERROR,
                "keyword arguments were passed without an argument buffer",
            );
        }
        // SAFETY: ABI contract: `kw_argv` holds `2 * kwargc` readable values.
        let pairs = unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) };
        for pair in pairs.as_chunks::<2>().0 {
            let Some(keyword) = value::as_str(pair[0]) else {
                return exc::raise_with_message(TYPE_ERROR, "keyword name must be str");
            };
            match keyword {
                "key" => {
                    if key_seen {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("{name}() got multiple values for keyword argument 'key'"),
                        );
                    }
                    key_seen = true;
                    key = pair[1];
                }
                "default" => {
                    if default.is_some() {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("{name}() got multiple values for keyword argument 'default'"),
                        );
                    }
                    default = Some(pair[1]);
                }
                _ => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("{name}() got an unexpected keyword argument '{keyword}'"),
                    )
                }
            }
        }
    }
    if default.is_some() && args.len() > 1 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("Cannot specify a default for {name}() with multiple positional arguments"),
        );
    }
    if args.is_empty() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{name} expected at least 1 argument, got 0"),
        );
    }
    extremum_values(name, &args, key, default, builtin == Builtin::Max)
}

/// `reversed(iterable)`: a reverse iterator, not a materialised list.
///
/// CPython asks the type's `__reversed__` first (`collections.deque` provides
/// one); a list gets a live backwards iterator (appends ignored, shrinking
/// below the cursor ends it); a range gets a lazy backwards walk over the
/// range payload (`reversed(range(i64::MIN, i64::MAX))` must not allocate);
/// tuples, strings and bytes are reversed into a snapshot iterator; an object
/// that only implements the sequence protocol (`__len__` + `__getitem__`) gets
/// CPython's bounded lazy walk (`reversedobject`: `len - 1 .. 0`), so a
/// `__getitem__` that never raises `IndexError` cannot hang; mappings and the
/// remaining iterables are materialised.
fn reversed(value: i64) -> i64 {
    if value::as_list(value).is_some() {
        return crate::iter::iter_new_reversed_list(value);
    }
    if value::range_bounds(value).is_some() {
        return crate::iter::iter_new_reversed_range(value);
    }
    if value::as_instance(value).is_some() || value::as_class(value).is_some() {
        let method = methods::getattr(value, b"__reversed__".as_ptr(), "__reversed__".len());
        if !exc::pending() {
            let result = call(method, 0, std::ptr::null());
            if !exc::pending() {
                return result;
            }
            return NONE;
        }
        exc::clear();
    }
    // A user class that implements the sequence protocol but no
    // `__reversed__`: CPython's `reversed_new` requires `PySequence_Check`
    // (`__getitem__`), reads `__len__` once, and walks backwards lazily.
    if let Some(instance) = value::as_instance(value) {
        if value::class_lookup(instance.class, "__getitem__").is_some() {
            let length = len(value);
            if exc::pending() {
                return NONE;
            }
            let Some(length) = value::as_integer(length) else {
                return exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "Python int too large to convert to C ssize_t",
                );
            };
            return crate::iter::iter_new_reversed_sequence(value, length);
        }
    }
    let mut items: Vec<i64> = if let Some(items) = value::as_tuple(value) {
        items.to_vec()
    } else if let Some(text) = value::as_str(value) {
        text.chars()
            .map(|ch| value::str_alloc(ch.to_string()))
            .collect()
    } else if let Some(bytes) = value::as_bytes(value) {
        bytes
            .iter()
            .map(|byte| ops::int_result(i64::from(*byte)))
            .collect()
    } else {
        let iterator = crate::iter::iter_new(value);
        if exc::pending() {
            return iterator;
        }
        let mut items = Vec::new();
        loop {
            let mut item = NONE;
            if crate::iter::iter_next(iterator, &mut item) == 0 {
                break;
            }
            if exc::pending() {
                return item;
            }
            items.push(item);
        }
        items
    };
    items.reverse();
    let list = value::list_new(items);
    let roots = crate::heap::root_values(&[list]);
    let iterator = crate::iter::iter_new(list);
    crate::heap::release_roots(roots);
    iterator
}

/// `sorted(iterable, key=None, reverse=None)`: a new list with the elements
/// in ascending order, or descending when `reverse` is truthy.
///
/// Direct lowering always supplies the `key` and `reverse` slots (`None`
/// when omitted); a first-class `sorted` value forwards the user arguments,
/// so one to three arguments are accepted. Ordering uses Python's `<` and the
/// sort is stable, so equal keys keep their source order in either direction.
/// Keys are evaluated once per element before any comparison.
pub(crate) fn sorted(argc: usize, argv: *const i64) -> i64 {
    if argc > 0 && argv.is_null() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("sorted() received {argc} argument(s) without an argument buffer"),
        );
    }
    if argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return builtin_arity_error("sorted", "a supported number of", argc);
    }
    // SAFETY: ABI contract: `argv` points at `argc` readable values; length checked above.
    let args: &[i64] = if argc == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let (iterable, key, reverse) = match args {
        [iterable] => (*iterable, NONE, NONE),
        [iterable, key] => (*iterable, *key, NONE),
        [iterable, key, reverse] => (*iterable, *key, *reverse),
        _ => return builtin_arity_error("sorted", "1 to 3", argc),
    };
    // `sorted` sorts a plain copy of the iterable, exactly like CPython's
    // `PySequence_List` + `newlist.sort(...)`. The shared engine applies the
    // key, keeps the sort stable in both directions, and detects mutations of
    // the copy (the source list is never the receiver, so a key function that
    // mutates it is not an error).
    crate::core::sort::sorted(iterable, key, reverse)
}

/// `round(value[, ndigits])`. `ndigits` is `NONE` for the one-argument form.
pub(crate) fn round_value(value: i64, ndigits: i64) -> i64 {
    // An arbitrarily large `ndigits` still has a well-defined answer: a huge
    // positive precision returns the number unchanged, a huge negative one
    // rounds any integer to zero (`test_long.test_round`).
    if let Some(n) = value::as_bigint(ndigits) {
        return match n.sign() {
            num_bigint::Sign::Plus => {
                if value::as_float(value).is_some()
                    || value::as_integer(value).is_some()
                    || value::as_bigint(value).is_some()
                {
                    value
                } else {
                    exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "type {} doesn't define __round__ method",
                            value::type_name_of(value)
                        ),
                    )
                }
            }
            num_bigint::Sign::Minus => {
                if value::as_float(value).is_some() {
                    value::float_new(0.0)
                } else {
                    ops::int_result(0)
                }
            }
            num_bigint::Sign::NoSign => value,
        };
    }
    let digits = if ndigits == NONE {
        None
    } else {
        match value::as_integer(ndigits) {
            Some(digits) => Some(digits),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "'{}' object cannot be interpreted as an integer",
                        value::type_name(ndigits)
                    ),
                );
            }
        }
    };

    if let Some(n) = value::as_integer(value) {
        return match digits {
            None => ops::int_result(n),
            Some(digits) if digits >= 0 => ops::int_result(n),
            Some(digits) => round_int_digits(n, digits),
        };
    }
    if let Some(f) = value::as_float(value) {
        return round_float(f, digits);
    }
    if let Some(n) = value::as_bigint(value) {
        return match digits {
            None => value::bigint_new(n.clone()),
            Some(digits) if digits >= 0 => value::bigint_new(n.clone()),
            Some(digits) => round_bigint_digits(n, digits),
        };
    }
    // Generic delegation to the type's `__round__` slot, like CPython's
    // `PyNumber_Round`. `round(x)`/`round(x, None)` pass no ndigits and
    // `round(x, n)` passes it. An instance attribute named `__round__` is
    // deliberately ignored: `instance_method_call` consults the class only.
    let args = [value, ndigits];
    let count = if ndigits == NONE { 1 } else { 2 };
    if let Some(result) = ops::instance_method_call(value, "__round__", &args[..count]) {
        if exc::pending() || result != value::NOT_IMPLEMENTED {
            return result;
        }
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "type {} doesn't define __round__ method",
            value::type_name_of(value)
        ),
    )
}

/// Rounds an integer to a negative number of decimal digits with CPython's
/// round-half-to-even rule.
fn round_int_digits(n: i64, digits: i64) -> i64 {
    // Every tagged integer is far below 5 * 10^18, so 19 places already
    // rounds to zero.
    if digits.unsigned_abs() >= 19 {
        return ops::int_result(0);
    }
    let place = 10i128.pow(digits.unsigned_abs() as u32);
    let value = n as i128;
    let quotient = value / place;
    let remainder = value % place;
    let twice = remainder.abs() * 2;
    let round_up = twice > place || (twice == place && quotient % 2 != 0);
    let rounded = if round_up {
        quotient + if value < 0 { -1 } else { 1 }
    } else {
        quotient
    };
    ops::int_result((rounded * place) as i64)
}

/// Rounds an arbitrary-precision integer to a negative number of digits with
/// CPython's round-half-to-even rule.
fn round_bigint_digits(n: &BigInt, digits: i64) -> i64 {
    let exponent = digits.unsigned_abs();
    // A power of ten larger than the value rounds to zero without building
    // the (potentially enormous) divisor.
    if exponent > n.bits() / 3 + 2 {
        return ops::int_result(0);
    }
    let Ok(exponent) = u32::try_from(exponent) else {
        return ops::int_result(0);
    };
    let place = BigInt::from(10).pow(exponent);
    let quotient = n / &place;
    let remainder = n % &place;
    let magnitude = if remainder < BigInt::from(0) {
        -remainder
    } else {
        remainder
    };
    let twice = magnitude * 2u32;
    let round_up = twice > place || (twice == place && (&quotient % 2u32) != BigInt::from(0));
    let rounded = if round_up {
        if n.sign() == num_bigint::Sign::Minus {
            quotient - 1u32
        } else {
            quotient + 1u32
        }
    } else {
        quotient
    };
    value::bigint_new(rounded * place)
}

/// Rounds a float. Without `ndigits` the result is an `int` (ties to even);
/// with `ndigits` it stays a float. The fixed-precision formatter rounds the
/// exact decimal expansion half-to-even, so `round(2.675, 2) == 2.67`.
fn round_float(x: f64, digits: Option<i64>) -> i64 {
    let Some(digits) = digits else {
        if x.is_nan() {
            return exc::raise_with_message(VALUE_ERROR, "cannot convert float NaN to integer");
        }
        if x.is_infinite() {
            return exc::raise_with_message(
                OVERFLOW_ERROR,
                "cannot convert float infinity to integer",
            );
        }
        if !(-TWO_POW_63..TWO_POW_63).contains(&x) {
            return exc::raise_with_message(OVERFLOW_ERROR, "integer overflow");
        }
        return ops::int_result(x.round_ties_even() as i64);
    };

    if x.is_nan() || x.is_infinite() {
        return value::float_new(x);
    }
    if digits > 323 {
        return value::float_new(x);
    }
    if digits < -323 {
        // Preserve the sign of zero, as CPython does.
        return value::float_new(x * 0.0);
    }
    let rounded = if digits >= 0 {
        format!("{:.*}", digits as usize, x)
            .parse::<f64>()
            .unwrap_or(x)
    } else {
        let factor = 10f64.powi(-(digits as i32));
        (x / factor).round_ties_even() * factor
    };
    value::float_new(rounded)
}

/// `format(value, spec)`: Python's built-in formatting with no conversion.
/// `conversion` is the f-string flag (`0` none, `1` `!s`, `2` `!r`, `3` `!a`).
pub(crate) fn format_builtin(value: i64, spec: i64, conversion: u8) -> i64 {
    // A native scalar subclass instance formats as the wrapped builtin value.
    let value = value::scalar_payload(value).unwrap_or(value);
    let Some(spec_text) = value::as_str(spec) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "format() argument 2 must be str, not '{}'",
                value::type_name(spec)
            ),
        );
    };
    if let Some(message) = invalid_format_spec(spec_text) {
        return exc::raise_with_message(VALUE_ERROR, &message);
    }
    match format::format_value(value, spec_text, conversion) {
        Ok(text) => value::str_alloc(text),
        Err(error) => exc::raise_with_message(error.tag, &error.message),
    }
}

/// Rejects the CPython-specific invalid format-spec cases: widths/precisions
/// too large for the C `long` parser and thousands separators incompatible
/// with `x`/`X`/`o`/`b`/`n`/`s`.
fn invalid_format_spec(spec: &str) -> Option<String> {
    if spec.contains(',') {
        if let Some(last) = spec.chars().last() {
            if matches!(last, 'x' | 'X' | 'o' | 'b' | 'n' | 's') {
                return Some(format!("Cannot specify ',' with '{last}'."));
            }
        }
    }
    for run in spec.split(|c: char| !c.is_ascii_digit()) {
        if run.len() > 19 && run.parse::<u64>().is_err() {
            return Some("format specifier field is too large".to_string());
        }
    }
    None
}

/// `isinstance(value, target)`: `target` is a native type (an `int`, `float`,
/// `str`, ... builtin value), the cached `NoneType` class, a class, a tuple
/// or PEP 604 union of those, or CPython's non-class class protocol (an
/// object whose `__class__` walks a tuple `__bases__`). Anything else,
/// including a bare `None`, is a `TypeError`.
///
/// Built-in exception classes participate in the CPython hierarchy:
/// `isinstance(ValueError(), Exception)` and
/// `isinstance(FileNotFoundError(), OSError)` are true, and every Hydro value
/// (including exception objects) is an instance of the cached `object` class.
pub(crate) fn isinstance(value: i64, target: i64) -> i64 {
    let result = type_check(value, target);
    // A metaclass `__instancecheck__` that raised keeps its own exception.
    if exc::pending() {
        return NONE;
    }
    match result {
        Some(result) => value::bool_value(result),
        None => exc::raise_with_message(
            TYPE_ERROR,
            "isinstance() arg 2 must be a type, a tuple of types, or a union",
        ),
    }
}

/// `issubclass(subclass, class)`: both arguments name classes (or `class` is
/// a tuple of classes or a PEP 604 union of them).
///
/// The check follows the CPython hierarchy for exception classes
/// (`issubclass(SyntaxError, Exception)`), walks the base chain of
/// user-defined classes, and treats every class as a subclass of the cached
/// `object` class. An operand that is not a class is legal when it exposes a
/// tuple `__bases__` (CPython's `abstract_issubclass` walk); otherwise the
/// corresponding `TypeError` is raised.
pub(crate) fn issubclass(subclass: i64, class: i64) -> i64 {
    let checked = subclass_check(subclass, class);
    // A metaclass `__subclasscheck__` that raised keeps its own exception.
    if exc::pending() {
        return NONE;
    }
    match checked {
        Ok(result) => value::bool_value(result),
        Err(SubclassError::Subclass) => {
            exc::raise_with_message(TYPE_ERROR, "issubclass() arg 1 must be a class")
        }
        Err(SubclassError::Class) => exc::raise_with_message(
            TYPE_ERROR,
            "issubclass() arg 2 must be a class, a tuple of classes, or a union",
        ),
    }
}

/// Which `issubclass` argument was not a class.
enum SubclassError {
    Subclass,
    Class,
}

thread_local! {
    /// Active metaclass type-check hooks, as `(class, is_subclasscheck)`
    /// pairs.
    ///
    /// A hook may call `isinstance`/`issubclass` again: `_py_abc.ABCMeta`'s
    /// `__instancecheck__` delegates to the class's own `__subclasscheck__`,
    /// and `__subclasscheck__` recursively checks registered ABCs (whose own
    /// hooks must still run). CPython suppresses only the exact same
    /// class-and-hook pair being re-entered, so the active set is precise
    /// rather than a global nesting counter.
    static ACTIVE_TYPE_CHECK_HOOKS: std::cell::RefCell<Vec<(i64, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Removes the hook pair published by [`metaclass_type_hook`] when dropped,
/// including on unwind and on an early return from a raising hook.
struct TypeCheckHookGuard {
    class: i64,
    subclass_check: bool,
}

impl Drop for TypeCheckHookGuard {
    fn drop(&mut self) {
        ACTIVE_TYPE_CHECK_HOOKS.with(|active| {
            let mut active = active.borrow_mut();
            if let Some(position) = active
                .iter()
                .rposition(|&(class, check)| class == self.class && check == self.subclass_check)
            {
                active.remove(position);
            }
        });
    }
}

/// Runs the metaclass `__subclasscheck__`/`__instancecheck__` hook of `class`.
///
/// CPython's `issubclass`/`isinstance` dispatch through
/// `type(class).__subclasscheck__` and `type(class).__instancecheck__`, so a
/// metaclass (`test_typechecks.py`'s `ABC`) decides for the classes it builds.
/// The native `type` default is skipped — it is this very function — and so is
/// re-entering the exact same `(class, hook)` pair from inside that hook;
/// other classes' hooks still run while one is active.
///
/// Returns `None` when the class has no custom hook; a raising hook leaves its
/// exception pending and also yields `None`.
fn metaclass_type_hook(class: i64, name: &str, operand: i64) -> Option<bool> {
    value::as_class(class)?;
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE || value::is_type_class(metaclass) {
        return None;
    }
    // `__subclasscheck__`/`__instancecheck__` inherited unchanged from the
    // native `type` class is the default check, not an override.
    let owner = value::class_lookup_owner(metaclass, name)?;
    if value::is_type_class(owner) {
        return None;
    }
    let function = match value::class_lookup(metaclass, name)? {
        value::ClassEntry::Method(_, function) => function,
        value::ClassEntry::Attr(item) if value::as_function(item).is_some() => item,
        value::ClassEntry::Attr(_) => return None,
    };
    // `abc.ABCMeta`'s slots delegate straight back to these builtin checks, so
    // running them would only repeat the default answer.
    if matches!(
        value::function_native_name(function),
        Some("ABCMeta.__instancecheck__" | "ABCMeta.__subclasscheck__")
    ) {
        return None;
    }
    let subclass_check = name == "__subclasscheck__";
    if ACTIVE_TYPE_CHECK_HOOKS.with(|active| {
        active
            .borrow()
            .iter()
            .any(|&(active_class, check)| active_class == class && check == subclass_check)
    }) {
        return None;
    }
    ACTIVE_TYPE_CHECK_HOOKS.with(|active| active.borrow_mut().push((class, subclass_check)));
    let _guard = TypeCheckHookGuard {
        class,
        subclass_check,
    };
    // Reading the slot on the class binds it to the class, exactly like the
    // direct `Cls.__subclasscheck__(obj)` spelling.
    let hook = methods::getattr(class, name.as_ptr(), name.len());
    if exc::pending() {
        return None;
    }
    let args = [operand];
    let result = call(hook, 1, args.as_ptr());
    if exc::pending() {
        return None;
    }
    Some(value::truthy(result))
}

/// CPython's `recursive_issubclass`: the slow path for an operand that is not
/// a class object. `check_class` validates both operands through `__bases__`
/// (a missing or non-tuple attribute is the corresponding argument `TypeError`,
/// while any other exception stays pending), then `abstract_issubclass` walks
/// the derived value's bases.
fn recursive_issubclass(derived: i64, class: i64) -> Result<bool, SubclassError> {
    if value::as_class(derived).is_none() && value::builtin_type_class(derived).is_none() {
        match abstract_bases(derived) {
            Ok(Some(_)) => {}
            Ok(None) => return Err(SubclassError::Subclass),
            Err(()) => return Ok(false),
        }
    }
    if value::as_class(class).is_none()
        && value::builtin_type_class(class).is_none()
        && !crate::modules::types::is_union(class)
    {
        match abstract_bases(class) {
            Ok(Some(_)) => {}
            Ok(None) => return Err(SubclassError::Class),
            Err(()) => return Ok(false),
        }
    }
    match abstract_issubclass(derived, class) {
        Ok(result) => Ok(result),
        Err(()) => Ok(false),
    }
}

/// Tri-state check for `issubclass`, with the offending argument on failure.
fn subclass_check(subclass: i64, class: i64) -> Result<bool, SubclassError> {
    if !enter_type_check() {
        return Ok(false);
    }
    let _guard = TypeCheckDepthGuard;
    subclass_check_body(subclass, class)
}

/// Walks one tuple/union member under the active depth guard; nested
/// containers recurse through [`subclass_check`] so recursion is still
/// charged, while flat members avoid per-candidate hook setup.
fn subclass_check_member(subclass: i64, class: i64) -> Result<bool, SubclassError> {
    if value::as_tuple(class).is_some() || crate::modules::types::is_union(class) {
        subclass_check(subclass, class)
    } else {
        subclass_check_body(subclass, class)
    }
}

fn subclass_check_body(subclass: i64, class: i64) -> Result<bool, SubclassError> {
    // The builtin type spellings (`int`, `list`, `type`, ...) are function
    // values that also name the cached class of the same type; both spellings
    // are class operands here.
    let subclass = value::builtin_type_class(subclass).unwrap_or(subclass);
    let class = value::builtin_type_class(class).unwrap_or(class);
    if let Some(types) = value::as_tuple(class) {
        // CPython's `object_issubclass` validates per member; nested tuples
        // recurse so a non-class member reports its own error; an empty tuple
        // is simply False.
        for &candidate in types {
            if subclass_check_member(subclass, candidate)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    // A PEP 604 union target behaves like the tuple of its members, matching
    // CPython's `_Py_union_args` substitution. `None` stands for `NoneType` in
    // a union, so it is a valid candidate here even though a bare `None` is
    // not a class; a parameterized generic member (`list[int] | int`) has no
    // class meaning and keeps the arg-2 `TypeError`.
    if crate::modules::types::is_union(class) {
        let Some(members) = value::instance_attr(class, "__args__").and_then(value::as_tuple)
        else {
            return Err(SubclassError::Class);
        };
        for &candidate in members {
            let candidate = if candidate == NONE {
                value::type_class(NONE)
            } else {
                candidate
            };
            // As in a tuple target, a nested member runs its own recursive
            // check; a member with no class meaning (`list[int] | int`) then
            // raises the arg-2 `TypeError` from that check.
            if subclass_check_member(subclass, candidate)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    // Ordinary user classes with the default metaclass and no structural
    // protocol hooks answer exact identity and real MRO membership directly.
    if value::as_class(subclass).is_some()
        && value::as_class(class).is_some()
        && target_subclass_fast_allowed(class)
    {
        if subclass == class {
            return Ok(true);
        }
        if value::as_class(subclass).is_some_and(|state| state.mro.contains(&class)) {
            return Ok(true);
        }
    }
    // A metaclass `__subclasscheck__` decides for its classes before the
    // default hierarchy walk (CPython's `issubclass` dispatches through it).
    if let Some(result) = metaclass_type_hook(class, "__subclasscheck__", subclass) {
        return Ok(result);
    }
    // An extension class handle (NumPy's scalar types such as `numpy.float64`
    // and its abstract `numpy.signedinteger`, ...) answers through the
    // extension's own type hierarchy, exactly as `isinstance` does: NumPy's
    // `_type_aliases` runs `issubclass(np.float64, np.signedinteger)` while it
    // imports.
    if let Some(derived) = value::as_ext_object(subclass) {
        if !crate::capi::object_is_type(derived.object) {
            return Err(SubclassError::Subclass);
        }
        if let Some(base) = value::as_ext_object(class) {
            if !crate::capi::object_is_type(base.object) {
                return Err(SubclassError::Class);
            }
            return crate::capi::object_is_subclass(derived.object, base.object)
                .map_err(|_| SubclassError::Class);
        }
        if value::is_object_class(class) {
            // Every class, including a C class, derives from `object`.
            return Ok(true);
        }
        if value::as_class(class).is_some() {
            // A C type does not inherit from a Hydro class, but it may have
            // been registered as a virtual subclass: NumPy's import runs
            // `numbers.Integral.register(numpy.integer)`, and NumPy's own
            // tests assert `issubclass(np.integer, numbers.Integral)`.
            return Ok(crate::modules::abc::is_virtual_extension_subclass(
                derived.object,
                class,
            ));
        }
        return Err(SubclassError::Class);
    }
    if value::as_class(subclass).is_none() {
        // Hydro spells native types (`bytes`, `memoryview`, …) as builtin
        // function values rather than class objects. `Buffer` accepts those
        // spellings, matching `issubclass(bytes, Buffer)` in CPython.
        if value::as_class(class).is_some()
            && crate::modules::collections_abc::is_buffer_class(class)
            && crate::modules::collections_abc::is_native_buffer_type(subclass)
        {
            return Ok(true);
        }
        // A non-class `derived` is legal when it exposes a tuple `__bases__`
        // (the abstract classes of `test_isinstance.py`); CPython validates it
        // before answering through the bases walk.
        return recursive_issubclass(subclass, class);
    }
    if value::is_object_class(class) {
        // Every class is a subclass of `object`.
        return Ok(true);
    }
    if let Some(base) = value::as_ext_object(class) {
        if !crate::capi::object_is_type(base.object) {
            return Err(SubclassError::Class);
        }
        // A Hydro class may name an extension type among its bases
        // (`class C(SomeExtensionClass)`); it is a subclass when that type is
        // in its linearization.
        return Ok(value::class_mro(subclass).iter().any(|&ancestor| {
            value::as_ext_object(ancestor).is_some_and(|extension| extension.object == base.object)
        }));
    }
    if value::as_class(class).is_none() {
        // A non-class `class` operand must at least expose a tuple
        // `__bases__`; `recursive_issubclass` reports the arg-2 `TypeError`
        // (or propagates the attribute error) accordingly.
        return recursive_issubclass(subclass, class);
    }
    // An `ABCMeta` class's `__subclasshook__` decides before the real and
    // registered edges (CPython's `__subclasscheck__` calls it first), even
    // when `subclass` is the class itself. `NotImplemented` falls through; a
    // raising hook keeps its exception pending (the caller propagates it).
    if let Some(result) = crate::modules::abc::subclasshook_answer(subclass, class) {
        return Ok(result);
    }
    if exc::pending() {
        return Ok(false);
    }
    if subclass == class {
        return Ok(true);
    }
    // Exception classes: the tag hierarchy knows about the classes without a
    // dedicated class object for every parent edge (and models
    // `ExceptionGroup`'s double base).
    if let (Some(sub_tag), Some(class_tag)) = (
        exc::exception_tag_of_class(subclass),
        exc::exception_tag_of_class(class),
    ) {
        return Ok(exc::tag_is_subclass(sub_tag, class_tag));
    }
    // User classes: follow the C3 linearization, then check every native
    // exception ancestor for the tag relationship (so `class E(ValueError)` is
    // a subclass of `Exception`).
    if value::class_mro(subclass).contains(&class) {
        return Ok(true);
    }
    // `collections.abc.Buffer`'s structural hook: a class declaring
    // `__buffer__` (or a native exporter) is a subclass without an explicit
    // edge, matching CPython's `__subclasshook__`. A registered virtual
    // subclass that declares no `__buffer__` still falls through below.
    if crate::modules::collections_abc::is_buffer_class(class)
        && crate::modules::collections_abc::buffer_subclass_supported(subclass)
    {
        return Ok(true);
    }
    // `os.PathLike.__subclasshook__`: any class defining `__fspath__` is a
    // virtual subclass (`isinstance(FakePath(...), os.PathLike)`).
    if crate::modules::os::is_pathlike_class(class)
        && crate::modules::os::class_has_fspath(subclass)
    {
        return Ok(true);
    }
    // Concrete classes registered through `ABCMeta.register` are virtual
    // subclasses here (the registry is empty unless an ABC was used). The
    // structural hook already answered above, so only the edge registry and
    // the `__subclasses__` fallback remain.
    if crate::modules::abc::is_virtual_subclass_after_hook(subclass, class) {
        return Ok(true);
    }
    if let Some(class_tag) = exc::exception_tag_of_class(class) {
        if let Some(sub_tag) = value::exception_tag_of_derived_class(subclass) {
            return Ok(exc::tag_is_subclass(sub_tag, class_tag));
        }
    }
    Ok(false)
}

/// Tri-state check: `Some(true/false)` for a recognized type object, `None`
/// when `target` is not a type. Tuples and PEP 604 unions are checked element
/// by element.
/// `isinstance(x, classmethod|staticmethod|property)`: the descriptor
/// factories are builtin functions, but CPython exposes them as types. A
/// descriptor value matches its own factory; every other value is `False`.
fn descriptor_type_check(value: i64, builtin: Builtin) -> Option<bool> {
    let kind = match builtin {
        Builtin::Classmethod => value::DescriptorKind::Classmethod,
        Builtin::Staticmethod => value::DescriptorKind::Staticmethod,
        Builtin::Property => value::DescriptorKind::Property,
        _ => return None,
    };
    Some(value::as_descriptor(value).is_some_and(|descriptor| descriptor.kind == kind))
}

thread_local! {
    /// Nesting depth of tuple/union target recursion in `isinstance` and
    /// `issubclass`, which walks the target natively. CPython raises
    /// `RecursionError` at its recursion limit instead of exhausting the C
    /// stack; charge the same budget here.
    static TYPE_CHECK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct TypeCheckDepthGuard;

impl Drop for TypeCheckDepthGuard {
    fn drop(&mut self) {
        TYPE_CHECK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Enters one level of nested target walking. Returns `false` (with a pending
/// `RecursionError`) when the budget is exhausted.
fn enter_type_check() -> bool {
    let limit = crate::modules::recursion_limit().min(128);
    if TYPE_CHECK_DEPTH.with(|depth| depth.get()) >= limit {
        exc::raise_with_message(exc::RECURSION_ERROR, "maximum recursion depth exceeded");
        return false;
    }
    TYPE_CHECK_DEPTH.with(|depth| depth.set(depth.get() + 1));
    true
}

/// CPython's `abstract_get_bases` for a value that is not a class: reads
/// `value.__bases__` through the attribute protocol.
///
/// `Ok(None)` covers both a missing attribute and a non-tuple value; CPython's
/// `check_class` reports the same `TypeError` for both. Any other exception
/// stays pending and yields `Err(())`.
fn abstract_bases(value: i64) -> Result<Option<Vec<i64>>, ()> {
    let bases = methods::getattr(value, b"__bases__".as_ptr(), 9);
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
            return Ok(None);
        }
        return Err(());
    }
    Ok(value::as_tuple(bases).map(|items| items.to_vec()))
}

/// CPython's `abstract_issubclass`: identity first, then the `__bases__` walk
/// for a non-class `derived`. A real class answers through its C3
/// linearization, which is the same base chain CPython walks.
///
/// The recursive multi-base case charges [`enter_type_check`], so a cyclic
/// `__bases__` raises `RecursionError` instead of overflowing the stack.
fn abstract_issubclass(derived: i64, class: i64) -> Result<bool, ()> {
    if !enter_type_check() {
        // Propagate the pending `RecursionError` immediately: the multi-base
        // loop below must not continue calling `abstract_bases`, whose
        // AttributeError handling would clear the recursion error as if it
        // were a missing `__bases__` (bpo-30570's cyclic bases tuple).
        return Err(());
    }
    let _guard = TypeCheckDepthGuard;
    let derived = value::builtin_type_class(derived).unwrap_or(derived);
    let class = value::builtin_type_class(class).unwrap_or(class);
    let mut derived = derived;
    loop {
        if derived == class {
            return Ok(true);
        }
        if value::as_class(derived).is_some() {
            return Ok(value::class_mro(derived).contains(&class));
        }
        let bases = match abstract_bases(derived) {
            Ok(Some(bases)) => bases,
            Ok(None) => return Ok(false),
            Err(()) => return Err(()),
        };
        match bases.len() {
            0 => return Ok(false),
            // Single inheritance is a loop in CPython: no recursive call.
            1 => derived = value::builtin_type_class(bases[0]).unwrap_or(bases[0]),
            _ => {
                for base in bases {
                    if abstract_issubclass(base, class)? {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
        }
    }
}

/// CPython's `PyObject_GetOptionalAttr(value, "__class__")` as used by
/// `object_isinstance`: `Ok(None)` when the attribute is absent (an
/// `AttributeError` is cleared), `Err(())` when another exception is pending.
fn python_class_of(value: i64) -> Result<Option<i64>, ()> {
    // `object.__class__` is a getset descriptor, but a class body may shadow it
    // with its own `__class__` entry (`test_isinstance.py` does). The runtime's
    // attribute fast path reports the real class without consulting such an
    // entry, so resolve a shadowing entry here; a `__getattribute__` override
    // still goes through `getattr`.
    if let Some(class) = value::instance_class_value(value) {
        let overridden_getattribute = value::class_lookup_owner(class, "__getattribute__")
            .is_some_and(|owner| !value::is_object_class(owner));
        let shadowed = value::class_lookup_owner(class, "__class__")
            .is_some_and(|owner| !value::is_object_class(owner));
        if shadowed && !overridden_getattribute {
            if let Some(entry) = value::class_lookup(class, "__class__") {
                let result = match entry {
                    // A property assigned in the class body is kept as an
                    // attribute descriptor; binding it is a getter call.
                    value::ClassEntry::Attr(item) => match value::as_descriptor(item) {
                        Some(descriptor) => match descriptor.kind {
                            value::DescriptorKind::Property => {
                                let getter = descriptor.fget();
                                if getter == NONE {
                                    return Ok(None);
                                }
                                let arguments = [value];
                                call(getter, 1, arguments.as_ptr())
                            }
                            value::DescriptorKind::Classmethod => {
                                value::partial_new(descriptor.target, vec![class])
                            }
                            value::DescriptorKind::Staticmethod => descriptor.target,
                            value::DescriptorKind::TypeAnnotations => item,
                        },
                        None => item,
                    },
                    value::ClassEntry::Method(MethodKind::Property, function) => {
                        let arguments = [value];
                        call(function, 1, arguments.as_ptr())
                    }
                    value::ClassEntry::Method(MethodKind::Normal, function) => {
                        value::partial_new(function, vec![value])
                    }
                    value::ClassEntry::Method(MethodKind::Classmethod, function) => {
                        value::partial_new(function, vec![class])
                    }
                    value::ClassEntry::Method(MethodKind::Staticmethod, function) => function,
                };
                if exc::pending() {
                    // A property getter that raises AttributeError makes the
                    // attribute absent for `PyObject_GetOptionalAttr`.
                    if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
                        exc::clear();
                        return Ok(None);
                    }
                    return Err(());
                }
                return Ok(Some(result));
            }
        }
    }
    let result = methods::getattr(value, b"__class__".as_ptr(), 9);
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
            return Ok(None);
        }
        return Err(());
    }
    Ok(Some(result))
}

/// Origin type of a bare `typing` container alias used as an `isinstance`
/// target: CPython's `typing.List` is a `_SpecialGenericAlias` whose
/// `__instancecheck__` delegates to `list`, but this runtime spells it as a
/// placeholder class, so the membership test has to substitute the origin.
///
/// Only the cached placeholder compares equal to the module constant, keeping
/// a user class that merely shares the name out of this path.
fn typing_alias_class(class: i64) -> Option<i64> {
    let name = value::class_display_name(class)?;
    // Map the name first: `typing::constant` raises `AttributeError` for a
    // name it does not know, and calling it for every user class (enum's
    // `isinstance(base, EnumType)`) would leak a pending exception.
    enum Origin {
        Builtin(Builtin),
        Collections(&'static str),
        Module(&'static str, &'static str),
        Pattern(&'static str),
    }
    let origin = match name {
        "List" => Origin::Builtin(Builtin::List),
        "Dict" => Origin::Builtin(Builtin::Dict),
        "Set" => Origin::Builtin(Builtin::Set),
        "FrozenSet" => Origin::Builtin(Builtin::Frozenset),
        "Tuple" => Origin::Builtin(Builtin::Tuple),
        "Type" => Origin::Builtin(Builtin::Type),
        // The remaining bare aliases are `collections.abc` classes in CPython
        // (`typing.Sequence.__instancecheck__` delegates to
        // `collections.abc.Sequence`). `AbstractSet` is `typing`'s spelling of
        // `Set`.
        "AbstractSet" => Origin::Collections("Set"),
        "Iterable" | "Iterator" | "Generator" | "Reversible" | "Container" | "Collection"
        | "MutableSet" | "Mapping" | "MutableMapping" | "Sequence" | "MutableSequence"
        | "MappingView" | "KeysView" | "ItemsView" | "ValuesView" | "Hashable" | "Sized"
        | "Awaitable" | "Coroutine" | "AsyncIterable" | "AsyncIterator" | "AsyncGenerator" => {
            Origin::Collections(name)
        }
        "DefaultDict" => Origin::Module("collections", "defaultdict"),
        "Deque" => Origin::Module("collections", "deque"),
        "Counter" => Origin::Module("collections", "Counter"),
        "ChainMap" => Origin::Module("collections", "ChainMap"),
        "OrderedDict" => Origin::Module("collections", "OrderedDict"),
        "Pattern" => Origin::Pattern("Pattern"),
        "Match" => Origin::Pattern("Match"),
        _ => return None,
    };
    if crate::modules::typing::constant(name) != class {
        return None;
    }
    match origin {
        Origin::Builtin(builtin) => value::builtin_type_class(value::builtin_function_new(builtin)),
        Origin::Collections(name) => Some(crate::modules::collections_abc::constant(name)),
        Origin::Module(module, name) => Some(crate::modules::module_get_by_name(module, name)),
        Origin::Pattern(name) => Some(crate::modules::re::constant(name)),
    }
}

/// CPython's `object_isinstance` for a class operand: the direct type test,
/// then the `__class__` retry (`PyObject_GetOptionalAttr(inst, "__class__")`)
/// when the real type does not match. `None` keeps a pending exception.
fn instance_of_via_class(value: i64, class: i64) -> Option<bool> {
    if instance_of(value, class) {
        return Some(true);
    }
    match python_class_of(value) {
        Err(()) => None,
        Ok(None) => Some(false),
        Ok(Some(declared)) => {
            let real = value::type_class(value);
            let declared = value::builtin_type_class(declared).unwrap_or(declared);
            Some(
                declared != real
                    && value::as_class(declared).is_some()
                    && value::is_subclass_of(declared, class),
            )
        }
    }
}

const TARGET_CLASS_FLAG_SLOTS: usize = 128;
const TARGET_FLAG_PATHLIKE: u16 = 1 << 0;
const TARGET_FLAG_TYPING_ALIAS: u16 = 1 << 1;
const TARGET_FLAG_CUSTOM_INSTANCECHECK: u16 = 1 << 2;

#[derive(Clone, Copy)]
struct TargetClassFlagsSlot {
    valid: bool,
    epoch: u64,
    version: u64,
    class: i64,
    flags: u16,
}

const EMPTY_TARGET_CLASS_FLAGS: TargetClassFlagsSlot = TargetClassFlagsSlot {
    valid: false,
    epoch: 0,
    version: 0,
    class: 0,
    flags: 0,
};

#[derive(Clone, Copy)]
struct SubclassFastSlot {
    valid: bool,
    epoch: u64,
    class: i64,
    allowed: bool,
}

const EMPTY_SUBCLASS_FAST: SubclassFastSlot = SubclassFastSlot {
    valid: false,
    epoch: 0,
    class: 0,
    allowed: false,
};

const SUBCLASS_FAST_SLOTS: usize = 64;

#[derive(Clone, Copy)]
struct ClassRetrySlot {
    valid: bool,
    epoch: u64,
    class: i64,
    real: bool,
}

const EMPTY_CLASS_RETRY: ClassRetrySlot = ClassRetrySlot {
    valid: false,
    epoch: 0,
    class: 0,
    real: false,
};

const CLASS_RETRY_SLOTS: usize = 64;

#[derive(Clone, Copy)]
struct BuiltinInstanceCheckSlot {
    valid: bool,
    epoch: u64,
    version: u64,
    class: i64,
    target: u8,
    answer: bool,
}

const EMPTY_BUILTIN_INSTANCE_CHECK: BuiltinInstanceCheckSlot = BuiltinInstanceCheckSlot {
    valid: false,
    epoch: 0,
    version: 0,
    class: 0,
    target: 0,
    answer: false,
};

const BUILTIN_INSTANCE_CHECK_SLOTS: usize = 128;

thread_local! {
    static TARGET_CLASS_FLAGS: [Cell<TargetClassFlagsSlot>; TARGET_CLASS_FLAG_SLOTS] =
        const { [const { Cell::new(EMPTY_TARGET_CLASS_FLAGS) }; TARGET_CLASS_FLAG_SLOTS] };
    static CLASS_RETRIES: [Cell<ClassRetrySlot>; CLASS_RETRY_SLOTS] =
        const { [const { Cell::new(EMPTY_CLASS_RETRY) }; CLASS_RETRY_SLOTS] };
    static SUBCLASS_FASTS: [Cell<SubclassFastSlot>; SUBCLASS_FAST_SLOTS] =
        const { [const { Cell::new(EMPTY_SUBCLASS_FAST) }; SUBCLASS_FAST_SLOTS] };
    static BUILTIN_INSTANCE_CHECKS: [Cell<BuiltinInstanceCheckSlot>; BUILTIN_INSTANCE_CHECK_SLOTS] =
        const {
            [const { Cell::new(EMPTY_BUILTIN_INSTANCE_CHECK) }; BUILTIN_INSTANCE_CHECK_SLOTS]
        };
}

#[inline]
fn type_cache_index(class: i64, extra: u64, slots: usize) -> usize {
    let mut hash = (class as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ extra.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^= hash >> 32;
    (hash as usize) & (slots - 1)
}

/// Whether `type(class).__instancecheck__`/`__subclasscheck__` is a custom
/// hook rather than the native `type` or `ABCMeta` default.
fn target_metaclass_hook_present(class: i64, name: &str) -> bool {
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE || value::is_type_class(metaclass) {
        return false;
    }
    let Some(owner) = value::class_lookup_owner(metaclass, name) else {
        return false;
    };
    if value::is_type_class(owner) {
        return false;
    }
    let function = match value::class_lookup(metaclass, name) {
        Some(value::ClassEntry::Method(_, function)) => function,
        Some(value::ClassEntry::Attr(item)) if value::as_function(item).is_some() => item,
        _ => return false,
    };
    !matches!(
        value::function_native_name(function),
        Some("ABCMeta.__instancecheck__" | "ABCMeta.__subclasscheck__")
    )
}

/// Mirrors `modules::abc`'s `is_abc_class` predicate for cached target
/// classification.
fn target_is_abc_class(class: i64) -> bool {
    if value::class_display_name(class).is_some_and(|name| name.ends_with("IOBase")) {
        return true;
    }
    let metaclass = value::class_metaclass(class);
    if metaclass == NONE {
        return false;
    }
    value::class_mro(metaclass)
        .iter()
        .any(|&ancestor| value::class_display_name(ancestor) == Some("ABCMeta"))
}

/// Cached structural capabilities of an `isinstance`/`issubclass` target
/// class, keyed by `(class epoch, global-store version, class)`.
fn target_class_flags(class: i64) -> u16 {
    let epoch = value::class_epoch();
    let version = globals::version();
    let index = type_cache_index(class, version, TARGET_CLASS_FLAG_SLOTS);
    let slot = TARGET_CLASS_FLAGS.with(|cache| cache[index].get());
    if slot.valid && slot.epoch == epoch && slot.version == version && slot.class == class {
        return slot.flags;
    }
    let mut flags = 0;
    if crate::modules::os::is_pathlike_class(class) {
        flags |= TARGET_FLAG_PATHLIKE;
    }
    if typing_alias_class(class).is_some() {
        flags |= TARGET_FLAG_TYPING_ALIAS;
    }
    if target_metaclass_hook_present(class, "__instancecheck__") {
        flags |= TARGET_FLAG_CUSTOM_INSTANCECHECK;
    }
    if value::class_epoch() == epoch && globals::version() == version {
        TARGET_CLASS_FLAGS.with(|cache| {
            cache[index].set(TargetClassFlagsSlot {
                valid: true,
                epoch,
                version,
                class,
                flags,
            });
        });
    }
    flags
}

/// Cached gate for the exact-identity/MRO shortcut in `issubclass`: ordinary
/// classes without a custom `__subclasscheck__`, ABC subclasshook machinery or
/// exception-tag ancestry answer the default hierarchy directly.
fn target_subclass_fast_allowed(class: i64) -> bool {
    let epoch = value::class_epoch();
    let index = type_cache_index(class, 0, SUBCLASS_FAST_SLOTS);
    let slot = SUBCLASS_FASTS.with(|cache| cache[index].get());
    if slot.valid && slot.epoch == epoch && slot.class == class {
        return slot.allowed;
    }
    let allowed = !target_metaclass_hook_present(class, "__subclasscheck__")
        && !target_is_abc_class(class)
        && crate::exc::exception_tag_of_class(class).is_none()
        && value::exception_tag_of_derived_class(class).is_none();
    if value::class_epoch() == epoch {
        SUBCLASS_FASTS.with(|cache| {
            cache[index].set(SubclassFastSlot {
                valid: true,
                epoch,
                class,
                allowed,
            });
        });
    }
    allowed
}

/// Whether reading `instance.__class__` returns the real class for every
/// instance of `class` (no shadowing class attribute and no custom
/// `__getattribute__`).
fn class_retry_returns_real(class: i64) -> bool {
    let epoch = value::class_epoch();
    let index = type_cache_index(class, 0, CLASS_RETRY_SLOTS);
    let slot = CLASS_RETRIES.with(|cache| cache[index].get());
    if slot.valid && slot.epoch == epoch && slot.class == class {
        return slot.real;
    }
    let overridden_getattribute =
        value::class_lookup_owner_without_object(class, "__getattribute__")
            .is_some_and(|owner| !value::is_object_class(owner));
    let shadowed = value::class_lookup_owner_without_object(class, "__class__")
        .is_some_and(|owner| !value::is_object_class(owner));
    let real = !overridden_getattribute && !shadowed;
    if value::class_epoch() == epoch {
        CLASS_RETRIES.with(|cache| {
            cache[index].set(ClassRetrySlot {
                valid: true,
                epoch,
                class,
                real,
            });
        });
    }
    real
}

/// Cached facts about an instance receiver used to answer primitive
/// `isinstance` checks without probing reserved payload attributes per target.
struct FastInstance {
    class: i64,
    plain_payload: bool,
    retry_real: bool,
}

fn fast_instance_info(value: i64) -> Option<FastInstance> {
    let instance = value::as_instance(value)?;
    Some(FastInstance {
        class: instance.class,
        plain_payload: !value::instance_has_reserved_attrs(value),
        retry_real: class_retry_returns_real(instance.class),
    })
}

fn cacheable_builtin_target(builtin: Builtin) -> Option<u8> {
    Some(match builtin {
        Builtin::Int => 0,
        Builtin::Bool => 1,
        Builtin::Float => 2,
        Builtin::Str => 3,
        Builtin::Bytes => 4,
        Builtin::ByteArray => 5,
        Builtin::MemoryView => 6,
        Builtin::List => 7,
        Builtin::Dict => 8,
        Builtin::Set => 9,
        Builtin::Frozenset => 10,
        Builtin::Type => 11,
        Builtin::Object => 12,
        _ => return None,
    })
}

/// Answers a builtin type-spelling target for a plain instance receiver from
/// a `(class, target, epoch, global version)` memo, avoiding the per-candidate
/// reserved-payload and `__class__` protocol probes. The first observation
/// runs the complete original check and memoises its boolean answer.
fn cached_plain_builtin_type_check(
    value: i64,
    target: i64,
    builtin: Builtin,
    info: &FastInstance,
) -> Option<bool> {
    if !info.plain_payload || !info.retry_real {
        return None;
    }
    let target_id = cacheable_builtin_target(builtin)?;
    let epoch = value::class_epoch();
    let version = globals::version();
    let index = type_cache_index(
        info.class,
        u64::from(target_id) ^ version,
        BUILTIN_INSTANCE_CHECK_SLOTS,
    );
    let slot = BUILTIN_INSTANCE_CHECKS.with(|cache| cache[index].get());
    if slot.valid
        && slot.epoch == epoch
        && slot.version == version
        && slot.class == info.class
        && slot.target == target_id
    {
        return Some(slot.answer);
    }
    let answer = match named_type_check(value, builtin.name()) {
        Some(true) => true,
        Some(false) => match value::builtin_type_class(target) {
            Some(class) => instance_of_via_class(value, class)?,
            None => false,
        },
        None => return None,
    };
    if !exc::pending() && value::class_epoch() == epoch && globals::version() == version {
        BUILTIN_INSTANCE_CHECKS.with(|cache| {
            cache[index].set(BuiltinInstanceCheckSlot {
                valid: true,
                epoch,
                version,
                class: info.class,
                target: target_id,
                answer,
            });
        });
    }
    Some(answer)
}

fn type_check(value: i64, target: i64) -> Option<bool> {
    if !enter_type_check() {
        return None;
    }
    let _guard = TypeCheckDepthGuard;
    type_check_body(value, target)
}

/// Walks one level of a tuple/union target inside the active depth guard. A
/// flat candidate does not charge recursion; nested tuples and unions recurse
/// through [`type_check`] so the budget still mirrors CPython's recursion.
fn type_check_member(value: i64, target: i64, info: Option<&FastInstance>) -> Option<bool> {
    if value::as_tuple(target).is_some() || crate::modules::types::is_union(target) {
        type_check(value, target)
    } else {
        type_check_body_with_fast(value, target, info, true)
    }
}

fn type_check_body(value: i64, target: i64) -> Option<bool> {
    let info = fast_instance_info(value);
    type_check_body_with_fast(value, target, info.as_ref(), false)
}

fn type_check_body_with_fast(
    value: i64,
    target: i64,
    info: Option<&FastInstance>,
    target_is_flat: bool,
) -> Option<bool> {
    if !target_is_flat {
        if let Some(types) = value::as_tuple(target) {
            for &candidate in types {
                match type_check_member(value, candidate, info) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => return None,
                }
            }
            return Some(false);
        }
        // A PEP 604 union (`int | str`) is a `types.UnionType` instance whose
        // `__args__` holds the members; CPython replaces the target with that
        // tuple before testing membership. `None` inside a union stands for
        // `NoneType` (a bare `None` target is invalid). A member with no type
        // meaning — the `list[int]` of `list[int] | int` — makes the whole
        // check unanswerable, so the builtin raises like CPython instead of
        // answering `False`.
        if crate::modules::types::is_union(target) {
            let members = value::instance_attr(target, "__args__").and_then(value::as_tuple)?;
            for &member in members {
                let member = if member == NONE {
                    value::type_class(NONE)
                } else {
                    member
                };
                match type_check_member(value, member, info) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => return None,
                }
            }
            return Some(false);
        }
    }
    // An extension type object participates through the extension's own
    // type hierarchy (`PyObject_IsInstance`).
    if value::as_ext_object(target).is_some() {
        let result = modules::extension::ext_object_isinstance(value, target);
        if exc::pending() {
            return Some(false);
        }
        return Some(result == value::bool_value(true));
    }
    if value::as_class(target).is_some() {
        let flags = target_class_flags(target);
        // Exact class identity and a real MRO match answer ordinary user-class
        // instances without entering the class protocol, unless the target's
        // metatype hook or a typing alias can override the answer.
        if flags & (TARGET_FLAG_TYPING_ALIAS | TARGET_FLAG_CUSTOM_INSTANCECHECK) == 0 {
            if let Some(instance) = value::as_instance(value) {
                if instance.class == target {
                    return Some(true);
                }
                if value::as_class(instance.class).is_some_and(|state| state.mro.contains(&target))
                {
                    return Some(true);
                }
            }
        }
        // `os.PathLike` is structural: any value whose class defines
        // `__fspath__` (or a native path value) is an instance. CPython's
        // `PathLike.__subclasshook__` answers this before the real edges.
        if flags & TARGET_FLAG_PATHLIKE != 0
            && crate::modules::os::is_pathlike_class(target)
            && (crate::modules::os::class_has_fspath(value::type_class(value))
                || value::as_path(value).is_some())
        {
            return Some(true);
        }
        // A bare `typing.List`/`Dict`/`Tuple` alias answers through its origin
        // type (`isinstance([], typing.List)`).
        if flags & TARGET_FLAG_TYPING_ALIAS != 0 {
            if let Some(origin) = typing_alias_class(target) {
                return instance_of_via_class(value, origin);
            }
        }
        // The concrete `collections.abc` mapping-view classes are structural
        // in CPython: the native dict views satisfy KeysView/ItemsView/
        // ValuesView without being registered as virtual subclasses.
        if let Some(view) = value::as_dict_view(value) {
            if let Some(name) = value::class_display_name(target) {
                let matches = match name {
                    "KeysView" => view.kind == value::DictViewKind::Keys,
                    "ItemsView" => view.kind == value::DictViewKind::Items,
                    "ValuesView" => view.kind == value::DictViewKind::Values,
                    "MappingView" | "Collection" | "Sized" | "Iterable" | "Container" => true,
                    "Set" => view.kind != value::DictViewKind::Values,
                    _ => false,
                };
                if matches {
                    return Some(true);
                }
            }
        }
        // A metaclass `__instancecheck__` decides for its classes before the
        // default hierarchy walk (CPython's `isinstance` dispatches through
        // it); `test_typechecks.py`'s `ABC` relies on it.
        if flags & TARGET_FLAG_CUSTOM_INSTANCECHECK != 0 {
            if let Some(result) = metaclass_type_hook(target, "__instancecheck__", value) {
                return Some(result);
            }
        }
        return instance_of_via_class(value, target);
    }
    if let Some(function) = value::as_function(target) {
        match &function.body {
            FunctionBody::Builtin(builtin) => {
                if let Some(result) = descriptor_type_check(value, *builtin) {
                    return Some(result);
                }
                if let Some(info) = info {
                    if let Some(result) =
                        cached_plain_builtin_type_check(value, target, *builtin, info)
                    {
                        return Some(result);
                    }
                }
                // A definite named answer still needs CPython's `__class__`
                // retry at the class level (`isinstance(proxy, bool)`), so a
                // `False` goes through the cached class of the same name.
                if let Some(result) = named_type_check(value, builtin.name()) {
                    if !result {
                        if let Some(class) = value::builtin_type_class(target) {
                            return instance_of_via_class(value, class);
                        }
                    }
                    return Some(result);
                }
                return None;
            }
            // `types.FunctionType` and `types.UnionType` are declared as
            // module functions so `types.FunctionType(...)` compiles; the
            // module value is therefore the native function object, not the
            // class. Resolve it to the same membership test the class form
            // uses.
            FunctionBody::Native {
                module: "types",
                name,
            } => return crate::modules::types::type_check_target(value, name),
            // A builtin type read through a namespace (`builtins.int`) is the
            // same native function value a dynamically executed module hands
            // to `isinstance`: the name is not a compiler builtin reference,
            // so the `Builtin` arm above never sees it. It denotes the cached
            // class of the same name, exactly like the bare spelling.
            FunctionBody::Native {
                module: "builtins",
                name,
            } => {
                let descriptor = match *name {
                    "classmethod" => Some(Builtin::Classmethod),
                    "staticmethod" => Some(Builtin::Staticmethod),
                    "property" => Some(Builtin::Property),
                    _ => None,
                };
                if let Some(builtin) = descriptor {
                    return descriptor_type_check(value, builtin);
                }
                let class = value::builtin_type_class(target)?;
                return instance_of_via_class(value, class);
            }
            _ => {}
        }
    }
    // CPython's `object_isinstance` slow path for a non-type target: the
    // target must expose a tuple `__bases__` (a missing or non-tuple one is
    // the `TypeError` the caller raises), then the value's `__class__` is
    // walked against it. `test_isinstance.py`'s abstract classes rely on it.
    match abstract_bases(target) {
        Ok(Some(_)) => {}
        Ok(None) | Err(()) => return None,
    }
    let declared = match python_class_of(value) {
        Ok(Some(declared)) => declared,
        Ok(None) => return Some(false),
        Err(()) => return None,
    };
    abstract_issubclass(declared, target).ok()
}

/// Whether `class` ultimately derives from the runtime `typing.Protocol`
/// placeholder. Such classes use structural checks in `isinstance`.
fn is_protocol_class(class: i64) -> bool {
    let mut current = class;
    for _ in 0..64 {
        let Some(state) = value::as_class(current) else {
            return false;
        };
        if state.name == "Protocol" {
            return true;
        }
        if state.base == NONE {
            return false;
        }
        current = state.base;
    }
    false
}

/// Structural protocol check: every method declared by the protocol must be
/// present on the value. Native scalar values never satisfy a rich protocol.
fn protocol_instance_of(value: i64, class: i64) -> bool {
    let Some(protocol) = value::as_class(class) else {
        return false;
    };
    if protocol.methods.is_empty() {
        return true;
    }
    let Some(instance) = value::as_instance(value) else {
        return false;
    };
    protocol.methods.iter().all(|(name, _, _)| {
        value::class_lookup(instance.class, name).is_some()
            || value::instance_attr(value, name).is_some()
    })
}

/// Matches `value` against a native type name (`int`, `bool`, `str`, ...).
fn named_type_check(value: i64, name: &str) -> Option<bool> {
    Some(match name {
        // `bool` is a subclass of `int` in Python. A native scalar subclass
        // instance is checked through its payload (`class N(int)`), so
        // `isinstance(N(3), int)` holds for the builtin spelling too.
        "int" => value::as_integer(value).is_some() || value::is_bigint(value),
        "bool" => {
            value::type_name(value) == "bool"
                || value::scalar_payload(value)
                    .is_some_and(|payload| payload == value::TRUE || payload == value::FALSE)
        }
        "float" => value::as_float(value).is_some(),
        "complex" => is_complex_instance(value),
        "str" => value::as_str(value).is_some(),
        // `bytearray` is bytes-like but not a `bytes` instance.
        "bytes" => value::as_bytearray(value).is_none() && value::as_bytes(value).is_some(),
        "bytearray" => value::as_bytearray(value).is_some(),
        "memoryview" => value::as_memoryview(value).is_some(),
        // `types.CapsuleType` is the cached `PyCapsule` class. A capsule is
        // its own runtime kind; an extension object whose C type is
        // `PyCapsule` (an opaque handle the extension allocates itself)
        // reports the same type name.
        "PyCapsule" => {
            value::as_capsule(value).is_some()
                || value::ext_object_type_name(value) == Some("PyCapsule")
        }
        // `type(range(3))` is the `range` spelling itself, so `isinstance(r,
        // type(r))` resolves the name here.
        "range" => value::range_bounds(value).is_some(),
        "dict_keys" | "dict_values" | "dict_items" => value::as_dict_view(value)
            .map(|view| view.kind.type_name() == name)
            .unwrap_or(false),
        "list" => value::as_list(value).is_some(),
        "dict" => {
            // Only a real `dict` (or a subclass instance) is a dict instance.
            // A mapping-like instance such as `os.environ` (`os._Environ`)
            // exposes mapping storage but does not derive from `dict`, so
            // `isinstance(os.environ, dict)` must stay false.
            (value::dict_data(value).is_some() && value::as_instance(value).is_none())
                || value::native_dict_data(value, false).is_some()
                || crate::modules::collections::is_counter_instance(value)
                || crate::modules::collections::is_ordereddict_instance(value)
        }
        "tuple" => {
            value::as_tuple(value).is_some()
                || crate::modules::collections::is_namedtuple_instance(value)
                || modules::extension::ext_tuple(value).is_some()
        }
        "set" => value::is_plain_set(value),
        "frozenset" => value::is_frozen_set(value),
        "NoneType" | "None" => value == NONE,
        // `re.Pattern`/`re.Match` are the cached classes `type()` reports for
        // compiled patterns and match objects, so `isinstance(p, re.Pattern)`
        // and `isinstance(m, re.Match)` hold without a class instance.
        "Pattern" => value::as_pattern(value).is_some(),
        "Match" => value::as_match(value).is_some(),
        // `type(t"...")` and `type(t"...".interpolations[0])` are the cached
        // `Template`/`Interpolation` classes; PEP 750 class patterns and
        // `isinstance` must recognize the native payloads.
        "Template" => value::as_template(value).is_some(),
        "Interpolation" => value::as_interpolation(value).is_some(),
        // `socket.SocketType` is the cached class `type()` reports for a
        // socket object, so `isinstance(s, socket.SocketType)` holds.
        "socket" => value::as_socket(value).is_some(),
        // `_multiprocessing.SemLock` is the cached class `type()` reports for
        // a semaphore/lock object.
        "SemLock" => value::as_semlock(value).is_some(),
        // `types.FunctionType`: every function value (`def`, lambda,
        // builtin/bound/native) reports the cached `function` type name, but a
        // `functools.partial` is an instance of `functools.partial`.
        "function" => value::as_function(value)
            .is_some_and(|function| !matches!(&function.body, FunctionBody::Partial { .. })),
        // `functools.partial` is stored as a function value; its cached class
        // is the value the module name resolves to, so both the class and the
        // `type(p)` name reach this arm.
        "partial" => value::as_function(value)
            .is_some_and(|function| matches!(&function.body, FunctionBody::Partial { .. })),
        // Native descriptor/module/iterator classes are spellings of builtin
        // function values rather than class objects; their runtime type name
        // is still the CPython class name.
        "staticmethod" | "classmethod" | "property" | "module" | "method" | "generator"
        | "frame" | "code" => value::type_name(value) == name,
        "object" => true,
        // A class, or the builtin type spelling source code names it by, is an
        // instance of `type`. An extension class handle (`np.float64`) is a
        // class too: `type(np.float64) is type` and `isinstance(np.float64,
        // type)` hold.
        "type" => {
            value::as_class(value).is_some()
                || value::builtin_type_class(value).is_some()
                || value::as_ext_object(value)
                    .is_some_and(|extension| crate::capi::object_is_type(extension.object))
        }
        _ => return None,
    })
}

/// Structural check for a built-in `typing.Supports*` protocol.
///
/// The protocol's single abstract method names the capability. Native values
/// answer by kind, and any object with a class answers through the class's
/// method table without invoking it (`isinstance` must not call the method).
fn supports_protocol_instance(value: i64, protocol: &str) -> bool {
    let method = match protocol {
        "SupportsInt" => "__int__",
        "SupportsFloat" => "__float__",
        "SupportsIndex" => "__index__",
        "SupportsBytes" => "__bytes__",
        "SupportsAbs" => "__abs__",
        "SupportsComplex" => "__complex__",
        "SupportsRound" => "__round__",
        _ => return false,
    };
    if let Some(class) = value::instance_class_value(value) {
        if value::class_lookup(class, method).is_some()
            || value::instance_attr(value, method).is_some()
        {
            return true;
        }
    }
    match protocol {
        // `int`, `float` and `bool` implement both conversions.
        "SupportsInt" | "SupportsFloat" => {
            value::as_integer(value).is_some()
                || value::as_bigint(value).is_some()
                || value::as_float(value).is_some()
        }
        "SupportsIndex" => value::as_integer(value).is_some() || value::as_bigint(value).is_some(),
        // `bytearray` has `__bytes__`; `bytes` itself does not.
        "SupportsBytes" => value::as_bytearray(value).is_some(),
        "SupportsAbs" => {
            value::as_integer(value).is_some()
                || value::as_bigint(value).is_some()
                || value::as_float(value).is_some()
                || is_complex_instance(value)
        }
        "SupportsComplex" => is_complex_instance(value),
        "SupportsRound" => {
            value::as_integer(value).is_some()
                || value::as_bigint(value).is_some()
                || value::as_float(value).is_some()
        }
        _ => false,
    }
}

/// Whether `value` is an instance of `class` (or one of its subclasses).
///
/// Besides the base chain of class instances this resolves the two runtime
/// class families:
/// - built-in exception classes use the tag hierarchy, so
///   `isinstance(ValueError('x'), Exception)` holds without materialising a
///   class object per parent edge;
/// - the cached native classes created by `type()` for primitives match their
///   value kind (`isinstance(3, type(3))`), `object` matches everything and
///   `type` matches every class value.
fn instance_of(value: i64, class: i64) -> bool {
    if value::is_object_class(class) {
        return true;
    }
    // `_multiprocessing.SemLock` is not necessarily in the native class cache
    // yet (its class is cached in the module registry), so recognize the
    // semaphore payload against the registry class identity.
    if value::as_semlock(value).is_some() && value::is_semlock_class(class) {
        return true;
    }
    // Fast path: a real class instance is an instance of every class in its
    // MRO. This is the overwhelmingly common `isinstance(obj, SomeClass)` case
    // (and the one AST/dataclass-heavy traversals hit), so answer it before the
    // virtual-registry and protocol probes below. `is_subclass_of` walks the
    // recorded linearization without allocating.
    if value::as_class(class).is_some() {
        if let Some(instance) = value::as_instance(value) {
            if value::is_subclass_of(instance.class, class) {
                return true;
            }
            // Parameterized aliases are built as the native `_GenericAlias`
            // base; `types.GenericAlias` is its public subclass, so every
            // alias must satisfy `isinstance(alias, types.GenericAlias)`.
            if crate::modules::types::is_public_generic_alias(class)
                && crate::modules::typing::is_generic_alias_class(instance.class)
            {
                return true;
            }
        }
    }
    // Modules are native objects whose type is the `types.ModuleType` class;
    // they are not `KIND_INSTANCE` values. The display-name probe only avoids
    // a registry lookup; the class must be that registry entry.
    if value::class_display_name(class) == Some("module")
        && globals::registry_get("types.ModuleType") == Some(class)
        && value::type_name(value) == "module"
    {
        return true;
    }
    // Instances (and native scalars registered through their builtin spelling)
    // of a class recorded with `ABCMeta.register` are virtual instances. The
    // registry is empty unless an ABC was used, so this is one atomic load in
    // the common case.
    if crate::modules::abc::is_virtual_instance(value, class) {
        return true;
    }
    // `collections.abc.Buffer`'s structural hook: native buffer exporters and
    // instances whose class declares `__buffer__` match without an edge.
    if crate::modules::collections_abc::is_buffer_class(class)
        && crate::modules::collections_abc::buffer_instance_supported(value)
    {
        return true;
    }
    // Classes are instances of their metaclass (the cached `type` class when no
    // explicit metaclass was given), so `isinstance(C, Meta)` works for a
    // `type` subclass.
    if value::as_class(value).is_some() {
        let metaclass = value::type_class(value);
        if metaclass == class {
            return true;
        }
        if value::as_class(class).is_some() && value::is_subclass_of(metaclass, class) {
            return true;
        }
    }
    if value::is_type_class(class) {
        return value::as_class(value).is_some()
            || value::builtin_type_class(value).is_some()
            || value::as_ext_object(value)
                .is_some_and(|extension| crate::capi::object_is_type(extension.object));
    }
    // A `functools.partial` value is stored as a function object, but its
    // type is the cached `partial` class (see `value::type_class`).
    if value::is_partial_class(class) {
        return value::as_function(value)
            .is_some_and(|function| matches!(&function.body, FunctionBody::Partial { .. }));
    }
    if let Some(protocol) = crate::modules::typing::supports_protocol_name(class) {
        return supports_protocol_instance(value, protocol);
    }
    if is_protocol_class(class) {
        return protocol_instance_of(value, class);
    }
    if value::native_builtin_class_name(class) == Some("tuple")
        && (crate::modules::collections::is_namedtuple_instance(value)
            || crate::modules::time::is_struct_time(value))
    {
        return true;
    }
    if value::as_defaultdict(value).is_some()
        && (value::is_native_dict_class(class) || value::is_native_defaultdict_class(class))
    {
        return true;
    }
    // A user-defined exception instance keeps its Python class identity; its
    // native payload adds the built-in exception ancestry.
    if let Some(exception) = value::as_exc_instance(value) {
        if value::is_subclass_of(exception.class, class) {
            return true;
        }
        return match exc::exception_tag_of_class(class) {
            Some(handler_tag) => exc::tag_is_subclass(exception.data.tag, handler_tag),
            None => false,
        };
    }
    // Built-in exception objects carry their tag, not a class instance.
    if let Some(data) = value::exception_data(value) {
        return match exc::exception_tag_of_class(class) {
            Some(handler_tag) => exc::tag_is_subclass(data.tag, handler_tag),
            None => false,
        };
    }
    if let Some(instance) = value::as_instance(value) {
        if value::as_class(class).is_some() && value::is_subclass_of(instance.class, class) {
            return true;
        }
        // A user class derived from a native exception class inherits its
        // whole CPython ancestry (`class E(ValueError)` is an `Exception`).
        if let Some(class_tag) = exc::exception_tag_of_class(class) {
            if let Some(current_tag) = value::exception_tag_of_derived_class(instance.class) {
                return exc::tag_is_subclass(current_tag, class_tag);
            }
        }
        return false;
    }
    // File objects are native streams, not class instances. Their class
    // identity follows the stream state (raw/buffered/text), so `isinstance`
    // walks the real `io` hierarchy instead of guessing from the mode string.
    if let Some(file) = value::as_file(value) {
        let actual = crate::modules::io_file_class(file.class());
        return value::is_subclass_of(actual, class);
    }
    // The standard streams are `io.TextIOWrapper` objects over descriptor
    // 0/1/2 (see `value::type_class`), so `isinstance(sys.stdin, io.TextIOBase)`
    // walks the same `io` hierarchy.
    if value::as_std_stream(value).is_some() {
        return value::is_subclass_of(value::type_class(value), class);
    }
    // An opaque extension handle is an instance of every Hydro class whose
    // base chain contains the extension type it was constructed from.
    if value::is_ext_object(value) && modules::extension::ext_object_is_hydro_subclass(value, class)
    {
        return true;
    }
    // Non-instance values match only the cached native primitive classes
    // (`type(x)`), which `named_type_check` resolves by name.
    if value::is_cached_type_class(class) {
        if let Some(name) = value::class_display_name(class) {
            if let Some(result) = named_type_check(value, name) {
                return result;
            }
        }
    }
    false
}

// -------------------------------------------------------------------------
// `complex` and `slice` values
// -------------------------------------------------------------------------
//
// Hydro has no dedicated complex/slice object kinds, so both are native
// instances of cached classes. That keeps `type(x)`, `isinstance(x, ...)` and
// class-identity comparisons working, and the classes are callable through the
// ordinary class path (routed below, in [`instantiate`]).

/// Allocates one native method value. `entry` receives the bound arguments
/// (`self` first) and its exact arity is checked by [`call`].
fn native_method(entry: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
    value::function_new(entry as *const () as usize, arity, name.to_string())
}

/// Registry lookups for the cached `complex`/`slice` classes, memoised per
/// thread until the heap generation or the global-store version changes.
///
/// Lazy class creation writes the registry entry (`registry_set` bumps the
/// store version), so a cached miss is invalidated as soon as the class is
/// materialised by any thread.
#[derive(Clone, Copy)]
struct RegistryClassCache {
    generation: u64,
    version: u64,
    class: Option<i64>,
}

const EMPTY_REGISTRY_CLASS_CACHE: RegistryClassCache = RegistryClassCache {
    generation: u64::MAX,
    version: 0,
    class: None,
};

thread_local! {
    static COMPLEX_CLASS_CACHE: Cell<RegistryClassCache> =
        const { Cell::new(EMPTY_REGISTRY_CLASS_CACHE) };
    static SLICE_CLASS_CACHE: Cell<RegistryClassCache> =
        const { Cell::new(EMPTY_REGISTRY_CLASS_CACHE) };
}

fn cached_registry_class(
    key: &str,
    cache: &'static std::thread::LocalKey<Cell<RegistryClassCache>>,
) -> Option<i64> {
    let generation = crate::heap::generation();
    let version = globals::version();
    let entry = cache.with(|cell| cell.get());
    if entry.generation == generation && entry.version == version {
        return entry.class;
    }
    let found = globals::registry_get(key);
    if crate::heap::generation() == generation && globals::version() == version {
        cache.with(|cell| {
            cell.set(RegistryClassCache {
                generation,
                version,
                class: found,
            })
        });
    }
    found
}

fn cached_complex_class() -> Option<i64> {
    cached_registry_class("builtins.complex", &COMPLEX_CLASS_CACHE)
}

fn cached_slice_class() -> Option<i64> {
    cached_registry_class("builtins.slice", &SLICE_CLASS_CACHE)
}

/// The cached `complex` class used by `type(complex value)` and
/// `isinstance(x, complex)`.
///
/// The canonical class is the native scalar class `value::native_class`
/// creates; registering it makes the module attribute, `type()` and `isinstance`
/// all name the same object.
pub(crate) fn complex_class() -> i64 {
    if let Some(class) = cached_complex_class() {
        return class;
    }
    if let Some(class) = globals::registry_get("builtins.complex") {
        return class;
    }
    let class = value::native_class("complex");
    globals::registry_set("builtins.complex", class);
    class
}

/// Protocol methods carried by the native `complex` class.
///
/// `value::scalar_native_class("complex")` merges these into its generic
/// scalar surface (replacing same-named entries such as `__hash__`).
pub(crate) fn complex_class_methods() -> Vec<(String, i64, MethodKind)> {
    vec![
        (
            "conjugate".to_string(),
            native_method(complex_conjugate, 1, "conjugate"),
            MethodKind::Normal,
        ),
        // `complex.__complex__()` is the identity conversion used by
        // `complex(c)` and `operator.index`-free numeric protocols.
        (
            "__complex__".to_string(),
            native_method(complex_complex_method, 1, "__complex__"),
            MethodKind::Normal,
        ),
        // `abs(c)` / `c.__abs__()`: the magnitude, a float.
        (
            "__abs__".to_string(),
            native_method(complex_abs_method, 1, "__abs__"),
            MethodKind::Normal,
        ),
        (
            "__eq__".to_string(),
            native_method(complex_eq_method, 2, "__eq__"),
            MethodKind::Normal,
        ),
        // `pickle` reconstructs a complex value via `__getnewargs__`.
        (
            "__getnewargs__".to_string(),
            native_method(complex_getnewargs_method, 1, "__getnewargs__"),
            MethodKind::Normal,
        ),
        (
            "__hash__".to_string(),
            native_method(complex_hash_method, 1, "__hash__"),
            MethodKind::Normal,
        ),
    ]
}

/// The cached `slice` class.
pub(crate) fn slice_class() -> i64 {
    if let Some(class) = cached_slice_class() {
        return class;
    }
    if let Some(class) = globals::registry_get("builtins.slice") {
        return class;
    }
    let class = value::class_new_full(
        "slice".to_string(),
        NONE,
        vec![
            (
                "__repr__".to_string(),
                native_method(slice_repr_method, 1, "__repr__"),
            ),
            (
                "indices".to_string(),
                native_method(slice_indices_method, 2, "indices"),
            ),
            (
                "__eq__".to_string(),
                native_method(slice_eq_method, 2, "__eq__"),
            ),
            (
                "__hash__".to_string(),
                native_method(slice_hash_method, 1, "__hash__"),
            ),
            (
                "__reduce__".to_string(),
                native_method(slice_reduce_method, 1, "__reduce__"),
            ),
            (
                "__reduce_ex__".to_string(),
                native_method(slice_reduce_ex_method, 2, "__reduce_ex__"),
            ),
        ]
        .into_iter()
        .map(|(name, function)| (name, function, MethodKind::Normal))
        .collect(),
        vec![(value::NATIVE_SLICE_CLASS_MARKER.to_string(), value::TRUE)],
    );
    globals::registry_set("builtins.slice", class);
    class
}

#[inline]
pub(crate) fn is_complex_instance(v: i64) -> bool {
    if value::as_complex(v).is_some() {
        return true;
    }
    // A `complex` subclass instance carries the built complex value as its
    // scalar payload (`complex.__new__(Sub, 1, 2)`). Plain instances cannot
    // own a reserved payload, so skip the attribute probe entirely for them.
    if value::instance_has_reserved_attrs(v) {
        if let Some(payload) = value::scalar_payload(v) {
            if payload != v {
                return is_complex_instance(payload);
            }
        }
    }
    false
}

pub(crate) fn is_slice_instance(v: i64) -> bool {
    let Some(instance) = value::as_instance(v) else {
        return false;
    };
    cached_slice_class() == Some(instance.class)
}

/// Reads the `start`/`stop`/`step` attributes of a slice under one table lock.
fn slice_attrs(v: i64) -> [i64; 3] {
    let mut out = [None; 3];
    value::instance_get_attrs(v, &["start", "stop", "step"], &mut out);
    [
        out[0].unwrap_or(NONE),
        out[1].unwrap_or(NONE),
        out[2].unwrap_or(NONE),
    ]
}

/// The three bounds of a `slice` value, or `None` for any other value.
pub(crate) fn slice_bounds(v: i64) -> Option<(i64, i64, i64)> {
    if !is_slice_instance(v) {
        return None;
    }
    let [start, stop, step] = slice_attrs(v);
    Some((start, stop, step))
}

/// Numeric view of `v` for complex construction (`bool`, `int`, `bigint` and
/// `float`).
fn numeric_f64(v: i64) -> Option<f64> {
    if let Some(f) = value::as_float(v) {
        return Some(f);
    }
    if let Some(i) = value::as_integer(v) {
        return Some(i as f64);
    }
    value::as_bigint(v).and_then(value::bigint_to_f64)
}

/// `(real, imag)` of a complex value or any numeric value.
#[inline]
pub(crate) fn complex_components(v: i64) -> Option<(f64, f64)> {
    if let Some(data) = value::as_complex(v) {
        return Some((data.real, data.imag));
    }
    // Subclass instances store the complex value they wrap as payload.
    if value::instance_has_reserved_attrs(v) {
        if let Some(payload) = value::scalar_payload(v) {
            if payload != v {
                if let Some(components) = complex_components(payload) {
                    return Some(components);
                }
            }
        }
    }
    numeric_f64(v).map(|real| (real, 0.0))
}

/// Allocates one native complex value from its components.
#[inline]
pub(crate) fn build_complex(real: f64, imag: f64) -> i64 {
    value::complex_value_new(real, imag)
}

/// Parses the imaginary suffix of a complex literal.
fn parse_imaginary_part(text: &str) -> Option<f64> {
    match text {
        "" | "+" => Some(1.0),
        "-" => Some(-1.0),
        _ => text.parse::<f64>().ok(),
    }
}

/// Parses CPython's `complex(str)` grammar: an optional surrounding pair of
/// parentheses, then either a real number or `<real><sign><imag>j`. Spaces
/// inside the expression are rejected, like CPython.
fn parse_complex_text(text: &str) -> Option<(f64, f64)> {
    let trimmed = text.trim();
    let body = if trimmed.starts_with('(') && trimmed.ends_with(')') {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    };
    if body.is_empty() {
        return None;
    }
    let bytes = body.as_bytes();
    if bytes
        .last()
        .is_some_and(|last| *last == b'j' || *last == b'J')
    {
        let stem = &body[..body.len() - 1];
        // Locate the last top-level sign, skipping exponent signs (`1e-3j`).
        let mut split = None;
        let mut previous = '\0';
        for (index, ch) in stem.char_indices() {
            if (ch == '+' || ch == '-') && index > 0 && previous != 'e' && previous != 'E' {
                split = Some((index, ch));
            }
            previous = ch;
        }
        let (real, imag) = match split {
            Some((index, sign)) => {
                let real = stem[..index].parse::<f64>().ok()?;
                let sign_text = if sign == '+' { "+" } else { "-" };
                let rest = &stem[index + 1..];
                (real, format!("{sign_text}{rest}").parse::<f64>().ok()?)
            }
            None => (0.0, parse_imaginary_part(stem)?),
        };
        return Some((real, imag));
    }
    body.parse::<f64>().ok().map(|real| (real, 0.0))
}

/// `complex(real=0, imag=0)` / `complex(str)`.
pub(crate) fn complex_new(args: &[i64]) -> i64 {
    match args {
        [] => build_complex(0.0, 0.0),
        [single] => {
            if let Some(text) = value::as_str(*single) {
                return match parse_complex_text(text) {
                    Some((real, imag)) => build_complex(real, imag),
                    None => {
                        exc::raise_with_message(VALUE_ERROR, "complex() arg is a malformed string")
                    }
                };
            }
            if is_complex_instance(*single) {
                let (real, imag) = complex_components(*single).unwrap_or((0.0, 0.0));
                return build_complex(real, imag);
            }
            // A user class converts through `__complex__` (numbers.Complex and
            // numbers.Real both define a default).
            if value::as_instance(*single).is_some() {
                if let Some(result) = ops::instance_method_call(*single, "__complex__", &[*single])
                {
                    if exc::pending() {
                        return NONE;
                    }
                    if result != value::NOT_IMPLEMENTED {
                        return match complex_components(result) {
                            Some((real, imag)) => build_complex(real, imag),
                            None => exc::raise_with_message(
                                TYPE_ERROR,
                                &format!(
                                    "__complex__ returned non-complex (type {})",
                                    value::type_name_of(result)
                                ),
                            ),
                        };
                    }
                }
            }
            match numeric_f64(*single) {
                Some(real) => build_complex(real, 0.0),
                // An integer beyond `i64` is still a number; converting one
                // that does not fit `f64` raises `OverflowError`, not the
                // unsupported-type `TypeError`.
                None if value::as_bigint(*single).is_some() => {
                    exc::raise_with_message(OVERFLOW_ERROR, "int too large to convert to float")
                }
                None => exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "complex() argument must be a string or a number, not {}",
                        value::type_name_of(*single)
                    ),
                ),
            }
        }
        [real, imag] => {
            let real = match complex_numeric_argument(*real, "real") {
                Ok(real) => real,
                Err(result) => return result,
            };
            let imag = match complex_numeric_argument(*imag, "imag") {
                Ok(imag) => imag,
                Err(result) => return result,
            };
            build_complex(real, imag)
        }
        _ => exc::raise_with_message(
            TYPE_ERROR,
            &format!("complex() takes at most 2 arguments ({} given)", args.len()),
        ),
    }
}

/// Converts one positional or keyword component of a `complex` construction.
fn complex_numeric_argument(v: i64, which: &str) -> Result<f64, i64> {
    if let Some(number) = numeric_f64(v) {
        return Ok(number);
    }
    if value::as_bigint(v).is_some() {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "int too large to convert to float",
        ));
    }
    Err(complex_argument_error(v, which))
}

/// `complex(real=..., imag=...)`: keyword construction through the module
/// call ABI. Positional-only `complex(x)` keeps `complex_new`'s string parsing;
/// keyword components are always numeric.
pub(crate) fn complex_new_keyword(
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    if argc > 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("complex() takes at most 2 arguments ({argc} given)"),
        );
    }
    if kwargc > 2 {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("complex() takes at most 2 keyword arguments ({kwargc} given)"),
        );
    }
    let positional: &[i64] = if argc == 0 {
        &[]
    } else {
        // SAFETY: ABI contract: caller passes argc readable values.
        unsafe { std::slice::from_raw_parts(argv, argc) }
    };
    let words: &[i64] = if kwargc == 0 {
        &[]
    } else {
        // SAFETY: ABI contract: caller passes kwargc name/value pairs.
        unsafe { std::slice::from_raw_parts(kw_argv, kwargc * 2) }
    };
    let mut real = positional.first().copied();
    let mut imag = positional.get(1).copied();
    let mut real_from_keyword = false;
    for pair in words.as_chunks::<2>().0 {
        let Some(name) = value::as_str(pair[0]) else {
            return exc::raise_with_message(TYPE_ERROR, "keywords must be strings");
        };
        let position = match name {
            "real" => 1,
            "imag" => 2,
            _ => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!("complex() got an unexpected keyword argument '{name}'"),
                );
            }
        };
        let slot = if name == "real" { &mut real } else { &mut imag };
        if slot.is_some() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "argument for complex() given by name ('{name}') and position ({position})"
                ),
            );
        }
        *slot = Some(pair[1]);
        if name == "real" {
            real_from_keyword = true;
        }
    }
    // A positional-only single argument parses strings; a keyword `real` does
    // not, and neither does any component alongside keywords.
    if positional.len() == 1 && kwargc == 0 && !real_from_keyword {
        return complex_new(positional);
    }
    let real = match real {
        Some(v) => match complex_numeric_argument(v, "real") {
            Ok(real) => real,
            Err(result) => return result,
        },
        None => 0.0,
    };
    let imag = match imag {
        Some(v) => match complex_numeric_argument(v, "imag") {
            Ok(imag) => imag,
            Err(result) => return result,
        },
        None => 0.0,
    };
    build_complex(real, imag)
}

fn complex_argument_error(v: i64, which: &str) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "complex() argument '{which}' must be a real number, not {}",
            value::type_name_of(v)
        ),
    )
}

/// Formats one component the way `complex.__repr__` does (integral values
/// lose the trailing `.0`).
fn complex_part(v: f64) -> String {
    let text = value::format_float(v);
    if v.is_finite() && v.fract() == 0.0 {
        text.strip_suffix(".0").map(str::to_string).unwrap_or(text)
    } else {
        text
    }
}

pub(crate) fn complex_repr_text(real: f64, imag: f64) -> String {
    let imag_text = complex_part(imag.abs());
    let imag_negative = imag.is_sign_negative() && !imag.is_nan();
    if real == 0.0 && !real.is_sign_negative() {
        return format!("{}{}j", if imag_negative { "-" } else { "" }, imag_text);
    }
    format!(
        "({}{}{}j)",
        complex_part(real),
        if imag_negative { "-" } else { "+" },
        imag_text
    )
}

extern "C" fn complex_getnewargs_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let (real, imag) = complex_components(this).unwrap_or((0.0, 0.0));
    value::tuple_new(vec![value::float_new(real), value::float_new(imag)])
}

extern "C" fn complex_conjugate(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let (real, imag) = complex_components(this).unwrap_or((0.0, 0.0));
    build_complex(real, -imag)
}

extern "C" fn complex_complex_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    unsafe { *argv }
}

extern "C" fn complex_abs_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let (real, imag) = complex_components(this).unwrap_or((0.0, 0.0));
    complex_modulus(real, imag)
}

/// `abs(complex(real, imag))`: the Euclidean modulus.
///
/// CPython raises `OverflowError` when a finite pair overflows the `double`
/// range instead of returning `inf`, exactly as `PyHypot` does.
fn complex_modulus(real: f64, imag: f64) -> i64 {
    let modulus = real.hypot(imag);
    if modulus.is_infinite() && real.is_finite() && imag.is_finite() {
        return exc::raise_with_message(OVERFLOW_ERROR, "absolute value too large");
    }
    value::float_new(modulus)
}

extern "C" fn complex_hash_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    hash(this)
}

extern "C" fn complex_eq_method(argv: *const i64) -> i64 {
    // SAFETY: `__eq__` receives `self` and the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    match (complex_components(left), complex_components(right)) {
        (Some((lr, li)), Some((rr, ri))) => value::bool_value(lr == rr && li == ri),
        _ => value::NOT_IMPLEMENTED,
    }
}

/// Allocates one slice value. Missing bounds are stored as `None`, matching
/// CPython's attribute values.
fn build_slice(start: i64, stop: i64, step: i64) -> i64 {
    let class = slice_class();
    let instance = value::instance_new(class);
    let roots = crate::heap::root_values(&[instance, start, stop, step]);
    value::instance_set_attrs_str(
        instance,
        &[("start", start), ("stop", stop), ("step", step)],
    );
    crate::heap::release_roots(roots);
    instance
}

/// `slice(stop)` / `slice(start, stop[, step])`.
pub(crate) fn slice_new(args: &[i64]) -> i64 {
    match args {
        [stop] => build_slice(NONE, *stop, NONE),
        [start, stop] => build_slice(*start, *stop, NONE),
        [start, stop, step] => build_slice(*start, *stop, *step),
        [] => exc::raise_with_message(TYPE_ERROR, "slice expected at least 1 argument, got 0"),
        _ => exc::raise_with_message(TYPE_ERROR, "slice() takes at most 3 arguments"),
    }
}

extern "C" fn slice_repr_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let [start, stop, step] = slice_attrs(this);
    let roots = crate::heap::root_values(&[start, stop, step]);
    let rendered = format!(
        "slice({}, {}, {})",
        value::repr(start),
        value::repr(stop),
        value::repr(step)
    );
    crate::heap::release_roots(roots);
    value::str_alloc(rendered)
}

/// One `slice.indices` operand: `None` stays unset, integers keep their exact
/// (arbitrary-precision) value, anything else raises the CPython `TypeError`.
fn slice_bound_argument(v: i64) -> Result<Option<num_bigint::BigInt>, i64> {
    if v == NONE {
        return Ok(None);
    }
    match container::index_bigint(v) {
        Ok(Some(n)) => Ok(Some(n)),
        Ok(None) | Err(()) => {
            if exc::pending() {
                return Err(NONE);
            }
            Err(exc::raise_with_message(
                TYPE_ERROR,
                "slice indices must be integers or None or have an __index__ method",
            ))
        }
    }
}

/// `slice.__reduce__`: `(slice, (start, stop, step))`, letting
/// `copy`/`pickle` reconstruct the value.
extern "C" fn slice_reduce_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let [start, stop, step] = slice_attrs(this);
    let roots = crate::heap::root_values(&[start, stop, step]);
    let args = value::tuple_new(vec![start, stop, step]);
    let args_roots = crate::heap::root_values(std::slice::from_ref(&args));
    let result = value::tuple_new(vec![slice_class(), args]);
    crate::heap::release_roots(args_roots);
    crate::heap::release_roots(roots);
    result
}

/// `slice.__reduce_ex__(protocol)`: the same reconstruction pair as
/// [`slice_reduce_method`].
extern "C" fn slice_reduce_ex_method(argv: *const i64) -> i64 {
    // SAFETY: `__reduce_ex__` receives `self` and the protocol number.
    let this = unsafe { *argv };
    slice_reduce_method(&this as *const i64)
}

extern "C" fn slice_hash_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` first.
    let this = unsafe { *argv };
    let [start, stop, step] = slice_attrs(this);
    let tuple = value::tuple_new(vec![start, stop, step]);
    let roots = crate::heap::root_values(std::slice::from_ref(&tuple));
    let result = hash(tuple);
    crate::heap::release_roots(roots);
    result
}

extern "C" fn slice_indices_method(argv: *const i64) -> i64 {
    // SAFETY: bound method call passes `self` and `len`.
    let this = unsafe { *argv };
    let length_value = unsafe { *argv.add(1) };
    // `PyNumber_Index(len)`: the length itself may exceed the machine word
    // (`slice(None).indices(2**100)`), so it stays exact.
    let length = match container::index_bigint(length_value) {
        Ok(Some(length)) => length,
        Err(()) => return NONE,
        Ok(None) => {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'{}' object cannot be interpreted as an integer",
                    value::type_name_of(length_value)
                ),
            )
        }
    };
    if length.sign() == num_bigint::Sign::Minus {
        return exc::raise_with_message(VALUE_ERROR, "length should not be negative");
    }
    let start = match slice_bound_argument(value::instance_attr(this, "start").unwrap_or(NONE)) {
        Ok(bound) => bound,
        Err(error) => return error,
    };
    let stop = match slice_bound_argument(value::instance_attr(this, "stop").unwrap_or(NONE)) {
        Ok(bound) => bound,
        Err(error) => return error,
    };
    let step = match slice_bound_argument(value::instance_attr(this, "step").unwrap_or(NONE)) {
        Ok(bound) => bound,
        Err(error) => return error,
    };
    let step = step.unwrap_or_else(|| num_bigint::BigInt::from(1));
    if step.sign() == num_bigint::Sign::NoSign {
        return exc::raise_with_message(VALUE_ERROR, "slice step cannot be zero");
    }
    // `_PySlice_GetLongIndices`: clamp the bounds against the exact length.
    let (start, stop, step) =
        container::slice_long_indices(&length, start.as_ref(), stop.as_ref(), &step);
    value::tuple_new(vec![
        value::bigint_new(start),
        value::bigint_new(stop),
        value::bigint_new(step),
    ])
}

extern "C" fn slice_eq_method(argv: *const i64) -> i64 {
    // SAFETY: `__eq__` receives `self` and the other operand.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    if !is_slice_instance(right) {
        return value::NOT_IMPLEMENTED;
    }
    for field in ["start", "stop", "step"] {
        let l = value::instance_attr(left, field).unwrap_or(NONE);
        let r = value::instance_attr(right, field).unwrap_or(NONE);
        if !container::equals(l, r) {
            return value::FALSE;
        }
    }
    value::TRUE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{encode_int, FALSE, NONE, TRUE};
    fn int(n: i64) -> i64 {
        encode_int(n).expect("representable")
    }

    fn as_int(v: i64) -> i64 {
        value::as_integer(v).expect("int result")
    }

    fn string(s: &str) -> i64 {
        value::str_from_bytes(s.as_bytes())
    }

    fn rendered(v: i64) -> String {
        value::to_string(v)
    }

    fn pending_message() -> String {
        rendered(exc::pending_value())
    }

    extern "C" fn first_argument(argv: *const i64) -> i64 {
        // SAFETY: the binder always passes at least one slot here.
        unsafe { *argv }
    }

    fn signature_function(name: &str, params: Vec<(String, ParamKind, Option<i64>)>) -> i64 {
        let function =
            value::function_new(first_argument as *const () as usize, 0, name.to_string());
        value::function_set_signature(
            function,
            params
                .into_iter()
                .map(|(name, kind, default)| value::ParamMeta {
                    name,
                    kind,
                    default,
                })
                .collect(),
        );
        value::function_set_full_entry(function, first_argument as *const () as usize);
        function
    }

    fn params(entries: &[(&str, ParamKind)]) -> Vec<(String, ParamKind, Option<i64>)> {
        entries
            .iter()
            .map(|(name, kind)| (name.to_string(), *kind, None))
            .collect()
    }

    #[test]
    fn keyword_binder_reports_positional_only_conflicts() {
        exc::init();
        let function = signature_function(
            "f",
            params(&[("a", ParamKind::PosOnly), ("b", ParamKind::Positional)]),
        );
        let pairs = [string("a"), int(1), string("b"), int(2)];
        let _ = call_kw(function, 0, std::ptr::null(), 2, pairs.as_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "f() got some positional-only arguments passed as keyword arguments: 'a'"
        );

        exc::init();
        let function = signature_function(
            "f",
            params(&[("a", ParamKind::PosOnly), ("b", ParamKind::PosOnly)]),
        );
        let pairs = [string("a"), int(1), string("b"), int(2)];
        let _ = call_kw(function, 0, std::ptr::null(), 2, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "f() got some positional-only arguments passed as keyword arguments: 'a, b'"
        );
    }

    #[test]
    fn keyword_binder_reports_missing_arguments_like_cpython() {
        exc::init();
        let function = signature_function(
            "f",
            params(&[
                ("a", ParamKind::PosOnly),
                ("b", ParamKind::Positional),
                ("c", ParamKind::Positional),
            ]),
        );
        let args = [int(1)];
        let _ = call_kw(function, 1, args.as_ptr(), 0, std::ptr::null());
        assert_eq!(
            pending_message(),
            "f() missing 2 required positional arguments: 'b' and 'c'"
        );

        exc::init();
        let function = signature_function(
            "g",
            vec![
                ("a".to_string(), ParamKind::Positional, None),
                ("k1".to_string(), ParamKind::KwOnly, None),
                ("k2".to_string(), ParamKind::KwOnly, None),
            ],
        );
        let args = [int(1)];
        let _ = call_kw(function, 1, args.as_ptr(), 0, std::ptr::null());
        assert_eq!(
            pending_message(),
            "g() missing 2 required keyword-only arguments: 'k1' and 'k2'"
        );
    }

    #[test]
    fn keyword_binder_reports_too_many_positional_arguments() {
        exc::init();
        let function = signature_function(
            "f",
            params(&[("a", ParamKind::Positional), ("b", ParamKind::Positional)]),
        );
        let args = [int(1), int(2), int(3)];
        let _ = call_kw(function, 3, args.as_ptr(), 0, std::ptr::null());
        assert_eq!(
            pending_message(),
            "f() takes 2 positional arguments but 3 were given"
        );

        exc::init();
        let function = signature_function(
            "f",
            vec![
                ("a".to_string(), ParamKind::PosOnly, None),
                ("b".to_string(), ParamKind::PosOnly, None),
                ("c".to_string(), ParamKind::Positional, Some(int(3))),
                ("d".to_string(), ParamKind::KwOnly, None),
                ("e".to_string(), ParamKind::KwOnly, None),
            ],
        );
        let args = [int(1), int(2), int(3), int(4)];
        let pairs = [string("d"), int(7), string("e"), int(8)];
        let _ = call_kw(function, 4, args.as_ptr(), 2, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "f() takes from 2 to 3 positional arguments but 4 positional arguments \
             (and 2 keyword-only arguments) were given"
        );
    }

    #[test]
    fn keyword_binder_uses_the_qualified_function_name() {
        // CPython names the function by its `__qualname__` (`C.meth`,
        // `outer.<locals>.inner`), and reports positional-only conflicts in
        // signature order whatever the call-site order.
        exc::init();
        let function = signature_function(
            "Example.f",
            params(&[("a", ParamKind::PosOnly), ("b", ParamKind::PosOnly)]),
        );
        let pairs = [string("b"), int(1), string("a"), int(2)];
        let _ = call_kw(function, 0, std::ptr::null(), 2, pairs.as_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "Example.f() got some positional-only arguments passed as keyword arguments: 'a, b'"
        );
    }

    #[test]
    fn keyword_binder_binds_property_parameters() {
        let property = value::builtin_function_new(Builtin::Property);

        // `property(fget=...)` is the keyword spelling of `property(...)`.
        exc::init();
        let getter = int(11);
        let pairs = [string("fget"), getter];
        let built = call_kw(property, 0, std::ptr::null(), 1, pairs.as_ptr());
        let descriptor = value::as_descriptor(built).expect("property value");
        assert_eq!(descriptor.fget(), getter);
        assert_eq!(descriptor.fset(), NONE);

        // `property(fset=...)` leaves the getter slot None and fills fset.
        exc::init();
        let setter = int(22);
        let pairs = [string("fset"), setter];
        let built = call_kw(property, 0, std::ptr::null(), 1, pairs.as_ptr());
        let descriptor = value::as_descriptor(built).expect("property value");
        assert_eq!(descriptor.fget(), NONE);
        assert_eq!(descriptor.fset(), setter);

        // Unknown names are rejected with CPython's wording.
        exc::init();
        let pairs = [string("bogus"), int(1)];
        let _ = call_kw(property, 0, std::ptr::null(), 1, pairs.as_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "property() got an unexpected keyword argument 'bogus'"
        );

        // A positional value and its keyword spelling conflict.
        exc::init();
        let getter = int(1);
        let pairs = [string("fget"), int(2)];
        let _ = call_kw(property, 1, &getter, 1, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "property() got multiple values for argument 'fget'"
        );
    }

    #[test]
    fn keyword_binder_prefers_positional_only_conflicts_over_unknown_names() {
        exc::init();
        let function = signature_function(
            "f",
            params(&[("a", ParamKind::PosOnly), ("b", ParamKind::Positional)]),
        );
        let pairs = [string("x"), int(3), string("a"), int(1)];
        let _ = call_kw(function, 0, std::ptr::null(), 2, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "f() got some positional-only arguments passed as keyword arguments: 'a'"
        );

        // Without a positional-only conflict the first unknown name is
        // reported, exactly like CPython.
        exc::init();
        let pairs = [string("x"), int(3)];
        let _ = call_kw(function, 0, std::ptr::null(), 1, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "f() got an unexpected keyword argument 'x'"
        );
    }

    #[test]
    fn keyword_binder_synthesizes_names_without_a_signature() {
        // A registry-reconstructed function has no full signature but keeps
        // its user-visible positional names; keyword binding must use them.
        exc::init();
        let function =
            value::function_new(first_argument as *const () as usize, 2, "f".to_string());
        value::function_set_params(function, vec!["a".to_string(), "b".to_string()]);
        let args = [int(1)];
        let pairs = [string("b"), int(2)];
        let result = call_kw(function, 1, args.as_ptr(), 1, pairs.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(result, int(1));

        exc::init();
        let function = value::function_new(
            first_argument as *const () as usize,
            2,
            "Example.f".to_string(),
        );
        value::function_set_params(function, vec!["a".to_string(), "b".to_string()]);
        let pairs = [string("x"), int(2)];
        let _ = call_kw(function, 0, std::ptr::null(), 1, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "Example.f() got an unexpected keyword argument 'x'"
        );
    }

    #[test]
    fn keyword_binder_recovers_a_reconstructed_function_signature() {
        // A serialized function keeps only its wrapper entry, arity and name.
        // A live prototype with the same entry describes the same code, so the
        // binder recovers the declared kinds instead of rejecting keywords.
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let prototype = signature_function(
            "recovered_f",
            params(&[("a", ParamKind::PosOnly), ("b", ParamKind::Positional)]),
        );
        globals::set("metadata_recovery_test", "recovered_f", prototype);
        let reconstructed = value::function_new(
            first_argument as *const () as usize,
            0,
            "recovered_f".to_string(),
        );
        let pairs = [string("a"), int(1)];
        let _ = call_kw(reconstructed, 0, std::ptr::null(), 1, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "recovered_f() got some positional-only arguments passed as keyword arguments: 'a'"
        );
        globals::remove("metadata_recovery_test", "recovered_f");
    }

    #[test]
    fn closure_keyword_binder_binds_parameter_kinds() {
        // Closures carry captured values in leading defaulted slots; their
        // declared parameter kinds still drive keyword binding.
        let closure = |signature: Vec<value::ParamMeta>| {
            let function = value::closure_new_with_flags(
                first_argument as *const () as usize,
                0,
                "g".to_string(),
                vec![int(9)],
                0,
            );
            value::function_set_signature(function, signature);
            value::function_set_params(function, vec!["b".to_string()]);
            value::function_set_full_entry(function, first_argument as *const () as usize);
            function
        };
        let signature = || {
            vec![
                value::ParamMeta {
                    name: "\u{0}capture0".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(int(9)),
                },
                value::ParamMeta {
                    name: "a".to_string(),
                    kind: ParamKind::PosOnly,
                    default: None,
                },
                value::ParamMeta {
                    name: "b".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ]
        };

        exc::init();
        let function = closure(signature());
        let args = [int(1)];
        let pairs = [string("b"), int(2)];
        let result = call_kw(function, 1, args.as_ptr(), 1, pairs.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(result, int(9), "the capture stays in the leading slot");

        exc::init();
        let function = closure(signature());
        let pairs = [string("a"), int(1)];
        let _ = call_kw(function, 0, std::ptr::null(), 1, pairs.as_ptr());
        assert_eq!(
            pending_message(),
            "g() got some positional-only arguments passed as keyword arguments: 'a'"
        );
    }

    #[test]
    fn print_rendering() {
        let args = [int(1), string("x"), TRUE, NONE, value::float_new(1.0)];
        assert_eq!(render_args(&args), "1 x True None 1.0");
        assert_eq!(render_args(&[]), "");
    }

    /// Stand-in for a generated dynamic wrapper: reads the tagged total count
    /// from `argv[0]` and returns the argument values as a tuple.
    extern "C" fn varargs_probe(argv: *const i64) -> i64 {
        let total = unsafe { *argv } >> 3;
        let mut values = Vec::with_capacity(total as usize);
        for index in 0..total as usize {
            values.push(unsafe { *argv.add(1 + index) });
        }
        value::tuple_new(values)
    }

    #[test]
    fn varargs_calls_pass_a_tagged_count_and_the_arguments() {
        exc::init();
        let function = value::function_new_with_flags(
            varargs_probe as *const () as usize,
            0,
            "probe".to_string(),
            value::FUNCTION_FLAG_VARARGS,
        );
        let args = [int(7), int(8)];
        let result = call(function, 2, args.as_ptr());
        assert!(!exc::pending(), "unexpected exception");
        let items = value::as_tuple(result).expect("probe returns a tuple");
        assert_eq!(items, &[int(7), int(8)]);

        // A dynamic signature stores the minimum arity.
        let required = value::function_new_with_flags(
            varargs_probe as *const () as usize,
            2,
            "required".to_string(),
            value::FUNCTION_FLAG_VARARGS,
        );
        let _ = call(required, 1, args.as_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    /// `tuple.__new__(Sub, (1, 2))` allocates a `Sub` carrying the two
    /// elements, `tuple.__new__(tuple)` builds the empty tuple, and an extra
    /// positional is CPython's arity error. The same slot shape backs `list`,
    /// `set` and `frozenset`, so the binding is exercised once.
    #[test]
    fn builtin_container_new_slot_binds_the_class_explicitly() {
        exc::init();
        let slot = builtin_new_function("tuple").expect("tuple __new__");
        let native = value::native_class("tuple");
        let subclass = value::class_new("T".to_string(), native, Vec::new());
        let contents = value::tuple_new(vec![int(1), int(2)]);

        let args = [subclass, contents];
        let built = call(slot, 2, args.as_ptr());
        assert!(!exc::pending(), "tuple.__new__ raised");
        assert!(instance_of(built, subclass));
        assert_eq!(value::as_tuple(built), Some(&[int(1), int(2)][..]));

        let empty = call(slot, 1, [native].as_ptr());
        assert!(!exc::pending(), "tuple.__new__(tuple) raised");
        assert_eq!(value::as_tuple(empty), Some(&[] as &[i64]));

        let extra = [native, contents, contents];
        let _ = call(slot, 3, extra.as_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "tuple.__new__() takes at most 2 positional argument(s) (3 given)"
        );
        exc::clear();
    }

    #[test]
    fn varargs_closures_prefix_the_captured_values() {
        exc::init();
        let closure = value::closure_new_with_flags(
            varargs_probe as *const () as usize,
            0,
            "closure".to_string(),
            vec![int(5)],
            value::FUNCTION_FLAG_VARARGS,
        );
        let args = [int(9)];
        let result = call(closure, 1, args.as_ptr());
        assert!(!exc::pending(), "unexpected exception");
        let items = value::as_tuple(result).expect("probe returns a tuple");
        assert_eq!(items, &[int(5), int(9)]);
        exc::clear();
    }

    /// `class Sub(tuple): pass` over the cached native `tuple` class.
    fn tuple_subclass(name: &str) -> i64 {
        let native = value::builtin_type_class(value::builtin_function_new(Builtin::Tuple))
            .expect("tuple names a native class");
        value::class_new_multi(name.to_string(), vec![native], NONE, Vec::new(), Vec::new())
    }

    /// Reads `X.__new__` for the builtin type spelling `spelling`.
    fn new_slot(spelling: i64) -> i64 {
        let slot = methods::getattr(spelling, b"__new__".as_ptr(), "__new__".len());
        assert!(!exc::pending(), "{}", pending_message());
        slot
    }

    #[test]
    fn builtin_new_constructs_the_plain_value() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let pair = value::tuple_new(vec![int(1), int(2)]);

        // `tuple.__new__(tuple, (1, 2)) == (1, 2)`.
        let tuple_spelling = value::builtin_function_new(Builtin::Tuple);
        let arguments = [tuple_spelling, pair];
        let tuple = call(new_slot(tuple_spelling), 2, arguments.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::as_tuple(tuple).map(|items| items.to_vec()),
            Some(vec![int(1), int(2)])
        );

        // `list.__new__(list, (1, 2))` copies into a fresh list.
        let list_spelling = value::builtin_function_new(Builtin::List);
        let arguments = [list_spelling, pair];
        let list = call(new_slot(list_spelling), 2, arguments.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::as_list(list).map(|items| items.to_vec()),
            Some(vec![int(1), int(2)])
        );

        // `set.__new__(set, (1, 2))` and the frozenset spelling.
        for spelling in [
            value::builtin_function_new(Builtin::Set),
            value::builtin_function_new(Builtin::Frozenset),
        ] {
            let arguments = [spelling, pair];
            let built = call(new_slot(spelling), 2, arguments.as_ptr());
            assert!(!exc::pending(), "{}", pending_message());
            assert_eq!(value::as_set(built).map(|items| items.len()), Some(2));
        }

        // `dict.__new__(dict)` is an empty mapping; `dict.__new__(dict, d)`
        // copies it.
        let dict_spelling = value::builtin_function_new(Builtin::Dict);
        let empty = call(new_slot(dict_spelling), 1, [dict_spelling].as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_dict(empty).map(|pairs| pairs.len()), Some(0));

        // `int.__new__(int, 3)` returns the plain integer.
        let int_spelling = value::builtin_function_new(Builtin::Int);
        let arguments = [int_spelling, int(3)];
        assert_eq!(
            as_int(call(new_slot(int_spelling), 2, arguments.as_ptr())),
            3
        );
        assert!(!exc::pending(), "{}", pending_message());
    }

    #[test]
    fn builtin_new_allocates_subclass_instances() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let subclass = tuple_subclass("ProbeTuple");
        let pair = value::tuple_new(vec![int(1), int(2)]);
        let tuple_spelling = value::builtin_function_new(Builtin::Tuple);
        let slot = new_slot(tuple_spelling);

        // `tuple.__new__(Sub, (1, 2))` is a `Sub` that behaves as that tuple.
        let arguments = [subclass, pair];
        let instance = call(slot, 2, arguments.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::type_class(instance), subclass);
        assert_eq!(isinstance(instance, subclass), TRUE);
        assert_eq!(
            value::as_tuple(instance).map(|items| items.to_vec()),
            Some(vec![int(1), int(2)])
        );
        assert_eq!(as_int(len(instance)), 2);

        // Attribute lookup still belongs to the subclass instance.
        value::instance_setattr(instance, "marker".to_string(), int(9));
        assert_eq!(value::instance_attr(instance, "marker"), Some(int(9)));
    }

    #[test]
    fn object_new_allocates_uninitialized_instances() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let slot = value::class_lookup(value::object_class(), "__new__")
            .map(|entry| match entry {
                value::ClassEntry::Method(_, function) => function,
                value::ClassEntry::Attr(item) => item,
            })
            .expect("object carries __new__");

        let first = call(slot, 1, [value::object_class()].as_ptr());
        let second = call(slot, 1, [value::object_class()].as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_ne!(first, second);

        // Extra arguments are rejected like CPython.
        let _ = call(slot, 2, [value::object_class(), int(1)].as_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn complex_new_builds_complex_values() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let complex_class = value::native_class("complex");
        // The class namespace carries the full-signature constructor slot.
        let slot = match value::class_lookup(complex_class, "__new__") {
            Some(value::ClassEntry::Method(_, function)) => function,
            Some(value::ClassEntry::Attr(item)) => item,
            None => panic!("complex carries __new__"),
        };
        let arguments = [complex_class, int(1), int(2)];
        let value = call(slot, 3, arguments.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(complex_components(value), Some((1.0, 2.0)));
    }

    #[test]
    fn builtin_type_spellings_answer_the_class_protocol() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let int_spelling = value::builtin_function_new(Builtin::Int);

        // `int.mro()` and `int.__mro__` report the native hierarchy.
        let mro_method = methods::getattr(int_spelling, b"mro".as_ptr(), "mro".len());
        assert!(!exc::pending(), "{}", pending_message());
        let mro = call(mro_method, 0, std::ptr::null());
        assert!(!exc::pending(), "{}", pending_message());
        let names: Vec<String> = value::as_list(mro)
            .unwrap_or(&[])
            .iter()
            .filter_map(|class| value::class_display_name(*class).map(str::to_string))
            .collect();
        assert_eq!(names.first().map(String::as_str), Some("int"));
        assert_eq!(names.last().map(String::as_str), Some("object"));

        let mro_value = methods::getattr(int_spelling, b"__mro__".as_ptr(), "__mro__".len());
        assert_eq!(
            value::as_tuple(mro_value).map(|items| items.to_vec()),
            value::as_tuple(value::tuple_new(value::class_mro(value::native_class(
                "int"
            ))))
            .map(|items| items.to_vec())
        );

        let bases = methods::getattr(int_spelling, b"__bases__".as_ptr(), "__bases__".len());
        assert_eq!(
            value::as_tuple(bases).map(|items| items.to_vec()),
            Some(vec![value::object_class()])
        );
        let base = methods::getattr(int_spelling, b"__base__".as_ptr(), "__base__".len());
        assert_eq!(base, value::object_class());
    }

    #[test]
    fn metaclass_type_hooks_decide_for_their_classes() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();

        // `class Meta(type): def __subclasscheck__(cls, sub): return True`
        // (a standalone function with the two receiver arguments).
        extern "C" fn returns_true(_argv: *const i64) -> i64 {
            TRUE
        }
        let hook = value::function_new(
            returns_true as *const () as usize,
            2,
            "__subclasscheck__".to_string(),
        );
        let type_builtin = value::builtin_function_new(Builtin::Type);
        let meta = value::class_new_multi(
            "Meta".to_string(),
            vec![type_builtin],
            NONE,
            vec![("__subclasscheck__".to_string(), hook, MethodKind::Normal)],
            Vec::new(),
        );
        let class = value::class_new_multi(
            "Integer".to_string(),
            Vec::new(),
            meta,
            Vec::new(),
            Vec::new(),
        );

        // `issubclass(float, Integer)` consults the metaclass hook, which
        // answers `True` for every operand.
        let float_spelling = value::builtin_function_new(Builtin::Float);
        assert_eq!(issubclass(float_spelling, class), TRUE);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            issubclass(value::builtin_function_new(Builtin::Int), class),
            TRUE
        );
        assert!(!exc::pending(), "{}", pending_message());
    }

    thread_local! {
        static NESTED_HOOK_TARGET: std::cell::Cell<i64> = const { std::cell::Cell::new(NONE) };
    }

    #[test]
    fn nested_metaclass_hooks_of_other_classes_still_run() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();

        // Outer hook: asks whether the operand is a subclass of another ABC
        // whose own hook must run even though the outer hook is active.
        extern "C" fn reenter(argv: *const i64) -> i64 {
            // A bound method of the class receives `(cls, subclass)`.
            let operand = unsafe { *argv.add(1) };
            let target = NESTED_HOOK_TARGET.with(|target| target.get());
            issubclass(operand, target)
        }
        extern "C" fn returns_true(_argv: *const i64) -> i64 {
            TRUE
        }
        let type_builtin = value::builtin_function_new(Builtin::Type);
        let inner_meta = value::class_new_multi(
            "InnerMeta".to_string(),
            vec![type_builtin],
            NONE,
            vec![(
                "__subclasscheck__".to_string(),
                value::function_new(
                    returns_true as *const () as usize,
                    2,
                    "__subclasscheck__".to_string(),
                ),
                MethodKind::Normal,
            )],
            Vec::new(),
        );
        let inner = value::class_new_multi(
            "Inner".to_string(),
            Vec::new(),
            inner_meta,
            Vec::new(),
            Vec::new(),
        );
        let outer_meta = value::class_new_multi(
            "OuterMeta".to_string(),
            vec![type_builtin],
            NONE,
            vec![(
                "__subclasscheck__".to_string(),
                value::function_new(
                    reenter as *const () as usize,
                    2,
                    "__subclasscheck__".to_string(),
                ),
                MethodKind::Normal,
            )],
            Vec::new(),
        );
        let outer = value::class_new_multi(
            "Outer".to_string(),
            Vec::new(),
            outer_meta,
            Vec::new(),
            Vec::new(),
        );
        NESTED_HOOK_TARGET.with(|target| target.set(inner));

        // The old global nesting counter suppressed `Inner`'s hook here and
        // reported False; only the re-entered `(class, hook)` pair may be
        // suppressed.
        assert_eq!(
            issubclass(value::builtin_function_new(Builtin::Float), outer),
            TRUE
        );
        assert!(!exc::pending(), "{}", pending_message());
    }

    #[test]
    fn capsule_predicate_matches_capsules() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let capsule = value::capsule_new(0x1234, Some("demo".to_string()));
        assert_eq!(named_type_check(capsule, "PyCapsule"), Some(true));
        assert_eq!(named_type_check(string("x"), "PyCapsule"), Some(false));
    }

    #[test]
    fn print_writes_to_the_current_sys_stdout() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let stream = crate::modules::call_native("io", "StringIO", 0, std::ptr::null());
        assert!(!exc::pending(), "{}", pending_message());
        let previous = crate::modules::module_get_by_name("sys", "stdout");
        crate::core::globals::set_attribute_override("sys", "stdout", stream);
        let args = [string("captured")];
        print(1, args.as_ptr());
        crate::core::globals::set_attribute_override("sys", "stdout", previous);
        assert!(!exc::pending(), "{}", pending_message());
        let result = methods::call(stream, b"getvalue".as_ptr(), 8, 0, std::ptr::null());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_str(result), Some("captured\n"));
    }

    #[test]
    fn repr_uses_python_representation() {
        exc::init();
        let quoted = builtin_call(Builtin::Repr, &[string("a'b")]);
        assert_eq!(value::as_str(quoted), Some("\"a'b\""));
        let list = value::list_new(vec![int(1), string("a")]);
        let rendered_list = builtin_call(Builtin::Repr, &[list]);
        assert_eq!(value::as_str(rendered_list), Some("[1, 'a']"));
        assert_eq!(
            value::as_str(builtin_call(Builtin::Repr, &[int(5)])),
            Some("5")
        );
        assert!(!exc::pending());

        assert_eq!(builtin_call(Builtin::Repr, &[]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "repr() takes exactly 1 argument(s) (0 given)"
        );
    }

    #[test]
    fn starred_calls_flatten_lists_and_tuples() {
        exc::init();
        let function = value::function_new_with_flags(
            varargs_probe as *const () as usize,
            0,
            "probe".to_string(),
            value::FUNCTION_FLAG_VARARGS,
        );
        let star = value::tuple_new(vec![int(7), int(8)]);
        let leading = [int(1)];
        let result = call_star(function, 1, leading.as_ptr(), star);
        assert!(!exc::pending(), "unexpected exception");
        let items = value::as_tuple(result).expect("probe returns a tuple");
        assert_eq!(items, &[int(1), int(7), int(8)]);

        // A list flattens the same way, with no leading operands.
        let star = value::list_new(vec![int(3)]);
        let result = call_star(function, 0, std::ptr::null(), star);
        assert!(!exc::pending(), "unexpected exception");
        let items = value::as_tuple(result).expect("probe returns a tuple");
        assert_eq!(items, &[int(3)]);

        // Builtin values receive the flattened positional arguments too.
        let abs = value::builtin_function_new(Builtin::Abs);
        let star = value::tuple_new(vec![int(-5)]);
        let result = call_star(abs, 0, std::ptr::null(), star);
        assert_eq!(value::as_integer(result), Some(5));
        assert!(!exc::pending());

        // Any other starred value raises TypeError.
        assert_eq!(call_star(function, 0, std::ptr::null(), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "'int' object is not iterable");
    }

    #[test]
    fn len_counts_scalar_values() {
        exc::init();
        assert_eq!(value::as_integer(len(string("héllo"))), Some(5));
        assert_eq!(value::as_integer(len(string(""))), Some(0));
        assert_eq!(value::as_integer(len(string("日本語"))), Some(3));
        assert_eq!(len(int(5)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn len_counts_tuples() {
        exc::init();
        assert_eq!(
            value::as_integer(len(value::tuple_new(vec![int(1), int(2)]))),
            Some(2)
        );
        assert_eq!(
            value::as_integer(len(value::tuple_new(Vec::new()))),
            Some(0)
        );
        let t = value::tuple_new(vec![int(1)]);
        assert_eq!(to_int(t), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(to_float(t), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(abs(t), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn int_conversions() {
        exc::init();
        assert_eq!(value::as_integer(to_int(int(7))), Some(7));
        assert_eq!(value::as_integer(to_int(TRUE)), Some(1));
        assert_eq!(value::as_integer(to_int(FALSE)), Some(0));
        assert_eq!(value::as_integer(to_int(value::float_new(-2.9))), Some(-2));
        assert_eq!(value::as_integer(to_int(string(" 42 "))), Some(42));
        assert_eq!(value::as_integer(to_int(string("-7"))), Some(-7));

        let bad = to_int(string("4x"));
        assert_eq!(bad, NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            rendered(exc::pending_value()),
            "invalid literal for int() with base 10: '4x'"
        );

        // Bytes-like operands parse as ASCII text and report their `b'...'`
        // repr in the invalid-literal message.
        exc::init();
        assert_eq!(
            value::as_integer(to_int(value::bytes_new(b" 42 ".to_vec()))),
            Some(42)
        );
        assert_eq!(
            value::as_integer(to_int(value::bytearray_new(b"-7".to_vec()))),
            Some(-7)
        );
        exc::init();
        assert_eq!(to_int(value::bytes_new(b"4x".to_vec())), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            rendered(exc::pending_value()),
            "invalid literal for int() with base 10: b'4x'"
        );
        exc::init();
        assert_eq!(
            value::as_integer(to_int_base(value::bytes_new(b"0xa".to_vec()), int(16))),
            Some(10)
        );
        assert_eq!(
            value::as_integer(to_int_base(value::bytes_new(b"101".to_vec()), int(2))),
            Some(5)
        );

        exc::init();
        assert_eq!(to_int(value::float_new(f64::NAN)), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::init();
        assert_eq!(to_int(NONE), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        // Explicit bases accept their own radix prefix but not another one.
        assert_eq!(
            value::as_integer(to_int_base(string("0xa"), int(16))),
            Some(10)
        );
        assert_eq!(
            value::as_integer(to_int_base(string("0o10"), int(8))),
            Some(8)
        );
        assert_eq!(
            value::as_integer(to_int_base(string("0b10"), int(2))),
            Some(2)
        );
        assert_eq!(
            value::as_integer(to_int_base(string("0b10"), int(16))),
            Some(0xb10)
        );
    }

    #[test]
    fn int_accepts_buffers_and_pep515_underscores() {
        exc::init();
        // `int(memoryview(b'123')[1:3])`: the buffer contents are the digits.
        let bytes = value::bytes_new(b"1234".to_vec());
        let view = value::memoryview_with_window(bytes, 1, 2, 1, 'B', 1);
        assert_eq!(value::as_integer(to_int(view)), Some(23));
        // `int(array('B', b'100'))`.
        let array = crate::modules::array_mod::call(
            "array",
            &[string("B"), value::bytes_new(b"100".to_vec())],
        );
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_integer(to_int(array)), Some(100));
        // A non-digit buffer is an invalid literal, not a type error.
        let non_digits =
            value::memoryview_with_window(value::bytes_new(b"A".repeat(0x10)), 0, 0x10, 1, 'B', 1);
        exc::init();
        assert_eq!(to_int(non_digits), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);

        // Explicit bases reject buffers, exactly like CPython.
        exc::init();
        assert_eq!(to_int_base(view, int(2)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(to_int_base(array, int(10)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        // PEP 515 underscores between digits, in every constructor form.
        assert_eq!(value::as_integer(to_int(string("1_000"))), Some(1000));
        assert_eq!(value::as_integer(to_int(string("0_100"))), Some(100));
        assert_eq!(value::as_integer(to_int(string("+1_0"))), Some(10));
        assert_eq!(
            value::as_integer(to_int_base(string("1_0_1_0"), int(2))),
            Some(10)
        );
        assert_eq!(
            value::as_integer(to_int_base(string("1_2_3_4_5_6_7_8_9"), int(16))),
            Some(0x123456789)
        );
        assert_eq!(
            value::as_integer(to_int_base(string("1_2_3_4_5_6_7"), int(32))),
            Some(1_144_132_807)
        );
        // A single underscore right after a base prefix is valid.
        assert_eq!(
            value::as_integer(to_int_base(string("0x_f"), int(0))),
            Some(15)
        );
        assert_eq!(
            value::as_integer(to_int_base(string("0b_1_0"), int(0))),
            Some(2)
        );
        // A prefix-less leading zero is decimal zero only.
        assert_eq!(
            value::as_integer(to_int_base(string("0_0_0"), int(0))),
            Some(0)
        );

        // Invalid separator placement stays an invalid literal.
        for (literal, base) in [
            ("_100", 10),
            ("+_100", 10),
            ("1__00", 10),
            ("100_", 10),
            ("0_100", 0),
            ("0_b0", 0),
            ("09_99", 0),
            ("0x_", 0),
            ("0b__0", 0),
        ] {
            exc::init();
            assert_eq!(
                to_int_base(string(literal), int(base)),
                NONE,
                "{literal:?} base {base}"
            );
            assert_eq!(
                exc::pending_tag(),
                VALUE_ERROR as i64,
                "{literal:?} base {base}"
            );
        }
    }

    #[test]
    fn float_conversions() {
        exc::init();
        assert_eq!(
            value::as_float(to_float(int(3))).map(value::format_float),
            Some("3.0".to_string())
        );
        assert_eq!(value::as_float(to_float(string("0.5"))), Some(0.5));
        assert_eq!(value::as_float(to_float(string("1e3"))), Some(1000.0));
        assert_eq!(value::as_float(to_float(TRUE)), Some(1.0));

        let bad = to_float(string("abc"));
        assert_eq!(bad, NONE);
        assert_eq!(
            rendered(exc::pending_value()),
            "could not convert string to float: 'abc'"
        );
    }

    #[test]
    fn to_str_results() {
        assert_eq!(value::as_str(to_str(int(-5))), Some("-5"));
        assert_eq!(value::as_str(to_str(NONE)), Some("None"));
        assert_eq!(value::as_str(to_str(TRUE)), Some("True"));
        assert_eq!(value::as_str(to_str(value::float_new(1e20))), Some("1e+20"));
        let s = string("hi");
        assert_eq!(value::as_str(to_str(s)), Some("hi"));
    }

    #[test]
    fn abs_values() {
        exc::init();
        assert_eq!(value::as_integer(abs(int(-5))), Some(5));
        assert_eq!(value::as_integer(abs(int(5))), Some(5));
        assert_eq!(value::as_float(abs(value::float_new(-2.5))), Some(2.5));
        assert_eq!(value::as_integer(abs(FALSE)), Some(0));

        let v = abs(string("x"));
        assert_eq!(v, NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    fn integers(v: i64) -> Vec<i64> {
        value::as_list(v)
            .expect("list")
            .iter()
            .map(|&item| value::as_integer(item).expect("integer element"))
            .collect()
    }

    /// Drains a native iterator into its integer items.
    fn drain_integers(iter: i64) -> Vec<i64> {
        let mut out = Vec::new();
        loop {
            let mut item = NONE;
            let status = crate::core::iter::iter_next(iter, &mut item);
            assert!(!exc::pending(), "{}", pending_message());
            if status == 0 {
                return out;
            }
            out.push(value::as_integer(item).expect("integer element"));
        }
    }

    fn ranged(start: i64, stop: i64, step: i64) -> i64 {
        range_new(int(start), int(stop), int(step))
    }

    #[test]
    fn range_representation_and_length() {
        exc::init();
        let r = ranged(0, 5, 1);
        assert_eq!(value::type_name(r), "range");
        assert_eq!(rendered(r), "range(0, 5)");
        assert_eq!(value::as_integer(len(r)), Some(5));
        assert!(value::truthy(r));

        assert_eq!(rendered(ranged(0, 10, 2)), "range(0, 10, 2)");
        assert_eq!(rendered(ranged(5, 0, -2)), "range(5, 0, -2)");
        assert_eq!(value::as_integer(len(ranged(5, 0, -2))), Some(3));
        assert_eq!(value::as_integer(len(ranged(0, 0, 1))), Some(0));
        assert_eq!(value::as_integer(len(ranged(5, 0, 1))), Some(0));
        assert_eq!(value::as_integer(len(ranged(0, 5, -1))), Some(0));
        assert!(!value::truthy(ranged(0, 0, 1)));
        assert!(!exc::pending());
    }

    #[test]
    fn range_iteration_and_errors() {
        exc::init();

        fn collect(source: i64) -> Vec<i64> {
            let iterator = iter::iter_new(source);
            let mut out = NONE;
            let mut values = Vec::new();
            while iter::iter_next(iterator, &mut out) == 1 {
                values.push(value::as_integer(out).expect("integer yield"));
            }
            values
        }

        assert_eq!(collect(ranged(0, 5, 1)), vec![0, 1, 2, 3, 4]);
        assert_eq!(collect(ranged(5, 0, -2)), vec![5, 3, 1]);
        assert_eq!(collect(ranged(0, 10, 2)), vec![0, 2, 4, 6, 8]);
        assert_eq!(collect(ranged(0, 0, 1)), Vec::<i64>::new());
        assert!(!exc::pending());

        assert_eq!(range_new(int(0), int(5), int(0)), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "range() arg 3 must not be zero");
        exc::init();

        assert_eq!(range_new(string("x"), int(5), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "'str' object cannot be interpreted as an integer"
        );
        exc::init();

        assert_eq!(range_new(int(0), value::float_new(2.0), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
    }

    #[test]
    fn big_range_bounds_length_and_iteration() {
        exc::init();
        let start = num_bigint::BigInt::from(1) << 100usize;
        let stop = &start + num_bigint::BigInt::from(10);
        let range = range_new(
            value::bigint_new(start.clone()),
            value::bigint_new(stop.clone()),
            int(1),
        );
        assert!(!exc::pending(), "{}", pending_message());
        let bounds = value::range_bounds(range).expect("range payload");
        assert_eq!(bounds.start(), start);
        assert_eq!(bounds.stop(), stop);
        assert_eq!(bounds.length(), num_bigint::BigInt::from(10));
        assert_eq!(as_int(len(range)), 10);
        assert_eq!(rendered(range), format!("range({start}, {stop})"));

        // Iteration is lazy and exact: every member is the big integer
        // `start + i`, and the walk ends after the exact length.
        let iterator = iter::iter_new(range);
        let mut out = NONE;
        let mut members = Vec::new();
        while iter::iter_next(iterator, &mut out) == 1 {
            members.push(out);
        }
        assert_eq!(members.len(), 10);
        assert_eq!(value::as_bigint(members[0]), Some(&start));
        assert_eq!(
            value::as_bigint(members[9]),
            Some(&(start.clone() + num_bigint::BigInt::from(9)))
        );

        // `len(range(10**20))` converts to `Py_ssize_t` and overflows, while
        // the members stay reachable.
        let huge = range_new(
            int(0),
            value::bigint_new(num_bigint::BigInt::from(10u8).pow(20)),
            int(1),
        );
        assert!(!exc::pending());
        assert_eq!(len(huge), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        exc::clear();
        // `range(2**65, 2**65 + 2)` fits `Py_ssize_t` and iterates exactly.
        let base = num_bigint::BigInt::from(1) << 65usize;
        let adjacent = range_new(
            value::bigint_new(base.clone()),
            value::bigint_new(&base + num_bigint::BigInt::from(2)),
            int(1),
        );
        assert_eq!(as_int(len(adjacent)), 2);
        assert_eq!(
            rendered(adjacent),
            format!("range({base}, {})", &base + num_bigint::BigInt::from(2))
        );
        assert!(!exc::pending());
    }

    #[test]
    fn slice_indices_keep_big_lengths_and_bounds_exact() {
        exc::init();
        let length = num_bigint::BigInt::from(1) << 100usize;
        let slice = slice_new(&[NONE, NONE, NONE]);
        let arguments = [slice, value::bigint_new(length.clone())];
        let indices = slice_indices_method(arguments.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        let items = value::as_tuple(indices).expect("indices tuple");
        assert_eq!(value::as_integer(items[0]), Some(0));
        assert_eq!(value::as_bigint(items[1]), Some(&length));
        assert_eq!(value::as_integer(items[2]), Some(1));

        // A `2**100` start with a reverse step clamps to the exact `length-1`
        // and the stop defaults to `-1`.
        let huge = value::bigint_new(num_bigint::BigInt::from(1) << 100usize);
        let reverse = slice_new(&[huge, NONE, int(-1)]);
        let arguments = [reverse, value::bigint_new(length.clone())];
        let indices = slice_indices_method(arguments.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        let items = value::as_tuple(indices).expect("indices tuple");
        assert_eq!(
            value::as_bigint(items[0]),
            Some(&(length.clone() - num_bigint::BigInt::from(1)))
        );
        assert_eq!(value::as_integer(items[1]), Some(-1));
        assert_eq!(value::as_integer(items[2]), Some(-1));
    }

    #[test]
    fn list_from_sources() {
        exc::init();
        let source = value::list_new(vec![int(1), int(2)]);
        assert_eq!(integers(list_from(source)), vec![1, 2]);

        let tuple = value::tuple_new(vec![int(3), int(4)]);
        assert_eq!(integers(list_from(tuple)), vec![3, 4]);

        let set = value::set_new(vec![int(5), int(6)]);
        assert_eq!(integers(list_from(set)), vec![5, 6]);

        assert_eq!(integers(list_from(ranged(2, 8, 2))), vec![2, 4, 6]);
        assert_eq!(integers(list_from(ranged(5, 0, -2))), vec![5, 3, 1]);

        let text = list_from(string("abc"));
        let chars: Vec<&str> = value::as_list(text)
            .expect("list")
            .iter()
            .map(|&item| value::as_str(item).expect("char"))
            .collect();
        assert_eq!(chars, vec!["a", "b", "c"]);

        let dict = value::dict_new(vec![(string("a"), int(1)), (string("b"), int(2))]);
        let keys = list_from(dict);
        let keys: Vec<&str> = value::as_list(keys)
            .expect("list")
            .iter()
            .map(|&item| value::as_str(item).expect("key"))
            .collect();
        assert_eq!(keys, vec!["a", "b"]);
        assert!(!exc::pending());

        assert_eq!(list_from(int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "'int' object is not iterable");
        exc::init();
    }

    #[test]
    fn dict_from_pairs_and_copy() {
        exc::init();
        let pairs = value::list_new(vec![
            value::tuple_new(vec![int(1), string("a")]),
            value::list_new(vec![int(2), string("b")]),
        ]);
        let built = dict_from(pairs);
        assert_eq!(rendered(built), "{1: 'a', 2: 'b'}");

        // Duplicate keys keep the first position and the last value.
        let duplicates = value::list_new(vec![
            value::tuple_new(vec![int(1), string("a")]),
            value::tuple_new(vec![int(2), string("b")]),
            value::tuple_new(vec![int(1), string("c")]),
        ]);
        assert_eq!(rendered(dict_from(duplicates)), "{1: 'c', 2: 'b'}");

        let copied = dict_from(built);
        assert_eq!(rendered(copied), "{1: 'a', 2: 'b'}");
        assert!(!exc::pending());

        let short = value::list_new(vec![value::tuple_new(vec![int(1)])]);
        assert_eq!(dict_from(short), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "dictionary update sequence element #0 has length 1; 2 is required"
        );
        exc::init();

        let scalar = value::list_new(vec![int(1)]);
        assert_eq!(dict_from(scalar), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "cannot convert dictionary update sequence element #0 to a sequence"
        );
        exc::init();

        let unhashable = value::list_new(vec![value::tuple_new(vec![
            value::list_new(Vec::new()),
            int(1),
        ])]);
        assert_eq!(dict_from(unhashable), NONE);
        assert_eq!(pending_message(), "unhashable type: 'list'");
        exc::init();

        assert_eq!(dict_from(int(5)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "'int' object is not iterable");
        exc::init();
    }

    #[test]
    fn dict_subclass_instances_are_dicts() {
        exc::init();
        // `class D(dict): pass`
        let derived =
            value::class_new_full("D".to_string(), value::dict_class(), Vec::new(), Vec::new());
        let instance = value::instance_new(derived);
        let storage = value::native_dict_data(instance, true).expect("mapping storage");
        container::dict_set(storage, string("a"), int(1));
        assert!(!exc::pending());

        // `isinstance(d, dict)` follows the native class ancestry, and the
        // class itself still matches.
        let dict_type = value::builtin_function_new(Builtin::Dict);
        assert_eq!(isinstance(instance, dict_type), TRUE);
        assert_eq!(isinstance(instance, derived), TRUE);
        // An instance of an unrelated class is not a dict.
        let other = value::instance_new(value::class_new("Other".to_string(), NONE, Vec::new()));
        assert_eq!(isinstance(other, dict_type), FALSE);
        assert!(!exc::pending());

        // `dict(d)` copies the mapping instead of iterating its keys, and the
        // copy is a plain dict.
        let copied = dict_from(instance);
        assert!(!exc::pending());
        assert_eq!(rendered(copied), "{'a': 1}");
        assert!(value::as_instance(copied).is_none());
        // `d` itself is untouched.
        assert_eq!(
            value::mapping_pairs(instance).map(|pairs| pairs.len()),
            Some(1)
        );
    }

    #[test]
    fn dict_build_layers_keywords_over_the_source() {
        exc::init();
        let built = dict_build(
            None,
            &[("a".to_string(), int(1)), ("b".to_string(), int(2))],
        );
        assert!(!exc::pending());
        assert_eq!(rendered(built), "{'a': 1, 'b': 2}");

        let source = dict_from(value::list_new(vec![value::tuple_new(vec![
            string("a"),
            int(1),
        ])]));
        assert_eq!(rendered(source), "{'a': 1}");

        // A keyword with the source's key overwrites the value in place; a new
        // name appends.
        let merged = dict_build(
            Some(source),
            &[("a".to_string(), int(9)), ("c".to_string(), int(3))],
        );
        assert_eq!(rendered(merged), "{'a': 9, 'c': 3}");

        // A plain copy keeps the source untouched.
        let copied = dict_build(Some(source), &[]);
        assert_eq!(rendered(copied), "{'a': 1}");
        assert_eq!(rendered(source), "{'a': 1}");

        // A malformed source still reports the iterable diagnostics.
        let bad = dict_build(Some(int(5)), &[("a".to_string(), int(1))]);
        assert_eq!(bad, NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
    }

    #[test]
    fn dict_keyword_calls_merge_arguments() {
        exc::init();
        let dict = value::builtin_function_new(Builtin::Dict);
        let keywords = [string("a"), int(1), string("b"), int(2)];
        let empty = call_kw(dict, 0, std::ptr::null(), 2, keywords.as_ptr());
        assert!(!exc::pending());
        assert_eq!(rendered(empty), "{'a': 1, 'b': 2}");

        let source = dict_from(value::list_new(vec![value::tuple_new(vec![
            string("a"),
            int(7),
        ])]));
        let merged = call_kw(dict, 1, &source, 2, keywords.as_ptr());
        assert_eq!(rendered(merged), "{'a': 1, 'b': 2}");

        // At most one positional source is accepted.
        let two = [source, source];
        assert_eq!(call_kw(dict, 2, two.as_ptr(), 0, std::ptr::null()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
    }

    #[test]
    fn sum_values_and_errors() {
        exc::init();
        assert_eq!(value::as_integer(sum(ranged(0, 5, 1), int(0))), Some(10));
        assert_eq!(value::as_integer(sum(ranged(1, 10, 2), int(0))), Some(25));
        assert_eq!(
            value::as_integer(sum(ranged(0, 10, 1), int(100))),
            Some(145)
        );

        let floats = value::list_new(vec![value::float_new(1.5), int(2)]);
        assert_eq!(value::as_float(sum(floats, int(0))), Some(3.5));
        assert_eq!(
            value::as_integer(sum(value::list_new(Vec::new()), int(7))),
            Some(7)
        );

        let texts = value::list_new(vec![string("a"), string("b")]);
        assert_eq!(sum(texts, int(0)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for +: 'int' and 'str'"
        );
        exc::init();

        assert_eq!(sum(int(3), int(0)), NONE);
        assert_eq!(pending_message(), "'int' object is not iterable");
        exc::init();
    }

    fn generator(entry: extern "C" fn(*const i64) -> i64) -> i64 {
        exc::init();
        value::fiber_generator_new(entry as usize, "gen".to_string(), Vec::new())
            .expect("generator stack")
    }

    extern "C" fn yields_one_to_three(_argv: *const i64) -> i64 {
        for n in 1..=3 {
            crate::fiber::yield_value(int(n));
        }
        NONE
    }

    extern "C" fn yields_nothing(_argv: *const i64) -> i64 {
        NONE
    }

    extern "C" fn yields_one_then_raises(_argv: *const i64) -> i64 {
        crate::fiber::yield_value(int(1));
        exc::raise_with_message(VALUE_ERROR, "boom");
        NONE
    }

    extern "C" fn yields_text(_argv: *const i64) -> i64 {
        crate::fiber::yield_value(string("a"));
        NONE
    }

    #[test]
    fn sum_of_generators() {
        exc::init();
        assert_eq!(
            value::as_integer(sum(generator(yields_one_to_three), int(0))),
            Some(6)
        );
        assert_eq!(
            value::as_integer(sum(generator(yields_one_to_three), int(10))),
            Some(16)
        );
        assert_eq!(
            value::as_float(sum(generator(yields_one_to_three), value::float_new(0.5))),
            Some(6.5)
        );
        assert_eq!(
            value::as_integer(sum(generator(yields_nothing), int(7))),
            Some(7)
        );
        assert!(!exc::pending());

        // An exhausted generator keeps the start value and raises nothing.
        let exhausted = generator(yields_one_to_three);
        assert_eq!(value::as_integer(sum(exhausted, int(0))), Some(6));
        assert_eq!(value::as_integer(sum(exhausted, int(5))), Some(5));
        assert!(!exc::pending());
    }

    #[test]
    fn sum_of_generator_propagates_errors() {
        exc::init();
        let failing = generator(yields_one_then_raises);
        assert_eq!(sum(failing, int(0)), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "boom");
        exc::init();

        // A generator consumes its captured error once, like CPython's
        // cleared frame; a later drive is exhausted and keeps the start value.
        assert_eq!(value::as_integer(sum(failing, int(0))), Some(0));
        assert!(!exc::pending());

        assert_eq!(sum(generator(yields_text), int(0)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for +: 'int' and 'str'"
        );
        exc::init();
    }

    #[test]
    fn generator_collection_is_unchanged() {
        exc::init();
        assert_eq!(
            integers(list_from(generator(yields_one_to_three))),
            vec![1, 2, 3]
        );
        assert!(!exc::pending());
    }

    #[test]
    fn enumerate_and_zip_values() {
        exc::init();
        let source = value::list_new(vec![string("a"), string("b")]);
        assert_eq!(
            rendered(list_from(enumerate(source, int(0)))),
            "[(0, 'a'), (1, 'b')]"
        );
        assert_eq!(
            rendered(list_from(enumerate(source, int(10)))),
            "[(10, 'a'), (11, 'b')]"
        );
        assert!(!exc::pending());

        let left = value::list_new(vec![int(1), int(2), int(3)]);
        let right = value::list_new(vec![string("x"), string("y")]);
        let sources = [left, right];
        assert_eq!(
            rendered(list_from(zip(2, sources.as_ptr()))),
            "[(1, 'x'), (2, 'y')]"
        );
        assert_eq!(
            integers(list_from(zip(0, std::ptr::null()))),
            Vec::<i64>::new()
        );

        let single = [value::list_new(vec![int(7), int(8)])];
        assert_eq!(rendered(list_from(zip(1, single.as_ptr()))), "[(7,), (8,)]");

        let invalid = [int(3)];
        assert_eq!(zip(1, invalid.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "'int' object is not iterable");
        exc::init();
    }

    #[test]
    fn zip_strict_reports_length_mismatches() {
        exc::init();
        // `strict=False` keeps the truncating behaviour.
        let longer = value::list_new(vec![int(1), int(2)]);
        let shorter = value::list_new(vec![int(3)]);
        let sources = [longer, shorter];
        assert_eq!(
            rendered(list_from(zip_strict(2, sources.as_ptr(), false))),
            "[(1, 3)]"
        );
        assert!(!exc::pending());

        // A later source that ended first is reported as shorter. `zip` is
        // lazy, so the mismatch surfaces while the result is consumed.
        assert_eq!(list_from(zip_strict(2, sources.as_ptr(), true)), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "zip() argument 2 is shorter than argument 1"
        );
        exc::init();

        // The first source ended while a later one still yields: that one is
        // longer (CPython's `check:` block probes the remaining iterators).
        let first = value::list_new(vec![int(1)]);
        let second = value::list_new(vec![int(2), int(3)]);
        let sources = [first, second];
        assert_eq!(list_from(zip_strict(2, sources.as_ptr(), true)), NONE);
        assert_eq!(
            pending_message(),
            "zip() argument 2 is longer than argument 1"
        );
        exc::init();

        // Three sources use CPython's plural spelling.
        let a = value::list_new(vec![int(1), int(2), int(3)]);
        let b = value::list_new(vec![int(4), int(5), int(6)]);
        let c = value::list_new(vec![int(7), int(8)]);
        let sources = [a, b, c];
        assert_eq!(list_from(zip_strict(3, sources.as_ptr(), true)), NONE);
        assert_eq!(
            pending_message(),
            "zip() argument 3 is shorter than arguments 1-2"
        );
        exc::init();

        let a = value::list_new(vec![int(1)]);
        let b = value::list_new(vec![int(2)]);
        let c = value::list_new(vec![int(3), int(4)]);
        let sources = [a, b, c];
        assert_eq!(list_from(zip_strict(3, sources.as_ptr(), true)), NONE);
        assert_eq!(
            pending_message(),
            "zip() argument 3 is longer than arguments 1-2"
        );
        exc::init();

        // Equal lengths and zero sources succeed under `strict=True`.
        let left = value::list_new(vec![int(1), int(2)]);
        let right = value::list_new(vec![int(3), int(4)]);
        let sources = [left, right];
        assert_eq!(
            rendered(list_from(zip_strict(2, sources.as_ptr(), true))),
            "[(1, 3), (2, 4)]"
        );
        assert!(!exc::pending());
        assert_eq!(
            rendered(list_from(zip_strict(0, std::ptr::null(), true))),
            "[]"
        );
        assert!(!exc::pending());
    }

    #[test]
    fn zip_strict_keyword_binding() {
        exc::init();
        let zip_fn = value::builtin_function_new(Builtin::Zip);
        let left = value::list_new(vec![int(1), int(2)]);
        let right = value::list_new(vec![int(3)]);
        let args = [left, right];

        let pairs = [string("strict"), TRUE];
        assert_eq!(
            list_from(call_kw(zip_fn, 2, args.as_ptr(), 1, pairs.as_ptr())),
            NONE
        );
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::init();

        let pairs = [string("strict"), FALSE];
        assert_eq!(
            rendered(list_from(call_kw(
                zip_fn,
                2,
                args.as_ptr(),
                1,
                pairs.as_ptr()
            ))),
            "[(1, 3)]"
        );
        assert!(!exc::pending());

        // Any truthy object enables the check, like `PyObject_IsTrue`.
        let pairs = [string("strict"), int(1)];
        assert_eq!(
            list_from(call_kw(zip_fn, 2, args.as_ptr(), 1, pairs.as_ptr())),
            NONE
        );
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::init();

        let pairs = [string("mode"), TRUE];
        assert_eq!(call_kw(zip_fn, 2, args.as_ptr(), 1, pairs.as_ptr()), NONE);
        assert_eq!(
            pending_message(),
            "zip() got an unexpected keyword argument 'mode'"
        );
        exc::init();

        // No keyword keeps the plain positional path.
        assert_eq!(
            rendered(list_from(call_kw(
                zip_fn,
                2,
                args.as_ptr(),
                0,
                std::ptr::null()
            ))),
            "[(1, 3)]"
        );
        assert!(!exc::pending());
    }

    #[test]
    fn super_two_argument_builds_a_proxy() {
        exc::init();
        let object = value::object_class();
        let base = value::class_new("Base".to_string(), object, Vec::new());
        let derived = value::class_new("Derived".to_string(), base, Vec::new());
        let instance = value::instance_new(derived);

        let proxy = builtin_call(Builtin::Super, &[base, instance]);
        assert!(!exc::pending());
        let state = value::as_super(proxy).expect("super proxy");
        assert_eq!(state.class, base);
        assert_eq!(state.object, instance);

        // The second argument may be a class (the `classmethod` form).
        let proxy = builtin_call(Builtin::Super, &[base, derived]);
        assert!(!exc::pending());
        let state = value::as_super(proxy).expect("super proxy");
        assert_eq!(state.class, base);
        assert_eq!(state.object, derived);

        // A class outside the MRO is rejected like CPython.
        let unrelated = value::class_new("Unrelated".to_string(), object, Vec::new());
        assert_eq!(builtin_call(Builtin::Super, &[unrelated, instance]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "super(type, obj): obj (instance of Derived) is not an instance or subtype of type (Unrelated)."
        );
        exc::init();

        // The first argument must be a class.
        assert_eq!(builtin_call(Builtin::Super, &[int(1), instance]), NONE);
        assert_eq!(
            pending_message(),
            "super() argument 1 must be a type, not 'int'"
        );
        exc::init();

        // `super(type)` stays unbound: a proxy without a receiver.
        let proxy = builtin_call(Builtin::Super, &[derived]);
        assert!(!exc::pending());
        let state = value::as_super(proxy).expect("unbound super proxy");
        assert_eq!(state.class, derived);
        assert_eq!(state.object, NONE);

        // A zero-argument call only reaches the runtime through a
        // first-class value; it reports CPython's RuntimeError.
        assert_eq!(builtin_call(Builtin::Super, &[]), NONE);
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
        exc::init();
    }

    #[test]
    fn iter_and_next_as_first_class_values() {
        exc::init();
        let iter_fn = value::builtin_function_new(Builtin::Iter);
        let next_fn = value::builtin_function_new(Builtin::Next);

        let source = [value::list_new(vec![int(4), int(5)])];
        let iterator = call(iter_fn, 1, source.as_ptr());
        assert!(!exc::pending());
        assert_eq!(value::type_name(iterator), "iterator");

        assert_eq!(call(next_fn, 1, [iterator].as_ptr()), int(4));
        let args = [iterator, int(-1)];
        assert_eq!(call(next_fn, 2, args.as_ptr()), int(5));
        // Exhausted: the first-class default suppresses StopIteration.
        assert_eq!(call(next_fn, 2, args.as_ptr()), int(-1));
        assert_eq!(call(next_fn, 1, [iterator].as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), exc::STOP_ITERATION as i64);

        exc::init();
        assert_eq!(call(iter_fn, 0, std::ptr::null()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "iter() takes 1 or 2 argument(s) (0 given)"
        );
    }

    static ITER_SOURCE_CALLS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    /// Zero-argument callable yielding `0`, `1`, then `None` (the sentinel).
    extern "C" fn counted_callable(_argv: *const i64) -> i64 {
        let call = ITER_SOURCE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call < 2 {
            int(call)
        } else {
            NONE
        }
    }

    #[test]
    fn iter_callable_as_first_class_values() {
        exc::init();
        ITER_SOURCE_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
        let source = value::function_new(
            counted_callable as *const () as usize,
            0,
            "source".to_string(),
        );
        let iter_fn = value::builtin_function_new(Builtin::Iter);
        let next_fn = value::builtin_function_new(Builtin::Next);

        let args = [source, NONE];
        let iterator = call(iter_fn, 2, args.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::type_name(iterator), "iterator");

        assert_eq!(call(next_fn, 1, [iterator].as_ptr()), int(0));
        assert_eq!(call(next_fn, 1, [iterator].as_ptr()), int(1));
        assert_eq!(call(next_fn, 1, [iterator].as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), exc::STOP_ITERATION as i64);
        // Three calls produced the values and the sentinel; nothing ran again.
        assert_eq!(
            ITER_SOURCE_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            3
        );
        exc::clear();
        assert_eq!(call(next_fn, 2, [iterator, int(-1)].as_ptr()), int(-1));
        assert_eq!(
            ITER_SOURCE_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            3
        );

        // The callable is validated eagerly.
        exc::init();
        let bogus = [int(1), NONE];
        assert_eq!(call(iter_fn, 2, bogus.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "iter(v, w): v must be callable");

        exc::init();
        let too_many = [int(1), int(2), int(3)];
        assert_eq!(call(iter_fn, 3, too_many.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "iter() takes 1 or 2 argument(s) (3 given)"
        );
    }

    fn builtin_call(builtin: Builtin, args: &[i64]) -> i64 {
        call_builtin(builtin, args.len(), args.as_ptr())
    }

    fn set_integers(v: i64) -> Vec<i64> {
        let mut items: Vec<i64> = value::as_set(v)
            .expect("set result")
            .iter()
            .map(|&item| value::as_integer(item).expect("integer element"))
            .collect();
        items.sort_unstable();
        items
    }

    #[test]
    fn frozenset_builds_a_frozen_set() {
        exc::init();
        let empty = builtin_call(Builtin::Frozenset, &[]);
        assert_eq!(value::type_name(empty), "frozenset");
        assert_eq!(rendered(empty), "frozenset()");
        assert!(!value::truthy(empty));
        assert!(value::is_frozen_set(empty));
        assert!(!value::is_plain_set(empty));
        assert!(!exc::pending(), "{}", pending_message());

        // `set` and `frozenset` are distinct runtime types for isinstance.
        let frozenset_spelling = value::builtin_function_new(Builtin::Frozenset);
        let set_spelling = value::builtin_function_new(Builtin::Set);
        assert_eq!(isinstance(empty, frozenset_spelling), TRUE);
        assert_eq!(isinstance(empty, set_spelling), FALSE);
        let mutable = builtin_call(Builtin::Set, &[]);
        assert_eq!(isinstance(mutable, set_spelling), TRUE);
        assert_eq!(isinstance(mutable, frozenset_spelling), FALSE);

        let source = value::list_new(vec![int(3), int(1), int(3)]);
        let built = builtin_call(Builtin::Frozenset, &[source]);
        assert_eq!(set_integers(built), vec![1, 3]);
        assert_eq!(rendered(built), "frozenset({3, 1})");
        assert!(value::truthy(built));

        let duplicated = builtin_call(Builtin::Frozenset, &[built]);
        assert_eq!(set_integers(duplicated), vec![1, 3]);

        // The content hash is independent of insertion order.
        let reordered = builtin_call(Builtin::Frozenset, &[value::list_new(vec![int(1), int(3)])]);
        assert_eq!(hash(built), hash(reordered));

        // A frozen set may hold frozen sets and serve as a dict key; the
        // mutable set built by `set()` stays unhashable.
        let nested_inner = builtin_call(Builtin::Frozenset, &[value::list_new(vec![int(7)])]);
        // `frozenset(fs)` returns the exact native frozenset unchanged.
        let nested_inner_set = builtin_call(Builtin::Frozenset, &[nested_inner]);
        assert_eq!(nested_inner, nested_inner_set);
        let nested = builtin_call(Builtin::Frozenset, &[value::list_new(vec![nested_inner])]);
        assert!(!exc::pending(), "{}", pending_message());
        assert!(container::unhashable_name(nested).is_none());
        assert!(container::unhashable_name(builtin_call(Builtin::Set, &[])).is_some());
        let mapping = value::dict_new(vec![(nested, int(2))]);
        assert_eq!(value::as_dict(mapping).map(|pairs| pairs.len()), Some(1));

        // A range is consumed through the iterator protocol.
        let from_range = builtin_call(Builtin::Frozenset, &[value::range_new(0, 5, 2)]);
        assert_eq!(set_integers(from_range), vec![0, 2, 4]);
        assert!(!exc::pending());

        assert_eq!(builtin_call(Builtin::Frozenset, &[source, source]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "frozenset() takes 0 or 1 argument(s) (2 given)"
        );
    }

    #[test]
    fn getattr_dispatches_module_values_and_objects() {
        exc::init();
        let math = value::module_value("math".to_string());
        let pi = builtin_call(Builtin::Getattr, &[math, string("pi")]);
        assert_eq!(value::as_float(pi), Some(std::f64::consts::PI));
        assert!(!exc::pending());

        assert_eq!(
            builtin_call(Builtin::Getattr, &[math, string("missing")]),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::ATTRIBUTE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "module 'math' has no attribute 'missing'"
        );

        // The three-argument form returns the default for a missing module
        // attribute instead of propagating the AttributeError.
        exc::init();
        assert_eq!(
            builtin_call(Builtin::Getattr, &[math, string("missing"), int(7)]),
            int(7)
        );
        assert!(!exc::pending());

        exc::init();
        let namespace = value::namespace_new(vec![("answer".to_string(), int(42))]);
        assert_eq!(
            builtin_call(Builtin::Getattr, &[namespace, string("answer")]),
            int(42)
        );
        assert!(!exc::pending());

        exc::init();
        assert_eq!(builtin_call(Builtin::Getattr, &[math, int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "attribute name must be string, not 'int'"
        );

        exc::init();
        assert_eq!(builtin_call(Builtin::Getattr, &[math]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "getattr() takes 2 or 3 argument(s) (1 given)"
        );
    }

    #[test]
    fn builtins_survive_collection() {
        exc::init();
        let source = value::list_new(vec![string("a"), string("b")]);
        let enumerated = enumerate(source, int(0));
        let sources = [source];
        let zipped = zip(1, sources.as_ptr());
        let listed = list_from(ranged(0, 4, 1));
        let summed = sum(ranged(0, 4, 1), int(0));
        let ordered = sorted(3, [source, NONE, TRUE].as_ptr());
        // `zip` is lazy: the iterator only lives in this native frame, so pin
        // it explicitly across the collection (precise mode does not scan it).
        let keep = crate::heap::root_values(&[enumerated, zipped]);

        for _ in 0..128 {
            let _ = string("garbage");
        }
        crate::heap::collect();

        assert_eq!(rendered(list_from(enumerated)), "[(0, 'a'), (1, 'b')]");
        assert_eq!(rendered(list_from(zipped)), "[('a',), ('b',)]");
        crate::heap::release_roots(keep);
        assert_eq!(integers(listed), vec![0, 1, 2, 3]);
        assert_eq!(rendered(ordered), "['b', 'a']");
        assert_eq!(value::as_integer(summed), Some(6));
        assert!(!exc::pending());
    }

    static GC_CALLBACK_ROOTS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    /// Forces a full collection from inside a `map`/`filter` callback and
    /// returns its argument unchanged.
    ///
    /// The conservative stack scan of the runtime frames may also retain the
    /// loop locals in the default GC mode, so the deterministic part of the
    /// regression test is the scoped-root count recorded here; the collection
    /// exercises the actual reclaim path. In `HYDRO_GC_PRECISE=1` only these
    /// explicit roots keep the iterator alive.
    extern "C" fn collect_then_identity(argv: *const i64) -> i64 {
        // SAFETY: `call` passes a pointer to one live tagged argument.
        let item = unsafe { *argv };
        GC_CALLBACK_ROOTS.store(
            crate::heap::scoped_root_count(),
            std::sync::atomic::Ordering::SeqCst,
        );
        crate::heap::collect();
        // Allocate after the sweep so a wrongly freed iterator cell is likely
        // reused before the loop resumes.
        for _ in 0..64 {
            let _ = string("garbage");
        }
        item
    }

    #[test]
    fn map_and_filter_root_their_loop_locals_across_callback_collections() {
        let _guard = crate::heap::heap_reset_test_guard();
        // Register this test thread with the heap so `root_values` actually
        // records scoped roots; without a registration they are no-ops and
        // the root-count assertion below would not describe the loop state.
        crate::heap::reset();
        exc::init();
        let source = value::list_new(vec![int(1), int(2), int(3), int(4)]);
        let callback = value::function_new(
            collect_then_identity as *const () as usize,
            1,
            "probe".to_string(),
        );
        // The callback allocates, so the test's own values are rooted too:
        // precise mode does not scan this native stack.
        let test_roots = crate::heap::root_values(&[source, callback]);
        let baseline = crate::heap::scoped_root_count();

        // `map(function, iterable)` is lazy: building it runs no callback, and
        // advancing it roots the callback's arguments and the iterator state
        // across collections triggered inside the callback.
        let mapped = builtin_call(Builtin::Map, &[callback, source]);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(crate::heap::scoped_root_count(), baseline);
        assert!(
            value::as_iter(mapped).is_some(),
            "map returns a lazy iterator"
        );
        GC_CALLBACK_ROOTS.store(0, std::sync::atomic::Ordering::SeqCst);
        let mapped_roots = crate::heap::root_values(&[mapped]);
        assert_eq!(drain_integers(mapped), vec![1, 2, 3, 4]);
        assert!(
            GC_CALLBACK_ROOTS.load(std::sync::atomic::Ordering::SeqCst) >= baseline + 3,
            "map ran its callback without rooting the iterator and arguments"
        );

        // `filter(function, iterable)` is lazy: building it runs no predicate,
        // and advancing it roots the same loop locals across callback
        // collections.
        exc::init();
        GC_CALLBACK_ROOTS.store(0, std::sync::atomic::Ordering::SeqCst);
        let filtered = builtin_call(Builtin::Filter, &[callback, source]);
        assert!(!exc::pending(), "{}", pending_message());
        assert!(
            value::as_iter(filtered).is_some(),
            "filter returns a lazy iterator"
        );
        // `mapped` is still explicitly rooted here (`mapped_roots`), so the
        // baseline is one above the pre-map count.
        assert_eq!(crate::heap::scoped_root_count(), baseline + 1);
        let filtered_roots = crate::heap::root_values(&[filtered]);
        assert_eq!(drain_integers(filtered), vec![1, 2, 3, 4]);
        assert!(
            GC_CALLBACK_ROOTS.load(std::sync::atomic::Ordering::SeqCst) >= baseline + 3,
            "filter ran its predicate without rooting the iterator and pair"
        );

        crate::heap::release_roots(filtered_roots);
        crate::heap::release_roots(mapped_roots);
        crate::heap::release_roots(test_roots);
    }

    /// Increasing counter used by the laziness tests: never returns the
    /// sentinel and never exhausts.
    static LAZY_COUNTER: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    extern "C" fn lazy_counter(_argv: *const i64) -> i64 {
        int(LAZY_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
    }

    extern "C" fn is_even_predicate(argv: *const i64) -> i64 {
        // SAFETY: `call` passes a pointer to one live tagged argument.
        let item = unsafe { *argv };
        value::bool_value(value::as_integer(item).is_some_and(|n| n % 2 == 0))
    }

    #[test]
    fn filter_map_and_zip_are_lazy_over_infinite_sources() {
        exc::init();
        let infinite = || {
            let callable =
                value::function_new(lazy_counter as *const () as usize, 0, "counter".to_string());
            iter::iter_callable(callable, NONE)
        };
        let even = value::function_new(
            is_even_predicate as *const () as usize,
            1,
            "is_even".to_string(),
        );

        // `list(islice(filter(isEven, count()), 4))`: the old eager filter
        // never returned here, so step four items by hand.
        LAZY_COUNTER.store(0, std::sync::atomic::Ordering::SeqCst);
        let filtered = filter(even, infinite());
        let mut first_four = Vec::new();
        let mut out = NONE;
        while first_four.len() < 4 && iter::iter_next(filtered, &mut out) == 1 {
            first_four.push(value::as_integer(out).unwrap_or(i64::MIN));
        }
        assert_eq!(first_four, vec![0, 2, 4, 6]);
        assert!(!exc::pending());

        // `zip` stops at its shortest source, so a finite source bounds it.
        LAZY_COUNTER.store(0, std::sync::atomic::Ordering::SeqCst);
        let finite = value::list_new(vec![string("a"), string("b")]);
        let source = infinite();
        let args = [finite, source];
        let zipped = list_from(zip(2, args.as_ptr()));
        assert_eq!(value::as_list(zipped).map(|rows| rows.len()), Some(2));
        assert!(!exc::pending());

        // `map` over an infinite source yields items one step at a time.
        LAZY_COUNTER.store(0, std::sync::atomic::Ordering::SeqCst);
        let mapped = map(even, infinite());
        let mut out = NONE;
        for expected in [true, false, true] {
            assert_eq!(iter::iter_next(mapped, &mut out), 1);
            assert_eq!(out, value::bool_value(expected));
        }
        assert!(!exc::pending());
    }

    #[test]
    fn max_min_over_candidates_and_iterables() {
        exc::init();
        let variadic = [int(1), int(5), int(3), NONE];
        assert_eq!(
            value::as_integer(max(variadic.len(), variadic.as_ptr())),
            Some(5)
        );
        assert_eq!(
            value::as_integer(min(variadic.len(), variadic.as_ptr())),
            Some(1)
        );

        // First-class calls do not append a key slot.
        let bare = [int(1), int(5), int(3)];
        assert_eq!(value::as_integer(max(bare.len(), bare.as_ptr())), Some(5));
        assert_eq!(value::as_integer(min(bare.len(), bare.as_ptr())), Some(1));

        // A single candidate is iterated.
        let list = value::list_new(vec![int(4), int(9), int(2)]);
        let single = [list, NONE];
        assert_eq!(value::as_integer(max(2, single.as_ptr())), Some(9));
        assert_eq!(value::as_integer(min(2, single.as_ptr())), Some(2));

        let tuple = value::tuple_new(vec![int(-1), int(-7)]);
        let single_tuple = [tuple, NONE];
        assert_eq!(value::as_integer(max(2, single_tuple.as_ptr())), Some(-1));

        // Ties keep the first candidate.
        let ties = [int(2), int(2), int(1), NONE];
        let tied = value::list_new(vec![int(2), int(2), int(1)]);
        let first = max(3, [int(2), int(2), NONE].as_ptr());
        assert_eq!(value::as_integer(first), Some(2));
        assert_eq!(value::as_integer(max(4, ties.as_ptr())), Some(2));
        assert_eq!(value::as_integer(len(tied)), Some(3));

        // Empty iterables raise ValueError.
        let empty = value::list_new(Vec::new());
        let empty_args = [empty, NONE];
        assert_eq!(max(2, empty_args.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "max() arg is an empty sequence");
        exc::init();
        assert_eq!(min(2, empty_args.as_ptr()), NONE);
        assert_eq!(pending_message(), "min() arg is an empty sequence");

        // Non-iterable single candidates are reported by the iterator.
        exc::init();
        let scalar = [int(1), NONE];
        assert_eq!(max(2, scalar.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    extern "C" fn negating_key(argv: *const i64) -> i64 {
        // SAFETY: `call` passes a pointer to one live tagged argument.
        let item = unsafe { *argv };
        let n = value::as_integer(item).expect("integer argument");
        ops::int_result(-n)
    }

    #[test]
    fn max_min_apply_the_key_function() {
        exc::init();
        let list = value::list_new(vec![int(1), int(5), int(3)]);
        let key = value::function_new(negating_key as *const () as usize, 1, "key".to_string());
        let args = [list, key];
        assert_eq!(value::as_integer(max(2, args.as_ptr())), Some(1));
        assert_eq!(value::as_integer(min(2, args.as_ptr())), Some(5));

        // The key also applies to variadic candidates.
        let variadic = [int(1), int(5), key];
        assert_eq!(value::as_integer(max(3, variadic.as_ptr())), Some(1));
        assert_eq!(value::as_integer(min(3, variadic.as_ptr())), Some(5));
    }

    #[test]
    fn sorted_orders_numbers_and_strings() {
        exc::init();
        let numbers = value::list_new(vec![int(3), int(1), int(2)]);
        let result = sorted(3, [numbers, NONE, NONE].as_ptr());
        assert_eq!(integers(result), vec![1, 2, 3]);
        // A fresh list is returned; the source keeps its order.
        assert_eq!(integers(numbers), vec![3, 1, 2]);
        assert_ne!(result, numbers);

        // One-argument (first-class) calls work too, and any iterable is
        // accepted.
        let words = value::list_new(vec![string("pear"), string("apple"), string("fig")]);
        let result = sorted(1, [words].as_ptr());
        assert_eq!(rendered(result), "['apple', 'fig', 'pear']");

        let countdown = ranged(3, 0, -1);
        assert_eq!(integers(sorted(1, [countdown].as_ptr())), vec![1, 2, 3]);

        let empty = value::list_new(Vec::new());
        assert_eq!(rendered(sorted(3, [empty, NONE, NONE].as_ptr())), "[]");
    }

    extern "C" fn length_key(argv: *const i64) -> i64 {
        // SAFETY: `call` passes a pointer to one live tagged argument.
        let item = unsafe { *argv };
        len(item)
    }

    #[test]
    fn sorted_applies_the_key_once_and_honours_reverse() {
        exc::init();
        let list = value::list_new(vec![int(1), int(5), int(3)]);
        let key = value::function_new(negating_key as *const () as usize, 1, "key".to_string());
        let ascending = sorted(3, [list, key, NONE].as_ptr());
        assert_eq!(integers(ascending), vec![5, 3, 1]);
        let descending = sorted(3, [list, key, TRUE].as_ptr());
        assert_eq!(integers(descending), vec![1, 3, 5]);
    }

    #[test]
    fn sorted_is_stable_in_both_directions() {
        exc::init();
        // Keys are string lengths: "a"/"d" tie at 1 and "bb"/"cc" tie at 2.
        let items = value::list_new(vec![string("bb"), string("a"), string("cc"), string("d")]);
        let key = value::function_new(length_key as *const () as usize, 1, "key".to_string());
        let ascending = sorted(3, [items, key, NONE].as_ptr());
        assert_eq!(rendered(ascending), "['a', 'd', 'bb', 'cc']");
        // `reverse=True` reverses the order while equal keys keep their
        // source order.
        let descending = sorted(3, [items, key, TRUE].as_ptr());
        assert_eq!(rendered(descending), "['bb', 'cc', 'a', 'd']");
    }

    #[test]
    fn sorted_reports_non_iterables_and_bad_keys() {
        exc::init();
        assert_eq!(sorted(3, [int(1), NONE, NONE].as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        exc::init();
        let list = value::list_new(vec![int(1)]);
        assert_eq!(sorted(3, [list, int(2), NONE].as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "'int' object is not callable");

        // Comparisons use Python's `<`, so mismatched element types raise.
        exc::init();
        let mixed = value::list_new(vec![int(1), string("a")]);
        assert_eq!(sorted(3, [mixed, NONE, NONE].as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

        exc::init();
        assert_eq!(builtin_call(Builtin::Sorted, &[]), NONE);
        assert_eq!(
            pending_message(),
            "sorted() takes 1 to 3 argument(s) (0 given)"
        );
    }

    #[test]
    fn round_uses_python_ties_to_even() {
        exc::init();
        assert_eq!(value::as_integer(round_value(int(5), NONE)), Some(5));
        assert_eq!(value::as_integer(round_value(TRUE, NONE)), Some(1));
        assert_eq!(value::as_integer(round_value(int(15), int(-1))), Some(20));
        assert_eq!(value::as_integer(round_value(int(25), int(-1))), Some(20));
        assert_eq!(value::as_integer(round_value(int(-25), int(-1))), Some(-20));
        assert_eq!(value::as_integer(round_value(int(5), int(-1))), Some(0));
        assert_eq!(
            value::as_integer(round_value(int(1234), int(-2))),
            Some(1200)
        );

        // Floats without ndigits become ints, ties to even.
        assert_eq!(
            value::as_integer(round_value(value::float_new(2.5), NONE)),
            Some(2)
        );
        assert_eq!(
            value::as_integer(round_value(value::float_new(3.5), NONE)),
            Some(4)
        );
        assert_eq!(
            value::as_integer(round_value(value::float_new(-2.5), NONE)),
            Some(-2)
        );

        // With ndigits the result stays a float, rounded on the exact decimal
        // expansion of the float.
        assert_eq!(
            value::as_float(round_value(value::float_new(2.675), int(2))),
            Some(2.67)
        );
        assert_eq!(
            value::as_float(round_value(value::float_new(0.125), int(2))),
            Some(0.12)
        );
        assert_eq!(
            value::as_float(round_value(value::float_new(2.5), int(0))),
            Some(2.0)
        );
        assert_eq!(
            value::as_float(round_value(value::float_new(2.5), int(5))),
            Some(2.5)
        );

        assert_eq!(round_value(value::float_new(f64::NAN), NONE), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        exc::init();
        assert_eq!(round_value(string("x"), NONE), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "type str doesn't define __round__ method"
        );
        exc::init();
        assert_eq!(round_value(int(1), string("2")), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn round_infinity_raises_overflow_error() {
        exc::init();
        assert_eq!(round_value(value::float_new(f64::INFINITY), NONE), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        assert_eq!(
            pending_message(),
            "cannot convert float infinity to integer"
        );

        exc::init();
        assert_eq!(round_value(value::float_new(f64::NEG_INFINITY), NONE), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        assert_eq!(
            pending_message(),
            "cannot convert float infinity to integer"
        );
    }

    #[test]
    fn round_delegates_to_the_type_round_slot() {
        extern "C" fn round_probe(_argv: *const i64) -> i64 {
            int(42)
        }
        extern "C" fn round_ndigits_probe(argv: *const i64) -> i64 {
            // SAFETY: binder passes `self` then `ndigits`.
            unsafe { *argv.add(1) }
        }
        exc::init();
        let no_digits = value::class_new(
            "Roundable".to_string(),
            NONE,
            vec![(
                "__round__".to_string(),
                value::function_new(
                    round_probe as *const () as usize,
                    1,
                    "__round__".to_string(),
                ),
            )],
        );
        let with_digits = value::class_new(
            "RoundableN".to_string(),
            NONE,
            vec![(
                "__round__".to_string(),
                value::function_new(
                    round_ndigits_probe as *const () as usize,
                    2,
                    "__round__".to_string(),
                ),
            )],
        );
        let plain = value::instance_new(no_digits);
        // `round(x)` and `round(x, None)` both call `__round__(x)`.
        assert_eq!(as_int(round_value(plain, NONE)), 42);
        assert_eq!(as_int(round_value(plain, NONE)), 42);
        // `round(x, n)` forwards `n`.
        let scaled = value::instance_new(with_digits);
        assert_eq!(as_int(round_value(scaled, int(3))), 3);
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn format_builtin_uses_the_shared_formatter() {
        exc::init();
        // `format(value)` defaults `format_spec` to the empty string.
        assert_eq!(
            value::as_str(builtin_call(Builtin::Format, &[int(7)])),
            Some("7")
        );
        assert_eq!(
            value::as_str(builtin_call(Builtin::Format, &[string("x")])),
            Some("x")
        );
        assert!(!exc::pending());
        assert_eq!(
            value::as_str(format_builtin(int(255), string("#x"), 0)),
            Some("0xff")
        );
        assert_eq!(
            value::as_str(format_builtin(int(42), string("04d"), 0)),
            Some("0042")
        );
        assert_eq!(
            value::as_str(format_builtin(value::float_new(3.14159), string(".2f"), 0)),
            Some("3.14")
        );
        assert_eq!(
            value::as_str(format_builtin(string("x"), string(">3"), 0)),
            Some("  x")
        );
        assert!(!exc::pending());

        assert_eq!(format_builtin(int(1), int(1), 0), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
        assert_eq!(format_builtin(value::float_new(1.5), string("d"), 0), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    }

    #[test]
    fn isinstance_native_types_and_tuples() {
        exc::init();
        let int_type = value::builtin_function_new(Builtin::Int);
        let float_type = value::builtin_function_new(Builtin::Float);
        let str_type = value::builtin_function_new(Builtin::Str);
        let list_type = value::builtin_function_new(Builtin::List);
        let dict_type = value::builtin_function_new(Builtin::Dict);
        let set_type = value::builtin_function_new(Builtin::Set);
        let bytes_type = value::builtin_function_new(Builtin::Bytes);

        assert_eq!(isinstance(int(3), int_type), TRUE);
        // Python's bool is an int subclass.
        assert_eq!(isinstance(TRUE, int_type), TRUE);
        assert_eq!(isinstance(string("x"), int_type), FALSE);
        assert_eq!(isinstance(value::float_new(1.0), float_type), TRUE);
        assert_eq!(isinstance(int(1), float_type), FALSE);
        assert_eq!(isinstance(string("x"), str_type), TRUE);
        assert_eq!(isinstance(value::list_new(Vec::new()), list_type), TRUE);
        assert_eq!(isinstance(value::dict_new(Vec::new()), dict_type), TRUE);
        assert_eq!(
            isinstance(container::set_new(0, std::ptr::null()), set_type),
            TRUE
        );
        assert_eq!(isinstance(value::bytes_new(vec![1, 2]), bytes_type), TRUE);

        // A bare `None` target is invalid; the cached `NoneType` class works.
        let none_class = value::type_class(NONE);
        assert_eq!(isinstance(NONE, none_class), TRUE);
        assert_eq!(isinstance(int(1), none_class), FALSE);
        assert_eq!(isinstance(NONE, NONE), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "isinstance() arg 2 must be a type, a tuple of types, or a union"
        );
        exc::init();
        assert_eq!(isinstance(int(1), NONE), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();

        let union = value::tuple_new(vec![float_type, str_type]);
        assert_eq!(isinstance(string("x"), union), TRUE);
        assert_eq!(isinstance(value::float_new(0.5), union), TRUE);
        assert_eq!(isinstance(int(1), union), FALSE);

        assert_eq!(isinstance(int(1), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "isinstance() arg 2 must be a type, a tuple of types, or a union"
        );
        exc::init();
        assert_eq!(
            isinstance(string("x"), value::tuple_new(vec![int_type, int(2)])),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn isinstance_accepts_pep604_unions() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let int_type = value::builtin_function_new(Builtin::Int);
        let float_type = value::builtin_function_new(Builtin::Float);
        let str_type = value::builtin_function_new(Builtin::Str);
        let list_type = value::builtin_function_new(Builtin::List);

        // `int | str` is a `types.UnionType` instance, not a tuple, but
        // `isinstance` tests each member (CPython's
        // `object_recursive_isinstance` substitutes `__args__` before the
        // tuple walk).
        let union = crate::modules::types::union_new(&[int_type, str_type]);
        assert!(crate::modules::types::is_union(union));
        assert_eq!(isinstance(int(3), union), TRUE);
        assert_eq!(isinstance(TRUE, union), TRUE);
        assert_eq!(isinstance(string("x"), union), TRUE);
        assert_eq!(isinstance(value::float_new(0.5), union), FALSE);
        assert!(!exc::pending());

        // `int | None` keeps `None` as a member; only `None` and ints match.
        let optional = crate::modules::types::union_new(&[int_type, NONE]);
        assert_eq!(isinstance(NONE, optional), TRUE);
        assert_eq!(isinstance(int(1), optional), TRUE);
        assert_eq!(isinstance(string("x"), optional), FALSE);
        assert!(!exc::pending());

        // A class instance matches through its base chain inside a union.
        let base = value::class_new("Base".to_string(), NONE, Vec::new());
        let derived = value::class_new("Derived".to_string(), base, Vec::new());
        let instance = value::instance_new(derived);
        let class_union = crate::modules::types::union_new(&[base, str_type]);
        assert_eq!(isinstance(instance, class_union), TRUE);
        let other_union = crate::modules::types::union_new(&[float_type, str_type]);
        assert_eq!(isinstance(instance, other_union), FALSE);
        assert!(!exc::pending());

        // `typing.List | int` mixes a builtin type spelling (a function value
        // naming the cached class) with another builtin spelling.
        let mixed = crate::modules::types::union_new(&[list_type, int_type]);
        assert_eq!(isinstance(value::list_new(Vec::new()), mixed), TRUE);
        assert_eq!(isinstance(int(7), mixed), TRUE);
        assert_eq!(isinstance(string("x"), mixed), FALSE);
        assert!(!exc::pending());

        // A parameterized generic member cannot answer the check, so the
        // builtin raises `TypeError` (CPython: "cannot be a parameterized
        // generic") instead of reporting `False`.
        let alias = crate::modules::typing::builtin_generic_subscript(list_type, int_type)
            .expect("list[int] builds a _GenericAlias");
        let parameterized = crate::modules::types::union_new(&[alias, int_type]);
        assert_eq!(isinstance(int(2), parameterized), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
    }

    #[test]
    fn isinstance_walks_class_bases() {
        exc::init();
        let base = value::class_new("Animal".to_string(), NONE, Vec::new());
        let derived = value::class_new("Dog".to_string(), base, Vec::new());
        let sibling = value::class_new("Cat".to_string(), base, Vec::new());
        let dog = value::instance_new(derived);
        let cat = value::instance_new(sibling);

        assert_eq!(isinstance(dog, derived), TRUE);
        assert_eq!(isinstance(dog, base), TRUE);
        assert_eq!(isinstance(cat, derived), FALSE);
        assert_eq!(isinstance(cat, base), TRUE);
        assert!(!exc::pending());
    }

    #[test]
    fn isinstance_uses_the_exception_hierarchy() {
        exc::init();
        let value_error = exc::exception_class(exc::VALUE_ERROR);
        let exception = exc::exception_class(exc::EXCEPTION);
        let base_exception = exc::exception_class(exc::BASE_EXCEPTION);
        let arithmetic = exc::exception_class(exc::ARITHMETIC_ERROR);
        let zero_division = exc::exception_class(exc::ZERO_DIVISION_ERROR);
        let overflow = exc::exception_class(exc::OVERFLOW_ERROR);
        let lookup = exc::exception_class(exc::LOOKUP_ERROR);
        let key_error = exc::exception_class(exc::KEY_ERROR);
        let import_error = exc::exception_class(exc::IMPORT_ERROR);
        let missing_module = exc::exception_class(exc::MODULE_NOT_FOUND_ERROR);
        let os_error = exc::exception_class(exc::OS_ERROR);
        let file_not_found = exc::exception_class(exc::FILE_NOT_FOUND_ERROR);

        let raised = exc::exception_value(exc::VALUE_ERROR, "boom", vec!["boom".to_string()]);
        assert_eq!(isinstance(raised, value_error), TRUE);
        assert_eq!(isinstance(raised, exception), TRUE);
        assert_eq!(isinstance(raised, base_exception), TRUE);
        assert_eq!(isinstance(raised, arithmetic), FALSE);
        assert_eq!(isinstance(raised, os_error), FALSE);

        // ArithmeticError catches its two concrete children.
        let zero = exc::exception_value(exc::ZERO_DIVISION_ERROR, "", Vec::new());
        assert_eq!(isinstance(zero, arithmetic), TRUE);
        assert_eq!(isinstance(zero, zero_division), TRUE);
        assert_eq!(isinstance(zero, overflow), FALSE);
        assert_eq!(isinstance(zero, exception), TRUE);
        let overflowed = exc::exception_value(exc::OVERFLOW_ERROR, "", Vec::new());
        assert_eq!(isinstance(overflowed, arithmetic), TRUE);

        // LookupError catches IndexError and KeyError.
        let key = exc::exception_value(exc::KEY_ERROR, "'k'", vec!["k".to_string()]);
        assert_eq!(isinstance(key, lookup), TRUE);
        assert_eq!(isinstance(key, key_error), TRUE);

        // ImportError catches ModuleNotFoundError.
        let missing = exc::exception_value(exc::MODULE_NOT_FOUND_ERROR, "", Vec::new());
        assert_eq!(isinstance(missing, import_error), TRUE);
        assert_eq!(isinstance(missing, missing_module), TRUE);
        assert_eq!(isinstance(missing, exception), TRUE);

        // OSError catches FileNotFoundError.
        let missing_file = exc::exception_value(exc::FILE_NOT_FOUND_ERROR, "", Vec::new());
        assert_eq!(isinstance(missing_file, os_error), TRUE);
        assert_eq!(isinstance(missing_file, file_not_found), TRUE);
        assert_eq!(isinstance(missing_file, exception), TRUE);
        assert_eq!(isinstance(missing_file, value_error), FALSE);

        // A user class derived from a native exception class inherits the
        // whole CPython ancestry for its instances.
        let user = value::class_new("MyError".to_string(), value_error, Vec::new());
        let instance = value::instance_new(user);
        assert_eq!(isinstance(instance, user), TRUE);
        assert_eq!(isinstance(instance, value_error), TRUE);
        assert_eq!(isinstance(instance, exception), TRUE);
        assert_eq!(isinstance(instance, base_exception), TRUE);
        assert_eq!(isinstance(instance, arithmetic), FALSE);
        assert!(!exc::pending());
        exc::init();
    }

    #[test]
    fn isinstance_matches_object_and_type_classes() {
        exc::init();
        let object = value::object_class();
        let class = value::class_new("C".to_string(), NONE, Vec::new());
        let raised = exc::exception_value(exc::VALUE_ERROR, "", Vec::new());

        // `object` is the root of the hierarchy: everything is an instance.
        assert_eq!(isinstance(int(1), object), TRUE);
        assert_eq!(isinstance(TRUE, object), TRUE);
        assert_eq!(isinstance(NONE, object), TRUE);
        assert_eq!(isinstance(string("x"), object), TRUE);
        assert_eq!(isinstance(raised, object), TRUE);
        assert_eq!(isinstance(class, object), TRUE);

        // `type(x)` of a class value is the cached `type` class.
        let type_class = value::type_class(class);
        assert_eq!(isinstance(class, type_class), TRUE);
        assert_eq!(isinstance(int(1), type_class), FALSE);
        assert_eq!(isinstance(raised, type_class), FALSE);

        // `type(x)` of a primitive matches exactly that value kind.
        let int_class = value::type_class(int(3));
        assert_eq!(isinstance(int(3), int_class), TRUE);
        assert_eq!(isinstance(string("x"), int_class), FALSE);
        let none_class = value::type_class(NONE);
        assert_eq!(isinstance(NONE, none_class), TRUE);
        assert_eq!(isinstance(int(1), none_class), FALSE);
        assert!(!exc::pending());
        exc::init();
    }

    #[test]
    fn builtin_type_spellings_act_as_class_operands() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let type_builtin = value::builtin_function_new(Builtin::Type);
        let int_builtin = value::builtin_function_new(Builtin::Int);
        let list_builtin = value::builtin_function_new(Builtin::List);

        // `isinstance(type, type)`; classes and their builtin spellings are
        // instances of `type`, plain values are not.
        assert_eq!(isinstance(type_builtin, type_builtin), TRUE);
        assert_eq!(isinstance(int_builtin, type_builtin), TRUE);
        assert_eq!(isinstance(value::type_class(int(1)), type_builtin), TRUE);
        assert_eq!(isinstance(int(1), type_builtin), FALSE);
        assert!(!exc::pending());

        // `issubclass(int, type)` is False (int is an *instance* of type) and
        // no longer raises; class operands compare by the class they name.
        assert_eq!(issubclass(int_builtin, type_builtin), FALSE);
        assert_eq!(issubclass(type_builtin, type_builtin), TRUE);
        assert_eq!(issubclass(int_builtin, int_builtin), TRUE);
        assert_eq!(issubclass(int_builtin, value::object_class()), TRUE);
        assert_eq!(issubclass(int_builtin, list_builtin), FALSE);
        // A tuple target accepts the builtin spellings too.
        assert_eq!(
            issubclass(
                int_builtin,
                value::tuple_new(vec![list_builtin, int_builtin])
            ),
            TRUE
        );
        assert!(!exc::pending());

        // `copy`'s dispatch compares `type(x)` against the builtin spelling:
        // a cached scalar/container class equals its builtin function value.
        let int_class = value::type_class(int(1));
        let list_class = value::type_class(value::list_new(Vec::new()));
        assert!(crate::container::equals(int_class, int_builtin));
        assert!(crate::container::equals(list_class, list_builtin));
        assert!(!crate::container::equals(int_class, list_builtin));

        // The class exposes the unbound `copy` slot `copy.copy` calls as
        // `cls.copy(x)`.
        let items = value::list_new(vec![int(1), int(2)]);
        let copy = methods::getattr(list_class, b"copy".as_ptr(), "copy".len());
        let result = crate::builtins::call(copy, 1, [items].as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::as_list(result).map(|items| items.to_vec()),
            Some(vec![int(1), int(2)])
        );
        assert_ne!(result, items);
        // A tuple's copy is the tuple itself.
        let pair = value::tuple_new(vec![int(3)]);
        let tuple_copy = methods::getattr(value::type_class(pair), b"copy".as_ptr(), "copy".len());
        assert_eq!(crate::builtins::call(tuple_copy, 1, [pair].as_ptr()), pair);
        assert!(!exc::pending());
    }

    /// Creates a synthetic heap extension type for ABC-registry tests.
    fn extension_type(name: &std::ffi::CStr) -> *mut crate::capi::ShimObject {
        let mut slots = [crate::capi::PyTypeSlotMirror {
            slot: 0,
            pfunc: std::ptr::null_mut(),
        }];
        let mut spec = crate::capi::PyTypeSpecMirror {
            name: name.as_ptr(),
            basicsize: 32,
            itemsize: 0,
            flags: crate::capi::PY_TPFLAGS_BASETYPE as u32,
            slots: slots.as_mut_ptr(),
        };
        let type_object = crate::capi::PyType_FromSpecWithBases(&mut spec, std::ptr::null_mut());
        assert!(
            !type_object.is_null(),
            "extension type creation failed: {:?}",
            crate::capi::take_error()
        );
        type_object
    }

    #[test]
    fn issubclass_consults_the_abc_registry_for_extension_classes() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let metaclass = crate::modules::abc::constant("ABCMeta");
        assert!(!exc::pending(), "ABCMeta materialises");
        // `Integral` is a real subclass of `Number`, like `numbers.py`'s
        // hierarchy; a registration under `Integral` also counts for `Number`.
        let number = value::class_new_multi(
            "Number".to_string(),
            Vec::new(),
            metaclass,
            Vec::new(),
            Vec::new(),
        );
        let integral = value::class_new_multi(
            "Integral".to_string(),
            vec![number],
            metaclass,
            Vec::new(),
            Vec::new(),
        );
        let scalar_type = extension_type(c"probe.IntegralScalar");
        let scalar = value::ext_object_new(scalar_type, "probe.IntegralScalar".to_string());

        // Before registration a C class is not a subclass of the ABC.
        assert_eq!(issubclass(scalar, integral), FALSE);
        assert_eq!(issubclass(scalar, number), FALSE);

        // `numbers.Integral.register(integer)` is the NumPy import path: the
        // registered C class becomes a virtual subclass.
        let registered = crate::modules::abc::register_from_method(&[integral, scalar]);
        assert_eq!(registered, scalar);
        assert!(!exc::pending());
        assert_eq!(issubclass(scalar, integral), TRUE);
        // The registry of a subclass counts for its ancestors, as in CPython's
        // `ABCMeta.__subclasscheck__`.
        assert_eq!(issubclass(scalar, number), TRUE);
        // A tuple of classes behaves like the direct operand.
        assert_eq!(issubclass(scalar, value::tuple_new(vec![integral])), TRUE);
        // Instances of the registered C class are virtual instances too.
        let scalar_instance = value::ext_object_new(
            crate::capi::_PyObject_New(scalar_type),
            "probe.IntegralScalar instance".to_string(),
        );
        assert_eq!(isinstance(scalar_instance, integral), TRUE);
        assert_eq!(isinstance(scalar_instance, number), TRUE);
        // An unrelated Hydro class is still not a superclass, and `object`
        // still covers every class.
        let unrelated = value::class_new("Unrelated".to_string(), NONE, Vec::new());
        assert_eq!(issubclass(scalar, unrelated), FALSE);
        assert_eq!(issubclass(scalar, value::object_class()), TRUE);
        assert!(!exc::pending());
    }

    #[test]
    fn functools_partial_is_a_class_for_type_checks_and_unions() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let target = value::builtin_function_new(Builtin::Str);
        let partial = value::partial_new(target, Vec::new());
        let partial_class = value::partial_class();

        assert!(value::is_partial_class(value::type_class(partial)));
        assert_eq!(value::type_name(partial), "partial");
        assert_eq!(isinstance(partial, partial_class), TRUE);
        assert_eq!(isinstance(target, partial_class), FALSE);
        assert_eq!(isinstance(partial, target), FALSE);
        assert_eq!(issubclass(partial_class, value::object_class()), TRUE);

        // Calling the class still builds a real partial, which stays callable.
        let made = crate::builtins::call(partial_class, 1, [target].as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(isinstance(made, partial_class), TRUE);
        let bound = crate::builtins::call(made, 1, [int(4)].as_ptr());
        assert_eq!(value::as_str(bound), Some("4"));

        // `FunctionType | partial` composes as a PEP 604 type union.
        let function_class = crate::modules::types::function_type_class();
        assert_eq!(issubclass(partial_class, function_class), FALSE);
        let union = crate::ops::binop(crate::ops::OP_BIT_OR, function_class, partial_class);
        assert!(!exc::pending(), "{}", pending_message());
        assert!(crate::modules::types::is_union(union));
        let members = value::instance_attr(union, "__args__")
            .and_then(value::as_tuple)
            .expect("union members")
            .to_vec();
        assert_eq!(members, vec![function_class, partial_class]);
        assert!(!exc::pending());
    }

    #[test]
    fn object_protocol_slots_resolve_past_a_plain_class() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        // `typing_extensions.sentinel` declares no base, so the class records
        // an empty linearization; `super()` inside it must still reach the
        // `object` attribute slots.
        let class = value::class_new("Sentinel".to_string(), NONE, Vec::new());
        for name in ["__setattr__", "__getattribute__", "__delattr__"] {
            assert!(
                matches!(
                    value::class_lookup_after(class, class, name),
                    Some(value::ClassEntry::Method(MethodKind::Normal, _))
                ),
                "{name} must resolve through super()"
            );
            assert_eq!(
                value::class_lookup_owner(class, name),
                Some(value::object_class()),
                "{name} is owned by object"
            );
        }
        // `super()` asks for the next attribute in the real linearization,
        // which ends at `object`; the constructor slots are inherited like
        // every other `object` entry, and the class-call path recognises them
        // as the default (`is_object_init`) rather than looking for absence.
        assert!(matches!(
            value::class_lookup_after(class, class, "__init__"),
            Some(value::ClassEntry::Method(MethodKind::Normal, _))
        ));
        assert_eq!(
            value::class_lookup_owner(class, "__init__"),
            Some(value::object_class()),
            "object.__init__ is the inherited default initializer"
        );
        assert!(matches!(
            value::class_lookup(class, "__init__"),
            Some(value::ClassEntry::Method(MethodKind::Normal, function))
                if value::is_object_init(function)
        ));
        assert!(matches!(
            value::class_lookup(class, "__new__"),
            Some(value::ClassEntry::Method(MethodKind::Staticmethod, function))
                if value::is_object_new(function)
        ));

        // The `sentinel.__init__` body (`self._name = name` through the
        // overridden `__setattr__`) forwards to `super().__setattr__`, which
        // must perform the default store.
        let instance = value::instance_new(class);
        let proxy = value::super_new(class, instance);
        let name = string("_name");
        let stored = string("x");
        let args = [name, stored];
        assert_eq!(
            crate::methods::call(proxy, b"__setattr__".as_ptr(), 11, 2, args.as_ptr()),
            NONE
        );
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::instance_attr(instance, "_name").map(value::to_string),
            Some("x".to_string())
        );
        // Reading the stored attribute back through the proxy's slot.
        let name = string("_name");
        let read = crate::methods::call(proxy, b"__getattribute__".as_ptr(), 16, 1, &name);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::to_string(read), "x");
        // And deletion.
        let name = string("_name");
        assert_eq!(
            crate::methods::call(proxy, b"__delattr__".as_ptr(), 11, 1, &name),
            NONE
        );
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::instance_attr(instance, "_name"), None);
    }

    /// `class I: __init__ = property(getter)` makes the class call evaluate
    /// the property getter (CPython's `type.__call__` reads the type's
    /// `__init__` slot through the descriptor); a raised `AttributeError`
    /// propagates unchanged, as `test_class`'s
    /// `testForExceptionsRaisedInInstanceGetattr2` requires.
    #[test]
    fn class_call_reads_a_property_init_descriptor() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        extern "C" fn raising_getter(_argv: *const i64) -> i64 {
            exc::raise_with_message(ATTRIBUTE_ERROR, "booh")
        }
        let getter =
            value::function_new(raising_getter as *const () as usize, 1, "booh".to_string());
        let descriptor = value::property_new(getter, NONE, NONE);
        let root = crate::heap::root_values(&[descriptor]);
        let class = value::class_new_full(
            "I".to_string(),
            NONE,
            Vec::new(),
            vec![("__init__".to_string(), descriptor)],
        );
        crate::heap::release_roots(root);
        assert_eq!(call(class, 0, std::ptr::null()), NONE);
        assert_eq!(exc::pending_tag(), ATTRIBUTE_ERROR as i64);
        assert_eq!(pending_message(), "booh");
        exc::clear();
    }

    /// `property(fget, fset, fdel, "doc")` stores the explicit docstring
    /// instead of dropping it (CPython's `property_init` sets `__doc__`).
    #[test]
    fn property_four_argument_constructor_keeps_explicit_doc() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        extern "C" fn getter(_argv: *const i64) -> i64 {
            NONE
        }
        let getter = value::function_new(getter as *const () as usize, 1, "get".to_string());
        let doc = string("explicit doc");
        let descriptor = builtin_call(Builtin::Property, &[getter, NONE, NONE, doc]);
        let roots = crate::heap::root_values(&[descriptor]);
        let state = value::as_descriptor(descriptor).expect("property descriptor");
        assert_eq!(state.attr("__doc__"), Some(doc));
        crate::heap::release_roots(roots);
    }

    #[test]
    fn issubclass_uses_the_exception_hierarchy() {
        exc::init();
        let syntax = exc::exception_class(exc::SYNTAX_ERROR);
        let indentation = exc::exception_class(exc::INDENTATION_ERROR);
        let exception = exc::exception_class(exc::EXCEPTION);
        let base_exception = exc::exception_class(exc::BASE_EXCEPTION);
        let arithmetic = exc::exception_class(exc::ARITHMETIC_ERROR);
        let zero = exc::exception_class(exc::ZERO_DIVISION_ERROR);
        let os_error = exc::exception_class(exc::OS_ERROR);
        let file_not_found = exc::exception_class(exc::FILE_NOT_FOUND_ERROR);

        assert_eq!(issubclass(syntax, exception), TRUE);
        assert_eq!(issubclass(syntax, base_exception), TRUE);
        assert_eq!(issubclass(indentation, syntax), TRUE);
        assert_eq!(issubclass(syntax, indentation), FALSE);
        assert_eq!(issubclass(zero, arithmetic), TRUE);
        assert_eq!(issubclass(arithmetic, zero), FALSE);
        assert_eq!(issubclass(file_not_found, os_error), TRUE);
        assert_eq!(issubclass(os_error, file_not_found), FALSE);
        assert_eq!(issubclass(zero, file_not_found), FALSE);
        // A tuple of types succeeds when any candidate matches.
        assert_eq!(
            issubclass(zero, value::tuple_new(vec![syntax, arithmetic])),
            TRUE
        );
        assert_eq!(
            issubclass(zero, value::tuple_new(vec![syntax, os_error])),
            FALSE
        );

        // User classes: the base chain plus the native tag ancestry.
        let user = value::class_new("MyError".to_string(), zero, Vec::new());
        assert_eq!(issubclass(user, zero), TRUE);
        assert_eq!(issubclass(user, arithmetic), TRUE);
        assert_eq!(issubclass(user, exception), TRUE);
        assert_eq!(issubclass(user, base_exception), TRUE);
        assert_eq!(issubclass(user, syntax), FALSE);

        // Every class is a subclass of `object`.
        let object = value::object_class();
        assert_eq!(issubclass(user, object), TRUE);
        assert_eq!(issubclass(syntax, object), TRUE);
        assert_eq!(issubclass(value::type_class(int(1)), object), TRUE);
        assert!(!exc::pending());

        // Non-class arguments report the CPython TypeError messages.
        assert_eq!(issubclass(int(1), exception), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "issubclass() arg 1 must be a class");
        exc::init();

        assert_eq!(issubclass(syntax, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "issubclass() arg 2 must be a class, a tuple of classes, or a union"
        );
        exc::init();

        assert_eq!(issubclass(syntax, value::tuple_new(vec![int(1)])), NONE);
        assert_eq!(
            pending_message(),
            "issubclass() arg 2 must be a class, a tuple of classes, or a union"
        );
        exc::init();
    }

    #[test]
    fn issubclass_accepts_pep604_unions() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let int_type = value::builtin_function_new(Builtin::Int);
        let float_type = value::builtin_function_new(Builtin::Float);
        let str_type = value::builtin_function_new(Builtin::Str);

        // `int | float | int` flattens to two distinct members; every one of
        // them answers `True`, a non-member answers `False`.
        let union = crate::modules::types::union_new(&[int_type, float_type, int_type]);
        assert!(crate::modules::types::is_union(union));
        assert_eq!(issubclass(int_type, union), TRUE);
        assert_eq!(issubclass(float_type, union), TRUE);
        assert_eq!(issubclass(str_type, union), FALSE);
        assert!(!exc::pending());

        // `None` stands for `NoneType` inside a union, so it is a legitimate
        // candidate there.
        let optional = crate::modules::types::union_new(&[int_type, NONE]);
        assert_eq!(issubclass(int_type, optional), TRUE);
        assert_eq!(issubclass(value::type_class(NONE), optional), TRUE);
        assert_eq!(issubclass(str_type, optional), FALSE);
        assert!(!exc::pending());

        // The derived class matches the base named inside the union.
        let base = value::class_new("Base".to_string(), NONE, Vec::new());
        let derived = value::class_new("Derived".to_string(), base, Vec::new());
        let class_union = crate::modules::types::union_new(&[base, str_type]);
        assert_eq!(issubclass(derived, class_union), TRUE);
        assert_eq!(issubclass(class_union, base), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "issubclass() arg 1 must be a class");
        exc::init();

        // A non-class first argument keeps the arg-1 error even when the
        // target is a union.
        assert_eq!(issubclass(int(1), union), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "issubclass() arg 1 must be a class");
        exc::init();
    }

    #[test]
    fn getattr_reads_exception_attributes() {
        exc::init();
        let raised = exc::exception_value(exc::VALUE_ERROR, "boom", vec!["boom".to_string()]);
        assert_eq!(
            rendered(getattr_builtin(raised, string("args"))),
            "('boom',)"
        );
        assert_eq!(getattr_builtin(raised, string("__cause__")), NONE);
        assert_eq!(getattr_builtin(raised, string("__context__")), NONE);
        assert_eq!(
            rendered(getattr_builtin(raised, string("__suppress_context__"))),
            "False"
        );
        assert_eq!(getattr_builtin(raised, string("__traceback__")), NONE);
        assert_eq!(
            getattr_builtin(raised, string("__class__")),
            exc::exception_class(exc::VALUE_ERROR)
        );
        assert!(!exc::pending());

        // Unknown attributes still report AttributeError.
        assert_eq!(getattr_builtin(raised, string("missing")), NONE);
        assert_eq!(exc::pending_tag(), exc::ATTRIBUTE_ERROR as i64);
        exc::init();
    }

    #[test]
    fn exception_class_calls_store_args() {
        exc::init();
        let value_error = exc::exception_class(exc::VALUE_ERROR);
        let one = [string("boom")];

        let raised = call(value_error, 1, one.as_ptr());
        assert!(!exc::pending());
        assert_eq!(
            rendered(getattr_builtin(raised, string("args"))),
            "('boom',)"
        );

        // `ValueError()` has an empty args tuple.
        let plain = call(value_error, 0, std::ptr::null());
        assert!(!exc::pending());
        assert_eq!(rendered(getattr_builtin(plain, string("args"))), "()");

        // `KeyError('boom')` keeps the raw argument in `args` and renders it
        // with `repr()` as the message.
        let key_error = exc::exception_class(exc::KEY_ERROR);
        let keyed = call(key_error, 1, one.as_ptr());
        assert_eq!(rendered(keyed), "'boom'");
        assert_eq!(
            rendered(getattr_builtin(keyed, string("args"))),
            "('boom',)"
        );

        // CPython accepts any number of positional constructor arguments.
        let two = [string("a"), string("b")];
        let multiple = call(value_error, 2, two.as_ptr());
        assert!(!exc::pending());
        assert_eq!(
            rendered(getattr_builtin(multiple, string("args"))),
            "('a', 'b')"
        );
        exc::init();
    }

    #[test]
    fn exception_keyword_constructors_store_attributes() {
        // Every `exc::init()` frees the previous run's heap and clears the
        // exception-class cache, so classes and strings are reacquired after
        // each one instead of being reused.
        exc::init();
        let attribute_error = exc::exception_class(exc::ATTRIBUTE_ERROR);
        let message = [string("boom")];
        let name = string("missing");

        // `AttributeError('boom', name='missing')`: the keyword is stored and
        // exposed as `.name`; `.obj` defaults to None.
        let pairs = [string("name"), name];
        let raised = call_kw(attribute_error, 1, message.as_ptr(), 1, pairs.as_ptr());
        assert!(!exc::pending());
        assert_eq!(getattr_builtin(raised, string("name")), name);
        assert_eq!(getattr_builtin(raised, string("obj")), NONE);
        assert_eq!(rendered(raised), "boom");
        assert_eq!(
            rendered(getattr_builtin(raised, string("args"))),
            "('boom',)"
        );

        // `NameError` accepts `name`.
        let name_error = exc::exception_class(exc::NAME_ERROR);
        let named = call_kw(name_error, 1, message.as_ptr(), 1, pairs.as_ptr());
        assert!(!exc::pending());
        assert_eq!(getattr_builtin(named, string("name")), name);

        // `NameError` rejects `obj`, naming the class and the keyword.
        exc::init();
        let name_error = exc::exception_class(exc::NAME_ERROR);
        let message = [string("boom")];
        let pairs = [string("obj"), string("missing")];
        assert_eq!(
            call_kw(name_error, 1, message.as_ptr(), 1, pairs.as_ptr()),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "NameError() got an unexpected keyword argument 'obj'"
        );

        // Classes without keyword parameters reject every keyword.
        exc::init();
        let value_error = exc::exception_class(exc::VALUE_ERROR);
        let message = [string("boom")];
        let pairs = [string("name"), string("missing")];
        assert_eq!(
            call_kw(value_error, 1, message.as_ptr(), 1, pairs.as_ptr()),
            NONE
        );
        assert_eq!(pending_message(), "ValueError() takes no keyword arguments");

        exc::init();
        let attribute_error = exc::exception_class(exc::ATTRIBUTE_ERROR);
        let message = [string("boom")];
        let pairs = [string("foo"), int(1)];
        assert_eq!(
            call_kw(attribute_error, 1, message.as_ptr(), 1, pairs.as_ptr()),
            NONE
        );
        assert_eq!(
            pending_message(),
            "AttributeError() got an unexpected keyword argument 'foo'"
        );
        exc::init();
    }

    #[test]
    fn derived_exception_keyword_constructors_keep_the_payload() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        // `class TimeoutExpired(Exception): def __init__(
        //      self, cmd, timeout, *, output=None): self.seen = output`
        // The signature-declared trampoline records the bound keyword on the
        // instance, proving the keyword reached the user `__init__` while the
        // positional arguments became the exception payload.
        extern "C" fn init_probe(argv: *const i64) -> i64 {
            // SAFETY: a signature-declared trampoline receives one slot per
            // parameter (self, cmd, timeout, output).
            let slots = unsafe { std::slice::from_raw_parts(argv, 4) };
            methods::setattr(slots[0], b"seen".as_ptr(), 4, slots[3]);
            NONE
        }
        let init = value::function_new(init_probe as *const () as usize, 4, "__init__".to_string());
        value::function_set_signature(
            init,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "cmd".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "timeout".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "output".to_string(),
                    kind: ParamKind::KwOnly,
                    default: Some(NONE),
                },
            ],
        );
        value::function_set_full_entry(init, init_probe as *const () as usize);
        let class = value::class_new(
            "TimeoutExpired".to_string(),
            exc::exception_class(exc::EXCEPTION),
            vec![("__init__".to_string(), init)],
        );
        let args = [string("cmd"), int(1)];
        let output = string("out");
        let pairs = [string("output"), output];
        let instance = call_kw(class, args.len(), args.as_ptr(), 1, pairs.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(getattr_builtin(instance, string("seen")), output);
        // `BaseException.__new__` stores only the positional arguments.
        assert_eq!(
            rendered(getattr_builtin(instance, string("args"))),
            "('cmd', 1)"
        );
        // The constructed value is a real exception payload: `raise` accepts
        // it instead of reporting `exceptions must derive from BaseException`.
        assert_eq!(exc::raise_value(instance), NONE);
        assert_eq!(exc::pending_tag(), exc::EXCEPTION as i64);
        assert_eq!(exc::pending_value(), instance);

        // A derived class without its own `__init__` inherits
        // `BaseException`'s no-keyword contract; the class is named, not the
        // native base.
        exc::init();
        let inherited = value::class_new(
            "Plain".to_string(),
            exc::exception_class(exc::EXCEPTION),
            Vec::new(),
        );
        let pairs = [string("foo"), int(1)];
        assert_eq!(
            call_kw(inherited, 0, std::ptr::null(), 1, pairs.as_ptr()),
            NONE
        );
        assert_eq!(pending_message(), "Plain() takes no keyword arguments");
        exc::init();
    }

    #[test]
    fn exception_str_and_repr_use_user_subclass_overrides() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        // `class E(Exception): def __str__(self): return "custom-str"` plus a
        // `__repr__` override; the default exception renderers must call them
        // instead of formatting the stored message/arguments.
        extern "C" fn custom_str(_argv: *const i64) -> i64 {
            string("custom-str")
        }
        extern "C" fn custom_repr(_argv: *const i64) -> i64 {
            string("custom-repr")
        }
        let method = |entry: extern "C" fn(*const i64) -> i64, name: &str| {
            let function = value::function_new(entry as *const () as usize, 1, name.to_string());
            value::function_set_signature(
                function,
                vec![value::ParamMeta {
                    name: "self".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                }],
            );
            value::function_set_full_entry(function, entry as *const () as usize);
            function
        };
        let class = value::class_new(
            "E".to_string(),
            exc::exception_class(exc::EXCEPTION),
            vec![
                ("__str__".to_string(), method(custom_str, "__str__")),
                ("__repr__".to_string(), method(custom_repr, "__repr__")),
            ],
        );
        let args = [string("x")];
        let instance = call(class, 1, args.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(rendered(instance), "custom-str");
        assert_eq!(value::repr(instance), "custom-repr");
        exc::init();
    }

    #[test]
    fn every_builtin_exception_rejects_unknown_keywords_by_name() {
        // The constructor path must be the per-class one for every built-in
        // exception, never the generic class fallback that reported
        // "class takes no arguments".
        for tag in [
            exc::VALUE_ERROR,
            exc::TYPE_ERROR,
            exc::ATTRIBUTE_ERROR,
            exc::NAME_ERROR,
            exc::OS_ERROR,
            exc::KEY_ERROR,
            exc::RUNTIME_ERROR,
            exc::SYNTAX_ERROR,
            exc::INDENTATION_ERROR,
            exc::TAB_ERROR,
            exc::STOP_ITERATION,
            exc::ASSERTION_ERROR,
            exc::IMPORT_ERROR,
            exc::MEMORY_ERROR,
        ] {
            exc::init();
            let class = exc::exception_class(tag);
            let message = [string("boom")];
            let pairs = [string("not_a_keyword"), int(1)];
            assert_eq!(
                call_kw(class, 1, message.as_ptr(), 1, pairs.as_ptr()),
                NONE,
                "{} accepted an unknown keyword",
                exc::tag_name(tag)
            );
            assert_eq!(exc::pending_tag(), exc::TYPE_ERROR as i64);
            let rendered = pending_message();
            assert!(
                rendered.starts_with(&format!("{}()", exc::tag_name(tag))),
                "{} rejection must name the class: {rendered}",
                exc::tag_name(tag)
            );
            assert!(
                !rendered.contains("class takes no arguments"),
                "{} used the generic class fallback: {rendered}",
                exc::tag_name(tag)
            );
        }
        exc::init();
    }

    extern "C" fn matmul_forty_one(_argv: *const i64) -> i64 {
        int(41)
    }

    extern "C" fn matmul_seven(_argv: *const i64) -> i64 {
        int(7)
    }

    extern "C" fn matmul_in_place(_argv: *const i64) -> i64 {
        int(99)
    }

    #[test]
    fn matmul_dispatches_user_dunders_and_scalars() {
        exc::init();
        // Scalar operands multiply.
        assert_eq!(
            value::as_integer(ops::binop(ops::OP_MATMUL, int(6), int(7))),
            Some(42)
        );
        assert_eq!(
            value::as_float(ops::binop(ops::OP_MATMUL, value::float_new(1.5), int(2))),
            Some(3.0)
        );

        // `__matmul__` on the left operand.
        let left = value::function_new(
            matmul_forty_one as *const () as usize,
            2,
            "__matmul__".to_string(),
        );
        let left_class = value::class_new(
            "Left".to_string(),
            NONE,
            vec![("__matmul__".to_string(), left)],
        );
        let left_instance = value::instance_new(left_class);
        assert_eq!(
            value::as_integer(ops::binop(ops::OP_MATMUL, left_instance, int(1))),
            Some(41)
        );

        // `__rmatmul__` on the right operand, reflected form.
        let right = value::function_new(
            matmul_seven as *const () as usize,
            2,
            "__rmatmul__".to_string(),
        );
        let right_class = value::class_new(
            "Right".to_string(),
            NONE,
            vec![("__rmatmul__".to_string(), right)],
        );
        let right_instance = value::instance_new(right_class);
        assert_eq!(
            value::as_integer(ops::binop(ops::OP_MATMUL, int(1), right_instance)),
            Some(7)
        );

        // `@=` prefers `__imatmul__`; `@` uses `__matmul__`.
        let in_place = value::function_new(
            matmul_in_place as *const () as usize,
            2,
            "__imatmul__".to_string(),
        );
        let both_class = value::class_new(
            "Both".to_string(),
            NONE,
            vec![
                ("__matmul__".to_string(), left),
                ("__imatmul__".to_string(), in_place),
            ],
        );
        let both = value::instance_new(both_class);
        assert_eq!(
            value::as_integer(ops::binop(ops::OP_MATMUL_INPLACE, both, both)),
            Some(99)
        );
        assert_eq!(
            value::as_integer(ops::binop(ops::OP_MATMUL, both, both)),
            Some(41)
        );
        assert!(!exc::pending());
    }

    #[test]
    fn matmul_without_a_protocol_raises_type_error() {
        exc::init();
        assert_eq!(ops::binop(ops::OP_MATMUL, string("a"), string("b")), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for @: 'str' and 'str'"
        );

        exc::init();
        assert_eq!(
            ops::binop(ops::OP_MATMUL_INPLACE, string("a"), string("b")),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for @=: 'str' and 'str'"
        );
        exc::init();
    }

    #[test]
    fn all_uses_truthiness_and_accepts_empty_iterables() {
        exc::init();
        assert_eq!(all(value::list_new(vec![int(1), string("x"), TRUE])), TRUE);
        assert_eq!(all(value::list_new(vec![int(1), NONE])), FALSE);
        assert_eq!(all(value::list_new(Vec::new())), TRUE);
        assert_eq!(all(value::set_new(Vec::new())), TRUE);
        assert!(!exc::pending());

        assert_eq!(all(int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn dict_merge_preserves_order_and_overwrites() {
        exc::init();
        let left = value::dict_new(vec![(string("a"), int(1)), (string("b"), int(2))]);
        let right = value::dict_new(vec![(string("b"), int(3)), (string("c"), int(4))]);
        let merged = dict_merge(left, right);
        assert_eq!(rendered(merged), "{'a': 1, 'b': 3, 'c': 4}");
        // The operands are never mutated.
        assert_eq!(rendered(left), "{'a': 1, 'b': 2}");
        assert_eq!(rendered(right), "{'b': 3, 'c': 4}");
        assert!(!exc::pending());

        assert_eq!(dict_merge(value::list_new(Vec::new()), right), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "dict unpacking requires a mapping, not 'list'"
        );
        exc::init();
        assert_eq!(dict_merge(left, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn attribute_getter_reads_one_or_many_attributes() {
        exc::init();
        let namespace = value::namespace_new(vec![
            ("start".to_string(), int(3)),
            ("end".to_string(), int(9)),
        ]);
        let single = value::attribute_getter_new(vec!["end".to_string()]);
        let argument = namespace;
        assert_eq!(call(single, 1, &argument), int(9));

        let multiple = value::attribute_getter_new(vec!["start".to_string(), "end".to_string()]);
        let pair = call(multiple, 1, &argument);
        let items = value::as_tuple(pair).expect("tuple result");
        assert_eq!(items.len(), 2);
        assert_eq!(value::as_integer(items[0]), Some(3));
        assert_eq!(value::as_integer(items[1]), Some(9));
        assert!(!exc::pending());
    }

    #[test]
    fn attribute_getter_reports_missing_attributes() {
        exc::init();
        let namespace = value::namespace_new(Vec::new());
        let getter = value::attribute_getter_new(vec!["missing".to_string()]);
        assert_eq!(call(getter, 1, &namespace), NONE);
        assert_eq!(exc::pending_tag(), exc::ATTRIBUTE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn item_getter_subscripts_one_or_many_keys() {
        exc::init();
        let list = value::list_new(vec![int(10), int(20)]);
        let single = value::item_getter_new(vec![int(1)]);
        assert_eq!(call(single, 1, &list), int(20));

        let multiple = value::item_getter_new(vec![int(0), int(1)]);
        let pair = call(multiple, 1, &list);
        let items = value::as_tuple(pair).expect("tuple result");
        assert_eq!(value::as_integer(items[0]), Some(10));
        assert_eq!(value::as_integer(items[1]), Some(20));
        assert!(!exc::pending());
    }

    #[test]
    fn partial_binds_leading_arguments() {
        exc::init();
        let target = value::builtin_function_new(Builtin::Str);
        let partial = value::partial_new(target, vec![int(7)]);
        assert_eq!(value::as_str(call(partial, 0, std::ptr::null())), Some("7"));
        assert!(!exc::pending());
    }

    #[test]
    fn identity_returns_its_argument() {
        exc::init();
        let decorator = value::identity_function_new("decorator");
        let argument = string("payload");
        assert_eq!(call(decorator, 1, &argument), argument);
        assert!(!exc::pending());
    }

    #[test]
    fn tuple_from_materialises_iterables() {
        exc::init();
        let list = value::list_new(vec![int(1), int(2)]);
        assert_eq!(
            value::as_tuple(tuple_from(list)).map(|items| items.to_vec()),
            Some(vec![int(1), int(2)])
        );
        let tuple = value::tuple_new(vec![int(3)]);
        assert_eq!(
            value::as_tuple(tuple_from(tuple)).map(|items| items.to_vec()),
            Some(vec![int(3)])
        );
        // Strings iterate by character; other iterables become a fresh tuple.
        let chars = tuple_from(string("ab"));
        assert_eq!(value::as_tuple(chars).map(|items| items.len()), Some(2));
        assert!(!exc::pending());

        assert_eq!(tuple_from(int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "'int' object is not iterable");
        exc::init();
    }

    #[test]
    fn hasattr_swallows_only_attribute_errors() {
        exc::init();
        let math = value::module_value("math".to_string());
        assert_eq!(builtin_call(Builtin::Hasattr, &[math, string("pi")]), TRUE);
        assert_eq!(
            builtin_call(Builtin::Hasattr, &[math, string("missing")]),
            FALSE
        );
        assert!(!exc::pending());

        // A non-string name is a TypeError, not `False`.
        assert_eq!(builtin_call(Builtin::Hasattr, &[math, int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "attribute name must be string, not 'int'"
        );
        exc::init();
        assert_eq!(builtin_call(Builtin::Hasattr, &[math]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();
    }

    /// Stand-in for a generated wrapper taking two positional parameters.
    extern "C" fn pair_probe(argv: *const i64) -> i64 {
        // SAFETY: the runtime only enters a wrapper after checking its arity.
        let (left, right) = unsafe { (*argv, *argv.add(1)) };
        value::tuple_new(vec![left, right])
    }

    #[test]
    fn partial_applies_keywords_by_parameter_name() {
        exc::init();
        let target = value::function_new(pair_probe as *const () as usize, 2, "pair".to_string());
        value::function_set_params(target, vec!["left".to_string(), "right".to_string()]);
        let partial = value::partial_new_with_keywords(
            target,
            Vec::new(),
            vec![("right".to_string(), int(9))],
        );
        let left = int(1);
        let result = call(partial, 1, &left);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(rendered(result), "(1, 9)");

        // A hole before the named parameter cannot be filled without the
        // target's defaults, so it is reported instead of passing `None`.
        let hole = value::partial_new_with_keywords(
            target,
            Vec::new(),
            vec![("right".to_string(), int(9))],
        );
        assert_eq!(call(hole, 0, std::ptr::null()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "pair() missing 1 required positional argument: 'left'"
        );
        exc::init();

        // Unknown names are never dropped.
        let unknown = value::partial_new_with_keywords(
            target,
            Vec::new(),
            vec![("missing".to_string(), int(1))],
        );
        let both = [int(1), int(2)];
        assert_eq!(call(unknown, 2, both.as_ptr()), NONE);
        assert_eq!(
            pending_message(),
            "pair() got an unexpected keyword argument 'missing'"
        );
        exc::init();

        // A callable without the named parameter reports the unknown keyword
        // exactly like a direct call (`str(name=1)`): CPython's
        // `functools.partial(str, name=1)()` message is
        // "str() got an unexpected keyword argument 'name'".
        let native = value::builtin_function_new(Builtin::Str);
        let rejected = value::partial_new_with_keywords(
            native,
            Vec::new(),
            vec![("name".to_string(), int(1))],
        );
        assert_eq!(call(rejected, 0, std::ptr::null()), NONE);
        assert_eq!(
            pending_message(),
            "str() got an unexpected keyword argument 'name'"
        );
        exc::init();
    }

    #[test]
    fn hash_matches_equal_values_and_rejects_unhashables() {
        exc::init();
        let one = builtin_call(Builtin::Hash, &[int(1)]);
        assert_eq!(one, builtin_call(Builtin::Hash, &[value::float_new(1.0)]));
        assert_eq!(one, builtin_call(Builtin::Hash, &[TRUE]));
        // A tuple hash mixes element hashes into a full 64-bit value, so it is
        // usually a heap `BigInt` beyond the tagged range: compare the numbers,
        // not the handles of two separately allocated results.
        assert!(container::equals(
            builtin_call(
                Builtin::Hash,
                &[value::tuple_new(vec![int(1), string("x")])]
            ),
            builtin_call(
                Builtin::Hash,
                &[value::tuple_new(vec![int(1), string("x")])]
            )
        ));
        // The tuple hash itself matches CPython 3.14.9 (the value attrs prints
        // through its generated `__hash__`).
        assert_eq!(
            value::as_integer(builtin_call(
                Builtin::Hash,
                &[value::tuple_new(vec![int(1), string("x")])]
            )),
            Some(2_860_330_065_215_977_949)
        );
        assert_eq!(
            value::as_integer(builtin_call(
                Builtin::Hash,
                &[value::tuple_new(vec![int(5)])]
            )),
            Some(-7_813_438_383_599_366_905)
        );
        assert!(value::as_integer(one).is_some_and(|hash| hash >= 0));
        assert!(!exc::pending());

        // `hash(str)`/`hash(bytes)` must match CPython's fixed-secret SipHash
        // (`PYTHONHASHSEED=0`), because a program may print the number.
        assert_eq!(
            value::as_integer(builtin_call(Builtin::Hash, &[string("a")])),
            Some(4_644_417_185_603_328_019)
        );
        assert_eq!(
            value::as_integer(builtin_call(
                Builtin::Hash,
                &[value::bytes_new(b"abc".to_vec())]
            )),
            Some(-4_594_863_902_769_663_758)
        );
        assert!(!exc::pending());

        exc::init();
        assert_eq!(
            builtin_call(Builtin::Hash, &[value::list_new(Vec::new())]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "unhashable type: 'list'");

        exc::init();
        assert_eq!(
            builtin_call(Builtin::Hash, &[value::dict_new(Vec::new())]),
            NONE
        );
        assert_eq!(pending_message(), "unhashable type: 'dict'");

        // A tuple containing an unhashable element is unhashable too.
        exc::init();
        assert_eq!(
            builtin_call(
                Builtin::Hash,
                &[value::tuple_new(vec![value::list_new(Vec::new())])]
            ),
            NONE
        );
        assert_eq!(pending_message(), "unhashable type: 'list'");

        exc::init();
        assert_eq!(builtin_call(Builtin::Hash, &[]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn id_is_stable_and_matches_the_builtins_module() {
        // Identity values are integers; compare them by value because an
        // out-of-range immediate id is a heap `BigInt`.
        let same_id = |left: i64, right: i64| ops::binop(BinOp::Eq.code(), left, right) == TRUE;
        exc::init();
        let immediate = int(7);
        let immediate_id = builtin_call(Builtin::Id, &[immediate]);
        assert!(same_id(
            immediate_id,
            builtin_call(Builtin::Id, &[immediate])
        ));
        // Immediates are mapped injectively, so distinct values differ.
        assert!(!same_id(immediate_id, builtin_call(Builtin::Id, &[int(8)])));
        assert!(!exc::pending());

        // Heap values keep one identity for their lifetime and never share it
        // with a different object.
        let first = value::list_new(Vec::new());
        let second = value::list_new(Vec::new());
        let roots = crate::heap::root_values(&[first, second]);
        let first_id = builtin_call(Builtin::Id, &[first]);
        assert!(same_id(first_id, builtin_call(Builtin::Id, &[first])));
        assert!(!same_id(first_id, builtin_call(Builtin::Id, &[second])));
        // The `builtins.id` spelling returns the same number.
        assert_eq!(first_id, crate::modules::builtins::call("id", &[first]));
        crate::heap::release_roots(roots);
        assert!(!exc::pending());

        // Arity is enforced.
        exc::init();
        assert_eq!(builtin_call(Builtin::Id, &[]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn ord_returns_the_scalar_value() {
        exc::init();
        assert_eq!(
            value::as_integer(builtin_call(Builtin::Ord, &[string("A")])),
            Some(65)
        );
        assert_eq!(
            value::as_integer(builtin_call(Builtin::Ord, &[string("é")])),
            Some(233)
        );
        assert_eq!(
            value::as_integer(builtin_call(Builtin::Ord, &[string("😀")])),
            Some(0x1F600)
        );
        assert!(!exc::pending());

        exc::init();
        assert_eq!(builtin_call(Builtin::Ord, &[string("ab")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "ord() expected a character, but string of length 2 found"
        );

        exc::init();
        assert_eq!(builtin_call(Builtin::Ord, &[string("")]), NONE);
        assert_eq!(
            pending_message(),
            "ord() expected a character, but string of length 0 found"
        );

        exc::init();
        assert_eq!(builtin_call(Builtin::Ord, &[int(65)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "ord() expected string of length 1, but int found"
        );
    }

    #[test]
    fn ord_accepts_one_byte_bytes_and_bytearray() {
        // CPython's `ord` also accepts a one-byte `bytes`/`bytearray` and
        // returns the unsigned byte value.
        exc::init();
        for (byte, expected) in [(b' ', 32), (b'A', 65), (0x80, 128), (0xFF, 255)] {
            let bytes = value::bytes_new(vec![byte]);
            assert_eq!(
                value::as_integer(builtin_call(Builtin::Ord, &[bytes])),
                Some(expected)
            );
            let array = value::bytearray_new(vec![byte]);
            assert_eq!(
                value::as_integer(builtin_call(Builtin::Ord, &[array])),
                Some(expected)
            );
        }
        assert!(!exc::pending());

        // A bytes value of another length reports the character error, not a
        // type error.
        exc::init();
        assert_eq!(
            builtin_call(Builtin::Ord, &[value::bytes_new(Vec::new())]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "ord() expected a character, but string of length 0 found"
        );

        exc::init();
        assert_eq!(
            builtin_call(Builtin::Ord, &[value::bytes_new(vec![b'a', b'b'])]),
            NONE
        );
        assert_eq!(
            pending_message(),
            "ord() expected a character, but string of length 2 found"
        );
    }

    #[test]
    fn chr_returns_a_one_character_string() {
        exc::init();
        for (code, expected) in [(0, "\u{0}"), (65, "A"), (233, "é"), (0x1F600, "😀")] {
            let text = builtin_call(Builtin::Chr, &[int(code)]);
            assert!(!exc::pending());
            assert_eq!(value::as_str(text), Some(expected));
        }

        exc::init();
        assert_eq!(builtin_call(Builtin::Chr, &[int(-1)]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "chr() arg not in range(0x110000)");

        exc::init();
        assert_eq!(builtin_call(Builtin::Chr, &[int(0x110000)]), NONE);
        assert_eq!(pending_message(), "chr() arg not in range(0x110000)");

        // Surrogates are legal Python code points (`chr(0xD800) == '\ud800'`);
        // the payload keeps them in the surrogate-preserving mirror block.
        exc::init();
        let surrogate = builtin_call(Builtin::Chr, &[int(0xD800)]);
        assert!(!exc::pending());
        assert_eq!(value::as_str_codes(surrogate), Some(vec![0xD800]));
        assert_eq!(
            value::as_integer(builtin_call(Builtin::Ord, &[surrogate])),
            Some(0xD800)
        );
        assert!(!exc::pending());

        exc::init();
        assert_eq!(builtin_call(Builtin::Chr, &[string("A")]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "chr() argument must be an int, not 'str'"
        );
    }

    /// Writing a lone surrogate through `print` must fail like CPython's
    /// strict UTF-8 `sys.stdout` instead of exposing the runtime's internal
    /// surrogate mirror as a private-use code point. This is the end-to-end
    /// shape of `examples/builtins.py`, where `except ValueError` catches the
    /// `UnicodeEncodeError` and prints its message.
    #[test]
    fn print_of_a_lone_surrogate_raises_unicode_encode_error() {
        exc::init();
        let surrogate = builtin_call(Builtin::Chr, &[int(0xD800)]);
        assert!(!exc::pending(), "chr accepts a lone surrogate");
        assert_eq!(builtin_call(Builtin::Print, &[surrogate]), NONE);
        assert_eq!(exc::pending_tag(), crate::exc::UNICODE_ENCODE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "'utf-8' codec can't encode character '\\ud800' in position 0: \
             surrogates not allowed"
        );
        exc::clear();
    }

    #[test]
    fn ord_and_chr_round_trip() {
        exc::init();
        for text in ["A", "é", "😀"] {
            let ordinal = builtin_call(Builtin::Ord, &[string(text)]);
            let code = value::as_integer(ordinal).expect("ord returns an int");
            let round_tripped = builtin_call(Builtin::Chr, &[int(code)]);
            assert!(!exc::pending());
            assert_eq!(value::as_str(round_tripped), Some(text));
        }
    }

    #[test]
    fn divmod_returns_floored_quotient_and_remainder() {
        exc::init();
        for ((a, b), (quotient, remainder)) in [
            ((7, 3), (2, 1)),
            ((7, -3), (-3, -2)),
            ((-7, 3), (-3, 2)),
            ((-7, -3), (2, -1)),
            ((6, 3), (2, 0)),
        ] {
            let result = builtin_call(Builtin::Divmod, &[int(a), int(b)]);
            assert!(!exc::pending(), "divmod({a}, {b}) raised");
            let items = value::as_tuple(result).expect("divmod returns a tuple");
            assert_eq!(items.len(), 2);
            assert_eq!(value::as_integer(items[0]), Some(quotient));
            assert_eq!(value::as_integer(items[1]), Some(remainder));
        }

        // Floats keep CPython's fmod adjustment and produce floats.
        let result = builtin_call(Builtin::Divmod, &[value::float_new(-7.5), int(2)]);
        assert!(!exc::pending());
        let items = value::as_tuple(result).expect("divmod returns a tuple");
        assert_eq!(value::as_float(items[0]), Some(-4.0));
        assert_eq!(value::as_float(items[1]), Some(0.5));

        // A zero divisor is ZeroDivisionError for both numeric kinds.
        assert_eq!(builtin_call(Builtin::Divmod, &[int(1), int(0)]), NONE);
        assert_eq!(exc::pending_tag(), ZERO_DIVISION_ERROR as i64);
        assert_eq!(pending_message(), "division by zero");
        exc::clear();
        assert_eq!(
            builtin_call(Builtin::Divmod, &[value::float_new(1.0), int(0)]),
            NONE
        );
        assert_eq!(exc::pending_tag(), ZERO_DIVISION_ERROR as i64);
        exc::clear();

        // Non-numeric operands use Python's divmod() message.
        assert_eq!(builtin_call(Builtin::Divmod, &[string("a"), int(2)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for divmod(): 'str' and 'int'"
        );

        exc::clear();
        assert_eq!(builtin_call(Builtin::Divmod, &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "divmod() takes exactly 2 argument(s) (1 given)"
        );
    }

    #[test]
    fn callable_recognises_function_values_and_classes() {
        exc::init();
        let function = value::builtin_function_new(Builtin::Len);
        assert_eq!(builtin_call(Builtin::Callable, &[function]), value::TRUE);
        let class = value::class_new("Thing".to_string(), NONE, Vec::new());
        assert_eq!(builtin_call(Builtin::Callable, &[class]), value::TRUE);

        // An instance is callable exactly when its class defines `__call__`
        // (the special method is looked up on the type, never on the
        // instance dictionary).
        let callable_class = value::class_new_full(
            "Callable".to_string(),
            NONE,
            vec![(
                "__call__".to_string(),
                value::function_new(sink_write as *const () as usize, 2, "__call__".to_string()),
                MethodKind::Normal,
            )],
            Vec::new(),
        );
        assert_eq!(
            builtin_call(Builtin::Callable, &[value::instance_new(callable_class)]),
            value::TRUE
        );
        let plain_class = value::class_new("Plain".to_string(), NONE, Vec::new());
        assert_eq!(
            builtin_call(Builtin::Callable, &[value::instance_new(plain_class)]),
            value::FALSE
        );

        for value in [int(1), string("text"), NONE, value::list_new(Vec::new())] {
            assert_eq!(builtin_call(Builtin::Callable, &[value]), value::FALSE);
            assert!(!exc::pending());
        }

        assert_eq!(builtin_call(Builtin::Callable, &[]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "callable() takes exactly 1 argument(s) (0 given)"
        );
    }

    #[test]
    fn input_lines_drop_the_trailing_newline() {
        assert_eq!(strip_input_newline("value\n".to_string()), "value");
        assert_eq!(strip_input_newline("value\r\n".to_string()), "value");
        assert_eq!(strip_input_newline("value".to_string()), "value");
        assert_eq!(strip_input_newline("".to_string()), "");
        assert_eq!(strip_input_newline("\n".to_string()), "");
    }

    #[test]
    fn input_rejects_a_non_string_prompt() {
        exc::init();
        assert_eq!(input_value(Some(int(1))), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "input(): argument must be str, not 'int'"
        );
        // Arity is enforced by the builtin dispatcher.
        assert_eq!(
            builtin_call(Builtin::Input, &[string("a"), string("b")]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn get_ipython_reports_a_terminal_shell() {
        exc::init();
        let shell = builtin_call(Builtin::GetIpython, &[]);
        assert!(!exc::pending());
        let class = crate::methods::getattr(shell, "__class__".as_ptr(), 9);
        assert!(!exc::pending());
        let name = crate::methods::getattr(class, "__name__".as_ptr(), 8);
        assert_eq!(rendered(name), "TerminalInteractiveShell");
        let text = rendered(shell);
        assert!(!text.contains("ZMQInteractiveShell"), "{text}");
        assert!(!text.contains("google.colab"), "{text}");
        // The probe takes no arguments.
        assert_eq!(builtin_call(Builtin::GetIpython, &[int(1)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    /// Arbitrary-precision literal through the normalizing constructor.
    fn big(text: &str) -> i64 {
        value::bigint_new(text.parse::<num_bigint::BigInt>().expect("big literal"))
    }

    #[test]
    fn bigint_conversions_preserve_exact_values() {
        exc::init();
        // `int(BigInt)` and `int(str)` keep the exact value.
        let huge = big("-123456789012345678901234567890");
        assert_eq!(rendered(to_int(huge)), "-123456789012345678901234567890");

        let from_text = to_int(string("123456789012345678901234567890"));
        assert!(value::is_bigint(from_text));
        assert_eq!(rendered(from_text), "123456789012345678901234567890");

        // An explicit base stays exact as well.
        let base16 = builtin_call(Builtin::Int, &[string("ffffffffffffffffffffffff"), int(16)]);
        assert_eq!(rendered(base16), "79228162514264337593543950335");

        // `int(float)` truncates large finite floats exactly.
        assert_eq!(
            rendered(to_int(value::float_new(1e30))),
            "1000000000000000019884624838656"
        );
        // `int()`/`bool()`/`float()` agree with the tagged fast path.
        assert_eq!(value::as_integer(to_int(TRUE)), Some(1));
        assert_eq!(
            value::as_float(to_float(big("100000000000000000000"))),
            Some(1e20)
        );
        assert_eq!(value::bool_value(value::truthy(big("1"))), TRUE);
        assert_eq!(value::bool_value(value::truthy(big("-1"))), TRUE);
        assert!(!exc::pending());

        // Floats that cannot hold the integer raise OverflowError.
        let enormous = big("-100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000");
        assert_eq!(to_float(enormous), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        assert_eq!(pending_message(), "int too large to convert to float");
    }

    #[test]
    fn bigint_abs_divmod_and_hash() {
        exc::init();
        let negative = big("-123456789012345678901234567890");
        assert_eq!(rendered(abs(negative)), "123456789012345678901234567890");

        // divmod uses Python's floored quotient/remainder and stays exact.
        let result = builtin_call(Builtin::Divmod, &[negative, int(3)]);
        assert!(!exc::pending());
        let items = value::as_tuple(result).expect("divmod returns a tuple");
        assert_eq!(rendered(items[0]), "-41152263004115226300411522630");
        assert_eq!(rendered(items[1]), "0");

        let two_100 = big("1267650600228229401496703205376");
        let result = builtin_call(Builtin::Divmod, &[two_100, int(3)]);
        assert!(!exc::pending());
        let items = value::as_tuple(result).expect("divmod returns a tuple");
        assert_eq!(rendered(items[0]), "422550200076076467165567735125");
        assert_eq!(rendered(items[1]), "1");

        // Equal heap BigInts are interchangeable dict/set keys.
        let key = big("123456789012345678901234567890");
        let same = big("123456789012345678901234567890");
        let dict = value::dict_new(vec![(key, int(1)), (same, int(2))]);
        assert_eq!(value::as_dict(dict).map(|pairs| pairs.len()), Some(1));
        assert!(container::dict_find(value::as_dict(dict).expect("dict"), same).is_some());
        assert!(container::dict_find(value::as_dict(dict).expect("dict"), key).is_some());
        assert!(!container::dict_find(
            value::as_dict(dict).expect("dict"),
            big("123456789012345678901234567891")
        )
        .is_some());
        let set = value::set_new(vec![key]);
        assert!(container::set_contains(
            value::as_set(set).expect("set"),
            same
        ));

        // `hash()` agrees for equal values and both fit tagged integers.
        let heap_hash = hash(key);
        assert!(value::is_int(heap_hash));
        assert_eq!(heap_hash, hash(same));
        assert_eq!(rendered(hash(int(7))), rendered(hash(big("7"))));
        assert!(!exc::pending());
    }

    thread_local! {
        static SINK: std::cell::RefCell<(String, usize)> =
            const { std::cell::RefCell::new((String::new(), 0)) };
    }

    extern "C" fn sink_write(args: *const i64) -> i64 {
        // SAFETY: called with `(self, text)`.
        let values = unsafe { std::slice::from_raw_parts(args, 2) };
        SINK.with(|sink| sink.borrow_mut().0.push_str(&value::to_string(values[1])));
        NONE
    }

    extern "C" fn sink_flush(_args: *const i64) -> i64 {
        SINK.with(|sink| sink.borrow_mut().1 += 1);
        NONE
    }

    fn sink_instance() -> i64 {
        let class = value::class_new_full(
            "Sink".to_string(),
            NONE,
            vec![
                (
                    "write".to_string(),
                    value::function_new(sink_write as *const () as usize, 2, "write".to_string()),
                    MethodKind::Normal,
                ),
                (
                    "flush".to_string(),
                    value::function_new(sink_flush as *const () as usize, 1, "flush".to_string()),
                    MethodKind::Normal,
                ),
            ],
            Vec::new(),
        );
        value::instance_new(class)
    }

    #[test]
    fn print_keywords_write_to_file_with_sep_end_and_flush() {
        crate::exc::init();
        SINK.with(|sink| *sink.borrow_mut() = (String::new(), 0));
        let sink = sink_instance();
        let print_function = value::builtin_function_new(Builtin::Print);
        let args = [int(1), string("x")];

        // sep/end/file/flush are honoured; the call returns None.
        let keywords = [
            string("sep"),
            string("-"),
            string("end"),
            string("!"),
            string("file"),
            sink,
            string("flush"),
            TRUE,
        ];
        let result = call_kw(
            print_function,
            args.len(),
            args.as_ptr(),
            4,
            keywords.as_ptr(),
        );
        assert_eq!(result, NONE);
        assert!(!crate::exc::pending());
        SINK.with(|sink| {
            let state = sink.borrow();
            assert_eq!(state.0, "1-x!");
            assert_eq!(state.1, 1);
        });

        // `sep=None`/`end=None` mean the defaults.
        SINK.with(|sink| *sink.borrow_mut() = (String::new(), 0));
        let keywords = [
            string("sep"),
            NONE,
            string("end"),
            NONE,
            string("file"),
            sink,
        ];
        let _ = call_kw(
            print_function,
            args.len(),
            args.as_ptr(),
            3,
            keywords.as_ptr(),
        );
        assert!(!crate::exc::pending());
        SINK.with(|sink| assert_eq!(sink.borrow().0, "1 x\n"));

        // Non-string sep is a tagged TypeError, before any output.
        crate::exc::clear();
        SINK.with(|sink| *sink.borrow_mut() = (String::new(), 0));
        let keywords = [string("sep"), int(1), string("file"), sink];
        let _ = call_kw(
            print_function,
            args.len(),
            args.as_ptr(),
            2,
            keywords.as_ptr(),
        );
        assert_eq!(crate::exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        SINK.with(|sink| assert_eq!(sink.borrow().0, ""));
        crate::exc::clear();

        // Unknown keyword is a tagged TypeError.
        let keywords = [string("bogus"), int(1)];
        let _ = call_kw(
            print_function,
            args.len(),
            args.as_ptr(),
            1,
            keywords.as_ptr(),
        );
        assert_eq!(crate::exc::pending_tag(), crate::exc::TYPE_ERROR as i64);
        crate::exc::clear();
    }

    /// `print` without `file=` must follow a rebound `sys.stdout`
    /// (`contextlib.redirect_stdout`, `test.support.captured_stdout`) instead
    /// of writing straight to the native descriptor.
    #[test]
    fn print_routes_to_a_rebound_sys_stdout() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        SINK.with(|sink| *sink.borrow_mut() = (String::new(), 0));
        let sink = sink_instance();
        globals::set_attribute_override("sys", "stdout", sink);

        let args = [string("hello"), int(7)];
        assert_eq!(builtin_call(Builtin::Print, &args), NONE);
        assert!(!exc::pending());
        SINK.with(|sink| {
            let state = sink.borrow();
            assert_eq!(state.0, "hello 7\n");
            // The positional form does not flush a rebound stream.
            assert_eq!(state.1, 0);
        });

        // The keyword form uses the same default target and forwards an
        // explicit flush.
        SINK.with(|sink| *sink.borrow_mut() = (String::new(), 0));
        let print_function = value::builtin_function_new(Builtin::Print);
        let keywords = [string("sep"), string("-"), string("flush"), TRUE];
        let result = call_kw(
            print_function,
            args.len(),
            args.as_ptr(),
            2,
            keywords.as_ptr(),
        );
        assert_eq!(result, NONE);
        assert!(!exc::pending());
        SINK.with(|sink| {
            let state = sink.borrow();
            assert_eq!(state.0, "hello-7\n");
            assert_eq!(state.1, 1);
        });

        globals::reset();
        exc::init();
    }

    #[test]
    fn globals_view_reads_the_store_and_publishes_dynamic_writes() {
        // The global store is process-wide: hold the runtime-state lock while
        // resetting it and asserting on this module's entries.
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        globals::set("mod", "counter", int(7));
        let view = builtin_call(Builtin::Globals, &[string("mod")]);
        assert!(!crate::exc::pending());
        assert_eq!(namespace_get(view, "counter"), Some(int(7)));
        assert_eq!(view, builtin_call(Builtin::Globals, &[string("mod")]));

        // A write through the view reaches the runtime global store on the
        // next `globals()` call, so static reads and `getattr` observe it.
        container::dict_set(view, string("extra"), int(3));
        let _ = builtin_call(Builtin::Globals, &[string("mod")]);
        assert_eq!(globals::try_get("mod", "extra"), Some(int(3)));

        // The frontend's `globals()[key] = value` shape stores directly.
        assert_eq!(
            builtin_call(
                Builtin::GlobalSetDynamic,
                &[string("mod"), string("dyn"), int(5)],
            ),
            NONE
        );
        assert_eq!(globals::try_get("mod", "dyn"), Some(int(5)));

        // A first-class `globals` value has no module context.
        let _ = builtin_call(Builtin::Globals, &[]);
        assert_eq!(crate::exc::pending_tag(), RUNTIME_ERROR as i64);
        crate::exc::clear();
    }

    #[test]
    fn vars_and_dir_expose_real_namespaces() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        let class = value::class_new_full(
            "C".to_string(),
            NONE,
            vec![(
                "method".to_string(),
                value::builtin_function_new(Builtin::Len),
                MethodKind::Normal,
            )],
            vec![("attr".to_string(), int(4))],
        );
        let instance = value::instance_new(class);
        value::instance_setattr(instance, "x".to_string(), int(1));

        let mapping = builtin_call(Builtin::Vars, &[instance]);
        assert_eq!(namespace_get(mapping, "x"), Some(int(1)));

        let names = builtin_call(Builtin::Dir, &[class]);
        let names = value::as_list(names).expect("dir() returns a list");
        assert!(names
            .iter()
            .any(|name| value::as_str(*name) == Some("attr")));
        assert!(names
            .iter()
            .any(|name| value::as_str(*name) == Some("method")));

        // `dir(None)` reports NoneType's object-protocol surface instead of
        // raising NotImplementedError.
        let names = builtin_call(Builtin::Dir, &[NONE]);
        assert!(!exc::pending());
        let names = value::as_list(names).expect("dir() returns a list");
        for expected in ["__bool__", "__class__", "__subclasshook__"] {
            assert!(
                names
                    .iter()
                    .any(|name| value::as_str(*name) == Some(expected)),
                "dir(None) lacks {expected}"
            );
        }
        assert!(!names
            .iter()
            .any(|name| value::as_str(*name) == Some("__dict__")));

        // `builtins.__dict__` carries the actual builtin values, including
        // the ones without a central spec entry.
        let dict = modules::module_dict("builtins");
        assert!(namespace_get(dict, "len").is_some());
        assert!(namespace_get(dict, "eval").is_some());
        assert!(namespace_get(dict, "exec").is_some());
        assert_eq!(namespace_get(dict, "None"), Some(NONE));
    }

    /// `dir(list)` publishes CPython's full builtin type dictionary even
    /// though the runtime stores the methods in dispatch tables
    /// (`test_descrtut.py` tut3 prints it verbatim).
    #[test]
    fn dir_of_builtins_lists_the_cpython_type_surface() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let surface = |object| {
            let names = builtin_call(Builtin::Dir, &[object]);
            assert!(!exc::pending(), "{}", pending_message());
            let names = value::as_list(names).expect("dir() returns a list");
            names
                .iter()
                .map(|name| value::as_str(*name).unwrap_or("").to_string())
                .collect::<Vec<_>>()
        };
        let class = surface(value::native_class("list"));
        let expected: Vec<String> = LIST_DIR.iter().map(|name| (*name).to_string()).collect();
        assert_eq!(class, expected);
        assert!(class.windows(2).all(|pair| pair[0] < pair[1]));
        // An instance enumerates its type dictionary too (`dir(x) == dir(type(x))`).
        assert_eq!(surface(value::list_new(Vec::new())), expected);
        // A user subclass sees the inherited native methods.
        let derived = value::class_new_multi(
            "MyList".to_string(),
            vec![value::native_class("list")],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        assert!(surface(derived).iter().any(|name| name == "append"));
    }

    #[test]
    fn eval_supports_literals_and_names_and_fails_loudly() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        assert_eq!(
            rendered(builtin_call(Builtin::Eval, &[string("[1, 2]")])),
            "[1, 2]"
        );
        let function = builtin_call(Builtin::Eval, &[string("len")]);
        assert_eq!(
            value::as_function(function).map(|function| function.name.as_str()),
            Some("len")
        );
        // A name the builtins do not define is a real `NameError` (probe code
        // such as pydantic's `in_ipython` relies on it).
        let _ = builtin_call(Builtin::Eval, &[string("__IPYTHON__")]);
        assert_eq!(exc::pending_tag(), NAME_ERROR as i64);
        exc::clear();
        // Arithmetic, attributes, subscripts and caller namespaces are
        // evaluated without a compiler.
        assert_eq!(
            value::as_integer(builtin_call(Builtin::Eval, &[string("1 + 2 * 3")])),
            Some(7)
        );
        let namespace = value::dict_new(vec![(string("value"), int(5))]);
        assert_eq!(
            value::as_integer(builtin_call(
                Builtin::Eval,
                &[string("value + 1"), namespace],
            )),
            Some(6)
        );
        assert_eq!(
            value::as_integer(builtin_call(
                Builtin::Eval,
                &[string("{'k': 2}['k']"), NONE, NONE],
            )),
            Some(2)
        );
        // The runtime compiler executes calls and statements.
        let called = builtin_call(Builtin::Eval, &[string("len([1])")]);
        assert_eq!(value::as_integer(called), Some(1), "{}", pending_message());
        assert!(!exc::pending());
        let exec_globals = value::dict_new(Vec::new());
        let _ = builtin_call(Builtin::Exec, &[string("x = 1"), exec_globals]);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(namespace_get(exec_globals, "x"), Some(int(1)));
        let code = builtin_call(
            Builtin::Compile,
            &[string("x = 1"), string("<test>"), string("exec")],
        );
        assert!(!exc::pending(), "{}", pending_message());
        assert_ne!(code, NONE);
    }

    /// Runs the bounded `exec` compiler and returns the locals namespace.
    fn install_exec(source: &str, globals: i64, locals: i64) -> i64 {
        let _ = builtin_call(Builtin::Exec, &[string(source), globals, locals]);
        assert!(!exc::pending(), "{}", pending_message());
        locals
    }

    fn installed_function(namespace: i64, name: &str) -> i64 {
        namespace_get(namespace, name).expect("exec installed the function")
    }

    fn call_one(function: i64, argument: i64) -> i64 {
        call(function, 1, [argument].as_ptr())
    }

    #[test]
    fn exec_compiles_the_typing_inspection_check_forms() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        let target = value::list_new(vec![int(1)]);
        let other = value::list_new(vec![int(2)]);
        let third = value::list_new(vec![int(3)]);

        let globals = value::dict_new(vec![(string("_obj"), target)]);
        let locals = value::dict_new(Vec::new());
        install_exec(
            "def is_obj(obj: Any, /) -> bool:\n    return obj is _obj",
            globals,
            locals,
        );
        let function = installed_function(locals, "is_obj");
        assert_eq!(value::function_name(function), "is_obj");
        assert_eq!(value::function_posonly_count(function), 1);
        assert_eq!(call_one(function, target), TRUE);
        assert_eq!(call_one(function, other), FALSE);

        // Either identity check, as generated when `typing` and
        // `typing_extensions` expose different objects.
        let globals = value::dict_new(vec![(string("_t_obj"), target), (string("_te_obj"), other)]);
        let locals = value::dict_new(Vec::new());
        install_exec(
            "def is_either(obj: Any, /) -> bool:\n    return obj is _t_obj or obj is _te_obj",
            globals,
            locals,
        );
        let function = installed_function(locals, "is_either");
        assert_eq!(call_one(function, target), TRUE);
        assert_eq!(call_one(function, other), TRUE);
        assert_eq!(call_one(function, third), FALSE);

        // `isinstance` against one cached type and against a tuple of types.
        let int_type = value::type_class(int(1));
        let str_type = value::type_class(string("x"));
        let globals = value::dict_new(vec![(string("_obj"), int_type)]);
        let locals = value::dict_new(Vec::new());
        install_exec(
            "\ndef is_int(obj: Any, /) -> 'TypeIs[int]':\n    return isinstance(obj, _obj)\n",
            globals,
            locals,
        );
        let function = installed_function(locals, "is_int");
        assert_eq!(call_one(function, int(3)), TRUE);
        assert_eq!(call_one(function, string("3")), FALSE);

        let globals = value::dict_new(vec![(
            string("_objs"),
            value::tuple_new(vec![int_type, str_type]),
        )]);
        let locals = value::dict_new(Vec::new());
        install_exec(
            "def is_int_or_str(obj: Any, /) -> bool:\n    return isinstance(obj, _objs)",
            globals,
            locals,
        );
        let function = installed_function(locals, "is_int_or_str");
        assert_eq!(call_one(function, int(3)), TRUE);
        assert_eq!(call_one(function, string("3")), TRUE);
        assert_eq!(call_one(function, value::list_new(Vec::new())), FALSE);

        // The fallback form when neither module exposes the member.
        let globals = value::dict_new(Vec::new());
        let locals = value::dict_new(Vec::new());
        install_exec(
            "def never(obj: Any, /) -> bool:\n    return False",
            globals,
            locals,
        );
        let function = installed_function(locals, "never");
        assert_eq!(call_one(function, target), FALSE);
    }

    #[test]
    fn exec_resolves_names_from_globals_and_locals_and_reports_errors() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        let target = value::list_new(vec![int(1)]);

        // The name lives only in the explicit locals mapping.
        let globals = value::dict_new(Vec::new());
        let locals = value::dict_new(vec![(string("_obj"), target)]);
        install_exec(
            "def from_locals(obj: Any, /) -> bool:\n    return obj is _obj",
            globals,
            locals,
        );
        let function = installed_function(locals, "from_locals");
        assert_eq!(call_one(function, target), TRUE);

        // The name lives only in globals.
        let globals = value::dict_new(vec![(string("_obj"), target)]);
        let locals = value::dict_new(Vec::new());
        install_exec(
            "def from_globals(obj: Any, /) -> bool:\n    return obj is _obj",
            globals,
            locals,
        );
        let function = installed_function(locals, "from_globals");
        assert_eq!(call_one(function, target), TRUE);

        // With locals omitted the definition is installed in globals.
        let globals = value::dict_new(vec![(string("_obj"), target)]);
        let _ = builtin_call(
            Builtin::Exec,
            &[
                string("def in_globals(obj: Any, /) -> bool:\n    return obj is _obj"),
                globals,
            ],
        );
        assert!(!exc::pending(), "{}", pending_message());
        let function = installed_function(globals, "in_globals");
        assert_eq!(call_one(function, target), TRUE);

        // A missing name is a real NameError when the function runs.
        let globals = value::dict_new(Vec::new());
        let locals = value::dict_new(Vec::new());
        install_exec(
            "def missing(obj: Any, /) -> bool:\n    return obj is _missing",
            globals,
            locals,
        );
        let function = installed_function(locals, "missing");
        assert_eq!(call_one(function, target), NONE);
        assert_eq!(exc::pending_tag(), NAME_ERROR as i64);
        assert_eq!(pending_message(), "name '_missing' is not defined");
        exc::clear();

        // Arity and keyword calls are rejected, not silently accepted.
        assert_eq!(call(function, 0, std::ptr::null()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        let two = [target, target];
        assert_eq!(call(function, 2, two.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        let keyword = [string("obj"), target];
        assert_eq!(
            call_kw(function, 0, std::ptr::null(), 1, keyword.as_ptr()),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();

        // Non-dict namespaces and non-string source are type errors.
        let _ = builtin_call(
            Builtin::Exec,
            &[string("def f(obj, /): return False"), int(1)],
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
        let _ = builtin_call(Builtin::Exec, &[int(1)]);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn exec_function_is_a_real_function_and_rejects_unsupported_source() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        let globals = value::dict_new(vec![(string("_obj"), value::list_new(vec![int(1)]))]);
        let locals = value::dict_new(Vec::new());
        install_exec(
            "def is_obj(obj: Any, /) -> bool:\n    return obj is _obj",
            globals,
            locals,
        );
        let function = installed_function(locals, "is_obj");

        // `type(f)` is the runtime's cached `function` class, and the function
        // accepts the writable metadata `typing_inspection` assigns.
        let class = builtin_call(Builtin::Type, &[function]);
        assert!(value::as_class(class).is_some());
        assert_eq!(value::class_display_name(class), Some("function"));
        assert!(value::function_setattr(function, "__doc__", string("doc")));
        assert_eq!(rendered(value::function_doc(function)), "doc");
        let signature = value::function_signature(function);
        let positional: Vec<_> = signature
            .iter()
            .filter(|param| param.kind == ParamKind::PosOnly)
            .collect();
        assert_eq!(positional.len(), 1);
        assert_eq!(positional[0].name, "obj");

        // The runtime compiler accepts dynamic source.
        let globals = value::dict_new(Vec::new());
        let locals = value::dict_new(Vec::new());
        let _ = builtin_call(Builtin::Exec, &[string("x = 1"), globals, locals]);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(namespace_get(locals, "x"), Some(int(1)));
    }

    #[test]
    fn exec_accepts_closure_none_and_rejects_a_real_closure() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        let function = value::builtin_function_new(Builtin::Exec);
        let source = string("x = 1");
        let globals = value::dict_new(Vec::new());
        let locals = value::dict_new(Vec::new());
        let args = [source, globals, locals];

        // `closure=None` is the documented default and is accepted by the
        // runtime compiler.
        let none_pair = [string("closure"), NONE];
        let _ = call_kw(function, 3, args.as_ptr(), 1, none_pair.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(namespace_get(locals, "x"), Some(int(1)));

        // A real closure tuple needs a code object, which Hydro cannot accept.
        let cells = value::tuple_new(vec![NONE]);
        let pair = [string("closure"), cells];
        let _ = call_kw(function, 3, args.as_ptr(), 1, pair.as_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "closure can only be used when source is a code object"
        );
        exc::clear();

        // Five arguments are still too many.
        let too_many = [source, globals, locals, NONE, NONE];
        let _ = builtin_call(Builtin::Exec, &too_many);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert!(
            pending_message().contains("1 to 4"),
            "{}",
            pending_message()
        );
        exc::clear();
    }

    /// Builds a function whose only reference to the globals mapping is the
    /// function's own GC edge.
    #[inline(never)]
    fn build_exec_gc_function() -> i64 {
        let target = value::list_new(vec![int(1)]);
        let globals = value::dict_new(vec![(string("_obj"), target)]);
        let locals = value::dict_new(Vec::new());
        let source = string("def gc_check(obj: Any, /) -> bool:\n    return obj is _obj");
        let _ = builtin_call(Builtin::Exec, &[source, globals, locals]);
        assert!(!exc::pending(), "{}", pending_message());
        namespace_get(locals, "gc_check").expect("installed")
    }

    /// Overwrites stale tagged values left by [`build_exec_gc_function`] so
    /// the conservative scan cannot keep the mapping alive by accident.
    #[inline(never)]
    fn scrub_exec_stack() {
        let mut buffer = [0u8; 64 * 1024];
        std::hint::black_box(&mut buffer);
        buffer[0] = 0;
        std::hint::black_box(&buffer);
    }

    #[test]
    fn exec_function_keeps_its_globals_mapping_alive() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        globals::reset();
        let function = build_exec_gc_function();
        let roots = crate::heap::root_values(&[function]);
        scrub_exec_stack();
        for _ in 0..128 {
            let _ = string("garbage");
        }
        crate::heap::collect();

        let func = value::as_function(function).expect("function value");
        assert!(
            matches!(func.body, FunctionBody::Wrapper { .. }),
            "expected a runtime-compiled wrapper"
        );
        let globals_ns = value::function_signature(function)
            .iter()
            .find(|param| param.name == "\u{0}hydro-globals")
            .and_then(|param| param.default)
            .expect("globals mapping is retained as a hidden default");
        let target = namespace_get(globals_ns, "_obj").expect("globals entry survived");
        assert_eq!(call_one(function, target), TRUE);
        assert!(!exc::pending(), "{}", pending_message());
        let other = value::list_new(vec![int(2)]);
        assert_eq!(call_one(function, other), FALSE);
        crate::heap::release_roots(roots);
    }

    #[test]
    fn class_from_namespace_binds_functions_as_normal_methods() {
        exc::init();
        let namespace = value::dict_new(Vec::new());
        container::dict_set(namespace, string("answer"), int(42));
        container::dict_set(
            namespace,
            string("size"),
            value::builtin_function_new(Builtin::Len),
        );
        let class = builtin_call(
            Builtin::ClassFromNamespace,
            &[string("K"), value::tuple_new(Vec::new()), NONE, namespace],
        );
        assert!(!crate::exc::pending());
        assert!(matches!(
            value::class_lookup(class, "answer"),
            Some(value::ClassEntry::Attr(value)) if value == int(42)
        ));
        assert!(matches!(
            value::class_lookup(class, "size"),
            Some(value::ClassEntry::Method(MethodKind::Normal, _))
        ));
    }

    #[test]
    fn deferred_import_resolves_registered_modules_by_exact_name() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();
        // A compiled module is registered by the `__name__` global its
        // initializer stores; submodules are ordinary dotted entries.
        globals::set("pkg", "__name__", string("pkg"));
        globals::set("pkg.sub", "__name__", string("pkg.sub"));
        globals::set("pkg.sub", "value", int(7));

        // Module alias (`import pkg.sub as s`).
        let module = deferred_import("pkg.sub", None, None);
        assert!(!exc::pending());
        assert_eq!(value::as_module(module).map(|m| m.name()), Some("pkg.sub"));

        // `from pkg import sub` returns the preloaded submodule, not an
        // attribute of the package.
        let submodule = deferred_import("pkg", Some("sub"), None);
        assert!(!exc::pending());
        assert_eq!(
            value::as_module(submodule).map(|m| m.name()),
            Some("pkg.sub")
        );

        // `from pkg.sub import value` returns the module attribute.
        let attribute = deferred_import("pkg.sub", Some("value"), None);
        assert!(!exc::pending());
        assert_eq!(value::as_integer(attribute), Some(7));

        // A member the package does not provide is a failed from-import: the
        // module exists, so the error is `ImportError`, exactly like CPython.
        exc::clear();
        assert_eq!(deferred_import("pkg", Some("missing"), None), NONE);
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);
        assert_eq!(pending_message(), "cannot import name 'missing' from 'pkg'");

        // A missing module alias reports its own exact name.
        exc::clear();
        assert_eq!(deferred_import("nowhere", None, None), NONE);
        assert_eq!(exc::pending_tag(), exc::MODULE_NOT_FOUND_ERROR as i64);
        assert_eq!(pending_message(), "No module named 'nowhere'");

        globals::reset();
        exc::init();
    }

    #[test]
    fn deferred_import_reports_missing_native_members_as_import_errors() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();

        // `from _socket import NOPE`: the native module exists, so a missing
        // member is an `ImportError` that an `except ImportError` handler
        // catches, not an `AttributeError`.
        assert_eq!(deferred_import("_socket", Some("NOPE"), None), NONE);
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);
        assert_eq!(
            pending_message(),
            "cannot import name 'NOPE' from '_socket'"
        );
        exc::clear();

        // A member the spec provides still resolves to its runtime value.
        let function = deferred_import("_socket", Some("gethostname"), None);
        assert!(!exc::pending());
        assert!(value::as_function(function).is_some());

        globals::reset();
        exc::init();
    }

    #[test]
    fn deferred_import_of_an_extension_module_value_keeps_its_path() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();

        // Without a loadable shared object, the module value itself is still
        // materialised lazily under its import name.
        let module = deferred_import("ext", None, Some("/nonexistent/ext.abi3.so"));
        assert!(!exc::pending());
        assert_eq!(value::as_module(module).map(|m| m.name()), Some("ext"));
        exc::clear();

        // `from ext import member` must load the shared object; a failure is
        // an `ImportError` (not the `RuntimeError` a plain attribute read
        // reports), so an optional-import handler catches it.
        assert_eq!(
            deferred_import("ext", Some("NOPE"), Some("/nonexistent/ext.abi3.so")),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);

        globals::reset();
        exc::init();
    }

    #[test]
    fn cannot_import_name_reports_the_cpython_message() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        globals::reset();
        exc::init();

        assert_eq!(cannot_import_name("NOPE", "_socket"), NONE);
        assert_eq!(exc::pending_tag(), exc::IMPORT_ERROR as i64);
        assert_eq!(
            pending_message(),
            "cannot import name 'NOPE' from '_socket'"
        );

        globals::reset();
        exc::init();
    }

    extern "C" fn int_probe_seven(_argv: *const i64) -> i64 {
        value::encode_int(7).expect("representable")
    }

    extern "C" fn int_probe_nine(_argv: *const i64) -> i64 {
        value::encode_int(9).expect("representable")
    }

    extern "C" fn int_probe_float(_argv: *const i64) -> i64 {
        value::float_new(2.5)
    }

    extern "C" fn int_probe_true(_argv: *const i64) -> i64 {
        TRUE
    }

    /// Stand-in metaclass `__call__`: returns a marker, so an intercepted
    /// construction is observable instead of only raising.
    extern "C" fn typed_dict_metaclass_call(_argv: *const i64) -> i64 {
        value::str_alloc("metaclass __call__ ran".to_string())
    }

    #[test]
    fn typed_dict_construction_wins_over_metaclass_call() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        // `typing_extensions` creates TypedDicts with `_TypedDictMeta`, whose
        // `__call__` is the plain `dict` callable. Construction must keep
        // building a dict (arbitrary keywords included) instead of being
        // intercepted by the metaclass hook.
        let metaclass_call = value::function_new(
            typed_dict_metaclass_call as *const () as usize,
            1,
            "_TypedDictMeta.__call__".to_string(),
        );
        value::function_set_signature(
            metaclass_call,
            vec![value::ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            }],
        );
        value::function_set_full_entry(
            metaclass_call,
            typed_dict_metaclass_call as *const () as usize,
        );
        let call_roots = crate::heap::root_values(&[metaclass_call]);
        let metaclass = value::class_new(
            "_TypedDictMeta".to_string(),
            value::native_type_class(),
            vec![("__call__".to_string(), metaclass_call)],
        );
        let typed_dict = value::class_new("TypedDict".to_string(), NONE, Vec::new());
        let class_roots = crate::heap::root_values(&[typed_dict, metaclass]);
        let config_dict = value::class_new_multi(
            "ConfigDict".to_string(),
            vec![typed_dict],
            metaclass,
            Vec::new(),
            Vec::new(),
        );
        crate::heap::release_roots(class_roots);
        crate::heap::release_roots(call_roots);
        assert!(!exc::pending(), "{}", pending_message());

        let keywords = [string("title"), NONE, string("total"), FALSE];
        let keyword_roots = crate::heap::root_values(&keywords);
        let built = call_kw(config_dict, 0, std::ptr::null(), 2, keywords.as_ptr());
        crate::heap::release_roots(keyword_roots);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::as_dict(built)
                .expect("TypedDict call builds a dict")
                .len(),
            2
        );
        assert_eq!(value::repr(built), "{'title': None, 'total': False}");

        // A regular class built by the same metaclass still dispatches
        // through `__call__`.
        let plain = value::class_new_multi(
            "Plain".to_string(),
            Vec::new(),
            metaclass,
            Vec::new(),
            Vec::new(),
        );
        let plain_roots = crate::heap::root_values(&[plain]);
        let result = call_kw(plain, 0, std::ptr::null(), 0, std::ptr::null());
        crate::heap::release_roots(plain_roots);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::to_string(result), "metaclass __call__ ran");
    }

    fn method_entries(methods: &[(&str, extern "C" fn(*const i64) -> i64)]) -> Vec<(String, i64)> {
        methods
            .iter()
            .map(|(method, probe)| {
                (
                    method.to_string(),
                    value::function_new(*probe as *const () as usize, 1, method.to_string()),
                )
            })
            .collect()
    }

    fn int_method_class(name: &str, methods: &[(&str, extern "C" fn(*const i64) -> i64)]) -> i64 {
        value::class_new(name.to_string(), NONE, method_entries(methods))
    }

    /// A metaclass fixture: a `type` subclass carrying the given methods.
    fn type_method_class(name: &str, methods: &[(&str, extern "C" fn(*const i64) -> i64)]) -> i64 {
        value::class_new(
            name.to_string(),
            value::native_type_class(),
            method_entries(methods),
        )
    }

    #[test]
    fn int_uses_the_int_and_index_protocols() {
        exc::init();
        // `__int__` is preferred and its result is the integer.
        let ipv4_like = int_method_class("IPv4Like", &[("__int__", int_probe_seven)]);
        let instance = value::instance_new(ipv4_like);
        assert_eq!(as_int(builtin_call(Builtin::Int, &[instance])), 7);

        // `__index__` is the fallback when `__int__` is absent.
        let indexed = int_method_class("Indexed", &[("__index__", int_probe_nine)]);
        let instance = value::instance_new(indexed);
        assert_eq!(as_int(builtin_call(Builtin::Int, &[instance])), 9);

        // `__int__` wins over `__index__`.
        let both = int_method_class(
            "Both",
            &[("__int__", int_probe_seven), ("__index__", int_probe_nine)],
        );
        assert_eq!(
            as_int(builtin_call(Builtin::Int, &[value::instance_new(both)])),
            7
        );

        // A non-int result is the protocol's TypeError.
        let bad = int_method_class("BadInt", &[("__int__", int_probe_float)]);
        assert_eq!(
            builtin_call(Builtin::Int, &[value::instance_new(bad)]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "__int__ returned non-int (type float)");
        exc::clear();

        // CPython still accepts `bool` (deprecated); convert silently.
        let boolean = int_method_class("BoolInt", &[("__int__", int_probe_true)]);
        assert_eq!(
            as_int(builtin_call(Builtin::Int, &[value::instance_new(boolean)])),
            1
        );

        // No protocol: the generic message names the class.
        let plain = value::instance_new(value::class_new("Plain".to_string(), NONE, Vec::new()));
        assert_eq!(builtin_call(Builtin::Int, &[plain]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert!(pending_message().ends_with("not 'Plain'"));
        exc::clear();

        // A class object converts through its metaclass's `__int__`.
        let meta = type_method_class("Meta", &[("__int__", int_probe_seven)]);
        let class = value::class_new_multi(
            "MetaInstance".to_string(),
            Vec::new(),
            meta,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(as_int(builtin_call(Builtin::Int, &[class])), 7);

        // `int("10", base=2)`: the only keyword CPython accepts.
        let int_fn = value::builtin_function_new(Builtin::Int);
        let mut words = [string("base"), int(2)];
        assert_eq!(
            as_int(call_kw(
                int_fn,
                1,
                [string("10")].as_ptr(),
                1,
                words.as_mut_ptr()
            )),
            2
        );
        // `int(base=2)` has no string operand.
        assert_eq!(
            call_kw(int_fn, 0, std::ptr::null(), 1, words.as_mut_ptr()),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "int() missing string argument");
        exc::clear();
        // An unexpected keyword is rejected by name.
        let mut words = [string("encoding"), string("utf-8")];
        assert_eq!(
            call_kw(int_fn, 1, [string("10")].as_ptr(), 1, words.as_mut_ptr()),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "int() got an unexpected keyword argument 'encoding'"
        );
        exc::clear();

        // An explicit base never uses the protocol.
        let instance = value::instance_new(ipv4_like);
        assert_eq!(builtin_call(Builtin::Int, &[instance, int(10)]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "int() can't convert non-string with explicit base"
        );
    }

    /// `bin`/`oct`/`hex` convert through `PyNumber_Index` (`__index__`), not
    /// `__int__`, and convert a non-int result into the protocol TypeError.
    #[test]
    fn radix_literals_use_the_index_protocol() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        extern "C" fn probe_str(_argv: *const i64) -> i64 {
            value::str_from_bytes(b"not-an-int")
        }
        let indexed = int_method_class("Indexed", &[("__index__", int_probe_nine)]);
        let instance = value::instance_new(indexed);
        assert_eq!(
            value::as_str(oct_value(instance)).map(str::to_string),
            Some("0o11".to_string())
        );
        assert_eq!(
            value::as_str(hex_value(instance)).map(str::to_string),
            Some("0x9".to_string())
        );
        assert_eq!(
            value::as_str(bin_value(instance)).map(str::to_string),
            Some("0b1001".to_string())
        );
        assert!(!exc::pending());

        // `__int__` alone does not satisfy the index protocol.
        let int_only = int_method_class("IntOnly", &[("__int__", int_probe_seven)]);
        assert_eq!(oct_value(value::instance_new(int_only)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "'IntOnly' object cannot be interpreted as an integer"
        );
        exc::clear();

        // A non-int `__index__` result is the protocol's own TypeError.
        let bad = int_method_class("BadIndex", &[("__index__", probe_str)]);
        assert_eq!(hex_value(value::instance_new(bad)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "__index__ returned non-int (type str)");
        exc::clear();

        // Plain integers, bools and big integers keep their exact digits.
        assert_eq!(
            value::as_str(hex_value(int(-255))).map(str::to_string),
            Some("-0xff".to_string())
        );
        assert_eq!(
            value::as_str(oct_value(TRUE)).map(str::to_string),
            Some("0o1".to_string())
        );
        assert_eq!(
            value::as_str(hex_value(value::bigint_new(
                num_bigint::BigInt::from(1u8) << 100
            )))
            .map(str::to_string),
            Some(format!("0x1{}", "0".repeat(25)))
        );
        assert!(!exc::pending());
    }

    #[test]
    fn memoryview_keyword_binds_object() {
        exc::init();
        let memoryview = value::builtin_function_new(Builtin::MemoryView);
        let data = value::bytes_new(b"abc".to_vec());
        let roots = crate::heap::root_values(&[data]);
        let mut words = [string("object"), data];
        let view = call_kw(memoryview, 0, std::ptr::null(), 1, words.as_mut_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert!(value::as_memoryview(view).is_some());

        // Any other keyword name is rejected instead of being dropped.
        let mut words = [string("argument"), data];
        let _ = call_kw(memoryview, 0, std::ptr::null(), 1, words.as_mut_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "memoryview() got an unexpected keyword argument 'argument'"
        );
        exc::clear();

        // A positional operand and the named one collide.
        let mut words = [string("object"), data];
        let _ = call_kw(memoryview, 1, [data].as_ptr(), 1, words.as_mut_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "memoryview() takes at most 1 argument (2 given)"
        );
        exc::clear();
        crate::heap::release_roots(roots);
    }

    #[test]
    fn bool_rejects_keywords_through_the_generic_binder() {
        exc::init();
        // `bool`/`float`/`list`/`tuple` expose only positional operands;
        // the compiler forwards the names and the runtime rejects them.
        let boolean = value::builtin_function_new(Builtin::Bool);
        let mut words = [string("x"), int(10)];
        let _ = call_kw(boolean, 0, std::ptr::null(), 1, words.as_mut_ptr());
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "bool() does not accept keyword arguments"
        );
        exc::clear();
    }

    #[test]
    fn bytes_accepts_general_iterables() {
        exc::init();
        // A range is not a list/tuple/set, so it exercises the iterator path.
        let from_range = builtin_call(Builtin::Bytes, &[value::range_new(65, 68, 1)]);
        assert_eq!(value::as_bytes(from_range), Some(&b"ABC"[..]));
        // A stepped range follows the range values, not the index:
        // 65, 67, 69 -> b"ACE".
        let stepped = builtin_call(Builtin::Bytes, &[value::range_new(65, 70, 2)]);
        assert_eq!(value::as_bytes(stepped), Some(&b"ACE"[..]));
        // An element above 255 is CPython's ValueError.
        assert_eq!(
            builtin_call(Builtin::Bytes, &[value::range_new(250, 258, 1)]),
            NONE
        );
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(pending_message(), "bytes must be in range(0, 256)");
        exc::clear();

        // Mapping iteration yields keys, exactly like CPython; the key must
        // be integer-convertible (`bytes({'A': 1})` is a TypeError there).
        let mapping = value::dict_new(vec![(int(65), int(1))]);
        let from_dict = builtin_call(Builtin::Bytes, &[mapping]);
        assert_eq!(value::as_bytes(from_dict), Some(&b"A"[..]));

        // An element that is not index-convertible reports its own type.
        let bad = value::list_new(vec![string("x")]);
        assert_eq!(builtin_call(Builtin::Bytes, &[bad]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "'str' object cannot be interpreted as an integer"
        );
        exc::clear();

        // A non-iterable reports the constructor's message, not the iterator's.
        let obj = value::instance_new(value::class_new(
            "NotIterable".to_string(),
            NONE,
            Vec::new(),
        ));
        assert_eq!(builtin_call(Builtin::Bytes, &[obj]), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "cannot convert 'NotIterable' object to bytes"
        );
    }

    #[test]
    fn bytes_fromhex_matches_cpython() {
        exc::init();
        assert_eq!(value::as_bytes(bytes_fromhex(string(""))), Some(&b""[..]));
        assert_eq!(
            value::as_bytes(bytes_fromhex(string(" 00\t0a\n0B\r0c\x0b"))),
            Some(&[0x00, 0x0a, 0x0b, 0x0c][..])
        );
        // Bytes-like operands use byte positions in error messages.
        let bytes_operand = value::bytes_new(b"00 01".to_vec());
        assert_eq!(
            value::as_bytes(bytes_fromhex(bytes_operand)),
            Some(&[0x00, 0x01][..])
        );
        let buffer = value::bytearray_new(b"fF".to_vec());
        assert_eq!(value::as_bytes(bytes_fromhex(buffer)), Some(&[0xff][..]));

        // Whitespace inside a pair is the whitespace character's error.
        assert_eq!(bytes_fromhex(string("0 0")), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "non-hexadecimal number found in fromhex() arg at position 1"
        );
        exc::clear();

        assert_eq!(bytes_fromhex(string("000")), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "fromhex() arg must contain an even number of hexadecimal digits"
        );
        exc::clear();

        // A non-ASCII character is reported at its own index.
        assert_eq!(bytes_fromhex(string("00\u{a0}01")), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "non-hexadecimal number found in fromhex() arg at position 2"
        );
        exc::clear();

        assert_eq!(bytes_fromhex(int(3)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "fromhex() argument must be str or bytes-like, not int"
        );
    }

    #[test]
    fn float_fromhex_matches_cpython() {
        exc::init();
        // Hex digits, an optional `0x`, and the binary exponent.
        assert_eq!(
            value::as_float(float_fromhex(string("0x1.a934f0979a371p-2"))),
            Some(0.4152410118609203)
        );
        // Without `0x`, digits are still hexadecimal: `1.5` is 1 + 5/16 and
        // `1e3` is 0x1e3.
        assert_eq!(value::as_float(float_fromhex(string("1.5"))), Some(1.3125));
        assert_eq!(value::as_float(float_fromhex(string("1e3"))), Some(483.0));
        assert_eq!(
            value::as_float(float_fromhex(string("  +0x1p3  "))),
            Some(8.0)
        );
        assert_eq!(
            value::as_float(float_fromhex(string("-inf"))),
            Some(f64::NEG_INFINITY)
        );
        assert!(value::as_float(float_fromhex(string("nan"))).is_some_and(f64::is_nan));

        for source in ["", "  ", "0x", ".", "0x1p", "0x1p+", "1__0", "1 2", "nanx"] {
            assert_eq!(float_fromhex(string(source)), NONE, "{source:?}");
            assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
            assert_eq!(
                pending_message(),
                "invalid hexadecimal floating-point string"
            );
            exc::clear();
        }
        // Only `str` is accepted.
        assert_eq!(float_fromhex(int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "bad argument type for built-in operation"
        );
    }

    /// A native scalar subclass allocates an instance that carries the wrapped
    /// scalar payload: `class N(int): pass; N(3)`.
    #[test]
    fn scalar_subclass_constructs_and_behaves_like_its_builtin() {
        crate::exc::init();
        let int_class = value::native_class("int");
        let class = value::class_new_multi(
            "N".to_string(),
            vec![int_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let args = [int(3)];
        let instance = call(class, 1, args.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::as_instance(instance).map(|state| state.class),
            Some(class)
        );
        assert_eq!(value::as_integer(instance), Some(3));
        assert_eq!(value::type_class(instance), class);
        assert_eq!(value::repr(instance), "3");
        assert_eq!(value::to_string(instance), "3");
        assert_eq!(
            value::as_integer(builtin_call(Builtin::Int, &[instance])),
            Some(3)
        );
        assert!(crate::container::equals(instance, int(3)));
        assert_eq!(hash(instance), hash(int(3)));
        // Operator dispatch must not fall back to `object.__eq__` identity.
        assert_eq!(
            crate::ops::binop(crate::ops::OP_EQ, instance, int(3)),
            value::TRUE
        );
        assert_eq!(
            crate::ops::binop(crate::ops::OP_NE, instance, int(3)),
            value::FALSE
        );
        assert_eq!(
            value::as_integer(crate::ops::binop(crate::ops::OP_ADD, instance, int(1))),
            Some(4)
        );
        assert!(value::truthy(builtin_call(
            Builtin::Isinstance,
            &[instance, int_class]
        )));
        // The source spelling `isinstance(x, int)` uses the builtin value.
        assert!(value::truthy(builtin_call(
            Builtin::Isinstance,
            &[instance, value::builtin_function_new(Builtin::Int)]
        )));
        assert!(value::truthy(instance));
        assert_eq!(
            value::as_str(format_builtin(instance, string("04d"), 0)),
            Some("0003")
        );

        // A subclass with no own `__init__` inherits `object.__init__`, which
        // must ignore the arguments the scalar constructor already consumed.
        assert!(!exc::pending());

        // Invalid construction keeps the scalar constructor's error.
        let too_many = [int(1), int(2), int(3)];
        assert_eq!(call(class, 3, too_many.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert!(pending_message().contains("int()"));
        exc::clear();

        // A plain class keeps rejecting constructor arguments.
        let plain = value::class_new("Plain".to_string(), NONE, Vec::new());
        assert_eq!(call(plain, 1, args.as_ptr()), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::clear();
    }

    /// `class S(str)` and `class B(bytes)` expose the wrapped value through the
    /// scalar views, rendering, equality and inherited methods.
    #[test]
    fn scalar_subclasses_wrap_str_and_bytes() {
        crate::exc::init();
        let str_class = value::native_class("str");
        let sclass = value::class_new_multi(
            "S".to_string(),
            vec![str_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let text = [string("a")];
        let instance = call(sclass, 1, text.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_str(instance), Some("a"));
        assert_eq!(value::repr(instance), "'a'");
        assert_eq!(value::to_string(instance), "a");
        assert!(crate::container::equals(instance, string("a")));
        // A string hash is a full SipHash value beyond the tagged range, so the
        // two results are distinct `BigInt` objects with the same number.
        assert!(crate::container::equals(hash(instance), hash(string("a"))));
        assert!(value::truthy(builtin_call(
            Builtin::Isinstance,
            &[instance, str_class]
        )));
        let upper = crate::methods::call(instance, b"upper".as_ptr(), 5, 0, std::ptr::null());
        assert_eq!(value::as_str(upper), Some("A"));
        assert!(!exc::pending());

        let bytes_class = value::native_class("bytes");
        let bclass = value::class_new_multi(
            "B".to_string(),
            vec![bytes_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let data = [value::bytes_new(b"xy".to_vec())];
        let instance = call(bclass, 1, data.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_bytes(instance), Some(&b"xy"[..]));
        assert_eq!(value::repr(instance), "b'xy'");
        assert!(value::truthy(builtin_call(
            Builtin::Isinstance,
            &[instance, bytes_class]
        )));

        let float_class = value::native_class("float");
        let fclass = value::class_new_multi(
            "F".to_string(),
            vec![float_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let zero = call(fclass, 0, std::ptr::null());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_float(zero), Some(0.0));
        let arg = [string("1.5")];
        let instance = call(fclass, 1, arg.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_float(instance), Some(1.5));
        assert_eq!(value::repr(instance), "1.5");
        assert!(value::truthy(builtin_call(
            Builtin::Isinstance,
            &[instance, float_class]
        )));

        // CPython rejects `class Bool(bool)`: `type 'bool' is not an
        // acceptable base type`.
        let bool_class = value::native_class("bool");
        let bclass = value::class_new_multi(
            "Bool".to_string(),
            vec![bool_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(bclass, NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert!(
            pending_message().contains("type 'bool' is not an acceptable base type"),
            "{}",
            pending_message()
        );
        exc::clear();
    }

    /// `int.__new__(cls, value)` (the path `enum.py` uses to build IntEnum
    /// members) allocates the subclass instance instead of returning the
    /// class or a plain int.
    #[test]
    fn scalar_new_allocates_a_subclass_instance() {
        crate::exc::init();
        let int_class = value::native_class("int");
        let class = value::class_new_multi(
            "E".to_string(),
            vec![int_class],
            NONE,
            Vec::new(),
            Vec::new(),
        );
        let args = [class, int(1)];
        let member = crate::modules::call_native("builtins", "__scalar_new__", 2, args.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::as_instance(member).map(|state| state.class),
            Some(class)
        );
        assert_eq!(value::as_integer(member), Some(1));
        assert_eq!(value::repr(member), "1");

        // The bound spelling `int.__new__(cls, value)` takes the same path.
        let int_fn = value::builtin_function_new(Builtin::Int);
        let new_fn = crate::methods::getattr(int_fn, b"__new__".as_ptr(), 7);
        assert!(!exc::pending(), "{}", pending_message());
        let args = [class, int(2)];
        let member = call(new_fn, 2, args.as_ptr());
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::as_instance(member).map(|state| state.class),
            Some(class)
        );
        assert_eq!(value::as_integer(member), Some(2));

        // The exact native class still yields the plain builtin value.
        let args = [int_class, int(3)];
        let plain = crate::modules::call_native("builtins", "__scalar_new__", 2, args.as_ptr());
        assert!(value::is_int(plain));
        assert_eq!(value::as_integer(plain), Some(3));
    }

    #[test]
    fn bool_uses_the_bool_protocol() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        extern "C" fn returns_none(_argv: *const i64) -> i64 {
            NONE
        }
        extern "C" fn returns_false(_argv: *const i64) -> i64 {
            FALSE
        }
        let bad = value::class_new(
            "BadBool".to_string(),
            NONE,
            vec![(
                "__bool__".to_string(),
                value::function_new(
                    returns_none as *const () as usize,
                    1,
                    "__bool__".to_string(),
                ),
            )],
        );
        assert_eq!(
            builtin_call(Builtin::Bool, &[value::instance_new(bad)]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert!(pending_message().contains("__bool__ should return bool"));
        exc::init();

        let falsey = value::class_new(
            "Falsey".to_string(),
            NONE,
            vec![(
                "__bool__".to_string(),
                value::function_new(
                    returns_false as *const () as usize,
                    1,
                    "__bool__".to_string(),
                ),
            )],
        );
        assert_eq!(
            builtin_call(Builtin::Bool, &[value::instance_new(falsey)]),
            FALSE
        );
        assert!(!exc::pending());

        // Plain values keep using their inherent truth value.
        assert_eq!(
            builtin_call(Builtin::Bool, &[value::list_new(Vec::new())]),
            FALSE
        );
        assert_eq!(builtin_call(Builtin::Bool, &[int(3)]), TRUE);
        assert!(!exc::pending());
    }

    #[test]
    fn abs_uses_the_abs_protocol() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        extern "C" fn returns_seven(_argv: *const i64) -> i64 {
            int(7)
        }
        extern "C" fn declines(_argv: *const i64) -> i64 {
            value::NOT_IMPLEMENTED
        }
        let positive = value::class_new(
            "Positive".to_string(),
            NONE,
            vec![(
                "__abs__".to_string(),
                value::function_new(
                    returns_seven as *const () as usize,
                    1,
                    "__abs__".to_string(),
                ),
            )],
        );
        assert_eq!(abs(value::instance_new(positive)), int(7));
        assert!(!exc::pending());

        let undecided = value::class_new(
            "Undecided".to_string(),
            NONE,
            vec![(
                "__abs__".to_string(),
                value::function_new(declines as *const () as usize, 1, "__abs__".to_string()),
            )],
        );
        assert_eq!(abs(value::instance_new(undecided)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "bad operand type for abs(): 'Undecided'");
        exc::init();

        // The scalar fast paths still answer before the protocol.
        assert_eq!(abs(int(-4)), int(4));
        assert!(!exc::pending());
    }

    #[test]
    fn isinstance_walks_abstract_bases() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();

        // `target.__bases__` is an empty tuple: it is a valid non-type class
        // operand, but nothing derives from it.
        fn knob(bases: i64) -> i64 {
            let class = value::class_new_full(
                "Knob".to_string(),
                NONE,
                Vec::new(),
                vec![("__bases__".to_string(), bases)],
            );
            value::instance_new(class)
        }
        let target = knob(value::tuple_new(Vec::new()));
        let mid = knob(value::tuple_new(vec![target]));
        // `leaf.__class__` is the non-class `mid`, whose `__bases__` names
        // `target`: exactly CPython's `abstract_issubclass` walk.
        let holder = value::class_new_full(
            "Holder".to_string(),
            NONE,
            Vec::new(),
            vec![("__class__".to_string(), mid)],
        );
        let leaf = value::instance_new(holder);
        assert_eq!(isinstance(leaf, target), TRUE);
        assert!(!exc::pending());

        // A non-type operand with no tuple `__bases__` is a TypeError.
        let plain = value::instance_new(value::class_new("Plain".to_string(), NONE, Vec::new()));
        assert_eq!(isinstance(leaf, plain), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();

        // A non-tuple `__bases__` is the same argument error.
        let malformed = value::instance_new(value::class_new_full(
            "Malformed".to_string(),
            NONE,
            Vec::new(),
            vec![("__bases__".to_string(), int(3))],
        ));
        assert_eq!(isinstance(leaf, malformed), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        exc::init();

        // A proxy whose `__class__` is a class derived from the target matches
        // through CPython's slow `object_isinstance` retry.
        let base = value::class_new("Base".to_string(), NONE, Vec::new());
        let derived = value::class_new("Derived".to_string(), base, Vec::new());
        let proxy_class = value::class_new_full(
            "Proxy".to_string(),
            NONE,
            Vec::new(),
            vec![("__class__".to_string(), derived)],
        );
        assert_eq!(isinstance(value::instance_new(proxy_class), base), TRUE);
        assert!(!exc::pending());

        // `issubclass` validates the derived operand through `__bases__` too.
        assert_eq!(
            issubclass(mid, target),
            TRUE,
            "{}",
            if exc::pending() {
                pending_message()
            } else {
                String::new()
            }
        );
        assert!(!exc::pending());
        exc::init();
    }

    /// bpo-30570: a `__getattr__` that yields a cyclic `__bases__` tuple must
    /// exhaust the recursion budget with `RecursionError`. The bases walk must
    /// not lose that error by treating the next `__bases__` lookup as a plain
    /// missing attribute.
    #[test]
    fn issubclass_cyclic_bases_raise_recursion_error() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        extern "C" fn returns_self_and_none(argv: *const i64) -> i64 {
            // SAFETY: `__getattr__` receives `(self, name)`; only `self` is
            // read.
            let this = unsafe { *argv };
            value::tuple_new(vec![this, NONE])
        }
        let class = value::class_new(
            "Failure".to_string(),
            NONE,
            vec![(
                "__getattr__".to_string(),
                value::function_new(
                    returns_self_and_none as *const () as usize,
                    2,
                    "__getattr__".to_string(),
                ),
            )],
        );
        let instance = value::instance_new(class);
        let result = issubclass(instance, value::native_class("int"));
        assert_eq!(result, NONE);
        assert_eq!(exc::pending_tag(), exc::RECURSION_ERROR as i64);
        assert!(pending_message().contains("maximum recursion depth exceeded"));
    }

    #[test]
    fn isinstance_propagates_non_attribute_class_errors() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        extern "C" fn raises(_argv: *const i64) -> i64 {
            exc::raise_with_message(RUNTIME_ERROR, "class lookup failed")
        }
        let getter = value::function_new(raises as *const () as usize, 1, "__class__".to_string());
        let class = value::class_new_full(
            "RaisingClass".to_string(),
            NONE,
            Vec::new(),
            vec![(
                "__class__".to_string(),
                value::property_new(getter, NONE, NONE),
            )],
        );
        let instance = value::instance_new(class);
        assert_eq!(
            isinstance(instance, value::builtin_function_new(Builtin::Bool)),
            NONE
        );
        assert_eq!(exc::pending_tag(), RUNTIME_ERROR as i64);
        assert_eq!(pending_message(), "class lookup failed");
        exc::init();
    }

    #[test]
    fn issubclass_reports_cyclic_bases_as_recursion_error() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let cycle = value::instance_new(value::class_new("Cycle".to_string(), NONE, Vec::new()));
        let roots = crate::heap::root_values(&[cycle]);
        let bases = value::tuple_new(vec![cycle, cycle, cycle]);
        value::instance_setattr(cycle, "__bases__".to_string(), bases);
        assert_eq!(
            issubclass(cycle, value::builtin_function_new(Builtin::Int)),
            NONE
        );
        assert_eq!(exc::pending_tag(), exc::RECURSION_ERROR as i64);
        crate::heap::release_roots(roots);
        exc::init();
    }

    #[test]
    fn issubclass_accepts_nested_tuples_and_empty_tuples() {
        exc::init();
        let int_type = value::builtin_function_new(Builtin::Int);
        let str_type = value::builtin_function_new(Builtin::Str);
        assert_eq!(
            issubclass(
                int_type,
                value::tuple_new(vec![str_type, value::tuple_new(vec![int_type])])
            ),
            TRUE
        );
        assert!(!exc::pending());
        // CPython answers an empty tuple without validating the derived operand.
        assert_eq!(issubclass(int(1), value::tuple_new(Vec::new())), FALSE);
        assert!(!exc::pending());
    }

    #[test]
    fn super_arity_and_supercheck_messages_match_cpython() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let int_type = value::builtin_function_new(Builtin::Int);
        assert_eq!(
            builtin_call(Builtin::Super, &[int_type, int_type, int_type]),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "super() expected at most 2 arguments, got 3"
        );
        exc::init();

        let c_class = value::class_new("C".to_string(), NONE, Vec::new());
        let c = value::instance_new(c_class);
        assert_eq!(builtin_call(Builtin::Super, &[int_type, c]), NONE);
        assert_eq!(
            pending_message(),
            "super(type, obj): obj (instance of C) is not an instance or subtype of type (int)."
        );
        exc::init();

        let c_type = c_class;
        let list_type = value::builtin_function_new(Builtin::List);
        assert_eq!(builtin_call(Builtin::Super, &[c_type, list_type]), NONE);
        assert_eq!(
            pending_message(),
            "super(type, obj): obj (type list) is not an instance or subtype of type (C)."
        );
        exc::init();
    }

    #[test]
    fn isinstance_accepts_bare_typing_container_aliases() {
        let _guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let list_alias = crate::modules::typing::constant("List");
        let tuple_alias = crate::modules::typing::constant("Tuple");
        assert_eq!(isinstance(value::list_new(Vec::new()), list_alias), TRUE);
        assert_eq!(isinstance(value::tuple_new(Vec::new()), tuple_alias), TRUE);
        assert_eq!(isinstance(int(2), list_alias), FALSE);
        assert!(!exc::pending());
    }

    #[test]
    fn reversed_range_is_lazy() {
        exc::init();
        // `range(-2**32, 2**32)` has 2**33 members. Materialising them (the
        // old `reversed` implementation) aborted with an 8 GiB allocation;
        // the range path must stay a lazy backwards iterator.
        let range = value::range_new(-(1i64 << 32), 1i64 << 32, 1);
        let iterator = reversed(range);
        assert_eq!(value::type_name(iterator), "iterator");
        assert!(!exc::pending(), "{}", pending_message());
        let mut out = 0;
        assert_eq!(crate::iter::iter_next(iterator, &mut out), 1);
        assert_eq!(value::as_integer(out), Some((1i64 << 32) - 1));
        assert!(!exc::pending(), "{}", pending_message());

        // A list keeps its snapshot (live reverse) iterator.
        let list = value::list_new(vec![int(1), int(2)]);
        let iterator = reversed(list);
        let mut out = 0;
        assert_eq!(crate::iter::iter_next(iterator, &mut out), 1);
        assert_eq!(value::as_integer(out), Some(2));
        assert!(!exc::pending(), "{}", pending_message());
    }
}
