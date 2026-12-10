//! `_opcode` / `_opcode_metadata`: the CPython 3.14 instruction tables.
//!
//! Hydro does not execute CPython bytecode, but CPython's pure-Python
//! `opcode.py` and `dis.py` build their public tables from these two modules,
//! and the CPython 3.14 test suites (`test__opcode`, `test_dis`,
//! `test_peepholer`) assert against them. The tables below are the exact
//! 3.14.9 reference-interpreter data: opcode names/numbers (including the
//! specialized and instrumented ranges), the argument/constant/name/jump/
//! free/local/exception classification, opcode validity, and the stack effect
//! of every instruction. `stack_effect` therefore answers with the same values
//! the reference compiler reports, including the oparg-dependent families
//! (`BUILD_*`, `CALL*`, `UNPACK_*`, `RAISE_VARARGS`, `LOAD_GLOBAL`, ...).
//!
//! Truthful limits of this runtime remain explicit:
//!
//! * `get_executor()` raises `NotImplementedError`: Hydro executes its own
//!   HIR, not CPython bytecode, so no executor object exists;
//! * `get_specialization_stats()` returns `None`, the documented answer when
//!   the interpreter exposes no specialization statistics;
//! * the intrinsic/special-method/number-operation tables are the reference
//!   tables, so `opcode.py` builds `dis`'s metadata exactly.

use super::ModuleDef;

use crate::container;
use crate::exc::{self, ATTRIBUTE_ERROR, NOT_IMPLEMENTED_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::heap;
use crate::ops;
use crate::value::{self, NONE};

pub(crate) const ENABLE_SPECIALIZATION: i64 = 1;
pub(crate) const ENABLE_SPECIALIZATION_FT: i64 = 1;

/// `opcode.HAVE_ARGUMENT`.
pub(crate) const HAVE_ARGUMENT: i64 = 43;
/// `opcode.MIN_INSTRUMENTED_OPCODE`.
pub(crate) const MIN_INSTRUMENTED_OPCODE: i64 = 234;

/// Predicate bit assignments of [`PREDICATES`].
const HAS_ARG: u8 = 1 << 0;
const HAS_CONST: u8 = 1 << 1;
const HAS_NAME: u8 = 1 << 2;
const HAS_JUMP: u8 = 1 << 3;
const HAS_FREE: u8 = 1 << 4;
const HAS_LOCAL: u8 = 1 << 5;
const HAS_EXC: u8 = 1 << 6;
const IS_VALID: u8 = 1 << 7;

/// `None`-equivalent entry of [`STACK_EFFECTS`].
const INVALID_EFFECT: i8 = i8::MIN;

///
/// Bit layout: `has_arg`, `has_const`, `has_name`, `has_jump`, `has_free`,
/// `has_local`, `has_exc`, `is_valid` (low to high).
const PREDICATES: [u8; 267] = [
    128, 128, 128, 160, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128,
    128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128,
    128, 128, 128, 128, 128, 128, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129,
    129, 129, 129, 129, 133, 145, 161, 133, 133, 129, 129, 137, 129, 137, 129, 133, 133, 129, 137,
    137, 137, 129, 129, 133, 129, 131, 161, 161, 161, 161, 161, 161, 161, 145, 133, 133, 133, 129,
    129, 133, 145, 129, 129, 137, 137, 137, 137, 129, 129, 137, 129, 129, 129, 133, 145, 161, 161,
    161, 133, 133, 129, 129, 129, 129, 0, 0, 0, 0, 0, 0, 0, 129, 128, 128, 128, 128, 128, 128, 128,
    128, 128, 128, 128, 128, 128, 128, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 128,
    129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 129, 137, 137,
    137, 137, 137, 129, 129, 133, 129, 129, 129, 129, 129, 129, 129, 129, 129, 133, 131, 131, 129,
    129, 133, 133, 128, 129, 128, 128, 133, 128, 128, 128, 128, 128, 128, 128, 128, 129, 129, 129,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 128, 128, 137, 128, 129,
    128, 129, 129, 129, 129, 129, 128, 129, 137, 133, 129, 129, 128, 129, 128, 129, 128, 137, 137,
    137, 137, 161, 128, 193, 193, 193, 161,
];

/// Net stack effect of every opcode at `oparg=0` (and at every oparg for the
/// opcodes whose effect does not depend on it). `INVALID_EFFECT` marks
/// opcodes `stack_effect` rejects (specialized and undefined instructions).
const STACK_EFFECTS: [i8; 267] = [
    0, -2, -1, -128, -3, 0, 0, -1, -2, -1, -1, -1, 0, -1, 0, 1, 0, 0, 1, 0, -1, 1, 1, 0, 1, 1, 1,
    0, 0, -1, -1, -1, 1, 1, 1, 0, 0, -4, -3, 0, 0, 0, 0, 1, -1, -1, 1, 1, 1, 1, 1, 1, -1, 0, -1,
    -2, -1, -1, 0, 1, 0, -1, 0, 0, 0, 0, -1, -1, -2, 0, 1, 0, 1, -1, -1, 0, 0, 0, -1, -1, 0, 1, 1,
    1, 1, 1, 1, 2, 1, 2, 0, 0, 1, 1, 1, 1, -2, 0, -2, -2, -1, -1, -1, -1, 0, -1, 0, -1, -1, -1, -2,
    -1, -1, 0, -2, -1, -1, 0, 0, -1, 0, -128, -128, -128, -128, -128, -128, -128, 0, -128, -128,
    -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128,
    -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128,
    -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128,
    -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128,
    -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128,
    -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128,
    -128, -128, -128, -128, -128, -128, -128, -1, -1, -1, 1, 0, 0, 0, -1, -1, -1, -1, 0, 0, 0, -2,
    -2, -1, -2, -3, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 2, 1, 1, -1,
];

/// Bits set for opcodes that are specialized (or deoptimized) forms.
const SPECIALIZED_MASK: [u8; 267] = [
    0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

const INTRINSIC_1_DESCS: &[&str] = &[
    "INTRINSIC_1_INVALID",
    "INTRINSIC_PRINT",
    "INTRINSIC_IMPORT_STAR",
    "INTRINSIC_STOPITERATION_ERROR",
    "INTRINSIC_ASYNC_GEN_WRAP",
    "INTRINSIC_UNARY_POSITIVE",
    "INTRINSIC_LIST_TO_TUPLE",
    "INTRINSIC_TYPEVAR",
    "INTRINSIC_PARAMSPEC",
    "INTRINSIC_TYPEVARTUPLE",
    "INTRINSIC_SUBSCRIPT_GENERIC",
    "INTRINSIC_TYPEALIAS",
];

const INTRINSIC_2_DESCS: &[&str] = &[
    "INTRINSIC_2_INVALID",
    "INTRINSIC_PREP_RERAISE_STAR",
    "INTRINSIC_TYPEVAR_WITH_BOUND",
    "INTRINSIC_TYPEVAR_WITH_CONSTRAINTS",
    "INTRINSIC_SET_FUNCTION_TYPE_PARAMS",
    "INTRINSIC_SET_TYPEPARAM_DEFAULT",
];

const SPECIAL_METHOD_NAMES: &[&str] = &["__enter__", "__exit__", "__aenter__", "__aexit__"];

const NB_OPS: &[(&str, &str)] = &[
    ("NB_ADD", "+"),
    ("NB_AND", "&"),
    ("NB_FLOOR_DIVIDE", "//"),
    ("NB_LSHIFT", "<<"),
    ("NB_MATRIX_MULTIPLY", "@"),
    ("NB_MULTIPLY", "*"),
    ("NB_REMAINDER", "%"),
    ("NB_OR", "|"),
    ("NB_POWER", "**"),
    ("NB_RSHIFT", ">>"),
    ("NB_SUBTRACT", "-"),
    ("NB_TRUE_DIVIDE", "/"),
    ("NB_XOR", "^"),
    ("NB_INPLACE_ADD", "+="),
    ("NB_INPLACE_AND", "&="),
    ("NB_INPLACE_FLOOR_DIVIDE", "//="),
    ("NB_INPLACE_LSHIFT", "<<="),
    ("NB_INPLACE_MATRIX_MULTIPLY", "@="),
    ("NB_INPLACE_MULTIPLY", "*="),
    ("NB_INPLACE_REMAINDER", "%="),
    ("NB_INPLACE_OR", "|="),
    ("NB_INPLACE_POWER", "**="),
    ("NB_INPLACE_RSHIFT", ">>="),
    ("NB_INPLACE_SUBTRACT", "-="),
    ("NB_INPLACE_TRUE_DIVIDE", "/="),
    ("NB_INPLACE_XOR", "^="),
    ("NB_SUBSCR", "[]"),
];

pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "ENABLE_SPECIALIZATION" => ops::int_result(ENABLE_SPECIALIZATION),
        "ENABLE_SPECIALIZATION_FT" => ops::int_result(ENABLE_SPECIALIZATION_FT),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '_opcode' has no attribute '{name}'"),
        ),
    }
}

fn list_of_strings(items: &[&str]) -> i64 {
    let list = value::list_new(Vec::with_capacity(items.len()));
    let roots = heap::root_values(&[list]);
    for &item in items {
        let text = value::str_alloc(item.to_string());
        container::list_append(list, text);
    }
    heap::release_roots(roots);
    list
}

fn nb_ops_list() -> i64 {
    let mut values = Vec::with_capacity(NB_OPS.len());
    for &(name, symbol) in NB_OPS {
        let first = value::str_alloc(name.to_string());
        let second = value::str_alloc(symbol.to_string());
        values.push((first, second));
    }
    let roots: Vec<i64> = values.iter().flat_map(|&(a, b)| [a, b]).collect();
    let root_start = heap::root_values(&roots);
    let tuples: Vec<i64> = values
        .iter()
        .map(|&(first, second)| value::tuple_new(vec![first, second]))
        .collect();
    let root_start2 = heap::root_values(&tuples);
    let list = value::list_new(tuples);
    heap::release_roots(root_start2);
    heap::release_roots(root_start);
    list
}

/// Integer argument of a predicate/`is_valid` call.
fn opcode_argument(function: &str, argument: i64) -> Result<i64, i64> {
    match value::as_integer(argument) {
        Some(number) => Ok(number),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{function}() argument must be int, not {}",
                value::type_name(argument)
            ),
        )),
    }
}

/// `_opcode.<predicate>(opcode)`: the documented classification.
fn predicate(function: &str, argument: i64) -> i64 {
    let code = match opcode_argument(function, argument) {
        Ok(code) => code,
        Err(error) => return error,
    };
    let bit = match function {
        "has_arg" => HAS_ARG,
        "has_const" => HAS_CONST,
        "has_name" => HAS_NAME,
        "has_jump" => HAS_JUMP,
        "has_free" => HAS_FREE,
        "has_local" => HAS_LOCAL,
        "has_exc" => HAS_EXC,
        "is_valid" => IS_VALID,
        _ => IS_VALID,
    };
    let valid = usize::try_from(code)
        .ok()
        .and_then(|index| PREDICATES.get(index).copied())
        .is_some_and(|flags| flags & bit != 0);
    value::bool_value(valid)
}

/// `_opcode.stack_effect(opcode, oparg=None, *, jump=None)`.
///
/// The oparg-dependent instruction families are evaluated with CPython's own
/// formulas; every other instruction uses the reference table, which was
/// captured at `oparg=0` (their effect does not depend on the argument).
fn stack_effect(args: &[i64]) -> i64 {
    let Some(&argument) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "stack_effect() needs an opcode");
    };
    let opcode = match opcode_argument("stack_effect", argument) {
        Ok(code) => code,
        Err(error) => return error,
    };
    let oparg = match args.get(1).copied() {
        None | Some(NONE) => 0,
        Some(argument) => match value::as_integer(argument) {
            Some(number) => number,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "stack_effect() argument 2 must be int, not {}",
                        value::type_name(argument)
                    ),
                )
            }
        },
    };
    match args.get(2).copied() {
        None | Some(NONE) => {}
        Some(argument) if argument == value::TRUE || argument == value::FALSE => {}
        Some(_) => {
            return exc::raise_with_message(
                VALUE_ERROR,
                "stack_effect: jump must be False, True or None",
            )
        }
    }
    let Ok(index) = usize::try_from(opcode) else {
        return invalid_effect();
    };
    let Some(&effect) = STACK_EFFECTS.get(index) else {
        return invalid_effect();
    };
    if effect == INVALID_EFFECT || SPECIALIZED_MASK.get(index).copied().unwrap_or(0) != 0 {
        return invalid_effect();
    }
    // Argument-dependent families. `oparg` is bounded to a signed 32-bit value
    // exactly like CPython's `(int)PyLong_AsLong` conversion.
    let Ok(oparg) = i32::try_from(oparg) else {
        return invalid_effect();
    };
    let effect = match index as u32 {
        // BUILD_INTERPOLATION: -1 - (oparg & 1)
        45 => -1 - (oparg & 1) as i64,
        // BUILD_LIST / BUILD_SET / BUILD_SLICE / BUILD_STRING / BUILD_TUPLE
        46 | 48 | 49 | 50 | 51 => 1 - oparg as i64,
        // BUILD_MAP
        47 => 1 - 2 * oparg as i64,
        // CALL / INSTRUMENTED_CALL
        52 | 250 => -1 - oparg as i64,
        // CALL_KW / INSTRUMENTED_CALL_KW
        55 | 251 => -2 - oparg as i64,
        // LOAD_ATTR
        80 => (oparg & 1) as i64,
        // LOAD_GLOBAL
        92 => 1 + (oparg & 1) as i64,
        // LOAD_SUPER_ATTR / INSTRUMENTED_LOAD_SUPER_ATTR
        96 | 249 => -2 + (oparg & 1) as i64,
        // RAISE_VARARGS
        104 => -(oparg as i64),
        // UNPACK_EX
        118 => oparg as i64,
        // UNPACK_SEQUENCE
        119 => oparg as i64 - 1,
        _ => effect as i64,
    };
    ops::int_result(effect)
}

fn invalid_effect() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "invalid opcode or oparg")
}

/// Dispatches a native `_opcode` function.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "has_arg" | "has_const" | "has_name" | "has_jump" | "has_free" | "has_local"
        | "has_exc" | "is_valid" => predicate(function, args.first().copied().unwrap_or(NONE)),
        "stack_effect" => stack_effect(args),
        "get_executor" => exc::raise_with_message(
            NOT_IMPLEMENTED_ERROR,
            "get_executor() is not available: Hydro code has no CPython executors",
        ),
        // CPython answers `None` when the interpreter exposes no
        // specialization statistics, which is the documented contract of the
        // 3.14 test.
        "get_specialization_stats" => NONE,
        "get_intrinsic1_descs" => list_of_strings(INTRINSIC_1_DESCS),
        "get_intrinsic2_descs" => list_of_strings(INTRINSIC_2_DESCS),
        "get_special_method_names" => list_of_strings(SPECIAL_METHOD_NAMES),
        "get_nb_ops" => nb_ops_list(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module '_opcode' has no attribute '{function}'"),
        ),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    constant: Some(|name| Some(constant(name))),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;

