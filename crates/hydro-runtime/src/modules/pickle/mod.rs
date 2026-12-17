//! `pickle` / `_pickle`: Hydro's native CPython-compatible pickle surface.
//!
//! The wire format is the real CPython 3.14 pickle protocol implemented
//! natively in [`writer`] and [`reader`]. HYD1, the older Hydro-owned
//! hexadecimal serialization used by `multiprocessing`/`serialize`, stays
//! readable through the fallback in [`pickle_decode_hyd1`].

use super::ModuleDef;
use super::*;

mod opcodes;
mod reader;
mod specs;
mod writer;

use opcodes::PICKLE_OPCODE_CONSTANTS;

/// Highest protocol version CPython 3.14 defines.
const PICKLE_HIGHEST_PROTOCOL: i64 = 5;

type PickleInit = fn(&[i64], &[(String, i64)]) -> i64;

fn pickle_unpickling_error(message: &str) -> i64 {
    pickle_raise_error("UnpicklingError", message)
}

fn pickle_pickling_error(message: &str) -> i64 {
    pickle_raise_error("PicklingError", message)
}

/// Translates a `serialize::PickleError` into the matching Python exception.
///
/// A class reference that failed with its own specific pickle/import/lookup
/// exception keeps that exception pending instead of replacing its message.
fn pickle_error(error: serialize::PickleError, loading: bool) -> i64 {
    if exc::pending() {
        let pending = exc::pending_value();
        let tag = exc::pending_tag();
        let pickle_specific = value::as_exc_instance(pending)
            .map(|state| state.class)
            .is_some_and(|class| {
                class == pickle_exception_class("PicklingError")
                    || class == pickle_exception_class("UnpicklingError")
            });
        if pickle_specific
            || tag == crate::exc::ATTRIBUTE_ERROR as i64
            || tag == crate::exc::MODULE_NOT_FOUND_ERROR as i64
            || tag == crate::exc::IMPORT_ERROR as i64
        {
            return NONE;
        }
        exc::clear();
    }
    let message = if loading {
        error.loads_message()
    } else {
        error.dumps_message()
    };
    if loading && matches!(&error, serialize::PickleError::Corrupt) {
        return pickle_unpickling_error(&message);
    }
    let tag = match error {
        serialize::PickleError::Unsupported(_) => TYPE_ERROR,
        serialize::PickleError::TooDeep | serialize::PickleError::Corrupt => VALUE_ERROR,
    };
    exc::raise_with_message(tag, &message)
}

/// Raises `pickle.<class_name>(message)` and returns the `None` dummy.
fn pickle_raise_error(class_name: &str, message: &str) -> i64 {
    let class = pickle_exception_class(class_name);
    let text = value::str_alloc(message.to_string());
    let roots = heap::root_values(&[text, class]);
    exc::clear();
    let instance = crate::builtins::call(class, 1, &text as *const i64);
    if exc::pending() {
        heap::release_roots(roots);
        return NONE;
    }
    let instance = if value::as_exc_instance(instance).is_some() {
        instance
    } else {
        let data = match value::exception_data(instance) {
            Some(data) => data.clone(),
            None => {
                let plain =
                    exc::exception_value(crate::exc::EXCEPTION, message, vec![message.to_string()]);
                match value::exception_clone(plain) {
                    Some(data) => data,
                    None => {
                        heap::release_roots(roots);
                        return NONE;
                    }
                }
            }
        };
        value::exc_instance_new(class, data)
    };
    let instance_roots = heap::root_values(&[instance]);
    let result = exc::raise_value(instance);
    heap::release_roots(instance_roots);
    heap::release_roots(roots);
    result
}

/// Reads a string-valued attribute of a class (`__module__`, `__qualname__`).
fn pickle_class_attribute(class: i64, name: &str) -> Option<String> {
    let was_pending = exc::pending();
    let attribute = crate::core::methods::getattr(class, name.as_ptr(), name.len());
    if exc::pending() && !was_pending {
        exc::clear();
        return None;
    }
    value::as_str(attribute).map(str::to_owned)
}

fn pickle_class_qualified_name(module: &str, qualname: &str) -> String {
    if module.is_empty() || module == "builtins" {
        qualname.to_string()
    } else {
        format!("{module}.{qualname}")
    }
}

fn pickle_class_repr(module: &str, qualname: &str) -> String {
    format!(
        "<class '{}'>",
        pickle_class_qualified_name(module, qualname)
    )
}

/// Encodes a class object by reference (`module`, `qualname`) exactly like
/// CPython's `save_global`, validating it against the live module registry.
pub(crate) fn class_reference(value: i64) -> Result<(String, String), i64> {
    let class = if value::as_class(value).is_some() {
        value
    } else if let Some(mapped) = value::builtin_type_class(value) {
        mapped
    } else {
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("cannot pickle '{}' object", value::type_name(value)),
        ));
    };
    let module = pickle_class_attribute(class, "__module__")
        .unwrap_or_else(|| "builtins".to_string());
    let Some(qualname) = pickle_class_attribute(class, "__qualname__")
        .filter(|name| !name.is_empty())
        .or_else(|| value::class_display_name(class).map(str::to_owned))
    else {
        return Err(pickle_pickling_error(&format!(
            "Can't pickle {}: it has no qualified name",
            value::repr(class)
        )));
    };
    let repr = pickle_class_repr(&module, &qualname);
    if qualname.contains("<locals>") {
        return Err(pickle_pickling_error(&format!(
            "Can't pickle local object {repr}"
        )));
    }
    match resolve_class_reference(&module, &qualname) {
        Ok(resolved) if resolved == class || value::builtin_type_class(resolved) == Some(class) => {
            Ok((module, qualname))
        }
        Ok(_) => Err(pickle_pickling_error(&format!(
            "Can't pickle {repr}: it's not the same object as {}",
            pickle_class_qualified_name(&module, &qualname)
        ))),
        Err(raised) => {
            let reason = value::to_string(raised);
            exc::clear();
            Err(pickle_pickling_error(&format!(
                "Can't pickle {repr}: {reason}"
            )))
        }
    }
}

/// Resolves `module.qualname` to a live value through the module registry,
/// importing `module` on demand and walking dotted qualified names.
pub(crate) fn resolve_class_reference(module: &str, qualname: &str) -> Result<i64, i64> {
    if exc::pending() {
        exc::clear();
    }
    let module_value = value::str_alloc(module.to_string());
    let roots = heap::root_values(std::slice::from_ref(&module_value));
    // Passing a truthy `fromlist` makes `__import__` return the leaf module
    // for dotted names (`concurrent.futures.process`), not its top package.
    let imported = crate::modules::builtins::import_from_core(&[module_value, NONE, NONE, TRUE]);
    heap::release_roots(roots);
    if exc::pending() {
        return Err(exc::pending_value());
    }
    let roots = heap::root_values(std::slice::from_ref(&imported));
    let mut current = imported;
    for part in qualname.split('.') {
        current = crate::core::methods::getattr(current, part.as_ptr(), part.len());
        if exc::pending() {
            heap::release_roots(roots);
            exc::clear();
            if let Some(local) = resolve_live_frame_name(module, qualname) {
                return Ok(local);
            }
            exc::raise_with_message(
                ATTRIBUTE_ERROR,
                &format!("module '{module}' has no attribute '{qualname}'"),
            );
            return Err(exc::pending_value());
        }
    }
    heap::release_roots(roots);
    Ok(current)
}

/// Resolves a module-level name through the locals of a live Hydro frame.
///
/// Entry-module globals are mirrored lazily, so a top-level class or function
/// being pickled while its module body is still running may not yet be in the
/// global table. Walk live frames owned by `module` and read the first
/// qualified-name component from their locals, then resolve remaining nested
/// components through normal attribute access.
pub(crate) fn resolve_live_frame_name(module: &str, qualname: &str) -> Option<i64> {
    let mut segments = qualname.split('.');
    let first = segments.next()?;
    let rest: Vec<&str> = segments.collect();
    for depth in 0.. {
        let Some(frame) = crate::core::exc::frame_at(depth) else {
            break;
        };
        if frame.name != "<module>" || frame.module_name() != module {
            continue;
        }
        let locals = crate::core::exc::frame_locals(&frame);
        let mark = heap::root_values(&[locals]);
        let found = value::as_dict(locals).and_then(|entries| {
            entries.iter().find_map(|(key, item)| {
                (value::as_str(*key) == Some(first)).then_some(*item)
            })
        });
        let Some(mut current) = found else {
            heap::release_roots(mark);
            continue;
        };
        heap::push_scoped_root(current);
        let mut ok = true;
        for part in &rest {
            current = crate::core::methods::getattr(current, part.as_ptr(), part.len());
            if exc::pending() {
                exc::clear();
                ok = false;
                break;
            }
            heap::push_scoped_root(current);
        }
        heap::release_roots(mark);
        if ok {
            return Some(current);
        }
    }
    None
}

/// Maps a Python-2 global spelling to the Python-3 definition that replaced it.
fn pickle_legacy_global_name(module: &str, name: &str) -> (String, String) {
    match (module, name) {
        ("__builtin__", "xrange") => ("builtins".to_string(), "range".to_string()),
        ("builtins", "xrange") => ("builtins".to_string(), "range".to_string()),
        ("__builtin__", _) => ("builtins".to_string(), name.to_string()),
        _ => (module.to_string(), name.to_string()),
    }
}

/// Decodes a little-endian two's-complement integer (`LONG1`/`LONG4`).
fn pickle_legacy_bigint(bytes: &[u8]) -> BigInt {
    if bytes.is_empty() {
        return BigInt::from(0);
    }
    let unsigned = BigInt::from_bytes_le(Sign::Plus, bytes);
    if bytes.last().is_some_and(|byte| byte & 0x80 != 0) {
        unsigned - (BigInt::one() << (bytes.len() * 8))
    } else {
        unsigned
    }
}

/// Validates `pickle`'s `protocol` argument: `None` and negative integers
/// select the highest protocol, values above it are a `ValueError`, and
/// non-integers are a `TypeError`.
fn pickle_check_protocol(argument: i64) -> Result<(), i64> {
    if argument == NONE {
        return Ok(());
    }
    let Some(protocol) = value::to_bigint(argument) else {
        let ty = value::type_name_of(argument);
        return Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!("protocol must be an integer or None, not {ty}"),
        ));
    };
    if protocol > BigInt::from(PICKLE_HIGHEST_PROTOCOL) {
        return Err(exc::raise_with_message(
            VALUE_ERROR,
            &format!("pickle protocol must be <= {}", PICKLE_HIGHEST_PROTOCOL),
        ));
    }
    Ok(())
}

/// Resolves a `protocol` argument to the concrete protocol number.
fn pickle_resolve_protocol(argument: i64) -> Result<i64, i64> {
    pickle_check_protocol(argument)?;
    if argument == NONE {
        return Ok(PICKLE_HIGHEST_PROTOCOL);
    }
    let Some(protocol) = value::to_bigint(argument) else {
        return Ok(PICKLE_HIGHEST_PROTOCOL);
    };
    if protocol < BigInt::from(0) {
        return Ok(PICKLE_HIGHEST_PROTOCOL);
    }
    Ok(protocol.to_i64().unwrap_or(PICKLE_HIGHEST_PROTOCOL))
}

/// `pickle.DEFAULT_PROTOCOL` already encoded as a tagged integer.
fn pickle_default_protocol() -> i64 {
    encode_int(PICKLE_HIGHEST_PROTOCOL)
}

/// `pickle.decode_long(data)`: little-endian two's-complement integer.
fn pickle_decode_long(args: &[i64]) -> i64 {
    let operand = args.first().copied().unwrap_or(NONE);
    let bytes: Vec<u8> = if let Some(bytes) = value::as_bytes(operand) {
        bytes.to_vec()
    } else if let Some(bytes) = value::as_bytearray(operand) {
        bytes.clone()
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "cannot convert '{}' object to bytes",
                value::type_name(operand)
            ),
        );
    };
    value::bigint_new(pickle_legacy_bigint(&bytes))
}

/// Decodes an HYD1 hex payload when `data` is one, returning `None` when it is
/// not HYD1 so the caller can use the binary reader.
fn pickle_decode_hyd1(data: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(data).ok()?;
    let bytes = serialize::from_hex(text)?;
    if !bytes.starts_with(b"HYD1") {
        return None;
    }
    Some(match serialize::decode(&bytes, false) {
        Ok(decoded) => decoded,
        Err(error) => pickle_error(error, true),
    })
}

fn pickle_keyword(keywords: &[(String, i64)], name: &str) -> Option<i64> {
    keywords
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, item)| *item)
}

fn pickle_option_value(slot: Option<i64>, keyword: i64) -> i64 {
    if keyword != NONE {
        keyword
    } else {
        slot.unwrap_or(NONE)
    }
}

/// Rejects a keyword that no parameter or optional keyword of the expected
/// signature accepts.
fn pickle_reject_unknown_keyword(
    function: &str,
    keywords: &[(String, i64)],
    allowed: &[&str],
) -> Option<i64> {
    for (name, _) in keywords {
        if !allowed.contains(&name.as_str()) {
            return Some(exc::raise_with_message(
                TYPE_ERROR,
                &format!("{function}() got an unexpected keyword argument '{name}'"),
            ));
        }
    }
    None
}

/// Converts an optional string slot: `None`/`NoneType` selects the default and
/// anything other than a `str` raises the CPython-style `TypeError`.
fn pickle_option_string(value: i64, name: &str, default: &str) -> Result<String, i64> {
    if value == NONE {
        return Ok(default.to_string());
    }
    match value::as_str(value) {
        Some(text) => Ok(text.to_string()),
        None => Err(exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "{name} must be str or None, not {}",
                value::type_name_of(value)
            ),
        )),
    }
}

/// Boolean optional slot: `None`/`NoneType` means the `True` default.
fn pickle_option_bool(slot: Option<i64>) -> bool {
    match slot {
        None | Some(NONE) => true,
        Some(item) => value::truthy(item),
    }
}

/// `pickle.dumps(obj, protocol=None, *, fix_imports=True,
/// buffer_callback=None)`.
fn pickle_dumps_impl(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some(error) =
        pickle_reject_unknown_keyword("dumps", keywords, &["protocol", "fix_imports", "buffer_callback"])
    {
        return error;
    }
    let obj = args.first().copied().unwrap_or(NONE);
    let protocol_arg = pickle_option_value(
        args.get(1).copied(),
        pickle_keyword(keywords, "protocol").unwrap_or(NONE),
    );
    let Ok(protocol) = pickle_resolve_protocol(protocol_arg) else {
        return NONE;
    };
    let fix_value = pickle_option_value(
        None,
        pickle_keyword(keywords, "fix_imports").unwrap_or(NONE),
    );
    let fix_imports = pickle_option_bool(Some(fix_value));
    let callback =
        pickle_option_value(None, pickle_keyword(keywords, "buffer_callback").unwrap_or(NONE));
    writer::dumps_bytes(obj, protocol, fix_imports, callback)
}

/// `pickle.dump(obj, file, protocol=None, *, fix_imports=True,
/// buffer_callback=None)`.
fn pickle_dump_impl(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some(error) =
        pickle_reject_unknown_keyword("dump", keywords, &["protocol", "fix_imports", "buffer_callback"])
    {
        return error;
    }
    let obj = args.first().copied().unwrap_or(NONE);
    let file = args.get(1).copied().unwrap_or(NONE);
    let protocol_arg = pickle_option_value(
        args.get(2).copied(),
        pickle_keyword(keywords, "protocol").unwrap_or(NONE),
    );
    let Ok(protocol) = pickle_resolve_protocol(protocol_arg) else {
        return NONE;
    };
    let fix_value = pickle_option_value(
        args.get(3).copied(),
        pickle_keyword(keywords, "fix_imports").unwrap_or(NONE),
    );
    let fix_imports = pickle_option_bool(Some(fix_value));
    let callback = pickle_option_value(
        args.get(4).copied(),
        pickle_keyword(keywords, "buffer_callback").unwrap_or(NONE),
    );
    writer::dump_file(obj, file, protocol, fix_imports, callback)
}

/// `pickle.loads(data, *, fix_imports=True, encoding="ASCII",
/// errors="strict", buffers=None)`.
fn pickle_loads_impl(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some(error) = pickle_reject_unknown_keyword(
        "loads",
        keywords,
        &["fix_imports", "encoding", "errors", "buffers"],
    ) {
        return error;
    }
    let data_arg = args.first().copied().unwrap_or(NONE);
    let fix_value = pickle_option_value(
        args.get(1).copied(),
        pickle_keyword(keywords, "fix_imports").unwrap_or(NONE),
    );
    let fix_imports = pickle_option_bool(Some(fix_value));
    let encoding_value = pickle_option_value(
        args.get(2).copied(),
        pickle_keyword(keywords, "encoding").unwrap_or(NONE),
    );
    let Ok(encoding) = pickle_option_string(encoding_value, "encoding", "ASCII") else {
        return NONE;
    };
    let errors_value = pickle_option_value(
        args.get(3).copied(),
        pickle_keyword(keywords, "errors").unwrap_or(NONE),
    );
    let Ok(errors) = pickle_option_string(errors_value, "errors", "strict") else {
        return NONE;
    };
    let buffers = pickle_option_value(
        args.get(4).copied(),
        pickle_keyword(keywords, "buffers").unwrap_or(NONE),
    );
    if value::as_str(data_arg).is_some() {
        return exc::raise_with_message(TYPE_ERROR, "Can't load pickle from unicode string");
    }
    let data: Vec<u8> = if let Some(bytes) = value::as_bytes(data_arg) {
        bytes.to_vec()
    } else if let Some(bytes) = value::as_bytearray(data_arg) {
        bytes.clone()
    } else if let Some(view) = value::as_memoryview(data_arg) {
        match value::memoryview_bytes(view) {
            Ok(bytes) => bytes,
            Err(message) => return container::memoryview_error(message),
        }
    } else {
        return exc::raise_with_message(
            TYPE_ERROR,
            &format!(
                "a bytes-like object is required, not '{}'",
                value::type_name_of(data_arg)
            ),
        );
    };
    if let Some(decoded) = pickle_decode_hyd1(&data) {
        return decoded;
    }
    reader::loads_bytes(&data, fix_imports, &encoding, &errors, buffers)
}

/// `pickle.load(file, *, fix_imports=True, encoding="ASCII", errors="strict",
/// buffers=None)`.
fn pickle_load_impl(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if let Some(error) = pickle_reject_unknown_keyword(
        "load",
        keywords,
        &["fix_imports", "encoding", "errors", "buffers"],
    ) {
        return error;
    }
    let file = args.first().copied().unwrap_or(NONE);
    let fix_value = pickle_option_value(
        args.get(1).copied(),
        pickle_keyword(keywords, "fix_imports").unwrap_or(NONE),
    );
    let fix_imports = pickle_option_bool(Some(fix_value));
    let encoding_value = pickle_option_value(
        args.get(2).copied(),
        pickle_keyword(keywords, "encoding").unwrap_or(NONE),
    );
    let Ok(encoding) = pickle_option_string(encoding_value, "encoding", "ASCII") else {
        return NONE;
    };
    let errors_value = pickle_option_value(
        args.get(3).copied(),
        pickle_keyword(keywords, "errors").unwrap_or(NONE),
    );
    let Ok(errors) = pickle_option_string(errors_value, "errors", "strict") else {
        return NONE;
    };
    let buffers = pickle_option_value(
        args.get(4).copied(),
        pickle_keyword(keywords, "buffers").unwrap_or(NONE),
    );
    reader::load_file(file, fix_imports, &encoding, &errors, buffers)
}

/// Constructs an instance of `class` and runs its native initializer with
/// `self` prepended, returning the instance (or `None` on a pending exception).
fn pickle_new_instance(
    class: i64,
    args: &[i64],
    keywords: &[(String, i64)],
    init: PickleInit,
) -> i64 {
    let instance = value::instance_new(class);
    let mut root_source = Vec::with_capacity(1 + args.len() + keywords.len());
    root_source.push(instance);
    root_source.extend_from_slice(args);
    root_source.extend(keywords.iter().map(|(_, item)| *item));
    let roots = heap::root_values(&root_source);
    let mut full = Vec::with_capacity(args.len() + 1);
    full.push(instance);
    full.extend_from_slice(args);
    let _ = init(&full, keywords);
    heap::release_roots(roots);
    if exc::pending() {
        NONE
    } else {
        instance
    }
}

/// `pickle.Pickler(file, protocol=None, *, fix_imports=True,
/// buffer_callback=None)`.
fn pickle_pickler_module(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    pickle_new_instance(pickle_pickler_class(), args, keywords, writer::pickler_init)
}

/// `pickle.Unpickler(file, *, fix_imports=True, encoding="ASCII",
/// errors="strict", buffers=None)`.
fn pickle_unpickler_module(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    pickle_new_instance(
        pickle_unpickler_class(),
        args,
        keywords,
        reader::unpickler_init,
    )
}

/// Cached `pickle.Pickler` class: a native class whose `__module__` is
/// `_pickle`, shared by both the `pickle` and `_pickle` spellings.
fn pickle_pickler_class() -> i64 {
    const KEY: &str = "pickle.Pickler";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let init = value::native_function_new("_pickle", "Pickler.__init__", 3);
    let dump = value::native_function_new("_pickle", "Pickler.dump", 2);
    let clear_memo = value::native_function_new("_pickle", "Pickler.clear_memo", 1);
    let persistent_id = value::native_function_new("_pickle", "Pickler.persistent_id", 2);
    let module = value::str_alloc("_pickle".to_string());
    let roots = heap::root_values(&[init, dump, clear_memo, persistent_id, module]);
    let methods = vec![
        ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
        ("dump".to_string(), dump, hydro_ir::MethodKind::Normal),
        (
            "clear_memo".to_string(),
            clear_memo,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "persistent_id".to_string(),
            persistent_id,
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let class = value::class_new_full(
        "Pickler".to_string(),
        NONE,
        methods,
        vec![("__module__".to_string(), module)],
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// Cached `pickle.Unpickler` class, shared by both module spellings.
fn pickle_unpickler_class() -> i64 {
    const KEY: &str = "pickle.Unpickler";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let init = value::native_function_new("_pickle", "Unpickler.__init__", 6);
    let load = value::native_function_new("_pickle", "Unpickler.load", 1);
    let find_class = value::native_function_new("_pickle", "Unpickler.find_class", 3);
    let persistent_load = value::native_function_new("_pickle", "Unpickler.persistent_load", 2);
    let module = value::str_alloc("_pickle".to_string());
    let roots = heap::root_values(&[init, load, find_class, persistent_load, module]);
    let methods = vec![
        ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
        ("load".to_string(), load, hydro_ir::MethodKind::Normal),
        (
            "find_class".to_string(),
            find_class,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "persistent_load".to_string(),
            persistent_load,
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let class = value::class_new_full(
        "Unpickler".to_string(),
        NONE,
        methods,
        vec![("__module__".to_string(), module)],
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// Cached `pickle.PickleBuffer` class.
fn pickle_buffer_class() -> i64 {
    const KEY: &str = "pickle.PickleBuffer.class";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let new = value::native_function_new("pickle", "PickleBuffer.__new__", 2);
    let init = value::native_function_new("pickle", "PickleBuffer.__init__", 2);
    let raw = value::native_function_new("pickle", "PickleBuffer.raw", 1);
    let release = value::native_function_new("pickle", "PickleBuffer.release", 1);
    let to_bytes = value::native_function_new("pickle", "PickleBuffer.__bytes__", 1);
    let buffer = value::native_function_new("pickle", "PickleBuffer.__buffer__", 2);
    let release_buffer = value::native_function_new("pickle", "PickleBuffer.__release_buffer__", 2);
    let module = value::str_alloc("pickle".to_string());
    let roots = heap::root_values(&[
        new,
        init,
        raw,
        release,
        to_bytes,
        buffer,
        release_buffer,
        module,
    ]);
    let methods = vec![
        (
            "__new__".to_string(),
            new,
            hydro_ir::MethodKind::Staticmethod,
        ),
        ("__init__".to_string(), init, hydro_ir::MethodKind::Normal),
        ("raw".to_string(), raw, hydro_ir::MethodKind::Normal),
        ("release".to_string(), release, hydro_ir::MethodKind::Normal),
        (
            "__bytes__".to_string(),
            to_bytes,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__buffer__".to_string(),
            buffer,
            hydro_ir::MethodKind::Normal,
        ),
        (
            "__release_buffer__".to_string(),
            release_buffer,
            hydro_ir::MethodKind::Normal,
        ),
    ];
    let class = value::class_new_full(
        "PickleBuffer".to_string(),
        NONE,
        methods,
        vec![("__module__".to_string(), module)],
    );
    let class_roots = heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    heap::release_roots(class_roots);
    heap::release_roots(roots);
    class
}

/// Normalizes the argument accepted by `PickleBuffer`: bytes, bytearray or a
/// live memoryview, or another `PickleBuffer` whose wrapped source is reused.
fn pickle_buffer_source(source: i64) -> Result<i64, i64> {
    let class = pickle_buffer_class();
    let mut source = source;
    if value::as_instance(source).is_some_and(|state| value::is_subclass_of(state.class, class)) {
        if pickle_buffer_released(source) {
            return Err(exc::raise_with_message(
                VALUE_ERROR,
                "operation forbidden on released PickleBuffer object",
            ));
        }
        if let Some(inner) = value::instance_attr(source, "_buffer") {
            source = inner;
        }
    }
    if let Some(view) = value::as_memoryview(source) {
        if view.released {
            return Err(exc::raise_with_message(VALUE_ERROR, value::MEMORYVIEW_RELEASED));
        }
        return Ok(source);
    }
    if value::as_bytes(source).is_some() || value::as_bytearray(source).is_some() {
        return Ok(source);
    }
    Err(exc::raise_with_message(
        TYPE_ERROR,
        &format!(
            "a bytes-like object is required, not '{}'",
            value::type_name_of(source)
        ),
    ))
}

/// Stores the validated source buffer on a freshly allocated wrapper.
fn pickle_buffer_store(instance: i64, source: i64) -> i64 {
    let roots = heap::root_values(&[instance, source]);
    value::instance_setattr(instance, "_buffer".to_string(), source);
    value::instance_setattr(instance, "_released".to_string(), FALSE);
    heap::release_roots(roots);
    NONE
}

/// Allocates a `PickleBuffer` of `class` around `source`.
fn pickle_buffer_new_for_class(class: i64, source: i64) -> i64 {
    let Ok(source) = pickle_buffer_source(source) else {
        return NONE;
    };
    let instance = value::instance_new(class);
    let roots = heap::root_values(&[instance, source]);
    value::instance_setattr(instance, "_buffer".to_string(), source);
    value::instance_setattr(instance, "_released".to_string(), FALSE);
    heap::release_roots(roots);
    instance
}

/// `pickle.PickleBuffer(buffer)` / `PickleBuffer.__new__(cls, buffer)`.
fn pickle_buffer_new(source: i64) -> i64 {
    pickle_buffer_new_for_class(pickle_buffer_class(), source)
}

/// `PickleBuffer.__new__(cls, buffer)`.
fn pickle_buffer_new_method(args: &[i64]) -> i64 {
    let Some(&source) = args.get(1) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "PickleBuffer() takes exactly 1 positional argument (0 given)",
        );
    };
    let class = args
        .first()
        .copied()
        .filter(|class| value::as_class(*class).is_some())
        .unwrap_or_else(pickle_buffer_class);
    pickle_buffer_new_for_class(class, source)
}

/// `PickleBuffer.__init__(self, buffer)`: initializes an instance allocated by
/// the generic class-call path (and reinitializes an existing wrapper when
/// called explicitly).
fn pickle_buffer_init(args: &[i64]) -> i64 {
    let Some(&source) = args.get(1) else {
        return exc::raise_with_message(
            TYPE_ERROR,
            "PickleBuffer() takes exactly 1 positional argument (0 given)",
        );
    };
    let instance = args.first().copied().unwrap_or(NONE);
    let Ok(source) = pickle_buffer_source(source) else {
        return NONE;
    };
    pickle_buffer_store(instance, source)
}

/// Whether `release()` already ran on the wrapper.
fn pickle_buffer_released(wrapper: i64) -> bool {
    value::instance_attr(wrapper, "_released").is_some_and(value::truthy)
}

/// Returns the live memoryview for a buffer method, rejecting released
/// wrappers.
fn pickle_buffer_view(wrapper: i64, attribute: &str) -> i64 {
    if pickle_buffer_released(wrapper) {
        return exc::raise_with_message(
            VALUE_ERROR,
            "operation forbidden on released PickleBuffer object",
        );
    }
    let Some(source) = value::instance_attr(wrapper, "_buffer") else {
        return exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("'PickleBuffer' object has no attribute '{attribute}'"),
        );
    };
    value::memoryview_abi(source)
}

/// `PickleBuffer.raw()`: a live `memoryview` over the wrapped object.
fn pickle_buffer_raw(wrapper: i64) -> i64 {
    pickle_buffer_view(wrapper, "raw")
}

/// `PickleBuffer.__buffer__(self, flags)`: the buffer-protocol exporter.
fn pickle_buffer_buffer(wrapper: i64) -> i64 {
    pickle_buffer_view(wrapper, "__buffer__")
}

/// `PickleBuffer.release()`: idempotent; later exports raise `ValueError`.
fn pickle_buffer_release(wrapper: i64) -> i64 {
    value::instance_setattr(wrapper, "_released".to_string(), TRUE);
    NONE
}

/// `PickleBuffer.__release_buffer__(self, buffer)`: releases the memoryview
/// returned by `__buffer__`.
fn pickle_buffer_release_buffer(args: &[i64]) -> i64 {
    if let Some(&view) = args.get(1) {
        if let Some(state) = value::memoryview_mut(view) {
            if !state.released {
                state.release_export();
                state.released = true;
                state.buffer = NONE;
                state.length = 0;
                state.owner = NONE;
                state.owned_view = NONE;
            }
        }
    }
    NONE
}

/// `PickleBuffer.__bytes__()`: the wrapped bytes.
fn pickle_buffer_bytes(wrapper: i64) -> i64 {
    if pickle_buffer_released(wrapper) {
        return exc::raise_with_message(
            VALUE_ERROR,
            "operation forbidden on released PickleBuffer object",
        );
    }
    let Some(source) = value::instance_attr(wrapper, "_buffer") else {
        return NONE;
    };
    if let Some(view) = value::as_memoryview(source) {
        return match value::memoryview_bytes(view) {
            Ok(bytes) => value::bytes_new(bytes),
            Err(message) => exc::raise_with_message(VALUE_ERROR, message),
        };
    }
    if let Some(bytes) = value::as_bytes(source) {
        return value::bytes_new(bytes.to_vec());
    }
    if let Some(bytes) = value::as_bytearray(source) {
        return value::bytes_new(bytes.clone());
    }
    exc::raise_with_message(
        VALUE_ERROR,
        "operation forbidden on released PickleBuffer object",
    )
}

thread_local! {
    /// `pickle`'s exception classes, cached per heap generation and native
    /// `Exception` base.
    static PICKLE_EXCEPTION_CLASSES: RefCell<HashMap<String, (u64, i64, i64)>> =
        RefCell::new(HashMap::new());
}

/// Cached `pickle` exception class (`PickleError` and its two subclasses).
fn pickle_exception_class(name: &str) -> i64 {
    let base = if name == "PickleError" {
        exc::exception_class(crate::exc::EXCEPTION)
    } else {
        pickle_exception_class("PickleError")
    };
    let generation = heap::generation();
    let cached = PICKLE_EXCEPTION_CLASSES.with(|cache| {
        cache
            .borrow()
            .get(name)
            .copied()
            .filter(|(cached_generation, cached_base, _)| {
                *cached_generation == generation && *cached_base == base
            })
    });
    if let Some((_, _, class)) = cached {
        return class;
    }
    let module = value::str_alloc("_pickle".to_string());
    let roots = heap::root_values(std::slice::from_ref(&module));
    let class = value::class_new_full(
        name.to_string(),
        base,
        Vec::new(),
        vec![("__module__".to_string(), module)],
    );
    heap::add_thread_root(class);
    heap::release_roots(roots);
    PICKLE_EXCEPTION_CLASSES.with(|cache| {
        cache
            .borrow_mut()
            .insert(name.to_string(), (generation, base, class));
    });
    class
}

/// Value of a `pickle` opcode/alias constant (`INT` -> `b'I'`).
fn pickle_opcode_constant(name: &str) -> Option<i64> {
    let (_, code) = PICKLE_OPCODE_CONSTANTS
        .iter()
        .find(|(candidate, _)| *candidate == name)?;
    Some(value::bytes_new(code.to_vec()))
}

/// `pickle.__all__`: CPython's exported names, cached for identity.
fn pickle_all_list() -> i64 {
    const KEY: &str = "pickle.__all__";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let mut names = vec![
        "PickleError",
        "PicklingError",
        "UnpicklingError",
        "Pickler",
        "Unpickler",
        "dump",
        "dumps",
        "load",
        "loads",
        "HIGHEST_PROTOCOL",
        "DEFAULT_PROTOCOL",
    ];
    names.extend(PICKLE_OPCODE_CONSTANTS.iter().map(|(name, _)| *name));
    let values: Vec<i64> = names
        .iter()
        .map(|name| value::str_alloc((*name).to_string()))
        .collect();
    let roots = heap::root_values(&values);
    let list = value::list_new(values);
    let list_roots = heap::root_values(&[list]);
    globals::registry_set(KEY, list);
    heap::release_roots(list_roots);
    heap::release_roots(roots);
    list
}

/// `pickle.bytes_types`: `(bytes, bytearray)`, cached for identity.
fn pickle_bytes_types() -> i64 {
    const KEY: &str = "pickle.bytes_types";
    if let Some(cached) = globals::registry_get(KEY) {
        return cached;
    }
    let bytes_class = value::type_class(value::bytes_new(Vec::new()));
    let bytearray_class = value::type_class(value::bytearray_new(Vec::new()));
    let roots = heap::root_values(&[bytes_class, bytearray_class]);
    let tuple = value::tuple_new(vec![bytes_class, bytearray_class]);
    globals::registry_set(KEY, tuple);
    heap::release_roots(roots);
    tuple
}

/// Positional `module.function(...)` dispatch for `pickle` and `_pickle`.
fn pickle_call(function: &str, args: &[i64]) -> i64 {
    match function {
        "dumps" | "_dumps" => pickle_dumps_impl(args, &[]),
        "dump" | "_dump" => pickle_dump_impl(args, &[]),
        "loads" | "_loads" => pickle_loads_impl(args, &[]),
        "load" | "_load" => pickle_load_impl(args, &[]),
        "decode_long" => pickle_decode_long(args),
        "Pickler" => pickle_pickler_module(args, &[]),
        "Pickler.__init__" => writer::pickler_init(args, &[]),
        "Pickler.dump" => {
            let instance = args.first().copied().unwrap_or(NONE);
            let obj = args.get(1).copied().unwrap_or(NONE);
            writer::pickler_dump(instance, obj)
        }
        "Pickler.clear_memo" => {
            let instance = args.first().copied().unwrap_or(NONE);
            writer::pickler_clear_memo(instance)
        }
        "Pickler.persistent_id" => NONE,
        "Unpickler" => pickle_unpickler_module(args, &[]),
        "Unpickler.__init__" => reader::unpickler_init(args, &[]),
        "Unpickler.load" => {
            let instance = args.first().copied().unwrap_or(NONE);
            reader::unpickler_load(instance)
        }
        "Unpickler.find_class" => reader::unpickler_find_class(args),
        "Unpickler.persistent_load" => reader::unpickler_persistent_load(args),
        "PickleBuffer" => match args.first() {
            Some(&source) => pickle_buffer_new(source),
            None => exc::raise_with_message(
                TYPE_ERROR,
                "PickleBuffer() takes exactly 1 positional argument (0 given)",
            ),
        },
        "PickleBuffer.__new__" => pickle_buffer_new_method(args),
        "PickleBuffer.__init__" => pickle_buffer_init(args),
        "PickleBuffer.raw" => pickle_buffer_raw(args.first().copied().unwrap_or(NONE)),
        "PickleBuffer.release" => pickle_buffer_release(args.first().copied().unwrap_or(NONE)),
        "PickleBuffer.__bytes__" => pickle_buffer_bytes(args.first().copied().unwrap_or(NONE)),
        "PickleBuffer.__buffer__" => pickle_buffer_buffer(args.first().copied().unwrap_or(NONE)),
        "PickleBuffer.__release_buffer__" => pickle_buffer_release_buffer(args),
        _ => missing_attribute("pickle", function),
    }
}

/// Keyword `module.function(...)` dispatch for `pickle` and `_pickle`.
fn pickle_call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        "dumps" | "_dumps" => pickle_dumps_impl(args, keywords),
        "dump" | "_dump" => pickle_dump_impl(args, keywords),
        "loads" | "_loads" => pickle_loads_impl(args, keywords),
        "load" | "_load" => pickle_load_impl(args, keywords),
        "Pickler" => {
            if let Some(error) = pickle_reject_unknown_keyword(
                "Pickler",
                keywords,
                &["fix_imports", "buffer_callback"],
            ) {
                return error;
            }
            pickle_pickler_module(args, keywords)
        }
        "Pickler.__init__" => {
            if let Some(error) = pickle_reject_unknown_keyword(
                "Pickler.__init__",
                keywords,
                &["fix_imports", "buffer_callback"],
            ) {
                return error;
            }
            writer::pickler_init(args, keywords)
        }
        "Unpickler" => {
            if let Some(error) = pickle_reject_unknown_keyword("Unpickler", keywords, &[]) {
                return error;
            }
            pickle_unpickler_module(args, keywords)
        }
        "Unpickler.__init__" => {
            if let Some(error) = pickle_reject_unknown_keyword("Unpickler.__init__", keywords, &[]) {
                return error;
            }
            reader::unpickler_init(args, keywords)
        }
        _ => {
            if let Some(error) = pickle_reject_unknown_keyword(function, keywords, &[]) {
                return error;
            }
            pickle_call(function, args)
        }
    }
}

/// Module-aware constants for `pickle` and `_pickle`.
fn pickle_constant(module: &str, name: &str) -> Option<i64> {
    if module != "pickle" && module != "_pickle" {
        return None;
    }
    match name {
        "HIGHEST_PROTOCOL" => Some(encode_int(PICKLE_HIGHEST_PROTOCOL)),
        "DEFAULT_PROTOCOL" => Some(pickle_default_protocol()),
        "PickleError" | "PicklingError" | "UnpicklingError" => Some(pickle_exception_class(name)),
        "bytes_types" if module == "pickle" => Some(pickle_bytes_types()),
        "__all__" if module == "pickle" => Some(pickle_all_list()),
        _ => pickle_opcode_constant(name),
    }
}

/// Real class values rather than constructor-function placeholders.
fn pickle_getattr(name: &str) -> Option<i64> {
    match name {
        "Pickler" => Some(pickle_pickler_class()),
        "Unpickler" => Some(pickle_unpickler_class()),
        "PickleBuffer" => Some(pickle_buffer_class()),
        "PickleError" | "PicklingError" | "UnpicklingError" => Some(pickle_exception_class(name)),
        _ => None,
    }
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(pickle_call),
    call_kw: Some(pickle_call_kw),
    constant_module: Some(pickle_constant),
    getattr: Some(pickle_getattr),
    function_spec: Some(specs::function_spec),
    ..ModuleDef::EMPTY
};

#[cfg(test)]
mod tests;
