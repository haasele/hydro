use super::*;
use crate::modules::helpers::test_support::*;

#[test]
fn io_reader_and_writer_are_cached_abc_classes() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    for (name, method) in [("Reader", "read"), ("Writer", "write")] {
        let class_value = get("io", name);
        assert_eq!(class_value, get("io", name), "{name} identity");
        let class = value::as_class(class_value).unwrap_or_else(|| panic!("{name} class"));
        assert_eq!(class.name, name);
        assert_eq!(
            value::as_class(class.base).map(|base| base.name.as_str()),
            Some("ABC")
        );
        assert!(
            value::class_lookup(class_value, method).is_some(),
            "{name}.{method}"
        );
        assert!(
            value::class_lookup(class_value, "__subclasshook__").is_some(),
            "{name}.__subclasshook__"
        );
    }
    assert!(!exc::pending());
}

#[test]
fn io_private_aliases_share_the_cached_classes() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    for (private, public) in [
        ("_IOBase", "IOBase"),
        ("_RawIOBase", "RawIOBase"),
        ("_TextIOBase", "TextIOBase"),
        ("_BufferedIOBase", "BufferedIOBase"),
        ("_BytesIO", "BytesIO"),
        ("_StringIO", "StringIO"),
    ] {
        assert_eq!(get("_io", private), get("io", public), "{private}");
        assert!(value::as_class(get("_io", private)).is_some(), "{private}");
    }
    assert!(!exc::pending());
}

#[test]
fn incremental_newline_decoder_translates_like_cpython() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    // The class is a real module attribute, shared by `io` and `_io`.
    let class = get("io", "IncrementalNewlineDecoder");
    assert!(value::as_class(class).is_some());
    assert_eq!(class, get("_io", "IncrementalNewlineDecoder"));
    let method = |name: &str| match value::class_lookup(class, name) {
        Some(value::ClassEntry::Method(_, function))
        | Some(value::ClassEntry::Attr(function)) => function,
        None => panic!("missing {name} method"),
    };
    let decode = method("decode");
    let getstate = method("getstate");
    let setstate = method("setstate");
    let reset = method("reset");
    let decode = |decoder: i64, text: i64, final_input: i64| {
        call_value(decode, &[decoder, text, final_input])
    };

    // `doctest`'s exact use: decoder=None, translate=True, final=True.
    let decoder = call("io", "IncrementalNewlineDecoder", &[NONE, TRUE]);
    assert!(value::as_instance(decoder).is_some());
    assert_eq!(
        value::as_str(decode(decoder, string("a\r\nb\rc\n"), TRUE)),
        Some("a\nb\nc\n")
    );
    let observed: Vec<String> =
        value::as_tuple(value::instance_attr(decoder, "newlines").expect("newlines attribute"))
            .expect("newlines tuple")
            .iter()
            .map(|name| value::as_str(*name).expect("newline name").to_string())
            .collect();
    assert_eq!(
        observed,
        vec!["\r".to_string(), "\n".to_string(), "\r\n".to_string()]
    );

    // A trailing `\r` is held until the next chunk (or the final call), so
    // a split `\r\n` becomes one newline rather than two.
    let split = call("io", "IncrementalNewlineDecoder", &[NONE, TRUE]);
    assert_eq!(
        value::as_str(decode(split, string("a\r"), FALSE)),
        Some("a")
    );
    assert_eq!(
        value::as_str(decode(split, string("\nb"), TRUE)),
        Some("\nb")
    );

    // `translate=False` preserves the line endings but still joins a
    // split `\r\n` into a single `\r\n` (it is one newline, not two).
    let raw = call("io", "IncrementalNewlineDecoder", &[NONE, FALSE]);
    assert_eq!(value::as_str(decode(raw, string("a\r"), FALSE)), Some("a"));
    assert_eq!(
        value::as_str(decode(raw, string("\nb\r\nc"), TRUE)),
        Some("\r\nb\r\nc")
    );

    // State round-trips through `getstate`/`setstate`; `reset` clears the
    // pending text and the observed newline kinds.
    let state = call_value(getstate, &[split]);
    assert!(value::as_tuple(state).is_some());
    assert_eq!(call_value(setstate, &[split, state]), NONE);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(call_value(reset, &[split]), NONE);
    assert_eq!(value::instance_attr(split, "newlines"), Some(NONE));
    assert!(!exc::pending(), "{}", message());
}

#[test]
fn text_io_wrapper_reads_and_writes_file_objects() {
    exc::init();
    let dir = temp_root("textio");
    let path = dir.join("data.txt");
    std::fs::write(&path, b"hello\nworld\n").unwrap();
    let path_text = path.to_string_lossy().into_owned();

    let file = call("io", "open", &[string(&path_text), string("rb")]);
    assert!(!exc::pending());
    let wrapper = call("io", "TextIOWrapper", &[file]);
    assert!(!exc::pending());
    // The wrapper is an instance of the native `io.TextIOWrapper` class:
    // `type(wrapper)` is that class and its `__name__` is what the runtime
    // reports on the resolving paths. `value::type_name` is the static
    // fallback (it answers "instance" for every class instance by design).
    let wrapper_class = value::type_class(wrapper);
    assert_eq!(
        value::class_display_name(wrapper_class),
        Some("TextIOWrapper")
    );
    assert_eq!(
        wrapper_class,
        get("io", "TextIOWrapper"),
        "type(wrapper) must be the module's TextIOWrapper class"
    );
    assert_eq!(attribute(wrapper, "__class__"), wrapper_class);
    assert_eq!(
        value::as_str(attribute(wrapper_class, "__name__")),
        Some("TextIOWrapper")
    );
    assert_eq!(value::type_name_of(wrapper), "TextIOWrapper");
    assert_eq!(value::as_str(attribute(wrapper, "encoding")), Some("utf-8"));
    assert_eq!(
        value::as_str(attribute(wrapper, "name")),
        Some(path_text.as_str())
    );
    assert_eq!(value::as_str(attribute(wrapper, "mode")), Some("rb"));
    assert_eq!(value::as_str(attribute(wrapper, "errors")), Some("strict"));
    assert_eq!(attribute(wrapper, "closed"), FALSE);
    assert_eq!(attribute(wrapper, "line_buffering"), FALSE);
    assert_eq!(attribute(wrapper, "write_through"), FALSE);

    let line = method(wrapper, "readline", &[]);
    assert_eq!(value::as_str(line), Some("hello\n"));
    assert_eq!(value::as_str(attribute(wrapper, "newlines")), Some("\n"));
    let rest = method(wrapper, "read", &[]);
    assert_eq!(value::as_str(rest), Some("world\n"));
    let eof = method(wrapper, "readline", &[]);
    assert_eq!(value::as_str(eof), Some(""));
    method(wrapper, "close", &[]);
    assert_eq!(attribute(wrapper, "closed"), TRUE);

    // Writes go to the wrapped binary file, with the text layer encoding.
    let out = dir.join("out.txt");
    let out_text = out.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&out_text), string("wb")]);
    assert!(!exc::pending());
    let wrapper = call("io", "TextIOWrapper", &[file]);
    assert!(!exc::pending());
    let written = method(wrapper, "write", &[string("a\nb")]);
    assert_eq!(as_int(written), 3);
    method(wrapper, "flush", &[]);
    method(wrapper, "close", &[]);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "a\nb");
}

#[test]
fn io_binary_classes_are_real_and_isinstance_follows_stream_state() {
    exc::init();
    let io_base = get("io", "IOBase");
    let raw_base = get("io", "RawIOBase");
    let text_base = get("io", "TextIOBase");
    let buffered_base = get("io", "BufferedIOBase");
    let text_class = get("io", "TextIOWrapper");
    let fileio_class = get("io", "FileIO");
    let buffered_reader = get("io", "BufferedReader");
    let buffered_writer = get("io", "BufferedWriter");
    for class in [
        io_base,
        raw_base,
        text_base,
        buffered_base,
        text_class,
        fileio_class,
        buffered_reader,
        buffered_writer,
    ] {
        assert!(value::as_class(class).is_some(), "io class value");
    }
    // Class identity is stable across lookups.
    assert_eq!(get("io", "IOBase"), io_base);
    assert_eq!(get("io", "BufferedReader"), buffered_reader);
    assert_eq!(crate::builtins::issubclass(raw_base, io_base), TRUE);
    assert_eq!(crate::builtins::issubclass(text_base, io_base), TRUE);
    assert_eq!(crate::builtins::issubclass(buffered_base, io_base), TRUE);
    assert_eq!(
        crate::builtins::issubclass(buffered_reader, buffered_base),
        TRUE
    );
    assert_eq!(
        crate::builtins::issubclass(buffered_writer, buffered_base),
        TRUE
    );
    assert_eq!(crate::builtins::issubclass(fileio_class, raw_base), TRUE);
    assert_eq!(crate::builtins::issubclass(fileio_class, io_base), TRUE);
    assert_eq!(crate::builtins::issubclass(text_class, text_base), TRUE);
    assert_eq!(crate::builtins::issubclass(text_base, buffered_base), FALSE);

    let dir = temp_root("io-classes");
    let input_path = dir.join("input.bin");
    std::fs::write(&input_path, b"abc").unwrap();
    let input_name = input_path.to_string_lossy().into_owned();

    // Binary read mode is a BufferedReader.
    let reader = call("io", "open", &[string(&input_name), string("rb")]);
    assert!(!exc::pending());
    assert_eq!(value::type_class(reader), buffered_reader);
    assert_eq!(value::type_name_of(reader), "BufferedReader");
    assert_eq!(crate::builtins::isinstance(reader, buffered_reader), TRUE);
    assert_eq!(crate::builtins::isinstance(reader, buffered_base), TRUE);
    assert_eq!(crate::builtins::isinstance(reader, io_base), TRUE);
    assert_eq!(crate::builtins::isinstance(reader, text_class), FALSE);
    assert_eq!(crate::builtins::isinstance(reader, buffered_writer), FALSE);
    method(reader, "close", &[]);

    // Text mode maps to TextIOWrapper, not to a buffered binary stream.
    let text = call("io", "open", &[string(&input_name), string("r")]);
    assert_eq!(value::type_class(text), text_class);
    assert_eq!(value::type_name_of(text), "TextIOWrapper");
    assert_eq!(crate::builtins::isinstance(text, text_base), TRUE);
    assert_eq!(crate::builtins::isinstance(text, io_base), TRUE);
    assert_eq!(crate::builtins::isinstance(text, buffered_reader), FALSE);
    method(text, "close", &[]);

    // Binary write mode is a BufferedWriter.
    let output_path = dir.join("output.bin");
    let output_name = output_path.to_string_lossy().into_owned();
    let writer = call("io", "open", &[string(&output_name), string("wb")]);
    assert_eq!(value::type_class(writer), buffered_writer);
    assert_eq!(crate::builtins::isinstance(writer, buffered_base), TRUE);
    assert_eq!(crate::builtins::isinstance(writer, buffered_reader), FALSE);
    method(writer, "close", &[]);

    // `io.FileIO` opens a raw binary stream even when the mode omits `b`.
    let raw = call("io", "FileIO", &[string(&input_name)]);
    assert!(!exc::pending());
    assert!(value::as_file(raw).expect("file value").binary());
    assert_eq!(value::type_class(raw), fileio_class);
    assert_eq!(value::type_name_of(raw), "FileIO");
    assert_eq!(crate::builtins::isinstance(raw, fileio_class), TRUE);
    assert_eq!(crate::builtins::isinstance(raw, raw_base), TRUE);
    assert_eq!(crate::builtins::isinstance(raw, io_base), TRUE);
    assert_eq!(crate::builtins::isinstance(raw, buffered_reader), FALSE);
    let data = method(raw, "read", &[]);
    assert_eq!(value::as_bytes(data), Some(&b"abc"[..]));
    method(raw, "close", &[]);

    // Wrapping a raw stream creates a second view with the buffered class
    // while both share the stream state.
    let raw = call("io", "FileIO", &[string(&input_name)]);
    let wrapped = call("io", "BufferedReader", &[raw]);
    assert_ne!(wrapped, raw);
    assert_eq!(value::type_class(raw), fileio_class);
    assert_eq!(value::type_class(wrapped), buffered_reader);
    assert_eq!(crate::builtins::isinstance(raw, fileio_class), TRUE);
    assert_eq!(crate::builtins::isinstance(raw, buffered_reader), FALSE);
    assert_eq!(crate::builtins::isinstance(wrapped, buffered_reader), TRUE);
    let data = method(wrapped, "read", &[]);
    assert_eq!(value::as_bytes(data), Some(&b"abc"[..]));
    method(wrapped, "close", &[]);
    // Both views observe the same body, so closing one closes the other.
    assert_eq!(attribute(raw, "closed"), TRUE);

    // A read-only raw stream cannot become a writer.
    exc::init();
    let raw = call("io", "FileIO", &[string(&input_name)]);
    assert_eq!(call("io", "BufferedWriter", &[raw]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "underlying stream is not writable");
    method(raw, "close", &[]);

    // `FileIO` rejects text mode spellings and closefd=False paths.
    exc::init();
    assert_eq!(
        call("io", "FileIO", &[string(&input_name), string("rt")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "invalid mode: 'rt'");
    exc::init();
    assert_eq!(
        call("io", "FileIO", &[string(&input_name), string("r"), FALSE]),
        NONE
    );
    assert_eq!(message(), "Cannot use closefd=False with file name");
    exc::init();

    // The in-memory streams join the same hierarchy.
    let string_io = call("io", "StringIO", &[]);
    assert_eq!(crate::builtins::isinstance(string_io, text_base), TRUE);
    assert_eq!(crate::builtins::isinstance(string_io, io_base), TRUE);
    assert_eq!(crate::builtins::isinstance(string_io, text_class), FALSE);
    let bytes_io = call("io", "BytesIO", &[]);
    assert_eq!(crate::builtins::isinstance(bytes_io, buffered_base), TRUE);
    assert_eq!(crate::builtins::isinstance(bytes_io, io_base), TRUE);
}

#[test]
fn io_open_keyword_binding_places_encoding_after_buffering() {
    exc::init();
    let root = temp_root("io-keywords");
    let input = root.join("input.txt");
    std::fs::write(&input, "héllo").expect("write fixture");
    let input_text = input.to_string_lossy().into_owned();
    let file = call_kw(
        "io",
        "open",
        &[string(&input_text)],
        &[("encoding", string("utf-8"))],
    );
    assert!(value::as_file(file).is_some());
    let text = method(file, "read", &[]);
    assert_eq!(value::as_str(text), Some("héllo"));
    method(file, "close", &[]);

    let output = root.join("output.txt");
    let output_text = output.to_string_lossy().into_owned();
    let file = call_kw(
        "io",
        "open",
        &[string(&output_text)],
        &[("mode", string("w")), ("encoding", string("utf-8"))],
    );
    method(file, "write", &[string("wörld")]);
    method(file, "close", &[]);
    assert_eq!(
        std::fs::read_to_string(&output).expect("written file"),
        "wörld"
    );

    // Binary mode rejects a text-only keyword even after keyword binding.
    let result = call_kw(
        "io",
        "open",
        &[string(&output_text), string("rb")],
        &[("encoding", string("utf-8"))],
    );
    assert_eq!(result, NONE);
    assert!(message().contains("binary mode doesn't take an encoding argument"));
}


#[test]
fn textio_writelines_consumes_user_iterables() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();

    // `Whatever.__iter__` returns another iterator object, CPython's
    // `test_iter` writelines shape; the runner materialises any iterable.
    extern "C" fn lines_iter(argv: *const i64) -> i64 {
        // SAFETY: a `MethodKind::Normal` method receives the receiver first.
        let receiver = unsafe { *argv };
        let lines = value::instance_attr(receiver, "lines").unwrap_or(NONE);
        crate::iter::iter_of(lines)
    }
    let iter_function =
        value::function_new(lines_iter as *const () as usize, 1, "__iter__".to_string());
    let roots = crate::heap::root_values(std::slice::from_ref(&iter_function));
    let class = value::class_new(
        "LinesHolder".to_string(),
        NONE,
        vec![("__iter__".to_string(), iter_function)],
    );
    crate::heap::release_roots(roots);
    let holder = value::instance_new(class);
    let lines = value::list_new(vec![string("a\n"), string("b\n"), string("c\n")]);
    value::instance_setattr(holder, "lines".to_string(), lines);

    let buffer = call("io", "BytesIO", &[]);
    let writer = call("io", "TextIOWrapper", &[buffer]);
    assert_eq!(method(writer, "writelines", &[holder]), NONE);
    assert!(!exc::pending());
    assert_eq!(
        value::as_bytes(method(buffer, "getvalue", &[])),
        Some(&b"a\nb\nc\n"[..])
    );

    // Per-item type checks keep the `write()` diagnostic.
    let bad = value::list_new(vec![value::encode_int(1).unwrap()]);
    method(writer, "writelines", &[bad]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "write() argument must be str, not int");
    exc::clear();

    // A non-iterable argument propagates `iter()`'s own TypeError.
    method(writer, "writelines", &[NONE]);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert!(message().contains("object is not iterable"));
    exc::clear();
}
