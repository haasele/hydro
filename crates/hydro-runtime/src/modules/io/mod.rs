//! `io`/`_io`: the stream hierarchy and `open`.
//!
//! Hydro's in-memory and file-backed streams are native objects sharing the
//! CPython class names. `io.open` parses CPython 3.14's file options:
//! `buffering` selects buffered, line-buffered, unbuffered or an explicit
//! buffer size for seekable regular files (raw `FileIO` streams and
//! `buffering=0` binary opens stay direct), `encoding` selects the text codec,
//! `errors` selects the codec error handler and `newline` selects universal,
//! untranslated or explicit line-ending translation. Binary mode rejects
//! `encoding`, `newline` and `errors` with `ValueError`, like CPython.

use super::ModuleDef;
use super::*;
mod specs;

use std::sync::atomic::{
    AtomicI64 as MemIoAtomicI64, AtomicU64 as MemIoAtomicU64, Ordering as MemIoOrdering,
};

/// `io.open(file, mode="r", buffering=None, encoding=None, errors=None,
/// newline=None, closefd=True, opener=None)`.
///
/// UTF-8 text mode (`r`, `w`, `a`, `x`, optionally with `t`) and binary mode
/// (the same letters with `b`) are implemented. A keyword call arrives with
/// `None` in every omitted slot (the frontend fills the gaps), so `None` means
/// "use the default" for every optional argument. `buffering`, `encoding`,
/// `errors` and `newline` follow CPython's rules; see
/// [`parse_open_arguments`] and [`OpenArguments::resolve`]. Binary mode rejects
/// `encoding`, `newline` and `errors` with `ValueError`, like CPython.
fn io_unsupported_operation_class() -> i64 {
    let key = "io.UnsupportedOperation";
    if let Some(class) = globals::registry_get(key) {
        return class;
    }
    let base = exc::exception_class(exc::OS_ERROR);
    let class = value::class_new("UnsupportedOperation".to_string(), base, Vec::new());
    globals::registry_set(key, class);
    class
}

fn io_call(function: &str, args: &[i64]) -> i64 {
    if let Some(method) = function.strip_prefix("StringIO.") {
        return string_io_method(method, args);
    }
    if let Some(method) = function.strip_prefix("BytesIO.") {
        return bytes_io_method(method, args);
    }
    if let Some(method) = function.strip_prefix("BufferedRandom.") {
        return buffered_random_method(method, args);
    }
    if let Some(method) = function.strip_prefix("BufferedRWPair.") {
        return buffered_rw_pair_method(method, args);
    }
    if let Some(method) = function.strip_prefix("TextIOWrapper.") {
        return text_io_wrapper_method(method, args);
    }
    if let Some(method) = function.strip_prefix("IncrementalNewlineDecoder.") {
        return incremental_newline_decoder_method(method, args);
    }
    if let Some(method) = function.strip_prefix("IOBase.") {
        return io_base_method(method, args);
    }
    match function {
        "open" => io_open(args),
        "StringIO" => string_io_new(args),
        "BytesIO" => bytes_io_new(args),
        "TextIOWrapper" => text_io_wrapper_new(args),
        "IncrementalNewlineDecoder" => incremental_newline_decoder_new(args),
        "FileIO" => file_io_new(args),
        "BufferedReader" => buffered_reader_new(args),
        "BufferedWriter" => buffered_writer_new(args),
        "BufferedRandom" => buffered_random_new(args),
        "BufferedRWPair" => buffered_rw_pair_new(args),
        "text_encoding" => io_text_encoding(args),
        "open_code" => io_open_code(args),
        "IOBase.__enter__" => io_base_enter(args),
        "IOBase.__exit__" => io_base_exit(args),
        "IOBase.close" => io_base_close(args),
        "IOBase.closed" => io_base_closed(args),
        "IOBase.readlines" => io_base_readlines(args),
        _ => missing_attribute("io", function),
    }
}

/// Keyword-aware `io` dispatch.
///
/// `io.open`'s declared parameters are bound into positional slots by the ABI
/// binder (with `None` padding for omitted ones), so normally no keyword name
/// reaches this point. A name that remains is either a duplicate of a
/// positional parameter or unknown; both are rejected the way CPython's
/// argument clinic does.
fn io_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some((name, _)) = keywords.first() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("{function}() got an unexpected keyword argument '{name}'"),
        );
    }
    io_call(function, args)
}

/// Constructs an `io` class value called as a factory.
///
/// `io.FileIO`, `io.StringIO`, ... are exposed as cached class objects (their
/// identity drives `isinstance` and `type()`), so a call through a stored
/// class value (`self.FileIO = io.FileIO; self.FileIO(path, 'w+b')`) never
/// reaches the module-level constructor. Route it back to the matching
/// `*_new` factory, binding declared keyword parameters into positional slots
/// exactly like the frontend does for a static `io.FileIO(...)` call. Returns
/// `None` for any other class so the ordinary class-call path runs (including
/// user subclasses of these classes).
pub(crate) fn io_instantiate(
    class: i64,
    args: &[i64],
    keywords: &[(String, i64)],
) -> Option<i64> {
    let (function, params): (&str, &[&str]) = if class == io_file_class(value::FileClass::FileIO)
    {
        ("FileIO", &["file", "mode", "closefd", "opener"])
    } else if class == io_file_class(value::FileClass::BufferedReader) {
        ("BufferedReader", &["raw", "buffer_size"])
    } else if class == io_file_class(value::FileClass::BufferedWriter) {
        ("BufferedWriter", &["raw", "buffer_size"])
    } else if class == io_file_class(value::FileClass::BufferedRandom) {
        ("BufferedRandom", &["raw", "buffer_size"])
    } else if class == buffered_rw_pair_class() {
        ("BufferedRWPair", &["reader", "writer", "buffer_size"])
    } else if class == string_io_class() {
        ("StringIO", &["initial_value", "newline"])
    } else if class == bytes_io_class() {
        ("BytesIO", &["initial_value"])
    } else if class == text_io_wrapper_class() {
        (
            "TextIOWrapper",
            &[
                "buffer",
                "encoding",
                "errors",
                "newline",
                "line_buffering",
                "write_through",
            ],
        )
    } else if class == incremental_newline_decoder_class() {
        ("IncrementalNewlineDecoder", &["decoder", "translate", "errors"])
    } else {
        return None;
    };
    let mut positional = args.to_vec();
    for (name, value) in keywords {
        let Some(slot) = params.iter().position(|param| param == name) else {
            return Some(exc::raise_with_message(
                TYPE_ERROR,
                &format!("{function}() got an unexpected keyword argument '{name}'"),
            ));
        };
        if slot < positional.len() {
            return Some(exc::raise_with_message(
                TYPE_ERROR,
                &format!("{function}() got multiple values for argument '{name}'"),
            ));
        }
        while positional.len() < slot {
            positional.push(NONE);
        }
        positional.push(*value);
    }
    Some(io_call(function, &positional))
}

/// `io.__all__`: the names this runtime's `io` module actually resolves.
fn io_all_list() -> i64 {
    if let Some(cached) = globals::registry_get("io.__all__") {
        return cached;
    }
    let names = [
        "open",
        "open_code",
        "text_encoding",
        "DEFAULT_BUFFER_SIZE",
        "BytesIO",
        "StringIO",
        "BufferedIOBase",
        "BufferedWriter",
        "BufferedReader",
        "BufferedRandom",
        "BufferedRWPair",
        "FileIO",
        "IncrementalNewlineDecoder",
        "IOBase",
        "RawIOBase",
        "TextIOBase",
        "TextIOWrapper",
        "Reader",
        "Writer",
        "SEEK_SET",
        "SEEK_CUR",
        "SEEK_END",
    ];
    let mut values = Vec::with_capacity(names.len());
    let mut roots = Vec::with_capacity(names.len());
    for name in names {
        // Every listed name is one the module really resolves; a failure means
        // a runtime arm is missing, so propagate it rather than advertising a
        // name that would raise on access.
        let resolved = module_get_default_named("io", name);
        if exc::pending() {
            for root in roots.into_iter().rev() {
                heap::release_roots(root);
            }
            return NONE;
        }
        // `__all__` is a list of names, not the resolved objects. Resolve
        // each name first so a missing implementation is still reported
        // instead of advertising a name that would fail on access.
        let _ = resolved;
        let item = value::str_alloc(name.to_string());
        roots.push(heap::root_values(&[item]));
        values.push(item);
    }
    let list = value::list_new(values);
    globals::registry_set("io.__all__", list);
    for root in roots.into_iter().rev() {
        heap::release_roots(root);
    }
    list
}

/// `io.text_encoding(encoding, stacklevel=2)`: returns `encoding` unchanged or
/// `"locale"` for `None`. Hydro's `sys.flags.warn_default_encoding` is 0, so no
/// `EncodingWarning` is emitted (and `stacklevel` is accepted and ignored).
fn io_text_encoding(args: &[i64]) -> i64 {
    let encoding = args.first().copied().unwrap_or(NONE);
    if encoding == NONE {
        return value::str_from_bytes(b"locale");
    }
    match value::as_str(encoding) {
        Some(text) => value::str_alloc(text.to_string()),
        None => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "text_encoding() argument must be str or None, not {}",
                value::type_name(encoding)
            ),
        ),
    }
}

/// `io.open_code(path)`: opens `path` for binary reading through the normal
/// file API.
fn io_open_code(args: &[i64]) -> i64 {
    let mode = value::str_from_bytes(b"rb");
    io_open(&[args[0], mode])
}

/// Cached native `io` class. Stream instances compare by class identity, so
/// every access must return the same class value.
fn in_memory_class(name: &str, base: i64, methods: Vec<(String, i64)>) -> i64 {
    in_memory_class_kinds(
        name,
        base,
        methods
            .into_iter()
            .map(|(name, function)| (name, function, hydro_ir::MethodKind::Normal))
            .collect(),
    )
}

/// [`in_memory_class`] with an explicit method kind, for classes that expose a
/// property (`IOBase.closed`).
fn in_memory_class_kinds(
    name: &str,
    base: i64,
    methods: Vec<(String, i64, hydro_ir::MethodKind)>,
) -> i64 {
    let key = format!("io.{name}");
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    // The method table holds freshly allocated native functions; root them
    // while the class object itself is being allocated and registered.
    let mut method_values: Vec<i64> = methods.iter().map(|(_, value, _)| *value).collect();
    let module = value::str_alloc("io".to_string());
    method_values.push(module);
    let method_roots = heap::root_values(&method_values);
    let mut attrs = vec![("__module__".to_string(), module)];
    if matches!(
        name,
        "FileIO"
            | "BufferedReader"
            | "BufferedWriter"
            | "BufferedRandom"
            | "StringIO"
            | "BytesIO"
            | "TextIOWrapper"
            | "IncrementalNewlineDecoder"
    ) {
        attrs.push((value::NATIVE_IO_CLASS_MARKER.to_string(), value::TRUE));
    }
    let class = value::class_new_full(name.to_string(), base, methods, attrs);
    let class_roots = heap::root_values(&[class]);
    globals::registry_set(&key, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// Cached `io` base class. The hierarchy matches CPython where the runtime
/// can express it: `RawIOBase`, `TextIOBase` and `BufferedIOBase` derive from
/// `IOBase`, and the concrete stream classes derive from those.
///
/// `IOBase` carries the context-manager and close protocol
/// (`__enter__`/`__exit__`/`close`/`closed`); Python subclasses such as
/// `bz2.BZ2File` and `zipfile._ZipWriteFile` inherit it, and `__exit__` closes
/// the stream through the subclass's own `close` method exactly like
/// `Lib/_pyio.py`.
fn io_base_class(name: &str) -> i64 {
    if name == "IOBase" {
        return io_base_root_class();
    }
    let base = match name {
        "IOBase" => NONE,
        "RawIOBase" | "TextIOBase" | "BufferedIOBase" => io_base_class("IOBase"),
        _ => NONE,
    };
    let methods = if name == "IOBase" {
        let native = |name: &'static str, arity: usize| {
            value::native_function_new("io", name, arity)
        };
        vec![
            (
                "__enter__".to_string(),
                native("IOBase.__enter__", 1),
                hydro_ir::MethodKind::Normal,
            ),
            (
                "__exit__".to_string(),
                native("IOBase.__exit__", 4),
                hydro_ir::MethodKind::Normal,
            ),
            (
                "close".to_string(),
                native("IOBase.close", 1),
                hydro_ir::MethodKind::Normal,
            ),
            (
                "closed".to_string(),
                native("IOBase.closed", 1),
                hydro_ir::MethodKind::Property,
            ),
        ]
    } else {
        Vec::new()
    };
    in_memory_class_kinds(name, base, methods)
}

/// The `IOBase` root class.
///
/// Concrete streams define their own `close`/`flush`/`closed`, but a plain
/// subclass such as `socketserver._SocketWriter(BufferedIOBase)` relies on the
/// base implementation: `closed` is a property backed by the instance
/// dictionary (defaulting to `False`), and `close`/`flush`/the context-manager
/// protocol come from here.
fn io_base_root_class() -> i64 {
    let key = "io.IOBase";
    if let Some(cached) = globals::registry_get(key) {
        return cached;
    }
    let module = value::str_alloc("io".to_string());
    let method = |name: &'static str, arity: usize| value::native_function_new("io", name, arity);
    let closed = method("IOBase.closed", 1);
    let close = method("IOBase.close", 1);
    let flush = method("IOBase.flush", 1);
    let readlines = method("IOBase.readlines", 2);
    let enter = method("IOBase.__enter__", 1);
    let exit = method("IOBase.__exit__", 4);
    let method_roots = heap::root_values(&[
        closed, close, flush, readlines, enter, exit, module,
    ]);
    let methods = vec![
        (
            "closed".to_string(),
            closed,
            hydro_ir::MethodKind::Property,
        ),
        ("close".to_string(), close, hydro_ir::MethodKind::Normal),
        ("flush".to_string(), flush, hydro_ir::MethodKind::Normal),
        (
            "readlines".to_string(),
            readlines,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__enter__".to_string(),
            enter,
            hydro_ir::MethodKind::Normal,
        ),
        ("__exit__".to_string(), exit, hydro_ir::MethodKind::Normal),
    ];
    let class = value::class_new_full(
        "IOBase".to_string(),
        NONE,
        methods,
        vec![("__module__".to_string(), module)],
    );
    let class_roots = heap::root_values(&[class]);
    globals::registry_set(key, class);
    heap::release_roots(class_roots);
    heap::release_roots(method_roots);
    class
}

/// `IOBase` method bodies. `closed`/`close` understand the native in-memory
/// stream state and fall back to the instance `closed` attribute for every
/// other stream (`TextIOWrapper`, `BufferedRWPair`, pure-Python subclasses).
fn io_base_method(method: &str, args: &[i64]) -> i64 {
    let instance = args[0];
    match method {
        "closed" => value::bool_value(io_closed_flag(instance)),
        "close" => io_close(instance),
        "flush" => NONE,
        "readlines" => io_base_readlines(args),
        "__enter__" => {
            if let Some(error) = io_open_check(instance) {
                return error;
            }
            instance
        }
        "__exit__" => {
            // Run the *subclass's* `close` (zipfile's `_ZipWriteFile`, bz2's
            // `BZ2File`, ...) rather than flipping the flag directly; a plain
            // subclass falls through to the base `close` below.
            crate::core::methods::call(instance, b"close".as_ptr(), 5, 0, std::ptr::null());
            NONE
        }
        _ => missing_attribute("io", method),
    }
}

/// `io.Reader` / `io.Writer`: `abc.ABC` subclasses with the CPython protocol
/// body and a structural `__subclasshook__`. The single abstract method is
/// declared so the class shape matches `Lib/io.py`; Hydro has no abstract
/// instantiation check, so the body returns `None` like the source's `pass`.
fn io_protocol_class(name: &str) -> i64 {
    let key = format!("io.{name}");
    if let Some(cached) = globals::registry_get(&key) {
        return cached;
    }
    let (method_name, method_entry, hook_entry, signature): (
        &str,
        extern "C" fn(*const i64) -> i64,
        extern "C" fn(*const i64) -> i64,
        Vec<value::ParamMeta>,
    ) = if name == "Reader" {
        (
            "read",
            io_reader_read_entry,
            io_reader_subclasshook_entry,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: hydro_ir::ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "size".to_string(),
                    kind: hydro_ir::ParamKind::PosOnly,
                    default: Some(NONE),
                },
            ],
        )
    } else {
        (
            "write",
            io_writer_write_entry,
            io_writer_subclasshook_entry,
            vec![
                value::ParamMeta {
                    name: "self".to_string(),
                    kind: hydro_ir::ParamKind::Positional,
                    default: None,
                },
                value::ParamMeta {
                    name: "data".to_string(),
                    kind: hydro_ir::ParamKind::PosOnly,
                    default: None,
                },
            ],
        )
    };
    let method_name_static = if name == "Reader" {
        "_io_reader_read"
    } else {
        "_io_writer_write"
    };
    let hook_name_static = if name == "Reader" {
        "_io_reader_subclasshook"
    } else {
        "_io_writer_subclasshook"
    };
    let method = value::native_function_new("io", method_name_static, usize::MAX);
    value::function_set_signature(method, signature);
    value::function_set_full_entry(method, method_entry as *const () as usize);
    let hook = value::native_function_new("io", hook_name_static, 2);
    value::function_set_signature(
        hook,
        vec![
            value::ParamMeta {
                name: "cls".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            },
            value::ParamMeta {
                name: "candidate".to_string(),
                kind: hydro_ir::ParamKind::Positional,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(hook, hook_entry as *const () as usize);
    let base = abc::constant("ABC");
    let slots = value::tuple_new(Vec::new());
    let roots = heap::root_values(&[base, method, hook, slots]);
    let class = value::class_new_multi(
        name.to_string(),
        vec![base],
        NONE,
        vec![
            (
                method_name.to_string(),
                method,
                hydro_ir::MethodKind::Normal,
            ),
            (
                "__subclasshook__".to_string(),
                hook,
                hydro_ir::MethodKind::Classmethod,
            ),
        ],
        vec![("__slots__".to_string(), slots)],
    );
    if !exc::pending() {
        let class_roots = heap::root_values(&[class]);
        globals::registry_set(&key, class);
        heap::release_roots(class_roots);
    }
    heap::release_roots(roots);
    class
}

extern "C" fn io_reader_read_entry(_argv: *const i64) -> i64 {
    NONE
}

extern "C" fn io_writer_write_entry(_argv: *const i64) -> i64 {
    NONE
}

extern "C" fn io_reader_subclasshook_entry(argv: *const i64) -> i64 {
    // SAFETY: the classmethod binder passes `(cls, candidate)`.
    io_protocol_subclasshook(unsafe { *argv.add(1) }, "read")
}

extern "C" fn io_writer_subclasshook_entry(argv: *const i64) -> i64 {
    // SAFETY: the classmethod binder passes `(cls, candidate)`.
    io_protocol_subclasshook(unsafe { *argv.add(1) }, "write")
}

fn io_protocol_subclasshook(candidate: i64, method: &str) -> i64 {
    if value::as_class(candidate).is_none() {
        return value::NOT_IMPLEMENTED;
    }
    if value::class_lookup(candidate, method).is_some() {
        TRUE
    } else {
        value::NOT_IMPLEMENTED
    }
}

const IND_DECODER: &str = "_hydro_ind_decoder";
const IND_TRANSLATE: &str = "_hydro_ind_translate";
const IND_PENDING: &str = "_hydro_ind_pending";
const IND_SEEN: &str = "_hydro_ind_seen";

/// The cached `io.IncrementalNewlineDecoder` class.
///
/// The instance state lives in attributes: the wrapped decoder, the
/// `translate` flag, the pending trailing `\r` and the newline-kind flags
/// behind the public `newlines` attribute. `doctest` constructs it with
/// `decoder=None`, which decodes `str` input directly.
fn incremental_newline_decoder_class() -> i64 {
    // Answer from the registry before building the method table: every
    // `io.open`/`BytesIO()` call used to allocate all native methods first and
    // only then find the cached class.
    if let Some(cached) = globals::registry_get("io.IncrementalNewlineDecoder") {
        return cached;
    }
    in_memory_class(
        "IncrementalNewlineDecoder",
        value::object_class(),
        vec![
            (
                "__init__".to_string(),
                value::native_function_new("io", "IncrementalNewlineDecoder.__init__", usize::MAX),
            ),
            (
                "decode".to_string(),
                value::native_function_new("io", "IncrementalNewlineDecoder.decode", usize::MAX),
            ),
            (
                "getstate".to_string(),
                value::native_function_new("io", "IncrementalNewlineDecoder.getstate", 1),
            ),
            (
                "setstate".to_string(),
                value::native_function_new("io", "IncrementalNewlineDecoder.setstate", 2),
            ),
            (
                "reset".to_string(),
                value::native_function_new("io", "IncrementalNewlineDecoder.reset", 1),
            ),
        ],
    )
}

/// `IncrementalNewlineDecoder(decoder, translate, errors='strict')`.
fn incremental_newline_decoder_new(args: &[i64]) -> i64 {
    let instance = value::instance_new(incremental_newline_decoder_class());
    let roots = heap::root_values(&[instance]);
    incremental_newline_decoder_init(instance, args, 0);
    heap::release_roots(roots);
    if exc::pending() {
        NONE
    } else {
        instance
    }
}

/// `IncrementalNewlineDecoder.__init__`: shared by the module-call constructor
/// and by a class call through a first-class class value.
fn incremental_newline_decoder_init(instance: i64, args: &[i64], start: usize) -> i64 {
    let decoder = args.get(start).copied().unwrap_or(NONE);
    let translate = args
        .get(start + 1)
        .copied()
        .map(value::truthy)
        .unwrap_or(false);
    io_store(instance, IND_DECODER, decoder);
    io_store(instance, IND_TRANSLATE, value::bool_value(translate));
    io_store(instance, IND_PENDING, value::str_from_bytes(b""));
    io_store(instance, IND_SEEN, encode_int(0));
    io_store(instance, "newlines", NONE);
    NONE
}

fn incremental_newline_decoder_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("IncrementalNewlineDecoder.{method}() missing self"),
        );
    };
    match method {
        "__init__" => incremental_newline_decoder_init(instance, args, 1),
        "decode" => incremental_newline_decoder_decode(instance, args),
        "getstate" => {
            // CPython's state is `(buffer, flag)`: the undecoded buffer of
            // the wrapped decoder (empty for `decoder=None`) and the
            // decoder's own flag shifted left one bit, with the pending `\r`
            // for a split `\r\n` in bit 0.
            let decoder = value::instance_attr(instance, IND_DECODER).unwrap_or(NONE);
            let pending = value::instance_attr(instance, IND_PENDING)
                .and_then(value::as_str)
                .unwrap_or("");
            let (buffer, flag) = if decoder == NONE {
                (value::bytes_from_slice(b""), 0)
            } else {
                let getstate = crate::core::methods::getattr(decoder, b"getstate".as_ptr(), 8);
                if exc::pending() {
                    return NONE;
                }
                let state = crate::core::builtins::call(getstate, 0, std::ptr::null());
                if exc::pending() {
                    return NONE;
                }
                match value::as_tuple(state).or_else(|| value::as_list(state)) {
                    Some(items) if items.len() >= 2 => {
                        (items[0], value::as_integer(items[1]).unwrap_or(0))
                    }
                    _ => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!(
                                "getstate() must return a tuple, not {}",
                                value::type_name(state)
                            ),
                        )
                    }
                }
            };
            let mut flag = flag.wrapping_shl(1);
            if !pending.is_empty() {
                flag |= 1;
            }
            value::tuple_new(vec![buffer, ops::int_result(flag)])
        }
        "setstate" => {
            let Some(state) = args.get(1).copied() else {
                return exc::raise_with_message(TYPE_ERROR, "setstate() missing required argument");
            };
            let items = value::as_tuple(state).or_else(|| value::as_list(state));
            let Some(items) = items else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "setstate() argument must be a tuple, not {}",
                        value::type_name(state)
                    ),
                );
            };
            if items.len() < 2 {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "setstate() argument must be a 2-tuple",
                );
            }
            let Some(flag) = value::as_integer(items[1]) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "setstate() flag must be an integer, not {}",
                        value::type_name(items[1])
                    ),
                );
            };
            // Bit 0 is the pending `\r`; the rest is the wrapped decoder's
            // own state. `newlines` is not part of the state (like CPython).
            io_store(
                instance,
                IND_PENDING,
                if flag & 1 != 0 {
                    value::str_from_bytes(b"\r")
                } else {
                    value::str_from_bytes(b"")
                },
            );
            let decoder = value::instance_attr(instance, IND_DECODER).unwrap_or(NONE);
            if decoder != NONE {
                let setstate = crate::core::methods::getattr(decoder, b"setstate".as_ptr(), 8);
                if exc::pending() {
                    return NONE;
                }
                let inner = value::tuple_new(vec![items[0], ops::int_result(flag >> 1)]);
                let argv = [inner];
                let result = crate::core::builtins::call(setstate, argv.len(), argv.as_ptr());
                if exc::pending() {
                    return NONE;
                }
                let _ = result;
            }
            NONE
        }
        "reset" => {
            io_store(instance, IND_PENDING, value::str_from_bytes(b""));
            io_store(instance, IND_SEEN, encode_int(0));
            io_store(instance, "newlines", NONE);
            NONE
        }
        _ => missing_attribute("io", method),
    }
}

fn incremental_newline_decoder_decode(instance: i64, args: &[i64]) -> i64 {
    let input = args.get(1).copied().unwrap_or(NONE);
    let final_input = args.get(2).copied().map(value::truthy).unwrap_or(false);
    let decoder = value::instance_attr(instance, IND_DECODER).unwrap_or(NONE);
    let decoded = if decoder == NONE {
        match value::as_str(input) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "decoder should return a string result, not '{}'",
                        value::type_name(input)
                    ),
                )
            }
        }
    } else {
        let decode = crate::core::methods::getattr(decoder, b"decode".as_ptr(), 6);
        if exc::pending() {
            return NONE;
        }
        let argv = [input, value::bool_value(final_input)];
        let result = crate::core::builtins::call(decode, argv.len(), argv.as_ptr());
        if exc::pending() {
            return NONE;
        }
        match value::as_str(result) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "decoder should return a string result, not '{}'",
                        value::type_name(result)
                    ),
                )
            }
        }
    };
    let translate = value::instance_attr(instance, IND_TRANSLATE)
        .map(value::truthy)
        .unwrap_or(false);
    let pending = value::instance_attr(instance, IND_PENDING)
        .and_then(value::as_str)
        .unwrap_or("");
    let mut text = String::with_capacity(pending.len() + decoded.len());
    text.push_str(pending);
    text.push_str(&decoded);
    // Hold a trailing `\r` until the next chunk (or the final call) so a
    // split `\r\n` is never mistaken for two line endings.
    let mut pending = String::new();
    if !final_input && text.ends_with('\r') {
        text.pop();
        pending.push('\r');
    }
    incremental_record_newlines(instance, &text);
    if translate {
        text = translate_newlines_for_decoder(&text);
    }
    io_store(
        instance,
        IND_PENDING,
        value::str_from_bytes(pending.as_bytes()),
    );
    value::str_alloc(text)
}

/// Universal-newline translation for the decoder (`translate=True`).
fn translate_newlines_for_decoder(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    let mut translated = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            translated.push('\n');
        } else {
            translated.push(ch);
        }
    }
    translated
}

/// Records the newline kinds in `text` and refreshes the public `newlines`
/// attribute. The flag bits mirror CPython's decoder: `\r` = 1, `\n` = 2,
/// `\r\n` = 4.
fn incremental_record_newlines(instance: i64, text: &str) {
    let mut seen = value::instance_attr(instance, IND_SEEN)
        .and_then(value::as_integer)
        .unwrap_or(0);
    let before = seen;
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\r' => {
                if chars.get(index + 1) == Some(&'\n') {
                    seen |= 4;
                    index += 1;
                } else {
                    seen |= 1;
                }
            }
            '\n' => seen |= 2,
            _ => {}
        }
        index += 1;
    }
    if seen == before {
        return;
    }
    io_store(instance, IND_SEEN, ops::int_result(seen));
    incremental_store_newlines(instance, seen);
}

/// Publishes the `newlines` attribute for the newline-kind flag bits.
fn incremental_store_newlines(instance: i64, seen: i64) {
    let mut names: Vec<&str> = Vec::new();
    if seen & 1 != 0 {
        names.push("\r");
    }
    if seen & 2 != 0 {
        names.push("\n");
    }
    if seen & 4 != 0 {
        names.push("\r\n");
    }
    let newlines = match names.as_slice() {
        [] => NONE,
        [only] => value::str_from_bytes(only.as_bytes()),
        names => value::tuple_new(
            names
                .iter()
                .map(|name| value::str_from_bytes(name.as_bytes()))
                .collect(),
        ),
    };
    io_store(instance, "newlines", newlines);
}

/// The cached class for a file object's current state. Used by `type()`,
/// `isinstance` and the module lookup for the class constants.
pub(crate) fn io_file_class(class: value::FileClass) -> i64 {
    match class {
        value::FileClass::FileIO => {
            in_memory_class("FileIO", io_base_class("RawIOBase"), Vec::new())
        }
        value::FileClass::BufferedReader => in_memory_class(
            "BufferedReader",
            io_base_class("BufferedIOBase"),
            Vec::new(),
        ),
        value::FileClass::BufferedWriter => in_memory_class(
            "BufferedWriter",
            io_base_class("BufferedIOBase"),
            Vec::new(),
        ),
        value::FileClass::BufferedRandom => buffered_random_class(),
        value::FileClass::TextIOWrapper => text_io_wrapper_class(),
    }
}

fn string_io_class() -> i64 {
    // Answer from the registry before building the method table: every
    // `io.open`/`BytesIO()` call used to allocate all native methods first and
    // only then find the cached class.
    if let Some(cached) = globals::registry_get("io.StringIO") {
        STRING_IO_CACHE.remember(cached);
        return cached;
    }
    let normal = hydro_ir::MethodKind::Normal;
    let native = |name: &'static str, arity: usize| {
        value::native_function_new("io", name, arity)
    };
    let class = in_memory_class_kinds(
        "StringIO",
        io_base_class("TextIOBase"),
        vec![
            (
                "__init__".to_string(),
                native("StringIO.__init__", 3),
                normal,
            ),
            ("write".to_string(), native("StringIO.write", 2), normal),
            ("read".to_string(), native("StringIO.read", 2), normal),
            (
                "readline".to_string(),
                native("StringIO.readline", 2),
                normal,
            ),
            (
                "readlines".to_string(),
                native("StringIO.readlines", 2),
                normal,
            ),
            (
                "getvalue".to_string(),
                native("StringIO.getvalue", 1),
                normal,
            ),
            (
                "truncate".to_string(),
                native("StringIO.truncate", 2),
                normal,
            ),
            ("seek".to_string(), native("StringIO.seek", 3), normal),
            ("tell".to_string(), native("StringIO.tell", 1), normal),
            ("close".to_string(), native("StringIO.close", 1), normal),
            ("flush".to_string(), native("StringIO.flush", 1), normal),
            ("fileno".to_string(), native("StringIO.fileno", 1), normal),
            (
                "readable".to_string(),
                native("StringIO.readable", 1),
                normal,
            ),
            (
                "writable".to_string(),
                native("StringIO.writable", 1),
                normal,
            ),
            (
                "seekable".to_string(),
                native("StringIO.seekable", 1),
                normal,
            ),
            (
                "newlines".to_string(),
                native("StringIO.newlines", 1),
                hydro_ir::MethodKind::Property,
            ),
            (
                "__enter__".to_string(),
                native("StringIO.__enter__", 1),
                normal,
            ),
            (
                "__exit__".to_string(),
                native("StringIO.__exit__", 4),
                normal,
            ),
            (
                "__iter__".to_string(),
                native("StringIO.__iter__", 1),
                normal,
            ),
            (
                "__next__".to_string(),
                native("StringIO.__next__", 1),
                normal,
            ),
            (
                "__getstate__".to_string(),
                native("StringIO.__getstate__", 1),
                normal,
            ),
            (
                "__setstate__".to_string(),
                native("StringIO.__setstate__", 2),
                normal,
            ),
        ],
    );
    STRING_IO_CACHE.remember(class);
    class
}

fn bytes_io_class() -> i64 {
    // Answer from the registry before building the method table: every
    // `io.open`/`BytesIO()` call used to allocate all native methods first and
    // only then find the cached class.
    if let Some(cached) = globals::registry_get("io.BytesIO") {
        BYTES_IO_CACHE.remember(cached);
        return cached;
    }
    let class = in_memory_class(
        "BytesIO",
        io_base_class("BufferedIOBase"),
        vec![
            (
                "__init__".to_string(),
                value::native_function_new("io", "BytesIO.__init__", 2),
            ),
            (
                "write".to_string(),
                value::native_function_new("io", "BytesIO.write", 2),
            ),
            (
                "read".to_string(),
                value::native_function_new("io", "BytesIO.read", 2),
            ),
            (
                "read1".to_string(),
                value::native_function_new("io", "BytesIO.read1", 2),
            ),
            (
                "readinto".to_string(),
                value::native_function_new("io", "BytesIO.readinto", 2),
            ),
            (
                "readline".to_string(),
                value::native_function_new("io", "BytesIO.readline", 2),
            ),
            (
                "readlines".to_string(),
                value::native_function_new("io", "BytesIO.readlines", 2),
            ),
            (
                "getvalue".to_string(),
                value::native_function_new("io", "BytesIO.getvalue", 1),
            ),
            (
                "getbuffer".to_string(),
                value::native_function_new("io", "BytesIO.getbuffer", 1),
            ),
            (
                "seek".to_string(),
                value::native_function_new("io", "BytesIO.seek", 3),
            ),
            (
                "tell".to_string(),
                value::native_function_new("io", "BytesIO.tell", 1),
            ),
            (
                "truncate".to_string(),
                value::native_function_new("io", "BytesIO.truncate", 2),
            ),
            (
                "close".to_string(),
                value::native_function_new("io", "BytesIO.close", 1),
            ),
            (
                "flush".to_string(),
                value::native_function_new("io", "BytesIO.flush", 1),
            ),
            (
                "fileno".to_string(),
                value::native_function_new("io", "BytesIO.fileno", 1),
            ),
            (
                "readable".to_string(),
                value::native_function_new("io", "BytesIO.readable", 1),
            ),
            (
                "writable".to_string(),
                value::native_function_new("io", "BytesIO.writable", 1),
            ),
            (
                "seekable".to_string(),
                value::native_function_new("io", "BytesIO.seekable", 1),
            ),
            (
                "__enter__".to_string(),
                value::native_function_new("io", "BytesIO.__enter__", 1),
            ),
            (
                "__exit__".to_string(),
                value::native_function_new("io", "BytesIO.__exit__", 4),
            ),
            (
                "__iter__".to_string(),
                value::native_function_new("io", "BytesIO.__iter__", 1),
            ),
            (
                "__next__".to_string(),
                value::native_function_new("io", "BytesIO.__next__", 1),
            ),
            (
                "__getstate__".to_string(),
                value::native_function_new("io", "BytesIO.__getstate__", 1),
            ),
            (
                "__setstate__".to_string(),
                value::native_function_new("io", "BytesIO.__setstate__", 2),
            ),
        ],
    );
    BYTES_IO_CACHE.remember(class);
    class
}

const MEMIO_STATE_ATTR: &str = "\u{0}memio_state";
const IO_CLOSED: &str = "closed";

/// Newline interpretation for an in-memory text stream.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NewlineMode {
    /// `newline=None`: translate on init/write and record observed newlines.
    Universal,
    /// `newline=""`: no translation, but record observed newlines.
    Untranslated,
    /// `newline="\n"` (the default): no translation, no tracking.
    Lf,
    /// `newline="\r"`: write translates `\n` to `\r`.
    Cr,
    /// `newline="\r\n"`: write translates `\n` to `\r\n`.
    Crlf,
}

impl NewlineMode {
    fn tracks_newlines(self) -> bool {
        matches!(self, NewlineMode::Universal | NewlineMode::Untranslated)
    }

    /// The `newline` argument spelling reported by `__getstate__`.
    fn state_text(self) -> Option<&'static str> {
        match self {
            NewlineMode::Universal => None,
            NewlineMode::Untranslated => Some(""),
            NewlineMode::Lf => Some("\n"),
            NewlineMode::Cr => Some("\r"),
            NewlineMode::Crlf => Some("\r\n"),
        }
    }
}

enum MemIoPayload {
    Bytes(Vec<u8>),
    Text { text: String, char_len: usize },
}

/// Compact native payload shared by `io.BytesIO` and `io.StringIO`.
///
/// No Hydro GC handles live inside; the buffer, cursor, newline mode and
/// observed-newline mask are native Rust data guarded by the container graph
/// lock like a `deque` payload.
pub(crate) struct MemIoState {
    payload: MemIoPayload,
    pos: usize,
    closed: bool,
    newline: NewlineMode,
    /// Observed newline kinds: `\r` = 1, `\n` = 2, `\r\n` = 4.
    newlines: u8,
}

impl MemIoState {
    pub(crate) fn is_empty(&self) -> bool {
        match &self.payload {
            MemIoPayload::Bytes(bytes) => bytes.is_empty(),
            MemIoPayload::Text { text, .. } => text.is_empty(),
        }
    }

    fn bytes(bytes: Vec<u8>) -> Self {
        MemIoState {
            payload: MemIoPayload::Bytes(bytes),
            pos: 0,
            closed: false,
            newline: NewlineMode::Lf,
            newlines: 0,
        }
    }

    fn text(text: String, char_len: usize, newline: NewlineMode, newlines: u8) -> Self {
        MemIoState {
            payload: MemIoPayload::Text { text, char_len },
            pos: 0,
            closed: false,
            newline,
            newlines,
        }
    }
}

/// Fast cached class pointer and per-epoch method-validity mask for an
/// in-memory stream class, keyed by heap generation like the `deque` cache.
struct MemIoClassCache {
    key: &'static str,
    generation: MemIoAtomicU64,
    ptr: MemIoAtomicI64,
    epoch: MemIoAtomicU64,
    mask: MemIoAtomicU64,
}

impl MemIoClassCache {
    const fn new(key: &'static str) -> Self {
        MemIoClassCache {
            key,
            generation: MemIoAtomicU64::new(u64::MAX),
            ptr: MemIoAtomicI64::new(0),
            epoch: MemIoAtomicU64::new(u64::MAX),
            mask: MemIoAtomicU64::new(0),
        }
    }

    fn cached(&self) -> Option<i64> {
        let generation = heap::generation();
        if self.generation.load(MemIoOrdering::Acquire) == generation {
            let class = self.ptr.load(MemIoOrdering::Acquire);
            return (class != 0).then_some(class);
        }
        let cached = globals::registry_get(self.key);
        self.ptr
            .store(cached.unwrap_or(0), MemIoOrdering::Relaxed);
        self.generation
            .store(generation, MemIoOrdering::Release);
        cached
    }

    fn remember(&self, class: i64) {
        if class != 0 {
            self.ptr.store(class, MemIoOrdering::Relaxed);
            self.generation
                .store(heap::generation(), MemIoOrdering::Release);
        }
    }

    fn exact(&self, class: i64) -> bool {
        self.cached().is_some_and(|cached| class == cached)
    }

    fn instance_class(&self, class: i64) -> bool {
        self.cached()
            .is_some_and(|cached| class == cached || value::is_subclass_of(class, cached))
    }

    fn clear(&self) {
        self.ptr.store(0, MemIoOrdering::Relaxed);
        self.generation.store(u64::MAX, MemIoOrdering::Release);
        self.mask.store(0, MemIoOrdering::Relaxed);
        self.epoch.store(u64::MAX, MemIoOrdering::Release);
    }
}

static STRING_IO_CACHE: MemIoClassCache = MemIoClassCache::new("io.StringIO");
static BYTES_IO_CACHE: MemIoClassCache = MemIoClassCache::new("io.BytesIO");

pub(crate) fn clear_memio_cache() {
    STRING_IO_CACHE.clear();
    BYTES_IO_CACHE.clear();
}

pub(crate) fn memio_bytes_instance(obj: i64) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    BYTES_IO_CACHE.instance_class(class)
}

fn string_io_instance(obj: i64) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    STRING_IO_CACHE.instance_class(class)
}

const MEMIO_STATE_CACHE_SLOTS: usize = 64;

#[derive(Clone, Copy)]
struct MemIoStateCacheEntry {
    instance: i64,
    handle: i64,
    generation: u64,
    class: i64,
    epoch: u64,
    attrs_generation: u64,
}

const EMPTY_MEMIO_STATE_ENTRY: MemIoStateCacheEntry = MemIoStateCacheEntry {
    instance: 0,
    handle: 0,
    generation: u64::MAX,
    class: 0,
    epoch: u64::MAX,
    attrs_generation: 0,
};

thread_local! {
    /// Direct-mapped cache of the hidden memio state handle. The reserved
    /// attribute lookup locks the instance's generic attribute table, so the
    /// handle is memoised per instance and validated against the heap
    /// generation, class, class epoch and attribute generation.
    static MEMIO_STATE_CACHE: std::cell::RefCell<[MemIoStateCacheEntry; MEMIO_STATE_CACHE_SLOTS]> =
        const { std::cell::RefCell::new([EMPTY_MEMIO_STATE_ENTRY; MEMIO_STATE_CACHE_SLOTS]) };
}

fn memio_state_cache_slot(instance: i64) -> usize {
    let mixed = (instance as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((mixed >> 58) as usize) & (MEMIO_STATE_CACHE_SLOTS - 1)
}

fn memio_state_cache_store(instance: i64, handle: i64) {
    let Some(state) = value::as_instance(instance) else {
        return;
    };
    let slot = memio_state_cache_slot(instance);
    let entry = MemIoStateCacheEntry {
        instance,
        handle,
        generation: heap::generation(),
        class: state.class,
        epoch: value::class_epoch(),
        attrs_generation: state.attrs.generation(),
    };
    MEMIO_STATE_CACHE.with(|cache| cache.borrow_mut()[slot] = entry);
}

fn memio_state_handle(instance: i64) -> Option<i64> {
    let Some(state) = value::as_instance(instance) else {
        return value::instance_attr(instance, MEMIO_STATE_ATTR);
    };
    let class = state.class;
    let attrs_generation = state.attrs.generation();
    let generation = heap::generation();
    let epoch = value::class_epoch();
    let slot = memio_state_cache_slot(instance);
    let cached = MEMIO_STATE_CACHE.with(|cache| {
        let entries = cache.borrow();
        entries[slot]
    });
    if cached.instance == instance
        && cached.generation == generation
        && cached.class == class
        && cached.epoch == epoch
        && cached.attrs_generation == attrs_generation
    {
        return Some(cached.handle);
    }
    let found = value::instance_attr(instance, MEMIO_STATE_ATTR);
    if let Some(handle) = found {
        let entry = MemIoStateCacheEntry {
            instance,
            handle,
            generation,
            class,
            epoch,
            attrs_generation,
        };
        MEMIO_STATE_CACHE.with(|cache| cache.borrow_mut()[slot] = entry);
    } else {
        MEMIO_STATE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache[slot].instance == instance {
                cache[slot] = EMPTY_MEMIO_STATE_ENTRY;
            }
        });
    }
    found
}

/// Creates and stores the hidden state attribute, rooting `instance` across
/// the allocation and the attribute write.
fn memio_create_state(instance: i64, state: MemIoState) -> Option<i64> {
    value::forget_buffer_exports(instance);
    let roots = heap::root_values(&[instance]);
    let handle = value::memio_state_new(state);
    heap::push_scoped_root(handle);
    value::instance_setattr_str(instance, MEMIO_STATE_ATTR, handle);
    memio_state_cache_store(instance, handle);
    heap::release_roots(roots);
    Some(handle)
}

/// The state of a memio instance, lazily creating an open empty state for an
/// uninitialized subclass (`doctest._SpoofOut` creates one via `__new__`).
fn memio_ensure_state(instance: i64) -> Option<i64> {
    if let Some(handle) = memio_state_handle(instance) {
        return Some(handle);
    }
    let state = if memio_bytes_instance(instance) {
        MemIoState::bytes(Vec::new())
    } else if string_io_instance(instance) {
        MemIoState::text(String::new(), 0, NewlineMode::Lf, 0)
    } else {
        return None;
    };
    memio_create_state(instance, state)
}

/// Replaces the state's contents, preserving the hidden attribute when it
/// already exists.
fn memio_replace_state(instance: i64, state: MemIoState) -> Option<i64> {
    if let Some(handle) = memio_state_handle(instance) {
        if let Some(mut current) = value::memio_state_mut(handle) {
            *current = state;
            return Some(handle);
        }
    }
    memio_create_state(instance, state)
}

/// Bytes-like argument accepted by `BytesIO` write/init/setstate.
enum BytesData {
    Borrowed(&'static [u8]),
    Owned(Vec<u8>),
}

impl BytesData {
    fn as_slice(&self) -> &[u8] {
        match self {
            BytesData::Borrowed(bytes) => bytes,
            BytesData::Owned(bytes) => bytes,
        }
    }
}

fn bytes_like_data(value: i64) -> Result<BytesData, i64> {
    if let Some(bytes) = value::as_bytes(value) {
        return Ok(BytesData::Borrowed(bytes));
    }
    match crate::core::methods::bytes_like_bytes(value) {
        Ok(Some(bytes)) => Ok(BytesData::Owned(bytes)),
        Ok(None) => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name(value)
            ),
        )),
        Err(error) => Err(error),
    }
}

fn text_char_count(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
}

fn decode_newline(value: i64) -> Result<NewlineMode, i64> {
    if value == NONE {
        return Ok(NewlineMode::Universal);
    }
    match value::as_str(value) {
        Some("") => Ok(NewlineMode::Untranslated),
        Some("\n") => Ok(NewlineMode::Lf),
        Some("\r") => Ok(NewlineMode::Cr),
        Some("\r\n") => Ok(NewlineMode::Crlf),
        Some(other) => Err(exc::raise_with_message(
            VALUE_ERROR,
            &format!("illegal newline value: '{other}'"),
        )),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "newline must be str or None, not {}",
                value::type_name(value)
            ),
        )),
    }
}

fn scan_newlines_mask(text: &str) -> u8 {
    let bytes = text.as_bytes();
    let mut mask = 0u8;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                if bytes.get(index + 1) == Some(&b'\n') {
                    mask |= 4;
                    index += 2;
                } else {
                    mask |= 1;
                    index += 1;
                }
            }
            b'\n' => {
                mask |= 2;
                index += 1;
            }
            _ => index += 1,
        }
    }
    mask
}

struct TranslatedText {
    output: Option<String>,
    input_chars: usize,
    output_chars: usize,
    newlines: u8,
}

fn translate_universal(input: &str) -> (String, usize, usize, u8) {
    let mut out = String::with_capacity(input.len());
    let mut input_chars = 0usize;
    let mut output_chars = 0usize;
    let mut mask = 0u8;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        input_chars += 1;
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                    input_chars += 1;
                    mask |= 4;
                } else {
                    mask |= 1;
                }
                out.push('\n');
                output_chars += 1;
            }
            '\n' => {
                mask |= 2;
                out.push('\n');
                output_chars += 1;
            }
            other => {
                out.push(other);
                output_chars += 1;
            }
        }
    }
    (out, input_chars, output_chars, mask)
}

fn translate_cr_mode(input: &str, crlf: bool) -> (String, usize, usize) {
    let extra = if crlf {
        input.as_bytes().iter().filter(|&&b| b == b'\n').count()
    } else {
        0
    };
    let mut out = String::with_capacity(input.len() + extra);
    let mut input_chars = 0usize;
    let mut output_chars = 0usize;
    for ch in input.chars() {
        input_chars += 1;
        if ch == '\n' {
            if crlf {
                out.push('\r');
                out.push('\n');
                output_chars += 2;
            } else {
                out.push('\r');
                output_chars += 1;
            }
        } else {
            out.push(ch);
            output_chars += 1;
        }
    }
    (out, input_chars, output_chars)
}

fn translate_text_for_mode(input: &str, mode: NewlineMode) -> TranslatedText {
    match mode {
        NewlineMode::Lf => {
            let chars = text_char_count(input);
            TranslatedText {
                output: None,
                input_chars: chars,
                output_chars: chars,
                newlines: 0,
            }
        }
        NewlineMode::Untranslated => {
            let chars = text_char_count(input);
            TranslatedText {
                output: None,
                input_chars: chars,
                output_chars: chars,
                newlines: scan_newlines_mask(input),
            }
        }
        NewlineMode::Cr => {
            if input.as_bytes().contains(&b'\n') {
                let (out, input_chars, output_chars) = translate_cr_mode(input, false);
                TranslatedText {
                    output: Some(out),
                    input_chars,
                    output_chars,
                    newlines: 0,
                }
            } else {
                let chars = text_char_count(input);
                TranslatedText {
                    output: None,
                    input_chars: chars,
                    output_chars: chars,
                    newlines: 0,
                }
            }
        }
        NewlineMode::Crlf => {
            if input.as_bytes().contains(&b'\n') {
                let (out, input_chars, output_chars) = translate_cr_mode(input, true);
                TranslatedText {
                    output: Some(out),
                    input_chars,
                    output_chars,
                    newlines: 0,
                }
            } else {
                let chars = text_char_count(input);
                TranslatedText {
                    output: None,
                    input_chars: chars,
                    output_chars: chars,
                    newlines: 0,
                }
            }
        }
        NewlineMode::Universal => {
            if input
                .as_bytes()
                .iter()
                .any(|&byte| byte == b'\r' || byte == b'\n')
            {
                let (out, input_chars, output_chars, newlines) = translate_universal(input);
                TranslatedText {
                    output: Some(out),
                    input_chars,
                    output_chars,
                    newlines,
                }
            } else {
                let chars = text_char_count(input);
                TranslatedText {
                    output: None,
                    input_chars: chars,
                    output_chars: chars,
                    newlines: 0,
                }
            }
        }
    }
}

fn char_to_byte(text: &str, char_index: usize) -> usize {
    if char_index == 0 {
        return 0;
    }
    text.char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

/// Splices `replacement` into `buffer` at character position `pos`, keeping the
/// tail after the replaced span and padding gaps with NUL characters.
fn write_text_buffer(
    buffer: &mut String,
    char_len: &mut usize,
    pos: usize,
    replacement: &str,
    replacement_chars: usize,
) -> usize {
    if replacement.is_empty() {
        return pos;
    }
    let mut position = pos;
    if position > *char_len {
        let pad = position - *char_len;
        for _ in 0..pad {
            buffer.push('\0');
        }
        *char_len = position;
    }
    let end = position.saturating_add(replacement_chars);
    if position == *char_len {
        buffer.push_str(replacement);
        *char_len += replacement_chars;
    } else if end >= *char_len {
        let start_byte = char_to_byte(buffer, position);
        buffer.truncate(start_byte);
        buffer.push_str(replacement);
        *char_len = end;
    } else {
        let start_byte = char_to_byte(buffer, position);
        let end_byte = char_to_byte(buffer, end);
        buffer.replace_range(start_byte..end_byte, replacement);
        *char_len = *char_len - (end - position) + replacement_chars;
    }
    position = end;
    position
}

fn text_chars_slice(text: &str, start: usize, end: usize) -> String {
    if end <= start {
        return String::new();
    }
    let start_byte = char_to_byte(text, start);
    let end_byte = char_to_byte(text, end);
    text[start_byte..end_byte].to_string()
}

fn find_text_line_end(
    text: &str,
    pos: usize,
    max_end: usize,
    mode: NewlineMode,
) -> usize {
    if max_end <= pos {
        return max_end;
    }
    let mut chars = text.char_indices().skip(pos).peekable();
    let mut index = pos;
    while let Some((_, ch)) = chars.next() {
        if index >= max_end {
            break;
        }
        match mode {
            NewlineMode::Lf | NewlineMode::Universal => {
                if ch == '\n' {
                    return index + 1;
                }
            }
            NewlineMode::Cr => {
                if ch == '\r' {
                    return index + 1;
                }
            }
            NewlineMode::Crlf => {
                if ch == '\r'
                    && index + 1 < max_end
                    && chars.peek().is_some_and(|(_, next)| *next == '\n')
                {
                    return index + 2;
                }
            }
            NewlineMode::Untranslated => {
                if ch == '\r' {
                    if index + 1 < max_end
                        && chars.peek().is_some_and(|(_, next)| *next == '\n')
                    {
                        return index + 2;
                    }
                    return index + 1;
                }
                if ch == '\n' {
                    return index + 1;
                }
            }
        }
        index += 1;
    }
    max_end
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum MemIoOp {
    Init = 0,
    Write,
    Read,
    Read1,
    Readinto,
    Readline,
    Readlines,
    Getvalue,
    Getbuffer,
    Seek,
    Tell,
    Truncate,
    Close,
    Flush,
    Fileno,
    Readable,
    Writable,
    Seekable,
    Enter,
    Exit,
    Iter,
    Next,
    Getstate,
    Setstate,
}

impl MemIoOp {
    fn bit(self) -> u64 {
        1u64 << (self as u8)
    }
}

fn bytes_io_op(method: &str) -> Option<MemIoOp> {
    Some(match method {
        "__init__" => MemIoOp::Init,
        "write" => MemIoOp::Write,
        "read" => MemIoOp::Read,
        "read1" => MemIoOp::Read1,
        "readinto" => MemIoOp::Readinto,
        "readline" => MemIoOp::Readline,
        "readlines" => MemIoOp::Readlines,
        "getvalue" => MemIoOp::Getvalue,
        "getbuffer" => MemIoOp::Getbuffer,
        "seek" => MemIoOp::Seek,
        "tell" => MemIoOp::Tell,
        "truncate" => MemIoOp::Truncate,
        "close" => MemIoOp::Close,
        "flush" => MemIoOp::Flush,
        "fileno" => MemIoOp::Fileno,
        "readable" => MemIoOp::Readable,
        "writable" => MemIoOp::Writable,
        "seekable" => MemIoOp::Seekable,
        "__enter__" => MemIoOp::Enter,
        "__exit__" => MemIoOp::Exit,
        "__iter__" => MemIoOp::Iter,
        "__next__" => MemIoOp::Next,
        "__getstate__" => MemIoOp::Getstate,
        "__setstate__" => MemIoOp::Setstate,
        _ => return None,
    })
}

fn string_io_op(method: &str) -> Option<MemIoOp> {
    Some(match method {
        "__init__" => MemIoOp::Init,
        "write" => MemIoOp::Write,
        "read" => MemIoOp::Read,
        "readline" => MemIoOp::Readline,
        "readlines" => MemIoOp::Readlines,
        "getvalue" => MemIoOp::Getvalue,
        "seek" => MemIoOp::Seek,
        "tell" => MemIoOp::Tell,
        "truncate" => MemIoOp::Truncate,
        "close" => MemIoOp::Close,
        "flush" => MemIoOp::Flush,
        "fileno" => MemIoOp::Fileno,
        "readable" => MemIoOp::Readable,
        "writable" => MemIoOp::Writable,
        "seekable" => MemIoOp::Seekable,
        "__enter__" => MemIoOp::Enter,
        "__exit__" => MemIoOp::Exit,
        "__iter__" => MemIoOp::Iter,
        "__next__" => MemIoOp::Next,
        "__getstate__" => MemIoOp::Getstate,
        "__setstate__" => MemIoOp::Setstate,
        _ => return None,
    })
}

fn bytes_io_arity(op: MemIoOp, argc: usize) -> bool {
    match op {
        MemIoOp::Init => argc <= 1,
        MemIoOp::Write | MemIoOp::Readinto | MemIoOp::Setstate => argc == 1,
        MemIoOp::Read
        | MemIoOp::Read1
        | MemIoOp::Readline
        | MemIoOp::Readlines
        | MemIoOp::Truncate => argc <= 1,
        MemIoOp::Seek => (1..=2).contains(&argc),
        MemIoOp::Exit => argc == 3,
        MemIoOp::Getvalue
        | MemIoOp::Getbuffer
        | MemIoOp::Tell
        | MemIoOp::Close
        | MemIoOp::Flush
        | MemIoOp::Readable
        | MemIoOp::Writable
        | MemIoOp::Seekable
        | MemIoOp::Enter
        | MemIoOp::Iter
        | MemIoOp::Next
        | MemIoOp::Getstate => argc == 0,
        MemIoOp::Fileno => argc == 0,
    }
}

fn string_io_arity(op: MemIoOp, argc: usize) -> bool {
    match op {
        MemIoOp::Init => argc <= 2,
        MemIoOp::Write | MemIoOp::Setstate => argc == 1,
        MemIoOp::Read
        | MemIoOp::Readline
        | MemIoOp::Readlines
        | MemIoOp::Truncate => argc <= 1,
        MemIoOp::Seek => (1..=2).contains(&argc),
        MemIoOp::Exit => argc == 3,
        MemIoOp::Getvalue
        | MemIoOp::Tell
        | MemIoOp::Close
        | MemIoOp::Flush
        | MemIoOp::Fileno
        | MemIoOp::Readable
        | MemIoOp::Writable
        | MemIoOp::Seekable
        | MemIoOp::Enter
        | MemIoOp::Iter
        | MemIoOp::Next
        | MemIoOp::Getstate => argc == 0,
        MemIoOp::Read1 | MemIoOp::Readinto | MemIoOp::Getbuffer => false,
    }
}

static BYTES_IO_NATIVE_METHODS: &[(&str, &str, MemIoOp)] = &[
    ("__init__", "BytesIO.__init__", MemIoOp::Init),
    ("write", "BytesIO.write", MemIoOp::Write),
    ("read", "BytesIO.read", MemIoOp::Read),
    ("read1", "BytesIO.read1", MemIoOp::Read1),
    ("readinto", "BytesIO.readinto", MemIoOp::Readinto),
    ("readline", "BytesIO.readline", MemIoOp::Readline),
    ("readlines", "BytesIO.readlines", MemIoOp::Readlines),
    ("getvalue", "BytesIO.getvalue", MemIoOp::Getvalue),
    ("getbuffer", "BytesIO.getbuffer", MemIoOp::Getbuffer),
    ("seek", "BytesIO.seek", MemIoOp::Seek),
    ("tell", "BytesIO.tell", MemIoOp::Tell),
    ("truncate", "BytesIO.truncate", MemIoOp::Truncate),
    ("close", "BytesIO.close", MemIoOp::Close),
    ("flush", "BytesIO.flush", MemIoOp::Flush),
    ("fileno", "BytesIO.fileno", MemIoOp::Fileno),
    ("readable", "BytesIO.readable", MemIoOp::Readable),
    ("writable", "BytesIO.writable", MemIoOp::Writable),
    ("seekable", "BytesIO.seekable", MemIoOp::Seekable),
    ("__enter__", "BytesIO.__enter__", MemIoOp::Enter),
    ("__exit__", "BytesIO.__exit__", MemIoOp::Exit),
    ("__iter__", "BytesIO.__iter__", MemIoOp::Iter),
    ("__next__", "BytesIO.__next__", MemIoOp::Next),
    ("__getstate__", "BytesIO.__getstate__", MemIoOp::Getstate),
    ("__setstate__", "BytesIO.__setstate__", MemIoOp::Setstate),
];

static STRING_IO_NATIVE_METHODS: &[(&str, &str, MemIoOp)] = &[
    ("__init__", "StringIO.__init__", MemIoOp::Init),
    ("write", "StringIO.write", MemIoOp::Write),
    ("read", "StringIO.read", MemIoOp::Read),
    ("readline", "StringIO.readline", MemIoOp::Readline),
    ("readlines", "StringIO.readlines", MemIoOp::Readlines),
    ("getvalue", "StringIO.getvalue", MemIoOp::Getvalue),
    ("seek", "StringIO.seek", MemIoOp::Seek),
    ("tell", "StringIO.tell", MemIoOp::Tell),
    ("truncate", "StringIO.truncate", MemIoOp::Truncate),
    ("close", "StringIO.close", MemIoOp::Close),
    ("flush", "StringIO.flush", MemIoOp::Flush),
    ("fileno", "StringIO.fileno", MemIoOp::Fileno),
    ("readable", "StringIO.readable", MemIoOp::Readable),
    ("writable", "StringIO.writable", MemIoOp::Writable),
    ("seekable", "StringIO.seekable", MemIoOp::Seekable),
    ("__enter__", "StringIO.__enter__", MemIoOp::Enter),
    ("__exit__", "StringIO.__exit__", MemIoOp::Exit),
    ("__iter__", "StringIO.__iter__", MemIoOp::Iter),
    ("__next__", "StringIO.__next__", MemIoOp::Next),
    ("__getstate__", "StringIO.__getstate__", MemIoOp::Getstate),
    ("__setstate__", "StringIO.__setstate__", MemIoOp::Setstate),
];

fn memio_native_entry_matches(class: i64, name: &str, native: &'static str) -> bool {
    matches!(
        value::class_lookup(class, name),
        Some(value::ClassEntry::Method(hydro_ir::MethodKind::Normal, function))
            if value::function_native_name(function) == Some(native)
    )
}

fn bytes_io_methods_mask() -> u64 {
    let epoch = value::class_epoch();
    if BYTES_IO_CACHE.epoch.load(MemIoOrdering::Acquire) == epoch {
        return BYTES_IO_CACHE.mask.load(MemIoOrdering::Acquire);
    }
    let mut mask = 0u64;
    if let Some(class) = BYTES_IO_CACHE.cached() {
        for &(name, native, op) in BYTES_IO_NATIVE_METHODS {
            if memio_native_entry_matches(class, name, native) {
                mask |= op.bit();
            }
        }
    }
    BYTES_IO_CACHE.mask.store(mask, MemIoOrdering::Relaxed);
    BYTES_IO_CACHE.epoch.store(epoch, MemIoOrdering::Release);
    mask
}

fn string_io_methods_mask() -> u64 {
    let epoch = value::class_epoch();
    if STRING_IO_CACHE.epoch.load(MemIoOrdering::Acquire) == epoch {
        return STRING_IO_CACHE.mask.load(MemIoOrdering::Acquire);
    }
    let mut mask = 0u64;
    if let Some(class) = STRING_IO_CACHE.cached() {
        for &(name, native, op) in STRING_IO_NATIVE_METHODS {
            if memio_native_entry_matches(class, name, native) {
                mask |= op.bit();
            }
        }
    }
    STRING_IO_CACHE.mask.store(mask, MemIoOrdering::Relaxed);
    STRING_IO_CACHE.epoch.store(epoch, MemIoOrdering::Release);
    mask
}

fn bytes_io_method_valid(op: MemIoOp) -> bool {
    bytes_io_methods_mask() & op.bit() != 0
}

fn string_io_method_valid(op: MemIoOp) -> bool {
    string_io_methods_mask() & op.bit() != 0
}

pub(crate) fn memio_plain_method(obj: i64, method: &str) -> bool {
    let Some(class) = value::instance_class_value(obj) else {
        return false;
    };
    if BYTES_IO_CACHE.exact(class) {
        let Some(op) = bytes_io_op(method) else {
            return false;
        };
        return bytes_io_method_valid(op);
    }
    if STRING_IO_CACHE.exact(class) {
        let Some(op) = string_io_op(method) else {
            return false;
        };
        return string_io_method_valid(op);
    }
    false
}

pub(crate) fn memio_try_call(
    obj: i64,
    method: &str,
    argc: usize,
    argv: *const i64,
) -> Option<i64> {
    let class = value::instance_class_value(obj)?;
    let bytes_exact = BYTES_IO_CACHE.exact(class);
    let text_exact = !bytes_exact && STRING_IO_CACHE.exact(class);
    if !bytes_exact && !text_exact {
        return None;
    }
    let op = if bytes_exact {
        bytes_io_op(method)?
    } else {
        string_io_op(method)?
    };
    let valid = if bytes_exact {
        bytes_io_method_valid(op)
    } else {
        string_io_method_valid(op)
    };
    if !valid {
        return None;
    }
    let arity_ok = if bytes_exact {
        bytes_io_arity(op, argc)
    } else {
        string_io_arity(op, argc)
    };
    if !arity_ok || argc > 7 {
        return None;
    }
    if argc > 0 && argv.is_null() {
        return None;
    }
    let mut buffer = [NONE; 8];
    buffer[0] = obj;
    if argc > 0 {
        // SAFETY: argc and argv come from the method binder's argv buffer, and
        // the arity table bounds argc to at most 3.
        let args = unsafe { std::slice::from_raw_parts(argv, argc) };
        buffer[1..=argc].copy_from_slice(args);
    }
    let call_args = &buffer[..argc + 1];
    Some(if bytes_exact {
        bytes_io_method(method, call_args)
    } else {
        string_io_method(method, call_args)
    })
}

pub(crate) fn memio_export_len(obj: i64) -> Option<usize> {
    if !memio_bytes_instance(obj) {
        return None;
    }
    let Some(handle) = memio_state_handle(obj) else {
        return Some(0);
    };
    let length = match value::memio_state_mut(handle) {
        Some(state) => match &state.payload {
            MemIoPayload::Bytes(bytes) => bytes.len(),
            _ => 0,
        },
        None => 0,
    };
    Some(length)
}

pub(crate) fn memio_export_snapshot(obj: i64) -> Option<Vec<u8>> {
    if !memio_bytes_instance(obj) {
        return None;
    }
    let Some(handle) = memio_state_handle(obj) else {
        return Some(Vec::new());
    };
    let snapshot = match value::memio_state_mut(handle) {
        Some(state) => match &state.payload {
            MemIoPayload::Bytes(bytes) => bytes.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    Some(snapshot)
}

pub(crate) fn memio_export_write(obj: i64, offset: usize, data: &[u8]) -> bool {
    if !memio_bytes_instance(obj) {
        return false;
    }
    let Some(handle) = memio_state_handle(obj) else {
        return offset == 0 && data.is_empty();
    };
    let Some(mut state) = value::memio_state_mut(handle) else {
        return false;
    };
    let MemIoPayload::Bytes(bytes) = &mut state.payload else {
        return false;
    };
    let Some(end) = offset.checked_add(data.len()) else {
        return false;
    };
    if end > bytes.len() {
        return false;
    }
    bytes[offset..end].copy_from_slice(data);
    true
}

/// Whether a memio state or legacy attribute stream is closed.
fn io_closed_flag(instance: i64) -> bool {
    if let Some(handle) = memio_state_handle(instance) {
        return value::memio_state_mut(handle)
            .map(|state| state.closed)
            .unwrap_or(false);
    }
    value::instance_attr(instance, IO_CLOSED) == Some(TRUE)
}

/// Raises `ValueError` when an in-memory stream has been closed.
pub(crate) fn io_open_check(instance: i64) -> Option<i64> {
    if io_closed_flag(instance) {
        Some(raise_closed_file())
    } else {
        None
    }
}

fn raise_closed_file() -> i64 {
    exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.")
}

fn memio_check_open_handle(handle: i64) -> Option<i64> {
    let closed = value::memio_state_mut(handle)
        .map(|state| state.closed)
        .unwrap_or(false);
    if closed {
        Some(raise_closed_file())
    } else {
        None
    }
}

fn io_store(instance: i64, name: &str, value: i64) {
    let roots = heap::root_values(&[value]);
    value::instance_setattr(instance, name.to_string(), value);
    heap::release_roots(roots);
}

enum DataSnapshot {
    Bytes(Vec<u8>),
    Text(String),
    None,
}

pub(crate) fn io_data(instance: i64) -> i64 {
    if let Some(handle) = memio_state_handle(instance) {
        let snapshot = match value::memio_state_mut(handle) {
            Some(state) => match &state.payload {
                MemIoPayload::Bytes(bytes) => DataSnapshot::Bytes(bytes.clone()),
                MemIoPayload::Text { text, .. } => DataSnapshot::Text(text.clone()),
            },
            None => DataSnapshot::None,
        };
        return match snapshot {
            DataSnapshot::Bytes(bytes) => value::bytes_new(bytes),
            DataSnapshot::Text(text) => value::str_alloc(text),
            DataSnapshot::None => NONE,
        };
    }
    if memio_bytes_instance(instance) {
        return value::bytes_new(Vec::new());
    }
    if string_io_instance(instance) {
        return value::str_alloc(String::new());
    }
    NONE
}

pub(crate) fn io_pos(instance: i64) -> usize {
    if let Some(handle) = memio_state_handle(instance) {
        return value::memio_state_mut(handle)
            .map(|state| state.pos)
            .unwrap_or(0);
    }
    0
}

pub(crate) fn io_set_pos(instance: i64, pos: usize) {
    if let Some(handle) = memio_state_handle(instance) {
        if let Some(mut state) = value::memio_state_mut(handle) {
            state.pos = pos;
        }
        return;
    }
    if let Some(handle) = memio_ensure_state(instance) {
        if let Some(mut state) = value::memio_state_mut(handle) {
            state.pos = pos;
        }
    }
}

/// Replaces the readable payload of a memio stream (used by
/// `tempfile.SpooledTemporaryFile`).
pub(crate) fn io_replace_data(instance: i64, value: i64) -> bool {
    if memio_bytes_instance(instance) {
        let Some(data) = value::as_bytes(value) else {
            return false;
        };
        let bytes = data.to_vec();
        if let Some(handle) = memio_state_handle(instance) {
            if let Some(mut state) = value::memio_state_mut(handle) {
                return match &mut state.payload {
                    MemIoPayload::Bytes(existing) => {
                        *existing = bytes;
                        true
                    }
                    _ => false,
                };
            }
        }
        return memio_create_state(instance, MemIoState::bytes(bytes)).is_some();
    }
    if string_io_instance(instance) {
        let Some(text) = value::as_str(value) else {
            return false;
        };
        let text = text.to_string();
        let len = text_char_count(&text);
        if let Some(handle) = memio_state_handle(instance) {
            if let Some(mut state) = value::memio_state_mut(handle) {
                return match &mut state.payload {
                    MemIoPayload::Text {
                        text: existing,
                        char_len,
                    } => {
                        *existing = text;
                        *char_len = len;
                        true
                    }
                    _ => false,
                };
            }
        }
        return memio_create_state(
            instance,
            MemIoState::text(text, len, NewlineMode::Lf, 0),
        )
        .is_some();
    }
    false
}

fn io_size_arg(value: i64) -> Result<i64, i64> {
    if let Some(size) = container::index_or_none(value) {
        return Ok(size);
    }
    if exc::pending() {
        return Err(NONE);
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "argument should be integer or None, not '{}'",
            value::type_name(value)
        ),
    ))
}

fn memio_is_big_integer(value: i64) -> bool {
    value::as_bigint(value).is_some()
        || value::scalar_payload(value).is_some_and(|payload| value::as_bigint(payload).is_some())
}

fn memio_size_arg(value: i64, overflow: &str) -> Result<i64, i64> {
    if let Some(integer) = value::as_integer(value) {
        return Ok(integer);
    }
    if memio_is_big_integer(value) {
        return Err(exc::raise_with_message(OVERFLOW_ERROR, overflow));
    }
    io_size_arg(value)
}

/// A read/truncate-style size argument. Plain ints and `None` are converted
/// without allocation or user code so the conversion can run while the state
/// guard is held; anything else is deferred to [`memio_size_arg`] after the
/// guard is released.
enum MemioSizeQuick {
    Ready(i64),
    Deferred(i64),
}

fn memio_size_quick(arg: Option<i64>) -> MemioSizeQuick {
    match arg {
        None | Some(NONE) => MemioSizeQuick::Ready(-1),
        Some(value) => match value::as_integer(value) {
            Some(integer) => MemioSizeQuick::Ready(integer),
            None => MemioSizeQuick::Deferred(value),
        },
    }
}

fn bytes_truncate_arg(value: i64) -> Result<i64, i64> {
    if let Some(integer) = value::as_integer(value) {
        return Ok(integer);
    }
    if memio_is_big_integer(value) {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C long",
        ));
    }
    if let Some(integer) = container::index_or_none(value) {
        return Ok(integer);
    }
    if exc::pending() {
        return Err(NONE);
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "'{}' object cannot be interpreted as an integer",
            value::type_name(value)
        ),
    ))
}

/// `io` seek offset parsing without raising: a heap `BigInt` is an integer
/// but does not fit the platform position type, so it raises `OverflowError`
/// like CPython rather than the generic "expected integer" `TypeError`.
#[derive(Clone, Copy)]
enum MemioSeekError {
    MissingPos,
    Overflow,
    Type(i64),
    InvalidWhence { whence: i64, text: bool },
    Negative { offset: i64, text: bool },
    NonzeroRelative,
}

fn memio_seek_parse_error(value: i64) -> MemioSeekError {
    if value::as_bigint(value).is_some() {
        MemioSeekError::Overflow
    } else {
        MemioSeekError::Type(value)
    }
}

fn memio_seek_parse(
    offset_arg: Option<i64>,
    whence_arg: Option<i64>,
    text: bool,
) -> Result<(i64, i64), MemioSeekError> {
    let offset = match offset_arg {
        None => return Err(MemioSeekError::MissingPos),
        Some(value) => match value::as_integer(value) {
            Some(offset) => offset,
            None => return Err(memio_seek_parse_error(value)),
        },
    };
    let whence = match whence_arg {
        None => 0,
        Some(value) => match value::as_integer(value) {
            Some(whence) => whence,
            None => return Err(memio_seek_parse_error(value)),
        },
    };
    if !(0..=2).contains(&whence) {
        return Err(MemioSeekError::InvalidWhence { whence, text });
    }
    Ok((offset, whence))
}

fn memio_seek_target(
    offset: i64,
    whence: i64,
    pos: usize,
    length: usize,
    text: bool,
) -> Result<i64, MemioSeekError> {
    if text && offset != 0 && (whence == 1 || whence == 2) {
        return Err(MemioSeekError::NonzeroRelative);
    }
    let base = match whence {
        0 => 0,
        1 => pos as i64,
        _ => length as i64,
    };
    let target = base.saturating_add(offset);
    if target < 0 {
        if whence == 0 {
            return Err(MemioSeekError::Negative { offset, text });
        }
        return Ok(0);
    }
    Ok(target)
}

fn memio_raise_seek_error(error: MemioSeekError) -> i64 {
    match error {
        MemioSeekError::MissingPos => {
            exc::raise_with_message(TYPE_ERROR, "seek() missing required argument 'pos'")
        }
        MemioSeekError::Overflow => exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C ssize_t",
        ),
        MemioSeekError::Type(value) => exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "'{}' object cannot be interpreted as an integer",
                value::type_name(value)
            ),
        ),
        MemioSeekError::InvalidWhence { whence, text } => {
            if text {
                exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("Invalid whence ({whence}, should be 0, 1 or 2)"),
                )
            } else {
                exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("invalid whence ({whence}, should be 0, 1 or 2)"),
                )
            }
        }
        MemioSeekError::Negative { offset, text } => {
            if text {
                exc::raise_with_message(VALUE_ERROR, &format!("Negative seek position {offset}"))
            } else {
                exc::raise_with_message(VALUE_ERROR, &format!("negative seek value {offset}"))
            }
        }
        MemioSeekError::NonzeroRelative => exc::raise_with_message(
            exc::OS_ERROR,
            "Can't do nonzero cur-relative seeks",
        ),
    }
}

fn io_seek_value(
    instance: i64,
    offset_arg: Option<i64>,
    whence_arg: Option<i64>,
    text: bool,
) -> i64 {
    let parsed = memio_seek_parse(offset_arg, whence_arg, text);
    if let Some(handle) = memio_state_handle(instance) {
        if let Some(mut state) = value::memio_state_mut(handle) {
            if state.closed {
                drop(state);
                return raise_closed_file();
            }
            let (offset, whence) = match parsed {
                Ok(pair) => pair,
                Err(error) => {
                    drop(state);
                    return memio_raise_seek_error(error);
                }
            };
            let pos = state.pos;
            let length = if text {
                match &state.payload {
                    MemIoPayload::Text { char_len, .. } => *char_len,
                    _ => 0,
                }
            } else {
                match &state.payload {
                    MemIoPayload::Bytes(bytes) => bytes.len(),
                    _ => 0,
                }
            };
            let target = match memio_seek_target(offset, whence, pos, length, text) {
                Ok(target) => target,
                Err(error) => {
                    drop(state);
                    return memio_raise_seek_error(error);
                }
            };
            state.pos = usize::try_from(target).unwrap_or(0);
            drop(state);
            return ops::int_result(target);
        }
        return match parsed {
            Ok((offset, whence)) => match memio_seek_target(offset, whence, 0, 0, text) {
                Ok(target) => ops::int_result(target),
                Err(error) => memio_raise_seek_error(error),
            },
            Err(error) => memio_raise_seek_error(error),
        };
    }
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    match parsed {
        Ok((offset, whence)) => match memio_seek_target(offset, whence, 0, 0, text) {
            Ok(target) => {
                io_set_pos(instance, usize::try_from(target).unwrap_or(0));
                ops::int_result(target)
            }
            Err(error) => memio_raise_seek_error(error),
        },
        Err(error) => memio_raise_seek_error(error),
    }
}

fn io_tell(instance: i64) -> i64 {
    if let Some(handle) = memio_state_handle(instance) {
        if let Some(state) = value::memio_state_mut(handle) {
            if state.closed {
                drop(state);
                return raise_closed_file();
            }
            let pos = state.pos;
            drop(state);
            return ops::int_result(pos as i64);
        }
        return ops::int_result(0);
    }
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    ops::int_result(0)
}

fn raise_buffer_exports() -> i64 {
    exc::raise_with_message(
        exc::BUFFER_ERROR,
        "Existing exports of data: object cannot be re-sized",
    )
}

fn io_close(instance: i64) -> i64 {
    let bytes = memio_bytes_instance(instance);
    let text = !bytes && string_io_instance(instance);
    let handle = memio_state_handle(instance);
    if handle.is_some() || bytes || text {
        if bytes && value::buffer_has_exports(instance) {
            return raise_buffer_exports();
        }
        let handle = handle.or_else(|| memio_ensure_state(instance));
        if let Some(handle) = handle {
            if let Some(mut state) = value::memio_state_mut(handle) {
                state.closed = true;
            }
        }
        return NONE;
    }
    io_store(instance, IO_CLOSED, TRUE);
    NONE
}

fn io_enter(instance: i64) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    instance
}

fn io_exit(instance: i64) -> i64 {
    io_close(instance);
    value::FALSE
}

/// `io.IOBase.__enter__`: the context manager is the stream itself.
fn io_base_enter(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return NONE;
    };
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    instance
}

/// `io.IOBase.__exit__`: close the stream through its own `close` method, like
/// CPython's `IOBase.__exit__` (`self.close()`), and let exceptions propagate
/// by returning `None`.
fn io_base_exit(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return NONE;
    };
    let close = crate::core::methods::getattr(instance, b"close".as_ptr(), 5);
    if exc::pending() {
        return NONE;
    }
    if close != NONE {
        let _ = crate::core::builtins::call(close, 0, std::ptr::null());
    }
    NONE
}

/// `io.IOBase.close`: mark the stream closed. Subclasses that own resources
/// override this and call `super().close()` after finalizing.
fn io_base_close(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return NONE;
    };
    io_close(instance)
}

/// `io.IOBase.readlines(hint=-1)`: repeatedly call the subclass's own
/// `readline` until it reports end of stream.
fn io_base_readlines(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return NONE;
    };
    let hint = args.get(1).copied().unwrap_or(NONE);
    let hint = value::as_integer(hint).filter(|value| *value >= 0);
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    let mut total = 0i64;
    loop {
        let line = crate::core::methods::call(
            instance,
            b"readline".as_ptr(),
            8,
            0,
            std::ptr::null(),
        );
        if exc::pending() {
            heap::release_roots(roots);
            return line;
        }
        let length = if let Some(text) = value::as_str(line) {
            if text.is_empty() {
                break;
            }
            text.len() as i64
        } else if let Some(bytes) = value::as_bytes(line) {
            if bytes.is_empty() {
                break;
            }
            bytes.len() as i64
        } else {
            0
        };
        if let Some(mut items) = value::list_items_mut(result) {
            items.push(line);
            crate::heap::write_barrier_edge(result, line);
        }
        total += length;
        if hint.is_some_and(|limit| total >= limit) {
            break;
        }
    }
    heap::release_roots(roots);
    result
}

/// `io.IOBase.closed` property: the closed flag a subclass sets through
/// `close()`; open streams report `False`.
fn io_base_closed(args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return FALSE;
    };
    value::bool_value(io_closed_flag(instance))
}

fn io_probe(instance: i64) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    TRUE
}

fn newlines_value(mode: NewlineMode, mask: u8) -> i64 {
    if !mode.tracks_newlines() || mask == 0 {
        return NONE;
    }
    let mut names: Vec<&'static str> = Vec::with_capacity(3);
    if mask & 1 != 0 {
        names.push("\r");
    }
    if mask & 2 != 0 {
        names.push("\n");
    }
    if mask & 4 != 0 {
        names.push("\r\n");
    }
    match names.as_slice() {
        [] => NONE,
        [only] => value::str_from_bytes(only.as_bytes()),
        _ => {
            let mark = heap::root_values(&[]);
            let mut items = Vec::with_capacity(names.len());
            for &name in &names {
                let item = value::str_from_bytes(name.as_bytes());
                heap::push_scoped_root(item);
                items.push(item);
            }
            let tuple = value::tuple_new(items);
            heap::release_roots(mark);
            tuple
        }
    }
}

/// Builds a fresh dict of the instance's visible user attributes, or `None`.
/// The caller must hold a root marker covering `instance`; allocated keys and
/// the dict stay on the scoped root stack until that marker is released.
fn memio_attrs_dict(instance: i64) -> i64 {
    let Some(pairs) = value::instance_visible_pairs(instance) else {
        return NONE;
    };
    if pairs.is_empty() {
        return NONE;
    }
    let mut entries = Vec::with_capacity(pairs.len());
    for (name, item) in pairs {
        let key = value::str_alloc(name);
        heap::push_scoped_root(key);
        entries.push((key, item));
    }
    value::dict_new(entries)
}

/// Copies the string keys of a `__setstate__` attribute dict onto `instance`.
/// Non-string keys are kept in the live instance dictionary when possible.
fn memio_restore_attrs(instance: i64, attrs: i64) {
    if attrs == NONE {
        return;
    }
    let Some(pairs) = value::as_dict(attrs) else {
        return;
    };
    let snapshot: Vec<(i64, i64)> = pairs.to_vec();
    let mark = heap::root_values(&[instance, attrs]);
    for (key, item) in snapshot {
        if let Some(name) = value::as_str(key) {
            if name.starts_with('\u{0}') {
                continue;
            }
            value::instance_setattr_str(instance, name, item);
        } else if let Some(dictionary) = value::instance_dict(instance) {
            crate::core::container::dict_set(dictionary, key, item);
            if exc::pending() {
                break;
            }
        } else {
            exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "attribute name must be string, not '{}'",
                    value::type_name(key)
                ),
            );
            break;
        }
    }
    heap::release_roots(mark);
}

fn bytes_state_pos(value: i64) -> Result<usize, i64> {
    if let Some(pos) = value::as_integer(value) {
        if pos < 0 {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "position value cannot be negative",
            ));
        }
        return Ok(usize::try_from(pos).unwrap_or(usize::MAX));
    }
    if memio_is_big_integer(value) {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C ssize_t",
        ));
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "second item of state must be an integer, not {}",
            value::type_name(value)
        ),
    ))
}

fn string_state_pos(value: i64) -> Result<usize, i64> {
    if let Some(pos) = value::as_integer(value) {
        if pos < 0 {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "position value cannot be negative",
            ));
        }
        return Ok(usize::try_from(pos).unwrap_or(usize::MAX));
    }
    if memio_is_big_integer(value) {
        return Err(exc::raise_with_message(
            OVERFLOW_ERROR,
            "Python int too large to convert to C ssize_t",
        ));
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "third item of state must be an integer, got {}",
            value::type_name(value)
        ),
    ))
}

/// `io.StringIO(initial_value="", newline="\n")`.
fn string_io_new(args: &[i64]) -> i64 {
    let instance = value::instance_new(string_io_class());
    string_io_init(
        instance,
        args.first().copied(),
        args.get(1).copied(),
    )
}

fn string_io_init(
    instance: i64,
    initial: Option<i64>,
    newline: Option<i64>,
) -> i64 {
    let roots = heap::root_values(&[instance]);
    let result = string_io_init_attrs(instance, initial, newline);
    heap::release_roots(roots);
    result
}

fn string_io_init_attrs(
    instance: i64,
    initial: Option<i64>,
    newline: Option<i64>,
) -> i64 {
    let raw = match initial {
        None | Some(NONE) => String::new(),
        Some(value) => match value::as_str(value) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "initial_value must be str or None, not {}",
                        value::type_name(value)
                    ),
                )
            }
        },
    };
    let mode = match newline {
        None => NewlineMode::Lf,
        Some(value) => match decode_newline(value) {
            Ok(mode) => mode,
            Err(error) => return error,
        },
    };
    let translated = translate_text_for_mode(&raw, mode);
    let output_chars = translated.output_chars;
    let newlines = translated.newlines;
    let text = translated.output.unwrap_or(raw);
    let state = MemIoState::text(
        text,
        output_chars,
        mode,
        if mode.tracks_newlines() { newlines } else { 0 },
    );
    memio_replace_state(instance, state);
    instance
}

fn string_io_write_value(instance: i64, value: i64) -> i64 {
    let Some(handle) = memio_ensure_state(instance) else {
        return io_open_check(instance).unwrap_or(NONE);
    };
    let Some(mut state) = value::memio_state_mut(handle) else {
        return NONE;
    };
    if state.closed {
        drop(state);
        return raise_closed_file();
    }
    let Some(input) = value::as_str(value) else {
        drop(state);
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "string argument expected, got '{}'",
                value::type_name(value)
            ),
        );
    };
    let mode = state.newline;
    let position = state.pos;
    let translated = translate_text_for_mode(input, mode);
    let TranslatedText {
        output,
        input_chars,
        output_chars,
        newlines,
    } = translated;
    if mode.tracks_newlines() {
        state.newlines |= newlines;
    }
    let new_pos = {
        let MemIoPayload::Text { text, char_len } = &mut state.payload else {
            return NONE;
        };
        let replacement = output.as_deref().unwrap_or(input);
        write_text_buffer(text, char_len, position, replacement, output_chars)
    };
    state.pos = new_pos;
    drop(state);
    ops::int_result(input_chars as i64)
}

fn string_io_read_value(instance: i64, arg: Option<i64>, line: bool) -> i64 {
    let Some(handle) = memio_ensure_state(instance) else {
        return io_open_check(instance).unwrap_or(NONE);
    };
    match memio_size_quick(arg) {
        MemioSizeQuick::Ready(limit) => {
            let Some(mut state) = value::memio_state_mut(handle) else {
                return NONE;
            };
            if state.closed {
                drop(state);
                return raise_closed_file();
            }
            let Some(result) = string_io_read_in_state(&mut state, limit, line) else {
                return NONE;
            };
            drop(state);
            value::str_alloc(result)
        }
        MemioSizeQuick::Deferred(value) => {
            if let Some(error) = memio_check_open_handle(handle) {
                return error;
            }
            let limit = match memio_size_arg(
                value,
                "cannot fit 'int' into an index-sized integer",
            ) {
                Ok(limit) => limit,
                Err(error) => return error,
            };
            string_io_read_state(handle, limit, line)
        }
    }
}

fn string_io_read_in_state(state: &mut MemIoState, limit: i64, line: bool) -> Option<String> {
    let mode = state.newline;
    let pos = state.pos;
    let limit_usize = if limit < 0 {
        usize::MAX
    } else {
        usize::try_from(limit).unwrap_or(usize::MAX)
    };
    let (result, end) = {
        let MemIoPayload::Text { text, char_len } = &state.payload else {
            return None;
        };
        let len = *char_len;
        if pos >= len || (line && limit_usize == 0) {
            (String::new(), pos)
        } else if line {
            let max_end = len.min(pos.saturating_add(limit_usize));
            let end = find_text_line_end(text, pos, max_end, mode);
            (text_chars_slice(text, pos, end), end)
        } else {
            let end = len.min(pos.saturating_add(limit_usize));
            (text_chars_slice(text, pos, end), end)
        }
    };
    if end > pos {
        state.pos = end;
    }
    Some(result)
}

fn string_io_read_state(handle: i64, limit: i64, line: bool) -> i64 {
    let Some(mut state) = value::memio_state_mut(handle) else {
        return NONE;
    };
    let Some(result) = string_io_read_in_state(&mut state, limit, line) else {
        return NONE;
    };
    drop(state);
    value::str_alloc(result)
}

fn string_io_readlines_value(instance: i64, hint: i64) -> i64 {
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    let hint_limit = usize::try_from(hint).unwrap_or(usize::MAX);
    let mut total = 0usize;
    loop {
        if hint > 0 && total > hint_limit {
            break;
        }
        let line = string_io_read_value(instance, Some(ops::int_result(-1)), true);
        if exc::pending() {
            break;
        }
        let Some(text) = value::as_str(line) else {
            break;
        };
        if text.is_empty() {
            break;
        }
        total = total.saturating_add(text_char_count(text));
        let line_mark = heap::root_values(&[line]);
        container::list_append(result, line);
        heap::release_roots(line_mark);
    }
    heap::release_roots(roots);
    result
}

fn string_io_truncate_value(instance: i64, arg: Option<i64>) -> i64 {
    let quick: Option<Option<i64>> = match arg {
        None | Some(NONE) => Some(None),
        Some(value) => value::as_integer(value).map(Some),
    };
    if let Some(quick) = quick {
        if let Some(handle) = memio_state_handle(instance) {
            if let Some(mut state) = value::memio_state_mut(handle) {
                if state.closed {
                    drop(state);
                    return raise_closed_file();
                }
                let size = match quick {
                    Some(size) => size,
                    None => state.pos as i64,
                };
                if size < 0 {
                    drop(state);
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("Negative size value {size}"),
                    );
                }
                let size_usize = usize::try_from(size).unwrap_or(usize::MAX);
                if let MemIoPayload::Text { text, char_len } = &mut state.payload {
                    if size_usize < *char_len {
                        let end = char_to_byte(text, size_usize);
                        text.truncate(end);
                        *char_len = size_usize;
                    }
                }
                drop(state);
                return ops::int_result(size);
            }
        }
    }
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let size = match arg {
        None => io_pos(instance) as i64,
        Some(value) if value == NONE => io_pos(instance) as i64,
        Some(value) => match memio_size_arg(
            value,
            "cannot fit 'int' into an index-sized integer",
        ) {
            Ok(size) => size,
            Err(error) => return error,
        },
    };
    if size < 0 {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("Negative size value {size}"),
        );
    }
    let size_usize = usize::try_from(size).unwrap_or(usize::MAX);
    if let Some(handle) = memio_ensure_state(instance) {
        if let Some(mut state) = value::memio_state_mut(handle) {
            if let MemIoPayload::Text { text, char_len } = &mut state.payload {
                if size_usize < *char_len {
                    let end = char_to_byte(text, size_usize);
                    text.truncate(end);
                    *char_len = size_usize;
                }
            }
        }
    }
    ops::int_result(size)
}

fn string_io_getstate_value(instance: i64) -> i64 {
    let (text, mode, pos) = if let Some(handle) = memio_state_handle(instance) {
        match value::memio_state_mut(handle) {
            Some(state) => {
                if state.closed {
                    drop(state);
                    return raise_closed_file();
                }
                let text = match &state.payload {
                    MemIoPayload::Text { text, .. } => text.clone(),
                    _ => String::new(),
                };
                (text, state.newline, state.pos)
            }
            None => (String::new(), NewlineMode::Lf, 0),
        }
    } else {
        if let Some(error) = io_open_check(instance) {
            return error;
        }
        (String::new(), NewlineMode::Lf, 0)
    };
    let mark = heap::root_values(&[instance]);
    let value_val = value::str_alloc(text);
    heap::push_scoped_root(value_val);
    let newline_val = match mode.state_text() {
        Some(text) => {
            let item = value::str_from_bytes(text.as_bytes());
            heap::push_scoped_root(item);
            item
        }
        None => NONE,
    };
    let pos_val = ops::int_result(i64::try_from(pos).unwrap_or(i64::MAX));
    heap::push_scoped_root(pos_val);
    let attrs = memio_attrs_dict(instance);
    heap::push_scoped_root(attrs);
    let result = value::tuple_new(vec![value_val, newline_val, pos_val, attrs]);
    heap::release_roots(mark);
    result
}

fn string_io_setstate_value(instance: i64, state: i64) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let Some(items) = value::as_tuple(state) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "_io.StringIO.__setstate__ argument should be 4-tuple, got {}",
                value::type_name(state)
            ),
        );
    };
    if items.len() < 4 {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_io.StringIO.__setstate__ argument should be 4-tuple, got tuple",
        );
    }
    let text = if items[0] == NONE {
        String::new()
    } else {
        match value::as_str(items[0]) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "initial_value must be str or None, not {}",
                        value::type_name(items[0])
                    ),
                )
            }
        }
    };
    let mode = match decode_newline(items[1]) {
        Ok(mode) => mode,
        Err(error) => return error,
    };
    let pos = match string_state_pos(items[2]) {
        Ok(pos) => pos,
        Err(error) => return error,
    };
    let attrs = items[3];
    if attrs != NONE && value::dict_data(attrs).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "fourth item of state should be a dict, got a {}",
                value::type_name(attrs)
            ),
        );
    }
    let newlines = if mode.tracks_newlines() {
        scan_newlines_mask(&text)
    } else {
        0
    };
    let char_len = text_char_count(&text);
    let mut state = MemIoState::text(text, char_len, mode, newlines);
    state.pos = pos;
    memio_replace_state(instance, state);
    memio_restore_attrs(instance, attrs);
    NONE
}

fn string_io_readlines_op(instance: i64, arg: Option<i64>) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let hint = match arg {
        None | Some(NONE) => -1,
        Some(value) => match memio_size_arg(
            value,
            "cannot fit 'int' into an index-sized integer",
        ) {
            Ok(hint) => hint,
            Err(error) => return error,
        },
    };
    string_io_readlines_value(instance, hint)
}

fn string_io_getvalue_value(instance: i64) -> i64 {
    let text = if let Some(handle) = memio_state_handle(instance) {
        match value::memio_state_mut(handle) {
            Some(state) => {
                if state.closed {
                    drop(state);
                    return raise_closed_file();
                }
                match &state.payload {
                    MemIoPayload::Text { text, .. } => text.clone(),
                    _ => String::new(),
                }
            }
            None => String::new(),
        }
    } else {
        if let Some(error) = io_open_check(instance) {
            return error;
        }
        String::new()
    };
    value::str_alloc(text)
}

fn string_io_newlines_value(instance: i64) -> i64 {
    let (mode, mask) = if let Some(handle) = memio_state_handle(instance) {
        match value::memio_state_mut(handle) {
            Some(state) => {
                if state.closed {
                    drop(state);
                    return raise_closed_file();
                }
                (state.newline, state.newlines)
            }
            None => (NewlineMode::Lf, 0),
        }
    } else {
        if let Some(error) = io_open_check(instance) {
            return error;
        }
        (NewlineMode::Lf, 0)
    };
    newlines_value(mode, mask)
}

fn string_io_next_value(instance: i64) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let line = string_io_read_value(instance, Some(ops::int_result(-1)), true);
    if exc::pending() {
        return line;
    }
    match value::as_str(line) {
        Some("") => exc::raise_with_message(exc::STOP_ITERATION, ""),
        _ => line,
    }
}

fn string_io_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, &format!("StringIO.{method}() missing self"));
    };
    match method {
        "__init__" => string_io_init(
            instance,
            args.get(1).copied(),
            args.get(2).copied(),
        ),
        "write" => {
            let Some(value) = args.get(1).copied() else {
                return exc::raise_with_message(TYPE_ERROR, "write() missing required argument");
            };
            string_io_write_value(instance, value)
        }
        "read" | "readline" => {
            string_io_read_value(instance, args.get(1).copied(), method == "readline")
        }
        "readlines" => string_io_readlines_op(instance, args.get(1).copied()),
        "getvalue" => string_io_getvalue_value(instance),
        "truncate" => string_io_truncate_value(instance, args.get(1).copied()),
        "seek" => io_seek_value(
            instance,
            args.get(1).copied(),
            args.get(2).copied(),
            true,
        ),
        "tell" => io_tell(instance),
        "close" => io_close(instance),
        "flush" => NONE,
        "fileno" => tw_raise_class(io_unsupported_operation_class(), "fileno"),
        "readable" | "writable" | "seekable" => io_probe(instance),
        "newlines" => string_io_newlines_value(instance),
        "__getstate__" => string_io_getstate_value(instance),
        "__setstate__" => {
            let Some(state) = args.get(1).copied() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "__setstate__() missing required argument 'state'",
                );
            };
            string_io_setstate_value(instance, state)
        }
        "__enter__" => io_enter(instance),
        "__exit__" => io_exit(instance),
        "__iter__" => io_enter(instance),
        "__next__" => string_io_next_value(instance),
        _ => missing_attribute("io", method),
    }
}

/// `io.BytesIO(initial_bytes=b"")`.
fn bytes_io_new(args: &[i64]) -> i64 {
    let instance = value::instance_new(bytes_io_class());
    bytes_io_init(instance, args.first().copied())
}

fn bytes_io_init(instance: i64, initial: Option<i64>) -> i64 {
    let roots = heap::root_values(&[instance]);
    let result = bytes_io_init_attrs(instance, initial);
    heap::release_roots(roots);
    result
}

fn bytes_io_init_attrs(instance: i64, initial: Option<i64>) -> i64 {
    let bytes = match initial {
        None | Some(NONE) => Vec::new(),
        Some(value) => match bytes_like_data(value) {
            Ok(data) => match data {
                BytesData::Borrowed(slice) => slice.to_vec(),
                BytesData::Owned(vec) => vec,
            },
            Err(error) => return error,
        },
    };
    memio_replace_state(instance, MemIoState::bytes(bytes));
    instance
}

fn bytes_io_is_plain_bytes(value: i64) -> bool {
    value::as_bytes(value).is_some() && value::as_bytearray(value).is_none()
}

fn bytes_io_write_in_state(state: &mut MemIoState, slice: &[u8]) -> bool {
    let written = slice.len();
    let pos = state.pos;
    let new_pos = {
        let MemIoPayload::Bytes(buffer) = &mut state.payload else {
            return false;
        };
        if written != 0 {
            if pos == buffer.len() {
                buffer.extend_from_slice(slice);
            } else {
                if buffer.len() < pos {
                    buffer.resize(pos, 0);
                }
                let end = pos + written;
                if buffer.len() < end {
                    buffer.resize(end, 0);
                }
                buffer[pos..end].copy_from_slice(slice);
            }
            pos + written
        } else {
            pos
        }
    };
    state.pos = new_pos;
    true
}

fn bytes_io_write_value(instance: i64, value: i64) -> i64 {
    let Some(handle) = memio_ensure_state(instance) else {
        return io_open_check(instance).unwrap_or(NONE);
    };
    if bytes_io_is_plain_bytes(value) {
        let Some(slice) = value::as_bytes(value) else {
            return NONE;
        };
        let written = slice.len();
        let Some(mut state) = value::memio_state_mut(handle) else {
            if value::buffer_has_exports(instance) {
                return raise_buffer_exports();
            }
            return NONE;
        };
        if state.closed {
            drop(state);
            return raise_closed_file();
        }
        if value::buffer_has_exports(instance) {
            drop(state);
            return raise_buffer_exports();
        }
        if !bytes_io_write_in_state(&mut state, slice) {
            return NONE;
        }
        drop(state);
        return ops::int_result(written as i64);
    }
    if let Some(error) = memio_check_open_handle(handle) {
        return error;
    }
    let data = match bytes_like_data(value) {
        Ok(data) => data,
        Err(error) => return error,
    };
    if value::buffer_has_exports(instance) {
        return raise_buffer_exports();
    }
    let slice = data.as_slice();
    let written = slice.len();
    let Some(mut state) = value::memio_state_mut(handle) else {
        return NONE;
    };
    if !bytes_io_write_in_state(&mut state, slice) {
        return NONE;
    }
    drop(state);
    ops::int_result(written as i64)
}

fn bytes_io_read_value(instance: i64, arg: Option<i64>, line: bool) -> i64 {
    let Some(handle) = memio_ensure_state(instance) else {
        return io_open_check(instance).unwrap_or_else(|| value::bytes_new(Vec::new()));
    };
    match memio_size_quick(arg) {
        MemioSizeQuick::Ready(limit) => {
            let Some(mut state) = value::memio_state_mut(handle) else {
                return value::bytes_new(Vec::new());
            };
            if state.closed {
                drop(state);
                return raise_closed_file();
            }
            let Some(result) = bytes_io_read_in_state(&mut state, limit, line) else {
                return NONE;
            };
            drop(state);
            value::bytes_new(result)
        }
        MemioSizeQuick::Deferred(value) => {
            if let Some(error) = memio_check_open_handle(handle) {
                return error;
            }
            let limit = match memio_size_arg(
                value,
                "cannot fit 'int' into an index-sized integer",
            ) {
                Ok(limit) => limit,
                Err(error) => return error,
            };
            bytes_io_read_state(handle, limit, line)
        }
    }
}

fn bytes_io_read_in_state(state: &mut MemIoState, limit: i64, line: bool) -> Option<Vec<u8>> {
    let limit_usize = if limit < 0 {
        usize::MAX
    } else {
        usize::try_from(limit).unwrap_or(usize::MAX)
    };
    let pos = state.pos;
    let (result, end) = {
        let MemIoPayload::Bytes(buffer) = &state.payload else {
            return None;
        };
        let len = buffer.len();
        if pos >= len || (line && limit_usize == 0) {
            (Vec::new(), pos)
        } else if line {
            let max_end = len.min(pos.saturating_add(limit_usize));
            let end = match buffer[pos..max_end].iter().position(|byte| *byte == b'\n') {
                Some(offset) => pos + offset + 1,
                None => max_end,
            };
            (buffer[pos..end].to_vec(), end)
        } else {
            let end = len.min(pos.saturating_add(limit_usize));
            (buffer[pos..end].to_vec(), end)
        }
    };
    if end > pos {
        state.pos = end;
    }
    Some(result)
}

fn bytes_io_read_state(handle: i64, limit: i64, line: bool) -> i64 {
    let Some(mut state) = value::memio_state_mut(handle) else {
        return value::bytes_new(Vec::new());
    };
    let Some(result) = bytes_io_read_in_state(&mut state, limit, line) else {
        return NONE;
    };
    drop(state);
    value::bytes_new(result)
}

fn bytes_io_readlines_value(instance: i64, hint: i64) -> i64 {
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    let hint_limit = usize::try_from(hint).unwrap_or(usize::MAX);
    let mut total = 0usize;
    loop {
        if hint > 0 && total >= hint_limit {
            break;
        }
        let line = bytes_io_read_value(instance, Some(ops::int_result(-1)), true);
        if exc::pending() {
            break;
        }
        let Some(bytes) = value::as_bytes(line) else {
            break;
        };
        if bytes.is_empty() {
            break;
        }
        total = total.saturating_add(bytes.len());
        let line_mark = heap::root_values(&[line]);
        container::list_append(result, line);
        heap::release_roots(line_mark);
    }
    heap::release_roots(roots);
    result
}

#[derive(Clone, Copy)]
enum ReadintoTarget {
    ByteArray(i64),
    MemoryView(&'static value::MemoryViewState),
}

fn bytes_io_readinto_target(buffer: i64) -> Result<(ReadintoTarget, usize), ()> {
    if value::as_bytearray(buffer).is_some() {
        let capacity = value::as_bytearray(buffer)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        Ok((ReadintoTarget::ByteArray(buffer), capacity))
    } else if let Some(view) = value::as_memoryview(buffer) {
        if view.released || view.readonly || view.stride != 1 {
            Err(())
        } else {
            Ok((ReadintoTarget::MemoryView(view), view.nbytes()))
        }
    } else {
        Err(())
    }
}

fn bytes_io_readinto_type_error(buffer: i64) -> i64 {
    exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "readinto() argument must be read-write bytes-like object, not {}",
            value::type_name(buffer)
        ),
    )
}

fn bytes_io_readinto_value(instance: i64, buffer: Option<i64>) -> i64 {
    let target_info = buffer.map(bytes_io_readinto_target);
    if let Some(handle) = memio_state_handle(instance) {
        if let Some(mut state) = value::memio_state_mut(handle) {
            if state.closed {
                drop(state);
                return raise_closed_file();
            }
            let Some(buffer) = buffer else {
                drop(state);
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "readinto() missing required argument 'buffer'",
                );
            };
            let (target, capacity) = match target_info {
                Some(Ok(info)) => info,
                _ => {
                    drop(state);
                    return bytes_io_readinto_type_error(buffer);
                }
            };
            let (data, count, new_pos) = {
                let MemIoPayload::Bytes(bytes) = &state.payload else {
                    return NONE;
                };
                let pos = state.pos;
                let len = bytes.len();
                if pos >= len || capacity == 0 {
                    (Vec::new(), 0, None)
                } else {
                    let count = (len - pos).min(capacity);
                    (bytes[pos..pos + count].to_vec(), count, Some(pos + count))
                }
            };
            if let Some(new_pos) = new_pos {
                state.pos = new_pos;
            }
            drop(state);
            if count > 0 {
                match target {
                    ReadintoTarget::ByteArray(buffer) => {
                        if let Some(target) = value::bytearray_bytes_mut(buffer) {
                            target[..count].copy_from_slice(&data[..count]);
                        }
                    }
                    ReadintoTarget::MemoryView(view) => {
                        if let Err(message) =
                            value::memoryview_write_bytes(view, 0, &data[..count])
                        {
                            return crate::core::container::memoryview_error(message);
                        }
                    }
                }
            }
            return ops::int_result(count as i64);
        }
        return match buffer {
            None => exc::raise_with_message(
                TYPE_ERROR,
                "readinto() missing required argument 'buffer'",
            ),
            Some(buffer) => match target_info {
                Some(Ok(_)) => ops::int_result(0),
                _ => bytes_io_readinto_type_error(buffer),
            },
        };
    }
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    match buffer {
        None => exc::raise_with_message(
            TYPE_ERROR,
            "readinto() missing required argument 'buffer'",
        ),
        Some(buffer) => match target_info {
            Some(Ok(_)) => ops::int_result(0),
            _ => bytes_io_readinto_type_error(buffer),
        },
    }
}

fn bytes_io_truncate_value(instance: i64, arg: Option<i64>) -> i64 {
    let quick: Option<Option<i64>> = match arg {
        None | Some(NONE) => Some(None),
        Some(value) => value::as_integer(value).map(Some),
    };
    if let Some(quick) = quick {
        if let Some(handle) = memio_state_handle(instance) {
            if let Some(mut state) = value::memio_state_mut(handle) {
                if state.closed {
                    drop(state);
                    return raise_closed_file();
                }
                if value::buffer_has_exports(instance) {
                    drop(state);
                    return raise_buffer_exports();
                }
                let size = match quick {
                    Some(size) => size,
                    None => state.pos as i64,
                };
                if size < 0 {
                    drop(state);
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("negative size value {size}"),
                    );
                }
                let size_usize = usize::try_from(size).unwrap_or(usize::MAX);
                if let MemIoPayload::Bytes(bytes) = &mut state.payload {
                    if size_usize < bytes.len() {
                        bytes.truncate(size_usize);
                    }
                }
                drop(state);
                return ops::int_result(size);
            }
        }
    }
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    if value::buffer_has_exports(instance) {
        return raise_buffer_exports();
    }
    let size = match arg {
        None => io_pos(instance) as i64,
        Some(value) if value == NONE => io_pos(instance) as i64,
        Some(value) => match bytes_truncate_arg(value) {
            Ok(size) => size,
            Err(error) => return error,
        },
    };
    if size < 0 {
        return exc::raise_with_message(
            VALUE_ERROR,
            &format!("negative size value {size}"),
        );
    }
    let size_usize = usize::try_from(size).unwrap_or(usize::MAX);
    if let Some(handle) = memio_ensure_state(instance) {
        if let Some(mut state) = value::memio_state_mut(handle) {
            if let MemIoPayload::Bytes(bytes) = &mut state.payload {
                if size_usize < bytes.len() {
                    bytes.truncate(size_usize);
                }
            }
        }
    }
    ops::int_result(size)
}

fn bytes_io_getstate_value(instance: i64) -> i64 {
    let (data_bytes, pos) = if let Some(handle) = memio_state_handle(instance) {
        match value::memio_state_mut(handle) {
            Some(state) => {
                if state.closed {
                    drop(state);
                    return raise_closed_file();
                }
                let data = match &state.payload {
                    MemIoPayload::Bytes(bytes) => bytes.clone(),
                    _ => Vec::new(),
                };
                (data, state.pos)
            }
            None => (Vec::new(), 0),
        }
    } else {
        if let Some(error) = io_open_check(instance) {
            return error;
        }
        (Vec::new(), 0)
    };
    let mark = heap::root_values(&[instance]);
    let data = value::bytes_new(data_bytes);
    heap::push_scoped_root(data);
    let pos_val = ops::int_result(i64::try_from(pos).unwrap_or(i64::MAX));
    heap::push_scoped_root(pos_val);
    let attrs = memio_attrs_dict(instance);
    heap::push_scoped_root(attrs);
    let result = value::tuple_new(vec![data, pos_val, attrs]);
    heap::release_roots(mark);
    result
}

fn bytes_io_setstate_value(instance: i64, state: i64) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let Some(items) = value::as_tuple(state) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "_io.BytesIO.__setstate__ argument should be 3-tuple, got {}",
                value::type_name(state)
            ),
        );
    };
    if items.len() < 3 {
        return exc::raise_with_message(
            TYPE_ERROR,
            "_io.BytesIO.__setstate__ argument should be 3-tuple, got tuple",
        );
    }
    let data = match bytes_like_data(items[0]) {
        Ok(data) => match data {
            BytesData::Borrowed(slice) => slice.to_vec(),
            BytesData::Owned(vec) => vec,
        },
        Err(error) => return error,
    };
    let pos = match bytes_state_pos(items[1]) {
        Ok(pos) => pos,
        Err(error) => return error,
    };
    let attrs = items[2];
    if attrs != NONE && value::dict_data(attrs).is_none() {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "third item of state should be a dict, got a {}",
                value::type_name(attrs)
            ),
        );
    }
    let mut state = MemIoState::bytes(data);
    state.pos = pos;
    memio_replace_state(instance, state);
    memio_restore_attrs(instance, attrs);
    NONE
}

fn bytes_io_readlines_op(instance: i64, arg: Option<i64>) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let hint = match arg {
        None | Some(NONE) => -1,
        Some(value) => {
            if let Some(integer) = value::as_integer(value) {
                integer
            } else if memio_is_big_integer(value) {
                return exc::raise_with_message(
                    OVERFLOW_ERROR,
                    "Python int too large to convert to C ssize_t",
                );
            } else if let Some(integer) = container::index_or_none(value) {
                integer
            } else if exc::pending() {
                return NONE;
            } else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "integer argument expected, got '{}'",
                        value::type_name(value)
                    ),
                );
            }
        }
    };
    bytes_io_readlines_value(instance, hint)
}

fn bytes_io_getvalue_value(instance: i64) -> i64 {
    let bytes = if let Some(handle) = memio_state_handle(instance) {
        match value::memio_state_mut(handle) {
            Some(state) => {
                if state.closed {
                    drop(state);
                    return raise_closed_file();
                }
                match &state.payload {
                    MemIoPayload::Bytes(bytes) => bytes.clone(),
                    _ => Vec::new(),
                }
            }
            None => Vec::new(),
        }
    } else {
        if let Some(error) = io_open_check(instance) {
            return error;
        }
        Vec::new()
    };
    value::bytes_new(bytes)
}

fn bytes_io_getbuffer_value(instance: i64) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    value::memio_memoryview_new(instance)
}

fn bytes_io_flush_value(instance: i64) -> i64 {
    io_open_check(instance).unwrap_or(NONE)
}

fn bytes_io_next_value(instance: i64) -> i64 {
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let line = bytes_io_read_value(instance, Some(ops::int_result(-1)), true);
    if exc::pending() {
        return line;
    }
    match value::as_bytes(line) {
        Some([]) => exc::raise_with_message(exc::STOP_ITERATION, ""),
        _ => line,
    }
}

fn bytes_io_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, &format!("BytesIO.{method}() missing self"));
    };
    match method {
        "__init__" => bytes_io_init(instance, args.get(1).copied()),
        "write" => {
            let Some(value) = args.get(1).copied() else {
                return exc::raise_with_message(TYPE_ERROR, "write() missing required argument");
            };
            bytes_io_write_value(instance, value)
        }
        "read" | "readline" | "read1" => {
            bytes_io_read_value(instance, args.get(1).copied(), method == "readline")
        }
        "readinto" => bytes_io_readinto_value(instance, args.get(1).copied()),
        "readlines" => bytes_io_readlines_op(instance, args.get(1).copied()),
        "getvalue" => bytes_io_getvalue_value(instance),
        "getbuffer" => bytes_io_getbuffer_value(instance),
        "seek" => io_seek_value(
            instance,
            args.get(1).copied(),
            args.get(2).copied(),
            false,
        ),
        "tell" => io_tell(instance),
        "truncate" => bytes_io_truncate_value(instance, args.get(1).copied()),
        "close" => io_close(instance),
        "flush" => bytes_io_flush_value(instance),
        "fileno" => tw_raise_class(io_unsupported_operation_class(), "fileno"),
        "readable" | "writable" | "seekable" => io_probe(instance),
        "__getstate__" => bytes_io_getstate_value(instance),
        "__setstate__" => {
            let Some(state) = args.get(1).copied() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "__setstate__() missing required argument 'state'",
                );
            };
            bytes_io_setstate_value(instance, state)
        }
        "__enter__" => io_enter(instance),
        "__exit__" => io_exit(instance),
        "__iter__" => io_enter(instance),
        "__next__" => bytes_io_next_value(instance),
        _ => missing_attribute("io", method),
    }
}

pub(crate) type MemIoFastHandler = fn(i64, &[i64]) -> Option<i64>;

fn memio_fast_probe(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(io_probe(obj))
}

fn memio_fast_enter(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(io_enter(obj))
}

fn memio_fast_exit(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(io_exit(obj))
}

fn memio_fast_bytes_write(obj: i64, args: &[i64]) -> Option<i64> {
    let value = *args.first()?;
    Some(bytes_io_write_value(obj, value))
}

fn memio_fast_bytes_read(obj: i64, args: &[i64]) -> Option<i64> {
    Some(bytes_io_read_value(obj, args.first().copied(), false))
}

fn memio_fast_bytes_readline(obj: i64, args: &[i64]) -> Option<i64> {
    Some(bytes_io_read_value(obj, args.first().copied(), true))
}

fn memio_fast_bytes_readlines(obj: i64, args: &[i64]) -> Option<i64> {
    Some(bytes_io_readlines_op(obj, args.first().copied()))
}

fn memio_fast_bytes_readinto(obj: i64, args: &[i64]) -> Option<i64> {
    Some(bytes_io_readinto_value(obj, args.first().copied()))
}

fn memio_fast_bytes_truncate(obj: i64, args: &[i64]) -> Option<i64> {
    Some(bytes_io_truncate_value(obj, args.first().copied()))
}

fn memio_fast_bytes_seek(obj: i64, args: &[i64]) -> Option<i64> {
    Some(io_seek_value(
        obj,
        args.first().copied(),
        args.get(1).copied(),
        false,
    ))
}

fn memio_fast_bytes_getvalue(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(bytes_io_getvalue_value(obj))
}

fn memio_fast_bytes_getbuffer(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(bytes_io_getbuffer_value(obj))
}

fn memio_fast_bytes_tell(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(io_tell(obj))
}

fn memio_fast_bytes_close(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(io_close(obj))
}

fn memio_fast_bytes_flush(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(bytes_io_flush_value(obj))
}

fn memio_fast_bytes_next(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(bytes_io_next_value(obj))
}

fn memio_fast_bytes_getstate(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(bytes_io_getstate_value(obj))
}

fn memio_fast_bytes_setstate(obj: i64, args: &[i64]) -> Option<i64> {
    let state = *args.first()?;
    Some(bytes_io_setstate_value(obj, state))
}

fn memio_fast_string_write(obj: i64, args: &[i64]) -> Option<i64> {
    let value = *args.first()?;
    Some(string_io_write_value(obj, value))
}

fn memio_fast_string_read(obj: i64, args: &[i64]) -> Option<i64> {
    Some(string_io_read_value(obj, args.first().copied(), false))
}

fn memio_fast_string_readline(obj: i64, args: &[i64]) -> Option<i64> {
    Some(string_io_read_value(obj, args.first().copied(), true))
}

fn memio_fast_string_readlines(obj: i64, args: &[i64]) -> Option<i64> {
    Some(string_io_readlines_op(obj, args.first().copied()))
}

fn memio_fast_string_truncate(obj: i64, args: &[i64]) -> Option<i64> {
    Some(string_io_truncate_value(obj, args.first().copied()))
}

fn memio_fast_string_seek(obj: i64, args: &[i64]) -> Option<i64> {
    Some(io_seek_value(
        obj,
        args.first().copied(),
        args.get(1).copied(),
        true,
    ))
}

fn memio_fast_string_getvalue(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(string_io_getvalue_value(obj))
}

fn memio_fast_string_tell(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(io_tell(obj))
}

fn memio_fast_string_close(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(io_close(obj))
}

fn memio_fast_string_flush(_obj: i64, _args: &[i64]) -> Option<i64> {
    Some(NONE)
}

fn memio_fast_string_fileno(_obj: i64, _args: &[i64]) -> Option<i64> {
    Some(tw_raise_class(io_unsupported_operation_class(), "fileno"))
}

fn memio_fast_string_next(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(string_io_next_value(obj))
}

fn memio_fast_string_getstate(obj: i64, _args: &[i64]) -> Option<i64> {
    Some(string_io_getstate_value(obj))
}

fn memio_fast_string_setstate(obj: i64, args: &[i64]) -> Option<i64> {
    let state = *args.first()?;
    Some(string_io_setstate_value(obj, state))
}

fn bytes_io_fast_entry(op: MemIoOp) -> Option<(MemIoFastHandler, u8, u8)> {
    let entry: (MemIoFastHandler, u8, u8) = match op {
        MemIoOp::Write => (memio_fast_bytes_write, 1, 1),
        MemIoOp::Read | MemIoOp::Read1 => (memio_fast_bytes_read, 0, 1),
        MemIoOp::Readline => (memio_fast_bytes_readline, 0, 1),
        MemIoOp::Readlines => (memio_fast_bytes_readlines, 0, 1),
        MemIoOp::Readinto => (memio_fast_bytes_readinto, 1, 1),
        MemIoOp::Getvalue => (memio_fast_bytes_getvalue, 0, 0),
        MemIoOp::Getbuffer => (memio_fast_bytes_getbuffer, 0, 0),
        MemIoOp::Seek => (memio_fast_bytes_seek, 1, 2),
        MemIoOp::Tell => (memio_fast_bytes_tell, 0, 0),
        MemIoOp::Truncate => (memio_fast_bytes_truncate, 0, 1),
        MemIoOp::Close => (memio_fast_bytes_close, 0, 0),
        MemIoOp::Flush => (memio_fast_bytes_flush, 0, 0),
        MemIoOp::Fileno => (memio_fast_string_fileno, 0, 0),
        MemIoOp::Readable | MemIoOp::Writable | MemIoOp::Seekable => {
            (memio_fast_probe, 0, 0)
        }
        MemIoOp::Enter | MemIoOp::Iter => (memio_fast_enter, 0, 0),
        MemIoOp::Exit => (memio_fast_exit, 3, 3),
        MemIoOp::Next => (memio_fast_bytes_next, 0, 0),
        MemIoOp::Getstate => (memio_fast_bytes_getstate, 0, 0),
        MemIoOp::Setstate => (memio_fast_bytes_setstate, 1, 1),
        _ => return None,
    };
    Some(entry)
}

fn string_io_fast_entry(op: MemIoOp) -> Option<(MemIoFastHandler, u8, u8)> {
    let entry: (MemIoFastHandler, u8, u8) = match op {
        MemIoOp::Write => (memio_fast_string_write, 1, 1),
        MemIoOp::Read => (memio_fast_string_read, 0, 1),
        MemIoOp::Readline => (memio_fast_string_readline, 0, 1),
        MemIoOp::Readlines => (memio_fast_string_readlines, 0, 1),
        MemIoOp::Truncate => (memio_fast_string_truncate, 0, 1),
        MemIoOp::Seek => (memio_fast_string_seek, 1, 2),
        MemIoOp::Getvalue => (memio_fast_string_getvalue, 0, 0),
        MemIoOp::Tell => (memio_fast_string_tell, 0, 0),
        MemIoOp::Close => (memio_fast_string_close, 0, 0),
        MemIoOp::Flush => (memio_fast_string_flush, 0, 0),
        MemIoOp::Fileno => (memio_fast_string_fileno, 0, 0),
        MemIoOp::Readable | MemIoOp::Writable | MemIoOp::Seekable => {
            (memio_fast_probe, 0, 0)
        }
        MemIoOp::Enter | MemIoOp::Iter => (memio_fast_enter, 0, 0),
        MemIoOp::Exit => (memio_fast_exit, 3, 3),
        MemIoOp::Next => (memio_fast_string_next, 0, 0),
        MemIoOp::Getstate => (memio_fast_string_getstate, 0, 0),
        MemIoOp::Setstate => (memio_fast_string_setstate, 1, 1),
        _ => return None,
    };
    Some(entry)
}

pub(crate) fn memio_fast_lookup(
    obj: i64,
    method: &[u8],
) -> Option<(MemIoFastHandler, u8, u8)> {
    let class = value::as_instance(obj)?.class;
    let bytes_exact = BYTES_IO_CACHE.exact(class);
    let string_exact = !bytes_exact && STRING_IO_CACHE.exact(class);
    if !bytes_exact && !string_exact {
        return None;
    }
    let method = std::str::from_utf8(method).ok()?;
    if bytes_exact {
        let op = bytes_io_op(method)?;
        if !bytes_io_method_valid(op) {
            return None;
        }
        bytes_io_fast_entry(op)
    } else {
        let op = string_io_op(method)?;
        if !string_io_method_valid(op) {
            return None;
        }
        string_io_fast_entry(op)
    }
}

const TW_BUFFER: &str = "_hydro_tw_buffer";
const TW_ERRORS: &str = "_hydro_tw_errors";
const TW_NEWLINE: &str = "_hydro_tw_newline";
const TW_SEEN: &str = "_hydro_tw_seen";
const TW_ENCODING: &str = "_hydro_tw_encoding";

/// The cached `io.TextIOWrapper` class. Instances are ordinary native class
/// instances; the wrapped file object lives in an instance attribute, so the
/// wrapper's lifetime keeps the buffer reachable.
fn text_io_wrapper_class() -> i64 {
    // Answer from the registry before building the method table: every
    // `io.open`/`BytesIO()` call used to allocate all native methods first and
    // only then find the cached class.
    if let Some(cached) = globals::registry_get("io.TextIOWrapper") {
        return cached;
    }
    let native = |name: &'static str, arity: usize| value::native_function_new("io", name, arity);
    let mut methods = vec![
        ("read".to_string(), native("TextIOWrapper.read", 2)),
        ("readline".to_string(), native("TextIOWrapper.readline", 2)),
        (
            "readlines".to_string(),
            native("TextIOWrapper.readlines", 2),
        ),
        ("write".to_string(), native("TextIOWrapper.write", 2)),
        (
            "writelines".to_string(),
            native("TextIOWrapper.writelines", 2),
        ),
        ("close".to_string(), native("TextIOWrapper.close", 1)),
        ("flush".to_string(), native("TextIOWrapper.flush", 1)),
        ("seek".to_string(), native("TextIOWrapper.seek", 3)),
        ("tell".to_string(), native("TextIOWrapper.tell", 1)),
        ("readable".to_string(), native("TextIOWrapper.readable", 1)),
        ("writable".to_string(), native("TextIOWrapper.writable", 1)),
        ("seekable".to_string(), native("TextIOWrapper.seekable", 1)),
        ("isatty".to_string(), native("TextIOWrapper.isatty", 1)),
        ("fileno".to_string(), native("TextIOWrapper.fileno", 1)),
        ("detach".to_string(), native("TextIOWrapper.detach", 1)),
        (
            "__enter__".to_string(),
            native("TextIOWrapper.__enter__", 1),
        ),
        ("__exit__".to_string(), native("TextIOWrapper.__exit__", 4)),
        ("__iter__".to_string(), native("TextIOWrapper.__iter__", 1)),
        ("__next__".to_string(), native("TextIOWrapper.__next__", 1)),
    ];
    let init = value::native_function_new("io", "TextIOWrapper.__init__", 7);
    let params = vec![
        value::ParamMeta {
            name: "self".to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "buffer".to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: None,
        },
        value::ParamMeta {
            name: "encoding".to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: Some(NONE),
        },
        value::ParamMeta {
            name: "errors".to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: Some(NONE),
        },
        value::ParamMeta {
            name: "newline".to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: Some(NONE),
        },
        value::ParamMeta {
            name: "line_buffering".to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: Some(value::FALSE),
        },
        value::ParamMeta {
            name: "write_through".to_string(),
            kind: hydro_ir::ParamKind::Positional,
            default: Some(value::FALSE),
        },
    ];
    value::function_set_signature(init, params);
    value::function_set_full_entry(init, text_io_wrapper_init_entry as *const () as usize);
    methods.push(("__init__".to_string(), init));
    let mut kinds: Vec<(String, i64, hydro_ir::MethodKind)> = methods
        .into_iter()
        .map(|(name, function)| (name, function, hydro_ir::MethodKind::Normal))
        .collect();
    // `TextIOWrapper.buffer`: the underlying binary buffer. `mailbox` checks
    // `hasattr(message, 'buffer')` to unwrap a text-mode file before reading
    // bytes (and warns about text mode).
    kinds.push((
        "buffer".to_string(),
        native("TextIOWrapper.buffer", 1),
        hydro_ir::MethodKind::Property,
    ));
    in_memory_class_kinds("TextIOWrapper", io_base_class("TextIOBase"), kinds)
}

/// Snapshot of the remaining buffer content and the position it started at.
struct TwRead {
    /// Decoded text (never newline-translated).
    text: String,
    /// Character position the read started at (bytes for a binary buffer).
    start: usize,
    /// Byte length of `text` in the buffer encoding (binary buffers only).
    bytes: usize,
    /// True when the wrapped object stores raw bytes.
    binary: bool,
}

fn tw_buffer(instance: i64) -> Option<i64> {
    value::instance_attr(instance, TW_BUFFER).filter(|buffer| *buffer != NONE)
}

/// A Python-level buffered reader (`zipfile._ZipExtFile`) wrapped by a
/// `TextIOWrapper`.
///
/// CPython accepts any object with the buffered-I/O protocol; the native
/// `File`/`BytesIO` paths above cover the runtime's own streams, and a heap
/// instance is driven through its `read`/`close` methods.
fn tw_generic_buffer(buffer: i64) -> bool {
    value::as_instance(buffer).is_some()
        && value::as_file(buffer).is_none()
        && bytes_io_instance(buffer).is_none()
}

pub(crate) fn tw_file(instance: i64) -> Option<&'static value::FileState> {
    value::as_file(tw_buffer(instance)?)
}

fn tw_newline(instance: i64) -> Option<&'static str> {
    match value::instance_attr(instance, TW_NEWLINE) {
        Some(value) if value != NONE => value::as_str(value),
        _ => None,
    }
}

fn tw_errors(instance: i64) -> i64 {
    value::instance_attr(instance, TW_ERRORS).unwrap_or(NONE)
}

/// The wrapper's codec error handler name, defaulting to `"strict"`.
fn tw_errors_str(instance: i64) -> &'static str {
    let errors = tw_errors(instance);
    if errors == NONE {
        "strict"
    } else {
        value::as_str(errors).unwrap_or("strict")
    }
}

/// The codec this wrapper resolved at construction time.
fn tw_encoding(instance: i64) -> value::FileEncoding {
    value::instance_attr(instance, TW_ENCODING)
        .and_then(value::as_integer)
        .and_then(value::FileEncoding::from_code)
        .unwrap_or(value::FileEncoding::Utf8)
}

/// Raises `ValueError` when the wrapper or its buffer is closed.
fn tw_check_open(instance: i64) -> Option<i64> {
    let closed = value::instance_attr(instance, "closed") == Some(TRUE);
    let buffer = tw_buffer(instance);
    let buffer_closed = match buffer {
        Some(buffer) if bytes_io_instance(buffer).is_some() => io_closed_flag(buffer),
        Some(buffer) if tw_generic_buffer(buffer) => io_closed_flag(buffer),
        Some(buffer) => match value::as_file(buffer) {
            Some(file) => file.closed(),
            None => true,
        },
        None => true,
    };
    if closed || buffer_closed {
        // `detach()` clears the buffer and marks the wrapper closed; CPython
        // reports the detached state rather than a closed file for operations
        // on that wrapper. A closed wrapper keeps its buffer reference.
        let message = if closed && buffer.is_none() {
            "underlying buffer has been detached"
        } else {
            "I/O operation on closed file."
        };
        return Some(exc::raise_with_message(VALUE_ERROR, message));
    }
    None
}

/// Raises `class(message)` and returns the `None` dummy value.
fn tw_raise_class(class: i64, message: &str) -> i64 {
    let message = value::str_alloc(message.to_string());
    let roots = heap::root_values(&[message, class]);
    let instance = crate::builtins::call(class, 1, &message as *const i64);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let instance_roots = heap::root_values(&[instance]);
    let result = exc::raise_value(instance);
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    result
}

/// `TextIOWrapper.fileno()`: the wrapped buffer's descriptor. A snapshot
/// buffer has no live descriptor, so its `OSError` propagates; a `BytesIO`
/// sink raises `UnsupportedOperation`, like CPython.
fn tw_fileno(instance: i64) -> i64 {
    if let Some(error) = tw_check_open(instance) {
        return error;
    }
    let Some(buffer) = tw_buffer(instance) else {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    };
    if bytes_io_instance(buffer).is_some() {
        return tw_raise_class(io_unsupported_operation_class(), "fileno");
    }
    match value::as_file(buffer) {
        Some(file) => match file.fileno() {
            Ok(fd) => encode_int(i64::from(fd)),
            Err(error) => value::raise_file_error(error),
        },
        None => exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file."),
    }
}

/// `io.TextIOWrapper(buffer, encoding=None, errors=None, newline=None,
/// line_buffering=False, write_through=False)`.
fn text_io_wrapper_new(args: &[i64]) -> i64 {
    text_io_wrapper_init(NONE, args)
}

extern "C" fn text_io_wrapper_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the class binder supplies `(self, buffer, encoding, errors,
    // newline, line_buffering, write_through)`.
    let instance = unsafe { *argv };
    let args = unsafe { std::slice::from_raw_parts(argv.add(1), 6) };
    text_io_wrapper_init(instance, args)
}

fn text_io_wrapper_init(existing: i64, args: &[i64]) -> i64 {
    let Some(&buffer) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "TextIOWrapper() missing buffer argument");
    };
    let file = value::as_file(buffer);
    if file.is_none() && bytes_io_instance(buffer).is_none() && !tw_generic_buffer(buffer) {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "TextIOWrapper() buffer must be a file object, not {}",
                value::type_name(buffer)
            ),
        );
    }
    let encoding = match args.get(1).copied() {
        None | Some(NONE) => value::FileEncoding::Utf8,
        Some(value) => {
            let Some(name) = value::as_str(value) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "TextIOWrapper() argument 'encoding' must be str or None, not {}",
                        value::type_name(value)
                    ),
                );
            };
            match value::FileEncoding::from_name(name) {
                Some(encoding) => encoding,
                None => {
                    return exc::raise_with_message(
                        LOOKUP_ERROR,
                        &format!("unknown encoding: '{name}'"),
                    )
                }
            }
        }
    };
    let errors = match args.get(2).copied() {
        None | Some(NONE) => value::str_from_bytes(b"strict"),
        Some(value) => match value::as_str(value) {
            Some(_) => value,
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "TextIOWrapper() argument 'errors' must be str or None, not {}",
                        value::type_name(value)
                    ),
                )
            }
        },
    };
    let newline = match args.get(3).copied() {
        None | Some(NONE) => NONE,
        Some(value) => {
            let Some(text) = value::as_str(value) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "TextIOWrapper() argument 'newline' must be str or None, not {}",
                        value::type_name(value)
                    ),
                );
            };
            match text {
                "" | "\n" | "\r" | "\r\n" => value,
                _ => {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("illegal newline value: {text}"),
                    )
                }
            }
        }
    };
    let line_buffering = args.get(4).copied().is_some_and(value::truthy);
    let write_through = args.get(5).copied().is_some_and(value::truthy);
    // Snapshot the buffer's metadata before allocating the instance. A
    // BytesIO sink has no path and is a binary write stream.
    let generic = file.is_none() && bytes_io_instance(buffer).is_none();
    let (name, mode, binary) = match file {
        Some(file) => (file.path().to_string(), file.mode(), file.binary()),
        None if generic => (
            value::instance_attr(buffer, "name")
                .and_then(value::as_str)
                .unwrap_or_default()
                .to_string(),
            'r',
            true,
        ),
        None => (String::new(), 'w', true),
    };
    let instance = if existing == NONE {
        value::instance_new(text_io_wrapper_class())
    } else {
        existing
    };
    let roots = heap::root_values(&[instance, buffer]);
    io_store(instance, TW_BUFFER, buffer);
    io_store(instance, "buffer", buffer);
    io_store(instance, TW_ERRORS, errors);
    io_store(instance, TW_NEWLINE, newline);
    io_store(instance, TW_SEEN, encode_int(0));
    io_store(instance, "closed", FALSE);
    io_store(instance, "name", value::str_from_bytes(name.as_bytes()));
    io_store(
        instance,
        "mode",
        value::str_alloc(format!("{mode}{}", if binary { "b" } else { "" })),
    );
    io_store(instance, TW_ENCODING, encode_int(encoding.code()));
    io_store(
        instance,
        "encoding",
        value::str_from_bytes(encoding.name().as_bytes()),
    );
    io_store(instance, "errors", errors);
    io_store(instance, "newlines", NONE);
    io_store(
        instance,
        "line_buffering",
        value::bool_value(line_buffering),
    );
    io_store(instance, "write_through", value::bool_value(write_through));
    heap::release_roots(roots);
    instance
}

/// `io.FileIO(file, mode="r", closefd=True, opener=None)`.
///
/// FileIO is CPython's raw binary stream, so the returned object stays binary
/// even when the mode omits `b`. A path is opened by the runtime and its read
/// mode snapshots the content like `io.open`; write modes keep the OS handle.
/// An integer `file` wraps that descriptor instead; `closefd=False` is allowed
/// there (the stream owns a duplicate) but rejected for a path. `opener` needs
/// a callable open hook, so it is rejected instead of being silently ignored.
fn file_io_new(args: &[i64]) -> i64 {
    let Some(&file_arg) = args.first() else {
        return exc::raise_with_message(TYPE_ERROR, "FileIO() missing required argument 'file'");
    };
    if value::as_integer(file_arg).is_some() {
        return file_io_new_fd(args);
    }
    let Some(path) = value::as_str(file_arg) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "FileIO() argument 'file' must be str, not {}",
                value::type_name_of(file_arg)
            ),
        );
    };
    let path = path.to_string();
    let mode_text = match args.get(1).copied() {
        None | Some(NONE) => "r".to_string(),
        Some(mode) => match value::as_str(mode) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "FileIO() argument 'mode' must be str, not {}",
                        value::type_name_of(mode)
                    ),
                )
            }
        },
    };
    // FileIO has no text mode; `t` is only valid for `io.open`.
    if mode_text.contains('t') {
        return exc::raise_with_message(VALUE_ERROR, &format!("invalid mode: '{mode_text}'"));
    }
    let mode = match parse_mode(&mode_text) {
        Ok(mode) => mode,
        Err(message) => return exc::raise_with_message(VALUE_ERROR, &message),
    };
    if let Some(&closefd) = args.get(2) {
        if closefd != NONE && !value::truthy(closefd) {
            return exc::raise_with_message(VALUE_ERROR, "Cannot use closefd=False with file name");
        }
    }
    if let Some(&opener) = args.get(3) {
        if opener != NONE {
            return exc::raise_with_message(TYPE_ERROR, "FileIO() opener is not supported");
        }
    }
    let opened = match mode.base {
        'r' => match std::fs::read(&path) {
            Ok(content) => value::file_new_read_bytes(path, content),
            Err(error) => return os_failure(&path, &error),
        },
        base => {
            let opened = match base {
                'w' => std::fs::File::create(&path),
                'a' => std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&path),
                'x' => std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path),
                // `parse_mode` only returns one of the four letters above.
                _ => {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("invalid mode: '{mode_text}'"),
                    )
                }
            };
            match opened {
                Ok(file) => value::file_new_write(path, base, file, true),
                Err(error) => return os_failure(&path, &error),
            }
        }
    };
    if let Some(file) = value::as_file(opened) {
        file.set_class(value::FileClass::FileIO);
    }
    opened
}

/// `io.FileIO(fd, ...)`: wraps an existing descriptor as a raw binary stream.
#[cfg(unix)]
fn file_io_new_fd(args: &[i64]) -> i64 {
    let fd = match fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let mode_text = match args.get(1).copied() {
        None | Some(NONE) => "r".to_string(),
        Some(mode) => match value::as_str(mode) {
            Some(text) => text.to_string(),
            None => {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "FileIO() argument 'mode' must be str, not {}",
                        value::type_name_of(mode)
                    ),
                )
            }
        },
    };
    // FileIO has no text mode; `t` is only valid for `io.open`.
    if mode_text.contains('t') {
        return exc::raise_with_message(VALUE_ERROR, &format!("invalid mode: '{mode_text}'"));
    }
    let parsed = match parse_mode(&mode_text) {
        Ok(mode) => mode,
        Err(message) => return exc::raise_with_message(VALUE_ERROR, &message),
    };
    let closefd = match args.get(2).copied() {
        None | Some(NONE) => true,
        Some(argument) => value::truthy(argument),
    };
    if let Some(&opener) = args.get(3) {
        if opener != NONE {
            return exc::raise_with_message(TYPE_ERROR, "FileIO() opener is not supported");
        }
    }
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
        return fd_os_error(std::io::Error::last_os_error());
    }
    let owned = if closefd {
        fd
    } else {
        // SAFETY: `dup` only inspects the validated descriptor.
        let duplicated = unsafe { libc::dup(fd) };
        if duplicated < 0 {
            return fd_os_error(std::io::Error::last_os_error());
        }
        duplicated
    };
    // FileIO is a raw binary stream regardless of the mode spelling.
    let mode = OpenMode {
        base: parsed.base,
        binary: true,
        plus: parsed.plus,
    };
    // FileIO is raw: opening it through the configured constructor with the
    // unbuffered config keeps reads/writes direct and reports `FileIO`.
    open_fd_file(
        fd,
        owned,
        &mode,
        value::FileEncoding::Utf8,
        value::FileConfig::unbuffered(),
    )
}

#[cfg(not(unix))]
fn file_io_new_fd(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "opening a file descriptor is not supported on this platform",
    )
}

/// Validates an optional `buffer_size` argument and returns the buffer mode
/// for the shared native file state: the default buffer when omitted/`None`,
/// or the explicit size. Non-integers and non-positive sizes are rejected
/// like CPython.
fn buffered_size_arg(args: &[i64], constructor: &str) -> Result<value::BufferMode, i64> {
    match args.get(1).copied() {
        None | Some(NONE) => Ok(value::BufferMode::Default),
        Some(argument) => match value::as_integer(argument) {
            Some(size) if size > 0 => Ok(value::BufferMode::Size(
                usize::try_from(size).unwrap_or(usize::MAX),
            )),
            Some(_) => Err(exc::raise_with_message(
                VALUE_ERROR,
                "buffer size must be strictly positive",
            )),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "{constructor}() buffer size must be an integer, not {}",
                    value::type_name_of(argument)
                ),
            )),
        },
    }
}

/// `io.BufferedReader(raw, buffer_size=DEFAULT_BUFFER_SIZE)`.
///
/// Hydro's file object already holds the buffered content, so the constructor
/// returns a second view with the buffered class that shares the raw stream's
/// body and cursor. Only binary, readable streams can be wrapped.
fn buffered_reader_new(args: &[i64]) -> i64 {
    let Some(&raw) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BufferedReader() missing required argument 'raw'",
        );
    };
    let Some(file) = value::as_file(raw) else {
        // A pure-Python `RawIOBase` implementation (`compression._common.
        // _streams.DecompressReader`) already provides the read protocol;
        // returning it unbuffered preserves correctness for the callers that
        // wrap it (gzip/bz2/lzma, tarfile).
        if is_readable_stream(raw) {
            return raw;
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "BufferedReader() raw must be a binary file object, not {}",
                value::type_name_of(raw)
            ),
        );
    };
    if !file.binary() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BufferedReader() raw must be a binary file object",
        );
    }
    if !file.is_readable() {
        return exc::raise_with_message(VALUE_ERROR, "underlying stream is not readable");
    }
    if file.closed() {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    }
    let buffer = match buffered_size_arg(args, "BufferedReader") {
        Ok(buffer) => buffer,
        Err(raised) => return raised,
    };
    value::file_configure_buffer(raw, buffer);
    match value::file_wrap(raw, value::FileClass::BufferedReader) {
        Some(wrapped) => wrapped,
        None => exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file."),
    }
}

/// Whether `value` is a pure-Python readable raw stream: an `io.RawIOBase`
/// subclass that implements `read`/`readinto`.
fn is_readable_stream(value: i64) -> bool {
    let Some(class) = value::instance_class_value(value) else {
        return false;
    };
    value::class_lookup(class, "read").is_some()
        || value::class_lookup(class, "readinto").is_some()
}

/// Whether `value` is a pure-Python writable raw stream: an `io.RawIOBase`
/// subclass that implements `write`.
fn is_writable_stream(value: i64) -> bool {
    let Some(class) = value::instance_class_value(value) else {
        return false;
    };
    value::class_lookup(class, "write").is_some()
}

/// Whether `value` is an `io.BytesIO` instance. Wrappers treat it as the raw
/// binary stream and forward through its native methods.
fn bytes_io_instance(value: i64) -> Option<i64> {
    memio_bytes_instance(value).then_some(value)
}

/// `io.BufferedWriter(raw, buffer_size=DEFAULT_BUFFER_SIZE)`.
///
/// Like [`buffered_reader_new`], this returns a second view of the existing
/// binary stream with the buffered class; a read-only stream cannot be
/// wrapped.
fn buffered_writer_new(args: &[i64]) -> i64 {
    let Some(&raw) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BufferedWriter() missing required argument 'raw'",
        );
    };
    if let Some(stream) = bytes_io_instance(raw) {
        if let Err(raised) = buffered_size_arg(args, "BufferedWriter") {
            return raised;
        }
        // `StdIOBuffer` builds `BufferedWriter(BytesIO())`; the BytesIO is
        // already the writable binary sink, and exposing itself as `raw`
        // preserves `wrapper.buffer.raw.getvalue()`.
        io_store(stream, "raw", stream);
        return stream;
    }
    // A pure-Python writable raw stream (`gzip._WriteBufferStream`) already
    // implements the write protocol; hand it back unbuffered instead of
    // rejecting a valid `io.RawIOBase` subclass.
    if is_writable_stream(raw) {
        if let Err(raised) = buffered_size_arg(args, "BufferedWriter") {
            return raised;
        }
        return raw;
    }
    let Some(file) = value::as_file(raw) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "BufferedWriter() raw must be a binary file object, not {}",
                value::type_name_of(raw)
            ),
        );
    };
    if !file.binary() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BufferedWriter() raw must be a binary file object",
        );
    }
    if !file.is_writable() {
        return exc::raise_with_message(VALUE_ERROR, "underlying stream is not writable");
    }
    if file.closed() {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    }
    let buffer = match buffered_size_arg(args, "BufferedWriter") {
        Ok(buffer) => buffer,
        Err(raised) => return raised,
    };
    value::file_configure_buffer(raw, buffer);
    match value::file_wrap(raw, value::FileClass::BufferedWriter) {
        Some(wrapped) => wrapped,
        None => exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file."),
    }
}

/// The cached `io.BufferedRandom` class.
///
/// A `BytesIO` raw stream has no native file body to share, so the constructor
/// wraps it in an instance of this class and forwards the binary buffer
/// methods to the raw stream. A native file object is instead exposed as a
/// second [`value::FileClass::BufferedRandom`] view, like the other buffered
/// wrappers.
fn buffered_random_class() -> i64 {
    // Answer from the registry before building the method table: every
    // `io.open`/`BytesIO()` call used to allocate all native methods first and
    // only then find the cached class.
    if let Some(cached) = globals::registry_get("io.BufferedRandom") {
        return cached;
    }
    let native = |name: &'static str, arity: usize| value::native_function_new("io", name, arity);
    in_memory_class(
        "BufferedRandom",
        io_base_class("BufferedIOBase"),
        vec![
            ("read".to_string(), native("BufferedRandom.read", 2)),
            ("readline".to_string(), native("BufferedRandom.readline", 2)),
            ("write".to_string(), native("BufferedRandom.write", 2)),
            ("seek".to_string(), native("BufferedRandom.seek", 3)),
            ("tell".to_string(), native("BufferedRandom.tell", 1)),
            ("truncate".to_string(), native("BufferedRandom.truncate", 2)),
            ("flush".to_string(), native("BufferedRandom.flush", 1)),
            ("close".to_string(), native("BufferedRandom.close", 1)),
            ("readable".to_string(), native("BufferedRandom.readable", 1)),
            ("writable".to_string(), native("BufferedRandom.writable", 1)),
            ("seekable".to_string(), native("BufferedRandom.seekable", 1)),
            (
                "__enter__".to_string(),
                native("BufferedRandom.__enter__", 1),
            ),
            (
                "__exit__".to_string(),
                native("BufferedRandom.__exit__", 4),
            ),
        ],
    )
}

/// Closes a `BufferedRandom` instance and the raw stream it wraps.
fn buffered_random_close(instance: i64) -> i64 {
    if let Some(raw) = value::instance_attr(instance, "raw") {
        bytes_io_method("close", &[raw]);
    }
    io_store(instance, IO_CLOSED, TRUE);
    NONE
}

/// Cached `io.BufferedRWPair` class.
///
/// A read/write pair keeps a separate reader and writer stream. Unlike
/// `BufferedRandom`, it has no shared seek position and is never seekable.
/// The native methods delegate to the two raw objects, preserving the exact
/// semantics of user-defined `RawIOBase` subclasses (the official tests use
/// them heavily).
fn buffered_rw_pair_class() -> i64 {
    // Answer from the registry before building the method table: every
    // `io.open`/`BytesIO()` call used to allocate all native methods first and
    // only then find the cached class.
    if let Some(cached) = globals::registry_get("io.BufferedRWPair") {
        return cached;
    }
    let native = |name: &'static str, arity: usize| value::native_function_new("io", name, arity);
    in_memory_class(
        "BufferedRWPair",
        io_base_class("BufferedIOBase"),
        vec![
            ("__init__".to_string(), native("BufferedRWPair.__init__", 4)),
            ("read".to_string(), native("BufferedRWPair.read", 2)),
            ("read1".to_string(), native("BufferedRWPair.read1", 2)),
            ("readinto".to_string(), native("BufferedRWPair.readinto", 2)),
            ("readinto1".to_string(), native("BufferedRWPair.readinto1", 2)),
            (
                "readline".to_string(),
                native("BufferedRWPair.readline", 2),
            ),
            (
                "readlines".to_string(),
                native("BufferedRWPair.readlines", 2),
            ),
            ("peek".to_string(), native("BufferedRWPair.peek", 2)),
            ("write".to_string(), native("BufferedRWPair.write", 2)),
            (
                "writelines".to_string(),
                native("BufferedRWPair.writelines", 2),
            ),
            ("flush".to_string(), native("BufferedRWPair.flush", 1)),
            ("close".to_string(), native("BufferedRWPair.close", 1)),
            (
                "readable".to_string(),
                native("BufferedRWPair.readable", 1),
            ),
            (
                "writable".to_string(),
                native("BufferedRWPair.writable", 1),
            ),
            (
                "seekable".to_string(),
                native("BufferedRWPair.seekable", 1),
            ),
            ("detach".to_string(), native("BufferedRWPair.detach", 1)),
            (
                "__enter__".to_string(),
                native("BufferedRWPair.__enter__", 1),
            ),
            (
                "__exit__".to_string(),
                native("BufferedRWPair.__exit__", 4),
            ),
        ],
    )
}

/// Calls `obj.name(*args)`, reporting a pending exception to the caller.
fn call_stream_method(obj: i64, name: &str, args: &[i64]) -> i64 {
    crate::core::methods::call(
        obj,
        name.as_ptr(),
        name.len(),
        args.len(),
        args.as_ptr(),
    )
}

/// `io.BufferedRWPair(reader, writer, buffer_size=DEFAULT_BUFFER_SIZE)`.
fn buffered_rw_pair_new(args: &[i64]) -> i64 {
    let instance = value::instance_new(buffered_rw_pair_class());
    let roots = heap::root_values(&[instance]);
    let result = buffered_rw_pair_init(instance, args);
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    instance
}

/// The shared constructor body for `BufferedRWPair(...)` and its `__init__`.
fn buffered_rw_pair_init(instance: i64, args: &[i64]) -> i64 {
    let (Some(&reader), Some(&writer)) = (args.first(), args.get(1)) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BufferedRWPair() missing required arguments 'reader' and 'writer'",
        );
    };
    // CPython probes the two halves through `readable()`/`writable()`; a raw
    // object that reports otherwise is rejected with OSError.
    let readable = call_stream_method(reader, "readable", &[]);
    if exc::pending() {
        return readable;
    }
    if !value::truthy(readable) {
        return exc::raise_with_message(OS_ERROR, "underlying stream is not readable");
    }
    let writable = call_stream_method(writer, "writable", &[]);
    if exc::pending() {
        return writable;
    }
    if !value::truthy(writable) {
        return exc::raise_with_message(OS_ERROR, "underlying stream is not writable");
    }
    io_store(instance, "reader", reader);
    io_store(instance, "writer", writer);
    io_store(instance, IO_CLOSED, FALSE);
    NONE
}

/// Closes both halves, matching CPython's ordered close semantics.
fn buffered_rw_pair_close(instance: i64) -> i64 {
    if value::instance_attr(instance, IO_CLOSED) == Some(TRUE) {
        return NONE;
    }
    let reader = value::instance_attr(instance, "reader").unwrap_or(NONE);
    let writer = value::instance_attr(instance, "writer").unwrap_or(NONE);
    let mut reader_error = NONE;
    if reader != NONE {
        call_stream_method(reader, "close", &[]);
        if exc::pending() {
            reader_error = exc::take_pending_value();
        }
    }
    if writer != NONE {
        call_stream_method(writer, "close", &[]);
        if exc::pending() {
            let writer_error = exc::take_pending_value();
            // A writer failure leaves the pair open, but the reader still
            // closed; report the writer error (the first one observed).
            exc::restore_pending_value(writer_error);
            return NONE;
        }
    }
    io_store(instance, IO_CLOSED, TRUE);
    if reader_error != NONE {
        exc::restore_pending_value(reader_error);
        return NONE;
    }
    NONE
}

/// Dispatches `io.BufferedRWPair.<method>`; the receiver is `args[0]`.
fn buffered_rw_pair_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("BufferedRWPair.{method}() missing self"),
        );
    };
    if method == "__init__" {
        return buffered_rw_pair_init(instance, args.get(1..).unwrap_or_default());
    }
    if method == "close" {
        return buffered_rw_pair_close(instance);
    }
    if method == "__enter__" {
        return io_open_check(instance).unwrap_or(instance);
    }
    if method == "__exit__" {
        buffered_rw_pair_close(instance);
        return FALSE;
    }
    if method == "seekable" {
        return FALSE;
    }
    if method == "readable" || method == "writable" {
        if value::instance_attr(instance, "reader").is_none() {
            return exc::raise_with_message(VALUE_ERROR, "I/O operation on uninitialized object");
        }
        return TRUE;
    }
    if method == "detach" {
        return exc::raise_with_message(
            VALUE_ERROR,
            "detach() not supported by BufferedRWPair",
        );
    }
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let Some(reader) = value::instance_attr(instance, "reader") else {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on uninitialized object");
    };
    let mut call_args: Vec<i64> = Vec::new();
    if let Some(argument) = args.get(1).copied() {
        if argument != NONE {
            call_args.push(argument);
        }
    }
    match method {
        "read" | "read1" | "readline" | "readlines" | "peek" | "readinto" | "readinto1" => {
            call_stream_method(reader, method, &call_args)
        }
        "write" | "writelines" => {
            let Some(writer) = value::instance_attr(instance, "writer") else {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "I/O operation on uninitialized object",
                );
            };
            call_stream_method(writer, method, &call_args)
        }
        "flush" => {
            let Some(writer) = value::instance_attr(instance, "writer") else {
                return exc::raise_with_message(
                    VALUE_ERROR,
                    "I/O operation on uninitialized object",
                );
            };
            call_stream_method(writer, method, &[])
        }
        _ => missing_attribute("io", &format!("BufferedRWPair.{method}")),
    }
}

/// Dispatches `io.BufferedRandom.<method>`; the receiver is `args[0]`.
fn buffered_random_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("BufferedRandom.{method}() missing self"),
        );
    };
    match method {
        "__enter__" => return io_enter(instance),
        "__exit__" => {
            buffered_random_close(instance);
            return FALSE;
        }
        "close" => return buffered_random_close(instance),
        _ => {}
    }
    if let Some(error) = io_open_check(instance) {
        return error;
    }
    let Some(raw) = value::instance_attr(instance, "raw") else {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    };
    let mut forwarded = Vec::with_capacity(args.len());
    forwarded.push(raw);
    forwarded.extend_from_slice(&args[1..]);
    bytes_io_method(method, &forwarded)
}

/// `io.BufferedRandom(raw, buffer_size=DEFAULT_BUFFER_SIZE)`.
///
/// The raw stream must be a binary file object opened for both reading and
/// writing; a `BytesIO` is wrapped in the native class, a native file object
/// becomes a second view with the `BufferedRandom` class.
fn buffered_random_new(args: &[i64]) -> i64 {
    let Some(&raw) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BufferedRandom() missing required argument 'raw'",
        );
    };
    if let Some(stream) = bytes_io_instance(raw) {
        if let Err(raised) = buffered_size_arg(args, "BufferedRandom") {
            return raised;
        }
        let instance = value::instance_new(buffered_random_class());
        let roots = heap::root_values(&[instance]);
        io_store(instance, "raw", stream);
        io_store(instance, IO_CLOSED, FALSE);
        heap::release_roots(roots);
        return instance;
    }
    let Some(file) = value::as_file(raw) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "BufferedRandom() raw must be a binary file object, not {}",
                value::type_name_of(raw)
            ),
        );
    };
    if !file.binary() {
        return exc::raise_with_message(
            TYPE_ERROR,
            "BufferedRandom() raw must be a binary file object",
        );
    }
    if file.closed() {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    }
    if !file.is_read_write() {
        let message = if file.mode() == 'r' {
            "underlying stream is not writable"
        } else {
            "underlying stream is not readable"
        };
        return exc::raise_with_message(VALUE_ERROR, message);
    }
    let buffer = match buffered_size_arg(args, "BufferedRandom") {
        Ok(buffer) => buffer,
        Err(raised) => return raised,
    };
    value::file_configure_buffer(raw, buffer);
    match value::file_wrap(raw, value::FileClass::BufferedRandom) {
        Some(wrapped) => wrapped,
        None => exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file."),
    }
}

/// Decodes raw buffer bytes with the wrapper's declared encoding and its
/// `errors` handler (`strict`/`ignore`/`replace`/`backslashreplace`/
/// `surrogateescape`/`xmlcharrefreplace`/`namereplace`).
fn tw_decode(instance: i64, data: &[u8]) -> Result<String, i64> {
    let errors = tw_errors_str(instance);
    value::decode_file_text_errored(data, tw_encoding(instance), errors)
        .map_err(value::raise_file_error)
}

/// Encodes text with an already-resolved encoding and the wrapper's error
/// handler, for binary buffers and byte-length accounting.
fn tw_encode_for(
    instance: i64,
    encoding: value::FileEncoding,
    text: &str,
) -> Result<Vec<u8>, i64> {
    let errors = tw_errors_str(instance);
    value::encode_file_text_errored(text, encoding, errors).map_err(value::raise_file_error)
}

/// Encodes text with the wrapper's encoding and error handler, for binary
/// buffers and byte-length accounting.
fn tw_encode(instance: i64, text: &str) -> Result<Vec<u8>, i64> {
    tw_encode_for(instance, tw_encoding(instance), text)
}

/// Reads the rest of the buffer from the current position. The cursor is left
/// at end-of-file; callers reposition it once they know the consumed prefix.
fn tw_read_remaining(instance: i64) -> Result<TwRead, i64> {
    if let Some(error) = tw_check_open(instance) {
        return Err(error);
    }
    // An `io.BytesIO` sink has no OS file state; read and decode through its
    // native instance methods.
    if let Some(stream) = tw_buffer(instance).and_then(bytes_io_instance) {
        let start = value::as_integer(bytes_io_method("tell", &[stream]))
            .unwrap_or(0)
            .max(0) as usize;
        let data = bytes_io_method("read", &[stream]);
        if exc::pending() {
            return Err(NONE);
        }
        let Some(data) = value::as_bytes(data) else {
            return Err(exc::raise_with_message(
                TYPE_ERROR,
                "BytesIO.read() returned non-bytes",
            ));
        };
        let bytes = data.len();
        let text = tw_decode(instance, data)?;
        return Ok(TwRead {
            text,
            start,
            bytes,
            binary: true,
        });
    }
    let Some(file) = tw_file(instance) else {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            "I/O operation on closed file.",
        ));
    };
    let start = match file.tell() {
        Ok(position) => position,
        Err(error) => return Err(value::raise_file_error(error)),
    };
    let binary = file.binary();
    if binary {
        let data = match file.read_bytes(None) {
            Ok(data) => data,
            Err(error) => return Err(value::raise_file_error(error)),
        };
        let bytes = data.len();
        let text = tw_decode(instance, &data)?;
        Ok(TwRead {
            text,
            start,
            bytes,
            binary,
        })
    } else {
        match file.read(None) {
            Ok(text) => Ok(TwRead {
                text,
                start,
                bytes: 0,
                binary,
            }),
            Err(error) => Err(value::raise_file_error(error)),
        }
    }
}

/// Repositions the buffer to `start + consumed` so an under-read does not
/// discard unread data.
fn tw_reposition(instance: i64, start: usize, consumed: usize) -> Option<i64> {
    let target = i64::try_from(start.saturating_add(consumed)).unwrap_or(value::MAX_INT);
    if let Some(buffer) = tw_buffer(instance).filter(|buffer| tw_generic_buffer(*buffer)) {
        let args = [encode_int(target), encode_int(0)];
        crate::core::methods::call(buffer, b"seek".as_ptr(), 4, 2, args.as_ptr());
        return if exc::pending() { Some(NONE) } else { None };
    }
    let file = tw_file(instance)?;
    match file.seek(target, 0) {
        Ok(()) => None,
        Err(error) => Some(value::raise_file_error(error)),
    }
}

fn tw_consumed(
    instance: i64,
    read: &TwRead,
    prefix: &str,
    chars: usize,
) -> Result<usize, i64> {
    if !read.binary {
        return Ok(chars);
    }
    if prefix.len() == read.text.len() {
        // A full read consumes exactly the bytes the buffer held, including
        // any byte-order mark decoded away by a BOM codec.
        return Ok(read.bytes);
    }
    if chars == 0 {
        return Ok(0);
    }
    // Encoding the consumed prefix with the stream's own codec yields the
    // byte length of the source chunk (a BOM codec re-emits its BOM, which
    // is part of the first chunk).
    tw_encode(instance, prefix).map(|bytes| bytes.len())
}

/// Counts the code points in `text`, using the ASCII fast path.
fn tw_char_count(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
}

/// Translates universal-newline input for the text layer: `newline=None`
/// folds `\r\n` and `\r` to `\n`, while `newline=''` and an explicit newline
/// leave the data untouched (CPython returns it untranslated too).
fn tw_translate_read<'a>(text: &'a str, newline: Option<&str>) -> std::borrow::Cow<'a, str> {
    if newline.is_some() || !text.contains('\r') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(character);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Allocates the wrapper's translated read result as a Hydro string.
fn tw_alloc_translated(text: &str, newline: Option<&str>) -> i64 {
    match tw_translate_read(text, newline) {
        std::borrow::Cow::Borrowed(borrowed) => value::str_alloc_slice(borrowed),
        std::borrow::Cow::Owned(owned) => value::str_alloc(owned),
    }
}

/// Applies the write-side newline translation: `None` uses the platform line
/// separator, `''`/`'\n'` keep `\n`, and explicit `'\r'`/`'\r\n'` replace it.
fn tw_translate_write<'a>(
    text: &'a str,
    newline: Option<&str>,
) -> std::borrow::Cow<'a, str> {
    let replacement = match newline {
        None => {
            if cfg!(windows) {
                "\r\n"
            } else {
                "\n"
            }
        }
        Some("") | Some("\n") => "\n",
        Some("\r") => "\r",
        Some("\r\n") => "\r\n",
        // Validated by the constructor.
        Some(_) => "\n",
    };
    if replacement == "\n" || !text.contains('\n') {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(text.replace('\n', replacement))
    }
}

/// The first-line prefix of `text`, capped at `cap` characters, along with
/// its character length.
fn tw_line_prefix<'a>(
    text: &'a str,
    cap: usize,
    newline: Option<&str>,
) -> (&'a str, usize) {
    match newline {
        None | Some("") => {
            let mut chars = text.char_indices().take(cap).peekable();
            let mut byte_end = 0usize;
            let mut end_chars = 0usize;
            while let Some((index, character)) = chars.next() {
                byte_end = index + character.len_utf8();
                end_chars += 1;
                if character == '\n' {
                    return (&text[..byte_end], end_chars);
                }
                if character == '\r' {
                    if let Some(&(next_index, '\n')) = chars.peek() {
                        byte_end = next_index + 1;
                        end_chars += 1;
                    }
                    return (&text[..byte_end], end_chars);
                }
            }
            (&text[..byte_end], end_chars)
        }
        Some(separator) => {
            let cap_byte = if cap == 0 {
                0
            } else if cap >= text.len() {
                text.len()
            } else {
                text.char_indices()
                    .nth(cap)
                    .map(|(index, _)| index)
                    .unwrap_or(text.len())
            };
            let capped = &text[..cap_byte];
            if separator.is_empty() {
                return (capped, cap);
            }
            match capped.find(separator) {
                Some(position) => {
                    let end_byte = position + separator.len();
                    let end_chars = if capped[..end_byte].is_ascii() {
                        end_byte
                    } else {
                        capped[..end_byte].chars().count()
                    };
                    (&text[..end_byte], end_chars)
                }
                None => (capped, cap),
            }
        }
    }
}

/// Updates the `newlines` attribute with the newline kinds observed so far.
fn tw_record_newlines(instance: i64, text: &str) {
    // CPython tracks the observed line endings only in universal-newline
    // modes (`newline=None` or `newline=''`); with an explicit terminator the
    // attribute stays `None`.
    if let Some(separator) = tw_newline(instance) {
        if !separator.is_empty() {
            return;
        }
    }
    let mut seen = value::instance_attr(instance, TW_SEEN)
        .and_then(value::as_integer)
        .unwrap_or(0);
    let before = seen;
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                if bytes.get(index + 1) == Some(&b'\n') {
                    seen |= 4;
                    index += 1;
                } else {
                    seen |= 2;
                }
            }
            b'\n' => seen |= 1,
            _ => {}
        }
        index += 1;
    }
    if seen == before {
        return;
    }
    let mut names: Vec<&str> = Vec::new();
    if seen & 4 != 0 {
        names.push("\r\n");
    }
    if seen & 2 != 0 {
        names.push("\r");
    }
    if seen & 1 != 0 {
        names.push("\n");
    }
    let newlines = match names.as_slice() {
        [] => NONE,
        [only] => value::str_from_bytes(only.as_bytes()),
        names => value::tuple_new(
            names
                .iter()
                .map(|name| value::str_from_bytes(name.as_bytes()))
                .collect(),
        ),
    };
    io_store(instance, TW_SEEN, encode_int(seen));
    io_store(instance, "newlines", newlines);
}

fn tw_limit(args: &[i64], index: usize) -> Result<i64, i64> {
    match args.get(index).copied() {
        None | Some(NONE) => Ok(-1),
        Some(value) => match value::as_integer(value) {
            Some(limit) => Ok(limit),
            None => Err(exc::raise_with_message(
                TYPE_ERROR,
                &format!(
                    "argument should be integer or None, not {}",
                    value::type_name(value)
                ),
            )),
        },
    }
}

/// `TextIOWrapper.read(size)` over a live pipe.
///
/// A pipe cannot be read to end and repositioned, so `read(n)` consumes at
/// most the requested bytes while `read()` waits for end of file. For the
/// ASCII/UTF-8 streams `subprocess` uses, the byte count and the character
/// count coincide.
fn tw_stream_read(instance: i64, limit: i64) -> i64 {
    if let Some(error) = tw_check_open(instance) {
        return error;
    }
    let Some(file) = tw_file(instance) else {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    };
    let data = match file.read_bytes(if limit < 0 { None } else { Some(limit) }) {
        Ok(data) => data,
        Err(error) => return value::raise_file_error(error),
    };
    let text = match tw_decode(instance, &data) {
        Ok(text) => text,
        Err(error) => return error,
    };
    let text: String = if limit < 0 {
        text
    } else {
        text.chars()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect()
    };
    let newline = tw_newline(instance);
    tw_record_newlines(instance, &text);
    tw_alloc_translated(&text, newline)
}

/// `TextIOWrapper.readline(size)` over a live pipe.
///
/// `readline` must stop at the newline (or the byte limit) instead of reading
/// the stream to end: the writer stays open while the reader consumes one
/// line at a time.
fn tw_stream_readline(instance: i64, limit: i64) -> i64 {
    if let Some(error) = tw_check_open(instance) {
        return error;
    }
    let Some(file) = tw_file(instance) else {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    };
    let data = match file.readline_bytes(if limit < 0 { None } else { Some(limit) }) {
        Ok(Some(data)) => data,
        Ok(None) => return value::str_from_bytes(b""),
        Err(error) => return value::raise_file_error(error),
    };
    let text = match tw_decode(instance, &data) {
        Ok(text) => text,
        Err(error) => return error,
    };
    let text: String = if limit < 0 {
        text
    } else {
        text.chars()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect()
    };
    let newline = tw_newline(instance);
    tw_record_newlines(instance, &text);
    tw_alloc_translated(&text, newline)
}

/// `TextIOWrapper.read(size=-1)`.
fn tw_read(instance: i64, limit: i64) -> i64 {
    if tw_file(instance).is_some_and(|file| file.is_pipe()) {
        return tw_stream_read(instance, limit);
    }
    let read = match tw_read_remaining(instance) {
        Ok(read) => read,
        Err(error) => return error,
    };
    let total = tw_char_count(&read.text);
    let take = if limit < 0 {
        total
    } else {
        usize::try_from(limit).unwrap_or(usize::MAX).min(total)
    };
    let partial: String;
    let prefix: &str = if take == total {
        &read.text
    } else {
        partial = read.text.chars().take(take).collect();
        &partial
    };
    let consumed = match tw_consumed(instance, &read, prefix, take) {
        Ok(consumed) => consumed,
        Err(error) => return error,
    };
    // A full read leaves the buffer at end-of-file, so no seek is needed.
    // This matters for a live pipe, whose underlying read already consumed
    // the data and which cannot be repositioned.
    if take < total {
        if let Some(error) = tw_reposition(instance, read.start, consumed) {
            return error;
        }
    }
    tw_record_newlines(instance, prefix);
    let newline = tw_newline(instance);
    tw_alloc_translated(prefix, newline)
}

/// `TextIOWrapper.readline(size=-1)`.
fn tw_readline(instance: i64, limit: i64) -> i64 {
    if tw_file(instance).is_some_and(|file| file.is_pipe()) {
        return tw_stream_readline(instance, limit);
    }
    let read = match tw_read_remaining(instance) {
        Ok(read) => read,
        Err(error) => return error,
    };
    let cap = if limit < 0 {
        usize::MAX
    } else {
        usize::try_from(limit).unwrap_or(usize::MAX)
    };
    let newline = tw_newline(instance);
    let (prefix, end) = tw_line_prefix(&read.text, cap, newline);
    let consumed = match tw_consumed(instance, &read, prefix, end) {
        Ok(consumed) => consumed,
        Err(error) => return error,
    };
    // A full read already left the buffer at end-of-file; a live pipe cannot
    // be repositioned at all.
    if prefix.len() < read.text.len() {
        if let Some(error) = tw_reposition(instance, read.start, consumed) {
            return error;
        }
    }
    tw_record_newlines(instance, prefix);
    tw_alloc_translated(prefix, newline)
}

/// `TextIOWrapper.readlines(hint=-1)`.
fn tw_readlines(instance: i64, hint: i64) -> i64 {
    let result = value::list_new(Vec::new());
    let roots = heap::root_values(&[result]);
    let mut total = 0usize;
    loop {
        let line = tw_readline(instance, -1);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        let Some(text) = value::as_str(line) else {
            heap::release_roots(roots);
            return NONE;
        };
        if text.is_empty() {
            break;
        }
        total = total.saturating_add(text.chars().count());
        container::list_append(result, line);
        if hint > 0 && total >= usize::try_from(hint).unwrap_or(usize::MAX) {
            break;
        }
    }
    heap::release_roots(roots);
    result
}

/// `TextIOWrapper.write(text)`.
fn tw_write(instance: i64, argument: i64) -> i64 {
    if let Some(error) = tw_check_open(instance) {
        return error;
    }
    let Some(data) = value::as_str_data(argument) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "write() argument must be str, not {}",
                value::type_name(argument)
            ),
        );
    };
    let text = data.as_str();
    let ascii = data.is_ascii();
    let char_len = data.char_len();
    let newline = tw_newline(instance);
    let translated = tw_translate_write(text, newline);
    let buffer = tw_buffer(instance);
    if let Some(stream) = buffer.and_then(bytes_io_instance) {
        let encoding = tw_encoding(instance);
        let mut bytes = match tw_encode_for(instance, encoding, &translated) {
            Ok(bytes) => bytes,
            Err(error) => return error,
        };
        // A BOM-form codec writes its marker once, at the start of the
        // stream. BytesIO has no BOM state of its own, so suppress the marker
        // on every later write (the minidom encoding test catches repeated
        // `utf-16` BOMs inside one document).
        let position = value::as_integer(bytes_io_method("tell", &[stream])).unwrap_or(0);
        if position > 0 {
            let bom = match encoding.name() {
                "utf-8-sig" => 3,
                "utf-16" => 2,
                "utf-32" => 4,
                _ => 0,
            };
            if bom > 0
                && bytes.len() >= bom
                && matches!(
                    &bytes[..bom],
                    [0xEF, 0xBB, 0xBF]
                        | [0xFF, 0xFE]
                        | [0xFE, 0xFF]
                        | [0xFF, 0xFE, 0x00, 0x00]
                        | [0x00, 0x00, 0xFE, 0xFF]
                )
            {
                bytes.drain(..bom);
            }
        }
        let chunk = value::bytes_new(bytes);
        // A Python subclass of `io.BytesIO` may override `write` (click's
        // `BytesIOCopy` mirrors every chunk into another stream). Dispatch
        // through the method table so the override runs; the plain native
        // BytesIO keeps the direct state write.
        let overridden = value::instance_class_value(stream)
            .and_then(|class| value::class_lookup_owner(class, "write"))
            .is_some_and(|owner| owner != bytes_io_class());
        let result = if overridden {
            let roots = heap::root_values(&[stream, chunk]);
            let written = crate::methods::call(
                stream,
                b"write".as_ptr(),
                "write".len(),
                1,
                [chunk].as_ptr(),
            );
            heap::release_roots(roots);
            written
        } else {
            bytes_io_method("write", &[stream, chunk])
        };
        if exc::pending() {
            return result;
        }
        return encode_int(char_len as i64);
    }
    let Some(file) = buffer.and_then(value::as_file) else {
        return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
    };
    let written = if file.binary() {
        match tw_encode(instance, &translated) {
            Ok(bytes) => file.write_bytes(&bytes),
            Err(error) => return error,
        }
    } else {
        // Newline replacements are ASCII, so translation never changes the
        // ASCII flag; only `\r\n` changes the character count.
        let translated_chars = match &translated {
            std::borrow::Cow::Borrowed(_) => char_len,
            std::borrow::Cow::Owned(owned) => tw_char_count(owned),
        };
        file.write_plain(translated.as_ref(), ascii, translated_chars)
    };
    match written {
        Ok(_) => encode_int(char_len as i64),
        Err(error) => value::raise_file_error(error),
    }
}

/// `TextIOWrapper.writelines(lines)`.
fn tw_writelines(instance: i64, argument: i64) -> i64 {
    if let Some(error) = tw_check_open(instance) {
        return error;
    }
    let iterator = iter::iter_of(argument);
    if exc::pending() {
        return iterator;
    }
    let roots = heap::root_values(&[iterator]);
    let result = loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            break item;
        }
        if status == 0 {
            break NONE;
        }
        let item_roots = heap::root_values(&[item]);
        let written = tw_write(instance, item);
        heap::release_roots(item_roots);
        if exc::pending() {
            break written;
        }
    };
    heap::release_roots(roots);
    result
}

fn tw_close(instance: i64) -> i64 {
    if value::instance_attr(instance, "closed") == Some(TRUE) {
        // Closing an already detached wrapper reports the detached state;
        // closing a closed wrapper is an idempotent no-op.
        if tw_buffer(instance).is_none() {
            return exc::raise_with_message(VALUE_ERROR, "underlying buffer has been detached");
        }
        return NONE;
    }
    if let Some(stream) = tw_buffer(instance).and_then(bytes_io_instance) {
        bytes_io_method("close", &[stream]);
    } else if let Some(buffer) = tw_buffer(instance).filter(|buffer| tw_generic_buffer(*buffer)) {
        crate::core::methods::call(buffer, b"close".as_ptr(), 5, 0, std::ptr::null());
    } else if let Some(file) = tw_file(instance) {
        file.close();
    }
    io_store(instance, "closed", TRUE);
    NONE
}

/// Dispatches `io.TextIOWrapper.<method>`; the receiver is `args[0]`.
fn text_io_wrapper_method(method: &str, args: &[i64]) -> i64 {
    let Some(&instance) = args.first() else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!("TextIOWrapper.{method}() missing self"),
        );
    };
    match method {
        "read" => {
            let limit = match tw_limit(args, 1) {
                Ok(limit) => limit,
                Err(error) => return error,
            };
            tw_read(instance, limit)
        }
        "readline" => {
            let limit = match tw_limit(args, 1) {
                Ok(limit) => limit,
                Err(error) => return error,
            };
            tw_readline(instance, limit)
        }
        "readlines" => {
            let hint = match tw_limit(args, 1) {
                Ok(hint) => hint,
                Err(error) => return error,
            };
            tw_readlines(instance, hint)
        }
        "write" => {
            let Some(argument) = args.get(1).copied() else {
                return exc::raise_with_message(TYPE_ERROR, "write() missing required argument");
            };
            tw_write(instance, argument)
        }
        "writelines" => {
            let Some(argument) = args.get(1).copied() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "writelines() missing required argument",
                );
            };
            tw_writelines(instance, argument)
        }
        "close" => tw_close(instance),
        "flush" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            if let Some(stream) = tw_buffer(instance).and_then(bytes_io_instance) {
                return bytes_io_method("flush", &[stream]);
            }
            match tw_file(instance).map(|file| file.flush()) {
                Some(Ok(())) => NONE,
                Some(Err(error)) => value::raise_file_error(error),
                None => exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file."),
            }
        }
        "seek" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            let Some(&offset) = args.get(1) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "seek() missing required argument 'pos'",
                );
            };
            let Some(offset) = value::as_integer(offset) else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "integer argument expected, got {}",
                        value::type_name(offset)
                    ),
                );
            };
            let whence = match args.get(2).copied() {
                None | Some(NONE) => 0,
                Some(value) => match value::as_integer(value) {
                    Some(whence) => whence,
                    None => {
                        return exc::raise_with_message(
                            TYPE_ERROR,
                            &format!("integer argument expected, got {}", value::type_name(value)),
                        )
                    }
                },
            };
            let Some(file) = tw_file(instance) else {
                if let Some(stream) = tw_buffer(instance).and_then(bytes_io_instance) {
                    let arguments = [stream, encode_int(offset), encode_int(whence)];
                    return bytes_io_method("seek", &arguments);
                }
                return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
            };
            match file.seek(offset, whence) {
                Ok(()) => match file.tell() {
                    Ok(position) => encode_int(i64::try_from(position).unwrap_or(value::MAX_INT)),
                    Err(error) => value::raise_file_error(error),
                },
                Err(error) => value::raise_file_error(error),
            }
        }
        "tell" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            if let Some(stream) = tw_buffer(instance).and_then(bytes_io_instance) {
                return bytes_io_method("tell", &[stream]);
            }
            match tw_file(instance).map(|file| file.tell()) {
                Some(Ok(position)) => encode_int(i64::try_from(position).unwrap_or(value::MAX_INT)),
                Some(Err(error)) => value::raise_file_error(error),
                None => exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file."),
            }
        }
        // `TextIOWrapper.buffer` is a read-only getset returning the wrapped
        // binary stream. It stays available while the wrapper is open; a
        // detached wrapper has no buffer left.
        "buffer" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            value::instance_attr(instance, "buffer").unwrap_or(NONE)
        }
        "readable" | "writable" | "seekable" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            let Some(file) = tw_file(instance) else {
                return exc::raise_with_message(VALUE_ERROR, "I/O operation on closed file.");
            };
            value::bool_value(match method {
                "readable" => file.is_readable(),
                "writable" => file.is_writable(),
                _ => file.is_seekable(),
            })
        }
        "isatty" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            match tw_file(instance).map(|file| file.isatty()) {
                Some(Ok(tty)) => value::bool_value(tty),
                Some(Err(error)) => value::raise_file_error(error),
                None => FALSE,
            }
        }
        "fileno" => tw_fileno(instance),
        "detach" => {
            let Some(buffer) = tw_buffer(instance) else {
                return exc::raise_with_message(VALUE_ERROR, "underlying buffer has been detached");
            };
            // CPython's `detach()` flushes the wrapper before releasing the
            // buffer so buffered writes reach the underlying stream.
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            if let Some(stream) = bytes_io_instance(buffer) {
                let flushed = bytes_io_method("flush", &[stream]);
                if exc::pending() {
                    return flushed;
                }
            } else if tw_generic_buffer(buffer) {
                let flushed = crate::core::methods::call(
                    buffer,
                    b"flush".as_ptr(),
                    "flush".len(),
                    0,
                    std::ptr::null(),
                );
                if exc::pending() {
                    return flushed;
                }
            } else if let Some(file) = value::as_file(buffer) {
                if let Err(error) = file.flush() {
                    return value::raise_file_error(error);
                }
            }
            io_store(instance, TW_BUFFER, NONE);
            io_store(instance, "buffer", NONE);
            io_store(instance, "closed", TRUE);
            buffer
        }
        "__enter__" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            instance
        }
        "__exit__" => {
            tw_close(instance);
            FALSE
        }
        "__iter__" => {
            if let Some(error) = tw_check_open(instance) {
                return error;
            }
            instance
        }
        "__next__" => {
            let line = tw_readline(instance, -1);
            if exc::pending() {
                return line;
            }
            match value::as_str(line) {
                Some("") => exc::raise_with_message(exc::STOP_ITERATION, ""),
                _ => line,
            }
        }
        _ => missing_attribute("io", method),
    }
}

/// Parsed `open` mode and optional arguments before the raw stream is opened.
struct OpenArguments {
    mode: OpenMode,
    /// Original mode text, used for `invalid mode` diagnostics.
    mode_text: String,
    /// Explicit integer `buffering`, or `None` when omitted/`None`.
    buffering: Option<i64>,
    /// Explicit `encoding` name, or `None` when omitted/`None`.
    encoding: Option<String>,
    /// Explicit `errors` handler name, or `None` when omitted/`None`.
    errors: Option<String>,
    /// Explicit `newline` string, or `None` when omitted/`None`.
    newline: Option<String>,
}

impl OpenArguments {
    /// Validates the options CPython checks after opening (and truncating) the
    /// raw path/descriptor and builds the buffering configuration.
    ///
    /// Text buffering=0, illegal newline values and unknown codec names are
    /// validated here so a missing path or bad descriptor wins, matching
    /// CPython 3.14's `open` ordering. A codec error-handler name is not
    /// validated at open time; it raises `LookupError` only when an error
    /// occurs.
    fn resolve(&self) -> Result<(value::FileEncoding, value::FileConfig), i64> {
        if self.mode.binary {
            let buffer = match self.buffering {
                None => value::BufferMode::Default,
                Some(n) if n < 0 => value::BufferMode::Default,
                Some(0) => value::BufferMode::Unbuffered,
                // Line buffering is unsupported in binary mode; CPython
                // warned while parsing arguments and uses the default buffer.
                Some(1) => value::BufferMode::Default,
                Some(n) => value::BufferMode::Size(
                    usize::try_from(n).unwrap_or(usize::MAX),
                ),
            };
            return Ok((
                value::FileEncoding::Utf8,
                value::FileConfig {
                    buffer,
                    newline: value::NewlineMode::Universal,
                    errors: "strict".to_string(),
                },
            ));
        }
        if self.buffering == Some(0) {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "can't have unbuffered text I/O",
            ));
        }
        let newline = match self.newline.as_deref() {
            None => value::NewlineMode::Universal,
            Some("") => value::NewlineMode::Untranslated,
            Some("\n") => value::NewlineMode::Lf,
            Some("\r") => value::NewlineMode::Cr,
            Some("\r\n") => value::NewlineMode::CrLf,
            Some(other) => {
                return Err(exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("illegal newline value: {other}"),
                ))
            }
        };
        let encoding = match self.encoding.as_deref() {
            None => value::FileEncoding::Utf8,
            Some(name) => match value::FileEncoding::from_name(name) {
                Some(encoding) => encoding,
                None => {
                    return Err(exc::raise_with_message(
                        LOOKUP_ERROR,
                        &format!("unknown encoding: {name}"),
                    ))
                }
            },
        };
        let buffer = match self.buffering {
            None => value::BufferMode::Default,
            Some(n) if n < 0 => value::BufferMode::Default,
            Some(1) => value::BufferMode::LineBuffered,
            Some(n) => value::BufferMode::Size(
                usize::try_from(n).unwrap_or(usize::MAX),
            ),
        };
        let errors = self.errors.clone().unwrap_or_else(|| "strict".to_string());
        Ok((encoding, value::FileConfig { buffer, newline, errors }))
    }
}

/// Parses `open`'s mode and optional arguments before the raw stream exists.
///
/// Both the path and descriptor forms share CPython's mode grammar and
/// argument-type checks: the mode is `str`, `buffering` is an integer fitting
/// C `int`, and `encoding`/`errors`/`newline` are `str` or `None`. Mode syntax
/// is validated next, and binary mode rejects every non-`None` text-only
/// argument with CPython's wording. Semantic checks that CPython performs
/// after opening the raw stream are deferred to [`OpenArguments::resolve`].
fn parse_open_arguments(args: &[i64]) -> Result<OpenArguments, i64> {
    // Mode type first, then the optional slots in declaration order; CPython
    // validates these before it parses the mode value.
    let mode_text = match args.get(1).copied() {
        None | Some(NONE) => "r".to_string(),
        Some(mode) => match value::as_str(mode) {
            Some(text) => text.to_string(),
            None => {
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "open() argument 'mode' must be str, not {}",
                        value::type_name(mode)
                    ),
                ))
            }
        },
    };
    // Slot 2 is `buffering`; CPython converts it to a C int before opening, so
    // huge values raise OverflowError and non-integers raise TypeError.
    let buffering = match args.get(2).copied() {
        None | Some(NONE) => None,
        Some(arg) => match value::as_integer(arg) {
            Some(buffering) => {
                if i32::try_from(buffering).is_err() {
                    return Err(exc::raise_with_message(
                        OVERFLOW_ERROR,
                        "Python int too large to convert to C int",
                    ));
                }
                Some(buffering)
            }
            None => {
                if value::as_bigint(arg).is_some() {
                    return Err(exc::raise_with_message(
                        OVERFLOW_ERROR,
                        "Python int too large to convert to C int",
                    ));
                }
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "open() argument 'buffering' must be an integer, not {}",
                        value::type_name(arg)
                    ),
                ));
            }
        },
    };
    // Slots 3-5 are text options; their types are checked in every mode
    // before binary mode rejects non-None values.
    let encoding = match args.get(3).copied() {
        None | Some(NONE) => None,
        Some(arg) => match value::as_str(arg) {
            Some(name) => Some(name.to_string()),
            None => {
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "open() argument 'encoding' must be str or None, not {}",
                        value::type_name(arg)
                    ),
                ))
            }
        },
    };
    let errors = match args.get(4).copied() {
        None | Some(NONE) => None,
        Some(arg) => match value::as_str(arg) {
            Some(name) => Some(name.to_string()),
            None => {
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "open() argument 'errors' must be str or None, not {}",
                        value::type_name(arg)
                    ),
                ))
            }
        },
    };
    let newline = match args.get(5).copied() {
        None | Some(NONE) => None,
        Some(arg) => match value::as_str(arg) {
            Some(text) => Some(text.to_string()),
            None => {
                return Err(exc::raise_with_message(
                    TYPE_ERROR,
                    &format!(
                        "open() argument 'newline' must be str or None, not {}",
                        value::type_name(arg)
                    ),
                ))
            }
        },
    };
    let mode = match parse_mode(&mode_text) {
        Ok(mode) => mode,
        Err(message) => return Err(exc::raise_with_message(VALUE_ERROR, &message)),
    };
    if mode.binary {
        // CPython rejects every text-only argument in binary mode instead of
        // ignoring it, so a caller cannot assume an encoding was applied.
        for (present, name, article) in [
            (encoding.is_some(), "encoding", "an"),
            (errors.is_some(), "errors", "an"),
            (newline.is_some(), "newline", "a"),
        ] {
            if present {
                return Err(exc::raise_with_message(
                    VALUE_ERROR,
                    &format!("binary mode doesn't take {article} {name} argument"),
                ));
            }
        }
        // CPython emits this warning while selecting the buffering mode,
        // before the raw path/descriptor is opened.
        if buffering == Some(1) {
            let _ = crate::modules::warnings::warn_category(
                "line buffering (buffering=1) isn't supported in binary mode, the default buffer size will be used",
                crate::exc::RUNTIME_WARNING,
            );
            if exc::pending() {
                return Err(NONE);
            }
        }
    }
    Ok(OpenArguments {
        mode,
        mode_text,
        buffering,
        encoding,
        errors,
        newline,
    })
}

/// Converts an integer file-descriptor argument the way CPython does.
#[cfg(unix)]
fn fd_argument(argument: i64) -> Result<libc::c_int, i64> {
    let Some(fd) = value::as_integer(argument) else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "expected str, bytes or os.PathLike object, not {}",
                value::type_name(argument)
            ),
        ));
    };
    i32::try_from(fd).map_err(|_| {
        exc::raise_with_message(OVERFLOW_ERROR, "Python int too large to convert to C int")
    })
}

/// Raises the `OSError` CPython reports for a bad descriptor.
#[cfg(unix)]
fn fd_os_error(error: std::io::Error) -> i64 {
    let text = error.to_string();
    let detail = text.split(" (os error").next().unwrap_or(text.as_str());
    match error.raw_os_error() {
        Some(code) => exc::raise_with_message(OS_ERROR, &format!("[Errno {code}] {detail}")),
        None => exc::raise_with_message(OS_ERROR, detail),
    }
}

/// `io.open(fd, ...)`: wraps an existing descriptor.
///
/// `closefd` defaults to `True`; when it is `False` the caller keeps its
/// descriptor and the stream owns a duplicate instead, so closing the stream
/// never closes the caller's fd.
#[cfg(unix)]
fn io_open_fd(args: &[i64]) -> i64 {
    let fd = match fd_argument(args[0]) {
        Ok(fd) => fd,
        Err(raised) => return raised,
    };
    let parsed = match parse_open_arguments(args) {
        Ok(parsed) => parsed,
        Err(raised) => return raised,
    };
    let closefd = match args.get(6).copied() {
        None | Some(NONE) => true,
        Some(argument) => value::truthy(argument),
    };
    // Validate and take ownership/duplicate before the semantic text checks:
    // CPython opens the raw `FileIO` first, so a bad descriptor wins over an
    // illegal newline and a failing wrapper constructor still closes the
    // descriptor the raw stream took ownership of (`closefd=True`) while
    // leaving the caller's descriptor open when `closefd=False`.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
        return fd_os_error(std::io::Error::last_os_error());
    }
    let owned = if closefd {
        fd
    } else {
        // SAFETY: `dup` only inspects the validated descriptor.
        let duplicated = unsafe { libc::dup(fd) };
        if duplicated < 0 {
            return fd_os_error(std::io::Error::last_os_error());
        }
        duplicated
    };
    let (file_encoding, config) = match parsed.resolve() {
        Ok(resolved) => resolved,
        Err(raised) => {
            // SAFETY: `owned` is the descriptor this stream took ownership of
            // (either the caller's fd when `closefd=True` or our duplicate).
            unsafe { libc::close(owned); }
            return raised;
        }
    };
    let opened = open_fd_file(fd, owned, &parsed.mode, file_encoding, config);
    value::file_set_encoding_display(opened, parsed.encoding.clone());
    opened
}

#[cfg(not(unix))]
fn io_open_fd(_args: &[i64]) -> i64 {
    exc::raise_with_message(
        NOT_IMPLEMENTED_ERROR,
        "opening a file descriptor is not supported on this platform",
    )
}

/// Calls the fd-backed configured file constructor matching `mode`.
///
/// `name` is the caller's original descriptor, used only for the object's
/// `name` attribute; `owned` is the descriptor the stream may close. A binary
/// stream configured with [`value::BufferMode::Unbuffered`] is raw
/// (`io.FileIO`): the configured constructors keep its reads and writes direct
/// and the view reports the raw class. Every other mode keeps the
/// constructor's buffered (or text) class.
#[cfg(unix)]
fn open_fd_file(
    name: i32,
    owned: libc::c_int,
    mode: &OpenMode,
    encoding: value::FileEncoding,
    config: value::FileConfig,
) -> i64 {
    let path = format!("<fd {name}>");
    let unbuffered = config.buffer == value::BufferMode::Unbuffered;
    let opened = match (mode.base, mode.plus) {
        ('r', false) => value::file_new_fd_read_configured(
            path,
            owned,
            mode.base,
            mode.binary,
            encoding,
            config,
        ),
        (_, true) => value::file_new_fd_read_write_configured(
            path,
            owned,
            mode.base,
            mode.binary,
            encoding,
            config,
        ),
        _ => value::file_new_fd_write_configured(
            path,
            owned,
            mode.base,
            mode.binary,
            encoding,
            config,
        ),
    };
    if unbuffered {
        if let Some(file) = value::as_file(opened) {
            file.set_class(value::FileClass::FileIO);
        }
    }
    value::file_set_path_display(opened, value::PathDisplay::Fd(name));
    opened
}

pub(crate) fn io_open(args: &[i64]) -> i64 {
    // An integer first argument names an open file descriptor, not a path;
    // it must not run through the filesystem path protocol.
    if value::as_integer(args[0]).is_some() {
        return io_open_fd(args);
    }
    // `io.open` runs every path argument through the filesystem path
    // protocol: `str`, `bytes` and any `os.PathLike` (a native path value or
    // an object with `__fspath__`). Bytes paths keep their raw encoding.
    let Some(path_os) = crate::modules::os::os_path_os_string(args[0]) else {
        if exc::pending() {
            return NONE;
        }
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "expected str, bytes or os.PathLike object, not {}",
                value::type_name(args[0])
            ),
        );
    };
    let path = path_os.to_string_lossy().into_owned();
    let bytes_path = if value::as_str(args[0]).is_some() || value::as_path(args[0]).is_some() {
        None
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            Some(path_os.as_os_str().as_bytes().to_vec())
        }
        #[cfg(not(unix))]
        {
            Some(path.clone().into_bytes())
        }
    };

    let parsed = match parse_open_arguments(args) {
        Ok(parsed) => parsed,
        Err(raised) => return raised,
    };
    let mode_base = parsed.mode.base;
    let mode_binary = parsed.mode.binary;
    let mode_plus = parsed.mode.plus;
    // For a path, `closefd=False` is meaningless: the runtime owns the handle
    // it opened. CPython rejects it rather than silently ignoring it.
    if let Some(&closefd) = args.get(6) {
        if closefd != NONE && !value::truthy(closefd) {
            return exc::raise_with_message(VALUE_ERROR, "Cannot use closefd=False with file name");
        }
    }

    let (opened, unbuffered) = match (mode_base, mode_binary, mode_plus) {
        // Binary read mode keeps a live descriptor so `os.lseek(fd, ...)`
        // affects subsequent reads; text mode decodes the snapshot once for
        // newline/error handling.
        ('r', true, false) => match std::fs::File::open(&path) {
            Ok(file) => {
                let (_, config) = match parsed.resolve() {
                    Ok(resolved) => resolved,
                    Err(raised) => return raised,
                };
                let unbuffered = config.buffer == value::BufferMode::Unbuffered;
                (
                    value::file_new_read_binary_live_configured(path, file, config),
                    unbuffered,
                )
            }
            Err(error) => return os_failure(&path, &error),
        },
        ('r', false, false) => match std::fs::File::open(&path) {
            Ok(mut file) => {
                let (file_encoding, config) = match parsed.resolve() {
                    Ok(resolved) => resolved,
                    Err(raised) => return raised,
                };
                let unbuffered = config.buffer == value::BufferMode::Unbuffered;
                use std::io::Read as _;
                let mut content = Vec::new();
                if let Ok(metadata) = file.metadata() {
                    content.reserve(usize::try_from(metadata.len()).unwrap_or(0));
                }
                if let Err(error) = file.read_to_end(&mut content) {
                    return os_failure(&path, &error);
                }
                drop(file);
                (
                    value::file_new_read_encoded_configured(
                        path,
                        content,
                        file_encoding,
                        config,
                    ),
                    unbuffered,
                )
            }
            Err(error) => return os_failure(&path, &error),
        },
        (base, binary, plus) => {
            // Update modes open one real read/write descriptor; plain write
            // modes keep the write-only body.
            let opened = match (base, mode_plus) {
                ('r', true) => std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path),
                ('w', false) => std::fs::File::create(&path),
                ('w', true) => std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&path),
                ('a', false) => std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&path),
                ('a', true) => std::fs::OpenOptions::new()
                    .append(true)
                    .read(true)
                    .create(true)
                    .open(&path),
                ('x', false) => std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path),
                ('x', true) => std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&path),
                // `parse_mode` only returns one of the four letters above.
                _ => {
                    return exc::raise_with_message(
                        VALUE_ERROR,
                        &format!("invalid mode: '{}'", parsed.mode_text),
                    )
                }
            };
            match opened {
                Ok(file) => {
                    let (file_encoding, config) = match parsed.resolve() {
                        Ok(resolved) => resolved,
                        Err(raised) => return raised,
                    };
                    let unbuffered = config.buffer == value::BufferMode::Unbuffered;
                    let opened = if plus {
                        value::file_new_read_write_encoded_configured(
                            path,
                            base,
                            file,
                            binary,
                            file_encoding,
                            config,
                        )
                    } else {
                        value::file_new_write_encoded_configured(
                            path,
                            base,
                            file,
                            binary,
                            file_encoding,
                            config,
                        )
                    };
                    (opened, unbuffered)
                }
                Err(error) => return os_failure(&path, &error),
            }
        }
    };
    value::file_set_encoding_display(opened, parsed.encoding.clone());
    // An unbuffered binary stream is the raw `io.FileIO`, exactly like
    // `io.open(fd, 'wb', 0)` for a descriptor.
    if mode_binary && unbuffered {
        if let Some(file) = value::as_file(opened) {
            file.set_class(value::FileClass::FileIO);
        }
    }
    if let Some(bytes) = bytes_path {
        value::file_set_path_display(opened, value::PathDisplay::Bytes(bytes));
    }
    opened
}

/// Raises the errno-mapped `OSError` subclass for a failed `open`, naming the
/// path. `std::io::Error` keeps the raw errno, so `OSError(errno, strerror,
/// filename)` goes through the same constructor CPython uses; the runtime's
/// PEP 3151 mapping then selects `FileNotFoundError`, `PermissionError`, …
fn os_failure(path: &str, error: &std::io::Error) -> i64 {
    let Some(errno) = error.raw_os_error() else {
        return exc::raise_with_message(OS_ERROR, &format!("{error}: '{path}'"));
    };
    // `std::io::Error`'s display appends " (os error N)"; `strerror` is the
    // bare platform text.
    let display = error.to_string();
    let strerror = display
        .split_once(" (os error ")
        .map_or(display.as_str(), |(text, _)| text);
    let errno_value = ops::int_result(i64::from(errno));
    let strerror_value = value::str_alloc(strerror.to_string());
    let filename_value = value::str_alloc(path.to_string());
    let roots = crate::heap::root_values(&[errno_value, strerror_value, filename_value]);
    let exception =
        exc::os_error_from_call(OS_ERROR, &[errno_value, strerror_value, filename_value], &[]);
    if exception == NONE {
        crate::heap::release_roots(roots);
        return NONE;
    }
    let exception_roots = crate::heap::root_values(&[exception]);
    crate::heap::release_roots(roots);
    let raised = exc::raise_value(exception);
    crate::heap::release_roots(exception_roots);
    raised
}

/// Parsed `io.open` mode string.
pub(crate) struct OpenMode {
    /// One of `r`, `w`, `a`, `x`.
    pub(crate) base: char,
    /// `true` for `b`, `false` for text (the default and explicit `t`).
    pub(crate) binary: bool,
    /// `true` when the mode contains `+` (open for reading and writing).
    pub(crate) plus: bool,
}

/// Validates a mode string and returns its base letter plus binary flag.
///
/// Exactly one base letter and at most one of `b`/`t` are allowed (so `bt` is
/// invalid); `b` and `t` may appear in any position relative to the base.
/// A single `+` selects read/write mode.
pub(crate) fn parse_mode(mode: &str) -> Result<OpenMode, String> {
    let mut base = None;
    let mut binary = None;
    let mut plus = false;
    for ch in mode.chars() {
        match ch {
            'r' | 'w' | 'a' | 'x' => {
                if base.is_some() {
                    return Err(format!("invalid mode: '{mode}'"));
                }
                base = Some(ch);
            }
            'b' | 't' => {
                if binary.is_some() {
                    return Err(format!("invalid mode: '{mode}'"));
                }
                binary = Some(ch == 'b');
            }
            '+' => {
                if plus {
                    return Err(format!("invalid mode: '{mode}'"));
                }
                plus = true;
            }
            _ => return Err(format!("invalid mode: '{mode}'")),
        }
    }
    let base = base.ok_or_else(|| format!("invalid mode: '{mode}'"))?;
    Ok(OpenMode {
        base,
        binary: binary.unwrap_or(false),
        plus,
    })
}

// -------------------------------------------------------------------------
// Registry hooks
// -------------------------------------------------------------------------

/// Positional `io`/`_io` dispatch; both import spellings share one
/// implementation.
fn io_call_module(_module: &str, function: &str, args: &[i64]) -> i64 {
    io_call(function, args)
}

/// Keyword-aware `io`/`_io` dispatch. The ABI binder has already moved the
/// declared parameter names into positional slots, so `io_call_kw` only has to
/// reject the names that remain.
fn io_call_kw_module(
    _module: &str,
    function: &str,
    args: &[i64],
    keywords: &[(String, i64)],
) -> i64 {
    io_call_kw(function, args, keywords)
}

/// Materialises the class values the central spec declares as constructors,
/// plus the `_io` underscore aliases. Both spellings share the cached class
/// objects, so identity and `isinstance` hold across `io` and `_io`.
fn io_getattr(module: &str, name: &str) -> Option<i64> {
    if module == "_io" {
        match name {
            "_IOBase" => return Some(io_base_class("IOBase")),
            "_RawIOBase" => return Some(io_base_class("RawIOBase")),
            "_TextIOBase" => return Some(io_base_class("TextIOBase")),
            "_BufferedIOBase" => return Some(io_base_class("BufferedIOBase")),
            "_BytesIO" => return Some(bytes_io_class()),
            "_StringIO" => return Some(string_io_class()),
            "_TextIOWrapper" => return Some(text_io_wrapper_class()),
            "_IncrementalNewlineDecoder" => return Some(incremental_newline_decoder_class()),
            "_FileIO" => return Some(io_file_class(value::FileClass::FileIO)),
            "_BufferedReader" => return Some(io_file_class(value::FileClass::BufferedReader)),
            "_BufferedWriter" => return Some(io_file_class(value::FileClass::BufferedWriter)),
            "_BufferedRandom" => return Some(io_file_class(value::FileClass::BufferedRandom)),
            _ => {}
        }
    }
    if matches!(module, "io" | "_io") {
        match name {
            "IOBase" => return Some(io_base_class("IOBase")),
            "RawIOBase" => return Some(io_base_class("RawIOBase")),
            "TextIOBase" => return Some(io_base_class("TextIOBase")),
            "BufferedIOBase" => return Some(io_base_class("BufferedIOBase")),
            "StringIO" => return Some(string_io_class()),
            "BytesIO" => return Some(bytes_io_class()),
            "TextIOWrapper" => return Some(text_io_wrapper_class()),
            "IncrementalNewlineDecoder" => return Some(incremental_newline_decoder_class()),
            "FileIO" => return Some(io_file_class(value::FileClass::FileIO)),
            "BufferedReader" => return Some(io_file_class(value::FileClass::BufferedReader)),
            "BufferedWriter" => return Some(io_file_class(value::FileClass::BufferedWriter)),
            "BufferedRandom" => return Some(io_file_class(value::FileClass::BufferedRandom)),
            "BufferedRWPair" => return Some(buffered_rw_pair_class()),
            // `Lib/io.py`'s simple blocking-I/O ABCs; pure Python, so `_io`
            // does not expose them.
            "Reader" if module == "io" => return Some(io_protocol_class("Reader")),
            "Writer" if module == "io" => return Some(io_protocol_class("Writer")),
            _ => {}
        }
    }
    None
}

/// The `io`/`_io` constants. `SEEK_*` also live on `os`; `DEFAULT_BUFFER_SIZE`,
/// `UnsupportedOperation` and `__all__` are only declared by `io`.
fn io_constant(module: &str, name: &str) -> Option<i64> {
    if !matches!(module, "io" | "_io") {
        return None;
    }
    match name {
        "SEEK_SET" => return Some(encode_int(0)),
        "SEEK_CUR" => return Some(encode_int(1)),
        "SEEK_END" => return Some(encode_int(2)),
        _ => {}
    }
    if module != "io" {
        return None;
    }
    match name {
        "DEFAULT_BUFFER_SIZE" => Some(encode_int(8192)),
        "UnsupportedOperation" => Some(io_unsupported_operation_class()),
        "BlockingIOError" => Some(exc::exception_class(exc::BLOCKING_IO_ERROR)),
        "__all__" => Some(io_all_list()),
        _ => None,
    }
}

/// Method specs this file owns beyond the shared `specs::SPECS` table.
///
/// `StringIO.truncate`, `StringIO.__iter__` and `StringIO.__next__` are
/// declared here so the directory module can add them without a second table;
/// every other name falls through to [`specs::function_spec`].
fn io_function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    static TRUNCATE: stdlib::FunctionSpec = stdlib::FunctionSpec {
        name: "StringIO.truncate",
        min_args: 1,
        max_args: 2,
        ret: hydro_ir::Type::Int,
        params: &[],
        dynamic_keywords: false,
    };
    static ITER: stdlib::FunctionSpec = stdlib::FunctionSpec {
        name: "StringIO.__iter__",
        min_args: 1,
        max_args: 1,
        ret: hydro_ir::Type::Any,
        params: &[],
        dynamic_keywords: false,
    };
    static NEXT: stdlib::FunctionSpec = stdlib::FunctionSpec {
        name: "StringIO.__next__",
        min_args: 1,
        max_args: 1,
        ret: hydro_ir::Type::Str,
        params: &[],
        dynamic_keywords: false,
    };
    match name {
        "StringIO.truncate" => Some(&TRUNCATE),
        "StringIO.__iter__" => Some(&ITER),
        "StringIO.__next__" => Some(&NEXT),
        _ => specs::function_spec(name),
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call_module: Some(io_call_module),
    call_kw_module: Some(io_call_kw_module),
    getattr_module: Some(io_getattr),
    constant_module: Some(io_constant),
    function_spec: Some(io_function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod string_io_tests {
    use super::*;
    use crate::modules::helpers::test_support::*;

    #[test]
    fn string_io_truncate_matches_cpython() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let stream = call("io", "StringIO", &[string("1234567890")]);
        method(stream, "seek", &[int(6)]);
        // An explicit size truncates the tail and keeps the position.
        assert_eq!(method(stream, "truncate", &[int(8)]), int(8));
        assert_eq!(
            value::as_str(method(stream, "getvalue", &[])),
            Some("12345678")
        );
        // The default size is the current position.
        assert_eq!(method(stream, "truncate", &[]), int(6));
        assert_eq!(
            value::as_str(method(stream, "getvalue", &[])),
            Some("123456")
        );
        // Truncating below the position keeps the position unchanged.
        assert_eq!(method(stream, "truncate", &[int(4)]), int(4));
        assert_eq!(value::as_str(method(stream, "getvalue", &[])), Some("1234"));
        assert_eq!(method(stream, "tell", &[]), int(6));
        // A size past the end reports that size without padding the value.
        assert_eq!(method(stream, "truncate", &[int(12)]), int(12));
        assert_eq!(value::as_str(method(stream, "getvalue", &[])), Some("1234"));
        assert_eq!(method(stream, "tell", &[]), int(6));
        // `None` is the same as the default; negative sizes are rejected.
        assert_eq!(method(stream, "seek", &[int(0)]), int(0));
        assert_eq!(method(stream, "truncate", &[NONE]), int(0));
        let result = method(stream, "truncate", &[int(-1)]);
        assert_eq!(result, NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
        assert!(message().contains("Negative size value"));
        exc::init();
        method(stream, "close", &[]);
        assert_eq!(method(stream, "truncate", &[]), NONE);
        assert_eq!(exc::pending_tag(), VALUE_ERROR as i64);
    }

    #[test]
    fn string_io_iterates_lines_and_writelines_accepts_any_iterable() {
        let _heap_guard = crate::heap::heap_reset_test_guard();
        exc::init();
        let stream = call("io", "StringIO", &[string("a\nb\nc")]);
        let iterator = crate::iter::iter_of(stream);
        let mut lines = Vec::new();
        loop {
            let mut item = NONE;
            let status = crate::iter::iter_next(iterator, &mut item);
            assert!(!exc::pending());
            if status == 0 {
                break;
            }
            lines.push(value::as_str(item).expect("line").to_string());
        }
        assert_eq!(lines, ["a\n", "b\n", "c"]);

        // `writelines` consumes a dict's keys and a generator in order.
        let buffer = call("io", "BytesIO", &[]);
        let wrapper = call("io", "TextIOWrapper", &[buffer]);
        let mapping = value::dict_new(vec![(string("5\n"), NONE)]);
        method(wrapper, "writelines", &[mapping]);
        assert!(!exc::pending());
        assert_eq!(
            value::as_bytes(method(buffer, "getvalue", &[])),
            Some(&b"5\n"[..])
        );
        method(wrapper, "writelines", &[value::dict_new(Vec::new())]);
        let result = method(wrapper, "writelines", &[NONE]);
        assert_eq!(result, NONE);
        assert_eq!(exc::pending_tag(), TYPE_ERROR as i64);
    }
}

#[cfg(test)]
mod tests;
