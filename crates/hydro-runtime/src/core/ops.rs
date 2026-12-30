//! Python operator semantics for tagged values (ARCHITECTURE §3.2).
//!
//! All fallible operations report errors as a pending exception and return a
//! dummy `None` value; the codegen polls `hydro_exc_pending()` afterwards.

use std::cmp::Ordering;

use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;

use crate::container;
use crate::core::builtins;
use crate::exc::{self, OVERFLOW_ERROR, TYPE_ERROR, ZERO_DIVISION_ERROR};
use crate::value::{self, Num};
use hydro_ir::MethodKind;

// `hydro_binop` op codes.
pub(crate) const OP_ADD: u32 = 0;
pub(crate) const OP_SUB: u32 = 1;
pub(crate) const OP_MUL: u32 = 2;
pub(crate) const OP_DIV: u32 = 3;
pub(crate) const OP_FLOOR_DIV: u32 = 4;
pub(crate) const OP_MOD: u32 = 5;
pub(crate) const OP_POW: u32 = 6;
pub(crate) const OP_EQ: u32 = 7;
pub(crate) const OP_NE: u32 = 8;
pub(crate) const OP_LT: u32 = 9;
pub(crate) const OP_LE: u32 = 10;
pub(crate) const OP_GT: u32 = 11;
pub(crate) const OP_GE: u32 = 12;
pub(crate) const OP_IN: u32 = 13;
pub(crate) const OP_NOT_IN: u32 = 14;
pub(crate) const OP_IS: u32 = 15;
pub(crate) const OP_IS_NOT: u32 = 16;
pub(crate) const OP_BIT_AND: u32 = 17;
pub(crate) const OP_BIT_OR: u32 = 18;
pub(crate) const OP_BIT_XOR: u32 = 19;
pub(crate) const OP_SHL: u32 = 20;
pub(crate) const OP_SHR: u32 = 21;
/// `@`: `__matmul__`/`__rmatmul__` dispatch with a numeric scalar fallback.
pub(crate) const OP_MATMUL: u32 = 22;
/// `@=`: like [`OP_MATMUL`] but tries `__imatmul__` first.
pub(crate) const OP_MATMUL_INPLACE: u32 = 23;

// `hydro_unop` op codes.
pub(crate) const OP_NEG: u32 = 0;
pub(crate) const OP_POS: u32 = 1;
pub(crate) const OP_NOT: u32 = 2;
pub(crate) const OP_INVERT: u32 = 3;

/// `2^63` as `f64`; used for exact int/float comparisons near the i64 bounds.
const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;

fn overflow() -> i64 {
    exc::raise_with_message(OVERFLOW_ERROR, "integer overflow")
}

/// `MemoryError`: a repeat whose product is representable but cannot be
/// allocated (CPython reports `MemoryError` for a failed allocation).
fn memory_error() -> i64 {
    exc::raise_with_message(crate::exc::MEMORY_ERROR, "")
}

/// Python `is`: tagged identity, except that two opaque extension handles use
/// the identity of the underlying extension pointer.
///
/// A builtin type has two runtime spellings — the cached native class
/// `type(x)` returns and the function value source code names (`list`,
/// `int`, ...). They denote one Python type object, so `type([]) is list`
/// must hold exactly like `int is int`; known type names therefore compare
/// equal here. Two different names (`list is dict`) and user values named like
/// a builtin (which are not cached type classes) keep ordinary identity.
pub(crate) fn identical(a: i64, b: i64) -> bool {
    if a == b {
        return true;
    }
    match value::ext_objects_identical(a, b) {
        Some(identical) => identical,
        None => match (value::builtin_type_token(a), value::builtin_type_token(b)) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        },
    }
}

fn zero_div(message: &str) -> i64 {
    exc::raise_with_message(ZERO_DIVISION_ERROR, message)
}

/// Type name used in operator diagnostics.
///
/// CPython names an instance by its class but reports `type` for a class
/// object (the metaclass), so a bare class operand never leaks its own name
/// into an operator error.
fn operand_type_name(v: i64) -> String {
    if value::as_class(v).is_some() || is_extension_type(v) {
        return "type".to_string();
    }
    // CPython's native `decimal.Decimal` type carries the qualified name
    // `decimal.Decimal` in C-operator TypeError text, while Python classes
    // (including `Fraction` and user subclasses) use their bare class name.
    if value::instance_class_value(v)
        .is_some_and(|class| crate::core::globals::registry_get("decimal.Decimal") == Some(class))
    {
        return "decimal.Decimal".to_string();
    }
    value::type_name_of(v)
}

fn arithmetic_type_error(op: &str, a: i64, b: i64) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "unsupported operand type(s) for {}: '{}' and '{}'",
            op,
            operand_type_name(a),
            operand_type_name(b)
        ),
    )
}

/// Encodes a Python integer result: a tagged immediate when it fits, otherwise
/// a heap `BigInt` (promotion instead of `OverflowError`).
#[inline]
pub(crate) fn int_result(n: i64) -> i64 {
    match value::encode_int(n) {
        Some(v) => v,
        None => value::bigint_new(BigInt::from(n)),
    }
}

/// Raised when an exact `BigInt` operand cannot be represented as a float and
/// the operation (mixed arithmetic or true division) would need one.
fn float_overflow() -> i64 {
    exc::raise_with_message(OVERFLOW_ERROR, "int too large to convert to float")
}

/// Practical size cap for promoted results (`pow`, left shift): 8 Mibit
/// (~1 MiB of magnitude). Larger results raise `OverflowError` instead of
/// exhausting memory, mirroring CPython's `int`-size guards.
const MAX_BIGINT_BITS: u64 = 1 << 23;

/// Numeric operand of the exact-integer paths. Tagged ints, booleans and heap
/// BigInts become `Int`; heap floats stay `Float`.
enum BigOperand {
    Int(BigInt),
    Float(f64),
}

/// Numeric view used only by the BigInt-aware paths: unlike [`value::num_of`]
/// it keeps integers that do not fit `i64`.
fn big_operand(v: i64) -> Option<BigOperand> {
    if let Some(n) = value::to_bigint(v) {
        return Some(BigOperand::Int(n));
    }
    value::as_float(v).map(BigOperand::Float)
}

/// True when either operand needs the arbitrary-precision path.
fn needs_bigint(a: i64, b: i64) -> bool {
    value::is_bigint(a) || value::is_bigint(b)
}

fn to_f64(n: Num) -> f64 {
    match n {
        Num::Int(i) => i as f64,
        Num::Float(f) => f,
    }
}

/// Numeric view of a plain native value for complex coercion. Mirrors
/// `builtins::numeric_f64` without the subclass payload probes.
#[inline]
fn native_real_f64(v: i64) -> Option<f64> {
    if let Some(f) = value::as_float(v) {
        return Some(f);
    }
    if let Some(i) = value::as_integer(v) {
        return Some(i as f64);
    }
    value::as_bigint(v).and_then(value::bigint_to_f64)
}

/// `(real, imag)` pair for native complex operands paired with a plain native
/// numeric value, or `None` when an instance (subclass or user class) is
/// involved or the operands are not complex-compatible.
#[inline(always)]
fn native_complex_operands(a: i64, b: i64) -> Option<((f64, f64), (f64, f64))> {
    match (value::as_complex(a), value::as_complex(b)) {
        (Some(left), Some(right)) => Some(((left.real, left.imag), (right.real, right.imag))),
        (Some(left), None) => {
            if value::as_instance(b).is_some() {
                return None;
            }
            native_real_f64(b).map(|real| ((left.real, left.imag), (real, 0.0)))
        }
        (None, Some(right)) => {
            if value::as_instance(a).is_some() {
                return None;
            }
            native_real_f64(a).map(|real| ((real, 0.0), (right.real, right.imag)))
        }
        (None, None) => None,
    }
}

/// `(real, imag)` pair for a complex arithmetic operand pair, or `None` when
/// neither operand is a complex value and the ordinary numeric path applies.
fn complex_operands(a: i64, b: i64) -> Option<((f64, f64), (f64, f64))> {
    if let Some(pair) = native_complex_operands(a, b) {
        return Some(pair);
    }
    if !builtins::is_complex_instance(a) && !builtins::is_complex_instance(b) {
        return None;
    }
    Some((
        builtins::complex_components(a)?,
        builtins::complex_components(b)?,
    ))
}

/// `a / b` for complex components, using CPython's `_Py_c_quot` (Smith's
/// algorithm), which avoids the intermediate overflow of `br² + bi²`.
fn complex_divide_components(ar: f64, ai: f64, br: f64, bi: f64) -> i64 {
    if br == 0.0 && bi == 0.0 {
        return zero_div("division by zero");
    }
    if br.abs() >= bi.abs() {
        let ratio = bi / br;
        let denom = br + bi * ratio;
        builtins::build_complex((ar + ai * ratio) / denom, (ai - ar * ratio) / denom)
    } else {
        let ratio = br / bi;
        let denom = bi + br * ratio;
        builtins::build_complex((ar * ratio + ai) / denom, (ai * ratio - ar) / denom)
    }
}

/// `a / b` for complex operands.
fn complex_divide(a: i64, b: i64) -> Option<i64> {
    let ((ar, ai), (br, bi)) = complex_operands(a, b)?;
    Some(complex_divide_components(ar, ai, br, bi))
}

/// `a ** b` when either operand is complex. Mirrors CPython: an exponent with
/// no imaginary part and a moderate integral value takes the exact repeated
/// squaring path; everything else is `exp(log(a) * b)` in polar form.
fn complex_pow(a: i64, b: i64) -> Option<i64> {
    let ((base_real, base_imag), (exp_real, exp_imag)) = complex_operands(a, b)?;
    Some(complex_pow_components(
        base_real, base_imag, exp_real, exp_imag,
    ))
}

/// `a ** b` for complex components. Mirrors CPython: an exponent with no
/// imaginary part and a moderate integral value takes the exact repeated
/// squaring path; everything else is `exp(log(a) * b)` in polar form.
fn complex_pow_components(base_real: f64, base_imag: f64, exp_real: f64, exp_imag: f64) -> i64 {
    if exp_imag == 0.0 && exp_real == exp_real.trunc() && exp_real.abs() <= 100.0 {
        let negative = exp_real < 0.0;
        let mut exponent = exp_real.abs() as u64;
        let mut result_real = 1.0f64;
        let mut result_imag = 0.0f64;
        let mut factor_real = base_real;
        let mut factor_imag = base_imag;
        while exponent > 0 {
            if exponent & 1 == 1 {
                let real = result_real * factor_real - result_imag * factor_imag;
                let imag = result_real * factor_imag + result_imag * factor_real;
                result_real = real;
                result_imag = imag;
            }
            exponent >>= 1;
            if exponent > 0 {
                let real = factor_real * factor_real - factor_imag * factor_imag;
                let imag = 2.0 * factor_real * factor_imag;
                factor_real = real;
                factor_imag = imag;
            }
        }
        if negative {
            let denominator = result_real * result_real + result_imag * result_imag;
            if denominator == 0.0 {
                return zero_div("zero to a negative or complex power");
            }
            return builtins::build_complex(result_real / denominator, -result_imag / denominator);
        }
        return builtins::build_complex(result_real, result_imag);
    }
    let modulus = base_real.hypot(base_imag);
    if modulus == 0.0 {
        if exp_real == 0.0 && exp_imag == 0.0 {
            return builtins::build_complex(1.0, 0.0);
        }
        if exp_real < 0.0 || exp_imag != 0.0 {
            return zero_div("zero to a negative or complex power");
        }
        return builtins::build_complex(0.0, 0.0);
    }
    let log_modulus = modulus.ln();
    let angle = base_imag.atan2(base_real);
    let magnitude = (log_modulus * exp_real - angle * exp_imag).exp();
    let phase = log_modulus * exp_imag + angle * exp_real;
    builtins::build_complex(magnitude * phase.cos(), magnitude * phase.sin())
}

// -------------------------------------------------------------------------
// Binary operators
// -------------------------------------------------------------------------

/// Whether `v` is an opaque handle for an extension module's type object
/// (`PyTypeObject`, e.g. `pydantic_core.SchemaValidator`).
fn is_extension_type(v: i64) -> bool {
    value::ext_object_pointer(v).is_some_and(crate::capi::object_is_type)
}

/// Whether `v` is a generic alias: the runtime's native
/// `typing._GenericAlias`/`_ConcatenateGenericAlias` instances that stand in
/// for CPython's `types.GenericAlias` (`tuple[int, ...]`, `list[str]`) and
/// `typing` aliases (`Literal[...]`, `Annotated[...]`, `C[int]`).
///
/// The class-name gate runs before any typing lookup so a property `|` on an
/// ordinary instance cannot materialise (and allocate) the placeholder classes
/// while the operands are only borrowed.
fn is_generic_alias(v: i64) -> bool {
    matches!(
        value::instance_class_name(v),
        Some("_GenericAlias" | "_ConcatenateGenericAlias")
    ) && value::instance_attr(v, "__origin__").is_some()
}

/// Whether `v` may be a member of a PEP 604 union.
///
/// Mirrors the member kinds of
/// [`types::union_binary_or`](crate::modules::types::union_binary_or) and adds
/// opaque extension type handles and generic aliases. A compiled extension's
/// classes are real types to CPython, so `SchemaValidator | SchemaSerializer`
/// composes even though the handle is not one of this runtime's `Class`
/// values; aliases such as `tuple['_HashableJsonValue', ...]` are equally
/// valid union members and stay members themselves (their origin is not
/// substituted).
fn is_union_operand(v: i64) -> bool {
    value::as_class(v).is_some()
        || v == value::NONE
        || value::as_function(v).is_some()
        || crate::modules::types::is_union(v)
        || crate::modules::typing::is_type_alias_value(v)
        || is_extension_type(v)
        || is_generic_alias(v)
}

/// Appends the flattened members of `v` to `out`: an existing native union
/// contributes its `__args__`, every other value is one member.
fn collect_union_members(v: i64, out: &mut Vec<i64>) {
    if crate::modules::types::is_union(v) {
        if let Some(args) = value::instance_attr(v, "__args__").and_then(value::as_tuple) {
            for item in args {
                collect_union_members(*item, out);
            }
            return;
        }
    }
    out.push(v);
}

/// Union-member identity for deduplication: tagged-value identity, except
/// that two handles for the same extension type object name the same member.
/// `A | A` therefore collapses to `A` even when the operands are distinct
/// wrappers around one `PyTypeObject`.
fn same_union_member(a: i64, b: i64) -> bool {
    if a == b {
        return true;
    }
    match (value::ext_object_pointer(a), value::ext_object_pointer(b)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// `A | B` for type-like operands, including opaque extension type handles.
///
/// [`types::union_binary_or`](crate::modules::types::union_binary_or) owns the
/// runtime's native member kinds. This wrapper extends it with the extension
/// types it does not model, flattens either operand when it already is a union,
/// and deduplicates extension members by `PyTypeObject` identity. `None` means
/// "not a type union", leaving the bitwise path to report its usual
/// `TypeError`.
fn type_union_or(left: i64, right: i64) -> Option<i64> {
    if let Some(result) = crate::modules::types::union_binary_or(left, right) {
        return Some(result);
    }
    if !is_union_operand(left) || !is_union_operand(right) {
        return None;
    }
    let mut members: Vec<i64> = Vec::with_capacity(4);
    collect_union_members(left, &mut members);
    collect_union_members(right, &mut members);
    let mut unique: Vec<i64> = Vec::with_capacity(members.len());
    for member in members {
        if !unique
            .iter()
            .any(|existing| same_union_member(*existing, member))
        {
            unique.push(member);
        }
    }
    // A one-member union is that member (`A | A is A`). Returning the existing
    // handle keeps the identity, including for opaque extension types where a
    // rebuilt handle would compare equal but not be the same value.
    if unique.len() == 1 {
        return Some(unique[0]);
    }
    // `union_new` allocates: root the collected members so a collection during
    // the allocation cannot reclaim them.
    let roots = crate::heap::root_values(&unique);
    let result = crate::modules::types::union_new(&unique);
    crate::heap::release_roots(roots);
    Some(result)
}

/// `TypeError` for a `|` whose operands are not both type-like.
///
/// A `PyTypeObject` handle is a class, so it is named `type` in the message
/// even though the opaque storage otherwise reports `object`.
fn type_union_error(a: i64, b: i64) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "unsupported operand type(s) for |: '{}' and '{}'",
            operand_type_name(a),
            operand_type_name(b)
        ),
    )
}

/// Augmented assignment (`x op= y`): try the left operand's in-place dunder
/// (`__iadd__`, `__isub__`, ...) and fall back to the ordinary binary operator
/// when the method is missing or returns `NotImplemented`.
///
/// CPython's in-place protocol returns the method result verbatim when it is
/// not `NotImplemented` (including `None`), and otherwise repeats the normal
/// binary dispatch (`__add__`, `__radd__`, native concatenation, ...).
pub(crate) fn inplace_binop(op: u32, a: i64, b: i64) -> i64 {
    if let Some(name) = inplace_dunder_name(op) {
        // A class that defines the in-place hook but stores a non-callable
        // value (`__iadd__ = None`) blocks the inherited hook: CPython then
        // attempts to call that value and raises `TypeError` instead of
        // falling back to `__add__`.
        if let Some(class) = value::instance_class_value(a) {
            if let Some(entry) = value::class_lookup(class, name) {
                if let Some(result) = instance_method_call(a, name, &[a, b]) {
                    if exc::pending() || result != value::NOT_IMPLEMENTED {
                        return result;
                    }
                } else if !exc::pending() {
                    // A descriptor replaced by a callable mock instance
                    // (`MagicMock.__setattr__` installs one on the type) is
                    // reached through the generic method-call path; only a
                    // genuinely non-callable value keeps the TypeError.
                    if let value::ClassEntry::Attr(item) = &entry {
                        if value::as_instance(*item).is_some()
                            || value::as_function(*item).is_some()
                        {
                            let result = crate::core::methods::call(
                                a,
                                name.as_ptr(),
                                name.len(),
                                2,
                                [a, b].as_ptr(),
                            );
                            if exc::pending() || result != value::NOT_IMPLEMENTED {
                                return result;
                            }
                        }
                    }
                    let display = match &entry {
                        value::ClassEntry::Attr(entry) => value::type_name(*entry).to_string(),
                        _ => "NoneType".to_string(),
                    };
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("'{display}' object is not callable"),
                    );
                }
            }
        }
    }
    if op == OP_BIT_OR && value::as_defaultdict(a).is_some() {
        let args = [b];
        return crate::core::methods::call(a, b"__ior__".as_ptr(), 7, 1, args.as_ptr());
    }
    // `list += iterable` extends the list in place and returns the same
    // object, exactly like `list.extend` (CPython's `list_inplace_concat`).
    if op == OP_ADD && value::as_list(a).is_some() {
        let args = [b];
        let result = crate::core::methods::call(a, b"extend".as_ptr(), 6, 1, args.as_ptr());
        if exc::pending() {
            return result;
        }
        return a;
    }
    // `list *= n` mutates the receiver and returns the same object
    // (CPython's `list_inplace_repeat`); it is not `list * n` rebound.
    if op == OP_MUL {
        if let (Some(items), Some(n)) = (value::as_list(a), repeat_count(b)) {
            let repeated = repeat_list(items, n);
            let Some(new_items) = value::as_list(repeated).map(<[i64]>::to_vec) else {
                return value::NONE;
            };
            if let Some(mut target) = value::list_items_mut(a) {
                *target = new_items;
            }
            return a;
        }
    }
    // `bytearray += bytes` and `bytearray *= n` mutate the receiver in place.
    if value::as_bytearray(a).is_some() {
        // Plain `bytearray += bytes`/`bytearray += bytearray` appends directly
        // into the receiver's existing buffer. Instance/subclass receivers
        // stay on the generic path so an overridden `__iadd__` (or inherited
        // slot behavior) runs unchanged; other operand types (memoryview,
        // array, iterables, errors) likewise fall through.
        if op == OP_ADD && value::as_instance(a).is_none() {
            if let Some(extra) = value::plain_bytes(b) {
                if let Some(target) = value::bytearray_bytes_mut(a) {
                    target.extend_from_slice(extra);
                }
                return a;
            }
            if value::as_instance(b).is_none() {
                if let Some(extra) = value::as_bytearray(b) {
                    if same_bytearray(a, b) {
                        return exc::raise_with_message(
                            exc::BUFFER_ERROR,
                            "Existing exports of data: object cannot be re-sized",
                        );
                    }
                    if let Some(target) = value::bytearray_bytes_mut(a) {
                        target.extend_from_slice(extra);
                    }
                    return a;
                }
            }
        }
        let method: &[u8] = match op {
            OP_ADD => b"__iadd__",
            OP_MUL => b"__imul__",
            _ => b"",
        };
        if !method.is_empty() {
            let args = [b];
            let result =
                crate::core::methods::call(a, method.as_ptr(), method.len(), 1, args.as_ptr());
            if exc::pending() {
                return result;
            }
            return a;
        }
    }
    // `@=` falls back to the binary protocol (`__matmul__`/`__rmatmul__`),
    // not a second `__imatmul__` attempt.
    let fallback = if op == OP_MATMUL_INPLACE {
        OP_MATMUL
    } else {
        op
    };
    binop(fallback, a, b)
}

/// Whether two values refer to the same `bytearray` storage: the same object,
/// or a subclass instance and its wrapped `bytearray` payload.
pub(crate) fn same_bytearray(a: i64, b: i64) -> bool {
    if a == b {
        return true;
    }
    match (value::as_bytearray(a), value::as_bytearray(b)) {
        (Some(left), Some(right)) => std::ptr::eq(left, right),
        _ => false,
    }
}

/// In-place method name for a `hydro_binop` operator code.
fn inplace_dunder_name(op: u32) -> Option<&'static str> {
    Some(match op {
        OP_ADD => "__iadd__",
        OP_SUB => "__isub__",
        OP_MUL => "__imul__",
        OP_DIV => "__itruediv__",
        OP_FLOOR_DIV => "__ifloordiv__",
        OP_MOD => "__imod__",
        OP_POW => "__ipow__",
        OP_BIT_AND => "__iand__",
        OP_BIT_OR => "__ior__",
        OP_BIT_XOR => "__ixor__",
        OP_SHL => "__ilshift__",
        OP_SHR => "__irshift__",
        OP_MATMUL_INPLACE => "__imatmul__",
        _ => return None,
    })
}

pub(crate) fn binop(op: u32, a: i64, b: i64) -> i64 {
    // Exact tagged-integer arithmetic and comparisons dominate tight loops.
    // Handle them before the format/path/union/set dispatch prelude; overflow
    // and every non-int operand fall through to the complete protocol.
    if value::is_int(a) && value::is_int(b) {
        let x = a >> 3;
        let y = b >> 3;
        match op {
            OP_ADD => {
                if let Some(result) = x.checked_add(y) {
                    return int_result(result);
                }
            }
            OP_SUB => {
                if let Some(result) = x.checked_sub(y) {
                    return int_result(result);
                }
            }
            OP_MUL => {
                if let Some(result) = x.checked_mul(y) {
                    return int_result(result);
                }
            }
            OP_MOD if y != 0 => {
                let mut result = x % y;
                if result != 0 && ((result < 0) != (y < 0)) {
                    result += y;
                }
                return int_result(result);
            }
            OP_EQ => return value::bool_value(x == y),
            OP_NE => return value::bool_value(x != y),
            OP_LT => return value::bool_value(x < y),
            OP_LE => return value::bool_value(x <= y),
            OP_GT => return value::bool_value(x > y),
            OP_GE => return value::bool_value(x >= y),
            _ => {}
        }
    }
    // Plain `str + str` concatenation dominates f-strings and string building;
    // handle it here before the op dispatch so it needs neither the `add`
    // call nor a second integer check.
    if op == OP_ADD {
        if let (Some(left), Some(right)) = (value::plain_str_view(a), value::plain_str_view(b)) {
            return concat_plain_strs(left, right);
        }
    }
    // Plain float arithmetic and comparisons dominate numeric loops (including
    // complex Mandelbrot iteration). Handle non-instance `KIND_FLOAT` pairs
    // here, after the int path; scalar float subclass instances are
    // `KIND_INSTANCE` and fall through to their overridden dunders.
    if matches!(
        op,
        OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_EQ | OP_NE | OP_LT | OP_LE | OP_GT | OP_GE
    ) {
        if let (Some(x), Some(y)) = (value::as_plain_float(a), value::as_plain_float(b)) {
            match op {
                OP_ADD => return value::float_new(x + y),
                OP_SUB => return value::float_new(x - y),
                OP_MUL => return value::float_new(x * y),
                OP_DIV => {
                    return if y == 0.0 {
                        zero_div("division by zero")
                    } else {
                        value::float_new(x / y)
                    };
                }
                _ => return ordered_result(op, x.partial_cmp(&y)),
            }
        }
    }
    // Native complex arithmetic usually pairs plain complex/scalar operands.
    // Resolve it before the format/path/union/set protocol prelude; any
    // `KIND_INSTANCE` operand (a complex subclass or user class) falls through
    // so its overridden dunders keep precedence.
    if matches!(op, OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_POW) {
        if let Some(((ar, ai), (br, bi))) = native_complex_operands(a, b) {
            return match op {
                OP_ADD => builtins::build_complex(ar + br, ai + bi),
                OP_SUB => builtins::build_complex(ar - br, ai - bi),
                OP_MUL => builtins::build_complex(ar * br - ai * bi, ar * bi + ai * br),
                OP_DIV => complex_divide_components(ar, ai, br, bi),
                OP_POW => complex_pow_components(ar, ai, br, bi),
                _ => unreachable!(),
            };
        }
    }
    // Native complex equality across plain complex/scalar operands; instances
    // fall through to the protocol so subclass `__eq__` overrides win.
    if matches!(op, OP_EQ | OP_NE)
        && value::as_instance(a).is_none()
        && value::as_instance(b).is_none()
        && (value::as_complex(a).is_some() || value::as_complex(b).is_some())
    {
        let equal = match (
            builtins::complex_components(a),
            builtins::complex_components(b),
        ) {
            (Some((ar, ai)), Some((br, bi))) => ar == br && ai == bi,
            _ => false,
        };
        return value::bool_value(if op == OP_EQ { equal } else { !equal });
    }
    // `str == str` / `str != str` is the hottest comparison in character-wise
    // loops. Resolving it here skips the format/path/union/set dispatch below;
    // a `str` subclass instance is not a plain string and keeps the full
    // protocol (including `__eq__` overrides) in `compare`.
    if matches!(op, OP_EQ | OP_NE) {
        if let (Some(left), Some(right)) = (value::plain_str_data(a), value::plain_str_data(b)) {
            let equal = a == b || left.as_str() == right.as_str();
            return value::bool_value(if op == OP_EQ { equal } else { !equal });
        }
    }
    // `str % args` is Python's printf-style formatting, not a numeric
    // operation. The template is copied out before any allocation.
    if op == OP_MOD {
        if let Some(template) = value::as_str(a) {
            // A `str` subclass may override `__mod__` (or supply `__rmod__`
            // on the other operand); CPython dispatches the override before
            // the native printf-style formatting.
            if let Some(result) = instance_dunder_binop(a, b, "__mod__", "__rmod__") {
                return result;
            }
            let template = template.to_string();
            return match crate::format::percent_format(&template, b) {
                Ok(text) => value::str_alloc(text),
                Err(error) => exc::raise_with_message(error.tag, &error.message),
            };
        }
        // `bytes % args` is the printf-style formatting over bytes: the
        // template and the result are `bytes`. The template is copied out
        // before any allocation can move or mutate it.
        if let Some(template) = value::as_bytes(a) {
            let template = template.to_vec();
            let before = value::as_bytearray(a).map(|_| template.clone());
            let result = match crate::format::bytes_percent_format(&template, b) {
                Ok(bytes) => bytes,
                Err(error) => return exc::raise_with_message(error.tag, &error.message),
            };
            if let Some(before) = before {
                if value::as_bytearray(a).is_some_and(|now| now != &before) {
                    return exc::raise_with_message(
                        exc::BUFFER_ERROR,
                        "bytearray changed size during iteration",
                    );
                }
            }
            // `bytearray % args` formats through the same code but keeps the
            // mutable result type, like CPython.
            return if value::as_bytearray(a).is_some() {
                value::bytearray_new(result)
            } else {
                value::bytes_new(result)
            };
        }
    }
    // `Path / str` and `Path / Path` join paths instead of dividing; the
    // numeric operators below never apply to path objects.
    if op == OP_DIV && value::as_path(a).is_some() {
        return path_join_op(a, b);
    }
    // PEP 604 type unions: `A | B` for type-like values (classes, `None`,
    // function values, existing unions, PEP 695 aliases and extension type
    // handles). Non-type operands fall through to the native bitwise path and
    // report its usual `TypeError`.
    if op == OP_BIT_OR {
        if let Some(result) = type_union_or(a, b) {
            return result;
        }
        // A pair rejected above that still names an extension type is a type
        // union with a non-type operand; report it as such instead of letting
        // the opaque handle degrade to `object` in the bitwise message.
        if is_extension_type(a) || is_extension_type(b) {
            return type_union_error(a, b);
        }
    }
    // PEP 584: `dict | dict` returns a new plain dict, with the right-hand
    // entries winning. A non-dict operand falls through to the bitwise path,
    // which reports the normal `unsupported operand type(s)` TypeError.
    if op == OP_BIT_OR && is_mapping_kind(a) && is_mapping_kind(b) {
        let factory = value::as_defaultdict(a)
            .map(|(_, factory)| factory)
            .or_else(|| value::as_defaultdict(b).map(|(_, factory)| factory));
        if let Some(factory) = factory {
            let left_pairs = value::mapping_pairs(a).unwrap_or_default().to_vec();
            let right_pairs = value::mapping_pairs(b).unwrap_or_default().to_vec();
            let roots = crate::heap::root_values(&[factory]);
            let mut merged = left_pairs;
            for (key, item) in right_pairs {
                if let Some(position) = merged
                    .iter()
                    .position(|(existing, _)| crate::container::equals(*existing, key))
                {
                    merged[position].1 = item;
                } else {
                    merged.push((key, item));
                }
            }
            let result = value::defaultdict_new(factory, merged);
            crate::heap::release_roots(roots);
            return result;
        }
        return crate::core::builtins::dict_merge(a, b);
    }
    // Set operators over sets and live `dict` views (`dict_keys`/`dict_items`).
    // The right operand may be any iterable (`set & tuple`, `dict_keys &
    // iterator`), matching CPython's set protocol rather than requiring two
    // set-like values.
    if matches!(op, OP_BIT_AND | OP_BIT_OR | OP_BIT_XOR | OP_SUB) && container::is_set_like(a) {
        let set_op = match op {
            OP_BIT_AND => container::SetOp::And,
            OP_BIT_OR => container::SetOp::Or,
            OP_SUB => container::SetOp::Sub,
            _ => container::SetOp::Xor,
        };
        if container::is_set_like(b) {
            if let Some(result) = container::set_operation(set_op, a, b) {
                return result;
            }
        } else if crate::core::iter::is_iterable(b) {
            let values = match crate::core::builtins::star_sequence(b) {
                Ok(values) => values,
                Err(error) => return error,
            };
            let value_roots = crate::heap::root_values(&values);
            let right = value::set_new(values);
            let right_roots = crate::heap::root_values(std::slice::from_ref(&right));
            let result = container::set_operation(set_op, a, right);
            crate::heap::release_roots(right_roots);
            crate::heap::release_roots(value_roots);
            if let Some(result) = result {
                return result;
            }
        }
    }
    // `[] & d.keys()`: the dict view supplies the reflected set operation
    // even though the left operand is a plain iterable.
    if matches!(op, OP_BIT_AND | OP_BIT_OR | OP_BIT_XOR | OP_SUB)
        && value::as_dict_view(b).is_some()
        && !container::is_set_like(a)
        && crate::core::iter::is_iterable(a)
    {
        let set_op = match op {
            OP_BIT_AND => container::SetOp::And,
            OP_BIT_OR => container::SetOp::Or,
            OP_SUB => container::SetOp::Sub,
            _ => container::SetOp::Xor,
        };
        let values = match crate::core::builtins::star_sequence(a) {
            Ok(values) => values,
            Err(error) => return error,
        };
        let value_roots = crate::heap::root_values(&values);
        let left = value::set_new(values);
        let left_roots = crate::heap::root_values(std::slice::from_ref(&left));
        let result = container::set_operation(set_op, left, b);
        crate::heap::release_roots(left_roots);
        crate::heap::release_roots(value_roots);
        if let Some(result) = result {
            return result;
        }
    }
    match op {
        OP_ADD => add(a, b),
        OP_SUB => sub(a, b),
        OP_MUL => mul(a, b),
        OP_DIV => div(a, b),
        OP_FLOOR_DIV => floor_div(a, b),
        OP_MOD => modulo(a, b),
        OP_POW => pow(a, b),
        OP_EQ | OP_NE | OP_LT | OP_LE | OP_GT | OP_GE => compare(op, a, b),
        OP_IN => contains(a, b, false),
        OP_NOT_IN => contains(a, b, true),
        // Identity compares the tagged representation: `None` and the
        // booleans are singletons, small integers are unboxed immediates, and
        // heap values compare by pointer. Two opaque extension handles are
        // identical when they name the same extension pointer, even when they
        // arrived through separate conversions.
        OP_IS => value::bool_value(identical(a, b)),
        OP_IS_NOT => value::bool_value(!identical(a, b)),
        OP_BIT_AND => bitwise(op, a, b),
        OP_BIT_OR => bitwise(op, a, b),
        OP_BIT_XOR => bitwise(op, a, b),
        OP_SHL => shift(a, b, true),
        OP_SHR => shift(a, b, false),
        OP_MATMUL => matmul(a, b, false),
        OP_MATMUL_INPLACE => matmul(a, b, true),
        _ => exc::raise_with_message(TYPE_ERROR, "unknown binary operator"),
    }
}

/// `PyObject_RichCompareBool(a, b, Py_EQ)`: an identity shortcut first, then
/// the rich comparison (which gives an `int` subclass's overridden `__eq__`
/// CPython's subclass-first dispatch). A raised exception stays pending and
/// the result is `false`.
///
/// Container membership walks use this instead of the structural
/// [`container::equals`] so a range's element-wise fallback observes the same
/// rich-comparison rules as CPython's `_PySequence_IterSearch`.
pub(crate) fn rich_equals(a: i64, b: i64) -> bool {
    if a == b {
        return true;
    }
    let result = binop(OP_EQ, a, b);
    !exc::pending() && value::truthy(result)
}

/// `a < b` through the rich-comparison protocol, used by the ordered queue
/// implementations. A raised exception stays pending and the result is
/// `false`.
pub(crate) fn rich_less(a: i64, b: i64) -> bool {
    let result = binop(OP_LT, a, b);
    !exc::pending() && value::truthy(result)
}

/// `&`, `|`, `^` on integers and booleans.
///
/// Two booleans keep the boolean result type (Python's `bool` is an `int`
/// subtype); every other integer combination yields an `int`. Floating-point,
/// string and container operands raise `TypeError` like CPython.
fn bitwise(op: u32, a: i64, b: i64) -> i64 {
    let symbol = match op {
        OP_BIT_AND => "&",
        OP_BIT_OR => "|",
        _ => "^",
    };
    // User classes may define the bitwise protocol; the native integer path
    // must not swallow `WeakSet.__or__ = union`-style operators. A class
    // alias (`__or__ = union`) is a normal function entry, so the shared
    // instance dispatch resolves it exactly like an explicitly named method.
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        let (name, reflected) = match op {
            OP_BIT_AND => ("__and__", "__rand__"),
            OP_BIT_OR => ("__or__", "__ror__"),
            _ => ("__xor__", "__rxor__"),
        };
        if let Some(result) = instance_dunder_binop(a, b, name, reflected) {
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error(symbol, a, b)
            } else {
                result
            };
        }
    }
    if needs_bigint(a, b) {
        return big_bitwise(op, a, b);
    }
    let (Some(x), Some(y)) = (value::as_integer(a), value::as_integer(b)) else {
        return arithmetic_type_error(symbol, a, b);
    };
    let result = match op {
        OP_BIT_AND => x & y,
        OP_BIT_OR => x | y,
        _ => x ^ y,
    };
    // `True` and `False` are singleton immediates; two booleans produce a
    // boolean, any mixed pair produces an int.
    if matches!(a, value::TRUE | value::FALSE) && matches!(b, value::TRUE | value::FALSE) {
        return value::bool_value(result != 0);
    }
    int_result(result)
}

/// `left << right` and `left >> right` on integers (and booleans).
///
/// A negative shift count raises `ValueError`. Left shifts that leave the
/// tagged-integer range are promoted to a `BigInt` (larger than the practical
/// size cap raises `OverflowError`); right shifts saturate like Python's
/// arithmetic shift for arbitrarily large counts.
fn shift(a: i64, b: i64, left: bool) -> i64 {
    let symbol = if left { "<<" } else { ">>" };
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        let (name, reflected) = if left {
            ("__lshift__", "__rlshift__")
        } else {
            ("__rshift__", "__rrshift__")
        };
        if let Some(result) = instance_dunder_binop(a, b, name, reflected) {
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error(symbol, a, b)
            } else {
                result
            };
        }
    }
    if needs_bigint(a, b) {
        return big_shift(a, b, left);
    }
    let (Some(base), Some(count)) = (value::as_integer(a), value::as_integer(b)) else {
        return arithmetic_type_error(symbol, a, b);
    };
    if count < 0 {
        return exc::raise_with_message(exc::VALUE_ERROR, "negative shift count");
    }
    if left {
        // Results beyond the tagged range are promoted to a BigInt instead of
        // raising; the BigInt path also enforces the practical size cap.
        let shifted = if count >= 64 {
            return big_shift(a, b, true);
        } else {
            let amount = count as u32;
            match base.checked_shl(amount) {
                // The reverse shift catches bits shifted out of the i64.
                Some(shifted) if (shifted >> amount) == base => shifted,
                _ => return big_shift(a, b, true),
            }
        };
        int_result(shifted)
    } else {
        let shifted = if count >= 64 {
            if base < 0 {
                -1
            } else {
                0
            }
        } else {
            base >> count
        };
        int_result(shifted)
    }
}

/// `Path / other`: joins the right operand, which must be a `str` or a
/// `Path`.
fn path_join_op(a: i64, b: i64) -> i64 {
    let Some(base) = value::as_path(a) else {
        return arithmetic_type_error("/", a, b);
    };
    // Copy both payloads before allocating: heap references must not be read
    // after an allocation that may collect.
    let base = base.path().to_string();
    let Some(part) = value::as_path_like(b) else {
        return arithmetic_type_error("/", a, b);
    };
    let part = part.to_string();
    value::path_new(value::join_paths(&base, &part))
}

/// Whether `instance`'s class supplies its own `__contains__`, shadowing the
/// builtin payload a list/tuple/dict/set/str subclass carries.
///
/// pytz's `LazySet` installs `__contains__` on a `set` subclass at runtime; the
/// stored set is filled lazily by that method, so the empty payload must not
/// decide membership on its own.
fn overrides_contains(instance: i64) -> bool {
    value::as_instance(instance)
        .and_then(|state| value::class_lookup_owner(state.class, "__contains__"))
        .is_some_and(|owner| !value::is_cached_type_class(owner))
}

/// `left in right` (and `left not in right`), Python semantics.
fn contains(left: i64, right: i64, negate: bool) -> i64 {
    if overrides_contains(right) {
        return match instance_method_call(right, "__contains__", &[right, left]) {
            Some(result) => {
                if exc::pending() {
                    result
                } else {
                    value::bool_value(value::truthy(result) != negate)
                }
            }
            None => exc::raise_with_message(
                TYPE_ERROR,
                &format!("'{}' object is not a container", value::type_name_of(right)),
            ),
        };
    }
    // Plain `bytes` operands are immutable and have no buffer hooks: test
    // containment directly on the borrowed payloads instead of copying both
    // operands on every call (the `j in i` inner loop of the string tests
    // executes this millions of times).
    if let (Some(haystack), Some(needle)) = (value::plain_bytes(right), value::plain_bytes(left)) {
        let found = needle.is_empty()
            || haystack
                .windows(needle.len())
                .any(|window| window == needle);
        return value::bool_value(found != negate);
    }
    let found = if let Some(items) = value::as_list(right) {
        container::set_contains(items, left)
    } else if let Some(items) = value::as_tuple(right) {
        container::set_contains(items, left)
    } else if let Some(data) = value::dict_data(right) {
        if container::unhashable_name(left).is_some() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &container::dict_key_unhashable_message(left),
            );
        }
        data.find(left).is_some()
    } else if let Some((pairs, _)) = value::as_defaultdict(right) {
        if container::unhashable_name(left).is_some() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &container::dict_key_unhashable_message(left),
            );
        }
        container::dict_find(pairs, left).is_some()
    } else if let Some(pairs) = value::as_namespace(right) {
        // `argparse.Namespace.__contains__` tests its attribute dictionary.
        let found = value::as_str(left)
            .is_some_and(|key| pairs.iter().any(|(name, _)| name.as_str() == key));
        found
    } else if let Some(s) = value::as_str(right) {
        let Some(needle) = value::as_str(left) else {
            return exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "'in <string>' requires string as left operand, not {}",
                    value::type_name(left)
                ),
            );
        };
        // Byte-wise substring search is equivalent to scalar-value search for
        // valid UTF-8 (a match always starts on a character boundary).
        s.contains(needle)
    } else if value::as_bytes(right).is_some() {
        // Copy before resolving the left operand: a `__buffer__`/`__index__`
        // implementation may mutate the receiver, and a held borrow would be
        // stale (and CPython raises `BufferError`).
        let haystack = value::as_bytes(right).unwrap_or_default().to_vec();
        let before = value::as_bytearray(right).map(|_| haystack.clone());
        // `int in bytes` tests one byte value; a bytes-like left operand
        // tests a subsequence. Both accept the buffer protocol. An
        // out-of-range integer (including an arbitrary-precision one) is a
        // `ValueError`, not a conversion overflow.
        let found = if value::as_bigint(left).is_some() {
            return exc::raise_with_message(exc::VALUE_ERROR, "byte must be in range(0, 256)");
        } else if let Some(index) = container::index_or_none(left) {
            if exc::pending() {
                return value::NONE;
            }
            if !(0..=255).contains(&index) {
                return exc::raise_with_message(exc::VALUE_ERROR, "byte must be in range(0, 256)");
            }
            haystack.contains(&(index as u8))
        } else if exc::pending() {
            return value::NONE;
        } else {
            match crate::core::methods::bytes_like_bytes(left) {
                Ok(Some(needle)) => {
                    if needle.is_empty() {
                        true
                    } else {
                        haystack
                            .windows(needle.len())
                            .any(|window| window == needle.as_slice())
                    }
                }
                Ok(None) => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!(
                            "a bytes-like object is required, not '{}'",
                            value::type_name(left)
                        ),
                    );
                }
                Err(error) => return error,
            }
        };
        // A `__buffer__` implementation may have resized the receiver while
        // the search operand was being converted.
        if let Some(before) = before {
            if value::as_bytearray(right).is_some_and(|now| now != &before) {
                return exc::raise_with_message(
                    exc::BUFFER_ERROR,
                    "bytearray changed size during iteration",
                );
            }
        }
        found
    } else if let Some(view) = value::as_memoryview(right) {
        if view.released {
            return exc::raise_with_message(exc::VALUE_ERROR, value::MEMORYVIEW_RELEASED);
        }
        let mut found = false;
        for index in 0..view.len() {
            match value::memoryview_get(view, index) {
                Ok(item) => {
                    if container::equals(item, left) {
                        found = true;
                        break;
                    }
                }
                Err(message) => return container::memoryview_error(message),
            }
        }
        found
    } else if let Some(view) = value::as_dict_view(right) {
        // Keys and items require a hashable operand, like a dict lookup.
        if view.kind != value::DictViewKind::Values && container::unhashable_name(left).is_some() {
            return exc::raise_with_message(
                TYPE_ERROR,
                &container::dict_key_unhashable_message(left),
            );
        }
        container::dict_view_contains(view, left)
    } else if value::set_data(right).is_some() {
        // A mutable set is accepted as a lookup key (CPython freezes it for
        // the probe); every other unhashable keeps the set-element TypeError.
        if let Some(err) = container::set_lookup_error(left) {
            return err;
        }
        container::set_contains_value(right, left)
    } else if let Some(bounds) = value::range_bounds(right) {
        match range_contains(&bounds, left) {
            Some(found) => found,
            // A user `__eq__` raised during the element-wise fallback.
            None => return value::NONE,
        }
    } else if value::as_class(right).is_some() {
        // A class object is an instance of its metaclass; `1 in Color` runs
        // `EnumType.__contains__`. Fall back to iteration when the metaclass
        // has no such slot.
        let metaclass = value::class_metaclass(right);
        let has_contains =
            metaclass != value::NONE && value::class_lookup(metaclass, "__contains__").is_some();
        if has_contains {
            let argument = [left];
            let result =
                crate::core::methods::metaclass_slot_call(right, "__contains__", &argument);
            if exc::pending() {
                return result;
            }
            return value::bool_value(value::truthy(result) != negate);
        }
        return match iter_search_contains(right, left) {
            Some(found) => value::bool_value(found != negate),
            None => value::NONE,
        };
    } else if value::as_instance(right).is_some() {
        // A class `__contains__` decides the membership, even when it is the
        // `None` sentinel: CPython's `sq_contains` slot then raises instead of
        // falling back to iteration ("`__contains__ = None` blocks the
        // fallback").
        let has_contains = value::instance_class_value(right)
            .and_then(|class| value::class_lookup(class, "__contains__"))
            .is_some();
        if has_contains {
            match instance_method_call(right, "__contains__", &[right, left]) {
                Some(result) => {
                    if exc::pending() {
                        return result;
                    }
                    return value::bool_value(value::truthy(result) != negate);
                }
                None => {
                    return exc::raise_with_message(
                        TYPE_ERROR,
                        &format!("'{}' object is not a container", value::type_name_of(right)),
                    )
                }
            }
        }
        // No `__contains__`: `_PySequence_IterSearch` iterates the object,
        // which also accepts the legacy `__getitem__` protocol.
        return match iter_search_contains(right, left) {
            Some(found) => value::bool_value(found != negate),
            None => value::NONE,
        };
    } else {
        // Non-native containers (iterators, generators, extension objects)
        // and non-containers: iterate, and report CPython's
        // "not a container or iterable" when `iter()` rejects the operand.
        return match iter_search_contains(right, left) {
            Some(found) => value::bool_value(found != negate),
            None => value::NONE,
        };
    };
    value::bool_value(found != negate)
}

/// `_PySequence_IterSearch(..., PY_ITERSEARCH_CONTAINS)`: walk `haystack` and
/// compare each item with identity-or-equality (`PyObject_RichCompareBool`).
///
/// A `TypeError` from `iter()` means the operand is neither a container nor
/// iterable; CPython replaces it with its container-specific message. Every
/// other failure (a user `__iter__`/`__next__` raising, for example)
/// propagates unchanged. `None` reports a pending exception.
fn iter_search_contains(haystack: i64, needle: i64) -> Option<bool> {
    let iterator = crate::iter::iter_new(haystack);
    if exc::pending() {
        if exc::pending_tag() == i64::from(TYPE_ERROR) {
            exc::clear();
            exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "argument of type '{}' is not a container or iterable",
                    value::type_name_of(haystack)
                ),
            );
        }
        return None;
    }
    loop {
        let mut item = value::NONE;
        if crate::iter::iter_next(iterator, &mut item) == 0 {
            return if exc::pending() { None } else { Some(false) };
        }
        if item == needle || container::equals(item, needle) {
            return Some(true);
        }
        if exc::pending() {
            return None;
        }
    }
}

/// `needle in range(start, stop, step)` with Python semantics.
///
/// Only exact `int`s (including `bool`) take CPython's arithmetic membership
/// path; every other object — a float, an `int` subclass instance, an
/// `ALWAYS_EQ`-style probe — is compared with the members element-wise by
/// rich equality, exactly like CPython's `_PySequence_IterSearch` fallback.
/// `None` means a comparison raised and the exception is pending.
fn range_contains(bounds: &value::RangeBounds, needle: i64) -> Option<bool> {
    if !value::is_exact_integer(needle) {
        return range_iter_search_contains(bounds, needle);
    }
    if let Some((start, stop, step)) = bounds.small() {
        if step == 0 {
            return Some(false);
        }
        // An exact `int` that does not fit `i64` cannot equal any member of an
        // `i64`-bounded range.
        let Some(candidate) = value::as_integer(needle) else {
            return Some(false);
        };
        let (start, stop, candidate) = (start as i128, stop as i128, candidate as i128);
        let in_bounds = if step > 0 {
            candidate >= start && candidate < stop
        } else {
            candidate <= start && candidate > stop
        };
        return Some(in_bounds && (candidate - start) % (step as i128) == 0);
    }
    // Arbitrary-precision membership: `start <= ob < stop` (reversed for a
    // negative step) and `(ob - start) % step == 0`, all exact.
    let Some(candidate) = value::to_bigint(needle) else {
        return Some(false);
    };
    Some(bounds.contains(&candidate))
}

/// `_PySequence_IterSearch(..., PY_ITERSEARCH_CONTAINS)` over a range.
///
/// The range is walked lazily, so no members are materialised; `None` reports
/// a pending exception from a user `__eq__`.
fn range_iter_search_contains(bounds: &value::RangeBounds, needle: i64) -> Option<bool> {
    let length = value::range_walk_len(bounds);
    let mut position: u128 = 0;
    while position < length {
        let Some(item) = value::range_member_at(bounds, position) else {
            break;
        };
        // `PyObject_RichCompareBool(item, needle, Py_EQ)`: an `int` subclass's
        // overridden `__eq__` decides, exactly as in CPython's search.
        if rich_equals(item, needle) {
            return Some(true);
        }
        if exc::pending() {
            return None;
        }
        position += 1;
    }
    Some(false)
}

/// Calls `a.__op__(b)` (or `b.__rop__(a)` when the left operand has no
/// implementation) for user-class operands. Returns `None` when neither side
/// defines the dunder, so the native operator path can continue.
pub(crate) fn instance_dunder_binop(a: i64, b: i64, op: &str, reflected: &str) -> Option<i64> {
    let a_class = value::as_instance(a).map(|state| state.class);
    let b_class = value::as_instance(b).map(|state| state.class);
    let mut checked_reverse = false;
    // CPython: a strict subclass on the right is asked first when it provides
    // a different reflected method than the left operand's class.
    if let (Some(left), Some(right)) = (a_class, b_class) {
        if left != right
            && value::is_subclass_of(right, left)
            && value::class_lookup_owner(right, reflected)
                != value::class_lookup_owner(left, reflected)
        {
            checked_reverse = true;
            if let Some(result) = instance_method_call(b, reflected, &[b, a]) {
                if exc::pending() || result != value::NOT_IMPLEMENTED {
                    return Some(result);
                }
            }
        }
    }
    if let Some(result) = instance_method_call(a, op, &[a, b]) {
        if !exc::pending() && result == value::NOT_IMPLEMENTED {
            // Fall through to the reflected method / native path.
        } else {
            return Some(result);
        }
    }
    if !checked_reverse {
        if let Some(result) = instance_method_call(b, reflected, &[b, a]) {
            return Some(result);
        }
    }
    None
}

/// Calls a normal user instance method with already-evaluated arguments.
fn call_native_class_method(function: i64, args: &[i64]) -> i64 {
    if value::as_function(function)
        .is_some_and(|f| matches!(f.body, value::FunctionBody::Native { .. }))
    {
        let Some(_recursion) = crate::fiber::enter_python_call() else {
            return crate::fiber::recursion_error();
        };
    }
    builtins::call(function, args.len(), args.as_ptr())
}

pub(crate) fn instance_method_call(instance: i64, name: &str, args: &[i64]) -> Option<i64> {
    // Builtin-payload subclasses (`class S(str)`, `class L(list)`, user
    // exception subclasses) carry their class on the object just like a plain
    // heap instance, so operator dispatch must reach their overrides too.
    let class = value::instance_class_value(instance)?;
    match value::class_lookup(class, name)? {
        value::ClassEntry::Method(MethodKind::Normal, function) => {
            // A native method with a declared signature and a full-argv entry
            // (`TypeVar.__or__`, for one. A class-body method with full
            // signature metadata, for example `types.MethodType.__eq__`, is
            // the same shape) is bound by the same user-method binder as a
            // generated method. Reaching it through `builtins::call` would
            // dispatch by its module/name pair and require a module-level spec
            // entry that operator-only slots do not have.
            if !value::function_signature(function).is_empty()
                && value::function_full_entry(function) != 0
            {
                let rest = args.get(1..).unwrap_or_default();
                Some(crate::core::methods::call_user_method(
                    instance,
                    class,
                    MethodKind::Normal,
                    function,
                    name,
                    rest,
                    &[],
                ))
            } else {
                Some(call_native_class_method(function, args))
            }
        }
        // A runtime class assignment (`C.__lt__ = fn`, which is how
        // `functools.total_ordering` installs the derived comparisons) lands in
        // the namespace overlay. CPython binds it exactly like a class-body
        // function, so operators must resolve it too.
        value::ClassEntry::Attr(entry) => {
            // A descriptor installed at run time (`unittest.mock`'s MagicProxy)
            // binds through `__get__`; a plain function class attribute binds
            // like a class-body method.
            if let Some(resolved) = crate::core::methods::descriptor_get(entry, instance, class) {
                if exc::pending() {
                    if exc::pending_tag() == i64::from(exc::ATTRIBUTE_ERROR) {
                        // A property getter raising AttributeError behaves as a
                        // missing special method for CPython's slot lookup.
                        exc::clear();
                        return None;
                    }
                    return Some(resolved);
                }
                let rest = args.get(1..).unwrap_or_default();
                return Some(builtins::call(resolved, rest.len(), rest.as_ptr()));
            }
            if value::as_function(entry).is_some() {
                if !value::function_signature(entry).is_empty()
                    && value::function_full_entry(entry) != 0
                {
                    let rest = args.get(1..).unwrap_or_default();
                    Some(crate::core::methods::call_user_method(
                        instance,
                        class,
                        MethodKind::Normal,
                        entry,
                        name,
                        rest,
                        &[],
                    ))
                } else {
                    Some(call_native_class_method(entry, args))
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `a + b` with full Python semantics (`__add__`/`__radd__`, big integers,
/// numeric promotion, container concatenation). The string accumulator's
/// generic path reuses it so `s += value` behaves exactly like `s + value`.
/// The bytes a buffer-protocol operand exports, for the `+` concatenation
/// paths (`bytearray + array.array`, `bytes + memoryview`).
pub(crate) fn byte_like_payload(v: i64) -> Option<Vec<u8>> {
    if let Some(bytes) = value::as_bytes(v) {
        return Some(bytes.to_vec());
    }
    if let Some(view) = value::as_memoryview(v) {
        return value::memoryview_bytes(view).ok();
    }
    crate::modules::array_mod::buffer_snapshot(v)
}

#[inline]
fn concat_plain_strs(left: value::PlainStrView, right: value::PlainStrView) -> i64 {
    match left.bytes.len().checked_add(right.bytes.len()) {
        Some(n) if n <= isize::MAX as usize => {
            let ascii = left.ascii && right.ascii;
            let char_len = if ascii {
                n
            } else {
                left.char_len.saturating_add(right.char_len)
            };
            value::str_alloc_concat_bytes(left.bytes, right.bytes, ascii, char_len)
        }
        _ => overflow(),
    }
}

pub(crate) fn add(a: i64, b: i64) -> i64 {
    if value::is_int(a) && value::is_int(b) {
        let x = a >> 3;
        let y = b >> 3;
        if let Some(sum) = x.checked_add(y) {
            return int_result(sum);
        }
    }
    // Plain `str + str` dominates string concatenation. Only KIND_STR values
    // take this path; `str` subclasses wrap instances and keep the dunder
    // protocol below.
    if let (Some(left), Some(right)) = (value::plain_str_view(a), value::plain_str_view(b)) {
        return concat_plain_strs(left, right);
    }
    // Only heap instances can define `__add__`/`__radd__`; skip the method
    // lookup for the scalar/container fast paths entirely.
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = instance_dunder_binop(a, b, "__add__", "__radd__") {
            // Both dunders declined: Python's operator protocol raises instead of
            // leaking the `NotImplemented` singleton to user code.
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error("+", a, b)
            } else {
                result
            };
        }
    }
    if let Some(((ar, ai), (br, bi))) = complex_operands(a, b) {
        return builtins::build_complex(ar + br, ai + bi);
    }
    if needs_bigint(a, b) {
        return big_add(a, b);
    }
    if let (Some(x), Some(y)) = (value::num_of(a), value::num_of(b)) {
        return match (x, y) {
            (Num::Int(p), Num::Int(q)) => match p.checked_add(q) {
                Some(n) => int_result(n),
                None => big_add(a, b),
            },
            (x, y) => value::float_new(to_f64(x) + to_f64(y)),
        };
    }
    if let (Some(s), Some(t)) = (value::as_str(a), value::as_str(b)) {
        return match s.len().checked_add(t.len()) {
            Some(n) if n <= isize::MAX as usize => {
                let mut out = String::with_capacity(n);
                out.push_str(s);
                out.push_str(t);
                value::str_alloc(out)
            }
            _ => overflow(),
        };
    }
    // `bytearray + bytes-like` keeps the mutable result type; `bytes +
    // bytearray` stays `bytes` (the generic branch below).
    if value::as_bytearray(a).is_some() {
        if let (Some(xs), Some(ys)) = (value::as_bytes(a), byte_like_payload(b)) {
            return match xs.len().checked_add(ys.len()) {
                Some(n) if n <= isize::MAX as usize => {
                    let mut out = Vec::with_capacity(n);
                    out.extend_from_slice(xs);
                    out.extend_from_slice(&ys);
                    value::bytearray_new(out)
                }
                _ => overflow(),
            };
        }
    }
    if value::as_bytes(a).is_some() {
        if let (Some(xs), Some(ys)) = (value::as_bytes(a), byte_like_payload(b)) {
            // `bytes + bytes-like` concatenates into a fresh bytes object;
            // `bytes + bytearray` stays `bytes`, and an `array.array` operand
            // contributes the bytes it exports.
            return match xs.len().checked_add(ys.len()) {
                Some(n) if n <= isize::MAX as usize => {
                    let mut out = Vec::with_capacity(n);
                    out.extend_from_slice(xs);
                    out.extend_from_slice(&ys);
                    value::bytes_new(out)
                }
                _ => overflow(),
            };
        }
    }
    if let (Some(xs), Some(ys)) = (value::as_tuple(a), value::as_tuple(b)) {
        // `tuple + tuple` concatenates into a fresh tuple.
        match xs.len().checked_add(ys.len()) {
            Some(n) if n <= isize::MAX as usize / std::mem::size_of::<i64>() => {
                let mut items = Vec::with_capacity(n);
                items.extend_from_slice(xs);
                items.extend_from_slice(ys);
                return value::tuple_new(items);
            }
            _ => return overflow(),
        }
    }
    if let (Some(xs), Some(ys)) = (value::as_list(a), value::as_list(b)) {
        // `list + list` concatenates into a fresh list.
        match xs.len().checked_add(ys.len()) {
            Some(n) if n <= isize::MAX as usize / std::mem::size_of::<i64>() => {
                let mut items = Vec::with_capacity(n);
                items.extend_from_slice(xs);
                items.extend_from_slice(ys);
                return value::list_new(items);
            }
            _ => return overflow(),
        }
    }
    // PEP 750: `Template + Template` merges the touching literal parts and
    // concatenates the interpolations; one template and one non-template is
    // a `TypeError` with CPython's wording.
    if let (Some(left), Some(right)) = (value::as_template(a), value::as_template(b)) {
        return crate::core::template::concat(left, right);
    }
    if let Some(raised) = crate::core::template::concat_mismatch(a, b) {
        return raised;
    }
    arithmetic_type_error("+", a, b)
}

/// `a - b` with full Python semantics (`__sub__`/`__rsub__`, big integers,
/// numeric promotion). Mirrors [`add`].
pub(crate) fn sub(a: i64, b: i64) -> i64 {
    if value::is_int(a) && value::is_int(b) {
        let x = a >> 3;
        let y = b >> 3;
        if let Some(result) = x.checked_sub(y) {
            return int_result(result);
        }
    }
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = instance_dunder_binop(a, b, "__sub__", "__rsub__") {
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error("-", a, b)
            } else {
                result
            };
        }
    }
    if let Some(((ar, ai), (br, bi))) = complex_operands(a, b) {
        return builtins::build_complex(ar - br, ai - bi);
    }
    if needs_bigint(a, b) {
        return big_sub(a, b);
    }
    if let (Some(x), Some(y)) = (value::num_of(a), value::num_of(b)) {
        return match (x, y) {
            (Num::Int(p), Num::Int(q)) => match p.checked_sub(q) {
                Some(n) => int_result(n),
                None => big_sub(a, b),
            },
            (x, y) => value::float_new(to_f64(x) - to_f64(y)),
        };
    }
    if value::set_data(a).is_some() || value::set_data(b).is_some() {
        if value::set_data(a).is_none() || value::set_data(b).is_none() {
            return arithmetic_type_error("-", a, b);
        }
        // Allocate first, then read both operands so they stay live roots
        // across the collection that the allocation may trigger.
        let result = value::set_new(Vec::new());
        let xs = value::as_set(a).unwrap_or(&[]);
        let ys = value::as_set(b).unwrap_or(&[]);
        let probe = container::SetProbe::new(ys);
        for &item in xs {
            if !probe.contains(item) {
                container::insert_set_item(result, item);
            }
        }
        return result;
    }
    arithmetic_type_error("-", a, b)
}

/// Sequence values whose `* int` repetition needs an index-sized count.
fn is_repeatable(v: i64) -> bool {
    value::as_str(v).is_some()
        || value::as_bytes(v).is_some()
        || value::as_list(v).is_some()
        || value::as_tuple(v).is_some()
}

/// Repeat count for `sequence * n`: exact integers, or any object defining
/// `__index__` (CPython converts through `PyNumber_AsSsize_t`). `None` means
/// "not an index"; a pending exception from the user method wins.
fn repeat_count(v: i64) -> Option<i64> {
    if let Some(n) = value::as_integer(v) {
        return Some(n);
    }
    crate::core::container::index_or_none(v)
}

fn mul(a: i64, b: i64) -> i64 {
    if value::is_int(a) && value::is_int(b) {
        let x = a >> 3;
        let y = b >> 3;
        if let Some(result) = x.checked_mul(y) {
            return int_result(result);
        }
    }
    // User classes (including sequence wrappers) define `__mul__`/`__rmul__`;
    // the operator protocol takes precedence over the native repeat paths.
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = instance_dunder_binop(a, b, "__mul__", "__rmul__") {
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error("*", a, b)
            } else {
                result
            };
        }
    }
    if let Some(((ar, ai), (br, bi))) = complex_operands(a, b) {
        return builtins::build_complex(ar * br - ai * bi, ar * bi + ai * br);
    }
    if needs_bigint(a, b) {
        if let Some(result) = big_mul(a, b) {
            return result;
        }
        // A sequence paired with a BigInt count cannot be repeated: the count
        // does not fit an index-sized integer.
        if is_repeatable(a) || is_repeatable(b) {
            return overflow();
        }
        return arithmetic_type_error("*", a, b);
    }
    if let (Some(x), Some(y)) = (value::num_of(a), value::num_of(b)) {
        return match (x, y) {
            (Num::Int(p), Num::Int(q)) => match p.checked_mul(q) {
                Some(n) => int_result(n),
                None => big_mul(a, b).unwrap_or_else(overflow),
            },
            (x, y) => value::float_new(to_f64(x) * to_f64(y)),
        };
    }
    // `str * int` / `int * str` (bool counts as 0/1).
    if let (Some(s), Some(n)) = (value::as_str(a), repeat_count(b)) {
        return repeat_str(s, n);
    }
    if let (Some(n), Some(s)) = (repeat_count(a), value::as_str(b)) {
        return repeat_str(s, n);
    }
    // `bytearray * int` / `int * bytearray` (checked before the bytes-like
    // form so the result type stays mutable).
    if let (Some(bytes), Some(n)) = (value::as_bytearray(a), repeat_count(b)) {
        return repeat_bytearray(bytes, n);
    }
    if let (Some(n), Some(bytes)) = (repeat_count(a), value::as_bytearray(b)) {
        return repeat_bytearray(bytes, n);
    }
    // `bytes * int` / `int * bytes`. An exact bytes object is returned
    // unchanged for `* 1` (CPython preserves identity), while subclasses and
    // other counts produce a fresh object.
    if let (Some(bytes), Some(n)) = (value::as_bytes(a), repeat_count(b)) {
        if n == 1 && value::as_bytearray(a).is_none() && value::instance_class_value(a).is_none() {
            return a;
        }
        return repeat_bytes(bytes, n);
    }
    if let (Some(n), Some(bytes)) = (repeat_count(a), value::as_bytes(b)) {
        if n == 1 && value::as_bytearray(b).is_none() && value::instance_class_value(b).is_none() {
            return b;
        }
        return repeat_bytes(bytes, n);
    }
    // `list * int` / `int * list`.
    if let (Some(items), Some(n)) = (value::as_list(a), repeat_count(b)) {
        return repeat_list(items, n);
    }
    if let (Some(n), Some(items)) = (repeat_count(a), value::as_list(b)) {
        return repeat_list(items, n);
    }
    // `tuple * int` / `int * tuple`. An exact tuple is returned unchanged for
    // `* 1` (CPython preserves identity).
    if let (Some(items), Some(n)) = (value::as_tuple(a), repeat_count(b)) {
        if n == 1 && value::instance_class_value(a).is_none() {
            return a;
        }
        return repeat_tuple(items, n);
    }
    if let (Some(n), Some(items)) = (repeat_count(a), value::as_tuple(b)) {
        if n == 1 && value::instance_class_value(b).is_none() {
            return b;
        }
        return repeat_tuple(items, n);
    }
    arithmetic_type_error("*", a, b)
}

/// `a @ b` / `a @= b`.
///
/// The operator is a protocol hook first: a user `__matmul__` on the left
/// operand, then `__rmatmul__` on the right one. `@=` additionally tries the
/// left operand's `__imatmul__` before those reflected forms, like CPython.
/// Scalar operands (int/float/bool/BigInt) fall back to multiplication so
/// numpy-style scalar products work; every other operand pair raises the
/// standard tagged `TypeError`.
fn matmul(a: i64, b: i64, inplace: bool) -> i64 {
    if inplace {
        if let Some(result) = instance_method_call(a, "__imatmul__", &[a, b]) {
            if exc::pending() || result != value::NOT_IMPLEMENTED {
                return result;
            }
        }
    }
    if let Some(result) = instance_dunder_binop(a, b, "__matmul__", "__rmatmul__") {
        return if result == value::NOT_IMPLEMENTED && !exc::pending() {
            arithmetic_type_error(if inplace { "@=" } else { "@" }, a, b)
        } else {
            result
        };
    }
    let numeric = |v: i64| value::num_of(v).is_some() || value::is_bigint(v);
    if numeric(a) && numeric(b) {
        return mul(a, b);
    }
    arithmetic_type_error(if inplace { "@=" } else { "@" }, a, b)
}

fn repeat_str(s: &str, n: i64) -> i64 {
    if n <= 0 || s.is_empty() {
        return value::str_alloc(String::new());
    }
    let count = n as usize;
    match s.len().checked_mul(count) {
        Some(total) if total <= isize::MAX as usize => {
            let mut out = String::new();
            // `String::with_capacity` aborts on an unfulfillable request;
            // CPython reports `MemoryError` instead.
            if out.try_reserve_exact(total).is_err() {
                return memory_error();
            }
            for _ in 0..count {
                out.push_str(s);
            }
            value::str_alloc(out)
        }
        _ => overflow(),
    }
}

fn repeat_bytes(bytes: &[u8], n: i64) -> i64 {
    if n <= 0 || bytes.is_empty() {
        return value::bytes_new(Vec::new());
    }
    let count = n as usize;
    match bytes.len().checked_mul(count) {
        Some(total) if total <= isize::MAX as usize => {
            let mut out = Vec::new();
            if out.try_reserve_exact(total).is_err() {
                return memory_error();
            }
            for _ in 0..count {
                out.extend_from_slice(bytes);
            }
            value::bytes_new(out)
        }
        _ => overflow(),
    }
}

/// `bytearray * int` / `int * bytearray`: the repetition stays mutable.
fn repeat_bytearray(bytes: &[u8], n: i64) -> i64 {
    if n <= 0 || bytes.is_empty() {
        return value::bytearray_new(Vec::new());
    }
    let count = n as usize;
    match bytes.len().checked_mul(count) {
        Some(total) if total <= isize::MAX as usize => {
            let mut out = Vec::new();
            if out.try_reserve_exact(total).is_err() {
                return memory_error();
            }
            if bytes.len() == 1 {
                // Single-byte fills dominate `bytearray([x]) * n`; one
                // capacity-checked fill replaces `n` slice copies.
                // SAFETY: `try_reserve_exact(total)` reserved `total` writable
                // bytes, and the fill initialises exactly those bytes.
                unsafe {
                    out.set_len(total);
                    std::ptr::write_bytes(out.as_mut_ptr(), bytes[0], total);
                }
            } else {
                out.extend_from_slice(bytes);
                // Grow by copying the filled prefix into the spare capacity:
                // O(log n) bulk copies instead of `count` small extensions.
                while out.len() < total {
                    let remaining = total - out.len();
                    let chunk = remaining.min(out.len());
                    out.extend_from_within(..chunk);
                }
            }
            value::bytearray_new(out)
        }
        _ => overflow(),
    }
}

fn repeat_list(items: &[i64], n: i64) -> i64 {
    if n <= 0 || items.is_empty() {
        return value::list_new(Vec::new());
    }
    let count = n as usize;
    match items.len().checked_mul(count) {
        Some(total) if total <= isize::MAX as usize / std::mem::size_of::<i64>() => {
            let mut out = Vec::new();
            if out.try_reserve_exact(total).is_err() {
                return memory_error();
            }
            for _ in 0..count {
                out.extend_from_slice(items);
            }
            value::list_new(out)
        }
        _ => overflow(),
    }
}

fn repeat_tuple(items: &[i64], n: i64) -> i64 {
    if n <= 0 || items.is_empty() {
        return value::tuple_new(Vec::new());
    }
    let count = n as usize;
    match items.len().checked_mul(count) {
        Some(total) if total <= isize::MAX as usize / std::mem::size_of::<i64>() => {
            let mut out = Vec::new();
            if out.try_reserve_exact(total).is_err() {
                return memory_error();
            }
            for _ in 0..count {
                out.extend_from_slice(items);
            }
            value::tuple_new(out)
        }
        _ => overflow(),
    }
}

fn div(a: i64, b: i64) -> i64 {
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = instance_dunder_binop(a, b, "__truediv__", "__rtruediv__") {
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error("/", a, b)
            } else {
                result
            };
        }
    }
    if let Some(result) = complex_divide(a, b) {
        return result;
    }
    // Exact integer true division: both operands are converted with CPython's
    // correctly rounded integer-ratio algorithm (operands above 2**53 or heap
    // BigInts cannot be rounded independently without changing the result).
    if let (Some(x), Some(y)) = (value::as_integer(a), value::as_integer(b)) {
        if y == 0 {
            return zero_div("division by zero");
        }
        if x.unsigned_abs() <= (1u64 << 53) && y.unsigned_abs() <= (1u64 << 53) {
            return value::float_new(x as f64 / y as f64);
        }
        return match bigint_ratio_to_f64(&BigInt::from(x), &BigInt::from(y)) {
            Some(quotient) => value::float_new(quotient),
            None => exc::raise_with_message(
                OVERFLOW_ERROR,
                "integer division result too large for a float",
            ),
        };
    }
    if needs_bigint(a, b) {
        return big_div(a, b);
    }
    if let (Some(x), Some(y)) = (value::num_of(a), value::num_of(b)) {
        let denom = to_f64(y);
        if denom == 0.0 {
            return zero_div("division by zero");
        }
        return value::float_new(to_f64(x) / denom);
    }
    arithmetic_type_error("/", a, b)
}

/// Divides two exact nonzero integers and returns the correctly rounded `f64`
/// (round-to-nearest, ties-to-even). `None` when the quotient overflows the
/// finite `f64` range.
fn bigint_ratio_to_f64(numerator: &BigInt, denominator: &BigInt) -> Option<f64> {
    let negative = (numerator.sign() == Sign::Minus) ^ (denominator.sign() == Sign::Minus);
    if numerator.sign() == Sign::NoSign {
        return Some(if negative { -0.0 } else { 0.0 });
    }
    let a = BigInt::from(numerator.magnitude().clone());
    let b = BigInt::from(denominator.magnitude().clone());
    let bits_a = a.magnitude().bits() as i64;
    let bits_b = b.magnitude().bits() as i64;
    let mut exponent = bits_a - bits_b;
    let at_least_power = if exponent >= 0 {
        (&b << exponent as u32) <= a
    } else {
        (&a << (-exponent) as u32) >= b
    };
    if !at_least_power {
        exponent -= 1;
    }
    let sign_bit = if negative { 1u64 << 63 } else { 0 };
    let round_quotient = |q: BigInt, r: BigInt, divisor: &BigInt| -> Option<u64> {
        let mut q = q.to_u64()?;
        let twice = r << 1u32;
        let cmp = twice.cmp(divisor);
        if cmp == Ordering::Greater || (cmp == Ordering::Equal && q & 1 == 1) {
            q = q.checked_add(1)?;
        }
        Some(q)
    };
    if exponent < -1022 {
        // Subnormal range: the significand counts units of 2**-1074.
        if exponent < -1075 {
            return Some(if negative { -0.0 } else { 0.0 });
        }
        let scaled = &a << 1074u32;
        let quotient = &scaled / &b;
        let remainder = &scaled % &b;
        let q = round_quotient(quotient, remainder, &b)?;
        // q <= 2**52; when it equals 2**52 the bits naturally encode the
        // smallest normal number (biased exponent 1, zero fraction).
        return Some(f64::from_bits(sign_bit | q));
    }
    let shift = 52 - exponent;
    let (scaled_numerator, scaled_denominator) = if shift >= 0 {
        (&a << shift as u32, b.clone())
    } else {
        (a.clone(), &b << (-shift) as u32)
    };
    let quotient = &scaled_numerator / &scaled_denominator;
    let remainder = &scaled_numerator % &scaled_denominator;
    let mut significand = round_quotient(quotient, remainder, &scaled_denominator)?;
    if significand == (1u64 << 53) {
        significand >>= 1;
        exponent += 1;
    }
    if exponent > 1023 {
        return None;
    }
    let fraction = significand & ((1u64 << 52) - 1);
    let biased = (exponent + 1023) as u64;
    Some(f64::from_bits(sign_bit | (biased << 52) | fraction))
}

fn floor_div(a: i64, b: i64) -> i64 {
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = instance_dunder_binop(a, b, "__floordiv__", "__rfloordiv__") {
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error("//", a, b)
            } else {
                result
            };
        }
    }
    if needs_bigint(a, b) {
        return big_floor_div(a, b);
    }
    match (value::num_of(a), value::num_of(b)) {
        (Some(Num::Int(p)), Some(Num::Int(q))) => {
            if q == 0 {
                return zero_div("division by zero");
            }
            let (Some(quo), Some(rem)) = (p.checked_div(q), p.checked_rem(q)) else {
                // `i64::MIN / -1` is the one truncated case that does not fit;
                // the exact value is representable as a BigInt.
                return big_floor_div(a, b);
            };
            // Python floors towards negative infinity; `Rust`'s `/` truncates.
            let floored = if rem != 0 && ((rem < 0) != (q < 0)) {
                match quo.checked_sub(1) {
                    Some(n) => n,
                    None => return big_floor_div(a, b),
                }
            } else {
                quo
            };
            int_result(floored)
        }
        (Some(x), Some(y)) => {
            let vx = to_f64(x);
            let wx = to_f64(y);
            if wx == 0.0 {
                return zero_div("division by zero");
            }
            // CPython's `float_floor_div`: split into integral quotient and
            // `fmod` remainder so infinities and signed zeros match exactly.
            let mod_ = vx % wx;
            let mut div = (vx - mod_) / wx;
            if mod_ != 0.0 && (wx < 0.0) != (mod_ < 0.0) {
                div -= 1.0;
            }
            let floored = if div != 0.0 {
                let mut f = div.floor();
                if div - f > 0.5 {
                    f += 1.0;
                }
                f
            } else {
                0.0_f64.copysign(vx / wx)
            };
            value::float_new(floored)
        }
        _ => arithmetic_type_error("//", a, b),
    }
}

fn modulo(a: i64, b: i64) -> i64 {
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = instance_dunder_binop(a, b, "__mod__", "__rmod__") {
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error("%", a, b)
            } else {
                result
            };
        }
    }
    if needs_bigint(a, b) {
        return big_modulo(a, b);
    }
    match (value::num_of(a), value::num_of(b)) {
        (Some(Num::Int(p)), Some(Num::Int(q))) => {
            if q == 0 {
                return zero_div("division by zero");
            }
            let Some(rem) = p.checked_rem(q) else {
                // `i64::MIN % -1` is zero although the primitive overflows.
                return big_modulo(a, b);
            };
            let adjusted = if rem != 0 && ((rem < 0) != (q < 0)) {
                match rem.checked_add(q) {
                    Some(n) => n,
                    None => return big_modulo(a, b),
                }
            } else {
                rem
            };
            int_result(adjusted)
        }
        (Some(x), Some(y)) => {
            let denom = to_f64(y);
            if denom == 0.0 {
                return zero_div("division by zero");
            }
            let mut rem = to_f64(x) % denom;
            if rem != 0.0 {
                if (rem < 0.0) != (denom < 0.0) {
                    rem += denom;
                }
            } else {
                rem = 0.0_f64.copysign(denom);
            }
            value::float_new(rem)
        }
        _ => arithmetic_type_error("%", a, b),
    }
}

fn pow(a: i64, b: i64) -> i64 {
    // `**` is a protocol hook first, like `+`: a user `__pow__` on the left
    // operand, then `__rpow__` on the right one. This makes
    // `None ** TestRpow()` invoke `TestRpow.__rpow__(None)` (test_pow's
    // test_bug643260) instead of rejecting the operands outright.
    if value::as_instance(a).is_some() || value::as_instance(b).is_some() {
        if let Some(result) = instance_dunder_binop(a, b, "__pow__", "__rpow__") {
            // Both dunders declined: Python's operator protocol raises instead
            // of leaking the `NotImplemented` singleton to user code.
            return if result == value::NOT_IMPLEMENTED && !exc::pending() {
                arithmetic_type_error("**", a, b)
            } else {
                result
            };
        }
    }
    if let Some(result) = complex_pow(a, b) {
        return result;
    }
    if needs_bigint(a, b) {
        return big_pow(a, b);
    }
    match (value::num_of(a), value::num_of(b)) {
        (Some(Num::Int(base)), Some(Num::Int(exp))) => {
            if exp >= 0 {
                int_pow(base, exp as u64)
            } else {
                float_pow(base as f64, exp as f64)
            }
        }
        (Some(x), Some(y)) => float_pow(to_f64(x), to_f64(y)),
        _ => arithmetic_type_error("**", a, b),
    }
}

fn int_pow(base: i64, exp: u64) -> i64 {
    // The exponent is shifted inside the loop; promotion needs the original.
    let original_exp = BigInt::from(exp);
    let mut exp = exp;
    let mut acc: i64 = 1;
    let mut factor = base;
    while exp > 0 {
        if exp & 1 == 1 {
            match acc.checked_mul(factor) {
                Some(v) => acc = v,
                None => return big_int_pow(BigInt::from(base), original_exp.clone()),
            }
        }
        exp >>= 1;
        if exp > 0 {
            match factor.checked_mul(factor) {
                Some(v) => factor = v,
                // The squared factor is a factor of the final result, so the
                // exact product no longer fits the tagged range.
                None => return big_int_pow(BigInt::from(base), original_exp.clone()),
            }
        }
    }
    int_result(acc)
}

fn float_pow(base: f64, exp: f64) -> i64 {
    if base == 0.0 && exp < 0.0 && exp.is_finite() {
        return zero_div("zero to a negative power");
    }
    if base.is_finite() && base < 0.0 && exp.is_finite() && exp.fract() != 0.0 {
        let modulus = (-base).powf(exp);
        if modulus.is_infinite() {
            return exc::raise_with_message(OVERFLOW_ERROR, "complex exponentiation");
        }
        let phase = std::f64::consts::PI * exp;
        return builtins::build_complex(modulus * phase.cos(), modulus * phase.sin());
    }
    let result = base.powf(exp);
    if base.is_finite() && exp.is_finite() && result.is_infinite() {
        return exc::raise_with_message(OVERFLOW_ERROR, "(34, 'Numerical result out of range')");
    }
    value::float_new(result)
}

// -------------------------------------------------------------------------
// Arbitrary-precision integer operations
// -------------------------------------------------------------------------

/// Converts a numeric operand to `f64`; `None` when an integer operand is too
/// large (the caller raises `OverflowError`, like CPython).
fn big_operand_to_f64(operand: &BigOperand) -> Option<f64> {
    match operand {
        BigOperand::Int(n) => value::bigint_to_f64(n),
        BigOperand::Float(f) => Some(*f),
    }
}

/// Truncating integer division and remainder (Rust/`C` semantics: the
/// quotient rounds toward zero and the remainder takes the dividend's sign).
fn big_trunc_div_rem(left: &BigInt, right: &BigInt) -> (BigInt, BigInt) {
    (left / right, left % right)
}

/// Floored quotient and remainder for exact integers (Python's `divmod`
/// sign rules): the quotient rounds toward negative infinity and the
/// remainder takes the divisor's sign.
pub(crate) fn integer_floor_divmod(left: &BigInt, right: &BigInt) -> (BigInt, BigInt) {
    let (quotient, remainder) = big_trunc_div_rem(left, right);
    if remainder.sign() != Sign::NoSign && remainder.sign() != right.sign() {
        (quotient - BigInt::from(1), remainder + right)
    } else {
        (quotient, remainder)
    }
}

fn big_add(a: i64, b: i64) -> i64 {
    match (big_operand(a), big_operand(b)) {
        (Some(BigOperand::Int(x)), Some(BigOperand::Int(y))) => value::bigint_new(x + y),
        (Some(BigOperand::Int(x)), Some(BigOperand::Float(y))) => match value::bigint_to_f64(&x) {
            Some(f) => value::float_new(f + y),
            None => float_overflow(),
        },
        (Some(BigOperand::Float(x)), Some(BigOperand::Int(y))) => match value::bigint_to_f64(&y) {
            Some(f) => value::float_new(x + f),
            None => float_overflow(),
        },
        (Some(BigOperand::Float(x)), Some(BigOperand::Float(y))) => value::float_new(x + y),
        _ => arithmetic_type_error("+", a, b),
    }
}

fn big_sub(a: i64, b: i64) -> i64 {
    match (big_operand(a), big_operand(b)) {
        (Some(BigOperand::Int(x)), Some(BigOperand::Int(y))) => value::bigint_new(x - y),
        (Some(BigOperand::Int(x)), Some(BigOperand::Float(y))) => match value::bigint_to_f64(&x) {
            Some(f) => value::float_new(f - y),
            None => float_overflow(),
        },
        (Some(BigOperand::Float(x)), Some(BigOperand::Int(y))) => match value::bigint_to_f64(&y) {
            Some(f) => value::float_new(x - f),
            None => float_overflow(),
        },
        (Some(BigOperand::Float(x)), Some(BigOperand::Float(y))) => value::float_new(x - y),
        _ => arithmetic_type_error("-", a, b),
    }
}

/// Exact product, or `None` when `a`/`b` is not numeric (the caller decides
/// between the sequence-repetition error and `TypeError`).
fn big_mul(a: i64, b: i64) -> Option<i64> {
    Some(match (big_operand(a)?, big_operand(b)?) {
        (BigOperand::Int(x), BigOperand::Int(y)) => value::bigint_new(x * y),
        (BigOperand::Int(x), BigOperand::Float(y)) => match value::bigint_to_f64(&x) {
            Some(f) => value::float_new(f * y),
            None => float_overflow(),
        },
        (BigOperand::Float(x), BigOperand::Int(y)) => match value::bigint_to_f64(&y) {
            Some(f) => value::float_new(x * f),
            None => float_overflow(),
        },
        (BigOperand::Float(x), BigOperand::Float(y)) => value::float_new(x * y),
    })
}

fn big_div(a: i64, b: i64) -> i64 {
    match (big_operand(a), big_operand(b)) {
        (Some(BigOperand::Int(x)), Some(BigOperand::Int(y))) => {
            if y.sign() == Sign::NoSign {
                return zero_div("division by zero");
            }
            match bigint_ratio_to_f64(&x, &y) {
                Some(quotient) => value::float_new(quotient),
                None => exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "integer division result too large for a float",
                ),
            }
        }
        (Some(BigOperand::Int(x)), Some(BigOperand::Float(y))) => {
            if y == 0.0 {
                return zero_div("division by zero");
            }
            match value::bigint_to_f64(&x) {
                Some(f) => value::float_new(f / y),
                None => float_overflow(),
            }
        }
        (Some(BigOperand::Float(x)), Some(BigOperand::Int(y))) => {
            if y.sign() == Sign::NoSign {
                return zero_div("division by zero");
            }
            match value::bigint_to_f64(&y) {
                Some(denominator) => value::float_new(x / denominator),
                None => float_overflow(),
            }
        }
        (Some(BigOperand::Float(x)), Some(BigOperand::Float(y))) => {
            if y == 0.0 {
                return zero_div("division by zero");
            }
            value::float_new(x / y)
        }
        _ => arithmetic_type_error("/", a, b),
    }
}

fn big_floor_div(a: i64, b: i64) -> i64 {
    match (big_operand(a), big_operand(b)) {
        (Some(BigOperand::Int(p)), Some(BigOperand::Int(q))) => {
            if q.sign() == Sign::NoSign {
                return zero_div("division by zero");
            }
            let (quotient, _) = integer_floor_divmod(&p, &q);
            value::bigint_new(quotient)
        }
        (Some(x), Some(y)) => {
            let Some(denominator) = big_operand_to_f64(&y) else {
                return float_overflow();
            };
            if denominator == 0.0 {
                return zero_div("division by zero");
            }
            let Some(numerator) = big_operand_to_f64(&x) else {
                return float_overflow();
            };
            value::float_new((numerator / denominator).floor())
        }
        _ => arithmetic_type_error("//", a, b),
    }
}

fn big_modulo(a: i64, b: i64) -> i64 {
    match (big_operand(a), big_operand(b)) {
        (Some(BigOperand::Int(p)), Some(BigOperand::Int(q))) => {
            if q.sign() == Sign::NoSign {
                return zero_div("division by zero");
            }
            let (_, remainder) = integer_floor_divmod(&p, &q);
            value::bigint_new(remainder)
        }
        (Some(x), Some(y)) => {
            let Some(denominator) = big_operand_to_f64(&y) else {
                return float_overflow();
            };
            if denominator == 0.0 {
                return zero_div("division by zero");
            }
            let Some(numerator) = big_operand_to_f64(&x) else {
                return float_overflow();
            };
            let mut remainder = numerator % denominator;
            if remainder != 0.0 {
                if (remainder < 0.0) != (denominator < 0.0) {
                    remainder += denominator;
                }
            } else {
                remainder = 0.0_f64.copysign(denominator);
            }
            value::float_new(remainder)
        }
        _ => arithmetic_type_error("%", a, b),
    }
}

fn big_bitwise(op: u32, a: i64, b: i64) -> i64 {
    let symbol = match op {
        OP_BIT_AND => "&",
        OP_BIT_OR => "|",
        _ => "^",
    };
    match (big_operand(a), big_operand(b)) {
        (Some(BigOperand::Int(x)), Some(BigOperand::Int(y))) => {
            let result = match op {
                OP_BIT_AND => x & y,
                OP_BIT_OR => x | y,
                _ => x ^ y,
            };
            value::bigint_new(result)
        }
        _ => arithmetic_type_error(symbol, a, b),
    }
}

fn big_shift(a: i64, b: i64, left: bool) -> i64 {
    let symbol = if left { "<<" } else { ">>" };
    let (Some(base), Some(count)) = (value::to_bigint(a), value::to_bigint(b)) else {
        return arithmetic_type_error(symbol, a, b);
    };
    if count.sign() == Sign::Minus {
        return exc::raise_with_message(exc::VALUE_ERROR, "negative shift count");
    }
    if left {
        if base.sign() == Sign::NoSign {
            return int_result(0);
        }
        let Some(shift) = count.to_usize() else {
            return overflow();
        };
        // Cap promoted results instead of exhausting memory; CPython raises
        // `OverflowError`/`MemoryError` for shifts of this size as well.
        if base.bits().saturating_add(shift as u64) > MAX_BIGINT_BITS {
            return overflow();
        }
        value::bigint_new(base << shift)
    } else {
        // Right shifts saturate like Python's arithmetic shift when the count
        // is enormous.
        let Some(shift) = count.to_usize() else {
            return int_result(if base.sign() == Sign::Minus { -1 } else { 0 });
        };
        value::bigint_new(base >> shift)
    }
}

fn big_pow(a: i64, b: i64) -> i64 {
    match (big_operand(a), big_operand(b)) {
        (Some(BigOperand::Int(base)), Some(BigOperand::Int(exp))) => big_int_pow(base, exp),
        (Some(x), Some(y)) => {
            let Some(base) = big_operand_to_f64(&x) else {
                return float_overflow();
            };
            let Some(exp) = big_operand_to_f64(&y) else {
                return float_overflow();
            };
            float_pow(base, exp)
        }
        _ => arithmetic_type_error("**", a, b),
    }
}

/// `base ** exp` for exact integers, with Python's rules: `n ** 0 == 1`,
/// negative exponents produce a float and huge exponents raise
/// `OverflowError` unless the base makes the result trivial.
fn big_int_pow(base: BigInt, exp: BigInt) -> i64 {
    if exp.sign() == Sign::NoSign {
        return int_result(1);
    }
    if exp.sign() == Sign::Minus {
        let Some(base) = value::bigint_to_f64(&base) else {
            return float_overflow();
        };
        let exp = value::bigint_to_f64(&exp).unwrap_or(f64::NEG_INFINITY);
        return float_pow(base, exp);
    }
    if base.sign() == Sign::NoSign {
        return int_result(0);
    }
    let one = BigInt::from(1);
    if base == one {
        return int_result(1);
    }
    if base == -&one {
        let odd = (&exp & &one) == one;
        return int_result(if odd { -1 } else { 1 });
    }
    let Some(exp) = exp.to_u32() else {
        return overflow();
    };
    // The result-size bound is authoritative: the iteration count is
    // logarithmic, so a large exponent whose result still fits the bigint
    // budget (for example `2 ** 1234567`) is valid.
    if (base.bits() as u128) * (exp as u128) > MAX_BIGINT_BITS as u128 {
        return overflow();
    }
    value::bigint_new(big_pow_small(base, exp))
}

/// Exponentiation by squaring over `BigInt`.
fn big_pow_small(mut base: BigInt, mut exp: u32) -> BigInt {
    let mut acc = BigInt::from(1);
    while exp > 0 {
        if exp & 1 == 1 {
            acc *= &base;
        }
        exp >>= 1;
        if exp > 0 {
            base = &base * &base;
        }
    }
    acc
}

/// Exact numeric ordering for operands that may exceed `i64`; `None` means
/// unordered (NaN).
fn cmp_big(a: BigOperand, b: BigOperand) -> Option<Ordering> {
    match (a, b) {
        (BigOperand::Int(x), BigOperand::Int(y)) => Some(x.cmp(&y)),
        (BigOperand::Float(x), BigOperand::Float(y)) => x.partial_cmp(&y),
        (BigOperand::Int(x), BigOperand::Float(y)) => value::bigint_cmp_f64(&x, y),
        (BigOperand::Float(x), BigOperand::Int(y)) => {
            value::bigint_cmp_f64(&y, x).map(Ordering::reverse)
        }
    }
}

// -------------------------------------------------------------------------
// Comparisons
// -------------------------------------------------------------------------

/// How one class namespace supplies a rich-comparison dunder.
enum RichMethod {
    /// The class (and its non-`object` ancestors) does not provide it, or the
    /// only provider is `object`, whose identity defaults are modelled by
    /// [`instance_comparison`]'s final fallback instead.
    Missing,
    /// The name is bound to a non-callable value (`__eq__ = None`). CPython's
    /// slot wrapper still calls it, so the operator raises `TypeError`
    /// instead of quietly falling through to the reflected operand.
    Blocked(i64),
    /// A method, or a function assigned at runtime (`C.__eq__ = fn`), which
    /// binds like a class-body method.
    Callable,
}

/// Resolves a rich-comparison dunder on `instance`'s type, bypassing the
/// instance dictionary like CPython's slot lookup.
fn rich_method(instance: i64, name: &str) -> RichMethod {
    let Some(state) = value::as_instance(instance) else {
        return RichMethod::Missing;
    };
    let class = state.class;
    match value::class_lookup_owner(class, name) {
        // `object.__eq__`/`object.__ne__` return NotImplemented in CPython;
        // Hydro implements their identity result directly, so treat them as
        // absent and keep the final identity fallback here.
        None => RichMethod::Missing,
        Some(owner) if value::is_object_class(owner) => RichMethod::Missing,
        Some(_) => match value::class_lookup(class, name) {
            Some(value::ClassEntry::Method(..)) => RichMethod::Callable,
            Some(value::ClassEntry::Attr(entry))
                if value::as_function(entry).is_some()
                    || value::as_descriptor(entry).is_some()
                    || value::as_instance(entry).is_some_and(|state| {
                        value::class_lookup(state.class, "__get__").is_some()
                    }) =>
            {
                RichMethod::Callable
            }
            Some(value::ClassEntry::Attr(entry)) => RichMethod::Blocked(entry),
            None => RichMethod::Missing,
        },
    }
}

fn not_callable(entry: i64) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!("'{}' object is not callable", value::type_name(entry)),
    )
}

/// Calls one rich-comparison dunder on `instance` with `other` as its second
/// argument. Returns `NOT_IMPLEMENTED` when the class provides no opinion.
fn call_rich_method(instance: i64, name: &str, other: i64) -> i64 {
    match rich_method(instance, name) {
        RichMethod::Missing => value::NOT_IMPLEMENTED,
        RichMethod::Blocked(entry) => not_callable(entry),
        RichMethod::Callable => instance_method_call(instance, name, &[instance, other])
            .unwrap_or(value::NOT_IMPLEMENTED),
    }
}

/// One operand's attempt at a rich comparison. `op` is the operation that
/// operand sees, so the reflected operand receives the swapped operation.
///
/// `!=` is the only operator with a default that delegates: when `__ne__` is
/// inherited (not overridden) it calls `__eq__` and negates its result, but
/// only when `__eq__` produced a value. An overridden `__ne__` that returns
/// `NotImplemented` ends the attempt, exactly like CPython.
fn rich_compare_method(instance: i64, other: i64, op: u32) -> i64 {
    if op != OP_NE {
        return call_rich_method(instance, comparison_method_name(op), other);
    }
    match rich_method(instance, "__ne__") {
        RichMethod::Callable => call_rich_method(instance, "__ne__", other),
        RichMethod::Blocked(entry) => not_callable(entry),
        RichMethod::Missing => {
            let equal = call_rich_method(instance, "__eq__", other);
            if exc::pending() || equal == value::NOT_IMPLEMENTED {
                equal
            } else {
                value::bool_value(!value::truthy(equal))
            }
        }
    }
}

fn comparison_method_name(op: u32) -> &'static str {
    match op {
        OP_EQ => "__eq__",
        OP_NE => "__ne__",
        OP_LT => "__lt__",
        OP_LE => "__le__",
        OP_GT => "__gt__",
        _ => "__ge__",
    }
}

/// Operator seen by the reflected operand (`a < b` asks `b.__gt__(a)`).
fn swapped_comparison(op: u32) -> u32 {
    match op {
        OP_LT => OP_GT,
        OP_LE => OP_GE,
        OP_GT => OP_LT,
        OP_GE => OP_LE,
        other => other,
    }
}

/// User-class rich comparisons with CPython's dispatch order.
///
/// When one operand's type is a strict subclass of the other's, the subclass
/// method is tried first (with the swapped operator); then the left operand's
/// method; then, unless the subclass was already tried, the right operand's
/// reflected method. A method returning `NotImplemented` falls through, and a
/// total miss returns `None` so [`compare`] keeps its numeric/container paths
/// and final identity (equality) or `TypeError` (ordering) result.
///
/// Also used by [`crate::container::equals`], so a user class defines the
/// equality of its instances even when they sit inside tuples/lists/dicts.
fn instance_comparison_raw(op: u32, a: i64, b: i64) -> Option<i64> {
    match op {
        OP_EQ | OP_NE | OP_LT | OP_LE | OP_GT | OP_GE => {}
        _ => return None,
    }
    let a_class = value::as_instance(a).map(|state| state.class);
    let b_class = value::as_instance(b).map(|state| state.class);
    if a_class.is_none() && b_class.is_none() {
        return None;
    }
    let reflected = swapped_comparison(op);
    let mut checked_reverse = false;
    // CPython: a strict subclass on the right is asked first.
    if let (Some(left), Some(right)) = (a_class, b_class) {
        if left != right && value::is_subclass_of(right, left) {
            checked_reverse = true;
            let result = rich_compare_method(b, a, reflected);
            if exc::pending() {
                return Some(result);
            }
            if result != value::NOT_IMPLEMENTED {
                return Some(result);
            }
        }
    }
    let result = rich_compare_method(a, b, op);
    if exc::pending() {
        return Some(result);
    }
    if result != value::NOT_IMPLEMENTED {
        return Some(result);
    }
    if !checked_reverse {
        let result = rich_compare_method(b, a, reflected);
        if exc::pending() {
            return Some(result);
        }
        if result != value::NOT_IMPLEMENTED {
            return Some(result);
        }
    }
    None
}

/// User-class rich comparison coerced to a Python bool.
///
/// Container equality asks `PyObject_RichCompareBool`, which applies
/// truthiness to the method result; operator dispatch uses
/// [`instance_comparison_raw`] and must return the method's value unchanged
/// (`list < Vector` returns the Vector).
pub(crate) fn instance_comparison(op: u32, a: i64, b: i64) -> Option<i64> {
    instance_comparison_raw(op, a, b).map(|result| value::bool_value(value::truthy(result)))
}

/// Identity of the callable a bound-method value wraps.
///
/// A `FunctionBody::BoundMethod` names its method instead of storing the
/// function, so the name is resolved through the receiver's class when
/// possible. Two name spellings of one function (`g = f` in the class body)
/// then compare equal, matching CPython's `im_func` comparison; a name that no
/// longer resolves falls back to the name itself.
pub(crate) enum BoundTarget<'a> {
    Function(i64),
    Name(&'a str),
}

impl BoundTarget<'_> {
    /// CPython compares the underlying functions by equality (identity for
    /// functions) and never mixes a resolved function with a bare name.
    pub(crate) fn equal(&self, other: &BoundTarget<'_>) -> bool {
        match (self, other) {
            (BoundTarget::Function(left), BoundTarget::Function(right)) => left == right,
            (BoundTarget::Name(left), BoundTarget::Name(right)) => left == right,
            _ => false,
        }
    }
}

/// Underlying function a class stores for `method`, if it is directly a
/// function.
///
/// Deliberately avoids `methods::bound_method_function`: that resolves a
/// descriptor by calling its `__get__`, while equality and hashing must stay
/// side-effect free (and a dict hash may run under a container lock). A
/// descriptor entry therefore falls back to the method name.
fn stored_method_function(receiver: i64, method: &str) -> Option<i64> {
    let class = if value::as_class(receiver).is_some() {
        receiver
    } else {
        value::instance_class_value(receiver)?
    };
    match value::class_lookup(class, method)? {
        value::ClassEntry::Method(MethodKind::Property, _) => None,
        value::ClassEntry::Method(_, function) => Some(function),
        value::ClassEntry::Attr(item) if value::as_function(item).is_some() => Some(item),
        _ => None,
    }
}

/// Splits a bound-method value into its receiver and underlying callable.
///
/// Two spellings denote a bound method in the runtime: a native
/// `FunctionBody::BoundMethod`, and the `functools.partial` that binds a
/// method resolved through `super()` or a classmethod descriptor (exactly one
/// leading positional argument, no keywords). Both participate in method
/// equality and hashing; a plain partial with several arguments stays an
/// ordinary callable.
pub(crate) fn bound_method_parts(v: i64) -> Option<(i64, BoundTarget<'static>)> {
    let function = value::as_function(v)?;
    match &function.body {
        value::FunctionBody::BoundMethod {
            receiver,
            method,
            function,
        } => {
            let target = if *function != value::NONE {
                BoundTarget::Function(*function)
            } else {
                stored_method_function(*receiver, method)
                    .map(BoundTarget::Function)
                    .unwrap_or(BoundTarget::Name(method.as_str()))
            };
            Some((*receiver, target))
        }
        value::FunctionBody::Partial {
            function: target,
            args,
            keywords,
        } if keywords.is_empty() && args.len() == 1 && value::as_function(*target).is_some() => {
            Some((args[0], BoundTarget::Function(*target)))
        }
        _ => None,
    }
}

/// Whether `plain` is the stored function a class-bound partial denotes.
///
/// CPython's `super(C, E).name` (a class receiver, normal method) yields the
/// unbound method descriptor, which the runtime spells as the class function
/// itself (`E.__reduce__`). A classmethod bound through `super()` shares the
/// partial shape but stays a distinct method object; only a class function
/// that is not itself a method value qualifies here, and the target must be
/// that exact function.
fn class_bound_partial_matches(method: i64, plain: i64) -> bool {
    let Some(function) = value::as_function(plain) else {
        return false;
    };
    if matches!(
        &function.body,
        value::FunctionBody::Partial { .. } | value::FunctionBody::BoundMethod { .. }
    ) {
        return false;
    }
    match value::as_function(method).map(|function| &function.body) {
        Some(value::FunctionBody::Partial {
            function: target,
            args,
            keywords,
        }) if keywords.is_empty() && args.len() == 1 && value::as_class(args[0]).is_some() => {
            *target == plain
        }
        _ => false,
    }
}

/// Structural equality of two bound-method values; `None` when either side is
/// not a bound method.
pub(crate) fn bound_method_parts_equal(a: i64, b: i64) -> Option<bool> {
    let (left, left_target) = bound_method_parts(a)?;
    let (right, right_target) = bound_method_parts(b)?;
    Some(left == right && left_target.equal(&right_target))
}

/// Bound-method equality for `==`/`!=`; `None` keeps the generic fallback.
fn bound_method_equality(a: i64, b: i64) -> Option<bool> {
    if let Some(equal) = bound_method_parts_equal(a, b) {
        return Some(equal);
    }
    if class_bound_partial_matches(a, b) || class_bound_partial_matches(b, a) {
        return Some(true);
    }
    None
}

/// Compares two closure cells by contents; an empty cell orders below every
/// non-empty one and two empty cells are equal (CPython's `cell_richcompare`).
fn compare_cells(op: u32, a: i64, b: i64) -> i64 {
    let a_empty = value::cell_is_empty(a);
    let b_empty = value::cell_is_empty(b);
    match (a_empty, b_empty) {
        (true, true) => ordered_result(op, Some(Ordering::Equal)),
        (true, false) => ordered_result(op, Some(Ordering::Less)),
        (false, true) => ordered_result(op, Some(Ordering::Greater)),
        (false, false) => compare(op, value::cell_get(a), value::cell_get(b)),
    }
}

fn compare(op: u32, a: i64, b: i64) -> i64 {
    // A builtin type spelling (`bytes`) and the cached class `type(b'')`
    // returns name the same Python type object, so `==`/`!=` must agree with
    // the identity rule (`type(b'') == bytes`).
    if matches!(op, OP_EQ | OP_NE) {
        if let (Some(left), Some(right)) =
            (value::builtin_type_token(a), value::builtin_type_token(b))
        {
            let equal = left == right;
            return value::bool_value(if op == OP_EQ { equal } else { !equal });
        }
    }
    // Plain-string equality is the hottest comparison in character-wise loops;
    // check it before the instance dispatch so a `str` operand pair never pays
    // for `__eq__` resolution. A `str` *subclass* is kind `INSTANCE` and keeps
    // the dispatch below, so overrides still win.
    if matches!(op, OP_EQ | OP_NE) {
        if let (Some(left), Some(right)) = (value::plain_str_data(a), value::plain_str_data(b)) {
            let equal = a == b || left.as_str() == right.as_str();
            return value::bool_value(if op == OP_EQ { equal } else { !equal });
        }
    }
    if let Some(result) = instance_comparison_raw(op, a, b) {
        return result;
    }
    // Complex equality is value-based across complex, int and float values;
    // a complex subclass override already had its chance above. Ordering stays
    // unsupported and falls through to the generic TypeError.
    if matches!(op, OP_EQ | OP_NE)
        && (builtins::is_complex_instance(a) || builtins::is_complex_instance(b))
    {
        let equal = match (
            builtins::complex_components(a),
            builtins::complex_components(b),
        ) {
            (Some((ar, ai)), Some((br, bi))) => ar == br && ai == bi,
            _ => false,
        };
        return value::bool_value(if op == OP_EQ { equal } else { !equal });
    }
    // String equality is a hot-loop operation (`levenshtein`-style inner
    // loops, tokenizers). Both operands are already known not to be a
    // subclass override that produced a result above, so native text equality
    // is authoritative; comparing the payloads directly skips the bigint,
    // numeric and ordering dispatch below.
    if matches!(op, OP_EQ | OP_NE) {
        if let (Some(left), Some(right)) = (value::as_str_data(a), value::as_str_data(b)) {
            let equal = a == b || left.as_str() == right.as_str();
            return value::bool_value(if op == OP_EQ { equal } else { !equal });
        }
    }
    // Closure cells compare by their contents, with an empty cell below every
    // non-empty one (test_funcattrs CellTest.test_comparison).
    if value::is_cell(a) && value::is_cell(b) {
        return compare_cells(op, a, b);
    }
    // Bound methods compare by receiver identity and underlying callable, not
    // by handle: two accesses of `a1.f` are equal, `a1.f` and `A.f` are not.
    // Ordering stays unsupported (the generic TypeError below).
    if matches!(op, OP_EQ | OP_NE) {
        if let Some(equal) = bound_method_equality(a, b) {
            return value::bool_value(if op == OP_EQ { equal } else { !equal });
        }
    }
    if needs_bigint(a, b) {
        if let (Some(x), Some(y)) = (big_operand(a), big_operand(b)) {
            return ordered_result(op, cmp_big(x, y));
        }
    }
    if let (Some(x), Some(y)) = (value::num_of(a), value::num_of(b)) {
        return ordered_result(op, cmp_num(x, y));
    }
    if let (Some(s), Some(t)) = (value::as_str(a), value::as_str(b)) {
        // UTF-8 byte order equals Unicode scalar order.
        return ordered_result(op, Some(s.cmp(t)));
    }
    if let (Some(x), Some(y)) = (value::as_bytes(a), value::as_bytes(b)) {
        // Bytes compare lexicographically by unsigned byte value.
        return ordered_result(op, Some(x.cmp(y)));
    }
    // Sets and `dict_keys`/`dict_items` views order by inclusion: `<`/`<=`
    // compare the left operand as a subset of the right, `>`/`>=` mirror the
    // operands. Other operands keep the generic type error below.
    if matches!(op, OP_LT | OP_LE | OP_GT | OP_GE) {
        let (left, right) = if matches!(op, OP_LT | OP_LE) {
            (a, b)
        } else {
            (b, a)
        };
        let ordering = if matches!(op, OP_LT | OP_GT) {
            container::SetOrdering::ProperSubset
        } else {
            container::SetOrdering::Subset
        };
        if let Some(result) = container::set_inclusion(left, right, ordering) {
            return value::bool_value(result);
        }
    }
    // Tuples and lists compare lexicographically, with recursive element
    // ordering (Python's sequence comparison).
    if matches!(op, OP_LT | OP_LE | OP_GT | OP_GE) {
        if let (Some(x), Some(y)) = (value::as_tuple(a), value::as_tuple(b)) {
            return ordered_result(op, sequence_order(x, y));
        }
        if let (Some(x), Some(y)) = (value::as_list(a), value::as_list(b)) {
            return ordered_result(op, sequence_order(x, y));
        }
    }
    // `pathlib` values compare by their stored text (`PurePath('a') ==
    // PurePath('a')`). The runtime stores one host path payload, so the
    // platform flavour is implicit. A path is never equal to a plain string.
    if matches!(op, OP_EQ | OP_NE) {
        if let (Some(left), Some(right)) = (value::as_path(a), value::as_path(b)) {
            let equal = left.path() == right.path();
            return value::bool_value(if op == OP_EQ { equal } else { !equal });
        }
    }
    if matches!(op, OP_LT | OP_LE | OP_GT | OP_GE) {
        if let (Some(left), Some(right)) = (value::as_path(a), value::as_path(b)) {
            let ordering = left.path().cmp(right.path());
            return ordered_result(op, Some(ordering));
        }
    }
    // Containers compare structurally (lists element-wise, dicts
    // order-insensitively); ordering is not defined for them in Phase 2.0.
    if matches!(op, OP_EQ | OP_NE) && (is_container(a) || is_container(b)) {
        let equal = container::equals(a, b);
        return value::bool_value(if op == OP_EQ { equal } else { !equal });
    }
    // Live views compare structurally too (`memoryview` against bytes-like
    // values, `dict_keys`/`dict_items` as sets and `dict_values` by identity).
    if matches!(op, OP_EQ | OP_NE)
        && (value::as_memoryview(a).is_some()
            || value::as_memoryview(b).is_some()
            || value::as_dict_view(a).is_some()
            || value::as_dict_view(b).is_some())
    {
        let equal = container::equals(a, b);
        return value::bool_value(if op == OP_EQ { equal } else { !equal });
    }
    if let Some(result) = value::ext_tuple_operands(a, b, |a, b| compare(op, a, b)) {
        return result;
    }
    // Two opaque extension wrappers for the same extension pointer compare
    // equal even though the Hydro heap objects differ.
    if matches!(op, OP_EQ | OP_NE) {
        if let (Some(left), Some(right)) =
            (value::ext_object_pointer(a), value::ext_object_pointer(b))
        {
            let equal = match crate::capi::objects_equal(left, right) {
                Ok(equal) => equal,
                Err(message) => return exc::raise_with_message(TYPE_ERROR, &message),
            };
            return value::bool_value(if op == OP_EQ { equal } else { !equal });
        }
    }
    // Python's `==`/`!=` across different types is well-defined.
    match op {
        OP_EQ => return value::bool_value(a == b),
        OP_NE => return value::bool_value(a != b),
        _ => {}
    }
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' not supported between instances of '{}' and '{}'",
            cmp_symbol(op),
            operand_type_name(a),
            operand_type_name(b)
        ),
    )
}

thread_local! {
    /// Nesting depth of sequence ordering. Equality has its own container
    /// depth guard, but ordering recurses through [`sequence_order`] and
    /// [`binop`] without passing a depth, so a self-referential pair of lists
    /// would exhaust the native stack instead of reporting CPython's
    /// `RecursionError`.
    static ORDER_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct OrderDepthGuard;

impl Drop for OrderDepthGuard {
    fn drop(&mut self) {
        ORDER_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Lexicographic ordering of two Python sequences. Equality is recursive;
/// incomparable element types propagate the normal TypeError.
fn sequence_order(a: &[i64], b: &[i64]) -> Option<Ordering> {
    let limit = crate::modules::recursion_limit().min(64);
    if ORDER_DEPTH.with(|depth| depth.get()) >= limit {
        if !exc::pending() {
            exc::raise_with_message(
                exc::RECURSION_ERROR,
                "maximum recursion depth exceeded in comparison",
            );
        }
        return None;
    }
    ORDER_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let _guard = OrderDepthGuard;
    let common = a.len().min(b.len());
    for index in 0..common {
        let equal = container::equals(a[index], b[index]);
        if exc::pending() {
            return None;
        }
        if equal {
            continue;
        }
        let result = binop(OP_LT, a[index], b[index]);
        if exc::pending() {
            return None;
        }
        return if value::truthy(result) {
            Some(Ordering::Less)
        } else {
            Some(Ordering::Greater)
        };
    }
    Some(a.len().cmp(&b.len()))
}

fn is_mapping_kind(v: i64) -> bool {
    value::dict_data(v).is_some()
        || value::as_defaultdict(v).is_some()
        || crate::modules::collections::is_ordereddict_instance(v)
        || value::native_dict_data(v, false).is_some()
}

fn is_container(v: i64) -> bool {
    value::as_list(v).is_some()
        || is_mapping_kind(v)
        || value::as_iter(v).is_some()
        || value::as_tuple(v).is_some()
        || value::set_data(v).is_some()
        || value::range_bounds(v).is_some()
}

fn cmp_symbol(op: u32) -> &'static str {
    match op {
        OP_LT => "<",
        OP_LE => "<=",
        OP_GT => ">",
        OP_GE => ">=",
        OP_EQ => "==",
        _ => "!=",
    }
}

fn ordered_result(op: u32, ord: Option<Ordering>) -> i64 {
    let result = match op {
        OP_EQ => matches!(ord, Some(Ordering::Equal)),
        OP_NE => !matches!(ord, Some(Ordering::Equal)),
        OP_LT => matches!(ord, Some(Ordering::Less)),
        OP_LE => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        OP_GT => matches!(ord, Some(Ordering::Greater)),
        OP_GE => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
        _ => false,
    };
    value::bool_value(result)
}

/// Numeric comparison with Python semantics. `None` means "unordered", which
/// happens for NaN: every comparison except `!=` is false.
pub(crate) fn cmp_num(a: Num, b: Num) -> Option<Ordering> {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => Some(x.cmp(&y)),
        (Num::Float(x), Num::Float(y)) => x.partial_cmp(&y),
        (Num::Int(x), Num::Float(y)) => cmp_int_float(x, y),
        (Num::Float(x), Num::Int(y)) => cmp_int_float(y, x).map(Ordering::reverse),
    }
}

/// Exact comparison of an `i64` with an `f64` (no lossy conversion of the
/// integer). Returns `None` only for NaN.
fn cmp_int_float(i: i64, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f == f64::INFINITY {
        return Some(Ordering::Less);
    }
    if f == f64::NEG_INFINITY {
        return Some(Ordering::Greater);
    }
    // Out of i64 range: the float is strictly above/below every integer.
    if f >= TWO_POW_63 {
        return Some(Ordering::Less);
    }
    if f < -TWO_POW_63 {
        return Some(Ordering::Greater);
    }
    let truncated = f.trunc() as i64;
    match i.cmp(&truncated) {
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

// -------------------------------------------------------------------------
// Unary operators
// -------------------------------------------------------------------------

pub(crate) fn unop(op: u32, a: i64) -> i64 {
    match op {
        OP_NEG => {
            if builtins::is_complex_instance(a) {
                if let Some((real, imag)) = builtins::complex_components(a) {
                    return builtins::build_complex(-real, -imag);
                }
            }
            if let Some(n) = value::as_bigint(a) {
                return value::bigint_new(-n);
            }
            if let Some(n) = value::as_integer(a) {
                return match n.checked_neg() {
                    Some(v) => int_result(v),
                    // `i64::MIN` negated is only representable as a BigInt.
                    None => value::bigint_new(-BigInt::from(n)),
                };
            }
            if let Some(f) = value::as_float(a) {
                return value::float_new(-f);
            }
            if let Some(result) = instance_dunder_unop(a, "__neg__") {
                return result;
            }
            unary_type_error("-", a)
        }
        OP_POS => {
            if builtins::is_complex_instance(a) {
                return a;
            }
            if let Some(n) = value::as_bigint(a) {
                return value::bigint_new(n.clone());
            }
            if let Some(n) = value::as_integer(a) {
                return int_result(n);
            }
            if let Some(f) = value::as_float(a) {
                return value::float_new(f);
            }
            if let Some(result) = instance_dunder_unop(a, "__pos__") {
                return result;
            }
            unary_type_error("+", a)
        }
        // `not` uses the full instance protocol; a pending exception is
        // reported as `None` and checked by the caller.
        OP_NOT => {
            let truthy = value::truthy(a);
            if exc::pending() {
                value::NONE
            } else {
                value::bool_value(!truthy)
            }
        }
        // `~x == -x - 1`; `as_integer` also accepts `bool`, matching Python.
        OP_INVERT => {
            if a == value::TRUE || a == value::FALSE {
                let message = value::str_alloc(
                    "`~bool` is deprecated, use `~int(bool)` instead.".to_string(),
                );
                let category = exc::exception_class(exc::DEPRECATION_WARNING);
                let roots = crate::heap::root_values(&[message, category]);
                crate::modules::warnings::call("warn", &[message, category]);
                crate::heap::release_roots(roots);
                if exc::pending() {
                    return value::NONE;
                }
                let n = if a == value::TRUE { 1 } else { 0 };
                return int_result(!n);
            }
            if let Some(n) = value::as_bigint(a) {
                return value::bigint_new(-n - BigInt::from(1));
            }
            match value::as_integer(a) {
                Some(n) => int_result(!n),
                None => match instance_dunder_unop(a, "__invert__") {
                    Some(result) => result,
                    None => unary_type_error("~", a),
                },
            }
        }
        _ => exc::raise_with_message(TYPE_ERROR, "unknown unary operator"),
    }
}

/// Calls a user instance's unary dunder (`__neg__`, `__pos__`, `__invert__`).
/// `NotImplemented` falls through to the operator's type error, as CPython
/// does.
fn instance_dunder_unop(a: i64, op: &str) -> Option<i64> {
    let result = instance_method_call(a, op, &[a])?;
    if !exc::pending() && result == value::NOT_IMPLEMENTED {
        return None;
    }
    Some(result)
}

fn unary_type_error(op: &str, a: i64) -> i64 {
    // CPython names the operand's type: a class object reports `'type'` and
    // an instance its class, not the runtime's generic `instance` spelling.
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "bad operand type for unary {}: '{}'",
            op,
            operand_type_name(a)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{encode_int, FALSE, NONE, TRUE};

    fn int(n: i64) -> i64 {
        encode_int(n).expect("representable")
    }

    fn as_int(v: i64) -> i64 {
        value::as_integer(v).expect("integer result")
    }

    fn as_float(v: i64) -> f64 {
        value::as_float(v).expect("float result")
    }

    fn pending_message() -> String {
        value::to_string(exc::pending_value())
    }

    fn class(name: &str) -> i64 {
        value::class_new(name.to_string(), NONE, Vec::new())
    }

    /// One `PyTypeObject`, as a compiled extension module owns it.
    fn extension_type_pointer(name: &str) -> *mut crate::capi::ShimObject {
        let pointer = crate::capi::types::allocate_named_type(name, 0);
        assert!(!pointer.is_null(), "extension type allocation failed");
        pointer as *mut crate::capi::ShimObject
    }

    /// An opaque handle around an extension type object, as the import bridge
    /// materialises it.
    fn extension_type_handle(pointer: *mut crate::capi::ShimObject, name: &str) -> i64 {
        value::ext_object_new(pointer, name.to_string())
    }

    fn extension_type(name: &str) -> i64 {
        extension_type_handle(extension_type_pointer(name), name)
    }

    fn union_args(value_arg: i64) -> Vec<i64> {
        value::instance_attr(value_arg, "__args__")
            .and_then(value::as_tuple)
            .expect("union arguments")
            .to_vec()
    }

    /// `tuple[args...]`, the runtime's `_GenericAlias` standing in for a
    /// CPython `types.GenericAlias`.
    fn tuple_alias(args: Vec<i64>) -> i64 {
        let origin = value::builtin_function_new(hydro_ir::Builtin::Tuple);
        let origin_roots = crate::heap::root_values(&[origin]);
        let args = value::tuple_new(args);
        let args_roots = crate::heap::root_values(&[args]);
        let alias = crate::container::subscript(origin, args);
        crate::heap::release_roots(args_roots);
        crate::heap::release_roots(origin_roots);
        alias
    }

    #[test]
    fn integer_arithmetic() {
        exc::init();
        assert_eq!(as_int(binop(OP_ADD, int(2), int(3))), 5);
        assert_eq!(as_int(binop(OP_SUB, int(2), int(3))), -1);
        assert_eq!(as_int(binop(OP_MUL, int(6), int(7))), 42);
        assert_eq!(as_int(binop(OP_POW, int(2), int(10))), 1024);
        assert_eq!(as_int(binop(OP_POW, int(0), int(0))), 1);
        assert_eq!(as_int(binop(OP_POW, int(-2), int(3))), -8);
        assert!(!exc::pending());
    }

    #[test]
    fn set_operation_accepts_iterable_operand() {
        exc::init();
        let left = value::set_new(vec![int(1), int(2)]);
        let right = value::tuple_new(vec![int(2), int(3)]);
        let result = binop(OP_BIT_AND, left, right);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::to_string(result), "{2}");
    }

    #[test]
    fn dict_union_returns_plain_dict() {
        exc::init();
        let left = value::dict_new(vec![(int(1), int(2)), (int(3), int(4))]);
        let right = value::dict_new(vec![(int(3), int(9)), (int(5), int(6))]);
        let result = binop(OP_BIT_OR, left, right);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::to_string(result), "{1: 2, 3: 9, 5: 6}");
    }

    #[test]
    fn int_float_mixing() {
        exc::init();
        let sum = binop(OP_ADD, int(1), value::float_new(2.5));
        assert_eq!(as_float(sum), 3.5);
        assert_eq!(as_float(binop(OP_SUB, value::float_new(1.5), int(1))), 0.5);
    }

    #[test]
    fn true_division_is_float() {
        exc::init();
        let half = binop(OP_DIV, int(1), int(2));
        assert_eq!(as_float(half), 0.5);
        assert_eq!(value::to_string(half), "0.5");
    }

    #[test]
    fn floor_and_modulo_sign_rules() {
        exc::init();
        assert_eq!(as_int(binop(OP_FLOOR_DIV, int(-7), int(2))), -4);
        assert_eq!(as_int(binop(OP_FLOOR_DIV, int(7), int(-2))), -4);
        assert_eq!(as_int(binop(OP_FLOOR_DIV, int(7), int(2))), 3);
        assert_eq!(as_int(binop(OP_MOD, int(-7), int(2))), 1);
        assert_eq!(as_int(binop(OP_MOD, int(7), int(-2))), -1);
        assert_eq!(as_int(binop(OP_MOD, int(7), int(2))), 1);
        assert_eq!(as_int(binop(OP_MOD, int(-7), int(-2))), -1);
    }

    #[test]
    fn float_modulo_signed_zero() {
        exc::init();
        let cases = [
            (-0.0, 2.5, 0.0, false),
            (0.0, -2.5, 0.0, true),
            (-0.0, -2.5, 0.0, true),
            (0.0, 2.5, 0.0, false),
        ];
        for (x, y, expected, negative) in cases {
            let result = as_float(binop(OP_MOD, value::float_new(x), value::float_new(y)));
            assert_eq!(result, expected);
            assert_eq!(result.is_sign_negative(), negative);
        }
        assert_eq!(
            as_float(binop(
                OP_MOD,
                value::float_new(-7.5),
                value::float_new(-2.0)
            )),
            -1.5
        );
    }

    #[test]
    fn float_floor_div_matches_cpython_edge_cases() {
        exc::init();
        let zero_cases = [
            (0.0, 2.5, false),
            (0.0, -2.5, true),
            (-0.0, 2.5, true),
            (-0.0, -2.5, false),
            (2.5, f64::INFINITY, false),
            (-2.5, f64::NEG_INFINITY, false),
        ];
        for (x, y, negative) in zero_cases {
            let result = as_float(binop(
                OP_FLOOR_DIV,
                value::float_new(x),
                value::float_new(y),
            ));
            assert_eq!(result, 0.0, "{x} // {y}");
            assert_eq!(result.is_sign_negative(), negative, "{x} // {y}");
        }

        let negative_one_cases = [
            (1.0, f64::NEG_INFINITY),
            (-1.0, f64::INFINITY),
            (2.5, f64::NEG_INFINITY),
            (-2.5, f64::INFINITY),
        ];
        for (x, y) in negative_one_cases {
            let result = as_float(binop(
                OP_FLOOR_DIV,
                value::float_new(x),
                value::float_new(y),
            ));
            assert_eq!(result, -1.0, "{x} // {y}");
        }

        let nan_cases = [
            (f64::INFINITY, 2.5),
            (f64::NEG_INFINITY, 2.5),
            (f64::INFINITY, f64::INFINITY),
            (f64::NAN, 2.5),
        ];
        for (x, y) in nan_cases {
            let result = as_float(binop(
                OP_FLOOR_DIV,
                value::float_new(x),
                value::float_new(y),
            ));
            assert!(result.is_nan(), "{x} // {y} = {result}");
        }
        assert!(!exc::pending(), "{}", pending_message());
    }

    #[test]
    fn bytes_percent_formatting() {
        exc::init();
        let template = value::bytes_from_slice(b"'%s' %s");
        let args = tuple(&[bytes(b"/x"), bytes(b"y")]);
        let formatted = binop(OP_MOD, template, args);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_bytes(formatted), Some(&b"'/x' y"[..]));

        // A single bytes operand feeds the one conversion.
        exc::init();
        let formatted = binop(OP_MOD, value::bytes_from_slice(b"%d"), int(10));
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_bytes(formatted), Some(&b"10"[..]));

        // A `str` argument is rejected by the bytes path.
        exc::init();
        binop(OP_MOD, value::bytes_from_slice(b"%s"), string("x"));
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "%b requires a bytes-like object, or an object that implements __bytes__, not 'str'"
        );

        // Wrong argument count.
        exc::init();
        binop(
            OP_MOD,
            value::bytes_from_slice(b"%s %s"),
            tuple(&[bytes(b"a")]),
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "not enough arguments for format string");

        // The `str` path still produces a `str`.
        exc::init();
        let formatted = binop(OP_MOD, string("%s"), string("x"));
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(value::as_str(formatted), Some("x"));
    }

    #[test]
    fn division_by_zero_messages() {
        exc::init();
        let v = binop(OP_DIV, int(1), int(0));
        assert_eq!(v, NONE);
        assert_eq!(exc::pending_tag(), ZERO_DIVISION_ERROR as i64);
        assert_eq!(pending_message(), "division by zero");

        exc::init();
        binop(OP_FLOOR_DIV, int(1), int(0));
        assert_eq!(pending_message(), "division by zero");

        exc::init();
        binop(OP_MOD, int(1), int(0));
        assert_eq!(pending_message(), "division by zero");
    }

    #[test]
    fn tagged_overflow_promotes_to_bigint() {
        exc::init();
        let sum = binop(OP_ADD, int(value::MAX_INT), int(1));
        assert!(!exc::pending());
        assert!(value::is_bigint(sum));
        assert_eq!(value::as_integer(sum), Some(value::MAX_INT + 1));
        assert_eq!(value::type_name(sum), "int");
        assert_eq!(value::to_string(sum), "1152921504606846976");

        // Small results keep the tagged fast path.
        let small = binop(OP_ADD, int(2), int(3));
        assert!(value::is_int(small));
        assert_eq!(value::as_integer(small), Some(5));

        // Products that leave the tag range promote as well.
        let product = binop(OP_MUL, int(value::MAX_INT), int(value::MAX_INT));
        assert!(value::is_bigint(product));
        assert_eq!(
            value::to_string(product),
            "1329227995784915870597964051066650625"
        );
        assert!(!exc::pending());
    }

    #[test]
    fn negative_power_is_float() {
        exc::init();
        let v = binop(OP_POW, int(2), int(-1));
        assert_eq!(as_float(v), 0.5);
    }

    #[test]
    fn big_exponent_power_keeps_all_bits() {
        exc::init();
        // test_pow.test_big_exp: `pow(2, 50000) == 1 << 50000`. The exponent
        // is well beyond the tagged-integer product range, so the exact BigInt
        // path must produce every bit instead of truncating or overflowing.
        let result = binop(OP_POW, int(2), int(50000));
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::to_bigint(result),
            Some(BigInt::from(1) << 50000usize)
        );

        // A negative base keeps Python's sign rules across the promotion.
        let negative = binop(OP_POW, int(-2), int(63));
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            value::to_bigint(negative),
            Some(-(BigInt::from(1) << 63usize))
        );
    }

    /// `TestRpow.__rpow__` from test_pow.test_bug643260: records the reflected
    /// operand and returns `None`.
    static REFLECTED_OPERAND: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static REFLECTED_RECEIVER_IS_INSTANCE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    extern "C" fn reflected_power(argv: *const i64) -> i64 {
        // SAFETY: the binder passes `self` in slot 0 and the reflected left
        // operand in slot 1. No assertion here: panicking across `extern "C"`
        // is not allowed; the test body checks the recorded values.
        let receiver = unsafe { *argv };
        let operand = unsafe { *argv.add(1) };
        REFLECTED_OPERAND.store(operand, std::sync::atomic::Ordering::SeqCst);
        REFLECTED_RECEIVER_IS_INSTANCE.store(
            value::as_instance(receiver).is_some(),
            std::sync::atomic::Ordering::SeqCst,
        );
        NONE
    }

    extern "C" fn declining_power(_argv: *const i64) -> i64 {
        value::NOT_IMPLEMENTED
    }

    extern "C" fn accepting_reflected_power(_argv: *const i64) -> i64 {
        int(7)
    }

    #[test]
    fn power_dispatches_reflected_dunders() {
        exc::init();
        // `None ** TestRpow()` must invoke `TestRpow.__rpow__(None)` and
        // return its result instead of rejecting the operands.
        REFLECTED_OPERAND.store(0, std::sync::atomic::Ordering::SeqCst);
        REFLECTED_RECEIVER_IS_INSTANCE.store(false, std::sync::atomic::Ordering::SeqCst);
        let rpow_class = value::class_new(
            "TestRpow".to_string(),
            NONE,
            vec![("__rpow__".to_string(), method(reflected_power, "__rpow__"))],
        );
        assert_eq!(binop(OP_POW, NONE, value::instance_new(rpow_class)), NONE);
        assert!(!exc::pending(), "{}", pending_message());
        assert_eq!(
            REFLECTED_OPERAND.load(std::sync::atomic::Ordering::SeqCst),
            NONE
        );
        assert!(REFLECTED_RECEIVER_IS_INSTANCE.load(std::sync::atomic::Ordering::SeqCst));

        // A left `__pow__` returning NotImplemented defers to `__rpow__`.
        let declining_class = value::class_new(
            "DecliningPow".to_string(),
            NONE,
            vec![("__pow__".to_string(), method(declining_power, "__pow__"))],
        );
        let accepting_class = value::class_new(
            "AcceptingRpow".to_string(),
            NONE,
            vec![(
                "__rpow__".to_string(),
                method(accepting_reflected_power, "__rpow__"),
            )],
        );
        assert_eq!(
            binop(
                OP_POW,
                value::instance_new(declining_class),
                value::instance_new(accepting_class)
            ),
            int(7)
        );
        assert!(!exc::pending(), "{}", pending_message());

        // When every dunder declines, the operator raises TypeError instead
        // of leaking the NotImplemented singleton to user code.
        let both_class = value::class_new(
            "BothDecline".to_string(),
            NONE,
            vec![
                ("__pow__".to_string(), method(declining_power, "__pow__")),
                ("__rpow__".to_string(), method(declining_power, "__rpow__")),
            ],
        );
        exc::init();
        assert_eq!(
            binop(
                OP_POW,
                value::instance_new(both_class),
                value::instance_new(both_class)
            ),
            NONE
        );
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn string_operations() {
        exc::init();
        let a = value::str_from_bytes("ab".as_bytes());
        let b = value::str_from_bytes("cd".as_bytes());
        let joined = binop(OP_ADD, a, b);
        assert_eq!(value::as_str(joined), Some("abcd"));

        let repeated = binop(OP_MUL, value::str_from_bytes(b"ab"), int(3));
        assert_eq!(value::as_str(repeated), Some("ababab"));
        let repeated2 = binop(OP_MUL, int(3), value::str_from_bytes(b"ab"));
        assert_eq!(value::as_str(repeated2), Some("ababab"));
        let empty = binop(OP_MUL, value::str_from_bytes(b"ab"), int(-2));
        assert_eq!(value::as_str(empty), Some(""));
    }

    #[test]
    fn comparisons() {
        exc::init();
        assert_eq!(binop(OP_LT, int(1), int(2)), TRUE);
        assert_eq!(binop(OP_LT, int(2), int(2)), FALSE);
        assert_eq!(binop(OP_LE, int(2), int(2)), TRUE);
        assert_eq!(binop(OP_GT, int(3), int(2)), TRUE);
        assert_eq!(binop(OP_GE, int(2), int(3)), FALSE);
        assert_eq!(binop(OP_EQ, int(2), int(2)), TRUE);
        assert_eq!(binop(OP_NE, int(2), int(2)), FALSE);

        // Numeric equality across representations.
        assert_eq!(binop(OP_EQ, int(1), value::float_new(1.0)), TRUE);
        assert_eq!(binop(OP_EQ, int(1), value::float_new(1.5)), FALSE);

        let a = value::str_from_bytes(b"abc");
        let b = value::str_from_bytes(b"abd");
        assert_eq!(binop(OP_LT, a, b), TRUE);
        assert_eq!(binop(OP_EQ, a, value::str_from_bytes(b"abc")), TRUE);

        // Mismatched types: equality is false, ordering raises.
        assert_eq!(binop(OP_EQ, int(1), a), FALSE);
        assert_eq!(binop(OP_NE, int(1), a), TRUE);
        assert_eq!(binop(OP_EQ, NONE, NONE), TRUE);
        assert_eq!(binop(OP_EQ, NONE, int(0)), FALSE);
        assert!(!exc::pending());

        binop(OP_LT, int(1), a);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "'<' not supported between instances of 'int' and 'str'"
        );
    }

    /// Call log shared by the rich-dispatch tests (test_compare's
    /// `test_ne_high_priority`/`test_ne_low_priority`).
    fn method_log() -> &'static std::sync::Mutex<Vec<&'static str>> {
        static LOG: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        &LOG
    }

    fn record_call(name: &'static str) {
        method_log().lock().expect("method log").push(name);
    }

    fn method(entry: extern "C" fn(*const i64) -> i64, name: &str) -> i64 {
        value::function_new(entry as *const () as usize, 2, name.to_string())
    }

    extern "C" fn log_left_eq(_argv: *const i64) -> i64 {
        record_call("Left.__eq__");
        value::NOT_IMPLEMENTED
    }

    extern "C" fn log_right_eq(_argv: *const i64) -> i64 {
        record_call("Right.__eq__");
        value::NOT_IMPLEMENTED
    }

    extern "C" fn log_right_ne(_argv: *const i64) -> i64 {
        record_call("Right.__ne__");
        value::NOT_IMPLEMENTED
    }

    extern "C" fn log_base_eq(_argv: *const i64) -> i64 {
        record_call("Base.__eq__");
        value::NOT_IMPLEMENTED
    }

    extern "C" fn log_derived_eq(_argv: *const i64) -> i64 {
        record_call("Derived.__eq__");
        value::NOT_IMPLEMENTED
    }

    extern "C" fn log_derived_ne(_argv: *const i64) -> i64 {
        record_call("Derived.__ne__");
        value::NOT_IMPLEMENTED
    }

    extern "C" fn bool_true_eq(_argv: *const i64) -> i64 {
        TRUE
    }

    /// CPython's `!=` order: an overridden `__ne__` is used directly (no
    /// negation of `__eq__`), otherwise the inherited default calls `__eq__`
    /// and negates it, and a subclass on the right is asked first.
    #[test]
    fn ne_matches_cpython_method_priority() {
        exc::init();
        method_log().lock().expect("method log").clear();
        let left = value::class_new(
            "Left".to_string(),
            NONE,
            vec![("__eq__".to_string(), method(log_left_eq, "__eq__"))],
        );
        let right = value::class_new(
            "Right".to_string(),
            NONE,
            vec![
                ("__eq__".to_string(), method(log_right_eq, "__eq__")),
                ("__ne__".to_string(), method(log_right_ne, "__ne__")),
            ],
        );
        // `object.__ne__` delegates to `Left.__eq__`, which declines; the
        // reflected `Right.__ne__` is tried only after that.
        assert_eq!(
            binop(OP_NE, value::instance_new(left), value::instance_new(right)),
            TRUE
        );
        assert_eq!(
            *method_log().lock().expect("method log"),
            ["Left.__eq__", "Right.__ne__"]
        );

        method_log().lock().expect("method log").clear();
        let base = value::class_new(
            "Base".to_string(),
            NONE,
            vec![("__eq__".to_string(), method(log_base_eq, "__eq__"))],
        );
        let derived = value::class_new(
            "Derived".to_string(),
            base,
            vec![
                ("__eq__".to_string(), method(log_derived_eq, "__eq__")),
                ("__ne__".to_string(), method(log_derived_ne, "__ne__")),
            ],
        );
        // The subclass on the right is asked first; the base's inherited
        // `__ne__` then falls back to its `__eq__`.
        assert_eq!(
            binop(
                OP_NE,
                value::instance_new(base),
                value::instance_new(derived)
            ),
            TRUE
        );
        assert_eq!(
            *method_log().lock().expect("method log"),
            ["Derived.__ne__", "Base.__eq__"]
        );
    }

    /// A `NotImplemented` from the left method must reach the reflected
    /// method instead of ending the comparison.
    #[test]
    fn equality_falls_through_not_implemented_to_reflected_method() {
        exc::init();
        let left = value::class_new(
            "Left".to_string(),
            NONE,
            vec![("__eq__".to_string(), method(log_left_eq, "__eq__"))],
        );
        let right = value::class_new(
            "Right".to_string(),
            NONE,
            vec![("__eq__".to_string(), method(bool_true_eq, "__eq__"))],
        );
        assert_eq!(
            binop(OP_EQ, value::instance_new(left), value::instance_new(right)),
            TRUE
        );
    }

    /// `object`'s identity default is not an opinion: `object() == x` still
    /// consults `x.__eq__` (test_compare's `test_issue_1393`).
    #[test]
    fn object_default_equality_defers_to_the_reflected_method() {
        exc::init();
        let always = value::class_new(
            "AlwaysEq".to_string(),
            NONE,
            vec![("__eq__".to_string(), method(bool_true_eq, "__eq__"))],
        );
        let plain = value::instance_new(value::object_class());
        let with_eq = value::instance_new(always);
        assert_eq!(binop(OP_EQ, plain, with_eq), TRUE);
        assert_eq!(binop(OP_EQ, with_eq, plain), TRUE);
        assert_eq!(binop(OP_NE, plain, with_eq), FALSE);
    }

    /// A strict subclass on the right wins the dispatch for `==` and for
    /// ordering (test_binop's `test_comparison_orders`).
    #[test]
    fn subclass_reflected_method_runs_before_the_base() {
        extern "C" fn base_false(_argv: *const i64) -> i64 {
            FALSE
        }
        extern "C" fn derived_true(_argv: *const i64) -> i64 {
            TRUE
        }
        exc::init();
        let base = value::class_new(
            "Base".to_string(),
            NONE,
            vec![
                ("__eq__".to_string(), method(base_false, "__eq__")),
                ("__lt__".to_string(), method(base_false, "__lt__")),
            ],
        );
        let derived = value::class_new(
            "Derived".to_string(),
            base,
            vec![
                ("__eq__".to_string(), method(derived_true, "__eq__")),
                ("__gt__".to_string(), method(derived_true, "__gt__")),
            ],
        );
        let base_value = value::instance_new(base);
        let derived_value = value::instance_new(derived);
        assert_eq!(binop(OP_EQ, base_value, derived_value), TRUE);
        assert_eq!(binop(OP_EQ, derived_value, base_value), TRUE);
        // `Base() < Derived()` asks `Derived.__gt__` first.
        assert_eq!(binop(OP_LT, base_value, derived_value), TRUE);
    }

    /// Binary operators apply the same strict-subclass priority: a right-hand
    /// subclass overriding the reflected method runs before the base's method,
    /// while an inherited reflected method leaves the ordinary order intact.
    #[test]
    fn subclass_reflected_binary_dunder_runs_before_the_base() {
        extern "C" fn base_add(_argv: *const i64) -> i64 {
            FALSE
        }
        extern "C" fn base_radd(_argv: *const i64) -> i64 {
            TRUE
        }
        extern "C" fn derived_radd(_argv: *const i64) -> i64 {
            TRUE
        }
        extern "C" fn not_implemented(_argv: *const i64) -> i64 {
            value::NOT_IMPLEMENTED
        }
        exc::init();
        let base = value::class_new(
            "Base".to_string(),
            NONE,
            vec![
                ("__add__".to_string(), method(base_add, "__add__")),
                ("__radd__".to_string(), method(base_radd, "__radd__")),
            ],
        );
        let overriding = value::class_new(
            "Overriding".to_string(),
            base,
            vec![("__radd__".to_string(), method(derived_radd, "__radd__"))],
        );
        let inheriting = value::class_new("Inheriting".to_string(), base, Vec::new());
        let base_value = value::instance_new(base);
        let overriding_value = value::instance_new(overriding);
        let inheriting_value = value::instance_new(inheriting);

        // The derived override of `__radd__` is tried before `Base.__add__`.
        assert_eq!(binop(OP_ADD, base_value, overriding_value), TRUE);
        // Reversing the operands puts the subclass on the left: its inherited
        // `__add__` decides without asking the base's reflected method.
        assert_eq!(binop(OP_ADD, overriding_value, base_value), FALSE);
        // An inherited reflected method (same owner) keeps the left-first order.
        assert_eq!(binop(OP_ADD, base_value, inheriting_value), FALSE);

        // A `NotImplemented` from the subclass's reflected method falls through
        // to the base's `__add__`.
        let declining = value::class_new(
            "Declining".to_string(),
            base,
            vec![("__radd__".to_string(), method(not_implemented, "__radd__"))],
        );
        assert_eq!(
            binop(OP_ADD, base_value, value::instance_new(declining)),
            FALSE
        );
        assert!(!exc::pending(), "{}", pending_message());
    }

    /// The dynamic operators dispatch user dunders (`__mul__`, `__truediv__`,
    /// `__floordiv__`, `__mod__`, `__pow__`, bitwise and shifts), not only
    /// `+`/`-`/`@`.
    #[test]
    fn arithmetic_and_bitwise_dunders_dispatch() {
        extern "C" fn return_first(argv: *const i64) -> i64 {
            // SAFETY: the runtime passes a two-value argument vector.
            unsafe { *argv }
        }
        exc::init();
        let names = [
            "__imul__",
            "__mul__",
            "__rmul__",
            "__itruediv__",
            "__truediv__",
            "__rtruediv__",
            "__ifloordiv__",
            "__floordiv__",
            "__rfloordiv__",
            "__imod__",
            "__mod__",
            "__rmod__",
            "__ipow__",
            "__pow__",
            "__rpow__",
            "__iand__",
            "__and__",
            "__rand__",
            "__ior__",
            "__or__",
            "__ror__",
            "__ixor__",
            "__xor__",
            "__rxor__",
            "__ilshift__",
            "__lshift__",
            "__rlshift__",
            "__irshift__",
            "__rshift__",
            "__rrshift__",
        ];
        let methods: Vec<(String, i64)> = names
            .iter()
            .map(|name| (name.to_string(), method(return_first, name)))
            .collect();
        let class = value::class_new("Ops".to_string(), NONE, methods);
        let instance = value::instance_new(class);
        let one = int(1);

        for op in [
            OP_MUL,
            OP_DIV,
            OP_FLOOR_DIV,
            OP_MOD,
            OP_POW,
            OP_BIT_AND,
            OP_BIT_OR,
            OP_BIT_XOR,
            OP_SHL,
            OP_SHR,
        ] {
            assert_eq!(binop(op, instance, one), instance, "binary op {op}");
            assert_eq!(binop(op, one, instance), instance, "reflected op {op}");
            assert_eq!(
                inplace_binop(op, instance, one),
                instance,
                "in-place op {op}"
            );
            assert!(!exc::pending(), "{}", pending_message());
        }
    }

    /// `__imul__` returning `NotImplemented` falls back to the binary
    /// operator, exactly like CPython's in-place protocol.
    #[test]
    fn inplace_not_implemented_falls_back_to_binary() {
        extern "C" fn not_implemented(_argv: *const i64) -> i64 {
            value::NOT_IMPLEMENTED
        }
        extern "C" fn return_first(argv: *const i64) -> i64 {
            // SAFETY: the runtime passes a two-value argument vector.
            unsafe { *argv }
        }
        exc::init();
        let class = value::class_new(
            "Fallback".to_string(),
            NONE,
            vec![
                ("__imul__".to_string(), method(not_implemented, "__imul__")),
                ("__mul__".to_string(), method(return_first, "__mul__")),
            ],
        );
        let instance = value::instance_new(class);
        assert_eq!(inplace_binop(OP_MUL, instance, int(2)), instance);
        assert!(!exc::pending(), "{}", pending_message());
    }

    /// `__eq__ = None` is still invoked by the slot wrapper, so the operator
    /// raises `TypeError` instead of falling back (test_binop's
    /// `test_fallback_rmethod_blocking`).
    #[test]
    fn noncallable_comparison_method_raises_type_error() {
        exc::init();
        let blocked = value::class_new_full(
            "Blocked".to_string(),
            NONE,
            Vec::new(),
            vec![("__eq__".to_string(), NONE)],
        );
        assert_eq!(binop(OP_EQ, value::instance_new(blocked), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "'NoneType' object is not callable");
    }

    /// An overridden `__ne__` decides `!=`; only the inherited default
    /// negates `__eq__`.
    #[test]
    fn explicit_ne_is_not_replaced_by_negated_eq() {
        extern "C" fn ne_true(_argv: *const i64) -> i64 {
            TRUE
        }
        exc::init();
        let both = value::class_new(
            "Both".to_string(),
            NONE,
            vec![
                ("__eq__".to_string(), method(bool_true_eq, "__eq__")),
                ("__ne__".to_string(), method(ne_true, "__ne__")),
            ],
        );
        assert_eq!(
            binop(OP_NE, value::instance_new(both), value::instance_new(both)),
            TRUE
        );
        let only_eq = value::class_new(
            "OnlyEq".to_string(),
            NONE,
            vec![("__eq__".to_string(), method(bool_true_eq, "__eq__"))],
        );
        assert_eq!(
            binop(
                OP_NE,
                value::instance_new(only_eq),
                value::instance_new(only_eq)
            ),
            FALSE
        );
    }

    /// `2 == 2+0j` and `2 == Fraction(2, 1)` go through the numeric
    /// protocols (the native `Fraction` class implements `__eq__`), not
    /// identity.
    #[test]
    fn numeric_cross_type_equality_includes_complex_and_fraction() {
        exc::init();
        let two = int(2);
        let complex_two = builtins::build_complex(2.0, 0.0);
        assert_eq!(binop(OP_EQ, two, complex_two), TRUE);
        assert_eq!(binop(OP_EQ, complex_two, two), TRUE);
        assert_eq!(binop(OP_NE, two, complex_two), FALSE);
        assert_eq!(binop(OP_EQ, value::float_new(2.0), complex_two), TRUE);
        assert!(!exc::pending());

        let fraction = crate::modules::fractions::call("Fraction", &[int(2), int(1)]);
        assert!(!exc::pending());
        assert_eq!(binop(OP_EQ, two, fraction), TRUE);
        assert_eq!(binop(OP_NE, two, fraction), FALSE);

        // Ordering against complex stays undefined.
        binop(OP_LT, two, complex_two);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn identity_compares_tagged_values() {
        exc::init();
        assert_eq!(binop(OP_IS, NONE, NONE), TRUE);
        assert_eq!(binop(OP_IS, NONE, int(0)), FALSE);
        assert_eq!(binop(OP_IS_NOT, NONE, int(0)), TRUE);
        assert_eq!(binop(OP_IS, TRUE, TRUE), TRUE);
        assert_eq!(binop(OP_IS, TRUE, FALSE), FALSE);
        // Small integers are tagged immediates, so equal values are identical.
        assert_eq!(binop(OP_IS, int(7), int(7)), TRUE);
        // Heap values compare by pointer, not by content.
        let a = string("abc");
        let same = a;
        assert_eq!(binop(OP_IS, a, same), TRUE);
        assert_eq!(binop(OP_IS_NOT, a, string("abc")), TRUE);
        assert!(!exc::pending());
    }

    #[test]
    fn nan_comparisons_are_false() {
        exc::init();
        let nan = value::float_new(f64::NAN);
        assert_eq!(binop(OP_EQ, nan, nan), FALSE);
        assert_eq!(binop(OP_NE, nan, nan), TRUE);
        assert_eq!(binop(OP_LT, nan, value::float_new(1.0)), FALSE);
        assert!(!exc::pending());
    }

    #[test]
    fn booleans_are_numeric() {
        exc::init();
        assert_eq!(as_int(binop(OP_ADD, TRUE, TRUE)), 2);
        assert_eq!(binop(OP_EQ, TRUE, int(1)), TRUE);
        assert_eq!(as_int(unop(OP_NEG, TRUE)), -1);
    }

    #[test]
    fn container_operators() {
        exc::init();
        let a = value::list_new(vec![int(1), int(2)]);
        let b = value::list_new(vec![int(3)]);
        let joined = binop(OP_ADD, a, b);
        assert_eq!(value::as_list(joined), Some(&[int(1), int(2), int(3)][..]));
        // The operands are untouched (fresh list).
        assert_eq!(value::as_list(a), Some(&[int(1), int(2)][..]));
        assert!(!exc::pending());

        // Structural equality, including order-insensitive dicts.
        let same = value::list_new(vec![int(1), int(2)]);
        assert_eq!(binop(OP_EQ, a, same), TRUE);
        assert_eq!(binop(OP_NE, a, same), FALSE);
        assert_eq!(binop(OP_EQ, a, b), FALSE);

        let keys_a = [value::str_from_bytes(b"a"), value::str_from_bytes(b"b")];
        let values_a = [int(1), int(2)];
        let keys_b = [value::str_from_bytes(b"b"), value::str_from_bytes(b"a")];
        let values_b = [int(2), int(1)];
        let d1 = value::dict_new(vec![(keys_a[0], values_a[0]), (keys_a[1], values_a[1])]);
        let d2 = value::dict_new(vec![(keys_b[0], values_b[0]), (keys_b[1], values_b[1])]);
        assert_eq!(binop(OP_EQ, d1, d2), TRUE);
        assert_eq!(binop(OP_NE, d1, d2), FALSE);
        assert_eq!(binop(OP_EQ, d1, a), FALSE);

        // Lists compare lexicographically.
        assert_eq!(binop(OP_LT, a, b), TRUE);
        assert_eq!(binop(OP_GT, a, b), FALSE);
    }

    #[test]
    fn list_add_rejects_non_lists() {
        exc::init();
        let list = value::list_new(vec![int(1)]);
        let bad = binop(OP_ADD, list, int(2));
        assert_eq!(bad, NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for +: 'list' and 'int'"
        );
    }

    #[test]
    fn tuple_operators() {
        exc::init();
        let a = value::tuple_new(vec![int(1), int(2)]);
        let b = value::tuple_new(vec![int(3)]);
        let joined = binop(OP_ADD, a, b);
        assert_eq!(value::as_tuple(joined), Some(&[int(1), int(2), int(3)][..]));
        assert!(!exc::pending());

        let repeated = binop(OP_MUL, a, int(2));
        assert_eq!(
            value::as_tuple(repeated),
            Some(&[int(1), int(2), int(1), int(2)][..])
        );
        let repeated2 = binop(OP_MUL, int(2), a);
        assert_eq!(
            value::as_tuple(repeated2),
            Some(&[int(1), int(2), int(1), int(2)][..])
        );
        assert_eq!(value::as_tuple(binop(OP_MUL, a, int(-2))), Some(&[][..]));
        assert_eq!(value::as_tuple(binop(OP_MUL, a, int(0))), Some(&[][..]));
        assert_eq!(
            value::as_tuple(binop(OP_MUL, value::tuple_new(Vec::new()), int(1000))),
            Some(&[][..])
        );
        assert!(!exc::pending());

        // Structural equality; tuples never equal lists; ordering raises.
        assert_eq!(
            binop(OP_EQ, a, value::tuple_new(vec![int(1), int(2)])),
            TRUE
        );
        assert_eq!(
            binop(OP_NE, a, value::tuple_new(vec![int(1), int(3)])),
            TRUE
        );
        assert_eq!(
            binop(OP_EQ, a, value::list_new(vec![int(1), int(2)])),
            FALSE
        );
        assert!(!exc::pending());
        // Tuples compare lexicographically.
        assert_eq!(binop(OP_LT, a, b), TRUE);
        assert_eq!(binop(OP_GT, a, b), FALSE);

        // Bad operand combinations keep the standard TypeError.
        exc::init();
        binop(OP_ADD, a, int(1));
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for +: 'tuple' and 'int'"
        );
    }

    #[test]
    fn tuple_repetition_overflow_is_reported() {
        exc::init();
        let a = value::tuple_new(vec![int(1), int(2)]);
        let v = binop(OP_MUL, a, int(value::MAX_INT));
        assert_eq!(v, NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
    }

    #[test]
    fn unary_operators() {
        exc::init();
        assert_eq!(as_int(unop(OP_NEG, int(5))), -5);
        assert_eq!(as_int(unop(OP_POS, int(5))), 5);
        assert_eq!(as_float(unop(OP_NEG, value::float_new(2.5))), -2.5);
        assert_eq!(unop(OP_NOT, int(0)), TRUE);
        assert_eq!(unop(OP_NOT, int(3)), FALSE);
        assert_eq!(unop(OP_NOT, NONE), TRUE);
        assert_eq!(unop(OP_NOT, value::str_from_bytes(b"")), TRUE);
        assert_eq!(unop(OP_NOT, value::float_new(0.0)), TRUE);
        assert_eq!(unop(OP_NOT, value::float_new(0.5)), FALSE);

        unop(OP_NEG, value::str_from_bytes(b"x"));
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    /// `-obj`, `+obj` and `~obj` dispatch the class's unary dunders
    /// (`test_class.py`'s `testUnaryOps`).
    #[test]
    fn unary_operators_dispatch_instance_dunders() {
        exc::init();
        extern "C" fn returns_seven(_argv: *const i64) -> i64 {
            int(7)
        }
        extern "C" fn returns_nine(_argv: *const i64) -> i64 {
            int(9)
        }
        extern "C" fn returns_five(_argv: *const i64) -> i64 {
            int(5)
        }
        let class = value::class_new(
            "Unary".to_string(),
            NONE,
            vec![
                (
                    "__neg__".to_string(),
                    value::function_new(
                        returns_seven as *const () as usize,
                        1,
                        "__neg__".to_string(),
                    ),
                ),
                (
                    "__pos__".to_string(),
                    value::function_new(
                        returns_nine as *const () as usize,
                        1,
                        "__pos__".to_string(),
                    ),
                ),
                (
                    "__invert__".to_string(),
                    value::function_new(
                        returns_five as *const () as usize,
                        1,
                        "__invert__".to_string(),
                    ),
                ),
            ],
        );
        let instance = value::instance_new(class);
        assert_eq!(as_int(unop(OP_NEG, instance)), 7);
        assert_eq!(as_int(unop(OP_POS, instance)), 9);
        assert_eq!(as_int(unop(OP_INVERT, instance)), 5);
        assert!(!exc::pending());

        // A plain instance reports its class in the operand error.
        let plain = value::instance_new(value::class_new("Empty".to_string(), NONE, Vec::new()));
        unop(OP_NEG, plain);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "bad operand type for unary -: 'Empty'");
    }

    fn string(s: &str) -> i64 {
        value::str_from_bytes(s.as_bytes())
    }

    fn bytes(bytes: &[u8]) -> i64 {
        value::bytes_from_slice(bytes)
    }

    fn list(items: &[i64]) -> i64 {
        value::list_new(items.to_vec())
    }

    fn tuple(items: &[i64]) -> i64 {
        value::tuple_new(items.to_vec())
    }

    fn set(items: &[i64]) -> i64 {
        value::set_new(items.to_vec())
    }

    fn dict(pairs: &[(i64, i64)]) -> i64 {
        value::dict_new(pairs.to_vec())
    }

    #[test]
    fn membership_over_all_iterable_types() {
        exc::init();
        let items = list(&[int(1), int(2), int(3)]);
        assert_eq!(binop(OP_IN, int(2), items), TRUE);
        assert_eq!(binop(OP_IN, int(9), items), FALSE);
        assert_eq!(binop(OP_NOT_IN, int(9), items), TRUE);
        assert_eq!(binop(OP_NOT_IN, int(2), items), FALSE);

        let pair = tuple(&[int(1), int(2)]);
        assert_eq!(binop(OP_IN, int(1), pair), TRUE);
        assert_eq!(binop(OP_NOT_IN, int(7), pair), TRUE);

        let text = string("abc");
        assert_eq!(binop(OP_IN, string("b"), text), TRUE);
        assert_eq!(binop(OP_IN, string("bc"), text), TRUE);
        assert_eq!(binop(OP_IN, string("z"), text), FALSE);
        assert_eq!(binop(OP_NOT_IN, string("z"), text), TRUE);

        let d = dict(&[(string("a"), int(1))]);
        assert_eq!(binop(OP_IN, string("a"), d), TRUE);
        assert_eq!(binop(OP_IN, string("b"), d), FALSE);

        let s = set(&[int(1), int(2)]);
        assert_eq!(binop(OP_IN, int(1), s), TRUE);
        assert_eq!(binop(OP_IN, int(3), s), FALSE);
        assert_eq!(binop(OP_NOT_IN, int(3), s), TRUE);
        assert!(!exc::pending());
    }

    #[test]
    fn membership_error_messages() {
        exc::init();
        assert_eq!(binop(OP_IN, int(1), string("abc")), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "'in <string>' requires string as left operand, not int"
        );

        exc::init();
        assert_eq!(binop(OP_IN, int(1), int(2)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "argument of type 'int' is not a container or iterable"
        );

        // None is hashable, so this is a plain lookup and yields False.
        exc::init();
        assert_eq!(binop(OP_IN, NONE, set(&[int(1)])), FALSE);
        assert!(!exc::pending());

        let unhashable = list(&[int(1)]);
        assert_eq!(binop(OP_IN, unhashable, set(&[int(1)])), NONE);
        assert_eq!(
            pending_message(),
            "cannot use 'list' as a set element (unhashable type: 'list')"
        );

        exc::init();
        assert_eq!(binop(OP_IN, unhashable, dict(&[(int(1), int(2))])), NONE);
        assert_eq!(
            pending_message(),
            "cannot use 'list' as a dict key (unhashable type: 'list')"
        );
    }

    #[test]
    fn range_membership() {
        exc::init();
        let ascending = value::range_new(0, 10, 1);
        let stepped = value::range_new(0, 10, 2);
        let descending = value::range_new(5, 0, -2);

        assert_eq!(binop(OP_IN, int(5), ascending), TRUE);
        assert_eq!(binop(OP_IN, int(10), ascending), FALSE);
        assert_eq!(binop(OP_IN, int(-1), ascending), FALSE);
        assert_eq!(binop(OP_IN, int(0), stepped), TRUE);
        assert_eq!(binop(OP_IN, int(2), stepped), TRUE);
        assert_eq!(binop(OP_IN, int(1), stepped), FALSE);
        assert_eq!(binop(OP_IN, int(5), descending), TRUE);
        assert_eq!(binop(OP_IN, int(3), descending), TRUE);
        assert_eq!(binop(OP_IN, int(4), descending), FALSE);
        assert_eq!(binop(OP_IN, TRUE, stepped), FALSE);
        assert_eq!(binop(OP_IN, int(1), value::range_new(0, 10, 1)), TRUE);
        assert_eq!(binop(OP_NOT_IN, int(10), ascending), TRUE);

        // Integral floats compare numerically; other values are absent.
        assert_eq!(binop(OP_IN, value::float_new(3.0), ascending), TRUE);
        assert_eq!(binop(OP_IN, value::float_new(3.5), ascending), FALSE);
        assert_eq!(binop(OP_IN, value::float_new(f64::NAN), ascending), FALSE);
        let a = value::str_from_bytes(b"a");
        assert_eq!(binop(OP_IN, a, ascending), FALSE);
        assert!(!exc::pending());

        // Ranges index by position like CPython: `r[i] == r.start + i*r.step`.
        assert_eq!(crate::container::subscript(ascending, int(0)), int(0));
        assert_eq!(crate::container::subscript(ascending, int(-1)), int(9));
        assert_eq!(crate::container::subscript(descending, int(-1)), int(1));
        assert!(!exc::pending());
    }

    #[test]
    fn set_difference_and_unsupported_add() {
        exc::init();
        let a = set(&[int(1), int(2), int(3)]);
        let b = set(&[int(2), int(3), int(4)]);
        let diff = binop(OP_SUB, a, b);
        assert_eq!(value::as_set(diff), Some(&[int(1)][..]));

        assert_eq!(binop(OP_SUB, a, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for -: 'set' and 'int'"
        );

        exc::init();
        assert_eq!(binop(OP_ADD, a, b), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for +: 'set' and 'set'"
        );
    }

    #[test]
    fn set_comparisons_compare_by_inclusion() {
        exc::init();
        let small = set(&[int(1), int(2)]);
        let big = set(&[int(1), int(2), int(3)]);
        assert_eq!(binop(OP_LT, small, big), TRUE);
        assert_eq!(binop(OP_LE, small, big), TRUE);
        assert_eq!(binop(OP_LT, small, small), FALSE);
        assert_eq!(binop(OP_LE, small, small), TRUE);
        assert_eq!(binop(OP_GT, big, small), TRUE);
        assert_eq!(binop(OP_GE, big, small), TRUE);
        assert_eq!(binop(OP_GT, small, small), FALSE);
        assert_eq!(binop(OP_GE, small, small), TRUE);
        // Disjoint sets are not ordered either way.
        assert_eq!(binop(OP_LT, set(&[int(1)]), set(&[int(2)])), FALSE);
        assert_eq!(binop(OP_GE, set(&[int(1)]), set(&[int(2)])), FALSE);
        // A non-set operand keeps the generic type error.
        assert_eq!(binop(OP_LT, small, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn bitwise_integer_and_bool_semantics() {
        exc::init();
        assert_eq!(as_int(binop(OP_BIT_AND, int(6), int(3))), 2);
        assert_eq!(as_int(binop(OP_BIT_OR, int(6), int(3))), 7);
        assert_eq!(as_int(binop(OP_BIT_XOR, int(6), int(3))), 5);
        assert_eq!(as_int(binop(OP_SHL, int(1), int(4))), 16);
        assert_eq!(as_int(binop(OP_SHR, int(-8), int(1))), -4);
        assert!(!exc::pending());

        // Two booleans keep the boolean result; a mixed pair is an int.
        assert_eq!(binop(OP_BIT_AND, TRUE, TRUE), TRUE);
        assert_eq!(binop(OP_BIT_AND, TRUE, FALSE), FALSE);
        assert_eq!(binop(OP_BIT_OR, FALSE, FALSE), FALSE);
        assert_eq!(binop(OP_BIT_XOR, TRUE, TRUE), FALSE);
        assert_eq!(binop(OP_BIT_OR, TRUE, int(2)), int(3));
        assert!(!exc::pending());
    }

    #[test]
    fn bitwise_rejects_non_integers() {
        exc::init();
        let text = value::str_from_bytes(b"x");
        assert_eq!(binop(OP_BIT_AND, text, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for &: 'str' and 'int'"
        );

        exc::init();
        assert_eq!(binop(OP_BIT_OR, value::float_new(1.5), int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for |: 'float' and 'int'"
        );

        exc::init();
        assert_eq!(binop(OP_SHL, int(1), text), NONE);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for <<: 'int' and 'str'"
        );
    }

    extern "C" fn op_returns_41(_argv: *const i64) -> i64 {
        int(41)
    }

    extern "C" fn op_returns_42(_argv: *const i64) -> i64 {
        int(42)
    }

    extern "C" fn op_returns_43(_argv: *const i64) -> i64 {
        int(43)
    }

    extern "C" fn op_returns_44(_argv: *const i64) -> i64 {
        int(44)
    }

    extern "C" fn op_returns_45(_argv: *const i64) -> i64 {
        int(45)
    }

    extern "C" fn op_returns_46(_argv: *const i64) -> i64 {
        int(46)
    }

    extern "C" fn op_returns_47(_argv: *const i64) -> i64 {
        int(47)
    }

    extern "C" fn op_returns_not_implemented(_argv: *const i64) -> i64 {
        value::NOT_IMPLEMENTED
    }

    fn dunder(name: &str, function: usize) -> (String, i64) {
        (
            name.to_string(),
            value::function_new(function as *const () as usize, 2, name.to_string()),
        )
    }

    fn instance_with(entries: Vec<(String, i64)>) -> i64 {
        value::instance_new(value::class_new("Ops".to_string(), NONE, entries))
    }

    #[test]
    fn bitwise_shift_and_pow_dispatch_instance_dunders() {
        exc::init();
        let cases = [
            (
                OP_BIT_OR,
                "__or__",
                op_returns_41 as *const () as usize,
                41i64,
            ),
            (
                OP_BIT_AND,
                "__and__",
                op_returns_42 as *const () as usize,
                42i64,
            ),
            (
                OP_BIT_XOR,
                "__xor__",
                op_returns_43 as *const () as usize,
                43i64,
            ),
            (
                OP_SHL,
                "__lshift__",
                op_returns_44 as *const () as usize,
                44i64,
            ),
            (
                OP_SHR,
                "__rshift__",
                op_returns_45 as *const () as usize,
                45i64,
            ),
            (
                OP_POW,
                "__pow__",
                op_returns_46 as *const () as usize,
                46i64,
            ),
        ];
        for (op, name, function, expected) in cases {
            let receiver = instance_with(vec![dunder(name, function)]);
            assert_eq!(
                as_int(binop(op, receiver, int(1))),
                expected,
                "{name} must dispatch"
            );
            assert!(!exc::pending(), "{name} dispatch left an exception");
        }

        // The reflected form is tried when the left operand is native.
        let reflected = instance_with(vec![dunder("__ror__", op_returns_47 as *const () as usize)]);
        assert_eq!(as_int(binop(OP_BIT_OR, int(1), reflected)), 47);
        let reflected_pow = instance_with(vec![dunder(
            "__rpow__",
            op_returns_47 as *const () as usize,
        )]);
        assert_eq!(as_int(binop(OP_POW, int(2), reflected_pow)), 47);
        assert!(!exc::pending());
    }

    #[test]
    fn binary_dunders_fall_back_to_type_error_on_not_implemented() {
        exc::init();
        let left = instance_with(vec![dunder(
            "__or__",
            op_returns_not_implemented as *const () as usize,
        )]);
        assert_eq!(binop(OP_BIT_OR, left, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for |: 'Ops' and 'int'"
        );

        // Both sides declining ends the protocol with a `TypeError`, not the
        // `NotImplemented` singleton.
        exc::init();
        let right = instance_with(vec![dunder(
            "__ror__",
            op_returns_not_implemented as *const () as usize,
        )]);
        assert_eq!(binop(OP_BIT_OR, left, right), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for |: 'Ops' and 'Ops'"
        );

        exc::init();
        let shift = instance_with(vec![dunder(
            "__lshift__",
            op_returns_not_implemented as *const () as usize,
        )]);
        assert_eq!(binop(OP_SHL, shift, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for <<: 'Ops' and 'int'"
        );

        exc::init();
        let matmul_right = instance_with(vec![dunder(
            "__rmatmul__",
            op_returns_not_implemented as *const () as usize,
        )]);
        assert_eq!(binop(OP_MATMUL, left, matmul_right), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for @: 'Ops' and 'Ops'"
        );
    }

    #[test]
    fn shift_counts_are_bounded() {
        exc::init();
        assert_eq!(binop(OP_SHL, int(1), int(-1)), NONE);
        assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(pending_message(), "negative shift count");

        exc::init();
        assert_eq!(binop(OP_SHR, int(1), int(-1)), NONE);
        assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(pending_message(), "negative shift count");

        // Leaving the tagged range promotes instead of raising.
        exc::init();
        let shifted = binop(OP_SHL, int(value::MAX_INT), int(1));
        assert!(!exc::pending());
        assert!(value::is_bigint(shifted));
        assert_eq!(value::to_string(shifted), "2305843009213693950");

        // Huge right shifts saturate like Python.
        exc::init();
        assert_eq!(as_int(binop(OP_SHR, int(-1), int(100))), -1);
        assert_eq!(as_int(binop(OP_SHR, int(1), int(100))), 0);
        assert!(!exc::pending());
    }

    #[test]
    fn invert_is_defined_for_ints_and_bools() {
        exc::init();
        assert_eq!(as_int(unop(OP_INVERT, int(5))), -6);
        assert_eq!(as_int(unop(OP_INVERT, int(0))), -1);
        assert_eq!(as_int(unop(OP_INVERT, int(-6))), 5);
        // `bool` is numerically an int.
        assert_eq!(as_int(unop(OP_INVERT, TRUE)), -2);
        assert_eq!(as_int(unop(OP_INVERT, FALSE)), -1);
        assert!(!exc::pending());

        exc::init();
        assert_eq!(unop(OP_INVERT, value::float_new(1.5)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(pending_message(), "bad operand type for unary ~: 'float'");

        exc::init();
        assert_eq!(unop(OP_INVERT, value::str_from_bytes(b"x")), NONE);
        assert_eq!(pending_message(), "bad operand type for unary ~: 'str'");
    }

    /// Arbitrary-precision literal through the normalizing constructor.
    fn big(text: &str) -> i64 {
        value::bigint_new(text.parse::<BigInt>().expect("big literal"))
    }

    #[test]
    fn bigint_arithmetic_is_exact() {
        exc::init();
        let two_100 = binop(OP_POW, int(2), int(100));
        assert!(value::is_bigint(two_100));
        assert_eq!(value::to_string(two_100), "1267650600228229401496703205376");

        let two_200 = binop(OP_MUL, two_100, two_100);
        assert_eq!(
            value::to_string(two_200),
            "1606938044258990275541962092341162602522202993782792835301376"
        );

        let sum = binop(OP_ADD, two_200, two_100);
        assert_eq!(
            value::to_string(binop(OP_SUB, sum, two_100)),
            value::to_string(two_200)
        );
        assert!(!exc::pending());

        // Negative operands and subtraction across zero stay exact.
        let negative = binop(OP_SUB, int(0), two_100);
        assert_eq!(
            value::as_bigint(negative),
            Some(
                &"-1267650600228229401496703205376"
                    .parse::<BigInt>()
                    .expect("literal")
            )
        );
        assert_eq!(
            value::to_string(unop(OP_NEG, negative)),
            value::to_string(two_100)
        );
        assert_eq!(
            value::to_string(unop(OP_POS, negative)),
            value::to_string(negative)
        );
        assert!(!exc::pending());

        // BigInt mixed with a tagged int.
        let mixed = binop(OP_ADD, big("100000000000000000000"), int(1));
        assert_eq!(value::to_string(mixed), "100000000000000000001");
        assert!(!exc::pending());
    }

    #[test]
    fn bigint_floor_division_and_modulo() {
        exc::init();
        let negative = big("-1000000000000000000000000000004");
        assert_eq!(
            value::to_string(binop(OP_FLOOR_DIV, negative, int(3))),
            "-333333333333333333333333333335"
        );
        assert_eq!(value::to_string(binop(OP_MOD, negative, int(3))), "1");
        assert_eq!(
            value::to_string(binop(OP_FLOOR_DIV, negative, int(-3))),
            "333333333333333333333333333334"
        );
        assert_eq!(value::to_string(binop(OP_MOD, negative, int(-3))), "-2");

        let positive = big("1000000000000000000000000000000");
        assert_eq!(
            value::to_string(binop(OP_FLOOR_DIV, positive, int(3))),
            "333333333333333333333333333333"
        );
        assert_eq!(value::to_string(binop(OP_MOD, positive, int(3))), "1");
        assert!(!exc::pending());

        // `i64::MIN`-style tagged edge promotes: MIN_INT // -1 == 2^60.
        let promoted = binop(OP_FLOOR_DIV, int(value::MIN_INT), int(-1));
        assert!(value::is_bigint(promoted));
        assert_eq!(value::to_string(promoted), "1152921504606846976");
        assert_eq!(
            value::as_integer(binop(OP_MOD, int(value::MIN_INT), int(-1))),
            Some(0)
        );
        assert!(!exc::pending());

        exc::init();
        assert_eq!(binop(OP_FLOOR_DIV, positive, int(0)), NONE);
        assert_eq!(pending_message(), "division by zero");
        exc::init();
        assert_eq!(binop(OP_MOD, positive, int(0)), NONE);
        assert_eq!(pending_message(), "division by zero");
    }

    #[test]
    fn bigint_bitwise_shifts_and_pow_limits() {
        exc::init();
        let two_100 = binop(OP_SHL, int(1), int(100));
        assert_eq!(value::to_string(two_100), "1267650600228229401496703205376");
        assert_eq!(value::to_string(binop(OP_SHR, two_100, int(99))), "2");
        assert_eq!(value::to_string(binop(OP_BIT_AND, two_100, int(0xff))), "0");
        assert_eq!(
            value::to_string(binop(OP_BIT_OR, two_100, int(1))),
            "1267650600228229401496703205377"
        );
        assert_eq!(
            value::to_string(binop(OP_BIT_XOR, two_100, int(1))),
            "1267650600228229401496703205377"
        );
        assert_eq!(
            value::to_string(unop(OP_INVERT, two_100)),
            "-1267650600228229401496703205377"
        );

        // Negative operands use two's-complement bit patterns.
        let negative = big("-1267650600228229401496703205376");
        assert_eq!(
            value::to_string(binop(OP_BIT_AND, negative, int(0xff))),
            "0"
        );
        assert_eq!(value::to_string(binop(OP_SHR, negative, int(100))), "-1");
        assert_eq!(
            value::to_string(binop(OP_BIT_AND, negative, int(-1))),
            "-1267650600228229401496703205376"
        );
        assert!(!exc::pending());

        // Negative shift counts raise even with a BigInt base.
        exc::init();
        assert_eq!(binop(OP_SHR, negative, int(-1)), NONE);
        assert_eq!(exc::pending_tag(), exc::VALUE_ERROR as i64);
        assert_eq!(pending_message(), "negative shift count");

        // Impractical exponents and shifts raise instead of exhausting memory.
        exc::init();
        assert_eq!(binop(OP_POW, int(2), big("100000000000000000000")), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        assert_eq!(pending_message(), "integer overflow");
        exc::init();
        assert_eq!(binop(OP_SHL, int(1), big("100000000000000000000")), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        exc::clear();

        // Trivial bases stay cheap for any non-negative exponent.
        assert_eq!(
            as_int(binop(OP_POW, int(1), big("100000000000000000000"))),
            1
        );
        assert_eq!(
            as_int(binop(OP_POW, int(0), big("100000000000000000000"))),
            0
        );
        assert_eq!(
            as_int(binop(OP_POW, int(-1), big("100000000000000000001"))),
            -1
        );
        assert_eq!(
            as_int(binop(OP_POW, int(-1), big("100000000000000000000"))),
            1
        );
        assert!(!exc::pending());

        // Negative exponents keep the float result; an exponent too large for
        // `f64` underflows to zero exactly like CPython.
        assert_eq!(as_float(binop(OP_POW, int(2), int(-1))), 0.5);
        assert_eq!(
            as_float(binop(OP_POW, int(2), big("-100000000000000000000"))),
            0.0
        );
        assert!(!exc::pending());
    }

    #[test]
    fn bigint_comparisons_are_exact() {
        exc::init();
        let two_100 = binop(OP_SHL, int(1), int(100));
        let same = binop(OP_SHL, int(1), int(100));
        assert_eq!(binop(OP_EQ, two_100, same), TRUE);
        assert_eq!(binop(OP_NE, two_100, same), FALSE);
        assert_eq!(binop(OP_LT, two_100, same), FALSE);
        assert_eq!(binop(OP_LE, two_100, same), TRUE);

        assert_eq!(binop(OP_GT, two_100, int(value::MAX_INT)), TRUE);
        assert_eq!(binop(OP_LT, int(value::MAX_INT), two_100), TRUE);
        assert_eq!(
            binop(OP_GT, two_100, big("1267650600228229401496703205375")),
            TRUE
        );

        // Comparing against a float is exact, not lossy.
        assert_eq!(
            binop(OP_EQ, two_100, value::float_new(2f64.powi(100))),
            TRUE
        );
        assert_eq!(binop(OP_GT, two_100, value::float_new(2f64.powi(99))), TRUE);
        assert_eq!(binop(OP_LT, two_100, value::float_new(f64::INFINITY)), TRUE);
        assert_eq!(binop(OP_EQ, two_100, value::float_new(f64::NAN)), FALSE);
        assert!(!exc::pending());

        // Mismatched types keep Python's equality/ordering split.
        let text = value::str_from_bytes(b"x");
        assert_eq!(binop(OP_EQ, two_100, text), FALSE);
        exc::init();
        assert_eq!(binop(OP_LT, two_100, text), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    #[test]
    fn bigint_float_mixing_and_overflow() {
        exc::init();
        let two_100 = binop(OP_SHL, int(1), int(100));
        assert_eq!(
            as_float(binop(OP_MUL, two_100, value::float_new(0.5))),
            2f64.powi(99)
        );
        assert_eq!(as_float(binop(OP_DIV, two_100, int(2))), 2f64.powi(99));
        assert_eq!(
            as_float(binop(OP_ADD, value::float_new(0.5), two_100)),
            2f64.powi(100) + 0.5
        );
        assert!(!exc::pending());

        // An integer beyond the f64 range cannot mix with floats.
        exc::init();
        let enormous = binop(OP_SHL, int(1), int(2000));
        assert_eq!(binop(OP_ADD, enormous, value::float_new(1.0)), NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        assert_eq!(pending_message(), "int too large to convert to float");
    }

    #[test]
    fn type_or_composes_left_associative_chains() {
        exc::init();
        let a = class("UnionA");
        let b = class("UnionB");
        let c = class("UnionC");
        let d = class("UnionD");

        let two = binop(OP_BIT_OR, a, b);
        assert_eq!(union_args(two), vec![a, b]);
        assert_eq!(value::repr(two), "UnionA | UnionB");

        // Left-associative chains keep appending: `(A | B) | C`.
        let three = binop(OP_BIT_OR, two, c);
        assert_eq!(union_args(three), vec![a, b, c]);
        assert_eq!(value::repr(three), "UnionA | UnionB | UnionC");

        // Four operands, with the right-nested spelling flattening identically.
        let four = binop(OP_BIT_OR, three, d);
        assert_eq!(union_args(four), vec![a, b, c, d]);
        let right_nested = binop(OP_BIT_OR, a, binop(OP_BIT_OR, b, c));
        assert_eq!(union_args(right_nested), vec![a, b, c]);
        assert!(!exc::pending());
    }

    #[test]
    fn type_or_accepts_extension_type_handles() {
        exc::init();
        let validator = extension_type("pydantic_core.SchemaValidator");
        let serializer = extension_type("pydantic_core.SchemaSerializer");
        let pluggable = class("PluggableSchemaValidator");

        // `SchemaValidator | PluggableSchemaValidator | SchemaSerializer`, the
        // pydantic `ValSer` type-variable bound.
        let bound = binop(OP_BIT_OR, validator, pluggable);
        assert_eq!(union_args(bound), vec![validator, pluggable]);
        let chain = binop(OP_BIT_OR, bound, serializer);
        assert_eq!(union_args(chain), vec![validator, pluggable, serializer]);
        assert!(!exc::pending());

        // `typing.Union[A, B]` is a native union; an extension type composes
        // on either operand side.
        let typing_union = crate::modules::types::union_new(&[pluggable, serializer]);
        let left = binop(OP_BIT_OR, typing_union, validator);
        assert_eq!(union_args(left), vec![pluggable, serializer, validator]);
        let right = binop(OP_BIT_OR, validator, typing_union);
        assert_eq!(union_args(right), vec![validator, pluggable, serializer]);
        assert!(!exc::pending());

        // `None` joins like any other member.
        let optional = binop(OP_BIT_OR, validator, NONE);
        assert_eq!(union_args(optional), vec![validator, NONE]);
        assert!(!exc::pending());
    }

    #[test]
    fn type_or_accepts_generic_alias_operands() {
        exc::init();
        let json_tuple = tuple_alias(vec![value::str_from_bytes(b"_HashableJsonValue"), NONE]);
        assert_eq!(
            value::instance_class_name(json_tuple),
            Some("_GenericAlias")
        );

        // `tuple['_HashableJsonValue', ...] | None`: the alias is a member
        // itself, never replaced by its origin.
        let optional = binop(OP_BIT_OR, json_tuple, NONE);
        assert_eq!(union_args(optional), vec![json_tuple, NONE]);
        assert_eq!(union_args(optional)[0], json_tuple);
        assert!(!exc::pending());

        // Mixed chain, left-associative: class | alias | nested alias | None.
        let a = class("UnionA");
        let nested = tuple_alias(vec![
            value::tuple_new(vec![value::str_from_bytes(b"str"), json_tuple]),
            NONE,
        ]);
        let chain = binop(OP_BIT_OR, a, json_tuple);
        assert_eq!(union_args(chain), vec![a, json_tuple]);
        let chain = binop(OP_BIT_OR, chain, nested);
        assert_eq!(union_args(chain), vec![a, json_tuple, nested]);
        let chain = binop(OP_BIT_OR, chain, NONE);
        assert_eq!(union_args(chain), vec![a, json_tuple, nested, NONE]);
        assert!(!exc::pending());

        // The alias also composes from the left, and repeating the same alias
        // value keeps its identity (`A | A is A`).
        let reverse = binop(OP_BIT_OR, json_tuple, a);
        assert_eq!(union_args(reverse), vec![json_tuple, a]);
        assert_eq!(binop(OP_BIT_OR, json_tuple, json_tuple), json_tuple);
        assert!(!exc::pending());
    }

    #[test]
    fn type_or_flattens_and_deduplicates_members() {
        exc::init();
        let a = class("UnionA");
        let b = class("UnionB");

        // A repeated class collapses, and a one-member union is its member.
        assert_eq!(binop(OP_BIT_OR, a, a), a);
        let repeated = binop(OP_BIT_OR, binop(OP_BIT_OR, a, b), a);
        assert_eq!(union_args(repeated), vec![a, b]);

        // Two handles for *one* extension type object are the same member:
        // `A | A` keeps the first handle instead of building a new union.
        let validator_type = extension_type_pointer("pydantic_core.SchemaValidator");
        let first = extension_type_handle(validator_type, "pydantic_core.SchemaValidator");
        let second = extension_type_handle(validator_type, "pydantic_core.SchemaValidator");
        assert_ne!(first, second);
        assert_eq!(binop(OP_BIT_OR, first, second), first);
        assert_eq!(binop(OP_BIT_OR, second, first), second);
        let mixed = binop(OP_BIT_OR, binop(OP_BIT_OR, first, b), second);
        assert_eq!(union_args(mixed), vec![first, b]);

        // Distinct `PyTypeObject`s are distinct members even when they share a
        // name: CPython deduplicates types by identity, not by spelling.
        let other = extension_type("pydantic_core.SchemaValidator");
        let distinct = binop(OP_BIT_OR, first, other);
        assert_eq!(union_args(distinct), vec![first, other]);

        // A union used as an operand is spliced, never nested.
        let nested = binop(OP_BIT_OR, binop(OP_BIT_OR, a, b), binop(OP_BIT_OR, b, a));
        assert_eq!(union_args(nested), vec![a, b]);
        assert!(!exc::pending());
    }

    #[test]
    fn type_or_rejects_non_types() {
        exc::init();
        let validator = extension_type("pydantic_core.SchemaValidator");

        // An extension type is a class: the operator error names `type`.
        assert_eq!(binop(OP_BIT_OR, validator, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for |: 'type' and 'int'"
        );

        exc::init();
        assert_eq!(binop(OP_BIT_OR, int(1), validator), NONE);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for |: 'int' and 'type'"
        );

        // Native classes keep the same message on the bitwise fallback.
        exc::init();
        let a = class("UnionA");
        assert_eq!(binop(OP_BIT_OR, a, int(1)), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for |: 'type' and 'int'"
        );

        exc::init();
        assert_eq!(binop(OP_BIT_OR, value::str_from_bytes(b"x"), int(1)), NONE);
        assert_eq!(
            pending_message(),
            "unsupported operand type(s) for |: 'str' and 'int'"
        );
    }

    /// The cached native class `type(x)` returns and the builtin function
    /// spelling source code names denote one Python type object, so `is` and
    /// `is not` must agree (`type([]) is list`). Different type names and
    /// user values keep ordinary identity.
    #[test]
    fn builtin_type_spellings_share_identity() {
        exc::init();
        let list_spelling = value::builtin_function_new(hydro_ir::Builtin::List);
        let list_class = value::native_class("list");
        assert_eq!(binop(OP_IS, list_class, list_spelling), TRUE);
        assert_eq!(binop(OP_IS_NOT, list_class, list_spelling), FALSE);
        assert_eq!(binop(OP_IS, list_class, list_class), TRUE);

        let dict_spelling = value::builtin_function_new(hydro_ir::Builtin::Dict);
        assert_eq!(binop(OP_IS, list_spelling, dict_spelling), FALSE);
        assert_eq!(binop(OP_IS_NOT, list_spelling, dict_spelling), TRUE);

        // A user class named after a builtin is not the cached type.
        let impostor = value::class_new("list".to_string(), value::NONE, Vec::new());
        assert_eq!(binop(OP_IS, impostor, list_spelling), FALSE);
        assert!(!exc::pending());
    }

    /// Two accesses of `a.f` are one bound method even though they are distinct
    /// handles: equality uses receiver identity plus the class function, and
    /// the hash stays consistent for equal methods (test_class
    /// `testHashComparisonOfMethods`).
    #[test]
    fn bound_methods_compare_by_receiver_and_function() {
        exc::init();
        let method = value::function_new(0, 1, "f".to_string());
        let other = value::function_new(0, 1, "g".to_string());
        let class = value::class_new(
            "A".to_string(),
            NONE,
            vec![
                ("f".to_string(), method),
                ("alias".to_string(), method),
                ("g".to_string(), other),
            ],
        );
        let receiver = value::instance_new(class);
        let neutral = value::instance_new(class);

        let first = value::bound_method_new(receiver, "f".to_string());
        let second = value::bound_method_new(receiver, "f".to_string());
        assert_ne!(first, second);
        assert_eq!(binop(OP_EQ, first, second), TRUE);
        assert_eq!(binop(OP_NE, first, second), FALSE);
        assert_eq!(
            crate::container::key_hash(first),
            crate::container::key_hash(second)
        );

        // A second class name bound to the same function is the same method;
        // a different receiver or a different class function is not.
        let aliased = value::bound_method_new(receiver, "alias".to_string());
        assert_eq!(binop(OP_EQ, first, aliased), TRUE);
        assert_eq!(
            crate::container::key_hash(first),
            crate::container::key_hash(aliased)
        );
        assert_eq!(
            binop(
                OP_EQ,
                first,
                value::bound_method_new(neutral, "f".to_string())
            ),
            FALSE
        );
        assert_eq!(
            binop(
                OP_EQ,
                first,
                value::bound_method_new(receiver, "g".to_string())
            ),
            FALSE
        );

        // A plain class function is not the bound method.
        assert_eq!(binop(OP_EQ, method, first), FALSE);

        // Method ordering stays unsupported, exactly like CPython.
        exc::init();
        assert_eq!(binop(OP_LT, first, second), NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }

    /// `super()` and classmethod descriptors bind a method through
    /// `functools.partial`; that spelling is the same bound method
    /// (test_super `test_special_methods`/`test_deep_copying`).
    #[test]
    fn partial_bound_methods_match_the_bound_method_spelling() {
        exc::init();
        let function = value::function_new(0, 1, "f".to_string());
        let class = value::class_new("P".to_string(), NONE, vec![("f".to_string(), function)]);
        let receiver = value::instance_new(class);
        let bound = value::bound_method_new(receiver, "f".to_string());
        let partial = value::partial_new(function, vec![receiver]);
        assert_eq!(binop(OP_EQ, bound, partial), TRUE);
        assert_eq!(binop(OP_EQ, partial, bound), TRUE);
        assert_eq!(
            crate::container::key_hash(bound),
            crate::container::key_hash(partial)
        );

        // A plain partial with extra arguments is an ordinary callable, not a
        // bound method: distinct handles stay unequal.
        let plain = value::partial_new(function, vec![receiver, int(1)]);
        let same_shape = value::partial_new(function, vec![receiver, int(1)]);
        assert_eq!(binop(OP_EQ, plain, same_shape), FALSE);
        assert_eq!(binop(OP_NE, plain, same_shape), TRUE);

        // `super(C, E).__reduce__` binds a normal method to the *class*
        // receiver; the runtime spells `E.__reduce__` as the class function
        // itself, so both spellings of that stored function are equal.
        let class_bound = value::partial_new(function, vec![class]);
        assert_eq!(binop(OP_EQ, class_bound, function), TRUE);
        assert_eq!(binop(OP_EQ, function, class_bound), TRUE);
        let other = value::function_new(0, 1, "g".to_string());
        assert_eq!(
            binop(OP_EQ, value::partial_new(other, vec![class]), function),
            FALSE
        );
    }

    /// Cells compare by contents; an empty cell orders below every non-empty
    /// one (test_funcattrs `CellTest.test_comparison`).
    #[test]
    fn cells_compare_by_contents_with_empty_first() {
        exc::init();
        // An empty cell is distinct from a cell whose contents happen to be
        // `None`; `cell_clear` marks it empty (`del cell.cell_contents`).
        let empty = value::cell_new(NONE);
        value::cell_clear(empty);
        let another_empty = value::cell_new(NONE);
        value::cell_clear(another_empty);
        let two = value::cell_new(int(2));
        let three = value::cell_new(int(3));
        let text = value::cell_new(value::str_from_bytes(b"saturday"));
        let negative = value::cell_new(int(-36));
        let negative_float = value::cell_new(value::float_new(-36.0));
        let truth = value::cell_new(TRUE);

        assert_eq!(binop(OP_LT, two, three), TRUE);
        assert_eq!(binop(OP_GT, three, two), TRUE);
        assert_eq!(binop(OP_LT, empty, text), TRUE);
        assert_eq!(binop(OP_GT, truth, empty), TRUE);
        assert_eq!(binop(OP_EQ, empty, another_empty), TRUE);
        assert_eq!(binop(OP_EQ, negative, negative_float), TRUE);
        assert_eq!(binop(OP_NE, two, three), TRUE);
        assert_eq!(binop(OP_GE, two, two), TRUE);
        assert!(!exc::pending());
    }

    #[test]
    fn float_pow_zero_to_negative_finite_is_zero_division() {
        exc::init();
        for (base, exp) in [(0.0, -1.0), (-0.0, -0.5), (0.0, -0.5)] {
            let v = binop(OP_POW, value::float_new(base), value::float_new(exp));
            assert_eq!(v, NONE);
            assert_eq!(exc::pending_tag(), ZERO_DIVISION_ERROR as i64);
            assert_eq!(pending_message(), "zero to a negative power");
        }
        // Infinite negative exponents yield inf, not ZeroDivisionError.
        let v = binop(
            OP_POW,
            value::float_new(0.0),
            value::float_new(f64::NEG_INFINITY),
        );
        assert_eq!(as_float(v), f64::INFINITY);
    }

    #[test]
    fn float_pow_finite_overflow_raises() {
        exc::init();
        for (base, exp) in [
            (1e308, 2.0),
            (-1e308, 2.0),
            (2.0, 1e308),
            (1e-308, -(2.0f64.powf(60.0))),
        ] {
            let v = binop(OP_POW, value::float_new(base), value::float_new(exp));
            assert_eq!(v, NONE);
            assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
            assert_eq!(pending_message(), "(34, 'Numerical result out of range')");
        }
        // Infinite operands and underflow stay non-raising.
        assert_eq!(
            as_float(binop(
                OP_POW,
                value::float_new(f64::INFINITY),
                value::float_new(2.0)
            )),
            f64::INFINITY
        );
        assert_eq!(
            as_float(binop(
                OP_POW,
                value::float_new(1e308),
                value::float_new(f64::NEG_INFINITY)
            )),
            0.0
        );
        assert_eq!(
            as_float(binop(
                OP_POW,
                value::float_new(1e-308),
                value::float_new(2.0)
            )),
            0.0
        );
    }

    #[test]
    fn float_pow_negative_fractional_returns_complex() {
        exc::init();
        let v = binop(OP_POW, value::float_new(-1.0), value::float_new(0.5));
        let data = value::as_complex(v).expect("complex result");
        assert_eq!(data.real, 6.123233995736766e-17);
        assert_eq!(data.imag, 1.0);
        let v = binop(OP_POW, value::float_new(-2.0), value::float_new(1.5));
        let data = value::as_complex(v).expect("complex result");
        assert_eq!(data.real, -5.19573633741296e-16);
        assert_eq!(data.imag, -2.8284271247461903);
        // Overflow in the modulus raises like CPython's complex power.
        exc::clear();
        let v = binop(OP_POW, value::float_new(-1e308), value::float_new(1.5));
        assert_eq!(v, NONE);
        assert_eq!(exc::pending_tag(), OVERFLOW_ERROR as i64);
        assert_eq!(pending_message(), "complex exponentiation");
        exc::clear();
        // Infinite negative bases do not route through the complex branch:
        // CPython returns a plain float inf for (-inf) ** 0.5 and ** 1.5.
        for exp in [0.5, 1.5] {
            let v = binop(
                OP_POW,
                value::float_new(f64::NEG_INFINITY),
                value::float_new(exp),
            );
            assert!(!exc::pending());
            assert_eq!(as_float(v), f64::INFINITY);
        }
    }
}
