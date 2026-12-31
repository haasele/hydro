#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

#[test]
fn normpath_matches_posix_cases() {
    for (input, expected) in [
        ("/", "/"),
        ("/.", "/"),
        ("/./", "/"),
        ("/.//.", "/"),
        ("/./foo/bar", "/foo/bar"),
        ("/foo/bar", "/foo/bar"),
        ("//", "//"),
        ("///", "/"),
        ("///foo/.//bar//", "/foo/bar"),
        ("///foo/.//bar//.//..//.//baz///", "/foo/baz"),
        ("///..//./foo/.//bar", "/foo/bar"),
        ("/..", "/"),
        ("/../foo", "/foo"),
        ("/../foo/../bar", "/bar"),
        ("//../foo", "//foo"),
        ("/foo/../..", "/"),
        ("//foo/..", "//"),
    ] {
        assert_eq!(normpath(input), expected, "input {input:?}");
    }
}

#[test]
fn sparse_constants_are_truthful() {
    exc::init();
    assert_eq!(SIZEOF_PYGC_HEAD, 0);
    assert_eq!(SIZEOF_MANAGED_PRE_HEADER, 0);
    assert_eq!(SIZEOF_PYTHON_RECORD, 0);
}

#[test]
fn pytime_division_matches_the_c_rounding_modes() {
    // pytime_divide's four modes, checked on the half-way cases CPython's
    // own rounding tests use.
    assert_eq!(time_divide(1500, 1000, ROUND_HALF_EVEN), 2);
    assert_eq!(time_divide(2500, 1000, ROUND_HALF_EVEN), 2);
    assert_eq!(time_divide(3500, 1000, ROUND_HALF_EVEN), 4);
    assert_eq!(time_divide(-1500, 1000, ROUND_HALF_EVEN), -2);
    assert_eq!(time_divide(1500, 1000, ROUND_CEILING), 2);
    assert_eq!(time_divide(-1500, 1000, ROUND_CEILING), -1);
    assert_eq!(time_divide(1500, 1000, ROUND_FLOOR), 1);
    assert_eq!(time_divide(-1500, 1000, ROUND_FLOOR), -2);
    assert_eq!(time_divide(1500, 1000, ROUND_UP), 2);
    assert_eq!(time_divide(-1500, 1000, ROUND_UP), -2);
    assert_eq!(time_divmod(-1, SEC_TO_NS), Ok((-1, SEC_TO_NS - 1)));
    assert_eq!(time_divmod(0, SEC_TO_NS), Ok((0, 0)));
}

#[test]
fn transform_decimal_stops_at_the_first_other_code_point() {
    exc::init();
    for (input, expected) in [
        ("123", "123"),
        ("\u{0663}.\u{0661}\u{0664}", "3.14"),
        ("\u{2003}3.14\u{2002}", " 3.14 "),
        ("12\u{20ac}3", "12?"),
        ("", ""),
    ] {
        let text = value::str_alloc(input.to_string());
        let result = transform_decimal_and_space(&[text]);
        assert_eq!(value::as_str(result), Some(expected), "input {input:?}");
    }
}

/// CPython 3.14.9 opcode numbers used by `test_compile.TestInstructionSequence`.
const LOAD_CONST: i64 = 82;
const JUMP: i64 = 257;
const RETURN_VALUE: i64 = 35;

fn sequence_test_setup() -> std::sync::MutexGuard<'static, ()> {
    let guard = crate::heap::heap_reset_test_guard();
    crate::core::globals::reset();
    exc::init();
    guard
}

fn int(n: i64) -> i64 {
    ops::int_result(n)
}

fn as_int(v: i64) -> i64 {
    value::as_integer(v).expect("integer")
}

fn add_instruction(sequence: i64, opcode: i64, oparg: i64, lineno: i64) {
    let result = instruction_sequence_addop(&[
        sequence,
        int(opcode),
        int(oparg),
        int(lineno),
        int(0),
        int(0),
        int(0),
    ]);
    assert_eq!(result, NONE, "{}", value::to_string(exc::pending_value()));
    assert!(!exc::pending());
}

fn instruction(row: i64) -> Vec<i64> {
    value::as_tuple(row)
        .expect("instruction tuple")
        .iter()
        .map(|field| value::as_integer(*field).unwrap_or(*field))
        .collect()
}

#[test]
fn instruction_sequence_resolves_labels_like_cpython() {
    let _guard = sequence_test_setup();
    let sequence = new_instruction_sequence();
    let sequence_root = crate::heap::root_values(std::slice::from_ref(&sequence));
    add_instruction(sequence, LOAD_CONST, 1, 1);
    let label1 = as_int(instruction_sequence_new_label(&[sequence]));
    assert_eq!(label1, 1);
    add_instruction(sequence, JUMP, label1, 2);
    add_instruction(sequence, LOAD_CONST, 1, 3);
    let label2 = as_int(instruction_sequence_new_label(&[sequence]));
    assert_eq!(label2, 2);
    add_instruction(sequence, JUMP, label2, 4);
    assert_eq!(instruction_sequence_use_label(&[sequence, int(label1)]), NONE);
    add_instruction(sequence, LOAD_CONST, 2, 4);
    assert_eq!(instruction_sequence_use_label(&[sequence, int(label2)]), NONE);
    add_instruction(sequence, RETURN_VALUE, 0, 3);

    let rows = instruction_sequence_get_instructions(&[sequence]);
    assert!(!exc::pending());
    let rows = value::as_list(rows).expect("list");
    assert_eq!(rows.len(), 6);
    assert_eq!(
        instruction(rows[0]),
        vec![LOAD_CONST, 1, 1, 0, 0, 0],
        "(opcode, arg, lineno, end_lineno, col_offset, end_col_offset)"
    );
    // Label 1 sits before the fifth instruction, label 2 before the sixth.
    assert_eq!(instruction(rows[1]), vec![JUMP, 4, 2, 0, 0, 0]);
    assert_eq!(instruction(rows[2]), vec![LOAD_CONST, 1, 3, 0, 0, 0]);
    assert_eq!(instruction(rows[3]), vec![JUMP, 5, 4, 0, 0, 0]);
    assert_eq!(instruction(rows[4]), vec![LOAD_CONST, 2, 4, 0, 0, 0]);
    // RETURN_VALUE has no oparg: CPython reports `None` there, even for 0.
    assert_eq!(instruction(rows[5]), vec![RETURN_VALUE, NONE, 3, 0, 0, 0]);

    // The label map is one-shot: a second read sees the resolved offsets.
    let again = instruction_sequence_get_instructions(&[sequence]);
    let again = value::as_list(again).expect("list");
    assert_eq!(instruction(again[1]), vec![JUMP, 4, 2, 0, 0, 0]);
    crate::heap::release_roots(sequence_root);
}

#[test]
fn instruction_sequence_keeps_nested_sequences() {
    let _guard = sequence_test_setup();
    let outer = new_instruction_sequence();
    let outer_root = crate::heap::root_values(std::slice::from_ref(&outer));
    add_instruction(outer, LOAD_CONST, 1, 1);
    let inner = new_instruction_sequence();
    let inner_root = crate::heap::root_values(std::slice::from_ref(&inner));
    add_instruction(inner, LOAD_CONST, 2, 2);

    assert_eq!(instruction_sequence_add_nested(&[outer, inner]), NONE);
    assert!(!exc::pending());
    let nested = instruction_sequence_get_nested(&[outer]);
    let nested = value::as_list(nested).expect("list");
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0], inner);

    let rows = instruction_sequence_get_instructions(&[outer]);
    let rows = value::as_list(rows).expect("list");
    assert_eq!(instruction(rows[0]), vec![LOAD_CONST, 1, 1, 0, 0, 0]);
    let inner_rows = instruction_sequence_get_instructions(&[inner]);
    let inner_rows = value::as_list(inner_rows).expect("list");
    assert_eq!(instruction(inner_rows[0]), vec![LOAD_CONST, 2, 2, 0, 0, 0]);
    crate::heap::release_roots(inner_root);
    crate::heap::release_roots(outer_root);
}

#[test]
fn code_var_counts_follow_the_code_object_metadata() {
    let _guard = sequence_test_setup();
    let code = value::code_new(value::CodeState {
        name: "f".to_string(),
        qualname: "f".to_string(),
        filename: "<test>".to_string(),
        first_line: 0,
        argcount: 2,
        posonlyargcount: 1,
        kwonlyargcount: 1,
        flags: (0x0001 | 0x0002 | CO_VARARGS | CO_VARKEYWORDS) as u32,
        nlocals: 5,
        varnames: vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "args".to_string(),
            "kwargs".to_string(),
        ],
        source: None,
        freevars: None,
        body: None,
    });
    let counts_value = get_code_var_counts(&[code]);
    assert!(!exc::pending());
    let counts_root = crate::heap::root_values(std::slice::from_ref(&counts_value));
    let counts = value::as_dict_data(counts_value).expect("dict");
    let entry = |name: &str| {
        let key = value::str_alloc(name.to_string());
        let position = counts.find(key).expect(name);
        counts.entries()[position].1
    };
    let nested = |path: &str, inner: &str| {
        let mut dict = counts;
        for part in path.split('.') {
            let key = value::str_alloc(part.to_string());
            let position = dict.find(key).expect(part);
            dict = value::as_dict_data(dict.entries()[position].1).expect("nested dict");
        }
        let key = value::str_alloc(inner.to_string());
        let position = dict.find(key).expect(inner);
        as_int(dict.entries()[position].1)
    };
    assert_eq!(as_int(entry("total")), 5);
    assert_eq!(nested("locals", "total"), 5);
    assert_eq!(nested("locals", "numpure"), 0);
    assert_eq!(nested("locals.args", "total"), 5);
    assert_eq!(nested("locals.args", "numposonly"), 1);
    assert_eq!(nested("locals.args", "numposorkw"), 1);
    assert_eq!(nested("locals.args", "numkwonly"), 1);
    assert_eq!(nested("locals.args", "varargs"), 1);
    assert_eq!(nested("locals.args", "varkwargs"), 1);
    assert_eq!(as_int(entry("numfree")), 0);
    // No instruction stream means no unbound name can be identified.
    assert_eq!(nested("unbound", "total"), 0);
    crate::heap::release_roots(counts_root);
}

#[test]
fn code_helpers_are_conservative_without_an_instruction_stream() {
    let _guard = sequence_test_setup();
    let code = value::code_new(value::CodeState {
        name: "f".to_string(),
        qualname: "f".to_string(),
        filename: "<test>".to_string(),
        first_line: 0,
        argcount: 0,
        posonlyargcount: 0,
        kwonlyargcount: 0,
        flags: 0x0001 | 0x0002,
        nlocals: 0,
        varnames: Vec::new(),
        source: None,
        freevars: None,
        body: None,
    });
    assert_eq!(code_returns_only_none(&[code]), value::FALSE);
    assert_eq!(verify_stateless_code(&[code]), NONE);
    assert!(!exc::pending());
}

#[test]
fn builtins_namespace_hook_recognises_the_cached_dict() {
    let _guard = sequence_test_setup();
    RARE_BUILTIN_DICT.store(0, Ordering::Relaxed);
    let dict = crate::modules::module_dict("builtins");
    assert!(is_builtins_namespace(dict));
    let other = value::dict_new(Vec::new());
    let other_root = crate::heap::root_values(std::slice::from_ref(&other));
    assert!(!is_builtins_namespace(other));
    crate::container::subscript_set(dict, value::str_alloc("FOO".to_string()), int(42));
    assert!(!exc::pending());
    assert_eq!(
        RARE_BUILTIN_DICT.load(Ordering::Relaxed),
        1,
        "only the builtins namespace dict increments the counter"
    );
    crate::container::subscript_set(other, value::str_alloc("FOO".to_string()), int(42));
    assert_eq!(RARE_BUILTIN_DICT.load(Ordering::Relaxed), 1);
    crate::heap::release_roots(other_root);
}

