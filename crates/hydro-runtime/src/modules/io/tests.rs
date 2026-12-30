#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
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
#[cfg(unix)]
fn text_io_wrapper_exposes_the_buffer_stream_surface() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, b"hello\n");
    close_fd(write_end);
    let file = call("io", "open", &[int(i64::from(read_end)), string("rb")]);
    assert!(!exc::pending(), "{}", message());
    let wrapper = call("io", "TextIOWrapper", &[file]);
    assert!(!exc::pending(), "{}", message());

    // `selectors` probes `fileno` through attribute lookup, so it must be a
    // real class method, and the data attributes must be readable.
    let has_attr = |name: &str| crate::core::methods::hasattr(wrapper, name.as_ptr(), name.len());
    for name in [
        "fileno",
        "closed",
        "name",
        "mode",
        "encoding",
        "errors",
        "newlines",
        "line_buffering",
        "write_through",
        "buffer",
    ] {
        assert_eq!(has_attr(name), TRUE, "TextIOWrapper.{name}");
    }
    assert_eq!(as_int(method(wrapper, "fileno", &[])), i64::from(read_end));
    assert_eq!(
        method(wrapper, "fileno", &[]),
        method(file, "fileno", &[]),
        "the wrapper reports the buffer's descriptor"
    );
    assert_eq!(attribute(wrapper, "buffer"), file);
    assert_eq!(attribute(wrapper, "closed"), FALSE);
    assert_eq!(value::as_str(attribute(wrapper, "mode")), Some("rb"));
    assert_eq!(value::as_str(attribute(wrapper, "encoding")), Some("utf-8"));
    assert_eq!(value::as_str(attribute(wrapper, "errors")), Some("strict"));
    assert_eq!(attribute(wrapper, "newlines"), NONE);
    assert_eq!(attribute(wrapper, "line_buffering"), FALSE);
    assert_eq!(attribute(wrapper, "write_through"), FALSE);
    assert!(value::as_str(attribute(wrapper, "name")).is_some());

    // Closing the wrapper marks it closed and rejects `fileno` with the
    // closed-stream message.
    method(wrapper, "close", &[]);
    assert_eq!(attribute(wrapper, "closed"), TRUE);
    assert_eq!(method(wrapper, "fileno", &[]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "I/O operation on closed file.");
    exc::init();

    // A path-read stream keeps a live descriptor behind its snapshot content,
    // so `fileno` (and `fstat`, `select`, `os.path.sameopenfile`) works;
    // closing the wrapper closes that descriptor.
    let dir = temp_root("textio-fileno");
    let path = dir.join("snapshot.bin");
    std::fs::write(&path, b"abc").unwrap();
    let path_text = path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&path_text), string("rb")]);
    assert!(!exc::pending(), "{}", message());
    let wrapper = call("io", "TextIOWrapper", &[file]);
    let fd = method(wrapper, "fileno", &[]);
    assert!(!exc::pending(), "{}", message());
    assert!(
        value::as_integer(fd).is_some_and(|fd| fd >= 0),
        "expected a live descriptor"
    );
    method(wrapper, "close", &[]);
    assert_eq!(method(wrapper, "fileno", &[]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "I/O operation on closed file.");
}

#[test]
fn text_io_wrapper_honors_declared_encodings() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let dir = temp_root("textio-encodings");

    // The C locale's ASCII spelling resolves to the canonical `ascii` codec
    // and reads an ASCII stream. `ANSI_X3.4-1968` is exactly what
    // `locale.getencoding()` returns under LC_ALL=C.
    let ascii_path = dir.join("ascii.txt");
    std::fs::write(&ascii_path, b"hello\n").unwrap();
    let ascii_name = ascii_path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&ascii_name), string("rb")]);
    let wrapper = call(
        "io",
        "TextIOWrapper",
        &[file, string("ANSI_X3.4-1968")],
    );
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_str(attribute(wrapper, "encoding")),
        Some("ascii"),
        ".encoding reports the canonical codec name"
    );
    assert_eq!(value::as_str(method(wrapper, "read", &[])), Some("hello\n"));
    method(wrapper, "close", &[]);
    assert!(!exc::pending(), "{}", message());

    // ASCII writes round-trip through a binary buffer.
    let sink = call("io", "BytesIO", &[]);
    let wrapper = call("io", "TextIOWrapper", &[sink, string("ascii")]);
    assert_eq!(as_int(method(wrapper, "write", &[string("hi\n")])), 3);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_bytes(method(sink, "getvalue", &[])),
        Some(&b"hi\n"[..])
    );

    // Latin-1 maps byte 0xE9 to 'é' on read and back on write.
    let latin_path = dir.join("latin1.txt");
    std::fs::write(&latin_path, [0xE9u8]).unwrap();
    let latin_name = latin_path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&latin_name), string("rb")]);
    let wrapper = call("io", "TextIOWrapper", &[file, string("ISO-8859-1")]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_str(attribute(wrapper, "encoding")),
        Some("latin-1")
    );
    assert_eq!(value::as_str(method(wrapper, "read", &[])), Some("é"));
    method(wrapper, "close", &[]);

    let sink = call("io", "BytesIO", &[]);
    let wrapper = call("io", "TextIOWrapper", &[sink, string("latin-1")]);
    assert_eq!(as_int(method(wrapper, "write", &[string("é")])), 1);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_bytes(method(sink, "getvalue", &[])),
        Some(&[0xE9u8][..])
    );

    // UTF-8 aliases still resolve to the canonical name and unchanged bytes.
    let utf8_path = dir.join("utf8.txt");
    std::fs::write(&utf8_path, "héllo".as_bytes()).unwrap();
    let utf8_name = utf8_path.to_string_lossy().into_owned();
    let file = call("io", "open", &[string(&utf8_name), string("rb")]);
    let wrapper = call("io", "TextIOWrapper", &[file, string("UTF8")]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(value::as_str(attribute(wrapper, "encoding")), Some("utf-8"));
    assert_eq!(value::as_str(method(wrapper, "read", &[])), Some("héllo"));
    method(wrapper, "close", &[]);

    // Unknown names raise LookupError, matching CPython's wording.
    exc::init();
    let sink = call("io", "BytesIO", &[]);
    assert_eq!(
        call("io", "TextIOWrapper", &[sink, string("no-such-codec")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), LOOKUP_ERROR as i64);
    assert_eq!(message(), "unknown encoding: 'no-such-codec'");
    exc::init();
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
fn buffered_random_bytesio_round_trips_binary_data() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let class = get("io", "BufferedRandom");
    assert!(value::as_class(class).is_some());
    assert_eq!(class, get("_io", "BufferedRandom"));
    let raw = call("io", "BytesIO", &[]);
    let file = call_kw(
        "io",
        "BufferedRandom",
        &[raw],
        &[("buffer_size", int(16))],
    );
    assert!(!exc::pending(), "{}", message());
    assert_eq!(value::type_class(file), class);
    assert_eq!(value::type_name_of(file), "BufferedRandom");
    assert_eq!(crate::builtins::isinstance(file, class), TRUE);
    assert_eq!(
        crate::builtins::isinstance(file, get("io", "BufferedIOBase")),
        TRUE
    );
    assert_eq!(
        crate::builtins::isinstance(file, get("io", "BytesIO")),
        FALSE
    );
    assert_eq!(
        as_int(method(file, "write", &[value::bytes_new(b"abc".to_vec())])),
        3
    );
    assert_eq!(as_int(method(file, "tell", &[])), 3);
    assert_eq!(as_int(method(file, "seek", &[int(0)])), 0);
    assert_eq!(
        value::as_bytes(method(file, "read", &[])),
        Some(&b"abc"[..])
    );
    method(file, "seek", &[int(0)]);
    assert_eq!(
        value::as_bytes(method(file, "readline", &[])),
        Some(&b"abc"[..])
    );
    // `truncate()` defaults to the current position and never extends.
    method(file, "seek", &[int(1)]);
    assert_eq!(as_int(method(file, "truncate", &[])), 1);
    assert_eq!(as_int(method(file, "tell", &[])), 1);
    method(file, "seek", &[int(0)]);
    assert_eq!(value::as_bytes(method(file, "read", &[])), Some(&b"a"[..]));
    method(file, "flush", &[]);
    method(file, "close", &[]);
    assert_eq!(attribute(file, "closed"), TRUE);
    assert_eq!(attribute(raw, "closed"), TRUE);
}

#[test]
fn buffered_random_wraps_a_read_write_file_object() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let dir = temp_root("io-buffered-random");
    let path = dir.join("rw.bin");
    std::fs::write(&path, b"abcdef").unwrap();
    let name = path.to_string_lossy().into_owned();

    let raw = call("io", "open", &[string(&name), string("r+b")]);
    assert!(!exc::pending(), "{}", message());
    let file = call("io", "BufferedRandom", &[raw]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(value::type_name_of(file), "BufferedRandom");
    assert_eq!(value::type_class(file), get("io", "BufferedRandom"));
    assert_eq!(
        value::as_file(file).expect("file value").class(),
        value::FileClass::BufferedRandom
    );
    assert_eq!(
        as_int(method(file, "write", &[value::bytes_new(b"XY".to_vec())])),
        2
    );
    method(file, "seek", &[int(0)]);
    assert_eq!(
        value::as_bytes(method(file, "read", &[])),
        Some(&b"XYcdef"[..])
    );
    // Both views share the body, so closing one closes the other.
    method(file, "close", &[]);
    assert_eq!(attribute(raw, "closed"), TRUE);

    // A one-way stream cannot back a reader/writer pair.
    exc::init();
    let raw = call("io", "open", &[string(&name), string("rb")]);
    assert_eq!(call("io", "BufferedRandom", &[raw]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "underlying stream is not writable");
    method(raw, "close", &[]);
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

/// The `StringIO.truncate` method value and its siblings, as an unbound
/// class-member function (the shape `doctest._SpoofOut` calls them through).
fn string_io_member(name: &str) -> i64 {
    match value::class_lookup(get("io", "StringIO"), name) {
        Some(value::ClassEntry::Method(_, function))
        | Some(value::ClassEntry::Attr(function)) => function,
        None => panic!("missing StringIO.{name}"),
    }
}

#[test]
fn string_io_truncate_matches_cpython_semantics() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let stream = call("io", "StringIO", &[string("hello")]);
    assert_eq!(as_int(method(stream, "seek", &[int(2)])), 2);
    // No argument truncates to the current position and keeps it there.
    assert_eq!(as_int(method(stream, "truncate", &[])), 2);
    assert_eq!(value::as_str(method(stream, "getvalue", &[])), Some("he"));
    assert_eq!(as_int(method(stream, "tell", &[])), 2);

    // A size past the buffer is a no-op that returns the requested size;
    // CPython does not extend the string or move the position.
    assert_eq!(as_int(method(stream, "truncate", &[int(8)])), 8);
    assert_eq!(value::as_str(method(stream, "getvalue", &[])), Some("he"));
    assert_eq!(as_int(method(stream, "tell", &[])), 2);

    // Shrinking below the position leaves `tell()` alone (CPython documents
    // "the current file position is unchanged"); the next write pads the gap
    // with NUL characters.
    assert_eq!(as_int(method(stream, "seek", &[int(5)])), 5);
    assert_eq!(as_int(method(stream, "truncate", &[int(1)])), 1);
    assert_eq!(value::as_str(method(stream, "getvalue", &[])), Some("h"));
    assert_eq!(as_int(method(stream, "tell", &[])), 5);
    assert_eq!(as_int(method(stream, "write", &[string("Z")])), 1);
    assert_eq!(
        value::as_str(method(stream, "getvalue", &[])),
        Some("h\u{0}\u{0}\u{0}\u{0}Z")
    );
    assert!(!exc::pending(), "{}", message());
}

#[test]
fn string_io_truncate_rejects_bad_sizes_and_closed_streams() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let stream = call("io", "StringIO", &[string("abc")]);
    assert_eq!(method(stream, "truncate", &[int(-1)]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "Negative size value -1");

    exc::init();
    let stream = call("io", "StringIO", &[string("abc")]);
    assert_eq!(method(stream, "truncate", &[string("x")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "argument should be integer or None, not 'str'");

    exc::init();
    let stream = call("io", "StringIO", &[string("abc")]);
    method(stream, "close", &[]);
    assert_eq!(method(stream, "truncate", &[]), NONE);
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "I/O operation on closed file.");
}

#[test]
fn string_io_members_work_unbound_for_a_spoofout_subclass() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let write = string_io_member("write");
    let getvalue = string_io_member("getvalue");
    let seek = string_io_member("seek");
    let tell = string_io_member("tell");
    let truncate = string_io_member("truncate");
    let flush = string_io_member("flush");
    let stream = call("io", "StringIO", &[]);

    // `doctest._SpoofOut` calls the base implementations unbound, passing the
    // subclass instance explicitly.
    assert_eq!(as_int(call_value(write, &[stream, string("ab")])), 2);
    assert_eq!(as_int(call_value(write, &[stream, string("cd")])), 2);
    assert_eq!(call_value(flush, &[stream]), NONE);
    assert_eq!(as_int(call_value(seek, &[stream, int(1)])), 1);
    assert_eq!(as_int(call_value(truncate, &[stream])), 1);
    assert_eq!(value::as_str(call_value(getvalue, &[stream])), Some("a"));
    assert_eq!(as_int(call_value(tell, &[stream])), 1);

    // `_SpoofOut.truncate(size)` seeks first, then truncates to the position;
    // the doctest runner uses `truncate(0)` to clear captured output.
    assert_eq!(as_int(call_value(seek, &[stream, int(0)])), 0);
    assert_eq!(as_int(call_value(truncate, &[stream, int(0)])), 0);
    assert_eq!(value::as_str(call_value(getvalue, &[stream])), Some(""));

    // The remaining surface the subclass inherits.
    assert_eq!(attribute(stream, "closed"), FALSE);
    for name in ["readable", "writable", "seekable"] {
        assert_eq!(call_value(string_io_member(name), &[stream]), TRUE, "{name}");
    }
    assert_eq!(
        value::as_str(call_value(string_io_member("readline"), &[stream])),
        Some("")
    );
    assert_eq!(
        value::as_str(call_value(string_io_member("read"), &[stream])),
        Some("")
    );

    // An actual subclass instance with no `__init__` (the shape of
    // `doctest._SpoofOut`) resolves the inherited methods through its MRO and
    // keeps the stream state on the instance.
    let class = value::class_new("_SpoofOut".to_string(), get("io", "StringIO"), Vec::new());
    let class_roots = crate::heap::root_values(&[class]);
    let spoof = value::instance_new(class);
    let spoof_roots = crate::heap::root_values(&[spoof]);
    assert_eq!(as_int(call_value(write, &[spoof, string("xy\n")])), 3);
    assert_eq!(as_int(method(spoof, "seek", &[int(0)])), 0);
    assert_eq!(as_int(method(spoof, "truncate", &[int(1)])), 1);
    assert_eq!(value::as_str(method(spoof, "getvalue", &[])), Some("x"));
    assert!(!exc::pending(), "{}", message());
    crate::heap::release_roots(spoof_roots);
    crate::heap::release_roots(class_roots);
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

#[cfg(unix)]
fn pipe_pair() -> (libc::c_int, libc::c_int) {
    let mut fds = [0; 2];
    // SAFETY: `pipe` fills the two-element array of descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    (fds[0], fds[1])
}

/// Closes a raw descriptor, ignoring errors from already-closed fds.
#[cfg(unix)]
fn close_fd(fd: libc::c_int) {
    // SAFETY: the caller owns `fd` and closes it at most once here.
    let _ = unsafe { libc::close(fd) };
}

#[cfg(unix)]
fn fd_is_open(fd: libc::c_int) -> bool {
    // SAFETY: `F_GETFD` only inspects the descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    flags != -1
}

#[cfg(unix)]
fn write_fd(fd: libc::c_int, data: &[u8]) {
    // SAFETY: `data` is a valid buffer and `fd` is a writable descriptor.
    let written = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
    assert_eq!(written, data.len() as libc::ssize_t);
}

#[cfg(unix)]
fn read_fd_bytes(fd: libc::c_int) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 64];
    loop {
        // SAFETY: `buffer` is a valid destination and `fd` is readable.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        assert!(read >= 0, "read failed");
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buffer[..read as usize]);
    }
    out
}

#[test]
#[cfg(unix)]
fn io_open_reads_lines_from_integer_fd() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, b"hello\nworld\n");

    let file = call("io", "open", &[int(i64::from(read_end)), string("rb")]);
    assert!(!exc::pending(), "{}", message());
    // The write end stays open: `readline` must return as soon as the
    // newline is available instead of waiting for end-of-file.
    let line = method(file, "readline", &[]);
    assert_eq!(value::as_bytes(line), Some(&b"hello\n"[..]));
    assert_eq!(as_int(method(file, "fileno", &[])), i64::from(read_end));
    assert_eq!(method(file, "isatty", &[]), FALSE);

    close_fd(write_end);
    let rest = method(file, "read", &[]);
    assert_eq!(value::as_bytes(rest), Some(&b"world\n"[..]));

    // The default `closefd=True` transfers ownership of the descriptor.
    method(file, "close", &[]);
    assert!(!fd_is_open(read_end));
}

#[test]
#[cfg(unix)]
fn text_io_wrapper_readline_stops_at_newline_on_a_live_pipe() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, b"hello\nworld\n");
    let file = call("io", "open", &[int(i64::from(read_end)), string("rb")]);
    let wrapper = call("io", "TextIOWrapper", &[file]);
    assert!(!exc::pending(), "{}", message());
    // The writer stays open: `readline` must return at the newline instead of
    // reading the stream to end (which would deadlock the subprocess tests).
    assert_eq!(
        value::as_str(method(wrapper, "readline", &[])),
        Some("hello\n")
    );
    // A sized read returns exactly the requested characters from the pipe.
    assert_eq!(
        value::as_str(method(wrapper, "read", &[int(5)])),
        Some("world")
    );
    close_fd(write_end);
    assert_eq!(
        value::as_str(method(wrapper, "read", &[])),
        Some("\n"),
        "a full read after the writer closes sees the remaining text"
    );
    method(wrapper, "close", &[]);
}

#[test]
#[cfg(unix)]
fn io_open_writes_through_an_integer_fd() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    let file = call("io", "open", &[int(i64::from(write_end)), string("wb")]);
    assert!(!exc::pending(), "{}", message());
    let written = method(file, "write", &[value::bytes_new(b"hi".to_vec())]);
    assert_eq!(as_int(written), 2);
    method(file, "flush", &[]);
    // Closing the stream closes the write end, so the reader sees EOF after
    // the bytes.
    method(file, "close", &[]);
    assert_eq!(read_fd_bytes(read_end), b"hi");
    close_fd(read_end);
}

#[test]
#[cfg(unix)]
fn binary_file_write_accepts_memoryview() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    let file = call("io", "open", &[int(i64::from(write_end)), string("wb")]);
    assert!(!exc::pending(), "{}", message());
    let view = value::memoryview_abi(value::bytes_new(b"abc".to_vec()));
    assert_eq!(as_int(method(file, "write", &[view])), 3);
    assert!(!exc::pending(), "{}", message());
    method(file, "close", &[]);
    assert_eq!(read_fd_bytes(read_end), b"abc");
    close_fd(read_end);

    // A text argument is rejected with CPython's bytes-like wording.
    let (read_end, write_end) = pipe_pair();
    let file = call("io", "open", &[int(i64::from(write_end)), string("wb")]);
    assert_eq!(method(file, "write", &[string("text")]), NONE);
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(message(), "a bytes-like object is required, not 'str'");
    method(file, "close", &[]);
    close_fd(read_end);
}

#[test]
#[cfg(unix)]
fn io_open_closefd_false_duplicates_the_descriptor() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    close_fd(write_end);
    let file = call_kw(
        "io",
        "open",
        &[int(i64::from(read_end)), string("rb")],
        &[("closefd", FALSE)],
    );
    assert!(!exc::pending(), "{}", message());
    let duplicate = as_int(method(file, "fileno", &[]));
    assert_ne!(duplicate, i64::from(read_end));
    assert_eq!(value::as_bytes(method(file, "read", &[])), Some(&b""[..]));
    method(file, "close", &[]);
    // The caller's descriptor survives the stream's close.
    assert!(fd_is_open(read_end));
    assert!(!fd_is_open(duplicate as libc::c_int));
    close_fd(read_end);
}

#[test]
#[cfg(unix)]
fn io_open_rejects_a_closed_descriptor() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    assert_eq!(call("io", "open", &[int(-1), string("rb")]), NONE);
    assert_eq!(exc::pending_tag(), OS_ERROR as i64);
    assert!(message().contains("Bad file descriptor"), "{}", message());
    let error = exc::pending_value();
    assert_eq!(
        value::as_integer(exc::exception_attr(error, "errno").expect("errno")),
        Some(i64::from(libc::EBADF))
    );
    assert_eq!(
        value::as_str(exc::exception_attr(error, "strerror").expect("strerror")),
        Some("Bad file descriptor")
    );
}

#[test]
#[cfg(unix)]
fn io_open_missing_path_raises_a_structured_os_error() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let dir = temp_root("io-open-missing");
    let path = dir.join("does-not-exist.bin");
    let path_text = path.to_string_lossy().into_owned();
    assert_eq!(
        call("io", "open", &[string(&path_text), string("rb")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), crate::exc::FILE_NOT_FOUND_ERROR as i64);
    let error = exc::pending_value();
    assert_eq!(
        value::as_integer(exc::exception_attr(error, "errno").expect("errno")),
        Some(2)
    );
    assert_eq!(
        value::as_str(exc::exception_attr(error, "strerror").expect("strerror")),
        Some("No such file or directory")
    );
    assert_eq!(
        value::as_str(exc::exception_attr(error, "filename").expect("filename")),
        Some(path_text.as_str())
    );
    assert!(message().contains("[Errno 2]"), "{}", message());
}

#[test]
#[cfg(unix)]
fn io_open_text_mode_decodes_an_integer_fd() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, "héllo\n".as_bytes());
    close_fd(write_end);
    let file = call("io", "open", &[int(i64::from(read_end)), string("r")]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_str(method(file, "readline", &[])),
        Some("héllo\n")
    );
    assert_eq!(value::as_str(method(file, "read", &[])), Some(""));
    method(file, "close", &[]);
}

#[test]
#[cfg(unix)]
fn file_io_readline_works_on_an_integer_fd_without_owning_it() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, b"line\n");
    close_fd(write_end);
    // `test_pty`'s helper: `FileIO(fd, mode='rb', closefd=False).readline()`.
    let file = call(
        "io",
        "FileIO",
        &[int(i64::from(read_end)), string("rb"), FALSE],
    );
    assert!(!exc::pending(), "{}", message());
    assert_eq!(value::type_name_of(file), "FileIO");
    assert_eq!(
        value::as_bytes(method(file, "readline", &[])),
        Some(&b"line\n"[..])
    );
    method(file, "close", &[]);
    assert!(fd_is_open(read_end));
    close_fd(read_end);
}

#[test]
#[cfg(unix)]
fn file_io_closefd_true_closes_an_integer_fd() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    close_fd(write_end);
    let file = call("io", "FileIO", &[int(i64::from(read_end)), string("rb")]);
    assert!(!exc::pending(), "{}", message());
    method(file, "close", &[]);
    assert!(!fd_is_open(read_end));
}

/// `from io import BytesIO`/`StringIO` binds the cached class, so calling that
/// value (rather than the module dispatch) must still honour the initial
/// value through the class `__init__` slot.
#[test]
fn in_memory_class_constructor_honours_initial_value() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();

    let bytes_class = get("io", "BytesIO");
    let initial = value::bytes_new(b"payload".to_vec());
    let args = [initial];
    let bytes_instance = crate::builtins::call(bytes_class, 1, args.as_ptr());
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_bytes(method(bytes_instance, "getvalue", &[])),
        Some(&b"payload"[..])
    );

    let text_class = get("io", "StringIO");
    let initial = string("text");
    let args = [initial];
    let text_instance = crate::builtins::call(text_class, 1, args.as_ptr());
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_str(method(text_instance, "getvalue", &[])),
        Some("text")
    );
}

/// CPython's `bufsize=0` subprocess pipes are raw `io.FileIO` streams so
/// `select()` sees them; `io.open(fd, 'wb', 0)`/`'rb', 0` must report that
/// class while the default buffering keeps the buffered wrappers.
#[test]
#[cfg(unix)]
fn io_open_unbuffered_binary_descriptor_is_raw_file_io() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let fileio_class = get("io", "FileIO");
    let buffered_reader = get("io", "BufferedReader");
    let buffered_writer = get("io", "BufferedWriter");
    let raw_base = get("io", "RawIOBase");
    let buffered_base = get("io", "BufferedIOBase");
    assert_eq!(io_file_class(value::FileClass::FileIO), fileio_class);

    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, b"apple");
    close_fd(write_end);
    let reader = call(
        "io",
        "open",
        &[int(i64::from(read_end)), string("rb"), int(0)],
    );
    assert!(!exc::pending(), "{}", message());
    let file = value::as_file(reader).expect("file value");
    assert!(file.binary());
    assert_eq!(file.class(), value::FileClass::FileIO);
    assert_eq!(value::type_class(reader), fileio_class);
    assert_eq!(value::type_name_of(reader), "FileIO");
    assert_eq!(crate::builtins::isinstance(reader, raw_base), TRUE);
    assert_eq!(crate::builtins::isinstance(reader, buffered_base), FALSE);
    assert_eq!(crate::builtins::isinstance(reader, buffered_reader), FALSE);
    // A raw read is not a buffered read, but still returns the exact bytes.
    assert_eq!(
        value::as_bytes(method(reader, "read", &[int(4)])),
        Some(&b"appl"[..])
    );
    method(reader, "close", &[]);

    let (read_end, write_end) = pipe_pair();
    let writer = call(
        "io",
        "open",
        &[int(i64::from(write_end)), string("wb"), int(0)],
    );
    assert!(!exc::pending(), "{}", message());
    let file = value::as_file(writer).expect("file value");
    assert_eq!(file.class(), value::FileClass::FileIO);
    assert_eq!(value::type_class(writer), fileio_class);
    assert_eq!(crate::builtins::isinstance(writer, raw_base), TRUE);
    assert_eq!(crate::builtins::isinstance(writer, buffered_base), FALSE);
    assert_eq!(crate::builtins::isinstance(writer, buffered_writer), FALSE);
    assert_eq!(
        as_int(method(writer, "write", &[value::bytes_new(b"xyz".to_vec())])),
        3
    );
    method(writer, "close", &[]);
    assert_eq!(read_fd_bytes(read_end), b"xyz");
    close_fd(read_end);

    // Default buffering (`buffering` absent) keeps the buffered classes.
    let (read_end, write_end) = pipe_pair();
    close_fd(write_end);
    let default_reader = call("io", "open", &[int(i64::from(read_end)), string("rb")]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_file(default_reader).expect("file value").class(),
        value::FileClass::BufferedReader
    );
    method(default_reader, "close", &[]);

    let (read_end, write_end) = pipe_pair();
    let default_writer = call("io", "open", &[int(i64::from(write_end)), string("wb")]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_file(default_writer).expect("file value").class(),
        value::FileClass::BufferedWriter
    );
    method(default_writer, "close", &[]);
    close_fd(read_end);

    // Text mode cannot be unbuffered.
    let (read_end, write_end) = pipe_pair();
    exc::init();
    assert_eq!(
        call("io", "open", &[int(i64::from(read_end)), string("r"), int(0)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "can't have unbuffered text I/O");
    close_fd(read_end);
    close_fd(write_end);
    exc::init();
}

/// The path forms share the descriptor rule: `open(path, 'wb', 0)` is a raw
/// `io.FileIO`, while `open(path, 'wb')` stays a `BufferedWriter` and text
/// mode rejects `buffering=0` before touching the file.
#[test]
fn io_open_unbuffered_binary_path_is_raw_file_io() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let dir = temp_root("io-unbuffered-path");
    let input_path = dir.join("input.bin");
    std::fs::write(&input_path, b"abc").unwrap();
    let input_name = input_path.to_string_lossy().into_owned();
    let fileio_class = get("io", "FileIO");
    let raw_base = get("io", "RawIOBase");

    let raw = call(
        "io",
        "open",
        &[string(&input_name), string("rb"), int(0)],
    );
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_file(raw).expect("file value").class(),
        value::FileClass::FileIO
    );
    assert_eq!(value::type_class(raw), fileio_class);
    assert_eq!(crate::builtins::isinstance(raw, raw_base), TRUE);
    assert_eq!(value::as_bytes(method(raw, "read", &[])), Some(&b"abc"[..]));
    method(raw, "close", &[]);

    let output_path = dir.join("output.bin");
    let output_name = output_path.to_string_lossy().into_owned();
    let raw = call(
        "io",
        "open",
        &[string(&output_name), string("wb"), int(0)],
    );
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_file(raw).expect("file value").class(),
        value::FileClass::FileIO
    );
    assert_eq!(crate::builtins::isinstance(raw, raw_base), TRUE);
    method(raw, "write", &[value::bytes_new(b"hi".to_vec())]);
    method(raw, "close", &[]);
    assert_eq!(std::fs::read(&output_path).expect("written file"), b"hi");

    // Omitting `buffering` keeps today's buffered binary class.
    let buffered = call("io", "open", &[string(&input_name), string("rb")]);
    assert_eq!(
        value::as_file(buffered).expect("file value").class(),
        value::FileClass::BufferedReader
    );
    method(buffered, "close", &[]);

    // Text + 0 raises CPython's wording and opens nothing.
    exc::init();
    assert_eq!(
        call("io", "open", &[string(&input_name), string("r"), int(0)]),
        NONE
    );
    assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    assert_eq!(message(), "can't have unbuffered text I/O");

    // Non-integer bufferings keep the existing TypeError wording.
    exc::init();
    assert_eq!(
        call("io", "open", &[string(&input_name), string("rb"), string("x")]),
        NONE
    );
    assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    assert_eq!(
        message(),
        "open() argument 'buffering' must be an integer, not str"
    );
    exc::init();
}

/// A raw `io.FileIO` over a descriptor must not read ahead: bytes past the
/// requested count stay in the kernel, so `select.select()` still reports the
/// descriptor readable (official `test_subprocess.test_select_unbuffered`).
#[test]
#[cfg(unix)]
fn raw_file_io_read_keeps_unread_bytes_in_the_kernel() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, b"apple");
    close_fd(write_end);

    let file = call("io", "FileIO", &[int(i64::from(read_end)), string("rb")]);
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_file(file).expect("file value").class(),
        value::FileClass::FileIO
    );
    // A sized raw read performs one direct read(2) and leaves `e` unread;
    // buffering the whole pipe would hide it from the descriptor.
    assert_eq!(
        value::as_bytes(method(file, "read", &[int(4)])),
        Some(&b"appl"[..])
    );
    assert_eq!(
        value::as_bytes(method(file, "read", &[int(1)])),
        Some(&b"e"[..])
    );
    // The writer is closed, so reading past the end returns empty.
    assert_eq!(
        value::as_bytes(method(file, "read", &[int(1)])),
        Some(&b""[..])
    );
    assert_eq!(value::as_bytes(method(file, "read", &[])), Some(&b""[..]));
    method(file, "close", &[]);
    assert!(!fd_is_open(read_end));
}

/// A raw `readline` fetches one byte at a time, so the rest of the stream is
/// still readable from the descriptor rather than parked in a BufReader.
#[test]
#[cfg(unix)]
fn raw_file_io_readline_leaves_the_next_line_in_the_kernel() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    let (read_end, write_end) = pipe_pair();
    write_fd(write_end, b"one\ntwo\n");
    close_fd(write_end);
    // `closefd=False` keeps the descriptor observable from the test.
    let file = call(
        "io",
        "FileIO",
        &[int(i64::from(read_end)), string("rb"), FALSE],
    );
    assert!(!exc::pending(), "{}", message());
    assert_eq!(
        value::as_bytes(method(file, "readline", &[])),
        Some(&b"one\n"[..])
    );
    // Anything the stream buffered would be lost to the kernel; a direct read
    // on the same descriptor must see the second line.
    assert_eq!(read_fd_bytes(read_end), b"two\n");
    method(file, "close", &[]);
    assert!(fd_is_open(read_end));
    close_fd(read_end);
}

/// `io.open(fd, 'rb', buffering=0)` and `os.fdopen(fd, 'rb', 0)` use the same
/// raw stream as `io.FileIO`, so neither constructor reads ahead.
#[test]
#[cfg(unix)]
fn raw_open_and_fdopen_do_not_read_ahead() {
    let _heap_guard = crate::heap::heap_reset_test_guard();
    exc::init();
    for (module, function) in [("io", "open"), ("os", "fdopen")] {
        exc::init();
        let (read_end, write_end) = pipe_pair();
        write_fd(write_end, b"apple");
        close_fd(write_end);
        let file = call(
            module,
            function,
            &[int(i64::from(read_end)), string("rb"), int(0)],
        );
        assert!(!exc::pending(), "{module}.{function}: {}", message());
        assert_eq!(
            value::as_file(file).expect("file value").class(),
            value::FileClass::FileIO,
            "{module}.{function}"
        );
        assert_eq!(
            value::as_bytes(method(file, "read", &[int(4)])),
            Some(&b"appl"[..]),
            "{module}.{function}"
        );
        // The leftover byte is still in the kernel.
        assert_eq!(
            value::as_bytes(method(file, "read", &[int(1)])),
            Some(&b"e"[..]),
            "{module}.{function}"
        );
        method(file, "close", &[]);
        assert!(!fd_is_open(read_end), "{module}.{function}");
    }
}
