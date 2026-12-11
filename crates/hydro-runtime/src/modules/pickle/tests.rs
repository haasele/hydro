use super::*;
use crate::modules::helpers::test_support::*;

/// Arbitrary-precision literal through the normalizing constructor.
fn big(text: &str) -> i64 {
    value::bigint_new(text.parse::<num_bigint::BigInt>().expect("big literal"))
}

#[test]
fn pickle_dumps_accepts_protocol_and_rejects_out_of_range_versions() {
    exc::init();
    let payload = value::list_new(vec![int(1), string("two")]);
    let default = call("pickle", "dumps", &[payload]);
    let text = value::as_str(default).expect("dumps returns the HYD1 text");
    // "HYD1" is the format magic.
    assert!(text.starts_with("48594431"), "{text}");
    // The frontend binds `protocol=` into the second positional slot, so
    // every supported version yields the same version-independent payload.
    for protocol in [0, 5, -1] {
        let encoded = call("pickle", "dumps", &[payload, int(protocol)]);
        assert_eq!(value::as_str(encoded), Some(text));
    }

    exc::init();
    assert_eq!(call("pickle", "dumps", &[payload, int(6)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "pickle protocol must be <= 5");

    // A protocol that only exists as a heap integer is out of range too.
    exc::init();
    let huge = big("1180591620717411303424");
    assert_eq!(call("pickle", "dumps", &[payload, huge]), NONE);
    assert_eq!(message(), "pickle protocol must be <= 5");

    exc::init();
    assert_eq!(call("pickle", "dumps", &[payload, string("four")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "protocol must be an integer or None, not str");

    // `protocol` is a declared keyword parameter of both functions.
    let dumps = hydro_ir::stdlib::function("pickle", "dumps").expect("dumps spec");
    assert_eq!(dumps.params, &["obj", "protocol"][..]);
    assert_eq!(dumps.max_args, 2);
    let dump = hydro_ir::stdlib::function("pickle", "dump").expect("dump spec");
    assert_eq!(dump.params.len(), 5);
    assert_eq!(dump.params[0], "obj");
    assert_eq!(dump.params[1], "file");
    assert_eq!(dump.params[2], "protocol");
    assert_eq!(dump.params[3], "fix_imports");
    assert_eq!(dump.params[4], "buffer_callback");
    assert_eq!((dump.min_args, dump.max_args), (2, 5));
}

#[test]
fn pickle_dump_writes_the_hyd1_text_to_binary_and_text_files() {
    exc::init();
    let dir = temp_root("pickle");
    let payload = value::list_new(vec![int(3), string("four")]);
    let text = value::as_str(call("pickle", "dumps", &[payload]))
        .expect("HYD1 text")
        .to_string();
    assert!(!exc::pending());

    // Binary files receive the payload's UTF-8 bytes; the keyword-only
    // `fix_imports`/`buffer_callback` slots are accepted and ignored.
    let binary_path = dir.join("payload.bin");
    let binary_name = binary_path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&binary_name), string("wb")]);
    assert!(!exc::pending());
    assert_eq!(
        call("pickle", "dump", &[payload, file, NONE, TRUE, NONE]),
        NONE
    );
    assert!(!exc::pending());
    method(file, "close", &[]);
    assert_eq!(
        std::fs::read(&binary_path).unwrap().as_slice(),
        text.as_bytes()
    );

    // Text files receive the `str` itself.
    let text_path = dir.join("payload.txt");
    let text_name = text_path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&text_name), string("w")]);
    assert!(!exc::pending());
    assert_eq!(call("pickle", "dump", &[payload, file]), NONE);
    assert!(!exc::pending());
    method(file, "close", &[]);
    assert_eq!(std::fs::read_to_string(&text_path).unwrap(), text);

    // A non-file second argument is rejected instead of being dropped.
    exc::init();
    assert_eq!(
        call("pickle", "dump", &[payload, string("not a file")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "file must be a writable file object, not str");

    // The protocol is validated before anything is written.
    exc::init();
    let empty_path = dir.join("empty.bin");
    let empty_name = empty_path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&empty_name), string("wb")]);
    assert!(!exc::pending());
    assert_eq!(call("pickle", "dump", &[payload, file, int(9)]), NONE);
    assert_eq!(message(), "pickle protocol must be <= 5");
    method(file, "close", &[]);
    assert!(std::fs::read(&empty_path).unwrap().is_empty());
}

#[test]
fn pickle_load_restores_payloads_from_binary_text_and_wrapped_files() {
    exc::init();
    let dir = temp_root("pickle-load");
    let payload = value::list_new(vec![int(7), string("eight")]);
    let expected = value::repr(payload);
    let text = value::as_str(call("pickle", "dumps", &[payload]))
        .expect("HYD1 text")
        .to_string();
    assert!(!exc::pending());

    // Binary files hold the payload's UTF-8 bytes.
    let binary_path = dir.join("load.bin");
    let binary_name = binary_path.to_string_lossy().into_owned();
    let writer = call("io", "open", &[string(&binary_name), string("wb")]);
    assert!(!exc::pending());
    assert_eq!(call("pickle", "dump", &[payload, writer]), NONE);
    method(writer, "close", &[]);
    let reader = call("io", "open", &[string(&binary_name), string("rb")]);
    assert!(!exc::pending());
    let loaded = call(
        "pickle",
        "load",
        &[reader, TRUE, string("ASCII"), string("strict"), NONE],
    );
    assert!(!exc::pending());
    assert_eq!(value::repr(loaded), expected);
    method(reader, "close", &[]);

    // Text files hand back the `str` directly.
    let text_path = dir.join("load.txt");
    let text_name = text_path.to_string_lossy().into_owned();
    let writer = call("io", "open", &[string(&text_name), string("w")]);
    assert!(!exc::pending());
    assert_eq!(call("pickle", "dump", &[payload, writer]), NONE);
    method(writer, "close", &[]);
    let reader = call("io", "open", &[string(&text_name), string("r")]);
    let loaded = call("pickle", "load", &[reader]);
    assert!(!exc::pending());
    assert_eq!(value::repr(loaded), expected);
    method(reader, "close", &[]);
    assert_eq!(std::fs::read_to_string(&text_path).unwrap(), text);

    // A TextIOWrapper over a binary file is a valid source as well.
    let wrapped_reader = call("io", "open", &[string(&binary_name), string("rb")]);
    let wrapper = call("io", "TextIOWrapper", &[wrapped_reader]);
    assert!(!exc::pending());
    let loaded = call("pickle", "load", &[wrapper]);
    assert!(!exc::pending());
    assert_eq!(value::repr(loaded), expected);

    // In-memory streams are file objects too.
    let bytes_stream = call(
        "io",
        "BytesIO",
        &[value::bytes_new(text.as_bytes().to_vec())],
    );
    let loaded = call("pickle", "load", &[bytes_stream]);
    assert!(!exc::pending());
    assert_eq!(value::repr(loaded), expected);
    let text_stream = call("io", "StringIO", &[string(&text)]);
    let loaded = call("pickle", "load", &[text_stream]);
    assert!(!exc::pending());
    assert_eq!(value::repr(loaded), expected);

    // A non-file argument is rejected instead of being coerced.
    exc::init();
    assert_eq!(call("pickle", "load", &[string("not a file")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "file must be a readable file object, not str");

    // The keyword-only encoding/errors options are type-checked before
    // anything is read.
    exc::init();
    let reader = call("io", "open", &[string(&binary_name), string("rb")]);
    assert_eq!(call("pickle", "load", &[reader, NONE, int(1)]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "encoding must be str or None, not int");
    exc::init();
    assert_eq!(call("pickle", "load", &[reader, NONE, NONE, int(1)]), NONE);
    assert_eq!(message(), "errors must be str or None, not int");
    method(reader, "close", &[]);

    // Malformed HYD1 text raises the module's `UnpicklingError` class,
    // like CPython's reader (not a bare `ValueError`).
    exc::init();
    let invalid_path = dir.join("invalid.pkl");
    std::fs::write(&invalid_path, b"zz").unwrap();
    let invalid_name = invalid_path.to_string_lossy().into_owned();
    let reader = call("io", "open", &[string(&invalid_name), string("r")]);
    assert_eq!(call("pickle", "load", &[reader]), NONE);
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("UnpicklingError"))
    );
    assert_eq!(message(), "invalid pickle data");
    method(reader, "close", &[]);

    // `load` declares the CPython keyword-only slots.
    let load = hydro_ir::stdlib::function("pickle", "load").expect("load spec");
    assert_eq!(
        load.params,
        &["file", "fix_imports", "encoding", "errors", "buffers"][..]
    );
    assert_eq!((load.min_args, load.max_args), (1, 5));
    assert_eq!(load.ret, hydro_ir::Type::Any);
}

#[test]
fn pickle_private_classes_are_subclassable_and_dispatch_tables_copy() {
    exc::init();
    let unpickler_base = pickle_unpickler_base_class();
    let pickler_base = pickle_pickler_base_class();
    // The private spellings are real classes, distinct from the public
    // classes that derive from them (CPython's `pickle.Unpickler` is the
    // C accelerator, `pickle._Unpickler` the pure-Python base).
    assert_eq!(get("pickle", "_Unpickler"), unpickler_base);
    assert_eq!(get("pickle", "_Pickler"), pickler_base);
    assert_ne!(get("pickle", "Unpickler"), unpickler_base);
    assert_ne!(get("pickle", "Pickler"), pickler_base);
    assert!(value::is_subclass_of(
        get("pickle", "Unpickler"),
        unpickler_base
    ));
    assert!(value::is_subclass_of(
        get("pickle", "Pickler"),
        pickler_base
    ));

    // `dispatch`/`dispatch_table` are real dicts; `dispatch.copy()` is a
    // fresh mapping so pandas can add its REDUCE/NEWOBJ hooks without
    // mutating the class table.
    for class in [unpickler_base, pickler_base] {
        let dispatch = crate::core::methods::getattr(class, b"dispatch".as_ptr(), 8);
        assert!(!exc::pending(), "dispatch lookup: {}", message());
        assert!(value::as_dict(dispatch).is_some());
        let copy = method(dispatch, "copy", &[]);
        assert!(!exc::pending(), "dispatch.copy(): {}", message());
        assert_ne!(copy, dispatch);
        let key = int(82); // `pickle.REDUCE[0]`
        container::dict_set(copy, key, string("hook"));
        assert_eq!(value::as_dict(copy).map(|entries| entries.len()), Some(1));
        assert_eq!(
            value::as_dict(dispatch).map(|entries| entries.len()),
            Some(0),
            "copy must not alias the class table"
        );
    }
    let table = crate::core::methods::getattr(pickler_base, b"dispatch_table".as_ptr(), 14);
    assert!(value::as_dict(table).is_some());

    // A runtime subclass (the shape `class U(pickle._Unpickler)` builds)
    // inherits the constructor and hooks and shares the class table.
    let derived = value::class_new_multi(
        "CompatUnpickler".to_string(),
        vec![unpickler_base],
        NONE,
        Vec::new(),
        Vec::new(),
    );
    assert!(!exc::pending(), "subclass creation: {}", message());
    // The subclass is not registered anywhere, so keep it rooted while
    // the rest of the test allocates.
    let derived_roots = heap::root_values(&[derived]);
    for name in ["__init__", "load", "find_class", "persistent_load", "loads"] {
        assert!(value::class_member(derived, name).is_some(), "{name}");
    }
    assert_eq!(
        crate::core::methods::getattr(derived, b"dispatch".as_ptr(), 8),
        crate::core::methods::getattr(unpickler_base, b"dispatch".as_ptr(), 8)
    );

    // The inherited `__init__`/`load` work on a subclass instance with a
    // real HYD1 stream.
    let payload = value::list_new(vec![int(5), string("six")]);
    let text = value::as_str(call("pickle", "dumps", &[payload]))
        .expect("HYD1 text")
        .to_string();
    let stream = call(
        "io",
        "BytesIO",
        &[value::bytes_new(text.as_bytes().to_vec())],
    );
    assert!(!exc::pending(), "BytesIO: {}", message());
    let instance = value::instance_new(derived);
    assert_eq!(method(instance, "__init__", &[stream]), NONE);
    assert!(!exc::pending(), "inherited __init__: {}", message());
    let decoded = method(instance, "load", &[]);
    assert!(!exc::pending(), "inherited load: {}", message());
    assert_eq!(value::repr(decoded), value::repr(payload));

    // `find_class` resolves modules and attributes through the runtime
    // registry (the hook pandas calls through `super()`).
    let resolved = method(instance, "find_class", &[string("json"), string("dumps")]);
    assert!(!exc::pending(), "find_class: {}", message());
    assert_ne!(resolved, NONE);

    // The static `loads` helper decodes the same HYD1 text.
    let decoded = method(instance, "loads", &[string(&text)]);
    assert!(!exc::pending(), "inherited loads: {}", message());
    assert_eq!(value::repr(decoded), value::repr(payload));

    // Keyword construction through the module call path binds the
    // declared constructor options (`Unpickler(fd, fix_imports=...)`).
    let keyword_stream = call(
        "io",
        "BytesIO",
        &[value::bytes_new(text.as_bytes().to_vec())],
    );
    let keyword_reader = call_kw(
        "pickle",
        "Unpickler",
        &[keyword_stream],
        &[
            ("fix_imports", TRUE),
            ("encoding", string("UTF-8")),
            ("errors", string("strict")),
        ],
    );
    assert!(!exc::pending(), "Unpickler kwargs: {}", message());
    assert_eq!(
        value::repr(method(keyword_reader, "load", &[])),
        value::repr(payload)
    );

    // A user subclass of the native class also binds constructor keywords
    // through the inherited native `__init__` (the class-call keyword
    // path); pandas' compat reader constructs itself this way.
    let subclass_stream = call(
        "io",
        "BytesIO",
        &[value::bytes_new(text.as_bytes().to_vec())],
    );
    let values = [subclass_stream];
    let names = [string("fix_imports"), string("encoding"), string("errors")];
    let words = [
        names[0],
        TRUE,
        names[1],
        string("UTF-8"),
        names[2],
        string("strict"),
    ];
    let subclass_reader =
        crate::builtins::call_kw(derived, values.len(), values.as_ptr(), 3, words.as_ptr());
    assert!(!exc::pending(), "subclass kwargs: {}", message());
    assert_eq!(
        value::repr(method(subclass_reader, "load", &[])),
        value::repr(payload)
    );

    // `persistent_load` is a real hook whose default raises the module's
    // `UnpicklingError`.
    exc::init();
    assert_eq!(method(instance, "persistent_load", &[int(1)]), NONE);
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("UnpicklingError"))
    );
    assert_eq!(message(), "unsupported persistent id encountered");

    // CPython binary pickles are rejected with `UnpicklingError` naming
    // the HYD1 mismatch; they are never silently accepted.
    exc::init();
    let binary = value::bytes_new(vec![0x80, 0x05, b'.']);
    assert_eq!(call("pickle", "loads", &[binary]), NONE);
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("UnpicklingError"))
    );
    assert!(message().contains("HYD1"), "{}", message());

    // HYD1 payloads also decode from their UTF-8 `bytes` spelling.
    // (Reset the pending error from the rejection case above: a
    // successful decode does not clear it.)
    exc::init();
    let from_bytes = call(
        "pickle",
        "loads",
        &[value::bytes_new(text.as_bytes().to_vec())],
    );
    assert!(!exc::pending(), "bytes loads: {}", message());
    assert_eq!(value::repr(from_bytes), value::repr(payload));
    heap::release_roots(derived_roots);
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
    // `pickletools.assure_pickle_consistency` validates the one-byte
    // values; `FALSE`/`TRUE` are the multi-byte legacy aliases it skips.
    assert_eq!(codes.len(), 68);
    // pandas builds its compat dispatch table as
    // `dispatch[pickle.REDUCE[0]] = load_reduce`; indexing the `bytes`
    // constant must yield the opcode number (82 for `b'R'`).
    let reduce = module_get_by_name("pickle", "REDUCE");
    assert_eq!(
        value::as_bytes(reduce).map(|bytes| bytes.to_vec()),
        Some(b"R".to_vec())
    );
    assert_eq!(as_int(container::subscript(reduce, int(0))), 82);
    let newobj = module_get_by_name("pickle", "NEWOBJ");
    assert_eq!(as_int(container::subscript(newobj, int(0))), 0x81);
    // The opcode names are part of the central spec so AOT attribute
    // lookups (`pickle.REDUCE`) resolve statically.
    for name in ["REDUCE", "NEWOBJ", "BUILD", "APPEND", "SETITEMS"] {
        assert!(
            hydro_ir::stdlib::constant("pickle", name).is_some(),
            "{name} missing from the spec"
        );
    }
    assert!(!exc::pending());
}

#[test]
fn pickle_protocols_and_unpickler_round_trip() {
    exc::init();
    // Both protocol names are real tagged integers, not raw scalars.
    let highest = get("pickle", "HIGHEST_PROTOCOL");
    let default = get("pickle", "DEFAULT_PROTOCOL");
    assert!(value::as_integer(highest).is_some());
    assert!(value::as_integer(default).is_some());
    assert_eq!(as_int(highest), 5);
    assert_eq!(as_int(default), 5);
    assert_eq!(value::type_name(highest), "int");
    assert_eq!(value::type_name(default), "int");
    // `__all__` is a cached list of exported names, including CPython's
    // opcode constants (`__all__` is extended with every uppercase name).
    let all = get("pickle", "__all__");
    assert_eq!(all, get("pickle", "__all__"));
    assert_eq!(
        value::as_list(all).map(|names| names.len()),
        Some(11 + PICKLE_OPCODE_CONSTANTS.len())
    );
    // The opcode constants are one-byte `bytes` values whose codes match
    // `Lib/pickletools.py`, the invariant its import-time consistency
    // check enforces.
    assert_eq!(
        value::as_bytes(get("pickle", "INT")).map(|bytes| bytes.to_vec()),
        Some(b"I".to_vec())
    );
    assert_eq!(
        value::as_bytes(get("pickle", "STOP")).map(|bytes| bytes.to_vec()),
        Some(b".".to_vec())
    );
    assert_eq!(
        value::as_bytes(get("pickle", "BINPERSID")).map(|bytes| bytes.to_vec()),
        Some(vec![b'Q'])
    );
    assert_eq!(
        value::as_bytes(get("pickle", "PROTO")).map(|bytes| bytes.to_vec()),
        Some(vec![0x80])
    );
    assert_eq!(
        value::as_bytes(get("pickle", "FALSE")).map(|bytes| bytes.to_vec()),
        Some(b"I00\n".to_vec())
    );
    // The alias inherits the same encoded constants.
    assert_eq!(get("_pickle", "HIGHEST_PROTOCOL"), highest);
    assert_eq!(get("_pickle", "DEFAULT_PROTOCOL"), default);

    let payload = call(
        "pickle",
        "dumps",
        &[value::list_new(vec![int(1), string("x")])],
    );
    let text = value::as_str(payload).expect("hex payload").to_string();
    let stream = call("io", "BytesIO", &[value::bytes_new(text.into_bytes())]);
    assert!(!exc::pending(), "BytesIO construction raised");

    let reader = pickle_unpickler_new(&[stream]);
    assert!(value::as_instance(reader).is_some());
    let decoded = method(reader, "load", &[]);
    let items = value::as_list(decoded).expect("list payload");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], int(1));
    assert_eq!(value::as_str(items[1]), Some("x"));
    // The class value keeps identity across reads.
    assert_eq!(get("pickle", "Unpickler"), get("pickle", "Unpickler"));
}

#[test]
fn pickle_pickler_class_dumps_through_the_module_helper() {
    exc::init();
    let root = temp_root("pickle-pickler");
    let path = root.join("payload.txt");
    let path_text = path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&path_text), string("wb")]);
    let pickler = call("pickle", "Pickler", &[file]);
    assert!(value::as_instance(pickler).is_some());
    method(pickler, "dump", &[int(42)]);
    method(file, "close", &[]);

    let payload = std::fs::read_to_string(&path).expect("pickle payload");
    let restored = call("pickle", "loads", &[string(&payload)]);
    assert_eq!(as_int(restored), 42);
    assert!(value::as_class(get("pickle", "Pickler")).is_some());
}

<<<<<<< HEAD

#[test]
fn pickle_shares_instance_and_iterator_target_identity() {
    exc::init();
    // The decoder resolves the class through `__module__`/`__qualname__`, so
    // bind this test class in the entry module exactly like a script class.
    let module = crate::modules::module_value_by_name("__main__");
    let class = value::class_new_multi(
        "PickleMemoInstance".to_string(),
        vec![value::object_class()],
        NONE,
        Vec::new(),
        vec![
            ("__module__".to_string(), string("__main__")),
            ("__qualname__".to_string(), string("PickleMemoInstance")),
        ],
    );
    assert!(!exc::pending(), "class: {}", message());
    crate::core::globals::set("__main__", "PickleMemoInstance", class);
    let roots = heap::root_values(&[module, class]);

    let instance = value::instance_new(class);
    value::instance_setattr(instance, "n".to_string(), int(5));
    // Self-referential state must decode back to the same instance.
    value::instance_setattr(instance, "self_ref".to_string(), instance);
    // The legacy sequence iterator stores the instance as its target, which
    // is the pairing CPython's mutating-sequence pickle test asserts on.
    let iterator = crate::iter::restore(instance, 1, false, false, 6, 0);
    let pair = value::tuple_new(vec![iterator, instance]);

    let text = value::as_str(call("pickle", "dumps", &[pair]))
        .expect("shared instance pair is picklable")
        .to_string();
    assert!(!exc::pending(), "dumps: {}", message());
    let decoded = call("pickle", "loads", &[string(&text)]);
    assert!(!exc::pending(), "loads: {}", message());

    let items = value::as_tuple(decoded).expect("tuple");
    let state = value::as_iter(items[0]).expect("iterator");
    assert_eq!(
        state.target, items[1],
        "unpickled iterator walks the tuple's instance, not a copy"
    );
    assert_eq!(value::instance_attr(items[1], "n"), Some(int(5)));
    assert_eq!(
        value::instance_attr(items[1], "self_ref"),
        Some(items[1]),
        "self-referential state decodes to the same instance"
    );
    heap::release_roots(roots);
}

/// Builds a class registered in `__main__` with an explicit module/qualname.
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
fn pickle_class_references_round_trip_by_module_and_qualname() {
    exc::init();
    let module = crate::modules::module_value_by_name("__main__");
    let outer = pickled_class("PickleRefOuter", "PickleRefOuter", "__main__");
    let inner = pickled_class("Inner", "PickleRefOuter.Inner", "__main__");
    let base = pickled_class("PickleRefBase", "PickleRefBase", "__main__");
    let roots = heap::root_values(&[module, outer, inner, base]);
    value::class_set_attr(outer, "Inner".to_string(), inner);
    crate::core::globals::set("__main__", "PickleRefOuter", outer);
    crate::core::globals::set("__main__", "PickleRefBase", base);

    // The reference is the defining module plus the dotted qualified name,
    // and resolution walks nested class namespaces.
    assert_eq!(
        class_reference(inner),
        Ok((
            "__main__".to_string(),
            "PickleRefOuter.Inner".to_string()
        ))
    );
    assert_eq!(
        resolve_class_reference("__main__", "PickleRefOuter.Inner"),
        Ok(inner)
    );

    // A bare class round-trips to the registered class object itself.
    let direct = value::as_str(call("pickle", "dumps", &[inner]))
        .expect("class payload")
        .to_string();
    let restored_class = call("pickle", "loads", &[string(&direct)]);
    assert!(!exc::pending(), "class loads: {}", message());
    assert_eq!(restored_class, inner);

    // A class mentioned by a container is encoded by reference: the decoded
    // value is the registered class object itself, not a copy.
    let pair = value::tuple_new(vec![inner, value::list_new(vec![inner])]);
    let text = value::as_str(call("pickle", "dumps", &[pair]))
        .expect("class payload")
        .to_string();
    assert!(!exc::pending(), "dumps: {}", message());
    let decoded = call("pickle", "loads", &[string(&text)]);
    assert!(!exc::pending(), "loads: {}", message());
    let items = value::as_tuple(decoded).expect("tuple");
    assert_eq!(items[0], inner);
    assert_eq!(value::as_list(items[1]).map(|list| list[0]), Some(inner));

    // `super(C, E)` with a class receiver uses the same class reference, so
    // the reconstructed proxy keeps both slots (`__thisclass__`/`__self__`).
    let proxy = value::super_new(base, outer);
    let proxy_roots = heap::root_values(std::slice::from_ref(&proxy));
    let text = value::as_str(call("pickle", "dumps", &[proxy]))
        .expect("super payload")
        .to_string();
    assert!(!exc::pending(), "super dumps: {}", message());
    let restored = call("pickle", "loads", &[string(&text)]);
    assert!(!exc::pending(), "super loads: {}", message());
    let state = value::as_super(restored).expect("restored super proxy");
    assert_eq!(state.class, base);
    assert_eq!(state.object, outer);
    heap::release_roots(proxy_roots);
    heap::release_roots(roots);
}

#[test]
fn pickle_class_references_reject_local_and_unimportable_classes() {
    exc::init();
    let local = pickled_class("Local", "f.<locals>.Local", "__main__");
    let unimportable = pickled_class("C", "C", "no_such_pickle_module_xyz");
    let claimed = pickled_class("PickleMismatch", "PickleMismatch", "__main__");
    let other = pickled_class("Other", "Other", "__main__");
    let roots = heap::root_values(&[local, unimportable, claimed, other]);
    crate::core::globals::set("__main__", "PickleMismatch", other);

    // A function-local class can never be found on its module; CPython names
    // the class in the `PicklingError`.
    assert!(class_reference(local).is_err());
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("PicklingError"))
    );
    assert_eq!(
        message(),
        "Can't pickle local object <class '__main__.f.<locals>.Local'>"
    );

    // The importer's reason is appended, exactly like `save_global`.
    assert!(class_reference(unimportable).is_err());
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("PicklingError"))
    );
    assert_eq!(
        message(),
        "Can't pickle <class 'no_such_pickle_module_xyz.C'>: \
         No module named 'no_such_pickle_module_xyz'"
    );

    // A name bound to a different object is rejected instead of silently
    // resolving to the impostor.
    assert!(class_reference(claimed).is_err());
    assert_eq!(
        message(),
        "Can't pickle <class '__main__.PickleMismatch'>: \
         it's not the same object as __main__.PickleMismatch"
    );

    // `pickle.dumps` routes through the same validation and keeps the
    // specific `PicklingError` (not the format's generic `TypeError`).
    exc::clear();
    assert_eq!(call("pickle", "dumps", &[local]), NONE);
    assert_eq!(
        value::as_exc_instance(exc::pending_value()).map(|state| state.class),
        Some(pickle_exception_class("PicklingError"))
    );
    assert_eq!(
        message(),
        "Can't pickle local object <class '__main__.f.<locals>.Local'>"
    );

    // Non-class values keep the format's `cannot pickle '<type>' object`.
    exc::clear();
    assert!(class_reference(int(1)).is_err());
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "cannot pickle 'int' object");
    heap::release_roots(roots);
}

#[test]
fn pickle_loads_restores_legacy_cpython_range_iterator_streams() {
    exc::init();
    // Copied from CPython 3.14.9 `Lib/test/test_range.py`'s
    // `test_iterator_unpickle_compat`: protocol 0/2/3/4 streams that spell
    // the iterator as `iter(xrange(...), state)` (and its `range` successor),
    // including the protocol-0 `LONG` bounds/state and the binary `LONG1`
    // forms. Every stream must decode to an iterator yielding 14, 16, 18.
    let payloads: &[&[u8]] = &[
        b"c__builtin__\niter\n(c__builtin__\nxrange\n(I10\nI20\nI2\ntRtRI2\nb.",
        b"c__builtin__\niter\n(c__builtin__\nxrange\n(K\nK\x14K\x02tRtRK\x02b.",
        b"\x80\x02c__builtin__\niter\nc__builtin__\nxrange\nK\nK\x14K\x02\x87R\x85RK\x02b.",
        b"\x80\x03cbuiltins\niter\ncbuiltins\nrange\nK\nK\x14K\x02\x87R\x85RK\x02b.",
        b"\x80\x04\x951\x00\x00\x00\x00\x00\x00\x00\x8c\x08builtins\x8c\x04iter\x93\x8c\x08builtins\x8c\x05range\x93K\nK\x14K\x02\x87R\x85RK\x02b.",
        b"c__builtin__\niter\n(c__builtin__\nxrange\n(L-36893488147419103232L\nI20\nI2\ntRtRL18446744073709551623L\nb.",
        b"c__builtin__\niter\n(c__builtin__\nxrange\n(L-36893488147419103232L\nK\x14K\x02tRtRL18446744073709551623L\nb.",
        b"\x80\x02c__builtin__\niter\nc__builtin__\nxrange\n\x8a\t\x00\x00\x00\x00\x00\x00\x00\x00\xfeK\x14K\x02\x87R\x85R\x8a\t\x07\x00\x00\x00\x00\x00\x00\x00\x01b.",
        b"\x80\x03cbuiltins\niter\ncbuiltins\nrange\n\x8a\t\x00\x00\x00\x00\x00\x00\x00\x00\xfeK\x14K\x02\x87R\x85R\x8a\t\x07\x00\x00\x00\x00\x00\x00\x00\x01b.",
        b"\x80\x04\x95C\x00\x00\x00\x00\x00\x00\x00\x8c\x08builtins\x8c\x04iter\x93\x8c\x08builtins\x8c\x05range\x93\x8a\t\x00\x00\x00\x00\x00\x00\x00\x00\xfeK\x14K\x02\x87R\x85R\x8a\t\x07\x00\x00\x00\x00\x00\x00\x00\x01b.",
    ];
    for payload in payloads {
        exc::clear();
        let decoded = call("pickle", "loads", &[value::bytes_new(payload.to_vec())]);
        assert!(!exc::pending(), "loads {payload:?}: {}", message());
        assert!(
            value::as_iter(decoded).is_some(),
            "not an iterator: {}",
            value::type_name(decoded)
        );
        // Drain with `next` (not `list`) so the huge range's length hint is
        // never used for a preallocation; three members must come out.
        let roots = heap::root_values(&[decoded]);
        let mut items: Vec<i64> = Vec::new();
        let mut item = NONE;
        while crate::iter::iter_next(decoded, &mut item) == 1 {
            items.push(item);
        }
        heap::release_roots(roots);
        assert!(!exc::pending(), "next {payload:?}: {}", message());
        assert_eq!(items, vec![int(14), int(16), int(18)], "{payload:?}");
    }
=======
#[test]
fn pickle_buffer_missing_argument_raises_at_runtime() {
    exc::init();
    assert_eq!(call("pickle", "PickleBuffer", &[]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "PickleBuffer() takes exactly 1 positional argument (0 given)"
    );
    exc::clear();

    // The one-argument form still wraps a bytes-like object.
    let source = value::bytes_new(b"payload".to_vec());
    let wrapper = call("pickle", "PickleBuffer", &[source]);
    assert!(value::as_instance(wrapper).is_some());
    assert!(!exc::pending());

    // The spec admits the empty call so the runtime guard owns the error.
    let spec = hydro_ir::stdlib::function("pickle", "PickleBuffer").expect("PickleBuffer spec");
    assert_eq!((spec.min_args, spec.max_args), (0, 1));
>>>>>>> main
}
