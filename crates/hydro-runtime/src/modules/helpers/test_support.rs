//! Assertion helpers for native module tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::super::*;
use crate::value::encode_int;

pub(crate) fn int(n: i64) -> i64 {
    encode_int(n).expect("representable")
}

pub(crate) fn string(s: &str) -> i64 {
    value::str_from_bytes(s.as_bytes())
}

pub(crate) fn as_float(v: i64) -> f64 {
    value::as_float(v).expect("float result")
}

pub(crate) fn as_int(v: i64) -> i64 {
    value::as_integer(v).expect("int result")
}

pub(crate) fn as_big(v: i64) -> BigInt {
    value::to_bigint(v).expect("integer result")
}

pub(crate) fn message() -> String {
    value::to_string(exc::pending_value())
}

pub(crate) fn get(module: &str, name: &str) -> i64 {
    module_get(module.as_ptr(), module.len(), name.as_ptr(), name.len())
}

pub(crate) fn call(module: &str, function: &str, args: &[i64]) -> i64 {
    module_call(
        module.as_ptr(),
        module.len(),
        function.as_ptr(),
        function.len(),
        args.len(),
        args.as_ptr(),
    )
}

pub(crate) fn call_value(function: i64, args: &[i64]) -> i64 {
    crate::builtins::call(function, args.len(), args.as_ptr())
}

/// Calls `module.function(...)` with keyword arguments, passing
/// `[name, value, ...]` pairs through the keyword-call ABI.
pub(crate) fn call_kw(module: &str, function: &str, args: &[i64], keywords: &[(&str, i64)]) -> i64 {
    let mut words = Vec::with_capacity(keywords.len() * 2);
    for (name, value) in keywords {
        words.push(string(name));
        words.push(*value);
    }
    module_call_kw(
        module.as_ptr(),
        module.len(),
        function.as_ptr(),
        function.len(),
        args.len(),
        args.as_ptr(),
        keywords.len(),
        words.as_ptr(),
    )
}

/// Number of native-call cache hits observed on this thread.
pub(crate) fn cache_hits() -> usize {
    NATIVE_CACHE.with(|cache| cache.borrow().hits)
}

/// Creates a unique scratch directory for path tests.
pub(crate) fn temp_root(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("hydro-{label}-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch directory");
    dir
}

pub(crate) fn make_dir(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path).expect("create test directory");
    path.to_path_buf()
}

/// Reads a string-keyed entry from a registry dict.
pub(crate) fn registry_value(dict: i64, name: &str) -> Option<i64> {
    value::as_dict(dict)?
        .iter()
        .find_map(|(key, value)| (value::as_str(*key) == Some(name)).then_some(*value))
}

/// Reads a string-keyed entry from a namespace value.
pub(crate) fn namespace_value(namespace: i64, name: &str) -> Option<i64> {
    value::as_namespace(namespace)?
        .iter()
        .find_map(|(key, item)| (key.as_str() == name).then_some(*item))
}

/// Reads a named field of a struct-sequence instance (`os.stat_result`,
/// `os.struct_rusage`, `sys.int_info`), which exposes every named field as
/// an instance attribute.
pub(crate) fn structseq_field(instance: i64, name: &str) -> Option<i64> {
    value::instance_attr(instance, name)
}

/// Calls `obj.name(args...)` through the native method dispatcher.
pub(crate) fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
    crate::core::methods::call(obj, name.as_ptr(), name.len(), args.len(), args.as_ptr())
}

/// Calls `obj.name(...)` with keyword arguments, passing `[name, value,
/// ...]` pairs through the keyword-call ABI.
pub(crate) fn method_kw(obj: i64, name: &str, args: &[i64], keywords: &[(&str, i64)]) -> i64 {
    let mut words = Vec::with_capacity(keywords.len() * 2);
    for (keyword, item) in keywords {
        words.push(string(keyword));
        words.push(*item);
    }
    crate::core::methods::call_kw(
        obj,
        name.as_ptr(),
        name.len(),
        args.len(),
        args.as_ptr(),
        keywords.len(),
        words.as_ptr(),
    )
}

/// Reads `obj.name` through the native attribute dispatcher.
pub(crate) fn attribute(obj: i64, name: &str) -> i64 {
    crate::core::methods::getattr(obj, name.as_ptr(), name.len())
}

/// The rooted module value for `name` (`hydro_module_value`).
pub(crate) fn module_handle(name: &str) -> i64 {
    module_value_by_name(name)
}

/// `obj.name = value` through the native attribute dispatcher.
pub(crate) fn set_attr(obj: i64, name: &str, item: i64) -> i64 {
    crate::core::methods::setattr(obj, name.as_ptr(), name.len(), item)
}

/// `del obj.name` through the native attribute dispatcher.
pub(crate) fn delete_attr(obj: i64, name: &str) -> i64 {
    crate::core::methods::delete_attr(obj, name.as_ptr(), name.len())
}

/// `vars(obj)` through the builtin dispatcher.
pub(crate) fn vars_of(object: i64) -> i64 {
    crate::core::builtins::call_builtin(hydro_ir::Builtin::Vars, 1, &object)
}

/// `dir(obj)` as plain strings, through the builtin dispatcher.
pub(crate) fn dir_names(object: i64) -> Vec<String> {
    let result = crate::core::builtins::call_builtin(hydro_ir::Builtin::Dir, 1, &object);
    value::as_list(result)
        .expect("dir() returns a list")
        .iter()
        .filter_map(|item| value::as_str(*item).map(str::to_string))
        .collect()
}

/// Serialises tests that depend on the process-wide site-packages setting.
pub(crate) static IMPORTLIB_TEST_LOCK: Mutex<()> = Mutex::new(());

/// A usable installed-wheel root, configuring `HYDRO_SITE_PACKAGES` when
/// the test binary was started without it.
pub(crate) fn ensure_site_packages() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("HYDRO_SITE_PACKAGES") {
        return std::env::split_paths(&raw).find(|path| path.is_dir());
    }
    let fallback = PathBuf::from("/tmp/pkgs");
    if !fallback.is_dir() {
        return None;
    }
    std::env::set_var("HYDRO_SITE_PACKAGES", &fallback);
    Some(fallback)
}
