//! `gzip`: RFC 1952 gzip compression over the native `zlib` primitive.
//!
//! CPython's `gzip` is a pure-Python wrapper over `zlib`. Hydro keeps the same
//! public surface (`GzipFile`, `open`, `compress`, `decompress`,
//! `BadGzipFile`, the header flag constants) but implements it natively.
//!
//! `GzipFile` is the module's instance class, exposed as the `gzip.GzipFile`
//! constant; its `__init__` populates a plain native instance. It is a real
//! class value (not a bare constructor function) so it can be used as a base
//! class, which is what CPython's `xmlrpc.client` does
//! (`class GzipDecodedResponse(gzip.GzipFile if gzip else object)`). Read mode
//! buffers the decompressed payload on first access (matching CPython's lazy
//! header read, so a bad header only raises `BadGzipFile` when the stream is
//! actually read); write mode accumulates the uncompressed payload and emits a
//! complete gzip member on flush/close.

use super::ModuleDef;

use crate::container;
use crate::core::globals;
use crate::exc::{
    self, ATTRIBUTE_ERROR, EOF_ERROR, OS_ERROR, TYPE_ERROR, VALUE_ERROR,
};
use crate::heap;
use crate::value::{self, FALSE, NONE, TRUE};

/// Cached class key for `gzip.GzipFile` instances.
const GZIP_FILE_CLASS: &str = "gzip.GzipFile.class";
/// Cached class key for `gzip.BadGzipFile`.
const BAD_GZIP_CLASS: &str = "gzip.BadGzipFile.class";

const FTEXT: i64 = 1;
const FHCRC: i64 = 2;
const FEXTRA: i64 = 4;
const FNAME: i64 = 8;
const FCOMMENT: i64 = 16;
const READ_BUFFER_SIZE: i64 = 128 * 1024;
const DEFAULT_LEVEL: i64 = 9;

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn value_error(message: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, message)
}

fn eof_error(message: &str) -> i64 {
    exc::raise_with_message(EOF_ERROR, message)
}

fn int_value(n: i64) -> i64 {
    value::encode_int(n).unwrap_or(NONE)
}

fn text(value: &str) -> i64 {
    value::str_alloc(value.to_string())
}

/// Accepts every buffer-protocol argument `gzip` writes: `bytes`, `bytearray`
/// and `memoryview`.
fn bytes_like(v: i64) -> Option<Vec<u8>> {
    if let Some(bytes) = value::as_bytes(v) {
        return Some(bytes.to_vec());
    }
    if let Some(bytes) = value::as_bytearray(v) {
        return Some(bytes.clone());
    }
    if let Some(view) = value::as_memoryview(v) {
        if let Ok(bytes) = value::memoryview_bytes(view) {
            return Some(bytes);
        }
    }
    None
}

fn attr_int(instance: i64, name: &str) -> i64 {
    value::instance_attr(instance, name)
        .and_then(value::as_integer)
        .unwrap_or(0)
}

fn attr_bytes(instance: i64, name: &str) -> Vec<u8> {
    value::instance_attr(instance, name)
        .and_then(value::as_bytes)
        .map(|bytes| bytes.to_vec())
        .unwrap_or_default()
}

fn attr_flag(instance: i64, name: &str) -> bool {
    value::instance_attr(instance, name)
        .map(value::truthy)
        .unwrap_or(false)
}

fn set_attr(instance: i64, name: &str, item: i64) {
    value::instance_setattr(instance, name.to_string(), item);
}

/// Calls `obj.name(args...)`, rooting the receiver and arguments.
fn call_method(obj: i64, name: &str, args: &[i64]) -> i64 {
    let mut values = Vec::with_capacity(args.len() + 1);
    values.push(obj);
    values.extend_from_slice(args);
    let roots = heap::root_values(&values);
    let result = crate::methods::call(obj, name.as_ptr(), name.len(), args.len(), args.as_ptr());
    heap::release_roots(roots);
    result
}

fn call_getattr(obj: i64, name: &str) -> i64 {
    let roots = heap::root_values(&[obj]);
    let result = crate::methods::getattr(obj, name.as_ptr(), name.len());
    heap::release_roots(roots);
    result
}

/// Reads `n` bytes from a file-like object via its own `read` method.
fn read_from(fp: i64, n: Option<usize>) -> i64 {
    match n {
        Some(count) => call_method(fp, "read", &[int_value(count as i64)]),
        None => call_method(fp, "read", &[]),
    }
}

/// `gzip.BadGzipFile`: an `OSError` subclass.
fn bad_gzip_class() -> i64 {
    if let Some(class) = globals::registry_get(BAD_GZIP_CLASS) {
        return class;
    }
    let class = value::class_new_full(
        "BadGzipFile".to_string(),
        exc::exception_class(OS_ERROR),
        Vec::new(),
        Vec::new(),
    );
    globals::registry_set(BAD_GZIP_CLASS, class);
    class
}

fn raise_bad_gzip(message: &str) -> i64 {
    let class = bad_gzip_class();
    let argument = text(message);
    let roots = heap::root_values(&[argument]);
    let instance = crate::builtins::call(class, 1, &argument as *const i64);
    heap::release_roots(roots);
    if exc::pending() {
        return instance;
    }
    exc::raise_value(instance)
}

/// `zlib.compress(data, level, wbits=31)` with the gzip header's `MTIME`,
/// `XFL` and `OS` bytes patched to CPython's values.
fn compress_bytes(data: &[u8], level: i64, mtime: i64) -> i64 {
    let data_value = value::bytes_new(data.to_vec());
    let arguments = [
        data_value,
        int_value(level),
        int_value(31),
    ];
    let roots = heap::root_values(&arguments);
    let compressed = crate::modules::call_native("zlib", "compress", 3, arguments.as_ptr());
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    let Some(bytes) = value::as_bytes(compressed) else {
        return type_error("zlib.compress() did not return bytes");
    };
    let mut out = bytes.to_vec();
    if out.len() < 10 {
        return NONE;
    }
    let stamp = mtime.clamp(0, i64::from(u32::MAX)) as u32;
    out[4..8].copy_from_slice(&stamp.to_le_bytes());
    out[8] = match level {
        1 => 4,
        9 => 2,
        _ => 0,
    };
    out[9] = 255;
    value::bytes_new(out)
}

/// Decompresses one gzip member, returning the payload and header mtime.
fn decompress_bytes(data: &[u8]) -> Result<(Vec<u8>, i64), i64> {
    if data.len() < 2 || data[0] != 0x1f || data[1] != 0x8b {
        return Err(raise_bad_gzip("Not a gzipped file"));
    }
    let mtime = if data.len() >= 8 {
        i64::from(u32::from_le_bytes([data[4], data[5], data[6], data[7]]))
    } else {
        0
    };
    let data_value = value::bytes_new(data.to_vec());
    let arguments = [data_value, int_value(31)];
    let roots = heap::root_values(&arguments);
    let decompressed = crate::modules::call_native("zlib", "decompress", 2, arguments.as_ptr());
    heap::release_roots(roots);
    if exc::pending() {
        exc::clear();
        return Err(eof_error(
            "Compressed file ended before the end-of-stream marker was reached",
        ));
    }
    match value::as_bytes(decompressed) {
        Some(bytes) => Ok((bytes.to_vec(), mtime)),
        None => Err(type_error("zlib.decompress() did not return bytes")),
    }
}

/// `gzip.compress(data, compresslevel=9, mtime=0)`.
fn compress(args: &[i64]) -> i64 {
    let Some(&data) = args.first() else {
        return type_error("compress() missing required argument 'data'");
    };
    let Some(bytes) = bytes_like(data) else {
        return type_error("memoryview: a bytes-like object is required, not 'object'");
    };
    let level = args
        .get(1)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(DEFAULT_LEVEL);
    let mtime = args
        .get(2)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(0);
    compress_bytes(&bytes, level, mtime)
}

/// `gzip.decompress(data)`.
fn decompress(args: &[i64]) -> i64 {
    let Some(&data) = args.first() else {
        return type_error("decompress() missing required argument 'data'");
    };
    let Some(bytes) = bytes_like(data) else {
        return type_error("memoryview: a bytes-like object is required, not 'object'");
    };
    match decompress_bytes(&bytes) {
        Ok((payload, _)) => value::bytes_new(payload),
        Err(raised) => raised,
    }
}

/// The cached `gzip.GzipFile` class.
///
/// The class is the module's public value (`gzip.GzipFile`), so its value can
/// be a base class; constructing it goes through `type.__call__`, which
/// allocates the instance and runs the `__init__` method below
/// ([`gzip_file_init`]).
fn gzip_file_class() -> i64 {
    if let Some(class) = globals::registry_get(GZIP_FILE_CLASS) {
        return class;
    }
    let method = |name: &'static str, arity: usize| {
        value::native_function_new("gzip", name, arity)
    };
    let methods = vec![
        // `GzipFile(filename=None, mode=None, compresslevel=9, fileobj=None,
        // mtime=None)`; `self` occupies the leading slot.
        ("__init__".to_string(), method("GzipFile.__init__", 6), hydro_ir::MethodKind::Normal),
        ("read".to_string(), method("GzipFile.read", 2), hydro_ir::MethodKind::Normal),
        ("read1".to_string(), method("GzipFile.read1", 2), hydro_ir::MethodKind::Normal),
        ("readline".to_string(), method("GzipFile.readline", 2), hydro_ir::MethodKind::Normal),
        ("readlines".to_string(), method("GzipFile.readlines", 2), hydro_ir::MethodKind::Normal),
        ("peek".to_string(), method("GzipFile.peek", 2), hydro_ir::MethodKind::Normal),
        ("write".to_string(), method("GzipFile.write", 2), hydro_ir::MethodKind::Normal),
        ("writelines".to_string(), method("GzipFile.writelines", 2), hydro_ir::MethodKind::Normal),
        ("flush".to_string(), method("GzipFile.flush", 2), hydro_ir::MethodKind::Normal),
        ("seek".to_string(), method("GzipFile.seek", 3), hydro_ir::MethodKind::Normal),
        ("tell".to_string(), method("GzipFile.tell", 1), hydro_ir::MethodKind::Normal),
        ("close".to_string(), method("GzipFile.close", 1), hydro_ir::MethodKind::Normal),
        ("fileno".to_string(), method("GzipFile.fileno", 1), hydro_ir::MethodKind::Normal),
        ("readable".to_string(), method("GzipFile.readable", 1), hydro_ir::MethodKind::Normal),
        ("writable".to_string(), method("GzipFile.writable", 1), hydro_ir::MethodKind::Normal),
        ("seekable".to_string(), method("GzipFile.seekable", 1), hydro_ir::MethodKind::Normal),
        ("__enter__".to_string(), method("GzipFile.__enter__", 1), hydro_ir::MethodKind::Normal),
        ("__exit__".to_string(), method("GzipFile.__exit__", 4), hydro_ir::MethodKind::Normal),
        ("__repr__".to_string(), method("GzipFile.__repr__", 1), hydro_ir::MethodKind::Normal),
    ];
    let class = value::class_new_full(
        "GzipFile".to_string(),
        NONE,
        methods,
        vec![(
            "mtime".to_string(),
            value::property_new(method("GzipFile.mtime", 1), NONE, NONE),
        )],
    );
    globals::registry_set(GZIP_FILE_CLASS, class);
    class
}

/// `name` for a `GzipFile` built from a path: the string form of the path.
fn path_name(value_arg: i64) -> String {
    if let Some(name) = value::as_str(value_arg) {
        return name.to_string();
    }
    if let Some(bytes) = value::as_bytes(value_arg) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if let Some(path) = value::as_path(value_arg) {
        return path.path().to_string();
    }
    if let Some(os) = crate::modules::os::os_path_os_string(value_arg) {
        return os.to_string_lossy().into_owned();
    }
    String::new()
}

/// Opens a native file through `io.open`, the same path `builtins.open` uses.
fn open_path(filename: i64, mode: &str) -> i64 {
    let mode_value = text(mode);
    let arguments = [filename, mode_value];
    let roots = heap::root_values(&arguments);
    let file = crate::modules::call_native("io", "open", 2, arguments.as_ptr());
    heap::release_roots(roots);
    file
}

/// Resolves the requested mode string from the explicit argument or the
/// underlying file object's own `mode`.
fn resolve_mode(mode_arg: i64, fileobj: i64) -> String {
    if let Some(mode) = value::as_str(mode_arg) {
        return mode.to_string();
    }
    if fileobj != NONE {
        let reported = call_getattr(fileobj, "mode");
        if exc::pending() {
            exc::clear();
        } else if let Some(mode) = value::as_str(reported) {
            return mode.to_string();
        }
    }
    "rb".to_string()
}

/// `GzipFile.__init__(self, filename=None, mode=None, compresslevel=9,
/// fileobj=None, mtime=None)`: validate the arguments and populate `self`.
///
/// This is the one initializer body: the class call (`gzip.GzipFile(...)`,
/// through `type.__call__`'s `__init__` slot) and the unbound form CPython's
/// `xmlrpc.client` uses (`gzip.GzipFile.__init__(self, mode='rb',
/// fileobj=...)`) both reach it, so the two spellings cannot drift. The
/// attributes are (re)assigned on `self`, never on a fresh instance, because
/// the caller owns allocation. Returns `None`, like every initializer.
fn gzip_file_init(instance: i64, args: &[i64]) -> i64 {
    let filename = args.first().copied().unwrap_or(NONE);
    let mode_arg = args.get(1).copied().unwrap_or(NONE);
    let level_arg = args.get(2).copied().unwrap_or(NONE);
    let fileobj_arg = args.get(3).copied().unwrap_or(NONE);
    let mtime_arg = args.get(4).copied().unwrap_or(NONE);

    // `self` is not rooted by the caller on the class-call path, so it is part
    // of this frame's root set together with the arguments.
    let roots = heap::root_values(&[
        instance,
        filename,
        mode_arg,
        level_arg,
        fileobj_arg,
        mtime_arg,
    ]);

    let mut mode = resolve_mode(mode_arg, fileobj_arg);
    if mode.contains('t') || mode.contains('U') {
        heap::release_roots(roots);
        return value_error(&format!("Invalid mode: '{mode}'"));
    }
    if !mode.contains('b') {
        mode.push('b');
    }
    let writing = mode.starts_with('w') || mode.starts_with('a') || mode.starts_with('x');
    if !writing && !mode.starts_with('r') {
        heap::release_roots(roots);
        return value_error(&format!("Invalid mode: '{mode}'"));
    }

    let (fileobj, myfileobj) = if fileobj_arg != NONE {
        (fileobj_arg, NONE)
    } else {
        if filename == NONE {
            heap::release_roots(roots);
            return value_error("filename or fileobj required");
        }
        let opened = open_path(filename, &mode);
        if exc::pending() {
            heap::release_roots(roots);
            return NONE;
        }
        (opened, opened)
    };
    let file_roots = heap::root_values(&[fileobj, myfileobj]);

    let name = if filename != NONE {
        path_name(filename)
    } else {
        let reported = call_getattr(fileobj, "name");
        if exc::pending() {
            exc::clear();
            String::new()
        } else {
            path_name(reported)
        }
    };

    let level = value::as_integer(level_arg).unwrap_or(DEFAULT_LEVEL);
    let write_mtime = match value::as_integer(mtime_arg) {
        Some(stamp) if (0..=i64::from(u32::MAX)).contains(&stamp) => stamp,
        _ => 0,
    };

    set_attr(instance, "_writing", if writing { TRUE } else { FALSE });
    set_attr(instance, "_closed", FALSE);
    set_attr(instance, "_loaded", if writing { TRUE } else { FALSE });
    set_attr(instance, "_append", if mode.starts_with('a') { TRUE } else { FALSE });
    set_attr(instance, "mode", text(if writing { "wb" } else { "rb" }));
    set_attr(instance, "name", text(&name));
    set_attr(instance, "fileobj", fileobj);
    set_attr(instance, "myfileobj", myfileobj);
    set_attr(instance, "mtime", NONE);
    set_attr(instance, "_data", value::bytes_new(Vec::new()));
    set_attr(instance, "_chunks", value::list_new(Vec::new()));
    set_attr(instance, "_pos", int_value(0));
    set_attr(instance, "_size", int_value(0));
    set_attr(instance, "_level", int_value(level));
    set_attr(instance, "_write_mtime", int_value(write_mtime));
    heap::release_roots(file_roots);
    heap::release_roots(roots);
    NONE
}

/// `GzipFile.__init__(self, ...)` as the class method table reaches it: `self`
/// arrives in the leading argument slot.
fn gzip_file_init_method(args: &[i64]) -> i64 {
    let Some((&instance, rest)) = args.split_first() else {
        return type_error("__init__() missing required argument 'self' (pos 1)");
    };
    gzip_file_init(instance, rest)
}

/// Allocates a fresh `GzipFile` and runs the shared initializer on it.
///
/// `gzip.GzipFile(...)` itself constructs through the class value's `__init__`;
/// this helper serves `gzip.open`, which builds the same instance from its
/// positional argument list.
fn gzip_file_new(args: &[i64]) -> i64 {
    let instance = value::instance_new(gzip_file_class());
    let roots = heap::root_values(&[instance]);
    gzip_file_init(instance, args);
    heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    instance
}

/// `gzip.open(filename, mode='rb', compresslevel=9, encoding=None,
/// errors=None, newline=None)`.
fn gzip_open(args: &[i64]) -> i64 {
    let Some(&filename) = args.first() else {
        return type_error("open() missing required argument 'filename'");
    };
    let mut mode = args
        .get(1)
        .copied()
        .and_then(value::as_str)
        .unwrap_or("rb")
        .to_string();
    let level = args.get(2).copied().unwrap_or(NONE);
    // Text mode is served by the binary member; callers that need text decode
    // it themselves (`io.TextIOWrapper` requires a real file object).
    mode.retain(|ch| ch != 't' && ch != 'U');
    if !mode.contains('b') {
        mode.push('b');
    }
    let mode_value = text(&mode);
    let arguments = [filename, mode_value, level, NONE, NONE];
    let roots = heap::root_values(&arguments);
    let result = gzip_file_new(&arguments);
    heap::release_roots(roots);
    result
}

/// Lazily reads and decompresses the whole member on first access.
fn ensure_loaded(instance: i64) -> bool {
    if attr_flag(instance, "_loaded") {
        return true;
    }
    let fileobj = value::instance_attr(instance, "fileobj").unwrap_or(NONE);
    let roots = heap::root_values(&[instance, fileobj]);
    let payload = read_from(fileobj, None);
    if exc::pending() {
        heap::release_roots(roots);
        return false;
    }
    let Some(bytes) = bytes_like(payload) else {
        heap::release_roots(roots);
        type_error("read() did not return bytes");
        return false;
    };
    match decompress_bytes(&bytes) {
        Ok((data, mtime)) => {
            let data_value = value::bytes_new(data);
            let data_roots = heap::root_values(&[data_value]);
            set_attr(instance, "_data", data_value);
            set_attr(instance, "mtime", int_value(mtime));
            set_attr(instance, "_loaded", TRUE);
            heap::release_roots(data_roots);
            heap::release_roots(roots);
            true
        }
        Err(_raised) => {
            heap::release_roots(roots);
            false
        }
    }
}

fn require_loaded(args: &[i64]) -> Option<(i64, Vec<u8>)> {
    let instance = *args.first()?;
    if !ensure_loaded(instance) {
        return None;
    }
    Some((instance, attr_bytes(instance, "_data")))
}

fn read_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    let Some((instance, data)) = require_loaded(args) else {
        return NONE;
    };
    let pos = attr_int(instance, "_pos").max(0) as usize;
    let size = args
        .get(1)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(-1);
    let start = pos.min(data.len());
    let end = if size < 0 {
        data.len()
    } else {
        (start + size as usize).min(data.len())
    };
    set_attr(instance, "_pos", int_value(end as i64));
    value::bytes_new(data[start..end].to_vec())
}

fn read1_method(args: &[i64]) -> i64 {
    read_method(args)
}

fn readline_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    let Some((instance, data)) = require_loaded(args) else {
        return NONE;
    };
    let pos = attr_int(instance, "_pos").max(0) as usize;
    let start = pos.min(data.len());
    let size = args
        .get(1)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(-1);
    let mut end = data.len();
    if let Some(offset) = data[start..].iter().position(|&byte| byte == b'\n') {
        end = start + offset + 1;
    }
    if size >= 0 {
        end = end.min(start + size as usize);
    }
    set_attr(instance, "_pos", int_value(end as i64));
    value::bytes_new(data[start..end].to_vec())
}

fn readlines_method(args: &[i64]) -> i64 {
    let mut lines: Vec<i64> = Vec::new();
    loop {
        let line = readline_method(args);
        if exc::pending() {
            return line;
        }
        if value::as_bytes(line).is_some_and(|bytes| bytes.is_empty()) {
            break;
        }
        lines.push(line);
    }
    value::list_new(lines)
}

fn peek_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    let Some((instance, data)) = require_loaded(args) else {
        return NONE;
    };
    let pos = attr_int(instance, "_pos").max(0) as usize;
    let start = pos.min(data.len());
    let want = args
        .get(1)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(0)
        .max(1) as usize;
    let end = (start + want).min(data.len());
    value::bytes_new(data[start..end].to_vec())
}

/// Copies decompressed bytes into a writable buffer (`readinto`/`readinto1`).
fn readinto_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    if !ensure_loaded(instance) {
        return NONE;
    }
    let Some(&buffer) = args.get(1) else {
        return type_error("readinto() missing required argument");
    };
    let data = attr_bytes(instance, "_data");
    let start = attr_int(instance, "_pos").max(0) as usize;
    let start = start.min(data.len());
    let available = &data[start..];
    if let Some(target) = value::bytearray_bytes_mut(buffer) {
        let count = available.len().min(target.len());
        target[..count].copy_from_slice(&available[..count]);
        set_attr(instance, "_pos", int_value((start + count) as i64));
        return int_value(count as i64);
    }
    if let Some(view) = value::as_memoryview(buffer) {
        let length = match value::memoryview_bytes(view) {
            Ok(bytes) => bytes.len(),
            Err(message) => return value_error(message),
        };
        let count = available.len().min(length);
        for (offset, &byte) in available[..count].iter().enumerate() {
            if let Err(message) = value::memoryview_set_byte(view, offset, byte) {
                return value_error(message);
            }
        }
        set_attr(instance, "_pos", int_value((start + count) as i64));
        return int_value(count as i64);
    }
    type_error("readinto() argument must be a writable buffer")
}

fn write_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    if !attr_flag(instance, "_writing") {
        return value_error("write() on read-only GzipFile object");
    }
    let Some(&data) = args.get(1) else {
        return type_error("write() missing required argument");
    };
    let Some(bytes) = bytes_like(data) else {
        return type_error("memoryview: a bytes-like object is required");
    };
    let length = bytes.len();
    let chunk = value::bytes_new(bytes);
    let chunks = value::instance_attr(instance, "_chunks").unwrap_or(NONE);
    let roots = heap::root_values(&[instance, chunks, chunk]);
    container::list_append(chunks, chunk);
    let size = attr_int(instance, "_size") + length as i64;
    set_attr(instance, "_size", int_value(size));
    heap::release_roots(roots);
    int_value(length as i64)
}

fn writelines_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    let Some(&lines) = args.get(1) else {
        return type_error("writelines() missing required argument");
    };
    let items: Vec<i64> = if let Some(items) = value::as_list(lines) {
        items.to_vec()
    } else if let Some(items) = value::as_tuple(lines) {
        items.to_vec()
    } else {
        Vec::new()
    };
    for item in items {
        let result = write_method(&[instance, item]);
        if exc::pending() {
            return result;
        }
    }
    NONE
}

fn flush_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    let fileobj = value::instance_attr(instance, "fileobj").unwrap_or(NONE);
    if fileobj == NONE {
        return NONE;
    }
    let roots = heap::root_values(&[instance, fileobj]);
    let result = call_method(fileobj, "flush", &[]);
    heap::release_roots(roots);
    if exc::pending() {
        return result;
    }
    NONE
}

fn close_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return NONE;
    }
    let fileobj = value::instance_attr(instance, "fileobj").unwrap_or(NONE);
    let myfileobj = value::instance_attr(instance, "myfileobj").unwrap_or(NONE);
    let roots = heap::root_values(&[instance, fileobj, myfileobj]);

    if attr_flag(instance, "_writing") {
        let chunks = value::instance_attr(instance, "_chunks").unwrap_or(NONE);
        let mut data: Vec<u8> = Vec::new();
        if let Some(items) = value::as_list(chunks) {
            for &item in items {
                if let Some(bytes) = value::as_bytes(item) {
                    data.extend_from_slice(bytes);
                }
            }
        }
        let level = attr_int(instance, "_level");
        let mtime = attr_int(instance, "_write_mtime");
        let compressed = compress_bytes(&data, level, mtime);
        if !exc::pending() {
            let compressed_roots = heap::root_values(&[compressed]);
            if !attr_flag(instance, "_append") {
                call_method(fileobj, "seek", &[int_value(0)]);
                if exc::pending() {
                    exc::clear();
                }
            }
            call_method(fileobj, "write", &[compressed]);
            heap::release_roots(compressed_roots);
        }
    }

    if myfileobj != NONE && !exc::pending() {
        call_method(myfileobj, "close", &[]);
    }
    set_attr(instance, "_closed", TRUE);
    heap::release_roots(roots);
    NONE
}

fn seek_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    if attr_flag(instance, "_writing") {
        return int_value(attr_int(instance, "_size"));
    }
    if !ensure_loaded(instance) {
        return NONE;
    }
    let data = attr_bytes(instance, "_data");
    let offset = args
        .get(1)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(0);
    let whence = args
        .get(2)
        .copied()
        .and_then(value::as_integer)
        .unwrap_or(0);
    let base = match whence {
        0 => 0,
        1 => attr_int(instance, "_pos"),
        2 => data.len() as i64,
        _ => return value_error("Invalid value for whence"),
    };
    let target = (base + offset).clamp(0, data.len() as i64);
    set_attr(instance, "_pos", int_value(target));
    int_value(target)
}

fn tell_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    if attr_flag(instance, "_writing") {
        return int_value(attr_int(instance, "_size"));
    }
    int_value(attr_int(instance, "_pos"))
}

fn fileno_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    let fileobj = value::instance_attr(instance, "fileobj").unwrap_or(NONE);
    if fileobj == NONE {
        return value_error("GzipFile has no fileno()");
    }
    call_method(fileobj, "fileno", &[])
}

fn enter_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    if attr_flag(instance, "_closed") {
        return value_error("I/O operation on closed file.");
    }
    instance
}

fn exit_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    close_method(&[instance]);
    FALSE
}

fn repr_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    let fileobj = value::instance_attr(instance, "fileobj").unwrap_or(NONE);
    let roots = heap::root_values(&[instance, fileobj]);
    let rendered = call_method(fileobj, "__repr__", &[]);
    let inner = value::as_str(rendered).map(str::to_string).unwrap_or_default();
    heap::release_roots(roots);
    let inner = inner.strip_prefix('<').or(Some(inner.as_str())).unwrap_or("");
    let inner = inner.strip_suffix('>').unwrap_or(inner);
    text(&format!("<gzip {inner}>"))
}

/// Reads exactly `n` bytes, raising `EOFError` on a short stream.
fn read_exact_from(fp: i64, n: usize) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = Vec::with_capacity(n);
    while data.len() < n {
        let chunk = read_from(fp, Some(n - data.len()));
        if exc::pending() {
            return None;
        }
        let Some(bytes) = bytes_like(chunk) else {
            type_error("read() did not return bytes");
            return None;
        };
        if bytes.is_empty() {
            eof_error("Compressed file ended before the end-of-stream marker was reached");
            return None;
        }
        data.extend_from_slice(&bytes);
    }
    Some(data)
}

fn read_exact(args: &[i64]) -> i64 {
    let (Some(&fp), Some(count)) = (
        args.first(),
        args.get(1).copied().and_then(value::as_integer),
    ) else {
        return type_error("_read_exact() missing arguments");
    };
    match read_exact_from(fp, count.max(0) as usize) {
        Some(bytes) => value::bytes_new(bytes),
        None => NONE,
    }
}

/// `gzip._read_gzip_header(fp)`: returns the member mtime or `None` at EOF.
fn read_gzip_header(args: &[i64]) -> i64 {
    let Some(&fp) = args.first() else {
        return type_error("_read_gzip_header() missing argument");
    };
    let magic = read_from(fp, Some(2));
    if exc::pending() {
        return NONE;
    }
    let Some(magic) = bytes_like(magic) else {
        return type_error("read() did not return bytes");
    };
    if magic.is_empty() {
        return NONE;
    }
    if magic != [0x1f, 0x8b] {
        return raise_bad_gzip("Not a gzipped file");
    }
    let Some(rest) = read_exact_from(fp, 8) else {
        return NONE;
    };
    let method = rest[0];
    let flag = rest[1];
    let mtime = i64::from(u32::from_le_bytes([rest[2], rest[3], rest[4], rest[5]]));
    if method != 8 {
        return raise_bad_gzip("Unknown compression method");
    }
    if flag & (FEXTRA as u8) != 0 {
        let Some(length) = read_exact_from(fp, 2) else {
            return NONE;
        };
        let extra = usize::from(u16::from_le_bytes([length[0], length[1]]));
        if read_exact_from(fp, extra).is_none() {
            return NONE;
        }
    }
    if flag & (FNAME as u8) != 0 && skip_zero_terminated(fp).is_none() {
        return NONE;
    }
    if flag & (FCOMMENT as u8) != 0 && skip_zero_terminated(fp).is_none() {
        return NONE;
    }
    if flag & (FHCRC as u8) != 0 && read_exact_from(fp, 2).is_none() {
        return NONE;
    }
    int_value(mtime)
}

fn skip_zero_terminated(fp: i64) -> Option<()> {
    loop {
        let chunk = read_from(fp, Some(1));
        if exc::pending() {
            return None;
        }
        let bytes = bytes_like(chunk)?;
        if bytes.is_empty() || bytes[0] == 0 {
            return Some(());
        }
    }
}

fn all_list() -> i64 {
    if let Some(list) = globals::registry_get("gzip.__all__") {
        return list;
    }
    let names = [
        "BadGzipFile",
        "GzipFile",
        "open",
        "compress",
        "decompress",
    ];
    let values: Vec<i64> = names.iter().map(|name| text(name)).collect();
    let roots = heap::root_values(&values);
    let list = value::list_new(values);
    heap::release_roots(roots);
    globals::registry_set("gzip.__all__", list);
    list
}

/// Resolves the module's non-function attributes.
fn constant(name: &str) -> Option<i64> {
    match name {
        "BadGzipFile" => Some(bad_gzip_class()),
        // `gzip.GzipFile` is a class, not a constructor function: `xmlrpc.client`
        // builds `class GzipDecodedResponse(gzip.GzipFile if gzip else object)`,
        // which requires a class object. Calls go through the class path and
        // run the `__init__` method below.
        "GzipFile" => Some(gzip_file_class()),
        "FTEXT" => Some(int_value(FTEXT)),
        "FHCRC" => Some(int_value(FHCRC)),
        "FEXTRA" => Some(int_value(FEXTRA)),
        "FNAME" => Some(int_value(FNAME)),
        "FCOMMENT" => Some(int_value(FCOMMENT)),
        "READ" => Some(text("rb")),
        "WRITE" => Some(text("wb")),
        "READ_BUFFER_SIZE" => Some(int_value(READ_BUFFER_SIZE)),
        "__all__" => Some(all_list()),
        _ => None,
    }
}

/// Dispatches `gzip.*` calls and the `GzipFile` method bodies.
pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        // `gzip.GzipFile` is declared as a constant (the class value), so a
        // source-level `gzip.GzipFile(...)` runs the class call and arrives
        // here as its initializer, with `self` in the leading slot.
        "GzipFile.__init__" => gzip_file_init_method(args),
        "open" => gzip_open(args),
        "compress" => compress(args),
        "decompress" => decompress(args),
        "_read_gzip_header" => read_gzip_header(args),
        "_read_exact" => read_exact(args),
        "GzipFile.read" => read_method(args),
        "GzipFile.read1" => read1_method(args),
        "GzipFile.readline" => readline_method(args),
        "GzipFile.readlines" => readlines_method(args),
        "GzipFile.peek" => peek_method(args),
        "GzipFile.readinto" => readinto_method(args),
        "GzipFile.readinto1" => readinto_method(args),
        "GzipFile.write" => write_method(args),
        "GzipFile.writelines" => writelines_method(args),
        "GzipFile.flush" => flush_method(args),
        "GzipFile.seek" => seek_method(args),
        "GzipFile.tell" => tell_method(args),
        "GzipFile.close" => close_method(args),
        "GzipFile.fileno" => fileno_method(args),
        "GzipFile.readable" => readable_method(args),
        "GzipFile.writable" => writable_method(args),
        "GzipFile.seekable" => value::bool_value(true),
        "GzipFile.mtime" => value::instance_attr(args[0], "mtime").unwrap_or(NONE),
        "GzipFile.__enter__" => enter_method(args),
        "GzipFile.__exit__" => exit_method(args),
        "GzipFile.__repr__" => repr_method(args),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'gzip' has no attribute '{function}'"),
        ),
    }
}

fn readable_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    value::bool_value(!attr_flag(instance, "_writing"))
}

fn writable_method(args: &[i64]) -> i64 {
    let instance = args.first().copied().unwrap_or(NONE);
    value::bool_value(attr_flag(instance, "_writing"))
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry.
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    // The central binder has already moved the spec's named leading
    // parameters into their positional slots by the time a keyword call
    // reaches the module, so the positional dispatcher handles it.
    call_kw: Some(|function, args, _keywords| call(function, args)),
    constant: Some(constant),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
