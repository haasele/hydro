#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::modules::helpers::test_support::*;

fn big(text: &str) -> i64 {
    value::bigint_new(text.parse::<num_bigint::BigInt>().expect("big literal"))
}

fn assert_no_error() {
    assert!(!exc::pending(), "pending exception: {}", message());
}

fn bytes_from(item: i64) -> Vec<u8> {
    value::as_bytes(item).expect("bytes value").to_vec()
}

#[test]
fn pickle_roundtrips_builtins_at_every_protocol() {
    exc::init();
    let values = vec![
        NONE,
        TRUE,
        FALSE,
        int(0),
        int(1),
        int(255),
        int(256),
        int(65536),
        int(-1),
        int(-2147483648),
        big("9223372036854775808"),
        big("-9223372036854775808"),
        big("1267650600228229401496703205376"),
        value::float_new(1.5),
        value::float_new(-0.0),
        string(""),
        string("hello"),
        string("h\u{e9}llo \u{6f22}\u{5b57}"),
        value::bytes_new(b"".to_vec()),
        value::bytes_new(b"abc".to_vec()),
        value::bytes_new((0u8..=255).collect()),
        value::bytearray_new(b"".to_vec()),
        value::bytearray_new(b"abc".to_vec()),
        value::list_new(Vec::new()),
        value::list_new(vec![int(1), int(2), string("x")]),
        value::tuple_new(Vec::new()),
        value::tuple_new(vec![int(1)]),
        value::tuple_new(vec![int(1), int(2)]),
        value::tuple_new(vec![int(1), int(2), int(3)]),
        value::tuple_new(vec![int(1), int(2), int(3), int(4)]),
        value::dict_new(Vec::new()),
        value::dict_new(vec![(string("k"), value::list_new(vec![int(1), int(2)]))]),
        value::set_new(Vec::new()),
        value::set_new(vec![int(1), int(2), int(3)]),
        value::frozenset_new(Vec::new()),
        value::frozenset_new(vec![int(1), int(2), int(3)]),
    ];
    for protocol in 0..=5 {
        for original in &values {
            exc::init();
            let dumped = call("_pickle", "dumps", &[*original, int(protocol)]);
            assert_no_error();
            let loaded = call("_pickle", "loads", &[dumped]);
            assert_no_error();
            assert_eq!(value::repr(loaded), value::repr(*original));
        }
    }
    let shared = value::list_new(vec![int(7)]);
    let pair = value::tuple_new(vec![shared, shared]);
    let dumped = call("pickle", "dumps", &[pair, int(5)]);
    assert_no_error();
    let loaded = call("pickle", "loads", &[dumped]);
    assert_no_error();
    let items = value::as_tuple(loaded).expect("tuple");
    assert_eq!(items[0], items[1], "memoized identity survives");
}

#[test]
fn pickle_dumps_uses_real_wire_format_and_validates_protocol() {
    exc::init();
    let payload = value::list_new(vec![int(1), string("two")]);
    let default = call("_pickle", "dumps", &[payload]);
    assert_no_error();
    let data = bytes_from(default);
    assert!(data.starts_with(&[0x80, 5]));

    let proto0 = call("_pickle", "dumps", &[payload, int(0)]);
    assert_no_error();
    assert_eq!(bytes_from(proto0), b"(lp0\nI1\naVtwo\np1\na.");
    let proto4 = call("_pickle", "dumps", &[payload, int(4)]);
    assert_no_error();
    let data4 = bytes_from(proto4);
    assert_eq!(&data4[..3], &[0x80, 4, 0x95]);

    exc::init();
    assert_eq!(call("_pickle", "dumps", &[payload, int(6)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "pickle protocol must be <= 5");

    exc::init();
    assert_eq!(call("_pickle", "dumps", &[payload, string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);

    exc::init();
    assert_eq!(
        call("pickle", "dumps", &[payload, big("1180591620717411303424")]),
        NONE
    );
    assert_eq!(message(), "pickle protocol must be <= 5");

    let dump = hydro_ir::stdlib::function("pickle", "dump").expect("dump spec");
    assert_eq!(dump.params.len(), 5);
    assert_eq!(dump.params[4], "buffer_callback");
}

#[test]
fn pickle_dump_and_load_work_with_files_and_streams() {
    exc::init();
    let root = temp_root("pickle-io");
    let payload = value::dict_new(vec![(string("k"), value::list_new(vec![int(1), int(2)]))]);
    let expected = value::repr(payload);

    let path = root.join("data.pkl");
    let name = path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&name), string("wb")]);
    assert_no_error();
    assert_eq!(call("pickle", "dump", &[payload, file, int(4)]), NONE);
    assert_no_error();
    method(file, "close", &[]);

    let file = call("io", "open", &[string(&name), string("rb")]);
    assert_no_error();
    let loaded = call("pickle", "load", &[file]);
    assert_no_error();
    assert_eq!(value::repr(loaded), expected);
    method(file, "close", &[]);

    let stream = call("io", "BytesIO", &[]);
    assert_no_error();
    let pickler = call("pickle", "Pickler", &[stream, int(5)]);
    assert_no_error();
    assert_eq!(method(pickler, "dump", &[payload]), NONE);
    assert_no_error();
    let contents = method(stream, "getvalue", &[]);
    assert_no_error();
    let reader_stream = call("io", "BytesIO", &[contents]);
    assert_no_error();
    let unpickler = call("pickle", "Unpickler", &[reader_stream]);
    assert_no_error();
    let loaded = method(unpickler, "load", &[]);
    assert_no_error();
    assert_eq!(value::repr(loaded), expected);

    let bad = call("pickle", "loads", &[value::bytes_new(b"not a pickle".to_vec())]);
    assert_eq!(bad, NONE);
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("UnpicklingError"))
    );
    exc::clear();
    assert_eq!(
        call("pickle", "loads", &[value::bytes_new(Vec::new())]),
        NONE
    );
    assert_eq!(exc::pending_tag(), crate::exc::EOF_ERROR as i64);
    exc::clear();
}

fn pickled_class(name: &str, qualname: &str, module: &str) -> i64 {
    value::class_new_multi(
        name.to_string(),
        vec![value::object_class()],
        NONE,
        Vec::new(),
        vec![
            ("__module__".to_string(), string(module)),
            ("__qualname__".to_string(), string(qualname)),
        ],
    )
}

#[test]
fn pickle_class_references_round_trip_and_reject_locals() {
    exc::init();
    let module = crate::modules::module_value_by_name("__main__");
    let outer = pickled_class("PickleRefOuter", "PickleRefOuter", "__main__");
    let inner = pickled_class("Inner", "PickleRefOuter.Inner", "__main__");
    let local = pickled_class("Local", "f.<locals>.Local", "__main__");
    let unimportable = pickled_class("C", "C", "no_such_pickle_module_xyz");
    let claimed = pickled_class("PickleMismatch", "PickleMismatch", "__main__");
    let other = pickled_class("Other", "Other", "__main__");
    let roots = heap::root_values(&[module, outer, inner, local, unimportable, claimed, other]);
    value::class_set_attr(outer, "Inner".to_string(), inner);
    crate::core::globals::set("__main__", "PickleRefOuter", outer);
    crate::core::globals::set("__main__", "PickleMismatch", other);

    assert_eq!(
        class_reference(inner),
        Ok((
            "__main__".to_string(),
            "PickleRefOuter.Inner".to_string()
        ))
    );
    assert_eq!(resolve_class_reference("__main__", "PickleRefOuter.Inner"), Ok(inner));

    let dumped = call("_pickle", "dumps", &[inner]);
    assert_no_error();
    let loaded = call("_pickle", "loads", &[dumped]);
    assert_no_error();
    assert_eq!(loaded, inner);

    let pair = value::tuple_new(vec![inner, value::list_new(vec![inner])]);
    let dumped = call("_pickle", "dumps", &[pair]);
    assert_no_error();
    let decoded = call("_pickle", "loads", &[dumped]);
    assert_no_error();
    let items = value::as_tuple(decoded).expect("tuple");
    assert_eq!(items[0], inner);
    assert_eq!(value::as_list(items[1]).map(|list| list[0]), Some(inner));

    exc::clear();
    assert!(class_reference(local).is_err());
    assert_eq!(
        message(),
        "Can't pickle local object <class '__main__.f.<locals>.Local'>"
    );
    exc::clear();
    assert!(class_reference(unimportable).is_err());
    assert_eq!(
        message(),
        "Can't pickle <class 'no_such_pickle_module_xyz.C'>: No module named 'no_such_pickle_module_xyz'"
    );
    exc::clear();
    assert!(class_reference(claimed).is_err());
    assert_eq!(
        message(),
        "Can't pickle <class '__main__.PickleMismatch'>: it's not the same object as __main__.PickleMismatch"
    );
    exc::clear();
    assert!(class_reference(int(1)).is_err());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "cannot pickle 'int' object");
    heap::release_roots(roots);
}

#[test]
fn pickle_opcode_constants_are_the_published_surface() {
    exc::init();
    let all = pickle_all_list();
    let names: Vec<&str> = value::as_list(all)
        .expect("__all__ list")
        .iter()
        .filter_map(|name| value::as_str(*name))
        .collect();
    let mut codes = std::collections::HashSet::new();
    for (name, code) in PICKLE_OPCODE_CONSTANTS {
        assert!(names.contains(name), "{name} missing from __all__");
        let item = module_get_by_name("pickle", name);
        assert!(!exc::pending(), "{name} raised");
        assert_eq!(
            value::as_bytes(item).map(|bytes| bytes.to_vec()),
            Some(code.to_vec()),
            "{name} value"
        );
        if code.len() == 1 {
            assert!(codes.insert(code[0]), "duplicate opcode code for {name}");
        }
    }
    assert_eq!(codes.len(), 68);
    let reduce = module_get_by_name("pickle", "REDUCE");
    assert_eq!(
        value::as_bytes(reduce).map(|bytes| bytes.to_vec()),
        Some(b"R".to_vec())
    );
    assert_eq!(as_int(container::subscript(reduce, int(0))), 82);
    for name in ["REDUCE", "NEWOBJ", "BUILD", "APPEND", "SETITEMS"] {
        assert!(
            hydro_ir::stdlib::constant("pickle", name).is_some(),
            "{name} missing from the spec"
        );
    }
    assert!(!exc::pending());
}

#[test]
fn pickle_loads_restores_legacy_cpython_range_iterator_streams() {
    exc::init();
    let payloads: &[&[u8]] = &[
        b"c__builtin__\niter\n(c__builtin__\nxrange\n(I10\nI20\nI2\ntRtRI2\nb.",
        b"c__builtin__\niter\n(c__builtin__\nxrange\n(K\nK\x14K\x02tRtRK\x02b.",
        b"\x80\x03cbuiltins\niter\ncbuiltins\nrange\nK\nK\x14K\x02\x87R\x85RK\x02b.",
    ];
    for payload in payloads {
        exc::clear();
        let decoded = call("pickle", "loads", &[value::bytes_new(payload.to_vec())]);
        assert!(!exc::pending(), "loads {payload:?}: {}", message());
        assert!(value::as_iter(decoded).is_some());
        let roots = heap::root_values(&[decoded]);
        let mut items: Vec<i64> = Vec::new();
        let mut item = NONE;
        while crate::iter::iter_next(decoded, &mut item) == 1 {
            items.push(item);
        }
        heap::release_roots(roots);
        assert_eq!(items, vec![int(14), int(16), int(18)], "{payload:?}");
    }
}

#[test]
fn pickle_buffer_missing_argument_and_release_semantics() {
    exc::init();
    assert_eq!(call("pickle", "PickleBuffer", &[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "PickleBuffer() takes exactly 1 positional argument (0 given)"
    );
    exc::clear();

    let source = value::bytes_new(b"payload".to_vec());
    let wrapper = call("pickle", "PickleBuffer", &[source]);
    assert!(value::as_instance(wrapper).is_some());
    assert_no_error();
    let raw = method(wrapper, "raw", &[]);
    assert_no_error();
    assert!(value::as_memoryview(raw).is_some());
    assert_eq!(method(wrapper, "release", &[]), NONE);
    assert_no_error();
    assert_eq!(method(wrapper, "raw", &[]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(
        message(),
        "operation forbidden on released PickleBuffer object"
    );
    exc::clear();

    let spec = hydro_ir::stdlib::function("pickle", "PickleBuffer").expect("PickleBuffer spec");
    assert_eq!((spec.min_args, spec.max_args), (0, 1));
}

#[test]
fn pickle_truncated_streams_and_oversized_frames_match_cpython_errors() {
    exc::init();
    let dumped = call("pickle", "dumps", &[value::list_new(vec![int(1), int(2)]), int(4)]);
    assert_no_error();
    let mut bytes = value::as_bytes(dumped).expect("bytes").to_vec();
    bytes.pop();
    assert_eq!(
        call("pickle", "loads", &[value::bytes_new(bytes)]),
        NONE
    );
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("UnpicklingError"))
    );
    assert_eq!(message(), "pickle data was truncated");
    exc::clear();

    let dumped = call("pickle", "dumps", &[value::list_new(vec![int(1), int(2)]), int(0)]);
    assert_no_error();
    let mut bytes = value::as_bytes(dumped).expect("bytes").to_vec();
    bytes.pop();
    assert_eq!(
        call("pickle", "loads", &[value::bytes_new(bytes)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), crate::exc::EOF_ERROR as i64);
    assert_eq!(message(), "Ran out of input");
    exc::clear();

    let huge = [
        0x80, 0x04, 0x95, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, b'x',
    ];
    assert_eq!(
        call("pickle", "loads", &[value::bytes_new(huge.to_vec())]),
        NONE
    );
    assert_eq!(exc::pending_tag(), crate::exc::OVERFLOW_ERROR as i64);
    assert_eq!(
        message(),
        "FRAME length exceeds system's maximum of 9223372036854775807 bytes"
    );
    exc::clear();
}
