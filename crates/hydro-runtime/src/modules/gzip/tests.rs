//! Unit tests for the native `gzip` module.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::modules::helpers::test_support::{
    attribute, call as module_call, call_value, get, int, method, string, temp_root,
};

fn bytes(data: &[u8]) -> i64 {
    value::bytes_new(data.to_vec())
}

fn data(item: i64) -> Vec<u8> {
    value::as_bytes(item).expect("bytes result").to_vec()
}

/// Calls a value with keyword arguments through the value keyword ABI.
fn call_value_kw(function: i64, args: &[i64], keywords: &[(&str, i64)]) -> i64 {
    let mut words: Vec<i64> = Vec::with_capacity(keywords.len() * 2);
    for (name, item) in keywords {
        words.push(string(name));
        words.push(*item);
    }
    crate::core::builtins::call_kw(
        function,
        args.len(),
        args.as_ptr(),
        keywords.len(),
        words.as_ptr(),
    )
}

#[test]
fn gzip_file_is_a_class_value() {
    exc::init();
    // Attribute access materialises the class, not a constructor function:
    // CPython's `xmlrpc/client.py` needs a class object for
    // `class GzipDecodedResponse(gzip.GzipFile if gzip else object)`.
    let class = get("gzip", "GzipFile");
    assert!(!exc::pending());
    assert_eq!(constant("GzipFile"), Some(class));
    assert_eq!(class, gzip_file_class(), "the class value is cached");
    assert!(value::as_function(class).is_none(), "not a plain function");
    assert_eq!(
        value::as_class(class).map(|state| state.name.as_str()),
        Some("GzipFile")
    );
    // The initializer the class call runs is a real `__init__`, not the
    // inherited `object.__init__` (which would reject every argument).
    assert!(matches!(
        value::class_lookup(class, "__init__"),
        Some(value::ClassEntry::Method(_, init)) if !value::is_object_init(init)
    ));
    assert!(value::class_lookup(class, "read").is_some());
    assert!(value::class_lookup(class, "write").is_some());

    // The reported failure: the value is usable as a base class.
    let derived = value::class_new("GzipDecodedResponse".to_string(), class, Vec::new());
    assert!(!exc::pending());
    assert_eq!(
        value::class_mro(derived),
        vec![derived, class, value::object_class()]
    );
    assert!(value::is_subclass_of(derived, class));

    // The spec declares a class constant instead of a constructor function.
    assert!(hydro_ir::stdlib::function("gzip", "GzipFile").is_none());
    assert!(hydro_ir::stdlib::constant("gzip", "GzipFile").is_some());
}

#[test]
fn constructing_the_class_reads_and_writes_gzip_data() {
    exc::init();
    let class = get("gzip", "GzipFile");

    // `GzipFile(None, 'wb', 9, BytesIO())`: write mode accumulates the
    // payload and emits one complete member when the file closes.
    let sink = module_call("io", "BytesIO", &[]);
    assert!(!exc::pending());
    let writer = call_value(class, &[NONE, string("wb"), int(9), sink]);
    assert!(!exc::pending());
    let written = method(writer, "write", &[bytes(b"hello gzip")]);
    assert_eq!(value::as_integer(written), Some(10));
    assert_eq!(method(writer, "close", &[]), NONE);
    let compressed = method(sink, "getvalue", &[]);
    assert!(!exc::pending());
    let member = data(compressed);
    assert_eq!(member.get(..2), Some(&[0x1f, 0x8b][..]));

    // The same class over a `BytesIO` holding the member decodes it.
    let source = module_call("io", "BytesIO", &[compressed]);
    let reader = call_value(class, &[NONE, string("rb"), int(9), source]);
    assert!(!exc::pending());
    let plain = method(reader, "read", &[]);
    assert_eq!(data(plain), b"hello gzip".to_vec());
    assert_eq!(method(reader, "close", &[]), NONE);
    assert!(!exc::pending());
}

#[test]
fn the_unbound_init_populates_a_subclass_instance() {
    exc::init();
    let class = get("gzip", "GzipFile");
    let derived = value::class_new("GzipDecodedResponse".to_string(), class, Vec::new());
    assert!(!exc::pending());
    let instance = value::instance_new(derived);
    let payload = module_call("gzip", "compress", &[bytes(b"xmlrpc payload")]);
    assert!(!exc::pending());
    let source = module_call("io", "BytesIO", &[payload]);
    assert!(!exc::pending());

    // `xmlrpc/client.py`'s `GzipDecodedResponse.__init__` calls the base
    // initializer unbound, with the receiver explicit and keyword arguments.
    let init = attribute(class, "__init__");
    assert!(!exc::pending());
    let keywords = [("mode", string("rb")), ("fileobj", source)];
    let result = call_value_kw(init, &[instance], &keywords);
    assert_eq!(result, NONE, "an initializer returns None");
    assert!(!exc::pending());
    let mode = value::instance_attr(instance, "mode");
    assert_eq!(mode.and_then(value::as_str), Some("rb"));
    assert_eq!(value::instance_attr(instance, "fileobj"), Some(source));
    // A supplied fileobj stays owned by the caller.
    assert_eq!(value::instance_attr(instance, "myfileobj"), Some(NONE));

    // The methods inherited from `GzipFile` serve the subclass instance.
    let plain = method(instance, "read", &[]);
    assert_eq!(data(plain), b"xmlrpc payload".to_vec());
    assert_eq!(method(instance, "close", &[]), NONE);
    assert!(!exc::pending());
}

#[test]
fn open_round_trips_a_gzip_member_from_a_path() {
    exc::init();
    let root = temp_root("gzip-open");
    let path = root.join("payload.gz");
    let path_value = string(path.to_str().expect("UTF-8 scratch path"));

    let writer = module_call("gzip", "open", &[path_value, string("wb")]);
    assert!(!exc::pending());
    let written = method(writer, "write", &[bytes(b"member payload")]);
    assert_eq!(value::as_integer(written), Some(14));
    assert_eq!(method(writer, "close", &[]), NONE);
    assert!(!exc::pending());

    let reader = module_call("gzip", "open", &[path_value]);
    assert!(!exc::pending());
    let plain = method(reader, "read", &[]);
    assert_eq!(data(plain), b"member payload".to_vec());
    assert_eq!(method(reader, "close", &[]), NONE);
    assert!(!exc::pending());

    // The file on disk holds a gzip member rather than the raw payload.
    let raw = std::fs::read(&path).expect("read the member");
    assert_eq!(raw.get(..2), Some(&[0x1f, 0x8b][..]));
    std::fs::remove_dir_all(&root).expect("remove the scratch directory");
}
