#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn int(n: i64) -> i64 {
    // Tagged immediates are 61-bit; larger values (e.g. `i64::MAX`) become
    // heap BigInts, exactly like integer results elsewhere in the runtime.
    ops::int_result(n)
}

fn text(s: &str) -> i64 {
    value::str_alloc(s.to_string())
}

fn new_array(code: &str, initial: Option<i64>) -> i64 {
    let mut args = vec![text(code)];
    if let Some(initial) = initial {
        args.push(initial);
    }
    call("array", &args)
}

fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(obj);
    argv.extend_from_slice(args);
    call(&format!("array.{name}"), &argv)
}

fn list_of(v: i64) -> Vec<i64> {
    value::as_list(v).expect("list").to_vec()
}

fn ints(v: i64) -> Vec<i64> {
    list_of(v)
        .into_iter()
        .map(|item| value::as_integer(item).expect("int"))
        .collect()
}

fn text_of(v: i64) -> String {
    value::as_str(v).expect("str").to_string()
}

fn failed(tag: u32) -> bool {
    let pending = exc::pending_tag();
    exc::clear();
    pending == i64::from(tag)
}

/// Asserts the pending exception tag and returns its message, clearing it.
fn take_error(tag: u32) -> String {
    assert_eq!(
        exc::pending_tag(),
        i64::from(tag),
        "unexpected pending exception"
    );
    let message = value::to_string(exc::pending_value());
    exc::clear();
    message
}

#[test]
fn construct_and_read_items() {
    exc::init();
    let a = new_array("i", Some(value::list_new(vec![int(1), int(2), int(3)])));
    assert!(!exc::pending());
    assert_eq!(text_of(value::instance_attr(a, "typecode").unwrap()), "i");
    assert_eq!(
        value::as_integer(value::instance_attr(a, "itemsize").unwrap()),
        Some(4)
    );
    assert_eq!(value::as_integer(method(a, "__len__", &[])), Some(3));
    assert_eq!(
        value::as_integer(method(a, "__getitem__", &[int(0)])),
        Some(1)
    );
    assert_eq!(
        value::as_integer(method(a, "__getitem__", &[int(-1)])),
        Some(3)
    );
    assert_eq!(ints(method(a, "tolist", &[])), vec![1, 2, 3]);
    assert_eq!(text_of(method(a, "__repr__", &[])), "array('i', [1, 2, 3])");
    assert_eq!(
        text_of(method(new_array("d", None), "__repr__", &[])),
        "array('d')"
    );
}

#[test]
fn initializer_forms_match_cpython() {
    exc::init();
    // bytes / bytearray use the packed representation.
    let from_bytes = new_array("i", Some(value::bytes_new(vec![1, 0, 0, 0, 2, 0, 0, 0])));
    assert_eq!(ints(method(from_bytes, "tolist", &[])), vec![1, 2]);
    // A mapping initializer iterates its keys.
    let mapping = value::dict_new(vec![(int(1), int(2)), (int(3), int(4))]);
    let from_map = new_array("i", Some(mapping));
    assert_eq!(ints(method(from_map, "tolist", &[])), vec![1, 3]);
    // A same-code array is copied; another code iterates (and rejects
    // floats for an integer code).
    let source = new_array("i", Some(value::list_new(vec![int(4), int(5)])));
    let copy = new_array("i", Some(source));
    assert_eq!(ints(method(copy, "tolist", &[])), vec![4, 5]);
    let floats = new_array("f", Some(value::list_new(vec![value::float_new(1.5)])));
    new_array("i", Some(floats));
    assert!(failed(TYPE_ERROR));
    // A `str` initializer is only valid for the unicode code.
    new_array("i", Some(text("ab")));
    assert!(failed(TYPE_ERROR));
    // Bad type code and non-iterable initializer.
    new_array("z", None);
    assert!(failed(VALUE_ERROR));
    new_array("i", Some(int(5)));
    assert!(failed(TYPE_ERROR));
}

#[test]
fn integer_ranges_report_cpython_messages() {
    exc::init();
    let b = new_array("b", None);
    method(b, "append", &[int(300)]);
    assert_eq!(
        take_error(OVERFLOW_ERROR),
        "signed char is greater than maximum"
    );
    let byte = new_array("B", None);
    method(byte, "append", &[int(-1)]);
    assert_eq!(
        take_error(OVERFLOW_ERROR),
        "unsigned byte integer is less than minimum"
    );
    let wide = new_array("H", None);
    method(wide, "append", &[int(70_000)]);
    assert_eq!(
        take_error(OVERFLOW_ERROR),
        "unsigned short is greater than maximum"
    );
    method(wide, "append", &[value::float_new(1.5)]);
    assert_eq!(
        take_error(TYPE_ERROR),
        "'float' object cannot be interpreted as an integer"
    );
    let unsigned = new_array("I", None);
    method(unsigned, "append", &[int(-1)]);
    assert_eq!(
        take_error(OVERFLOW_ERROR),
        "can't convert negative value to unsigned int"
    );
    let long = new_array("l", None);
    // `i64::MAX` exceeds the tagged-integer range; pass an exact BigInt.
    let huge = value::bigint_new(BigInt::from(i64::MAX));
    method(long, "append", &[huge]);
    assert!(!exc::pending());
    assert_eq!(ints(method(long, "tolist", &[])), vec![i64::MAX]);
    let float = new_array("f", None);
    method(float, "append", &[text("x")]);
    assert_eq!(take_error(TYPE_ERROR), "must be real number, not str");
}

#[test]
fn mutation_methods() {
    exc::init();
    let a = new_array("i", Some(value::list_new(vec![int(1), int(2)])));
    method(a, "append", &[int(3)]);
    method(a, "insert", &[int(0), int(0)]);
    method(a, "insert", &[int(100), int(9)]);
    method(a, "insert", &[int(-100), int(-1)]);
    assert_eq!(ints(method(a, "tolist", &[])), vec![-1, 0, 1, 2, 3, 9]);
    assert_eq!(value::as_integer(method(a, "pop", &[])), Some(9));
    assert_eq!(value::as_integer(method(a, "pop", &[int(0)])), Some(-1));
    method(a, "remove", &[int(1)]);
    assert_eq!(ints(method(a, "tolist", &[])), vec![0, 2, 3]);
    assert_eq!(value::as_integer(method(a, "count", &[int(3)])), Some(1));
    assert_eq!(value::as_integer(method(a, "index", &[int(2)])), Some(1));
    method(a, "index", &[int(99)]);
    assert!(failed(VALUE_ERROR));
    method(a, "reverse", &[]);
    assert_eq!(ints(method(a, "tolist", &[])), vec![3, 2, 0]);
    assert_eq!(method(a, "__contains__", &[int(2)]), value::TRUE);
    assert_eq!(method(a, "__contains__", &[int(7)]), value::FALSE);
    let empty = new_array("i", None);
    method(empty, "pop", &[]);
    assert!(failed(INDEX_ERROR));
}

#[test]
fn bytes_round_trip_and_byteswap() {
    exc::init();
    let a = new_array("i", Some(value::list_new(vec![int(1), int(2)])));
    let packed = method(a, "tobytes", &[]);
    assert_eq!(
        value::as_bytes(packed).expect("bytes").to_vec(),
        vec![1, 0, 0, 0, 2, 0, 0, 0]
    );
    let restored = new_array("i", None);
    method(restored, "frombytes", &[packed]);
    assert_eq!(ints(method(restored, "tolist", &[])), vec![1, 2]);
    method(restored, "frombytes", &[value::bytes_new(vec![0])]);
    assert_eq!(
        take_error(VALUE_ERROR),
        "bytes length not a multiple of item size"
    );
    method(restored, "frombytes", &[text("x")]);
    assert!(failed(TYPE_ERROR));

    method(a, "byteswap", &[]);
    assert_eq!(
        value::as_bytes(method(a, "tobytes", &[]))
            .expect("bytes")
            .to_vec(),
        vec![0, 0, 0, 1, 0, 0, 0, 2]
    );
    let one = new_array("b", Some(value::list_new(vec![int(1)])));
    method(one, "byteswap", &[]);
    assert_eq!(ints(method(one, "tolist", &[])), vec![1]);
}

#[test]
fn slices_read_write_and_delete() {
    exc::init();
    let a = new_array(
        "i",
        Some(value::list_new(vec![
            int(1),
            int(2),
            int(3),
            int(4),
            int(5),
        ])),
    );
    let forward = method(
        a,
        "__getitem__",
        &[crate::builtins::slice_new(&[int(1), int(3)])],
    );
    assert_eq!(ints(method(forward, "tolist", &[])), vec![2, 3]);
    let backward = method(
        a,
        "__getitem__",
        &[crate::builtins::slice_new(&[NONE, NONE, int(-1)])],
    );
    assert_eq!(ints(method(backward, "tolist", &[])), vec![5, 4, 3, 2, 1]);

    let replacement = new_array("i", Some(value::list_new(vec![int(9), int(9)])));
    method(
        a,
        "__setitem__",
        &[crate::builtins::slice_new(&[int(0), int(1)]), replacement],
    );
    assert_eq!(ints(method(a, "tolist", &[])), vec![9, 9, 2, 3, 4, 5]);
    // Extended slice assignment requires an exact size match.
    method(
        a,
        "__setitem__",
        &[
            crate::builtins::slice_new(&[NONE, NONE, int(2)]),
            new_array("i", Some(value::list_new(vec![int(7)]))),
        ],
    );
    assert!(failed(VALUE_ERROR));
    // Deleting an extended slice with an empty array.
    method(
        a,
        "__setitem__",
        &[
            crate::builtins::slice_new(&[NONE, NONE, int(2)]),
            new_array("i", None),
        ],
    );
    assert_eq!(ints(method(a, "tolist", &[])), vec![9, 3, 5]);
    // A non-array right-hand side is rejected.
    method(
        a,
        "__setitem__",
        &[
            crate::builtins::slice_new(&[int(0), int(1)]),
            value::list_new(vec![int(1)]),
        ],
    );
    assert!(failed(TYPE_ERROR));
}

#[test]
fn unicode_code_uses_characters() {
    exc::init();
    let a = new_array("u", Some(text("abc")));
    assert_eq!(text_of(method(a, "__getitem__", &[int(1)])), "b");
    assert_eq!(text_of(method(a, "__repr__", &[])), "array('u', 'abc')");
    method(a, "append", &[text("d")]);
    let items = list_of(method(a, "tolist", &[]));
    let chars: Vec<String> = items.iter().map(|item| text_of(*item)).collect();
    assert_eq!(chars, vec!["a", "b", "c", "d"]);
    method(a, "append", &[text("de")]);
    assert!(failed(TYPE_ERROR));
    method(a, "append", &[int(1)]);
    assert!(failed(TYPE_ERROR));
}

#[test]
fn extend_and_equality() {
    exc::init();
    let a = new_array("i", Some(value::list_new(vec![int(1)])));
    method(
        a,
        "extend",
        &[new_array("i", Some(value::list_new(vec![int(2), int(3)])))],
    );
    method(a, "extend", &[value::list_new(vec![int(4)])]);
    assert_eq!(ints(method(a, "tolist", &[])), vec![1, 2, 3, 4]);
    method(
        a,
        "extend",
        &[new_array(
            "f",
            Some(value::list_new(vec![value::float_new(1.0)])),
        )],
    );
    assert_eq!(
        take_error(TYPE_ERROR),
        "can only extend with array of same kind"
    );
    let same = new_array(
        "i",
        Some(value::list_new(vec![int(1), int(2), int(3), int(4)])),
    );
    assert_eq!(method(a, "__eq__", &[same]), value::TRUE);
    let floats = new_array(
        "f",
        Some(value::list_new(vec![
            value::float_new(1.0),
            value::float_new(2.0),
            value::float_new(3.0),
            value::float_new(4.0),
        ])),
    );
    assert_eq!(method(a, "__eq__", &[floats]), value::TRUE);
    assert_eq!(
        method(a, "__eq__", &[value::list_new(vec![])]),
        value::NOT_IMPLEMENTED
    );
    let iterator = method(a, "__iter__", &[]);
    let mut seen = Vec::new();
    loop {
        let mut item = NONE;
        if iter::iter_next(iterator, &mut item) == 0 {
            break;
        }
        seen.push(value::as_integer(item).expect("int"));
    }
    assert_eq!(seen, vec![1, 2, 3, 4]);
}

#[test]
fn module_constants() {
    exc::init();
    assert_eq!(
        text_of(constant("typecodes").expect("typecodes")),
        TYPECODES
    );
    let class = constant("array").expect("class");
    assert_eq!(value::class_display_name(class), Some("array"));
    assert_eq!(constant("nope"), None);
}

#[test]
fn class_method_native_names_resolve_to_their_specs() {
    exc::init();
    let class = array_class();
    // (qualified native name, min args, max args), all including `self`.
    let expected: &[(&str, usize, usize)] = &[
        ("array.__init__", 1, 3),
        ("array.clear", 1, 1),
        ("array.append", 2, 2),
        ("array.extend", 2, 2),
        ("array.insert", 3, 3),
        ("array.pop", 1, 2),
        ("array.remove", 2, 2),
        ("array.count", 2, 2),
        ("array.index", 2, 4),
        ("array.reverse", 1, 1),
        ("array.tobytes", 1, 1),
        ("array.frombytes", 2, 2),
        ("array.tolist", 1, 1),
        ("array.fromlist", 2, 2),
        ("array.tounicode", 1, 1),
        ("array.fromunicode", 2, 2),
        ("array.buffer_info", 1, 1),
        ("array.tofile", 2, 2),
        ("array.fromfile", 3, 3),
        ("array.byteswap", 1, 1),
        ("array.__getitem__", 2, 2),
        ("array.__setitem__", 3, 3),
        ("array.__len__", 1, 1),
        ("array.__iter__", 1, 1),
        ("array.__contains__", 2, 2),
        ("array.__repr__", 1, 1),
        ("array.__eq__", 2, 2),
        ("array.__ne__", 2, 2),
        ("array.__lt__", 2, 2),
        ("array.__le__", 2, 2),
        ("array.__gt__", 2, 2),
        ("array.__ge__", 2, 2),
        ("array.__add__", 2, 2),
        ("array.__mul__", 2, 2),
        ("array.__rmul__", 2, 2),
        ("array.__iadd__", 2, 2),
        ("array.__imul__", 2, 2),
        ("array.__copy__", 1, 1),
        ("array.__deepcopy__", 2, 2),
        ("array.__reduce_ex__", 2, 2),
        ("array.__sizeof__", 1, 1),
    ];
    let mut seen = vec![false; expected.len()];
    for (member, function) in value::class_namespace(class) {
        let Some(function) = value::as_function(function) else {
            continue;
        };
        let (module, native) = match &function.body {
            value::FunctionBody::Native { module, name } => (*module, *name),
            _ => continue,
        };
        assert_eq!(module, "array", "unexpected module for {member}");
        let spec = super::specs::function_spec(native)
            .unwrap_or_else(|| panic!("no supplemental spec for {native}"));
        let index = expected
            .iter()
            .position(|(name, _, _)| *name == native)
            .unwrap_or_else(|| panic!("{native} is missing from the expected table"));
        let (_, min, max) = expected[index];
        assert_eq!(
            (spec.min_args, spec.max_args),
            (min, max),
            "arity mismatch for {native}"
        );
        seen[index] = true;
    }
    assert!(
        seen.iter().all(|found| *found),
        "class method without a native function value: {:?}",
        expected
            .iter()
            .zip(&seen)
            .filter(|(_, found)| !**found)
            .map(|((name, _, _), _)| *name)
            .collect::<Vec<_>>()
    );
}

#[test]
fn class_method_values_call_through_the_native_dispatcher() {
    exc::init();
    let class = array_class();
    let a = new_array("i", Some(value::list_new(vec![int(1)])));

    // `a.append(2)`: the method value carries `array.append`, which the
    // central resolver must find in the supplemental spec table.
    let append = value::class_method(class, "append").expect("append method");
    assert_eq!(crate::builtins::call(append, 2, [a, int(2)].as_ptr()), NONE);
    assert!(!exc::pending());

    let len = value::class_method(class, "__len__").expect("__len__ method");
    assert_eq!(
        value::as_integer(crate::builtins::call(len, 1, [a].as_ptr())),
        Some(2)
    );
    let repr = value::class_method(class, "__repr__").expect("__repr__ method");
    assert_eq!(
        text_of(crate::builtins::call(repr, 1, [a].as_ptr())),
        "array('i', [1, 2])"
    );
    let getitem = value::class_method(class, "__getitem__").expect("__getitem__ method");
    assert_eq!(
        value::as_integer(crate::builtins::call(getitem, 2, [a, int(0)].as_ptr())),
        Some(1)
    );
    let tobytes = value::class_method(class, "tobytes").expect("tobytes method");
    assert_eq!(
        value::as_bytes(crate::builtins::call(tobytes, 1, [a].as_ptr()))
            .expect("bytes")
            .to_vec(),
        vec![1, 0, 0, 0, 2, 0, 0, 0]
    );
    assert!(!exc::pending());
}
