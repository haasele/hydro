use std::os::raw::c_uchar;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use num_traits::ToPrimitive;

use crate::core::inline_cache;
use crate::gc::roots;
use crate::modules::sys;
use crate::{builtins, container, exc, fiber, format, heap, iter, methods, modules, ops, value};

// Codegen data symbols

/// Exported Latin-1 one-character string cache read directly by generated
/// string-indexing fast paths (see `value::HYDRO_CHAR_CACHE`).
#[doc(hidden)]
pub use crate::value::HYDRO_CHAR_CACHE;

/// Exported flags (see `globals::HYDRO_ATTRIBUTE_OVERRIDES`) read directly by
/// generated `len` and `math.sqrt` fast paths before skipping the runtime
/// override check.
#[doc(hidden)]
pub use crate::core::globals::{HYDRO_ATTRIBUTE_OVERRIDES, OVERRIDE_BUILTINS, OVERRIDE_MATH};

/// Current class epoch, compared by the inlined attribute caches.
#[doc(hidden)]
pub use crate::core::value::{FUNCTION_FLAG_SELF_CONTAINED, HYDRO_CLASS_EPOCH};

#[doc(hidden)]
pub use crate::core::globals::{GlobalSlot, GLOBAL_SLOT_VIEW_OFFSET, SLOT_MISSING};
pub use crate::core::inline_cache::{SiteCache, SITE_CACHE_SIZE};

/// Non-zero while any thread has a `sys.settrace` or `sys.setprofile`
/// callback installed.
///
/// Generated code checks this inline before emitting a `line` event through
/// [`hydro_set_line`]; with neither hook installed, pure fast-path statements
/// and return paths can skip line publishing without a runtime call, while
/// profile `return` events still observe an exact `f_lineno` whenever either
/// hook is installed. The runtime still updates source lines lazily before
/// calls that can raise or observe `f_lineno`.
#[no_mangle]
pub static HYDRO_TRACE_LINE_ACTIVE: AtomicU64 = AtomicU64::new(0);

/// Call depth up to which a generated function enters and leaves its
/// activation inline: the recursion limit, or `0` while any trace or profile
/// hook is installed. One comparison thus covers both.
#[no_mangle]
pub static HYDRO_FRAME_LIMIT: AtomicU64 = AtomicU64::new(sys::DEFAULT_RECURSION_LIMIT as u64);

/// Recomputes [`HYDRO_FRAME_LIMIT`] after one of its inputs changed.
pub(crate) fn refresh_frame_limit() {
    static UPDATE: Mutex<()> = Mutex::new(());
    let _update = UPDATE.lock().unwrap_or_else(|error| error.into_inner());
    let limit = if trace_line_active() {
        0
    } else {
        sys::recursion_limit() as u64
    };
    HYDRO_FRAME_LIMIT.store(limit, Ordering::Relaxed);
}

/// Returns whether any thread has a line trace active (used by tests/diagnostics).
#[inline(always)]
pub(crate) fn trace_line_active() -> bool {
    HYDRO_TRACE_LINE_ACTIVE.load(Ordering::Relaxed) != 0
}

/// Adjusts the global line-trace-active counter by the number of hooks
/// installed (`delta > 0`) or uninstalled (`delta < 0`).
pub(crate) fn adjust_trace_line_active(delta: i64) {
    if delta > 0 {
        HYDRO_TRACE_LINE_ACTIVE.fetch_add(delta as u64, Ordering::Relaxed);
    } else if delta < 0 {
        let mut current = HYDRO_TRACE_LINE_ACTIVE.load(Ordering::Relaxed);
        loop {
            let next = current.saturating_sub((-delta) as u64);
            match HYDRO_TRACE_LINE_ACTIVE.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
    }
    refresh_frame_limit();
}

// Constants (tagged representation, see ARCHITECTURE §3.1)

#[no_mangle]
pub extern "C" fn hydro_none() -> i64 {
    value::NONE
}

#[no_mangle]
pub extern "C" fn hydro_true() -> i64 {
    value::TRUE
}

#[no_mangle]
pub extern "C" fn hydro_false() -> i64 {
    value::FALSE
}

// Constructors

#[no_mangle]
pub extern "C" fn hydro_bool(b: i64) -> i64 {
    let truth = if value::as_instance(b).is_some() {
        methods::truth_test(b)
    } else {
        value::truthy(b)
    };
    if exc::pending() {
        return value::NONE;
    }
    value::bool_value(truth)
}

#[no_mangle]
pub extern "C" fn hydro_int(v: i64) -> i64 {
    // Identity for tagged immediates; tolerates raw literals from codegen.
    value::normalize_int(v)
}

/// Arbitrary-precision `int` literal: parses a decimal string (optional
/// leading `-`, no underscores or whitespace in IR buffers) and returns a
/// tagged immediate when the value fits, otherwise a heap `BigInt`.
///
/// Invalid text raises `ValueError` (the caller polls `hydro_exc_pending`).
#[no_mangle]
pub extern "C" fn hydro_bigint_from_str(ptr: *const c_uchar, len: usize) -> i64 {
    value::bigint_from_ptr(ptr, len)
}

#[no_mangle]
pub extern "C" fn hydro_str_new(ptr: *const c_uchar, len: usize) -> i64 {
    value::str_from_ptr(ptr, len)
}

/// Starts a mutable string accumulator with at least `capacity` bytes of
/// initial room and an empty value. Used by fused f-string lowering so one
/// allocation holds the whole interpolation result.
#[no_mangle]
pub extern "C" fn hydro_str_builder_new_capacity(capacity: i64) -> i64 {
    value::str_builder_new_capacity(capacity)
}

/// Appends `len` bytes from `ptr` to a string builder without materialising an
/// intermediate `str` (static literal parts of an f-string). Returns the
/// builder, or `None` with a pending exception when the builder is invalid.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: caller passes a readable byte slot.
pub extern "C" fn hydro_str_builder_append_text(
    builder: i64,
    ptr: *const c_uchar,
    len: usize,
) -> i64 {
    value::str_builder_append_text(builder, ptr, len)
}

/// Starts a mutable string accumulator for a proved `s = ""` / `s += ...`
/// loop and returns it. `init` is a `str`; the value never reaches user code,
/// [`hydro_str_builder_finish`] turns it back into a normal `str`.
#[no_mangle]
pub extern "C" fn hydro_str_builder_new(init: i64) -> i64 {
    value::str_builder_new(init)
}

/// `accumulator = accumulator + value` for a builder: appends strings without
/// copying the accumulated prefix and keeps the exact `+` semantics (and the
/// raised `TypeError`) for every other value. Returns the builder.
#[no_mangle]
pub extern "C" fn hydro_str_builder_append(builder: i64, value: i64) -> i64 {
    value::str_builder_append(builder, value)
}

/// Ends a builder and returns the accumulated text as a normal `str`.
#[no_mangle]
pub extern "C" fn hydro_str_builder_finish(builder: i64) -> i64 {
    value::str_builder_finish(builder)
}

/// `bytes` literal: copies `len` bytes from `ptr` into a bytes object.
#[no_mangle]
pub extern "C" fn hydro_bytes_new(ptr: *const c_uchar, len: usize) -> i64 {
    value::bytes_from_ptr(ptr, len)
}

/// `bytearray` literal: copies `len` bytes from `ptr` into a mutable
/// bytearray. A NULL buffer or zero length yields an empty bytearray.
#[no_mangle]
pub extern "C" fn hydro_bytearray_new(ptr: *const c_uchar, len: usize) -> i64 {
    value::bytearray_from_bytes(ptr, len)
}

/// `memoryview(value)`: creates a memoryview over a bytes or bytearray value.
/// Any other operand raises `TypeError` and returns `None`.
#[no_mangle]
pub extern "C" fn hydro_memoryview_new(value: i64) -> i64 {
    crate::value::memoryview_abi(value)
}

/// `bytes(...)`: the constructor (0 to 3 arguments).
#[no_mangle]
pub extern "C" fn hydro_bytes_build(argc: usize, argv: *const i64) -> i64 {
    builtins::bytes_build(argc, argv)
}

#[no_mangle]
pub extern "C" fn hydro_float_new(f: f64) -> i64 {
    value::float_new(f)
}

/// Float literal: the interned `float` object for `f`, shared by every
/// evaluation of the literal and kept alive for the whole run.
#[no_mangle]
pub extern "C" fn hydro_const_float(f: f64) -> i64 {
    value::const_float(f)
}

/// String literal: the interned `str` object for the UTF-8 text, shared by
/// every evaluation of the literal and kept alive for the whole run.
#[no_mangle]
pub extern "C" fn hydro_const_str(ptr: *const c_uchar, len: usize) -> i64 {
    value::const_str_from_ptr(ptr, len)
}

/// Bytes literal: the interned `bytes` object for the buffer, shared by every
/// evaluation of the literal and kept alive for the whole run.
#[no_mangle]
pub extern "C" fn hydro_const_bytes(ptr: *const c_uchar, len: usize) -> i64 {
    value::const_bytes_from_ptr(ptr, len)
}

/// Complex literal constructor: one native `complex` instance carrying `real`
/// and `imag` (both binary64, signs preserved).
#[no_mangle]
pub extern "C" fn hydro_complex_new(real: f64, imag: f64) -> i64 {
    builtins::build_complex(real, imag)
}

/// One PEP 750 template interpolation (`string.templatelib.Interpolation`).
///
/// `expression` is the source text of the field's expression (a pointer/length
/// pair), `conversion` is `0` none / `1` `!s` / `2` `!r` / `3` `!a`,
/// `format_spec` is a tagged `str` or `None`, and `self_documenting` marks the
/// `=` debug specifier. Invalid input raises and returns `None`; this function
/// never panics.
#[no_mangle]
pub extern "C" fn hydro_interpolation_new(
    value: i64,
    expression: *const c_uchar,
    expression_len: usize,
    conversion: u8,
    format_spec: i64,
    self_documenting: u8,
) -> i64 {
    crate::core::template::interpolation_new(
        value,
        expression,
        expression_len,
        conversion,
        format_spec,
        self_documenting,
    )
}

/// A PEP 750 template string (`string.templatelib.Template`).
///
/// `strings` points to `strings_len` tagged `str` values and `interpolations`
/// to `interpolations_len` tagged `Interpolation` values. The
/// `strings_len == interpolations_len + 1` invariant is enforced; invalid
/// input raises and returns `None`; this function never panics.
#[no_mangle]
pub extern "C" fn hydro_template_new(
    strings_len: usize,
    strings: *const i64,
    interpolations_len: usize,
    interpolations: *const i64,
) -> i64 {
    crate::core::template::template_new(strings_len, strings, interpolations_len, interpolations)
}

/// `list` literal: copies `argc` tagged items from `argv`.
#[no_mangle]
pub extern "C" fn hydro_list_new(argc: usize, argv: *const i64) -> i64 {
    container::list_new(argc, argv)
}

/// `tuple` literal: copies `argc` tagged items from `argv`.
#[no_mangle]
pub extern "C" fn hydro_tuple_new(argc: usize, argv: *const i64) -> i64 {
    container::tuple_new(argc, argv)
}

/// Validates `a, b, ... = value` for lists, tuples, strings and bytes of
/// exactly `expected` elements. Returns `None` on success; raises `ValueError`
/// (length mismatch) or `TypeError` (non-sequence) otherwise.
#[no_mangle]
pub extern "C" fn hydro_unpack(value: i64, expected: usize) -> i64 {
    container::unpack(value, expected)
}

/// Unpacking-assignment source check: validates any iterable against
/// `expected` and returns the sequence to read elements from.
///
/// Lists, tuples, strings and bytes are returned unchanged; every other
/// iterable (including an existing iterator or generator) is materialised into
/// a fresh list. Errors match [`hydro_unpack`]: `ValueError` for a length
/// mismatch, `TypeError` for a non-iterable, with `None` returned on error.
#[no_mangle]
pub extern "C" fn hydro_unpack_seq(value: i64, expected: usize) -> i64 {
    container::unpack_seq(value, expected)
}

/// Starred unpacking assignment (`a, *rest, b = value`): `before` and `after`
/// count the plain targets around the starred one. Returns a fresh list whose
/// slot `before` is the middle list, or `None` with a pending exception.
#[no_mangle]
pub extern "C" fn hydro_unpack_star(value: i64, before: usize, after: usize) -> i64 {
    container::unpack_star(value, before, after)
}

/// `dict` literal from parallel key/value buffers. Unhashable keys raise
/// `TypeError` and return `None`.
#[no_mangle]
pub extern "C" fn hydro_dict_new(argc: usize, keys: *const i64, values: *const i64) -> i64 {
    container::dict_new(argc, keys, values)
}

/// `set` literal: dedupes `argc` tagged items while preserving first
/// occurrence. Unhashable items raise `TypeError` and return `None`.
#[no_mangle]
pub extern "C" fn hydro_set_new(argc: usize, argv: *const i64) -> i64 {
    container::set_new(argc, argv)
}

/// `set(iterable)` for any iterable (lists, tuples, sets, dicts, strings,
/// ranges, iterators, generators); a non-iterable raises `TypeError` and
/// returns `None`.
#[no_mangle]
pub extern "C" fn hydro_set_from(iterable: i64) -> i64 {
    container::set_from(iterable)
}

/// `frozenset` literal from `argc` tagged items: deduplicates, then freezes
/// into the native immutable `frozenset` class. Unhashable items raise
/// `TypeError` and return `None`.
#[no_mangle]
pub extern "C" fn hydro_frozenset_new(argc: usize, argv: *const i64) -> i64 {
    container::frozenset_new(argc, argv)
}

/// `frozenset(iterable)` for any iterable; a non-iterable raises `TypeError`
/// and returns `None`. An exact `frozenset` argument is returned unchanged.
#[no_mangle]
pub extern "C" fn hydro_frozenset_from(iterable: i64) -> i64 {
    container::frozenset_from(iterable)
}

/// `range(start, stop, step)`; tagged integer arguments, `step != 0`.
#[no_mangle]
pub extern "C" fn hydro_range_new(start: i64, stop: i64, step: i64) -> i64 {
    builtins::range_new(start, stop, step)
}

/// `list(iterable)`.
#[no_mangle]
pub extern "C" fn hydro_list_from(iterable: i64) -> i64 {
    builtins::list_from(iterable)
}

/// `tuple(iterable)`.
#[no_mangle]
pub extern "C" fn hydro_tuple_from(iterable: i64) -> i64 {
    builtins::tuple_from(iterable)
}

/// `dict(iterable)`.
#[no_mangle]
pub extern "C" fn hydro_dict_from(iterable: i64) -> i64 {
    builtins::dict_from(iterable)
}

/// `sum(iterable, start)`.
#[no_mangle]
pub extern "C" fn hydro_sum(iterable: i64, start: i64) -> i64 {
    builtins::sum(iterable, start)
}

/// `enumerate(iterable, start)`: list of `(index, value)` tuples.
#[no_mangle]
pub extern "C" fn hydro_enumerate(iterable: i64, start: i64) -> i64 {
    builtins::enumerate(iterable, start)
}

/// `zip(argc, argv)`: list of tuples up to the shortest source.
#[no_mangle]
pub extern "C" fn hydro_zip(argc: usize, argv: *const i64) -> i64 {
    builtins::zip(argc, argv)
}

// First-class functions

/// Copies the function name passed by generated code. A missing or empty
/// buffer yields the fallback `"<function>"`.
fn function_name(ptr: *const c_uchar, len: usize) -> String {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return "<function>".to_string();
    }
    // SAFETY: ABI contract: `ptr..ptr+len` is readable; length checked above.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = String::from_utf8_lossy(bytes).into_owned();
    if text.is_empty() {
        "<function>".to_string()
    } else {
        text
    }
}

/// Decodes a required UTF-8 name, returning `None` for a NULL/empty buffer or
/// an invalid length. Empty names are not valid class or attribute names.
fn required_name_ref(ptr: *const c_uchar, len: usize) -> Option<std::borrow::Cow<'static, str>> {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return None;
    }
    // SAFETY: ABI contract: `ptr..ptr+len` is readable; length checked above.
    // Generated code passes names as static data, so a valid-UTF-8 name is
    // borrowed instead of copied on every global access.
    let bytes: &'static [u8] = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = String::from_utf8_lossy(bytes);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn required_name(ptr: *const c_uchar, len: usize) -> Option<String> {
    required_name_ref(ptr, len).map(std::borrow::Cow::into_owned)
}

/// Creates a class object: `class Name(Base):` with already-lowered methods
/// and frozen class attributes.
///
/// `names_ptr`/`funcs_ptr`/`kinds_ptr` point at `method_count` entries: method
/// names (tagged strings), function values and raw [`hydro_ir::MethodKind`] tags
/// (`0` normal, `1` property, `2` classmethod, `3` staticmethod).
/// `attr_names_ptr`/`attr_values_ptr` point at `attr_count` class attribute
/// name/value pairs; names are tagged strings and values any tagged value.
/// `base` is `NONE`, a class object, or a PEP 560 special form whose
/// `__mro_entries__` expands it into classes.
///
/// Duplicate method or attribute names keep their first position and the last
/// value, mirroring successive assignments in a class body. Malformed buffers,
/// names, method kinds and non-function methods raise `TypeError` and return
/// `None`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref, clippy::too_many_arguments)]
pub extern "C" fn hydro_class_new(
    name_ptr: *const c_uchar,
    name_len: usize,
    base: i64,
    method_count: usize,
    names_ptr: *const i64,
    funcs_ptr: *const i64,
    kinds_ptr: *const i64,
    attr_count: usize,
    attr_names_ptr: *const i64,
    attr_values_ptr: *const i64,
) -> i64 {
    let Some(name) = required_name(name_ptr, name_len) else {
        return exc::raise_with_message(exc::TYPE_ERROR, "class name must be a non-empty string");
    };
    let base = if let Some(function) = value::as_function(base) {
        match &function.body {
            value::FunctionBody::Native {
                module: "threading",
                name: "Thread",
            } => crate::modules::threading_thread_base(),
            _ => base,
        }
    } else {
        base
    };
    // Non-class bases are not rejected here: PEP 560 special forms
    // (`TypedDict`, `Protocol`, `typing_extensions` fixtures) reach the
    // runtime as ordinary values whose `__mro_entries__` expands them into
    // real classes. `class_new_full` forwards the value and the runtime
    // reports the precise `TypeError` when the hook is absent.
    let mut methods: Vec<(String, i64, hydro_ir::MethodKind)> = Vec::new();
    if method_count > 0 {
        if names_ptr.is_null()
            || funcs_ptr.is_null()
            || kinds_ptr.is_null()
            || method_count
                > isize::MAX as usize / std::mem::size_of::<(String, i64, hydro_ir::MethodKind)>()
        {
            return exc::raise_with_message(
                exc::TYPE_ERROR,
                &format!(
                    "class definition received {method_count} method(s) without a method buffer"
                ),
            );
        }
        methods.reserve(method_count);
        // SAFETY: ABI contract: three buffers hold `method_count` readable entries; checked above.
        let names = unsafe { std::slice::from_raw_parts(names_ptr, method_count) };
        let funcs = unsafe { std::slice::from_raw_parts(funcs_ptr, method_count) };
        let kinds = unsafe { std::slice::from_raw_parts(kinds_ptr, method_count) };
        for ((name_value, function), kind_tag) in names.iter().zip(funcs).zip(kinds) {
            let Some(method_name) = value::as_str(*name_value) else {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    "class method name must be a string",
                );
            };
            if method_name.is_empty() {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    "class method name must not be empty",
                );
            }
            if value::as_function(*function).is_none() {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    &format!("class method '{method_name}' is not a function"),
                );
            }
            let Some(kind) = hydro_ir::MethodKind::from_abi_tag(*kind_tag) else {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    &format!("class method '{method_name}' has an unknown method kind"),
                );
            };
            let position = methods
                .iter()
                .position(|(existing, _, _)| existing.as_str() == method_name);
            match position {
                Some(index) => {
                    methods[index].1 = *function;
                    methods[index].2 = kind;
                }
                None => methods.push((method_name.to_string(), *function, kind)),
            }
        }
    }
    let mut attrs: Vec<(String, i64)> = Vec::new();
    if attr_count > 0 {
        if attr_names_ptr.is_null()
            || attr_values_ptr.is_null()
            || attr_count > isize::MAX as usize / std::mem::size_of::<(String, i64)>()
        {
            return exc::raise_with_message(
                exc::TYPE_ERROR,
                &format!(
                    "class definition received {attr_count} attribute(s) without an attribute buffer"
                ),
            );
        }
        attrs.reserve(attr_count);
        // SAFETY: ABI contract: both buffers hold `attr_count` readable values; checked above.
        let attr_names = unsafe { std::slice::from_raw_parts(attr_names_ptr, attr_count) };
        let attr_values = unsafe { std::slice::from_raw_parts(attr_values_ptr, attr_count) };
        for (name_value, attr_value) in attr_names.iter().zip(attr_values) {
            let Some(attr_name) = value::as_str(*name_value) else {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    "class attribute name must be a string",
                );
            };
            if attr_name.is_empty() {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    "class attribute name must not be empty",
                );
            }
            let position = attrs
                .iter()
                .position(|(existing, _)| existing.as_str() == attr_name);
            match position {
                Some(index) => attrs[index].1 = *attr_value,
                None => attrs.push((attr_name.to_string(), *attr_value)),
            }
        }
    }
    value::class_new_full(name, base, methods, attrs)
}

/// `class Name(Base1, Base2, metaclass=Meta): ...` with multiple bases.
///
/// `bases_ptr` holds `base_count` tagged bases: class objects, `None`, or
/// PEP 560 special forms whose `__mro_entries__` expands them,
/// `metaclass` is the tagged metaclass or `None`, and the method/attribute
/// buffers follow [`hydro_class_new`]'s layout. Forwards to the runtime's
/// multi-base constructor, which validates every operand, resolves the MRO and
/// raises `TypeError` on malformed input; it never panics.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref, clippy::too_many_arguments)]
pub extern "C" fn hydro_class_new_multi(
    name_ptr: *const c_uchar,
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
    crate::value::class_new_multi_abi(
        name_ptr,
        name_len,
        bases_ptr,
        base_count,
        metaclass,
        names_ptr,
        funcs_ptr,
        kinds_ptr,
        method_count,
        attr_names_ptr,
        attr_values_ptr,
        attr_count,
    )
}

/// Routes a dynamic `**mapping` operand into a class-constructor slot array.
///
/// `slots` holds one tagged value per `__init__` parameter after `self`, in
/// parameter order. `names` is an array of `name_count` `[ptr, len]` word
/// pairs (variadic slots use an empty name). A key that matches a bindable
/// name overwrites that slot and is removed from the `**kwargs` dict at
/// `kwarg_index`; an unmatched key is inserted into that dict, or raises
/// `TypeError` when the signature has no `**kwargs`. Returns `None`.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn hydro_bind_class_kwargs(
    mapping: i64,
    names_ptr: *const i64,
    name_count: usize,
    slots: *mut i64,
    kwarg_index: i64,
    class_ptr: *const c_uchar,
    class_len: usize,
) -> i64 {
    let Some(class) = required_name(class_ptr, class_len) else {
        return exc::raise_with_message(exc::TYPE_ERROR, "class name must be a non-empty string");
    };
    // The `names` buffer holds `2 * name_count` words; reject a count whose
    // word range would make the pointer arithmetic overflow before reading.
    if name_count > isize::MAX as usize / (2 * std::mem::size_of::<i64>()) {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "class constructor parameter buffer is too large",
        );
    }
    // `slots` is required whenever a bindable name exists or a `**kwargs`
    // slot is addressed; a NULL array would otherwise be dereferenced below.
    if (name_count > 0 || kwarg_index >= 0) && slots.is_null() {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "class constructor received parameters without a binding buffer",
        );
    }
    if name_count > 0 && names_ptr.is_null() {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "class constructor received parameters without a binding buffer",
        );
    }
    // A negative index means the signature has no `**kwargs` slot; a
    // non-negative one is an element offset, so it must fit pointer
    // arithmetic for the `i64` slot array.
    if kwarg_index >= 0 && kwarg_index as usize > isize::MAX as usize / std::mem::size_of::<i64>() {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "class constructor keyword slot index is out of range",
        );
    }
    let Some(mapping) = value::mapping_pairs(mapping) else {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            &format!(
                "argument after ** must be a mapping, not '{}'",
                value::type_name(mapping)
            ),
        );
    };
    // Snapshot before mutating: `slots`/the kwargs dict may be updated while
    // iterating, and the mapping itself is merely a live argument.
    let entries = mapping.to_vec();
    let kwargs = if kwarg_index >= 0 {
        Some(slots.wrapping_add(kwarg_index as usize))
    } else {
        None
    };
    // Empty parameter names mark the leading positional-only run (PEP 570),
    // matching the C-API argument parser's convention. The names themselves
    // are not transmitted, so an unmatched keyword on such a signature is
    // reported as the positional-only conflict CPython raises.
    let mut posonly_count = 0usize;
    for index in 0..name_count {
        // SAFETY: `2 * name_count` readable words; NULL checked above.
        let len = unsafe { *names_ptr.add(index * 2 + 1) } as usize;
        if len != 0 {
            break;
        }
        posonly_count += 1;
    }
    // Whether `name` matches a non-empty (bindable) parameter name.
    let matches_parameter = |name: &str| {
        for index in 0..name_count {
            // SAFETY: ABI contract: `2 * name_count` readable words; empty names skipped.
            let ptr = unsafe { *names_ptr.add(index * 2) } as *const c_uchar;
            let len = unsafe { *names_ptr.add(index * 2 + 1) } as usize;
            if len == 0 || ptr.is_null() || len > isize::MAX as usize {
                continue;
            }
            let candidate = unsafe { std::slice::from_raw_parts(ptr, len) };
            if candidate == name.as_bytes() {
                return true;
            }
        }
        false
    };
    for (key, value) in &entries {
        let Some(name) = value::as_str(*key) else {
            return exc::raise_with_message(
                exc::TYPE_ERROR,
                &format!(
                    "class constructor keywords must be strings, not '{}'",
                    value::type_name(*key)
                ),
            );
        };
        let mut matched = None;
        for index in 0..name_count {
            // SAFETY: ABI contract: `2 * name_count` readable words; NULL and empty names skipped.
            let ptr = unsafe { *names_ptr.add(index * 2) } as *const c_uchar;
            let len = unsafe { *names_ptr.add(index * 2 + 1) } as usize;
            if len == 0 {
                continue;
            }
            if ptr.is_null() || len > isize::MAX as usize {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    "class constructor parameter name is invalid",
                );
            }
            let candidate = unsafe { std::slice::from_raw_parts(ptr, len) };
            if candidate == name.as_bytes() {
                matched = Some(index);
                break;
            }
        }
        if let Some(index) = matched {
            // SAFETY: `name_count` slots were checked above.
            unsafe { *slots.add(index) = *value };
            if let Some(kwargs_ptr) = kwargs {
                let kwargs_dict = unsafe { *kwargs_ptr };
                if value::as_dict_data(kwargs_dict)
                    .and_then(|data| data.find(*key))
                    .is_some()
                {
                    let _ = crate::core::container::delete_subscript(kwargs_dict, *key);
                }
            }
        } else if let Some(kwargs_ptr) = kwargs {
            let kwargs_dict = unsafe { *kwargs_ptr };
            crate::core::container::dict_set(kwargs_dict, *key, *value);
        } else if posonly_count > 0 {
            // Report every mapping key that binds no parameter as the
            // positional-only conflict CPython raises for `name=`.
            let mut conflicts: Vec<String> = Vec::new();
            for (other, _) in &entries {
                if let Some(other) = value::as_str(*other) {
                    if !matches_parameter(other) {
                        conflicts.push(format!("'{other}'"));
                    }
                }
            }
            return exc::raise_with_message(
                exc::TYPE_ERROR,
                &format!(
                    "{class}() got some positional-only arguments passed as keyword arguments: {}",
                    conflicts.join(", ")
                ),
            );
        } else {
            return exc::raise_with_message(
                exc::TYPE_ERROR,
                &format!("{class}() got an unexpected keyword argument '{name}'"),
            );
        }
    }
    value::NONE
}

/// Allocates an instance of `class` without running `__init__`.
///
/// Used by generated class-constructor calls, which bind the initializer
/// arguments themselves and then invoke the concrete `__init__` entry. A
/// non-class value raises `TypeError` and returns `None`.
#[no_mangle]
pub extern "C" fn hydro_instance_new(class: i64) -> i64 {
    if value::as_class(class).is_none() {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            &format!("class expected, got '{}'", value::type_name(class)),
        );
    }
    value::instance_new(class)
}

/// Allocates the pre-`__init__` instance of a generated class-constructor
/// call, installing the payload a native container/scalar base supplies.
///
/// `argv` holds the bound `__init__` parameter slots after `self`;
/// `fixed_count` positional slots are passed to the builtin allocator followed
/// by the expanded `*args` tuple at `vararg_index` (`-1` when the initializer
/// has no varargs).
#[no_mangle]
pub extern "C" fn hydro_instance_alloc(
    class: i64,
    argc: usize,
    argv: *const i64,
    fixed_count: usize,
    vararg_index: i64,
) -> i64 {
    crate::core::builtins::instance_alloc_from_slots(class, argc, argv, fixed_count, vararg_index)
}

/// Returns the built-in exception class object for `tag` as a first-class
/// value (`x = ValueError`, `class E(Exception):`).
///
/// The class is an empty native class named after the tag (`Class.__name__`
/// and `repr` report it), cached per thread so repeated expressions share one
/// object. The cache is cleared by [`hydro_runtime_init`] (through `exc::init`)
/// before the heap is freed, so a later run never observes a dangling class
/// pointer. An unknown tag raises `RuntimeError` and returns `None`.
#[no_mangle]
pub extern "C" fn hydro_exception_class(tag: u32) -> i64 {
    exc::exception_class(tag)
}

/// Creates a function value from the generated wrapper entry point.
/// A `NULL` wrapper is an internal error (`RuntimeError`). `flags` bit 0
/// marks an `async def` wrapper (calls create a coroutine) and bit 1 a
/// generator wrapper (calls create a generator).
#[no_mangle]
pub extern "C" fn hydro_function_new(
    wrapper: *const c_uchar,
    arity: usize,
    name_ptr: *const c_uchar,
    name_len: usize,
    flags: u32,
) -> i64 {
    if wrapper.is_null() {
        return exc::raise_with_message(exc::RUNTIME_ERROR, "function wrapper is NULL");
    }
    let name = function_name(name_ptr, name_len);
    value::function_new_with_flags(wrapper as usize, arity, name, flags)
}

/// Stamps the defining module of a generated function value.
///
/// `module_ptr..module_ptr+module_len` holds the UTF-8 module key the frontend
/// uses for the definition site's globals (`__main__` for the entry unit,
/// the dotted module name otherwise). Codegen calls this once, right after
/// creating a function or closure value, so `func.__globals__` and
/// `func.__module__` resolve the defining module even when the function is
/// never bound in that module's namespace (a nested function, a decorated
/// callable). An empty or invalid buffer, or a non-function `function`,
/// reports `None` without raising; a valid call returns `function`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_function_set_module(
    function: i64,
    module_ptr: *const c_uchar,
    module_len: usize,
) -> i64 {
    if value::as_function(function).is_none() {
        return value::NONE;
    }
    let Some(module) = required_name(module_ptr, module_len) else {
        return value::NONE;
    };
    // The string becomes a GC edge of the function object, so it survives the
    // collection that may run before the value is stored anywhere else.
    value::function_set_module(function, value::str_alloc(module));
    function
}

/// Looks up the cached first-class value of a capture-free function.
///
/// A `def` creates one function object in CPython; every later reference to
/// the name loads that same object, so `f is f` holds and attribute writes
/// persist. Codegen asks this cache before creating a value. `wrapper` is the
/// generated entry point (`i64` function address); a cached value produced by
/// a different wrapper (a recompiled program) is not reused, unless the
/// program gave the function another body through `__code__`. Returns `None`
/// when the key has no usable entry.
#[no_mangle]
pub extern "C" fn hydro_function_cache_get(
    key_ptr: *const c_uchar,
    key_len: usize,
    wrapper: i64,
) -> i64 {
    let Some(key) = required_name(key_ptr, key_len) else {
        return value::NONE;
    };
    let Some(cached) = crate::core::globals::registry_get(&key) else {
        return value::NONE;
    };
    let Some(function) = value::as_function(cached) else {
        return value::NONE;
    };
    match &function.body {
        value::FunctionBody::Wrapper { entry, .. } if *entry == wrapper as usize => cached,
        _ if function.flags & value::FUNCTION_FLAG_CODE_ASSIGNED != 0 => cached,
        _ => value::NONE,
    }
}

/// Publishes a capture-free function value under the same key used by
/// [`hydro_function_cache_get`]. The globals store roots stored values, so the
/// cached function survives collections. Returns `function`.
#[no_mangle]
pub extern "C" fn hydro_function_cache_put(
    key_ptr: *const c_uchar,
    key_len: usize,
    function: i64,
) -> i64 {
    if let Some(key) = required_name(key_ptr, key_len) {
        if value::as_function(function).is_some() {
            crate::core::globals::registry_set(&key, function);
        }
    }
    function
}

/// Creates a closure value from a generated wrapper entry point, the
/// user-visible arity and `capture_count` captured tagged values. A `NULL`
/// wrapper or a missing/oversized capture buffer is an internal error
/// (`RuntimeError`). `flags` has the same meaning as in [`hydro_function_new`].
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_closure_new(
    wrapper: *const c_uchar,
    arity: usize,
    name_ptr: *const c_uchar,
    name_len: usize,
    capture_count: usize,
    captures_ptr: *const i64,
    flags: u32,
) -> i64 {
    if wrapper.is_null() {
        return exc::raise_with_message(exc::RUNTIME_ERROR, "function wrapper is NULL");
    }
    if capture_count > 0
        && (captures_ptr.is_null()
            || capture_count > isize::MAX as usize / std::mem::size_of::<i64>())
    {
        return exc::raise_with_message(exc::RUNTIME_ERROR, "closure capture buffer is invalid");
    }
    let captures = if capture_count == 0 {
        Vec::new()
    } else {
        // SAFETY: ABI contract: `captures_ptr..+capture_count` holds readable values; checked.
        unsafe { std::slice::from_raw_parts(captures_ptr, capture_count) }.to_vec()
    };
    let name = function_name(name_ptr, name_len);
    value::closure_new_with_flags(wrapper as usize, arity, name, captures, flags)
}

/// Allocates a closure cell holding `value`.
#[no_mangle]
pub extern "C" fn hydro_cell_new(value: i64) -> i64 {
    value::cell_new(value)
}

/// Reads the current value of a closure cell.
#[no_mangle]
pub extern "C" fn hydro_cell_get(cell: i64) -> i64 {
    value::cell_get(cell)
}

/// Stores `value` into a closure cell (shared by `nonlocal` writers).
#[no_mangle]
pub extern "C" fn hydro_cell_set(cell: i64, value: i64) {
    value::cell_set(cell, value)
}

/// Stores full parameter metadata and the uniform full-argv trampoline on a
/// generated function value.
///
/// `names` is `[ptr, len]` word pairs, `kinds` uses 0=positional, 1=*args,
/// 2=keyword-only, 3=**kwargs, and `defaults`/`default_flags` describe the
/// literal default per slot. The values become GC edges of the function object.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn hydro_function_meta(
    function: i64,
    full_entry: i64,
    count: usize,
    names: *const i64,
    kinds: *const i64,
    defaults: *const i64,
    default_flags: *const i64,
) -> i64 {
    if value::as_function(function).is_none() {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            &format!("function expected, got '{}'", value::type_name(function)),
        );
    }
    if count > 0
        && (names.is_null() || kinds.is_null() || defaults.is_null() || default_flags.is_null())
    {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "function metadata received parameters without a metadata buffer",
        );
    }
    // `names` holds `2 * count` words and the other arrays one word per
    // parameter; reject a count whose word range would overflow pointer
    // arithmetic before reading.
    if count > isize::MAX as usize / (2 * std::mem::size_of::<i64>()) {
        return exc::raise_with_message(exc::TYPE_ERROR, "function metadata is too large");
    }
    let mut signature = Vec::with_capacity(count);
    for index in 0..count {
        let ptr = unsafe { *names.add(index * 2) } as *const c_uchar;
        let len = unsafe { *names.add(index * 2 + 1) } as usize;
        let name = if len == 0 {
            String::new()
        } else {
            match required_name(ptr, len) {
                Some(name) => name,
                None => {
                    return exc::raise_with_message(
                        exc::TYPE_ERROR,
                        "function parameter name must be a string",
                    )
                }
            }
        };
        let kind = match unsafe { *kinds.add(index) } {
            0 => hydro_ir::ParamKind::Positional,
            1 => hydro_ir::ParamKind::VarArg,
            2 => hydro_ir::ParamKind::KwOnly,
            3 => hydro_ir::ParamKind::KwArg,
            4 => hydro_ir::ParamKind::PosOnly,
            _ => {
                return exc::raise_with_message(
                    exc::TYPE_ERROR,
                    "function parameter kind is invalid",
                )
            }
        };
        let default = if unsafe { *default_flags.add(index) } != 0 {
            Some(unsafe { *defaults.add(index) })
        } else {
            None
        };
        signature.push(value::ParamMeta {
            name,
            kind,
            default,
        });
    }
    value::function_set_full_entry(function, full_entry as usize);
    value::function_set_signature(function, signature);
    value::NONE
}

/// Attaches the user-visible positional parameter names of a generated wrapper
/// to its function value. `names` points at `2 * count` words in
/// `[name_ptr, name_len, ...]` order, mirroring the keyword buffers of
/// `hydro_method_kw`; the names are only used to bind `functools.partial`
/// keywords. Returns the function value; a malformed buffer is ignored.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_function_params(function: i64, count: usize, names: *const i64) -> i64 {
    if count == 0 || names.is_null() || count > isize::MAX as usize / 16 {
        return function;
    }
    // SAFETY: caller passes `2 * count` readable words (codegen stack array); checked.
    let words = unsafe { std::slice::from_raw_parts(names, count * 2) };
    let params = words
        .chunks(2)
        .map(|pair| {
            let ptr = pair[0] as usize as *const c_uchar;
            let len = pair[1] as usize;
            if ptr.is_null() || len == 0 || len > isize::MAX as usize {
                return String::new();
            }
            // SAFETY: caller passes a readable `name_ptr..name_ptr+len` range per pair; checked.
            String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len) }).into_owned()
        })
        .collect();
    value::function_set_params(function, params);
    function
}

/// Attaches the source docstring of a generated function value.
///
/// `doc_ptr..doc_ptr+doc_len` holds the UTF-8 text of the leading string
/// statement of the definition (empty for `def f(): ''`). Codegen calls this
/// once, right after creating the wrapper, so `func.__doc__` matches CPython.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_function_set_doc(function: i64, doc_ptr: *const c_uchar, doc_len: usize) {
    let doc = if doc_len == 0 {
        String::new()
    } else {
        match required_name(doc_ptr, doc_len) {
            Some(doc) => doc,
            None => {
                exc::raise_with_message(exc::TYPE_ERROR, "function docstring must be a string");
                return;
            }
        }
    };
    value::function_set_doc(function, &doc);
}

/// Copies `argc` tagged arguments for a new fiber. `NULL` with `argc > 0` and
/// over-long counts are reported as an internal error.
fn copy_fiber_args(argc: usize, argv: *const i64) -> Option<Vec<i64>> {
    if argc == 0 {
        return Some(Vec::new());
    }
    if argv.is_null() || argc > isize::MAX as usize / std::mem::size_of::<i64>() {
        return None;
    }
    // SAFETY: ABI contract: `argv..argv+argc` is readable; length checked above.
    Some(unsafe { std::slice::from_raw_parts(argv, argc) }.to_vec())
}

/// Creates a lazy generator object from a generated wrapper entry point. The
/// body does not run until the first `hydro_iter_next`.
#[no_mangle]
pub extern "C" fn hydro_generator_new(entry: *const c_uchar, argc: usize, argv: *const i64) -> i64 {
    fiber_new(entry, argc, argv, fiber::FiberKind::Generator)
}

/// Creates a coroutine object from a generated wrapper entry point. The body
/// does not run until the first `hydro_await`.
#[no_mangle]
pub extern "C" fn hydro_coroutine_new(entry: *const c_uchar, argc: usize, argv: *const i64) -> i64 {
    fiber_new(entry, argc, argv, fiber::FiberKind::Coroutine)
}

/// Creates a lazy async generator object from a generated wrapper entry point.
/// The body does not run until the first `__anext__`/`asend`.
#[no_mangle]
pub extern "C" fn hydro_async_generator_new(
    entry: *const c_uchar,
    argc: usize,
    argv: *const i64,
) -> i64 {
    fiber_new(entry, argc, argv, fiber::FiberKind::AsyncGenerator)
}

fn fiber_new(entry: *const c_uchar, argc: usize, argv: *const i64, kind: fiber::FiberKind) -> i64 {
    if entry.is_null() {
        return exc::raise_with_message(exc::RUNTIME_ERROR, "fiber entry point is NULL");
    }
    let Some(args) = copy_fiber_args(argc, argv) else {
        return exc::raise_with_message(exc::RUNTIME_ERROR, "fiber argument buffer is invalid");
    };
    let name = crate::spawn::name_for_entry(entry as usize).unwrap_or_default();
    let created = match kind {
        fiber::FiberKind::Generator => value::fiber_generator_new(entry as usize, name, args),
        fiber::FiberKind::Coroutine => value::fiber_coroutine_new(entry as usize, name, args),
        fiber::FiberKind::AsyncGenerator => {
            value::fiber_async_generator_new(entry as usize, name, args)
        }
    };
    match created {
        Some(fiber) => {
            let (file, line) = exc::current_source_location();
            fiber::set_unstarted_location(fiber, file, line);
            fiber
        }
        None => exc::raise_with_message(
            exc::RUNTIME_ERROR,
            "cannot allocate a generator/coroutine stack",
        ),
    }
}

/// Announces a fiber's creation-time argument buffer to the runtime.
///
/// `argv` must be the entry wrapper's own argument pointer. The runtime marks
/// the buffer for release only when it *is* the running fiber's creation
/// buffer, so a nested wrapper call (whose `argv` is a caller-owned array)
/// leaves the fiber alone. Loading the arguments happens after this call; the
/// buffer is freed by [`hydro_fiber_finish_args_release`].
#[no_mangle]
pub extern "C" fn hydro_fiber_release_args(argv: *const i64) {
    fiber::note_creation_args(argv)
}

/// Releases the running fiber's creation-time argument buffer once the target
/// prologue has copied the entry arguments into frame locals.
#[no_mangle]
pub extern "C" fn hydro_fiber_finish_args_release() {
    fiber::finish_creation_args_release()
}

/// `await value`: drives a coroutine object to completion. Values that are
/// not fibers are returned unchanged.
#[no_mangle]
pub extern "C" fn hydro_await(value: i64) -> i64 {
    fiber::await_value(value)
}

/// Ends a program after its main module: runs the exit callbacks and waits for
/// the non-daemon threads (`atexit::shutdown`).
#[no_mangle]
pub extern "C" fn hydro_runtime_shutdown() {
    crate::modules::atexit::shutdown();
}

/// `await f(args...)` for a program function: `entry` is the wrapper of a plain
/// `async def` and `argv` holds its complete, caller-rooted arguments.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_await_entry(entry: *const c_uchar, argc: usize, argv: *const i64) -> i64 {
    if argc == 0 || !argv.is_null() {
        let args = if argc == 0 {
            &[][..]
        } else {
            // SAFETY: ABI contract: `argv..argv+argc` is readable.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        if let Some(result) = fiber::await_entry(entry as usize, args) {
            return result;
        }
    }
    await_created(hydro_coroutine_new(entry, argc, argv))
}

/// `await f(args...)` through a function value.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_await_call(function: i64, argc: usize, argv: *const i64) -> i64 {
    if argc == 0 || !argv.is_null() {
        let args = if argc == 0 {
            &[][..]
        } else {
            // SAFETY: ABI contract: `argv..argv+argc` is readable.
            unsafe { std::slice::from_raw_parts(argv, argc) }
        };
        if let Some(result) = fiber::await_function(function, None, args) {
            return result;
        }
    }
    await_created(builtins::call(function, argc, argv))
}

/// Awaits the value a call returned, unless the call raised.
fn await_created(value: i64) -> i64 {
    if exc::pending() {
        return value::NONE;
    }
    fiber::await_value(value)
}

/// `yield value`: suspends the running generator and returns the value sent
/// on resume (`None` for plain iteration). Outside a running generator this
/// raises `RuntimeError`.
#[no_mangle]
pub extern "C" fn hydro_yield(value: i64) -> i64 {
    fiber::yield_value(value)
}

/// `hydro_yield` for generated code.
///
/// Returns [`fiber::YIELD_ERROR`] (not a valid tagged value) when the
/// suspension point raised. Generated code branches on it instead of making
/// a separate `hydro_exc_pending` call at every yield; the pending exception
/// remains the authoritative state.
#[no_mangle]
pub extern "C" fn hydro_yield_checked(value: i64) -> i64 {
    fiber::yield_value_checked(value)
}

/// `yield from value`: delegates iteration to `value`. Each delegated item is
/// yielded through the running generator; `send` values, `throw` exceptions
/// and `close` are forwarded to a delegated generator. Returns the delegate's
/// return value (`None` for a plain iterator).
#[no_mangle]
pub extern "C" fn hydro_yield_from(value: i64) -> i64 {
    fiber::yield_from_value(value)
}

/// Creates a function value for a builtin referenced as a first-class value.
/// The name is the Python-visible spelling (`int`, `map`, ...); unknown names
/// raise `AttributeError` and return `None`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_builtin_function(name_ptr: *const c_uchar, name_len: usize) -> i64 {
    // Every reference to `isinstance`, `len`, `getattr`, ... in generated code
    // lands here; resolving the name and the registry key allocated two
    // strings per reference. A direct-mapped per-thread cache keyed by the
    // call site's name bytes answers repeats, valid for one heap generation
    // (the canonical value is a registry entry of that generation).
    const SLOTS: usize = 256;
    struct Slot {
        generation: u64,
        name: Box<[u8]>,
        value: i64,
    }
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<Slot>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let bytes: &[u8] = if name_ptr.is_null() || name_len == 0 || name_len > isize::MAX as usize {
        &[]
    } else {
        // SAFETY: ABI contract: `name_ptr..name_ptr+name_len` is readable.
        unsafe { std::slice::from_raw_parts(name_ptr, name_len) }
    };
    let generation = crate::heap::generation();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    let index = (hash >> 24) as usize % SLOTS;
    let hit = CACHE.with(|cache| {
        let cache = cache.borrow();
        let slot = cache.get(index)?;
        (slot.generation == generation && !bytes.is_empty() && &*slot.name == bytes)
            .then_some(slot.value)
    });
    if let Some(value) = hit {
        return value;
    }
    let name = function_name(name_ptr, name_len);
    match hydro_ir::Builtin::from_name(&name) {
        Some(builtin) => {
            let result = value::builtin_function_new(builtin);
            CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                if cache.is_empty() {
                    cache.extend((0..SLOTS).map(|_| Slot {
                        generation: 0,
                        name: Box::from(&[][..]),
                        value: 0,
                    }));
                }
                cache[index] = Slot {
                    generation,
                    name: Box::from(bytes),
                    value: result,
                };
            });
            result
        }
        None => exc::raise_with_message(
            exc::ATTRIBUTE_ERROR,
            &format!("unknown builtin function '{name}'"),
        ),
    }
}

/// `fn(argc, argv)`: indirect call of a function value.
#[no_mangle]
pub extern "C" fn hydro_call(function: i64, argc: usize, argv: *const i64) -> i64 {
    builtins::call(function, argc, argv)
}

/// `fn(args..., *star)`: indirect call with one starred positional operand.
///
/// `argc`/`argv` are the positional operands that preceded the star; `star`
/// must be a list or tuple whose elements are appended to them. Any other
/// value raises `TypeError`. Argument evaluation order is the caller's
/// responsibility (callee, then `args`, then `star`).
#[no_mangle]
pub extern "C" fn hydro_call_star(function: i64, argc: usize, argv: *const i64, star: i64) -> i64 {
    // CPython 3.14 profiles `CALL_FUNCTION_EX` before unpacking the callable,
    // so the callee's own `c_*` events are not reported for a starred call.
    crate::core::trace::without_c_events(|| builtins::call_star(function, argc, argv, star))
}

/// `f(args..., name=value...)` for a function value.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn hydro_call_kw(
    function: i64,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    crate::core::builtins::call_kw(function, argc, argv, kwargc, kw_argv)
}

/// `f(prefix_args..., *star, named_kw..., **star_map)`.
///
/// `star` and `star_map` are the tagged `None` value when the operand is
/// absent. `kw_argv` holds `2 * kwargc` tagged values in `[name, value, ...]`
/// order. Forwarded to the runtime binder; invalid operands raise and return
/// `None`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_call_star_kw(
    function: i64,
    argc: usize,
    argv: *const i64,
    star: i64,
    kwargc: usize,
    kw_argv: *const i64,
    star_map: i64,
) -> i64 {
    // Same `CALL_FUNCTION_EX` rule as [`hydro_call_star`]: the starred
    // dispatch does not report the callee's own `c_*` events.
    crate::core::trace::without_c_events(|| {
        crate::core::builtins::call_star_kw(function, argc, argv, star, kwargc, kw_argv, star_map)
    })
}

/// A call whose operands the frontend could not bind: the runtime callable has
/// no keyword slot (a compiled extension member, or a coroutine/generator with
/// a dynamic signature).
///
/// The generated code evaluates the callee and every operand (in source
/// order) before calling this helper, so side effects still happen; the helper
/// itself always raises `RuntimeError`. It returns `None` with a pending
/// exception, which the codegen propagates like any other failing runtime
/// call.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn hydro_deferred_call(argc: usize, argv: *const i64) -> i64 {
    // The evaluated operands are intentionally unused: their evaluation
    // already happened, and the call cannot be represented by the static ABI.
    let _ = (argc, argv);
    exc::raise_with_message(
        exc::RUNTIME_ERROR,
        "this callable does not accept keyword arguments at runtime",
    )
}

/// Arity failure raised by a generated wrapper when a dynamic signature
/// receives more positional arguments than it can bind (no `*args` slot).
#[no_mangle]
pub extern "C" fn hydro_arity_error(expected: i64, actual: i64) -> i64 {
    exc::raise_with_message(
        exc::TYPE_ERROR,
        &format!("function takes at most {expected} positional arguments ({actual} given)"),
    )
}

/// `map(function, iterable)`: materialised list of results.
#[no_mangle]
pub extern "C" fn hydro_map(function: i64, iterable: i64) -> i64 {
    builtins::map(function, iterable)
}

/// `map(function, *iterables)`: variadic form used when the call has more
/// than one source iterable. `argc` counts `function` plus the iterables.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn hydro_map_many(argc: u64, argv: *const i64) -> i64 {
    if argc < 2 || argv.is_null() {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "map() expects a function and at least one iterable",
        );
    }
    if argc > isize::MAX as u64 / std::mem::size_of::<i64>() as u64 {
        return exc::raise_with_message(exc::RUNTIME_ERROR, "map() argument buffer is too large");
    }
    // SAFETY: the codegen contract makes `argc` tagged values readable; the
    // count bound above keeps the slice within `isize::MAX` bytes.
    let arguments = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
    builtins::map_many(arguments[0], &arguments[1..])
}

/// `filter(function_or_none, iterable)`: lazy iterator over the kept items.
#[no_mangle]
pub extern "C" fn hydro_filter(function: i64, iterable: i64) -> i64 {
    builtins::filter(function, iterable)
}

// Builtin modules

/// Runs a module-call body without letting a Rust panic unwind across the
/// `extern "C"` ABI boundary. A panic becomes a pending `RuntimeError` whose
/// message carries the panic text; an ordinary result (including `None` with
/// a pending Python exception) is returned unchanged.
fn guard_module_call(call: impl FnOnce() -> i64) -> i64 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
        Ok(result) => result,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic payload".to_string());
            exc::raise_with_message(exc::RUNTIME_ERROR, &format!("runtime panic: {detail}"))
        }
    }
}

/// `module.function(args...)` for a name from `hydro_ir::stdlib`.
///
/// Names are decoded as UTF-8, arity is validated against the central
/// spec, and unknown modules/members raise `AttributeError`. Returns the
/// result value or `None` with a pending exception. A runtime panic is
/// caught and converted into a pending `RuntimeError` instead of unwinding
/// into generated code.
#[no_mangle]
pub extern "C" fn hydro_module_call(
    module: *const c_uchar,
    module_len: usize,
    function: *const c_uchar,
    function_len: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    guard_module_call(|| {
        modules::module_call(module, module_len, function, function_len, argc, argv)
    })
}

/// Fast-path fallback for `math.floor(math.sqrt(x))` with an `int` `x`.
///
/// Codegen inlines the non-negative tagged-int case as unboxed `f64`
/// operations; this helper handles the remaining values with the generic
/// semantics (negative inputs raise the `math.sqrt` domain `ValueError`).
/// Returns the tagged `int` result or `None` with a pending exception.
#[no_mangle]
pub extern "C" fn hydro_math_floor_sqrt_int(value: i64) -> i64 {
    modules::floor_sqrt_int(value)
}

/// Keyword variant of [`hydro_module_call`]: `kw_argv` holds `2 * kwargc` tagged
/// values in `[name, value, ...]` order. Only specs that declare dynamic
/// keywords (`functools.partial`) accept them; every other spec raises
/// `TypeError` instead of dropping the names. Like [`hydro_module_call`],
/// panics are contained and reported as a pending `RuntimeError`.
#[no_mangle]
pub extern "C" fn hydro_module_call_kw(
    module: *const c_uchar,
    module_len: usize,
    function: *const c_uchar,
    function_len: usize,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    guard_module_call(|| {
        modules::module_call_kw(
            module,
            module_len,
            function,
            function_len,
            argc,
            argv,
            kwargc,
            kw_argv,
        )
    })
}

/// `module.name`: a constant value or a native function object.
///
/// Native functions carry their arity from the central spec and are
/// callable through `hydro_call`/`hydro_map`/`hydro_filter`. Unknown names raise
/// `AttributeError` and return `None`.
#[no_mangle]
pub extern "C" fn hydro_module_get(
    module: *const c_uchar,
    module_len: usize,
    name: *const c_uchar,
    name_len: usize,
) -> i64 {
    modules::module_get(module, module_len, name, name_len)
}

/// `module.name = value` for a module-level global.
///
/// Module globals live in a process-wide side store keyed by module and name,
/// so every thread observes the binding; the stored value is also installed as
/// a process-wide GC root. Invalid ABI buffers raise `TypeError`. Returns
/// `None`.
#[no_mangle]
pub extern "C" fn hydro_global_set(
    module_ptr: *const c_uchar,
    module_len: usize,
    name_ptr: *const c_uchar,
    name_len: usize,
    value: i64,
) -> i64 {
    let (Some(module), Some(name)) = (
        required_name(module_ptr, module_len),
        required_name(name_ptr, name_len),
    ) else {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "module global name must be a non-empty string",
        );
    };
    crate::core::globals::set_value(&module, &name, value)
}

/// `del module.name`: removes a module-level global. A missing binding raises
/// `NameError` and returns `None`; malformed names raise `TypeError`.
#[no_mangle]
pub extern "C" fn hydro_global_delete(
    module_ptr: *const c_uchar,
    module_len: usize,
    name_ptr: *const c_uchar,
    name_len: usize,
) -> i64 {
    let (Some(module), Some(name)) = (
        required_name(module_ptr, module_len),
        required_name(name_ptr, name_len),
    ) else {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "module global name must be a non-empty string",
        );
    };
    crate::core::globals::delete_value(&module, &name)
}

/// The read-site cache of [`hydro_global_get`]: the bound value, or `None`
/// when the slow path must resolve (and cache) the name.
fn global_get_cached(
    module_ptr: *const c_uchar,
    module_len: usize,
    name_ptr: *const c_uchar,
    name_len: usize,
) -> Option<i64> {
    // Read-site cache: a function that reads a module global (a function,
    // class or constant) resolves the slot once per site and afterwards loads
    // it directly, as CPython's `LOAD_GLOBAL` does with its dict-entry cache.
    // The text is compared on every hit, so a recycled name buffer cannot
    // return another binding.
    if !module_ptr.is_null() && !name_ptr.is_null() && module_len > 0 && name_len > 0 {
        // SAFETY: ABI contract: both buffers are readable for their length.
        let (module_bytes, name_bytes) = unsafe {
            (
                std::slice::from_raw_parts(module_ptr, module_len),
                std::slice::from_raw_parts(name_ptr, name_len),
            )
        };
        let index = ((name_ptr as usize >> 3) ^ (name_len << 5)) & (GLOBAL_SITES - 1);
        let cached = GLOBAL_SITE_CACHE.with(|cache| cache[index].get());
        if let Some(slot) = cached {
            if slot.is_for(module_bytes, name_bytes) {
                if let Some(value) = slot.get() {
                    // With no materialised `globals()` view for this module
                    // this is the hot path: one slot load plus one per-slot
                    // atomic view-flag load, with no RwLock or hash lookup
                    // even when another module has a `globals()` view.
                    if slot.module_has_view() {
                        if let (Ok(module), Ok(name)) = (
                            std::str::from_utf8(module_bytes),
                            std::str::from_utf8(name_bytes),
                        ) {
                            return crate::core::globals::view_read(module, name, Some(value));
                        }
                    }
                    return Some(value);
                }
            }
        }
        if let (Ok(module), Ok(name)) = (
            std::str::from_utf8(module_bytes),
            std::str::from_utf8(name_bytes),
        ) {
            if let Some(slot) = crate::core::globals::slot(module, name) {
                if let Some(value) = slot.get() {
                    if slot.module_has_view() {
                        if let Some(value) =
                            crate::core::globals::view_read(module, name, Some(value))
                        {
                            GLOBAL_SITE_CACHE.with(|cache| cache[index].set(Some(slot)));
                            return Some(value);
                        }
                        return None;
                    }
                    GLOBAL_SITE_CACHE.with(|cache| cache[index].set(Some(slot)));
                    return Some(value);
                }
            }
        }
    }
    None
}

/// Number of slots in the per-thread global read-site cache.
const GLOBAL_SITES: usize = 256;

thread_local! {
    static GLOBAL_SITE_CACHE: [std::cell::Cell<Option<&'static crate::core::globals::GlobalSlot>>; GLOBAL_SITES] =
        const { [const { std::cell::Cell::new(None) }; GLOBAL_SITES] };
}

/// `module.name` for a module-level global.
///
/// Reads the runtime global store and then the module's cached `globals()`
/// view, so names bound with `globals()[name] = value` resolve without an
/// intervening `globals()` call. A missing entry raises CPython's `NameError`
/// (`name '<name>' is not defined`) with a pending exception and returns
/// `None`. Invalid ABI buffers raise `TypeError` instead.
#[no_mangle]
pub extern "C" fn hydro_global_get(
    module_ptr: *const c_uchar,
    module_len: usize,
    name_ptr: *const c_uchar,
    name_len: usize,
) -> i64 {
    if let Some(value) = global_get_cached(module_ptr, module_len, name_ptr, name_len) {
        return value;
    }
    let (Some(module), Some(name)) = (
        required_name_ref(module_ptr, module_len),
        required_name_ref(name_ptr, name_len),
    ) else {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "module global name must be a non-empty string",
        );
    };
    // A linked module-level read is a direct global access, so it does not go
    // through the import machinery. When the defining module's body has not
    // run yet (the loader could only linearise a cyclic import graph
    // approximately), run it now, exactly like CPython's import of the module
    // the name came from. Outside module initialisation every linked body has
    // already run, so the check is one atomic load.
    // With a live `globals()` view for this module the view is authoritative
    // for this name (direct dict writes/deletions must win over the side
    // store); without one this stays the plain store read, even if another
    // module has a view.
    let stored = if crate::core::globals::module_has_view(&module) {
        crate::core::globals::lookup(&module, &name)
    } else {
        crate::core::globals::try_get(&module, &name)
    };
    if let Some(value) = stored {
        return value;
    }
    {
        if crate::module_init::is_initializing() {
            crate::module_init::initialize(&module);
            if exc::pending() {
                return crate::value::NONE;
            }
        }
        // A cross-module read is the lowering of `from <module> import <name>`,
        // whose CPython semantics is `getattr(<module>, '<name>')`: it must
        // consult the module attribute surface, including a runtime-installed
        // PEP 562 `__getattr__` (anyio's lazy importer). A same-module read is
        // an ordinary global load and stays a `NameError` when unbound.
        let same_module = exc::frame_module_at(0).as_deref() == Some(&*module);
        let has_getattr = if crate::core::globals::module_has_view(&module) {
            crate::core::globals::lookup(&module, "__getattr__").is_some()
        } else {
            crate::core::globals::try_get(&module, "__getattr__").is_some()
        };
        if !same_module && has_getattr {
            let value = crate::modules::module_get_by_name(&module, &name);
            if exc::pending() && exc::pending_tag() == exc::ATTRIBUTE_ERROR as i64 {
                exc::clear();
                return crate::core::builtins::cannot_import_name(&name, &module);
            }
            return value;
        }
    }
    crate::core::globals::get(&module, &name)
}

/// `module_name` used as a value (`getattr(module_name, attribute)`).
///
/// Materialises the runtime module object for an import name, reusing the
/// `sys.modules` entry so every read shares one identity. Its attributes are
/// resolved on demand by `hydro_getattr`/`getattr`. An empty or malformed name
/// raises `TypeError` and returns `None`.
#[no_mangle]
pub extern "C" fn hydro_module_value(name_ptr: *const c_uchar, name_len: usize) -> i64 {
    let Some(name) = required_name(name_ptr, name_len) else {
        return exc::raise_with_message(exc::TYPE_ERROR, "module name must be a non-empty string");
    };
    modules::module_value_by_name(&name)
}

/// `extension_module_name` used as a value (`import ext as e; getattr(e, n)`).
///
/// Materialises a module object that keeps the compiled shared-object `path`;
/// attribute reads dispatch through the extension ABI. The value is cached
/// under its import name, so repeated reads and `sys.modules` share identity.
/// Empty or malformed buffers raise `TypeError`.
#[no_mangle]
pub extern "C" fn hydro_extension_module_value(
    name_ptr: *const c_uchar,
    name_len: usize,
    path_ptr: *const c_uchar,
    path_len: usize,
) -> i64 {
    let (Some(name), Some(path)) = (
        required_name(name_ptr, name_len),
        required_name(path_ptr, path_len),
    ) else {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "extension module name and path must be non-empty strings",
        );
    };
    if crate::native::is_hna_path(&path) {
        return crate::native::extension_module_value(&name, &path);
    }
    modules::extension_module_value(&name, &path)
}

/// Name bound by an import statement that was not linked at compile time.
///
/// Python defers imports until the statement runs; Hydro resolves imports while
/// compiling, so evaluating the name resolves it from the runtime module
/// registry instead of importing anything. A module alias returns the module
/// value; `from <module> import <member>` returns the attribute. A module that
/// is not registered raises `ModuleNotFoundError` and a member the module does
/// not provide raises `ImportError` (`cannot import name '<member>' from
/// '<module>'`), so `try: ... except ImportError:` handlers run with CPython's
/// error taxonomy. An empty/missing member means the name is a module alias
/// (`import x as y`); a non-empty `path` names the shared object of a compiled
/// extension module, which the runtime materialises lazily.
#[no_mangle]
pub extern "C" fn hydro_deferred_import(
    module_ptr: *const c_uchar,
    module_len: usize,
    member_ptr: *const c_uchar,
    member_len: usize,
    path_ptr: *const c_uchar,
    path_len: usize,
) -> i64 {
    let Some(module) = required_name(module_ptr, module_len) else {
        return exc::raise_with_message(
            exc::TYPE_ERROR,
            "deferred import name must be a non-empty string",
        );
    };
    let member = required_name(member_ptr, member_len);
    let path = required_name(path_ptr, path_len);
    builtins::deferred_import(&module, member.as_deref(), path.as_deref())
}

// CPython limited-API extensions

/// `extension.function(args...)` for a loaded `abi3` extension module.
///
/// `path` is the shared-object path resolved by the frontend and `member` the
/// Python attribute name. Unknown modules/attributes raise `AttributeError`,
/// call failures propagate as pending exceptions. Returns the result value or
/// `None` with a pending exception.
#[no_mangle]
pub extern "C" fn hydro_extension_call(
    path: *const c_uchar,
    path_len: usize,
    member: *const c_uchar,
    member_len: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    modules::extension::call(path, path_len, member, member_len, argc, argv)
}

/// `extension.member`: a scalar value or a callable function object.
///
/// Callables become `KIND_EXT_FUNCTION` values and remain callable through
/// `hydro_call`. Unknown names raise `AttributeError`; returns `None` with a
/// pending exception.
#[no_mangle]
pub extern "C" fn hydro_extension_get(
    path: *const c_uchar,
    path_len: usize,
    member: *const c_uchar,
    member_len: usize,
) -> i64 {
    modules::extension::get(path, path_len, member, member_len)
}

// Comprehension builders

/// Appends a list-comprehension element. Non-lists raise `TypeError`;
/// always returns `None` otherwise.
#[no_mangle]
pub extern "C" fn hydro_list_append(list: i64, value: i64) -> i64 {
    container::list_append(list, value)
}

/// Adds a set-comprehension element unless already present. Unhashable
/// values and non-sets raise `TypeError`; returns `None`.
#[no_mangle]
pub extern "C" fn hydro_set_add(set: i64, value: i64) -> i64 {
    container::set_add(set, value)
}

/// `dict[key] = value` for a dict-comprehension result: an existing key
/// keeps its first position and takes the last value. Unhashable keys and
/// non-dicts raise `TypeError`; returns `None`.
#[no_mangle]
pub extern "C" fn hydro_dict_set(dict: i64, key: i64, value: i64) -> i64 {
    container::dict_set(dict, key, value)
}

/// `{**left, **right}`: a fresh dict with `left`'s entries followed by
/// `right`'s. Duplicate keys keep their first position and take the right
/// value. Non-dict operands raise `TypeError`; returns `None` then.
#[no_mangle]
pub extern "C" fn hydro_dict_merge(left: i64, right: i64) -> i64 {
    builtins::dict_merge(left, right)
}

/// `dict.get(key, default=...)` for an operand statically typed `dict`: the
/// native plain-dict lookup when the receiver is a plain `dict`, otherwise the
/// ordinary dynamic method call.
#[no_mangle]
pub extern "C" fn hydro_dict_get_method(
    dict: i64,
    key: i64,
    default: i64,
    has_default: i64,
) -> i64 {
    value::dict_get_method(dict, key, default, has_default)
}

// Indexing and iteration

/// `object[index]` for lists, strings, dicts and tuples.
#[no_mangle]
pub extern "C" fn hydro_subscript(obj: i64, index: i64) -> i64 {
    container::subscript(obj, index)
}

/// `object[index] = value` for lists and dicts. Returns `None`; errors are
/// reported through the pending exception.
#[no_mangle]
pub extern "C" fn hydro_subscript_set(obj: i64, index: i64, new_value: i64) -> i64 {
    container::subscript_set(obj, index, new_value)
}

/// `list[index]` for an operand statically typed `list`: a direct, bounds-checked
/// element load without the generic receiver-kind dispatch. Falls back to
/// [`hydro_subscript`] when the receiver is not a list at runtime, so behaviour
/// is identical to the dynamic path.
#[no_mangle]
pub extern "C" fn hydro_list_get(obj: i64, index: i64) -> i64 {
    container::list_get(obj, index)
}

/// `list[start:stop:step]` for an operand statically typed `list`: the slice
/// bounds are tagged values (`None` for an omitted bound) and follow
/// `slice.indices`. Falls back to [`hydro_slice`] for any other receiver, so
/// the slice-object protocol for user `__getitem__` types is unchanged.
#[no_mangle]
pub extern "C" fn hydro_list_slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    container::list_slice(obj, start, stop, step)
}

/// `tuple[start:stop:step]` for an operand statically typed `tuple`; falls back
/// to [`hydro_slice`] for other receivers.
#[no_mangle]
pub extern "C" fn hydro_tuple_slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    container::tuple_slice(obj, start, stop, step)
}

/// `tuple[index]` for an operand statically typed `tuple`; falls back to
/// [`hydro_subscript`] for other receivers.
#[no_mangle]
pub extern "C" fn hydro_tuple_get(obj: i64, index: i64) -> i64 {
    container::tuple_get(obj, index)
}

/// `list[index] = value` for an operand statically typed `list`.
///
/// Successful stores return `None` like [`hydro_subscript_set`]. A failed
/// store leaves an exception pending and returns the internal sentinel `2`
/// (codegen's `YIELD_ERROR_TAG`), which `lower_subscript_set_fast` and
/// `lower_subscript_set_view` test directly instead of polling the pending
/// flag; the documented [`hydro_subscript_set`] contract still returns `None`.
///
/// The hot path is the inlinable exact-list local-mode store from
/// [`container::local_list_set_status`]: it stores in place and returns `None`,
/// or raises the out-of-range `IndexError` and returns `2` directly. Every
/// other receiver or heap mode takes the cold fallback [`hydro_list_set_slow`],
/// which runs the full mutation path and maps a pending exception to the
/// `2` sentinel. Keeping the fallbacks out of this wrapper avoids a stack
/// frame and a pending-exception TLS read on the common matrix-inner-loop
/// store.
#[no_mangle]
pub extern "C" fn hydro_list_set(obj: i64, index: i64, new_value: i64) -> i64 {
    if let Some(status) = container::local_list_set_status(obj, index, new_value) {
        return status;
    }
    hydro_list_set_slow(obj, index, new_value)
}

/// Cold fallback for [`hydro_list_set`]: full list assignment (guarded heap,
/// barriers, subclasses, shared mode and non-list receivers), returning the
/// internal sentinel `2` when the assignment left a pending exception.
#[cold]
#[inline(never)]
fn hydro_list_set_slow(obj: i64, index: i64, new_value: i64) -> i64 {
    let result = container::list_set(obj, index, new_value);
    if exc::pending() {
        2
    } else {
        result
    }
}

/// `str[index]` for an operand statically typed `str`: O(1) character lookup
/// that returns the interned one-character string. Falls back to
/// [`hydro_subscript`] for a receiver that is not a string at runtime.
#[no_mangle]
pub extern "C" fn hydro_str_index(obj: i64, index: i64) -> i64 {
    container::str_index(obj, index)
}

/// `del object[index]` for lists and dicts. A list index out of range raises
/// `IndexError`, a missing dict key `KeyError` and any other receiver
/// `TypeError`. Returns `None`; errors are reported through the pending
/// exception.
#[no_mangle]
pub extern "C" fn hydro_delete_subscript(obj: i64, index: i64) -> i64 {
    container::delete_subscript(obj, index)
}

/// Steps `iterator` and unpacks its next item into `count` output slots at
/// `out`, all-or-nothing: returns `1` with every slot written, or `0` on
/// exhaustion or a pending exception (length/type mismatch uses the normal
/// unpack diagnostics). `zip` sources are stepped directly into the slots
/// without allocating a row tuple; every already-written value stays rooted
/// while later sources run user code.
#[no_mangle]
pub extern "C" fn hydro_iter_next_unpack(iterator: i64, out: *mut i64, count: usize) -> i64 {
    iter::iter_next_unpack(iterator, out, count)
}

/// `object[start:stop:step]` for lists, strings, tuples, bytes-likes and user
/// instances (through `__getitem__` with a real `slice` object). A tagged
/// `None` in any bound position means the argument was omitted. Errors are
/// reported through the pending exception and yield `None`.
#[no_mangle]
pub extern "C" fn hydro_slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    container::slice(obj, start, stop, step)
}

/// `object[start:stop:step] = value` for lists, `bytearray`, `memoryview` and
/// user instances (through `__setitem__` with a real `slice` object). A tagged
/// `None` in any bound position means the argument was omitted. The right-hand
/// side may be any iterable; a step of 1 splices it in, an extended slice
/// requires a matching length (`ValueError`). Strings, bytes and tuples are
/// immutable (`TypeError`).
/// Returns `None`; errors are reported through the pending exception.
#[no_mangle]
pub extern "C" fn hydro_slice_set(
    obj: i64,
    start: i64,
    stop: i64,
    step: i64,
    new_value: i64,
) -> i64 {
    container::slice_set(obj, start, stop, step, new_value)
}

/// `del object[start:stop:step]` for lists. A tagged `None` in any bound
/// position means the argument was omitted; `del xs[:]` clears the list.
/// Strings, bytes and tuples are immutable (`TypeError`), and a dict reports
/// the unhashable `slice` key. Returns `None`; errors are reported through the
/// pending exception.
#[no_mangle]
pub extern "C" fn hydro_delete_slice(obj: i64, start: i64, stop: i64, step: i64) -> i64 {
    container::delete_slice(obj, start, stop, step)
}

/// `obj.name` for a data attribute of a native value or class instance.
/// Unknown receivers and names raise `AttributeError`; the runtime never
/// aborts.
#[no_mangle]
pub extern "C" fn hydro_getattr(obj: i64, name: *const c_uchar, name_len: usize) -> i64 {
    methods::getattr(obj, name, name_len)
}

/// [`hydro_global_get`] that remembers the binding's storage slot in `cell`,
/// so generated code reads later values with one load.
///
/// While the module has a `globals()` view generated code keeps calling here
/// and the slot answers as long as store and view agree. A deleted binding
/// leaves a `SLOT_MISSING` value behind, which sends generated
/// code back here to find the new slot.
///
/// # Safety
/// `cell` is null or the module's zero-initialised, 8-byte aligned word for
/// this name, which lives as long as the generated code.
#[no_mangle]
pub unsafe extern "C" fn hydro_global_get_cell(
    module_ptr: *const c_uchar,
    module_len: usize,
    name_ptr: *const c_uchar,
    name_len: usize,
    cell: *const std::sync::atomic::AtomicPtr<GlobalSlot>,
) -> i64 {
    // SAFETY: forwarded from the ABI contract.
    let Some(cell) = (unsafe { cell.as_ref() }) else {
        return hydro_global_get(module_ptr, module_len, name_ptr, name_len);
    };
    // SAFETY: the cell only ever holds a leaked, never freed slot.
    let known = unsafe { cell.load(std::sync::atomic::Ordering::Acquire).as_ref() };
    if let Some(value) = known.and_then(GlobalSlot::agreed_view_value) {
        return value;
    }
    let value = hydro_global_get(module_ptr, module_len, name_ptr, name_len);
    if let (Some(module), Some(name)) = (
        required_name_ref(module_ptr, module_len),
        required_name_ref(name_ptr, name_len),
    ) {
        if let Some(slot) = crate::core::globals::slot(&module, &name) {
            slot.remember_view();
            let slot = std::ptr::from_ref(slot).cast_mut();
            cell.store(slot, std::sync::atomic::Ordering::Release);
        }
    }
    value
}

/// [`hydro_getattr`] for a site with an inline cache: generated code calls it
/// after its inlined check missed.
///
/// # Safety
/// `cache` is null or the site's zero-initialised, 8-byte aligned
/// [`SiteCache`], which lives as long as the generated code.
#[no_mangle]
pub unsafe extern "C" fn hydro_getattr_ic(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    cache: *const SiteCache,
) -> i64 {
    // SAFETY: forwarded from the ABI contract.
    unsafe { inline_cache::getattr(obj, name, name_len, cache) }
}

/// [`hydro_setattr`] for a site with an inline cache.
///
/// # Safety
/// See [`hydro_getattr_ic`].
#[no_mangle]
pub unsafe extern "C" fn hydro_setattr_ic(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    new_value: i64,
    cache: *const SiteCache,
) -> i64 {
    // SAFETY: forwarded from the ABI contract.
    unsafe { inline_cache::setattr(obj, name, name_len, new_value, cache) }
}

/// [`hydro_plain_method_receiver`] for a site with an inline cache.
///
/// # Safety
/// See [`hydro_getattr_ic`].
#[no_mangle]
pub unsafe extern "C" fn hydro_plain_method_receiver_ic(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    cache: *const SiteCache,
) -> i32 {
    // SAFETY: forwarded from the ABI contract.
    i32::from(unsafe { inline_cache::plain_method_receiver(obj, name, name_len, cache) })
}

/// [`hydro_method`] for a site with an inline cache.
///
/// # Safety
/// See [`hydro_getattr_ic`]; `argv` holds `argc` values rooted by the caller.
#[no_mangle]
pub unsafe extern "C" fn hydro_method_ic(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    argc: usize,
    argv: *const i64,
    cache: *const SiteCache,
) -> i64 {
    // SAFETY: forwarded from the ABI contract.
    unsafe { inline_cache::call_method(obj, name, name_len, argc, argv, cache) }
}

/// `await obj.name(args...)`: [`hydro_method_ic`] followed by [`hydro_await`].
///
/// # Safety
/// See [`hydro_method_ic`].
#[no_mangle]
pub unsafe extern "C" fn hydro_await_method_ic(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    argc: usize,
    argv: *const i64,
    cache: *const SiteCache,
) -> i64 {
    // SAFETY: forwarded from the ABI contract.
    if let Some(result) =
        unsafe { inline_cache::await_method(obj, name, name_len, argc, argv, cache) }
    {
        return result;
    }
    // SAFETY: as above.
    await_created(unsafe { inline_cache::call_method(obj, name, name_len, argc, argv, cache) })
}

/// `hasattr(obj, name)`: a bool. Only `AttributeError` is swallowed.
/// Honors a `builtins.hasattr` attribute override.
#[no_mangle]
pub extern "C" fn hydro_hasattr(obj: i64, name: *const c_uchar, name_len: usize) -> i64 {
    builtins::direct_hasattr_bytes(obj, name, name_len)
}

/// `getattr(obj, name)` / `getattr(obj, name, default)` with a byte-string
/// name (constant-folded names). Honors a `builtins.getattr` override; with a
/// default, plain-instance misses return the default without allocating an
/// `AttributeError`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_builtin_getattr_bytes(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    default: i64,
    has_default: i32,
) -> i64 {
    builtins::direct_getattr_bytes(obj, name, name_len, default, has_default != 0)
}

/// `getattr(obj, name)` / `getattr(obj, name, default)` with a tagged name
/// value (dynamic names, including non-string `TypeError` validation).
#[no_mangle]
pub extern "C" fn hydro_builtin_getattr(
    obj: i64,
    name: i64,
    default: i64,
    has_default: i32,
) -> i64 {
    builtins::direct_getattr(obj, name, default, has_default != 0)
}

/// `hasattr(obj, name)` with a tagged name value (dynamic names).
#[no_mangle]
pub extern "C" fn hydro_builtin_hasattr(obj: i64, name: i64) -> i64 {
    builtins::direct_hasattr(obj, name)
}

/// `setattr(obj, name, value)` with a byte-string name (constant-folded
/// names), guarded by the `builtins.setattr` attribute override.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_builtin_setattr_bytes(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    new_value: i64,
) -> i64 {
    builtins::direct_setattr_bytes(obj, name, name_len, new_value)
}

/// `setattr(obj, name, value)` with a tagged name value.
#[no_mangle]
pub extern "C" fn hydro_builtin_setattr(obj: i64, name: i64, new_value: i64) -> i64 {
    builtins::direct_setattr(obj, name, new_value)
}

/// `isinstance(value, target)` through the direct guarded runtime entry.
#[no_mangle]
pub extern "C" fn hydro_isinstance(value: i64, target: i64) -> i64 {
    builtins::direct_isinstance(value, target)
}

/// `issubclass(subclass, class)` through the direct guarded runtime entry.
#[no_mangle]
pub extern "C" fn hydro_issubclass(subclass: i64, class: i64) -> i64 {
    builtins::direct_issubclass(subclass, class)
}

/// `callable(value)` through the direct guarded runtime entry.
#[no_mangle]
pub extern "C" fn hydro_callable(value: i64) -> i64 {
    builtins::direct_callable(value)
}

/// `obj.name = value` for modules, class instances and classes.
///
/// Module assignment stores an override keyed by module name, so reads, calls
/// and constants resolve it before the native spec default; user modules also
/// write the value into their globals store. Class namespaces are immutable;
/// assigning to a class raises `TypeError`, other receivers `AttributeError`.
/// The stored value is published with a GC insertion barrier; returns `None`
/// on success.
#[no_mangle]
pub extern "C" fn hydro_setattr(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    new_value: i64,
) -> i64 {
    methods::setattr(obj, name, name_len, new_value)
}

/// `del obj.name` for modules, class instances and classes. Deleting a module
/// attribute drops the override (restoring the native spec default) or the user
/// module's global binding. A missing attribute raises `AttributeError`,
/// deleting from a class raises `TypeError` (the namespace is frozen) and every
/// other receiver raises `AttributeError`. Returns `None` on success.
#[no_mangle]
pub extern "C" fn hydro_delete_attr(obj: i64, name: *const c_uchar, name_len: usize) -> i64 {
    methods::delete_attr(obj, name, name_len)
}

/// Dynamic method call: `obj.<name>(args...)`. Dispatch is by receiver
/// kind; unknown methods raise `AttributeError`, never abort the process.
#[no_mangle]
pub extern "C" fn hydro_method(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    argc: usize,
    argv: *const i64,
) -> i64 {
    methods::call(obj, name, name_len, argc, argv)
}

/// Dynamic method call with keyword arguments:
/// `obj.<name>(args..., name=value...)`. `kw_argv` holds `2 * kwargc` tagged
/// values in `[name, value, ...]` order. Without keywords this behaves like
/// [`hydro_method`].
#[no_mangle]
pub extern "C" fn hydro_method_kw(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    argc: usize,
    argv: *const i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    methods::call_kw(obj, name, name_len, argc, argv, kwargc, kw_argv)
}

/// Starred dynamic method call: `obj.<name>(*star, name=value...)`.
///
/// `star` must be a list or tuple; its elements become the positional
/// arguments (in order) of the method, followed by the keyword pairs in
/// `kw_argv` (`2 * kwargc` tagged values, `[name, value, ...]`). A non-list/
/// tuple operand raises `TypeError` and returns `None`.
#[no_mangle]
pub extern "C" fn hydro_method_star(
    obj: i64,
    name: *const c_uchar,
    name_len: usize,
    star: i64,
    kwargc: usize,
    kw_argv: *const i64,
) -> i64 {
    let items = match crate::core::builtins::star_sequence(star) {
        Ok(items) => items,
        Err(err) => return err,
    };
    // The element copies stay reachable through `star`, which is a live
    // argument for the whole call, so a collection during dispatch cannot
    // lose them.
    methods::call_kw(
        obj,
        name,
        name_len,
        items.len(),
        items.as_ptr(),
        kwargc,
        kw_argv,
    )
}

/// `receiver.name(prefix_args..., *star, named_kw..., **star_map)`.
///
/// `star` and `star_map` are the tagged `None` value when the operand is
/// absent; `kw_argv` holds `2 * kwargc` tagged values in `[name, value, ...]`
/// order. Forwarded to the runtime binder; invalid operands raise and return
/// `None`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_method_star_kw(
    receiver: i64,
    name_ptr: *const c_uchar,
    name_len: usize,
    argc: usize,
    argv: *const i64,
    star: i64,
    kwargc: usize,
    kw_argv: *const i64,
    star_map: i64,
) -> i64 {
    crate::core::methods::method_star_kw(
        receiver, name_ptr, name_len, argc, argv, star, kwargc, kw_argv, star_map,
    )
}

/// Creates an iterator over a list, string, dict, tuple or generator object.
#[no_mangle]
pub extern "C" fn hydro_iter_new(obj: i64) -> i64 {
    iter::iter_new(obj)
}

/// Writes the next element to `out` and returns `1`, or returns `0` at the
/// end. `NULL` out-pointers are rejected without writing.
#[no_mangle]
pub extern "C" fn hydro_iter_next(iterator: i64, out: *mut i64) -> i64 {
    iter::iter_next_fast(iterator, out)
}

/// `iter(obj)`: an existing iterator/generator is returned unchanged,
/// otherwise a new iterator is created. Non-iterables raise `TypeError`.
#[no_mangle]
pub extern "C" fn hydro_iter(obj: i64) -> i64 {
    iter::iter_of(obj)
}

/// `next(obj[, default])`: the next element of an iterator/generator.
/// `has_default` is `1` when the tagged `default` argument was supplied.
/// Exhaustion raises `StopIteration` without a default.
#[no_mangle]
pub extern "C" fn hydro_next(obj: i64, default: i64, has_default: i64) -> i64 {
    iter::next_value(obj, default, has_default != 0)
}

/// `next(obj[, default])` for generated code.
///
/// Returns the produced value on success, or [`fiber::YIELD_ERROR`] (`2`,
/// not a valid tagged Python value) whenever a pending exception was raised
/// or preserved. `next(obj, default)` still swallows only `StopIteration`;
/// every other exhaustion/exception path leaves the exception pending exactly
/// like [`hydro_next`], so the generated caller branches straight on the
/// sentinel without a separate `hydro_exc_pending` call on success.
#[no_mangle]
pub extern "C" fn hydro_next_checked(obj: i64, default: i64, has_default: i64) -> i64 {
    iter::next_checked(obj, default, has_default != 0)
}

// Operators

#[no_mangle]
pub extern "C" fn hydro_binop(op: u32, a: i64, b: i64) -> i64 {
    ops::binop(op, a, b)
}

/// `a == b` for two operands statically typed `str`. Native text equality is a
/// pointer shortcut followed by a byte compare; anything else (a value whose
/// static type was wrong, or a subclass with an `__eq__` override) falls back to
/// the full operator so behaviour is identical to `hydro_binop`.
#[no_mangle]
pub extern "C" fn hydro_str_eq(a: i64, b: i64) -> i64 {
    if let (Some(left), Some(right)) = (value::as_str_data(a), value::as_str_data(b)) {
        return value::bool_value(a == b || left.as_str() == right.as_str());
    }
    ops::binop(hydro_ir::BinOp::Eq.code(), a, b)
}

/// `a != b` for two operands statically typed `str`.
#[no_mangle]
pub extern "C" fn hydro_str_ne(a: i64, b: i64) -> i64 {
    if let (Some(left), Some(right)) = (value::as_str_data(a), value::as_str_data(b)) {
        return value::bool_value(!(a == b || left.as_str() == right.as_str()));
    }
    ops::binop(hydro_ir::BinOp::Ne.code(), a, b)
}

/// Augmented-assignment operator entry point: tries the left operand's
/// `__i<op>__` method first, then falls back to the ordinary binary operator
/// (which performs the reflected-method and native paths).
#[no_mangle]
pub extern "C" fn hydro_inplace_binop(op: u32, a: i64, b: i64) -> i64 {
    ops::inplace_binop(op, a, b)
}

#[no_mangle]
pub extern "C" fn hydro_unop(op: u32, a: i64) -> i64 {
    ops::unop(op, a)
}

/// Branch helper: returns `1` for truthy and `0` for falsy (C-style),
/// unlike `hydro_bool`, which returns the tagged `True`/`False` values.
///
/// Evaluates the instance protocol (`__bool__`, then `__len__`). When it
/// raises, the exception stays pending and the result is `0`; generated code
/// polls `hydro_exc_pending` before using the branch.
#[no_mangle]
pub extern "C" fn hydro_truthy(v: i64) -> i64 {
    if value::truthy_value(v) == value::TRUE {
        1
    } else {
        0
    }
}

// Builtins

#[no_mangle]
pub extern "C" fn hydro_print(argc: usize, argv: *const i64) -> i64 {
    builtins::print(argc, argv)
}

#[no_mangle]
pub extern "C" fn hydro_len(v: i64) -> i64 {
    builtins::direct_len(v)
}

/// `min(values..., key_slot)`: a direct entry point for the lowered builtin.
///
/// The frontend appends the key slot (`None` without `key=`) as the final
/// argument, so this is exactly [`builtins::min`] without the cost of
/// materialising the builtin function value and dispatching through
/// `hydro_call`.
#[no_mangle]
pub extern "C" fn hydro_min(argc: usize, argv: *const i64) -> i64 {
    builtins::min(argc, argv)
}

/// `max(values..., key_slot)`: the counterpart of [`hydro_min`].
#[no_mangle]
pub extern "C" fn hydro_max(argc: usize, argv: *const i64) -> i64 {
    builtins::max(argc, argv)
}

/// `ord(character)`: the Unicode scalar value of a one-character string.
/// Any other string length or a non-string argument raises `TypeError` and
/// returns `None`.
#[no_mangle]
pub extern "C" fn hydro_ord(v: i64) -> i64 {
    builtins::ord_value(v)
}

/// `chr(codepoint)`: the one-character string for an integer in
/// `0..=0x10FFFF`. Surrogate code points raise `ValueError` (Hydro strings are
/// UTF-8), as does an out-of-range integer; a non-integer raises `TypeError`.
#[no_mangle]
pub extern "C" fn hydro_chr(v: i64) -> i64 {
    builtins::chr_value(v)
}

#[no_mangle]
pub extern "C" fn hydro_to_str(v: i64) -> i64 {
    builtins::to_str(v)
}

/// `repr(value)`: Python's representation string.
#[no_mangle]
pub extern "C" fn hydro_to_repr(v: i64) -> i64 {
    builtins::to_repr(v)
}

/// `hash(v)`: dict-key hash mapped into a tagged integer; unhashable values
/// raise `TypeError`.
#[no_mangle]
pub extern "C" fn hydro_hash(v: i64) -> i64 {
    builtins::hash(v)
}

#[no_mangle]
pub extern "C" fn hydro_to_int(v: i64) -> i64 {
    builtins::to_int(v)
}

#[no_mangle]
pub extern "C" fn hydro_to_float(v: i64) -> i64 {
    builtins::to_float(v)
}

#[no_mangle]
pub extern "C" fn hydro_abs(v: i64) -> i64 {
    builtins::abs(v)
}

/// `all(iterable)`: tagged `True` when every element is truthy, `False` for a
/// falsy element. Non-iterables raise `TypeError` and return `None`.
#[no_mangle]
pub extern "C" fn hydro_all(iterable: i64) -> i64 {
    builtins::all(iterable)
}

/// Formats one f-string field: `value` with the static `spec` and a
/// conversion flag (`0` none, `1` `!s`, `2` `!r`, `3` `!a`).
///
/// Invalid specs raise `ValueError`; wrong operand types raise `TypeError`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: caller passes a readable byte slot.
pub extern "C" fn hydro_format_value(
    value: i64,
    spec: *const c_uchar,
    spec_len: usize,
    conversion: u8,
) -> i64 {
    if conversion == 0 && (spec.is_null() || spec_len == 0) && value::is_int(value) {
        return format::int_value(value >> 3);
    }
    // Copy the static format spec passed by generated code only when needed.
    // A missing/oversized buffer is treated as the empty spec, and valid UTF-8
    // is borrowed instead of copied.
    let spec: std::borrow::Cow<'_, str> =
        if spec.is_null() || spec_len == 0 || spec_len > isize::MAX as usize {
            std::borrow::Cow::Borrowed("")
        } else {
            // SAFETY: ABI contract: `spec..spec+spec_len` is readable; length checked above.
            let bytes = unsafe { std::slice::from_raw_parts(spec, spec_len) };
            match std::str::from_utf8(bytes) {
                Ok(text) => std::borrow::Cow::Borrowed(text),
                Err(_) => std::borrow::Cow::Owned(String::from_utf8_lossy(bytes).into_owned()),
            }
        };
    match format::format_value(value, &spec, conversion) {
        Ok(text) => value::str_alloc(text),
        Err(error) => exc::raise_with_message(error.tag, &error.message),
    }
}

/// Appends one f-string field to a string builder: `value` with the static
/// `spec` and a conversion flag (`0` none, `1` `!s`, `2` `!r`, `3` `!a`).
///
/// The static spec is parsed once per pointer/thread and cached; known simple
/// specs render directly into the builder's buffer without intermediate
/// strings. Invalid specs raise `ValueError`, wrong operand types `TypeError`;
/// returns the builder on success and `None` with a pending exception on error.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: caller passes a readable byte slot.
pub extern "C" fn hydro_format_append(
    builder: i64,
    value: i64,
    spec: *const c_uchar,
    spec_len: usize,
    conversion: u8,
) -> i64 {
    format::format_append(builder, value, spec, spec_len, conversion)
}

// Source location and frames

#[no_mangle]
pub extern "C" fn hydro_set_file(ptr: *const c_uchar, len: usize) {
    exc::set_file_ptr(ptr, len);
}

#[no_mangle]
pub extern "C" fn hydro_set_line(line: u32) {
    exc::set_line(line);
}

#[no_mangle]
pub extern "C" fn hydro_frame_enter(name: *const c_uchar, len: usize) {
    exc::frame_enter_ptr(name, len);
}

#[no_mangle]
pub extern "C" fn hydro_frame_leave() {
    exc::frame_leave();
}

/// The activation list of the running context. It stays the same for the whole
/// run of a generated function, which links its own [`exc::Activation`] into it.
#[no_mangle]
pub extern "C" fn hydro_frame_stack() -> *mut exc::FrameStack {
    exc::current_frame_stack()
}

/// Entry of a generated function whose depth exceeds [`HYDRO_FRAME_LIMIT`].
/// Returns `0`, or `1` with a pending `RecursionError` and nothing linked.
///
/// # Safety
///
/// `stack` comes from [`hydro_frame_stack`]; `activation` is the caller's
/// filled record.
#[no_mangle]
pub unsafe extern "C" fn hydro_frame_enter_slow(
    stack: *mut exc::FrameStack,
    activation: *mut exc::Activation,
) -> i64 {
    // SAFETY: caller contract.
    i64::from(!unsafe { exc::frame_enter_slow(stack, activation) })
}

/// Exit of a generated function that unwinds an exception, runs under a trace
/// hook or whose activation was observed.
///
/// # Safety
///
/// `stack` comes from [`hydro_frame_stack`] and the caller's activation is its
/// innermost one.
#[no_mangle]
pub unsafe extern "C" fn hydro_frame_leave_slow(stack: *mut exc::FrameStack) {
    // SAFETY: caller contract.
    unsafe { exc::frame_leave_slow(stack) };
}

/// Binds the innermost activation to its live locals and code metadata.
///
/// `base` is the same precise slot array passed to [`hydro_gc_frame_push`]
/// (`locals` entries of it are real locals, in slot order); `names` is a
/// NUL-separated UTF-8 list of those local names. `module` is the key of the
/// module globals the frame belongs to. The pointer pair is only stored for
/// the lifetime of the activation, and the runtime never dereferences an
/// invalid one: an unusable argument list leaves the frame with metadata but
/// no live locals, and never panics.
///
/// # Safety
///
/// When `base` is non-NULL it must point at `slots` initialised tagged values
/// (the registered precise frame) for as long as the activation runs; the
/// pointer must be cleared by `hydro_frame_leave` before the storage dies.
#[no_mangle]
pub extern "C" fn hydro_frame_bind(
    base: *mut i64,
    slots: usize,
    names: *const c_uchar,
    names_len: usize,
    params: usize,
    flags: u32,
    module: *const c_uchar,
    module_len: usize,
    first_line: u32,
) {
    exc::frame_bind(
        base, slots, names, names_len, params, flags, module, module_len, first_line,
    );
}

// Exceptions

#[no_mangle]
pub extern "C" fn hydro_exc_pending() -> i64 {
    if exc::pending() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn hydro_exc_tag() -> i64 {
    exc::pending_tag()
}

#[no_mangle]
pub extern "C" fn hydro_exc_value() -> i64 {
    exc::pending_value()
}

/// The exception whose handler is currently active, or `None`.
///
/// A bare `raise` with no lexical handler/finally context re-raises this
/// value, matching CPython's thread exception state (which is also visible
/// from a function called inside an `except` arm).
#[no_mangle]
pub extern "C" fn hydro_exc_handled() -> i64 {
    exc::handled_value()
}

#[no_mangle]
pub extern "C" fn hydro_exc_clear() -> i64 {
    exc::clear()
}

/// Pushes an exception (or `None` for a `finally` entered without one) as the
/// active handler context used for implicit chaining.
#[no_mangle]
pub extern "C" fn hydro_exc_handler_push(value: i64) -> i64 {
    exc::handler_push(value)
}

/// Pops the innermost handler context.
#[no_mangle]
pub extern "C" fn hydro_exc_handler_pop() -> i64 {
    exc::handler_pop()
}

/// Number of active handler contexts, captured at function entry.
#[no_mangle]
pub extern "C" fn hydro_exc_handler_depth() -> i64 {
    exc::handler_depth()
}

/// Pops handler contexts down to an absolute depth.
#[no_mangle]
pub extern "C" fn hydro_exc_handler_truncate(depth: i64) -> i64 {
    exc::handler_truncate(depth)
}

#[no_mangle]
pub extern "C" fn hydro_raise(tag: u32, msg: i64) -> i64 {
    exc::raise(tag, msg)
}

#[no_mangle]
pub extern "C" fn hydro_raise_msg(tag: u32, ptr: *const c_uchar, len: usize) -> i64 {
    exc::raise_msg_ptr(tag, ptr, len)
}

#[no_mangle]
pub extern "C" fn hydro_raise_value(v: i64) -> i64 {
    exc::raise_value(v)
}

/// `raise X(msg) from cause`: `cause` is `None` for `from None` (no chained
/// traceback), otherwise a tagged exception value stored as the explicit
/// cause.
#[no_mangle]
pub extern "C" fn hydro_raise_from(tag: u32, msg: i64, cause: i64) -> i64 {
    exc::raise_from(tag, msg, cause)
}

/// `raise value from cause` for an existing exception object; `cause` is
/// `None` for `from None`.
#[no_mangle]
pub extern "C" fn hydro_raise_value_from(value: i64, cause: i64) -> i64 {
    exc::raise_value_from(value, cause)
}

/// Handler dispatch: `1` when the pending exception is caught by a handler
/// for `handler_tag`, `0` otherwise (and when nothing is pending).
///
/// Matching walks CPython's exception hierarchy instead of comparing tags for
/// equality: every exception is a `BaseException`, an ordinary exception is
/// also an `Exception`, and the modelled branches are honoured —
/// `ArithmeticError`, `LookupError`, `ImportError`/`ModuleNotFoundError`,
/// `OSError` and its subclasses, `SyntaxError`/`IndentationError`/`TabError`,
/// the `UnicodeError` family and the `Warning` categories. That includes the
/// diamond around `ExceptionGroup`, which is both an `Exception` and a
/// `BaseExceptionGroup`; the runtime-internal tags keep their documented
/// exclusions. An unknown pending tag matches only `BaseException` and
/// `Exception`, and an unknown handler tag matches nothing.
#[no_mangle]
pub extern "C" fn hydro_exc_matches(handler_tag: u32) -> i32 {
    exc::matches_handler(handler_tag)
}

/// Handler dispatch for a dynamic `except <expression>:` arm: `1` when
/// `exception` is caught by `matcher`, `0` otherwise.
///
/// `matcher` is the handler expression evaluated in source order, so it is a
/// class, a tuple of classes, or an invalid operand. CPython rejects an
/// operand that is not a class inheriting from `BaseException` (including an
/// exception instance) with `TypeError: catching classes that do not inherit
/// from BaseException is not allowed`; the pending exception is set and `0` is
/// returned. The caller must keep `exception` rooted and restore it as the
/// pending exception only when this function did not raise.
#[no_mangle]
pub extern "C" fn hydro_exc_matches_value(exception: i64, matcher: i64) -> i32 {
    exc::matches_handler_value(exception, matcher)
}

/// `except*` protocol: opens a split session for the caught exception `orig`
/// and returns its opaque tagged token. See `crate::exc::star_begin`.
#[no_mangle]
pub extern "C" fn hydro_exc_star_begin(orig: i64) -> i64 {
    exc::star_begin(orig)
}

/// `except*` protocol: returns the subset of the current remainder selected by
/// `matcher` (or `None`) and advances the remainder.
#[no_mangle]
pub extern "C" fn hydro_exc_star_match(token: i64, matcher: i64) -> i64 {
    exc::star_match(token, matcher)
}

/// `except*` protocol: records the pending exception as raised by a clause
/// body and clears it.
#[no_mangle]
pub extern "C" fn hydro_exc_star_raised(token: i64) -> i64 {
    exc::star_raised(token)
}

/// `except*` protocol: closes the session and returns the exception to
/// re-raise, or `None`.
#[no_mangle]
pub extern "C" fn hydro_exc_star_finish(token: i64) -> i64 {
    exc::star_finish(token)
}

#[no_mangle]
pub extern "C" fn hydro_uncaught() -> i64 {
    exc::uncaught()
}

// Garbage collector (ARCHITECTURE §7)

/// Forces a conservative collection and returns the number of objects
/// freed by this call. In shared-heap mode this stops the other threads
/// at their safepoints; it returns `0` when another collector is already
/// running.
#[no_mangle]
pub extern "C" fn hydro_gc_collect() -> i64 {
    heap::collect_explicit()
}

/// Cooperative GC safepoint.
///
/// Generated code calls this at every function entry and loop backedge.
/// The fast path is a single atomic load; if a collection is requested,
/// the calling thread saves its context, parks and waits for the sweep to
/// finish. The runtime also calls it before every allocation and every
/// blocking operation, so native wrappers need not emit it themselves.
#[no_mangle]
pub extern "C" fn hydro_safepoint() {
    heap::program_safepoint()
}

/// Number of live heap objects registered for this thread, or for the
/// process once `_thread` has switched to the shared heap.
#[no_mangle]
pub extern "C" fn hydro_gc_objects() -> i64 {
    heap::objects() as i64
}

// Precise shadow-stack roots (P2-06/P2-07)

/// Registers a precise shadow frame and returns its token (never `0`).
///
/// `base` points at `capacity` writable `i64` slots owned by the generated
/// frame; all of them are initialised to tagged `None` before the frame
/// becomes visible to the collector, so the capacity must cover every local,
/// temporary and return-value slot that can hold a tagged value. The frame
/// is popped with the returned token. The call allocates no Hydro objects and
/// takes no heap lock.
#[no_mangle]
pub extern "C" fn hydro_gc_frame_push(base: *mut i64, capacity: usize) -> usize {
    roots::frame_push(base, capacity)
}

/// Registers a precise shadow frame together with the native stack extent of
/// the generated frame that owns it, and returns its token (never `0`).
///
/// Same contract as [`hydro_gc_frame_push`], plus `sp` (the generated
/// function's lowered stack pointer) and `stack_high` (the caller's stack
/// pointer immediately before the call that entered it). The collector skips
/// `[sp, stack_high)` in its conservative scan: the frame's live values are
/// rooted precisely, while its spill slots may still hold tagged temporaries
/// that were overwritten with `None` in the shadow frame. Rust caller frames
/// lie above `stack_high` and stay conservatively scanned. The call allocates
/// no Hydro objects and takes no heap lock.
#[no_mangle]
pub extern "C" fn hydro_gc_frame_push_sp(
    base: *mut i64,
    capacity: usize,
    sp: usize,
    stack_high: usize,
) -> usize {
    roots::frame_push_sp(base, capacity, sp, stack_high)
}

/// Unregisters the innermost shadow frame pushed by
/// [`hydro_gc_frame_push`] or [`hydro_gc_frame_push_sp`]. Tokens must be
/// popped in LIFO order.
#[no_mangle]
pub extern "C" fn hydro_gc_frame_pop(token: usize) {
    roots::frame_pop(token);
}

/// Narrows the scanned prefix of the frame identified by `token`.
///
/// The frame must still be the innermost one and `used` is clamped to its
/// capacity.
#[no_mangle]
pub extern "C" fn hydro_gc_frame_used(token: usize, used: usize) {
    roots::frame_used(token, used);
}

/// Registers a precise root range covering `count` tagged values owned by
/// the caller (`argv`, a packed argument buffer, a stack array) and returns
/// its token (never `0`). The values are already initialised; the range is
/// popped with [`hydro_gc_scope_pop`].
#[no_mangle]
pub extern "C" fn hydro_gc_scope_push(base: *const i64, count: usize) -> usize {
    roots::scope_push(base, count)
}

/// Replaces the storage of the innermost shadow frame after a grow.
///
/// The caller must have copied the live prefix into `base` while the old
/// frame was still published.
#[no_mangle]
pub extern "C" fn hydro_gc_frame_resize(token: usize, base: *mut i64, capacity: usize) {
    roots::frame_resize(token, base, capacity)
}

/// Unregisters the innermost root range pushed by [`hydro_gc_scope_push`].
/// Tokens must be popped in LIFO order.
#[no_mangle]
pub extern "C" fn hydro_gc_scope_pop(token: usize) {
    roots::scope_pop(token);
}

// HNA v1 runtime services (include/hydro_native.h)

/// Numeric revision of the hydro runtime ABI, for binding-side negotiation.
#[no_mangle]
pub extern "C" fn hydro_hna_runtime_abi() -> u32 {
    hydro_hna::RUNTIME_ABI
}

/// Roots `value` for the process lifetime and returns its hold token.
///
/// The persistent root belongs to the calling Hydro thread's collector
/// registration, so a binding must hold and release on the same thread (HNA v1
/// is single-threaded per binding); the token table is process-wide. A token is
/// never zero; unknown tokens are ignored by [`hydro_root_release`].
#[no_mangle]
pub extern "C" fn hydro_root_hold(value: i64) -> u64 {
    crate::native::root_hold(value)
}

/// Releases a token returned by [`hydro_root_hold`]. Repeated releases and
/// unknown tokens are ignored, never a crash.
#[no_mangle]
pub extern "C" fn hydro_root_release(token: u64) {
    crate::native::root_release(token);
}

// Typed projections used by generated HNA wrappers.

/// Classifies a constant method-name lookup for the dynamic-call lowering:
/// returns 1 when `value` is a plain native builtin with `name` one of its
/// methods, or a plain class instance whose named class entry is a plain
/// generated method, so the call has no observable attribute lookup to
/// evaluate before its arguments. Any other receiver or missing name returns 0
/// and keeps the full attribute-read-then-call order.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: caller passes a readable byte slot.
pub extern "C" fn hydro_plain_method_receiver(
    value: i64,
    name: *const c_uchar,
    name_len: usize,
) -> i32 {
    if name.is_null() || name_len > (1 << 20) {
        return 0;
    }
    // SAFETY: the ABI contract requires `name..name+name_len` to be readable.
    let bytes = unsafe { std::slice::from_raw_parts(name, name_len) };
    i32::from(methods::plain_method_receiver_bytes(value, bytes))
}

/// `HydroTypeTag` values (`enum HydroTypeTag` in the header).
const HYDRO_TYPE_NONE: i32 = 0;
const HYDRO_TYPE_BOOL: i32 = 1;
const HYDRO_TYPE_INT: i32 = 2;
const HYDRO_TYPE_FLOAT: i32 = 3;
const HYDRO_TYPE_STR: i32 = 4;
const HYDRO_TYPE_BYTES: i32 = 5;
const HYDRO_TYPE_LIST: i32 = 6;
const HYDRO_TYPE_TUPLE: i32 = 7;
const HYDRO_TYPE_DICT: i32 = 8;
const HYDRO_TYPE_OTHER: i32 = 9;

/// Classifies a tagged value for projection dispatch.
#[no_mangle]
pub extern "C" fn hydro_type_tag(value: i64) -> i32 {
    if value == value::NONE {
        return HYDRO_TYPE_NONE;
    }
    if value == value::TRUE || value == value::FALSE {
        return HYDRO_TYPE_BOOL;
    }
    if value::is_int(value) || value::is_bigint(value) {
        return HYDRO_TYPE_INT;
    }
    if value::as_float(value).is_some() {
        return HYDRO_TYPE_FLOAT;
    }
    if value::as_str(value).is_some() {
        return HYDRO_TYPE_STR;
    }
    if value::as_bytes(value).is_some() {
        return HYDRO_TYPE_BYTES;
    }
    if value::as_list(value).is_some() {
        return HYDRO_TYPE_LIST;
    }
    if value::as_tuple(value).is_some() {
        return HYDRO_TYPE_TUPLE;
    }
    if value::as_dict(value).is_some() {
        return HYDRO_TYPE_DICT;
    }
    HYDRO_TYPE_OTHER
}

/// Reports a failed projection: raises `message` as `TypeError` and returns 0.
fn projection_type_error(message: String) -> i32 {
    exc::raise_with_message(exc::TYPE_ERROR, &message);
    0
}

/// Reports an integer that does not fit the projection's range.
fn projection_overflow(message: &str) -> i32 {
    exc::raise_with_message(exc::OVERFLOW_ERROR, message);
    0
}

/// `int` projection: accepts `bool` and `int` (CPython's int-subclass rule)
/// and stores the value in `*out`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: `out` is a writable slot.
pub extern "C" fn hydro_int_value(value: i64, out: *mut i64) -> i32 {
    if out.is_null() {
        return projection_type_error(
            "int projection requires a non-NULL output pointer".to_string(),
        );
    }
    if let Some(number) = value::as_integer(value) {
        // SAFETY: NULL was rejected above and the caller owns the slot.
        unsafe { *out = number };
        return 1;
    }
    if let Some(big) = value::as_bigint(value) {
        let Some(number) = big.to_i64() else {
            return projection_overflow("Python int too large to convert to C long");
        };
        // SAFETY: NULL was rejected above.
        unsafe { *out = number };
        return 1;
    }
    projection_type_error(format!(
        "'{}' object cannot be interpreted as an integer",
        value::type_name_of(value)
    ))
}

/// `float` projection: accepts `int`, `bool` and `float`.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: `out` is a writable slot.
pub extern "C" fn hydro_float_value(value: i64, out: *mut f64) -> i32 {
    if out.is_null() {
        return projection_type_error(
            "float projection requires a non-NULL output pointer".to_string(),
        );
    }
    if let Some(number) = value::as_float(value) {
        // SAFETY: NULL was rejected above.
        unsafe { *out = number };
        return 1;
    }
    if let Some(number) = value::as_integer(value) {
        // SAFETY: NULL was rejected above.
        unsafe { *out = number as f64 };
        return 1;
    }
    if let Some(big) = value::as_bigint(value) {
        let Some(number) = big.to_f64() else {
            return projection_overflow("int too large to convert to float");
        };
        if !number.is_finite() {
            return projection_overflow("int too large to convert to float");
        }
        // SAFETY: NULL was rejected above.
        unsafe { *out = number };
        return 1;
    }
    projection_type_error(format!(
        "'{}' object cannot be interpreted as a float",
        value::type_name_of(value)
    ))
}

/// `bool` projection: Python truthiness through `PyObject_IsTrue` semantics.
///
/// A user instance runs its `__bool__`/`__len__`. A pending exception returns
/// `0` without writing `out`; on success `out` receives `0`/`1` and the
/// function returns `1`.
///
/// A NULL `out` is a caller bug; nothing can be reported through it, so the
/// function still reports success without writing.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: `out` is a writable slot.
pub extern "C" fn hydro_bool_value(value: i64, out: *mut i32) -> i32 {
    let truth = if value::as_instance(value).is_some() {
        methods::truth_test(value)
    } else {
        value::truthy(value)
    };
    if exc::pending() {
        return 0;
    }
    if out.is_null() {
        return 1;
    }
    // SAFETY: NULL was rejected above.
    unsafe { *out = if truth { 1 } else { 0 } };
    1
}

/// Copies `data` into the caller's buffer following the projection contract:
/// `needed` always receives the byte length, zero length copies nothing, and a
/// short (or NULL) buffer reports 2 after `needed` is set.
fn copy_projection_bytes(
    data: &[u8],
    buffer: *mut c_uchar,
    capacity: u64,
    needed: *mut u64,
) -> i32 {
    if needed.is_null() {
        return 0;
    }
    let len = data.len();
    // SAFETY: NULL checked above; the caller owns the u64 slot.
    unsafe { *needed = len as u64 };
    if capacity < len as u64 {
        return 2;
    }
    if len == 0 {
        return 1;
    }
    if buffer.is_null() {
        return 2;
    }
    // SAFETY: `data` is readable for `len` bytes and the buffer has at least
    // `capacity >= len` writable bytes.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buffer, len) };
    1
}

/// `str` projection: copies the exact bytes (never NUL-terminated or sniffed).
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: `buffer`/`needed` are caller slots.
pub extern "C" fn hydro_str_copy(
    value: i64,
    buffer: *mut c_uchar,
    capacity: u64,
    needed: *mut u64,
) -> i32 {
    let Some(text) = value::as_str(value) else {
        if !needed.is_null() {
            // SAFETY: NULL checked; the caller owns the slot.
            unsafe { *needed = 0 };
        }
        return projection_type_error(format!(
            "expected str, not '{}'",
            value::type_name_of(value)
        ));
    };
    copy_projection_bytes(text.as_bytes(), buffer, capacity, needed)
}

/// `bytes`/`bytearray` projection: copies the exact contents.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: `buffer`/`needed` are caller slots.
pub extern "C" fn hydro_bytes_copy(
    value: i64,
    buffer: *mut c_uchar,
    capacity: u64,
    needed: *mut u64,
) -> i32 {
    let Some(data) = value::as_bytes(value) else {
        if !needed.is_null() {
            // SAFETY: NULL checked; the caller owns the slot.
            unsafe { *needed = 0 };
        }
        return projection_type_error(format!(
            "expected bytes-like object, not '{}'",
            value::type_name_of(value)
        ));
    };
    copy_projection_bytes(data, buffer, capacity, needed)
}

/// Raises `TypeError(message)` and returns the `None` immediate.
#[no_mangle]
pub extern "C" fn hydro_raise_type_error(ptr: *const c_uchar, len: usize) -> i64 {
    hydro_raise_msg(exc::TYPE_ERROR, ptr, len)
}

/// Raises `ValueError(message)` and returns the `None` immediate.
#[no_mangle]
pub extern "C" fn hydro_raise_value_error(ptr: *const c_uchar, len: usize) -> i64 {
    hydro_raise_msg(exc::VALUE_ERROR, ptr, len)
}

/// Raises `OverflowError(message)` and returns the `None` immediate.
#[no_mangle]
pub extern "C" fn hydro_raise_overflow_error(ptr: *const c_uchar, len: usize) -> i64 {
    hydro_raise_msg(exc::OVERFLOW_ERROR, ptr, len)
}

#[no_mangle]
pub extern "C" fn hydro_runtime_init() {
    // Unit tests run concurrently in one process, and this reset frees the
    // whole heap; hold the same guard as the reset tests so a test that owns
    // the heap for its whole body cannot see its objects freed mid-run.
    #[cfg(test)]
    let _reset_guard = crate::heap::heap_reset_test_guard();
    // Order matters: resetting the exception state drops the pending
    // tagged value before the collector frees the objects it may point
    // at, so no dangling root survives into the next program run.
    //
    // Called once at program entry. Spawned `_thread` threads must never
    // call it: it frees the whole heap (including objects other threads
    // may still reach) and resets the shared-heap switch.
    crate::process::reset_start_method();
    // CPython ignores `SIGPIPE` for the whole process, so writing to a closed
    // pipe reports `BrokenPipeError` instead of killing the interpreter
    // (subprocess-pipeline tests rely on it).
    #[cfg(unix)]
    {
        // SAFETY: `signal` with a valid signal number and disposition cannot
        // fail in a way that affects this process' memory.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        }
        // CPython adopts the user's `LC_CTYPE` at startup; the other categories
        // stay "C". `locale.getencoding()` and with it the `text=True` pipes of
        // `subprocess` read the result.
        // SAFETY: the locale name is a NUL-terminated literal, and the program
        // has not started a thread that could read the locale meanwhile.
        #[cfg(not(test))]
        unsafe {
            libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        }
    }
    exc::init();
    heap::reset();
    // AOT binaries have no CLI front end; fill `sys.argv` from the process
    // arguments. An explicit `set_argv` call (the JIT front end) wins.
    crate::init_argv();
    // A fresh program run starts with no module globals (the unittest class
    // registry is cleared by `heap::reset`).
    crate::core::globals::reset();
    // A JIT program's `__main__` module carries its source path as `__file__`,
    // like CPython's script entry. `multiprocessing`'s spawn preparation uses
    // it to re-import the main module in the child.
    if let Some(source) = crate::concurrency::process::jit_source() {
        let path = value::str_alloc(source.to_string_lossy().into_owned());
        crate::core::globals::set("__main__", "__file__", path);
    }
    // A script entry has no module spec/payload package, like CPython's
    // `__main__.__spec__ = None`; multiprocessing's spawn preparation tests it
    // to decide whether to re-import the main module by path.
    crate::core::globals::set("__main__", "__spec__", value::NONE);
    // Initializer registrations belong to the previous compilation unit;
    // after a JIT module is dropped their code pointers are stale.
    // `hydro_main` registers this program's module bodies right after this
    // call.
    crate::module_init::reset();
    // Anchor the CPython shim so its symbols are linked into AOT binaries and
    // never dropped as unreachable (JIT links the same runtime object).
    crate::capi::anchor();
    // Anchor the HNA runtime services for the same reason: a binding resolves
    // them at `dlopen` time, so generated code never references them and the
    // linker would otherwise drop their definitions from the AOT archive.
    crate::native::anchor();
}

// Spawn start method

/// Registers a generated wrapper for the `spawn` start method.
///
/// Called by `hydro_main` after `hydro_runtime_init` and before the module
/// body, once per program function except `<module>`.
#[no_mangle]
pub extern "C" fn hydro_register_function(
    name_ptr: *const c_uchar,
    name_len: usize,
    wrapper: *const u8,
    arity: usize,
) {
    crate::spawn::register_from_abi(name_ptr, name_len, wrapper as usize, arity);
}

// On-demand module initialisation

/// Decodes an ABI `(ptr, len)` module name.
///
/// `None` for a null pointer with a non-zero length, an empty name and
/// non-UTF-8 bytes. A zero length with a null pointer is an empty name and is
/// rejected the same way.
fn abi_module_name(ptr: *const u8, len: usize) -> Option<String> {
    // SAFETY: the caller guarantees `ptr..ptr+len` is readable when non-null
    // (`abi_bytes` returns `None` for the invalid combinations).
    let bytes = unsafe { abi_bytes(ptr, len) }?;
    if bytes.is_empty() {
        return None;
    }
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// Registers the module body of a compiled import.
///
/// `name_ptr[..name_len]` is the import name (the generated function name with
/// the `.<module>` suffix stripped, e.g. `numpy.exceptions`) and `entry` is the
/// address of the generated `extern "C" fn() -> i64` module body. Called by
/// `hydro_main` after [`hydro_runtime_init`] and before the startup
/// initializer loop, once per program initializer list entry.
///
/// An invalid name or a null entry raises `TypeError` and leaves the registry
/// unchanged; the function never panics.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn hydro_register_module_initializer(
    name_ptr: *const c_uchar,
    name_len: usize,
    entry: *const u8,
) {
    let Some(name) = abi_module_name(name_ptr, name_len) else {
        exc::raise_with_message(
            exc::TYPE_ERROR,
            "hydro_register_module_initializer: invalid module name",
        );
        return;
    };
    if entry.is_null() {
        exc::raise_with_message(
            exc::TYPE_ERROR,
            &format!("hydro_register_module_initializer: no initializer for '{name}'"),
        );
        return;
    }
    // SAFETY: generated code passes the address of a generated
    // `extern "C" fn() -> i64` module body. The code stays alive for the rest
    // of the run (the JIT module outlives `hydro_main`); `hydro_runtime_init`
    // clears the registration before the next run repopulates it.
    let entry: crate::module_init::Entry = unsafe { std::mem::transmute(entry) };
    crate::module_init::register(&name, entry);
}

/// Runs the module body registered for `name_ptr[..name_len]` if it exists and
/// has not run yet.
///
/// Returns `1` when the body executed during this call, `0` when no
/// initializer is registered, the name was already initialized, or the body is
/// currently running on another thread. A `0` return is a no-op, not an error.
///
/// A pending exception raised by the body is left pending for the caller
/// (`hydro_exc_pending`); the entry is still marked initialized so a failing
/// body is not retried. This is the ABI used by the startup initializer loop
/// and by the C API import bridge, so a compiled module imported from an
/// extension runs exactly once even if the startup loop reaches it later.
///
/// An invalid name buffer raises `TypeError` and returns `0`.
#[no_mangle]
pub extern "C" fn hydro_initialize_module(name_ptr: *const c_uchar, name_len: usize) -> i64 {
    let Some(name) = abi_module_name(name_ptr, name_len) else {
        exc::raise_with_message(
            exc::TYPE_ERROR,
            "hydro_initialize_module: invalid module name",
        );
        return 0;
    };
    crate::module_init::initialize(&name)
}

/// Runs a spawned child's target without executing the module body.
///
/// Returns `-1` when `HYDRO_SPAWN_PAYLOAD` is absent (normal program start),
/// otherwise the child exit code (`0` success, `1` error).
#[no_mangle]
pub extern "C" fn hydro_spawn_child() -> i32 {
    crate::spawn::spawn_child()
}

// Profiling

/// Reconstructs a borrowed byte slice from an ABI `(ptr, len)` pair.
///
/// A null pointer with a non-zero length is a caller bug; report it as absent
/// instead of invoking undefined behaviour. A zero length is accepted with a
/// null pointer (the returned slice is empty and never dereferenced).
///
/// # Safety
///
/// When `ptr` is non-null it must point to `len` readable bytes.
unsafe fn abi_bytes<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() {
        return None;
    }
    Some(std::slice::from_raw_parts(ptr, len))
}

/// Clears every recorded function-entry count.
#[no_mangle]
pub extern "C" fn hydro_profile_reset() {
    crate::profile::reset();
}

/// Records one entry into the function named by `name_ptr[..name_len]`.
///
/// Generated code calls this at function entry when profiling is enabled. A
/// null or non-UTF-8 name is ignored; the call never panics.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: generated code passes a readable byte slot.
pub extern "C" fn hydro_profile_hit(name_ptr: *const u8, name_len: usize) {
    // SAFETY: generated code passes a stack slot holding `name_len` bytes.
    let Some(bytes) = (unsafe { abi_bytes(name_ptr, name_len) }) else {
        return;
    };
    if let Ok(name) = std::str::from_utf8(bytes) {
        crate::profile::hit(name);
    }
}

/// Writes the collected profile to the filesystem path in
/// `path_ptr[..path_len]`.
///
/// Returns 0 on success and -1 when the path is not valid UTF-8 or the file
/// cannot be created or written. Never panics.
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)] // ABI contract: caller passes a readable byte slot.
pub extern "C" fn hydro_profile_dump(path_ptr: *const u8, path_len: usize) -> i32 {
    // SAFETY: the caller passes a stack slot holding `path_len` bytes.
    let Some(bytes) = (unsafe { abi_bytes(path_ptr, path_len) }) else {
        return -1;
    };
    let Ok(path) = std::str::from_utf8(bytes) else {
        return -1;
    };
    crate::profile::dump(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialises the tests in this binary: the module-global store, the
    /// module caches derived from it and the compiled-module initializer
    /// registry are process-wide, so one test's `hydro_runtime_init` must not
    /// clear them while another test compares cached values.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Initialises the runtime for a test, holding the process-wide test lock
    /// for the rest of the test thread's life.
    ///
    /// A test that resets the runtime mid-body (`reset` tests call
    /// `hydro_runtime_init` again) reuses the already-held lock instead of
    /// deadlocking on it.
    fn test_init() {
        thread_local! {
            static SESSION: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> =
                const { std::cell::RefCell::new(None) };
        }
        SESSION.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Some(
                    TEST_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
            }
        });
        super::hydro_runtime_init();
    }

    static MODULE_INIT_RUNS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn counted_module_body() -> i64 {
        MODULE_INIT_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        value::NONE
    }

    #[test]
    fn class_kwargs_binder_reports_positional_only_conflicts() {
        test_init();
        exc::clear();
        let class = b"C";
        let bindable = b"b";
        // Leading empty names mark the positional-only run (PEP 570).
        let names = [0i64, 0, bindable.as_ptr() as i64, bindable.len() as i64];
        let mut slots = [value::NONE; 2];
        let mapping = value::dict_new(vec![(value::str_from_bytes(b"a"), value::TRUE)]);
        let result = hydro_bind_class_kwargs(
            mapping,
            names.as_ptr(),
            names.len() / 2,
            slots.as_mut_ptr(),
            -1,
            class.as_ptr(),
            class.len(),
        );
        assert_eq!(result, value::NONE);
        assert_eq!(exc::pending_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "C() got some positional-only arguments passed as keyword arguments: 'a'"
        );

        // A bindable name still routes into its slot normally.
        exc::clear();
        let mut slots = [value::FALSE; 2];
        let mapping = value::dict_new(vec![(value::str_from_bytes(b"b"), value::TRUE)]);
        let result = hydro_bind_class_kwargs(
            mapping,
            names.as_ptr(),
            names.len() / 2,
            slots.as_mut_ptr(),
            -1,
            class.as_ptr(),
            class.len(),
        );
        assert_eq!(result, value::NONE);
        assert!(!exc::pending());
        assert_eq!(slots[1], value::TRUE);
    }

    #[test]
    fn compiled_module_initializers_run_once_through_the_abi() {
        test_init();
        exc::clear();
        MODULE_INIT_RUNS.store(0, std::sync::atomic::Ordering::SeqCst);
        let name = b"abi_test.module.body";
        let entry = counted_module_body as *const () as usize as *const u8;
        hydro_register_module_initializer(name.as_ptr(), name.len(), entry);
        assert_eq!(
            hydro_initialize_module(name.as_ptr(), name.len()),
            1,
            "the registered body runs once"
        );
        assert_eq!(
            hydro_initialize_module(name.as_ptr(), name.len()),
            0,
            "a second initialization is a no-op"
        );
        assert_eq!(
            MODULE_INIT_RUNS.load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // An unregistered name is a no-op, not an error.
        let unknown = b"abi_test.module.unknown";
        assert_eq!(hydro_initialize_module(unknown.as_ptr(), unknown.len()), 0);
        assert!(!exc::pending());

        // Invalid buffers raise TypeError instead of panicking.
        assert_eq!(hydro_initialize_module([0xff_u8].as_ptr(), 1), 0);
        assert_eq!(exc::pending_tag(), exc::TYPE_ERROR as i64);
        exc::clear();
        hydro_register_module_initializer([0xff_u8].as_ptr(), 1, entry);
        assert_eq!(exc::pending_tag(), exc::TYPE_ERROR as i64);
        exc::clear();
        hydro_register_module_initializer(name.as_ptr(), name.len(), std::ptr::null());
        assert_eq!(exc::pending_tag(), exc::TYPE_ERROR as i64);
        exc::clear();
    }

    #[test]
    fn constants_and_constructors() {
        test_init();
        assert_eq!(hydro_none(), 1);
        assert_eq!(hydro_false(), 9);
        assert_eq!(hydro_true(), 17);
        assert_eq!(hydro_bool(hydro_none()), hydro_false());
        assert_eq!(hydro_bool(hydro_int(0)), hydro_false());
        assert_eq!(hydro_bool(hydro_int(3)), hydro_true());
        assert_eq!(hydro_int(hydro_int(-4)), hydro_int(-4));

        let s = hydro_str_new(b"hi".as_ptr(), 2);
        assert_eq!(value::as_str(s), Some("hi"));
        assert_eq!(value::as_float(hydro_float_new(1.5)), Some(1.5));
    }

    #[test]
    fn bigint_literals_parse_through_the_abi() {
        test_init();
        let text = b"987654321098765432109876543210";
        let huge = hydro_bigint_from_str(text.as_ptr(), text.len());
        assert!(value::is_bigint(huge));
        assert_eq!(value::to_string(huge), "987654321098765432109876543210");
        assert_eq!(value::type_name(huge), "int");

        // Values inside the tagged range become immediates.
        assert_eq!(hydro_bigint_from_str(b"-42".as_ptr(), 3), hydro_int(-42));
        let min = b"-1152921504606846976";
        let tagged_min = hydro_bigint_from_str(min.as_ptr(), min.len());
        assert_eq!(value::as_integer(tagged_min), Some(value::MIN_INT));
        assert!(!value::is_bigint(tagged_min));

        // Malformed text raises ValueError through the pending exception.
        exc::init();
        assert_eq!(hydro_bigint_from_str(b"oops".as_ptr(), 4), value::NONE);
        assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(exc::pending_value()),
            "invalid literal for int() with base 10: 'oops'"
        );
    }

    #[test]
    fn argv_is_preserved_across_runtime_init() {
        crate::set_argv(
            "bench_hydro.py".to_string(),
            vec!["--help".to_string(), "--n=1".to_string()],
        );
        test_init();
        assert_eq!(
            crate::argv(),
            vec![
                "bench_hydro.py".to_string(),
                "--help".to_string(),
                "--n=1".to_string()
            ]
        );
        let argv = crate::modules::module_get_by_name("sys", "argv");
        let items = value::as_list(argv).expect("argv list");
        assert_eq!(items.len(), 3);
        assert_eq!(value::as_str(items[0]), Some("bench_hydro.py"));
        assert_eq!(value::as_str(items[1]), Some("--help"));
        assert_eq!(value::as_str(items[2]), Some("--n=1"));
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn operator_entry_points() {
        test_init();
        let two = hydro_int(2);
        let ten = hydro_int(10);
        let result = hydro_binop(ops::OP_POW, two, ten);
        assert_eq!(value::as_integer(result), Some(1024));

        let half = hydro_binop(ops::OP_DIV, hydro_int(1), two);
        assert_eq!(value::as_float(half), Some(0.5));

        assert_eq!(hydro_truthy(hydro_none()), 0);
        assert_eq!(hydro_truthy(hydro_str_new(b"x".as_ptr(), 1)), 1);
    }

    #[test]
    fn container_entry_points() {
        test_init();
        let items = [hydro_int(1), hydro_int(2)];
        let list = hydro_list_new(items.len(), items.as_ptr());
        assert_eq!(hydro_len(list), hydro_int(2));
        assert_eq!(hydro_subscript(list, hydro_int(-1)), hydro_int(2));
        assert_eq!(
            hydro_subscript_set(list, hydro_int(0), hydro_int(7)),
            hydro_none()
        );
        assert_eq!(hydro_subscript(list, hydro_int(0)), hydro_int(7));
        assert_eq!(hydro_exc_pending(), 0);

        let keys = [hydro_str_new(b"k".as_ptr(), 1)];
        let values = [hydro_int(9)];
        let dict = hydro_dict_new(1, keys.as_ptr(), values.as_ptr());
        assert_eq!(hydro_subscript(dict, keys[0]), hydro_int(9));
        assert_eq!(hydro_len(dict), hydro_int(1));
        assert_eq!(hydro_exc_pending(), 0);

        let iter = hydro_iter_new(list);
        let mut out = 0i64;
        assert_eq!(hydro_iter_next(iter, &mut out), 1);
        assert_eq!(out, hydro_int(7));
        assert_eq!(hydro_iter_next(iter, &mut out), 1);
        assert_eq!(out, hydro_int(2));
        assert_eq!(hydro_iter_next(iter, &mut out), 0);
        assert_eq!(hydro_exc_pending(), 0);

        assert_eq!(hydro_iter_next(hydro_int(1), &mut out), 0);
        assert_eq!(hydro_exc_pending(), 1);
        hydro_exc_clear();
    }

    #[test]
    fn list_set_internal_error_sentinel() {
        test_init();
        let items = [hydro_int(1), hydro_int(2)];
        let list = hydro_list_new(items.len(), items.as_ptr());
        assert_eq!(
            hydro_list_set(list, hydro_int(0), hydro_int(5)),
            value::NONE
        );
        assert_eq!(hydro_exc_pending(), 0);
        assert_eq!(hydro_subscript(list, hydro_int(0)), hydro_int(5));

        assert_eq!(hydro_list_set(list, hydro_int(9), hydro_int(3)), 2);
        assert_ne!(hydro_exc_pending(), 0);
        assert_eq!(hydro_exc_tag(), exc::INDEX_ERROR as i64);
        hydro_exc_clear();

        assert_eq!(
            hydro_subscript_set(list, hydro_int(9), hydro_int(3)),
            hydro_none()
        );
        assert_ne!(hydro_exc_pending(), 0);
        hydro_exc_clear();
    }

    #[test]
    fn tuple_entry_points() {
        test_init();
        let items = [hydro_int(1), hydro_int(2)];
        let t = hydro_tuple_new(items.len(), items.as_ptr());
        assert_eq!(value::type_name(t), "tuple");
        assert_eq!(hydro_len(t), hydro_int(2));
        assert_eq!(hydro_subscript(t, hydro_int(-1)), hydro_int(2));
        assert_eq!(
            value::to_string(hydro_slice(t, hydro_int(1), hydro_none(), hydro_none())),
            "(2,)"
        );

        let mut out = 0i64;
        let iter = hydro_iter_new(t);
        assert_eq!(hydro_iter_next(iter, &mut out), 1);
        assert_eq!(out, hydro_int(1));
        assert_eq!(hydro_iter_next(iter, &mut out), 1);
        assert_eq!(out, hydro_int(2));
        assert_eq!(hydro_iter_next(iter, &mut out), 0);

        assert_eq!(hydro_unpack(t, 2), hydro_none());
        assert_eq!(hydro_exc_pending(), 0);

        assert_eq!(hydro_unpack(t, 1), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "too many values to unpack (expected 1)"
        );
        hydro_exc_clear();

        // A `NULL` buffer never panics and yields the empty tuple.
        let empty = hydro_tuple_new(1, std::ptr::null());
        assert_eq!(value::to_string(empty), "()");
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn unpack_seq_entry_point() {
        test_init();

        // Lists, tuples, strings and bytes are returned unchanged.
        let list = make_list(&[1, 2, 3]);
        assert_eq!(hydro_unpack_seq(list, 3), list);
        assert_eq!(hydro_exc_pending(), 0);
        let tuple = hydro_tuple_new(2, [hydro_int(4), hydro_int(5)].as_ptr());
        assert_eq!(hydro_unpack_seq(tuple, 2), tuple);
        let text = hydro_str_new("ab".as_ptr(), 2);
        assert_eq!(hydro_unpack_seq(text, 2), text);
        assert_eq!(hydro_exc_pending(), 0);

        // An existing iterator is consumed into a fresh list.
        let iter = hydro_iter_new(list);
        let sequence = hydro_unpack_seq(iter, 3);
        assert_eq!(hydro_exc_pending(), 0);
        assert_eq!(list_ints(sequence), vec![1, 2, 3]);
        assert_eq!(hydro_subscript(sequence, hydro_int(1)), hydro_int(2));

        // Length mismatches use the unpacking ValueError wording.
        let iter = hydro_iter_new(make_list(&[1, 2]));
        assert_eq!(hydro_unpack_seq(iter, 3), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "not enough values to unpack (expected 3, got 2)"
        );
        hydro_exc_clear();

        let iter = hydro_iter_new(make_list(&[1, 2, 3]));
        assert_eq!(hydro_unpack_seq(iter, 1), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "too many values to unpack (expected 1)"
        );
        hydro_exc_clear();

        // Non-iterables keep the unpack-specific TypeError.
        assert_eq!(hydro_unpack_seq(hydro_int(1), 1), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "cannot unpack non-iterable int object"
        );
        hydro_exc_clear();
    }

    #[test]
    fn unpack_star_entry_point() {
        test_init();

        // `a, *rest, b = [1, 2, 3, 4]`: slot 1 is the fresh middle list.
        let list = make_list(&[1, 2, 3, 4]);
        let sequence = hydro_unpack_star(list, 1, 1);
        assert_eq!(hydro_exc_pending(), 0);
        let items = value::as_list(sequence).expect("fresh list");
        assert_eq!(items.len(), 3);
        assert_eq!(value::as_integer(items[0]), Some(1));
        assert_eq!(value::as_integer(items[2]), Some(4));
        let middle = value::as_list(items[1]).expect("middle list");
        assert_eq!(
            middle
                .iter()
                .map(|item| value::as_integer(*item).expect("integer item"))
                .collect::<Vec<i64>>(),
            vec![2, 3]
        );

        // A tuple source is copied, and the source is not mutated.
        let tuple = hydro_tuple_new(3, [hydro_int(1), hydro_int(2), hydro_int(3)].as_ptr());
        let starred = hydro_unpack_star(tuple, 0, 0);
        let items = value::as_list(starred).expect("fresh list");
        assert_eq!(items.len(), 1);
        assert_eq!(
            value::as_integer(value::as_list(items[0]).unwrap()[0]),
            Some(1)
        );
        assert_eq!(hydro_len(tuple), hydro_int(3));

        // Too few elements uses CPython's "at least" wording.
        let short = make_list(&[1]);
        assert_eq!(hydro_unpack_star(short, 1, 1), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "not enough values to unpack (expected at least 2, got 1)"
        );
        hydro_exc_clear();

        // Non-iterables keep the unpack-specific TypeError.
        assert_eq!(hydro_unpack_star(hydro_int(1), 0, 0), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "cannot unpack non-iterable int object"
        );
        hydro_exc_clear();

        // `tuple(iterable)` and `hasattr` entry points.
        assert_eq!(
            value::as_tuple(hydro_tuple_from(list)).map(|items| items.len()),
            Some(4)
        );
        let math = hydro_module_value(b"math".as_ptr(), 4);
        assert_eq!(hydro_hasattr(math, b"pi".as_ptr(), 2), hydro_true());
        assert_eq!(hydro_hasattr(math, b"tau".as_ptr(), 3), hydro_true());
        assert_eq!(hydro_hasattr(math, b"nope".as_ptr(), 4), hydro_false());
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn module_values_share_identity_and_extensions_keep_their_name() {
        test_init();

        // Every materialisation of a module value returns the same
        // `sys.modules` object, including a read through `sys.modules`.
        let first = hydro_module_value(b"math".as_ptr(), 4);
        let second = hydro_module_value(b"math".as_ptr(), 4);
        assert_eq!(first, second);
        assert_eq!(
            value::as_module(first).map(|module| module.name()),
            Some("math")
        );
        let modules = hydro_module_get(b"sys".as_ptr(), 3, b"modules".as_ptr(), 7);
        let key = hydro_str_new(b"math".as_ptr(), 4);
        assert_eq!(hydro_subscript(modules, key), first);

        // Extension module values are cached under their import name and keep
        // the shared-object path for attribute reads.
        let name = b"pkg._ext";
        let path = b"/tmp/_ext.abi3.so";
        let ext =
            hydro_extension_module_value(name.as_ptr(), name.len(), path.as_ptr(), path.len());
        let again =
            hydro_extension_module_value(name.as_ptr(), name.len(), path.as_ptr(), path.len());
        assert_eq!(ext, again);
        assert_eq!(hydro_exc_pending(), 0);
        let reported = hydro_getattr(ext, b"__name__".as_ptr(), 8);
        assert_eq!(value::as_str(reported), Some("pkg._ext"));
        assert_eq!(
            value::as_module(ext).and_then(|module| module.path()),
            Some("/tmp/_ext.abi3.so")
        );
    }

    fn make_list(items: &[i64]) -> i64 {
        let tagged: Vec<i64> = items.iter().map(|n| n << 3).collect();
        hydro_list_new(tagged.len(), tagged.as_ptr())
    }

    fn list_ints(v: i64) -> Vec<i64> {
        value::as_list(v)
            .expect("list value")
            .iter()
            .map(|item| value::as_integer(*item).expect("integer item"))
            .collect()
    }

    #[test]
    fn slice_entry_points() {
        test_init();

        let list = make_list(&[0, 1, 2, 3, 4]);
        assert_eq!(
            list_ints(hydro_slice(list, hydro_int(1), hydro_int(4), hydro_none())),
            vec![1, 2, 3]
        );
        assert_eq!(
            list_ints(hydro_slice(list, hydro_none(), hydro_none(), hydro_int(-1))),
            vec![4, 3, 2, 1, 0]
        );
        assert_eq!(
            list_ints(hydro_slice(list, hydro_none(), hydro_none(), hydro_int(2))),
            vec![0, 2, 4]
        );
        // Negative bounds.
        assert_eq!(
            list_ints(hydro_slice(
                list,
                hydro_int(-3),
                hydro_int(-1),
                hydro_none()
            )),
            vec![2, 3]
        );
        // Clamping on both sides.
        assert_eq!(
            list_ints(hydro_slice(
                list,
                hydro_int(-100),
                hydro_int(100),
                hydro_int(2)
            )),
            vec![0, 2, 4]
        );
        assert_eq!(
            list_ints(hydro_slice(
                list,
                hydro_int(100),
                hydro_none(),
                hydro_int(-2)
            )),
            vec![4, 2, 0]
        );
        // Empty results.
        assert!(list_ints(hydro_slice(list, hydro_int(10), hydro_none(), hydro_none())).is_empty());
        assert!(list_ints(hydro_slice(
            list,
            hydro_none(),
            hydro_int(-100),
            hydro_none()
        ))
        .is_empty());
        assert!(list_ints(hydro_slice(list, hydro_int(2), hydro_int(2), hydro_none())).is_empty());
        assert!(list_ints(hydro_slice(list, hydro_int(0), hydro_int(0), hydro_int(-1))).is_empty());
        // Booleans are integers.
        assert_eq!(
            list_ints(hydro_slice(list, hydro_true(), hydro_int(3), hydro_none())),
            vec![1, 2]
        );
        assert_eq!(hydro_exc_pending(), 0);

        // String slices use Unicode scalar indices.
        let text = "aé😀z";
        let s = hydro_str_new(text.as_ptr(), text.len());
        assert_eq!(
            value::as_str(hydro_slice(s, hydro_int(1), hydro_int(3), hydro_none())),
            Some("é😀")
        );
        assert_eq!(
            value::as_str(hydro_slice(s, hydro_none(), hydro_none(), hydro_int(-1))),
            Some("z😀éa")
        );
        assert_eq!(
            value::as_str(hydro_slice(s, hydro_none(), hydro_none(), hydro_int(2))),
            Some("a😀")
        );
        assert_eq!(
            value::as_str(hydro_slice(s, hydro_int(3), hydro_none(), hydro_none())),
            Some("z")
        );
        assert_eq!(
            value::as_str(hydro_slice(s, hydro_int(9), hydro_none(), hydro_none())),
            Some("")
        );
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn slice_results_are_independent() {
        test_init();

        let source = make_list(&[1, 2, 3]);
        let sliced = hydro_slice(source, hydro_none(), hydro_none(), hydro_none());
        assert_ne!(source, sliced);

        // Mutating the source must not affect the slice, and vice versa.
        hydro_subscript_set(source, hydro_int(0), hydro_int(9));
        assert_eq!(list_ints(sliced), vec![1, 2, 3]);
        hydro_subscript_set(sliced, hydro_int(1), hydro_int(8));
        assert_eq!(list_ints(source), vec![9, 2, 3]);
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn slice_errors() {
        test_init();
        let list = make_list(&[1, 2, 3]);

        assert_eq!(
            hydro_slice(list, hydro_none(), hydro_none(), hydro_int(0)),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "slice step cannot be zero"
        );
        hydro_exc_clear();

        assert_eq!(
            hydro_slice(list, hydro_float_new(1.0), hydro_none(), hydro_none()),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "slice indices must be integers or None or have an __index__ method"
        );
        hydro_exc_clear();

        let keys = [hydro_str_new(b"k".as_ptr(), 1)];
        let values = [hydro_int(1)];
        let dict = hydro_dict_new(1, keys.as_ptr(), values.as_ptr());
        assert_eq!(
            hydro_slice(dict, hydro_none(), hydro_none(), hydro_none()),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "unhashable type: 'slice'"
        );
        hydro_exc_clear();

        assert_eq!(
            hydro_slice(hydro_int(5), hydro_none(), hydro_none(), hydro_none()),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'int' object is not subscriptable"
        );
        hydro_exc_clear();
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn slice_assignment_entry_point() {
        test_init();

        let list = make_list(&[0, 1, 2, 3, 4]);
        // Same-length middle replacement. The ABI returns `None`.
        assert_eq!(
            hydro_slice_set(
                list,
                hydro_int(1),
                hydro_int(3),
                hydro_none(),
                make_list(&[9, 8])
            ),
            hydro_none()
        );
        assert_eq!(list_ints(list), vec![0, 9, 8, 3, 4]);
        // A longer right-hand side grows the list, a shorter one shrinks it.
        hydro_slice_set(
            list,
            hydro_int(1),
            hydro_int(2),
            hydro_none(),
            make_list(&[7, 6, 5]),
        );
        assert_eq!(list_ints(list), vec![0, 7, 6, 5, 8, 3, 4]);
        hydro_slice_set(
            list,
            hydro_int(1),
            hydro_int(4),
            hydro_none(),
            make_list(&[]),
        );
        assert_eq!(list_ints(list), vec![0, 8, 3, 4]);

        // Head, tail, empty (pure insertion) and full slices.
        hydro_slice_set(
            list,
            hydro_int(0),
            hydro_int(1),
            hydro_none(),
            make_list(&[1, 2]),
        );
        assert_eq!(list_ints(list), vec![1, 2, 8, 3, 4]);
        hydro_slice_set(
            list,
            hydro_int(3),
            hydro_none(),
            hydro_none(),
            make_list(&[9]),
        );
        assert_eq!(list_ints(list), vec![1, 2, 8, 9]);
        hydro_slice_set(
            list,
            hydro_int(2),
            hydro_int(2),
            hydro_none(),
            make_list(&[4, 5]),
        );
        assert_eq!(list_ints(list), vec![1, 2, 4, 5, 8, 9]);
        hydro_slice_set(
            list,
            hydro_none(),
            hydro_none(),
            hydro_none(),
            make_list(&[6]),
        );
        assert_eq!(list_ints(list), vec![6]);
        // A start past the end appends, and a backwards range inserts at
        // `start` (Python raises `stop` to `start` for a step of 1).
        hydro_slice_set(
            list,
            hydro_int(10),
            hydro_none(),
            hydro_none(),
            make_list(&[7, 8]),
        );
        assert_eq!(list_ints(list), vec![6, 7, 8]);
        hydro_slice_set(
            list,
            hydro_int(3),
            hydro_int(1),
            hydro_none(),
            make_list(&[9]),
        );
        assert_eq!(list_ints(list), vec![6, 7, 8, 9]);
        assert_eq!(hydro_exc_pending(), 0);

        // Negative bounds follow slice.indices.
        let negative = make_list(&[0, 1, 2, 3, 4]);
        hydro_slice_set(
            negative,
            hydro_int(-2),
            hydro_none(),
            hydro_none(),
            make_list(&[8, 9]),
        );
        assert_eq!(list_ints(negative), vec![0, 1, 2, 8, 9]);
        hydro_slice_set(
            negative,
            hydro_int(-100),
            hydro_int(2),
            hydro_none(),
            make_list(&[5]),
        );
        assert_eq!(list_ints(negative), vec![5, 2, 8, 9]);
        assert_eq!(hydro_exc_pending(), 0);

        // Extended slices assign position by position, in both directions.
        let extended = make_list(&[0, 1, 2, 3, 4]);
        hydro_slice_set(
            extended,
            hydro_none(),
            hydro_none(),
            hydro_int(2),
            make_list(&[7, 8, 9]),
        );
        assert_eq!(list_ints(extended), vec![7, 1, 8, 3, 9]);
        hydro_slice_set(
            extended,
            hydro_none(),
            hydro_none(),
            hydro_int(-1),
            make_list(&[10, 11, 12, 13, 14]),
        );
        assert_eq!(list_ints(extended), vec![14, 13, 12, 11, 10]);
        hydro_slice_set(
            extended,
            hydro_int(1),
            hydro_int(4),
            hydro_int(2),
            make_list(&[0, 1]),
        );
        assert_eq!(list_ints(extended), vec![14, 0, 12, 1, 10]);
        assert_eq!(hydro_exc_pending(), 0);

        // Any iterable is materialised: a string contributes characters and
        // an iterator is consumed.
        let mixed = make_list(&[0, 1, 2, 3, 4]);
        hydro_slice_set(
            mixed,
            hydro_int(1),
            hydro_int(2),
            hydro_none(),
            hydro_str_new(b"ab".as_ptr(), 2),
        );
        assert_eq!(value::repr(mixed), "[0, 'a', 'b', 2, 3, 4]");
        let iterator = hydro_iter_new(make_list(&[7, 8]));
        hydro_slice_set(mixed, hydro_int(0), hydro_int(1), hydro_none(), iterator);
        assert_eq!(value::repr(mixed), "[7, 8, 'a', 'b', 2, 3, 4]");
        assert_eq!(hydro_exc_pending(), 0);

        // A list assigned to one of its own slices is snapshotted first.
        let source = make_list(&[1, 2, 3]);
        hydro_slice_set(source, hydro_none(), hydro_none(), hydro_none(), source);
        assert_eq!(list_ints(source), vec![1, 2, 3]);
        hydro_slice_set(source, hydro_int(1), hydro_int(1), hydro_none(), source);
        assert_eq!(list_ints(source), vec![1, 1, 2, 3, 2, 3]);
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn slice_assignment_errors() {
        test_init();
        let list = make_list(&[0, 1, 2, 3]);

        // An extended slice needs exactly as many values as positions, and a
        // mismatch leaves the list unchanged.
        assert_eq!(
            hydro_slice_set(
                list,
                hydro_none(),
                hydro_none(),
                hydro_int(2),
                make_list(&[1])
            ),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "attempt to assign sequence of size 1 to extended slice of size 2"
        );
        hydro_exc_clear();
        assert_eq!(list_ints(list), vec![0, 1, 2, 3]);

        // Bound errors match slicing.
        hydro_slice_set(
            list,
            hydro_none(),
            hydro_none(),
            hydro_int(0),
            make_list(&[1]),
        );
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "slice step cannot be zero"
        );
        hydro_exc_clear();
        hydro_slice_set(
            list,
            hydro_float_new(1.0),
            hydro_none(),
            hydro_none(),
            make_list(&[1]),
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "slice indices must be integers or None or have an __index__ method"
        );
        hydro_exc_clear();

        // Strings, bytes and tuples are immutable.
        let empty_tuple = hydro_tuple_new(0, std::ptr::null());
        for immutable in [
            hydro_str_new(b"abc".as_ptr(), 3),
            hydro_bytes_new(b"abc".as_ptr(), 3),
            empty_tuple,
        ] {
            hydro_slice_set(
                immutable,
                hydro_none(),
                hydro_none(),
                hydro_none(),
                make_list(&[1]),
            );
            assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
            assert!(
                value::to_string(hydro_exc_value())
                    .ends_with("object does not support item assignment"),
                "{}",
                value::to_string(hydro_exc_value())
            );
            hydro_exc_clear();
        }

        // A dict slice assignment reports the unhashable slice key.
        let dict = hydro_dict_new(0, std::ptr::null(), std::ptr::null());
        hydro_slice_set(
            dict,
            hydro_none(),
            hydro_none(),
            hydro_none(),
            make_list(&[1]),
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "unhashable type: 'slice'"
        );
        hydro_exc_clear();

        // The right-hand side must be iterable; CPython uses the same wording
        // for simple and extended slices.
        hydro_slice_set(list, hydro_none(), hydro_none(), hydro_none(), hydro_int(5));
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "must assign iterable to extended slice"
        );
        hydro_exc_clear();
        hydro_slice_set(list, hydro_none(), hydro_none(), hydro_int(2), hydro_int(5));
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "must assign iterable to extended slice"
        );
        hydro_exc_clear();
        assert_eq!(list_ints(list), vec![0, 1, 2, 3]);
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn gc_entry_points() {
        test_init();
        assert_eq!(hydro_gc_objects(), 0);

        let s = hydro_str_new(b"gc".as_ptr(), 2);
        let f = hydro_float_new(1.0);
        // At least the most recent allocation is live. Conservative
        // scanning may keep older garbage, so no exact count.
        assert!(hydro_gc_objects() >= 1);

        let before = hydro_gc_objects();
        let freed = hydro_gc_collect();
        assert!(freed >= 0 && freed <= before);
        // `s` and `f` are used after the forced collection, so they are
        // roots and must have survived.
        assert_eq!(value::as_str(s), Some("gc"));
        assert_eq!(value::as_float(f), Some(1.0));
        assert!(hydro_gc_objects() >= 2);

        test_init();
        assert_eq!(hydro_gc_objects(), 0);
    }

    #[test]
    fn set_entry_points() {
        test_init();
        let items = [hydro_int(1), hydro_int(2), hydro_int(2), hydro_int(3)];
        let s = hydro_set_new(items.len(), items.as_ptr());
        assert_eq!(value::type_name(s), "set");
        assert_eq!(hydro_len(s), hydro_int(3));
        assert_eq!(hydro_binop(ops::OP_IN, hydro_int(2), s), hydro_true());
        assert_eq!(hydro_binop(ops::OP_NOT_IN, hydro_int(9), s), hydro_true());

        // set(iterable) from list, string and dict.
        let list = make_list(&[3, 1, 3, 2]);
        let from_list = hydro_set_from(list);
        assert_eq!(value::as_set(from_list).map(|i| i.len()), Some(3));

        let text = "aba";
        let from_str = hydro_set_from(hydro_str_new(text.as_ptr(), text.len()));
        assert_eq!(value::as_set(from_str).map(|i| i.len()), Some(2));

        let keys = [
            hydro_str_new(b"k".as_ptr(), 1),
            hydro_str_new(b"j".as_ptr(), 1),
        ];
        let values = [hydro_int(1), hydro_int(2)];
        let dict = hydro_dict_new(2, keys.as_ptr(), values.as_ptr());
        let from_dict = hydro_set_from(dict);
        let from_dict = value::as_set(from_dict).expect("set");
        assert_eq!(from_dict.len(), 2);

        // Any iterable is consumed through the iterator protocol.
        let from_range = hydro_set_from(hydro_range_new(hydro_int(0), hydro_int(5), hydro_int(2)));
        assert_eq!(value::as_set(from_range).map(|items| items.len()), Some(3));

        assert_eq!(hydro_set_from(hydro_int(3)), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'int' object is not iterable"
        );
        hydro_exc_clear();
    }

    #[test]
    fn gc_traces_set_elements() {
        test_init();
        let alpha = hydro_str_new(b"alpha".as_ptr(), 5);
        let beta = hydro_str_new(b"beta".as_ptr(), 4);
        let items = [alpha, beta];
        let s = hydro_set_new(items.len(), items.as_ptr());
        assert_eq!(value::as_set(s).map(|i| i.len()), Some(2));

        // Allocate unrelated garbage so the collector has sweeping work
        // while the set (and its string elements) are live.
        for _ in 0..64 {
            let _ = hydro_str_new(b"garbage".as_ptr(), 7);
        }
        hydro_gc_collect();

        let elements = value::as_set(s).expect("set survived collection");
        assert_eq!(elements.len(), 2);
        assert_eq!(value::as_str(elements[0]), Some("alpha"));
        assert_eq!(value::as_str(elements[1]), Some("beta"));
        assert_eq!(value::as_str(alpha), Some("alpha"));
        assert_eq!(value::as_str(beta), Some("beta"));
    }

    #[test]
    fn builtins_entry_points() {
        test_init();
        let r = hydro_range_new(hydro_int(0), hydro_int(5), hydro_int(1));
        assert_eq!(value::type_name(r), "range");
        assert_eq!(value::to_string(r), "range(0, 5)");
        assert_eq!(hydro_len(r), hydro_int(5));

        let mut out = 0i64;
        let iter = hydro_iter_new(r);
        for expected in [0, 1, 2, 3, 4] {
            assert_eq!(hydro_iter_next(iter, &mut out), 1);
            assert_eq!(out, hydro_int(expected));
        }
        assert_eq!(hydro_iter_next(iter, &mut out), 0);
        assert_eq!(hydro_exc_pending(), 0);

        assert_eq!(value::to_string(hydro_list_from(r)), "[0, 1, 2, 3, 4]");
        assert_eq!(hydro_sum(r, hydro_int(0)), hydro_int(10));
        assert_eq!(hydro_sum(r, hydro_int(100)), hydro_int(110));

        // Range indexing and slicing follow CPython.
        assert_eq!(hydro_subscript(r, hydro_int(-1)), hydro_int(4));
        assert_eq!(hydro_subscript(r, hydro_int(5)), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::INDEX_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(
            value::to_string(hydro_slice(r, hydro_none(), hydro_none(), hydro_int(-1))),
            "range(4, -1, -1)"
        );
        assert_eq!(hydro_exc_pending(), 0);

        let source = make_list(&[1, 2]);
        let enumerated = hydro_enumerate(source, hydro_int(10));
        assert_eq!(
            value::to_string(hydro_list_from(enumerated)),
            "[(10, 1), (11, 2)]"
        );

        let right = make_list(&[3, 4]);
        let sources = [source, right];
        let zipped = hydro_zip(sources.len(), sources.as_ptr());
        assert_eq!(
            value::to_string(hydro_list_from(zipped)),
            "[(1, 3), (2, 4)]"
        );
        assert_eq!(hydro_exc_pending(), 0);

        let key = hydro_str_new(b"a".as_ptr(), 1);
        let pair1 = hydro_tuple_new(2, [key, hydro_int(1)].as_ptr());
        let pair2 = hydro_tuple_new(2, [hydro_int(2), value::str_from_bytes(b"b")].as_ptr());
        let pair_items = [pair1, pair2];
        let pair_list = hydro_list_new(pair_items.len(), pair_items.as_ptr());
        assert_eq!(
            value::to_string(hydro_dict_from(pair_list)),
            "{'a': 1, 2: 'b'}"
        );
        assert_eq!(hydro_exc_pending(), 0);

        assert_eq!(
            hydro_range_new(hydro_int(0), hydro_int(5), hydro_int(0)),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "range() arg 3 must not be zero"
        );
        hydro_exc_clear();

        assert_eq!(hydro_list_from(hydro_int(1)), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(hydro_dict_from(hydro_int(1)), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
    }

    #[test]
    fn all_and_dict_merge_entry_points() {
        test_init();
        assert_eq!(hydro_all(make_list(&[1, 2])), hydro_true());
        assert_eq!(hydro_all(make_list(&[1, 0])), hydro_false());
        assert_eq!(hydro_all(make_list(&[])), hydro_true());
        assert_eq!(hydro_exc_pending(), 0);

        assert_eq!(hydro_all(hydro_int(1)), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();

        let left_keys = [hydro_str_new(b"a".as_ptr(), 1)];
        let left_values = [hydro_int(1)];
        let left = hydro_dict_new(1, left_keys.as_ptr(), left_values.as_ptr());
        let right_keys = [
            hydro_str_new(b"a".as_ptr(), 1),
            hydro_str_new(b"b".as_ptr(), 1),
        ];
        let right_values = [hydro_int(2), hydro_int(3)];
        let right = hydro_dict_new(2, right_keys.as_ptr(), right_values.as_ptr());
        let merged = hydro_dict_merge(left, right);
        assert_eq!(value::to_string(merged), "{'a': 2, 'b': 3}");
        assert_eq!(value::to_string(left), "{'a': 1}");
        assert_eq!(hydro_exc_pending(), 0);

        assert_eq!(hydro_dict_merge(hydro_int(1), right), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
    }

    #[test]
    fn starred_method_entry_point() {
        test_init();
        let receiver = value::str_from_bytes(b"a-a");
        let args = [value::str_from_bytes(b"a"), value::str_from_bytes(b"b")];
        let star = hydro_tuple_new(args.len(), args.as_ptr());
        let replaced =
            hydro_method_star(receiver, b"replace".as_ptr(), 7, star, 0, std::ptr::null());
        assert_eq!(value::to_string(replaced), "b-b");
        assert_eq!(hydro_exc_pending(), 0);

        // Keyword pairs are bound after the flattened positional arguments.
        let star_args = [value::str_from_bytes(b"a"), value::str_from_bytes(b"b")];
        let star = hydro_list_new(star_args.len(), star_args.as_ptr());
        let keyword_name = value::str_from_bytes(b"count");
        let kw = [keyword_name, hydro_int(1)];
        let replaced = hydro_method_star(receiver, b"replace".as_ptr(), 7, star, 1, kw.as_ptr());
        assert_eq!(value::to_string(replaced), "b-a");
        assert_eq!(hydro_exc_pending(), 0);

        assert_eq!(
            hydro_method_star(
                receiver,
                b"replace".as_ptr(),
                7,
                hydro_int(1),
                0,
                std::ptr::null(),
            ),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
    }

    #[test]
    fn builtins_survive_gc() {
        test_init();
        let r = hydro_range_new(hydro_int(0), hydro_int(4), hydro_int(1));
        let listed = hydro_list_from(r);
        let summed = hydro_sum(r, hydro_int(0));
        let source_items = [hydro_str_new(b"a".as_ptr(), 1)];
        let source = hydro_list_new(source_items.len(), source_items.as_ptr());
        let enumerated = hydro_enumerate(source, hydro_int(0));
        let sources = [source];
        let zipped = hydro_zip(1, sources.as_ptr());

        for _ in 0..64 {
            let _ = hydro_str_new(b"garbage".as_ptr(), 7);
        }
        hydro_gc_collect();

        assert_eq!(value::to_string(listed), "[0, 1, 2, 3]");
        assert_eq!(summed, hydro_int(6));
        assert_eq!(value::to_string(hydro_list_from(enumerated)), "[(0, 'a')]");
        assert_eq!(value::to_string(hydro_list_from(zipped)), "[('a',)]");
        assert_eq!(hydro_exc_pending(), 0);
    }

    // First-class functions

    extern "C" fn add_wrapper(argv: *const i64) -> i64 {
        // SAFETY: the caller guarantees two readable arguments.
        let args = unsafe { std::slice::from_raw_parts(argv, 2) };
        hydro_binop(ops::OP_ADD, args[0], args[1])
    }

    extern "C" fn double_wrapper(argv: *const i64) -> i64 {
        // SAFETY: `map` always passes exactly one argument.
        let arg = unsafe { *argv };
        hydro_binop(ops::OP_MUL, arg, hydro_int(2))
    }

    extern "C" fn is_even_wrapper(argv: *const i64) -> i64 {
        // SAFETY: `filter` always passes exactly one argument.
        let arg = unsafe { *argv };
        let remainder = hydro_binop(ops::OP_MOD, arg, hydro_int(2));
        hydro_binop(ops::OP_EQ, remainder, hydro_int(0))
    }

    extern "C" fn zero_wrapper(_argv: *const i64) -> i64 {
        hydro_int(42)
    }

    extern "C" fn fail_wrapper(_argv: *const i64) -> i64 {
        hydro_raise_msg(exc::TYPE_ERROR, b"boom".as_ptr(), 4)
    }

    fn function(wrapper: extern "C" fn(*const i64) -> i64, arity: usize, name: &str) -> i64 {
        hydro_function_new(wrapper as *const u8, arity, name.as_ptr(), name.len(), 0)
    }

    /// Drains an iterator into the string forms of its items, like
    /// `value::to_string` on the list the old eager `filter` returned.
    fn collect_iter(iter: i64) -> Vec<String> {
        let mut out = Vec::new();
        let mut item = 0i64;
        while hydro_iter_next(iter, &mut item) == 1 {
            out.push(value::to_string(item));
        }
        assert_eq!(hydro_exc_pending(), 0);
        out
    }

    #[test]
    fn function_values_and_indirect_calls() {
        test_init();
        let add = function(add_wrapper, 2, "add");
        assert_eq!(value::type_name(add), "function");
        assert!(value::truthy(add));
        assert_eq!(value::to_string(add), "<function add>");
        assert_eq!(value::repr(add), "<function add>");

        let args = [hydro_int(2), hydro_int(3)];
        assert_eq!(hydro_call(add, 2, args.as_ptr()), hydro_int(5));
        assert_eq!(hydro_exc_pending(), 0);

        // A zero-argument call passes `NULL` to the wrapper.
        let zero = hydro_function_new(zero_wrapper as *const u8, 0, b"zero".as_ptr(), 4, 0);
        assert_eq!(hydro_call(zero, 0, std::ptr::null()), hydro_int(42));
        assert_eq!(hydro_exc_pending(), 0);

        // Missing name buffers fall back to `<function>`.
        let unnamed = hydro_function_new(add_wrapper as *const u8, 2, std::ptr::null(), 0, 0);
        assert_eq!(value::to_string(unnamed), "<function <function>>");

        // Functions are ordinary heap values in containers.
        let suite = hydro_list_new(2, [add, zero].as_ptr());
        assert_eq!(
            value::type_name(hydro_subscript(suite, hydro_int(1))),
            "function"
        );
        assert_eq!(
            hydro_call(hydro_subscript(suite, hydro_int(0)), 2, args.as_ptr()),
            hydro_int(5)
        );
        assert_eq!(hydro_len(suite), hydro_int(2));
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn function_call_errors() {
        test_init();
        let add = function(add_wrapper, 2, "add");
        let args = [hydro_int(1)];

        assert_eq!(hydro_call(add, 1, args.as_ptr()), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "function takes 2 arguments (1 given)"
        );
        hydro_exc_clear();

        assert_eq!(hydro_call(add, 2, std::ptr::null()), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();

        assert_eq!(hydro_call(hydro_int(7), 0, std::ptr::null()), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'int' object is not callable"
        );
        hydro_exc_clear();

        assert_eq!(hydro_call(hydro_none(), 0, std::ptr::null()), hydro_none());
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'NoneType' object is not callable"
        );
        hydro_exc_clear();

        // A null wrapper is rejected at construction.
        assert_eq!(
            hydro_function_new(std::ptr::null(), 0, b"bad".as_ptr(), 3, 0),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::RUNTIME_ERROR as i64);
        hydro_exc_clear();

        // Function values reject the existing container operations.
        assert_eq!(hydro_len(add), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "object of type 'function' has no len()"
        );
        hydro_exc_clear();

        assert_eq!(hydro_subscript(add, hydro_int(0)), hydro_none());
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'function' object is not subscriptable"
        );
        hydro_exc_clear();

        assert_eq!(
            hydro_slice(add, hydro_none(), hydro_none(), hydro_none()),
            hydro_none()
        );
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'function' object is not subscriptable"
        );
        hydro_exc_clear();
    }

    #[test]
    fn function_set_module_stamps_the_defining_module() {
        test_init();
        let func = function(zero_wrapper, 0, "nested");
        // The test holds the only Rust-side reference; root it across the
        // allocations below.
        crate::heap::add_global_root(func);
        // A function never bound in any namespace still answers
        // `__module__` once codegen stamps it.
        let module = b"__main__";
        assert_eq!(
            hydro_function_set_module(func, module.as_ptr(), module.len()),
            func
        );
        assert!(!exc::pending());
        assert_eq!(
            value::function_module(func).and_then(value::as_str),
            Some("__main__")
        );
        // The owner resolution `__globals__` uses now succeeds without any
        // binding for this value in the module namespace, and lands on the
        // same live mapping `globals()` returns for that module.
        assert_eq!(
            methods::function_owner_module(func).as_deref(),
            Some("__main__")
        );
        assert_eq!(
            methods::function_globals(func),
            Some(modules::module_dict("__main__"))
        );

        // Invalid input reports `None` and never raises: a missing buffer and
        // a non-function value both leave the pending-exception state clear.
        assert_eq!(
            hydro_function_set_module(func, std::ptr::null(), 0),
            value::NONE
        );
        assert_eq!(
            hydro_function_set_module(hydro_none(), module.as_ptr(), module.len()),
            value::NONE
        );
        assert!(!exc::pending());
        assert_eq!(
            value::function_module(func).and_then(value::as_str),
            Some("__main__")
        );
    }

    #[test]
    fn map_and_filter_values() {
        test_init();
        let double = function(double_wrapper, 1, "<lambda>");
        let even = function(is_even_wrapper, 1, "<lambda>");
        let r5 = hydro_range_new(hydro_int(0), hydro_int(5), hydro_int(1));
        let r8 = hydro_range_new(
            hydro_int(0),
            value::encode_int(8).expect("tagged 8"),
            hydro_int(1),
        );

        assert_eq!(
            value::to_string(hydro_list_from(hydro_map(double, r5))),
            "[0, 2, 4, 6, 8]"
        );
        // `filter` is lazy: its result is an iterator, not a materialised list.
        assert_eq!(collect_iter(hydro_filter(even, r8)), ["0", "2", "4", "6"]);
        assert_eq!(hydro_exc_pending(), 0);

        // filter(None, ...) uses item truthiness.
        let zero = hydro_int(0);
        let one = hydro_int(1);
        let empty_string = hydro_str_new(b"".as_ptr(), 0);
        let x = hydro_str_new(b"x".as_ptr(), 1);
        let empty_list = hydro_list_new(0, std::ptr::null());
        let one_list = hydro_list_new(1, [one].as_ptr());
        let source = hydro_list_new(
            6,
            [zero, one, empty_string, x, empty_list, one_list].as_ptr(),
        );
        let filtered = hydro_filter(hydro_none(), source);
        assert_eq!(collect_iter(filtered), ["1", "x", "[1]"]);
        assert_eq!(hydro_exc_pending(), 0);

        // map accepts any iterable, e.g. a list.
        let listed = hydro_map(
            double,
            hydro_list_new(3, [hydro_int(1), hydro_int(2), hydro_int(3)].as_ptr()),
        );
        assert_eq!(value::to_string(hydro_list_from(listed)), "[2, 4, 6]");
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn map_and_filter_errors() {
        test_init();
        let source = make_list(&[1, 2, 3]);
        let double = function(double_wrapper, 1, "<lambda>");

        // A non-callable function constructs the lazy iterator (CPython defers
        // the callability check to the first `next`).
        let mapped = hydro_map(hydro_int(1), source);
        assert_eq!(hydro_exc_pending(), 0);
        let _ = hydro_list_from(mapped);
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'int' object is not callable"
        );
        hydro_exc_clear();

        let filtered = hydro_filter(hydro_int(1), source);
        assert_eq!(hydro_exc_pending(), 0);
        let _ = hydro_list_from(filtered);
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'int' object is not callable"
        );
        hydro_exc_clear();

        assert_eq!(hydro_map(double, hydro_int(3)), hydro_none());
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'int' object is not iterable"
        );
        hydro_exc_clear();

        assert_eq!(hydro_filter(double, hydro_int(3)), hydro_none());
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "'int' object is not iterable"
        );
        hydro_exc_clear();

        // Arity mismatches surface through the callback path when the lazy
        // iterator is consumed.
        let binary = function(add_wrapper, 2, "add");
        let mapped = hydro_map(binary, source);
        let _ = hydro_list_from(mapped);
        assert_eq!(hydro_exc_pending(), 1);
        assert_eq!(
            value::to_string(hydro_exc_value()),
            "function takes 2 arguments (1 given)"
        );
        hydro_exc_clear();
    }

    #[test]
    fn variadic_map_consumes_all_iterables() {
        test_init();
        let add = function(add_wrapper, 2, "add");
        let left = make_list(&[1, 2]);
        let right = make_list(&[10, 20]);
        let arguments = [add, left, right];
        let mapped = hydro_map_many(arguments.len() as u64, arguments.as_ptr());
        assert_eq!(value::to_string(hydro_list_from(mapped)), "[11, 22]");
        assert_eq!(hydro_exc_pending(), 0);

        // A short source stops the result at its own length, like `map`.
        let short = make_list(&[5]);
        let arguments = [add, left, short];
        let mapped = hydro_map_many(arguments.len() as u64, arguments.as_ptr());
        assert_eq!(value::to_string(hydro_list_from(mapped)), "[6]");
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn function_exceptions_propagate() {
        test_init();
        let fail = function(fail_wrapper, 1, "fail");
        let source = make_list(&[1, 2]);

        assert_eq!(hydro_call(fail, 1, [hydro_int(1)].as_ptr()), hydro_none());
        assert_eq!(hydro_exc_pending(), 1);
        assert_eq!(value::to_string(hydro_exc_value()), "boom");
        hydro_exc_clear();

        let mapped = hydro_map(fail, source);
        let _ = hydro_list_from(mapped);
        assert_eq!(hydro_exc_pending(), 1);
        assert_eq!(value::to_string(hydro_exc_value()), "boom");
        hydro_exc_clear();

        // `filter` is lazy: the predicate's exception surfaces on iteration.
        let filtered = hydro_filter(fail, source);
        assert_eq!(hydro_exc_pending(), 0);
        let mut out = 0i64;
        assert_eq!(hydro_iter_next(filtered, &mut out), 0);
        assert_eq!(hydro_exc_pending(), 1);
        assert_eq!(value::to_string(hydro_exc_value()), "boom");
        hydro_exc_clear();
    }

    #[test]
    fn functions_survive_gc() {
        test_init();
        let add = function(add_wrapper, 2, "add");
        let double = function(double_wrapper, 1, "<lambda>");

        // Function values inside a list and a dict, plus the wrappers
        // themselves allocated as garbage, exercise the collector.
        let items = [add, double];
        let funcs = hydro_list_new(items.len(), items.as_ptr());
        let keys = [hydro_str_new(b"add".as_ptr(), 3)];
        let values = [add];
        let table = hydro_dict_new(1, keys.as_ptr(), values.as_ptr());

        for _ in 0..256 {
            let _ = function(double_wrapper, 1, "garbage");
        }
        hydro_gc_collect();

        let first = hydro_subscript(funcs, hydro_int(0));
        assert_eq!(value::type_name(first), "function");
        assert_eq!(
            hydro_call(first, 2, [hydro_int(20), hydro_int(30)].as_ptr()),
            hydro_int(50)
        );
        let second = hydro_subscript(funcs, hydro_int(1));
        assert_eq!(
            value::to_string(hydro_list_from(hydro_map(
                second,
                hydro_range_new(hydro_int(0), hydro_int(3), hydro_int(1))
            ))),
            "[0, 2, 4]"
        );
        assert_eq!(
            value::type_name(hydro_subscript(table, keys[0])),
            "function"
        );

        // Iteration yields the function values unchanged.
        let mut out = 0i64;
        let iter = hydro_iter_new(funcs);
        assert_eq!(hydro_iter_next(iter, &mut out), 1);
        assert_eq!(value::type_name(out), "function");
        assert_eq!(hydro_iter_next(iter, &mut out), 1);
        assert_eq!(value::type_name(out), "function");
        assert_eq!(hydro_iter_next(iter, &mut out), 0);
        assert_eq!(hydro_exc_pending(), 0);
    }

    #[test]
    fn exception_entry_points() {
        test_init();
        assert_eq!(hydro_exc_pending(), 0);
        assert_eq!(hydro_exc_tag(), -1);

        let msg = hydro_str_new(b"boom".as_ptr(), 4);
        assert_eq!(hydro_raise(exc::VALUE_ERROR, msg), hydro_none());
        assert_eq!(hydro_exc_pending(), 1);
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(value::to_string(hydro_exc_value()), "boom");
        assert_eq!(hydro_exc_clear(), 0);
        assert_eq!(hydro_exc_pending(), 0);

        hydro_raise_msg(exc::ZERO_DIVISION_ERROR, b"custom".as_ptr(), 6);
        assert_eq!(value::to_string(hydro_exc_value()), "custom");

        hydro_set_file(b"test.py".as_ptr(), 7);
        hydro_set_line(7);
        hydro_frame_enter(b"main".as_ptr(), 4);
        hydro_raise(exc::ZERO_DIVISION_ERROR, hydro_none());
        assert_eq!(value::to_string(hydro_exc_value()), "division by zero");
        let data = value::exception_data(hydro_exc_value()).expect("exception");
        assert_eq!(data.file, "test.py");
        assert_eq!(data.line, 7);
        assert_eq!(data.frame, "main");

        // Hierarchy dispatch: Exception catches normal exceptions but not
        // KeyboardInterrupt; BaseException catches everything.
        assert_eq!(hydro_exc_matches(exc::EXCEPTION), 1);
        assert_eq!(hydro_exc_matches(exc::BASE_EXCEPTION), 1);
        assert_eq!(hydro_exc_matches(exc::ZERO_DIVISION_ERROR), 1);
        assert_eq!(hydro_exc_matches(exc::VALUE_ERROR), 0);
        hydro_raise(exc::KEYBOARD_INTERRUPT, hydro_none());
        assert_eq!(hydro_exc_matches(exc::EXCEPTION), 0);
        assert_eq!(hydro_exc_matches(exc::BASE_EXCEPTION), 1);

        // `raise RuntimeError(custom=?) from cause`: the new pending
        // exception keeps the previous one as its explicit cause.
        hydro_raise_msg(exc::ZERO_DIVISION_ERROR, b"custom".as_ptr(), 6);
        let cause = hydro_exc_value();
        assert_eq!(
            hydro_raise_from(exc::RUNTIME_ERROR, hydro_none(), cause),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::RUNTIME_ERROR as i64);
        let chained = value::exception_data(hydro_exc_value()).expect("exception");
        assert_eq!(chained.cause, Some(cause));

        // `from None` stores no cause.
        assert_eq!(
            hydro_raise_value_from(hydro_exc_value(), hydro_none()),
            hydro_none()
        );
        let suppressed = value::exception_data(hydro_exc_value()).expect("exception");
        assert_eq!(suppressed.cause, None);

        assert_eq!(hydro_exc_clear(), 0);
        assert_eq!(hydro_exc_matches(exc::BASE_EXCEPTION), 0);

        hydro_raise(exc::ZERO_DIVISION_ERROR, hydro_none());
        assert_eq!(hydro_uncaught(), 1);
        assert_eq!(hydro_exc_pending(), 0);
        assert_eq!(hydro_uncaught(), 0);
    }

    /// Classifies the values the projection services dispatch on.
    #[test]
    fn hna_type_tag_classifies_the_projection_surface() {
        test_init();
        assert_eq!(hydro_type_tag(hydro_none()), HYDRO_TYPE_NONE);
        assert_eq!(hydro_type_tag(hydro_true()), HYDRO_TYPE_BOOL);
        assert_eq!(hydro_type_tag(hydro_false()), HYDRO_TYPE_BOOL);
        assert_eq!(hydro_type_tag(hydro_int(7)), HYDRO_TYPE_INT);
        assert_eq!(
            hydro_type_tag(hydro_bigint_from_str(
                b"123456789012345678901234567890".as_ptr(),
                30
            )),
            HYDRO_TYPE_INT
        );
        assert_eq!(hydro_type_tag(hydro_float_new(1.5)), HYDRO_TYPE_FLOAT);
        assert_eq!(
            hydro_type_tag(hydro_str_new(b"abc".as_ptr(), 3)),
            HYDRO_TYPE_STR
        );
        assert_eq!(
            hydro_type_tag(hydro_bytes_new(b"abc".as_ptr(), 3)),
            HYDRO_TYPE_BYTES
        );
        assert_eq!(
            hydro_type_tag(hydro_bytearray_new(b"abc".as_ptr(), 3)),
            HYDRO_TYPE_BYTES
        );
        assert_eq!(
            hydro_type_tag(hydro_list_new(0, std::ptr::null())),
            HYDRO_TYPE_LIST
        );
        assert_eq!(
            hydro_type_tag(hydro_tuple_new(0, std::ptr::null())),
            HYDRO_TYPE_TUPLE
        );
        assert_eq!(
            hydro_type_tag(hydro_dict_new(0, std::ptr::null(), std::ptr::null())),
            HYDRO_TYPE_DICT
        );
        assert_eq!(
            hydro_type_tag(hydro_range_new(hydro_int(0), hydro_int(3), hydro_int(1))),
            HYDRO_TYPE_OTHER
        );
        assert_eq!(hydro_exc_pending(), 0);
    }

    /// `bool`/`int` acceptance, output writes and the error classes.
    #[test]
    fn hna_int_and_float_projections_validate_their_inputs() {
        test_init();
        let mut out = 0i64;
        assert_eq!(hydro_int_value(hydro_int(42), &mut out), 1);
        assert_eq!(out, 42);
        assert_eq!(hydro_int_value(hydro_true(), &mut out), 1);
        assert_eq!(out, 1);
        assert_eq!(hydro_int_value(hydro_false(), &mut out), 1);
        assert_eq!(out, 0);

        // A heap BigInt that fits is accepted; one that does not is an
        // OverflowError rather than a wrapped value.
        let big = hydro_bigint_from_str(b"9223372036854775808".as_ptr(), 19);
        assert_eq!(hydro_int_value(big, &mut out), 0);
        assert_eq!(hydro_exc_tag(), exc::OVERFLOW_ERROR as i64);
        hydro_exc_clear();

        assert_eq!(
            hydro_int_value(hydro_str_new(b"x".as_ptr(), 1), &mut out),
            0
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(hydro_int_value(hydro_int(1), std::ptr::null_mut()), 0);
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();

        let mut float = 0.0f64;
        assert_eq!(hydro_float_value(hydro_int(5), &mut float), 1);
        assert_eq!(float, 5.0);
        assert_eq!(hydro_float_value(hydro_true(), &mut float), 1);
        assert_eq!(float, 1.0);
        assert_eq!(hydro_float_value(hydro_float_new(2.5), &mut float), 1);
        assert_eq!(float, 2.5);
        assert_eq!(hydro_float_value(hydro_none(), &mut float), 0);
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(hydro_exc_pending(), 0);
    }

    /// Truthiness never fails for a valid value.
    #[test]
    fn hna_bool_projection_uses_python_truthiness() {
        test_init();
        let mut out = -1i32;
        assert_eq!(hydro_bool_value(hydro_none(), &mut out), 1);
        assert_eq!(out, 0);
        assert_eq!(hydro_bool_value(hydro_int(0), &mut out), 1);
        assert_eq!(out, 0);
        assert_eq!(
            hydro_bool_value(hydro_str_new(b"".as_ptr(), 0), &mut out),
            1
        );
        assert_eq!(out, 0);
        assert_eq!(
            hydro_bool_value(hydro_str_new(b"x".as_ptr(), 1), &mut out),
            1
        );
        assert_eq!(out, 1);
        assert_eq!(
            hydro_bool_value(hydro_list_new(0, std::ptr::null()), &mut out),
            1
        );
        assert_eq!(out, 0);
        assert_eq!(hydro_exc_pending(), 0);
    }

    /// Exact `str`/`bytes` copying with the needed-length protocol.
    #[test]
    fn hna_str_and_bytes_copies_are_exact() {
        test_init();
        let text = hydro_str_new(b"hello".as_ptr(), 5);
        let mut needed = u64::MAX;
        let mut buffer = [0u8; 8];
        assert_eq!(
            hydro_str_copy(text, buffer.as_mut_ptr(), buffer.len() as u64, &mut needed),
            1
        );
        assert_eq!(needed, 5);
        assert_eq!(&buffer[..5], b"hello");

        // A short buffer reports the required length without writing.
        buffer = [0xAA; 8];
        assert_eq!(hydro_str_copy(text, buffer.as_mut_ptr(), 2, &mut needed), 2);
        assert_eq!(needed, 5);
        assert_eq!(&buffer[..3], &[0xAA, 0xAA, 0xAA]);

        // Enquiry with a zero-length buffer is allowed.
        assert_eq!(
            hydro_str_copy(text, std::ptr::null_mut(), 0, &mut needed),
            2
        );
        assert_eq!(needed, 5);

        // Empty strings copy nothing and succeed.
        let empty = hydro_str_new(b"".as_ptr(), 0);
        assert_eq!(
            hydro_str_copy(empty, std::ptr::null_mut(), 0, &mut needed),
            1
        );
        assert_eq!(needed, 0);

        // Wrong type: TypeError, needed cleared.
        assert_eq!(
            hydro_str_copy(hydro_int(1), buffer.as_mut_ptr(), 8, &mut needed),
            0
        );
        assert_eq!(needed, 0);
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();

        for value in [
            hydro_bytes_new(b"abc".as_ptr(), 3),
            hydro_bytearray_new(b"abc".as_ptr(), 3),
        ] {
            assert_eq!(
                hydro_bytes_copy(value, buffer.as_mut_ptr(), 8, &mut needed),
                1
            );
            assert_eq!(needed, 3);
            assert_eq!(&buffer[..3], b"abc");
        }
        assert_eq!(
            hydro_bytes_copy(hydro_none(), buffer.as_mut_ptr(), 8, &mut needed),
            0
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(hydro_exc_pending(), 0);
    }

    /// A Rust panic inside a module-call body becomes a pending `RuntimeError`
    /// instead of unwinding across the `extern "C"` boundary; normal results
    /// and ordinary Python exceptions pass through unchanged.
    #[test]
    fn module_call_panic_boundary_converts_panic_to_runtime_error() {
        test_init();
        exc::clear();
        let result = guard_module_call(|| -> i64 { panic!("boom") });
        assert_eq!(result, value::NONE);
        assert!(exc::pending());
        assert_eq!(exc::pending_tag(), exc::RUNTIME_ERROR as i64);
        assert!(
            value::to_string(exc::pending_value()).contains("boom"),
            "panic message must reach the Python exception"
        );
        exc::clear();

        assert_eq!(guard_module_call(|| 1234), 1234);
        assert!(!exc::pending());

        let result = guard_module_call(|| exc::raise_with_message(exc::TYPE_ERROR, "bad"));
        assert_eq!(result, value::NONE);
        assert_eq!(exc::pending_tag(), exc::TYPE_ERROR as i64);
        assert_eq!(value::to_string(exc::pending_value()), "bad");
        exc::clear();
    }

    /// The raising helpers use the canonical exception tags.
    #[test]
    fn hna_raise_helpers_use_canonical_tags() {
        test_init();
        assert_eq!(
            hydro_raise_type_error(b"bad type".as_ptr(), 8),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::TYPE_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(
            hydro_raise_value_error(b"bad value".as_ptr(), 9),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::VALUE_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(
            hydro_raise_overflow_error(b"too big".as_ptr(), 7),
            hydro_none()
        );
        assert_eq!(hydro_exc_tag(), exc::OVERFLOW_ERROR as i64);
        hydro_exc_clear();
        assert_eq!(hydro_exc_pending(), 0);
    }
}
